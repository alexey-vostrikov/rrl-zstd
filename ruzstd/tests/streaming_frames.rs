//! A zstd stream is a sequence of frames, optionally with skippable frames between them.
//!
//! The probe in ZSTD-5.10: `StreamingDecoder` stopped after the first frame and returned `Ok`
//! with four bytes of a twelve-byte stream. These tests pin both halves of the fix: the chunk API
//! decodes the chain without a whole-frame input, and the `Read` wrapper no longer reports a clean
//! end while bytes remain.
#![cfg(feature = "std")]

use std::io::Read;

use ruzstd::decoding::{FrameDecoder, StreamingDecoder};

// Three 17-byte frames written by the reference for `AAAA`, `BBBB`, and `CCCC`, each with a
// content checksum, and a 12-byte skippable frame carrying `SKIP`.
const FRAME_A: &[u8] = &[
    0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0x21, 0x00, 0x00, 0x41, 0x41, 0x41, 0x41, 0x77, 0x3e, 0xc4,
    0x2b,
];
const FRAME_B: &[u8] = &[
    0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0x21, 0x00, 0x00, 0x42, 0x42, 0x42, 0x42, 0x94, 0x13, 0xe2,
    0x76,
];
const FRAME_C: &[u8] = &[
    0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0x21, 0x00, 0x00, 0x43, 0x43, 0x43, 0x43, 0xc3, 0x68, 0x00,
    0x64,
];
const SKIPPABLE: &[u8] = &[
    0x50, 0x2a, 0x4d, 0x18, 0x04, 0x00, 0x00, 0x00, 0x53, 0x4b, 0x49, 0x50,
];

fn stream() -> Vec<u8> {
    let mut input = Vec::new();
    input.extend_from_slice(FRAME_A);
    input.extend_from_slice(SKIPPABLE);
    input.extend_from_slice(FRAME_B);
    input.extend_from_slice(FRAME_C);
    input.extend_from_slice(SKIPPABLE);
    input
}

/// Feed `input` in slices of `chunk` bytes and collect the decoded stream through a deliberately
/// small output buffer, so both the input and the output boundary are exercised.
fn decode_chunked(input: &[u8], chunk: usize) -> (Vec<u8>, usize) {
    let mut decoder = FrameDecoder::new();
    let mut output = [0u8; 5];
    let mut decoded = Vec::new();
    let mut frames = 0;
    let mut position = 0;

    while position < input.len() {
        let end = (position + chunk).min(input.len());
        let mut first = true;
        loop {
            let offered = if first { &input[position..end] } else { &[] };
            let result = decoder
                .decompress_chunk(offered, &mut output)
                .unwrap_or_else(|e| panic!("chunk at {}..{}: {:?}", position, end, e));
            if first {
                assert_eq!(
                    result.read,
                    end - position,
                    "the decoder must accept the whole offered chunk"
                );
            }
            decoded.extend_from_slice(&output[..result.written]);
            frames += result.frames_finished;
            first = false;
            if result.written < output.len() {
                break;
            }
            // The output was full. Ask again with no input so the decoder can hand over what it
            // already holds before the next source chunk is offered.
        }
        position = end;
    }

    // The last chunk may have filled the output exactly; drain whatever is left.
    loop {
        let result = decoder.decompress_chunk(&[], &mut output).unwrap();
        decoded.extend_from_slice(&output[..result.written]);
        frames += result.frames_finished;
        if result.written == 0 {
            break;
        }
    }

    assert!(
        decoder.at_frame_boundary(),
        "decoder stopped mid-frame with {} buffered bytes",
        decoder.buffered_chunk_input()
    );
    (decoded, frames)
}

#[test]
fn three_frames_and_skippables_decode_one_byte_at_a_time() {
    let (decoded, frames) = decode_chunked(&stream(), 1);
    assert_eq!(decoded, b"AAAABBBBCCCC");
    assert_eq!(
        frames, 3,
        "one boundary per zstd frame, none for skippables"
    );
}

#[test]
fn three_frames_and_skippables_decode_in_large_chunks() {
    let (decoded, frames) = decode_chunked(&stream(), 4096);
    assert_eq!(decoded, b"AAAABBBBCCCC");
    assert_eq!(frames, 3);
}

#[test]
fn a_partial_frame_is_a_wait_and_not_an_error() {
    let mut decoder = FrameDecoder::new();
    let mut output = [0u8; 16];

    let result = decoder
        .decompress_chunk(&FRAME_A[..9], &mut output)
        .unwrap();
    assert_eq!(
        result.written, 0,
        "a frame shorter than its window keeps its bytes"
    );
    assert!(
        !decoder.at_frame_boundary(),
        "a partial frame is not a boundary"
    );

    let result = decoder
        .decompress_chunk(&FRAME_A[9..], &mut output)
        .unwrap();
    assert_eq!(&output[..result.written], b"AAAA");
    assert!(decoder.at_frame_boundary());
}

#[test]
fn streaming_decoder_reads_the_whole_chain() {
    let input = stream();
    let mut decoder = StreamingDecoder::new(input.as_slice()).unwrap();
    let mut decoded = Vec::new();
    decoder.read_to_end(&mut decoded).unwrap();
    assert_eq!(decoded, b"AAAABBBBCCCC");
}

#[test]
fn a_frame_cut_off_mid_stream_is_a_concrete_error() {
    let mut input = Vec::from(FRAME_A);
    input.extend_from_slice(&FRAME_B[..10]);

    let mut decoder = StreamingDecoder::new(input.as_slice()).expect("the first header is whole");
    let mut decoded = Vec::new();
    let error = decoder
        .read_to_end(&mut decoded)
        .expect_err("a truncated second frame must not look like a clean end");
    assert_eq!(
        error.to_string(),
        "Unexpected end of input in the middle of a zstd frame"
    );
    assert!(
        format!("{error:?}").contains("TruncatedFrame"),
        "the error must name the truncation: {:?}",
        error
    );
}

#[test]
fn single_frame_mode_stops_at_the_first_boundary() {
    let input = stream();
    let mut decoder = StreamingDecoder::new(input.as_slice()).unwrap();
    decoder.set_multi_frame(false);

    let mut decoded = Vec::new();
    decoder.read_to_end(&mut decoded).unwrap();
    assert_eq!(decoded, b"AAAA");
    assert_eq!(
        decoder.get_ref(),
        &&input[FRAME_A.len()..],
        "single-frame mode leaves the source at the next frame"
    );
}
