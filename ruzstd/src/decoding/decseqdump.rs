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

/// One recorded sequence: `(start position, literal length, offset, match length)`.
///
/// The position is the frame offset of the sequence's first literal. It is recorded here rather than
/// reconstructed by whoever reads the dump because the reconstruction is wrong by exactly the tail
/// literals: a block ends with literals that never become a sequence, so a running sum of
/// `literal + match` lengths drifts behind the true position at every block boundary. On the 8 MiB
/// fixture that drift is 595 bytes over 87 blocks, which is larger than any divergence being hunted.
type Recorded = (u32, u32, u32, u32);

static SEQUENCES: Mutex<Vec<Recorded>> = Mutex::new(Vec::new());

/// `(position, literal_length, offset, match_length)` in the order the frame stores them, with the
/// offset already resolved through the repeat-offset history.
pub fn record(pos: u32, literals: u32, offset: u32, match_len: u32) {
    if let Ok(mut guard) = SEQUENCES.lock() {
        guard.push((pos, literals, offset, match_len));
    }
}

/// The literals a block ends with, which are not part of any sequence.
///
/// `ZSTD_storeLastLiterals` writes them straight into the literal buffer, so a dump that only sees
/// sequences is missing them - and it is missing exactly the bytes a comparison needs when the
/// question is "which of us wrote a sequence the other wrote as literals".
pub fn record_tail(pos: u32, literals: u32) {
    if let Ok(mut guard) = SEQUENCES.lock() {
        guard.push((pos, 0, 0, literals));
    }
}

/// Drain what was recorded, leaving the buffer empty for the next frame.
pub fn take() -> Vec<Recorded> {
    match SEQUENCES.lock() {
        Ok(mut guard) => core::mem::take(&mut *guard),
        Err(_) => Vec::new(),
    }
}
