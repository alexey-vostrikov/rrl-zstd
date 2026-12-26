//! The frame's content checksum is verifiable in every build of the library.
//!
//! The checksum is the format's integrity check: the last four bytes of a frame are XXH64 of the
//! decoded content, low 32 bits, and the header says whether they are there. A caller verifies a
//! frame by comparing that stored value with the one the decoder computed while producing the
//! bytes. Both sides of that comparison are library API, so the check must exist even in a build
//! that has no optional features at all.
//!
//! These tests used to be impossible to compile without the `hash` feature: `FrameDecoder`'s
//! calculated checksum was gated on it, and the encoder that writes a checked frame was gated
//! with the whole module. Run them in that configuration with:
//!
//! ```sh
//! cargo test -p ruzstd --no-default-features --features std --test checksum_integrity
//! ```

use ruzstd::decoding::FrameDecoder;
use ruzstd::encoding::{compress_to_vec, CompressionLevel};

/// Decode `frame` and verify its content checksum the way a caller does.
///
/// The decoder exposes the stored and the computed values rather than failing itself, because the
/// caller owns the decision of which frame boundaries to check. This is that decision, and the
/// error text is the condition the CLI turns into `checksum mismatch`.
fn decode_verified(frame: &[u8], content_len: usize) -> Result<Vec<u8>, String> {
    let mut decoder = FrameDecoder::new();
    // `decode_all_to_vec` decodes into the spare capacity, so the caller's known content size is
    // what the buffer must reserve.
    let mut decoded = Vec::with_capacity(content_len);
    decoder
        .decode_all_to_vec(frame, &mut decoded)
        .map_err(|error| format!("decode failed: {error}"))?;

    let stored = decoder
        .get_checksum_from_data()
        .ok_or_else(|| String::from("the frame carries no checksum"))?;
    let calculated = decoder
        .get_calculated_checksum()
        .ok_or_else(|| String::from("the decoder computed no checksum"))?;

    if stored != calculated {
        return Err(format!(
            "checksum mismatch: the frame stores {stored:#010x} and the data is {calculated:#010x}"
        ));
    }
    Ok(decoded)
}

/// The bytes the encoder writes by default include a checksum, and a frame the encoder produced
/// verifies against the decoder's own pass over the content.
#[test]
fn a_checked_frame_verifies() {
    let data: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
    let frame = compress_to_vec(&data[..], CompressionLevel::Uncompressed);

    let decoded = decode_verified(&frame, data.len()).expect("an intact checked frame must verify");
    assert_eq!(data, decoded);
}

/// A single flipped bit in the stored checksum must be reported as a mismatch, while the payload
/// still decodes: the four bytes are the frame's integrity check, not part of the content.
#[test]
fn a_corrupted_checksum_is_rejected() {
    let data: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
    let mut frame = compress_to_vec(&data[..], CompressionLevel::Uncompressed);

    let checksum_start = frame.len() - 4;
    frame[checksum_start] ^= 0xFF;

    let error =
        decode_verified(&frame, data.len()).expect_err("a corrupted checksum must not verify");
    assert!(
        error.contains("checksum mismatch"),
        "the error must name the mismatch, got: {}",
        error
    );
}

/// Direct tests of the `no_std` IO surface.
///
/// `ruzstd::io_nostd` exists only without the `std` feature (with `std`, `ruzstd::io_std` is the
/// IO module and the traits re-exported from `std`). These tests pin the observable behaviour of
/// the hand-written traits, error formatting and wrappers that the decoder and encoder rely on
/// under `--no-default-features`.
#[cfg(not(feature = "std"))]
mod io_nostd_tests {
    use ruzstd::io_nostd::{Error, ErrorKind, Read, Write};

    /// A reader driven by a fixed script of steps: a byte slice yields `Ok(len)`, an error kind
    /// yields `Err` with that kind, and running out of steps yields `Ok(0)` (EOF).
    struct ScriptedReader {
        steps: std::collections::VecDeque<Result<&'static [u8], ErrorKind>>,
        calls: usize,
        buf_lens: Vec<usize>,
    }

    impl ScriptedReader {
        fn new(steps: Vec<Result<&'static [u8], ErrorKind>>) -> Self {
            Self {
                steps: steps.into(),
                calls: 0,
                buf_lens: Vec::new(),
            }
        }
    }

    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
            self.calls += 1;
            self.buf_lens.push(buf.len());
            match self.steps.pop_front() {
                None => Ok(0),
                Some(Err(kind)) => Err(Error::from(kind)),
                Some(Ok(data)) => {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    Ok(n)
                }
            }
        }
    }

    /// A reader that fills the whole buffer it is handed, `chunks` times, and records each
    /// buffer length so the caller can pin the scratch buffer size used by `read_to_end`.
    struct FillReader {
        chunks: usize,
        buf_lens: Vec<usize>,
    }

    impl Read for FillReader {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
            self.buf_lens.push(buf.len());
            if self.chunks == 0 {
                return Ok(0);
            }
            self.chunks -= 1;
            for (i, byte) in buf.iter_mut().enumerate() {
                *byte = (i % 251) as u8;
            }
            Ok(buf.len())
        }
    }

    /// A writer driven by a script: `Ok(n)` consumes up to `n` bytes from the caller's slice,
    /// `Err(kind)` fails, and running out of steps returns `Ok(0)` (a writer that accepts nothing).
    struct ScriptedWriter {
        steps: std::collections::VecDeque<Result<usize, ErrorKind>>,
        written: Vec<u8>,
        calls: usize,
    }

    impl ScriptedWriter {
        fn new(steps: Vec<Result<usize, ErrorKind>>) -> Self {
            Self {
                steps: steps.into(),
                written: Vec::new(),
                calls: 0,
            }
        }
    }

    impl Write for ScriptedWriter {
        fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
            self.calls += 1;
            match self.steps.pop_front() {
                None => Ok(0),
                Some(Err(kind)) => Err(Error::from(kind)),
                Some(Ok(n)) => {
                    let n = n.min(buf.len());
                    self.written.extend_from_slice(&buf[..n]);
                    Ok(n)
                }
            }
        }

        fn flush(&mut self) -> Result<(), Error> {
            Ok(())
        }
    }

    /// A writer whose flush is observable: it counts calls (and can fail on demand).
    struct CountingWriter {
        writes: usize,
        flushes: usize,
        flush_fails: bool,
    }

    impl Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
            self.writes += 1;
            Ok(buf.len())
        }

        fn flush(&mut self) -> Result<(), Error> {
            self.flushes += 1;
            if self.flush_fails {
                Err(Error::from(ErrorKind::Other))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn error_kind_display_is_golden() {
        assert_eq!(
            format!("{}", ErrorKind::Interrupted),
            "operation interrupted"
        );
        assert_eq!(
            format!("{}", ErrorKind::UnexpectedEof),
            "unexpected end of file"
        );
        assert_eq!(
            format!("{}", ErrorKind::WouldBlock),
            "operation would block"
        );
        assert_eq!(format!("{}", ErrorKind::Other), "other error");
        assert_eq!(format!("{}", ErrorKind::WriteAllEof), "write_all hit EOF");
    }

    #[test]
    fn error_display_and_debug_are_golden() {
        let plain = Error::from(ErrorKind::UnexpectedEof);
        assert_eq!(format!("{}", plain), "unexpected end of file");

        let wrapped = Error::new(ErrorKind::Other, Box::new("boom"));
        // Display writes the kind text and then the inner error with no separator.
        assert_eq!(format!("{}", wrapped), "other errorboom");

        assert_eq!(
            format!("{:?}", Error::from(ErrorKind::UnexpectedEof)),
            "Error { kind: UnexpectedEof }"
        );
        assert_eq!(
            format!("{:?}", wrapped),
            "Error { kind: Other, err: \"boom\" }"
        );
    }

    #[test]
    fn error_accessors_distinguish_nested_errors() {
        assert!(Error::from(ErrorKind::Interrupted).is_interrupted());
        assert!(Error::new(ErrorKind::Interrupted, Box::new("x")).is_interrupted());
        for kind in [
            ErrorKind::UnexpectedEof,
            ErrorKind::WouldBlock,
            ErrorKind::Other,
            ErrorKind::WriteAllEof,
        ] {
            let err = Error::from(kind);
            assert!(!err.is_interrupted(), "{:?} must not be interrupted", kind);
            assert_eq!(err.kind(), kind);
        }

        let plain = Error::from(ErrorKind::Other);
        assert!(plain.get_ref().is_none());
        assert!(plain.into_inner().is_none());

        let wrapped = Error::new(ErrorKind::WouldBlock, Box::new("inner detail"));
        let by_ref = wrapped.get_ref().expect("a new() error has an inner value");
        assert_eq!(format!("{by_ref}"), "inner detail");
        let owned = wrapped
            .into_inner()
            .expect("into_inner returns the boxed error");
        assert_eq!(format!("{owned}"), "inner detail");
    }

    #[test]
    fn read_exact_retries_on_interrupted_and_propagates_other_errors() {
        let mut reader = ScriptedReader::new(vec![
            Err(ErrorKind::Interrupted),
            Ok(b"ab"),
            Err(ErrorKind::Interrupted),
            Ok(b"cd"),
        ]);
        let mut buf = [0u8; 4];
        reader
            .read_exact(&mut buf)
            .expect("interrupted reads must retry");
        assert_eq!(&buf, b"abcd");
        assert_eq!(reader.calls, 4);

        let mut reader = ScriptedReader::new(vec![Err(ErrorKind::Other), Ok(b"xx")]);
        let mut buf = [0u8; 2];
        let err = reader
            .read_exact(&mut buf)
            .expect_err("a non-interrupted error must be returned");
        assert_eq!(err.kind(), ErrorKind::Other);

        let mut reader = ScriptedReader::new(vec![Ok(b"ab")]);
        let mut buf = [0u8; 4];
        let err = reader
            .read_exact(&mut buf)
            .expect_err("a short read must end in UnexpectedEof");
        assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
        assert_eq!(&buf[..2], b"ab");
    }

    #[test]
    fn read_to_end_uses_a_16384_byte_scratch_buffer_and_appends_all_chunks() {
        let mut reader = FillReader {
            chunks: 2,
            buf_lens: Vec::new(),
        };
        let mut output = Vec::new();
        reader
            .read_to_end(&mut output)
            .expect("read_to_end succeeds");
        assert_eq!(
            reader.buf_lens,
            vec![16384, 16384, 16384],
            "the scratch buffer must stay 1024 * 16 bytes"
        );
        assert_eq!(output.len(), 2 * 16384);
        assert_eq!(output[0], 0);
        assert_eq!(output[16384], 0, "the second chunk must be appended");
        assert_eq!(output[..16384], output[16384..]);
    }

    #[test]
    fn read_to_end_handles_partial_reads_and_propagates_errors() {
        let mut reader = ScriptedReader::new(vec![Ok(b"abc"), Ok(b"de"), Ok(b"")]);
        let mut output = vec![b'!'];
        reader
            .read_to_end(&mut output)
            .expect("read_to_end succeeds");
        assert_eq!(output, b"!abcde");
        assert_eq!(reader.calls, 3);

        let mut reader = ScriptedReader::new(vec![Ok(b"ab"), Err(ErrorKind::Other)]);
        let mut output = Vec::new();
        let err = reader
            .read_to_end(&mut output)
            .expect_err("read errors must propagate");
        assert_eq!(err.kind(), ErrorKind::Other);
        assert_eq!(output, b"ab");
    }

    #[test]
    fn take_limit_and_set_limit_bound_and_update_reads() {
        let mut limited = (&b"abcdefgh"[..]).take(5);
        assert_eq!(limited.limit(), 5);
        assert_eq!(limited.get_ref().len(), 8);

        let mut first = [0u8; 2];
        assert_eq!(limited.read(&mut first).unwrap(), 2);
        assert_eq!(&first, b"ab");
        assert_eq!(limited.limit(), 3);

        let mut second = [0u8; 2];
        assert_eq!(limited.read(&mut second).unwrap(), 2);
        assert_eq!(&second, b"cd");
        assert_eq!(limited.limit(), 1);

        let mut third = [0u8; 2];
        assert_eq!(limited.read(&mut third).unwrap(), 1);
        assert_eq!(third, [b'e', 0]);
        assert_eq!(limited.limit(), 0);

        let mut at_limit = [0u8; 2];
        assert_eq!(limited.read(&mut at_limit).unwrap(), 0);
        assert_eq!(limited.limit(), 0);

        let mut reset = (&b"abcdefgh"[..]).take(3);
        reset.set_limit(5);
        assert_eq!(reset.limit(), 5);
        let mut buf = [0u8; 8];
        assert_eq!(reset.read(&mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], b"abcde");
        assert_eq!(reset.limit(), 0);

        reset.set_limit(0);
        assert_eq!(reset.limit(), 0);
        assert_eq!(reset.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn take_read_returns_zero_when_the_inner_reader_is_empty() {
        let mut empty = (&b""[..]).take(5);
        let mut buf = [0u8; 4];
        assert_eq!(empty.read(&mut buf).unwrap(), 0);
        assert_eq!(empty.limit(), 5);
    }

    #[test]
    fn write_all_retries_interrupted_and_reports_other_errors_and_eof() {
        let mut writer = ScriptedWriter::new(vec![
            Err(ErrorKind::Interrupted),
            Ok(2),
            Err(ErrorKind::Interrupted),
            Ok(2),
        ]);
        writer
            .write_all(b"abcd")
            .expect("interrupted writes must retry");
        assert_eq!(writer.written, b"abcd");
        assert_eq!(writer.calls, 4);

        let mut writer = ScriptedWriter::new(vec![Err(ErrorKind::Other)]);
        let err = writer
            .write_all(b"ab")
            .expect_err("a non-interrupted error must be returned");
        assert_eq!(err.kind(), ErrorKind::Other);

        let mut writer = ScriptedWriter::new(vec![Ok(0)]);
        let err = writer
            .write_all(b"ab")
            .expect_err("a writer accepting nothing hits EOF");
        assert_eq!(err.kind(), ErrorKind::WriteAllEof);
    }

    /// Force dispatch through the blanket `impl<T: Write> Write for &mut T` rather than
    /// auto-dereferencing to the concrete writer's own impl.
    fn write_through<W: Write>(writer: &mut W, buf: &[u8]) -> Result<usize, Error> {
        writer.write(buf)
    }

    fn flush_through<W: Write>(writer: &mut W) -> Result<(), Error> {
        writer.flush()
    }

    #[test]
    fn write_and_flush_through_mut_reference_delegate_to_inner() {
        let mut inner = CountingWriter {
            writes: 0,
            flushes: 0,
            flush_fails: false,
        };
        {
            let mut writer = &mut inner;
            assert_eq!(write_through(&mut writer, b"abc").unwrap(), 3);
            flush_through(&mut writer).expect("inner flush succeeds");
        }
        assert_eq!(inner.writes, 1);
        assert_eq!(inner.flushes, 1);

        let mut inner = CountingWriter {
            writes: 0,
            flushes: 0,
            flush_fails: true,
        };
        {
            let mut writer = &mut inner;
            let err = flush_through(&mut writer).expect_err("inner flush failure must propagate");
            assert_eq!(err.kind(), ErrorKind::Other);
        }
        assert_eq!(inner.flushes, 1);
    }

    #[test]
    fn mutable_byte_slice_write_fills_the_prefix_and_advances() {
        let mut storage = [0u8; 4];
        {
            let mut dest: &mut [u8] = &mut storage;
            assert_eq!(dest.write(b"abc").unwrap(), 3);
            assert_eq!(dest.len(), 1);
            assert_eq!(dest.write(b"xyz").unwrap(), 1);
            assert_eq!(dest.len(), 0);
            assert_eq!(dest.write(b"q").unwrap(), 0);
            dest.flush().expect("slice flush is a no-op");
        }
        assert_eq!(&storage, b"abcx");
    }
}
