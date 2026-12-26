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
pub(super) fn build(
    kind: Kind,
    lens: &[u16],
    requested_root: u32,
    allow_incomplete: bool,
) -> Result<Table, ()> {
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
    // `inftrees.c` refuses an incomplete set unless it is a single one-bit code - except that
    // `fixedtables()` calls it for the 30 five-bit distance codes, which leave two of the 32 slots
    // empty, and ignores the return value. So "incomplete" is a separate outcome from "invalid",
    // and only the fixed tables are allowed to keep the result.
    if left > 0 && (kind == Kind::Codes || (max != 1 && !allow_incomplete)) {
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

    let mut entries = alloc::vec![Code::default(); 1usize << root];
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
                entries.resize(index + 1, Code::default());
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
            entries.resize(index + 1, Code::default());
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
        let table = build(Kind::Lens, &fixed_lens(), 9, false).unwrap();
        assert_eq!(9, table.bits);
        // Symbol 256 (end of block) has the 7-bit code 0000000, which at index 0 is the entry.
        let entry = table.entries[0];
        assert_eq!(32 + 64, entry.op);
        assert_eq!(7, entry.bits);
    }

    #[test]
    fn an_over_subscribed_set_is_refused() {
        // Three one-bit codes cannot all exist.
        assert!(build(Kind::Codes, &[1, 1, 1], 7, false).is_err());
    }

    #[test]
    fn an_incomplete_set_is_refused_for_a_length_code() {
        // One code of length 2 leaves three of the four slots empty.
        assert!(build(Kind::Lens, &[2, 0, 0], 9, false).is_err());
    }

    #[test]
    fn a_single_one_bit_code_is_allowed_for_distances() {
        // The degenerate distance code the format allows: one symbol, one bit, the other slot
        // marked invalid so a stream using it fails at decode time.
        let table = build(Kind::Dists, &[1, 0], 6, false).unwrap();
        assert_eq!(1, table.bits);
        assert_eq!(2, table.entries.len());
        assert_eq!(Code::INVALID.op, table.entries[1].op);
    }

    #[test]
    fn no_symbols_builds_a_table_that_fails_every_decode() {
        let table = build(Kind::Dists, &[0, 0], 6, false).unwrap();
        assert_eq!(1, table.bits);
        assert_eq!(2, table.entries.len());
        assert!(table.entries.iter().all(|entry| entry.op == 64));
    }
}
