use super::ringbuffer::RingBuffer;
use crate::decoding::errors::DecodeBufferError;
use crate::io::{Error, Read, Write};
use alloc::vec::Vec;

pub struct DecodeBuffer {
    buffer: RingBuffer,
    pub dict_content: Vec<u8>,

    pub window_size: usize,
    total_output_counter: u64,
    pub hash: crate::xxhash64::XxHash64,
}

impl Read for DecodeBuffer {
    fn read(&mut self, target: &mut [u8]) -> Result<usize, Error> {
        let max_amount = self.can_drain_to_window_size().unwrap_or(0);
        let amount = max_amount.min(target.len());

        let mut written = 0;
        self.drain_to(amount, |buf| {
            target[written..][..buf.len()].copy_from_slice(buf);
            written += buf.len();
            (buf.len(), Ok(()))
        })?;
        Ok(amount)
    }
}

impl DecodeBuffer {
    pub fn new(window_size: usize) -> DecodeBuffer {
        DecodeBuffer {
            buffer: RingBuffer::new(),
            dict_content: Vec::new(),
            window_size,
            total_output_counter: 0,
            hash: crate::xxhash64::XxHash64::with_seed(0),
        }
    }

    pub fn reset(&mut self, window_size: usize) {
        self.window_size = window_size;
        self.buffer.clear();
        self.buffer.reserve(self.window_size);
        self.dict_content.clear();
        self.total_output_counter = 0;
        {
            self.hash.reset();
        }
    }

    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    pub fn extend_and_fill(&mut self, fill_with: u8, fill_length: usize) {
        self.buffer.extend_and_fill(fill_with, fill_length);
    }

    pub fn extend_from_reader<R: Read>(
        &mut self,
        read: R,
        fill_length: usize,
    ) -> Result<(), crate::io::Error> {
        self.buffer.extend_from_reader(read, fill_length)
    }

    pub fn push(&mut self, data: &[u8]) {
        self.buffer.extend(data);
        self.total_output_counter += data.len() as u64;
    }

    /// How many bytes this frame has produced so far, across every block.
    ///
    /// Not the same as `buffer.len()`, which is the ring buffer's current occupancy: the decoder
    /// hands `execute_sequences` a fresh output buffer per block, so a position measured from
    /// `buffer.len()` restarts at zero at every block boundary. Anything that needs a frame offset -
    /// the sequence dump above all - has to read this counter instead.
    #[allow(dead_code)]
    pub fn total_output(&self) -> u64 {
        self.total_output_counter
    }

    pub fn repeat(&mut self, offset: usize, match_length: usize) -> Result<(), DecodeBufferError> {
        if offset > self.buffer.len() {
            self.repeat_from_dict(offset, match_length)
        } else {
            let buf_len = self.buffer.len();
            let start_idx = buf_len - offset;
            let end_idx = start_idx + match_length;

            self.buffer.reserve(match_length);
            if end_idx > buf_len {
                // We need to copy in chunks.
                self.repeat_in_chunks(offset, match_length, start_idx);
            } else {
                // can just copy parts of the existing buffer
                // SAFETY: Requirements checked:
                // 1. start_idx + match_length must be <= self.buffer.len()
                //      We know that:
                //      1. start_idx = self.buffer.len() - offset
                //      2. end_idx = start_idx + match_length
                //      3. end_idx <= self.buffer.len()
                //      Thus follows: start_idx + match_length <= self.buffer.len()
                //
                // 2. explicitly reserved enough memory for the whole match_length
                unsafe {
                    self.buffer
                        .extend_from_within_unchecked(start_idx, match_length)
                };
            }

            self.total_output_counter += match_length as u64;
            Ok(())
        }
    }

    fn repeat_in_chunks(&mut self, offset: usize, match_length: usize, start_idx: usize) {
        // We have at max offset bytes in one chunk, the last one can be smaller
        let mut start_idx = start_idx;
        let mut copied_counter_left = match_length;
        // TODO this can  be optimized further I think.
        // Each time we copy a chunk we have a repetiton of length 'offset', so we can copy offset * iteration many bytes from start_idx
        while copied_counter_left > 0 {
            let chunksize = usize::min(offset, copied_counter_left);

            // SAFETY: Requirements checked:
            // 1. start_idx + chunksize must be <= self.buffer.len()
            //      We know that:
            //      1. start_idx starts at buffer.len() - offset
            //      2. chunksize <= offset (== offset for each iteration but the last, and match_length modulo offset in the last iteration)
            //      3. the buffer grows by offset many bytes each iteration but the last
            //      4. start_idx is increased by the same amount as the buffer grows each iteration
            //
            //      Thus follows: start_idx + chunksize == self.buffer.len() in each iteration but the last, where match_length modulo offset == chunksize < offset
            //          Meaning: start_idx + chunksize <= self.buffer.len()
            //
            // 2. explicitly reserved enough memory for the whole match_length
            unsafe {
                self.buffer
                    .extend_from_within_unchecked(start_idx, chunksize)
            };
            copied_counter_left -= chunksize;
            start_idx += chunksize;
        }
    }

    #[cold]
    fn repeat_from_dict(
        &mut self,
        offset: usize,
        match_length: usize,
    ) -> Result<(), DecodeBufferError> {
        if self.total_output_counter <= self.window_size as u64 {
            // at least part of that repeat is from the dictionary content
            let bytes_from_dict = offset - self.buffer.len();

            if bytes_from_dict > self.dict_content.len() {
                return Err(DecodeBufferError::NotEnoughBytesInDictionary {
                    got: self.dict_content.len(),
                    need: bytes_from_dict,
                });
            }

            if bytes_from_dict < match_length {
                let dict_slice = &self.dict_content[self.dict_content.len() - bytes_from_dict..];
                self.buffer.extend(dict_slice);

                self.total_output_counter += bytes_from_dict as u64;
                return self.repeat(self.buffer.len(), match_length - bytes_from_dict);
            } else {
                let low = self.dict_content.len() - bytes_from_dict;
                let high = low + match_length;
                let dict_slice = &self.dict_content[low..high];
                self.buffer.extend(dict_slice);
                // The whole match came from the dictionary, so `repeat` above the branch is not
                // reached. The frame offset has to advance anyway: without this the positional
                // dump stopped at the first all-dictionary match, and every sequence after it
                // carried the offset of a literal.
                self.total_output_counter += match_length as u64;
            }
            Ok(())
        } else {
            Err(DecodeBufferError::OffsetTooBig {
                offset,
                buf_len: self.buffer.len(),
            })
        }
    }

    /// Check if and how many bytes can currently be drawn from the buffer
    pub fn can_drain_to_window_size(&self) -> Option<usize> {
        if self.buffer.len() > self.window_size {
            Some(self.buffer.len() - self.window_size)
        } else {
            None
        }
    }

    //How many bytes can be drained if the window_size does not have to be maintained
    pub fn can_drain(&self) -> usize {
        self.buffer.len()
    }

    /// Drain as much as possible while retaining enough so that decoding si still possible with the required window_size
    /// At best call only if can_drain_to_window_size reports a 'high' number of bytes to reduce allocations
    pub fn drain_to_window_size(&mut self) -> Option<Vec<u8>> {
        //TODO investigate if it is possible to return the std::vec::Drain iterator directly without collecting here
        match self.can_drain_to_window_size() {
            None => None,
            Some(can_drain) => {
                let mut vec = Vec::with_capacity(can_drain);
                self.drain_to(can_drain, |buf| {
                    vec.extend_from_slice(buf);
                    (buf.len(), Ok(()))
                })
                .ok()?;
                Some(vec)
            }
        }
    }

    pub fn drain_to_window_size_writer(&mut self, mut sink: impl Write) -> Result<usize, Error> {
        match self.can_drain_to_window_size() {
            None => Ok(0),
            Some(can_drain) => self.drain_to(can_drain, |buf| write_all_bytes(&mut sink, buf)),
        }
    }

    /// drain the buffer completely
    pub fn drain(&mut self) -> Vec<u8> {
        let (slice1, slice2) = self.buffer.as_slices();
        {
            self.hash.write(slice1);
            self.hash.write(slice2);
        }

        let mut vec = Vec::with_capacity(slice1.len() + slice2.len());
        vec.extend_from_slice(slice1);
        vec.extend_from_slice(slice2);
        self.buffer.clear();
        vec
    }

    pub fn drain_to_writer(&mut self, mut sink: impl Write) -> Result<usize, Error> {
        let write_limit = self.buffer.len();
        self.drain_to(write_limit, |buf| write_all_bytes(&mut sink, buf))
    }

    pub fn read_all(&mut self, target: &mut [u8]) -> Result<usize, Error> {
        let amount = self.buffer.len().min(target.len());

        let mut written = 0;
        self.drain_to(amount, |buf| {
            target[written..][..buf.len()].copy_from_slice(buf);
            written += buf.len();
            (buf.len(), Ok(()))
        })?;
        Ok(amount)
    }

    /// Semantics of write_bytes:
    /// Should dump as many of the provided bytes as possible to whatever sink until no bytes are left or an error is encountered
    /// Return how many bytes have actually been dumped to the sink.
    fn drain_to(
        &mut self,
        amount: usize,
        mut write_bytes: impl FnMut(&[u8]) -> (usize, Result<(), Error>),
    ) -> Result<usize, Error> {
        if amount == 0 {
            return Ok(0);
        }

        struct DrainGuard<'a> {
            buffer: &'a mut RingBuffer,
            amount: usize,
        }

        impl Drop for DrainGuard<'_> {
            fn drop(&mut self) {
                if self.amount != 0 {
                    self.buffer.drop_first_n(self.amount);
                }
            }
        }

        let mut drain_guard = DrainGuard {
            buffer: &mut self.buffer,
            amount: 0,
        };

        let (slice1, slice2) = drain_guard.buffer.as_slices();
        let n1 = slice1.len().min(amount);
        let n2 = slice2.len().min(amount - n1);

        if n1 != 0 {
            let (written1, res1) = write_bytes(&slice1[..n1]);
            self.hash.write(&slice1[..written1]);
            drain_guard.amount += written1;

            // Apparently this is what clippy thinks is the best way of expressing this
            res1?;

            // Only if the first call to write_bytes was not a partial write we can continue with slice2
            // Partial writes SHOULD never happen without res1 being an error, but lets just protect against it anyways.
            if written1 == n1 && n2 != 0 {
                let (written2, res2) = write_bytes(&slice2[..n2]);
                self.hash.write(&slice2[..written2]);
                drain_guard.amount += written2;

                // Apparently this is what clippy thinks is the best way of expressing this
                res2?;
            }
        }

        let amount_written = drain_guard.amount;
        // Make sure we don't accidentally drop `DrainGuard` earlier.
        drop(drain_guard);

        Ok(amount_written)
    }
}

/// Like Write::write_all but returns partial write length even on error
fn write_all_bytes(mut sink: impl Write, buf: &[u8]) -> (usize, Result<(), Error>) {
    let mut written = 0;
    while written < buf.len() {
        match sink.write(&buf[written..]) {
            Ok(0) => return (written, Ok(())),
            Ok(w) => written += w,
            Err(e) => return (written, Err(e)),
        }
    }
    (written, Ok(()))
}

#[cfg(test)]
mod tests {
    use super::{write_all_bytes, DecodeBuffer};
    use crate::io::{Error, ErrorKind, Read, Write};

    extern crate std;
    use alloc::vec;
    use alloc::vec::Vec;

    #[test]
    fn short_writer() {
        struct ShortWriter {
            buf: Vec<u8>,
            write_len: usize,
        }

        impl Write for ShortWriter {
            fn write(&mut self, buf: &[u8]) -> std::result::Result<usize, Error> {
                if buf.len() > self.write_len {
                    self.buf.extend_from_slice(&buf[..self.write_len]);
                    Ok(self.write_len)
                } else {
                    self.buf.extend_from_slice(buf);
                    Ok(buf.len())
                }
            }

            fn flush(&mut self) -> std::result::Result<(), Error> {
                Ok(())
            }
        }

        let mut short_writer = ShortWriter {
            buf: vec![],
            write_len: 10,
        };

        let mut decode_buf = DecodeBuffer::new(100);
        decode_buf.push(b"0123456789");
        decode_buf.repeat(10, 90).unwrap();
        let repeats = 1000;
        for _ in 0..repeats {
            assert_eq!(decode_buf.len(), 100);
            decode_buf.repeat(10, 50).unwrap();
            assert_eq!(decode_buf.len(), 150);
            decode_buf
                .drain_to_window_size_writer(&mut short_writer)
                .unwrap();
            assert_eq!(decode_buf.len(), 100);
        }

        assert_eq!(short_writer.buf.len(), repeats * 50);
        decode_buf.drain_to_writer(&mut short_writer).unwrap();
        assert_eq!(short_writer.buf.len(), repeats * 50 + 100);
    }

    #[test]
    fn wouldblock_writer() {
        struct WouldblockWriter {
            buf: Vec<u8>,
            last_blocked: usize,
            block_every: usize,
        }

        impl Write for WouldblockWriter {
            fn write(&mut self, buf: &[u8]) -> std::result::Result<usize, Error> {
                if self.last_blocked < self.block_every {
                    self.buf.extend_from_slice(buf);
                    self.last_blocked += 1;
                    Ok(buf.len())
                } else {
                    self.last_blocked = 0;
                    Err(Error::from(ErrorKind::WouldBlock))
                }
            }

            fn flush(&mut self) -> std::result::Result<(), Error> {
                Ok(())
            }
        }

        let mut short_writer = WouldblockWriter {
            buf: vec![],
            last_blocked: 0,
            block_every: 5,
        };

        let mut decode_buf = DecodeBuffer::new(100);
        decode_buf.push(b"0123456789");
        decode_buf.repeat(10, 90).unwrap();
        let repeats = 1000;
        for _ in 0..repeats {
            assert_eq!(decode_buf.len(), 100);
            decode_buf.repeat(10, 50).unwrap();
            assert_eq!(decode_buf.len(), 150);
            let mut spins = 0;
            loop {
                spins += 1;
                assert!(
                    spins <= 10_000,
                    "drain_to_window_size_writer does not advance"
                );
                match decode_buf.drain_to_window_size_writer(&mut short_writer) {
                    Ok(written) => {
                        if written == 0 {
                            break;
                        }
                    }
                    Err(e) => {
                        if e.kind() == ErrorKind::WouldBlock {
                            continue;
                        } else {
                            panic!("Unexpected error {:?}", e);
                        }
                    }
                }
            }
            assert_eq!(decode_buf.len(), 100);
        }

        assert_eq!(short_writer.buf.len(), repeats * 50);
        let mut spins = 0;
        loop {
            spins += 1;
            assert!(spins <= 10_000, "drain_to_writer does not advance");
            match decode_buf.drain_to_writer(&mut short_writer) {
                Ok(written) => {
                    if written == 0 {
                        break;
                    }
                }
                Err(e) => {
                    if e.kind() == ErrorKind::WouldBlock {
                        continue;
                    } else {
                        panic!("Unexpected error {:?}", e);
                    }
                }
            }
        }
        assert_eq!(short_writer.buf.len(), repeats * 50 + 100);
    }

    /// `total_output` counts every block's output, and the two repeat branches meet correctly
    /// at the buffer boundary and in the dictionary path.
    #[test]
    fn total_output_and_repeat_boundaries_are_golden() {
        let mut buf = DecodeBuffer::new(32);
        assert_eq!(0, buf.total_output(), "empty buffer emitted nothing");
        buf.push(b"abcd");
        assert_eq!(4, buf.total_output());
        buf.repeat(2, 3).expect("overlapping copy");
        assert_eq!(7, buf.total_output());
        assert_eq!(b"abcdcdc", &buf.drain()[..]);
        assert_eq!(
            7,
            buf.total_output(),
            "drain does not change the frame counter"
        );
        buf.reset(16);
        assert_eq!(0, buf.total_output(), "reset zeroes the frame counter");

        // offset == buffer.len() is an in-buffer repeat, not a dictionary repeat. Once the
        // frame is past its window the dictionary branch rejects the offset, so the two paths
        // are distinguishable.
        let mut buf = DecodeBuffer::new(2);
        buf.push(b"abcd");
        assert_eq!(4, buf.total_output());
        buf.repeat(4, 2)
            .expect("offset == len copies from the buffer");
        assert_eq!(6, buf.total_output());
        assert_eq!(b"abcdab", &buf.drain()[..]);

        // end_idx == buf_len: match_length equals offset, so the chunked path would perform
        // the same single copy as the direct path.
        let mut buf = DecodeBuffer::new(2);
        buf.push(b"abcd");
        buf.repeat(4, 4)
            .expect("repeat exactly to the end of the buffer");
        assert_eq!(8, buf.total_output());
        assert_eq!(b"abcdabcd", &buf.drain()[..]);

        // Dictionary match that starts in the dictionary and continues in the output: the
        // frame offset advances by the dictionary bytes and then by the repeated bytes.
        let mut buf = DecodeBuffer::new(4096);
        buf.dict_content.extend_from_slice(b"ABCDWXYZ");
        buf.repeat(4, 6).expect("dictionary and repeat");
        assert_eq!(6, buf.total_output());
        assert_eq!(b"WXYZWX", &buf.drain()[..]);

        // Equality of bytes_from_dict and match_length is the all-dictionary case at the
        // boundary of the two branches.
        let mut buf = DecodeBuffer::new(4096);
        buf.dict_content.extend_from_slice(b"ABCDWXYZ");
        buf.repeat(4, 4).expect("match entirely in the dictionary");
        assert_eq!(4, buf.total_output());
        assert_eq!(b"WXYZ", &buf.drain()[..]);
    }

    /// A partial write without an error must stop after the first ring slice: the second slice
    /// is only reachable when the first was written completely. The condition in `drain_to` is
    /// `written1 == n1 && n2 != 0`; with `||` a partial first slice lets the second slice
    /// through and both the return value and the retained buffer expose it.
    #[test]
    fn drain_to_partial_first_slice_stops_before_second() {
        // Force a wrapped ring buffer with two non-empty slices. Capacity is 9 after pushing 6.
        let mut buf = DecodeBuffer::new(16);
        buf.push(b"abcdef");
        let mut first = [0u8; 2];
        assert_eq!(2, buf.read_all(&mut first).unwrap());
        assert_eq!(b"ab", &first);
        // head = 2, tail = 6; appending 4 wraps into [6..9] and [0..1].
        buf.push(b"GHIJ");
        assert_eq!(8, buf.len());

        let mut calls = 0usize;
        let mut seen: Vec<u8> = Vec::new();
        let written = buf
            .drain_to(8, |slice| {
                calls += 1;
                if calls == 1 {
                    // Write two bytes and report Ok(()) without finishing the slice: a
                    // short write with no error, which the guard must respect.
                    seen.extend_from_slice(&slice[..2]);
                    (2, Ok(()))
                } else {
                    seen.extend_from_slice(slice);
                    (slice.len(), Ok(()))
                }
            })
            .expect("partial write without error");
        assert_eq!(2, written, "only the first write is accounted for");
        assert_eq!(1, calls, "second half of the ring must not be called");
        assert_eq!(b"cd", &seen[..]);
        assert_eq!(6, buf.len());
        assert_eq!(b"efGHIJ", &buf.drain()[..]);
    }

    /// `write_all_bytes` must not call the sink with an empty slice after the buffer is fully
    /// written; a writer that rejects empty writes exposes the off-by-one in `written <= len`.
    #[test]
    fn write_all_bytes_does_not_probe_with_empty_slice() {
        struct NoEmptyWriter {
            buf: Vec<u8>,
            emptied: bool,
        }
        impl Write for NoEmptyWriter {
            fn write(&mut self, buf: &[u8]) -> std::result::Result<usize, Error> {
                if buf.is_empty() {
                    self.emptied = true;
                    return Err(Error::from(ErrorKind::Other));
                }
                self.buf.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::result::Result<(), Error> {
                Ok(())
            }
        }

        let mut sink = NoEmptyWriter {
            buf: Vec::new(),
            emptied: false,
        };
        let (written, result) = write_all_bytes(&mut sink, b"abc");
        assert_eq!(3, written);
        assert!(
            result.is_ok(),
            "empty write must not be called: {:?}",
            result
        );
        assert!(!sink.emptied, "writer received an empty slice");
        assert_eq!(b"abc", &sink.buf[..]);
    }

    /// Window/drain methods and their exact return values: the contract is that the last
    /// `window_size` bytes stay in the buffer until the frame ends, and each drain variant
    /// reports the number of bytes it actually moved.
    #[test]
    fn window_and_drain_return_values_are_exact() {
        let mut buf = DecodeBuffer::new(4);
        assert_eq!(None, buf.can_drain_to_window_size());
        let mut sink: Vec<u8> = Vec::new();
        assert_eq!(0, buf.drain_to_window_size_writer(&mut sink).unwrap());
        assert!(sink.is_empty());

        // `Read` must return 0 when the buffer has nothing drainable.
        let mut target = [0u8; 4];
        assert_eq!(0, buf.read(&mut target).unwrap());

        buf.push(b"12345");
        assert_eq!(Some(1), buf.can_drain_to_window_size());
        let mut sink: Vec<u8> = Vec::new();
        assert_eq!(1, buf.drain_to_window_size_writer(&mut sink).unwrap());
        assert_eq!(b"1", &sink[..]);
        assert_eq!(4, buf.len());

        buf.push(b"XYZ");
        assert_eq!(7, buf.len());
        let mut sink: Vec<u8> = Vec::new();
        assert_eq!(7, buf.drain_to_writer(&mut sink).unwrap());
        assert_eq!(b"2345XYZ", &sink[..]);
        assert_eq!(0, buf.len());

        buf.push(b"abcdef");
        let mut target = [0xAAu8; 4];
        assert_eq!(4, buf.read_all(&mut target).unwrap());
        assert_eq!(b"abcd", &target[..]);
        assert_eq!(2, buf.len());
    }

    /// `read` and `read_all` report zero once they have drained the buffer. If either reports
    /// progress without removing bytes the caller loops forever; running the drain loop under
    /// the watchdog turns that mutation into a fast failure.
    #[test]
    fn read_and_read_all_terminate_under_watchdog() {
        crate::tests::with_watchdog("DecodeBuffer::read/read_all drain loop", || {
            let mut buf = DecodeBuffer::new(4);
            let mut target = [0u8; 4];
            loop {
                let n = buf.read(&mut target).expect("read");
                if n == 0 {
                    break;
                }
            }

            let mut buf = DecodeBuffer::new(8);
            buf.push(b"abcdef");
            let mut target = [0u8; 4];
            let mut total = 0usize;
            loop {
                let n = buf.read_all(&mut target).expect("read_all");
                if n == 0 {
                    break;
                }
                total += n;
            }
            assert_eq!(6, total, "read_all must yield all bytes");
        });
    }

    /// Chunked repeat writes in `offset`-sized pieces and terminates on the last short piece.
    /// Under `while copied_counter_left >= 0` the loop spins forever at zero; the watchdog turns
    /// the hang into a test failure instead of a 300 s timeout.
    #[test]
    fn chunked_repeat_terminates_under_watchdog() {
        crate::tests::with_watchdog("DecodeBuffer::repeat_in_chunks", || {
            let mut buf = DecodeBuffer::new(64);
            buf.push(b"abc");
            buf.repeat(3, 10).expect("repeat in parts");
            assert_eq!(13, buf.len());
            assert_eq!(13, buf.total_output());
            assert_eq!(b"abcabcabcabca", &buf.drain()[..]);
        });
    }
}
