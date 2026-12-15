//! XXH64, the checksum zstd frames carry when the checksum flag is set.
//!
//! Why ours rather than `twox-hash`: measured in one binary over the same 65 520-byte ACL input,
//! one pass costs 47 248 instructions here (0.721 per byte) against twox-hash 2.1's 49 296 (0.752)
//! and the C reference's `ZSTD_XXH64_update` 63 513 (0.969). The 26 % gap to C is real but is not
//! what the port replaced: twox was already only 4.2 % slower than this implementation, and that
//! 4.2 % of a 2.9 % share is the whole end-to-end effect.
//!
//! That effect was measured, not assumed: 0.031 Ir per input byte, 2 033 Ir on the 65 520-byte
//! input at level 5 (0.12 % of the net run), and 0.68 % in the best corpus cell (`periodic-016k`
//! at level 1, where the hash is 16 % of the run). The earlier 0.3 % average / 2.4 % best-cell
//! numbers do not reproduce against twox: with this method the same best cell is 0.68 %, and
//! 0.3 % would need twox at about 0.90 Ir/byte rather than its measured 0.752. Both profiles, the
//! isolated harness and the write-path copy audit are in `docs/checksum-cost.md`.
//!
//! The algorithm is `XXH64` with the primes below. Three details are easy to get wrong and are all
//! pinned by tests against the reference's own `lib/common/xxhash.c`:
//!
//! - the tail is finalised in three steps - 8-byte words, then one 4-byte step, then single bytes;
//!   dropping the middle step leaves every length whose remainder is 0..3 correct and 4..7 wrong;
//! - each `merge_round` feeds the next, so its return value must be kept;
//! - the four lanes are seeded with `seed + PRIME1 + PRIME2`, `seed + PRIME2`, `seed`,
//!   `seed - PRIME1`.

use core::convert::TryInto;

const PRIME64_1: u64 = 0x9E3779B185EBCA87;
const PRIME64_2: u64 = 0xC2B2AE3D27D4EB4F;
const PRIME64_3: u64 = 0x165667B19E3779F9;
const PRIME64_4: u64 = 0x85EBCA77C2B2AE63;
const PRIME64_5: u64 = 0x27D4EB2F165667C5;

const STRIPE: usize = 32;

/// Incremental XXH64 over a byte stream.
///
/// Feed it with [`Self::write`] and read the digest with [`Self::finish`]; [`Self::reset`] returns
/// it to the initial state so a compressor can reuse one instance across frames.
#[derive(Clone)]
pub struct XxHash64 {
    seed: u64,
    /// The four accumulators, valid only once a full stripe has been seen.
    lanes: [u64; 4],
    /// Bytes consumed so far, which decides how many lanes are mixed at the end.
    total: u64,
    /// Partial stripe, kept between calls because `write` may be handed a shorter slice than 32.
    buffer: [u8; STRIPE],
    buffered: usize,
}

impl XxHash64 {
    /// A hasher with the given seed. Every zstd caller uses seed 0.
    #[must_use]
    pub fn with_seed(seed: u64) -> Self {
        Self {
            seed,
            lanes: [
                seed.wrapping_add(PRIME64_1).wrapping_add(PRIME64_2),
                seed.wrapping_add(PRIME64_2),
                seed,
                seed.wrapping_sub(PRIME64_1),
            ],
            total: 0,
            buffer: [0; STRIPE],
            buffered: 0,
        }
    }

    /// Back to the state `with_seed` returns, keeping no input.
    pub fn reset(&mut self) {
        *self = Self::with_seed(self.seed);
    }

    /// Consume a run of bytes.
    pub fn write(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);

        // Top up a partial stripe first: the lanes can only be advanced on whole stripes.
        if self.buffered > 0 {
            let take = (STRIPE - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered < STRIPE {
                return;
            }
            let stripe = self.buffer;
            self.consume_stripe(&stripe);
            self.buffered = 0;
        }

        // Whole stripes straight out of the input, no copy.
        let mut stripes = data.chunks_exact(STRIPE);
        for stripe in &mut stripes {
            let bytes: &[u8; STRIPE] = stripe.try_into().expect("stripe of 32");
            self.consume_stripe(bytes);
        }
        let rest = stripes.remainder();
        if !rest.is_empty() {
            self.buffer[..rest.len()].copy_from_slice(rest);
            self.buffered = rest.len();
        }
    }

    fn consume_stripe(&mut self, stripe: &[u8; STRIPE]) {
        for (lane, word) in self.lanes.iter_mut().zip(stripe.chunks_exact(8)) {
            let value = u64::from_le_bytes(word.try_into().expect("eight bytes"));
            *lane = round(*lane, value);
        }
    }

    /// The digest of everything written since construction or `reset`.
    #[must_use]
    pub fn finish(&self) -> u64 {
        let mut hash = if self.total >= STRIPE as u64 {
            let [v1, v2, v3, v4] = self.lanes;
            let mut merged = v1
                .rotate_left(1)
                .wrapping_add(v2.rotate_left(7))
                .wrapping_add(v3.rotate_left(12))
                .wrapping_add(v4.rotate_left(18));
            // Each round feeds the next: the reference's `XXH64_mergeRound` returns the updated
            // accumulator, and dropping that return value silently keeps only the last round.
            merged = merge_round(merged, v1);
            merged = merge_round(merged, v2);
            merged = merge_round(merged, v3);
            merged = merge_round(merged, v4);
            merged
        } else {
            self.seed.wrapping_add(PRIME64_5)
        };
        hash = hash.wrapping_add(self.total);

        // The buffered tail, eight bytes at a time and then bytewise.
        let tail = &self.buffer[..self.buffered];
        let mut words = tail.chunks_exact(8);
        for word in &mut words {
            let value = u64::from_le_bytes(word.try_into().expect("eight bytes"));
            hash ^= round(0, value);
            hash = hash
                .rotate_left(27)
                .wrapping_mul(PRIME64_1)
                .wrapping_add(PRIME64_4);
        }
        // A four-byte step sits between the words and the single bytes. Leaving it out is silent:
        // the digest stays right for every length whose remainder is 0..3, and wrong for 4..7 -
        // it cost a full day until the whole length ladder was compared against the reference's
        // own `xxhash.c` (see the test below), because the "published vectors" I had written from
        // memory were wrong too.
        let rest = words.remainder();
        let (four, single) = if rest.len() >= 4 {
            rest.split_at(4)
        } else {
            (&rest[..0], rest)
        };
        if four.len() == 4 {
            hash ^= u64::from(u32::from_le_bytes(four.try_into().expect("four bytes")))
                .wrapping_mul(PRIME64_1);
            hash = hash
                .rotate_left(23)
                .wrapping_mul(PRIME64_2)
                .wrapping_add(PRIME64_3);
        }
        for &byte in single {
            hash ^= u64::from(byte).wrapping_mul(PRIME64_5);
            hash = hash.rotate_left(11).wrapping_mul(PRIME64_1);
        }

        // Avalanche.
        hash ^= hash >> 33;
        hash = hash.wrapping_mul(PRIME64_2);
        hash ^= hash >> 29;
        hash = hash.wrapping_mul(PRIME64_3);
        hash ^ (hash >> 32)
    }
}

/// The standard hasher interface, so this drops in wherever a `Hasher` was used before - the
/// decoder's `decode_buffer` and the tests drive the checksum through it, and changing the call
/// sites would have been a wider blast radius than the measurement justified.
impl core::hash::Hasher for XxHash64 {
    fn write(&mut self, bytes: &[u8]) {
        Self::write(self, bytes);
    }

    fn finish(&self) -> u64 {
        Self::finish(self)
    }
}

#[inline]
fn round(accumulator: u64, input: u64) -> u64 {
    accumulator
        .wrapping_add(input.wrapping_mul(PRIME64_2))
        .rotate_left(31)
        .wrapping_mul(PRIME64_1)
}

#[inline]
fn merge_round(mut hash: u64, lane: u64) -> u64 {
    hash ^= round(0, lane);
    hash.wrapping_mul(PRIME64_1).wrapping_add(PRIME64_4)
}

#[cfg(test)]
mod tests {
    use super::XxHash64;
    use alloc::vec::Vec;

    /// The published vectors from the xxHash specification, so the implementation is checked
    /// against the standard rather than against itself.
    #[test]
    fn matches_the_published_vectors() {
        // Taken from the reference's own `lib/common/xxhash.c` (zstd 1.6.0), not from a document:
        // the values I had first written down from memory were wrong for anything longer than
        // three bytes, and a wrong expectation is worse than none.
        let cases: &[(&[u8], u64)] = &[
            (b"", 0xEF46_DB37_51D8_E999),
            (b"a", 0xD24E_C4F1_A98C_6E5B),
            (b"abc", 0x44BC_2CF5_AD77_0999),
            (b"message digest", 0x066E_D728_FCEE_B3BE),
            (b"abcdefghijklmnopqrstuvwxyz", 0xCFE1_F278_FA89_835C),
            (
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                0xAAA4_6907_D304_7814,
            ),
        ];
        for (input, expected) in cases {
            let mut hasher = XxHash64::with_seed(0);
            hasher.write(input);
            assert_eq!(hasher.finish(), *expected, "input {:?}", input);
        }
    }

    /// Exact digests at the 32-byte stripe boundary and its neighbours, from the reference's own
    /// `lib/common/xxhash.c` (zstd 1.6.0), over the same byte pattern the length ladder uses.
    /// The published vectors are all shorter than one stripe, so these pin the lane loop at
    /// 31/32/33 and across the second stripe at 63/64/65 and 95/96/97, including every split at
    /// a stripe boundary (the partial-stripe top-up path).
    #[test]
    fn stripe_boundary_digests_are_golden() {
        let all: Vec<u8> = (0..200usize).map(|i| (i * 7 % 251) as u8).collect();
        let cases: &[(usize, u64)] = &[
            (0, 0xEF46_DB37_51D8_E999),
            (31, 0x0F18_7C62_B1E7_22B7),
            (32, 0x91B0_CB09_31A8_C629),
            (33, 0x931B_043C_F8D6_5B94),
            (63, 0x5751_86C1_2DCE_BCFD),
            (64, 0xAB64_977B_5AF9_D022),
            (65, 0x0C05_3117_37AA_CE2A),
            (95, 0xD5A0_693C_9432_E989),
            (96, 0xDF97_E99D_D3CB_723A),
            (97, 0xACC9_51BF_A1DF_04C2),
        ];
        for &(len, expected) in cases {
            let mut hasher = XxHash64::with_seed(0);
            hasher.write(&all[..len]);
            assert_eq!(hasher.finish(), expected, "one write, len {len}");
        }
        for &(len, expected) in cases {
            for split in [0usize, 1, 31, 32, 33, 63, 64, 95, 96] {
                if split <= len {
                    let mut hasher = XxHash64::with_seed(0);
                    hasher.write(&all[..split]);
                    hasher.write(&all[split..len]);
                    assert_eq!(hasher.finish(), expected, "len {len}, split at {split}");
                }
            }
        }
    }

    /// Cross-checked against the crate this replaced, over every length that crosses a stripe
    /// boundary: the published vectors are all shorter than one 32-byte stripe, so they cannot
    /// catch a bug in the lane loop.
    #[test]
    fn agrees_with_twox_hash_across_lengths() {
        use core::hash::Hasher;
        // Every length up to 80, not a hand-picked list: the four-byte finalisation step is only
        // exercised when the remainder after the eight-byte words is 4..7, and a sparse list walked
        // straight past it.
        for len in 0..=80usize {
            let all: Vec<u8> = (0..200usize).map(|i| (i * 7 % 251) as u8).collect();
            let data = &all[..len];
            let mut ours = XxHash64::with_seed(0);
            Hasher::write(&mut ours, data);
            let mut theirs = twox_hash::XxHash64::with_seed(0);
            Hasher::write(&mut theirs, data);
            assert_eq!(Hasher::finish(&ours), Hasher::finish(&theirs), "len {len}");
        }
    }

    /// A digest must not depend on how the bytes were split across `write` calls: a compressor
    /// feeds one block at a time, and a caller that feeds the same bytes in two halves must get the
    /// same checksum.
    #[test]
    fn splitting_the_input_does_not_change_the_digest() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let mut whole = XxHash64::with_seed(0);
        whole.write(&data);

        for split in [1usize, 7, 31, 32, 33, 64, 500, 999] {
            let mut parts = XxHash64::with_seed(0);
            parts.write(&data[..split]);
            parts.write(&data[split..]);
            assert_eq!(parts.finish(), whole.finish(), "split at {split}");
        }

        let mut bytewise = XxHash64::with_seed(0);
        for byte in &data {
            bytewise.write(core::slice::from_ref(byte));
        }
        assert_eq!(bytewise.finish(), whole.finish());
    }
}
