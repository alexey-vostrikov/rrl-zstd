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
