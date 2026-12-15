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

#[cfg(test)]
mod tests {
    use super::{skip_exact, StreamingDecoder};
    use crate::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
    use crate::io::{Error, ErrorKind, Read};
    use alloc::collections::VecDeque;
    use alloc::vec;
    use alloc::vec::Vec;

    // One-block frames written by the reference for `AAAA` and `BBBB`, each with a checksum.
    const FRAME_A: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0x21, 0x00, 0x00, 0x41, 0x41, 0x41, 0x41, 0x77, 0x3e,
        0xc4, 0x2b,
    ];
    const FRAME_B: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0x21, 0x00, 0x00, 0x42, 0x42, 0x42, 0x42, 0x94, 0x13,
        0xe2, 0x76,
    ];
    // The reference's frame for an empty payload, with a checksum.
    const EMPTY_FRAME: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x24, 0x00, 0x01, 0x00, 0x00, 0x99, 0xe9, 0xd8, 0x51,
    ];

    /// A reader that records every requested buffer length and can script short reads/errors.
    struct TestReader {
        data: Vec<u8>,
        pos: usize,
        max_chunk: usize,
        requests: Vec<usize>,
        pending_errors: VecDeque<ErrorKind>,
    }

    impl TestReader {
        fn new(data: &[u8], max_chunk: usize) -> Self {
            TestReader {
                data: Vec::from(data),
                pos: 0,
                max_chunk,
                requests: Vec::new(),
                pending_errors: VecDeque::new(),
            }
        }

        fn with_error(mut self, kind: ErrorKind) -> Self {
            self.pending_errors.push_back(kind);
            self
        }

        fn remaining(&self) -> &[u8] {
            &self.data[self.pos..]
        }
    }

    impl Read for TestReader {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
            self.requests.push(buf.len());
            if let Some(kind) = self.pending_errors.pop_front() {
                return Err(Error::from(kind));
            }
            let mut n = buf.len().min(self.data.len() - self.pos);
            if self.max_chunk != 0 {
                n = n.min(self.max_chunk);
            }
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn skip_exact_contract() {
        let data: Vec<u8> = (0..9001).map(|i| (i % 251) as u8).collect();

        // Zero bytes must not touch the source or read through an empty buffer.
        let mut zero = TestReader::new(&data, 0);
        skip_exact(&mut zero, 0).unwrap();
        assert_eq!(0, zero.pos, "skip_exact(0) сдвинул источник");
        assert!(
            zero.requests.is_empty(),
            "skip_exact(0) читал источник: {:?}",
            zero.requests
        );

        // A full buffer's worth plus a remainder: exact position, next byte intact, and the
        // chunk requested from the source is the 8 KiB buffer, not a different size.
        let mut full = TestReader::new(&data, 0);
        skip_exact(&mut full, 9000).unwrap();
        assert_eq!(9000, full.pos, "skip_exact пропустил не ровно 9000 байт");
        assert_eq!(
            &data[9000..],
            full.remaining(),
            "после skip_exact источник сдвинут не на golden-позицию"
        );
        assert_eq!(
            8 * 1024,
            full.requests[0],
            "первый запрос skip_exact обязан быть размером 8 KiB, получено {:?}",
            full.requests
        );

        // Short reads: the remaining count drops by what was read, not by what was asked for.
        let mut chunked = TestReader::new(&data[..40], 7);
        skip_exact(&mut chunked, 20).unwrap();
        assert_eq!(20, chunked.pos, "чанковый skip_exact сдвинулся не на 20");
        assert_eq!(20, chunked.remaining().len());
        assert_eq!(vec![20, 13, 6], chunked.requests);

        // Fewer bytes available than requested is a specific failure, after draining the input.
        let mut short = TestReader::new(&data[..3], 0);
        let err = skip_exact(&mut short, 4).unwrap_err();
        assert!(
            matches!(err, FrameDecoderError::FailedToSkipFrame),
            "нехватка байт обязана дать FailedToSkipFrame, получено: {:?}",
            err
        );
        assert_eq!(3, short.pos, "нехватка байт должна дочитать до конца");

        // Interrupted is retried without consuming the length.
        let mut interrupted = TestReader::new(&data[..10], 0).with_error(ErrorKind::Interrupted);
        skip_exact(&mut interrupted, 4).unwrap();
        assert_eq!(4, interrupted.pos, "Interrupted не должен сдвигать пропуск");
        assert_eq!(
            2,
            interrupted.requests.len(),
            "Interrupted обязан быть повторён"
        );

        // Any other error is wrapped as a descriptor read error and not retried.
        let mut fatal = TestReader::new(&data[..10], 0).with_error(ErrorKind::Other);
        let err = skip_exact(&mut fatal, 4).unwrap_err();
        match err {
            FrameDecoderError::ReadFrameHeaderError(
                ReadFrameHeaderError::FrameDescriptorReadError(error),
            ) => assert_eq!(
                ErrorKind::Other,
                error.kind(),
                "в обёртке обязан сохраниться исходный kind"
            ),
            other => panic!(
                "ожидалась обёртка FrameDescriptorReadError, получено: {:?}",
                other
            ),
        }
        assert_eq!(0, fatal.pos, "ошибка чтения не должна сдвигать источник");
        assert_eq!(
            1,
            fatal.requests.len(),
            "не-Interrupted ошибку нельзя повторять"
        );
    }

    #[test]
    fn multi_frame_flag_defaults_and_toggles() {
        let stream = StreamingDecoder::new(FRAME_A).unwrap();
        assert!(
            stream.is_multi_frame(),
            "new обязан включать multi-frame по умолчанию"
        );

        let stream = StreamingDecoder::new_with_max_window_size(
            FRAME_A,
            crate::decoding::DEFAULT_MAX_WINDOW_SIZE,
        )
        .unwrap();
        assert!(
            stream.is_multi_frame(),
            "new_with_max_window_size обязан включать multi-frame"
        );

        let decoder = crate::decoding::FrameDecoder::new();
        let stream = StreamingDecoder::new_with_decoder(FRAME_A, decoder).unwrap();
        assert!(
            stream.is_multi_frame(),
            "new_with_decoder обязан включать multi-frame"
        );

        let mut stream = StreamingDecoder::new(FRAME_A).unwrap();
        for value in [false, true, false, true] {
            stream.set_multi_frame(value);
            assert_eq!(
                value,
                stream.is_multi_frame(),
                "set_multi_frame({value}) не сохранил значение"
            );
        }
    }

    #[test]
    fn single_frame_reads_one_frame_and_stops_at_the_next() {
        crate::tests::with_watchdog("single_frame_reads_one_frame", || {
            let mut input = Vec::from(FRAME_A);
            input.extend_from_slice(FRAME_B);

            let mut stream = StreamingDecoder::new(input.as_slice()).unwrap();
            stream.set_multi_frame(false);
            let mut out = [0u8; 8];
            let n = Read::read(&mut stream, &mut out).unwrap();
            assert_eq!(4, n, "single-frame read обязан вернуть 4 байта");
            assert_eq!(b"AAAA", &out[..n]);
            let n = Read::read(&mut stream, &mut out).unwrap();
            assert_eq!(0, n, "после первого кадра обязан быть чистый EOF");
            assert_eq!(
                &input[FRAME_A.len()..],
                *stream.get_ref(),
                "single-frame режим обязан оставить источник на следующем кадре"
            );

            // One byte at a time: after the decoder finishes the frame it still has bytes to
            // collect, and the early return must not fire while `can_collect()` is non-zero.
            let mut stream = StreamingDecoder::new(input.as_slice()).unwrap();
            stream.set_multi_frame(false);
            let mut one = [0u8; 1];
            for expected in b"AAAA" {
                let n = Read::read(&mut stream, &mut one).unwrap();
                assert_eq!(1, n, "пошаговое чтение вернуло {n} вместо 1");
                assert_eq!(*expected, one[0]);
            }
            let n = Read::read(&mut stream, &mut one).unwrap();
            assert_eq!(0, n);
            assert_eq!(&input[FRAME_A.len()..], *stream.get_ref());
        });
    }

    #[test]
    fn single_frame_empty_frame_is_a_clean_eof() {
        crate::tests::with_watchdog("single_frame_empty_frame", || {
            let mut stream = StreamingDecoder::new(EMPTY_FRAME).unwrap();
            stream.set_multi_frame(false);
            let mut buf = [0u8; 4];
            let n = Read::read(&mut stream, &mut buf).unwrap();
            assert_eq!(0, n, "пустой кадр обязан дать чистый EOF, а не ошибку");
            assert!(
                stream.get_ref().is_empty(),
                "пустой кадр обязан быть дочитан до конца источника"
            );
        });
    }

    #[test]
    fn multi_frame_reads_source_in_16k_chunks() {
        crate::tests::with_watchdog("multi_frame_16k_chunks", || {
            let mut input = Vec::from(FRAME_A);
            input.extend_from_slice(FRAME_B);
            let mut stream = StreamingDecoder::new(TestReader::new(&input, 0)).unwrap();
            assert!(stream.is_multi_frame());
            stream.get_mut().requests.clear();

            let mut decoded = Vec::new();
            loop {
                let mut buf = [0u8; 5];
                let n = Read::read(&mut stream, &mut buf).unwrap();
                if n == 0 {
                    break;
                }
                decoded.extend_from_slice(&buf[..n]);
            }
            assert_eq!(b"AAAABBBB", decoded.as_slice());
            let requests = &stream.get_ref().requests;
            assert!(
                !requests.is_empty(),
                "multi-frame чтение не читало источник"
            );
            assert!(
                requests.iter().all(|&n| n == 16 * 1024),
                "multi-frame обязан читать источник буфером 16 KiB, запросы: {:?}",
                requests
            );
        });
    }
}
