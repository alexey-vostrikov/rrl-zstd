//! The reference's synthesised sample: a port of `RDG_genBuffer` from `programs/datagen.c`.
//!
//! `paramgrill -P<percent>` with no file benchmarks a generated 10 MiB sample instead of data from
//! disk. The generator has to be the reference's byte for byte, or the speed column describes a
//! different input: the whole point of the sample is that it has the compressibility the caller
//! asked for, and a different generator with the same parameter is a different distribution.
//!
//! The port keeps the reference's arithmetic exactly - the same LCG
//! (`x * 2654435761 ^ 2246822519`, rotated left by 13, top 27 bits used), the same literal
//! distribution table, the same match/literal lengths and the same repeat-offset rule. The tests
//! pin the output against checksums taken from the reference binary itself, which is the only way
//! to know a port is faithful rather than merely plausible.

/// `LTLOG` / `LTSIZE` from `datagen.c`: the literal distribution is a 8 KiB lookup table.
const LTLOG: u32 = 13;
const LTSIZE: usize = 1 << LTLOG;

/// `RDG_rand`: the LCG the reference uses, returning the top 27 bits.
///
/// The shift is what makes the low bits (which an LCG handles badly) irrelevant: every caller
/// masks with `0x7FFF`, `0xF` or `0x1FF`, so the effective entropy is 15 bits or fewer.
fn rand(seed: &mut u32) -> u32 {
    const PRIME1: u32 = 2_654_435_761;
    const PRIME2: u32 = 2_246_822_519;
    let mut value = *seed;
    value = value.wrapping_mul(PRIME1);
    value ^= PRIME2;
    value = value.rotate_left(13);
    *seed = value;
    value >> 5
}

fn rand15(seed: &mut u32) -> u32 {
    rand(seed) & 0x7FFF
}

fn rand_length(seed: &mut u32) -> u32 {
    if rand(seed) & 7 != 0 {
        rand(seed) & 0xF
    } else {
        (rand(seed) & 0x1FF) + 0xF
    }
}

/// `RDG_fillLiteralDistrib`: a table where each character's share of the 8 KiB is proportional to
/// its position, so the literals are not uniformly distributed - that is what makes the sample
/// look like text to a Huffman coder.
fn fill_literal_distrib(table: &mut [u8; LTSIZE], ld: u32) {
    let (first_char, last_char, mut character) = if ld == 0 {
        (0u8, 255u8, 0u8)
    } else {
        (b'(', b'}', b'0')
    };
    let mut used = 0usize;
    while used < LTSIZE {
        let weight = (((LTSIZE - used) as u32 * ld) >> 8) + 1;
        let end = core::cmp::min(used + weight as usize, LTSIZE);
        while used < end {
            table[used] = character;
            used += 1;
        }
        character = character.wrapping_add(1);
        if character > last_char {
            character = first_char;
        }
    }
}

fn gen_char(seed: &mut u32, table: &[u8; LTSIZE]) -> u8 {
    let index = (rand(seed) & (LTSIZE as u32 - 1)) as usize;
    table[index]
}

/// `RDG_genBlock` for the compressible case, which is the only one `-P` below 100 can produce.
///
/// `-P100` takes the reference's sparse branch, where whole 64 KiB-4 MiB runs of zeros are broken
/// by a single character; that case is refused by [`generate`] rather than approximated, because a
/// sample that is mostly zeros would report a ratio that says nothing about the encoder.
fn gen_block(
    buffer: &mut [u8],
    prefix_size: usize,
    match_proba: f64,
    table: &[u8; LTSIZE],
    seed: &mut u32,
) {
    let match_proba32 = (32768.0 * match_proba) as u32;
    let mut pos = prefix_size;
    let mut prev_offset = 1u32;

    if pos == 0 {
        buffer[0] = gen_char(seed, table);
        pos = 1;
    }

    while pos < buffer.len() {
        if rand15(seed) < match_proba32 {
            // Copy from within 32 KiB, possibly overlapping - the reference relies on the byte
            // loop reading what it has just written, which is what produces runs.
            let length = rand_length(seed) + 4;
            let end = core::cmp::min(pos + length as usize, buffer.len());
            let repeat_offset = (rand(seed) & 15) == 2;
            let random_offset = rand15(seed) + 1;
            let offset = if repeat_offset {
                prev_offset
            } else {
                core::cmp::min(random_offset, pos as u32)
            };
            let mut source = pos - offset as usize;
            while pos < end {
                buffer[pos] = buffer[source];
                pos += 1;
                source += 1;
            }
            prev_offset = offset;
        } else {
            let length = rand_length(seed) as usize;
            let end = core::cmp::min(pos + length, buffer.len());
            while pos < end {
                buffer[pos] = gen_char(seed, table);
                pos += 1;
            }
        }
    }
}

/// `RDG_genBuffer`: `size` bytes at `match_proba` compressibility, seed `seed`.
///
/// The reference calls this with `compressibility = percent / 100`, `litProba = 0` (which it then
/// derives from `matchProba / 4.5`) and seed 0 for the `-P` sample.
pub fn generate(size: usize, match_proba: f64, seed: u32) -> Result<Vec<u8>, String> {
    if !(0.0..1.0).contains(&match_proba) {
        return Err(format!(
            "compressibility {:.0}% needs the reference's sparse branch, which is not ported: \
             use a percentage below 100",
            match_proba * 100.0
        ));
    }
    if size == 0 {
        return Err("a sample of zero bytes has nothing to measure".to_string());
    }
    let mut seed = seed;
    let mut table = [b'0'; LTSIZE];
    let literal_proba = match_proba / 4.5;
    // `(fixedPoint_24_8)(litProba * 256 + 0.001)`, truncating as the C cast does.
    fill_literal_distrib(&mut table, (literal_proba * 256.0 + 0.001) as u32);
    let mut buffer = vec![0u8; size];
    gen_block(&mut buffer, 0, match_proba, &table, &mut seed);
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FNV-1a over the whole buffer: no hashing crate in this binary, and the check only has to
    /// tell "the same bytes" from "different bytes".
    fn fnv1a64(data: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &byte in data {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    /// The checksums below come from the reference's own generator, called exactly as
    /// `paramgrill.c` calls it for `-P` (`RDG_genBuffer(size, proba, 0.0, 0)`), compiled from
    /// `programs/datagen.c` against zstd 1.4.8:
    ///
    /// ```text
    /// 4096    50%  →  0x9abb6f271479cbcc
    /// 4096    90%  →  0x07065760d233efa7
    /// 1048576 50%  →  0x4def94bf97a46277
    /// 100000  50%  →  0xc62b66de19448f42
    /// ```
    ///
    /// The first bytes of a 50 % sample are `3b 33 32 47` (`;32G`) and of a 90 % one `35 35 35 35`
    /// (`5555`), which is what the two compressibilities should look like.
    ///
    /// Do not take `datagencli`'s output as the oracle for a large size: that tool generates in
    /// 128 KiB blocks with a carried 32 KiB dictionary, so above the dictionary size it is a
    /// different byte stream from the one `RDG_genBuffer` produces - and it was the first thing
    /// that made this port look wrong when it was right.
    #[test]
    fn the_sample_is_the_reference_sample() {
        let cases = [
            (1_048_576usize, 50u32, 0x4def_94bf_97a4_6277u64),
            (4096, 50, 0x9abb_6f27_1479_cbcc),
            (4096, 90, 0x0706_5760_d233_efa7),
            (100_000, 50, 0xc62b_66de_1944_8f42),
        ];
        for (size, percent, expected) in cases {
            let sample = generate(size, percent as f64 / 100.0, 0).unwrap();
            assert_eq!(sample.len(), size);
            assert_eq!(
                fnv1a64(&sample),
                expected,
                "sample of {size} bytes at {percent}% differs from the reference"
            );
        }
    }

    /// The acceptance for `-P`: the same seed twice gives the same bytes. Pinned here as well as
    /// by the hashes above, because "deterministic" is the property the caller depends on and it
    /// must not rest on a seed that happens to be reused.
    #[test]
    fn the_same_seed_gives_the_same_bytes() {
        let a = generate(100_000, 0.5, 0).unwrap();
        let b = generate(100_000, 0.5, 0).unwrap();
        assert_eq!(fnv1a64(&a), fnv1a64(&b));
        let c = generate(100_000, 0.5, 1).unwrap();
        assert_ne!(fnv1a64(&a), fnv1a64(&c), "a different seed must differ");
    }

    /// The generator has to produce the compressibility it was asked for. A sample at 90 % must
    /// compress better than one at 30 % - otherwise the parameter is decorative and the
    /// measurement means nothing.
    #[test]
    fn more_compressibility_means_more_repeated_bytes() {
        fn repeats(data: &[u8]) -> usize {
            data.windows(8)
                .filter(|w| w.iter().all(|&b| b == w[0]))
                .count()
        }
        let dense = generate(200_000, 0.9, 0).unwrap();
        let sparse = generate(200_000, 0.3, 0).unwrap();
        assert!(
            repeats(&dense) > repeats(&sparse),
            "90% has {} runs of 8, 30% has {}",
            repeats(&dense),
            repeats(&sparse)
        );
    }

    /// `-P100` is the reference's sparse branch and is refused rather than approximated.
    #[test]
    fn the_sparse_branch_is_refused_with_the_reason() {
        let error = generate(1024, 1.0, 0).unwrap_err();
        assert!(error.contains("sparse branch"), "{error}");
        assert!(error.contains("below 100"), "{error}");
    }
}
