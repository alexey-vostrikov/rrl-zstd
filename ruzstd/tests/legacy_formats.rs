//! Version detection and dispatch for the legacy formats (ZSTD-6.2).
//!
//! The fixtures are the reference's own frames from `tests/legacy.c` 1.6.0, already used by
//! `scripts/legacy-fixtures-parity.sh`; they are not hand-written bytes. v0.8 is deliberately
//! absent from the version table: its magic is `0xFD2FB528`, exactly the v1.x magic, so it is
//! decoded by the v1.x path (and must stay so).
#![cfg(feature = "std")]

use std::io::Cursor;

use ruzstd::decoding::errors::{
    FrameDecoderError, FrameFormatError, LegacyDecodeError, ReadFrameHeaderError,
};
use ruzstd::decoding::{detect_format, read_frame_header, FrameDecoder, FrameFormat};

const BLOCK: &[u8] = include_bytes!("fixtures/legacy/block.txt");
const V01: &[u8] = include_bytes!("fixtures/legacy/frame_v01.zst");
const V02: &[u8] = include_bytes!("fixtures/legacy/frame_v02.zst");
const V03: &[u8] = include_bytes!("fixtures/legacy/frame_v03.zst");
const V04: &[u8] = include_bytes!("fixtures/legacy/frame_v04.zst");
const V05: &[u8] = include_bytes!("fixtures/legacy/frame_v05.zst");
const V06: &[u8] = include_bytes!("fixtures/legacy/frame_v06.zst");
const V07: &[u8] = include_bytes!("fixtures/legacy/frame_v07.zst");
const V08: &[u8] = include_bytes!("fixtures/legacy/frame_v08.zst");

/// Six legacy magics and v1.x, one after another. The numbers are literals, not derived from the
/// enum, so a change to `detect_format`'s table cannot move both sides together.
#[test]
fn each_legacy_magic_is_its_own_version() {
    let table: [(u32, FrameFormat); 7] = [
        (0xFD2F_B522, FrameFormat::V02),
        (0xFD2F_B523, FrameFormat::V03),
        (0xFD2F_B524, FrameFormat::V04),
        (0xFD2F_B525, FrameFormat::V05),
        (0xFD2F_B526, FrameFormat::V06),
        (0xFD2F_B527, FrameFormat::V07),
        // v0.8 shares this number with v1.x on purpose; classify it as the current format.
        (0xFD2F_B528, FrameFormat::V1),
    ];
    for (magic, expected) in table {
        let bytes = magic.to_le_bytes();
        assert_eq!(
            detect_format(&bytes),
            Ok(expected),
            "magic 0x{magic:08X} must be {expected:?}"
        );
        assert_eq!(expected.magic_number(), Some(magic));
    }
}

/// The legacy versions are 2 through 7, and only those. This pins `legacy_version` as the number
/// the error reports, not an enum discriminant that could drift.
#[test]
fn legacy_version_numbers_are_the_ones_in_the_names() {
    for (format, version) in [
        (FrameFormat::V02, 2),
        (FrameFormat::V03, 3),
        (FrameFormat::V04, 4),
        (FrameFormat::V05, 5),
        (FrameFormat::V06, 6),
        (FrameFormat::V07, 7),
    ] {
        assert_eq!(format.legacy_version(), Some(version));
        assert!(format.is_legacy());
    }
    assert_eq!(FrameFormat::V1.legacy_version(), None);
    assert!(!FrameFormat::V1.is_legacy());
    assert_eq!(FrameFormat::Zstd1Magicless.legacy_version(), None);
    assert_eq!(FrameFormat::Zstd1Magicless.magic_number(), None);
}

/// v0.1 is big-endian on the wire (`FD 2F B5 1E`), and the little-endian spelling of the same
/// constant is accepted too. Both are an explicit, named refusal - not `NotZstd`.
#[test]
fn v01_is_refused_by_name_from_both_spellings() {
    for bytes in [[0xFD, 0x2F, 0xB5, 0x1E], 0xFD2F_B51Eu32.to_le_bytes()] {
        assert_eq!(
            detect_format(&bytes),
            Err(FrameFormatError::UnsupportedLegacyVersion { version: 1 }),
            "bytes {bytes:02X?}"
        );
    }
    // And on the real fixture, so the on-disk byte order is what is tested.
    assert_eq!(&V01[..4], &[0xFD, 0x2F, 0xB5, 0x1E]);
    assert_eq!(
        detect_format(V01),
        Err(FrameFormatError::UnsupportedLegacyVersion { version: 1 })
    );
}

/// The v0.7 fixture has the modern direct-mode header: six bytes, no window descriptor, and a
/// one-byte content size equal to the 239-byte output. It decodes to `block.txt` byte for byte.
#[test]
fn v07_fixture_has_the_direct_mode_header_and_decodes() {
    assert_eq!(V07.len(), 178);
    assert_eq!(V07[..6], [0x27, 0xB5, 0x2F, 0xFD, 0x20, 0xEF]);
    // 0x20 = 0b0010_0000: no dictID, no checksum, reserved bit clear, directMode set, fcsID 0.
    assert_eq!(V07[4] & 3, 0, "no dictionary id");
    assert_eq!((V07[4] >> 2) & 1, 0, "no checksum");
    assert_eq!((V07[4] >> 3) & 1, 0, "reserved bit clear");
    assert_eq!((V07[4] >> 5) & 1, 1, "direct mode: no window byte");
    assert_eq!(
        V07[4] >> 6,
        0,
        "content size is one byte because direct mode"
    );
    assert_eq!(V07[5] as usize, BLOCK.len());

    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 1024];
    let written = decoder.decode_all(V07, &mut output).expect("v0.7 decodes");
    assert_eq!(&output[..written], BLOCK);
    assert_eq!(decoder.detected_format(), Some(FrameFormat::V07));
    assert_eq!(decoder.blocks_decoded(), 1);
    assert_eq!(decoder.bytes_read_from_source(), V07.len() as u64);
    assert_eq!(
        decoder.legacy_window_log(),
        None,
        "direct mode has no window byte"
    );
    assert_eq!(decoder.legacy_window_size(), Some(BLOCK.len() as u64));
    assert_eq!(decoder.legacy_dictionary_id(), None);
    assert!(!decoder.legacy_checksum_flag());
    assert!(!decoder.content_checksum_flag());
    assert!(decoder.is_finished());
}

/// Decode a frame with the one-shot slice API.
fn decode_all(frame: &[u8]) -> Result<Vec<u8>, FrameDecoderError> {
    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 4096];
    let written = decoder.decode_all(frame, &mut output)?;
    output.truncate(written);
    Ok(output)
}

/// All six supported fixtures decode to `block.txt` byte for byte, including U+2019.
#[test]
fn v02_through_v07_decode_the_fixture_byte_for_byte() {
    let mut decoded = 0;
    for (frame, format) in [
        (V02, FrameFormat::V02),
        (V03, FrameFormat::V03),
        (V04, FrameFormat::V04),
        (V05, FrameFormat::V05),
        (V06, FrameFormat::V06),
        (V07, FrameFormat::V07),
    ] {
        decoded += 1;
        let mut decoder = FrameDecoder::new();
        let mut output = vec![0u8; 1024];
        let written = decoder
            .decode_all(frame, &mut output)
            .expect("legacy decodes");
        assert_eq!(
            &output[..written],
            BLOCK,
            "{format:?} did not match block.txt"
        );
        assert_eq!(decoder.detected_format(), Some(format));
        assert_eq!(decoder.blocks_decoded(), 1, "one compressed block");
        assert_eq!(
            decoder.bytes_read_from_source(),
            frame.len() as u64,
            "the whole frame was consumed"
        );
        assert!(!decoder.content_checksum_flag(), "legacy has no checksum");
        assert!(decoder.is_finished());
    }
    assert_eq!(
        decoded, 6,
        "the report must cover all six versions (6 of 6)"
    );
}

/// The chunk API decodes the same fixtures when the input arrives in three-byte pieces.
///
/// This exercises the path `decompress_chunk` takes through the legacy decoder: incomplete input
/// is a wait, the frame is opened when its last byte arrives, and output is drained across calls.
#[test]
fn v02_through_v07_decode_through_decompress_chunk() {
    for (frame, format) in [
        (V02, FrameFormat::V02),
        (V03, FrameFormat::V03),
        (V04, FrameFormat::V04),
        (V05, FrameFormat::V05),
        (V06, FrameFormat::V06),
        (V07, FrameFormat::V07),
    ] {
        let mut decoder = FrameDecoder::new();
        let mut collected = Vec::new();
        let mut offset = 0;
        let mut frames_finished = 0;
        while offset < frame.len() {
            let take = (frame.len() - offset).min(3);
            let mut output = [0u8; 7];
            let result = decoder
                .decompress_chunk(&frame[offset..offset + take], &mut output)
                .expect("chunked legacy decode");
            assert_eq!(
                result.read, take,
                "the chunk API consumes what it is offered"
            );
            collected.extend_from_slice(&output[..result.written]);
            frames_finished += result.frames_finished;
            offset += result.read;
        }
        // Drain the last of the output with empty input.
        loop {
            let mut output = [0u8; 7];
            let result = decoder
                .decompress_chunk(&[], &mut output)
                .expect("draining the legacy output");
            collected.extend_from_slice(&output[..result.written]);
            frames_finished += result.frames_finished;
            if result.written == 0 {
                break;
            }
        }
        assert_eq!(collected, BLOCK, "{format:?} through decompress_chunk");
        assert_eq!(frames_finished, 1);
        assert!(decoder.at_frame_boundary());
        assert_eq!(decoder.detected_format(), Some(format));
    }
}

/// Build a frame whose first sequence of the *second* block asks for a repeat offset.
///
/// The compressed block uses RLE symbol tables: literals are empty, the literal length is 0, the
/// offset code is 0 (repeat), and the match length is 4. The raw block before it has produced
/// eight bytes, so both v0.2's initial repeat offset (1) and v0.3's (4) are legal and produce
/// different output.
fn repeat_offset_frame(magic: u8) -> Vec<u8> {
    let mut frame = vec![magic, 0xB5, 0x2F, 0xFD];
    // bt_raw, eight bytes "ABCDEFGH".
    frame.extend_from_slice(&[0x40, 0x00, 8]);
    frame.extend_from_slice(b"ABCDEFGH");
    // RLE literals, nbSeq=1, control 0xA8 (LL/Off/ML all RLE, no dumps), three zero symbols
    // (LL=0, offset code=0, ML=0), one-byte bitstream containing only its end marker.
    let body = [0x02, 0x00, 0x00, 0x00, 1, 0, 0xA8, 0, 0, 0, 0, 1];
    frame.extend_from_slice(&[0x00, 0x00, body.len() as u8]);
    frame.extend_from_slice(&body);
    // bt_end
    frame.extend_from_slice(&[0xC0, 0x00, 0x00]);
    frame
}

/// The two versions put different bytes in the parameter-driven initial repeat offset, and the
/// difference is observable once a later block's first sequence uses the repeat code.
///
/// The repository fixtures cannot show this: both first sequences have LL=11 > 0, so the reference
/// uses `seq->offset` (0), not `seqState.prevOffset`, and swapping 1 for 4 changes nothing. This
/// synthetic frame makes the parameter visible. It is the red proof for the version table.
#[test]
fn initial_prev_offset_is_observable_across_a_block_boundary() {
    let v02 = repeat_offset_frame(0x22);
    let v03 = repeat_offset_frame(0x23);
    assert_eq!(decode_all(&v02).unwrap(), b"ABCDEFGHHHHH");
    assert_eq!(decode_all(&v03).unwrap(), b"ABCDEFGHEFGH");
}

/// Build a frame whose first sequence has a non-zero literal length and the repeat offset code.
///
/// `prevOffset = litLength ? seq->offset : seqState->prevOffset`, and `seq->offset` starts at zero,
/// so this computes offset 0. v0.2 rejects it; v0.3's reference accepts it (and copies from the
/// output cursor, i.e. uninitialised memory). Our safe stand-in fills zeroes.
fn zero_offset_frame() -> Vec<u8> {
    let mut frame = vec![0x22, 0xB5, 0x2F, 0xFD];
    frame.extend_from_slice(&[0x40, 0x00, 8]);
    frame.extend_from_slice(b"ABCDEFGH");
    let literals = b"wxyz";
    // Raw literals header: literal size 4 in the low 22 bits, four bytes of literals.
    let mut body = vec![((literals.len() as u8) << 2) | 1, 0, 0];
    body.extend_from_slice(literals);
    // nbSeq=1, all three tables RLE: LL=4, offset code=0, ML=0 (match length 4).
    body.extend_from_slice(&[1, 0, 0xA8, 0, 4, 0, 0, 0x01]);
    frame.extend_from_slice(&[0x00, 0x00, body.len() as u8]);
    frame.extend_from_slice(&body);
    frame.extend_from_slice(&[0xC0, 0x00, 0x00]);
    frame
}

/// `reject_zero_offset` and the initial `sequence.offset` are the v0.2/v0.3 difference.
///
/// v0.2 leaves `sequence.offset` at zero, so a first repeat code with literals computes offset 0
/// and is rejected. v0.3 initialises it to 4, so the same sequence repeats four bytes back; the
/// reference's v0.3 output is `ABCDEFGHwxyzwxyz`, checked against `ZSTDv03_decompress`.
#[test]
fn v02_rejects_a_zero_offset_and_v03_repeats_its_initial_offset() {
    let frame = zero_offset_frame();
    match decode_all(&frame).expect_err("v0.2 rejects offset 0") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::Corrupt { reason, .. }) => {
            assert!(reason.contains("zero"), "unexpected reason: {}", reason);
        }
        other => panic!("expected a named legacy corruption, got {:?}", other),
    }

    // The same bytes with the v0.3 magic: `sequence.offset` starts at 4, so the repeat is 4.
    let mut v03 = frame;
    v03[0] = 0x23;
    let output = decode_all(&v03).expect("v0.3 has no zero-offset check");
    assert_eq!(output, b"ABCDEFGHwxyzwxyz");
}

/// A cut frame is a concrete, named truncation error that says which section and block ended.
#[test]
fn a_truncated_legacy_frame_names_the_missing_section() {
    let cut_in_body = &V02[..100];
    match decode_all(cut_in_body).expect_err("body is cut") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::TruncatedFrame {
            section: ruzstd::decoding::errors::LegacyFrameSection::BlockBody,
            block_index: 0,
            needed: 177,
            available: 93,
            ..
        }) => {}
        other => panic!("expected a block-body truncation, got {:?}", other),
    }

    // Cut after the compressed body, inside the three-byte end-block header.
    let cut_in_header = &V02[..185];
    match decode_all(cut_in_header).expect_err("end header is cut") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::TruncatedFrame {
            section: ruzstd::decoding::errors::LegacyFrameSection::BlockHeader,
            block_index: 1,
            needed: 3,
            available: 1,
            ..
        }) => {}
        other => panic!("expected a block-header truncation, got {:?}", other),
    }
}

/// A caller that explicitly selects one legacy version refuses bytes of a different one by the
/// selected version's number, before the bytes are decoded.
#[test]
fn an_explicit_legacy_format_mismatch_is_refused_by_its_number() {
    let mut decoder = FrameDecoder::new();
    decoder.set_format(FrameFormat::V06);
    match decoder
        .reset(Cursor::new(V07))
        .expect_err("v0.6 was requested, v0.7 bytes arrived")
    {
        FrameDecoderError::UnsupportedLegacyVersion { version } => assert_eq!(version, 6),
        other => panic!("expected UnsupportedLegacyVersion, got {:?}", other),
    }
}

/// Pack bits in the order `BitReaderReversed` reads them: end marker, then `(nbits, value)`
/// fields, each field most-significant bit first. The last byte is read from its most significant
/// bit; earlier bytes follow. Leading zero padding puts the marker at a byte boundary.
fn pack_reverse_bitstream(fields: &[(u8, u64)]) -> Vec<u8> {
    let mut bits = Vec::new();
    for &(nbits, value) in fields {
        for shift in (0..nbits).rev() {
            bits.push(((value >> shift) & 1) as u8);
        }
    }
    let total = 1 + bits.len();
    let mut read = vec![0u8; (8 - total % 8) % 8];
    read.push(1);
    read.extend_from_slice(&bits);
    let mut output = vec![0u8; read.len() / 8];
    let bytes = output.len();
    for (index, bit) in read.into_iter().enumerate() {
        output[bytes - 1 - index / 8] |= bit << (7 - index % 8);
    }
    output
}

/// Build the frame used to distinguish v0.4's conditional `prevOffset` update.
///
/// The raw block supplies 24 bytes of history. The compressed block has four sequences with
/// literal lengths 1, 1, 1, 0 and offset codes 3 (offset 4), 4 (offset 8), 0 (repeat), 0
/// (repeat). The third sequence repeats while it has a literal: v0.4 leaves `prevOffset` at 4,
/// v0.3 has already replaced it with the second sequence's offset 8. The fourth sequence has no
/// literals, so it reads that stale value directly.
///
/// `descriptor` is `Some(byte)` for a five-byte v0.4 header and `None` for a four-byte v0.3 header.
fn conditional_prev_offset_frame(descriptor: Option<u8>) -> Vec<u8> {
    let mut frame = match descriptor {
        Some(byte) => vec![0x24, 0xB5, 0x2F, 0xFD, byte],
        None => vec![0x23, 0xB5, 0x2F, 0xFD],
    };
    let raw = b"ABCDEFGHIJKLMNOPQRSTUVWX";
    frame.extend_from_slice(&[0x40, 0x00, raw.len() as u8]);
    frame.extend_from_slice(raw);

    let bitstream = pack_reverse_bitstream(&[
        // Initial LL (raw, 6 bits), offset (raw, 5 bits).
        (6, 1),
        (5, 3),
        // Sequence 1: next LL state, next offset state, two offset bits.
        (6, 1),
        (5, 4),
        (2, 0),
        // Sequence 2: next LL state, next offset state, three offset bits.
        (6, 1),
        (5, 0),
        (3, 0),
        // Sequence 3: next LL state, next offset state.
        (6, 0),
        (5, 0),
        // Sequence 4: next LL state, next offset state.
        (6, 0),
        (5, 0),
    ]);

    let literals = b"abc";
    let mut body = vec![((literals.len() as u8) << 2) | 1, 0, 0];
    body.extend_from_slice(literals);
    // nbSeq=4, control 0x58 (LL raw, offset raw, ML RLE), no dumps, ML symbol 0 (length 4).
    body.extend_from_slice(&[4, 0, 0x58, 0, 0]);
    body.extend_from_slice(&bitstream);
    frame.extend_from_slice(&[0x00, 0x00, body.len() as u8]);
    frame.extend_from_slice(&body);
    frame.extend_from_slice(&[0xC0, 0x00, 0x00]);
    frame
}

/// v0.4's `if (offsetCode | !litLength)` update is observable, and v0.3's unconditional update
/// produces different bytes from the same body. Both expectations were checked against the
/// reference `ZSTDv04_decompress`/`ZSTDv03_decompress`.
#[test]
fn v04_prev_offset_update_is_conditional() {
    let v04 = conditional_prev_offset_frame(Some(0));
    assert_eq!(
        decode_all(&v04).unwrap(),
        b"ABCDEFGHIJKLMNOPQRSTUVWXaVWXabWXaVcXabWXabW"
    );

    let v03 = conditional_prev_offset_frame(None);
    assert_eq!(
        decode_all(&v03).unwrap(),
        b"ABCDEFGHIJKLMNOPQRSTUVWXaVWXabWXaVcXabWXaVc"
    );
}

/// The v0.4 fixture really has a zero window descriptor: `windowLog = 0 + 11`.
#[test]
fn v04_fixture_has_the_minimum_window_log() {
    assert_eq!(V04[4], 0x00, "the fixture's fifth byte is the descriptor");
    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 1024];
    decoder.decode_all(V04, &mut output).expect("v0.4 decodes");
    assert_eq!(decoder.legacy_window_log(), Some(11));
    assert_eq!(decoder.legacy_window_log(), Some((V04[4] & 15) + 11));
}

/// The low nibble is the window log offset: a different valid nibble still decodes the frame.
#[test]
fn v04_window_descriptor_low_nibble_is_parsed() {
    let mut frame = V04.to_vec();
    frame[4] = 0x05;
    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 1024];
    let written = decoder
        .decode_all(&frame, &mut output)
        .expect("windowLog 16 is valid");
    assert_eq!(&output[..written], BLOCK);
    assert_eq!(decoder.legacy_window_log(), Some(16));
}

/// Bits 7-4 of the v0.4 window descriptor are reserved and must be zero, with a named error.
#[test]
fn v04_reserved_window_descriptor_bits_are_a_named_error() {
    for descriptor in [0x10, 0x80, 0xF0] {
        let mut frame = V04.to_vec();
        frame[4] = descriptor;
        match decode_all(&frame).expect_err("reserved descriptor nibble") {
            FrameDecoderError::LegacyDecodeError(
                LegacyDecodeError::ReservedWindowDescriptorBits { descriptor: got },
            ) => assert_eq!(got, descriptor),
            other => panic!("expected a named reserved-window error, got {:?}", other),
        }
        let error = decode_all(&frame).unwrap_err().to_string();
        assert!(
            error.contains("reserved") && error.contains("bits 7-4"),
            "unexpected message: {}",
            error
        );
    }
}

/// Turn a four-byte-magic legacy frame into a v0.4 frame by inserting the window descriptor.
fn with_v04_header(frame: &[u8]) -> Vec<u8> {
    let mut v04 = vec![0x24, 0xB5, 0x2F, 0xFD, 0x00];
    v04.extend_from_slice(&frame[4..]);
    v04
}

/// v0.4 keeps v0.3's two initial repeat values: `prevOffset = 4` and `sequence.offset = 4`.
///
/// The first synthetic frame's first sequence is LL=0/offset-code=0, so it reads `prevOffset`
/// directly; the second has LL=4/offset-code=0, so it reads `sequence.offset`. Mutating either
/// parameter to zero makes v0.4 produce different bytes.
#[test]
fn v04_initial_repeat_values_are_four() {
    let repeat = with_v04_header(&repeat_offset_frame(0x23));
    assert_eq!(decode_all(&repeat).unwrap(), b"ABCDEFGHEFGH");

    let zero = with_v04_header(&zero_offset_frame());
    assert_eq!(decode_all(&zero).unwrap(), b"ABCDEFGHwxyzwxyz");
}

/// The v0.5 fixture has the same five-byte header as v0.4: descriptor `00` -> `windowLog = 11`.
#[test]
fn v05_fixture_has_the_minimum_window_log() {
    assert_eq!(V05[4], 0x00, "the fixture's fifth byte is the descriptor");
    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 1024];
    decoder.decode_all(V05, &mut output).expect("v0.5 decodes");
    assert_eq!(decoder.legacy_window_log(), Some(11));
    assert_eq!(decoder.legacy_window_log(), Some((V05[4] & 15) + 11));
}

/// Build a v0.5 frame with an RLE literals section, three RLE sequence tables and `nb_seq` bytes.
///
/// Each sequence is LL=0, offset code 1 (distance 1), ML=0 (length 4), so it repeats the byte at
/// distance one four times. A one-byte bitstream contains only its end marker.
fn v05_repeat_offset_frame(nb_seq: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x25, 0xB5, 0x2F, 0xFD, 0x00];
    frame.extend_from_slice(&[0x40, 0x00, 8]);
    frame.extend_from_slice(b"ABCDEFGH");
    // IS_RLE with lhSize 0: one-byte header, litSize = 0, then the repeated byte.
    let mut body = vec![0xC0, 0x00];
    body.extend_from_slice(nb_seq);
    // control 0x54: LL/Off/ML all RLE, no dumps; dump length 0; symbols LL=0, Off=1, ML=0;
    // one-byte bitstream containing only its end marker.
    body.extend_from_slice(&[0x54, 0x00, 0x00, 0x01, 0x00, 0x01]);
    frame.extend_from_slice(&[0x00, 0x00, body.len() as u8]);
    frame.extend_from_slice(&body);
    frame.extend_from_slice(&[0xC0, 0x00, 0x00]);
    frame
}

/// v0.5's `nbSeq` is one byte, with a two-byte form only above `0x7F`; there is no `0xFF` escape.
///
/// `0x7F` is the largest one-byte count, not an escape. 127 sequences of four repeated bytes add
/// 508 bytes. The fixture's own first sequence byte is `0x0E`, so only a synthetic frame can make
/// this boundary visible.
#[test]
fn v05_one_byte_sequence_count_is_not_the_v06_escape() {
    assert_eq!(V05[136], 0x0E, "the fixture's sequence-count byte");
    assert_ne!(
        V05[136], 0x7F,
        "the fixture does not reach the one-byte maximum"
    );

    let frame = v05_repeat_offset_frame(&[0x7F]);
    let expected = [b"ABCDEFGH".as_slice(), &[b'H'; 127 * 4][..]].concat();
    assert_eq!(decode_all(&frame).expect("127 sequences"), expected);
}

/// The two-byte `nbSeq` form is `((first - 0x80) << 8) | second`, not a 0xFF escape.
#[test]
fn v05_two_byte_sequence_count_starts_at_0x80() {
    let frame = v05_repeat_offset_frame(&[0x80, 0x01]);
    assert_eq!(decode_all(&frame).expect("one sequence"), b"ABCDEFGHHHHH");
}

/// A zero sequence count ends the sequence section immediately; only the literals remain.
#[test]
fn v05_zero_sequence_count_needs_no_control_byte() {
    let frame = v05_repeat_offset_frame(&[0x00]);
    assert_eq!(decode_all(&frame).expect("zero sequences"), b"ABCDEFGH");
}

/// A cut v0.4 frame names the section that ended, including the new window-descriptor header.
#[test]
fn a_truncated_v04_frame_names_the_missing_section() {
    use ruzstd::decoding::errors::LegacyFrameSection;

    match decode_all(&V04[..4]).expect_err("the descriptor is missing") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::TruncatedFrame {
            section: LegacyFrameSection::FrameHeader,
            block_index: 0,
            needed: 1,
            available: 0,
            ..
        }) => {}
        other => panic!("expected a frame-header truncation, got {:?}", other),
    }

    match decode_all(&V04[..100]).expect_err("the body is cut") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::TruncatedFrame {
            section: LegacyFrameSection::BlockBody,
            block_index: 0,
            needed: 187,
            available: 92,
            ..
        }) => {}
        other => panic!("expected a block-body truncation, got {:?}", other),
    }

    match decode_all(&V04[..197]).expect_err("the end header is cut") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::TruncatedFrame {
            section: LegacyFrameSection::BlockHeader,
            block_index: 1,
            needed: 3,
            available: 2,
            ..
        }) => {}
        other => panic!("expected a block-header truncation, got {:?}", other),
    }
}

/// The v0.6 fixture carries the first legacy content-size field: descriptor `0x42` selects one
/// byte (`0xEF` = 239), so its header is six bytes, not five. The window base is 12, not 11.
#[test]
fn v06_fixture_declares_content_size_and_window_log_twelve_plus_nibble() {
    assert_eq!(V06.len(), 178);
    assert_eq!(V06[..6], [0x26, 0xB5, 0x2F, 0xFD, 0x42, 0xEF]);
    assert_eq!(V06[4] >> 6, 1, "one-byte content size");
    assert_eq!(V06[5] as usize, BLOCK.len());
    assert_eq!(V06[6..9], [0x00, 0x00, 0xA6], "compressed block header");

    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 1024];
    let written = decoder.decode_all(V06, &mut output).expect("v0.6 decodes");
    assert_eq!(&output[..written], BLOCK);
    assert_eq!(decoder.legacy_window_log(), Some((V06[4] & 15) + 12));
    assert_eq!(decoder.legacy_window_log(), Some(14));

    // The minimum nibble is the new absolute minimum, 12. This is the check that distinguishes
    // v0.6 from v0.4/v0.5: reusing 11 makes the assertion below fail.
    let mut minimum = V06.to_vec();
    minimum[4] = 0x40; // content-size bit set, window nibble zero
    let mut output = vec![0u8; 1024];
    let written = decoder
        .decode_all(&minimum, &mut output)
        .expect("windowLog 12 is valid");
    assert_eq!(&output[..written], BLOCK);
    assert_eq!(decoder.legacy_window_log(), Some(12));
}

/// Build a v0.6 frame with one raw block. `descriptor` carries the content-size selector; the
/// content bytes are supplied verbatim so each field length is exercised.
fn v06_raw_frame(descriptor: u8, content_size: &[u8], data: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x26, 0xB5, 0x2F, 0xFD, descriptor];
    frame.extend_from_slice(content_size);
    let length = data.len();
    frame.extend_from_slice(&[
        0x40 | ((length >> 16) & 7) as u8,
        (length >> 8) as u8,
        length as u8,
    ]);
    frame.extend_from_slice(data);
    frame.extend_from_slice(&[0xC0, 0x00, 0x00]);
    frame
}

/// Descriptor bits 6-7 select a 0-, 1-, 2- or 8-byte content-size field. The two-byte spelling
/// stores `size - 256`, and the eight-byte spelling stores the size directly.
#[test]
fn v06_reads_all_four_content_size_field_lengths() {
    let data = |length: usize| -> Vec<u8> { (0..length).map(|i| i as u8).collect() };
    let cases: [(u8, Vec<u8>, usize); 4] = [
        (0x00, Vec::new(), 200),                    // unknown
        (0x40, vec![200], 200),                     // one byte
        (0x80, vec![44, 0], 300),                   // LE16 = 44, plus 256
        (0xC0, 300u64.to_le_bytes().to_vec(), 300), // eight bytes
    ];
    for (descriptor, content_size, length) in cases {
        let data = data(length);
        let frame = v06_raw_frame(descriptor, &content_size, &data);
        let mut decoder = FrameDecoder::new();
        let mut output = vec![0u8; 1024];
        let written = decoder
            .decode_all(&frame, &mut output)
            .expect("v0.6 content-size spelling decodes");
        assert_eq!(
            &output[..written],
            &data[..],
            "descriptor 0x{descriptor:02X}"
        );
        assert_eq!(decoder.legacy_window_log(), Some(12));
    }
}

/// A content size is applied, not ignored: a frame whose blocks regenerate a different number of
/// bytes is refused by name. Both the one-byte fixture field and an eight-byte field are tested.
#[test]
fn v06_content_size_mismatch_is_a_named_error() {
    let mut frame = V06.to_vec();
    frame[5] = 238;
    match decode_all(&frame).expect_err("declared 238, actual 239") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::ContentSizeMismatch {
            declared: 238,
            actual: 239,
        }) => {}
        other => panic!("expected ContentSizeMismatch{{238, 239}}, got {:?}", other),
    }

    let data = vec![0x5Au8; 300];
    let frame = v06_raw_frame(0xC0, &301u64.to_le_bytes(), &data);
    match decode_all(&frame).expect_err("declared 301, actual 300") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::ContentSizeMismatch {
            declared: 301,
            actual: 300,
        }) => {}
        other => panic!("expected ContentSizeMismatch{{301, 300}}, got {:?}", other),
    }
}

/// v0.6 reserves bit 5 only. Bit 4 is not reserved; the reference decoder does not use it for
/// match length (setting it on the fixture leaves the reference output unchanged), so decoding
/// with bit 4 set must still reproduce `block.txt`.
#[test]
fn v06_reserved_bit_is_only_bit_five() {
    let mut reserved = V06.to_vec();
    reserved[4] |= 0x20;
    match decode_all(&reserved).expect_err("bit 5 is reserved") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::ReservedFrameDescriptorBits {
            descriptor,
            mask,
        }) => {
            assert_eq!(descriptor, 0x62);
            assert_eq!(mask, 0x20);
        }
        other => panic!("expected a named v0.6 reserved-bit error, got {:?}", other),
    }
    let error = decode_all(&reserved).unwrap_err().to_string();
    assert!(
        error.contains("reserved") && error.contains("0x20"),
        "unexpected message: {}",
        error
    );

    let mut bit_four = V06.to_vec();
    bit_four[4] |= 0x10;
    assert_eq!(decode_all(&bit_four).expect("bit 4 is not reserved"), BLOCK);
}

/// Build a v0.6 compressed frame whose sequence section is RLE-only and whose `nbSeq` spelling is
/// supplied by the caller. Each sequence repeats the last byte three times (v0.6 `MINMATCH`).
fn v06_repeat_offset_frame(nb_seq: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x26, 0xB5, 0x2F, 0xFD, 0x00];
    frame.extend_from_slice(&[0x40, 0x00, 8]);
    frame.extend_from_slice(b"ABCDEFGH");
    let mut body = vec![0xC0, 0x00];
    body.extend_from_slice(nb_seq);
    // Control 0x54: all three tables RLE; no dumps field in v0.6; LL=0, Off=1, ML=0;
    // one-byte bitstream containing only its end marker.
    body.extend_from_slice(&[0x54, 0x00, 0x01, 0x00, 0x01]);
    frame.extend_from_slice(&[0x00, 0x00, body.len() as u8]);
    frame.extend_from_slice(&body);
    frame.extend_from_slice(&[0xC0, 0x00, 0x00]);
    frame
}

/// The v0.6 `0xFF` sequence-count escape is `LE16 + LONGNBSEQ` (`0x7F00`), not a one-byte
/// extension. This end-to-end frame asks for `0x7F00 + 1` sequences, so breaking the constant to
/// zero makes the expected output length collapse from 97 547 bytes to 11.
#[test]
fn v06_ff_sequence_count_is_le16_plus_longnbseq() {
    let frame = v06_repeat_offset_frame(&[0xFF, 0x01, 0x00]);
    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 100_000];
    let written = decoder
        .decode_all(&frame, &mut output)
        .expect("the 0xFF long form decodes");
    let sequences = 0x7F00 + 1;
    assert_eq!(written, 8 + sequences * 3);
    assert_eq!(&output[..8], b"ABCDEFGH");
    assert!(output[8..written].iter().all(|&byte| byte == b'H'));
}

/// v0.8 has the v1.x magic and must stay readable through the v1.x path: 239 bytes, byte for byte
/// equal to `block.txt`.
#[test]
fn v08_decodes_through_the_v1_path_in_239_bytes() {
    assert_eq!(&V08[..4], &[0x28, 0xB5, 0x2F, 0xFD]);
    assert_eq!(detect_format(V08), Ok(FrameFormat::V1));

    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 1024];
    let written = decoder.decode_all(V08, &mut output).expect("v0.8 decodes");
    assert_eq!(written, 239);
    assert_eq!(&output[..written], BLOCK);
}

/// A normal v1.x frame still reports the detected format as `V1`.
#[test]
fn a_decoded_frame_reports_its_detected_format() {
    let mut decoder = FrameDecoder::new();
    assert_eq!(decoder.detected_format(), None);
    decoder
        .reset(Cursor::new(V08))
        .expect("v0.8 has the v1.x magic");
    assert_eq!(decoder.detected_format(), Some(FrameFormat::V1));
    assert_eq!(decoder.format(), FrameFormat::V1);
}

/// A skippable frame is cut off before the version table: all 16 magics are `SkippableFrame`, and
/// the header reader still reports the reference's `SkipFrame` with the payload length.
#[test]
fn skippable_frames_are_not_versions() {
    for magic in 0x184D_2A50u32..=0x184D_2A5F {
        let mut bytes = magic.to_le_bytes().to_vec();
        bytes.extend_from_slice(&7u32.to_le_bytes());
        assert_eq!(
            detect_format(&bytes),
            Err(FrameFormatError::SkippableFrame {
                magic_number: magic
            })
        );
        match read_frame_header(Cursor::new(&bytes)) {
            Err(ReadFrameHeaderError::SkipFrame {
                magic_number,
                length,
            }) => {
                assert_eq!(magic_number, magic);
                assert_eq!(length, 7);
            }
            _other => panic!(
                "expected SkipFrame for 0x{:08X}, got a different result",
                magic
            ),
        }
    }
}

/// Random non-zstd input is `NotZstd`, never a legacy attempt and never a panic. The decoder's
/// public path keeps the long-standing `BadMagicNumber` shape for the same bytes.
#[test]
fn random_content_is_not_zstd() {
    let source = b"plain text, not a zstd frame at all";
    match detect_format(source) {
        Err(FrameFormatError::NotZstd { magic_number }) => {
            assert_eq!(magic_number, u32::from_le_bytes(*b"plai"));
        }
        other => panic!("expected NotZstd, got {:?}", other),
    }
    match FrameDecoder::new().reset(Cursor::new(source)) {
        Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::BadMagicNumber(
            magic,
        ))) => assert_eq!(magic, u32::from_le_bytes(*b"plai")),
        other => panic!("expected BadMagicNumber, got {:?}", other),
    }
    // Fewer than four bytes cannot have a magic.
    assert_eq!(
        detect_format(b"abc"),
        Err(FrameFormatError::TooShort { got: 3 })
    );
}

/// The reserved bit (`FHD & 0x08`) is rejected by the header parser, in both the normal and the
/// magicless format. `zstd_decompress.c:526` requires it to be zero; without the check a byte such
/// as `0xFD` would be accepted as a descriptor and decoded as garbage.
#[test]
fn a_reserved_descriptor_bit_is_a_named_error() {
    // A real v1.x header with only the reserved bit added to its descriptor.
    let mut broken = V08.to_vec();
    let descriptor = broken[4] | 0x08;
    broken[4] = descriptor;
    match read_frame_header(Cursor::new(&broken)) {
        Err(ReadFrameHeaderError::ReservedBitSet { descriptor: got }) => {
            assert_eq!(got, descriptor)
        }
        other => panic!("expected ReservedBitSet, got {:?}", other.err()),
    }
    match FrameDecoder::new().reset(Cursor::new(&broken)) {
        Err(FrameDecoderError::ReservedBitSet { descriptor: got }) => {
            assert_eq!(got, descriptor)
        }
        other => panic!("expected top-level ReservedBitSet, got {:?}", other.err()),
    }

    // In magicless mode the first byte is the descriptor. v0.1's on-disk magic starts with 0xFD,
    // whose bit 3 is set, so a v0.1 frame handed to a magicless decoder is refused here rather
    // than parsed as a v1.x header.
    assert_eq!(V01[0], 0xFD);
    let mut decoder = FrameDecoder::new();
    decoder.set_format(FrameFormat::Zstd1Magicless);
    match decoder.reset(Cursor::new(V01)) {
        Err(FrameDecoderError::ReservedBitSet { descriptor }) => assert_eq!(descriptor, 0xFD),
        other => panic!("expected ReservedBitSet(0xFD), got {:?}", other.err()),
    }
}

/// A legacy frame is not a magicless v1.x frame: feeding v0.2-v0.7 either whole or with the magic
/// stripped must end in an error, never in decoded output.
///
/// The six legacy headers do not all start with `0xFD` once their little-endian magic is removed
/// (`frame_v04.zst` starts its payload with `00 00 00 BB`), so the reserved-bit check cannot be the
/// thing that refuses every one of them at the header. What must hold is the stronger property the
/// owner asked for: the whole decode fails instead of returning bytes.
#[test]
fn magicless_mode_never_decodes_a_legacy_frame() {
    for (frame, version) in [(V02, 2), (V03, 3), (V04, 4), (V05, 5), (V06, 6), (V07, 7)] {
        for (which, bytes) in [("whole", frame), ("after the magic", &frame[4..])] {
            let mut decoder = FrameDecoder::new();
            decoder.set_format(FrameFormat::Zstd1Magicless);
            let mut output = vec![0u8; 1024];
            let result = decoder.decode_all(bytes, &mut output);
            assert!(
                result.is_err(),
                "v0.{version} {which} decoded as magicless v1.x: {} bytes",
                result.unwrap_or(0)
            );
        }
    }
}

/// Build a v0.7 frame around one raw block.
///
/// `window`, `dictionary_id` and `content_size` are written verbatim; the caller's descriptor
/// must select exactly those fields. This is how the synthetic frames reach header branches the
/// direct-mode fixture never executes.
fn v07_raw_frame(
    descriptor: u8,
    window: Option<u8>,
    dictionary_id: &[u8],
    content_size: &[u8],
    data: &[u8],
) -> Vec<u8> {
    let mut frame = vec![0x27, 0xB5, 0x2F, 0xFD, descriptor];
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
    frame.extend_from_slice(&[0xC0, 0x00, 0x00]);
    frame
}

/// `directMode = 1` skips the window byte and takes the window from the one-byte content size.
#[test]
fn v07_direct_mode_has_no_window_byte_and_uses_the_content_size() {
    let data = b"direct v0.7";
    let frame = v07_raw_frame(0x20, None, &[], &[data.len() as u8], data);

    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 64];
    let written = decoder
        .decode_all(&frame, &mut output)
        .expect("direct mode");
    assert_eq!(&output[..written], data);
    assert_eq!(decoder.legacy_window_log(), None);
    assert_eq!(decoder.legacy_window_size(), Some(data.len() as u64));
}

/// A non-direct v0.7 frame reads one fractional-window byte:
/// `windowLog = (byte >> 3) + 10`, `windowSize = base + base/8 * mantissa`.
#[test]
fn v07_non_direct_window_is_fractional_and_starts_at_ten() {
    let data = b"fractional window";
    let cases = [
        (0x00, 10, 1024),
        (0x07, 10, 1024 + 128 * 7),
        (0x08, 11, 2048),
        (0x0F, 11, 2048 + 256 * 7),
        (0x7F, 25, (1u64 << 25) + ((1u64 << 25) >> 3) * 7),
    ];
    for (window_descriptor, window_log, window_size) in cases {
        let frame = v07_raw_frame(0x00, Some(window_descriptor), &[], &[], data);
        let mut decoder = FrameDecoder::new();
        let mut output = vec![0u8; 64];
        let written = decoder
            .decode_all(&frame, &mut output)
            .unwrap_or_else(|error| panic!("window byte 0x{:02X}: {}", window_descriptor, error));
        assert_eq!(&output[..written], data);
        assert_eq!(decoder.legacy_window_log(), Some(window_log));
        assert_eq!(decoder.legacy_window_size(), Some(window_size));
    }
}

/// v0.7 reserves bit 3 only. Bit 4 is documented as unused and may be set.
#[test]
fn v07_reserved_bit_is_only_bit_three() {
    let data = b"reserved bit";
    let mut reserved = v07_raw_frame(0x08, Some(0x00), &[], &[], data);
    match decode_all(&reserved).expect_err("bit 3 is reserved") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::ReservedFrameDescriptorBits {
            descriptor,
            mask,
        }) => {
            assert_eq!(descriptor, 0x08);
            assert_eq!(mask, 0x08);
        }
        other => panic!("expected ReservedFrameDescriptorBits, got {:?}", other),
    }

    // Bit 4 is not reserved: the same frame with it set still decodes.
    reserved[4] = 0x10;
    assert_eq!(decode_all(&reserved).unwrap(), data);
}

/// The dictionary-id field is 0, 1, 2 or 4 bytes, selected by descriptor bits 0-1.
#[test]
fn v07_reads_all_dictionary_id_field_sizes() {
    let data = b"dict id widths";
    let cases: [(u8, &[u8], Option<u32>); 4] = [
        (0, &[], None),
        (1, &[0x7B], Some(0x7B)),
        (2, &[0x34, 0x12], Some(0x1234)),
        (3, &[0x78, 0x56, 0x34, 0x12], Some(0x1234_5678)),
    ];
    for (code, dictionary_id, expected) in cases {
        let frame = v07_raw_frame(code, Some(0x00), dictionary_id, &[], data);
        let mut decoder = FrameDecoder::new();
        let mut output = vec![0u8; 64];
        let written = decoder
            .decode_all(&frame, &mut output)
            .unwrap_or_else(|error| panic!("dict code {}: {}", code, error));
        assert_eq!(&output[..written], data);
        assert_eq!(decoder.legacy_dictionary_id(), expected);
    }
}

/// Descriptor bits 6-7 select a 0-, 1-, 2-, 4- or 8-byte content-size field. The one-byte form
/// exists only in direct mode; the two-byte form stores `size - 256`.
#[test]
fn v07_reads_all_content_size_field_lengths() {
    let data: Vec<u8> = (0..300u16).map(|index| index as u8).collect();
    let short = &data[..200];
    type Case<'a> = (u8, Option<u8>, Vec<u8>, &'a [u8]);
    let cases: [Case<'_>; 4] = [
        (0x20, None, vec![short.len() as u8], short),
        (
            0x40,
            Some(0x00),
            (data.len() as u16 - 256).to_le_bytes().to_vec(),
            &data,
        ),
        (
            0x80,
            Some(0x00),
            (data.len() as u32).to_le_bytes().to_vec(),
            &data,
        ),
        (
            0xC0,
            Some(0x00),
            (data.len() as u64).to_le_bytes().to_vec(),
            &data,
        ),
    ];
    for (descriptor, window, content_size, expected) in cases {
        let frame = v07_raw_frame(descriptor, window, &[], &content_size, expected);
        let mut decoder = FrameDecoder::new();
        let mut output = vec![0u8; 512];
        let written = decoder
            .decode_all(&frame, &mut output)
            .unwrap_or_else(|error| panic!("descriptor 0x{:02X}: {}", descriptor, error));
        assert_eq!(
            &output[..written],
            expected,
            "descriptor 0x{descriptor:02X}"
        );
    }
}

/// A v0.7 window log above 27 and a window larger than `1 << 27` are named refusals.
#[test]
fn v07_rejects_an_out_of_range_window() {
    let data = b"window limits";
    let too_large_log = v07_raw_frame(0x00, Some((28 - 10) << 3), &[], &[], data);
    match decode_all(&too_large_log).expect_err("windowLog 28") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::WindowLogTooLarge {
            window_log,
        }) => assert_eq!(window_log, 28),
        other => panic!("expected WindowLogTooLarge, got {:?}", other),
    }

    let too_large_size = v07_raw_frame(
        0xE0, // direct mode, eight-byte content size
        None,
        &[],
        &((1u64 << 27) + 1).to_le_bytes(),
        data,
    );
    match decode_all(&too_large_size).expect_err("windowSize above 128 MiB") {
        FrameDecoderError::LegacyDecodeError(LegacyDecodeError::WindowSizeTooLarge {
            window_size,
        }) => assert_eq!(window_size, (1u64 << 27) + 1),
        other => panic!("expected WindowSizeTooLarge, got {:?}", other),
    }
}

/// The v0.7 checksum flag is parsed from descriptor bit 2. v0.7 keeps it in the end-block header
/// rather than as four trailing bytes; the flag alone is what the header exposes.
#[test]
fn v07_checksum_flag_is_parsed_without_trailing_bytes() {
    let data = b"checksum flag";
    let frame = v07_raw_frame(0x24, None, &[], &[data.len() as u8], data);
    let mut decoder = FrameDecoder::new();
    let mut output = vec![0u8; 64];
    let written = decoder
        .decode_all(&frame, &mut output)
        .expect("v0.7 decodes");
    assert_eq!(&output[..written], data);
    assert!(decoder.legacy_checksum_flag());
    assert!(decoder.content_checksum_flag());
    assert_eq!(decoder.bytes_read_from_source(), frame.len() as u64);
}
