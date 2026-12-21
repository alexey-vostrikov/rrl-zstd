//! Unit tests for `decoding/frame.rs`: format detection and `FrameFormat` accessors.
//!
//! They live in the library test target on purpose: the mutation measurement runs `--lib`, so
//! the integration tests in `ruzstd/tests/legacy_formats.rs` do not kill these mutants.

use crate::decoding::errors::FrameFormatError;
use crate::decoding::{detect_format, FrameFormat};

/// Each framed magic maps to exactly its own format. The numbers are literals, not derived from
/// the enum, so moving the match table cannot move both sides together.
#[test]
fn every_framed_magic_maps_to_its_exact_format() {
    let table: [(u32, FrameFormat); 7] = [
        (0xFD2F_B522, FrameFormat::V02),
        (0xFD2F_B523, FrameFormat::V03),
        (0xFD2F_B524, FrameFormat::V04),
        (0xFD2F_B525, FrameFormat::V05),
        (0xFD2F_B526, FrameFormat::V06),
        (0xFD2F_B527, FrameFormat::V07),
        // v0.8 shares the v1.x magic and is classified as V1 on purpose.
        (0xFD2F_B528, FrameFormat::V1),
    ];
    for (magic, expected) in table {
        let bytes = magic.to_le_bytes();
        assert_eq!(
            detect_format(&bytes),
            Ok(expected),
            "magic 0x{magic:08X} must be {expected:?}"
        );
    }
}

type FrameFormatCase = (FrameFormat, Option<u32>, Option<u8>, bool, bool);

/// Exact values of every `FrameFormat` accessor for all eight variants: a normal frame, the six
/// legacy versions (2 through 7, not enum discriminants) and the magicless v1.x format.
#[test]
fn frame_format_accessors_report_exact_values_for_every_variant() {
    let table: [FrameFormatCase; 8] = [
        (FrameFormat::V1, Some(0xFD2F_B528), None, false, false),
        (FrameFormat::V07, Some(0xFD2F_B527), Some(7), true, false),
        (FrameFormat::V06, Some(0xFD2F_B526), Some(6), true, false),
        (FrameFormat::V05, Some(0xFD2F_B525), Some(5), true, false),
        (FrameFormat::V04, Some(0xFD2F_B524), Some(4), true, false),
        (FrameFormat::V03, Some(0xFD2F_B523), Some(3), true, false),
        (FrameFormat::V02, Some(0xFD2F_B522), Some(2), true, false),
        (FrameFormat::Zstd1Magicless, None, None, false, true),
    ];
    for (format, magic, version, legacy, magicless) in table {
        assert_eq!(format.magic_number(), magic, "{format:?} magic_number");
        assert_eq!(
            format.legacy_version(),
            version,
            "{format:?} legacy_version"
        );
        assert_eq!(format.is_legacy(), legacy, "{format:?} is_legacy");
        assert_eq!(format.is_magicless(), magicless, "{format:?} is_magicless");
    }
}

/// Four bytes are the minimum for a magic, but a frame header may follow it: lengths 0..=3 are
/// `TooShort { got }`, exactly 4 is accepted, and a longer slice is accepted too.
#[test]
fn detect_format_requires_four_bytes_and_ignores_trailing_bytes() {
    let magic = 0xFD2F_B528u32.to_le_bytes();
    for len in 0..4 {
        assert_eq!(
            detect_format(&magic[..len]),
            Err(FrameFormatError::TooShort { got: len }),
            "length {len}"
        );
    }
    assert_eq!(detect_format(&magic), Ok(FrameFormat::V1));
    let mut with_header = [0u8; 6];
    with_header[..4].copy_from_slice(&magic);
    assert_eq!(detect_format(&with_header), Ok(FrameFormat::V1));
}

/// v0.1's big-endian wire bytes (`FD 2F B5 1E`) and the little-endian spelling of the same
/// constant (`1E B5 2F FD`) are both refused by name. Each spelling makes only one half of the
/// `bytes == ... || magic_number == ...` condition true.
#[test]
fn v01_is_refused_by_name_from_both_spellings() {
    let wire = [0xFD, 0x2F, 0xB5, 0x1E];
    let number = 0xFD2F_B51Eu32.to_le_bytes();
    assert_ne!(wire, number);
    for bytes in [wire, number] {
        assert_eq!(
            detect_format(&bytes),
            Err(FrameFormatError::UnsupportedLegacyVersion { version: 1 }),
            "bytes {bytes:02X?}"
        );
    }
}
