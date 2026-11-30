//! Measuring one parameter set on one job: the part the optimiser calls thousands of times.
//!
//! Deliberately separate from the command line: the optimiser needs a function from parameters to
//! (size, speed), and tying that to argument parsing is how a search ends up measuring something
//! other than what it claims to.

use std::time::Instant;

use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::{CompressionParameters, FrameCompressor};

use crate::input::Job;

/// Repetitions per job. The reference benchmarks until a timer expires; a fixed count with a median
/// is the smallest arrangement that still reports a typical run rather than the luckiest.
pub const RUNS: usize = 5;

/// What one parameter set produced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measured {
    pub c_size: u64,
    /// Bytes per second, the unit the reference compares in.
    pub c_speed: u64,
    /// Bytes per second.
    pub d_speed: u64,
}

impl Measured {
    pub fn ratio(&self, raw: u64) -> f64 {
        if self.c_size == 0 {
            0.0
        } else {
            raw as f64 / self.c_size as f64
        }
    }

    pub fn c_speed_mbps(&self) -> f64 {
        self.c_speed as f64 / 1_000_000.0
    }

    pub fn d_speed_mbps(&self) -> f64 {
        self.d_speed as f64 / 1_000_000.0
    }
}

/// Compress every block of `job` `RUNS` times with one compressor, and verify every frame.
///
/// One compressor, reused: the pledge is set per block, so a `-B` run pays the per-block frame
/// overhead without paying the constructor once per block - which the reference does not pay
/// either. `time_limit` cuts the repetitions short; the caller is told through the returned run
/// count so an incomplete measurement cannot look like a complete one.
pub fn measure(
    job: &Job,
    parameters: CompressionParameters,
    time_limit_s: Option<f64>,
) -> Result<(Measured, usize), String> {
    let raw_len = job.raw_len();
    let mut compressor = FrameCompressor::with_parameters(parameters, None);
    let mut frames: Vec<Vec<u8>> = Vec::with_capacity(job.blocks.len());
    let mut c_size = 0u64;
    let mut compress_seconds = Vec::with_capacity(RUNS);
    let started = Instant::now();

    // One untimed pass first. The first `compress` in a process runs with cold tables, a cold heap
    // and a CPU that has not ramped, and including it made the same set report 388 and 724 MB/s in
    // two consecutive processes - which is not a measurement, it is the machine warming up.
    {
        for block in &job.blocks {
            compressor.set_source_size(Some(block.len() as u64));
            compressor.set_source(block.as_slice());
            compressor.set_drain(Vec::new());
            compressor.compress();
        }
    }

    for _ in 0..RUNS {
        let run_started = Instant::now();
        let mut total = 0u64;
        frames.clear();
        for block in &job.blocks {
            compressor.set_source_size(Some(block.len() as u64));
            compressor.set_source(block.as_slice());
            compressor.set_drain(Vec::new());
            compressor.compress();
            let frame = compressor
                .take_drain()
                .ok_or("the compressor produced no drain")?;
            total += frame.len() as u64;
            frames.push(frame);
        }
        compress_seconds.push(run_started.elapsed().as_secs_f64());
        if c_size == 0 {
            c_size = total;
        } else if total != c_size {
            // The size is a property of the encoder, not of the machine: a different number on a
            // second run is a defect, and a search over sizes that drift would pick noise.
            return Err(format!(
                "compressed size is not deterministic across runs: {c_size} then {total}"
            ));
        }
        if let Some(limit) = time_limit_s {
            if started.elapsed().as_secs_f64() >= limit {
                break;
            }
        }
    }
    let runs = compress_seconds.len();
    if c_size == 0 {
        return Err("the encoder produced empty frames".to_string());
    }

    // Every frame is round-tripped: with `-B` a broken block is as broken as a broken file, and a
    // plausible sum would hide it.
    let mut decode_seconds = 0.0;
    for (block, frame) in job.blocks.iter().zip(&frames) {
        let start = Instant::now();
        let mut decoder = StreamingDecoder::new(std::io::Cursor::new(frame.as_slice()))
            .map_err(|error| format!("a block does not decode: {error:?}"))?;
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut out)
            .map_err(|error| format!("a block does not decode: {error}"))?;
        decode_seconds += start.elapsed().as_secs_f64().max(1e-9);
        if out != *block {
            return Err("a block round-trips to different bytes".to_string());
        }
    }

    Ok((
        Measured {
            c_size,
            c_speed: rate(raw_len, median(compress_seconds)),
            d_speed: rate(raw_len, decode_seconds),
        },
        runs,
    ))
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).expect("no NaN in a duration"));
    values[values.len() / 2]
}

/// Bytes per second, never zero: a zero here divides through the scoring functions.
fn rate(bytes: u64, seconds: f64) -> u64 {
    if seconds <= 0.0 {
        return u64::MAX / 1024;
    }
    ((bytes as f64 / seconds) as u64).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_duration_is_reported_as_fast_rather_than_dividing_by_zero() {
        assert_eq!(rate(1000, 0.0), u64::MAX / 1024);
        assert!(rate(1000, 1.0) >= 999);
    }

    #[test]
    fn a_median_picks_the_middle_and_ignores_the_order() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(vec![1.0, 2.0, 3.0, 4.0, 100.0]), 3.0);
    }
}
