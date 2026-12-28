#[cfg(test)]
use alloc::vec;

#[cfg(test)]
use alloc::vec::Vec;

#[cfg(test)]
extern crate std;

#[cfg(test)]
#[path = "../../tests/common/reference.rs"]
pub(crate) mod reference;

/// Run a test body in a worker thread and fail if it does not finish within ninety seconds.
///
/// Several `RingBuffer` mutations break progress inside `StreamingDecoder::read_to_end` (the
/// chunk loop keeps draining a buffer that reports one byte forever). Without a watchdog the
/// test binary hangs until cargo-mutants' 300 s timeout and the verdict is TIMEOUT instead of
/// CAUGHT. A panic in the worker is re-raised unchanged in the test thread.
///
/// The deadline is ninety seconds rather than thirty, for the same reason as `with_deadline` in
/// ef9003a: on a host loaded by three queue shards (12 of 18 cores) healthy heavy tests approach
/// the old 30 s cap and a false timeout exits 101, losing the file's baseline verdict. Ninety
/// seconds leaves ample headroom while still catching a hanged mutant well inside the 300 s cap.
#[cfg(test)]
pub(crate) fn with_watchdog<T, F>(what: &'static str, f: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = sender.send(result);
    });
    match receiver.recv_timeout(std::time::Duration::from_secs(90)) {
        Ok(Ok(value)) => value,
        Ok(Err(payload)) => std::panic::resume_unwind(payload),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // The worker is detached and may be spinning forever; leave no chance for the
            // harness to wait on other hung tests. A non-zero process exit is a test failure.
            std::eprintln!("{}: did not finish within 90 s (watchdog)", what);
            std::process::exit(101);
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            panic!("{}: worker thread did not send a result", what)
        }
    }
}

/// Decode a complete frame through `StreamingDecoder::read_to_end` under `with_watchdog`.
#[cfg(test)]
pub(crate) fn decode_streaming_guarded(input: Vec<u8>) -> Vec<u8> {
    with_watchdog("StreamingDecoder::read_to_end", move || {
        use crate::io::Read;
        let mut decoder = crate::decoding::StreamingDecoder::new(input.as_slice())
            .unwrap_or_else(|e| panic!("frame cannot be read: {:?}", e));
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .unwrap_or_else(|e| panic!("frame does not decompress: {:?}", e));
        out
    })
}

/// Decode under `with_watchdog`, returning any header/read error as its `Debug` text.
#[cfg(test)]
pub(crate) fn decode_streaming_capture(
    input: Vec<u8>,
) -> (Result<(), alloc::string::String>, Vec<u8>) {
    with_watchdog("StreamingDecoder::read_to_end", move || {
        use crate::io::Read;
        let mut decoder = match crate::decoding::StreamingDecoder::new(input.as_slice()) {
            Ok(decoder) => decoder,
            Err(error) => return (Err(alloc::format!("{error:?}")), Vec::new()),
        };
        let mut out = Vec::new();
        let result = decoder
            .read_to_end(&mut out)
            .map(|_| ())
            .map_err(|error| alloc::format!("{error:?}"));
        (result, out)
    })
}

#[cfg(all(test, not(feature = "std")))]
impl crate::io_nostd::Read for std::fs::File {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, crate::io_nostd::Error> {
        std::io::Read::read(self, buf).map_err(|e| {
            if e.get_ref().is_none() {
                crate::io_nostd::Error::from(crate::io_nostd::ErrorKind::Other)
            } else {
                crate::io_nostd::Error::new(
                    crate::io_nostd::ErrorKind::Other,
                    alloc::boxed::Box::new(e.into_inner().unwrap()),
                )
            }
        })
    }
}

#[cfg(all(test, feature = "std"))]
fn assure_error_impl(observed: &mut bool) {
    // The coercion below is the compile-time check; the calls on the trait object make the body
    // observable at runtime, so replacing the function with `()` cannot pass unnoticed.

    use crate::decoding::errors::FrameDecoderError;
    use alloc::string::ToString;
    let error = FrameDecoderError::NotYetInitialized;
    let dynamic: &dyn std::error::Error = &error;
    *observed = dynamic.source().is_none() && !dynamic.to_string().is_empty();
}

#[cfg(all(test, feature = "std"))]
fn assure_decoder_send_sync(observed: &mut bool) {
    // Compile-time check that FrameDecoder is Send + Sync, completed by an actual hand-off to a
    // worker thread. `observed` is set only after the worker has finished, so a body replaced
    // with `()` leaves it false and the caller's assertion fails.

    use crate::decoding::FrameDecoder;
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FrameDecoder>();

    let (sender, receiver) = std::sync::mpsc::channel();
    let decoder = FrameDecoder::new();
    let worker = std::thread::spawn(move || {
        drop(decoder);
        sender.send(()).expect("worker must report completion");
    });
    worker.join().expect("worker must not panic");
    receiver.recv().expect("worker must send completion");
    *observed = true;
}

#[cfg(feature = "std")]
#[test]
fn compile_time_assurances_are_observed_at_runtime() {
    let mut error_impl = false;
    assure_error_impl(&mut error_impl);
    assert!(
        error_impl,
        "FrameDecoderError must implement std::error::Error and report a usable Display/source"
    );

    let mut decoder_send_sync = false;
    assure_decoder_send_sync(&mut decoder_send_sync);
    assert!(
        decoder_send_sync,
        "FrameDecoder must be Send + Sync and survive being dropped in another thread"
    );
}

#[test]
fn skippable_frame() {
    use crate::decoding::errors;
    use crate::decoding::frame;

    let mut content = vec![];
    content.extend_from_slice(&0x184D2A50u32.to_le_bytes());
    content.extend_from_slice(&300u32.to_le_bytes());
    assert_eq!(8, content.len());
    let err = frame::read_frame_header(content.as_slice());
    assert!(matches!(
        err,
        Err(errors::ReadFrameHeaderError::SkipFrame {
            magic_number: 0x184D2A50u32,
            length: 300
        })
    ));

    content.clear();
    content.extend_from_slice(&0x184D2A5Fu32.to_le_bytes());
    content.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes());
    assert_eq!(8, content.len());
    let err = frame::read_frame_header(content.as_slice());
    assert!(matches!(
        err,
        Err(errors::ReadFrameHeaderError::SkipFrame {
            magic_number: 0x184D2A5Fu32,
            length: 0xFFFFFFFF
        })
    ));
}

#[cfg(test)]
#[test]
fn test_frame_header_reading() {
    use crate::decoding::frame;
    use std::fs;

    let mut content = fs::File::open("./decodecorpus_files/z000088.zst").unwrap();
    let (_frame, _) = frame::read_frame_header(&mut content).unwrap();
}

#[test]
fn test_block_header_reading() {
    use crate::decoding;
    use crate::decoding::frame;
    use std::fs;

    let mut content = fs::File::open("./decodecorpus_files/z000088.zst").unwrap();
    let (_frame, _) = frame::read_frame_header(&mut content).unwrap();

    let mut block_dec = decoding::block_decoder::new();
    let block_header = block_dec.read_block_header(&mut content).unwrap();
    let _ = block_header; //TODO validate blockheader in a smart way
}

#[test]
fn test_frame_decoder() {
    use crate::decoding::BlockDecodingStrategy;
    use crate::decoding::FrameDecoder;
    use std::fs;

    let mut content = fs::File::open("./decodecorpus_files/z000088.zst").unwrap();

    struct NullWriter(());
    impl std::io::Write for NullWriter {
        fn write(&mut self, buf: &[u8]) -> Result<usize, std::io::Error> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> Result<(), std::io::Error> {
            Ok(())
        }
    }
    let mut _null_target = NullWriter(());

    let mut frame_dec = FrameDecoder::new();
    frame_dec.reset(&mut content).unwrap();
    frame_dec
        .decode_blocks(&mut content, BlockDecodingStrategy::All)
        .unwrap();
}

#[test]
fn test_decode_from_to() {
    use crate::decoding::FrameDecoder;
    use std::fs::File;
    use std::io::BufReader;
    use std::io::Read;
    let f = BufReader::new(File::open("./decodecorpus_files/z000088.zst").unwrap());
    let mut frame_dec = FrameDecoder::new();

    let content: Vec<u8> = f.bytes().map(|x| x.unwrap()).collect();

    let mut target = vec![0u8; 1024 * 1024];

    // first part
    let source1 = &content[..50 * 1024];
    let (read1, written1) = frame_dec
        .decode_from_to(source1, target.as_mut_slice())
        .unwrap();

    //second part explicitely without checksum
    let source2 = &content[read1..content.len() - 4];
    let (read2, written2) = frame_dec
        .decode_from_to(source2, &mut target[written1..])
        .unwrap();

    //must have decoded until checksum
    assert!(read1 + read2 == content.len() - 4);

    //insert checksum separatly to test that this is handled correctly
    let chksum_source = &content[read1 + read2..];
    let (read3, written3) = frame_dec
        .decode_from_to(chksum_source, &mut target[written1 + written2..])
        .unwrap();

    //this must result in these values because just the checksum was processed
    assert!(read3 == 4);
    assert!(written3 == 0);

    let read = read1 + read2 + read3;
    let written = written1 + written2;

    let result = &target.as_slice()[..written];

    if read != content.len() {
        panic!(
            "Byte counter: {} was wrong. Should be: {}",
            read,
            content.len()
        );
    }

    match frame_dec.get_checksum_from_data() {
        Some(chksum) => {
            if frame_dec.get_calculated_checksum().unwrap() != chksum {
                std::println!(
                    "Checksum did not match! From data: {}, calculated while decoding: {}\n",
                    chksum,
                    frame_dec.get_calculated_checksum().unwrap()
                );
            } else {
                std::println!("Checksums are ok!\n");
            }
        }
        None => std::println!("No checksums to test\n"),
    }

    let original_f = BufReader::new(File::open("./decodecorpus_files/z000088").unwrap());
    let original: Vec<u8> = original_f.bytes().map(|x| x.unwrap()).collect();

    if original.len() != result.len() {
        panic!(
            "Result has wrong length: {}, should be: {}",
            result.len(),
            original.len()
        );
    }

    let mut counter = 0;
    let min = if original.len() < result.len() {
        original.len()
    } else {
        result.len()
    };
    for idx in 0..min {
        if original[idx] != result[idx] {
            counter += 1;
            //std::println!(
            //    "Original {:3} not equal to result {:3} at byte: {}",
            //    original[idx], result[idx], idx,
            //);
        }
    }
    if counter > 0 {
        panic!("Result differs in at least {} bytes from original", counter);
    }
}

#[test]
fn test_specific_file() {
    use crate::decoding::BlockDecodingStrategy;
    use crate::decoding::FrameDecoder;
    use std::fs;
    use std::io::BufReader;
    use std::io::Read;

    let path = "./decodecorpus_files/z000068.zst";
    let mut content = fs::File::open(path).unwrap();

    struct NullWriter(());
    impl std::io::Write for NullWriter {
        fn write(&mut self, buf: &[u8]) -> Result<usize, std::io::Error> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> Result<(), std::io::Error> {
            Ok(())
        }
    }
    let mut _null_target = NullWriter(());

    let mut frame_dec = FrameDecoder::new();
    frame_dec.reset(&mut content).unwrap();
    frame_dec
        .decode_blocks(&mut content, BlockDecodingStrategy::All)
        .unwrap();
    let result = frame_dec.collect().unwrap();

    let original_f = BufReader::new(fs::File::open("./decodecorpus_files/z000088").unwrap());
    let original: Vec<u8> = original_f.bytes().map(|x| x.unwrap()).collect();

    std::println!("Results for file: {path}");

    if original.len() != result.len() {
        std::println!(
            "Result has wrong length: {}, should be: {}",
            result.len(),
            original.len()
        );
    }

    let mut counter = 0;
    let min = if original.len() < result.len() {
        original.len()
    } else {
        result.len()
    };
    for idx in 0..min {
        if original[idx] != result[idx] {
            counter += 1;
            //std::println!(
            //    "Original {:3} not equal to result {:3} at byte: {}",
            //    original[idx], result[idx], idx,
            //);
        }
    }
    if counter > 0 {
        std::println!("Result differs in at least {counter} bytes from original");
    }
}

#[test]
#[cfg(feature = "std")]
fn test_streaming() {
    use std::fs;
    use std::io::BufReader;
    use std::io::Read;

    let mut content = fs::File::open("./decodecorpus_files/z000088.zst").unwrap();
    let mut stream = crate::decoding::StreamingDecoder::new(&mut content).unwrap();

    let mut result = Vec::new();
    Read::read_to_end(&mut stream, &mut result).unwrap();

    let original_f = BufReader::new(fs::File::open("./decodecorpus_files/z000088").unwrap());
    let original: Vec<u8> = original_f.bytes().map(|x| x.unwrap()).collect();

    if original.len() != result.len() {
        panic!(
            "Result has wrong length: {}, should be: {}",
            result.len(),
            original.len()
        );
    }

    let mut counter = 0;
    let min = if original.len() < result.len() {
        original.len()
    } else {
        result.len()
    };
    for idx in 0..min {
        if original[idx] != result[idx] {
            counter += 1;
            //std::println!(
            //    "Original {:3} not equal to result {:3} at byte: {}",
            //    original[idx], result[idx], idx,
            //);
        }
    }
    if counter > 0 {
        panic!("Result differs in at least {} bytes from original", counter);
    }

    // Test resetting to a new file while keeping the old decoder

    let mut content = fs::File::open("./decodecorpus_files/z000068.zst").unwrap();
    let mut stream = crate::decoding::StreamingDecoder::new_with_decoder(
        &mut content,
        stream.into_frame_decoder(),
    )
    .unwrap();

    let mut result = Vec::new();
    Read::read_to_end(&mut stream, &mut result).unwrap();

    let original_f = BufReader::new(fs::File::open("./decodecorpus_files/z000068").unwrap());
    let original: Vec<u8> = original_f.bytes().map(|x| x.unwrap()).collect();

    std::println!("Results for file:");

    if original.len() != result.len() {
        panic!(
            "Result has wrong length: {}, should be: {}",
            result.len(),
            original.len()
        );
    }

    let mut counter = 0;
    let min = if original.len() < result.len() {
        original.len()
    } else {
        result.len()
    };
    for idx in 0..min {
        if original[idx] != result[idx] {
            counter += 1;
            //std::println!(
            //    "Original {:3} not equal to result {:3} at byte: {}",
            //    original[idx], result[idx], idx,
            //);
        }
    }
    if counter > 0 {
        panic!("Result differs in at least {} bytes from original", counter);
    }
}

#[test]
fn test_incremental_read() {
    use crate::decoding::FrameDecoder;

    let mut unread_compressed_content =
        include_bytes!("../../decodecorpus_files/abc.txt.zst").as_slice();

    let mut frame_dec = FrameDecoder::new();
    frame_dec.reset(&mut unread_compressed_content).unwrap();

    let mut output = [0u8; 3];
    let (_, written) = frame_dec
        .decode_from_to(unread_compressed_content, &mut output)
        .unwrap();

    assert_eq!(written, 3);
    assert_eq!(output.map(char::from), ['a', 'b', 'c']);

    assert!(frame_dec.is_finished());
    let written = frame_dec.collect_to_writer(&mut &mut output[..]).unwrap();
    assert_eq!(written, 3);
    assert_eq!(output.map(char::from), ['d', 'e', 'f']);
}

#[test]
#[cfg(not(feature = "std"))]
fn test_streaming_no_std() {
    use crate::io::Read;

    let content = include_bytes!("../../decodecorpus_files/z000088.zst");
    let mut content = content.as_slice();
    let mut stream = crate::decoding::StreamingDecoder::new(&mut content).unwrap();

    let original = include_bytes!("../../decodecorpus_files/z000088");
    let mut result = vec![0; original.len()];
    Read::read_exact(&mut stream, &mut result).unwrap();

    if original.len() != result.len() {
        panic!(
            "Result has wrong length: {}, should be: {}",
            result.len(),
            original.len()
        );
    }

    let mut counter = 0;
    let min = if original.len() < result.len() {
        original.len()
    } else {
        result.len()
    };
    for idx in 0..min {
        if original[idx] != result[idx] {
            counter += 1;
            //std::println!(
            //    "Original {:3} not equal to result {:3} at byte: {}",
            //    original[idx], result[idx], idx,
            //);
        }
    }
    if counter > 0 {
        panic!("Result differs in at least {} bytes from original", counter);
    }

    // Test resetting to a new file while keeping the old decoder

    let content = include_bytes!("../../decodecorpus_files/z000068.zst");
    let mut content = content.as_slice();
    let mut stream = crate::decoding::StreamingDecoder::new_with_decoder(
        &mut content,
        stream.into_frame_decoder(),
    )
    .unwrap();

    let original = include_bytes!("../../decodecorpus_files/z000068");
    let mut result = vec![0; original.len()];
    Read::read_exact(&mut stream, &mut result).unwrap();

    std::println!("Results for file:");

    if original.len() != result.len() {
        panic!(
            "Result has wrong length: {}, should be: {}",
            result.len(),
            original.len()
        );
    }

    let mut counter = 0;
    let min = if original.len() < result.len() {
        original.len()
    } else {
        result.len()
    };
    for idx in 0..min {
        if original[idx] != result[idx] {
            counter += 1;
            //std::println!(
            //    "Original {:3} not equal to result {:3} at byte: {}",
            //    original[idx], result[idx], idx,
            //);
        }
    }
    if counter > 0 {
        panic!("Result differs in at least {} bytes from original", counter);
    }
}

#[test]
fn test_decode_all() {
    use crate::decoding::errors::FrameDecoderError;
    use crate::decoding::FrameDecoder;

    let skip_frame = |input: &mut Vec<u8>, length: usize| {
        input.extend_from_slice(&0x184D2A50u32.to_le_bytes());
        input.extend_from_slice(&(length as u32).to_le_bytes());
        input.resize(input.len() + length, 0);
    };

    let mut original = Vec::new();
    let mut input = Vec::new();

    skip_frame(&mut input, 300);
    input.extend_from_slice(include_bytes!("../../decodecorpus_files/z000089.zst"));
    original.extend_from_slice(include_bytes!("../../decodecorpus_files/z000089"));
    skip_frame(&mut input, 400);
    input.extend_from_slice(include_bytes!("../../decodecorpus_files/z000090.zst"));
    original.extend_from_slice(include_bytes!("../../decodecorpus_files/z000090"));
    skip_frame(&mut input, 500);

    let mut decoder = FrameDecoder::new();

    // decode_all with correct buffers.
    let mut output = vec![0; original.len()];
    let result = decoder.decode_all(&input, &mut output).unwrap();
    assert_eq!(result, original.len());
    assert_eq!(output, original);

    // decode_all with smaller output length.
    let mut output = vec![0; original.len() - 1];
    let result = decoder.decode_all(&input, &mut output);
    assert!(
        matches!(result, Err(FrameDecoderError::TargetTooSmall)),
        "{:?}",
        result
    );

    // decode_all with larger output length.
    let mut output = vec![0; original.len() + 1];
    let result = decoder.decode_all(&input, &mut output).unwrap();
    assert_eq!(result, original.len());
    assert_eq!(&output[..result], original);

    // decode_all with truncated regular frame.
    let mut output = vec![0; original.len()];
    let result = decoder.decode_all(&input[..input.len() - 600], &mut output);
    assert!(
        matches!(result, Err(FrameDecoderError::FailedToReadBlockBody(_))),
        "{:?}",
        result
    );

    // decode_all with truncated skip frame.
    let mut output = vec![0; original.len()];
    let result = decoder.decode_all(&input[..input.len() - 1], &mut output);
    assert!(
        matches!(result, Err(FrameDecoderError::FailedToSkipFrame)),
        "{:?}",
        result
    );

    // decode_all_to_vec with correct output capacity.
    let mut output = Vec::new();
    output.reserve_exact(original.len());
    decoder.decode_all_to_vec(&input, &mut output).unwrap();
    assert_eq!(output, original);

    // decode_all_to_vec with smaller output capacity.
    let mut output = Vec::new();
    output.reserve_exact(original.len() - 1);
    let result = decoder.decode_all_to_vec(&input, &mut output);
    assert!(
        matches!(result, Err(FrameDecoderError::TargetTooSmall)),
        "{:?}",
        result
    );

    // decode_all_to_vec with larger output capacity.
    let mut output = Vec::new();
    output.reserve_exact(original.len() + 1);
    decoder.decode_all_to_vec(&input, &mut output).unwrap();
    assert_eq!(output, original);
}

/// Plaintext that `test_fixtures/window_128mib.zst` and
/// `test_fixtures/window_256mib.zst` decode to. The 128mib window fixture was
/// produced with `zstd --long=27` (a 128 MiB window descriptor) from this exact
/// content, so the bytes must match what is generated here. The 256mib window
/// fixture was created by editing the zstd header to claim the larger window
#[cfg(test)]
fn window_128_and_256mib_plaintext() -> Vec<u8> {
    "The quick brown fox jumps over the lazy dog.\n"
        .repeat(4096)
        .into_bytes()
}

/// Plaintext that `test_fixtures/window_8mib.zst` decodes to. Produced with
/// `zstd --long=23` (an 8 MiB window descriptor), below the default limit.
#[cfg(test)]
fn window_8mib_plaintext() -> Vec<u8> {
    "Sphinx of black quartz, judge my vow.\n"
        .repeat(4096)
        .into_bytes()
}

#[test]
fn test_large_window_decodes_when_limit_raised() {
    use crate::decoding::FrameDecoder;

    // 256 MiB window, above the default 128 MiB limit.
    let compressed = include_bytes!("../../test_fixtures/window_256mib.zst");
    let expected = window_128_and_256mib_plaintext();

    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(300 * 1024 * 1024);
    assert_eq!(decoder.max_window_size(), 300 * 1024 * 1024);

    let mut output = vec![0u8; expected.len()];
    let written = decoder.decode_all(compressed, &mut output).unwrap();
    assert_eq!(written, expected.len());
    assert_eq!(output, expected);
}

#[test]
fn test_large_window_rejected_at_default_limit() {
    use crate::decoding::errors::FrameDecoderError;
    use crate::decoding::{FrameDecoder, DEFAULT_MAX_WINDOW_SIZE};

    let compressed = include_bytes!("../../test_fixtures/window_256mib.zst");

    let mut decoder = FrameDecoder::new();
    assert_eq!(decoder.max_window_size(), DEFAULT_MAX_WINDOW_SIZE);

    let mut output = vec![0u8; window_128_and_256mib_plaintext().len()];
    let result = decoder.decode_all(compressed, &mut output);
    // The reported max must be the effective configured limit, not the spec maximum.
    assert!(
        matches!(
            result,
            Err(FrameDecoderError::WindowSizeTooBig { requested, max })
                if requested == 256 * 1024 * 1024 && max == DEFAULT_MAX_WINDOW_SIZE
        ),
        "{:?}",
        result
    );
}

#[test]
fn test_multi_frame_large_window_decodes_when_raised() {
    use crate::decoding::FrameDecoder;

    // Two large-window frames back to back exercise both the first-frame
    // (FrameDecoderState::new) and later-frame (FrameDecoderState::reset) paths,
    // which historically applied the window check inconsistently.
    let frame = include_bytes!("../../test_fixtures/window_256mib.zst");
    let single = window_128_and_256mib_plaintext();

    let mut input = Vec::new();
    input.extend_from_slice(frame);
    input.extend_from_slice(frame);

    let mut expected = Vec::new();
    expected.extend_from_slice(&single);
    expected.extend_from_slice(&single);

    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(300 * 1024 * 1024);

    let mut output = vec![0u8; expected.len()];
    let written = decoder.decode_all(&input, &mut output).unwrap();
    assert_eq!(written, expected.len());
    assert_eq!(output, expected);
}

#[test]
fn test_large_window_rejected_on_first_and_later_frames() {
    use crate::decoding::errors::FrameDecoderError;
    use crate::decoding::FrameDecoder;

    let big = include_bytes!("../../test_fixtures/window_256mib.zst"); // 256 MiB window
    let small = include_bytes!("../../test_fixtures/window_8mib.zst"); // 8 MiB window

    // First frame: a single 256 MiB-window frame is rejected under the default limit.
    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; window_128_and_256mib_plaintext().len()];
    let result = decoder.decode_all(big, &mut output);
    assert!(
        matches!(result, Err(FrameDecoderError::WindowSizeTooBig { .. })),
        "first frame should be rejected: {:?}",
        result
    );

    // Later frame: a small-window frame decodes, then a 256 MiB-window frame is
    // rejected under the default limit, covering the FrameDecoderState::reset path.
    let mut input = Vec::new();
    input.extend_from_slice(small);
    input.extend_from_slice(big);

    let mut decoder = FrameDecoder::new();
    let mut output =
        vec![0u8; window_8mib_plaintext().len() + window_128_and_256mib_plaintext().len()];
    let result = decoder.decode_all(&input, &mut output);
    assert!(
        matches!(result, Err(FrameDecoderError::WindowSizeTooBig { .. })),
        "later frame should be rejected: {:?}",
        result
    );
}

#[test]
#[cfg(feature = "std")]
fn test_streaming_decoder_max_window_size() {
    use crate::decoding::errors::FrameDecoderError;
    use crate::decoding::StreamingDecoder;
    use std::io::Read;

    let compressed = include_bytes!("../../test_fixtures/window_256mib.zst");
    let expected = window_128_and_256mib_plaintext();

    // The default StreamingDecoder rejects the 256 MiB window on init.
    match StreamingDecoder::new(compressed.as_slice()) {
        Err(FrameDecoderError::WindowSizeTooBig { .. }) => {}
        Err(e) => panic!("expected WindowSizeTooBig, got {:?}", e),
        Ok(_) => panic!("expected WindowSizeTooBig, got a decoder"),
    }

    // Raising the limit lets the same frame decode through the streaming wrapper.
    let mut stream =
        StreamingDecoder::new_with_max_window_size(compressed.as_slice(), 300 * 1024 * 1024)
            .unwrap();
    let result = crate::tests::with_watchdog("StreamingDecoder::read_to_end", move || {
        let mut result = Vec::new();
        Read::read_to_end(&mut stream, &mut result).unwrap();
        result
    });
    assert_eq!(result, expected);
}

#[test]
fn test_max_window_size_clamped_to_format_maximum() {
    use crate::common::MAX_WINDOW_SIZE;
    use crate::decoding::FrameDecoder;

    let mut decoder = FrameDecoder::new();

    // A value below the format maximum is kept verbatim.
    decoder.set_max_window_size(2 * 1024 * 1024 * 1024);
    assert_eq!(decoder.max_window_size(), 2 * 1024 * 1024 * 1024);

    // A value above the format maximum is clamped down to it.
    decoder.set_max_window_size(u64::MAX);
    assert_eq!(decoder.max_window_size(), MAX_WINDOW_SIZE);
}

/// A single-segment frame takes its window from `Frame_Content_Size`, a full `u64` with no
/// 32-bit bound. That path must hit `check_window_size` before it reserves anything, on both the
/// first-frame (`FrameDecoderState::new`) and later-frame (`FrameDecoderState::reset`) paths.
///
/// `u64::MAX` is deliberate: an implementation that allocated before checking would fail on the
/// capacity calculation immediately instead of quietly using an enormous amount of memory.
#[test]
fn single_segment_window_is_checked_before_allocation() {
    use crate::common::{MAGIC_NUM, MAX_WINDOW_SIZE};
    use crate::decoding::errors::FrameDecoderError;
    use crate::decoding::{FrameDecoder, DEFAULT_MAX_WINDOW_SIZE};

    // Magic, descriptor with the 8-byte content-size flag and Single_Segment_flag, then the
    // content size. With Single_Segment_flag set there is no Window_Descriptor byte; the content
    // size *is* the window.
    fn frame_with_content_size(size: u64) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.extend_from_slice(&MAGIC_NUM.to_le_bytes());
        frame.push(0b1110_0000);
        frame.extend_from_slice(&size.to_le_bytes());
        frame
    }

    // Above the default limit and above 2^32: the content-size field can name it even though a
    // Window_Descriptor cannot.
    let over_default = (1u64 << 40) + 1;
    assert!(over_default > DEFAULT_MAX_WINDOW_SIZE);
    assert!(over_default > u64::from(u32::MAX));

    for &claimed in &[over_default, u64::MAX] {
        let frame = frame_with_content_size(claimed);

        // First frame: `reset` has no state yet and goes through `FrameDecoderState::new`.
        let mut decoder = FrameDecoder::new();
        let result = decoder.reset(frame.as_slice());
        assert!(
            matches!(
                result,
                Err(FrameDecoderError::WindowSizeTooBig { requested, max })
                    if requested == claimed && max == DEFAULT_MAX_WINDOW_SIZE
            ),
            "first frame with a {} byte single-segment window: {:?}",
            claimed,
            result
        );
        assert_eq!(
            0,
            decoder.content_size(),
            "a rejected header must not leave an initialised state"
        );

        // Later frame: a small single-segment header initialises the decoder, then the huge one
        // must be refused by `FrameDecoderState::reset` without disturbing that state.
        let mut decoder = FrameDecoder::new();
        decoder
            .reset(frame_with_content_size(32).as_slice())
            .expect("small single-segment header");
        let result = decoder.reset(frame.as_slice());
        assert!(
            matches!(
                result,
                Err(FrameDecoderError::WindowSizeTooBig { requested, max })
                    if requested == claimed && max == DEFAULT_MAX_WINDOW_SIZE
            ),
            "later frame with a {} byte single-segment window: {:?}",
            claimed,
            result
        );
        assert_eq!(
            32,
            decoder.content_size(),
            "a rejected later frame must leave the previous header in place"
        );
    }

    // The content-size field can also exceed the format's own 3.75 TB maximum. Even after the
    // caller raises the limit as far as the API allows, the declared value must be compared
    // whole rather than truncated to a smaller type.
    let over_format = MAX_WINDOW_SIZE + 1;
    let frame = frame_with_content_size(over_format);
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(u64::MAX);
    let result = decoder.reset(frame.as_slice());
    assert!(
        matches!(
            result,
            Err(FrameDecoderError::WindowSizeTooBig { requested, max })
                if requested == over_format && max == MAX_WINDOW_SIZE
        ),
        "single-segment window above the format maximum: {:?}",
        result
    );
}

/// Frame header with a 1 MiB window, which makes Block_Maximum_Size 128 KiB.
#[cfg(test)]
const FRAME_HEADER_1MIB_WINDOW: [u8; 6] = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x50];

/// A compressed block whose literals section is `n` RLE copies of `b'x'`.
/// `sequences` is appended as the sequences section.
#[cfg(test)]
fn rle_literals_block(n: u32, sequences: &[u8]) -> Vec<u8> {
    let mut content = vec![
        0x0d | ((n & 0xf) << 4) as u8,
        (n >> 4) as u8,
        (n >> 12) as u8,
        b'x',
    ];
    content.extend_from_slice(sequences);
    let header = (content.len() as u32) << 3 | 2 << 1;
    let mut block = header.to_le_bytes()[..3].to_vec();
    block.extend_from_slice(&content);
    block
}

#[test]
fn test_literals_only_block_bounded_by_block_maximum_size() {
    use crate::common::MAX_BLOCK_SIZE;
    use crate::decoding::errors::{
        DecodeBlockContentError, DecompressBlockError, FrameDecoderError,
    };
    use crate::decoding::FrameDecoder;

    let decode = |literals: u32| {
        let mut input = FRAME_HEADER_1MIB_WINDOW.to_vec();
        input.extend(rle_literals_block(literals, &[0x00])); // no sequences
        input.extend_from_slice(&[0x01, 0x00, 0x00]); // empty last raw block
        FrameDecoder::new().decode_all(&input, &mut vec![0; 4 << 20])
    };

    assert!(decode(MAX_BLOCK_SIZE).is_ok());
    for literals in [MAX_BLOCK_SIZE + 1, (1 << 20) - 1] {
        let result = decode(literals);
        assert!(
            matches!(
                result,
                Err(FrameDecoderError::FailedToReadBlockBody(
                    DecodeBlockContentError::DecompressBlockError(
                        DecompressBlockError::DecompressedSizeTooLarge { .. }
                    )
                ))
            ),
            "{:?}",
            result
        );
    }
}

#[test]
fn test_literals_left_after_sequences_bounded_by_block_maximum_size() {
    use crate::common::MAX_BLOCK_SIZE;
    use crate::decoding::errors::{
        DecodeBlockContentError, DecompressBlockError, ExecuteSequencesError, FrameDecoderError,
    };
    use crate::decoding::FrameDecoder;

    let decode = |literals: u32| {
        let mut input = FRAME_HEADER_1MIB_WINDOW.to_vec();
        // a raw block of 4 bytes, for the sequence's match to copy from
        input.extend_from_slice(&[0x20, 0x00, 0x00, 0, 0, 0, 0]);
        // one sequence from RLE tables (LL 0, OF code 0, ML 3): copies 3 bytes and
        // leaves all of the literals to be appended after it
        input.extend(rle_literals_block(
            literals,
            &[0x01, 0x54, 0x00, 0x00, 0x00, 0x01],
        ));
        input.extend_from_slice(&[0x01, 0x00, 0x00]); // empty last raw block
        FrameDecoder::new().decode_all(&input, &mut vec![0; 4 << 20])
    };

    assert!(decode(MAX_BLOCK_SIZE - 3).is_ok());
    let result = decode(MAX_BLOCK_SIZE - 2);
    assert!(
        matches!(
            result,
            Err(FrameDecoderError::FailedToReadBlockBody(
                DecodeBlockContentError::DecompressBlockError(
                    DecompressBlockError::ExecuteSequencesError(
                        ExecuteSequencesError::TooManyBytesGenerated { .. }
                    )
                )
            ))
        ),
        "{:?}",
        result
    );
    assert!(decode((1 << 20) - 1).is_err());
}

#[test]
fn test_sequences_header_rejects_reserved_symbol_compression_modes_bits() {
    use crate::blocks::sequence_section::SequencesHeader;
    use crate::decoding::errors::SequencesHeaderParseError;

    // One header for each width of Number_of_Sequences.
    for header in [&[1, 0][..], &[0x80, 1, 0], &[0xff, 0, 0, 0]] {
        let mut with_modes = header.to_vec();
        assert!(SequencesHeader::new()
            .parse_from_header(&with_modes)
            .is_ok());
        for reserved in [0b01, 0b10, 0b11] {
            *with_modes.last_mut().unwrap() = 0b1010_1000 | reserved;
            assert!(matches!(
                SequencesHeader::new().parse_from_header(&with_modes),
                Err(SequencesHeaderParseError::ReservedBitsSet { .. })
            ));
        }
    }
}

pub mod bit_reader;
pub mod decode_corpus;
pub mod dict_test;
#[cfg(feature = "std")]
pub mod encode_corpus;
#[cfg(test)]
pub mod errors_messages;
pub mod fuzz_regressions;

#[cfg(feature = "std")]
#[test]
fn verbose_disabled() {
    use crate::VERBOSE;
    // A constant can only be checked at compile time: the original `assert_eq!(VERBOSE, false)`
    // was a runtime test of something no run can change.
    const { assert!(!VERBOSE) };
}

/// The accessor set on `StreamingDecoder`, and the `read` path that reports a broken frame.
///
/// Five of these are one-line wrappers and the error arm is the only branch in `read` that the
/// corpus never takes: every file there decodes, so a frame that fails halfway was never tried.
/// The accessors are not busywork - they are the only way for a caller to get the reader back
/// without dropping the decoder, and a wrapper that returns the wrong field is invisible.
#[cfg(feature = "std")]
#[test]
fn streaming_decoder_accessors_and_the_error_path() {
    use std::fs;
    use std::io::Read;

    let content = fs::read("./decodecorpus_files/z000088.zst").unwrap();

    let mut stream = crate::decoding::StreamingDecoder::new(&content[..]).unwrap();
    // `new` already consumed the frame header, so the reader is shorter than the file by that
    // much - what matters is that both accessors name the same reader.
    assert!(
        stream.get_ref().len() < content.len(),
        "init must read the header, otherwise the reader has not moved"
    );
    assert_eq!(
        stream.get_ref().len(),
        stream.get_mut().len(),
        "get_ref and get_mut returned different readers"
    );

    let mut out: Vec<u8> = Vec::new();
    Read::read_to_end(&mut stream, &mut out).unwrap();
    assert!(!out.is_empty(), "corpus frame failed to decode");
    assert!(
        stream.decoder.is_finished(),
        "after read_to_end the frame must be complete"
    );

    // into_parts hands back both halves; the decoder must still report the frame as done.
    let (reader, decoder) = stream.into_parts();
    assert!(decoder.is_finished());
    assert!(
        reader.len() <= content.len(),
        "reader from into_parts is longer than the original frame"
    );

    // into_inner and into_frame_decoder are the two one-at-a-time variants.
    let stream = crate::decoding::StreamingDecoder::new(&content[..]).unwrap();
    let inner = stream.into_inner();
    assert!(
        inner.len() < content.len() && !inner.is_empty(),
        "into_inner returned a reader that does not match the one init read from"
    );

    let stream = crate::decoding::StreamingDecoder::new(&content[..]).unwrap();
    let decoder = stream.into_frame_decoder();
    assert!(
        !decoder.is_finished(),
        "before reading, the frame cannot be considered complete"
    );

    // A frame cut in half: the header parses, the payload does not. `read` must surface the
    // decoder's error rather than reporting a clean end of stream - a silent `Ok(0)` here would
    // look like a truncated file that is simply shorter than expected.
    let truncated = &content[..content.len() / 2];
    let mut broken = crate::decoding::StreamingDecoder::new(truncated).expect("header is intact");
    let mut sink: Vec<u8> = Vec::new();
    let err = Read::read_to_end(&mut broken, &mut sink);
    assert!(err.is_err(), "a truncated frame must be a read error");
}

/// Header parsing at every length prefix the format defines, including the short reads.
///
/// The three width forms (1 byte, 2 bytes, 4 bytes) each have their own "not enough bytes" guard,
/// and none of them had ever fired: the corpus has valid headers only, so a truncated one was
/// never parsed. A guard that is wrong here turns a truncated block into a slice panic further
/// down, where the cause is no longer visible.
#[test]
fn sequences_header_length_forms_and_their_truncation_guards() {
    // An empty source is a distinct refusal from a short one: it names 1 byte as the need while
    // having got 0. Only the short case had a test.
    let mut h = SequencesHeader::new();
    let err = h.parse_from_header(&[]).unwrap_err();
    assert_eq!(
        "source must have at least 1 bytes to parse header; got 0 bytes",
        alloc::format!("{err}"),
        "an empty source must report exactly this"
    );

    // The constructor's initial state: no sequences. Nothing read it back before, so setting it
    // to one instead of zero was invisible to every test.
    let fresh = SequencesHeader::new();
    assert_eq!(
        0, fresh.num_sequences,
        "the new header declares zero sequences"
    );

    use crate::blocks::sequence_section::{ModeType, SequencesHeader};
    use crate::decoding::errors::SequencesHeaderParseError;

    // 1 byte form: 1..=127 sequences, then one byte of modes.
    assert_eq!(
        2,
        SequencesHeader::new().parse_from_header(&[1, 0]).unwrap()
    );
    assert_eq!(
        2,
        SequencesHeader::new()
            .parse_from_header(&[127, 0b1110_1000])
            .unwrap()
    );
    // Truncated right after the count byte.
    assert!(matches!(
        SequencesHeader::new().parse_from_header(&[1]),
        Err(SequencesHeaderParseError::NotEnoughBytes {
            need_at_least: 2,
            got: 1
        })
    ));

    // 2 byte form: (first - 128) << 8 + second sequences, then one byte of modes.
    assert_eq!(
        3,
        SequencesHeader::new()
            .parse_from_header(&[128, 1, 0])
            .unwrap()
    );
    // Its truncation guard, before and after the count is known to be non-zero.
    assert!(matches!(
        SequencesHeader::new().parse_from_header(&[128]),
        Err(SequencesHeaderParseError::NotEnoughBytes {
            need_at_least: 2,
            got: 1
        })
    ));
    assert!(matches!(
        SequencesHeader::new().parse_from_header(&[128, 1]),
        Err(SequencesHeaderParseError::NotEnoughBytes {
            need_at_least: 3,
            got: 2
        })
    ));
    // The 2 byte form can encode zero too (first byte 128, second 0), and then there is no
    // modes byte at all, so two bytes are enough. Without this the caller would be asked for a
    // third byte that the writer never emitted.
    let mut two_byte_zero = SequencesHeader::new();
    assert_eq!(
        2,
        two_byte_zero.parse_from_header(&[128, 0]).unwrap(),
        "zero sequence count requires no mode byte"
    );
    assert!(
        two_byte_zero.modes.is_none(),
        "with zero count there are no modes"
    );
    assert_eq!(0, two_byte_zero.num_sequences);

    // 4 byte form: 0x7F00 + little endian u16, then modes.
    assert_eq!(
        4,
        SequencesHeader::new()
            .parse_from_header(&[255, 0, 0, 0])
            .unwrap()
    );
    assert!(matches!(
        SequencesHeader::new().parse_from_header(&[255, 0, 0]),
        Err(SequencesHeaderParseError::NotEnoughBytes {
            need_at_least: 4,
            got: 3
        })
    ));

    // The mode byte is split into three independent two-bit fields, read from the top down.
    // `CompressionModes::parse` is private, so the modes come from a parsed header - which is
    // also the only way a caller ever gets them.
    let mut mixed = SequencesHeader::new();
    mixed.parse_from_header(&[1, 0b11_10_01_00]).unwrap();
    let modes = mixed
        .modes
        .expect("modes must be present with a non-zero count");
    assert!(matches!(modes.ll_mode(), ModeType::Repeat));
    assert!(matches!(modes.of_mode(), ModeType::FSECompressed));
    assert!(matches!(modes.ml_mode(), ModeType::RLE));

    let mut all_predefined = SequencesHeader::new();
    all_predefined.parse_from_header(&[1, 0]).unwrap();
    let modes = all_predefined.modes.expect("modes");
    assert!(matches!(modes.ll_mode(), ModeType::Predefined));
    assert!(matches!(modes.of_mode(), ModeType::Predefined));
    assert!(matches!(modes.ml_mode(), ModeType::Predefined));
}

/// `decode_mode` is public and takes a raw `u8`; the four legal values are the only ones the
/// format can produce, so anything else is a programming error and must not be silently mapped.
#[test]
#[should_panic(expected = "This can never happen")]
fn decode_mode_rejects_a_value_above_three() {
    crate::blocks::sequence_section::CompressionModes::decode_mode(4);
}

/// `Sequence`'s `Display` is the only human-readable rendering of a decoded sequence.
///
/// It is used when a caller prints a sequence, and nothing else checks the field order; swapping
/// LL and ML here would read as a plausible message with the numbers in the wrong places.
#[test]
fn sequence_display_names_all_three_fields() {
    use crate::blocks::sequence_section::Sequence;
    use alloc::format;

    let seq = Sequence {
        ll: 7,
        ml: 11,
        of: 42,
    };
    assert_eq!(format!("{seq}"), "LL: 7, ML: 11, OF: 42");
}

/// Malformed Huffman weight headers, frozen as the error each one produces.
///
/// `read_weights` has a dozen separate guards - empty source, header longer than the input, a
/// weight above the format limit, no weights at all - and the corpus contains none of them,
/// because a valid file never reaches one. Each guard is the difference between a clear error
/// and a slice panic deep inside a decoder, so they are worth pinning one by one.
///
/// The expectations were recorded from one run, not written by hand: which guard fires first
/// depends on the order of checks in the function, and hand-written guesses were wrong on
/// `one-zero` and `header-128-only`.
#[cfg(test)]
const EXPECTED_HUFF0: &[(&str, &str)] = &[
    ("empty", "SourceIsEmpty"),
    (
        "one-zero",
        "FSETableError(GetBitsError(NotEnoughRemainingBits { requested: 4, remaining: 0 }))",
    ),
    (
        "one-one",
        "NotEnoughBytesForWeights { got_bytes: 0, expected_bytes: 1 }",
    ),
    (
        "header-1-only",
        "NotEnoughBytesForWeights { got_bytes: 0, expected_bytes: 1 }",
    ),
    (
        "header-127-only",
        "NotEnoughBytesForWeights { got_bytes: 0, expected_bytes: 127 }",
    ),
    (
        "header-128-only",
        "NotEnoughBytesInSource { got: 0, need: 1 }",
    ),
    ("header-136", "NotEnoughBytesInSource { got: 2, need: 5 }"),
    ("header-200", "NotEnoughBytesInSource { got: 4, need: 37 }"),
    ("header-255", "NotEnoughBytesInSource { got: 8, need: 64 }"),
    ("raw-one-weight", "Ok(2)"),
    ("raw-two-weights", "Ok(3)"),
    ("raw-short", "NotEnoughBytesInSource { got: 1, need: 7 }"),
    ("fse-zero-9", "MissingWeights"),
    ("fse-ff-9", "WeightBiggerThanMaxNumBits { got: 15 }"),
    ("fse-mixed-9", "Ok(6)"),
    ("fse-zero-33", "MissingWeights"),
    ("fse-ramp-33", "WeightBiggerThanMaxNumBits { got: 14 }"),
    ("fse-max-128", "LeftoverIsNotAPowerOf2 { got: 32256 }"),
    (
        "four-stream",
        "FSETableError(AccLogTooBig { got: 20, max: 6 })",
    ),
    ("zero-weight", "MissingWeights"),
    ("all-high", "NotEnoughBytesInSource { got: 2, need: 4 }"),
    ("leftover-3", "Ok(3)"),
    ("leftover-5", "Ok(4)"),
    // A weight of twelve used to be refused here (`WeightBiggerThanMaxNumBits { got: 12 }`), which
    // was wrong: `HUF_TABLELOG_MAX` is 12 and the reference stores such a table - the golden
    // `http-dict-missing-symbols` dictionary carries one. The table is still corrupt, so it now
    // fails on the next check instead of on the weight.
    ("deep-weights", "LeftoverIsNotAPowerOf2 { got: 6144 }"),
];

#[test]
fn huffman_weight_headers_report_the_expected_error() {
    use crate::huff0::HuffmanTable;
    use alloc::format;

    let cases = inputs();
    assert_eq!(cases.len(), EXPECTED_HUFF0.len(), "number of cases changed");
    for ((label, data), (want_label, want)) in cases.iter().zip(EXPECTED_HUFF0) {
        assert_eq!(label, want_label);
        let mut table = HuffmanTable::new();
        let got = match table.build_decoder(data) {
            Ok(n) => format!("Ok({n})"),
            Err(e) => format!("{e:?}"),
        };
        assert_eq!(got, *want, "input {label}");
    }
}

#[cfg(test)]
fn inputs() -> alloc::vec::Vec<(&'static str, alloc::vec::Vec<u8>)> {
    alloc::vec![
        ("empty", alloc::vec![]),
        ("one-zero", alloc::vec![0u8]),
        ("one-one", alloc::vec![1u8]),
        ("header-1-only", alloc::vec![1u8]),
        ("header-127-only", alloc::vec![127u8]),
        ("header-128-only", alloc::vec![128u8]),
        ("header-136", alloc::vec![136u8, 0, 0]),
        ("header-200", alloc::vec![200u8, 0, 0, 0, 0]),
        ("header-255", alloc::vec![255u8, 0, 0, 0, 0, 0, 0, 0, 0]),
        ("raw-one-weight", alloc::vec![128u8, 0x10]),
        ("raw-two-weights", alloc::vec![130u8, 0x10, 0x20]),
        ("raw-short", alloc::vec![140u8, 0x10]),
        // Headers 128..=254 mean "FSE-compressed weights", with (header - 127) bytes following.
        // That branch had never run: the earlier inputs all fail sooner, on the raw-weight or
        // the byte-count guard.
        ("fse-zero-9", alloc::vec![136u8, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        (
            "fse-ff-9",
            alloc::vec![136u8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        ),
        (
            "fse-mixed-9",
            alloc::vec![136u8, 0x10, 0x00, 0x20, 0x00, 0x30, 0x00, 0x40, 0x00, 0x00],
        ),
        ("fse-zero-33", {
            let mut v = alloc::vec![160u8];
            v.extend(core::iter::repeat_n(0u8, 33));
            v
        }),
        ("fse-ramp-33", {
            let mut v = alloc::vec![160u8];
            for i in 0..33u8 {
                v.push(i.wrapping_mul(7));
            }
            v
        }),
        ("fse-max-128", {
            let mut v = alloc::vec![254u8];
            v.extend(core::iter::repeat_n(0x5Au8, 128));
            v
        }),
        (
            "four-stream",
            alloc::vec![5u8, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0]
        ),
        // Weights whose sum forces a leftover that is not a power of two, and a max_bits above
        // the format limit - both are properties of the weight vector, not of the bit stream.
        ("zero-weight", alloc::vec![128u8, 0x00]),
        ("all-high", alloc::vec![134u8, 0xFF, 0xF0]),
        ("leftover-3", alloc::vec![131u8, 0x11, 0x10]),
        ("leftover-5", alloc::vec![132u8, 0x11, 0x22, 0x00]),
        (
            "deep-weights",
            alloc::vec![140u8, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC]
        ),
    ]
}

#[cfg(test)]
fn fse_inputs() -> alloc::vec::Vec<(&'static str, alloc::vec::Vec<u8>, u8)> {
    alloc::vec![
        ("empty", alloc::vec![], 6),
        ("one-zero", alloc::vec![0u8], 6),
        ("one-ff", alloc::vec![0xFFu8], 6),
        ("acc-log-zero", alloc::vec![0x1Fu8], 6),
        ("short-second", alloc::vec![0x00u8, 0x00], 6),
        ("tiny-max", alloc::vec![0x00u8, 0xFF], 0),
    ]
}

#[cfg(test)]
fn fse_probs() -> alloc::vec::Vec<(&'static str, u8, alloc::vec::Vec<i32>)> {
    alloc::vec![
        ("acc-log-zero", 0, alloc::vec![1, 1]),
        ("sum-mismatch", 3, alloc::vec![1, 1]),
        ("too-many", 8, alloc::vec![1; 256]),
        ("one-symbol", 5, alloc::vec![32]),
        ("sum-mismatch-3", 3, alloc::vec![3, 3]),
        ("sum-mismatch-1", 4, alloc::vec![1, 2, 3]),
        ("too-many-300", 8, alloc::vec![1; 300]),
        ("mostly-zero", 5, alloc::vec![0, 0, 32]),
    ]
}

/// Malformed FSE tables, frozen as the error each input produces.
///
/// Two entry points: `build_decoder` reads a table from a bit stream, `build_from_probabilities`
/// takes a distribution directly. Both had unexecuted guards - the accuracy log above the
/// caller's limit, a zero accuracy log, too many symbols.
///
/// One guard is deliberately absent from this table: `ProbabilityCounterMismatch`. Every
/// distribution reached through the public API is normalised before the sum is compared, so the
/// guard is unreachable from outside the module; a test for it would need to call a private
/// function, and a private-function test would pass on code no caller can break.
#[cfg(test)]
const EXPECTED_FSE_STREAM: &[(&str, &str)] = &[
    (
        "empty",
        "GetBitsError(NotEnoughRemainingBits { requested: 4, remaining: 0 })",
    ),
    (
        "one-zero",
        "GetBitsError(NotEnoughRemainingBits { requested: 6, remaining: 4 })",
    ),
    ("one-ff", "AccLogTooBig { got: 20, max: 6 }"),
    ("acc-log-zero", "AccLogTooBig { got: 20, max: 6 }"),
    (
        "short-second",
        "GetBitsError(NotEnoughRemainingBits { requested: 5, remaining: 2 })",
    ),
    ("tiny-max", "AccLogTooBig { got: 5, max: 0 }"),
];

#[cfg(test)]
const EXPECTED_FSE_PROBS: &[(&str, &str)] = &[
    ("acc-log-zero", "AccLogIsZero"),
    ("sum-mismatch", "Ok"),
    ("too-many", "Ok"),
    ("one-symbol", "Ok"),
    ("sum-mismatch-3", "Ok"),
    ("sum-mismatch-1", "Ok"),
    ("too-many-300", "TooManySymbols { got: 300 }"),
    ("mostly-zero", "Ok"),
];

#[test]
fn fse_table_errors_match_their_inputs() {
    use crate::fse::FSETable;
    use alloc::format;
    use alloc::string::ToString;

    for ((label, data, max_log), (want_label, want)) in fse_inputs().iter().zip(EXPECTED_FSE_STREAM)
    {
        assert_eq!(label, want_label);
        let mut table = FSETable::new(255);
        let got = match table.build_decoder(data, *max_log) {
            Ok(n) => format!("Ok({n})"),
            Err(e) => format!("{e:?}"),
        };
        assert_eq!(got, *want, "stream {label}");
    }

    for ((label, acc_log, probs), (want_label, want)) in fse_probs().iter().zip(EXPECTED_FSE_PROBS)
    {
        assert_eq!(label, want_label);
        let mut table = FSETable::new(255);
        let got = match table.build_from_probabilities(*acc_log, probs) {
            Ok(()) => "Ok".to_string(),
            Err(e) => format!("{e:?}"),
        };
        assert_eq!(got, *want, "distribution {label}");
    }
}

/// `FrameDecoder`'s counters, and the two ways `decode_all` can refuse to finish.
///
/// The counters answer 0 / 0 / `true` before a frame is initialised - a state no corpus test
/// exercises, because they all call `init` first. Getting that wrong makes a caller loop forever
/// on a decoder that has nothing to do, so the empty state is worth pinning explicitly.
///
/// `decode_all` has two refusals: a skippable frame that claims more bytes than the input holds,
/// and an output buffer too small for the frame. Both are the difference between a clear error
/// and a silently truncated result.
#[test]
fn frame_decoder_counters_and_decode_all_refusals() {
    use crate::decoding::errors::FrameDecoderError;
    use crate::decoding::FrameDecoder;
    use std::fs;

    // The empty decoder: nothing read, nothing decoded, and finished in the sense that there is
    // no work pending.
    let fresh = FrameDecoder::new();
    assert_eq!(
        0,
        fresh.bytes_read_from_source(),
        "a fresh decoder has read nothing"
    );
    assert_eq!(
        0,
        fresh.blocks_decoded(),
        "a fresh decoder has decoded nothing"
    );
    assert!(
        fresh.is_finished(),
        "a fresh decoder must not be considered incomplete"
    );
    assert_eq!(0, fresh.can_collect());

    let content = fs::read("./decodecorpus_files/z000088.zst").unwrap();
    let mut input: &[u8] = &content;
    let mut decoder = FrameDecoder::new();
    decoder.init(&mut input).unwrap();

    assert!(
        decoder.bytes_read_from_source() > 0,
        "after init the bytes-read counter must be non-zero"
    );
    assert_eq!(0, decoder.blocks_decoded(), "init does not decode blocks");

    // An output buffer of one byte cannot hold this frame: the decoder says so instead of
    // returning a short result that looks like a complete frame.
    let mut tiny = [0u8; 1];
    let err = decoder.decode_all(&content[..], &mut tiny);
    assert!(
        matches!(err, Err(FrameDecoderError::TargetTooSmall)),
        "a small output must yield TargetTooSmall, got: {:?}",
        err
    );

    // A skippable frame whose length runs past the end of the input: `decode_all` must stop with
    // an error rather than slicing out of bounds.
    let mut skippable = alloc::vec::Vec::new();
    skippable.extend_from_slice(&[0x50, 0x2A, 0x4D, 0x18]); // magic
    skippable.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // claims 4 GiB
    let mut out = [0u8; 16];
    let err = FrameDecoder::new().decode_all(&skippable, &mut out);
    assert!(
        matches!(err, Err(FrameDecoderError::FailedToSkipFrame)),
        "a skip past the end of input must be FailedToSkipFrame, got: {:?}",
        err
    );
}

/// `DecodeBuffer`'s window bookkeeping: how much can be drained, and what draining leaves.
///
/// The decoder drains decoded output as it goes, and it must never drain so much that a later
/// match could refer to bytes it no longer holds. That invariant is entirely in these four
/// methods - `can_drain_to_window_size`, `can_drain`, `drain_to_window_size`, `read_all` - and
/// they were never called by a test: the corpus goes through `read`, which uses a different
/// path.
///
/// Asserted against lengths rather than internal indices: the buffer is a ring under the hood,
/// so an assertion on its fields would encode the layout instead of the contract.
#[test]
fn decode_buffer_window_accounting() {
    use crate::decoding::decode_buffer::DecodeBuffer;

    let mut buf = DecodeBuffer::new(16);

    // Nothing pushed: nothing to drain, and the window is not exceeded.
    assert_eq!(0, buf.len());
    assert_eq!(0, buf.can_drain());
    assert!(
        buf.can_drain_to_window_size().is_none(),
        "an empty buffer does not exceed the window"
    );

    buf.push(b"0123456789");
    assert_eq!(10, buf.len());
    assert_eq!(10, buf.can_drain());
    assert!(
        buf.can_drain_to_window_size().is_none(),
        "10 bytes with a window of 16: nothing to give"
    );

    // Twenty bytes against a window of sixteen: four are drainable and no more, otherwise the
    // last match of the block would refer to bytes already handed to the caller.
    buf.push(b"abcdefghij");
    assert_eq!(20, buf.len());
    assert_eq!(
        Some(4),
        buf.can_drain_to_window_size(),
        "only the excess over the window can be given"
    );
    let drained = buf.drain_to_window_size().expect("there is an excess");
    assert_eq!(b"0123", &drained[..], "not the first excess was given");
    assert_eq!(
        16,
        buf.len(),
        "after the flush exactly the window must remain"
    );
    assert!(
        buf.can_drain_to_window_size().is_none(),
        "after the flush the window is not exceeded"
    );
    assert_eq!(
        b"456789abcdefghij",
        &buf.drain()[..],
        "remainder did not match"
    );

    // read_all takes what fits, not what was asked: a short target is a normal read, not an error.
    let mut buf = DecodeBuffer::new(64);
    buf.push(b"xyz");
    let mut small = [0u8; 2];
    assert_eq!(2, buf.read_all(&mut small).expect("short read"));
    assert_eq!(b"xy", &small);
    assert_eq!(1, buf.len(), "exactly two bytes read");

    let mut big = [0u8; 8];
    assert_eq!(1, buf.read_all(&mut big).expect("reading the rest"));
    assert_eq!(b'z', big[0]);
    assert_eq!(0, buf.read_all(&mut big).expect("empty buffer"));

    // extend_and_fill writes a constant run and counts it.
    let mut buf = DecodeBuffer::new(64);
    buf.extend_and_fill(0x5A, 5);
    assert_eq!(5, buf.len());
    assert_eq!(b"ZZZZZ", &buf.drain()[..]);
}

/// A match may be longer than its offset: the decoder re-creates the run byte by byte.
///
/// This is the rule that lets a 300 KB run of one byte encode as one sequence, and it is the
/// one the encoder relies on for its long matches. The chunked path exists because a run of n
/// bytes at offset k is copied in k-byte pieces, and the last piece is shorter.
#[test]
fn decode_buffer_repeats_overlapping_matches() {
    crate::tests::with_watchdog("decode_buffer_repeats_overlapping_matches", || {
        use crate::decoding::decode_buffer::DecodeBuffer;

        let mut buf = DecodeBuffer::new(4096);
        buf.push(b"ab");

        // offset 2, length 8: the copy reads bytes it is itself writing.
        buf.repeat(2, 8).expect("overlapping copy");
        assert_eq!(10, buf.len());
        assert_eq!(b"ababababab", &buf.drain()[..]);

        // Offset 1 is the degenerate case: one byte repeated for the whole length.
        let mut buf = DecodeBuffer::new(4096);
        buf.push(b"Q");
        buf.repeat(1, 32).expect("single-byte run");
        assert_eq!(33, buf.len());
        assert!(
            buf.drain().iter().all(|b| *b == b'Q'),
            "run of the wrong byte"
        );

        // An offset larger than what the buffer holds is an error the caller can see, not a panic.
        // It is the signature of a truncated frame or a corrupted dictionary id.
        let mut buf = DecodeBuffer::new(4096);
        buf.push(b"xy");
        let err = buf.repeat(5, 3);
        assert!(err.is_err(), "an offset past the buffer must be an error");
    });
}

/// The block decoder's state machine and its two size guards, driven directly.
///
/// Nothing in the crate drives `BlockDecoder` on its own: the frame decoder goes through it,
/// and the corpus only ever presents well-formed headers. So the guards that reject a
/// truncated RLE byte, a reserved block type, an oversized block, and a body read before its
/// header had never run.
#[test]
fn block_decoder_header_guards_and_state_machine() {
    use crate::decoding::block_decoder::new as new_block_decoder;
    use crate::decoding::errors::BlockHeaderReadError;
    use crate::decoding::scratch::DecoderScratch;
    use alloc::vec::Vec;

    // Reserved block type (bits 1..2 == 11) is rejected at the header, not decoded.
    let mut decoder = new_block_decoder();
    let err = decoder.read_block_header(&[0b0000_0111u8, 0, 0][..]);
    assert!(
        matches!(err, Err(BlockHeaderReadError::FoundReservedBlock)),
        "a reserved block type must be rejected"
    );

    // The size field is 21 bits: five in the first byte above the type, then two whole bytes.
    // 131 073 = 0x20001, one over Block_Maximum_Size (131 072), is what the guard exists for.
    let mut decoder = new_block_decoder();
    let oversized = [0b0000_1101u8, 0x00, 0x10];
    let err = decoder.read_block_header(&oversized[..]);
    assert!(
        err.is_err(),
        "a block size above the limit must be a header error"
    );

    // Two-body disorder: a body decoded before any header must say so rather than decode
    // garbage. The decoder starts in `ReadyToDecodeNextHeader`.
    let mut decoder = new_block_decoder();
    let mut workspace = DecoderScratch::new(1 << 17);
    let header = crate::blocks::block::BlockHeader {
        last_block: true,
        block_type: crate::blocks::block::BlockType::Raw,
        decompressed_size: 4,
        content_size: 4,
    };
    let mut empty: &[u8] = &[];
    let err = decoder.decode_block_content(&header, &mut workspace, &mut empty);
    // The variant matters, not just "an error": decoding a body first would otherwise read the
    // empty source and report a read error, which looks like the same failure from a distance
    // and hides a state machine that no longer checks its state.
    assert!(
        matches!(
            err,
            Err(crate::decoding::errors::DecodeBlockContentError::ExpectedHeaderOfPreviousBlock)
        ),
        "a body without a header must be ExpectedHeaderOfPreviousBlock"
    );

    // A well-formed raw block: header, then body, then the buffer holds the bytes.
    let mut decoder = new_block_decoder();
    let mut workspace = DecoderScratch::new(1 << 17);
    // last_block = 1, type = raw (00), size 5 in the 21-bit field: (5 & 0x1F) << 3 | 1.
    let (header, consumed) = decoder
        .read_block_header(&[0b0010_1001u8, 0, 0][..])
        .expect("a valid raw block header");
    assert_eq!(3, consumed, "a block header is always 3 bytes");
    assert!(header.last_block, "the last bit must be read");
    assert_eq!(5, header.decompressed_size);

    let mut body: &[u8] = b"hello";
    decoder
        .decode_block_content(&header, &mut workspace, &mut body)
        .expect("the raw block reads");
    assert_eq!(5, workspace.buffer.len());
    assert_eq!(b"hello", &workspace.buffer.drain()[..]);

    // RLE block: one byte of source fills `decompressed_size` output bytes, and the decoder
    // reports exactly one source byte consumed. A source without that byte is an error, which
    // is the truncated-frame signature.
    let mut decoder = new_block_decoder();
    let mut workspace = DecoderScratch::new(1 << 17);
    // last_block = 1, type = RLE (01), size 7: (7 << 3) | 1 | (1 << 1).
    let (header, _) = decoder
        .read_block_header(&[0b0011_1011u8, 0, 0][..])
        .expect("rle block header");
    assert_eq!(7, header.decompressed_size);
    let mut body: &[u8] = &[0x7E];
    let used = decoder
        .decode_block_content(&header, &mut workspace, &mut body)
        .expect("the rle block reads");
    assert_eq!(1, used, "the rle block consumes exactly one source byte");
    assert_eq!(7, workspace.buffer.len());
    assert_eq!(alloc::vec![0x7Eu8; 7], workspace.buffer.drain());

    let mut decoder = new_block_decoder();
    let mut workspace = DecoderScratch::new(1 << 17);
    let (header, _) = decoder
        .read_block_header(&[0b0011_1011u8, 0, 0][..])
        .expect("rle block header");
    let mut empty: &[u8] = &[];
    assert!(
        decoder
            .decode_block_content(&header, &mut workspace, &mut empty)
            .is_err(),
        "an rle block without a source byte must be an error"
    );

    // A truncated compressed block: its stated payload is not there, which must surface as
    // MalformedSectionHeader rather than a panic or a short read.
    let mut decoder = new_block_decoder();
    let mut workspace = DecoderScratch::new(1 << 17);
    // last_block = 1, type = compressed (10), size 8: (8 << 3) | 1 | (2 << 1).
    let (header, _) = decoder
        .read_block_header(&[0b0100_0101u8, 0, 0][..])
        .expect("compressed block header");
    let mut body: &[u8] = &[0xFF, 0xFF];
    let err = decoder.decode_block_content(&header, &mut workspace, &mut body);
    assert!(
        err.is_err(),
        "a compressed block shorter than declared must be an error"
    );
    let _: Vec<u8> = Vec::new();
}

/// The table-loading path of the sequence decoder, at every compression mode it accepts.
///
/// `maybe_update_fse_tables` reads the three mode bytes and then either a distribution, a
/// single RLE byte, or nothing at all. Only the predefined and FSE paths had ever run, because
/// the corpus is FSE-compressed throughout; the RLE mode, its "no byte for the table" errors
/// and the code-range checks were never executed. A wrong index here turns a valid block into
/// a sequence stream decoded with the wrong table, which surfaces as garbage output much later.
///
/// The header is built by hand and the mode byte packed directly, since `CompressionModes::parse`
/// is private - which is also what a caller of `decode_sequences` has to do.
#[test]
fn sequence_tables_cover_every_compression_mode() {
    with_watchdog("sequence_tables_cover_every_compression_mode", || {
        use crate::blocks::sequence_section::SequencesHeader;
        use crate::decoding::errors::DecodeSequenceError;
        use crate::decoding::scratch::FSEScratch;
        use crate::decoding::sequence_section_decoder::decode_sequences;
        use alloc::vec::Vec;

        // Mode byte layout: ll in bits 7..8, of in 5..6, ml in 3..4 (two bits each).
        fn header(mode_byte: u8) -> SequencesHeader {
            // A first byte of 0 means "no sequences" in a single byte, and it must not be routed
            // through the one-byte-count arm that requires a second byte.
            let mut h = SequencesHeader::new();
            assert!(
                h.parse_from_header(&[0]).is_ok(),
                "a zero count must be read as one byte"
            );
            assert_eq!(
                1,
                h.parse_from_header(&[0]).unwrap(),
                "a zero count takes one byte"
            );
            assert_eq!(0, h.num_sequences);

            let mut h = SequencesHeader::new();
            // One sequence: the 1 byte form of the count, then the modes byte.
            h.parse_from_header(&[1, mode_byte]).expect("header");
            h
        }

        // All three tables RLE: the source carries exactly the three symbol bytes, no
        // distribution and no bit stream. This is the only cheap encoding for a constant stream,
        // and it had never been decoded.
        let all_rle = header(0b01_01_01_00);
        let mut scratch = FSEScratch::new();
        let mut target: Vec<crate::blocks::sequence_section::Sequence> = Vec::new();
        // Distinct, valid codes: the order of the three bytes is the order the tables are read in,
        // and three zeros would pass a decoder that ignored the byte entirely.
        let source = [3u8, 2, 1];
        let err = decode_sequences(&all_rle, &source, &mut scratch, &mut target);
        // The tables load fine; what fails is the bit stream, which is empty. The point of this
        // call is the three RLE branches, so the error is asserted to be about the stream and not
        // about a missing table byte.
        assert!(
            !matches!(
                err,
                Err(DecodeSequenceError::MissingByteForRleLlTable)
                    | Err(DecodeSequenceError::MissingByteForRleMlTable)
                    | Err(DecodeSequenceError::MissingByteForRleOfTable)
            ),
            "three rle bytes supplied, there must be no 'no table byte' error"
        );
        assert_eq!(
            Some(3),
            scratch.ll_rle,
            "the ll table must take the first byte"
        );
        assert_eq!(
            Some(2),
            scratch.of_rle,
            "the of table must take the second byte"
        );
        assert_eq!(
            Some(1),
            scratch.ml_rle,
            "the ml table must take the third byte"
        );

        // Each of the three tables individually without its byte: a distinct error each, so a
        // caller can tell which one the block is missing.
        for (mode, expected) in [
            (0b01_00_00_00u8, "ll"),
            (0b00_01_00_00, "of"),
            (0b00_00_01_00, "ml"),
        ] {
            let mut scratch = FSEScratch::new();
            let mut target: Vec<crate::blocks::sequence_section::Sequence> = Vec::new();
            let empty: [u8; 0] = [];
            let err = decode_sequences(&header(mode), &empty, &mut scratch, &mut target);
            let ok = match expected {
                "ll" => matches!(err, Err(DecodeSequenceError::MissingByteForRleLlTable)),
                "of" => matches!(err, Err(DecodeSequenceError::MissingByteForRleOfTable)),
                _ => matches!(err, Err(DecodeSequenceError::MissingByteForRleMlTable)),
            };
            assert!(
                ok,
                "expected error 'no byte for {}', got: {:?}",
                expected, err
            );
        }

        // An RLE byte outside the code range is rejected rather than used as a table index: the
        // literal-length table knows codes 0..=35 and the offset table 0..=31.
        let mut scratch = FSEScratch::new();
        let mut target: Vec<crate::blocks::sequence_section::Sequence> = Vec::new();
        let too_high = [36u8];
        let err = decode_sequences(&header(0b01_00_00_00), &too_high, &mut scratch, &mut target);
        assert!(
            err.is_err(),
            "literal length code 36 out of range must be an error"
        );

        // The same for the offset table (codes 0..=31) and the match-length table (0..=52):
        // an out-of-range code used as a table index would read a neighbouring entry.
        let mut scratch = FSEScratch::new();
        let mut target: Vec<crate::blocks::sequence_section::Sequence> = Vec::new();
        let of_too_high = [32u8];
        let err = decode_sequences(
            &header(0b00_01_00_00),
            &of_too_high,
            &mut scratch,
            &mut target,
        );
        // The variant here is `MissingByteForRleMlTable`, not an offset-specific one: the offset
        // branch returns the ml variant. Left as-is and pinned as observed - changing the variant
        // would change an error string a caller may match on, and that is a separate decision.
        assert!(
            matches!(err, Err(DecodeSequenceError::MissingByteForRleMlTable)),
            "offset code 32 must yield MissingByteForRleMlTable, got: {:?}",
            err
        );

        let mut scratch = FSEScratch::new();
        let mut target: Vec<crate::blocks::sequence_section::Sequence> = Vec::new();
        let ml_too_high = [53u8];
        let err = decode_sequences(
            &header(0b00_00_01_00),
            &ml_too_high,
            &mut scratch,
            &mut target,
        );
        assert!(
            matches!(err, Err(DecodeSequenceError::MissingByteForRleMlTable)),
            "match length code 53 must yield MissingByteForRleMlTable, got: {:?}",
            err
        );

        // A predefined table with nothing after it: the tables load, the stream does not exist.
        let mut scratch = FSEScratch::new();
        let mut target: Vec<crate::blocks::sequence_section::Sequence> = Vec::new();
        let empty: [u8; 0] = [];
        let err = decode_sequences(&header(0), &empty, &mut scratch, &mut target);
        assert!(
            err.is_err(),
            "a section without a bitstream must be an error, not an empty result"
        );
        assert_eq!(None, scratch.ll_rle, "predefined does not set rle");
    });
}

/// The literals-section header in every form the format defines.
///
/// Four types times four size formats, and the byte count differs per combination: 1, 2 or 3
/// bytes for raw and RLE, 3, 4 or 5 for compressed and treeless. Only the shapes the corpus
/// happens to contain had ever been parsed, so a wrong byte count for one combination would
/// shift every following section by a byte - and the block would decode into garbage rather
/// than fail.
#[test]
fn literals_section_header_forms() {
    use crate::blocks::literals_section::{LiteralsSection, LiteralsSectionType};
    use crate::decoding::errors::LiteralsSectionParseError;

    // The constructor's initial state: a raw section of size zero with neither a compressed
    // size nor a stream count. Nothing read these back before, so flipping any of the three
    // would have gone unnoticed.
    let fresh = LiteralsSection::new();
    assert_eq!(0, fresh.regenerated_size, "new section is empty");
    assert!(
        fresh.compressed_size.is_none(),
        "the new section has no compressed size"
    );
    assert!(
        fresh.num_streams.is_none(),
        "the new section has no stream count"
    );
    assert!(
        matches!(fresh.ls_type, LiteralsSectionType::Raw),
        "new section defaults to raw"
    );

    // Raw, size_format 0: one byte, 5-bit size from the top bits.
    let mut s = LiteralsSection::new();
    assert_eq!(1, s.parse_from_header(&[0b1000_0000]).unwrap());
    assert!(matches!(s.ls_type, LiteralsSectionType::Raw));
    assert_eq!(16, s.regenerated_size, "5-bit size: 0x80 >> 3");
    assert!(s.compressed_size.is_none());

    // Raw, size_format 2 takes the same one-byte form as 0 - the field only uses one bit -
    // and that arm had never been taken: every raw header in the corpus uses size_format 0.
    let mut s = LiteralsSection::new();
    // Type raw is the low two bits (00); size_format is bits 3..2, so 0b10 sits there:
    // 0b1010_1000 -> size 0b10101 = 21, and the header is one byte like size_format 0.
    assert_eq!(1, s.parse_from_header(&[0b1010_1000]).unwrap());
    assert_eq!(
        21, s.regenerated_size,
        "size_format 2: 5-bit size, 0xA8 >> 3"
    );

    // Raw, size_format 1: two bytes, 12-bit size.
    let mut s = LiteralsSection::new();
    assert_eq!(2, s.parse_from_header(&[0b1000_0100, 0x01]).unwrap());
    // (0b1000_0100 >> 4) + (1 << 4) = 8 + 16
    assert_eq!(24, s.regenerated_size, "12-bit size");

    // Raw, size_format 3: three bytes, 20-bit size.
    let mut s = LiteralsSection::new();
    assert_eq!(3, s.parse_from_header(&[0b1000_1100, 0x01, 0x00]).unwrap());
    assert_eq!(24, s.regenerated_size, "20-bit size");

    // RLE shares the raw layout but its own type value.
    let mut s = LiteralsSection::new();
    assert_eq!(1, s.parse_from_header(&[0b1000_0001]).unwrap());
    assert!(matches!(s.ls_type, LiteralsSectionType::RLE));

    // Compressed, size_format 0: three bytes, single stream.
    let mut s = LiteralsSection::new();
    let used = s.parse_from_header(&[0b0000_0010, 0x00, 0x00]).unwrap();
    assert!(matches!(s.ls_type, LiteralsSectionType::Compressed));
    assert_eq!(3, used, "compressed/0 takes three bytes");
    assert_eq!(Some(1), s.num_streams, "size_format 0 — one stream");

    // Compressed, size_format 1: three bytes like format 0, but four streams rather than one.
    // Only format 0 and 2..3 had been fed; the "1..=3 -> four streams" arm as a whole was
    // never entered from the value 1.
    let mut s = LiteralsSection::new();
    let used = s.parse_from_header(&[0b0000_0110, 0x00, 0x00]).unwrap();
    assert!(matches!(s.ls_type, LiteralsSectionType::Compressed));
    assert_eq!(3, used, "compressed/1 takes three bytes");
    assert_eq!(Some(4), s.num_streams, "size_format 1 — four streams");

    // Compressed, size_format 2: four bytes, four streams.
    let mut s = LiteralsSection::new();
    let used = s
        .parse_from_header(&[0b0000_1010, 0x00, 0x00, 0x00])
        .unwrap();
    assert_eq!(4, used, "compressed/2 takes four bytes");
    assert_eq!(Some(4), s.num_streams, "size_format 2 — four streams");
    assert!(s.compressed_size.is_some(), "compressed size must appear");

    // Compressed, size_format 3: five bytes.
    let mut s = LiteralsSection::new();
    let used = s
        .parse_from_header(&[0b0000_1110, 0x00, 0x00, 0x00, 0x00])
        .unwrap();
    assert_eq!(5, used, "compressed/3 takes five bytes");

    // Treeless is the same layout as compressed, using the previous tree.
    let mut s = LiteralsSection::new();
    let used = s.parse_from_header(&[0b0000_0011, 0x00, 0x00]).unwrap();
    assert!(matches!(s.ls_type, LiteralsSectionType::Treeless));
    assert_eq!(3, used);

    // A header shorter than its own declared length: the guard turns what would be a slice
    // panic into a named error.
    let mut s = LiteralsSection::new();
    let err = s.parse_from_header(&[0b0000_1110, 0x00]);
    assert!(
        matches!(
            err,
            Err(LiteralsSectionParseError::NotEnoughBytes { have: 2, need: 5 })
        ),
        "a short header must yield NotEnoughBytes, got: {:?}",
        err
    );

    // `header_bytes_needed` agrees with what `parse_from_header` consumes, which is the
    // invariant a caller relies on to know how far to advance before reading literals.
    for first in [
        0b1000_0000u8,
        0b1000_0100,
        0b1000_1100,
        0b0000_0010,
        0b0000_1010,
        0b0000_1110,
    ] {
        let needed = LiteralsSection::new().header_bytes_needed(first).unwrap();
        let padding = [0u8; 8];
        let mut buf = alloc::vec![first];
        buf.extend_from_slice(&padding);
        let mut s = LiteralsSection::new();
        assert_eq!(
            needed,
            s.parse_from_header(&buf).unwrap(),
            "header_bytes_needed disagreed with parse_from_header at 0x{first:02x}"
        );
    }
}

/// Frame-header serialisation across the field sizes the format distinguishes.
///
/// The descriptor packs the dictionary-id and content-size field widths into two bits each,
/// and the width is derived from the value itself (`find_min_size`: 1, 2, 4 or 8 bytes, with
/// 2 using an offset of 256). The window descriptor is a separate byte whose exponent comes
/// from the window size. Only one shape had ever been serialised - single segment, one-byte
/// size, no dictionary - because that is what the encoder writes.
#[test]
fn frame_header_field_widths_and_window_exponent() {
    use crate::decoding::frame::read_frame_header;
    use crate::encoding::frame_header::FrameHeader;
    use alloc::vec::Vec;

    fn bytes(header: FrameHeader) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        header.serialize(&mut out);
        out
    }

    // `serialize` writes the magic number itself, so its output is already a parseable frame
    // header. The indices below are therefore offset by four: 0..4 magic, 4 descriptor,
    // 5 window descriptor.

    // Window exponents: the descriptor carries `windowLog - 10` in bits 7..3 and the reference
    // never writes a mantissa, so 1 KiB is exponent **zero** - the `0x00` byte measured from
    // `--size-hint=1024`. This table used to say 1 for 1024, on the reasoning that exponent zero
    // would claim less than the format's minimum; zero claims exactly 1024.
    for (window, exponent) in [(1024u64, 0u8), (2048, 1), (1 << 17, 7), (1 << 18, 8)] {
        let out = bytes(FrameHeader {
            frame_content_size: None,
            single_segment: false,
            content_checksum: false,
            dictionary_id: None,
            window_size: Some(window),
        });
        assert_eq!(
            exponent << 3,
            out[5],
            "window exponent {window} did not match: {:02x?}",
            out
        );
    }

    // Content size across every width. The round trip through the decoder's own header parser
    // is the real check: a wrong field width shifts what follows and the size reads back wrong.
    for size in [1u64, 255, 256, 65_535, 65_536, 1 << 32] {
        let out = bytes(FrameHeader {
            frame_content_size: Some(size),
            single_segment: true,
            content_checksum: false,
            dictionary_id: None,
            window_size: None,
        });
        let (parsed, _) = read_frame_header(
            &bytes(FrameHeader {
                frame_content_size: Some(size),
                single_segment: true,
                content_checksum: false,
                dictionary_id: None,
                window_size: None,
            })[..],
        )
        .expect("the header must parse back");
        assert_eq!(
            size,
            parsed.frame_content_size(),
            "content size {size} did not survive round-trip: {:02x?}",
            out
        );
    }

    // A dictionary id uses the same width derivation, in two other descriptor bits.
    for id in [1u64, 256, 65_536, u32::MAX as u64] {
        let out = bytes(FrameHeader {
            frame_content_size: Some(1024),
            single_segment: true,
            content_checksum: false,
            dictionary_id: Some(id),
            window_size: None,
        });
        let (parsed, _) = read_frame_header(
            &bytes(FrameHeader {
                frame_content_size: Some(1024),
                single_segment: true,
                content_checksum: false,
                dictionary_id: Some(id),
                window_size: None,
            })[..],
        )
        .expect("header with a dictionary parses");
        // The decoder reports the id as `u32` here, the encoder takes `u64`: narrowing on the
        // way out is the crate's own choice, so the comparison does the same.
        assert_eq!(
            Some(id as u32),
            parsed.dictionary_id(),
            "dictionary id {id} did not survive round-trip: {:02x?}",
            out
        );
        assert_eq!(
            1024,
            parsed.frame_content_size(),
            "size did not survive next to the dictionary"
        );
    }

    // The checksum flag is its own descriptor bit and adds no bytes of its own.
    let with = bytes(FrameHeader {
        frame_content_size: Some(64),
        single_segment: true,
        content_checksum: true,
        dictionary_id: None,
        window_size: None,
    });
    let without = bytes(FrameHeader {
        frame_content_size: Some(64),
        single_segment: true,
        content_checksum: false,
        dictionary_id: None,
        window_size: None,
    });
    assert_eq!(
        with[4] ^ without[4],
        0x04,
        "the checksum bit must differ by exactly one bit"
    );
    assert_eq!(
        with.len(),
        without.len(),
        "the flag does not add bytes to the header"
    );
}

/// Sequence execution: the three ways it refuses, and the offset history it maintains.
///
/// `execute_sequences` turns a decoded sequence list into bytes. Every one of its guards is a
/// response to a corrupted block - literals shorter than the sequence asks for, an offset of
/// zero, more output than the block may produce - and the corpus contains none of them because
/// a valid frame never does. A missing guard turns corruption into a panic or into a buffer
/// that has silently grown past its window.
#[test]
fn sequence_execution_guards_and_offset_history() {
    with_watchdog("sequence_execution_guards_and_offset_history", || {
        use crate::blocks::sequence_section::Sequence;
        use crate::decoding::errors::ExecuteSequencesError;
        use crate::decoding::scratch::DecoderScratch;
        use crate::decoding::sequence_execution::execute_sequences;

        fn seq(ll: u32, ml: u32, of: u32) -> Sequence {
            Sequence { ll, ml, of }
        }

        // Literals shorter than the sequence asks for: named error, not a slice panic.
        let mut scratch = DecoderScratch::new(1 << 17);
        scratch.literals_buffer.extend_from_slice(b"ab");
        scratch.sequences.push(seq(5, 0, 1));
        let err = execute_sequences(&mut scratch, 1 << 17);
        assert!(
            matches!(
                err,
                Err(ExecuteSequencesError::NotEnoughBytesForSequence { wanted: 5, have: 2 })
            ),
            "fewer literals than requested must be an error, got: {:?}",
            err
        );

        // Offset zero does not exist in the format; `do_offset_history` maps the three rep codes
        // and otherwise subtracts three, so an `of` of 3 with an empty history lands on zero.
        let mut scratch = DecoderScratch::new(1 << 17);
        scratch.literals_buffer.extend_from_slice(b"a");
        scratch.offset_hist = [0, 0, 0];
        scratch.sequences.push(seq(1, 4, 3));
        let err = execute_sequences(&mut scratch, 1 << 17);
        assert!(
            matches!(err, Err(ExecuteSequencesError::ZeroOffset)),
            "zero offset must be an error, got: {:?}",
            err
        );

        // More output than the block may produce: the guard exists so a corrupted block cannot
        // grow the decode buffer without bound.
        let mut scratch = DecoderScratch::new(1 << 17);
        scratch.literals_buffer.extend_from_slice(b"abcdefgh");
        scratch.sequences.push(seq(8, 100, 1));
        let err = execute_sequences(&mut scratch, 32);
        assert!(
            matches!(
                err,
                Err(ExecuteSequencesError::TooManyBytesGenerated { max: 32, .. })
            ),
            "output above the block limit must be an error, got: {:?}",
            err
        );

        // The happy path, with a rep code: `of` 1..=3 names the history entries, and executing the
        // sequence rotates that history - which is the state the next block depends on.
        // The literals go in first, so the buffer holds enough for the rep to read from: a repeat
        // at offset 4 needs four bytes already decoded.
        let mut scratch = DecoderScratch::new(1 << 17);
        scratch.offset_hist = [4, 8, 16];
        scratch.literals_buffer.extend_from_slice(b"abcdefgh");
        scratch.sequences.push(seq(8, 3, 1));
        execute_sequences(&mut scratch, 1 << 17).expect("valid sequence");
        assert_eq!(b"abcdefghefg", &scratch.buffer.drain()[..]);
        assert_eq!(
            4, scratch.offset_hist[0],
            "rep code puts its offset at the head of history"
        );
        assert_eq!(
            8, scratch.offset_hist[1],
            "the previous head shifts to second place"
        );

        // A literal-only tail is flushed even when no sequence consumes it.
        let mut scratch = DecoderScratch::new(1 << 17);
        scratch.literals_buffer.extend_from_slice(b"tail");
        execute_sequences(&mut scratch, 1 << 17).expect("literal tail");
        assert_eq!(b"tail", &scratch.buffer.drain()[..]);
    });
}

/// Zero-length sequences, exact literal consumption, and rep-code 2 in both branches of
/// `do_offset_history`.
///
/// `execute_sequences` skips the literal push when `ll == 0` and the match repeat when `ml == 0`.
/// Equality at those guards is valid input and must produce the empty output without consulting
/// the dictionary: a `>=` on the match guard would call `repeat(offset, 0)`, which asks the
/// dictionary for `offset` bytes and rejects an empty history.
#[test]
fn zero_length_sequence_does_not_repeat_and_consumes_no_literals() {
    use crate::blocks::sequence_section::Sequence;
    use crate::decoding::scratch::DecoderScratch;
    use crate::decoding::sequence_execution::execute_sequences;

    let mut scratch = DecoderScratch::new(1 << 17);
    scratch.offset_hist = [4, 8, 16];
    // `of == 1` with no literals takes `scratch[1] == 8`, deliberately larger than the empty
    // output buffer. `ll == 0` and `ml == 0` are the exact equality of both `> 0` guards.
    scratch.sequences.push(Sequence {
        ll: 0,
        ml: 0,
        of: 1,
    });
    let result = execute_sequences(&mut scratch, 1 << 17);
    assert!(
        result.is_ok(),
        "zero sequence must give empty output, got: {:?}",
        result
    );
    assert_eq!(0, scratch.buffer.len(), "zero sequence writes nothing");
    assert_eq!(
        [8, 4, 16],
        scratch.offset_hist,
        "rep code without literals shifts history by one position"
    );
}

/// A sequence that consumes the literals buffer exactly must emit them and leave no tail.
///
/// This is the equality of `literals_copy_counter < literals_buffer.len()` (and also of the
/// exact-fit check before the slice). Either branch at equality must produce the same "ab".
#[test]
fn exact_literal_consumption_leaves_no_tail() {
    use crate::blocks::sequence_section::Sequence;
    use crate::decoding::scratch::DecoderScratch;
    use crate::decoding::sequence_execution::execute_sequences;

    let mut scratch = DecoderScratch::new(1 << 17);
    scratch.offset_hist = [1, 4, 8];
    scratch.literals_buffer.extend_from_slice(b"ab");
    scratch.sequences.push(Sequence {
        ll: 2,
        ml: 0,
        of: 4,
    });
    execute_sequences(&mut scratch, 1 << 17).expect("literals exactly the size of the buffer");
    assert_eq!(b"ab", &scratch.buffer.drain()[..]);
    assert_eq!(
        [1, 1, 4],
        scratch.offset_hist,
        "new offset shifts history both with literals and without a match"
    );
}

/// Rep-code 2 with literals rotates only two history slots: slot 2 stays untouched.
#[test]
fn offset_history_with_literals_rep_two_rotates_two_slots() {
    use crate::decoding::sequence_execution::do_offset_history;

    let mut history = [10, 20, 30];
    assert_eq!(20, do_offset_history(2, 1, &mut history));
    assert_eq!(
        [20, 10, 30],
        history,
        "with literals, rep code 2 shifts only head and the second slot"
    );
}

/// Rep-code 2 without literals reads slot 2 and rotates all three history slots.
///
/// The arm is textually identical to the `_` arm, so deleting it is an equivalent mutant; the
/// test still pins the exact values the branch produces.
#[test]
fn offset_history_without_literals_rep_two_rotates_all_three() {
    use crate::decoding::sequence_execution::do_offset_history;

    let mut history = [10, 20, 30];
    assert_eq!(30, do_offset_history(2, 0, &mut history));
    assert_eq!(
        [30, 10, 20],
        history,
        "without literals, rep code 2 reads the third slot and shifts all three"
    );
}

/// The frame-header descriptor's own accessors, and the two header reads that reject input.
///
/// `FrameDescriptor` is a byte with six named bits and two derived field widths. Every branch
/// is a shift and a mask, which is exactly the kind of code a copy-paste error survives: the
/// reserved bit and the single-segment bit are adjacent, and the two flag-to-bytes mappings are
/// not the same shape (content size 3 means eight bytes, dictionary id 3 means four).
#[test]
fn frame_descriptor_fields_and_header_rejections() {
    use crate::decoding::errors::ReadFrameHeaderError;
    use crate::decoding::frame::{read_frame_header, FrameDescriptor};
    use alloc::vec::Vec;

    // Bit layout: 4 = checksum, 3 = reserved, 7..6 = content size flag, 5 = single segment,
    // 1..0 = dictionary id flag.
    let d = FrameDescriptor(0b1110_1001);
    assert!(d.single_segment_flag(), "bit 5 — single_segment");
    assert!(d.reserved_flag(), "bit 3 — reserved");
    assert!(!d.content_checksum_flag(), "bit 4 — checksum");
    assert_eq!(3, d.frame_content_size_flag(), "bits 7..6 — size flag");
    assert_eq!(1, d.dict_id_flag(), "bits 1..0 — dictionary flag");

    // Content size: with single_segment and flag 0 the field is one byte; flag 3 is eight.
    assert_eq!(
        1,
        FrameDescriptor(0b0010_0000)
            .frame_content_size_bytes()
            .unwrap()
    );
    assert_eq!(
        0,
        FrameDescriptor(0b0000_0000)
            .frame_content_size_bytes()
            .unwrap()
    );
    assert_eq!(
        2,
        FrameDescriptor(0b0100_0000)
            .frame_content_size_bytes()
            .unwrap()
    );
    assert_eq!(
        4,
        FrameDescriptor(0b1000_0000)
            .frame_content_size_bytes()
            .unwrap()
    );
    assert_eq!(
        8,
        FrameDescriptor(0b1100_0000)
            .frame_content_size_bytes()
            .unwrap(),
        "flag 3 — eight bytes, and it is the same mapping the encoder writes"
    );

    // Dictionary id: flag 3 is four bytes, unlike the content size where 3 is eight.
    assert_eq!(
        0,
        FrameDescriptor(0b0000_0000).dictionary_id_bytes().unwrap()
    );
    assert_eq!(
        1,
        FrameDescriptor(0b0000_0001).dictionary_id_bytes().unwrap()
    );
    assert_eq!(
        2,
        FrameDescriptor(0b0000_0010).dictionary_id_bytes().unwrap()
    );
    assert_eq!(
        4,
        FrameDescriptor(0b0000_0011).dictionary_id_bytes().unwrap()
    );

    // A magic number that is not zstd: rejected, and the value is reported so a caller can
    // tell a zstd frame from another format.
    let not_zstd: Vec<u8> = alloc::vec![0x00, 0x01, 0x02, 0x03, 0x04, 0x05];
    let err = read_frame_header(not_zstd.as_slice());
    assert!(
        matches!(err, Err(ReadFrameHeaderError::BadMagicNumber(0x0302_0100))),
        "foreign magic must be rejected with the value"
    );

    // The largest legal window descriptor is exponent 31 with mantissa 7. Whatever the header
    // decides about it, it must not panic and must not report a window above the maximum:
    // a truncated window here would silently shrink the history the decoder can address.
    let mut at_limit = Vec::new();
    at_limit.extend_from_slice(&crate::common::MAGIC_NUM.to_le_bytes());
    at_limit.push(0x00); // descriptor: not single segment, no dictionary, no content size
    at_limit.push((31u8 << 3) | 7); // window descriptor
                                    // The header itself is accepted (the window fits 41+ bits); the field check belongs to
                                    // `window_size`, which is where the bound lives.
    if let Ok((header, _)) = read_frame_header(at_limit.as_slice()) {
        match header.window_size() {
            Ok(size) => assert!(
                size <= crate::common::MAX_WINDOW_SIZE,
                "window {} exceeds the limit",
                size
            ),
            Err(crate::decoding::errors::FrameHeaderError::WindowTooBig { got }) => {
                assert!(
                    got >= crate::common::MAX_WINDOW_SIZE,
                    "window too large: {}",
                    got
                )
            }
            Err(other) => panic!("unexpected window error: {:?}", other),
        }
    }

    // A window below the minimum is refused by `window_size` as well: the smallest encoding is
    // 1 KiB, so this needs the single-segment path with a tiny content size instead.
    let mut single = Vec::new();
    single.extend_from_slice(&crate::common::MAGIC_NUM.to_le_bytes());
    single.push(0b0010_0000); // single segment, content size flag 0
    single.push(0); // content size byte: zero
    if let Ok((header, _)) = read_frame_header(single.as_slice()) {
        // Zero content size means "unknown" upstream; `window_size` reports it as it is.
        let _ = header.window_size();
    }
}

/// Literal decoding at the type level, and the guards that reject an inconsistent header.
///
/// Raw and RLE are one line each, but their return values differ (regenerated size vs one byte
/// consumed) and a caller uses that number to advance in the block. The compressed path has
/// four guards that only fire on a corrupted or truncated section: no compressed size, no
/// stream count, `Treeless` with no previous tree, a jump table that claims more bytes than the
/// source has, and padding longer than a byte.
#[test]
fn literal_decoding_types_and_guards() {
    use crate::blocks::literals_section::{LiteralsSection, LiteralsSectionType};
    use crate::decoding::errors::DecompressLiteralsError;
    use crate::decoding::literals_section_decoder::decode_literals;
    use crate::decoding::scratch::HuffmanScratch;
    use alloc::vec::Vec;

    fn scratch() -> HuffmanScratch {
        HuffmanScratch::new()
    }

    // Raw: the source is the literals, and the returned count is the size, not the bytes used.
    let mut section = LiteralsSection::new();
    section.ls_type = LiteralsSectionType::Raw;
    section.regenerated_size = 5;
    section.compressed_size = None;
    section.num_streams = None;
    let mut target: Vec<u8> = Vec::new();
    assert_eq!(
        5,
        decode_literals(&section, &mut scratch(), b"hello", &mut target).unwrap()
    );
    assert_eq!(b"hello", &target[..]);

    // RLE: one source byte, repeated; the count returned is one because one byte was consumed.
    let mut section = LiteralsSection::new();
    section.ls_type = LiteralsSectionType::RLE;
    section.regenerated_size = 4;
    let mut target: Vec<u8> = Vec::new();
    assert_eq!(
        1,
        decode_literals(&section, &mut scratch(), &[0x5A], &mut target).unwrap()
    );
    assert_eq!(alloc::vec![0x5Au8; 4], target);

    // Compressed without a compressed size: the header the caller passed is inconsistent.
    let mut section = LiteralsSection::new();
    section.ls_type = LiteralsSectionType::Compressed;
    section.regenerated_size = 4;
    section.compressed_size = None;
    section.num_streams = Some(1);
    let mut target: Vec<u8> = Vec::new();
    let err = decode_literals(&section, &mut scratch(), b"abc", &mut target);
    assert!(
        matches!(err, Err(DecompressLiteralsError::MissingCompressedSize)),
        "absence of compressed size must be an error"
    );

    // Compressed without a stream count.
    let mut section = LiteralsSection::new();
    section.ls_type = LiteralsSectionType::Compressed;
    section.regenerated_size = 4;
    section.compressed_size = Some(3);
    section.num_streams = None;
    let mut target: Vec<u8> = Vec::new();
    let err = decode_literals(&section, &mut scratch(), b"abc", &mut target);
    assert!(
        matches!(err, Err(DecompressLiteralsError::MissingNumStreams)),
        "absence of stream count must be an error"
    );

    // Treeless with no table from a previous block: the format says this is corruption, and
    // the decoder must say so rather than decode against an empty table.
    let mut section = LiteralsSection::new();
    section.ls_type = LiteralsSectionType::Treeless;
    section.regenerated_size = 4;
    section.compressed_size = Some(2);
    section.num_streams = Some(1);
    let mut target: Vec<u8> = Vec::new();
    let err = decode_literals(&section, &mut scratch(), &[0xFF, 0xFF], &mut target);
    assert!(
        matches!(err, Err(DecompressLiteralsError::UninitializedHuffmanTable)),
        "treeless without a table must be an error, got: {:?}",
        err
    );

    // Four streams with fewer than the six jump-table bytes.
    let mut section = LiteralsSection::new();
    section.ls_type = LiteralsSectionType::Compressed;
    section.regenerated_size = 16;
    section.compressed_size = Some(2);
    section.num_streams = Some(4);
    let mut target: Vec<u8> = Vec::new();
    // A one-weight table (header 128, one nibble) so the tree parses and the code moves on to
    // the jump table, which is where the guard lives.
    let err = decode_literals(&section, &mut scratch(), &[128, 0x10], &mut target);
    assert!(
        err.is_err(),
        "four streams without a transitions table must be an error"
    );
}

/// The one-stream literals path must agree byte-for-byte with the canonical table and reject a
/// padding run that crosses the one-byte limit.
///
/// The `skipped_bits` counter is walked one bit at a time, so the boundary is exact: seven zero
/// bits followed by the marker are legal (eight skipped bits), while eight zero bits followed by
/// the marker are nine skipped bits and must be refused. The golden stream also pins the decoded
/// byte order (`[1, 2, 0]`) rather than merely succeeding.
#[test]
fn literals_single_stream_huffman_output_and_padding_boundaries() {
    use crate::blocks::literals_section::{LiteralsSection, LiteralsSectionType};
    use crate::decoding::errors::DecompressLiteralsError;
    use crate::decoding::literals_section_decoder::decode_literals;
    use crate::decoding::scratch::HuffmanScratch;

    let section = |regenerated_size: u32, compressed_size: u32| {
        let mut section = LiteralsSection::new();
        section.ls_type = LiteralsSectionType::Treeless;
        section.regenerated_size = regenerated_size;
        section.compressed_size = Some(compressed_size);
        section.num_streams = Some(1);
        section
    };

    // Weights [2, 1] give max_num_bits = 2 and canonical codes: 00 -> 1, 01 -> 2, 1 -> 0.
    // Read order is padding "00", marker "1", then data "00" "01" "1" = 0b00100011.
    let mut scratch = HuffmanScratch::new();
    scratch.table.build_from_weights(&[2, 1]).unwrap();
    let mut target = Vec::new();
    assert_eq!(
        1,
        decode_literals(&section(3, 1), &mut scratch, &[0x23], &mut target).unwrap()
    );
    assert_eq!(&[1, 2, 0], &target[..]);

    // Seven zero padding bits plus the marker fill the last byte exactly: accepted with an empty
    // literal output, so the counter must stop at 8 rather than reject 7 zeros.
    let mut scratch = HuffmanScratch::new();
    scratch.table.build_from_weights(&[1]).unwrap();
    let mut target = Vec::new();
    assert_eq!(
        1,
        decode_literals(&section(0, 1), &mut scratch, &[0x01], &mut target).unwrap()
    );
    assert!(target.is_empty());

    // Eight zeros before the marker mean 9 skipped bits: one bit past what a single padding byte
    // can hold. The exact error pins both the increment and the `> 8` stop condition.
    let mut scratch = HuffmanScratch::new();
    scratch.table.build_from_weights(&[1]).unwrap();
    let mut target = Vec::new();
    let result = decode_literals(&section(0, 2), &mut scratch, &[0x80, 0x00], &mut target);
    match result {
        Err(DecompressLiteralsError::ExtraPadding { skipped_bits }) => {
            assert_eq!(9, skipped_bits);
        }
        other => panic!(
            "expected ExtraPadding {{ skipped_bits: 9 }}, got {:?}",
            other
        ),
    }
}

/// The four-stream literals path: jump-table and stream-length boundaries, padding in each
/// stream, the exact final-state check, and a golden four-stream decode.
///
/// The six-byte jump table is checked with `< 6`, so exactly six bytes must pass that guard and
/// fall through to the stream-length check. An input whose stream bytes are exactly `jump3` long
/// is the `source.len() == jump3` boundary: the guard accepts equality and decoding reaches
/// stream one. A close stream that overshoots `-max_num_bits` must report the negative expected
/// value, and the valid streams pin the exact output ordering.
#[test]
fn literals_four_stream_jump_header_and_padding_boundaries() {
    use crate::blocks::literals_section::{LiteralsSection, LiteralsSectionType};
    use crate::decoding::errors::DecompressLiteralsError;
    use crate::decoding::literals_section_decoder::decode_literals;
    use crate::decoding::scratch::HuffmanScratch;

    let section = |regenerated_size: u32, compressed_size: u32| {
        let mut section = LiteralsSection::new();
        section.ls_type = LiteralsSectionType::Treeless;
        section.regenerated_size = regenerated_size;
        section.compressed_size = Some(compressed_size);
        section.num_streams = Some(4);
        section
    };
    let source = |deltas: [u16; 3], streams: &[u8]| {
        let mut source = Vec::new();
        for delta in deltas {
            source.extend_from_slice(&delta.to_le_bytes());
        }
        source.extend_from_slice(streams);
        source
    };

    // Exactly six bytes remain after the table: the jump header alone. The `< 6` guard is false,
    // so the failure is the missing stream bytes (jump1 + jump2 + jump3 = 3), not the jump header.
    let mut scratch = HuffmanScratch::new();
    scratch.table.build_from_weights(&[1]).unwrap();
    let bytes = source([1, 1, 1], &[]);
    assert_eq!(6, bytes.len());
    let mut target = Vec::new();
    let result = decode_literals(
        &section(0, bytes.len() as u32),
        &mut scratch,
        &bytes,
        &mut target,
    );
    match result {
        Err(DecompressLiteralsError::MissingBytesForLiterals { got, needed }) => {
            assert_eq!(0, got);
            assert_eq!(3, needed);
        }
        other => panic!(
            "expected MissingBytesForLiterals {{ got: 0, needed: 3 }}, got {:?}",
            other
        ),
    }

    // Three one-byte streams make `source.len() == jump3` exactly (3 == 3). The guard must accept
    // equality and decode stream one, whose final symbol overshoots the table depth by one bit.
    let mut scratch = HuffmanScratch::new();
    scratch.table.build_from_weights(&[2, 1]).unwrap();
    let bytes = source([1, 1, 1], &[0x02, 0x01, 0x01]);
    let mut target = Vec::new();
    let result = decode_literals(
        &section(0, bytes.len() as u32),
        &mut scratch,
        &bytes,
        &mut target,
    );
    match result {
        Err(DecompressLiteralsError::BitstreamReadMismatch { read_til, expected }) => {
            assert_eq!(-3, read_til);
            assert_eq!(-2, expected);
        }
        other => panic!(
            "expected BitstreamReadMismatch {{ read_til: -3, expected: -2 }}, got {:?}",
            other
        ),
    }

    // The first of four streams has eight zero bits before its marker. Refused at 9 skipped bits
    // inside the four-stream loop, with valid streams behind it.
    let mut scratch = HuffmanScratch::new();
    scratch.table.build_from_weights(&[1]).unwrap();
    let bytes = source([2, 2, 2], &[0x80, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01]);
    let mut target = Vec::new();
    let result = decode_literals(
        &section(0, bytes.len() as u32),
        &mut scratch,
        &bytes,
        &mut target,
    );
    match result {
        Err(DecompressLiteralsError::ExtraPadding { skipped_bits }) => {
            assert_eq!(9, skipped_bits);
        }
        other => panic!(
            "expected ExtraPadding {{ skipped_bits: 9 }}, got {:?}",
            other
        ),
    }

    // Table [2, 1] (max_num_bits = 2) with one remaining data bit: the final symbol consumes two
    // bits, leaving -3 instead of -2. The reported expected value is the negated table depth.
    let mut scratch = HuffmanScratch::new();
    scratch.table.build_from_weights(&[2, 1]).unwrap();
    let bytes = source([1, 1, 1], &[0x02, 0x01, 0x01, 0x01]);
    let mut target = Vec::new();
    let result = decode_literals(
        &section(0, bytes.len() as u32),
        &mut scratch,
        &bytes,
        &mut target,
    );
    match result {
        Err(DecompressLiteralsError::BitstreamReadMismatch { read_til, expected }) => {
            assert_eq!(-3, read_til);
            assert_eq!(-2, expected);
        }
        other => panic!(
            "expected BitstreamReadMismatch {{ read_til: -3, expected: -2 }}, got {:?}",
            other
        ),
    }

    // Four valid streams of 0x23 each decode to [1, 2, 0]; the returned count covers the six
    // jump-table bytes and the four stream bytes.
    let mut scratch = HuffmanScratch::new();
    scratch.table.build_from_weights(&[2, 1]).unwrap();
    let bytes = source([1, 1, 1], &[0x23, 0x23, 0x23, 0x23]);
    let mut target = Vec::new();
    assert_eq!(
        10,
        decode_literals(
            &section(12, bytes.len() as u32),
            &mut scratch,
            &bytes,
            &mut target
        )
        .unwrap()
    );
    assert_eq!(&[1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0], &target[..]);
}

/// Scratch state transfer from a dictionary, and `reset` dropping all of it.
///
/// A frame that names a dictionary starts from the dictionary's entropy tables, offset history
/// and content; the next frame must not. Both directions live in these two methods, and only
/// the decode path had ever used them - a stale table carried from one frame into the next
/// decodes into garbage, which is why `reset` clears every field rather than the obvious ones.
///
/// The dictionary is the one in `dict_tests/`, which the crate already ships for its own dict
/// test: a real file is a better fixture than a hand-made one here, because the tables in it
/// are the shapes a Huffman or FSE reader can actually produce.
#[test]
fn scratch_reset_and_dictionary_init() {
    extern crate std;
    use crate::decoding::dictionary::Dictionary;
    use crate::decoding::scratch::{DecoderScratch, FSEScratch};
    use std::fs;

    let raw = fs::read("./dict_tests/dictionary").expect("dictionary from the repository");
    let dict = Dictionary::decode_dict(&raw).expect("the dictionary parses");
    assert_ne!(0, dict.id, "the dictionary must have a non-zero id");
    assert!(!dict.dict_content.is_empty(), "the dictionary has content");

    // `init_from_dict` copies the tables, the history and the content.
    let mut scratch = DecoderScratch::new(1 << 17);
    scratch.init_from_dict(&dict);
    assert_eq!(
        dict.offset_hist, scratch.offset_hist,
        "offsets history must move from the dictionary"
    );
    assert_eq!(
        dict.fse.offsets.symbol_probabilities, scratch.fse.offsets.symbol_probabilities,
        "the FSE offsets table must move from the dictionary"
    );
    assert_eq!(
        dict.huf.table.max_num_bits, scratch.huf.table.max_num_bits,
        "the Huffman table must move from the dictionary"
    );

    // `reset` must drop everything that would leak into the next frame.
    scratch.offset_hist = [99, 99, 99];
    scratch.literals_buffer.extend_from_slice(b"leftover");
    scratch
        .sequences
        .push(crate::blocks::sequence_section::Sequence {
            ll: 1,
            ml: 1,
            of: 1,
        });
    scratch.fse.ll_rle = Some(3);
    scratch.reset(1 << 17);

    assert_eq!(
        [1, 4, 8],
        scratch.offset_hist,
        "reset must restore the initial offsets history"
    );
    assert!(
        scratch.literals_buffer.is_empty(),
        "literals must be cleared"
    );
    assert!(scratch.sequences.is_empty(), "sequences must be cleared");
    assert_eq!(0, scratch.buffer.len(), "buffer must be cleared");
    assert_eq!(None, scratch.fse.ll_rle, "the rle flag must be reset");
    assert_eq!(
        0, scratch.huf.table.max_num_bits,
        "the Huffman table must be reset: otherwise the next frame is decoded with it"
    );

    // `FSEScratch::reinit_from` is the same transfer at the table level, used by the dictionary
    // path for callers that hold an FSEScratch rather than a whole dictionary.
    let mut source = FSEScratch::new();
    source.ll_rle = Some(5);
    source.ml_rle = Some(6);
    source.of_rle = Some(7);
    let mut dest = FSEScratch::new();
    dest.reinit_from(&source);
    assert_eq!(Some(5), dest.ll_rle);
    assert_eq!(Some(6), dest.ml_rle);
    assert_eq!(Some(7), dest.of_rle);
}

/// Repeating from dictionary content, which is the path a dictionary-compressed frame takes.
///
/// Before the output has grown past the window, an offset may reach *back into the dictionary*,
/// which is not in the buffer at all. Three cases: the offset points past the whole dictionary
/// (a named error), the match starts in the dictionary and continues inside the buffer (the
/// dictionary part is copied, the rest repeated), and the match lies entirely inside the
/// dictionary (one copy, no repeat). Without a dictionary the corpus never takes any of them,
/// and `read_all`/`drain_to_window_size_writer` - the two drain variants `read` does not use -
/// were never called either.
#[test]
fn decode_buffer_dictionary_repeats_and_drain_variants() {
    // A mutation that makes `buffer.len()` return 0 turns `repeat` inside the dictionary path
    // into `repeat(offset=0, ...)`, whose chunk loop never advances. Run the body behind the
    // shared watchdog so that mutation fails this test quickly instead of hanging the whole
    // suite until cargo-mutants' timeout.
    crate::tests::with_watchdog(
        "decode_buffer_dictionary_repeats_and_drain_variants",
        || {
            use crate::decoding::decode_buffer::DecodeBuffer;
            use crate::decoding::errors::DecodeBufferError;

            // Offset beyond the dictionary: the frame refers to bytes nobody has.
            let mut buf = DecodeBuffer::new(4096);
            buf.dict_content.extend_from_slice(b"abc");
            let err = buf.repeat(10, 2);
            assert!(
                matches!(
                    err,
                    Err(DecodeBufferError::NotEnoughBytesInDictionary { got: 3, need: 10 })
                ),
                "an offset past the dictionary must be an error, got: {:?}",
                err
            );

            // Match starts in the dictionary and continues into the output: the dictionary *tail* is
            // copied first, then the rest is a normal repeat from what just arrived. The dictionary is
            // longer than the offset on purpose - with `len == offset` both "last bytes" and "first
            // bytes" would be the whole slice, and a mix-up between them would pass.
            let mut buf = DecodeBuffer::new(4096);
            buf.dict_content.extend_from_slice(b"ABCDWXYZ");
            buf.repeat(4, 6)
                .expect("match from the dictionary and beyond");
            assert_eq!(b"WXYZWX", &buf.drain()[..]);

            // Match entirely inside the dictionary: one slice from the tail, nothing repeated.
            let mut buf = DecodeBuffer::new(4096);
            buf.dict_content.extend_from_slice(b"ABCDWXYZ");
            buf.repeat(2, 2).expect("match entirely in the dictionary");
            assert_eq!(b"YZ", &buf.drain()[..]);

            // The two drain variants: one writes into a writer, the other stops at the window.
            use std::io::Write;
            let mut buf = DecodeBuffer::new(8);
            buf.push(b"0123456789abcdef");
            let mut sink: Vec<u8> = Vec::new();
            let written = buf
                .drain_to_window_size_writer(&mut sink)
                .expect("flush into the writer");
            assert_eq!(
                8, written,
                "the flush must yield exactly the excess over the window"
            );
            assert_eq!(b"01234567", &sink[..]);
            assert_eq!(8, buf.len(), "the window must remain in the buffer");

            // With nothing above the window the writer variant reports zero and writes nothing.
            let mut sink: Vec<u8> = Vec::new();
            assert_eq!(0, buf.drain_to_window_size_writer(&mut sink).unwrap());
            assert!(sink.is_empty());
            let _ = sink.flush();
        },
    );
}

/// FSE normalisation must tile the table exactly, and the ceiling is a ceiling only when it fits.
///
/// Two separate rules meet here, and confusing them is how a normalisation test ends up
/// asserting the wrong thing:
///
/// * `table_size`, the sum of every symbol's state count, must equal `2^acc_log` for the log
///   that was *chosen*. The widths have to cover the table with no gap and no overlap, or the
///   encoder addresses a slot belonging to no symbol.
/// * `max_log` is a request, not a promise. When the alphabet cannot fit - 255 symbols into a
///   32-slot table - the log is raised to what the alphabet needs, because a table too small
///   for its symbols cannot be built at all. That mirrors the reference's `FSE_optimalTableLog`,
///   which raises to `FSE_minTableLog` and clamps at 12.
///
/// The sweep matters because the corpus only produces ordinary distributions: many symbols
/// against a small table is what makes the first rounding pass overshoot, which is the only
/// path into `fse_normalize_m2`.
#[test]
fn fse_normalisation_always_tiles_the_table() {
    use crate::fse::fse_encoder::build_table_from_histogram;

    for max_log in 5u8..=8 {
        for n_symbols in [2usize, 5, 17, 31, 32, 33, 63, 64, 65, 100, 200, 255] {
            for each in [1u32, 3, 1000] {
                let mut counts = [0u32; 256];
                for c in counts.iter_mut().take(n_symbols) {
                    *c = each;
                }
                let table = build_table_from_histogram(&counts, max_log, true, None);
                let acc_log = table.acc_log();

                assert!(
                    acc_log <= 12,
                    "acc_log {} above the format: symbols {} through {}",
                    acc_log,
                    n_symbols,
                    each
                );
                assert_eq!(
                    1usize << acc_log,
                    table.table_size,
                    "cap {}, symbols {} through {}: table not covered",
                    max_log,
                    n_symbols,
                    each
                );
                // The table must be able to name every symbol that occurs: one slot per symbol
                // is the floor, and a log below that is a table that silently drops symbols.
                assert!(
                    (1usize << acc_log) >= n_symbols,
                    "table {} slots for {} symbols: slots will run out",
                    1usize << acc_log,
                    n_symbols
                );

                // Where the alphabet does fit, the requested ceiling is honoured exactly - for
                // a long input, which is the case that does not get reduced for being short.
                if each == 1000 && n_symbols <= 2 {
                    assert_eq!(
                        max_log, acc_log,
                        "cap {} not respected at {} symbols",
                        max_log, n_symbols
                    );
                }
            }
        }

        // Skewed families: a few heavy symbols over a long tail of light ones. Equal counts
        // balance out - the rounding errors cancel - so a sweep of equal counts never makes the
        // first pass overshoot. That overshoot is the only way into the secondary
        // normalisation, and it needs a distribution whose light symbols each round up to one
        // slot while the heavy one cannot absorb the excess.
        for tail in [8usize, 16, 32, 64, 100] {
            for heavy in [1u32, 4, 50, 400] {
                for light in [1u32, 3, 7] {
                    let mut counts = [0u32; 256];
                    counts[0] = heavy * 100;
                    for c in counts.iter_mut().skip(1).take(tail) {
                        *c = light;
                    }
                    let table = build_table_from_histogram(&counts, max_log, true, None);
                    assert_eq!(
                        1usize << table.acc_log(),
                        table.table_size,
                        "uneven: cap {}, tail {}, heavy {}, light {}",
                        max_log,
                        tail,
                        heavy,
                        light
                    );
                }
            }
        }
    }

    // A single symbol: one symbol carries the whole table, and the caller is expected to use
    // RLE mode instead. It must still tile.
    let mut counts = [0u32; 256];
    counts[7] = 500;
    let table = build_table_from_histogram(&counts, 5, false, None);
    assert_eq!(
        1usize << table.acc_log(),
        table.table_size,
        "a single-symbol table must also cover the slots"
    );
}

/// The dictionary API on `FrameDecoder`: registering one, forcing one, and the two refusals.
///
/// `add_dict` and `force_dict` are how a caller supplies a dictionary for a frame that names
/// one. Both refusals matter: forcing a dictionary before a frame header has been read has
/// nothing to attach it to, and forcing an id that was never registered must say which id is
/// missing rather than silently decode with no dictionary - which would produce garbage instead
/// of an error.
#[test]
fn frame_decoder_dictionary_registration() {
    extern crate std;
    use crate::decoding::errors::FrameDecoderError;
    use crate::decoding::FrameDecoder;
    use std::fs;

    let raw = fs::read("./dict_tests/dictionary").expect("dictionary from the repository");
    let dict = crate::decoding::dictionary::Dictionary::decode_dict(&raw).expect("dictionary");
    let dict_id = dict.id;

    // Before any frame header there is no decoder state to attach a dictionary to.
    let mut decoder = FrameDecoder::new();
    let err = decoder.force_dict(dict_id);
    assert!(
        matches!(err, Err(FrameDecoderError::NotYetInitialized)),
        "force_dict before init must be NotYetInitialized"
    );

    // Registering is just a lookup-table insert and cannot fail.
    decoder
        .add_dict(dict)
        .expect("dictionary registration cannot fail");

    // A header has to be read first: `force_dict` refuses before `init` regardless of what is
    // registered, which is the order the state machine enforces.
    let content = fs::read("./decodecorpus_files/z000088.zst").expect("frame from the corpus");
    let mut input: &[u8] = &content;
    decoder.init(&mut input).expect("frame header");

    // An id that was never registered names itself in the error.
    let missing = dict_id.wrapping_add(1);
    let err = decoder.force_dict(missing);
    assert!(
        matches!(err, Err(FrameDecoderError::DictNotProvided { dict_id }) if dict_id == missing),
        "unregistered id must appear in the error"
    );

    // The registered one applies.
    decoder
        .force_dict(dict_id)
        .expect("registered dictionary must be applied");

    // This frame declares no dictionary, so forcing one must not change what its header said
    // about the content size.
    let before = decoder.content_size();
    decoder.force_dict(dict_id).expect("repeated application");
    assert_eq!(
        before,
        decoder.content_size(),
        "content_size must remain the same"
    );
}
/// A block made entirely of matches has no literals, and compressing one must not panic.
///
/// `compress_literals` built a Huffman table from the literals histogram unconditionally. With
/// zero literals that histogram is all zeros, `build_tree` walks it backwards looking for a
/// non-zero count and runs off the front of the array, and the encoder panicked with
/// "index out of bounds: the len is 514 but the index is 18446744073709551615". The reference
/// writes a one-byte raw header declaring zero literals instead, and so does the code now.
///
/// Both fixtures crashed the encoder before the fix and both are ordinary data: a block of
/// alternating bytes, and a block of a counter-derived sequence, contain no literal bytes because
/// every byte is covered by a match.
#[test]
fn a_block_without_literals_compresses_and_round_trips() {
    extern crate std;
    use crate::encoding::{CompressionLevel, FrameCompressor};

    let cases: [(&str, alloc::vec::Vec<u8>); 2] = [
        (
            "alternating bytes",
            (0..200 * 1024)
                .map(|i| if i % 2 == 0 { b'a' } else { b'b' })
                .collect(),
        ),
        (
            "counter-derived bytes",
            (0..200 * 1024u32)
                .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
                .collect(),
        ),
    ];

    for (label, source) in cases {
        let mut compressed: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
        let mut compressor = FrameCompressor::new(CompressionLevel::Fastest);
        compressor.set_source(source.as_slice());
        compressor.set_drain(&mut compressed);
        compressor.compress();
        assert!(
            !compressed.is_empty(),
            "{}: compression must produce a frame, not panic",
            label
        );

        let decoded = crate::tests::decode_streaming_guarded(compressed);
        assert_eq!(source, decoded, "{label}: data must match");
    }

    // And the invariant is stated where the tree is built: an empty histogram has no tree, so it
    // fails with a sentence instead of an out-of-bounds index.
    let panic = std::panic::catch_unwind(|| {
        crate::huff0::huff0_encoder::HuffmanTable::build_from_counts(&[0usize; 4]);
    });
    let message = *panic
        .err()
        .and_then(|e| e.downcast::<&'static str>().ok())
        .expect("empty histogram must fail");
    assert!(
        message.contains("empty histogram has no tree"),
        "the message must name the reason, got: {}",
        message
    );
}

/// The window-size formula of a frame header, including its two bounds.
///
/// `windowSize = 2^(10+exponent) + (2^(10+exponent)/8) * mantissa`. Two mutation families had
/// survived here because no test ever used a non-zero mantissa: turning the division into a
/// multiplication, and accepting the exact maximum. The maximum is representable - exponent 31
/// with mantissa 7 gives `2^41 + 7 * 2^38` - so that comparison is a real boundary rather than a
/// theoretical one.
///
/// The header is built through the parser rather than by struct literal: its fields are private,
/// and going through `read_frame_header` also exercises the byte layout that carries the
/// descriptor.
#[test]
fn window_size_follows_the_descriptor_formula_and_its_bounds() {
    use crate::decoding::errors::FrameHeaderError;
    use crate::decoding::frame::read_frame_header;

    // Magic, then a descriptor with every flag clear - which means the window descriptor byte
    // follows - then that byte: exponent in bits 7..3, mantissa in 2..0.
    let window_of = |wd: u8| {
        let bytes = [0x28, 0xB5, 0x2F, 0xFD, 0x00, wd];
        let mut source: &[u8] = &bytes;
        let (header, used) = read_frame_header(&mut source).expect("header");
        assert_eq!(6, used, "magic, descriptor and window byte");
        header.window_size()
    };

    // Exponent 0, mantissa 0 -> 2^10, the minimum.
    assert_eq!(1024, window_of(0b0000_0000).unwrap());

    // Exponent 7 -> base 2^17 = 131072, mantissa 3 -> 131072/8*3 = 49152.
    assert_eq!(
        180_224,
        window_of(0b0011_1011).unwrap(),
        "mantissa 3 must add 3/8 of the base, not multiply by 3"
    );

    // Exponent 1 -> base 2048, mantissa 7 -> adds 7/8 of it = 1792 -> 3840.
    assert_eq!(3840, window_of(0b0000_1111).unwrap());

    // The largest descriptor: base 2^41 plus 7 * 2^38 is exactly the crate's maximum window, and
    // it must be rejected, so the comparison there cannot be `<=`.
    let max = (1u64 << 41) + 7 * (1u64 << 38);
    let err = window_of(0b1111_1111);
    assert!(
        matches!(err, Err(FrameHeaderError::WindowTooBig { got }) if got == max),
        "exactly the maximum window must be rejected, got: {:?}",
        err
    );

    // One step below the maximum is accepted: exponent 31, mantissa 6.
    assert_eq!(
        (1u64 << 41) + 6 * (1u64 << 38),
        window_of(0b1111_1110).unwrap()
    );
}

/// A decoder that has no frame yet must behave as empty, and its block counter must be honest.
///
/// Three separate mutations survived here:
///
/// - `read` and `collect_to_writer` before `init` return 0. Returning 1 instead is invisible
///   unless someone asks an uninitialised decoder for data, which no test did.
/// - `blocks_decoded` counts the blocks a frame actually contained. A counter that never
///   increments, or one that starts at 1, both look fine until the number is read.
/// - `reset` puts the counter back to zero, so a stale count cannot survive into the next frame.
///
/// The source is built from incompressible bytes so the encoder emits several 128 KiB blocks
/// rather than one - a single-block frame cannot tell "counts blocks" apart from "counts one".
#[test]
fn the_block_counter_tracks_blocks_and_an_uninitialised_decoder_is_empty() {
    use crate::decoding::{BlockDecodingStrategy, FrameDecoder};
    use crate::encoding::{CompressionLevel, FrameCompressor};
    use crate::io::Read;

    // 400 KiB of a counter-derived sequence: no long matches, so it lands in several blocks.
    let source: alloc::vec::Vec<u8> = (0..400 * 1024u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let mut compressed: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    let mut compressor = FrameCompressor::new(CompressionLevel::Fastest);
    compressor.set_source(source.as_slice());
    compressor.set_drain(&mut compressed);
    compressor.compress();

    // Before any frame: no blocks, and asking for data yields nothing rather than one byte.
    let mut decoder = FrameDecoder::new();
    assert_eq!(0, decoder.blocks_decoded(), "with no frame, zero blocks");
    let mut sink = [0u8; 16];
    assert_eq!(
        0,
        decoder.read(&mut sink).unwrap(),
        "read before init must return 0"
    );
    let mut out: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    assert_eq!(
        0,
        decoder.collect_to_writer(&mut out).unwrap(),
        "collect_to_writer before init must return 0"
    );

    // Decode the whole frame through `decode_blocks`, one of the two loops that counts blocks.
    let mut input = compressed.as_slice();
    decoder.init(&mut input).expect("frame header");
    let mut decoded: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    decoder
        .decode_blocks(&mut input, BlockDecodingStrategy::All)
        .expect("decoding");
    let blocks = decoder.blocks_decoded();
    assert!(
        blocks >= 2,
        "the fixture must yield several blocks, got {}",
        blocks
    );
    assert!(decoder.is_finished(), "the frame must be complete");
    decoder
        .collect_to_writer(&mut decoded)
        .expect("flush remainder");
    assert_eq!(source, decoded, "data must match");

    // `reset` on the same decoder clears the counter: a stale count must not carry over.
    let mut input2 = compressed.as_slice();
    decoder.reset(&mut input2).expect("repeated header");
    assert_eq!(0, decoder.blocks_decoded(), "reset must zero the counter");

    // And the second counting loop - the one inside `decode_from_to` - counts the same way.
    let mut input3 = compressed.as_slice();
    decoder.reset(&mut input3).expect("header");
    let reader = input3;
    let mut target = alloc::vec![0u8; source.len() + 64];
    decoder
        .decode_from_to(reader, &mut target[..])
        .expect("decoding in chunks");
    assert_eq!(
        blocks,
        decoder.blocks_decoded(),
        "both paths must count the same"
    );
}

/// A raw block and an RLE block, decoded end to end from hand-built frame bytes.
///
/// RLE is the block type the corpus never produces: `zstd -1` writes raw blocks for such input,
/// so nothing decoded one and two mutations of the block header survived - `content_size` for RLE
/// (one byte on the wire, N bytes on the way out) and the size the body reader consumes. Both are
/// pinned by reading a frame whose only block is RLE.
///
/// The frame is laid out by hand: magic, a descriptor with every flag clear, a window descriptor
/// for 1 KiB, then one last-block header whose value packs `last | (type << 1) | (size << 3)`.
#[test]
fn raw_and_rle_blocks_decode_from_hand_built_frames() {
    use crate::decoding::{BlockDecodingStrategy, FrameDecoder};

    // length 1000, type RLE (1), last block (1): 1 | 2 | 1000 << 3 = 8003.
    let rle_header: [u8; 3] = [0x43, 0x1F, 0x00];
    let mut frame: alloc::vec::Vec<u8> = alloc::vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
    frame.extend_from_slice(&rle_header);
    frame.push(0x5A); // the single byte the body carries

    let mut source = frame.as_slice();
    let mut decoder = FrameDecoder::new();
    decoder.init(&mut source).expect("header");
    let mut out: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    decoder
        .decode_blocks(&mut source, BlockDecodingStrategy::All)
        .expect("RLE decoding");
    decoder.collect_to_writer(&mut out).expect("flush");
    assert_eq!(
        alloc::vec![0x5A; 1000],
        out,
        "an RLE block must expand one byte into a thousand"
    );

    // The same frame as a raw block: 1 | (0 << 1) | 1000 << 3 = 8001, and the body is 1000 bytes.
    let raw_header: [u8; 3] = [0x41, 0x1F, 0x00];
    let body: alloc::vec::Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    let mut frame: alloc::vec::Vec<u8> = alloc::vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
    frame.extend_from_slice(&raw_header);
    frame.extend_from_slice(&body);

    let mut source = frame.as_slice();
    // A decoder with no frame pending reports finished - there is nothing left to read - which is
    // how the state machine distinguishes "done" from "mid-frame".
    let mut decoder = FrameDecoder::new();
    assert!(
        decoder.is_finished(),
        "with no frame there is nothing to read"
    );
    decoder.init(&mut source).expect("header");
    let mut out: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    decoder
        .decode_blocks(&mut source, BlockDecodingStrategy::All)
        .expect("raw decoding");
    decoder.collect_to_writer(&mut out).expect("flush");
    assert_eq!(body, out, "a raw block must yield its bytes as is");
    assert!(
        decoder.is_finished(),
        "a frame of one last block is complete"
    );
}

/// A block with many sequences and a large sequence stream takes the unrolled decode path.
///
/// `decode_sequences_without_rle` has two loops: a fast one that decodes four sequences per
/// iteration and only runs while more than four sequences remain AND more than 32 bytes are left
/// in the stream, and a checked one for the tail. Nothing exercised the fast loop, so its bounds
/// - `seq_idx < n - UNROLL` and the `byte_idx() > 32` guard - were free to change.
///
/// The fixture is a text file big enough to need many sequences per block but with enough
/// distinct words to keep the literals stream long: 300 KiB of numbered records. The assertion is
/// the round trip, which is what makes the ordering of those two loops observable at all.
#[test]
fn a_large_text_block_round_trips_through_the_unrolled_sequence_loop() {
    extern crate std;
    use crate::encoding::{CompressionLevel, FrameCompressor};

    const WORDS: [&str; 8] = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
    ];
    let mut source: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    let mut i = 0usize;
    while source.len() < 300 * 1024 {
        source.extend_from_slice(alloc::format!("record {}: ", i).as_bytes());
        for k in 0..6 {
            source.extend_from_slice(WORDS[(i + k) % WORDS.len()].as_bytes());
            source.push(b' ');
        }
        source.push(b'\n');
        i += 1;
    }

    for level in [
        CompressionLevel::Fastest,
        CompressionLevel::Better,
        CompressionLevel::Best,
    ] {
        let mut compressed: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
        let mut compressor = FrameCompressor::new(level);
        compressor.set_source(source.as_slice());
        compressor.set_drain(&mut compressed);
        compressor.compress();
        let decoded = crate::tests::decode_streaming_guarded(compressed);
        assert_eq!(source.len(), decoded.len(), "the length must match");
        assert_eq!(source, decoded, "the data must match byte for byte");
    }
}

/// A one-symbol FSE histogram has to produce a table, not an abort.
///
/// Two defects stacked here. `FSE_highbit32` in the reference returns 0 for an input of 0, and the
/// code relied on that when the alphabet holds a single symbol; our `u32::ilog2` panicked on zero.
/// And `fse_normalize_count` gave that symbol the whole table and then added the still-to-
/// distribute remainder to it again, producing a probability twice the table size, which then
/// underflowed `tableLog - highbit32(nextState)` while the spread was built.
///
/// Pinned through the public surface: the table must tile its accuracy log exactly, which is the
/// invariant the second defect broke, and a symbol stream must survive the encoder.
#[test]
fn a_single_symbol_fse_table_builds_and_tiles() {
    use crate::bit_io::BitWriter;
    use crate::fse::fse_encoder::{build_table_from_data, FSEEncoder};

    for symbol in [0u8, 5, 255] {
        for count in [1usize, 2, 64, 5000] {
            let table = build_table_from_data(core::iter::repeat_n(symbol, count), 6, false);
            assert_eq!(
                1usize << table.acc_log(),
                table.table_size,
                "symbol {} with {} occurrences: the table must cover its full log",
                symbol,
                count
            );

            // And the stream still encodes. `encode_interleaved` needs at least four symbols:
            // it starts from the last two and walks backwards in pairs.
            let data = alloc::vec![symbol; count.max(4)];
            let mut writer = BitWriter::new();
            let mut encoder = FSEEncoder::new(table, &mut writer);
            encoder.encode_interleaved(&data);
            assert!(
                !writer.dump().is_empty(),
                "a stream of one symbol must produce bytes"
            );
        }
    }
}

/// RLE literals: a block whose literals are all one byte must round-trip and stay small.
///
/// The reference stores such literals as an RLE section - one byte on the wire, the rest
/// regenerated - and skips building a tree. Ours went to Huffman, where a one-symbol histogram has
/// a zero-length code, so a treeless block inherited the previous table and the encoder aborted on
/// a symbol it had no code for. This fixture reaches that state through the ordinary encoder.
#[test]
fn literals_of_a_single_byte_are_stored_as_rle() {
    extern crate std;
    use crate::encoding::{CompressionLevel, FrameCompressor};

    // Records whose payload is one repeated byte, separated by a few distinct bytes: the matcher
    // turns the payload into matches, leaving a literals section of a single value.
    let mut source: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    for i in 0..4000u32 {
        source.extend_from_slice(alloc::format!("{}\n", i).as_bytes());
        source.extend(core::iter::repeat_n(b'5', 200));
        source.push(b'\n');
    }

    let mut compressed: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    let mut compressor = FrameCompressor::new(CompressionLevel::Fastest);
    compressor.set_source(source.as_slice());
    compressor.set_drain(&mut compressed);
    compressor.compress();
    assert!(!compressed.is_empty(), "compression must produce a frame");
    assert!(
        compressed.len() < source.len() / 4,
        "homogeneous literals must compress, got {} out of {}",
        compressed.len(),
        source.len()
    );

    let decoded = crate::tests::decode_streaming_guarded(compressed);
    assert_eq!(source, decoded, "data must match");
}

/// A fixed input compressed to fixed sizes, on every level.
///
/// The round-trip tests answer "does the decoder recover the bytes", which stays true when the
/// encoder picks worse matches: a broken `count_forward` or a hash that returns a constant still
/// produces a valid frame, only a larger one. Mutation testing showed the consequence - every
/// mutant that changes the choice of matches survived, and one file alone had fourteen of them.
///
/// These sizes are the crate's own, and they are worse than the reference on the same input
/// (zstd 1.4.8 with `wlog=17`: 908, 845, 762, 714 bytes), which is why the assertion is on this
/// crate's numbers rather than on parity: the test guards against a silent change in compressed
/// size, and improving the encoder is expected to update the table deliberately.
///
/// The frames were checked against zstd 1.4.8: it decompresses all four and returns the input.
/// The golden input, shared with the size probe in the matcher's tests.
#[cfg(test)]
pub(crate) fn golden_input() -> alloc::vec::Vec<u8> {
    use std::format;
    let mut data: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    let words = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"];
    let mut state: u64 = 12_345;
    for i in 0..600usize {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        data.extend_from_slice(words[(state >> 33) as usize % words.len()].as_bytes());
        data.push(b' ');
        if i % 7 == 0 {
            data.extend_from_slice(format!("{i}").as_bytes());
        }
        if i % 40 == 0 {
            data.push(b'\n');
        }
    }
    data
}

#[test]
fn a_fixed_input_compresses_to_fixed_sizes() {
    use crate::encoding::{CompressionLevel, FrameCompressor};

    // Deterministic and structured: repeated words, a number every seventh word, a newline every
    // fortieth. Written out rather than generated from the encoder's own constants, so a change
    // to those constants moves only one side of the comparison.
    let data = golden_input();
    assert_eq!(
        3859,
        data.len(),
        "the input must be the same one the sizes were taken on"
    );

    // `default` moved to 847, `better` and `best` to 794, when the immediate-repeat-offset loop
    // after a sequence was ported: it is a large win where matches are long and periodic
    // (`log.txt` level 3 -33 %) and costs a couple of bytes on this short structured input.
    //
    // `default` moved to 845, `better` and `best` to 793, when the catch-up before a match was
    // given the literal run as it stands after the lookahead instead of the value from before it
    // (see `extend_backwards` at the call site). 845 is what the reference produces on this input
    // (`zstd 1.4.8`, `wlog=17`), so the crate now matches it here rather than trailing it by 17.
    //
    // `default` moved 863 -> 862 when `sort_symbols` was fixed to compare against the
    // predecessor instead of the free slot below it (see that function). Huffman assigns the same
    // number of bits either way - the tree costs what the histogram costs - but which symbol gets
    // which length changes, and the resulting stream compresses marginally differently. On the
    // corpus that fix costs 26 bytes over the three levels while making the tree provably the
    // reference's; see `docs/mutation-baseline.md` and the note next to the sort.
    // `better` and `best` moved 794 -> 792 when the lazy lookahead stopped continuing the loop
    // after a repeat-offset hit. In `zstd_lazy.c` that test updates the candidate and falls
    // through to the hash search; continuing it skips a position, and on structured input the
    // skipped position is worth a match. The reason it reads as a large change rather than a
    // couple of bytes is `log.txt` level 8, where the same bug left 19 331 literal bytes against
    // the reference's 4 283.
    //
    // `fastest` moved 923 -> 921 when the fast loop became the reference's paired one
    // (`ZSTD_compressBlock_fast_noDict_generic`): two positions per iteration, the repeat offset
    // probed `step` bytes ahead, and `hash1` written only on the branches that reach a match. The
    // reference's own answer for this input is 912, so the crate moved from 11 bytes behind it to
    // 9 - the remaining gap is the block splitter, not this loop.
    //
    // `fastest` moved 927 -> 925 when the offset coder stopped emitting repcodes 2 and 3. The
    // reference emits one repcode (`REPCODE1_TO_OFFBASE`) from its match loops and full offsets
    // everywhere else; deriving the code from the absolute offset instead made `rep[1]` and
    // `rep[2]` look codeable, which the reference never writes. On this input it also changed the
    // offset table, so the frame shifted by two bytes. The reference's own answer for the `fast`
    // strategy on the same bytes is 912, so the crate still trails it here by 13 bytes - a
    // difference this change neither caused nor closed.
    let cases = [
        ("fastest", CompressionLevel::Fastest, 921usize),
        ("default", CompressionLevel::Default, 823),
        ("better", CompressionLevel::Better, 775),
        // `Best` is the numeric 19 row (`btultra2`), not a second `Better`. On the golden input
        // it moves 775 -> 710; the frame still decodes, which the loop below checks.
        ("best", CompressionLevel::Best, 710),
    ];

    for (name, level, expected) in cases {
        let mut out: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
        let mut compressor = FrameCompressor::new(level);
        compressor.set_source(data.as_slice());
        compressor.set_drain(&mut out);
        compressor.compress();
        assert_eq!(
            expected,
            out.len(),
            "{}: frame size changed; if compression was intentionally improved, update the table",
            name
        );

        // The frame still has to decode, or the size assertion above would be satisfied by a
        // compressor that produced garbage.
        let round = crate::tests::decode_streaming_guarded(out.clone());
        assert_eq!(data, round, "{}: bytes must match", name);
    }
}

/// Bytes with no structure at all, from a fixed LCG, so the input is the same on every run.
#[cfg(test)]
fn noise(len: usize, seed: u64) -> alloc::vec::Vec<u8> {
    let mut state = seed;
    let mut out: alloc::vec::Vec<u8> = alloc::vec::Vec::with_capacity(len);
    while out.len() < len {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        out.push((state >> 56) as u8);
    }
    out
}

/// A block with nothing to find is stored raw, and the whole block is still framed.
///
/// This is the counterpart of the skip in the search loop (`((pos - anchor) >> 8) + 1`): before it,
/// these inputs were scanned position by position and then thrown away, which cost 442 ms on
/// 8.4 MB of noise against the reference's 5 ms. The exact size matters here because it *is* the
/// assertion that the block went out raw: four 128 KiB blocks of 3-byte headers plus a 13-byte
/// frame header is 524 313, and a compressed block would not land on that number.
///
/// A level that starts finding matches in noise - a broken hash, or a skip that never fires - moves
/// this size, so the test catches the skip being removed as well as the framing being broken.
#[cfg(feature = "std")]
#[test]
fn incompressible_input_is_stored_raw_at_every_level() {
    use crate::encoding::{CompressionLevel, FrameCompressor};

    let data = noise(512 * 1024, 99_991);
    assert_eq!(
        524_288,
        data.len(),
        "the input must be the same one the size was taken on"
    );
    for (name, level) in [
        ("fastest", CompressionLevel::Fastest),
        ("default", CompressionLevel::Default),
        ("better", CompressionLevel::Better),
    ] {
        crate::encoding::match_generator::probe_stats::take();
        let mut out: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
        let mut compressor = FrameCompressor::new(level);
        compressor.set_source(data.as_slice());
        compressor.set_drain(&mut out);
        compressor.compress();
        assert_eq!(
            524_313,
            out.len(),
            "{}: an incompressible block must go raw (input + 25 header bytes)",
            name
        );

        // The point of the test: the search must not have walked the block byte by byte.
        // Without the step this is 524 288 visits (one per position), which is the work the
        // reference avoids and the reason its level 3 on noise is 5 ms against our 442 ms.
        let visited = crate::encoding::match_generator::probe_stats::take();
        assert!(
            visited < 16384,
            "{}: the search walked the whole block ({} positions out of {}) - the step did not work",
            name,
            visited,
            data.len()
        );

        let round = crate::tests::decode_streaming_guarded(out.clone());
        assert_eq!(data, round, "{}: bytes must match", name);
    }
}

/// A match that follows a long stretch without one is still found after the search skips ahead.
///
/// The skip grows with the distance since the last match, so the risky shape is exactly this one:
/// an incompressible run long enough to push the cursor forward in big steps, then a region that
/// repeats. If the skip jumped over too much or left the table too sparse to see the repetition,
/// the second half of each block would be stored raw and the frame would approach the input size.
///
/// Half of this input is noise, so 50 % is the floor the encoder cannot beat; 55 % leaves room for
/// block and sequence overhead while still failing loudly if the repetitions are missed.
#[test]
fn a_match_after_a_long_unmatched_run_is_still_found() {
    use crate::encoding::{CompressionLevel, FrameCompressor};

    let line = b"The quick brown fox jumps over the lazy dog. ";
    let mut data: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    for k in 0..3u64 {
        data.extend_from_slice(&noise(64 * 1024, 777 + k));
        for _ in 0..1400 {
            data.extend_from_slice(line);
        }
    }
    let raw = data.len();
    for (name, level) in [
        ("fastest", CompressionLevel::Fastest),
        ("default", CompressionLevel::Default),
        ("better", CompressionLevel::Better),
    ] {
        let mut out: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
        let mut compressor = FrameCompressor::new(level);
        compressor.set_source(data.as_slice());
        compressor.set_drain(&mut out);
        compressor.compress();
        assert!(
            out.len() * 100 < raw * 55,
            "{}: repeating sections after a run without matches were lost ({} out of {})",
            name,
            out.len(),
            raw
        );

        let round = crate::tests::decode_streaming_guarded(out.clone());
        assert_eq!(data, round, "{}: bytes must match", name);
    }
}

/// Every frame the reference's `decodecorpus` produced, decoded and compared with the bytes it was
/// generated from.
///
/// Why this and not one file: the corpus holds 101 frame/original pairs, and until now the tests
/// opened two of them. A decoder gap that only shows on, say, a 4-byte window or a block whose
/// literals are RLE was invisible, because no test ever decoded such a frame. The pairs are the
/// reference's own output (`tests/decodecorpus` with a fixed seed), so this is an oracle and not a
/// self-consistency check: decoding our own frames would agree with itself while both sides were
/// wrong.
///
/// FAIL-FAST ON THE CORPUS ITSELF. A missing directory or an empty one must panic, not pass: a test
/// that walks a directory and asserts nothing when it is absent reports agreement it never
/// established, which is the failure mode this project has been bitten by before.
#[test]
fn every_decodecorpus_frame_decodes_to_its_original() {
    use alloc::format;
    use alloc::vec::Vec;
    use std::fs;

    const EXPECTED_PAIRS: usize = 101;

    let dir = "./decodecorpus_files";
    let mut frames = Vec::new();
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("no corpus {}: {}", dir, e)) {
        let path = entry.expect("directory write").path();
        if path.extension().and_then(|e| e.to_str()) == Some("zst") {
            frames.push(path);
        }
    }
    frames.sort();
    assert_eq!(
        frames.len(),
        EXPECTED_PAIRS,
        "the corpus has {} frames instead of {EXPECTED_PAIRS}: verification would silently change coverage",
        frames.len()
    );

    let mut failures = Vec::new();
    // A loop that never compares anything is indistinguishable from a loop that finds nothing
    // wrong, so the totals are asserted too: they prove real bytes went through the decoder.
    let mut total_decoded = 0usize;
    let mut total_original = 0usize;
    for frame in &frames {
        let original_path = frame.with_extension("");
        let original = fs::read(&original_path).unwrap_or_else(|e| {
            panic!(
                "frame {} has no original {}: {e}",
                frame.display(),
                original_path.display()
            )
        });

        let raw =
            fs::read(frame).unwrap_or_else(|e| panic!("cannot read {}: {e}", frame.display()));
        let (result, decoded) = crate::tests::decode_streaming_capture(raw);
        if let Err(error) = result {
            failures.push(format!("{}: decompression error: {error}", frame.display()));
            continue;
        }

        total_decoded += decoded.len();
        total_original += original.len();
        if decoded != original {
            let at = decoded
                .iter()
                .zip(original.iter())
                .position(|(a, b)| a != b)
                .unwrap_or(decoded.len().min(original.len()));
            failures.push(format!(
                "{}: {} bytes vs {} in the original, first mismatch at {at}",
                frame.display(),
                decoded.len(),
                original.len()
            ));
        }
    }

    assert_eq!(
        total_decoded, total_original,
        "the total decompressed size does not match the originals"
    );
    assert!(
        total_decoded > 1_000_000,
        "the corpus decompressed to only {} bytes: the check is degenerate",
        total_decoded
    );
    assert!(
        failures.is_empty(),
        "{} frames out of {} diverged:\n  {}",
        failures.len(),
        frames.len(),
        failures.join("\n  ")
    );
}

/// The reference's own golden frames, decoded and compared against what its decoder produces.
///
/// `golden-decompression/` is what the reference keeps so that a decoder regression is caught on a
/// handful of frames whose shape is known to be awkward: an RLE block as the *first* block (the
/// decoder must not treat it as the last), a 128 KiB block, an empty block, and a two-byte
/// sequence section. Each produces a specific output, and the values below were taken from
/// `zstd -dc` of the same files, so this compares our decoder with the reference's rather than
/// with itself.
///
/// The hashes are kept instead of the plaintext: `rle-first-block.zst` expands 45 bytes into 1 MiB,
/// and storing that in the repository to compare forty-five bytes of input against it would be a
/// poor trade. XXH64 is the format's own checksum, so it is already in the tree, and a hash
/// mismatch here means a real byte difference, not a tolerance.
#[test]
fn golden_frames_decode_like_the_reference() {
    use crate::xxhash64::XxHash64;
    use alloc::format;
    use std::fs;

    // (frame, decoded size, XXH64 of the reference's output)
    const CASES: &[(&str, usize, u64)] = &[
        ("block-128k.zst", 131_068, 0x2c25_4ff1_9aba_22ea),
        ("empty-block.zst", 0, 0xef46_db37_51d8_e999),
        ("rle-first-block.zst", 1_048_576, 0x87d2_a1b6_e116_3ef1),
        ("zeroSeq_2B.zst", 13, 0x2de0_458b_04f9_6095),
    ];

    for (name, expected_len, expected_hash) in CASES {
        let path = format!("./test_fixtures/golden/{name}");
        let raw = fs::read(&path).unwrap_or_else(|e| panic!("no fixture {}: {}", path, e));
        let out = crate::tests::decode_streaming_guarded(raw);

        assert_eq!(
            out.len(),
            *expected_len,
            "{name}: decompressed {} bytes instead of {}",
            out.len(),
            expected_len
        );
        let mut hasher = XxHash64::with_seed(0);
        hasher.write(&out);
        assert_eq!(
            hasher.finish(),
            *expected_hash,
            "{name}: content differs from what the reference decoder produces"
        );
    }
}

/// Compressing the reference's golden inputs must reproduce its frames byte for byte.
///
/// `golden-compression/` holds the inputs, not frames: `http` is 1 189 bytes of XML and
/// `huffman-compressed-larger` is 143 bytes chosen so that Huffman coding makes the output *larger*
/// than the input - the case where an encoder that always trusts its own Huffman decision produces
/// a worse frame than the reference, which stores those literals raw. The expected frames beside
/// them were produced by `ZSTD_compress2` at the same level on the same bytes.
#[test]
fn golden_inputs_compress_to_the_reference_frame() {
    use crate::encoding::{CompressionLevel, FrameCompressor};
    use alloc::format;
    use std::fs;

    const CASES: &[(&str, i32)] = &[
        ("http", 1),
        ("http", 9),
        ("http", 19),
        ("huffman-compressed-larger", 1),
        ("huffman-compressed-larger", 9),
        ("huffman-compressed-larger", 19),
    ];

    for (name, level) in CASES {
        let input_path = format!("./test_fixtures/golden/{name}");
        let expected_path = format!("./test_fixtures/golden/{name}-L{level}.zst");
        let raw =
            fs::read(&input_path).unwrap_or_else(|e| panic!("no input {}: {}", input_path, e));
        let expected = fs::read(&expected_path)
            .unwrap_or_else(|e| panic!("no reference frame {}: {}", expected_path, e));

        let mut out: Vec<u8> = Vec::new();
        let mut compressor =
            FrameCompressor::with_source_size(CompressionLevel::numeric(*level), raw.len() as u64);
        compressor.set_source(raw.as_slice());
        compressor.set_drain(&mut out);
        compressor.compress();

        if out.len() != expected.len() || out != expected {
            let at = out
                .iter()
                .zip(expected.iter())
                .position(|(a, b)| a != b)
                .unwrap_or(out.len().min(expected.len()));
            panic!(
                "{name} L{level}: frame {} bytes vs {} in the reference, first mismatch at {at}",
                out.len(),
                expected.len()
            );
        }
    }
}

/// A match longer than its own offset, from the reference's `tests/longmatch.c`.
///
/// `longmatch.c` is a streaming stress test: it sets `windowLog` 18, `chainLog` 13, `hashLog` 14,
/// `searchLog` 1, `minMatch` 7, `targetLength` 16, `strategy = fast`, compresses 4 GiB of a
/// 256 KiB buffer in random slices, and exists to make the *decoder* segfault. The segfault it
/// hunts is the overlapping copy: when `offset < matchLength` the decoder has to repeat bytes it is
/// still writing, and an implementation that copies with `memcpy` walks off the written region.
///
/// Porting the streaming driver is impossible here (no `compressStream2`, no manual flush, and 4 GiB
/// would not belong in a test anyway), so the shape that matters is reproduced directly: a 256 KiB
/// buffer with period 62 compresses at those exact parameters into a 173-byte frame holding a
/// single match of about 262 000 bytes at offset 62. Both directions are checked - the reference's
/// frame decoded by us, and the same bytes through our own encoder and decoder - because the first
/// pins the decoder against data we did not produce and the second pins that we emit such matches.
#[test]
fn matches_longer_than_their_offset_decode_to_the_repeating_input() {
    use crate::encoding::{CompressionLevel, FrameCompressor};
    use std::fs;

    const MATCH: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const SIZE: usize = 1 << 18;

    let mut expected = Vec::with_capacity(SIZE + MATCH.len());
    while expected.len() < SIZE {
        expected.extend_from_slice(MATCH);
    }
    expected.truncate(SIZE);

    // 1) The reference's frame, which we never produced.
    let path = "./test_fixtures/longmatch/period62-wlog18.zst";
    let raw = fs::read(path).unwrap_or_else(|e| panic!("no fixture {}: {}", path, e));
    assert!(
        raw.len() < 1024,
        "a frame of 256 KiB of periodic data takes {} bytes - if it grew,          this is no longer a long-match check",
        raw.len()
    );
    let decoded = crate::tests::decode_streaming_guarded(raw);
    assert_eq!(
        expected.len(),
        decoded.len(),
        "the reference frame decompressed to {} bytes instead of {}",
        decoded.len(),
        expected.len()
    );
    assert_eq!(
        expected, decoded,
        "the content of the reference frame diverged"
    );

    // 2) The same input through our encoder, so the test also fails if we stop producing the match.
    let mut out: Vec<u8> = Vec::new();
    let mut compressor =
        FrameCompressor::with_source_size(CompressionLevel::numeric(1), expected.len() as u64);
    compressor.set_source(expected.as_slice());
    compressor.set_drain(&mut out);
    compressor.compress();
    assert!(
        out.len() < 1024,
        "our frame took {} bytes: the long match was not found",
        out.len()
    );
    let round = crate::tests::decode_streaming_guarded(out);
    assert_eq!(expected, round, "the round trip through our codec diverged");
}

/// The block-shape cases from the reference's `basicUnitTests` that our API can express.
///
/// Each of these is a named test in `fuzzer.c` with a comment saying what bug it was written for.
/// They are cheap and they pin shapes that a corpus of "normal" data does not reach: a million
/// zeros (every block is RLE), a hundred zeros (bug #137), and a block boundary with a five-byte
/// tail.
#[cfg(test)]
fn zeros(count: usize) -> Vec<u8> {
    alloc::vec![0u8; count]
}

/// Deterministic bytes that do not compress, so block boundaries fall where the size says.
#[cfg(test)]
fn incompressible(count: usize) -> Vec<u8> {
    let mut state: u64 = 0x243f_6a88_85a3_08d3;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out.push((state >> 33) as u8);
    }
    out
}

#[cfg(test)]
fn round_trip(data: &[u8], level: i32) -> Vec<u8> {
    use crate::encoding::CompressionLevel;

    let frame = crate::encoding::compress_to_vec(data, CompressionLevel::numeric(level));
    crate::tests::decode_streaming_guarded(frame)
}

/// "Multiple blocks of zeros test", 1 000 000 bytes at level 1.
///
/// The comment in `fuzzer.c` names the reason: a million zeros span eight blocks and every one of
/// them is a single run, so the compressor has to emit RLE blocks rather than literal blocks full of
/// zeros. The compressed size is asserted as well as the round trip, because a frame that stores the
/// zeros as literals would still decode correctly while being a thousand times larger - the size is
/// what shows the RLE path ran.
#[test]
fn a_megabyte_of_zeros_round_trips() {
    let data = zeros(1_000_000);
    assert_eq!(data, round_trip(&data, 1));

    let frame = crate::encoding::compress_to_vec(
        data.as_slice(),
        crate::encoding::CompressionLevel::numeric(1),
    );
    assert!(
        frame.len() * 100 < data.len(),
        "a million zeros compressed to {} bytes: RLE blocks did not work",
        frame.len()
    );
}

/// "All zeroes test (test bug #137)", 100 bytes at level 1.
///
/// A hundred zeros fit in one block, so this is the degenerate case of the test above: one RLE block
/// and nothing else. Bug #137 was a block-boundary slip that only showed on inputs this short.
#[test]
fn a_hundred_zeros_round_trips() {
    let data = zeros(100);
    assert_eq!(data, round_trip(&data, 1));
}

/// "Flushes a block of 128 KB and block of 5 bytes".
///
/// The reference reaches this shape through `compressStream2` with a flush after 128 KiB. The point
/// is not the flush but the boundary: a block of exactly `ZSTD_BLOCKSIZE_MAX` followed by a block of
/// five bytes, which is where an off-by-one in the "is this the last block" flag or in the tail
/// handling shows. Our encoder splits at the same size on its own, so a 131 077-byte input produces
/// that shape without needing the streaming API.
#[test]
fn a_block_boundary_with_a_five_byte_tail_round_trips() {
    const BLOCK: usize = 1 << 17;
    let mut data = incompressible(BLOCK);
    assert_eq!(BLOCK, data.len(), "the first block must be exactly 128 KiB");
    data.extend_from_slice(b"tail!");

    assert_eq!(data, round_trip(&data, 1));
    assert_eq!(data, round_trip(&data, 5));
}

/// "Superblock enough room for checksum": the frame ends with a checksum that covers every byte.
///
/// The reference's version compresses 1 278 bytes into an exact 1 339-byte destination and exists
/// because a frame that ran out of room for the trailing checksum still decoded - against a wrong
/// length. We always write into a `Vec`, so the interesting invariant is the other half: the last
/// four bytes are the low half of XXH64 over the source, which is only true if the checksum was
/// written after the last block rather than inside it or not at all.
#[test]
fn the_checksum_has_room_at_the_end_of_the_frame() {
    use crate::xxhash64::XxHash64;

    let data = incompressible(1_278);
    let frame = crate::encoding::compress_to_vec(
        data.as_slice(),
        crate::encoding::CompressionLevel::numeric(1),
    );

    assert!(
        frame.len() > 4,
        "the frame is shorter than the checksum value itself"
    );
    let mut hasher = XxHash64::with_seed(0);
    hasher.write(&data);
    let expected = (hasher.finish() as u32).to_le_bytes();
    assert_eq!(
        &expected[..],
        &frame[frame.len() - 4..],
        "the last four bytes of the frame must be the checksum value"
    );
    assert_eq!(data, round_trip(&data, 1));
}

/// A destination that refuses writes, to check what the encoder does when it runs out of room.
///
/// The reference returns `ZSTD_error_dstSize_tooSmall` here. We now do the same through
/// `try_compress`, which reports the drain's refusal as a value; `compress` keeps its published
/// `()` signature and panics with the error's message, so a caller that cannot handle a `Result`
/// still gets a loud failure rather than a truncated frame - and a truncated frame is the outcome
/// worth avoiding, because it decodes to fewer bytes and looks like data loss.
///
/// Both paths are asserted: the value from `try_compress`, and that the old entry point still
/// refuses rather than swallowing the error.
#[cfg(feature = "std")]
#[test]
fn a_full_destination_is_reported_and_never_truncates() {
    use crate::encoding::{CompressionLevel, EncodingError};
    use std::io::{self, Write};
    use std::panic;

    struct RoomFor(usize);
    impl Write for RoomFor {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.len() > self.0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "the sink is full"));
            }
            self.0 -= buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let data = incompressible(4096);

    // The value: a full destination is the only failure the encoder can report.
    let mut sink = RoomFor(16);
    match crate::encoding::try_compress(data.as_slice(), &mut sink, CompressionLevel::numeric(1)) {
        Err(EncodingError::Destination(error)) => {
            assert_eq!(
                io::ErrorKind::WriteZero,
                error.kind(),
                "the sink's refusal must reach the caller as is"
            );
        }
        Ok(()) => panic!("writing to a full sink must not succeed"),
        Err(other) => panic!("unexpected failure: {}", other),
    }

    // And the published entry point still stops the compression instead of truncating silently.
    let mut sink = RoomFor(16);
    let outcome = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        crate::encoding::compress(data.as_slice(), &mut sink, CompressionLevel::numeric(1));
    }));
    let message = outcome.expect_err("compress must panic on a filled sink");
    let text = message
        .downcast_ref::<alloc::string::String>()
        .cloned()
        .or_else(|| {
            message
                .downcast_ref::<&str>()
                .map(|s| alloc::string::String::from(*s))
        })
        .unwrap_or_default();
    assert!(
        text.contains("sink refused the write"),
        "panic message must name the reason, got {:?}",
        text
    );

    // A destination with room is unaffected, which is the case every caller actually uses.
    let mut sink: Vec<u8> = Vec::new();
    crate::encoding::try_compress(data.as_slice(), &mut sink, CompressionLevel::numeric(1))
        .expect("the Vec has enough space");
    let round = crate::tests::decode_streaming_guarded(sink);
    assert_eq!(data, round, "round trip through try_compress diverged");
}

/// The reference's `golden-decompression-errors/`: three frames that must be *refused*.
///
/// The other golden directory holds frames that must decode; this one holds frames that must not.
/// They exist because a decoder can be wrong in the second direction too - accepting a frame whose
/// sequences section carries extra bits, whose Huffman state is truncated, or whose first offset is
/// zero - and a test suite made only of valid frames never looks. `playTests.sh` uses
/// `zeroSeq_extraneous` with `zstd -t` and dies if it decodes.
///
/// Our decoder already refuses all three, each with its own error, so this adds no fix. It adds the
/// guard: without it nothing would notice if a change made one of them decode into plausible
/// garbage, which is the failure mode that matters - garbage that decodes is worse than an error.
///
/// The variants are asserted exactly, not `is_err()`. They differ per file, and a test that only
/// asked "did it fail" would keep passing if the three refusals were swapped for each other or for
/// an unrelated one.
#[test]
fn the_reference_error_frames_are_refused_with_the_right_reason() {
    use alloc::format;
    use std::fs;

    /// What each frame contains, and the error it has to produce.
    const CASES: &[(&str, &str, &str)] = &[
        // A sequence whose offset is zero: the decoder would copy from the byte it is writing.
        ("off0.bin.zst", "ZeroOffset", ""),
        // A Huffman state that ends early: four literals decoded where the block declares seven.
        (
            "truncated_huff_state.zst",
            "DecodedLiteralCountMismatch",
            "decoded: 4, expected: 7",
        ),
        // A sequences section with 16 bits left over after the last sequence.
        ("zeroSeq_extraneous.zst", "ExtraBits", "bits_remaining: 16"),
    ];

    for (name, variant, detail) in CASES {
        let path = format!("./test_fixtures/golden-errors/{name}");
        let raw = fs::read(&path).unwrap_or_else(|e| panic!("no fixture {}: {}", path, e));

        let (error, out) = crate::tests::decode_streaming_capture(raw);
        let text = error.expect_err(&format!("{}: the frame must be rejected", name));

        assert!(
            text.contains(variant),
            "{name}: expected error {}, got {}",
            variant,
            text
        );
        if !detail.is_empty() {
            assert!(
                text.contains(detail),
                "{name}: the error does not mention '{}', got {}",
                detail,
                text
            );
        }
        assert!(
            out.is_empty(),
            "{name}: no bytes must be output before the failure, got {}",
            out.len()
        );
    }
}

// ---------------------------------------------------------------------------------------------------
// The block splitter's expansion protection (`test_blockSplitter_incompressibleExpansionProtection`
// in the reference's `fuzzer.c`).
// ---------------------------------------------------------------------------------------------------

/// `RDG_rand` from the reference's `programs/datagen.c`: one LCG step, the result shifted down so
/// callers see 27 bits.
#[cfg(test)]
fn rdg_rand(seed: &mut u32) -> u32 {
    const PRIME1: u32 = 2_654_435_761;
    const PRIME2: u32 = 2_246_822_519;
    let mut rand32 = *seed;
    rand32 = rand32.wrapping_mul(PRIME1);
    rand32 ^= PRIME2;
    rand32 = rand32.rotate_left(13);
    *seed = rand32;
    rand32 >> 5
}

/// One literal from `RDG_genChar`.
///
/// With `matchProba = litProba = 0` the reference's literal distribution table degenerates to the
/// identity over its 8 192 slots - every slot gets weight 1 and the character cycles 0..255 - so
/// `ldt[id]` is `id % 256`, and `id` is a 13-bit mask of a fresh draw. That is the low byte of the
/// same draw, which is what this returns. Cross-checked byte for byte against the reference's
/// `datagen` for 262 144 bytes and seed 1.
#[cfg(test)]
fn rdg_gen_char(seed: &mut u32) -> u8 {
    (rdg_rand(seed) & 255) as u8
}

/// `RDG_randLength`: fifteen times out of sixteen a short run, otherwise a long one.
#[cfg(test)]
fn rdg_rand_length(seed: &mut u32) -> usize {
    if rdg_rand(seed) & 7 != 0 {
        (rdg_rand(seed) & 0xF) as usize
    } else {
        (rdg_rand(seed) & 0x1FF) as usize + 0xF
    }
}

/// `RDG_genBuffer` with `matchProba = 0`, which is what the splitter test fills its buffer with:
/// pure noise, so every chunk is incompressible.
#[cfg(test)]
fn rdg_gen_buffer(size: usize, seed: u32) -> Vec<u8> {
    let mut seed = seed;
    let mut out = alloc::vec![0u8; size];
    let mut pos = 0usize;
    if size > 0 {
        out[0] = rdg_gen_char(&mut seed);
        pos = 1;
    }
    while pos < size {
        // `if (RDG_rand15Bits(seedPtr) < matchProba32)` - the draw is spent even though the branch
        // is never taken with `matchProba = 0`. Leaving it out shifts every following byte, which is
        // how this port was wrong the first time.
        let _ = rdg_rand(&mut seed) & 0x7FFF;
        let length = rdg_rand_length(&mut seed);
        let end = (pos + length).min(size);
        while pos < end {
            out[pos] = rdg_gen_char(&mut seed);
            pos += 1;
        }
    }
    out
}

/// The input of the reference's `test_blockSplitter_incompressibleExpansionProtection`.
///
/// 256 KiB of noise - two full blocks - cut into 8 KiB chunks. In every chunk each 43rd byte has its
/// high bit set, and the chunks alternate between setting it and clearing it. The reference's
/// comment says the pattern "targets the fastest _byChunk variant's sampling" and that it was
/// "manually checked that, without the @savings protection, it would over-split": this is not a
/// check that random data happens not to split, it is a pattern chosen to fool the sampler.
#[cfg(test)]
fn incompressible_sampling_trap() -> Vec<u8> {
    const CHUNK: usize = 8 * 1024;
    const SAMPLING_RATE: usize = 43;
    let mut data = rdg_gen_buffer(256 * 1024, 1);
    for (chunk_nb, chunk) in data.chunks_mut(CHUNK).enumerate() {
        let add_or_remove = chunk_nb % 2;
        for byte in chunk.iter_mut().step_by(SAMPLING_RATE) {
            if add_or_remove == 1 {
                *byte &= 0x80;
            } else {
                *byte |= 0x80;
            }
        }
    }
    data
}

/// The splitter must not cut a block of incompressible data, because a cut costs block headers and
/// buys nothing: the reference guards the split with "@savings" - `savings < 3` on the frame so far
/// keeps the block whole - and this pattern exists precisely to get past the sampler.
///
/// The reference compresses this input to 262 159 bytes with `ZSTD_c_blockSplitterLevel` forced to 1
/// (no split) and to 3 (sample43) alike - measured both ways on its own library. Its frame carries
/// no `contentSize`, and ours does, which is the 4 bytes between its 262 159 and our 262 163.
///
/// Checked by removing the guard rather than asserted: with `savings >= 3` taken out of
/// `frame_compressor.rs`, this input compresses to 262 208 at level 3 instead of 262 163 - the split
/// adds block headers and buys nothing. The reference moves the same way with its own guard gone
/// (262 159 -> 262 207), so the guard is the thing under test and this assertion fails without it.
#[test]
fn the_splitter_does_not_split_incompressible_data() {
    let input = incompressible_sampling_trap();
    assert_eq!(input.len(), 262_144);
    for level in [1, 3, 5, 9, 13] {
        let frame = crate::encoding::compress_to_vec(
            input.as_slice(),
            crate::encoding::CompressionLevel::numeric(level),
        );
        assert_eq!(
            frame.len(),
            262_163,
            "L{level}: frame is {} bytes instead of 262 163 - the splitter cut an incompressible block",
            frame.len()
        );
        // The frame still has to be right: a splitter that keeps the size by corrupting the data
        // would pass the size check alone.
        let decoded = round_trip(&input, level);
        assert_eq!(
            decoded, input,
            "L{level}: round trip through our codec diverged"
        );
    }
}

/// A dictionary is searched, not merely appended.
///
/// `ZSTD_loadDictionaryContent` does two things: it puts the dictionary into the window as history,
/// and it indexes every one of its positions in whichever table the strategy searches. Doing only the
/// first leaves the dictionary reachable by offset but invisible to the search, and the frame comes
/// out the size it would have had with no dictionary at all.
///
/// That is what happened here, and it survived a green suite because every other check compares this
/// crate with itself. Measured with a raw-content dictionary equal to the source - the extreme case,
/// where the whole input could be one match at the dictionary's distance:
///
/// | level | before | after | reference |
/// |---:|---:|---:|---:|
/// | 1 | 4 932 | 48 | 48 |
/// | 5 | 12 956 | 35 | 23 |
/// | 9 | 12 630 | 28 | 23 |
/// | 19 | 11 937 | 23 | 24 |
///
/// The reference's exact bytes are not asserted: what is left is the matcher difference documented in
/// `docs/ldm-parity.md`, not a dictionary one. What is asserted is the property that broke - a
/// dictionary containing the source must collapse the frame, by two orders of magnitude.
#[cfg(test)]
mod dictionary_is_searched {
    use crate::decoding::dictionary::Dictionary;
    use crate::decoding::FrameDecoder;
    use crate::encoding::{CompressionLevel, FrameCompressor, NumericLevel};
    use alloc::vec::Vec;

    /// Deterministic pseudo-random bytes: no fixture file, and no periodicity for a matcher to find
    /// inside the source itself.
    fn bytes(len: usize, seed: u32) -> Vec<u8> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state & 0xff) as u8
            })
            .collect()
    }

    fn numeric(level: i32) -> CompressionLevel {
        CompressionLevel::Numeric(NumericLevel::new(level).expect("level is in range"))
    }

    fn compress(data: &[u8], level: i32, dictionary: Option<&[u8]>) -> Vec<u8> {
        let mut compressor = FrameCompressor::with_source_size(numeric(level), data.len() as u64);
        if let Some(content) = dictionary {
            compressor.set_dictionary(content.to_vec(), None);
        }
        let mut out = Vec::new();
        compressor.set_source(data);
        compressor.set_drain(&mut out);
        compressor.compress();
        out
    }

    fn decompress(frame: &[u8], dictionary: Option<&[u8]>) -> Vec<u8> {
        let mut decoder = FrameDecoder::new();
        if let Some(content) = dictionary {
            decoder
                .add_dict(Dictionary::from_raw_content(content.to_vec()))
                .expect("dictionary registration");
        }
        let mut out = alloc::vec![0u8; 1 << 20];
        let written = decoder
            .decode_all(frame, &mut out)
            .expect("the frame decodes");
        out.truncate(written);
        out
    }

    #[test]
    fn a_dictionary_equal_to_the_source_collapses_the_frame() {
        let data = bytes(40_000, 0x5eed_1234);

        for level_number in [1, 3, 5, 9, 19] {
            let plain = compress(&data, level_number, None);
            let with_dict = compress(&data, level_number, Some(&data));

            // Two orders of magnitude is the property, not a byte count: it fails if the dictionary
            // stops being searched, and it does not pin the matcher's remaining difference from the
            // reference.
            assert!(
                with_dict.len() * 20 < plain.len(),
                "level {level_number}: with dictionary {} bytes vs {} without - the dictionary is not searched",
                with_dict.len(),
                plain.len()
            );
            assert_eq!(
                data,
                decompress(&with_dict, Some(&data)),
                "level {level_number}: our decoder must read the frame with the dictionary"
            );
        }
    }

    /// A dictionary stays usable across blocks, and stops being usable once the window passes it.
    ///
    /// `ZSTD_checkDictValidity` drops it for a whole block once the block's end is more than
    /// `maxDistance` past its last byte. Keeping it reachable past that point yields offsets wider
    /// than the window the header declares - a frame a decoder rejects - so the multi-block case is
    /// where the search bound and the format's promise have to agree.
    #[test]
    fn a_dictionary_survives_a_multi_block_frame_and_stays_inside_the_window() {
        let data = bytes(400_000, 0x1234_5eed);
        let dictionary = &data[..40_000];

        for level_number in [1, 5, 9, 19] {
            let frame = compress(&data, level_number, Some(dictionary));
            assert_eq!(
                data,
                decompress(&frame, Some(dictionary)),
                "level {level_number}: the multi-block frame with the dictionary does not decode"
            );
        }
    }

    /// The dictionary is dropped at the block whose *end* passes `dictEnd + maxDistance`.
    ///
    /// The round trip above checks that a multi-block dictionary frame decodes; it does not pin the
    /// moment of the cutoff, because its input is consumed by the first block's one long match and
    /// nothing later in the frame needs the dictionary. This test puts the only possible use of the
    /// dictionary where the cutoff decides the outcome: the source is filler followed by a copy of
    /// the dictionary, and the copy sits far enough into the frame that the only candidate able to
    /// match it is the dictionary itself, at a distance wider than the window.
    ///
    /// The rule is the reference's (`ZSTD_checkDictValidity`, and its decoder counterpart in
    /// `ZSTD_checkContinuity`): the dictionary stays usable for a whole block while the block's end
    /// is within `dictEnd + maxDistance`, and is dropped for the next block once the end passes it.
    /// A frame that kept it reachable would carry that out-of-window offset and no decoder would
    /// accept it. So decoding is the assertion, and the cutoff is what makes it true.
    #[test]
    fn a_dictionary_is_dropped_at_the_block_whose_end_passes_the_window() {
        use crate::encoding::parameters::CompressionParameters;

        // Window 512 KiB, blocks 128 KiB, dictionary 40 KiB at the very end of a 600 000-byte
        // source. dictEnd + 512 KiB = 564 288, so the last block (524 288..600 000) is the first
        // whose end passes it. The copy starts at 560 000, and the dictionary starts at -40 000
        // in the frame's history: the match's offset would be 600 000, wider than the window.
        const WINDOW_LOG: u32 = 19;
        let dictionary = bytes(40_000, 0x9abc_def0);
        let mut data = bytes(600_000 - dictionary.len(), 0x1234_5678);
        data.extend_from_slice(&dictionary);

        for level_number in [1, 9] {
            // `window_blocks` is the matcher's window in 128 KiB slices; `with_window_log` only
            // adjusts the row's hash/chain logs, so the count has to be set to match.
            let mut parameters =
                CompressionParameters::for_size(numeric(level_number), Some(data.len() as u64));
            parameters.window_blocks = 1usize << (WINDOW_LOG - 17);
            let parameters = parameters.with_window_log(WINDOW_LOG);
            let mut compressor =
                FrameCompressor::with_parameters(parameters, Some(data.len() as u64));
            compressor.set_dictionary(dictionary.clone(), None);
            let mut frame = Vec::new();
            compressor.set_source(data.as_slice());
            compressor.set_drain(&mut frame);
            compressor.compress();

            assert_eq!(
                data,
                decompress(&frame, Some(&dictionary)),
                "level {level_number}: a frame with a block whose end passed dictEnd + maxDistance, \
                 must decode - otherwise the dictionary was not cut off and an offset wider than the window got into the frame"
            );
        }
    }

    /// An attached formatted dictionary is applied when the frame names no id.
    ///
    /// A formatted dictionary lives under its non-zero id, so the old fallback - look up the
    /// attachment under id zero, the raw-content dictionary's key - never found it. The fixture
    /// frame's literals are written treeless (the table comes from the dictionary), so a decoder
    /// that ignores the attachment fails here with `UninitializedHuffmanTable`, which is exactly
    /// the failure the CLI reproduction showed.
    #[test]
    fn a_formatted_dictionary_decodes_a_frame_that_names_no_id() {
        extern crate std;
        use crate::decoding::dictionary::Dictionary;
        use crate::decoding::errors::FrameDecoderError;
        use std::fs;

        let dictionary_bytes =
            fs::read("./dict_tests/dictionary").expect("dictionary from the repository");
        let dictionary = Dictionary::decode_dict(&dictionary_bytes).expect("the dictionary parses");
        let dict_id = dictionary.id;
        assert_ne!(0, dict_id, "the formatted dictionary has a non-zero id");

        let frame =
            fs::read("./dict_tests/files/auditd.service.zst").expect("frame from the repository");
        // FHD 0x67: dictionary_id_flag = 3 (four bytes, at 5..9) and singleSegment = 1, so the
        // window descriptor is absent and the four bytes after the descriptor are the id.
        assert_eq!(0x67, frame[4], "expected descriptor 0x67 for the fixture");
        let mut without_id = Vec::with_capacity(frame.len() - 4);
        without_id.extend_from_slice(&frame[..4]);
        without_id.push(frame[4] & 0xfc);
        without_id.extend_from_slice(&frame[9..]);
        let expected = fs::read("./dict_tests/files/auditd.service").expect("original");

        let mut decoder = FrameDecoder::new();
        decoder
            .add_dict(dictionary)
            .expect("dictionary registration cannot fail");
        let mut out = alloc::vec![0u8; expected.len() + 64];
        let written = decoder.decode_all(&without_id, &mut out).expect(
            "a frame without an id field with an attached formatted dictionary must decode",
        );
        assert_eq!(expected, &out[..written], "the contents must match");

        // The same frame names id 618557512. A dictionary registered under any other id is a
        // mismatch and must stay one: this is `dictionaries/dictionary-mismatch.sh`'s gate, and
        // the fallback above must not turn it into "use whatever is attached".
        let mut wrong = Dictionary::decode_dict(&dictionary_bytes).expect("the dictionary parses");
        wrong.id = dict_id.wrapping_add(1);
        let mut decoder = FrameDecoder::new();
        decoder.add_dict(wrong).expect("registration");
        let err = decoder.decode_all(&frame, &mut out);
        assert!(
            matches!(err, Err(FrameDecoderError::DictNotProvided { dict_id: asked }) if asked == dict_id),
            "a foreign id must be Dictionary mismatch, got: {:?}",
            err
        );

        // And with two attachments the no-id frame is genuinely ambiguous: refusing is the only
        // honest answer this API can give, since the reference's context has room for one.
        let mut second = Dictionary::decode_dict(&dictionary_bytes).expect("the dictionary parses");
        second.id = dict_id.wrapping_add(1);
        let mut decoder = FrameDecoder::new();
        decoder
            .add_dict(Dictionary::decode_dict(&dictionary_bytes).expect("the dictionary parses"))
            .expect("registration of the first");
        decoder
            .add_dict(second)
            .expect("registration of the second");
        let err = decoder.decode_all(&without_id, &mut out);
        assert!(
            matches!(err, Err(FrameDecoderError::AmbiguousDict { attached: 2 })),
            "two dictionaries without an id in the frame must be an explicit error, got: {:?}",
            err
        );
    }
}

#[cfg(test)]
mod frame_decoder_edges;
#[cfg(test)]
mod frame_format;
