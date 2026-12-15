//! The price model the reference's optimal parser optimises against.
//!
//! `zstd_opt.c` does not search for the longest match and take it. It walks forward through a block
//! keeping, for every position, the cheapest way to arrive there, and the "cheapest" is measured in
//! estimated output bits. That estimate is this file: frequencies observed so far, converted to
//! fractional-bit weights, summed into the three sections of a sequence plus the literal stream.
//!
//! Nothing here decides anything on its own - it is a pure function of the statistics object and the
//! symbol being priced - so it is the part of the optimal parser that can be pinned exactly against
//! the reference without porting the search first. The numbers in the tests come from a build of
//! 1.6.0 with the static model exposed, not from re-deriving the arithmetic by hand: a re-derivation
//! that is wrong in the same way as the port agrees with itself and proves nothing.
//!
//! Two details are easy to get wrong and silent:
//!
//! - `WEIGHT(stat, opt)` is `ZSTD_bitWeight` when `opt == 0` (whole bits) and `ZSTD_fracWeight`
//!   otherwise (fractional, from the same integer statistics). So `btopt` prices with one function
//!   and `btultra`/`btultra2` with another, on identical data.
//! - the frequency tables survive from block to block and are downscaled rather than reset, so the
//!   price of a symbol depends on everything compressed before it in the frame.

use crate::common::highbit;

/// `MaxLL`: the largest literal-length code.
pub(crate) const MAX_LL: usize = 35;
/// `MaxML`: the largest match-length code.
pub(crate) const MAX_ML: usize = 52;
/// `MaxOff`: the largest offset code.
pub(crate) const MAX_OFF: usize = 31;

/// `BITCOST_ACCURACY`: prices are fixed point with eight fractional bits.
const BITCOST_ACCURACY: u32 = 8;
/// `BITCOST_MULTIPLIER`: one bit, in the fixed-point unit above.
pub(crate) const BITCOST_MULTIPLIER: u32 = 1 << BITCOST_ACCURACY;
/// `ZSTD_MAX_PRICE`: "unreachable" in the forward pass.
pub(crate) const MAX_PRICE: i32 = 1 << 30;
/// `ZSTD_LITFREQ_ADD`: literals are counted twice so the model adapts quickly to a new block.
const LITFREQ_ADD: u32 = 2;
/// `ZSTD_PREDEF_THRESHOLD`: below this many bytes the model assumes the predefined distributions.
const PREDEF_THRESHOLD: usize = 8;

/// `LL_bits` from `zstd_internal.h`.
const LL_BITS: [u8; MAX_LL + 1] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];

/// `ML_bits` from `zstd_internal.h`.
const ML_BITS: [u8; MAX_ML + 1] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];

/// `LL_Code` from `ZSTD_LLcode`, for lengths up to 63.
const LL_CODE: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 16, 17, 17, 18, 18, 19, 19, 20, 20,
    20, 20, 21, 21, 21, 21, 22, 22, 22, 22, 22, 22, 22, 22, 23, 23, 23, 23, 23, 23, 23, 23, 24, 24,
    24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24,
];

/// `ML_Code` from `ZSTD_MLcode`, for `mlBase` up to 127.
const ML_CODE: [u8; 128] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 32, 33, 33, 34, 34, 35, 35, 36, 36, 36, 36, 37, 37, 37, 37, 38, 38,
    38, 38, 38, 38, 38, 38, 39, 39, 39, 39, 39, 39, 39, 39, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40,
    40, 40, 40, 40, 40, 40, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 42, 42,
    42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42,
    42, 42, 42, 42, 42, 42,
];

/// The shared shape of `ZSTD_LLcode` and `ZSTD_MLcode`: table below the limit, logarithm above it.
///
/// The two reference functions are the same expression with different cutoffs and offsets. Keeping
/// that expression once makes it harder to fix one and forget the other; the tables and constants
/// stay named per code, so the mapping to `zstd_internal.h` is still direct.
fn code(value: u32, limit: u32, offset: u32, table: &[u8]) -> usize {
    if value > limit {
        (value.ilog2() + offset) as usize
    } else {
        table[value as usize] as usize
    }
}

/// `ZSTD_LLcode`: the literal-length code of a length.
pub(crate) fn ll_code(lit_length: u32) -> usize {
    code(lit_length, 63, 19, &LL_CODE)
}

/// `ZSTD_MLcode`: the match-length code of `mlBase`, which is `matchLength - 3`.
pub(crate) fn ml_code(ml_base: u32) -> usize {
    code(ml_base, 127, 36, &ML_CODE)
}

/// `ZSTD_bitWeight`: whole bits, used by `optLevel == 0` (`btopt`).
fn bit_weight(stat: u32) -> u32 {
    highbit(stat.wrapping_add(1)) * BITCOST_MULTIPLIER
}

/// `ZSTD_fracWeight`: whole bits plus a fixed-point fraction, used by `optLevel >= 1`.
fn frac_weight(raw_stat: u32) -> u32 {
    let stat = raw_stat.wrapping_add(1);
    let hb = highbit(stat);
    let b_weight = hb * BITCOST_MULTIPLIER;
    let f_weight = stat.wrapping_shl(BITCOST_ACCURACY) >> hb;
    b_weight + f_weight
}

/// `WEIGHT(stat, optLevel)`: the two weight functions are selected by the optimisation level, so the
/// same statistics produce different prices for `btopt` and `btultra`.
#[inline(always)]
fn weight(stat: u32, opt_level: u8) -> u32 {
    if opt_level == 0 {
        bit_weight(stat)
    } else {
        frac_weight(stat)
    }
}

/// `ZSTD_OptPrice_e`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PriceType {
    /// `zop_dynamic`: prices come from the collected statistics.
    Dynamic,
    /// `zop_predef`: the input was too small to collect any, so a fixed scheme is used.
    Predef,
}

/// The first-block statistics a formatted dictionary hands the optimal parser.
///
/// `ZSTD_rescaleFreqs` takes a different branch when `optPtr->symbolCosts->huf.repeatMode ==
/// HUF_repeat_valid`: instead of the source histogram and the reference's fixed sequence
/// distributions it derives all four tables from the dictionary's own Huffman and FSE tables.
/// That is the whole difference between a formatted dictionary and the same bytes as raw
/// content at level 19 - the candidates are identical, the prices are not.
#[derive(Clone, Copy)]
pub(crate) struct DictionaryPriceSeed {
    lit_freq: [u32; 256],
    lit_length_freq: [u32; MAX_LL + 1],
    match_length_freq: [u32; MAX_ML + 1],
    off_code_freq: [u32; MAX_OFF + 1],
}

impl DictionaryPriceSeed {
    /// `ZSTD_rescaleFreqs`' dictionary branch, table by table.
    ///
    /// The literal table is scaled to 2K (`scaleLog` 11) and the three sequence tables to 1K
    /// (`scaleLog` 10), both through `ZSTD_freqFromBitCost`. A symbol the table cannot describe
    /// still receives the function's floor of one, which is what the reference does for FSE
    /// symbols with the fake `tableLog + 1` cost.
    pub(crate) fn from_entropy(
        huff: &crate::huff0::huff0_encoder::HuffmanTable,
        ll: &crate::fse::fse_encoder::FSETable,
        ml: &crate::fse::fse_encoder::FSETable,
        of: &crate::fse::fse_encoder::FSETable,
    ) -> Self {
        let mut seed = Self {
            lit_freq: [0; 256],
            lit_length_freq: [0; MAX_LL + 1],
            match_length_freq: [0; MAX_ML + 1],
            off_code_freq: [0; MAX_OFF + 1],
        };
        for (symbol, slot) in seed.lit_freq.iter_mut().enumerate() {
            *slot = freq_from_bit_cost(huff.nb_bits(symbol), 11);
        }
        for (code, slot) in seed.lit_length_freq.iter_mut().enumerate() {
            *slot = freq_from_bit_cost(ll.max_nb_bits(code as u8), 10);
        }
        for (code, slot) in seed.match_length_freq.iter_mut().enumerate() {
            *slot = freq_from_bit_cost(ml.max_nb_bits(code as u8), 10);
        }
        for (code, slot) in seed.off_code_freq.iter_mut().enumerate() {
            *slot = freq_from_bit_cost(of.max_nb_bits(code as u8), 10);
        }
        seed
    }
}

/// `ZSTD_downscaleStats` with `base_1guaranteed` or `base_0possible`.
fn downscale_stats(table: &mut [u32], shift: u32, base_guaranteed: bool) -> u32 {
    let mut sum = 0u32;
    for slot in table.iter_mut() {
        let base = if base_guaranteed {
            1
        } else {
            u32::from(*slot > 0)
        };
        let scaled = base + (*slot >> shift);
        sum = sum.wrapping_add(scaled);
        *slot = scaled;
    }
    sum
}

/// `ZSTD_scaleStats`: halve the statistics until their sum fits the target, so the counters cannot
/// overflow across a long frame. Returns the resulting sum.
fn scale_stats(table: &mut [u32], log_target: u32) -> u32 {
    let previous: u32 = table.iter().fold(0u32, |acc, v| acc.wrapping_add(*v));
    let factor = previous >> log_target;
    if factor <= 1 {
        return previous;
    }
    downscale_stats(table, highbit(factor), true)
}

/// `ZSTD_freqFromBitCost`: turn a table's padded bit cost into a frequency, which is how a
/// formatted dictionary's entropy tables become first-block statistics.
fn freq_from_bit_cost(bit_cost: u32, scale_log: u32) -> u32 {
    if bit_cost > 0 && bit_cost < scale_log {
        1u32 << (scale_log - bit_cost)
    } else {
        1
    }
}

/// `optState_t`, restricted to what this encoder needs: no dictionary statistics, no long-distance
/// matching. The vectors are fixed-size tables whose contents persist across blocks.
pub(crate) struct PriceModel {
    price_type: PriceType,
    lit_freq: [u32; 256],
    lit_length_freq: [u32; MAX_LL + 1],
    match_length_freq: [u32; MAX_ML + 1],
    off_code_freq: [u32; MAX_OFF + 1],
    lit_sum: u32,
    lit_length_sum: u32,
    match_length_sum: u32,
    off_code_sum: u32,
    /// `ZSTD_ps_disable` for literals: eight bits each, no frequency model at all.
    compressed_literals: bool,
    lit_sum_base_price: u32,
    lit_length_sum_base_price: u32,
    match_length_sum_base_price: u32,
    off_code_sum_base_price: u32,
    /// A formatted dictionary's entropy tables, to seed the first block the way
    /// `ZSTD_rescaleFreqs` does when its Huffman table is `HUF_repeat_valid`.
    dictionary_seed: Option<DictionaryPriceSeed>,
}

/// `baseLLfreqs` from `ZSTD_rescaleFreqs`, the starting distribution for literal-length codes.
const BASE_LL_FREQS: [u32; MAX_LL + 1] = [
    4, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1,
];

/// `baseOFCfreqs` from `ZSTD_rescaleFreqs`, the starting distribution for offset codes.
const BASE_OFF_FREQS: [u32; MAX_OFF + 1] = [
    6, 2, 1, 1, 2, 3, 4, 4, 4, 3, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
];

impl Default for PriceModel {
    fn default() -> Self {
        Self::new()
    }
}

impl PriceModel {
    pub(crate) fn new() -> Self {
        Self {
            price_type: PriceType::Dynamic,
            lit_freq: [0; 256],
            lit_length_freq: [0; MAX_LL + 1],
            match_length_freq: [0; MAX_ML + 1],
            off_code_freq: [0; MAX_OFF + 1],
            lit_sum: 0,
            lit_length_sum: 0,
            match_length_sum: 0,
            off_code_sum: 0,
            compressed_literals: true,
            lit_sum_base_price: 0,
            lit_length_sum_base_price: 0,
            match_length_sum_base_price: 0,
            off_code_sum_base_price: 0,
            dictionary_seed: None,
        }
    }

    /// Install (or clear) the entropy-derived first-block statistics of a formatted dictionary.
    pub(crate) fn set_dictionary_seed(&mut self, seed: Option<DictionaryPriceSeed>) {
        self.dictionary_seed = seed;
    }

    /// `ZSTD_invalidateMatchState`'s "force reset of btopt stats": at every frame boundary the
    /// next block is a first block again, so `ZSTD_rescaleFreqs` re-seeds from zero rather than
    /// scaling the previous frame's counters.
    pub(crate) fn reset_frame(&mut self) {
        self.lit_length_sum = 0;
        self.dictionary_seed = None;
    }

    /// `ZSTD_c_literalCompressionMode == ZSTD_ps_disable`, taken once per frame.
    ///
    /// The four places the reference reads it are all in this type: the price of a literal run
    /// (`ZSTD_rawLiteralsCost`), the base prices (`ZSTD_setBasePrices`), the first-block seeding
    /// (`ZSTD_rescaleFreqs`) and the statistics update (`ZSTD_updateStats`). Setting only the
    /// literals section and not this model would write raw literals while still pricing them by
    /// frequency, which picks different matches and therefore a different frame.
    pub(crate) fn set_compressed_literals(&mut self, enabled: bool) {
        self.compressed_literals = enabled;
    }

    /// `ZSTD_rescaleFreqs`: on the first block, seed the statistics; afterwards, halve them so they
    /// keep fitting. The literal histogram comes from the source itself, the three sequence sections
    /// from the reference's fixed starting distributions.
    pub(crate) fn rescale_freqs(&mut self, src: &[u8], opt_level: u8) {
        self.price_type = PriceType::Dynamic;

        if self.lit_length_sum == 0 {
            if src.len() <= PREDEF_THRESHOLD {
                self.price_type = PriceType::Predef;
            }

            if let Some(seed) = self.dictionary_seed {
                // `if (symbolCosts->huf.repeatMode == HUF_repeat_valid)`: the dictionary's tables
                // price the first block. This branch overrides the predefined scheme of a tiny
                // source, exactly as the reference's assignment does.
                self.price_type = PriceType::Dynamic;
                self.lit_freq = seed.lit_freq;
                if self.compressed_literals {
                    self.lit_sum = self
                        .lit_freq
                        .iter()
                        .fold(0u32, |sum, &freq| sum.wrapping_add(freq));
                }
                self.lit_length_freq = seed.lit_length_freq;
                self.lit_length_sum = self
                    .lit_length_freq
                    .iter()
                    .fold(0u32, |sum, &freq| sum.wrapping_add(freq));
                self.match_length_freq = seed.match_length_freq;
                self.match_length_sum = self
                    .match_length_freq
                    .iter()
                    .fold(0u32, |sum, &freq| sum.wrapping_add(freq));
                self.off_code_freq = seed.off_code_freq;
                self.off_code_sum = self
                    .off_code_freq
                    .iter()
                    .fold(0u32, |sum, &freq| sum.wrapping_add(freq));
            } else {
                // `HIST_count_simple` over the source, then downscale by 8 so the first block does
                // not dominate a whole frame. `base_0possible`: a symbol absent from the source
                // stays zero. `if (compressedLiterals)`: with raw literals there is no histogram
                // to build, and the reference leaves both the frequencies and the sum at zero.
                self.lit_freq = [0; 256];
                if self.compressed_literals {
                    for &byte in src {
                        self.lit_freq[byte as usize] = self.lit_freq[byte as usize].wrapping_add(1);
                    }
                    self.lit_sum = downscale_stats(&mut self.lit_freq, 8, false);
                }

                self.lit_length_freq = BASE_LL_FREQS;
                self.lit_length_sum = BASE_LL_FREQS.iter().sum();

                self.match_length_freq = [1; MAX_ML + 1];
                self.match_length_sum = (MAX_ML as u32) + 1;

                self.off_code_freq = BASE_OFF_FREQS;
                self.off_code_sum = BASE_OFF_FREQS.iter().sum();
            }
        } else {
            // `if (compressedLiterals) optPtr->litSum = ZSTD_scaleStats(...)`: with raw literals the
            // literal statistics are never collected and never scaled.
            if self.compressed_literals {
                self.lit_sum = scale_stats(&mut self.lit_freq, 12);
            }
            self.lit_length_sum = scale_stats(&mut self.lit_length_freq, 11);
            self.match_length_sum = scale_stats(&mut self.match_length_freq, 11);
            self.off_code_sum = scale_stats(&mut self.off_code_freq, 11);
        }

        self.set_base_prices(opt_level);
    }

    /// `ZSTD_setBasePrices`: the per-sum price that each symbol's weight is subtracted from.
    /// `ZSTD_setBasePrices`: the four base prices the per-sequence prices are relative to.
    ///
    /// The reference calls this after every emitted sequence, not only once per block. Skipping it
    /// leaves the bases at the values of the previous segment, and since every price is computed as a
    /// base plus a delta, the whole forward pass then optimises against stale numbers. That showed
    /// up as a divergence that appeared only after the first sequence and then grew.
    /// `ms->opt.litLengthSum`, the reference's "has any block run yet" test.
    ///
    /// It is zero until the first pass accumulates statistics, which is exactly what
    /// `ZSTD_compressBlock_btultra2` checks before deciding to spend a whole extra pass on seeding
    /// them (`zstd_opt.c:1530`). Reading it here rather than keeping a separate flag means the test
    /// cannot disagree with the state the prices are actually computed from.
    pub(crate) fn lit_length_sum(&self) -> u32 {
        self.lit_length_sum
    }

    pub(crate) fn set_base_prices(&mut self, opt_level: u8) {
        // `ZSTD_setBasePrices` guards the literal base with `ZSTD_compressedLiterals` and leaves it
        // stale otherwise. Nothing reads it in that mode - the raw price is eight bits - but the
        // guard is kept so the two stay in step if that ever changes.
        if self.compressed_literals {
            self.lit_sum_base_price = weight(self.lit_sum, opt_level);
        }
        self.lit_length_sum_base_price = weight(self.lit_length_sum, opt_level);
        self.match_length_sum_base_price = weight(self.match_length_sum, opt_level);
        self.off_code_sum_base_price = weight(self.off_code_sum, opt_level);
    }

    /// `ZSTD_rawLiteralsCost`: the cost of the literal bytes alone, without the literal-length
    /// symbol. Literals are priced by their own frequency, floored so one very common byte cannot
    /// make a literal free.
    pub(crate) fn raw_literals_cost(&self, literals: &[u8], opt_level: u8) -> u32 {
        if literals.is_empty() {
            return 0;
        }
        // `if (!ZSTD_compressedLiterals(optPtr)) return (litLength << 3) * BITCOST_MULTIPLIER;`
        // - the check comes before the predefined table, because eight bits a literal is a fact and
        // not an estimate.
        if !self.compressed_literals {
            return (literals.len() as u32 * 8) * BITCOST_MULTIPLIER;
        }
        if self.price_type == PriceType::Predef {
            return (literals.len() as u32 * 6) * BITCOST_MULTIPLIER;
        }
        let mut price = self.lit_sum_base_price.wrapping_mul(literals.len() as u32);
        let lit_price_max = self.lit_sum_base_price.wrapping_sub(BITCOST_MULTIPLIER);
        for &byte in literals {
            let mut lit_price = weight(self.lit_freq[byte as usize], opt_level);
            if lit_price > lit_price_max {
                lit_price = lit_price_max;
            }
            price = price.wrapping_sub(lit_price);
        }
        price
    }

    /// `ZSTD_litLengthPrice`: the cost of the literal-length symbol.
    pub(crate) fn lit_length_price(&self, lit_length: u32, opt_level: u8) -> u32 {
        if self.price_type == PriceType::Predef {
            return weight(lit_length, opt_level);
        }
        let code = ll_code(lit_length);
        (u32::from(LL_BITS[code]) * BITCOST_MULTIPLIER)
            .wrapping_add(self.lit_length_sum_base_price)
            .wrapping_sub(weight(self.lit_length_freq[code], opt_level))
    }

    /// `ZSTD_getMatchPrice`: the cost of the offset and match-length symbols of a sequence.
    ///
    /// `off_base` uses the reference's numbering, where a repeat is 1..3 and a literal offset `o` is
    /// `o + 3`. `opt_level < 2` also charges a handicap for long offsets, to favour decompression
    /// speed.
    pub(crate) fn get_match_price(&self, off_base: u32, match_length: u32, opt_level: u8) -> u32 {
        let off_code = highbit(off_base);
        let ml_base = match_length - 3;

        if self.price_type == PriceType::Predef {
            return weight(ml_base, opt_level) + (16 + off_code) * BITCOST_MULTIPLIER;
        }

        let mut price = off_code.wrapping_mul(BITCOST_MULTIPLIER).wrapping_add(
            self.off_code_sum_base_price
                .wrapping_sub(weight(self.off_code_freq[off_code as usize], opt_level)),
        );
        if opt_level < 2 && off_code >= 20 {
            price = price.wrapping_add((off_code - 19) * 2 * BITCOST_MULTIPLIER);
        }

        let code = ml_code(ml_base);
        price = price
            .wrapping_add(u32::from(ML_BITS[code]) * BITCOST_MULTIPLIER)
            .wrapping_add(
                self.match_length_sum_base_price
                    .wrapping_sub(weight(self.match_length_freq[code], opt_level)),
            );

        // `heuristic : make matches a bit more costly to favor less sequences`
        price.wrapping_add(BITCOST_MULTIPLIER / 5)
    }

    /// The cost of one literal byte, as the forward pass needs it (`LIT_PRICE`).
    pub(crate) fn literal_price(&self, literals: &[u8], at: usize, opt_level: u8) -> u32 {
        self.raw_literals_cost(&literals[at..at + 1], opt_level)
    }

    /// `ZSTD_updateStats`: fold one stored sequence into the statistics, so the next block prices
    /// against what actually came out of this one.
    pub(crate) fn update_stats(
        &mut self,
        ll: u32,
        literals: &[u8],
        off_base: u32,
        match_length: u32,
    ) {
        // `if (ZSTD_compressedLiterals(optPtr))`: with raw literals the frequencies are never fed,
        // so they stay at zero for the whole frame.
        if self.compressed_literals {
            for &byte in literals {
                self.lit_freq[byte as usize] =
                    self.lit_freq[byte as usize].wrapping_add(LITFREQ_ADD);
            }
            self.lit_sum = self
                .lit_sum
                .wrapping_add(literals.len() as u32 * LITFREQ_ADD);
        }

        let ll_code = ll_code(ll);
        self.lit_length_freq[ll_code] = self.lit_length_freq[ll_code].wrapping_add(1);
        self.lit_length_sum = self.lit_length_sum.wrapping_add(1);

        let off_code = highbit(off_base) as usize;
        self.off_code_freq[off_code] = self.off_code_freq[off_code].wrapping_add(1);
        self.off_code_sum = self.off_code_sum.wrapping_add(1);

        let ml_code = ml_code(match_length - 3);
        self.match_length_freq[ml_code] = self.match_length_freq[ml_code].wrapping_add(1);
        self.match_length_sum = self.match_length_sum.wrapping_add(1);
    }

    /// Whether the model is pricing from the predefined scheme rather than statistics.
    #[cfg(test)]
    pub(crate) fn is_predef(&self) -> bool {
        self.price_type == PriceType::Predef
    }

    /// The sums, for tests that pin the seeded state against the reference.
    #[cfg(test)]
    pub(crate) fn sums(&self) -> (u32, u32, u32, u32) {
        (
            self.lit_sum,
            self.lit_length_sum,
            self.match_length_sum,
            self.off_code_sum,
        )
    }

    /// The four base prices, for the same purpose.
    #[cfg(test)]
    pub(crate) fn base_prices(&self) -> (u32, u32, u32, u32) {
        (
            self.lit_sum_base_price,
            self.lit_length_sum_base_price,
            self.match_length_sum_base_price,
            self.off_code_sum_base_price,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    /// `ll_code` must agree with the code the sequence encoder actually writes, over the whole range
    /// a literal length can take in a block. Two implementations of the same table drifting apart is
    /// exactly the kind of divergence that shows up as an unexplained size difference.
    #[test]
    fn the_literal_length_codes_match_the_sequence_encoder() {
        for length in 0..=(1u32 << 17) - 1 {
            let (code, _add, bits) =
                crate::encoding::blocks::compressed::encode_literal_length_for_test(length);
            assert_eq!(
                usize::from(code),
                ll_code(length),
                "литеральная длина {length}"
            );
            assert_eq!(
                bits,
                usize::from(LL_BITS[ll_code(length)]),
                "биты литеральной длины {length}"
            );
        }
    }

    /// Same for match lengths, where the code is over `mlBase = matchLength - 3`.
    #[test]
    fn the_match_length_codes_match_the_sequence_encoder() {
        for match_length in 3..=(1u32 << 17) {
            let (code, _add, bits) =
                crate::encoding::blocks::compressed::encode_match_len_for_test(match_length);
            assert_eq!(
                usize::from(code),
                ml_code(match_length - 3),
                "длина матча {match_length}"
            );
            assert_eq!(
                bits,
                usize::from(ML_BITS[ml_code(match_length - 3)]),
                "биты длины матча {match_length}"
            );
        }
    }

    /// The seeded model on a skewed 4 KiB source, against `ZSTD_rescaleFreqs` in a 1.6.0 build with
    /// the static model exposed. These four numbers are the whole seeding: the literal histogram
    /// downscaled by 8, and the reference's fixed starting distributions for the three sections.
    #[test]
    fn the_seeded_statistics_match_the_reference() {
        let mut src = Vec::new();
        for index in 0..4096 {
            src.push(b"etaoin shrdlu"[index % 13]);
        }
        let mut model = PriceModel::new();
        model.rescale_freqs(&src, 1);
        assert_eq!((26, 40, 53, 53), model.sums(), "суммы после инициализации");
        assert_eq!(
            (1456, 1608, 1712, 1712),
            model.base_prices(),
            "базовые цены"
        );
    }

    /// The price of a literal length, for every code, on that same seeded model. Pinned value for
    /// value because the arithmetic mixes three tables and a subtraction that is easy to invert.
    #[test]
    fn the_literal_length_prices_match_the_reference() {
        let mut src = Vec::new();
        for index in 0..4096 {
            src.push(b"etaoin shrdlu"[index % 13]);
        }
        let mut model = PriceModel::new();
        model.rescale_freqs(&src, 1);

        // From the reference's `ZSTD_litLengthPrice` loop over 0..=MaxLL.
        let expected: [u32; MAX_LL + 1] = [
            776, 968, 1096, 1096, 1096, 1096, 1096, 1096, 1096, 1096, 1096, 1096, 1096, 1096, 1096,
            1096, 1352, 1352, 1352, 1352, 1352, 1352, 1352, 1352, 1608, 1608, 1608, 1608, 1608,
            1608, 1608, 1608, 1864, 1864, 1864, 1864,
        ];
        for (length, want) in expected.iter().enumerate() {
            assert_eq!(
                *want,
                model.lit_length_price(length as u32, 1),
                "цена литеральной длины {length}"
            );
        }
    }

    /// Match prices, including the two things that make them easy to get wrong: the `optLevel` picks
    /// the weight function (`btopt` whole bits, `btultra` fractional), and `optLevel < 2` charges a
    /// handicap for offsets from code 20 up. Pinned against a 1.6.0 build at both levels.
    #[test]
    fn the_match_prices_match_the_reference() {
        let mut src = Vec::new();
        for index in 0..4096 {
            src.push(b"etaoin shrdlu"[index % 13]);
        }
        let mut model = PriceModel::new();
        model.rescale_freqs(&src, 1);

        let at_one: [(u32, u32, u32); 7] = [
            (1, 4, 2003),
            (2, 4, 2579),
            (4, 4, 2963),
            (8, 19, 3219),
            (256, 100, 5459),
            (1000, 500, 6547),
            (2097153, 500, 10899),
        ];
        for (off_base, match_length, want) in at_one {
            assert_eq!(
                want,
                model.get_match_price(off_base, match_length, 1),
                "цена матча offBase={off_base} ml={match_length} при optLevel 1"
            );
        }

        // `ZSTD_setBasePrices` also takes the level, so a model seeded at level 1 cannot be asked for
        // level-0 prices: its base prices were computed with the other weight function.
        let mut whole_bits = PriceModel::new();
        whole_bits.rescale_freqs(&src, 0);
        let at_zero: [(u32, u32, u32); 3] = [(1, 4, 1843), (256, 100, 5171), (2097153, 500, 10547)];
        for (off_base, match_length, want) in at_zero {
            assert_eq!(
                want,
                whole_bits.get_match_price(off_base, match_length, 0),
                "цена матча offBase={off_base} ml={match_length} при optLevel 0"
            );
        }
    }

    /// A small source switches the model to the predefined scheme, where a literal costs six bits and
    /// a match pays a fixed sixteen-bit offset. That branch is otherwise unreachable from any test
    /// that compresses a real block.
    #[test]
    fn a_tiny_source_uses_the_predefined_prices() {
        let mut model = PriceModel::new();
        model.rescale_freqs(b"12345678", 1);
        assert!(model.is_predef());
        assert_eq!(
            6 * BITCOST_MULTIPLIER,
            model.raw_literals_cost(b"a", 1),
            "литерал в predefined-схеме"
        );
        assert_eq!(
            4608,
            model.raw_literals_cost(b"abc", 1),
            "три литерала по шесть бит"
        );
        assert_eq!(
            // weight(mlBase = 5, opt 1) = 896, plus (16 + highbit(5) = 2) * 256.
            5504,
            model.get_match_price(5, 8, 1),
            "цена матча в predefined-схеме: weight(mlBase) + (16 + offCode)"
        );
    }

    /// The two weight functions differ, and `optLevel` alone selects between them. `btopt` (level 0)
    /// prices in whole bits, `btultra` (2) with a fraction, on identical statistics.
    #[test]
    fn the_optimisation_level_selects_the_weight_function() {
        assert_eq!(0, bit_weight(0));
        assert_eq!(BITCOST_MULTIPLIER, bit_weight(1));
        assert_eq!(256, frac_weight(0), "stat 0 -> stat+1 = 1 -> 1<<8");
        assert_eq!(512, frac_weight(1), "stat 1 -> stat+1 = 2 -> 256 + 256");
        assert_eq!(bit_weight(9), 3 * BITCOST_MULTIPLIER);
        assert_eq!(frac_weight(9), 3 * BITCOST_MULTIPLIER + ((10 << 8) >> 3));
    }
    /// The dictionary's entropy tables are the first block's model, and they override even the
    /// predefined scheme a tiny source would otherwise select. The seed is built here by hand so
    /// the four sections can be checked one by one; `from_entropy` is exercised by the formatted
    /// dictionary frame tests.
    #[test]
    fn a_dictionary_seed_replaces_all_four_first_block_tables() {
        let mut seed = DictionaryPriceSeed {
            lit_freq: [0; 256],
            lit_length_freq: [0; MAX_LL + 1],
            match_length_freq: [0; MAX_ML + 1],
            off_code_freq: [0; MAX_OFF + 1],
        };
        seed.lit_freq[b'a' as usize] = 7;
        seed.lit_freq[b'b' as usize] = 3;
        seed.lit_length_freq[2] = 5;
        seed.match_length_freq[9] = 11;
        seed.off_code_freq[4] = 13;

        let mut model = PriceModel::new();
        model.set_dictionary_seed(Some(seed));
        // Four bytes would select the predefined table without a seed; the seed must win.
        model.rescale_freqs(b"abab", 1);
        assert!(!model.is_predef(), "словарные таблицы отменяют predefined");
        assert_eq!((10, 5, 11, 13), model.sums(), "суммы четырёх секций");
        // The literal histogram is the seed's exactly: `a` six bits, `b` eight bits, after the
        // base price is recomputed from these sums.
        let expected_base = super::weight(model.sums().0, 1);
        assert_eq!(expected_base, model.base_prices().0);

        // And the seed is consumed by the first block: `reset_frame` clears it, so the next frame
        // builds its histogram from its own source.
        model.reset_frame();
        model.rescale_freqs(b"abab", 1);
        assert_eq!(
            2,
            model.sums().0,
            "второй кадр считает литералы сам: два разных символа после даунскейла"
        );
    }

    /// Raw literals are priced at eight bits each and are never folded into the histogram. The
    /// branch is a setting rather than data, so a test that only compresses text cannot reach it.
    #[test]
    fn raw_literals_bypass_the_histogram_in_cost_and_update() {
        let mut model = PriceModel::new();
        model.set_compressed_literals(false);
        model.rescale_freqs(b"etaoin shrdlu", 1);
        assert_eq!(0, model.sums().0, "сырые литералы не наполняют гистограмму");
        assert_eq!(
            3 * 8 * BITCOST_MULTIPLIER,
            model.raw_literals_cost(b"abc", 1),
            "сырой литерал стоит восемь бит"
        );

        let before = model.sums();
        model.update_stats(4, b"abc", 5, 7);
        assert_eq!(0, model.sums().0, "update_stats не считает сырые литералы");
        // The three sequence sections still move: the flag is about literals only.
        assert_eq!(before.1 + 1, model.sums().1);
        assert_eq!(before.2 + 1, model.sums().2);
        assert_eq!(before.3 + 1, model.sums().3);

        // A dynamic model with compressed literals does charge the histogram, for contrast.
        let mut compressed = PriceModel::new();
        compressed.rescale_freqs(b"etaoin shrdlu", 1);
        let before = compressed.sums().0;
        compressed.update_stats(4, b"abc", 5, 7);
        assert_eq!(before + 3 * LITFREQ_ADD, compressed.sums().0);
    }

    /// The non-predefined literal-length price is a table lookup plus a base-price delta; every
    /// code is visited so a wrong table entry cannot hide behind the few lengths a frame emits.
    #[test]
    fn every_literal_length_price_is_the_table_lookup_plus_the_base() {
        let mut model = PriceModel::new();
        model.rescale_freqs(b"etaoin shrdlu", 1);
        assert!(!model.is_predef());
        for length in 0..=MAX_LL as u32 {
            let code = ll_code(length);
            let expected = (u32::from(LL_BITS[code]) * BITCOST_MULTIPLIER)
                .wrapping_add(model.base_prices().1)
                .wrapping_sub(super::weight(model.lit_length_freq[code], 1));
            assert_eq!(
                expected,
                model.lit_length_price(length, 1),
                "цена литеральной длины {length}"
            );
        }
    }

    /// `ZSTD_freqFromBitCost` at both guards and the arithmetic between them. The two conditions
    /// (`bit_cost > 0`, `bit_cost < scale_log`) and the shift are all boundary-sensitive: zero and
    /// the scale itself are the floor of one, an unreachable cost is still one, and every cost
    /// strictly between them is a distinct power of two. Both production scales (10 and 11) are
    /// pinned alongside a small scale so the arithmetic is not just a table of two rows.
    #[test]
    fn freq_from_bit_cost_is_a_power_of_two_below_the_scale_and_one_at_the_edges() {
        let golden: [(u32, u32, u32); 18] = [
            (0, 10, 1),
            (1, 10, 512),
            (2, 10, 256),
            (5, 10, 32),
            (8, 10, 4),
            (9, 10, 2),
            (10, 10, 1),
            (11, 10, 1),
            (u32::MAX, 10, 1),
            (0, 11, 1),
            (1, 11, 1024),
            (5, 11, 64),
            (10, 11, 2),
            (11, 11, 1),
            (12, 11, 1),
            (u32::MAX, 11, 1),
            (1, 2, 2),
            (2, 2, 1),
        ];
        for (bit_cost, scale_log, want) in golden {
            assert_eq!(
                want,
                freq_from_bit_cost(bit_cost, scale_log),
                "freq_from_bit_cost({bit_cost}, {scale_log})"
            );
            assert_ne!(
                0,
                freq_from_bit_cost(bit_cost, scale_log),
                "нулевая частота недопустима: {bit_cost}, {scale_log}"
            );
        }
    }

    /// `LL_Code` and `ML_Code` at their table limits and the first value above, where `code` hands
    /// over from the table to the logarithm. Both limits agree with the logarithm by construction;
    /// pinning the exact values still catches an off-by-one in either side of the handover.
    #[test]
    fn the_length_codes_at_the_table_limits_match_the_reference_values() {
        assert_eq!(0, ll_code(0));
        assert_eq!(15, ll_code(15));
        assert_eq!(16, ll_code(16));
        assert_eq!(24, ll_code(63));
        assert_eq!(25, ll_code(64));

        assert_eq!(0, ml_code(0));
        assert_eq!(31, ml_code(31));
        assert_eq!(32, ml_code(32));
        assert_eq!(42, ml_code(127));
        assert_eq!(43, ml_code(128));
    }

    /// `litLengthSum` is the "has any block run yet" test and is read outside this module, so it
    /// must reflect the seeded sum, every `updateStats` increment, and the frame reset rather than
    /// merely being zero.
    #[test]
    fn lit_length_sum_tracks_seeding_updates_and_the_frame_reset() {
        let mut model = PriceModel::new();
        assert_eq!(0, model.lit_length_sum(), "до первого блока");

        model.rescale_freqs(b"etaoin shrdlu", 1);
        assert_eq!(40, model.lit_length_sum(), "сумма базового распределения");
        assert_eq!(model.sums().1, model.lit_length_sum());

        model.update_stats(4, b"", 5, 7);
        assert_eq!(41, model.lit_length_sum(), "после одной последовательности");
        assert_eq!(model.sums().1, model.lit_length_sum());

        model.reset_frame();
        assert_eq!(0, model.lit_length_sum(), "после сброса кадра");
    }

    /// `rawLiteralsCost` on a dynamic model: a dominant byte is clamped to one bit below the
    /// literal base price, while a byte absent from the histogram pays the unclamped weight. The
    /// clamp is what stops a frequent literal from becoming free; without it the cost of `a` is 0.
    #[test]
    fn raw_literal_cost_clamps_the_dominant_byte_and_prices_an_absent_byte() {
        let src = alloc::vec![b'a'; 4096];
        for opt_level in [0u8, 1] {
            let mut model = PriceModel::new();
            model.rescale_freqs(&src, opt_level);
            assert!(!model.is_predef(), "4096 байт не predefined");

            assert_eq!(0, model.raw_literals_cost(b"", opt_level));
            assert_eq!(
                256,
                model.raw_literals_cost(b"a", opt_level),
                "доминирующий литерал упирается в пол в один бит, optLevel {opt_level}"
            );
            assert_eq!(
                if opt_level == 0 { 1024 } else { 1056 },
                model.raw_literals_cost(b"b", opt_level),
                "отсутствующий в гистограмме литерал платит полный вес, optLevel {opt_level}"
            );
            assert_eq!(
                3 * 256,
                model.raw_literals_cost(b"aaa", opt_level),
                "три ограниченных литерала, optLevel {opt_level}"
            );
        }
    }

    /// `getMatchPrice` at `optLevel == 2`: the long-offset handicap is only for `optLevel < 2`,
    /// while code 19 and below are identical at levels 1 and 2 on the same seeded model. The
    /// boundary values at codes 19, 20 and 21 pin that the code-20 jump appears only at level 1.
    #[test]
    fn the_long_offset_handicap_disappears_at_opt_level_two() {
        let mut src = Vec::new();
        for index in 0..4096 {
            src.push(b"etaoin shrdlu"[index % 13]);
        }
        let mut at_two = PriceModel::new();
        at_two.rescale_freqs(&src, 2);
        let mut at_one = PriceModel::new();
        at_one.rescale_freqs(&src, 1);

        let golden: [(u32, u32, u32, u32); 5] = [
            // (off_base, match_length, price at level 1, price at level 2)
            (1 << 19, 100, 8595, 8595),
            (1 << 20, 4, 8083, 7571),
            (1 << 20, 100, 9363, 8851),
            (2097153, 500, 10899, 9875),
            (1 << 21, 100, 10131, 9107),
        ];
        for (off_base, match_length, want_one, want_two) in golden {
            assert_eq!(
                want_one,
                at_one.get_match_price(off_base, match_length, 1),
                "цена матча уровня 1: offBase={off_base} ml={match_length}"
            );
            assert_eq!(
                want_two,
                at_two.get_match_price(off_base, match_length, 2),
                "цена матча уровня 2: offBase={off_base} ml={match_length}"
            );
        }
    }
}
