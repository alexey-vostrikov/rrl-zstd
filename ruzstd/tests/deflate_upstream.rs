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

/// The window's own arithmetic, pinned by the bytes it produces.
///
/// `MIN_LOOKAHEAD` (`deflate.c`, `MIN_LOOKAHEAD = MAX_MATCH + MIN_MATCH + 1` = 262) does two jobs,
/// and the second is the one nothing else here can see: it sets
/// `MAX_DIST = W_SIZE - MIN_LOOKAHEAD`, the longest distance a match may reach.
///
/// The distance matters to six bytes of the constant, and the constant is mutated in exactly those
/// six bytes: `cargo-mutants` rewrites `MAX_MATCH + MIN_MATCH + 1` as `MAX_MATCH + MIN_MATCH - 1`,
/// which is 262 -> 257 and moves the ceiling from 32 506 to 32 511. A repeat is therefore placed at
/// 32 507 bytes: inside the gap, so the mutant finds it and the reference does not, and the payload
/// halves (54 341 against 27 524 at level 1) rather than shifting by a few bytes.
///
/// Measured across the boundary with both binaries, repeat size against payload at level 1:
/// 32 500 and 32 502-32 504 emit the same bytes with and without the mutation; 32 506 differs by
/// 67 bytes; **32 507 halves**; 32 508 differs; 32 509 and above are identical again because both
/// ceilings refuse the match. 32 507 is the size where the mutation cannot be argued away.
///
/// Every other test in this file feeds less than one window, where both values behave identically
/// and the branch never runs; `scripts/gzip-parity.sh` does catch this mutation, but only because it
/// feeds 128 KiB, and a script is invisible to the mutation runner — which is why the codec files
/// are measured through `.cargo/mutants-codecs.toml`, whose test arguments include this target.
///
/// The fixtures are the reference's payloads: `zstd 1.6.0 --format=gzip` writes these exact bytes,
/// and this crate's own output equals them. They are compared whole rather than by length: a
/// mutation that codes a match one byte too far keeps the payload the same size, since
/// `d_code(dist - 1)` and `d_code(dist + 1)` land in the same class with the same extra-bit width,
/// and only the bits differ.
#[test]
fn the_window_edge_decides_whether_a_distant_repeat_is_found() {
    let mut x: u32 = 999;
    let mut half = Vec::with_capacity(32_507);
    for _ in 0..32_507 {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345) & 0x7fff_ffff;
        half.push(0x20 + ((x >> 16) % 95) as u8);
    }
    let mut input = Vec::with_capacity(65_014);
    input.extend_from_slice(&half);
    input.extend_from_slice(&half);

    // Level 9 is not a distinct payload: zlib clamps anything above `Z_BEST_COMPRESSION` to 9, and
    // levels 5 and 9 emit the same bytes for this input, which is the reference's own behaviour.
    for (level, expected) in [
        (
            1,
            include_bytes!("fixtures/gzip/window_edge_L1.deflate").as_slice(),
        ),
        (
            5,
            include_bytes!("fixtures/gzip/window_edge_L5.deflate").as_slice(),
        ),
        (
            9,
            include_bytes!("fixtures/gzip/window_edge_L5.deflate").as_slice(),
        ),
    ] {
        let payload = Deflater::new(level).unwrap().compress(&input);
        assert_eq!(
            payload.len(),
            expected.len(),
            "level {}: {} bytes, the reference's payload is {}",
            level,
            payload.len(),
            expected.len()
        );
        assert!(
            payload == expected,
            "level {}: payload differs from the reference's bytes",
            level
        );
    }
}
