//! From the reference's parameter numbers to this crate's [`CompressionParameters`].
//!
//! The translation is where honesty has to be mechanical rather than remembered: three of the
//! reference's numbers have no exact equivalent here (the window is quantised to 128 KiB blocks,
//! `targetLength` is carried but not read, and `btopt`/`btultra`/`btultra2` do not exist), so
//! every translation returns the notes it had to make. A caller prints them; nothing is silently
//! rounded.

use ruzstd::encoding::{CompressionParameters, Strategy, MAX_WINDOW_BLOCKS};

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

/// Blocks needed for a `windowLog`, clamped to what the matcher keeps.
fn blocks_for_window_log(window_log: u32) -> usize {
    if window_log <= 17 {
        return 1;
    }
    let blocks = 1usize << (window_log - 17).min(4);
    blocks.min(MAX_WINDOW_BLOCKS)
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
    fn a_large_window_is_capped_at_what_the_matcher_keeps() {
        let params = Params::parse_spec("w31").unwrap();
        let translated = translate(&params).unwrap();
        assert_eq!(translated.parameters.window_blocks, MAX_WINDOW_BLOCKS);
        assert_eq!(effective_window_log(MAX_WINDOW_BLOCKS), 21);
    }

    #[test]
    fn the_missing_strategies_are_named() {
        let error = strategy_from_number(7).unwrap_err();
        assert!(error.contains("ZSTD_btopt"), "{error}");
        assert!(error.contains("not implemented"), "{error}");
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
