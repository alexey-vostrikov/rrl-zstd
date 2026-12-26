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
            .expect("stream profile");
        frame.extend_from_slice(&output[..progress.written]);
        if matches!(end, EndDirective::End) {
            while progress.remaining != 0 {
                progress = encoder
                    .compress_chunk(&[], output, end)
                    .expect("draining end");
                frame.extend_from_slice(&output[..progress.written]);
            }
        } else {
            while progress.written == output.len() {
                progress = encoder
                    .compress_chunk(&[], output, end)
                    .expect("draining the directive");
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
                other => panic!("unknown after-End directive {}", other),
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

    /// An oracle binary, built from its C source against the reference library.
    ///
    /// `override_env` names it directly when set (for example `RRL_STREAMSEQ`). Otherwise a
    /// binary with `name` beside the 1.6.0 `zstd` (built on demand by the test helper) is
    /// used; failing that, `source` is compiled against the reference's `libzstd.a`, the
    /// command the file's header documents.
    ///
    /// A missing reference is a **hard failure**, not a skip. These tests exist to compare with
    /// the reference, and a green run without it used to be indistinguishable from a run that
    /// made no comparison at all. The message says which path was searched.
    fn reference_oracle(name: &str, override_env: &str, source: &str) -> PathBuf {
        if let Some(path) = std::env::var_os(override_env) {
            let path = PathBuf::from(path);
            assert!(
                path.is_file(),
                "{override_env}={} does not exist",
                path.display()
            );
            return path;
        }

        let reference = crate::tests::reference::single_zstd();
        if let Some(parent) = reference.parent() {
            let sibling = parent.join(name);
            if sibling.is_file() {
                return sibling;
            }
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repository directory")
            .join(source);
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
            panic!(
                "reference {} is needed for {name}, but libzstd.a was not found;                  oracle comparison is not skipped",
                reference.display()
            );
        };

        let binary = std::env::temp_dir().join(alloc::format!(
            "ruzstd-{name}-{}-{}",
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
            .unwrap_or_else(|error| panic!("failed to start {:?}: {error}", compiler));
        assert!(
            result.status.success(),
            "building {name} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(binary.is_file(), "{} did not appear after the build", name);
        binary
    }

    fn streamseq_oracle() -> PathBuf {
        reference_oracle(
            "streamseq",
            "RRL_STREAMSEQ",
            "scripts/reference/streamseq.c",
        )
    }

    fn streamreturn_oracle() -> PathBuf {
        reference_oracle(
            "streamreturn",
            "RRL_STREAMRETURN",
            "scripts/reference/streamreturn.c",
        )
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
        std::fs::create_dir_all(&dir).expect("oracle working directory");
        let input = dir.join("input.bin");
        let output = dir.join("frame.zst");
        std::fs::write(&input, data).expect("writing oracle input");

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
        let result = command.output().expect("running streamseq");
        assert!(
            result.status.success(),
            "streamseq {:?} exited with {:?}: {}",
            command,
            result.status.code(),
            String::from_utf8_lossy(&result.stderr)
        );
        let frame = std::fs::read(&output).expect("oracle frame");
        let _ = std::fs::remove_dir_all(&dir);
        frame
    }

    /// One call from either side: the directive, what moved, and the number the call returned.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct CallTrace {
        dir: char,
        read: usize,
        written: usize,
        returned: usize,
    }

    /// Parse `<dir>:<n>` steps. The script is the caller: it is not adjusted to what succeeds.
    fn script_steps(script: &str) -> Vec<(char, usize)> {
        script
            .split(';')
            .map(|step| {
                let (dir, n) = step.split_once(':').expect("a step like c:123");
                let dir = dir.trim().chars().next().expect("directive");
                let n: usize = n.trim().parse().expect("step length");
                (dir, n)
            })
            .collect()
    }

    /// Run the script through the reference and keep every call's return value.
    fn oracle_return_trace(
        oracle: &Path,
        level: i32,
        data: &[u8],
        outcap: usize,
        script: &str,
    ) -> Vec<CallTrace> {
        let serial = PROFILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(alloc::format!(
            "ruzstd-stream-return-{}-{}",
            std::process::id(),
            serial
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("oracle working directory");
        let input = dir.join("input.bin");
        let output = dir.join("frame.zst");
        std::fs::write(&input, data).expect("writing oracle input");
        let result = Command::new(oracle)
            .arg(alloc::format!("{level}"))
            .arg(&input)
            .arg(&output)
            .arg(alloc::format!("{outcap}"))
            .arg(script)
            .output()
            .expect("running streamreturn");
        assert!(
            result.status.success(),
            "streamreturn {:?} exited with {:?}: {}",
            script,
            result.status.code(),
            String::from_utf8_lossy(&result.stderr)
        );
        let text = String::from_utf8(result.stdout).expect("streamreturn output");
        let _ = std::fs::remove_dir_all(&dir);

        let mut calls = Vec::new();
        for line in text.lines() {
            if !line.starts_with("call ") {
                continue;
            }
            let f: Vec<&str> = line.split_whitespace().collect();
            assert_eq!(f[2], "dir", "parsing line {:?}", line);
            let dir = f[3].chars().next().expect("directive");
            let read: usize = f[7].parse().expect("in.pos");
            let written: usize = f[11].parse().expect("out.pos");
            let ret = f[13];
            assert!(
                !ret.starts_with("err:"),
                "the reference rejected step {:?}; the scenario must be valid",
                line
            );
            calls.push(CallTrace {
                dir,
                read,
                written,
                returned: ret.parse().expect("ret"),
            });
        }
        calls
    }

    /// Run the same script through this encoder, one `compress_chunk` per step.
    fn our_return_trace(
        level: CompressionLevel,
        data: &[u8],
        outcap: usize,
        script: &str,
    ) -> Vec<CallTrace> {
        let mut encoder = CompressStream::new(level);
        let mut calls = Vec::new();
        let mut src = 0usize;
        for (dir, n) in script_steps(script) {
            let input = &data[src..src + n];
            let mut output = alloc::vec![0u8; outcap];
            let end = match dir {
                'c' => EndDirective::Continue,
                'f' => EndDirective::Flush,
                'e' => EndDirective::End,
                other => panic!("unknown directive {}", other),
            };
            let progress = encoder
                .compress_chunk(input, &mut output, end)
                .unwrap_or_else(|error| panic!("step {dir}:{n} rejected: {}", error));
            assert_eq!(
                progress.read, n,
                "step {dir}:{n} must accept the whole input"
            );
            src += n;
            calls.push(CallTrace {
                dir,
                read: progress.read,
                written: progress.written,
                returned: progress.remaining,
            });
        }
        assert_eq!(src, data.len(), "the scenario must consume the whole input");
        calls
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
            assert_eq!(end - pos, progress.read, "the whole chunk must be accepted");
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
                    "{level:?}: chunk {chunk}, output {out_size} gave a different frame ({} vs {})",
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
            .expect_err("an empty output must give an error");
        let message = alloc::format!("{error}");
        assert!(
            message.contains("would block") || message.contains("output"),
            "the error must name the reason: {}",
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
            crate::decoding::StreamingDecoder::new(&frame[..]).expect("the header parses");
        let read = decoder.read_to_end(&mut decoded);
        assert!(
            read.is_err() || decoded == data[..decoded.len()],
            "whatever the decoder managed to output must be a prefix of the source"
        );
        assert!(decoded.len() < data.len(), "the frame is not closed yet");

        // Close the frame now that the prefix has been checked.
        feed_profile(&mut encoder, &[], &mut out, EndDirective::End, &mut frame);

        // The prefix check above is deliberately weak - a frame that closes on the first flush
        // and starts another frame still yields a correct prefix. Compare the whole frame with
        // the reference: the flush must create one non-last block inside one frame, and every
        // later chunk must land in that same frame.
        let oracle = streamseq_oracle();
        let reference = oracle_frame(&oracle, 5, &data, 50_000, "flush", None);
        assert_eq!(
            reference,
            frame,
            "the frame with flush blocks diverged from the reference ({} vs {})",
            frame.len(),
            reference.len()
        );
    }

    /// Every directive profile the stream API offers, compared with the reference byte for byte.
    ///
    /// Size equality is not the assertion: the project has met equal-length frames with different
    /// bytes four times. Each row says which directive the caller issued after every chunk and,
    /// for the last group, what it does after `End` has closed the frame.
    #[test]
    fn stream_directive_profiles_match_the_reference() {
        let oracle = streamseq_oracle();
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
                    "{level:?} {mode} chunk {chunk}: the frame diverged ({} vs {})",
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
                "directive {after} after End diverged ({} vs {})",
                ours.len(),
                reference.len()
            );
        }
    }

    /// The return value is the reference's unflushed output, not the source the encoder holds.
    ///
    /// Five profiles cover the contract's corners: a short `Continue` whose input is entirely
    /// buffered, an empty `Continue`, `End` with and without output pressure, a flush after
    /// continues, and a `Continue` that has to consume a whole block out of a larger piece.
    /// `read` is deliberately not compared: this port takes the whole input slice while the
    /// reference stops at its internal buffer target, so only the return contract is asserted.
    #[test]
    fn stream_return_values_match_the_reference() {
        let oracle = streamreturn_oracle();
        let small = source(10_003);
        let big = source(300_000);
        let continues = "c:50000;c:50000;c:50000;c:50000;c:50000;c:50000;e:0";
        let flushes = "f:50000;f:50000;f:50000;f:50000;f:50000;f:50000;e:0";
        let profiles: [(&str, &[u8], usize, &str); 6] = [
            (
                "short continue, empty continue, end, new frame",
                &small,
                65_536,
                "c:10000;c:0;e:0;c:3;e:0",
            ),
            ("six 50k continues", &big, 65_536, continues),
            ("six 50k flushes", &big, 65_536, flushes),
            (
                "six 50k continues then a flush",
                &big,
                65_536,
                "c:50000;c:50000;c:50000;c:50000;c:50000;c:50000;f:0;e:0",
            ),
            ("continues under 7-byte output pressure", &big, 7, continues),
            (
                "whole-block continues",
                &big,
                65_536,
                "c:131072;c:131072;c:37856;e:0",
            ),
        ];

        for (name, data, outcap, script) in profiles {
            let reference = oracle_return_trace(&oracle, 1, data, outcap, script);
            let ours = our_return_trace(CompressionLevel::numeric(1), data, outcap, script);
            assert_eq!(
                reference.len(),
                ours.len(),
                "{name}: the call count diverged"
            );
            eprintln!(
                "stream returns: {name} (input {}, output {outcap})",
                data.len()
            );
            eprintln!("  step  dir  ref  ours  (ref in.pos / our read)");
            for (i, (r, o)) in reference.iter().zip(&ours).enumerate() {
                eprintln!(
                    "  {i:>3}  {}    {:>6}  {:>6}  ({:>6} / {:>6})",
                    r.dir, r.returned, o.returned, r.read, o.read
                );
                assert_eq!(
                    r.returned, o.returned,
                    "{name}: step {i} ({}) - the reference returned {}, we {}",
                    r.dir, r.returned, o.returned
                );
            }
        }
    }

    /// `Continue` after `End` while the tail is still buffered is refused, with that reason.
    #[test]
    fn continue_after_end_with_a_buffered_tail_is_refused() {
        let data = source(10_000);
        let mut encoder = CompressStream::new(CompressionLevel::Default);
        let mut out = [0u8; 1];

        let progress = encoder
            .compress_chunk(&data, &mut out, EndDirective::Continue)
            .expect("short continue");
        assert_eq!(progress.remaining, 0, "the buffered input must not yet");

        let progress = encoder
            .compress_chunk(&[], &mut out, EndDirective::End)
            .expect("end with one byte of output");
        assert_eq!(progress.written, 1);
        assert!(
            progress.remaining > 0,
            "the frame tail must remain in the buffer"
        );

        let error = encoder
            .compress_chunk(b"XYZ", &mut out, EndDirective::Continue)
            .expect_err("Continue with a non-empty tail must be rejected");
        let message = alloc::format!("{error}");
        assert!(
            message.contains(
                "Continue after End while the frame's tail is still buffered; call End or Flush until remaining == 0"
            ),
            "the message must name the rule: {}", message
        );

        // End may still drain the tail; the refused call must not have consumed the input.
        let mut drained = 0usize;
        loop {
            let progress = encoder
                .compress_chunk(&[], &mut out, EndDirective::End)
                .expect("end is still allowed");
            drained += progress.written;
            if progress.remaining == 0 {
                break;
            }
            assert!(drained < 1024, "the drain must finish");
        }
        assert!(drained > 0);
    }

    /// `Continue` after `End` once the tail is out starts a new frame, decodable by the reference.
    #[test]
    fn continue_after_a_complete_end_starts_a_new_frame() {
        let data = source(10_000);
        let mut encoder = CompressStream::new(CompressionLevel::Default);
        let mut out = alloc::vec![0u8; 65_536];
        let mut frame = Vec::new();

        let mut progress = encoder
            .compress_chunk(&data, &mut out, EndDirective::Continue)
            .expect("continue");
        frame.extend_from_slice(&out[..progress.written]);
        assert_eq!(progress.remaining, 0);
        loop {
            progress = encoder
                .compress_chunk(&[], &mut out, EndDirective::End)
                .expect("end");
            frame.extend_from_slice(&out[..progress.written]);
            if progress.remaining == 0 {
                break;
            }
        }

        // Closed frame: the same encoder now writes a second one.
        progress = encoder
            .compress_chunk(b"XYZ", &mut out, EndDirective::Continue)
            .expect("continue after a closed frame");
        frame.extend_from_slice(&out[..progress.written]);
        loop {
            progress = encoder
                .compress_chunk(&[], &mut out, EndDirective::End)
                .expect("end of the second frame");
            frame.extend_from_slice(&out[..progress.written]);
            if progress.remaining == 0 {
                break;
            }
        }

        let reference = crate::tests::reference::single_zstd();
        assert!(
            reference.is_file(),
            "reference zstd {} is needed to check two frames",
            reference.display()
        );
        let dir = std::env::temp_dir().join(alloc::format!(
            "ruzstd-two-frames-{}-{}",
            std::process::id(),
            PROFILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("directory for two frames");
        let file = dir.join("two.zst");
        std::fs::write(&file, &frame).expect("writing two frames");
        let output = Command::new(&reference)
            .arg("-d")
            .arg("-c")
            .arg(&file)
            .output()
            .expect("running reference zstd -d");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "zstd -d rejected the two frames: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut expected = data;
        expected.extend_from_slice(b"XYZ");
        assert_eq!(
            expected, output.stdout,
            "two consecutive frames must decode to the source plus XYZ"
        );
    }

    /// The documented loop terminates for every combination of small/large input and output.
    ///
    /// The frame is compared with the reference's own `streamseq` run for the same source. The
    /// call counter is a tripwire, not a timing assertion: a loop that stops making progress would
    /// otherwise hang the suite instead of failing it.
    #[test]
    fn the_documented_loop_terminates_for_all_buffer_sizes() {
        let oracle = streamseq_oracle();
        for data_len in [10_000usize, 300_000] {
            let data = source(data_len);
            let reference = oracle_frame(&oracle, 3, &data, data.len(), "continue", None);
            for out_size in [1usize, 65_536] {
                let mut encoder = CompressStream::new(CompressionLevel::numeric(3));
                let mut out = alloc::vec![0u8; out_size];
                let mut frame = Vec::new();
                let mut calls = 0usize;
                let mut progress = encoder
                    .compress_chunk(&data, &mut out, EndDirective::Continue)
                    .expect("one continue for the whole source");
                calls += 1;
                frame.extend_from_slice(&out[..progress.written]);
                while progress.written == out.len() {
                    progress = encoder
                        .compress_chunk(&[], &mut out, EndDirective::Continue)
                        .expect("draining continue");
                    calls += 1;
                    frame.extend_from_slice(&out[..progress.written]);
                    assert!(
                        calls < 100_000,
                        "continue did not finish within 100 000 calls"
                    );
                }
                loop {
                    progress = encoder
                        .compress_chunk(&[], &mut out, EndDirective::End)
                        .expect("end");
                    calls += 1;
                    frame.extend_from_slice(&out[..progress.written]);
                    if progress.remaining == 0 {
                        break;
                    }
                    assert!(calls < 100_000, "end did not finish within 100 000 calls");
                }
                assert!(
                    calls < 100_000,
                    "input {}, output {}: {} calls",
                    data_len,
                    out_size,
                    calls
                );
                assert_eq!(
                    reference,
                    frame,
                    "input {data_len}, output {out_size}: the frame diverged from the reference ({} vs {})",
                    frame.len(),
                    reference.len()
                );
            }
        }
    }

    /// Deterministic bytes with no exploitable repetition: a SplitMix64 stream, so neighbouring
    /// 128 KiB blocks share no matches and the encoder must store the block raw.
    fn incompressible(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut data = Vec::with_capacity(len);
        for _ in 0..len {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            data.push((z ^ (z >> 31)) as u8);
        }
        data
    }

    /// One full block of incompressible source through `out_size`-byte output slices, closed with
    /// `End`. Returns the frame, the first `Continue`'s progress, and the number of calls each
    /// directive took.
    fn one_incompressible_block(out_size: usize) -> (Vec<u8>, StreamProgress, usize, usize) {
        let data = incompressible(stream_in_size());
        let mut encoder = CompressStream::new(CompressionLevel::Default);
        let mut out = alloc::vec![0u8; out_size];
        let mut frame = Vec::new();

        let first = encoder
            .compress_chunk(&data, &mut out, EndDirective::Continue)
            .expect("continue of a full block");
        assert_eq!(first.read, data.len(), "the whole block must be accepted");
        frame.extend_from_slice(&out[..first.written]);

        let mut continues = 1usize;
        let mut progress = first;
        while progress.written == out.len() {
            progress = encoder
                .compress_chunk(&[], &mut out, EndDirective::Continue)
                .expect("draining continue");
            frame.extend_from_slice(&out[..progress.written]);
            continues += 1;
            assert!(
                continues < 1024,
                "continue did not finish within 1024 calls"
            );
        }

        let mut ends = 0usize;
        loop {
            let progress = encoder
                .compress_chunk(&[], &mut out, EndDirective::End)
                .expect("end");
            frame.extend_from_slice(&out[..progress.written]);
            ends += 1;
            if progress.remaining == 0 {
                break;
            }
            assert!(ends < 1024, "end did not finish within 1024 calls");
        }

        (frame, first, continues, ends)
    }

    /// The recommended buffer sizes are the reference's numbers, written as literals.
    #[test]
    fn stream_buffer_sizes_match_the_reference() {
        // `lib/zstd.h`: ZSTD_CStreamInSize() and ZSTD_CStreamOutSize(); measured against
        // libzstd.a 1.6.0 on this machine, not taken from the task text. InSize is one block;
        // OutSize is compressBound(131072) + 3 + 4 = 131584 + 7.
        assert_eq!(stream_in_size(), 131_072);
        assert_eq!(stream_out_size(), 131_591);
        // Item 2 of the task: compare the bound instead of bending OutSize to it. For a source at
        // or above one block the reference's formula is src + (src >> 8), so 131072 + 512.
        assert_eq!(compress_bound(stream_in_size()), 131_584);
    }

    /// A full incompressible block leaves in one `Continue` with one `stream_out_size()` slice of
    /// room, and the `End` epilogue fits in the same size.
    ///
    /// This is the measurement the recommendation rests on. If the block is left queued, or the
    /// epilogue needs a second slice, that is a defect in the streaming path - not a reason to
    /// raise the constant.
    #[test]
    fn one_incompressible_block_fits_in_one_stream_out_size_call() {
        let data = incompressible(stream_in_size());
        let (frame, first, continues, ends) = one_incompressible_block(stream_out_size());

        assert_eq!(continues, 1, "the full block must come out in one Continue");
        assert_eq!(ends, 1, "End must fit in one call");
        assert_eq!(first.remaining, 0, "after Continue the queue must be empty");
        assert!(
            first.written < stream_out_size(),
            "the slice is not full: the block was pushed out, not hidden behind a full slice"
        );

        // `CompressStream::new` writes a 6-byte frame header here: magic, frame header descriptor
        // and window descriptor (the content size is unknown on `Continue`). The block header
        // follows at 6: bit 0 is "last", bits 1-2 the block type (0 = raw/stored), bits 3-23 the
        // block size.
        let header = u32::from(frame[6]) | (u32::from(frame[7]) << 8) | (u32::from(frame[8]) << 16);
        assert_eq!(
            (header >> 1) & 3,
            0,
            "the input must go out as a raw block: otherwise this is not the worst case"
        );
        assert_eq!(
            header >> 3,
            stream_in_size() as u32,
            "there must be exactly one block and it must be full"
        );
        assert_eq!(
            first.written,
            6 + 3 + data.len(),
            "Continue must push out the frame header and the whole block"
        );
        assert_eq!(
            frame.len() - first.written,
            3 + 4,
            "End adds an empty last block and a 4-byte checksum"
        );

        eprintln!(
            "stream sizes: Continue wrote {} bytes, remaining {}; End wrote {} bytes; frame {} bytes",
            first.written,
            first.remaining,
            frame.len() - first.written,
            frame.len()
        );

        let mut decoded = Vec::new();
        let mut decoder =
            crate::decoding::StreamingDecoder::new(&frame[..]).expect("the header parses");
        decoder
            .read_to_end(&mut decoded)
            .expect("the frame must decode");
        assert_eq!(decoded, data, "the frame must decode back to the source");
    }

    /// Below `stream_out_size()` the same block leaves over several calls, and the frame is the
    /// same byte for byte - not merely the same length.
    #[test]
    fn a_slice_below_stream_out_size_gives_the_same_frame_byte_for_byte() {
        // `stream_out_size() - 1` would still swallow this frame in one `Continue`, because the
        // bound is conservative (the measured frame is 131 088 bytes). A 1 000-byte slice is the
        // size that actually exercises the multi-call path.
        let small = 1_000usize;
        let (full, full_first, full_continues, _) = one_incompressible_block(stream_out_size());
        let (split, split_first, split_continues, _) = one_incompressible_block(small);

        assert_eq!(
            full_continues, 1,
            "a large slice must take the block in one Continue"
        );
        assert_eq!(full_first.remaining, 0);
        assert!(
            split_continues > 1,
            "output {} must make the block come out over several calls, but it came out in {}",
            small,
            split_continues
        );
        assert_eq!(
            split_first.written, small,
            "the first Continue must fill the slice"
        );
        assert!(
            split_first.remaining > 0,
            "the un-pushed remainder of the block must be in the queue"
        );

        assert_eq!(
            full,
            split,
            "the frames must match byte for byte, not just in length ({} vs {})",
            full.len(),
            split.len()
        );

        let mut decoded = Vec::new();
        let mut decoder =
            crate::decoding::StreamingDecoder::new(&split[..]).expect("the header parses");
        decoder
            .read_to_end(&mut decoded)
            .expect("the frame must decode");
        assert_eq!(
            decoded,
            incompressible(stream_in_size()),
            "a small output must yield the same source"
        );
    }

    /// An empty input with zero output capacity returns at once instead of spinning.
    ///
    /// The call itself is synchronous, so a watchdog thread turns a hang into a test failure in
    /// five seconds rather than into a stuck suite.
    #[test]
    fn empty_input_and_zero_output_do_not_hang() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut encoder = CompressStream::new(CompressionLevel::Default);
            let mut out: [u8; 0] = [];
            let empty_continue = encoder.compress_chunk(&[], &mut out, EndDirective::Continue);
            sender
                .send(empty_continue.is_err())
                .expect("watcher channel");
        });
        match receiver.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(true) => {}
            Ok(false) => panic!("an empty output must be rejected"),
            Err(error) => panic!("empty input with zero output hung: {}", error),
        }
        worker.join().expect("watcher thread");

        // With one byte of room an empty Continue is a no-op that reports nothing owed, and an
        // empty End still finishes under a bounded number of calls.
        let mut encoder = CompressStream::new(CompressionLevel::Default);
        let mut out = [0u8; 1];
        for _ in 0..4 {
            let progress = encoder
                .compress_chunk(&[], &mut out, EndDirective::Continue)
                .expect("empty continue");
            assert_eq!(progress.read, 0);
            assert_eq!(progress.remaining, 0);
        }
        let mut calls = 0usize;
        loop {
            let progress = encoder
                .compress_chunk(&[], &mut out, EndDirective::End)
                .expect("empty end");
            calls += 1;
            if progress.remaining == 0 {
                break;
            }
            assert!(calls < 1024, "empty end did not finish within 1024 calls");
        }
    }

    fn pledge_oracle() -> PathBuf {
        reference_oracle("pledge", "RRL_PLEDGE", "scripts/reference/pledge.c")
    }

    /// Run `pledge.c` for one `(pledged, actual)` pair and return the frame it wrote and its
    /// one-line report. The report carries fhd, frame size and the exact error name.
    fn oracle_pledge(
        oracle: &Path,
        level: i32,
        mode: &str,
        pledged: Option<u64>,
        data: &[u8],
    ) -> (Vec<u8>, String) {
        let serial = PROFILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(alloc::format!(
            "ruzstd-pledge-{}-{}",
            std::process::id(),
            serial
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("pledge oracle working directory");
        let input = dir.join("input.bin");
        let output = dir.join("frame.zst");
        std::fs::write(&input, data).expect("pledge oracle input record");
        let pledged_text = match pledged {
            Some(size) => alloc::format!("{size}"),
            None => String::from("unknown"),
        };
        let result = Command::new(oracle)
            .arg(alloc::format!("{level}"))
            .arg(mode)
            .arg(&pledged_text)
            .arg(&input)
            .arg(&output)
            .output()
            .expect("pledge run");
        assert!(
            result.status.success(),
            "pledge {:?} finished with {:?}: {}",
            (mode, pledged, data.len()),
            result.status.code(),
            String::from_utf8_lossy(&result.stderr)
        );
        let text = String::from_utf8(result.stdout).expect("pledge output");
        let line = String::from(text.lines().next().unwrap_or("").trim());
        let frame = std::fs::read(&output).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        (frame, line)
    }

    fn pledged_payload(len: usize) -> Vec<u8> {
        // Text-like enough that the frame has a real block, identical on both sides.
        let mut data = Vec::with_capacity(len);
        let seed = b"pledged source size, a repeating line for a real match.\n";
        while data.len() < len {
            data.extend_from_slice(seed);
        }
        data.truncate(len);
        data
    }

    fn our_oneshot_pledged(
        level: CompressionLevel,
        pledged: u64,
        data: &[u8],
        mt: bool,
    ) -> Result<Vec<u8>, EncodingError> {
        let mut output = Vec::new();
        let mut compressor = FrameCompressor::with_source_size(level, pledged);
        compressor.set_mt_layout(mt);
        compressor.set_source(data);
        compressor.set_drain(&mut output);
        compressor.try_compress()?;
        Ok(output)
    }

    /// Drive one frame through the streaming API. `mode` is `end` (the whole input in one `End`)
    /// or `continue-end` (all input in `Continue`, then an empty `End`).
    fn feed_pledged_frame(
        encoder: &mut CompressStream,
        data: &[u8],
        mode: &str,
    ) -> Result<Vec<u8>, EncodingError> {
        let mut output = alloc::vec![0u8; data.len() * 6 + (1 << 20)];
        let mut frame = Vec::new();
        let mut feed = |encoder: &mut CompressStream, input: &[u8], end| {
            let mut progress = encoder.compress_chunk(input, &mut output, end)?;
            frame.extend_from_slice(&output[..progress.written]);
            if matches!(end, EndDirective::End) {
                while progress.remaining != 0 {
                    progress = encoder.compress_chunk(&[], &mut output, end)?;
                    frame.extend_from_slice(&output[..progress.written]);
                }
            } else {
                while progress.written == output.len() {
                    progress = encoder.compress_chunk(&[], &mut output, end)?;
                    frame.extend_from_slice(&output[..progress.written]);
                }
            }
            Ok::<(), EncodingError>(())
        };
        if mode == "end" {
            feed(encoder, data, EndDirective::End)?;
        } else {
            feed(encoder, data, EndDirective::Continue)?;
            feed(encoder, &[], EndDirective::End)?;
        }
        Ok(frame)
    }

    fn our_stream_pledged(
        level: CompressionLevel,
        pledged: Option<u64>,
        data: &[u8],
        mt: bool,
        mode: &str,
    ) -> Result<Vec<u8>, EncodingError> {
        let mut encoder = match pledged {
            Some(size) => CompressStream::with_pledged_size(level, size),
            None => CompressStream::new(level),
        };
        encoder.set_mt_layout(mt);
        feed_pledged_frame(&mut encoder, data, mode)
    }

    fn decode_fully(frame: &[u8]) -> Vec<u8> {
        let mut decoder =
            crate::decoding::StreamingDecoder::new(frame).expect("the frame must decode");
        let mut decoded = Vec::new();
        decoder
            .read_to_end(&mut decoded)
            .expect("the frame must decode");
        decoded
    }

    /// The defect this task is about: a pledge shorter than the source used to truncate it and
    /// still return `Ok`. The frame must decode to every byte, and it must be the reference's.
    #[test]
    fn a_pledge_never_silently_truncates_the_source() {
        let oracle = pledge_oracle();
        let level = CompressionLevel::numeric(3);
        for (pledged, actual) in [(90u64, 100usize), (0, 10), (100, 90), (0, 0)] {
            let data = pledged_payload(actual);
            for mt in [false, true] {
                let ours = our_oneshot_pledged(level, pledged, &data, mt).unwrap_or_else(|error| {
                    panic!("pledged={} actual={}: {}", pledged, actual, error)
                });
                assert_eq!(
                    data,
                    decode_fully(&ours),
                    "pledged={} actual={} mt={}: frame lost input",
                    pledged,
                    actual,
                    mt
                );
                let (reference, report) = oracle_pledge(&oracle, 3, "end", Some(pledged), &data);
                assert!(
                    report.ends_with("error none"),
                    "reference unexpectedly failed: {}",
                    report
                );
                assert_eq!(
                    reference, ours,
                    "pledged={} actual={} mt={}: frame differs from reference ({})",
                    pledged, actual, mt, report
                );
            }
        }
    }

    /// Byte-for-byte parity with `pledge.c` on a set of good and broken pledges, in both layouts.
    ///
    /// `end` is the one-shot shape and must always succeed, overriding the pledge. `continue-end`
    /// keeps the pledge and must answer exactly `Src size is incorrect` when it is broken - that
    /// error belongs to this shape alone.
    #[test]
    fn pledged_frames_match_the_reference_in_both_layouts() {
        let oracle = pledge_oracle();
        let level = CompressionLevel::numeric(3);
        let pairs = [
            (100u64, 90usize),
            (90, 100),
            (0, 0),
            (0, 10),
            (1000, 1000),
            (1000, 999),
            (1000, 1001),
            (100, 100),
        ];
        let mut compared = 0usize;
        for (pledged, actual) in pairs {
            let data = pledged_payload(actual);
            for mt in [false, true] {
                // One `End`: the reference overwrites the pledge, so every pair writes a frame.
                let ours = our_oneshot_pledged(level, pledged, &data, mt).unwrap_or_else(|error| {
                    panic!("end {}/{} mt={}: {}", pledged, actual, mt, error)
                });
                let (reference, report) = oracle_pledge(&oracle, 3, "end", Some(pledged), &data);
                assert!(
                    report.ends_with("error none"),
                    "a single End must override the pledge: {}",
                    report
                );
                assert_eq!(
                    reference, ours,
                    "end {}/{} mt={}: {}",
                    pledged, actual, mt, report
                );
                compared += 1;

                // The same one-shot through `CompressStream`, with the same pledge.
                let streamed = our_stream_pledged(level, Some(pledged), &data, mt, "end")
                    .unwrap_or_else(|error| panic!("stream end {}/{}: {}", pledged, actual, error));
                assert_eq!(
                    ours, streamed,
                    "CompressStream with a pledge must produce the same frame as one-shot, {}/{} mt={}",
                    pledged, actual, mt
                );

                // `Continue` then an empty `End`: the pledge is kept.
                let (reference, report) =
                    oracle_pledge(&oracle, 3, "continue-end", Some(pledged), &data);
                let ours = our_stream_pledged(level, Some(pledged), &data, mt, "continue-end");
                if report.ends_with("error none") {
                    let ours = ours.unwrap_or_else(|error| {
                        panic!("continue-end {}/{} mt={}: {}", pledged, actual, mt, error)
                    });
                    assert_eq!(
                        reference, ours,
                        "continue-end {}/{} mt={}: {}",
                        pledged, actual, mt, report
                    );
                    compared += 1;
                } else {
                    assert_eq!(
                        "Src size is incorrect",
                        report.rsplit("error ").next().expect("error field"),
                        "reference error text: {}",
                        report
                    );
                    match ours {
                        Err(EncodingError::SourceSize(message)) => {
                            assert_eq!("Src size is incorrect", message, "library error text")
                        }
                        other => panic!(
                            "continue-end {}/{} mt={} must fail, but returned {:?}",
                            pledged, actual, mt, other
                        ),
                    }
                }
            }
        }
        assert!(
            compared >= 12,
            "too few comparisons with reference for the pledge: {}",
            compared
        );
    }

    /// `pledged = 0` is a real size, not "unknown": an empty frame with a content-size-zero
    /// header. `ZSTD_CONTENTSIZE_UNKNOWN` stays a frame without a size field.
    #[test]
    fn pledged_zero_and_unknown_are_different_frames() {
        let oracle = pledge_oracle();
        let level = CompressionLevel::numeric(3);
        let data = pledged_payload(1000);

        let empty = our_oneshot_pledged(level, 0, &[], false).expect("empty frame with pledge 0");
        let (reference, report) = oracle_pledge(&oracle, 3, "end", Some(0), &[]);
        assert!(report.ends_with("error none"), "{}", report);
        assert_eq!(reference, empty, "empty frame with pledge 0: {}", report);
        assert_eq!(0, decode_fully(&empty).len());
        assert_eq!(
            0x24, empty[4],
            "pledge 0 must give a single-segment content-size-zero header"
        );

        // Unknown is not zero: with `Continue` the header has no content size at all.
        let unknown = our_stream_pledged(level, None, &data, false, "continue-end")
            .expect("stream without pledge");
        let (reference, report) = oracle_pledge(&oracle, 3, "continue-end", None, &data);
        assert!(report.ends_with("error none"), "{}", report);
        assert_eq!(reference, unknown, "unknown size: {}", report);
        assert_ne!(
            empty[4], unknown[4],
            "pledge 0 and unknown size must differ in the header"
        );
        assert_eq!(data, decode_fully(&unknown));

        // The default one-shot constructor is the other unknown path: it must not silently turn
        // "unknown" into a content-size-zero frame either.
        let mut default_frame = Vec::new();
        let mut compressor = FrameCompressor::new(level);
        compressor.set_source(&[][..]);
        compressor.set_drain(&mut default_frame);
        compressor
            .try_compress()
            .expect("empty frame without pledge");
        assert_eq!(
            0,
            default_frame[4] & 0x20,
            "unknown size must not pretend to be zero"
        );
        assert_ne!(empty, default_frame, "0 and unknown are different frames");
    }

    /// `End` clears the session's pledge: the next frame must not inherit it.
    #[test]
    fn a_pledge_lives_for_one_frame_only() {
        let level = CompressionLevel::numeric(3);
        let first = pledged_payload(100);
        let second = pledged_payload(37);

        let mut encoder = CompressStream::with_pledged_size(level, first.len() as u64);
        let first_frame =
            feed_pledged_frame(&mut encoder, &first, "continue-end").expect("first frame");
        assert_ne!(
            0,
            first_frame[4] & 0x20,
            "first frame must declare its size"
        );

        let second_frame =
            feed_pledged_frame(&mut encoder, &second, "continue-end").expect("second frame");
        // The first frame resolved the parameter row for 100 bytes; the reference keeps the
        // requested parameters across a session reset, so the comparison uses the same row and
        // changes only the pledge. The frame header must not inherit the 100.
        let parameters = *encoder.parameters();
        let mut fresh = CompressStream::with_parameters(parameters, None);
        let fresh_frame =
            feed_pledged_frame(&mut fresh, &second, "continue-end").expect("fresh frame");
        assert_eq!(
            fresh_frame, second_frame,
            "pledge of the first frame leaked into the second"
        );
        assert_eq!(
            0,
            second_frame[4] & 0x20,
            "second frame must not declare a size"
        );
    }
}
