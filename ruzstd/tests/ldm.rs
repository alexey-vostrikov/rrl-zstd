//! `--long=N` against the reference's own frame.
//!
//! The long-distance matcher is the one part of `--long` that cannot be checked by reading the C:
//! the flag also sets `windowLog` and raises the level ceiling, and with the window alone the frame
//! matches the reference only while the input fits that window. What proves the matcher is the
//! reference's byte stream on an input that needs it.
//!
//! The input is generated here rather than stored, so the fixture is the reference's *frame* - 1 075
//! bytes - and not a few hundred kilobytes of source. The generator is a xorshift32 from a fixed
//! seed: 1 024 pseudo-random bytes, then 100 000 zero bytes, three times. The random block repeats
//! every 100 024 bytes, well beyond what level 9's chains walk to, so the reference finds it only
//! through LDM - which is exactly what the flag does or does not add: without it the same input
//! gives 1 073 bytes, with it 1 075.
#![cfg(feature = "std")]

use ruzstd::encoding::{CompressionLevel, FrameCompressor, NumericLevel};

/// The source the reference compressed to make `fixtures/ldm-level9-long18.zst`.
fn source() -> Vec<u8> {
    let mut state: u32 = 987_654_321;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let block: Vec<u8> = (0..1024).map(|_| (next() & 0xff) as u8).collect();
    let mut out = Vec::with_capacity(3 * (1024 + 100_000));
    for _ in 0..3 {
        out.extend_from_slice(&block);
        out.extend(core::iter::repeat_n(0u8, 100_000));
    }
    out
}

fn compress_with_ldm(window_log: u32) -> Vec<u8> {
    let data = source();
    let level = CompressionLevel::Numeric(NumericLevel::new(9).expect("level 9 is on the axis"));
    let mut compressor = FrameCompressor::with_source_size(level, data.len() as u64);
    compressor.set_long_distance_matching(window_log);
    let mut out = Vec::new();
    compressor.set_source(data.as_slice());
    compressor.set_drain(&mut out);
    compressor.compress();
    out
}

#[test]
fn the_frame_is_the_reference_frame() {
    let golden = include_bytes!("fixtures/ldm-level9-long18.zst");
    let ours = compress_with_ldm(18);

    assert_eq!(
        golden.len(),
        ours.len(),
        "frame length: reference {} bytes against ours {}",
        golden.len(),
        ours.len()
    );
    if golden != ours.as_slice() {
        let at = golden
            .iter()
            .zip(&ours)
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        panic!(
            "frames differ at byte {at} of {}: reference {:02x?} against ours {:02x?}",
            golden.len(),
            &golden[at..(at + 8).min(golden.len())],
            &ours[at..(at + 8).min(ours.len())],
        );
    }
}

/// Without the matcher the same input compresses differently - which is what makes the test above
/// a test of LDM and not of the window alone.
#[test]
fn without_the_matcher_the_frame_is_smaller_and_different() {
    let data = source();
    let level = CompressionLevel::Numeric(NumericLevel::new(9).expect("level 9 is on the axis"));
    let mut compressor = FrameCompressor::with_source_size(level, data.len() as u64);
    let mut out = Vec::new();
    compressor.set_source(data.as_slice());
    compressor.set_drain(&mut out);
    compressor.compress();

    assert_eq!(
        1073,
        out.len(),
        "the reference emits 1 073 bytes for this input without `--long`"
    );
    assert_ne!(compress_with_ldm(18), out);
}

/// A `--patch-from` dictionary larger than the window is searchable in full.
///
/// The reference keeps a prefix in external memory while `loadedDictEnd` is set and
/// `ZSTD_getLowestPrefixIndex` answers the dictionary's first byte, so a match into it may carry
/// an offset wider than the window the frame declares. Truncating the prefix to the window - what
/// this port did - leaves the match unfound: 256 KiB of source that is a verbatim slice of a
/// 1 MiB dictionary came out as ~256 KiB of literals instead of one match.
#[test]
fn a_patch_dictionary_larger_than_the_window_is_matched() {
    use ruzstd::decoding::{Dictionary, FrameDecoder, StreamingDecoder};
    use std::io::Read;

    // One megabyte with no repeat worth finding inside it, so the only long match is the copy
    // of its first half into the source.
    let mut state: u32 = 0x1234_5678;
    let mut dictionary = Vec::with_capacity(1 << 20);
    for _ in 0..1 << 20 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        dictionary.push((state >> 16) as u8);
    }
    // The source copies a region from the dictionary's first half. Its distance is larger than
    // the 19-bit window below, so only a dictionary kept whole can reach it.
    let source = dictionary[10_000..10_000 + (1 << 18)].to_vec();

    let level = CompressionLevel::Numeric(NumericLevel::new(9).expect("level 9 is on the axis"));
    let parameters = ruzstd::encoding::CompressionParameters::for_size(
        level,
        Some((dictionary.len() + source.len()) as u64),
    );
    let mut compressor = FrameCompressor::with_parameters(parameters, Some(source.len() as u64));
    compressor.set_long_distance_matching(19);
    compressor.set_window_log(19);
    compressor.set_prefix(dictionary.clone());
    let mut out = Vec::new();
    compressor.set_source(source.as_slice());
    compressor.set_drain(&mut out);
    compressor.compress();

    assert!(
        out.len() < 1024,
        "the copied region should be one long match, got {} bytes",
        out.len()
    );

    let mut decoder = FrameDecoder::new();
    decoder
        .add_dict(Dictionary::from_raw_content(dictionary))
        .expect("attach the prefix");
    let mut streaming =
        StreamingDecoder::new_with_decoder(out.as_slice(), decoder).expect("frame header");
    let mut decoded = Vec::new();
    streaming.read_to_end(&mut decoded).expect("decode");
    assert_eq!(source, decoded, "the frame decodes to the source");
}
