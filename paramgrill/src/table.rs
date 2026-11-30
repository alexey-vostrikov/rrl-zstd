//! Building the level table - the tool that produces `ZSTD_defaultCParameters` upstream.
//!
//! This is `BMK_init_level_constraints` + `BMK_generate_cLevelTable` + `BMK_seed` from
//! `paramgrill.c`: measure a large number of configurations, then hand each one to the highest level
//! whose speed and memory constraints it satisfies, keeping a better one only when it is small
//! enough to be worth it.
//!
//! Two things about the port are decisions rather than typing:
//!
//! * **Levels stop at 9.** `parameters.rs` has default rows for 1..=9 and panics outside them, and
//!   the optimal parsers that levels 10+ are built from do not exist here. Rows 10..22 are
//!   therefore not printed at all - see [`Table::rows`] - instead of being printed from someone
//!   else's numbers.
//! * **The table depends on measured speed.** That is not a defect of the port: distributing
//!   configurations across levels *by speed* is what a level table is. It does mean the table can
//!   differ between machines and, on a loaded one, between runs - which is why every row carries the
//!   speeds it was assigned on, and why the search is bounded by a stated number of seconds rather
//!   than by "until it converges".

use std::time::{Duration, Instant};

use ruzstd::encoding::{CompressionLevel, CompressionParameters};

use crate::bench::Measured;
use crate::memo::{Key, Memo};
use crate::optimizer::estimate_memory;
use crate::params::{Params, Rng, Var};
use crate::params_map;
use crate::report::Entry;

/// The levels this build can build a table over.
///
/// `parameters.rs` resolves the whole axis (-999..=22), so this is not a limit of the parameters.
/// It is a limit of the *encoder*: rows from 16 up name `btopt`/`btultra`/`btultra2`, which the
/// matcher refuses. Everything up to 15 runs, including `btlazy2` over a window of many blocks -
/// which it did not until `6e0848a` gave the tree the whole window (ZSTD-1.26.11).
pub const LEVELS: u8 = 15;

/// `NB_LEVELS_TRACKED` in the reference: levels 10..22 exist there and are reported as uncovered.
pub const REFERENCE_LEVELS: u8 = 22;

/// `g_maxNbVariations`: how many variations one turn of `playAround` gets.
const MAX_VARIATIONS: u32 = 64;

/// One level's wall - `level_constraints_t`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelConstraint {
    /// `cSpeed_min`, in bytes per second.
    pub c_speed_min: u64,
    /// `dSpeed_min`, in bytes per second.
    pub d_speed_min: u64,
    /// `windowLog_max`: a configuration with a wider window may not claim this level.
    pub window_log_max: u32,
    /// `strategy_max`: likewise for the strategy number.
    pub strategy_max: u32,
}

/// `BMK_init_level_constraints`: the speed ladder, and the two ceilings per level.
///
/// Level 1 gets the caller's speed and is pinned to `fast` with a 512 KiB window (the reference's
/// `windowLog_max = 19`), because level 1 must stay cheap in memory as well as fast. Every level
/// above it may be 49/64 of the previous one's speed - a 23 % step, which is the reference's
/// ladder and not something to tune here.
pub fn constraints(
    level1_bytes_per_sec: u64,
) -> [LevelConstraint; (REFERENCE_LEVELS + 1) as usize] {
    let mut out = [LevelConstraint {
        c_speed_min: 0,
        d_speed_min: 0,
        window_log_max: 0,
        strategy_max: 0,
    }; (REFERENCE_LEVELS + 1) as usize];
    out[1] = LevelConstraint {
        c_speed_min: level1_bytes_per_sec,
        d_speed_min: 0,
        window_log_max: 19,
        strategy_max: 1,
    };
    let mut level = 2u8;
    while level <= REFERENCE_LEVELS {
        let previous = out[(level - 1) as usize];
        out[level as usize] = LevelConstraint {
            c_speed_min: previous.c_speed_min * 49 / 64,
            d_speed_min: 0,
            // `only --ultra levels >= 20 can use windowlog > 23`.
            window_log_max: if level < 20 { 23 } else { u32::from(level) + 5 },
            strategy_max: 9,
        };
        level += 1;
    }
    out
}

/// One level's winner: the configuration and what it measured.
#[derive(Clone, Debug)]
pub struct Row {
    pub params: Params,
    pub measured: Measured,
}

/// The table under construction - `winnerInfo_t winners[]`.
pub struct Table {
    rows: Vec<Option<Row>>,
    /// `srcSize`, for the ratio column.
    src_size: u64,
    /// The levels this table covers, `1..=LEVELS`.
    levels: u8,
    /// How many configurations the search measured to get here.
    pub benchmarks: u64,
    /// How many level assignments were made, counting replacements.
    pub improvements: u64,
}

impl Table {
    pub fn new(levels: u8, src_size: u64) -> Self {
        Self {
            rows: vec![None; (levels + 1) as usize],
            src_size,
            levels,
            benchmarks: 0,
            improvements: 0,
        }
    }

    /// `BMK_seed`: offer one measurement to every level it could belong to.
    ///
    /// Returns the levels whose winner changed. "Changed" is what decides whether the search
    /// recurses, so it is reported rather than inferred from the printed output.
    pub fn offer(
        &mut self,
        params: &Params,
        measured: &Measured,
        constraints: &[LevelConstraint],
    ) -> Vec<u8> {
        let mut improved = Vec::new();
        let window_log = params
            .get(Var::Wlog)
            .unwrap_or_else(|| Var::Wlog.min())
            .min(31);
        let strategy = params.get(Var::Strat).unwrap_or(1);
        let parameters = match params_map::translate(params) {
            Ok(translated) => translated.parameters,
            Err(_) => return improved,
        };

        for level in 1..=self.levels {
            let constraint = constraints[level as usize];
            if measured.c_speed < constraint.c_speed_min {
                continue;
            }
            if measured.d_speed < constraint.d_speed_min {
                continue;
            }
            if window_log > constraint.window_log_max {
                continue;
            }
            if strategy > constraint.strategy_max {
                continue;
            }

            let Some(current) = &self.rows[level as usize] else {
                // `first solution for this cLevel`.
                self.rows[level as usize] = Some(Row {
                    params: *params,
                    measured: *measured,
                });
                improved.push(level);
                continue;
            };

            // "Good enough": within 2/level percent of the winner's size. Below that the extra
            // bytes are not worth a smaller table or a faster decode, and the reference refuses to
            // trade size for anything else at all.
            let allowance = 1.0 + 0.02 / f64::from(level);
            if (measured.c_size as f64) > (current.measured.c_size as f64) * allowance {
                continue;
            }

            if !worth_it(
                level,
                params,
                measured,
                &current.params,
                &current.measured,
                &parameters,
                self.src_size,
            ) {
                continue;
            }

            self.rows[level as usize] = Some(Row {
                params: *params,
                measured: *measured,
            });
            improved.push(level);
        }
        improved
    }

    pub fn is_empty(&self) -> bool {
        self.rows.iter().all(Option::is_none)
    }

    /// The rows, as the reference's `BMK_print_cLevelTable` writes them.
    ///
    /// Level 0 is printed and never filled: the reference's own level 0 has `strategy_max = 0`, so
    /// no real configuration can claim it, and it prints as the unset row. Keeping it keeps the row
    /// count and the shape a reader expects.
    pub fn rows(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.rows.len());
        for level in 0..self.rows.len() {
            match &self.rows[level] {
                Some(row) => out.push(
                    Entry {
                        level: Some(level as u8),
                        params: row.params,
                        ratio: row.measured.ratio(self.src_size),
                        compress_mbps: row.measured.c_speed_mbps(),
                        decompress_mbps: row.measured.d_speed_mbps(),
                    }
                    .level_line(),
                ),
                // An unfilled level is the reference's zeroed winner, not a set of minimums: level 0
                // is "no compression" and can never be claimed, so its row is all zeros and `(none)`.
                None => out.push(Entry::empty_level_line(level as u8)),
            }
        }
        out
    }

    /// The rows a caller can act on, `(level, params, measured)`.
    pub fn filled(&self) -> Vec<(u8, Params, Measured)> {
        (1..=self.levels)
            .filter_map(|level| {
                self.rows[level as usize]
                    .as_ref()
                    .map(|row| (level, row.params, row.measured))
            })
            .collect()
    }
}

/// The secondary statistics of `BMK_seed`: is the smaller or faster candidate worth the trade?
///
/// The reference weighs four quantities against the winner, each scaled by the level and by the
/// logarithm of the ratio gained. The weights say what a level cares about: decompression memory
/// least (40 + 9 per level), compression memory (50 + 13), compression speed (30 + 10), decode speed
/// (20 + 2). A candidate that scores below the winner on any of the four is refused - the winner
/// already produces a frame at least as small, and the candidate costs more somewhere else.
///
/// Our compression-memory number is this crate's estimate, not `ZSTD_estimateCCtxSize_usingCParams`;
/// the weights are dimensionless, so the substitution moves which candidates are refused on memory
/// but not the shape of the rule.
#[allow(clippy::too_many_arguments)]
fn worth_it(
    level: u8,
    params: &Params,
    measured: &Measured,
    winner_params: &Params,
    winner: &Measured,
    parameters: &CompressionParameters,
    src_size: u64,
) -> bool {
    let level = f64::from(level);
    let candidate_ratio = measured.ratio(src_size);
    let winner_ratio = winner.ratio(src_size);
    if candidate_ratio <= 0.0 || winner_ratio <= 0.0 {
        return false;
    }
    // `log()` in the reference is the natural logarithm.
    let candidate_note = candidate_ratio.ln();
    let winner_note = winner_ratio.ln();

    let candidate_window = 1u64 << params.get(Var::Wlog).unwrap_or(Var::Wlog.min()).min(31);
    let winner_window = 1u64
        << winner_params
            .get(Var::Wlog)
            .unwrap_or(Var::Wlog.min())
            .min(31);

    let candidate_d_mem = (candidate_window + 16 * 1024) as f64;
    let winner_d_mem = (winner_window + 16 * 1024) as f64;

    let winner_parameters = params_map::translate(winner_params)
        .map(|translated| translated.parameters)
        .unwrap_or(*parameters);
    let candidate_c_mem = (candidate_window + estimate_memory(parameters)) as f64;
    let winner_c_mem = (winner_window + estimate_memory(&winner_parameters)) as f64;

    let candidate_d_mem_note = candidate_note * (40.0 + 9.0 * level) - candidate_d_mem.ln();
    let winner_d_mem_note = winner_note * (40.0 + 9.0 * level) - winner_d_mem.ln();
    if candidate_d_mem_note < winner_d_mem_note {
        return false;
    }

    let candidate_c_mem_note = candidate_note * (50.0 + 13.0 * level) - candidate_c_mem.ln();
    let winner_c_mem_note = winner_note * (50.0 + 13.0 * level) - winner_c_mem.ln();
    if candidate_c_mem_note < winner_c_mem_note {
        return false;
    }

    let candidate_c_speed_note =
        candidate_note * (30.0 + 10.0 * level) + (measured.c_speed.max(1) as f64).ln();
    let winner_c_speed_note =
        winner_note * (30.0 + 10.0 * level) + (winner.c_speed.max(1) as f64).ln();
    if candidate_c_speed_note < winner_c_speed_note {
        return false;
    }

    let candidate_d_speed_note =
        candidate_note * (20.0 + 2.0 * level) + (measured.d_speed.max(1) as f64).ln();
    let winner_d_speed_note =
        winner_note * (20.0 + 2.0 * level) + (winner.d_speed.max(1) as f64).ln();
    candidate_d_speed_note >= winner_d_speed_note
}

/// The search that fills the table, bounded by wall-clock time.
///
/// Not a transcription of `BMK_selectRandomStart`/`playAround` but the same shape: pick a level at
/// random, start from its winner (or from a random configuration when it has none), vary four
/// parameters at a time, offer each variation to the table, and recurse from whatever improved
/// something. Two differences, both stated: the memo table makes "already tested" exact instead of
/// probabilistic, and the whole run is bounded by one deadline rather than one per call.
pub struct Builder<'a> {
    table: Table,
    constraints: Vec<LevelConstraint>,
    rng: Rng,
    memo: Memo,
    deadline: Instant,
    max_block_len: u64,
    bench: &'a mut dyn FnMut(&Params) -> Result<Measured, String>,
    pub benchmarks: u64,
    pub improvements: u64,
    /// Set when the deadline cut the search short, which every caller has to report.
    pub truncated: bool,
}

impl<'a> Builder<'a> {
    pub fn new(
        levels: u8,
        src_size: u64,
        max_block_len: u64,
        constraints: Vec<LevelConstraint>,
        seconds: f64,
        bench: &'a mut dyn FnMut(&Params) -> Result<Measured, String>,
    ) -> Self {
        Self {
            table: Table::new(levels, src_size),
            constraints,
            rng: Rng::new(0x0001_e5e1),
            memo: Memo::new(None),
            deadline: Instant::now() + Duration::from_secs_f64(seconds.max(0.0)),
            max_block_len,
            bench,
            benchmarks: 0,
            improvements: 0,
            truncated: false,
        }
    }

    /// `BMK_seed`'s caller: measure, then offer. Unmeasurable or redundant sets are dropped
    /// silently - they are not configurations, and the reference's `benchMemo` skips them the same
    /// way - but a set that fails to *encode* is an error and stops the run.
    fn try_one(&mut self, params: &Params) -> Result<bool, String> {
        let params = &params_map::effective(&params.sanitized());
        if !params.valid() {
            return Ok(false);
        }
        if params_map::redundant(params, self.max_block_len, None) {
            return Ok(false);
        }
        let translated = params_map::translate(params)?;
        let key = Key::of(&translated.parameters);
        if self.memo.get(&key).is_some() {
            return Ok(false);
        }
        let measured = (self.bench)(params)?;
        self.benchmarks += 1;
        self.memo.set(key, 1);
        let improved = self.table.offer(params, &measured, &self.constraints);
        if !improved.is_empty() {
            self.improvements += improved.len() as u64;
            return Ok(true);
        }
        Ok(false)
    }

    /// `playAround`: random variations from `centre`, recursing on improvement.
    fn play_around(&mut self, centre: Params, depth: u32) -> Result<(), String> {
        if depth > MAX_VARIATIONS || Instant::now() >= self.deadline {
            return Ok(());
        }
        let mut variations = 0u32;
        while variations < MAX_VARIATIONS {
            variations += 1;
            if Instant::now() >= self.deadline {
                self.truncated = true;
                return Ok(());
            }
            let mut candidate = params_map::effective(&centre.with_minimums());
            for _ in 0..4 {
                let var = Var::ALL[(self.rng.next_below(Var::ALL.len() as u32)) as usize];
                let direction = if self.rng.next_below(2) == 0 { -1 } else { 1 };
                candidate = candidate.varied_once(var, direction);
            }
            candidate = params_map::effective(&candidate.sanitized());
            if !candidate.valid() {
                continue;
            }
            if self.try_one(&candidate)? {
                self.play_around(candidate, depth + 1)?;
            }
        }
        Ok(())
    }

    /// `BMK_generate_cLevelTable`: seed from the levels, then search until the deadline.
    pub fn run(mut self, seeds: Vec<Params>) -> Result<Table, String> {
        for params in &seeds {
            self.try_one(params)?;
        }
        if self.table.is_empty() {
            return Err(
                "no seed produced a configuration that satisfies even one level; the level-1 speed \
                 floor is above anything measured"
                    .to_string(),
            );
        }
        while Instant::now() < self.deadline {
            let id = self.rng.next_below(u32::from(self.table.levels) + 1) as usize;
            let start = match self.table.rows.get(id).and_then(Option::as_ref) {
                Some(row) if id != 0 => row.params,
                // `id == 0` or no winner yet: a random configuration.
                _ => {
                    let mut params = Params::new();
                    for var in Var::ALL {
                        params.set(var, var.value_at(self.rng.next_below(var.range())));
                    }
                    params.set(Var::Strat, 1 + self.rng.next_below(STRATEGY_MAX_LOCAL));
                    params_map::effective(&params.sanitized())
                }
            };
            self.play_around(start, 0)?;
        }
        self.truncated = true;
        self.table.benchmarks = self.benchmarks;
        self.table.improvements = self.improvements;
        Ok(self.table)
    }
}

/// Highest strategy this crate has - kept local so the search never wanders into a missing one.
const STRATEGY_MAX_LOCAL: u32 = 6;

/// The heading, exactly as `BMK_print_cLevelTable` writes it.
pub fn heading() -> Vec<String> {
    vec![
        " /* Proposed configurations : */ ".to_string(),
        "   /* W,  C,  H,  S,  L,  T, strat */ ".to_string(),
    ]
}

/// What the reference prints and we do not, said once, in a form no parser will mistake for a row.
pub fn uncovered_note() -> String {
    format!(
        "/* levels 10..{REFERENCE_LEVELS} are not generated: this build has default rows for 1..={LEVELS} \
         and no btopt/btultra/btultra2, which is what those levels are built from */"
    )
}

/// A level's default row, resolved for the source size - the seed a table starts from.
pub fn seed_params(level: i32, src_size: u64) -> Params {
    let numeric = CompressionLevel::numeric(level);
    let parameters = CompressionParameters::for_size(numeric, Some(src_size));
    let mut params = Params::new();
    params.set(
        Var::Wlog,
        params_map::effective_window_log(parameters.window_blocks),
    );
    if let Some(chain_log) = parameters.chain_log {
        params.set(Var::Clog, chain_log);
    }
    if let Some(hash_log) = parameters.hash_log {
        params.set(Var::Hlog, hash_log);
    }
    if let Some(search_log) = parameters.search_log {
        params.set(Var::Slog, search_log);
    }
    params.set(Var::Mml, parameters.min_match as u32);
    if let Some(target_length) = parameters.target_length {
        params.set(Var::Tlen, target_length);
    }
    params.set(Var::Strat, strategy_number(parameters.strategy));
    params
}

/// The reference's `ZSTD_strategy` number for one of this crate's strategies.
fn strategy_number(strategy: ruzstd::encoding::Strategy) -> u32 {
    match strategy {
        ruzstd::encoding::Strategy::Fast => 1,
        ruzstd::encoding::Strategy::DFast => 2,
        ruzstd::encoding::Strategy::Greedy => 3,
        ruzstd::encoding::Strategy::Lazy { depth: 1 } => 4,
        ruzstd::encoding::Strategy::Lazy { .. } => 5,
        ruzstd::encoding::Strategy::BtLazy2 => 6,
        ruzstd::encoding::Strategy::BtOpt => 7,
        ruzstd::encoding::Strategy::BtUltra => 8,
        ruzstd::encoding::Strategy::BtUltra2 => 9,
        ruzstd::encoding::Strategy::None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speeds(c_speed: u64, d_speed: u64) -> Measured {
        Measured {
            c_size: 1000,
            c_speed,
            d_speed,
        }
    }

    /// The ladder is the reference's: level 1 takes the caller's speed and is pinned to `fast`, and
    /// each level above it is 49/64 of the one below.
    #[test]
    fn the_speed_ladder_is_the_references() {
        let ladder = constraints(1_000_000);
        assert_eq!(ladder[1].c_speed_min, 1_000_000);
        assert_eq!(ladder[1].strategy_max, 1);
        assert_eq!(ladder[1].window_log_max, 19);
        assert_eq!(ladder[2].c_speed_min, 1_000_000 * 49 / 64);
        assert_eq!(ladder[3].c_speed_min, ladder[2].c_speed_min * 49 / 64);
        assert_eq!(ladder[22].strategy_max, 9);
        assert_eq!(ladder[19].window_log_max, 23);
        // `only --ultra levels >= 20 can use windowlog > 23`.
        assert_eq!(ladder[20].window_log_max, 25);
    }

    /// A configuration slower than a level's floor may not claim it, and the level below still can.
    #[test]
    fn a_slow_configuration_only_reaches_the_deep_levels() {
        let ladder = constraints(1_000_000);
        let mut table = Table::new(LEVELS, 65_520);
        let params = Params::parse_spec("w17c6h6s1l5S1").unwrap();
        // 200 kB/s against a ladder that starts at 1 MB/s and drops by 49/64 per level. The
        // expectation is derived from the ladder rather than written down: the number of levels
        // moved from 9 to 15, and a hard-coded answer would have to move with it without saying
        // why, or go stale in a way no compiler would catch.
        let measured = speeds(200_000, 0);
        let expected: Vec<u8> = (1..=LEVELS)
            .filter(|level| ladder[*level as usize].c_speed_min <= 200_000)
            .collect();
        assert!(
            expected.len() < LEVELS as usize,
            "the case only means something if some levels are out of reach"
        );
        let improved = table.offer(&params, &measured, &ladder);
        assert_eq!(expected, improved);
    }

    /// The 2/level percent band: a bigger frame is refused, a smaller one is taken.
    #[test]
    fn the_size_band_decides_whether_a_candidate_is_worth_measuring() {
        let ladder = constraints(1);
        let params = Params::parse_spec("w17c6h6s1l5S1").unwrap();
        let mut table = Table::new(LEVELS, 65_520);
        assert_eq!(
            table
                .offer(&params, &speeds(10_000_000, 10_000_000), &ladder)
                .len(),
            LEVELS as usize
        );

        // 3 % bigger at level 1 (band is 2 %) - refused everywhere.
        let bigger = Measured {
            c_size: 1030,
            ..speeds(9_000_000, 9_000_000)
        };
        assert!(table.offer(&params, &bigger, &ladder).is_empty());

        // 3 % smaller at the same speeds cannot lose on any of the four notes: the ratio is better
        // and nothing else changed, so every level takes it.
        let smaller = Measured {
            c_size: 970,
            ..speeds(9_000_000, 9_000_000)
        };
        assert_eq!(
            table.offer(&params, &smaller, &ladder).len(),
            LEVELS as usize
        );
    }

    /// Level 0 is never claimed and prints as the reference's zeroed row.
    #[test]
    fn level_zero_prints_the_reference_row() {
        let table = Table::new(LEVELS, 65_520);
        let rows = table.rows();
        assert_eq!(
            rows[0],
            "   {  0,  0,  0,  0,  0,  0,(none)        },   /* level  0:  R=0.000 at   0.0 MB/s -   0.0 MB/s */"
        );
        assert_eq!(rows.len(), LEVELS as usize + 1);
    }

    /// A table row is parseable by the same parser that reads the reference's output.
    #[test]
    fn a_filled_row_reads_back() {
        let mut table = Table::new(LEVELS, 65_520);
        let ladder = constraints(1);
        let params = Params::parse_spec("w17c6h6s1l5S1").unwrap();
        table.offer(&params, &speeds(10_000_000, 10_000_000), &ladder);
        let row = &table.rows()[1];
        let parsed = Entry::parse(row).unwrap();
        assert_eq!(parsed.level, Some(1));
        assert_eq!(parsed.params.get(Var::Wlog), Some(17));
        assert_eq!(parsed.level_line(), *row);
    }
}
