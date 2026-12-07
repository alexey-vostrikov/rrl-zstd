//! Reading lz4 frames: `LZ4_decompress_generic` from lz4 1.10.0, plus the frame container.
//!
//! The encoder in [`crate::encoding::lz4`] writes what `FIO_compressLz4Frame` writes; this is the
//! other direction, and it exists because a codec that can write but not read is half a codec: `-d`
//! on our own frame used to fail with `BadMagicNumber`, and every upstream test that checks a
//! compressor by round-tripping it was out of reach.
//!
//! The block decoder follows the reference's structure rather than the format description, because
//! the two differ where it matters for acceptance. The format says a block is a sequence of
//! (literals, offset, match); `LZ4_decompress_generic` additionally enforces the *parsing
//! restrictions* that let a decoder copy in fixed-size chunks:
//!
//! - the block ends with at least 5 literal bytes (`LASTLITERALS`),
//! - no sequence starts within the last 12 bytes (`MFLIMIT`),
//! - a match may not end within the last 5 bytes.
//!
//! Those are what make a wild copy legal in C. Here there is no wild copy - every write is bounds
//! checked - but the restrictions are still *checked* rather than ignored, since a stream that
//! violates them is not the reference's output and accepting it would hide an encoder bug.
//!
//! Two deliberate differences from the C, both on inputs the reference never produces:
//!
//! - an offset of zero is an error instead of reading uninitialised memory,
//! - every length addition is checked instead of relying on pointer arithmetic wrapping.
//!
//! Both are covered by tests, and neither changes the result for a stream the compressor wrote.

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

#[cfg(feature = "std")]
use std::error::Error as StdError;

/// The frame magic, little endian on the wire.
pub const MAGIC: [u8; 4] = [0x04, 0x22, 0x4d, 0x18];
/// The legacy frame magic (`LZ4IO_MAGICNUMBER`): blocks of at most 8 MiB, no header, no checksums.
pub const LEGACY_MAGIC: [u8; 4] = [0x02, 0x21, 0x4c, 0x18];
/// `LZ4IO_setBlockSizeID`'s ceiling for the legacy format.
const LEGACY_BLOCK_SIZE: usize = 8 * 1024 * 1024;
/// `LZ4_DISTANCE_MAX + 1`: the longest dictionary a frame carries between blocks.
const HISTORY_SIZE: usize = 64 * 1024;

/// `LZ4_MATCH_MIN_LENGTH`.
const MINMATCH: usize = 4;
/// `MFLIMIT`: no sequence starts closer than this to the end of the block.
const MFLIMIT: usize = 12;
/// `LASTLITERALS`: the block ends with at least this many literal bytes.
const LASTLITERALS: usize = 5;
/// `MATCH_SAFEGUARD_DISTANCE` = `2 * WILDCOPYLENGTH - MINMATCH`.
const MATCH_SAFEGUARD_DISTANCE: usize = 12;
/// The size of the offset field: `2 + 1 + LASTLITERALS`, the reservation the last sequence needs.
const LAST_SEQUENCE_RESERVE: usize = 2 + 1 + LASTLITERALS;
/// Bits of literal length in a token.
const RUN_MASK: usize = 15;
/// Bits of match length in a token.
const ML_MASK: usize = 15;

/// What can go wrong reading an lz4 frame.
///
/// The reference reports a negative count from `LZ4_decompress_safe` and an `LZ4F_errorCode_t`
/// from the frame layer; both are numbers a caller has to look up. These are named instead, and
/// each one is raised from the same condition the C checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The input ended in the middle of a header, a block, or a sequence.
    TruncatedInput { at: usize },
    /// The input does not start with a magic this understands.
    NotAFrame { magic: u32 },
    /// A sequence asked for output beyond the buffer the caller supplied.
    OutputTooSmall { needed: usize, capacity: usize },
    /// An offset reached further back than the block plus its dictionary.
    OffsetOutsideBuffers { offset: usize, available: usize },
    /// The block's last bytes are not literals, or a length ran past the input.
    Malformed,
    /// The frame header's version field is not 1, or a reserved bit is set.
    InvalidHeader { flg: u8, bd: u8 },
    /// The header checksum byte does not match the header it covers.
    HeaderChecksum { stored: u8, calculated: u8 },
    /// A block's checksum does not match its contents.
    BlockChecksum { stored: u32, calculated: u32 },
    /// The frame's content checksum does not match the decoded content.
    ContentChecksum { stored: u32, calculated: u32 },
    /// `Frame_Content_Size` disagrees with what the blocks decoded to.
    ContentSizeMismatch { stored: u64, decoded: u64 },
    /// A dictionary id was asked for, and this crate has no lz4 dictionaries.
    DictionaryNotSupported { id: u32 },
    /// A block announced a size larger than the frame's declared maximum.
    BlockTooLarge { size: usize, maximum: usize },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedInput { at } => write!(f, "lz4: input ended at byte {at}"),
            Self::NotAFrame { magic } => write!(f, "lz4: not an lz4 frame (magic {magic:#010x})"),
            Self::OutputTooSmall { needed, capacity } => write!(
                f,
                "lz4: a sequence needs {needed} bytes of output, the buffer holds {capacity}"
            ),
            Self::OffsetOutsideBuffers { offset, available } => write!(
                f,
                "lz4: match offset {offset} reaches past the {available} bytes available"
            ),
            Self::Malformed => write!(
                f,
                "lz4: malformed block (a sequence starts too close to the end, or a length \
                 overruns the input)"
            ),
            Self::InvalidHeader { flg, bd } => {
                write!(
                    f,
                    "lz4: invalid frame header (FLG {flg:#010b}, BD {bd:#010b})"
                )
            }
            Self::HeaderChecksum { stored, calculated } => write!(
                f,
                "lz4: header checksum mismatch: frame stores {stored:#04x}, header is \
                 {calculated:#04x}"
            ),
            Self::BlockChecksum { stored, calculated } => write!(
                f,
                "lz4: block checksum mismatch: frame stores {stored:#010x}, block is \
                 {calculated:#010x}"
            ),
            Self::ContentChecksum { stored, calculated } => write!(
                f,
                "lz4: content checksum mismatch: frame stores {stored:#010x}, content is \
                 {calculated:#010x}"
            ),
            Self::ContentSizeMismatch { stored, decoded } => write!(
                f,
                "lz4: frame announces {stored} bytes, the blocks decode to {decoded}"
            ),
            Self::DictionaryNotSupported { id } => write!(
                f,
                "lz4: dictionary {id} is needed and this crate has no lz4 dictionaries"
            ),
            Self::BlockTooLarge { size, maximum } => write!(
                f,
                "lz4: block of {size} bytes exceeds the frame's maximum of {maximum}"
            ),
        }
    }
}

#[cfg(feature = "std")]
impl StdError for Error {}

/// Whether `bytes` starts with an lz4 magic - a frame, a skippable frame, or a legacy frame.
///
/// The CLI asks this before choosing a decoder, the way `FIO_determineCompressedFormat` does. A
/// four-byte prefix is enough: all three magics differ in their first byte.
#[must_use]
pub fn starts_with_frame(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
    magic == MAGIC || magic == LEGACY_MAGIC || is_skippable_magic(&magic)
}

/// `LZ4IO_isSkippableMagicNumber`: `0x184D2A50`..`0x184D2A5F`, little endian.
fn is_skippable_magic(magic: &[u8; 4]) -> bool {
    magic[1..] == [0x2a, 0x4d, 0x18] && (0x50..=0x5f).contains(&magic[0])
}

/// `LZ4_decompress_safe`: one block, no dictionary.
///
/// Writes into `dst` and returns how many bytes it wrote. `dst` may be larger than the block; the
/// caller keeps the first `n`.
///
/// # Errors
///
/// Returns [`Error`] when the block is truncated, violates the parsing restrictions, or would write
/// past `dst`.
pub fn decompress_block(src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
    decompress_block_inner(src, dst, &[])
}

/// `LZ4_decompress_safe_forceExtDict`: one block whose matches may reach into `dict`.
///
/// `dict` is the history the frame carried across a block boundary - at most 64 KiB, the previous
/// block's tail. A match that starts inside it is `offset > bytes decoded so far`.
///
/// # Errors
///
/// Same as [`decompress_block`].
pub fn decompress_block_using_dict(
    src: &[u8],
    dst: &mut [u8],
    dict: &[u8],
) -> Result<usize, Error> {
    decompress_block_inner(src, dst, dict)
}

/// The generic decoder behind the two entry points, with the dictionary as a slice rather than a
/// pair of pointers.
fn decompress_block_inner(src: &[u8], dst: &mut [u8], dict: &[u8]) -> Result<usize, Error> {
    let iend = src.len();
    let oend = dst.len();

    // `if (outputSize==0)`: an empty block is encoded as the single byte 0, anything else is a
    // block that would have to write somewhere.
    if oend == 0 {
        return if iend == 1 && src[0] == 0 {
            Ok(0)
        } else {
            Err(Error::OutputTooSmall {
                needed: 1,
                capacity: 0,
            })
        };
    }
    if iend == 0 {
        return Err(Error::TruncatedInput { at: 0 });
    }

    let dict_size = dict.len();
    let mut ip = 0usize;
    let mut op = 0usize;

    loop {
        let token = *src.get(ip).ok_or(Error::TruncatedInput { at: ip })?;
        ip += 1;

        let mut length = usize::from(token >> 4);
        if length == RUN_MASK {
            // `read_variable_length(&ip, iend - RUN_MASK, 1)`: the literal-length chain must end
            // before the last 15 bytes, which the final literal run and the restrictions reserve.
            let extra = read_length(src, &mut ip, iend.saturating_sub(RUN_MASK), true)?;
            length = length.checked_add(extra).ok_or(Error::Malformed)?;
        }

        let literals_end = ip.checked_add(length).ok_or(Error::Malformed)?;
        let after_literals = op.checked_add(length).ok_or(Error::Malformed)?;

        // The last sequence is the one that cannot be followed by an offset: either the output is
        // about to run out of `MFLIMIT` room, or the input has fewer than `2 + 1 + LASTLITERALS`
        // bytes left. From there the only legal shape is "the rest of the input is literals".
        if after_literals + MFLIMIT > oend || literals_end + LAST_SEQUENCE_RESERVE > iend {
            if literals_end != iend || after_literals > oend {
                return Err(Error::Malformed);
            }
            dst[op..after_literals].copy_from_slice(&src[ip..literals_end]);
            return Ok(after_literals);
        }

        dst[op..after_literals].copy_from_slice(&src[ip..literals_end]);
        ip = literals_end;
        op = after_literals;

        // The offset is little endian and may not be zero. The reference's `match = op - offset`
        // lands before the block for `offset > op`; there it is a dictionary read, which the
        // frame layer only has when blocks are linked.
        let offset = usize::from(u16::from_le_bytes([src[ip], src[ip + 1]]));
        ip += 2;

        let mut match_length = usize::from(token & (ML_MASK as u8));
        if match_length == ML_MASK {
            // `read_variable_length(&ip, iend - LASTLITERALS + 1, 0)`: keep the last five bytes for
            // the final literal run.
            let extra = read_length(src, &mut ip, iend.saturating_sub(LASTLITERALS - 1), false)?;
            match_length = match_length.checked_add(extra).ok_or(Error::Malformed)?;
        }
        match_length += MINMATCH;

        let match_end = op.checked_add(match_length).ok_or(Error::Malformed)?;

        if offset == 0 {
            // Deliberately stricter than the C, which would copy from `op` itself (uninitialised
            // output). No compressor emits zero, so this only fires on corrupt input.
            return Err(Error::OffsetOutsideBuffers {
                offset,
                available: op + dict_size,
            });
        }
        if offset > op + dict_size {
            return Err(Error::OffsetOutsideBuffers {
                offset,
                available: op + dict_size,
            });
        }

        if offset > op {
            // The match starts in the dictionary. `dict_start` is where, counted from its front.
            //
            // The reference splits the copy at the boundary: the dictionary part is one memmove,
            // then the rest comes from the block's own beginning, which repeats the pattern.
            if match_end + LASTLITERALS > oend {
                return Err(Error::Malformed);
            }
            let dict_start = dict_size - (offset - op);
            let from_dict = match_length.min(dict_size - dict_start);
            dst[op..op + from_dict].copy_from_slice(&dict[dict_start..dict_start + from_dict]);
            let copied = from_dict;
            if copied < match_length {
                // What is left repeats from the start of the block: the distance is exactly the
                // number of bytes written so far, so the pattern restarts at `dst[0]`.
                let at = op + copied;
                copy_match(dst, at, at, match_length - copied);
            }
            op = match_end;
            continue;
        }

        // A match may not end within the last `LASTLITERALS` bytes; inside the last
        // `MATCH_SAFEGUARD_DISTANCE` it is legal but the copy must stay inside the buffer, which
        // every write here does by construction.
        if match_end + MATCH_SAFEGUARD_DISTANCE > oend && match_end + LASTLITERALS > oend {
            return Err(Error::Malformed);
        }

        copy_match(dst, op, offset, match_length);
        op = match_end;
    }
}

/// Copy `length` bytes from `distance` back, repeating the pattern when the two overlap.
///
/// This is the part a C decoder does with `memcpy` on `offset >= 8` and a hand-written loop below
/// it. `copy_within` is a memmove: it would copy *backwards* on overlap, which is the opposite of
/// what LZ4 means by a match - the pattern has to repeat forwards. So the copy is done in chunks no
/// longer than `distance`, each one from already-written bytes, and the chunk length doubles, which
/// keeps a run-length match (`distance == 1`, length in the megabytes) at `log2` copies instead of
/// one per byte.
fn copy_match(dst: &mut [u8], at: usize, distance: usize, length: usize) {
    debug_assert!(distance > 0 && distance <= at);
    debug_assert!(at + length <= dst.len());

    let first = distance.min(length);
    dst.copy_within(at - distance..at - distance + first, at);
    let mut filled = first;
    while filled < length {
        let chunk = filled.min(length - filled);
        dst.copy_within(at..at + chunk, at + filled);
        filled += chunk;
    }
}

/// `read_variable_length`: a little-endian base-255 chain, the way both lengths are extended.
///
/// `ilimit` is where the input must still be after the last byte read, which is how the reference
/// keeps the final literal run and the trailing restrictions intact. `initial_check` requires the
/// pointer to be below `ilimit` before the first read (the literal case); the match case omits it
/// because the offset was just read.
fn read_length(
    src: &[u8],
    ip: &mut usize,
    ilimit: usize,
    initial_check: bool,
) -> Result<usize, Error> {
    if initial_check && *ip >= ilimit {
        return Err(Error::TruncatedInput { at: *ip });
    }
    let mut length = 0usize;
    loop {
        let byte = *src.get(*ip).ok_or(Error::TruncatedInput { at: *ip })?;
        *ip += 1;
        length = length
            .checked_add(usize::from(byte))
            .ok_or(Error::Malformed)?;
        if *ip > ilimit {
            return Err(Error::TruncatedInput { at: *ip });
        }
        if byte != 255 {
            return Ok(length);
        }
    }
}

/// `LZ4F_decompress` over a whole input: every frame in it, in order.
///
/// The reference decodes a concatenation - `zstd -d` on two frames glued together produces both -
/// so stopping after the first would truncate without saying so. Skippable frames are skipped, as
/// their name says, and a legacy frame is read for compatibility because liblz4 reads it too.
///
/// # Errors
///
/// Returns [`Error`] for a bad magic, a truncated frame, a checksum disagreement, or a block the
/// block decoder refuses.
pub fn decompress(input: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < input.len() {
        let magic = input
            .get(pos..pos + 4)
            .ok_or(Error::TruncatedInput { at: pos })?;
        let word = u32::from_le_bytes([magic[0], magic[1], magic[2], magic[3]]);
        if magic == MAGIC {
            pos = decode_frame(input, pos + 4, &mut out)?;
        } else if magic == LEGACY_MAGIC {
            pos = decode_legacy_frame(input, pos + 4, &mut out)?;
        } else if is_skippable_magic(&[magic[0], magic[1], magic[2], magic[3]]) {
            let size = read_u32(input, pos + 4)? as usize;
            pos = pos
                .checked_add(8)
                .and_then(|start| start.checked_add(size))
                .filter(|end| *end <= input.len())
                .ok_or(Error::TruncatedInput { at: pos + 8 })?;
        } else {
            return Err(Error::NotAFrame { magic: word });
        }
    }
    Ok(out)
}

/// One frame, from `pos` (just past the magic) to just past its content checksum.
fn decode_frame(input: &[u8], mut pos: usize, out: &mut Vec<u8>) -> Result<usize, Error> {
    let header_start = pos;
    let flg = *input.get(pos).ok_or(Error::TruncatedInput { at: pos })?;
    let bd = *input
        .get(pos + 1)
        .ok_or(Error::TruncatedInput { at: pos })?;
    pos += 2;

    // FLG: version 01, block independence, block checksum, content size, content checksum, dict id.
    // The reserved bit is bit 1 and has to be zero; its being set is how a corrupt header is caught
    // before the checksum field, which a corrupt header also breaks.
    let version = flg >> 6;
    let block_independence = flg & 0b0010_0000 != 0;
    let block_checksum = flg & 0b0001_0000 != 0;
    let has_content_size = flg & 0b0000_1000 != 0;
    let content_checksum = flg & 0b0000_0100 != 0;
    let has_dict_id = flg & 0b0000_0001 != 0;
    if version != 1 || flg & 0b0000_0010 != 0 {
        return Err(Error::InvalidHeader { flg, bd });
    }
    // BD: the block maximum size in bits 6..4; bits 7 and 3..0 are reserved.
    let block_size = match (bd >> 4) & 0b111 {
        4 => 64 * 1024,
        5 => 256 * 1024,
        6 => 1024 * 1024,
        7 => 4 * 1024 * 1024,
        _ => return Err(Error::InvalidHeader { flg, bd }),
    };
    if bd & 0b1000_1111 != 0 {
        return Err(Error::InvalidHeader { flg, bd });
    }

    let content_size = if has_content_size {
        let bytes = input
            .get(pos..pos + 8)
            .ok_or(Error::TruncatedInput { at: pos })?;
        pos += 8;
        Some(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    } else {
        None
    };
    let dict_id = if has_dict_id {
        let id = read_u32(input, pos)?;
        pos += 4;
        id
    } else {
        0
    };

    // The header checksum covers everything from FLG to the last optional field, checksum byte
    // excluded, and is its XXH32's second byte.
    let stored = *input.get(pos).ok_or(Error::TruncatedInput { at: pos })?;
    pos += 1;
    let calculated = (xxh32(&input[header_start..pos - 1]) >> 8) as u8;
    if stored != calculated {
        return Err(Error::HeaderChecksum { stored, calculated });
    }
    if dict_id != 0 {
        return Err(Error::DictionaryNotSupported { id: dict_id });
    }

    let content_start = out.len();
    let mut history: Vec<u8> = Vec::new();
    let mut scratch: Vec<u8> = Vec::new();

    loop {
        let size_field = read_u32(input, pos)?;
        pos += 4;
        if size_field == 0 {
            break;
        }
        let stored_raw = size_field & 0x8000_0000 != 0;
        let size = (size_field & 0x7fff_ffff) as usize;
        if size > block_size {
            return Err(Error::BlockTooLarge {
                size,
                maximum: block_size,
            });
        }
        let data = input
            .get(pos..pos + size)
            .ok_or(Error::TruncatedInput { at: pos })?;
        pos += size;

        if stored_raw {
            // Uncompressed: the high bit says so, and the bytes go out as they came in. A raw block
            // still counts as history for the next one.
            out.extend_from_slice(data);
        } else {
            scratch.clear();
            scratch.resize(block_size, 0);
            let decoded = if block_independence || history.is_empty() {
                decompress_block(data, &mut scratch)?
            } else {
                decompress_block_using_dict(data, &mut scratch, &history)?
            };
            out.extend_from_slice(&scratch[..decoded]);
        }

        if block_checksum {
            let stored = read_u32(input, pos)?;
            pos += 4;
            let calculated = xxh32(data);
            if stored != calculated {
                return Err(Error::BlockChecksum { stored, calculated });
            }
        }

        // `LZ4F` keeps at most the last 64 KiB of *this frame* for the next block. Taking it from
        // `out` rather than from the block is what makes a raw block behave the same as a decoded
        // one; bounding it by the frame's own length keeps a short first block from inheriting the
        // tail of the frame before it.
        let in_frame = out.len() - content_start;
        let take = in_frame.min(HISTORY_SIZE);
        history.clear();
        history.extend_from_slice(&out[out.len() - take..]);
    }

    let decoded_size = (out.len() - content_start) as u64;
    if let Some(expected) = content_size {
        if expected != decoded_size {
            return Err(Error::ContentSizeMismatch {
                stored: expected,
                decoded: decoded_size,
            });
        }
    }
    if content_checksum {
        let stored = read_u32(input, pos)?;
        pos += 4;
        let calculated = xxh32(&out[content_start..]);
        if stored != calculated {
            return Err(Error::ContentChecksum { stored, calculated });
        }
    }
    Ok(pos)
}

/// A legacy frame: a run of `(size, block)` with no header, no checksums and independent blocks.
///
/// `LZ4IO_decompressLz4F` reads these when the magic is `0x184C2102`; they predate the frame
/// format and carry nothing but compressed blocks.
fn decode_legacy_frame(input: &[u8], mut pos: usize, out: &mut Vec<u8>) -> Result<usize, Error> {
    let mut scratch = vec![0u8; LEGACY_BLOCK_SIZE];
    loop {
        let size = read_u32(input, pos)? as usize;
        pos += 4;
        if size == 0 {
            return Ok(pos);
        }
        if size > LEGACY_BLOCK_SIZE {
            return Err(Error::BlockTooLarge {
                size,
                maximum: LEGACY_BLOCK_SIZE,
            });
        }
        let data = input
            .get(pos..pos + size)
            .ok_or(Error::TruncatedInput { at: pos })?;
        pos += size;
        let decoded = decompress_block(data, &mut scratch)?;
        out.extend_from_slice(&scratch[..decoded]);
    }
}

/// A little-endian `u32` at `pos`.
fn read_u32(input: &[u8], pos: usize) -> Result<u32, Error> {
    let bytes = input
        .get(pos..pos + 4)
        .ok_or(Error::TruncatedInput { at: pos })?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// `XXH32` with seed 0, which is what every checksum in an lz4 frame is.
fn xxh32(data: &[u8]) -> u32 {
    use core::hash::Hasher;
    let mut hasher = twox_hash::XxHash32::with_seed(0);
    hasher.write(data);
    hasher.finish() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block made of literal bytes only: token with the length in the high nibble (and a 255-chain
    /// when she needs it), then the bytes. Valid by construction - it ends with literals and no
    /// sequence starts near the end.
    fn literal_only(bytes: &[u8]) -> Vec<u8> {
        let mut block = Vec::new();
        let len = bytes.len();
        if len >= RUN_MASK {
            block.push((RUN_MASK as u8) << 4);
            let mut rest = len - RUN_MASK;
            while rest >= 255 {
                block.push(255);
                rest -= 255;
            }
            block.push(rest as u8);
        } else {
            block.push((len as u8) << 4);
        }
        block.extend_from_slice(bytes);
        block
    }

    #[test]
    fn a_literal_only_block_round_trips() {
        let input = b"the quick brown fox jumps over the lazy dog, and then some more text";
        let block = literal_only(input);
        let mut out = vec![0u8; input.len()];
        assert_eq!(Ok(input.len()), decompress_block(&block, &mut out));
        assert_eq!(input, out.as_slice());
    }

    #[test]
    fn an_empty_block_is_the_single_zero_byte() {
        let mut out = [0u8; 1];
        assert_eq!(Ok(0), decompress_block(&[0], &mut out));
        // Empty input is not the empty block.
        assert!(decompress_block(&[], &mut out).is_err());
        // And a size-zero output buffer only accepts the empty block.
        assert_eq!(Ok(0), decompress_block(&[0], &mut []));
        assert!(decompress_block(&[0x10], &mut []).is_err());
    }

    #[test]
    fn a_match_repeats_when_it_overlaps() {
        // "ab" then a match of length 8 at distance 2: ab + ababababab
        // token: literals 2, match length 8 - 4 = 4
        let block = vec![
            0x24, b'a', b'b', 0x02, 0x00, // offset 2
            // final literal run of 5 bytes
            0x50, b'!', b'!', b'!', b'!', b'!',
        ];
        let mut out = vec![0u8; 32];
        let n = decompress_block(&block, &mut out).unwrap();
        assert_eq!(b"ababababab!!!!!", &out[..n]);
    }

    #[test]
    fn an_offset_of_zero_is_refused() {
        // One literal, then offset 0 - which the format does not define and the reference would
        // read as "copy from the write position". Enough trailing bytes keep the block from
        // ending before the offset is reached.
        let block = vec![
            0x10, b'x', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50, b'a', b'a', b'a', b'a', b'a',
        ];
        let mut out = vec![0u8; 64];
        assert!(matches!(
            decompress_block(&block, &mut out),
            Err(Error::OffsetOutsideBuffers { offset: 0, .. })
        ));
    }

    #[test]
    fn an_offset_past_the_block_is_refused() {
        // One literal, then offset 5 with a single byte decoded, then enough bytes to keep the
        // block from ending before the offset is read.
        let block = vec![
            0x10, b'x', 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50, b'a', b'a', b'a', b'a', b'a',
        ];
        let mut out = vec![0u8; 64];
        assert!(matches!(
            decompress_block(&block, &mut out),
            Err(Error::OffsetOutsideBuffers { offset: 5, .. })
        ));
    }

    #[test]
    fn a_match_ending_in_the_last_bytes_is_refused() {
        // One literal, offset 1, and a match long enough to run into the last five bytes of the
        // output - the format reserves those for literals, and a decoder that let a match write
        // there would accept a block the reference never writes.
        let block = vec![
            0x1f, b'x', 0x01, 0x00, 0x05, // token, literal, offset 1, length chain (+5)
            0x50, b'a', b'a', b'a', b'a', b'a',
        ];
        let mut out = vec![0u8; 26];
        assert_eq!(Err(Error::Malformed), decompress_block(&block, &mut out));
    }

    #[test]
    fn output_smaller_than_the_block_is_refused() {
        let input = b"0123456789abcdef";
        let block = literal_only(input);
        let mut out = vec![0u8; 8];
        assert!(matches!(
            decompress_block(&block, &mut out),
            Err(Error::Malformed | Error::OutputTooSmall { .. })
        ));
    }

    #[test]
    fn a_dictionary_match_reaches_into_the_dictionary() {
        // Dictionary "hello"; block: no literals, offset 5, match length nibble 4 -> 8 bytes.
        // The first five come from the dictionary, the rest repeats from the block's own start -
        // which is exactly the split `LZ4_decompress_generic` makes between its two copies.
        let dict = b"hello";
        let block = vec![
            0x04, 0x05, 0x00, // token: 0 literals, match length 4 + MINMATCH
            0x50, b'Z', b'Z', b'Z', b'Z', b'Z',
        ];
        let mut out = vec![0u8; 16];
        let n = decompress_block_using_dict(&block, &mut out, dict).unwrap();
        assert_eq!(b"hellohelZZZZZ", &out[..n]);
    }

    #[test]
    fn a_frame_magic_is_recognised_and_other_bytes_are_not() {
        assert!(starts_with_frame(&MAGIC));
        assert!(starts_with_frame(&LEGACY_MAGIC));
        assert!(starts_with_frame(&[0x50, 0x2a, 0x4d, 0x18]));
        assert!(starts_with_frame(&[0x5f, 0x2a, 0x4d, 0x18]));
        // The skippable range starts at 0x50 and ends at 0x5f.
        assert!(!starts_with_frame(&[0x60, 0x2a, 0x4d, 0x18]));
        assert!(!starts_with_frame(&[0x28, 0xb5, 0x2f, 0xfd]));
        assert!(!starts_with_frame(&[0x04, 0x22]));
    }

    #[test]
    fn a_truncated_frame_is_reported_not_a_panic() {
        let mut frame = MAGIC.to_vec();
        frame.extend_from_slice(&[0x64, 0x40]);
        assert!(matches!(
            decompress(&frame),
            Err(Error::TruncatedInput { .. })
        ));
    }

    #[test]
    fn a_bad_magic_is_named() {
        let bytes = [0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0];
        assert!(matches!(
            decompress(&bytes),
            Err(Error::NotAFrame { magic: 0xefbeadde })
        ));
    }
}
