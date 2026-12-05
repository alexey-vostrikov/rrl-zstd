//! The decoder against arbitrary bytes, which is the only place this crate reads input it did not
//! produce.
//!
//! Ported from the shape of the reference's `tests/roundTripCrash.c` fuzz driver: under
//! `FUZZING_BUILD_MODE_UNSAFE_FOR_PRODUCTION` that file calls `abort()` when a decompression
//! disagrees with its input, and here libFuzzer does the same with a panic.
//!
//! The output is bounded by a writer that refuses more than [`OUTPUT_LIMIT`] bytes. Without it a
//! mutated frame header can declare a content size in the gigabytes and the finding would be
//! "allocator exhausted", which says nothing about the decoder. With it, a frame that claims more
//! than the limit is a normal `Err` from the writer, and the run continues looking for real faults.
//!
//! What counts as a failure: a panic of any kind - slice index out of range, arithmetic overflow in
//! debug, an explicit `unwrap` - a read past the end of the input, or a loop that does not
//! terminate. A decode error is not a failure: refusing malformed input is the job.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ruzstd::decoding::StreamingDecoder;
use std::io::{self, Write};

/// Enough for any frame this crate is meant to decode in a test, and small enough that a fuzzer
/// run cannot exhaust memory on a crafted size field.
const OUTPUT_LIMIT: usize = 16 << 20;

struct Limited {
    written: usize,
}

impl Write for Limited {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written.saturating_add(buf.len()) > OUTPUT_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "output limit reached",
            ));
        }
        self.written += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fuzz_target!(|data: &[u8]| {
    let mut decoder = match StreamingDecoder::new(data) {
        Ok(decoder) => decoder,
        // A rejected header is the decoder doing its job.
        Err(_) => return,
    };
    let mut sink = Limited { written: 0 };
    // Both the error and the short copy are acceptable outcomes; what must not happen is a panic
    // or a decoder that keeps asking for bytes forever.
    let _ = io::copy(&mut decoder, &mut sink);
});
