//! The v0.2-v0.7 legacy decoders.
//!
//! v0.2 and v0.3 are the same format. The normalised diff of the reference's `zstd_v02.c` and
//! `zstd_v03.c` is 22 meaningful lines, and only two of them change decoding behaviour:
//!
//! * v0.2 rejects a zero sequence offset (`if (sequence.offset == 0) return ERROR(...)`); v0.3 has
//!   no such check.
//! * v0.2 starts `seqState.prevOffset` at 1 and leaves `sequence.offset` at zero; v0.3 starts both
//!   at 4 (`seqState.prevOffset = sequence.offset = 4`). These are the first and second entries of
//!   the v1.x `INITIAL_REP_OFFSETS = [1, 4, 8]`.
//!
//! v0.4 is the first real break: the normalised diff against v0.3 is 59.17% similarity and 2 186
//! changed lines. Four changes affect decoding:
//!
//! * The frame header grows from four bytes to five. Byte 4 is the window descriptor:
//!   `windowLog = (byte & 15) + 11`, and bits 7-4 are reserved and must be zero.
//! * `seqState.prevOffset` is updated only when `offsetCode | !litLength`: a repeat code with
//!   literals does not move it.
//! * `sequence.offset` is still initialised to 4, but as a separate statement from
//!   `seqState.prevOffset`; v0.2's zero initial sequence offset cannot occur here.
//! * `ZSTD_execSequence` adds the guard `op > oend_8 || matchLength < MINMATCH` in the
//!   external-dictionary branch.
//!
//! v0.5 is the first version whose break is a *parsing schema* rather than a constant. Five
//! changes affect decoding:
//!
//! * The frame header stays at five bytes with the v0.4 window descriptor, but the initial repeat
//!   offset drops back to 1 (v0.4 used 4).
//! * The literals header moves its selector to the high two bits, uses bits 5-4 for the header
//!   length, and lets a Huffman payload be one stream or four. The Huffman table's wire format is
//!   unchanged.
//! * Sequence-table type numbers are renumbered: `0` raw, `1` RLE, `2` static, `3` dynamic.
//! * `nbSeq` is one byte; `0` means none and `>= 0x80` selects `((first - 0x80) << 8) | second`.
//!   Unlike v0.6/v0.7, `0xFF` has no special long form.
//! * A `MaxLL`/`MaxML` replacement above 255 is a shifted little-endian `u16`, optionally extended
//!   by one high byte, not v0.4's three little-endian bytes.
//!
//! v0.7 is the bridge back to the modern format. Its frame descriptor is the v1.x one, parsed by
//! [`FrameDescriptor`]: `dictID` in bits 0-1, `checksumFlag` in bit 2, the only reserved bit is 3,
//! `directMode` in bit 5 and `fcsID` in bits 6-7. A non-direct frame carries one fractional-window
//! byte (`windowLog = (byte >> 3) + 10`, `windowSize = base + base/8 * mantissa`); a direct frame
//! carries no window byte and uses its content size. Literals keep v0.5's header, but type `1`
//! changed from `IS_PCH` (a dictionary table) to `lbt_repeat` (the frame context's table), and the
//! sequence tables and three repeat offsets (`[1, 4, 8]`) also live in the frame context. The
//! offset-code bases are algebraically v0.6's, so the sequence decoder is shared.
//!
//! v0.6 adds the first legacy content-size field and changes several sequence constants. Its
//! frame descriptor is still one byte, but `windowLog = (byte & 15) + 12`, bit 5 is the only
//! reserved bit, bits 6-7 select a 0/1/2/8-byte content size, and bit 4 is the selector the
//! reference's comment calls "minmatch 4(0) or 3(1)". The reference decoder itself stores only
//! window log and content size, and hardcodes `MINMATCH` = 3; setting bit 4 leaves its output
//! unchanged, so match length does not read the bit. v0.6 also removed the sequence `dumps`
//! field, changed `MaxLL`/`MaxML`/`MaxOff` to 35/52/28, made a "raw" sequence table mean the
//! default FSE distribution, and tracks three repeat offsets instead of one.
//!
//! Everything version-specific is therefore a field of [`LegacyFormatParams`], selected once by
//! [`params_for`]. The frame loop below is one loop for all versions: header, then blocks, then
//! the literals and sequence sections of a compressed block, then output. There is no
//! `if version == ...` anywhere in it.
//!
//! ## What is shared with v1.x and what is not
//!
//! The text of the reference's v0.2 decoder has only 2-8% in common with our v1.x decoder, so this
//! is a separate decoder, not a branch in the v1.x one. The entropy primitives *are* shared: an FSE
//! table description and a Huffman table description use the same wire format in v0.2-v0.5 as in
//! v1.x, so [`FSETable`] and [`HuffmanTable`] are reused for what they describe. Their *readers*
//! are not all interchangeable: the old Huffman weight stream ends on the FSE state becoming zero
//! rather than on the v1.x "bits exhausted" rule, so that small loop is written here. The block
//! header, literals header, the sequence section's `dumps` field and the sequence bitstream are
//! the old format and are decoded here.
//!
//! ## Silent corners of the old format
//!
//! * A v0.2-v0.4 compressed block's first byte selects the literals spelling with its low two
//!   bits: `0`/`3` Huffman, `1` raw, `2` RLE. The Huffman literal header is five bytes, not the
//!   v1.x variable header. v0.5 uses the high two bits and a separate header-length field.
//! * A block header is 24 bits little-endian: the top two bits are the type and the low 21 bits are
//!   the size (`in[2] + in[1]<<8 + (in[0]&7)<<16`).
//! * The sequence section's dump length has a pre-1.0 encoding: bit 1 of the control byte selects
//!   a 16-bit length in the next two bytes, otherwise the second byte is the low eight bits and
//!   bit 0 of the control byte is the ninth.
//!
//! ## Later versions and the schema table
//!
//! v0.6/v0.7 keep v0.5's one-byte sequence count and its two-byte form, adding exactly one branch:
//! first byte `0xFF` is a little-endian `u16` plus `LONGNBSEQ`. [`NbSeqSchema::EscapedMarker`]
//! names that branch, and [`decode_nb_sequences`] writes it next to the v0.5 arm so the difference
//! is one `if`, not a comment.
//!
//! Every row below is a field of `LegacyFormatParams` or an arm of one of its schema enums. The
//! v0.1 row is the only legacy format outside this decoder: its on-disk magic is big-endian and
//! `detect_format` names it `UnsupportedLegacyVersion { version: 1 }`.
//!
//! | element | v0.2 | v0.3 | v0.4 | v0.5 | v0.6 | v0.7 | v0.1 |
//! |---|---|---|---|---|---|---|---|
//! | header schema | magic only | magic only | nibble window | nibble window | nibble window | v1.x descriptor | big-endian magic, unsupported |
//! | `windowLog` minimum | — | — | 11 | 11 | 12 | 10 | — |
//! | reserved descriptor bits | — | — | `0xF0` | `0xF0` | `0x20` | `0x08` | — |
//! | content size | none | none | none | none | bits 6-7, 0/1/2/8 B | `fcsID`, 0/1/2/4/8 B | — |
//! | dictID / checksum / direct | — | — | — | — | — | bits 0-1 / bit 2 / bit 5 | — |
//! | window shape | — | — | power of two | power of two | power of two | fractional | — |
//! | minimum match | 4 | 4 | 4 | 4 | 3 | 3 | — |
//! | literals header | compact | compact | compact | V05 | V05 | V05 | — |
//! | literals type 1 | raw | raw | raw | `IS_PCH` (refused) | `IS_PCH` (refused) | `lbt_repeat` | — |
//! | Huffman reader | state-zero | state-zero | state-zero | state-zero | shared | shared | — |
//! | Huffman table scope | per block | per block | per block | per block | per block | frame context | — |
//! | `nbSeq` | LE16 | LE16 | LE16 | one byte / 2 B | one byte / 2 B + `0xFF` | one byte / 2 B + `0xFF` | — |
//! | `dumps` field | yes | yes | yes | yes | no | no | — |
//! | length extension | LE24 | LE24 | LE24 | shifted u16 | bitstream | bitstream | — |
//! | FSE type numbers | v0.2 | v0.2 | v0.2 | V05 | V05 | V05 | — |
//! | raw sequence table | fixed bits | fixed bits | fixed bits | fixed bits | default norms | default norms | — |
//! | sequence table scope | per block | per block | per block | per block | per block | frame context | — |
//! | repeat offsets | one | one | one | one | three, per block | three, frame context | — |
//! | sequence bit order | V02 | V02 | V02 | V05 | V06 | V06 | — |
//! | `MaxLL`/`MaxML`/`MaxOff` | 63/127/31 | 63/127/31 | 63/127/31 | 63/127/31 | 35/52/28 | 35/52/28 | — |
//! | table-log limit LL/Off/ML | 10/9/10 | 10/9/10 | 10/9/10 | 10/9/10 | 9/8/9 | 9/8/9 | — |
//! | minimum compressed block | 11 | 11 | 11 | 3 | 3 | 3 | — |
//! | exact sequence bitstream | yes | yes | yes | no | no | no | — |
//!
//! Adding a version remains a new row in [`params_for`] plus the arm that implements its schema,
//! never a new frame loop.
use crate::bit_io::BitReaderReversed;
use crate::decoding::errors::{LegacyDecodeError as Error, LegacyFrameSection as Section};
use crate::fse::FSETable;
use crate::huff0::{HuffmanDecoder, HuffmanTable};
use crate::io::{ErrorKind, Read};
use alloc::vec;
use alloc::vec::Vec;

use super::frame::{FrameDescriptor, FrameFormat};

/// The reference's `BLOCKSIZE` (`zstd_v02.c`): a legacy block's regenerated size is at most this.
const LEGACY_BLOCK_SIZE: usize = 128 * 1024;
/// The reference's `MINMATCH`.
const MIN_MATCH: usize = 4;
/// `LONGNBSEQ` in `zstd_v06.c`: added to the little-endian `u16` after a `0xFF` count marker.
const LONG_NBSEQ: usize = 0x7F00;
/// `ZSTDv07_WINDOWLOG_ABSOLUTEMIN`: the third value this constant took (11 for v0.4/v0.5, 12 for
/// v0.6, 10 for v0.7).
const V07_WINDOWLOG_ABSOLUTEMIN: u8 = 10;
/// `ZSTDv07_WINDOWLOG_MAX` on a 64-bit target.
const V07_WINDOWLOG_MAX: u8 = 27;

/// `offsetPrefix[]` in `ZSTD_decodeSequence` (`zstd_v02.c:2640`).
///
/// Entries 0, 27..=31 are never used to build an offset: code 0 means "repeat the previous
/// offset", and codes 27..=31 are outside the reference's `MaxOff`. They are kept at the
/// reference's values so an out-of-range code cannot index a shorter array.
const OFFSET_PREFIX: [usize; 32] = [
    1, 1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536, 131072,
    262144, 524288, 1048576, 2097152, 4194304, 8388608, 16777216, 33554432, 1, 1, 1, 1, 1,
];

/// `LL_base[]` in `ZSTDv06_decodeSequence`.
const V06_LL_BASE: [usize; 36] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    0x80, 0x100, 0x200, 0x400, 0x800, 0x1000, 0x2000, 0x4000, 0x8000, 0x10000,
];

/// `LL_bits[]` in `ZSTDv06_decodeSequence`.
const V06_LL_BITS: [u8; 36] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];

/// `ML_base[]` in `ZSTDv06_decodeSequence`.
const V06_ML_BASE: [usize; 53] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 34, 36, 38, 40, 44, 48, 56, 64, 80, 96, 0x80, 0x100, 0x200, 0x400,
    0x800, 0x1000, 0x2000, 0x4000, 0x8000, 0x10000,
];

/// `ML_bits[]` in `ZSTDv06_decodeSequence`.
const V06_ML_BITS: [u8; 53] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];

/// `OF_base[]` in `ZSTDv06_decodeSequence`.
const V06_OF_BASE: [usize; 29] = [
    0, 1, 3, 7, 0xF, 0x1F, 0x3F, 0x7F, 0xFF, 0x1FF, 0x3FF, 0x7FF, 0xFFF, 0x1FFF, 0x3FFF, 0x7FFF,
    0xFFFF, 0x1FFFF, 0x3FFFF, 0x7FFFF, 0xFFFFF, 0x1FFFFF, 0x3FFFFF, 0x7FFFFF, 0xFFFFFF, 0x1FFFFFF,
    0x3FFFFFF, 1, 1,
];

/// `LL_defaultNorm[]` in `zstd_v06.c`.
const V06_LL_DEFAULT_NORM: [i32; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];

/// `ML_defaultNorm[]` in `zstd_v06.c`.
const V06_ML_DEFAULT_NORM: [i32; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];

/// `OF_defaultNorm[]` in `zstd_v06.c`.
const V06_OF_DEFAULT_NORM: [i32; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

/// The v0.6 default FSE description for one sequence table.
fn v06_default_norm(table_index: u8) -> (u8, &'static [i32]) {
    match table_index {
        0 => (6, &V06_LL_DEFAULT_NORM),
        1 => (5, &V06_OF_DEFAULT_NORM),
        _ => (6, &V06_ML_DEFAULT_NORM),
    }
}

/// The shape of a legacy frame header.
///
/// v0.2/v0.3 have only the magic. v0.4-v0.6 add one descriptor byte whose low nibble is the
/// window-log offset; v0.6 uses bits 6-7 for the content size and leaves bit 4 outside the
/// reserved mask. v0.7 is the modern (v1.x) descriptor: `dictID`, `checksumFlag`, `directMode`
/// and `fcsID` in the same bit positions, a fractional window descriptor, and the rule that a
/// direct-mode frame always carries at least a one-byte content size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameHeaderSchema {
    /// v0.2/v0.3: the frame header is exactly the four-byte magic.
    MagicOnly,
    /// v0.4-v0.6: one descriptor byte, `windowLog = (byte & 15) + minimum`.
    WindowNibble {
        /// v0.4/v0.5: 11; v0.6: 12.
        window_log_absolute_min: u8,
        /// v0.4/v0.5: `0xF0`; v0.6: `0x20`.
        reserved_mask: u8,
        /// v0.6's bits 6-7 content-size field, or absent before it.
        content_size: ContentSizeSchema,
        /// Whether bit 4 selects the minimum match length (v0.6 documents it, then ignores it).
        min_match_from_descriptor: bool,
    },
    /// v0.7: the v1.x descriptor. The field layout is shared with [`super::frame::FrameDescriptor`].
    V07,
}

/// What literals-block type `1` means.
///
/// The number is the same in v0.5/v0.6 and v0.7, but its meaning changed: a precomputed table
/// from a dictionary became a table repeated from the frame context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LiteralTypeOne {
    /// `IS_PCH`: literals need a dictionary's static Huffman table.
    PrecomputedTable,
    /// `lbt_repeat`: literals reuse the frame context's Huffman table.
    RepeatTable,
}

/// How long a sequence table lives in a legacy frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SequenceTableScope {
    /// v0.2-v0.6: every block describes its own tables; a `STATIC` type is unreachable.
    PerBlock,
    /// v0.7: a block may reuse the tables built by an earlier block (`fseEntropy`).
    FrameContext,
}

/// Whether the three repeat offsets survive a block boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepeatOffsetScope {
    /// v0.6 resets the three offsets to `1` at the start of every block.
    PerBlock,
    /// v0.7 keeps `dctx->rep` across blocks, starting from `[1, 4, 8]`.
    FrameContext,
}

/// How a legacy frame spells its sequence count.
///
/// v0.2/v0.3 write a little-endian `u16`. v0.5 writes one byte; `0` means none and `>= 0x80`
/// selects a two-byte count `((first - 0x80) << 8) | second`. **v0.5 has no `0xFF` long form.**
/// v0.6/v0.7 keep that two-byte form and add exactly one branch: first byte `0xFF` means a
/// little-endian `u16` plus `LONGNBSEQ` (`0x7F00`). [`Self::EscapedMarker`] names that extra
/// branch and is selected by the v0.6 row in [`params_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NbSeqSchema {
    /// Two-byte little-endian count (v0.2-v0.4).
    U16Le,
    /// One byte with a two-byte form starting at `0x80`; no `0xFF` escape (v0.5).
    OneByte,
    /// [`Self::OneByte`] plus the `0xFF` long form (v0.6, v0.7).
    EscapedMarker,
}

/// How a legacy compressed block spells its literals header.
///
/// v0.2-v0.4 use one header shape, selected by the low two bits of the first byte. v0.5 replaces
/// it with the first byte's high two bits and a separate header-length field; a Huffman payload
/// may then be one stream or four. This is a framing difference, not a Huffman table difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegacyLiteralsHeader {
    /// Low two bits: `0`/`3` Huffman, `1` raw, `2` RLE (v0.2-v0.4).
    Compact,
    /// High two bits and `lhSize` bits 5-4 (v0.5).
    V05,
}

/// How a `MaxLL`/`MaxML` escape spells its replacement length.
///
/// v0.2-v0.4 read three little-endian bytes when the first `dumps` byte is 255. v0.5 reads two
/// little-endian bytes, shifts them right one, and uses the low bit of that word to choose whether
/// a third byte supplies the high bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LengthExtension {
    /// `dumps[0] | dumps[1] << 8 | dumps[2] << 16` (v0.2-v0.4).
    LittleEndian24,
    /// `(LE16 | high_byte << 16) >> 1` (v0.5).
    ShiftedU16,
    /// No `dumps` field: v0.6 carries the extra bits in the sequence bitstream.
    Bitstream,
}

/// How the sequence section's three FSE tables name raw, RLE and compressed spellings.
///
/// v0.2-v0.4 reuse the block-type numbers (`1` raw, `2` RLE, otherwise an FSE description).
/// v0.5 numbers them `0` raw, `1` RLE, `2` static and `3` dynamic. The values moved; the table
/// wire format did not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SequenceTableEncoding {
    /// Raw=1, RLE=2, FSE=0/3 (v0.2-v0.4).
    V02,
    /// Raw=0, RLE=1, static=2, dynamic=3 (v0.5).
    V05,
}

/// The order in which one sequence consumes state-update bits.
///
/// v0.2-v0.4 decode the literal-length symbol (peek and update), then the offset symbol (peek and
/// update), then the offset's extra bits, then the match-length symbol. v0.5 *peeks* both LL and
/// Off, reads the offset's extra bits, then updates Off and LL in that order, and only then decodes
/// ML. The symbols are the same; the bit order on the shared backward stream is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SequenceDecodeOrder {
    /// LL update, Off update, offset bits, ML update (v0.2-v0.4).
    V02,
    /// LL peek, Off peek, offset bits, Off update, LL update, ML update (v0.5).
    V05,
    /// Peek LL, ML and Off, read the offset's extra bits, then ML and LL extras, then update the
    /// table states in the order LL, ML, Off (v0.6).
    V06,
}

/// Whether and how the frame header carries a content size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContentSizeSchema {
    /// v0.2-v0.5: the header has no content-size field.
    Absent,
    /// v0.6: descriptor bits 6-7 select 0, 1, 2 (`LE16 + 256`) or 8 little-endian bytes.
    V06,
}

/// How a legacy sequence section spells its "raw" symbol table.
///
/// v0.2-v0.5 build a fixed-width raw table (`LLbits`/`Offbits`/`MLbits`). v0.6 changed the same
/// type number to mean the version's default normalised distribution, read at its default log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RawSequenceTable {
    /// A fixed-width raw symbol table (v0.2-v0.5).
    FixedBits,
    /// The version's default FSE distribution (v0.6).
    DefaultNorm,
}

/// How a legacy sequence section tracks repeat offsets.
///
/// v0.2-v0.5 keep one `prevOffset`. v0.6 keeps three, with the reference's exchange-and-rotate
/// rules and an offset-code space starting at one (codes below `3` are repeat selectors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepeatOffsetSchema {
    /// One previous offset, as in v0.2-v0.5.
    Single,
    /// Three previous offsets, as in v0.6.
    Triple,
}

/// Which Huffman-table description reader a version uses.
///
/// The wire spelling is shared, but the old FSE weight stream stops when its state becomes zero;
/// v0.5 uses that rule. v0.6 uses the v1.x rule ("the bitstream overflowed") and can therefore
/// reuse [`HuffmanTable::build_decoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HuffmanTableReader {
    /// The v0.2-v0.5 state-zero termination.
    LegacyStateZero,
    /// The v1.x/v0.6 bitstream-overflow termination.
    Shared,
}

/// How long a Huffman table lives in a legacy frame.
///
/// v0.2-v0.6 describe a fresh table in every compressed block. v0.7 carries one table in the frame
/// context (`litEntropy`) and lets later blocks repeat it (`lbt_repeat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HuffmanTableScope {
    /// The table is built from the literals header of every compressed block.
    PerBlock,
    /// A table from the frame context is shared by later blocks (v0.7).
    FrameContext,
}

/// When a sequence moves `seqState.prevOffset`.
///
/// v0.2/v0.3 assign unconditionally (`seqState->prevOffset = seq->offset;`). v0.4 assigns only
/// when `offsetCode | !litLength`: a repeat code (`offsetCode == 0`) with at least one literal
/// keeps the previous value, the same repeat-offset rule v1.x uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrevOffsetUpdate {
    /// Every sequence moves `prevOffset` to the previous sequence's offset.
    Always,
    /// A repeat code with literals leaves `prevOffset` where it was (v0.4).
    UnlessRepeatWithLiterals,
}

/// Everything that differs between the legacy versions this decoder understands.
///
/// The decoder takes this structure, never a version number: adding a version means adding a row
/// to [`params_for`] and, if it uses a new schema, implementing that schema's arm. The frame loop,
/// block loop and sequence execution do not change.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LegacyFormatParams {
    /// `seqState.prevOffset` before the first sequence of a compressed block.
    ///
    /// v0.2: 1 (`INITIAL_REP_OFFSETS[0]`); v0.3/v0.4: 4 (`INITIAL_REP_OFFSETS[1]`).
    pub initial_prev_offset: usize,
    /// The `seq->offset` visible to the first sequence, before it has decoded one.
    ///
    /// v0.2 leaves this at zero (`memset` only); v0.3 and v0.4 set it to 4. It is what a first
    /// sequence with a non-zero literal length reads when its offset code is zero.
    pub initial_sequence_offset: usize,
    /// Whether a sequence whose computed offset is zero is an error.
    ///
    /// v0.2: true. v0.3/v0.4: false (the reference simply copies from the output cursor).
    pub reject_zero_offset: bool,
    /// The frame-header schema this version uses.
    pub frame_header: FrameHeaderSchema,
    /// The minimum match length when the descriptor does not select one.
    pub min_match: usize,
    /// When a sequence moves `seqState.prevOffset`.
    pub prev_offset_update: PrevOffsetUpdate,
    /// How repeat offsets are tracked.
    pub repeat_offset_schema: RepeatOffsetSchema,
    /// The three initial repeat offsets of a `Triple` schema.
    pub initial_repeat_offsets: [usize; 3],
    /// Whether the repeat offsets survive a block boundary.
    pub repeat_offset_scope: RepeatOffsetScope,
    /// The lifetime of the sequence tables this version uses.
    pub sequence_table_scope: SequenceTableScope,
    /// What literals-block type `1` means in this version.
    pub literal_type_one: LiteralTypeOne,
    /// Whether a match shorter than [`MIN_MATCH`] is rejected.
    ///
    /// v0.4's `ZSTD_execSequence` has `op > oend_8 || matchLength < MINMATCH`. The first half is
    /// a wild-copy guard tied to a fixed destination end; this decoder buffers into a `Vec` and
    /// does not wild-copy, so only the match-length floor is representable. A decoded ML symbol
    /// already adds [`MIN_MATCH`], so only a direct call can reach the guard; it is a named
    /// defence in depth, not a path a frame can take.
    pub require_min_match_length: bool,
    /// The sequence-count spelling this version uses.
    pub nb_seq_schema: NbSeqSchema,
    /// The lifetime of the Huffman table this version uses.
    pub huffman_table_scope: HuffmanTableScope,
    /// Which Huffman-table description reader this version uses.
    pub huffman_table_reader: HuffmanTableReader,
    /// The literals-header shape this version uses.
    pub literals_header: LegacyLiteralsHeader,
    /// How `MaxLL`/`MaxML` escapes spell their replacement length.
    pub length_extension: LengthExtension,
    /// Whether the sequence section has the old `dumps` field before its tables.
    ///
    /// v0.2-v0.5: true. v0.6 removed it; its length extras are in the sequence bitstream.
    pub dumps_field: bool,
    /// How the sequence tables' raw/RLE/compressed type numbers are spelled.
    pub sequence_table_encoding: SequenceTableEncoding,
    /// How a "raw" sequence table is built.
    pub raw_sequence_table: RawSequenceTable,
    /// The order in which a sequence consumes state-update bits.
    pub sequence_decode_order: SequenceDecodeOrder,
    /// Highest literal-length symbol (the reference's `MaxLL`).
    pub max_literal_length: u8,
    /// Highest match-length symbol (the reference's `MaxML`).
    pub max_match_length: u8,
    /// Highest offset symbol (the reference's `MaxOff`).
    pub max_offset_code: u8,
    /// Fixed bit width of a raw literal-length table (v0.2-v0.5 `LLbits`).
    pub literal_raw_bits: u8,
    /// Fixed bit width of a raw offset table (v0.2-v0.5 `Offbits`).
    pub offset_raw_bits: u8,
    /// Fixed bit width of a raw match-length table (v0.2-v0.5 `MLbits`).
    pub match_raw_bits: u8,
    /// Highest accepted FSE accuracy log for the literal-length table.
    pub literal_table_log: u8,
    /// Highest accepted FSE accuracy log for the offset table.
    pub offset_table_log: u8,
    /// Highest accepted FSE accuracy log for the match-length table.
    pub match_table_log: u8,
    /// The smallest compressed block body this version accepts.
    ///
    /// v0.2-v0.4: 11 (`MIN_CBLOCK_SIZE` = 3 literals bytes + 8 sequence bytes). v0.5/v0.6: 3
    /// (`1 litCSize + 1 RLE or RAW + 1 nbSeq`).
    pub min_compressed_block: usize,
    /// Whether the sequence bitstream must be consumed exactly after the last sequence.
    ///
    /// The v0.2-v0.4 path requires it. v0.5 and v0.6 stop on the sequence count and tolerate
    /// trailing padding.
    pub require_exact_sequence_bitstream: bool,
}

/// Parameters of v0.2 `0xFD2FB522`.
pub(crate) const V02_PARAMS: LegacyFormatParams = LegacyFormatParams {
    initial_prev_offset: 1,
    initial_sequence_offset: 0,
    initial_repeat_offsets: [1, 1, 1],
    reject_zero_offset: true,
    frame_header: FrameHeaderSchema::MagicOnly,
    min_match: 4,
    prev_offset_update: PrevOffsetUpdate::Always,
    repeat_offset_schema: RepeatOffsetSchema::Single,
    repeat_offset_scope: RepeatOffsetScope::PerBlock,
    require_min_match_length: false,
    nb_seq_schema: NbSeqSchema::U16Le,
    huffman_table_scope: HuffmanTableScope::PerBlock,
    sequence_table_scope: SequenceTableScope::PerBlock,
    huffman_table_reader: HuffmanTableReader::LegacyStateZero,
    literals_header: LegacyLiteralsHeader::Compact,
    literal_type_one: LiteralTypeOne::PrecomputedTable,
    length_extension: LengthExtension::LittleEndian24,
    dumps_field: true,
    sequence_table_encoding: SequenceTableEncoding::V02,
    raw_sequence_table: RawSequenceTable::FixedBits,
    sequence_decode_order: SequenceDecodeOrder::V02,
    max_literal_length: 63,
    max_match_length: 127,
    max_offset_code: 31,
    literal_raw_bits: 6,
    offset_raw_bits: 5,
    match_raw_bits: 7,
    literal_table_log: 10,
    offset_table_log: 9,
    match_table_log: 10,
    min_compressed_block: 11,
    require_exact_sequence_bitstream: true,
};

/// Parameters of v0.3 `0xFD2FB523`.
pub(crate) const V03_PARAMS: LegacyFormatParams = LegacyFormatParams {
    initial_prev_offset: 4,
    initial_sequence_offset: 4,
    initial_repeat_offsets: [1, 1, 1],
    reject_zero_offset: false,
    frame_header: FrameHeaderSchema::MagicOnly,
    min_match: 4,
    prev_offset_update: PrevOffsetUpdate::Always,
    repeat_offset_schema: RepeatOffsetSchema::Single,
    repeat_offset_scope: RepeatOffsetScope::PerBlock,
    require_min_match_length: false,
    nb_seq_schema: NbSeqSchema::U16Le,
    huffman_table_scope: HuffmanTableScope::PerBlock,
    sequence_table_scope: SequenceTableScope::PerBlock,
    huffman_table_reader: HuffmanTableReader::LegacyStateZero,
    literals_header: LegacyLiteralsHeader::Compact,
    literal_type_one: LiteralTypeOne::PrecomputedTable,
    length_extension: LengthExtension::LittleEndian24,
    dumps_field: true,
    sequence_table_encoding: SequenceTableEncoding::V02,
    raw_sequence_table: RawSequenceTable::FixedBits,
    sequence_decode_order: SequenceDecodeOrder::V02,
    max_literal_length: 63,
    max_match_length: 127,
    max_offset_code: 31,
    literal_raw_bits: 6,
    offset_raw_bits: 5,
    match_raw_bits: 7,
    literal_table_log: 10,
    offset_table_log: 9,
    match_table_log: 10,
    min_compressed_block: 11,
    require_exact_sequence_bitstream: true,
};

/// Parameters of v0.4 `0xFD2FB524`.
pub(crate) const V04_PARAMS: LegacyFormatParams = LegacyFormatParams {
    initial_prev_offset: 4,
    initial_sequence_offset: 4,
    initial_repeat_offsets: [1, 1, 1],
    reject_zero_offset: false,
    frame_header: FrameHeaderSchema::WindowNibble {
        window_log_absolute_min: 11,
        reserved_mask: 0xF0,
        content_size: ContentSizeSchema::Absent,
        min_match_from_descriptor: false,
    },
    min_match: 4,
    prev_offset_update: PrevOffsetUpdate::UnlessRepeatWithLiterals,
    repeat_offset_schema: RepeatOffsetSchema::Single,
    repeat_offset_scope: RepeatOffsetScope::PerBlock,
    require_min_match_length: true,
    nb_seq_schema: NbSeqSchema::U16Le,
    huffman_table_scope: HuffmanTableScope::PerBlock,
    sequence_table_scope: SequenceTableScope::PerBlock,
    huffman_table_reader: HuffmanTableReader::LegacyStateZero,
    literals_header: LegacyLiteralsHeader::Compact,
    literal_type_one: LiteralTypeOne::PrecomputedTable,
    length_extension: LengthExtension::LittleEndian24,
    dumps_field: true,
    sequence_table_encoding: SequenceTableEncoding::V02,
    raw_sequence_table: RawSequenceTable::FixedBits,
    sequence_decode_order: SequenceDecodeOrder::V02,
    max_literal_length: 63,
    max_match_length: 127,
    max_offset_code: 31,
    literal_raw_bits: 6,
    offset_raw_bits: 5,
    match_raw_bits: 7,
    literal_table_log: 10,
    offset_table_log: 9,
    match_table_log: 10,
    min_compressed_block: 11,
    require_exact_sequence_bitstream: true,
};

/// Parameters of v0.5 `0xFD2FB525`.
///
/// v0.5 is the first version whose difference is a *parsing schema*, not a constant: it moved the
/// literals header to the high two bits, renumbered the sequence-table types, changed the
/// `MaxLL`/`MaxML` escape spelling, and wrote `nbSeq` as one byte with a two-byte form and no
/// `0xFF` long form. Its initial repeat value is back to 1, as in v0.2, not v0.4's 4.
pub(crate) const V05_PARAMS: LegacyFormatParams = LegacyFormatParams {
    initial_prev_offset: 1,
    initial_sequence_offset: 1,
    initial_repeat_offsets: [1, 1, 1],
    reject_zero_offset: false,
    frame_header: FrameHeaderSchema::WindowNibble {
        window_log_absolute_min: 11,
        reserved_mask: 0xF0,
        content_size: ContentSizeSchema::Absent,
        min_match_from_descriptor: false,
    },
    min_match: 4,
    prev_offset_update: PrevOffsetUpdate::UnlessRepeatWithLiterals,
    repeat_offset_schema: RepeatOffsetSchema::Single,
    repeat_offset_scope: RepeatOffsetScope::PerBlock,
    require_min_match_length: false,
    nb_seq_schema: NbSeqSchema::OneByte,
    huffman_table_scope: HuffmanTableScope::PerBlock,
    sequence_table_scope: SequenceTableScope::PerBlock,
    huffman_table_reader: HuffmanTableReader::LegacyStateZero,
    literals_header: LegacyLiteralsHeader::V05,
    literal_type_one: LiteralTypeOne::PrecomputedTable,
    length_extension: LengthExtension::ShiftedU16,
    dumps_field: true,
    sequence_table_encoding: SequenceTableEncoding::V05,
    raw_sequence_table: RawSequenceTable::FixedBits,
    sequence_decode_order: SequenceDecodeOrder::V05,
    max_literal_length: 63,
    max_match_length: 127,
    max_offset_code: 31,
    literal_raw_bits: 6,
    offset_raw_bits: 5,
    match_raw_bits: 7,
    literal_table_log: 10,
    offset_table_log: 9,
    match_table_log: 10,
    min_compressed_block: 3,
    require_exact_sequence_bitstream: false,
};

/// Parameters of v0.6 `0xFD2FB526`.
///
/// v0.6 keeps v0.5's literals header and renumbered table types, but the frame descriptor grew a
/// content size, bit 4 became a minimum-match selector and the reserved mask narrowed to `0x20`.
/// The sequence section lost the `dumps` field: literal and match lengths above their base tables
/// are extended by extra bits in the sequence bitstream. Its `MaxLL`/`MaxML`/`MaxOff` are 35/52/28,
/// not v0.5's 63/127/31, and it tracks three repeat offsets instead of one.
pub(crate) const V06_PARAMS: LegacyFormatParams = LegacyFormatParams {
    initial_prev_offset: 1,
    initial_sequence_offset: 1,
    initial_repeat_offsets: [1, 1, 1],
    reject_zero_offset: false,
    frame_header: FrameHeaderSchema::WindowNibble {
        window_log_absolute_min: 12,
        reserved_mask: 0x20,
        content_size: ContentSizeSchema::V06,
        min_match_from_descriptor: false,
    },
    // The reference's descriptor comment calls bit 4 a minimum-match selector (4 when clear, 3
    // when set), but `ZSTDv06_decodeFrameParams` only stores `windowLog` and `frameContentSize`,
    // and `ZSTDv06_decodeSequence` hardcodes `MINMATCH` = 3. Setting bit 4 on the fixture leaves
    // the reference's output unchanged, so match length must not read it. The field stays a
    // parameter for versions whose decoder does consume such a bit; v0.6 fixes it at 3.
    min_match: 3,
    prev_offset_update: PrevOffsetUpdate::UnlessRepeatWithLiterals,
    repeat_offset_schema: RepeatOffsetSchema::Triple,
    repeat_offset_scope: RepeatOffsetScope::PerBlock,
    require_min_match_length: false,
    nb_seq_schema: NbSeqSchema::EscapedMarker,
    huffman_table_scope: HuffmanTableScope::PerBlock,
    sequence_table_scope: SequenceTableScope::PerBlock,
    huffman_table_reader: HuffmanTableReader::Shared,
    literals_header: LegacyLiteralsHeader::V05,
    literal_type_one: LiteralTypeOne::PrecomputedTable,
    length_extension: LengthExtension::Bitstream,
    dumps_field: false,
    sequence_table_encoding: SequenceTableEncoding::V05,
    raw_sequence_table: RawSequenceTable::DefaultNorm,
    sequence_decode_order: SequenceDecodeOrder::V06,
    max_literal_length: 35,
    max_match_length: 52,
    max_offset_code: 28,
    literal_raw_bits: 6,
    offset_raw_bits: 5,
    match_raw_bits: 7,
    literal_table_log: 9,
    offset_table_log: 8,
    match_table_log: 9,
    min_compressed_block: 3,
    require_exact_sequence_bitstream: false,
};

/// Parameters of v0.7 `0xFD2FB527`.
///
/// v0.7 adopts the v1.x frame descriptor: `dictID`, `checksumFlag`, `directMode` and `fcsID` live
/// in the same bit positions, the window descriptor is fractional and its logarithm starts at 10,
/// and the reserved bit is `0x08`. Its literals and sequence payloads stay the v0.5/v0.6 spelling.
/// Two tables now live in the frame context: the Huffman table (`litEntropy`) and the three FSE
/// sequence tables (`fseEntropy`), and the three repeat offsets survive block boundaries starting
/// from `[1, 4, 8]`.
pub(crate) const V07_PARAMS: LegacyFormatParams = LegacyFormatParams {
    initial_prev_offset: 1,
    initial_sequence_offset: 1,
    initial_repeat_offsets: [1, 4, 8],
    reject_zero_offset: false,
    frame_header: FrameHeaderSchema::V07,
    min_match: 3,
    prev_offset_update: PrevOffsetUpdate::UnlessRepeatWithLiterals,
    repeat_offset_schema: RepeatOffsetSchema::Triple,
    repeat_offset_scope: RepeatOffsetScope::FrameContext,
    require_min_match_length: false,
    nb_seq_schema: NbSeqSchema::EscapedMarker,
    huffman_table_scope: HuffmanTableScope::FrameContext,
    sequence_table_scope: SequenceTableScope::FrameContext,
    huffman_table_reader: HuffmanTableReader::Shared,
    literals_header: LegacyLiteralsHeader::V05,
    literal_type_one: LiteralTypeOne::RepeatTable,
    length_extension: LengthExtension::Bitstream,
    dumps_field: false,
    sequence_table_encoding: SequenceTableEncoding::V05,
    raw_sequence_table: RawSequenceTable::DefaultNorm,
    sequence_decode_order: SequenceDecodeOrder::V06,
    max_literal_length: 35,
    max_match_length: 52,
    max_offset_code: 28,
    literal_raw_bits: 6,
    offset_raw_bits: 5,
    match_raw_bits: 7,
    literal_table_log: 9,
    offset_table_log: 8,
    match_table_log: 9,
    min_compressed_block: 3,
    require_exact_sequence_bitstream: false,
};

/// The one version-selection point of the legacy decoder.
///
/// `None` means the format is either current v1.x/magicless (the caller keeps its own path) or a
/// legacy version this build does not decode (the caller reports `UnsupportedLegacyVersion`).
/// A new legacy version is one row here.
pub(crate) fn params_for(format: FrameFormat) -> Option<&'static LegacyFormatParams> {
    Some(match format {
        FrameFormat::V02 => &V02_PARAMS,
        FrameFormat::V03 => &V03_PARAMS,
        FrameFormat::V04 => &V04_PARAMS,
        FrameFormat::V05 => &V05_PARAMS,
        FrameFormat::V06 => &V06_PARAMS,
        FrameFormat::V07 => &V07_PARAMS,
        _ => return None,
    })
}

/// A decoded legacy frame, held whole.
///
/// v0.6 is the first legacy version with a content size and v0.7 keeps one. Only v0.4 and later
/// declare a window; v0.2/v0.3 and a direct-mode v0.7 frame do not. A match may refer to any byte
/// decoded earlier in the frame, so keeping the frame's output is the simplest faithful history;
/// the chunk API below serves it out in pieces. Legacy frames are small (the format predates
/// long-distance matching), and this is a skeleton rather than a claim that every future version
/// should be buffered this way.
#[derive(Debug)]
pub(crate) struct DecodedLegacyFrame {
    pub output: Vec<u8>,
    pub bytes_read: u64,
    pub blocks: usize,
    /// `windowLog` from the v0.4+ window descriptor, or `None` when the header has no descriptor
    /// (v0.2/v0.3, and a direct-mode v0.7 frame).
    pub window_log: Option<u8>,
    /// The declared window size: `1 << windowLog` for v0.4-v0.6, the fractional value for v0.7, and
    /// the content size for a direct-mode v0.7 frame.
    pub window_size: Option<u64>,
    /// The dictionary id a v0.7 header carries, read but not enforced (this decoder has no legacy
    /// dictionary API). `None` when the field is absent or zero.
    pub dict_id: Option<u32>,
    /// Whether a v0.7 header sets descriptor bit 2. v0.7's checksum is not validated here; the
    /// one-shot reference only updates its hash and never compares it either.
    pub checksum_flag: bool,
}

/// Decode one v0.2-v0.7 frame.
///
/// `magic` is the four bytes already read by the caller's version dispatch; `source` starts after
/// it. The header stage validates that the magic is the one belonging to `format`, reads the
/// window descriptor when the version has one, and then the optional content size. The single loop
/// reads block headers, block bodies, and for compressed bodies the literals and sequence sections.
/// The version-specific parts come from `params`.
pub(crate) fn decode_frame(
    magic: [u8; 4],
    mut source: impl Read,
    format: FrameFormat,
    params: &'static LegacyFormatParams,
) -> Result<DecodedLegacyFrame, Error> {
    // Header stage: the legacy header is exactly the magic. `detect_format` has already chosen the
    // version; this is the second half of the same statement, so a caller cannot hand v0.3 bytes to
    // the v0.2 parameters by accident.
    let magic_number = u32::from_le_bytes(magic);
    if Some(magic_number) != format.magic_number() {
        return Err(Error::Corrupt {
            block_index: 0,
            offset: 0,
            reason: "magic number does not match the selected legacy format",
        });
    }

    let mut output = Vec::new();
    let mut bytes_read = 4u64;
    let mut window_log = None;
    let mut window_size = None;
    let mut content_size = None;
    let mut dict_id = None;
    let mut checksum_flag = false;
    let mut min_match = params.min_match;

    // The header is selected by its schema, not by a version test. v0.4-v0.6 have one descriptor
    // byte; v0.7 has the modern descriptor and reuses `FrameDescriptor`'s field layout.
    match params.frame_header {
        FrameHeaderSchema::MagicOnly => {}
        FrameHeaderSchema::WindowNibble {
            window_log_absolute_min,
            reserved_mask,
            content_size: content_size_schema,
            min_match_from_descriptor,
        } => {
            let mut descriptor = [0u8; 1];
            read_exact(
                &mut source,
                &mut descriptor,
                Section::FrameHeader,
                0,
                bytes_read,
            )?;
            bytes_read += 1;
            let descriptor = descriptor[0];
            let log = decode_window_descriptor(descriptor, window_log_absolute_min, reserved_mask)?;
            window_log = Some(log);
            window_size = Some(1u64 << log);
            if min_match_from_descriptor {
                min_match = if descriptor & 0x10 != 0 { 4 } else { 3 };
            }
            content_size = read_content_size(
                &mut source,
                descriptor,
                content_size_schema,
                &mut bytes_read,
            )?;
        }
        FrameHeaderSchema::V07 => {
            let header = read_v07_header(&mut source, &mut bytes_read)?;
            window_log = header.window_log;
            window_size = header.window_size;
            content_size = header.content_size;
            dict_id = header.dict_id;
            checksum_flag = header.checksum_flag;
        }
    }

    let mut context = LegacyFrameContext::new(params);
    let mut block_index = 0usize;

    loop {
        let mut header = [0u8; 3];
        read_exact(
            &mut source,
            &mut header,
            Section::BlockHeader,
            block_index,
            bytes_read,
        )?;
        bytes_read += 3;

        let block_type = header[0] >> 6;
        let content_size =
            header[2] as usize + ((header[1] as usize) << 8) + (((header[0] & 7) as usize) << 16);
        if content_size > LEGACY_BLOCK_SIZE {
            return Err(Error::Corrupt {
                block_index,
                offset: bytes_read - 3,
                reason: "block size exceeds the legacy 128 KiB limit",
            });
        }
        let block_output_start = output.len();

        match block_type {
            // bt_compressed
            0 => {
                let body_offset = bytes_read;
                let mut body = vec![0u8; content_size];
                read_exact(
                    &mut source,
                    &mut body,
                    Section::BlockBody,
                    block_index,
                    body_offset,
                )?;
                bytes_read += content_size as u64;
                decode_compressed_block(
                    &body,
                    &mut output,
                    params,
                    &mut context,
                    min_match,
                    block_index,
                    body_offset,
                )?;
            }
            // bt_raw
            1 => {
                let start = output.len();
                output.resize(start + content_size, 0);
                read_exact(
                    &mut source,
                    &mut output[start..],
                    Section::BlockBody,
                    block_index,
                    bytes_read,
                )?;
                bytes_read += content_size as u64;
            }
            // bt_rle
            2 => {
                let mut literal = [0u8; 1];
                read_exact(
                    &mut source,
                    &mut literal,
                    Section::BlockBody,
                    block_index,
                    bytes_read,
                )?;
                bytes_read += 1;
                output.resize(output.len() + content_size, literal[0]);
            }
            // bt_end
            3 => break,
            // Two bits cannot hold anything else.
            _ => unreachable!("block type is two bits"),
        }

        if output.len() - block_output_start > LEGACY_BLOCK_SIZE {
            return Err(Error::Corrupt {
                block_index,
                offset: bytes_read,
                reason: "a block produced more than 128 KiB",
            });
        }
        block_index += 1;
    }

    if let Some(declared) = content_size {
        if output.len() as u64 != declared {
            return Err(Error::ContentSizeMismatch {
                declared,
                actual: output.len() as u64,
            });
        }
    }

    Ok(DecodedLegacyFrame {
        output,
        bytes_read,
        blocks: block_index,
        window_log,
        window_size,
        dict_id,
        checksum_flag,
    })
}

/// Decode a v0.4-v0.6 window descriptor byte into `windowLog`.
///
/// `windowLog = (byte & 15) + minimum`; the absolute minimum moved from 11 in v0.4/v0.5 to 12 in
/// v0.6. The reserved mask also moved: v0.4/v0.5 reserve bits 7-4, while v0.6 reserves only bit 5
/// and uses bit 4 for the minimum match length. The reference checks the reserved bits before it
/// returns the parameters, so a frame with garbage there is refused rather than decoded with a
/// smaller or larger window.
fn decode_window_descriptor(
    descriptor: u8,
    window_log_absolute_min: u8,
    reserved_mask: u8,
) -> Result<u8, Error> {
    if descriptor & reserved_mask != 0 {
        if reserved_mask == 0xF0 {
            return Err(Error::ReservedWindowDescriptorBits { descriptor });
        }
        return Err(Error::ReservedFrameDescriptorBits {
            descriptor,
            mask: reserved_mask,
        });
    }
    Ok((descriptor & 0x0F) + window_log_absolute_min)
}

/// The fields a v0.7 frame header contributes to the decoder.
#[derive(Debug)]
struct V07Header {
    window_log: Option<u8>,
    window_size: Option<u64>,
    content_size: Option<u64>,
    dict_id: Option<u32>,
    checksum_flag: bool,
}

/// Read the v0.7 header after the magic.
///
/// This deliberately reuses [`FrameDescriptor`] from the v1.x parser: v0.7's descriptor has the
/// same `dictID`/`checksum`/`directMode`/`fcsID` bit positions, the same reserved bit 3, and the
/// same field-size rules. Only the payload spelling differs from v1.x, and only in that v0.7's
/// `directMode` byte is called `single_segment_flag` there. A non-direct frame carries one
/// fractional-window byte: `windowLog = (byte >> 3) + 10`,
/// `windowSize = (1 << windowLog) + ((1 << windowLog) >> 3) * (byte & 7)`.
/// The `Corrupt` answer for an invalid v0.7 header flag, at the field's offset.
///
/// Both size flags are one byte in the descriptor and both reject with `block_index: 0` and the
/// offset reached so far; only the reason differs. Returning the mapper keeps that shared shape in
/// one place instead of two identical closures.
fn corrupt_v07_header<E>(reason: &'static str, offset: u64) -> impl FnOnce(E) -> Error {
    move |_| Error::Corrupt {
        block_index: 0,
        offset,
        reason,
    }
}

fn read_v07_header(source: &mut impl Read, bytes_read: &mut u64) -> Result<V07Header, Error> {
    let mut descriptor = [0u8; 1];
    read_exact(
        source,
        &mut descriptor,
        Section::FrameHeader,
        0,
        *bytes_read,
    )?;
    *bytes_read += 1;
    let descriptor = descriptor[0];
    let fields = FrameDescriptor(descriptor);

    // v0.7 reserves bit 3 only. Bit 4 is documented as unused and may be any value.
    if fields.reserved_flag() {
        return Err(Error::ReservedFrameDescriptorBits {
            descriptor,
            mask: 0x08,
        });
    }

    let mut window_log = None;
    let mut window_size = None;
    if !fields.single_segment_flag() {
        let mut window_descriptor = [0u8; 1];
        read_exact(
            source,
            &mut window_descriptor,
            Section::FrameHeader,
            0,
            *bytes_read,
        )?;
        *bytes_read += 1;
        let window_descriptor = window_descriptor[0];
        let log = (window_descriptor >> 3) + V07_WINDOWLOG_ABSOLUTEMIN;
        if log > V07_WINDOWLOG_MAX {
            return Err(Error::WindowLogTooLarge { window_log: log });
        }
        let base = 1u64 << log;
        window_log = Some(log);
        window_size = Some(base + (base >> 3) * u64::from(window_descriptor & 7));
    }

    let dict_len = fields.dictionary_id_bytes().map_err(corrupt_v07_header(
        "v0.7 dictionary-id size flag is invalid",
        *bytes_read,
    ))? as usize;
    let mut dict_id = None;
    if dict_len != 0 {
        let mut bytes = [0u8; 8];
        read_exact(
            source,
            &mut bytes[..dict_len],
            Section::FrameHeader,
            0,
            *bytes_read,
        )?;
        *bytes_read += dict_len as u64;
        let mut value = 0u32;
        for (index, byte) in bytes[..dict_len].iter().enumerate() {
            value |= u32::from(*byte) << (8 * index);
        }
        if value != 0 {
            dict_id = Some(value);
        }
    }

    let fcs_len = fields
        .frame_content_size_bytes()
        .map_err(corrupt_v07_header(
            "v0.7 content-size flag is invalid",
            *bytes_read,
        ))? as usize;
    let mut content_size = None;
    if fcs_len != 0 {
        let mut bytes = [0u8; 8];
        read_exact(
            source,
            &mut bytes[..fcs_len],
            Section::FrameHeader,
            0,
            *bytes_read,
        )?;
        *bytes_read += fcs_len as u64;
        let mut value = 0u64;
        for (index, byte) in bytes[..fcs_len].iter().enumerate() {
            value |= u64::from(*byte) << (8 * index);
        }
        if fcs_len == 2 {
            value += 256;
        }
        content_size = Some(value);
    }

    // The reference's `if (!windowSize) windowSize = frameContentSize;` covers direct mode and the
    // (impossible for v0.7) non-direct frame without a window byte.
    if window_size.is_none() {
        window_size = content_size;
    }
    if let Some(size) = window_size {
        if size > (1u64 << V07_WINDOWLOG_MAX) {
            return Err(Error::WindowSizeTooLarge { window_size: size });
        }
    }

    Ok(V07Header {
        window_log,
        window_size,
        content_size,
        dict_id,
        checksum_flag: fields.content_checksum_flag(),
    })
}

/// Read the optional content-size field that follows a v0.6 frame descriptor.
///
/// Descriptor bits 6-7 select the field size: 0 (unknown), 1, 2 or 8 bytes. The two-byte spelling
/// stores `size - 256`, exactly as `ZSTDv06_getFrameParams` does. An unknown or absent field
/// returns `None`; it is not the same as a declared size of zero.
fn read_content_size(
    source: &mut impl Read,
    descriptor: u8,
    schema: ContentSizeSchema,
    bytes_read: &mut u64,
) -> Result<Option<u64>, Error> {
    if schema != ContentSizeSchema::V06 {
        return Ok(None);
    }
    let field_size = match descriptor >> 6 {
        0 => return Ok(None),
        1 => 1,
        2 => 2,
        _ => 8,
    };
    let mut bytes = [0u8; 8];
    read_exact(
        source,
        &mut bytes[..field_size],
        Section::FrameHeader,
        0,
        *bytes_read,
    )?;
    *bytes_read += field_size as u64;
    let value = match field_size {
        1 => bytes[0] as u64,
        2 => u16::from_le_bytes([bytes[0], bytes[1]]) as u64 + 256,
        _ => u64::from_le_bytes(bytes),
    };
    Ok(Some(value))
}

/// Read exactly `buf.len()` bytes, turning a short source into a section-specific error.
fn read_exact(
    source: &mut impl Read,
    buf: &mut [u8],
    section: Section,
    block_index: usize,
    offset: u64,
) -> Result<(), Error> {
    let mut filled = 0;
    while filled < buf.len() {
        match source.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(Error::TruncatedFrame {
                    section,
                    block_index,
                    offset,
                    needed: buf.len(),
                    available: filled,
                })
            }
            Ok(n) => filled += n,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(source) => {
                return Err(Error::Read {
                    section,
                    block_index,
                    source,
                })
            }
        }
    }
    Ok(())
}

/// The entropy state that can outlive one compressed block.
///
/// v0.2-v0.6 reset it for every block; v0.7 keeps the Huffman table (`litEntropy`),
/// the three sequence tables (`fseEntropy`) and the three repeat offsets in the frame context.
struct LegacyFrameContext {
    huffman: HuffmanTable,
    lit_entropy: bool,
    sequence_tables: [Option<SymbolTable>; 3],
    fse_entropy: bool,
    repeat_offsets: [usize; 3],
}

impl LegacyFrameContext {
    fn new(params: &LegacyFormatParams) -> Self {
        Self {
            huffman: HuffmanTable::new(),
            lit_entropy: false,
            sequence_tables: [None, None, None],
            fse_entropy: false,
            repeat_offsets: params.initial_repeat_offsets,
        }
    }
}

/// Decode one compressed block: literals first, then the sequence section, appending to `output`.
fn decode_compressed_block(
    body: &[u8],
    output: &mut Vec<u8>,
    params: &LegacyFormatParams,
    context: &mut LegacyFrameContext,
    min_match: usize,
    block_index: usize,
    body_offset: u64,
) -> Result<(), Error> {
    if body.len() < params.min_compressed_block {
        return Err(Error::Corrupt {
            block_index,
            offset: body_offset,
            reason: "compressed block is shorter than this legacy version's minimum",
        });
    }

    let output_start = output.len();
    let (literals, literals_used) =
        decode_literals(body, params, context, block_index, body_offset)?;
    decode_sequences(
        &body[literals_used..],
        &literals,
        output,
        params,
        context,
        min_match,
        block_index,
        body_offset + literals_used as u64,
    )?;

    if output.len() - output_start > LEGACY_BLOCK_SIZE {
        return Err(Error::Corrupt {
            block_index,
            offset: body_offset,
            reason: "compressed block produced more than 128 KiB",
        });
    }
    Ok(())
}

/// Decode the literals section of a compressed block.
///
/// Returns the regenerated literals and the number of bytes the section occupied in `body`. The
/// version chooses only which header schema parses the section; the Huffman table and stream
/// decoders are shared.
fn decode_literals(
    body: &[u8],
    params: &LegacyFormatParams,
    context: &mut LegacyFrameContext,
    block_index: usize,
    body_offset: u64,
) -> Result<(Vec<u8>, usize), Error> {
    match params.literals_header {
        LegacyLiteralsHeader::Compact => {
            decode_literals_compact(body, params, context, block_index, body_offset)
        }
        LegacyLiteralsHeader::V05 => {
            decode_literals_v05(body, params, context, block_index, body_offset)
        }
    }
}

/// v0.2-v0.4 literals: selector in the low two bits, fixed three/four/five-byte headers.
fn decode_literals_compact(
    body: &[u8],
    params: &LegacyFormatParams,
    context: &mut LegacyFrameContext,
    block_index: usize,
    body_offset: u64,
) -> Result<(Vec<u8>, usize), Error> {
    let spelling = body[0] & 3;
    match spelling {
        // IS_RAW
        1 => {
            let literal_size = ((u32::from_le_bytes([body[0], body[1], body[2], body[3]])
                & 0xFF_FFFF)
                >> 2) as usize;
            if literal_size > LEGACY_BLOCK_SIZE {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "raw literals exceed the legacy block size",
                });
            }
            if body.len() < 3 + literal_size {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "raw literals run past the compressed block",
                });
            }
            Ok((body[3..3 + literal_size].to_vec(), 3 + literal_size))
        }
        // IS_RLE
        2 => {
            let literal_size = ((u32::from_le_bytes([body[0], body[1], body[2], body[3]])
                & 0xFF_FFFF)
                >> 2) as usize;
            if literal_size > LEGACY_BLOCK_SIZE {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "RLE literals exceed the legacy block size",
                });
            }
            Ok((vec![body[3]; literal_size], 4))
        }
        // Huffman; the reference's `default:` shares case 0, so 3 lands here too.
        _ => {
            if body.len() < 6 {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "Huffman literals header needs six bytes",
                });
            }
            let literal_size = ((u32::from_le_bytes([body[0], body[1], body[2], body[3]])
                & 0x1F_FFFF)
                >> 2) as usize;
            let compressed_size = ((u32::from_le_bytes([body[2], body[3], body[4], body[5]])
                & 0xFF_FFFF)
                >> 5) as usize;
            if literal_size > LEGACY_BLOCK_SIZE {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "Huffman literals exceed the legacy block size",
                });
            }
            if compressed_size + 5 > body.len() {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "Huffman literals run past the compressed block",
                });
            }
            let literals = huffman_literals(
                &body[5..5 + compressed_size],
                literal_size,
                params,
                HuffmanTableSource::Fresh,
                false,
                context,
                block_index,
                body_offset + 5,
            )?;
            Ok((literals, 5 + compressed_size))
        }
    }
}

/// v0.5 literals: selector in the high two bits, a header-length field in bits 5-4, and a
/// Huffman payload that may be one stream (`bit 4`) or four.
///
/// The header layouts are the reference's `ZSTDv05_decodeLiteralsBlock`. `IS_PCH` (the precomputed
/// table spelling) needs a table from a dictionary; a standalone frame cannot reach it.
fn decode_literals_v05(
    body: &[u8],
    params: &LegacyFormatParams,
    context: &mut LegacyFrameContext,
    block_index: usize,
    body_offset: u64,
) -> Result<(Vec<u8>, usize), Error> {
    let spelling = body[0] >> 6;
    let lh_size = (body[0] >> 4) & 3;
    match spelling {
        // IS_HUFv05
        0 => {
            if body.len() < 5 {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "v0.5 Huffman literals header needs five bytes",
                });
            }
            let (header_len, literal_size, compressed_size, single_stream) = match lh_size {
                0 | 1 => (
                    3,
                    (((body[0] & 15) as usize) << 6) + (body[1] >> 2) as usize,
                    (((body[1] & 3) as usize) << 8) + body[2] as usize,
                    body[0] & 16 != 0,
                ),
                2 => (
                    4,
                    (((body[0] & 15) as usize) << 10)
                        + ((body[1] as usize) << 2)
                        + (body[2] >> 6) as usize,
                    (((body[2] & 63) as usize) << 8) + body[3] as usize,
                    false,
                ),
                _ => (
                    5,
                    (((body[0] & 15) as usize) << 14)
                        + ((body[1] as usize) << 6)
                        + (body[2] >> 2) as usize,
                    (((body[2] & 3) as usize) << 16) + ((body[3] as usize) << 8) + body[4] as usize,
                    false,
                ),
            };
            if literal_size > LEGACY_BLOCK_SIZE {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "v0.5 Huffman literals exceed the legacy block size",
                });
            }
            if header_len + compressed_size > body.len() {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "v0.5 Huffman literals run past the compressed block",
                });
            }
            let literals = huffman_literals(
                &body[header_len..header_len + compressed_size],
                literal_size,
                params,
                HuffmanTableSource::Fresh,
                single_stream,
                context,
                block_index,
                body_offset + header_len as u64,
            )?;
            Ok((literals, header_len + compressed_size))
        }
        // Type 1 changed meaning: v0.5/v0.6 `IS_PCH`, v0.7 `lbt_repeat`.
        1 => match params.literal_type_one {
            LiteralTypeOne::PrecomputedTable => Err(Error::Corrupt {
                block_index,
                offset: body_offset,
                reason: "precomputed Huffman literals need a dictionary's static table",
            }),
            LiteralTypeOne::RepeatTable => {
                decode_repeated_literals(body, params, context, block_index, body_offset)
            }
        },
        // IS_RAW
        2 => {
            let (header_len, literal_size) = v05_raw_or_rle_size(body, lh_size);
            if literal_size > LEGACY_BLOCK_SIZE {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "v0.5 raw literals exceed the legacy block size",
                });
            }
            if header_len + literal_size > body.len() {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "v0.5 raw literals run past the compressed block",
                });
            }
            Ok((
                body[header_len..header_len + literal_size].to_vec(),
                header_len + literal_size,
            ))
        }
        // IS_RLE
        _ => {
            let (header_len, literal_size) = v05_raw_or_rle_size(body, lh_size);
            if literal_size > LEGACY_BLOCK_SIZE {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "v0.5 RLE literals exceed the legacy block size",
                });
            }
            if header_len + 1 > body.len() {
                return Err(Error::Corrupt {
                    block_index,
                    offset: body_offset,
                    reason: "v0.5 RLE literals have no repeated byte",
                });
            }
            Ok((vec![body[header_len]; literal_size], header_len + 1))
        }
    }
}

/// The shared v0.5 raw/RLE header: one, two or three bytes, size in the low bits of the first.
fn v05_raw_or_rle_size(body: &[u8], lh_size: u8) -> (usize, usize) {
    match lh_size {
        0 | 1 => (1, (body[0] & 31) as usize),
        2 => (2, (((body[0] & 15) as usize) << 8) + body[1] as usize),
        _ => (
            3,
            (((body[0] & 15) as usize) << 16) + ((body[1] as usize) << 8) + body[2] as usize,
        ),
    }
}

/// Decode a v0.7 `lbt_repeat` literals section.
///
/// The reference only supports `lhSize == 1`, the 2-2-10-10 header, and always decodes one stream
/// with the frame context's table. No table description follows the header.
fn decode_repeated_literals(
    body: &[u8],
    params: &LegacyFormatParams,
    context: &mut LegacyFrameContext,
    block_index: usize,
    body_offset: u64,
) -> Result<(Vec<u8>, usize), Error> {
    if body.len() < 3 {
        return Err(Error::Corrupt {
            block_index,
            offset: body_offset,
            reason: "repeated Huffman literals header needs three bytes",
        });
    }
    if (body[0] >> 4) & 3 != 1 {
        return Err(Error::Corrupt {
            block_index,
            offset: body_offset,
            reason: "repeated Huffman literals only support the 2-2-10-10 header",
        });
    }
    let literal_size = (((body[0] & 15) as usize) << 6) + (body[1] >> 2) as usize;
    let compressed_size = (((body[1] & 3) as usize) << 8) + body[2] as usize;
    if literal_size > LEGACY_BLOCK_SIZE {
        return Err(Error::Corrupt {
            block_index,
            offset: body_offset,
            reason: "repeated Huffman literals exceed the legacy block size",
        });
    }
    if 3 + compressed_size > body.len() {
        return Err(Error::Corrupt {
            block_index,
            offset: body_offset,
            reason: "repeated Huffman literals run past the compressed block",
        });
    }
    let literals = huffman_literals(
        &body[3..3 + compressed_size],
        literal_size,
        params,
        HuffmanTableSource::Reused,
        true,
        context,
        block_index,
        body_offset + 3,
    )?;
    Ok((literals, 3 + compressed_size))
}

/// Where a Huffman literals section gets its table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HuffmanTableSource {
    /// The section starts with a table description; build it into the frame context.
    Fresh,
    /// Reuse the table already in the frame context (`lbt_repeat`).
    Reused,
}

/// Decode a legacy Huffman literals payload.
///
/// The payload starts with the weight header. v0.2-v0.4 then always carry the fixed four-stream
/// jump table and four backward bitstreams (`HUF_decompress4X2` or `4X4`). v0.5 may instead carry a
/// single backward bitstream; the extra `single_stream` flag comes from its literals header. The
/// table encoding itself is shared in both cases.
#[allow(clippy::too_many_arguments)]
fn huffman_literals(
    source: &[u8],
    output_size: usize,
    params: &LegacyFormatParams,
    table_source: HuffmanTableSource,
    single_stream: bool,
    context: &mut LegacyFrameContext,
    block_index: usize,
    section_offset: u64,
) -> Result<Vec<u8>, Error> {
    let header_len = match table_source {
        HuffmanTableSource::Fresh => {
            if source.is_empty() {
                return Err(Error::Corrupt {
                    block_index,
                    offset: section_offset,
                    reason: "empty Huffman literals payload",
                });
            }
            let header_len = match params.huffman_table_reader {
                HuffmanTableReader::LegacyStateZero => {
                    read_huffman_table(&mut context.huffman, source, block_index, section_offset)?
                }
                HuffmanTableReader::Shared => context.huffman.build_decoder(source)? as usize,
            };
            if params.huffman_table_scope == HuffmanTableScope::FrameContext {
                context.lit_entropy = true;
            }
            header_len
        }
        HuffmanTableSource::Reused => {
            if params.huffman_table_scope != HuffmanTableScope::FrameContext {
                return Err(Error::Corrupt {
                    block_index,
                    offset: section_offset,
                    reason: "this legacy version has no frame-context Huffman table to repeat",
                });
            }
            if !context.lit_entropy {
                return Err(Error::HuffmanTableNotInContext { block_index });
            }
            0
        }
    };
    let table = &context.huffman;
    let streams = &source[header_len..];

    if single_stream {
        if streams.is_empty() {
            return Err(Error::Corrupt {
                block_index,
                offset: section_offset + header_len as u64,
                reason: "empty single-stream Huffman literals payload",
            });
        }
        let mut bits = BitReaderReversed::new(streams);
        skip_end_marker(&mut bits, block_index, section_offset)?;
        let mut decoder = HuffmanDecoder::new(table);
        decoder.init_state(&mut bits);
        let mut output = Vec::with_capacity(output_size);
        while output.len() < output_size {
            output.push(decoder.decode_symbol());
            decoder.next_state(&mut bits);
        }
        return Ok(output);
    }

    // Jump table (6 bytes) plus at least one byte in each of four streams.
    if streams.len() < 10 {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset + header_len as u64,
            reason: "Huffman literals stream is shorter than its four-stream jump table",
        });
    }

    let length1 = u16::from_le_bytes([streams[0], streams[1]]) as usize;
    let length2 = u16::from_le_bytes([streams[2], streams[3]]) as usize;
    let length3 = u16::from_le_bytes([streams[4], streams[5]]) as usize;
    let first = 6usize;
    let second = first.checked_add(length1).ok_or(Error::Corrupt {
        block_index,
        offset: section_offset,
        reason: "Huffman stream jump table overflows",
    })?;
    let third = second.checked_add(length2).ok_or(Error::Corrupt {
        block_index,
        offset: section_offset,
        reason: "Huffman stream jump table overflows",
    })?;
    let fourth = third.checked_add(length3).ok_or(Error::Corrupt {
        block_index,
        offset: section_offset,
        reason: "Huffman stream jump table overflows",
    })?;
    if fourth > streams.len() {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset + header_len as u64,
            reason: "Huffman stream jump table runs past the literals payload",
        });
    }

    let segments = [
        &streams[first..second],
        &streams[second..third],
        &streams[third..fourth],
        &streams[fourth..],
    ];
    let mut output = Vec::with_capacity(output_size);
    for segment in segments {
        if segment.is_empty() {
            return Err(Error::Corrupt {
                block_index,
                offset: section_offset + header_len as u64,
                reason: "empty Huffman stream",
            });
        }
        let mut bits = BitReaderReversed::new(segment);
        skip_end_marker(&mut bits, block_index, section_offset)?;
        let mut decoder = HuffmanDecoder::new(table);
        decoder.init_state(&mut bits);
        while bits.bits_remaining() > -(table.max_num_bits as isize) {
            if output.len() == output_size {
                return Err(Error::Corrupt {
                    block_index,
                    offset: section_offset,
                    reason: "Huffman literals decoded past their declared size",
                });
            }
            output.push(decoder.decode_symbol());
            decoder.next_state(&mut bits);
        }
    }

    if output.len() != output_size {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "Huffman literals decoded to the wrong size",
        });
    }
    Ok(output)
}

/// Build a legacy Huffman table, returning the bytes its header consumed.
///
/// `HUF_readStats` in `zstd_v02.c` has three header spellings, and its FSE weight decoder has the
/// old state-based termination rule rather than the v1.x reader's "bits exhausted" one. Both are
/// implemented here; only the table construction itself is shared with v1.x.
fn read_huffman_table(
    table: &mut HuffmanTable,
    source: &[u8],
    block_index: usize,
    section_offset: u64,
) -> Result<usize, Error> {
    let header = match source.first() {
        Some(&header) => header,
        None => {
            return Err(Error::Corrupt {
                block_index,
                offset: section_offset,
                reason: "empty legacy Huffman table description",
            })
        }
    };
    if header >= 242 {
        // HUF_readStats: static int l[14] = { 1, 2, 3, 4, 7, 8, 15, 16, 31, 32, 63, 64, 127, 128 };
        const RLE_WEIGHT_COUNTS: [usize; 14] = [1, 2, 3, 4, 7, 8, 15, 16, 31, 32, 63, 64, 127, 128];
        let count = RLE_WEIGHT_COUNTS[(header - 242) as usize];
        table.build_from_weights(&vec![1u8; count])?;
        return Ok(1);
    }

    if header >= 128 {
        // Incompressible: direct four-bit weights, two per byte.
        let count = header as usize - 127;
        let encoded = count.div_ceil(2);
        if 1 + encoded > source.len() {
            return Err(Error::Corrupt {
                block_index,
                offset: section_offset,
                reason: "legacy Huffman weight list runs past its header",
            });
        }
        let mut weights = Vec::with_capacity(count);
        for index in 0..count {
            let byte = source[1 + index / 2];
            weights.push(if index % 2 == 0 {
                byte >> 4
            } else {
                byte & 0x0F
            });
        }
        table.build_from_weights(&weights)?;
        return Ok(1 + encoded);
    }

    // FSE-compressed weights. `header` is the total size of the weight description that follows
    // the one-byte length, including its own FSE table description.
    if 1 + header as usize > source.len() {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "legacy Huffman weight description runs past its header",
        });
    }
    let payload = &source[1..1 + header as usize];
    let mut fse = FSETable::new(255);
    let table_bytes = fse.build_decoder(payload, 6)?;
    if table_bytes >= payload.len() {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "legacy Huffman weight FSE table has no bitstream",
        });
    }

    let mut bits = BitReaderReversed::new(&payload[table_bytes..]);
    skip_end_marker(&mut bits, block_index, section_offset)?;
    let symbol_table = SymbolTable::Fse(fse);
    let mut state1 = symbol_table.init(&mut bits);
    let mut state2 = symbol_table.init(&mut bits);
    let mut weights = Vec::new();
    loop {
        // `FSE_decompress_usingDTable_generic`'s tail loop: stop when the stream has ended and the
        // first state is zero, before emitting that state's symbol.
        if bits.bits_remaining() == 0 && state1 == 0 {
            break;
        }
        if weights.len() >= 255 {
            return Err(Error::Corrupt {
                block_index,
                offset: section_offset,
                reason: "legacy Huffman weight list exceeds 255 entries",
            });
        }
        weights.push(symbol_table.decode(&mut state1, &mut bits));

        if bits.bits_remaining() == 0 && state2 == 0 {
            break;
        }
        if weights.len() >= 255 {
            return Err(Error::Corrupt {
                block_index,
                offset: section_offset,
                reason: "legacy Huffman weight list exceeds 255 entries",
            });
        }
        weights.push(symbol_table.decode(&mut state2, &mut bits));
    }
    if bits.bits_remaining() != 0 || state1 != 0 || state2 != 0 {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "legacy Huffman weight bitstream did not end in both zero states",
        });
    }

    table.build_from_weights(&weights)?;
    Ok(1 + header as usize)
}

/// Skip the zero padding at the end of a backward bitstream and its first one bit.
///
/// The old `BIT_initDStream` folds this into initialisation (`bitsConsumed = 8 - highbit(last)`).
/// Our shared reader leaves it to the caller, as the v1.x literals decoder does.
fn skip_end_marker(
    bits: &mut BitReaderReversed<'_>,
    block_index: usize,
    offset: u64,
) -> Result<(), Error> {
    let mut skipped = 0;
    loop {
        let value = bits.get_bits(1);
        skipped += 1;
        if value == 1 {
            return Ok(());
        }
        if skipped > 8 {
            return Err(Error::Corrupt {
                block_index,
                offset,
                reason: "bitstream has no end marker",
            });
        }
    }
}

/// One decoded FSE/RLE/raw symbol table.
#[derive(Clone, Debug)]
enum SymbolTable {
    Fse(FSETable),
    Rle(u8),
    Raw { bits: u8 },
}

impl SymbolTable {
    fn init(&self, bits: &mut BitReaderReversed<'_>) -> u32 {
        match self {
            Self::Fse(table) => bits.get_bits(table.accuracy_log) as u32,
            Self::Rle(_) => 0,
            Self::Raw { bits: log } => bits.get_bits(*log) as u32,
        }
    }

    /// The symbol the current state points at, without consuming any bits.
    fn peek(&self, state: u32) -> u8 {
        match self {
            Self::Fse(table) => table.decode[state as usize].symbol,
            Self::Rle(symbol) => *symbol,
            Self::Raw { .. } => state as u8,
        }
    }

    /// Consume the bits that move the state to the next symbol.
    fn update(&self, state: &mut u32, bits: &mut BitReaderReversed<'_>) {
        match self {
            Self::Fse(table) => {
                let entry = table.decode[*state as usize];
                *state = entry.base_line + bits.get_bits(entry.num_bits) as u32;
            }
            Self::Rle(_) => {}
            Self::Raw { bits: log } => {
                *state = bits.get_bits(*log) as u32;
            }
        }
    }

    /// Peek the symbol and update the state, in that order.
    fn decode(&self, state: &mut u32, bits: &mut BitReaderReversed<'_>) -> u8 {
        let symbol = self.peek(*state);
        self.update(state, bits);
        symbol
    }
}

/// Read a legacy sequence count, returning it and the bytes its spelling occupied.
///
/// v0.5 and v0.6/v0.7 share the one-byte form and its two-byte extension. The **only** difference
/// is the `EscapedMarker` arm's `first == 0xFF` branch: v0.5 treats `0xFF` as the ordinary two-byte
/// value `((0xFF - 0x80) << 8) | second`, while v0.6/v0.7 read a little-endian `u16` and add
/// `LONGNBSEQ` (`0x7F00`). The long form therefore cannot encode a count below 32 512.
fn decode_nb_sequences(
    source: &[u8],
    schema: NbSeqSchema,
    block_index: usize,
    section_offset: u64,
) -> Result<(usize, usize), Error> {
    let first = match source.first() {
        Some(byte) => *byte,
        None => {
            return Err(Error::Corrupt {
                block_index,
                offset: section_offset,
                reason: "sequence section has no sequence count",
            })
        }
    };

    match schema {
        NbSeqSchema::U16Le => Ok((u16::from_le_bytes([source[0], source[1]]) as usize, 2)),
        NbSeqSchema::OneByte | NbSeqSchema::EscapedMarker => {
            if first == 0 {
                return Ok((0, 1));
            }
            if first <= 0x7F {
                return Ok((first as usize, 1));
            }
            if schema == NbSeqSchema::EscapedMarker && first == 0xFF {
                if source.len() < 3 {
                    return Err(Error::Corrupt {
                        block_index,
                        offset: section_offset,
                        reason: "long sequence count is missing its two little-endian bytes",
                    });
                }
                let extra = u16::from_le_bytes([source[1], source[2]]) as usize;
                return Ok((extra + LONG_NBSEQ, 3));
            }
            if source.len() < 2 {
                return Err(Error::Corrupt {
                    block_index,
                    offset: section_offset,
                    reason: "two-byte sequence count is missing its second byte",
                });
            }
            Ok(((((first as usize) - 0x80) << 8) | source[1] as usize, 2))
        }
    }
}

/// Decode the sequence section of a compressed block and execute its sequences against `output`.
#[allow(clippy::too_many_arguments)]
fn decode_sequences(
    source: &[u8],
    literals: &[u8],
    output: &mut Vec<u8>,
    params: &LegacyFormatParams,
    context: &mut LegacyFrameContext,
    min_match: usize,
    block_index: usize,
    section_offset: u64,
) -> Result<(), Error> {
    if params.nb_seq_schema == NbSeqSchema::U16Le && source.len() < 5 {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "sequence section is shorter than its fixed header",
        });
    }

    let (nb_sequences, mut position) =
        decode_nb_sequences(source, params.nb_seq_schema, block_index, section_offset)?;
    if nb_sequences == 0 && params.nb_seq_schema != NbSeqSchema::U16Le {
        // v0.5 and v0.6 return after the single zero byte: there is no control byte, no dumps,
        // no tables and no bitstream. Only the last literal segment remains.
        output.extend_from_slice(literals);
        return Ok(());
    }
    if position >= source.len() {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset + position as u64,
            reason: "sequence section has no control byte",
        });
    }
    let control = source[position];
    position += 1;

    let literal_length_type = (control >> 6) & 3;
    let offset_type = (control >> 4) & 3;
    let match_length_type = (control >> 2) & 3;

    // The old dumps length: bit 1 chooses a big-endian 16-bit length in the next two bytes;
    // otherwise the next byte is the low eight bits and bit 0 of the control byte is bit 8.
    // v0.6 removed the field entirely.
    let dumps_length = if !params.dumps_field {
        0
    } else if control & 2 != 0 {
        if position + 2 > source.len() {
            return Err(Error::Corrupt {
                block_index,
                offset: section_offset + position as u64,
                reason: "sequence dumps length runs past the section",
            });
        }
        let length = source[position + 1] as usize + ((source[position] as usize) << 8);
        position += 2;
        length
    } else {
        if position + 1 > source.len() {
            return Err(Error::Corrupt {
                block_index,
                offset: section_offset + position as u64,
                reason: "sequence dumps length runs past the section",
            });
        }
        let length = source[position] as usize + (((control & 1) as usize) << 8);
        position += 1;
        length
    };
    if position + dumps_length > source.len() {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset + position as u64,
            reason: "sequence dumps run past the section",
        });
    }
    let dumps = &source[position..position + dumps_length];
    position += dumps_length;

    let ll_table = read_symbol_table(
        source,
        &mut position,
        literal_length_type,
        params,
        0,
        params.max_literal_length,
        params.literal_table_log,
        params.literal_raw_bits,
        context,
        block_index,
        section_offset,
    )?;
    let of_table = read_symbol_table(
        source,
        &mut position,
        offset_type,
        params,
        1,
        params.max_offset_code,
        params.offset_table_log,
        params.offset_raw_bits,
        context,
        block_index,
        section_offset,
    )?;
    let ml_table = read_symbol_table(
        source,
        &mut position,
        match_length_type,
        params,
        2,
        params.max_match_length,
        params.match_table_log,
        params.match_raw_bits,
        context,
        block_index,
        section_offset,
    )?;

    if params.sequence_table_scope == SequenceTableScope::FrameContext && nb_sequences != 0 {
        context.fse_entropy = true;
    }

    let bitstream = &source[position..];
    let mut bits = BitReaderReversed::new(bitstream);
    skip_end_marker(&mut bits, block_index, section_offset + position as u64)?;

    // The reference initialises the three states in this order: LL, Off, ML.
    let mut ll_state = ll_table.init(&mut bits);
    let mut of_state = of_table.init(&mut bits);
    let mut ml_state = ml_table.init(&mut bits);

    let mut literal_position = 0usize;

    if params.repeat_offset_schema == RepeatOffsetSchema::Triple {
        debug_assert_eq!(
            params.sequence_decode_order,
            SequenceDecodeOrder::V06,
            "the triple repeat-offset schema is the v0.6 sequence order"
        );
        let persist_repeats = params.repeat_offset_scope == RepeatOffsetScope::FrameContext;
        let mut previous_offsets = if persist_repeats {
            context.repeat_offsets
        } else {
            params.initial_repeat_offsets
        };
        for _ in 0..nb_sequences {
            let literal_code = ll_table.peek(ll_state);
            let match_code = ml_table.peek(ml_state);
            let offset_code = of_table.peek(of_state);

            // v0.7 rebased `OF_base` by subtracting two from every code >= 2 and dropped the
            // `offset -= 2` step. The two spellings are algebraically identical, so v0.6's table
            // and subtraction decode both versions; only the repeat predicates differ, and they
            // agree for every reachable offset (`offset < 3` here is `ofCode <= 1` there).
            let mut offset = if offset_code == 0 {
                0
            } else {
                V06_OF_BASE[offset_code as usize] + bits.get_bits(offset_code) as usize
            };
            if offset < 3 {
                // `if (llCode == 0 && offset <= 1) offset = 1-offset;`
                if literal_code == 0 && offset <= 1 {
                    offset = 1 - offset;
                }
                if offset != 0 {
                    let temporary = previous_offsets[offset];
                    if offset != 1 {
                        previous_offsets[2] = previous_offsets[1];
                    }
                    previous_offsets[1] = previous_offsets[0];
                    previous_offsets[0] = temporary;
                    offset = temporary;
                } else {
                    offset = previous_offsets[0];
                }
            } else {
                offset -= 2;
                previous_offsets[2] = previous_offsets[1];
                previous_offsets[1] = previous_offsets[0];
                previous_offsets[0] = offset;
            }

            let match_extra = if match_code > 31 {
                bits.get_bits(V06_ML_BITS[match_code as usize]) as usize
            } else {
                0
            };
            let match_length = V06_ML_BASE[match_code as usize] + min_match + match_extra;
            let literal_extra = if literal_code > 15 {
                bits.get_bits(V06_LL_BITS[literal_code as usize]) as usize
            } else {
                0
            };
            let literal_length = V06_LL_BASE[literal_code as usize] + literal_extra;

            // The v0.6 reference updates LL, then ML, then Off.
            ll_table.update(&mut ll_state, &mut bits);
            ml_table.update(&mut ml_state, &mut bits);
            of_table.update(&mut of_state, &mut bits);

            execute_sequence(
                output,
                literals,
                &mut literal_position,
                literal_length,
                match_length,
                offset,
                params,
                block_index,
                section_offset,
            )?;
        }
        if persist_repeats {
            context.repeat_offsets = previous_offsets;
        }
    } else {
        let mut dump_position = 0usize;
        let mut state_prev_offset = params.initial_prev_offset;
        let mut sequence_offset = params.initial_sequence_offset;

        for _ in 0..nb_sequences {
            let mut literal_length = if params.sequence_decode_order == SequenceDecodeOrder::V05 {
                // v0.5 peeks LL and only consumes its state bits after the offset's extra bits.
                ll_table.peek(ll_state) as usize
            } else {
                ll_table.decode(&mut ll_state, &mut bits) as usize
            };

            // `prevOffset = litLength ? seq->offset : seqState->prevOffset;`
            let previous_offset = if literal_length != 0 {
                sequence_offset
            } else {
                state_prev_offset
            };

            if literal_length == params.max_literal_length as usize {
                literal_length = extend_length(
                    literal_length,
                    dumps,
                    &mut dump_position,
                    params.length_extension,
                    block_index,
                    section_offset,
                )?;
            }

            let mut offset;
            let offset_code;
            let mut match_length;
            if params.sequence_decode_order == SequenceDecodeOrder::V05 {
                offset_code = of_table.peek(of_state);
                let offset_bits = offset_code.saturating_sub(1);
                offset = OFFSET_PREFIX[offset_code as usize] + bits.get_bits(offset_bits) as usize;
                if offset_code == 0 {
                    offset = previous_offset;
                }
                // `if (offsetCode | !litLength) seqState->prevOffset = seq->offset;`
                if offset_code != 0 || literal_length == 0 {
                    state_prev_offset = sequence_offset;
                }
                // v0.5 updates the offset state, then the literal-length state, then decodes ML.
                of_table.update(&mut of_state, &mut bits);
                ll_table.update(&mut ll_state, &mut bits);
                match_length = ml_table.decode(&mut ml_state, &mut bits) as usize;
            } else {
                offset_code = of_table.decode(&mut of_state, &mut bits);
                let offset_bits = offset_code.saturating_sub(1);
                offset = OFFSET_PREFIX[offset_code as usize] + bits.get_bits(offset_bits) as usize;
                if offset_code == 0 {
                    offset = previous_offset;
                }
                // v0.4: `if (offsetCode | !litLength) seqState->prevOffset = seq->offset;`, before
                // `seq->offset` becomes the offset just decoded. v0.2/v0.3 assign unconditionally.
                if params.prev_offset_update == PrevOffsetUpdate::Always
                    || offset_code != 0
                    || literal_length == 0
                {
                    state_prev_offset = sequence_offset;
                }
                match_length = ml_table.decode(&mut ml_state, &mut bits) as usize;
            }
            if match_length == params.max_match_length as usize {
                match_length = extend_length(
                    match_length,
                    dumps,
                    &mut dump_position,
                    params.length_extension,
                    block_index,
                    section_offset,
                )?;
            }
            match_length += min_match;

            if params.reject_zero_offset && offset == 0 {
                return Err(Error::Corrupt {
                    block_index,
                    offset: section_offset,
                    reason: "sequence offset is zero; this legacy version rejects it",
                });
            }

            execute_sequence(
                output,
                literals,
                &mut literal_position,
                literal_length,
                match_length,
                offset,
                params,
                block_index,
                section_offset,
            )?;
            sequence_offset = offset;
        }
    }

    // v0.2-v0.4 require the FSE streams to be consumed exactly. v0.5 and v0.6 stop on their
    // sequence count and tolerate trailing padding, so they do not run this check.
    if params.require_exact_sequence_bitstream && bits.bits_remaining() != 0 {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "sequence bitstream was not consumed exactly",
        });
    }

    // The last literal segment is not part of any sequence.
    if literal_position > literals.len() {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "sequence literals run past the literals section",
        });
    }
    output.extend_from_slice(&literals[literal_position..]);
    Ok(())
}

/// Apply the reference's `MaxLL`/`MaxML` extension from the `dumps` byte string.
///
/// Both spellings add one byte when it is below 255. The replacement above 255 is the version
/// difference: v0.2-v0.4 read three little-endian bytes, while v0.5 reads a little-endian `u16`,
/// shifts the word right one, and uses the low bit of that word to decide whether a third byte
/// supplies the high bits. The reference's late `dumps = de - 1` correction is reproduced as a
/// saturating index so corrupt data cannot read past the slice.
fn extend_length(
    length: usize,
    dumps: &[u8],
    position: &mut usize,
    extension: LengthExtension,
    block_index: usize,
    section_offset: u64,
) -> Result<usize, Error> {
    let add = if *position < dumps.len() {
        let value = dumps[*position];
        *position += 1;
        value
    } else {
        0
    };
    let mut extended = length;
    if add < 255 {
        extended += add as usize;
    } else {
        match extension {
            LengthExtension::LittleEndian24 => {
                if *position + 3 <= dumps.len() {
                    extended = dumps[*position] as usize
                        | ((dumps[*position + 1] as usize) << 8)
                        | ((dumps[*position + 2] as usize) << 16);
                    *position += 3;
                }
            }
            LengthExtension::ShiftedU16 => {
                if *position + 2 <= dumps.len() {
                    let mut value =
                        dumps[*position] as usize | ((dumps[*position + 1] as usize) << 8);
                    *position += 2;
                    if value & 1 != 0 && *position < dumps.len() {
                        value += (dumps[*position] as usize) << 16;
                        *position += 1;
                    }
                    extended = value >> 1;
                }
            }
            LengthExtension::Bitstream => {
                // v0.6 has no dumps field and therefore never reaches this function; its extras
                // are read from the sequence bitstream in `decode_sequences`.
                unreachable!("the v0.6 length extension is in the sequence bitstream")
            }
        }
    }
    if *position >= dumps.len() && !dumps.is_empty() {
        *position = dumps.len() - 1;
    }
    // The reference cannot fail here either; this only keeps a corrupt length from making the
    // output allocation unbounded.
    if extended > LEGACY_BLOCK_SIZE {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "extended literal or match length exceeds the legacy block size",
        });
    }
    Ok(extended)
}

/// Execute one sequence: copy literals, then copy the match.
#[allow(clippy::too_many_arguments)]
fn execute_sequence(
    output: &mut Vec<u8>,
    literals: &[u8],
    literal_position: &mut usize,
    literal_length: usize,
    match_length: usize,
    offset: usize,
    params: &LegacyFormatParams,
    block_index: usize,
    section_offset: u64,
) -> Result<(), Error> {
    if params.require_min_match_length && match_length < MIN_MATCH {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "match length is shorter than MINMATCH",
        });
    }
    if literal_length > literals.len() - *literal_position {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "literal length exceeds the literals section",
        });
    }
    // Offset may reach through the literals about to be copied: `offset > oLitEnd - base`.
    if offset > output.len() + literal_length {
        return Err(Error::Corrupt {
            block_index,
            offset: section_offset,
            reason: "match offset exceeds the bytes decoded so far",
        });
    }

    output.extend_from_slice(&literals[*literal_position..*literal_position + literal_length]);
    *literal_position += literal_length;

    if offset == 0 {
        // v0.3 accepts this and copies from the output cursor, which is uninitialised memory in
        // the reference's one-shot API. Deterministic zeroes are the safe stand-in; no valid frame
        // reaches this, because the copy would not describe any input byte.
        output.resize(output.len() + match_length, 0);
        return Ok(());
    }

    let start = output.len() - offset;
    for source in start..start + match_length {
        let byte = output[source];
        output.push(byte);
    }
    Ok(())
}

/// Read one FSE symbol table description and advance `position`.
#[allow(clippy::too_many_arguments)]
fn read_symbol_table(
    source: &[u8],
    position: &mut usize,
    table_type: u8,
    params: &LegacyFormatParams,
    table_index: u8,
    max_symbol: u8,
    max_log: u8,
    raw_bits: u8,
    context: &mut LegacyFrameContext,
    block_index: usize,
    section_offset: u64,
) -> Result<SymbolTable, Error> {
    enum Kind {
        Raw,
        Rle,
        Fse,
    }

    let kind = match params.sequence_table_encoding {
        SequenceTableEncoding::V02 => match table_type {
            1 => Kind::Raw,
            2 => Kind::Rle,
            // bt_compressed and the reference's default arm
            _ => Kind::Fse,
        },
        SequenceTableEncoding::V05 => match table_type {
            0 => Kind::Raw,
            1 => Kind::Rle,
            2 => {
                if params.sequence_table_scope != SequenceTableScope::FrameContext {
                    return Err(Error::Corrupt {
                        block_index,
                        offset: section_offset + *position as u64,
                        reason: "this legacy version has no earlier sequence table to repeat",
                    });
                }
                if !context.fse_entropy {
                    return Err(Error::Corrupt {
                        block_index,
                        offset: section_offset + *position as u64,
                        reason: "static sequence table appears before any block built one",
                    });
                }
                return match &context.sequence_tables[table_index as usize] {
                    Some(table) => Ok(table.clone()),
                    None => Err(Error::Corrupt {
                        block_index,
                        offset: section_offset + *position as u64,
                        reason: "static sequence table has no table in the frame context",
                    }),
                };
            }
            3 => Kind::Fse,
            _ => unreachable!("sequence table type is two bits"),
        },
    };

    let table = match kind {
        Kind::Raw => match params.raw_sequence_table {
            RawSequenceTable::FixedBits => SymbolTable::Raw { bits: raw_bits },
            RawSequenceTable::DefaultNorm => {
                let (accuracy_log, probabilities) = v06_default_norm(table_index);
                let mut table = FSETable::new(max_symbol);
                table.build_from_probabilities(accuracy_log, probabilities)?;
                SymbolTable::Fse(table)
            }
        },
        Kind::Rle => {
            if *position >= source.len() {
                return Err(Error::Corrupt {
                    block_index,
                    offset: section_offset + *position as u64,
                    reason: "RLE symbol table byte runs past the section",
                });
            }
            let symbol = source[*position];
            *position += 1;
            let symbol = if params.raw_sequence_table == RawSequenceTable::DefaultNorm {
                // v0.6/v0.7 reject a symbol above that table's `Max*` before building its RLE
                // table.
                if symbol > max_symbol {
                    return Err(Error::Corrupt {
                        block_index,
                        offset: section_offset + *position as u64 - 1,
                        reason: "RLE sequence-table symbol exceeds this version's maximum",
                    });
                }
                symbol
            } else if table_index == 1 {
                // v0.2-v0.5 mask the offset table's RLE symbol with `MaxOff`; the other two
                // tables are used as stored.
                symbol & max_symbol
            } else {
                symbol
            };
            SymbolTable::Rle(symbol)
        }
        Kind::Fse => {
            let mut table = FSETable::new(max_symbol);
            let used = table.build_decoder(&source[*position..], max_log)?;
            if used == 0 {
                return Err(Error::Corrupt {
                    block_index,
                    offset: section_offset + *position as u64,
                    reason: "empty FSE table description",
                });
            }
            *position += used;
            SymbolTable::Fse(table)
        }
    };

    if params.sequence_table_scope == SequenceTableScope::FrameContext {
        context.sequence_tables[table_index as usize] = Some(table.clone());
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_descriptor_is_low_nibble_plus_absolute_minimum() {
        for (descriptor, window_log) in [(0x00, 11), (0x01, 12), (0x05, 16), (0x0F, 26)] {
            assert_eq!(
                decode_window_descriptor(descriptor, 11, 0xF0).expect("valid descriptor"),
                window_log
            );
        }
    }

    #[test]
    fn window_descriptor_reserved_nibble_is_named() {
        for descriptor in [0x10, 0x80, 0xF0] {
            match decode_window_descriptor(descriptor, 11, 0xF0) {
                Err(Error::ReservedWindowDescriptorBits { descriptor: got }) => {
                    assert_eq!(got, descriptor);
                }
                other => panic!("expected ReservedWindowDescriptorBits, got {:?}", other),
            }
        }
    }

    /// The decoded ML symbol already adds `MINMATCH`, so a frame cannot reach the v0.4 guard.
    /// This calls the executor directly: v0.4 rejects a three-byte match by name, v0.3 copies it.
    #[test]
    fn v04_rejects_a_match_shorter_than_minmatch() {
        let mut output = b"ABCD".to_vec();
        let mut literal_position = 0usize;
        execute_sequence(
            &mut output,
            b"",
            &mut literal_position,
            0,
            MIN_MATCH - 1,
            1,
            &V03_PARAMS,
            0,
            0,
        )
        .expect("v0.3 has no match-length floor");
        assert_eq!(output, b"ABCDDDD");

        let mut output = b"ABCD".to_vec();
        let mut literal_position = 0usize;
        match execute_sequence(
            &mut output,
            b"",
            &mut literal_position,
            0,
            MIN_MATCH - 1,
            1,
            &V04_PARAMS,
            0,
            0,
        ) {
            Err(Error::Corrupt { reason, .. }) => {
                assert!(reason.contains("MINMATCH"), "unexpected reason: {}", reason);
            }
            other => panic!("expected a named short-match error, got {:?}", other),
        }
    }

    /// v0.5's Huffman table description is accepted by the shared `huff0` reader, but that reader
    /// builds a different table: v0.5's FSE weight stream ends on the state becoming zero, while
    /// the shared (v1.x/v0.6) reader ends on the bitstream overflowing.
    ///
    /// This is the concrete answer to "is the wire format the same": the table syntax is the same,
    /// but the termination rule is not, and using the shared reader silently decodes one literal
    /// wrong (U+2019 becomes `E4 80 99`). The legacy reader is therefore kept for v0.5.
    #[test]
    fn v05_huffman_weights_need_the_legacy_fse_termination() {
        const FRAME: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v05.zst");
        // Body starts at 8; its literals header is 3 bytes; the table payload is 125 bytes.
        let payload = &FRAME[11..11 + 125];
        assert_eq!(payload[0], 0x1E, "FSE-compressed weight description");

        let mut modern = HuffmanTable::new();
        let used = modern
            .build_decoder(payload)
            .expect("accepted syntactically") as usize;
        assert_eq!(used, 31);
        assert_eq!(modern.max_num_bits, 8);

        let mut legacy_table = HuffmanTable::new();
        assert_eq!(
            read_huffman_table(&mut legacy_table, payload, 0, 0).unwrap(),
            31
        );
        let modern_weights = modern.encoder_weights();
        let legacy_weights = legacy_table.encoder_weights();
        assert_eq!(legacy_weights.len(), 227);
        assert_eq!(modern_weights.len(), 229);
        assert_ne!(modern_weights, legacy_weights);

        let mut bits = BitReaderReversed::new(&payload[used..]);
        skip_end_marker(&mut bits, 0, 0).expect("single stream end marker");
        let mut decoder = HuffmanDecoder::new(&modern);
        decoder.init_state(&mut bits);
        let mut decoded = Vec::new();
        while decoded.len() < 172 {
            decoded.push(decoder.decode_symbol());
            decoder.next_state(&mut bits);
        }

        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let legacy = huffman_literals(
            payload,
            172,
            &V05_PARAMS,
            HuffmanTableSource::Fresh,
            true,
            &mut context,
            0,
            0,
        )
        .expect("the legacy path reads the table");
        let apostrophe = [0xE2, 0x80, 0x99];
        assert!(legacy.windows(3).any(|window| window == apostrophe));
        assert!(!decoded.windows(3).any(|window| window == apostrophe));
    }

    /// v0.5's `MaxLL`/`MaxML` replacement is a shifted `u16`, not v0.4's three-byte value.
    #[test]
    fn v05_length_extension_is_the_shifted_u16_spelling() {
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x34, 0x12, 0x00],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0,
            )
            .unwrap(),
            0x1234 >> 1
        );
        assert_eq!(position, 3);

        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x03, 0x00, 0x01],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0,
            )
            .unwrap(),
            0x8001
        );
        // The reference's `dumps = de - 1` late correction backs up one byte at the end.
        assert_eq!(position, 3);

        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x34, 0x12, 0x00],
                &mut position,
                LengthExtension::LittleEndian24,
                0,
                0,
            )
            .unwrap(),
            0x1234
        );
        assert_eq!(position, 3);
    }

    /// v0.5's one-byte count treats `0xFF` as an ordinary two-byte value; only the v0.6
    /// `EscapedMarker` arm gives it the `LE16 + LONGNBSEQ` meaning.
    #[test]
    fn v05_one_byte_count_has_no_0xff_escape() {
        assert_eq!(
            decode_nb_sequences(&[0x7F], NbSeqSchema::OneByte, 0, 0).unwrap(),
            (0x7F, 1)
        );
        assert_eq!(
            decode_nb_sequences(&[0xFF, 0x01], NbSeqSchema::OneByte, 0, 0).unwrap(),
            (((0xFFusize - 0x80) << 8) | 1, 2)
        );
    }

    /// v0.6's `0xFF` marker reads a little-endian `u16` and adds `LONGNBSEQ`.
    #[test]
    fn v06_ff_count_is_le16_plus_longnbseq() {
        assert_eq!(
            decode_nb_sequences(&[0xFF, 0x00, 0x00], NbSeqSchema::EscapedMarker, 0, 0).unwrap(),
            (LONG_NBSEQ, 3)
        );
        assert_eq!(
            decode_nb_sequences(&[0xFF, 0x01, 0x00], NbSeqSchema::EscapedMarker, 0, 0).unwrap(),
            (LONG_NBSEQ + 1, 3)
        );
        // The ordinary two-byte form still starts at 0x80 and has no long-form bias.
        assert_eq!(
            decode_nb_sequences(&[0xFE, 0x01], NbSeqSchema::EscapedMarker, 0, 0).unwrap(),
            (((0xFEusize - 0x80) << 8) | 1, 2)
        );
        match decode_nb_sequences(&[0xFF, 0x01], NbSeqSchema::EscapedMarker, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert!(
                    reason.contains("long sequence count"),
                    "unexpected reason: {}",
                    reason
                );
            }
            other => panic!("expected a named truncated long count, got {:?}", other),
        }
    }
    /// Encode one single-stream Huffman literals section with an existing table.
    fn v07_single_stream_section(
        table: &crate::huff0::huff0_encoder::HuffmanTable,
        literals: &[u8],
        with_table: bool,
        repeat: bool,
    ) -> Vec<u8> {
        use crate::bit_io::BitWriter;
        use crate::huff0::huff0_encoder::HuffmanEncoder;

        let mut writer = BitWriter::new();
        {
            let mut encoder = HuffmanEncoder::new(table, &mut writer);
            if with_table {
                assert!(encoder.write_table(), "test table must be describable");
            }
            encoder.encode_payload(literals);
        }
        let payload = writer.dump();

        let literal_size = literals.len();
        assert!(literal_size <= 1023, "2-2-10-10 has ten literal-size bits");
        let compressed_size = payload.len();
        let mut section = vec![
            (if repeat { 0x40 } else { 0 })
                | (((literal_size >> 6) & 15) as u8)
                | (1 << 4)
                | (1 << 4),
            ((((literal_size & 0x3F) << 2) | ((compressed_size >> 8) & 3)) & 0xFF) as u8,
            compressed_size as u8,
        ];
        section.extend_from_slice(&payload);
        section
    }

    /// Encode a four-stream Huffman literals section with the table description.
    fn v07_four_stream_section(
        table: &crate::huff0::huff0_encoder::HuffmanTable,
        literals: &[u8],
    ) -> Vec<u8> {
        use crate::bit_io::BitWriter;
        use crate::huff0::huff0_encoder::HuffmanEncoder;

        let mut writer = BitWriter::new();
        {
            let mut encoder = HuffmanEncoder::new(table, &mut writer);
            assert!(encoder.write_table(), "test table must be describable");
            encoder.encode_payload4x(literals);
        }
        let payload = writer.dump();

        let literal_size = literals.len();
        let compressed_size = payload.len();
        let mut section = vec![
            (((literal_size >> 10) & 15) as u8) | (2 << 4),
            (literal_size >> 2) as u8,
            ((((literal_size & 3) << 6) | ((compressed_size >> 8) & 0x3F)) & 0xFF) as u8,
            compressed_size as u8,
        ];
        section.extend_from_slice(&payload);
        section
    }

    fn v07_push_block(frame: &mut Vec<u8>, body: &[u8]) {
        let length = body.len();
        frame.extend_from_slice(&[
            ((length >> 16) & 7) as u8,
            (length >> 8) as u8,
            length as u8,
        ]);
        frame.extend_from_slice(body);
    }

    /// A v0.7 frame with a large four-stream Huffman block followed by a block that repeats the
    /// table on new, short literals.
    ///
    /// The large block makes `HUFv07_selectDecoder` build an X4 table, which is the only table
    /// `lbt_repeat` accepts. The repeated block is independent data, encoded as one stream with
    /// that same table and named by the 2-2-10-10 header.
    fn v07_repeat_huffman_frame() -> (Vec<u8>, Vec<u8>) {
        use crate::huff0::huff0_encoder::HuffmanTable as EncoderTable;

        let large: Vec<u8> = (0..8192u16).map(|index| (index % 16) as u8).collect();
        let small: Vec<u8> = (0..500u16).map(|index| ((index * 7) % 16) as u8).collect();
        let table = EncoderTable::build_from_data(&large);

        let mut first = v07_four_stream_section(&table, &large);
        first.push(0); // nbSeq = 0
        let mut frame = vec![0x27, 0xB5, 0x2F, 0xFD, 0x00, 0x18];
        v07_push_block(&mut frame, &first);

        let mut repeated = v07_single_stream_section(&table, &small, false, true);
        repeated.push(0);
        v07_push_block(&mut frame, &repeated);
        frame.extend_from_slice(&[0xC0, 0x00, 0x00]);

        let mut expected = large;
        expected.extend_from_slice(&small);
        (frame, expected)
    }

    #[test]
    fn v07_repeated_huffman_table_decodes_across_blocks() {
        let (frame, expected) = v07_repeat_huffman_frame();
        let decoded = decode_frame(
            [frame[0], frame[1], frame[2], frame[3]],
            &frame[4..],
            FrameFormat::V07,
            &V07_PARAMS,
        )
        .expect("the second block may reuse the first block's Huffman table");
        assert_eq!(decoded.output, expected);
        assert_eq!(decoded.blocks, 2);
        assert_eq!(decoded.bytes_read, frame.len() as u64);
    }

    #[test]
    fn v07_repeat_before_any_huffman_block_is_a_named_error() {
        use crate::huff0::huff0_encoder::HuffmanTable as EncoderTable;
        let small: Vec<u8> = (0..500u16).map(|index| ((index * 7) % 16) as u8).collect();
        let table = EncoderTable::build_from_data(&small);
        let mut repeated = v07_single_stream_section(&table, &small, true, true);
        repeated.push(0);
        let mut frame = vec![0x27, 0xB5, 0x2F, 0xFD, 0x00, 0x18];
        v07_push_block(&mut frame, &repeated);
        frame.extend_from_slice(&[0xC0, 0x00, 0x00]);

        match decode_frame(
            [frame[0], frame[1], frame[2], frame[3]],
            &frame[4..],
            FrameFormat::V07,
            &V07_PARAMS,
        ) {
            Err(Error::HuffmanTableNotInContext { block_index: 0 }) => {}
            other => panic!("expected HuffmanTableNotInContext, got {:?}", other),
        }
    }

    // ---- direct literals-header parsing ------------------------------------------------
    //
    // The fixture frames use one header spelling each, so a bit-field mutation that only changes
    // another spelling never runs. These tests call the parsers directly with every spelling and
    // with values thick enough that moving any field bit changes the decoded result.

    fn literal_sample(len: usize, alphabet: u16) -> Vec<u8> {
        let mut state: u32 = 0x9E37_79B9;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state % u32::from(alphabet)) as u8
            })
            .collect()
    }

    fn huffman_payload(data: &[u8], four_streams: bool) -> Vec<u8> {
        use crate::bit_io::BitWriter;
        use crate::huff0::huff0_encoder::{HuffmanEncoder, HuffmanTable as EncoderTable};

        let table = EncoderTable::build_from_data(data);
        let mut writer = BitWriter::new();
        {
            let mut encoder = HuffmanEncoder::new(&table, &mut writer);
            assert!(encoder.write_table(), "test table must be describable");
            if four_streams {
                encoder.encode_payload4x(data);
            } else {
                encoder.encode_payload(data);
            }
        }
        writer.dump()
    }

    /// Build a v0.5 Huffman literals section with the requested header spelling.
    fn v05_huffman_section(
        payload: &[u8],
        literal_size: usize,
        lh_size: u8,
        single_stream: bool,
    ) -> Vec<u8> {
        let compressed_size = payload.len();
        let mut header = match lh_size {
            0 | 1 => {
                assert!(literal_size < 1 << 10);
                assert!(compressed_size < 1 << 10);
                vec![
                    (((literal_size >> 6) & 15) as u8) | ((u8::from(single_stream)) << 4),
                    ((((literal_size & 63) << 2) | ((compressed_size >> 8) & 3)) & 0xFF) as u8,
                    (compressed_size & 0xFF) as u8,
                ]
            }
            2 => {
                assert!(literal_size < 1 << 14);
                assert!(compressed_size < 1 << 14);
                vec![
                    (((literal_size >> 10) & 15) as u8) | (lh_size << 4),
                    ((literal_size >> 2) & 0xFF) as u8,
                    ((((literal_size & 3) << 6) | ((compressed_size >> 8) & 63)) & 0xFF) as u8,
                    (compressed_size & 0xFF) as u8,
                ]
            }
            3 => {
                assert!(literal_size < 1 << 18);
                assert!(compressed_size < 1 << 18);
                vec![
                    (((literal_size >> 14) & 15) as u8) | (lh_size << 4),
                    ((literal_size >> 6) & 0xFF) as u8,
                    ((((literal_size & 63) << 2) | ((compressed_size >> 16) & 3)) & 0xFF) as u8,
                    ((compressed_size >> 8) & 0xFF) as u8,
                    (compressed_size & 0xFF) as u8,
                ]
            }
            _ => unreachable!(),
        };
        header.extend_from_slice(payload);
        header
    }

    /// The shared three-byte v0.5 header carries `literal_size`, `compressed_size` and the
    /// single-stream flag. `lh_size` 0 selects four streams and 1 selects one, so both spellings
    /// of the same header length are exercised.
    #[test]
    fn v05_three_byte_huffman_header_separates_its_fields() {
        let single_literals = literal_sample(683, 16);
        let single_payload = huffman_payload(&single_literals, false);
        assert!(
            single_payload.len() > 256 && single_payload.len() < 1024,
            "compressed size must use both of its header bits: {}",
            single_payload.len()
        );
        let single_section = v05_huffman_section(&single_payload, single_literals.len(), 1, true);
        assert_eq!((single_section[0] >> 4) & 3, 1, "single-stream lh_size");
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let (decoded, used) = decode_literals_v05(&single_section, &V05_PARAMS, &mut context, 0, 0)
            .expect("single-stream three-byte header");
        assert_eq!(decoded, single_literals);
        assert_eq!(used, single_section.len());

        let four_literals = literal_sample(683, 16);
        let four_payload = huffman_payload(&four_literals, true);
        assert!(
            four_payload.len() > 256 && four_payload.len() < 1024,
            "compressed size must use both of its header bits: {}",
            four_payload.len()
        );
        let four_section = v05_huffman_section(&four_payload, four_literals.len(), 0, false);
        assert_eq!((four_section[0] >> 4) & 3, 0, "four-stream lh_size");
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let (decoded, used) = decode_literals_v05(&four_section, &V05_PARAMS, &mut context, 0, 0)
            .expect("four-stream three-byte header");
        assert_eq!(decoded, four_literals);
        assert_eq!(used, four_section.len());
    }

    /// The four-byte v0.5 header: literal size in bits 0-13, compressed size in bits 0-13, with
    /// neither field's high bits zero.
    #[test]
    fn v05_four_byte_huffman_header_separates_its_fields() {
        let literals = literal_sample(5_007, 64);
        let payload = huffman_payload(&literals, true);
        assert!(
            payload.len() > 256 && payload.len() < 1 << 14,
            "compressed size must use its high bits: {}",
            payload.len()
        );
        let section = v05_huffman_section(&payload, literals.len(), 2, false);
        assert_eq!((section[0] >> 4) & 3, 2);
        assert_ne!(section[0] & 15, 0);
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let (decoded, used) = decode_literals_v05(&section, &V05_PARAMS, &mut context, 0, 0)
            .expect("four-byte header");
        assert_eq!(decoded, literals);
        assert_eq!(used, section.len());
    }

    /// The five-byte v0.5 header has the widest fields: 18 literal-size bits and 18 compressed-size
    /// bits. The chosen sizes place non-zero bits in the high bytes, so every shift and mask matters.
    #[test]
    fn v05_five_byte_huffman_header_separates_its_fields() {
        let literals = literal_sample(100_000, 64);
        let payload = huffman_payload(&literals, true);
        assert!(
            payload.len() > 65_535 && payload.len() < 1 << 18,
            "compressed size must use its top byte: {}",
            payload.len()
        );
        let section = v05_huffman_section(&payload, literals.len(), 3, false);
        assert_eq!((section[0] >> 4) & 3, 3);
        assert_ne!(section[0] & 15, 0, "literal size must use its high nibble");
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let (decoded, used) = decode_literals_v05(&section, &V05_PARAMS, &mut context, 0, 0)
            .expect("five-byte header");
        assert_eq!(decoded, literals);
        assert_eq!(used, section.len());
    }

    /// A five-byte input is a complete header plus a two-byte payload, not a truncated header. The
    /// header check is `< 5`, so this pins the boundary in both directions.
    #[test]
    fn v05_five_byte_huffman_section_is_not_truncated() {
        // lh_size 1, literal_size 0, compressed_size 2: an RLE weight header with three weights
        // and a one-byte stream carrying only the end marker.
        let body = [0x10, 0x00, 0x02, 244, 0x01];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let (decoded, used) = decode_literals_v05(&body, &V05_PARAMS, &mut context, 0, 0)
            .expect("five bytes are enough");
        assert!(decoded.is_empty());
        assert_eq!(used, body.len());
    }

    #[test]
    fn v05_four_byte_huffman_header_is_named_as_truncated() {
        let body = [0x10, 0x00, 0x02, 244];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_literals_v05(&body, &V05_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "v0.5 Huffman literals header needs five bytes");
            }
            other => panic!("expected a named truncated header, got {:?}", other),
        }
    }

    fn compact_huffman_section(literal_size: usize, spelling: u8, payload: &[u8]) -> Vec<u8> {
        let compressed_size = payload.len();
        assert!(literal_size < 1 << 19);
        assert!(compressed_size < 1 << 19);
        assert!(spelling < 4);
        let mut section = vec![
            ((((literal_size & 0x3F) as u32) << 2) | u32::from(spelling)) as u8,
            ((literal_size >> 6) & 0xFF) as u8,
            (((literal_size >> 14) & 0x1F) as u8) | ((((compressed_size as u32) & 7) as u8) << 5),
            ((compressed_size >> 3) & 0xFF) as u8,
            ((compressed_size >> 11) & 0xFF) as u8,
        ];
        section.extend_from_slice(payload);
        section
    }

    #[test]
    fn compact_raw_literals_read_the_size_from_the_low_three_bytes() {
        let literal_size = 700usize;
        let mut body = vec![0x5A; 3 + literal_size];
        let packed = ((literal_size as u32) << 2) | 1;
        body[..4].copy_from_slice(&packed.to_le_bytes());
        body[3] = 0xA7; // also the first literal byte, outside the 24-bit size field
        body[4..].fill(0x3C);
        let expected = body[3..3 + literal_size].to_vec();

        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        let (decoded, used) =
            decode_literals_compact(&body, &V04_PARAMS, &mut context, 0, 0).expect("raw literals");
        assert_eq!(decoded, expected);
        assert_eq!(used, 3 + literal_size);

        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        match decode_literals_compact(&body[..2 + literal_size], &V04_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "raw literals run past the compressed block");
            }
            other => panic!("expected a named short raw section, got {:?}", other),
        }
    }

    #[test]
    fn compact_rle_literals_read_the_size_and_repeat_byte() {
        let literal_size = 700usize;
        let mut body = [0u8; 4];
        let packed = ((literal_size as u32) << 2) | 2;
        body.copy_from_slice(&packed.to_le_bytes());
        body[3] = 0xB3;

        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        let (decoded, used) =
            decode_literals_compact(&body, &V04_PARAMS, &mut context, 0, 0).expect("RLE literals");
        assert_eq!(decoded, vec![0xB3; literal_size]);
        assert_eq!(used, 4);
    }

    #[test]
    fn compact_huffman_literals_read_both_sizes_and_ignore_trailing_bytes() {
        let literals = literal_sample(100_000, 64);
        let payload = huffman_payload(&literals, true);
        assert!(
            payload.len() > 65_535,
            "the compressed size needs all three bytes"
        );
        let exact = compact_huffman_section(literals.len(), 0, &payload);

        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        let (decoded, used) = decode_literals_compact(&exact, &V04_PARAMS, &mut context, 0, 0)
            .expect("compact Huffman header");
        assert_eq!(decoded, literals);
        assert_eq!(used, exact.len());

        let mut with_trailing = exact.clone();
        with_trailing.push(0xEE);
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        let (decoded, used) =
            decode_literals_compact(&with_trailing, &V04_PARAMS, &mut context, 0, 0)
                .expect("the trailing byte is outside the literals section");
        assert_eq!(decoded, literals);
        assert_eq!(used, exact.len());
    }

    /// Build a v0.5 raw/RLE section header. Returns the header and the length it encodes.
    fn v05_raw_rle_header(literal_size: usize, lh_size: u8, spelling: u8) -> (Vec<u8>, usize) {
        assert!(spelling == 2 || spelling == 3);
        match lh_size {
            0 | 1 => {
                // The low five bits are the size, and bit 4 is also the low bit of `lhSize`.
                assert!(literal_size < 1 << 4);
                let first = (spelling << 6) | (lh_size << 4) | literal_size as u8;
                (vec![first], usize::from(first & 31))
            }
            2 => {
                assert!(literal_size < 1 << 12);
                let first = (spelling << 6) | (2 << 4) | ((literal_size >> 8) & 15) as u8;
                (vec![first, (literal_size & 0xFF) as u8], literal_size)
            }
            3 => {
                assert!(literal_size < 1 << 20);
                (
                    vec![
                        (spelling << 6) | (3 << 4) | ((literal_size >> 16) & 15) as u8,
                        ((literal_size >> 8) & 0xFF) as u8,
                        (literal_size & 0xFF) as u8,
                    ],
                    literal_size,
                )
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn v05_raw_and_rle_literals_cover_all_three_header_sizes() {
        for (lh_size, literal_size) in [(0u8, 13usize), (1, 13), (2, 0x234), (3, 0x12_345)] {
            for spelling in [2u8, 3] {
                let (header, decoded_size) = v05_raw_rle_header(literal_size, lh_size, spelling);
                let mut body = header.clone();
                let expected = if spelling == 2 {
                    body.extend((0..decoded_size).map(|index| (index * 7 + 3) as u8));
                    body[header.len()..].to_vec()
                } else {
                    body.push(0xB7);
                    vec![0xB7; decoded_size]
                };
                let mut context = LegacyFrameContext::new(&V05_PARAMS);
                let (decoded, used) = decode_literals_v05(&body, &V05_PARAMS, &mut context, 0, 0)
                    .expect("v0.5 raw/RLE literals");
                assert_eq!(decoded, expected, "lh_size {lh_size}, spelling {spelling}");
                assert_eq!(
                    used,
                    header.len() + if spelling == 2 { decoded_size } else { 1 }
                );
            }
        }
    }

    #[test]
    fn v05_literal_bounds_are_named() {
        // Huffman literal size above the block limit.
        let huge = v05_huffman_section(&[], LEGACY_BLOCK_SIZE + 1, 3, false);
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_literals_v05(&huge, &V05_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "v0.5 Huffman literals exceed the legacy block size");
            }
            other => panic!(
                "expected a named oversized Huffman section, got {:?}",
                other
            ),
        }

        // Header plus compressed size running past the block body.
        let run_past = [0x10, 0x00, 0x04, 0x00, 0x00];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_literals_v05(&run_past, &V05_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(
                    reason,
                    "v0.5 Huffman literals run past the compressed block"
                );
            }
            other => panic!("expected a named short Huffman payload, got {:?}", other),
        }

        // Raw literal size above the block limit.
        let (huge_raw, _) = v05_raw_rle_header(LEGACY_BLOCK_SIZE + 1, 3, 2);
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_literals_v05(&huge_raw, &V05_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "v0.5 raw literals exceed the legacy block size");
            }
            other => panic!("expected a named oversized raw section, got {:?}", other),
        }

        // Raw literals running past the block body.
        let (short_raw, _) = v05_raw_rle_header(5, 0, 2);
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_literals_v05(&short_raw, &V05_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "v0.5 raw literals run past the compressed block");
            }
            other => panic!("expected a named short raw section, got {:?}", other),
        }

        // RLE literal size above the block limit.
        let (huge_rle, _) = v05_raw_rle_header(LEGACY_BLOCK_SIZE + 1, 3, 3);
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_literals_v05(&huge_rle, &V05_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "v0.5 RLE literals exceed the legacy block size");
            }
            other => panic!("expected a named oversized RLE section, got {:?}", other),
        }

        // RLE header with no byte to repeat.
        let (short_rle, _) = v05_raw_rle_header(5, 2, 3);
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_literals_v05(&short_rle, &V05_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "v0.5 RLE literals have no repeated byte");
            }
            other => panic!("expected a named short RLE section, got {:?}", other),
        }

        // v0.5's type 1 is the dictionary-precomputed spelling and cannot be decoded standalone.
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_literals_v05(&[0x40], &V05_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(
                    reason,
                    "precomputed Huffman literals need a dictionary's static table"
                );
            }
            other => panic!(
                "expected a named precomputed-table refusal, got {:?}",
                other
            ),
        }
    }

    #[test]
    fn compact_literal_bounds_are_named() {
        // Raw and RLE sizes above the block limit are rejected before any slice is taken.
        for (spelling, reason) in [
            (1u32, "raw literals exceed the legacy block size"),
            (2, "RLE literals exceed the legacy block size"),
        ] {
            let packed = (((LEGACY_BLOCK_SIZE + 1) as u32) << 2) | spelling;
            let body = packed.to_le_bytes();
            let mut context = LegacyFrameContext::new(&V04_PARAMS);
            match decode_literals_compact(&body, &V04_PARAMS, &mut context, 0, 0) {
                Err(Error::Corrupt { reason: got, .. }) => assert_eq!(got, reason),
                other => panic!(
                    "expected a named oversized compact section, got {:?}",
                    other
                ),
            }
        }

        // The Huffman header itself needs six bytes.
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        match decode_literals_compact(&[0, 0, 0, 0, 0], &V04_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "Huffman literals header needs six bytes");
            }
            other => panic!("expected a named short Huffman header, got {:?}", other),
        }

        // Huffman literal size above the block limit.
        let oversized = compact_huffman_section(LEGACY_BLOCK_SIZE + 1, 0, &[0]);
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        match decode_literals_compact(&oversized, &V04_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "Huffman literals exceed the legacy block size");
            }
            other => panic!(
                "expected a named oversized Huffman section, got {:?}",
                other
            ),
        }

        // Huffman compressed size running past the block body.
        let full = compact_huffman_section(100, 0, &[0u8; 10]);
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        match decode_literals_compact(&full[..7], &V04_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "Huffman literals run past the compressed block");
            }
            other => panic!("expected a named short Huffman payload, got {:?}", other),
        }

        // A payload with a valid weight table and no stream keeps the body offset in its error.
        let no_stream = compact_huffman_section(0, 0, &[244]);
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        match decode_literals_compact(&no_stream, &V04_PARAMS, &mut context, 0, 7) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert_eq!(offset, 7 + 5 + 1, "compact header length plus body offset");
                assert!(
                    reason.contains("jump table"),
                    "unexpected reason: {}",
                    reason
                );
            }
            other => panic!("expected a named missing stream, got {:?}", other),
        }

        // A malformed weight description is propagated from the shared Huffman reader.
        let malformed = compact_huffman_section(10, 0, &[0]);
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        assert!(
            decode_literals_compact(&malformed, &V04_PARAMS, &mut context, 0, 0).is_err(),
            "a malformed Huffman table must not decode"
        );
    }

    /// v0.7 `lbt_repeat` reuses a table from the frame context. A direct section with a large
    /// payload makes both header sizes and the `3 + compressed_size` return observable.
    #[test]
    fn v07_repeated_literals_read_their_header() {
        let literals = literal_sample(900, 16);
        let payload = huffman_payload(&literals, false);
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        let table_bytes = read_huffman_table(&mut context.huffman, &payload, 0, 0)
            .expect("the fixture-weight reader accepts the encoder table");
        context.lit_entropy = true;
        let stream = &payload[table_bytes..];
        let compressed_size = stream.len();
        let literal_size = literals.len();
        assert!(
            compressed_size > 255,
            "the high compressed-size bits must matter"
        );
        assert!(literal_size < 1024);

        let mut body = vec![
            0x40 | (((literal_size >> 6) & 15) as u8) | (1 << 4),
            ((((literal_size & 63) << 2) | ((compressed_size >> 8) & 3)) & 0xFF) as u8,
            (compressed_size & 0xFF) as u8,
        ];
        body.extend_from_slice(stream);

        let (decoded, used) = decode_repeated_literals(&body, &V07_PARAMS, &mut context, 0, 0)
            .expect("a repeated table with an exact-size stream");
        assert_eq!(decoded, literals);
        assert_eq!(used, body.len());

        // Three zero header bytes are a complete header; only the missing stream is an error.
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        context.lit_entropy = true;
        match decode_repeated_literals(&[0x10, 0x00, 0x00], &V07_PARAMS, &mut context, 0, 7) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert_eq!(offset, 7 + 3, "body offset plus the repeated header");
                assert!(
                    reason.contains("empty single-stream"),
                    "unexpected reason: {}",
                    reason
                );
            }
            other => panic!("expected a named empty repeated stream, got {:?}", other),
        }

        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        match decode_repeated_literals(&[0x10, 0x00], &V07_PARAMS, &mut context, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "repeated Huffman literals header needs three bytes");
            }
            other => panic!("expected a named short repeated header, got {:?}", other),
        }
    }

    // ---- the legacy Huffman table reader ---------------------------------------------

    #[test]
    fn huffman_table_reads_direct_weights() {
        let mut table = HuffmanTable::new();
        assert_eq!(
            read_huffman_table(&mut table, &[131, 0x12, 0x30], 0, 0).unwrap(),
            3
        );
        assert_eq!(table.max_num_bits, 3);
        assert_eq!(table.encoder_weights(), vec![1, 2, 3, 0, 1]);

        // An odd weight count still consumes the whole last byte, but ignores its low nibble.
        let mut table = HuffmanTable::new();
        assert_eq!(
            read_huffman_table(&mut table, &[130, 0x12, 0x30], 0, 0).unwrap(),
            3
        );
        assert_eq!(table.encoder_weights(), vec![1, 2, 3, 1]);
    }

    #[test]
    fn huffman_table_reads_an_rle_weight_list() {
        let mut table = HuffmanTable::new();
        // 244 - 242 = 2 -> the table's third RLE count, three weights of one.
        assert_eq!(read_huffman_table(&mut table, &[244], 0, 0).unwrap(), 1);
        assert_eq!(table.max_num_bits, 2);
        assert_eq!(table.encoder_weights(), vec![1, 1, 1, 1]);
    }

    #[test]
    fn huffman_table_names_each_truncated_field() {
        let mut table = HuffmanTable::new();
        match read_huffman_table(&mut table, &[140], 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "legacy Huffman weight list runs past its header");
            }
            other => panic!("expected a named short direct-weight list, got {:?}", other),
        }

        // Exactly the encoded weight bytes and no room for the header byte?  The header byte is
        // included in the `1 + encoded` bound, so this two-byte source is still short.
        let mut table = HuffmanTable::new();
        match read_huffman_table(&mut table, &[131, 0x12], 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "legacy Huffman weight list runs past its header");
            }
            other => panic!("expected the header byte in the length, got {:?}", other),
        }

        let mut table = HuffmanTable::new();
        match read_huffman_table(&mut table, &[30, 0x00], 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(
                    reason,
                    "legacy Huffman weight description runs past its header"
                );
            }
            other => panic!("expected a named short weight description, got {:?}", other),
        }

        // Exactly `header` bytes is still short: the header byte itself is part of `1 + header`.
        let mut table = HuffmanTable::new();
        let mut just_short = vec![30u8];
        just_short.extend([0u8; 29]);
        match read_huffman_table(&mut table, &just_short, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(
                    reason,
                    "legacy Huffman weight description runs past its header"
                );
            }
            other => panic!(
                "expected the header byte in the FSE length, got {:?}",
                other
            ),
        }

        let mut table = HuffmanTable::new();
        match read_huffman_table(&mut table, &[], 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "empty legacy Huffman table description");
            }
            other => panic!("expected a named empty table, got {:?}", other),
        }
    }

    #[test]
    fn huffman_table_rejects_invalid_weight_sums() {
        use crate::decoding::errors::HuffmanTableError;

        let mut table = HuffmanTable::new();
        match read_huffman_table(&mut table, &[130, 0x12, 0x20], 0, 0) {
            Err(Error::HuffmanTable(HuffmanTableError::LeftoverIsNotAPowerOf2 { got: 3 })) => {}
            other => panic!("expected a non-power-of-two leftover, got {:?}", other),
        }

        let mut table = HuffmanTable::new();
        match read_huffman_table(&mut table, &[129, 0x00], 0, 0) {
            Err(Error::HuffmanTable(HuffmanTableError::MissingWeights)) => {}
            other => panic!("expected missing weights, got {:?}", other),
        }

        let mut table = HuffmanTable::new();
        match read_huffman_table(&mut table, &[129, 0xDD], 0, 0) {
            Err(Error::HuffmanTable(HuffmanTableError::WeightBiggerThanMaxNumBits { got: 13 })) => {
            }
            other => panic!("expected a too-large weight, got {:?}", other),
        }

        let mut table = HuffmanTable::new();
        match read_huffman_table(&mut table, &[129, 0xCC], 0, 0) {
            Err(Error::HuffmanTable(HuffmanTableError::MaxBitsTooHigh { got: 13 })) => {}
            other => panic!("expected a too-deep table, got {:?}", other),
        }
    }

    /// Use the v0.5 fixture's real FSE weight description to reach the branches after the FSE table
    /// itself: a description with no bitstream, a stream with no end marker, and a stream whose
    /// final states are not zero.
    #[test]
    fn huffman_table_covers_the_fse_weight_stream_boundaries() {
        crate::tests::with_watchdog("huffman weight stream boundaries", || {
            const FRAME: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v05.zst");
            let payload = &FRAME[11..11 + 125];
            assert_eq!(payload[0], 0x1E);
            let description = &payload[1..1 + 30];
            let table_bytes = FSETable::new(255)
                .build_decoder(description, 6)
                .expect("fixture FSE description");
            assert!(table_bytes < 30);

            // A description that consumes every byte leaves no bitstream.
            let mut no_bitstream = vec![table_bytes as u8];
            no_bitstream.extend_from_slice(&description[..table_bytes]);
            let mut table = HuffmanTable::new();
            match read_huffman_table(&mut table, &no_bitstream, 0, 0) {
                Err(Error::Corrupt { reason, .. }) => {
                    assert_eq!(reason, "legacy Huffman weight FSE table has no bitstream");
                }
                other => panic!("expected a named missing weight bitstream, got {:?}", other),
            }

            // Zeroing the stream removes the end marker.
            let mut no_marker = Vec::from(&payload[..1 + 30]);
            no_marker[1 + table_bytes..].fill(0);
            let mut table = HuffmanTable::new();
            match read_huffman_table(&mut table, &no_marker, 0, 0) {
                Err(Error::Corrupt { reason, .. }) => {
                    assert_eq!(reason, "bitstream has no end marker");
                }
                other => panic!("expected a named missing end marker, got {:?}", other),
            }

            // A shorter stream can still end with a marker but leave a state non-zero when the bits
            // run out. At least one truncation of this real stream does exactly that.
            let mut saw_nonzero_state = false;
            for cut in 1..30 - table_bytes {
                let mut source = vec![(table_bytes + cut) as u8];
                source.extend_from_slice(&description[..table_bytes]);
                source.extend_from_slice(&payload[1 + table_bytes..1 + table_bytes + cut]);
                let mut table = HuffmanTable::new();
                if let Err(Error::Corrupt { reason, .. }) =
                    read_huffman_table(&mut table, &source, 0, 0)
                {
                    if reason == "legacy Huffman weight bitstream did not end in both zero states" {
                        saw_nonzero_state = true;
                        break;
                    }
                }
            }
            assert!(
                saw_nonzero_state,
                "no truncation of the fixture stream leaves a non-zero final state"
            );
        });
    }

    // ---- length extension -------------------------------------------------------------

    #[test]
    fn extend_length_covers_both_replacement_spellings_and_the_low_bit() {
        // A plain byte below 255 is added to the base length.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[0xFE],
                &mut position,
                LengthExtension::LittleEndian24,
                0,
                0
            )
            .unwrap(),
            63 + 0xFE
        );

        // v0.2-v0.4: three little-endian bytes replace the length.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x12, 0x34, 0x01],
                &mut position,
                LengthExtension::LittleEndian24,
                0,
                0
            )
            .unwrap(),
            0x013412
        );
        assert_eq!(position, 3);

        // The same three-byte read after two bytes already consumed.
        let mut position = 2;
        assert_eq!(
            extend_length(
                63,
                &[0xAA, 0xBB, 255, 0x12, 0x34, 0x01],
                &mut position,
                LengthExtension::LittleEndian24,
                0,
                0
            )
            .unwrap(),
            0x013412
        );
        assert_eq!(position, 5);

        // Trailing bytes keep the consumed position visible instead of collapsing it to the last
        // index, so the `+= 3` step is observable.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x12, 0x34, 0x01, 0xAA],
                &mut position,
                LengthExtension::LittleEndian24,
                0,
                0
            )
            .unwrap(),
            0x013412
        );
        assert_eq!(position, 4);

        // Too few bytes leaves the base length; the late correction backs up one byte.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x12],
                &mut position,
                LengthExtension::LittleEndian24,
                0,
                0
            )
            .unwrap(),
            63
        );
        assert_eq!(position, 1);

        // v0.5: two little-endian bytes shifted right one, low bit clear.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x34, 0x12],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0
            )
            .unwrap(),
            0x1234 >> 1
        );
        assert_eq!(position, 2);

        // A clear low bit must ignore a third byte even when it is there.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x34, 0x12, 0xAB],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0
            )
            .unwrap(),
            0x1234 >> 1
        );
        assert_eq!(position, 3);

        // A set low bit adds the third byte in the high half before the shift.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x35, 0x12, 0x01],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0
            )
            .unwrap(),
            0x011235 >> 1
        );
        assert_eq!(position, 3);

        // The third-byte increment is visible when another byte follows it.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x35, 0x12, 0x01, 0xAA],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0
            )
            .unwrap(),
            0x011235 >> 1
        );
        assert_eq!(position, 4);

        // A set low bit with no third byte still decodes the two-byte value.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[255, 0x35, 0x12],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0
            )
            .unwrap(),
            0x1235 >> 1
        );
        assert_eq!(position, 2);

        // The same shifted spelling after two consumed bytes, where `position + 2` differs from
        // `position * 2`.
        let mut position = 2;
        assert_eq!(
            extend_length(
                63,
                &[0xAA, 0xBB, 255, 0x34, 0x12],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0
            )
            .unwrap(),
            0x1234 >> 1
        );
        assert_eq!(position, 4);

        // An empty dumps field leaves the length alone.
        let mut position = 0;
        assert_eq!(
            extend_length(
                63,
                &[],
                &mut position,
                LengthExtension::LittleEndian24,
                0,
                0
            )
            .unwrap(),
            63
        );
        assert_eq!(position, 0);

        // Exactly the block size is legal; only a larger replacement is refused.
        let mut position = 0;
        assert_eq!(
            extend_length(
                0,
                &[255, 0x00, 0x00, 0x02],
                &mut position,
                LengthExtension::LittleEndian24,
                0,
                0
            )
            .unwrap(),
            LEGACY_BLOCK_SIZE
        );

        // A replacement above the block size is named rather than allocated.
        let mut position = 0;
        match extend_length(
            0,
            &[255, 0xFF, 0xFF, 0xFF],
            &mut position,
            LengthExtension::LittleEndian24,
            0,
            0,
        ) {
            Err(Error::Corrupt { reason, .. }) => {
                assert!(
                    reason.contains("exceeds the legacy block size"),
                    "unexpected reason: {}",
                    reason
                );
            }
            other => panic!("expected a named oversized length, got {:?}", other),
        }
    }

    // ---- error text -------------------------------------------------------------------

    #[test]
    fn legacy_decode_error_messages_are_frozen() {
        use crate::decoding::errors::{FSETableError, HuffmanTableError};
        use alloc::format;

        let read = || crate::io::Error::from(crate::io::ErrorKind::UnexpectedEof);
        let cases: Vec<(Error, &str)> = vec![
            (
                Error::TruncatedFrame {
                    section: Section::Literals,
                    block_index: 2,
                    offset: 17,
                    needed: 5,
                    available: 3,
                },
                "legacy frame truncated in literals section of block 2 at byte 17: needed 5 bytes, got 3",
            ),
            (
                Error::Read {
                    section: Section::Magic,
                    block_index: 1,
                    source: read(),
                },
                "error reading magic number of legacy block 1: unexpected end of file",
            ),
            (
                Error::Corrupt {
                    block_index: 3,
                    offset: 99,
                    reason: "test reason",
                },
                "corrupt legacy frame in block 3 at byte 99: test reason",
            ),
            (
                Error::ReservedWindowDescriptorBits { descriptor: 0xA5 },
                "legacy window descriptor 0xA5 has the reserved bits set; bits 7-4 must be zero",
            ),
            (
                Error::ReservedFrameDescriptorBits {
                    descriptor: 0x28,
                    mask: 0x08,
                },
                "legacy frame descriptor 0x28 has reserved bits set; mask 0x08 must be zero",
            ),
            (
                Error::HuffmanTableNotInContext { block_index: 4 },
                "legacy v0.7 block 4 repeats a Huffman table before any block defined one",
            ),
            (
                Error::WindowLogTooLarge { window_log: 31 },
                "legacy v0.7 window log 31 exceeds the format's maximum",
            ),
            (
                Error::WindowSizeTooLarge {
                    window_size: 1 << 40,
                },
                "legacy v0.7 window size 1099511627776 bytes exceeds the format's maximum",
            ),
            (
                Error::ContentSizeMismatch {
                    declared: 10,
                    actual: 20,
                },
                "legacy frame declared a content size of 10 bytes but decoded 20",
            ),
            (
                Error::FseTable(FSETableError::AccLogIsZero),
                "corrupt legacy FSE table: AccLogIsZero",
            ),
            (
                Error::HuffmanTable(HuffmanTableError::SourceIsEmpty),
                "corrupt legacy Huffman table: SourceIsEmpty",
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(format!("{}", error), expected);
            // Exercise `source()` as well: only `Read` has one.
            let source = {
                #[cfg(feature = "std")]
                {
                    use alloc::string::ToString;
                    use std::error::Error as StdError;
                    StdError::source(&error).map(ToString::to_string)
                }
                #[cfg(not(feature = "std"))]
                {
                    None::<alloc::string::String>
                }
            };
            if matches!(error, Error::Read { .. }) {
                #[cfg(feature = "std")]
                assert_eq!(source.as_deref(), Some("unexpected end of file"));
                // Without `std` the error chain is not exposed through `Error::source`.
                #[cfg(not(feature = "std"))]
                assert_eq!(source, None);
            } else {
                assert_eq!(source, None);
            }
        }
    }
    #[test]
    fn v05_huffman_table_errors_are_propagated() {
        // A valid three-byte header, a one-byte RLE weight table and no stream. The error comes
        // from `huffman_literals` through the `?` and keeps the body offset plus both header
        // lengths.
        let body = [0x10, 0x00, 0x01, 244, 0x00];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_literals_v05(&body, &V05_PARAMS, &mut context, 0, 7) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert_eq!(offset, 7 + 3 + 1, "body offset plus both header lengths");
                assert!(
                    reason.contains("empty single-stream"),
                    "unexpected reason: {}",
                    reason
                );
            }
            other => panic!("expected a named missing stream, got {:?}", other),
        }

        // A malformed weight description is also propagated.
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        assert!(
            decode_literals_v05(
                &[0x10, 0x00, 0x01, 0x00, 0x00],
                &V05_PARAMS,
                &mut context,
                0,
                0
            )
            .is_err(),
            "a malformed Huffman table must not decode"
        );
    }

    /// A corrupt FSE weight stream that never reaches its zero states stops at the 255-entry cap
    /// instead of growing without bound. One appended byte is enough on the v0.5 fixture: the cap
    /// sees the weight count grow by two per loop, so it stops it on the odd check.
    #[test]
    fn huffman_weight_list_stops_at_255_entries() {
        const FRAME: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v05.zst");
        let payload = &FRAME[11..11 + 125];
        let description = &payload[1..1 + 30];
        let table_bytes = FSETable::new(255)
            .build_decoder(description, 6)
            .expect("fixture FSE description");
        let stream = &payload[1 + table_bytes..1 + 30];

        let mut source = vec![(table_bytes + stream.len() + 1) as u8];
        source.extend_from_slice(&description[..table_bytes]);
        source.extend_from_slice(stream);
        source.push(0x80);

        let mut table = HuffmanTable::new();
        match read_huffman_table(&mut table, &source, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert_eq!(reason, "legacy Huffman weight list exceeds 255 entries");
            }
            other => panic!("expected the weight-list cap, got {:?}", other),
        }
    }
    /// `LEGACY_BLOCK_SIZE` itself is legal. These six exact-size sections kill the `>` -> `>=`
    /// and `>` -> `==` mutants of every "exceeds the block size" check.
    #[test]
    fn literal_size_at_the_block_limit_is_accepted() {
        let limit = LEGACY_BLOCK_SIZE;

        // compact raw
        let mut raw = vec![0x5A; 3 + limit];
        let packed = ((limit as u32) << 2) | 1;
        raw[..4].copy_from_slice(&packed.to_le_bytes());
        raw[3] = 0xA7;
        raw[4..].fill(0x3C);
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        let (decoded, used) = decode_literals_compact(&raw, &V04_PARAMS, &mut context, 0, 0)
            .expect("compact raw at the limit");
        assert_eq!(decoded.len(), limit);
        assert_eq!(used, 3 + limit);

        // compact RLE
        let mut rle = [0u8; 4];
        let packed = ((limit as u32) << 2) | 2;
        rle.copy_from_slice(&packed.to_le_bytes());
        rle[3] = 0xB3;
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        let (decoded, used) = decode_literals_compact(&rle, &V04_PARAMS, &mut context, 0, 0)
            .expect("compact RLE at the limit");
        assert_eq!(decoded.len(), limit);
        assert_eq!(used, 4);

        // compact Huffman
        let literals = literal_sample(limit, 64);
        let payload = huffman_payload(&literals, true);
        let section = compact_huffman_section(limit, 0, &payload);
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        let (decoded, used) = decode_literals_compact(&section, &V04_PARAMS, &mut context, 0, 0)
            .expect("compact Huffman at the limit");
        assert_eq!(decoded, literals);
        assert_eq!(used, section.len());

        // v0.5 Huffman
        let section = v05_huffman_section(&payload, limit, 3, false);
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let (decoded, used) = decode_literals_v05(&section, &V05_PARAMS, &mut context, 0, 0)
            .expect("v0.5 Huffman at the limit");
        assert_eq!(decoded, literals);
        assert_eq!(used, section.len());

        // v0.5 raw
        let (header, decoded_size) = v05_raw_rle_header(limit, 3, 2);
        let mut body = header.clone();
        body.extend((0..decoded_size).map(|index| (index * 11 + 5) as u8));
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let (decoded, used) = decode_literals_v05(&body, &V05_PARAMS, &mut context, 0, 0)
            .expect("v0.5 raw at the limit");
        assert_eq!(decoded, body[header.len()..]);
        assert_eq!(used, body.len());

        // v0.5 RLE
        let (header, decoded_size) = v05_raw_rle_header(limit, 3, 3);
        let mut body = header.clone();
        body.push(0xCC);
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let (decoded, used) = decode_literals_v05(&body, &V05_PARAMS, &mut context, 0, 0)
            .expect("v0.5 RLE at the limit");
        assert_eq!(decoded, vec![0xCC; decoded_size]);
        assert_eq!(used, body.len());
    }
    /// Each prefix of the fixture's weight bitstream is classified: only the three cuts that
    /// happen to end on a legal table build succeed. This pins the final-state check, including
    /// that one non-zero state is enough to refuse the stream.
    #[test]
    fn huffman_weight_stream_state_check_is_exact() {
        crate::tests::with_watchdog("huffman weight stream state check", || {
            const FRAME: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v05.zst");
            let payload = &FRAME[11..11 + 125];
            let description = &payload[1..1 + 30];
            let table_bytes = FSETable::new(255)
                .build_decoder(description, 6)
                .expect("fixture FSE description");
            let stream = &payload[1 + table_bytes..1 + 30];
            let mut built = Vec::new();
            for cut in 1..=stream.len() {
                let mut source = vec![(table_bytes + cut) as u8];
                source.extend_from_slice(&description[..table_bytes]);
                source.extend_from_slice(&stream[..cut]);
                let mut table = HuffmanTable::new();
                built.push(read_huffman_table(&mut table, &source, 0, 0).is_ok());
            }
            let expected = [
                false, false, false, false, false, false, false, false, false, false, false, false,
                true, false, false, false, false, false, false, false, false, false, false, false,
                false, true, true,
            ];
            assert_eq!(built, expected);
        });
    }
    // ---- ZSTD-2.14: direct tests for headers, symbol tables and sequences -----------------
    //
    // The legacy fixtures each exercise one spelling. These call the parsers with every
    // spelling and with field values that are not 0/1, so moving a bit, mask or shift is
    // visible in the result rather than hidden by a degenerate value.

    /// Bits in the order `BitReaderReversed` will read them, packed into whole bytes.
    fn pack_read_bits(bits: &[u8]) -> Vec<u8> {
        let total = bits.len().div_ceil(8) * 8;
        let mut bytes = vec![0u8; total / 8];
        for (index, bit) in bits.iter().enumerate() {
            assert!(*bit <= 1);
            if *bit != 0 {
                let position = total - 1 - index;
                bytes[position / 8] |= 1 << (position % 8);
            }
        }
        bytes
    }

    /// The big-endian bit spelling of `value` in `count` bits.
    fn bits_msb(value: u64, count: usize) -> Vec<u8> {
        (0..count)
            .rev()
            .map(|shift| ((value >> shift) & 1) as u8)
            .collect()
    }

    /// A valid FSE table description, written by the crate's own table writer.
    fn fse_description(accuracy_log: u8, probabilities: &[i32]) -> Vec<u8> {
        use crate::bit_io::BitWriter;
        use crate::fse::fse_encoder::build_table_from_probabilities;
        let table = build_table_from_probabilities(probabilities, accuracy_log);
        let mut writer = BitWriter::new();
        table.write_table(&mut writer);
        writer.dump()
    }

    fn v07_header(bytes: &[u8]) -> (Result<V07Header, Error>, u64) {
        let mut source = bytes;
        let mut read = 0u64;
        let result = read_v07_header(&mut source, &mut read);
        (result, read)
    }

    fn v06_test_description() -> Vec<u8> {
        // acc_log 6, probability sum 64; symbols 2..6 are used.
        fse_description(6, &[0, 0, -1, 3, 2, 2, 56])
    }

    #[test]
    fn params_for_has_one_row_for_every_legacy_format_and_none_for_modern() {
        let rows = [
            (FrameFormat::V02, &V02_PARAMS),
            (FrameFormat::V03, &V03_PARAMS),
            (FrameFormat::V04, &V04_PARAMS),
            (FrameFormat::V05, &V05_PARAMS),
            (FrameFormat::V06, &V06_PARAMS),
            (FrameFormat::V07, &V07_PARAMS),
        ];
        for (format, expected) in rows {
            let got = params_for(format).expect("every legacy format has a row");
            assert_eq!(got.frame_header, expected.frame_header);
            assert_eq!(got.nb_seq_schema, expected.nb_seq_schema);
            assert_eq!(got.initial_prev_offset, expected.initial_prev_offset);
            assert_eq!(
                got.initial_sequence_offset,
                expected.initial_sequence_offset
            );
            assert_eq!(got.max_literal_length, expected.max_literal_length);
            assert_eq!(got.max_match_length, expected.max_match_length);
            assert_eq!(got.max_offset_code, expected.max_offset_code);
        }
        assert!(params_for(FrameFormat::V1).is_none());
        assert!(params_for(FrameFormat::Zstd1Magicless).is_none());
    }

    #[test]
    fn v06_default_norms_and_logs_are_the_reference_tables() {
        assert_eq!(
            V06_LL_DEFAULT_NORM,
            [
                4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1,
                1, 1, 1, 1, -1, -1, -1, -1,
            ]
        );
        assert_eq!(
            V06_ML_DEFAULT_NORM,
            [
                1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
                1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
            ]
        );
        assert_eq!(
            V06_OF_DEFAULT_NORM,
            [
                1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1,
                -1, -1,
            ]
        );
        assert_eq!(v06_default_norm(0).0, 6);
        assert_eq!(v06_default_norm(1).0, 5);
        assert_eq!(v06_default_norm(2).0, 6);
        assert_eq!(v06_default_norm(0).1, &V06_LL_DEFAULT_NORM[..]);
        assert_eq!(v06_default_norm(1).1, &V06_OF_DEFAULT_NORM[..]);
        assert_eq!(v06_default_norm(2).1, &V06_ML_DEFAULT_NORM[..]);
    }

    #[test]
    fn v07_header_reads_fractional_window_dict_and_four_byte_content_size() {
        // fcsID 2, unused bit 4 set, checksum, dictID 4 bytes, non-direct.
        let bytes = [0x97, 0x5B, 0x78, 0x56, 0x34, 0x12, 0x04, 0x03, 0x02, 0x01];
        let (result, read) = v07_header(&bytes);
        let header = result.expect("well-formed v0.7 header");
        assert_eq!(read, 10);
        assert_eq!(header.window_log, Some(21));
        let base = 1u64 << 21;
        assert_eq!(header.window_size, Some(base + (base >> 3) * 3));
        assert_eq!(header.dict_id, Some(0x1234_5678));
        assert_eq!(header.content_size, Some(0x0102_0304));
        assert!(header.checksum_flag);
    }

    #[test]
    fn v07_header_reads_each_dict_and_content_size_length() {
        // fcsID 1, dictID 1, no checksum, fractional window mantissa 0.
        let (result, read) = v07_header(&[0x41, 0x08, 0x7A, 0x34, 0x12]);
        let header = result.expect("fcsID 1 and dictID 1");
        assert_eq!(read, 5);
        assert_eq!(header.window_log, Some(11));
        assert_eq!(header.window_size, Some(1 << 11));
        assert_eq!(header.dict_id, Some(0x7A));
        assert_eq!(header.content_size, Some(0x1234 + 256));
        assert!(!header.checksum_flag);

        // fcsID 2, dictID 2.
        let (result, read) = v07_header(&[0x82, 0x00, 0x34, 0x12, 0xEF, 0xBE, 0xAD, 0x0D]);
        let header = result.expect("fcsID 2 and dictID 2");
        assert_eq!(read, 8);
        assert_eq!(header.window_log, Some(10));
        assert_eq!(header.window_size, Some(1 << 10));
        assert_eq!(header.dict_id, Some(0x1234));
        assert_eq!(header.content_size, Some(0x0DAD_BEEF));

        // fcsID 3, non-direct: the content size may exceed the window limit independently.
        let (result, read) =
            v07_header(&[0xC0, 0x00, 0xEF, 0xCD, 0xAB, 0x89, 0x67, 0x45, 0x23, 0x01]);
        let header = result.expect("fcsID 3");
        assert_eq!(read, 10);
        assert_eq!(header.window_log, Some(10));
        assert_eq!(header.content_size, Some(0x0123_4567_89AB_CDEF));
        assert_eq!(header.window_size, Some(1 << 10));
    }

    #[test]
    fn v07_header_reads_direct_one_byte_size_and_zero_dictionary() {
        // Direct, fcsID 0 (one byte), dictID 1 whose value is zero.
        let (result, read) = v07_header(&[0x21, 0x00, 0x7B]);
        let header = result.expect("direct one-byte content size");
        assert_eq!(read, 3);
        assert_eq!(header.window_log, None);
        assert_eq!(header.content_size, Some(123));
        assert_eq!(header.window_size, Some(123));
        assert_eq!(header.dict_id, None);
        assert!(!header.checksum_flag);

        // Direct + checksum, and no content-size field is impossible in direct mode.
        let (result, _) = v07_header(&[0x24, 0x05]);
        let header = result.expect("direct checksum frame");
        assert!(header.checksum_flag);
        assert_eq!(header.content_size, Some(5));
    }

    #[test]
    fn v07_header_without_content_size_still_reads_the_window() {
        let (result, read) = v07_header(&[0x00, 0x08]);
        let header = result.expect("non-direct frame without a content size");
        assert_eq!(read, 2);
        assert_eq!(header.window_log, Some(11));
        assert_eq!(header.window_size, Some(1 << 11));
        assert_eq!(header.content_size, None);
        assert_eq!(header.dict_id, None);
        assert!(!header.checksum_flag);
    }

    #[test]
    fn v07_header_names_the_reserved_bit_and_window_limits() {
        match v07_header(&[0x08]) {
            (Err(Error::ReservedFrameDescriptorBits { descriptor, mask }), _) => {
                assert_eq!(descriptor, 0x08);
                assert_eq!(mask, 0x08);
            }
            other => panic!("expected the reserved-bit error, got {:?}", other),
        }

        // The largest legal logarithm is 27, with a zero mantissa.
        let (result, _) = v07_header(&[0x00, 0x88]);
        let header = result.expect("windowLog 27 is legal");
        assert_eq!(header.window_log, Some(27));
        assert_eq!(header.window_size, Some(1 << 27));

        match v07_header(&[0x00, 0x90]) {
            (Err(Error::WindowLogTooLarge { window_log }), _) => assert_eq!(window_log, 28),
            other => panic!("expected WindowLogTooLarge, got {:?}", other),
        }

        // A fractional window above the maximum is named separately.
        match v07_header(&[0x00, 0x89]) {
            (Err(Error::WindowSizeTooLarge { window_size }), _) => {
                assert!(window_size > (1 << 27));
            }
            other => panic!("expected WindowSizeTooLarge, got {:?}", other),
        }

        // The same limit applies to a direct-mode content size.
        let mut direct = vec![0xE0];
        direct.extend_from_slice(&((1u64 << 27) + 1).to_le_bytes());
        match v07_header(&direct) {
            (Err(Error::WindowSizeTooLarge { window_size }), _) => {
                assert_eq!(window_size, (1 << 27) + 1);
            }
            other => panic!(
                "expected WindowSizeTooLarge for direct mode, got {:?}",
                other
            ),
        }
    }

    #[test]
    fn v07_header_truncation_names_each_field() {
        let cases: &[(&[u8], usize, usize)] = &[
            (&[0x20], 1, 0),             // direct content size
            (&[0x00], 1, 0),             // window descriptor
            (&[0x01, 0x08], 1, 0),       // dictionary id
            (&[0x40, 0x08], 2, 0),       // two-byte content size
            (&[0x40, 0x08, 0x34], 2, 1), // two-byte content size, one byte present
        ];
        for (bytes, needed, available) in cases {
            match v07_header(bytes) {
                (
                    Err(Error::TruncatedFrame {
                        section,
                        needed: got_needed,
                        available: got_available,
                        ..
                    }),
                    _,
                ) => {
                    assert_eq!(section, Section::FrameHeader);
                    assert_eq!(got_needed, *needed);
                    assert_eq!(got_available, *available);
                }
                other => panic!("expected truncation for {:?}, got {:?}", bytes, other),
            }
        }
    }

    #[test]
    fn read_content_size_covers_all_four_v06_lengths_and_the_absent_schema() {
        let mut read = 7u64;
        let mut source: &[u8] = &[0x40, 0x7F];
        assert_eq!(
            read_content_size(&mut source, 0x40, ContentSizeSchema::Absent, &mut read).unwrap(),
            None
        );
        assert_eq!(read, 7, "an absent schema consumes nothing");
        assert_eq!(source.len(), 2);

        // A zero flag means no field, even when bytes follow.
        let mut read = 0;
        let mut source: &[u8] = &[0xAA; 8];
        assert_eq!(
            read_content_size(&mut source, 0x00, ContentSizeSchema::V06, &mut read).unwrap(),
            None
        );
        assert_eq!(read, 0);

        let cases: &[(&[u8], u8, u64, u64)] = &[
            (&[0x7F], 0x40, 0x7F, 1),
            (&[0x34, 0x12], 0x80, 0x1234 + 256, 2),
            (
                &[0xEF, 0xCD, 0xAB, 0x89, 0x67, 0x45, 0x23, 0x01],
                0xC0,
                0x0123_4567_89AB_CDEF,
                8,
            ),
            (&[0x11; 8], 0xFF, u64::from_le_bytes([0x11; 8]), 8),
        ];
        for (bytes, descriptor, expected, consumed) in cases {
            let mut read = 3;
            let mut source = *bytes;
            assert_eq!(
                read_content_size(&mut source, *descriptor, ContentSizeSchema::V06, &mut read)
                    .unwrap(),
                Some(*expected)
            );
            assert_eq!(read, 3 + consumed);
        }
    }

    #[test]
    fn read_content_size_truncation_names_the_frame_header() {
        for (bytes, needed) in [(&[][..], 1usize), (&[0x7F][..], 2), (&[0x7F, 0x7F][..], 8)] {
            let mut read = 0;
            let mut source = bytes;
            let descriptor = match needed {
                1 => 0x40,
                2 => 0x80,
                _ => 0xC0,
            };
            match read_content_size(&mut source, descriptor, ContentSizeSchema::V06, &mut read) {
                Err(Error::TruncatedFrame {
                    section,
                    needed: got,
                    available,
                    ..
                }) => {
                    assert_eq!(section, Section::FrameHeader);
                    assert_eq!(got, needed);
                    assert_eq!(available, bytes.len());
                }
                other => panic!("expected content-size truncation, got {:?}", other),
            }
        }
    }

    #[test]
    fn read_symbol_table_v02_covers_raw_rle_and_fse_spellings() {
        // v0.2 table type 1 is a fixed-width raw table and consumes no bytes.
        let mut position = 0;
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        let table = read_symbol_table(
            &[],
            &mut position,
            1,
            &V02_PARAMS,
            0,
            63,
            10,
            6,
            &mut context,
            0,
            0,
        )
        .expect("raw table");
        match table {
            SymbolTable::Raw { bits } => assert_eq!(bits, 6),
            _ => panic!("expected a raw table"),
        }
        assert_eq!(position, 0);

        // The offset table's RLE symbol is masked with MaxOff; other tables are not.
        let mut position = 2;
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        let table = read_symbol_table(
            &[0xAA, 0xBB, 0xFF],
            &mut position,
            2,
            &V02_PARAMS,
            1,
            31,
            9,
            5,
            &mut context,
            0,
            0,
        )
        .expect("offset RLE table");
        match table {
            SymbolTable::Rle(symbol) => assert_eq!(symbol, 31),
            _ => panic!("expected an RLE table"),
        }
        assert_eq!(position, 3);

        let mut position = 2;
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        let table = read_symbol_table(
            &[0xAA, 0xBB, 0xFF],
            &mut position,
            2,
            &V02_PARAMS,
            0,
            63,
            10,
            6,
            &mut context,
            0,
            0,
        )
        .expect("literal RLE table");
        match table {
            SymbolTable::Rle(symbol) => assert_eq!(symbol, 0xFF),
            _ => panic!("expected an RLE table"),
        }

        // Type 3 is the v0.2 FSE spelling.
        let description = v06_test_description();
        let mut source = description.clone();
        source.extend_from_slice(&[0xAA, 0xBB]);
        let mut position = 0;
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        let table = read_symbol_table(
            &source,
            &mut position,
            3,
            &V02_PARAMS,
            0,
            63,
            10,
            6,
            &mut context,
            0,
            0,
        )
        .expect("FSE table");
        assert!(matches!(table, SymbolTable::Fse(_)));
        assert_eq!(position, description.len());
        assert!(context.sequence_tables[0].is_none());
    }

    #[test]
    fn read_symbol_table_v05_and_v07_cover_raw_rle_static_and_context() {
        // v0.5 type 0 is raw.
        let mut position = 0;
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        let table = read_symbol_table(
            &[],
            &mut position,
            0,
            &V05_PARAMS,
            0,
            63,
            10,
            6,
            &mut context,
            0,
            0,
        )
        .expect("raw table");
        match table {
            SymbolTable::Raw { bits } => assert_eq!(bits, 6),
            _ => panic!("expected a raw table"),
        }

        // v0.5 type 1 is RLE, and the symbol byte must be present.
        let mut position = 2;
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match read_symbol_table(
            &[0xAA, 0xBB],
            &mut position,
            1,
            &V05_PARAMS,
            0,
            63,
            10,
            6,
            &mut context,
            0,
            100,
        ) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("RLE symbol"));
                assert_eq!(offset, 102);
            }
            other => panic!("expected a missing RLE symbol error, got {:?}", other),
        }

        // A static table outside the frame context is refused.
        let mut position = 2;
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match read_symbol_table(
            &[0xAA, 0xBB],
            &mut position,
            2,
            &V05_PARAMS,
            0,
            63,
            10,
            6,
            &mut context,
            0,
            100,
        ) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("no earlier sequence table"));
                assert_eq!(offset, 102);
            }
            other => panic!("expected a static-table scope error, got {:?}", other),
        }

        // In v0.7 the table lives in the frame context: first it must be absent, then an
        // FSE table is cached, then type 2 repeats it without consuming bytes.
        let mut position = 3;
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        match read_symbol_table(
            &[0xAA, 0xBB, 0xCC],
            &mut position,
            2,
            &V07_PARAMS,
            0,
            35,
            9,
            6,
            &mut context,
            0,
            100,
        ) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("before any block built one"));
                assert_eq!(offset, 103);
            }
            other => panic!("expected a pre-entropy static error, got {:?}", other),
        }

        context.fse_entropy = true;
        let mut position = 4;
        match read_symbol_table(
            &[0xAA, 0xBB, 0xCC, 0xDD],
            &mut position,
            2,
            &V07_PARAMS,
            0,
            35,
            9,
            6,
            &mut context,
            0,
            100,
        ) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("no table in the frame context"));
                assert_eq!(offset, 104);
            }
            other => panic!("expected a missing cached table error, got {:?}", other),
        }

        let description = v06_test_description();
        let mut position = 0;
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        let table = read_symbol_table(
            &description,
            &mut position,
            3,
            &V07_PARAMS,
            0,
            35,
            9,
            6,
            &mut context,
            0,
            0,
        )
        .expect("v0.7 FSE table");
        assert!(matches!(table, SymbolTable::Fse(_)));
        assert_eq!(position, description.len());
        assert!(context.sequence_tables[0].is_some());
        context.fse_entropy = true;

        let mut position = 123;
        let repeated = read_symbol_table(
            &[],
            &mut position,
            2,
            &V07_PARAMS,
            0,
            35,
            9,
            6,
            &mut context,
            0,
            0,
        )
        .expect("repeated table");
        assert!(matches!(repeated, SymbolTable::Fse(_)));
        assert_eq!(position, 123, "a repeated table consumes no bytes");

        // A per-block scope must not populate the frame context.
        let mut position = 0;
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        read_symbol_table(
            &description,
            &mut position,
            3,
            &V05_PARAMS,
            0,
            63,
            10,
            6,
            &mut context,
            0,
            0,
        )
        .expect("v0.5 FSE table");
        assert!(context.sequence_tables[0].is_none());
    }

    #[test]
    fn read_symbol_table_v06_rle_symbol_limit_and_default_norm_raw_table() {
        // v0.6's raw spelling is the version's default distribution.
        let mut position = 0;
        let mut context = LegacyFrameContext::new(&V06_PARAMS);
        let table = read_symbol_table(
            &[],
            &mut position,
            0,
            &V06_PARAMS,
            0,
            35,
            9,
            6,
            &mut context,
            0,
            0,
        )
        .expect("default-norm raw table");
        match table {
            SymbolTable::Fse(fse) => assert_eq!(fse.accuracy_log, 6),
            _ => panic!("expected the default FSE table"),
        }

        // The limit is inclusive and the error offset names the consumed symbol byte.
        let mut position = 2;
        let mut context = LegacyFrameContext::new(&V06_PARAMS);
        let table = read_symbol_table(
            &[0xAA, 0xBB, 28],
            &mut position,
            1,
            &V06_PARAMS,
            1,
            28,
            8,
            5,
            &mut context,
            0,
            100,
        )
        .expect("symbol at the maximum");
        match table {
            SymbolTable::Rle(symbol) => assert_eq!(symbol, 28),
            _ => panic!("expected an RLE table"),
        }
        assert_eq!(position, 3);

        let mut position = 2;
        let mut context = LegacyFrameContext::new(&V06_PARAMS);
        match read_symbol_table(
            &[0xAA, 0xBB, 29],
            &mut position,
            1,
            &V06_PARAMS,
            1,
            28,
            8,
            5,
            &mut context,
            0,
            100,
        ) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("exceeds this version's maximum"));
                assert_eq!(offset, 102, "section offset plus consumed byte minus one");
            }
            other => panic!("expected an RLE symbol-limit error, got {:?}", other),
        }
    }

    // ---- decode_frame -----------------------------------------------------------------

    fn framed(format: FrameFormat, body: &[u8]) -> Vec<u8> {
        let mut frame = format
            .magic_number()
            .expect("framed format")
            .to_le_bytes()
            .to_vec();
        frame.extend_from_slice(body);
        frame
    }

    fn decode_bytes(frame: &[u8], format: FrameFormat) -> Result<DecodedLegacyFrame, Error> {
        decode_frame(
            [frame[0], frame[1], frame[2], frame[3]],
            &frame[4..],
            format,
            params_for(format).expect("legacy format"),
        )
    }

    #[test]
    fn decode_frame_rejects_a_mismatched_magic() {
        match decode_bytes(&framed(FrameFormat::V02, &[]), FrameFormat::V03) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert_eq!(offset, 0);
                assert!(reason.contains("magic number does not match"));
            }
            other => panic!("expected a named magic mismatch, got {:?}", other),
        }
    }

    #[test]
    fn decode_frame_reads_raw_and_rle_blocks_with_every_header_byte() {
        // Two raw blocks: the first 3 bytes, the second with the high content-size bits set.
        let mut body = vec![0x40, 0x00, 0x03];
        body.extend_from_slice(b"abc");
        body.extend_from_slice(&[0x41, 0x00, 0x03]);
        body.extend_from_slice(&[0x5A; 0x10003]);
        body.extend_from_slice(&[0xC0, 0x00, 0x00]);
        let frame = framed(FrameFormat::V02, &body);
        let decoded = decode_bytes(&frame, FrameFormat::V02).expect("two raw blocks");
        assert_eq!(decoded.blocks, 2);
        assert_eq!(decoded.output.len(), 3 + 0x10003);
        assert_eq!(&decoded.output[..3], b"abc");
        assert!(decoded.output[3..].iter().all(|byte| *byte == 0x5A));
        assert_eq!(decoded.bytes_read, frame.len() as u64);

        // A raw block of exactly the legacy limit is legal; one byte more is named.
        let mut body = vec![0x42, 0x00, 0x00];
        body.extend_from_slice(&vec![0x33; LEGACY_BLOCK_SIZE]);
        body.extend_from_slice(&[0xC0, 0x00, 0x00]);
        let frame = framed(FrameFormat::V02, &body);
        let decoded = decode_bytes(&frame, FrameFormat::V02).expect("block at the limit");
        assert_eq!(decoded.output.len(), LEGACY_BLOCK_SIZE);

        // The same limit after a non-empty first block: `output.len() - start` was already at
        // the limit, so adding the start to the difference must not make the frame fail.
        let mut body = vec![0x40, 0x00, 0x03];
        body.extend_from_slice(b"abc");
        body.extend_from_slice(&[0x42, 0x00, 0x00]);
        body.extend_from_slice(&vec![0x44; LEGACY_BLOCK_SIZE]);
        body.extend_from_slice(&[0xC0, 0x00, 0x00]);
        let frame = framed(FrameFormat::V02, &body);
        let decoded = decode_bytes(&frame, FrameFormat::V02).expect("limit after a prefix");
        assert_eq!(decoded.output.len(), 3 + LEGACY_BLOCK_SIZE);

        let frame = framed(FrameFormat::V02, &[0x42, 0x00, 0x01]);
        match decode_bytes(&frame, FrameFormat::V02) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert_eq!(offset, 4, "bytes_read - 3 at the block header");
                assert!(reason.contains("128 KiB"));
            }
            other => panic!("expected an oversized block error, got {:?}", other),
        }

        // A raw block followed by an RLE block: the second resize starts at output.len().
        let mut body = vec![0x40, 0x00, 0x03];
        body.extend_from_slice(b"abc");
        body.extend_from_slice(&[0x80, 0x01, 0x2C, 0xEE]);
        body.extend_from_slice(&[0xC0, 0x00, 0x00]);
        let frame = framed(FrameFormat::V02, &body);
        let decoded = decode_bytes(&frame, FrameFormat::V02).expect("raw then RLE");
        assert_eq!(decoded.output.len(), 3 + 300);
        assert_eq!(&decoded.output[..3], b"abc");
        assert!(decoded.output[3..].iter().all(|byte| *byte == 0xEE));
        assert_eq!(decoded.bytes_read, frame.len() as u64);
    }

    #[test]
    fn decode_frame_reads_a_v04_window_descriptor_and_a_300_byte_block() {
        let mut body = vec![0x05]; // windowLog 16, power of two
        body.extend_from_slice(&[0x40, 0x01, 0x2C]);
        body.extend_from_slice(&[0x77; 300]);
        body.extend_from_slice(&[0xC0, 0x00, 0x00]);
        let frame = framed(FrameFormat::V04, &body);
        let decoded = decode_bytes(&frame, FrameFormat::V04).expect("v0.4 raw block");
        assert_eq!(decoded.window_log, Some(16));
        assert_eq!(decoded.window_size, Some(1 << 16));
        assert_eq!(decoded.output, vec![0x77; 300]);
        assert_eq!(decoded.bytes_read, frame.len() as u64);
    }

    #[test]
    fn decode_frame_enforces_a_v06_content_size() {
        // descriptor 0x40: windowLog 12 and a one-byte content size of 5.
        let frame = framed(FrameFormat::V06, &[0x40, 0x05, 0xC0, 0x00, 0x00]);
        match decode_bytes(&frame, FrameFormat::V06) {
            Err(Error::ContentSizeMismatch { declared, actual }) => {
                assert_eq!(declared, 5);
                assert_eq!(actual, 0);
            }
            other => panic!("expected ContentSizeMismatch, got {:?}", other),
        }

        // A matching zero-size frame is accepted.
        let frame = framed(FrameFormat::V06, &[0x00, 0xC0, 0x00, 0x00]);
        let decoded = decode_bytes(&frame, FrameFormat::V06).expect("zero-size v0.6 frame");
        assert_eq!(decoded.window_log, Some(12));
        assert_eq!(decoded.output.len(), 0);
    }

    #[test]
    fn decode_frame_truncation_names_each_section() {
        let cases: &[(&[u8], FrameFormat, Section)] = &[
            (&[], FrameFormat::V04, Section::FrameHeader),
            (&[0x00], FrameFormat::V04, Section::BlockHeader),
            (&[0x40], FrameFormat::V06, Section::FrameHeader),
            (&[], FrameFormat::V02, Section::BlockHeader),
            (
                &[0x40, 0x00, 0x05, 1, 2, 3],
                FrameFormat::V02,
                Section::BlockBody,
            ),
            (&[0x80, 0x00, 0x05], FrameFormat::V02, Section::BlockBody),
            (&[0x00, 0x00, 0x01], FrameFormat::V02, Section::BlockBody),
        ];
        for (body, format, expected) in cases {
            let frame = framed(*format, body);
            match decode_bytes(&frame, *format) {
                Err(Error::TruncatedFrame { section, .. }) => assert_eq!(section, *expected),
                other => panic!(
                    "expected truncation in {} for {:?}, got {:?}",
                    expected, body, other
                ),
            }
        }
    }

    // ---- decode_sequences -------------------------------------------------------------

    /// A v0.5 sequence section with raw tables. Each tuple is
    /// `(ll, off, ml, off_extra, next_ll, next_off, next_ml)`.
    fn v05_raw_multi(sequences: &[(u8, u8, u8, u64, u8, u8, u8)], dumps: &[u8]) -> Vec<u8> {
        assert!(!sequences.is_empty() && sequences.len() <= 0x7F);
        assert!(dumps.len() < 256);
        let mut bits = vec![1u8];
        let (ll, off, ml, ..) = sequences[0];
        bits.extend(bits_msb(ll as u64, 6));
        bits.extend(bits_msb(off as u64, 5));
        bits.extend(bits_msb(ml as u64, 7));
        for (ll, off, ml, extra, next_ll, next_off, next_ml) in sequences {
            let extra_bits = (*off as usize).saturating_sub(1);
            bits.extend(bits_msb(*extra, extra_bits));
            bits.extend(bits_msb(*next_off as u64, 5));
            bits.extend(bits_msb(*next_ll as u64, 6));
            bits.extend(bits_msb(*next_ml as u64, 7));
            let _ = (ll, ml);
        }
        let mut section = vec![sequences.len() as u8, 0x00, dumps.len() as u8];
        section.extend_from_slice(dumps);
        section.extend_from_slice(&pack_read_bits(&bits));
        section
    }

    /// The v0.2/v0.4 spelling of [`v05_raw_multi`]: LL and Off update before the offset bits.
    fn v02_raw_multi(sequences: &[(u8, u8, u8, u64, u8, u8, u8)], dumps: &[u8]) -> Vec<u8> {
        assert!(!sequences.is_empty() && sequences.len() <= 0x7F);
        assert!(dumps.len() < 256);
        let mut bits = vec![1u8];
        let (ll, off, ml, ..) = sequences[0];
        bits.extend(bits_msb(ll as u64, 6));
        bits.extend(bits_msb(off as u64, 5));
        bits.extend(bits_msb(ml as u64, 7));
        for (_ll, off, _ml, extra, next_ll, next_off, next_ml) in sequences {
            bits.extend(bits_msb(*next_ll as u64, 6));
            bits.extend(bits_msb(*next_off as u64, 5));
            let extra_bits = (*off as usize).saturating_sub(1);
            bits.extend(bits_msb(*extra, extra_bits));
            bits.extend(bits_msb(*next_ml as u64, 7));
        }
        let mut section = vec![sequences.len() as u8, 0x00, 0x54, dumps.len() as u8];
        section.extend_from_slice(dumps);
        section.extend_from_slice(&pack_read_bits(&bits));
        section
    }

    /// A v0.6/v0.7 sequence section with three RLE tables and `(off_extra, ml_extra,
    /// ll_extra)` per sequence.
    fn triple_rle_section(ll: u8, off: u8, ml: u8, extras: &[(u64, u64, u64)]) -> Vec<u8> {
        assert!(!extras.is_empty() && extras.len() <= 0x7F);
        let mut bits = vec![1u8];
        for (off_extra, ml_extra, ll_extra) in extras {
            if off != 0 {
                bits.extend(bits_msb(*off_extra, off as usize));
            }
            if ml > 31 {
                bits.extend(bits_msb(*ml_extra, V06_ML_BITS[ml as usize] as usize));
            }
            if ll > 15 {
                bits.extend(bits_msb(*ll_extra, V06_LL_BITS[ll as usize] as usize));
            }
        }
        let mut section = vec![extras.len() as u8, 0x54, ll, off, ml];
        section.extend_from_slice(&pack_read_bits(&bits));
        section
    }

    fn run_ops(prefix: &[u8], literals: &[u8], ops: &[(usize, usize, usize)]) -> Vec<u8> {
        let mut out = prefix.to_vec();
        let mut literal_position = 0;
        for (literal_length, match_length, offset) in ops {
            out.extend_from_slice(&literals[literal_position..literal_position + literal_length]);
            literal_position += literal_length;
            let start = out.len() - offset;
            for index in start..start + match_length {
                let byte = out[index];
                out.push(byte);
            }
        }
        out.extend_from_slice(&literals[literal_position..]);
        out
    }

    #[test]
    fn decode_sequences_names_a_short_u16_header_and_a_zero_count() {
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        match decode_sequences(
            &[0, 0, 0x54],
            b"lit",
            &mut output,
            &V02_PARAMS,
            &mut context,
            4,
            0,
            0,
        ) {
            Err(Error::Corrupt { reason, .. }) => {
                assert!(reason.contains("shorter than its fixed header"));
            }
            other => panic!("expected the short fixed-header error, got {:?}", other),
        }

        // Exactly five bytes is not too short; the failure comes later, from the bitstream.
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        match decode_sequences(
            &[0, 0, 0x54, 0, 0x80],
            b"lit",
            &mut output,
            &V02_PARAMS,
            &mut context,
            4,
            0,
            0,
        ) {
            Err(Error::Corrupt { reason, .. }) => {
                assert!(!reason.contains("shorter than its fixed header"));
                assert!(reason.contains("not consumed exactly"));
            }
            other => panic!(
                "expected the exact-bitstream error at five bytes, got {:?}",
                other
            ),
        }

        // A one-byte zero count returns after copying the last literal segment.
        let mut output = vec![1, 2];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_sequences(
            &[0],
            b"abc",
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("v0.5 zero sequences");
        assert_eq!(output, [1, 2, b'a', b'b', b'c']);
    }

    #[test]
    fn decode_sequences_names_missing_control_byte_and_offset() {
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_sequences(&[1], b"", &mut output, &V05_PARAMS, &mut context, 4, 7, 100) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert_eq!(offset, 101, "section offset plus one count byte");
                assert!(reason.contains("no control byte"));
            }
            other => panic!("expected a missing control byte error, got {:?}", other),
        }
    }

    #[test]
    fn decode_sequences_reads_both_dumps_length_spellings() {
        // Short form, control bit 0 clear, one dumps byte. The decoder succeeds and returns the
        // remaining literals, so the one-byte length is observable.
        let mut section = vec![1u8, 0x00, 0x01, 0x05];
        section.extend_from_slice(&pack_read_bits(&{
            let mut bits = vec![1u8];
            bits.extend(bits_msb(3, 6));
            bits.extend(bits_msb(4, 5));
            bits.extend(bits_msb(3, 7));
            bits.extend(bits_msb(0, 3));
            bits.extend(bits_msb(0, 5));
            bits.extend(bits_msb(0, 6));
            bits.extend(bits_msb(0, 7));
            bits
        }));
        let mut output = vec![0xAA; 20];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("short dumps form");
        assert_eq!(output, run_ops(&[0xAA; 20], b"abc", &[(3, 7, 8)]));

        // Long form, control bit 0 set: the dumps length is 1 + 256 = 257, so all 257 bytes are
        // consumed as dumps rather than one. A 0x00 control high bit is not a length bit here.
        let mut bits = vec![1u8];
        bits.extend(bits_msb(0, 6));
        bits.extend(bits_msb(4, 5));
        bits.extend(bits_msb(3, 7));
        bits.extend(bits_msb(0, 3));
        bits.extend(bits_msb(0, 5));
        bits.extend(bits_msb(0, 6));
        bits.extend(bits_msb(0, 7));
        let mut section = vec![1u8, 0x01, 0x01];
        section.extend_from_slice(&vec![0u8; 257]);
        section.extend_from_slice(&pack_read_bits(&bits));
        let mut output = vec![0xAA; 20];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("long dumps form");
        assert_eq!(output, run_ops(&[0xAA; 20], b"abc", &[(0, 7, 8)]));
    }

    #[test]
    fn decode_sequences_names_truncated_dumps_at_each_boundary() {
        crate::tests::with_watchdog("truncated sequence dumps", || {
            // Two-byte form, exactly two bytes present: the length itself is readable, so the next
            // failure is the missing bitstream, not a dumps-length overrun.
            let mut output = Vec::new();
            let mut context = LegacyFrameContext::new(&V05_PARAMS);
            match decode_sequences(
                &[1, 0x02, 0x00, 0x00],
                b"",
                &mut output,
                &V05_PARAMS,
                &mut context,
                4,
                0,
                100,
            ) {
                Err(Error::Corrupt { offset, reason, .. }) => {
                    assert_eq!(offset, 104, "section offset plus position after the tables");
                    assert!(reason.contains("no end marker"), "{}", reason);
                }
                other => panic!("expected the missing bitstream error, got {:?}", other),
            }

            // One-byte form, exactly one byte present.
            let mut output = Vec::new();
            let mut context = LegacyFrameContext::new(&V05_PARAMS);
            match decode_sequences(
                &[1, 0x54, 0x00],
                b"",
                &mut output,
                &V05_PARAMS,
                &mut context,
                4,
                0,
                0,
            ) {
                Err(Error::Corrupt { reason, .. }) => {
                    assert!(!reason.contains("dumps length runs past"));
                }
                other => panic!("expected the missing bitstream error, got {:?}", other),
            }

            // Neither form may advertise more dumps bytes than remain.
            let mut output = Vec::new();
            let mut context = LegacyFrameContext::new(&V05_PARAMS);
            match decode_sequences(
                &[1, 0x02, 0x00, 0x05, 1, 2],
                b"",
                &mut output,
                &V05_PARAMS,
                &mut context,
                4,
                0,
                100,
            ) {
                Err(Error::Corrupt { offset, reason, .. }) => {
                    assert!(reason.contains("dumps run past the section"));
                    assert_eq!(offset, 104);
                }
                other => panic!("expected a dumps overrun error, got {:?}", other),
            }

            let mut output = Vec::new();
            let mut context = LegacyFrameContext::new(&V05_PARAMS);
            match decode_sequences(
                &[1, 0x54, 0x02, 0xAA],
                b"",
                &mut output,
                &V05_PARAMS,
                &mut context,
                4,
                0,
                100,
            ) {
                Err(Error::Corrupt { offset, reason, .. }) => {
                    assert!(reason.contains("dumps run past the section"));
                    assert_eq!(offset, 103);
                }
                other => panic!("expected a one-byte dumps overrun, got {:?}", other),
            }
        });
    }

    #[test]
    fn decode_sequences_names_each_dumps_length_error() {
        // Two-byte form with only one of its two bytes present.
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_sequences(
            &[1, 0x02, 0x00],
            b"",
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            100,
        ) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("dumps length runs past"));
                assert_eq!(offset, 102);
            }
            other => panic!("expected a two-byte dumps-length error, got {:?}", other),
        }

        // One-byte form with no byte present.
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_sequences(
            &[1, 0x54],
            b"",
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            200,
        ) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("dumps length runs past"));
                assert_eq!(offset, 202);
            }
            other => panic!("expected a one-byte dumps-length error, got {:?}", other),
        }
    }

    #[test]
    fn decode_sequences_reads_a_two_byte_dumps_length() {
        // The exactly-consumed v0.2 one-sequence stream from the raw helper, behind a
        // big-endian two-byte dumps length of 0x0101 = 257.
        let exact = v02_raw_multi(&[(3, 4, 3, 0, 0, 0, 0)], &[]);
        assert_eq!(exact.len(), 2 + 1 + 1 + 5);
        let mut section = vec![1u8, 0x00, 0x56, 0x01, 0x01];
        section.extend_from_slice(&vec![0xAA; 257]);
        section.extend_from_slice(&exact[4..]);
        let prefix = b"0123456789AB";
        let mut output = prefix.to_vec();
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V02_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("two-byte dumps length");
        assert_eq!(output, run_ops(prefix, b"abc", &[(3, 7, 8)]));
    }

    #[test]
    fn decode_sequences_reads_the_one_byte_dumps_high_bit() {
        // v0.2 raw tables plus control bit 0: the dumps length is 0x0001 | (1 << 8) = 257.
        let exact = v02_raw_multi(&[(3, 4, 3, 0, 0, 0, 0)], &[]);
        let mut section = vec![1u8, 0x00, 0x55, 0x01];
        section.extend_from_slice(&vec![0xAA; 257]);
        section.extend_from_slice(&exact[4..]);
        let prefix = b"0123456789AB";
        let mut output = prefix.to_vec();
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V02_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("one-byte dumps length with its high bit");
        assert_eq!(output, run_ops(prefix, b"abc", &[(3, 7, 8)]));
    }

    #[test]
    fn decode_sequences_v05_raw_tables_execute_a_sequence() {
        let section = v05_raw_multi(&[(3, 4, 3, 5, 0, 0, 0)], &[]);
        let mut output = vec![0xAA; 20];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("v0.5 raw sequence");
        assert_eq!(output, run_ops(&[0xAA; 20], b"abc", &[(3, 7, 13)]));
    }

    #[test]
    fn decode_sequences_v05_extends_literal_and_match_lengths_from_dumps() {
        // LL 63 is the v0.5 maximum; one dumps byte of 5 extends it to 68.
        let literals = vec![0x42; 68];
        let section = v05_raw_multi(&[(63, 4, 3, 0, 0, 0, 0)], &[5]);
        let mut output = vec![0xAA; 20];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_sequences(
            &section,
            &literals,
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("literal-length extension");
        assert_eq!(output, run_ops(&[0xAA; 20], &literals, &[(68, 7, 8)]));

        // ML 127 is the v0.5 maximum; one dumps byte of 4 extends it to 127 + 4 + MINMATCH.
        let section = v05_raw_multi(&[(0, 4, 127, 0, 0, 0, 0)], &[4]);
        let mut output = vec![0xAA; 20];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_sequences(
            &section,
            b"",
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("match-length extension");
        assert_eq!(output, run_ops(&[0xAA; 20], b"", &[(0, 127 + 4 + 4, 8)]));
    }

    #[test]
    fn decode_sequences_v05_repeat_state_uses_code_and_literal_predicates() {
        let prefix = literal_sample(32, 256);
        let literals = b"XYZ";
        // Explicit offsets 8 and 16, then two repeat codes with no literals. The repeat offset
        // after the second explicit sequence must be 8, not the initial 1 nor the old 16.
        let section = v05_raw_multi(
            &[
                (1, 4, 3, 5, 1, 5, 3),
                (1, 5, 3, 0, 1, 0, 3),
                (1, 0, 3, 0, 0, 0, 3),
                (0, 0, 3, 0, 0, 0, 3),
                (0, 0, 3, 0, 0, 0, 3),
            ],
            &[],
        );
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_sequences(
            &section,
            literals,
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("repeat-offset predicates");
        assert_eq!(
            output,
            run_ops(
                &prefix,
                literals,
                &[(1, 7, 13), (1, 7, 16), (1, 7, 16), (0, 7, 13), (0, 7, 16),]
            )
        );
    }

    #[test]
    fn decode_sequences_v04_prev_offset_rules_are_observable() {
        let prefix = literal_sample(32, 256);
        let literals = b"XYZ";
        let section = v02_raw_multi(
            &[
                (1, 4, 3, 5, 1, 5, 3),
                (1, 5, 3, 0, 1, 0, 3),
                (1, 0, 3, 0, 0, 0, 3),
                (0, 0, 3, 0, 0, 0, 3),
                (0, 0, 3, 0, 0, 0, 3),
            ],
            &[],
        );
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V04_PARAMS);
        let result = decode_sequences(
            &section,
            literals,
            &mut output,
            &V04_PARAMS,
            &mut context,
            4,
            0,
            0,
        );
        // v0.4 requires an exactly consumed bitstream; the output is complete either way.
        let _ = result;
        assert_eq!(
            output,
            run_ops(
                &prefix,
                literals,
                &[(1, 7, 13), (1, 7, 16), (1, 7, 16), (0, 7, 13), (0, 7, 16),]
            )
        );
    }

    #[test]
    fn decode_sequences_v02_accepts_an_exactly_consumed_bitstream() {
        // 40 bits: marker, three initial states, LL update, Off update, three offset bits, ML
        // update. The explicit offset 8 has prefix 8 and three zero extra bits.
        let section = v02_raw_multi(&[(3, 4, 3, 0, 0, 0, 0)], &[]);
        assert_eq!(section.len(), 2 + 1 + 1 + 5);
        let prefix = b"0123456789AB";
        let mut output = prefix.to_vec();
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V02_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("the v0.2 stream is consumed exactly");
        assert_eq!(output, run_ops(prefix, b"abc", &[(3, 7, 8)]));
    }

    #[test]
    fn decode_sequences_v02_rejects_a_zero_offset_and_exactness() {
        // LL 1 with offset code 0 repeats `initial_sequence_offset`, which is zero in v0.2.
        let section = v02_raw_multi(&[(1, 0, 3, 0, 0, 0, 0)], &[]);
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        match decode_sequences(
            &section,
            b"a",
            &mut output,
            &V02_PARAMS,
            &mut context,
            4,
            0,
            0,
        ) {
            Err(Error::Corrupt { reason, .. }) => {
                assert!(reason.contains("offset is zero"));
            }
            other => panic!("expected the v0.2 zero-offset error, got {:?}", other),
        }

        // A non-zero-offset v0.2 stream with an extra leading byte is no longer exact.
        let mut section = v02_raw_multi(&[(3, 4, 3, 0, 0, 0, 0)], &[]);
        section.insert(4, 0x00);
        let mut output = b"0123456789AB".to_vec();
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        match decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V02_PARAMS,
            &mut context,
            4,
            0,
            0,
        ) {
            Err(Error::Corrupt { reason, .. }) => {
                assert!(reason.contains("not consumed exactly"));
            }
            other => panic!("expected the exact-bitstream error, got {:?}", other),
        }

        // The same padding is legal in v0.5, which stops on its sequence count.
        let section = v05_raw_multi(&[(3, 4, 3, 0, 0, 0, 0)], &[]);
        let mut padded = section.clone();
        padded.insert(4, 0x00);
        let mut output = b"0123456789AB".to_vec();
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_sequences(
            &padded,
            b"abc",
            &mut output,
            &V05_PARAMS,
            &mut context,
            4,
            0,
            0,
        )
        .expect("v0.5 tolerates trailing padding");
    }

    #[test]
    fn decode_sequences_rle_tables_drive_the_control_byte_fields() {
        // All three table selectors are 1 (RLE), so every bit of the control byte matters.
        let section = triple_rle_section(3, 0, 3, &[(0, 0, 0)]);
        let prefix = [0xAA; 10];
        let mut output = prefix.to_vec();
        let mut context = LegacyFrameContext::new(&V06_PARAMS);
        decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V06_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("three RLE tables");
        assert_eq!(output, run_ops(&prefix, b"abc", &[(3, 6, 1)]));
    }

    #[test]
    fn decode_sequences_triple_path_reads_large_codes_and_extras() {
        // Offset code 5 has base 31; three extra bits make 34, then the v0.6 step subtracts 2.
        // LL 16 adds one extra bit (17 literals), ML 32 adds one (36 bytes).
        let section = triple_rle_section(16, 5, 32, &[(3, 1, 1)]);
        let prefix: Vec<u8> = (0..40u8).collect();
        let literals: Vec<u8> = (100..117).collect();
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            &literals,
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("large triple codes");
        assert_eq!(output, run_ops(&prefix, &literals, &[(17, 36, 32)]));
    }

    #[test]
    fn decode_sequences_triple_repeat_offsets_cover_each_selector() {
        // LL 0, offset 0: `1 - offset` selects repeat offset 1 (4 in v0.7).
        let section = triple_rle_section(0, 0, 3, &[(0, 0, 0)]);
        let prefix: Vec<u8> = (0..24u8)
            .map(|index| index.wrapping_mul(7).wrapping_add(3))
            .collect();
        let mut output = prefix.to_vec();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            b"",
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("literal-code repeat selector");
        assert_eq!(output, run_ops(&prefix, b"", &[(0, 6, 4)]));

        // LL 1, offset 0: no `1 - offset` adjustment, so repeat offset 0 (1).
        let section = triple_rle_section(1, 0, 3, &[(0, 0, 0)]);
        let prefix: Vec<u8> = (0..24u8)
            .map(|index| index.wrapping_mul(11).wrapping_add(5))
            .collect();
        let mut output = prefix.to_vec();
        let literals = b"Z";
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            literals,
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("offset-zero repeat selector");
        assert_eq!(output, run_ops(&prefix, literals, &[(1, 6, 1)]));

        // LL 0, offset code 1 with a zero extra bit: offset 1 becomes `1 - 1 = 0`, repeat 0.
        let section = triple_rle_section(0, 1, 3, &[(0, 0, 0)]);
        let prefix: Vec<u8> = (0..24u8)
            .map(|index| index.wrapping_mul(13).wrapping_add(7))
            .collect();
        let mut output = prefix.to_vec();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            b"",
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("one-minus-offset selector");
        assert_eq!(output, run_ops(&prefix, b"", &[(0, 6, 1)]));

        // LL 0, offset code 1 with one extra bit: offset 2, repeat offset 2 (8).
        let section = triple_rle_section(0, 1, 3, &[(1, 0, 0)]);
        let prefix: Vec<u8> = (0..24u8)
            .map(|index| index.wrapping_mul(17).wrapping_add(9))
            .collect();
        let mut output = prefix.to_vec();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            b"",
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("third repeat selector");
        assert_eq!(output, run_ops(&prefix, b"", &[(0, 6, 8)]));
    }

    #[test]
    fn decode_sequences_triple_repeat_shuffle_and_zero_selector() {
        // Two sequences with LL 1. The first selects repeat offset 2 (8) with offset 2; the
        // second selects repeat offset 2 again, which the shuffle must have moved to 4.
        let section = triple_rle_section(1, 1, 3, &[(1, 0, 0), (1, 0, 0)]);
        let prefix: Vec<u8> = (0..32u8)
            .map(|index| index.wrapping_mul(19).wrapping_add(11))
            .collect();
        let literals = b"AB";
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            literals,
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("repeat shuffle");
        assert_eq!(output, run_ops(&prefix, literals, &[(1, 6, 8), (1, 6, 4)]));
        assert_eq!(context.repeat_offsets, [4, 8, 1]);

        // Offset code 0 is `offset == 0`: it keeps the repeat array and selects rep[0].
        let section = triple_rle_section(1, 0, 3, &[(0, 0, 0)]);
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            b"A",
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("zero offset selector");
        assert_eq!(output, run_ops(&prefix, b"A", &[(1, 6, 1)]));
        assert_eq!(context.repeat_offsets, [1, 4, 8]);

        // Offset 2 whose shuffle moves rep[2] to the front: [8, 1, 4]. Keeping the old
        // rep[2] would leave [8, 1, 8] instead.
        let section = triple_rle_section(1, 1, 3, &[(1, 0, 0)]);
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            b"A",
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("third repeat selector");
        assert_eq!(output, run_ops(&prefix, b"A", &[(1, 6, 8)]));
        assert_eq!(context.repeat_offsets, [8, 1, 4]);

        // LL 0 and offset 1: `1 - offset` makes it a repeat of rep[0] and changes nothing.
        let section = triple_rle_section(0, 1, 3, &[(0, 0, 0)]);
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            b"",
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("one-minus-offset selector");
        assert_eq!(output, run_ops(&prefix, b"", &[(0, 6, 1)]));
        assert_eq!(context.repeat_offsets, [1, 4, 8]);
    }

    #[test]
    fn decode_sequences_triple_handles_the_three_offset_regions() {
        // Offset 3 is not below 3: subtract two and select offset 1.
        let section = triple_rle_section(1, 2, 3, &[(0, 0, 0)]);
        let prefix: Vec<u8> = (0..16u8).collect();
        let literals = b"Q";
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V06_PARAMS);
        decode_sequences(
            &section,
            literals,
            &mut output,
            &V06_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("offset three");
        assert_eq!(output, run_ops(&prefix, literals, &[(1, 6, 1)]));

        // Offset 7 (code 3, zero extra bits) subtracts two to 5.
        let section = triple_rle_section(1, 3, 3, &[(0, 0, 0)]);
        let prefix: Vec<u8> = (0..24u8).collect();
        let literals = b"R";
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V06_PARAMS);
        decode_sequences(
            &section,
            literals,
            &mut output,
            &V06_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("offset seven");
        assert_eq!(output, run_ops(&prefix, literals, &[(1, 6, 5)]));
    }

    #[test]
    fn decode_sequences_triple_repeat_offsets_persist_only_in_the_frame_context() {
        // First call sets v0.7's rep[0] to 29 with an explicit offset.
        let section = triple_rle_section(1, 5, 3, &[(0, 0, 0)]);
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        let mut first = vec![0xAA; 40];
        decode_sequences(
            &section,
            b"Z",
            &mut first,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("explicit offset");
        assert_eq!(context.repeat_offsets[0], 29);

        // A repeat code in the next call must reuse 29.
        let repeat = triple_rle_section(1, 0, 3, &[(0, 0, 0)]);
        let mut second = vec![0xBB; 40];
        decode_sequences(
            &repeat,
            b"Q",
            &mut second,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("persistent repeat");
        assert_eq!(second, run_ops(&[0xBB; 40], b"Q", &[(1, 6, 29)]));

        // v0.6 resets its three offsets for every block.
        let section = triple_rle_section(1, 5, 3, &[(0, 0, 0)]);
        let mut context = LegacyFrameContext::new(&V06_PARAMS);
        let mut first = vec![0xAA; 40];
        decode_sequences(
            &section,
            b"Z",
            &mut first,
            &V06_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("v0.6 explicit offset");
        assert_eq!(context.repeat_offsets, [1, 1, 1]);
        let repeat = triple_rle_section(1, 0, 3, &[(0, 0, 0)]);
        let mut second = vec![0xBB; 40];
        decode_sequences(
            &repeat,
            b"Q",
            &mut second,
            &V06_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("v0.6 repeat");
        assert_eq!(second, run_ops(&[0xBB; 40], b"Q", &[(1, 6, 1)]));
    }

    #[test]
    fn decode_sequences_sets_fse_entropy_only_for_a_frame_context_block() {
        let section = triple_rle_section(3, 0, 3, &[(0, 0, 0)]);
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        let mut output = vec![0xAA; 10];
        decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("v0.7 sequence");
        assert!(context.fse_entropy);

        let mut context = LegacyFrameContext::new(&V06_PARAMS);
        let mut output = vec![0xAA; 10];
        decode_sequences(
            &section,
            b"abc",
            &mut output,
            &V06_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("v0.6 sequence");
        assert!(!context.fse_entropy);
    }

    #[test]
    fn execute_sequence_covers_literal_and_offset_boundaries() {
        // Exactly the remaining literals is legal.
        let mut output = b"0123".to_vec();
        let mut literal_position = 2;
        execute_sequence(
            &mut output,
            b"ABCDE",
            &mut literal_position,
            3,
            2,
            2,
            &V05_PARAMS,
            0,
            0,
        )
        .expect("literal length at the limit");
        assert_eq!(output, b"0123CDEDE");
        assert_eq!(literal_position, 5);

        // One more than the remaining literals is named.
        let mut output = b"0123".to_vec();
        let mut literal_position = 2;
        match execute_sequence(
            &mut output,
            b"ABCDE",
            &mut literal_position,
            4,
            2,
            2,
            &V05_PARAMS,
            0,
            0,
        ) {
            Err(Error::Corrupt { reason, .. }) => assert!(reason.contains("literal length")),
            other => panic!("expected a literal-length error, got {:?}", other),
        }

        // An offset exactly equal to output length plus the literals is legal.
        let mut output = b"0123".to_vec();
        let mut literal_position = 0;
        execute_sequence(
            &mut output,
            b"ab",
            &mut literal_position,
            2,
            3,
            6,
            &V05_PARAMS,
            0,
            0,
        )
        .expect("offset at the limit");
        assert_eq!(output, b"0123ab012");

        // One more is named, including when a multiplication would make the guard pass.
        let mut output = b"01".to_vec();
        let mut literal_position = 0;
        match execute_sequence(
            &mut output,
            b"abcde",
            &mut literal_position,
            5,
            3,
            10,
            &V05_PARAMS,
            0,
            0,
        ) {
            Err(Error::Corrupt { reason, .. }) => assert!(reason.contains("match offset")),
            other => panic!("expected a match-offset error, got {:?}", other),
        }

        // Offset zero appends deterministic zeroes and advances the literal position.
        let mut output = b"abcd".to_vec();
        let mut literal_position = 0;
        execute_sequence(
            &mut output,
            b"",
            &mut literal_position,
            0,
            3,
            0,
            &V03_PARAMS,
            0,
            0,
        )
        .expect("offset zero");
        assert_eq!(output, b"abcd\0\0\0");
        assert_eq!(literal_position, 0);

        // Non-zero offset copies an asymmetric slice, so both the start and the length matter.
        let mut output = b"0123456789".to_vec();
        let mut literal_position = 2;
        execute_sequence(
            &mut output,
            b"ABCDEFGH",
            &mut literal_position,
            3,
            4,
            2,
            &V05_PARAMS,
            0,
            0,
        )
        .expect("asymmetric copy");
        assert_eq!(output, b"0123456789CDEDEDE");
        assert_eq!(literal_position, 5);

        // Exactly MINMATCH is accepted by the v0.4 floor.
        let mut output = b"abcd".to_vec();
        let mut literal_position = 0;
        execute_sequence(
            &mut output,
            b"",
            &mut literal_position,
            0,
            MIN_MATCH,
            1,
            &V04_PARAMS,
            0,
            0,
        )
        .expect("match length at MINMATCH");
    }

    #[test]
    fn skip_end_marker_accepts_eight_zeroes_but_not_nine() {
        // The first read bit is the marker; eight zeroes then a one is the last legal stream.
        let stream = pack_read_bits(&[0, 0, 0, 0, 0, 0, 0, 0, 1]);
        let mut bits = BitReaderReversed::new(&stream);
        skip_end_marker(&mut bits, 0, 0).expect("eight padding bits");

        let stream = pack_read_bits(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        let mut bits = BitReaderReversed::new(&stream);
        match skip_end_marker(&mut bits, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => assert!(reason.contains("no end marker")),
            other => panic!("expected a missing end marker, got {:?}", other),
        }
    }

    #[test]
    fn decode_nb_sequences_names_a_missing_second_byte() {
        match decode_nb_sequences(&[0xFE], NbSeqSchema::OneByte, 0, 0) {
            Err(Error::Corrupt { reason, .. }) => {
                assert!(reason.contains("missing its second byte"));
            }
            other => panic!("expected a missing second count byte, got {:?}", other),
        }
        assert_eq!(
            decode_nb_sequences(&[0xFE, 0x01], NbSeqSchema::OneByte, 0, 0).unwrap(),
            (((0xFEusize - 0x80) << 8) | 1, 2)
        );
    }

    #[test]
    fn read_symbol_table_rejects_empty_oversized_and_too_many_symbols() {
        use crate::decoding::errors::FSETableError;
        // An empty FSE description has no accuracy log to read.
        let mut position = 0;
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match read_symbol_table(
            &[],
            &mut position,
            3,
            &V05_PARAMS,
            0,
            63,
            10,
            6,
            &mut context,
            0,
            0,
        ) {
            Err(Error::FseTable(_)) => {}
            other => panic!("expected an FSE error for empty input, got {:?}", other),
        }

        // acc_log 7 is above a max_log of 6.
        let description = fse_description(7, &[0, 0, -1, 3, 2, 2, 120]);
        let mut position = 0;
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match read_symbol_table(
            &description,
            &mut position,
            3,
            &V05_PARAMS,
            0,
            63,
            6,
            6,
            &mut context,
            0,
            0,
        ) {
            Err(Error::FseTable(FSETableError::AccLogTooBig { got, max })) => {
                assert_eq!(got, 7);
                assert_eq!(max, 6);
            }
            other => panic!("expected AccLogTooBig, got {:?}", other),
        }

        // The same distribution does not fit a table whose maximum symbol is 4.
        let description = fse_description(6, &[0, 0, -1, 3, 2, 2, 56]);
        let mut position = 0;
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match read_symbol_table(
            &description,
            &mut position,
            3,
            &V05_PARAMS,
            0,
            4,
            10,
            6,
            &mut context,
            0,
            0,
        ) {
            Err(Error::FseTable(FSETableError::TooManySymbols { got })) => assert!(got > 5),
            other => panic!("expected TooManySymbols, got {:?}", other),
        }
    }

    #[test]
    fn huffman_four_stream_jump_table_covers_both_boundaries() {
        let data = literal_sample(8192, 64);
        let payload = huffman_payload(&data, true);
        let mut table = HuffmanTable::new();
        let header_len = read_huffman_table(&mut table, &payload, 0, 0)
            .expect("the payload starts with a valid legacy table");
        let header = &payload[..header_len];

        let run = |streams: &[u8], section_offset: u64| {
            let mut source = header.to_vec();
            source.extend_from_slice(streams);
            let mut context = LegacyFrameContext::new(&V04_PARAMS);
            huffman_literals(
                &source,
                10_000,
                &V04_PARAMS,
                HuffmanTableSource::Fresh,
                false,
                &mut context,
                0,
                section_offset,
            )
        };

        // Nine stream bytes are one short of the jump table plus four one-byte streams.
        match run(&[1, 0, 1, 0, 1, 0, 0x80, 0x80, 0x80], 100) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("shorter than its four-stream jump table"));
                assert_eq!(offset, 100 + header_len as u64);
            }
            other => panic!("expected the short jump-table error, got {:?}", other),
        }

        // Exactly ten stream bytes: the third length makes the fourth stream empty, which is the
        // next named error, not a jump-table failure.
        match run(&[1, 0, 1, 0, 2, 0, 0x80, 0x80, 0x80, 0x80], 200) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("empty Huffman stream"), "{}", reason);
                assert_eq!(offset, 200 + header_len as u64);
            }
            other => panic!("expected an empty fourth stream, got {:?}", other),
        }

        // The jump table itself may run past the payload.
        match run(&[2, 0, 2, 0, 2, 0, 0x80, 0x80, 0x80, 0x80], 300) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("runs past the literals payload"));
                assert_eq!(offset, 300 + header_len as u64);
            }
            other => panic!("expected a jump-table overrun, got {:?}", other),
        }
    }

    #[test]
    fn read_exact_retries_interrupted_and_names_a_real_io_error() {
        struct InterruptThenData {
            data: Vec<u8>,
            position: usize,
            interrupted: bool,
        }
        impl Read for InterruptThenData {
            fn read(&mut self, buf: &mut [u8]) -> Result<usize, crate::io::Error> {
                if self.interrupted {
                    self.interrupted = false;
                    return Err(crate::io::Error::from(ErrorKind::Interrupted));
                }
                let count = (self.data.len() - self.position).min(buf.len());
                buf[..count].copy_from_slice(&self.data[self.position..self.position + count]);
                self.position += count;
                Ok(count)
            }
        }

        let mut reader = InterruptThenData {
            data: b"ABCD".to_vec(),
            position: 0,
            interrupted: true,
        };
        let mut buffer = [0u8; 4];
        read_exact(&mut reader, &mut buffer, Section::BlockBody, 2, 17)
            .expect("an interrupted read is retried");
        assert_eq!(buffer, *b"ABCD");

        // An Interrupted followed by a different I/O error must surface that error, not treat
        // every error as retryable and then consume the trailing bytes as success.
        struct InterruptThenOtherThenData {
            first: bool,
            second: bool,
        }
        impl Read for InterruptThenOtherThenData {
            fn read(&mut self, buf: &mut [u8]) -> Result<usize, crate::io::Error> {
                if self.first {
                    self.first = false;
                    return Err(crate::io::Error::from(ErrorKind::Interrupted));
                }
                if self.second {
                    self.second = false;
                    return Err(crate::io::Error::from(ErrorKind::Other));
                }
                buf.fill(b'Z');
                Ok(buf.len())
            }
        }
        let mut reader = InterruptThenOtherThenData {
            first: true,
            second: true,
        };
        let mut buffer = [0u8; 4];
        match read_exact(&mut reader, &mut buffer, Section::BlockBody, 2, 17) {
            Err(Error::Read {
                section,
                block_index,
                source,
            }) => {
                assert_eq!(section, Section::BlockBody);
                assert_eq!(block_index, 2);
                assert_eq!(source.kind(), ErrorKind::Other);
            }
            other => panic!("expected a named read error after EINTR, got {:?}", other),
        }

        // A real error followed by EOF is still that error, and under a guard that retries every
        // error it finishes instead of hanging.
        struct FailingOnce {
            failed: bool,
        }
        impl Read for FailingOnce {
            fn read(&mut self, _buf: &mut [u8]) -> Result<usize, crate::io::Error> {
                if !self.failed {
                    self.failed = true;
                    return Err(crate::io::Error::from(ErrorKind::Other));
                }
                Ok(0)
            }
        }
        let mut reader = FailingOnce { failed: false };
        let mut buffer = [0u8; 4];
        match read_exact(&mut reader, &mut buffer, Section::BlockBody, 2, 17) {
            Err(Error::Read {
                section,
                block_index,
                source,
            }) => {
                assert_eq!(section, Section::BlockBody);
                assert_eq!(block_index, 2);
                assert_eq!(source.kind(), ErrorKind::Other);
            }
            other => panic!("expected a named read error, got {:?}", other),
        }
    }

    #[test]
    fn decode_compressed_block_minimum_is_inclusive() {
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        match decode_compressed_block(
            &[0u8; 10],
            &mut output,
            &V02_PARAMS,
            &mut context,
            4,
            0,
            100,
        ) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("shorter than this legacy version's minimum"));
                assert_eq!(offset, 100);
            }
            other => panic!("expected the minimum-size error, got {:?}", other),
        }

        // Exactly eleven bytes passes the minimum check for v0.2 and fails later.
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V02_PARAMS);
        match decode_compressed_block(
            &[0u8; 11],
            &mut output,
            &V02_PARAMS,
            &mut context,
            4,
            0,
            100,
        ) {
            Err(Error::Corrupt { reason, .. }) => {
                assert!(!reason.contains("shorter than this legacy version's minimum"));
            }
            other => panic!("expected a later literals error, got {:?}", other),
        }
    }

    #[test]
    fn decode_compressed_block_names_the_sequence_offset_after_literals() {
        // Three-byte v0.5 raw literals header, three literal bytes, then a sequence count with
        // no control byte. The sequence section starts at body_offset + 3.
        let (header, decoded_size) = v05_raw_rle_header(3, 3, 2);
        assert_eq!(decoded_size, 3);
        let mut body = header;
        body.extend_from_slice(b"abc");
        body.push(1);
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match decode_compressed_block(&body, &mut output, &V05_PARAMS, &mut context, 4, 0, 7) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert!(reason.contains("no control byte"));
                assert_eq!(offset, 7 + 6 + 1);
            }
            other => panic!("expected a missing control byte, got {:?}", other),
        }
    }

    #[test]
    fn decode_compressed_block_output_limit_is_inclusive_and_relative_to_start() {
        // Exactly the legacy block limit of RLE literals and no sequences is accepted.
        let (header, decoded_size) = v05_raw_rle_header(LEGACY_BLOCK_SIZE, 3, 3);
        assert_eq!(decoded_size, LEGACY_BLOCK_SIZE);
        let mut body = header;
        body.push(0x7A);
        body.push(0);
        let mut output = Vec::new();
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_compressed_block(&body, &mut output, &V05_PARAMS, &mut context, 4, 0, 0)
            .expect("a block at the output limit");
        assert_eq!(output.len(), LEGACY_BLOCK_SIZE);
        assert!(output.iter().all(|byte| *byte == 0x7A));

        // One byte after a prefix of the limit: the comparison is the block's own growth, not
        // the absolute output length.
        let (header, decoded_size) = v05_raw_rle_header(1, 0, 3);
        assert_eq!(decoded_size, 1);
        let mut body = header;
        body.push(0x7B);
        body.push(0);
        let mut output = vec![0x11; LEGACY_BLOCK_SIZE];
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        decode_compressed_block(&body, &mut output, &V05_PARAMS, &mut context, 4, 0, 0)
            .expect("one byte after a full prefix");
        assert_eq!(output.len(), LEGACY_BLOCK_SIZE + 1);
        assert_eq!(output[LEGACY_BLOCK_SIZE], 0x7B);
    }

    #[test]
    fn decode_frame_min_match_bit_selects_three_or_four_without_content_size() {
        use alloc::boxed::Box;
        // No shipped version sets `min_match_from_descriptor`, so build a v0.6-shaped row whose
        // descriptor bit 4 is live and compare the exact outputs of a one-sequence block.
        let params: &'static LegacyFormatParams = Box::leak(Box::new({
            let mut params = V06_PARAMS;
            params.min_match = 3;
            params.frame_header = FrameHeaderSchema::WindowNibble {
                window_log_absolute_min: 12,
                reserved_mask: 0x20,
                content_size: ContentSizeSchema::V06,
                min_match_from_descriptor: true,
            };
            params
        }));

        fn frame(descriptor: u8) -> Vec<u8> {
            let (literal_header, _) = v05_raw_rle_header(3, 0, 2);
            let mut block = literal_header;
            block.extend_from_slice(b"ABC");
            block.extend_from_slice(&triple_rle_section(3, 1, 0, &[(0, 0, 0)]));
            let len = block.len();
            let mut body = vec![descriptor];
            body.extend_from_slice(&[(len >> 16) as u8, (len >> 8) as u8, len as u8]);
            body.extend_from_slice(&block);
            body.extend_from_slice(&[0xC0, 0x00, 0x00]);
            framed(FrameFormat::V06, &body)
        }

        let clear = frame(0x00);
        let decoded_clear = decode_frame(
            [clear[0], clear[1], clear[2], clear[3]],
            &clear[4..],
            FrameFormat::V06,
            params,
        )
        .expect("descriptor without bit 4");
        assert_eq!(decoded_clear.window_log, Some(12));
        assert_eq!(decoded_clear.output, b"ABCCCC");

        let set = frame(0x10);
        let decoded_set = decode_frame(
            [set[0], set[1], set[2], set[3]],
            &set[4..],
            FrameFormat::V06,
            params,
        )
        .expect("descriptor with bit 4");
        assert_eq!(decoded_set.window_log, Some(12));
        assert_eq!(decoded_set.output, b"ABCCCCC");
    }

    #[test]
    fn read_content_size_one_byte_is_the_unbiased_byte() {
        for (byte, expected) in [(0u8, 0u64), (0x7F, 0x7F), (0xFF, 0xFF)] {
            let bytes = [byte];
            let mut source: &[u8] = &bytes;
            let mut read = 0;
            assert_eq!(
                read_content_size(&mut source, 0x40, ContentSizeSchema::V06, &mut read).unwrap(),
                Some(expected)
            );
            assert_eq!(read, 1);
        }

        // The two-byte form alone adds the 256 bias; zero bytes there decode to 256, not zero.
        let bytes = [0x00, 0x00];
        let mut source: &[u8] = &bytes;
        let mut read = 0;
        assert_eq!(
            read_content_size(&mut source, 0x80, ContentSizeSchema::V06, &mut read).unwrap(),
            Some(256)
        );
        assert_eq!(read, 2);
    }

    #[test]
    fn decode_repeated_literals_largest_ten_bit_size_passes_the_size_check() {
        // The 2-2-10-10 header holds ten literal-size bits (max 1023), so the 128 KiB check
        // is unreachable from this header; the largest representable value must still pass it
        // and fail only on the absent stream.
        let body = [0x1F, 0xFC, 0x00];
        assert_eq!(
            (((body[0] & 15) as usize) << 6) + (body[1] >> 2) as usize,
            1023
        );
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        context.lit_entropy = true;
        match decode_repeated_literals(&body, &V07_PARAMS, &mut context, 0, 7) {
            Err(Error::Corrupt { offset, reason, .. }) => {
                assert_eq!(offset, 10, "body offset plus the three-byte header");
                assert!(reason.contains("empty single-stream"), "{}", reason);
            }
            other => panic!("expected the empty stream error, got {:?}", other),
        }
    }

    #[test]
    fn v06_ff_escape_reads_a_full_little_endian_u16() {
        for extra in [0u16, 0x0100, 0x1234, 0xFFFF] {
            let bytes = [0xFF, (extra & 0xFF) as u8, (extra >> 8) as u8, 0xAA, 0xBB];
            assert_eq!(
                decode_nb_sequences(&bytes, NbSeqSchema::EscapedMarker, 0, 0).unwrap(),
                (LONG_NBSEQ + extra as usize, 3)
            );
        }

        // The ordinary two-byte form has both bytes nonzero and no LONGNBSEQ bias.
        assert_eq!(
            decode_nb_sequences(&[0x81, 0x7F], NbSeqSchema::EscapedMarker, 0, 0).unwrap(),
            (0x017F, 2)
        );
        assert_eq!(
            decode_nb_sequences(&[0xFE, 0xFF], NbSeqSchema::OneByte, 0, 0).unwrap(),
            (0x7EFF, 2)
        );
    }

    #[test]
    fn decode_sequences_checks_two_byte_dumps_length_at_the_exact_end() {
        crate::tests::with_watchdog("two-byte dumps at section end", || {
            // v0.2 count is two bytes and the control byte has bit 1 set, so the
            // two-byte dumps length starts at position 3. With a five-byte section
            // position + 2 == len is legal; `position * 2` would wrongly reject it.
            let mut output = Vec::new();
            let mut context = LegacyFrameContext::new(&V02_PARAMS);
            match decode_sequences(
                &[1, 0, 0x56, 0x00, 0x00],
                b"",
                &mut output,
                &V02_PARAMS,
                &mut context,
                4,
                0,
                100,
            ) {
                Err(Error::Corrupt { offset, reason, .. }) => {
                    assert!(
                        !reason.contains("dumps length runs past"),
                        "the two-byte length fit exactly: {}",
                        reason
                    );
                    assert_eq!(offset, 105, "section offset plus the five-byte header");
                    assert!(reason.contains("no end marker"), "{}", reason);
                }
                other => panic!("expected the missing bitstream error, got {:?}", other),
            }
        });
    }

    #[test]
    fn decode_sequences_triple_threshold_codes_use_the_exact_bit_widths() {
        // ML code 31 and LL code 15 are the last base-only symbols; the first extra bit
        // belongs to ML 32 and LL 16.
        let prefix: Vec<u8> = (0..40u8).collect();

        let literals: Vec<u8> = (100..115).collect();
        let section = triple_rle_section(15, 0, 31, &[(0, 0, 0)]);
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            &literals,
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("base-only threshold codes");
        assert_eq!(output, run_ops(&prefix, &literals, &[(15, 31 + 3, 1)]));

        let literals: Vec<u8> = (100..117).collect();
        let section = triple_rle_section(16, 0, 32, &[(0, 1, 1)]);
        let mut output = prefix.clone();
        let mut context = LegacyFrameContext::new(&V07_PARAMS);
        decode_sequences(
            &section,
            &literals,
            &mut output,
            &V07_PARAMS,
            &mut context,
            3,
            0,
            0,
        )
        .expect("first extra-bit threshold codes");
        assert_eq!(output, run_ops(&prefix, &literals, &[(17, 36, 1)]));
    }

    #[test]
    fn extend_length_nonzero_high_bytes_use_every_shift() {
        // All three little-endian bytes are nonzero, including the bits above 0xFFFF.
        let mut position = 0;
        assert_eq!(
            extend_length(
                0,
                &[255, 0xAB, 0xCD, 0x01, 0xEE],
                &mut position,
                LengthExtension::LittleEndian24,
                0,
                0,
            )
            .unwrap(),
            0x01CDAB
        );
        assert_eq!(position, 4);

        // The shifted u16 spelling uses both bytes and the optional third byte.
        let mut position = 0;
        assert_eq!(
            extend_length(
                0,
                &[255, 0xAB, 0xCD, 0x01, 0xEE],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0,
            )
            .unwrap(),
            0x01CDAB >> 1
        );
        assert_eq!(position, 4);

        // A low byte that sets every bit and an odd high byte in the two-byte form.
        let mut position = 0;
        assert_eq!(
            extend_length(
                0,
                &[255, 0xFF, 0x01, 0x00],
                &mut position,
                LengthExtension::ShiftedU16,
                0,
                0,
            )
            .unwrap(),
            0x01FF >> 1
        );
        assert_eq!(position, 3, "the optional third byte is read and backed up");
    }

    #[test]
    fn read_symbol_table_empty_fse_description_is_an_fse_error_at_nonzero_position() {
        // An empty tail reaches `FSETable::build_decoder`, which reports the missing accuracy
        // log as an FSE error before the zero-bytes-read branch can run, even when both the
        // section offset and the read position are nonzero.
        let mut position = 4;
        let mut context = LegacyFrameContext::new(&V05_PARAMS);
        match read_symbol_table(
            &[0xAA, 0xBB, 0xCC, 0xDD],
            &mut position,
            3,
            &V05_PARAMS,
            0,
            63,
            10,
            6,
            &mut context,
            0,
            100,
        ) {
            Err(Error::FseTable(_)) => {}
            other => panic!("expected an FSE table error, got {:?}", other),
        }
        assert_eq!(position, 4);
    }

    #[test]
    fn skip_end_marker_missing_marker_fails_instead_of_spinning() {
        crate::tests::with_watchdog("skip_end_marker missing marker", || {
            // Two zero bits before a one is ordinary padding, but a stream with only zeroes
            // has no end marker and must stop after more than eight skipped bits.
            let stream = pack_read_bits(&[0, 0, 1]);
            let mut bits = BitReaderReversed::new(&stream);
            skip_end_marker(&mut bits, 0, 0).expect("two zero padding bits");

            let stream = pack_read_bits(&[0; 16]);
            let mut bits = BitReaderReversed::new(&stream);
            match skip_end_marker(&mut bits, 0, 0) {
                Err(Error::Corrupt { reason, .. }) => {
                    assert!(reason.contains("no end marker"), "{}", reason);
                }
                other => panic!("expected a missing end marker, got {:?}", other),
            }
        });
    }
}
