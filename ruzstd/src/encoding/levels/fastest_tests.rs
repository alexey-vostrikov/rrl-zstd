use alloc::vec::Vec;

use super::fastest::{compress_fastest, is_rle};
use crate::encoding::{compress_to_vec, CompressionLevel};
use crate::encoding::{
    frame_compressor::{CompressState, FseTables, HufRepeat},
    offset_history::INITIAL_REP_OFFSETS,
    parameters::CompressionParameters,
    Matcher, Sequence,
};

struct MockMatcher {
    space: Vec<u8>,
    lits: Vec<u8>,
    seqs: Vec<(usize, usize, u32)>,
    tail: usize,
}

impl Matcher for MockMatcher {
    fn get_next_space(&mut self) -> Vec<u8> {
        alloc::vec![0u8; 128 * 1024]
    }
    fn get_next_space_sized(&mut self, len: usize) -> Vec<u8> {
        alloc::vec![0u8; len]
    }
    fn get_last_space(&mut self) -> &[u8] {
        &self.space
    }
    fn commit_space(&mut self, space: Vec<u8>) {
        self.space = space;
    }
    fn skip_matching(&mut self) {}
    fn start_matching(&mut self, mut handle: impl for<'a> FnMut(Sequence<'a>)) {
        let mut pos = 0usize;
        for &(ll, ml, of) in &self.seqs {
            let slice = &self.lits[pos..pos + ll];
            pos += ll;
            handle(Sequence::Triple {
                literals: slice,
                offset: 4,
                match_len: ml,
                off_base: Some(of),
            });
        }
        if self.tail > 0 {
            handle(Sequence::Literals {
                literals: &self.lits[pos..pos + self.tail],
            });
        }
    }
    fn reset(&mut self, _level: CompressionLevel) {}
    fn window_size(&self) -> u64 {
        1 << 20
    }
}

fn mock_state(
    level: CompressionLevel,
    matcher: MockMatcher,
    blocks_written: u32,
) -> CompressState<MockMatcher> {
    let parameters = CompressionParameters::for_size(level, Some(1 << 20));
    CompressState {
        matcher,
        parameters,
        last_huff_table: None,
        huf_repeat: HufRepeat::None,
        huff_cache: None,
        fse_cache: [None, None, None],
        fse_tables: FseTables::new(),
        rep_offsets: INITIAL_REP_OFFSETS,
        rep_start: INITIAL_REP_OFFSETS,
        literals: Vec::new(),
        sequences: Vec::new(),
        codes: Vec::new(),
        src_size: Some(1 << 20),
        compressed_literals: true,
        history: None,
        dictionary_id: None,
        dictionary_table_hash_log: None,
        dictionary_table_chain_log: None,
        dictionary_parameters: None,
        blocks_written,
        target_c_block_size: 0,
        ldm_hash_log: 0,
        ldm_min_match: 0,
        ldm_bucket_size_log: 0,
        ldm_hash_rate_log: 0,
    }
}

fn run_block(
    level: CompressionLevel,
    matcher: MockMatcher,
    blocks_written: u32,
    target_c_block_size: u32,
    compressed_literals: bool,
    last_block: bool,
    space: Vec<u8>,
) -> Vec<u8> {
    let mut state = mock_state(level, matcher, blocks_written);
    state.target_c_block_size = target_c_block_size;
    state.compressed_literals = compressed_literals;
    let mut output = Vec::new();
    compress_fastest(&mut state, last_block, space, &mut output);
    output
}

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

/// Helper: the three-byte block header and body, written from the format rather than from the
/// encoder, so a golden comparison does not share the code it is checking.
fn block_bytes(last: bool, kind: u8, block_size: u32, body: &[u8]) -> Vec<u8> {
    let header = (block_size << 3) | ((kind as u32) << 1) | u32::from(last);
    let mut out = header.to_le_bytes()[..3].to_vec();
    out.extend_from_slice(body);
    out
}

/// A raw literals section followed by the one-byte "no sequences" marker, which is what
/// `compress_block` writes for a block whose matcher emitted only literals.
fn raw_literal_block_payload(lits: &[u8]) -> Vec<u8> {
    let len = lits.len();
    let mut out = Vec::new();
    if len <= 31 {
        out.push((len as u8) << 3);
    } else if len <= 4095 {
        let v = (0b01u32 << 2) | ((len as u32) << 4);
        out.extend_from_slice(&v.to_le_bytes()[..2]);
    } else {
        let v = (0b11u32 << 2) | ((len as u32) << 4);
        out.extend_from_slice(&v.to_le_bytes()[..3]);
    }
    out.extend_from_slice(lits);
    out.push(0);
    out
}

/// `compress_fastest`'s first gate: the block splitter owns a block when the strategy has one OR
/// when `target_c_block_size` is set.
///
/// Mutation `|| -> &&` at `fastest.rs:91` survived because every existing splitter test used an
/// input whose split happened to produce the same bytes through the ordinary single-block path.
/// Here the matcher emits 350 sequences whose literals are X for the first half and Y for the
/// second, which makes `derive_block_splits` cut the block in two. With level 19 and no target
/// size the splitter must own it and write both partitions; the `&&` mutant falls through to
/// `compress_block` and writes one block. The whole frame bytes are golden.
#[test]
fn compress_fastest_splitter_owns_the_block_when_target_is_zero() {
    extern crate std;
    use crate::encoding::FrameCompressor;

    let lits: Vec<u8> = (0..350usize)
        .flat_map(|i| core::iter::repeat_n(if i < 175 { b'X' } else { b'Y' }, 17))
        .collect();
    let seqs: Vec<(usize, usize, u32)> = (0..350).map(|_| (17usize, 3usize, 4u32)).collect();
    let matcher = MockMatcher {
        space: Vec::new(),
        lits,
        seqs,
        tail: 0,
    };
    let source = alloc::vec![b'Q'; 350 * 20];
    let mut out: Vec<u8> = Vec::new();
    let mut compressor = FrameCompressor::new_with_matcher(matcher, CompressionLevel::numeric(19));
    compressor.set_source(source.as_slice());
    compressor.set_drain(&mut out);
    compressor.compress();

    let golden: [u8; 166] = [
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x50, 0x5c, 0x02, 0x00, 0xf5, 0xb9, 0x58, 0x80, 0xaf, 0x54,
        0x10, 0x02, 0x00, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24,
        0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24,
        0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24,
        0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24,
        0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x5d, 0x02, 0x00, 0xf5, 0xb9, 0x59,
        0x80, 0xaf, 0x54, 0x10, 0x02, 0x00, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24,
        0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24,
        0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24,
        0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24,
        0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x49, 0x92, 0x24, 0x8e, 0xf3, 0xc0,
        0xe3,
    ];
    assert_eq!(
        golden.as_slice(),
        out.as_slice(),
        "golden split-block frame"
    );
}

/// `target_c_block_size` routes a non-splitter strategy through the split path, and the zero
/// case keeps the ordinary single-block path. The same test pins Fastest frames on the small,
/// zero, exact-25 and maximum-block boundaries, byte for byte.
///
/// Mutation `!= -> ==` at `fastest.rs:91` makes Fastest with a non-zero target take the ordinary
/// path (`target == 0` becomes false while the strategy is Fast), which collapses the four
/// target-1340 blocks back into one and moves the frame hash from 6d38... to e2c8....
#[test]
fn compress_fastest_target_size_gates_the_split_path_and_frames_are_golden() {
    use crate::encoding::FrameCompressor;

    // Input with enough distinct words and numbers to give the target splitter many sequence
    // boundaries. It is fixed by an LCG so the golden hash is reproducible.
    let words = [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta",
    ];
    let mut data: Vec<u8> = Vec::new();
    let mut state: u64 = 12_345;
    while data.len() < 16 * 1024 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let w = words[(state >> 33) as usize % words.len()];
        data.extend_from_slice(w.as_bytes());
        data.push(b' ');
        if state & 7 == 0 {
            let n = (state >> 40) as u32 % 100_000;
            data.extend_from_slice(alloc::format!("{n} ").as_bytes());
        }
        if state & 31 == 0 {
            data.push(b'\n');
        }
    }
    data.truncate(16 * 1024);

    let frame = |target: u32| -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        let mut c = FrameCompressor::with_source_size(CompressionLevel::Fastest, data.len() as u64);
        c.set_target_c_block_size(target);
        c.set_source(data.as_slice());
        c.set_drain(&mut out);
        c.compress();
        out
    };
    let hash = |bytes: &[u8]| {
        let mut h = crate::xxhash64::XxHash64::with_seed(0);
        h.write(bytes);
        h.finish()
    };

    // Target zero and a target the block already fits under both write one block.
    for target in [0u32, 4096] {
        let out = frame(target);
        assert_eq!(4011, out.len(), "target {target}: frame size");
        assert_eq!(
            0xe2c8_da6c_6cf8_ed49,
            hash(&out),
            "target {target}: frame hash"
        );
        assert_eq!(1, block_types(&out).len(), "target {target}: one block");
    }
    // A small target cuts the same block into four, and must use the split path.
    let split = frame(1340);
    assert_eq!(4107, split.len(), "target 1340 must split the block");
    assert_eq!(
        0x6d38_951a_6d30_31b9,
        hash(&split),
        "target 1340 frame hash"
    );
    assert_eq!(4, block_types(&split).len(), "target 1340: four partitions");

    // Boundary frames for repeated-zero input: empty, one byte, the seven-byte compression
    // floor, the 25-byte RLE threshold, and the maximum block plus one. Golden bytes verbatim.
    let zero_frames: [(usize, &[u8]); 11] = [
        (
            0,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x01, 0x00, 0x00, 0x99, 0xe9, 0xd8, 0x51,
            ],
        ),
        (
            1,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x09, 0x00, 0x00, 0x00, 0x68, 0x27, 0x05, 0xdb,
            ],
        ),
        (
            6,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x31, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x24, 0xb3, 0xac, 0x16,
            ],
        ),
        (
            7,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x39, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x79, 0xa6, 0xa4, 0xf1,
            ],
        ),
        (
            8,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0xbb, 0x1b, 0xdb, 0xca,
            ],
        ),
        (
            24,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x45, 0x00, 0x00, 0x10, 0x00, 0x00, 0x01, 0x00,
                0x0a, 0xc0, 0x02, 0x68, 0x88, 0x60, 0xa9,
            ],
        ),
        (
            25,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x45, 0x00, 0x00, 0x10, 0x00, 0x00, 0x01, 0x00,
                0x35, 0xc0, 0x02, 0x62, 0x1a, 0xfa, 0x9c,
            ],
        ),
        (
            26,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x45, 0x00, 0x00, 0x10, 0x00, 0x00, 0x01, 0x00,
                0x20, 0xc0, 0x02, 0x45, 0x7d, 0x1e, 0x32,
            ],
        ),
        (
            131071,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x55, 0x00, 0x00, 0x10, 0x00, 0x00, 0x01, 0x00,
                0xfa, 0xff, 0x39, 0xc0, 0x02, 0xbb, 0xbe, 0xb1, 0xac,
            ],
        ),
        (
            131072,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x54, 0x00, 0x00, 0x10, 0x00, 0x00, 0x01, 0x00,
                0xfb, 0xff, 0x39, 0xc0, 0x02, 0x01, 0x00, 0x00, 0x73, 0x50, 0x95, 0x7a,
            ],
        ),
        (
            131073,
            &[
                0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x40, 0x54, 0x00, 0x00, 0x10, 0x00, 0x00, 0x01, 0x00,
                0xfb, 0xff, 0x39, 0xc0, 0x02, 0x09, 0x00, 0x00, 0x00, 0xb6, 0x3b, 0xb3, 0xe3,
            ],
        ),
    ];
    for (len, golden) in zero_frames {
        let source = alloc::vec![0u8; len];
        let out = compress_to_vec(source.as_slice(), CompressionLevel::Fastest);
        assert_eq!(
            golden,
            out.as_slice(),
            "Fastest zero-run frame at length {len}"
        );
    }
}

/// The RLE candidate test at `fastest.rs:133` has two boundaries: `compressed_size < 25` and
/// `compressed_size >= max_c_size`.
///
/// With a 100-byte block at Fastest, `max_c_size` is 97. Forcing raw literals keeps the compressed
/// payload size exact: a block payload of 24 bytes becomes RLE, 25 and 26 stay compressed, 96
/// stays compressed, and 97 becomes RLE. The `< -> <=` mutant at `:133:29` turns the 25-byte case
/// into RLE; the `>= -> <` mutant at `:133:53` turns 96 into RLE and 97 into raw. Letting any of
/// those happen changes the golden block bytes below.
#[test]
fn compress_fastest_rle_rule_hits_the_25_and_min_gain_boundaries() {
    let make = |lit_len: usize| {
        let space = alloc::vec![0u8; 100];
        let matcher = MockMatcher {
            space: Vec::new(),
            lits: alloc::vec![0u8; lit_len],
            seqs: Vec::new(),
            tail: lit_len,
        };
        let out = run_block(
            CompressionLevel::Fastest,
            matcher,
            1,
            0,
            false,
            false,
            space,
        );
        out
    };

    // Payload sizes: raw literal header (1 byte for <=31, 2 for <=4095) + literals + 1 sequence
    // count byte.
    let rle = block_bytes(false, 1, 100, &[0]);
    for (lit_len, payload_len) in [(22usize, 24usize), (23, 25), (24, 26), (93, 96)] {
        let payload = raw_literal_block_payload(&alloc::vec![0u8; lit_len]);
        assert_eq!(payload_len, payload.len(), "fixture payload length");
        let expected = if payload_len < 25 {
            rle.clone()
        } else {
            block_bytes(false, 2, payload.len() as u32, &payload)
        };
        assert_eq!(
            expected,
            make(lit_len),
            "raw literals {lit_len} -> compressed size {payload_len}"
        );
    }
    // Exactly at max_c_size: still RLE, while the `>= -> <` mutant falls through to raw.
    let payload97 = raw_literal_block_payload(&alloc::vec![0u8; 94]);
    assert_eq!(97, payload97.len());
    assert_eq!(rle, make(94), "exact min_gain boundary stays RLE");

    // And the exact golden bytes at the 25-byte boundary, spelled out.
    assert_eq!(
        alloc::vec![
            0xcc, 0x00, 0x00, // compressed, payload 25
            0xb8, // raw literals of length 23
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, // 23 literals
            0, // no sequences
        ],
        make(23)
    );
}

/// The raw fallback at `fastest.rs:149` must reject a compressed payload at the format's
/// `MAX_BLOCK_SIZE` boundary.
///
/// The block is 140 000 bytes so `max_c_size` (137 811 at Fastest) is above `MAX_BLOCK_SIZE`, which
/// is the only way the second disjunct can decide the branch. With raw literals the compressed
/// payload size is `literals + 4`. At `MAX_BLOCK_SIZE - 1` and exactly `MAX_BLOCK_SIZE` the block
/// is compressed; at `MAX_BLOCK_SIZE + 1` it must go raw. The `> -> ==` and `> -> >=` mutants
/// both turn the exact-maximum case raw; `> -> ==` also lets the +1 case through as compressed.
#[test]
fn compress_fastest_raw_guard_hits_the_max_block_size_boundary() {
    const MAX_BLOCK: usize = crate::common::MAX_BLOCK_SIZE as usize;
    let block_size = 140_000usize;
    let space: Vec<u8> = (0..block_size).map(|i| (i % 251) as u8).collect();
    let make = |compressed_size: usize, last_block: bool| -> Vec<u8> {
        let lit_len = compressed_size - 4;
        let matcher = MockMatcher {
            space: Vec::new(),
            lits: alloc::vec![0u8; lit_len],
            seqs: Vec::new(),
            tail: lit_len,
        };
        run_block(
            CompressionLevel::Fastest,
            matcher,
            0,
            0,
            false,
            last_block,
            space.clone(),
        )
    };

    // One below and exactly at MAX_BLOCK_SIZE: compressed, payload size pinned byte for byte.
    for compressed_size in [MAX_BLOCK - 1, MAX_BLOCK] {
        let out = make(compressed_size, true);
        let payload = raw_literal_block_payload(&alloc::vec![0u8; compressed_size - 4]);
        assert_eq!(compressed_size, payload.len());
        let expected = block_bytes(true, 2, compressed_size as u32, &payload);
        assert_eq!(
            expected, out,
            "compressed size {compressed_size} at the MAX_BLOCK_SIZE boundary"
        );
    }

    // One above MAX_BLOCK_SIZE: the format guard forces a raw block.
    let compressed_size = MAX_BLOCK + 1;
    let out = make(compressed_size, true);
    let expected = block_bytes(true, 0, block_size as u32, &space);
    assert_eq!(expected, out, "compressed size MAX+1 must go raw");
}
