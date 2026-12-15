//! Huffman decoding tables: a transcription of zlib's `inftrees.c`.
//!
//! The structure matters because the tables decide which streams are *rejected*. zlib builds a
//! root table of `root` bits, and for codes longer than that a set of sub-tables; an entry whose
//! `op` carries `64` means "no such code" and is what turns a wrong bit pattern into
//! `invalid literal/length code` rather than into a wrong byte. Building the tables any other way
//! (a canonical-code binary search, say) decodes the same valid streams but reports different
//! errors, and the point of this port is to agree on both.
//!
//! The one liberty taken is memory: zlib allocates `ENOUGH` entries up front for both tables and
//! hands sub-tables out of that block, so a sub-table is addressed by its distance from the start.
//! Here each table owns a `Vec`, grown as sub-tables are added, and the distance is kept as the
//! same index into it. The sizes still come from the reference's constants and an overshoot is an
//! error, not a reallocation.

/// `MAXBITS`: the longest Huffman code deflate can define.
const MAXBITS: usize = 15;
/// `ENOUGH_LENS`: the table entries zlib reserves for the literal/length code.
pub(super) const ENOUGH_LENS: usize = 852;
/// `ENOUGH_DISTS`: the same for the distance code.
pub(super) const ENOUGH_DISTS: usize = 592;

/// `code`: one decoding table entry, or a pointer to a sub-table.
///
/// When `bits` and `op` are both zero and `val` is below the symbol table's base, the entry is a
/// literal; `op` holds the number of extra bits for a length or distance, `32 + 64` marks
/// end-of-block, and `64` alone marks an invalid code.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Code {
    pub op: u8,
    pub bits: u8,
    pub val: u16,
}

impl Code {
    /// The invalid-code marker, `here.op = 64` in `inftrees.c`.
    const INVALID: Self = Self {
        op: 64,
        bits: 0,
        val: 0,
    };
}

/// Which of the three codes is being built: the code-length code, the literal/length code, or the
/// distance code. `inftrees.c`'s `codetype`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Codes,
    Lens,
    Dists,
}

/// A built table and the number of bits the root table indexes with.
pub(super) struct Table {
    pub entries: alloc::vec::Vec<Code>,
    pub bits: u32,
}

/// Length codes 257..=285: the base value and the extra bits that follow it.
const LBASE: [u16; 31] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258, 0, 0,
];
const LEXT: [u8; 31] = [
    16, 16, 16, 16, 16, 16, 16, 16, 17, 17, 17, 17, 18, 18, 18, 18, 19, 19, 19, 19, 20, 20, 20, 20,
    21, 21, 21, 21, 16, 203, 77,
];
/// Distance codes 0..=29: the base value and the extra bits.
const DBASE: [u16; 32] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577, 0, 0,
];
const DEXT: [u8; 32] = [
    16, 16, 16, 16, 17, 17, 18, 18, 19, 19, 20, 20, 21, 21, 22, 22, 23, 23, 24, 24, 25, 25, 26, 26,
    27, 27, 28, 28, 29, 29, 64, 64,
];

/// `inflate_table`: build the decoding table for `lens`, with `root` as the requested root bits.
///
/// Returns the table and the root bits actually used, or `Ok(None)`-style failure as `Err(())`:
/// zlib distinguishes `-1` (invalid set) from `+1` (table space exhausted) but both become
/// `invalid ... set` at the call site, so one error is enough here - with the distinction kept in
/// the comment so nobody "improves" the sizes without checking `ENOUGH`.
pub(super) fn build(kind: Kind, lens: &[u16], requested_root: u32) -> Result<Table, ()> {
    let codes = lens.len();
    let mut count = [0u16; MAXBITS + 1];
    for &len in lens {
        // The caller guarantees 0..=MAXBITS; a length outside it would index past `count`.
        if len as usize > MAXBITS {
            return Err(());
        }
        count[len as usize] += 1;
    }

    let mut root = requested_root;
    let mut max = MAXBITS;
    while max >= 1 && count[max] == 0 {
        max -= 1;
    }
    if root > max as u32 {
        root = max as u32;
    }
    if max == 0 {
        // No symbols at all: two invalid entries, so every decode fails rather than reading past
        // the table. `inftrees.c` calls this "wait for decoding to report error".
        return Ok(Table {
            entries: alloc::vec![Code::INVALID; 2],
            bits: 1,
        });
    }
    let mut min = 1;
    while min < max && count[min] == 0 {
        min += 1;
    }
    if (root as usize) < min {
        root = min as u32;
    }

    // Over-subscribed sets are rejected always; incomplete ones are allowed only for a single
    // one-bit code, which is what the reference permits for a degenerate distance code.
    let mut left: i32 = 1;
    for &codes_of_length in count.iter().take(MAXBITS + 1).skip(1) {
        left <<= 1;
        left -= i32::from(codes_of_length);
        if left < 0 {
            return Err(());
        }
    }
    // `inftrees.c`: an incomplete set is refused unless it is a single one-bit code. The fixed
    // distance table is complete (32 five-bit codes), so this loses nothing there.
    if left > 0 && (kind == Kind::Codes || max != 1) {
        return Err(());
    }

    let mut offs = [0u16; MAXBITS + 1];
    offs[1] = 0;
    for len in 1..MAXBITS {
        offs[len + 1] = offs[len] + count[len];
    }
    let mut work = alloc::vec![0u16; codes];
    for (symbol, &len) in lens.iter().enumerate() {
        if len != 0 {
            work[offs[len as usize] as usize] = symbol as u16;
            offs[len as usize] += 1;
        }
    }

    let (base, extra, first_symbol): (&[u16], &[u8], usize) = match kind {
        // `CODES` never references `base`/`extra`; the work array stands in for both.
        Kind::Codes => (&[], &[], 20),
        Kind::Lens => (&LBASE, &LEXT, 257),
        Kind::Dists => (&DBASE, &DEXT, 0),
    };

    // Unfilled slots are invalid codes, never the default `{op: 0, val: 0}`, which the decoder
    // would read as a literal or a distance of zero.
    let mut entries = alloc::vec![Code::INVALID; 1usize << root];
    let mut huff: u32 = 0;
    let mut symbol = 0usize;
    let mut len = min as u32;
    let mut next: usize = 0;
    let mut curr = root;
    let mut drop: u32 = 0;
    let mut low: u32 = u32::MAX;
    let mut used: usize = 1usize << root;
    let mask = (used as u32) - 1;

    if used > limit(kind) {
        return Err(());
    }

    loop {
        let entry = {
            let symbol_value = usize::from(work[symbol]);
            let bits = (len - drop) as u8;
            if symbol_value + 1 < first_symbol {
                Code {
                    op: 0,
                    bits,
                    val: work[symbol],
                }
            } else if symbol_value >= first_symbol {
                let index = symbol_value - first_symbol;
                Code {
                    op: extra[index],
                    bits,
                    val: base[index],
                }
            } else {
                // `32 + 64`: end of block, with no value.
                Code {
                    op: 32 + 64,
                    bits,
                    val: 0,
                }
            }
        };

        // Replicate the entry over every index whose low `len` bits are this code.
        let incr = 1u32 << (len - drop);
        let mut fill = 1u32 << curr;
        let table_size = fill;
        loop {
            fill -= incr;
            let index = next + ((huff >> drop) + fill) as usize;
            if index >= entries.len() {
                entries.resize(index + 1, Code::INVALID);
            }
            entries[index] = entry;
            if fill == 0 {
                break;
            }
        }

        // The next canonical code, incremented backwards because deflate stores its bits reversed.
        let mut incr = 1u32 << (len - 1);
        while huff & incr != 0 {
            incr >>= 1;
        }
        if incr != 0 {
            huff &= incr - 1;
            huff += incr;
        } else {
            huff = 0;
        }

        symbol += 1;
        count[len as usize] -= 1;
        if count[len as usize] == 0 {
            if len as usize == max {
                break;
            }
            len = u32::from(lens[usize::from(work[symbol])]);
        }

        // Start a sub-table when the code is longer than the root table and the root index changes.
        if len > root && (huff & mask) != low {
            if drop == 0 {
                drop = root;
            }
            next += table_size as usize;
            curr = len - drop;
            let mut left: i32 = 1 << curr;
            while curr + drop < max as u32 {
                left -= i32::from(count[(curr + drop) as usize]);
                if left <= 0 {
                    break;
                }
                curr += 1;
                left <<= 1;
            }
            used += 1usize << curr;
            if used > limit(kind) {
                // The reference returns `+1` here, meaning its `ENOUGH` no longer matches the root
                // bits in `inftrees.h`. That is a programming error, not a property of the input,
                // so it stays an error rather than being papered over with a bigger table.
                return Err(());
            }
            let sub_table_size = 1usize << curr;
            if next + sub_table_size > entries.len() {
                entries.resize(next + sub_table_size, Code::default());
            }
            low = huff & mask;
            entries[low as usize] = Code {
                op: curr as u8,
                bits: root as u8,
                val: next as u16,
            };
        }
    }

    // An incomplete code leaves exactly one unused index, which has to be marked invalid.
    if huff != 0 {
        let index = next + huff as usize;
        if index >= entries.len() {
            entries.resize(index + 1, Code::INVALID);
        }
        entries[index] = Code {
            op: 64,
            bits: (len - drop) as u8,
            val: 0,
        };
    }

    Ok(Table {
        entries,
        bits: root,
    })
}

/// `ENOUGH_LENS` / `ENOUGH_DISTS`, the entry budget zlib reserves per code type.
fn limit(kind: Kind) -> usize {
    match kind {
        Kind::Dists => ENOUGH_DISTS,
        // `CODES` shares the literal/length budget; its own table is far smaller.
        Kind::Codes | Kind::Lens => ENOUGH_LENS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(op: u8, bits: u8, val: u16) -> Code {
        Code { op, bits, val }
    }

    /// Runs `build` under a watchdog. Several mutations of the table builder turn one of its
    /// loops into an endless one; without the thread the suite would hang until `cargo-mutants`
    /// timed it out, which is a timeout verdict instead of a caught mutant. A panic in the
    /// worker also surfaces as a failed test rather than as a disconnected channel.
    fn build_guarded(kind: Kind, lens: &[u16], requested_root: u32) -> Result<Table, ()> {
        let lens: alloc::vec::Vec<u16> = lens.iter().copied().collect();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(build(kind, &lens, requested_root));
        });
        match receiver.recv_timeout(std::time::Duration::from_secs(2)) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("build did not finish within 2 s")
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("build panicked in its worker thread")
            }
        }
    }

    fn assert_table(kind: Kind, lens: &[u16], requested_root: u32, bits: u32, entries: &[Code]) {
        let table = build_guarded(kind, lens, requested_root).expect("table must build");
        assert_eq!(bits, table.bits, "root bits");
        assert_eq!(entries, table.entries.as_slice(), "table entries");
    }

    /// The fixed literal/length code from RFC 1951: 288 lengths, 8/9/7/8 bits in four runs.
    fn fixed_lens() -> alloc::vec::Vec<u16> {
        let mut lens = alloc::vec![8u16; 288];
        for len in lens.iter_mut().take(256).skip(144) {
            *len = 9;
        }
        for len in lens.iter_mut().take(280).skip(256) {
            *len = 7;
        }
        lens
    }

    #[test]
    fn the_fixed_tables_build_and_decode_known_symbols() {
        let table = build_guarded(Kind::Lens, &fixed_lens(), 9).expect("fixed lengths build");
        assert_eq!(9, table.bits);
        assert_eq!(512, table.entries.len());
        // Symbol 256 (end of block) has the 7-bit code 0000000, which at index 0 is the entry.
        assert_eq!(code(32 + 64, 7, 0), table.entries[0]);
    }

    /// No symbols build two invalid entries whatever the kind, and a single one-bit code is the
    /// one incomplete set the format permits (a degenerate distance code): its unused slot is
    /// invalid, while zero-length symbols before and after it are skipped without renumbering.
    #[test]
    fn empty_and_single_symbol_tables_are_exact() {
        for kind in [Kind::Codes, Kind::Lens, Kind::Dists] {
            assert_table(kind, &[], 7, 1, &[Code::INVALID, Code::INVALID]);
            assert_table(kind, &[0, 0, 0], 9, 1, &[Code::INVALID, Code::INVALID]);
        }
        assert_table(
            Kind::Dists,
            &[1, 0],
            6,
            1,
            &[code(16, 1, 1), code(64, 1, 0)],
        );
        assert_table(
            Kind::Lens,
            &[0, 1, 0],
            9,
            1,
            &[code(0, 1, 1), code(64, 1, 0)],
        );
    }

    /// `root` is clamped down to the longest code present and raised to the shortest one, so the
    /// returned root bits always name a table that can hold every code.
    #[test]
    fn root_is_clamped_to_the_max_and_raised_to_the_min() {
        assert_table(Kind::Codes, &[1, 1], 6, 1, &[code(0, 1, 0), code(0, 1, 1)]);
        assert_table(Kind::Codes, &[1, 1], 0, 1, &[code(0, 1, 0), code(0, 1, 1)]);
        assert_table(
            Kind::Codes,
            &[2, 2, 2, 2],
            1,
            2,
            &[code(0, 2, 0), code(0, 2, 2), code(0, 2, 1), code(0, 2, 3)],
        );
    }

    /// Zero-length entries are absent symbols: they take no code and do not shift the symbol
    /// indices stored in the table.
    #[test]
    fn zero_length_symbols_are_skipped_without_renumbering() {
        assert_table(
            Kind::Lens,
            &[0, 2, 0, 2, 1, 0],
            2,
            2,
            &[code(0, 1, 4), code(0, 2, 1), code(0, 1, 4), code(0, 2, 3)],
        );
    }

    /// A complete code may use the full 15-bit length. The comb tree `[1, 2, ..., 14, 15, 15]`
    /// is the smallest complete set that reaches that depth, and it builds one nested table whose
    /// entries point at the sub-table for the two 15-bit symbols.
    #[test]
    fn full_tree_with_maximum_length_fifteen_builds() {
        let lens = [1u16, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 15];
        let table = build_guarded(Kind::Lens, &lens, 8).expect("15-bit tree must build");
        assert_eq!(8, table.bits);
        assert_eq!(384, table.entries.len());
        assert_eq!(code(0, 1, 0), table.entries[0]);
        assert_eq!(code(0, 2, 1), table.entries[1]);
        // Root entry 255 points at the sub-table of seven extra bits starting at entry 256.
        assert_eq!(code(7, 8, 256), table.entries[255]);
        assert_eq!(code(0, 7, 15), table.entries[383]);
        // With root 15 the root table alone would need 32768 entries, over `ENOUGH_LENS` (852).
        assert!(build_guarded(Kind::Lens, &lens, 15).is_err());
    }

    /// Over-subscribed sets and incomplete sets other than a lone one-bit code are refused. The
    /// incomplete check applies to all three code kinds and to a distance code with a longer
    /// minimum length.
    #[test]
    fn invalid_and_incomplete_sets_are_refused() {
        assert!(build_guarded(Kind::Codes, &[1, 1, 1], 7).is_err());
        assert!(build_guarded(Kind::Dists, &[1, 1, 1], 6).is_err());
        assert!(build_guarded(Kind::Codes, &[2, 2], 7).is_err());
        assert!(build_guarded(Kind::Dists, &[2, 2], 6).is_err());
        assert!(build_guarded(Kind::Lens, &[2, 0, 0], 9).is_err());
        assert!(build_guarded(Kind::Codes, &[1, 0], 7).is_err());
        assert!(build_guarded(Kind::Lens, &[16], 9).is_err());
    }

    /// A code longer than the root table makes a sub-table of `len - drop` bits. The length-2
    /// codes in the second half of the root slot are one bit, not `2 / 1 = 2` bits.
    #[test]
    fn a_subtable_is_sized_by_the_code_length_minus_drop() {
        assert_table(
            Kind::Codes,
            &[1, 2, 2],
            1,
            1,
            &[code(0, 1, 0), code(1, 1, 2), code(0, 1, 1), code(0, 1, 2)],
        );
    }

    /// Growing a sub-table subtracts the codes still left at the longer length. With counts
    /// `[1, 3, 3, 3, 4, 4]` the length-3 codes leave a non-zero remainder that must be doubled
    /// before the length-4 codes: twelve entries instead of ten if the subtraction is an addition.
    #[test]
    fn subtable_growth_subtracts_the_remaining_count() {
        assert_table(
            Kind::Codes,
            &[3, 1, 4, 3, 4, 3],
            2,
            2,
            &[
                code(0, 1, 1),
                code(1, 2, 4),
                code(0, 1, 1),
                code(2, 2, 6),
                code(0, 1, 0),
                code(0, 1, 3),
                code(0, 1, 5),
                code(0, 2, 2),
                code(0, 1, 5),
                code(0, 2, 4),
            ],
        );
    }

    /// The literal/length table budget is 852 entries. The comb tree reaching 11 bits with root
    /// 1 needs a 1024-entry sub-table (`used = 2 + 1024 = 1026`) and is refused.
    #[test]
    fn a_table_over_enough_lens_is_refused() {
        let lens = [1u16, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 11];
        assert!(build_guarded(Kind::Lens, &lens, 1).is_err());
    }

    /// The distance budget is 592 entries, and a table that lands exactly on it is accepted:
    /// the constant is a budget, not an exclusive bound. Any `used > limit` turned into `>=`
    /// refuses this valid set.
    #[test]
    fn the_exact_distance_budget_is_accepted() {
        let lens = [
            1u16, 2, 3, 5, 7, 7, 7, 7, 7, 7, 7, 7, 7, 8, 9, 9, 9, 9, 9, 9, 9, 9, 9, 10, 12, 12, 12,
            13, 14, 15, 15,
        ];
        let table = build_guarded(Kind::Dists, &lens, 6).expect("exactly ENOUGH_DISTS entries");
        assert_eq!(6, table.bits);
        assert_eq!(ENOUGH_DISTS, table.entries.len());
        assert_eq!(code(16, 1, 1), table.entries[0]);
        // A non-leaf root entry is the sub-table pointer `{op: 3, bits: 6, val: 72}`.
        assert_eq!(code(3, 6, 72), table.entries[31]);
        assert_eq!(code(64, 9, 0), table.entries[591]);
    }

    /// A sub-table pre-resize must allocate `next + sub_table_size` entries, not their product.
    /// Root 1 with a 3-bit sub-table needs entries 2 through 5 (six total); the product gives
    /// eight and leaves two default entries that decode as a literal zero.
    #[test]
    fn a_subtable_is_sized_from_next_plus_its_size() {
        assert_table(
            Kind::Codes,
            &[1, 2, 3, 3],
            1,
            1,
            &[
                code(0, 1, 0),
                code(2, 1, 2),
                code(0, 1, 1),
                code(0, 2, 2),
                code(0, 1, 1),
                code(0, 2, 3),
            ],
        );
    }

    /// The literal/length symbols have three decoding classes: literals (`val < 257`),
    /// end-of-block (`256`, `op = 32 + 64`), and the base+extra length codes from 257 on. A sparse
    /// 258-symbol code set with one literal, EOB, and symbol 257 keeps the table tiny while
    /// pinning all three branches and the base/extra arrays at index 0.
    #[test]
    fn literal_eob_and_length_entries_map_exactly() {
        let mut lens = alloc::vec![0u16; 258];
        lens[0] = 1;
        lens[256] = 2;
        lens[257] = 2;
        assert_table(
            Kind::Lens,
            &lens,
            1,
            1,
            &[
                code(0, 1, 0),
                code(1, 1, 2),
                code(32 + 64, 1, 0),
                code(16, 1, 3),
            ],
        );
    }

    /// The fixed distance table: 32 five-bit codes; symbols 0..=29 carry `DBASE`/`DEXT`, and
    /// symbols 30 and 31 (`DEXT` entry 64) decode as invalid distances rather than distance zero.
    #[test]
    fn fixed_distance_entries_map_exactly() {
        let lens = [5u16; 32];
        let table = build_guarded(Kind::Dists, &lens, 5).expect("fixed distance table builds");
        assert_eq!(5, table.bits);
        assert_eq!(32, table.entries.len());
        assert_eq!(code(16, 5, 1), table.entries[0]);
        assert_eq!(code(23, 5, 257), table.entries[1]);
        assert_eq!(code(17, 5, 5), table.entries[4]);
        assert_eq!(code(25, 5, 1025), table.entries[5]);
        assert_eq!(code(26, 5, 3073), table.entries[29]);
        assert_eq!(code(22, 5, 193), table.entries[30]);
        assert_eq!(code(64, 5, 0), table.entries[31]);
    }

    /// A sub-table whose next length is not covered by the codes left at the current level must
    /// still advance its length instead of looping on the same level. The distribution
    /// `[1, 3, 3, 3, 4, 4]` is accepted with ten entries.
    #[test]
    fn a_subtable_advances_through_gaps_between_code_lengths() {
        assert_table(
            Kind::Codes,
            &[1, 3, 3, 3, 4, 4],
            1,
            1,
            &[
                code(0, 1, 0),
                code(3, 1, 2),
                code(0, 2, 1),
                code(0, 2, 3),
                code(0, 2, 2),
                code(0, 3, 4),
                code(0, 2, 1),
                code(0, 2, 3),
                code(0, 2, 2),
                code(0, 3, 5),
            ],
        );
    }
}
