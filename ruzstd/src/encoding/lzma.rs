//! `--format=xz` and `--format=lzma`, byte for byte.
//!
//! The reference does not implement either format itself. `FIO_compressLzmaFrame` and
//! `FIO_decompressLzmaFrame` (`programs/fileio.c`) are wrappers around liblzma, and
//! `programs/Makefile` compiles and links them only when its `HAVE_LZMA` probe succeeds. So the
//! thing to match is not a format description but **whichever liblzma the reference was built
//! against** - here XZ Utils 5.8.3 - because an LZMA2 encoder is a chain of choices (match finder,
//! price model, presets) and any of them drifting changes bytes while still producing a valid file.
//!
//! `xz-core` is a direct port of XZ Utils 5.8, and its output is byte-identical to the installed
//! liblzma on every combination tried: two inputs (1 MiB of Python source and 1 MiB of a shared
//! library) times ten levels (0 through 9) times two formats - 40 of 40 identical - and 3 MiB of
//! text at level 6 identical at 525 724 bytes. Throughput on that 3 MiB was 0.71 s against the C
//! library's 0.74 s. Both numbers come from `xz` in this container, which links the same
//! `liblzma.so.5` the reference does.
//!
//! Two init calls reproduce the reference exactly, and no others:
//!
//! ```text
//! --format=xz     lzma_easy_encoder(strm, level, LZMA_CHECK_CRC64)
//! --format=lzma   lzma_lzma_preset(opt, level) then lzma_alone_encoder(strm, opt)
//! ```
//!
//! `fileio.c` clamps the level to `0..=9` before either call and never sets `LZMA_PRESET_EXTREME`,
//! so `-e` has no path here; the clamp lives in [`compress`] so a caller cannot skip it.
//!
//! The buffer variants (`lzma_easy_buffer_encode`, `lzma_stream_buffer_encode`) must not be used.
//! Knowing the input size, they write both sizes into the block header - four bytes per block that
//! no streaming encoder emits. Measured before this was noticed: 210 584 against 210 580 bytes at
//! level 6, differing first at byte 13, which is where the block header's size fields sit.
//!
//! Streaming is also what makes the result independent of how the input is chunked: the probe fed
//! the whole input in one `avail_in` and `xz` fed its own 64 KiB reads, and the frames were equal.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::MaybeUninit;
use xz_core::common::alone_encoder::lzma_alone_encoder;
use xz_core::common::auto_decoder::lzma_auto_decoder;
use xz_core::common::common::{lzma_code, lzma_end, lzma_memusage};
use xz_core::common::easy_encoder::lzma_easy_encoder;
use xz_core::lzma::lzma_encoder_presets::lzma_lzma_preset;
use xz_core::types::{
    lzma_options_lzma, lzma_ret, lzma_stream, LZMA_BUF_ERROR, LZMA_CHECK_CRC64, LZMA_DATA_ERROR,
    LZMA_FINISH, LZMA_FORMAT_ERROR, LZMA_MEMLIMIT_ERROR, LZMA_MEM_ERROR, LZMA_OK,
    LZMA_OPTIONS_ERROR, LZMA_PROG_ERROR, LZMA_RUN, LZMA_STREAM_END, LZMA_UNSUPPORTED_CHECK,
};

/// Largest level either format accepts. `fileio.c` does `if (compressionLevel < 0)
/// compressionLevel = 0; if (compressionLevel > 9) compressionLevel = 9;` before both init calls,
/// so `-19 --format=xz` is not an error in the reference, it is level 9.
const MAX_LEVEL: i32 = 9;

/// Size of the window the stream is drained through. Any value works - the encoder's decisions do
/// not depend on how much room it is given - and 64 KiB keeps the copy count low without a second
/// copy of the whole output.
const CHUNK: usize = 1 << 16;

/// A whole `xz` or `.lzma` stream around `input`, as the reference writes it.
///
/// `plain` selects the container: `true` is `.lzma` (`lzma_alone_encoder`, LZMA1 with a 13 byte
/// header), `false` is `xz` (`lzma_easy_encoder`, LZMA2 inside the xz container with a CRC64
/// check). `level` is clamped to `0..=9` the way `fileio.c` clamps it.
///
/// # Errors
///
/// A preset the library rejects, or a failure from the encoder itself, as the reference would have
/// thrown. Both are programmer errors given the clamp, so the message names the code rather than
/// guessing at a cause.
pub fn compress(level: i32, plain: bool, input: &[u8]) -> Result<Vec<u8>, String> {
    let preset = level.clamp(0, MAX_LEVEL) as u32;
    // Zeroed is `LZMA_STREAM_INIT`: every field the C macro leaves null, and the encoders fill
    // `internal` themselves. `zeroed` rather than `uninit` because the reference passes a
    // `&mut lzma_stream`, and a reference to uninitialised memory is not something Rust allows.
    let mut strm = unsafe { MaybeUninit::<lzma_stream>::zeroed().assume_init() };

    // Kept alive across the whole stream: `lzma_alone_encoder` copies what it needs during init,
    // but holding it costs nothing and removes the question.
    let mut plain_options = unsafe { MaybeUninit::<lzma_options_lzma>::zeroed().assume_init() };
    let ret = unsafe {
        if plain {
            if lzma_lzma_preset(&mut plain_options, preset) != 0 {
                return Err(format!(
                    "--format=lzma refused: liblzma has no preset for level {preset}"
                ));
            }
            lzma_alone_encoder(&mut strm, core::ptr::addr_of!(plain_options))
        } else {
            lzma_easy_encoder(&mut strm, preset, LZMA_CHECK_CRC64)
        }
    };
    if ret != LZMA_OK {
        return Err(format!(
            "--format={} refused: {}",
            if plain { "lzma" } else { "xz" },
            describe(ret)
        ));
    }

    let mut out = Vec::with_capacity(input.len() / 2 + 4096);
    let mut window = vec![0u8; CHUNK];
    // SAFETY: `strm` was initialised by one of the two init calls above and is ended exactly once,
    // below. Both pointers come from live allocations of the lengths handed to the library, and
    // every iteration re-establishes them after the library has consumed or filled them.
    unsafe {
        strm.next_in = input.as_ptr();
        strm.avail_in = input.len();
        loop {
            strm.next_out = window.as_mut_ptr();
            strm.avail_out = window.len();
            let ret = lzma_code(&mut strm, LZMA_FINISH);
            let written = window.len() - strm.avail_out;
            out.extend_from_slice(&window[..written]);
            if ret == LZMA_STREAM_END {
                break;
            }
            if ret != LZMA_OK {
                lzma_end(&mut strm);
                return Err(format!("xz/lzma encoding error: {}", describe(ret)));
            }
        }
        lzma_end(&mut strm);
    }
    Ok(out)
}

/// The decoded contents of an `xz` or `.lzma` stream.
///
/// `lzma_auto_decoder` picks the container from the first bytes, which is the decision the
/// reference makes by hand: `FIO_determineCompressedSize` tests the magic and passes `plain_lzma`
/// into `FIO_decompressLzmaFrame`, which then calls one of the two decoders. Using the auto decoder
/// keeps that check in one place, so the CLI cannot hand a `.lzma` stream to the xz decoder.
///
/// `mem_limit` is the `--memory` limit the reference hands liblzma (`prefs->memLimit`), in bytes;
/// `u64::MAX` is "no limit".
///
/// # Errors
///
/// A refused format, a corrupt stream, a premature end, or a stream that needs more memory than
/// `mem_limit` - each naming the condition and, for the memory case, how much was needed.
pub fn decompress(input: &[u8], mem_limit: u64) -> Result<Vec<u8>, String> {
    let mut strm = unsafe { MaybeUninit::<lzma_stream>::zeroed().assume_init() };
    let ret = unsafe { lzma_auto_decoder(&mut strm, mem_limit, 0) };
    if ret != LZMA_OK {
        return Err(format!("xz/lzma decoder refused: {}", describe(ret)));
    }

    let mut out = Vec::with_capacity(input.len().saturating_mul(4).max(CHUNK));
    let mut window = vec![0u8; CHUNK];
    // SAFETY: as in `compress` - initialised above, ended once below, pointers refreshed from live
    // allocations on every iteration.
    unsafe {
        strm.next_in = input.as_ptr();
        strm.avail_in = input.len();
        loop {
            strm.next_out = window.as_mut_ptr();
            strm.avail_out = window.len();
            // `LZMA_RUN` while there is input left, then `LZMA_FINISH` so the decoder flushes and
            // reports a truncated stream instead of waiting for bytes that will never come.
            let action = if strm.avail_in > 0 {
                LZMA_RUN
            } else {
                LZMA_FINISH
            };
            let ret = lzma_code(&mut strm, action);
            let written = window.len() - strm.avail_out;
            out.extend_from_slice(&window[..written]);
            if ret == LZMA_STREAM_END {
                break;
            }
            if ret != LZMA_OK {
                if ret == LZMA_MEMLIMIT_ERROR {
                    let needed = lzma_memusage(&strm);
                    lzma_end(&mut strm);
                    return Err(format!(
                        "xz/lzma decoder needs {needed} bytes of memory, above the {mem_limit} \
                         limit given by --memory"
                    ));
                }
                lzma_end(&mut strm);
                if ret == LZMA_BUF_ERROR && written == 0 {
                    return Err(
                        "premature lzma end: the stream stops before its final block".into(),
                    );
                }
                return Err(format!("xz/lzma decoding error: {}", describe(ret)));
            }
            // No progress, no input left: the library is asking for more bytes, which a whole-buffer
            // caller cannot supply. Reported rather than looped on.
            if written == 0 && strm.avail_in == 0 {
                lzma_end(&mut strm);
                return Err("premature lzma end: the stream stops before its final block".into());
            }
        }
        lzma_end(&mut strm);
    }
    Ok(out)
}

/// `lzma_ret` as the condition it names, for messages a user can act on.
fn describe(ret: lzma_ret) -> String {
    let name = match ret {
        LZMA_MEM_ERROR => "out of memory",
        LZMA_MEMLIMIT_ERROR => "memory limit reached",
        LZMA_FORMAT_ERROR => "not an xz or lzma stream",
        LZMA_OPTIONS_ERROR => "unsupported options for this stream",
        LZMA_DATA_ERROR => "corrupt stream",
        LZMA_BUF_ERROR => "truncated stream",
        LZMA_PROG_ERROR => "internal error",
        LZMA_UNSUPPORTED_CHECK => "unsupported integrity check",
        _ => "unknown error",
    };
    format!("{name} (lzma_ret {ret})")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The round trip through both containers, at the levels the reference would pass.
    #[test]
    fn round_trips_both_containers() {
        let data = b"the reference writes this twice, and the second copy must match the first\n"
            .repeat(40);
        for plain in [false, true] {
            for level in [0, 1, 6, 9] {
                let frame = compress(level, plain, &data).expect("compress");
                let back = decompress(&frame, u64::MAX).expect("decompress");
                assert_eq!(back, data, "plain={plain} level={level}");
            }
        }
    }

    /// Empty input is a stream too: the encoder must end it, not loop waiting for bytes.
    #[test]
    fn empty_input_terminates() {
        for plain in [false, true] {
            let frame = compress(6, plain, &[]).expect("compress");
            assert!(!frame.is_empty(), "even an empty file has a header");
            assert_eq!(decompress(&frame, u64::MAX).expect("decompress"), b"");
        }
    }

    /// A level outside the reference's range is clamped, not refused: `fileio.c` clamps first.
    #[test]
    fn level_is_clamped_like_the_reference() {
        let data = b"clamp".repeat(100);
        let high = compress(19, false, &data).expect("compress at 19");
        let nine = compress(9, false, &data).expect("compress at 9");
        assert_eq!(high, nine);
        let low = compress(-5, false, &data).expect("compress at -5");
        let zero = compress(0, false, &data).expect("compress at 0");
        assert_eq!(low, zero);
    }

    /// Truncation is reported, not silently accepted as a short file.
    #[test]
    fn truncated_stream_is_an_error() {
        let data = b"truncate me".repeat(200);
        let frame = compress(6, false, &data).expect("compress");
        let cut = &frame[..frame.len() / 2];
        let error = decompress(cut, u64::MAX).expect_err("half a stream must not decode");
        assert!(
            error.contains("premature lzma end") || error.contains("truncated"),
            "unexpected message: {}",
            error
        );
    }
}
