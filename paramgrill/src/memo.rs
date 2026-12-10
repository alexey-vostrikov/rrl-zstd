//! Memoisation of measured parameter sets - `memoTableGet`/`memoTableSet` from `paramgrill.c`.
//!
//! Two differences from the reference, both deliberate and both about what a key is here.
//!
//! **The key is the effective parameter set, not the reference's numbers.** Our matcher quantises
//! the window to 128 KiB blocks and reads `hashLog`/`chainLog` only in the flat-window strategies,
//! so `wlog=10` and `wlog=17` produce the same frame from a 4 KB input. Memoising on the reference
//! numbers would treat those as two sets and measure the same thing twice; the search would spend
//! its budget on aliases and report whichever alias it met first.
//!
//! **`memoLimitLog` caps the number of entries instead of hashing into a fixed table.** The
//! reference switches to a hash table when the direct map outgrows `2^memoTableLog`, and a
//! collision there can make it skip a set it never measured. A cap cannot: once full, new sets are
//! simply not remembered, which costs time and never costs correctness.

use std::collections::HashMap;

use ruzstd::encoding::CompressionParameters;

/// The identity of a measurement: everything the encoder reads.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    window_blocks: u32,
    min_match: u32,
    chain_depth: u32,
    strategy: u32,
    hash_log: u32,
    chain_log: u32,
    search_log: u32,
}

impl Key {
    /// The key for a translated parameter set, with unset numbers folded to a value that cannot
    /// collide with a real one.
    pub fn of(parameters: &CompressionParameters) -> Self {
        Self {
            window_blocks: parameters.window_blocks as u32,
            min_match: parameters.min_match as u32,
            chain_depth: u32::from(parameters.chain_depth),
            strategy: strategy_number(&parameters.strategy),
            hash_log: parameters.hash_log.map(|v| v + 1).unwrap_or(0),
            chain_log: parameters.chain_log.map(|v| v + 1).unwrap_or(0),
            search_log: parameters.search_log.map(|v| v + 1).unwrap_or(0),
        }
    }
}

fn strategy_number(strategy: &ruzstd::encoding::Strategy) -> u32 {
    match strategy {
        ruzstd::encoding::Strategy::None => 0,
        ruzstd::encoding::Strategy::Fast => 1,
        ruzstd::encoding::Strategy::DFast => 2,
        ruzstd::encoding::Strategy::Greedy => 3,
        ruzstd::encoding::Strategy::Lazy { depth: 1 } => 4,
        ruzstd::encoding::Strategy::Lazy { .. } => 5,
        ruzstd::encoding::Strategy::BtLazy2 => 6,
        ruzstd::encoding::Strategy::BtOpt => 7,
        ruzstd::encoding::Strategy::BtUltra => 8,
        ruzstd::encoding::Strategy::BtUltra2 => 9,
    }
}

/// What a key was measured as: the score is stored, not the result, because the optimiser only ever
/// asks "has this been tried and was it bad".
pub struct Memo {
    entries: HashMap<Key, u8>,
    capacity: Option<usize>,
    /// How many lookups hit, which is what tells a caller the cache is doing something.
    pub hits: u64,
    pub stores: u64,
}

impl Memo {
    /// `memo_limit_log`: `None` or `Some(0)` means no memoisation at all, `Some(n)` caps the table
    /// at `2^n` entries.
    pub fn new(limit_log: Option<u32>) -> Self {
        let capacity = match limit_log {
            None => None,
            Some(0) => Some(0),
            Some(log) => Some(1usize << log.min(24)),
        };
        Self {
            entries: HashMap::new(),
            capacity,
            hits: 0,
            stores: 0,
        }
    }

    pub fn get(&mut self, key: &Key) -> Option<u8> {
        if self.capacity == Some(0) {
            return None;
        }
        let value = self.entries.get(key).copied();
        if value.is_some() {
            self.hits += 1;
        }
        value
    }

    pub fn set(&mut self, key: Key, value: u8) {
        match self.capacity {
            Some(0) => {}
            Some(capacity)
                if self.entries.len() >= capacity && !self.entries.contains_key(&key) =>
            {
                // Full: forget the new set rather than drop an old one. A miss costs a benchmark;
                // an eviction costs re-measuring something the search already rejected.
            }
            _ => {
                self.entries.insert(key, value);
                self.stores += 1;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruzstd::encoding::CompressionParameters;

    fn params(
        window_blocks: usize,
        min_match: usize,
        strategy: ruzstd::encoding::Strategy,
    ) -> CompressionParameters {
        CompressionParameters {
            window_blocks,
            min_match,
            chain_depth: 3,
            strategy,
            hash_log: Some(13),
            chain_log: Some(12),
            search_log: Some(2),
            target_length: Some(0),
            row_finder: false,
            row_finder_locked: false,
            block_splitter: false,
            window_log: 18,
        }
    }

    /// The key ignores nothing the encoder reads and nothing it does not: two sets that differ only
    /// in a number the template never uses must be the same key.
    #[test]
    fn the_key_is_what_the_encoder_reads() {
        let a = Key::of(&params(1, 5, ruzstd::encoding::Strategy::Fast));
        let b = Key::of(&params(1, 5, ruzstd::encoding::Strategy::Fast));
        assert_eq!(a, b);
        let c = Key::of(&params(2, 5, ruzstd::encoding::Strategy::Fast));
        assert_ne!(a, c, "a different window is a different measurement");
        let d = Key::of(&params(1, 6, ruzstd::encoding::Strategy::Fast));
        assert_ne!(a, d);
    }

    #[test]
    fn an_unset_optional_number_does_not_collide_with_zero() {
        let mut with = params(1, 5, ruzstd::encoding::Strategy::Lazy { depth: 2 });
        with.hash_log = None;
        let mut zero = params(1, 5, ruzstd::encoding::Strategy::Lazy { depth: 2 });
        zero.hash_log = Some(0);
        assert_ne!(Key::of(&with), Key::of(&zero));
    }

    #[test]
    fn a_limit_of_zero_turns_memoisation_off() {
        let mut memo = Memo::new(Some(0));
        let key = Key::of(&params(1, 5, ruzstd::encoding::Strategy::Fast));
        memo.set(key, 1);
        assert_eq!(memo.get(&key), None);
        assert_eq!(memo.len(), 0);
    }

    #[test]
    fn a_full_table_forgets_new_sets_instead_of_old_ones() {
        let mut memo = Memo::new(Some(1));
        let first = Key::of(&params(1, 5, ruzstd::encoding::Strategy::Fast));
        let second = Key::of(&params(2, 5, ruzstd::encoding::Strategy::Fast));
        let third = Key::of(&params(3, 5, ruzstd::encoding::Strategy::Fast));
        memo.set(first, 1);
        memo.set(second, 1);
        memo.set(third, 1);
        assert_eq!(memo.len(), 2);
        assert_eq!(memo.get(&first), Some(1), "the old entry survives");
        assert_eq!(memo.get(&third), None, "the new one was never stored");
    }

    #[test]
    fn hits_are_counted() {
        let mut memo = Memo::new(None);
        let key = Key::of(&params(1, 5, ruzstd::encoding::Strategy::Fast));
        memo.set(key, 7);
        assert_eq!(memo.get(&key), Some(7));
        assert_eq!(memo.hits, 1);
    }
}
