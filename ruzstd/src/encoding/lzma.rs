//! `--format=xz` and `--format=lzma`, behind the `lzma` feature - which does not build.
//!
//! The reference does not implement either format itself. `FIO_compressLzmaFrame` and
//! `FIO_decompressLzmaFrame` (`programs/fileio.c`) are thin wrappers around liblzma's
//! `lzma_stream_encoder` and `lzma_stream_decoder`, and `programs/Makefile` only compiles and links
//! them when the `HAVE_LZMA` probe succeeds (`-DZSTD_LZMACOMPRESS`, `-llzma`). Without liblzma the
//! reference's own `--format=xz` is not "another feature you can enable" either: the flag is
//! accepted, and the attempt fails there too.
//!
//! This crate has neither an LZMA2 encoder nor a decoder, and it will not grow one by accident.
//! A feature that silently did nothing would be the worst of the three options: `cargo build
//! --features lzma` would succeed, the binary would accept `--format=xz`, and the failure would
//! surface at run time on somebody's data. So the feature is declared and then refused here, at
//! build time, with the reason and the way out.
//!
//! The CLI still parses `--format=xz` and `--format=lzma` in builds *without* the feature and
//! refuses them at run time as `unimplemented` (see `cli/args.rs`); that is the same reason, given
//! where the user can act on it. Use the `xz` program for those frames.
compile_error!(
    "feature `lzma` is not implemented: this crate has no LZMA2 encoder or decoder, so \
     `--format=xz` and `--format=lzma` cannot be written or read. Use the `xz` program for those \
     frames, or build without this feature - the CLI then refuses both formats at run time with \
     the same reason"
);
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
