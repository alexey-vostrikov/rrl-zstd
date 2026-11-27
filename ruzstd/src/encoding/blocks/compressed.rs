use alloc::vec::Vec;

use crate::{
    bit_io::BitWriter,
    encoding::frame_compressor::CompressState,
    encoding::{Matcher, Sequence},
    fse::fse_encoder::{build_table_from_data, FSETable, State},
    huff0::huff0_encoder,
};

/// Initial repeat-offset history of a frame.
///
/// Must stay in sync with [`crate::decoding::scratch::ScratchState`]: the decoder
/// starts from the same three values, and any mismatch would silently shift every
/// repeat-offset code we emit.
pub const INITIAL_REP_OFFSETS: [u32; 3] = [1, 4, 8];

/// Turns a real match offset into the `of` value stored in a sequence, keeping the
/// three-entry repeat-offset history exactly as the decoder will.
///
/// The decoder side is [`crate::decoding::sequence_execution::do_offset_history`];
/// both are tested against each other, see the tests at the bottom of this file.
#[derive(Debug, Clone)]
pub(crate) struct OffsetHistory {
    rep: [u32; 3],
}

impl OffsetHistory {
    pub(crate) fn new(rep: [u32; 3]) -> Self {
        Self { rep }
    }

    pub(crate) fn into_history(self) -> [u32; 3] {
        self.rep
    }

    /// Pick the `of` value that decodes back to `offset` and advance the history
    /// the way the decoder will when it reads that value.
    ///
    /// With a non-empty literal run, `of` 1..=3 refer to the history entries 0..3.
    /// With an empty literal run the reference is shifted by one: `of` 1 and 2 mean
    /// history entries 1 and 2, and `of` 3 means "history[0] - 1". That shift is
    /// why encoding an offset of `history[0]` directly is impossible when the
    /// literal run is empty - such an offset has to go out as a new offset.
    pub(crate) fn encode(&mut self, offset: u32, lit_len: u32) -> u32 {
        let [r0, r1, r2] = self.rep;
        assert!(
            offset > 0,
            "matcher produced a zero offset, which has no zstd encoding"
        );

        if lit_len > 0 {
            if offset == r0 {
                1 // the only code that leaves the history untouched
            } else if offset == r1 {
                self.rep = [r1, r0, r2];
                2
            } else if offset == r2 {
                self.rep = [r2, r0, r1];
                3
            } else {
                self.rep = [offset, r0, r1];
                offset + 3
            }
        } else if offset == r1 {
            self.rep = [r1, r0, r2];
            1
        } else if offset == r2 {
            self.rep = [r2, r0, r1];
            2
        } else if r0 > 1 && offset == r0 - 1 {
            self.rep = [offset, r0, r1];
            3
        } else {
            self.rep = [offset, r0, r1];
            offset + 3
        }
    }
}

/// A block of [`crate::common::BlockType::Compressed`]
pub fn compress_block<M: Matcher>(state: &mut CompressState<M>, output: &mut Vec<u8>) {
    let mut literals_vec = Vec::new();
    let mut sequences = Vec::new();
    let mut history = OffsetHistory::new(state.rep_offsets);
    state.matcher.start_matching(|seq| match seq {
        Sequence::Literals { literals } => literals_vec.extend_from_slice(literals),
        Sequence::Triple {
            literals,
            offset,
            match_len,
        } => {
            literals_vec.extend_from_slice(literals);
            let ll = literals.len() as u32;
            let of = history.encode(offset as u32, ll);
            sequences.push(crate::blocks::sequence_section::Sequence {
                ll,
                ml: match_len as u32,
                of,
            });
        }
    });
    state.rep_offsets = history.into_history();

    // literals section

    let mut writer = BitWriter::from(output);
    if literals_vec.len() > 1024 {
        if let Some(table) =
            compress_literals(&literals_vec, state.last_huff_table.as_ref(), &mut writer)
        {
            state.last_huff_table.replace(table);
        }
    } else {
        raw_literals(&literals_vec, &mut writer);
    }

    // sequences section

    if sequences.is_empty() {
        writer.write_bits(0u8, 8);
    } else {
        encode_seqnum(sequences.len(), &mut writer);

        // Choose the tables
        // TODO store previously used tables
        let ll_mode = choose_table(
            state.fse_tables.ll_previous.as_ref(),
            &state.fse_tables.ll_default,
            sequences.iter().map(|seq| encode_literal_length(seq.ll).0),
            9,
        );
        let ml_mode = choose_table(
            state.fse_tables.ml_previous.as_ref(),
            &state.fse_tables.ml_default,
            sequences.iter().map(|seq| encode_match_len(seq.ml).0),
            9,
        );
        let of_mode = choose_table(
            state.fse_tables.of_previous.as_ref(),
            &state.fse_tables.of_default,
            sequences.iter().map(|seq| encode_offset(seq.of).0),
            8,
        );

        writer.write_bits(encode_fse_table_modes(&ll_mode, &ml_mode, &of_mode), 8);

        encode_table(&ll_mode, &mut writer);
        encode_table(&of_mode, &mut writer);
        encode_table(&ml_mode, &mut writer);

        encode_sequences(
            &sequences,
            &mut writer,
            ll_mode.as_ref(),
            ml_mode.as_ref(),
            of_mode.as_ref(),
        );

        if let FseTableMode::Encoded(table) = ll_mode {
            state.fse_tables.ll_previous = Some(table)
        }
        if let FseTableMode::Encoded(table) = ml_mode {
            state.fse_tables.ml_previous = Some(table)
        }
        if let FseTableMode::Encoded(table) = of_mode {
            state.fse_tables.of_previous = Some(table)
        }
    }
    writer.flush();
}

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
enum FseTableMode<'a> {
    Predefined(&'a FSETable),
    Encoded(FSETable),
    RepeateLast(&'a FSETable),
}

impl FseTableMode<'_> {
    pub fn as_ref(&self) -> &FSETable {
        match self {
            Self::Predefined(t) => t,
            Self::RepeateLast(t) => t,
            Self::Encoded(t) => t,
        }
    }
}

fn choose_table<'a>(
    previous: Option<&'a FSETable>,
    default_table: &'a FSETable,
    data: impl Iterator<Item = u8>,
    max_log: u8,
) -> FseTableMode<'a> {
    // TODO check if the new table is better than the predefined and previous table
    let use_new_table = true;
    let use_previous_table = false;
    if use_previous_table {
        FseTableMode::RepeateLast(previous.unwrap())
    } else if use_new_table {
        FseTableMode::Encoded(build_table_from_data(data, max_log, true))
    } else {
        FseTableMode::Predefined(default_table)
    }
}

fn encode_table(mode: &FseTableMode<'_>, writer: &mut BitWriter<&mut Vec<u8>>) {
    match mode {
        FseTableMode::Predefined(_) => {}
        FseTableMode::RepeateLast(_) => {}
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
            FseTableMode::Encoded(_) => 2,
            FseTableMode::RepeateLast(_) => 3,
        }
    }
    mode_to_bits(ll_mode) << 6 | mode_to_bits(of_mode) << 4 | mode_to_bits(ml_mode) << 2
}

fn encode_sequences(
    sequences: &[crate::blocks::sequence_section::Sequence],
    writer: &mut BitWriter<&mut Vec<u8>>,
    ll_table: &FSETable,
    ml_table: &FSETable,
    of_table: &FSETable,
) {
    let sequence = sequences[sequences.len() - 1];
    let (ll_code, ll_add_bits, ll_num_bits) = encode_literal_length(sequence.ll);
    let (of_code, of_add_bits, of_num_bits) = encode_offset(sequence.of);
    let (ml_code, ml_add_bits, ml_num_bits) = encode_match_len(sequence.ml);
    let mut ll_state: &State = ll_table.start_state(ll_code);
    let mut ml_state: &State = ml_table.start_state(ml_code);
    let mut of_state: &State = of_table.start_state(of_code);

    writer.write_bits(ll_add_bits, ll_num_bits);
    writer.write_bits(ml_add_bits, ml_num_bits);
    writer.write_bits(of_add_bits, of_num_bits);

    // encode backwards so the decoder reads the first sequence first
    if sequences.len() > 1 {
        for sequence in (0..=sequences.len() - 2).rev() {
            let sequence = sequences[sequence];
            let (ll_code, ll_add_bits, ll_num_bits) = encode_literal_length(sequence.ll);
            let (of_code, of_add_bits, of_num_bits) = encode_offset(sequence.of);
            let (ml_code, ml_add_bits, ml_num_bits) = encode_match_len(sequence.ml);

            {
                let next = of_table.next_state(of_code, of_state.index);
                let diff = of_state.index - next.baseline;
                writer.write_bits(diff as u64, next.num_bits as usize);
                of_state = next;
            }
            {
                let next = ml_table.next_state(ml_code, ml_state.index);
                let diff = ml_state.index - next.baseline;
                writer.write_bits(diff as u64, next.num_bits as usize);
                ml_state = next;
            }
            {
                let next = ll_table.next_state(ll_code, ll_state.index);
                let diff = ll_state.index - next.baseline;
                writer.write_bits(diff as u64, next.num_bits as usize);
                ll_state = next;
            }

            writer.write_bits(ll_add_bits, ll_num_bits);
            writer.write_bits(ml_add_bits, ml_num_bits);
            writer.write_bits(of_add_bits, of_num_bits);
        }
    }
    writer.write_bits(ml_state.index as u64, ml_table.table_size.ilog2() as usize);
    writer.write_bits(of_state.index as u64, of_table.table_size.ilog2() as usize);
    writer.write_bits(ll_state.index as u64, ll_table.table_size.ilog2() as usize);

    let bits_to_fill = writer.misaligned();
    if bits_to_fill == 0 {
        writer.write_bits(1u32, 8);
    } else {
        writer.write_bits(1u32, bits_to_fill);
    }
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
    writer.write_bits(0b11u8, 2);
    writer.write_bits(literals.len() as u32, 20);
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

    let (size_format, size_bits) = match literals.len() {
        0..6 => (0b00u8, 10),
        6..1024 => (0b01, 10),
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
    if size_format == 0 {
        encoder.encode(literals, new_table)
    } else {
        encoder.encode4x(literals, new_table)
    };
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
mod tests {
    use super::{OffsetHistory, INITIAL_REP_OFFSETS};
    use crate::decoding::sequence_execution::do_offset_history;

    /// Deterministic xorshift so that a failure is reproducible without pulling in
    /// a random number generator.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u32 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            (x >> 32) as u32
        }

        fn below(&mut self, bound: u32) -> u32 {
            self.next() % bound
        }
    }

    /// The `of` value we emit has to be decoded back into the offset the matcher
    /// produced, and both sides have to end up with the same history. Driving the
    /// encoder and the real decoder function over the same stream of
    /// (offset, literal length) pairs is what keeps them from drifting apart.
    #[test]
    fn encoded_offsets_decode_back_to_the_same_offsets() {
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        let mut encoder = OffsetHistory::new(INITIAL_REP_OFFSETS);
        let mut decoder = INITIAL_REP_OFFSETS;

        for step in 0..20_000 {
            // Bias the pool towards the values currently in the history, so that
            // all three repeat codes and the "history[0] - 1" corner are actually
            // reached instead of drowning in new offsets.
            let offset = match rng.below(10) {
                0..=4 => {
                    let pick = decoder[rng.below(3) as usize];
                    if pick > 1 {
                        pick
                    } else {
                        1 + rng.below(64)
                    }
                }
                5 => decoder[0].saturating_sub(1).max(1),
                6 => 1 + rng.below(3),
                7 => decoder[rng.below(3) as usize] + 1,
                _ => 1 + rng.below(4096),
            };
            let lit_len = if rng.below(4) == 0 {
                0
            } else {
                1 + rng.below(40)
            };

            let of = encoder.encode(offset, lit_len);
            let decoded = do_offset_history(of, lit_len, &mut decoder);

            assert!(of > 0, "of must never be zero");
            assert_eq!(
                decoded, offset,
                "step {step}: of={of} decoded to {decoded}, wanted {offset} (lit_len={lit_len})"
            );
            assert_eq!(encoder.rep, decoder, "step {step}: offset history diverged");
        }
    }

    /// Repeat codes have to be preferred over a fresh offset, otherwise the whole
    /// exercise is pointless: this pins the codes down example by example.
    #[test]
    fn repeat_codes_are_used_when_the_offset_is_in_the_history() {
        let mut history = OffsetHistory::new([100, 200, 300]);

        // Non-empty literal run: 1/2/3 address history entries 0/1/2 directly.
        assert_eq!(history.encode(100, 5), 1); // history untouched
        assert_eq!(history.encode(300, 5), 3); // shift -> [300, 100, 200]
        assert_eq!(history.into_history(), [300, 100, 200]);

        let mut history = OffsetHistory::new([100, 200, 300]);
        assert_eq!(history.encode(300, 1), 3); // -> [300, 100, 200]

        // Empty literal run shifts the reference by one: 1 and 2 address
        // history entries 1 and 2, and 3 means "history[0] - 1".
        let mut history = OffsetHistory::new([100, 200, 300]);
        assert_eq!(history.encode(200, 0), 1);
        assert_eq!(history.into_history(), [200, 100, 300]);

        let mut history = OffsetHistory::new([100, 200, 300]);
        assert_eq!(history.encode(300, 0), 2);
        assert_eq!(history.into_history(), [300, 100, 200]);

        let mut history = OffsetHistory::new([100, 200, 300]);
        assert_eq!(history.encode(99, 0), 3);
        assert_eq!(history.into_history(), [99, 100, 200]);

        // history[0] itself cannot be addressed with an empty literal run.
        let mut history = OffsetHistory::new([100, 200, 300]);
        assert_eq!(history.encode(100, 0), 103);
        assert_eq!(history.into_history(), [100, 100, 200]);
    }

    /// A freshly created frame must not inherit the history of the previous one.
    #[test]
    fn history_starts_from_the_decoder_initial_state() {
        let scratch = crate::decoding::scratch::DecoderScratch::new(1024 * 128);
        assert_eq!(INITIAL_REP_OFFSETS, scratch.offset_hist);
    }
}
