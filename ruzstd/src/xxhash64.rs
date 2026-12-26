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
