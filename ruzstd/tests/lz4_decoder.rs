#![cfg(feature = "lz4")]

//! The lz4 decoder, against the reference's own frames and against our own encoder.
//!
//! Two independent things are checked, and they fail for different reasons:
//!
//! - the fixtures in `tests/fixtures/lz4/` were written by the reference's `--format=lz4`, so
//!   decoding them back to the generated corpus is a test of the *decoder* against bytes it did
//!   not produce;
//! - encoding with this crate and decoding with this crate is a test that the two halves agree,
//!   which catches an encoder bug the fixture comparison cannot (the fixtures pin one corpus size
//!   and a handful of levels).
//!
//! The corruption cases exist because a decoder that returns `Ok` on damaged input is worse than
//! one that returns nothing: `-t` would report OK on a file whose checksum does not match.

mod common;

use common::datagen;
use ruzstd::decoding::lz4::{decompress, decompress_block, Error};
use ruzstd::encoding::lz4::wrap;

/// `(fixture stem, size, match probability, seed)` - the same corpus the fixtures were written
/// from, so the decoded bytes can be compared without a source file.
const FIXTURES: &[(&str, u64, f64, u32)] = &[
    ("b4k-p0", 4096, 0.0, 7),
    ("b4k-p50", 4096, 0.5, 7),
    ("b4k-p100", 4096, 1.0, 7),
    ("b65k-p50", 65537, 0.5, 7),
    ("b200k-p70", 200_000, 0.7, 7),
];

fn corpus(size: u64, match_probability: f64, seed: u32) -> Vec<u8> {
    datagen::gen_stream(size, match_probability, 0.0, seed)
}

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/lz4")
        .join(format!("{name}.lz4"));
    std::fs::read(&path).unwrap_or_else(|error| panic!("cannot read {}: {}", path.display(), error))
}

/// Every fixture, with and without the content checksum, decodes to the corpus it was made from.
#[test]
fn the_reference_frames_decode_to_their_corpus() {
    for (stem, size, probability, seed) in FIXTURES {
        let expected = corpus(*size, *probability, *seed);
        for variant in ["check", "nocheck"] {
            let name = format!("{stem}-{variant}");
            let bytes = fixture(&name);
            let decoded = decompress(&bytes).unwrap_or_else(|error| panic!("{}: {}", name, error));
            assert_eq!(expected.len(), decoded.len(), "{name}: decoded length");
            assert_eq!(expected, decoded, "{name}: decoded bytes");
        }
    }
}

/// A frame this crate wrote, read back by this crate, across the sizes that straddle a block.
///
/// `LZ4F` compresses every block after the first from the previous 64 KiB, so a size that crosses a
/// block boundary is where an encoder and decoder can disagree about the dictionary: both halves
/// have to mean the same thing by "the history".
#[test]
fn our_own_frames_round_trip_across_block_boundaries() {
    let sizes = [
        0usize,
        1,
        12,
        13,
        4096,
        64 * 1024 - 1,
        64 * 1024,
        64 * 1024 + 1,
        128 * 1024,
        192 * 1024,
        1024 * 1024,
    ];
    for size in sizes {
        // `datagen` needs something to repeat; the tiny sizes exist to exercise the token encoding
        // of a single literal run, so they get plain bytes instead.
        let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
        if size < 64 {
            cases.push(("tiny-text", vec![b'a'; size]));
            cases.push(("tiny-zero", vec![0u8; size]));
        } else {
            cases.push(("text", datagen::gen_stream(size as u64, 0.5, 0.0, 7)));
            cases.push(("noise", datagen::gen_buffer(size, 0.0, 0.0, 3)));
        }
        for (label, input) in cases {
            for checksum in [true, false] {
                let frame = wrap(&input, 1, checksum, true).unwrap();
                let decoded = decompress(&frame).unwrap_or_else(|error| {
                    panic!("{} {} check={}: {}", label, size, checksum, error)
                });
                assert_eq!(
                    input, decoded,
                    "{} {} check={}: round trip differs",
                    label, size, checksum
                );
            }
        }
    }
}

/// A frame written without a declared content size still decodes: the size field is optional, and a
/// decoder that required it would refuse frames the reference writes for streams.
#[test]
fn a_frame_without_a_content_size_decodes() {
    let input = datagen::gen_stream(70_000, 0.5, 0.0, 11);
    let frame = wrap(&input, 1, false, false).unwrap();
    assert_eq!(input, decompress(&frame).unwrap());
}

/// Two frames glued together produce both, the way the reference's `-d` does. Stopping after the
/// first would truncate without saying so.
#[test]
fn concatenated_frames_both_decode() {
    let first = b"first frame".as_slice();
    let second = datagen::gen_stream(1000, 0.5, 0.0, 5);
    let mut bytes = wrap(first, 1, true, true).unwrap();
    bytes.extend_from_slice(&wrap(&second, 1, true, true).unwrap());

    let mut expected = first.to_vec();
    expected.extend_from_slice(&second);
    assert_eq!(expected, decompress(&bytes).unwrap());
}

/// A skippable frame is skipped and the frame after it still decodes. `LZ4IO` writes these, and a
/// decoder that refused them would break a concatenation the reference accepts.
#[test]
fn a_skippable_frame_is_skipped() {
    let payload = b"metadata nobody claims";
    let mut bytes = vec![0x50, 0x2a, 0x4d, 0x18];
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(payload);

    let input = b"after the skippable frame".as_slice();
    bytes.extend_from_slice(&wrap(input, 1, true, true).unwrap());
    assert_eq!(input, decompress(&bytes).unwrap().as_slice());
}

/// A checksum that disagrees with the content is an error, not a warning: `-t` has to fail.
#[test]
fn a_corrupt_content_checksum_is_refused() {
    let input = datagen::gen_stream(4096, 0.5, 0.0, 7);
    let mut frame = wrap(&input, 1, true, true).unwrap();
    let last = frame.len() - 1;
    frame[last] ^= 0xff;
    assert!(matches!(
        decompress(&frame),
        Err(Error::ContentChecksum { .. })
    ));
}

/// Flipping a bit inside the blocks is caught by the block checksum, before the content checksum
/// gets a chance to disagree.
#[test]
fn a_corrupt_block_is_refused() {
    let input = datagen::gen_stream(4096, 0.5, 0.0, 7);
    let mut frame = wrap(&input, 1, true, true).unwrap();
    // Skip the header (magic, FLG, BD, size, header checksum) and the block length, then flip a
    // byte of the compressed block itself.
    let block_start = 4 + 2 + 8 + 1 + 4;
    frame[block_start] ^= 0xff;
    assert!(decompress(&frame).is_err());
}

/// A header whose checksum byte no longer matches is refused. This is the case that catches a
/// decoder that reads FLG and BD but forgets the checksum, which is easy to do because the fields
/// are self-consistent enough to parse.
#[test]
fn a_corrupt_header_is_refused() {
    let input = b"header checksum".as_slice();
    let mut frame = wrap(input, 1, true, true).unwrap();
    // FLG is the byte after the magic.
    frame[4] ^= 0b0001_0000;
    assert!(matches!(
        decompress(&frame),
        Err(Error::HeaderChecksum { .. })
    ));
}

/// A truncated frame is an error and not a panic - the block reads past its end, and a decoder
/// written with slicing would panic here rather than report.
#[test]
fn a_truncated_frame_is_refused() {
    let input = datagen::gen_stream(200_000, 0.7, 0.0, 7);
    let frame = wrap(&input, 1, true, true).unwrap();
    for cut in [1, 4, 20, frame.len() / 2, frame.len() - 1] {
        let truncated = &frame[..frame.len() - cut];
        assert!(
            decompress(truncated).is_err(),
            "a frame cut by {} bytes decoded",
            cut
        );
    }
}

/// An uncompressed block - what the encoder stores when compression would not pay - carries the
/// high bit in its length, and still counts as history for the next block.
#[test]
fn stored_blocks_decode() {
    // Pure noise never compresses, so every block is stored raw.
    let input = datagen::gen_buffer(64 * 1024 + 100, 0.0, 0.0, 3);
    let frame = wrap(&input, 1, true, true).unwrap();
    assert_eq!(input, decompress(&frame).unwrap());
}

/// The block decoder reports how much it wrote, and refuses a buffer that is too small instead of
/// writing past it. The reference returns a negative count there; here it is a named error.
#[test]
fn a_block_wider_than_its_buffer_is_refused() {
    let input = datagen::gen_stream(4096, 0.5, 0.0, 7);
    // Take a compressed block out of a frame and decode it into too little space.
    let frame = wrap(&input, 1, false, true).unwrap();
    // magic (4) + FLG/BD (2) + content size (8) + header checksum (1) = 15, then the block length.
    let size = u32::from_le_bytes([frame[15], frame[16], frame[17], frame[18]]) as usize;
    assert!(size & 0x8000_0000 == 0, "this corpus should compress");
    let block = &frame[19..19 + size];
    let mut out = vec![0u8; 16];
    assert!(decompress_block(block, &mut out).is_err());
}
