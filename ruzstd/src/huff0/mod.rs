/// Huffman coding is a method of encoding where symbols are assigned a code,
/// and more commonly used symbols get shorter codes, and less commonly
/// used symbols get longer codes. Codes are prefix free, meaning no two codes
/// will start with the same sequence of bits.
mod huff0_decoder;
pub use huff0_decoder::*;
pub mod huff0_encoder;

/// Only needed for testing.
///
/// Encodes the data with a table built from that data
/// Decodes the result again by first decoding the table and then the data
/// Asserts that the decoded data equals the input.
///
/// Returns the number of symbols that were round-tripped, and `0` for the inputs the
/// helper deliberately declines (shorter than two bytes, a single repeated byte, a table
/// the encoder cannot describe). The count is what lets a caller assert that a case was
/// actually exercised: with the plain `()` return, every early exit here is invisible and
/// a mutation that turns "round-trip this" into "do nothing" keeps the suite green.
#[cfg(any(test, feature = "fuzz_exports"))]
pub fn round_trip(data: &[u8]) -> usize {
    use crate::bit_io::{BitReaderReversed, BitWriter};
    use alloc::vec::Vec;

    if data.len() < 2 {
        return 0;
    }
    if data.iter().all(|x| *x == data[0]) {
        return 0;
    }
    let mut writer = BitWriter::new();
    let encoder_table = huff0_encoder::HuffmanTable::build_from_data(data);
    let mut encoder = huff0_encoder::HuffmanEncoder::new(&encoder_table, &mut writer);

    if !encoder.encode(data, true) {
        // The reference refuses to describe such a weight table as well and stores
        // the literals raw instead; there is nothing to round-trip here.
        return 0;
    }
    let encoded = writer.dump();
    let mut decoder_table = HuffmanTable::new();
    let table_bytes = decoder_table.build_decoder(&encoded).unwrap();
    let mut decoder = HuffmanDecoder::new(&decoder_table);

    let mut br = BitReaderReversed::new(&encoded[table_bytes as usize..]);
    let mut skipped_bits: usize = 0;
    loop {
        let val = br.get_bits(1);
        skipped_bits += 1;
        if skipped_bits > 8 {
            //if more than 7 bits are 0, this is not the correct end of the bitstream. Either a bug or corrupted data
            panic!("Corrupted end marker");
        }
        if val == 1 {
            break;
        }
    }
    assert!(
        skipped_bits != 0,
        "the end-marker scan must consume at least the marker bit"
    );

    decoder.init_state(&mut br);
    let mut decoded = Vec::new();
    while br.bits_remaining() > -(decoder_table.max_num_bits as isize) {
        decoded.push(decoder.decode_symbol());
        decoder.next_state(&mut br);
    }
    assert_eq!(&decoded, data);
    data.len()
}

#[test]
fn roundtrip() {
    use alloc::vec::Vec;
    assert_eq!(
        round_trip(&[1, 1, 1, 1, 2, 3]),
        6,
        "a six-byte mixed input must be round-tripped, not skipped"
    );
    assert_eq!(
        round_trip(&[1, 1, 1, 1, 2, 3, 5, 45, 12, 90]),
        10,
        "a ten-byte mixed input must be round-tripped, not skipped"
    );
    assert_eq!(
        round_trip(&[0, 1]),
        2,
        "the two-symbol input sits exactly on the length guard and must not be skipped"
    );
    // These four bytes end with exactly seven zero padding bits, so the end-marker scan consumes
    // eight. Eight is legal (`> 8` is the corruption test); `>=` or `==` here would reject a
    // stream the encoder itself produced. Found by scanning every input length.
    let padded: alloc::vec::Vec<u8> = (0..4).map(|i| ((i * 37 + 11) % 251) as u8).collect();
    assert_eq!(
        round_trip(&padded),
        4,
        "seven padding zeros before the end marker are legal"
    );

    for size in 2..512 {
        use alloc::vec;
        let data = vec![123; size];
        round_trip(&data);
        let mut data = Vec::new();
        for x in 0..size {
            data.push(x as u8);
        }
        round_trip(&data);
    }

    #[cfg(feature = "std")]
    if std::fs::exists("fuzz/artifacts/huff0").unwrap_or(false) {
        for file in std::fs::read_dir("fuzz/artifacts/huff0").unwrap() {
            if file.as_ref().unwrap().file_type().unwrap().is_file() {
                let data = std::fs::read(file.unwrap().path()).unwrap();
                round_trip(&data);
            }
        }
    }
}

#[test]
fn round_trip_padding_boundary_counts_and_bytes() {
    use crate::bit_io::{BitReaderReversed, BitWriter};
    use alloc::vec::Vec;

    // The end-marker scan consumes one bit per loop step and stops at the marker `1` or once the
    // count crosses eight. What an encoder-produced stream can actually reach is determined by
    // its payload length modulo eight: six, seven and eight are the neighbours of the `> 8`
    // corruption threshold (an aligned payload writes a full-byte marker and reaches eight; nine
    // skipped bits would need eight zeros before the marker and cannot be produced here).
    let cases: [(&[u8], &[u8], usize); 3] = [
        // Payload ends two bits into a byte: six skipped bits.
        (&[0, 1], &[128, 16, 5], 6),
        // Payload ends one bit into a byte: seven skipped bits.
        (&[0, 2, 0, 0, 2, 1], &[129, 33, 116, 3], 7),
        // Aligned payload: the marker is a full byte and the scan consumes eight bits.
        (&[4, 0, 1, 3], &[131, 17, 1, 198, 1], 8),
    ];

    for &(data, golden_encoded, expected_skipped) in &cases {
        // Golden encoded bytes pin the encoder output on both sides of the padding boundary.
        let mut writer = BitWriter::new();
        let encoder_table = huff0_encoder::HuffmanTable::build_from_data(data);
        let mut encoder = huff0_encoder::HuffmanEncoder::new(&encoder_table, &mut writer);
        assert!(encoder.encode(data, true), "input {:?} must encode", data);
        let encoded = writer.dump();
        assert_eq!(golden_encoded, &encoded[..], "encoded bytes for {data:?}");

        // Exact count: the helper reports every symbol it round-tripped.
        assert_eq!(
            data.len(),
            round_trip(data),
            "round_trip must report every symbol of {data:?}"
        );

        // Exact skipped-bit count and decoded bytes at each side of the threshold.
        let mut decoder_table = HuffmanTable::new();
        let table_bytes = decoder_table.build_decoder(&encoded).unwrap();
        let mut br = BitReaderReversed::new(&encoded[table_bytes as usize..]);
        let mut skipped_bits = 0;
        loop {
            let val = br.get_bits(1);
            skipped_bits += 1;
            if val == 1 || skipped_bits > 8 {
                break;
            }
        }
        assert_eq!(expected_skipped, skipped_bits, "skipped bits for {data:?}");
        let mut decoder = HuffmanDecoder::new(&decoder_table);
        decoder.init_state(&mut br);
        let mut decoded = Vec::new();
        while br.bits_remaining() > -(decoder_table.max_num_bits as isize) {
            decoded.push(decoder.decode_symbol());
            decoder.next_state(&mut br);
        }
        assert_eq!(data, &decoded[..], "decoded bytes for {data:?}");
    }
}
