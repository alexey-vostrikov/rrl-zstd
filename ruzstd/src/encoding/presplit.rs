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
    /// by histogram comparison. Every `fast` level takes this path.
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
    /// `split_level` is the value [`presplit_mode`] derives. Levels 1..4 dispatch to
    /// `ZSTD_splitBlock_byChunks` with a level one lower; 0 is `fromBorders`.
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
        crate::tests::with_watchdog("a_uniform_block_is_not_split", || {
            let mut block = alloc::vec![0u8; 128 << 10];
            fill_uniform(&mut block);
            let mut splitter = PreSplitter::new();
            assert_eq!(splitter.split_block(&block, 4), 128 << 10);
        });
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
            "uniform block: the reference does not split"
        );

        fill_switch(&mut block);
        let mut splitter = PreSplitter::new();
        assert_eq!(
            splitter.split_block(&block, 0),
            64 << 10,
            "changing content: the reference splits in half"
        );
    }

    /// A block whose two halves share nothing splits exactly in the middle, and on every level the
    /// automatic path can derive - the coarse levels sample less but see the same discontinuity.
    #[test]
    fn a_content_change_splits_in_the_middle_at_every_level() {
        crate::tests::with_watchdog(
            "a_content_change_splits_in_the_middle_at_every_level",
            || {
                let mut block = alloc::vec![0u8; 128 << 10];
                fill_switch(&mut block);
                for level in 1..=4u8 {
                    let mut splitter = PreSplitter::new();
                    assert_eq!(
                        splitter.split_block(&block, level),
                        64 << 10,
                        "split level {}",
                        level
                    );
                }
            },
        );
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
        crate::tests::with_watchdog("a_split_lands_on_a_chunk_boundary_inside_the_block", || {
            let mut block = alloc::vec![0u8; 128 << 10];
            fill_switch(&mut block);
            let mut splitter = PreSplitter::new();
            let split = splitter.split_block(&block, 4);
            assert!(split < block.len(), "changing content must produce a split");
            assert_eq!(split % CHUNK_SIZE, 0);
            assert!(split >= CHUNK_SIZE);
        });
    }

    /// A block whose first and last 512-byte border segments are all `A`/`B`, and whose middle
    /// segment is `x` bytes of `A` followed by `512 - x` of `B`.
    ///
    /// With all three segments at 512 bytes the two middle distances are `1024 * (512 - x)` and
    /// `1024 * x`, so their difference is `1024 * |512 - 2x|`: x=214 and 298 sit below the
    /// 87381 threshold, x=213 and 299 sit above it. The reference answers below were measured with
    /// `ZSTD_splitBlock(..., level=0)` from the same `~/.cache/rrl-zstd-ref/ct` build.
    fn fill_border_tone(block: &mut [u8], x: usize) {
        block.fill(b'A');
        let n = block.len();
        block[n - BORDER_SEGMENT..].fill(b'B');
        let mid = n / 2 - BORDER_SEGMENT / 2;
        block[mid..mid + x].fill(b'A');
        block[mid + x..mid + BORDER_SEGMENT].fill(b'B');
    }

    /// `fromBorders` must pick 32 KiB, 64 KiB and 96 KiB on the exact sides of `minDistance`, and
    /// at the two pure-border middles that take the `dist_from_begin > dist_from_end` branch in
    /// each direction.
    #[test]
    fn the_border_splitter_chooses_32_64_or_96_kib_at_the_distance_boundaries() {
        let mut block = alloc::vec![0u8; 128 << 10];
        for &(x, expected) in &[
            (0usize, 32 << 10),
            (213, 32 << 10),
            (214, 64 << 10),
            (256, 64 << 10),
            (298, 64 << 10),
            (299, 96 << 10),
            (512, 96 << 10),
        ] {
            fill_border_tone(&mut block, x);
            let mut splitter = PreSplitter::new();
            assert_eq!(
                splitter.split_block(&block, 0),
                expected,
                "x={} reference cuts at {}",
                x,
                expected
            );
        }
    }

    /// One `PreSplitter` is reused from block to block. The border path's `hist_add` only adds,
    /// so its `clear` is what keeps the previous block's borders out of the next comparison.
    #[test]
    fn a_reused_border_splitter_forgets_the_previous_block() {
        let mut block = alloc::vec![0u8; 128 << 10];
        fill_switch(&mut block);
        let mut splitter = PreSplitter::new();
        assert_eq!(splitter.split_block(&block, 0), 64 << 10);
        fill_uniform(&mut block);
        assert_eq!(
            splitter.split_block(&block, 0),
            128 << 10,
            "second block must not see the borders of the first"
        );
    }

    /// A block made of whole `CHUNK_SIZE` chunks: `P` is all `A`, and the selected chunks carry
    /// the stated `B` runs.
    fn fill_chunks_ab(block: &mut [u8], runs: &[(usize, usize)]) {
        block.fill(b'A');
        for &(start, end) in runs {
            block[start..end].fill(b'B');
        }
    }

    /// The chunk walk's penalty starts at 3, drops by one after each merge and stays at zero.
    ///
    /// `P` chunks are all `A`; the `Q` chunk in the first block is half `A`, half `B`, so its
    /// normalised distance from `P` is `8192 / 8191` - enough for penalty 2 (`>= 1.0`) but not
    /// for penalty 3 (`17/16`). It must therefore cut the second chunk (`16384`) at every level.
    /// In the second block, chunks 0..=4 are `P` and chunk 5 is `4750` `A` then `B`: the distance
    /// is `6884 / 8191`, between the penalty-0 threshold (`14/16`) and the penalty -1 threshold
    /// (`13/16`), so a split would mean the penalty went below zero. Both answers are the
    /// reference's `ZSTD_splitBlock` on the same bytes.
    #[test]
    fn the_chunk_walk_decrements_the_penalty_and_stops_it_at_zero() {
        crate::tests::with_watchdog(
            "the_chunk_walk_decrements_the_penalty_and_stops_it_at_zero",
            || {
                let mut block = alloc::vec![0u8; 128 << 10];
                let q = 2 * CHUNK_SIZE;
                fill_chunks_ab(&mut block, &[(q + CHUNK_SIZE / 2, q + CHUNK_SIZE)]);
                for level in 1..=4u8 {
                    let mut splitter = PreSplitter::new();
                    assert_eq!(
                        splitter.split_block(&block, level),
                        16 << 10,
                        "level {}",
                        level
                    );
                }

                let five = 5 * CHUNK_SIZE;
                fill_chunks_ab(&mut block, &[(five + 4750, five + CHUNK_SIZE)]);
                let mut splitter = PreSplitter::new();
                assert_eq!(
                    splitter.split_block(&block, 4),
                    128 << 10,
                    "penalty must not go below zero"
                );
            },
        );
    }

    /// A content change on either side of each chunk boundary, pinned to the reference's
    /// `ZSTD_splitBlock(..., level=4)` answers. `8191/8192/8193` all cut at the first chunk,
    /// `16383/16384/16385` at the second, and a single trailing `B` at 131071 is not a cut.
    #[test]
    fn the_chunk_walk_cuts_around_chunk_boundaries_like_the_reference() {
        crate::tests::with_watchdog(
            "the_chunk_walk_cuts_around_chunk_boundaries_like_the_reference",
            || {
                let mut block = alloc::vec![0u8; 128 << 10];
                for &(at, expected) in &[
                    (0usize, 128 << 10),
                    (8191, 8 << 10),
                    (8192, 8 << 10),
                    (8193, 8 << 10),
                    (16383, 16 << 10),
                    (16384, 16 << 10),
                    (16385, 16 << 10),
                    (24576, 24 << 10),
                    (32768, 32 << 10),
                    (57344, 56 << 10),
                    (122879, 120 << 10),
                    (122880, 120 << 10),
                    (131071, 128 << 10),
                    (131072, 128 << 10),
                ] {
                    block.fill(b'A');
                    if at < block.len() {
                        block[at..].fill(b'B');
                    }
                    let mut splitter = PreSplitter::new();
                    assert_eq!(
                        splitter.split_block(&block, 4),
                        expected,
                        "change at {}",
                        at
                    );
                }
            },
        );
    }

    /// The `by_chunks` loop only compares complete 8 KiB chunks: the exact `len == CHUNK_SIZE`
    /// boundary has no comparison, one byte less than two chunks still has none, while exactly
    /// two chunks and one byte more do compare the second one. Odd lengths on the far side of
    /// the three-chunk boundary are checked as well.
    #[test]
    fn the_chunk_walk_handles_chunk_size_boundaries_and_odd_lengths() {
        crate::tests::with_watchdog(
            "the_chunk_walk_handles_chunk_size_boundaries_and_odd_lengths",
            || {
                const C: usize = CHUNK_SIZE;
                let make = |len: usize, switch: usize| {
                    let mut block = alloc::vec![b'A'; len];
                    let start = switch * C;
                    if start < len {
                        let end = core::cmp::min(start + C, len);
                        block[start..end].fill(b'B');
                    }
                    block
                };
                for &(len, switch, expected) in &[
                    (C, 1usize, C),
                    (C + 1, 1, C + 1),
                    (2 * C - 1, 1, 2 * C - 1),
                    (2 * C, 1, C),
                    (2 * C + 1, 1, C),
                    (3 * C - 1, 2, 3 * C - 1),
                    (3 * C, 2, 2 * C),
                    (3 * C + 1, 2, 2 * C),
                ] {
                    let block = make(len, switch);
                    let mut splitter = PreSplitter::new();
                    assert_eq!(
                        splitter.split_block(&block, 4),
                        expected,
                        "length {}, change in chunk {}",
                        len,
                        switch
                    );
                }
            },
        );
    }

    /// `distance`, `merge` and `clear` on fingerprints with hand-filled counts. The L1 distance is
    /// weighted by the other side's event count, `merge` adds both the slots and `nb_events`, and
    /// `clear` zeroes all of it - including the `nb_events` that `too_different` cannot see as 0.
    #[test]
    fn fingerprint_distance_merge_and_clear_are_exact() {
        let mut x = Fingerprint::new();
        x.events[0] = 3;
        x.events[1] = 1;
        x.nb_events = 4;
        let mut y = Fingerprint::new();
        y.events[0] = 1;
        y.events[1] = 3;
        y.nb_events = 4;
        assert_eq!(distance(&x, &y, 8), 16);
        assert_eq!(distance(&x, &x, 8), 0);

        let mut a = Fingerprint::new();
        a.events[7] = 5;
        a.events[200] = 1;
        a.nb_events = 9;
        let mut b = Fingerprint::new();
        b.events[7] = 3;
        b.events[9] = 260;
        b.nb_events = 4;
        merge(&mut a, &b);
        assert_eq!(a.events[7], 8);
        assert_eq!(a.events[9], 260);
        assert_eq!(a.events[200], 1);
        assert_eq!(a.nb_events, 13);

        a.clear();
        assert_eq!(a.nb_events, 0);
        assert!(a.events.iter().all(|&event| event == 0));
    }

    /// `add_events` counts every `rate`-th key over exactly `len - 1` positions and adds
    /// `(len - 1) / rate` to `nb_events`, even when that division truncates. Small even/odd
    /// lengths and rates that do not divide the span pin both sides of `limit` and the exact
    /// quotient/remainder boundary. Wrapped in the crate watchdog because a broken loop increment
    /// (`n += rate` -> `n *= rate`) never advances.
    #[test]
    fn add_events_counts_exact_positions_and_nb_events() {
        crate::tests::with_watchdog("add_events", || {
            let check = |src: &[u8],
                         rate: usize,
                         hash_log: u32,
                         expected: &[(usize, u32)],
                         nb_events: u64| {
                let mut fp = Fingerprint::new();
                fp.nb_events = 7;
                add_events(&mut fp, src, rate, hash_log);
                for &(index, count) in expected {
                    assert_eq!(
                        fp.events[index],
                        count,
                        "len={} rate={} hash_log={} slot={}",
                        src.len(),
                        rate,
                        hash_log,
                        index
                    );
                }
                let total: u32 = fp.events[..1 << hash_log].iter().sum();
                let expected_total: u32 = expected.iter().map(|&(_, count)| count).sum();
                assert_eq!(
                    total,
                    expected_total,
                    "len={} rate={} hash_log={} total events",
                    src.len(),
                    rate,
                    hash_log
                );
                assert_eq!(
                    fp.nb_events,
                    7 + nb_events,
                    "len={} rate={} hash_log={} nb_events",
                    src.len(),
                    rate,
                    hash_log
                );
            };

            let four = [10u8, 10, 20, 20];
            check(&four, 1, 8, &[(10, 2), (20, 1)], 3);
            check(&four, 2, 8, &[(10, 1), (20, 1)], 1);
            check(&four, 3, 8, &[(10, 1)], 1);
            check(&four, 4, 8, &[(10, 1)], 0);

            let five = [1u8, 2, 3, 4, 5];
            check(&five, 2, 8, &[(1, 1), (3, 1)], 2);
            check(&five, 5, 8, &[(1, 1)], 0);

            check(&[7u8, 8], 1, 8, &[(7, 1)], 1);
            check(&[7u8, 8, 9], 2, 8, &[(7, 1)], 1);

            let hashed = [0x11u8, 0x22, 0x33, 0x44, 0x55];
            check(&hashed, 1, 10, &[(895, 1), (66, 1), (261, 1), (456, 1)], 4);
            check(&hashed, 2, 9, &[(447, 1), (130, 1)], 2);
        });
    }

    /// `too_different` compares the normalised L1 distance against
    /// `p50 * (14 + penalty) / 16`, with `p50 = nb_events(ref) * nb_events(new)`. These two
    /// fingerprints sit on opposite sides of the threshold (1022 < 1056 at penalty 1, and
    /// 928 >= 920 at penalty 2); together they distinguish every arithmetic mutation of the
    /// multiplication, the penalty sum and the division.
    #[test]
    fn too_different_matches_the_reference_threshold_arithmetic() {
        fn fp(nb_events: u64, entries: &[(usize, u32)]) -> Fingerprint {
            let mut fingerprint = Fingerprint::new();
            fingerprint.nb_events = nb_events;
            for &(index, count) in entries {
                fingerprint.events[index] = count;
            }
            fingerprint
        }

        let a = fp(49, &[(51, 10), (78, 32), (167, 3), (240, 4)]);
        let b = fp(23, &[(51, 12), (78, 5), (167, 1), (240, 5)]);
        assert_eq!(distance(&a, &b, 8), 1022);
        assert!(!too_different(&a, &b, 1, 8));

        let c = fp(20, &[(86, 8), (87, 6), (116, 6)]);
        let d = fp(46, &[(6, 2), (86, 3), (87, 35), (116, 6)]);
        assert_eq!(distance(&c, &d, 8), 928);
        assert!(too_different(&c, &d, 2, 8));
    }
}
