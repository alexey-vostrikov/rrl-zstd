//! The gzip container the reference writes for `--format=gzip`, byte for byte.
//!
//! `programs/fileio.c` does not compress gzip itself: `FIO_compressGzFrame` links the system zlib
//! and calls `deflateInit2(level, Z_DEFLATED, 15 + 16, 8, Z_DEFAULT_STRATEGY)`. Everything around
//! the deflate stream - the ten byte header, the CRC32 and the input size in the trailer - is
//! fixed by zlib's `deflate()` and `read_buf`, so it is exact here without any guesswork:
//!
//! ```text
//! 1f 8b 08 00 | 00 00 00 00 | XFL | OS
//! ```
//!
//! with `XFL` being `2` at level 9, `4` at levels below 2 and `0` in between, and `OS` being
//! `3` (`OS_CODE` for a Unix build). The trailer is the payload's CRC32 followed by its length,
//! both little endian, both taken modulo 2^32.

/// A whole gzip member around a deflate payload, the way `FIO_compressGzFrame` writes one.
///
/// `level` is the deflate level (1..=9); the header's `XFL`, the CRC and the size all follow from
/// it and from the payload, so nothing here is a choice.
#[must_use]
pub fn wrap(level: u8, payload: &[u8], input: &[u8]) -> alloc::vec::Vec<u8> {
    let mut out = alloc::vec::Vec::with_capacity(payload.len() + 18);
    out.extend_from_slice(&header(level));
    out.extend_from_slice(payload);
    out.extend_from_slice(&trailer(crc32(input), input.len() as u32));
    out
}

/// The ten byte gzip header zlib writes when `deflateInit2` is given `15 + 16`.
///
/// `level` is the deflate level, which picks `XFL`; `os` is zlib's `OS_CODE`.
#[must_use]
pub fn header(level: u8) -> [u8; 10] {
    let xfl = match level {
        9 => 2,
        0 | 1 => 4,
        _ => 0,
    };
    [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, xfl, OS_CODE]
}

/// The eight byte trailer: CRC32 and input size, both little endian.
#[must_use]
pub fn trailer(crc: u32, input_size: u32) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&crc.to_le_bytes());
    out[4..].copy_from_slice(&input_size.to_le_bytes());
    out
}

/// zlib's `OS_CODE` for the build the reference links. `3` is Unix.
pub const OS_CODE: u8 = 3;

/// CRC32 with zlib's polynomial, computed the way zlib's `crc32()` does.
///
/// The table is the reflected `0xEDB88320` one; the value is defined by the polynomial, not by the
/// table's slicing, so any correct implementation agrees with `crc32()` byte for byte.
const POLYNOMIAL: u32 = 0xedb8_8320;

const fn make_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ POLYNOMIAL
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

static TABLE: [u32; 256] = make_table();

/// zlib's `crc32(0, buf, len)`.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc = TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

/// The same checksum, kept across calls the way `deflate()` keeps it in `s->check`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Crc32 {
    state: u32,
}

impl Crc32 {
    #[must_use]
    pub fn new() -> Self {
        Self { state: 0 }
    }

    /// Continue the checksum. `deflate()` calls `crc32(s->check, ...)` with the previous value, so
    /// that is what this does - but it has to un-invert the stored value first, because `crc32()`
    /// returns the finalised one.
    pub fn update(&mut self, data: &[u8]) {
        let mut crc = self.state ^ 0xffff_ffff;
        for &byte in data {
            crc = TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
        }
        self.state = crc ^ 0xffff_ffff;
    }

    #[must_use]
    pub fn finish(self) -> u32 {
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The headers the reference wrote, measured on `--format=gzip` at four levels:
    /// `XFL` is `04` at level 1, `00` at 3 and 6, `02` at 9, and `OS` is always `03`.
    #[test]
    fn the_header_is_the_one_the_reference_writes() {
        assert_eq!(header(1), [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0x04, 0x03]);
        assert_eq!(header(3), [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0x00, 0x03]);
        assert_eq!(header(6), [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0x00, 0x03]);
        assert_eq!(header(9), [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0x02, 0x03]);
    }

    /// The three standard CRC32 vectors, which are what `crc32()` in zlib returns for them.
    #[test]
    fn crc32_matches_the_published_vectors() {
        assert_eq!(crc32(b""), 0x0000_0000);
        assert_eq!(crc32(b"a"), 0xe8b7_be43);
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    /// Feeding the same bytes in two calls gives the checksum of feeding them at once, which is
    /// what `deflate()` relies on for the chunked `FIO_compressGzFrame` loop.
    #[test]
    fn crc32_continues_across_calls() {
        let whole = crc32(b"123456789");
        let mut split = Crc32::new();
        split.update(b"1234");
        split.update(b"56789");
        assert_eq!(split.finish(), whole);
    }

    #[test]
    fn the_trailer_is_little_endian() {
        assert_eq!(
            trailer(0x0102_0304, 0x0506_0708),
            [0x04, 0x03, 0x02, 0x01, 0x08, 0x07, 0x06, 0x05]
        );
    }
}
