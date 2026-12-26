//! Utilities and interfaces for encoding an entire frame. Allows reusing resources

use crate::xxhash64::XxHash64;
use alloc::sync::Arc;
use core::convert::TryInto;

use super::{
    block_header::BlockHeader, frame_header::FrameHeader, levels::*,
    match_generator::MatchGeneratorDriver, CompressionLevel, Matcher,
};
use crate::encoding::match_generator::{MAX_WINDOW_BLOCKS, SLICE_SIZE};
use crate::fse::fse_encoder::{build_table_from_probabilities, FSETable};

use crate::io::{Read, Write};

/// An interface for compressing arbitrary data with the ZStandard compression algorithm.
///
/// `FrameCompressor` will generally be used by:
/// 1. Initializing a compressor by providing a buffer of data using `FrameCompressor::new()`
/// 2. Starting compression and writing that compression into a vec using `FrameCompressor::begin`
///
/// # Examples
/// ```
/// use ruzstd::encoding::{FrameCompressor, CompressionLevel};
/// let mock_data: &[_] = &[0x1, 0x2, 0x3, 0x4];
/// let mut output = std::vec::Vec::new();
/// // Initialize a compressor.
/// let mut compressor = FrameCompressor::new(CompressionLevel::Uncompressed);
/// compressor.set_source(mock_data);
/// compressor.set_drain(&mut output);
///
/// // `compress` writes the compressed output into the provided buffer.
/// compressor.compress();
/// ```
pub struct FrameCompressor<R: Read, W: Write, M: Matcher> {
    uncompressed_data: Option<R>,
    compressed_data: Option<W>,
    compression_level: CompressionLevel,
    state: CompressState<M>,
    hasher: XxHash64,
    /// `ZSTD_c_checksumFlag`. On by default, as in the reference; `--no-check` turns it off, and
    /// then neither the frame header's flag nor the trailing four bytes are written - the frame is
    /// the reference's no-checksum frame.
    content_checksum: bool,
    /// `ZSTD_c_contentSizeFlag`: whether the frame header carries the source size.
    ///
    /// On by default; `--no-content-size` turns it off, and then the header has no size field and
    /// `singleSegment` is forced off with it - the reference computes
    /// `singleSegment = contentSizeFlag && (windowSize >= pledgedSrcSize)`, so a frame told not to
    /// state its size cannot claim to be a single segment either.
    content_size: bool,
    /// Whether to lay the frame out as ZSTDMT jobs instead of one contiguous run.
    mt_layout: bool,
    /// `-B`/`--jobsize`, when the caller named one. Zero means the target size is derived from
    /// the parameters' window log, as `ZSTDMT_computeTargetJobLog` does.
    mt_job_size: Option<u64>,
    /// Whether `--long` was enabled for this frame. ZSTDMT derives its job size and overlap from
    /// the cycle log rather than the window when long-distance matching is on.
    ldm_enabled: bool,
    /// What the frame being written has accumulated so far.
    ///
    /// Pulled out of `try_compress` so a frame can be stopped at a block boundary and resumed: the
    /// encoder holds its own state here instead of in a function's locals, and each step reads and
    /// writes this. See [`FramePhase`] for the order the steps may run in.
    frame: FrameRun,
}

/// Where a frame is in its life, so that writing one is a loop over steps rather than one
/// function that cannot be interrupted.
///
/// The order is fixed: `Header` writes the frame header once, each `Block` fills and encodes one
/// block, and `Done` means the last block and the checksum are out. A [`FrameRun`] in `Start` has
/// not begun; the transition to `Header` is what resets the per-frame state, so a reused
/// compressor cannot carry a table or a repeat offset into the next frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FramePhase {
    /// Nothing written: the next step resets the state and writes the header.
    Start,
    /// The header is out; blocks may be filled and encoded.
    Block,
    /// The last block and the checksum have been written.
    Done,
}

/// The part of a frame's state that lives between steps.
///
/// Everything here used to be a local of `try_compress`, which is exactly why the loop could not
/// be paused: a caller had nowhere to hand back the half-read block, the bytes carried over from a
/// split, or the running `savings` the splitter reads. The buffers are owned rather than borrowed
/// so a step can touch this and the matcher at the same time.
pub(crate) struct FrameRun {
    phase: FramePhase,
    /// The pledged source size that has not been read yet, when one was pledged.
    remaining: Option<u64>,
    /// Bytes already read that belong to the *next* block, because the splitter cut the previous
    /// one before its end.
    ///
    /// Such a remainder is a block of its own, not a prefix to be padded back up to 128 KiB: the
    /// reference's `ZSTD_compress_frameChunk` advances `ip` by the chosen `blockSize` and loops on
    /// the rest of the *same* call, where `remaining < 128 KiB` makes `ZSTD_optimalBlockSize`
    /// return it whole. Reading more source into it would put the cut 64 KiB into the wrong place
    /// for every following block.
    carried: alloc::vec::Vec<u8>,
    /// Whether the carried remainder is the frame's last block, decided when the cut was made.
    ///
    /// The read that produced the split block already knows whether the source ended there
    /// (`last_block`), and the remainder inherits that answer; it must not be re-derived by
    /// reading, because reading is exactly what this path does not do.
    carried_last: bool,
    /// The reference's `savings`: source bytes consumed minus compressed bytes produced, over the
    /// whole frame. `ZSTD_optimalBlockSize` only splits once the frame has saved at least three
    /// bytes, which is why the first block of every frame stays whole.
    savings: i64,
    /// Whether the job currently being encoded is the frame's last. ZSTDMT marks only the last
    /// job's final block; a full job in the middle ends with a non-last block.
    job_is_last: bool,
    /// Whether the running hasher's answer will be used. A ZSTDMT job whose frame checksum the
    /// caller already computed would otherwise hash its whole slice for a digest nobody reads.
    skip_hasher: bool,
    /// Bytes the caller has supplied that no block has consumed yet, and whether this frame is
    /// being driven from slices instead of from a `Read`.
    ///
    /// Empty and `false` for the blocking path, which reads its source directly. The streaming path
    /// puts each chunk here and takes blocks out of it, so nothing larger than one block is ever
    /// held: that is what lets a caller compress a stream it cannot hold in memory.
    stream_in: alloc::vec::Vec<u8>,
    /// How much of `stream_in` the block loop has already consumed.
    ///
    /// An offset rather than `Vec::drain` on every block: a ZSTDMT job buffers its whole 8 MiB
    /// slice, and draining the front of it once per 128 KiB block memmoves the rest of the job
    /// every time - quadratic in the job size, and measured as the largest single cost of a job.
    /// The buffer is cleared and the offset reset once the last byte has been taken.
    stream_pos: usize,
    stream_mode: bool,
    /// Bytes already handed to the caller, counted from the front of the drain vector.
    ///
    /// An offset rather than `Vec::drain` on every call: with a one-byte output slice a frame is
    /// handed over one byte at a time, and draining from the front of a large vector each time is
    /// quadratic in the frame's size.
    queued_from: usize,
    /// `None` when the strategy never pre-splits; `Some(0)` is the cheap `fromBorders` border
    /// comparison that levels 1 and 2 use.
    split_level: Option<u8>,
    splitter: Option<crate::encoding::presplit::PreSplitter>,
    /// Output of the block in progress, reused between blocks so a frame is not one allocation per
    /// 128 KiB. Holds the frame header until the first block is written, which is what the
    /// reference's single `write` per block does too.
    output: alloc::vec::Vec<u8>,
    /// A frame header that cannot be serialized yet because the source size it must state is not
    /// known until the first block has been read.
    ///
    /// A one-shot `End` in the reference overwrites the configured pledge with the size of the
    /// input it was given, so a pledge smaller than the real source must not truncate it and a
    /// pledge larger must not be written into the header. The blocking API reads a `Read` whose
    /// length it cannot know in advance; deferring the header until the first block has been read
    /// lets the one-shot path replace a wrong pledge before any block leaves.
    pending_header: Option<FrameHeader>,
    /// Whether the next frame header should be placed in [`Self::pending_header`] instead of
    /// [`Self::output`]. Set by [`FrameCompressor::begin_frame_deferred`].
    defer_header: bool,
    /// A block counter that exists only for the tree dump in instrumentation builds; in release it
    /// would be dead weight.
    #[cfg(feature = "instrumentation")]
    block_index: usize,
}

impl Default for FrameRun {
    fn default() -> Self {
        Self {
            phase: FramePhase::Start,
            remaining: None,
            job_is_last: false,
            skip_hasher: false,
            carried: alloc::vec::Vec::new(),
            carried_last: false,
            stream_in: alloc::vec::Vec::new(),
            stream_pos: 0,
            stream_mode: false,
            queued_from: 0,
            savings: 0,
            split_level: None,
            splitter: None,
            output: alloc::vec::Vec::new(),
            pending_header: None,
            defer_header: false,
            #[cfg(feature = "instrumentation")]
            block_index: 0,
        }
    }
}

/// The reference's `FSE_repeat`: what the next block may do with the table from the frame so far.
///
/// A formatted dictionary is the only thing that can make a table `Valid` before the first block
/// (`ZSTD_dictNCountRepeat`); `Check` is the state a block's own table leaves behind. The two are
/// not interchangeable: below `ZSTD_lazy` only a `Valid` table may be repeated, and above it a
/// `Check` table still has to be priced against a fresh description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FseRepeat {
    None,
    Check,
    Valid,
}

/// The reference's `HUF_repeat`, with the same three meanings as [`FseRepeat`].
///
/// `Valid` comes from a formatted dictionary whose weight table covers all 255 symbols without a
/// zero; it lets the first block reuse the table without a histogram (and lowers the attempt
/// threshold from 64 to 6 bytes), while `Check` still has to prove it can encode the block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HufRepeat {
    None,
    Check,
    Valid,
}

pub(crate) struct FseTables {
    pub(crate) ll_previous: Option<FSETable>,
    pub(crate) ml_previous: Option<FSETable>,
    pub(crate) of_previous: Option<FSETable>,
    pub(crate) ll_repeat: FseRepeat,
    pub(crate) ml_repeat: FseRepeat,
    pub(crate) of_repeat: FseRepeat,
    /// The `Predefined` distributions from RFC 8878, built once per frame. They cost
    /// no description bytes, and the selection only reaches for them on blocks small
    /// enough that a custom description cannot pay for itself.
    /// `Arc` rather than a plain value: these are the RFC 8878 constants, identical for every
    /// frame, so building them once and sharing them is safe. Plain fields meant three table
    /// builds per frame - and `FseTables::new` runs twice per `compress` (constructor and the
    /// reuse reset), so six. Measured on a 172-byte input: 18 of the 67 microseconds of
    /// fixed cost.
    pub(crate) ll_default: Arc<FSETable>,
    pub(crate) ml_default: Arc<FSETable>,
    pub(crate) of_default: Arc<FSETable>,
}

impl FseTables {
    /// The three `Predefined` distributions, built at most once per process.
    ///
    /// They are the RFC's constants; nothing about a frame changes them. Building them per
    /// frame cost 7 microseconds in the constructor and another 11 inside `compress`, on a
    /// 172-byte input where the whole fixed overhead is 67 - so the cache is not a micro
    /// optimisation here, it is a third of the small-input cost.
    #[cfg(feature = "std")]
    fn defaults() -> [Arc<FSETable>; 3] {
        use super::blocks::compressed::{
            LL_DEFAULT, LL_DEFAULT_LOG, ML_DEFAULT, ML_DEFAULT_LOG, OF_DEFAULT, OF_DEFAULT_LOG,
        };
        use std::sync::OnceLock;
        static CACHE: OnceLock<[Arc<FSETable>; 3]> = OnceLock::new();
        CACHE
            .get_or_init(|| {
                [
                    Arc::new(build_table_from_probabilities(&LL_DEFAULT, LL_DEFAULT_LOG)),
                    Arc::new(build_table_from_probabilities(&ML_DEFAULT, ML_DEFAULT_LOG)),
                    Arc::new(build_table_from_probabilities(&OF_DEFAULT, OF_DEFAULT_LOG)),
                ]
            })
            .clone()
    }

    /// Without `std` there is no place to keep a process-wide cache, so the tables are built
    /// per frame - correct, and what every caller got before the cache existed.
    #[cfg(not(feature = "std"))]
    fn defaults() -> [Arc<FSETable>; 3] {
        use super::blocks::compressed::{
            LL_DEFAULT, LL_DEFAULT_LOG, ML_DEFAULT, ML_DEFAULT_LOG, OF_DEFAULT, OF_DEFAULT_LOG,
        };
        [
            Arc::new(build_table_from_probabilities(&LL_DEFAULT, LL_DEFAULT_LOG)),
            Arc::new(build_table_from_probabilities(&ML_DEFAULT, ML_DEFAULT_LOG)),
            Arc::new(build_table_from_probabilities(&OF_DEFAULT, OF_DEFAULT_LOG)),
        ]
    }

    pub fn new() -> Self {
        let [ll_default, ml_default, of_default] = Self::defaults();
        Self {
            ll_previous: None,
            ml_previous: None,
            of_previous: None,
            ll_repeat: FseRepeat::None,
            ml_repeat: FseRepeat::None,
            of_repeat: FseRepeat::None,
            ll_default,
            ml_default,
            of_default,
        }
    }
}

/// Which of the reference's two history loaders put bytes in front of the source.
///
/// The distinction is the API's, not a detail of the frame: `ZSTD_CCtx_loadDictionary` may parse
/// a formatted dictionary and take entropy tables and an id from it, while `ZSTD_CCtx_refPrefix`
/// takes the bytes as they are and never names an id in the header. A `bool` would let a caller
/// ask for one and get the other's header.
// The formatted variant carries the encoder tables; boxing it would put an allocation on the one
// call that installs them, and `History` is moved once per frame rather than per block.
#[allow(clippy::large_enum_variant)]
pub(crate) enum History {
    /// `ZSTD_CCtx_loadDictionary` on a file without the dictionary magic: content only.
    Dictionary(alloc::vec::Vec<u8>),
    /// `ZSTD_CCtx_loadDictionary` on a formatted dictionary: content *and* entropy tables.
    FormattedDictionary(FormattedDictionary),
    /// `ZSTD_CCtx_refPrefix`: a patch file, verbatim.
    Prefix(alloc::vec::Vec<u8>),
}

/// A formatted dictionary's entropy state, built for the encoder at `-D` time.
///
/// The decoder parses the same file (`Dictionary::decode_dict`), so the table bytes are read by
/// one implementation rather than two. What is held here is the encoder's shape of those tables:
/// canonical Huffman codes built from the dictionary's weights, and three FSE state machines built
/// from its normalised counts. A raw dictionary has no such struct, which is how the two paths
/// stay apart in the type instead of in a flag.
#[derive(Clone)]
pub(crate) struct FormattedDictionary {
    pub(crate) content: alloc::vec::Vec<u8>,
    pub(crate) huff: crate::huff0::huff0_encoder::HuffmanTable,
    pub(crate) huf_repeat: HufRepeat,
    pub(crate) ll: FSETable,
    pub(crate) ml: FSETable,
    pub(crate) of: FSETable,
    pub(crate) ll_repeat: FseRepeat,
    pub(crate) ml_repeat: FseRepeat,
    pub(crate) of_repeat: FseRepeat,
    pub(crate) rep_offsets: [u32; 3],
}

impl FormattedDictionary {
    /// Parse a file whose first four bytes are the dictionary magic.
    ///
    /// Returns `None` when the tables cannot be read. The CLI reports that as a broken dictionary
    /// before it gets here, so a caller passing arbitrary bytes still gets the old raw-content
    /// behaviour rather than a panic from inside a compressor.
    fn parse(raw: &[u8]) -> Option<Self> {
        use crate::blocks::sequence_section::{
            MAX_LITERAL_LENGTH_CODE, MAX_MATCH_LENGTH_CODE, MAX_OFFSET_CODE,
        };
        use crate::decoding::dictionary::Dictionary;

        let dictionary = Dictionary::decode_dict(raw).ok()?;

        let weights = dictionary.huf.table.encoder_weights();
        // `ZSTD_loadCEntropy`: the table is valid only when it describes all 255 symbols and none
        // of the weights is zero. Anything less has to be validated against a block.
        let huf_repeat = if weights.len() == 256 && weights.iter().all(|&weight| weight != 0) {
            HufRepeat::Valid
        } else {
            HufRepeat::Check
        };
        let huff = crate::huff0::huff0_encoder::HuffmanTable::build_from_weights(&weights);

        let ll = build_table_from_probabilities(
            &dictionary.fse.literal_lengths.symbol_probabilities,
            dictionary.fse.literal_lengths.accuracy_log,
        );
        let ml = build_table_from_probabilities(
            &dictionary.fse.match_lengths.symbol_probabilities,
            dictionary.fse.match_lengths.accuracy_log,
        );
        let of = build_table_from_probabilities(
            &dictionary.fse.offsets.symbol_probabilities,
            dictionary.fse.offsets.accuracy_log,
        );

        let ll_repeat = repeat_mode(
            &dictionary.fse.literal_lengths.symbol_probabilities,
            MAX_LITERAL_LENGTH_CODE,
        );
        let ml_repeat = repeat_mode(
            &dictionary.fse.match_lengths.symbol_probabilities,
            MAX_MATCH_LENGTH_CODE,
        );
        // `ZSTD_loadCEntropy` uses the largest offset the dictionary content can demand, not the
        // format's maximum: `highbit32(dictContentSize + 128 KB)` (the 128 KB is a block), capped
        // at `MaxOff`. A table that covers that code is `Valid` even if it stops short of 31.
        let content_size = dictionary.dict_content.len() as u64;
        let offcode_max = if content_size <= u32::MAX as u64 - 128 * 1024 {
            let max_offset = (content_size as u32) + 128 * 1024;
            31 - max_offset.leading_zeros()
        } else {
            u32::from(MAX_OFFSET_CODE)
        };
        let of_repeat = repeat_mode(
            &dictionary.fse.offsets.symbol_probabilities,
            (offcode_max as u8).min(MAX_OFFSET_CODE),
        );

        Some(Self {
            content: dictionary.dict_content,
            huff,
            huf_repeat,
            ll,
            ml,
            of,
            ll_repeat,
            ml_repeat,
            of_repeat,
            rep_offsets: dictionary.offset_hist,
        })
    }
}

/// `ZSTD_dictNCountRepeat`: the table is valid only when every symbol up to `max_symbol_value`
/// has a non-zero normalised count.
fn repeat_mode(probabilities: &[i32], max_symbol_value: u8) -> FseRepeat {
    if probabilities.len() <= max_symbol_value as usize {
        return FseRepeat::Check;
    }
    if probabilities[..=max_symbol_value as usize]
        .iter()
        .all(|&probability| probability != 0)
    {
        FseRepeat::Valid
    } else {
        FseRepeat::Check
    }
}

pub(crate) struct CompressState<M: Matcher> {
    pub(crate) matcher: M,
    /// What the matcher was configured with. Held here rather than recomputed in `compress` so a
    /// caller that chose parameters by source size keeps them across a reuse of the compressor.
    pub(crate) parameters: crate::encoding::parameters::CompressionParameters,
    pub(crate) last_huff_table: Option<crate::huff0::huff0_encoder::HuffmanTable>,
    /// What the next block may do with `last_huff_table`, in the reference's three states.
    ///
    /// A formatted dictionary can make its table `Valid` before the first block; a table this
    /// frame built is only `Check`. The distinction decides the literal-attempt threshold and
    /// whether the first block may skip the histogram entirely.
    pub(crate) huf_repeat: HufRepeat,
    /// The Huffman table and the three sequence tables of the previous frame, with the
    /// histograms that produced them. A reused compressor that compresses the same statistics
    /// again skips the rebuild; the tables are still written into this frame's block, because a
    /// frame may not refer to another frame's tables. See [`HuffmanFrameCache`] and
    /// [`FseFrameCache`].
    pub(crate) huff_cache: Option<crate::encoding::blocks::compressed::HuffmanFrameCache>,
    pub(crate) fse_cache: [Option<crate::encoding::blocks::compressed::FseFrameCache>; 3],
    pub(crate) fse_tables: FseTables,
    /// Repeat-offset history. Lives for the whole frame and is reset at its start:
    /// the decoder resets it at the frame boundary too.
    pub(crate) rep_offsets: [u32; 3],
    /// What a new job starts its repeat history with. The frame's first job uses the format's
    /// initial `[1, 4, 8]`; a later ZSTDMT job has no valid history (the reference calls
    /// `ZSTD_invalidateRepCodes`), so it starts with zeros and emits full offsets until a match
    /// establishes the first repeat.
    pub(crate) rep_start: [u32; 3],
    /// Literals of the block being written, gathered so the literals section can see
    /// them as one run. Held across blocks: one allocation per frame instead of one per
    /// 128 KiB.
    pub(crate) literals: alloc::vec::Vec<u8>,
    /// Raw sequences of the block being written.
    pub(crate) sequences: alloc::vec::Vec<crate::blocks::sequence_section::Sequence>,
    /// The same sequences as symbols and extra bits.
    pub(crate) codes: alloc::vec::Vec<crate::encoding::blocks::compressed::SeqCode>,
    /// How many bytes the source holds, when the caller promised a number.
    ///
    /// Not a hint: it is what lets the block loop ask for a buffer of the bytes that remain
    /// instead of a full 128 KiB block, and a 172-byte descriptor does not need 128 KiB
    /// allocated and zeroed. `None` means the size is unknown and the loop keeps reading blocks
    /// until the source returns zero, which is the behaviour before this field existed.
    ///
    /// Kept here rather than recomputed at `compress`, so a compressor built with
    /// `with_source_size` and reused later keeps the pledge it was built with - the same reason
    /// `parameters` lives here.
    pub(crate) src_size: Option<u64>,
    /// `ZSTD_c_literalCompressionMode`: whether the literals section may use Huffman at all.
    ///
    /// On by default. `--no-compress-literals` turns it off, and with it the optimal parser's
    /// per-byte pricing - see `PriceModel::set_compressed_literals`.
    pub(crate) compressed_literals: bool,
    /// The bytes that become history before the first block, and which of the reference's two
    /// entry points put them there.
    ///
    /// `ZSTD_loadDictionaryContent` copies either kind into the match state before the first
    /// block, so the first block can already find matches inside it, and the offsets it produces
    /// point into the history. That is the whole reason a dictionary or a patch helps a small
    /// input - the matches exist before the input starts. The two differ in what the frame and the
    /// tables may say about them, and [`History`] keeps that a type rather than a flag.
    pub(crate) history: Option<History>,
    /// The id written into the frame header so a decoder can pick the same dictionary. `None` is a
    /// frame that needs none, which is what a raw-content dictionary carries - it has no id.
    pub(crate) dictionary_id: Option<u32>,
    /// The CDict's `hashLog`, when `-D` built one.
    ///
    /// An attached dictionary's table is wider than the source's (`hashLog + 8` bits for the
    /// short-cache tag), and the two widths can differ: the source row is adjusted for the source
    /// alone while the CDict's row was chosen for the dictionary. Kept here so the matcher can
    /// build the dictionary table at the CDict's width even after `parameters` was narrowed.
    pub(crate) dictionary_table_hash_log: Option<u32>,
    /// The CDict's `chainLog`, for the two-table strategies (`dfast`). Same reasoning as
    /// `dictionary_table_hash_log`: the attached table belongs to the CDict's row, not to the
    /// source-only row the working parameters were narrowed to.
    pub(crate) dictionary_table_chain_log: Option<u32>,
    /// The CDict's whole parameter row, for strategies whose dictionary search is a tree: the
    /// attached tree has to be built at the CDict's widths, not the source-only widths.
    pub(crate) dictionary_parameters: Option<crate::encoding::parameters::CompressionParameters>,
    /// `ZSTD_c_targetCBlockSize`, zero when the parameter is not set.
    ///
    /// A non-zero value asks the block encoder to divide one match pass into blocks whose
    /// compressed size is around this many bytes. The reference does that in its super-block
    /// path; this port does it by choosing partition boundaries in
    /// `blocks::compressed::compress_block_split`.
    pub(crate) target_c_block_size: u32,
    /// The four `ZSTD_c_ldm*` parameters as `--zstd=` named them, zero meaning "derive it".
    ///
    /// Stored rather than applied here because they only mean anything when LDM is on, and
    /// `--long` is what turns it on. `LdmParams::adjust` then fills the zeros exactly as
    /// `ZSTD_ldm_adjustParameters` does.
    pub(crate) ldm_hash_log: u32,
    pub(crate) ldm_min_match: u32,
    pub(crate) ldm_bucket_size_log: u32,
    pub(crate) ldm_hash_rate_log: u32,
    /// How many blocks this frame has already written.
    ///
    /// Only one decision needs it: whether a block is the frame's first, because the reference
    /// refuses to emit an RLE block there (`!zc->isFirstBlock` in `ZSTD_compressBlock_internal`,
    /// `zstd_compress.c`: "we don't want to emit our first block as a RLE even if it qualifies,
    /// because doing so will cause the decoder (cli only) to throw a 'should consume all input'
    /// error"). A 200 000-byte run of one byte showed it: the reference writes a 9-byte compressed
    /// first block and an RLE second block, while taking RLE on both sides of the 128 KiB border
    /// gave a 21-byte frame that decodes to the same bytes and is not the reference's.
    ///
    /// Lives here rather than on `FrameRun` because `compress_fastest` receives the state and not
    /// the frame, and instrumentation builds already have a `block_index` on the frame that must
    /// stay a debug aid.
    pub(crate) blocks_written: u32,
}

/// Everything one ZSTDMT job encoder needs, copied out of a configured frame compressor.
///
/// The frame layout is a function of the input and the parameters, so the per-job encoders are
/// identical except for their slice, their prefix, and whether they are first or last. This
/// snapshot is `Send + Sync` (plain values, no source or drain), which is what lets one configured
/// compressor hand jobs to a worker pool that borrows it without sharing the compressor itself.
pub struct MtJobConfig {
    parameters: crate::encoding::parameters::CompressionParameters,
    compression_level: CompressionLevel,
    src_size: Option<u64>,
    content_checksum: bool,
    content_size: bool,
    mt_job_size: Option<u64>,
    ldm_enabled: bool,
    compressed_literals: bool,
    target_c_block_size: u32,
    ldm_hash_log: u32,
    ldm_min_match: u32,
    ldm_bucket_size_log: u32,
    ldm_hash_rate_log: u32,
    dictionary_id: Option<u32>,
    dictionary_table_hash_log: Option<u32>,
    dictionary_table_chain_log: Option<u32>,
    dictionary_parameters: Option<crate::encoding::parameters::CompressionParameters>,
    window_size: usize,
    ldm: Option<crate::encoding::ldm::LdmParams>,
    history: Option<History>,
}

impl MtJobConfig {
    /// Build a fresh job encoder. `carry_history` is true only for the frame's first job.
    pub fn encoder(
        &self,
        carry_history: bool,
    ) -> FrameCompressor<&'static [u8], alloc::vec::Vec<u8>, MatchGeneratorDriver> {
        let mut job = FrameCompressor::with_parameters(self.parameters, self.src_size);
        job.compression_level = self.compression_level;
        job.content_checksum = self.content_checksum;
        job.content_size = self.content_size;
        job.mt_layout = true;
        job.mt_job_size = self.mt_job_size;
        job.ldm_enabled = self.ldm_enabled;
        job.state.compressed_literals = self.compressed_literals;
        job.state.target_c_block_size = self.target_c_block_size;
        job.state.ldm_hash_log = self.ldm_hash_log;
        job.state.ldm_min_match = self.ldm_min_match;
        job.state.ldm_bucket_size_log = self.ldm_bucket_size_log;
        job.state.ldm_hash_rate_log = self.ldm_hash_rate_log;
        job.state.dictionary_id = self.dictionary_id;
        job.state.dictionary_table_hash_log = self.dictionary_table_hash_log;
        job.state.dictionary_table_chain_log = self.dictionary_table_chain_log;
        job.state.dictionary_parameters = self.dictionary_parameters;
        // The parameters alone cannot express every window `set_window_log`/`--long` can set, so
        // the bytes the matcher actually got are copied rather than recomputed. Do this before
        // `set_ldm`: rebuilding the matcher drops the LDM table, which must be sized for this
        // parameters set.
        job.state.matcher.set_window_size(self.window_size);
        if let Some(ldm) = self.ldm {
            job.state.matcher.set_ldm(Some(ldm));
        }
        job.state
            .matcher
            .set_compressed_literals(self.compressed_literals);
        if carry_history {
            job.state.history = self.history.as_ref().map(|history| match history {
                History::Dictionary(content) => History::Dictionary(content.clone()),
                History::FormattedDictionary(dictionary) => {
                    History::FormattedDictionary(dictionary.clone())
                }
                History::Prefix(content) => History::Prefix(content.clone()),
            });
        }
        job.set_drain(alloc::vec::Vec::new());
        job
    }
}

impl<R: Read, W: Write> FrameCompressor<R, W, MatchGeneratorDriver> {
    /// Create a new `FrameCompressor`
    pub fn new(compression_level: CompressionLevel) -> Self {
        let parameters =
            crate::encoding::parameters::CompressionParameters::from_level(compression_level);
        Self {
            uncompressed_data: None,
            compressed_data: None,
            compression_level,
            state: CompressState {
                matcher: MatchGeneratorDriver::new(
                    crate::encoding::match_generator::SLICE_SIZE,
                    // The window comes from the parameter table now, so a caller that overrides
                    // parameters gets one consistent set rather than a level's window with
                    // something else's search.
                    parameters.window_blocks,
                ),
                parameters,
                last_huff_table: None,
                huf_repeat: HufRepeat::None,
                huff_cache: None,
                fse_cache: [None, None, None],
                fse_tables: FseTables::new(),
                rep_offsets: super::offset_history::INITIAL_REP_OFFSETS,
                rep_start: super::offset_history::INITIAL_REP_OFFSETS,
                literals: alloc::vec::Vec::new(),
                sequences: alloc::vec::Vec::new(),
                codes: alloc::vec::Vec::new(),
                src_size: None,
                compressed_literals: true,
                history: None,
                dictionary_id: None,
                dictionary_table_hash_log: None,
                dictionary_table_chain_log: None,
                dictionary_parameters: None,
                blocks_written: 0,
                target_c_block_size: 0,
                ldm_hash_log: 0,
                ldm_min_match: 0,
                ldm_bucket_size_log: 0,
                ldm_hash_rate_log: 0,
            },
            hasher: XxHash64::with_seed(0),
            content_checksum: true,
            content_size: true,
            mt_layout: false,
            mt_job_size: None,
            ldm_enabled: false,
            frame: FrameRun::default(),
        }
    }

    /// Like [`Self::new`], but with the match window sized in 128 KiB blocks.
    ///
    /// The window decides how far back a match may point. Two blocks are the default;
    /// one block is cheaper and faster but cannot refer to the previous block at all,
    /// which costs several percent on text; four blocks buy a fraction of a percent
    /// for roughly double the time. The frame header describes the window this
    /// produces, so the decoder allocates exactly that much.
    ///
    /// Panics if `blocks` is zero or above [`MAX_WINDOW_BLOCKS`].
    pub fn with_window_blocks(compression_level: CompressionLevel, blocks: usize) -> Self {
        assert!(
            (1..=MAX_WINDOW_BLOCKS).contains(&blocks),
            "window blocks must be between 1 and {max}, got {blocks}",
            max = MAX_WINDOW_BLOCKS,
            blocks = blocks
        );
        let mut compressor = Self::new(compression_level);
        compressor.state.matcher.set_window_blocks(blocks);
        compressor.state.parameters.window_blocks = blocks;
        compressor
    }

    /// Give the matcher the window the parameter row asks for.
    ///
    /// The row states a `windowLog`; the matcher takes bytes, and two things about the row must hold
    /// at once:
    ///
    /// - `window_blocks` is how much history was allocated for this source, and it is what every
    ///   level has always used. `window_log` on a named level is *not* the window - it is the row's
    ///   value and the chain's `lowLimit` reads it - so the window must not be derived from it;
    /// - below one block the block count cannot express the window at all. `--size-hint` 4096 asks
    ///   for `windowLog` 12, and `window_blocks` answers one block, 128 KiB.
    ///
    /// So the count stays authoritative where it can express the row - that is, whenever the row
    /// asks for a block or more - and the row's `windowLog` is used only in the narrow case it was
    /// written for. Measured: everything at 128 KiB and above keeps its exact bytes.
    fn set_matcher_window(
        matcher: &mut MatchGeneratorDriver,
        parameters: &crate::encoding::parameters::CompressionParameters,
    ) {
        let blocks_window = parameters
            .window_blocks
            .max(1)
            .saturating_mul(SLICE_SIZE)
            .min(MAX_WINDOW_BLOCKS * SLICE_SIZE);
        let row_window = 1usize
            .checked_shl(parameters.window_log)
            .unwrap_or(usize::MAX);
        let bytes = if row_window < SLICE_SIZE {
            row_window
        } else {
            blocks_window
        };
        matcher.set_window_size(bytes);
    }

    /// Build a compressor from explicit parameters rather than from a level.
    ///
    /// The parameters are what `paramgrill` searches over: every field of
    /// [`CompressionParameters`] is settable, so a caller can name a `windowLog`, a `chainLog` and a
    /// strategy that no level in the table produces. `src_size` is the pledge described on
    /// [`Self::with_source_size`] - `None` keeps the unknown-size path.
    ///
    /// The window comes from `parameters.window_log`, in bytes, so a caller can name a window below
    /// one 128 KiB block - which is what `--size-hint` does when it narrows the source. The block
    /// size follows the window (`min(128 KiB, window)`), because a decoder rejects a block wider than
    /// the window the header declares.
    pub fn with_parameters(
        parameters: crate::encoding::parameters::CompressionParameters,
        src_size: Option<u64>,
    ) -> Self {
        let mut compressor = Self::new(CompressionLevel::Numeric(
            crate::encoding::NumericLevel::new(9).expect("level 9 is in range"),
        ));
        Self::set_matcher_window(&mut compressor.state.matcher, &parameters);
        compressor.state.parameters = parameters;
        compressor.state.src_size = src_size;
        compressor
    }

    /// Snapshot of everything a ZSTDMT job needs from this compressor.
    ///
    /// A job encoder must not borrow the frame compressor: the CLI's compressor owns a non-`Sync`
    /// source handle, while a snapshot is plain values and can be shared by worker threads.
    pub fn mt_job_config(&self) -> MtJobConfig {
        MtJobConfig {
            parameters: self.state.parameters,
            compression_level: self.compression_level,
            src_size: self.state.src_size,
            content_checksum: self.content_checksum,
            content_size: self.content_size,
            mt_job_size: self.mt_job_size,
            ldm_enabled: self.ldm_enabled,
            compressed_literals: self.state.compressed_literals,
            target_c_block_size: self.state.target_c_block_size,
            ldm_hash_log: self.state.ldm_hash_log,
            ldm_min_match: self.state.ldm_min_match,
            ldm_bucket_size_log: self.state.ldm_bucket_size_log,
            ldm_hash_rate_log: self.state.ldm_hash_rate_log,
            dictionary_id: self.state.dictionary_id,
            dictionary_table_hash_log: self.state.dictionary_table_hash_log,
            dictionary_table_chain_log: self.state.dictionary_table_chain_log,
            dictionary_parameters: self.state.dictionary_parameters,
            window_size: self.state.matcher.window_size() as usize,
            ldm: self.state.matcher.ldm_params(),
            history: self.state.history.as_ref().map(|history| match history {
                History::Dictionary(content) => History::Dictionary(content.clone()),
                History::FormattedDictionary(dictionary) => {
                    History::FormattedDictionary(dictionary.clone())
                }
                History::Prefix(content) => History::Prefix(content.clone()),
            }),
        }
    }

    /// A fresh encoder for one ZSTDMT job of the frame this compressor is configured for.
    ///
    /// The job encoder carries every setting that changes the frame - parameters, level, flags,
    /// exact window, LDM, literal mode, target compressed block size - but none of the match
    /// state: a job starts from the prefix its caller seeds, exactly as the reference's per-job
    /// contexts do. `carry_history` copies the dictionary or prefix (`-D`, `--patch-from`) into
    /// the job; only the frame's first job has any use for it, and the sequential layout applies
    /// it there too.
    ///
    /// The drain is an empty `Vec<u8>`, so [`Self::take_drain`] returns the job's bytes.
    pub fn mt_job_encoder(
        &self,
        carry_history: bool,
    ) -> FrameCompressor<&'static [u8], alloc::vec::Vec<u8>, MatchGeneratorDriver> {
        self.mt_job_config().encoder(carry_history)
    }

    /// Like [`Self::new`], but told how many bytes the source will produce.
    ///
    /// The size selects a parameter row the way the reference's `ZSTD_defaultCParameters` does:
    /// a 1.5 KB descriptor and a 13.9 MB book want different minimum match lengths, and using one
    /// row for both is what made small frames 7 % worse than the reference while large ones came
    /// out ahead. It also caps the advertised window at the source size, because the decoder sizes
    /// its buffer from the header.
    ///
    /// The size chooses the parameter row and the frame's advertised window. It is not allowed to
    /// truncate the source: `try_compress` is the reference's one-shot `End`, and the reference
    /// replaces the pledge with the input size it was actually given (scenario A/C in
    /// `scripts/reference/pledge.c`). The header therefore states the real length, while the
    /// parameters remain the ones chosen here - a source that differs from the pledge gets the
    /// row and window of the pledged size, not of its own. The exact-size rule still applies to
    /// the streaming API, where `Continue`/`Flush` establish the pledge before the total is known.
    pub fn with_source_size(compression_level: CompressionLevel, src_size: u64) -> Self {
        let parameters = crate::encoding::parameters::CompressionParameters::for_size(
            compression_level,
            Some(src_size),
        );
        let mut compressor = Self::new(compression_level);
        Self::set_matcher_window(&mut compressor.state.matcher, &parameters);
        compressor.state.parameters = parameters;
        compressor.state.src_size = Some(src_size);
        compressor
    }

    /// `ZSTD_c_srcSizeHint`: choose parameters for a size the source may have, without pledging it.
    ///
    /// The reference reads the hint in `ZSTD_getCParamsFromCCtxParams` only when the real size is
    /// `ZSTD_CONTENTSIZE_UNKNOWN`, and uses it for the parameter row alone - the frame header still
    /// says the size is unknown, and the block loop still reads until end of file. So this rebuilds
    /// the row from the hint and leaves `src_size` untouched; doing it the other way round would
    /// write a size into the header that nobody measured.
    pub fn set_size_hint(&mut self, hint: u64) {
        if self.state.src_size.is_some() {
            // `srcSizeHint == ZSTD_CONTENTSIZE_UNKNOWN` is the reference's condition; a pledged size
            // makes the hint irrelevant, and honouring it here would choose a row for a size the
            // frame does not have.
            return;
        }
        let parameters = crate::encoding::parameters::CompressionParameters::for_size(
            self.compression_level,
            Some(hint),
        );
        Self::set_matcher_window(&mut self.state.matcher, &parameters);
        self.state.parameters = parameters;
    }

    /// The parameters this compressor will use.
    ///
    /// A caller that measures many blocks with one compressor needs them: `paramgrill` reports the
    /// set it measured, and re-deriving it from the level would describe a different row.
    pub fn parameters(&self) -> &crate::encoding::parameters::CompressionParameters {
        &self.state.parameters
    }

    /// `ZSTD_c_checksumFlag`: whether the frame ends with the XXH64 checksum.
    ///
    /// On by default, as in the reference; `--no-check` turns it off and the frame is then
    /// byte-identical to the reference's no-checksum frame - the header's flag byte and the
    /// trailing word are the only difference.
    pub fn set_content_checksum(&mut self, enabled: bool) {
        self.content_checksum = enabled;
    }

    /// `ZSTD_c_contentSizeFlag`: whether the frame header states the source size.
    ///
    /// On by default. `--no-content-size` clears it, and the header then carries no size field -
    /// which also turns `singleSegment` off, because a frame that will not state its size cannot
    /// claim the window *is* the content.
    pub fn set_content_size(&mut self, enabled: bool) {
        self.content_size = enabled;
    }

    /// Apply `--zstd=` to the matched parameters, then rebuild the match window from them.
    ///
    /// The row was already chosen for the source by the constructor, which is the reference's
    /// first step; [`CompressionParameters::with_overrides`] does the remaining two, the override
    /// and the second `ZSTD_adjustCParams_internal`. The matcher is rebuilt here rather than at
    /// the next frame because `-vvvv` prints the result before any block is encoded.
    pub fn set_compression_parameter_overrides(
        &mut self,
        overrides: &crate::encoding::parameters::CompressionParameterOverrides,
    ) {
        let parameters = self
            .state
            .parameters
            .with_overrides(overrides, self.state.src_size);
        Self::set_matcher_window(&mut self.state.matcher, &parameters);
        self.state.parameters = parameters;
    }

    /// The four `ZSTD_c_ldm*` parameters `--zstd=` can name, zero meaning "derive it".
    ///
    /// They take effect when `--long` turns LDM on; setting them without it is what the reference
    /// does too - the values are stored in the prefs and never reach a matcher that is off.
    pub fn set_ldm_parameters(
        &mut self,
        hash_log: u32,
        min_match: u32,
        bucket_size_log: u32,
        hash_rate_log: u32,
    ) {
        self.state.ldm_hash_log = hash_log;
        self.state.ldm_min_match = min_match;
        self.state.ldm_bucket_size_log = bucket_size_log;
        self.state.ldm_hash_rate_log = hash_rate_log;
    }

    /// `ZSTD_c_targetCBlockSize`: aim for compressed blocks of about `target` bytes.
    ///
    /// Zero turns the behaviour off. The value is the user's; the reference's floor and ceiling
    /// are checked by the CLI before this is called.
    pub fn set_target_c_block_size(&mut self, target: u32) {
        self.state.target_c_block_size = target;
    }

    /// `--long=N`: turn the reference's long-distance matcher on with a window of `2^N` bytes.
    ///
    /// What the reference does for this flag is three things (`zstdcli.c:1155`): set
    /// `windowLog = N`, set `ldmFlag = 1`, and raise the level ceiling as `--ultra` does. The
    /// ceiling is the caller's business; this sets the window on the frame *and* on the matcher -
    /// they must agree, or the matcher emits an offset the declared window cannot express - and
    /// derives the LDM parameters from the strategy the way `ZSTD_ldm_adjustParameters` does.
    ///
    /// One thing is still refused rather than approximated: a window above
    /// [`crate::encoding::match_generator::MAX_WINDOW_BLOCKS`] blocks, because the matcher cannot
    /// build one and clamping it would advertise a window the search cannot fill. Every strategy
    /// takes the flag: below `btlazy2` the long matches are cut into literal segments and stored
    /// verbatim, and from `btopt` up they are offered to the optimal parser as candidates
    /// (`OptLdm`), which is the reference's `ms->ldmSeqStore`.
    pub fn set_long_distance_matching(&mut self, window_log: u32) {
        // The window is clamped to the source, as the reference clamps it. `--long=N` is
        // `ZSTD_c_windowLog = N` plus `ZSTD_c_enableLongDistanceMatching = 1`, and
        // `ZSTD_getCParamsFromCCtxParams` raises the *default* to `ZSTD_LDM_DEFAULT_WINDOW_LOG`
        // (27) only when the caller named no window; the explicit `N` wins. Then
        // `ZSTD_adjustCParams_internal` does `if (cPar.windowLog > srcLog) cPar.windowLog = srcLog`
        // with `srcLog = MAX(ZSTD_HASHLOG_MIN, highbit32(srcSize - 1) + 1)`, and finally raises it
        // to `ZSTD_WINDOWLOG_ABSOLUTEMIN` (10). So `--long=18` on a 10 KiB file is a 14-bit
        // window on both sides, and on a 65 KiB file a 17-bit one.
        //
        // The floor used to be 17 here, because the matcher's window was expressed as a whole
        // number of 128 KiB blocks. That made three *other* parameters disagree with the
        // reference on every source under 128 KiB: `hashLog` was capped at 18 instead of 15, the
        // row finder was switched on (`windowLog > 14`) when the reference leaves it off, and the
        // optimal parser's block splitter was switched on (`windowLog >= 17`) when the reference
        // leaves that off too. Measured at level 19 on 10 KiB: the reference's frame with
        // `--long=18` is `6676c9b5`, byte-identical to its frame without the flag, while this
        // port's was `f1240a66` - the whole difference being the 17-bit window.
        let history = self
            .state
            .history
            .as_ref()
            .map_or(0u64, |history| match history {
                History::Dictionary(content) | History::Prefix(content) => content.len() as u64,
                History::FormattedDictionary(dictionary) => dictionary.content.len() as u64,
            });
        let effective_window_log = match self.state.src_size {
            Some(size) if size > 0 => {
                const HASH_LOG_MIN: u32 = 6;
                const WINDOW_LOG_ABSOLUTEMIN: u32 = 10;
                // `ZSTD_adjustCParams_internal` measures the size it clamps against as
                // `srcSize + dictSize`, not the source alone. A `--patch-from` dictionary larger
                // than its source is exactly where the difference shows: a 1 MiB source against a
                // 2 MiB prefix resolves a 21-bit window, and measuring the source alone shrank it
                // to 20 bits and dropped half the prefix.
                // `size - 1` is zero for a one-byte source, and `ilog2(0)` panics: measured as a
                // crash on `determinism/basic.sh`'s `g1` file with `--long`.
                let size = size.saturating_add(history);
                let src_log = if size < (1u64 << HASH_LOG_MIN) {
                    HASH_LOG_MIN
                } else {
                    (size - 1).ilog2() + 1
                };
                window_log.min(src_log).max(WINDOW_LOG_ABSOLUTEMIN)
            }
            _ => window_log,
        };
        // Refused rather than silently weaker: the matcher cannot build a window above its block
        // array, and clamping that would advertise a window the search cannot fill.
        let blocks = if effective_window_log >= 17 {
            1usize << (effective_window_log - 17)
        } else {
            1
        };
        assert!(
            blocks <= crate::encoding::match_generator::MAX_WINDOW_BLOCKS,
            "--long={effective_window_log} needs a {blocks}-block window, and the matcher builds at most {} \
             (window log {})",
            crate::encoding::match_generator::MAX_WINDOW_BLOCKS,
            17 + crate::encoding::match_generator::MAX_WINDOW_BLOCKS.trailing_zeros(),
        );
        // Every strategy takes the flag, as the reference does: `ZSTD_ldm_blockCompress` has one
        // path below `btopt` (cut the block at each long match and store the match verbatim) and one
        // from `btopt` up (set `ms->ldmSeqStore` and let the optimal parser price the candidates).
        // The window is *not* required to be narrower than the source either; when it covers the
        // source the matcher still runs, and on compressible input its frame still differs from the
        // one without the flag - measured at level 1 on 10 KiB: `c64b5f51` without and `ff6cd15b`
        // with. Only the strategies and the sizes that were measured against the reference are
        // claimed here; the known corner is the optimal parser on a source larger than the window,
        // where the reference's streaming window is non-contiguous and this port's is not (see
        // `docs/ldm-parity.md`).

        self.state.parameters.window_blocks = blocks;
        // The window is not the only parameter `--long` moves. The reference re-runs
        // `ZSTD_adjustCParams_internal` after the window is set by hand, and that pass shrinks
        // `hashLog` to at most `windowLog + 1` and `chainLog` to the window; without it the row
        // table stays sized for the window the level would have had, which is a real difference
        // and not a memory one - see
        // [`crate::encoding::parameters::CompressionParameters::with_window_log`].
        let dict_size = self
            .state
            .history
            .as_ref()
            .map_or(0, |history| match history {
                History::Dictionary(content) | History::Prefix(content) => content.len(),
                History::FormattedDictionary(dictionary) => dictionary.content.len(),
            });
        self.state.parameters = self
            .state
            .parameters
            .with_window_log_and_dict(effective_window_log, dict_size);
        self.state.parameters.window_log = effective_window_log;
        self.state
            .matcher
            .set_window_size(1usize << effective_window_log);

        self.install_ldm_params(effective_window_log);
        self.ldm_enabled = true;
    }

    /// Derive the LDM parameters for `window_log` and hand them to the matcher.
    ///
    /// Re-run after a window change as well: `set_window_size` may rebuild the matcher, and a
    /// rebuilt matcher has no LDM state. The reference re-derives them from the final window too
    /// (`ZSTD_ldm_adjustParameters` reads `cParams.windowLog`), so this is the same rule in the
    /// same place rather than a restore of stale numbers.
    fn install_ldm_params(&mut self, window_log: u32) {
        let mut ldm = crate::encoding::ldm::LdmParams::new(window_log);
        ldm.hash_log = self.state.ldm_hash_log;
        ldm.min_match_length = self.state.ldm_min_match;
        ldm.bucket_size_log = self.state.ldm_bucket_size_log;
        ldm.hash_rate_log = self.state.ldm_hash_rate_log;
        ldm.adjust(self.state.parameters.strategy.reference_id());
        self.state.matcher.set_ldm(Some(ldm));
    }

    /// Turn the long-distance matcher off again, which is the reference's default.
    pub fn clear_long_distance_matching(&mut self) {
        self.ldm_enabled = false;
        self.state.matcher.set_ldm(None);
    }

    /// `-D` on a run that compresses: the dictionary's content and the id to write into the header.
    ///
    /// `id` is `None` for a raw-content dictionary, which has no id to name - the reference writes
    /// no dictionary field for one either, and the decoder then needs the bytes supplied by hand.
    /// This is `ZSTD_CCtx_loadDictionary`, not `ZSTD_CCtx_refPrefix`: a *formatted* dictionary is
    /// allowed to contribute entropy tables as well as content. The CLI resolves the file and
    /// passes the content here; the table load is the dictionary path's to grow, and until it
    /// exists a formatted dictionary contributes its content only - the same bytes as before.
    pub fn set_dictionary(&mut self, content: alloc::vec::Vec<u8>, id: Option<u32>) {
        // `ZSTD_dct_auto`: the magic selects the full-dictionary path, where the file also carries
        // entropy tables and repeat offsets. A file without it is raw content and keeps the old
        // path exactly - no tables, the format's initial repeat offsets, and no id.
        if content.starts_with(&crate::decoding::dictionary::MAGIC_NUM) {
            let parsed = FormattedDictionary::parse(&content);
            if let Some(dictionary) = parsed {
                let dict_size = content.len();
                self.state.history = Some(History::FormattedDictionary(dictionary));
                self.state.dictionary_id = id;
                self.recompute_parameters_for_dictionary(dict_size);
                return;
            }
        }
        let dict_size = content.len();
        self.state.history = Some(History::Dictionary(content));
        self.state.dictionary_id = id;
        self.recompute_parameters_for_dictionary(dict_size);
    }

    /// Re-run `ZSTD_getCParamsFromCCtxParams` now that a dictionary is attached.
    ///
    /// The reference measures the row against `srcSize + dictSize` (`ZSTD_getCParamRowSize`) and
    /// then clamps the window and tables against the dictionary's own size
    /// (`ZSTD_adjustCParams_internal`). Building the compressor before `-D` is known had already
    /// chosen the row for the source alone: a 409-byte file got `wlog=10`, while the reference's
    /// 409 bytes plus a 51 KiB dictionary get `wlog=16` and a different table row. That is not a
    /// memory-only difference - the search reaches a different part of the dictionary and the
    /// frame differs from the first sequence.
    fn recompute_parameters_for_dictionary(&mut self, dict_size: usize) {
        let Some(src_size) = self.state.src_size else {
            return;
        };
        let total = src_size.saturating_add(dict_size as u64);
        let outer = crate::encoding::parameters::CompressionParameters::for_size(
            self.compression_level,
            Some(total),
        );
        // `ZSTD_createCDict` resolves its row with `srcSizeHint` unknown and `+ 500` added to the
        // dictionary size (`ZSTD_getCParamRowSize`, `ZSTD_cpm_createCDict`). For a source small
        // enough to attach, the two rows coincide; for a larger source they do not, and the copy
        // path uses the CDict's widths, not the source+dict sum's.
        let dict_row = crate::encoding::parameters::CompressionParameters::for_size(
            self.compression_level,
            Some(dict_size as u64 + 500),
        );
        // `ZSTD_shouldAttachDict`: below the strategy's cutoff the reference does not copy the
        // CDict's tables; it points the working context at the CDict's match state and adjusts the
        // source's own parameters for the source alone (`ZSTD_cpm_attachDict`). Above it, the
        // tables are copied and the ordinary `srcSize + dictSize` row governs.
        // The cutoffs are the reference's `attachDictSizeCutoffs` for the strategies wired to an
        // attached search here: `fast` 8 KiB, `dfast` 16 KiB, `btultra2` 8 KiB. The tree path
        // (`btultra`/`btopt`/`btultra2`) is searched as `btultra_dictMatchState` by the reference:
        // `btultra2` has no `dictMatchState` block compressor of its own, and its extra seeding
        // pass requires "no dictionary", so it never runs on these frames.
        let attach = match outer.strategy {
            crate::encoding::parameters::Strategy::Fast => src_size <= 8 * 1024,
            crate::encoding::parameters::Strategy::DFast => src_size <= 16 * 1024,
            crate::encoding::parameters::Strategy::BtUltra2 => src_size <= 8 * 1024,
            _ => false,
        };
        let parameters = if attach {
            if outer.strategy.uses_bt_tree() {
                // Start from the source's own row for the table widths, then take the numbers
                // `ZSTD_adjustCParams_internal` does not touch from the CDict row: `searchLog`,
                // `minMatch`, `targetLength` and the strategy. The attached example (409 bytes,
                // level 19) is hashLog/chainLog/windowLog 11/11/10 from the source row against
                // 17/17/16 on the CDict; using the source row for those would have shrunk the
                // dictionary's table too.
                let mut parameters =
                    crate::encoding::parameters::CompressionParameters::for_size_attached_dictionary(
                        self.compression_level,
                        src_size,
                    );
                parameters.search_log = dict_row.search_log;
                parameters.min_match = dict_row.min_match;
                parameters.target_length = dict_row.target_length;
                parameters
            } else {
                let mut parameters =
                    crate::encoding::parameters::CompressionParameters::for_size_attached_dictionary(
                        self.compression_level,
                        src_size,
                    );
                // `ZSTD_adjustCParams_internal` adjusts the window and table widths, not
                // `minMatch`; that number comes from the CDict's row (the dictionary-size row),
                // which is the outer one. On a 409-byte source the source-only row says 5 and the
                // CDict says 6, and the reference searches with 6.
                parameters.min_match = dict_row.min_match;
                parameters
            }
        } else {
            // `ZSTD_resetCCtx_byCopyingCDict`: the working tables keep the CDict's row (chosen for
            // the dictionary's size), and only `windowLog` is taken from the source+dict row.
            let mut parameters = dict_row;
            parameters.window_log = outer.window_log;
            parameters.window_blocks = outer.window_blocks;
            parameters
        };
        self.state.dictionary_table_hash_log = attach.then_some(dict_row.hash_log.unwrap_or(0));
        self.state.dictionary_table_chain_log = attach.then_some(dict_row.chain_log.unwrap_or(0));
        self.state.dictionary_parameters = attach.then_some(dict_row);
        Self::set_matcher_window(&mut self.state.matcher, &parameters);
        self.state.parameters = parameters;
    }

    /// `ZSTD_CCtx_refPrefix`: the bytes are history, verbatim.
    ///
    /// `--patch-from` is the CLI's caller. The reference takes the file as it stands - a
    /// formatted dictionary's header included, because there is no parsing step in `refPrefix` -
    /// writes no dictionary id into the frame, and does not load any table from it. Splitting
    /// this from [`Self::set_dictionary`] keeps those three promises in the type instead of in a
    /// boolean that the next caller would have to remember to set.
    pub fn set_prefix(&mut self, content: alloc::vec::Vec<u8>) {
        self.state.history = Some(History::Prefix(content));
        // `ZSTD_CCtx_refPrefix` clears every dictionary the context had; the id is part of that.
        self.state.dictionary_id = None;
        self.state.dictionary_table_hash_log = None;
        self.state.dictionary_table_chain_log = None;
        self.state.dictionary_parameters = None;
    }

    /// The window a patch reader needs, in bytes, from the reference's `windowLog`.
    ///
    /// `FIO_adjustParamsForPatchFromMode` computes the window from the *source* size, not from
    /// the patch: the history is only useful to the extent the source can reach back into it.
    /// The matcher takes bytes while the parameter row and the frame header take the exponent, so
    /// both are set here, and `ZSTD_adjustCParams_internal`'s hash/chain shrink is applied through
    /// [`CompressionParameters::with_window_log`] for the same reason `--long` applies it.
    ///
    /// Unlike [`Self::set_long_distance_matching`] this accepts a window below one 128 KiB block:
    /// `ZSTD_WINDOWLOG_MIN` is 10, and a 50 KB source after `--patch-from` gets a 64 KiB window,
    /// not the matcher's block size.
    pub fn set_window_log(&mut self, window_log: u32) {
        let window_log = window_log.clamp(10, 31);
        self.state.matcher.set_window_size(1usize << window_log);
        if self.ldm_enabled {
            self.install_ldm_params(window_log);
        }
        let dict_size = self
            .state
            .history
            .as_ref()
            .map_or(0, |history| match history {
                History::Dictionary(content) | History::Prefix(content) => content.len(),
                History::FormattedDictionary(dictionary) => dictionary.content.len(),
            });
        self.state.parameters = self
            .state
            .parameters
            .with_window_log_and_dict(window_log, dict_size);
        // `with_window_log` keeps a named level's row untouched when it carries no `hashLog`;
        // the exponent is still the caller's, and the frame header reads the matcher, so the
        // field has to say the same thing either way.
        self.state.parameters.window_log = window_log;
    }

    /// `ZSTD_c_useRowMatchFinder`: force the row finder on or off, or leave the row's answer.
    ///
    /// Takes effect on the next [`Self::compress`]: `try_compress` rebuilds the search structures
    /// from these parameters at the start of every frame, so a caller that sets this before
    /// compressing gets it, exactly as `set_window_blocks` does.
    pub fn set_row_match_finder(&mut self, mode: Option<bool>) {
        self.state.parameters = self.state.parameters.with_row_match_finder(mode);
    }

    /// `ZSTD_c_literalCompressionMode == ZSTD_ps_disable`: `--no-compress-literals`.
    ///
    /// Reaches two places, and both are needed for the frame to match: the literals section, which
    /// then writes the raw form, and the optimal parser's price model, which prices a literal at
    /// eight bits instead of by frequency. Pricing raw literals by frequency would pick different
    /// matches and produce a different frame with the same literals section type.
    pub fn set_literal_compression(&mut self, enabled: bool) {
        self.state.compressed_literals = enabled;
        self.state.matcher.set_compressed_literals(enabled);
    }

    /// The size the current frame was pledged, if any.
    ///
    /// The streaming API needs this to apply the reference's rule: a first `End` replaces the
    /// pledge with its own input size, while a stream already initialized by a `Continue`/`Flush`
    /// must match the original pledge exactly when `End` arrives.
    pub(crate) fn pledged_size(&self) -> Option<u64> {
        self.state.src_size
    }

    /// The pledge for the *next* source, when one compressor is reused across sources of different
    /// lengths.
    ///
    /// [`Self::with_source_size`] fixes the pledge for the frame the compressor was built for. A
    /// benchmark over blocks of different lengths reuses the compressor and changes the pledge per
    /// block, which is what the reference does with one `ZSTD_CCtx` and
    /// `ZSTD_CCtx_setPledgedSrcSize`. `None` goes back to the unknown-size path described there.
    pub fn set_source_size(&mut self, src_size: Option<u64>) {
        self.state.src_size = src_size;
    }
}

impl<R: Read, W: Write, M: Matcher> FrameCompressor<R, W, M> {
    /// Create a new `FrameCompressor` with a custom matching algorithm implementation
    pub fn new_with_matcher(matcher: M, compression_level: CompressionLevel) -> Self {
        Self {
            uncompressed_data: None,
            compressed_data: None,
            state: CompressState {
                matcher,
                parameters: crate::encoding::parameters::CompressionParameters::from_level(
                    compression_level,
                ),
                last_huff_table: None,
                huf_repeat: HufRepeat::None,
                huff_cache: None,
                fse_cache: [None, None, None],
                fse_tables: FseTables::new(),
                rep_offsets: super::offset_history::INITIAL_REP_OFFSETS,
                rep_start: super::offset_history::INITIAL_REP_OFFSETS,
                literals: alloc::vec::Vec::new(),
                sequences: alloc::vec::Vec::new(),
                codes: alloc::vec::Vec::new(),
                src_size: None,
                compressed_literals: true,
                history: None,
                dictionary_id: None,
                dictionary_table_hash_log: None,
                dictionary_table_chain_log: None,
                dictionary_parameters: None,
                blocks_written: 0,
                target_c_block_size: 0,
                ldm_hash_log: 0,
                ldm_min_match: 0,
                ldm_bucket_size_log: 0,
                ldm_hash_rate_log: 0,
            },
            compression_level,
            hasher: XxHash64::with_seed(0),
            content_checksum: true,
            content_size: true,
            mt_layout: false,
            mt_job_size: None,
            ldm_enabled: false,
            frame: FrameRun::default(),
        }
    }

    /// Before calling [FrameCompressor::compress] you need to set the source.
    ///
    /// This is the data that is compressed and written into the drain.
    pub fn set_source(&mut self, uncompressed_data: R) -> Option<R> {
        self.uncompressed_data.replace(uncompressed_data)
    }

    /// Before calling [FrameCompressor::compress] you need to set the drain.
    ///
    /// As the compressor compresses data, the drain serves as a place for the output to be writte.
    pub fn set_drain(&mut self, compressed_data: W) -> Option<W> {
        self.compressed_data.replace(compressed_data)
    }

    /// Lay the frame out the way `ZSTDMT` does: slice the source into jobs, compress each with its
    /// own entropy state and with the previous job's tail as a prefix, and splice the blocks into
    /// one frame.
    ///
    /// Off by default, so a caller that says nothing keeps the single-frame layout this crate has
    /// always written. The CLI turns it on for the reference's default and for every `-T#` above
    /// zero, and leaves it off for `--single-thread`.
    pub fn set_mt_layout(&mut self, enabled: bool) {
        self.mt_layout = enabled;
    }

    /// `-B`/`--jobsize`: the target number of source bytes per job, before the reference's
    /// `[512 KiB, 1 GiB]` clamp. Zero means "derive it" and is the same as not calling this.
    pub fn set_job_size(&mut self, size: u64) {
        self.mt_job_size = if size == 0 { None } else { Some(size) };
    }

    /// Whether this frame ends with the XXH64 content checksum.
    ///
    /// A caller that computes the checksum for a last job (see [`Self::try_compress_mt_job`]) can
    /// ask first and skip the hash when the frame does not carry one.
    pub fn content_checksum_enabled(&self) -> bool {
        self.content_checksum
    }

    /// `ZSTDMT_computeTargetJobLog` + `ZSTDMT_computeOverlapSize` for this frame's parameters.
    ///
    /// The result is `(job_size, overlap)`, both in source bytes: the input is cut into jobs of
    /// `job_size` and each later job is handed the previous job's last `overlap` bytes as history.
    /// This is the layout of the frame, a function of the input and the parameters alone - not of
    /// the worker count - which is why a caller that runs the jobs on its own threads can use it.
    pub fn mt_job_plan(&self) -> (usize, usize) {
        self.mt_plan()
    }

    /// `ZSTDMT_computeTargetJobLog` + `ZSTDMT_computeOverlapSize` for this frame's parameters.
    fn mt_plan(&self) -> (usize, usize) {
        let params = &self.state.parameters;
        let window_log = params.window_log;
        let job_log = if self.ldm_enabled {
            let chain_log = params.chain_log.unwrap_or(0);
            let cycle_log = match params.strategy {
                crate::encoding::parameters::Strategy::BtLazy2
                | crate::encoding::parameters::Strategy::BtOpt
                | crate::encoding::parameters::Strategy::BtUltra
                | crate::encoding::parameters::Strategy::BtUltra2 => chain_log.saturating_sub(1),
                _ => chain_log,
            };
            core::cmp::max(21, cycle_log + 3)
        } else {
            core::cmp::max(20, window_log + 2)
        }
        .min(30);
        let mut job_size = self
            .mt_job_size
            .map_or(1usize << job_log, |size| size as usize)
            .clamp(512 * 1024, 1024 * 1024 * 1024);
        let overlap_log_default = match params.strategy {
            crate::encoding::parameters::Strategy::BtUltra2 => 9,
            crate::encoding::parameters::Strategy::BtOpt
            | crate::encoding::parameters::Strategy::BtUltra => 8,
            crate::encoding::parameters::Strategy::BtLazy2
            | crate::encoding::parameters::Strategy::Lazy { .. } => 7,
            _ => 6,
        };
        let overlap_r_log = 9 - overlap_log_default;
        let overlap_log = if self.ldm_enabled {
            core::cmp::min(window_log, job_log.saturating_sub(2)).saturating_sub(overlap_r_log)
        } else if overlap_r_log >= 8 {
            0
        } else {
            window_log.saturating_sub(overlap_r_log)
        };
        let overlap = if overlap_log == 0 {
            0
        } else {
            1usize << overlap_log.min(30)
        };
        // `targetSectionSize < targetPrefixSize` is raised in the reference, not refused.
        if job_size < overlap {
            job_size = overlap;
        }
        (job_size, overlap)
    }

    /// The multithreaded frame, written sequentially.
    ///
    /// The reference creates a job every `targetSectionSize` source bytes, hands each a prefix of
    /// the previous job's tail, compresses it with a fresh context, and concatenates the job
    /// outputs: only the first job's frame header survives, and only the last job writes the last
    /// block. None of that needs threads - the job boundaries are a function of the input and the
    /// parameters - so this walks the jobs in order with the same state machine.
    fn try_compress_mt(&mut self) -> Result<(), crate::encoding::EncodingError> {
        let mut input = alloc::vec::Vec::new();
        self.uncompressed_data
            .as_mut()
            .expect("a source must be set before compressing")
            .read_to_end(&mut input)
            .map_err(crate::encoding::EncodingError::Destination)?;
        let total = input.len();
        // This path owns the whole source before it writes the first header, so it can apply the
        // same one-shot rule as `try_compress_pledged`: the reference's first `End` replaces the
        // pledge with the input size. `None` stays unknown - that is the frame a streaming caller
        // with no size genuinely has, and changing it here would alter every stdin frame.
        if self.state.src_size.is_some() {
            self.state.src_size = Some(total as u64);
        }
        let (job_size, overlap) = self.mt_plan();
        let mut offset = 0usize;
        let mut first = true;
        loop {
            let left = total - offset;
            let len = left.min(job_size);
            let last_job = offset + len == total;
            let prefix = if first || overlap == 0 {
                None
            } else {
                Some(&input[offset - overlap..offset])
            };
            self.state.rep_start = if first {
                super::offset_history::INITIAL_REP_OFFSETS
            } else {
                [0, 0, 0]
            };
            self.begin_job(first, prefix, first)?;
            self.frame.stream_mode = true;
            self.frame.job_is_last = last_job;
            self.frame.remaining = Some(len as u64);
            if len != 0 {
                let mut position = 0usize;
                while let Some((block, last_block)) = self.read_block_from(
                    true,
                    true,
                    Some(&input[offset..offset + len]),
                    &mut position,
                )? {
                    if self.encode_block(block, last_block)? {
                        break;
                    }
                }
            } else if last_job {
                // The reference's `ZSTD_writeLastEmptyBlock`: a frame whose source ended exactly
                // on a job boundary still needs a last block. The CLI never reaches this (it ends
                // the job that consumes the final byte), but a caller asking for a job size that
                // divides its input can, and the format requires the flag.
                self.encode_block(alloc::vec::Vec::new(), true)?;
            }
            if last_job {
                break;
            }
            offset += len;
            first = false;
        }
        self.finish_frame()
    }

    /// Compress exactly one ZSTDMT job of this frame into the drain.
    ///
    /// This is [`Self::try_compress_mt`] with the loop over jobs lifted out: the caller decides
    /// where the job boundaries are (they come from [`Self::mt_job_plan`]), runs the jobs in any
    /// order and on any threads, and concatenates the results in job order. The layout makes that
    /// safe - each job gets a fresh entropy context, the previous job's tail as `prefix`, and an
    /// invalidated repeat history, while only the first job writes the frame header and only the
    /// last one writes the last block and the frame checksum.
    ///
    /// `first` and `last` are the job's position in the frame. `frame_checksum` is the XXH64 low
    /// word of the *whole* source, which only the last job needs; `None` makes the last job use
    /// the bytes it saw itself, which is correct only when that job is the whole frame. The
    /// checksum is ignored when the frame was configured without one.
    ///
    /// The drain must have been set by the caller (a `Vec<u8>` in the worker pool) and receives
    /// this job's bytes only. A job that is not last ends after its final block; nothing closes
    /// the frame and no checksum is written.
    pub fn try_compress_mt_job(
        &mut self,
        input: &[u8],
        prefix: Option<&[u8]>,
        first: bool,
        last: bool,
        frame_checksum: Option<u32>,
    ) -> Result<(), crate::encoding::EncodingError> {
        // A job is by definition the contiguous ZSTDMT layout: the streaming-slide emulation of
        // the single-threaded CLI is off, and only the *last* job's final block carries `last`.
        self.mt_layout = true;
        self.state.rep_start = if first {
            super::offset_history::INITIAL_REP_OFFSETS
        } else {
            [0, 0, 0]
        };
        // `reset_hasher` is true for every job: a job encoder is built for one job, so its hasher
        // starts empty, and the whole-frame checksum is passed in above rather than accumulated.
        self.begin_job(first, prefix, true)?;
        // The reference computes the job's LDM sequences on a serial thread before any of its
        // blocks are compressed (`ZSTDMT_serialState_genSequences`). Only the first job is done
        // here: later jobs reuse an encoder whose LDM table starts empty, while the reference's
        // serial state carries across jobs - a gap this port still has.
        // `ZSTD_compressStream2` clears `nbWorkers` when the pledged size is at most
        // `ZSTDMT_JOBSIZE_MIN` (512 KiB, `zstdmt_compress.h:34`), so a job that small never reaches
        // the reference's serial LDM thread - its finder runs per 128 KiB block. Keeping the
        // per-block path for those jobs reproduces that frame.
        const MT_JOBSIZE_MIN: usize = 512 * 1024;
        if first && input.len() > MT_JOBSIZE_MIN && self.state.matcher.job_ldm_applies() {
            self.state.matcher.precompute_job_ldm(input);
        }
        // The caller's checksum covers this job's bytes too. The only job that needs the hasher is
        // one that closes a checked frame without a checksum from its caller; every other job
        // would hash its slice for an answer nobody reads.
        {
            self.frame.skip_hasher = frame_checksum.is_some() || !self.content_checksum;
        }
        self.frame.stream_mode = true;
        self.frame.job_is_last = last;
        self.frame.remaining = Some(input.len() as u64);
        if !input.is_empty() {
            let mut position = 0usize;
            while let Some((block, last_block)) =
                self.read_block_from(true, true, Some(input), &mut position)?
            {
                if self.encode_block(block, last_block)? {
                    break;
                }
            }
        } else if last {
            // `ZSTD_writeLastEmptyBlock`, the same case as the sequential loop: a frame whose
            // source ended exactly on a job boundary still needs a last block.
            self.encode_block(alloc::vec::Vec::new(), true)?;
        }
        if last {
            self.finish_frame_with_checksum(frame_checksum)
        } else {
            Ok(())
        }
    }

    /// Compress the uncompressed data from the provided source as one Zstd frame and write it to the provided drain
    ///
    /// This will repeatedly call [Read::read] on the source to fill up blocks until the source returns 0 on the read call.
    /// Also [Write::write_all] will be called on the drain after each block has been encoded.
    ///
    /// To avoid endlessly encoding from a potentially endless source (like a network socket) you can use the
    /// [Read::take] function
    pub fn compress(&mut self) {
        // The published signature returns `()`, and callers rely on that; a `Result` here would be
        // a breaking change. The error is still available: `try_compress` returns it, and this
        // wrapper panics with its message so that the failure at least says what happened instead
        // of surfacing as a bare `io::Error` from an `unwrap`.
        if let Err(error) = self.try_compress() {
            panic!("compression was interrupted: {}", error);
        }
    }

    /// Compress the source into the drain, a step at a time.
    ///
    /// The frame used to be one function with its state in locals, which is why it could not be
    /// paused: a half-read block, the bytes a cut carried over, and the running `savings` the
    /// splitter reads all lived on the stack. They now live in [`FrameRun`], and this is the loop
    /// over the steps - header, then one block at a time, then the checksum. The steps are separate
    /// methods so the next task can stop between them; here they are called straight through, so
    /// the bytes are those of the function this replaced.
    pub fn try_compress(&mut self) -> Result<(), crate::encoding::EncodingError> {
        if self.mt_layout {
            return self.try_compress_mt();
        }
        // A pledge on this path is overridden by the source's real size, exactly as
        // `ZSTD_compressStream2` overwrites it when the first and only directive is `End`
        // (`ZSTD_CCtx_init_compressStream2`: `if (endOp == ZSTD_e_end) pledgedSrcSize = inSize`).
        // The old loop instead used the pledge as the end of the source, so a pledge shorter than
        // the input silently dropped the rest and wrote `Ok`. See `try_compress_pledged`.
        if self.state.src_size.is_some() {
            return self.try_compress_pledged();
        }
        self.begin_frame()?;
        // `None` cannot happen on this path - the blocking call always ends its input - so the loop
        // simply stops, which keeps a future change from silently writing a short frame.
        while let Some((block, last_block)) = self.read_block(true)? {
            if self.encode_block(block, last_block)? {
                break;
            }
        }
        self.finish_frame()
    }

    /// `try_compress` for a source whose size the caller pledged.
    ///
    /// The reference's one-shot `End` treats the pledge as a hint and writes the size of the input
    /// it was actually given: `(100,90)` and `(10,90)` both produce a frame that says 90. A
    /// `Read` does not announce its length, so the header is deferred until the first block has
    /// been read. If that block already reveals the true end - the source fits in it, or it ran
    /// past a shorter pledge - the real length is known and the whole source is re-blocked and
    /// written with it.
    ///
    /// When the first block is full and the pledge has bytes left, the header must state the
    /// pledge and the rest streams as before. A mismatch found only after that header has left
    /// cannot be corrected; it is refused with the reference's `Src size is incorrect`. The
    /// important half is that it is never silently truncated: the block loop keeps reading and the
    /// final byte is probed, so a source that continues past the pledge is an error, not a short
    /// frame returned as success.
    fn try_compress_pledged(&mut self) -> Result<(), crate::encoding::EncodingError> {
        const SRC_SIZE_INCORRECT: &str = "Src size is incorrect";
        let pledge = self.state.src_size.expect("checked by the caller");
        self.begin_frame_deferred()?;
        let Some((first, first_is_last)) = self.read_block(true)? else {
            // The blocking read never answers `None`; keep that as an error rather than a short
            // frame if a future change breaks the invariant.
            return Err(crate::encoding::EncodingError::SourceSize(
                SRC_SIZE_INCORRECT,
            ));
        };

        let first_len = first.len() as u64;
        // The splitter's carry, if the first read produced one, is returned by the next
        // `read_block` and counted there; adding it here would count it twice.
        let mut total = first_len;
        let mut probe = [0u8; 1];
        let source = self
            .uncompressed_data
            .as_mut()
            .expect("a source must be set before compressing");

        if first_is_last {
            // The first block ended the source, either because the `Read` returned zero or because
            // the pledge ran out. Reading one more byte distinguishes those cases; a pledge that
            // is larger than the source needs no probe, but the same read answers both.
            let extra = source
                .read(&mut probe)
                .map_err(crate::encoding::EncodingError::Destination)?;

            if extra == 0 {
                // The source really ended here. `total` is its size, and the header - not yet
                // emitted - can state it whether or not it matches the pledge.
                if total != pledge {
                    self.state.src_size = Some(total);
                }
                self.write_pending_header();
                self.encode_block(first, true)?;
                return self.finish_frame();
            }

            // The source outgrew the pledge at a point this one-shot call can still correct: no
            // block has left yet. Read the rest (the probed byte is the first byte of it), then
            // write the real size into the deferred header.
            let mut rest = alloc::vec::Vec::from(&probe[..extra]);
            source
                .read_to_end(&mut rest)
                .map_err(crate::encoding::EncodingError::Destination)?;
            // Nothing has been encoded yet, so the first piece can be put back in front of the
            // rest and the whole source re-blocked with the real size. Encoding the piece on its
            // own first would cut a block at the old pledge and write a different frame from the
            // reference's - measured on 100 bytes with a pledge of 90: two blocks and 74 bytes
            // instead of one block and 21.
            let mut all = first;
            all.extend_from_slice(&rest);
            let actual = all.len() as u64;
            self.state.src_size = Some(actual);
            self.write_pending_header();
            self.frame.carried.clear();
            self.frame.carried_last = false;
            // Feed the already-read source through the streaming block loop, with `remaining`
            // set to its length so an exact block multiple still marks the final block last and
            // does not append an empty one.
            self.frame.stream_mode = true;
            self.frame.remaining = Some(actual);
            self.frame.stream_in = all;
            self.frame.stream_pos = 0;
            while let Some((block, last_block)) = self.read_block_stream(true, true)? {
                if self.encode_block(block, last_block)? {
                    break;
                }
            }
            self.frame.stream_mode = false;
            return self.finish_frame();
        }

        // The first block was full and the pledge still has bytes left, so the header can state the
        // pledge and the rest streams exactly as it used to. `remaining` is what makes the final
        // block carry the last flag on an exact block boundary instead of appending an empty one.
        self.write_pending_header();
        self.encode_block(first, false)?;
        while let Some((block, last_block)) = self.read_block(true)? {
            total += block.len() as u64;
            if last_block {
                // The last block came either from end of file or from the pledge running out.
                // Peeking one byte separates "the source ended here" from "there is more after
                // the pledge". The header is already out, so a larger source cannot have its size
                // stated; it is refused rather than silently truncated.
                let extra = self
                    .uncompressed_data
                    .as_mut()
                    .expect("a source must be set before compressing")
                    .read(&mut probe)
                    .map_err(crate::encoding::EncodingError::Destination)?;
                if extra != 0 || total != pledge {
                    return Err(crate::encoding::EncodingError::SourceSize(
                        SRC_SIZE_INCORRECT,
                    ));
                }
                self.encode_block(block, true)?;
                return self.finish_frame();
            }
            self.encode_block(block, false)?;
        }
        Err(crate::encoding::EncodingError::SourceSize(
            SRC_SIZE_INCORRECT,
        ))
    }

    /// Step one: reset the per-frame state and write the frame header.
    ///
    /// The reset lives here rather than in a constructor so a reused compressor starts clean. The
    /// header goes into the shared buffer rather than straight to the drain, because the reference
    /// writes the header and the first block together: a separate `write_all` would put the same
    /// bytes on the wire in two calls.
    pub(crate) fn begin_frame(&mut self) -> Result<(), crate::encoding::EncodingError> {
        self.begin_frame_inner(false)
    }

    /// Begin a frame whose header is serialized only once the first block's end is known.
    ///
    /// The blocking `try_compress` path uses this when the caller pledged a size: the reference's
    /// one-shot `End` replaces that pledge with the size of the input it was given, so writing the
    /// header before reading the source would state a size the source may not have.
    fn begin_frame_deferred(&mut self) -> Result<(), crate::encoding::EncodingError> {
        self.begin_frame_inner(true)
    }

    fn begin_frame_inner(&mut self, deferred: bool) -> Result<(), crate::encoding::EncodingError> {
        self.frame.defer_header = deferred;
        self.begin_job(true, None, true)
    }

    /// Serialize a header that [`Self::begin_frame_deferred`] held back.
    fn write_pending_header(&mut self) {
        if let Some(mut header) = self.frame.pending_header.take() {
            // The header was built before the first block, when the source size was still the
            // caller's pledge. Rebuild the three fields that depend on it now that the real size
            // (or the size this path decided to keep) is final.
            let window_size = self.state.matcher.window_size();
            let single_segment =
                self.content_size && self.state.src_size.is_some_and(|size| size <= window_size);
            header.frame_content_size = if self.content_size {
                self.state.src_size
            } else {
                None
            };
            header.single_segment = single_segment;
            header.window_size = if single_segment {
                None
            } else {
                Some(window_size)
            };
            header.serialize(&mut self.frame.output);
        }
        self.frame.defer_header = false;
    }

    /// Start one frame or one ZSTDMT job.
    ///
    /// `write_header` is false for every job after the first: the reference compresses those into
    /// a scratch buffer whose frame header is overwritten by the first block. `prefix` is the
    /// previous job's tail, seeded as contiguous history. `reset_hasher` is false after the first
    /// job because the frame checksum covers the whole source.
    fn begin_job(
        &mut self,
        write_header: bool,
        prefix: Option<&[u8]>,
        reset_hasher: bool,
    ) -> Result<(), crate::encoding::EncodingError> {
        // Clearing buffers to allow re-using of the compressor
        // Not `reset(level)`: the parameters may have been chosen for a specific source size, and
        // going back to the level's row here would silently discard that choice.
        // A frame that will seed a dictionary or a prefix cannot keep the flat window: those
        // bytes have to be indexed afresh for the frame that uses them. Everything else can.
        let keep_flat_window = self.state.history.is_none();
        self.state.matcher.reset_for_frame(
            &self.state.parameters,
            self.compression_level,
            keep_flat_window,
        );
        self.state.matcher.set_streaming_slides(!self.mt_layout);
        // A fresh frame starts a fresh input buffer. Only the streaming API enables the exact
        // accounting in `stream_start`; every other caller keeps the historical fixed period.
        self.state.matcher.reset_stream_segment();
        // The attached CDict's table width is a property of the dictionary, not of the working
        // parameters (which for an attached dictionary are adjusted for the source alone).
        if let Some(hash_log) = self.state.dictionary_table_hash_log {
            self.state.matcher.set_dictionary_table_hash_log(hash_log);
        }
        if let Some(chain_log) = self.state.dictionary_table_chain_log {
            self.state.matcher.set_dictionary_table_chain_log(chain_log);
        }
        if let Some(parameters) = self.state.dictionary_parameters {
            self.state.matcher.set_dictionary_parameters(parameters);
        }
        // `ZSTD_loadDictionaryContent`: the dictionary goes into the match state before the first
        // block, as history. Only its tail matters when it is longer than the window - an offset
        // can never reach past the window, so the bytes the search cannot address are dropped
        // rather than kept and ignored.
        // A formatted dictionary's tables are installed after the frame-scoped entropy reset
        // below, so they are taken out here while the content is moved into the matcher.
        let mut dictionary_entropy = None;
        if let Some(history) = self.state.history.take() {
            let (content, is_prefix) = match history {
                History::Dictionary(content) => (content, false),
                History::FormattedDictionary(mut dictionary) => {
                    let content = core::mem::take(&mut dictionary.content);
                    dictionary_entropy = Some(dictionary);
                    (content, false)
                }
                History::Prefix(content) => (content, true),
            };
            let window = self.state.matcher.window_size() as usize;
            // An attached CDict is not cut to the window either: the reference keeps it in its own
            // match state, and the whole dictionary stays reachable by offset even when the
            // working window is narrower (a 409-byte source attaches with wlog 10 against a 51 KiB
            // dictionary). Cutting it here left the dictionary table addressing 1 KiB of content.
            let attached_dictionary = self.state.dictionary_table_hash_log.is_some();
            // A prefix is *not* cut to the window. `ZSTD_window_update` keeps every dictionary
            // byte, and `ZSTD_getLowestPrefixIndex` answers `window.dictLimit` while the whole
            // dictionary is within one window of the current chunk - so a dictionary larger than
            // the window stays reachable in full and a match into its first half is legal even
            // when its offset exceeds the window the frame declares. Measured: a 1 MiB patch, a
            // 256 KiB source and a 19-bit window have the reference emitting a 130 948-byte match
            // at offset 1 043 034.
            let tail = if !is_prefix && !attached_dictionary && content.len() > window {
                content[content.len() - window..].to_vec()
            } else {
                content
            };
            // The two entry points put the bytes in the same place but do not leave the window in
            // the same shape: a prefix arrives from a separate buffer, so the first source block is
            // a non-contiguous segment and the prefix is its extDict. See `Matcher::seed_prefix`.
            if is_prefix {
                self.state.matcher.seed_prefix(&tail);
            } else {
                self.state.matcher.seed_dictionary(&tail);
            }
        }
        if let Some(prefix) = prefix {
            let window = self.state.matcher.window_size() as usize;
            let tail = if prefix.len() > window {
                &prefix[prefix.len() - window..]
            } else {
                prefix
            };
            self.state.matcher.seed_history(tail);
        }
        self.state.last_huff_table = None;
        self.state.huf_repeat = HufRepeat::None;
        self.state.rep_offsets = self.state.rep_start;
        // Repeat-table mode refers to a table from an earlier block of the same
        // frame, so a reused compressor must not carry one over into the next one.
        self.state.fse_tables = FseTables::new();
        // `ZSTD_loadCEntropy`: a formatted dictionary's tables are the *previous* block's tables
        // for the frame's first block. They stay there only until the first block overwrites them
        // through the ordinary block path; nothing special marks the second block, and a reused
        // compressor cannot carry them into its next frame because the reset above clears them.
        if let Some(dictionary) = dictionary_entropy {
            // `ZSTD_rescaleFreqs`' `HUF_repeat_valid` branch: a dictionary whose weight table
            // covers all 256 symbols seeds the optimal parser's statistics. The raw-content and
            // `Check` cases leave the ordinary source/base seeding in place.
            if dictionary.huf_repeat == HufRepeat::Valid {
                self.state.matcher.set_dictionary_entropy_tables(
                    Some(&dictionary.huff),
                    Some(&dictionary.ll),
                    Some(&dictionary.ml),
                    Some(&dictionary.of),
                );
            }
            self.state.last_huff_table = Some(dictionary.huff);
            self.state.huf_repeat = dictionary.huf_repeat;
            self.state.rep_offsets = dictionary.rep_offsets;
            let tables = &mut self.state.fse_tables;
            tables.ll_previous = Some(dictionary.ll);
            tables.ml_previous = Some(dictionary.ml);
            tables.of_previous = Some(dictionary.of);
            tables.ll_repeat = dictionary.ll_repeat;
            tables.ml_repeat = dictionary.ml_repeat;
            tables.of_repeat = dictionary.of_repeat;
        }
        if reset_hasher {
            self.hasher.reset();
        }
        // The reference: `singleSegment = contentSizeFlag && (windowSize >= pledgedSrcSize)`, and
        // then the window descriptor is omitted because the window *is* the content. For a small
        // input that is a shorter header and, more to the point, the same header the reference
        // writes - ours differed on every source smaller than its own window.
        // The window the header promises is the matcher's, rounded up to a power of two: that is the
        // buffer the search can actually reach, so declaring it is what tells the decoder how much
        // history it has to keep. For every window of 128 KiB and above this is unchanged; it is
        // only different where `--size-hint` narrows the window below one block, and there the old
        // code declared 128 KiB while the search was given 4 KiB.
        // The frame's own state, reset here so a second frame on one compressor cannot inherit a
        // carried tail or a split level from the first.
        let frame = &mut self.frame;
        if frame.output.capacity() == 0 {
            frame.output = alloc::vec::Vec::with_capacity(1024 * 130);
        } else {
            frame.output.clear();
        }
        frame.remaining = self.state.src_size;
        frame.carried.clear();
        frame.carried_last = false;
        frame.pending_header = None;
        frame.queued_from = 0;
        frame.savings = 0;
        // `stream_mode` is the caller's choice (`stream_start` sets it) and survives a frame
        // boundary; only the bytes of the previous chunk are dropped here.
        frame.stream_in.clear();
        frame.stream_pos = 0;
        frame.job_is_last = false;
        {
            frame.skip_hasher = false;
        }
        // A reused compressor starts a new frame with no blocks behind it, which is what the
        // reference's `isFirstBlock` means.
        self.state.blocks_written = 0;
        #[cfg(feature = "instrumentation")]
        {
            frame.block_index = 0;
        }
        // The splitter keeps two 4 KiB tables; built only for the strategies that use it, so a level
        // that never splits does not pay to zero them on every frame.
        let presplit_mode =
            crate::encoding::presplit::presplit_mode(self.state.parameters.strategy);
        frame.split_level = match presplit_mode {
            crate::encoding::presplit::PreSplit::ByChunks(level) => Some(level),
            // `fromBorders` is `ZSTD_splitBlock(0)`, the border comparison that every `fast` level
            // uses. It cuts at 32, 64 or 96 KiB, so a `fast` block is not always 128 KiB.
            crate::encoding::presplit::PreSplit::FromBorders => Some(0),
            crate::encoding::presplit::PreSplit::Never => None,
        };
        // The splitter is built on first use, not per frame: it carries two 4 KiB
        // fingerprint tables that are cleared by every `split_block`, so one instance can
        // serve every frame of a reused compressor. A frame smaller than a full block never
        // reaches it, and that is most small inputs - a 172-byte descriptor paid 8 KiB of
        // zeroing per frame for a cut it could not have.
        if write_header {
            let window_size = self.state.matcher.window_size();
            let single_segment =
                self.content_size && self.state.src_size.is_some_and(|size| size <= window_size);
            let header = FrameHeader {
                // The pledged size, when the caller gave one. Leaving it out was wrong twice over: a
                // decoder cannot size its output buffer from the header, and the frame differed from
                // the reference's in its very first field - the reference writes `0x84` (a four-byte
                // content size) where this wrote `0x04`. Streaming callers still get no field, because
                // they genuinely do not know the size.
                frame_content_size: if self.content_size {
                    self.state.src_size
                } else {
                    None
                },
                single_segment,
                content_checksum: self.content_checksum,
                dictionary_id: self.state.dictionary_id.map(u64::from),
                window_size: if single_segment {
                    None
                } else {
                    Some(window_size)
                },
            };
            if frame.defer_header {
                frame.pending_header = Some(header);
            } else {
                header.serialize(&mut frame.output);
            }
        }
        frame.phase = FramePhase::Block;
        Ok(())
    }

    /// Step two: fill one block's worth of source and say whether it ends the frame.
    ///
    /// This is the top of the old loop body, unchanged in order: return a split remainder if one
    /// is waiting, otherwise size the buffer from the pledge, read until it is full or the source
    /// ends, and let the pre-splitter cut where the reference cuts. The cut is what makes the
    /// parser's block match the reference's - without it a match crossing that boundary is one
    /// sequence here and two there.
    ///
    /// `end_input` says whether more source will arrive after what is already buffered. The
    /// blocking path always answers yes, because it reads its `Read` to end-of-file. The streaming
    /// path answers no on `Continue`: a partial block is then *not* a block, and `Ok(None)` means
    /// "nothing to encode yet, hand me more input". Returning `None` rather than emitting a short
    /// block is what keeps the frame identical to the blocking one - a block the caller's chunking
    /// happened to cut is a different frame from a block the encoder chose.
    pub(crate) fn read_block(
        &mut self,
        end_input: bool,
    ) -> Result<Option<(alloc::vec::Vec<u8>, bool)>, crate::encoding::EncodingError> {
        let mut position = 0usize;
        self.read_block_from(end_input, end_input, None, &mut position)
    }

    /// [`Self::read_block`] for the streaming API, where "this input is short" and "this input is
    /// the frame's end" are different questions.
    ///
    /// `Flush` hands over a short buffer that must be encoded but must *not* carry the last flag:
    /// the reference computes `lastBlock` as `(flushMode == ZSTD_e_end) && (ip == iend)`, so a
    /// flushed partial block stays an ordinary block and the frame remains open. Passing
    /// `end_input = true, mark_last = false` is that directive; `End` passes both true.
    pub(crate) fn read_block_stream(
        &mut self,
        end_input: bool,
        mark_last: bool,
    ) -> Result<Option<(alloc::vec::Vec<u8>, bool)>, crate::encoding::EncodingError> {
        let mut position = 0usize;
        self.read_block_from(end_input, mark_last, None, &mut position)
    }

    /// [`Self::read_block`] with an optional source slice that is not copied into the frame first.
    ///
    /// A ZSTDMT job already owns its whole source in the job buffer; copying it into
    /// `frame.stream_in` before taking blocks out of it would move every job's bytes a second
    /// time. `borrowed` lets the block loop read straight from that buffer, and `position` is the
    /// cursor into it. The stored `stream_in`/`stream_pos` pair is the streaming API's path and is
    /// used when `borrowed` is `None`.
    fn read_block_from(
        &mut self,
        end_input: bool,
        mark_last: bool,
        borrowed: Option<&[u8]>,
        position: &mut usize,
    ) -> Result<Option<(alloc::vec::Vec<u8>, bool)>, crate::encoding::EncodingError> {
        let this = &mut *self;
        let frame = &mut this.frame;
        let stream_left = match borrowed {
            Some(input) => input.len().saturating_sub(*position),
            None => frame.stream_in.len() - frame.stream_pos,
        };
        // A ZSTDMT job that was an exact number of blocks ends when its bytes run out, not when a
        // further read returns zero: the loop must not emit the empty trailing block a `Read`
        // would produce.
        if frame.stream_mode && stream_left == 0 && frame.remaining == Some(0) {
            return Ok(None);
        }
        let matcher = &mut this.state.matcher;
        // `min(128 KiB, window)`: the block cannot be wider than the window the header will declare,
        // because the decoder rejects that. For every production window this is 128 KiB and nothing
        // changes; it only narrows where `--size-hint` narrows the window.
        let block_size = matcher.block_size();
        // A split remainder is a block, not a prefix. `ZSTD_compress_frameChunk` advances `ip` by
        // the `blockSize` that `ZSTD_optimalBlockSize` chose and loops over the rest of the same
        // call; with `remaining < 128 KiB` the next decision is `MIN(srcSize, blockSizeMax)`, so
        // the rest goes out immediately as a shorter block. Padding it back up to 128 KiB from the
        // next source chunk moves every later block boundary by the cut (measured on `real.c`,
        // `--fast=100`: 10 blocks here against 12 in the reference, first differing at block 5,
        // 97 507 against 52 408 bytes).
        if !frame.carried.is_empty() {
            let data = core::mem::take(&mut frame.carried);
            return Ok(Some((data, frame.carried_last)));
        }
        // Nothing to encode yet: a streamed frame only makes a block when a full one is available,
        // unless the caller said the input has ended. Returning here rather than filling a short
        // buffer is what avoids both a wrong block boundary and a 128 KiB allocation per call.
        if frame.stream_mode && !end_input && stream_left < block_size {
            return Ok(None);
        }
        // The reference's `blockSize = min(128 KB, remaining)`, where `remaining` counts the
        // unread source from the current position.
        let mut uncompressed_data = match frame.remaining {
            Some(left) => {
                let wanted = if left < block_size as u64 {
                    left as usize
                } else {
                    block_size
                };
                matcher.get_next_space_sized(wanted)
            }
            None => matcher.get_next_space_sized(block_size),
        };
        let mut read_bytes = 0;
        let mut last_block = false;
        // Only the last ZSTDMT job marks its final block as last; a frame driven as one run (the
        // blocking path, the streaming API) always does.
        let end_marks_last = !this.mt_layout || frame.job_is_last;
        if frame.stream_mode {
            // The caller's bytes first, then nothing: in this mode the source is not read at all,
            // and `end_input` is what says the stream has ended.
            let room = uncompressed_data.len() - read_bytes;
            let take = room.min(stream_left);
            if let Some(input) = borrowed {
                uncompressed_data[read_bytes..read_bytes + take]
                    .copy_from_slice(&input[*position..*position + take]);
                *position += take;
            } else {
                uncompressed_data[read_bytes..read_bytes + take]
                    .copy_from_slice(&frame.stream_in[frame.stream_pos..frame.stream_pos + take]);
                frame.stream_pos += take;
                if frame.stream_pos == frame.stream_in.len() {
                    frame.stream_in.clear();
                    frame.stream_pos = 0;
                }
            }
            read_bytes += take;
            // `Flush` may encode a short block (`end_input`) without ending the frame; only `End`
            // sets `mark_last`. Conflating the two closed our frame on the first flush and turned
            // every later chunk into a second frame - still decodable, which is why the old
            // prefix-only test did not see it.
            last_block = end_marks_last && mark_last && read_bytes < uncompressed_data.len();
        } else {
            let source = this
                .uncompressed_data
                .as_mut()
                .expect("a source must be set before compressing");
            'read_loop: loop {
                if read_bytes == uncompressed_data.len() {
                    break 'read_loop;
                }
                let new_bytes = source.read(&mut uncompressed_data[read_bytes..]).unwrap();
                if new_bytes == 0 {
                    last_block = true;
                    break 'read_loop;
                }
                read_bytes += new_bytes;
            }
        }
        // A pledged size also says where the frame ends: reading exactly the pledge must
        // close the frame here, or the loop would read one more (empty) block and the frame
        // would carry a block the reference does not emit.
        if let Some(left) = frame.remaining.as_mut() {
            *left = left.saturating_sub(read_bytes as u64);
            // A pledged size says where the frame ends only on the call that is allowed to end it.
            // A flush that happens to consume the last pledged byte still leaves the frame open,
            // exactly as a flush on an unknown-size source does.
            if *left == 0 && mark_last {
                last_block = end_marks_last;
            }
        }
        uncompressed_data.truncate(read_bytes);
        // One loaded block, whatever the splitter goes on to make of it. The streaming input
        // buffer's wrap point is driven by this length, not by the encoded pieces.
        this.state.matcher.note_loaded_block(read_bytes);

        // `ZSTD_optimalBlockSize`: only a full block is considered, and only once the frame has
        // saved something. The first block of every frame therefore stays whole. "Full" is 128 KiB
        // on both counts - `srcSize` and the block cap - and the reference skips the splitter
        // outright when the block cap is below it: `if (srcSize < 128 KB || blockSizeMax < 128 KB)
        // return MIN(srcSize, blockSizeMax);`. A narrowed block therefore arrives here shorter than
        // `block_size`, never equal to it, but the guard says so rather than relying on that.
        if frame.split_level.is_some()
            && frame.splitter.is_none()
            && read_bytes == block_size
            && block_size == SLICE_SIZE
            && frame.savings >= 3
        {
            // `ZSTD_optimalBlockSize` is only reachable with a full block and something already
            // saved, so the two 4 KiB tables are built exactly when a cut is possible.
            frame.splitter = Some(crate::encoding::presplit::PreSplitter::new());
        }
        if let (Some(level), Some(splitter)) = (frame.split_level, frame.splitter.as_mut()) {
            if read_bytes == block_size && block_size == SLICE_SIZE && frame.savings >= 3 {
                let at = splitter.split_block(&uncompressed_data, level);
                if at < read_bytes {
                    frame.carried = uncompressed_data.split_off(at);
                    uncompressed_data.truncate(at);
                    // The cut piece is never the last block, and the remainder inherits the
                    // frame-ending answer the read just produced.
                    frame.carried_last = last_block;
                    last_block = false;
                }
            }
        }
        Ok(Some((uncompressed_data, last_block)))
    }

    /// Step three: encode the block into the shared buffer, push it out, and say whether the frame
    /// is finished.
    ///
    /// A finished frame is the last block, and also the empty source: that one carries a single raw
    /// block of size zero and nothing else, which is what the reference writes for an empty input.
    pub(crate) fn encode_block(
        &mut self,
        uncompressed_data: alloc::vec::Vec<u8>,
        last_block: bool,
    ) -> Result<bool, crate::encoding::EncodingError> {
        let block_len = uncompressed_data.len();
        // As we read, hash that data too, unless this job's checksum came from its caller.
        if !self.frame.skip_hasher {
            self.hasher.write(&uncompressed_data);
        }
        // Special handling is needed for compression of a totally empty file (why you'd want to do that, I don't know)
        if uncompressed_data.is_empty() {
            let header = BlockHeader {
                last_block: true,
                block_type: crate::blocks::block::BlockType::Raw,
                block_size: 0,
            };
            // Write the header, then the block
            let Self {
                compressed_data,
                frame,
                ..
            } = self;
            header.serialize(&mut frame.output);
            compressed_data
                .as_mut()
                .expect("a drain must be set before compressing")
                .write_all(&frame.output)
                .map_err(crate::encoding::EncodingError::Destination)?;
            frame.output.clear();
            self.state.blocks_written += 1;
            return Ok(true);
        }

        match self.compression_level {
            CompressionLevel::Uncompressed => {
                let header = BlockHeader {
                    last_block,
                    block_type: crate::blocks::block::BlockType::Raw,
                    block_size: block_len.try_into().unwrap(),
                };
                // Write the header, then the block
                header.serialize(&mut self.frame.output);
                self.frame.output.extend_from_slice(&uncompressed_data);
            }
            // The compressed levels share the block pipeline; they differ in
            // how far the matcher looks ahead, set per level in
            // `Matcher::reset`.
            CompressionLevel::Fastest
            | CompressionLevel::Default
            | CompressionLevel::DoubleFast
            | CompressionLevel::Greedy
            | CompressionLevel::Better
            | CompressionLevel::Best
            | CompressionLevel::Numeric(_) => compress_fastest(
                &mut self.state,
                last_block,
                uncompressed_data,
                &mut self.frame.output,
            ),
        }
        // `savings += blockSize - cSize`, with `cSize` including the block header - the branch
        // above wrote header and payload into the buffer.
        #[cfg(feature = "instrumentation")]
        if let Some(prefix) = std::env::var_os("TREEDUMP") {
            let mut path = prefix.to_string_lossy().into_owned();
            path.push_str(&alloc::format!("_b{}.bin", self.frame.block_index));
            self.state.matcher.debug_dump_tree(&path);
        }
        let Self {
            compressed_data,
            frame,
            ..
        } = self;
        frame.savings += block_len as i64 - frame.output.len() as i64;
        self.state.blocks_written += 1;
        compressed_data
            .as_mut()
            .expect("a drain must be set before compressing")
            .write_all(&frame.output)
            .map_err(crate::encoding::EncodingError::Destination)?;
        frame.output.clear();
        #[cfg(feature = "instrumentation")]
        {
            self.frame.block_index += 1;
        }
        Ok(last_block)
    }

    /// Step four: close the frame with its checksum, when the frame carries one.
    ///
    /// The checksum is over the source, and this encoder only ever saw the source through its
    /// buffer, so it has been accumulated as the blocks were read rather than recomputed here.
    pub(crate) fn finish_frame(&mut self) -> Result<(), crate::encoding::EncodingError> {
        self.finish_frame_with_checksum(None)
    }

    /// Close the frame with `checksum` instead of the bytes this encoder saw, when one is given.
    ///
    /// A ZSTDMT job sees only its own slice of the source, so the last job cannot compute the
    /// frame checksum from its own hasher; the caller that owns the whole source passes it in.
    pub(crate) fn finish_frame_with_checksum(
        &mut self,
        checksum: Option<u32>,
    ) -> Result<(), crate::encoding::EncodingError> {
        // With the checksum on, the header's flag is set and a 32-bit hash closes the frame;
        // `--no-check` writes neither.
        if self.content_checksum {
            let content_checksum = checksum.unwrap_or_else(|| self.hasher.finish() as u32);
            self.compressed_data
                .as_mut()
                .expect("a drain must be set before compressing")
                .write_all(&content_checksum.to_le_bytes())
                .map_err(crate::encoding::EncodingError::Destination)?;
        }
        self.frame.phase = FramePhase::Done;
        Ok(())
    }

    /// Get a mutable reference to the source
    pub fn source_mut(&mut self) -> Option<&mut R> {
        self.uncompressed_data.as_mut()
    }

    /// Get a mutable reference to the drain
    pub fn drain_mut(&mut self) -> Option<&mut W> {
        self.compressed_data.as_mut()
    }

    /// Get a reference to the source
    pub fn source(&self) -> Option<&R> {
        self.uncompressed_data.as_ref()
    }

    /// Get a reference to the drain
    pub fn drain(&self) -> Option<&W> {
        self.compressed_data.as_ref()
    }

    /// Retrieve the source
    ///
    /// `FIO_removeSrcFile` runs after the source is closed, and that order is observable: the
    /// parent-race interposer fires on `fclose`, and a source removed first makes its own `stat`
    /// fail, so the swap never happens.
    pub fn take_source(&mut self) -> Option<R> {
        self.uncompressed_data.take()
    }

    /// Retrieve the drain
    pub fn take_drain(&mut self) -> Option<W> {
        self.compressed_data.take()
    }

    /// Before calling [FrameCompressor::compress] you can replace the matcher
    pub fn replace_matcher(&mut self, mut match_generator: M) -> M {
        core::mem::swap(&mut match_generator, &mut self.state.matcher);
        match_generator
    }

    /// Before calling [FrameCompressor::compress] you can replace the compression level
    pub fn set_compression_level(
        &mut self,
        compression_level: CompressionLevel,
    ) -> CompressionLevel {
        let old = self.compression_level;
        self.compression_level = compression_level;
        old
    }

    /// Get the current compression level
    pub fn compression_level(&self) -> CompressionLevel {
        self.compression_level
    }
}

/// The streaming path's hooks, on the one concrete encoder the streaming API uses.
///
/// They live here rather than on the generic encoder because they assume `W` is a `Vec` they can
/// drain out of: [`crate::encoding::stream::CompressStream`] keeps the frame's output in a vector
/// and hands it to the caller slice by slice, which a generic `Write` cannot do.
impl FrameCompressor<&'static [u8], alloc::vec::Vec<u8>, MatchGeneratorDriver> {
    /// Begin a new frame on a stream that already closed one.
    ///
    /// `ZSTD_compressStream2` resets its session when `End` completes, so the next call starts a
    /// new frame. Its first directive decides the pledge: `End` on an empty input pledges zero
    /// (a single-segment, content-size-zero header), any other first call leaves the size unknown.
    /// `src_size` carries that decision into the frame header and the block loop.
    pub(crate) fn stream_restart(
        &mut self,
        src_size: Option<u64>,
    ) -> Result<(), crate::encoding::EncodingError> {
        self.state.src_size = src_size;
        self.begin_frame()?;
        if src_size == Some(0) {
            // The header says zero, but the frame still needs its closing empty block. Clearing
            // `remaining` keeps the stream block loop from reading the pledge as "the source ran
            // out exactly on a block, so there is nothing left to emit".
            self.frame.remaining = None;
        }
        Ok(())
    }

    /// Switch this encoder into stream mode and give it an empty source and drain.
    ///
    /// `read_block` then takes its bytes from `frame.stream_in` instead of calling `Read`, and the
    /// vec drain is what `stream_drain_into` copies out of.
    pub(crate) fn stream_start(&mut self) {
        const NOTHING: &[u8] = &[];
        self.uncompressed_data = Some(NOTHING);
        self.compressed_data = Some(alloc::vec::Vec::new());
        self.frame.stream_mode = true;
        self.frame.stream_in.clear();
        self.frame.stream_pos = 0;
        self.frame.carried.clear();
        // The buffered stream's input buffer holds `window + blockSizeMax` bytes and is refilled
        // when a block ends past the window; the end moves with the *actual* block length a
        // `Flush` chooses. Track that rather than assuming every block is 128 KiB.
        self.state.matcher.set_stream_segments_exact(true);
    }

    /// Abandon the frame in progress and return the encoder to "before the header".
    ///
    /// `ZSTD_CCtx_reset(session_only)`: the reference drops its input buffer, its output buffer,
    /// the pending output of an unfinished frame and the pledged size, and sets the stream stage
    /// back to init. Parameters, level and flags are untouched. The next `stream_restart` then
    /// begins a frame whose bytes are those of a fresh context with the same parameters - which is
    /// exactly the property the reset tests compare with `cmp`.
    ///
    /// The matcher and the hasher are not reset here: [`Self::begin_job`] resets both at the start
    /// of the next frame, and doing it twice would clear a kept flat window for nothing.
    pub(crate) fn stream_reset_session(&mut self) {
        if let Some(queued) = self.compressed_data.as_mut() {
            queued.clear();
        }
        self.frame.output.clear();
        self.frame.stream_in.clear();
        self.frame.stream_pos = 0;
        self.frame.carried.clear();
        self.frame.carried_last = false;
        self.frame.pending_header = None;
        self.frame.defer_header = false;
        self.frame.queued_from = 0;
        self.frame.savings = 0;
        self.frame.remaining = None;
        self.frame.job_is_last = false;
        self.frame.phase = FramePhase::Start;
        // `ZSTD_CCtx_reset(session_only)` clears `pledgedSrcSizePlusOne`, so the next frame has no
        // pledge and writes the frame a streaming caller genuinely has.
        self.state.src_size = None;
        self.state.blocks_written = 0;
        #[cfg(feature = "instrumentation")]
        {
            self.frame.block_index = 0;
        }
    }

    /// Whether a frame is in progress, in the reference's `streamStage != zcss_init` sense.
    ///
    /// A frame whose `End` has put every byte on the caller's side is *not* in progress: the
    /// reference resets its session as the last byte leaves, so its stage is back at init. A frame
    /// whose close is encoded but whose tail is still queued *is* in progress: it sits in the
    /// reference's flush stage, and that is why `reset(parameters)` is refused there.
    pub(crate) fn stream_mid_frame(&self) -> bool {
        match self.frame.phase {
            FramePhase::Start => false,
            FramePhase::Block => true,
            FramePhase::Done => self.stream_pending() > 0,
        }
    }

    /// Mark the job this stream is writing as the frame's last.
    ///
    /// The streaming encoder writes one job; a multi-job frame comes from [`Self::try_compress_mt`]
    /// or the CLI's worker pool, both of which set the flag per job. Without this the MT-layout
    /// stream would never set a block's last bit and would close with an empty trailing block.
    pub(crate) fn stream_mark_job_last(&mut self) {
        self.frame.job_is_last = true;
    }

    /// Give the encoder more source bytes.
    pub(crate) fn stream_push(&mut self, input: &[u8]) {
        self.frame.stream_in.extend_from_slice(input);
    }

    /// Whether the frame has not started yet, i.e. the header still has to be written.
    pub(crate) fn stream_not_started(&self) -> bool {
        self.frame.phase == FramePhase::Start
    }

    /// Whether the last block and the checksum are already out.
    pub(crate) fn stream_finished(&self) -> bool {
        self.frame.phase == FramePhase::Done
    }

    /// Block output the encoder has produced but not handed to the caller yet.
    ///
    /// This is the quantity `ZSTD_compressStream2` returns in single-threaded mode: its
    /// `outBuffContentSize - outBuffFlushedSize`. Source that no block has taken is *not*
    /// included, and neither is the frame header, which the reference keeps out of its output
    /// buffer until the first block exists.
    pub(crate) fn stream_output_pending(&self) -> usize {
        self.compressed_data
            .as_ref()
            .map_or(0, |queued| queued.len() - self.frame.queued_from)
    }

    /// Everything the encoder holds: output still queued, the unattached frame header, and source
    /// no block has taken.
    pub(crate) fn stream_pending(&self) -> usize {
        self.stream_output_pending() + self.frame.output.len() + self.frame.stream_in.len()
            - self.frame.stream_pos
    }

    /// Copy out what the encoder has produced, up to `output`'s room, and return how much moved.
    ///
    /// The header rides in `frame.output` until a block is written, because the reference writes the
    /// two together and `savings` counts the header on the first block. So it is copied first, and
    /// only then what the drain holds - the other order would let a later block out ahead of it.
    pub(crate) fn stream_drain_into(&mut self, output: &mut [u8]) -> usize {
        let mut written = 0;
        if !self.frame.output.is_empty() {
            let take = self.frame.output.len().min(output.len());
            output[..take].copy_from_slice(&self.frame.output[..take]);
            self.frame.output.drain(..take);
            written += take;
        }
        written + self.stream_drain_queued_into(&mut output[written..])
    }

    /// Copy out only block output, leaving the frame header in `frame.output`.
    ///
    /// The reference holds the frame header until the first block exists and flushes them
    /// together; a short `Continue` or an empty `Flush` produces no bytes at all. [`Self::stream_drain_into`]
    /// is the after-a-block drain, which copies the header first; this one is for an earlier call's
    /// queued blocks, where the header has already gone with the first of them.
    pub(crate) fn stream_drain_queued_into(&mut self, output: &mut [u8]) -> usize {
        let mut written = 0;
        if let Some(queued) = self.compressed_data.as_mut() {
            let from = self.frame.queued_from;
            let take = (queued.len() - from).min(output.len());
            output[..take].copy_from_slice(&queued[from..from + take]);
            self.frame.queued_from += take;
            written += take;
            // Only when everything has been handed over is the buffer emptied; until then the
            // offset is what keeps the copy out of the front of the vector.
            if self.frame.queued_from == queued.len() {
                queued.clear();
                self.frame.queued_from = 0;
            }
        }
        written
    }

    /// Source bytes buffered but not yet in a block: what a previous split carried over plus what
    /// the caller has handed in since.
    pub(crate) fn stream_buffered(&self) -> usize {
        self.frame.carried.len() + self.frame.stream_in.len() - self.frame.stream_pos
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::FrameCompressor;
    use crate::common::MAGIC_NUM;
    use crate::decoding::FrameDecoder;
    use alloc::vec::Vec;

    /// The window in the frame header must follow the number of blocks the matcher
    /// keeps: the decoder allocates exactly that much history, and a frame that
    /// declares less than it uses would decode into garbage.
    ///
    /// Four sizes rather than `1..=MAX_WINDOW_BLOCKS`: each iteration allocates and compresses
    /// `blocks * 128 KiB`, so the full sweep is 136 blocks of work for four distinct header
    /// values. The set below still covers the endpoints of the guard.
    /// `--long=N` is an explicit `windowLog` override followed by the same shrink-to-source pass as
    /// any other row. The floor used to be one 128 KiB block, which made `hashLog` 18 instead of 15
    /// on a 10 KiB source and switched the row finder and the block splitter on where the reference
    /// leaves them off; level 19 then produced `f1240a66` where the reference's frame is
    /// `6676c9b5` - the same bytes as its no-`--long` frame.
    #[test]
    fn the_long_window_is_the_one_the_reference_resolves() {
        with_deadline(
            "the_long_window_is_the_one_the_reference_resolves",
            30,
            move || {
                use crate::encoding::parameters::CompressionParameters;
                use crate::encoding::CompressionLevel;
                // (source size, level, `--long=N`, expected `windowLog`, expected `hashLog`)
                let cases = [
                    (10_000u64, 1, 18u32, 14u32, Some(15u32)),
                    (10_000, 19, 18, 14, Some(15)),
                    (100_000, 1, 18, 17, Some(13)),
                    (100_000, 19, 18, 17, Some(17)),
                    (1_000_000, 1, 18, 18, Some(14)),
                    (1_000_000, 1, 21, 20, Some(14)),
                    // A source under `ZSTD_WINDOWLOG_ABSOLUTEMIN` still gets a 10-bit window, which the
                    // matcher serves from one block. The old floor of 17 reported 17 here.
                    (512, 1, 18, 10, Some(11)),
                ];
                for (size, level, long, window_log, hash_log) in cases {
                    let mut compressor: FrameCompressor<&[u8], Vec<u8>, _> =
                        FrameCompressor::with_source_size(CompressionLevel::numeric(level), size);
                    compressor.set_long_distance_matching(long);
                    let parameters: &CompressionParameters = compressor.parameters();
                    assert_eq!(
                        window_log, parameters.window_log,
                        "level {level}, {size} bytes, --long={long}: windowLog"
                    );
                    assert_eq!(
                        hash_log, parameters.hash_log,
                        "level {level}, {size} bytes, --long={long}: hashLog"
                    );
                }
            },
        )
    }

    /// A pre-split remainder is encoded as a block of its own, not padded back to 128 KiB.
    ///
    /// `ZSTD_compress_frameChunk` chooses a `blockSize` for the current call, compresses it and
    /// loops on the rest of the *same* input chunk. After a cut at 64 KiB the remainder is 64 KiB,
    /// below the 128 KiB the splitter requires, so it becomes a short block immediately. Carrying
    /// it into the next chunk instead produced 128 KiB blocks that spanned the boundary; on
    /// `real.c` at `--fast=100` that was ten blocks against the reference's twelve, diverging from
    /// block 5 on (97 507 against 52 408 bytes).
    #[test]
    fn a_pre_split_remainder_is_its_own_block() {
        with_deadline("a_pre_split_remainder_is_its_own_block", 30, move || {
            use crate::encoding::CompressionLevel;
            let block = super::super::match_generator::SLICE_SIZE;
            // A compressible first block, so the frame has savings and the splitter is consulted.
            const LINE: &[u8] = b"the quick brown fox jumps over the lazy dog\n";
            let mut data = Vec::with_capacity(3 * block);
            data.extend((0..block).map(|i| LINE[i % LINE.len()]));
            // Halves that share nothing: `fromBorders` cuts this one at exactly 64 KiB.
            const FIRST: &[u8] = b"log line alpha";
            const SECOND: &[u8] = b"COMPLETELY DIFFERENT";
            data.extend((0..block).map(|i| {
                if i < block / 2 {
                    FIRST[i % FIRST.len()]
                } else {
                    SECOND[i % SECOND.len()]
                }
            }));
            data.extend((0..block).map(|i| (i.wrapping_mul(37) & 0xff) as u8));

            let mut compressor: FrameCompressor<&[u8], Vec<u8>, _> =
                FrameCompressor::with_source_size(CompressionLevel::numeric(1), data.len() as u64);
            compressor.set_source(data.as_slice());
            let output: Vec<u8> = Vec::new();
            compressor.set_drain(output);
            compressor.begin_frame().unwrap();
            let mut lengths = Vec::new();
            let mut calls = 0usize;
            while let Some((uncompressed, last)) = compressor.read_block(true).unwrap() {
                calls += 1;
                assert!(calls < 10_000, "read_block loop must terminate");
                lengths.push(uncompressed.len());
                if compressor.encode_block(uncompressed, last).unwrap() {
                    break;
                }
            }
            assert_eq!(
                lengths,
                vec![block, block / 2, block / 2, block],
                "the cut remainder must be one block, not a prefix of the next 128 KiB"
            );
        })
    }

    #[test]
    fn window_blocks_change_the_declared_window() {
        with_deadline("window_blocks_change_the_declared_window", 30, move || {
            let block = super::super::match_generator::SLICE_SIZE;
            for blocks in [1, 2, 8, 16] {
                let data = vec![0u8; block * blocks + 1024];
                let mut output: Vec<u8> = Vec::new();
                let mut compressor =
                    FrameCompressor::with_window_blocks(super::CompressionLevel::Fastest, blocks);
                compressor.set_source(data.as_slice());
                compressor.set_drain(&mut output);
                compressor.compress();

                // Window descriptor sits right after the magic and the frame header
                // descriptor, which is `0x00` here (no content size, no dictionary).
                let descriptor = output[5];
                let exponent = descriptor >> 3;
                let window_log = 10 + exponent as u32;
                let expected_log = (block * blocks).next_power_of_two().ilog2();
                assert_eq!(
                    window_log, expected_log,
                    "{blocks} block(s) should declare windowLog {expected_log}"
                );
            }
        })
    }

    /// `--no-content-size`: the header states no size, and loses `singleSegment` with it.
    ///
    /// The reference computes `singleSegment = contentSizeFlag && (windowSize >= pledgedSrcSize)`,
    /// so the two move together. This matters beyond the header: a single-segment frame declares no
    /// window and the decoder allocates the content size instead, so claiming one while dropping
    /// the size field is a frame the decoder cannot size.
    #[test]
    fn the_content_size_flag_moves_the_header_and_single_segment_together() {
        with_deadline(
            "the_content_size_flag_moves_the_header_and_single_segment_together",
            30,
            move || {
                let data = vec![7u8; 1024];
                let header_flags = |content_size: bool| {
                    let mut output: Vec<u8> = Vec::new();
                    let mut compressor = FrameCompressor::with_source_size(
                        super::CompressionLevel::Default,
                        data.len() as u64,
                    );
                    compressor.set_content_size(content_size);
                    compressor.set_source(data.as_slice());
                    compressor.set_drain(&mut output);
                    compressor.compress();
                    // Frame header descriptor: bit 5 is `singleSegment`, bits 6-7 the size-field width.
                    (output[4] >> 5) & 1
                };
                assert_eq!(
                    1,
                    header_flags(true),
                    "with a content size, the frame is single-segment"
                );
                assert_eq!(
                    0,
                    header_flags(false),
                    "--no-content-size must also clear singleSegment"
                );
            },
        )
    }

    /// The hash-chain search produces a decodable frame on an input that spans two blocks.
    ///
    /// The chain is only reachable above a 14-bit window through `--no-row-match-finder`: every
    /// level's own row answers "row finder" there, so the default path never runs this code and
    /// nothing caught what it did. `hc_candidate_at` handed the search a block-relative cursor
    /// where every table is absolute, which coincides for the first block and is wrong from the
    /// second on - the chain hashed from the window's first byte instead of the cursor and returned
    /// offsets that pointed at nothing. The frame came out truncated: 262 144 bytes at level 5 gave
    /// 38 762 bytes that both decoders rejected with "premature end", against 65 910 once the
    /// conversion was added.
    ///
    /// Two blocks exactly: one block does not reproduce it, and every block past the second costs
    /// 128 KiB of debug-build compression for no new code path.
    #[test]
    fn the_hash_chain_round_trips_across_a_block_boundary() {
        with_deadline(
            "the_hash_chain_round_trips_across_a_block_boundary",
            30,
            move || {
                let block = super::super::match_generator::SLICE_SIZE;
                // Text-like rather than a single repeating alphabet: an input that compresses to a handful
                // of long matches never consults the chain in the second block, and the bug then hides.
                let words = [
                    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta",
                ];
                let mut data: Vec<u8> = Vec::with_capacity(2 * block);
                let mut i = 0usize;
                while data.len() < 2 * block {
                    let word = words[i % words.len()];
                    data.extend_from_slice(word.as_bytes());
                    if i.is_multiple_of(7) {
                        // Digits without `alloc::string::ToString`, which this module does not import.
                        let mut digits = [0u8; 20];
                        let mut at = digits.len();
                        let mut value = i;
                        loop {
                            at -= 1;
                            digits[at] = b'0' + (value % 10) as u8;
                            value /= 10;
                            if value == 0 {
                                break;
                            }
                        }
                        data.extend_from_slice(&digits[at..]);
                    }
                    data.push(b' ');
                    if i.is_multiple_of(40) {
                        data.push(b'\n');
                    }
                    i += 1;
                }
                data.truncate(2 * block);
                let mut output: Vec<u8> = Vec::new();
                let mut compressor = FrameCompressor::with_source_size(
                    super::CompressionLevel::numeric(5),
                    data.len() as u64,
                );
                compressor.set_row_match_finder(Some(false));
                compressor.set_source(data.as_slice());
                compressor.set_drain(&mut output);
                compressor.compress();

                let round = crate::tests::decode_streaming_guarded(output.clone());
                assert_eq!(data, round, "the chain must return the same bytes");
                // Pinned: with the block-relative cursor this input compressed to a frame that the debug
                // assertion in `debug_check_match` rejects outright ("match at offset … does not describe
                // the data"), and in a release build to one whose second block is written from the wrong
                // positions. 10 613 was the corrected conversion's own size; 10 612 is what the reference
                // binary emits for the same input at level 5 with the row finder off, and the two frames
                // now compare byte for byte.
                assert_eq!(10_612, output.len(), "frame size of the chained path");
            },
        )
    }

    /// Frames the reference binary writes, pinned byte for byte.
    ///
    /// Every other test in this file checks this crate against itself - a round trip, a size, a
    /// digest of its own output. Those cannot see a matcher that is wrong in the same way
    /// everywhere, and two such differences survived a green suite: the frame's first block used
    /// to be emitted as RLE, and the search used to start at the first byte instead of the second.
    /// These four inputs are short enough to carry the reference's bytes verbatim, and they are the
    /// shapes that exposed both: one identical byte, a run of ten thousand, and a short periodic
    /// text at the levels whose strategies differ (greedy, lazy, btlazy2).
    ///
    /// The bytes come from `zstd --single-thread -<level>` of the 1.6.0 reference, with the source
    /// size known - which is why the compressor is built with `with_source_size`.
    #[test]
    fn the_frames_match_the_reference_byte_for_byte() {
        with_deadline(
            "the_frames_match_the_reference_byte_for_byte",
            30,
            move || {
                fn frame(data: &[u8], level: i32) -> Vec<u8> {
                    let mut output = Vec::new();
                    let mut compressor = FrameCompressor::with_source_size(
                        super::CompressionLevel::numeric(level),
                        data.len() as u64,
                    );
                    compressor.set_source(data);
                    compressor.set_drain(&mut output);
                    compressor.compress();
                    output
                }

                const PERIODIC: &[u8] = b"aaaaabaaaaabaaaaabaaaaab";

                // Reference: 28b52ffd24186d000018616261030029074020816303885a5dbd
                assert_eq!(
                    "28b52ffd24186d000018616261030029074020816303885a5dbd",
                    frame(PERIODIC, 4)
                        .iter()
                        .map(|b| alloc::format!("{b:02x}"))
                        .collect::<alloc::string::String>(),
                    "level 4 (greedy) on periodic input"
                );
                // Reference: 28b52ffd24185500001061620200292e58ee0a885a5dbd
                assert_eq!(
                    "28b52ffd24185500001061620200292e58ee0a885a5dbd",
                    frame(PERIODIC, 5)
                        .iter()
                        .map(|b| alloc::format!("{b:02x}"))
                        .collect::<alloc::string::String>(),
                    "level 5 (lazy) on periodic input"
                );
                // Reference: 28b52ffd2418650000306161616161620100f14a11885a5dbd
                assert_eq!(
                    "28b52ffd2418650000306161616161620100f14a11885a5dbd",
                    frame(PERIODIC, 9)
                        .iter()
                        .map(|b| alloc::format!("{b:02x}"))
                        .collect::<alloc::string::String>(),
                    "level 9 (btlazy2) on periodic input"
                );

                let zeros = alloc::vec![0u8; 10_000];
                // Reference: 28b52ffd6410264d0000080001000c07de09010144e310
                assert_eq!(
                    "28b52ffd6410264d0000080001000c07de09010144e310",
                    frame(&zeros, 5)
                        .iter()
                        .map(|b| alloc::format!("{b:02x}"))
                        .collect::<alloc::string::String>(),
                    "level 5 (lazy) on 10 000 zeros"
                );
                // Reference: 28b52ffd6410264d000010000001000b8707580144e310
                assert_eq!(
                    "28b52ffd6410264d000010000001000b8707580144e310",
                    frame(&zeros, 9)
                        .iter()
                        .map(|b| alloc::format!("{b:02x}"))
                        .collect::<alloc::string::String>(),
                    "level 9 (btlazy2) on 10 000 zeros"
                );
            },
        )
    }

    /// A source larger than eight blocks must not trip the window guard.
    ///
    /// `CompressionParameters::for_size` returns sixteen blocks for a large source since the
    /// window was raised to `windowLog` 21, but `MAX_WINDOW_BLOCKS` still said eight. Release
    /// builds do not check, so every measurement passed; a debug build panicked in
    /// `set_window_blocks` with "window blocks out of range" on any input over 1 MiB. The test
    /// runs in debug, where the assertion is live, so it fails if the guard slips behind the
    /// table again.
    ///
    /// The input is all zeros on purpose: each block takes the RLE path and never enters the
    /// search, so the test pays for the header and the guard, not for a debug-build lazy2 pass
    /// over 2 MiB.
    #[test]
    fn a_source_wider_than_eight_blocks_is_accepted_and_declared() {
        with_deadline(
            "a_source_wider_than_eight_blocks_is_accepted_and_declared",
            30,
            move || {
                let block = super::super::match_generator::SLICE_SIZE;
                // One byte past sixteen blocks: `for_size` clamps to sixteen, which the guard must allow.
                let data = vec![0u8; 16 * block + 1];
                let mut output: Vec<u8> = Vec::new();
                let mut compressor = FrameCompressor::with_source_size(
                    super::CompressionLevel::Default,
                    data.len() as u64,
                );
                compressor.set_source(data.as_slice());
                compressor.set_drain(&mut output);
                compressor.compress();

                let descriptor = output[5];
                let window_log = 10 + (descriptor >> 3) as u32;
                assert_eq!(
                    21, window_log,
                    "sixteen blocks are windowLog 21, the cap the reference's levels 3 and up use"
                );
            },
        )
    }

    /// Every numeric level compresses and round-trips, in more than one band.
    ///
    /// The parameter tests pin what each row asks for and the matcher test pins that the numbers
    /// reach the loops; this is the end-to-end check that the loops actually run. 16 385 bytes is
    /// one past the 16 KiB boundary on purpose: the rows on either side ask for different
    /// strategies, and an off-by-one there is exactly what a size-keyed table breaks on.
    /// Levels 16 to 22 are the optimal parsers; the matcher must refuse them by name rather than
    /// run a weaker search under the same level number.
    #[test]
    fn every_numeric_level_now_compresses() {
        with_deadline("every_numeric_level_now_compresses", 30, move || {
            // The refusal this used to assert is gone: 18..22 are `btultra`/`btultra2` and the HC3
            // table gives them the three-byte matches they need. A level that quietly produced a
            // different frame would be worse than a refusal, so this checks the frame decodes - the
            // sequence stream is compared against the reference elsewhere (`scripts/seqparity.sh`),
            // which is where parity can actually be stated.
            let data: Vec<u8> = (0..4096usize).map(|i| (i % 251) as u8).collect();
            for level in [16i32, 18, 22] {
                let mut output: Vec<u8> = Vec::new();
                let mut compressor = FrameCompressor::with_source_size(
                    super::CompressionLevel::numeric(level),
                    data.len() as u64,
                );
                compressor.set_source(data.as_slice());
                compressor.set_drain(&mut output);
                compressor.compress();
                assert!(!output.is_empty(), "level {} produced nothing", level);
                let round = crate::tests::decode_streaming_guarded(output.clone());
                assert_eq!(data, round, "level {level}: bytes must match");
            }
        })
    }

    #[test]
    fn every_numeric_level_compresses_and_round_trips() {
        with_deadline(
            "every_numeric_level_compresses_and_round_trips",
            30,
            move || {
                // Repeats short and long, so fast, dfast, greedy and lazy all find something.
                let data: Vec<u8> = (0..200_000usize)
                    .map(|i| ((i % 251) as u8).wrapping_add(((i / 1000) % 7) as u8))
                    .collect();
                // Every runnable level on the reference's whole axis: the negative ones (row 0 with a
                // widening fast step), 0, and 1..=15. Levels 16..=22 name the optimal parsers and are
                // refused by name in `levels_with_an_unimplemented_parser_are_refused`.
                for level in -10..=22i32 {
                    for size in [1000usize, 16_385, 200_000] {
                        let source = &data[..size];
                        let parameters = crate::encoding::CompressionParameters::for_size(
                            super::CompressionLevel::numeric(level),
                            Some(source.len() as u64),
                        );
                        // Asserted, not skipped: a level that resolves to a strategy the matcher cannot
                        // run is a broken parameter table, and a test that quietly steps over it would
                        // report success for levels it never compressed. Which strategy a level gets
                        // depends on the source size, so the check is on the resolved parameters.
                        assert!(
                    parameters.strategy.is_implemented(),
                    "level {level} at {size} bytes resolves to {:?}, which the matcher refuses",
                    parameters.strategy
                );
                        let mut output: Vec<u8> = Vec::new();
                        let mut compressor = FrameCompressor::with_source_size(
                            super::CompressionLevel::numeric(level),
                            source.len() as u64,
                        );
                        compressor.set_source(source);
                        compressor.set_drain(&mut output);
                        compressor.compress();

                        let mut decoder = FrameDecoder::new();
                        let mut decoded = Vec::with_capacity(source.len());
                        decoder.decode_all_to_vec(&output, &mut decoded).unwrap();
                        assert_eq!(source, decoded.as_slice(), "level {level}, {size} bytes");
                        // A very sparse step can lose on a small, incompressible slice: `--fast=10` on a
                        // kilobyte of noise is bigger than its input in the reference too. Only levels at
                        // or above 0 are held to "smaller than the source".
                        assert!(
                            level < 0 || output.len() < source.len(),
                            "level {}, {} bytes: the frame must be smaller than the source",
                            level,
                            size
                        );
                    }
                }
            },
        )
    }

    #[test]
    #[should_panic(expected = "window blocks must be between")]
    fn window_blocks_are_bounded() {
        with_deadline("window_blocks_are_bounded", 30, move || {
            let _: FrameCompressor<&[u8], Vec<u8>, _> = FrameCompressor::with_window_blocks(
                super::CompressionLevel::Fastest,
                super::super::match_generator::MAX_WINDOW_BLOCKS + 1,
            );
        })
    }

    #[test]
    fn frame_starts_with_magic_num() {
        with_deadline("frame_starts_with_magic_num", 30, move || {
            let mock_data = [1_u8, 2, 3].as_slice();
            let mut output: Vec<u8> = Vec::new();
            let mut compressor = FrameCompressor::new(super::CompressionLevel::Uncompressed);
            compressor.set_source(mock_data);
            compressor.set_drain(&mut output);

            compressor.compress();
            assert!(output.starts_with(&MAGIC_NUM.to_le_bytes()));
        })
    }

    #[test]
    fn very_simple_raw_compress() {
        with_deadline("very_simple_raw_compress", 30, move || {
            let mock_data = [1_u8, 2, 3].as_slice();
            let mut output: Vec<u8> = Vec::new();
            let mut compressor = FrameCompressor::new(super::CompressionLevel::Uncompressed);
            compressor.set_source(mock_data);
            compressor.set_drain(&mut output);

            compressor.compress();
        })
    }

    #[test]
    fn very_simple_compress() {
        with_deadline("very_simple_compress", 30, move || {
            let mut mock_data = vec![0; 1 << 17];
            mock_data.extend(vec![1; (1 << 17) - 1]);
            mock_data.extend(vec![2; (1 << 18) - 1]);
            mock_data.extend(vec![2; 1 << 17]);
            mock_data.extend(vec![3; (1 << 17) - 1]);
            let mut output: Vec<u8> = Vec::new();
            let mut compressor = FrameCompressor::new(super::CompressionLevel::Uncompressed);
            compressor.set_source(mock_data.as_slice());
            compressor.set_drain(&mut output);

            compressor.compress();

            let mut decoder = FrameDecoder::new();
            let mut decoded = Vec::with_capacity(mock_data.len());
            decoder.decode_all_to_vec(&output, &mut decoded).unwrap();
            assert_eq!(mock_data, decoded);

            let mut decoded = Vec::new();
            zstd::stream::copy_decode(output.as_slice(), &mut decoded).unwrap();
            assert_eq!(mock_data, decoded);
        })
    }

    #[test]
    fn rle_compress() {
        with_deadline("rle_compress", 30, move || {
            let mock_data = vec![0; 1 << 19];
            let mut output: Vec<u8> = Vec::new();
            let mut compressor = FrameCompressor::new(super::CompressionLevel::Uncompressed);
            compressor.set_source(mock_data.as_slice());
            compressor.set_drain(&mut output);

            compressor.compress();

            let mut decoder = FrameDecoder::new();
            let mut decoded = Vec::with_capacity(mock_data.len());
            decoder.decode_all_to_vec(&output, &mut decoded).unwrap();
            assert_eq!(mock_data, decoded);
        })
    }

    #[test]
    fn aaa_compress() {
        with_deadline("aaa_compress", 30, move || {
            let mock_data = vec![0, 1, 3, 4, 5];
            let mut output: Vec<u8> = Vec::new();
            let mut compressor = FrameCompressor::new(super::CompressionLevel::Uncompressed);
            compressor.set_source(mock_data.as_slice());
            compressor.set_drain(&mut output);

            compressor.compress();

            let mut decoder = FrameDecoder::new();
            let mut decoded = Vec::with_capacity(mock_data.len());
            decoder.decode_all_to_vec(&output, &mut decoded).unwrap();
            assert_eq!(mock_data, decoded);

            let mut decoded = Vec::new();
            zstd::stream::copy_decode(output.as_slice(), &mut decoded).unwrap();
            assert_eq!(mock_data, decoded);
        })
    }

    /// `--no-check` must produce the frame the reference produces: header flag clear, and no
    /// trailing four bytes. Compressing the same data twice and diffing the lengths pins both.
    #[test]
    fn the_checksum_flag_can_be_cleared() {
        with_deadline("the_checksum_flag_can_be_cleared", 30, move || {
            let data =
                b"the checksum is four bytes at the end of the frame, and a flag in the header";
            let with = {
                let mut out = Vec::new();
                let mut compressor = FrameCompressor::new(super::CompressionLevel::Numeric(
                    crate::encoding::NumericLevel::new(3).unwrap(),
                ));
                compressor.set_source(&data[..]);
                compressor.set_drain(&mut out);
                compressor.compress();
                out
            };
            let without = {
                let mut out = Vec::new();
                let mut compressor = FrameCompressor::new(super::CompressionLevel::Numeric(
                    crate::encoding::NumericLevel::new(3).unwrap(),
                ));
                compressor.set_content_checksum(false);
                compressor.set_source(&data[..]);
                compressor.set_drain(&mut out);
                compressor.compress();
                out
            };
            // Four bytes shorter, and the header's descriptor differs in one bit.
            assert_eq!(with.len(), without.len() + 4);
            assert_ne!(with[4], without[4]);
            // The no-checksum frame is still a valid frame for our own decoder.
            let mut decoder = FrameDecoder::new();
            let mut decoded = Vec::with_capacity(data.len());
            decoder.decode_all_to_vec(&without, &mut decoded).unwrap();
            assert_eq!(&data[..], decoded.as_slice());
        })
    }

    #[test]
    fn checksum_two_frames_reused_compressor() {
        with_deadline("checksum_two_frames_reused_compressor", 30, move || {
            // Compress the same data twice using the same compressor and verify that:
            // 1. The checksum written in each frame matches what the decoder calculates.
            // 2. The hasher is correctly reset between frames (no cross-contamination).
            //    If the hasher were NOT reset, the second frame's calculated checksum
            //    would differ from the one stored in the frame data, causing assert_eq to fail.
            let data: Vec<u8> = (0u8..=255).cycle().take(1024).collect();

            let mut compressor = FrameCompressor::new(super::CompressionLevel::Uncompressed);

            // --- Frame 1 ---
            let mut compressed1 = Vec::new();
            compressor.set_source(data.as_slice());
            compressor.set_drain(&mut compressed1);
            compressor.compress();

            // --- Frame 2 (reuse the same compressor) ---
            let mut compressed2 = Vec::new();
            compressor.set_source(data.as_slice());
            compressor.set_drain(&mut compressed2);
            compressor.compress();

            fn decode_and_collect(compressed: &[u8]) -> (Vec<u8>, Option<u32>, Option<u32>) {
                let mut decoder = FrameDecoder::new();
                let mut source = compressed;
                decoder.reset(&mut source).unwrap();
                while !decoder.is_finished() {
                    decoder
                        .decode_blocks(&mut source, crate::decoding::BlockDecodingStrategy::All)
                        .unwrap();
                }
                let mut decoded = Vec::new();
                decoder.collect_to_writer(&mut decoded).unwrap();
                (
                    decoded,
                    decoder.get_checksum_from_data(),
                    decoder.get_calculated_checksum(),
                )
            }

            let (decoded1, chksum_from_data1, chksum_calculated1) =
                decode_and_collect(&compressed1);
            assert_eq!(decoded1, data, "frame 1: decoded data mismatch");
            assert_eq!(
                chksum_from_data1, chksum_calculated1,
                "frame 1: checksum mismatch"
            );

            let (decoded2, chksum_from_data2, chksum_calculated2) =
                decode_and_collect(&compressed2);
            assert_eq!(decoded2, data, "frame 2: decoded data mismatch");
            assert_eq!(
                chksum_from_data2, chksum_calculated2,
                "frame 2: checksum mismatch"
            );

            // Same data compressed twice must produce the same checksum.
            // If state leaked across frames, the second calculated checksum would differ.
            assert_eq!(
            chksum_from_data1, chksum_from_data2,
            "frame 1 and frame 2 should have the same checksum (same data, hash must reset per frame)"
        );
        })
    }

    #[cfg(feature = "std")]
    #[test]
    fn fuzz_targets() {
        use std::io::Read;
        fn decode_ruzstd(data: &mut dyn std::io::Read) -> Vec<u8> {
            let mut compressed = Vec::new();
            data.read_to_end(&mut compressed).unwrap();
            crate::tests::decode_streaming_guarded(compressed)
        }

        fn decode_ruzstd_writer(mut data: impl Read) -> Vec<u8> {
            let mut compressed = Vec::new();
            data.read_to_end(&mut compressed).unwrap();
            crate::tests::with_watchdog("decode_ruzstd_writer", move || {
                let mut source = compressed.as_slice();
                let mut decoder = crate::decoding::FrameDecoder::new();
                decoder.reset(&mut source).unwrap();
                let mut result = vec![];
                while !decoder.is_finished() || decoder.can_collect() > 0 {
                    decoder
                        .decode_blocks(
                            &mut source,
                            crate::decoding::BlockDecodingStrategy::UptoBytes(1024 * 1024),
                        )
                        .unwrap();
                    decoder.collect_to_writer(&mut result).unwrap();
                }
                result
            })
        }

        fn encode_zstd(data: &[u8]) -> Result<Vec<u8>, std::io::Error> {
            zstd::stream::encode_all(std::io::Cursor::new(data), 3)
        }

        fn encode_ruzstd_uncompressed(data: &mut dyn std::io::Read) -> Vec<u8> {
            let mut input = Vec::new();
            data.read_to_end(&mut input).unwrap();

            crate::encoding::compress_to_vec(
                input.as_slice(),
                crate::encoding::CompressionLevel::Uncompressed,
            )
        }

        fn encode_ruzstd_compressed(data: &mut dyn std::io::Read) -> Vec<u8> {
            let mut input = Vec::new();
            data.read_to_end(&mut input).unwrap();

            crate::encoding::compress_to_vec(
                input.as_slice(),
                crate::encoding::CompressionLevel::Fastest,
            )
        }

        fn decode_zstd(data: &[u8]) -> Result<Vec<u8>, std::io::Error> {
            let mut output = Vec::new();
            zstd::stream::copy_decode(data, &mut output)?;
            Ok(output)
        }
        if std::fs::exists("fuzz/artifacts/interop").unwrap_or(false) {
            for file in std::fs::read_dir("fuzz/artifacts/interop").unwrap() {
                if file.as_ref().unwrap().file_type().unwrap().is_file() {
                    let data = std::fs::read(file.unwrap().path()).unwrap();
                    let data = data.as_slice();
                    // Decoding
                    let compressed = encode_zstd(data).unwrap();
                    let decoded = decode_ruzstd(&mut compressed.as_slice());
                    let decoded2 = decode_ruzstd_writer(&mut compressed.as_slice());
                    assert!(
                        decoded == data,
                        "Decoded data did not match the original input during decompression"
                    );
                    assert_eq!(
                        decoded2, data,
                        "Decoded data did not match the original input during decompression"
                    );

                    // Encoding
                    // Uncompressed encoding
                    let mut input = data;
                    let compressed = encode_ruzstd_uncompressed(&mut input);
                    let decoded = decode_zstd(&compressed).unwrap();
                    assert_eq!(
                        decoded, data,
                        "Decoded data did not match the original input during compression"
                    );
                    // Compressed encoding
                    let mut input = data;
                    let compressed = encode_ruzstd_compressed(&mut input);
                    let decoded = decode_zstd(&compressed).unwrap();
                    assert_eq!(
                        decoded, data,
                        "Decoded data did not match the original input during compression"
                    );
                }
            }
        }
    }

    /// The accessor set on `FrameCompressor`, and `new_with_matcher`.
    ///
    /// Nine one-line wrappers that nothing called: `source`/`drain` and their `_mut`/`take_`
    /// variants, plus the level getter/setter and `replace_matcher`. They exist so a caller can
    /// drive the compressor without giving up ownership, and a wrapper that returns the wrong
    /// field - or `take_*` that leaves the field set - is invisible to the corpus tests, which
    /// only ever call `set_source`, `compress` and `drain`.
    ///
    /// `new_with_matcher` is the constructor for a caller who brings their own matcher; every
    /// other test uses `new`, so this path had never been built.
    #[test]
    fn accessors_and_custom_matcher_constructor() {
        with_deadline("accessors_and_custom_matcher_constructor", 30, move || {
            use super::super::match_generator::{MatchGeneratorDriver, SLICE_SIZE};
            use super::super::Matcher;
            use super::CompressionLevel;

            let data: &[u8] = b"the quick brown fox";
            let mut compressor = FrameCompressor::<&[u8], Vec<u8>, MatchGeneratorDriver>::new(
                CompressionLevel::Fastest,
            );

            // Nothing set yet: every accessor says so instead of panicking.
            assert!(compressor.source().is_none(), "source not set");
            assert!(compressor.drain().is_none(), "drain not set");
            assert!(compressor.source_mut().is_none());
            assert!(compressor.drain_mut().is_none());

            // set_source returns the previous value, which is None the first time and Some after.
            assert!(compressor.set_source(data).is_none());
            assert_eq!(
                Some(data),
                compressor.source().copied(),
                "source() must return the configured source"
            );
            assert!(compressor.source_mut().is_some());

            compressor.set_drain(Vec::new());
            assert!(
                compressor.drain().is_some(),
                "drain() must return the configured drain"
            );

            // take_* hands the value over and clears the slot - otherwise a second compress would
            // write into a drain the caller has already claimed.
            let taken = compressor.take_source().expect("source was set");
            assert_eq!(data, taken);
            assert!(
                compressor.source().is_none(),
                "take_source must clear the slot"
            );
            assert!(
                compressor.take_source().is_none(),
                "the second take_source yields None"
            );

            assert!(compressor.take_drain().is_some());
            assert!(
                compressor.drain().is_none(),
                "take_drain must clear the slot"
            );

            // `CompressionLevel` has no `PartialEq`, so the level is matched, not compared.
            assert!(matches!(
                compressor.compression_level(),
                CompressionLevel::Fastest
            ));
            let old = compressor.set_compression_level(CompressionLevel::Best);
            assert!(
                matches!(old, CompressionLevel::Fastest),
                "the setter must return the previous level"
            );
            assert!(matches!(
                compressor.compression_level(),
                CompressionLevel::Best
            ));

            // replace_matcher swaps and hands the old matcher back. The old one keeps the window
            // it was built with, which is how a caller can tell the swap apart from a reset.
            let replacement = MatchGeneratorDriver::new(SLICE_SIZE, 4);
            let old_matcher = compressor.replace_matcher(replacement);
            assert_eq!(
                2 * SLICE_SIZE as u64,
                old_matcher.window_size(),
                "the previous matcher must keep its window"
            );
            assert_eq!(
                4 * SLICE_SIZE as u64,
                compressor
                    .replace_matcher(MatchGeneratorDriver::new(SLICE_SIZE, 1))
                    .window_size(),
                "replace_matcher must return the matcher that was in place before the call"
            );

            // Built with a caller-supplied matcher instead of the default one.
            let mut custom = FrameCompressor::new_with_matcher(
                MatchGeneratorDriver::new(SLICE_SIZE, 2),
                CompressionLevel::Fastest,
            );
            assert!(
                matches!(custom.compression_level(), CompressionLevel::Fastest),
                "new_with_matcher must remember the level"
            );
            custom.set_source(data);
            custom.set_drain(Vec::new());
            custom.compress();
            let out = custom.take_drain().expect("drain");
            assert_eq!(
                &[0x28, 0xb5, 0x2f, 0xfd],
                &out[..4],
                "the frame must start with the magic"
            );
        })
    }

    /// The steps, driven by hand, write the same frame as the blocking call.
    ///
    /// This is what pulling the state out of `try_compress` is for: the frame can now be stopped
    /// between blocks. A caller that does so must not get different bytes, so the two paths are
    /// compared on a source wide enough for several blocks - one block would pass even if the
    /// state that matters (the carried tail, `savings`, the table carried between blocks) were
    /// lost, which is exactly the state now held in `FrameRun`.
    #[test]
    fn the_steps_write_the_same_frame_as_the_blocking_call() {
        with_deadline(
            "the_steps_write_the_same_frame_as_the_blocking_call",
            30,
            move || {
                use crate::encoding::{CompressionLevel, FrameCompressor};

                // Three blocks and a bit, with repetition so matches cross block boundaries.
                let mut data = alloc::vec::Vec::new();
                for i in 0..20000usize {
                    data.extend_from_slice(
                        alloc::format!("row {} of the stepping test\n", i % 37).as_bytes(),
                    );
                }
                assert!(
                    data.len() > 3 * 128 * 1024,
                    "we need an input spanning several blocks, otherwise the test checks nothing"
                );

                for level in [
                    CompressionLevel::Fastest,
                    CompressionLevel::Default,
                    CompressionLevel::Better,
                ] {
                    // The blocking call.
                    let mut blocking: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                    let mut compressor = FrameCompressor::new(level);
                    compressor.set_source(data.as_slice());
                    compressor.set_drain(&mut blocking);
                    compressor.compress();

                    // The same frame, one step at a time.
                    let mut stepwise: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                    let mut compressor = FrameCompressor::new(level);
                    compressor.set_source(data.as_slice());
                    compressor.set_drain(&mut stepwise);
                    compressor.begin_frame().expect("header");
                    loop {
                        let (block, last_block) = compressor
                            .read_block(true)
                            .expect("block")
                            .expect("the blocking path always ends its input");
                        if compressor.encode_block(block, last_block).expect("encode") {
                            break;
                        }
                    }
                    compressor.finish_frame().expect("checksum");

                    assert_eq!(
                        blocking, stepwise,
                        "a step-by-step pass at {level:?} must produce the same frame"
                    );

                    // The same compressor again: a second frame must not inherit the first one's carried
                    // tail, split level or `savings`. This is what resetting `FrameRun` in `begin_frame`
                    // buys, and it is the failure mode a reused encoder has.
                    let mut again: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                    {
                        let mut compressor = FrameCompressor::new(level);
                        compressor.set_source(data.as_slice());
                        compressor.set_drain(&mut again);
                        compressor.compress();
                        // Reuse: same object, same source, a fresh drain for the second frame.
                        let mut second: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                        compressor.set_source(data.as_slice());
                        compressor.set_drain(&mut second);
                        compressor.compress();
                        assert_eq!(
                    again, second,
                    "a second frame on the same compressor at {level:?} must match the first"
                );
                    }
                }
            },
        )
    }

    /// A multi-block frame marks only its last block, and the frame says how many blocks it has.
    ///
    /// `compress` reads block by block and sets `last_block` when the source returns zero bytes;
    /// a block that fills the buffer exactly is *not* the last one, and the next read is what
    /// discovers the end. Twelve mutants lived in that loop: `last_block = true` where it should
    /// be false, `read_bytes == len` turned into `!=`, the initial `read_bytes` set to one, and
    /// the empty-input block written with a size of one. All of them change how many bytes the
    /// frame carries, and none of them was noticed because the existing tests compress either
    /// one short block or data that is a whole number of blocks.
    ///
    /// The frame here is two full blocks plus a partial third, so the loop runs three times and
    /// the boundary cases - full block, partial block, source exhausted - all occur.
    #[test]
    fn multi_block_frames_mark_only_the_last_block() {
        with_deadline(
            "multi_block_frames_mark_only_the_last_block",
            30,
            move || {
                use super::super::match_generator::SLICE_SIZE;
                use crate::decoding::{BlockDecodingStrategy, FrameDecoder};

                let block = SLICE_SIZE;
                let mut data: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                // Distinct filler per block so a truncated or duplicated block shows up as a mismatch.
                for i in 0..2 * block {
                    data.push((i % 251) as u8);
                }
                data.extend(core::iter::repeat_n(0xA5u8, 1000));

                let mut output: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                let mut compressor = FrameCompressor::new(super::CompressionLevel::Uncompressed);
                compressor.set_source(data.as_slice());
                compressor.set_drain(&mut output);
                compressor.compress();

                // Three blocks: two full and one partial. If the loop ended a block early the count
                // would be lower, and the decoded bytes would be shorter.
                let mut decoder = FrameDecoder::new();
                let mut source = output.as_slice();
                decoder.reset(&mut source).expect("header");
                let mut decoded: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                while !decoder.is_finished() {
                    decoder
                        .decode_blocks(&mut source, BlockDecodingStrategy::All)
                        .expect("decoding");
                    decoder.collect_to_writer(&mut decoded).expect("flush");
                }
                assert_eq!(
                    3,
                    decoder.blocks_decoded(),
                    "the frame must consist of three blocks"
                );
                assert_eq!(data.len(), decoded.len(), "the length must match");
                assert_eq!(data, decoded, "data must match");

                // The reference must agree, which also checks the content checksum written at the end.
                let mut from_reference: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                zstd::stream::copy_decode(output.as_slice(), &mut from_reference)
                    .expect("the reference must read the frame");
                assert_eq!(
                    data, from_reference,
                    "the reference must return the same bytes"
                );
            },
        )
    }

    /// An empty source still produces a valid frame: one raw block of size zero.
    ///
    /// That branch writes `BlockType::Raw` with `block_size: 0` and is taken before the level
    /// dispatch, so a wrong size or a missing block header leaves the decoder reading a byte that
    /// is not there. Both the size and the type were free to change.
    #[test]
    fn an_empty_source_produces_a_valid_empty_frame() {
        with_deadline(
            "an_empty_source_produces_a_valid_empty_frame",
            30,
            move || {
                use crate::decoding::{BlockDecodingStrategy, FrameDecoder};

                let empty: &[u8] = &[];
                let mut output: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                let mut compressor = FrameCompressor::new(super::CompressionLevel::Fastest);
                compressor.set_source(empty);
                compressor.set_drain(&mut output);
                compressor.compress();

                let mut decoder = FrameDecoder::new();
                let mut source = output.as_slice();
                decoder.reset(&mut source).expect("header");
                let mut decoded: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                while !decoder.is_finished() {
                    decoder
                        .decode_blocks(&mut source, BlockDecodingStrategy::All)
                        .expect("decoding an empty frame");
                    decoder.collect_to_writer(&mut decoded).expect("flush");
                }
                assert!(decoded.is_empty(), "empty input must give empty output");
                assert_eq!(1, decoder.blocks_decoded(), "exactly one block, empty");

                let mut from_reference: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
                zstd::stream::copy_decode(output.as_slice(), &mut from_reference)
                    .expect("the reference must read the empty frame");
                assert!(from_reference.is_empty());
            },
        )
    }

    /// A window of zero blocks is refused, not silently treated as one.
    #[test]
    #[should_panic(expected = "window blocks must be between")]
    fn zero_window_blocks_are_refused() {
        with_deadline("zero_window_blocks_are_refused", 30, move || {
            let _: FrameCompressor<&[u8], alloc::vec::Vec<u8>, _> =
                FrameCompressor::with_window_blocks(super::CompressionLevel::Fastest, 0);
        })
    }
    // ---- mutation-debt tests: frame_compressor.rs ----

    use super::{FormattedDictionary, FramePhase, FseRepeat, HufRepeat};
    use crate::encoding::parameters::{CompressionParameters, Strategy};
    use crate::encoding::{CompressionLevel, Matcher, Sequence};

    /// A matcher that records the calls `FrameCompressor` makes and hands back spaces of the
    /// configured size. It replaces the real search only where the frame compressor's contract is
    /// the subject: which prefix is seeded, which flags reach the matcher, which block size is
    /// requested, and whether a job's LDM precomputation ran.
    #[derive(Default)]
    struct RecordingMatcher {
        window_size: u64,
        block_size: usize,
        requested: Vec<usize>,
        last_space: Vec<u8>,
        keep_flat: Vec<bool>,
        streaming_slides: Vec<bool>,
        stream_exact: Vec<bool>,
        reset_stream_segments: usize,
        notes: Vec<usize>,
        seeded_dictionary: Vec<Vec<u8>>,
        seeded_prefix: Vec<Vec<u8>>,
        seeded_history: Vec<Vec<u8>>,
        entropy_all_some: Vec<bool>,
        dict_hash_logs: Vec<u32>,
        dict_chain_logs: Vec<u32>,
        dict_params: Vec<CompressionParameters>,
        job_ldm: bool,
        precomputed: Vec<Vec<u8>>,
    }

    fn recording(window_size: u64, block_size: usize) -> RecordingMatcher {
        RecordingMatcher {
            window_size,
            block_size,
            ..RecordingMatcher::default()
        }
    }

    impl Matcher for RecordingMatcher {
        fn get_next_space(&mut self) -> Vec<u8> {
            let len = self.block_size;
            self.requested.push(len);
            vec![0u8; len]
        }

        fn get_next_space_sized(&mut self, len: usize) -> Vec<u8> {
            self.requested.push(len);
            vec![0u8; len]
        }

        fn get_last_space(&mut self) -> &[u8] {
            &self.last_space
        }

        fn commit_space(&mut self, space: Vec<u8>) {
            self.last_space = space;
        }

        fn skip_matching(&mut self) {}

        fn start_matching(&mut self, _handle_sequence: impl for<'a> FnMut(Sequence<'a>)) {}

        fn reset(&mut self, _level: CompressionLevel) {}

        fn window_size(&self) -> u64 {
            self.window_size
        }

        fn block_size(&self) -> usize {
            self.block_size
        }

        fn reset_for_frame(
            &mut self,
            _parameters: &CompressionParameters,
            _level: CompressionLevel,
            keep_flat_window: bool,
        ) {
            self.keep_flat.push(keep_flat_window);
        }

        fn set_streaming_slides(&mut self, enabled: bool) {
            self.streaming_slides.push(enabled);
        }

        fn reset_stream_segment(&mut self) {
            self.reset_stream_segments += 1;
        }

        fn set_stream_segments_exact(&mut self, enabled: bool) {
            self.stream_exact.push(enabled);
        }

        fn note_loaded_block(&mut self, len: usize) {
            self.notes.push(len);
        }

        fn seed_dictionary(&mut self, content: &[u8]) {
            self.seeded_dictionary.push(content.to_vec());
        }

        fn seed_prefix(&mut self, content: &[u8]) {
            self.seeded_prefix.push(content.to_vec());
        }

        fn seed_history(&mut self, content: &[u8]) {
            self.seeded_history.push(content.to_vec());
        }

        fn set_dictionary_entropy_tables(
            &mut self,
            huff: Option<&crate::huff0::huff0_encoder::HuffmanTable>,
            ll: Option<&crate::fse::fse_encoder::FSETable>,
            ml: Option<&crate::fse::fse_encoder::FSETable>,
            of: Option<&crate::fse::fse_encoder::FSETable>,
        ) {
            self.entropy_all_some
                .push(huff.is_some() && ll.is_some() && ml.is_some() && of.is_some());
        }

        fn set_dictionary_table_hash_log(&mut self, hash_log: u32) {
            self.dict_hash_logs.push(hash_log);
        }

        fn set_dictionary_table_chain_log(&mut self, chain_log: u32) {
            self.dict_chain_logs.push(chain_log);
        }

        fn set_dictionary_parameters(&mut self, parameters: CompressionParameters) {
            self.dict_params.push(parameters);
        }

        fn job_ldm_applies(&self) -> bool {
            self.job_ldm
        }

        fn precompute_job_ldm(&mut self, input: &[u8]) {
            self.precomputed.push(input.to_vec());
        }
    }

    fn recording_compressor(
        level: CompressionLevel,
        window_size: u64,
        block_size: usize,
    ) -> FrameCompressor<&'static [u8], Vec<u8>, RecordingMatcher> {
        let mut compressor =
            FrameCompressor::new_with_matcher(recording(window_size, block_size), level);
        compressor.set_drain(Vec::new());
        compressor
    }

    fn write_fse_description(out: &mut Vec<u8>, probabilities: &[i32], log: u8) {
        use crate::bit_io::BitWriter;
        use crate::fse::fse_encoder::build_table_from_probabilities;
        let table = build_table_from_probabilities(probabilities, log);
        let mut writer = BitWriter::new();
        table.write_table(&mut writer);
        out.extend_from_slice(&writer.dump());
    }

    /// A formatted dictionary with exact offsets-table probabilities, so `FormattedDictionary::parse`
    /// can be driven through every `repeat_mode` and `offcode_max` branch.
    fn formatted_dictionary_with_offsets(
        content: &[u8],
        of_probabilities: &[i32],
        huf_samples: &[u8],
    ) -> Vec<u8> {
        use crate::bit_io::BitWriter;
        use crate::huff0::huff0_encoder::{HuffmanEncoder, HuffmanTable};
        let mut raw = Vec::new();
        raw.extend_from_slice(&crate::decoding::dictionary::MAGIC_NUM);
        raw.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        let huf = HuffmanTable::build_from_data(huf_samples);
        let mut writer = BitWriter::new();
        {
            let mut encoder = HuffmanEncoder::new(&huf, &mut writer);
            assert!(
                encoder.write_table(),
                "the test huffman table must be serializable"
            );
        }
        raw.extend_from_slice(&writer.dump());
        write_fse_description(&mut raw, of_probabilities, 5);
        // ML and LL: four nonzero symbols, so both repeat modes are Check (their max symbols are
        // 52 and 35, far past the table's four symbols).
        write_fse_description(&mut raw, &[8, 8, 8, 8], 5);
        write_fse_description(&mut raw, &[8, 8, 8, 8], 5);
        for offset in [1u32, 4, 8] {
            raw.extend_from_slice(&offset.to_le_bytes());
        }
        raw.extend_from_slice(content);
        raw
    }

    fn offsets_probs_zero_at_18() -> [i32; 32] {
        let mut probabilities = [0i32; 32];
        for p in &mut probabilities[..=17] {
            *p = 1;
        }
        for p in &mut probabilities[19..=30] {
            *p = 1;
        }
        probabilities[31] = 2;
        probabilities
    }

    fn offsets_probs_zero_at_12() -> [i32; 32] {
        let mut probabilities = [0i32; 32];
        for p in &mut probabilities[..=11] {
            *p = 1;
        }
        probabilities[12] = 0;
        for p in &mut probabilities[13..=30] {
            *p = 1;
        }
        probabilities[31] = 2;
        probabilities
    }

    fn offsets_probs_len19_zero_at_16() -> [i32; 19] {
        let mut probabilities = [1i32; 19];
        probabilities[0] = 15;
        probabilities[16] = 0;
        probabilities
    }

    fn huf_samples_over(prefix_len: usize) -> Vec<u8> {
        let mut samples = Vec::new();
        for byte in 0..prefix_len {
            let count = 1 + (byte % 16);
            for _ in 0..count {
                samples.push(byte as u8);
            }
        }
        samples
    }

    #[test]
    fn debt_formatted_dictionary_parse_drives_repeat_modes_and_offcode_math() {
        with_deadline(
            "debt_formatted_dictionary_parse_drives_repeat_modes_and_offcode_math",
            30,
            move || {
                // Invalid input is None, not a panic from inside the compressor.
                assert!(
                    FormattedDictionary::parse(&[0x37, 0xa4, 0x30, 0xec]).is_none(),
                    "magic alone cannot parse"
                );
                assert!(
                    FormattedDictionary::parse(b"not a dictionary file").is_none(),
                    "wrong magic falls back to raw content"
                );

                let content = [b'x'; 8];
                let all_bytes = huf_samples_over(256);
                let raw_valid = formatted_dictionary_with_offsets(
                    &content,
                    &offsets_probs_zero_at_18(),
                    &all_bytes,
                );
                let parsed = FormattedDictionary::parse(&raw_valid).expect("valid dictionary");
                assert_eq!(parsed.content, content);
                assert_eq!(parsed.rep_offsets, [1, 4, 8]);
                // All 256 weights nonzero => the dictionary table is Valid. The offsets table covers
                // symbols 0..=17 and has a zero at 18: content 8 resolves offcode_max=17, so Valid.
                assert_eq!(parsed.huf_repeat, HufRepeat::Valid);
                assert_eq!(parsed.of_repeat, FseRepeat::Valid);
                assert_eq!(parsed.ll_repeat, FseRepeat::Check);
                assert_eq!(parsed.ml_repeat, FseRepeat::Check);

                // Zero inside 0..=17 makes offsets Check while a shrunken offcode_max (10 or 3) would
                // wrongly ignore the zero and call it Valid.
                let raw_zero12 = formatted_dictionary_with_offsets(
                    &content,
                    &offsets_probs_zero_at_12(),
                    &all_bytes,
                );
                let parsed = FormattedDictionary::parse(&raw_zero12).expect("valid dictionary");
                assert_eq!(parsed.of_repeat, FseRepeat::Check);

                // A content past 32767 distinguishes `u32::MAX - 128 KiB` from `u32::MAX / 128 KiB`.
                let large_content = vec![0u8; 40_000];
                let raw_large = formatted_dictionary_with_offsets(
                    &large_content,
                    &offsets_probs_zero_at_18(),
                    &all_bytes,
                );
                let parsed = FormattedDictionary::parse(&raw_large).expect("valid dictionary");
                assert_eq!(parsed.of_repeat, FseRepeat::Valid);
                assert_eq!(parsed.content.len(), 40_000);

                // Content 150000 resolves offcode_max=18; the zero at 16 makes this Check, while
                // `content - 128 KiB` (offcode_max 14) would miss the zero and answer Valid.
                let mid_content = vec![0u8; 150_000];
                let raw_mid = formatted_dictionary_with_offsets(
                    &mid_content,
                    &offsets_probs_len19_zero_at_16(),
                    &all_bytes,
                );
                let parsed = FormattedDictionary::parse(&raw_mid).expect("valid dictionary");
                assert_eq!(parsed.of_repeat, FseRepeat::Check);
                assert_eq!(parsed.content.len(), 150_000);

                // A Huffman table over a strict prefix of the alphabet has all weights nonzero but
                // length != 256: Check, not Valid.
                let partial_samples = huf_samples_over(16);
                let raw_partial = formatted_dictionary_with_offsets(
                    &content,
                    &offsets_probs_zero_at_18(),
                    &partial_samples,
                );
                let parsed = FormattedDictionary::parse(&raw_partial).expect("valid dictionary");
                assert_eq!(
                    parsed.huf_repeat,
                    HufRepeat::Check,
                    "weights shorter than 256 are only Check even when none is zero"
                );
            },
        )
    }

    #[test]
    fn debt_repeat_mode_checks_every_symbol_up_to_the_format_maximum() {
        with_deadline(
            "debt_repeat_mode_checks_every_symbol_up_to_the_format_maximum",
            30,
            move || {
                use super::repeat_mode;
                // Short table: length <= max_symbol_value.
                assert_eq!(repeat_mode(&[2, 2, 2, 2], 35), FseRepeat::Check);
                // Exactly max+1 nonzero entries => Valid.
                let full = vec![1i32; 36];
                assert_eq!(repeat_mode(&full, 35), FseRepeat::Valid);
                // A zero inside 0..=max => Check; a zero past max is ignored.
                let mut zero_inside = full.clone();
                zero_inside[12] = 0;
                assert_eq!(repeat_mode(&zero_inside, 35), FseRepeat::Check);
                let mut zero_outside = full.clone();
                zero_outside.push(0);
                assert_eq!(repeat_mode(&zero_outside, 35), FseRepeat::Valid);
                assert_eq!(repeat_mode(&[1i32; 18], 17), FseRepeat::Valid);
                assert_eq!(repeat_mode(&[1i32; 17], 17), FseRepeat::Check);
            },
        )
    }

    fn long_compressor(
        level: i32,
        src_size: Option<u64>,
    ) -> FrameCompressor<
        &'static [u8],
        Vec<u8>,
        crate::encoding::match_generator::MatchGeneratorDriver,
    > {
        match src_size {
            Some(size) => FrameCompressor::with_source_size(CompressionLevel::numeric(level), size),
            None => FrameCompressor::new(CompressionLevel::numeric(level)),
        }
    }

    #[test]
    fn debt_long_distance_matching_resolves_the_reference_window_and_ldm_parameters() {
        with_deadline(
            "debt_long_distance_matching_resolves_the_reference_window_and_ldm_parameters",
            30,
            move || {
                use crate::encoding::ldm::LdmParams;
                // (src_size, requested window_log, expected effective window_log, expected window_blocks)
                let cases = [
                    (Some(0u64), 18u32, 18u32, 2usize),
                    (Some(1), 18, 10, 1),
                    (Some(32), 18, 10, 1),
                    (Some(64), 18, 10, 1),
                    (Some(8192), 18, 13, 1),
                    (Some(10_000), 18, 14, 1),
                    (Some(1_000_000), 18, 18, 2),
                    (Some(4_000_000), 19, 19, 4),
                    (None, 18, 18, 2),
                ];
                for (size, requested, expected_log, expected_blocks) in cases {
                    let mut compressor = long_compressor(1, size);
                    compressor.set_long_distance_matching(requested);
                    assert_eq!(
                        expected_log,
                        compressor.parameters().window_log,
                        "size {size:?}, --long={requested}"
                    );
                    assert_eq!(
                        expected_blocks,
                        compressor.parameters().window_blocks,
                        "size {size:?}, --long={requested}: blocks"
                    );
                    assert_eq!(
                        1usize << expected_log,
                        compressor.state.matcher.window_size() as usize,
                        "matcher window for size {size:?}"
                    );
                    let ldm = compressor
                        .state
                        .matcher
                        .ldm_params()
                        .expect("LDM installed");
                    assert_eq!(expected_log, ldm.window_log);
                }

                // Custom LDM parameters survive set_long_distance_matching and are adjusted with the
                // strategy's reference id.
                let mut compressor = long_compressor(19, Some(4_000_000));
                compressor.set_ldm_parameters(20, 33, 5, 7);
                compressor.set_long_distance_matching(19);
                let mut expected = LdmParams::new(19);
                expected.hash_log = 20;
                expected.min_match_length = 33;
                expected.bucket_size_log = 5;
                expected.hash_rate_log = 7;
                expected.adjust(Strategy::BtUltra2.reference_id());
                assert_eq!(compressor.state.matcher.ldm_params(), Some(expected));

                // The default derivation also has to reach the matcher (install_ldm_params is not a no-op).
                let mut default_ldm = long_compressor(1, Some(100_000));
                default_ldm.set_long_distance_matching(18);
                let mut expected_default = LdmParams::new(17);
                expected_default.adjust(Strategy::Fast.reference_id());
                assert_eq!(
                    default_ldm.state.matcher.ldm_params(),
                    Some(expected_default)
                );
                default_ldm.clear_long_distance_matching();
                assert_eq!(default_ldm.state.matcher.ldm_params(), None);
                assert!(default_ldm.parameters().window_log == 17);

                // A dictionary adds its size to the source before the clamp.
                let mut with_dict = long_compressor(1, Some(10_000));
                with_dict.set_dictionary(vec![0u8; 100_000], None);
                with_dict.set_long_distance_matching(18);
                // src 10000 + dict 100000 = 110000 => src_log 17, min(18,17)=17.
                assert_eq!(with_dict.parameters().window_log, 17);
                assert_eq!(with_dict.state.matcher.window_size() as usize, 1usize << 17);
            },
        )
    }

    #[test]
    fn debt_parameter_setters_change_the_state_and_the_matcher_window() {
        with_deadline(
            "debt_parameter_setters_change_the_state_and_the_matcher_window",
            30,
            move || {
                let level = CompressionLevel::numeric(1);
                // set_size_hint chooses a row for the hint but leaves the pledge unset.
                let mut compressor: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::new(level);
                compressor.set_size_hint(4096);
                let expected = CompressionParameters::for_size(level, Some(4096));
                assert_eq!(compressor.parameters(), &expected);
                assert_eq!(compressor.pledged_size(), None);
                assert_eq!(
                    4096,
                    compressor.state.matcher.window_size() as usize,
                    "narrow row window"
                );
                // A pledged size makes the hint a no-op.
                let mut pledged: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::with_source_size(level, 65_536);
                let before = *pledged.parameters();
                pledged.set_size_hint(4096);
                assert_eq!(pledged.parameters(), &before);
                assert_eq!(pledged.pledged_size(), Some(65_536));

                // set_compression_parameter_overrides applies the override and rebuilds the matcher window.
                let mut overridden: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::with_source_size(level, 1_000_000);
                let overrides = crate::encoding::parameters::CompressionParameterOverrides {
                    window_log: Some(18),
                    hash_log: Some(14),
                    strategy: Some(2),
                    ..Default::default()
                };
                let base = *overridden.parameters();
                overridden.set_compression_parameter_overrides(&overrides);
                let expected = base.with_overrides(&overrides, Some(1_000_000));
                assert_eq!(overridden.parameters(), &expected);
                assert_ne!(overridden.parameters(), &base);
                assert_eq!(
                    1usize << expected.window_log,
                    overridden.state.matcher.window_size() as usize
                );

                // set_target_c_block_size writes the field, including zero.
                let mut target: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::new(level);
                assert_eq!(0, target.state.target_c_block_size);
                target.set_target_c_block_size(16_384);
                assert_eq!(16_384, target.state.target_c_block_size);
                target.set_target_c_block_size(0);
                assert_eq!(0, target.state.target_c_block_size);

                // set_ldm_parameters stores all four values even before --long turns LDM on.
                let mut ldm: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::new(level);
                ldm.set_ldm_parameters(21, 34, 6, 8);
                assert_eq!(21, ldm.state.ldm_hash_log);
                assert_eq!(34, ldm.state.ldm_min_match);
                assert_eq!(6, ldm.state.ldm_bucket_size_log);
                assert_eq!(8, ldm.state.ldm_hash_rate_log);
                assert_eq!(None, ldm.state.matcher.ldm_params());
            },
        )
    }

    #[test]
    fn debt_set_matcher_window_uses_the_row_below_one_block_and_blocks_above() {
        with_deadline(
            "debt_set_matcher_window_uses_the_row_below_one_block_and_blocks_above",
            30,
            move || {
                use crate::encoding::match_generator::SLICE_SIZE;
                // Below one 128 KiB block the row's windowLog is authoritative (4096 => 12).
                let p4096 =
                    CompressionParameters::for_size(CompressionLevel::numeric(1), Some(4096));
                let mut c: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::new(CompressionLevel::numeric(1));
                c.state.parameters = p4096;
                super::FrameCompressor::<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                >::set_matcher_window(&mut c.state.matcher, &p4096);
                assert_eq!(4096, c.state.matcher.window_size() as usize);

                // At and above one block the block count is authoritative.
                let p_large =
                    CompressionParameters::for_size(CompressionLevel::numeric(1), Some(1_000_000));
                let mut c2: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::new(CompressionLevel::numeric(1));
                super::FrameCompressor::<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                >::set_matcher_window(&mut c2.state.matcher, &p_large);
                let expected = p_large
                    .window_blocks
                    .max(1)
                    .saturating_mul(SLICE_SIZE)
                    .min(super::MAX_WINDOW_BLOCKS * SLICE_SIZE);
                assert_eq!(expected, c2.state.matcher.window_size() as usize);
                // window_blocks zero still allocates one block.
                let mut zero_blocks = p_large;
                zero_blocks.window_blocks = 0;
                let mut c3: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::new(CompressionLevel::numeric(1));
                super::FrameCompressor::<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                >::set_matcher_window(&mut c3.state.matcher, &zero_blocks);
                assert_eq!(SLICE_SIZE, c3.state.matcher.window_size() as usize);
                // At exactly one block the row window equals one block, but the block count stays
                // authoritative when it asks for more than one.
                let mut at_block = p_large;
                at_block.window_log = 17;
                at_block.window_blocks = 2;
                let mut c4: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::new(CompressionLevel::numeric(1));
                super::FrameCompressor::<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                >::set_matcher_window(&mut c4.state.matcher, &at_block);
                assert_eq!(2 * SLICE_SIZE, c4.state.matcher.window_size() as usize);
            },
        )
    }

    #[test]
    fn debt_recompute_parameters_for_dictionary_covers_every_attach_strategy_and_cutoff() {
        with_deadline(
            "debt_recompute_parameters_for_dictionary_covers_every_attach_strategy_and_cutoff",
            30,
            move || {
                let cases: &[(i32, u64, usize, u64)] = &[
                    // (level, source, dict, attach cutoff)
                    (1, 8192, 4096, 8 * 1024),
                    (1, 8193, 4096, 8 * 1024),
                    (3, 16_384, 4096, 16 * 1024),
                    (3, 16_385, 4096, 16 * 1024),
                    (19, 8192, 4096, 8 * 1024),
                    (19, 8193, 4096, 8 * 1024),
                ];
                for &(level, src_size, dict_size, cutoff) in cases {
                    let comp_level = CompressionLevel::numeric(level);
                    let mut compressor: FrameCompressor<
                        &'static [u8],
                        Vec<u8>,
                        crate::encoding::match_generator::MatchGeneratorDriver,
                    > = FrameCompressor::with_source_size(comp_level, src_size);
                    compressor.recompute_parameters_for_dictionary(dict_size);
                    let total = src_size + dict_size as u64;
                    let outer = CompressionParameters::for_size(comp_level, Some(total));
                    let dict_row =
                        CompressionParameters::for_size(comp_level, Some(dict_size as u64 + 500));
                    let attach = src_size <= cutoff
                        && matches!(
                            outer.strategy,
                            Strategy::Fast | Strategy::DFast | Strategy::BtUltra2
                        );
                    let expected = if attach {
                        let mut row = CompressionParameters::for_size_attached_dictionary(
                            comp_level, src_size,
                        );
                        if outer.strategy.uses_bt_tree() {
                            row.search_log = dict_row.search_log;
                            row.min_match = dict_row.min_match;
                            row.target_length = dict_row.target_length;
                        } else {
                            row.min_match = dict_row.min_match;
                        }
                        row
                    } else {
                        let mut row = dict_row;
                        row.window_log = outer.window_log;
                        row.window_blocks = outer.window_blocks;
                        row
                    };
                    assert_eq!(
                        expected,
                        *compressor.parameters(),
                        "level {level} src {src_size} dict {dict_size} attach={attach}"
                    );
                    assert_eq!(
                        attach.then_some(dict_row.hash_log.unwrap_or(0)),
                        compressor.state.dictionary_table_hash_log,
                        "hash log for level {level} src {src_size}"
                    );
                    assert_eq!(
                        attach.then_some(dict_row.chain_log.unwrap_or(0)),
                        compressor.state.dictionary_table_chain_log
                    );
                    assert_eq!(
                        attach.then_some(dict_row),
                        compressor.state.dictionary_parameters
                    );
                }

                // dict_size + 500, not - 500 or * 500: pick a size whose two rows straddle a band edge.
                let comp_level = CompressionLevel::numeric(3);
                for dict_size in [16_384usize, 130_000, 300_000] {
                    let mut compressor: FrameCompressor<
                        &'static [u8],
                        Vec<u8>,
                        crate::encoding::match_generator::MatchGeneratorDriver,
                    > = FrameCompressor::with_source_size(comp_level, 100_000);
                    compressor.recompute_parameters_for_dictionary(dict_size);
                    let dict_row =
                        CompressionParameters::for_size(comp_level, Some(dict_size as u64 + 500));
                    let outer = CompressionParameters::for_size(
                        comp_level,
                        Some(100_000 + dict_size as u64),
                    );
                    let mut expected = dict_row;
                    expected.window_log = outer.window_log;
                    expected.window_blocks = outer.window_blocks;
                    assert_eq!(
                        &expected,
                        compressor.parameters(),
                        "dict row for dict_size {dict_size}"
                    );
                }

                // No pledge: recompute is a no-op.
                let mut unpledged: FrameCompressor<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                > = FrameCompressor::new(CompressionLevel::numeric(1));
                let before = *unpledged.parameters();
                unpledged.recompute_parameters_for_dictionary(10_000);
                assert_eq!(&before, unpledged.parameters());
            },
        )
    }

    #[test]
    fn debt_mt_plan_matches_the_reference_formula_across_strategies_and_ldm() {
        with_deadline(
            "debt_mt_plan_matches_the_reference_formula_across_strategies_and_ldm",
            30,
            move || {
                use crate::encoding::parameters::CompressionParameters;
                struct Case {
                    strategy: Strategy,
                    window_log: u32,
                    chain_log: Option<u32>,
                    ldm: bool,
                    job_size: Option<u64>,
                    expected: (usize, usize),
                }
                let cases = [
                    Case {
                        strategy: Strategy::BtUltra2,
                        window_log: 22,
                        chain_log: Some(22),
                        ldm: false,
                        job_size: None,
                        expected: (16 << 20, 4 << 20),
                    },
                    Case {
                        strategy: Strategy::BtOpt,
                        window_log: 18,
                        chain_log: Some(18),
                        ldm: false,
                        job_size: None,
                        expected: (1 << 20, 128 << 10),
                    },
                    Case {
                        strategy: Strategy::BtUltra,
                        window_log: 18,
                        chain_log: Some(18),
                        ldm: false,
                        job_size: None,
                        expected: (1 << 20, 128 << 10),
                    },
                    Case {
                        strategy: Strategy::BtLazy2,
                        window_log: 21,
                        chain_log: Some(21),
                        ldm: false,
                        job_size: None,
                        expected: (8 << 20, 512 << 10),
                    },
                    Case {
                        strategy: Strategy::Lazy { depth: 2 },
                        window_log: 20,
                        chain_log: Some(20),
                        ldm: false,
                        job_size: None,
                        expected: (4 << 20, 256 << 10),
                    },
                    Case {
                        strategy: Strategy::Fast,
                        window_log: 15,
                        chain_log: Some(15),
                        ldm: false,
                        job_size: None,
                        expected: (1 << 20, 4 << 10),
                    },
                    Case {
                        strategy: Strategy::Fast,
                        window_log: 3,
                        chain_log: None,
                        ldm: false,
                        job_size: None,
                        expected: (1 << 20, 0),
                    },
                    // LDM: tree strategies reduce cycle_log by one; lazy leaves chain_log alone.
                    Case {
                        strategy: Strategy::BtLazy2,
                        window_log: 24,
                        chain_log: Some(21),
                        ldm: true,
                        job_size: None,
                        expected: (8 << 20, 512 << 10),
                    },
                    Case {
                        strategy: Strategy::BtUltra2,
                        window_log: 24,
                        chain_log: Some(19),
                        ldm: true,
                        job_size: None,
                        expected: (2 << 20, 512 << 10),
                    },
                    Case {
                        strategy: Strategy::Lazy { depth: 2 },
                        window_log: 26,
                        chain_log: Some(25),
                        ldm: true,
                        job_size: None,
                        expected: (256 << 20, 16 << 20),
                    },
                    Case {
                        strategy: Strategy::Fast,
                        window_log: 25,
                        chain_log: None,
                        ldm: true,
                        job_size: None,
                        expected: (2 << 20, 64 << 10),
                    },
                    // Explicit job size clamps to [512 KiB, 1 GiB].
                    Case {
                        strategy: Strategy::Fast,
                        window_log: 15,
                        chain_log: None,
                        ldm: false,
                        job_size: Some(1000),
                        expected: (512 << 10, 4 << 10),
                    },
                    Case {
                        strategy: Strategy::Fast,
                        window_log: 15,
                        chain_log: None,
                        ldm: false,
                        job_size: Some(512 << 10),
                        expected: (512 << 10, 4 << 10),
                    },
                    Case {
                        strategy: Strategy::Fast,
                        window_log: 15,
                        chain_log: None,
                        ldm: false,
                        job_size: Some(2 << 20),
                        expected: (2 << 20, 4 << 10),
                    },
                    Case {
                        strategy: Strategy::Fast,
                        window_log: 15,
                        chain_log: None,
                        ldm: false,
                        job_size: Some(3 << 29),
                        expected: (1 << 30, 4 << 10),
                    },
                    // job_size below overlap is raised to overlap.
                    Case {
                        strategy: Strategy::Fast,
                        window_log: 23,
                        chain_log: None,
                        ldm: false,
                        job_size: Some(512 << 10),
                        expected: (1 << 20, 1 << 20),
                    },
                ];
                for (index, case) in cases.iter().enumerate() {
                    let mut parameters =
                        CompressionParameters::from_level(CompressionLevel::Fastest);
                    parameters.strategy = case.strategy;
                    parameters.window_log = case.window_log;
                    parameters.chain_log = case.chain_log;
                    let mut compressor: FrameCompressor<
                        &'static [u8],
                        Vec<u8>,
                        crate::encoding::match_generator::MatchGeneratorDriver,
                    > = FrameCompressor::with_parameters(parameters, None);
                    compressor.ldm_enabled = case.ldm;
                    compressor.mt_job_size = case.job_size.map(|size| size as usize as u64);
                    assert_eq!(
                        case.expected,
                        compressor.mt_job_plan(),
                        "case {index}: strategy {:?}, window {}, ldm {}, job {:?}",
                        case.strategy,
                        case.window_log,
                        case.ldm,
                        case.job_size
                    );
                }
            },
        )
    }

    fn fnv1a64(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    fn mt_input(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn debt_mt_layout_frame_matches_the_reference_golden_and_assembles_from_jobs() {
        with_deadline(
            "debt_mt_layout_frame_matches_the_reference_golden_and_assembles_from_jobs",
            30,
            move || {
                // Golden from zstd 1.6.0 MT build: `-1 --jobsize=512K -T4 -c` on (i % 251).
                let cases: &[(usize, usize, u64)] = &[
                    (525_312, 325, 0x10c3_d75f_9774_8ca8),
                    (600_000, 326, 0x7f69_4f9c_1f8a_3ac6),
                    (0, 13, 0x804a_2363_e726_723c),
                ];
                for &(size, expected_len, expected_hash) in cases {
                    let data = mt_input(size);
                    let level = CompressionLevel::numeric(1);

                    // The sequential MT path (`try_compress_mt`).
                    let mut mt: FrameCompressor<
                        &[u8],
                        Vec<u8>,
                        crate::encoding::match_generator::MatchGeneratorDriver,
                    > = FrameCompressor::with_source_size(level, size as u64);
                    mt.set_mt_layout(true);
                    mt.set_job_size(512 * 1024);
                    mt.set_source(data.as_slice());
                    mt.set_drain(Vec::new());
                    mt.try_compress().expect("mt frame");
                    let mt_out = mt.take_drain().expect("mt drain");
                    assert_eq!(expected_len, mt_out.len(), "size {size}: MT frame length");
                    assert_eq!(
                        expected_hash,
                        fnv1a64(&mt_out),
                        "size {size}: MT frame bytes differ from the reference"
                    );

                    // The job API, assembled in job order, must be the same frame.
                    let mut configured: FrameCompressor<
                        &'static [u8],
                        Vec<u8>,
                        crate::encoding::match_generator::MatchGeneratorDriver,
                    > = FrameCompressor::with_source_size(level, size as u64);
                    configured.set_mt_layout(true);
                    configured.set_job_size(512 * 1024);
                    let (job_size, overlap) = configured.mt_job_plan();
                    let mut assembled = Vec::new();
                    let mut offset = 0usize;
                    let mut first = true;
                    let mut frame_hasher = crate::xxhash64::XxHash64::with_seed(0);
                    frame_hasher.write(&data);
                    let checksum = frame_hasher.finish() as u32;
                    let mut job_calls = 0usize;
                    loop {
                        job_calls += 1;
                        assert!(job_calls < 10_000, "job assembly loop must terminate");
                        let len = (size - offset).min(job_size);
                        let last = offset + len == size;
                        let prefix = if first || overlap == 0 {
                            None
                        } else {
                            Some(&data[offset - overlap..offset])
                        };
                        let mut job = configured.mt_job_encoder(first);
                        job.try_compress_mt_job(
                            &data[offset..offset + len],
                            prefix,
                            first,
                            last,
                            Some(checksum),
                        )
                        .expect("job");
                        assembled.extend_from_slice(job.drain().expect("job drain"));
                        if last {
                            break;
                        }
                        offset += len;
                        first = false;
                    }
                    assert_eq!(
                        mt_out, assembled,
                        "size {size}: jobs assembled out of order or with wrong prefix/checksum"
                    );
                }
            },
        )
    }

    #[test]
    fn debt_mt_job_ldm_precomputation_honours_first_and_the_512k_boundary() {
        with_deadline(
            "debt_mt_job_ldm_precomputation_honours_first_and_the_512k_boundary",
            30,
            move || {
                // Unit-scope recording matcher: observe exactly when precompute_job_ldm is called.
                let boundary = 512 * 1024;
                for (first, input_len, job_ldm, expected_calls) in [
                    (true, boundary, true, 0usize),
                    (true, boundary + 1, true, 1),
                    (false, boundary + 1, true, 0),
                    (true, boundary + 1, false, 0),
                ] {
                    let mut matcher = recording(1 << 18, 1024);
                    matcher.job_ldm = job_ldm;
                    let mut compressor: FrameCompressor<&'static [u8], Vec<u8>, RecordingMatcher> =
                        FrameCompressor::new_with_matcher(matcher, CompressionLevel::Uncompressed);
                    compressor.set_drain(Vec::new());
                    let input = vec![0u8; input_len];
                    compressor
                        .try_compress_mt_job(&input, None, first, true, Some(0))
                        .expect("job");
                    assert_eq!(
                        expected_calls,
                        compressor.state.matcher.precomputed.len(),
                        "first={first}, len={input_len}, job_ldm={job_ldm}"
                    );
                }
            },
        )
    }

    #[test]
    fn debt_mt_job_checksum_and_hasher_skip_follow_the_caller_contract() {
        with_deadline(
            "debt_mt_job_checksum_and_hasher_skip_follow_the_caller_contract",
            30,
            move || {
                let fresh = crate::xxhash64::XxHash64::with_seed(0).finish();
                let input = b"the job payload that must be hashed or skipped";

                // frame_checksum Some => the caller supplied the whole-frame checksum; skip hashing.
                let mut with_checksum: FrameCompressor<&'static [u8], Vec<u8>, RecordingMatcher> =
                    FrameCompressor::new_with_matcher(
                        recording(1 << 18, 1024),
                        CompressionLevel::Uncompressed,
                    );
                with_checksum.set_drain(Vec::new());
                with_checksum
                    .try_compress_mt_job(input, None, true, true, Some(0xdead_beef))
                    .unwrap();
                assert_eq!(
                    fresh,
                    with_checksum.hasher.finish(),
                    "frame_checksum Some must skip the hasher"
                );
                let out = with_checksum.take_drain().unwrap();
                assert!(
                    out.windows(4).any(|w| w == 0xdead_beefu32.to_le_bytes()),
                    "supplied checksum must close the frame"
                );
                assert!(out.windows(input.len()).any(|w| w == input));

                // content_checksum false => no checksum is written and hashing is skipped.
                let mut no_checksum: FrameCompressor<&'static [u8], Vec<u8>, RecordingMatcher> =
                    FrameCompressor::new_with_matcher(
                        recording(1 << 18, 1024),
                        CompressionLevel::Uncompressed,
                    );
                no_checksum.content_checksum = false;
                no_checksum.set_drain(Vec::new());
                no_checksum
                    .try_compress_mt_job(input, None, true, true, None)
                    .unwrap();
                assert_eq!(
                    fresh,
                    no_checksum.hasher.finish(),
                    "no checksum means no hashing"
                );

                // Checked frame with no caller checksum => the job hashes its input and writes it.
                let mut self_hashed: FrameCompressor<&'static [u8], Vec<u8>, RecordingMatcher> =
                    FrameCompressor::new_with_matcher(
                        recording(1 << 18, 1024),
                        CompressionLevel::Uncompressed,
                    );
                self_hashed.set_drain(Vec::new());
                self_hashed
                    .try_compress_mt_job(input, None, true, true, None)
                    .unwrap();
                let mut expected_hasher = crate::xxhash64::XxHash64::with_seed(0);
                expected_hasher.write(input);
                assert_eq!(expected_hasher.finish(), self_hashed.hasher.finish());
                let out = self_hashed.take_drain().unwrap();
                assert!(out
                    .windows(4)
                    .any(|w| w == (expected_hasher.finish() as u32).to_le_bytes()));
            },
        )
    }

    #[test]
    fn debt_begin_job_seeds_trimmed_dictionaries_prefixes_and_entropy_tables() {
        with_deadline(
            "debt_begin_job_seeds_trimmed_dictionaries_prefixes_and_entropy_tables",
            30,
            move || {
                use super::History;
                let dictionary: Vec<u8> = (1u8..=10).collect();
                let window = 4u64;

                // Plain dictionary longer than the window: only the tail is seeded.
                let mut c = recording_compressor(CompressionLevel::numeric(1), window, 16);
                c.state.history = Some(History::Dictionary(dictionary.clone()));
                c.begin_job(true, None, true).unwrap();
                assert_eq!(
                    vec![dictionary[6..].to_vec()],
                    c.state.matcher.seeded_dictionary
                );
                assert!(c.state.matcher.seeded_prefix.is_empty());
                assert_eq!(Some(&true), c.state.matcher.streaming_slides.first());
                assert_eq!(Some(&false), c.state.matcher.keep_flat.first());
                assert_eq!(1, c.state.matcher.reset_stream_segments);
                assert_eq!(FramePhase::Block, c.frame.phase);
                assert!(c.frame.output.len() >= 4);

                // A prefix is not cut to the window and uses seed_prefix.
                let mut c = recording_compressor(CompressionLevel::numeric(1), window, 16);
                c.state.history = Some(History::Prefix(dictionary.clone()));
                c.begin_job(true, None, true).unwrap();
                assert_eq!(vec![dictionary.clone()], c.state.matcher.seeded_prefix);
                assert!(c.state.matcher.seeded_dictionary.is_empty());
                assert_eq!(Some(&false), c.state.matcher.keep_flat.first());

                // An attached dictionary is not cut to the window either.
                let mut c = recording_compressor(CompressionLevel::numeric(1), window, 16);
                c.state.history = Some(History::Dictionary(dictionary.clone()));
                c.state.dictionary_table_hash_log = Some(15);
                c.state.dictionary_table_chain_log = Some(14);
                c.state.dictionary_parameters = Some(c.state.parameters);
                c.begin_job(true, None, true).unwrap();
                assert_eq!(vec![dictionary.clone()], c.state.matcher.seeded_dictionary);
                assert_eq!(vec![15], c.state.matcher.dict_hash_logs);
                assert_eq!(vec![14], c.state.matcher.dict_chain_logs);
                assert_eq!(1, c.state.matcher.dict_params.len());

                // A prefix longer than the window is trimmed to its tail.
                let mut c = recording_compressor(CompressionLevel::numeric(1), window, 16);
                c.begin_job(true, Some(&dictionary), true).unwrap();
                assert_eq!(
                    vec![dictionary[6..].to_vec()],
                    c.state.matcher.seeded_history
                );

                // MT layout tells the matcher not to slide the stream window.
                let mut c = recording_compressor(CompressionLevel::numeric(1), window, 16);
                c.mt_layout = true;
                c.begin_job(false, None, true).unwrap();
                assert_eq!(Some(&false), c.state.matcher.streaming_slides.first());
                assert!(
                    c.frame.output.is_empty(),
                    "write_header=false writes no header"
                );

                // A formatted dictionary with HufRepeat::Valid seeds the entropy tables; Check does not.
                let valid_bytes = formatted_dictionary_with_offsets(
                    &[b'x'; 8],
                    &offsets_probs_zero_at_18(),
                    &huf_samples_over(256),
                );
                let parsed = FormattedDictionary::parse(&valid_bytes).expect("valid dictionary");
                assert_eq!(HufRepeat::Valid, parsed.huf_repeat);
                let mut c = recording_compressor(CompressionLevel::numeric(1), window, 16);
                c.state.history = Some(History::FormattedDictionary(parsed.clone()));
                c.begin_job(true, None, true).unwrap();
                assert_eq!(vec![true], c.state.matcher.entropy_all_some);
                assert_eq!(Some(HufRepeat::Valid), Some(c.state.huf_repeat));

                let mut check_dict = parsed;
                check_dict.huf_repeat = HufRepeat::Check;
                let mut c = recording_compressor(CompressionLevel::numeric(1), window, 16);
                c.state.history = Some(History::FormattedDictionary(check_dict));
                c.begin_job(true, None, true).unwrap();
                assert!(
                    c.state.matcher.entropy_all_some.is_empty(),
                    "Check does not seed"
                );
                assert_eq!(Some(HufRepeat::Check), Some(c.state.huf_repeat));

                // Header state: singleSegment follows content_size && src <= window.
                for (content_size, src_size, single) in [
                    (true, Some(4u64), true),
                    (true, Some(5), false),
                    (false, Some(4), false),
                ] {
                    let mut c = recording_compressor(CompressionLevel::numeric(1), window, 16);
                    c.content_size = content_size;
                    c.state.src_size = src_size;
                    c.frame.defer_header = true;
                    c.begin_job(true, None, true).unwrap();
                    let header = c.frame.pending_header.as_ref().expect("deferred header");
                    assert_eq!(single, header.single_segment, "{content_size} {src_size:?}");
                    assert_eq!(if single { None } else { Some(window) }, header.window_size);
                }

                // Output buffer reuse: capacity 0 allocates the 130 KiB scratch, nonzero is cleared in place.
                let mut fresh_output =
                    recording_compressor(CompressionLevel::numeric(1), window, 16);
                fresh_output.begin_job(false, None, true).unwrap();
                assert!(
                    fresh_output.frame.output.capacity() >= 130 * 1024,
                    "the frame output must be preallocated for a full block"
                );
                let mut reused = recording_compressor(CompressionLevel::numeric(1), window, 16);
                reused.frame.output = Vec::with_capacity(77);
                reused.begin_job(false, None, true).unwrap();
                assert_eq!(77, reused.frame.output.capacity(), "clear keeps capacity");
            },
        )
    }

    #[test]
    fn debt_read_block_from_splits_borrowed_and_streamed_input_at_exact_boundaries() {
        with_deadline(
            "debt_read_block_from_splits_borrowed_and_streamed_input_at_exact_boundaries",
            30,
            move || {
                // Helper constructs a compressor in stream mode over a recording matcher.
                let stream = |block_size: usize, stream_in: Vec<u8>, stream_pos: usize| {
                    let mut c =
                        recording_compressor(CompressionLevel::Uncompressed, 1 << 18, block_size);
                    c.frame.stream_mode = true;
                    c.frame.stream_in = stream_in;
                    c.frame.stream_pos = stream_pos;
                    c
                };

                // Exact exhaustion of a job returns None.
                let mut c = stream(8, Vec::new(), 0);
                c.frame.remaining = Some(0);
                let mut position = 0usize;
                assert!(c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .is_none());
                // remaining != Some(0) with an empty stream is not the exact-exhaustion early return.
                let mut c = stream(8, Vec::new(), 0);
                c.frame.remaining = Some(5);
                let (empty, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(empty.is_empty());
                assert!(last);
                assert_eq!(Some(5), c.frame.remaining);

                // carried remainder is returned first, with its inherited last flag.
                let mut c = stream(8, vec![9; 3], 0);
                c.frame.carried = vec![1, 2, 3];
                c.frame.carried_last = true;
                let (block, last) = c
                    .read_block_from(false, false, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!((vec![1, 2, 3], true), (block, last));
                assert!(c.frame.carried.is_empty());

                // A short stream without end_input waits for more input; with end_input it emits.
                let mut c = stream(8, vec![1, 2, 3], 0);
                assert!(
                    c.read_block_from(false, false, None, &mut position)
                        .unwrap()
                        .is_none(),
                    "Continue with a partial block emits nothing"
                );
                let (block, last) = c
                    .read_block_from(true, false, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(vec![1, 2, 3], block);
                assert!(!last, "Flush does not mark the block last");

                // stream_left == block_size is enough for a block even without end_input.
                let mut c = stream(8, vec![1; 8], 0);
                let (block, last) = c
                    .read_block_from(false, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(8, block.len());
                assert!(
                    !last,
                    "a full block is not marked last just because the buffer ends"
                );

                // stream_in.len() - stream_pos, including a partially consumed buffer.
                let mut c = stream(8, vec![0; 10], 4);
                assert!(
                    c.read_block_from(false, false, None, &mut position)
                        .unwrap()
                        .is_none(),
                    "6 bytes left is below the 8-byte block"
                );
                let mut c = stream(8, vec![0; 20], 4);
                let (block, _) = c
                    .read_block_from(false, false, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(8, block.len());
                assert_eq!(12, c.frame.stream_pos);
                assert_eq!(20, c.frame.stream_in.len());

                // A borrowed slice advances position; a full buffer advances and wraps exactly.
                let input: Vec<u8> = (10u8..20).collect();
                let mut c = stream(8, vec![0; 3], 0);
                let mut position = 2usize;
                let (block, last) = c
                    .read_block_from(true, true, Some(&input), &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!((vec![12, 13, 14, 15, 16, 17, 18, 19], false), (block, last));
                assert_eq!(10, position);

                // Non-borrowed exact wrap clears the stream buffer at len == stream_pos.
                let mut c = stream(8, vec![1, 2, 3, 4, 5, 6, 7, 8], 0);
                let (block, _) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(vec![1, 2, 3, 4, 5, 6, 7, 8], block);
                assert!(c.frame.stream_in.is_empty());
                assert_eq!(0, c.frame.stream_pos);
            },
        )
    }

    #[test]
    fn debt_read_block_from_marks_last_only_for_last_jobs_and_pledges() {
        with_deadline(
            "debt_read_block_from_marks_last_only_for_last_jobs_and_pledges",
            30,
            move || {
                // Helper constructs a compressor in stream mode over a recording matcher.
                let stream = |block_size: usize, stream_in: Vec<u8>, stream_pos: usize| {
                    let mut c =
                        recording_compressor(CompressionLevel::Uncompressed, 1 << 18, block_size);
                    c.frame.stream_mode = true;
                    c.frame.stream_in = stream_in;
                    c.frame.stream_pos = stream_pos;
                    c
                };
                let mut position = 0usize;

                // last_block: full block is not last, short block at end is; Flush not last.
                let mut c = stream(8, vec![1; 8], 0);
                let (_, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(!last, "full block does not mark last");
                let mut c = stream(8, vec![1; 3], 0);
                let (_, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(last, "short End block is last");
                let mut c = stream(8, vec![1; 3], 0);
                let (_, last) = c
                    .read_block_from(true, false, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(!last, "mark_last=false leaves the block open");

                // MT layout: only the last job may mark its final block last.
                let mut c = stream(8, vec![1; 3], 0);
                c.mt_layout = true;
                c.frame.job_is_last = false;
                let (_, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(!last);
                let mut c = stream(8, vec![1; 3], 0);
                c.mt_layout = true;
                c.frame.job_is_last = true;
                let (_, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(last);

                // A pledge with bytes left does not close on a full block; exact zero closes on End.
                let mut c = stream(8, vec![1; 8], 0);
                c.frame.remaining = Some(16);
                let (_, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(!last, "8 of 16 read");
                assert_eq!(Some(8), c.frame.remaining);
                let mut c = stream(8, vec![1; 8], 0);
                c.frame.remaining = Some(8);
                let (_, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(last, "the pledge is complete on End");
                let mut c = stream(8, vec![1; 8], 0);
                c.frame.remaining = Some(8);
                let (_, last) = c
                    .read_block_from(true, false, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(
                    !last,
                    "a Flush that ends the pledge still leaves the frame open"
                );
            },
        )
    }

    #[test]
    fn debt_read_block_from_requests_the_capped_wanted_size() {
        with_deadline(
            "debt_read_block_from_requests_the_capped_wanted_size",
            30,
            move || {
                // Helper constructs a compressor in stream mode over a recording matcher.
                let stream = |block_size: usize, stream_in: Vec<u8>, stream_pos: usize| {
                    let mut c =
                        recording_compressor(CompressionLevel::Uncompressed, 1 << 18, block_size);
                    c.frame.stream_mode = true;
                    c.frame.stream_in = stream_in;
                    c.frame.stream_pos = stream_pos;
                    c
                };
                let mut position = 0usize;

                // wanted = min(block_size, remaining): recorded directly on the matcher.
                let mut c = stream(8, vec![1; 3], 0);
                c.frame.remaining = Some(3);
                let _ = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(vec![3], c.state.matcher.requested);
                let mut c = stream(8, vec![1; 8], 0);
                c.frame.remaining = Some(10);
                let _ = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(vec![8], c.state.matcher.requested);
            },
        )
    }

    #[test]
    fn debt_read_block_non_stream_reads_partial_sources_and_marks_eof_last() {
        with_deadline(
            "debt_read_block_non_stream_reads_partial_sources_and_marks_eof_last",
            30,
            move || {
                use std::io::Read;
                struct ChunkReader<'a> {
                    data: &'a [u8],
                    at: usize,
                    chunk: usize,
                }
                impl Read for ChunkReader<'_> {
                    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                        let take = self.chunk.min(out.len()).min(self.data.len() - self.at);
                        out[..take].copy_from_slice(&self.data[self.at..self.at + take]);
                        self.at += take;
                        Ok(take)
                    }
                }
                // A source delivered one byte at a time fills an 8-byte block and only the next read sees EOF.
                let mut c: FrameCompressor<ChunkReader<'_>, Vec<u8>, RecordingMatcher> =
                    FrameCompressor::new_with_matcher(
                        recording(1 << 18, 8),
                        CompressionLevel::Uncompressed,
                    );
                c.set_drain(Vec::new());
                c.frame.stream_mode = false;
                c.set_source(ChunkReader {
                    data: b"abcdefghijk",
                    at: 0,
                    chunk: 1,
                });
                let mut position = 0usize;
                let (first, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(b"abcdefgh".to_vec(), first);
                assert!(!last, "full block before EOF is not last");
                let (second, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(b"ijk".to_vec(), second);
                assert!(last, "short final read is last");
            },
        )
    }

    #[test]
    fn debt_encode_block_tracks_returns_hasher_savings_and_block_count() {
        with_deadline(
            "debt_encode_block_tracks_returns_hasher_savings_and_block_count",
            30,
            move || {
                let fresh = crate::xxhash64::XxHash64::with_seed(0).finish();

                // last_block is returned unchanged, not forced to true/false.
                let mut c = recording_compressor(CompressionLevel::Uncompressed, 1 << 18, 8);
                assert!(!c.encode_block(b"abcd".to_vec(), false).unwrap());
                assert_eq!(1, c.state.blocks_written);
                assert!(c.encode_block(b"abcd".to_vec(), true).unwrap());
                assert_eq!(2, c.state.blocks_written);

                // The empty block writes its raw header and increments the block count.
                let mut c = recording_compressor(CompressionLevel::Uncompressed, 1 << 18, 8);
                let out = c.take_drain().unwrap();
                assert!(out.is_empty());
                c.set_drain(Vec::new());
                assert!(c.encode_block(Vec::new(), false).unwrap());
                assert_eq!(1, c.state.blocks_written);
                let out = c.take_drain().unwrap();
                assert_eq!(3, out.len(), "raw empty block header");

                // skip_hasher true leaves the hasher untouched; false hashes the block.
                let mut skipped = recording_compressor(CompressionLevel::Uncompressed, 1 << 18, 8);
                skipped.frame.skip_hasher = true;
                skipped.encode_block(b"payload".to_vec(), false).unwrap();
                assert_eq!(fresh, skipped.hasher.finish());
                let mut hashed = recording_compressor(CompressionLevel::Uncompressed, 1 << 18, 8);
                hashed.encode_block(b"payload".to_vec(), false).unwrap();
                let mut expected = crate::xxhash64::XxHash64::with_seed(0);
                expected.write(b"payload");
                assert_eq!(expected.finish(), hashed.hasher.finish());

                // savings = block_len - compressed_len (header included), so a raw block is negative.
                let mut c = recording_compressor(CompressionLevel::Uncompressed, 1 << 18, 8);
                c.encode_block(b"0123456789".to_vec(), false).unwrap();
                // 10 payload bytes + 3-byte raw block header = 13 bytes written.
                assert_eq!(-3, c.frame.savings);
            },
        )
    }

    #[test]
    fn debt_stream_pending_drain_and_buffered_accounting_match_the_held_bytes() {
        with_deadline(
            "debt_stream_pending_drain_and_buffered_accounting_match_the_held_bytes",
            30,
            move || {
                let mut c = FrameCompressor::<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                >::new(CompressionLevel::numeric(1));
                c.stream_start();

                // output pending = queued[queued_from..], header separate, stream_in minus stream_pos.
                c.frame.output = vec![1, 2, 3, 4];
                c.compressed_data = Some(vec![10, 20, 30, 40]);
                c.frame.queued_from = 1;
                c.frame.stream_in = vec![5, 6, 7, 8, 9, 10, 11];
                c.frame.stream_pos = 2;
                assert_eq!(3, c.stream_output_pending());
                assert_eq!(3 + 4 + 5, c.stream_pending());
                assert_eq!(5, c.frame.stream_in.len() - c.frame.stream_pos);
                assert_eq!(5, c.stream_buffered());

                // carried adds to buffered.
                c.frame.carried = vec![0; 4];
                assert_eq!(9, c.stream_buffered());
                assert_eq!(
                    3 + 4 + 5,
                    c.stream_pending(),
                    "carried is not part of pending"
                );

                // drain_into copies the header before the queued blocks, and stops at the slice length.
                let mut c = FrameCompressor::<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                >::new(CompressionLevel::numeric(1));
                c.stream_start();
                c.frame.output = vec![1, 2, 3, 4];
                c.compressed_data = Some(vec![5, 6, 7, 8, 9]);
                c.frame.queued_from = 1;
                let mut small = [0u8; 3];
                assert_eq!(3, c.stream_drain_into(&mut small));
                assert_eq!([1, 2, 3], small);
                assert_eq!(vec![4], c.frame.output);
                assert_eq!(1, c.frame.queued_from);
                let mut rest = [0u8; 10];
                assert_eq!(5, c.stream_drain_into(&mut rest));
                assert_eq!(&[4, 6, 7, 8, 9], &rest[..5]);
                assert!(c.frame.output.is_empty());
                assert_eq!(0, c.frame.queued_from);
                assert!(c.compressed_data.as_ref().unwrap().is_empty());

                // queued-only drain keeps the offset until every byte has been handed over.
                let mut c = FrameCompressor::<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                >::new(CompressionLevel::numeric(1));
                c.stream_start();
                c.frame.output = vec![9, 9];
                c.compressed_data = Some(vec![5, 6, 7, 8, 9]);
                c.frame.queued_from = 1;
                let mut first = [0u8; 2];
                assert_eq!(2, c.stream_drain_queued_into(&mut first));
                assert_eq!([6, 7], first);
                assert_eq!(3, c.frame.queued_from);
                assert_eq!(5, c.compressed_data.as_ref().unwrap().len());
                let mut rest = [0u8; 8];
                assert_eq!(2, c.stream_drain_queued_into(&mut rest));
                assert_eq!(&[8, 9], &rest[..2]);
                assert_eq!(0, c.frame.queued_from);
                assert!(c.compressed_data.as_ref().unwrap().is_empty());
                // The header is left alone by the queued-only drain.
                assert_eq!(vec![9, 9], c.frame.output);
                let mut all = [0u8; 10];
                assert_eq!(0, c.stream_drain_queued_into(&mut all));
            },
        )
    }

    #[test]
    fn debt_stream_restart_zero_pledge_keeps_the_empty_frame_open_until_end() {
        with_deadline(
            "debt_stream_restart_zero_pledge_keeps_the_empty_frame_open_until_end",
            30,
            move || {
                let mut c = FrameCompressor::<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                >::new(CompressionLevel::numeric(1));
                c.stream_start();
                c.stream_restart(Some(0)).unwrap();
                assert_eq!(None, c.frame.remaining);
                assert_eq!(FramePhase::Block, c.frame.phase);
                let mut c2 = FrameCompressor::<
                    &'static [u8],
                    Vec<u8>,
                    crate::encoding::match_generator::MatchGeneratorDriver,
                >::new(CompressionLevel::numeric(1));
                c2.stream_start();
                c2.stream_restart(Some(5)).unwrap();
                assert_eq!(Some(5), c2.frame.remaining);
                c2.stream_push(&[1, 2, 3]);
                assert_eq!(3, c2.stream_buffered());
                assert!(!c2.stream_not_started());
                assert!(!c2.stream_finished());
                assert!(c2.stream_mid_frame());

                // Done is mid-frame only while bytes remain queued.
                c2.frame.phase = FramePhase::Done;
                c2.frame.output.clear();
                c2.frame.stream_in.clear();
                c2.frame.stream_pos = 0;
                assert!(!c2.stream_mid_frame());
                c2.frame.output = vec![1, 2];
                assert!(c2.stream_mid_frame());
                c2.frame.output.clear();
                c2.compressed_data = Some(vec![1]);
                c2.frame.queued_from = 0;
                assert!(c2.stream_mid_frame());
                c2.frame.queued_from = 1;
                assert!(!c2.stream_mid_frame());
            },
        )
    }

    #[test]
    fn debt_pre_split_creation_and_cut_conditions_are_observable() {
        with_deadline(
            "debt_pre_split_creation_and_cut_conditions_are_observable",
            30,
            move || {
                use super::super::match_generator::SLICE_SIZE as BLOCK;
                use crate::encoding::match_generator::SLICE_SIZE;
                use crate::encoding::presplit::PreSplitter;
                // A block whose first half and second half differ enough to cut at 64 KiB.
                let mut splitting = vec![0u8; BLOCK];
                const FIRST: &[u8] = b"log line alpha";
                const SECOND: &[u8] = b"COMPLETELY DIFFERENT";
                for (index, byte) in splitting.iter_mut().enumerate() {
                    *byte = if index < BLOCK / 2 {
                        FIRST[index % FIRST.len()]
                    } else {
                        SECOND[index % SECOND.len()]
                    };
                }
                let make = |block_size: usize| {
                    let mut c =
                        recording_compressor(CompressionLevel::numeric(1), 1 << 18, block_size);
                    c.frame.stream_mode = true;
                    c.frame.split_level = Some(0); // fromBorders
                    c.frame.savings = 3;
                    c
                };
                // Conditions all true: the splitter is built and the second block is carried.
                let mut c = make(BLOCK);
                c.frame.stream_in = splitting.clone();
                let mut position = 0usize;
                let (block, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(BLOCK / 2, block.len());
                assert_eq!(BLOCK / 2, c.frame.carried.len());
                assert!(c.frame.splitter.is_some());
                assert!(!last);

                // A split level of None means no splitter even when every other condition holds.
                let mut c = make(BLOCK);
                c.frame.split_level = None;
                c.frame.stream_in = splitting.clone();
                let _ = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(c.frame.splitter.is_none());
                assert!(c.frame.carried.is_empty());

                // savings < 3 does not build a splitter.
                let mut c = make(BLOCK);
                c.frame.savings = 2;
                c.frame.stream_in = splitting.clone();
                let _ = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(c.frame.splitter.is_none());
                assert!(c.frame.carried.is_empty());

                // A block cap below SLICE_SIZE does not build or use a splitter.
                let mut c = make(64);
                c.frame.stream_in = vec![0u8; 64];
                let _ = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(c.frame.splitter.is_none());
                assert!(c.frame.carried.is_empty());

                // A short read (not a full block) does not build a splitter.
                let mut c = make(BLOCK);
                c.frame.stream_in = vec![0u8; 10];
                let _ = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(c.frame.splitter.is_none());
                assert!(c.frame.carried.is_empty());

                // With an existing splitter, savings < 3 must not call split_block.
                let mut c = make(BLOCK);
                c.frame.savings = 2;
                c.frame.splitter = Some(PreSplitter::new());
                c.frame.stream_in = splitting.clone();
                let _ = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(c.frame.carried.is_empty());

                // Existing splitter but block cap != SLICE_SIZE must not split.
                let mut c = make(64);
                c.frame.splitter = Some(PreSplitter::new());
                c.frame.stream_in = vec![0u8; 64];
                let _ = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert!(c.frame.carried.is_empty());

                // Existing splitter and full block with savings >= 3 splits.
                let mut c = make(BLOCK);
                c.frame.splitter = Some(PreSplitter::new());
                c.frame.stream_in = splitting;
                let (block, _) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(SLICE_SIZE / 2, block.len());
                assert_eq!(SLICE_SIZE / 2, c.frame.carried.len());

                // split_block returning exactly read_bytes is no split: a last block stays last.
                let mut c = make(BLOCK);
                c.frame.splitter = Some(PreSplitter::new());
                c.frame.stream_in = vec![b'a'; BLOCK];
                c.frame.remaining = Some(BLOCK as u64);
                let (block, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .unwrap()
                    .unwrap();
                assert_eq!(BLOCK, block.len());
                assert!(last, "no actual cut must leave the last flag set");
                assert!(c.frame.carried.is_empty());
            },
        )
    }

    /// Deadline wrapper for a mutation that turns a progress loop into a spin. A timeout exits
    /// the test process instead of hanging the suite until cargo-mutants' 300 s cap.
    fn with_deadline<T, F>(what: &'static str, seconds: u64, f: F) -> T
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(std::time::Duration::from_secs(seconds)) {
            Ok(Ok(value)) => value,
            Ok(Err(payload)) => std::panic::resume_unwind(payload),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                std::eprintln!("{what}: did not finish within {seconds} s (deadline)");
                std::process::exit(101);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("{}: worker thread did not send a result", what)
            }
        }
    }

    #[test]
    fn debt_set_prefix_replaces_the_dictionary_and_clears_its_identity() {
        with_deadline(
            "debt_set_prefix_replaces_the_dictionary_and_clears_its_identity",
            30,
            move || {
                use super::History;
                use crate::encoding::match_generator::MatchGeneratorDriver;

                let level = CompressionLevel::numeric(1);
                let mut c: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver> =
                    FrameCompressor::with_source_size(level, 100);
                c.set_dictionary(vec![3u8; 32], Some(0x1234));
                assert_eq!(Some(0x1234), c.state.dictionary_id);
                assert!(c.state.dictionary_table_hash_log.is_some());
                assert!(c.state.dictionary_table_chain_log.is_some());
                assert!(c.state.dictionary_parameters.is_some());

                let prefix = vec![9u8; 16];
                c.set_prefix(prefix.clone());
                match &c.state.history {
                    Some(History::Prefix(content)) => assert_eq!(&prefix, content),
                    _ => panic!("set_prefix must put the prefix into history"),
                }
                assert_eq!(None, c.state.dictionary_id);
                assert_eq!(None, c.state.dictionary_table_hash_log);
                assert_eq!(None, c.state.dictionary_table_chain_log);
                assert_eq!(None, c.state.dictionary_parameters);
            },
        )
    }

    #[test]
    fn debt_set_window_log_sets_the_matcher_window_parameters_and_ldm() {
        with_deadline(
            "debt_set_window_log_sets_the_matcher_window_parameters_and_ldm",
            30,
            move || {
                use crate::encoding::match_generator::MatchGeneratorDriver;

                let level = CompressionLevel::numeric(1);
                let mut c: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver> =
                    FrameCompressor::new(level);
                c.set_window_log(3);
                assert_eq!(10, c.parameters().window_log, "lower clamp of windowLog");
                assert_eq!(
                    1usize << 10,
                    c.state.matcher.window_size() as usize,
                    "matcher window after clamping"
                );
                c.set_window_log(17);
                assert_eq!(17, c.parameters().window_log);
                assert_eq!(1usize << 17, c.state.matcher.window_size() as usize);

                let mut with_dict: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver> =
                    FrameCompressor::new(level);
                with_dict.set_dictionary(vec![0u8; 5000], None);
                with_dict.set_window_log(12);
                assert_eq!(12, with_dict.parameters().window_log);
                assert_eq!(1usize << 12, with_dict.state.matcher.window_size() as usize);

                let mut ldm: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver> =
                    FrameCompressor::new(level);
                ldm.set_ldm_parameters(20, 33, 5, 7);
                ldm.set_long_distance_matching(18);
                ldm.set_window_log(11);
                assert_eq!(11, ldm.parameters().window_log);
                assert_eq!(
                    Some(11),
                    ldm.state
                        .matcher
                        .ldm_params()
                        .map(|params| params.window_log),
                    "LDM parameters must follow the new window"
                );
            },
        )
    }

    #[test]
    fn debt_set_literal_compression_writes_the_state_flag() {
        with_deadline(
            "debt_set_literal_compression_writes_the_state_flag",
            30,
            move || {
                use crate::encoding::match_generator::MatchGeneratorDriver;

                let mut c: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver> =
                    FrameCompressor::new(CompressionLevel::numeric(1));
                assert!(
                    c.state.compressed_literals,
                    "literals are compressed by default"
                );
                c.set_literal_compression(false);
                assert!(!c.state.compressed_literals);
                c.set_literal_compression(true);
                assert!(c.state.compressed_literals);
            },
        )
    }

    #[test]
    fn debt_set_source_size_sets_and_clears_the_pledge() {
        with_deadline(
            "debt_set_source_size_sets_and_clears_the_pledge",
            30,
            move || {
                use crate::encoding::match_generator::MatchGeneratorDriver;

                let mut c: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver> =
                    FrameCompressor::new(CompressionLevel::numeric(1));
                assert_eq!(None, c.pledged_size());
                c.set_source_size(Some(123));
                assert_eq!(Some(123), c.pledged_size());
                c.set_source_size(None);
                assert_eq!(None, c.pledged_size());
            },
        )
    }

    #[test]
    fn debt_content_checksum_enabled_follows_the_flag() {
        with_deadline(
            "debt_content_checksum_enabled_follows_the_flag",
            30,
            move || {
                use crate::encoding::match_generator::MatchGeneratorDriver;

                let mut c: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver> =
                    FrameCompressor::new(CompressionLevel::numeric(1));
                assert!(
                    c.content_checksum_enabled(),
                    "checksum is enabled by default"
                );
                c.set_content_checksum(false);
                assert!(!c.content_checksum_enabled());
                c.set_content_checksum(true);
                assert!(c.content_checksum_enabled());
            },
        )
    }

    #[test]
    fn debt_drain_mut_exposes_the_drain_for_writing() {
        with_deadline(
            "debt_drain_mut_exposes_the_drain_for_writing",
            30,
            move || {
                use crate::encoding::match_generator::MatchGeneratorDriver;

                let mut c: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver> =
                    FrameCompressor::new(CompressionLevel::Uncompressed);
                assert!(c.drain_mut().is_none());
                c.set_drain(Vec::new());
                c.drain_mut()
                    .expect("drain after set_drain")
                    .extend_from_slice(&[1, 2, 3]);
                assert_eq!(vec![1, 2, 3], c.take_drain().expect("drain"));
            },
        )
    }

    #[test]
    fn debt_pledged_source_shorter_than_pledge_after_a_block_is_refused() {
        with_deadline(
            "debt_pledged_source_shorter_than_pledge_after_a_block_is_refused",
            30,
            move || {
                use crate::encoding::match_generator::{MatchGeneratorDriver, SLICE_SIZE};
                use crate::encoding::EncodingError;

                let data = vec![0u8; SLICE_SIZE + 10];
                let level = CompressionLevel::numeric(1);
                let mut c: FrameCompressor<&[u8], Vec<u8>, MatchGeneratorDriver> =
                    FrameCompressor::with_source_size(level, (SLICE_SIZE + 100) as u64);
                c.set_source(data.as_slice());
                c.set_drain(Vec::new());
                let error = c
                    .try_compress()
                    .expect_err("short source after a full block must be rejected");
                assert!(
                    matches!(error, EncodingError::SourceSize(_)),
                    "unexpected error: {:?}",
                    error
                );
            },
        )
    }

    #[test]
    fn debt_mt_job_plan_always_advances_under_deadline() {
        use crate::encoding::match_generator::MatchGeneratorDriver;

        with_deadline("mt_job_plan progress", 30, || {
            let c: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver> =
                FrameCompressor::with_source_size(CompressionLevel::numeric(1), 600_000);
            let mut covered = 0usize;
            while covered < 600_000 {
                let (job_size, _) = c.mt_job_plan();
                covered += job_size;
            }
        });
    }

    #[test]
    fn debt_try_compress_mt_terminates_under_deadline() {
        use crate::encoding::match_generator::MatchGeneratorDriver;

        with_deadline("try_compress_mt termination", 30, || {
            let data = mt_input(600_000);
            let mut c: FrameCompressor<&[u8], Vec<u8>, MatchGeneratorDriver> =
                FrameCompressor::with_source_size(CompressionLevel::numeric(1), data.len() as u64);
            c.set_mt_layout(true);
            c.set_job_size(512 * 1024);
            c.set_source(data.as_slice());
            c.set_drain(Vec::new());
            c.try_compress().expect("MT frame");
            assert!(
                !c.take_drain().expect("drain").is_empty(),
                "MT frame must be non-empty"
            );
        });
    }

    #[test]
    fn debt_stream_end_loop_terminates_under_deadline() {
        use crate::encoding::stream::{CompressStream, EndDirective};

        with_deadline("stream End remaining loop", 30, || {
            let mut encoder = CompressStream::new(CompressionLevel::Uncompressed);
            let mut out = [0u8; 256];
            let mut progress = encoder
                .compress_chunk(b"hello", &mut out, EndDirective::End)
                .expect("End of the first frame");
            let mut total = progress.written;
            while progress.remaining != 0 {
                progress = encoder
                    .compress_chunk(&[], &mut out, EndDirective::End)
                    .expect("End drain");
                total += progress.written;
            }
            assert!(total > 0, "End must push out the frame");
        });
    }

    #[test]
    fn debt_stream_block_position_advances_under_deadline() {
        with_deadline("read_block_from stream_pos progress", 30, || {
            let mut c = recording_compressor(CompressionLevel::Uncompressed, 1 << 18, 8);
            c.frame.stream_mode = true;
            c.frame.stream_in = vec![1u8; 8];
            c.frame.stream_pos = 0;
            let mut position = 0usize;
            let mut blocks = 0usize;
            loop {
                match c
                    .read_block_from(false, false, None, &mut position)
                    .expect("read_block_from")
                {
                    Some((block, last)) => {
                        assert_eq!(8, block.len());
                        assert!(!last);
                        blocks += 1;
                    }
                    None => break,
                }
            }
            assert_eq!(1, blocks);
        });
    }

    #[test]
    fn debt_non_stream_read_block_loop_terminates_under_deadline() {
        with_deadline("read_block_from non-stream loop", 30, || {
            let mut c = recording_compressor(CompressionLevel::Uncompressed, 1 << 18, 8);
            static DATA: &[u8] = b"abcdefghij";
            c.set_source(DATA);
            let mut position = 0usize;
            let mut blocks = 0usize;
            let mut total = 0usize;
            loop {
                let (block, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .expect("read_block_from")
                    .expect("blocking read always yields a block");
                blocks += 1;
                total += block.len();
                if last {
                    break;
                }
            }
            assert_eq!((2, 10), (blocks, total));
        });
    }

    #[test]
    fn debt_non_stream_partial_final_read_terminates_under_deadline() {
        with_deadline("read_block_from EOF loop", 30, || {
            let mut c = recording_compressor(CompressionLevel::Uncompressed, 1 << 18, 8);
            static DATA: &[u8] = b"";
            c.set_source(DATA);
            let mut position = 0usize;
            let (block, last) = c
                .read_block_from(true, true, None, &mut position)
                .expect("read_block_from")
                .expect("empty EOF block must be returned");
            assert!(block.is_empty());
            assert!(last);
        });
    }

    #[test]
    fn debt_pledge_last_block_terminates_under_deadline() {
        with_deadline("read_block_from pledge last loop", 30, || {
            let mut c = recording_compressor(CompressionLevel::Uncompressed, 1 << 18, 8);
            static DATA: &[u8] = b"abcdefgh";
            c.set_source(DATA);
            c.frame.remaining = Some(8);
            let mut position = 0usize;
            let mut calls = 0usize;
            loop {
                let (block, last) = c
                    .read_block_from(true, true, None, &mut position)
                    .expect("read_block_from")
                    .expect("block must be returned");
                calls += 1;
                assert_eq!(8, block.len());
                if last {
                    break;
                }
            }
            assert_eq!(1, calls);
        });
    }
}
