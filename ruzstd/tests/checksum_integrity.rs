//! The frame's content checksum is verifiable in every build of the library.
//!
//! The checksum is the format's integrity check: the last four bytes of a frame are XXH64 of the
//! decoded content, low 32 bits, and the header says whether they are there. A caller verifies a
//! frame by comparing that stored value with the one the decoder computed while producing the
//! bytes. Both sides of that comparison are library API, so the check must exist even in a build
//! that has no optional features at all.
//!
//! These tests used to be impossible to compile without the `hash` feature: `FrameDecoder`'s
//! calculated checksum was gated on it, and the encoder that writes a checked frame was gated
//! with the whole module. Run them in that configuration with:
//!
//! ```sh
//! cargo test -p ruzstd --no-default-features --features std --test checksum_integrity
//! ```

use ruzstd::decoding::FrameDecoder;
use ruzstd::encoding::{compress_to_vec, CompressionLevel};

/// Decode `frame` and verify its content checksum the way a caller does.
///
/// The decoder exposes the stored and the computed values rather than failing itself, because the
/// caller owns the decision of which frame boundaries to check. This is that decision, and the
/// error text is the condition the CLI turns into `checksum mismatch`.
fn decode_verified(frame: &[u8], content_len: usize) -> Result<Vec<u8>, String> {
    let mut decoder = FrameDecoder::new();
    // `decode_all_to_vec` decodes into the spare capacity, so the caller's known content size is
    // what the buffer must reserve.
    let mut decoded = Vec::with_capacity(content_len);
    decoder
        .decode_all_to_vec(frame, &mut decoded)
        .map_err(|error| format!("decode failed: {error}"))?;

    let stored = decoder
        .get_checksum_from_data()
        .ok_or_else(|| String::from("the frame carries no checksum"))?;
    let calculated = decoder
        .get_calculated_checksum()
        .ok_or_else(|| String::from("the decoder computed no checksum"))?;

    if stored != calculated {
        return Err(format!(
            "checksum mismatch: the frame stores {stored:#010x} and the data is {calculated:#010x}"
        ));
    }
    Ok(decoded)
}

/// The bytes the encoder writes by default include a checksum, and a frame the encoder produced
/// verifies against the decoder's own pass over the content.
#[test]
fn a_checked_frame_verifies() {
    let data: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
    let frame = compress_to_vec(&data[..], CompressionLevel::Uncompressed);

    let decoded = decode_verified(&frame, data.len()).expect("an intact checked frame must verify");
    assert_eq!(data, decoded);
}

/// A single flipped bit in the stored checksum must be reported as a mismatch, while the payload
/// still decodes: the four bytes are the frame's integrity check, not part of the content.
#[test]
fn a_corrupted_checksum_is_rejected() {
    let data: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
    let mut frame = compress_to_vec(&data[..], CompressionLevel::Uncompressed);

    let checksum_start = frame.len() - 4;
    frame[checksum_start] ^= 0xFF;

    let error =
        decode_verified(&frame, data.len()).expect_err("a corrupted checksum must not verify");
    assert!(
        error.contains("checksum mismatch"),
        "the error must name the mismatch, got: {}",
        error
    );
}
