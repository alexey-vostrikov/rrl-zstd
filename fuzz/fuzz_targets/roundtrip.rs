//! Round trip: compress whatever the fuzzer produced, then decompress it, and require the original
//! bytes back.
//!
//! Ported from the first half of `tests/roundTripCrash.c`. There the compression level is
//! `XXH32(src, 0) % 19`, so a single input exercises one level chosen by its own bytes; here the
//! first byte does the same job without needing an XXH32 for a four-byte choice.
//!
//! The `nbWorkers = 2` and `compressStream2` branches of that file are not ported: this crate has no
//! multithreading and no streaming encoder with manual flush.
//!
//! What counts as a failure: a frame we produced that we cannot read back, or one that decompresses
//! to different bytes. A panic anywhere in the encoder or the decoder is also a failure, which is
//! the point - the encoder is the half of this crate that has no independent oracle for arbitrary
//! input.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::{compress_to_vec, CompressionLevel};
use std::io::Read;

/// The reference's `% 19`; our level range starts at 1, so the same offset applies.
const LEVELS: u32 = 19;

fuzz_target!(|data: &[u8]| {
    let (level_byte, source) = match data.split_first() {
        Some((level_byte, source)) => (*level_byte, source),
        None => return,
    };
    // Long inputs would only make each iteration slower without reaching a new code path; the
    // shapes that matter - a block boundary, an RLE block, an empty block - are reachable well
    // below this.
    if source.len() > 1 << 16 {
        return;
    }

    let level = ((level_byte as u32) % LEVELS + 1) as i32;
    let frame = compress_to_vec(source, CompressionLevel::numeric(level));

    let mut decoder = match StreamingDecoder::new(frame.as_slice()) {
        Ok(decoder) => decoder,
        Err(e) => panic!("frame at level {level} does not open: {e}"),
    };
    let mut decoded = Vec::with_capacity(source.len());
    match decoder.read_to_end(&mut decoded) {
        Ok(_) => {}
        Err(e) => panic!("frame at level {level} does not decode: {e}"),
    }
    assert_eq!(
        source,
        decoded.as_slice(),
        "level {level}: round trip changed the bytes"
    );
});
