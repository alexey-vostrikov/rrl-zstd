#[cfg(test)]
mod tests {
    use super::*;

    /// The fixed literal/length code from RFC 1951: 288 lengths, 8/9/7/8 bits in four runs.
    fn fixed_lens() -> alloc::vec::Vec<u16> {
        let mut lens = alloc::vec![8u16; 288];
        for len in lens.iter_mut().take(256).skip(144) {
            *len = 9;
        }
        for len in lens.iter_mut().take(280).skip(256) {
            *len = 7;
        }
        lens
    }

    #[test]
    fn the_fixed_tables_build_and_decode_known_symbols() {
        let table = build(Kind::Lens, &fixed_lens(), 9, false).unwrap();
        assert_eq!(9, table.bits);
        // Symbol 256 (end of block) has the 7-bit code 0000000, which at index 0 is the entry.
        let entry = table.entries[0];
        assert_eq!(32 + 64, entry.op);
        assert_eq!(7, entry.bits);
    }

    #[test]
    fn an_over_subscribed_set_is_refused() {
        // Three one-bit codes cannot all exist.
        assert!(build(Kind::Codes, &[1, 1, 1], 7, false).is_err());
    }

    #[test]
    fn an_incomplete_set_is_refused_for_a_length_code() {
        // One code of length 2 leaves three of the four slots empty.
        assert!(build(Kind::Lens, &[2, 0, 0], 9, false).is_err());
    }

    #[test]
    fn a_single_one_bit_code_is_allowed_for_distances() {
        // The degenerate distance code the format allows: one symbol, one bit, the other slot
        // marked invalid so a stream using it fails at decode time.
        let table = build(Kind::Dists, &[1, 0], 6, false).unwrap();
        assert_eq!(1, table.bits);
        assert_eq!(2, table.entries.len());
        assert_eq!(Code::INVALID.op, table.entries[1].op);
    }

    #[test]
    fn no_symbols_builds_a_table_that_fails_every_decode() {
        let table = build(Kind::Dists, &[0, 0], 6, false).unwrap();
        assert_eq!(1, table.bits);
        assert_eq!(2, table.entries.len());
        assert!(table.entries.iter().all(|entry| entry.op == 64));
    }
}
