use alloc::vec::Vec;

use crate::encoding::{compress_to_vec, CompressionLevel};

#[test]
fn fastest_does_not_expand_incompressible_blocks_past_raw_size() {
    assert_fastest_does_not_exceed_raw(8 * 1024);
}

#[test]
fn fastest_does_not_expand_incompressible_max_size_blocks() {
    assert_fastest_does_not_exceed_raw(128 * 1024);
}

fn assert_fastest_does_not_exceed_raw(len: usize) {
    let data = xorshift(len);
    let raw = compress_to_vec(data.as_slice(), CompressionLevel::Uncompressed);
    let fastest = compress_to_vec(data.as_slice(), CompressionLevel::Fastest);

    assert!(
        fastest.len() <= raw.len(),
        "fastest output should not exceed raw frame size for {len} bytes: {} > {}",
        fastest.len(),
        raw.len()
    );
}

#[test]
fn block_types_are_chosen_per_block() {
    let mut data = Vec::new();
    data.extend(core::iter::repeat_n(0u8, 128 * 1024));
    data.extend(xorshift(128 * 1024));
    data.extend(core::iter::repeat_n(b"hello world ".as_slice(), 4000).flatten());

    let frame = compress_to_vec(data.as_slice(), CompressionLevel::Fastest);
    let kinds = block_types(&frame);

    assert_eq!(kinds.len(), 3, "expected three blocks, got {kinds:?}");
    assert_eq!(kinds[0], BlockKind::Rle, "the zero run should be RLE");
    assert_eq!(kinds[1], BlockKind::Raw, "random bytes should stay raw");
    assert_eq!(kinds[2], BlockKind::Compressed, "text should compress");

    // And the frame still describes the input exactly.
    extern crate std;
    use std::io::Read;
    let mut decoded = Vec::new();
    let mut decoder = crate::decoding::StreamingDecoder::new(frame.as_slice()).unwrap();
    decoder.read_to_end(&mut decoded).unwrap();
    assert_eq!(decoded, data, "the frame does not decode to its input");
}
fn xorshift(len: usize) -> Vec<u8> {
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let mut data = Vec::with_capacity(len);
    while data.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        data.extend_from_slice(&state.to_le_bytes());
    }
    data.truncate(len);
    data
}
