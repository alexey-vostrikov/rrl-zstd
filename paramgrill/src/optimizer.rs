//! The search: `climbOnce`, `optimizeFixedStrategy`, and the scoring they share, from
//! `paramgrill.c`.
//!
//! The shape of the reference's search is kept because the shape is the useful part: hill-climb one
//! step at a time from a level's parameters, then try larger jumps, then restart from random points
//! inside the same strategy, keeping whatever beats the incumbent.
//!
//! What is not kept, and is said out loud:
//!
//! * **The space is ours.** Six strategies, not nine, and only the parameters that move our frames
//!   ([`Params::affects_output`]). A search that varies `hashLog` on a `lazy2` template would spend
//!   nine tenths of its budget on duplicates.
//! * **The random generator is ours** ([`crate::params::Rng`]), so a run is reproducible but its
//!   trace is not the reference's.
//! * **Memory is estimated from what this crate allocates**, not from
//!   `ZSTD_estimateCStreamSize_usingCParams`.
//! * **The winners list is not kept.** In the reference, `insertWinner` feeds the level table; here
//!   there is no level table yet (`ZSTD-3.5`), and a list nothing reads would be a claim without a
//!   reader.

use crate::bench::Measured;
use crate::memo::{Key, Memo};
use crate::params::{Params, Rng, Var, STRATEGY_MAX};
use crate::params_map;

/// Where a measurement sits relative to the target.
#[derive(Clone, Copy, Debug)]
pub struct Constraint {
    /// Bytes per second; `0` means unconstrained, as in the reference.
    pub c_speed: u64,
    pub d_speed: u64,
    /// Bytes; `None` means unconstrained.
    pub c_mem: Option<u64>,
    /// How far the level's own numbers may be relaxed, in percent - `strict`.
    pub strictness: Option<u32>,
    /// How many failed restarts a fixed strategy gets - `maxTries`.
    pub max_tries: u32,
    /// `memoLimitLog`.
    pub memo_log: Option<u32>,
    /// `level=`: optimise *for* a level, improving on its own result.
    pub level: Option<u8>,
    /// `speedForRatio`: how much a ratio gain is worth against a speed gain.
    pub ratio_multiplier: f64,
}

impl Default for Constraint {
    fn default() -> Self {
        Self {
            c_speed: 0,
            d_speed: 0,
            c_mem: None,
            strictness: None,
            max_tries: 5,
            memo_log: None,
            level: None,
            ratio_multiplier: 5.0,
        }
    }
}

impl Constraint {
    /// The reference's default: 100 % in level mode, 90 % otherwise.
    pub fn effective_strictness(&self) -> u32 {
        self.strictness
            .unwrap_or(if self.level.is_some() { 100 } else { 90 })
    }

    /// `relaxTarget`: drop the memory limit and scale the speeds by the strictness.
    pub fn relaxed(&self) -> Self {
        let strictness = self.effective_strictness() as u64;
        let mut out = *self;
        out.c_mem = None;
        out.c_speed = self.c_speed * strictness / 100;
        out.d_speed = self.d_speed * strictness / 100;
        out
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.c_speed != 0 {
            parts.push(format!("cSpeed={}", self.c_speed));
        }
        if self.d_speed != 0 {
            parts.push(format!("dSpeed={}", self.d_speed));
        }
        if let Some(mem) = self.c_mem {
            parts.push(format!("cMem={mem}"));
        }
        if let Some(level) = self.level {
            parts.push(format!("level={level}"));
        }
        parts.push(format!("tries={}", self.max_tries));
        if let Some(log) = self.memo_log {
            parts.push(format!("memLog={log}"));
        }
        parts.join(", ")
    }
}

pub use crate::params_map::estimate_memory;

/// Whether a measurement satisfies every constraint - `feasible`.
fn feasible(
    result: &Measured,
    memory: u64,
    target: &Constraint,
    level_target: Option<&Measured>,
) -> bool {
    if result.c_speed < target.c_speed || result.d_speed < target.d_speed {
        return false;
    }
    if let Some(limit) = target.c_mem {
        if memory > limit {
            return false;
        }
    }
    match (target.level, level_target) {
        (Some(_), Some(level)) => result.c_size <= level.c_size,
        _ => true,
    }
}

/// `resultScore`: a linear reward for each satisfied constraint, plus a logarithmic bonus for
/// exceeding it, plus a linear term for the ratio. The constants are the reference's.
fn result_score(result: &Measured, src_size: u64, target: &Constraint) -> f64 {
    let (r1, r2, rtr) = (1.0, 0.1, 0.5);
    let mut cs = 0.0;
    let mut ds = 0.0;
    if target.c_speed != 0 {
        cs = result.c_speed as f64 / target.c_speed as f64;
    }
    if target.d_speed != 0 {
        ds = result.d_speed as f64 / target.d_speed as f64;
    }
    let rt = src_size as f64 / result.c_size as f64;
    (cs.min(1.0) + ds.min(1.0)) * r1 + rt * rtr + (cs.max(1.0).ln() + ds.max(1.0).ln()) * r2
}

/// `resultDistLvl`: how far a result beats the level's own, weighted by the ratio multiplier.
fn result_dist_lvl(result: &Measured, level: &Measured, ratio_multiplier: f64) -> f64 {
    let cspeed_gain = result.c_speed as f64 / level.c_speed as f64 - 1.0;
    let ratio_gain = level.c_size as f64 / result.c_size as f64 - 1.0;
    if ratio_gain < 0.0 || cspeed_gain < 0.0 {
        return 0.0;
    }
    ratio_gain * ratio_multiplier + cspeed_gain
}

/// True when `candidate` is strictly better than `incumbent` - `compareResultLT`.
fn better(
    incumbent: &Measured,
    incumbent_memory: u64,
    candidate: &Measured,
    candidate_memory: u64,
    target: &Constraint,
    level_target: Option<&Measured>,
    src_size: u64,
) -> bool {
    let incumbent_feasible = feasible(incumbent, incumbent_memory, target, level_target);
    let candidate_feasible = feasible(candidate, candidate_memory, target, level_target);
    if incumbent_feasible && candidate_feasible {
        if let (Some(_), Some(level)) = (target.level, level_target) {
            return result_dist_lvl(incumbent, level, target.ratio_multiplier)
                < result_dist_lvl(candidate, level, target.ratio_multiplier);
        }
        // Smaller wins, and equal is not an improvement.
        //
        // The reference breaks the tie by speed - faster compression, then faster decompression -
        // and that makes its winner depend on the machine: two runs of this search over the same
        // seeds picked different sets here, both at R=29.809, because 747 and 787 MB/s are the same
        // set measured twice. `ZSTD-3.4` requires a reproducible winner, and a measured speed is not
        // comparable at that resolution. So a tie keeps the incumbent, which makes the search a
        // function of its seeds and its generator alone; the speeds are still printed.
        return incumbent.c_size > candidate.c_size;
    }
    candidate_feasible
        || (!incumbent_feasible
            && result_score(incumbent, src_size, target)
                < result_score(candidate, src_size, target))
}

/// One measured candidate, kept with the parameters that produced it.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub params: Params,
    pub measured: Measured,
    pub memory: u64,
}

impl Candidate {
    fn empty(params: Params) -> Self {
        Self {
            params,
            measured: Measured {
                c_size: u64::MAX,
                c_speed: 0,
                d_speed: 0,
            },
            memory: u64::MAX,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.measured.c_size == u64::MAX
    }
}

/// The search itself: how many candidates were measured, and whether it ran out of time.
pub struct Optimizer<'a> {
    target: Constraint,
    level_target: Option<Measured>,
    src_size: u64,
    rng: Rng,
    memo: Memo,
    /// The longest block the job compresses; a window wider than this has nothing to point at.
    max_block_len: u64,
    /// What the search may move: everything the caller did not fix with `-S`.
    ///
    /// The reference takes this from `variableParams(paramTarget)` - the mask - and not from the
    /// starting point, and the difference is not academic: a seed that names every number has no
    /// free parameter if the set is read off the seed, so the climb tests nothing and returns the
    /// seed. Taking it from the mask is what makes `--optimize` a search.
    vary: Vec<Var>,
    bench: &'a mut dyn FnMut(&Params) -> Result<Measured, String>,
    /// How many parameter sets were measured. Printed, because the acceptance for `maxTries` and
    /// `memoLimitLog` is that they change this number.
    pub benchmarks: u64,
}

/// One step of the search: what was measured and whether it beat the incumbent.
struct Memoised {
    candidate: Candidate,
    verdict: Verdict,
}

#[derive(PartialEq, Eq)]
enum Verdict {
    Better,
    Worse,
    Skipped,
}

impl<'a> Optimizer<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        target: Constraint,
        level_target: Option<Measured>,
        src_size: u64,
        max_block_len: u64,
        vary: Vec<Var>,
        rng: Rng,
        bench: &'a mut dyn FnMut(&Params) -> Result<Measured, String>,
    ) -> Self {
        let memo = Memo::new(target.memo_log);
        Self {
            target,
            level_target,
            src_size,
            rng,
            memo,
            max_block_len,
            vary,
            bench,
            benchmarks: 0,
        }
    }

    /// The parameters this strategy can move, out of the ones the caller left free.
    fn variables_for(&self, params: &Params) -> Vec<Var> {
        let strategy = params.get(Var::Strat).unwrap_or(1);
        self.vary
            .iter()
            .copied()
            .filter(|var| Params::affects_output(*var, strategy))
            .collect()
    }

    pub fn memo_stats(&self) -> (u64, u64, usize) {
        (self.memo.hits, self.memo.stores, self.memo.len())
    }

    /// `benchMemo`: skip what the memo already rejected, measure the rest, remember the bad ones.
    fn bench_memo(&mut self, params: &Params, incumbent: &Candidate) -> Result<Memoised, String> {
        // The candidate is stored as the effective set: two reference numbers that our window
        // quantises to the same block count are one measurement, not two.
        let params = &params_map::effective(params);
        if params_map::redundant(params, self.max_block_len, self.target.c_mem) {
            return Ok(Memoised {
                candidate: Candidate::empty(*params),
                verdict: Verdict::Skipped,
            });
        }
        let translated = params_map::translate(params)?;
        let key = Key::of(&translated.parameters);
        let memory = estimate_memory(&translated.parameters);
        if self.memo.get(&key).is_some_and(|score| score >= 200) {
            return Ok(Memoised {
                candidate: Candidate::empty(*params),
                verdict: Verdict::Skipped,
            });
        }
        let measured = (self.bench)(params)?;
        self.benchmarks += 1;
        let verdict = if better(
            &incumbent.measured,
            incumbent.memory,
            &measured,
            memory,
            &self.target,
            self.level_target.as_ref(),
            self.src_size,
        ) {
            Verdict::Better
        } else {
            Verdict::Worse
        };
        if verdict == Verdict::Better {
            // `INFEASIBLE_THRESHOLD`: the reference marks a rejected set with 255 and skips it later.
            self.memo.set(key, 255);
        }
        Ok(Memoised {
            candidate: Candidate {
                params: *params,
                measured,
                memory,
            },
            verdict,
        })
    }

    /// `climbOnce`: one step up from `init`, in two phases.
    ///
    /// Phase one looks for anything better. Phase two runs only when nothing better exists and the
    /// best result so far is infeasible: it restarts from the best feasible-but-not-passing set,
    /// which is how the reference walks in from the outside of the constraint instead of stopping
    /// at the first wall.
    pub fn climb_once(&mut self, init: Params) -> Result<Candidate, String> {
        let mut winner = Candidate::empty(init);
        // The incumbent has to be measured before it can be beaten.
        let mut centre = init;
        let first = self.bench_memo(&centre, &winner)?;
        if first.verdict == Verdict::Better {
            winner = first.candidate;
        }
        let mut best_feasible = Candidate::empty(centre);
        let mut phase_two = false;

        loop {
            let mut improved = false;
            centre = winner.params;
            let variables = self.variables_for(&centre);
            if variables.is_empty() {
                break;
            }

            // All one-step neighbours.
            for var in &variables {
                for delta in [-1i32, 1] {
                    let mut candidate = centre.varied_once(*var, delta);
                    if !candidate.valid() {
                        continue;
                    }
                    candidate = candidate.sanitized();
                    if !candidate.valid() {
                        continue;
                    }
                    let attempt = self.bench_memo(&candidate, &winner)?;
                    if attempt.verdict == Verdict::Better {
                        winner = attempt.candidate;
                        improved = true;
                        if better(
                            &best_feasible.measured,
                            best_feasible.memory,
                            &winner.measured,
                            winner.memory,
                            &self.target,
                            self.level_target.as_ref(),
                            self.src_size,
                        ) {
                            best_feasible = winner.clone();
                        }
                    }
                }
            }
            if improved {
                continue;
            }

            // Larger jumps, one random multi-step variation per distance.
            for distance in 2..variables.len() + 2 {
                let attempts = (1usize << variables.len()) / variables.len().max(1) + 2;
                for _ in 0..attempts {
                    let candidate = self.variate(&centre, distance as u32)?;
                    let attempt = self.bench_memo(&candidate, &winner)?;
                    if attempt.verdict == Verdict::Better {
                        winner = attempt.candidate;
                        improved = true;
                        if better(
                            &best_feasible.measured,
                            best_feasible.memory,
                            &winner.measured,
                            winner.memory,
                            &self.target,
                            self.level_target.as_ref(),
                            self.src_size,
                        ) {
                            best_feasible = winner.clone();
                        }
                        break;
                    }
                }
                if improved {
                    break;
                }
            }

            if !improved {
                if phase_two {
                    break;
                }
                // Phase two: from the best set that came closest to passing.
                phase_two = true;
                if best_feasible.is_empty() {
                    break;
                }
                winner = best_feasible.clone();
                if self.variables_for(&winner.params).is_empty() {
                    break;
                }
            }
        }
        Ok(if best_feasible.is_empty() {
            winner
        } else {
            best_feasible
        })
    }

    /// `paramVariation`: change `count` random free parameters by one position each.
    fn variate(&mut self, centre: &Params, count: u32) -> Result<Params, String> {
        let variables = self.variables_for(centre);
        if variables.is_empty() {
            return Ok(*centre);
        }
        for _ in 0..8 {
            let mut candidate = *centre;
            for _ in 0..count {
                let index = self.rng.next_below(variables.len() as u32) as usize;
                let delta = if self.rng.next_u32() & 1 == 0 { -1 } else { 1 };
                candidate = candidate.varied_once(variables[index], delta);
            }
            candidate = candidate.sanitized();
            if candidate.valid() {
                return Ok(candidate);
            }
        }
        Ok(*centre)
    }

    /// `randomConstrainedParams`: a random point inside one strategy, avoiding what the memo knows.
    fn random_point(&mut self, strategy: u32) -> Params {
        let mut params = Params::new().with_minimums();
        params.set(Var::Strat, strategy);
        for var in self.variables_for(&params) {
            params.set(var, var.value_at(self.rng.next_below(var.range())));
        }
        params.sanitized()
    }

    /// `optimizeFixedStrategy`: climb from random points, keeping the best, for `max_tries` failed
    /// restarts.
    pub fn optimize_fixed(&mut self, strategy: u32, tries: u32) -> Result<Candidate, String> {
        let mut winner = Candidate::empty(Params::new());
        let mut failures = 0u32;
        let mut attempt = 0u32;
        while failures < tries && attempt < tries.saturating_mul(64).max(8) {
            attempt += 1;
            let start = self.random_point(strategy);
            let candidate = self.climb_once(start)?;
            if better(
                &winner.measured,
                winner.memory,
                &candidate.measured,
                candidate.memory,
                &self.target,
                self.level_target.as_ref(),
                self.src_size,
            ) {
                winner = candidate;
                failures = 0;
                continue;
            }
            failures += 1;
        }
        Ok(winner)
    }

    /// The whole search: seed from the levels, climb, then move between strategies - the reference's
    /// `optimizeForSize` body, minus the level table.
    pub fn run(
        &mut self,
        seeds: &[Candidate],
        fixed_strategy: Option<u32>,
    ) -> Result<Candidate, String> {
        let mut winner = Candidate::empty(Params::new());
        // The reference compares the seeded level rows against a relaxed target: a level's own
        // numbers are rarely exactly on the wall, and demanding that they pass before they may seed
        // the search leaves the climb starting from nowhere.
        let relaxed = self.target.relaxed();
        for seed in seeds {
            if better(
                &winner.measured,
                winner.memory,
                &seed.measured,
                seed.memory,
                &relaxed,
                self.level_target.as_ref(),
                self.src_size,
            ) {
                winner = seed.clone();
            }
        }

        if let Some(strategy) = fixed_strategy {
            let candidate = self.optimize_fixed(strategy, self.target.max_tries)?;
            if better(
                &winner.measured,
                winner.memory,
                &candidate.measured,
                candidate.memory,
                &self.target,
                self.level_target.as_ref(),
                self.src_size,
            ) {
                winner = candidate;
            }
            return Ok(winner);
        }

        if !winner.is_empty() {
            let climbed = self.climb_once(winner.params)?;
            if better(
                &winner.measured,
                winner.memory,
                &climbed.measured,
                climbed.memory,
                &self.target,
                self.level_target.as_ref(),
                self.src_size,
            ) {
                winner = climbed;
            }
        }

        let mut best_strategy = winner.params.get(Var::Strat).unwrap_or(1);
        let mut current = best_strategy;
        let mut tries = self.target.max_tries;
        while current != 0 && tries > 0 {
            let candidate = self.optimize_fixed(current, tries)?;
            if better(
                &winner.measured,
                winner.memory,
                &candidate.measured,
                candidate.memory,
                &self.target,
                self.level_target.as_ref(),
                self.src_size,
            ) {
                winner = candidate;
                tries = self.target.max_tries;
                best_strategy = current;
            } else {
                current = next_strategy(current, best_strategy);
                tries = tries.saturating_sub(1);
            }
        }
        Ok(winner)
    }

    /// Whether the winner satisfies the target, which is what "a solution was found" means.
    pub fn is_feasible(&self, candidate: &Candidate) -> bool {
        !candidate.is_empty()
            && feasible(
                &candidate.measured,
                candidate.memory,
                &self.target,
                self.level_target.as_ref(),
            )
    }
}

/// `nextStrategy`: best, best-1, best+1, best-2, ... and `0` when the range is exhausted.
fn next_strategy(current: u32, best: u32) -> u32 {
    if best <= current {
        let candidate = 2 * best - current;
        if candidate < 1 {
            let next = current + 1;
            if next > STRATEGY_MAX {
                0
            } else {
                next
            }
        } else {
            candidate.saturating_sub(1)
        }
    } else {
        let candidate = 2 * best - current;
        if candidate > STRATEGY_MAX {
            current.saturating_sub(1).min(STRATEGY_MAX)
        } else {
            candidate
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Params;

    fn measured(c_size: u64, c_speed: u64, d_speed: u64) -> Measured {
        Measured {
            c_size,
            c_speed,
            d_speed,
        }
    }

    /// Size decides, and a tie decides nothing.
    ///
    /// The speed tie-break is gone on purpose: it is a measurement, and a measurement that moves by
    /// five percent between two runs of the same set cannot choose between two sets reproducibly.
    /// `ZSTD-3.4` asks for the same winner twice, so a tie keeps the incumbent.
    #[test]
    fn a_smaller_frame_wins_and_a_tie_keeps_the_incumbent() {
        let target = Constraint::default();
        assert!(better(
            &measured(100, 10, 10),
            0,
            &measured(90, 10, 10),
            0,
            &target,
            None,
            1000
        ));
        assert!(!better(
            &measured(90, 10, 10),
            0,
            &measured(100, 10, 10),
            0,
            &target,
            None,
            1000
        ));
        assert!(
            !better(
                &measured(100, 10, 10),
                0,
                &measured(100, 900, 900),
                0,
                &target,
                None,
                1000
            ),
            "equal size is not an improvement, however fast the candidate measured"
        );
    }

    /// A candidate that satisfies the constraint beats one that does not, whatever their scores.
    #[test]
    fn feasibility_outranks_the_score() {
        let target = Constraint {
            c_speed: 100,
            ..Constraint::default()
        };
        let slow = measured(10, 50, 0);
        let fast = measured(1000, 200, 0);
        assert!(!feasible(&slow, 0, &target, None));
        assert!(feasible(&fast, 0, &target, None));
        assert!(better(&slow, 0, &fast, 0, &target, None, 1000));
        assert!(!better(&fast, 0, &slow, 0, &target, None, 1000));
    }

    #[test]
    fn relaxing_a_target_lowers_the_speeds_and_drops_the_memory_limit() {
        let target = Constraint {
            c_speed: 1000,
            d_speed: 1000,
            c_mem: Some(4096),
            strictness: Some(90),
            ..Constraint::default()
        };
        let relaxed = target.relaxed();
        assert_eq!(relaxed.c_speed, 900);
        assert_eq!(relaxed.d_speed, 900);
        assert_eq!(relaxed.c_mem, None);
    }

    #[test]
    fn the_default_strictness_is_the_reference_pair() {
        assert_eq!(Constraint::default().effective_strictness(), 90);
        let level = Constraint {
            level: Some(3),
            ..Constraint::default()
        };
        assert_eq!(level.effective_strictness(), 100);
    }

    /// `nextStrategy` walks out from the best one and stops at the edges of what exists here.
    #[test]
    fn the_strategy_walk_covers_both_sides_and_terminates() {
        assert_eq!(next_strategy(3, 3), 2);
        assert_eq!(next_strategy(2, 3), 4);
        assert_eq!(next_strategy(4, 3), 1);
        assert_eq!(next_strategy(1, 3), 5);
        assert_eq!(next_strategy(5, 3), 0, "the walk ends when nothing is left");
    }

    /// The memory estimate has to grow with the window and with the hash table, or a `cMem`
    /// constraint would pass sets it should reject.
    #[test]
    fn the_memory_estimate_follows_the_window_and_the_tables() {
        let small = ruzstd::encoding::CompressionParameters {
            window_blocks: 1,
            min_match: 5,
            chain_depth: 0,
            strategy: ruzstd::encoding::Strategy::Fast,
            hash_log: Some(10),
            chain_log: None,
            search_log: None,
            target_length: Some(0),
            row_finder: false,
            row_finder_locked: false,
            block_splitter: false,
            window_log: 17,
        };
        let large = ruzstd::encoding::CompressionParameters {
            window_blocks: 16,
            hash_log: Some(20),
            ..small
        };
        assert!(estimate_memory(&large) > estimate_memory(&small));
    }

    /// A search whose target cannot be met must not report a winner: this is the acceptance that
    /// says a bad result may not look like a good one.
    #[test]
    fn an_impossible_target_produces_no_feasible_winner() {
        let job = crate::input::combined(&[corpus_path()], None).unwrap();
        let mut bench = |params: &Params| {
            let translated = params_map::translate(params).unwrap();
            crate::bench::measure(&job, translated.parameters, None).map(|(m, _)| m)
        };
        let target = Constraint {
            // Ten gigabytes a second, which nothing here reaches.
            c_speed: 10_000_000_000,
            ..Constraint::default()
        };
        let seeds = vec![Candidate::empty(Params::new())];
        let block = job.blocks.iter().map(|b| b.len() as u64).max().unwrap_or(1);
        let vary = Params::new().free_variables();
        let mut optimizer = Optimizer::new(
            target,
            None,
            job.raw_len(),
            block,
            vary,
            Rng::new(1),
            &mut bench,
        );
        let winner = optimizer.run(&seeds, None).unwrap();
        assert!(
            !optimizer.is_feasible(&winner),
            "an impossible target must not produce a feasible winner"
        );
    }

    fn corpus_path() -> String {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../corpus/acl-default-gpo.bin");
        path.to_string_lossy().into_owned()
    }
}
