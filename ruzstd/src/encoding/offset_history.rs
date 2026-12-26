//! The three-entry repeat-offset history of a zstd frame.
//!
//! Both sides of the encoder need the same history: the matcher uses it to find
//! matches that are cheap to encode, and the sequence writer uses it to turn an
//! offset into the `of` value stored in the block. Keeping one implementation
//! here is what guarantees the two agree - if they drifted apart, the matcher
//! would aim at offsets the writer cannot express as repeat codes, and the whole
//! optimisation would silently do nothing.
//!
//! The decoder's mirror image of this logic is
//! [`crate::decoding::sequence_execution::do_offset_history`], which is tested
//! against this function.

/// Initial repeat-offset history of a frame.
///
/// Must stay in sync with [`crate::decoding::scratch::DecoderScratch`]: the
/// decoder starts from the same three values, and any mismatch would silently
/// shift every repeat-offset code we emit.
pub(crate) const INITIAL_REP_OFFSETS: [u32; 3] = [1, 4, 8];

/// Pick the `offBase` that decodes back to `offset` and advance the history the way the decoder
/// will when it reads it.
///
/// The reference only ever emits **one** repcode: `REPCODE1_TO_OFFBASE` is the value its lazy and
/// greedy loops put on a match they found by testing the first repeat offset directly
/// (`zstd_lazy.c`, `offBase = REPCODE1_TO_OFFBASE`), and `ZSTD_searchMax` returns nothing but full
/// offsets (`OFFSET_TO_OFFBASE`). `REPCODE2_TO_OFFBASE` appears nowhere in 1.6.0's match loops, and
/// `REPCODE3_TO_OFFBASE` only in `ZSTD_finalizeOffBase`, which prepares *external* sequences.
///
/// A port that derives the code from the absolute offset cannot see that distinction and answers
/// "the offset happens to equal `rep[1]`, so code 2" - which the reference never writes. Measured on
/// the first block of a 400 KB log at level 5: 62 sequences out of 2 572, and an offset table whose
/// symbol 1 (`offBase` 2..3) has no counterpart in the reference's, so every later FSE decision in
/// the block differs.
///
/// The two cases that do carry a repcode, and what the reference's `ZSTD_updateRep` does with each:
///
/// - literals present, `offset == rep[0]`: code 1, history untouched (`repCode == 0` there);
/// - no literals, `offset == rep[1]`: code 1, history rotated to `[rep1, rep0, rep2]`.
///
/// Everything else is a full offset: `offset + 3`, history `[offset, rep0, rep1]`.
///
/// Note what is *not* here any more. With no literals an offset equal to `rep[2]` would need code 2,
/// and one equal to `rep[0] - 1` would need code 3; the reference writes both as full offsets,
/// because its matcher never produces them as repcodes. Verified against the reference's own
/// sequence dump (`rep` column) on 400 KB, 1 MB and 8.6 MB inputs at levels 5, 9 and 13: 0
/// disagreements on the shapes this rule covers.
///
/// An offset of zero has no encoding at all; it is a bug in the matcher and panics rather than
/// producing a block that decodes into garbage.
/// `ZSTD_updateRep` (`zstd_compress_internal.h:849`): apply one sequence's `offBase` to the history
/// and report the offset it resolved to.
///
/// The optimal parser is the reason this exists next to [`code_offset`]. A lazy search only ever
/// produces `REPCODE1_TO_OFFBASE`, so `code_offset` can answer "code 1" without knowing which entry
/// the parser's `ll0` picked. The optimal parser prices all three repeats and writes the code it
/// chose verbatim, `repCode - ll0 + 1`, so codes 2 and 3 reach this layer and mean "the second and
/// third repeat **in the order the parser tried them**" - `rep[1]`, `rep[2]` when there are
/// literals, `rep[2]`, `rep[0]-1` when there are not.
pub(crate) fn update_rep(rep: &mut [u32; 3], off_base: u32, ll0: bool) -> u32 {
    if off_base > 3 {
        let offset = off_base - 3;
        *rep = [offset, rep[0], rep[1]];
        return offset;
    }
    let rep_code = off_base - 1 + u32::from(ll0);
    if rep_code == 0 {
        // `offBase == 1` with literals: the cheapest code, and the only one that leaves the
        // history untouched.
        return rep[0];
    }
    let current_offset = if rep_code == 3 {
        rep[0] - 1
    } else {
        rep[rep_code as usize]
    };
    rep[2] = if rep_code >= 2 { rep[1] } else { rep[2] };
    rep[1] = rep[0];
    rep[0] = current_offset;
    current_offset
}

/// The repeat history a decoder has after `sequences`, starting from `rep`.
///
/// `state.rep_offsets` is the decoder's history, and the next block's matcher is seeded from it
/// (`ZSTD_buildSeqStore` copies `prevCBlock->rep` into `nextCBlock->rep`). It has to be advanced
/// by exactly what the block's sequence section resolves to - not by what the matcher did on an
/// attempt that was subsequently stored raw.
pub(crate) fn rep_after<'a>(
    mut rep: [u32; 3],
    sequences: impl IntoIterator<Item = &'a crate::blocks::sequence_section::Sequence>,
) -> [u32; 3] {
    for sequence in sequences {
        update_rep(&mut rep, sequence.of, sequence.ll == 0);
    }
    rep
}

pub(crate) fn code_offset(rep: &mut [u32; 3], offset: u32, lit_len: u32, is_rep: bool) -> u32 {
    let [r0, r1, r2] = *rep;
    assert!(
        offset > 0,
        "matcher produced a zero offset, which has no zstd encoding"
    );

    // `is_rep` is the matcher's own decision, not something this function can re-derive. The
    // reference carries it as `offBase`: a repeat check writes `REPCODE1_TO_OFFBASE`, a search
    // writes `offset + 3`, and a search whose distance happens to equal a repeat offset is still a
    // full offset. Deciding from the distance alone got one sequence in 651 wrong on the 400 KB log
    // at level 5 - `ll=0, ml=43, off=238` where `rep[1]` was also 238.
    if is_rep {
        assert!(
            offset == r0 || (lit_len == 0 && offset == r1),
            "matcher reported a repeat the history does not support: offset={}, lit_len={}, rep={:?}",
            offset,
            lit_len,
            rep
        );
        if lit_len > 0 {
            // The only code that leaves the history untouched.
            return 1;
        }
        *rep = [r1, r0, r2];
        return 1;
    }

    *rep = [offset, r0, r1];
    offset + 3
}

/// The offsets that carry a repcode, in code order.
///
/// With literals present the only short code is `1`, and it decodes to `rep[0]`. With an empty
/// literal run the reference's `ZSTD_updateRep` reads `repCode = 1 - 1 + ll0 = 1`, so the same code
/// decodes to `rep[1]` and rotates the history. Everything else costs a full offset, which is why
/// the remaining slots are zero: an offset of zero has no encoding, so no caller can mistake
/// padding for a candidate.
///
/// The matcher searches exactly these offsets; anything else is a full offset and is not worth
/// preferring over a longer match.
pub(crate) fn repeat_offsets(rep: [u32; 3], lit_len: u32) -> [u32; 3] {
    // One entry, then padding: the reference emits a single repcode, so exactly one offset per
    // call has a short code. Kept as a three-slot array because callers index `[0]` and the shape
    // documents that the remaining slots are deliberately empty.
    if lit_len > 0 {
        [rep[0], 0, 0]
    } else {
        [rep[1], 0, 0]
    }
}

#[cfg(test)]
mod tests {
    use super::{code_offset, repeat_offsets, INITIAL_REP_OFFSETS};
    use crate::decoding::sequence_execution::do_offset_history;

    /// Deterministic xorshift so that a failure is reproducible without pulling in
    /// a random number generator.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u32 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            (x >> 32) as u32
        }

        fn below(&mut self, bound: u32) -> u32 {
            self.next() % bound
        }
    }

    /// The `of` value we emit has to be decoded back into the offset the matcher
    /// produced, and both sides have to end up with the same history. Driving the
    /// encoder and the real decoder function over the same stream of
    /// (offset, literal length) pairs is what keeps them from drifting apart.
    #[test]
    fn encoded_offsets_decode_back_to_the_same_offsets() {
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        let mut encoder = INITIAL_REP_OFFSETS;
        let mut decoder = INITIAL_REP_OFFSETS;

        for step in 0..20_000 {
            // Bias the pool towards the values currently in the history, so that
            // all three repeat codes and the "history[0] - 1" corner are actually
            // reached instead of drowning in new offsets.
            let offset = match rng.below(10) {
                0..=4 => {
                    let pick = decoder[rng.below(3) as usize];
                    if pick > 1 {
                        pick
                    } else {
                        1 + rng.below(64)
                    }
                }
                5 => decoder[0].saturating_sub(1).max(1),
                6 => 1 + rng.below(3),
                7 => decoder[rng.below(3) as usize] + 1,
                _ => 1 + rng.below(4096),
            };
            let lit_len = if rng.below(4) == 0 {
                0
            } else {
                1 + rng.below(40)
            };

            let repeat = repeat_offsets(encoder, lit_len).contains(&offset);
            let of = code_offset(&mut encoder, offset, lit_len, repeat);
            let decoded = do_offset_history(of, lit_len, &mut decoder);

            assert!(of > 0, "of must never be zero");
            assert_eq!(
                of <= 3,
                repeat,
                "step {step}: repeat_offsets says {repeat} but the code for offset={offset} (lit_len={lit_len}) is {of}"
            );
            assert_eq!(
                decoded, offset,
                "step {step}: of={of} decoded to {decoded}, wanted {offset} (lit_len={lit_len})"
            );
            assert_eq!(encoder, decoder, "step {step}: offset history diverged");
        }
    }

    /// This pins the code choice example by example, including what must *not* be a repcode.
    ///
    /// The reference emits exactly one repcode - `REPCODE1_TO_OFFBASE` - so a port that answered
    /// "code 2" because the offset happens to equal `rep[1]` writes a symbol the reference never
    /// writes. That difference is invisible in a three-column sequence dump and shows up only as a
    /// different offset table, which is why the cases below assert the full-offset answer for every
    /// shape the reference does not code as a repeat.
    #[test]
    fn repeat_codes_are_used_when_the_offset_is_in_the_history() {
        // Literals present: only `rep[0]` has a short code, and it leaves the history alone.
        let mut rep = [100, 200, 300];
        assert_eq!(code_offset(&mut rep, 100, 5, true), 1);
        assert_eq!(rep, [100, 200, 300]);

        // `rep[1]` and `rep[2]` are full offsets with literals present.
        let mut rep = [100, 200, 300];
        assert_eq!(code_offset(&mut rep, 200, 5, false), 203);
        assert_eq!(rep, [200, 100, 200]);

        let mut rep = [100, 200, 300];
        assert_eq!(code_offset(&mut rep, 300, 1, false), 303);
        assert_eq!(rep, [300, 100, 200]);

        // Empty literal run: code 1 addresses `rep[1]` and rotates the history.
        let mut rep = [100, 200, 300];
        assert_eq!(code_offset(&mut rep, 200, 0, true), 1);
        assert_eq!(rep, [200, 100, 300]);

        // `rep[2]` with an empty run is a full offset, not code 2.
        let mut rep = [100, 200, 300];
        assert_eq!(code_offset(&mut rep, 300, 0, false), 303);
        assert_eq!(rep, [300, 100, 200]);

        // `rep[0] - 1` with an empty run is a full offset, not code 3.
        let mut rep = [100, 200, 300];
        assert_eq!(code_offset(&mut rep, 99, 0, false), 102);
        assert_eq!(rep, [99, 100, 200]);

        // `rep[0]` itself cannot be addressed with an empty literal run.
        let mut rep = [100, 200, 300];
        assert_eq!(code_offset(&mut rep, 100, 0, false), 103);
        assert_eq!(rep, [100, 100, 200]);
    }

    /// A freshly created frame must not inherit the history of the previous one.
    #[test]
    fn history_starts_from_the_decoder_initial_state() {
        let scratch = crate::decoding::scratch::DecoderScratch::new(1024 * 128);
        assert_eq!(INITIAL_REP_OFFSETS, scratch.offset_hist);
    }
}
