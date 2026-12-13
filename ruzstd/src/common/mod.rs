//! Values and interfaces shared between the encoding side
//! and the decoding side.

// --- FRAMES ---
/// This magic number is included at the start of a single Zstandard frame
pub const MAGIC_NUM: u32 = 0xFD2F_B528;
/// Window size refers to the minimum amount of memory needed to decode any given frame.
///
/// The minimum window size is defined as 1 KB
pub const MIN_WINDOW_SIZE: u64 = 1024;
/// Window size refers to the minimum amount of memory needed to decode any given frame.
///
/// The maximum window size allowed by the spec is 3.75TB
pub const MAX_WINDOW_SIZE: u64 = (1 << 41) + 7 * (1 << 38);

// --- BLOCKS ---
/// While the spec limits block size to 128KB, the implementation uses
/// 128kibibytes
///
/// <https://github.com/facebook/zstd/blob/eca205fc7849a61ab287492931a04960ac58e031/doc/educational_decoder/zstd_decompress.c#L28-L29>
pub const MAX_BLOCK_SIZE: u32 = 128 * 1024;

/// Position of the highest set bit, counting from one: `1` for `1`, `2` for `2..=3`, and so on.
///
/// This is the reference's `BIT_highbit32` shape (the bit's position, not its zero-based index),
/// used by the Huffman and FSE table builders. Both decoders had a private copy of the same three
/// lines; `x` must be non-zero, and the assertion is kept rather than returning zero because every
/// call site has already established it.
pub(crate) fn highest_bit_set(x: u32) -> u32 {
    assert!(x > 0);
    u32::BITS - x.leading_zeros()
}

/// `ZSTD_highbit32` / `FSE_highbit32`: index of the highest set bit, and **zero for zero**.
///
/// The reference's table lookup answers 0 for an input of 0, and its callers rely on that:
/// `FSE_minTableLog` asks for the high bit of a single-symbol alphabet. `u32::ilog2` panics on
/// zero, so the guard is part of the contract, not an optimisation.
pub(crate) fn highbit(value: u32) -> u32 {
    if value == 0 {
        0
    } else {
        value.ilog2()
    }
}
