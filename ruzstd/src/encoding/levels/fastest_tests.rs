use alloc::vec::Vec;

use super::fastest::is_rle;
use crate::encoding::{compress_to_vec, CompressionLevel};

#[test]
fn fastest_does_not_expand_incompressible_blocks_past_raw_size() {
    assert_fastest_does_not_exceed_raw(8 * 1024);
}

#[test]
fn fastest_does_not_expand_incompressible_max_size_blocks() {
    assert_fastest_does_not_exceed_raw(128 * 1024);
}

fn assert_fastest_does_not_exceed_raw(len: usize) {
    let data = xorshift(len);
    let raw = compress_to_vec(data.as_slice(), CompressionLevel::Uncompressed);
    let fastest = compress_to_vec(data.as_slice(), CompressionLevel::Fastest);

    assert!(
        fastest.len() <= raw.len(),
        "fastest output should not exceed raw frame size for {len} bytes: {} > {}",
        fastest.len(),
        raw.len()
    );
}

/// Each block is decided on its own: random bytes become a raw block, text becomes a compressed
/// one, and a run of zeros becomes RLE - unless that run is the frame's first block.
///
/// This is the property that keeps a pathological descriptor from growing: the decision
/// is per block and made after compressing, not per frame from a guess about the input.
///
/// With one exception, and it is the reference's own: the frame's **first** block is never RLE
/// (`!zc->isFirstBlock` in `ZSTD_compressBlock_internal`), so 128 KiB of zeros opens this frame
/// compressed. Verified against the reference binary, which writes a single 9-byte compressed
/// block for 131 072 zero bytes at levels 1 and 19 - an RLE block there would have been four
/// bytes. This test used to assert the RLE block that the port used to write, which is how the
/// divergence survived: it agreed with the encoder instead of with the reference.
#[test]
fn block_types_are_chosen_per_block() {
    let mut data = Vec::new();
    data.extend(core::iter::repeat_n(0u8, 128 * 1024));
    data.extend(xorshift(128 * 1024));
    data.extend(core::iter::repeat_n(b"hello world ".as_slice(), 4000).flatten());

    let frame = compress_to_vec(data.as_slice(), CompressionLevel::Fastest);
    let kinds = block_types(&frame);

    assert_eq!(kinds.len(), 3, "expected three blocks, got {kinds:?}");
    assert_eq!(
        kinds[0],
        BlockKind::Compressed,
        "the first block must not be RLE"
    );
    assert_eq!(kinds[1], BlockKind::Raw, "random bytes should stay raw");
    assert_eq!(kinds[2], BlockKind::Compressed, "text should compress");
    assert!(
        !kinds.contains(&BlockKind::Rle),
        "a zero run must not be RLE when it is the frame's first block"
    );

    // And the frame still describes the input exactly.
    extern crate std;
    use std::io::Read;
    let mut decoded = Vec::new();
    let mut decoder = crate::decoding::StreamingDecoder::new(frame.as_slice()).unwrap();
    decoder.read_to_end(&mut decoded).unwrap();
    assert_eq!(decoded, data, "the frame does not decode to its input");
}

/// The post-block splitter owns the whole optimal-parser block, and it must still apply the
/// reference's RLE rule.
///
/// `ZSTD_compressBlock_splitBlock` goes through `ZSTD_compressSeqStore_singleBlock`, which turns an
/// all-equal block whose entropy payload is under 25 bytes into a one-byte RLE block - after the
/// first block of the frame. This port's split path used to return before the rule ran, so every
/// zero block after the first stayed compressed. On the large-dictionary input that was 8 bytes
/// per 128 KiB block against the reference's 4 (4 915 against 2 428 over 64 MiB, and 490 versus
/// 240 at 1 MiB); at level 19 it shows up without any `--zstd=` overrides.
#[test]
fn the_block_splitter_still_chooses_rle_for_a_zero_run() {
    let block = 128 * 1024;
    // One byte past two blocks: the frame must not end on a block boundary here, or the empty
    // trailing block would be the thing under test instead of the RLE decision.
    let data = core::iter::repeat_n(0u8, 2 * block + 1).collect::<Vec<_>>();
    let frame = compress_to_vec(data.as_slice(), CompressionLevel::numeric(19));
    let kinds = block_types(&frame);

    assert_eq!(
        kinds,
        [BlockKind::Compressed, BlockKind::Rle, BlockKind::Raw],
        "the first block stays compressed, the zero run after it is RLE, and the one-byte tail is raw"
    );

    extern crate std;
    use std::io::Read;
    let mut decoded = Vec::new();
    let mut decoder = crate::decoding::StreamingDecoder::new(frame.as_slice()).unwrap();
    decoder.read_to_end(&mut decoded).unwrap();
    assert_eq!(decoded, data, "the frame does not decode to its input");
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum BlockKind {
    Raw,
    Rle,
    Compressed,
    Reserved,
}

/// Walk the frame's blocks and report their types, skipping the frame header.
fn block_types(frame: &[u8]) -> Vec<BlockKind> {
    let mut at = 4; // magic number
    let descriptor = frame[at];
    at += 1;
    let single_segment = (descriptor >> 5) & 1 == 1;
    if !single_segment {
        at += 1; // window descriptor
    }
    at += match descriptor & 3 {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 4,
    };
    at += match descriptor >> 6 {
        0 => usize::from(single_segment),
        1 => 2,
        2 => 4,
        _ => 8,
    };

    let mut kinds = Vec::new();
    loop {
        let header =
            u32::from(frame[at]) | u32::from(frame[at + 1]) << 8 | u32::from(frame[at + 2]) << 16;
        at += 3;
        let last = header & 1 == 1;
        let kind = match (header >> 1) & 3 {
            0 => BlockKind::Raw,
            1 => BlockKind::Rle,
            2 => BlockKind::Compressed,
            _ => BlockKind::Reserved,
        };
        let size = (header >> 3) as usize;
        kinds.push(kind);
        at += if kind == BlockKind::Rle { 1 } else { size };
        if last {
            break;
        }
    }
    kinds
}

fn xorshift(len: usize) -> Vec<u8> {
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let mut data = Vec::with_capacity(len);
    while data.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        data.extend_from_slice(&state.to_le_bytes());
    }
    data.truncate(len);
    data
}

/// A short all-equal block after the frame's first one is raw, not RLE.
///
/// `ZSTD_buildSeqStore` returns before any matcher runs when
/// `srcSize < MIN_CBLOCK_SIZE + blockHeader + 2` (seven bytes), and the caller writes the block
/// raw. The RLE rule sits after the compressed result, so it must not see these blocks at all.
/// Measured against the reference at levels 1 and 3 and at `--fast=50`: tails of 1..6 zeros after
/// 128 KiB of random data are raw there, and 7 and more are RLE.
#[test]
fn an_all_equal_block_below_seven_bytes_is_raw() {
    let history = xorshift(128 * 1024);
    for tail in 1..=6usize {
        let mut data = history.clone();
        data.extend(core::iter::repeat_n(0u8, tail));
        let frame = compress_to_vec(data.as_slice(), CompressionLevel::numeric(1));
        let kinds = block_types(&frame);
        assert_eq!(
            kinds.last(),
            Some(&BlockKind::Raw),
            "a {tail}-byte equal tail must be raw, got {kinds:?}"
        );
    }
    for tail in [7usize, 8, 16] {
        let mut data = history.clone();
        data.extend(core::iter::repeat_n(0u8, tail));
        let frame = compress_to_vec(data.as_slice(), CompressionLevel::numeric(1));
        let kinds = block_types(&frame);
        assert_eq!(
            kinds.last(),
            Some(&BlockKind::Rle),
            "a {tail}-byte equal tail must be RLE, got {kinds:?}"
        );
    }
}

/// The word-at-a-time check must answer exactly what the byte loop did, at every length and
/// every position of the first differing byte - word loads must not read past the block or
/// mistake the tail for an eight-byte word.
#[test]
fn the_rle_check_agrees_with_bytewise_over_every_length_and_position() {
    for len in 0..=40usize {
        let equal = alloc::vec![7u8; len];
        assert!(is_rle(&equal), "length {} of one byte is RLE", len);
        for at in 0..len {
            let mut broken = equal.clone();
            broken[at] = broken[at].wrapping_add(1);
            let bytewise = broken.iter().all(|&byte| byte == broken[0]);
            assert_eq!(is_rle(&broken), bytewise, "length {}, byte {}", len, at);
        }
    }
}
