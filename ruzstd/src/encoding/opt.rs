    #[cfg(test)]
    pub(crate) fn is_predef(&self) -> bool {
        self.price_type == PriceType::Predef
    }
    #[cfg(test)]
    pub(crate) fn sums(&self) -> (u32, u32, u32, u32) {
        (
            self.lit_sum,
            self.lit_length_sum,
            self.match_length_sum,
            self.off_code_sum,
        )
    }
    #[cfg(test)]
    pub(crate) fn base_prices(&self) -> (u32, u32, u32, u32) {
        (
            self.lit_sum_base_price,
            self.lit_length_sum_base_price,
            self.match_length_sum_base_price,
            self.off_code_sum_base_price,
        )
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
                "literal length {length}"
            );
            assert_eq!(
                bits,
                usize::from(LL_BITS[ll_code(length)]),
                "literal length bits {length}"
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
                "match length {match_length}"
            );
            assert_eq!(
                bits,
                usize::from(ML_BITS[ml_code(match_length - 3)]),
                "match length bits {match_length}"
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
        assert_eq!((26, 40, 53, 53), model.sums(), "sums after initialization");
        assert_eq!(
            (1456, 1608, 1712, 1712),
            model.base_prices(),
            "base prices"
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
                "literal length price {length}"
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
                "match price offBase={off_base} ml={match_length} at optLevel 1"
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
                "match price offBase={off_base} ml={match_length} at optLevel 0"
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
            "literal in predefined scheme"
        );
        assert_eq!(
            4608,
            model.raw_literals_cost(b"abc", 1),
            "three literals of six bits"
        );
        assert_eq!(
            // weight(mlBase = 5, opt 1) = 896, plus (16 + highbit(5) = 2) * 256.
            5504,
            model.get_match_price(5, 8, 1),
            "match price in predefined scheme: weight(mlBase) + (16 + offCode)"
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
}
