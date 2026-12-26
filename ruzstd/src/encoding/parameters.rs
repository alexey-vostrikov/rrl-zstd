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
    fn the_window_is_capped_by_the_source() {
        let base = CompressionParameters::from_level(CompressionLevel::Default);
        let small = CompressionParameters::for_size(CompressionLevel::Default, Some(1500));
        let exact = CompressionParameters::for_size(
            CompressionLevel::Default,
            Some(super::super::match_generator::SLICE_SIZE as u64),
        );
        let big = CompressionParameters::for_size(CompressionLevel::Default, Some(1 << 30));

        assert_eq!(1, small.window_blocks, "a 1.5 KB source needs one block");
        assert_eq!(1, exact.window_blocks, "one block of source is one block");
        assert_eq!(
            base.window_blocks, big.window_blocks,
            "a huge source keeps the level's window, it does not grow it"
        );

        // Unknown size keeps the level's window rather than guessing.
        assert_eq!(
            base.window_blocks,
            CompressionParameters::for_size(CompressionLevel::Default, None).window_blocks
        );
    }

    /// Everything the size does not move must stay exactly as the level had it, or this table
    /// becomes a second, silent source of parameter changes.
    #[test]
    fn only_the_minimum_match_and_the_window_depend_on_size() {
        for level in [
            CompressionLevel::Uncompressed,
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Better,
            CompressionLevel::Best,
        ] {
            let base = CompressionParameters::from_level(level);
            let sized = CompressionParameters::for_size(level, Some(1500));
            assert_eq!(
                base.chain_depth, sized.chain_depth,
                "{level:?}: chain_depth"
            );
            assert_eq!(base.strategy, sized.strategy, "{level:?}: strategy");
            assert_eq!(base.hash_log, sized.hash_log, "{level:?}: hash_log");
            assert_eq!(base.search_log, sized.search_log, "{level:?}: search_log");
            assert_eq!(
                base.target_length, sized.target_length,
                "{level:?}: target_length"
            );
        }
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
