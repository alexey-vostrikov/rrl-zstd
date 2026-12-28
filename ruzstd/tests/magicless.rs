//! The decoder's stream buffer sizes and the magicless frame format (ZSTD-5.11).
//!
//! The magicless fixtures are the reference's own output, not hand-assembled bytes:
//!
//! ```sh
//! gcc -O2 -I.../1.6.0/lib -o magicless scripts/reference/magicless.c .../1.6.0/lib/libzstd.a
//! gcc -O2 -I.../1.6.0/lib -o oneshot   scripts/reference/oneshot.c   .../1.6.0/lib/libzstd.a
//! oneshot   3 source.bin level3.zst
//! magicless 3 source.bin level3.magicless.zst
//! cmp level3.magicless.zst <(tail -c +5 level3.zst)
//! ```
//!
//! The oracle has no choice but to be C: the reference CLI has no
//! `--format=zstd1-magicless` (`--help` and `strings` both say so), and `ZSTD_c_format` lives
//! behind `ZSTD_STATIC_LINKING_ONLY`.
#![cfg(feature = "std")]

use std::io::Cursor;
use std::io::Read;

use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{
    decode_stream_in_size, decode_stream_out_size, FrameDecoder, FrameFormat, StreamingDecoder,
};
use ruzstd::encoding::{CompressionLevel, FrameCompressor};

// Produced by `scripts/reference/magicless.c`; see the module comment for the exact invocation.
const SOURCE: &[u8] = include_bytes!("fixtures/magicless/source.bin");
const NORMAL_FRAME: &[u8] = include_bytes!("fixtures/magicless/level3.zst");
const MAGICLESS_FRAME: &[u8] = include_bytes!("fixtures/magicless/level3.magicless.zst");

// `const` evaluation, not just a runtime call: both functions are declared `const fn`.
const IN_SIZE: usize = decode_stream_in_size();
const OUT_SIZE: usize = decode_stream_out_size();

fn decode(frame: &[u8], format: FrameFormat) -> Result<Vec<u8>, FrameDecoderError> {
    let mut decoder = FrameDecoder::new();
    decoder.set_format(format);
    let mut stream = StreamingDecoder::new_with_decoder(Cursor::new(frame.to_vec()), decoder)?;
    let mut out = Vec::new();
    stream.read_to_end(&mut out).map_err(|error| {
        FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::MagicNumberReadError(error))
    })?;
    Ok(out)
}

/// The reference's numbers, checked against literals. `DStreamInSize` is a block plus its
/// three-byte header - not the encoder's `CStreamInSize` (exactly 131 072) - and `DStreamOutSize`
/// is exactly one block. The encoder's output size is a `compressBound` (131 591), which is a
/// different quantity with a different reason.
#[test]
fn decoder_stream_buffer_sizes_are_the_reference_values() {
    assert_eq!(IN_SIZE, 131_075);
    assert_eq!(OUT_SIZE, 131_072);
    assert_eq!(OUT_SIZE, 128 * 1024);
    assert_eq!(IN_SIZE, OUT_SIZE + 3);
}

/// The oracle wrote the magicless frame as the normal frame minus its four-byte magic number.
/// If this ever fails, the fixture is not a magicless frame of the same source and the tests below
/// no longer say what they claim.
#[test]
fn the_oracle_frames_differ_only_by_the_magic_number() {
    assert_eq!(&NORMAL_FRAME[..4], &[0x28, 0xb5, 0x2f, 0xfd]);
    assert_eq!(MAGICLESS_FRAME, &NORMAL_FRAME[4..]);
}

#[test]
fn a_magicless_frame_decodes_byte_for_byte_in_magicless_mode() {
    let decoded = decode(MAGICLESS_FRAME, FrameFormat::Zstd1Magicless).expect("magicless decode");
    assert_eq!(decoded, SOURCE);
}

#[test]
fn the_same_magicless_frame_is_refused_without_magicless_mode() {
    let error = decode(MAGICLESS_FRAME, FrameFormat::Zstd1).expect_err("must be refused");
    match &error {
        // The literal is the inner variant's `Display`: this is the concrete error, not just "is
        // an error". It differs from the reference library's `Unknown frame descriptor` on
        // purpose - see `docs/magicless-format.md`; the CLI never reaches this error because it
        // rejects an unknown magic earlier with the reference CLI's own `unsupported format `,
        // which is the same sentence the reference CLI prints for the same file.
        FrameDecoderError::ReadFrameHeaderError(
            inner @ ReadFrameHeaderError::BadMagicNumber(magic),
        ) => {
            assert_eq!(inner.to_string(), "Read wrong magic number: 0x65140A64");
            assert_eq!(*magic, u32::from_le_bytes([0x64, 0x0a, 0x14, 0x65]));
        }
        other => panic!("expected BadMagicNumber, got {:?}", other),
    }
}

/// A normal frame stays readable with the default format, unchanged. Three different inputs, all
/// written by our encoder and read through the same `StreamingDecoder` path the fixtures use.
#[test]
fn normal_frames_still_decode_with_the_default_format() {
    let inputs: [Vec<u8>; 3] = [
        SOURCE.to_vec(),
        (0..100_000u32).map(|i| (i % 251) as u8).collect(),
        vec![b'x'; 300_000],
    ];
    for source in &inputs {
        let frame = compress(source);
        let decoded = decode(&frame, FrameFormat::Zstd1).expect("normal decode");
        assert_eq!(&decoded, source);
    }
}

/// One `decompress_chunk` call with an output buffer of `decode_stream_out_size()` writes a whole
/// 128 KiB block. The input is one maximum-size block, so it also fits in
/// `decode_stream_in_size()`: the two numbers are the contract for a caller that feeds the decoder
/// in stream-sized pieces.
#[test]
fn one_output_sized_call_hands_back_a_whole_block() {
    let source = vec![0u8; OUT_SIZE];
    let frame = compress(&source);
    assert!(
        frame.len() <= IN_SIZE,
        "the compressed one-block frame ({} bytes) must fit the input buffer",
        frame.len()
    );

    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; OUT_SIZE];
    let result = decoder
        .decompress_chunk(&frame, &mut output)
        .expect("one block");

    assert_eq!(
        result.written, OUT_SIZE,
        "one output-sized call must hand back one whole block"
    );
    assert_eq!(&output, &source[..]);
    assert_eq!(
        decoder.blocks_decoded(),
        1,
        "the frame must hold exactly one block, not several small ones"
    );
    assert_eq!(
        result.read,
        frame.len(),
        "the whole frame fits the input side"
    );
    assert_eq!(result.remaining, 0, "the whole frame is consumed");
    assert!(result.frame_finished, "the one-block frame must end here");
    assert!(decoder.at_frame_boundary(), "no bytes may be left over");
}

fn compress(source: &[u8]) -> Vec<u8> {
    let mut compressor =
        FrameCompressor::with_source_size(CompressionLevel::numeric(3), source.len() as u64);
    compressor.set_source(source);
    let mut out = Vec::new();
    compressor.set_drain(&mut out);
    compressor.compress();
    out
}
