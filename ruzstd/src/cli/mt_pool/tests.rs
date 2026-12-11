//! The reference's `tests/poolTests.c`, ported as properties of [`compress_mt`].
//!
//! The reference test drives `POOL_create`/`POOL_add`/`POOL_free`/`POOL_resize` directly. This
//! pool has no such surface: it is a job pipeline created for one `compress_mt` call, so the
//! properties have to be stated in terms of the frame it writes and the threads it creates. The
//! table of what maps to what, and what has no analogue at all, is `docs/mt-pool-tests.md`.
//!
//! No test sleeps in the hot path. Jobs are tiny and the ordering property is checked against a
//! frame built job by job, not against a wall clock. The tests that could hang - the full queue,
//! the invalid counts and the failed sink - run the pool on another thread and wait with
//! `recv_timeout`, so a deadlock is a failed test instead of a hung CI.

use super::*;
use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::parameters::CompressionParameters;
use ruzstd::encoding::CompressionLevel;
use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::time::Instant;

/// A job small enough that a few KiB is many jobs, which is what fills the pipeline. The real
/// plan cannot go below 512 KiB, so these tests pass `job_size` and `overlap` to `compress_mt`
/// directly instead of taking them from `mt_job_plan`.
const JOB: usize = 256;
const OVERLAP: usize = 32;

/// `compress_mt` owns process-wide names (`zstd-job-N`), and the worker-count test counts them.
/// Serialising the pool tests keeps one test's live workers out of another's observation. The
/// poison case is ignored: a panicking test has already failed.
static POOL_LOCK: Mutex<()> = Mutex::new(());

fn pool_lock() -> MutexGuard<'static, ()> {
    POOL_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The job configuration the CLI would build for a source of `len` bytes at numeric level 3.
fn job_config(len: usize, checksum: bool) -> MtJobConfig {
    let parameters =
        CompressionParameters::for_size(CompressionLevel::numeric(3), Some(len as u64));
    let mut compressor =
        FrameCompressor::<&'static [u8], Vec<u8>, MatchGeneratorDriver>::with_parameters(
            parameters,
            Some(len as u64),
        );
    compressor.set_content_checksum(checksum);
    compressor.mt_job_config()
}

/// Deterministic source with alternating compressible runs and noise, so consecutive jobs are
/// different byte strings: an ordering bug cannot hide behind identical job payloads.
fn source(len: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9u32;
    (0..len)
        .map(|i| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if (i / 37) % 3 == 0 {
                (i as u8).wrapping_mul(3)
            } else {
                (state >> 24) as u8
            }
        })
        .collect()
}

fn compress(
    source: &[u8],
    config: &MtJobConfig,
    options: MtOptions,
    out: &mut dyn Write,
) -> Result<(), String> {
    let mut reader = io::Cursor::new(source);
    compress_mt(config, &mut reader, options, out)
}

/// The frame built one job at a time, independently of the pool: job `i` from its own source
/// slice and the previous job's tail as prefix, in job order. This is what "the frame is the
/// jobs in job order" means, so comparing the pool's output with it fails on both a missing job
/// and a reordered one, deterministically.
fn expected_frame(config: &MtJobConfig, source: &[u8], job_size: usize, overlap: usize) -> Vec<u8> {
    let mut frame = Vec::new();
    let mut start = 0usize;
    let mut first = true;
    while start < source.len() {
        let end = (start + job_size).min(source.len());
        let last = end == source.len();
        let prefix = if first {
            None
        } else {
            Some(&source[start - overlap..start])
        };
        let mut encoder = config.encoder(first);
        encoder.set_drain(Vec::new());
        encoder
            .try_compress_mt_job(&source[start..end], prefix, first, last, None)
            .expect("a job of the reference frame must encode");
        frame.extend_from_slice(
            &encoder
                .take_drain()
                .expect("the job encoder must keep its drain"),
        );
        start = end;
        first = false;
    }
    frame
}

fn decode(frame: &[u8]) -> io::Result<Vec<u8>> {
    let mut decoder = StreamingDecoder::new(frame)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    let mut decoded = Vec::new();
    decoder.read_to_end(&mut decoded)?;
    Ok(decoded)
}

#[derive(Default)]
struct Recorder {
    bytes: Vec<u8>,
    writes: usize,
}

impl Write for Recorder {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Run `job` on its own thread and fail if it has not returned in `seconds`. Every test that
/// could hang goes through this: a deadlock has to be a red test, not a stuck CI job.
fn within<T: Send + 'static>(
    label: &str,
    seconds: u64,
    job: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (sender, receiver) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = sender.send(job());
    });
    match receiver.recv_timeout(Duration::from_secs(seconds)) {
        Ok(value) => {
            worker.join().expect("the test thread panicked");
            value
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!(
                "{}: no result within {} s; the pool is stuck",
                label, seconds
            )
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            worker
                .join()
                .expect_err("a disconnected sender means the test thread panicked");
            panic!("{}: the test thread panicked", label);
        }
    }
}

/// `testOrder`: all jobs run, and the output is the jobs in job order. The reference checks
/// `data.i == 16` and `data.data[i] == i`; here the same fact is the frame equalling the
/// job-by-job concatenation and decoding back to the source.
#[test]
fn all_jobs_run_and_are_written_in_job_order() {
    let _guard = pool_lock();
    let len = 16 * JOB + 37;
    let src = source(len);
    let config = job_config(len, false);
    let expected = expected_frame(&config, &src, JOB, OVERLAP);
    for workers in [1, 2, 4] {
        let source = src.clone();
        let frame = expected.clone();
        let (out, result) = within("job order", 30, move || {
            let mut out = Recorder::default();
            let result = compress(
                &source,
                &job_config(len, false),
                MtOptions {
                    job_size: JOB,
                    overlap: OVERLAP,
                    workers,
                    frame_checksum: false,
                    source_size: None,
                },
                &mut out,
            );
            (out, result)
        });
        result.unwrap_or_else(|error| panic!("workers={}: {}", workers, error));
        assert_eq!(
            out.bytes, frame,
            "workers={}: the frame is not the jobs in job order",
            workers
        );
        assert_eq!(
            decode(&out.bytes).expect("the frame must decode"),
            src,
            "workers={}: the frame is missing part of the source",
            workers
        );
    }
}

/// A source that hands the reader seven bytes at a time, so the reader, the workers and the
/// writer interleave instead of the source arriving in one call.
struct Dribble<'a> {
    data: &'a [u8],
    at: usize,
}

impl Read for Dribble<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.data.len() - self.at;
        if left == 0 {
            return Ok(0);
        }
        let len = buf.len().min(7).min(left);
        buf[..len].copy_from_slice(&self.data[self.at..self.at + len]);
        self.at += len;
        Ok(len)
    }
}

/// A sink that yields on every write, giving the workers a chance to run while the writer is
/// still busy with the previous job.
#[derive(Default)]
struct YieldingSink {
    recorder: Recorder,
}

impl Write for YieldingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.recorder.write(buf)?;
        std::thread::yield_now();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `testWait`: jobs do not deadlock when the pipeline is full - more jobs than `workers + 2`
/// buffers, a reader that cannot fill a buffer in one call, and a writer that does not drain
/// instantly. The reference sleeps 1 ms per job; here the pressure comes from the small job size
/// and the narrow reads, and the timeout is the assertion.
#[test]
fn a_full_pipeline_does_not_deadlock() {
    let _guard = pool_lock();
    let len = 16 * JOB + 37;
    for workers in [1, 2, 4] {
        let src = source(len);
        let (result, bytes) = within("full pipeline", 30, move || {
            let config = job_config(len, true);
            let mut reader = Dribble { data: &src, at: 0 };
            let mut sink = YieldingSink::default();
            let result = compress_mt(
                &config,
                &mut reader,
                MtOptions {
                    job_size: JOB,
                    overlap: OVERLAP,
                    workers,
                    frame_checksum: true,
                    source_size: None,
                },
                &mut sink,
            );
            (result, sink.recorder.bytes)
        });
        result.unwrap_or_else(|error| panic!("workers={}: {}", workers, error));
        assert_eq!(
            decode(&bytes).expect("the frame must decode"),
            source(len),
            "workers={}: the frame is missing part of the source",
            workers
        );
    }
}

/// `POOL_create(0, 1)` fails. Ours says so with an error value: a panic and a wait that never
/// ends are the two outcomes this must not have.
#[test]
fn zero_workers_is_refused_without_panicking_or_hanging() {
    let _guard = pool_lock();
    let len = 4 * JOB;
    let src = source(len);
    let result = within("workers = 0", 10, move || {
        let config = job_config(len, false);
        let mut out = Recorder::default();
        compress(
            &src,
            &config,
            MtOptions {
                job_size: JOB,
                overlap: OVERLAP,
                workers: 0,
                frame_checksum: false,
                source_size: Some(len as u64),
            },
            &mut out,
        )
        .map(|()| out.bytes)
    });
    let error = result.expect_err("workers = 0 must be refused");
    assert!(
        error.contains("worker"),
        "the refusal must name the worker count: {}",
        error
    );
}

/// The same for a zero job size: the old code had a `debug_assert`, which is a panic in the dev
/// profile and silence in release. Both are wrong; the caller gets a value either way.
#[test]
fn zero_job_size_is_refused_without_panicking_or_hanging() {
    let _guard = pool_lock();
    let len = 4 * JOB;
    let src = source(len);
    let result = within("job size = 0", 10, move || {
        let config = job_config(len, false);
        let mut out = Recorder::default();
        compress(
            &src,
            &config,
            MtOptions {
                job_size: 0,
                overlap: 0,
                workers: 1,
                frame_checksum: false,
                source_size: Some(len as u64),
            },
            &mut out,
        )
        .map(|()| out.bytes)
    });
    let error = result.expect_err("job_size = 0 must be refused");
    assert!(
        error.contains("job size"),
        "the refusal must name the job size: {}",
        error
    );
}

/// An absurd worker count is clamped, as the reference clamps `nbWorkers` at
/// `ZSTDMT_NBWORKERS_MAX`, and the frame is still the one worker's frame.
#[test]
fn an_absurd_worker_count_is_clamped_not_a_panic() {
    let _guard = pool_lock();
    let len = 4 * JOB;
    let src = source(len);
    let config = job_config(len, false);
    let mut one = Recorder::default();
    compress(
        &src,
        &config,
        MtOptions {
            job_size: JOB,
            overlap: OVERLAP,
            workers: 1,
            frame_checksum: false,
            source_size: Some(len as u64),
        },
        &mut one,
    )
    .expect("one worker");
    let result = within("worker count overflow", 30, move || {
        let config = job_config(len, false);
        let mut out = Recorder::default();
        compress(
            &src,
            &config,
            MtOptions {
                job_size: JOB,
                overlap: OVERLAP,
                workers: usize::MAX,
                frame_checksum: false,
                source_size: Some(len as u64),
            },
            &mut out,
        )
        .map(|()| out.bytes)
    });
    assert_eq!(
        result.expect("a huge worker count must be clamped"),
        one.bytes,
        "a clamped count must write the same frame"
    );
}

/// Count the live threads whose name `compress_mt` gives them. The pool is the only producer of
/// this name, and `POOL_LOCK` keeps another test's workers out of the sample.
#[cfg(target_os = "linux")]
fn live_pool_threads() -> usize {
    let tasks =
        std::fs::read_dir("/proc/self/task").expect("a Linux /proc to observe the pool's threads");
    tasks
        .filter_map(|task| {
            let path = task.ok()?.path().join("comm");
            let name = std::fs::read_to_string(path).ok()?;
            name.trim_end().starts_with("zstd-job-").then_some(())
        })
        .count()
}

/// `testThreadReduction`, the half that is observable without a resize: the pool creates exactly
/// `MtOptions.workers` threads. The reference observes peak concurrency from inside the job; our
/// jobs are encoder calls with no hook, but the thread names make the pool's width visible from
/// outside, which is the same number for a pool whose width never changes.
#[cfg(target_os = "linux")]
#[test]
fn the_pool_has_exactly_the_requested_workers() {
    let _guard = pool_lock();
    let len = 16 * JOB;
    let src = source(len);
    for workers in [1, 2, 4] {
        let source = src.clone();
        let (seen, result) = within("pool width", 30, move || {
            let config = job_config(len, false);
            let mut sink = SamplingSink {
                recorder: Recorder::default(),
                seen: None,
                want: workers,
            };
            let mut reader = io::Cursor::new(&source[..]);
            let result = compress_mt(
                &config,
                &mut reader,
                MtOptions {
                    job_size: JOB,
                    overlap: OVERLAP,
                    workers,
                    frame_checksum: false,
                    source_size: None,
                },
                &mut sink,
            );
            (sink.seen, result)
        });
        result.unwrap_or_else(|error| panic!("workers={}: {}", workers, error));
        assert_eq!(
            seen,
            Some(workers),
            "workers={}: the pool must have exactly that many live zstd-job threads",
            workers
        );
    }
}

/// Records the pool's width at the first write. All workers are spawned before the coordinator
/// writes anything, so the sample is taken when every requested thread exists. A worker's name is
/// set when it starts, which is not necessarily before the coordinator's first write, hence the
/// short bounded wait for the last one to be scheduled.
#[cfg(target_os = "linux")]
struct SamplingSink {
    recorder: Recorder,
    seen: Option<usize>,
    want: usize,
}

#[cfg(target_os = "linux")]
impl Write for SamplingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.recorder.write(buf)?;
        if self.recorder.writes == 1 {
            let deadline = Instant::now() + Duration::from_secs(5);
            self.seen = Some(loop {
                let live = live_pool_threads();
                if live >= self.want || Instant::now() >= deadline {
                    break live;
                }
                std::thread::sleep(Duration::from_millis(1));
            });
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A sink that refuses the second job. There is no cancellation call in this API, so "drop while
/// the queue is full" is a failing writer: the pool must report an error, must not panic, and
/// must not leave bytes that decode as a successful frame. The reference's `testAbruptEnding`
/// asks the opposite question - a teardown must finish the queued jobs - and that normal teardown
/// is the first test, which requires every job in the frame.
#[test]
fn a_sink_failure_is_an_error_and_not_a_frame() {
    let _guard = pool_lock();
    let len = 16 * JOB;
    let src = source(len);
    let expected = src.clone();
    let (result, partial) = within("sink failure", 30, move || {
        let config = job_config(len, true);
        let mut sink = FailingSink {
            bytes: Vec::new(),
            writes: 0,
        };
        let mut reader = io::Cursor::new(&src[..]);
        let result = compress_mt(
            &config,
            &mut reader,
            MtOptions {
                job_size: JOB,
                overlap: OVERLAP,
                workers: 4,
                frame_checksum: true,
                source_size: None,
            },
            &mut sink,
        );
        (result, sink.bytes)
    });
    let error = result.expect_err("a failed write must not be reported as success");
    assert!(!error.is_empty(), "the error must say what failed");
    assert_ne!(
        decode(&partial).ok().as_deref(),
        Some(expected.as_slice()),
        "a cancelled run must not look like a complete frame"
    );
}

struct FailingSink {
    bytes: Vec<u8>,
    writes: usize,
}

impl Write for FailingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.writes >= 1 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the sink refused",
            ));
        }
        self.writes += 1;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
