//! Incremental compression: feeding a frame in chunks instead of as one `Read`.
//!
//! [`FrameCompressor`] reads its source to end-of-file and cannot stop in between. That is fine for
//! a file and wrong for a socket, a pipe, or anything whose data arrives over time. This module
//! drives the same encoder a block at a time and gives the caller the produced bytes as they appear
//! instead of writing them to a `Write`.
//!
//! ```
//! use ruzstd::encoding::stream::{CompressStream, EndDirective};
//! use ruzstd::encoding::CompressionLevel;
//!
//! # fn main() -> Result<(), ruzstd::encoding::EncodingError> {
//! let mut encoder = CompressStream::new(CompressionLevel::Default);
//! let mut out = [0u8; 4096];
//! let mut frame = Vec::new();
//!
//! for chunk in [b"first piece, ".as_slice(), b"second piece.".as_slice()] {
//!     let mut progress = encoder.compress_chunk(chunk, &mut out, EndDirective::Continue)?;
//!     frame.extend_from_slice(&out[..progress.written]);
//!     // A full output slice means there may be more to take; a partial one means there is not.
//!     while progress.written == out.len() {
//!         progress = encoder.compress_chunk(&[], &mut out, EndDirective::Continue)?;
//!         frame.extend_from_slice(&out[..progress.written]);
//!     }
//! }
//! loop {
//!     let progress = encoder.compress_chunk(&[], &mut out, EndDirective::End)?;
//!     frame.extend_from_slice(&out[..progress.written]);
//!     if progress.remaining == 0 {
//!         break;
//!     }
//! }
//! # assert!(!frame.is_empty());
//! # Ok(())
//! # }
//! ```
//!
//! The frame this produces is byte-for-byte the frame [`FrameCompressor::compress`] produces for the
//! same source and level, whatever the chunk sizes are. That property is the point of the module:
//! block boundaries are the encoder's decision, never the caller's chunking.
//!
//! [`FrameCompressor::compress`]: super::FrameCompressor::compress

use alloc::vec::Vec;

use crate::encoding::frame_compressor::FrameCompressor;
use crate::encoding::match_generator::{MatchGeneratorDriver, SLICE_SIZE};
use crate::encoding::{CompressionLevel, EncodingError};
use crate::io::ErrorKind;

/// What the caller wants to happen after the bytes it just handed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndDirective {
    /// Collect more data; the encoder decides when to emit a block.
    Continue,
    /// Emit everything handed over so far as at least one block and keep the frame open. What is
    /// written is decodable up to this point, though a decoder reports a truncated frame until it
    /// sees [`EndDirective::End`].
    Flush,
    /// Emit the rest and close the frame. Anything handed over after this starts a new frame.
    End,
}

/// What one [`CompressStream::compress_chunk`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamProgress {
    /// Source bytes taken from the input slice.
    pub read: usize,
    /// Bytes written into the output slice.
    pub written: usize,
    /// Bytes the encoder still holds: output that did not fit into the slice, plus source it has
    /// not yet formed into a block.
    ///
    /// This is a report, not an instruction. Buffered source on `Continue` is normal and stays
    /// buffered until a full block accumulates, so a caller must not loop on it - the signal to call
    /// again is that the output slice came back full.
    pub remaining: usize,
}

/// A `WouldBlock` error, built the way the active `io` module wants it.
///
/// The two modules have the same shape but not the same constructor: `std`'s takes anything that is
/// an `Error`, the no-std one takes a boxed `Display`. One helper keeps that difference out of the
/// call site.
fn would_block(message: &'static str) -> crate::io::Error {
    #[cfg(feature = "std")]
    {
        crate::io::Error::new(ErrorKind::WouldBlock, message)
    }
    #[cfg(not(feature = "std"))]
    {
        crate::io::Error::new(ErrorKind::WouldBlock, alloc::boxed::Box::new(message))
    }
}

/// An encoder that takes its source in pieces and hands the frame back as it goes.
///
/// Nothing larger than one block of source is ever buffered, so the memory this needs does not grow
/// with the stream. See the module documentation for the shape of a call.
pub struct CompressStream {
    inner: FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver>,
    /// Whether the frame is laid out the way the reference's multithreaded path lays it out.
    ///
    /// [`Self::new`] writes the single-threaded layout. A stream that fits one ZSTDMT job - which
    /// is every source up to the job size the parameters derive - differs from it only in the
    /// match finder's slide emulation and in which block may carry the last flag; once a source
    /// spans more than one job the streaming caller would also have to cut job boundaries, and
    /// this type does not. It is enough for comparing the two layouts on a source of one job, and
    /// the field is a lie for a larger one, so the CLI's own MT path remains the only writer of
    /// multi-job frames.
    mt_layout: bool,
}

impl CompressStream {
    /// An encoder for `level`, with the same defaults as [`FrameCompressor::new`]: the checksum on,
    /// the content size written when it is known.
    ///
    /// [`FrameCompressor::new`]: super::FrameCompressor::new
    pub fn new(level: CompressionLevel) -> Self {
        let mut inner = FrameCompressor::new(level);
        inner.stream_start();
        Self {
            inner,
            mt_layout: false,
        }
    }

    /// An encoder for explicit parameters, with the frame's pledge left to `src_size`.
    ///
    /// `None` writes a frame that does not state its size, which is what a source arriving in
    /// pieces genuinely has; `Some` writes the size and lets the decoder use a single segment when
    /// the window covers it. The parameters are used as given - the caller resolves them for the
    /// source, as [`super::CompressionParameters::for_size`] and `with_overrides` do - because a
    /// stream's caller is the only one that knows whether it wants the row resolved for a size it
    /// may not have.
    pub fn with_parameters(
        parameters: super::CompressionParameters,
        src_size: Option<u64>,
    ) -> Self {
        let mut inner = FrameCompressor::with_parameters(parameters, src_size);
        inner.stream_start();
        Self {
            inner,
            mt_layout: false,
        }
    }

    /// The parameters this encoder will use, for a caller that reports them.
    pub fn parameters(&self) -> &super::CompressionParameters {
        self.inner.parameters()
    }

    /// Apply a `--zstd=` set before the first chunk, rebuilding the window from the result.
    pub fn set_compression_parameter_overrides(
        &mut self,
        overrides: &super::CompressionParameterOverrides,
    ) {
        self.inner.set_compression_parameter_overrides(overrides);
    }

    /// Write the frame in the default (ZSTDMT) rather than the single-threaded layout.
    ///
    /// Only meaningful before the first chunk, and only honest for a source that fits one job -
    /// see the field's comment. The two layouts coincide on the 64 MiB source the large-dictionary
    /// test uses, but the flag still has to reach the match finder: the slide emulation and the
    /// last-block rule are layout properties, not caller-chunking properties.
    pub fn set_mt_layout(&mut self, enabled: bool) {
        self.mt_layout = enabled;
        self.inner.set_mt_layout(enabled);
    }

    /// Compress as much of `input` as it can, write what it can into `output`, and report both.
    ///
    /// `input` and `output` may be any size, including one byte. A call makes progress in one of
    /// three ways - it takes input, it writes output, or it closes the frame. If it can do none of
    /// those it returns [`ErrorKind::WouldBlock`], which means "give me a bigger output slice"; it
    /// never spins.
    ///
    /// The whole input is always taken: the encoder buffers at most one block of source, so there is
    /// nothing to defer. The output may not fit, which is what `remaining` reports.
    pub fn compress_chunk(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        end: EndDirective,
    ) -> Result<StreamProgress, EncodingError> {
        if output.is_empty() {
            return Err(EncodingError::Destination(would_block(
                "the output slice is empty",
            )));
        }
        if self.inner.stream_finished() && self.inner.stream_pending() > 0 {
            // The frame is closed but its last bytes did not fit the caller's slice. Keep handing
            // those out; starting the next frame before they leave would put its header in front
            // of the previous frame's tail.
            let written = self.inner.stream_drain_into(output);
            return Ok(StreamProgress {
                read: 0,
                written,
                remaining: self.inner.stream_pending(),
            });
        }
        if self.inner.stream_finished() {
            // `ZSTD_compressStream2` resets its session when `End` completes; the next call begins
            // a new frame. `End` as that first call also pledges its input size, which is zero for
            // the empty call and makes a single-segment content-size-zero header. A `Continue` or
            // `Flush` leaves the size unknown, exactly as it does on a fresh encoder.
            let src_size = match end {
                EndDirective::End => Some(input.len() as u64),
                EndDirective::Continue | EndDirective::Flush => None,
            };
            self.inner.stream_restart(src_size)?;
        } else if self.inner.stream_not_started() {
            // Writes the header into the encoder's own buffer; it leaves with the first block, or
            // with the drain below when no block is due yet.
            self.inner.begin_frame()?;
            // `begin_frame` starts a run with `job_is_last` clear, which is right for the first
            // of several ZSTDMT jobs and wrong for the one job this stream writes.
            if self.mt_layout {
                self.inner.stream_mark_job_last();
            }
        }
        self.inner.stream_push(input);
        let read = input.len();

        let end_input = !matches!(end, EndDirective::Continue);
        let mut written = 0usize;
        loop {
            // A block exists when the encoder has one to make: a full block's worth for `Continue`,
            // any buffered bytes for `Flush`, and for `End` a block even when nothing is left - an
            // empty last block is what closes a frame whose source ended on a block boundary.
            let buffered = self.inner.stream_buffered();
            let make_block = match end {
                EndDirective::Continue => buffered >= SLICE_SIZE,
                EndDirective::Flush => buffered > 0,
                EndDirective::End => buffered > 0 || !self.inner.stream_finished(),
            };
            if !make_block {
                break;
            }
            let end_marks_last = matches!(end, EndDirective::End);
            let Some((block, last_block)) =
                self.inner.read_block_stream(end_input, end_marks_last)?
            else {
                break;
            };
            let finished = self.inner.encode_block(block, last_block)?;
            // Push it out before making another, so a small output slice is never overrun.
            written += self.inner.stream_drain_into(&mut output[written..]);
            if finished {
                self.inner.finish_frame()?;
                break;
            }
            if written == output.len() {
                // Full: hand control back. The rest stays in the drain.
                break;
            }
        }

        // The header, when no block was due, and any block output the slice could not take.
        written += self.inner.stream_drain_into(&mut output[written..]);
        let remaining = self.inner.stream_pending();
        Ok(StreamProgress {
            read,
            written,
            remaining,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::FrameCompressor;
    // `read_to_end` comes from the `Read` trait, which is not in scope by default here.
    use crate::io::Read as _;

    use alloc::string::String;
    use std::eprintln;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Feed one directive call and take every byte it releases, looping only while the encoder
    /// reports output that did not fit. The output slice in these tests is deliberately generous,
    /// so the loop is for `End`'s `remaining` report rather than a real full slice.
    fn feed_profile(
        encoder: &mut CompressStream,
        input: &[u8],
        output: &mut [u8],
        end: EndDirective,
        frame: &mut Vec<u8>,
    ) {
        let mut progress = encoder
            .compress_chunk(input, output, end)
            .expect("профиль потока");
        frame.extend_from_slice(&output[..progress.written]);
        if matches!(end, EndDirective::End) {
            while progress.remaining != 0 {
                progress = encoder
                    .compress_chunk(&[], output, end)
                    .expect("дренаж end");
                frame.extend_from_slice(&output[..progress.written]);
            }
        } else {
            while progress.written == output.len() {
                progress = encoder
                    .compress_chunk(&[], output, end)
                    .expect("дренаж директивы");
                frame.extend_from_slice(&output[..progress.written]);
            }
        }
    }

    /// The frame the streaming encoder writes for one `(chunk, mode)` profile.
    ///
    /// The schedule is the one `scripts/reference/streamseq.c` executes: `flush-empty` and
    /// `flush-boundary` add their own empty flushes, and `after` appends the two calls of the
    /// post-`End` reuse probes. Keeping the two sides mechanically identical is what lets the
    /// comparison be a byte equality rather than a size or a decode.
    fn profile_frame(
        level: CompressionLevel,
        data: &[u8],
        chunk: usize,
        mode: &str,
        after: Option<&str>,
    ) -> Vec<u8> {
        assert!(chunk > 0);
        let mut encoder = CompressStream::new(level);
        // One byte per flushed block costs four bytes of header each; leave room for that and for
        // the rare compressed block larger than its source.
        let mut output = alloc::vec![0u8; data.len() * 6 + (1 << 20)];
        let mut frame = Vec::new();

        if mode == "flush-empty" {
            feed_profile(
                &mut encoder,
                &[],
                &mut output,
                EndDirective::Flush,
                &mut frame,
            );
        }

        let mut consumed = 0usize;
        while consumed < data.len() {
            let len = chunk.min(data.len() - consumed);
            let piece = &data[consumed..consumed + len];
            consumed += len;
            if mode == "flush" {
                feed_profile(
                    &mut encoder,
                    piece,
                    &mut output,
                    EndDirective::Flush,
                    &mut frame,
                );
            } else {
                feed_profile(
                    &mut encoder,
                    piece,
                    &mut output,
                    EndDirective::Continue,
                    &mut frame,
                );
                if mode == "continue-flush"
                    || mode == "flush-empty"
                    || (mode == "flush-boundary" && consumed.is_multiple_of(SLICE_SIZE))
                {
                    feed_profile(
                        &mut encoder,
                        &[],
                        &mut output,
                        EndDirective::Flush,
                        &mut frame,
                    );
                }
            }
        }

        feed_profile(
            &mut encoder,
            &[],
            &mut output,
            EndDirective::End,
            &mut frame,
        );

        if let Some(after) = after {
            let (payload, directive) = match after {
                "continue" => (&b"XYZ"[..], EndDirective::Continue),
                "flush" => (&b""[..], EndDirective::Flush),
                "flush-data" => (&b"XYZ"[..], EndDirective::Flush),
                "end" => (&b""[..], EndDirective::End),
                other => panic!("неизвестная после-end директива {}", other),
            };
            feed_profile(&mut encoder, payload, &mut output, directive, &mut frame);
            // `end` is already the closing call; the other forms start a frame that still needs it.
            if !matches!(directive, EndDirective::End) {
                feed_profile(
                    &mut encoder,
                    &[],
                    &mut output,
                    EndDirective::End,
                    &mut frame,
                );
            }
        }

        frame
    }

    /// The oracle binary, if it can be found or built next to the reference library.
    ///
    /// `RRL_STREAMSEQ` names it directly. Otherwise a `streamseq` beside `RRL_ZSTD_REF` (or the
    /// cached 1.6.0 `zstd`) is used; failing that the C file is compiled against the reference's
    /// `libzstd.a`, which is the same command the header of `streamseq.c` documents. A checkout
    /// without the reference skips the comparison, as the other oracle tests do; a reference that
    /// is present but cannot build an oracle is a hard failure, so a gate cannot silently lose
    /// the comparison.
    fn streamseq_oracle() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("RRL_STREAMSEQ") {
            let path = PathBuf::from(path);
            assert!(
                path.is_file(),
                "RRL_STREAMSEQ={} не существует",
                path.display()
            );
            return Some(path);
        }

        let reference = std::env::var_os("RRL_ZSTD_REF")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var("HOME").unwrap_or_default())
                    .join(".cache/rrl-zstd-ref/1.6.0/zstd")
            });
        if let Some(parent) = reference.parent() {
            let sibling = parent.join("streamseq");
            if sibling.is_file() {
                return Some(sibling);
            }
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("каталог репозитория")
            .join("scripts/reference/streamseq.c");
        let mut libraries = alloc::vec::Vec::new();
        if let Some(parent) = reference.parent() {
            libraries.push(parent.join("lib"));
        }
        if let Some(home) = std::env::var_os("HOME") {
            let root = PathBuf::from(home).join(".cache/rrl-zstd-ref");
            libraries.push(root.join("1.6.0/lib"));
            libraries.push(root.join("build-bullseye/lib"));
            libraries.push(root.join("build-mt/lib"));
        }
        libraries.push(PathBuf::from("/ref/1.6.0/lib"));
        let Some(library) = libraries
            .into_iter()
            .find(|dir| dir.join("libzstd.a").is_file() && dir.join("zstd.h").is_file())
        else {
            if reference.is_file() {
                panic!(
                    "эталон {} есть, но libzstd.a для оракула не найден",
                    reference.display()
                );
            }
            eprintln!(
                "stream: эталон {} недоступен, сверка с оракулом пропущена",
                reference.display()
            );
            return None;
        };

        let binary = std::env::temp_dir().join(alloc::format!(
            "ruzstd-streamseq-{}-{}",
            std::process::id(),
            PROFILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
        let result = Command::new(&compiler)
            .arg("-O2")
            .arg(alloc::format!("-I{}", library.display()))
            .arg("-o")
            .arg(&binary)
            .arg(&source)
            .arg(library.join("libzstd.a"))
            .output()
            .unwrap_or_else(|error| panic!("не удалось запустить {:?}: {error}", compiler));
        assert!(
            result.status.success(),
            "сборка streamseq провалилась: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(binary.is_file(), "streamseq не появился после сборки");
        Some(binary)
    }

    static PROFILE_COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Run the oracle for one profile and return its frame.
    fn oracle_frame(
        oracle: &Path,
        level: i32,
        data: &[u8],
        chunk: usize,
        mode: &str,
        after: Option<&str>,
    ) -> Vec<u8> {
        let serial = PROFILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(alloc::format!(
            "ruzstd-stream-profile-{}-{}",
            std::process::id(),
            serial
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("рабочий каталог оракула");
        let input = dir.join("input.bin");
        let output = dir.join("frame.zst");
        std::fs::write(&input, data).expect("запись входа оракула");

        let mut command = Command::new(oracle);
        command
            .arg(alloc::format!("{level}"))
            .arg(&input)
            .arg(&output)
            .arg(alloc::format!("{chunk}"))
            .arg(mode);
        if let Some(after) = after {
            command.arg(after);
        }
        let result = command.output().expect("запуск streamseq");
        assert!(
            result.status.success(),
            "streamseq {:?} завершился с {:?}: {}",
            command,
            result.status.code(),
            String::from_utf8_lossy(&result.stderr)
        );
        let frame = std::fs::read(&output).expect("кадр оракула");
        let _ = std::fs::remove_dir_all(&dir);
        frame
    }

    /// The frame the blocking encoder writes, for comparison.
    fn blocking_frame(level: CompressionLevel, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut compressor = FrameCompressor::new(level);
        compressor.set_source(data);
        compressor.set_drain(&mut out);
        compressor.compress();
        out
    }

    /// The same source, fed in `chunk`-byte pieces, drained through an `out_size`-byte slice.
    fn streaming_frame(
        level: CompressionLevel,
        data: &[u8],
        chunk: usize,
        out_size: usize,
    ) -> Vec<u8> {
        let mut encoder = CompressStream::new(level);
        let mut frame = Vec::new();
        let mut out = alloc::vec![0u8; out_size];
        let mut pos = 0;
        while pos < data.len() {
            let end = (pos + chunk).min(data.len());
            let mut progress = encoder
                .compress_chunk(&data[pos..end], &mut out, EndDirective::Continue)
                .expect("chunk");
            frame.extend_from_slice(&out[..progress.written]);
            assert_eq!(end - pos, progress.read, "весь кусок обязан быть принят");
            // A full slice may hide more output; a partial one means everything is out. Looping on
            // `remaining` instead would spin: buffered source on `Continue` is not a reason to call.
            while progress.written == out.len() {
                progress = encoder
                    .compress_chunk(&[], &mut out, EndDirective::Continue)
                    .expect("drain");
                frame.extend_from_slice(&out[..progress.written]);
            }
            pos = end;
        }
        loop {
            let progress = encoder
                .compress_chunk(&[], &mut out, EndDirective::End)
                .expect("end");
            frame.extend_from_slice(&out[..progress.written]);
            if progress.remaining == 0 {
                break;
            }
        }
        frame
    }

    /// A source of `len` bytes that compresses well and repeats across block boundaries.
    fn source(len: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(len);
        let mut counter = 0usize;
        while data.len() < len {
            data.extend_from_slice(
                alloc::format!("record {} of the streaming fixture\n", counter % 97).as_bytes(),
            );
            counter += 1;
        }
        data.truncate(len);
        data
    }

    /// The frame does not depend on how the caller cut its input or its output.
    ///
    /// This is the whole contract: block boundaries are the encoder's, not the caller's. A port that
    /// flushes a block wherever the input slice happens to end produces a valid frame that no longer
    /// matches the reference's, and that failure only shows up as a size difference.
    #[test]
    fn the_frame_does_not_depend_on_chunk_or_buffer_size() {
        // Three blocks and a remainder, so the boundary cases all occur: a full block, a split
        // block, and a partial last one.
        let data = source(3 * 128 * 1024 + 4321);
        for level in [
            CompressionLevel::Fastest,
            CompressionLevel::Default,
            CompressionLevel::Better,
        ] {
            let expected = blocking_frame(level, &data);
            for (chunk, out_size) in [
                (1usize, 65536usize),
                (100, 4096),
                (4096, 1),
                (128 * 1024, 7),
                (128 * 1024, 200_000),
                (data.len(), 65536),
            ] {
                let actual = streaming_frame(level, &data, chunk, out_size);
                assert_eq!(
                    expected,
                    actual,
                    "{level:?}: кусок {chunk}, выход {out_size} дал другой кадр ({} против {})",
                    actual.len(),
                    expected.len()
                );
            }
        }
    }

    /// An empty output slice is refused, not spun on.
    #[test]
    fn an_empty_output_slice_is_refused() {
        let mut encoder = CompressStream::new(CompressionLevel::Default);
        let error = encoder
            .compress_chunk(b"data", &mut [], EndDirective::Continue)
            .expect_err("пустой выход обязан дать ошибку");
        let message = alloc::format!("{error}");
        assert!(
            message.contains("would block") || message.contains("output"),
            "ошибка обязана назвать причину: {}",
            message
        );
    }

    /// `Flush` makes the bytes so far decodable without closing the frame.
    #[test]
    fn a_flush_is_decodable_before_the_frame_ends() {
        let data = source(300_000);
        // Numeric 5 is the level whose greedy row exposed the segment-boundary bug this test now
        // pins; `Default`'s named row has no numeric oracle to name.
        let level = CompressionLevel::numeric(5);
        let mut encoder = CompressStream::new(level);
        let mut out = alloc::vec![0u8; 4096];
        let mut frame = Vec::new();
        let mut pos = 0;
        while pos < data.len() {
            let end = (pos + 50_000).min(data.len());
            let mut progress = encoder
                .compress_chunk(&data[pos..end], &mut out, EndDirective::Flush)
                .expect("flush");
            frame.extend_from_slice(&out[..progress.written]);
            while progress.written == out.len() {
                progress = encoder
                    .compress_chunk(&[], &mut out, EndDirective::Flush)
                    .expect("drain");
                frame.extend_from_slice(&out[..progress.written]);
            }
            pos = end;
        }

        // A truncated frame is exactly what a flush leaves behind, so the decoder is expected to
        // complain - what it must not do is fail before returning the bytes it has.
        let mut decoded = Vec::new();
        let mut decoder =
            crate::decoding::StreamingDecoder::new(&frame[..]).expect("заголовок читается");
        let read = decoder.read_to_end(&mut decoded);
        assert!(
            read.is_err() || decoded == data[..decoded.len()],
            "то, что декодер успел отдать, обязано быть началом источника"
        );
        assert!(decoded.len() < data.len(), "кадр ещё не закрыт");

        // Close the frame now that the prefix has been checked.
        feed_profile(&mut encoder, &[], &mut out, EndDirective::End, &mut frame);

        // The prefix check above is deliberately weak - a frame that closes on the first flush
        // and starts another frame still yields a correct prefix. Compare the whole frame with
        // the reference: the flush must create one non-last block inside one frame, and every
        // later chunk must land in that same frame.
        if let Some(oracle) = streamseq_oracle() {
            let reference = oracle_frame(&oracle, 5, &data, 50_000, "flush", None);
            assert_eq!(
                reference,
                frame,
                "кадр с flush-блоками разошёлся с эталоном ({} против {})",
                frame.len(),
                reference.len()
            );
        }
    }

    /// Every directive profile the stream API offers, compared with the reference byte for byte.
    ///
    /// Size equality is not the assertion: the project has met equal-length frames with different
    /// bytes four times. Each row says which directive the caller issued after every chunk and,
    /// for the last group, what it does after `End` has closed the frame.
    #[test]
    fn stream_directive_profiles_match_the_reference() {
        let Some(oracle) = streamseq_oracle() else {
            return;
        };
        let data = source(300_000);
        let profiles: [(&str, usize); 6] = [
            ("continue", 50_000),
            ("flush", 50_000),
            ("continue-flush", 50_000),
            ("flush", 1_013),
            ("flush-empty", 128 * 1024),
            ("flush-boundary", 65_536),
        ];
        for (level, oracle_level) in [
            (CompressionLevel::numeric(1), 1),
            (CompressionLevel::numeric(5), 5),
        ] {
            for (mode, chunk) in profiles {
                let ours = profile_frame(level, &data, chunk, mode, None);
                let reference = oracle_frame(&oracle, oracle_level, &data, chunk, mode, None);
                assert_eq!(
                    reference,
                    ours,
                    "{level:?} {mode} chunk {chunk}: кадр разошёлся ({} против {})",
                    ours.len(),
                    reference.len()
                );
            }
        }

        // `End` closes the frame; the reference then resets its session and the next directive
        // starts a new one. Ours must do the same, including the empty `End` whose new frame
        // pledges size zero and therefore uses a single-segment header.
        for after in ["continue", "flush", "flush-data", "end"] {
            let ours = profile_frame(
                CompressionLevel::numeric(1),
                &data,
                50_000,
                "continue",
                Some(after),
            );
            let reference = oracle_frame(&oracle, 1, &data, 50_000, "continue", Some(after));
            assert_eq!(
                reference,
                ours,
                "директива {after} после End разошлась ({} против {})",
                ours.len(),
                reference.len()
            );
        }
    }
}
