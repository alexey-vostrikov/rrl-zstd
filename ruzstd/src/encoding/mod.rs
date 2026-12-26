//! Structures and utilities used for compressing/encoding data into the Zstd format.

pub(crate) mod block_header;
pub(crate) mod blocks;
pub(crate) mod frame_header;
/// The gzip container the reference writes for `--format=gzip`, and the checksum it carries.
/// Behind `zlib` because it is only reachable through that format.
#[cfg(feature = "zlib")]
pub mod gzip;
#[cfg(feature = "lz4")]
pub mod lz4;
/// `--format=xz` and `--format=lzma`: no codec here, and the feature says so by refusing to build
/// rather than by compiling dead. See the module's own comment for why that is the honest form.
#[cfg(feature = "lzma")]
pub mod lzma;

/// zlib's deflate, copied into this crate; behind `zlib` for the same reason as [`gzip`].
#[cfg(feature = "zlib")]
pub mod deflate;
pub(crate) mod ldm;
#[cfg(feature = "instrumentation")]
pub use ldm::print_block_sequences;
pub(crate) mod match_generator;
pub(crate) mod offset_history;
// Staged port: the price model is complete and pinned against the reference's own numbers, and the
// optimal parser that consumes it is the next change. Allowed dead until then rather than left out,
// because the model is the part whose errors are silent - a wrong weight function or a seed that
// disagrees with `ZSTD_rescaleFreqs` changes which sequences are chosen without ever crashing, so it
// is tested first and wired second.
#[allow(dead_code)]
pub(crate) mod opt;
pub mod parameters;
/// The pre-block splitter: `zstd_preSplit.c`, which cuts a 128 KiB block in two where the content
/// changes character. Used by the optimal parsers only.
pub(crate) mod presplit;

pub(crate) mod util;

mod frame_compressor;
mod levels;
/// Incremental compression: the same encoder, driven a block at a time.
pub mod stream;
/// Every sequence the encoder emits, in order, behind the `instrumentation` feature, re-exported for
/// the `seqdump` example.
#[cfg(feature = "instrumentation")]
pub use blocks::compressed::seqdump;

pub use frame_compressor::{FrameCompressor, MtJobConfig};
pub use match_generator::MatchGeneratorDriver;

/// The matcher's deterministic counters, for measuring what a change costs without timing it.
/// Empty when the `instrumentation` feature is off.
pub use match_generator::counters;
pub use parameters::{
    CompressionParameterOverrides, CompressionParameters, Strategy, MAX_WINDOW_BLOCKS,
};

use crate::io::{Read, Write};
use alloc::vec::Vec;
use core::convert::TryFrom;

/// What can go wrong while writing a frame.
///
/// The encoder has exactly one failure it can hit: the drain refuses a write. The reference reports
/// that as `ZSTD_error_dstSize_tooSmall`, and a caller handing the encoder a fixed-size buffer needs
/// to see it as a value - a panic in a build configured with `panic = "abort"` does not unwind, it
/// ends the process.
///
/// Kept separate from [`compress`], which returns `()` and has done so through the published 0.9
/// line: changing that signature is a breaking change and belongs in a major version, while a new
/// function beside it breaks nothing.
#[derive(Debug)]
pub enum EncodingError {
    /// The drain rejected a write: the destination is full, closed, or otherwise unusable.
    Destination(crate::io::Error),
    /// The caller asked for a directive the stream state does not allow.
    ///
    /// The reference leaves this as a caller contract in `zstd.h` rather than an error; see
    /// [`crate::encoding::stream::CompressStream::compress_chunk`] for which state is refused and
    /// why this port reports it instead of silently ignoring the input.
    InvalidDirective(&'static str),
    /// The source size did not match the size the caller pledged.
    ///
    /// The reference's `ERROR(srcSize_wrong)` (`Src size is incorrect`, error 11). A one-shot
    /// `End` overwrites the pledge with the input it was given, but a stream that was initialized
    /// by an earlier `Continue`/`Flush` keeps the pledge and must match it exactly when `End`
    /// arrives - both too little and too much are refused.
    SourceSize(&'static str),
}

#[cfg(feature = "std")]
impl std::error::Error for EncodingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EncodingError::Destination(source) => Some(source),
            EncodingError::InvalidDirective(_) | EncodingError::SourceSize(_) => None,
        }
    }
}

impl core::fmt::Display for EncodingError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            EncodingError::Destination(error) => {
                write!(f, "the sink refused the write: {error}")
            }
            // The message is the reference's own error name for the resets that carry one
            // (`Operation not authorized at current processing stage`), so it is printed as it
            // is: a prefix here would make a comparison against the reference's text fail.
            EncodingError::InvalidDirective(message) => write!(f, "{message}"),
            EncodingError::SourceSize(message) => write!(f, "{message}"),
        }
    }
}

/// The frame's content checksum: XXH64 of the source, low 32 bits.
///
/// A ZSTDMT job sees only its slice of the source, so the job that closes the frame cannot derive
/// this from its own bytes. A caller running jobs on threads computes it over the whole source and
/// passes it to [`FrameCompressor::try_compress_mt_job`] on the last job. A caller that reads the
/// source in pieces uses [`ContentChecksum`] instead, so the hash is one pass with the read rather
/// than a second pass over the data.
#[cfg(feature = "hash")]
pub fn content_checksum(data: &[u8]) -> u32 {
    let mut checksum = ContentChecksum::new();
    checksum.update(data);
    checksum.finish()
}

/// [`content_checksum`] over a source that arrives in pieces.
///
/// XXH64 is incremental, and the source's pieces are hashed in the order they are read, so
/// `new().update(a).update(b)` is the same digest as [`content_checksum`] of `a` followed by `b`.
/// This is what lets a streaming caller avoid a separate pass over the whole input: the bytes are
/// hashed once, while the reader already holds them.
#[cfg(feature = "hash")]
#[derive(Clone)]
pub struct ContentChecksum {
    hasher: crate::xxhash64::XxHash64,
}

#[cfg(feature = "hash")]
impl ContentChecksum {
    /// A checksum with the seed every zstd frame uses (`0`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            hasher: crate::xxhash64::XxHash64::with_seed(0),
        }
    }

    /// Feed the next run of source bytes.
    pub fn update(&mut self, data: &[u8]) {
        self.hasher.write(data);
    }

    /// The digest of everything fed so far, as the frame stores it.
    #[must_use]
    pub fn finish(&self) -> u32 {
        self.hasher.finish() as u32
    }
}

#[cfg(feature = "hash")]
impl Default for ContentChecksum {
    fn default() -> Self {
        Self::new()
    }
}

/// Convenience function to compress some source into a target without reusing any resources of the compressor
/// ```rust
/// use ruzstd::encoding::{compress, CompressionLevel};
/// let data: &[u8] = &[0,0,0,0,0,0,0,0,0,0,0,0];
/// let mut target = Vec::new();
/// compress(data, &mut target, CompressionLevel::Fastest);
/// ```
pub fn compress<R: Read, W: Write>(source: R, target: W, level: CompressionLevel) {
    let mut frame_enc = FrameCompressor::new(level);
    frame_enc.set_source(source);
    frame_enc.set_drain(target);
    frame_enc.compress();
}

/// [`compress`], but a destination that refuses a write is reported rather than panicked on.
///
/// ```rust
/// use ruzstd::encoding::{try_compress, CompressionLevel};
/// let data: &[u8] = &[0,0,0,0,0,0,0,0,0,0,0,0];
/// let mut target = Vec::new();
/// try_compress(data, &mut target, CompressionLevel::Fastest).expect("there is enough room in the Vec");
/// ```
pub fn try_compress<R: Read, W: Write>(
    source: R,
    target: W,
    level: CompressionLevel,
) -> Result<(), EncodingError> {
    let mut frame_enc = FrameCompressor::new(level);
    frame_enc.set_source(source);
    frame_enc.set_drain(target);
    frame_enc.try_compress()
}

/// Convenience function to compress some source into a Vec without reusing any resources of the compressor
/// ```rust
/// use ruzstd::encoding::{compress_to_vec, CompressionLevel};
/// let data: &[u8] = &[0,0,0,0,0,0,0,0,0,0,0,0];
/// let compressed = compress_to_vec(data, CompressionLevel::Fastest);
/// ```
pub fn compress_to_vec<R: Read>(source: R, level: CompressionLevel) -> Vec<u8> {
    let mut vec = Vec::new();
    compress(source, &mut vec, level);
    vec
}

/// A compression level in the reference's own numbering, 1 to 9.
///
/// The named variants are hand-picked rows: each one pins a strategy and a set of knobs that
/// were measured on this crate's inputs. They cannot answer the question a parity comparison
/// asks, which is "what does the reference do at level N", because the answer is not one row -
/// the reference picks the row by level *and* by source size, and the strategy moves between
/// the two. This type carries the number and leaves the row to
/// [`super::parameters::CompressionParameters::for_size`].
///
/// The field is private and the only constructors are [`Self::new`] and `TryFrom<u8>`, so a
/// level outside 1..=9 cannot be represented at all. The parameter table's level axis has no
/// entry that would make sense there, and rounding such a number to a nearby level is exactly
/// the silent fallback that makes a comparison report two other levels as a match.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct NumericLevel(i32);

impl NumericLevel {
    /// Lowest level the reference accepts: `ZSTD_minCLevel()`, which is `-ZSTD_TARGETLENGTH_MAX`
    /// (`lib/zstd.h:1377`), and `ZSTD_TARGETLENGTH_MAX` is `ZSTD_BLOCKSIZE_MAX` = 131072. The
    /// 999 this used to carry was the legacy 0.7 format's limit
    /// (`lib/legacy/zstd_v07.c:57`), not this one's.
    pub const MIN: i32 = -131_072;
    /// Highest level `ZSTD_defaultCParameters` tabulates: `ZSTD_MAX_CLEVEL`, 22.
    ///
    /// Every level in `MIN..=MAX` resolves to a row and to a set of parameters, and every row
    /// runs. Which strategy a level gets still depends on the source size, because the four rows
    /// disagree: at or below 16 KiB level 11 is already `btopt`, while at 8.6 MB levels 10 to 15
    /// are `lazy2`/`btlazy2`. So "what does this level do" is a question about the resolved
    /// parameters, not about the number.
    pub const MAX: i32 = 22;

    /// The level, or `None` when it is outside -131072..=22.
    pub const fn new(level: i32) -> Option<Self> {
        if level >= Self::MIN && level <= Self::MAX {
            Some(Self(level))
        } else {
            None
        }
    }

    /// The number, -131072 to 22.
    pub const fn get(self) -> i32 {
        self.0
    }
}

/// The number a [`NumericLevel`] refused. Returned by `TryFrom<u8>` so a caller that validates
/// its own input can report the offending value instead of catching a panic.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct InvalidCompressionLevel(pub i32);

impl core::fmt::Display for InvalidCompressionLevel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "compression level {} is outside {}..={}",
            self.0,
            NumericLevel::MIN,
            NumericLevel::MAX
        )
    }
}

impl TryFrom<i32> for NumericLevel {
    type Error = InvalidCompressionLevel;

    fn try_from(level: i32) -> Result<Self, Self::Error> {
        Self::new(level).ok_or(InvalidCompressionLevel(level))
    }
}

impl From<NumericLevel> for CompressionLevel {
    fn from(level: NumericLevel) -> Self {
        CompressionLevel::Numeric(level)
    }
}

/// The compression mode used impacts the speed of compression,
/// and resulting compression ratios. Faster compression will result
/// in worse compression ratios, and vice versa.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CompressionLevel {
    /// This level does not compress the data at all, and simply wraps
    /// it in a Zstandard frame.
    Uncompressed,
    /// This level is roughly equivalent to Zstd compression level 1
    Fastest,
    /// This level is roughly equivalent to Zstd level 3,
    /// or the one used by the official compressor when no level
    /// is specified.
    ///
    /// UNIMPLEMENTED
    Default,
    /// Roughly equivalent to Zstd level 7-9: the reference's `lazy2` search,
    /// looking up to two bytes ahead.
    Better,
    /// The strongest row the reference tabulates: numeric level 19, `btultra2` over a
    /// binary tree, with the optimal parser pricing whole sequences. The window, table
    /// widths and minimum match follow the source size exactly as they do for
    /// [`CompressionLevel::numeric(19)`]; an unknown size keeps the row's own window.
    ///
    /// This used to be a second copy of [`Self::Better`]'s `lazy2` row, which made the
    /// name promise nothing and produced the same frame to the byte. The strategy now is
    /// the reference's, but the name is not claimed to be byte-identical to numeric 19 in
    /// the frame header on tiny sources: this crate's window is counted in 128 KiB
    /// blocks, so it cannot advertise a window below that.
    Best,
    /// The reference's greedy search (`ZSTD_compressBlock_greedy`, which is
    /// `ZSTD_compressBlock_lazy_generic` with depth 0 in zstd 1.4.8): it walks the
    /// suffix-store chain at the cursor and commits to what it finds, with no lookahead,
    /// and it checks the first repeat offset one byte ahead before searching at all.
    ///
    /// Roughly equivalent to Zstd level 5, which is the one level whose row in
    /// `ZSTD_defaultCParameters` selects `ZSTD_greedy` for large sources. Placed after
    /// [`Self::Best`] in this list on purpose: the ordering here is not the reference's
    /// level numbering, and giving greedy a level number would invite the reading that it
    /// compresses better than [`Self::Better`], which is a measurement, not a definition.
    Greedy,
    /// The reference's `ZSTD_dfast`, ported from `ZSTD_compressBlock_doubleFast_generic`:
    /// two hash tables, one keyed on eight bytes and one on the minimum match length, with
    /// the long candidate preferred and the short one only accepted after the long table
    /// has been probed one byte further on.
    ///
    /// Equivalent to Zstd level 3, whose row in `ZSTD_defaultCParameters` is the `dfast`
    /// row this port takes its parameters from (`windowLog` 21, `hashLog` 17,
    /// `chainLog` 16, `minMatch` 5). Levels 1 and 2 are `ZSTD_fast` in zstd 1.4.8 and stay
    /// on [`Self::Fastest`], which ports that strategy.
    DoubleFast,
    /// The reference's numeric level, 1 to 9, resolved to the row for the source's size band.
    ///
    /// Unlike the named variants this is not one fixed set of knobs: the strategy itself
    /// depends on the band, and not monotonically. Level 2 is `fast` in three bands and `dfast`
    /// only in the one at or below 256 KiB; level 4 is `greedy` in that band and in the one at
    /// or below 16 KiB but `dfast` in the other two; level 5 is `lazy` only at or below 16 KiB.
    /// `min_match` and the window follow the same row.
    ///
    /// Construct it through [`CompressionLevel::numeric`], which panics outside -131072..=22, or
    /// `NumericLevel::try_from`, which reports the refused number.
    Numeric(NumericLevel),
}

impl CompressionLevel {
    /// The reference's level `level`, panicking when it is outside -131072..=22.
    ///
    /// A panic, not a fallback to a nearby level or to the default. A caller that asks for
    /// level 23 has made a mistake, and quietly compressing at some other level would make a
    /// parity table read as "our level N" when it measured a different row.
    ///
    /// Every level in the range resolves: negative ones to row 0 with the fast loop's step set
    /// from `-level`, and 0 to 22 to their own rows. Levels 16..=22 run the optimal parser.
    pub fn numeric(level: i32) -> Self {
        match NumericLevel::new(level) {
            Some(level) => CompressionLevel::Numeric(level),
            None => panic!("{}", InvalidCompressionLevel(level)),
        }
    }

    /// The reference's number for this level, `None` for the named variants.
    ///
    /// The named variants are not points on the reference's axis - [`Self::Fastest`] is its
    /// level 1 for large sources but not for small ones - so there is no honest number to
    /// return for them.
    pub fn number(self) -> Option<u8> {
        match self {
            CompressionLevel::Numeric(level) => u8::try_from(level.get()).ok(),
            _ => None,
        }
    }
}

/// Trait used by the encoder that users can use to extend the matching facilities with their own algorithm
/// making their own tradeoffs between runtime, memory usage and compression ratio
///
/// This trait operates on buffers that represent the chunks of data the matching algorithm wants to work on.
/// Each one of these buffers is referred to as a *space*. One or more of these buffers represent the window
/// the decoder will need to decode the data again.
///
/// This library asks the Matcher for a new buffer using `get_next_space` to allow reusing of allocated buffers when they are no longer part of the
/// window of data that is being used for matching.
///
/// The library fills the buffer with data that is to be compressed and commits them back to the matcher using `commit_space`.
///
/// Then it will either call `start_matching` or, if the space is deemed not worth compressing, `skip_matching` is called.
///
/// This is repeated until no more data is left to be compressed.
pub trait Matcher {
    /// Debug hook: write the matcher's tree state so it can be compared against the reference's.
    /// A matcher without tree state writes nothing.
    #[cfg(feature = "instrumentation")]
    fn debug_dump_tree(&self, _path: &str) {}

    /// Get a space where we can put data to be matched on. Will be encoded as one block. The maximum allowed size is 128 kB.
    fn get_next_space(&mut self) -> alloc::vec::Vec<u8>;
    /// Get a space of exactly `len` bytes for the next block.
    ///
    /// The default asks for the usual space and trims it: correct, and it saves nothing. A
    /// matcher that allocates per call should override this, because a 172-byte input does not
    /// need a 128 KiB buffer - allocating and zeroing one costs more than compressing the input,
    /// and it is measured (3.6 of the 20 microseconds on a 172-byte descriptor).
    ///
    /// The caller uses this only when it knows how much data is left; `len` is never larger than
    /// the block size the default implementation returns.
    fn get_next_space_sized(&mut self, len: usize) -> alloc::vec::Vec<u8> {
        let mut space = self.get_next_space();
        space.truncate(len);
        space
    }
    /// Get a reference to the last commited space
    fn get_last_space(&mut self) -> &[u8];
    /// Commit a space to the matcher so it can be matched against
    fn commit_space(&mut self, space: alloc::vec::Vec<u8>);
    /// Just process the data in the last commited space for future matching
    fn skip_matching(&mut self);
    /// Process the data in the last commited space for future matching AND generate matches for the data
    fn start_matching(&mut self, handle_sequence: impl for<'a> FnMut(Sequence<'a>));
    /// Reset this matcher so it can be used for the next new frame
    fn reset(&mut self, level: CompressionLevel);

    /// Whether this matcher's long-distance finder can be run over a whole multithreaded job
    /// before its blocks (`ZSTDMT_serialState_genSequences`). False for matchers without one.
    fn job_ldm_applies(&self) -> bool {
        false
    }

    /// Generate the long-distance sequences for a whole job, in the matcher's own coordinates.
    /// Called once per job, before its blocks, when [`Self::job_ldm_applies`] is true.
    fn precompute_job_ldm(&mut self, _input: &[u8]) {}

    /// Seed the matcher's repeat-offset history before a block.
    ///
    /// `ZSTD_buildSeqStore` runs every block's matcher with `nextCBlock->rep`, copied from
    /// `prevCBlock->rep` - the *decoder's* history, which a block stored raw does not advance.
    /// A matcher that keeps its own history across blocks must therefore be re-seeded from the
    /// writer's, or a repeat code after a raw block names an offset the decoder never had. The
    /// default does nothing, for matchers that emit only full offsets.
    fn set_rep_offsets(&mut self, _rep: [u32; 3]) {}

    /// Make segment boundaries follow a buffered stream's actual block lengths.
    ///
    /// The default is the historical fixed period, for matchers with no input-buffer state.
    fn set_stream_segments_exact(&mut self, _enabled: bool) {}

    /// Start a new frame's input-buffer accounting. A no-op unless the exact mode was enabled.
    fn reset_stream_segment(&mut self) {}

    /// Record one freshly loaded block for the exact segment accounting. A no-op by default.
    fn note_loaded_block(&mut self, _len: usize) {}

    /// Reset for explicit parameters instead of a level.
    ///
    /// The default ignores the parameters and falls back to the level, which is what a matcher
    /// with no tunable search should do. `MatchGeneratorDriver` overrides it, because it is the
    /// matcher whose behaviour the parameters describe.
    fn reset_with_parameters(
        &mut self,
        _parameters: &CompressionParameters,
        level: CompressionLevel,
    ) {
        self.reset(level);
    }

    /// Reset for a new frame, keeping whatever per-frame state the matcher can carry over.
    ///
    /// The default is an ordinary reset: a matcher that does not distinguish the two has nothing
    /// to keep. `MatchGeneratorDriver` keeps its flat, table-indexed window for dfast, where the
    /// tables' only "empty" marker is a position below the frame's first byte.
    fn reset_for_frame(
        &mut self,
        parameters: &CompressionParameters,
        level: CompressionLevel,
        _keep_flat_window: bool,
    ) {
        self.reset_with_parameters(parameters, level);
    }
    /// The size of the window the decoder will need to execute all sequences produced by this matcher
    ///
    /// May change after a call to reset with a different compression level
    fn window_size(&self) -> u64;

    /// The largest block this matcher can encode.
    ///
    /// Not a tuning value: the format ties it to the window. A decoder sizes its window from the
    /// frame header and rejects a block larger than it (`fParams.blockSizeMax = MIN(windowSize,
    /// ZSTD_BLOCKSIZE_MAX)`), so a matcher with a narrow window must also emit narrow blocks. The
    /// default is the format's maximum, which is right for a matcher whose window never narrows.
    fn block_size(&self) -> usize {
        1024 * 128
    }

    /// `ZSTD_loadDictionaryContent`: put a dictionary into the match state as history.
    ///
    /// Called once, right after a reset and before the first block, so the first block can find
    /// matches inside the dictionary. A matcher with no search of its own has nothing to seed.
    fn seed_dictionary(&mut self, _content: &[u8]) {}

    /// The entropy tables of a formatted dictionary, for a matcher whose first block prices
    /// against them (`ZSTD_rescaleFreqs`' `HUF_repeat_valid` branch).
    ///
    /// `None` clears any seed a previous frame installed. A raw-content dictionary has no tables
    /// and passes `None`; so does a formatted one whose Huffman table is not `HUF_repeat_valid`.
    fn set_dictionary_entropy_tables(
        &mut self,
        _huff: Option<&crate::huff0::huff0_encoder::HuffmanTable>,
        _ll: Option<&crate::fse::fse_encoder::FSETable>,
        _ml: Option<&crate::fse::fse_encoder::FSETable>,
        _of: Option<&crate::fse::fse_encoder::FSETable>,
    ) {
    }

    /// The CDict's `hashLog`, when the bytes seeded by [`Self::seed_dictionary`] came from a
    /// formatted `-D` and the reference would attach its tables rather than copy them.
    ///
    /// The attached dictionary's table is addressed with `hashLog + 8` bits; its width belongs to
    /// the CDict, which was resolved for the dictionary size, and can differ from the working
    /// context's `hashLog` after the source-only adjustment. A matcher without a dictionary table
    /// ignores this.
    fn set_dictionary_table_hash_log(&mut self, _hash_log: u32) {}

    /// The CDict's `chainLog`, for a two-table strategy (`dfast`).
    ///
    /// A matcher without a second dictionary table ignores this.
    fn set_dictionary_table_chain_log(&mut self, _chain_log: u32) {}

    /// The CDict's whole parameter row, when the strategy's dictionary search has its own tree.
    fn set_dictionary_parameters(
        &mut self,
        _parameters: crate::encoding::parameters::CompressionParameters,
    ) {
    }

    /// `ZSTD_CCtx_refPrefix`: bytes appended as a *non-contiguous* history.
    ///
    /// The reference loads a prefix into the window exactly as it loads a dictionary, but the
    /// source arrives in a different buffer, so `ZSTD_window_update` makes the prefix the
    /// extDict: `dictLimit` becomes the source's first byte and `lowLimit` stays at the prefix's
    /// first byte. `ZSTD_compressBlock_lazy_generic` then sees `dictAndPrefixLength == 0` and
    /// starts its search one byte into the first block. A matcher that does not distinguish the
    /// two seeds treats the prefix as contiguous with the source and searches from byte zero.
    ///
    /// The default keeps a matcher with no search of its own unchanged.
    fn seed_prefix(&mut self, content: &[u8]) {
        self.seed_dictionary(content);
    }

    /// Bytes from the immediately preceding job, contiguous with the source that follows.
    ///
    /// ZSTDMT's worker gets the tail of the previous job as a prefix. Unlike `--patch-from` that
    /// prefix is physically adjacent to the job's source in the round buffer, so the reference's
    /// `ZSTD_window_update` sees a contiguous segment: the bytes are ordinary history, not a
    /// dictionary whose whole body stays valid. The default is the dictionary seed, which is the
    /// right shape for a matcher with no distinct history path.
    fn seed_history(&mut self, content: &[u8]) {
        self.seed_dictionary(content);
    }

    /// Whether the reference's CLI input buffer slides at `window + blockSize` boundaries.
    ///
    /// `true` is the historical behaviour and emulates the single-threaded CLI; `false` is a
    /// contiguous range, which is what a ZSTDMT job (and a one-shot call) hands the encoder. A
    /// matcher with no window bookkeeping has nothing to do.
    fn set_streaming_slides(&mut self, _enabled: bool) {}
}

#[derive(PartialEq, Eq, Debug)]
/// Sequences that a [`Matcher`] can produce
pub enum Sequence<'data> {
    /// Is encoded as a sequence for the decoder sequence execution.
    ///
    /// First the literals will be copied to the decoded data,
    /// then `match_len` bytes are copied from `offset` bytes back in the decoded data
    Triple {
        literals: &'data [u8],
        offset: usize,
        match_len: usize,
        /// The offset code the matcher decided on, as the reference's `offBase`.
        ///
        /// `None` means "derive it from the distance", which is only correct when the reader's
        /// repeat history is the initial one - some tests build sequences by hand and rely on that.
        ///
        /// The reference carries `offBase` out of the match loop (`ZSTD_storeSeqOnly`) rather than
        /// recomputing it from the distance, because the two are not interchangeable: a *search*
        /// that happens to land on a distance equal to a repeat offset is still written as a full
        /// offset, while a repeat check writes `REPCODE1_TO_OFFBASE`. The distance alone cannot
        /// tell them apart, and the repeat history cannot be recomputed in the sequence writer
        /// without risking a different evolution than the matcher's - which desynchronised the
        /// decoder on inputs whose blocks do not align with the history updates.
        off_base: Option<u32>,
    },
    /// This is returned as the last sequence in a block
    ///
    /// These literals will just be copied at the end of the sequence execution by the decoder
    Literals { literals: &'data [u8] },
}
