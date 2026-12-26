//! FSE, short for Finite State Entropy, is an encoding technique
//! that assigns shorter codes to symbols that appear more frequently in data,
//! and longer codes to less frequent symbols.
//!
//! FSE works by mutating a state and using that state to index into a table.
//!
//! Zstandard uses two different kinds of entropy encoding: FSE, and Huffman coding.
//! Huffman is used to compress literals,
//! while FSE is used for all other symbols (literal length code, match length code, offset code).
//!
//! <https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#fse>
//!
//! <https://arxiv.org/pdf/1311.2540>

mod fse_decoder;

pub use fse_decoder::*;

pub mod fse_encoder;

/// Calculate the position of the next entry of the table given the current position and size.
///
/// The encoder's and decoder's table builders both walk the interleaved slot order this way.
/// The function is shared so a change to the step cannot move one table without the other.
pub(crate) fn next_position(mut p: usize, table_size: usize) -> usize {
    p += (table_size >> 1) + (table_size >> 3) + 3;
    p &= table_size - 1;
    p
}

#[test]
#[should_panic(expected = "assertion")]
fn check_tables_rejects_a_mismatched_encoder() {
    // The oracle has to fail on a wrong table, not only pass on a right one. Without this, a
    // mutation that empties `check_tables` is invisible: every table then "matches".
    let probs = &[0, 0, -1, 3, 2, 2, (1 << 6) - 8];
    let mut dec_table = FSETable::new(255);
    dec_table.build_from_probabilities(6, probs).unwrap();
    let other = &[0, 0, -1, 4, 1, 2, 56];
    let enc_table = fse_encoder::build_table_from_probabilities(other, 6);

    check_tables(&dec_table, &enc_table);
}

#[test]
fn next_position_steps_and_masks_exactly() {
    // Table sizes used by FSE are powers of two. The step is table/2 + table/8 + 3 and the
    // result is masked into the table, so every value here is an exact golden position.
    assert_eq!(next_position(0, 64), 43);
    assert_eq!(next_position(20, 64), 63, "the mask boundary is inclusive");
    assert_eq!(next_position(63, 64), 42);
    assert_eq!(next_position(0, 256), 163);
    assert_eq!(next_position(100, 256), 7);
    assert_eq!(next_position(0, 32), 23);
    assert_eq!(next_position(31, 32), 22);

    // A full table build must make progress. The mutation `p &= table_size - 1` -> `p |= ...`
    // stalls the spread loop; the builders have a bounded loop guard, and the watchdog turns a
    // hypothetical regression into a failed test rather than a hung suite.
    crate::tests::with_watchdog("next_position table build", || {
        let probs = &[0, 0, -1, 3, 2, 2, (1 << 6) - 8];
        let mut dec_table = FSETable::new(255);
        dec_table.build_from_probabilities(6, probs).unwrap();
        let enc_table = fse_encoder::build_table_from_probabilities(probs, 6);
        check_tables(&dec_table, &enc_table);
    });
}

#[test]
fn tables_equal() {
    let probs = &[0, 0, -1, 3, 2, 2, (1 << 6) - 8];
    let mut dec_table = FSETable::new(255);
    dec_table.build_from_probabilities(6, probs).unwrap();
    let enc_table = fse_encoder::build_table_from_probabilities(probs, 6);

    check_tables(&dec_table, &enc_table);
}

#[cfg(any(test, feature = "fuzz_exports"))]
fn check_tables(dec_table: &fse_decoder::FSETable, enc_table: &fse_encoder::FSETable) {
    for (idx, dec_state) in dec_table.decode.iter().enumerate() {
        let enc_states = &enc_table.states[dec_state.symbol as usize];
        let enc_state = enc_states
            .states
            .iter()
            .find(|state| state.index == idx)
            .unwrap();
        assert_eq!(enc_state.baseline, dec_state.base_line as usize);
        assert_eq!(enc_state.num_bits, dec_state.num_bits);
    }
}

#[test]
fn roundtrip() {
    // Every length around the two early exits, including the empty and one-byte inputs that
    // used to be rejected by `data.len() < 2`. The all-equal guard accepts both without
    // indexing, and the 64-byte floor must let exactly length 64 through.
    let short = [11u8];
    assert_eq!(round_trip(&[]), 0, "empty input is declined");
    assert_eq!(round_trip(&short), 0, "one byte is declined");
    assert_eq!(round_trip(&[11u8, 48]), 0, "two mixed bytes are below 64");
    for len in 0..=80usize {
        let mixed: alloc::vec::Vec<u8> = (0..len).map(|i| ((i * 37 + 11) % 251) as u8).collect();
        let expected = if len < 64 { 0 } else { len };
        assert_eq!(
            round_trip(&mixed),
            expected,
            "length {len} sits on the {expected}-symbol side of the 64-byte floor"
        );
    }
    assert_eq!(
        round_trip(&(0..64).collect::<alloc::vec::Vec<_>>()),
        64,
        "a 64-byte mixed input must be round-tripped, not skipped"
    );
    assert_eq!(
        round_trip(&[7u8; 200]),
        0,
        "a single repeated byte is declined, not encoded"
    );
    let mut one_different = alloc::vec![7u8; 64];
    one_different[37] = 8;
    assert_eq!(
        round_trip(&one_different),
        64,
        "one differing byte on the all-equal boundary must be encoded"
    );
    // A stream that ends with exactly seven zero padding bits, so the end-marker scan consumes
    // eight bits before it sees the `1`. Eight is legal (`> 8` is the corruption test); a `>=`
    // here would reject a stream the encoder itself produced, and an `==` would make the scan
    // stop one bit early. Found by scanning every input length, not by guessing.
    let padded: alloc::vec::Vec<u8> = (0..75).map(|i| ((i * 37 + 11) % 251) as u8).collect();
    assert_eq!(
        round_trip(&padded),
        padded.len(),
        "seven padding zeros before the end marker are legal"
    );
    let mut data = alloc::vec![];
    data.extend(0..32);
    data.extend(0..32);
    data.extend(0..32);
    data.extend(0..32);
    data.extend(0..32);
    data.extend(20..32);
    data.extend(20..32);
    data.extend(0..32);
    data.extend(20..32);
    data.extend(100..255);
    data.extend(20..32);
    data.extend(20..32);
    assert_eq!(
        round_trip(&data),
        data.len(),
        "the long mixed input must be round-tripped, not skipped"
    );

    #[cfg(feature = "std")]
    if std::fs::exists("fuzz/artifacts/fse").unwrap_or(false) {
        for file in std::fs::read_dir("fuzz/artifacts/fse").unwrap() {
            if file.as_ref().unwrap().file_type().unwrap().is_file() {
                let data = std::fs::read(file.unwrap().path()).unwrap();
                round_trip(&data);
            }
        }
    }
}

/// Only needed for testing.
///
/// Encodes the data with a table built from that data
/// Decodes the result again by first decoding the table and then the data
/// Asserts that the decoded data equals the input.
///
/// Returns the number of symbols that were round-tripped, and `0` for the inputs the
/// helper deliberately declines (shorter than 64 bytes, a single repeated byte). The
/// count is what lets a caller assert that a case was actually exercised: with the
/// plain `()` return, every one of the early exits is invisible and a mutation that
/// turns "round-trip this" into "do nothing" keeps the suite green.
#[cfg(any(test, feature = "fuzz_exports"))]
pub fn round_trip(data: &[u8]) -> usize {
    use crate::bit_io::{BitReaderReversed, BitWriter};
    use fse_encoder::FSEEncoder;

    if data.iter().all(|x| *x == data[0]) {
        return 0;
    }
    if data.len() < 64 {
        return 0;
    }

    let mut writer = BitWriter::new();
    let mut encoder = FSEEncoder::new(
        fse_encoder::build_table_from_data(data.iter().copied(), 22, false),
        &mut writer,
    );
    let mut dec_table = FSETable::new(255);
    encoder.encode(data);
    let acc_log = encoder.acc_log();
    let enc_table = encoder.into_table();
    let encoded = writer.dump();

    let table_bytes = dec_table.build_decoder(&encoded, acc_log).unwrap();
    let encoded = &encoded[table_bytes..];
    let mut decoder = FSEDecoder::new(&dec_table);

    check_tables(&dec_table, &enc_table);

    let mut br = BitReaderReversed::new(encoded);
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
    decoder.init_state(&mut br).unwrap();
    let mut decoded = alloc::vec::Vec::new();

    for x in data {
        let w = decoder.decode_symbol();
        assert_eq!(w, *x);
        decoded.push(w);
        if decoded.len() < data.len() {
            decoder.update_state(&mut br);
        }
    }

    assert_eq!(&decoded, data);

    assert_eq!(br.bits_remaining(), 0);
    data.len()
}
