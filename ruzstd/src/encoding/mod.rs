//! Structures and utilities used for compressing/encoding data into the Zstd format.

pub(crate) mod block_header;
pub(crate) mod blocks;
pub(crate) mod frame_header;
pub(crate) mod match_generator;
pub(crate) mod offset_history;
pub mod parameters;
pub(crate) mod util;

mod frame_compressor;
mod levels;
pub use frame_compressor::FrameCompressor;
pub use match_generator::MatchGeneratorDriver;
pub use parameters::{CompressionParameters, Strategy};

use crate::io::{Read, Write};
use alloc::vec::Vec;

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

/// The compression mode used impacts the speed of compression,
/// and resulting compression ratios. Faster compression will result
/// in worse compression ratios, and vice versa.
#[derive(Copy, Clone, Debug)]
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
    /// The same `lazy2` search as [`Self::Better`]: the reference levels past 9
    /// add optimal parsing over a chain, which this crate does not implement.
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
    /// Get a space where we can put data to be matched on. Will be encoded as one block. The maximum allowed size is 128 kB.
    fn get_next_space(&mut self) -> alloc::vec::Vec<u8>;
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
    /// The size of the window the decoder will need to execute all sequences produced by this matcher
    ///
    /// May change after a call to reset with a different compression level
    fn window_size(&self) -> u64;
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
    },
    /// This is returned as the last sequence in a block
    ///
    /// These literals will just be copied at the end of the sequence execution by the decoder
    Literals { literals: &'data [u8] },
}
