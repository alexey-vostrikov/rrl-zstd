//! Sequences read back out of a compressed frame, behind the `instrumentation` feature.
//!
//! The reference's `ZSTD_generateSequences` does not describe the frame it is asked about. Its
//! collector runs with the post-block splitter switched off (`zstd_compress.c`: "Sequence
//! collection not supported when block splitting") and it also merges adjacent sequences, so on an
//! input where the splitter is active the list it prints and the frame it would emit disagree -
//! measured at 4 MB level 5: 73 477 sequences against 73 493 in a frame both sides agree on
//! byte for byte. Diffing against that list reports a divergence no decoder can see.
//!
//! Reading the sequences back out of the frame is the only oracle that ties the list to an
//! artifact. `execute_sequences` is the one place every sequence of every block passes through,
//! and it is where the repeat offsets are already resolved, so a dump taken here cannot drift from
//! what the frame actually contains.

use alloc::vec::Vec;
use std::sync::Mutex;

static SEQUENCES: Mutex<Vec<(u32, u32, u32)>> = Mutex::new(Vec::new());

/// `(literal_length, offset, match_length)` in the order the frame stores them, with the offset
/// already resolved through the repeat-offset history.
pub fn record(literals: u32, offset: u32, match_len: u32) {
    if let Ok(mut guard) = SEQUENCES.lock() {
        guard.push((literals, offset, match_len));
    }
}

/// Drain what was recorded, leaving the buffer empty for the next frame.
pub fn take() -> Vec<(u32, u32, u32)> {
    match SEQUENCES.lock() {
        Ok(mut guard) => core::mem::take(&mut *guard),
        Err(_) => Vec::new(),
    }
}
