//! XXH32 with seed zero, the checksum the lz4 frame layer uses.
//!
//! The lz4 encoder writes the block and content checksums and the decoder verifies them, so both
//! directions need the same hash. It is a thin wrapper around `twox-hash` rather than a second
//! implementation; keeping one copy is what guarantees the two directions agree.

use core::hash::Hasher;

pub(crate) fn xxh32(data: &[u8]) -> u32 {
    let mut hasher = twox_hash::XxHash32::with_seed(0);
    hasher.write(data);
    hasher.finish() as u32
}

#[cfg(test)]
mod tests {
    use super::xxh32;
    use core::hash::Hasher;

    /// Golden XXH32 vectors with seed 0, checked against the reference's own
    /// `lib/common/xxhash.c` (zstd 1.6.0), not against the wrapper.
    #[test]
    fn matches_published_vectors() {
        let cases: &[(&[u8], u32)] = &[
            (b"", 0x02CC_5D05),
            (b"a", 0x550D_7456),
            (b"abc", 0x32D1_53FF),
        ];
        for &(input, expected) in cases {
            assert_eq!(xxh32(input), expected, "input {:?}", input);
        }
    }

    /// The wrapper must produce exactly what `twox_hash`'s XXH32 with seed 0 produces,
    /// including inputs that cross the 16-byte stripe boundary.
    #[test]
    fn agrees_with_twox_hash_directly() {
        let mut pattern = [0u8; 64];
        for (i, byte) in pattern.iter_mut().enumerate() {
            *byte = (i * 7 % 251) as u8;
        }
        for len in [0usize, 1, 3, 16, 17, 33] {
            let input = &pattern[..len];
            let mut direct = twox_hash::XxHash32::with_seed(0);
            direct.write(input);
            assert_eq!(xxh32(input), direct.finish() as u32, "input length {len}");
        }
    }
}
