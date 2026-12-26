#![cfg(feature = "zlib")]

//! The gzip decoder, against frames this crate did not write.
//!
//! The reference's `-d` for gzip is zlib's `inflate`; the fixtures here are zlib's output (written
//! by `gzip`, which links the same library) and flate2's test corpus, so decoding them back to the
//! known payload checks the port against the implementation it is a port of, not against itself.
//!
//! The round trips are the other half: an encoder and a decoder that share a bug agree with each
//! other, so both directions are checked - and what the encoder produces is compared to the
//! reference elsewhere (`scripts/gzip-parity.sh`).

mod common;

use common::datagen;
use ruzstd::decoding::inflate::{decompress, starts_with_frame, Error};
use ruzstd::encoding::deflate::Deflater;
use ruzstd::encoding::gzip::wrap;

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/gzip")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("cannot read {}: {}", path.display(), error))
}

/// `(member, payload)`: a frame written by zlib, and the bytes it holds.
const MEMBERS: &[(&str, &str)] = &[
    ("empty-level1.gz", "empty-input.bin"),
    ("level1.gz", "input.bin"),
    ("level6.gz", "input.bin"),
    ("level9.gz", "input.bin"),
    ("noise-level9.gz", "noise-input.bin"),
    ("slide-level6.gz", "slide-input.bin"),
];

#[test]
fn zlib_members_decode_to_their_payload() {
    common::with_deadline("zlib_members_decode_to_their_payload", 30, move || {
        for (member, payload) in MEMBERS {
            let bytes = fixture(member);
            let expected = fixture(payload);
            let decoded =
                decompress(&bytes).unwrap_or_else(|error| panic!("{}: {}", member, error));
            assert_eq!(expected.len(), decoded.len(), "{}: length", member);
            assert_eq!(expected, decoded, "{}: bytes", member);
        }
    });
}

/// Two members back to back, which is what `cat a.gz b.gz` is and what the reference decodes as a
/// continuation rather than stopping at the first trailer.
#[test]
fn concatenated_members_are_all_decoded() {
    common::with_deadline("concatenated_members_are_all_decoded", 30, move || {
        let bytes = fixture("multi-member.gz");
        let expected = fixture("multi-member.bin");
        assert_eq!(expected, decompress(&bytes).unwrap());
    });
}

/// A member whose deflate stream uses the full range of block types, including dynamic codes with
/// sub-tables - `good-file.gz` is flate2's multi-megabyte regression corpus.
#[test]
fn the_flate2_good_file_decodes() {
    common::with_deadline("the_flate2_good_file_decodes", 30, move || {
        let bytes = fixture("good-file.gz");
        let expected = fixture("good-file.bin");
        assert_eq!(expected, decompress(&bytes).unwrap());
    });
}

/// Our encoder's output read by our decoder, at every level and across corpus shapes: repetitive
/// text (long matches), incompressible noise (stored blocks) and sliding windows (many distances).
#[test]
fn our_own_members_round_trip() {
    common::with_deadline("our_own_members_round_trip", 30, move || {
        let corpora = [
            ("text", datagen::gen_stream(200_000, 0.5, 0.0, 11)),
            ("sparse", datagen::gen_stream(70_000, 0.9, 0.0, 12)),
            ("noise", datagen::gen_stream(40_000, 0.0, 0.0, 13)),
        ];
        for (name, payload) in &corpora {
            for level in 1..=9u8 {
                let compressed = Deflater::new(i32::from(level))
                    .unwrap_or_else(|error| panic!("{} -{}: {}", name, level, error))
                    .compress(payload);
                let member = wrap(level, &compressed, payload);
                let decoded = decompress(&member)
                    .unwrap_or_else(|error| panic!("{} -{}: {}", name, level, error));
                assert_eq!(*payload, decoded, "{} -{}: bytes", name, level);
            }
        }
    });
}

#[test]
fn a_damaged_data_check_is_refused() {
    common::with_deadline("a_damaged_data_check_is_refused", 30, move || {
        let payload = datagen::gen_stream(4096, 0.5, 0.0, 21);
        let compressed = Deflater::new(6).unwrap().compress(&payload);
        let mut member = wrap(6, &compressed, &payload);
        let crc_at = member.len() - 8;
        member[crc_at] ^= 0x01;
        match decompress(&member) {
            Err(Error::IncorrectDataCheck { .. }) => {}
            other => panic!("expected a data check failure, got {:?}", other),
        }
    });
}

#[test]
fn a_damaged_length_check_is_refused() {
    common::with_deadline("a_damaged_length_check_is_refused", 30, move || {
        let payload = datagen::gen_stream(4096, 0.5, 0.0, 22);
        let compressed = Deflater::new(6).unwrap().compress(&payload);
        let mut member = wrap(6, &compressed, &payload);
        let size_at = member.len() - 4;
        member[size_at] ^= 0x01;
        match decompress(&member) {
            Err(Error::IncorrectLengthCheck { .. }) => {}
            other => panic!("expected a length check failure, got {:?}", other),
        }
    });
}

/// Every truncation of a member has to fail: a decoder that returned the prefix it managed would
/// make `-t` report OK on a file cut short by a broken copy.
#[test]
fn truncations_are_refused() {
    common::with_deadline("truncations_are_refused", 30, move || {
        let payload = b"a member long enough to cut in several places".repeat(8);
        let compressed = Deflater::new(6).unwrap().compress(&payload);
        let member = wrap(6, &compressed, &payload);
        for cut in 1..member.len().min(40) {
            assert!(
                decompress(&member[..member.len() - cut]).is_err(),
                "a member cut by {} bytes decoded",
                cut
            );
        }
    });
}

/// A corrupted deflate payload must fail either on the stream itself or on the trailer - never by
/// returning bytes that differ from what was written.
#[test]
fn corruption_never_decodes_silently() {
    common::with_deadline("corruption_never_decodes_silently", 30, move || {
        let payload = datagen::gen_stream(8192, 0.3, 0.0, 23);
        let compressed = Deflater::new(6).unwrap().compress(&payload);
        let member = wrap(6, &compressed, &payload);
        // The payload starts after the ten byte header; flip one bit per position near the start.
        for position in 10..member.len().min(30) {
            let mut damaged = member.clone();
            damaged[position] ^= 0x10;
            if let Ok(decoded) = decompress(&damaged) {
                assert_eq!(payload, decoded, "byte {} changed the output", position);
            }
        }
    });
}

#[test]
fn a_non_member_is_refused() {
    common::with_deadline("a_non_member_is_refused", 30, move || {
        assert!(!starts_with_frame(b"\x28\xb5\x2f\xfd"));
        assert!(matches!(
            decompress(b"\x1f\x8b\x09\x00\0\0\0\0\0\x03"),
            Err(Error::UnknownMethod { method: 9 })
        ));
        assert!(matches!(
            decompress(b"not gzip at all"),
            Err(Error::IncorrectHeader)
        ));
    });
}

/// The format detector accepts the gzip magic and nothing else: the method and flags belong to
/// the header parser, which needs the full member, not to the two-byte prefix check.
#[test]
fn starts_with_frame_checks_exactly_the_two_magic_bytes() {
    common::with_deadline(
        "starts_with_frame_checks_exactly_the_two_magic_bytes",
        30,
        move || {
            let header = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
            assert!(starts_with_frame(&header));
            assert!(starts_with_frame(&header[..2]));
            assert!(starts_with_frame(&header[..3]));

            // Every shorter prefix is refused, including each magic byte on its own.
            assert!(!starts_with_frame(&[]));
            assert!(!starts_with_frame(&header[..1]));
            assert!(!starts_with_frame(&[0x8b]));

            // Either magic byte wrong, swapped, or off by one is not gzip.
            assert!(!starts_with_frame(&[0x00, 0x8b]));
            assert!(!starts_with_frame(&[0x1f, 0x00]));
            assert!(!starts_with_frame(&[0x8b, 0x1f]));
            assert!(!starts_with_frame(&[0x1e, 0x8b]));
            assert!(!starts_with_frame(&[0x1f, 0x8a]));
            assert!(!starts_with_frame(b"\x28\xb5\x2f\xfd"));

            // Changing any byte of the header: the two magic bytes reject it, the method and flags
            // bytes are not this function's concern.
            for index in 0..header.len() {
                let mut changed = header;
                changed[index] ^= 0xff;
                assert_eq!(
                    starts_with_frame(&changed),
                    index >= 2,
                    "header byte {index} changed"
                );
            }
        },
    );
}

/// The header parser checks the compression method and the three reserved FLG bits for every
/// byte value; the optional fields are covered separately in `gzip_upstream`.
#[test]
fn gzip_header_rejects_every_non_deflate_method_and_reserved_flag() {
    common::with_deadline(
        "gzip_header_rejects_every_non_deflate_method_and_reserved_flag",
        30,
        move || {
            let base = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
            for method in 0..=255u8 {
                let mut bytes = base;
                bytes[2] = method;
                match decompress(&bytes) {
                    Err(Error::UnknownMethod { method: seen }) => {
                        assert_ne!(method, 8, "method 8 was reported unknown");
                        assert_eq!(seen, method);
                    }
                    other => {
                        assert_eq!(method, 8, "method {}: {:?}", method, other);
                        assert!(
                            matches!(other, Err(Error::UnexpectedEof)),
                            "method {}: {:?}",
                            method,
                            other
                        );
                    }
                }
            }
            for flg in 0..=255u8 {
                let mut bytes = base;
                bytes[3] = flg;
                let result = decompress(&bytes);
                if flg & 0xe0 != 0 {
                    assert!(
                        matches!(
                            result,
                            Err(Error::UnknownFlags { flags })
                                if flags == (u16::from(flg) << 8 | 8)
                        ),
                        "flags {:#04x}: {:?}",
                        flg,
                        result
                    );
                } else {
                    assert!(
                        matches!(result, Err(Error::UnexpectedEof)),
                        "flags {:#04x}: {:?}",
                        flg,
                        result
                    );
                }
            }
        },
    );
}

#[test]
fn an_empty_input_is_an_error() {
    common::with_deadline("an_empty_input_is_an_error", 30, move || {
        // flate2's `empty_error_once` and the reference's frame loop agree: no bytes is not a member.
        assert!(matches!(decompress(b""), Err(Error::UnexpectedEof)));
    });
}
