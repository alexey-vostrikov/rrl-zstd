//! Reading gzip: zlib's `inflate`, and the gzip container around it.
//!
//! The reference does not implement gzip itself either: `FIO_decompressGzFrame` calls
//! `inflateInit2(15 + 16)` - a 32 KiB window, gzip only - and zlib parses the member header,
//! inflates the deflate stream, and checks the CRC32 and the size in the trailer. So this is a port
//! of `inflate.c` (plus `inftrees.c`, in [`tables`]), not a reading of the format description.
//!
//! What the port keeps is the *set of streams it accepts*. zlib's decoder is written as a state
//! machine so it can stop and resume on a partial input; the input here is a slice, so the states
//! collapse into straight-line code. What does not collapse is the checking: every rejection zlib
//! makes - an over-subscribed code, a repeated length with nothing to repeat, a distance reaching
//! further back than the output, a checksum that disagrees - is an error here too, with the same
//! message text. A decoder that decoded only well-formed input would pass every round trip and
//! still be a different decoder.
//!
//! Deliberately not ported: the incremental states (`Z_BLOCK`, `Z_TREES`, dictionary resumption),
//! `inflate_fast`'s 32-bit shortcut path (it changes speed, not results), and the zlib wrapper
//! (`wrap = 15`, Adler-32): the only container the reference asks for is gzip.

mod tables;

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use tables::{Code, Kind, Table};

#[cfg(feature = "std")]
use std::error::Error as StdError;

/// The gzip magic, first two bytes of a member.
pub const MAGIC: [u8; 2] = [0x1f, 0x8b];

/// The permutation the dynamic-block header uses to send code lengths, `inflate.c`'s `order`.
const ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// What can go wrong reading a gzip member.
///
/// The names follow zlib's `strm->msg` strings, because those are what the reference prints when
/// `inflate` returns `Z_DATA_ERROR`; a caller switching on the error gets the same distinctions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// `incorrect header check`: not a gzip member.
    IncorrectHeader,
    /// `unknown compression method`: the CM byte is not deflate.
    UnknownMethod { method: u8 },
    /// `unknown header flags set`: a reserved FLG bit.
    UnknownFlags { flags: u16 },
    /// `header crc mismatch`: `FHCRC` disagrees with the header.
    HeaderCrc { stored: u16, calculated: u16 },
    /// `invalid block type`: BTYPE is 3.
    InvalidBlockType,
    /// `invalid stored block lengths`: `LEN` and `NLEN` are not complements.
    InvalidStoredLengths,
    /// `too many length or distance symbols`: more than 286 + 30 in the header.
    TooManySymbols { lengths: usize, distances: usize },
    /// `invalid code lengths set`: the code-length code is not a valid Huffman code.
    InvalidCodeLengths,
    /// `invalid bit length repeat`: a repeat with nothing before it, or past the end.
    InvalidBitLengthRepeat,
    /// `invalid code -- missing end-of-block`: symbol 256 has length zero.
    MissingEndOfBlock,
    /// `invalid literal/lengths set`.
    InvalidLengths,
    /// `invalid distances set`.
    InvalidDistances,
    /// `invalid literal/length code`: a code the table marks invalid.
    InvalidLengthCode,
    /// `invalid distance code`.
    InvalidDistanceCode,
    /// `invalid distance too far back`: the match reaches before the start of the output.
    DistanceTooFarBack { distance: usize, produced: usize },
    /// `incorrect data check`: the trailer's CRC32 disagrees.
    IncorrectDataCheck { stored: u32, calculated: u32 },
    /// `incorrect length check`: the trailer's ISIZE disagrees.
    IncorrectLengthCheck { stored: u32, calculated: u32 },
    /// zlib's `Z_BUF_ERROR`, which the reference prints as `premature gz end`.
    UnexpectedEof,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The reference does not print zlib's message strings: `FIO_decompressGzFrame` prints
        // `inflate error %d` for any `Z_DATA_ERROR` and `premature gz end` for `Z_BUF_ERROR`. So the
        // first part of each line is exactly what the reference prints; the parenthetical detail is
        // this crate's, and it is what makes the failure diagnosable.
        if matches!(self, Self::UnexpectedEof) {
            return f.write_str("premature gz end");
        }
        f.write_str("inflate error -3")?;
        f.write_str(" (")?;
        match self {
            Self::IncorrectHeader => f.write_str("incorrect header check")?,
            Self::UnknownMethod { method } => {
                write!(f, "unknown compression method {method}")?;
            }
            Self::UnknownFlags { flags } => write!(f, "unknown header flags set {flags:#06x}")?,
            Self::HeaderCrc { stored, calculated } => write!(
                f,
                "header crc mismatch: stored {stored:#06x}, header is {calculated:#06x}"
            )?,
            Self::InvalidBlockType => f.write_str("invalid block type")?,
            Self::InvalidStoredLengths => f.write_str("invalid stored block lengths")?,
            Self::TooManySymbols { lengths, distances } => write!(
                f,
                "too many length or distance symbols ({lengths} + {distances})"
            )?,
            Self::InvalidCodeLengths => f.write_str("invalid code lengths set")?,
            Self::InvalidBitLengthRepeat => f.write_str("invalid bit length repeat")?,
            Self::MissingEndOfBlock => f.write_str("invalid code -- missing end-of-block")?,
            Self::InvalidLengths => f.write_str("invalid literal/lengths set")?,
            Self::InvalidDistances => f.write_str("invalid distances set")?,
            Self::InvalidLengthCode => f.write_str("invalid literal/length code")?,
            Self::InvalidDistanceCode => f.write_str("invalid distance code")?,
            Self::DistanceTooFarBack { distance, produced } => write!(
                f,
                "invalid distance too far back ({distance} > {produced} produced)"
            )?,
            Self::IncorrectDataCheck { stored, calculated } => write!(
                f,
                "incorrect data check: stored {stored:#010x}, data is {calculated:#010x}"
            )?,
            Self::IncorrectLengthCheck { stored, calculated } => write!(
                f,
                "incorrect length check: stored {stored}, decoded {calculated}"
            )?,
            Self::UnexpectedEof => unreachable!("handled above"),
        }
        f.write_str(")")
    }
}

#[cfg(feature = "std")]
impl StdError for Error {}

/// Whether `bytes` starts with the gzip magic, for the CLI's format detection.
#[must_use]
pub fn starts_with_frame(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == MAGIC[0] && bytes[1] == MAGIC[1]
}

/// Decode every gzip member in `input`, concatenating their contents.
///
/// Members are independent - each has its own header, deflate stream and trailer - and the
/// reference decodes a file of them, so this loops until the input is used up.
///
/// # Errors
///
/// Returns [`Error`] for a damaged member: the same conditions zlib reports as `Z_DATA_ERROR`.
pub fn decompress(input: &[u8]) -> Result<Vec<u8>, Error> {
    // No input at all is not an empty member: the reference rejects an empty source with
    // `unexpected end of file` before it ever looks at a magic number (`fileio.c`, the frame loop),
    // and zlib's `inflate` would answer `Z_BUF_ERROR` for the same reason.
    if input.is_empty() {
        return Err(Error::UnexpectedEof);
    }
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset < input.len() {
        let (decoded, consumed) = decompress_member(&input[offset..])?;
        out.extend_from_slice(&decoded);
        offset += consumed;
    }
    Ok(out)
}

/// One member: header, deflate stream, trailer. Returns its content and how many bytes it took.
fn decompress_member(input: &[u8]) -> Result<(Vec<u8>, usize), Error> {
    let mut bits = Bits::new(input);
    read_header(&mut bits)?;

    let mut out = Vec::new();
    inflate_stream(&mut bits, &mut out)?;

    // The trailer is byte-aligned: zlib's `BYTEBITS()` before `CHECK`.
    bits.align();
    let stored_crc = bits.take(32)?;
    let stored_size = bits.take(32)?;
    let calculated_crc = crate::encoding::gzip::crc32(&out);
    if stored_crc != calculated_crc {
        return Err(Error::IncorrectDataCheck {
            stored: stored_crc,
            calculated: calculated_crc,
        });
    }
    let calculated_size = out.len() as u32;
    if stored_size != calculated_size {
        return Err(Error::IncorrectLengthCheck {
            stored: stored_size,
            calculated: calculated_size,
        });
    }

    // `pos` is where the next member starts; `stream_pos` subtracts the bytes still held in the
    // bit buffer, which after a 32-bit field is a whole number of bytes.
    Ok((out, bits.stream_pos()))
}

/// `inflate`'s `HEAD`..`HCRC`: the gzip member header.
fn read_header(bits: &mut Bits<'_>) -> Result<(), Error> {
    // RFC 1952 and `inflate.c`'s `CRC2(state->check, hold)` both start the header checksum at the
    // magic: it covers every header byte before the CRC16, not just the ones after the magic.
    let start = bits.stream_pos();
    if bits.take(16)? != u32::from(u16::from_le_bytes(MAGIC)) {
        return Err(Error::IncorrectHeader);
    }
    // `CM` in the low byte, `FLG` in the high one - the same packing `inflate.c` calls `flags`.
    let flags = bits.take(16)?;
    let method = (flags & 0xff) as u8;
    if method != 8 {
        return Err(Error::UnknownMethod { method });
    }
    if flags & 0xe000 != 0 {
        return Err(Error::UnknownFlags {
            flags: flags as u16,
        });
    }
    bits.take(32)?; // MTIME
    bits.take(16)?; // XFL, OS

    if flags & 0x0400 != 0 {
        // FEXTRA
        let length = bits.take(16)?;
        for _ in 0..length {
            bits.take(8)?;
        }
    }
    if flags & 0x0800 != 0 {
        // FNAME, zero terminated
        while bits.take(8)? != 0 {}
    }
    if flags & 0x1000 != 0 {
        // FCOMMENT, zero terminated
        while bits.take(8)? != 0 {}
    }
    if flags & 0x0200 != 0 {
        // FHCRC: the low 16 bits of the header's CRC32, checked against what was read.
        let crc_position = bits.stream_pos();
        let stored = bits.take(16)? as u16;
        let calculated =
            (crate::encoding::gzip::crc32(input_slice(bits, start, crc_position)) & 0xffff) as u16;
        if stored != calculated {
            return Err(Error::HeaderCrc { stored, calculated });
        }
    }
    Ok(())
}

/// The bytes `[start, end)` of the input the bit reader is working on.
///
/// The reader owns its slice, so this is a plain index - kept as a function only so the header
/// check reads as what it is rather than as arithmetic on a struct field.
fn input_slice<'a>(bits: &Bits<'a>, start: usize, end: usize) -> &'a [u8] {
    &bits.data[start..end]
}

/// The deflate stream: blocks until the last one, as `inflate`'s `TYPE`/`TYPEDO` do.
fn inflate_stream(bits: &mut Bits<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
    loop {
        let last = bits.take(1)? == 1;
        match bits.take(2)? {
            0 => {
                // Stored: byte-aligned, a length, its complement, and that many raw bytes.
                bits.align();
                let length = bits.take(16)?;
                let complement = bits.take(16)?;
                if length != (!complement & 0xffff) {
                    return Err(Error::InvalidStoredLengths);
                }
                for _ in 0..length {
                    out.push(bits.take(8)? as u8);
                }
            }
            1 => {
                let (length_code, distance_code) = fixed_tables()?;
                inflate_codes(bits, out, &length_code, &distance_code)?;
            }
            2 => {
                let (length_code, distance_code) = dynamic_tables(bits)?;
                inflate_codes(bits, out, &length_code, &distance_code)?;
            }
            _ => return Err(Error::InvalidBlockType),
        }
        if last {
            return Ok(());
        }
    }
}

/// `fixedtables`: the codes RFC 1951 fixes, built through the same table builder.
///
/// zlib builds them once per stream and caches; here they are rebuilt per block. That is a speed
/// difference only - the tables are a pure function of constants - and it keeps the code free of
/// interior mutability.
fn fixed_tables() -> Result<(Table, Table), Error> {
    let mut lengths = vec![8u16; 288];
    for length in lengths.iter_mut().take(256).skip(144) {
        *length = 9;
    }
    for length in lengths.iter_mut().take(280).skip(256) {
        *length = 7;
    }
    let length_code = tables::build(Kind::Lens, &lengths, 9).map_err(|()| Error::InvalidLengths)?;
    // Thirty two five-bit codes fill the whole table; symbols 30 and 31 carry `DEXT`'s 64 marker,
    // so they decode as invalid distances. That is what `inffixed.h` stores as its two `{64,5,0}`
    // entries - building the table from 30 codes instead would leave two slots defaulted to a
    // distance of zero, which is not an error at all.
    let distances = vec![5u16; 32];
    let distance_code =
        tables::build(Kind::Dists, &distances, 5).map_err(|()| Error::InvalidDistances)?;
    Ok((length_code, distance_code))
}

/// `inflate.c`'s `TABLE`..`CODELENS`: read the dynamic block's two Huffman codes.
fn dynamic_tables(bits: &mut Bits<'_>) -> Result<(Table, Table), Error> {
    let nlen = bits.take(5)? as usize + 257;
    let ndist = bits.take(5)? as usize + 1;
    let ncode = bits.take(4)? as usize + 4;
    if nlen > 286 || ndist > 30 {
        return Err(Error::TooManySymbols {
            lengths: nlen,
            distances: ndist,
        });
    }

    let mut lens = [0u16; 286 + 30];
    for &position in ORDER.iter().take(ncode) {
        lens[position] = bits.take(3)? as u16;
    }
    let code_length_code =
        tables::build(Kind::Codes, &lens[..19], 7).map_err(|()| Error::InvalidCodeLengths)?;

    let mut have = 0usize;
    let total = nlen + ndist;
    while have < total {
        let entry = decode(bits, &code_length_code)?;
        if entry.val < 16 {
            lens[have] = entry.val;
            have += 1;
            continue;
        }
        let (value, repeat) = match entry.val {
            16 => {
                if have == 0 {
                    return Err(Error::InvalidBitLengthRepeat);
                }
                (lens[have - 1], 3 + bits.take(2)? as usize)
            }
            17 => (0, 3 + bits.take(3)? as usize),
            18 => (0, 11 + bits.take(7)? as usize),
            _ => return Err(Error::InvalidBitLengthRepeat),
        };
        if have + repeat > total {
            return Err(Error::InvalidBitLengthRepeat);
        }
        for _ in 0..repeat {
            lens[have] = value;
            have += 1;
        }
    }

    if lens[256] == 0 {
        return Err(Error::MissingEndOfBlock);
    }

    let length_code =
        tables::build(Kind::Lens, &lens[..nlen], 9).map_err(|()| Error::InvalidLengths)?;
    let distance_code =
        tables::build(Kind::Dists, &lens[nlen..total], 6).map_err(|()| Error::InvalidDistances)?;
    Ok((length_code, distance_code))
}

/// The decoding loop: literals, lengths with their distance, until the end-of-block symbol.
fn inflate_codes(
    bits: &mut Bits<'_>,
    out: &mut Vec<u8>,
    length_code: &Table,
    distance_code: &Table,
) -> Result<(), Error> {
    loop {
        let entry = decode(bits, length_code)?;
        if entry.op == 0 {
            out.push(entry.val as u8);
            continue;
        }
        // 96 is end-of-block; the `& 32` test comes first because 96 has both bits set.
        if entry.op & 32 != 0 {
            return Ok(());
        }
        if entry.op & 64 != 0 {
            return Err(Error::InvalidLengthCode);
        }
        let mut length = usize::from(entry.val);
        let extra = u32::from(entry.op & 15);
        if extra > 0 {
            length += bits.take(extra)? as usize;
        }

        let entry = decode(bits, distance_code)?;
        if entry.op & 64 != 0 {
            return Err(Error::InvalidDistanceCode);
        }
        let mut distance = usize::from(entry.val);
        let extra = u32::from(entry.op & 15);
        if extra > 0 {
            distance += bits.take(extra)? as usize;
        }

        if distance > out.len() {
            return Err(Error::DistanceTooFarBack {
                distance,
                produced: out.len(),
            });
        }
        copy_match(out, distance, length);
    }
}

/// Copy a match, repeating forwards when the source and destination overlap.
///
/// This is the one place where the format's semantics and `memcpy` disagree: LZ4 and deflate both
/// mean "repeat the `distance` bytes before the write position", so a match longer than the distance
/// has to see its own output. `extend_from_within` is a memmove and would copy backwards on overlap,
/// so the copy is done in chunks no longer than the distance, doubling each time - which keeps a
/// run-length match at `log2` copies rather than one per byte.
fn copy_match(out: &mut Vec<u8>, distance: usize, length: usize) {
    debug_assert!(distance > 0 && distance <= out.len());
    let first = distance.min(length);
    let start = out.len() - distance;
    out.extend_from_within(start..start + first);
    let mut filled = first;
    while filled < length {
        let chunk = filled.min(length - first - (filled - first));
        let start = out.len() - filled;
        out.extend_from_within(start..start + chunk);
        filled += chunk;
    }
}

/// One table lookup, with the sub-table hop `inflate.c` does when the root entry points deeper.
fn decode(bits: &mut Bits<'_>, table: &Table) -> Result<Code, Error> {
    let root_bits = table.bits;
    bits.need(root_bits)?;
    let mut entry = table.entries[(bits.hold & ((1u64 << root_bits) - 1)) as usize];
    if entry.op != 0 && entry.op & 0xf0 == 0 {
        // A sub-table: the low `root_bits` chose it, the next `entry.op` bits choose inside it.
        let last = entry;
        let total = u32::from(last.bits) + u32::from(last.op);
        bits.need(total)?;
        let offset = ((bits.hold >> last.bits) & ((1u64 << last.op) - 1)) as usize;
        entry = table.entries[usize::from(last.val) + offset];
        bits.drop(u32::from(last.bits));
    }
    bits.drop(u32::from(entry.bits));
    Ok(entry)
}

/// The deflate bit stream: little endian, least significant bit first, read into a 64-bit hold.
struct Bits<'a> {
    data: &'a [u8],
    /// Next byte to load into `hold`.
    pos: usize,
    hold: u64,
    /// Bits valid in `hold`.
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            hold: 0,
            count: 0,
        }
    }

    /// Make at least `n` bits available, or report the input as short.
    fn need(&mut self, n: u32) -> Result<(), Error> {
        while self.count < n {
            let byte = *self.data.get(self.pos).ok_or(Error::UnexpectedEof)?;
            self.hold |= u64::from(byte) << self.count;
            self.count += 8;
            self.pos += 1;
        }
        Ok(())
    }

    /// Read `n` bits, least significant first.
    fn take(&mut self, n: u32) -> Result<u32, Error> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let value = (self.hold & ((1u64 << n) - 1)) as u32;
        self.drop(n);
        Ok(value)
    }

    fn drop(&mut self, n: u32) {
        self.hold >>= n;
        self.count -= n;
    }

    /// `BYTEBITS()`: discard the rest of the current byte.
    fn align(&mut self) {
        let extra = self.count & 7;
        self.drop(extra);
    }

    /// How many bytes of the input have been consumed.
    ///
    /// `pos` counts bytes loaded into `hold`, so the bytes still held are not consumed yet. After a
    /// byte-aligned field `count` is a multiple of 8 and the subtraction is exact.
    fn stream_pos(&self) -> usize {
        self.pos - (self.count / 8) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compress_gzip(payload: &[u8], level: u8) -> Vec<u8> {
        crate::encoding::deflate::Deflater::new(i32::from(level))
            .unwrap()
            .compress(payload)
    }

    fn gzip_round_trip(payload: &[u8], level: u8) {
        let compressed = crate::encoding::deflate::Deflater::new(i32::from(level))
            .unwrap()
            .compress(payload);
        let member = crate::encoding::gzip::wrap(level, &compressed, payload);
        assert_eq!(payload, decompress(&member).unwrap().as_slice());
    }

    #[test]
    fn our_gzip_round_trips_at_every_level() {
        let payload: Vec<u8> = b"the quick brown fox jumps over the lazy dog\n".repeat(40);
        for level in 1..=9u8 {
            gzip_round_trip(&payload, level);
        }
    }

    #[test]
    fn an_empty_payload_round_trips() {
        gzip_round_trip(b"", 6);
    }

    #[test]
    fn incompressible_data_round_trips_through_stored_blocks() {
        // Deterministic noise: deflate falls back to stored blocks, which exercise the
        // LEN/NLEN path and the byte alignment around it.
        let payload: Vec<u8> = (0..40_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        gzip_round_trip(&payload, 1);
    }

    #[test]
    fn two_members_are_both_decoded() {
        let first = b"first".as_slice();
        let second = b"second".as_slice();
        let mut bytes = crate::encoding::gzip::wrap(6, &compress_gzip(first, 6), first);
        bytes.extend_from_slice(&crate::encoding::gzip::wrap(
            6,
            &compress_gzip(second, 6),
            second,
        ));
        assert_eq!(b"firstsecond", decompress(&bytes).unwrap().as_slice());
    }

    #[test]
    fn a_damaged_trailer_crc_is_refused() {
        let payload = b"checksummed".as_slice();
        let mut member = crate::encoding::gzip::wrap(6, &compress_gzip(payload, 6), payload);
        let last = member.len() - 8;
        member[last] ^= 0xff;
        assert!(matches!(
            decompress(&member),
            Err(Error::IncorrectDataCheck { .. })
        ));
    }

    #[test]
    fn a_damaged_trailer_size_is_refused() {
        let payload = b"sized".as_slice();
        let mut member = crate::encoding::gzip::wrap(6, &compress_gzip(payload, 6), payload);
        let last = member.len() - 4;
        member[last] ^= 0x01;
        assert!(matches!(
            decompress(&member),
            Err(Error::IncorrectLengthCheck { .. })
        ));
    }

    #[test]
    fn a_truncated_member_is_refused() {
        let payload = b"truncate me".as_slice();
        let member = crate::encoding::gzip::wrap(6, &compress_gzip(payload, 6), payload);
        for cut in [1usize, 5, 12, 20] {
            let shortened = &member[..member.len() - cut];
            assert!(decompress(shortened).is_err(), "cut by {} decoded", cut);
        }
    }

    #[test]
    fn not_a_member_is_refused() {
        assert!(matches!(
            decompress(b"\x1f\x8b\x00\x00\0\0\0\0\0\0"),
            Err(Error::UnknownMethod { .. })
        ));
        assert!(matches!(
            decompress(b"\x00\x00"),
            Err(Error::IncorrectHeader)
        ));
    }

    #[test]
    fn the_magic_is_recognised() {
        assert!(starts_with_frame(b"\x1f\x8b"));
        assert!(!starts_with_frame(b"\x1f"));
        assert!(!starts_with_frame(b"\x28\xb5"));
    }
}
