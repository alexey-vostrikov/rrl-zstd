#[cfg(test)]
mod tests {
    use super::*;

    fn compress_gzip(payload: &[u8], level: u8) -> Vec<u8> {
        crate::encoding::deflate::Deflater::new(i32::from(level))
            .unwrap()
            .compress(payload)
    }

    fn gzip_round_trip(payload: &[u8], level: u8) {
        let compressed = crate::encoding::deflate::Deflater::new(i32::from(level))
            .unwrap()
            .compress(payload);
        let member = crate::encoding::gzip::wrap(level, &compressed, payload);
        assert_eq!(payload, decompress(&member).unwrap().as_slice());
    }

    #[test]
    fn our_gzip_round_trips_at_every_level() {
        let payload: Vec<u8> = b"the quick brown fox jumps over the lazy dog\n".repeat(40);
        for level in 1..=9u8 {
            gzip_round_trip(&payload, level);
        }
    }

    #[test]
    fn an_empty_payload_round_trips() {
        gzip_round_trip(b"", 6);
    }

    #[test]
    fn incompressible_data_round_trips_through_stored_blocks() {
        // Deterministic noise: deflate falls back to stored blocks, which exercise the
        // LEN/NLEN path and the byte alignment around it.
        let payload: Vec<u8> = (0..40_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        gzip_round_trip(&payload, 1);
    }

    #[test]
    fn two_members_are_both_decoded() {
        let first = b"first".as_slice();
        let second = b"second".as_slice();
        let mut bytes = crate::encoding::gzip::wrap(6, &compress_gzip(first, 6), first);
        bytes.extend_from_slice(&crate::encoding::gzip::wrap(
            6,
            &compress_gzip(second, 6),
            second,
        ));
        assert_eq!(b"firstsecond", decompress(&bytes).unwrap().as_slice());
    }

    #[test]
    fn a_damaged_trailer_crc_is_refused() {
        let payload = b"checksummed".as_slice();
        let mut member = crate::encoding::gzip::wrap(6, &compress_gzip(payload, 6), payload);
        let last = member.len() - 8;
        member[last] ^= 0xff;
        assert!(matches!(
            decompress(&member),
            Err(Error::IncorrectDataCheck { .. })
        ));
    }

    #[test]
    fn a_damaged_trailer_size_is_refused() {
        let payload = b"sized".as_slice();
        let mut member = crate::encoding::gzip::wrap(6, &compress_gzip(payload, 6), payload);
        let last = member.len() - 4;
        member[last] ^= 0x01;
        assert!(matches!(
            decompress(&member),
            Err(Error::IncorrectLengthCheck { .. })
        ));
    }

    #[test]
    fn a_truncated_member_is_refused() {
        let payload = b"truncate me".as_slice();
        let member = crate::encoding::gzip::wrap(6, &compress_gzip(payload, 6), payload);
        for cut in [1usize, 5, 12, 20] {
            let shortened = &member[..member.len() - cut];
            assert!(decompress(shortened).is_err(), "cut by {} decoded", cut);
        }
    }

    #[test]
    fn not_a_member_is_refused() {
        assert!(matches!(
            decompress(b"\x1f\x8b\x00\x00\0\0\0\0\0\0"),
            Err(Error::UnknownMethod { .. })
        ));
        assert!(matches!(
            decompress(b"\x00\x00"),
            Err(Error::IncorrectHeader)
        ));
    }

    #[test]
    fn the_magic_is_recognised() {
        assert!(starts_with_frame(b"\x1f\x8b"));
        assert!(!starts_with_frame(b"\x1f"));
        assert!(!starts_with_frame(b"\x28\xb5"));
    }
}
