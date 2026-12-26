#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    /// The same input as the reference harness: `state = state * 1103515245 + 12345`,
    /// `byte = (state >> 16) & 0xff`, from `state = 12345`.
    fn lcg_input(len: usize) -> Vec<u8> {
        let mut state: u32 = 12345;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            out.push(((state >> 16) & 0xff) as u8);
        }
        out
    }

    /// Split points must be the reference's, not merely plausible ones. The expected values come
    /// from a harness that calls the reference's own `ZSTD_ldm_gear_reset` and `ZSTD_ldm_gear_feed`
    /// on this input with the parameters level 3 gets from `--long=18`; a single wrong word in
    /// `GEAR_TABLE` or a wrong shift in `stop_mask` moves every one of them.
    #[test]
    fn gear_splits_match_the_reference() {
        let data = lcg_input(4096);
        let mut params = LdmParams {
            window_log: 18,
            hash_log: 11,
            hash_rate_log: 7,
            min_match_length: 64,
            bucket_size_log: 4,
        };
        // `adjust` must leave these alone: they are what it would derive.
        params.adjust(2);
        assert_eq!(
            LdmParams {
                window_log: 18,
                hash_log: 11,
                hash_rate_log: 7,
                min_match_length: 64,
                bucket_size_log: 4,
            },
            params
        );

        let mut hash = GearHash::new(&params);
        hash.reset(&data[..params.min_match_length as usize]);
        let mut splits = [0usize; LDM_BATCH_SIZE];
        let mut pos = params.min_match_length as usize;
        let mut collected: Vec<usize> = Vec::new();
        while pos < data.len() {
            let (hashed, count) = hash.feed(&data[pos..], &mut splits);
            for &split in &splits[..count] {
                collected.push(pos + split);
            }
            if hashed == 0 {
                break;
            }
            pos += hashed;
        }

        assert_eq!(32, collected.len(), "split count");
        assert_eq!(
            vec![
                708, 712, 995, 1028, 1113, 1141, 1167, 1204, 1522, 1688, 1790, 1850, 2071, 2098,
                2290, 2434
            ],
            collected[..16].to_vec()
        );
    }

    /// The same 16 KiB input as the reference harness: 512 bytes of LCG, then each byte copied
    /// from 512 back with bit 6 flipped for the first eight bytes of every 4096.
    fn repeating_input(n: usize) -> Vec<u8> {
        let mut state: u32 = 999;
        let mut out = vec![0u8; n];
        for i in 0..n {
            if i < 512 {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                out[i] = ((state >> 16) & 0xff) as u8;
            } else {
                let flip = if i % 4096 < 8 { 0x40 } else { 0x00 };
                out[i] = out[i - 512] ^ flip;
            }
        }
        out
    }

    /// Sequences must be the reference's own, from `ZSTD_ldm_generateSequences` in a harness linked
    /// against `libzstd.a`. The offsets are the interesting part: 512 for the near repeats and
    /// 8192 once the whole 8 KiB period lines up, which is well outside the level's 256 KiB
    /// window only in the larger cases but already beyond what a 512-byte matcher would find.
    #[test]
    fn sequences_match_the_reference() {
        let data = repeating_input(16384);
        let params = LdmParams {
            window_log: 18,
            hash_log: 11,
            hash_rate_log: 7,
            min_match_length: 64,
            bucket_size_log: 4,
        };
        let mut state = LdmState::new(params);
        let seqs = state.generate(&data, 0, 0, data.len());

        let got: Vec<(u32, u32, u32)> = seqs
            .iter()
            .map(|s| (s.lit_length, s.match_length, s.offset))
            .collect();
        assert_eq!(vec![(512, 3584, 512), (8, 4088, 512), (0, 8192, 8192)], got);
    }

    /// `ZSTD_ldm_adjustParameters` on the rows `--long` actually starts from: the split rate comes
    /// from the strategy, the minimum length halves at `btultra` and above.
    #[test]
    fn parameters_follow_the_reference() {
        let mut dfast = LdmParams::new(18);
        dfast.adjust(2);
        assert_eq!(7, dfast.hash_rate_log);
        assert_eq!(11, dfast.hash_log);
        assert_eq!(64, dfast.min_match_length);
        assert_eq!(4, dfast.bucket_size_log);

        let mut btultra2 = LdmParams::new(27);
        btultra2.adjust(9);
        // 7 - 9/3 = 4
        assert_eq!(4, btultra2.hash_rate_log);
        assert_eq!(23, btultra2.hash_log);
        assert_eq!(32, btultra2.min_match_length);
        assert_eq!(8, btultra2.bucket_size_log);
    }
}
