//! An implementation of the local maximum coverage algorithm
//! described in the paper "Effective Construction of Relative Lempel-Ziv Dictionaries",
//! by Liao, Petri, Moffat, and Wirth, published under the University of Melbourne.
//!
//! See: <https://people.eng.unimelb.edu.au/ammoffat/abstracts/lpmw16www.pdf>
//!
//! Facebook's implementation was also used as a reference.
//! <https://github.com/facebook/zstd/tree/dev/lib/dictBuilder>

use super::DictParams;
use crate::dictionary::frequency::WindowIndex;
use core::convert::TryInto;
use std::collections::HashMap;
use std::vec::Vec;

/// The size of each k-mer
pub(super) const K: usize = 16;

///As found under "4: Experiments - Varying k-mer Size" in the original paper,
/// "when k = 16, across all our text collections, there is a reasonable spread"
///
/// Reasonable range: [6, 16]
pub(super) type KMer = [u8; K];

pub struct Segment {
    /// The actual contents of the segment.
    pub raw: Vec<u8>,
    /// A measure of how "ideal" a given segment would be to include in the dictionary
    ///
    /// Higher is better, there's no upper limit. This number is determined by
    /// estimating the number of occurances in a given epoch
    pub score: usize,
}

impl Eq for Segment {}

impl PartialEq for Segment {
    fn eq(&self, other: &Self) -> bool {
        // We only really care about score in regards to heap order
        self.score == other.score
    }
}

impl PartialOrd for Segment {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Segment {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.score.cmp(&other.score)
    }
}

/// A re-usable allocation containing large allocations
/// that are used multiple times during dictionary construction (once per epoch)
pub struct Context {
    /// Keeps track of the number of occurances of a particular k-mer within an epoch.
    ///
    /// Reset for each epoch.
    pub frequencies: HashMap<KMer, usize>,
}

/// Returns the highest scoring segment of one epoch.
///
/// `epoch` is the slice of the collection being mined - its `segment_size` chunks are the
/// candidates. `sample` is the representative sample the k-mers are scored against, already indexed;
/// the two are different buffers, and passing the sample as the epoch (or the reverse) makes the
/// choice degenerate.
pub fn pick_best_segment(
    params: &DictParams,
    ctx: &mut Context,
    epoch: &'_ [u8],
    sample: &WindowIndex,
) -> Segment {
    let mut segments = epoch.chunks(params.segment_size as usize);
    let first = segments.next().expect("an epoch is at least one segment");
    let mut best_segment: &[u8] = first;
    let mut top_segment_score: usize = score_segment(ctx, sample, first);
    // Score the remaining segments, keeping the best one. The first is scored up front so the
    // borrow of `epoch` that names the winner does not fight with the iterator.
    for segment in segments {
        let segment_score = score_segment(ctx, sample, segment);
        if segment_score > top_segment_score {
            best_segment = segment;
            top_segment_score = segment_score;
        }
    }

    Segment {
        raw: best_segment.into(),
        score: top_segment_score,
    }
}

/// Given a segment, compute the score (or usefulness) of that segment against the entire epoch.
///
/// `score_segment` modifies `ctx.frequencies`. The sample is passed as an index rather than as
/// bytes: the count of a k-mer in it is a lookup, where scanning it per k-mer made a real sample
/// set take minutes.
fn score_segment(ctx: &mut Context, sample: &WindowIndex, segment: &[u8]) -> usize {
    let mut segment_score = 0;
    // Determine the score of each overlapping k-mer
    for window in segment.windows(K) {
        let kmer: &KMer = window.try_into().expect("Failed to make kmer");
        // if the kmer is already in the pool, it recieves a score of zero
        if ctx.frequencies.contains_key(kmer) {
            continue;
        }
        let kmer_score = sample.count(kmer);
        ctx.frequencies.insert(*kmer, kmer_score);
        segment_score += kmer_score;
    }

    segment_score
}

/// Computes the number of epochs and the size of each epoch.
///
/// Returns a (number of epochs, epoch size) tuple.
///
/// A translation of `COVER_epoch_info_t COVER_computeEpochs()` from facebook/zstd.
pub fn compute_epoch_info(
    params: &DictParams,
    max_dict_size: usize,
    num_kmers: usize,
) -> (usize, usize) {
    let min_epoch_size = 10_000; // 10 KiB
    let mut num_epochs: usize = usize::max(1, max_dict_size / params.segment_size as usize);
    let mut epoch_size: usize = num_kmers / num_epochs;
    if epoch_size >= min_epoch_size {
        assert!(epoch_size * num_epochs <= num_kmers);
        return (num_epochs, epoch_size);
    }
    epoch_size = usize::min(min_epoch_size, num_kmers);
    num_epochs = num_kmers / epoch_size;
    (num_epochs, epoch_size)
}

#[cfg(test)]
mod tests {
    use super::{compute_epoch_info, pick_best_segment, Context, Segment, WindowIndex, K};
    use crate::dictionary::DictParams;
    use std::vec::Vec;

    /// `compute_epoch_info` follows `COVER_computeEpochs` and its two branches are distinct.
    ///
    /// With enough k-mers per epoch the split is `num_kmers / num_epochs`; with too few, the
    /// epoch is capped at 10 KiB and the count is recomputed from it. The property that has to
    /// hold in both branches is that the epochs tile the k-mer stream without overrunning it -
    /// and the numbers themselves, because a wrong count silently changes how much of the
    /// collection each pass sees.
    #[test]
    fn epoch_info_tiles_the_kmer_stream() {
        let params = |segment_size| DictParams { segment_size };

        // Big source: 128 KiB dict over 2 KiB segments is 64 epochs, and 4 MiB of k-mers gives
        // an epoch far above the 10 KiB floor, so the first branch is taken.
        let (epochs, size) = compute_epoch_info(&params(2048), 128 * 1024, 4 * 1024 * 1024);
        assert_eq!(
            64, epochs,
            "number of epochs = dictionary size / segment size"
        );
        assert_eq!(4 * 1024 * 1024 / 64, size, "epoch size = kmers / epochs");
        assert!(
            size >= 10_000,
            "the first branch requires epochs of at least 10 KiB"
        );

        // Small source: the same 64 epochs would leave a 64-byte epoch, below the floor, so the
        // epoch is capped at 10 KiB and the count is recomputed from it.
        let (epochs, size) = compute_epoch_info(&params(2048), 128 * 1024, 100_000);
        assert_eq!(10_000, size, "a small epoch is raised to 10 KiB");
        assert_eq!(
            10, epochs,
            "the number of epochs is recalculated: 100000 / 10000"
        );
        assert!(
            epochs * size <= 100_000,
            "epochs must not go past the kmer stream"
        );

        // A source smaller than one epoch: a single epoch of the whole stream.
        let (epochs, size) = compute_epoch_info(&params(2048), 128 * 1024, 5_000);
        assert_eq!(1, epochs);
        assert_eq!(5_000, size);

        // The invariant over a sweep, including boundaries of the floor.
        for num_kmers in [1usize, 9_999, 10_000, 10_001, 65_536, 1_000_000] {
            for dict_size in [1024usize, 8192, 131_072] {
                let (epochs, size) = compute_epoch_info(&params(2048), dict_size, num_kmers);
                assert!(epochs >= 1, "there is always at least one epoch");
                assert!(size >= 1, "epoch size is always at least a byte");
                assert!(
                    epochs * size <= num_kmers,
                    "epochs ({}) x size ({}) must not exceed {} kmers",
                    epochs,
                    size,
                    num_kmers
                );
            }
        }
    }

    /// The best segment is the one whose k-mers occur most often in the collection.
    ///
    /// `score_segment` adds `estimate_frequency` for every k-mer it has not seen yet, so a
    /// segment made of a k-mer that appears throughout the collection outscores one that appears
    /// only where it stands. The context is reset per epoch, which is why the caller owns it.
    #[test]
    fn the_frequent_segment_wins_and_its_score_is_positive() {
        let segment_size = 32usize;
        let params = DictParams {
            segment_size: segment_size as u32,
        };

        // Four segments: two of `a`, then two of `b`, then a long tail of `b`-k-mers so that
        // `b` is the frequent one. The `a` segments appear nowhere else.
        let mut collection: Vec<u8> = Vec::new();
        collection.extend(core::iter::repeat_n(b'a', segment_size));
        collection.extend(core::iter::repeat_n(b'b', segment_size));
        collection.extend(core::iter::repeat_n(b'b', K * 40));

        let mut ctx = Context {
            frequencies: std::collections::HashMap::new(),
        };
        let best = pick_best_segment(
            &params,
            &mut ctx,
            &collection,
            &WindowIndex::new(&collection, K),
        );

        assert_eq!(segment_size, best.raw.len(), "segment of size segment_size");
        assert!(
            best.raw.iter().all(|&byte| byte == b'b'),
            "the segment from the frequent k-mer must win"
        );
        assert!(best.score > 0, "the winner must have a positive score");
        assert!(
            !ctx.frequencies.is_empty(),
            "the estimate must fill the epoch frequency table"
        );

        // A single k-mer's contribution is its estimated frequency, and the estimate is at least
        // one for a k-mer that is present at all.
        let kmer = [b'b'; K];
        assert!(
            ctx.frequencies.get(&kmer).copied().unwrap_or(0) >= 1,
            "the frequency of a present k-mer is at least one"
        );
    }

    /// Segments order by score, which is what the selection heap relies on.
    #[test]
    fn segments_order_by_score() {
        let low = Segment {
            raw: alloc::vec![0u8; K],
            score: 3,
        };
        let high = Segment {
            raw: alloc::vec![1u8; K],
            score: 7,
        };
        assert!(
            high > low,
            "the segment with the higher score must be larger"
        );
        assert!(low < high);
        assert!(
            low == Segment {
                raw: alloc::vec![9u8; K],
                score: 3
            },
            "comparison is by score, not by content"
        );
        assert!(
            low != high,
            "segments with different counts must not be equal"
        );
    }

    /// On equal scores `pick_best_segment` keeps the first segment, not the last.
    ///
    /// A collection of two segments of `2 * K` bytes: a segment of `a` and a segment of `b`. In a 64-byte
    /// sample each of the k-mers `[a; K]` and `[b; K]` occurs 17 times, so both scores
    /// equal 17. A strict `>` keeps the first segment; `>=` would overwrite the winner with the second.
    #[test]
    fn equal_scores_keep_the_first_segment() {
        let segment_size = 2 * K;
        let params = DictParams {
            segment_size: segment_size as u32,
        };

        let mut collection: Vec<u8> = Vec::new();
        collection.extend(core::iter::repeat_n(b'a', segment_size));
        collection.extend(core::iter::repeat_n(b'b', segment_size));

        let mut ctx = Context {
            frequencies: std::collections::HashMap::new(),
        };
        let best = pick_best_segment(
            &params,
            &mut ctx,
            &collection,
            &WindowIndex::new(&collection, K),
        );

        assert_eq!(segment_size, best.raw.len(), "segment of size segment_size");
        assert_eq!(17, best.score, "both scores equal 17");
        assert!(
            best.raw.iter().all(|&byte| byte == b'a'),
            "on equal scores the first segment wins"
        );
    }
}
