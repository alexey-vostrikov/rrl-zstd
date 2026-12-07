//! Port of `tests/datagen.c` from lz4 1.10.0, byte for byte.
//!
//! The reference's fuzzer generates its corpus with this generator, so reproducing it exactly means
//! our tests run on the same inputs theirs do - without checked-in blobs of source data, and
//! without hand-picked strings that happen to be compressible in a convenient way.
//!
//! The random source is `RDG_rand`: multiply by `PRIME1`, xor `PRIME2`, rotate left by 13. Every
//! place the C code calls it is reproduced in the same order and with the same *number* of calls,
//! because the generator is a stream: the branch choice, the run length and each generated
//! character each consume their own words. Two calls are easy to get wrong and both are marked
//! below - reusing a word instead of drawing the next one shifts every later byte.
//!
//! Verified against the C original: `RDG_genBuffer` for `(4096, 0.0/0.5/1.0, seed 1)`,
//! `(70000, 0.8, seed 7)` and `(1000000, 0.9, seed 42)`, and `RDG_genOut` for
//! `(200000, 0.7, seed 3)`, `(300000, 0.0, seed 9)`, `(500000, 1.0, seed 5)` and
//! `(1000000, 0.5, seed 11)` are identical to the C output.

const PRIME1: u32 = 2_654_435_761;
const PRIME2: u32 = 2_246_822_519;

const LTLOG: usize = 13;
const LTSIZE: usize = 1 << LTLOG;
const LTMASK: u32 = (LTSIZE - 1) as u32;

/// `RDG_DICTSIZE`: the prefix `RDG_genOut` keeps between blocks.
pub const DICT_SIZE: usize = 32 << 10;
/// `RDG_BLOCKSIZE`: how much `RDG_genOut` produces per step.
pub const BLOCK_SIZE: usize = 128 << 10;

fn rdg_rand(seed: &mut u32) -> u32 {
    let mut r = seed.wrapping_mul(PRIME1);
    r ^= PRIME2;
    let rotated = r.rotate_left(13);
    *seed = rotated;
    rotated
}

/// `RDG_fillLiteralDistrib`: characters weighted so that low ids are common, which is what makes the
/// output compressible at a chosen literal probability.
fn fill_literal_distrib(literal_probability: f64) -> [u8; LTSIZE] {
    let mut table = [0u8; LTSIZE];
    let (first, last, mut character) = if literal_probability <= 0.0 {
        (0u8, 255u8, 0u8)
    } else {
        (b'(', b'}', b'0')
    };
    let mut u = 0usize;
    while u < LTSIZE {
        let weight = ((LTSIZE - u) as f64 * literal_probability) as u32 + 1;
        let end = (u + weight as usize).min(LTSIZE);
        while u < end {
            table[u] = character;
            u += 1;
        }
        character = character.wrapping_add(1);
        if character > last {
            character = first;
        }
    }
    table
}

fn gen_char(seed: &mut u32, table: &[u8; LTSIZE]) -> u8 {
    let id = rdg_rand(seed) & LTMASK;
    table[id as usize]
}

/// `RDG_RAND15BITS`.
fn rand15bits(seed: &mut u32) -> u32 {
    (rdg_rand(seed) >> 3) & 32_767
}

/// `RDG_RANDLENGTH`: mostly short, occasionally long - and the *number* of words it consumes depends
/// on the drawn value, so this has to be a function rather than an expression.
fn rand_length(seed: &mut u32) -> usize {
    let first = rdg_rand(seed);
    if (first >> 7) & 7 != 0 {
        // The reference draws a *second* word here (`(RDG_rand(seed) & 15)`). Reusing `first`
        // desynchronises the stream and every later byte moves.
        (rdg_rand(seed) & 15) as usize
    } else {
        (rdg_rand(seed) & 511) as usize + 15
    }
}

/// `RDG_genBlock`, filling `buffer` from `prefix_size` onwards.
pub fn gen_block(
    buffer: &mut [u8],
    prefix_size: usize,
    match_probability: f64,
    table: &[u8; LTSIZE],
    seed: &mut u32,
) {
    let match_probability32 = (32_768.0 * match_probability) as u32;
    let mut pos = prefix_size;

    // `matchProba >= 1.0` is a separate path in the reference: power-of-two runs of zeros with one
    // random character at the end, so long matches exist at every scale.
    if match_probability >= 1.0 {
        // The C loop's condition never changes and it only leaves through the `return`, so this is
        // a `loop` with one exit rather than a `while`.
        loop {
            let mut size0 = (rdg_rand(seed) & 3) as usize;
            size0 = 1usize << (16 + size0 * 2);
            size0 += (rdg_rand(seed) as usize) & (size0 - 1);
            if buffer.len() < pos + size0 {
                buffer[pos..].fill(0);
                return;
            }
            buffer[pos..pos + size0].fill(0);
            pos += size0;
            buffer[pos - 1] = gen_char(seed, table);
        }
    }

    if pos == 0 {
        buffer[0] = gen_char(seed, table);
        pos = 1;
    }

    while pos < buffer.len() {
        if rand15bits(seed) < match_probability32 {
            let length = rand_length(seed) + 4;
            let mut offset = rand15bits(seed) + 1;
            if offset as usize > pos {
                offset = pos as u32;
            }
            let mut matched = pos - offset as usize;
            let end = (pos + length).min(buffer.len());
            // Byte by byte on purpose: the source may overlap the destination, which is exactly the
            // kind of run the compressor is supposed to encode as one match.
            while pos < end {
                buffer[pos] = buffer[matched];
                pos += 1;
                matched += 1;
            }
        } else {
            let length = rand_length(seed);
            let end = (pos + length).min(buffer.len());
            while pos < end {
                buffer[pos] = gen_char(seed, table);
                pos += 1;
            }
        }
    }
}

/// `RDG_genBuffer`: one buffer with no dictionary in front of it.
#[must_use]
pub fn gen_buffer(
    size: usize,
    match_probability: f64,
    literal_probability: f64,
    seed: u32,
) -> Vec<u8> {
    let literal_probability = resolve_literal_probability(match_probability, literal_probability);
    let table = fill_literal_distrib(literal_probability);
    let mut buffer = vec![0u8; size];
    let mut seed = seed;
    gen_block(&mut buffer, 0, match_probability, &table, &mut seed);
    buffer
}

/// `RDG_genOut`, in memory: the same stream the reference's `datagen` writes to stdout, including
/// the 32 KiB dictionary it keeps in front of every block.
#[must_use]
pub fn gen_stream(
    size: u64,
    match_probability: f64,
    literal_probability: f64,
    seed: u32,
) -> Vec<u8> {
    let literal_probability = resolve_literal_probability(match_probability, literal_probability);
    let table = fill_literal_distrib(literal_probability);
    let mut buffer = vec![0u8; DICT_SIZE + BLOCK_SIZE];
    let mut seed = seed;
    let mut out = Vec::with_capacity(size as usize);
    let mut total = 0u64;

    // The dictionary call is bounded to the dictionary, as `RDG_genBlock(buff, RDG_DICTSIZE, 0, ...)`
    // is: handing it the whole buffer also fills the block region and moves the stream by a word.
    gen_block(
        &mut buffer[..DICT_SIZE],
        0,
        match_probability,
        &table,
        &mut seed,
    );

    while total < size {
        gen_block(&mut buffer, DICT_SIZE, match_probability, &table, &mut seed);
        let produced = if size - total < BLOCK_SIZE as u64 {
            (size - total) as usize
        } else {
            BLOCK_SIZE
        };
        out.extend_from_slice(&buffer[..produced]);
        total += produced as u64;
        buffer.copy_within(BLOCK_SIZE..BLOCK_SIZE + DICT_SIZE, 0);
    }
    out
}

/// `if (litProba==0.0) litProba = matchProba / 4.5;` - the reference's default, which is what makes
/// "compressibility P50" mean something without the caller passing two numbers.
fn resolve_literal_probability(match_probability: f64, literal_probability: f64) -> f64 {
    if literal_probability == 0.0 {
        match_probability / 4.5
    } else {
        literal_probability
    }
}
