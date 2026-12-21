#![cfg(feature = "zlib")]

//! The gzip inflate checked against zlib's `test/infcover.c` and `test/example.c`.
//!
//! `infcover.c` is zlib's coverage suite: it feeds `inflate` hand-written bit streams, each built
//! to reach one rejection path, and asserts the exact `strm->msg` zlib produces. The deflate half of
//! every vector is raw (window bits `-15`), while this crate reads the gzip container only, because
//! that is what the reference asks zlib for (`inflateInit2(15 + 16)` in `FIO_decompressGzFrame`).
//! So each vector is wrapped in a gzip header and trailer here; the deflate bytes are the
//! upstream's, unchanged. For the vectors zlib accepts, the trailer carries the CRC32 and length
//! that zlib itself produced, which makes the container check the decoded bytes as well.
//!
//! What cannot be carried over is stated in `docs/tests-from-upstream.md`: the resumable states,
//! `inflateSync`, `inflateBack`, preset dictionaries, the zlib wrapper and the 256-byte window.

mod common;

use ruzstd::decoding::inflate::{decompress, Error};
use ruzstd::encoding::gzip::crc32;

/// `h2b`: the whitespace-separated hexadecimal in `infcover.c`, one or two digits per byte.
fn hex(text: &str) -> Vec<u8> {
    text.split_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("two hex digits"))
        .collect()
}

/// A gzip member around a raw deflate stream, with the given trailer values.
fn member_with(raw: &[u8], data_check: u32, length: u32) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
    out.extend_from_slice(raw);
    out.extend_from_slice(&data_check.to_le_bytes());
    out.extend_from_slice(&length.to_le_bytes());
    out
}

/// A member around a stream whose decoded bytes are known from zlib: the trailer is theirs.
fn member(raw: &[u8], payload: &[u8]) -> Vec<u8> {
    member_with(raw, crc32(payload), payload.len() as u32)
}

/// The `try()` calls in `cover_inflate` and `cover_fast` that reach a rejection path. The expected
/// text is zlib's `strm->msg`, which this port reproduces in `Error`'s `Display`.
const REJECTED: &[(&str, &str)] = &[
    ("0 0 0 0 0", "invalid stored block lengths"),
    ("6", "invalid block type"),
    ("fc 0 0", "too many length or distance symbols"),
    ("4 0 fe ff", "invalid code lengths set"),
    ("4 0 24 49 0", "invalid bit length repeat"),
    ("4 0 24 e9 ff ff", "invalid bit length repeat"),
    ("4 0 24 e9 ff 6d", "invalid code -- missing end-of-block"),
    (
        "4 80 49 92 24 49 92 24 71 ff ff 93 11 0",
        "invalid literal/lengths set",
    ),
    (
        "4 80 49 92 24 49 92 24 f b4 ff ff c3 84",
        "invalid distances set",
    ),
    (
        "4 c0 81 8 0 0 0 0 20 7f eb b 0 0",
        "invalid literal/length code",
    ),
    ("2 7e ff ff", "invalid distance code"),
    (
        "c c0 81 0 0 0 0 0 90 ff 6b 4 0",
        "invalid distance too far back",
    ),
    (
        "e5 e0 81 ad 6d cb b2 2c c9 01 1e 59 63 ae 7d ee fb 4d fd b5 35 41 68 \
         ff 7f 0f 0 0 0",
        "invalid distance too far back",
    ),
    (
        "25 fd 81 b5 6d 59 b6 6a 49 ea af 35 6 34 eb 8c b9 f6 b9 1e ef 67 49 \
         50 fe ff ff 3f 0 0",
        "invalid distance too far back",
    ),
    ("3 7e 0 0 0 0 0", "invalid distance code"),
    ("1b 7 0 0 0 0 0", "invalid literal/length code"),
    (
        "d c7 1 ae eb 38 c 4 41 a0 87 72 de df fb 1f b8 36 b1 38 5d ff ff 0",
        "invalid distance too far back",
    ),
];

#[test]
fn the_crafted_streams_infcover_rejects_fail_the_same_way() {
    common::with_deadline(
        "the_crafted_streams_infcover_rejects_fail_the_same_way",
        90,
        move || {
            for (raw, message) in REJECTED {
                let bytes = member(&hex(raw), &[]);
                let error = decompress(&bytes)
                    .err()
                    .unwrap_or_else(|| panic!("{} decoded, expected {message}", raw));
                let text = error.to_string();
                assert!(
                    text.contains(message),
                    "{}: expected zlib's {:?}, got {:?}",
                    raw,
                    message,
                    text
                );
            }
        },
    );
}

/// The `try()` and `inf()` vectors zlib accepts, with the decoded length and CRC32 zlib produced.
/// `infcover.c` asserts only `Z_STREAM_END`; the trailer here additionally pins the bytes, because
/// a decoder that returned early would still pass a bare "no error" check.
const ACCEPTED: &[(&str, &str, usize, u32)] = &[
    ("3 0", "fixed", 0, 0x0000_0000),
    ("1 1 0 fe ff 0", "stored", 1, 0xd202_ef8d),
    (
        "5 c0 21 d 0 0 0 80 b0 fe 6d 2f 91 6c",
        "pull 17",
        0,
        0x0000_0000,
    ),
    (
        "5 e0 81 91 24 cb b2 2c 49 e2 f 2e 8b 9a 47 56 9f fb fe ec d2 ff 1f",
        "long code",
        0,
        0x0000_0000,
    ),
    (
        "ed c0 1 1 0 0 0 40 20 ff 57 1b 42 2c 4f",
        "length extra",
        516,
        0xac72_7b17,
    ),
    (
        "ed cf c1 b1 2c 47 10 c4 30 fa 6f 35 1d 1 82 59 3d fb be 2e 2a fc f c",
        "long distance and extra",
        518,
        0x838d_92af,
    ),
    (
        "ed c0 81 0 0 0 0 80 a0 fd a9 17 a9 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 \
         0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 6",
        "window end",
        33_025,
        0xf62a_fa2f,
    ),
    (
        "2 8 20 80 0 3 0",
        "inflate_fast TYPE return",
        0,
        0x0000_0000,
    ),
    ("63 18 5 40 c 0", "window wrap", 262, 0xb8ea_39f0),
    // The last three carry trailing bytes that zlib leaves in `unused_data`; `try()` does not care
    // about them, but a gzip trailer has to start at the next byte after the stream, so they are
    // trimmed here. The trimmed prefix is what zlib consumed.
    ("63 18 05 8c 10 08 00", "very common case", 266, 0x0061_4fd9),
    (
        "63 60 60 18 c9 00 08 18 18 18 26 c0 28 00",
        "contiguous and wrap around window",
        270,
        0x8b0e_98b7,
    ),
    ("63 00 03 00", "copy direct from output", 6, 0xb1c2_a1a3),
];

#[test]
fn the_crafted_streams_infcover_accepts_decode_the_bytes_zlib_did() {
    common::with_deadline(
        "the_crafted_streams_infcover_accepts_decode_the_bytes_zlib_did",
        90,
        move || {
            for (raw, name, length, check) in ACCEPTED {
                let bytes = member_with(&hex(raw), *check, *length as u32);
                let decoded =
                    decompress(&bytes).unwrap_or_else(|error| panic!("{}: {}", name, error));
                assert_eq!(*length, decoded.len(), "{name}: decoded length");
                assert_eq!(
                    *check,
                    crc32(&decoded),
                    "{name}: decoded bytes differ from zlib's"
                );
            }
        },
    );
}

/// `cover_wrap`'s gzip header cases: a method that is not deflate, reserved FLG bits, a broken
/// header CRC, and a valid header with FHCRC (the `check gzip length` vector).
#[test]
fn the_gzip_header_cases_from_infcover_are_checked() {
    common::with_deadline(
        "the_gzip_header_cases_from_infcover_are_checked",
        90,
        move || {
            assert!(matches!(
                decompress(&hex("1f 8b 0 0")),
                Err(Error::UnknownMethod { method: 0 })
            ));
            assert!(matches!(
                decompress(&hex("1f 8b 8 80")),
                Err(Error::UnknownFlags { .. })
            ));
            assert!(matches!(
                decompress(&hex("1f 8b 8 1e 0 0 0 0 0 0 1 0 0 0 0 0 0")),
                Err(Error::HeaderCrc { .. })
            ));
            // `check gzip length`: a valid member with FHCRC, whose deflate stream is the empty block.
            assert_eq!(
                decompress(&hex("1f 8b 8 2 0 0 0 0 0 0 1d 26 3 0 0 0 0 0 0 0 0 0")).unwrap(),
                Vec::<u8>::new()
            );
        },
    );
}

/// The optional header fields in the order gzip writes them, with a correct FHCRC. `inflate` skips
/// FEXTRA byte by byte, then reads two zero-terminated strings; a port that assumes a ten-byte
/// header would take the extra field for the deflate stream.
#[test]
fn optional_header_fields_are_skipped() {
    common::with_deadline("optional_header_fields_are_skipped", 90, move || {
        let flags = 0b0001_1110u8; // FEXTRA | FNAME | FCOMMENT | FHCRC
        let mut header = vec![0x1f, 0x8b, 8, flags, 0, 0, 0, 0, 0, 3];
        header.extend_from_slice(&4u16.to_le_bytes()); // XLEN
        header.extend_from_slice(&[0x41, 0x42, 0x02, 0x00]); // one subfield, not interpreted
        header.extend_from_slice(b"name\0");
        header.extend_from_slice(b"comment\0");
        let header_crc = (crc32(&header) & 0xffff) as u16;
        header.extend_from_slice(&header_crc.to_le_bytes());
        let header_crc_at = header.len() - 2;

        let mut member = header;
        member.extend_from_slice(&[0x03, 0x00]); // final fixed block, no data
        member.extend_from_slice(&crc32(b"").to_le_bytes());
        member.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(decompress(&member).unwrap(), Vec::<u8>::new());

        // The same member with the header CRC flipped must be refused, not decoded.
        member[header_crc_at] ^= 0xff;
        assert!(matches!(decompress(&member), Err(Error::HeaderCrc { .. })));
    });
}

/// Every proper prefix of a valid member is an error. `frametest.c`'s small-chunk test drives
/// `LZ4F_decompress` through each partial state; with a whole-slice API the equivalent observable
/// is that truncation never passes as success (`-t` would otherwise accept a broken file).
#[test]
fn every_prefix_of_a_member_is_refused() {
    common::with_deadline("every_prefix_of_a_member_is_refused", 90, move || {
        // An empty member is the case where a reader that invents zero bytes for a missing trailer
        // would accept a cut inside the CRC/ISIZE pair: both checks are zero and so is the output.
        let payloads: [&[u8]; 2] = [
            &b"a member long enough to be cut in many places".repeat(4),
            b"",
        ];
        for payload in payloads {
            let compressed = ruzstd::encoding::deflate::Deflater::new(6)
                .unwrap()
                .compress(payload);
            let bytes = ruzstd::encoding::gzip::wrap(6, &compressed, payload);
            for cut in 0..bytes.len() {
                assert!(
                    decompress(&bytes[..cut]).is_err(),
                    "a {} byte member cut to {} of {} bytes decoded",
                    payload.len(),
                    cut,
                    bytes.len()
                );
            }
        }
    });
}

/// `example.c`'s `hello, hello!` through the gzip container, which is this crate's surface; the
/// zlib wrapper the original uses is not implemented because the reference never asks for it.
#[test]
fn example_cs_hello_round_trips() {
    common::with_deadline("example_cs_hello_round_trips", 90, move || {
        let payload = b"hello, hello!";
        let compressed = ruzstd::encoding::deflate::Deflater::new(6)
            .unwrap()
            .compress(payload);
        let bytes = ruzstd::encoding::gzip::wrap(6, &compressed, payload);
        assert_eq!(decompress(&bytes).unwrap(), payload);
    });
}
