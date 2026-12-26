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
