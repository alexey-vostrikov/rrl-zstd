use super::next_position;
use crate::bit_io::BitWriter;
use crate::common::highbit;
use alloc::vec::Vec;

pub(crate) struct FSEEncoder<'output, V: AsMut<Vec<u8>>> {
    pub(super) table: FSETable,
    writer: &'output mut BitWriter<V>,
}

impl<V: AsMut<Vec<u8>>> FSEEncoder<'_, V> {
    pub fn new(table: FSETable, writer: &mut BitWriter<V>) -> FSEEncoder<'_, V> {
        FSEEncoder { table, writer }
    }

    #[cfg(any(test, feature = "fuzz_exports"))]
    pub fn into_table(self) -> FSETable {
        self.table
    }

    /// Encodes the data using the provided table
    /// Writes
    /// * Table description
    /// * Encoded data
    /// * Last state index
    /// * Padding bits to fill up last byte
    #[cfg(any(test, feature = "fuzz_exports"))]
    pub fn encode(&mut self, data: &[u8]) {
        self.write_table();

        let mut state = self.table.start_state(data[data.len() - 1]);
        for x in data[0..data.len() - 1].iter().rev().copied() {
            let next = self.table.next_state(x, state.index);
            let diff = state.index - next.baseline;
            self.writer.write_bits(diff as u64, next.num_bits as usize);
            state = next;
        }
        self.writer
            .write_bits(state.index as u64, self.acc_log() as usize);

        let bits_to_fill = self.writer.misaligned();
        if bits_to_fill == 0 {
            self.writer.write_bits(1u32, 8);
        } else {
            self.writer.write_bits(1u32, bits_to_fill);
        }
    }

    /// Encodes the data using the provided table but with two interleaved streams
    /// Writes
    /// * Table description
    /// * Encoded data with two interleaved states
    /// * Both Last state indexes
    /// * Padding bits to fill up last byte
    pub fn encode_interleaved(&mut self, data: &[u8]) {
        self.write_table();

        // Slots, not `&State`: the transition is arithmetic over the reference's
        // `FSE_symbolCompressionTransform`, and the state lists it used to walk are a test-time
        // view of the same table (`start_slot_matches_the_smallest_index` pins the equivalence).
        // Walking them here meant building them for every table, including the ones a small
        // block throws away.
        let mut state_1 = self.table.start_slot(data[data.len() - 1]);
        let mut state_2 = self.table.start_slot(data[data.len() - 2]);

        // The first two symbols are represented by the start states
        // Then encode the state transitions for two symbols at a time
        let mut idx = data.len() - 4;
        loop {
            {
                let (bits, count, next) = self.table.transition(data[idx + 1], state_1);
                self.writer.write_bits(bits, count);
                state_1 = next;
            }
            {
                let (bits, count, next) = self.table.transition(data[idx], state_2);
                self.writer.write_bits(bits, count);
                state_2 = next;
            }

            if idx < 2 {
                break;
            }
            idx -= 2;
        }

        // Determine if we have an even or odd number of symbols to encode
        // If odd we need to encode the last states transition and encode the final states in the flipped order
        if idx == 1 {
            let (bits, count, next) = self.table.transition(data[0], state_1);
            self.writer.write_bits(bits, count);
            state_1 = next;

            self.writer
                .write_bits(state_2 as u64, self.acc_log() as usize);
            self.writer
                .write_bits(state_1 as u64, self.acc_log() as usize);
        } else {
            self.writer
                .write_bits(state_1 as u64, self.acc_log() as usize);
            self.writer
                .write_bits(state_2 as u64, self.acc_log() as usize);
        }

        let bits_to_fill = self.writer.misaligned();
        if bits_to_fill == 0 {
            self.writer.write_bits(1u32, 8);
        } else {
            self.writer.write_bits(1u32, bits_to_fill);
        }
    }

    fn write_table(&mut self) {
        self.table.write_table(self.writer);
    }

    pub(super) fn acc_log(&self) -> u8 {
        self.table.acc_log()
    }
}

#[derive(Debug, Clone)]
pub struct FSETable {
    /// The normalized probability of each symbol, indexed by symbol: the number of table slots
    /// the symbol owns, or `-1` for the low-probability state.
    ///
    /// Held on its own rather than read out of `states` because the encoder only ever needs the
    /// numbers: choosing between tables costs them out, and the transition itself is arithmetic
    /// over [`FastEncoding`]. The per-symbol state lists are a test-time convenience (see
    /// `states`), and building them was a third of a small block's encode.
    pub(super) probabilities: [i32; 256],
    /// The same distribution as state lists, sorted by baseline for a binary search.
    ///
    /// Only the reference-style walking encoders (`encode`, `encode_interleaved`) read these, and
    /// those exist for tests and the fuzz exports - the production path goes through
    /// [`Self::transition`]. Built only there, because a table of 256 symbols with a `Vec` each is
    /// hundreds of allocations for a table that is thrown away when the block is 1.5 KB.
    #[cfg(any(test, feature = "fuzz_exports"))]
    pub(super) states: [SymbolStates; 256],
    /// Sum of all states.states.len()
    pub(crate) table_size: usize,
    /// The same table in the layout the reference encodes from: one flat array of
    /// slots plus two constants per symbol. Looked up by arithmetic, never searched.
    fast: FastEncoding,
}

/// `FSE_buildCTable_wksp`'s compression tables: `FSE_symbolCompressionTransform` and
/// the `stateTable` it indexes.
///
/// The encoder's question is "given that I am in this state, which bits do I write for
/// this symbol and where do I land". The reference answers it as
/// `nbBits = (value + deltaNbBits) >> 16` and
/// `next = stateTable[(value >> nbBits) + deltaFindState]` - two array reads and no
/// search. The per-symbol representation above needs a binary search over up to
/// `1 << tableLog` entries to answer the same, and it runs once per symbol per
/// sequence.
#[derive(Debug, Clone)]
struct FastEncoding {
    /// `state_table[i]` is the slot the encoder moves to.
    state_table: Vec<u16>,
    /// Per symbol: `(delta_nb_bits, delta_find_state)`.
    delta: Vec<(u32, i32)>,
}

impl FSETable {
    /// Bits to write and the slot to move to, from a state the encoder is in.
    ///
    /// `slot` is the state's index in `0..table_size`; the reference works with
    /// `table_size + slot`, which is why the value is offset here.
    #[inline(always)]
    pub(crate) fn transition(&self, symbol: u8, slot: usize) -> (u64, usize, usize) {
        let (delta_nb_bits, delta_find_state) = self.fast.delta[symbol as usize];
        let value = (self.table_size + slot) as u32;
        let num_bits = ((value + delta_nb_bits) >> 16) as usize;
        let bits = (value & ((1u32 << num_bits) - 1)) as u64;
        let index = ((value >> num_bits) as i32 + delta_find_state) as usize;
        (bits, num_bits, self.fast.state_table[index] as usize)
    }

    /// The slot a lane starts from, per `FSE_initCState2`.
    ///
    /// The reference picks the symbol's smallest state index - saving the cost of that
    /// symbol - and computes it arithmetically from the same constants.
    #[inline(always)]
    pub(crate) fn start_slot(&self, symbol: u8) -> usize {
        let (delta_nb_bits, delta_find_state) = self.fast.delta[symbol as usize];
        let num_bits = (delta_nb_bits + (1 << 15)) >> 16;
        let value = (num_bits << 16) - delta_nb_bits;
        let index = ((value >> num_bits) as i32 + delta_find_state) as usize;
        self.fast.state_table[index] as usize
    }

    #[cfg(any(test, feature = "fuzz_exports"))]
    pub(crate) fn next_state(&self, symbol: u8, idx: usize) -> &State {
        let states = &self.states[symbol as usize];
        states.get(idx, self.table_size)
    }

    /// Whether some symbol owns the entire probability space. Every transition out
    /// of such a state costs zero bits, so a stream built with this table has no
    /// detectable end: the reference compressors refuse to emit one.
    pub(crate) fn is_degenerate(&self) -> bool {
        self.probabilities
            .iter()
            .any(|&prob| prob as usize >= self.table_size)
    }

    #[cfg(any(test, feature = "fuzz_exports"))]
    pub(crate) fn start_state(&self, symbol: u8) -> &State {
        // The reference's `FSE_initCState2` starts each lane at the symbol's first
        // state in spread order: the smallest *state index*, not the smallest
        // target baseline. For tables where every symbol has probability at most
        // half the table, the two coincide; with a 0-bit state (probability above
        // half) the smallest-baseline entry is one spread step later, and the whole
        // lane chain shifts by that offset - the decoder then stops one symbol late
        // and reads the final symbol off the end.
        let states = &self.states[symbol as usize];
        states.states.iter().min_by_key(|st| st.index).unwrap()
    }

    /// `FSE_getMaxNbBits`: the padded cost of `symbol`, in whole bits.
    ///
    /// `deltaNbBits` is the same constant the transition arithmetic uses; the reference's
    /// `FSE_getMaxNbBits` rounds `deltaNbBits + (1 << 16) - 1` up by sixteen places. A symbol with
    /// zero probability gets the table's `tableLog + 1`, which is the fake cost the comment on
    /// `FSE_getMaxNbBits` promises and the optimal parser's dictionary seeding relies on.
    pub(crate) fn max_nb_bits(&self, symbol: u8) -> u32 {
        let (delta_nb_bits, _) = self.fast.delta[symbol as usize];
        (delta_nb_bits + ((1 << 16) - 1)) >> 16
    }

    pub fn acc_log(&self) -> u8 {
        self.table_size.ilog2() as u8
    }

    /// The normalized probability of `symbol`, in table slots, or `-1` for a symbol the
    /// table gives the low-probability state.
    ///
    /// The table-selection code compares what a table would cost to what a fresh one would,
    /// and that needs the per-symbol weights, not the flat state array.
    pub(crate) fn probability(&self, symbol: usize) -> i32 {
        self.probabilities[symbol]
    }

    pub(crate) fn write_table<V: AsMut<Vec<u8>>>(&self, writer: &mut BitWriter<V>) {
        write_probabilities(writer, self.acc_log(), |i| {
            self.probabilities.get(i).copied().unwrap_or(0)
        });
    }
}

/// The table description on the wire, from a distribution alone.
///
/// [`FSETable::write_table`] writes the same bits out of a built table; this entry point exists so
/// the cost of an option can be measured before the transitions are built. Same code, so the two
/// cannot disagree.
pub fn description_bits(probs: &[i32], acc_log: u8) -> usize {
    let mut writer = BitWriter::new();
    write_probabilities(&mut writer, acc_log, |i| probs.get(i).copied().unwrap_or(0));
    writer.index()
}

/// `FSE_writeNCount`: the header that tells the decoder which distribution was used.
fn write_probabilities<V: AsMut<Vec<u8>>>(
    writer: &mut BitWriter<V>,
    acc_log: u8,
    mut probability: impl FnMut(usize) -> i32,
) {
    writer.write_bits(acc_log - 5, 4);
    let mut probability_counter = 0usize;
    let probability_sum = 1usize << acc_log;

    let mut prob_idx = 0usize;
    while probability_counter < probability_sum {
        let max_remaining_value = probability_sum - probability_counter + 1;
        let bits_to_write = max_remaining_value.ilog2() + 1;
        let low_threshold = ((1 << bits_to_write) - 1) - (max_remaining_value);
        let mask = (1 << (bits_to_write - 1)) - 1;

        let prob = probability(prob_idx);
        prob_idx += 1;
        let value = (prob + 1) as u32;
        if value < low_threshold as u32 {
            writer.write_bits(value, bits_to_write as usize - 1);
        } else if value > mask {
            writer.write_bits(value + low_threshold as u32, bits_to_write as usize);
        } else {
            writer.write_bits(value, bits_to_write as usize);
        }

        if prob == -1 {
            probability_counter += 1;
        } else if prob > 0 {
            probability_counter += prob as usize;
        } else {
            let mut zeros = 0u8;
            while probability(prob_idx) == 0 {
                zeros += 1;
                prob_idx += 1;
                if zeros == 3 {
                    writer.write_bits(3u8, 2);
                    zeros = 0;
                }
            }
            writer.write_bits(zeros, 2);
        }
    }
    writer.write_bits(0u8, writer.misaligned());
}

/// Per-symbol state lists: the reference-style walking encoders' view of a table.
///
/// Test and fuzz-export only - see [`FSETable::states`].
#[cfg(any(test, feature = "fuzz_exports"))]
#[derive(Debug, Clone)]
pub(super) struct SymbolStates {
    /// Sorted by baseline to allow easy lookup using an index
    pub(super) states: Vec<State>,
    pub(super) probability: i32,
}

#[cfg(any(test, feature = "fuzz_exports"))]
impl SymbolStates {
    /// The entry whose range covers `idx`.
    ///
    /// The entries are sorted by `baseline` and their ranges partition
    /// `0..max_idx`, so the answer is a binary search - the previous form estimated a
    /// start position with a division and scanned from there, and this runs three
    /// times per sequence written (once per FSE stream).
    fn get(&self, idx: usize, _max_idx: usize) -> &State {
        let at = self.states.partition_point(|state| state.baseline <= idx);
        // `partition_point` returns the count of entries that start at or below `idx`;
        // the covering entry is the last of them. An `idx` below the first baseline
        // cannot happen: the entries begin at zero.
        let state = &self.states[at.saturating_sub(1)];
        // The search is only as good as the invariant it relies on: the entries are
        // sorted and their ranges partition the table. Checked where it is free.
        debug_assert!(
            state.contains(idx),
            "state search missed: idx {idx} not in [{}, {}]",
            state.baseline,
            state.last_index
        );
        state
    }
}

/// One state of the reference's walking encoder: the slot, the bits it is entered with and the
/// range of slots it targets.
///
/// Test and fuzz-export only since the encoder moved to [`FSETable::transition`]; the production
/// path keeps the same table in the flat layout instead of these per-symbol entries.
#[cfg(any(test, feature = "fuzz_exports"))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct State {
    /// How many bits the range of this state needs to be encoded as
    pub(crate) num_bits: u8,
    /// The first index targeted by this state
    pub(crate) baseline: usize,
    /// The last index targeted by this state (baseline + the maximum number with numbits bits allows)
    pub(crate) last_index: usize,
    /// Index of this state in the decoding table
    pub(crate) index: usize,
}

#[cfg(any(test, feature = "fuzz_exports"))]
impl State {
    fn contains(&self, idx: usize) -> bool {
        self.baseline <= idx && self.last_index >= idx
    }
}

/// Same table as [`build_table_from_data`], from a histogram that is already counted.
///
/// The caller walks the codes once and keeps the three histograms; recounting here
/// would be a fourth pass over the same symbols. The widening to `usize` is what the
/// normalization works in, and it is a 256-entry copy rather than a scan of the block.
pub fn build_table_from_histogram(
    counts: &[u32; 256],
    max_log: u8,
    avoid_0_numbit: bool,
    last_symbol: Option<u8>,
) -> FSETable {
    let mut probs = [0i32; 256];
    let (len, acc_log) =
        normalize_histogram(counts, max_log, avoid_0_numbit, last_symbol, &mut probs);
    build_table_from_probabilities(&probs[..len], acc_log)
}

/// The normalized distribution a histogram would be encoded with, and the table log.
///
/// Split out of [`build_table_from_histogram`] because choosing a table needs the *cost* of the
/// encoded option - its description bits plus the entropy of the counts - and not the state
/// transitions. Building the transitions to measure them cost a third of a small block's encode
/// even when the predefined or repeat table won the comparison and the fresh table was thrown
/// away; with the distribution in hand the cost is exact and the table is built only for the
/// option that is actually used.
pub fn normalize_histogram(
    counts: &[u32; 256],
    max_log: u8,
    avoid_0_numbit: bool,
    last_symbol: Option<u8>,
    out: &mut [i32; 256],
) -> (usize, u8) {
    let mut last = 0;
    for (idx, count) in counts.iter().copied().enumerate() {
        if count > 0 {
            last = idx;
        }
    }
    let mut wide = [0usize; 256];
    for (dst, src) in wide[..=last].iter_mut().zip(&counts[..=last]) {
        *dst = *src as usize;
    }
    let full_total: usize = wide[..=last].iter().sum();
    // `ZSTD_buildCTable` takes one occurrence of the stream's *last* symbol out of the histogram
    // before normalising, because that symbol is written by `FSE_initCState2` and never crosses a
    // transition - so it does not weigh the table the way the others do. The table log, however, is
    // still derived from the full count (`FSE_optimalTableLog(FSELog, nbSeq, max)`, before the
    // decrement). Leaving both alone shifted a normalised probability by one slot on blocks whose
    // last symbol is frequent, which is a whole different table description and a different bit
    // stream after it.
    if let Some(symbol) = last_symbol {
        let index = symbol as usize;
        if index <= last && wide[index] > 1 {
            wide[index] -= 1;
        }
    }
    normalize_counts(&wide[..=last], max_log, avoid_0_numbit, full_total, out)
}

pub fn build_table_from_data(
    data: impl Iterator<Item = u8>,
    max_log: u8,
    avoid_0_numbit: bool,
) -> FSETable {
    let mut counts = [0; 256];
    let mut max_symbol = 0;
    for x in data {
        counts[x as usize] += 1;
    }
    for (idx, count) in counts.iter().copied().enumerate() {
        if count > 0 {
            max_symbol = idx;
        }
    }
    build_table_from_counts(&counts[..=max_symbol], max_log, avoid_0_numbit)
}

fn build_table_from_counts(counts: &[usize], max_log: u8, avoid_0_numbit: bool) -> FSETable {
    let total: usize = counts.iter().sum();
    let mut probs = [0i32; 256];
    let (len, acc_log) = normalize_counts(counts, max_log, avoid_0_numbit, total, &mut probs);
    build_table_from_probabilities(&probs[..len], acc_log)
}

/// [`build_table_from_counts`] without the transitions: the distribution and the table log.
fn normalize_counts(
    counts: &[usize],
    max_log: u8,
    avoid_0_numbit: bool,
    total: usize,
    out: &mut [i32; 256],
) -> (usize, u8) {
    assert!(total > 0, "an empty symbol stream has no table");
    let max_symbol_value = counts.len() - 1;

    // Reference pipeline: pick the table log first (`FSE_optimalTableLog`), then
    // normalize the counts into it (`FSE_normalizeCount`). The previous code
    // rescaled the histogram by dividing until the largest count fit into the
    // alphabet size and then clamped the winner to half the table, which cost a
    // full extra bit per occurrence on blocks whose codes are dominated by one
    // symbol - exactly the shape of the ACL and protocol traces.
    let acc_log = fse_optimal_table_log(max_log, total, max_symbol_value);
    // `FSE_normalizeCount` gets the *decremented* count as its total, while the table log above was
    // derived from the full one. Both matter: the total scales every probability.
    let decremented: usize = counts.iter().sum();
    // `useLowProbCount` follows the reference: zstd asks for it once the stream is long enough
    // (2048 symbols), and the Huffman weight writer never does. `ZSTD_useLowProbCount(nbSeq_1)` is
    // given the decremented length, matching the total passed to `FSE_normalizeCount`.
    let use_low_prob_count = !avoid_0_numbit && decremented >= 2048;
    fse_normalize_count(acc_log, counts, decremented, use_low_prob_count, out);
    (counts.len(), acc_log)
}

/// `FSE_minTableLog`: the smallest log that can still represent every symbol.
fn fse_min_table_log(src_size: usize, max_symbol_value: usize) -> u8 {
    let min_bits_src = highbit(src_size as u32) as u8 + 1;
    let min_bits_symbols = highbit(max_symbol_value as u32) as u8 + 2;
    min_bits_src.min(min_bits_symbols)
}

/// `FSE_optimalTableLog`: accuracy is reduced for short inputs, because a larger
/// table would only spend bits on describing itself.
fn fse_optimal_table_log(max_table_log: u8, src_size: usize, max_symbol_value: usize) -> u8 {
    const MIN_TABLE_LOG: u8 = 5;
    let max_bits_src = highbit((src_size - 1) as u32) as i32 - 2;
    let mut table_log = max_table_log as i32;
    let min_bits = fse_min_table_log(src_size, max_symbol_value) as i32;
    if max_bits_src < table_log {
        table_log = max_bits_src;
    }
    if min_bits > table_log {
        table_log = min_bits;
    }
    table_log.clamp(MIN_TABLE_LOG as i32, 12) as u8
}

/// `FSE_normalizeCount`, including the `FSE_normalizeM2` fallback the reference uses
/// when the primary rounding would overshoot by more than half the winner.
fn fse_normalize_count(
    table_log: u8,
    counts: &[usize],
    total: usize,
    use_low_prob_count: bool,
    norm: &mut [i32],
) {
    const RTB_TABLE: [u64; 8] = [0, 473195, 504333, 520860, 550000, 700000, 750000, 830000];
    // The distribution is at most 256 entries and the caller already owns the buffer: a `Vec` here
    // was one heap allocation per table, three per block, on a path that runs for every 128 KiB.
    let norm = &mut norm[..counts.len()];
    norm.fill(0);
    let low_prob_count: i32 = if use_low_prob_count { -1 } else { 1 };
    let scale = 62 - table_log as u64;
    let step = ((1u64 << 62) / total as u64) as u128;
    let v_step = 1u64 << (scale - 20);
    let mut still_to_distribute: i32 = 1 << table_log;
    let mut largest = 0usize;
    let mut largest_p: i32 = 0;
    let low_threshold = total >> table_log;

    for (s, &count) in counts.iter().enumerate() {
        if count == total {
            // The reference returns 0 here - a stream of one symbol is RLE, not a table - and its
            // caller bails out. We keep the shape well-defined instead: the symbol owns the whole
            // table. The remainder has to be taken off `still_to_distribute` as well, otherwise
            // the `norm[largest] += still_to_distribute` below doubles this entry and produces a
            // probability twice the table size, which then underflows the `tableLog - highbit`
            // arithmetic while the spread is built.
            norm[s] = 1 << table_log;
            still_to_distribute -= 1 << table_log;
            continue;
        }
        if count == 0 {
            norm[s] = 0;
            continue;
        }
        if count <= low_threshold {
            norm[s] = low_prob_count;
            still_to_distribute -= 1;
        } else {
            let scaled = (count as u128 * step) >> scale;
            let mut proba = scaled as i32;
            if proba < 8 {
                let rest_to_beat = v_step * RTB_TABLE[proba as usize];
                let rest = (count as u128 * step) as u64 - ((proba as u64) << scale);
                if rest > rest_to_beat {
                    proba += 1;
                }
            }
            if proba > largest_p {
                largest_p = proba;
                largest = s;
            }
            norm[s] = proba;
            still_to_distribute -= proba;
        }
    }

    if -still_to_distribute >= (norm[largest] >> 1) {
        fse_normalize_m2(norm, table_log, counts, total, low_prob_count);
    } else {
        norm[largest] += still_to_distribute;
    }
}

/// `FSE_normalizeM2`: secondary normalization for the corner case above.
fn fse_normalize_m2(
    norm: &mut [i32],
    table_log: u8,
    counts: &[usize],
    total_in: usize,
    low_prob_count: i32,
) {
    const NOT_YET_ASSIGNED: i32 = -2;
    let mut total = total_in;
    let mut distributed: u32 = 0;
    let low_threshold = total_in >> table_log;
    let mut low_one = (total_in * 3) >> (table_log + 1);

    for s in 0..counts.len() {
        if counts[s] == 0 {
            norm[s] = 0;
            continue;
        }
        if counts[s] <= low_threshold {
            norm[s] = low_prob_count;
            distributed += 1;
            total -= counts[s];
            continue;
        }
        if counts[s] <= low_one {
            norm[s] = 1;
            distributed += 1;
            total -= counts[s];
            continue;
        }
        norm[s] = NOT_YET_ASSIGNED;
    }
    let mut to_distribute = (1u32 << table_log) - distributed;
    if to_distribute == 0 {
        return;
    }

    if (total / to_distribute as usize) > low_one {
        low_one = (total * 3) / (to_distribute as usize * 2);
        for s in 0..counts.len() {
            if norm[s] == NOT_YET_ASSIGNED && counts[s] <= low_one {
                norm[s] = 1;
                distributed += 1;
                total -= counts[s];
            }
        }
        to_distribute = (1u32 << table_log) - distributed;
    }

    if distributed as usize == counts.len() {
        // The reference scans with a strict `>`, so the first of several equally frequent
        // symbols takes the remainder. `max_by_key` returns the last, which silently produced a
        // different distribution - still a valid table, but not the one zstd 1.4.8 builds, so the
        // compressed size diverged from the reference on inputs whose peak count is a tie.
        let mut max_v = 0usize;
        let mut max_count = 0usize;
        for (symbol, &count) in counts.iter().enumerate() {
            if count > max_count {
                max_v = symbol;
                max_count = count;
            }
        }
        norm[max_v] += to_distribute as i32;
        return;
    }

    if total == 0 {
        let mut s = 0;
        while to_distribute > 0 {
            if norm[s] > 0 {
                to_distribute -= 1;
                norm[s] += 1;
            }
            s = (s + 1) % counts.len();
        }
        return;
    }

    let v_step_log = 62 - table_log as u64;
    let mid = (1u64 << (v_step_log - 1)) - 1;
    let r_step = (((1u128 << v_step_log) * to_distribute as u128) + mid as u128) / total as u128;
    let mut tmp_total = mid;
    for s in 0..counts.len() {
        if norm[s] == NOT_YET_ASSIGNED {
            let end = tmp_total + (counts[s] as u128 * r_step) as u64;
            let s_start = (tmp_total >> v_step_log) as u32;
            let s_end = (end >> v_step_log) as u32;
            norm[s] = s_end.saturating_sub(s_start).max(1) as i32;
            tmp_total = end;
        }
    }
}

pub(crate) fn build_table_from_probabilities(probs: &[i32], acc_log: u8) -> FSETable {
    // Every buffer the build needs lives on the stack in the common case: a frame builds four
    // of these tables - three for the sequences and one for the Huffman weights - and five heap
    // allocations apiece, on the per-block path, was the fixed cost of a small block. The two
    // largest buffers are sized to the format's ceiling (`1 << 9` slots: literal lengths and
    // match lengths; offsets stop at `1 << 8`). Larger logs exist only in the normalization
    // tests, which exercise the general builder up to `FSE_MAX_TABLELOG`, and those fall back to
    // a heap pair rather than making every production call zero 12 KiB of stack.
    const STACK_TABLE_SIZE: usize = 1 << 9;
    let table_size = 1usize << acc_log;
    if table_size <= STACK_TABLE_SIZE {
        let mut table_symbol = [0u8; STACK_TABLE_SIZE];
        let mut state_table = [0u16; STACK_TABLE_SIZE];
        build_table_with_storage(probs, acc_log, &mut table_symbol, &mut state_table)
    } else {
        let mut table_symbol = alloc::vec![0u8; table_size];
        let mut state_table = alloc::vec![0u16; table_size];
        build_table_with_storage(probs, acc_log, &mut table_symbol, &mut state_table)
    }
}

/// [`build_table_from_probabilities`] with the two largest buffers supplied by the caller.
fn build_table_with_storage(
    probs: &[i32],
    acc_log: u8,
    table_symbol: &mut [u8],
    state_table: &mut [u16],
) -> FSETable {
    // Ported from the reference's `FSE_buildDTable` (zstd 1.4.8): low-probability
    // symbols take the top slots in reverse symbol order, the rest are spread with
    // the reference's step skipping the low-probability area, and each state's
    // `num_bits`/`baseline` come from the reference's `symbolNext` arithmetic. The
    // encoder's state numbering must equal the decoder's slot by slot: the table
    // description on the wire only carries probabilities, and the C decoder
    // rebuilds the numbering itself. A hand-derived numbering agrees only while no
    // probability exceeds half the table - and a sparse histogram (the Huffman
    // weight table) always exceeds half there.
    let table_size = 1usize << acc_log;
    // The probabilities are all the production encoder needs; the state lists below are built for
    // tests and the fuzz exports only. Measured on a 1.5 KB input, building them was a third of
    // the encode - a table that is then discarded when a predefined one wins the cost comparison.
    let mut probabilities = [0i32; 256];
    #[cfg(any(test, feature = "fuzz_exports"))]
    let mut states = core::array::from_fn::<SymbolStates, 256, _>(|_| SymbolStates {
        states: Vec::new(),
        probability: 0,
    });
    // Each symbol repeats `probability` times in the spread below, so the vector is told its
    // length up front: without the reservation it grew 1, 2, 4, ... and every step was a memcpy.
    #[cfg(any(test, feature = "fuzz_exports"))]
    for (symbol, &prob) in probs.iter().enumerate() {
        if prob > 0 {
            states[symbol].states.reserve_exact(prob as usize);
        } else if prob == -1 {
            // A low-probability symbol owns exactly one slot.
            states[symbol].states.reserve_exact(1);
        }
    }
    const MAX_SYMBOLS: usize = 256;
    assert!(
        table_size <= table_symbol.len(),
        "FSE table storage too small"
    );
    assert!(
        table_size <= state_table.len(),
        "FSE state storage too small"
    );
    assert!(table_size <= 1 << 12, "FSE_MAX_TABLELOG is 12");
    assert!(probs.len() <= MAX_SYMBOLS, "more than 256 FSE symbols");
    let mut symbol_next = [0u32; MAX_SYMBOLS];
    let mut high_threshold = table_size - 1;
    let mut has_negatives = false;
    for (symbol, &prob) in probs.iter().enumerate() {
        if prob == -1 {
            has_negatives = true;
            table_symbol[high_threshold] = symbol as u8;
            symbol_next[symbol] = 1;
            probabilities[symbol] = -1;
            #[cfg(any(test, feature = "fuzz_exports"))]
            {
                states[symbol].probability = -1;
            }
            high_threshold = high_threshold.saturating_sub(1);
        } else {
            symbol_next[symbol] = prob.max(0) as u32;
            probabilities[symbol] = prob;
            #[cfg(any(test, feature = "fuzz_exports"))]
            {
                states[symbol].probability = prob;
            }
        }
    }
    // `highThreshold` underflowing means more than `tableSize` low-probability
    // symbols: an impossible distribution; the assert keeps it out of the spread.
    assert!(!has_negatives || high_threshold < table_size - 1 || table_size == 1);

    let mut position = 0usize;
    for (symbol, &prob) in probs.iter().enumerate() {
        if prob <= 0 {
            continue;
        }
        for _ in 0..prob {
            table_symbol[position] = symbol as u8;
            position = next_position(position, table_size);
            let mut steps = 0usize;
            while position > high_threshold {
                steps += 1;
                assert!(
                    steps <= table_size,
                    "the state spread must make progress within one table"
                );
                position = next_position(position, table_size);
            }
        }
    }
    assert_eq!(position, 0, "the state spread must end where it started");

    for (slot, &symbol) in table_symbol[..table_size].iter().enumerate() {
        let symbol = symbol as usize;
        let next_state = symbol_next[symbol];
        symbol_next[symbol] += 1;
        // The reference: nbBits = tableLog - highbit(nextState),
        // newState = (nextState << nbBits) - tableSize.
        let num_bits = acc_log - next_state.ilog2() as u8;
        let baseline = ((next_state as usize) << num_bits) - table_size;
        #[cfg(any(test, feature = "fuzz_exports"))]
        states[symbol].states.push(State {
            num_bits,
            baseline,
            last_index: baseline + (1 << num_bits) - 1,
            index: slot,
        });
        let _ = (num_bits, baseline, slot);
    }
    #[cfg(any(test, feature = "fuzz_exports"))]
    for state in states.iter_mut() {
        // Lookup by targeted index needs the ranges in order; the start state is
        // the one with the smallest state index, like `FSE_initCState2`.
        state.states.sort_by_key(|l| l.baseline);
    }

    // The same table in the reference's encoding layout. `table_symbol` already holds
    // the spread the reference builds, so this is the second half of
    // `FSE_buildCTable_wksp`: slots grouped by symbol, then one constant pair per
    // symbol.
    // 256 entries, not `probs.len()`: the caller may present a short slice while
    // the spread still names symbols up to 255 (the Huffman weight table does).
    // The block sizes come from the spread itself, not from `probs`: a table built for
    // the Huffman weights is described by a shorter slice than the symbols it names, so
    // summing `probs` leaves slots unaccounted for and the blocks overrun the table.
    // Counting `table_symbol` makes the two halves consistent by construction.
    let mut blocks = [0u16; MAX_SYMBOLS];
    let mut max_used = 0usize;
    for &symbol in table_symbol[..table_size].iter() {
        blocks[symbol as usize] += 1;
        if symbol as usize > max_used {
            max_used = symbol as usize;
        }
    }
    // Only the symbols the spread actually names need bookkeeping. The rest of the 256-wide
    // arrays is never read: a transition only asks about a symbol that occurs in the stream,
    // and every one of those has a slot. Three full-array walks per table, four tables per
    // frame, was a fixed few hundred nanoseconds on a one-block frame.
    let mut next_slot = [0u16; MAX_SYMBOLS];
    let mut total = 0u16;
    for (symbol, &count) in blocks[..=max_used].iter().enumerate() {
        next_slot[symbol] = total;
        total += count;
    }
    debug_assert_eq!(
        total as usize, table_size,
        "the spread must cover the table"
    );
    for (slot, &symbol) in table_symbol[..table_size].iter().enumerate() {
        let at = next_slot[symbol as usize] as usize;
        state_table[at] = slot as u16;
        next_slot[symbol as usize] += 1;
    }

    let mut delta = [(0u32, 0i32); MAX_SYMBOLS];
    let mut running = 0i32;
    for (symbol, &occurrences) in blocks[..=max_used].iter().enumerate() {
        delta[symbol] = match occurrences as i32 {
            0 => {
                // Unused by any transition; the reference fills it so that
                // `FSE_getMaxNbBits` has an answer.
                ((((acc_log + 1) as u32) << 16) - table_size as u32, 0)
            }
            -1 | 1 => {
                // `deltaFindState = total - 1` with `total` taken *before* the count is
                // added, as the reference does: the symbol's block in `stateTable`
                // starts one entry before where `value >> nbBits` lands.
                let find_state = running - 1;
                running += 1;
                (((acc_log as u32) << 16) - table_size as u32, find_state)
            }
            count => {
                let count = count as u32;
                let max_bits_out = acc_log - (count - 1).ilog2() as u8;
                let min_state_plus = count << max_bits_out;
                let find_state = running - count as i32;
                running += count as i32;
                (((max_bits_out as u32) << 16) - min_state_plus, find_state)
            }
        };
    }
    debug_assert_eq!(
        running as usize, table_size,
        "the spread must cover the table"
    );

    FSETable {
        probabilities,
        #[cfg(any(test, feature = "fuzz_exports"))]
        states,
        table_size,
        fast: FastEncoding {
            state_table: state_table[..table_size].to_vec(),
            delta: delta.to_vec(),
        },
    }
}

#[cfg(test)]
mod fast_layout {
    use super::*;

    /// `State::contains` answers whether a slot belongs to this state. Both halves of the range
    /// are exclusive: with `&&` -> `||` every slot below `last_index` would be contained, and
    /// with the body replaced by `true` there is no range at all. Nothing asked, so both survived
    /// the whole suite; the representation is only built for tests and fuzz exports.
    #[test]
    fn a_state_contains_exactly_its_own_slot_range() {
        let state = State {
            num_bits: 2,
            baseline: 10,
            last_index: 13,
            index: 7,
        };
        for idx in 0..=20 {
            assert_eq!((10..=13).contains(&idx), state.contains(idx), "slot {idx}");
        }
    }

    /// The ranges a symbol's states cover tile the whole table: no gap, no overlap.
    ///
    /// `last_index` is `baseline + 2^num_bits - 1`, and the decoder reads `num_bits` bits at the
    /// baseline, so one state owns exactly that many incoming slots. Both mutations of the `- 1`
    /// (`-> +`, `-> /`) widen every range by one and still pass every other test: the state
    /// representation is built for tests and fuzz exports only.
    #[test]
    fn a_symbols_state_ranges_tile_the_whole_table() {
        let probs = [16, 8, 0, 4, 2, 2];
        let table = build_table_from_probabilities(&probs, 5);
        for (symbol, states) in table.states.iter().enumerate().take(probs.len()) {
            if probs[symbol] == 0 {
                assert!(states.states.is_empty(), "unused symbol {}", symbol);
                continue;
            }
            let mut next = 0usize;
            for state in &states.states {
                assert_eq!(
                    next, state.baseline,
                    "symbol {}: a gap or an overlap at slot {}",
                    symbol, next
                );
                next = state.last_index + 1;
            }
            assert_eq!(
                table.table_size, next,
                "symbol {}: the ranges must cover the table",
                symbol
            );
        }
    }

    /// The arithmetic transition must agree with the per-symbol representation entry
    /// for entry: same bits, same count, same next slot. Checked over every state of
    /// every symbol, for a table with a low-probability symbol and one dominant one.
    #[test]
    fn start_slot_matches_the_smallest_index() {
        let probs = &[0, 0, -1, 3, 2, 2, (1 << 6) - 8];
        let table = build_table_from_probabilities(probs, 6);
        for (symbol, &probability) in probs.iter().enumerate() {
            if probability <= 0 {
                continue;
            }
            let old = table.start_state(symbol as u8);
            assert_eq!(
                table.start_slot(symbol as u8),
                old.index,
                "start slot for symbol {symbol}"
            );
        }
    }

    #[test]
    fn transition_matches_the_state_list() {
        let probs = &[0, 0, -1, 3, 2, 2, (1 << 6) - 8];
        let table = build_table_from_probabilities(probs, 6);
        let table_size = table.table_size;

        for (symbol, &probability) in probs.iter().enumerate() {
            if probability <= 0 {
                continue;
            }
            for slot in 0..table_size {
                let old = table.next_state(symbol as u8, slot);
                let (bits, num_bits, next_slot) = table.transition(symbol as u8, slot);
                assert_eq!(
                    num_bits, old.num_bits as usize,
                    "num_bits at {symbol}/{slot}"
                );
                assert_eq!(
                    bits,
                    (slot - old.baseline) as u64,
                    "bits at {symbol}/{slot}"
                );
                assert_eq!(next_slot, old.index, "next slot at {symbol}/{slot}");
            }
        }
    }
}

#[cfg(test)]
mod normalization {
    use super::*;

    fn sum(norm: &[i32]) -> i32 {
        norm.iter().sum()
    }

    /// The slots the probabilities occupy. `FSE_normalizeCount` marks a low-probability symbol
    /// with `-1`, and `FSE_buildCTable` gives it exactly one slot - so the marker counts as one,
    /// not as minus one. Summing the raw vector is only the same thing when the marker is never
    /// used, which is why the table builder, not the arithmetic, is the authority here.
    fn slots(norm: &[i32]) -> i32 {
        norm.iter().map(|&p| if p < 0 { 1 } else { p }).sum()
    }

    /// A tie for the largest probability keeps the FIRST symbol, because the reference scans
    /// with a strict `>`. With `>=` the remainder lands on the last of the tied symbols - still a
    /// valid table, which is why round-trip and size tests never saw it.
    ///
    /// `[10, 10, 10, 1]` in a 32-slot table: the three 10s each round to 10 slots and the 1
    /// rounds to 1, so one slot is left over and goes to symbol 0.
    #[test]
    fn a_tie_for_the_largest_probability_keeps_the_first_symbol() {
        let counts = [10usize, 10, 10, 1];
        let total: usize = counts.iter().sum();
        let mut buffer = [0i32; 256];
        fse_normalize_count(5, &counts, total, false, &mut buffer);
        assert_eq!(&[11, 10, 10, 1], &buffer[..4]);
    }

    /// The last-resort pass of `FSE_normalizeM2` spreads the remainder one slot at a time over
    /// the symbols that already have a slot, walking the alphabet in a cycle.
    ///
    /// It needs a histogram where every non-zero symbol ends up with a small explicit count and
    /// the zero-count symbols keep `Distributed` short of the alphabet length: 20 symbols of
    /// count 1 and 10 of count 10 in a 32-slot table, plus two zeros. The remainder is two slots,
    /// so symbols 0 and 1 take one each. Eight mutations of that loop survived the whole suite
    /// before this test; the two that make `ToDistribute` grow (`-=` -> `+=` and `-=` -> `/=` in
    /// its decrement) still hang and stay timeouts, because that loop then never ends.
    #[test]
    fn the_last_resort_pass_walks_the_alphabet_to_place_the_remainder() {
        // The zero-count symbols are at both ends on purpose: the walk must skip the leading
        // one without consuming a slot (`norm[s] > 0`), which a `>=` there would not.
        let mut counts = alloc::vec![0usize];
        counts.extend([1usize; 20]);
        counts.extend([10usize; 10]);
        counts.push(0);
        let total: usize = counts.iter().sum();

        let mut buffer = [0i32; 256];
        fse_normalize_count(5, &counts, total, false, &mut buffer);
        let norm = &buffer[..counts.len()];

        let mut expected = alloc::vec![1i32; 28];
        expected.insert(0, 2);
        expected.insert(0, 2);
        expected.insert(0, 0);
        expected.push(0);
        assert_eq!(expected, norm);
    }

    /// `FSE_minTableLog` is the smaller of two bounds: one from the source size, one from the
    /// alphabet. Everything below depends on it, and an off-by-one in either branch pushes the
    /// table log past what the input can describe.
    #[test]
    fn the_minimum_table_log_is_the_smaller_of_the_two_bounds() {
        // highbit(1000) + 1 = 10, highbit(255) + 2 = 9 -> the alphabet wins.
        assert_eq!(9, fse_min_table_log(1000, 255));
        // Both give 3: highbit(4) + 1 = 3, highbit(3) + 2 = 3.
        assert_eq!(3, fse_min_table_log(4, 3));
        // A large source does not raise it: highbit(1 << 20) + 1 = 21, the alphabet gives 3.
        assert_eq!(3, fse_min_table_log(1 << 20, 2));
        // One symbol, no bits to name it: 1 from the source, 2 from the alphabet.
        assert_eq!(1, fse_min_table_log(1, 0));
        assert_eq!(2, fse_min_table_log(1 << 20, 1));
    }

    /// `FSE_optimalTableLog` takes the requested log, lowers it when the source is too short to
    /// fill it, raises it to the minimum the alphabet needs, and clamps to 5..=12.
    ///
    /// Each case below is one branch: a short source that drags the log down and then the minimum
    /// that pulls it back up, a long source that leaves the request alone, the lower clamp and the
    /// upper clamp.
    #[test]
    fn the_optimal_table_log_follows_the_reference_bounds() {
        // Short source: (9 - 2) = 7 is above the request of 6, so the request stands; then the
        // minimum for a 256-symbol alphabet is 9 and wins; the clamp leaves it.
        assert_eq!(9, fse_optimal_table_log(6, 1000, 255));
        // Four symbols: the source term goes negative (-1), the minimum is 3, and the lower clamp
        // lifts it to 5.
        assert_eq!(5, fse_optimal_table_log(6, 4, 3));
        // A megabyte with a 256-symbol alphabet: the request of 12 is below both bounds.
        assert_eq!(12, fse_optimal_table_log(12, 1 << 20, 255));
        // Note the naming: `max_table_log` is a cap, and 15 is clamped down to 12.
        assert_eq!(12, fse_optimal_table_log(15, 1 << 30, 255));
        // A kilobyte asks for no more than (9 - 2) = 7 bits of accuracy.
        assert_eq!(7, fse_optimal_table_log(15, 1 << 10, 4));
    }

    /// The primary normalization either hands the remainder to the winner or falls back to the
    /// secondary one, and the choice is the reference's: `-stillToDistribute >= norm[largest] / 2`.
    ///
    /// The case below is one where the fallback is taken and its answer is easy to derive by
    /// hand: 31 rare symbols and one dominant one, a 32-entry table. All 31 rare symbols are at or
    /// below `low_threshold` (1031 >> 5 = 32), so each takes one slot; the dominant symbol then
    /// has nothing left but also cannot take the 31 slots the primary rounding would hand it, so
    /// the secondary pass raises `low_one` to 1500, finds the dominant count (1000) below it, and
    /// gives it exactly one slot. Every symbol ends up with one slot - the table is flat, which is
    /// what a 32-entry table can do with 32 symbols.
    #[test]
    fn the_secondary_normalization_is_taken_when_the_primary_overshoots() {
        let mut counts = alloc::vec![1usize; 32];
        counts[0] = 1000;
        let total: usize = counts.iter().sum();

        // The distribution is written into a caller-owned buffer, so the test owns the buffer and
        // slices it the same way the encoder does.
        let mut buffer = [0i32; 256];
        fse_normalize_count(5, &counts, total, false, &mut buffer);
        let norm = &buffer[..counts.len()];

        assert_eq!(1 << 5, sum(norm), "нормировка обязана заполнить таблицу");
        assert!(
            norm.iter().all(|&p| p == 1),
            "все 32 символа получают по слоту, получено {:?}",
            norm
        );

        // The primary path alone would have added the whole remainder to the winner, which here
        // is the only result the two paths disagree on: this pins that the fallback ran.
        let mut naive = alloc::vec![1i32; 32];
        naive[0] = 1;
        assert_eq!(&naive[..], norm);
        let mut primary = alloc::vec![1i32; 32];
        primary[0] = 1 << 5;
        assert_ne!(&primary[..], norm, "первичный путь дал бы другую таблицу");
    }

    /// The reference's "PR#1255" case: a flat histogram, every symbol equally frequent.
    ///
    /// The reference's own test only checks that this does not divide by zero. The values are worth
    /// pinning as well, and they are not what one would guess: with `total >> tableLog == 1` and
    /// every count equal to 1, every symbol falls into the low-probability branch, so with
    /// `useLowProbCount` the answer is `-1` for all 32 entries, and the primary path's
    /// "give the remainder to the largest" is not skipped by arithmetic accident but by
    /// `-stillToDistribute >= (norm[largest] >> 1)` being true with a negative `norm[largest]`,
    /// which sends the whole thing through `FSE_normalizeM2` - which then does nothing, because
    /// `ToDistribute` is zero. Reading the reference's `fse_compress.c` is what settles this; a
    /// guess would have said "one slot each, so 1".
    ///
    /// `useLowProbCount = false` is the same histogram without the marker: 1 for every entry. Both
    /// are asserted, because a `<` where the reference has `<=` keeps the slot count right in both
    /// cases and only changes which of the two answers comes out.
    ///
    /// The siblings cover other sizes, since a normaliser can be right at 32 and wrong at 8, and
    /// `n = 31` - one symbol short of the table - is where the remainder is real and has to land on
    /// exactly one symbol.
    #[test]
    fn a_flat_histogram_normalizes_to_the_reference_values() {
        for (n, log) in [(8, 3), (16, 4), (32, 5)] {
            let counts = alloc::vec![1usize; n];

            // `useLowProbCount`: every symbol is at or below `total >> tableLog`, so every entry
            // carries the marker instead of a count.
            let mut buffer = [0i32; 256];
            fse_normalize_count(log, &counts, n, true, &mut buffer);
            assert_eq!(
                alloc::vec![-1i32; n],
                buffer[..n],
                "n = {n}, log = {log}: равномерная гистограмма с маркером даёт -1 у всех"
            );

            // Without the marker the same branch yields 1, and the table is the identity.
            let mut buffer = [0i32; 256];
            fse_normalize_count(log, &counts, n, false, &mut buffer);
            assert_eq!(
                alloc::vec![1i32; n],
                buffer[..n],
                "n = {n}, log = {log}: без маркера равномерная гистограмма даёт 1 у всех"
            );
            assert_eq!(
                1 << log,
                slots(&buffer[..n]),
                "таблица обязана быть заполнена"
            );
        }

        // One symbol short of the table: the remainder is one slot and belongs to a single symbol.
        let counts = alloc::vec![1usize; 31];
        let mut buffer = [0i32; 256];
        fse_normalize_count(5, &counts, 31, false, &mut buffer);
        let norm = &buffer[..31];
        assert_eq!(32, slots(norm), "31 символ в таблице на 32 слота");
        assert_eq!(
            1,
            norm.iter().filter(|&&p| p == 2).count(),
            "остаток в один слот достаётся ровно одному символу, получено {:?}",
            norm
        );
        assert!(
            norm.iter().all(|&p| p >= 1),
            "ни один символ не может остаться без слота"
        );
    }

    /// A symbol whose count sits exactly on the low-probability threshold keeps the marker, and
    /// the difference is visible only when the secondary normalisation stays out of the way.
    ///
    /// `lowThreshold` is `total >> tableLog`, and the reference compares with `<=`, so a count equal
    /// to it is a low-probability symbol. The flat histogram above cannot show this: there the
    /// overshoot check `-stillToDistribute >= (norm[largest] >> 1)` comes out true and
    /// `FSE_normalizeM2` recomputes the whole table from scratch, erasing whatever the primary pass
    /// chose. This histogram - one symbol of 20 next to twenty of 1, total 40 - leaves an overshoot
    /// of 4 against a half-winner of 8, so the primary pass stands and its choice is what the table
    /// is built from.
    ///
    /// Switching the comparison to `<` keeps the sum at 32 and gives the same 12 slots to the
    /// dominant symbol; only the twenty rare entries change from `-1` to `1`. That is precisely the
    /// kind of mutation a sum check cannot see, and it changes the table layout, because a
    /// low-probability marker is placed at the end of the table while a count of one is placed in
    /// symbol order.
    #[test]
    fn a_count_on_the_low_probability_threshold_keeps_the_marker() {
        let mut counts = alloc::vec![1usize; 21];
        counts[0] = 20;
        let total: usize = counts.iter().sum();
        assert_eq!(40, total);

        let mut buffer = [0i32; 256];
        fse_normalize_count(5, &counts, total, true, &mut buffer);
        let norm = &buffer[..counts.len()];

        assert_eq!(32, slots(norm), "таблица обязана быть заполнена");
        assert_eq!(12, norm[0], "доминирующий символ получает остаток");
        assert!(
            norm[1..].iter().all(|&p| p == -1),
            "редкие символы помечены маркером, получено {:?}",
            &norm[1..]
        );

        // And without the marker they are plain ones, which is the same table with the entries
        // written out instead of referenced.
        let mut buffer = [0i32; 256];
        fse_normalize_count(5, &counts, total, false, &mut buffer);
        let norm = &buffer[..counts.len()];
        assert_eq!(32, slots(norm));
        assert_eq!(12, norm[0]);
        assert!(norm[1..].iter().all(|&p| p == 1));
    }

    /// Whatever the histogram, the normalization has to fill the table exactly, keep every symbol
    /// that occurs at least one slot, and leave the rest at zero.
    ///
    /// This is the property the whole encoder rests on: a distribution that sums to less than the
    /// table leaves slots unreachable, one that sums to more makes `FSE_buildCTable` drop entries,
    /// and a zero for a symbol that occurs produces a table that cannot encode it.
    #[test]
    fn every_histogram_normalizes_to_exactly_the_table_size() {
        let cases: [(u8, &[usize]); 6] = [
            (
                5,
                &[1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
            ),
            (
                5,
                &[
                    1000, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
                    1, 1, 1, 1, 1, 1, 1,
                ],
            ),
            (6, &[0, 0, 3, 0, 7, 0, 0, 1, 0, 0, 2, 0, 0, 0, 9, 0]),
            (8, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]),
            (
                11,
                &[
                    5000, 4000, 3000, 2000, 1000, 500, 250, 125, 60, 30, 15, 8, 4, 2, 1,
                ],
            ),
            (12, &[1 << 20, 1, 1, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144]),
        ];

        for (log, counts) in cases {
            let total: usize = counts.iter().sum();
            for use_low_prob in [false, true] {
                let mut buffer = [0i32; 256];
                fse_normalize_count(log, counts, total, use_low_prob, &mut buffer);
                let norm = &buffer[..counts.len()];
                assert_eq!(
                    1 << log,
                    slots(norm),
                    "log {log}, low_prob {use_low_prob}: сумма обязана быть размером таблицы"
                );
                for (symbol, &count) in counts.iter().enumerate() {
                    if count == 0 {
                        assert_eq!(0, norm[symbol], "log {log}: нулевой символ остаётся нулём");
                    } else if use_low_prob && norm[symbol] == -1 {
                        // The reference's low-probability marker: one slot, taken from the end.
                    } else {
                        assert!(
                            norm[symbol] >= 1,
                            "log {log}: символ {symbol} встречается {count} раз, но получил {}",
                            norm[symbol]
                        );
                    }
                }
                // And the probabilities have to build a usable table.
                let table = build_table_from_probabilities(norm, log);
                assert_eq!(
                    1 << log,
                    table.table_size,
                    "таблица собирается на весь размер"
                );
            }
        }
    }

    /// A single-symbol histogram owns the whole table and reports itself as degenerate, which is
    /// how the Huffman weight writer knows to store the stream raw instead.
    #[test]
    fn one_symbol_owns_the_table_and_is_degenerate() {
        let counts = [0usize, 0, 0, 7];
        let mut buffer = [0i32; 256];
        fse_normalize_count(5, &counts, 7, false, &mut buffer);
        assert_eq!([0, 0, 0, 1 << 5], buffer[..counts.len()]);

        let table = build_table_from_counts(&counts, 5, false);
        assert!(table.is_degenerate(), "таблица из одного символа вырождена");
    }
}

#[cfg(test)]
mod reference_vectors {
    use super::*;

    /// Normalizations copied from `FSE_normalizeCount` / `FSE_normalizeM2` in zstd 1.4.8
    /// (`lib/compress/fse_compress.c`), recomputed from the C source and matched against this port
    /// over two thousand generated histograms.
    ///
    /// Each case is one branch the reference has and the round-trip tests never enter:
    ///
    /// - eleven symbols of one occurrence in a 32-entry table take the secondary normalization
    ///   because the primary rounding overshoots by exactly half the winner; the counts do not
    ///   divide the table, so the last symbol ends with one slot fewer;
    /// - twenty-two of them leave ten slots to place, all handed to the first symbol;
    /// - thirty-one, with the top count reached twice, is the tie case: the reference gives the
    ///   spare slot to the first of the two peaks, not the last.
    #[test]
    fn the_normalization_matches_the_reference_where_the_branches_differ() {
        let cases: [(u8, alloc::vec::Vec<usize>, alloc::vec::Vec<i32>); 3] = [
            (
                5,
                alloc::vec![1; 11],
                alloc::vec![3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2],
            ),
            (5, alloc::vec![1; 22], {
                let mut v = alloc::vec![1; 22];
                v[0] = 11;
                v
            }),
            (
                5,
                {
                    let mut v = alloc::vec![1; 31];
                    v[29] = 3;
                    v[30] = 3;
                    v
                },
                {
                    let mut v = alloc::vec![1; 31];
                    v[29] = 2;
                    v
                },
            ),
        ];

        for (log, counts, expected) in cases {
            let total: usize = counts.iter().sum();
            let mut buffer = [0i32; 256];
            fse_normalize_count(log, &counts, total, false, &mut buffer);
            let norm = &buffer[..counts.len()];
            assert_eq!(
                expected,
                norm,
                "log {log}, {} символов: нормировка обязана совпасть с эталоном",
                counts.len()
            );
        }
    }

    /// Two histograms from a generated sweep where the reference's `lowOne` retry decides the
    /// outcome: whether the retry runs at all, and how the threshold it computes is divided.
    ///
    /// Both were found by running the normalized result of a deliberate mutation against the
    /// unmutated one and keeping the cases that differ. The values below are the reference's,
    /// computed from the C source, so they pin which branch the port has to take.
    #[test]
    fn the_low_one_retry_matches_the_reference() {
        let cases: [(&[usize], &[i32]); 2] = [
            (
                &[
                    209, 146, 110, 374, 108, 164, 259, 309, 355, 289, 145, 185, 95, 70, 375, 103,
                    219, 180, 47, 323, 213, 1, 3, 228, 224, 184, 276, 53, 158, 67,
                ],
                &[
                    1, 1, 1, 2, 1, 1, 1, 1, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
                    1, 1, 1, 1,
                ],
            ),
            (
                &[
                    117, 289, 280, 289, 108, 124, 389, 26, 33, 268, 271, 373, 80, 230, 352, 221,
                    192, 66, 2, 113, 28, 184, 77, 141, 211, 29, 3, 54, 33, 36,
                ],
                &[
                    1, 1, 1, 1, 1, 1, 2, 1, 1, 1, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
                    1, 1, 1, 1,
                ],
            ),
        ];

        for (counts, expected) in cases {
            let total: usize = counts.iter().sum();
            let mut buffer = [0i32; 256];
            fse_normalize_count(5, counts, total, false, &mut buffer);
            assert_eq!(
                expected,
                &buffer[..counts.len()],
                "гистограмма {} символов",
                counts.len()
            );
        }
    }
}

#[cfg(test)]
mod table_description {
    use super::*;
    use crate::bit_io::BitWriter;

    /// The table description `write_table` emits has to be readable by the decoder's
    /// `build_decoder`, and the probabilities have to survive the trip unchanged.
    ///
    /// Nothing else checks this in isolation: the table is written and read only as part of a
    /// frame, where a wrong description usually surfaces as a decode failure several steps later.
    /// The three branches of the value encoding - below the threshold, above the mask, and in
    /// between - each take a different number of bits, and so does the run-length encoding of
    /// zeros (one to three zeros in a single field, or the `3` continuation marker).
    #[test]
    fn a_written_table_reads_back_with_the_same_probabilities() {
        let cases: [&[usize]; 10] = [
            // A flat histogram: every symbol has the same probability, no zeros at all.
            &[7, 7, 7, 7, 7, 7, 7, 7],
            // One dominant symbol and a long tail, which is where the zero runs appear.
            &[500, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
            // Sparse alphabet: long runs of zeros between the used symbols.
            &[100, 0, 0, 0, 0, 0, 0, 0, 0, 0, 50, 0, 0, 0, 0, 30],
            // Two symbols only.
            &[600, 400],
            // A symbol with the minimum non-zero count, which is the `-1` low-probability marker
            // once the table is large enough.
            &[1000, 1, 1, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233],
            // A single symbol per every other position.
            &[3, 0, 3, 0, 3, 0, 3, 0, 3, 0, 3, 0, 3],
            // The case where `value == mask` exactly: the value fits in `bits_to_write - 1` bits,
            // so it takes the short branch, and reading it as the long one would give a different
            // probability. Found by scanning histograms, not by guessing.
            &[10, 13, 16, 19, 22, 25],
            &[11, 14, 17, 20, 23, 26],
            // `value == mask` with a non-zero `low_threshold`, which is the boundary between the
            // two long branches. Both produce a readable description: writing `value + low` gives
            // a number with the top bit set, which the decoder reads back by subtracting `low`,
            // and that number cannot overflow `bits_to_write` (see the note in the module above).
            // Kept because the boundary deserves coverage even though it is not a defect.
            &[52, 56, 71, 192, 75],
            &[
                31, 61, 69, 66, 168, 51, 188, 183, 142, 124, 78, 191, 184, 184, 161, 198,
            ],
        ];

        for (case, counts) in cases.iter().enumerate() {
            let table = build_table_from_counts(counts, 6, false);
            let expected: alloc::vec::Vec<i32> = table.probabilities[..counts.len()].to_vec();

            let mut writer = BitWriter::new();
            table.write_table(&mut writer);
            let bytes = writer.dump();

            let mut decoder_table = crate::fse::fse_decoder::FSETable::new(counts.len() as u8 - 1);
            let consumed = decoder_table.build_decoder(&bytes, 6).unwrap_or_else(|e| {
                panic!(
                    "описание таблицы обязано читаться, случай {}: {:?}",
                    case, e
                )
            });

            assert!(
                consumed <= bytes.len(),
                "случай {}: декодер не может прочитать больше, чем записано",
                case
            );
            assert_eq!(
                expected, decoder_table.symbol_probabilities,
                "случай {}: вероятности обязаны пережить запись и чтение",
                case
            );
        }
    }

    /// `FSE_getMaxNbBits` is the padded cost of one symbol, in whole bits, and the optimal parser
    /// prices every candidate sequence with it.
    ///
    /// Round-trip and size tests cannot see it: a flat cost makes the parser pick different
    /// sequences, never an unreadable frame. All four mutations of the arithmetic (`-> 0`,
    /// `-> 1`, `-` -> `+`, `>>` -> `<<`) survived the whole suite before this test.
    ///
    /// The distribution covers a symbol that owns half the table, the powers of two below it,
    /// and a symbol with no slots at all - the last one is the `tableLog + 1` fake cost the
    /// comment on `max_nb_bits` promises.
    #[test]
    fn the_padded_cost_of_a_symbol_is_the_documented_one() {
        let probs = [16, 8, 0, 4, 2, 2];
        let table = build_table_from_probabilities(&probs, 5);
        let costs: alloc::vec::Vec<u32> = (0..probs.len() as u8)
            .map(|symbol| table.max_nb_bits(symbol))
            .collect();
        assert_eq!(alloc::vec![2, 3, 6, 4, 5, 5], costs);
    }

    /// `acc_log` is the log of the table size, and `write_table` stores it as `acc_log - 5`
    /// because the format reserves four bits for `tableLog - FSE_MIN_TABLELOG`.
    #[test]
    fn the_accuracy_log_round_trips_through_the_header() {
        for log in 5..=9u8 {
            let counts: alloc::vec::Vec<usize> =
                (0..(1usize << log) / 2).map(|i| 1 + (i * 7) % 13).collect();
            let table = build_table_from_counts(&counts, log, false);
            assert_eq!(
                log,
                table.acc_log(),
                "размер таблицы обязан соответствовать запрошенному логу"
            );

            let mut writer = BitWriter::new();
            table.write_table(&mut writer);
            let bytes = writer.dump();

            let mut decoder_table = crate::fse::fse_decoder::FSETable::new(255);
            decoder_table
                .build_decoder(&bytes, log)
                .unwrap_or_else(|e| panic!("лог {}: описание обязано читаться: {:?}", log, e));
            assert_eq!(
                log, decoder_table.accuracy_log,
                "лог {}: декодер обязан прочитать тот же лог",
                log
            );
        }
    }
}
