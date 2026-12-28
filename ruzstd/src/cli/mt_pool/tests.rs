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
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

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
    let one_src = src.clone();
    let bytes = within("one worker", 30, move || {
        let config = job_config(len, false);
        let mut one = Recorder::default();
        compress(
            &one_src,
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
        one.bytes
    });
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
        bytes,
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

/// Wait until no pool thread is listed in `/proc/self/task`.
///
/// `thread::scope` joins every worker before `compress_mt` returns, but a joined thread can stay
/// in the pid table for a moment after the join wakes: the kernel clears the futex word a joiner
/// waits on before it removes the task. Sampling straight after a run therefore counted one
/// thread of the previous, already joined pool as a fifth live worker under CI load. Waiting for
/// the slate to clear makes the sample below count the pool it is about to start.
#[cfg(target_os = "linux")]
fn wait_for_no_pool_threads() {
    let deadline = Instant::now() + Duration::from_secs(5);
    while live_pool_threads() != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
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
        wait_for_no_pool_threads();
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

/// One scripted outcome for [`ScriptedReader`]: bytes delivered by a single `read`, or an error.
enum ScriptedStep {
    Data(Vec<u8>),
    Error(io::ErrorKind),
}

/// A reader whose calls follow a fixed script, so the two read loops can be driven through
/// partial fills, lookahead, EOF and the two error kinds without sleeping or relying on a
/// particular `Read` implementation.
struct ScriptedReader {
    steps: VecDeque<ScriptedStep>,
}

impl ScriptedReader {
    fn new(steps: Vec<ScriptedStep>) -> Self {
        Self {
            steps: steps.into(),
        }
    }
}

impl Read for ScriptedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.steps.pop_front() {
            Some(ScriptedStep::Data(data)) => {
                assert!(
                    data.len() <= buf.len(),
                    "scripted read of {} bytes does not fit a {}-byte buffer",
                    data.len(),
                    buf.len()
                );
                buf[..data.len()].copy_from_slice(&data);
                Ok(data.len())
            }
            Some(ScriptedStep::Error(kind)) => Err(io::Error::new(kind, "scripted read failure")),
            None => Ok(0),
        }
    }
}

/// The frame built by the job walk with the checksum computed by the reader. The existing
/// [`expected_frame`] leaves the checksum out; this version pins the last job's checksum too.
fn expected_mt_frame(
    config: &MtJobConfig,
    source: &[u8],
    job_size: usize,
    overlap: usize,
    frame_checksum: bool,
) -> Vec<u8> {
    let mut frame = Vec::new();
    let mut checksum = frame_checksum.then(ContentChecksum::new);
    let mut start = 0usize;
    let mut first = true;
    loop {
        let end = (start + job_size).min(source.len());
        let last = end == source.len();
        let prefix = if first {
            None
        } else {
            Some(&source[start - overlap..start])
        };
        if let Some(checksum) = checksum.as_mut() {
            checksum.update(&source[start..end]);
        }
        let frame_checksum = if last {
            checksum.as_ref().map(ContentChecksum::finish)
        } else {
            None
        };
        let mut encoder = config.encoder(first);
        encoder.set_drain(Vec::new());
        encoder
            .try_compress_mt_job(&source[start..end], prefix, first, last, frame_checksum)
            .expect("a job of the reference frame must encode");
        frame.extend_from_slice(
            &encoder
                .take_drain()
                .expect("the job encoder must keep its drain"),
        );
        if last {
            break;
        }
        start = end;
        first = false;
    }
    frame
}

/// `read_into` writes only inside `start..start + want`, stops at EOF without treating a short
/// read as EOF, and carries the one-byte lookahead in `pending` instead of returning it as job
/// data.
#[test]
fn read_into_fills_exact_slices_and_carries_the_lookahead_byte() {
    // A short input ends with how many bytes were actually read.
    let mut source = ScriptedReader::new(vec![ScriptedStep::Data(vec![1, 2])]);
    let mut buffer = vec![0xEE; 8];
    let mut pending = None;
    let (filled, last) = read_into(&mut source, &mut buffer, 2, 4, &mut pending).unwrap();
    assert_eq!((filled, last, pending), (2, true, None));
    assert_eq!(buffer, vec![0xEE, 0xEE, 1, 2, 0xEE, 0xEE, 0xEE, 0xEE]);

    // A full job arrives in partial reads, followed by one lookahead byte.
    let mut source = ScriptedReader::new(vec![
        ScriptedStep::Data(vec![1, 2]),
        ScriptedStep::Data(vec![3, 4]),
        ScriptedStep::Data(vec![9]),
    ]);
    let mut buffer = vec![0xEE; 6];
    let mut pending = None;
    let (filled, last) = read_into(&mut source, &mut buffer, 1, 4, &mut pending).unwrap();
    assert_eq!((filled, last, pending), (4, false, Some(9)));
    assert_eq!(buffer, vec![0xEE, 1, 2, 3, 4, 0xEE]);

    // A carried lookahead byte is the first byte of the next job and is not read again.
    let mut source = ScriptedReader::new(vec![
        ScriptedStep::Data(vec![1, 2]),
        ScriptedStep::Data(vec![7]),
    ]);
    let mut buffer = vec![0xEE; 8];
    let mut pending = Some(0xA5);
    let (filled, last) = read_into(&mut source, &mut buffer, 0, 3, &mut pending).unwrap();
    assert_eq!((filled, last, pending), (3, false, Some(7)));
    assert_eq!(&buffer[..3], &[0xA5, 1, 2]);

    // The pending byte alone can complete a one-byte job at EOF.
    let mut source = ScriptedReader::new(Vec::new());
    let mut buffer = vec![0xEE; 4];
    let mut pending = Some(0x5A);
    let (filled, last) = read_into(&mut source, &mut buffer, 0, 1, &mut pending).unwrap();
    assert_eq!((filled, last, pending), (1, true, None));
    assert_eq!(buffer[0], 0x5A);
}

/// `Interrupted` is retried in both loops; any other read error is returned as an error. The
/// scripts end, so a mutant that swallows an error finishes quickly and fails on the result
/// instead of spinning forever.
#[test]
fn read_into_retries_interrupts_and_reports_other_errors() {
    // Interrupted while filling the job.
    let mut source = ScriptedReader::new(vec![
        ScriptedStep::Error(io::ErrorKind::Interrupted),
        ScriptedStep::Data(vec![1, 2, 3]),
    ]);
    let mut buffer = vec![0xEE; 4];
    let mut pending = None;
    let (filled, last) = read_into(&mut source, &mut buffer, 0, 3, &mut pending).unwrap();
    assert_eq!((filled, last, pending), (3, true, None));
    assert_eq!(&buffer[..3], &[1, 2, 3]);

    // A non-Interrupted error while filling the job.
    let mut source = ScriptedReader::new(vec![
        ScriptedStep::Error(io::ErrorKind::Other),
        ScriptedStep::Data(vec![1, 2, 3]),
    ]);
    let mut buffer = vec![0xEE; 4];
    let mut pending = None;
    let error = read_into(&mut source, &mut buffer, 0, 3, &mut pending)
        .expect_err("a read error while filling must be returned");
    assert!(
        error.contains("cannot read the input"),
        "the error must name the input: {}",
        error
    );

    // Interrupted while probing for the lookahead byte.
    let mut source = ScriptedReader::new(vec![
        ScriptedStep::Data(vec![1, 2]),
        ScriptedStep::Error(io::ErrorKind::Interrupted),
        ScriptedStep::Data(vec![9]),
    ]);
    let mut buffer = vec![0xEE; 4];
    let mut pending = None;
    let (filled, last) = read_into(&mut source, &mut buffer, 0, 2, &mut pending).unwrap();
    assert_eq!((filled, last, pending), (2, false, Some(9)));
    assert_eq!(&buffer[..2], &[1, 2]);

    // A non-Interrupted error while probing for the lookahead byte.
    let mut source = ScriptedReader::new(vec![
        ScriptedStep::Data(vec![1, 2]),
        ScriptedStep::Error(io::ErrorKind::Other),
        ScriptedStep::Data(vec![9]),
    ]);
    let mut buffer = vec![0xEE; 4];
    let mut pending = None;
    let error = read_into(&mut source, &mut buffer, 0, 2, &mut pending)
        .expect_err("a read error during lookahead must be returned");
    assert!(
        error.contains("cannot read the input"),
        "the error must name the input: {}",
        error
    );
}

/// `read_next_job` copies the previous tail as the later job's prefix, records the new tail only
/// for a non-last job, and leaves the tail alone when the last job is shorter than the overlap.
#[test]
fn read_next_job_copies_prefix_and_updates_tail_exactly() {
    let job_size = 8usize;
    let overlap = 4usize;
    let data: Vec<u8> = (0..24u8).collect();

    // First job: no prefix, full job plus lookahead, tail taken from its last overlap bytes.
    let mut tail = vec![0xA1, 0xA2, 0xA3, 0xA4];
    let mut source = ScriptedReader::new(vec![
        ScriptedStep::Data(data[..job_size].to_vec()),
        ScriptedStep::Data(vec![data[job_size]]),
    ]);
    let mut pending = None;
    let job = read_next_job(
        &mut source,
        vec![0xCC; overlap + job_size],
        0,
        job_size,
        overlap,
        &mut tail,
        &mut pending,
    )
    .unwrap();
    assert_eq!(job.index, 0);
    assert!(job.first);
    assert!(!job.last);
    assert_eq!(job.prefix_len, 0);
    assert_eq!(job.len, job_size);
    assert_eq!(&job.buffer[..job_size], &data[..job_size]);
    assert_eq!(&job.buffer[job_size..], &[0xCC; 4]);
    assert_eq!(tail, data[4..8]);
    assert_eq!(pending, Some(data[job_size]));

    // Later, non-last job: the tail is copied into the prefix before the source is read, and the
    // tail moves to the last overlap bytes of this job's source.
    let old_tail = vec![0xA1, 0xA2, 0xA3, 0xA4];
    let mut tail = old_tail.clone();
    let mut source = ScriptedReader::new(vec![
        ScriptedStep::Data(data[2..2 + job_size].to_vec()),
        ScriptedStep::Data(vec![data[2 + job_size]]),
    ]);
    let mut pending = None;
    let job = read_next_job(
        &mut source,
        vec![0xCC; overlap + job_size],
        1,
        job_size,
        overlap,
        &mut tail,
        &mut pending,
    )
    .unwrap();
    assert_eq!(job.index, 1);
    assert!(!job.first);
    assert!(!job.last);
    assert_eq!(job.prefix_len, overlap);
    assert_eq!(job.len, job_size);
    assert_eq!(&job.buffer[..overlap], &old_tail[..]);
    assert_eq!(
        &job.buffer[overlap..overlap + job_size],
        &data[2..2 + job_size]
    );
    assert_eq!(tail, data[6..10]);
    assert_eq!(pending, Some(data[2 + job_size]));

    // A short last job shorter than the overlap must leave the tail untouched: there is no next
    // job to seed it for.
    let old_tail = vec![0x91, 0x92, 0x93, 0x94];
    let mut tail = old_tail.clone();
    let short = vec![0xE1, 0xE2];
    let mut source = ScriptedReader::new(vec![ScriptedStep::Data(short.clone())]);
    let mut pending = None;
    let job = read_next_job(
        &mut source,
        vec![0xCC; overlap + job_size],
        1,
        job_size,
        overlap,
        &mut tail,
        &mut pending,
    )
    .unwrap();
    assert!(!job.first);
    assert!(job.last);
    assert_eq!(job.prefix_len, overlap);
    assert_eq!(job.len, 2);
    assert_eq!(&job.buffer[..overlap], &old_tail[..]);
    assert_eq!(&job.buffer[overlap..overlap + 2], &short[..]);
    assert_eq!(tail, old_tail);
    assert_eq!(pending, None);
}

/// Dropping the guard wakes a stopped pool: the flag the workers check must be set even when the
/// drop runs during a failed coordinator path.
#[test]
fn stop_on_drop_sets_the_stop_flag() {
    let queue = Mutex::new(WorkQueue::default());
    let wake = Condvar::new();
    {
        let _stop = StopOnDrop {
            queue: &queue,
            wake: &wake,
        };
        assert!(!lock(&queue).stop);
    }
    assert!(
        lock(&queue).stop,
        "dropping StopOnDrop must set the stop flag for waiting workers"
    );
}

/// `accept` writes only the contiguous prefix of completed jobs, keeps later ones until their
/// turn, recycles each written buffer, and propagates a job error without advancing the frame.
#[test]
fn accept_writes_in_frame_order_recycles_buffers_and_propagates_errors() {
    let mut out = Recorder::default();
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    let mut ready: BTreeMap<usize, CompletedJob> = BTreeMap::new();
    let mut expected = 0usize;

    accept(
        (1, Ok(vec![b'b', b'B']), vec![11]),
        &mut out,
        &mut buffers,
        &mut ready,
        &mut expected,
    )
    .unwrap();
    assert!(out.bytes.is_empty());
    assert_eq!(expected, 0);
    assert!(buffers.is_empty());
    assert_eq!(ready.len(), 1);

    accept(
        (0, Ok(vec![b'a', b'A']), vec![10]),
        &mut out,
        &mut buffers,
        &mut ready,
        &mut expected,
    )
    .unwrap();
    assert_eq!(out.bytes, b"aAbB");
    assert_eq!(expected, 2);
    assert!(ready.is_empty());
    assert_eq!(buffers, vec![vec![10], vec![11]]);

    let error = accept(
        (2, Err("boom".to_string()), vec![12]),
        &mut out,
        &mut buffers,
        &mut ready,
        &mut expected,
    )
    .expect_err("a job error must be returned");
    assert_eq!(error, "boom");
    assert_eq!(out.bytes, b"aAbB");
    assert_eq!(expected, 2);
    assert_eq!(buffers, vec![vec![10], vec![11]]);
    assert!(ready.is_empty());
}

/// `encode_job` chooses the prefix from the job's position, not from whatever bytes happen to
/// sit in front of the slice: a later job gets the previous tail, while a first job or a
/// zero-length prefix gets none. The data starts with the prefix so the two choices produce
/// visibly different bytes.
#[test]
fn encode_job_prefix_selection_is_golden() {
    let prefix = source(512);
    let mut data = prefix.clone();
    data.extend_from_slice(&source(2048));
    let config = job_config(prefix.len() + data.len(), false);

    let reference = |bytes: &[u8], prefix: Option<&[u8]>, first: bool, last: bool| -> Vec<u8> {
        let mut encoder = config.encoder(first);
        encoder.set_drain(Vec::new());
        encoder
            .try_compress_mt_job(bytes, prefix, first, last, None)
            .expect("the reference job must encode");
        encoder
            .take_drain()
            .expect("the reference encoder must keep its drain")
    };
    let with_prefix = reference(&data, Some(&prefix), false, true);
    let without_prefix = reference(&data, None, false, true);
    assert_ne!(
        with_prefix, without_prefix,
        "the prefix must be observable in the encoded bytes"
    );

    let mut buffer = prefix.clone();
    buffer.extend_from_slice(&data);
    let later = Job {
        index: 1,
        first: false,
        last: true,
        prefix_len: prefix.len(),
        len: data.len(),
        frame_checksum: None,
        buffer,
    };
    let mut reused = config.encoder(false);
    let actual = encode_job(&config, &later, &mut reused).unwrap();
    assert_eq!(
        actual, with_prefix,
        "a later job must use the previous tail"
    );

    let zero_prefix = Job {
        index: 1,
        first: false,
        last: true,
        prefix_len: 0,
        len: data.len(),
        frame_checksum: None,
        buffer: data.clone(),
    };
    let mut reused = config.encoder(false);
    let actual = encode_job(&config, &zero_prefix, &mut reused).unwrap();
    assert_eq!(
        actual, without_prefix,
        "a zero-length prefix must mean no prefix"
    );

    let mut buffer = prefix.clone();
    buffer.extend_from_slice(&data);
    let inconsistent_first = Job {
        index: 0,
        first: true,
        last: true,
        prefix_len: prefix.len(),
        len: data.len(),
        frame_checksum: None,
        buffer,
    };
    let mut reused = config.encoder(true);
    let actual = encode_job(&config, &inconsistent_first, &mut reused).unwrap();
    let expected_first = reference(&data, None, true, true);
    assert_eq!(
        actual, expected_first,
        "the first job must ignore a prefix even when the buffer has bytes in front"
    );
}

/// `compress_inline` uses the same job walk for one or many jobs; this calls it directly with a
/// multi-job source so its loop counter and checksum slice run on every job.
#[test]
fn compress_inline_walks_every_job_with_checksum_and_matches_the_frame() {
    let job_size = 64usize;
    let overlap = 8usize;
    for (len, frame_checksum) in [
        (job_size - 1, false),
        (job_size, false),
        (3 * job_size + 17, false),
        (job_size, true),
        (3 * job_size + 17, true),
    ] {
        let src = source(len);
        let config = job_config(len, frame_checksum);
        let expected = expected_mt_frame(&config, &src, job_size, overlap, frame_checksum);
        let mut out = Recorder::default();
        let mut reader = io::Cursor::new(src.as_slice());
        compress_inline(
            &config,
            &mut reader,
            job_size,
            overlap,
            frame_checksum,
            &mut out,
        )
        .unwrap_or_else(|error| panic!("len={} checksum={}: {}", len, frame_checksum, error));
        assert_eq!(
            out.bytes, expected,
            "len={} checksum={}: the inline frame is not the job walk",
            len, frame_checksum
        );
        assert_eq!(
            decode(&out.bytes).expect("the inline frame must decode"),
            src,
            "len={} checksum={}: the inline frame lost source bytes",
            len,
            frame_checksum
        );
    }
}

/// A known source no larger than one job with one worker takes the inline path: no worker thread
/// is created, and the bytes are the same job walk. The thread sample is taken on the first
/// write, while a pipelined run still has its worker alive.
#[cfg(target_os = "linux")]
#[test]
fn a_known_single_job_source_stays_inline_without_worker_threads() {
    let _guard = pool_lock();
    wait_for_no_pool_threads();
    for len in [JOB - 1, JOB] {
        for frame_checksum in [false, true] {
            let src = source(len);
            let expected = expected_mt_frame(
                &job_config(len, frame_checksum),
                &src,
                JOB,
                OVERLAP,
                frame_checksum,
            );
            let source = src.clone();
            let (seen, bytes, result) = within("inline path", 10, move || {
                let config = job_config(len, frame_checksum);
                let mut sink = SamplingSink {
                    recorder: Recorder::default(),
                    seen: None,
                    want: 0,
                };
                let mut reader = io::Cursor::new(&source[..]);
                let result = compress_mt(
                    &config,
                    &mut reader,
                    MtOptions {
                        job_size: JOB,
                        overlap: OVERLAP,
                        workers: 1,
                        frame_checksum,
                        source_size: Some(len as u64),
                    },
                    &mut sink,
                );
                (sink.seen, sink.recorder.bytes, result)
            });
            result.unwrap_or_else(|error| {
                panic!("len={} checksum={}: {}", len, frame_checksum, error)
            });
            assert_eq!(
                seen,
                Some(0),
                "len={} checksum={}: a known single-job source must stay inline",
                len,
                frame_checksum
            );
            assert_eq!(
                bytes, expected,
                "len={} checksum={}: the inline frame differs from the job walk",
                len, frame_checksum
            );
            assert_eq!(
                decode(&bytes).expect("the inline frame must decode"),
                src,
                "len={} checksum={}: the inline frame lost source bytes",
                len,
                frame_checksum
            );
        }
    }
}

const PROBE_VAR: &str = "RUZSTD_MT_POOL_PROBE";

/// Run the ignored probe child with a deadline and kill it if a mutation strands the pool. A
/// hanging coordinator then becomes a fast failed assertion in the parent instead of a stuck
/// test process.
fn probe(scenario: &str) -> (String, String) {
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .arg("mt_pool_probe_child")
        .arg("--ignored")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env(PROBE_VAR, scenario)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let err_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_reader.join();
            let _ = err_reader.join();
            panic!("mt_pool probe {:?} did not finish within 5s", scenario);
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let stdout = String::from_utf8(out_reader.join().unwrap()).unwrap();
    let stderr = String::from_utf8(err_reader.join().unwrap()).unwrap();
    assert!(
        status.success(),
        "probe {:?} failed\nstdout:\n{}\nstderr:\n{}",
        scenario,
        stdout,
        stderr
    );
    (stdout, stderr)
}

/// The pipelined path with more than one worker completes and writes the exact frame. This runs
/// in a child process so a mutation that leaves the coordinator waiting for a result fails in
/// five seconds instead of hanging the test binary.
#[test]
fn the_pipeline_completes_and_writes_the_expected_frame() {
    let _guard = pool_lock();
    let (stdout, stderr) = probe("pipeline");
    assert!(
        stdout.contains("pipeline ok"),
        "the probe did not report success: stdout={:?} stderr={:?}",
        stdout,
        stderr
    );
}

#[test]
#[ignore]
fn mt_pool_probe_child() {
    let scenario = match std::env::var(PROBE_VAR) {
        Ok(value) => value,
        Err(_) => return,
    };
    println!("@@BEGIN@@");
    match scenario.as_str() {
        "pipeline" => {
            let len = 3 * JOB + 17;
            let src = source(len);
            let config = job_config(len, true);
            let expected = expected_mt_frame(&config, &src, JOB, OVERLAP, true);
            let mut out = Recorder::default();
            let mut reader = io::Cursor::new(&src[..]);
            let result = compress_mt(
                &config,
                &mut reader,
                MtOptions {
                    job_size: JOB,
                    overlap: OVERLAP,
                    workers: 2,
                    frame_checksum: true,
                    source_size: None,
                },
                &mut out,
            );
            assert!(result.is_ok(), "compress_mt failed: {:?}", result);
            assert_eq!(
                out.bytes, expected,
                "the pipeline frame is not the job walk"
            );
            assert_eq!(
                decode(&out.bytes).expect("the pipeline frame must decode"),
                src,
                "the pipeline frame lost source bytes"
            );
            println!("pipeline ok");
        }
        other => panic!("unknown mt_pool probe scenario {:?}", other),
    }
    println!("@@END@@");
}
