//! The [StreamingDecoder] wraps a [FrameDecoder] and provides a Read impl that decodes data when necessary

use core::borrow::BorrowMut;

use crate::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use crate::decoding::{BlockDecodingStrategy, FrameDecoder};
#[cfg(not(feature = "std"))]
use crate::io::ErrorKind;
use crate::io::{Error, Read};

/// High level Zstandard frame decoder that can be used to decompress a given Zstandard frame.
///
/// This decoder implements `io::Read`, so you can interact with it by calling
/// `io::Read::read_to_end` / `io::Read::read_exact` or passing this to another library / module as a source for the decoded content
///
/// If you need more control over how decompression takes place, you can use
/// the lower level [FrameDecoder], which allows for greater control over how
/// decompression takes place but the implementor must call
/// [FrameDecoder::decode_blocks] repeatedly to decode the entire frame.
///
/// ## Concatenated frames
/// By default this decoder reads *all* frames in the source, not only the first one. That is what
/// the format allows and what the reference decoder does: a file may be a sequence of independent
/// frames, with skippable frames between them. A skippable frame is consumed here and never
/// surfaces as a [crate::decoding::errors::ReadFrameHeaderError::SkipFrame].
///
/// If the source ends in the middle of a frame, `read` returns
/// [FrameDecoderError::TruncatedFrame] rather than a short `Ok` that would look like a clean end of
/// stream. Bytes after the last frame that do not start another frame are malformed input, so they
/// are an error too.
///
/// A caller that wants to walk frames itself - the CLI does, to check each frame's checksum and to
/// report an unsupported format between frames - can call [StreamingDecoder::set_multi_frame] with
/// `false`. That mode stops at the end of the first frame and leaves the source at the following
/// byte, the behaviour this wrapper had before it learned to read a chain.
///
/// ```no_run
/// // `read_to_end` is not implemented by the no_std implementation.
/// #[cfg(feature = "std")]
/// {
///     use std::fs::File;
///     use std::io::Read;
///     use ruzstd::decoding::StreamingDecoder;
///
///     // Read a Zstandard archive from the filesystem then decompress it into a vec.
///     let mut f: File = todo!("Read a .zstd archive from somewhere");
///     let mut decoder = StreamingDecoder::new(f).unwrap();
///     let mut result = Vec::new();
///     Read::read_to_end(&mut decoder, &mut result).unwrap();
/// }
/// ```
pub struct StreamingDecoder<READ: Read, DEC: BorrowMut<FrameDecoder>> {
    pub decoder: DEC,
    source: READ,
    multi_frame: bool,
}

impl<READ: Read, DEC: BorrowMut<FrameDecoder>> StreamingDecoder<READ, DEC> {
    pub fn new_with_decoder(
        mut source: READ,
        mut decoder: DEC,
    ) -> Result<StreamingDecoder<READ, DEC>, FrameDecoderError> {
        init_first_frame(&mut source, &mut decoder)?;
        Ok(StreamingDecoder {
            decoder,
            source,
            multi_frame: true,
        })
    }
}

impl<READ: Read> StreamingDecoder<READ, FrameDecoder> {
    pub fn new(
        mut source: READ,
    ) -> Result<StreamingDecoder<READ, FrameDecoder>, FrameDecoderError> {
        let mut decoder = FrameDecoder::new();
        init_first_frame(&mut source, &mut decoder)?;
        Ok(StreamingDecoder {
            decoder,
            source,
            multi_frame: true,
        })
    }

    /// Like [StreamingDecoder::new], but first raises the wrapped decoder's
    /// window limit to `max_window_size`. See [FrameDecoder::set_max_window_size]
    /// for the semantics and the security caveat.
    pub fn new_with_max_window_size(
        mut source: READ,
        max_window_size: u64,
    ) -> Result<StreamingDecoder<READ, FrameDecoder>, FrameDecoderError> {
        let mut decoder = FrameDecoder::new();
        decoder.set_max_window_size(max_window_size);
        init_first_frame(&mut source, &mut decoder)?;
        Ok(StreamingDecoder {
            decoder,
            source,
            multi_frame: true,
        })
    }
}

impl<READ: Read, DEC: BorrowMut<FrameDecoder>> StreamingDecoder<READ, DEC> {
    /// Gets a reference to the underlying reader.
    pub fn get_ref(&self) -> &READ {
        &self.source
    }

    /// Gets a mutable reference to the underlying reader.
    ///
    /// It is inadvisable to directly read from the underlying reader.
    pub fn get_mut(&mut self) -> &mut READ {
        &mut self.source
    }

    /// Destructures this object into the inner reader.
    pub fn into_inner(self) -> READ
    where
        READ: Sized,
    {
        self.source
    }

    /// Destructures this object into both the inner reader and [FrameDecoder].
    pub fn into_parts(self) -> (READ, DEC)
    where
        READ: Sized,
    {
        (self.source, self.decoder)
    }

    /// Destructures this object into the inner [FrameDecoder].
    pub fn into_frame_decoder(self) -> DEC {
        self.decoder
    }

    /// Whether the decoder walks the whole chain of frames (the default) or stops after the first.
    ///
    /// `false` is for a caller that owns the frame loop: it stops at the end of the current frame
    /// and leaves the source at the next frame's first byte. It is the only mode in which a short
    /// read can mean "frame boundary" rather than end of input; the default mode never reports a
    /// clean end while a frame or trailing bytes remain.
    pub fn set_multi_frame(&mut self, multi_frame: bool) {
        self.multi_frame = multi_frame;
    }

    /// Whether this decoder walks the whole chain of frames.
    pub fn is_multi_frame(&self) -> bool {
        self.multi_frame
    }

    /// Read from the source only as far as the first frame, as the frame-by-frame callers expect.
    fn read_single_frame(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        let decoder = self.decoder.borrow_mut();
        if decoder.is_finished() && decoder.can_collect() == 0 {
            // No more bytes of this frame can ever be decoded.
            return Ok(0);
        }

        // Loop until the decoder has decoded far enough for us to collect at least some bytes.
        // Returning 0 here would signal an EOF which would be wrong when the decoder is not yet
        // finished. The frame decoder reads exact amounts, so this does not consume bytes from
        // the next frame.
        while decoder.can_collect() == 0 && !decoder.is_finished() {
            decoder
                .decode_blocks(&mut self.source, BlockDecodingStrategy::UptoBlocks(1))
                .map_err(decoder_error)?;
        }

        decoder.read(buf)
    }

    /// Read every frame in the source, draining decoded output as it becomes available.
    fn read_multi_frame(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if buf.is_empty() {
            return Ok(0);
        }

        let mut input = [0u8; 16 * 1024];
        loop {
            let written = {
                let decoder = self.decoder.borrow_mut();
                decoder
                    .decompress_chunk(&[], buf)
                    .map_err(decoder_error)?
                    .written
            };
            if written != 0 {
                return Ok(written);
            }

            let read = self.source.read(&mut input)?;
            if read == 0 {
                let decoder = self.decoder.borrow_mut();
                if decoder.at_frame_boundary() {
                    return Ok(0);
                }
                // The source is gone, but a header, block, checksum, or skippable payload is
                // unfinished. A silent Ok(0) here is exactly the bug this decoder used to have.
                return Err(decoder_error(FrameDecoderError::TruncatedFrame));
            }

            let written = {
                let decoder = self.decoder.borrow_mut();
                decoder
                    .decompress_chunk(&input[..read], buf)
                    .map_err(decoder_error)?
                    .written
            };
            if written != 0 {
                return Ok(written);
            }
        }
    }
}

fn decoder_error(error: FrameDecoderError) -> Error {
    #[cfg(feature = "std")]
    {
        Error::other(error)
    }
    #[cfg(not(feature = "std"))]
    {
        Error::new(ErrorKind::Other, alloc::boxed::Box::new(error))
    }
}

/// Read and discard exactly `length` bytes, for a skippable frame's payload.
fn skip_exact<READ: Read>(source: &mut READ, mut length: u64) -> Result<(), FrameDecoderError> {
    let mut buffer = [0u8; 8 * 1024];
    while length > 0 {
        let wanted = length.min(buffer.len() as u64) as usize;
        match source.read(&mut buffer[..wanted]) {
            Ok(0) => return Err(FrameDecoderError::FailedToSkipFrame),
            Ok(read) => length -= read as u64,
            Err(error) if error.kind() == crate::io::ErrorKind::Interrupted => {}
            Err(error) => {
                return Err(FrameDecoderError::ReadFrameHeaderError(
                    ReadFrameHeaderError::FrameDescriptorReadError(error),
                ))
            }
        }
    }
    Ok(())
}

/// Initialize the first frame, stepping over any leading skippable frames.
fn init_first_frame<READ: Read, DEC: BorrowMut<FrameDecoder>>(
    source: &mut READ,
    decoder: &mut DEC,
) -> Result<(), FrameDecoderError> {
    loop {
        match decoder.borrow_mut().init(&mut *source) {
            Ok(()) => return Ok(()),
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                length,
                ..
            })) => skip_exact(source, u64::from(length))?,
            Err(error) => return Err(error),
        }
    }
}

impl<READ: Read, DEC: BorrowMut<FrameDecoder>> Read for StreamingDecoder<READ, DEC> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if self.multi_frame {
            self.read_multi_frame(buf)
        } else {
            self.read_single_frame(buf)
        }
    }
}
