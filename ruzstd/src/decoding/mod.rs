//! Structures and utilities used for decoding zstd formatted data

pub mod errors;
mod frame_decoder;
mod streaming_decoder;

pub use dictionary::Dictionary;
pub use frame_decoder::{
    decode_stream_in_size, decode_stream_out_size, BlockDecodingStrategy, DecompressChunkResult,
    FrameDecoder, DEFAULT_MAX_WINDOW_SIZE,
};
pub use streaming_decoder::StreamingDecoder;

pub(crate) mod block_decoder;
pub(crate) mod decode_buffer;
/// Sequences as they come out of a frame, behind the `instrumentation` feature. The reference's
/// `ZSTD_generateSequences` is not an oracle for a frame - see the module comment.
#[cfg(feature = "instrumentation")]
pub mod decseqdump;
pub(crate) mod dictionary;
pub(crate) mod frame;
/// The v0.2-v0.6 legacy decoder. One frame loop, with the version differences in parameters.
pub(crate) mod legacy;
// `ZSTD_getFrameHeader`, re-exported for the CLI's `-l`: the listing parses headers without
// decoding, and a second header parser here would be a second thing to keep in step.
pub use frame::{
    detect_format, read_frame_header, FrameDescriptor, FrameFormat, FrameHeader,
    SKIPPABLE_MAGIC_MAX, SKIPPABLE_MAGIC_MIN,
};
/// Reading gzip, behind the same feature that writes it: zlib's `inflate`, ported.
#[cfg(feature = "zlib")]
pub mod inflate;
pub(crate) mod literals_section_decoder;
/// Reading lz4 frames, behind the same feature that writes them: a codec that can only write is
/// half a codec, and `-d` on our own frames is the first thing that catches an encoder bug.
#[cfg(feature = "lz4")]
pub mod lz4;
mod ringbuffer;
#[allow(dead_code)]
pub(crate) mod scratch;
pub(crate) mod sequence_execution;
pub(crate) mod sequence_section_decoder;
