//! Boundary and accessor tests for `decoding/frame_decoder.rs`.
//!
//! These live in the library test target on purpose: the mutation measurement runs `--lib`, so
//! an integration test in `ruzstd/tests/` cannot kill a mutant in this module.

use alloc::vec;
use alloc::vec::Vec;

use crate::decoding::errors::{FrameDecoderError, LegacyDecodeError, ReadFrameHeaderError};
use crate::decoding::{
    decode_stream_in_size, decode_stream_out_size, BlockDecodingStrategy, FrameDecoder,
    FrameFormat, DEFAULT_MAX_WINDOW_SIZE,
};
use crate::io::Read;

extern crate std;

/// Run a test body in a worker thread and fail the process if it does not finish within 30 s.
///
/// A mutation that breaks progress inside a decoding loop would otherwise hang the lib test
/// binary until cargo-mutants' 300 s cap and be reported TIMEOUT instead of CAUGHT. A panic in
/// the worker is re-raised unchanged in the test thread; a timeout prints and exits 101 so the
/// whole harness stops without waiting on other stuck tests.
fn with_deadline<T, F>(what: &'static str, f: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = sender.send(result);
    });
    match receiver.recv_timeout(std::time::Duration::from_secs(30)) {
        Ok(Ok(value)) => value,
        Ok(Err(payload)) => std::panic::resume_unwind(payload),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            std::eprintln!("{}: did not finish within 30 s (deadline)", what);
            std::process::exit(101);
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            panic!("{}: worker thread did not send a result", what)
        }
    }
}

const BLOCK: &[u8] = include_bytes!("../../tests/fixtures/legacy/block.txt");
const V02: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v02.zst");
const V03: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v03.zst");
const V04: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v04.zst");
const V05: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v05.zst");
const V06: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v06.zst");
const V07: &[u8] = include_bytes!("../../tests/fixtures/legacy/frame_v07.zst");

/// A v1.x frame header with a 1 KiB window and optional content checksum flag.
fn v1_header(checksum: bool) -> Vec<u8> {
    vec![
        0x28,
        0xb5,
        0x2f,
        0xfd,
        if checksum { 0x04 } else { 0 },
        0x00,
    ]
}

/// Pack a three-byte block header: `last | type << 1 | size << 3`.
fn block_header(last: bool, kind: u8, size: usize) -> [u8; 3] {
    let value = if last { 1 } else { 0 } | (u32::from(kind & 3) << 1) | ((size as u32) << 3);
    [value as u8, (value >> 8) as u8, (value >> 16) as u8]
}

/// A v1.x frame made of raw blocks. The checksum bytes are arbitrary; the decoder records them
/// but does not validate content checksums here.
fn raw_frame(checksum: bool, chunks: &[&[u8]]) -> Vec<u8> {
    let mut frame = v1_header(checksum);
    for (index, chunk) in chunks.iter().enumerate() {
        let last = index + 1 == chunks.len();
        frame.extend_from_slice(&block_header(last, 0, chunk.len()));
        frame.extend_from_slice(chunk);
    }
    if checksum {
        frame.extend_from_slice(&0x1234_5678u32.to_le_bytes());
    }
    frame
}

/// Build a v0.7 frame around one raw block, mirroring the integration test helper.
fn v07_raw_frame(
    descriptor: u8,
    window: Option<u8>,
    dictionary_id: &[u8],
    content_size: &[u8],
    data: &[u8],
) -> Vec<u8> {
    let mut frame = vec![0x27, 0xb5, 0x2f, 0xfd, descriptor];
    if let Some(window) = window {
        frame.push(window);
    }
    frame.extend_from_slice(dictionary_id);
    frame.extend_from_slice(content_size);
    let length = data.len();
    frame.extend_from_slice(&[
        0x40 | ((length >> 16) & 7) as u8,
        (length >> 8) as u8,
        length as u8,
    ]);
    frame.extend_from_slice(data);
    frame.extend_from_slice(&[0xc0, 0x00, 0x00]);
    frame
}

fn decode_legacy_into(frame: &[u8]) -> (FrameDecoder, Vec<u8>) {
    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 1024];
    let written = decoder.decode_all(frame, &mut output).unwrap();
    output.truncate(written);
    (decoder, output)
}

#[test]
fn frame_decoder_constants_and_format_accessors_match_literals() {
    with_deadline(
        "frame_decoder_constants_and_format_accessors_match_literals",
        move || {
            const IN: usize = decode_stream_in_size();
            const OUT: usize = decode_stream_out_size();
            assert_eq!(IN, 131_075);
            assert_eq!(OUT, 131_072);
            assert_eq!(IN, OUT + 3);
            assert_eq!(DEFAULT_MAX_WINDOW_SIZE, 134_217_728);
            assert_eq!(DEFAULT_MAX_WINDOW_SIZE, 128 * 1024 * 1024);

            let mut decoder = FrameDecoder::new();
            assert_eq!(decoder.format(), FrameFormat::V1);
            assert_eq!(decoder.detected_format(), None);
            assert_eq!(decoder.legacy_window_log(), None);
            assert_eq!(decoder.legacy_window_size(), None);
            assert_eq!(decoder.legacy_dictionary_id(), None);
            assert!(!decoder.legacy_checksum_flag());
            assert!(!decoder.content_checksum_flag());
            assert_eq!(decoder.buffered_chunk_input(), 0);
            let mut sink = [0u8; 4];
            assert_eq!(decoder.drain_decoded(&mut sink).unwrap(), 0);

            decoder.set_format(FrameFormat::V07);
            assert_eq!(decoder.format(), FrameFormat::V07);
            decoder.set_format(FrameFormat::Zstd1Magicless);
            assert_eq!(decoder.format(), FrameFormat::Zstd1Magicless);
            decoder.set_format(FrameFormat::V04);
            assert_eq!(decoder.format(), FrameFormat::V04);
        },
    );
}

#[test]
fn legacy_frame_accessors_report_exact_header_fields() {
    with_deadline(
        "legacy_frame_accessors_report_exact_header_fields",
        move || {
            type LegacyCase = (
                &'static [u8],
                FrameFormat,
                Option<u8>,
                Option<u64>,
                Option<u32>,
                bool,
            );
            let cases: [LegacyCase; 6] = [
                (V02, FrameFormat::V02, None, None, None, false),
                (V03, FrameFormat::V03, None, None, None, false),
                (V04, FrameFormat::V04, Some(11), Some(2048), None, false),
                (V05, FrameFormat::V05, Some(11), Some(2048), None, false),
                (V06, FrameFormat::V06, Some(14), Some(16384), None, false),
                (V07, FrameFormat::V07, None, Some(239), None, false),
            ];
            for (frame, format, window_log, window_size, dict_id, checksum) in cases {
                let (decoder, output) = decode_legacy_into(frame);
                assert_eq!(output, BLOCK, "{format:?} output");
                assert_eq!(decoder.detected_format(), Some(format));
                assert_eq!(decoder.format(), FrameFormat::V1);
                assert_eq!(
                    decoder.legacy_window_log(),
                    window_log,
                    "{format:?} windowLog"
                );
                assert_eq!(
                    decoder.legacy_window_size(),
                    window_size,
                    "{format:?} windowSize"
                );
                assert_eq!(decoder.legacy_dictionary_id(), dict_id, "{format:?} dictId");
                assert_eq!(
                    decoder.legacy_checksum_flag(),
                    checksum,
                    "{format:?} checksum"
                );
                assert_eq!(
                    decoder.content_checksum_flag(),
                    checksum,
                    "{format:?} checksum flag"
                );
                assert_eq!(decoder.blocks_decoded(), 1);
                assert_eq!(decoder.bytes_read_from_source(), frame.len() as u64);
                assert_eq!(decoder.content_size(), 239);
                assert!(decoder.is_finished());
            }

            let data = b"fractional window";
            for (window_descriptor, window_log, window_size) in [
                (0x00u8, 10u8, 1024u64),
                (0x07, 10, 1024 + 128 * 7),
                (0x0f, 11, 2048 + 256 * 7),
                (0x7f, 25, (1u64 << 25) + ((1u64 << 25) >> 3) * 7),
            ] {
                let frame = v07_raw_frame(0x00, Some(window_descriptor), &[], &[], data);
                let (decoder, output) = decode_legacy_into(&frame);
                assert_eq!(output, data);
                assert_eq!(decoder.legacy_window_log(), Some(window_log));
                assert_eq!(decoder.legacy_window_size(), Some(window_size));
                assert_eq!(decoder.legacy_dictionary_id(), None);
                assert!(!decoder.legacy_checksum_flag());
            }

            for (descriptor, dict_bytes, expected) in [
                (0x01u8, &[0x7bu8][..], Some(0x7b)),
                (0x03, &[0x78, 0x56, 0x34, 0x12][..], Some(0x1234_5678)),
                (0x03, &[0, 0, 0, 0][..], None),
            ] {
                let frame = v07_raw_frame(descriptor, Some(0x00), dict_bytes, &[], data);
                let (decoder, output) = decode_legacy_into(&frame);
                assert_eq!(output, data);
                assert_eq!(decoder.legacy_dictionary_id(), expected);
            }

            // v0.7 checksum flag, direct mode: no window byte, window is the content size.
            let frame = v07_raw_frame(0x24, None, &[], &[data.len() as u8], data);
            let (decoder, output) = decode_legacy_into(&frame);
            assert_eq!(output, data);
            assert_eq!(decoder.detected_format(), Some(FrameFormat::V07));
            assert!(decoder.legacy_checksum_flag());
            assert!(decoder.content_checksum_flag());
            assert_eq!(decoder.legacy_window_log(), None);
            assert_eq!(decoder.legacy_window_size(), Some(data.len() as u64));
            assert_eq!(decoder.legacy_dictionary_id(), None);
        },
    );
}

#[test]
fn v1_getters_reset_dispatch_and_window_equality() {
    with_deadline("v1_getters_reset_dispatch_and_window_equality", move || {
        use crate::common::MAGIC_NUM;

        let frame_ck = raw_frame(true, &[b"abcd"]);
        let mut decoder = FrameDecoder::new();
        decoder.reset(frame_ck.as_slice()).unwrap();
        assert_eq!(decoder.detected_format(), Some(FrameFormat::V1));
        assert_eq!(decoder.format(), FrameFormat::V1);
        assert!(decoder.content_checksum_flag());
        assert!(!decoder.legacy_checksum_flag());
        assert_eq!(decoder.legacy_window_log(), None);
        assert_eq!(decoder.legacy_window_size(), None);
        assert_eq!(decoder.legacy_dictionary_id(), None);
        let mut output = [0u8; 16];
        assert_eq!(decoder.decode_all(&frame_ck, &mut output).unwrap(), 4);
        assert_eq!(&output[..4], b"abcd");
        assert_eq!(decoder.get_checksum_from_data(), Some(0x1234_5678));
        assert!(decoder.is_finished());

        let frame_no = raw_frame(false, &[b"efgh"]);
        decoder.reset(frame_no.as_slice()).unwrap();
        assert_eq!(decoder.detected_format(), Some(FrameFormat::V1));
        assert!(!decoder.content_checksum_flag());
        assert_eq!(decoder.get_checksum_from_data(), None);
        assert!(!decoder.is_finished());

        // reset with a requested legacy version refuses bytes of another legacy version
        let mut decoder = FrameDecoder::new();
        decoder.set_format(FrameFormat::V02);
        match decoder.reset(V03) {
            Err(FrameDecoderError::UnsupportedLegacyVersion { version: 2 }) => {}
            other => panic!("expected version 2 refusal, got {:?}", other),
        }
        decoder.set_format(FrameFormat::V02);
        decoder.reset(V02).unwrap();
        assert_eq!(decoder.detected_format(), Some(FrameFormat::V02));

        // A requested legacy format refuses a v1.x frame by magic.
        let mut decoder = FrameDecoder::new();
        decoder.set_format(FrameFormat::V03);
        match decoder.reset(frame_no.as_slice()) {
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::BadMagicNumber(
                magic,
            ))) => assert_eq!(magic, MAGIC_NUM),
            other => panic!("expected BadMagicNumber, got {:?}", other),
        }

        // reset on garbage is an error, and reset after a legacy frame clears the legacy state.
        let mut decoder = FrameDecoder::new();
        match decoder.reset(b"plain text, not zstd".as_slice()) {
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::BadMagicNumber(
                _,
            ))) => {}
            other => panic!("expected BadMagicNumber, got {:?}", other),
        }
        decoder.reset(V07).unwrap();
        assert_eq!(decoder.detected_format(), Some(FrameFormat::V07));
        decoder.reset(frame_no.as_slice()).unwrap();
        assert_eq!(decoder.detected_format(), Some(FrameFormat::V1));
        assert_eq!(decoder.legacy_window_log(), None);
        assert_eq!(decoder.legacy_window_size(), None);
        assert_eq!(decoder.legacy_dictionary_id(), None);
        assert!(!decoder.legacy_checksum_flag());

        // check_window_size allows a window equal to the configured limit and rejects limit - 1.
        let header = v1_header(false); // window descriptor 0 => 1024-byte window
        let mut decoder = FrameDecoder::new();
        decoder.set_max_window_size(1024);
        decoder
            .reset(header.as_slice())
            .expect("equal limit is allowed");
        assert_eq!(decoder.detected_format(), Some(FrameFormat::V1));
        let mut decoder = FrameDecoder::new();
        decoder.set_max_window_size(1023);
        match decoder.reset(header.as_slice()) {
            Err(FrameDecoderError::WindowSizeTooBig {
                requested: 1024,
                max: 1023,
            }) => {}
            other => panic!("expected WindowSizeTooBig, got {:?}", other),
        }
    });
}

#[test]
fn legacy_frame_partial_reads_track_exact_positions() {
    with_deadline(
        "legacy_frame_partial_reads_track_exact_positions",
        move || {
            let mut decoder = FrameDecoder::new();
            decoder.reset(V04).unwrap();
            assert_eq!(decoder.can_collect(), 239);
            let mut first = [0u8; 5];
            assert_eq!(decoder.drain_decoded(&mut first).unwrap(), 5);
            assert_eq!(&first, &BLOCK[..5]);
            assert_eq!(decoder.can_collect(), 234);
            let mut second = [0u8; 7];
            assert_eq!(decoder.drain_decoded(&mut second).unwrap(), 7);
            assert_eq!(&second, &BLOCK[5..12]);
            assert_eq!(decoder.can_collect(), 227);
            let mut third = [0u8; 3];
            assert_eq!(Read::read(&mut decoder, &mut third).unwrap(), 3);
            assert_eq!(&third, &BLOCK[12..15]);
            assert_eq!(decoder.can_collect(), 224);
            let mut rest = Vec::new();
            assert_eq!(decoder.collect_to_writer(&mut rest).unwrap(), 224);
            assert_eq!(&rest[..], &BLOCK[15..]);
            assert_eq!(decoder.can_collect(), 0);
            let mut one = [0u8; 1];
            assert_eq!(decoder.drain_decoded(&mut one).unwrap(), 0);
            assert_eq!(decoder.collect_to_writer(&mut rest).unwrap(), 0);
        },
    );
}

#[test]
fn decode_blocks_strategies_and_counters_are_exact() {
    with_deadline(
        "decode_blocks_strategies_and_counters_are_exact",
        move || {
            let parts: [&[u8]; 4] = [b"abcde", b"fghijk", b"lmnopqr", b"stuvwxyz"];
            let frame = raw_frame(false, &parts[..]);

            let mut decoder = FrameDecoder::new();
            let mut source = frame.as_slice();
            decoder.init(&mut source).unwrap();
            assert_eq!(decoder.bytes_read_from_source(), 6);
            let done = decoder
                .decode_blocks(&mut source, BlockDecodingStrategy::All)
                .unwrap();
            assert!(done);
            assert_eq!(decoder.blocks_decoded(), 4);
            assert_eq!(decoder.bytes_read_from_source(), frame.len() as u64);
            let mut collected = Vec::new();
            decoder.collect_to_writer(&mut collected).unwrap();
            assert_eq!(&collected[..], b"abcdefghijklmnopqrstuvwxyz");

            // UptoBlocks(2): two blocks per call, with the call boundary counted from the call start.
            let mut decoder = FrameDecoder::new();
            let mut source = frame.as_slice();
            decoder.init(&mut source).unwrap();
            assert!(!decoder
                .decode_blocks(&mut source, BlockDecodingStrategy::UptoBlocks(2))
                .unwrap());
            assert_eq!(decoder.blocks_decoded(), 2);
            assert_eq!(decoder.bytes_read_from_source(), 6 + (3 + 5) + (3 + 6));
            assert!(decoder
                .decode_blocks(&mut source, BlockDecodingStrategy::UptoBlocks(2))
                .unwrap());
            assert_eq!(decoder.blocks_decoded(), 4);
            assert_eq!(decoder.bytes_read_from_source(), frame.len() as u64);

            // UptoBytes(8): 5 bytes then 11 bytes crosses the threshold after the second block; the
            // second call starts with 11 bytes already in the buffer.
            let mut decoder = FrameDecoder::new();
            let mut source = frame.as_slice();
            decoder.init(&mut source).unwrap();
            assert!(!decoder
                .decode_blocks(&mut source, BlockDecodingStrategy::UptoBytes(8))
                .unwrap());
            assert_eq!(decoder.blocks_decoded(), 2);
            assert!(decoder
                .decode_blocks(&mut source, BlockDecodingStrategy::UptoBytes(8))
                .unwrap());
            assert_eq!(decoder.blocks_decoded(), 4);

            // Checksum bytes and block headers are counted exactly on the reader path.
            let checked = raw_frame(true, &[b"abcd"]);
            let mut decoder = FrameDecoder::new();
            let mut source = checked.as_slice();
            decoder.init(&mut source).unwrap();
            assert_eq!(decoder.bytes_read_from_source(), 6);
            assert!(decoder
                .decode_blocks(&mut source, BlockDecodingStrategy::All)
                .unwrap());
            assert_eq!(decoder.blocks_decoded(), 1);
            assert_eq!(decoder.bytes_read_from_source(), checked.len() as u64);
            assert_eq!(decoder.bytes_read_from_source(), 17);
            assert_eq!(decoder.get_checksum_from_data(), Some(0x1234_5678));
            assert!(decoder.is_finished());

            // A legacy frame is already decoded; decode_blocks is a true no-op.
            let mut decoder = FrameDecoder::new();
            decoder.reset(V07).unwrap();
            let mut empty: &[u8] = &[];
            assert!(decoder
                .decode_blocks(&mut empty, BlockDecodingStrategy::All)
                .unwrap());
        },
    );
}

#[test]
fn decode_from_to_legacy_and_short_source_boundaries() {
    with_deadline(
        "decode_from_to_legacy_and_short_source_boundaries",
        move || {
            let mut decoder = FrameDecoder::new();
            let mut small = [0u8; 4];
            let (read, written) = decoder.decode_from_to(V07, &mut small).unwrap();
            assert_eq!(read, V07.len());
            assert_eq!(written, 4);
            assert_eq!(&small, &BLOCK[..4]);
            assert_eq!(decoder.can_collect(), 235);
            assert_eq!(decoder.bytes_read_from_source(), V07.len() as u64);
            let (read2, written2) = decoder.decode_from_to(&[], &mut small).unwrap();
            assert_eq!(read2, 0);
            assert_eq!(written2, 4);
            assert_eq!(&small, &BLOCK[4..8]);

            // Empty and 1-2 byte sources after the header are a pause, not a block-header error.
            let header = v1_header(false);
            for len in 0..3usize {
                let mut decoder = FrameDecoder::new();
                decoder.reset(header.as_slice()).unwrap();
                let source = [0u8; 2];
                let mut target = [0u8; 16];
                assert_eq!(
                    decoder.decode_from_to(&source[..len], &mut target).unwrap(),
                    (0, 0)
                );
                assert_eq!(decoder.blocks_decoded(), 0);
                assert!(!decoder.is_finished());
            }

            // Exactly three bytes hold an empty last raw block.
            let mut empty_frame = header.clone();
            empty_frame.extend_from_slice(&block_header(true, 0, 0));
            let mut decoder = FrameDecoder::new();
            decoder.reset(&empty_frame[..6]).unwrap();
            let mut target = [0u8; 16];
            let (read, written) = decoder
                .decode_from_to(&empty_frame[6..], &mut target)
                .unwrap();
            assert_eq!((read, written), (3, 0));
            assert_eq!(decoder.blocks_decoded(), 1);
            assert!(decoder.is_finished());

            // A short raw body is a pause with no block decoded and no bytes counted.
            let mut short_block = header.clone();
            short_block.extend_from_slice(&block_header(true, 0, 5));
            short_block.extend_from_slice(b"abcd");
            let mut decoder = FrameDecoder::new();
            decoder.reset(header.as_slice()).unwrap();
            let mut target = [0u8; 16];
            assert_eq!(
                decoder
                    .decode_from_to(&short_block[6..], &mut target)
                    .unwrap(),
                (0, 0)
            );
            assert_eq!(decoder.blocks_decoded(), 0);
            assert_eq!(decoder.bytes_read_from_source(), 6);
            assert!(!decoder.is_finished());
        },
    );
}

#[test]
fn decode_from_to_complete_blocks_report_exact_counts() {
    with_deadline(
        "decode_from_to_complete_blocks_report_exact_counts",
        move || {
            // Fresh decoder path: init consumes the header, then the block is decoded.
            let frame = raw_frame(false, &[b"abcd"]);
            let mut decoder = FrameDecoder::new();
            let mut target = [0u8; 16];
            let (read, written) = decoder.decode_from_to(&frame, &mut target).unwrap();
            assert_eq!(read, frame.len());
            assert_eq!(written, 4);
            assert_eq!(&target[..4], b"abcd");
            assert_eq!(decoder.blocks_decoded(), 1);
            assert_eq!(decoder.bytes_read_from_source(), frame.len() as u64);

            // A single complete block with an exact body length is decoded, not kept waiting.
            let mut source_decoder = FrameDecoder::new();
            source_decoder.reset(&frame[..6]).unwrap();
            let (read, written) = source_decoder
                .decode_from_to(&frame[6..], &mut target)
                .unwrap();
            assert_eq!(read, frame.len() - 6);
            assert_eq!(written, 4);
            assert_eq!(source_decoder.blocks_decoded(), 1);

            // Two blocks with trailing bytes after the first block: the second is not skipped.
            let two = raw_frame(false, &[b"abcde", b"fgh"]);
            let mut decoder = FrameDecoder::new();
            decoder.reset(&two[..6]).unwrap();
            let mut before = [0u8; 8];
            let (read, written) = decoder.decode_from_to(&two[6..], &mut before).unwrap();
            assert_eq!(read, two.len() - 6);
            assert_eq!(read, (3 + 5) + (3 + 3));
            assert_eq!(written, 8);
            assert_eq!(&before, b"abcdefgh");
            assert_eq!(decoder.blocks_decoded(), 2);
            assert_eq!(decoder.bytes_read_from_source(), two.len() as u64);
            assert!(decoder.is_finished());
        },
    );
}

#[test]
fn decode_from_to_checksum_handoff_and_read_deltas() {
    with_deadline(
        "decode_from_to_checksum_handoff_and_read_deltas",
        move || {
            let frame = raw_frame(true, &[b"abcd"]);
            let checksum = 0x1234_5678u32.to_le_bytes();

            // Full frame in one call: checksum is captured and counted.
            let mut decoder = FrameDecoder::new();
            let mut target = [0u8; 16];
            let (read, written) = decoder.decode_from_to(&frame, &mut target).unwrap();
            assert_eq!((read, written), (17, 4));
            assert_eq!(&target[..4], b"abcd");
            assert!(decoder.is_finished());
            assert_eq!(decoder.get_checksum_from_data(), Some(0x1234_5678));
            assert_eq!(decoder.bytes_read_from_source(), 17);

            // Decode the block without its checksum, then hand the checksum over separately.
            let mut decoder = FrameDecoder::new();
            let (read, written) = decoder.decode_from_to(&frame[..13], &mut target).unwrap();
            assert_eq!((read, written), (13, 4));
            assert_eq!(&target[..4], b"abcd");
            assert!(!decoder.is_finished());
            assert_eq!(decoder.get_checksum_from_data(), None);
            assert_eq!(decoder.bytes_read_from_source(), 13);

            // An empty source in the checksum-only state returns (4, 0) without consuming anything.
            let (read, written) = decoder.decode_from_to(&[], &mut target).unwrap();
            assert_eq!((read, written), (4, 0));
            assert!(!decoder.is_finished());
            assert_eq!(decoder.get_checksum_from_data(), None);

            // Exactly four checksum bytes complete the frame and count all four bytes.
            let (read, written) = decoder.decode_from_to(&checksum, &mut target).unwrap();
            assert_eq!((read, written), (4, 0));
            assert!(decoder.is_finished());
            assert_eq!(decoder.get_checksum_from_data(), Some(0x1234_5678));
            assert_eq!(decoder.bytes_read_from_source(), 17);

            // The read count is the delta of the counter, not its end value.
            let mut decoder = FrameDecoder::new();
            let mut source = frame.as_slice();
            decoder.init(&mut source).unwrap();
            assert_eq!(decoder.bytes_read_from_source(), 6);
            let (read, written) = decoder.decode_from_to(source, &mut target).unwrap();
            assert_eq!(read, 11);
            assert_eq!(written, 4);
            assert_eq!(decoder.bytes_read_from_source(), 17);
        },
    );
}

#[test]
fn decode_all_accepts_empty_input_and_multiple_frames() {
    with_deadline(
        "decode_all_accepts_empty_input_and_multiple_frames",
        move || {
            let mut decoder = FrameDecoder::new();
            let mut sink = [0u8; 8];
            assert_eq!(decoder.decode_all(&[], &mut sink).unwrap(), 0);
            assert_eq!(decoder.detected_format(), None);

            let mut input = raw_frame(false, &[b"ab"]);
            input.extend_from_slice(&raw_frame(false, &[b"cde"]));
            let mut decoder = FrameDecoder::new();
            let mut output = [0u8; 5];
            assert_eq!(decoder.decode_all(&input, &mut output).unwrap(), 5);
            assert_eq!(&output, b"abcde");
        },
    );
}

#[test]
fn decompress_chunk_drains_multiple_reads_and_reports_exact_result() {
    with_deadline(
        "decompress_chunk_drains_multiple_reads_and_reports_exact_result",
        move || {
            let a = vec![0x11u8; 600];
            let b = vec![0x22u8; 600];
            let c = vec![0x33u8; 600];
            let frame = raw_frame(false, &[&a, &b, &c]);
            let mut decoder = FrameDecoder::new();
            let mut output = vec![0u8; 2000];
            let result = decoder.decompress_chunk(&frame, &mut output).unwrap();
            assert_eq!(result.read, frame.len());
            assert_eq!(result.written, 1800);
            assert_eq!(result.remaining, 0);
            assert_eq!(result.frames_finished, 1);
            assert!(result.frame_finished);
            assert!(decoder.at_frame_boundary());
            assert_eq!(&output[..600], &a[..]);
            assert_eq!(&output[600..1200], &b[..]);
            assert_eq!(&output[1200..1800], &c[..]);

            // A complete frame output exactly fills the output: the call stops and keeps the next frame.
            let frame_a = raw_frame(false, &[b"abcd"]);
            let frame_b = raw_frame(false, &[b"efgh"]);
            let mut input = frame_a.clone();
            input.extend_from_slice(&frame_b);
            let mut decoder = FrameDecoder::new();
            let mut small = [0u8; 4];
            let result = decoder.decompress_chunk(&input, &mut small).unwrap();
            assert_eq!(result.read, input.len());
            assert_eq!(result.written, 4);
            assert_eq!(&small, b"abcd");
            assert_eq!(result.frames_finished, 1);
            assert!(result.frame_finished);
            assert_eq!(result.remaining, frame_b.len());
            assert_eq!(decoder.buffered_chunk_input(), frame_b.len());
            assert!(!decoder.at_frame_boundary());
            let result = decoder.decompress_chunk(&[], &mut small).unwrap();
            assert_eq!(result.read, 0);
            assert_eq!(result.written, 4);
            assert_eq!(&small, b"efgh");
            assert_eq!(result.frames_finished, 1);
            assert!(result.frame_finished);
            assert_eq!(result.remaining, 0);
            assert!(decoder.at_frame_boundary());

            // Empty output accepts nothing and leaves buffered input untouched.
            let mut decoder = FrameDecoder::new();
            let mut output = [0u8; 16];
            let partial = decoder.decompress_chunk(&frame[..3], &mut output).unwrap();
            assert_eq!(partial.read, 3);
            assert_eq!(partial.written, 0);
            assert_eq!(partial.remaining, 3);
            assert!(!partial.frame_finished);
            assert_eq!(partial.frames_finished, 0);
            assert_eq!(decoder.buffered_chunk_input(), 3);
            let mut nothing: [u8; 0] = [];
            let result = decoder
                .decompress_chunk(&[0xaa, 0xbb], &mut nothing)
                .unwrap();
            assert_eq!(result.read, 0);
            assert_eq!(result.written, 0);
            assert_eq!(result.remaining, 3);
            assert_eq!(result.frames_finished, 0);
            assert!(!result.frame_finished);
            assert_eq!(decoder.buffered_chunk_input(), 3);
        },
    );
}

#[test]
fn decompress_chunk_skippable_frames_split_across_chunks() {
    with_deadline(
        "decompress_chunk_skippable_frames_split_across_chunks",
        move || {
            let mut first_chunk = Vec::new();
            first_chunk.extend_from_slice(&0x184d_2a50u32.to_le_bytes());
            first_chunk.extend_from_slice(&5u32.to_le_bytes());
            first_chunk.extend_from_slice(b"he");
            let mut decoder = FrameDecoder::new();
            let mut output = [0u8; 16];
            let result = decoder.decompress_chunk(&first_chunk, &mut output).unwrap();
            assert_eq!(result.read, 10);
            assert_eq!(result.written, 0);
            assert_eq!(result.remaining, 0);
            assert_eq!(result.frames_finished, 0);
            assert!(!result.frame_finished);
            assert!(!decoder.at_frame_boundary());
            assert_eq!(decoder.buffered_chunk_input(), 0);

            let frame = raw_frame(false, &[b"abcd"]);
            let mut second_chunk = Vec::new();
            second_chunk.extend_from_slice(b"llo");
            second_chunk.extend_from_slice(&frame);
            let result = decoder
                .decompress_chunk(&second_chunk, &mut output)
                .unwrap();
            assert_eq!(result.read, second_chunk.len());
            assert_eq!(result.written, 4);
            assert_eq!(&output[..4], b"abcd");
            assert_eq!(result.frames_finished, 1);
            assert!(result.frame_finished);
            assert_eq!(result.remaining, 0);
            assert!(decoder.at_frame_boundary());
        },
    );
}

#[test]
fn decompress_chunk_partial_headers_wait_and_malformed_headers_fail() {
    with_deadline(
        "decompress_chunk_partial_headers_wait_and_malformed_headers_fail",
        move || {
            let truncated_inputs: [&[u8]; 6] = [
                &[0x28, 0xb5],
                &[0x28, 0xb5, 0x2f, 0xfd],
                &[0x28, 0xb5, 0x2f, 0xfd, 0x00],
                &[0x28, 0xb5, 0x2f, 0xfd, 0x01, 0x00],
                &[0x28, 0xb5, 0x2f, 0xfd, 0x80, 0x00, 0xaa, 0xbb],
                &[0x50, 0x2a, 0x4d, 0x18],
            ];
            for input in truncated_inputs {
                let mut decoder = FrameDecoder::new();
                let mut output = [0u8; 16];
                let result = decoder.decompress_chunk(input, &mut output).unwrap();
                assert_eq!(result.read, input.len());
                assert_eq!(result.written, 0);
                assert_eq!(result.remaining, input.len());
                assert_eq!(result.frames_finished, 0);
                assert!(!result.frame_finished);
                assert_eq!(decoder.buffered_chunk_input(), input.len());
                assert!(!decoder.at_frame_boundary());
            }

            let mut decoder = FrameDecoder::new();
            let mut output = [0u8; 16];
            match decoder.decompress_chunk(b"plain text, not zstd", &mut output) {
                Err(FrameDecoderError::ReadFrameHeaderError(
                    ReadFrameHeaderError::BadMagicNumber(_),
                )) => {}
                other => panic!("expected BadMagicNumber, got {:?}", other),
            }
        },
    );
}

#[test]
fn decompress_chunk_waits_for_partial_blocks_and_rejects_bad_headers() {
    with_deadline(
        "decompress_chunk_waits_for_partial_blocks_and_rejects_bad_headers",
        move || {
            let header = v1_header(false);

            // Header only and header plus 1/2 bytes of block header: wait with the bytes buffered.
            for extra in 0..3usize {
                let mut input = header.clone();
                input.extend_from_slice(&[0u8; 2][..extra]);
                let mut decoder = FrameDecoder::new();
                let mut output = [0u8; 16];
                let result = decoder.decompress_chunk(&input, &mut output).unwrap();
                assert_eq!(result.read, input.len());
                assert_eq!(result.written, 0);
                assert_eq!(result.remaining, extra);
                assert_eq!(result.frames_finished, 0);
                assert!(!decoder.at_frame_boundary());
            }

            // Exactly a three-byte empty last raw block is enough to finish the frame.
            let mut empty_frame = header.clone();
            empty_frame.extend_from_slice(&block_header(true, 0, 0));
            let mut decoder = FrameDecoder::new();
            let mut output = [0u8; 16];
            let result = decoder.decompress_chunk(&empty_frame, &mut output).unwrap();
            assert_eq!(result.read, empty_frame.len());
            assert_eq!(result.written, 0);
            assert_eq!(result.remaining, 0);
            assert_eq!(result.frames_finished, 1);
            assert!(decoder.at_frame_boundary());

            // A partial raw body waits instead of handing read_exact an incomplete body.
            let mut partial_raw = header.clone();
            partial_raw.extend_from_slice(&block_header(true, 0, 4));
            partial_raw.extend_from_slice(b"ab");
            let mut decoder = FrameDecoder::new();
            let result = decoder.decompress_chunk(&partial_raw, &mut output).unwrap();
            assert_eq!(result.remaining, 5);
            assert_eq!(result.written, 0);
            assert_eq!(result.frames_finished, 0);
            assert_eq!(decoder.blocks_decoded(), 0);

            // A complete RLE block has one body byte regardless of its regenerated size.
            let mut rle = header.clone();
            rle.extend_from_slice(&block_header(true, 1, 1000));
            rle.push(0x5a);
            let mut decoder = FrameDecoder::new();
            let result = decoder.decompress_chunk(&rle, &mut output).unwrap();
            assert_eq!(result.written, 16);
            assert_eq!(result.frames_finished, 1);
            assert!(output.iter().all(|&byte| byte == 0x5a));
            assert_eq!(decoder.blocks_decoded(), 1);
            let mut decoded = vec![0u8; 1000];
            assert_eq!(decoder.drain_decoded(&mut decoded).unwrap(), 984);
            assert!(decoded[..984].iter().all(|&byte| byte == 0x5a));

            // A partial compressed body waits too (the type is not mistaken for reserved/RLE).
            let mut partial_compressed = header.clone();
            partial_compressed.extend_from_slice(&block_header(true, 2, 8));
            partial_compressed.extend_from_slice(&[0xaa, 0xbb]);
            let mut decoder = FrameDecoder::new();
            let result = decoder
                .decompress_chunk(&partial_compressed, &mut output)
                .unwrap();
            assert_eq!(result.written, 0);
            assert_eq!(result.remaining, 5);
            assert_eq!(decoder.blocks_decoded(), 0);

            // Reserved type and oversized size are reported immediately, not waited on.
            let mut reserved = header.clone();
            reserved.extend_from_slice(&block_header(true, 3, 4));
            let mut decoder = FrameDecoder::new();
            assert!(decoder.decompress_chunk(&reserved, &mut output).is_err());

            let mut oversized = header.clone();
            oversized.extend_from_slice(&block_header(true, 0, (128 * 1024) + 1));
            let mut decoder = FrameDecoder::new();
            assert!(decoder.decompress_chunk(&oversized, &mut output).is_err());

            // Exactly MAX_BLOCK_SIZE is legal, so an incomplete body of that size must wait.
            let mut max_block = header.clone();
            max_block.extend_from_slice(&block_header(true, 0, 128 * 1024));
            let mut decoder = FrameDecoder::new();
            let result = decoder.decompress_chunk(&max_block, &mut output).unwrap();
            assert_eq!(result.written, 0);
            assert_eq!(result.remaining, 3);
            assert!(!decoder.at_frame_boundary());

            // A checked last block needs its four checksum bytes before it is ready.
            let checked_header = v1_header(true);
            let mut checked_partial = checked_header.clone();
            checked_partial.extend_from_slice(&block_header(true, 0, 4));
            checked_partial.extend_from_slice(b"abcd");
            let mut decoder = FrameDecoder::new();
            let mut big = [0u8; 32];
            let result = decoder
                .decompress_chunk(&checked_partial, &mut big)
                .unwrap();
            assert_eq!(result.written, 0);
            assert_eq!(result.remaining, 7);
            assert_eq!(result.frames_finished, 0);
            let mut complete = checked_partial.clone();
            complete.extend_from_slice(&0x1234_5678u32.to_le_bytes());
            let result = decoder
                .decompress_chunk(&complete[checked_partial.len()..], &mut big)
                .unwrap();
            assert_eq!(result.written, 4);
            assert_eq!(&big[..4], b"abcd");
            assert_eq!(result.frames_finished, 1);
            assert!(decoder.at_frame_boundary());

            // A non-last block with a checksum flag is ready without the missing checksum.
            let mut two_blocks = checked_header.clone();
            two_blocks.extend_from_slice(&block_header(false, 0, 4));
            two_blocks.extend_from_slice(b"abcd");
            let mut decoder = FrameDecoder::new();
            let result = decoder.decompress_chunk(&two_blocks, &mut big).unwrap();
            assert_eq!(decoder.blocks_decoded(), 1);
            assert_eq!(result.remaining, 0);
            assert_eq!(result.frames_finished, 0);
        },
    );
}

#[test]
fn decompress_chunk_checksum_handoff_from_decode_from_to() {
    with_deadline(
        "decompress_chunk_checksum_handoff_from_decode_from_to",
        move || {
            let frame = raw_frame(true, &[b"abcd"]);
            let body = &frame[..13];
            let checksum = &frame[13..];
            assert_eq!(checksum.len(), 4);

            fn awaiting(body: &[u8]) -> FrameDecoder {
                let mut decoder = FrameDecoder::new();
                let mut target = [0u8; 16];
                let (read, written) = decoder.decode_from_to(body, &mut target).unwrap();
                assert_eq!((read, written), (13, 4));
                assert!(!decoder.is_finished());
                decoder
            }

            // Empty and one-byte pending inputs wait for the remaining checksum bytes.
            let mut decoder = awaiting(body);
            let mut output = [0u8; 16];
            let result = decoder.decompress_chunk(&[], &mut output).unwrap();
            assert_eq!(result.read, 0);
            assert_eq!(result.written, 0);
            assert_eq!(result.remaining, 0);
            assert_eq!(result.frames_finished, 0);
            assert!(!decoder.at_frame_boundary());

            let mut decoder = awaiting(body);
            let result = decoder.decompress_chunk(&[0xaa], &mut output).unwrap();
            assert_eq!(result.read, 1);
            assert_eq!(result.written, 0);
            assert_eq!(result.remaining, 1);
            assert_eq!(result.frames_finished, 0);
            assert!(!decoder.at_frame_boundary());

            // Exactly four checksum bytes finish the frame and count the four bytes.
            let mut decoder = awaiting(body);
            let result = decoder.decompress_chunk(checksum, &mut output).unwrap();
            assert_eq!(result.read, 4);
            assert_eq!(result.written, 0);
            assert_eq!(result.remaining, 0);
            assert!(decoder.is_finished());
            assert_eq!(decoder.get_checksum_from_data(), Some(0x1234_5678));
            assert_eq!(decoder.bytes_read_from_source(), 17);

            // Checksum plus a following frame in one chunk keeps going after the checksum.
            let mut decoder = awaiting(body);
            let next = raw_frame(false, &[b"WXYZ"]);
            let mut input = Vec::new();
            input.extend_from_slice(checksum);
            input.extend_from_slice(&next);
            let result = decoder.decompress_chunk(&input, &mut output).unwrap();
            assert_eq!(result.read, input.len());
            assert_eq!(result.written, 4);
            assert_eq!(&output[..4], b"WXYZ");
            assert_eq!(result.remaining, 0);
            assert_eq!(result.frames_finished, 1);
            assert!(result.frame_finished);
            assert!(decoder.at_frame_boundary());
        },
    );
}

#[test]
fn decompress_chunk_legacy_truncation_and_errors() {
    with_deadline("decompress_chunk_legacy_truncation_and_errors", move || {
        let mut decoder = FrameDecoder::new();
        let mut output = [0u8; 300];
        let first = &V04[..10];
        let result = decoder.decompress_chunk(first, &mut output).unwrap();
        assert_eq!(result.read, 10);
        assert_eq!(result.written, 0);
        assert_eq!(result.remaining, 10);
        assert_eq!(result.frames_finished, 0);
        assert_eq!(decoder.buffered_chunk_input(), 10);
        assert!(!decoder.at_frame_boundary());

        let rest = &V04[10..];
        let result = decoder.decompress_chunk(rest, &mut output).unwrap();
        assert_eq!(result.read, rest.len());
        assert_eq!(result.written, 239);
        assert_eq!(&output[..239], BLOCK);
        assert_eq!(result.remaining, 0);
        assert_eq!(result.frames_finished, 1);
        assert!(result.frame_finished);
        assert_eq!(decoder.detected_format(), Some(FrameFormat::V04));
        assert!(decoder.at_frame_boundary());

        // A non-truncated legacy error is reported, not treated as "need more input".
        let mut corrupt = V04.to_vec();
        corrupt[4] = 0x10;
        let mut decoder = FrameDecoder::new();
        match decoder.decompress_chunk(&corrupt, &mut output) {
            Err(FrameDecoderError::LegacyDecodeError(
                LegacyDecodeError::ReservedWindowDescriptorBits { descriptor: 0x10 },
            )) => {}
            other => panic!("expected ReservedWindowDescriptorBits, got {:?}", other),
        }
    });
}

#[test]
fn decode_all_errors_before_draining_a_partial_block_to_output() {
    with_deadline(
        "decode_all_errors_before_draining_a_partial_block_to_output",
        move || {
            // Three 900-byte blocks fit the 1 KiB window individually but total 2700 bytes, which is
            // above both mutated chunk thresholds (2048 and 1) and above the window. If decode_blocks
            // stops between blocks, decode_all drains part of the output into the caller's buffer
            // before it tries the reserved fourth block.
            let body = vec![0x41u8; 900];
            let mut frame = v1_header(false);
            for _ in 0..3 {
                frame.extend_from_slice(&block_header(false, 0, body.len()));
                frame.extend_from_slice(&body);
            }
            frame.extend_from_slice(&block_header(true, 3, 4));

            let mut decoder = FrameDecoder::new();
            let mut output = vec![0u8; 8192];
            let result = decoder.decode_all(&frame, &mut output);
            assert!(
                result.is_err(),
                "reserved block must error, got {:?}",
                result
            );
            assert!(
                output.iter().all(|&byte| byte == 0),
                "decode_all must return before draining output when the next block is malformed"
            );
        },
    );
}
