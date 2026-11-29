//! The encoder's compression parameters, as data instead of `match` arms.
//!
//! Before this module the parameters lived as three separate `match`es inside
//! [`crate::encoding::match_generator::MatchGeneratorDriver::reset`], one per knob, and the
//! mapping from a [`CompressionLevel`] to a strategy was a fourth `match` further down the same
//! function. That is fine while every level is a hand-picked set of numbers; it stops being fine
//! as soon as something other than a enum decides them - a command-line `--zstd=wlog=..,clog=..`
//! or a search over parameter space, which is what this type is for.
//!
//! The rule for this type is that it must be able to say exactly what the crate does today,
//! including the parts that are surprising. [`CompressionParameters::from_level`] is therefore not
//! a table of "reasonable" values but a transcription of the current behaviour, and a golden test
//! pins the frame sizes so that a transcription error cannot pass unnoticed.

use super::CompressionLevel;

/// How a level searches for matches.
///
/// The variants are not interchangeable in cost or in output: they run different loops over
/// different state, and the choice is what decides whether a level can find a match behind a hash
/// collision at all.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Strategy {
    /// The reference's `ZSTD_fast`: its own flat window and hash table, one candidate per bucket,
    /// no chain walk and no lookahead.
    ///
    /// Kept apart from [`Strategy::Lazy`] with a depth of zero because the two keep different
    /// state, not because one is a special case of the other.
    Fast,
    /// The reference's `lazy`/`lazy2` search over the suffix store: walk the bucket chain and look
    /// `depth` bytes ahead before committing to a match.
    ///
    /// `depth` 2 is `lazy2`, which is what every level above the first uses here.
    Lazy { depth: u8 },
    /// No matching at all: literals are emitted as they are.
    ///
    /// [`CompressionLevel::Uncompressed`] is the only user. Note that it is *not* [`Strategy::Fast`]
    /// with an empty table - it builds no table and no window, so the fast loop is never reached.
    None,
}

impl Strategy {
    /// The lookahead depth the search loop reads, `0` for everything but [`Strategy::Lazy`].
    ///
    /// The loop takes the same "simple" path for zero as it does for [`Strategy::None`], which is
    /// why level 1 and level 0 share a specialised instantiation of it.
    pub const fn lazy_depth(self) -> u8 {
        match self {
            Strategy::Lazy { depth } => depth,
            Strategy::Fast | Strategy::None => 0,
        }
    }

    /// Whether this strategy keeps a [`super::match_generator::FastWindow`].
    pub const fn uses_fast_window(self) -> bool {
        matches!(self, Strategy::Fast)
    }
}

/// Everything that decides what the encoder emits, per level.
///
/// The three `Option` fields are the reference's parameters this crate does not implement yet.
/// They are here on purpose: a search over parameters has to be able to name them and report them
/// as inapplicable, rather than silently treating "not implemented" as "zero" and returning a
/// result for a configuration it never evaluated.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CompressionParameters {
    /// Window size in 128 KiB blocks, i.e. what the frame header advertises as `windowLog`.
    ///
    /// Two blocks by default; see [`super::match_generator::DEFAULT_WINDOW_BLOCKS`] for why.
    pub window_blocks: usize,
    /// Shortest match worth emitting, and for the fast strategy also the hash key length
    /// (`mls` in the reference's `zstd_fast.c`).
    pub min_match: usize,
    /// How many older occurrences of the same bucket the search walks, `0` for none.
    ///
    /// This is not `1 << searchLog`: the suffix store keeps one slot per bucket, so the equivalent
    /// of the reference's `searchLog` had to be measured rather than translated. See the comment
    /// on the field this value lands in.
    pub chain_depth: u8,
    /// Which search runs.
    pub strategy: Strategy,
    /// The reference's `hashLog`. **Not used.**
    ///
    /// The fast strategy sizes its table from the key length and its own constants; the suffix
    /// store is sized from the window. Carrying the field lets a parameter search report it as
    /// inapplicable instead of silently ignoring it.
    pub hash_log: Option<u32>,
    /// The reference's `searchLog`. **Not used**, and not equivalent to [`Self::chain_depth`]:
    /// that one is a chain walk, this one counts table entries per bucket.
    pub search_log: Option<u32>,
    /// The reference's `targetLength`, the match length at which the search stops early.
    /// **Not used**: the search has no early exit yet.
    pub target_length: Option<u32>,
}

impl CompressionParameters {
    /// The parameters the crate uses for `level` today, value for value.
    ///
    /// This is a transcription, not a design. Every number below is what the code did before this
    /// type existed, and the comments say where each came from. Changing one changes the frame
    /// sizes, so the golden test in `tests` is the guard.
    pub const fn from_level(level: CompressionLevel) -> Self {
        let (min_match, chain_depth, strategy) = match level {
            // The reference's `ZSTD_defaultCParameters` gives level 1 a minimum match of 7 for
            // sources above 256 KB and 6 below; the whole corpus here is below, so 6.
            CompressionLevel::Fastest => (6, 0, Strategy::Fast),
            // Measured, not translated: the suffix store keeps one slot per bucket, so a
            // `searchLog` of 3 from the reference does not mean the same thing. 4 is the value the
            // size sweep landed on for this level.
            CompressionLevel::Default => (5, 4, Strategy::Lazy { depth: 2 }),
            // 24 is where the 1.1 MB book clears the one-percent criterion with margin while the
            // 13.9 MB book still finishes under 700 ms; see the comment on the field.
            CompressionLevel::Better | CompressionLevel::Best => {
                (5, 24, Strategy::Lazy { depth: 2 })
            }
            // Level 0 emits literals and never searches.
            CompressionLevel::Uncompressed => {
                (super::match_generator::MIN_MATCH_LEN, 0, Strategy::None)
            }
        };
        Self {
            window_blocks: super::match_generator::DEFAULT_WINDOW_BLOCKS,
            min_match,
            chain_depth,
            strategy,
            hash_log: None,
            search_log: None,
            target_length: None,
        }
    }

    /// The parameters a parameter search may vary, as `(name, value)`, which is also the order and
    /// the spelling `paramgrill` uses for the ones it shares with the reference.
    ///
    /// Only the implemented knobs are returned. A caller that needs the unimplemented ones has to
    /// ask for them by name and be told they do not apply - that is the point of keeping them as
    /// `None` rather than dropping them from the type.
    pub fn implemented(&self) -> [(&'static str, u64); 4] {
        [
            ("window_blocks", self.window_blocks as u64),
            ("min_match", self.min_match as u64),
            ("chain_depth", self.chain_depth as u64),
            ("strategy", self.strategy.lazy_depth() as u64),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::match_generator::{DEFAULT_WINDOW_BLOCKS, MIN_MATCH_LEN};

    /// The table, spelled out. `from_level` is a transcription of what the encoder did before this
    /// type existed, so the test asserts the transcription rather than deriving it from the same
    /// code it is checking.
    ///
    /// It earns its keep when someone edits `from_level`: the golden frame sizes in `tests` can
    /// only see the levels the fixture happens to exercise, and they cannot see at all whether two
    /// knobs were swapped between levels that both end up compressing well.
    #[test]
    fn the_level_table_is_the_one_that_was_measured() {
        let cases = [
            // level, min_match, chain_depth, strategy
            (
                CompressionLevel::Uncompressed,
                MIN_MATCH_LEN,
                0,
                Strategy::None,
            ),
            (CompressionLevel::Fastest, 6, 0, Strategy::Fast),
            (CompressionLevel::Default, 5, 4, Strategy::Lazy { depth: 2 }),
            (CompressionLevel::Better, 5, 24, Strategy::Lazy { depth: 2 }),
            (CompressionLevel::Best, 5, 24, Strategy::Lazy { depth: 2 }),
        ];
        for (level, min_match, chain_depth, strategy) in cases {
            let p = CompressionParameters::from_level(level);
            assert_eq!(min_match, p.min_match, "{level:?}: min_match");
            assert_eq!(chain_depth, p.chain_depth, "{level:?}: chain_depth");
            assert_eq!(strategy, p.strategy, "{level:?}: strategy");
            assert_eq!(
                DEFAULT_WINDOW_BLOCKS, p.window_blocks,
                "{level:?}: every level uses the default window; only                  FrameCompressor::with_window_blocks changes it"
            );
        }
    }

    /// The unimplemented knobs stay absent, per level, so that a parameter search is told "does not
    /// apply" instead of reading a zero and reporting a configuration it never ran.
    #[test]
    fn the_unimplemented_knobs_are_reported_absent_not_zero() {
        for level in [
            CompressionLevel::Uncompressed,
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Better,
            CompressionLevel::Best,
        ] {
            let p = CompressionParameters::from_level(level);
            assert_eq!(None, p.hash_log, "{level:?}: hash_log");
            assert_eq!(None, p.search_log, "{level:?}: search_log");
            assert_eq!(None, p.target_length, "{level:?}: target_length");
        }
    }

    /// Level 0 emits literals and level 1 uses the fast strategy: both take the simple search loop,
    /// but only one of them keeps a hash table. Conflating them would make level 0 allocate a table
    /// it never fills, and the "simple loop" flag would hide it.
    #[test]
    fn level_zero_and_level_one_are_not_the_same_strategy() {
        let uncompressed = CompressionParameters::from_level(CompressionLevel::Uncompressed);
        let fastest = CompressionParameters::from_level(CompressionLevel::Fastest);
        assert_eq!(0, uncompressed.strategy.lazy_depth());
        assert_eq!(0, fastest.strategy.lazy_depth());
        assert!(!uncompressed.strategy.uses_fast_window());
        assert!(fastest.strategy.uses_fast_window());
    }

    /// A minimum match below the format's floor would ask the encoder for sequences it cannot write.
    #[test]
    fn no_level_asks_for_a_match_shorter_than_the_format_allows() {
        for level in [
            CompressionLevel::Uncompressed,
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Better,
            CompressionLevel::Best,
        ] {
            assert!(
                CompressionParameters::from_level(level).min_match >= MIN_MATCH_LEN,
                "{:?}: min_match is below the format floor",
                level
            );
        }
    }
}
