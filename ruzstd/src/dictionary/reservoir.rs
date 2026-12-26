use super::cover::K;
use alloc::vec::Vec;
use core::f64::consts::E;
use fastrand;
use std::{io, vec};

/// Creates a representative sample of `input` of `size` bytes.
pub fn create_sample<R: io::Read>(input: &mut R, size: usize) -> Vec<u8> {
    let reservoir = Reservoir::new(size);
    reservoir.fill(input)
}

/// A reservoir is created from an input stream.
///
/// Once filled, it will contain a best effort sample of a dataset,
/// where each input value has an equivalent probability of being included.
struct Reservoir {
    /// Where the sampled data is stored.
    ///
    /// Once the lake is filled, then this should contain a representative sample
    /// of the larger dataset.
    lake: Vec<u8>,
    /// K is the size of each sample.
    ///
    /// The original Zstd dictionary implementation states that values
    /// between 16 and 2048+ are reasonable.
    k: u16,
}

impl Reservoir {
    /// Initialize a new empty reservoir, creating an allocation of `size`.
    pub fn new(size: usize) -> Self {
        assert!(size >= 16, "Reservoirs cannot be below 16 bytes in size");
        let lake: Vec<u8> = vec![0; size];
        let k = K as u16;
        Self { lake, k }
    }

    /// Filling the reservoir is performed using Algorithm L.
    ///
    /// The return value is the populated reservoir.
    pub fn fill<R: io::Read>(mut self, source: &mut R) -> Vec<u8> {
        // https://en.wikipedia.org/wiki/Reservoir_sampling#:~:text=end%0A%20%20end%0Aend-,Optimal%3A%20Algorithm,-L%5Bedit
        // https://richardstartin.github.io/posts/reservoir-sampling#algorithm-l:~:text=%3B%0A%20%20%20%20%7D%0A%7D-,Algorithm%20L,-Algorithm%20L%20was

        // First fill the reservoir with the start of the input stream
        let mut total_bytes_read: usize = 0;
        while let Ok(num_bytes) = source.read(self.lake.as_mut_slice()) {
            total_bytes_read += num_bytes;
            // Stop when we've completely filled the buffer
            if total_bytes_read == self.lake.len() {
                break;
            }
            // If we haven't filled the lake all the way, resize it
            if num_bytes == 0 {
                self.lake.resize(total_bytes_read, 0);
            }
        }

        let mut threshold = E.powf(fastrand::f64().ln() / f64::from(self.k));
        // An index into the stream of the next sample to take
        let mut next = self.lake.len();
        // Because we're sampling k-mers of size K into the lake,
        // split the lake into chunks of k size for simplicity
        let mut lake_chunks = self
            .lake
            .chunks_mut(self.k as usize)
            .collect::<Vec<&mut [u8]>>();
        // Used when discarding chunks
        let end_of_lake = lake_chunks.len();
        let mut counter = end_of_lake / self.k as usize;
        // Algorithm L is considered better than algorithm R because it
        // determines how many inputs can be skipped, rather than
        // processing every input.

        // This is done by abusing the statistics in ways
        // I do not understand.

        // Items with a weight smaller than the threshold enter the lake,
        // replacing the item in the lake with the largest threshold

        let mut dumpster = Vec::with_capacity(self.k as usize);
        loop {
            // `num_bytes_read` is kept track of to watch for EOD.
            let num_bytes_read: u64;
            if counter == next {
                num_bytes_read = source
                    .read(lake_chunks[fastrand::usize(0..end_of_lake)])
                    .unwrap() as u64;
                // Advance at least to the next sample, skipping forward a few samples
                next += ((fastrand::f64().ln() / f64::ln(1.0 - threshold)).floor() as usize + 1)
                    * self.k as usize;
                // Update the threshold to reflect changes
                threshold *= E.powf(fastrand::f64().ln() / f64::from(end_of_lake as u32))
            } else {
                // Drop the next chunk
                num_bytes_read = source.read(&mut dumpster).unwrap() as u64;
                //source.seek_relative(self.k.into()).unwrap();
            }
            if num_bytes_read == 0 {
                break;
            }
            counter += self.k as usize;
        }
        self.lake.shrink_to_fit();
        self.lake
    }
}

#[cfg(test)]
mod tests {
    use super::Reservoir;
    use alloc::vec;
    use alloc::vec::Vec;
    use std::io::{self, Read};

    /// A slice reader that returns `Ok(0)` at end of input a few times and then fails every
    /// later read, and does the same after a long run of empty-buffer reads. Healthy code stops
    /// on the first zero-length read, so it never sees the error; a mutant that drops or
    /// inverts a stop condition hits the error instead of spinning until the test timeout.
    struct PoisonReader<'a> {
        data: &'a [u8],
        pos: usize,
        chunk: usize,
        zero_budget: usize,
        empty_reads: usize,
    }

    impl<'a> PoisonReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self::chunked(data, data.len().max(1))
        }

        fn chunked(data: &'a [u8], chunk: usize) -> Self {
            assert!(chunk > 0);
            Self {
                data,
                pos: 0,
                chunk,
                zero_budget: 4,
                empty_reads: 0,
            }
        }
    }

    impl Read for PoisonReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                self.empty_reads += 1;
                if self.empty_reads > 64 {
                    return Err(io::Error::new(io::ErrorKind::Other, "empty read loop"));
                }
                return Ok(0);
            }
            if self.pos >= self.data.len() {
                if self.zero_budget > 0 {
                    self.zero_budget -= 1;
                    return Ok(0);
                }
                return Err(io::Error::new(io::ErrorKind::Other, "read past EOF"));
            }
            let n = (self.data.len() - self.pos).min(buf.len()).min(self.chunk);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    /// A reader that serves one byte, then reports end-of-input twice, then has one more byte
    /// available. It pins the shrink path, which breaks out after the second zero.
    struct StutterReader {
        step: usize,
        empty_reads: usize,
    }

    impl StutterReader {
        fn new() -> Self {
            Self {
                step: 0,
                empty_reads: 0,
            }
        }
    }

    impl Read for StutterReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                self.empty_reads += 1;
                if self.empty_reads > 64 {
                    return Err(io::Error::new(io::ErrorKind::Other, "empty read loop"));
                }
                return Ok(0);
            }
            self.step += 1;
            match self.step {
                1 => {
                    buf[0] = 0xAA;
                    Ok(1)
                }
                2 | 3 => Ok(0),
                4 => {
                    buf[0] = 0xBB;
                    Ok(1)
                }
                _ => Ok(0),
            }
        }
    }

    /// Deadline wrapper for mutations that turn a progress loop into a spin. A timeout exits the
    /// test process instead of hanging the suite until cargo-mutants' 300 s cap, exactly as in
    /// `encoding/frame_compressor.rs` and `encoding/ldm.rs`.
    fn with_deadline<T, F>(what: &'static str, seconds: u64, f: F) -> T
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(std::time::Duration::from_secs(seconds)) {
            Ok(Ok(value)) => value,
            Ok(Err(payload)) => std::panic::resume_unwind(payload),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                std::eprintln!("{what}: did not finish within {seconds} s (deadline)");
                std::process::exit(101);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("{}: worker thread did not send a result", what)
            }
        }
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| ((i * 73 + (i >> 3) * 19 + 11) & 0xff) as u8)
            .collect()
    }

    fn digest(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    #[test]
    fn initial_fill() {
        // Create a reservoir 16 bytes in size and read
        // 16 bytes into it
        let r = Reservoir::new(16);
        let test_data = vec![0_u8; 16];
        let mut reader = PoisonReader::new(&test_data);
        let output = r.fill(&mut reader);
        assert_eq!(test_data, output);
    }

    #[test]
    fn shrinks_for_small_sample() {
        // Create a reservoir larger than the sample.
        // The output should be smaller.
        let r = Reservoir::new(32);
        let test_data = vec![0_u8; 28];
        let mut reader = PoisonReader::new(&test_data);
        let output = r.fill(&mut reader);
        assert!(output.len() == 28);
    }

    #[test]
    fn lake_doesnt_grow() {
        // Create a sample larger than the reservoir
        // The output should be smaller.
        let r = Reservoir::new(32);
        let test_data = vec![0_u8; 16_000_000];
        let mut reader = PoisonReader::new(&test_data);
        let output = r.fill(&mut reader);
        assert!(output.len() == 32);
    }

    #[test]
    fn partial_reads_do_not_shrink_the_lake() {
        let data = pattern(200);
        let mut reader = PoisonReader::chunked(&data, 4);
        let output = Reservoir::new(32).fill(&mut reader);
        assert_eq!(output.len(), 32);
        let mut expected = vec![0_u8; 32];
        expected[..4].copy_from_slice(&data[28..32]);
        assert_eq!(output, expected);
        assert_eq!(digest(&output), 0x211b_6616_9ec1_3ea1);
    }

    #[test]
    fn temporary_zero_does_not_resume_sampling() {
        let mut reader = StutterReader::new();
        let output = Reservoir::new(16).fill(&mut reader);
        assert_eq!(output, [0xAA]);
    }

    #[test]
    fn slice_reader_at_exact_lake_size_terminates() {
        // A plain slice reader returns `Ok(0)` forever once the slice is exhausted. With an
        // input exactly as long as the lake, both loops in `fill` stop only on equality:
        // `total_bytes_read == self.lake.len()` while filling and `num_bytes_read == 0` while
        // sampling. Inverting either comparison spins on `Ok(0)` forever; this test hits that
        // path (the dictionary builder test at size 16 does too) and the deadline fails the
        // process within 30 s instead of hanging until cargo-mutants' 300 s cap.
        with_deadline("create_sample slice EOF", 30, || {
            let data = pattern(16);
            let mut reader: &[u8] = &data;
            let output = super::create_sample(&mut reader, 16);
            assert_eq!(output, data);
        });
    }

    #[test]
    fn seeded_algorithm_l_battery_is_golden() {
        let mut combined: u64 = 0;
        for &size in &[16usize, 32, 48, 64, 4096] {
            for &len in &[257usize, 4096, 32768] {
                let data = pattern(len);
                for &seed in &[1u64, 2, 3, 0xdead_beef] {
                    fastrand::seed(seed ^ (size as u64) << 32 ^ len as u64);
                    let mut reader = PoisonReader::new(&data);
                    let output = Reservoir::new(size).fill(&mut reader);
                    let keep = size.min(len);
                    assert_eq!(output, data[..keep]);
                    combined = combined.rotate_left(5) ^ digest(&output) ^ (output.len() as u64);
                }
            }
        }
        assert_eq!(combined, 7_452_882_202_678_835_916);
    }
}
