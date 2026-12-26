use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::{
    bit_io::BitWriter,
    fse::fse_encoder::{self, FSEEncoder},
};

pub(crate) struct HuffmanEncoder<'output, 'table, V: AsMut<Vec<u8>>> {
    table: &'table HuffmanTable,
    writer: &'output mut BitWriter<V>,
}

impl<V: AsMut<Vec<u8>>> HuffmanEncoder<'_, '_, V> {
    pub fn new<'o, 't>(
        table: &'t HuffmanTable,
        writer: &'o mut BitWriter<V>,
    ) -> HuffmanEncoder<'o, 't, V> {
        HuffmanEncoder { table, writer }
    }

    /// Encodes the data using the provided table
    /// Writes
    /// * Table description
    /// * Encoded data
    /// * Padding bits to fill up last byte
    ///
    /// Returns `false` when the requested table description has no legal
    /// representation; the caller is then expected to store the literals raw.
    #[cfg(any(test, feature = "fuzz_exports"))]
    pub fn encode(&mut self, data: &[u8], with_table: bool) -> bool {
        if with_table && !self.write_table() {
            return false;
        }
        self.encode_payload(data);
        true
    }

    /// The literal bit stream alone, for a caller that wrote the table description itself.
    ///
    /// The description is a pure function of the table, and a frame with the same literal
    /// histogram as the previous one would rebuild and re-encode the same bytes; separating the
    /// two lets that description be replayed from a cache while the stream is always encoded
    /// from the actual literals.
    pub(crate) fn encode_payload(&mut self, data: &[u8]) {
        Self::encode_stream(self.table, self.writer, data);
    }

    /// Encodes the data as 4 concatenated streams: jump table, then the payload, each stream
    /// padded to fill its last byte. The table description is the caller's, exactly as in
    /// [`Self::encode_payload`].
    pub(crate) fn encode_payload4x(&mut self, data: &[u8]) {
        assert!(data.len() >= 4);

        // Split data in 4 equally sized parts (the last one might be a bit smaller than the rest)
        let split_size = data.len().div_ceil(4);
        let src1 = &data[..split_size];
        let src2 = &data[split_size..split_size * 2];
        let src3 = &data[split_size * 2..split_size * 3];
        let src4 = &data[split_size * 3..];

        // Reserve space for the jump table, will be changed later
        let size_idx = self.writer.index();
        self.writer.write_bits(0u16, 16);
        self.writer.write_bits(0u16, 16);
        self.writer.write_bits(0u16, 16);

        // Write the 4 streams, noting the sizes of the encoded streams
        let index_before = self.writer.index();
        Self::encode_stream(self.table, self.writer, src1);
        let size1 = (self.writer.index() - index_before) / 8;

        let index_before = self.writer.index();
        Self::encode_stream(self.table, self.writer, src2);
        let size2 = (self.writer.index() - index_before) / 8;

        let index_before = self.writer.index();
        Self::encode_stream(self.table, self.writer, src3);
        let size3 = (self.writer.index() - index_before) / 8;

        Self::encode_stream(self.table, self.writer, src4);

        // Sanity check, if this doesn't hold we produce a broken stream
        assert!(size1 <= u16::MAX as usize);
        assert!(size2 <= u16::MAX as usize);
        assert!(size3 <= u16::MAX as usize);

        // Update the jumptable with the real sizes
        self.writer.change_bits(size_idx, size1 as u16, 16);
        self.writer.change_bits(size_idx + 16, size2 as u16, 16);
        self.writer.change_bits(size_idx + 32, size3 as u16, 16);
    }

    /// Encode one stream and pad it to fill the last byte
    fn encode_stream<VV: AsMut<Vec<u8>>>(
        table: &HuffmanTable,
        writer: &mut BitWriter<VV>,
        data: &[u8],
    ) {
        for symbol in data.iter().rev() {
            let (code, num_bits) = table.codes[*symbol as usize];
            debug_assert!(num_bits > 0);
            writer.write_bits(code, num_bits as usize);
        }

        let bits_to_fill = writer.misaligned();
        if bits_to_fill == 0 {
            writer.write_bits(1u32, 8);
        } else {
            writer.write_bits(1u32, bits_to_fill);
        }
    }

    pub(super) fn weights(&self) -> Vec<u8> {
        let max = self.table.codes.iter().map(|(_, nb)| nb).max().unwrap();
        let weights = self
            .table
            .codes
            .iter()
            .copied()
            .map(|(_, nb)| if nb == 0 { 0 } else { max - nb + 1 })
            .collect::<Vec<u8>>();

        weights
    }

    pub(crate) fn write_table(&mut self) -> bool {
        // Port of the reference's `HUF_writeCTable`: the weight stream goes through
        // FSE only when that beats the raw 4-bit packing (`hSize < maxSymbolValue/2`),
        // otherwise the weights are stored as plain nibbles. A table where a single
        // symbol owns the whole probability space is never emitted: every one of its
        // transitions costs zero bits, so no decoder can ever find the end of the
        // stream (that is also why the reference's compressors return an RLE marker
        // for such input instead of a table).
        let weights = self.weights();
        let weights = &weights[..weights.len() - 1]; // the last weight is implied

        // The FSE candidate is built into a scratch writer: whether it is used
        // depends on its size, and the header byte before it must be known first.
        let mut fse_bytes: Vec<u8> = Vec::new();
        // `encode_interleaved` needs at least four symbols; shorter streams are
        // never worth FSE anyway (`hSize < maxSymbolValue/2` cannot hold).
        if weights.len() > 3 {
            let table = fse_encoder::build_table_from_data(weights.iter().copied(), 6, false);
            if !table.is_degenerate() {
                let mut scratch = BitWriter::new();
                let mut encoder = FSEEncoder::new(table, &mut scratch);
                encoder.encode_interleaved(weights);
                fse_bytes = scratch.dump();
            }
        }

        // `hSize > 1` mirrors the reference's condition, `hSize < maxSymbolValue/2`
        // is its compression-worthiness check. The raw packing can address at most
        // 128 weights (header byte 128..=255); past that the FSE stream is used even
        // when it is not smaller than the raw packing would have been.
        let use_fse = if weights.len() > 128 {
            // Neither the raw packing (>128 weights) nor a degenerate FSE table can
            // express this stream: report failure so the caller stores literals raw,
            // exactly like the reference's `HUF_writeCTable` error path.
            if fse_bytes.is_empty() {
                return false;
            }
            true
        } else {
            fse_bytes.len() > 1 && fse_bytes.len() < weights.len() / 2
        };

        if use_fse {
            debug_assert!(fse_bytes.len() < 128);
            self.writer.write_bits(fse_bytes.len() as u8, 8);
            for byte in fse_bytes {
                self.writer.write_bits(byte, 8);
            }
            return true;
        }

        self.writer.write_bits((weights.len() + 127) as u8, 8);
        let pairs = weights.chunks_exact(2);
        let remainder = pairs.remainder();
        for pair in pairs.into_iter() {
            let weight1 = pair[0];
            let weight2 = pair[1];
            assert!(weight1 < 16);
            assert!(weight2 < 16);
            self.writer.write_bits(weight2, 4);
            self.writer.write_bits(weight1, 4);
        }
        if !remainder.is_empty() {
            let weight = remainder[0];
            assert!(weight < 16);
            self.writer.write_bits(weight << 4, 8);
        }
        true
    }
}

/// The weight-table description as whole bytes.
///
/// `HUF_writeCTable` pads its own bit stream to a byte boundary, so its output can be replayed
/// at any bit offset in the frame's writer.
pub(crate) fn table_description(table: &HuffmanTable) -> Option<Vec<u8>> {
    let mut scratch = BitWriter::new();
    let mut encoder = HuffmanEncoder::new(table, &mut scratch);
    if !encoder.write_table() {
        return None;
    }
    Some(scratch.dump())
}

#[derive(Default, Clone, Copy)]
struct Node {
    /// Cumulative count of this node (or of the merged subtree).
    count: u32,
    /// Leaf symbol; for internal nodes the value is unused, as in the reference.
    byte: u8,
    parent: u16,
    nb_bits: u8,
}

fn highbit32(x: u32) -> u32 {
    x.ilog2()
}

/// One entry of the reference's `nodeElt`, as `HUF_sort` manipulates it.
#[derive(Clone, Copy)]
struct SortElt {
    count: u32,
    byte: u8,
}

/// Port of 1.6.0's `HUF_sort`.
///
/// This is not the 1.4.8 sort and it is not stable, which is the whole point. Symbols whose count
/// is below `RANK_POSITION_DISTINCT_COUNT_CUTOFF` get a bucket of exactly their own count, so a
/// bucket never holds two different counts and its insertion order (ascending symbol) survives.
/// Counts at or above the cutoff are bucketed by `highbit32`, which *does* put different counts
/// together, and such a bucket is sorted with `HUF_simpleQuickSort` - a quicksort with a rightmost
/// pivot and no stability guarantee.
///
/// That difference is observable. On the 400 KB log at level 13, block 4 has two symbols (51 and
/// 57) with 310 occurrences each. They land in the same log bucket, the reference's quicksort
/// separates them one way and a stable sort the other, and the two then get code lengths 7 and 8
/// swapped. The frame stays the same size and differs from byte 23 - the first byte of the weight
/// table - onward.
fn sort_symbols(nodes: &mut [Node], counts: &[usize]) {
    // `huf_compress.c`: 192 buckets, 32 of them logarithmic, the rest one count each.
    const RANK_POSITION_TABLE_SIZE: usize = 192;
    const RANK_POSITION_MAX_COUNT_LOG: usize = 32;
    const RANK_POSITION_LOG_BUCKETS_BEGIN: usize =
        (RANK_POSITION_TABLE_SIZE - 1) - RANK_POSITION_MAX_COUNT_LOG - 1;
    let distinct_cutoff: usize = RANK_POSITION_LOG_BUCKETS_BEGIN
        + highbit32(RANK_POSITION_LOG_BUCKETS_BEGIN as u32) as usize;

    // `HUF_getIndex`.
    let get_index = |count: u32| -> usize {
        if (count as usize) < distinct_cutoff {
            count as usize
        } else {
            highbit32(count) as usize + RANK_POSITION_LOG_BUCKETS_BEGIN
        }
    };

    let mut rank_position = [(0usize, 0usize); RANK_POSITION_TABLE_SIZE]; // (base, curr)
    for &c in counts.iter() {
        rank_position[get_index(c as u32)].0 += 1;
    }
    for n in (1..RANK_POSITION_TABLE_SIZE).rev() {
        rank_position[n - 1].0 += rank_position[n].0;
        rank_position[n - 1].1 = rank_position[n - 1].0;
    }

    // Place each symbol; `r = getIndex(c) + 1` makes `base[r]` the number of symbols in strictly
    // fuller buckets, so the array fills from the largest count downward.
    //
    // On the stack: the alphabet is at most 256 symbols and this sort is a per-block fixed cost.
    // A heap allocation here was one of the four per-block allocations left in the literal path.
    let mut sorted_buf = [SortElt { count: 0, byte: 0 }; 256];
    let sorted = &mut sorted_buf[..counts.len()];
    for (symbol, &c) in counts.iter().enumerate() {
        let r = get_index(c as u32) + 1;
        let pos = rank_position[r].1;
        rank_position[r].1 += 1;
        sorted[pos] = SortElt {
            count: c as u32,
            byte: symbol as u8,
        };
    }

    /// `HUF_insertionSort`: descending by count, stable for equal counts because the shift
    /// condition is strict.
    ///
    /// The range is `isize` on purpose: the reference walks `int` indices and lets a reversed
    /// range fall through as "nothing to do" (`high - low + 1` is not positive). `usize` cannot
    /// represent that, and an underflow there is a panic in debug and a wild index in release.
    fn insertion_sort(arr: &mut [SortElt], low: isize, high: isize) {
        for i in (low + 1)..=high {
            let key = arr[i as usize];
            let mut j = i;
            while j > low && arr[(j - 1) as usize].count < key.count {
                arr[j as usize] = arr[(j - 1) as usize];
                j -= 1;
            }
            arr[j as usize] = key;
        }
    }

    /// `HUF_quickSortPartition`: rightmost element as pivot, `>` so equal keys stay put during the
    /// scan and are then disturbed by the final swap - which is where the instability comes from.
    fn partition(arr: &mut [SortElt], low: isize, high: isize) -> isize {
        let pivot = arr[high as usize].count;
        let mut i = low - 1;
        for j in low..high {
            if arr[j as usize].count > pivot {
                i += 1;
                arr.swap(i as usize, j as usize);
            }
        }
        arr.swap((i + 1) as usize, high as usize);
        i + 1
    }

    /// `HUF_simpleQuickSort`: below eight elements it defers to insertion sort, otherwise it
    /// partitions and recurses into the smaller side, looping on the larger.
    fn simple_quick_sort(arr: &mut [SortElt], low: isize, high: isize) {
        const INSERTION_SORT_THRESHOLD: isize = 8;
        if high - low < INSERTION_SORT_THRESHOLD {
            insertion_sort(arr, low, high);
            return;
        }
        let (mut low, mut high) = (low, high);
        while low < high {
            let idx = partition(arr, low, high);
            if idx - low < high - idx {
                simple_quick_sort(arr, low, idx - 1);
                low = idx + 1;
            } else {
                simple_quick_sort(arr, idx + 1, high);
                high = idx - 1;
            }
        }
    }

    // Only the logarithmic buckets need sorting: the one-count-per-bucket ones already hold a
    // single count in ascending symbol order.
    for (bucket_start, bucket_end) in &rank_position[distinct_cutoff..RANK_POSITION_TABLE_SIZE - 1]
    {
        let bucket_size = bucket_end - bucket_start;
        let bucket_start = *bucket_start;
        if bucket_size > 1 {
            simple_quick_sort(
                sorted,
                bucket_start as isize,
                (bucket_start + bucket_size - 1) as isize,
            );
        }
    }

    // Leaves live at `index + 1`: slot 0 is the merge-time barrier.
    for (i, elt) in sorted.iter().enumerate() {
        nodes[i + 1].count = elt.count;
        nodes[i + 1].byte = elt.byte;
    }
}

/// Port of `HUF_buildTree`. `nodes` layout matches the reference's `huffNode`:
/// leaves occupy [0, 256), internal nodes start at 256 (`STARTNODE`), and the
/// strong barrier sits one slot before the leaves (`nodes[0]`, shifted here by
/// the extra leading slot used for the fake entry).
fn build_tree(nodes: &mut [Node], max_symbol_value: u32) -> usize {
    // Reference indices: leaves 0..=255, internal nodes from STARTNODE, the fake
    // barrier at -1. `hi` maps a reference index onto our barrier-shifted array.
    #[inline(always)]
    fn hi(i: isize) -> usize {
        (i + 1) as usize
    }
    const STARTNODE: isize = 256;

    let mut non_null_rank = max_symbol_value as isize;
    while nodes[hi(non_null_rank)].count == 0 {
        non_null_rank -= 1;
    }
    let mut low_s = non_null_rank;
    let node_root = STARTNODE + low_s - 1;
    let mut low_n = STARTNODE;
    let mut node_nb = STARTNODE;
    nodes[hi(low_s)].parent = node_nb as u16;
    nodes[hi(low_s - 1)].parent = node_nb as u16;
    nodes[hi(node_nb)].count = nodes[hi(low_s)].count + nodes[hi(low_s - 1)].count;
    node_nb += 1;
    low_s -= 2;
    for n in node_nb..=node_root {
        nodes[hi(n)].count = 1 << 30;
    }
    nodes[hi(-1)].count = 1 << 31; // fake entry, strong barrier

    while node_nb <= node_root {
        let n1 = if nodes[hi(low_s)].count < nodes[hi(low_n)].count {
            let r = low_s;
            low_s -= 1;
            r
        } else {
            let r = low_n;
            low_n += 1;
            r
        };
        let n2 = if nodes[hi(low_s)].count < nodes[hi(low_n)].count {
            let r = low_s;
            low_s -= 1;
            r
        } else {
            let r = low_n;
            low_n += 1;
            r
        };
        nodes[hi(node_nb)].count = nodes[hi(n1)].count + nodes[hi(n2)].count;
        nodes[hi(n1)].parent = node_nb as u16;
        nodes[hi(n2)].parent = node_nb as u16;
        node_nb += 1;
    }

    nodes[hi(node_root)].nb_bits = 0;
    for n in (STARTNODE..node_root).rev() {
        let p = nodes[hi(n)].parent as isize;
        nodes[hi(n)].nb_bits = nodes[hi(p)].nb_bits + 1;
    }
    for n in 0..=non_null_rank {
        let p = nodes[hi(n)].parent as isize;
        nodes[hi(n)].nb_bits = nodes[hi(p)].nb_bits + 1;
    }
    non_null_rank as usize
}

/// Port of `HUF_setMaxHeight`: cap the tree depth, repay the Kraft overshoot
/// by promoting the cheapest deep nodes, exactly like the reference.
fn set_max_height(nodes: &mut [Node], last_non_null: usize, max_nb_bits_in: u32) -> usize {
    let max_nb_bits = max_nb_bits_in as usize;
    let largest_bits = nodes[last_non_null + 1].nb_bits as usize;
    if largest_bits <= max_nb_bits {
        return largest_bits;
    }
    let mut total_cost: i32 = 0;
    let base_cost = 1i32 << (largest_bits - max_nb_bits);
    let mut n = last_non_null as i32;
    while nodes[n as usize + 1].nb_bits as usize > max_nb_bits {
        total_cost += base_cost - (1i32 << (largest_bits - nodes[n as usize + 1].nb_bits as usize));
        nodes[n as usize + 1].nb_bits = max_nb_bits as u8;
        n -= 1;
    }
    while nodes[n as usize + 1].nb_bits as usize == max_nb_bits {
        n -= 1;
    }
    total_cost >>= largest_bits - max_nb_bits;

    const NO_SYMBOL: i32 = -1;
    let mut rank_last = alloc::vec![NO_SYMBOL; 14];
    {
        let mut current_nb_bits = max_nb_bits;
        let mut pos = n;
        while pos >= 0 {
            if nodes[pos as usize + 1].nb_bits as usize >= current_nb_bits {
                pos -= 1;
                continue;
            }
            current_nb_bits = nodes[pos as usize + 1].nb_bits as usize;
            rank_last[max_nb_bits - current_nb_bits] = pos;
            pos -= 1;
        }
    }
    while total_cost > 0 {
        let mut n_bits_to_decrease = (highbit32(total_cost as u32) + 1) as usize;
        while n_bits_to_decrease > 1 {
            let high_pos = rank_last[n_bits_to_decrease];
            let low_pos = rank_last[n_bits_to_decrease - 1];
            if high_pos == NO_SYMBOL {
                n_bits_to_decrease -= 1;
                continue;
            }
            if low_pos == NO_SYMBOL {
                break;
            }
            let high_total = nodes[high_pos as usize + 1].count;
            let low_total = 2 * nodes[low_pos as usize + 1].count;
            if high_total <= low_total {
                break;
            }
            n_bits_to_decrease -= 1;
        }
        if n_bits_to_decrease >= 14 {
            n_bits_to_decrease = 13;
        }
        while rank_last[n_bits_to_decrease] == NO_SYMBOL {
            n_bits_to_decrease += 1;
        }
        total_cost -= 1i32 << (n_bits_to_decrease - 1);
        let idx = rank_last[n_bits_to_decrease] as usize + 1;
        nodes[idx].nb_bits += 1;

        if rank_last[n_bits_to_decrease - 1] == NO_SYMBOL {
            rank_last[n_bits_to_decrease - 1] = rank_last[n_bits_to_decrease];
        }
        if rank_last[n_bits_to_decrease] == 0 {
            rank_last[n_bits_to_decrease] = NO_SYMBOL;
        } else {
            rank_last[n_bits_to_decrease] -= 1;
            if nodes[rank_last[n_bits_to_decrease] as usize + 1].nb_bits as usize
                != max_nb_bits - n_bits_to_decrease
            {
                rank_last[n_bits_to_decrease] = NO_SYMBOL;
            }
        }
    }
    while total_cost < 0 {
        if rank_last[1] == NO_SYMBOL {
            while nodes[n as usize + 1].nb_bits as usize == max_nb_bits {
                n -= 1;
            }
            nodes[(n + 1) as usize + 1].nb_bits -= 1;
            rank_last[1] = n + 1;
            total_cost += 1;
            continue;
        }
        nodes[(rank_last[1] + 1) as usize + 1].nb_bits -= 1;
        rank_last[1] += 1;
        total_cost += 1;
    }
    max_nb_bits
}

/// `Clone` because the splitter needs the table that was current *before* the block is emitted.
///
/// The reference keeps that as `prevCBlock->entropy` and only swaps the new one in at the end of
/// the block (`ZSTD_blockState_confirmRepcodesAndEntropyTables`), so an estimate taken mid-block
/// must see the previous table, never the one this block has just written. A snapshot is that
/// state; without it a 74-symbol table was compared where the reference compares 49.
#[derive(Clone)]
pub struct HuffmanTable {
    /// Index is the symbol, values are the bitstring in the lower bits of the u32 and the amount of bits in the u8
    codes: Vec<(u32, u8)>,
}

impl HuffmanTable {
    pub fn build_from_data(data: &[u8]) -> Self {
        let mut counts = [0; 256];
        let mut max = 0;
        for x in data {
            counts[*x as usize] += 1;
            max = max.max(*x);
        }

        Self::build_from_counts(&counts[..=max as usize])
    }

    /// `HUF_compress`'s `HUF_flags_optimalDepth` path: probe the depth instead of guessing it.
    ///
    /// `ZSTD_compressLiterals` sets that flag when `strategy >= HUF_OPTIMAL_DEPTH_THRESHOLD`, and
    /// `huf.h:117` defines the threshold as `ZSTD_btultra` - so levels 18 and above probe while 16
    /// and 17 do not. That is exactly the split that showed up in the frames: 16 and 17 matched
    /// byte for byte, 18 to 22 did not, and the difference sat in the table description
    /// (295 bytes against 292 on the 400 KB log's block 1) rather than in the data.
    ///
    /// The probe walks `minTableLog ..= 11` and keeps the depth with the smallest
    /// `description + payload`, stopping when the size stops improving (`HUF_optimalTableLog`,
    /// `huf_compress.c:1287`).
    pub fn build_from_data_optimal(data: &[u8]) -> Self {
        const MAX_TABLE_LOG: u32 = 11;
        let mut counts = [0usize; 256];
        let mut max = 0;
        for x in data {
            counts[*x as usize] += 1;
            max = max.max(*x);
        }
        let counts = &counts[..=max as usize];
        // `HUF_cardinality` / `HUF_minTableLog`: enough bits for the symbols that occur at all.
        let cardinality = counts.iter().filter(|&&count| count != 0).count() as u32;
        let min_table_log = highest_bit_set(cardinality.max(1) as usize) as u32;
        let mut counts_u32 = [0u32; 256];
        for (symbol, &count) in counts.iter().enumerate() {
            counts_u32[symbol] = count as u32;
        }

        let mut best_size = usize::MAX - 1;
        let mut best_table = None;
        let mut guess = min_table_log;
        while guess <= MAX_TABLE_LOG {
            let (table, max_bits) = Self::build_from_counts_at_log(counts, guess);
            // The tree came out shallower than asked for, and there is still room to try: no
            // deeper request can help.
            if max_bits < guess && guess > min_table_log {
                break;
            }
            let Some(description) = table.description_len() else {
                guess += 1;
                continue;
            };
            let new_size = table.estimated_compressed_size(&counts_u32) + description;
            if new_size > best_size + 1 {
                break;
            }
            if new_size < best_size {
                best_size = new_size;
                best_table = Some(table);
            }
            guess += 1;
        }
        match best_table {
            Some(table) => table,
            // No depth produced a describable table; fall back to the estimate so the caller sees
            // the same shape it would have without the probe.
            None => Self::build_from_counts(counts),
        }
    }

    pub fn build_from_counts(counts: &[usize]) -> Self {
        let total: usize = counts.iter().sum();
        let max_symbol_value = counts.len() - 1;
        let depth = huf_optimal_table_log(total, max_symbol_value);
        Self::build_from_counts_at_log(counts, depth).0
    }

    /// The same table, with the depth given rather than guessed.
    ///
    /// `HUF_buildCTable_wksp` takes `maxNbBits` as an argument, and
    /// [`Self::build_from_counts`] fills it from the cheap `FSE_optimalTableLog_internal` estimate.
    /// That estimate is what the reference uses **only** while `HUF_flags_optimalDepth` is off;
    /// from `ZSTD_btultra` up it probes every depth instead (see
    /// [`Self::build_from_data_optimal`]). This form exists so the probe can drive it.
    ///
    /// Returns the table and the depth it actually used (`HUF_buildCTable_wksp`'s `maxBits`), which
    /// is what the probe compares against the depth it asked for.
    pub fn build_from_counts_at_log(counts: &[usize], depth: u32) -> (Self, u32) {
        // Ported from the reference's `HUF_buildCTable_wksp` (zstd 1.4.8):
        // sort symbols by decreasing count, merge the two least frequent nodes
        // until one root remains, then cap the tree depth at 11 bits like the
        // reference does. The previous greedy weight distribution produced
        // valid-but-degenerate trees for near-uniform histograms (one symbol at
        // two bits, everything else at maximum depth); the degenerate weight
        // vector in turn produced an FSE table where one symbol had the entire
        // probability - a stream neither the reference decoder nor ours can
        // terminate.
        // On the stack: this runs once per block, and the three buffers below were three heap
        // allocations plus a 4 KiB `memset` each time, on a path that is the fixed cost of a small
        // frame. 514 nodes is 4 KiB, the size of the workspace the reference keeps.
        let mut nodes = [Node::default(); 2 * 256 + 2];
        // `build_tree` walks the symbols from the top down until it finds a non-zero count, so an
        // all-zero histogram drives it off the front of the array and panics with an index of
        // `usize::MAX`. There is no tree for that input; say so here instead of leaving the
        // caller to read an out-of-bounds message.
        assert!(
            counts.iter().any(|&count| count != 0),
            "build_from_counts needs at least one non-zero count: an empty histogram has no tree"
        );
        let max_symbol_value = counts.len() - 1;
        sort_symbols(&mut nodes, counts);
        let non_null_rank = build_tree(&mut nodes, max_symbol_value as u32);
        // `HUF_optimalTableLog` decides how many bits the tree may use; the cap is what the
        // description is measured in, so a fixed 11 describes more weights than a short run can pay
        // for.
        let max_nb_bits = set_max_height(&mut nodes, non_null_rank, depth);

        // Canonical code lengths per symbol, then translate to the weight space
        // `build_from_weights` consumes (weight = max_nb_bits - nb_bits + 1).
        let symbol_count = counts.len();
        let mut nb_bits = [0usize; 256];
        for n in 0..=non_null_rank {
            nb_bits[nodes[n + 1].byte as usize] = nodes[n + 1].nb_bits as usize;
        }
        let mut weights = [0usize; 256];
        for (symbol, &nb) in nb_bits[..symbol_count].iter().enumerate() {
            weights[symbol] = if nb == 0 { 0 } else { max_nb_bits - nb + 1 };
        }
        let table = Self::build_from_weights(&weights[..symbol_count]);
        (table, max_nb_bits as u32)
    }

    pub fn build_from_weights(weights: &[usize]) -> Self {
        // On the stack, for the same reason as the node array in `build_from_counts_at_log`: this
        // is the per-block fixed cost, and 256 entries is a few hundred bytes.
        #[derive(Clone, Copy, Default)]
        struct SortEntry {
            symbol: u8,
            weight: usize,
        }
        let mut sorted = [SortEntry::default(); 256];
        let mut sorted_len = 0usize;

        // Only non-zero weights are interesting here.
        for (symbol, weight) in weights.iter().copied().enumerate() {
            if weight > 0 {
                sorted[sorted_len] = SortEntry {
                    symbol: symbol as u8,
                    weight,
                };
                sorted_len += 1;
            }
        }
        let sorted = &mut sorted[..sorted_len];
        // Symbols ordered by weight, then by symbol. Every symbol appears at most once, so a
        // stable sort by weight alone leaves equal weights in the ascending symbol order they
        // were pushed in - which is what the `(weight, symbol)` comparator above spells out. A
        // counting sort therefore produces the identical order, without the comparison sort's
        // 37 000 Ir per block: the weights are at most the table log (<= 12 in the format), so a
        // 64-bucket histogram is enough, and the fallback keeps the old path for anything larger.
        const WEIGHT_BUCKETS: usize = 64;
        let mut ordered = [SortEntry::default(); 256];
        let sorted: &[SortEntry] = if sorted.iter().all(|entry| entry.weight < WEIGHT_BUCKETS) {
            let mut count = [0u16; WEIGHT_BUCKETS];
            for entry in sorted.iter() {
                count[entry.weight] += 1;
            }
            let mut next = [0u16; WEIGHT_BUCKETS];
            let mut acc = 0u16;
            for weight in 0..WEIGHT_BUCKETS {
                next[weight] = acc;
                acc += count[weight];
            }
            for &entry in sorted.iter() {
                let slot = &mut next[entry.weight];
                ordered[*slot as usize] = entry;
                *slot += 1;
            }
            &ordered[..sorted_len]
        } else {
            sorted.sort_by(|left, right| match left.weight.cmp(&right.weight) {
                Ordering::Equal => left.symbol.cmp(&right.symbol),
                other => other,
            });
            &sorted[..]
        };

        // Prepare huffman table with placeholders
        let mut table = HuffmanTable {
            codes: Vec::with_capacity(weights.len()),
        };
        for _ in 0..weights.len() {
            table.codes.push((0, 0));
        }

        // Determine the number of bits needed for codes with the lowest weight
        let weight_sum = sorted.iter().map(|e| 1 << (e.weight - 1)).sum::<usize>();
        if !weight_sum.is_power_of_two() {
            panic!("This is an internal error");
        }
        let max_num_bits = highest_bit_set(weight_sum) - 1; // this is a log_2 of a clean power of two

        // Starting at the symbols with the lowest weight we update the placeholders in the table
        let mut current_code = 0;
        let mut current_weight = 0;
        let mut current_num_bits = 0;
        for entry in sorted.iter() {
            // If the entry isn't the same weight as the last one we need to change a few things
            if current_weight != entry.weight {
                // The code shifts by the difference of the weights to allow for enough unique values
                current_code >>= entry.weight - current_weight;
                // Encoding a symbol of this weight will take less bits than the previous weight
                current_num_bits = max_num_bits - (entry.weight - 1);
                // Run the next update when the weight changes again
                current_weight = entry.weight;
            }
            table.codes[entry.symbol as usize] = (current_code as u32, current_num_bits as u8);
            current_code += 1;
        }

        table
    }

    /// `HUF_getNbBitsFromCTable`: the code length of `symbol`, zero when the table does not
    /// name it (the reference answers the same for a symbol past `maxSymbolValue`).
    pub(crate) fn nb_bits(&self, symbol: usize) -> u32 {
        self.codes
            .get(symbol)
            .map_or(0, |&(_, bits)| u32::from(bits))
    }

    /// True when every byte in `data` has a code in this table.
    ///
    /// Comparing two tables cannot tell "this symbol does not occur" from "this
    /// symbol has a zero-length code", because both look like a zero. A table built for a single
    /// symbol is exactly the second case, and the caller needs the first question answered about
    /// the bytes it is about to write.
    pub fn covers(&self, data: &[u8]) -> bool {
        data.iter().all(|&byte| {
            let index = byte as usize;
            index < self.codes.len() && self.codes[index].1 > 0
        })
    }

    /// `HUF_validateCTable` (`huf_compress.c`): can this table encode every symbol that occurs in
    /// `counts`?
    ///
    /// Two rules, and the first one is why [`Self::covers`] is not a substitute:
    ///
    /// * `header.maxSymbolValue < maxSymbolValue` fails outright. A table built from a narrow
    ///   alphabet cannot describe a wider one even if by luck every byte maps to a live code.
    /// * every symbol with a non-zero count must have a non-zero code width.
    ///
    /// [`Self::covers`] answers the second question against raw bytes, which cannot tell "this
    /// symbol does not occur" from "this symbol has a zero-length code" - and the reference asks
    /// against the histogram, symbol by symbol, exactly as written here.
    pub fn validate(&self, counts: &[u32; 256], max_symbol: usize) -> bool {
        let ok = !self.codes.is_empty()
            && self.codes.len() > max_symbol
            && counts
                .iter()
                .take(max_symbol + 1)
                .enumerate()
                .all(|(symbol, &count)| count == 0 || self.codes[symbol].1 > 0);
        ok
    }

    /// Bytes this table's description takes, or `None` when the weights have no legal description.
    ///
    /// `HUF_compress_internal` counts the description against the payload when it decides whether
    /// to reuse the previous block's table, so the price has to be measurable before anything is
    /// written. Measured by writing it to a scratch writer, which is what the reference does with
    /// `HUF_writeCTable_wksp`.
    pub fn description_len(&self) -> Option<usize> {
        let mut writer = BitWriter::new();
        {
            let mut encoder = HuffmanEncoder::new(self, &mut writer);
            if !encoder.write_table() {
                return None;
            }
        }
        Some(writer.index().div_ceil(8))
    }

    /// `HUF_estimateCompressedSize`: the payload bytes this table would produce for `counts`.
    ///
    /// The reference compares this against the same figure for a freshly built table plus that
    /// table's description; the difference is whether the block is written treeless.
    pub fn estimated_compressed_size(&self, counts: &[u32; 256]) -> usize {
        let mut bits: u64 = 0;
        for (symbol, &count) in counts.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let width = self.codes.get(symbol).map_or(0, |&(_, width)| width);
            bits += u64::from(count) * u64::from(width);
        }
        (bits >> 3) as usize
    }
}

/// The reference's `HUF_optimalTableLog` on the cheap path.
///
/// `ZSTD_compressLiterals` asks for `HUF_flags_optimalDepth` only from `btultra` up
/// (`HUF_OPTIMAL_DEPTH_THRESHOLD`), which probes every depth and keeps the cheapest. Every level
/// below it - which is every level this crate encodes today - takes
/// `FSE_optimalTableLog_internal(maxTableLog, srcSize, maxSymbolValue, minus = 1)`: the depth is
/// capped by the source size, floored by what the alphabet needs, and clamped to `5..=12`.
///
/// Why this matters: the depth is what the table description is measured in. A fixed 11 on a
/// 627-byte literal run describes more weights than the run can repay, and the literals come out
/// larger than the reference's - measured as 488 against 484 on the third block of a 400 KB log at
/// level 5, and as a different table altogether on blocks 4 and 6.
fn huf_optimal_table_log(src_size: usize, max_symbol_value: usize) -> u32 {
    // `HUF_TABLELOG_DEFAULT`, not `HUF_TABLELOG_MAX` (12): 12 is the absolute maximum the reference
    // allows at runtime, while 11 is the depth everything here is sized for. Asking for 12 produced
    // a weight table that `build_from_weights` cannot represent, which showed up as a panic inside
    // the round-trip tests rather than as a wrong answer.
    const MAX_TABLE_LOG: u32 = 11;
    const MIN_TABLE_LOG: u32 = 5;
    // One byte is RLE and never reaches here through the encoder, but `build_from_data` is public
    // and a test can hand it a degenerate histogram; answer the floor rather than underflowing.
    if src_size <= 1 || max_symbol_value == 0 {
        return MIN_TABLE_LOG;
    }
    // `ZSTD_highbit32` is the *index* of the top set bit, while `highest_bit_set` here counts bits,
    // so it is one larger. Getting that off by one asked for a depth one too deep, which is more
    // weights to describe than the reference writes.
    let highbit32 = |value: usize| highest_bit_set(value) as u32 - 1;
    // `maxBitsSrc = ZSTD_highbit32(srcSize - 1) - minus`, with `minus` = 1. The reference does this
    // in `U32`, so a one-bit source wraps to `0xFFFFFFFF` and the cap simply never applies; writing
    // it as a plain subtraction here panics on exactly that case ("subtract with overflow" on a
    // three-byte run). Say "no cap" instead of wrapping, because the floor below still decides.
    let max_bits_src = match highbit32(src_size - 1) {
        0 => u32::MAX,
        bits => bits - 1,
    };
    let mut table_log = MAX_TABLE_LOG;
    // `FSE_minTableLog`: enough bits for the source and enough to describe the alphabet.
    let min_bits_src = highbit32(src_size) + 1;
    let min_bits_symbols = highbit32(max_symbol_value) + 2;
    let min_bits = core::cmp::min(min_bits_src, min_bits_symbols);
    if max_bits_src < table_log {
        table_log = max_bits_src;
    }
    if min_bits > table_log {
        table_log = min_bits;
    }
    table_log.clamp(MIN_TABLE_LOG, MAX_TABLE_LOG)
}

/// Assert that the provided value is greater than zero, and returns index of the first set bit
fn highest_bit_set(x: usize) -> usize {
    assert!(x > 0);
    usize::BITS as usize - x.leading_zeros() as usize
}

#[test]
fn huffman() {
    let table = HuffmanTable::build_from_weights(&[2, 2, 2, 1, 1]);
    assert_eq!(table.codes[0], (1, 2));
    assert_eq!(table.codes[1], (2, 2));
    assert_eq!(table.codes[2], (3, 2));
    assert_eq!(table.codes[3], (0, 3));
    assert_eq!(table.codes[4], (1, 3));

    let table = HuffmanTable::build_from_weights(&[4, 3, 2, 0, 1, 1]);
    assert_eq!(table.codes[0], (1, 1));
    assert_eq!(table.codes[1], (1, 2));
    assert_eq!(table.codes[2], (1, 3));
    assert_eq!(table.codes[3], (0, 0));
    assert_eq!(table.codes[4], (0, 4));
    assert_eq!(table.codes[5], (1, 4));
}

/// `huf_optimal_table_log` lowers the table log for a short source from the source-size
/// bound, not from the alphabet. A power of two is where `src_size - 1` and `src_size` differ:
/// `highbit32(1023) = 9` asks for 8 bits, and shifting that one byte either way asks for 9.
#[test]
fn the_optimal_table_log_answers_the_source_size() {
    assert_eq!(8, huf_optimal_table_log(1024, 15));
    assert_eq!(7, huf_optimal_table_log(300, 15));
    assert_eq!(5, huf_optimal_table_log(64, 15));
    assert_eq!(5, huf_optimal_table_log(4, 1));
    // A one-byte source is RLE and the alphabet bound is the floor.
    assert_eq!(5, huf_optimal_table_log(1, 0));
}

/// The optimal-depth probe walks `min_table_log ..= 11` and keeps the table with the smallest
/// `description + payload`. On a skewed input it must land on this table, not on a different
/// depth the probe's bookkeeping would pick if its comparisons drifted.
#[test]
fn the_optimal_probe_builds_the_skewed_table() {
    let mut data = alloc::vec::Vec::new();
    for (sym, reps) in [
        (0u8, 100usize),
        (1, 50),
        (2, 25),
        (3, 12),
        (4, 6),
        (5, 3),
        (6, 2),
        (7, 1),
    ] {
        for _ in 0..reps {
            data.push(sym);
        }
    }
    let table = HuffmanTable::build_from_data_optimal(&data);
    assert_eq!(
        alloc::vec![
            (1, 1),
            (1, 2),
            (1, 3),
            (1, 4),
            (0, 6),
            (1, 6),
            (2, 6),
            (3, 6)
        ],
        table.codes
    );
}

/// `HUF_getNbBitsFromCTable`: the code length the optimal parser prices a symbol with.
///
/// `huffman` asserts the `(code, length)` pairs themselves, but nothing read the accessor, so
/// replacing its body with `0` or `1` survived the whole suite: a flat cost only changes which
/// sequences the parser prefers, never whether the frame decodes.
#[test]
fn the_code_length_accessor_agrees_with_the_table() {
    let table = HuffmanTable::build_from_weights(&[2, 2, 2, 1, 1]);
    let lengths: alloc::vec::Vec<u32> = (0..5).map(|symbol| table.nb_bits(symbol)).collect();
    assert_eq!(alloc::vec![2, 2, 2, 3, 3], lengths);

    let table = HuffmanTable::build_from_weights(&[4, 3, 2, 0, 1, 1]);
    let lengths: alloc::vec::Vec<u32> = (0..6).map(|symbol| table.nb_bits(symbol)).collect();
    assert_eq!(alloc::vec![1, 2, 3, 0, 4, 4], lengths);

    assert_eq!(
        0,
        table.nb_bits(7),
        "a symbol the table does not name has no code length"
    );
}

/// `HuffmanTable::validate`: the table has to answer the histogram, not just itself.
///
/// Two independent rules and a length check are joined by `&&`, and nothing called the
/// predicate, so `-> false`, `-> true` and `&&` -> `||` all survived.
#[test]
fn validate_answers_the_histogram_it_is_given() {
    let table = HuffmanTable::build_from_weights(&[2, 2, 2, 1, 1]);

    let mut counts = [0u32; 256];
    counts[0] = 3;
    counts[4] = 7;
    assert!(table.validate(&counts, 4), "every used symbol has a code");

    counts[5] = 1;
    assert!(
        !table.validate(&counts, 5),
        "a histogram wider than the table must fail"
    );

    let table = HuffmanTable::build_from_weights(&[4, 3, 2, 0, 1, 1]);
    let mut counts = [0u32; 256];
    counts[3] = 5;
    assert!(
        !table.validate(&counts, 3),
        "a used symbol with a zero-length code must fail"
    );

    assert!(
        table.validate(&[0u32; 256], 5),
        "an empty histogram asks for nothing"
    );
}

/// Exactly 128 weights still go through the raw packing: the header is `128 + 127 = 255`, the
/// last value the one-byte field can hold. `weights.len() > 128` -> `>=` sends this case to the
/// FSE description instead, which no test looked at because every table it wrote was shorter.
///
/// The description drops the last weight (the decoder implies it), so a 129-symbol table is
/// what gives the writer 128 weights. The first 128 are all 1, so an FSE description of them
/// would be degenerate and the writer must fall back to the raw nibbles; the last one, 8, makes
/// the Kraft sum `128 * 1 + 2^7 = 256`, a full code.
#[test]
fn exactly_128_written_weights_still_fit_the_raw_description() {
    let mut weights = alloc::vec![1usize; 128];
    weights.push(8);
    let table = HuffmanTable::build_from_weights(&weights);
    let mut writer = BitWriter::new();
    {
        let mut encoder = HuffmanEncoder::new(&table, &mut writer);
        assert!(encoder.write_table());
    }
    let bytes = writer.dump();
    assert_eq!(255, bytes[0], "128 weights are named as 128 + 127");
    assert_eq!(65, bytes.len(), "one header byte plus 128 four-bit weights");
}

/// Distributes weights that add up to a clean power of two
#[cfg(test)]
fn distribute_weights(amount: usize) -> Vec<usize> {
    assert!(amount >= 2);
    assert!(amount <= 256);
    let mut weights = Vec::new();

    // This is the trivial power of two we always need
    weights.push(1);
    weights.push(1);

    // This is the weight we are adding right now
    let mut target_weight = 1;
    // Counts how many times we have added weights
    let mut weight_counter = 2;

    // We always add a power of 2 new weights so that the weights that we add equal
    // the weights are already in the vec if raised to the power of two.
    // This means we double the weights in the vec -> results in a new power of two
    //
    // Example: [1, 1]      -> [1,1,2]       (2^1 + 2^1 == 2^2)
    //
    // Example: [1, 1]      -> [1,1,1,1]     (2^1 + 2^1 == 2^1 + 2^1)
    //          [1,1,1,1]   -> [1,1,1,1,3]   (2^1 + 2^1 + 2^1 + 2^1 == 2^3)
    while weights.len() < amount {
        let mut add_new = 1 << (weight_counter - target_weight);
        let available_space = amount - weights.len();

        // If the amount of new weights needed to get to the next power of two would exceed amount
        // We instead add 1 of a bigger weight and start the cycle again
        if add_new > available_space {
            // TODO we could maybe instead do this until add_new <= available_space?
            //  target_weight += 1
            //  add_new /= 2
            target_weight = weight_counter;
            add_new = 1;
        }

        for _ in 0..add_new {
            weights.push(target_weight);
        }
        weight_counter += 1;
    }

    assert_eq!(amount, weights.len());

    weights
}

/// Sometimes distribute_weights generates weights that require too many bits to encode
/// This redistributes the weights to have less variance by raising the lower weights while still maintaining the
/// required attributes of the weight distribution
#[cfg(test)]
fn redistribute_weights(weights: &mut [usize], max_num_bits: usize) {
    let weight_sum_log = weights
        .iter()
        .copied()
        .map(|x| 1 << x)
        .sum::<usize>()
        .ilog2() as usize;

    // Nothing needs to be done, this is already fine
    if weight_sum_log < max_num_bits {
        return;
    }

    // We need to decrease the weight difference by the difference between weight_sum_log and max_num_bits
    let decrease_weights_by = weight_sum_log - max_num_bits + 1;

    // To do that we raise the lower weights up by that difference, recording how much weight we added in the process
    let mut added_weights = 0;
    for weight in weights.iter_mut() {
        if *weight < decrease_weights_by {
            for add in *weight..decrease_weights_by {
                added_weights += 1 << add;
            }
            *weight = decrease_weights_by;
        }
    }

    // Then we reduce weights until the added weights are equaled out
    while added_weights > 0 {
        // Find the highest weight that is still lower or equal to the added weight
        let mut current_idx = 0;
        let mut current_weight = 0;
        for (idx, weight) in weights.iter().copied().enumerate() {
            if 1 << (weight - 1) > added_weights {
                break;
            }
            if weight > current_weight {
                current_weight = weight;
                current_idx = idx;
            }
        }

        // Reduce that weight by 1
        added_weights -= 1 << (current_weight - 1);
        weights[current_idx] -= 1;
    }

    // At the end we normalize the weights so that they start at 1 again
    if weights[0] > 1 {
        let offset = weights[0] - 1;
        for weight in weights.iter_mut() {
            *weight -= offset;
        }
    }
}

#[test]
fn weights() {
    // assert_eq!(distribute_weights(5).as_slice(), &[1, 1, 2, 3, 4]);
    for amount in 2..=256 {
        let mut weights = distribute_weights(amount);
        assert_eq!(weights.len(), amount);
        let sum = weights
            .iter()
            .copied()
            .map(|weight| 1 << weight)
            .sum::<usize>();
        assert!(sum.is_power_of_two());

        for num_bit_limit in (amount.ilog2() as usize + 1)..=11 {
            redistribute_weights(&mut weights, num_bit_limit);
            let sum = weights
                .iter()
                .copied()
                .map(|weight| 1 << weight)
                .sum::<usize>();
            assert!(sum.is_power_of_two());
            assert!(
                sum.ilog2() <= 11,
                "Max bits too big: sum: {} {weights:?}",
                sum
            );

            let codes = HuffmanTable::build_from_weights(&weights).codes;
            for (code, num_bits) in codes.iter().copied() {
                for (code2, num_bits2) in codes.iter().copied() {
                    if num_bits == 0 || num_bits2 == 0 || (code, num_bits) == (code2, num_bits2) {
                        continue;
                    }
                    if num_bits <= num_bits2 {
                        let code2_shifted = code2 >> (num_bits2 - num_bits);
                        assert_ne!(
                            code, code2_shifted,
                            "{code:b},{num_bits:} is prefix of {code2:b},{num_bits2:}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn counts() {
    let counts = &[3, 0, 4, 1, 5];
    let table = HuffmanTable::build_from_counts(counts).codes;

    assert_eq!(table[1].1, 0);
    assert!(table[3].1 >= table[0].1);
    assert!(table[0].1 >= table[2].1);
    assert!(table[2].1 >= table[4].1);

    let counts = &[3, 0, 4, 0, 7, 2, 2, 2, 0, 2, 2, 1, 5];
    let table = HuffmanTable::build_from_counts(counts).codes;

    assert_eq!(table[1].1, 0);
    assert_eq!(table[3].1, 0);
    assert_eq!(table[8].1, 0);
    assert!(table[11].1 >= table[5].1);
    assert!(table[5].1 >= table[6].1);
    assert!(table[6].1 >= table[7].1);
    assert!(table[7].1 >= table[9].1);
    assert!(table[9].1 >= table[10].1);
    assert!(table[10].1 >= table[0].1);
    assert!(table[0].1 >= table[2].1);
    assert!(table[2].1 >= table[12].1);
    assert!(table[12].1 >= table[4].1);
}

#[test]
fn from_data() {
    let counts = &[3, 0, 4, 1, 5];
    let table = HuffmanTable::build_from_counts(counts).codes;

    let data = &[0, 0, 0, 2, 2, 2, 2, 3, 4, 4, 4, 4, 4];
    let table2 = HuffmanTable::build_from_data(data).codes;

    assert_eq!(table, table2);
}

#[cfg(all(test, feature = "std"))]
mod weight_table_regressions {
    use super::{HuffmanEncoder, HuffmanTable};
    use crate::bit_io::{BitReaderReversed, BitWriter};
    use crate::encoding::{compress_to_vec, CompressionLevel};
    use alloc::vec::Vec;
    use std::io::Write;
    use std::process::{Command, Stdio};

    /// Decodes a frame with the reference implementation.
    fn reference_decodes(blob: &[u8], raw: &[u8]) -> bool {
        let mut child = Command::new("zstd")
            .args(["-d", "-q", "--stdout", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(blob).unwrap();
        let out = child.wait_with_output().unwrap();
        out.status.success() && out.stdout == raw
    }

    /// Round-trips one huffman block through our own decoder.
    ///
    /// `None` means the input was skipped (too short, a single repeated byte, or a table the
    /// encoder declines) and says nothing about the decoder. `Some(true)` is the only answer
    /// that has checked something, so callers compare against `Some(true)` rather than against
    /// `true`: a helper that silently turns "do nothing" into success cannot be distinguished
    /// otherwise.
    fn round_trips(data: &[u8]) -> Option<bool> {
        if data.len() < 2 || data.iter().all(|x| *x == data[0]) {
            return None;
        }
        let mut writer = BitWriter::new();
        let encoder_table = HuffmanTable::build_from_data(data);
        let mut encoder = HuffmanEncoder::new(&encoder_table, &mut writer);
        if !encoder.encode(data, true) {
            return None;
        }
        let encoded = writer.dump();
        let mut decoder_table = super::super::huff0_decoder::HuffmanTable::new();
        let Ok(table_bytes) = decoder_table.build_decoder(&encoded) else {
            return Some(false);
        };
        let mut br = BitReaderReversed::new(&encoded[table_bytes as usize..]);
        let mut skipped = 0;
        loop {
            let v = br.get_bits(1);
            skipped += 1;
            if v == 1 || skipped > 8 {
                break;
            }
        }
        let mut decoder = super::super::huff0_decoder::HuffmanDecoder::new(&decoder_table);
        decoder.init_state(&mut br);
        let mut decoded = Vec::new();
        while br.bits_remaining() > -(decoder_table.max_num_bits as isize) {
            decoded.push(decoder.decode_symbol());
            decoder.next_state(&mut br);
        }
        Some(decoded == data)
    }

    /// Deterministic LCG, so the failing cases are reproducible.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    /// The generator behind the skewed inputs is fixed: a changed seed or shift would silently
    /// move every "skewed" test to different data while the assertions stayed green.
    #[test]
    fn the_lcg_sequence_is_fixed() {
        let mut rng = Lcg(0x1234_5678);
        let values: alloc::vec::Vec<u64> = (0..3).map(|_| rng.next()).collect();
        assert_eq!(alloc::vec![1703320802, 1150396665, 80925908], values);
    }

    /// Ascending and uniform histograms produce near-uniform weight streams; those
    /// used to hit a degenerate FSE table (`p == table_size`) whose stream carries
    /// zero bits per symbol, so no decoder could find its end.
    #[test]
    fn uniform_and_ascending_histograms() {
        for size in 2..512usize {
            let uniform = alloc::vec![123u8; size];
            assert_eq!(
                None,
                round_trips(&uniform),
                "uniform size {size} is declined, not checked",
                size = size
            );
            let ascending: Vec<u8> = (0..size).map(|x| x as u8).collect();
            let got = round_trips(&ascending);
            assert_ne!(
                Some(false),
                got,
                "ascending size {size} must decode",
                size = size
            );
            // A 256-symbol alphabet has no weight table the encoder will describe, so the
            // helper declines it; every size below has to actually run.
            if size < 256 {
                assert_eq!(
                    Some(true),
                    got,
                    "ascending size {size} must be checked, not skipped",
                    size = size
                );
            }
        }
    }

    /// The reference check has to fail on a frame the reference rejects, otherwise
    /// `reference_decodes` returning a constant `true` is indistinguishable from a real answer.
    /// A byte flipped in the middle of a frame is either a checksum error or a different payload;
    /// either way the answer is `false`.
    #[test]
    fn the_reference_rejects_a_corrupted_frame() {
        let literals = b"the reference must reject this corrupted frame";
        let blob = compress_to_vec(literals.as_slice(), CompressionLevel::Fastest);
        let mut corrupted = blob.clone();
        let at = corrupted.len() / 2;
        corrupted[at] ^= 0xFF;
        assert!(
            !reference_decodes(&corrupted, literals),
            "a corrupted frame must not be reported as decoded"
        );
        // A valid frame that decodes to other bytes must fail too: the helper has to compare
        // the output, not only the exit status.
        assert!(
            !reference_decodes(&blob, b"not what the frame holds"),
            "a frame for different bytes must not be reported as decoded"
        );
    }

    /// Skewed literal histograms (the shape of the Huffman weight table with a
    /// probability above one half) must be readable by the reference decoder.
    #[test]
    fn skewed_inputs_decode_with_reference() {
        for hi in [7u64, 15, 31, 63, 127] {
            for n in [12usize, 16, 20, 26, 34, 50] {
                let mut rng = Lcg(0x1234_5678 ^ (hi * 1000 + n as u64));
                let literals: Vec<u8> = (0..n)
                    .map(|_| {
                        let r = rng.next();
                        if r % 10 < 6 {
                            0
                        } else {
                            (rng.next() % (hi + 1)) as u8
                        }
                    })
                    .collect();
                let blob = compress_to_vec(literals.as_slice(), CompressionLevel::Fastest);
                assert!(
                    reference_decodes(&blob, &literals),
                    "reference rejects hi={hi} n={n}",
                    hi = hi,
                    n = n
                );
            }
        }
    }
}

#[cfg(test)]
mod height_cap {
    use super::*;

    /// A histogram whose counts are Fibonacci numbers makes the deepest possible Huffman tree -
    /// every merge is forced, so `n` symbols give a tree `n - 1` levels deep. That is the only
    /// shape found here that drives `set_max_height` past its fast return at all, and it is why
    /// the correction below had no coverage: ordinary text produces trees far shallower than the
    /// 11-bit cap.
    fn fibonacci_counts(n: usize) -> alloc::vec::Vec<usize> {
        let mut counts = alloc::vec![1usize, 1];
        while counts.len() < n {
            let len = counts.len();
            counts.push(counts[len - 1] + counts[len - 2]);
        }
        counts.truncate(n);
        counts
    }

    /// Capping the depth has to leave a *complete* code: every slot of the `1 << max_nb_bits`
    /// table reachable, which is exactly what a Kraft sum of `1 << max_nb_bits` means.
    ///
    /// This is the invariant the whole correction exists to preserve. Promotion of deep nodes
    /// adds a bit to one symbol, which halves its contribution to the sum, so the loop has to add
    /// the same amount back by shortening something else. `build_from_weights` refuses a weight
    /// vector whose Kraft sum is not a power of two with "This is an internal error" - a panic,
    /// not a wrong answer - so a bug here shows up as a crash while compressing, and only on
    /// histograms extreme enough to need the correction.
    #[test]
    fn capping_the_depth_keeps_the_code_complete() {
        for n in 12..=30usize {
            let counts = fibonacci_counts(n);
            let mut nodes = alloc::vec![Node::default(); 2 * 256 + 2];
            sort_symbols(&mut nodes, &counts);
            let non_null_rank = build_tree(&mut nodes, (counts.len() - 1) as u32);

            let deepest_before = (0..=non_null_rank)
                .map(|i| nodes[i + 1].nb_bits)
                .max()
                .unwrap();
            let max_nb_bits = set_max_height(&mut nodes, non_null_rank, 11);

            assert_eq!(11, max_nb_bits, "n={}: the limit must be 11", n);
            let deepest_after = (0..=non_null_rank)
                .map(|i| nodes[i + 1].nb_bits)
                .max()
                .unwrap();
            assert!(
                deepest_after as usize <= 11,
                "n={}: the longest branch must fit in 11 bits, was {}, became {}",
                n,
                deepest_before,
                deepest_after
            );
            assert_eq!(
                11, deepest_after,
                "n={n}: correction must consume the whole limit, otherwise the code stops being complete"
            );

            // Kraft: sum of 2^(max - nb_bits) over the symbols must be exactly 2^max.
            let kraft: u64 = (0..=non_null_rank)
                .map(|i| 1u64 << (11 - nodes[i + 1].nb_bits as usize))
                .sum();
            assert_eq!(
                1u64 << 11,
                kraft,
                "n={}: the Kraft sum must be exactly 2^11, otherwise the tree is incomplete",
                n
            );

            // Only histograms deep enough to need the correction are interesting; the shallower
            // ones return early and would make this test pass for the wrong reason.
            if n >= 14 {
                assert!(
                    deepest_before as usize > 11,
                    "n={}: the histogram must require correction, otherwise the case is wrong",
                    n
                );
            }
        }
    }

    /// The exact lengths the correction produces, not only their Kraft sum.
    ///
    /// A complete Kraft sum leaves freedom: promoting one symbol and shortening another keeps the
    /// code valid while changing which symbols get short codes. Those variants compress worse and
    /// are invisible to both the round trip and the Kraft check, so the lengths themselves are
    /// pinned here. Taken from this port at commit 54f550b; the reference caps at 11 bits the same
    /// way (`HUF_setMaxHeight`).
    #[test]
    fn the_capped_lengths_are_these() {
        let cases: [(usize, &[u8]); 4] = [
            (14, &[11, 11, 11, 11, 10, 10, 8, 7, 6, 5, 4, 3, 2, 1]),
            (16, &[11, 11, 11, 11, 11, 11, 10, 9, 9, 7, 6, 5, 4, 3, 2, 1]),
            (
                20,
                &[
                    11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 10, 9, 8, 8, 6, 5, 4, 3, 2, 1,
                ],
            ),
            (
                24,
                &[
                    11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 10, 9, 9, 8, 6, 5, 4,
                    3, 2, 1,
                ],
            ),
        ];

        for (n, expected) in cases {
            let counts = fibonacci_counts(n);
            let mut nodes = alloc::vec![Node::default(); 2 * 256 + 2];
            sort_symbols(&mut nodes, &counts);
            let non_null_rank = build_tree(&mut nodes, (counts.len() - 1) as u32);
            set_max_height(&mut nodes, non_null_rank, 11);

            let mut lengths = alloc::vec![0u8; n];
            for i in 0..=non_null_rank {
                lengths[nodes[i + 1].byte as usize] = nodes[i + 1].nb_bits;
            }
            assert_eq!(
                expected,
                &lengths[..],
                "n={}: code lengths changed; if compression was intentionally improved, update the table",
                n
            );
        }
    }

    /// And the capped table still encodes and decodes the data it was built from.
    ///
    /// A complete Kraft sum is necessary but not sufficient: the lengths have to correspond to
    /// actual codes, and a table built from capped lengths must survive the round trip. The data
    /// realises every Fibonacci count - one copy of the rarest symbol, two of the next, and so on -
    /// which is what makes the tree degenerate in the first place.
    #[test]
    fn a_capped_table_round_trips() {
        for n in 14..=22usize {
            let counts = fibonacci_counts(n);
            let data: alloc::vec::Vec<u8> = counts
                .iter()
                .enumerate()
                .flat_map(|(symbol, &count)| alloc::vec![symbol as u8; count])
                .collect();

            let table = HuffmanTable::build_from_data(&data);
            assert!(
                table.covers(&data),
                "n={}: the table must cover all bytes it was built from",
                n
            );
            super::super::round_trip(&data);
        }
    }
}

/// The tree builder against the reference's own output.
///
/// `set_max_height` had 49 surviving mutants while every test passed, because a frame built from a
/// wrong tree is still a valid frame: round-trip succeeds, only the bytes differ, and nothing in
/// the suite compares bytes against the reference. The property that separates a right tree from a
/// wrong one is the exact `nbBits` per symbol, so this test compares exactly that.
///
/// The fixture is produced by `HUF_buildCTable_wksp` from zstd 1.4.8 itself - the program that
/// generates it lives in `~/.hermes/cache/scratch/zstd-src/tests/huff_fixgen.c` and the vectors are
/// deterministic (fixed seed, xorshift written out rather than libc `rand()`). Each line is
/// `kind|maxSymbolValue|maxNbBits|counts|nbBits`, one vector per line.
///
/// Note the one deliberate difference from `build_from_counts`: that function caps at 11 because
/// the encoder's own path always does, but `set_max_height` takes the limit as an argument, and the
/// reference is called with `maxNbBits` from `HUF_optimalTableLog`. Testing only at 11 would leave
/// every other limit untested, and the fixture covers 8 through 12.
#[cfg(test)]
mod set_max_height_against_the_reference {
    use super::{build_tree, set_max_height, sort_symbols, Node};
    use alloc::vec;
    use alloc::vec::Vec;

    /// The reference's `nbBits` per symbol for these counts and this limit.
    ///
    /// Mirrors the body of `build_from_counts` up to the weight translation; that translation is
    /// what the frame needs, but the tree is what this test is about.
    fn nb_bits_per_symbol(counts: &[usize], max_nb_bits: u32) -> Vec<usize> {
        let mut nodes = vec![Node::default(); 2 * 256 + 2];
        sort_symbols(&mut nodes, counts);
        let last_non_null = build_tree(&mut nodes, (counts.len() - 1) as u32);
        set_max_height(&mut nodes, last_non_null, max_nb_bits);
        let mut per_symbol = vec![0usize; counts.len()];
        for n in 0..=last_non_null {
            per_symbol[nodes[n + 1].byte as usize] = nodes[n + 1].nb_bits as usize;
        }
        per_symbol
    }

    fn parse_numbers(field: &str) -> Vec<usize> {
        field
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<usize>().expect("fixture number"))
            .collect()
    }

    #[test]
    fn every_vector_matches_the_reference_exactly() {
        let fixture = include_str!("../../tests/fixtures/huff_setmaxheight.tsv");
        let mut checked = 0;
        let mut clamped = 0;

        for (index, line) in fixture.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split('|').collect();
            assert_eq!(5, fields.len(), "line {}: five fields expected", index + 1);
            let kind = fields[0];
            let max_symbol_value: usize = fields[1].parse().expect("maxSymbolValue");
            let max_nb_bits: u32 = fields[2].parse().expect("maxNbBits");
            let counts = parse_numbers(fields[3]);
            let expected = parse_numbers(fields[4]);
            assert_eq!(
                max_symbol_value + 1,
                counts.len(),
                "line {}: counts",
                index + 1
            );
            assert_eq!(
                max_symbol_value + 1,
                expected.len(),
                "line {}: nbBits",
                index + 1
            );

            let actual = nb_bits_per_symbol(&counts, max_nb_bits);
            for symbol in 0..=max_symbol_value {
                assert_eq!(
                    expected[symbol],
                    actual[symbol],
                    "line {} (kind {}, maxSymbolValue {}, maxNbBits {}): symbol {} has {} bits in \
                     the reference and {} here; counts {:?}",
                    index + 1,
                    kind,
                    max_symbol_value,
                    max_nb_bits,
                    symbol,
                    expected[symbol],
                    actual[symbol],
                    &counts[..counts.len().min(16)]
                );
            }
            checked += 1;
            if expected.iter().copied().max() == Some(max_nb_bits as usize) {
                clamped += 1;
            }
        }

        assert!(checked >= 200, "fixture went missing: {} vectors", checked);
        // If no vector reaches the limit, the fixture has silently stopped exercising the clamping
        // loop and the test would pass while checking the early exit over and over.
        assert!(
            clamped >= checked / 3,
            "only {} of {} vectors hit the depth limit: the fixture no longer covers the \
             clamping path this test exists for",
            clamped,
            checked
        );
    }

    /// Two mutants that survive everything else: `totalCost >>= largestBits - maxNbBits` turned
    /// into `<<=`, and the `totalCost < 0` repayment loop never entered. Both produce a tree whose
    /// depth is legal, so only an exact comparison can see them - which the test above does, and
    /// this one states the property directly so that a failure says which invariant broke.
    #[test]
    fn the_kraft_sum_is_exactly_one_after_clamping() {
        let fixture = include_str!("../../tests/fixtures/huff_setmaxheight.tsv");
        for (index, line) in fixture.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split('|').collect();
            let max_symbol_value: usize = fields[1].parse().expect("maxSymbolValue");
            let max_nb_bits: u32 = fields[2].parse().expect("maxNbBits");
            let counts = parse_numbers(fields[3]);
            let per_symbol = nb_bits_per_symbol(&counts, max_nb_bits);

            let mut kraft = 0u64;
            let mut deepest = 0usize;
            for &bits in per_symbol.iter().take(max_symbol_value + 1) {
                if bits == 0 {
                    continue;
                }
                kraft += 1u64 << (max_nb_bits - bits as u32);
                deepest = deepest.max(bits);
            }
            assert_eq!(
                1u64 << max_nb_bits,
                kraft,
                "line {}: ranks sum to {} but must be 2^{} for a valid canonical tree",
                index + 1,
                kraft,
                max_nb_bits
            );
            assert!(
                deepest <= max_nb_bits as usize,
                "line {}: depth {} exceeds the limit {}",
                index + 1,
                deepest,
                max_nb_bits
            );
        }
    }
}
