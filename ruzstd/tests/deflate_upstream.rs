#![cfg(feature = "zlib")]

//! Tests carried over from zlib's own suite, adapted to this crate's deflate.
//!
//! zlib ships three test programs, and only part of one of them applies here:
//!
//! * `test/example.c` - compress/decompress pairs, dictionary handling, flush modes, error codes.
//!   The half that compresses is portable; the half that decompresses is not, because this crate
//!   only ever wrote deflate and has no inflate.
//! * `test/infcover.c` - a coverage harness for `inflate.c`. Nothing to port.
//! * `test/minigzip.c` - the gzip CLI. `scripts/gzip-parity.sh` covers the same ground better, by
//!   comparing bytes with the reference zstd binary instead of a self-consistent round trip.
//!
//! What is kept below needs no decoder: level validation, the documented `compressBound` ceiling,
//! determinism, and the exact bytes zlib emits for an empty input.

mod common;

use ruzstd::encoding::deflate::Deflater;

/// `compressBound` from `zlib.h`: `len + (len>>12) + (len>>14) + (len>>25) + 13`. zlib promises
/// `deflate` never exceeds it, and a port that silently overruns it would break every caller that
/// allocates from this formula.
fn compress_bound(len: usize) -> usize {
    len + (len >> 12) + (len >> 14) + (len >> 25) + 13
}

/// `example.c`'s `test_compress` walks the compression levels; the range is the reference's
/// `Z_BEST_SPEED..=Z_BEST_COMPRESSION`. Level 0 is `deflate_stored`, which this port refuses by name
/// instead of coding it differently, and anything outside `1..=9` is an error.
#[test]
fn the_accepted_levels_are_the_reference_s() {
    for level in 1..=9 {
        assert!(
            Deflater::new(level).is_ok(),
            "level {} must be accepted",
            level
        );
    }
    for level in [-1, 0, 10, 19] {
        let error = Deflater::new(level).err().expect("level must be refused");
        assert!(
            error.contains("1..=9"),
            "level {}'s refusal does not name the range: {}",
            level,
            error
        );
    }
    assert!(
        Deflater::new(0).err().unwrap().contains("stored copy"),
        "level 0 must be refused as the stored-copy path it is"
    );
}

/// The bound above, for the inputs `example.c` uses (text) and for noise, which is the worst case
/// for a Huffman coder: stored blocks are chosen and each carries a five-byte header.
#[test]
fn the_output_stays_within_the_documented_bound() {
    let text = common::datagen::gen_buffer(20_000, 0.7, 0.0, 5);
    let noise = common::datagen::gen_buffer(20_000, 0.0, 0.0, 5);
    for (name, input) in [("text", text), ("noise", noise)] {
        for level in 1..=9 {
            let payload = Deflater::new(level).unwrap().compress(&input);
            assert!(
                payload.len() <= compress_bound(input.len()),
                "{} level {}: {} bytes exceeds the bound {}",
                name,
                level,
                payload.len(),
                compress_bound(input.len())
            );
        }
    }
}

/// An empty input is a fixed-Huffman empty block, `03 00` - two bytes, which is also what the
/// reference's empty gzip frame carries between its header and its trailer.
#[test]
fn an_empty_input_is_the_reference_s_two_byte_block() {
    for level in 1..=9 {
        assert_eq!(
            Deflater::new(level).unwrap().compress(&[]).as_slice(),
            [0x03, 0x00]
        );
    }
}

/// Nothing in the compressor may carry over between calls: `example.c` compresses several buffers
/// with the same settings and compares each against the reference stream.
#[test]
fn repeating_a_call_gives_the_same_bytes() {
    let input = common::datagen::gen_buffer(65_537, 0.5, 0.0, 9);
    for level in [1, 4, 9] {
        let first = Deflater::new(level).unwrap().compress(&input);
        let second = Deflater::new(level).unwrap().compress(&input);
        assert_eq!(first, second, "level {} is not deterministic", level);
    }
}
