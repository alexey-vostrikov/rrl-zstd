//! zlib's deflate, ported so `--format=gzip` writes the reference's bytes.
//!
//! The reference does not have its own gzip encoder: `programs/fileio.c:FIO_compressGzFrame` links
//! the system zlib and calls `deflateInit2(level, Z_DEFLATED, 15 + 16, 8, Z_DEFAULT_STRATEGY)`,
//! feeding 128 KiB chunks with `Z_NO_FLUSH` and finishing with `Z_FINISH`. Measured, zlib 1.3.1
//! produces those frames byte for byte, so the port target is that version's `deflate.c` and
//! `trees.c` - not "a good deflate".
//!
//! Everything below follows the reference line by line, including the things that look arbitrary
//! but decide the output: the hash is a running value updated with one byte per position, matches
//! of length three are dropped beyond 4096 bytes (`TOO_FAR`), the lazy loop keeps at most
//! `max_lazy` unemitted length, and a block is only closed when the symbol buffer fills at
//! `lit_bufsize - 1` entries or the input ends.
//!
//! One structural difference: the reference streams through a fixed window and copies output into
//! a caller's buffer, while this port takes the whole input and returns the whole output. The
//! window arithmetic, the slide points and the block boundaries are unchanged, so the bytes are
//! the same - which is what the tests in `tests/gzip.rs` check against frames the reference wrote.

mod tables;

use alloc::vec;
use alloc::vec::Vec;

use tables::{
    BASE_DIST, BASE_LENGTH, DIST_CODE, LENGTH_CODE, STATIC_DTREE_CODE, STATIC_DTREE_LEN,
    STATIC_LTREE_CODE, STATIC_LTREE_LEN,
};

/// zlib's own constants, `deflate.h` and `trees.c`.
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const MIN_LOOKAHEAD: usize = MAX_MATCH + MIN_MATCH + 1;
const W_BITS: usize = 15;
const W_SIZE: usize = 1 << W_BITS;
const W_MASK: usize = W_SIZE - 1;
/// `memLevel` is 8, so `hash_bits = memLevel + 7`.
const HASH_BITS: usize = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
const HASH_MASK: usize = HASH_SIZE - 1;
const HASH_SHIFT: usize = HASH_BITS.div_ceil(MIN_MATCH);
const WIN_SIZE: usize = 2 * W_SIZE;
const MAX_DIST: usize = W_SIZE - MIN_LOOKAHEAD;
const LIT_BUFSIZE: usize = 1 << 14;
const SYM_END: usize = (LIT_BUFSIZE - 1) * 3;
const WIN_INIT: usize = MAX_MATCH;
const NIL: usize = 0;
/// `TOO_FAR` from `deflate.c`: length-three matches beyond this distance are discarded.
const TOO_FAR: usize = 4096;

const LITERALS: usize = 256;
const LENGTH_CODES: usize = 29;
const L_CODES: usize = LITERALS + 1 + LENGTH_CODES;
const D_CODES: usize = 30;
const BL_CODES: usize = 19;
const HEAP_SIZE: usize = 2 * L_CODES + 1;
const MAX_BITS: usize = 15;
const MAX_BL_BITS: usize = 7;
const END_BLOCK: usize = 256;
const REP_3_6: usize = 16;
const REPZ_3_10: usize = 17;
const REPZ_11_138: usize = 18;

const STORED_BLOCK: u32 = 0;
const STATIC_TREES: u32 = 1;
const DYN_TREES: u32 = 2;

const EXTRA_LBITS: [u8; LENGTH_CODES] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const EXTRA_DBITS: [u8; D_CODES] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const EXTRA_BLBITS: [u8; BL_CODES] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 3, 7];
const BL_ORDER: [usize; BL_CODES] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// One entry of a Huffman tree, zlib's `ct_data`.
#[derive(Clone, Copy, Default)]
struct Ct {
    freq: u16,
    code: u16,
    dad: u16,
    len: u16,
}

/// A row of `configuration_table`: `good_length`, `max_lazy`, `nice_length`, `max_chain`, and
/// whether the row runs the lazy loop (`deflate_slow`) or the eager one (`deflate_fast`).
struct Config {
    good: usize,
    lazy: usize,
    nice: usize,
    chain: usize,
    slow: bool,
}

const CONFIG: [Config; 10] = [
    Config {
        good: 0,
        lazy: 0,
        nice: 0,
        chain: 0,
        slow: false,
    },
    Config {
        good: 4,
        lazy: 4,
        nice: 8,
        chain: 4,
        slow: false,
    },
    Config {
        good: 4,
        lazy: 5,
        nice: 16,
        chain: 8,
        slow: false,
    },
    Config {
        good: 4,
        lazy: 6,
        nice: 32,
        chain: 32,
        slow: false,
    },
    Config {
        good: 4,
        lazy: 4,
        nice: 16,
        chain: 16,
        slow: true,
    },
    Config {
        good: 8,
        lazy: 16,
        nice: 32,
        chain: 32,
        slow: true,
    },
    Config {
        good: 8,
        lazy: 16,
        nice: 128,
        chain: 128,
        slow: true,
    },
    Config {
        good: 8,
        lazy: 32,
        nice: 128,
        chain: 256,
        slow: true,
    },
    Config {
        good: 32,
        lazy: 128,
        nice: 258,
        chain: 1024,
        slow: true,
    },
    Config {
        good: 32,
        lazy: 258,
        nice: 258,
        chain: 4096,
        slow: true,
    },
];

/// The three trees and their heap, kept together so the borrow checker allows building one tree
/// while another is only read.
struct Build {
    heap: [usize; HEAP_SIZE],
    heap_len: usize,
    heap_max: usize,
    depth: [u8; HEAP_SIZE],
    bl_count: [u16; MAX_BITS + 1],
    opt_len: u64,
    static_len: u64,
}

impl Default for Build {
    fn default() -> Self {
        Self {
            heap: [0; HEAP_SIZE],
            heap_len: 0,
            heap_max: 0,
            depth: [0; HEAP_SIZE],
            bl_count: [0; MAX_BITS + 1],
            opt_len: 0,
            static_len: 0,
        }
    }
}

fn smaller(tree: &[Ct], n: usize, m: usize, depth: &[u8; HEAP_SIZE]) -> bool {
    tree[n].freq < tree[m].freq || (tree[n].freq == tree[m].freq && depth[n] <= depth[m])
}

fn pqdownheap(tree: &[Ct], build: &mut Build, k: usize) {
    let mut k = k;
    let v = build.heap[k];
    let mut j = k << 1;
    while j <= build.heap_len {
        if j < build.heap_len && smaller(tree, build.heap[j + 1], build.heap[j], &build.depth) {
            j += 1;
        }
        if smaller(tree, v, build.heap[j], &build.depth) {
            break;
        }
        build.heap[k] = build.heap[j];
        k = j;
        j <<= 1;
    }
    build.heap[k] = v;
}

/// `gen_bitlen`: optimal lengths, with the overflow redistribution the reference does for the bit
/// length tree (it happens on real inputs, so it cannot be skipped).
fn gen_bitlen(
    tree: &mut [Ct],
    stree_len: Option<&[u8]>,
    extra: &[u8],
    extra_base: usize,
    max_length: usize,
    max_code: usize,
    build: &mut Build,
) {
    build.bl_count = [0; MAX_BITS + 1];

    let root = build.heap[build.heap_max];
    tree[root].len = 0;

    let mut overflow: i32 = 0;
    let mut h = build.heap_max;
    while h + 1 < HEAP_SIZE {
        h += 1;
        let n = build.heap[h];
        let dad = usize::from(tree[n].dad);
        let mut bits = usize::from(tree[dad].len) + 1;
        if bits > max_length {
            bits = max_length;
            overflow += 1;
        }
        tree[n].len = bits as u16;

        // Only leaves count: `n <= max_code`.
        if n > max_code {
            continue;
        }
        build.bl_count[bits] += 1;
        let mut xbits = 0usize;
        if n >= extra_base {
            xbits = usize::from(extra[n - extra_base]);
        }
        // `ulg` arithmetic: the totals are allowed to wrap (see the forced-two-codes path, which
        // subtracts from zero on an empty block), so every update is wrapping to match.
        let f = u64::from(tree[n].freq);
        build.opt_len = build.opt_len.wrapping_add(f * (bits + xbits) as u64);
        if let Some(stree) = stree_len {
            build.static_len = build
                .static_len
                .wrapping_add(f * (usize::from(stree[n]) + xbits) as u64);
        }
    }
    if overflow == 0 {
        return;
    }

    while overflow > 0 {
        let mut bits = max_length - 1;
        while build.bl_count[bits] == 0 {
            bits -= 1;
        }
        build.bl_count[bits] -= 1;
        build.bl_count[bits + 1] += 2;
        build.bl_count[max_length] -= 1;
        overflow -= 2;
    }

    // `for (bits = max_length; bits != 0; bits--) { n = bl_count[bits]; while (n != 0) {
    //     m = heap[--h]; ...` with `h` left at HEAP_SIZE by the loop above: the heap is walked
    // downwards from the end, which is where the least frequent leaves were pushed.
    let mut cursor = HEAP_SIZE;
    let mut bits = max_length;
    while bits != 0 {
        let mut n = build.bl_count[bits];
        while n != 0 {
            cursor -= 1;
            let m = build.heap[cursor];
            if m > max_code {
                continue;
            }
            if usize::from(tree[m].len) != bits {
                let delta = bits as i64 - i64::from(tree[m].len);
                let weight = delta.unsigned_abs() * u64::from(tree[m].freq);
                build.opt_len = if delta > 0 {
                    build.opt_len.wrapping_add(weight)
                } else {
                    build.opt_len.wrapping_sub(weight)
                };
                tree[m].len = bits as u16;
            }
            n -= 1;
        }
        bits -= 1;
    }
}

fn bi_reverse(mut code: u32, mut len: i32) -> u32 {
    let mut res = 0u32;
    loop {
        res |= code & 1;
        code >>= 1;
        res <<= 1;
        len -= 1;
        if len <= 0 {
            break;
        }
    }
    res >> 1
}

fn gen_codes(tree: &mut [Ct], max_code: usize, build: &mut Build) {
    let mut next_code = [0u32; MAX_BITS + 1];
    let mut code = 0u32;
    for (bits, slot) in next_code.iter_mut().enumerate().skip(1) {
        code = (code + u32::from(build.bl_count[bits - 1])) << 1;
        *slot = code;
    }
    for entry in tree.iter_mut().take(max_code + 1) {
        let len = entry.len;
        if len == 0 {
            continue;
        }
        let len = usize::from(len);
        entry.code = bi_reverse(next_code[len], len as i32) as u16;
        next_code[len] += 1;
    }
}

/// `build_tree`, returning the largest code with non-zero frequency.
fn build_tree(
    tree: &mut [Ct],
    stree_len: Option<&[u8]>,
    extra: &[u8],
    extra_base: usize,
    elems: usize,
    max_length: usize,
    build: &mut Build,
) -> usize {
    build.heap_len = 0;
    build.heap_max = HEAP_SIZE;
    let mut max_code: i64 = -1;

    for (n, entry) in tree.iter_mut().enumerate().take(elems) {
        if entry.freq != 0 {
            build.heap_len += 1;
            build.heap[build.heap_len] = n;
            max_code = n as i64;
            build.depth[n] = 0;
        } else {
            entry.len = 0;
        }
    }

    // The format needs at least two codes of non-zero frequency, whatever the input.
    while build.heap_len < 2 {
        let node = if max_code < 2 {
            max_code += 1;
            max_code as usize
        } else {
            0
        };
        build.heap_len += 1;
        build.heap[build.heap_len] = node;
        tree[node].freq = 1;
        build.depth[node] = 0;
        // zlib keeps these as `ulg` and subtracts unconditionally, so on an empty block the
        // running total wraps before the real lengths are added. Wrapping here reproduces that,
        // and it matters: the wrapped value is what the stored/static/dynamic comparison sees.
        build.opt_len = build.opt_len.wrapping_sub(1);
        if let Some(stree) = stree_len {
            build.static_len = build.static_len.wrapping_sub(u64::from(stree[node]));
        }
    }
    let max_code = max_code as usize;

    let mut n = build.heap_len / 2;
    while n >= 1 {
        pqdownheap(tree, build, n);
        n -= 1;
    }

    let mut node = elems;
    loop {
        let top = build.heap[1];
        build.heap[1] = build.heap[build.heap_len];
        build.heap_len -= 1;
        pqdownheap(tree, build, 1);
        let n0 = top;
        let m = build.heap[1];

        build.heap_max -= 1;
        build.heap[build.heap_max] = n0;
        build.heap_max -= 1;
        build.heap[build.heap_max] = m;

        tree[node].freq = tree[n0].freq + tree[m].freq;
        build.depth[node] = (if build.depth[n0] >= build.depth[m] {
            build.depth[n0]
        } else {
            build.depth[m]
        }) + 1;
        tree[n0].dad = node as u16;
        tree[m].dad = node as u16;

        build.heap[1] = node;
        node += 1;
        pqdownheap(tree, build, 1);

        if build.heap_len < 2 {
            break;
        }
    }
    build.heap_max -= 1;
    build.heap[build.heap_max] = build.heap[1];

    gen_bitlen(
        tree, stree_len, extra, extra_base, max_length, max_code, build,
    );
    gen_codes(tree, max_code, build);
    max_code
}

/// `scan_tree`: frequencies of the bit-length codes for one tree.
fn scan_tree(tree: &mut [Ct], max_code: usize, bl_tree: &mut [Ct]) {
    let mut prevlen: i32 = -1;
    let mut nextlen = tree[0].len as i32;
    let mut count = 0i32;
    let mut max_count = 7i32;
    let mut min_count = 4i32;
    if nextlen == 0 {
        max_count = 138;
        min_count = 3;
    }
    tree[max_code + 1].len = 0xffff;

    for n in 0..=max_code {
        let curlen = nextlen;
        nextlen = tree[n + 1].len as i32;
        count += 1;
        if count < max_count && curlen == nextlen {
            continue;
        } else if count < min_count {
            bl_tree[curlen as usize].freq += count as u16;
        } else if curlen != 0 {
            if curlen != prevlen {
                bl_tree[curlen as usize].freq += 1;
            }
            bl_tree[REP_3_6].freq += 1;
        } else if count <= 10 {
            bl_tree[REPZ_3_10].freq += 1;
        } else {
            bl_tree[REPZ_11_138].freq += 1;
        }
        count = 0;
        prevlen = curlen;
        if nextlen == 0 {
            max_count = 138;
            min_count = 3;
        } else if curlen == nextlen {
            max_count = 6;
            min_count = 3;
        } else {
            max_count = 7;
            min_count = 4;
        }
    }
}

pub struct Deflater {
    window: Vec<u8>,
    prev: Vec<u16>,
    head: Vec<u16>,
    high_water: usize,
    ins_h: u32,
    strstart: usize,
    block_start: i64,
    lookahead: usize,
    insert: usize,
    match_start: usize,
    match_length: usize,
    prev_length: usize,
    prev_match: usize,
    match_available: bool,

    level: i32,
    config: usize,
    max_lazy: usize,
    good_match: usize,
    nice_match: usize,
    max_chain: usize,

    /// The whole input, and how much of it has been copied into the window. zlib pulls through
    /// `read_buf`; the arithmetic in `fill_window` is the same either way.
    input: Vec<u8>,
    in_pos: usize,

    l_max_code: usize,
    d_max_code: usize,
    bl_max_code: usize,

    // `dyn_ltree[HEAP_SIZE]`, `dyn_dtree[2*D_CODES+1]`, `bl_tree[2*BL_CODES+1]`: the arrays hold
    // the internal nodes as well as the leaves, and `build_tree` writes them.
    ltree: [Ct; HEAP_SIZE],
    dtree: [Ct; 2 * D_CODES + 1],
    bl_tree: [Ct; 2 * BL_CODES + 1],
    build: Build,
    sym_buf: Vec<u8>,
    sym_next: usize,

    bi_buf: u32,
    bi_valid: i32,
    out: Vec<u8>,
}

impl Deflater {
    /// A fresh compressor for `level`. Level 0 is zlib's `deflate_stored`, which copies the input
    /// and is not needed by `--format=gzip` (the CLI clamps to 1..=9), so it is refused by name
    /// rather than silently coded differently.
    pub fn new(level: i32) -> Result<Self, &'static str> {
        if !(1..=9).contains(&level) {
            return Err("gzip: level must be 1..=9 (level 0 is a stored copy, not implemented)");
        }
        let index = level as usize;
        let cfg = &CONFIG[index];
        Ok(Self {
            window: vec![0u8; WIN_SIZE],
            prev: vec![0u16; W_SIZE],
            head: vec![0u16; HASH_SIZE],
            high_water: 0,
            ins_h: 0,
            strstart: 0,
            block_start: 0,
            lookahead: 0,
            insert: 0,
            match_start: 0,
            match_length: MIN_MATCH - 1,
            prev_length: MIN_MATCH - 1,
            prev_match: 0,
            match_available: false,
            level,
            config: index,
            max_lazy: cfg.lazy,
            good_match: cfg.good,
            nice_match: cfg.nice,
            max_chain: cfg.chain,
            input: Vec::new(),
            in_pos: 0,
            l_max_code: 0,
            d_max_code: 0,
            bl_max_code: 0,
            ltree: [Ct::default(); HEAP_SIZE],
            dtree: [Ct::default(); 2 * D_CODES + 1],
            bl_tree: [Ct::default(); 2 * BL_CODES + 1],
            build: Build {
                heap_max: HEAP_SIZE,
                ..Build::default()
            },
            sym_buf: vec![0u8; LIT_BUFSIZE * 3],
            sym_next: 0,
            bi_buf: 0,
            bi_valid: 0,
            out: Vec::new(),
        })
    }

    /// Compress `data` to a raw deflate stream.
    pub fn compress(mut self, data: &[u8]) -> Vec<u8> {
        self.init_block();
        self.input = data.to_vec();
        if CONFIG[self.config].slow {
            self.deflate_slow();
        } else {
            self.deflate_fast();
        }
        self.out
    }

    // -- bit output, `trees.c` -------------------------------------------------------------

    fn put_byte(&mut self, byte: u8) {
        self.out.push(byte);
    }

    fn put_short(&mut self, value: u16) {
        self.out.push((value & 0xff) as u8);
        self.out.push((value >> 8) as u8);
    }

    /// `send_bits`: 16-bit little-endian bit buffer, flushed a word at a time.
    fn send_bits(&mut self, value: u32, length: i32) {
        if self.bi_valid > 16 - length {
            self.bi_buf |= value << self.bi_valid as u32;
            let word = self.bi_buf as u16;
            self.put_short(word);
            self.bi_buf = value >> (16 - self.bi_valid) as u32;
            self.bi_valid += length - 16;
        } else {
            self.bi_buf |= value << self.bi_valid as u32;
            self.bi_valid += length;
        }
        self.bi_buf &= 0xffff;
    }

    fn send_code(&mut self, code: u16, len: u16) {
        self.send_bits(u32::from(code), i32::from(len));
    }

    fn bi_windup(&mut self) {
        if self.bi_valid > 8 {
            let word = self.bi_buf as u16;
            self.put_short(word);
        } else if self.bi_valid > 0 {
            let byte = self.bi_buf as u8;
            self.put_byte(byte);
        }
        self.bi_buf = 0;
        self.bi_valid = 0;
    }

    // -- the block buffer, `trees.c` -------------------------------------------------------

    fn init_block(&mut self) {
        for entry in &mut self.ltree {
            entry.freq = 0;
        }
        for entry in &mut self.dtree {
            entry.freq = 0;
        }
        for entry in &mut self.bl_tree {
            entry.freq = 0;
        }
        self.ltree[END_BLOCK].freq = 1;
        self.build.opt_len = 0;
        self.build.static_len = 0;
        self.sym_next = 0;
    }

    /// `_tr_tally`. Returns true when the symbol buffer is full and the block must be flushed.
    fn tally(&mut self, dist: usize, lc: usize) -> bool {
        self.sym_buf[self.sym_next] = (dist & 0xff) as u8;
        self.sym_next += 1;
        self.sym_buf[self.sym_next] = ((dist >> 8) & 0xff) as u8;
        self.sym_next += 1;
        self.sym_buf[self.sym_next] = (lc & 0xff) as u8;
        self.sym_next += 1;

        if dist == 0 {
            self.ltree[lc].freq += 1;
        } else {
            let dist = dist - 1;
            self.ltree[LENGTH_CODE[lc] as usize + LITERALS + 1].freq += 1;
            self.dtree[d_code(dist) as usize].freq += 1;
        }
        self.sym_next == SYM_END
    }

    fn send_tree(&mut self, tree: &[Ct], max_code: usize) {
        let bl = self.bl_tree;
        let mut prevlen: i32 = -1;
        let mut nextlen = tree[0].len as i32;
        let mut count = 0i32;
        let mut max_count = 7i32;
        let mut min_count = 4i32;
        if nextlen == 0 {
            max_count = 138;
            min_count = 3;
        }

        for n in 0..=max_code {
            let curlen = nextlen;
            nextlen = tree[n + 1].len as i32;
            count += 1;
            if count < max_count && curlen == nextlen {
                continue;
            } else if count < min_count {
                while count != 0 {
                    let (code, len) = (bl[curlen as usize].code, bl[curlen as usize].len);
                    self.send_code(code, len);
                    count -= 1;
                }
            } else if curlen != 0 {
                if curlen != prevlen {
                    let (code, len) = (bl[curlen as usize].code, bl[curlen as usize].len);
                    self.send_code(code, len);
                    count -= 1;
                }
                let (code, len) = (bl[REP_3_6].code, bl[REP_3_6].len);
                self.send_code(code, len);
                self.send_bits((count - 3) as u32, 2);
            } else if count <= 10 {
                let (code, len) = (bl[REPZ_3_10].code, bl[REPZ_3_10].len);
                self.send_code(code, len);
                self.send_bits((count - 3) as u32, 3);
            } else {
                let (code, len) = (bl[REPZ_11_138].code, bl[REPZ_11_138].len);
                self.send_code(code, len);
                self.send_bits((count - 11) as u32, 7);
            }
            count = 0;
            prevlen = curlen;
            if nextlen == 0 {
                max_count = 138;
                min_count = 3;
            } else if curlen == nextlen {
                max_count = 6;
                min_count = 3;
            } else {
                max_count = 7;
                min_count = 4;
            }
        }
    }

    fn build_bl_tree(&mut self) -> usize {
        let mut ltree = self.ltree;
        let mut dtree = self.dtree;
        let lmax = self.l_max_code;
        let dmax = self.d_max_code;

        // `scan_tree` writes a 0xffff guard one past the last code, and `send_tree` later reads it
        // as "the next length is not this run's". Without the guard a trailing run of zero lengths
        // compares equal to itself and is swallowed instead of being sent, which shortens the
        // block header and makes the two streams differ.
        ltree[lmax + 1].len = 0xffff;
        dtree[dmax + 1].len = 0xffff;
        scan_tree(&mut ltree, lmax, &mut self.bl_tree);
        scan_tree(&mut dtree, dmax, &mut self.bl_tree);
        self.ltree[lmax + 1].len = 0xffff;
        self.dtree[dmax + 1].len = 0xffff;

        let _ = build_tree(
            &mut self.bl_tree,
            None,
            &EXTRA_BLBITS,
            0,
            BL_CODES,
            MAX_BL_BITS,
            &mut self.build,
        );

        let mut max_blindex = BL_CODES - 1;
        while max_blindex >= 3 {
            if self.bl_tree[BL_ORDER[max_blindex]].len != 0 {
                break;
            }
            max_blindex -= 1;
        }
        self.build.opt_len = self
            .build
            .opt_len
            .wrapping_add(3 * (max_blindex as u64 + 1) + 5 + 5 + 4);
        self.bl_max_code = max_blindex;
        max_blindex
    }

    fn send_all_trees(&mut self, lcodes: usize, dcodes: usize, blcodes: usize) {
        self.send_bits((lcodes - 257) as u32, 5);
        self.send_bits((dcodes - 1) as u32, 5);
        self.send_bits((blcodes - 4) as u32, 4);
        for &code in BL_ORDER.iter().take(blcodes) {
            let len = self.bl_tree[code].len;
            self.send_bits(u32::from(len), 3);
        }
        let ltree = self.ltree;
        self.send_tree(&ltree, lcodes - 1);
        let dtree = self.dtree;
        self.send_tree(&dtree, dcodes - 1);
    }

    fn compress_block(&mut self, fixed: bool) {
        let mut sx = 0usize;
        if self.sym_next != 0 {
            while sx < self.sym_next {
                let dist = usize::from(self.sym_buf[sx]) | (usize::from(self.sym_buf[sx + 1]) << 8);
                sx += 2;
                let lc = usize::from(self.sym_buf[sx]);
                sx += 1;

                if dist == 0 {
                    let (code, len) = self.code_of(fixed, true, lc);
                    self.send_code(code, len);
                } else {
                    let lc0 = lc;
                    let code = LENGTH_CODE[lc0] as usize;
                    let (c, l) = self.code_of(fixed, true, code + LITERALS + 1);
                    self.send_code(c, l);
                    let extra = usize::from(EXTRA_LBITS[code]);
                    if extra != 0 {
                        let value = lc0 - usize::from(BASE_LENGTH[code]);
                        self.send_bits(value as u32, extra as i32);
                    }
                    let mut dist = dist - 1;
                    let code = d_code(dist) as usize;
                    let (c, l) = self.code_of(fixed, false, code);
                    self.send_code(c, l);
                    let extra = usize::from(EXTRA_DBITS[code]);
                    if extra != 0 {
                        dist -= usize::from(BASE_DIST[code]);
                        self.send_bits(dist as u32, extra as i32);
                    }
                }
            }
        }
        let (code, len) = self.code_of(fixed, true, END_BLOCK);
        self.send_code(code, len);
    }

    fn code_of(&self, fixed: bool, literal: bool, index: usize) -> (u16, u16) {
        if fixed {
            if literal {
                (STATIC_LTREE_CODE[index], u16::from(STATIC_LTREE_LEN[index]))
            } else {
                (STATIC_DTREE_CODE[index], u16::from(STATIC_DTREE_LEN[index]))
            }
        } else if literal {
            (self.ltree[index].code, self.ltree[index].len)
        } else {
            (self.dtree[index].code, self.dtree[index].len)
        }
    }

    fn stored_block(&mut self, data: &[u8], last: bool) {
        self.send_bits((STORED_BLOCK << 1) + u32::from(last), 3);
        self.bi_windup();
        self.put_short(data.len() as u16);
        self.put_short(!(data.len() as u16));
        self.out.extend_from_slice(data);
    }

    /// `_tr_flush_block`: choose stored, static or dynamic, whichever is smallest in bytes, and
    /// write it. The comparisons, including `<=` and the `+ 3 + 7` rounding, are the reference's.
    fn flush_block(&mut self, buf: Option<&[u8]>, last: bool) {
        let stored_len = buf.map_or(0, <[u8]>::len);

        let (opt_lenb, static_lenb) = if self.level > 0 {
            let mut ltree = self.ltree;
            let lmax = build_tree(
                &mut ltree,
                Some(&STATIC_LTREE_LEN),
                &EXTRA_LBITS,
                LITERALS + 1,
                L_CODES,
                MAX_BITS,
                &mut self.build,
            );
            self.ltree = ltree;
            self.l_max_code = lmax;

            let mut dtree = self.dtree;
            let dmax = build_tree(
                &mut dtree,
                Some(&STATIC_DTREE_LEN),
                &EXTRA_DBITS,
                0,
                D_CODES,
                MAX_BITS,
                &mut self.build,
            );
            self.dtree = dtree;
            self.d_max_code = dmax;

            self.build_bl_tree();

            let opt = (self.build.opt_len + 3 + 7) >> 3;
            let stat = (self.build.static_len + 3 + 7) >> 3;
            // `if (static_lenb <= opt_lenb) opt_lenb = static_lenb;` - the reference folds the
            // choice into one variable, and then tests equality below to tell "static won".
            (opt.min(stat), stat)
        } else {
            let stored = stored_len as u64 + 5;
            (stored, stored)
        };

        // `if (stored_len + 4 <= opt_lenb && buf != NULL)`: four bytes for the two length words.
        let as_stored = buf.filter(|_| stored_len as u64 + 4 <= opt_lenb);
        if let Some(data) = as_stored {
            self.stored_block(data, last);
        } else if static_lenb == opt_lenb {
            self.send_bits((STATIC_TREES << 1) + u32::from(last), 3);
            self.compress_block(true);
        } else {
            self.send_bits((DYN_TREES << 1) + u32::from(last), 3);
            let lcodes = self.l_max_code + 1;
            let dcodes = self.d_max_code + 1;
            let blcodes = self.bl_max_code + 1;
            self.send_all_trees(lcodes, dcodes, blcodes);
            self.compress_block(false);
        }

        self.init_block();
        if last {
            self.bi_windup();
        }
    }

    // -- the window, `deflate.c` -----------------------------------------------------------

    fn slide_hash(&mut self) {
        for entry in self.head.iter_mut() {
            let m = usize::from(*entry);
            *entry = if m >= W_SIZE {
                (m - W_SIZE) as u16
            } else {
                NIL as u16
            };
        }
        for entry in self.prev.iter_mut() {
            let m = usize::from(*entry);
            *entry = if m >= W_SIZE {
                (m - W_SIZE) as u16
            } else {
                NIL as u16
            };
        }
    }

    /// `fill_window`: top up the lookahead, sliding the window down by `w_size` when it is full.
    fn fill_window(&mut self) {
        loop {
            let mut more = WIN_SIZE - self.lookahead - self.strstart;

            if self.strstart >= W_SIZE + MAX_DIST {
                // `zmemcpy(window, window + wsize, wsize - more)`: only the bytes that hold
                // undelivered data. Copying the whole half would drag stale bytes into positions
                // the reference leaves alone, and `longest_match` reads up to `MAX_MATCH` past the
                // end of the data.
                let copy_len = W_SIZE - more;
                self.window.copy_within(W_SIZE..W_SIZE + copy_len, 0);
                self.match_start = self.match_start.saturating_sub(W_SIZE);
                self.strstart -= W_SIZE;
                self.block_start -= W_SIZE as i64;
                if self.insert > self.strstart {
                    self.insert = self.strstart;
                }
                self.slide_hash();
                more += W_SIZE;
            }

            if self.in_pos >= self.input.len() {
                break;
            }

            let n = more.min(self.input.len() - self.in_pos);
            let at = self.strstart + self.lookahead;
            let (from, to) = (self.in_pos, self.in_pos + n);
            self.window[at..at + n].copy_from_slice(&self.input[from..to]);
            self.in_pos += n;
            self.lookahead += n;

            if self.lookahead + self.insert >= MIN_MATCH {
                let mut str = self.strstart - self.insert;
                self.ins_h = u32::from(self.window[str]);
                let byte = u32::from(self.window[str + 1]);
                self.ins_h = ((self.ins_h << HASH_SHIFT) ^ byte) & HASH_MASK as u32;
                while self.insert > 0 {
                    let byte = u32::from(self.window[str + MIN_MATCH - 1]);
                    self.ins_h = ((self.ins_h << HASH_SHIFT) ^ byte) & HASH_MASK as u32;
                    self.prev[str & W_MASK] = self.head[self.ins_h as usize];
                    self.head[self.ins_h as usize] = str as u16;
                    str += 1;
                    self.insert -= 1;
                    if self.lookahead + self.insert < MIN_MATCH {
                        break;
                    }
                }
            }

            if self.lookahead >= MIN_LOOKAHEAD || self.in_pos >= self.input.len() {
                break;
            }
        }

        // The reference zeroes the bytes past the data that `longest_match` may read; the window
        // starts zeroed and is only ever written with input, so the only place this matters is
        // after a slide, where the upper half still holds old bytes.
        if self.high_water < WIN_SIZE {
            let curr = self.strstart + self.lookahead;
            if self.high_water < curr {
                let mut init = WIN_SIZE - curr;
                if init > WIN_INIT {
                    init = WIN_INIT;
                }
                for byte in &mut self.window[curr..curr + init] {
                    *byte = 0;
                }
                self.high_water = curr + init;
            } else if self.high_water < curr + WIN_INIT {
                let mut init = curr + WIN_INIT - self.high_water;
                if init > WIN_SIZE - self.high_water {
                    init = WIN_SIZE - self.high_water;
                }
                let at = self.high_water;
                for byte in &mut self.window[at..at + init] {
                    *byte = 0;
                }
                self.high_water += init;
            }
        }
    }

    fn insert_string(&mut self, str: usize) -> usize {
        let byte = u32::from(self.window[str + MIN_MATCH - 1]);
        self.ins_h = ((self.ins_h << HASH_SHIFT) ^ byte) & HASH_MASK as u32;
        let head = usize::from(self.head[self.ins_h as usize]);
        self.prev[str & W_MASK] = head as u16;
        self.head[self.ins_h as usize] = str as u16;
        head
    }

    fn longest_match(&mut self, mut cur_match: usize) -> usize {
        let mut chain_length = self.max_chain;
        let mut best_len = self.prev_length;
        let mut nice_match = self.nice_match;

        let limit = if self.strstart > MAX_DIST {
            self.strstart - MAX_DIST
        } else {
            NIL
        };
        if self.prev_length >= self.good_match {
            chain_length >>= 2;
        }
        if nice_match > self.lookahead {
            nice_match = self.lookahead;
        }

        let mut scan_end1 = self.window[self.strstart + best_len - 1];
        let mut scan_end = self.window[self.strstart + best_len];
        let strend = self.strstart + MAX_MATCH;

        loop {
            if self.window[cur_match + best_len] == scan_end
                && self.window[cur_match + best_len - 1] == scan_end1
                && self.window[cur_match] == self.window[self.strstart]
                && self.window[cur_match + 1] == self.window[self.strstart + 1]
            {
                let mut scan = self.strstart + 2;
                let mut m = cur_match + 2;
                loop {
                    let mut stop = false;
                    for _ in 0..8 {
                        scan += 1;
                        m += 1;
                        if self.window[scan] != self.window[m] {
                            stop = true;
                            break;
                        }
                    }
                    if stop || scan >= strend {
                        break;
                    }
                }
                let len = MAX_MATCH - (strend - scan);
                // `scan = strend - MAX_MATCH;` - the reference re-bases `scan` on the current
                // string before using it for the next filter, so the filter always looks at
                // `strstart + best_len`, not at wherever the comparison stopped.
                scan = strend - MAX_MATCH;
                if len > best_len {
                    self.match_start = cur_match;
                    best_len = len;
                    if len >= nice_match {
                        break;
                    }
                    scan_end1 = self.window[scan + best_len - 1];
                    scan_end = self.window[scan + best_len];
                }
            }

            let next = usize::from(self.prev[cur_match & W_MASK]);
            if next <= limit {
                break;
            }
            cur_match = next;
            chain_length -= 1;
            if chain_length == 0 {
                break;
            }
        }

        if best_len <= self.lookahead {
            best_len
        } else {
            self.lookahead
        }
    }

    /// `fill_window` for the compressor loops. zlib's loops call `fill_window` and then check
    /// `lookahead`; the `Z_NO_FLUSH` early return cannot happen here because the whole input is
    /// already in hand and the caller asked for a finished stream.
    fn pump(&mut self) {
        self.fill_window();
    }

    fn flush_leftovers(&mut self, last: bool) {
        self.insert = if self.strstart < MIN_MATCH - 1 {
            self.strstart
        } else {
            MIN_MATCH - 1
        };
        self.flush_block_to(last);
    }

    fn flush_block_to(&mut self, last: bool) {
        let start = self.block_start;
        let end = self.strstart;
        if start >= 0 {
            let from = start as usize;
            let owned = self.window[from..end].to_vec();
            self.flush_block(Some(&owned), last);
        } else {
            self.flush_block(None, last);
        }
        self.block_start = end as i64;
    }
}

/// `d_code`, spelled out rather than via the 512-entry table: the table is what the reference
/// uses, so the table is what this uses.
fn d_code(dist: usize) -> u8 {
    DIST_CODE[if dist < 256 { dist } else { 256 + (dist >> 7) }]
}

impl Deflater {
    fn deflate_fast(&mut self) {
        loop {
            if self.lookahead < MIN_LOOKAHEAD {
                self.pump();
                if self.lookahead == 0 {
                    break;
                }
            }

            let mut hash_head = NIL;
            if self.lookahead >= MIN_MATCH {
                hash_head = self.insert_string(self.strstart);
            }

            if hash_head != NIL && self.strstart - hash_head <= MAX_DIST {
                self.match_length = self.longest_match(hash_head);
            }

            if self.match_length >= MIN_MATCH {
                let dist = self.strstart - self.match_start;
                let len = self.match_length;
                let flushed = self.tally(dist, len - MIN_MATCH);
                self.lookahead -= len;

                if len <= self.max_lazy && self.lookahead >= MIN_MATCH {
                    let mut len = len - 1;
                    while len != 0 {
                        self.strstart += 1;
                        self.insert_string(self.strstart);
                        len -= 1;
                    }
                    self.strstart += 1;
                    // The reference's `s->match_length--` in the loop leaves it at zero, and the
                    // next iteration depends on that: a stale length here would be emitted as a
                    // match whenever the hash chain comes up empty.
                    self.match_length = 0;
                } else {
                    self.strstart += len;
                    self.match_length = 0;
                    self.ins_h = u32::from(self.window[self.strstart]);
                    let byte = u32::from(self.window[self.strstart + 1]);
                    self.ins_h = ((self.ins_h << HASH_SHIFT) ^ byte) & HASH_MASK as u32;
                }
                if flushed {
                    self.flush_block_to(false);
                }
            } else {
                let byte = self.window[self.strstart];
                let flushed = self.tally(0, usize::from(byte));
                self.lookahead -= 1;
                self.strstart += 1;
                if flushed {
                    self.flush_block_to(false);
                }
            }
        }
        self.flush_leftovers(true);
    }

    fn deflate_slow(&mut self) {
        loop {
            if self.lookahead < MIN_LOOKAHEAD {
                self.pump();
                if self.lookahead == 0 {
                    break;
                }
            }

            let mut hash_head = NIL;
            if self.lookahead >= MIN_MATCH {
                hash_head = self.insert_string(self.strstart);
            }

            self.prev_length = self.match_length;
            self.prev_match = self.match_start;
            self.match_length = MIN_MATCH - 1;

            if hash_head != NIL
                && self.prev_length < self.max_lazy
                && self.strstart - hash_head <= MAX_DIST
            {
                self.match_length = self.longest_match(hash_head);

                if self.match_length <= 5
                    && self.match_length == MIN_MATCH
                    && self.strstart - self.match_start > TOO_FAR
                {
                    self.match_length = MIN_MATCH - 1;
                }
            }

            if self.prev_length >= MIN_MATCH && self.match_length <= self.prev_length {
                let max_insert = self.strstart + self.lookahead - MIN_MATCH;

                let dist = self.strstart - 1 - self.prev_match;
                let prev_length = self.prev_length;
                let flushed = self.tally(dist, prev_length - MIN_MATCH);

                self.lookahead -= prev_length - 1;
                let mut len = prev_length - 2;
                while len != 0 {
                    self.strstart += 1;
                    if self.strstart <= max_insert {
                        self.insert_string(self.strstart);
                    }
                    len -= 1;
                }
                self.match_available = false;
                self.match_length = MIN_MATCH - 1;
                self.strstart += 1;

                if flushed {
                    self.flush_block_to(false);
                }
            } else if self.match_available {
                let byte = self.window[self.strstart - 1];
                let flushed = self.tally(0, usize::from(byte));
                // The flush comes before the advance: `FLUSH_BLOCK_ONLY` closes the block at
                // `strstart`, so this literal is the block's last byte only if the block was
                // already full. Advancing first moved the boundary one byte and shifted every
                // block of an incompressible input.
                if flushed {
                    self.flush_block_to(false);
                }
                self.strstart += 1;
                self.lookahead -= 1;
            } else {
                self.match_available = true;
                self.strstart += 1;
                self.lookahead -= 1;
            }
        }

        if self.match_available {
            let byte = self.window[self.strstart - 1];
            self.tally(0, usize::from(byte));
            self.match_available = false;
        }
        self.flush_leftovers(true);
    }
}
