#[cfg(test)]
mod tests {
    use super::*;

    /// A single-segment frame whose header states `fcs` and whose only block is an empty raw one.
    /// This is the shape of the reference's `overflow1.zst`/`overflow2.zst`.
    fn frame_with_fcs(fcs: u64) -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0xe0];
        frame.extend_from_slice(&fcs.to_le_bytes());
        frame.extend_from_slice(&[0x01, 0x00, 0x00]);
        frame
    }

    /// The script's four-byte raw frame: descriptor 0x20, one-byte size 4, raw last block.
    fn four_byte_frame() -> Vec<u8> {
        vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x04, 0x21, 0x00, 0x00]
            .into_iter()
            .chain([b'A'; 4])
            .collect()
    }

    fn skippable(payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x50, 0x2a, 0x4d, 0x18];
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn frame_sizes_sum_and_skippables_contribute_zero() {
        let mut input = skippable(&[0u8; 16]);
        input.extend_from_slice(&four_byte_frame());
        assert_eq!(4, find_decompressed_size(&input).expect("a known size"));

        let mut two = four_byte_frame();
        two.extend_from_slice(&four_byte_frame());
        assert_eq!(8, find_decompressed_size(&two).expect("two frames"));
    }

    /// A frame without a content-size field is the reference's `ZSTD_CONTENTSIZE_UNKNOWN`.
    #[test]
    fn a_frame_without_a_size_is_refused() {
        let input = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x00, 0x01, 0x00, 0x00];
        let error = find_decompressed_size(&input).unwrap_err();
        assert_eq!(32, error.code);
        assert_eq!(
            "Decompressed size cannot be determined: cannot benchmark",
            error.message
        );
    }

    #[test]
    fn truncated_input_is_an_assessment_error() {
        let mut input = frame_with_fcs(4);
        input.truncate(input.len() - 1);
        let error = find_decompressed_size(&input).unwrap_err();
        assert_eq!(32, error.code);
        assert_eq!(
            "Error while trying to assess decompressed size: data may be invalid",
            error.message
        );
    }

    /// The sum is checked before it is added: `overflow1.zst` alone is representable, the second
    /// frame pushes the total past `usize::MAX`.
    #[test]
    fn a_decoded_size_sum_overflow_is_refused_before_it_is_added() {
        let first = frame_with_fcs(u64::MAX - 255);
        let second = frame_with_fcs(272);
        let mut buffer = first.clone();
        buffer.extend_from_slice(&second);

        let options = Options {
            quiet: 2,
            ..Options::default()
        };
        let error = bench_decode_only(&options, &buffer, &[first.len(), second.len()], "two files")
            .unwrap_err();
        assert_eq!(32, error.code);
        assert_eq!(
            "decompressed size is too large for local system",
            error.message
        );
    }

    /// A zero decoded size is the reference's zero-capacity decode, which fails as Error 30.
    #[test]
    fn zero_output_capacity_is_a_decompression_error() {
        let empty = frame_with_fcs(0);
        let options = Options {
            quiet: 2,
            ..Options::default()
        };
        let error = bench_decode_only(&options, &empty, &[empty.len()], "empty").unwrap_err();
        assert_eq!(30, error.code);
        assert_eq!("decompression error", error.message);
    }

    #[test]
    fn a_known_size_decodes_into_exactly_that_much() {
        let frame = four_byte_frame();
        let options = Options {
            quiet: 2,
            ..Options::default()
        };
        bench_decode_only(&options, &frame, &[frame.len()], "raw").expect("four bytes decode");
    }
}
