use alloc::vec::Vec;

use crate::{
    bit_io::BitWriter,
    encoding::frame_compressor::CompressState,
    encoding::offset_history::code_offset,
    encoding::{Matcher, Sequence},
    fse::fse_encoder::{build_table_from_data, FSETable, State},
    huff0::huff0_encoder,
};

/// A block of [`crate::common::BlockType::Compressed`]
pub fn compress_block<M: Matcher>(state: &mut CompressState<M>, output: &mut Vec<u8>) {
    let mut literals_vec = Vec::new();
    let mut sequences = Vec::new();
    let mut rep_offsets = state.rep_offsets;
    state.matcher.start_matching(|seq| match seq {
        Sequence::Literals { literals } => literals_vec.extend_from_slice(literals),
        Sequence::Triple {
            literals,
            offset,
            match_len,
        } => {
            literals_vec.extend_from_slice(literals);
            let ll = literals.len() as u32;
            let of = code_offset(&mut rep_offsets, offset as u32, ll);
            sequences.push(crate::blocks::sequence_section::Sequence {
                ll,
                ml: match_len as u32,
                of,
            });
        }
    });
    state.rep_offsets = rep_offsets;

    // literals section

    let mut writer = BitWriter::from(output);
    // Always try Huffman and keep whichever is smaller: `compress_literals` rolls
    // back to raw literals when the table does not pay for itself, so a length
    // threshold on top of that only loses the cases where it would have paid.
    if let Some(table) =
        compress_literals(&literals_vec, state.last_huff_table.as_ref(), &mut writer)
    {
        state.last_huff_table.replace(table);
    }

    // sequences section

    if sequences.is_empty() {
        writer.write_bits(0u8, 8);
    } else {
        encode_seqnum(sequences.len(), &mut writer);

        // The symbol codes are needed twice - to choose a table and to write the
        // bit stream - so build them once instead of walking the sequences twice.
        let ll_codes = codes(&sequences, |s| encode_literal_length(s.ll).0);
        let ml_codes = codes(&sequences, |s| encode_match_len(s.ml).0);
        let of_codes = codes(&sequences, |s| encode_offset(s.of).0);

        let ll_mode = choose_table(
            state.fse_tables.ll_previous.as_ref(),
            Some(&state.fse_tables.ll_default),
            LL_DEFAULT_LOG,
            &ll_codes,
            9,
        );
        let ml_mode = choose_table(
            state.fse_tables.ml_previous.as_ref(),
            Some(&state.fse_tables.ml_default),
            ML_DEFAULT_LOG,
            &ml_codes,
            9,
        );
        // The default offset table stops at code 28; a block with a larger code
        // cannot be expressed by it at all.
        let of_default = of_codes
            .iter()
            .all(|&code| code as usize <= 28)
            .then_some(&state.fse_tables.of_default);
        let of_mode = choose_table(
            state.fse_tables.of_previous.as_ref(),
            of_default,
            OF_DEFAULT_LOG,
            &of_codes,
            8,
        );

        writer.write_bits(encode_fse_table_modes(&ll_mode, &ml_mode, &of_mode), 8);

        encode_table(&ll_mode, &mut writer);
        encode_table(&of_mode, &mut writer);
        encode_table(&ml_mode, &mut writer);

        encode_sequences(
            &sequences,
            &ll_codes,
            &ml_codes,
            &of_codes,
            &ll_mode,
            &ml_mode,
            &of_mode,
            &mut writer,
        );

        // A later `Repeat` may only refer to a table this block emitted itself: the
        // reference cancels its repeat mode on `Predefined` and `Rle`, and a decoder
        // that tracks the same way must see the same state.
        match ll_mode {
            FseTableMode::Encoded(table) => state.fse_tables.ll_previous = Some(table),
            FseTableMode::Predefined(_) | FseTableMode::Rle(_) => {
                state.fse_tables.ll_previous = None
            }
            FseTableMode::RepeateLast(_) => {}
        }
        match ml_mode {
            FseTableMode::Encoded(table) => state.fse_tables.ml_previous = Some(table),
            FseTableMode::Predefined(_) | FseTableMode::Rle(_) => {
                state.fse_tables.ml_previous = None
            }
            FseTableMode::RepeateLast(_) => {}
        }
        match of_mode {
            FseTableMode::Encoded(table) => state.fse_tables.of_previous = Some(table),
            FseTableMode::Predefined(_) | FseTableMode::Rle(_) => {
                state.fse_tables.of_previous = None
            }
            FseTableMode::RepeateLast(_) => {}
        }
    }
    writer.flush();
}

fn codes(
    sequences: &[crate::blocks::sequence_section::Sequence],
    code: impl Fn(crate::blocks::sequence_section::Sequence) -> u8,
) -> Vec<u8> {
    sequences.iter().map(|s| code(*s)).collect()
}

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
enum FseTableMode<'a> {
    /// The default distribution from RFC 8878: no description bytes at all.
    Predefined(&'a FSETable),
    /// The table from an earlier block in this frame: no description is written.
    RepeateLast(&'a FSETable),
    /// One symbol for the whole block: the table description is that single byte
    /// and every symbol costs zero bits, so no state is written either.
    Rle(u8),
    Encoded(FSETable),
}

/// The default distributions from RFC 8878, in the same form the reference keeps
/// them: a normalized count per code, `-1` marking the low-probability states.
///
/// A block with a few dozen sequences pays 13-24 bytes for the descriptions of
/// three custom tables; these cost nothing and are what the reference picks for
/// exactly those blocks. The distributions are designed for text, so they are only
/// a candidate for small blocks - the selection below is the reference's.
pub(crate) const LL_DEFAULT: [i32; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];
pub(crate) const LL_DEFAULT_LOG: u8 = 6;
pub(crate) const ML_DEFAULT: [i32; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
pub(crate) const ML_DEFAULT_LOG: u8 = 6;
/// `DefaultMaxOff`: the default offset table cannot express a code above 28.
pub(crate) const OF_DEFAULT: [i32; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];
pub(crate) const OF_DEFAULT_LOG: u8 = 5;

impl FseTableMode<'_> {
    /// The table to run the state machine over, or `None` when the stream is RLE
    /// and has no state machine at all.
    fn table(&self) -> Option<&FSETable> {
        match self {
            Self::Rle(_) => None,
            Self::RepeateLast(t) | Self::Predefined(t) => Some(t),
            Self::Encoded(t) => Some(t),
        }
    }
}

/// Port of the reference's `ZSTD_selectEncodingType` for the fast strategy, which is
/// the strategy this encoder implements.
///
/// The reference does not measure here: it has a small, cheap rule. A block with a
/// handful of sequences cannot pay for a table description, so it uses the default
/// distribution; a block with many sequences cannot pay for the default distribution
/// (it is designed for text, not for codes with a single dominant value), so it
/// builds its own. `previous` is the table of the last block that emitted one - the
/// caller clears it after `Predefined`/`Rle`, which is what the format requires for
/// a later `Repeat` to be meaningful.
fn choose_table<'a>(
    previous: Option<&'a FSETable>,
    default: Option<&'a FSETable>,
    default_log: u8,
    codes: &[u8],
    max_log: u8,
) -> FseTableMode<'a> {
    let nb_seq = codes.len();
    let mut counts = [0u32; 256];
    let mut most_frequent = 0u32;
    for &code in codes {
        let seen = {
            counts[code as usize] += 1;
            counts[code as usize]
        };
        most_frequent = most_frequent.max(seen);
    }

    // One symbol for the whole block. RLE costs one byte and no bits; the default
    // table costs 5-6 bits per symbol, which wins only for one or two sequences.
    if most_frequent as usize == nb_seq {
        return match (default, nb_seq <= 2) {
            (Some(default), true) => FseTableMode::Predefined(default),
            _ => FseTableMode::Rle(codes[0]),
        };
    }

    if let Some(default) = default {
        // Repeat before anything else: a repeated table costs no description and
        // keeps the distribution of the block that produced it.
        if let Some(previous) = previous {
            if previous.can_encode(codes) && nb_seq < 1000 {
                return FseTableMode::RepeateLast(previous);
            }
        }
        // `dynamicFse_nbSeq_min` for the fast strategy: (1 << defaultLog) * (10 - 1) / 8.
        let dynamic_min = ((1usize << default_log) * 9) >> 3;
        if nb_seq < dynamic_min || (most_frequent as usize) < (nb_seq >> (default_log - 1)) {
            return FseTableMode::Predefined(default);
        }
    }

    FseTableMode::Encoded(build_table_from_data(codes.iter().copied(), max_log, false))
}

fn encode_table(mode: &FseTableMode<'_>, writer: &mut BitWriter<&mut Vec<u8>>) {
    match mode {
        FseTableMode::RepeateLast(_) | FseTableMode::Predefined(_) => {}
        FseTableMode::Rle(symbol) => writer.write_bits(u32::from(*symbol), 8),
        FseTableMode::Encoded(table) => table.write_table(writer),
    }
}

fn encode_fse_table_modes(
    ll_mode: &FseTableMode<'_>,
    ml_mode: &FseTableMode<'_>,
    of_mode: &FseTableMode<'_>,
) -> u8 {
    fn mode_to_bits(mode: &FseTableMode<'_>) -> u8 {
        match mode {
            FseTableMode::Predefined(_) => 0,
            FseTableMode::Rle(_) => 1,
            FseTableMode::Encoded(_) => 2,
            FseTableMode::RepeateLast(_) => 3,
        }
    }
    mode_to_bits(ll_mode) << 6 | mode_to_bits(of_mode) << 4 | mode_to_bits(ml_mode) << 2
}

#[allow(clippy::too_many_arguments)]
fn encode_sequences(
    sequences: &[crate::blocks::sequence_section::Sequence],
    ll_codes: &[u8],
    ml_codes: &[u8],
    of_codes: &[u8],
    ll_mode: &FseTableMode<'_>,
    ml_mode: &FseTableMode<'_>,
    of_mode: &FseTableMode<'_>,
    writer: &mut BitWriter<&mut Vec<u8>>,
) {
    let last = sequences.len() - 1;
    let sequence = sequences[last];
    let (_, ll_add_bits, ll_num_bits) = encode_literal_length(sequence.ll);
    let (_, of_add_bits, of_num_bits) = encode_offset(sequence.of);
    let (_, ml_add_bits, ml_num_bits) = encode_match_len(sequence.ml);
    let mut ll_state = ll_mode.table().map(|t| *t.start_state(ll_codes[last]));
    let mut ml_state = ml_mode.table().map(|t| *t.start_state(ml_codes[last]));
    let mut of_state = of_mode.table().map(|t| *t.start_state(of_codes[last]));

    writer.write_bits(ll_add_bits, ll_num_bits);
    writer.write_bits(ml_add_bits, ml_num_bits);
    writer.write_bits(of_add_bits, of_num_bits);

    // encode backwards so the decoder reads the first sequence first
    if sequences.len() > 1 {
        for idx in (0..last).rev() {
            let sequence = sequences[idx];
            let (_, ll_add_bits, ll_num_bits) = encode_literal_length(sequence.ll);
            let (_, of_add_bits, of_num_bits) = encode_offset(sequence.of);
            let (_, ml_add_bits, ml_num_bits) = encode_match_len(sequence.ml);

            write_transition(of_mode, of_codes[idx], &mut of_state, writer);
            write_transition(ml_mode, ml_codes[idx], &mut ml_state, writer);
            write_transition(ll_mode, ll_codes[idx], &mut ll_state, writer);

            writer.write_bits(ll_add_bits, ll_num_bits);
            writer.write_bits(ml_add_bits, ml_num_bits);
            writer.write_bits(of_add_bits, of_num_bits);
        }
    }
    write_state(ml_mode, ml_state, writer);
    write_state(of_mode, of_state, writer);
    write_state(ll_mode, ll_state, writer);

    let bits_to_fill = writer.misaligned();
    if bits_to_fill == 0 {
        writer.write_bits(1u32, 8);
    } else {
        writer.write_bits(1u32, bits_to_fill);
    }
}

/// Writes the bits that move the decoder from `state` to the state for `code`.
/// An RLE stream has no state and spends no bits here.
fn write_transition(
    mode: &FseTableMode<'_>,
    code: u8,
    state: &mut Option<State>,
    writer: &mut BitWriter<&mut Vec<u8>>,
) {
    let (Some(table), Some(current)) = (mode.table(), state.as_mut()) else {
        return;
    };
    let next = *table.next_state(code, current.index);
    writer.write_bits(
        (current.index - next.baseline) as u64,
        next.num_bits as usize,
    );
    *current = next;
}

/// Writes the state the decoder starts from, which is the state we ended at
/// because the stream is read backwards.
fn write_state(
    mode: &FseTableMode<'_>,
    state: Option<State>,
    writer: &mut BitWriter<&mut Vec<u8>>,
) {
    let (Some(table), Some(state)) = (mode.table(), state) else {
        return;
    };
    writer.write_bits(state.index as u64, table.table_size.ilog2() as usize);
}

fn encode_seqnum(seqnum: usize, writer: &mut BitWriter<impl AsMut<Vec<u8>>>) {
    const UPPER_LIMIT: usize = 0xFFFF + 0x7F00;
    match seqnum {
        1..=127 => writer.write_bits(seqnum as u32, 8),
        128..=0x7FFF => {
            let upper = ((seqnum >> 8) | 0x80) as u8;
            let lower = seqnum as u8;
            writer.write_bits(upper, 8);
            writer.write_bits(lower, 8);
        }
        0x8000..=UPPER_LIMIT => {
            let encode = seqnum - 0x7F00;
            let upper = (encode >> 8) as u8;
            let lower = encode as u8;
            writer.write_bits(255u8, 8);
            writer.write_bits(upper, 8);
            writer.write_bits(lower, 8);
        }
        _ => unreachable!(),
    }
}

fn encode_literal_length(len: u32) -> (u8, u32, usize) {
    match len {
        0..=15 => (len as u8, 0, 0),
        16..=17 => (16, len - 16, 1),
        18..=19 => (17, len - 18, 1),
        20..=21 => (18, len - 20, 1),
        22..=23 => (19, len - 22, 1),
        24..=27 => (20, len - 24, 2),
        28..=31 => (21, len - 28, 2),
        32..=39 => (22, len - 32, 3),
        40..=47 => (23, len - 40, 3),
        48..=63 => (24, len - 48, 4),
        64..=127 => (25, len - 64, 6),
        128..=255 => (26, len - 128, 7),
        256..=511 => (27, len - 256, 8),
        512..=1023 => (28, len - 512, 9),
        1024..=2047 => (29, len - 1024, 10),
        2048..=4095 => (30, len - 2048, 11),
        4096..=8191 => (31, len - 4096, 12),
        8192..=16383 => (32, len - 8192, 13),
        16384..=32767 => (33, len - 16384, 14),
        32768..=65535 => (34, len - 32768, 15),
        65536..=131071 => (35, len - 65536, 16),
        131072.. => unreachable!(),
    }
}

fn encode_match_len(len: u32) -> (u8, u32, usize) {
    match len {
        0..=2 => unreachable!(),
        3..=34 => (len as u8 - 3, 0, 0),
        35..=36 => (32, len - 35, 1),
        37..=38 => (33, len - 37, 1),
        39..=40 => (34, len - 39, 1),
        41..=42 => (35, len - 41, 1),
        43..=46 => (36, len - 43, 2),
        47..=50 => (37, len - 47, 2),
        51..=58 => (38, len - 51, 3),
        59..=66 => (39, len - 59, 3),
        67..=82 => (40, len - 67, 4),
        83..=98 => (41, len - 83, 4),
        99..=130 => (42, len - 99, 5),
        131..=258 => (43, len - 131, 7),
        259..=514 => (44, len - 259, 8),
        515..=1026 => (45, len - 515, 9),
        1027..=2050 => (46, len - 1027, 10),
        2051..=4098 => (47, len - 2051, 11),
        4099..=8194 => (48, len - 4099, 12),
        8195..=16386 => (49, len - 8195, 13),
        16387..=32770 => (50, len - 16387, 14),
        32771..=65538 => (51, len - 32771, 15),
        65539..=131074 => (52, len - 65539, 16),
        131075.. => unreachable!(),
    }
}

fn encode_offset(len: u32) -> (u8, u32, usize) {
    let log = len.ilog2();
    let lower = len & ((1 << log) - 1);
    (log as u8, lower, log as usize)
}

fn raw_literals(literals: &[u8], writer: &mut BitWriter<&mut Vec<u8>>) {
    writer.write_bits(0u8, 2);
    // Same header width choice as `ZSTD_noCompressLiterals`: one byte for <= 31
    // literals, two for <= 4095, three above. The 5-bit form writes `(len << 3)` in
    // C, which puts bit 2 (the low Size_Format bit) always zero and uses len's own
    // low bit as the high Size_Format bit - the field below encodes that directly.
    let len = literals.len();
    if len <= 31 {
        writer.write_bits((len << 1) as u32, 6);
    } else if len <= 4095 {
        writer.write_bits(0b01u8, 2);
        writer.write_bits(len as u32, 12);
    } else {
        writer.write_bits(0b11u8, 2);
        writer.write_bits(len as u32, 20);
    }
    writer.append_bytes(literals);
}

fn compress_literals(
    literals: &[u8],
    last_table: Option<&huff0_encoder::HuffmanTable>,
    writer: &mut BitWriter<&mut Vec<u8>>,
) -> Option<huff0_encoder::HuffmanTable> {
    let reset_idx = writer.index();

    let new_encoder_table = huff0_encoder::HuffmanTable::build_from_data(literals);

    let (encoder_table, new_table) = if let Some(_table) = last_table {
        if let Some(diff) = _table.can_encode(&new_encoder_table) {
            // TODO this is a very simple heuristic, maybe we should try to do better
            if diff > 5 {
                (&new_encoder_table, true)
            } else {
                (_table, false)
            }
        } else {
            (&new_encoder_table, true)
        }
    } else {
        (&new_encoder_table, true)
    };

    if new_table {
        writer.write_bits(2u8, 2); // compressed literals type
    } else {
        writer.write_bits(3u8, 2); // treeless compressed literals type
    }

    // `ZSTD_compressLiterals` picks a single stream below 256 literals; the jump
    // table of the 4-stream mode costs 6 bytes and buys nothing at this size.
    let (size_format, size_bits) = match literals.len() {
        0..256 => (0b00u8, 10),
        256..1024 => (0b01, 10),
        1024..16384 => (0b10, 14),
        16384..262144 => (0b11, 18),
        _ => unimplemented!("too many literals"),
    };

    writer.write_bits(size_format, 2);
    writer.write_bits(literals.len() as u32, size_bits);
    let size_index = writer.index();
    writer.write_bits(0u32, size_bits);
    let index_before = writer.index();
    let mut encoder = huff0_encoder::HuffmanEncoder::new(encoder_table, writer);
    let table_written = if size_format == 0 {
        encoder.encode(literals, new_table)
    } else {
        encoder.encode4x(literals, new_table)
    };
    // The weight table may have no legal description at all (a degenerate FSE
    // table, see `HuffmanEncoder::write_table`); such literals are stored raw.
    if !table_written {
        writer.reset_to(reset_idx);
        raw_literals(literals, writer);
        return None;
    }
    let encoded_len = (writer.index() - index_before) / 8;
    writer.change_bits(size_index, encoded_len as u64, size_bits);
    let total_len = (writer.index() - reset_idx) / 8;

    // If encoded len is bigger than the raw literals we are better off just writing the raw literals here
    if total_len >= literals.len() {
        writer.reset_to(reset_idx);
        raw_literals(literals, writer);
        None
    } else if new_table {
        Some(new_encoder_table)
    } else {
        None
    }
}

#[cfg(test)]
mod table_choice {
    use super::{choose_table, FseTableMode, SeqCode};
    use crate::fse::fse_encoder::build_table_from_data;
    use alloc::vec::Vec;

    /// `choose_table` works on whole sequences; the tests only care about one of the
    /// three symbols, so the rest are left at zero and that symbol is selected.
    fn codes(values: &[u8]) -> alloc::vec::Vec<SeqCode> {
        values
            .iter()
            .map(|&value| SeqCode {
                ll: value,
                ll_add: 0,
                ll_bits: 0,
                ml: 0,
                ml_add: 0,
                ml_bits: 0,
                of: 0,
                of_add: 0,
                of_bits: 0,
            })
            .collect()
    }

    /// The real path counts the three histograms in one pass and hands them over; the
    /// tests exercise one stream, so they count just that one.
    fn choose_ll<'a>(
        previous: Option<&'a crate::fse::fse_encoder::FSETable>,
        default: Option<&'a crate::fse::fse_encoder::FSETable>,
        default_log: u8,
        codes: &[SeqCode],
        max_log: u8,
    ) -> FseTableMode<'a> {
        let mut counts = [0u32; 256];
        let mut most_frequent = 0;
        for code in codes {
            counts[code.ll as usize] += 1;
            most_frequent = most_frequent.max(counts[code.ll as usize]);
        }
        let first = codes.first().map(|code| code.ll).unwrap_or(0);
        choose_table(
            previous,
            default,
            default_log,
            &super::Stream {
                codes,
                counts: &counts,
                most_frequent,
                first,
                pick: |c| c.ll,
            },
            max_log,
        )
    }

    /// A stream of one repeated symbol needs no table at all.
    #[test]
    fn one_symbol_chooses_rle() {
        let codes = codes(&[7u8; 500]);
        match choose_ll(None, None, 6, &codes, 9) {
            FseTableMode::Rle(symbol) => assert_eq!(symbol, 7),
            _ => panic!("expected an RLE table for a single-symbol stream"),
        }
    }

    /// A block with a handful of sequences cannot pay for a description, so the
    /// default distribution is used - the reference's rule for the fast strategy.
    #[test]
    fn few_sequences_choose_the_default_table() {
        let default = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 6, false);
        let codes = codes(&[1u8, 2, 3, 1, 2, 3, 1, 2]);
        assert!(matches!(
            choose_ll(None, Some(&default), 6, &codes, 9),
            FseTableMode::Predefined(_)
        ));
    }

    /// A block big enough to amortise a description builds its own table.
    #[test]
    fn many_sequences_build_a_table() {
        let default = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 6, false);
        let codes = codes(&(0..300).map(|i| (i % 5) as u8).collect::<Vec<u8>>());
        assert!(matches!(
            choose_ll(None, Some(&default), 6, &codes, 9),
            FseTableMode::Encoded(_)
        ));
    }

    /// A table that already knows every symbol of the block is repeated instead of
    /// written again, which is what makes multi-block frames cheaper.
    #[test]
    fn known_symbols_repeat_the_previous_table() {
        let previous = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 9, false);
        let default = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 6, false);
        let codes = codes(&[1u8, 2, 3, 1, 2, 3]);
        assert!(matches!(
            choose_ll(Some(&previous), Some(&default), 6, &codes, 9),
            FseTableMode::RepeateLast(_)
        ));
    }

    /// Repeating a table that never saw a symbol in this block would look up an
    /// empty state list, so a fresh table is built instead.
    #[test]
    fn unseen_symbol_builds_a_new_table() {
        let previous = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 9, false);
        let default = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 6, false);
        let codes = codes(&(0..300).map(|i| [1u8, 2, 9][i % 3]).collect::<Vec<u8>>());
        assert!(matches!(
            choose_ll(Some(&previous), Some(&default), 6, &codes, 9),
            FseTableMode::Encoded(_)
        ));
    }
}
