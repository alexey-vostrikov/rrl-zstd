//! `--format=lz4`: the frame container and the block compressor the reference produces.
//!
//! `programs/fileio.c` does not write lz4 itself: `FIO_compressLz4Frame` links the system liblz4 and
//! drives `LZ4F_compressBegin`/`LZ4F_compressUpdate`/`LZ4F_compressEnd` with
//!
//! ```text
//! blockSizeID = LZ4F_max64KB, blockMode = LZ4F_blockLinked, autoFlush = 0,
//! contentChecksumFlag = --check (on by default), contentSize = the file size
//! ```
//!
//! The container is written here directly, and the block compressor is a transcription of
//! `LZ4_compress_generic` from lz4 1.10.0 for the one configuration the frame layer uses:
//! `byU32` indices, acceleration 1, and *external dictionary* mode. `LZ4F` copies the previous
//! 64 KiB into a buffer of its own (`LZ4F_localSaveDict` -> `LZ4_saveDict`) and compresses the next
//! block from a different one, so the dictionary is a separate region rather than a prefix of the
//! block. That changes the output: the backward "catch up" step stops at the start of whichever
//! region the candidate came from, whereas in prefix mode it may reach into the history. Modelling
//! it as a prefix cost 5 bytes on the third block of a 200 KiB file.
//!
//! Two further details decide whether a frame matches byte for byte, and neither is visible in the
//! format description: the table is carried across blocks with *absolute* stream indices, and a
//! block that does not fit its budget (`srcSize - 1`) is stored raw *without* rolling the table
//! back - the reference's comment is `Stored indexes in hash table are nonetheless fine`.
//!
//! Levels at or above `LZ4HC_CLEVEL_MIN` are a different compressor in the reference -
//! `LZ4HC_compress_generic`, an optimal parser - and are not written here yet; [`wrap`] refuses
//! them rather than emitting a frame that is only close.

use crate::xxhash32::xxh32;
use alloc::vec::Vec;

/// `LZ4_MATCH_MIN_LENGTH`: a sequence never encodes less than this.
const MINMATCH: usize = 4;
/// `MFLIMIT`: the last bytes of a block are always literals.
const MFLIMIT: usize = 12;
/// `LASTLITERALS`: the final literal run is at least this long.
const LASTLITERALS: usize = 5;
/// `LZ4_minLength`: below this the whole block is one literal run.
const MIN_LENGTH: usize = MFLIMIT + 1;
/// `LZ4_DISTANCE_MAX`: the largest offset a sequence may carry.
const DISTANCE_MAX: u32 = 65_535;
/// `LZ4_HASHLOG` at the default `LZ4_MEMORY_USAGE` of 14.
const HASHLOG: u32 = 12;
const HASH_SIZE: usize = 1 << HASHLOG;
/// The frame's block size, `LZ4F_max64KB`.
const BLOCK_SIZE: usize = 64 * 1024;
/// The frame's magic number, little endian on the wire.
const MAGIC: [u8; 4] = [0x04, 0x22, 0x4d, 0x18];
/// `LZ4HC_CLEVEL_MIN` in lz4 1.10.0: from here up the reference switches to the optimal parser.
const HC_MIN_LEVEL: i32 = 2;
/// `LZ4HC_CLEVEL_MAX`: levels above this are clamped.
pub const HC_MAX_LEVEL: i32 = 12;
/// Bits of match length in a token, and the two nibble masks.
const ML_BITS: u32 = 4;
const ML_MASK: usize = 15;
const RUN_MASK: usize = 15;
/// `LZ4_skipTrigger`: how often the match search skips a byte before lengthening its step.
const SKIP_TRIGGER: u32 = 6;

/// The block compressor's carried state: the hash table and the reference's counter.
///
/// `current_offset` is `cctx->currentOffset` - the number of bytes compressed so far, which is the
/// absolute index of the current block's first byte. Table entries are absolute stream positions,
/// which is why they survive the dictionary being copied elsewhere.
#[derive(Clone)]
pub struct Fast {
    hash: Vec<u32>,
    current_offset: u32,
}

impl Default for Fast {
    fn default() -> Self {
        Self::new()
    }
}

impl Fast {
    #[must_use]
    pub fn new() -> Self {
        Self {
            hash: alloc::vec![0; HASH_SIZE],
            current_offset: 0,
        }
    }

    /// `LZ4_hashPosition` for `byU32` on a 64-bit target, which is `LZ4_hash5`: the reference
    /// hashes eight bytes here, not four. Using `LZ4_hash4` gives a table that is *valid* but holds
    /// different candidates, and the frames diverge from the first sequence.
    #[inline]
    fn hash_at(src: &[u8], at: usize) -> usize {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&src[at..at + 8]);
        if cfg!(target_endian = "little") {
            let sequence = u64::from_le_bytes(bytes);
            let prime5bytes: u64 = 889_523_592_379;
            ((sequence << 24).wrapping_mul(prime5bytes) >> (64 - HASHLOG)) as usize
        } else {
            let sequence = u64::from_be_bytes(bytes);
            let prime8bytes: u64 = 11_400_714_785_074_694_791;
            ((sequence >> 24).wrapping_mul(prime8bytes) >> (64 - HASHLOG)) as usize
        }
    }

    #[inline]
    fn read32(src: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([src[at], src[at + 1], src[at + 2], src[at + 3]])
    }

    /// `LZ4_compress_generic` in external-dictionary mode.
    ///
    /// `dict` is the previous block (at most 64 KiB) and `src` the block being written;
    /// `self.current_offset` is the absolute index of `src[0]`. `cap` is the output budget, which
    /// the frame layer sets to `src.len() - 1` so a block that would not shrink stays raw.
    ///
    /// `None` is the reference's `return 0` from its limited-output check; the hash table keeps
    /// whatever it had already written, so a bail-out still affects the following block.
    pub fn compress(
        &mut self,
        dict: &[u8],
        src: &[u8],
        cap: usize,
        acceleration: u32,
    ) -> Option<Vec<u8>> {
        let start = self.current_offset;
        let ds = dict.len() as u32;
        let len = src.len();
        // The reference advances `cctx->currentOffset` before it can return early, including
        // when the budget rejects the block or the input is shorter than `LZ4_minLength`.
        self.current_offset += len as u32;
        let mut out = Vec::with_capacity(len + len / 255 + 16);

        // Absolute index -> byte / four bytes, wherever that byte happens to live.
        let byte = |idx: u32| -> u8 {
            if idx >= start {
                src[(idx - start) as usize]
            } else {
                // The reference computes this offset in `U32`; a dictionary longer than
                // `current_offset` (`ds > start`) is a wrapped index there too.
                dict[idx.wrapping_sub(start.wrapping_sub(ds)) as usize]
            }
        };
        let read32_abs = |idx: u32| -> u32 {
            u32::from_le_bytes([byte(idx), byte(idx + 1), byte(idx + 2), byte(idx + 3)])
        };
        // `lowLimit` is a pointer into one buffer in the reference, so the backward extension stops
        // at the start of the region the candidate came from.
        let low_limit = |idx: u32| -> u32 {
            if idx >= start {
                start
            } else {
                start.wrapping_sub(ds)
            }
        };
        let prefix_idx_limit = start.wrapping_sub(ds);
        let dict_small = ds < BLOCK_SIZE as u32 && ds < start;

        if len < MIN_LENGTH {
            return Self::last_literals(&mut out, src, 0, len, cap);
        }

        let mflimit_plus_one = len - MFLIMIT + 1;
        let matchlimit = len - LASTLITERALS;
        let mut anchor = 0usize;
        // `token` in the reference: one variable, rewritten both when literals are encoded and when
        // the position just behind a match turns out to start another one.
        let mut token_at;

        // The reference stores the block's first position, then hashes the second.
        self.hash[Self::hash_at(src, 0)] = start;
        let mut ip = 1usize;
        let mut forward_h = Self::hash_at(src, ip);

        'outer: loop {
            // Find a match, with the reference's increasing step.
            let mut forward_ip = ip;
            let mut step = 1usize;
            // `acceleration << LZ4_skipTrigger` in the reference: negative levels skip further
            // between candidate positions, levels 0 and up use acceleration 1.
            let mut search_match_nb = acceleration << SKIP_TRIGGER;
            let mut match_index;
            loop {
                let h = forward_h;
                let current = start + forward_ip as u32;
                match_index = self.hash[h];
                ip = forward_ip;
                forward_ip += step;
                step = (search_match_nb >> SKIP_TRIGGER) as usize;
                search_match_nb += 1;

                if forward_ip > mflimit_plus_one {
                    return Self::last_literals(&mut out, src, anchor, len, cap);
                }

                forward_h = Self::hash_at(src, forward_ip);
                self.hash[h] = current;

                if dict_small && match_index < prefix_idx_limit {
                    continue;
                }
                if match_index.wrapping_add(DISTANCE_MAX) < current {
                    continue;
                }
                if read32_abs(match_index) == Self::read32(src, ip) {
                    break;
                }
            }

            // Catch up, bounded by the start of the region the candidate lives in.
            let low = low_limit(match_index);
            while ip > anchor && match_index > low && byte(match_index - 1) == src[ip - 1] {
                ip -= 1;
                match_index -= 1;
            }

            // Literals in front of the match.
            let lit_length = ip - anchor;
            token_at = out.len();
            out.push(0);
            if out.len() + lit_length + (2 + 1 + LASTLITERALS) + lit_length / 255 > cap {
                return None;
            }
            if lit_length >= RUN_MASK {
                out[token_at] = (RUN_MASK as u8) << ML_BITS;
                let rest = lit_length - RUN_MASK;
                out.extend(core::iter::repeat_n(255u8, rest / 255));
                out.push((rest % 255) as u8);
            } else {
                out[token_at] = (lit_length as u8) << ML_BITS;
            }
            out.extend_from_slice(&src[anchor..anchor + lit_length]);

            'next_match: loop {
                out.extend_from_slice(&((start + ip as u32 - match_index) as u16).to_le_bytes());

                // The match may run out of the dictionary into the block; in absolute indices that
                // is one continuous run, which is what the reference's two-part count yields.
                let mut match_code = 0usize;
                while ip + MINMATCH + match_code < matchlimit
                    && byte(match_index + (MINMATCH + match_code) as u32)
                        == src[ip + MINMATCH + match_code]
                {
                    match_code += 1;
                }
                ip += match_code + MINMATCH;

                if out.len() + (1 + LASTLITERALS) + (match_code + 240) / 255 > cap {
                    return None;
                }
                if match_code >= ML_MASK {
                    out[token_at] += ML_MASK as u8;
                    match_code -= ML_MASK;
                    while match_code >= 4 * 255 {
                        out.extend_from_slice(&[255, 255, 255, 255]);
                        match_code -= 4 * 255;
                    }
                    out.extend(core::iter::repeat_n(255u8, match_code / 255));
                    out.push((match_code % 255) as u8);
                } else {
                    out[token_at] += match_code as u8;
                }

                anchor = ip;
                if ip >= mflimit_plus_one {
                    return Self::last_literals(&mut out, src, anchor, len, cap);
                }

                // Fill the table for the position just behind, then look again right here.
                self.hash[Self::hash_at(src, ip - 2)] = start + (ip - 2) as u32;

                let h = Self::hash_at(src, ip);
                let current = start + ip as u32;
                match_index = self.hash[h];
                self.hash[h] = current;
                let usable = (!dict_small || match_index >= prefix_idx_limit)
                    && match_index.wrapping_add(DISTANCE_MAX) >= current;
                if usable && read32_abs(match_index) == Self::read32(src, ip) {
                    let low = low_limit(match_index);
                    while ip > anchor && match_index > low && byte(match_index - 1) == src[ip - 1] {
                        ip -= 1;
                        match_index -= 1;
                    }
                    token_at = out.len();
                    out.push(0);
                    continue 'next_match;
                }

                ip += 1;
                forward_h = Self::hash_at(src, ip);
                continue 'outer;
            }
        }
    }

    /// `_last_literals`: the tail that is always copied verbatim.
    fn last_literals(
        out: &mut Vec<u8>,
        src: &[u8],
        anchor: usize,
        iend: usize,
        cap: usize,
    ) -> Option<Vec<u8>> {
        let last_run = iend - anchor;
        if out.len() + last_run + 1 + (last_run + 255 - RUN_MASK) / 255 > cap {
            return None;
        }
        if last_run >= RUN_MASK {
            let rest = last_run - RUN_MASK;
            out.push((RUN_MASK as u8) << ML_BITS);
            out.extend(core::iter::repeat_n(255u8, rest / 255));
            out.push((rest % 255) as u8);
        } else {
            out.push((last_run as u8) << ML_BITS);
        }
        out.extend_from_slice(&src[anchor..anchor + last_run]);
        Some(core::mem::take(out))
    }
}

/// A whole lz4 frame around the input, the way `FIO_compressLz4Frame` writes one.
///
/// `level` is the zstd level the CLI was given: below `LZ4HC_CLEVEL_MIN` the reference uses the
/// fast compressor, at or above it the optimal parser.
///
/// # Errors
///
/// Returns a message when the level needs the high-compression parser, which is not ported yet.
pub fn wrap(
    input: &[u8],
    level: i32,
    checksum: bool,
    content_size: bool,
) -> Result<Vec<u8>, &'static str> {
    if level >= HC_MIN_LEVEL {
        return Err(
            "lz4 levels at or above LZ4HC_CLEVEL_MIN need the optimal parser, which is not ported yet",
        );
    }

    let mut out = Vec::with_capacity(input.len() + input.len() / 255 + 128);
    out.extend_from_slice(&MAGIC);
    let mut flags = 0b0100_0000u8; // version 01
                                   // The reference writes the size it was given, and `0` means "unknown" - an empty file therefore
                                   // carries no size field, which is what its FLG bit says.
    let content_size = content_size && !input.is_empty();
    if content_size {
        flags |= 0b0000_1000;
    }
    if checksum {
        flags |= 0b0000_0100;
    }
    out.push(flags);
    out.push(0b0100_0000); // block max size 4 == 64 KiB
    if content_size {
        out.extend_from_slice(&(input.len() as u64).to_le_bytes());
    }
    out.push((xxh32(&out[4..]) >> 8) as u8);

    let mut fast = Fast::new();
    let mut previous: Vec<u8> = Vec::new();
    let mut pos = 0;
    while pos < input.len() {
        let take = BLOCK_SIZE.min(input.len() - pos);
        let block = &input[pos..pos + take];
        // `LZ4F_selectCompression`: below `LZ4HC_CLEVEL_MIN` the fast path, and there a negative
        // level becomes `acceleration = -level + 1`.
        let acceleration = if level < 0 { (1 - level) as u32 } else { 1 };
        match fast.compress(&previous, block, take - 1, acceleration) {
            Some(compressed) => {
                out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
                out.extend_from_slice(&compressed);
            }
            None => {
                out.extend_from_slice(&((take as u32) | 0x8000_0000).to_le_bytes());
                out.extend_from_slice(block);
            }
        }
        // `LZ4F_localSaveDict` keeps at most 64 KiB, and `LZ4_saveDict` copies it out.
        previous.clear();
        previous.extend_from_slice(&block[block.len() - BLOCK_SIZE.min(block.len())..]);
        pos += take;
    }

    out.extend_from_slice(&0u32.to_le_bytes()); // end mark
    if checksum {
        out.extend_from_slice(&xxh32(input).to_le_bytes());
    }
    Ok(out)
}

/// `XXH32` with seed 0, which is what every checksum in an lz4 frame is.
/// The level range the reference clamps lz4 to.
#[must_use]
pub fn clamp_level(level: i32) -> i32 {
    level.clamp(0, HC_MAX_LEVEL)
}
