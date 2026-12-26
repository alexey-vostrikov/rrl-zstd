use crate::{
    common::MAX_BLOCK_SIZE,
    encoding::{
        block_header::BlockHeader,
        blocks::{
            compress_block,
            compressed::{compress_block_split, min_gain},
        },
        frame_compressor::CompressState,
        Matcher,
    },
};
use alloc::vec::Vec;
use core::convert::TryFrom;

/// Whether every byte of `block` equals its first, the reference's `ZSTD_isRLE`.
///
/// The reference compares four `size_t` words per turn against the first byte broadcast to a
/// word; this port compared one byte at a time through an iterator. On any block that ends up
/// raw or RLE the check runs over the **whole** block, once per block, so on periodic input -
/// where every block after the first compresses to under 25 bytes - the byte loop was the
/// largest single cost in the run: 1.39 M Ir per 128 KiB block at level 1, against a reference
/// that pays a fraction of that for the same answer. The loop below reads eight bytes per
/// comparison, which is the same test: equality to the first byte is endian-independent.
pub(crate) fn is_rle(block: &[u8]) -> bool {
    let Some(&first) = block.first() else {
        return true;
    };
    let word = u64::from_le_bytes([first; 8]);
    let mut chunks = block.chunks_exact(8);
    for chunk in &mut chunks {
        if u64::from_le_bytes(<[u8; 8]>::try_from(chunk).expect("eight bytes")) != word {
            return false;
        }
    }
    chunks.remainder().iter().all(|&byte| byte == first)
}

/// Compresses a single block at [`crate::encoding::CompressionLevel::Fastest`].
///
/// # Parameters
/// - `state`: [`CompressState`] so the compressor can refer to data before
///   the start of this block
/// - `last_block`: Whether or not this block is going to be the last block in the frame
///   (needed because this info is written into the block header)
/// - `uncompressed_data`: A block's worth of uncompressed data, taken from the
///   larger input
/// - `output`: As `uncompressed_data` is compressed, it's appended to `output`.
#[inline]
pub fn compress_fastest<M: Matcher>(
    state: &mut CompressState<M>,
    last_block: bool,
    uncompressed_data: Vec<u8>,
    output: &mut Vec<u8>,
) {
    let block_size = uncompressed_data.len() as u32;
    // The block type is decided from the compressed result, not from the input alone. The
    // reference builds the sequence store first and only then looks at it:
    //
    // - `ZSTD_buildSeqStore` refuses a block below seven bytes before any matcher runs, so those
    //   are raw (`determinism/basic` had a 1-byte source that this port wrote as RLE);
    // - `ZSTD_entropyCompressSeqStore` returns 0 for a block that does not beat `ZSTD_minGain`,
    //   and the caller writes it raw;
    // - only then, and only off the frame's first block, an all-equal block whose compressed size
    //   is under `rleMaxLength` (25) becomes one RLE byte.
    //
    // A 128 KiB run therefore comes out differently by level: 9 compressed bytes at level 1 (one
    // long match, under 25, so RLE), 109 at `--fast=100` (literals are not compressed there, over
    // 25, so it stays compressed). Deciding from `all_equal` alone wrote a four-byte RLE block in
    // both cases.
    // `ZSTD_buildSeqStore` refuses a block shorter than `MIN_CBLOCK_SIZE + blockHeader + 2` before
    // any matcher runs:
    //
    // ```c
    // if (srcSize < MIN_CBLOCK_SIZE+ZSTD_blockHeaderSize+1+1) { ... return ZSTDbss_noCompress; }
    // ```
    //
    // With `MIN_CBLOCK_SIZE` 2 that is seven bytes. A shorter all-equal block therefore goes out
    // raw, whatever its bytes are, and the RLE rule below must not see it.
    let compression_attempted = block_size >= 7;
    let is_first_block = state.blocks_written == 0;
    // Compress as a standard compressed block. The matcher runs even when the block will end up
    // RLE (`ZSTD_compressBlock_internal` builds the seqStore first and only then replaces the
    // payload), so its tables are left where the reference leaves them for the next block.
    let mut compressed = Vec::new();
    let rle_byte = uncompressed_data[0];
    state.matcher.commit_space(uncompressed_data);
    // Strategies with the post-block splitter own the whole block: one match pass, then either
    // one encoded block or one per partition. They must not fall through to `compress_block`,
    // which would run the matcher a second time.
    if state.parameters.strategy.uses_block_splitter() || state.target_c_block_size != 0 {
        compress_block_split(state, last_block, output);
        return;
    }
    // The decoder's repeat history advances with a compressed block and does not with a raw
    // one (`ZSTD_compressSeqStore_singleBlock`: `*dRep = dRepOriginal` on the raw path). The
    // next block's matcher is seeded from this history, so it has to be left exactly where the
    // block's sequences left the decoder.
    let rep_before = state.rep_offsets;
    compress_block(state, &mut compressed);
    let compressed_size = compressed.len();
    // If compression does not shrink the block, store it raw instead.
    // Also preserve the format guard that compressed blocks must not
    // exceed the maximum block size.
    // `ZSTD_minGain`: a block that saves only a handful of bytes costs more than it saves
    // once its header is added, and the reference stores it raw. Comparing against the bare
    // block size kept a 8 KiB partition of high-entropy input compressed (8183 of 8192 bytes)
    // where the reference writes 8192 raw bytes, and the frames differed by those nine.
    let max_c_size = (block_size as usize)
        .saturating_sub(min_gain(block_size as usize, state.parameters.strategy));

    // `ZSTD_compressBlock_internal`'s RLE rule, after `ZSTD_entropyCompressSeqStore`:
    //
    // ```c
    // if (frame && !zc->isFirstBlock && cSize < rleMaxLength && ZSTD_isRLE(ip, srcSize)) {
    //     cSize = 1;
    //     op[0] = ip[0];
    // }
    // ```
    //
    // `rleMaxLength` is 25. The test is on the *compressed* size, not on the bytes: a 128 KiB run
    // against earlier zeros is one match and encodes in 109 bytes at `--fast=100`, which the
    // reference keeps as a compressed block; the same run at level 1 costs fewer than 25 bytes and
    // is turned into a four-byte RLE block. A size cut off by `ZSTD_minGain` has already become
    // zero (`ZSTD_entropyCompressSeqStore_wExtLitBuffer` returns 0 before this test), and zero is
    // also below 25, so the RLE decision covers both cases.
    // `ZSTD_isRLE` runs only after the compressed size is known to be a candidate, and it is a
    // full pass over the block. Scanning every block up front cost one pass over the whole source
    // for a decision almost no block takes; the bytes are still there - in the matcher's window
    // for the suffix strategies, in the flat buffer for fast and dfast - after `commit_space`.
    let rle_candidate = compression_attempted
        && !is_first_block
        && (compressed_size < 25 || compressed_size >= max_c_size);
    let all_equal = rle_candidate && is_rle(state.matcher.get_last_space());
    let rle = rle_candidate && all_equal;
    if rle {
        // An RLE block is one byte for the decoder, so `cSize == 1` and
        // `ZSTD_blockState_confirmRepcodesAndEntropyTables` is skipped: the repeat history does
        // not move.
        state.rep_offsets = rep_before;
        let header = BlockHeader {
            last_block,
            block_type: crate::blocks::block::BlockType::RLE,
            block_size,
        };
        // Write the header, then the block
        header.serialize(output);
        output.push(rle_byte);
    } else if compressed_size >= max_c_size || compressed_size > MAX_BLOCK_SIZE as usize {
        state.rep_offsets = rep_before;
        let header = BlockHeader {
            last_block,
            block_type: crate::blocks::block::BlockType::Raw,
            block_size,
        };
        // Write the header, then the block
        header.serialize(output);
        output.extend_from_slice(state.matcher.get_last_space());
    } else {
        state.rep_offsets =
            crate::encoding::offset_history::rep_after(rep_before, &state.sequences);
        let header = BlockHeader {
            last_block,
            block_type: crate::blocks::block::BlockType::Compressed,
            block_size: compressed_size as u32,
        };
        // Write the header, then the block
        header.serialize(output);
        output.extend(compressed);
    }
}
