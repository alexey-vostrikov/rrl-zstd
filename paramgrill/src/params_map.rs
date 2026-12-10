//! From the reference's parameter numbers to this crate's [`CompressionParameters`].
//!
//! The translation is where honesty has to be mechanical rather than remembered: three of the
//! reference's numbers have no exact equivalent here (the window is quantised to 128 KiB blocks,
//! `targetLength` is carried but not read, and `btopt`/`btultra`/`btultra2` do not exist), so
//! every translation returns the notes it had to make. A caller prints them; nothing is silently
//! rounded.

use ruzstd::encoding::{CompressionParameters, Strategy};

use crate::params::{Params, Var};

/// The result of translating a parameter set.
pub struct Translated {
    pub parameters: CompressionParameters,
    /// What could not be honoured exactly, in the order the numbers were read.
    pub notes: Vec<String>,
}

/// `windowLog` the matcher can actually reach for a given block count.
pub fn effective_window_log(blocks: usize) -> u32 {
    17 + blocks.ilog2()
}

/// Blocks needed for a `windowLog`, clamped to what the *parameter table* can express.
///
/// The `min(4)` is not the matcher's ceiling: that is [`MAX_WINDOW_BLOCKS`] and only `--long`
/// reaches it, through the long-distance matcher rather than through a parameter row. The rows this
/// translation feeds stop at `windowLog` 21, i.e. 16 blocks, so a wider `wlog` here would name a
/// window no row can build. Keeping the two ceilings apart is why the clamp is a literal and not the
/// constant.
fn blocks_for_window_log(window_log: u32) -> usize {
    if window_log <= 17 {
        return 1;
    }
    1usize << (window_log - 17).min(4)
}

/// Strategy number to the crate's enum, or an error naming the strategies that are missing.
///
/// The reference numbers are `ZSTD_strategy`: 1 fast, 2 dfast, 3 greedy, 4 lazy, 5 lazy2,
/// 6 btlazy2, 7 btopt, 8 btultra, 9 btultra2. The three optimal parsers are the ones this crate
/// does not implement, and saying so is the difference between a search over a smaller space and a
/// search that pretends to cover it.
pub fn strategy_from_number(number: u32) -> Result<Strategy, String> {
    match number {
        1 => Ok(Strategy::Fast),
        2 => Ok(Strategy::DFast),
        3 => Ok(Strategy::Greedy),
        4 => Ok(Strategy::Lazy { depth: 1 }),
        5 => Ok(Strategy::Lazy { depth: 2 }),
        6 => Ok(Strategy::BtLazy2),
        7..=9 => Err(format!(
            "strategy {number} ({}) is not implemented: this crate has fast, dfast, greedy, lazy, \
             lazy2 and btlazy2; the optimal parsers are missing",
            crate::params::STRATEGY_NAMES[number as usize]
        )),
        other => Err(format!("strategy {other} is outside 1..=9")),
    }
}

/// The reference's numbers replaced by the ones this crate will actually use.
///
/// Only `wlog` moves: our window is a whole number of 128 KiB blocks, so `wlog=10` and `wlog=23`
/// both land on 17 and 21. Printing the number that was asked for would print a parameter set that
/// was never measured - and `--zstd=wlog=23` means something else to the reference binary.
pub fn effective(params: &Params) -> Params {
    let mut out = *params;
    if let Some(window_log) = params.get(Var::Wlog) {
        let blocks = blocks_for_window_log(window_log);
        out.set(Var::Wlog, effective_window_log(blocks));
    }
    out
}

/// `redundantParams`: a set that cannot be the answer, whatever it measures.
///
/// The reference's rules, in our units. Two of them need translating because our window is a
/// whole number of 128 KiB blocks rather than a power of two:
///
/// * a window wider than the data has nothing to point back at - the reference compares
///   `1 << (wlog - 1)` against the block size, we compare the block count against what the input
///   needs;
/// * `chainLog`/`searchLog`/`hashLog` bounds only apply where the chosen strategy reads them
///   ([`Params::affects_output`]); the reference applies all three to every strategy because every
///   one of its templates reads all three.
///
/// A set that is redundant is not measured at all. Measuring it would spend a benchmark and, worse,
/// could win: a 2 MiB window on a 4 KB descriptor compresses the same and reads as an improvement
/// in every column.
pub fn redundant(params: &Params, block_len: u64, memory_limit: Option<u64>) -> bool {
    let Ok(translated) = translate(params) else {
        return true;
    };
    let parameters = translated.parameters;
    if let Some(limit) = memory_limit {
        if estimate_memory(&parameters) > limit {
            return true;
        }
    }

    const BLOCK: u64 = 128 * 1024;
    let needed = block_len.max(1).div_ceil(BLOCK).max(1);
    if parameters.window_blocks as u64 > needed {
        return true;
    }

    let strategy = params.get(Var::Strat).unwrap_or(1);
    let window_log = effective_window_log(parameters.window_blocks);
    if Params::affects_output(Var::Clog, strategy) {
        if let Some(chain_log) = params.get(Var::Clog) {
            let limit = if strategy >= 6 {
                window_log + 1
            } else {
                window_log
            };
            if chain_log > limit {
                return true;
            }
        }
    }
    if Params::affects_output(Var::Slog, strategy) {
        if let (Some(search_log), Some(chain_log)) = (params.get(Var::Slog), params.get(Var::Clog))
        {
            if search_log > chain_log {
                return true;
            }
        }
    }
    if Params::affects_output(Var::Hlog, strategy) {
        if let Some(hash_log) = params.get(Var::Hlog) {
            if hash_log > window_log + 1 {
                return true;
            }
        }
    }
    false
}

/// Our estimate of what a parameter set makes the encoder hold.
///
/// The reference asks `ZSTD_estimateCStreamSize_usingCParams`; this crate has no such entry point,
/// so the number comes from what the matcher allocates: the window in 128 KiB blocks, the
/// flat-window hash tables where the strategy has them, and a block-sized scratch area. Comparable
/// run to run, not comparable with the reference's - which is why a memory constraint is reported as
/// ours rather than left looking like a transcription.
pub fn estimate_memory(parameters: &CompressionParameters) -> u64 {
    const BLOCK: u64 = 128 * 1024;
    let mut total = parameters.window_blocks as u64 * BLOCK + BLOCK;
    if let Some(hash_log) = parameters.hash_log {
        total += (1u64 << hash_log.min(30)) * 4;
    }
    if let Some(chain_log) = parameters.chain_log {
        total += (1u64 << chain_log.min(30)) * 4;
    }
    total
}

/// Translate a parameter set, filling unset values with the reference's minimums.
pub fn translate(params: &Params) -> Result<Translated, String> {
    let params = params.with_minimums();
    let mut notes = Vec::new();

    let window_log = params.get(Var::Wlog).unwrap_or(Var::Wlog.min());
    let blocks = blocks_for_window_log(window_log);
    let effective = effective_window_log(blocks);
    if effective != window_log {
        notes.push(format!(
            "wlog={window_log} is not representable: the window is kept in 128 KiB blocks, \
             effective wlog={effective} ({blocks} block(s))"
        ));
    }

    let search_log = params.get(Var::Slog).unwrap_or(Var::Slog.min());
    // `chain_depth` is our spelling of the reference's probe count: it walks the bucket head plus
    // `chain_depth` older entries, so `1 << searchLog` probes in total.
    let chain_depth = ((1u32 << search_log) - 1).min(u32::from(u8::MAX)) as u8;

    let target_length = params.get(Var::Tlen).unwrap_or(Var::Tlen.min());
    if target_length != 0 {
        notes.push(format!(
            "tlen={target_length} is carried but not read: only the optimal parser and the \
             reference's fast-loop step use it, and neither is here"
        ));
    }

    let strategy = strategy_from_number(params.get(Var::Strat).unwrap_or(Var::Strat.min()))?;

    Ok(Translated {
        parameters: CompressionParameters {
            window_blocks: blocks,
            min_match: params.get(Var::Mml).unwrap_or(Var::Mml.min()) as usize,
            chain_depth,
            strategy,
            hash_log: params.get(Var::Hlog),
            chain_log: params.get(Var::Clog),
            search_log: Some(search_log),
            target_length: Some(target_length),
            // Both derived, not searched: `wlog` is the row's own window and the reference picks
            // the match finder from it (`windowLog > 14` gets the row finder), exactly as
            // `ZSTD_resolveRowMatchFinderMode` does.
            window_log,
            row_finder: strategy.supports_row_finder() && window_log > 14,
            row_finder_locked: false,
            block_splitter: strategy.uses_opt_parser() && window_log >= 17,
        },
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Params;

    #[test]
    fn the_reference_row_translates_to_what_it_says() {
        let params = Params::parse_spec("w16c15h16s2l5t0S2").unwrap();
        let translated = translate(&params).unwrap();
        assert_eq!(translated.parameters.min_match, 5);
        assert_eq!(translated.parameters.chain_depth, 3);
        assert_eq!(translated.parameters.search_log, Some(2));
        assert_eq!(translated.parameters.hash_log, Some(16));
        assert_eq!(translated.parameters.chain_log, Some(15));
        assert!(matches!(translated.parameters.strategy, Strategy::DFast));
    }

    /// The window is 128 KiB blocks, so the reference's 10-16 have no exact equivalent and the
    /// note has to say which value was used instead.
    #[test]
    fn a_small_window_is_reported_as_quantised() {
        let params = Params::parse_spec("w12").unwrap();
        let translated = translate(&params).unwrap();
        assert_eq!(translated.parameters.window_blocks, 1);
        assert_eq!(effective_window_log(1), 17);
        assert!(
            translated
                .notes
                .iter()
                .any(|n| n.contains("wlog=12") && n.contains("17")),
            "{:?}",
            translated.notes
        );
    }

    #[test]
    fn a_large_window_is_capped_at_what_the_parameter_table_can_name() {
        use ruzstd::encoding::MAX_WINDOW_BLOCKS;

        let params = Params::parse_spec("w31").unwrap();
        let translated = translate(&params).unwrap();
        // 16 blocks of 128 KiB is `windowLog` 21, where the reference's rows stop. The matcher
        // itself can keep `MAX_WINDOW_BLOCKS` (1024, `windowLog` 27) but only `--long` asks for
        // that, and it does not go through this translation - so 16 is the number to pin here.
        assert_eq!(translated.parameters.window_blocks, 16);
        assert_eq!(
            effective_window_log(translated.parameters.window_blocks),
            21
        );
        assert!(MAX_WINDOW_BLOCKS >= translated.parameters.window_blocks);
    }

    #[test]
    fn the_missing_strategies_are_named() {
        let error = strategy_from_number(7).unwrap_err();
        assert!(error.contains("ZSTD_btopt"), "{error}");
        assert!(error.contains("not implemented"), "{error}");
    }

    /// `redundantParams`: a window wider than the data, a chain longer than the window, a hash
    /// table wider than the window plus one - each refused before it is measured.
    #[test]
    fn a_window_wider_than_the_input_is_redundant() {
        // 4 KB of data needs one 128 KiB block; two blocks have nothing extra to point at.
        let one = Params::parse_spec("w17").unwrap();
        let two = Params::parse_spec("w18").unwrap();
        assert!(!super::redundant(&one, 4068, None));
        assert!(super::redundant(&two, 4068, None));
        // The same 18 is fine for a 200 KB block set.
        assert!(!super::redundant(&two, 200_000, None));
    }

    #[test]
    fn a_chain_or_hash_table_wider_than_the_window_is_redundant() {
        let ok = Params::parse_spec("w17c16h17l5S2").unwrap();
        assert!(!super::redundant(&ok, 200_000, None));
        let chain_too_long = Params::parse_spec("w17c20h17l5S2").unwrap();
        assert!(super::redundant(&chain_too_long, 200_000, None));
        let hash_too_wide = Params::parse_spec("w17c16h20l5S2").unwrap();
        assert!(super::redundant(&hash_too_wide, 200_000, None));
    }

    /// A parameter the chosen strategy does not read cannot make a set redundant: a `lazy2` set
    /// with a chain log beyond the window measures exactly like one without it.
    #[test]
    fn the_bounds_only_apply_to_parameters_the_strategy_reads() {
        let lazy = Params::parse_spec("w17c25h25l5S5").unwrap();
        assert!(!super::redundant(&lazy, 200_000, None));
        let dfast = Params::parse_spec("w17c25h25l5S2").unwrap();
        assert!(super::redundant(&dfast, 200_000, None));
    }

    #[test]
    fn a_memory_limit_makes_a_set_redundant_rather_than_infeasible() {
        let params = Params::parse_spec("w18h17l5S1").unwrap();
        let needed = estimate_memory(&translate(&params).unwrap().parameters);
        assert!(!super::redundant(&params, 200_000, Some(needed)));
        assert!(super::redundant(&params, 200_000, Some(needed - 1)));
    }

    #[test]
    fn an_unread_target_length_is_called_out() {
        let params = Params::parse_spec("t32").unwrap();
        let translated = translate(&params).unwrap();
        assert!(
            translated.notes.iter().any(|n| n.contains("tlen=32")),
            "{:?}",
            translated.notes
        );
    }
}
