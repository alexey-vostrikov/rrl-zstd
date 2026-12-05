//! `zstd_preSplit.c`: the splitter that decides a block is two blocks.
//!
//! At `btopt` and above the reference does not feed a whole 128 KiB block to the parser. Before
//! compressing it calls `ZSTD_optimalBlockSize`, which fingerprints the block in 8 KiB chunks and
//! cuts it where the content changes character - the second block of the 400 KB log is 40 960 bytes
//! because a new sentence starts there. The cut changes what the parser sees, so a port that always
//! uses 128 KiB blocks cannot match the reference's sequence stream on those levels: measured at
//! level 16, the first divergence sits exactly on the reference's block boundary (byte 172 032) and
//! is a match that runs past it where the reference ends the block.
//!
//! The heuristic is a fingerprint comparison: count hashed two-byte keys over a chunk, compare the
//! normalised distance against a threshold, split at the first chunk that differs too much. Nothing
//! here is randomised and the thresholds are integers, so an exact port is possible and is what
//! follows.
//!
//! `ZSTD_splitBlock_fromBorders` is the cheapest of the two and the one the automatic path picks
//! for `fast` (`splitLevels[1] == 0`, so levels 1 and 2 and every negative level). It compares the
//! block's first and last 512-byte segments and, when they differ enough, places the cut by how the
//! middle segment relates to each of them. That is why a `fast` frame's second block can be 32, 64
//! or 96 KiB instead of a whole one.

use super::parameters::Strategy;

/// `CHUNKSIZE`: the fingerprint window and the granularity of every split point.
const CHUNK_SIZE: usize = 8 << 10;
/// `HASHLENGTH`: keys are two bytes wide.
const HASH_LENGTH: usize = 2;
/// `HASHLOG_MAX` and `HASHTABLESIZE`.
const HASH_LOG_MAX: u32 = 10;
const HASH_TABLE_SIZE: usize = 1 << HASH_LOG_MAX;
/// `KNUTH`: the multiplier of the two-byte hash.
const KNUTH: u32 = 0x9e37_79b9;
/// `THRESHOLD_PENALTY_RATE`, `THRESHOLD_BASE` and `THRESHOLD_PENALTY`.
const THRESHOLD_PENALTY_RATE: u64 = 16;
const THRESHOLD_BASE: i64 = THRESHOLD_PENALTY_RATE as i64 - 2;
const THRESHOLD_PENALTY: i64 = 3;
/// `SEGMENT_SIZE` of `ZSTD_splitBlock_fromBorders`: the border and middle segments it compares.
const BORDER_SEGMENT: usize = 512;

/// One fingerprint: how often each hashed key occurred, and how many keys were seen at all.
///
/// Kept as a fixed array rather than a `Vec`: two of them live in [`PreSplitter`], which the
/// matcher owns for the whole frame, so a block never allocates.
#[derive(Clone)]
struct Fingerprint {
    events: [u32; HASH_TABLE_SIZE],
    nb_events: u64,
}

impl Fingerprint {
    const fn new() -> Self {
        Self {
            events: [0; HASH_TABLE_SIZE],
            nb_events: 0,
        }
    }

    /// The whole array, as the reference's `initStats` does.
    fn clear(&mut self) {
        self.events.fill(0);
        self.nb_events = 0;
    }
}

/// `hash2`: two bytes hashed into `hash_log` bits, or the raw byte when the table is 256 entries.
///
/// The special case is not an optimisation: `hashLog == 8` uses byte frequencies, which is what
/// makes a fingerprint of text differ from one of zeros.
fn hash2(src: &[u8], at: usize, hash_log: u32) -> usize {
    debug_assert!((8..=HASH_LOG_MAX).contains(&hash_log));
    if hash_log == 8 {
        return usize::from(src[at]);
    }
    let word = u32::from(u16::from_le_bytes([src[at], src[at + 1]]));
    (word.wrapping_mul(KNUTH) >> (32 - hash_log)) as usize
}

/// `addEvents_generic`: count the keys of every `rate`-th position.
fn add_events(fp: &mut Fingerprint, src: &[u8], rate: usize, hash_log: u32) {
    // `srcSize - HASHLENGTH + 1`: the last position where a whole key fits.
    let limit = src.len() - (HASH_LENGTH - 1);
    let mut n = 0;
    while n < limit {
        fp.events[hash2(src, n, hash_log)] += 1;
        n += rate;
    }
    // The reference divides rather than counting the loop: with a rate that does not divide the
    // span the two disagree by one, and this is the number the threshold is scaled by.
    fp.nb_events += (limit / rate) as u64;
}

/// `recordFingerprint_generic`: start a fingerprint over `src`.
fn record(fp: &mut Fingerprint, src: &[u8], rate: usize, hash_log: u32) {
    // Only the slots this table uses, as the reference's `sizeof(unsigned) << hashLog` does.
    fp.events[..1 << hash_log].fill(0);
    fp.nb_events = 0;
    add_events(fp, src, rate, hash_log);
}

/// `HIST_add`: count raw byte occurrences, with no hashing at all.
///
/// `fromBorders` fingerprints 512-byte segments this way - one entry per byte value - and `nbEvents`
/// is the segment's length rather than a sampled count.
fn hist_add(fp: &mut Fingerprint, src: &[u8]) {
    for &byte in src {
        fp.events[usize::from(byte)] += 1;
    }
    fp.nb_events += src.len() as u64;
}

/// `fpDistance`: the normalised L1 distance between two fingerprints.
fn distance(a: &Fingerprint, b: &Fingerprint, hash_log: u32) -> u64 {
    let mut distance = 0u64;
    for n in 0..(1usize << hash_log) {
        let left = i64::from(a.events[n]) * b.nb_events as i64;
        let right = i64::from(b.events[n]) * a.nb_events as i64;
        distance += (left - right).unsigned_abs();
    }
    distance
}

/// `compareFingerprints`: whether the new chunk is too different from what came before it.
///
/// `penalty` makes the first comparisons more forgiving: it starts at 3 and falls to 0, so a split
/// needs more evidence early in a block than later. That is why a block usually splits late.
fn too_different(reference: &Fingerprint, new: &Fingerprint, penalty: i64, hash_log: u32) -> bool {
    debug_assert!(reference.nb_events > 0 && new.nb_events > 0);
    let p50 = reference.nb_events * new.nb_events;
    let deviation = distance(reference, new, hash_log);
    let threshold = p50 * (THRESHOLD_BASE + penalty) as u64 / THRESHOLD_PENALTY_RATE;
    deviation >= threshold
}

/// `mergeEvents`: fold a chunk's counts into the accumulated past.
fn merge(acc: &mut Fingerprint, new: &Fingerprint) {
    for n in 0..HASH_TABLE_SIZE {
        acc.events[n] = acc.events[n].wrapping_add(new.events[n]);
    }
    acc.nb_events += new.nb_events;
}

/// What `ZSTD_optimalBlockSize` decides for a strategy: `splitLevels[]` resolved.
///
/// The reference has two different switches here and they are easy to confuse, so this type names
/// them apart rather than returning a bare `Option`:
///
/// - the *pre*-splitter, `ZSTD_optimalBlockSize`, is keyed on `splitLevels[strategy]` and the
///   frame's `savings` - it is what chooses a block's length;
/// - the *post*-splitter, `ZSTD_resolveBlockSplitterMode`, is keyed on
///   `strategy >= ZSTD_btopt && windowLog >= 17` and only decides whether a block that has already
///   been parsed is cut afterwards.
///
/// Passing the post-splitter's condition here (as an earlier version of this file did) leaves every
/// `greedy`..`btlazy2` frame unsplit, which is a block-boundary divergence on levels 5 to 15.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreSplit {
    /// `splitLevels` resolved to 1: the reference does not split this strategy's blocks.
    Never,
    /// `splitLevels` resolved to 2..=4: `ZSTD_splitBlock_byChunks` with the level minus one, which
    /// is the numbering [`PreSplitter::split_block`] takes.
    ByChunks(u8),
    /// `splitLevels` resolved to 0: `ZSTD_splitBlock_fromBorders`, which walks the block's borders
    /// by histogram comparison. **Not ported yet.** The frames at this strategy therefore keep the
    /// reference's block size but not its boundaries, so a byte comparison of their frames fails
    /// while the sequence stream can still match.
    FromBorders,
}

/// `splitLevels[]` from `ZSTD_optimalBlockSize`, indexed by the reference's `ZSTD_strategy`:
/// `{ 0, 0, 1, 2, 2, 3, 3, 4, 4, 4 }`.
///
/// Index 0 is unused (`ZSTD_fast` is 1). Spelled out per variant rather than as a table lookup
/// because our [`Strategy`] is not the reference's enum: `Lazy { depth }` covers `lazy` and `lazy2`,
/// and the reference's numbering would have to be reconstructed to index an array anyway.
pub(crate) const fn presplit_mode(strategy: Strategy) -> PreSplit {
    match strategy {
        // `splitLevels[1] = 0`. Every level whose row names `fast` - 1, 2 and all the negative
        // ones - lands here.
        Strategy::Fast => PreSplit::FromBorders,
        // `splitLevels[2] = 1`, and `ZSTD_splitBlock(1)` is `byChunks(0)` - the coarsest chunk
        // walk there is. This used to say `Never`, on the reading that a split level of 1 means
        // "do not split": that is true only for an *explicitly requested* level, which
        // `ZSTD_optimalBlockSize` short-circuits before the table lookup. On the automatic path
        // the table has already answered 1, and 1 is a chunk walk.
        Strategy::DFast => PreSplit::ByChunks(1),
        // `splitLevels[3] = 2`: `greedy`, which is `Lazy { depth: 0 }` here.
        Strategy::Greedy | Strategy::Lazy { depth: 0 } => PreSplit::ByChunks(2),
        // `splitLevels[4] = 2`: `lazy`.
        Strategy::Lazy { depth: 1 } => PreSplit::ByChunks(2),
        // `splitLevels[5] = 3`: `lazy2`, the depth every level above level 7 uses.
        Strategy::Lazy { .. } => PreSplit::ByChunks(3),
        // `splitLevels[6] = 3`: `btlazy2`, levels 12 to 15.
        Strategy::BtLazy2 => PreSplit::ByChunks(3),
        // `splitLevels[7..=9] = 4`: `btopt`, `btultra`, `btultra2`.
        Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2 => PreSplit::ByChunks(4),
        // The uncompressed level builds no blocks to split.
        Strategy::None => PreSplit::Never,
    }
}

/// The splitter's state, reused from block to block.
pub(crate) struct PreSplitter {
    past: Fingerprint,
    new: Fingerprint,
}

impl PreSplitter {
    pub(crate) const fn new() -> Self {
        Self {
            past: Fingerprint::new(),
            new: Fingerprint::new(),
        }
    }

    /// `ZSTD_splitBlock`: where a full block should be cut, or its length when it should not be.
    ///
    /// `split_level` is the value [`split_level`] derives. Levels 1..4 dispatch to
    /// `ZSTD_splitBlock_byChunks` with a level one lower; 0 is `fromBorders`, which this port does
    /// not have and which the automatic path cannot reach.
    pub(crate) fn split_block(&mut self, block: &[u8], split_level: u8) -> usize {
        assert!(
            split_level <= 4,
            "split level {} does not exist: the reference asserts 0..=4",
            split_level
        );
        if split_level == 0 {
            return self.split_from_borders(block);
        }
        self.by_chunks(block, split_level - 1)
    }

    /// `ZSTD_splitBlock_fromBorders`: cut by comparing the block's borders.
    ///
    /// The first and last 512-byte segments are fingerprinted by byte frequency. If they are not
    /// far enough apart the block is one block. Otherwise the middle segment is fingerprinted too
    /// and the cut goes where that middle sits closer to: nearer the beginning means the content
    /// changes late (96 KiB), nearer the end means it changes early (32 KiB), and when the two
    /// distances are within a third of a segment the split is called at the halfway point.
    ///
    /// `minDistance` is `SEGMENT_SIZE * SEGMENT_SIZE / 3`, the scale of a 512-against-512
    /// comparison, so it is a fixed number rather than a fraction of the distances measured.
    fn split_from_borders(&mut self, block: &[u8]) -> usize {
        let n = block.len();
        debug_assert_eq!(n, 128 << 10, "the reference asserts a full block too");

        self.past.clear();
        self.new.clear();
        hist_add(&mut self.past, &block[..BORDER_SEGMENT]);
        hist_add(&mut self.new, &block[n - BORDER_SEGMENT..]);
        // Penalty 0: unlike the chunk walk, the border comparison gets no grace period.
        if !too_different(&self.past, &self.new, 0, 8) {
            return n;
        }

        let mut middle = Fingerprint::new();
        let mid_from = n / 2 - BORDER_SEGMENT / 2;
        hist_add(&mut middle, &block[mid_from..mid_from + BORDER_SEGMENT]);
        let dist_from_begin = distance(&self.past, &middle, 8);
        let dist_from_end = distance(&self.new, &middle, 8);
        let min_distance = (BORDER_SEGMENT * BORDER_SEGMENT / 3) as u64;
        if dist_from_begin.abs_diff(dist_from_end) < min_distance {
            return 64 << 10;
        }
        if dist_from_begin > dist_from_end {
            32 << 10
        } else {
            96 << 10
        }
    }

    /// `ZSTD_splitBlock_byChunks`: walk the block in chunks and cut at the first that diverges.
    ///
    /// The chunk is fingerprinted into `new`, compared against the accumulated `past`, and merged in
    /// when it does not diverge. The first comparison happens one chunk in, so the earliest possible
    /// cut is `CHUNK_SIZE`.
    fn by_chunks(&mut self, block: &[u8], level: u8) -> usize {
        /// `records_fs`: the sampling rate of each level, coarsest first.
        const RATES: [usize; 4] = [43, 11, 5, 1];
        /// `hashParams`: the table size of each level.
        const HASH_LOGS: [u32; 4] = [8, 9, 10, 10];
        let rate = RATES[level as usize];
        let hash_log = HASH_LOGS[level as usize];
        let mut penalty = THRESHOLD_PENALTY;

        self.past.clear();
        self.new.clear();
        record(&mut self.past, &block[..CHUNK_SIZE], rate, hash_log);

        let mut pos = CHUNK_SIZE;
        while pos <= block.len() - CHUNK_SIZE {
            record(&mut self.new, &block[pos..pos + CHUNK_SIZE], rate, hash_log);
            if too_different(&self.past, &self.new, penalty, hash_log) {
                return pos;
            }
            merge(&mut self.past, &self.new);
            if penalty > 0 {
                penalty -= 1;
            }
            pos += CHUNK_SIZE;
        }
        block.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `hash2` must agree with the reference's arithmetic, including the 32-bit wrap and the
    /// byte-frequencies case. Values from the reference's own `hash2`, compiled with the same
    /// constants.
    #[test]
    fn the_two_byte_hash_matches_the_reference() {
        let src: [u8; 4] = [0x11, 0x22, 0xff, 0x00];
        assert_eq!(hash2(&src, 0, 8), 0x11, "hashLog 8 is the raw byte");
        assert_eq!(hash2(&src, 2, 8), 0xff);
        assert_eq!(
            hash2(&src, 0, 9),
            (0x2211u32.wrapping_mul(KNUTH) >> 23) as usize
        );
        assert_eq!(
            hash2(&src, 0, 10),
            (0x2211u32.wrapping_mul(KNUTH) >> 22) as usize
        );
    }

    /// Fill helpers shared with `~/.cache/rrl-zstd-ref/ct/splitgolden.c`, which is where the
    /// expected values below were measured: the reference's own `ZSTD_splitBlock` on these exact
    /// bytes. Pinning the reference rather than this port's arithmetic is the point - a threshold
    /// typed wrong would agree with itself.
    fn fill_switch(block: &mut [u8]) {
        const FIRST: &[u8] = b"log line alpha";
        const SECOND: &[u8] = b"COMPLETELY DIFFERENT";
        let half = block.len() / 2;
        for (index, byte) in block.iter_mut().enumerate() {
            *byte = if index < half {
                FIRST[index % FIRST.len()]
            } else {
                SECOND[index % SECOND.len()]
            };
        }
    }

    fn fill_uniform(block: &mut [u8]) {
        const PATTERN: &[u8] = b"etaoin shrdlu";
        for (index, byte) in block.iter_mut().enumerate() {
            *byte = PATTERN[index % PATTERN.len()];
        }
    }

    /// A block of one repeated pattern does not split: no chunk is far enough from the accumulated
    /// past to cross the threshold. The reference returns the whole block here too.
    #[test]
    fn a_uniform_block_is_not_split() {
        let mut block = alloc::vec![0u8; 128 << 10];
        fill_uniform(&mut block);
        let mut splitter = PreSplitter::new();
        assert_eq!(splitter.split_block(&block, 4), 128 << 10);
    }

    /// `fromBorders` pins the same two blocks against the reference's own answers.
    ///
    /// Measured with `~/.cache/rrl-zstd-ref/ct/splitgolden.c`, which calls `ZSTD_splitBlock` at
    /// level 0 on the very bytes these helpers build: a uniform block is not split (131 072) and a
    /// block whose halves share nothing cuts at 65 536. This is the level the automatic path picks
    /// for `fast`, so getting it wrong leaves levels 1 and 2 with the reference's block sizes but
    /// not its boundaries.
    #[test]
    fn the_border_comparison_matches_the_reference() {
        let mut block = alloc::vec![0u8; 128 << 10];
        fill_uniform(&mut block);
        let mut splitter = PreSplitter::new();
        assert_eq!(
            splitter.split_block(&block, 0),
            128 << 10,
            "равномерный блок: эталон не режет"
        );

        fill_switch(&mut block);
        let mut splitter = PreSplitter::new();
        assert_eq!(
            splitter.split_block(&block, 0),
            64 << 10,
            "смена содержимого: эталон режет пополам"
        );
    }

    /// A block whose two halves share nothing splits exactly in the middle, and on every level the
    /// automatic path can derive - the coarse levels sample less but see the same discontinuity.
    #[test]
    fn a_content_change_splits_in_the_middle_at_every_level() {
        let mut block = alloc::vec![0u8; 128 << 10];
        fill_switch(&mut block);
        for level in 1..=4u8 {
            let mut splitter = PreSplitter::new();
            assert_eq!(
                splitter.split_block(&block, level),
                64 << 10,
                "уровень разбиения {}",
                level
            );
        }
    }

    /// `splitLevels[]`, checked variant by variant against the reference's own table
    /// `{ 0, 0, 1, 2, 2, 3, 3, 4, 4, 4 }`.
    ///
    /// This exists because the two switches were once confused: the *post*-splitter's condition
    /// (`strategy >= btopt && windowLog >= 17`) had been used here, which left every `greedy` to
    /// `btlazy2` frame unsplit - levels 5 to 15 - while the frames at `btopt` and above matched.
    /// A table this easy to get wrong needs its own assertion, not a comment.
    #[test]
    fn the_split_level_follows_the_reference_table() {
        // Index 0 (unused) is `ZSTD_fast`: `splitLevels[1] = 0`, the `fromBorders` path.
        assert_eq!(presplit_mode(Strategy::Fast), PreSplit::FromBorders);
        // `splitLevels[2] = 1`: the reference does not split this one at all.
        assert_eq!(presplit_mode(Strategy::DFast), PreSplit::ByChunks(1));
        // `splitLevels[3] = 2`: `greedy`.
        assert_eq!(presplit_mode(Strategy::Greedy), PreSplit::ByChunks(2));
        assert_eq!(
            presplit_mode(Strategy::Lazy { depth: 0 }),
            PreSplit::ByChunks(2)
        );
        assert_eq!(
            presplit_mode(Strategy::Lazy { depth: 1 }),
            PreSplit::ByChunks(2)
        );
        // `splitLevels[5] = 3`: `lazy2`, which is every `Lazy` depth above one here.
        assert_eq!(
            presplit_mode(Strategy::Lazy { depth: 2 }),
            PreSplit::ByChunks(3)
        );
        assert_eq!(
            presplit_mode(Strategy::Lazy { depth: 9 }),
            PreSplit::ByChunks(3)
        );
        // `splitLevels[6] = 3`: `btlazy2`.
        assert_eq!(presplit_mode(Strategy::BtLazy2), PreSplit::ByChunks(3));
        // `splitLevels[7..=9] = 4`.
        assert_eq!(presplit_mode(Strategy::BtOpt), PreSplit::ByChunks(4));
        assert_eq!(presplit_mode(Strategy::BtUltra), PreSplit::ByChunks(4));
        assert_eq!(presplit_mode(Strategy::BtUltra2), PreSplit::ByChunks(4));
        // No block is built at all, so there is nothing to split.
        assert_eq!(presplit_mode(Strategy::None), PreSplit::Never);
    }

    /// The split lands on a chunk boundary, never between them, and never before the first
    /// comparison - both are properties the block loop relies on.
    #[test]
    fn a_split_lands_on_a_chunk_boundary_inside_the_block() {
        let mut block = alloc::vec![0u8; 128 << 10];
        fill_switch(&mut block);
        let mut splitter = PreSplitter::new();
        let split = splitter.split_block(&block, 4);
        assert!(
            split < block.len(),
            "смена содержимого должна давать разрез"
        );
        assert_eq!(split % CHUNK_SIZE, 0);
        assert!(split >= CHUNK_SIZE);
    }
}
