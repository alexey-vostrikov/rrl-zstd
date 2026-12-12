//! Utilities for decoding Huff0 encoded huffman data.

use crate::bit_io::BitReaderReversed;
use crate::decoding::errors::HuffmanTableError;
use crate::fse::{FSEDecoder, FSETable};
use alloc::vec::Vec;

/// `HUF_TABLELOG_MAX` (`lib/common/huf.h:37`): the deepest Huffman table a decoder must accept.
///
/// Twelve, not eleven. The *frame* limit for a table we write is 11 - `HUF_TABLELOG_DEFAULT` - but
/// the reference's decoder accepts up to `HUF_TABLELOG_MAX`, and a dictionary it built can carry a
/// twelve-deep table. Capping reading at eleven made `dictionaries/golden.sh` fail on
/// `http-dict-missing-symbols` with `MaxBitsTooHigh { got: 12 }`: a valid dictionary refused.
pub(crate) const MAX_MAX_NUM_BITS: u8 = 12;

pub struct HuffmanDecoder<'table> {
    table: &'table HuffmanTable,
    /// State is used to index into the table.
    pub state: u64,
}

impl<'t> HuffmanDecoder<'t> {
    /// Create a new decoder with the provided table
    pub fn new(table: &'t HuffmanTable) -> HuffmanDecoder<'t> {
        HuffmanDecoder { table, state: 0 }
    }

    /// Decode the symbol the internal state (cursor) is pointed at and return the
    /// decoded literal.
    pub fn decode_symbol(&mut self) -> u8 {
        self.table.decode[self.state as usize].symbol
    }

    /// Initialize internal state and prepare to decode data. Then, `decode_symbol` can be called
    /// to read the byte the internal cursor is pointing at, and `next_state` can be called to advance
    /// the cursor until the max number of bits has been read.
    pub fn init_state(&mut self, br: &mut BitReaderReversed<'_>) -> u8 {
        let num_bits = self.table.max_num_bits;
        let new_bits = br.get_bits(num_bits);
        self.state = new_bits;
        num_bits
    }

    /// Advance the internal cursor to the next symbol. After this, you can call `decode_symbol`
    /// to read from the new position.
    pub fn next_state(&mut self, br: &mut BitReaderReversed<'_>) -> u8 {
        // self.state stores a small section, or a window of the bit stream. The table can be indexed via this state,
        // telling you how many bits identify the current symbol.
        let num_bits = self.table.decode[self.state as usize].num_bits;
        // New bits are read from the stream
        let new_bits = br.get_bits(num_bits);
        // Shift and mask out the bits that identify the current symbol
        self.state <<= num_bits;
        self.state &= self.table.decode.len() as u64 - 1;
        // The new bits are appended at the end of the current state.
        self.state |= new_bits;
        num_bits
    }
}

/// A Huffman decoding table contains a list of Huffman prefix codes and their associated values
pub struct HuffmanTable {
    decode: Vec<Entry>,
    /// The weight of a symbol is the number of occurences in a table.
    /// This value is used in constructing a binary tree referred to as
    /// a Huffman tree. Once this tree is constructed, it can be used to build the
    /// lookup table
    weights: Vec<u8>,
    /// The maximum size in bits a prefix code in the encoded data can be.
    /// This value is used so that the decoder knows how many bits
    /// to read from the bitstream before checking the table. This
    /// value must be 11 or lower.
    pub max_num_bits: u8,
    bits: Vec<u8>,
    bit_ranks: Vec<u32>,
    rank_indexes: Vec<usize>,
    /// In some cases, the list of weights is compressed using FSE compression.
    fse_table: FSETable,
}

impl HuffmanTable {
    /// Create a new, empty table.
    pub fn new() -> HuffmanTable {
        HuffmanTable {
            decode: Vec::new(),

            weights: Vec::with_capacity(256),
            max_num_bits: 0,
            bits: Vec::with_capacity(256),
            bit_ranks: Vec::with_capacity(11),
            rank_indexes: Vec::with_capacity(11),
            fse_table: FSETable::new(255),
        }
    }

    /// Completely empty the table then repopulate as a replica
    /// of `other`.
    pub fn reinit_from(&mut self, other: &Self) {
        self.reset();
        self.decode.extend_from_slice(&other.decode);
        self.weights.extend_from_slice(&other.weights);
        self.max_num_bits = other.max_num_bits;
        self.bits.extend_from_slice(&other.bits);
        self.rank_indexes.extend_from_slice(&other.rank_indexes);
        self.fse_table.reinit_from(&other.fse_table);
    }

    /// Completely empty the table of all data.
    pub fn reset(&mut self) {
        self.decode.clear();
        self.weights.clear();
        self.max_num_bits = 0;
        self.bits.clear();
        self.bit_ranks.clear();
        self.rank_indexes.clear();
        self.fse_table.reset();
    }

    /// Read from `source` and decode the input, populating the huffman decoding table.
    ///
    /// Returns the number of bytes read.
    pub fn build_decoder(&mut self, source: &[u8]) -> Result<u32, HuffmanTableError> {
        self.decode.clear();

        let bytes_used = self.read_weights(source)?;
        self.build_table_from_weights()?;
        Ok(bytes_used)
    }

    /// Build a table from an already decoded weight list.
    ///
    /// The legacy v0.2/v0.3 Huffman headers (`HUF_readStats` in `zstd_v02.c`) have an RLE spelling
    /// for the weights (`header >= 242`) that the current-format header does not: every weight is
    /// one and only their count is encoded. Rather than teach `read_weights` an old spelling it
    /// must never apply to a v1.x frame, the legacy decoder decodes that list and hands it here.
    ///
    /// The last weight is implied, exactly as in [`Self::build_decoder`]: `weights` is the list the
    /// header describes, and the final symbol's weight is derived from the sum.
    pub(crate) fn build_from_weights(&mut self, weights: &[u8]) -> Result<(), HuffmanTableError> {
        self.decode.clear();
        self.weights.clear();
        self.weights.extend_from_slice(weights);
        self.build_table_from_weights()
    }

    /// Read weights from the provided source.
    ///
    /// The huffman table is represented in the input data as a list of weights.
    /// After the header, weights are read, then a Huffman decoding table
    /// can be constructed using that list of weights.
    ///
    /// Returns the number of bytes read.
    fn read_weights(&mut self, source: &[u8]) -> Result<u32, HuffmanTableError> {
        use HuffmanTableError as err;

        if source.is_empty() {
            return Err(err::SourceIsEmpty);
        }
        let header = source[0];
        let mut bits_read = 8;

        match header {
            // If the header byte is less than 128, the series of weights
            // is compressed using two interleaved FSE streams that share
            // a distribution table.
            0..=127 => {
                let fse_stream = &source[1..];
                if header as usize > fse_stream.len() {
                    return Err(err::NotEnoughBytesForWeights {
                        got_bytes: fse_stream.len(),
                        expected_bytes: header,
                    });
                }
                //fse decompress weights
                let bytes_used_by_fse_header = self.fse_table.build_decoder(fse_stream, 6)?;

                if bytes_used_by_fse_header > header as usize {
                    return Err(err::FSETableUsedTooManyBytes {
                        used: bytes_used_by_fse_header,
                        available_bytes: header,
                    });
                }

                vprintln!(
                    "Building fse table for huffman weights used: {}",
                    bytes_used_by_fse_header
                );
                // Huffman headers are compressed using two interleaved
                // FSE bitstreams, where the first state (decoder) handles
                // even symbols, and the second handles odd symbols.
                let mut dec1 = FSEDecoder::new(&self.fse_table);
                let mut dec2 = FSEDecoder::new(&self.fse_table);

                let compressed_start = bytes_used_by_fse_header;
                let compressed_length = header as usize - bytes_used_by_fse_header;

                let compressed_weights = &fse_stream[compressed_start..];
                if compressed_weights.len() < compressed_length {
                    return Err(err::NotEnoughBytesToDecompressWeights {
                        have: compressed_weights.len(),
                        need: compressed_length,
                    });
                }
                let compressed_weights = &compressed_weights[..compressed_length];
                let mut br = BitReaderReversed::new(compressed_weights);

                bits_read += (bytes_used_by_fse_header + compressed_length) * 8;

                //skip the 0 padding at the end of the last byte of the bit stream and throw away the first 1 found
                let mut skipped_bits = 0;
                loop {
                    let val = br.get_bits(1);
                    skipped_bits += 1;
                    if val == 1 || skipped_bits > 8 {
                        break;
                    }
                }
                if skipped_bits > 8 {
                    //if more than 7 bits are 0, this is not the correct end of the bitstream. Either a bug or corrupted data
                    return Err(err::ExtraPadding { skipped_bits });
                }

                dec1.init_state(&mut br)?;
                dec2.init_state(&mut br)?;

                self.weights.clear();

                // The two decoders take turns decoding a single symbol and updating their state.
                loop {
                    let w = dec1.decode_symbol();
                    self.weights.push(w);
                    dec1.update_state(&mut br);

                    if br.bits_remaining() <= -1 {
                        //collect final states
                        self.weights.push(dec2.decode_symbol());
                        break;
                    }

                    let w = dec2.decode_symbol();
                    self.weights.push(w);
                    dec2.update_state(&mut br);

                    if br.bits_remaining() <= -1 {
                        //collect final states
                        self.weights.push(dec1.decode_symbol());
                        break;
                    }
                    //maximum number of weights is 255 because we use u8 symbols and the last weight is inferred from the sum of all others
                    if self.weights.len() > 255 {
                        return Err(err::TooManyWeights {
                            got: self.weights.len(),
                        });
                    }
                }
            }
            // If the header byte is greater than or equal to 128,
            // weights are directly represented, where each weight is
            // encoded directly as a 4 bit field. The weights will
            // always be encoded with full bytes, meaning if there's
            // an odd number of weights, the last weight will still
            // occupy a full byte.
            _ => {
                // weights are directly encoded
                let weights_raw = &source[1..];
                let num_weights = header - 127;
                self.weights.resize(num_weights as usize, 0);

                let bytes_needed = if num_weights.is_multiple_of(2) {
                    num_weights as usize / 2
                } else {
                    (num_weights as usize / 2) + 1
                };

                if weights_raw.len() < bytes_needed {
                    return Err(err::NotEnoughBytesInSource {
                        got: weights_raw.len(),
                        need: bytes_needed,
                    });
                }

                for idx in 0..num_weights {
                    if idx % 2 == 0 {
                        self.weights[idx as usize] = weights_raw[idx as usize / 2] >> 4;
                    } else {
                        self.weights[idx as usize] = weights_raw[idx as usize / 2] & 0xF;
                    }
                    bits_read += 4;
                }
            }
        }

        let bytes_read = if bits_read % 8 == 0 {
            bits_read / 8
        } else {
            (bits_read / 8) + 1
        };
        Ok(bytes_read as u32)
    }

    /// Once the weights have been read from the data, you can decode the weights
    /// into a table, and use that table to decode the actual compressed data.
    ///
    /// This function populates the rest of the table from the series of weights.
    fn build_table_from_weights(&mut self) -> Result<(), HuffmanTableError> {
        use HuffmanTableError as err;

        self.bits.clear();
        self.bits.resize(self.weights.len() + 1, 0);

        let mut weight_sum: u32 = 0;
        for w in &self.weights {
            if *w > MAX_MAX_NUM_BITS {
                return Err(err::WeightBiggerThanMaxNumBits { got: *w });
            }
            weight_sum += if *w > 0 { 1_u32 << (*w - 1) } else { 0 };
        }

        if weight_sum == 0 {
            return Err(err::MissingWeights);
        }

        let max_bits = highest_bit_set(weight_sum) as u8;
        let left_over = (1 << max_bits) - weight_sum;

        //left_over must be power of two
        if !left_over.is_power_of_two() {
            return Err(err::LeftoverIsNotAPowerOf2 { got: left_over });
        }

        let last_weight = highest_bit_set(left_over) as u8;

        for symbol in 0..self.weights.len() {
            let bits = if self.weights[symbol] > 0 {
                max_bits + 1 - self.weights[symbol]
            } else {
                0
            };
            self.bits[symbol] = bits;
        }

        self.bits[self.weights.len()] = max_bits + 1 - last_weight;
        self.max_num_bits = max_bits;

        if max_bits > MAX_MAX_NUM_BITS {
            return Err(err::MaxBitsTooHigh { got: max_bits });
        }

        self.bit_ranks.clear();
        self.bit_ranks.resize((max_bits + 1) as usize, 0);
        for num_bits in &self.bits {
            self.bit_ranks[(*num_bits) as usize] += 1;
        }

        //fill with dummy symbols
        self.decode.resize(
            1 << self.max_num_bits,
            Entry {
                symbol: 0,
                num_bits: 0,
            },
        );

        //starting codes for each rank
        self.rank_indexes.clear();
        self.rank_indexes.resize((max_bits + 1) as usize, 0);

        self.rank_indexes[max_bits as usize] = 0;
        for bits in (1..self.rank_indexes.len() as u8).rev() {
            self.rank_indexes[bits as usize - 1] = self.rank_indexes[bits as usize]
                + self.bit_ranks[bits as usize] as usize * (1 << (max_bits - bits));
        }

        assert!(
            self.rank_indexes[0] == self.decode.len(),
            "rank_idx[0]: {} should be: {}",
            self.rank_indexes[0],
            self.decode.len()
        );

        for symbol in 0..self.bits.len() {
            let bits_for_symbol = self.bits[symbol];
            if bits_for_symbol != 0 {
                // allocate code for the symbol and set in the table
                // a code ignores all max_bits - bits[symbol] bits, so it gets
                // a range that spans all of those in the decoding table
                let base_idx = self.rank_indexes[bits_for_symbol as usize];
                let len = 1 << (max_bits - bits_for_symbol);
                self.rank_indexes[bits_for_symbol as usize] += len;
                for idx in 0..len {
                    self.decode[base_idx + idx].symbol = symbol as u8;
                    self.decode[base_idx + idx].num_bits = bits_for_symbol;
                }
            }
        }

        Ok(())
    }

    /// The weight vector an encoder table needs, including the last weight the format infers.
    ///
    /// The decoder keeps only the weights that were written; the final symbol's weight is derived
    /// from the sum (`build_table_from_weights` above), so a caller reconstructing the same
    /// canonical codes has to put it back. `build_from_weights` on the encoder side then sees a
    /// power-of-two sum and produces the identical code lengths. Only call this on a table that
    /// `build_decoder` accepted: it relies on the left-over being a power of two and the sum being
    /// non-zero, which that path has already checked.
    pub(crate) fn encoder_weights(&self) -> alloc::vec::Vec<usize> {
        let weight_sum: u32 = self
            .weights
            .iter()
            .map(|&weight| if weight > 0 { 1u32 << (weight - 1) } else { 0 })
            .sum();
        assert!(weight_sum > 0, "a decoded Huffman table has weights");
        let max_bits = highest_bit_set(weight_sum);
        let left_over = (1u32 << max_bits) - weight_sum;
        assert!(
            left_over.is_power_of_two(),
            "decoded weights leave a power of two"
        );
        let last_weight = highest_bit_set(left_over);
        let mut weights: alloc::vec::Vec<usize> =
            self.weights.iter().map(|&weight| weight as usize).collect();
        weights.push(last_weight as usize);
        weights
    }
}

impl Default for HuffmanTable {
    fn default() -> Self {
        Self::new()
    }
}

/// A single entry in the table contains the decoded symbol/literal and the
/// size of the prefix code.
#[derive(Copy, Clone, Debug)]
pub struct Entry {
    /// The byte that the prefix code replaces during encoding.
    symbol: u8,
    /// The number of bits the prefix code occupies.
    num_bits: u8,
}

/// Assert that the provided value is greater than zero, and returns the
/// 32 - the number of leading zeros
fn highest_bit_set(x: u32) -> u32 {
    assert!(x > 0);
    u32::BITS - x.leading_zeros()
}

/// Corrupted table descriptions, one per error the decoder can report.
///
/// The error *types* were covered only by `errors_messages.rs`, which formats them; whether the
/// decoder actually raises them on bad input was not tested anywhere. That matters more than it
/// sounds: a check that is wrong or missing does not produce a wrong message, it produces a frame
/// that decodes into garbage, or a panic on truncated input.
///
/// Each byte string below is the shortest one found by searching random tables (200 000 tries)
/// for the variant it names, and is written out as a literal so the test does not depend on a
/// generator. That search is also why the list has a hole - see the note on
/// `NotEnoughBytesToDecompressWeights`.
#[cfg(test)]
mod corrupted_tables {
    use super::*;
    use crate::decoding::errors::{FSETableError, HuffmanTableError};

    fn decode(bytes: &[u8]) -> HuffmanTableError {
        let mut table = HuffmanTable::new();
        match table.build_decoder(bytes) {
            Ok(bytes_used) => panic!(
                "описание из {} байт не должно читаться (прочитано {})",
                bytes.len(),
                bytes_used
            ),
            Err(e) => e,
        }
    }

    /// Every reachable variant, with the input that reaches it.
    ///
    /// Grouped by what the check protects: the length of the description (`SourceIsEmpty`,
    /// `NotEnoughBytesForWeights`, `NotEnoughBytesInSource`), the FSE stream inside it
    /// (`FSETableUsedTooManyBytes`, `FSETableError`), the weights it decodes
    /// (`ExtraPadding`, `TooManyWeights`, `MissingWeights`), and the tree they describe
    /// (`LeftoverIsNotAPowerOf2`, `WeightBiggerThanMaxNumBits`, `MaxBitsTooHigh`).
    #[test]
    fn a_corrupted_description_reports_the_specific_error() {
        // Empty input: there is not even a header byte.
        assert!(matches!(decode(&[]), HuffmanTableError::SourceIsEmpty));

        // Header below 128 says "FSE-compressed weights, this many bytes follow", and the claim is
        // larger than the rest of the buffer.
        match decode(&[0x79]) {
            HuffmanTableError::NotEnoughBytesForWeights {
                got_bytes,
                expected_bytes,
            } => {
                assert_eq!(0, got_bytes, "после заголовка не осталось ни одного байта");
                assert_eq!(0x79, expected_bytes, "заголовок обещал 121 байт");
            }
            other => panic!("ожидалось NotEnoughBytesForWeights, получено {:?}", other),
        }

        // The FSE table description inside claims more bytes than the header reserved for the
        // whole weight stream.
        match decode(&[0x00, 0xb0, 0x63, 0x35]) {
            HuffmanTableError::FSETableUsedTooManyBytes {
                used,
                available_bytes,
            } => {
                assert_eq!(0, available_bytes, "заголовок 0 не оставил места");
                assert!(used > 0, "описание таблицы что-то заняло: {}", used);
            }
            other => panic!("ожидалось FSETableUsedTooManyBytes, получено {:?}", other),
        }

        // The FSE table itself is invalid: its accuracy log does not fit the field.
        match decode(&[0x01, 0xe9]) {
            HuffmanTableError::FSETableError(FSETableError::AccLogTooBig { .. }) => {}
            other => panic!("ожидалось AccLogTooBig, получено {:?}", other),
        }

        // The interleaved weight stream ends before the reserved length is consumed.
        match decode(&[0x02, 0x80, 0xeb]) {
            HuffmanTableError::ExtraPadding { skipped_bits } => {
                assert!(
                    skipped_bits > 8,
                    "паддинг обязан быть длиннее байта, получено {}",
                    skipped_bits
                );
            }
            other => panic!("ожидалось ExtraPadding, получено {:?}", other),
        }

        // A weight stream that decodes to more than 255 weights. The format has one slot per
        // symbol with the last weight inferred, so 256 is already one too many - the boundary
        // itself, not just "some large number", which is why the input below is the one that
        // lands on exactly 256 rather than the shortest one that errors.
        //
        // Note on the check's reachable values: it sits at the bottom of a loop that pushes two
        // weights per iteration (the second one only after its state update), so by the time the
        // check runs the length is always even. That makes `>= 255` an equivalent mutant - 255 is
        // odd and can never be the length there - while `> 256` is not, and this case kills it.
        match decode(&[
            0x04, 0xf0, 0xd3, 0xa6, 0x99, 0x9e, 0x2d, 0x67, 0xeb, 0x90, 0x0b, 0x31, 0x79, 0x81,
        ]) {
            HuffmanTableError::TooManyWeights { got } => {
                assert_eq!(256, got, "граница проверки: ровно 256 весов");
            }
            other => panic!("ожидалось TooManyWeights, получено {:?}", other),
        }

        // Weights that never reach the count the header promised.
        match decode(&[0x81, 0x00]) {
            HuffmanTableError::MissingWeights => {}
            other => panic!("ожидалось MissingWeights, получено {:?}", other),
        }

        // The weights do not fill the code space: their Kraft sum is not a power of two, so no
        // complete Huffman tree exists.
        match decode(&[0x81, 0x26]) {
            HuffmanTableError::LeftoverIsNotAPowerOf2 { got } => {
                assert_ne!(0, got, "остаток обязан быть ненулевым");
            }
            other => panic!("ожидалось LeftoverIsNotAPowerOf2, получено {:?}", other),
        }

        // A single weight larger than the twelve bits the format allows.
        match decode(&[0x80, 0xe9]) {
            HuffmanTableError::WeightBiggerThanMaxNumBits { got } => {
                // `got` is the weight itself, not the code length: 0xe is the nibble from the
                // description, and the limit is `HUF_TABLELOG_MAX`, twelve.
                assert_eq!(0x0e, got, "вес из описания");
                assert!(got > 12, "вес обязан превышать предел 12, получено {}", got);
            }
            other => panic!("ожидалось WeightBiggerThanMaxNumBits, получено {:?}", other),
        }

        // A table twelve deep is *legal* - `HUF_TABLELOG_MAX` is 12, and the reference's own
        // `http-dict-missing-symbols` carries one. This case used to be the `MaxBitsTooHigh`
        // example; it became a positive case when the decoder stopped refusing depth 12, and the
        // negative case now needs a table deeper than the format allows, which no byte string can
        // reach through the weights alone.
        {
            let mut table = HuffmanTable::new();
            assert!(
                table
                    .build_decoder(&[
                        0x90, 0x7b, 0xa7, 0xa2, 0xa7, 0x62, 0x8a, 0x05, 0x43, 0xab, 0xea, 0x45,
                        0x25, 0x45, 0xd1, 0x0e, 0x8c, 0xe7,
                    ])
                    .is_ok(),
                "таблица глубины 12 обязана читаться"
            );
        }

        // A weight stream longer than its header says, so the bits run out mid-symbol.
        match decode(&[0xc1]) {
            HuffmanTableError::NotEnoughBytesInSource { got, need } => {
                assert!(
                    need > got,
                    "нужно больше, чем есть: got {}, need {}",
                    got,
                    need
                );
            }
            other => panic!("ожидалось NotEnoughBytesInSource, получено {:?}", other),
        }
    }

    /// A table with every symbol present is the largest legal one: 256 weights, of which the last
    /// is inferred, so the description carries 255 - exactly the number the `> 255` check must let
    /// through. Without this case the check could be tightened by one and no test would notice.
    #[test]
    fn the_largest_legal_table_is_accepted() {
        use crate::bit_io::BitWriter;
        use crate::huff0::huff0_encoder::{HuffmanEncoder, HuffmanTable as EncoderTable};

        // Every byte value, with frequencies that differ: a uniform alphabet gives every symbol
        // the same weight, and then neither this encoder nor the reference can describe the table
        // (the FSE candidate is degenerate and raw packing addresses at most 128 weights). Varied
        // counts keep all 256 symbols present while making the weights describable.
        let mut data: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
        for symbol in 0..=255u16 {
            for _ in 0..(1 + symbol % 7) {
                data.push(symbol as u8);
            }
        }

        let encoder_table = EncoderTable::build_from_data(&data);
        let mut writer = BitWriter::new();
        let mut encoder = HuffmanEncoder::new(&encoder_table, &mut writer);
        assert!(
            encoder.encode(&data, true),
            "таблица на все 256 символов обязана записываться"
        );
        let encoded = writer.dump();

        let mut decoder_table = HuffmanTable::new();
        decoder_table
            .build_decoder(&encoded)
            .expect("таблица на 255 весов обязана читаться: это предел формата, а не нарушение");
        assert_eq!(
            255,
            decoder_table.weights.len(),
            "описание несёт 255 весов, последний символ выводится из суммы"
        );

        // And the described table decodes the data it was built from. `round_trip` is used rather
        // than a hand-written loop because the bitstream is read backwards and starts with a
        // padding marker that has to be skipped first - my own first version of this test skipped
        // that step and decoded eight garbage symbols before the real data.
        super::super::round_trip(&data);
    }

    /// `NotEnoughBytesToDecompressWeights` cannot be produced, and the reason is arithmetic, not
    /// a missing test.
    ///
    /// In `read_weights`, for a header below 128, the length of the weight stream is checked
    /// first (`header <= source[1..].len()`). The number of bytes the FSE header consumed is
    /// checked next (`consumed <= header`). The remaining slice is `source[1..][consumed..]`,
    /// whose length is `source.len() - 1 - consumed`, and the length to decompress is
    /// `header - consumed`. Since `source.len() - 1 >= header`, the first is at least the second:
    /// the condition `compressed_weights.len() < compressed_length` is never true.
    ///
    /// The assertion below states that invariant rather than pretending to test the branch. A
    /// search over 200 000 random descriptions produced every other variant and never this one.
    #[test]
    fn the_weights_length_check_cannot_fire() {
        for source_len in 2..40usize {
            for header in 0..128u8 {
                let available_after_header = source_len - 1;
                if header as usize > available_after_header {
                    // Rejected earlier by NotEnoughBytesForWeights.
                    continue;
                }
                for consumed in 0..=header as usize {
                    let remaining = available_after_header - consumed;
                    let needed = header as usize - consumed;
                    assert!(
                        remaining >= needed,
                        "source {} , header {}, consumed {}: осталось {} при нужде {}",
                        source_len,
                        header,
                        consumed,
                        remaining,
                        needed
                    );
                }
            }
        }
    }
}
