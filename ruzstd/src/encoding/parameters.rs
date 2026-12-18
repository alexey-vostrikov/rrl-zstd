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

use super::{CompressionLevel, NumericLevel};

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
    /// The reference's `btlazy2`: the same lookahead as `Lazy { depth: 2 }`, searching a binary
    /// tree instead of the bucket chain.
    ///
    /// In 1.4.8 `ZSTD_compressBlock_btlazy2` is `ZSTD_compressBlock_lazy_generic(...,
    /// search_binaryTree, 2, ...)` - one loop, two search functions - so this is a variant of the
    /// lazy loop rather than a loop of its own. What differs is where a candidate comes from: a
    /// tree keyed on five bytes whose nodes hold every position of the block, searched by
    /// descending from the bucket head (`ZSTD_insertBtAndGetAllMatches`), instead of walking a
    /// chain of older bucket occupants. The tree finds matches behind a run of hash collisions that
    /// a fixed-depth chain walk never reaches, which is what the reference buys at level 9 for
    /// sources up to 16 KiB.
    ///
    /// It keeps no flat window: the tree, like the suffix store, indexes the block and its
    /// predecessors in `window`.
    BtLazy2,
    /// The reference's `ZSTD_compressBlock_greedy`, which in 1.4.8 is
    /// `ZSTD_compressBlock_lazy_generic` with `depth == 0`.
    ///
    /// It walks the same bucket chain as [`Strategy::Lazy`] and commits to what it finds at the
    /// cursor without looking ahead. What makes it a variant rather than `Lazy { depth: 0 }` is
    /// the other half of the reference's depth-0 path: before searching, it tests the *first*
    /// repeat offset one byte ahead of the cursor and, on a hit, stores that match immediately
    /// with no hash search at all. The bytes up to that byte become the literals of the sequence.
    ///
    /// Unlike [`Strategy::Fast`] it searches the suffix store, so it keeps a chain and can find a
    /// match behind a bucket collision; unlike [`Strategy::Lazy`] it never pays for a second
    /// probe.
    Greedy,
    /// The reference's `ZSTD_dfast`, ported from `ZSTD_compressBlock_doubleFast_generic`.
    ///
    /// Two hash tables instead of one: a long one keyed on eight bytes (`hashLog` bits) and a short
    /// one keyed on `minMatch` bytes (`chainLog` bits). A candidate from the long table is tried
    /// first; when only the short table hits, the long table is probed one byte further on before
    /// the short candidate is accepted. Every probed position is written into both tables, and
    /// unlike [`Strategy::Fast`] the loop has no growing step term from `targetLength` - in 1.4.8
    /// `targetLength` is not read by `zstd_double_fast.c` at all.
    ///
    /// It keeps a flat window and its own tables, like [`Strategy::Fast`], so it is not a depth of
    /// the suffix-store search: `lazy_depth` is 0 and `chain_depth` is 0 for it.
    DFast,
    /// No matching at all: literals are emitted as they are.
    ///
    /// [`CompressionLevel::Uncompressed`] is the only user. Note that it is *not* [`Strategy::Fast`]
    /// with an empty table - it builds no table and no window, so the fast loop is never reached.
    None,
    /// The reference's `ZSTD_compressBlock_btopt`: a binary tree plus an optimal parser that
    /// prices whole candidate sequences before choosing.
    ///
    /// Named because `ZSTD_defaultCParameters` builds levels 16 and 17 from it, so a table that
    /// translated those levels to something else would be describing a level it does not have.
    BtOpt,
    /// The reference's `ZSTD_compressBlock_btultra`, level 18.
    ///
    /// It shares the `opt2` parser with [`Self::BtUltra2`]; what differs is the row it runs with,
    /// which asks for `minMatch == 3`.
    BtUltra,
    /// The reference's `ZSTD_compressBlock_btultra2`, levels 19 to 22.
    BtUltra2,
}

impl Strategy {
    /// The reference's numeric id for this strategy, as `ZSTD_strategy` numbers it.
    ///
    /// The long-distance matcher's parameters are derived from that number
    /// (`ZSTD_ldm_adjustParameters`: the split rate is `7 - strategy/3`, and `btultra` and up halve
    /// the minimum length), so a strategy without an id cannot be asked for LDM at all.
    pub(crate) fn reference_id(self) -> u8 {
        match self {
            Self::Fast => 1,
            Self::DFast => 2,
            Self::Greedy => 3,
            Self::Lazy { depth: 1 } => 4,
            Self::Lazy { .. } => 5,
            Self::BtLazy2 => 6,
            Self::BtOpt => 7,
            Self::BtUltra => 8,
            Self::BtUltra2 => 9,
            Self::None => 0,
        }
    }

    /// The inverse of [`Self::reference_id`], for a `--zstd=strat=#` value.
    ///
    /// Zero is the reference's "keep the level's strategy" and answers `None`; so does any number
    /// outside `1..=9`, which `ZSTD_CCtx_setParameter` would reject with `parameter_outOfBound`.
    pub const fn from_reference_id(id: u32) -> Option<Self> {
        match id {
            1 => Some(Self::Fast),
            2 => Some(Self::DFast),
            3 => Some(Self::Greedy),
            4 => Some(Self::Lazy { depth: 1 }),
            5 => Some(Self::Lazy { depth: 2 }),
            6 => Some(Self::BtLazy2),
            7 => Some(Self::BtOpt),
            8 => Some(Self::BtUltra),
            9 => Some(Self::BtUltra2),
            _ => None,
        }
    }

    /// Whether the matcher can run this strategy.
    ///
    /// Every strategy `ZSTD_defaultCParameters` names now runs, so this answers `true`
    /// unconditionally. It stays as the single place callers ask the question: the CLI and the
    /// frame compressor must not have to know which strategies are wired, and a strategy that
    /// stops being runnable should fail in one named spot rather than a `unreachable!()` deep in
    /// the matcher.
    ///
    /// History worth keeping: the three optimal parsers sat in the enum long before they ran,
    /// because hiding them would have made the parameter table lie about levels 16 to 22.
    pub const fn is_implemented(self) -> bool {
        // `btultra` and `btultra2` need the HC3 table: their rows ask for `minMatch == 3` and a
        // tree descent reads eight bytes at a time - see
        // `BtTree::insert_and_find_first_index_hash3`.
        true
    }

    /// The lookahead depth the search loop reads, `0` for everything but [`Strategy::Lazy`].
    ///
    /// The loop takes the same "simple" path for zero as it does for [`Strategy::None`], which is
    /// why level 1 and level 0 share a specialised instantiation of it.
    ///
    /// [`Strategy::BtLazy2`] answers 2: it runs the same lookahead, and only its search differs.
    /// The reference's `optLevel` argument to `ZSTD_compressBlock_opt_generic`.
    ///
    /// Only two values exist in 1.6.0: `ZSTD_compressBlock_opt0` passes 0 (`zstd_opt.c:1448`) and
    /// that is `btopt`; `ZSTD_compressBlock_opt2` passes 2 (`:1457`) and **both** `btultra` and
    /// `btultra2` go through it. There is no 1 - an earlier version of this function answered 1
    /// for `btultra`, which no reference call site produces.
    pub const fn opt_level(self) -> u8 {
        match self {
            Strategy::BtOpt => 0,
            Strategy::BtUltra | Strategy::BtUltra2 => 2,
            _ => 0,
        }
    }

    /// Whether this strategy can have the post-block splitter: `strategy >= btopt`
    /// (`ZSTD_resolveBlockSplitterMode`, `zstd_compress.c:269`). The `windowLog >= 17` half lives on
    /// [`CompressionParameters::block_splitter`], because it is a property of the resolved row.
    pub const fn uses_block_splitter(self) -> bool {
        matches!(
            self,
            Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2
        )
    }

    /// Whether this strategy runs the optimal parser rather than the lazy loop.
    ///
    /// The same three strategies that split blocks also run the optimal parser; the reference
    /// expresses both as `strategy >= ZSTD_btopt`. It is still a separate question for callers,
    /// so it delegates rather than making them test the block-splitter flag.
    pub const fn uses_opt_parser(self) -> bool {
        self.uses_block_splitter()
    }

    pub const fn lazy_depth(self) -> u8 {
        match self {
            Strategy::Lazy { depth } => depth,
            Strategy::BtLazy2 => 2,
            // The optimal parsers price whole sequences rather than looking ahead a fixed number
            // of bytes; they never reach the loop, and answering 0 keeps the match exhaustive.
            Strategy::Greedy
            | Strategy::Fast
            | Strategy::DFast
            | Strategy::None
            | Strategy::BtOpt
            | Strategy::BtUltra
            | Strategy::BtUltra2 => 0,
        }
    }

    /// The reference's `ZSTD_strategy` number: `fast` 1 through `btultra2` 9, zero for "none".
    ///
    /// Needed wherever the reference indexes on the number rather than on behaviour:
    /// `splitLevels[]` in `ZSTD_optimalBlockSize`, `ZSTD_minLiteralsToCompress`, and the
    /// `strategy < ZSTD_lazy` test that turns on `HUF_flags_preferRepeat`. This crate's enum has
    /// its own order because `Lazy { depth }` covers two of the reference's values, so the
    /// translation has to be explicit - comparing our discriminants would put `Greedy` above
    /// `Lazy` and silently give greedy the lazy levels' literals threshold.
    pub const fn reference_index(self) -> u32 {
        match self {
            Strategy::None => 0,
            Strategy::Fast => 1,
            Strategy::DFast => 2,
            // `greedy`: the same loop as `lazy` with no lookahead.
            Strategy::Greedy | Strategy::Lazy { depth: 0 } => 3,
            Strategy::Lazy { depth: 1 } => 4,
            Strategy::Lazy { .. } => 5,
            Strategy::BtLazy2 => 6,
            Strategy::BtOpt => 7,
            Strategy::BtUltra => 8,
            Strategy::BtUltra2 => 9,
        }
    }

    /// Whether this strategy searches a binary tree rather than a bucket chain.
    ///
    /// The one question the matcher asks to pick its search; the loop above it is shared, so
    /// everything else about `BtLazy2` reads as `lazy2`.
    pub const fn uses_bt_tree(self) -> bool {
        // `btultra` and `btultra2` run the same optimal parser as `btopt` - `ZSTD_compressBlock_opt2`
        // rather than `opt_generic` for the depth, but the tree, the prices and the chain walk are
        // the same ones. Leaving them out built no tree at all, so `bt_buf` stayed empty and the
        // parser panicked on a 131 072-byte block of a zero-length buffer instead of reporting a
        // sequence stream.
        matches!(
            self,
            Strategy::BtLazy2 | Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2
        )
    }

    /// Whether this strategy uses the row-based match finder.
    ///
    /// In 1.6.0 `ZSTD_rowMatchFinderSupported` covers greedy, lazy and lazy2 (levels 5..12) above
    /// `windowLog == 14`. Only `lazy2` is routed here so far, because only there is the sequence
    /// stream verified identical to the reference: levels 7..12 match exactly on 400 KB, while
    /// greedy and lazy still differ, so pointing them at the finder would trade a working path for
    /// an unverified one. The remaining difference is in the loop those two share with `lazy2`, not
    /// in the finder, and it is tracked separately.
    /// Whether the reference gives this strategy the row finder: `strategy >= ZSTD_greedy &&
    /// strategy <= ZSTD_lazy2` (`zstd_compress.c:238`). The window test that goes with it lives on
    /// [`CompressionParameters::row_finder`], because it is a property of the row and not of the
    /// strategy.
    pub const fn supports_row_finder(self) -> bool {
        matches!(self, Strategy::Greedy | Strategy::Lazy { .. })
    }

    /// Whether this strategy is the reference's greedy loop.
    ///
    /// Kept as its own question rather than derived from `lazy_depth() == 0`: the fast strategy
    /// and the no-op strategy share that depth, and neither runs the greedy loop.
    pub const fn is_greedy(self) -> bool {
        matches!(self, Strategy::Greedy)
    }

    /// Whether this strategy keeps a [`super::match_generator::FastWindow`].
    pub const fn uses_fast_window(self) -> bool {
        matches!(self, Strategy::Fast)
    }

    /// Whether this strategy keeps a [`super::match_generator::DFastWindow`].
    ///
    /// Separate from [`Self::uses_fast_window`] because the two windows are different state - one
    /// table against two - and a single flag would let the wrong loop read the wrong tables.
    pub const fn uses_dfast_window(self) -> bool {
        matches!(self, Strategy::DFast)
    }
}

/// The seven `ZSTD_compressionParameters` fields `--zstd=` can name, with the reference's
/// "zero means keep the level's value" convention expressed as `None`.
///
/// Kept separate from [`CompressionParameters`] because the two answer different questions: this
/// is what the user asked for, the other is what the engine resolved for a particular source.
/// `-vvvv` prints this over the resolved row, exactly as `printActualCParams` does.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CompressionParameterOverrides {
    pub window_log: Option<u32>,
    pub chain_log: Option<u32>,
    pub hash_log: Option<u32>,
    pub search_log: Option<u32>,
    pub min_match: Option<u32>,
    pub target_length: Option<u32>,
    pub strategy: Option<u32>,
}

/// Everything that decides what the encoder emits, per level.
///
/// The four `Option` fields are the reference's table columns beyond the ones this crate grew
/// up with. They are `None` for every measured named level, which keeps those levels' behaviour
/// byte for byte what it was, and `Some` for every numeric level (and for `Best`, which is the
/// numeric 19 row), where they are read: `hash_log` sizes the fast strategies' tables,
/// `chain_log` sizes dfast's short table, `search_log` is what `chain_depth` is derived from,
/// and `target_length` is the fast loop's initial step and the optimal parser's
/// `sufficient_len`; see its field.
///
/// Keeping them as `Option` rather than defaulting to a number is what lets a parameter search
/// tell "not applicable to this strategy" from "zero", instead of reporting a configuration it
/// never ran.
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
    /// The reference's `hashLog`: bits of the fast strategies' hash table.
    ///
    /// `Some` for numeric levels and `None` for the named ones. It sizes
    /// [`super::match_generator::FastWindow`]'s table and the *long* table of
    /// [`super::match_generator::DFastWindow`], which is the same thing the reference's
    /// `hBitsL = cParams->hashLog` does. It does not size the suffix store: that store keeps
    /// one slot per bucket plus a chain, sized from the block length, not the reference's
    /// open-addressing chain table, so its bucket count is not this parameter.
    pub hash_log: Option<u32>,
    /// The reference's `chainLog`.
    ///
    /// `Some` for numeric levels. It sizes dfast's *short* table (`hBitsS = cParams->chainLog`
    /// in `zstd_double_fast.c`), which is keyed on the minimum match length and is a different
    /// size from the long table on purpose. The suffix-store strategies do not read it: their
    /// bucket count is fixed by the block length.
    pub chain_log: Option<u32>,
    /// The reference's `searchLog`, the number of table entries per bucket the chain search
    /// visits.
    ///
    /// It is not stored directly: the matcher's [`Self::chain_depth`] is derived from it as
    /// `(1 << search_log) - 1`, because our store probes the bucket head plus `chain_depth`
    /// older entries while the reference's `ZSTD_HcFindBestMatch_generic` counts
    /// `nbAttempts = 1 << searchLog` probes in total. The number is kept as well so a report
    /// can print the reference's column rather than our translation of it.
    pub search_log: Option<u32>,
    /// The reference's `targetLength`, the match length at which the search stops early.
    ///
    /// Read in two places. The fast loop takes its *initial* step from it through
    /// [`super::match_generator::fast_step_size`], which is `zstd_fast.c`'s
    /// `stepSize = targetLength + !targetLength + 1`: a row with 0 starts at two bytes, and a
    /// negative level is exactly this field set to `-level`, so `--fast=5` starts at six. The
    /// step still grows with the distance from the last match at the reference's
    /// `kSearchStrength` (`FAST_STEP_SHIFT`), which is a separate knob. The optimal parser reads
    /// it as `sufficient_len` (`zstd_opt.c`).
    ///
    /// Every row this crate reaches has `targetLength` 0, 2, 4, 8, 16 or 999; the negative levels
    /// add 1 through 131072.
    pub target_length: Option<u32>,
    /// Whether the row-based match finder runs instead of the hash chain.
    ///
    /// `ZSTD_resolveRowMatchFinderMode` (`zstd_compress.c:251`) decides it from the strategy *and*
    /// the window: `ZSTD_rowMatchFinderSupported` is `strategy >= ZSTD_greedy && strategy <=
    /// ZSTD_lazy2`, and the mode is enabled only when `windowLog > 14`. Below that the reference
    /// runs the hash chain, which reaches candidates through `chainTable` with a different probe
    /// budget and a different stopping rule.
    ///
    /// This was a strategy-only test, with a comment claiming "a window wider than 14 bits, which
    /// is every input this project measures" - a claim never checked and false: 2 048 to 16 384
    /// bytes are windowLog 11..14, and levels 4 to 8 diverged on all of them because the port ran
    /// the row finder where the reference runs the chain.
    pub row_finder: bool,
    /// Whether [`Self::row_finder`] was set by the caller rather than resolved from the row.
    ///
    /// `--no-row-match-finder` must survive a later window change; the `auto` answer must not.
    /// `ZSTD_CCtx_setParameter(ZSTD_c_useRowMatchFinder, ...)` and
    /// `ZSTD_resolveRowMatchFinderMode` are two different stages in the reference, and only the
    /// first one is sticky.
    pub row_finder_locked: bool,
    /// Whether the post-block splitter runs: `ZSTD_resolveBlockSplitterMode`, `strategy >= btopt`
    /// **and** `windowLog >= 17`.
    ///
    /// The window half is load-bearing exactly as it is for the row finder. `uses_block_splitter`
    /// used to answer from the strategy alone, with a comment saying the caller checks `windowLog`
    /// and no caller did. On the 65 536-byte log at level 13, where `windowLog` is 16, this port
    /// split the block into 4 435 + 2 644 bytes while the reference emits one block of 7 145, and
    /// the frame came out 63 bytes smaller with an identical sequence stream. The split was the
    /// whole difference.
    pub block_splitter: bool,
    /// The row's `windowLog` after `ZSTD_adjustCParams_internal` shrank it to the source.
    ///
    /// Carried because the hash chain's bounds are the reference's own, not the matcher's: its
    /// `lowLimit` is `curr - (1 << windowLog)`, so the number has to survive the resolution.
    pub window_log: u32,
}

/// The size bands the reference uses to pick parameters, in bytes.
///
/// `ZSTD_defaultCParameters` is a four-row table selected by `srcSize`, and the rows differ in more
/// than rounding: the minimum match length alone moves between 7, 6 and 5 for the same level. Using
/// one row for every input is what makes a 1.5 KB descriptor compress 7 % worse than the reference
/// while a 13.9 MB book compresses 0.5 % better - the parameters that suit a large source are not
/// the ones that suit a small block.
///
/// The boundaries are the reference's, and the comparison is `<=` on each: 16384 belongs to the
/// 16 KiB row, 16385 to the 128 KiB one.
pub const BAND_256K: u64 = 256 * 1024;
pub const BAND_128K: u64 = 128 * 1024;
pub const BAND_16K: u64 = 16 * 1024;

/// The largest window the matcher keeps, in 128 KiB blocks - `windowLog` 27.
///
/// Exposed because a caller that speaks the reference's language (`paramgrill`) has to know where
/// our window quantisation stops: `set_window_blocks` refuses more than this, and the count is the
/// format's ceiling - 16 384 blocks of 128 KiB, `windowLog` 31 - so nothing the reference can name
/// is refused here. The matcher allocates by source size, so a smaller input never pays for the
/// widest value.
pub const MAX_WINDOW_BLOCKS: usize = super::match_generator::MAX_WINDOW_BLOCKS;

/// Which parameter row applies to a source of this size.
///
/// `None` means the size is not known up front, which is the case for a caller that hands over a
/// `Read` without declaring a length. The reference treats that as a large source and takes the
/// first row; so does this, and the reasoning is the same: guessing small would handicap the
/// common case of compressing a whole file, and guessing large only costs parameters a small input
/// does not benefit from.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SizeBand {
    /// Larger than 256 KiB, or unknown.
    Large,
    /// 128 KiB to 256 KiB.
    Medium,
    /// 16 KiB to 128 KiB.
    Small,
    /// Up to 16 KiB.
    Tiny,
}

impl SizeBand {
    pub const fn of(src_size: Option<u64>) -> Self {
        match src_size {
            None => SizeBand::Large,
            Some(n) if n > BAND_256K => SizeBand::Large,
            Some(n) if n > BAND_128K => SizeBand::Medium,
            Some(n) if n > BAND_16K => SizeBand::Small,
            Some(_) => SizeBand::Tiny,
        }
    }

    /// Row index into [`DEFAULT_PARAMETERS`], in the reference's `tableID` order: 0 is the
    /// "any srcSize" row, 3 the "srcSize <= 16 KB" one.
    const fn index(self) -> usize {
        match self {
            SizeBand::Large => 0,
            SizeBand::Medium => 1,
            SizeBand::Small => 2,
            SizeBand::Tiny => 3,
        }
    }
}

/// The reference's strategy column, named as `zstd_compress.c` names it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ReferenceStrategy {
    Fast,
    DFast,
    Greedy,
    Lazy,
    Lazy2,
    /// Binary-tree lazy. The reference's `ZSTD_compressBlock_btlazy2`, i.e.
    /// [`Strategy::BtLazy2`]: the same lazy lookahead as `lazy2` with the search descending a
    /// binary tree.
    BtLazy2,
    /// The reference's `ZSTD_compressBlock_btopt`: a binary tree plus an optimal parser that
    /// prices every candidate sequence before choosing.
    BtOpt,
    /// `ZSTD_compressBlock_btultra`, the reference's level 18.
    BtUltra,
    /// `ZSTD_compressBlock_btultra2`, levels 19 to 22.
    BtUltra2,
}

/// One row of `ZSTD_defaultCParameters`: `(W, C, H, S, L, TL, strategy)` plus the decoded names.
#[derive(Copy, Clone, Debug)]
struct ReferenceRow {
    window_log: u32,
    chain_log: u32,
    hash_log: u32,
    search_log: u32,
    min_match: u32,
    target_length: u32,
    strategy: ReferenceStrategy,
}

/// The shortest match a row's search can actually be asked for.
///
/// The reference's own lower bound on the **search key**, `MAX(4, MIN(6, minMatch))`.
///
/// `GEN_ZSTD_BT_SEARCH_FN`, `GEN_ZSTD_HC_SEARCH_FN` and `GEN_ZSTD_ROW_SEARCH_FN` in `zstd_lazy.c`
/// each open with `assert(MAX(4, MIN(6, ms->cParams.minMatch)) == mls)`: a tree or row descent
/// reads at least four bytes, so a row that asks for three is searched with four, and one that asks
/// for seven with six. `ZSTD_hashPtr` has no `case 3` either, so a three-byte key hashes with
/// `ZSTD_hash4` - the same four bytes. Four is therefore the floor the reference itself uses.
///
/// The three optimal parsers keep 3 when their row asks for it: the three-byte matches come from
/// the separate HC3 table, which `ZSTD_BtGetAllMatches` reaches exactly when `mls == 3`
/// (`zstd_opt.c:696`), not from the tree key. The tree key stays four bytes there
/// (`ZSTD_hashPtr` has no `case 3`), and the hits come from
/// `BtTree::insert_and_find_first_index_hash3`. Holding `BtOpt` at 4 dropped those hits: on the
/// 131 072-byte log at level 14 the reference emits `40 literals, offset 9, len 3` at 421 while
/// this port emitted 43 literals and a four-byte match.
///
/// This used to return `MIN_MATCH_LEN` (5) for every non-optimal strategy, which quietly replaced
/// the `minMatch = 4` rows with 5: every source below 256 KiB diverged because of it (levels 4 to
/// 12 at 131 072 bytes), while 400 KiB and up stayed equal because those rows ask for 5 anyway.
const fn min_match_floor(strategy: Strategy) -> u32 {
    match strategy {
        Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2 => 3,
        _ => 4,
    }
}

/// Shorthand for the table below, so each row stays one line and reads like the C source.
const fn ref_row(
    window_log: u32,
    chain_log: u32,
    hash_log: u32,
    search_log: u32,
    min_match: u32,
    target_length: u32,
    strategy: ReferenceStrategy,
) -> ReferenceRow {
    ReferenceRow {
        window_log,
        chain_log,
        hash_log,
        search_log,
        min_match,
        target_length,
        strategy,
    }
}

/// `ZSTD_defaultCParameters` from zstd 1.4.8, for the whole level axis: 0 to 22.
///
/// Indexed `[band][level]`. Row 0 is the reference's "base for negative levels": negative levels
/// take it and set `targetLength` to `-level`, which the fast loop reads as its step, so
/// `--fast=5` searches a fifth as densely as level 0 and level 1 does not use this row at all.
///
/// Transcribed from `lib/compress/zstd_compress.c` and cross-checked against
/// `ZSTD_getCParams` output in `docs/cparams-1.6.0.tsv`, which
/// `scripts/cparams_dump.c` regenerates for levels -10..=22 over nine source sizes. The
/// 262 144-byte row is the boundary case: the reference compares `<=`, so it takes the
/// `<= 256 KB` row, and the dump agrees.
const DEFAULT_PARAMETERS: [[ReferenceRow; 23]; 4] = [
    // "default" - for any srcSize > 256 KB
    [
        ref_row(19, 12, 13, 1, 6, 1, ReferenceStrategy::Fast), // row 0, the baseline the negative levels are built on
        ref_row(19, 13, 14, 1, 7, 0, ReferenceStrategy::Fast), // level 1
        ref_row(20, 15, 16, 1, 6, 0, ReferenceStrategy::Fast), // level 2
        ref_row(21, 16, 17, 1, 5, 0, ReferenceStrategy::DFast), // level 3
        ref_row(21, 18, 18, 1, 5, 0, ReferenceStrategy::DFast), // level 4
        ref_row(21, 18, 19, 3, 5, 2, ReferenceStrategy::Greedy), // level 5
        ref_row(21, 18, 19, 3, 5, 4, ReferenceStrategy::Lazy), // level 6
        ref_row(21, 19, 20, 4, 5, 8, ReferenceStrategy::Lazy), // level 7
        ref_row(21, 19, 20, 4, 5, 16, ReferenceStrategy::Lazy2), // level 8
        ref_row(22, 20, 21, 4, 5, 16, ReferenceStrategy::Lazy2), // level 9
        ref_row(22, 21, 22, 5, 5, 16, ReferenceStrategy::Lazy2), // level 10
        ref_row(22, 21, 22, 6, 5, 16, ReferenceStrategy::Lazy2), // level 11
        ref_row(22, 22, 23, 6, 5, 32, ReferenceStrategy::Lazy2), // level 12
        ref_row(22, 22, 22, 4, 5, 32, ReferenceStrategy::BtLazy2), // level 13
        ref_row(22, 22, 23, 5, 5, 32, ReferenceStrategy::BtLazy2), // level 14
        ref_row(22, 23, 23, 6, 5, 32, ReferenceStrategy::BtLazy2), // level 15
        ref_row(22, 22, 22, 5, 5, 48, ReferenceStrategy::BtOpt), // level 16
        ref_row(23, 23, 22, 5, 4, 64, ReferenceStrategy::BtOpt), // level 17
        ref_row(23, 23, 22, 6, 3, 64, ReferenceStrategy::BtUltra), // level 18
        ref_row(23, 24, 22, 7, 3, 256, ReferenceStrategy::BtUltra2), // level 19
        ref_row(25, 25, 23, 7, 3, 256, ReferenceStrategy::BtUltra2), // level 20
        ref_row(26, 26, 24, 7, 3, 512, ReferenceStrategy::BtUltra2), // level 21
        ref_row(27, 27, 25, 9, 3, 999, ReferenceStrategy::BtUltra2), // level 22
    ],
    // for srcSize <= 256 KB
    [
        ref_row(18, 12, 13, 1, 5, 1, ReferenceStrategy::Fast), // row 0, the baseline the negative levels are built on
        ref_row(18, 13, 14, 1, 6, 0, ReferenceStrategy::Fast), // level 1
        ref_row(18, 14, 14, 1, 5, 0, ReferenceStrategy::DFast), // level 2
        ref_row(18, 16, 16, 1, 4, 0, ReferenceStrategy::DFast), // level 3
        ref_row(18, 16, 17, 3, 5, 2, ReferenceStrategy::Greedy), // level 4
        ref_row(18, 17, 18, 5, 5, 2, ReferenceStrategy::Greedy), // level 5
        ref_row(18, 18, 19, 3, 5, 4, ReferenceStrategy::Lazy), // level 6
        ref_row(18, 18, 19, 4, 4, 4, ReferenceStrategy::Lazy), // level 7
        ref_row(18, 18, 19, 4, 4, 8, ReferenceStrategy::Lazy2), // level 8
        ref_row(18, 18, 19, 5, 4, 8, ReferenceStrategy::Lazy2), // level 9
        ref_row(18, 18, 19, 6, 4, 8, ReferenceStrategy::Lazy2), // level 10
        ref_row(18, 18, 19, 5, 4, 12, ReferenceStrategy::BtLazy2), // level 11
        ref_row(18, 19, 19, 7, 4, 12, ReferenceStrategy::BtLazy2), // level 12
        ref_row(18, 18, 19, 4, 4, 16, ReferenceStrategy::BtOpt), // level 13
        ref_row(18, 18, 19, 4, 3, 32, ReferenceStrategy::BtOpt), // level 14
        ref_row(18, 18, 19, 6, 3, 128, ReferenceStrategy::BtOpt), // level 15
        ref_row(18, 19, 19, 6, 3, 128, ReferenceStrategy::BtUltra), // level 16
        ref_row(18, 19, 19, 8, 3, 256, ReferenceStrategy::BtUltra), // level 17
        ref_row(18, 19, 19, 6, 3, 128, ReferenceStrategy::BtUltra2), // level 18
        ref_row(18, 19, 19, 8, 3, 256, ReferenceStrategy::BtUltra2), // level 19
        ref_row(18, 19, 19, 10, 3, 512, ReferenceStrategy::BtUltra2), // level 20
        ref_row(18, 19, 19, 12, 3, 512, ReferenceStrategy::BtUltra2), // level 21
        ref_row(18, 19, 19, 13, 3, 999, ReferenceStrategy::BtUltra2), // level 22
    ],
    // for srcSize <= 128 KB
    [
        ref_row(17, 12, 12, 1, 5, 1, ReferenceStrategy::Fast), // row 0, the baseline the negative levels are built on
        ref_row(17, 12, 13, 1, 6, 0, ReferenceStrategy::Fast), // level 1
        ref_row(17, 13, 15, 1, 5, 0, ReferenceStrategy::Fast), // level 2
        ref_row(17, 15, 16, 2, 5, 0, ReferenceStrategy::DFast), // level 3
        ref_row(17, 17, 17, 2, 4, 0, ReferenceStrategy::DFast), // level 4
        ref_row(17, 16, 17, 3, 4, 2, ReferenceStrategy::Greedy), // level 5
        ref_row(17, 16, 17, 3, 4, 4, ReferenceStrategy::Lazy), // level 6
        ref_row(17, 16, 17, 3, 4, 8, ReferenceStrategy::Lazy2), // level 7
        ref_row(17, 16, 17, 4, 4, 8, ReferenceStrategy::Lazy2), // level 8
        ref_row(17, 16, 17, 5, 4, 8, ReferenceStrategy::Lazy2), // level 9
        ref_row(17, 16, 17, 6, 4, 8, ReferenceStrategy::Lazy2), // level 10
        ref_row(17, 17, 17, 5, 4, 8, ReferenceStrategy::BtLazy2), // level 11
        ref_row(17, 18, 17, 7, 4, 12, ReferenceStrategy::BtLazy2), // level 12
        ref_row(17, 18, 17, 3, 4, 12, ReferenceStrategy::BtOpt), // level 13
        ref_row(17, 18, 17, 4, 3, 32, ReferenceStrategy::BtOpt), // level 14
        ref_row(17, 18, 17, 6, 3, 256, ReferenceStrategy::BtOpt), // level 15
        ref_row(17, 18, 17, 6, 3, 128, ReferenceStrategy::BtUltra), // level 16
        ref_row(17, 18, 17, 8, 3, 256, ReferenceStrategy::BtUltra), // level 17
        ref_row(17, 18, 17, 10, 3, 512, ReferenceStrategy::BtUltra), // level 18
        ref_row(17, 18, 17, 5, 3, 256, ReferenceStrategy::BtUltra2), // level 19
        ref_row(17, 18, 17, 7, 3, 512, ReferenceStrategy::BtUltra2), // level 20
        ref_row(17, 18, 17, 9, 3, 512, ReferenceStrategy::BtUltra2), // level 21
        ref_row(17, 18, 17, 11, 3, 999, ReferenceStrategy::BtUltra2), // level 22
    ],
    // for srcSize <= 16 KB
    [
        ref_row(14, 12, 13, 1, 5, 1, ReferenceStrategy::Fast), // row 0, the baseline the negative levels are built on
        ref_row(14, 14, 15, 1, 5, 0, ReferenceStrategy::Fast), // level 1
        ref_row(14, 14, 15, 1, 4, 0, ReferenceStrategy::Fast), // level 2
        ref_row(14, 14, 15, 2, 4, 0, ReferenceStrategy::DFast), // level 3
        ref_row(14, 14, 14, 4, 4, 2, ReferenceStrategy::Greedy), // level 4
        ref_row(14, 14, 14, 3, 4, 4, ReferenceStrategy::Lazy), // level 5
        ref_row(14, 14, 14, 4, 4, 8, ReferenceStrategy::Lazy2), // level 6
        ref_row(14, 14, 14, 6, 4, 8, ReferenceStrategy::Lazy2), // level 7
        ref_row(14, 14, 14, 8, 4, 8, ReferenceStrategy::Lazy2), // level 8
        ref_row(14, 15, 14, 5, 4, 8, ReferenceStrategy::BtLazy2), // level 9
        ref_row(14, 15, 14, 9, 4, 8, ReferenceStrategy::BtLazy2), // level 10
        ref_row(14, 15, 14, 3, 4, 12, ReferenceStrategy::BtOpt), // level 11
        ref_row(14, 15, 14, 4, 3, 24, ReferenceStrategy::BtOpt), // level 12
        ref_row(14, 15, 14, 5, 3, 32, ReferenceStrategy::BtUltra), // level 13
        ref_row(14, 15, 15, 6, 3, 64, ReferenceStrategy::BtUltra), // level 14
        ref_row(14, 15, 15, 7, 3, 256, ReferenceStrategy::BtUltra), // level 15
        ref_row(14, 15, 15, 5, 3, 48, ReferenceStrategy::BtUltra2), // level 16
        ref_row(14, 15, 15, 6, 3, 128, ReferenceStrategy::BtUltra2), // level 17
        ref_row(14, 15, 15, 7, 3, 256, ReferenceStrategy::BtUltra2), // level 18
        ref_row(14, 15, 15, 8, 3, 256, ReferenceStrategy::BtUltra2), // level 19
        ref_row(14, 15, 15, 8, 3, 512, ReferenceStrategy::BtUltra2), // level 20
        ref_row(14, 15, 15, 9, 3, 512, ReferenceStrategy::BtUltra2), // level 21
        ref_row(14, 15, 15, 10, 3, 999, ReferenceStrategy::BtUltra2), // level 22
    ],
];

/// The numeric level `Best` is defined to be: the reference's 19, `btultra2`.
///
/// `Best` is not a point on the numeric axis - the reference has no named levels - but the owner's
/// decision is that its promise ("stronger than `Better`") is kept by the strongest tabulated row
/// rather than by a second copy of `Better`'s lazy2 row. That row is resolved by
/// [`CompressionParameters::for_numeric_level`], so the window follows the source exactly as it
/// does for `CompressionLevel::numeric(19)`, instead of taking
/// [`super::match_generator::DEFAULT_WINDOW_BLOCKS`].
const BEST_NUMERIC: NumericLevel = match NumericLevel::new(19) {
    Some(level) => level,
    None => panic!("19 is a tabulated numeric level"),
};

/// `ZSTD_getCParams`'s answer, for `--show-default-cparams` only.
///
/// The seven numbers are the reference's own, printed before any `--zstd=` value is pasted over
/// them. Kept out of [`CompressionParameters`] on purpose: this crate's window is counted in
/// 128 KiB blocks and cannot go below one, so its `window_log` field reports 17 for a source that
/// the reference answers with 16. That is harmless for encoding (the whole input is one block)
/// but wrong for a diagnostic whose whole purpose is the reference's number.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DefaultParameters {
    pub window_log: u32,
    pub chain_log: u32,
    pub hash_log: u32,
    pub search_log: u32,
    pub min_match: u32,
    pub target_length: u32,
    /// The reference's `ZSTD_strategy` number.
    pub strategy: u8,
}

impl DefaultParameters {
    /// `ZSTD_strategyMap`'s name, as `printDefaultCParams` prints it.
    pub const fn strategy_name(self) -> &'static str {
        match self.strategy {
            1 => "ZSTD_fast",
            2 => "ZSTD_dfast",
            3 => "ZSTD_greedy",
            4 => "ZSTD_lazy",
            5 => "ZSTD_lazy2",
            6 => "ZSTD_btlazy2",
            7 => "ZSTD_btopt",
            8 => "ZSTD_btultra",
            9 => "ZSTD_btultra2",
            _ => "",
        }
    }
}

/// `ZSTD_highbit32`: the index of the highest set bit, for a non-zero value.
const fn highbit32(value: u32) -> u32 {
    31 - value.leading_zeros()
}

/// `ZSTD_getCParams(level, src_size, dict_size)` with the same `srcSizeHint == 0` rule as the
/// public entry point: zero means "unknown", not "an empty source".
///
/// `src_size` is `None` for standard input and for a source the run cannot stat, which is the
/// reference's `ZSTD_CONTENTSIZE_UNKNOWN`. `dict_size` is zero when the run has no `-D`.
#[must_use]
pub fn default_parameters(
    level: i32,
    src_size: Option<u64>,
    dict_size: usize,
) -> DefaultParameters {
    const KB: u64 = 1024;
    const MAX_WINDOW_RESIZE: u64 = 1 << 30;
    const CONTENT_SIZE_UNKNOWN: u64 = u64::MAX;

    // `ZSTD_getCParams` maps a zero `srcSizeHint` to unknown.
    let src_size = match src_size {
        Some(0) => None,
        other => other,
    };
    let unknown = src_size.is_none();
    let src = src_size.unwrap_or(CONTENT_SIZE_UNKNOWN);
    let dict = dict_size as u64;

    // `ZSTD_getCParamRowSize`: unknown size with a dictionary adds the reference's 500-byte
    // allowance (the addition wraps exactly as it does there, because `srcHint` is `UNKNOWN`).
    let row_size = if unknown {
        if dict == 0 {
            CONTENT_SIZE_UNKNOWN
        } else {
            CONTENT_SIZE_UNKNOWN.wrapping_add(dict).wrapping_add(500)
        }
    } else {
        src.wrapping_add(dict)
    };
    let table = usize::from(row_size <= 256 * KB)
        + usize::from(row_size <= 128 * KB)
        + usize::from(row_size <= 16 * KB);

    const DEFAULT_LEVEL: i32 = 3;
    let mut row = match level {
        0 => DEFAULT_PARAMETERS[table][DEFAULT_LEVEL as usize],
        negative if negative < 0 => DEFAULT_PARAMETERS[table][0],
        positive => DEFAULT_PARAMETERS[table][positive.min(22) as usize],
    };
    let mut window_log = row.window_log;
    let mut hash_log = row.hash_log;
    let mut chain_log = row.chain_log;
    if level < 0 {
        // `ZSTD_minCLevel()` is the floor the reference clamps the acceleration to, so a request
        // below it reports the floor's `targetLength`.
        row.target_length = (-level.max(-131_072)) as u32;
    }

    // `ZSTD_adjustCParams_internal`, first half: the window follows source plus dictionary.
    if !unknown && src <= MAX_WINDOW_RESIZE && dict <= MAX_WINDOW_RESIZE {
        let total = src.wrapping_add(dict);
        let src_log = if total < (1 << 6) {
            6
        } else {
            highbit32((total - 1) as u32) + 1
        };
        if window_log > src_log {
            window_log = src_log;
        }
    }
    // Second half, only when the source size is known.
    if !unknown {
        let dict_and_window_log = if dict == 0 {
            window_log
        } else {
            let window_size = 1u64 << window_log;
            let dict_and_window_size = dict.wrapping_add(window_size);
            if window_size >= dict.wrapping_add(src) {
                window_log
            } else if dict_and_window_size >= (1u64 << 31) {
                31
            } else {
                highbit32((dict_and_window_size - 1) as u32) + 1
            }
        };
        let bt = u32::from(matches!(
            row.strategy,
            ReferenceStrategy::BtLazy2
                | ReferenceStrategy::BtOpt
                | ReferenceStrategy::BtUltra
                | ReferenceStrategy::BtUltra2
        ));
        let cycle_log = chain_log - bt;
        if hash_log > dict_and_window_log + 1 {
            hash_log = dict_and_window_log + 1;
        }
        if cycle_log > dict_and_window_log {
            chain_log -= cycle_log - dict_and_window_log;
        }
    }
    if window_log < 10 {
        window_log = 10;
    }
    // The row finder's own cap: `ZSTD_adjustCParams_internal` assumes it is on unless disabled,
    // and `auto` resolves to on for the supported strategies above a 14-bit window.
    let row_finder_supported = matches!(
        row.strategy,
        ReferenceStrategy::Greedy | ReferenceStrategy::Lazy | ReferenceStrategy::Lazy2
    );
    if row_finder_supported && window_log > 14 {
        let row_log = row.search_log.clamp(4, 6);
        let max_hash_log = 32 - 8 + row_log;
        if hash_log > max_hash_log {
            hash_log = max_hash_log;
        }
    }

    DefaultParameters {
        window_log,
        chain_log,
        hash_log,
        search_log: row.search_log,
        min_match: row.min_match,
        target_length: row.target_length,
        strategy: match row.strategy {
            ReferenceStrategy::Fast => 1,
            ReferenceStrategy::DFast => 2,
            ReferenceStrategy::Greedy => 3,
            ReferenceStrategy::Lazy => 4,
            ReferenceStrategy::Lazy2 => 5,
            ReferenceStrategy::BtLazy2 => 6,
            ReferenceStrategy::BtOpt => 7,
            ReferenceStrategy::BtUltra => 8,
            ReferenceStrategy::BtUltra2 => 9,
        },
    }
}

/// `round(log2(n))` for a positive integer, without pulling `std`'s `f64` methods into `no_std`.
///
/// `window_blocks` is a count of 128 KiB blocks and is normally a power of two, where this equals
/// `ilog2`. For the sizes in between, rounding happens at the geometric midpoint
/// `sqrt(lower * upper)`, not the arithmetic one: `23` is closer to `32` than to `16` in log space,
/// so it rounds to `5`. Squaring both sides avoids a square root and `f64`; the `u128`
/// intermediate cannot overflow for a `usize` input.
fn round_log2(n: usize) -> u32 {
    let n = n.max(1) as u128;
    let bits = 128 - n.leading_zeros();
    let lower = 1u128 << (bits - 1);
    let upper = 1u128 << bits;
    if n * n >= lower * upper {
        bits
    } else {
        bits - 1
    }
}

impl CompressionParameters {
    /// `printActualCParams`'s line (`zstdcli.c:770`): the reference's own seven columns.
    ///
    /// Printed at `-vv` while compressing, and the numbers are the row's, not the frame's: the
    /// reference asks `ZSTD_getCParams(level, fileSize, 0)` and only then overrides with anything
    /// `--zstd=` named, so for a stream (`fileSize` unknown) it prints the unclamped row. That is
    /// the value `compression/verbose-wlog.sh` matches with `*wlog=23*`.
    ///
    /// `wlog` is derived from this crate's window, which is kept in 128 KiB blocks; `strategy` is
    /// the reference's enum number, where `lazy` and `lazy2` are 4 and 5.
    pub fn display_line(&self) -> alloc::string::String {
        let wlog = 17 + round_log2(self.window_blocks);
        let strategy = match self.strategy {
            Strategy::Fast => 1,
            Strategy::DFast => 2,
            Strategy::Greedy => 3,
            Strategy::Lazy { depth } if depth >= 2 => 5,
            Strategy::Lazy { .. } => 4,
            Strategy::BtLazy2 => 6,
            Strategy::BtOpt => 7,
            Strategy::BtUltra => 8,
            Strategy::BtUltra2 => 9,
            Strategy::None => 0,
        };
        alloc::format!(
            "--zstd=wlog={wlog},clog={},hlog={},slog={},mml={},tlen={},strat={strategy}",
            self.chain_log.unwrap_or(wlog),
            self.hash_log.unwrap_or(wlog + 1),
            self.search_log.unwrap_or(0),
            self.min_match,
            self.target_length.unwrap_or(0),
        )
    }

    /// The parameters for `level` on a source of `src_size` bytes.
    ///
    /// A numeric level ([`CompressionLevel::Numeric`]) takes its row from
    /// `ZSTD_defaultCParameters` for the size's band and is described in
    /// [`Self::for_numeric_level`]. A measured named level keeps the table it always had, so
    /// that adding the numeric axis cannot move a byte of what [`CompressionLevel::Fastest`],
    /// [`CompressionLevel::Default`] and the rest emit; see [`Self::for_named_level`].
    /// [`CompressionLevel::Best`] is the exception by decision: it is the numeric 19 row and
    /// goes through the numeric resolver, source-sized window included.
    ///
    /// For a measured named level the level decides the search and the size decides how much of it is
    /// worth spending. Only two knobs move with the size, because only two of ours correspond to
    /// the reference's row:
    ///
    /// - `min_match`, transcribed from `ZSTD_defaultCParameters` for this level and band. This is
    ///   the knob that matters on small inputs: a descriptor of 1.5 KB gains 5 bytes from a
    ///   minimum match of 4 and loses them back when the same value is applied to a 65 KB file,
    ///   which is exactly why the reference keys it to size rather than to level alone.
    /// - `window_blocks`, capped by the source: there is no point advertising a 256 KiB window
    ///   for a 1.5 KiB frame, because a decoder sizes its buffer from that number. The reference
    ///   does the same in `ZSTD_adjustCParams_internal`. This does not change the compressed
    ///   bytes - the whole input fits in one block either way - but it does change what the
    ///   decoder allocates, and the window descriptor in the header.
    ///
    /// A named level's `chain_depth` stays on its measured value. The reference's `searchLog` does
    /// not translate: its table keeps several candidates per bucket, ours keeps one slot and
    /// walks a chain, so `1 << searchLog` would be a different quantity wearing the same name.
    /// Numeric levels do derive it, as `(1 << searchLog) - 1`, because there is a row to derive
    /// it from and a measured depth would be a second opinion about the same level.
    pub const fn for_size(level: CompressionLevel, src_size: Option<u64>) -> Self {
        match level {
            CompressionLevel::Numeric(numeric) => Self::for_numeric_level(numeric, src_size),
            // `Best` is the numeric 19 row by decision, not a measured named row. It therefore
            // has to go through the numeric resolver: that is the path that shrinks the window,
            // the table widths and `min_match` to the source. Resolving it as a named level would
            // keep the unknown-size window and turn the strongest level into a weaker one on
            // every source smaller than its row.
            CompressionLevel::Best => Self::for_numeric_level(BEST_NUMERIC, src_size),
            _ => Self::for_named_level(level, src_size),
        }
    }

    /// `ZSTD_adjustCParams_internal` for an attached dictionary: the source alone, with the
    /// window's floor applied **after** the table caps.
    ///
    /// `ZSTD_cpm_attachDict` zeroes `dictSize`, so the row is chosen for the source; the window
    /// shrinks to the source's bit length and `hashLog`/`chainLog` are capped against that
    /// unf loored value, then the window is raised to the format's minimum for the header. The
    /// ordinary [`Self::for_size`] floors first, which leaves `hashLog` and `chainLog` one bit
    /// wider for sources below 1 KiB. Measured against the reference on a 409-byte source:
    /// its attached match state is `wlog=10, clog=9, hlog=10`, while `for_size` answers
    /// `10/10/11`. This method is the former.
    pub fn for_size_attached_dictionary(level: CompressionLevel, src_size: u64) -> Self {
        let mut parameters = Self::for_size(level, Some(src_size));
        // Below `ZSTD_WINDOWLOG_ABSOLUTEMIN` the unfloored window is one bit narrower than the
        // field, and both table widths were capped against it before the floor.
        if src_size < (1u64 << 10) {
            parameters.hash_log = parameters.hash_log.map(|log| log.saturating_sub(1));
            parameters.chain_log = parameters.chain_log.map(|log| log.saturating_sub(1));
        }
        parameters
    }

    /// The same row with `windowLog` replaced, the way `ZSTD_c_windowLog` does it.
    ///
    /// Setting the window by hand does not only change the window. The reference re-runs
    /// `ZSTD_adjustCParams_internal` afterwards, and that function's second half shrinks the
    /// tables to the window it now sees: `hashLog` to at most `windowLog + 1`, and `chainLog` so
    /// that the strategy's `cycleLog` does not exceed `windowLog` (the tree strategies read
    /// `chainLog - 1`). Both come from `ZSTD_dictAndWindowLog(windowLog, srcSize, 0)`, which with
    /// no dictionary is `windowLog` on both of its branches - so the bounds are the window and no
    /// source size enters.
    ///
    /// Skipping this step leaves the tables sized for the window the level would have had, and it
    /// is not a memory-only difference: on `--long=18` at level 9 over 512 KiB the reference's
    /// `hashLog` is 19 where the row gives 20, one bit narrower, and a row of a one-bit-wider
    /// table keeps different entries alive. Measured: with the wider table this crate returns a
    /// six-byte match at offset 19 080 where the reference returns five at 5 676.
    /// `ZSTD_c_useRowMatchFinder`: force the row finder on or off, or leave the row's answer.
    ///
    /// The reference resolves this in `ZSTD_resolveRowMatchFinderMode` (`zstd_compress.c:251`): an
    /// explicit setting is returned as it stands, while `auto` answers yes only for
    /// `greedy`/`lazy`/`lazy2` above a 14-bit window. The forcing is honoured only where there is
    /// something to force - those same three strategies - because for the fast strategies and the
    /// tree strategies the selector picks a different block compressor entirely and the flag cannot
    /// change a byte there. That is the reference's behaviour too, not a simplification.
    ///
    /// Forcing it *on* below a 14-bit window is a real change and not a memory-only one: the row
    /// finder and the hash chain reach different candidates for the same position, so the frame
    /// differs. Forcing it *off* above 14 bits leaves the chain path the port also has.
    #[must_use]
    pub const fn with_row_match_finder(self, mode: Option<bool>) -> Self {
        let mut parameters = self;
        if let Some(enabled) = mode {
            if self.strategy.supports_row_finder() {
                parameters.row_finder = enabled;
                parameters.row_finder_locked = true;
            }
        }
        parameters
    }

    pub const fn with_window_log(self, window_log: u32) -> Self {
        self.with_window_log_and_dict(window_log, 0)
    }

    /// The same clamp, with the dictionary's size in `ZSTD_dictAndWindowLog`.
    ///
    /// The reference does not clamp `hashLog` and `chainLog` to the window when a dictionary is
    /// present: it clamps them to the window that fits **both** (`ZSTD_adjustCParams_internal`,
    /// `dictAndWindowLog = ZSTD_dictAndWindowLog(windowLog, srcSize, dictSize)`). That is what keeps
    /// the tables indexed for a dictionary larger than the window while the dictionary is reachable
    /// in full. Using the window alone there shrank level 9's tables from `hashLog` 21 / `chainLog`
    /// 20 to 20 / 19 on a 256 KiB source with a 1 MiB patch - a different row bucket for the prefix's
    /// first bytes, and a frame 21 bytes larger than the reference's.
    pub const fn with_window_log_and_dict(self, window_log: u32, dict_size: usize) -> Self {
        let mut parameters = self;
        // The row finder and the splitter are resolved from the *final* window
        // (`ZSTD_resolveRowMatchFinderMode`, `ZSTD_resolveBlockSplitterMode`), after every
        // override, including the patch window `FIO_adjustParamsForPatchFromMode` sets. A forced
        // row finder keeps the caller's answer. Done before the named-level return below, whose
        // row still has a window even though it carries no table width.
        if !parameters.row_finder_locked {
            parameters.row_finder = parameters.strategy.supports_row_finder() && window_log > 14;
        }
        parameters.block_splitter = parameters.strategy.uses_opt_parser() && window_log >= 17;
        let mut hash_log = match parameters.hash_log {
            Some(hash_log) => hash_log,
            None => return parameters,
        };
        // `ZSTD_dictAndWindowLog`: with no dictionary this is the window itself; otherwise it is
        // the log of the window plus the dictionary, capped at the format's 31.
        let dict_and_window_log = if dict_size == 0 {
            window_log
        } else {
            const WINDOWLOG_MAX: u32 = 31;
            let window_size = 1u64 << window_log;
            let dict_and_window_size = (dict_size as u64).saturating_add(window_size);
            if dict_and_window_size >= (1u64 << WINDOWLOG_MAX) {
                WINDOWLOG_MAX
            } else {
                64 - (dict_and_window_size - 1).leading_zeros()
            }
        };
        if hash_log > dict_and_window_log + 1 {
            hash_log = dict_and_window_log + 1;
        }
        parameters.hash_log = Some(hash_log);
        if let Some(chain_log) = self.chain_log {
            let cycle_log = match self.strategy {
                Strategy::BtLazy2 | Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2 => {
                    chain_log.saturating_sub(1)
                }
                _ => chain_log,
            };
            if cycle_log > dict_and_window_log {
                parameters.chain_log = Some(chain_log - (cycle_log - dict_and_window_log));
            }
        }
        parameters.window_log = window_log;
        parameters
    }

    /// Apply a `--zstd=` set over this (already source-adjusted) row, the way
    /// `ZSTD_getCParamsFromCCtxParams` does.
    ///
    /// The order matters and is the reference's:
    ///
    /// 1. the row is resolved for `(level, srcSize)` by [`Self::for_size`];
    /// 2. a non-zero override replaces the field (`ZSTD_overrideCParams`);
    /// 3. `ZSTD_adjustCParams_internal` runs again, which shrinks the window to the source,
    ///    `hashLog` to `windowLog + 1` and `chainLog` so the strategy's cycle fits the window.
    ///
    /// Step 3 is why `--zstd=clog=23` on a 100 KB source does not end up with a 23-bit chain:
    /// the reference gets 18 there, and a port that skipped the second adjust would size a table
    /// four times wider and find different matches.
    ///
    /// `minMatch` is clamped per strategy the way each match finder clamps it: 3..=6 for the
    /// optimal parsers (which have the reference's `hashLog3` path for three-byte matches),
    /// 4..=6 for the lazy family, and 4..=7 for `fast`/`dfast`, whose hash key is the number.
    #[must_use]
    pub fn with_overrides(
        self,
        overrides: &CompressionParameterOverrides,
        src_size: Option<u64>,
    ) -> Self {
        let mut parameters = self;
        let value = |field: Option<u32>| match field {
            Some(0) | None => None,
            Some(value) => Some(value),
        };
        if let Some(window_log) = value(overrides.window_log) {
            parameters.window_log = window_log;
        }
        if let Some(chain_log) = value(overrides.chain_log) {
            parameters.chain_log = Some(chain_log);
        }
        if let Some(hash_log) = value(overrides.hash_log) {
            parameters.hash_log = Some(hash_log);
        }
        if let Some(search_log) = value(overrides.search_log) {
            parameters.search_log = Some(search_log);
        }
        // The strategy is applied before `minMatch` because the clamp below is the *final*
        // match finder's, and the row's strategy may not be the one the user asked for. The
        // reference does not clamp at resolution at all - each finder clamps at use - so its
        // order is irrelevant there; ours has to reproduce the final strategy's clamp.
        if let Some(strategy) = value(overrides.strategy) {
            if let Some(strategy) = Strategy::from_reference_id(strategy) {
                parameters.strategy = strategy;
            }
        }
        if let Some(min_match) = value(overrides.min_match) {
            // The match finders clamp `minMatch` themselves, and the bounds differ by search:
            // `zstd_fast.c` and `zstd_double_fast.c` hash exactly `minMatch` bytes (4..7),
            // `zstd_lazy.c` uses `BOUNDED(4, minMatch, 6)`, and `zstd_opt.c` uses
            // `BOUNDED(3, minMatch, 6)`. Without the clamp `--zstd=mml=7` at `-19` asked this
            // port's tree for a seven-byte key where the reference uses six: 29 222 bytes against
            // its 28 482 on 100 000 bytes of `datagen`.
            //
            // The clamp must read the *overridden* strategy: at level 3 the row is `dfast`, whose
            // 4..=7 range kept a requested 7, and `--zstd=mml=7,strategy=7` then moved the row
            // onto `btopt` with a seven-byte key the reference never uses. Measured on 1 MiB of
            // `datagen -s3`: 312 733 bytes and a different frame against the reference's 314 783;
            // our `mml=6` cell is the one that matches, and the reference's own `mml=6` and
            // `mml=7` frames are byte-identical because `zstd_opt.c` clamps at use.
            let (floor, cap) = match parameters.strategy {
                Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2 => (3, 6),
                Strategy::Fast | Strategy::DFast => (4, 7),
                _ => (4, 6),
            };
            parameters.min_match = min_match.clamp(floor, cap) as usize;
        }
        if let Some(target_length) = value(overrides.target_length) {
            parameters.target_length = Some(target_length);
        }
        parameters = parameters.adjusted_to_source(src_size);
        // `nbAttempts = 1 << searchLog` is what the row's chain depth records, and a strategy
        // override can move the row onto a search that reads it: level 3 is `dfast`, whose row
        // answers 0 here, and `--zstd=strat=6` puts it on `btlazy2` with the same `searchLog`
        // the row already named.
        if parameters.search_log.is_some() {
            let search_log = parameters.search_log.unwrap_or(0).min(8);
            parameters.chain_depth = ((1u32 << search_log) - 1).min(255) as u8;
        }
        parameters.window_blocks = Self::window_blocks_for(parameters.window_log, src_size);
        parameters.row_finder =
            parameters.strategy.supports_row_finder() && parameters.window_log > 14;
        parameters.block_splitter =
            parameters.strategy.uses_opt_parser() && parameters.window_log >= 17;
        parameters
    }

    /// `ZSTD_adjustCParams_internal`'s second half, with no dictionary: the window follows the
    /// source, `hashLog` is capped at `windowLog + 1`, and `chainLog` is shrunk so the strategy's
    /// `cycleLog` fits the window.
    fn adjusted_to_source(mut self, src_size: Option<u64>) -> Self {
        const HASH_LOG_MIN: u32 = 6;
        const WINDOW_LOG_ABSOLUTEMIN: u32 = 10;
        let Some(size) = src_size else {
            return self;
        };
        let src_log = if size < (1u64 << HASH_LOG_MIN) {
            HASH_LOG_MIN
        } else {
            (size - 1).ilog2() + 1
        };
        if self.window_log > src_log {
            self.window_log = src_log;
        }
        if self.window_log < WINDOW_LOG_ABSOLUTEMIN {
            self.window_log = WINDOW_LOG_ABSOLUTEMIN;
        }
        if let Some(hash_log) = self.hash_log {
            if hash_log > self.window_log + 1 {
                self.hash_log = Some(self.window_log + 1);
            }
        }
        if let Some(chain_log) = self.chain_log {
            let cycle_log = match self.strategy {
                Strategy::BtLazy2 | Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2 => {
                    chain_log.saturating_sub(1)
                }
                _ => chain_log,
            };
            if cycle_log > self.window_log {
                self.chain_log = Some(chain_log - (cycle_log - self.window_log));
            }
        }
        self
    }

    /// How many whole 128 KiB blocks a window of `window_log` needs for a source of `src_size`.
    ///
    /// The count is what the matcher allocates; the exponent is what the frame advertises. Below
    /// one block the exponent is what the matcher is given, so the count is one.
    fn window_blocks_for(window_log: u32, src_size: Option<u64>) -> usize {
        let cap_blocks = if window_log >= 17 {
            1usize << (window_log - 17)
        } else {
            1
        };
        match src_size {
            None => cap_blocks,
            Some(size) => {
                let block = super::match_generator::SLICE_SIZE as u64;
                let mut needed = size.div_ceil(block);
                if needed == 0 {
                    needed = 1;
                }
                needed.min(cap_blocks as u64) as usize
            }
        }
    }

    /// `printActualCParams`'s line with `--zstd=` applied: the resolved row, with every non-zero
    /// request printed as the user wrote it.
    ///
    /// This is deliberately *not* [`Self::display_line`] over the final parameters. The reference
    /// prints `ZSTD_getCParams(level, fileSize, 0)` and then pastes the requested values over it
    /// without re-running `ZSTD_adjustCParams_internal`; so `-3 --zstd=wlog=18` on a 100 KB file
    /// prints `wlog=18` even though the frame uses 17, and the combined
    /// `--zstd=wlog=23,clog=23,hlog=22,...` prints 23/23/22.
    pub fn display_line_with(
        &self,
        overrides: &CompressionParameterOverrides,
    ) -> alloc::string::String {
        let value = |field: Option<u32>| match field {
            Some(0) | None => None,
            Some(value) => Some(value),
        };
        let wlog = value(overrides.window_log).unwrap_or(self.window_log);
        let clog = value(overrides.chain_log).unwrap_or_else(|| self.chain_log.unwrap_or(wlog));
        let hlog = value(overrides.hash_log).unwrap_or_else(|| self.hash_log.unwrap_or(wlog + 1));
        let slog = value(overrides.search_log).unwrap_or(self.search_log.unwrap_or(0));
        let mml = value(overrides.min_match).unwrap_or(self.min_match as u32);
        let tlen = value(overrides.target_length).unwrap_or(self.target_length.unwrap_or(0));
        let strategy =
            value(overrides.strategy).unwrap_or_else(|| u32::from(self.strategy.reference_id()));
        alloc::format!(
            "--zstd=wlog={wlog},clog={clog},hlog={hlog},slog={slog},mml={mml},tlen={tlen},strat={strategy}"
        )
    }

    /// A numeric level's row, translated into this crate's parameters.
    ///
    /// The reference resolves `(level, srcSize)` in two steps and both are reproduced here:
    ///
    /// 1. `ZSTD_getCParams_internal` picks `ZSTD_defaultCParameters[tableID][level]` with
    ///    `tableID = (rSize <= 256K) + (rSize <= 128K) + (rSize <= 16K)`, which is
    ///    [`SizeBand`]. The strategy moves between the rows, and not monotonically: level 2 is
    ///    `fast` in three bands and `dfast` only in the one at or below 256 KiB; level 4 is
    ///    `greedy` in that band and in the one at or below 16 KiB but `dfast` in the other two;
    ///    level 5 is `lazy` only at or below 16 KiB. That is why the level alone cannot choose
    ///    a row.
    /// 2. `ZSTD_adjustCParams_internal` shrinks the row to the source: `windowLog` down to
    ///    `ceil(log2(srcSize))` (not below 10), `hashLog` to `windowLog + 1`, and `chainLog`
    ///    to `windowLog` - or `windowLog + 1` for the tree strategies, whose `cycleLog` is one
    ///    below their `chainLog`.
    ///
    /// One deliberate divergence, visible in the fields:
    ///
    /// * `window_blocks` cannot go below one 128 KiB block, so a source under 128 KiB declares
    ///   `windowLog` 17 where the reference declares what the source needs (10 for a 1 KiB
    ///   frame). Nothing about the compressed bytes changes - the input is one block either
    ///   way - but the header's promise is larger.
    ///
    /// `min_match` keeps the row's value down to the floor each search can use, which is the
    /// reference's own: 3 for the optimal parsers (`zstd_opt.c`'s `hashLog3` path finds
    /// three-byte matches), 4 for `fast`/`dfast`/`greedy`/`lazy`/`btlazy2` (their templates and
    /// `BOUNDED` calls reject anything shorter). Only `fast` and `dfast` keep the top of the
    /// range at 7; the others stop at 6.
    const fn for_numeric_level(level: NumericLevel, src_size: Option<u64>) -> Self {
        // `ZSTD_HASHLOG_MIN` and `ZSTD_WINDOWLOG_ABSOLUTEMIN` from the reference.
        const HASH_LOG_MIN: u32 = 6;
        const WINDOW_LOG_ABSOLUTEMIN: u32 = 10;

        let band = SizeBand::of(src_size);
        // `ZSTD_getCParams_internal`'s row selection, which is not `level` for the whole axis:
        //
        // ```c
        // if (compressionLevel == 0) row = ZSTD_CLEVEL_DEFAULT;   /* 0 == default */
        // else if (compressionLevel < 0) row = 0;                 /* baseline for fast mode */
        // else row = compressionLevel;
        // ```
        //
        // So level 0 is *not* row 0: it means "the default level", which is 3. Row 0 is only the
        // baseline the negative levels are built on, and a negative level is that row with
        // `targetLength = -level` - the fast loop's step, so `--fast=5` is not a different search
        // from level 0, it is a sparser one.
        const DEFAULT_LEVEL: i32 = 3;
        let row = match level.get() {
            0 => DEFAULT_PARAMETERS[band.index()][DEFAULT_LEVEL as usize],
            negative if negative < 0 => {
                let mut row = DEFAULT_PARAMETERS[band.index()][0];
                row.target_length = (-negative) as u32;
                row
            }
            level => DEFAULT_PARAMETERS[band.index()][level as usize],
        };

        let (window_log, chain_log, hash_log) = match src_size {
            None => (row.window_log, row.chain_log, row.hash_log),
            Some(size) => {
                // `ZSTD_adjustCParams_internal` with no dictionary: `srcLog` is the bit length
                // of the source, floored at `ZSTD_HASHLOG_MIN`.
                let src_log = if size < (1u64 << HASH_LOG_MIN) {
                    HASH_LOG_MIN
                } else {
                    (size - 1).ilog2() + 1
                };
                let mut window_log = row.window_log;
                if window_log > src_log {
                    window_log = src_log;
                }
                if window_log < WINDOW_LOG_ABSOLUTEMIN {
                    window_log = WINDOW_LOG_ABSOLUTEMIN;
                }
                let mut hash_log = row.hash_log;
                if hash_log > window_log + 1 {
                    hash_log = window_log + 1;
                }
                // `ZSTD_cycleLog(chainLog, strategy) - 1` for the tree strategies.
                let cycle_log = if matches!(
                    row.strategy,
                    ReferenceStrategy::BtLazy2
                        | ReferenceStrategy::BtOpt
                        | ReferenceStrategy::BtUltra
                        | ReferenceStrategy::BtUltra2
                ) {
                    row.chain_log - 1
                } else {
                    row.chain_log
                };
                let mut chain_log = row.chain_log;
                if cycle_log > window_log {
                    chain_log -= cycle_log - window_log;
                }
                (window_log, chain_log, hash_log)
            }
        };

        // A 2 MiB window is sixteen 128 KiB blocks; anything narrower needs one, because that
        // is the smallest window the matcher builds.
        let cap_blocks = if window_log >= 17 {
            1usize << (window_log - 17)
        } else {
            1
        };
        let window_blocks = match src_size {
            None => cap_blocks,
            Some(size) => {
                let block = super::match_generator::SLICE_SIZE as u64;
                let mut needed = size.div_ceil(block);
                if needed == 0 {
                    needed = 1;
                }
                if needed > cap_blocks as u64 {
                    needed = cap_blocks as u64;
                }
                needed as usize
            }
        };

        // Computed below, once the strategy is known: the floor depends on it.
        let row_min_match = row.min_match;

        // `nbAttempts = 1 << searchLog` counts the bucket head too, so the number of older entries
        // this store walks is one less. The field is a byte and the deepest row asks for 511
        // probes (level 22, `searchLog` 9), so it saturates: 255 older entries and the head is 256
        // probes, which is the deepest walk this store's cursor arithmetic is written for, and the
        // difference between 256 and 512 probes is not measurable against a 2 MiB window.
        let search_log = if row.search_log > 8 {
            8
        } else {
            row.search_log
        };
        let depth = (1u32 << search_log) - 1;
        let chain_depth = if depth > 255 { 255 } else { depth } as u8;

        let (strategy, chain_depth) = match row.strategy {
            ReferenceStrategy::Fast => (Strategy::Fast, 0),
            ReferenceStrategy::DFast => (Strategy::DFast, 0),
            ReferenceStrategy::Greedy => (Strategy::Greedy, chain_depth),
            ReferenceStrategy::Lazy => (Strategy::Lazy { depth: 1 }, chain_depth),
            ReferenceStrategy::Lazy2 => (Strategy::Lazy { depth: 2 }, chain_depth),
            ReferenceStrategy::BtLazy2 => (Strategy::BtLazy2, chain_depth),
            // Translated one for one, never substituted: mapping any of these onto `BtLazy2`
            // would make level 16 silently mean level 15.
            ReferenceStrategy::BtOpt => (Strategy::BtOpt, chain_depth),
            ReferenceStrategy::BtUltra => (Strategy::BtUltra, chain_depth),
            ReferenceStrategy::BtUltra2 => (Strategy::BtUltra2, chain_depth),
        };
        let floor = min_match_floor(strategy);
        let min_match = if row_min_match < floor {
            floor
        } else {
            row_min_match
        } as usize;

        Self {
            window_blocks,
            min_match,
            chain_depth,
            strategy,
            hash_log: Some(hash_log),
            chain_log: Some(chain_log),
            search_log: Some(row.search_log),
            target_length: Some(row.target_length),
            // `windowLog > 14`, the reference's lower bound. The window that matters here is the
            // one the row resolved to, after the shrink to the source in `ZSTD_adjustCParams`.
            row_finder: strategy.supports_row_finder() && window_log > 14,
            row_finder_locked: false,
            block_splitter: strategy.uses_opt_parser() && window_log >= 17,
            window_log,
        }
    }

    /// The measured named levels' parameters, value for value. Split out of [`Self::for_size`]
    /// so the numeric path cannot change a byte of what those levels emit. `Best` is not one of
    /// them: it resolves through [`Self::for_numeric_level`] with the numeric 19 row.
    const fn for_named_level(level: CompressionLevel, src_size: Option<u64>) -> Self {
        let base = Self::from_level(level);
        let band = SizeBand::of(src_size);

        // `min_match` per band, for the levels where the reference differs from our table. The
        // Fastest row uses 7 above 256 KiB and 6 below it; Default and Better use 5 and 4. Our
        // level 1 corresponds to the reference's level 1 and our Default/Better to its 3 and 8.
        let min_match = match (level, band) {
            // The fast strategy already keys its hash length to the block size: `FastWindow`
            // sets `mls` to 7 for a full block and 6 below it, measured in its own tests. Setting
            // a size-dependent value here would be a second opinion that the window then
            // overwrites, so this level keeps the floor and the window decides. Verified by
            // measurement, not assumed: with the band value applied, level 1 produced the same
            // bytes for a 1.5 KB file and the 13.9 MB book as before, because the window had
            // already replaced the number.
            (CompressionLevel::Fastest, _) => base.min_match,
            (CompressionLevel::Default, SizeBand::Large) => 5,
            (CompressionLevel::Default, SizeBand::Medium) => 4,
            (CompressionLevel::Default, SizeBand::Small) => 5,
            (CompressionLevel::Default, SizeBand::Tiny) => 4,
            // The reference's greedy row is its level 5, and its `minMatch` climbs with the size
            // the same way: 4 up to 128 KiB, then 5. Measured with `ZSTD_getCParams(5, ..)` in
            // the 1.4.8 tree, not read off the table by eye.
            (CompressionLevel::Greedy, SizeBand::Large | SizeBand::Medium) => 5,
            (CompressionLevel::Greedy, _) => 4,
            (CompressionLevel::Better, SizeBand::Large) => 5,
            (CompressionLevel::Better, _) => 4,
            // Unreachable: `for_size` resolves `Best` through `for_numeric_level`, whose row owns
            // `min_match` (3) and the window. Keeping an arm keeps the match exhaustive; making it
            // panic is better than giving a second, silent answer if the dispatch above changes.
            (CompressionLevel::Best, _) => {
                panic!("Best is resolved through for_numeric_level, not for_named_level")
            }
            // The reference's dfast rows drop `minMatch` to 4 below 256 KiB. That is not taken
            // here: this crate's floor is 5 (`match_generator::MIN_MATCH_LEN`, asserted by
            // `no_level_asks_for_a_match_shorter_than_the_format_allows`), and dfast uses the
            // number as its short-table key length, so a 4 would change which bytes that table
            // hashes as well as the shortest sequence written. The large-source value is kept for
            // every band and the divergence is written down rather than hidden.
            (CompressionLevel::DoubleFast, _) => base.min_match,
            (CompressionLevel::Uncompressed, _) => base.min_match,
            // Unreachable: `for_size` dispatches numeric levels before this function. The arm
            // exists because the match must stay exhaustive on the enum.
            (CompressionLevel::Numeric(_), _) => base.min_match,
        };

        // The reference raises the window with the source and then caps it per level:
        // `ZSTD_getCParams` returns `windowLog = min(log2(srcSize), 19)` for level 1 and
        // `min(log2(srcSize), 21)` for levels 3 and 8. Copied, and it is the largest single lever
        // left on real data: on 8.6 MB of JSONL the window alone takes 442 526 to 319 579
        // (-28 %, against the reference's 402 961) and on 20.6 MB of XML 2 523 870 to 2 207 557
        // (-12.5 %, against its 2 507 976). The 13.9 MB book gains 0.4 %. It costs time - the
        // search now walks sixteen window entries instead of two - and that cost is measured in
        // `docs/entropy-baseline.md` rather than waved away.
        //
        // Unknown size keeps the old cap. The declared window is a memory promise the decoder
        // pays for, and "not declared" is not evidence that the source is large.
        let window_cap = match (level, src_size.is_some()) {
            (CompressionLevel::Fastest, true) => 4, // windowLog 19
            (
                CompressionLevel::Default
                | CompressionLevel::DoubleFast
                | CompressionLevel::Greedy
                | CompressionLevel::Better,
                true,
            ) => {
                16 // windowLog 21
            }
            (CompressionLevel::Best, _) => {
                panic!("Best is resolved through for_numeric_level, not for_named_level")
            }
            _ => base.window_blocks,
        };

        // A window larger than the source cannot be used, and the reference lowers it for the same
        // reason: the decoder allocates what the header asks for.
        let window_blocks = match src_size {
            None => base.window_blocks,
            Some(size) => {
                let block = super::match_generator::SLICE_SIZE as u64;
                let mut needed = size.div_ceil(block);
                if needed == 0 {
                    needed = 1;
                }
                if needed > window_cap as u64 {
                    needed = window_cap as u64;
                }
                needed as usize
            }
        };

        Self {
            window_blocks,
            min_match,
            ..base
        }
    }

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
            // The reference's greedy, which is its level 5 for sources above 256 KiB and its
            // level 4 below that. `ZSTD_getCParams(5, 8_600_000, 0)` on the 1.4.8 tree gives
            // `minMatch` 5, `searchLog` 2, `targetLength` 2, strategy `ZSTD_greedy`.
            //
            // `searchLog` 2 is the number that matters: `ZSTD_HcFindBestMatch_generic` walks at
            // most `nbAttempts = 1 << searchLog` chain entries, i.e. four. This store's chain walk
            // probes the bucket head and then up to `chain_depth` older entries, so four probes is
            // `chain_depth` 3. A larger tree band below 256 KiB uses `searchLog` 3; the depth is
            // kept on the level rather than the band because only `min_match` and the window are
            // allowed to move with the size here (see `only_the_minimum_match_and_the_window`).
            //
            // `targetLength` 2 is inert on this path in 1.4.8: it is read by the optimal parser
            // (`zstd_opt.c`) and as the fast loop's step size (`zstd_fast.c`), and nothing in
            // `ZSTD_HcFindBestMatch_generic` looks at it. It stays `None` rather than being
            // carried as a number that would do nothing.
            CompressionLevel::Greedy => (5, 3, Strategy::Greedy),
            // 24 is where the 1.1 MB book clears the one-percent criterion with margin while the
            // 13.9 MB book still finishes under 700 ms; see the comment on the field.
            CompressionLevel::Better => (5, 24, Strategy::Lazy { depth: 2 }),
            // The named level with a numeric definition: `Best` is the reference's level 19,
            // `btultra2`, resolved by the same function the numeric axis uses. An unknown size
            // keeps that row's own window, exactly as `CompressionLevel::numeric(19)` does;
            // `for_size` shrinks it to the source.
            CompressionLevel::Best => return Self::for_numeric_level(BEST_NUMERIC, None),
            // The reference's `ZSTD_dfast`, which in zstd 1.6.0 is the strategy of levels 3 and 4
            // (`ZSTD_defaultCParameters`, row "any srcSize > 256 KB": `{21, 16, 17, 1, 5, 0,
            // ZSTD_dfast}` for level 3 and `{21, 18, 18, 1, 5, 0, ZSTD_dfast}` for level 4). Levels
            // 1 and 2 of that table are `ZSTD_fast`, not `dfast` - the two read the same, one hash
            // table, and our own `Fast` is the port of level 1. The dfast row is transcribed from
            // `ZSTD_getCParams(3, 8_600_000, 0)` and `(3, 20_600_000, 0)`, which return the same
            // numbers because both sources fall in the same band:
            //
            // ```text
            // size 8.6 MB / 20.6 MB, level 3 (dfast), from ZSTD_getCParams in the 1.4.8 tree:
            //   windowLog 21  hashLog 17  chainLog 16  searchLog 1  minMatch 5  targetLength 0
            // ```
            //
            // `hashLog` sizes the *long* (eight-byte) table and `chainLog` the *short*
            // (`minMatch`-byte) one - in `zstd_double_fast.c` `hashLong` is `ms->hashTable` with
            // `hBitsL = hashLog` and `hashSmall` is `ms->chainTable` with `hBitsS = chainLog`. The
            // two are not symmetric (17 against 16) and are not derived from one another.
            // `searchLog` 1 is inert here: nothing in `ZSTD_compressBlock_doubleFast_generic` walks
            // a chain or counts attempts. `targetLength` 0 likewise: the function does not read it,
            // it hashes `minMatch` bytes and searches with a fixed `(distance >> kSearchStrength)`.
            CompressionLevel::DoubleFast => (5, 0, Strategy::DFast),
            // Level 0 emits literals and never searches.
            CompressionLevel::Uncompressed => {
                (super::match_generator::MIN_MATCH_LEN, 0, Strategy::None)
            }
            // The reference's numeric axis. A level with no size is resolved against the large
            // band, which is what the reference does with an unknown source size.
            CompressionLevel::Numeric(numeric) => return Self::for_numeric_level(numeric, None),
        };
        Self {
            window_blocks: super::match_generator::DEFAULT_WINDOW_BLOCKS,
            min_match,
            chain_depth,
            strategy,
            hash_log: None,
            chain_log: None,
            search_log: None,
            target_length: None,
            // These levels carry no `hashLog`, so the driver cannot build a row finder for them
            // whatever this says; it stays false rather than claiming a mode nothing acts on.
            row_finder: false,
            row_finder_locked: false,
            block_splitter: false,
            // `DEFAULT_WINDOW_BLOCKS` is two blocks of 128 KiB, i.e. `windowLog` 18.
            window_log: 17 + super::match_generator::DEFAULT_WINDOW_BLOCKS.trailing_zeros(),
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
    use alloc::format;
    use core::convert::TryFrom;

    /// `--long=N` sets the window by hand, and the reference re-runs `ZSTD_adjustCParams_internal`
    /// afterwards. Without that pass the tables stay sized for the window the level would have had,
    /// which changes which entries a row keeps and therefore the frame.
    ///
    /// Measured: level 9 over 512 KiB takes `hashLog` 20 from the row; `--long=18` makes the
    /// reference's 19 (its `ZSTD_RowFindBestMatch` reports `rowHashLog` 15 with `rowLog` 4). With
    /// 20 this crate returned a six-byte match at offset 19 080 where the reference returns five at
    /// 5 676 at input 34 112, and the frames differed by 56 bytes; with the clamp the two agree up
    /// to input 454 133 and differ by 30.
    #[test]
    fn a_hand_set_window_shrinks_the_tables_with_it() {
        let level = CompressionLevel::numeric(9);
        let row = CompressionParameters::for_size(level, Some(512 * 1024));
        assert_eq!(row.hash_log, Some(20), "the row for this band");

        let windowed = row.with_window_log(18);
        assert_eq!(
            windowed.hash_log,
            Some(19),
            "hashLog is capped at windowLog + 1"
        );
        assert_eq!(windowed.window_log, 18);
        // At this size and level the row's strategy is `lazy2`, whose `cycleLog` is `chainLog`, so
        // the chain table is capped at the window itself: 19 becomes 18. (The tree strategies read
        // `chainLog - 1` and would keep 19 here.)
        assert_eq!(row.chain_log, Some(19));
        assert_eq!(windowed.chain_log, Some(18));

        // A window that already accommodates the row leaves it alone.
        let unchanged = row.with_window_log(21);
        assert_eq!(unchanged.hash_log, row.hash_log);
        assert_eq!(unchanged.chain_log, row.chain_log);
    }

    /// `--zstd=` over a level's row, through the same three steps the reference takes: resolve the
    /// row for the source, paste the non-zero requests over it, then adjust the result to the
    /// source again.
    ///
    /// Every number here was measured against `/tmp/ref-nomt/zstd -vvvv` and the frames, not read
    /// off the table by eye. The combined row is the one the task's table pins at 30 252 bytes on
    /// 100 000 bytes of `datagen`:
    /// `--zstd=wlog=23,clog=23,hlog=22,slog=6,mml=3,tlen=48,strat=6`.
    #[test]
    fn zstd_overrides_replace_the_row_then_adjust_to_the_source() {
        let row = CompressionParameters::for_size(CompressionLevel::numeric(3), Some(100_000));
        assert_eq!(row.window_log, 17);
        assert_eq!(row.chain_log, Some(15));
        assert_eq!(row.hash_log, Some(16));
        assert_eq!(row.search_log, Some(2));
        assert_eq!(row.min_match, 5);

        let overrides = CompressionParameterOverrides {
            window_log: Some(23),
            chain_log: Some(23),
            hash_log: Some(22),
            search_log: Some(6),
            min_match: Some(3),
            target_length: Some(48),
            strategy: Some(6),
        };
        let resolved = row.with_overrides(&overrides, Some(100_000));
        // The window follows the 100 000-byte source down to 17 bits; `hashLog` is capped at 18,
        // and `btlazy2`'s cycle makes the 23-bit chain fit the 17-bit window, leaving 18.
        assert_eq!(resolved.window_log, 17);
        assert_eq!(resolved.chain_log, Some(18));
        assert_eq!(resolved.hash_log, Some(18));
        assert_eq!(resolved.search_log, Some(6));
        // `zstd_lazy.c` bounds the lazy family's `mls` to 4..=6, so a requested 3 is a 4.
        assert_eq!(resolved.min_match, 4);
        assert_eq!(resolved.target_length, Some(48));
        assert_eq!(resolved.strategy, Strategy::BtLazy2);
        assert_eq!(resolved.chain_depth, 63);
        assert_eq!(resolved.window_blocks, 1);
        assert!(!resolved.row_finder);
        assert!(!resolved.block_splitter);

        // `printActualCParams` prints the row with the raw requests over it, without the second
        // adjust: 23/23/22 and the requested 3, exactly as `-vvvv` does.
        assert_eq!(
            row.display_line_with(&overrides),
            "--zstd=wlog=23,clog=23,hlog=22,slog=6,mml=3,tlen=48,strat=6"
        );
    }

    /// The optimal parsers bound `minMatch` to 3..=6 (`zstd_opt.c:850`), so `--zstd=mml=7` at
    /// `-19` runs with 6. Measured on 100 000 bytes of `datagen`: the reference writes 28 482
    /// bytes, and asking this port for a seven-byte key wrote 29 222 until the clamp was added.
    #[test]
    fn the_optimal_parser_clamps_min_match_to_six() {
        let row = CompressionParameters::for_size(CompressionLevel::numeric(19), Some(100_000));
        assert_eq!(row.strategy, Strategy::BtUltra2);
        let overrides = CompressionParameterOverrides {
            min_match: Some(7),
            ..CompressionParameterOverrides::default()
        };
        assert_eq!(row.with_overrides(&overrides, Some(100_000)).min_match, 6);
        let three = CompressionParameterOverrides {
            min_match: Some(3),
            ..CompressionParameterOverrides::default()
        };
        assert_eq!(row.with_overrides(&three, Some(100_000)).min_match, 3);
    }

    /// The clamp follows the strategy the user asked for, not the one the level's row names.
    ///
    /// `ZSTD_getCParamsFromCCtxParams` pastes every override over the row and each match finder
    /// clamps `minMatch` when it runs, so the effective bound always belongs to the final
    /// strategy. Applying our clamp before the `strategy` override read level 3's `dfast` row
    /// (4..=7) and let a requested 7 through to `btopt`, which hashes six bytes.
    ///
    /// Measured on 1 MiB of `datagen -s3` at the default level: the reference writes 314 783
    /// bytes for both `--zstd=mml=7,strategy=7` and `--zstd=mml=6,strategy=7` (byte-identical
    /// frames), while this port wrote 312 733 for the first before the reorder.
    #[test]
    fn min_match_is_clamped_by_the_overridden_strategy() {
        let level_three =
            CompressionParameters::for_size(CompressionLevel::numeric(3), Some(1 << 20));
        assert_eq!(level_three.strategy, Strategy::DFast);
        let opt = CompressionParameterOverrides {
            min_match: Some(7),
            strategy: Some(7),
            ..CompressionParameterOverrides::default()
        };
        let resolved = level_three.with_overrides(&opt, Some(1 << 20));
        assert_eq!(resolved.strategy, Strategy::BtOpt);
        assert_eq!(resolved.min_match, 6);

        // And the other direction: an optimal row moved onto `fast` keeps the 7 its finder reads.
        let level_sixteen =
            CompressionParameters::for_size(CompressionLevel::numeric(16), Some(1 << 20));
        assert_eq!(level_sixteen.strategy, Strategy::BtOpt);
        let fast = CompressionParameterOverrides {
            min_match: Some(7),
            strategy: Some(1),
            ..CompressionParameterOverrides::default()
        };
        let resolved = level_sixteen.with_overrides(&fast, Some(1 << 20));
        assert_eq!(resolved.strategy, Strategy::Fast);
        assert_eq!(resolved.min_match, 7);
    }

    /// `fast` and `dfast` use `minMatch` as their hash key length and accept the whole 4..=7
    /// range: `-3 --zstd=mml=7` is 32 931 bytes against 31 762 at the row's 5.
    #[test]
    fn dfast_keeps_a_seven_byte_key() {
        let row = CompressionParameters::for_size(CompressionLevel::numeric(3), Some(100_000));
        let overrides = CompressionParameterOverrides {
            min_match: Some(7),
            ..CompressionParameterOverrides::default()
        };
        assert_eq!(row.with_overrides(&overrides, Some(100_000)).min_match, 7);
        let short = CompressionParameterOverrides {
            min_match: Some(3),
            ..CompressionParameterOverrides::default()
        };
        assert_eq!(row.with_overrides(&short, Some(100_000)).min_match, 4);
    }

    /// `--show-default-cparams`'s numbers, against the reference's own output.
    ///
    /// Captured with `/ref/build-mt/zstd --show-default-cparams` on `datagen -g1000000 -s3` (and
    /// a 70 000-byte dictionary for the last case), which is the only oracle for this diagnostic:
    /// the crate's `window_log` is counted in 128 KiB blocks and reports 17 for a source the
    /// reference answers with 16, so reusing it here would print a different table.
    #[test]
    fn default_cparams_match_the_reference() {
        let level_three = default_parameters(3, Some(1_000_000), 0);
        assert_eq!(
            level_three,
            DefaultParameters {
                window_log: 20,
                chain_log: 16,
                hash_log: 17,
                search_log: 1,
                min_match: 5,
                target_length: 0,
                strategy: 2,
            }
        );
        let level_nineteen = default_parameters(19, Some(1_000_000), 0);
        assert_eq!(
            level_nineteen,
            DefaultParameters {
                window_log: 20,
                chain_log: 21,
                hash_log: 21,
                search_log: 7,
                min_match: 3,
                target_length: 256,
                strategy: 9,
            }
        );
        // A dictionary moves the window to the log of source plus dictionary, but not the band:
        // 1 070 000 bytes is still the "default" row, whose 21-bit window now just fits.
        assert_eq!(
            default_parameters(3, Some(1_000_000), 70_000),
            DefaultParameters {
                window_log: 21,
                chain_log: 16,
                hash_log: 17,
                search_log: 1,
                min_match: 5,
                target_length: 0,
                strategy: 2,
            }
        );
        // Unknown size keeps the row's window and tables: `zstd --show-default-cparams -` prints
        // 21/16/17/1/5/0/dfast.
        assert_eq!(
            default_parameters(3, None, 0),
            DefaultParameters {
                window_log: 21,
                chain_log: 16,
                hash_log: 17,
                search_log: 1,
                min_match: 5,
                target_length: 0,
                strategy: 2,
            }
        );
        // A 70 000-byte file is the <=128 KB row, window 17 above the 16 the block count reports.
        assert_eq!(
            default_parameters(3, Some(70_000), 0),
            DefaultParameters {
                window_log: 17,
                chain_log: 15,
                hash_log: 16,
                search_log: 2,
                min_match: 5,
                target_length: 0,
                strategy: 2,
            }
        );
        assert_eq!(level_three.strategy_name(), "ZSTD_dfast");
    }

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
            (CompressionLevel::Greedy, 5, 3, Strategy::Greedy),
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

    /// `Best` is not a measured named row: it is the numeric 19 row by decision. It must resolve
    /// through the numeric function for every source size, including the unknown-size row, and it
    /// must carry that row's `btultra2` strategy and reference columns rather than `Better`'s lazy2
    /// parameters with a different name.
    ///
    /// The equality with `numeric(19)` is the contract; the spelled-out values below catch a
    /// future change that leaves both sides equal to something else.
    #[test]
    fn best_is_the_numeric_nineteen_row() {
        for size in [None, Some(172), Some(1_508), Some(65_520), Some(1_000_000)] {
            assert_eq!(
                CompressionParameters::for_size(CompressionLevel::numeric(19), size),
                CompressionParameters::for_size(CompressionLevel::Best, size),
                "Best must be numeric 19 for size {size:?}"
            );
        }

        let unknown = CompressionParameters::from_level(CompressionLevel::Best);
        assert_eq!(Strategy::BtUltra2, unknown.strategy);
        assert_eq!(
            CompressionParameters::for_size(CompressionLevel::numeric(19), None),
            unknown
        );
        assert_eq!(Some(7), unknown.search_log);
        assert_eq!(Some(256), unknown.target_length);
        assert!(
            unknown.hash_log.is_some() && unknown.chain_log.is_some(),
            "Best carries the numeric row's table widths"
        );

        let small = CompressionParameters::for_size(CompressionLevel::Best, Some(4_068));
        assert_eq!(Strategy::BtUltra2, small.strategy);
        assert_eq!(3, small.min_match, "the optimal parser's floor");
        assert_eq!(1, small.window_blocks, "a 4 KB source needs one block");
    }

    /// The named levels keep the reference's extra columns absent, per level, so a parameter
    /// search is told "does not apply" instead of reading a zero and reporting a configuration it
    /// never ran. Numeric levels are the ones that fill them; `Best` is numeric 19 and is covered
    /// by `best_is_the_numeric_nineteen_row`.
    #[test]
    fn the_named_levels_report_the_reference_columns_absent() {
        for level in [
            CompressionLevel::Uncompressed,
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Greedy,
            CompressionLevel::DoubleFast,
            CompressionLevel::Better,
        ] {
            let p = CompressionParameters::from_level(level);
            assert_eq!(None, p.hash_log, "{level:?}: hash_log");
            assert_eq!(None, p.chain_log, "{level:?}: chain_log");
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

    /// Greedy shares `lazy_depth` 0 with the fast strategy and with the no-op one, so the depth
    /// cannot say which loop runs. Anything that went by the depth alone - a parameter search
    /// reporting the strategy, or the matcher choosing its loop - would run the fast loop for the
    /// greedy level, which is a different table and a different search entirely.
    #[test]
    fn greedy_is_neither_fast_nor_lazy_at_depth_zero() {
        let greedy = CompressionParameters::from_level(CompressionLevel::Greedy);
        assert!(greedy.strategy.is_greedy());
        assert_eq!(0, greedy.strategy.lazy_depth());
        assert!(!greedy.strategy.uses_fast_window());
        assert!(
            greedy.chain_depth > 0,
            "greedy walks the chain; a depth of zero would be the fast loop"
        );
        for level in [
            CompressionLevel::Uncompressed,
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Better,
            CompressionLevel::Best,
        ] {
            assert!(
                !CompressionParameters::from_level(level)
                    .strategy
                    .is_greedy(),
                "{:?} is not greedy",
                level
            );
        }
    }

    /// A patch window is applied *after* the row is resolved, so the row finder and the splitter
    /// must be re-resolved against the final window, as `ZSTD_resolveRowMatchFinderMode` and
    /// `ZSTD_resolveBlockSplitterMode` are at init. The row finder's boundary is `windowLog > 14`:
    /// a 4 KiB source gets a 13-bit window and must run the hash chain even though the row for the
    /// source size would have run the row finder. Forcing it on stays forced, like the reference's
    /// explicit `ZSTD_c_useRowMatchFinder`.
    #[test]
    fn a_patch_window_re_resolves_the_row_finder_and_splitter() {
        let row = CompressionParameters::for_size(CompressionLevel::numeric(5), Some(65_536));
        assert!(
            row.row_finder,
            "the row for this source runs the row finder"
        );
        let patch = row.with_window_log_and_dict(13, 8 << 20);
        assert!(!patch.row_finder, "a 13-bit patch window runs the chain");
        let forced = row
            .with_row_match_finder(Some(true))
            .with_window_log_and_dict(13, 8 << 20);
        assert!(
            forced.row_finder,
            "an explicit row finder survives the window"
        );
        let forced_off =
            CompressionParameters::for_size(CompressionLevel::numeric(5), Some(65_536))
                .with_row_match_finder(Some(false))
                .with_window_log_and_dict(20, 0);
        assert!(!forced_off.row_finder, "an explicit chain stays the chain");

        let best = CompressionParameters::for_size(CompressionLevel::numeric(19), Some(131_072));
        assert!(best.block_splitter, "the row for this source splits blocks");
        assert!(
            !best.with_window_log_and_dict(16, 0).block_splitter,
            "a 16-bit window leaves the splitter off"
        );
        assert!(
            best.with_window_log_and_dict(17, 0).block_splitter,
            "a 17-bit window turns the splitter on"
        );
    }

    /// The match finder is chosen from the strategy **and** the window, as the reference does.
    ///
    /// `ZSTD_resolveRowMatchFinderMode` (`zstd_compress.c:251`) enables the row finder only for
    /// `strategy >= ZSTD_greedy && strategy <= ZSTD_lazy2` with `windowLog > 14`; below that the
    /// hash chain runs, with its own hash width, probe budget and stopping rule. This was a
    /// strategy-only test, so levels 4 to 8 ran the row finder on 2 048 to 16 384 byte sources
    /// where the reference runs the chain, and diverged on every one of them.
    #[test]
    fn the_match_finder_follows_the_window_and_not_only_the_strategy() {
        for level in 1..=22 {
            for size in [
                1024u64, 2048, 4096, 8192, 16384, 32768, 65_536, 131_072, 262_144,
            ] {
                let params =
                    CompressionParameters::for_size(CompressionLevel::numeric(level), Some(size));
                let expected = params.strategy.supports_row_finder() && params.window_log > 14;
                assert_eq!(
                    expected, params.row_finder,
                    "level {} at {}: windowLog {}, strategy {:?}",
                    level, size, params.window_log, params.strategy
                );
            }
        }
        // The two sides of the boundary, spelled out: level 5 asks for a window of 11 bits at
        // 2 048 bytes and 17 at 131 072, and only the second gets the row finder.
        let tiny = CompressionParameters::for_size(CompressionLevel::numeric(5), Some(2_048));
        assert_eq!(11, tiny.window_log);
        assert!(
            !tiny.row_finder,
            "windowLog 11 is the chain's, not the row's"
        );
        let large = CompressionParameters::for_size(CompressionLevel::numeric(5), Some(262_144));
        assert_eq!(18, large.window_log);
        assert!(large.row_finder);
    }

    /// The boundaries are inclusive on the smaller side, exactly as the reference's comparisons
    /// are: 16384 is a 16 KiB source, 16385 is not. Off-by-one here would silently give a 16 KiB
    /// file the parameters meant for a 128 KiB one, and no frame-size test would notice, because
    /// both rows compress a 16 KiB file acceptably.
    #[test]
    fn the_size_bands_split_where_the_reference_splits() {
        assert_eq!(SizeBand::Tiny, SizeBand::of(Some(0)));
        assert_eq!(SizeBand::Tiny, SizeBand::of(Some(BAND_16K)));
        assert_eq!(SizeBand::Small, SizeBand::of(Some(BAND_16K + 1)));
        assert_eq!(SizeBand::Small, SizeBand::of(Some(BAND_128K)));
        assert_eq!(SizeBand::Medium, SizeBand::of(Some(BAND_128K + 1)));
        assert_eq!(SizeBand::Medium, SizeBand::of(Some(BAND_256K)));
        assert_eq!(SizeBand::Large, SizeBand::of(Some(BAND_256K + 1)));
        // An undeclared size is treated as large, like the reference does: guessing small would
        // handicap the common case of compressing a whole file.
        assert_eq!(SizeBand::Large, SizeBand::of(None));
    }

    /// The minimum match moves with the size, and that is the point of the whole table: the value
    /// that wins 5 bytes on a 1.5 KB descriptor loses them on a 65 KB one.
    #[test]
    fn the_minimum_match_follows_the_band() {
        let tiny = CompressionParameters::for_size(CompressionLevel::Better, Some(1500));
        let small = CompressionParameters::for_size(CompressionLevel::Better, Some(65_520));
        let large = CompressionParameters::for_size(CompressionLevel::Better, Some(14_000_000));
        assert_eq!(4, tiny.min_match);
        assert_eq!(4, small.min_match);
        assert_eq!(5, large.min_match);

        // The fast strategy is deliberately absent: its window keys the hash length to the block
        // size on its own, so a value here would be overwritten. Asserted below instead.
        let fast_tiny = CompressionParameters::for_size(CompressionLevel::Fastest, Some(1000));
        let fast_large = CompressionParameters::for_size(CompressionLevel::Fastest, Some(1 << 20));
        assert_eq!(
            CompressionParameters::from_level(CompressionLevel::Fastest).min_match,
            fast_tiny.min_match
        );
        assert_eq!(fast_tiny.min_match, fast_large.min_match);
    }

    /// The window never exceeds what the level asks for, and never exceeds the source: a decoder
    /// allocates from the header, so advertising 256 KiB for a 1.5 KB frame is a cost with no
    /// benefit.
    #[test]
    fn the_window_follows_the_source_size_up_to_the_reference_cap() {
        let base = CompressionParameters::from_level(CompressionLevel::Default);
        let small = CompressionParameters::for_size(CompressionLevel::Default, Some(1500));
        let exact = CompressionParameters::for_size(
            CompressionLevel::Default,
            Some(super::super::match_generator::SLICE_SIZE as u64),
        );
        // `ZSTD_getCParams`: `windowLog = min(log2(srcSize), 21)` for level 3. Sixteen 128 KiB
        // blocks is 2 MiB, i.e. windowLog 21.
        let two_meg = CompressionParameters::for_size(CompressionLevel::Default, Some(2 << 20));
        let huge = CompressionParameters::for_size(CompressionLevel::Default, Some(1 << 30));

        assert_eq!(1, small.window_blocks, "a 1.5 KB source needs one block");
        assert_eq!(1, exact.window_blocks, "one block of source is one block");
        assert_eq!(
            16, two_meg.window_blocks,
            "2 MiB of source is sixteen blocks"
        );
        assert_eq!(
            16, huge.window_blocks,
            "the cap holds, the window does not grow further"
        );

        // Level 1 caps at windowLog 19, four blocks, as the reference's level 1 does.
        assert_eq!(
            4,
            CompressionParameters::for_size(CompressionLevel::Fastest, Some(1 << 30)).window_blocks
        );

        // Unknown size keeps the level's window rather than guessing: the header's window is a
        // promise the decoder pays for, and an undeclared size is not evidence of a large source.
        assert_eq!(
            base.window_blocks,
            CompressionParameters::for_size(CompressionLevel::Default, None).window_blocks
        );
    }

    /// Everything the size does not move must stay exactly as the level had it, or this table
    /// becomes a second, silent source of parameter changes.
    ///
    /// `Best` is absent because it is the numeric 19 row, which resolves more than `min_match`
    /// and the window by size - exactly like `numeric(19)`; see `best_is_the_numeric_nineteen_row`.
    #[test]
    fn only_the_minimum_match_and_the_window_depend_on_size() {
        for level in [
            CompressionLevel::Uncompressed,
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Greedy,
            CompressionLevel::DoubleFast,
            CompressionLevel::Better,
        ] {
            let base = CompressionParameters::from_level(level);
            let sized = CompressionParameters::for_size(level, Some(1500));
            assert_eq!(
                base.chain_depth, sized.chain_depth,
                "{level:?}: chain_depth"
            );
            assert_eq!(base.strategy, sized.strategy, "{level:?}: strategy");
            assert_eq!(base.hash_log, sized.hash_log, "{level:?}: hash_log");
            assert_eq!(base.chain_log, sized.chain_log, "{level:?}: chain_log");
            assert_eq!(base.search_log, sized.search_log, "{level:?}: search_log");
            assert_eq!(
                base.target_length, sized.target_length,
                "{level:?}: target_length"
            );
        }
    }

    /// The dfast row, spelled out: `ZSTD_getCParams(3, 8_600_000, 0)` and
    /// `(3, 20_600_000, 0)` on the 1.4.8 tree both return
    /// `windowLog 21, hashLog 17, chainLog 16, searchLog 1, minMatch 5, targetLength 0`, i.e. the
    /// `{ 21, 16, 17, 1, 5, 0, ZSTD_dfast }` row of `ZSTD_defaultCParameters`.
    ///
    /// The numbers that land in [`CompressionParameters`] are the ones the matcher reads: the
    /// minimum match (which dfast also uses as its short-table key length) and the window. The two
    /// table sizes are constants of the strategy - `zstd_double_fast.c` takes them from `hashLog`
    /// and `chainLog`, and they differ - so they are asserted where they live, in
    /// `match_generator`.
    #[test]
    fn the_dfast_level_carries_the_reference_level_three_row() {
        let base = CompressionParameters::from_level(CompressionLevel::DoubleFast);
        assert_eq!(Strategy::DFast, base.strategy);
        assert_eq!(5, base.min_match, "minMatch of the level-3 dfast row");
        assert_eq!(
            0, base.chain_depth,
            "dfast has no chain: a depth here would put it on the suffix-store path"
        );
        assert_eq!(0, base.strategy.lazy_depth());
        assert!(!base.strategy.uses_fast_window());
        assert!(base.strategy.uses_dfast_window());
        assert!(!base.strategy.is_greedy());

        // windowLog 21 is sixteen 128 KiB blocks, and the source size caps it exactly as it caps
        // the other levels at that window.
        let large = CompressionParameters::for_size(CompressionLevel::DoubleFast, Some(1 << 30));
        assert_eq!(16, large.window_blocks, "windowLog 21");
        assert_eq!(5, large.min_match);
    }

    /// The format's own floor is `MINMATCH` = 3, and the search key is `MAX(4, MIN(6, minMatch))`.
    ///
    /// This test used to require `min_match >= 5` for every level and call the rows asking for four
    /// a "divergence". They were not: `zstd_lazy.c` asserts the clamp above in every search
    /// function, and `ZSTD_hashPtr` has no `case 3`, so four is the bound the reference itself uses.
    /// The consequence of getting that wrong was measurable - every source below 256 KiB diverged,
    /// because those rows are the ones that ask for four.
    #[test]
    fn every_row_keeps_its_min_match_inside_the_format_and_the_search_key_is_clamped() {
        for level in [
            CompressionLevel::Uncompressed,
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Greedy,
            CompressionLevel::DoubleFast,
            CompressionLevel::Better,
            CompressionLevel::Best,
        ] {
            assert!(
                CompressionParameters::from_level(level).min_match >= 3,
                "{:?}: min_match is below MINMATCH",
                level
            );
        }
        // Every numeric row lands inside `MINMATCH..=6`, and the value it lands on is the row's own
        // once the floor is applied - no level is silently widened any more.
        for level in 1..=22i32 {
            for size in [
                1024u64, 16384, 100_000, 131_072, 200_000, 262_144, 8_600_000,
            ] {
                let params =
                    CompressionParameters::for_size(CompressionLevel::numeric(level), Some(size));
                // Seven is legal: the `fast` rows for large sources ask for it, and its loop keys
                // the hash with `minMatch` as it stands. The tree and row searches clamp the key
                // to six themselves, exactly as `MAX(4, MIN(6, minMatch))` does in the reference.
                assert!(
                    (3..=7).contains(&params.min_match),
                    "level {level} at {size}: min_match {} outside MINMATCH..=7",
                    params.min_match
                );
                assert!(
                    params.search_log.is_some(),
                    "level {} at {}: no searchLog for the walk",
                    level,
                    size
                );
            }
        }
        // The rows that ask for four must keep four; five here was the defect.
        let four = CompressionParameters::for_size(CompressionLevel::numeric(5), Some(131_072));
        assert_eq!(4, four.min_match, "level 5 at 128 KiB asks for four");
    }

    /// One row of `docs/cparams-1.6.0.tsv`.
    struct DumpRow {
        size: u64,
        level: i32,
        window_log: u32,
        chain_log: u32,
        hash_log: u32,
        search_log: u32,
        min_match: u32,
        target_length: u32,
        strategy: &'static str,
    }

    /// The reference's answers, read from the committed dump rather than retyped.
    ///
    /// `docs/cparams-1.6.0.tsv` is `ZSTD_getCParams(level, srcSize, 0)` from a zstd 1.6.0 build,
    /// produced by `scripts/cparams_dump.c`. Including it means the test cannot drift from the
    /// dump: changing a number in either one fails here. A transcribed copy inside the test
    /// would have been a second table to keep right, which is the mistake this whole module
    /// exists to stop making.
    fn dump_rows() -> alloc::vec::Vec<DumpRow> {
        const DUMP: &str = include_str!("../../../docs/cparams-1.6.0.tsv");
        DUMP.lines()
            .filter(|line| !line.starts_with('#') && !line.starts_with("size\t"))
            .map(|line| {
                let columns: alloc::vec::Vec<&str> = line.split('\t').collect();
                assert_eq!(9, columns.len(), "malformed dump row: {line}");
                DumpRow {
                    size: columns[0].parse().expect("size"),
                    level: columns[1].parse().expect("level"),
                    window_log: columns[2].parse().expect("windowLog"),
                    chain_log: columns[3].parse().expect("chainLog"),
                    hash_log: columns[4].parse().expect("hashLog"),
                    search_log: columns[5].parse().expect("searchLog"),
                    min_match: columns[6].parse().expect("minMatch"),
                    target_length: columns[7].parse().expect("targetLength"),
                    strategy: match columns[8] {
                        "fast" => "fast",
                        "dfast" => "dfast",
                        "greedy" => "greedy",
                        "lazy" => "lazy",
                        "lazy2" => "lazy2",
                        "btlazy2" => "btlazy2",
                        "btopt" => "btopt",
                        "btultra" => "btultra",
                        "btultra2" => "btultra2",
                        other => panic!("unexpected strategy {}", other),
                    },
                }
            })
            .collect()
    }

    /// The strategy the dump names, as this crate runs it.
    fn expected_strategy(name: &str) -> Strategy {
        match name {
            "fast" => Strategy::Fast,
            "dfast" => Strategy::DFast,
            "greedy" => Strategy::Greedy,
            "lazy" => Strategy::Lazy { depth: 1 },
            "lazy2" => Strategy::Lazy { depth: 2 },
            "btlazy2" => Strategy::BtLazy2,
            "btopt" => Strategy::BtOpt,
            "btultra" => Strategy::BtUltra,
            "btultra2" => Strategy::BtUltra2,
            other => panic!("unexpected strategy {}", other),
        }
    }

    /// Every row of every band, against the numbers the reference returned.
    ///
    /// The dump covers all four bands and both sides of each boundary: 1024 and 16384 are the
    /// `<= 16 KB` row, 100000 and 131072 the `<= 128 KB` one, 200000 and 262144 the `<= 256 KB`
    /// one, and 300000, 8.6 MB and 20.6 MB the large one. 262144 is the boundary the reference
    /// compares with `<=`, so it must take the 256 KB row - and the dump says it does.
    #[test]
    fn every_numeric_row_matches_the_reference_dump() {
        const BANDS: [(u64, SizeBand); 9] = [
            (1024, SizeBand::Tiny),
            (16384, SizeBand::Tiny),
            (100_000, SizeBand::Small),
            (131_072, SizeBand::Small),
            (200_000, SizeBand::Medium),
            (262_144, SizeBand::Medium),
            (300_000, SizeBand::Large),
            (8_600_000, SizeBand::Large),
            (20_600_000, SizeBand::Large),
        ];
        let block = super::super::match_generator::SLICE_SIZE;

        let rows = dump_rows();
        assert_eq!(
            297,
            rows.len(),
            "33 levels (-10..=22) over nine sizes: the whole axis, negative levels included"
        );

        for row in rows {
            let case = format!("size {} level {}", row.size, row.level);
            let params = CompressionParameters::for_size(
                CompressionLevel::numeric(row.level),
                Some(row.size),
            );

            let band = BANDS
                .iter()
                .find(|(size, _)| *size == row.size)
                .map(|(_, band)| *band)
                .expect("every dump size has a band");
            assert_eq!(
                band,
                SizeBand::of(Some(row.size)),
                "{case}: the dump size must sit in this band"
            );

            // The row's windowLog, then the source cap: `min(ceil(size / 128 KiB), 2^(W-17))`.
            // Blocks, not windowLog, are what the matcher keeps; a row below windowLog 17 still
            // gets one block, which is why the declared window is `max(W, 17)`.
            let need = row.size.div_ceil(block as u64);
            let cap = if row.window_log >= 17 {
                1usize << (row.window_log - 17)
            } else {
                1
            };
            let expected_blocks = core::cmp::min(need, cap as u64) as usize;
            assert_eq!(
                expected_blocks, params.window_blocks,
                "{case}: window blocks"
            );
            let declared_log = (params.window_blocks * block).next_power_of_two().ilog2();
            assert_eq!(
                core::cmp::max(row.window_log, 17),
                declared_log,
                "{case}: declared windowLog, floored at this crate's one-block window"
            );

            assert_eq!(Some(row.hash_log), params.hash_log, "{case}: hashLog");
            assert_eq!(Some(row.chain_log), params.chain_log, "{case}: chainLog");
            assert_eq!(Some(row.search_log), params.search_log, "{case}: searchLog");
            assert_eq!(
                Some(row.target_length),
                params.target_length,
                "{case}: targetLength (the fast loop's step for negative levels)"
            );
            assert_eq!(
                core::cmp::max(
                    row.min_match,
                    min_match_floor(expected_strategy(row.strategy))
                ),
                params.min_match as u32,
                "{case}: minMatch, floored at what the row's search can be asked for"
            );
            assert_eq!(
                expected_strategy(row.strategy),
                params.strategy,
                "{case}: strategy"
            );

            // `1 << searchLog` probes count the bucket head, so the walk behind it is one less.
            let walks_a_chain = !matches!(params.strategy, Strategy::Fast | Strategy::DFast);
            let expected_depth = if walks_a_chain {
                let probes = (1u32 << row.search_log) - 1;
                (if probes > 255 { 255 } else { probes }) as u8
            } else {
                0
            };
            assert_eq!(
                expected_depth, params.chain_depth,
                "{case}: chainDepth from searchLog"
            );
        }
    }

    /// Level 9 changes its strategy at the 16 KiB boundary, and that is the row's fact, not an
    /// implementation detail of the matcher.
    ///
    /// The `<= 16 KB` row serves level 9 with `btlazy2`; every larger band serves it with `lazy2`.
    /// The numbers on either side are pinned because the tree's tables are sized from them:
    /// `hashLog` buckets, `chainLog` nodes doubled into the two child arrays, and `searchLog` the
    /// `1 << searchLog` comparisons a descent may make.
    #[test]
    fn level_nine_switches_to_the_tree_at_sixteen_kib() {
        let tiny = CompressionParameters::for_size(CompressionLevel::numeric(9), Some(16_384));
        assert_eq!(
            Strategy::BtLazy2,
            tiny.strategy,
            "16 КиБ - последний ряд с деревом"
        );
        assert_eq!(
            (Some(14), Some(15), Some(5)),
            (tiny.hash_log, tiny.chain_log, tiny.search_log),
            "hashLog, chainLog, searchLog ряда"
        );
        assert_eq!(31, tiny.chain_depth, "1 << searchLog - 1");
        // The row asks for `minMatch = 4` and the reference searches with exactly that: the search
        // functions assert `MAX(4, MIN(6, minMatch)) == mls`, and four is where that clamp lands.
        // This port used to raise it to five, which changed every bucket of the row's key.
        assert_eq!(4, tiny.min_match, "minMatch строки, без поднятия до пяти");
        assert_eq!(1, tiny.window_blocks, "вход целиком в одном блоке");
        assert_eq!(
            2,
            tiny.strategy.lazy_depth(),
            "тот же ленивый просмотр вперёд"
        );

        // One byte more and the row is the `<= 128 KB` one, whose level 9 is `lazy2`.
        let small = CompressionParameters::for_size(CompressionLevel::numeric(9), Some(16_385));
        assert_eq!(
            Strategy::Lazy { depth: 2 },
            small.strategy,
            "16 385 - уже lazy2"
        );
        assert_eq!(
            (Some(16), Some(15), Some(5)),
            (small.hash_log, small.chain_log, small.search_log),
            "hashLog, chainLog, searchLog соседнего ряда"
        );
    }

    /// A source with no declared size takes the large row, as the reference does with
    /// `ZSTD_CONTENTSIZE_UNKNOWN`.
    #[test]
    fn an_unknown_source_size_takes_the_large_row() {
        for level in 1..=9i32 {
            let unknown_size =
                CompressionParameters::for_size(CompressionLevel::numeric(level), None);
            let large =
                CompressionParameters::for_size(CompressionLevel::numeric(level), Some(1 << 30));
            assert_eq!(
                large.strategy, unknown_size.strategy,
                "level {level}: strategy"
            );
            assert_eq!(
                large.min_match, unknown_size.min_match,
                "level {level}: minMatch"
            );
            assert_eq!(
                large.chain_depth, unknown_size.chain_depth,
                "level {level}: depth"
            );
            assert_eq!(
                large.hash_log, unknown_size.hash_log,
                "level {level}: hashLog"
            );
            assert_eq!(
                large.chain_log, unknown_size.chain_log,
                "level {level}: chainLog"
            );
            // The window is the row's whole cap rather than the source's, since there is no
            // source size to cap it with.
            let row = DEFAULT_PARAMETERS[0][level as usize];
            assert_eq!(
                1usize << (row.window_log - 17),
                unknown_size.window_blocks,
                "level {level}: an undeclared size keeps the row's window"
            );
        }
    }

    /// The number is either a level or an error; there is no third answer.
    ///
    /// The axis is the reference's whole one now: -131072 to 22. Level 0 is a real level there -
    /// row 0, the base the negative levels are built on - and 10..=22 are the rows above `lazy2`.
    #[test]
    fn numeric_levels_outside_the_axis_are_refused() {
        for level in [-131_073i32, 23, 24, 255] {
            assert_eq!(None, NumericLevel::new(level), "level {level} was accepted");
            assert_eq!(
                Err(super::super::InvalidCompressionLevel(level)),
                NumericLevel::try_from(level),
                "level {level} must be reported, not rounded"
            );
        }
        assert_eq!(
            Some(-131_072),
            NumericLevel::new(-131_072).map(NumericLevel::get)
        );
        assert_eq!(Some(-999), NumericLevel::new(-999).map(NumericLevel::get));
        assert_eq!(Some(0), NumericLevel::new(0).map(NumericLevel::get));
        assert_eq!(Some(22), NumericLevel::new(22).map(NumericLevel::get));
        assert_eq!(Some(7), CompressionLevel::numeric(7).number());
        assert_eq!(None, CompressionLevel::Fastest.number());
    }

    #[test]
    #[should_panic(expected = "outside -131072..=22")]
    fn numeric_level_above_the_axis_panics_instead_of_falling_back() {
        let _ = CompressionLevel::numeric(23);
    }

    #[test]
    #[should_panic(expected = "outside -131072..=22")]
    fn numeric_level_below_the_axis_panics_instead_of_falling_back() {
        let _ = CompressionLevel::numeric(-131_073);
    }

    /// Level 0 is the reference's row 0 unchanged, and a negative level is the same row with the
    /// fast loop's step set from `-level` - the mechanism `--fast=N` uses.
    #[test]
    fn level_zero_means_the_default_level_and_negatives_step_wider() {
        // `0 == default`: level 0 resolves to level 3's row, not to row 0.
        let zero = CompressionParameters::for_size(CompressionLevel::numeric(0), Some(8_600_000));
        let three = CompressionParameters::for_size(CompressionLevel::numeric(3), Some(8_600_000));
        assert_eq!(zero.strategy, three.strategy);
        assert_eq!(zero.window_blocks, three.window_blocks);
        assert_eq!(zero.min_match, three.min_match);
        assert_eq!(zero.target_length, Some(0));

        // A negative level is row 0 with the step widened: same tables, larger targetLength.
        let minus_one =
            CompressionParameters::for_size(CompressionLevel::numeric(-1), Some(8_600_000));
        let minus_five =
            CompressionParameters::for_size(CompressionLevel::numeric(-5), Some(8_600_000));
        assert_eq!(minus_one.window_blocks, minus_five.window_blocks);
        assert_eq!(minus_one.hash_log, minus_five.hash_log);
        assert_eq!(minus_one.strategy, minus_five.strategy);
        assert_eq!(minus_one.target_length, Some(1));
        assert_eq!(minus_five.target_length, Some(5));
        // The axis's floor is `ZSTD_minCLevel()` = -131072, and its target length is the block
        // size: the step saturates at `131072 + 1` rather than at the legacy format's 999.
        let floor =
            CompressionParameters::for_size(CompressionLevel::numeric(-131_072), Some(8_600_000));
        assert_eq!(floor.strategy, Strategy::Fast);
        assert_eq!(floor.hash_log, minus_five.hash_log);
        assert_eq!(floor.target_length, Some(131_072));
        // Row 0 keeps its own `targetLength` of 1, so `--fast=1` is the row unchanged.
        assert_eq!(minus_one.strategy, Strategy::Fast);
    }

    /// Which levels run depends on the source size, because the four rows disagree: at 8.6 MB
    /// levels 10 to 15 are `lazy2`/`btlazy2`, while at 1 KiB level 11 is already `btopt` - and
    /// `btopt` runs now, so that band answers `true` on both sides.
    ///
    /// This is why "level 16 and above needs the optimal parser" is wrong as a rule about numbers,
    /// and why the refusal lives on the resolved strategy rather than on `NumericLevel`.
    #[test]
    fn whether_a_high_level_runs_depends_on_the_source_size() {
        let large = |level: i32| {
            CompressionParameters::for_size(CompressionLevel::numeric(level), Some(8_600_000))
        };
        let tiny = |level: i32| {
            CompressionParameters::for_size(CompressionLevel::numeric(level), Some(1024))
        };
        for level in 10..=15i32 {
            assert!(
                large(level).strategy.is_implemented(),
                "level {} at 8.6 MB must run",
                level
            );
        }
        // Levels 16 and 17 are `btopt`, which this crate now runs: the refusal moved up to the two
        // parsers that still need `minMatch == 3` and its HC3 table.
        for level in 16..=17i32 {
            assert!(
                large(level).strategy.is_implemented(),
                "level {} at 8.6 MB is btopt and must run",
                level
            );
        }
        // 18..22 are `btultra`/`btultra2`, which now run: their rows ask for `minMatch == 3` and
        // the HC3 table supplies the three-byte matches a tree descent cannot see.
        for level in 18..=22i32 {
            assert!(
                large(level).strategy.is_implemented(),
                "level {} at 8.6 MB names a parser this crate now runs",
                level
            );
        }
        // The disagreeing band: the same levels at 1 KiB are optimal parsers from 11 on.
        assert!(tiny(10).strategy.is_implemented(), "level 10 at 1 KiB");
        assert!(
            tiny(11).strategy.is_implemented(),
            "level 11 at 1 KiB is btopt, which runs"
        );
        // A strategy is always named, never substituted: 22 is `btultra2` everywhere.
        assert_eq!(large(22).strategy, Strategy::BtUltra2);
        assert_eq!(tiny(22).strategy, Strategy::BtUltra2);
    }

    /// `round_log2` has to agree with `f64::round(log2(n))` without using `std`; the geometric
    /// midpoint is the part a naive arithmetic-midpoint version gets wrong (23 rounds to 5, not 4).
    #[test]
    fn round_log2_rounds_at_the_geometric_midpoint() {
        use super::round_log2;
        for (n, expected) in [
            (1, 0),
            (2, 1),
            (3, 2),
            (4, 2),
            (5, 2),
            (6, 3),
            (7, 3),
            (8, 3),
            (15, 4),
            (16, 4),
            (22, 4),
            (23, 5),
            (24, 5),
            (31, 5),
            (32, 5),
            (128, 7),
            (181, 7),
            (182, 8),
            (256, 8),
        ] {
            assert_eq!(round_log2(n), expected, "n = {n}");
        }
    }
    /// `display_line` is public API (`encoding` is a public module) even though the CLI prints
    /// through `display_line_with`: a caller holding parameters and no override set uses it. The
    /// test pins all seven columns twice - once with every field set and once with every optional
    /// field absent, where `clog`/`hlog` follow `wlog`, `slog` is zero and `tlen` is zero - and
    /// then every strategy number, including the two `Lazy` depths that the reference numbers 4
    /// and 5.
    #[test]
    fn display_line_prints_the_seven_reference_columns() {
        let mut parameters = CompressionParameters::for_size(CompressionLevel::numeric(3), None);
        parameters.window_blocks = 1;
        parameters.chain_log = Some(18);
        parameters.hash_log = Some(19);
        parameters.search_log = Some(4);
        parameters.min_match = 5;
        parameters.target_length = Some(32);
        parameters.strategy = Strategy::BtUltra2;
        assert_eq!(
            "--zstd=wlog=17,clog=18,hlog=19,slog=4,mml=5,tlen=32,strat=9",
            parameters.display_line(),
            "все семь колонок с явными значениями"
        );

        parameters.window_blocks = 4;
        parameters.chain_log = None;
        parameters.hash_log = None;
        parameters.search_log = None;
        parameters.min_match = 4;
        parameters.target_length = None;
        parameters.strategy = Strategy::Greedy;
        assert_eq!(
            "--zstd=wlog=19,clog=19,hlog=20,slog=0,mml=4,tlen=0,strat=3",
            parameters.display_line(),
            "отсутствующие поля обязаны следовать за wlog"
        );

        // `round_log2` is not `ilog2`: 3 blocks round to 2 (wlog 19), 6 blocks to 3 (wlog 20).
        parameters.window_blocks = 3;
        assert_eq!(
            "--zstd=wlog=19,clog=19,hlog=20,slog=0,mml=4,tlen=0,strat=3",
            parameters.display_line(),
            "три блока округляются до двух"
        );
        parameters.window_blocks = 6;
        assert_eq!(
            "--zstd=wlog=20,clog=20,hlog=21,slog=0,mml=4,tlen=0,strat=3",
            parameters.display_line(),
            "шесть блоков округляются до восьми"
        );

        let strategies = [
            (Strategy::Fast, 1),
            (Strategy::DFast, 2),
            (Strategy::Greedy, 3),
            (Strategy::Lazy { depth: 0 }, 4),
            (Strategy::Lazy { depth: 1 }, 4),
            (Strategy::Lazy { depth: 2 }, 5),
            (Strategy::Lazy { depth: 9 }, 5),
            (Strategy::BtLazy2, 6),
            (Strategy::BtOpt, 7),
            (Strategy::BtUltra, 8),
            (Strategy::BtUltra2, 9),
            (Strategy::None, 0),
        ];
        for (strategy, expected) in strategies {
            parameters.strategy = strategy;
            assert!(
                parameters
                    .display_line()
                    .ends_with(&alloc::format!(",strat={expected}")),
                "{strategy:?} обязан печататься как {expected}: {}",
                parameters.display_line()
            );
        }
    }

    /// `ZSTD_getCParams(level, srcSize, dictSize)` from zstd 1.6.0 (`build-bullseye`), seven fields
    /// per row. This is the table itself, not a corpus average: every row was printed by the
    /// reference (`ZSTD_compressionParameters p = ZSTD_getCParams(...)`), including dictionaries,
    /// unknown sizes, the negative axis, the band boundaries and the huge values whose u32/hash
    /// caps are the surprising part of `ZSTD_adjustCParams_internal`.
    #[test]
    fn default_parameters_golden_table_matches_zstd_1_6_0() {
        const fn p(
            window_log: u32,
            chain_log: u32,
            hash_log: u32,
            search_log: u32,
            min_match: u32,
            target_length: u32,
            strategy: u8,
        ) -> DefaultParameters {
            DefaultParameters {
                window_log,
                chain_log,
                hash_log,
                search_log,
                min_match,
                target_length,
                strategy,
            }
        }
        const GOLDEN: &[(i32, Option<u64>, usize, DefaultParameters)] = &[
            (3, Some(1_024), 0, p(10, 10, 11, 2, 4, 0, 2)),
            (3, Some(2_048), 0, p(11, 11, 12, 2, 4, 0, 2)),
            (-5, Some(1_000_000), 0, p(19, 12, 13, 1, 6, 5, 1)),
            (
                -131_073,
                Some(1_000_000),
                0,
                p(19, 12, 13, 1, 6, 131_072, 1),
            ),
            (3, Some(5), 0, p(10, 6, 7, 2, 4, 0, 2)),
            (3, Some(64), 0, p(10, 6, 7, 2, 4, 0, 2)),
            (3, Some(5), 2, p(10, 6, 7, 2, 4, 0, 2)),
            (3, Some(100_000), 2, p(17, 15, 16, 2, 5, 0, 2)),
            // A source above `MAX_WINDOW_RESIZE` skips the first adjust; the u32 cast in the
            // reference's `ZSTD_adjustCParams_internal` is not reached at all.
            (3, Some((1u64 << 32) + 5), 0, p(21, 16, 17, 1, 5, 0, 2)),
            // A dictionary above `MAX_WINDOW_RESIZE` skips the same half. These sizes sit above
            // the 2^31 saturation branch (which returns 31 for the reference); the `else` below
            // it is where a mutation falls into the u32-wrapped low bits.
            (
                3,
                Some(1_000),
                (1usize << 32) - 500,
                p(21, 16, 17, 1, 5, 0, 2),
            ),
            (
                3,
                Some(1_000),
                (1usize << 32) + 16 - (1usize << 21),
                p(21, 16, 17, 1, 5, 0, 2),
            ),
            (3, Some(0), 0, p(21, 16, 17, 1, 5, 0, 2)),
            (3, None, 0, p(21, 16, 17, 1, 5, 0, 2)),
            (3, None, 70_000, p(17, 15, 16, 2, 5, 0, 2)),
            (10, Some(8_600_000), 0, p(22, 21, 22, 5, 5, 16, 5)),
            (12, Some((1u64 << 32) + 5), 0, p(22, 22, 23, 6, 5, 32, 5)),
            (12, Some((1u64 << 32) + 5), 1, p(22, 22, 23, 6, 5, 32, 5)),
            (5, Some(8_600_000), 0, p(21, 18, 19, 3, 5, 2, 3)),
            (1, Some(1_024), 0, p(10, 10, 11, 1, 5, 0, 1)),
            (5, Some(131_072), 0, p(17, 16, 17, 3, 4, 2, 3)),
            (9, Some(16_384), 0, p(14, 15, 14, 5, 4, 8, 6)),
            (22, Some(16_384), 0, p(14, 15, 15, 10, 3, 999, 9)),
            (19, Some(1_024), 0, p(10, 11, 11, 8, 3, 256, 9)),
            (19, Some(100_000), 0, p(17, 18, 17, 5, 3, 256, 9)),
            (19, Some(1_000_000), 0, p(20, 21, 21, 7, 3, 256, 9)),
            (3, Some(16_384), 0, p(14, 14, 15, 2, 4, 0, 2)),
            (3, Some(16_385), 0, p(15, 15, 16, 2, 5, 0, 2)),
            (3, Some(131_072), 0, p(17, 15, 16, 2, 5, 0, 2)),
            (3, Some(131_073), 0, p(18, 16, 16, 1, 4, 0, 2)),
            (3, Some(262_144), 0, p(18, 16, 16, 1, 4, 0, 2)),
            (3, Some(262_145), 0, p(19, 16, 17, 1, 5, 0, 2)),
            (3, Some(1_000_000), 70_000, p(21, 16, 17, 1, 5, 0, 2)),
            (6, Some(16_384), 0, p(14, 14, 14, 4, 4, 8, 5)),
            (6, Some(100_000), 0, p(17, 16, 17, 3, 4, 4, 4)),
            (6, Some(1_000_000), 0, p(20, 18, 19, 3, 5, 4, 4)),
        ];
        for &(level, size, dict, expected) in GOLDEN {
            assert_eq!(
                expected,
                default_parameters(level, size, dict),
                "ZSTD_getCParams({level}, {size:?}, {dict})"
            );
        }
    }

    /// `reference_id` -> `from_reference_id` is the identity on every reference strategy, and the
    /// inverse is total outside `1..=9`. This pins the two `Lazy` depths, the zero/none mapping and
    /// every arm a deleted match arm would turn into `None`.
    #[test]
    fn strategy_ids_round_trip_for_every_variant() {
        let ids = [
            (Strategy::None, 0u8),
            (Strategy::Fast, 1),
            (Strategy::DFast, 2),
            (Strategy::Greedy, 3),
            (Strategy::Lazy { depth: 1 }, 4),
            (Strategy::Lazy { depth: 2 }, 5),
            (Strategy::BtLazy2, 6),
            (Strategy::BtOpt, 7),
            (Strategy::BtUltra, 8),
            (Strategy::BtUltra2, 9),
        ];
        for (strategy, id) in ids {
            assert_eq!(id, strategy.reference_id(), "{strategy:?}");
            if id == 0 {
                assert_eq!(None, Strategy::from_reference_id(0));
            } else {
                let parsed = Strategy::from_reference_id(u32::from(id));
                assert_eq!(Some(strategy), parsed, "id {id} -> Strategy");
                assert_eq!(id, parsed.expect("parsed").reference_id());
            }
        }
        for depth in [0u8, 2, 3, 7, 255] {
            assert_eq!(5, Strategy::Lazy { depth }.reference_id());
        }
        for id in [10u32, 11, 255, u32::MAX] {
            assert_eq!(None, Strategy::from_reference_id(id), "id {id}");
        }
        assert_eq!(0, Strategy::BtOpt.opt_level());
        assert_eq!(2, Strategy::BtUltra.opt_level());
        assert_eq!(2, Strategy::BtUltra2.opt_level());
        for strategy in [
            Strategy::Fast,
            Strategy::DFast,
            Strategy::Greedy,
            Strategy::Lazy { depth: 1 },
            Strategy::Lazy { depth: 2 },
            Strategy::BtLazy2,
            Strategy::None,
        ] {
            assert_eq!(0, strategy.opt_level(), "{strategy:?}");
        }
    }

    /// `printDefaultCParams` names every `ZSTD_strategyMap` entry; a deleted arm prints `""`.
    #[test]
    fn strategy_names_cover_every_reference_number() {
        let names = [
            (0u8, ""),
            (1, "ZSTD_fast"),
            (2, "ZSTD_dfast"),
            (3, "ZSTD_greedy"),
            (4, "ZSTD_lazy"),
            (5, "ZSTD_lazy2"),
            (6, "ZSTD_btlazy2"),
            (7, "ZSTD_btopt"),
            (8, "ZSTD_btultra"),
            (9, "ZSTD_btultra2"),
            (10, ""),
            (255, ""),
        ];
        for (strategy, expected) in names {
            let params = DefaultParameters {
                window_log: 0,
                chain_log: 0,
                hash_log: 0,
                search_log: 0,
                min_match: 0,
                target_length: 0,
                strategy,
            };
            assert_eq!(expected, params.strategy_name(), "strategy {strategy}");
        }
    }

    /// The optimal parsers floor `minMatch` at three and every other search at four. The current
    /// table never asks for less, so only a direct call can see the floor itself.
    #[test]
    fn min_match_floor_is_three_for_optimal_and_four_otherwise() {
        for strategy in [
            Strategy::Fast,
            Strategy::DFast,
            Strategy::Greedy,
            Strategy::Lazy { depth: 1 },
            Strategy::Lazy { depth: 2 },
            Strategy::BtLazy2,
            Strategy::None,
        ] {
            assert_eq!(4, min_match_floor(strategy), "{strategy:?}");
        }
        for strategy in [Strategy::BtOpt, Strategy::BtUltra, Strategy::BtUltra2] {
            assert_eq!(3, min_match_floor(strategy), "{strategy:?}");
        }
    }

    /// The attached-dictionary row is `ZSTD_cpm_attachDict`: the source alone picks the row and
    /// the table widths are capped against the unfloored window, so below 1 KiB both widths are one
    /// bit narrower than `for_size` leaves them. The comment on the method measured 10/9/10 on 409
    /// bytes; the exact boundary is 1024, where the decrement stops.
    #[test]
    fn attached_dictionary_widths_drop_below_the_window_floor() {
        let level = CompressionLevel::numeric(3);
        let plain = CompressionParameters::for_size(level, Some(409));
        assert_eq!(
            (10, Some(10), Some(11)),
            (plain.window_log, plain.chain_log, plain.hash_log)
        );
        let attached = CompressionParameters::for_size_attached_dictionary(level, 409);
        assert_eq!(
            (10, Some(9), Some(10)),
            (attached.window_log, attached.chain_log, attached.hash_log)
        );

        for (size, chain_log, hash_log) in [
            (0u64, Some(9), Some(10)),
            (5, Some(9), Some(10)),
            (1_023, Some(9), Some(10)),
            (1_024, Some(10), Some(11)),
            (2_048, Some(11), Some(12)),
        ] {
            let p = CompressionParameters::for_size_attached_dictionary(level, size);
            assert_eq!(
                (chain_log, hash_log),
                (p.chain_log, p.hash_log),
                "attached dictionary at {size} bytes"
            );
            if size >= 1_024 {
                assert_eq!(
                    CompressionParameters::for_size(level, Some(size)),
                    p,
                    "at and above 1024 bytes the attached row is for_size"
                );
            }
        }
    }

    /// `with_window_log_and_dict` is `ZSTD_dictAndWindowLog` plus the table caps. Every case below
    /// exercises a branch the existing `--long` test did not: the row-finder boundary 14/15, a
    /// dictionary that lifts the cap, the 2^31 saturation, the u64 `leading_zeros` arithmetic and
    /// the tree strategies' `chainLog - 1` cycle.
    #[test]
    fn with_window_log_and_dict_caps_tables_and_resolves_modes() {
        let base = CompressionParameters::for_size(CompressionLevel::numeric(9), None);
        assert_eq!(Some(21), base.hash_log);
        assert_eq!(Some(20), base.chain_log);
        let at13 = base.with_window_log_and_dict(13, 0);
        let at14 = base.with_window_log_and_dict(14, 0);
        let at15 = base.with_window_log_and_dict(15, 0);
        assert!(!at13.row_finder);
        assert!(!at14.row_finder, "windowLog 14 is still the chain");
        assert!(at15.row_finder, "windowLog 15 turns the row finder on");

        let wide = CompressionParameters {
            hash_log: Some(22),
            chain_log: Some(22),
            ..base
        };
        let same = wide.with_window_log_and_dict(20, 0);
        assert_eq!((Some(21), Some(20)), (same.hash_log, same.chain_log));

        // 1 MiB dictionary plus a 20-bit window is 2^21; the cap is 21, not the window 20.
        let dicted = wide.with_window_log_and_dict(20, 1 << 20);
        assert_eq!(
            (Some(22), Some(21)),
            (dicted.hash_log, dicted.chain_log),
            "dictionary lifts the table cap above windowLog"
        );

        let widest = CompressionParameters {
            hash_log: Some(40),
            chain_log: Some(40),
            ..base
        };
        let small_dict = widest.with_window_log_and_dict(20, 1);
        assert_eq!(
            (Some(22), Some(21)),
            (small_dict.hash_log, small_dict.chain_log)
        );
        let saturated = widest.with_window_log_and_dict(20, 1usize << 31);
        assert_eq!(
            (Some(32), Some(31)),
            (saturated.hash_log, saturated.chain_log),
            "a dictionary reaching 2^31 saturates at windowLog 31"
        );

        let tree = CompressionParameters {
            hash_log: Some(22),
            chain_log: Some(30),
            strategy: Strategy::BtOpt,
            ..base
        };
        let tree_capped = tree.with_window_log_and_dict(20, 0);
        assert_eq!(Some(21), tree_capped.chain_log, "cycleLog is chainLog - 1");
        assert!(
            tree_capped.block_splitter,
            "windowLog 20 >= 17 for an optimal parser"
        );
        assert!(!tree.with_window_log_and_dict(16, 0).block_splitter);
    }

    /// `with_overrides` re-resolves the row finder and block splitter from the final window, and
    /// treats zero requests as absent. The 14/15 and 16/17 boundaries are the ones a `>`/`>=`
    /// change moves.
    #[test]
    fn with_overrides_resolves_mode_boundaries_and_ignores_zero() {
        let row_finder_base =
            CompressionParameters::for_size(CompressionLevel::numeric(5), Some(1 << 20));
        assert!(row_finder_base.strategy.supports_row_finder());
        let window = |w: u32| CompressionParameterOverrides {
            window_log: Some(w),
            ..CompressionParameterOverrides::default()
        };
        let at14 = row_finder_base.with_overrides(&window(14), Some(1 << 20));
        let at15 = row_finder_base.with_overrides(&window(15), Some(1 << 20));
        assert_eq!(14, at14.window_log);
        assert!(!at14.row_finder, "14 bits stays on the chain");
        assert_eq!(15, at15.window_log);
        assert!(at15.row_finder, "15 bits runs the row finder");

        let splitter_base =
            CompressionParameters::for_size(CompressionLevel::numeric(19), Some(1 << 20));
        let at16 = splitter_base.with_overrides(&window(16), Some(1 << 20));
        let at17 = splitter_base.with_overrides(&window(17), Some(1 << 20));
        assert!(!at16.block_splitter, "16 bits leaves the splitter off");
        assert!(at17.block_splitter, "17 bits turns the splitter on");

        let zeros = CompressionParameterOverrides {
            window_log: Some(0),
            chain_log: Some(0),
            hash_log: Some(0),
            search_log: Some(0),
            min_match: Some(0),
            target_length: Some(0),
            strategy: Some(0),
        };
        let unchanged = row_finder_base.with_overrides(&zeros, Some(1 << 20));
        assert_eq!(row_finder_base, unchanged, "zero means keep the row");
        let bad_strategy = CompressionParameterOverrides {
            strategy: Some(99),
            ..CompressionParameterOverrides::default()
        };
        assert_eq!(
            row_finder_base.strategy,
            row_finder_base
                .with_overrides(&bad_strategy, Some(1 << 20))
                .strategy,
            "an id outside 1..=9 is refused, not applied"
        );
        let zero_size =
            row_finder_base.with_overrides(&CompressionParameterOverrides::default(), Some(0));
        assert_eq!(10, zero_size.window_log);
    }

    /// `adjusted_to_source` is the second half of `ZSTD_adjustCParams_internal`: power-of-two
    /// source sizes test the `(size - 1).ilog2() + 1` ceiling, `64` the floor at 6, and sizes
    /// below 1 KiB the window floor at 10 before the table caps.
    #[test]
    fn adjusted_to_source_handles_zero_powers_and_caps() {
        let base = CompressionParameters {
            window_log: 22,
            hash_log: Some(30),
            chain_log: Some(30),
            ..CompressionParameters::for_size(CompressionLevel::numeric(9), None)
        };
        assert_eq!(
            base,
            base.adjusted_to_source(None),
            "unknown size is a no-op"
        );

        let zero = base.adjusted_to_source(Some(0));
        assert_eq!(
            (10, Some(11), Some(10)),
            (zero.window_log, zero.hash_log, zero.chain_log),
            "an empty source floors the window at 10"
        );
        let sixty_four = base.adjusted_to_source(Some(64));
        assert_eq!(
            (10, Some(11), Some(10)),
            (
                sixty_four.window_log,
                sixty_four.hash_log,
                sixty_four.chain_log
            ),
            "64 bytes is srcLog 6, floored to 10"
        );
        let power = base.adjusted_to_source(Some(2_048));
        assert_eq!(
            (11, Some(12), Some(11)),
            (power.window_log, power.hash_log, power.chain_log),
            "2048 bytes is exactly srcLog 11 and caps hash at 12"
        );
        let large = base.adjusted_to_source(Some(1 << 20));
        assert_eq!(
            (20, Some(21), Some(20)),
            (large.window_log, large.hash_log, large.chain_log)
        );
        let at_window = CompressionParameters {
            window_log: 22,
            hash_log: Some(11),
            chain_log: Some(10),
            ..base
        }
        .adjusted_to_source(Some(2_048));
        assert_eq!(
            (11, Some(11)),
            (at_window.window_log, at_window.hash_log),
            "hashLog equal to windowLog stays put; only windowLog + 1 is the cap"
        );
    }

    /// `window_blocks_for`: large windows shift by `window_log - 17`, unknown sizes take the cap,
    /// an empty source still needs one block, and a source larger than the window is capped.
    #[test]
    fn window_blocks_for_pins_the_shift_and_zero_source() {
        use super::super::match_generator::SLICE_SIZE;
        assert_eq!(8, CompressionParameters::window_blocks_for(20, None));
        assert_eq!(2, CompressionParameters::window_blocks_for(18, None));
        assert_eq!(1, CompressionParameters::window_blocks_for(17, None));
        assert_eq!(1, CompressionParameters::window_blocks_for(16, None));
        assert_eq!(
            1,
            CompressionParameters::window_blocks_for(17, Some(0)),
            "div_ceil(0) must floor at one block"
        );
        let block = SLICE_SIZE as u64;
        assert_eq!(1, CompressionParameters::window_blocks_for(20, Some(1)));
        assert_eq!(1, CompressionParameters::window_blocks_for(20, Some(block)));
        assert_eq!(
            3,
            CompressionParameters::window_blocks_for(20, Some(3 * block))
        );
        assert_eq!(
            8,
            CompressionParameters::window_blocks_for(20, Some(100 * block)),
            "a source wider than the window takes the cap"
        );
    }

    /// `display_line_with` falls back to `wlog + 1` for a named level's absent `hashLog`, and zero
    /// override fields mean "not requested". The existing `--zstd=` test always supplied every
    /// field, so only this path exercises `self.hash_log.unwrap_or(wlog + 1)`.
    #[test]
    fn display_line_with_uses_the_reference_fallbacks() {
        let mut named = CompressionParameters::from_level(CompressionLevel::Fastest);
        // Pin the window log here so this test covers the absent-table fallback and not the
        // `from_level` formula its own test owns.
        named.window_log = 18;
        assert_eq!(None, named.hash_log);
        let expected = "--zstd=wlog=18,clog=18,hlog=19,slog=0,mml=6,tlen=0,strat=1";
        assert_eq!(
            expected,
            named.display_line_with(&CompressionParameterOverrides::default())
        );
        let zeros = CompressionParameterOverrides {
            window_log: Some(0),
            chain_log: Some(0),
            hash_log: Some(0),
            search_log: Some(0),
            min_match: Some(0),
            target_length: Some(0),
            strategy: Some(0),
        };
        assert_eq!(expected, named.display_line_with(&zeros));
    }

    /// Named levels keep the whole `from_level` row: two default window blocks (windowLog 18) and
    /// none of the numeric reference columns. The `17 + trailing_zeros` expression is what turns
    /// the block count into the advertised exponent.
    #[test]
    fn from_level_pins_every_field_and_the_default_window_log() {
        for level in [
            CompressionLevel::Uncompressed,
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Greedy,
            CompressionLevel::DoubleFast,
            CompressionLevel::Better,
        ] {
            let p = CompressionParameters::from_level(level);
            assert_eq!(DEFAULT_WINDOW_BLOCKS, p.window_blocks, "{level:?}");
            assert_eq!(18, p.window_log, "{level:?}");
            assert_eq!(None, p.hash_log, "{level:?}");
            assert_eq!(None, p.chain_log, "{level:?}");
            assert_eq!(None, p.search_log, "{level:?}");
            assert_eq!(None, p.target_length, "{level:?}");
            assert!(!p.row_finder, "{:?}: row_finder", level);
            assert!(!p.row_finder_locked, "{:?}: row_finder_locked", level);
            assert!(!p.block_splitter, "{:?}: block_splitter", level);
        }
    }

    /// `implemented()` reports the four knobs the search may vary, in order, from the row itself.
    /// A whole-function replacement with a constant array says nothing about the parameters.
    #[test]
    fn implemented_reports_the_four_varying_knobs() {
        let better = CompressionParameters::from_level(CompressionLevel::Better);
        assert_eq!(
            [
                ("window_blocks", DEFAULT_WINDOW_BLOCKS as u64),
                ("min_match", 5),
                ("chain_depth", 24),
                ("strategy", 2),
            ],
            better.implemented()
        );
        let fastest = CompressionParameters::from_level(CompressionLevel::Fastest);
        assert_eq!(
            [
                ("window_blocks", DEFAULT_WINDOW_BLOCKS as u64),
                ("min_match", 6),
                ("chain_depth", 0),
                ("strategy", 0),
            ],
            fastest.implemented()
        );
    }

    /// `for_named_level` must refuse `Best` rather than silently giving it `Better`'s row: the
    /// named path is only for the measured named levels, and `Best` is numeric 19.
    #[test]
    #[should_panic(expected = "Best is resolved through for_numeric_level, not for_named_level")]
    fn for_named_level_refuses_best() {
        let _ = CompressionParameters::for_named_level(CompressionLevel::Best, Some(1_000));
    }

    /// `for_named_level` still resolves a normal named level at size 0 and above its windows.
    #[test]
    fn for_named_level_handles_zero_and_large_sizes() {
        let zero = CompressionParameters::for_named_level(CompressionLevel::Default, Some(0));
        assert_eq!(1, zero.window_blocks);
        let huge = CompressionParameters::for_named_level(CompressionLevel::Default, Some(1 << 30));
        assert_eq!(16, huge.window_blocks, "windowLog 21 cap");
        assert_eq!(
            CompressionParameters::for_named_level(CompressionLevel::Default, Some(1 << 30)),
            CompressionParameters::for_size(CompressionLevel::Default, Some(1 << 30))
        );
    }

    /// A dictionary whose size wraps `dict + window_size` around `u64` reaches the reference's
    /// `ZSTD_adjustCParams_internal` `else` branch with a small `dictAndWindowSize`. The
    /// reference still caps `hashLog` at `D + 1` and `chainLog` at `D` (`D = highbit32(d - 1) + 1`),
    /// even when `d` is only a few bytes. All rows below were read from zstd 1.6.0
    /// (`build-bullseye`, `ZSTD_getCParams(level, 1, dict)`); the dictionary is
    /// `2^64 - 2^window_log + k`, so adding the row's window leaves exactly `k`.
    #[test]
    fn default_parameters_wrapped_dictionary_matches_the_reference() {
        const fn p(
            window_log: u32,
            chain_log: u32,
            hash_log: u32,
            search_log: u32,
            min_match: u32,
            target_length: u32,
            strategy: u8,
        ) -> DefaultParameters {
            DefaultParameters {
                window_log,
                chain_log,
                hash_log,
                search_log,
                min_match,
                target_length,
                strategy,
            }
        }
        // (level, window_log whose block is subtracted, wrapped remainder k, expected)
        let cases = [
            (1, 19, 2, p(19, 1, 2, 1, 7, 0, 1)),
            (1, 19, 3, p(19, 2, 3, 1, 7, 0, 1)),
            (1, 19, 4, p(19, 2, 3, 1, 7, 0, 1)),
            (1, 19, 5, p(19, 3, 4, 1, 7, 0, 1)),
            (1, 19, 16, p(19, 4, 5, 1, 7, 0, 1)),
            (1, 19, 17, p(19, 5, 6, 1, 7, 0, 1)),
            (3, 21, 2, p(21, 1, 2, 1, 5, 0, 2)),
            (3, 21, 3, p(21, 2, 3, 1, 5, 0, 2)),
            (3, 21, 4, p(21, 2, 3, 1, 5, 0, 2)),
            (3, 21, 5, p(21, 3, 4, 1, 5, 0, 2)),
            (3, 21, 16, p(21, 4, 5, 1, 5, 0, 2)),
            (3, 21, 17, p(21, 5, 6, 1, 5, 0, 2)),
            (5, 21, 2, p(21, 1, 2, 3, 5, 2, 3)),
            (5, 21, 3, p(21, 2, 3, 3, 5, 2, 3)),
            (5, 21, 4, p(21, 2, 3, 3, 5, 2, 3)),
            (5, 21, 5, p(21, 3, 4, 3, 5, 2, 3)),
            (5, 21, 16, p(21, 4, 5, 3, 5, 2, 3)),
            (5, 21, 17, p(21, 5, 6, 3, 5, 2, 3)),
            (9, 22, 2, p(22, 1, 2, 4, 5, 16, 5)),
            (9, 22, 3, p(22, 2, 3, 4, 5, 16, 5)),
            (9, 22, 4, p(22, 2, 3, 4, 5, 16, 5)),
            (9, 22, 5, p(22, 3, 4, 4, 5, 16, 5)),
            (9, 22, 16, p(22, 4, 5, 4, 5, 16, 5)),
            (9, 22, 17, p(22, 5, 6, 4, 5, 16, 5)),
            (19, 23, 2, p(23, 2, 2, 7, 3, 256, 9)),
            (19, 23, 3, p(23, 3, 3, 7, 3, 256, 9)),
            (19, 23, 4, p(23, 3, 3, 7, 3, 256, 9)),
            (19, 23, 5, p(23, 4, 4, 7, 3, 256, 9)),
            (19, 23, 16, p(23, 5, 5, 7, 3, 256, 9)),
            (19, 23, 17, p(23, 6, 6, 7, 3, 256, 9)),
        ];
        for (level, window_log, k, expected) in cases {
            let dict = 0usize.wrapping_sub(1usize << window_log).wrapping_add(k);
            assert_eq!(
                expected,
                default_parameters(level, Some(1), dict),
                "level {level}, dict {dict} wraps a {window_log}-bit window to {k}"
            );
        }
    }
}
