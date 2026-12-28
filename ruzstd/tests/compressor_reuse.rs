//! A compressor reused for a second frame writes the same bytes as a fresh one.
//!
//! `bench <level> warm` - and `zstd -b` on the other side - reuse one compressor for every
//! iteration, and a real caller that compresses several documents does the same. Frame state that
//! survives a reset (the match window, its tables, the entropy history) must therefore not leak
//! into the next frame: the second frame has to be byte-identical to the frame a compressor that
//! has never seen anything would write. This test pins that for the dfast row (level 3), on the
//! same input twice and then on a different input, whose separator positions must not be reused
//! from the first frame's history.
#![cfg(feature = "std")]

use std::io::Cursor;

use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::{CompressionLevel, FrameCompressor, MatchGeneratorDriver};

type Compressor = FrameCompressor<Cursor<Vec<u8>>, Vec<u8>, MatchGeneratorDriver>;

/// A text-like input: words drawn from a small vocabulary, so dfast finds real matches, with
/// enough variation that the two inputs do not share a literal histogram.
fn text(seed: u32, len: usize) -> Vec<u8> {
    const WORDS: &[&str] = &[
        "Unicode",
        "System Access",
        "MinimumPasswordAge",
        "LockoutBadCount",
        "registry",
        "policy",
        "administrator",
        "domain",
        "account",
        "template",
        "security",
        "audit",
    ];
    let mut state = seed;
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        out.extend_from_slice(WORDS[(state >> 16) as usize % WORDS.len()].as_bytes());
        out.push(match (state >> 8) & 3 {
            0 => b'=',
            1 => b' ',
            2 => b'\n',
            _ => b';',
        });
    }
    out.truncate(len);
    out
}

fn fresh_frame(level: CompressionLevel, data: &[u8]) -> Vec<u8> {
    let mut compressor = FrameCompressor::with_source_size(level, data.len() as u64);
    compressor.set_source(Cursor::new(data.to_vec()));
    compressor.set_drain(Vec::new());
    compressor.compress();
    compressor.take_drain().unwrap()
}

fn next_frame(compressor: &mut Compressor, data: &[u8]) -> Vec<u8> {
    compressor.set_source(Cursor::new(data.to_vec()));
    compressor.set_drain(Vec::new());
    compressor.compress();
    compressor.take_drain().unwrap()
}

fn round_trips(frame: &[u8], expected: &[u8]) {
    let mut decoder = StreamingDecoder::new(Cursor::new(frame.to_vec())).unwrap();
    let mut decoded = Vec::new();
    std::io::Read::read_to_end(&mut decoder, &mut decoded).unwrap();
    assert_eq!(decoded, expected);
}

#[test]
fn a_reused_compressor_writes_the_frame_a_fresh_one_writes() {
    let level = CompressionLevel::numeric(3);
    let first = text(7, 4096);
    let second = text(19, 4096);

    let fresh_first = fresh_frame(level, &first);
    let fresh_second = fresh_frame(level, &second);

    let mut compressor = FrameCompressor::with_source_size(level, first.len() as u64);
    let warmup = next_frame(&mut compressor, &first);
    let repeated = next_frame(&mut compressor, &first);
    let after = next_frame(&mut compressor, &second);

    assert_eq!(
        warmup, fresh_first,
        "the first frame of a reused compressor"
    );
    assert_eq!(repeated, fresh_first, "the same input a second time");
    assert_eq!(after, fresh_second, "a different input after the first");
    round_trips(&warmup, &first);
    round_trips(&repeated, &first);
    round_trips(&after, &second);
}

/// With the input shorter than the window, two frames cannot share a match: the second frame's
/// history begins at its first byte. A stale table entry from the first frame would be rejected by
/// the frame's low bound, and if it were not, this input - which repeats the first frame's tail -
/// would find a match across the frame boundary and the frame would differ from the fresh one.
#[test]
fn a_frame_does_not_match_into_the_previous_frame() {
    let level = CompressionLevel::numeric(3);
    // All three inputs have the same length, so one pledged size is honest for all of them -
    // a compressor cannot be reused across sizes without re-pledging, and that is the caller's
    // rule, not the encoder's.
    let first = text(3, 1024);
    let second = text(11, 1024);
    // The third input opens with the second frame's own tail, repeated: a stale table entry that
    // pointed into the previous frame would find that match immediately.
    let tail = second[512..].to_vec();
    let third = [tail.clone(), tail].concat();

    let mut compressor = FrameCompressor::with_source_size(level, first.len() as u64);
    let warmup = next_frame(&mut compressor, &first);
    let _ = next_frame(&mut compressor, &second);
    let after = next_frame(&mut compressor, &third);

    assert_eq!(warmup, fresh_frame(level, &first));
    assert_eq!(after, fresh_frame(level, &third));
    round_trips(&after, &third);

    // The same input compressed ten times stays one frame: a table entry that wrapped or a
    // position that drifted would show up as a different frame on one of the repeats.
    for run in 0..10 {
        assert_eq!(
            next_frame(&mut compressor, &third),
            fresh_frame(level, &third),
            "repeat {run}"
        );
    }
}

/// A frame of several blocks, so the kept window is exercised across a block boundary and a
/// trim, not just at the first block.
#[test]
fn a_multi_block_frame_survives_the_reuse() {
    let level = CompressionLevel::numeric(3);
    let data = text(23, 400_000);

    let mut compressor = FrameCompressor::with_source_size(level, data.len() as u64);
    let warmup = next_frame(&mut compressor, &data);
    let repeated = next_frame(&mut compressor, &data);

    assert_eq!(warmup, fresh_frame(level, &data));
    assert_eq!(repeated, fresh_frame(level, &data));
    round_trips(&repeated, &data);
}
