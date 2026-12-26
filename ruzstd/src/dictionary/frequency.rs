//! Contains `compute_frequency`, a function
//! that uses a rolling Karp-Rabin hash to
//! efficiently count the number of occurences
//! of a given k-mer within a set.

use std::collections::HashMap;

/// The prime the rolling hash works modulo.
const PRIME: isize = 2654435761;

/// The alphabet size the rolling hash assumes: bytes.
const ALPHABET_SIZE: isize = 256;

/// The hash a window of `width` bytes hashes to, by the same recurrence `estimate_frequency` uses.
fn window_hash(bytes: &[u8]) -> isize {
    let mut hash: isize = 0;
    for byte in bytes {
        hash = (ALPHABET_SIZE * hash + *byte as isize) % PRIME;
    }
    hash
}

/// Every window hash of a body, counted once: `estimate_frequency` for every k-mer at the price of
/// one map lookup.
///
/// `estimate_frequency` only ever compares hash values - it never looks at the bytes behind them -
/// so the count it returns for a pattern is exactly how many windows of the body hash to the
/// pattern's hash. Counting those once answers every later question with a lookup, which is what
/// makes training on a real sample set finish: the per-k-mer scan was quadratic in the collection
/// size (measured: 272 s for 50 files of 64 KB, 4 s for five).
pub struct WindowIndex {
    counts: HashMap<isize, usize>,
}

impl WindowIndex {
    /// Index every window of `body` that is `width` bytes long.
    pub fn new(body: &[u8], width: usize) -> Self {
        let mut index = Self {
            counts: HashMap::with_capacity(body.len().saturating_sub(width).max(1)),
        };
        if width == 0 || body.len() < width {
            return index;
        }
        // The rolling recurrence, same as `estimate_frequency`: adding a byte and dropping the
        // leading one, with the leading byte's weight worked out once.
        let mut weight: isize = 1;
        for _ in 1..width {
            weight = (weight * ALPHABET_SIZE) % PRIME;
        }
        let mut hash = window_hash(&body[..width]);
        for start in 0..=body.len() - width {
            *index.counts.entry(hash).or_insert(0) += 1;
            if start < body.len() - width {
                hash = (ALPHABET_SIZE * (hash - body[start] as isize * weight)
                    + body[start + width] as isize)
                    .rem_euclid(PRIME);
            }
        }
        index
    }

    /// How many windows of the indexed body hash to the same value as `pattern`.
    pub fn count(&self, pattern: &[u8]) -> usize {
        self.counts.get(&window_hash(pattern)).copied().unwrap_or(0)
    }
}

/// Computes a best effort guess as to how many times `pattern` occurs within
/// `body`. While not 100% accurate, it will be accurate the vast majority of time
///
/// Kept as the reference implementation `WindowIndex` is checked against: the builder itself asks
/// the index, and `the_index_agrees_with_the_scan` pins that the two never disagree.
#[allow(dead_code)]
pub fn estimate_frequency(pattern: &[u8], body: &[u8]) -> usize {
    assert!(body.len() >= pattern.len());
    // Hash of input pattern (p)
    let mut pattern_hash: isize = 0;
    // Hash of the current window of text (t)
    let mut window_hash: isize = 0;
    // High-order digit multiplier (h) = d^(m-1) mod q, so that dropping the leading character
    // subtracts exactly its weight from the rolling hash.
    //
    // This used to be `h = (1 * ALPHABET_SIZE) % PRIME`, which is only the right weight for a
    // two-character pattern: 256^1. For the 16-byte k-mers the dictionary builder actually
    // scores, the rolling hash then diverged from `pattern_hash` and the function reported the
    // number of windows that happened to collide - measured: 1 instead of 641 for a k-mer
    // occurring 641 times. Every k-mer scored the same, so `pick_best_segment` returned the first
    // segment of every epoch and the coverage score was inert.
    let mut h: isize = 1;
    for _ in 1..pattern.len() {
        h = (h * ALPHABET_SIZE) % PRIME;
    }

    // Compute initial hash values
    for i in 0..pattern.len() {
        pattern_hash = (ALPHABET_SIZE * pattern_hash + pattern[i] as isize) % PRIME;
        window_hash = (ALPHABET_SIZE * window_hash + body[i] as isize) % PRIME;
    }

    let mut num_occurances = 0;
    for i in 0..=body.len() - pattern.len() {
        // There's *probably* a match if these two match
        if pattern_hash == window_hash {
            num_occurances += 1;
        }

        // Compute hash values for next window.
        //
        // The subtraction can go negative: `body[i] * h` is up to 255 * d^(m-1), far above the
        // window hash it is taken from. Rust's `%` keeps the sign, so a single negative step
        // would leave `window_hash` negative for the rest of the scan and no later window could
        // equal the (always non-negative) `pattern_hash`. `rem_euclid` keeps the hash in
        // [0, PRIME), which is what the comparison above assumes.
        if i < body.len() - pattern.len() {
            window_hash = (ALPHABET_SIZE * (window_hash - body[i] as isize * h)
                + body[i + pattern.len()] as isize)
                .rem_euclid(PRIME);
        }
    }

    num_occurances
}

#[cfg(test)]
mod tests {
    use super::estimate_frequency;
    #[test]
    fn dead_beef() {
        assert_eq!(
            estimate_frequency(&[0xde, 0xad], &[0xde, 0xad, 0xbe, 0xef, 0xde, 0xad]),
            2
        );
    }

    #[test]
    fn smallest_body() {
        assert_eq!(estimate_frequency(&[0x00, 0xff], &[0x00, 0xff]), 1);
    }

    #[test]
    fn no_match() {
        assert_eq!(
            estimate_frequency(&[0xff, 0xff], &[0xde, 0xad, 0xbe, 0xef, 0xde, 0xad]),
            0
        );
    }

    /// The index has to give the same answers as the scan it replaces, for every pattern and every
    /// body - otherwise the dictionary would change bytes for a performance fix.
    ///
    /// The scan compares hashes and never bytes, so this is an identity, not an approximation: the
    /// only way it can differ is an off-by-one in the rolling update.
    #[test]
    fn the_index_agrees_with_the_scan() {
        use super::WindowIndex;
        use std::vec::Vec;

        // Deterministic pseudo-random bytes, wide enough for collisions to be possible and for
        // repeated windows to be counted more than once.
        let body: Vec<u8> = (0..5000u32)
            .map(|i| ((i.wrapping_mul(2654435761) >> 13) % 251) as u8)
            .collect();
        for width in [1usize, 2, 3, 16] {
            let index = WindowIndex::new(&body, width);
            for start in (0..body.len() - width).step_by(7) {
                let pattern = &body[start..start + width];
                assert_eq!(
                    estimate_frequency(pattern, &body),
                    index.count(pattern),
                    "width {width}, position {start}"
                );
            }
            // And a pattern that does not occur at all: both sides must return the same number,
            // which is zero unless the rolling hash collides - and collisions are exactly what the
            // scan counts too, so the identity has to hold for them as well.
            let absent = [0xAA; 16];
            assert_eq!(
                estimate_frequency(&absent[..width], &body),
                index.count(&absent[..width])
            );
        }
        // A body shorter than the window has no windows to count.
        assert_eq!(0, WindowIndex::new(&body[..2], 16).count(&body[..2]));
    }
}
