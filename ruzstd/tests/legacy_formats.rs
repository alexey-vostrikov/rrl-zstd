//! Version detection and dispatch for the legacy formats (ZSTD-6.2).
//!
//! The fixtures are the reference's own frames from `tests/legacy.c` 1.6.0, already used by
//! `scripts/legacy-fixtures-parity.sh`; they are not hand-written bytes. v0.8 is deliberately
//! absent from the version table: its magic is `0xFD2FB528`, exactly the v1.x magic, so it is
//! decoded by the v1.x path (and must stay so).

use std::io::Cursor;

use ruzstd::decoding::errors::{FrameDecoderError, FrameFormatError, ReadFrameHeaderError};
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

/// Every legacy fixture v0.2-v0.7 parses its magic and is refused with its own version number.
/// v0.1 is in the separate test above because it is outside the accepted six.
///
/// When ZSTD-6.3 lands the v0.2/v0.3 decoder, the first two rows start decoding; this test then
/// moves to the versions still unimplemented (eventually only `frame_v01.zst`). That is expected:
/// the refusal is a statement about this build, not about the fixture.
#[test]
fn each_legacy_fixture_is_refused_with_its_version() {
    for (frame, version) in [(V02, 2), (V03, 3), (V04, 4), (V05, 5), (V06, 6), (V07, 7)] {
        let mut decoder = FrameDecoder::new();
        let error = decoder
            .reset(Cursor::new(frame))
            .expect_err("a legacy frame has no decoder yet");
        match error {
            FrameDecoderError::UnsupportedLegacyVersion { version: got } => {
                assert_eq!(got, version);
            }
            other => panic!(
                "expected UnsupportedLegacyVersion{{{}}}, got {:?}",
                version, other
            ),
        }
        assert!(
            error.to_string().contains(&format!("version {version}")),
            "the message must name the version (see the frame and version above)"
        );
    }
}

/// An explicitly selected legacy format is refused by the dispatcher before any v1.x header
/// parsing, with the same named error as a detected legacy magic.
#[test]
fn an_explicit_legacy_format_is_refused_by_its_number() {
    let mut decoder = FrameDecoder::new();
    decoder.set_format(FrameFormat::V07);
    match decoder.reset(Cursor::new(V08)).expect_err("no v0.7 parser") {
        FrameDecoderError::UnsupportedLegacyVersion { version } => assert_eq!(version, 7),
        other => panic!("expected UnsupportedLegacyVersion, got {:?}", other),
    }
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
