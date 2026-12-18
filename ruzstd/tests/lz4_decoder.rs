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

use common::{datagen, with_deadline};
use ruzstd::decoding::lz4::{decompress, decompress_block, decompress_block_using_dict, Error};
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
    with_deadline("the_reference_frames_decode_to_their_corpus", 30, || {
        for (stem, size, probability, seed) in FIXTURES {
            let expected = corpus(*size, *probability, *seed);
            for variant in ["check", "nocheck"] {
                let name = format!("{stem}-{variant}");
                let bytes = fixture(&name);
                let decoded =
                    decompress(&bytes).unwrap_or_else(|error| panic!("{}: {}", name, error));
                assert_eq!(expected.len(), decoded.len(), "{name}: decoded length");
                assert_eq!(expected, decoded, "{name}: decoded bytes");
            }
        }
    });
}

/// A frame this crate wrote, read back by this crate, across the sizes that straddle a block.
///
/// `LZ4F` compresses every block after the first from the previous 64 KiB, so a size that crosses a
/// block boundary is where an encoder and decoder can disagree about the dictionary: both halves
/// have to mean the same thing by "the history".
#[test]
fn our_own_frames_round_trip_across_block_boundaries() {
    with_deadline(
        "our_own_frames_round_trip_across_block_boundaries",
        30,
        || {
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
        },
    );
}

/// A frame written without a declared content size still decodes: the size field is optional, and a
/// decoder that required it would refuse frames the reference writes for streams.
#[test]
fn a_frame_without_a_content_size_decodes() {
    with_deadline("a_frame_without_a_content_size_decodes", 30, || {
        let input = datagen::gen_stream(70_000, 0.5, 0.0, 11);
        let frame = wrap(&input, 1, false, false).unwrap();
        assert_eq!(input, decompress(&frame).unwrap());
    });
}

/// Two frames glued together produce both, the way the reference's `-d` does. Stopping after the
/// first would truncate without saying so.
#[test]
fn concatenated_frames_both_decode() {
    with_deadline("concatenated_frames_both_decode", 30, || {
        let first = b"first frame".as_slice();
        let second = datagen::gen_stream(1000, 0.5, 0.0, 5);
        let mut bytes = wrap(first, 1, true, true).unwrap();
        bytes.extend_from_slice(&wrap(&second, 1, true, true).unwrap());

        let mut expected = first.to_vec();
        expected.extend_from_slice(&second);
        assert_eq!(expected, decompress(&bytes).unwrap());
    });
}

/// A skippable frame is skipped and the frame after it still decodes. `LZ4IO` writes these, and a
/// decoder that refused them would break a concatenation the reference accepts.
#[test]
fn a_skippable_frame_is_skipped() {
    with_deadline("a_skippable_frame_is_skipped", 30, || {
        let payload = b"metadata nobody claims";
        let mut bytes = vec![0x50, 0x2a, 0x4d, 0x18];
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(payload);

        let input = b"after the skippable frame".as_slice();
        bytes.extend_from_slice(&wrap(input, 1, true, true).unwrap());
        assert_eq!(input, decompress(&bytes).unwrap().as_slice());
    });
}

/// A checksum that disagrees with the content is an error, not a warning: `-t` has to fail.
#[test]
fn a_corrupt_content_checksum_is_refused() {
    with_deadline("a_corrupt_content_checksum_is_refused", 30, || {
        let input = datagen::gen_stream(4096, 0.5, 0.0, 7);
        let mut frame = wrap(&input, 1, true, true).unwrap();
        let last = frame.len() - 1;
        frame[last] ^= 0xff;
        assert!(matches!(
            decompress(&frame),
            Err(Error::ContentChecksum { .. })
        ));
    });
}

/// Flipping a bit inside the blocks is caught by the block checksum, before the content checksum
/// gets a chance to disagree.
#[test]
fn a_corrupt_block_is_refused() {
    with_deadline("a_corrupt_block_is_refused", 30, || {
        let input = datagen::gen_stream(4096, 0.5, 0.0, 7);
        let mut frame = wrap(&input, 1, true, true).unwrap();
        // Skip the header (magic, FLG, BD, size, header checksum) and the block length, then flip a
        // byte of the compressed block itself.
        let block_start = 4 + 2 + 8 + 1 + 4;
        frame[block_start] ^= 0xff;
        assert!(decompress(&frame).is_err());
    });
}

/// A header whose checksum byte no longer matches is refused. This is the case that catches a
/// decoder that reads FLG and BD but forgets the checksum, which is easy to do because the fields
/// are self-consistent enough to parse.
#[test]
fn a_corrupt_header_is_refused() {
    with_deadline("a_corrupt_header_is_refused", 30, || {
        let input = b"header checksum".as_slice();
        let mut frame = wrap(input, 1, true, true).unwrap();
        // FLG is the byte after the magic.
        frame[4] ^= 0b0001_0000;
        assert!(matches!(
            decompress(&frame),
            Err(Error::HeaderChecksum { .. })
        ));
    });
}

/// A truncated frame is an error and not a panic - the block reads past its end, and a decoder
/// written with slicing would panic here rather than report.
#[test]
fn a_truncated_frame_is_refused() {
    with_deadline("a_truncated_frame_is_refused", 30, || {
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
    });
}

/// An uncompressed block - what the encoder stores when compression would not pay - carries the
/// high bit in its length, and still counts as history for the next block.
#[test]
fn stored_blocks_decode() {
    with_deadline("stored_blocks_decode", 30, || {
        // Pure noise never compresses, so every block is stored raw.
        let input = datagen::gen_buffer(64 * 1024 + 100, 0.0, 0.0, 3);
        let frame = wrap(&input, 1, true, true).unwrap();
        assert_eq!(input, decompress(&frame).unwrap());
    });
}

/// The block decoder reports how much it wrote, and refuses a buffer that is too small instead of
/// writing past it. The reference returns a negative count there; here it is a named error.
#[test]
fn a_block_wider_than_its_buffer_is_refused() {
    with_deadline("a_block_wider_than_its_buffer_is_refused", 30, || {
        let input = datagen::gen_stream(4096, 0.5, 0.0, 7);
        // Take a compressed block out of a frame and decode it into too little space.
        let frame = wrap(&input, 1, false, true).unwrap();
        // magic (4) + FLG/BD (2) + content size (8) + header checksum (1) = 15, then the block length.
        let size = u32::from_le_bytes([frame[15], frame[16], frame[17], frame[18]]) as usize;
        assert!(size & 0x8000_0000 == 0, "this corpus should compress");
        let block = &frame[19..19 + size];
        let mut out = vec![0u8; 16];
        assert!(decompress_block(block, &mut out).is_err());
    });
}

/// The frame's blocks, with their headers stripped: enough to feed the block decoder directly.
struct Block<'a> {
    raw: bool,
    payload: &'a [u8],
}

fn blocks_of(frame: &[u8]) -> Vec<Block<'_>> {
    let flags = frame[4];
    let mut at = 4 + 2;
    if flags & 0b1000 != 0 {
        at += 8;
    }
    at += 1; // header checksum
    let mut blocks = Vec::new();
    loop {
        let size = u32::from_le_bytes([frame[at], frame[at + 1], frame[at + 2], frame[at + 3]]);
        at += 4;
        if size == 0 {
            return blocks;
        }
        let raw = size & 0x8000_0000 != 0;
        let length = (size & 0x7fff_ffff) as usize;
        blocks.push(Block {
            raw,
            payload: &frame[at..at + length],
        });
        at += length;
        if flags & 0b1_0000 != 0 {
            at += 4; // per-block checksum, which this layer does not write
        }
    }
}

/// A canary that a decoder which reported the wrong length, or wrote one byte too far, cannot pass.
///
/// `decompress_block` promises the caller keeps the first `n` bytes and that nothing beyond them is
/// touched. `fuzzer.c` checks the same promise with `decodedBuffer[targetSize] != sentinel`; here
/// the buffer is larger than the block and every byte past `n` is checked, which is the stronger
/// form and does not need a separate target-size parameter.
#[test]
fn a_block_touches_only_the_bytes_it_reports() {
    with_deadline("a_block_touches_only_the_bytes_it_reports", 30, || {
        const CANARY: u8 = 0xa5;
        for (size, probability, seed) in [
            (4096usize, 0.5, 7u32),
            (65_537, 0.5, 7),
            (200_000, 0.7, 7),
            (1_048_576, 0.5, 11),
        ] {
            let input = datagen::gen_stream(size as u64, probability, 0.0, seed);
            let frame = wrap(&input, 1, false, true).unwrap();
            let blocks = blocks_of(&frame);
            let mut expected_at = 0usize;
            let mut history: Vec<u8> = Vec::new();

            for (index, block) in blocks.iter().enumerate() {
                let mut out = vec![CANARY; size + 64];
                let written = if block.raw {
                    out[..block.payload.len()].copy_from_slice(block.payload);
                    block.payload.len()
                } else if history.is_empty() {
                    decompress_block(block.payload, &mut out).unwrap()
                } else {
                    decompress_block_using_dict(block.payload, &mut out, &history).unwrap()
                };

                assert_eq!(
                    &out[..written],
                    &input[expected_at..expected_at + written],
                    "block {} of a {} byte frame decoded to the wrong bytes",
                    index,
                    size
                );
                assert!(
                    out[written..].iter().all(|byte| *byte == CANARY),
                    "block {} of a {} byte frame wrote past the {} bytes it reported",
                    index,
                    size,
                    written
                );

                // The reported length is also the exact capacity the block fits in.
                if !block.raw {
                    let mut exact = vec![0u8; written];
                    let fitted = if history.is_empty() {
                        decompress_block(block.payload, &mut exact)
                    } else {
                        decompress_block_using_dict(block.payload, &mut exact, &history)
                    };
                    assert_eq!(
                        fitted,
                        Ok(written),
                        "block {} does not fit the buffer it said it needs",
                        index
                    );
                }

                expected_at += written;
                history.extend_from_slice(&out[..written]);
                if history.len() > 64 * 1024 {
                    history.drain(..history.len() - 64 * 1024);
                }
            }
            assert_eq!(
                expected_at,
                input.len(),
                "the blocks did not cover the input"
            );
        }
    });
}

/// One byte less than the block needs is an error, not a truncated write: `LZ4_decompress_safe`
/// answers a negative count, and `-t` has to fail rather than report success.
#[test]
fn a_block_one_byte_short_is_refused() {
    with_deadline("a_block_one_byte_short_is_refused", 30, || {
        let input = datagen::gen_stream(4096, 0.5, 0.0, 7);
        let frame = wrap(&input, 1, false, true).unwrap();
        let block = blocks_of(&frame)
            .into_iter()
            .find(|block| !block.raw)
            .expect("the corpus should compress");
        let needed = decompress_block(block.payload, &mut vec![0u8; input.len() + 16]).unwrap();
        assert!(needed > 0);
        let mut short = vec![0u8; needed - 1];
        assert!(decompress_block(block.payload, &mut short).is_err());
    });
}

/// Block sizes drawn from a PRNG instead of `datagen`'s fixed seeds: the generator's sizes are
/// deterministic, so a boundary bug at some unrelated length can hide behind them. The contents
/// are built by occasionally repeating an earlier byte pattern, so most blocks compress.
#[test]
fn random_block_sizes_round_trip() {
    with_deadline("random_block_sizes_round_trip", 30, || {
        fn next(state: &mut u64) -> u64 {
            // xorshift64*, seeded once per run.
            *state ^= *state >> 12;
            *state ^= *state << 25;
            *state ^= *state >> 27;
            state.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..24 {
            let size = (next(&mut state) % 262_144) as usize;
            let mut input = Vec::with_capacity(size);
            while input.len() < size {
                if !input.is_empty() && !next(&mut state).is_multiple_of(3) {
                    let distance = 1 + (next(&mut state) as usize) % input.len().min(8192);
                    let run = 1 + (next(&mut state) as usize) % 64;
                    for _ in 0..run.min(size - input.len()) {
                        let byte = input[input.len() - distance];
                        input.push(byte);
                    }
                } else {
                    let run = 1 + (next(&mut state) as usize) % 32;
                    for _ in 0..run.min(size - input.len()) {
                        input.push((next(&mut state) >> 24) as u8);
                    }
                }
            }
            for checksum in [true, false] {
                let frame = wrap(&input, 1, checksum, true).unwrap();
                assert_eq!(
                    input,
                    decompress(&frame).unwrap_or_else(|error| panic!(
                        "{} bytes, checksum {}: {}",
                        size, checksum, error
                    )),
                    "{} bytes, checksum {}",
                    size,
                    checksum
                );
            }
        }
    });
}

/// `frametest.c` feeds `LZ4F_decompress` a few bytes at a time, so every partial state is visited.
/// There is no streaming entry point here - `decompress` takes the whole frame as a slice - so the
/// property that survives is the one that matters for `-t`: no proper prefix of a valid frame may
/// decode. What cannot be ported is stated in `docs/tests-from-upstream.md`.
#[test]
fn every_prefix_of_a_frame_is_refused() {
    with_deadline("every_prefix_of_a_frame_is_refused", 30, || {
        let input = datagen::gen_stream(600, 0.5, 0.0, 3);
        // No content checksum: the frame's own structure (magic, block, end mark, content size) is what
        // this test pins, so a truncation cannot be caught by a checksum that happens to disagree.
        let frame = wrap(&input, 1, false, true).unwrap();
        for cut in 1..frame.len() {
            assert!(
                decompress(&frame[..cut]).is_err(),
                "a frame cut to {} of {} bytes decoded",
                cut,
                frame.len()
            );
        }
    });
}

/// A frame that names a dictionary is refused by id, not decoded as if the dictionary were absent.
///
/// This is the explicit decision for `LZ4_loadDict`: the reference zstd passes `NULL` options to
/// `LZ4F_decompress`, so it never supplies one either; the difference is that here the frame's
/// own promise is checked instead of being silently ignored. The block layer still supports
/// history (`decompress_block_using_dict`), which is what linked blocks use.
#[test]
fn a_frame_naming_a_dictionary_is_refused_by_id() {
    with_deadline("a_frame_naming_a_dictionary_is_refused_by_id", 30, || {
        use std::hash::Hasher;

        let input = b"a frame whose header promises a dictionary".as_slice();
        let mut frame = wrap(input, 1, false, true).unwrap();
        let has_size = frame[4] & 0b1000 != 0;
        let checksum_at = 4 + 2 + if has_size { 8 } else { 0 };
        let id = 0x1234_5678u32;
        frame.splice(checksum_at..checksum_at, id.to_le_bytes());
        frame[4] |= 0b0000_0001; // FLG.DictID
        let mut hasher = twox_hash::XxHash32::with_seed(0);
        hasher.write(&frame[4..checksum_at + 4]);
        frame[checksum_at + 4] = (hasher.finish() >> 8) as u8;

        match decompress(&frame) {
            Err(Error::DictionaryNotSupported { id: named }) => assert_eq!(named, id),
            other => panic!("expected a named dictionary refusal, got {:?}", other),
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Boundary and contract tests added for the mutation-debt pass on `decoding/lz4/mod.rs`.
//
// The tests above mostly drive the decoder through frames this crate wrote. The ones below pin
// the places those frames never reach: the exact error text, the legacy container, the skippable
// length boundary, block-size table entries 5..7, block checksums, independent blocks, the final
// sequence reserve and the dictionary split. Each assertion carries exact bytes or an exact
// `Error`, so changing one comparison or constant changes a test result rather than the shape of
// an opaque failure.
// ---------------------------------------------------------------------------------------------

use ruzstd::decoding::lz4::{starts_with_frame, LEGACY_MAGIC, MAGIC};

fn xxh32(data: &[u8]) -> u32 {
    use std::hash::Hasher;
    let mut hasher = twox_hash::XxHash32::with_seed(0);
    hasher.write(data);
    hasher.finish() as u32
}

/// A block whose only sequence is a literal run; valid by construction.
fn literal_only_block(bytes: &[u8]) -> Vec<u8> {
    let mut block = Vec::new();
    let len = bytes.len();
    if len >= 15 {
        block.push(0xf0);
        let mut rest = len - 15;
        while rest >= 255 {
            block.push(255);
            rest -= 255;
        }
        block.push(rest as u8);
    } else {
        block.push((len as u8) << 4);
    }
    block.extend_from_slice(bytes);
    block
}

/// A frame header with the given FLG/BD and optional content size/dictionary id.
fn frame_header(flg: u8, bd: u8, content_size: Option<u64>, dict_id: Option<u32>) -> Vec<u8> {
    let mut covered = vec![flg, bd];
    if let Some(size) = content_size {
        covered.extend_from_slice(&size.to_le_bytes());
    }
    if let Some(id) = dict_id {
        covered.extend_from_slice(&id.to_le_bytes());
    }
    let checksum = (xxh32(&covered) >> 8) as u8;
    let mut header = MAGIC.to_vec();
    header.extend_from_slice(&covered);
    header.push(checksum);
    header
}

#[test]
fn lz4_error_display_matches_the_exact_text() {
    with_deadline("lz4_error_display_matches_the_exact_text", 30, || {
        let cases = [
        (
            Error::TruncatedInput { at: 7 },
            "lz4: input ended at byte 7",
        ),
        (
            Error::NotAFrame { magic: 0xefbe_adde },
            "lz4: not an lz4 frame (magic 0xefbeadde)",
        ),
        (
            Error::OutputTooSmall {
                needed: 3,
                capacity: 2,
            },
            "lz4: a sequence needs 3 bytes of output, the buffer holds 2",
        ),
        (
            Error::OffsetOutsideBuffers {
                offset: 5,
                available: 2,
            },
            "lz4: match offset 5 reaches past the 2 bytes available",
        ),
        (
            Error::Malformed,
            "lz4: malformed block (a sequence starts too close to the end, or a length overruns the input)",
        ),
        (
            Error::InvalidHeader { flg: 0x04, bd: 0x40 },
            "lz4: invalid frame header (FLG 0b00000100, BD 0b01000000)",
        ),
        (
            Error::HeaderChecksum {
                stored: 0x05,
                calculated: 0xab,
            },
            "lz4: header checksum mismatch: frame stores 0x05, header is 0xab",
        ),
        (
            Error::BlockChecksum {
                stored: 1,
                calculated: 2,
            },
            "lz4: block checksum mismatch: frame stores 0x00000001, block is 0x00000002",
        ),
        (
            Error::ContentChecksum {
                stored: 3,
                calculated: 4,
            },
            "lz4: content checksum mismatch: frame stores 0x00000003, content is 0x00000004",
        ),
        (
            Error::ContentSizeMismatch {
                stored: 10,
                decoded: 4,
            },
            "lz4: frame announces 10 bytes, the blocks decode to 4",
        ),
        (
            Error::DictionaryNotSupported { id: 42 },
            "lz4: dictionary 42 is needed and this crate has no lz4 dictionaries",
        ),
        (
            Error::BlockTooLarge {
                size: 100,
                maximum: 64,
            },
            "lz4: block of 100 bytes exceeds the frame's maximum of 64",
        ),
    ];
        for (error, expected) in cases {
            assert_eq!(expected, error.to_string(), "{error:?}");
        }
    });
}

#[test]
fn starts_with_frame_accepts_only_the_magic_prefixes() {
    with_deadline(
        "starts_with_frame_accepts_only_the_magic_prefixes",
        30,
        || {
            assert!(starts_with_frame(&MAGIC));
            assert!(starts_with_frame(&LEGACY_MAGIC));
            assert!(starts_with_frame(&[0x50, 0x2a, 0x4d, 0x18]));
            assert!(starts_with_frame(&[0x5f, 0x2a, 0x4d, 0x18]));
            assert!(starts_with_frame(&[0x04, 0x22, 0x4d, 0x18, 0x00]));

            assert!(!starts_with_frame(&[]));
            assert!(!starts_with_frame(&[0x04, 0x22, 0x4d]));
            assert!(!starts_with_frame(&[0x60, 0x2a, 0x4d, 0x18]));
            assert!(!starts_with_frame(&[0x50, 0x00, 0x4d, 0x18]));
            assert!(!starts_with_frame(&[0x50, 0x2a, 0x00, 0x18]));
            assert!(!starts_with_frame(&[0xde, 0xad, 0xbe, 0xef]));
        },
    );
}

#[test]
fn block_decoder_handles_empty_and_malformed_boundaries() {
    with_deadline(
        "block_decoder_handles_empty_and_malformed_boundaries",
        30,
        || {
            // The empty block is the single zero byte, and only into a zero-sized output.
            assert_eq!(Ok(0), decompress_block(&[0], &mut []));
            assert_eq!(
                Err(Error::OutputTooSmall {
                    needed: 1,
                    capacity: 0
                }),
                decompress_block(&[1], &mut [])
            );
            assert_eq!(
                Err(Error::OutputTooSmall {
                    needed: 1,
                    capacity: 0
                }),
                decompress_block(&[0x10], &mut [])
            );
            assert_eq!(
                Err(Error::TruncatedInput { at: 0 }),
                decompress_block(&[], &mut [0u8; 1])
            );

            // A short literal run, a run whose length uses the 15-extended encoding, and exact capacity.
            let mut out = [0u8; 32];
            let lit = literal_only_block(b"abc");
            assert_eq!(Ok(3), decompress_block(&lit, &mut out));
            assert_eq!(&out[..3], b"abc");

            let fifteen = literal_only_block(&[b'z'; 15]);
            let mut out15 = [0u8; 32];
            assert_eq!(Ok(15), decompress_block(&fifteen, &mut out15));
            assert!(out15[..15].iter().all(|byte| *byte == b'z'));

            let exact = [0x30, b'a', b'b', b'c'];
            let mut out3 = [0u8; 3];
            assert_eq!(Ok(3), decompress_block(&exact, &mut out3));
            assert_eq!(&out3, b"abc");

            // Final literal run with bytes left over is malformed, not a truncated success.
            let trailing = [0x10, b'x', b'y', b'z'];
            let mut out32 = [0u8; 32];
            assert_eq!(
                Err(Error::Malformed),
                decompress_block(&trailing, &mut out32)
            );

            // A literal run larger than the destination is malformed too.
            let too_many = [0x30, b'a', b'b', b'c'];
            let mut out2 = [0u8; 2];
            assert_eq!(
                Err(Error::Malformed),
                decompress_block(&too_many, &mut out2)
            );
        },
    );
}

#[test]
fn block_decoder_enforces_the_last_sequence_reserve_and_length_chains() {
    with_deadline(
        "block_decoder_enforces_the_last_sequence_reserve_and_length_chains",
        30,
        || {
            // remaining == LAST_SEQUENCE_RESERVE (8): the sequence is a match, not a final literal run.
            let valid = [0x14, b'x', 1, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut out = [0u8; 14];
            assert_eq!(Ok(14), decompress_block(&valid, &mut out));
            assert_eq!(&out, b"xxxxxxxxx!!!!!");

            // remaining == 7 and == 6: the final-literal branch sees bytes after the literals.
            let seven = [0x14, b'x', 1, 0, 0x40, b'a', b'b', b'c', b'd'];
            let mut big = [0u8; 64];
            assert_eq!(Err(Error::Malformed), decompress_block(&seven, &mut big));
            let six = [0x14, b'x', 1, 0, 0x30, b'a', b'b', b'c'];
            assert_eq!(Err(Error::Malformed), decompress_block(&six, &mut big));

            // A match-length chain byte leaves 9 bytes after the literals, so the reserve check must
            // pass and the match length is 15 + 1 + MINMATCH = 20.
            let chained = [0x1f, b'x', 1, 0, 1, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut out26 = [0u8; 26];
            assert_eq!(Ok(26), decompress_block(&chained, &mut out26));
            assert!(out26[..21].iter().all(|byte| *byte == b'x'));
            assert_eq!(&out26[21..], b"!!!!!");
        },
    );
}

#[test]
fn block_decoder_enforces_match_offset_and_dictionary_boundaries() {
    with_deadline(
        "block_decoder_enforces_match_offset_and_dictionary_boundaries",
        30,
        || {
            // Zero offset is refused with the exact availability (op + dictionary length).
            let zero = [0x14, b'x', 0, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut big = [0u8; 64];
            assert_eq!(
                Err(Error::OffsetOutsideBuffers {
                    offset: 0,
                    available: 6
                }),
                decompress_block_using_dict(&zero, &mut big, b"abcde")
            );

            // Offset one past the dictionary is refused, not clamped.
            let past = [0x14, b'x', 7, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            assert_eq!(
                Err(Error::OffsetOutsideBuffers {
                    offset: 7,
                    available: 6
                }),
                decompress_block_using_dict(&past, &mut big, b"abcde")
            );

            // Offset == op + dictionary length is the outermost legal dictionary position.
            let boundary = [0x00, 5, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut out16 = [0u8; 16];
            assert_eq!(
                Ok(9),
                decompress_block_using_dict(&boundary, &mut out16, b"abcde")
            );
            assert_eq!(&out16[..9], b"abcd!!!!!");

            // Partial dictionary copy followed by the repeating tail from the block start.
            let partial = [0x04, 5, 0, 0x50, b'Z', b'Z', b'Z', b'Z', b'Z'];
            let mut out13 = [0u8; 13];
            assert_eq!(
                Ok(13),
                decompress_block_using_dict(&partial, &mut out13, b"hello")
            );
            assert_eq!(&out13, b"hellohelZZZZZ");

            // The same block in a buffer that stops one byte before the final literal run needs is
            // refused by the dictionary branch's own LASTLITERALS check.
            let long = [0x0f, 5, 0, 1, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut out19 = [0u8; 19];
            assert_eq!(
                Err(Error::Malformed),
                decompress_block_using_dict(&long, &mut out19, b"hello")
            );
        },
    );
}

#[test]
fn block_decoder_enforces_match_length_and_tail_restrictions() {
    with_deadline(
        "block_decoder_enforces_match_length_and_tail_restrictions",
        30,
        || {
            // A match ending exactly at the last five bytes of an exact-capacity output is legal; a
            // buffer with a couple of spare bytes keeps it legal while exercising the other comparison.
            let block = [0x14, b'x', 1, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut exact = [0u8; 14];
            assert_eq!(Ok(14), decompress_block(&block, &mut exact));
            assert_eq!(&exact, b"xxxxxxxxx!!!!!");
            let mut spare = [0u8; 16];
            assert_eq!(Ok(14), decompress_block(&block, &mut spare));
            assert_eq!(&spare[..14], b"xxxxxxxxx!!!!!");

            // after_literals + MFLIMIT == oend: the sequence is still a match, not a final literal run.
            let mflimit_boundary = [0x13, b'x', 1, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut exact13 = [0u8; 13];
            assert_eq!(Ok(13), decompress_block(&mflimit_boundary, &mut exact13));
            assert_eq!(&exact13, b"xxxxxxxx!!!!!");

            // A destination one byte narrower than MFLIMIT makes the final literal branch trigger while
            // bytes remain after the literals: malformed before the offset is even read.
            let output_bound = [0x14, b'x', 0, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut out12 = [0u8; 12];
            assert_eq!(
                Err(Error::Malformed),
                decompress_block(&output_bound, &mut out12)
            );

            // A match long enough to overrun a small destination is refused by the safeguard.
            let wider = [0x1c, b'x', 1, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut small = [0u8; 13];
            assert_eq!(Err(Error::Malformed), decompress_block(&wider, &mut small));

            // The match-length length chain keeps the last five bytes for literals: with a 255 chain
            // crossing the limit, the decoder reports the exact byte where it stopped.
            let chain = [0x1f, b'x', 1, 0, 255, 255, 255, 0, 0, 0];
            let mut big = [0u8; 64];
            assert_eq!(
                Err(Error::TruncatedInput { at: 7 }),
                decompress_block(&chain, &mut big)
            );
        },
    );
}

#[test]
fn block_decoder_copies_overlapping_matches() {
    with_deadline("block_decoder_copies_overlapping_matches", 30, || {
        // A run of 20 bytes at distance 1, into the exact output capacity.
        let run_block = [0x1f, b'a', 1, 0, 1, 0x50, b'b', b'b', b'b', b'b', b'b'];
        let mut run_out = [0u8; 26];
        let run_result = decompress_block(&run_block, &mut run_out);
        assert_eq!(Ok(26), run_result);
        assert!(run_out[..21].iter().all(|byte| *byte == b'a'));
        assert_eq!(&run_out[21..], b"bbbbb");

        // A 14-byte match at distance 4: the doubling chunk copy must preserve the four-byte phase.
        let pattern_block = [
            0x4a, b'a', b'b', b'c', b'd', 4, 0, 0x50, b'!', b'!', b'!', b'!', b'!',
        ];
        let mut pattern_out = [0u8; 23];
        let pattern_result = decompress_block(&pattern_block, &mut pattern_out);
        assert_eq!(Ok(23), pattern_result);
        assert_eq!(&pattern_out, b"abcdabcdabcdabcdab!!!!!");
    });
}

#[test]
fn frame_decoder_supports_every_block_size_and_reports_oversize() {
    with_deadline(
        "frame_decoder_supports_every_block_size_and_reports_oversize",
        30,
        || {
            for (nibble, maximum) in [
                (4u8, 64usize * 1024),
                (5, 256 * 1024),
                (6, 1024 * 1024),
                (7, 4 * 1024 * 1024),
            ] {
                let bd = nibble << 4;
                let mut empty = frame_header(0x40, bd, None, None);
                empty.extend_from_slice(&0u32.to_le_bytes());
                assert_eq!(
                    Ok(Vec::new()),
                    decompress(&empty),
                    "BD nibble {nibble} must be a valid block-size code"
                );

                let mut oversized = frame_header(0x40, bd, None, None);
                oversized.extend_from_slice(&((maximum + 1) as u32).to_le_bytes());
                assert_eq!(
                    Err(Error::BlockTooLarge {
                        size: maximum + 1,
                        maximum
                    }),
                    decompress(&oversized),
                    "BD nibble {nibble} maximum"
                );
            }

            // A raw block of exactly the frame's maximum (64 KiB for BD 0x40) is legal.
            let payload = vec![0x5a; 64 * 1024];
            let mut frame = frame_header(0x40, 0x40, None, None);
            frame.extend_from_slice(&(0x8000_0000u32 | payload.len() as u32).to_le_bytes());
            frame.extend_from_slice(&payload);
            frame.extend_from_slice(&0u32.to_le_bytes());
            assert_eq!(Ok(payload), decompress(&frame));

            // Invalid version, reserved bits, and reserved BD values are all named.
            for (flg, bd) in [
                (0x80, 0x40),
                (0x42, 0x40),
                (0x40, 0x30),
                (0x40, 0x80),
                (0x40, 0x41),
            ] {
                let mut frame = MAGIC.to_vec();
                frame.extend_from_slice(&[flg, bd]);
                assert_eq!(
                    Err(Error::InvalidHeader { flg, bd }),
                    decompress(&frame),
                    "FLG {flg:#04x} BD {bd:#04x}"
                );
            }
        },
    );
}

#[test]
fn frame_decoder_checks_block_checksums_and_block_independence() {
    with_deadline(
        "frame_decoder_checks_block_checksums_and_block_independence",
        30,
        || {
            // Block checksum flag (0x10): a raw block, its checksum, then the end mark.
            let payload = b"hello";
            let block_checksum = xxh32(payload);
            let mut frame = frame_header(0x50, 0x40, None, None);
            frame.extend_from_slice(&(0x8000_0000u32 | payload.len() as u32).to_le_bytes());
            frame.extend_from_slice(payload);
            frame.extend_from_slice(&block_checksum.to_le_bytes());
            frame.extend_from_slice(&0u32.to_le_bytes());
            assert_eq!(Ok(payload.to_vec()), decompress(&frame));

            let wrong = block_checksum ^ 1;
            let mut bad = frame_header(0x50, 0x40, None, None);
            bad.extend_from_slice(&(0x8000_0000u32 | payload.len() as u32).to_le_bytes());
            bad.extend_from_slice(payload);
            bad.extend_from_slice(&wrong.to_le_bytes());
            bad.extend_from_slice(&0u32.to_le_bytes());
            assert_eq!(
                Err(Error::BlockChecksum {
                    stored: wrong,
                    calculated: block_checksum
                }),
                decompress(&bad)
            );

            // Block independence (0x20): the second block must decode without the first block's history,
            // so an offset into that history is refused even though the bytes are present.
            let second = [0x00, 5, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut independent = frame_header(0x60, 0x40, None, None);
            independent.extend_from_slice(&(0x8000_0000u32 | 5).to_le_bytes());
            independent.extend_from_slice(payload);
            independent.extend_from_slice(&(second.len() as u32).to_le_bytes());
            independent.extend_from_slice(&second);
            independent.extend_from_slice(&0u32.to_le_bytes());
            assert_eq!(
                Err(Error::OffsetOutsideBuffers {
                    offset: 5,
                    available: 0
                }),
                decompress(&independent)
            );

            // Linked blocks (independence clear): the second block's offset 8 reaches the whole eight
            // bytes of the first block's history, including byte zero.
            let linked_first = b"abcdefgh";
            let linked_second = [0x00, 8, 0, 0x50, b'!', b'!', b'!', b'!', b'!'];
            let mut linked = frame_header(0x40, 0x40, None, None);
            linked.extend_from_slice(&(0x8000_0000u32 | linked_first.len() as u32).to_le_bytes());
            linked.extend_from_slice(linked_first);
            linked.extend_from_slice(&(linked_second.len() as u32).to_le_bytes());
            linked.extend_from_slice(&linked_second);
            linked.extend_from_slice(&0u32.to_le_bytes());
            assert_eq!(Ok(b"abcdefghabcd!!!!!".to_vec()), decompress(&linked));
        },
    );
}

#[test]
fn decompress_handles_skippable_and_truncated_inputs() {
    with_deadline(
        "decompress_handles_skippable_and_truncated_inputs",
        30,
        || {
            // Empty input has no frames and is a successful empty decode.
            assert_eq!(Ok(Vec::new()), decompress(&[]));

            // A skippable frame whose payload ends exactly at the end of the input is accepted.
            let payload = b"abc";
            let mut skippable = vec![0x50, 0x2a, 0x4d, 0x18];
            skippable.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            skippable.extend_from_slice(payload);
            assert_eq!(Ok(Vec::new()), decompress(&skippable));

            // A skippable frame whose declared payload is longer than the input is truncated at pos + 8.
            let mut short = vec![0x50, 0x2a, 0x4d, 0x18];
            short.extend_from_slice(&10u32.to_le_bytes());
            assert_eq!(Err(Error::TruncatedInput { at: 8 }), decompress(&short));

            // Fewer than four bytes cannot name a magic.
            assert_eq!(
                Err(Error::TruncatedInput { at: 0 }),
                decompress(&[0x04, 0x22, 0x4d])
            );

            // Unknown magic reports the word it saw.
            assert_eq!(
                Err(Error::NotAFrame { magic: 0xefbe_adde }),
                decompress(&[0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0])
            );
        },
    );
}

#[test]
fn legacy_frames_decode_and_enforce_the_eight_mib_limit() {
    with_deadline(
        "legacy_frames_decode_and_enforce_the_eight_mib_limit",
        30,
        || {
            const LIMIT: usize = 8 * 1024 * 1024;

            // The first guarded call decodes zero bytes: if the function-level `Ok(0)` mutant loops,
            // it loops without growing the output vector.
            let mut empty = LEGACY_MAGIC.to_vec();
            empty.extend_from_slice(&1u32.to_le_bytes());
            empty.push(0);
            empty.extend_from_slice(&0u32.to_le_bytes());
            assert_eq!(Ok(Vec::new()), decompress(&empty));

            // One literal-only block, followed by a modern frame: the legacy decoder must return the
            // exact position of its end mark, or the following frame is lost.
            let block = literal_only_block(b"hello");
            let mut frame = LEGACY_MAGIC.to_vec();
            frame.extend_from_slice(&(block.len() as u32).to_le_bytes());
            frame.extend_from_slice(&block);
            frame.extend_from_slice(&0u32.to_le_bytes());
            frame.extend_from_slice(&wrap(b"!", 1, false, true).unwrap());
            let mut expected = b"hello".to_vec();
            expected.extend_from_slice(b"!");
            assert_eq!(Ok(expected), decompress(&frame));

            // Two legacy blocks decode in order.
            let first = literal_only_block(b"abc");
            let second = literal_only_block(b"def");
            let mut frame = LEGACY_MAGIC.to_vec();
            for block in [&first, &second] {
                frame.extend_from_slice(&(block.len() as u32).to_le_bytes());
                frame.extend_from_slice(block);
            }
            frame.extend_from_slice(&0u32.to_le_bytes());
            assert_eq!(Ok(b"abcdef".to_vec()), decompress(&frame));

            // One byte over the 8 MiB block ceiling is refused with that exact maximum.
            let too_big = LIMIT + 1;
            let mut frame = LEGACY_MAGIC.to_vec();
            frame.extend_from_slice(&(too_big as u32).to_le_bytes());
            assert_eq!(
                Err(Error::BlockTooLarge {
                    size: too_big,
                    maximum: LIMIT
                }),
                decompress(&frame)
            );

            // Exactly 8 MiB is within the limit, so the missing payload is a truncation at byte 8.
            let mut frame = LEGACY_MAGIC.to_vec();
            frame.extend_from_slice(&(LIMIT as u32).to_le_bytes());
            assert_eq!(Err(Error::TruncatedInput { at: 8 }), decompress(&frame));
        },
    );
}
