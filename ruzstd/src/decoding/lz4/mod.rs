#[cfg(test)]
mod tests {
    use super::*;

    /// A block made of literal bytes only: token with the length in the high nibble (and a 255-chain
    /// when she needs it), then the bytes. Valid by construction - it ends with literals and no
    /// sequence starts near the end.
    fn literal_only(bytes: &[u8]) -> Vec<u8> {
        let mut block = Vec::new();
        let len = bytes.len();
        if len >= RUN_MASK {
            block.push((RUN_MASK as u8) << 4);
            let mut rest = len - RUN_MASK;
            while rest >= 255 {
                block.push(255);
                rest -= 255;
            }
            block.push(rest as u8);
        } else {
            block.push((len as u8) << 4);
        }
        block.extend_from_slice(bytes);
        block
    }

    #[test]
    fn a_literal_only_block_round_trips() {
        let input = b"the quick brown fox jumps over the lazy dog, and then some more text";
        let block = literal_only(input);
        let mut out = vec![0u8; input.len()];
        assert_eq!(Ok(input.len()), decompress_block(&block, &mut out));
        assert_eq!(input, out.as_slice());
    }

    #[test]
    fn an_empty_block_is_the_single_zero_byte() {
        let mut out = [0u8; 1];
        assert_eq!(Ok(0), decompress_block(&[0], &mut out));
        // Empty input is not the empty block.
        assert!(decompress_block(&[], &mut out).is_err());
        // And a size-zero output buffer only accepts the empty block.
        assert_eq!(Ok(0), decompress_block(&[0], &mut []));
        assert!(decompress_block(&[0x10], &mut []).is_err());
    }

    #[test]
    fn a_match_repeats_when_it_overlaps() {
        // "ab" then a match of length 8 at distance 2: ab + ababababab
        // token: literals 2, match length 8 - 4 = 4
        let block = vec![
            0x24, b'a', b'b', 0x02, 0x00, // offset 2
            // final literal run of 5 bytes
            0x50, b'!', b'!', b'!', b'!', b'!',
        ];
        let mut out = vec![0u8; 32];
        let n = decompress_block(&block, &mut out).unwrap();
        assert_eq!(b"ababababab!!!!!", &out[..n]);
    }

    #[test]
    fn an_offset_of_zero_is_refused() {
        // One literal, then offset 0 - which the format does not define and the reference would
        // read as "copy from the write position". Enough trailing bytes keep the block from
        // ending before the offset is reached.
        let block = vec![
            0x10, b'x', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50, b'a', b'a', b'a', b'a', b'a',
        ];
        let mut out = vec![0u8; 64];
        assert!(matches!(
            decompress_block(&block, &mut out),
            Err(Error::OffsetOutsideBuffers { offset: 0, .. })
        ));
    }

    #[test]
    fn an_offset_past_the_block_is_refused() {
        // One literal, then offset 5 with a single byte decoded, then enough bytes to keep the
        // block from ending before the offset is read.
        let block = vec![
            0x10, b'x', 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50, b'a', b'a', b'a', b'a', b'a',
        ];
        let mut out = vec![0u8; 64];
        assert!(matches!(
            decompress_block(&block, &mut out),
            Err(Error::OffsetOutsideBuffers { offset: 5, .. })
        ));
    }

    #[test]
    fn a_match_ending_in_the_last_bytes_is_refused() {
        // One literal, offset 1, and a match long enough to run into the last five bytes of the
        // output - the format reserves those for literals, and a decoder that let a match write
        // there would accept a block the reference never writes.
        let block = vec![
            0x1f, b'x', 0x01, 0x00, 0x05, // token, literal, offset 1, length chain (+5)
            0x50, b'a', b'a', b'a', b'a', b'a',
        ];
        let mut out = vec![0u8; 26];
        assert_eq!(Err(Error::Malformed), decompress_block(&block, &mut out));
    }

    #[test]
    fn output_smaller_than_the_block_is_refused() {
        let input = b"0123456789abcdef";
        let block = literal_only(input);
        let mut out = vec![0u8; 8];
        assert!(matches!(
            decompress_block(&block, &mut out),
            Err(Error::Malformed | Error::OutputTooSmall { .. })
        ));
    }

    #[test]
    fn a_dictionary_match_reaches_into_the_dictionary() {
        // Dictionary "hello"; block: no literals, offset 5, match length nibble 4 -> 8 bytes.
        // The first five come from the dictionary, the rest repeats from the block's own start -
        // which is exactly the split `LZ4_decompress_generic` makes between its two copies.
        let dict = b"hello";
        let block = vec![
            0x04, 0x05, 0x00, // token: 0 literals, match length 4 + MINMATCH
            0x50, b'Z', b'Z', b'Z', b'Z', b'Z',
        ];
        let mut out = vec![0u8; 16];
        let n = decompress_block_using_dict(&block, &mut out, dict).unwrap();
        assert_eq!(b"hellohelZZZZZ", &out[..n]);
    }

    #[test]
    fn a_frame_magic_is_recognised_and_other_bytes_are_not() {
        assert!(starts_with_frame(&MAGIC));
        assert!(starts_with_frame(&LEGACY_MAGIC));
        assert!(starts_with_frame(&[0x50, 0x2a, 0x4d, 0x18]));
        assert!(starts_with_frame(&[0x5f, 0x2a, 0x4d, 0x18]));
        // The skippable range starts at 0x50 and ends at 0x5f.
        assert!(!starts_with_frame(&[0x60, 0x2a, 0x4d, 0x18]));
        assert!(!starts_with_frame(&[0x28, 0xb5, 0x2f, 0xfd]));
        assert!(!starts_with_frame(&[0x04, 0x22]));
    }

    #[test]
    fn a_truncated_frame_is_reported_not_a_panic() {
        let mut frame = MAGIC.to_vec();
        frame.extend_from_slice(&[0x64, 0x40]);
        assert!(matches!(
            decompress(&frame),
            Err(Error::TruncatedInput { .. })
        ));
    }

    #[test]
    fn a_bad_magic_is_named() {
        let bytes = [0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0];
        assert!(matches!(
            decompress(&bytes),
            Err(Error::NotAFrame { magic: 0xefbeadde })
        ));
    }
}
