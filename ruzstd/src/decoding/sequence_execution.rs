use super::scratch::DecoderScratch;
use crate::decoding::errors::ExecuteSequencesError;

/// Take the provided decoder and execute the sequences stored within
pub fn execute_sequences(
    scratch: &mut DecoderScratch,
    max_block_decoded_len: usize,
) -> Result<(), ExecuteSequencesError> {
    let mut literals_copy_counter = 0;
    let old_buffer_size = scratch.buffer.len();
    let mut seq_sum = 0;

    for idx in 0..scratch.sequences.len() {
        let seq = scratch.sequences[idx];
        // The frame position of this sequence: everything decoded so far. Taken before the literals
        // are pushed, because the position is where the sequence *starts*, and a caller that
        // reconstructs it from a running sum of `literal + match` drifts by every block's tail
        // literals. It has to come from the buffer's frame-wide counter, not `buffer.len()`: the
        // decoder hands this function a fresh output buffer per block, so a length-based position
        // restarts at zero at every boundary - 82 times on the 8 MiB fixture, which is enough to
        // pair every sequence with the wrong number and convict an encoder that is not wrong.
        #[cfg(feature = "instrumentation")]
        let position = scratch.buffer.total_output() as u32;

        if seq.ll > 0 {
            let high = literals_copy_counter + seq.ll as usize;
            if high > scratch.literals_buffer.len() {
                return Err(ExecuteSequencesError::NotEnoughBytesForSequence {
                    wanted: high,
                    have: scratch.literals_buffer.len(),
                });
            }
            let literals = &scratch.literals_buffer[literals_copy_counter..high];
            literals_copy_counter += seq.ll as usize;

            scratch.buffer.push(literals);
        }

        let actual_offset = do_offset_history(seq.of, seq.ll, &mut scratch.offset_hist);
        if actual_offset == 0 {
            return Err(ExecuteSequencesError::ZeroOffset);
        }
        #[cfg(feature = "instrumentation")]
        crate::decoding::decseqdump::record(position, seq.ll, actual_offset, seq.ml);
        if seq.ml > 0 {
            scratch
                .buffer
                .repeat(actual_offset as usize, seq.ml as usize)?;
        }

        seq_sum += seq.ml;
        seq_sum += seq.ll;

        if seq_sum as usize > max_block_decoded_len {
            return Err(ExecuteSequencesError::TooManyBytesGenerated {
                max: max_block_decoded_len,
                decoded: seq_sum as usize,
            });
        }
    }
    if literals_copy_counter < scratch.literals_buffer.len() {
        let rest_literals = &scratch.literals_buffer[literals_copy_counter..];
        #[cfg(feature = "instrumentation")]
        crate::decoding::decseqdump::record_tail(
            scratch.buffer.total_output() as u32,
            rest_literals.len() as u32,
        );
        scratch.buffer.push(rest_literals);
        seq_sum += rest_literals.len() as u32;
        if seq_sum as usize > max_block_decoded_len {
            return Err(ExecuteSequencesError::TooManyBytesGenerated {
                max: max_block_decoded_len,
                decoded: seq_sum as usize,
            });
        }
    }

    let diff = scratch.buffer.len() - old_buffer_size;
    assert!(
        seq_sum as usize == diff,
        "Seq_sum: {} is different from the difference in buffersize: {}",
        seq_sum,
        diff
    );
    Ok(())
}

/// Update the most recently used offsets to reflect the provided offset value, and return the
/// "actual" offset needed because offsets are not stored in a raw way, some transformations are needed
/// before you get a functional number.
///
/// The encoder mirrors this in
/// [`crate::encoding::blocks::OffsetHistory::encode`]; the two are tested against
/// each other so that they cannot drift apart.
pub(crate) fn do_offset_history(offset_value: u32, lit_len: u32, scratch: &mut [u32; 3]) -> u32 {
    let actual_offset = if lit_len > 0 {
        match offset_value {
            1..=3 => scratch[offset_value as usize - 1],
            _ => {
                //new offset
                offset_value - 3
            }
        }
    } else {
        match offset_value {
            1..=2 => scratch[offset_value as usize],
            // A malformed dictionary can seed scratch[0] with 0; saturate so this
            // resolves to 0 (rejected upstream as ZeroOffset) instead of
            // underflowing. See #115.
            3 => scratch[0].saturating_sub(1),
            _ => {
                //new offset
                offset_value - 3
            }
        }
    };

    //update history
    if lit_len > 0 {
        match offset_value {
            1 => {
                //nothing
            }
            2 => {
                scratch[1] = scratch[0];
                scratch[0] = actual_offset;
            }
            _ => {
                scratch[2] = scratch[1];
                scratch[1] = scratch[0];
                scratch[0] = actual_offset;
            }
        }
    } else {
        match offset_value {
            1 => {
                scratch[1] = scratch[0];
                scratch[0] = actual_offset;
            }
            2 => {
                scratch[2] = scratch[1];
                scratch[1] = scratch[0];
                scratch[0] = actual_offset;
            }
            _ => {
                scratch[2] = scratch[1];
                scratch[1] = scratch[0];
                scratch[0] = actual_offset;
            }
        }
    }

    actual_offset
}

#[cfg(test)]
mod tests {
    use super::{do_offset_history, execute_sequences};
    use crate::blocks::sequence_section::Sequence;
    use crate::decoding::errors::ExecuteSequencesError;
    use crate::decoding::scratch::DecoderScratch;

    /// Run a test body in a worker thread and fail the process if it does not finish in 90 s.
    ///
    /// With `actual_offset == 0` accepted by a mutated guard, `DecodeBuffer::repeat(0, ml)` spins
    /// in `repeat_in_chunks` forever (`chunksize = min(0, left) == 0`). Without a deadline the
    /// test binary would hang until cargo-mutants' 300 s timeout and be reported as TIMEOUT
    /// instead of CAUGHT. A panic in the worker is re-raised unchanged in the test thread.
    fn with_deadline<T, F>(what: &'static str, f: F) -> T
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(std::time::Duration::from_secs(90)) {
            Ok(Ok(value)) => value,
            Ok(Err(payload)) => std::panic::resume_unwind(payload),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                std::eprintln!("{what}: did not finish within 90 s (deadline)");
                std::process::exit(101);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("{}: worker thread did not send a result", what)
            }
        }
    }

    #[test]
    fn repeat_offset_minus_one_with_zero_history_does_not_underflow() {
        // A malformed dictionary can seed offset history slot 0 with 0. With
        // literal length 0 and offset code 3 ("repeat the most recent offset,
        // minus one"), `scratch[0] - 1` must not underflow; it should resolve to
        // 0, which the caller rejects as ExecuteSequencesError::ZeroOffset rather
        // than panicking (debug) or wrapping to u32::MAX (release). See #115.
        let mut scratch = [0u32, 4, 8];
        assert_eq!(do_offset_history(3, 0, &mut scratch), 0);
    }

    #[test]
    fn zero_offset_with_a_match_is_rejected_before_repeating() {
        with_deadline(
            "zero_offset_with_a_match_is_rejected_before_repeating",
            || {
                // Same malformed-dictionary shape as above, but through `execute_sequences`: the
                // resolved offset is 0 while the match length is nonzero. The guard must return
                // ZeroOffset instead of calling `repeat(0, ml)`, which cannot make progress.
                let mut scratch = DecoderScratch::new(1 << 10);
                scratch.offset_hist = [0, 4, 8];
                scratch.sequences.push(Sequence {
                    ll: 0,
                    ml: 3,
                    of: 3,
                });

                let result = execute_sequences(&mut scratch, 1 << 10);
                assert!(
                    matches!(result, Err(ExecuteSequencesError::ZeroOffset)),
                    "expected ZeroOffset, got {:?}",
                    result
                );
                assert_eq!(scratch.buffer.len(), 0);
            },
        );
    }
}
