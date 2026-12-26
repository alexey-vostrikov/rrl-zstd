//! Framedecoder is the main low-level struct users interact with to decode zstd frames
//!
//! Zstandard compressed data is made of one or more frames. Each frame is independent and can be
//! decompressed independently of other frames. This module contains structures
//! and utilities that can be used to decode a frame.

use super::frame;
use super::frame::FrameFormat;
use super::legacy;
use crate::common::{MAGIC_NUM, MAX_BLOCK_SIZE};
use crate::decoding;
use crate::decoding::dictionary::Dictionary;
use crate::decoding::errors::{FrameDecoderError, FrameFormatError, ReadFrameHeaderError};
use crate::decoding::scratch::DecoderScratch;
use crate::io::{Error, Read, Write};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::convert::TryInto;

/// The default maximum window size, in bytes, that a [FrameDecoder] accepts.
///
/// Defaults to 128 MiB (2^27 bytes) to bound allocation for malformed or hostile
/// frames. That is the reference's default `ZSTD_d_windowLogMax = 27`, so a frame
/// libzstd accepts by default is accepted here. The spec permits far larger windows,
/// so raise the limit with [FrameDecoder::set_max_window_size] for input you trust.
///
/// See [ZSTD_d_maxWindowLog](https://github.com/facebook/zstd/wiki/Using-libzstd-in-a-memory-constrained-environment#zstd_d_maxwindowlog)
/// for compatibility concerns.
pub const DEFAULT_MAX_WINDOW_SIZE: u64 = 1024 * 1024 * 128;

/// Input buffer size for a streaming decode, in bytes: the reference's `ZSTD_DStreamInSize()`.
///
/// This is `ZSTD_BLOCKSIZE_MAX + 3` - one maximum-size block (128 KiB) plus the three-byte block
/// header, so a whole block can arrive in one input buffer and a caller never has to split a block
/// header from its body. The encoder's `ZSTD_CStreamInSize()` is different: it is exactly
/// `ZSTD_BLOCKSIZE_MAX`, because the encoder emits the header itself.
///
/// The size is 131 075; a test pins it against the literal.
pub const fn decode_stream_in_size() -> usize {
    MAX_BLOCK_SIZE as usize + 3
}

/// Output buffer size for a streaming decode, in bytes: the reference's `ZSTD_DStreamOutSize()`.
///
/// This is exactly `ZSTD_BLOCKSIZE_MAX` (128 KiB = 131 072), one decoded block, so a caller that
/// offers a buffer of this size always has room for the next block. It is not the encoder's
/// `ZSTD_CStreamOutSize()`, which is a `ZSTD_compressBound` (131 591 in 1.6.0) because the
/// encoder's output includes headers and incompressible data can grow.
///
/// The size is 131 072; a test pins it against the literal.
pub const fn decode_stream_out_size() -> usize {
    MAX_BLOCK_SIZE as usize
}

/// Low level Zstandard decoder that can be used to decompress frames with fine control over when and how many bytes are decoded.
///
/// # Window size limit
///
/// A frame declares its window in the header, before any block. This decoder
/// refuses a window larger than [DEFAULT_MAX_WINDOW_SIZE] - **128 MiB**
/// (134 217 728 bytes), matching the reference's default `ZSTD_d_windowLogMax = 27` -
/// and it does so before allocating the window. `FrameDecoderState::new` and
/// `FrameDecoderState::reset` both parse the header and call `check_window_size`
/// before `DecoderScratch::new`/`reset`; the latter is what reserves
/// `DecodeBuffer`'s window, while `DecodeBuffer::drain` and
/// `DecodeBuffer::drain_to_window_size` allocate output sized from that window.
/// A hostile header therefore cannot make the decoder reserve a window larger
/// than the configured limit.
///
/// This is the only useful guard against a frame that announces an enormous
/// window: the format permits up to 3.75 TB, and a single-segment frame takes its
/// window from `Frame_Content_Size`, a full `u64` that is not limited to 2^32.
/// A declared window above the limit makes [FrameDecoder::init] and
/// [FrameDecoder::reset] return [FrameDecoderError::WindowSizeTooBig]; it is an
/// error, never a panic or an allocation.
///
/// For untrusted input, set a budget before the first `reset`, `init` or
/// `decode_all`:
///
/// ```
/// use ruzstd::decoding::FrameDecoder;
///
/// let mut decoder = FrameDecoder::new();
/// decoder.set_max_window_size(16 * 1024 * 1024); // 16 MiB
/// ```
///
/// Raising the limit reintroduces the large-allocation risk and is appropriate
/// only for sources you trust. [crate::decoding::StreamingDecoder] offers the
/// same control through `new_with_max_window_size`.
///
/// This decoder is able to decode frames only partially and gives control
/// over how many bytes/blocks will be decoded at a time (so you don't have to decode a 10GB file into memory all at once).
/// It reads bytes as needed from a provided source and can be read from to collect partial results.
///
/// If you want to just read the whole frame with an `io::Read` without having to deal with manually calling [FrameDecoder::decode_blocks]
/// you can use the provided [crate::decoding::StreamingDecoder] wich wraps this FrameDecoder.
///
/// Workflow is as follows:
/// ```
/// use ruzstd::decoding::BlockDecodingStrategy;
///
/// # #[cfg(feature = "std")]
/// use std::io::{Read, Write};
///
/// // no_std environments can use the crate's own Read traits
/// # #[cfg(not(feature = "std"))]
/// use ruzstd::io::{Read, Write};
///
/// fn decode_this(mut file: impl Read) {
///     //Create a new decoder
///     let mut frame_dec = ruzstd::decoding::FrameDecoder::new();
///     let mut result = Vec::new();
///
///     // Use reset or init to make the decoder ready to decode the frame from the io::Read
///     frame_dec.reset(&mut file).unwrap();
///
///     // Loop until the frame has been decoded completely
///     while !frame_dec.is_finished() {
///         // decode (roughly) batch_size many bytes
///         frame_dec.decode_blocks(&mut file, BlockDecodingStrategy::UptoBytes(1024)).unwrap();
///
///         // read from the decoder to collect bytes from the internal buffer
///         let bytes_read = frame_dec.read(result.as_mut_slice()).unwrap();
///
///         // then do something with it
///         do_something(&result[0..bytes_read]);
///     }
///
///     // handle the last chunk of data
///     while frame_dec.can_collect() > 0 {
///         let x = frame_dec.read(result.as_mut_slice()).unwrap();
///
///         do_something(&result[0..x]);
///     }
/// }
///
/// fn do_something(data: &[u8]) {
/// # #[cfg(feature = "std")]
///     std::io::stdout().write_all(data).unwrap();
/// }
/// ```
pub struct FrameDecoder {
    state: Option<FrameDecoderState>,
    /// A legacy frame is decoded whole when its header is opened.
    ///
    /// The old format has no window descriptor, no content size and no checksum, and a match may
    /// refer to any earlier byte of the same frame. Holding the frame's output and reading it out
    /// is therefore the faithful representation; `state` and `legacy` are never both `Some`.
    legacy: Option<LegacyFrameState>,
    dicts: BTreeMap<u32, Dictionary>,
    max_window_size: u64,
    format: FrameFormat,
    /// Input accepted by [`FrameDecoder::decompress_chunk`] that is not decoded yet.
    chunk_pending: Vec<u8>,
    /// Payload bytes left to discard from a skippable frame split across chunk calls.
    chunk_skip_remaining: usize,
}

/// A legacy frame that has been decoded and is waiting to be read out.
struct LegacyFrameState {
    frame: legacy::DecodedLegacyFrame,
    read_position: usize,
    format: FrameFormat,
}

impl LegacyFrameState {
    fn remaining(&self) -> usize {
        self.frame.output.len() - self.read_position
    }

    fn read_into(&mut self, target: &mut [u8]) -> usize {
        let count = self.remaining().min(target.len());
        target[..count]
            .copy_from_slice(&self.frame.output[self.read_position..self.read_position + count]);
        self.read_position += count;
        count
    }
}

/// What one [`FrameDecoder::decompress_chunk`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecompressChunkResult {
    /// Input bytes accepted by the decoder this call.
    ///
    /// The chunk API owns the bytes it accepts: it keeps an unfinished frame or block in
    /// `remaining` rather than asking the caller to resubmit them.
    pub read: usize,
    /// Bytes written into the output buffer.
    pub written: usize,
    /// Input bytes still held inside the decoder at the end of the call.
    ///
    /// Includes bytes buffered by earlier calls. A value above zero does not by itself mean the
    /// input is bad: it may be a partial header or block, or decoded output waiting for space.
    pub remaining: usize,
    /// Whether at least one zstd frame ended during this call.
    ///
    /// Skippable frames are not counted: they carry no content, so they are not a frame boundary a
    /// consumer of the decoded stream can observe. This is `frames_finished != 0`.
    pub frame_finished: bool,
    /// How many zstd frames ended during this call.
    ///
    /// A large input chunk can contain several frames; this is what lets a consumer count every
    /// boundary even when they fall in one call.
    pub frames_finished: usize,
}

struct FrameDecoderState {
    pub frame_header: frame::FrameHeader,
    /// The format whose parser opened this frame. For a v1.x frame that is [`FrameFormat::V1`],
    /// which is also v0.8's magic; legacy versions never get this far until their parser lands.
    format: FrameFormat,
    decoder_scratch: DecoderScratch,
    frame_finished: bool,
    block_counter: usize,
    bytes_read_counter: u64,
    check_sum: Option<u32>,
    using_dict: Option<u32>,
}

pub enum BlockDecodingStrategy {
    All,
    UptoBlocks(usize),
    UptoBytes(usize),
}

impl FrameDecoderState {
    fn new(
        source: impl Read,
        max_window_size: u64,
        format: FrameFormat,
    ) -> Result<FrameDecoderState, FrameDecoderError> {
        let (frame, header_size) =
            frame::read_frame_header_with_format(source, format).map_err(header_error)?;
        let window_size = frame.window_size()?;
        Self::check_window_size(window_size, max_window_size)?;
        Ok(FrameDecoderState {
            frame_header: frame,
            format,
            frame_finished: false,
            block_counter: 0,
            decoder_scratch: DecoderScratch::new(window_size as usize),
            bytes_read_counter: u64::from(header_size),
            check_sum: None,
            using_dict: None,
        })
    }

    fn reset(
        &mut self,
        source: impl Read,
        max_window_size: u64,
        format: FrameFormat,
    ) -> Result<(), FrameDecoderError> {
        let (frame_header, header_size) =
            frame::read_frame_header_with_format(source, format).map_err(header_error)?;
        let window_size = frame_header.window_size()?;
        Self::check_window_size(window_size, max_window_size)?;

        self.frame_header = frame_header;
        self.format = format;
        self.frame_finished = false;
        self.block_counter = 0;
        self.decoder_scratch.reset(window_size as usize);
        self.bytes_read_counter = u64::from(header_size);
        self.check_sum = None;
        self.using_dict = None;
        Ok(())
    }

    /// Reject a frame whose declared window exceeds the limit, before allocation.
    fn check_window_size(window_size: u64, max_window_size: u64) -> Result<(), FrameDecoderError> {
        if window_size > max_window_size {
            return Err(FrameDecoderError::WindowSizeTooBig {
                requested: window_size,
                max: max_window_size,
            });
        }
        Ok(())
    }
}

/// Promote a header error the caller can act on to the decoder's own surface.
///
/// A legacy version is not a malformed v1.x header: it is a frame this build recognised and cannot
/// decode yet. Keeping that at the top level lets callers match
/// `FrameDecoderError::UnsupportedLegacyVersion { version }` without unwrapping the header error.
fn header_error(error: ReadFrameHeaderError) -> FrameDecoderError {
    match error {
        ReadFrameHeaderError::UnsupportedLegacyVersion { version } => {
            FrameDecoderError::UnsupportedLegacyVersion { version }
        }
        ReadFrameHeaderError::ReservedBitSet { descriptor } => {
            FrameDecoderError::ReservedBitSet { descriptor }
        }
        other => FrameDecoderError::ReadFrameHeaderError(other),
    }
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    /// This will create a new decoder without allocating anything yet.
    /// init()/reset() will allocate all needed buffers if it is the first time this decoder is used
    /// else they just reset these buffers with not further allocations
    pub fn new() -> FrameDecoder {
        FrameDecoder {
            state: None,
            dicts: BTreeMap::new(),
            legacy: None,
            max_window_size: DEFAULT_MAX_WINDOW_SIZE,
            format: FrameFormat::V1,
            chunk_pending: Vec::new(),
            chunk_skip_remaining: 0,
        }
    }

    /// Sets the maximum window size, in bytes, this decoder accepts. Frames
    /// declaring a larger window are rejected with
    /// [FrameDecoderError::WindowSizeTooBig].
    ///
    /// The default ([DEFAULT_MAX_WINDOW_SIZE], 128 MiB) bounds allocation for
    /// untrusted input, and the check runs before the window is reserved. Raising
    /// it reintroduces that large-allocation risk, so only do so for sources you
    /// trust. Mirrors `ZSTD_d_windowLogMax` in libzstd.
    ///
    /// Clamped to the spec's maximum window size.
    pub fn set_max_window_size(&mut self, max_window_size: u64) {
        self.max_window_size = max_window_size.min(crate::common::MAX_WINDOW_SIZE);
    }

    /// Returns the current maximum accepted window size in bytes.
    pub fn max_window_size(&self) -> u64 {
        self.max_window_size
    }

    /// Select the frame format the decoder expects: `ZSTD_DCtx_setFormat` in the reference.
    ///
    /// The default is [`FrameFormat::V1`]. [`FrameFormat::Zstd1Magicless`] reads a frame that
    /// starts at its header descriptor, with no four-byte magic number. The format is used when
    /// the next header is parsed - by [`Self::init`], [`Self::reset`], or the next frame inside
    /// [`Self::decompress_chunk`] - so calling it after a frame is open does not change that
    /// frame; call it before the first reset.
    ///
    /// A frame in the other format is refused, not guessed at: the decoder cannot tell a
    /// magicless frame from arbitrary bytes, which is why the reference requires the caller to
    /// state it.
    pub fn set_format(&mut self, format: FrameFormat) {
        self.format = format;
    }

    /// The frame format this decoder expects. See [`Self::set_format`].
    pub fn format(&self) -> FrameFormat {
        self.format
    }

    /// The format the current frame was opened with, once a header has been parsed.
    ///
    /// This is the detected version, not the configured expectation: a decoder left at the default
    /// [`FrameFormat::V1`] reports `V1` for a frame whose magic is `0xFD2FB528` (which covers both
    /// v1.x and v0.8). `None` means no frame is open yet.
    pub fn detected_format(&self) -> Option<FrameFormat> {
        if let Some(legacy) = &self.legacy {
            return Some(legacy.format);
        }
        self.state.as_ref().map(|state| state.format)
    }

    /// The decoded legacy header, while a legacy frame is open.
    ///
    /// The three legacy accessors below read one field each from the same header. Naming the
    /// borrow once keeps them from spelling `self.legacy.as_ref()?.frame` three times, and makes
    /// it impossible for one of them to forget the `?`.
    fn legacy_frame(&self) -> Option<&legacy::DecodedLegacyFrame> {
        self.legacy.as_ref().map(|legacy| &legacy.frame)
    }

    /// The `windowLog` a decoded legacy frame declared in its header.
    ///
    /// v0.4 introduced a five-byte legacy header whose fifth byte is a window descriptor:
    /// `windowLog = (byte & 15) + 11`; v0.5 keeps that base, v0.6 uses 12. v0.7 uses the modern
    /// descriptor: `windowLog = (byte >> 3) + 10`, or no window byte at all in direct mode. v0.2,
    /// v0.3 and a direct-mode v0.7 frame return `None`, as does a decoder with no legacy frame
    /// open. Current v1.x frames use
    /// [`FrameHeader::window_size`](crate::decoding::frame::FrameHeader) instead.
    pub fn legacy_window_log(&self) -> Option<u8> {
        self.legacy_frame()?.window_log
    }

    /// The window size a decoded legacy frame declared in its header.
    ///
    /// v0.4-v0.6 have a power-of-two window (`1 << windowLog`). v0.7 adds a fractional mantissa,
    /// and a direct-mode v0.7 frame uses its content size as the window. `None` means the header
    /// declared neither.
    pub fn legacy_window_size(&self) -> Option<u64> {
        self.legacy_frame()?.window_size
    }

    /// The dictionary id a decoded v0.7 frame carries, if it is non-zero.
    ///
    /// The field is parsed so a caller can report it; this decoder has no legacy dictionary API,
    /// and a frame that actually needs dictionary bytes fails when a match reaches before the
    /// decoded output.
    pub fn legacy_dictionary_id(&self) -> Option<u32> {
        self.legacy_frame()?.dict_id
    }

    /// Whether a decoded legacy frame's header sets the v0.7 checksum flag.
    pub fn legacy_checksum_flag(&self) -> bool {
        self.legacy_frame()
            .map(|frame| frame.checksum_flag)
            .unwrap_or(false)
    }

    /// init() will allocate all needed buffers if it is the first time this decoder is used
    /// else they just reset these buffers with not further allocations
    ///
    /// Note that all bytes currently in the decodebuffer from any previous frame will be lost. Collect them with collect()/collect_to_writer()
    ///
    /// equivalent to reset()
    pub fn init(&mut self, source: impl Read) -> Result<(), FrameDecoderError> {
        self.reset(source)
    }

    /// reset() will allocate all needed buffers if it is the first time this decoder is used
    /// else they just reset these buffers with not further allocations
    ///
    /// Note that all bytes currently in the decodebuffer from any previous frame will be lost. Collect them with collect()/collect_to_writer()
    ///
    /// equivalent to init()
    pub fn reset(&mut self, mut source: impl Read) -> Result<(), FrameDecoderError> {
        use FrameDecoderError as err;

        // Only one frame can be open. The v1.x state and the legacy state are two spellings of
        // the same slot, not two decoders running in parallel.
        self.legacy = None;

        // A magicless frame has no magic to dispatch on; the caller selected it explicitly.
        if self.format.is_magicless() {
            return self.reset_current(source);
        }

        // Every legacy variant currently has a row in `params_for`. Keeping this check here means
        // a future legacy variant without a decoder is refused by its number before any bytes are
        // read, rather than after a header parse.
        if let Some(version) = self.format.legacy_version() {
            if legacy::params_for(self.format).is_none() {
                return Err(err::UnsupportedLegacyVersion { version });
            }
        }

        let mut magic = [0u8; 4];
        source.read_exact(&mut magic).map_err(|error| {
            err::ReadFrameHeaderError(ReadFrameHeaderError::MagicNumberReadError(error))
        })?;

        // The one version-selection point for framed input. Everything after this match reads the
        // detected format (or its parameters); there is no second `if format == ...` in the frame
        // loop.
        let detected = match frame::detect_format(&magic) {
            Ok(format) => format,
            Err(FrameFormatError::SkippableFrame { magic_number }) => {
                let mut length = [0u8; 4];
                source.read_exact(&mut length).map_err(|error| {
                    err::ReadFrameHeaderError(ReadFrameHeaderError::FrameDescriptorReadError(error))
                })?;
                return Err(err::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    magic_number,
                    length: u32::from_le_bytes(length),
                }));
            }
            Err(FrameFormatError::UnsupportedLegacyVersion { version }) => {
                return Err(err::UnsupportedLegacyVersion { version });
            }
            Err(FrameFormatError::NotZstd { magic_number }) => {
                return Err(err::ReadFrameHeaderError(
                    ReadFrameHeaderError::BadMagicNumber(magic_number),
                ));
            }
            Err(FrameFormatError::TooShort { .. }) => {
                unreachable!("four magic bytes were read")
            }
        };

        match detected {
            FrameFormat::V1 => {
                if self.format.legacy_version().is_some() {
                    // The caller asked for a legacy version but the bytes are current v1.x.
                    return Err(err::ReadFrameHeaderError(
                        ReadFrameHeaderError::BadMagicNumber(MAGIC_NUM),
                    ));
                }
                // Give the four bytes back to the v1.x header parser: it is the parser that knows
                // about skippable frames, descriptors and window sizes, and it re-checks the magic.
                self.reset_current(PrefixedRead {
                    prefix: magic,
                    position: 0,
                    inner: source,
                })
            }
            other => {
                // The same table that names a version's parameters is the one that says whether a
                // version has a decoder. v0.2-v0.7 all have rows; v0.1 never reaches here because
                // detection refuses its big-endian magic by number.
                let Some(params) = legacy::params_for(other) else {
                    return Err(err::UnsupportedLegacyVersion {
                        version: other
                            .legacy_version()
                            .expect("every remaining detected format is legacy"),
                    });
                };
                if let Some(requested) = self.format.legacy_version() {
                    if requested != other.legacy_version().expect("legacy format") {
                        return Err(err::UnsupportedLegacyVersion { version: requested });
                    }
                }
                let decoded = legacy::decode_frame(magic, &mut source, other, params)
                    .map_err(err::LegacyDecodeError)?;
                self.install_legacy(other, decoded);
                Ok(())
            }
        }
    }

    /// The pre-legacy reset path: parse a v1.x header from `source` and prepare its decoder state.
    fn reset_current(&mut self, source: impl Read) -> Result<(), FrameDecoderError> {
        use FrameDecoderError as err;
        let state = match &mut self.state {
            Some(s) => {
                s.reset(source, self.max_window_size, self.format)?;
                s
            }
            None => {
                self.state = Some(FrameDecoderState::new(
                    source,
                    self.max_window_size,
                    self.format,
                )?);
                self.state.as_mut().unwrap()
            }
        };
        match state.frame_header.dictionary_id() {
            Some(dict_id) => {
                let dict = self
                    .dicts
                    .get(&dict_id)
                    .ok_or(err::DictNotProvided { dict_id })?;
                state.decoder_scratch.init_from_dict(dict);
                state.using_dict = Some(dict_id);
            }
            None => {
                // A frame with no dictionary-id field names no dictionary. The reference applies
                // whatever the caller attached before reading the header
                // (`ZSTD_decompressBegin_usingDict`) and checks the id only when the frame carries
                // one, so the attachment is the answer here. A raw-content dictionary has id 0,
                // which is why looking up `dicts.get(&0)` happened to work for it; a formatted
                // dictionary lives under its non-zero id and stayed unused, which is what made
                // such frames fail with `UninitializedHuffmanTable`: the treeless literals block
                // takes its table from the dictionary.
                //
                // Several attachments make the choice genuinely ambiguous - this API, unlike the
                // reference's context, can hold more than one - so that case is an error rather
                // than the first entry.
                match self.dicts.len() {
                    0 => {}
                    1 => {
                        let dict = self.dicts.values().next().expect("length checked");
                        state.decoder_scratch.init_from_dict(dict);
                        state.using_dict = Some(dict.id);
                    }
                    attached => return Err(err::AmbiguousDict { attached }),
                }
            }
        }
        Ok(())
    }

    /// Replace the open frame with a fully decoded legacy frame.
    fn install_legacy(&mut self, format: FrameFormat, frame: legacy::DecodedLegacyFrame) {
        self.state = None;
        self.legacy = Some(LegacyFrameState {
            frame,
            read_position: 0,
            format,
        });
    }

    /// Add a dict to the FrameDecoder that can be used when needed. The FrameDecoder uses the appropriate one dynamically
    pub fn add_dict(&mut self, dict: Dictionary) -> Result<(), FrameDecoderError> {
        self.dicts.insert(dict.id, dict);
        Ok(())
    }

    pub fn force_dict(&mut self, dict_id: u32) -> Result<(), FrameDecoderError> {
        use FrameDecoderError as err;
        let Some(state) = self.state.as_mut() else {
            return Err(err::NotYetInitialized);
        };

        let dict = self
            .dicts
            .get(&dict_id)
            .ok_or(err::DictNotProvided { dict_id })?;
        state.decoder_scratch.init_from_dict(dict);
        state.using_dict = Some(dict_id);

        Ok(())
    }

    /// Returns how many bytes the frame contains after decompression
    pub fn content_size(&self) -> u64 {
        if let Some(legacy) = &self.legacy {
            return legacy.frame.output.len() as u64;
        }
        match &self.state {
            None => 0,
            Some(s) => s.frame_header.frame_content_size(),
        }
    }

    /// Returns the checksum that was read from the data. Only available after all bytes have been read. It is the last 4 bytes of a zstd-frame
    pub fn get_checksum_from_data(&self) -> Option<u32> {
        // Legacy v0.2-v0.6 frames have no content checksum field; v0.7 reports its descriptor bit.
        let state = self.state.as_ref()?;

        state.check_sum
    }

    /// Whether the frame header says a content checksum is present.
    ///
    /// The checksum's four bytes come after the last block, so [`Self::get_checksum_from_data`]
    /// answers `None` until the frame has been decoded. A caller that only reads the header - a
    /// `zstd -l`, say - needs the flag rather than the value, and this is that flag: it mirrors
    /// `ZSTD_getFrameHeader`'s `fParams.checksumFlag`.
    pub fn content_checksum_flag(&self) -> bool {
        if self.legacy.is_some() {
            return self.legacy_checksum_flag();
        }
        self.state
            .as_ref()
            .map(|state| state.frame_header.descriptor.content_checksum_flag())
            .unwrap_or(false)
    }

    /// Returns the checksum that was calculated while decoding.
    /// Only a sensible value after all decoded bytes have been collected/read from the FrameDecoder
    pub fn get_calculated_checksum(&self) -> Option<u32> {
        if self.legacy.is_some() {
            return None;
        }
        let state = self.state.as_ref()?;
        let cksum_64bit = state.decoder_scratch.buffer.hash.finish();
        //truncate to lower 32bit because reasons...
        Some(cksum_64bit as u32)
    }

    /// Counter for how many bytes have been consumed while decoding the frame
    pub fn bytes_read_from_source(&self) -> u64 {
        if let Some(legacy) = &self.legacy {
            return legacy.frame.bytes_read;
        }
        let state = match &self.state {
            None => return 0,
            Some(s) => s,
        };
        state.bytes_read_counter
    }

    /// Whether the current frames last block has been decoded yet
    /// If this returns true you can call the drain* functions to get all content
    /// (the read() function will drain automatically if this returns true)
    pub fn is_finished(&self) -> bool {
        // A legacy frame is decoded in full when it is opened.
        if self.legacy.is_some() {
            return true;
        }
        let state = match &self.state {
            None => return true,
            Some(s) => s,
        };
        if state.frame_header.descriptor.content_checksum_flag() {
            state.frame_finished && state.check_sum.is_some()
        } else {
            state.frame_finished
        }
    }

    /// Counter for how many blocks have already been decoded
    pub fn blocks_decoded(&self) -> usize {
        if let Some(legacy) = &self.legacy {
            return legacy.frame.blocks;
        }
        let state = match &self.state {
            None => return 0,
            Some(s) => s,
        };
        state.block_counter
    }

    /// Decodes blocks from a reader. It requires that the framedecoder has been initialized first.
    /// The Strategy influences how many blocks will be decoded before the function returns
    /// This is important if you want to manage memory consumption carefully. If you don't care
    /// about that you can just choose the strategy "All" and have all blocks of the frame decoded into the buffer
    pub fn decode_blocks(
        &mut self,
        mut source: impl Read,
        strat: BlockDecodingStrategy,
    ) -> Result<bool, FrameDecoderError> {
        use FrameDecoderError as err;
        // The legacy frame is already decoded; `source` has nothing left to give it.
        if self.legacy.is_some() {
            return Ok(true);
        }
        let state = self.state.as_mut().ok_or(err::NotYetInitialized)?;

        let mut block_dec = decoding::block_decoder::new();

        let buffer_size_before = state.decoder_scratch.buffer.len();
        let block_counter_before = state.block_counter;
        loop {
            vprintln!("################");
            vprintln!("Next Block: {}", state.block_counter);
            vprintln!("################");
            let (block_header, block_header_size) = block_dec
                .read_block_header(&mut source)
                .map_err(err::FailedToReadBlockHeader)?;
            state.bytes_read_counter += u64::from(block_header_size);

            vprintln!();
            vprintln!(
                "Found {} block with size: {}, which will be of size: {}",
                block_header.block_type,
                block_header.content_size,
                block_header.decompressed_size
            );

            let bytes_read_in_block_body = block_dec
                .decode_block_content(&block_header, &mut state.decoder_scratch, &mut source)
                .map_err(err::FailedToReadBlockBody)?;
            state.bytes_read_counter += bytes_read_in_block_body;

            state.block_counter += 1;

            vprintln!("Output: {}", state.decoder_scratch.buffer.len());

            if block_header.last_block {
                state.frame_finished = true;
                if state.frame_header.descriptor.content_checksum_flag() {
                    let mut chksum = [0u8; 4];
                    source
                        .read_exact(&mut chksum)
                        .map_err(err::FailedToReadChecksum)?;
                    state.bytes_read_counter += 4;
                    let chksum = u32::from_le_bytes(chksum);
                    state.check_sum = Some(chksum);
                }
                break;
            }

            match strat {
                BlockDecodingStrategy::All => { /* keep going */ }
                BlockDecodingStrategy::UptoBlocks(n) => {
                    if state.block_counter - block_counter_before >= n {
                        break;
                    }
                }
                BlockDecodingStrategy::UptoBytes(n) => {
                    if state.decoder_scratch.buffer.len() - buffer_size_before >= n {
                        break;
                    }
                }
            }
        }

        Ok(state.frame_finished)
    }

    /// Collect bytes and retain window_size bytes while decoding is still going on.
    /// After decoding of the frame (is_finished() == true) has finished it will collect all remaining bytes
    pub fn collect(&mut self) -> Option<Vec<u8>> {
        if let Some(legacy) = &mut self.legacy {
            let remaining = legacy.frame.output.split_off(legacy.read_position);
            legacy.read_position = legacy.frame.output.len();
            return Some(remaining);
        }
        let finished = self.is_finished();
        let state = self.state.as_mut()?;
        if finished {
            Some(state.decoder_scratch.buffer.drain())
        } else {
            state.decoder_scratch.buffer.drain_to_window_size()
        }
    }

    /// Collect bytes and retain window_size bytes while decoding is still going on.
    /// After decoding of the frame (is_finished() == true) has finished it will collect all remaining bytes
    pub fn collect_to_writer(&mut self, w: impl Write) -> Result<usize, Error> {
        if let Some(legacy) = &mut self.legacy {
            let mut writer = w;
            writer.write_all(&legacy.frame.output[legacy.read_position..])?;
            let written = legacy.remaining();
            legacy.read_position = legacy.frame.output.len();
            return Ok(written);
        }
        let finished = self.is_finished();
        let state = match &mut self.state {
            None => return Ok(0),
            Some(s) => s,
        };
        if finished {
            state.decoder_scratch.buffer.drain_to_writer(w)
        } else {
            state.decoder_scratch.buffer.drain_to_window_size_writer(w)
        }
    }

    /// How many bytes can currently be collected from the decodebuffer, while decoding is going on this will be lower than the actual decodbuffer size
    /// because window_size bytes need to be retained for decoding.
    /// After decoding of the frame (is_finished() == true) has finished it will report all remaining bytes
    pub fn can_collect(&self) -> usize {
        if let Some(legacy) = &self.legacy {
            return legacy.remaining();
        }
        let finished = self.is_finished();
        let state = match &self.state {
            None => return 0,
            Some(s) => s,
        };
        if finished {
            state.decoder_scratch.buffer.can_drain()
        } else {
            state
                .decoder_scratch
                .buffer
                .can_drain_to_window_size()
                .unwrap_or(0)
        }
    }

    /// Decodes as many blocks as possible from the source slice and reads from the decodebuffer into the target slice
    /// The source slice may contain only parts of a frame but must contain at least one full block to make progress
    ///
    /// By all means use decode_blocks if you have a io.Reader available. This is just for compatibility with other decompressors
    /// which try to serve an old-style c api
    ///
    /// Returns (read, written), if read == 0 then the source did not contain a full block and further calls with the same
    /// input will not make any progress!
    ///
    /// Note that no kind of block can be bigger than 128kb.
    /// So to be safe use at least 128*1024 (max block content size) + 3 (block_header size) + 18 (max frame_header size) bytes as your source buffer
    ///
    /// You may call this function with an empty source after all bytes have been decoded. This is equivalent to just call decoder.read(&mut target)
    pub fn decode_from_to(
        &mut self,
        source: &[u8],
        target: &mut [u8],
    ) -> Result<(usize, usize), FrameDecoderError> {
        use FrameDecoderError as err;
        let bytes_read_at_start = self.bytes_read_from_source();

        if let Some(legacy) = &mut self.legacy {
            let result_len = legacy.read_into(target);
            let read_len = self.bytes_read_from_source() - bytes_read_at_start;
            return Ok((read_len as usize, result_len));
        }

        if !self.is_finished() || self.state.is_none() {
            let mut mt_source = source;

            if self.state.is_none() {
                self.init(&mut mt_source)?;
                // The init call above may have opened a legacy frame and decoded it whole.
                if let Some(legacy) = &mut self.legacy {
                    let result_len = legacy.read_into(target);
                    let read_len = self.bytes_read_from_source() - bytes_read_at_start;
                    return Ok((read_len as usize, result_len));
                }
            }

            //pseudo block to scope "state" so we can borrow self again after the block
            {
                let state = match &mut self.state {
                    Some(s) => s,
                    None => panic!("Bug in library"),
                };
                let mut block_dec = decoding::block_decoder::new();

                if state.frame_header.descriptor.content_checksum_flag()
                    && state.frame_finished
                    && state.check_sum.is_none()
                {
                    //this block is needed if the checksum were the only 4 bytes that were not included in the last decode_from_to call for a frame
                    if mt_source.len() >= 4 {
                        let chksum = mt_source[..4].try_into().expect("optimized away");
                        state.bytes_read_counter += 4;
                        let chksum = u32::from_le_bytes(chksum);
                        state.check_sum = Some(chksum);
                    }
                    return Ok((4, 0));
                }

                loop {
                    //check if there are enough bytes for the next header
                    if mt_source.len() < 3 {
                        break;
                    }
                    let (block_header, block_header_size) = block_dec
                        .read_block_header(&mut mt_source)
                        .map_err(err::FailedToReadBlockHeader)?;

                    // check the needed size for the block before updating counters.
                    // If not enough bytes are in the source, the header will have to be read again, so act like we never read it in the first place
                    if mt_source.len() < block_header.content_size as usize {
                        break;
                    }
                    state.bytes_read_counter += u64::from(block_header_size);

                    let bytes_read_in_block_body = block_dec
                        .decode_block_content(
                            &block_header,
                            &mut state.decoder_scratch,
                            &mut mt_source,
                        )
                        .map_err(err::FailedToReadBlockBody)?;
                    state.bytes_read_counter += bytes_read_in_block_body;
                    state.block_counter += 1;

                    if block_header.last_block {
                        state.frame_finished = true;
                        if state.frame_header.descriptor.content_checksum_flag() {
                            //if there are enough bytes handle this here. Else the block at the start of this function will handle it at the next call
                            if mt_source.len() >= 4 {
                                let chksum = mt_source[..4].try_into().expect("optimized away");
                                state.bytes_read_counter += 4;
                                let chksum = u32::from_le_bytes(chksum);
                                state.check_sum = Some(chksum);
                            }
                        }
                        break;
                    }
                }
            }
        }

        let result_len = self.read(target).map_err(err::FailedToDrainDecodebuffer)?;
        let bytes_read_at_end = self.bytes_read_from_source();
        let read_len = bytes_read_at_end - bytes_read_at_start;
        Ok((read_len as usize, result_len))
    }

    /// Drain every decoded byte, including the window the decoder normally retains.
    ///
    /// While a frame is open the decoder keeps its last `window_size` bytes so a later match can
    /// refer to them, and [`Self::read`] therefore stops short of the end. A caller that already
    /// holds the source - a test comparing a partial frame, or a consumer that will not decode
    /// further - needs those bytes too. Draining them makes every later match that reaches into
    /// the drained history fail, so this is a terminal operation for the decoder, not an
    /// alternative way to read a frame that is still being decoded.
    ///
    /// Returns the number of bytes written into `target`, which is the smaller of its length and
    /// what the decoder holds.
    pub fn drain_decoded(&mut self, target: &mut [u8]) -> Result<usize, Error> {
        if let Some(legacy) = &mut self.legacy {
            return Ok(legacy.read_into(target));
        }
        match &mut self.state {
            None => Ok(0),
            Some(state) => state.decoder_scratch.buffer.read_all(target),
        }
    }

    /// Decode the next piece of a stream from explicit input and output buffers.
    ///
    /// This is the chunk-oriented counterpart of `ZSTD_decompressStream`: the caller decides how
    /// much input to offer and how much room the output has, and the decoder keeps whatever it
    /// cannot use yet. `input` may be any size, including one byte; it does not have to contain a
    /// whole header, block, or frame. Concatenated frames are decoded in order, and skippable frames
    /// are consumed inside the decoder - a `SkipFrame` is never surfaced to the caller.
    ///
    /// An incomplete input is not an error: the call succeeds, returns `remaining > 0`, and the
    /// caller feeds more bytes later. Only malformed data is an error. When the caller knows the
    /// source has ended, [`Self::at_frame_boundary`] distinguishes a clean end of stream from a
    /// frame that was cut off.
    ///
    /// The returned [`DecompressChunkResult`] reports how much input this call accepted, how much
    /// output it wrote, how much input is still buffered, and whether a frame ended.
    ///
    /// Do not mix this API with [`Self::decode_blocks`], [`Self::decode_from_to`], or
    /// [`Self::decode_all`] on the same decoder: those take their input from a reader and do not
    /// know about this method's pending bytes.
    pub fn decompress_chunk(
        &mut self,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<DecompressChunkResult, FrameDecoderError> {
        if output.is_empty() {
            return Ok(DecompressChunkResult {
                read: 0,
                written: 0,
                remaining: self.chunk_pending.len(),
                frame_finished: false,
                frames_finished: 0,
            });
        }

        // `Vec::take` lets the processing code borrow the pending bytes while calling `&mut self`
        // methods. It is put back even when a malformed input turns into an error.
        let mut pending = core::mem::take(&mut self.chunk_pending);
        pending.extend_from_slice(input);
        let read = input.len();
        let mut written = 0;
        let mut frames_finished = 0;
        let outcome =
            self.decompress_chunk_inner(&mut pending, output, &mut written, &mut frames_finished);
        self.chunk_pending = pending;
        outcome.map(|()| DecompressChunkResult {
            read,
            written,
            remaining: self.chunk_pending.len(),
            frame_finished: frames_finished != 0,
            frames_finished,
        })
    }

    fn decompress_chunk_inner(
        &mut self,
        pending: &mut Vec<u8>,
        output: &mut [u8],
        written: &mut usize,
        frames_finished: &mut usize,
    ) -> Result<(), FrameDecoderError> {
        use crate::decoding::errors::ReadFrameHeaderError as HeaderError;

        loop {
            // Hand over anything the current frame has released. While a frame is open the
            // decoder retains its window; after it ends the remainder becomes available.
            if (self.state.is_some() || self.legacy.is_some()) && self.can_collect() > 0 {
                let n = self
                    .read(&mut output[*written..])
                    .map_err(FrameDecoderError::FailedToDrainDecodebuffer)?;
                *written += n;
                if *written == output.len() {
                    return Ok(());
                }
            }

            // A skippable frame cut by a chunk boundary: discard exactly the declared payload.
            if self.chunk_skip_remaining > 0 {
                let take = self.chunk_skip_remaining.min(pending.len());
                pending.drain(..take);
                self.chunk_skip_remaining -= take;
                if self.chunk_skip_remaining > 0 {
                    return Ok(());
                }
                continue;
            }

            // The last block was decoded but its checksum has not arrived yet. Normally the
            // preflight below waits for the whole last block, checksum included; this also covers
            // a decoder handed over from `decode_from_to`, which can stop just before it.
            if matches!(&self.state, Some(state) if state.frame_finished) && !self.is_finished() {
                if pending.len() < 4 {
                    return Ok(());
                }
                let chksum = u32::from_le_bytes(pending[..4].try_into().expect("length checked"));
                if let Some(state) = self.state.as_mut() {
                    state.check_sum = Some(chksum);
                    state.bytes_read_counter += 4;
                }
                pending.drain(..4);
                continue;
            }

            let in_frame = matches!(&self.state, Some(state) if !state.frame_finished);
            if in_frame {
                let checksum = self.content_checksum_flag();
                if !pending_has_full_block(pending, checksum) {
                    return Ok(());
                }
                let bytes_before = pending.len();
                let was_finished = self.is_finished();
                let mut source = &pending[..];
                self.decode_blocks(&mut source, BlockDecodingStrategy::UptoBlocks(1))?;
                let consumed = bytes_before - source.len();
                pending.drain(..consumed);
                if !was_finished && self.is_finished() {
                    *frames_finished += 1;
                }
                continue;
            }

            // Between frames. An empty buffer is a pause, not an error; a complete header starts
            // the next frame and a complete skippable header sets the discard counter.
            if pending.is_empty() {
                return Ok(());
            }
            let bytes_before = pending.len();
            let mut source = &pending[..];
            match self.reset(&mut source) {
                Ok(()) => {
                    let consumed = bytes_before - source.len();
                    pending.drain(..consumed);
                    // A legacy frame is complete as soon as its header opens it; the v1.x frame
                    // below is counted when its last block is decoded instead.
                    if self.legacy.is_some() {
                        *frames_finished += 1;
                    }
                }
                Err(FrameDecoderError::ReadFrameHeaderError(HeaderError::SkipFrame {
                    length,
                    ..
                })) => {
                    let consumed = bytes_before - source.len();
                    pending.drain(..consumed);
                    self.chunk_skip_remaining = length as usize;
                }
                Err(FrameDecoderError::LegacyDecodeError(error)) if error.is_truncated() => {
                    // The chunk API cannot know that more bytes are not coming. Keep the pending
                    // input untouched and wait; `at_frame_boundary` stays false until the frame is
                    // complete.
                    return Ok(());
                }
                Err(FrameDecoderError::ReadFrameHeaderError(error))
                    if frame_header_needs_more_input(&error) =>
                {
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Whether the chunk decoder is between frames with no buffered input left.
    ///
    /// After a source reaches end of file, this is the clean-EOF test: `true` means every frame
    /// was complete, `false` means the source stopped in the middle of a header, block, checksum,
    /// or skippable payload.
    pub fn at_frame_boundary(&self) -> bool {
        self.chunk_skip_remaining == 0 && self.chunk_pending.is_empty() && self.is_finished()
    }

    /// Input bytes currently buffered by [`Self::decompress_chunk`].
    pub fn buffered_chunk_input(&self) -> usize {
        self.chunk_pending.len()
    }

    /// Decode multiple frames into the output slice.
    ///
    /// `input` must contain an exact number of frames.
    ///
    /// `output` must be large enough to hold the decompressed data. If you don't know
    /// how large the output will be, use [`FrameDecoder::decode_blocks`] instead.
    ///
    /// This calls [`FrameDecoder::init`], and all bytes currently in the decoder will be lost.
    ///
    /// Returns the number of bytes written to `output`.
    pub fn decode_all(
        &mut self,
        mut input: &[u8],
        mut output: &mut [u8],
    ) -> Result<usize, FrameDecoderError> {
        let mut total_bytes_written = 0;
        while !input.is_empty() {
            match self.init(&mut input) {
                Ok(_) => {}
                Err(FrameDecoderError::ReadFrameHeaderError(
                    crate::decoding::errors::ReadFrameHeaderError::SkipFrame { length, .. },
                )) => {
                    input = input
                        .get(length as usize..)
                        .ok_or(FrameDecoderError::FailedToSkipFrame)?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            loop {
                self.decode_blocks(&mut input, BlockDecodingStrategy::UptoBytes(1024 * 1024))?;
                let bytes_written = self
                    .read(output)
                    .map_err(FrameDecoderError::FailedToDrainDecodebuffer)?;
                output = &mut output[bytes_written..];
                total_bytes_written += bytes_written;
                if self.can_collect() != 0 {
                    return Err(FrameDecoderError::TargetTooSmall);
                }
                if self.is_finished() {
                    break;
                }
            }
        }

        Ok(total_bytes_written)
    }

    /// Decode multiple frames into the extra capacity of the output vector.
    ///
    /// `input` must contain an exact number of frames.
    ///
    /// `output` must have enough extra capacity to hold the decompressed data.
    /// This function will not reallocate or grow the vector. If you don't know
    /// how large the output will be, use [`FrameDecoder::decode_blocks`] instead.
    ///
    /// This calls [`FrameDecoder::init`], and all bytes currently in the decoder will be lost.
    ///
    /// The length of the output vector is updated to include the decompressed data.
    /// The length is not changed if an error occurs.
    pub fn decode_all_to_vec(
        &mut self,
        input: &[u8],
        output: &mut Vec<u8>,
    ) -> Result<(), FrameDecoderError> {
        let len = output.len();
        let cap = output.capacity();
        output.resize(cap, 0);
        match self.decode_all(input, &mut output[len..]) {
            Ok(bytes_written) => {
                let new_len = core::cmp::min(len + bytes_written, cap); // Sanitizes `bytes_written`.
                output.resize(new_len, 0);
                Ok(())
            }
            Err(e) => {
                output.resize(len, 0);
                Err(e)
            }
        }
    }
}

/// A reader that serves four already-read magic bytes before continuing with the real source.
///
/// `reset` reads the magic to choose a parser; the v1.x parser then expects to read it itself.
/// Replaying it here keeps the header parser unchanged and keeps its byte count correct.
struct PrefixedRead<R> {
    prefix: [u8; 4],
    position: usize,
    inner: R,
}

impl<R: Read> Read for PrefixedRead<R> {
    fn read(&mut self, target: &mut [u8]) -> Result<usize, Error> {
        if self.position < self.prefix.len() {
            let count = (self.prefix.len() - self.position).min(target.len());
            target[..count].copy_from_slice(&self.prefix[self.position..self.position + count]);
            self.position += count;
            Ok(count)
        } else {
            self.inner.read(target)
        }
    }
}

/// Whether `pending` starts with a complete block (and the checksum, if it is the last one).
///
/// The block decoder reads bodies with `read_exact`, so handing it a partial body would consume
/// bytes and then fail. Waiting here keeps an incomplete chunk a pause instead of an error.
/// A reserved type or an impossible size is reported as ready: the decoder then produces the
/// precise block-header error without waiting for bytes that can never make the block legal.
fn pending_has_full_block(pending: &[u8], checksum: bool) -> bool {
    if pending.len() < 3 {
        return false;
    }
    let header = u32::from_le_bytes([pending[0], pending[1], pending[2], 0]);
    let block_type = (header >> 1) & 0x3;
    let last_block = header & 0x1 != 0;
    let block_size = header >> 3;
    if block_type == 3 || block_size > MAX_BLOCK_SIZE {
        return true;
    }
    let body = if block_type == 1 {
        // RLE stores one byte no matter how large the regenerated block is.
        1
    } else {
        block_size as usize
    };
    let needed = 3 + body + if last_block && checksum { 4 } else { 0 };
    pending.len() >= needed
}

/// A frame header error that only means "the header is not all here yet".
fn frame_header_needs_more_input(error: &ReadFrameHeaderError) -> bool {
    let is_eof = |error: &crate::io::Error| error.kind() == crate::io::ErrorKind::UnexpectedEof;
    match error {
        ReadFrameHeaderError::MagicNumberReadError(error)
        | ReadFrameHeaderError::FrameDescriptorReadError(error)
        | ReadFrameHeaderError::WindowDescriptorReadError(error)
        | ReadFrameHeaderError::DictionaryIdReadError(error)
        | ReadFrameHeaderError::FrameContentSizeReadError(error) => is_eof(error),
        _ => false,
    }
}

/// Read bytes from the decode_buffer that are no longer needed. While the frame is not yet finished
/// this will retain window_size bytes, else it will drain it completely
impl Read for FrameDecoder {
    fn read(&mut self, target: &mut [u8]) -> Result<usize, Error> {
        if let Some(legacy) = &mut self.legacy {
            return Ok(legacy.read_into(target));
        }
        let state = match &mut self.state {
            None => return Ok(0),
            Some(s) => s,
        };
        if state.frame_finished {
            state.decoder_scratch.buffer.read_all(target)
        } else {
            state.decoder_scratch.buffer.read(target)
        }
    }
}
