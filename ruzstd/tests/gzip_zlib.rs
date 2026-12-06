//! `--format=gzip` against the bytes the reference writes.
//!
//! The reference does not have a gzip encoder of its own: `FIO_compressGzFrame` links the system
//! zlib and calls `deflateInit2(level, Z_DEFLATED, 15 + 16, 8, Z_DEFAULT_STRATEGY)`, feeding
//! 128 KiB chunks with `Z_NO_FLUSH` and finishing with `Z_FINISH`. The fixtures here are that
//! call's output at zlib 1.3.1, which is byte for byte what `programs/zstd --format=gzip` writes
//! (checked on levels 1, 3, 6, 9 and on the clamped 19: 40 of 40 cases identical).
//!
//! Every test compares whole frames, so a change in the tree builder, the lazy loop's block
//! boundaries or the header's `XFL` byte all fail here rather than silently producing a stream
//! that is merely still decodable.

#![cfg(feature = "zlib")]

use std::path::{Path, PathBuf};

use ruzstd::encoding::deflate::Deflater;
use ruzstd::encoding::gzip::wrap;

fn fixture(name: &str) -> Vec<u8> {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/gzip")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Compress with the ported deflate and wrap it the way `FIO_compressGzFrame` does.
fn gzip(level: i32, input: &[u8]) -> Vec<u8> {
    let payload = Deflater::new(level).expect("level").compress(input);
    wrap(level as u8, &payload, input)
}

#[test]
fn text_is_the_reference_frame_at_every_level() {
    let input = fixture("input.bin");
    for level in [1, 6, 9] {
        let expected = fixture(&format!("level{level}.gz"));
        assert_eq!(
            gzip(level, &input),
            expected,
            "level {level} differs from the reference's frame"
        );
    }
}

/// 96 KiB slides the window once (`strstart >= w_size + MAX_DIST`), so the hash table's slide and
/// the positions it drops are exercised rather than assumed.
#[test]
fn a_window_slide_keeps_the_stream_identical() {
    let input = fixture("slide-input.bin");
    assert_eq!(gzip(6, &input), fixture("slide-level6.gz"));
}

/// Incompressible input is where the block *type* decision shows: stored wins, and the block
/// boundaries are the symbol buffer's, not the input's.
#[test]
fn stored_blocks_match_the_reference() {
    let input = fixture("noise-input.bin");
    assert_eq!(gzip(9, &input), fixture("noise-level9.gz"));
}

#[test]
fn empty_input_is_a_header_a_trailer_and_one_empty_block() {
    assert_eq!(gzip(1, b""), fixture("empty-level1.gz"));
}

/// The frame's own fields, which are the container's contract rather than the coder's: the magic,
/// `XFL` by level, `OS` = 3, and the CRC and length of the payload.
#[test]
fn the_member_carries_the_checksum_and_length() {
    let input = b"123456789";
    let frame = gzip(9, input);
    assert_eq!(&frame[..10], &[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0x02, 0x03]);
    assert_eq!(
        &frame[frame.len() - 8..],
        &[0x26, 0x39, 0xf4, 0xcb, 9, 0, 0, 0]
    );
}

/// Level 0 is zlib's stored-copy path, which this port does not implement; the refusal names it
/// instead of quietly coding something else.
#[test]
fn level_zero_is_refused_by_name() {
    let error = Deflater::new(0).err().expect("level 0 must be refused");
    assert!(error.contains("stored"), "{}", error);
}
