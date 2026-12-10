//! The ZSTDMT worker pool: real threads running the job layout the encoder already defined.
//!
//! The frame is a deterministic function of the input and the parameters; the worker count only
//! decides how long it takes. That property is what this module relies on, and it is why the
//! output is written **in job order**, never in completion order. A job writes no frame header
//! unless it is the first and no last block or checksum unless it is the last, so the bytes of
//! job `i` are the same wherever and whenever they are produced - and the concatenation is the
//! frame. Writing by completion would put a later job's bytes before an earlier one's and break
//! the parity with the reference while still passing a single-threaded test.
//!
//! Memory is bounded by the worker count rather than the input: a worker may start job `i` only
//! when fewer than `2 * workers` jobs are still unwritten, so at most that many compressed jobs
//! are alive at once (the reference's job queue has the same shape). The source itself is one
//! buffer the caller already owns.
//!
//! Failures are values, not panics: a thread that cannot be created is reported with the
//! operating system's message, and a panic inside an encoder is caught and turned into an error
//! rather than unwinding through a half-written frame.

use std::collections::BTreeMap;
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread;

use ruzstd::encoding::{FrameCompressor, MatchGeneratorDriver, MtJobConfig};

/// The reference's 64-bit `ZSTDMT_NBWORKERS_MAX`. `-T` above this is not an error - it is clamped,
/// as `ZSTDMT_compressStream_generic` clamps before creating the pool.
const MAX_WORKERS: usize = 256;

/// A job encoder owned by one worker and reused across the jobs it runs.
type JobEncoder = FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver>;

/// One slice of the source, and where it sits in the frame.
struct Job {
    offset: usize,
    len: usize,
    last: bool,
}

/// What the workers coordinate through: the next job to hand out, the next job the writer still
/// needs, and whether to stop early.
#[derive(Default)]
struct Shared {
    next_start: usize,
    next_write: usize,
    stop: bool,
}

/// Set when the coordinator stops for any reason, so workers waiting on the condition do not
/// outlive a failed run and block the scope's join.
struct StopOnDrop<'a> {
    shared: &'a Mutex<Shared>,
    wake: &'a Condvar,
}

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let mut state = lock(self.shared);
        state.stop = true;
        drop(state);
        self.wake.notify_all();
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    // A worker cannot leave this mutex inconsistent - every critical section is a few integer
    // updates - and turning a poisoned mutex into a panic here would be the one panic the pool is
    // not allowed to have.
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Compress `input` as one ZSTDMT frame, `workers` jobs at a time, writing the frame to `out` in
/// job order.
///
/// `job_size` and `overlap` come from [`ruzstd::encoding::FrameCompressor::mt_job_plan`];
/// `frame_checksum` is the whole source's content checksum, needed only by the last job. A
/// `workers` of one runs the jobs inline, without a thread: that is the reference's default
/// (`init_nbWorkers = 1`) and needs no pool to be correct.
pub fn compress_mt(
    config: &MtJobConfig,
    input: &[u8],
    job_size: usize,
    overlap: usize,
    workers: usize,
    frame_checksum: Option<u32>,
    out: &mut dyn Write,
) -> Result<(), String> {
    debug_assert!(job_size > 0, "a job must make progress");
    let jobs = split(input.len(), job_size);
    let workers = workers.clamp(1, MAX_WORKERS).min(jobs.len());

    if workers <= 1 {
        let mut encoder = config.encoder(false);
        for index in 0..jobs.len() {
            let bytes = encode_job(
                config,
                input,
                &jobs,
                index,
                overlap,
                frame_checksum,
                &mut encoder,
            )?;
            out.write_all(&bytes)
                .map_err(|error| format!("cannot write the output: {error}"))?;
        }
        return Ok(());
    }

    let shared = Mutex::new(Shared::default());
    let wake = Condvar::new();
    let (sender, receiver) = mpsc::channel::<(usize, Result<Vec<u8>, String>)>();
    let limit = workers * 2;

    thread::scope(|scope| -> Result<(), String> {
        let _stop = StopOnDrop {
            shared: &shared,
            wake: &wake,
        };
        // References rather than the values: `move` captures each by value, and a `&Mutex` is
        // `Copy`, so the coordinator below keeps its own handle to the same objects.
        let shared_ref: &Mutex<Shared> = &shared;
        let wake_ref: &Condvar = &wake;
        let jobs_ref: &[Job] = &jobs;
        for number in 0..workers {
            let sender = sender.clone();
            let worker = thread::Builder::new()
                .name(format!("zstd-job-{number}"))
                .spawn_scoped(scope, move || {
                    // One encoder per worker, reused: the matcher's window buffers, the literals
                    // and sequence vectors and the frame output buffer are the expensive part of
                    // starting a job, and `begin_job` already resets everything that belongs to
                    // the previous one. A fresh encoder per job costs about as much as the
                    // compression on a small job.
                    let mut encoder = config.encoder(false);
                    // The coordinator only stops a worker between jobs, so every job that started
                    // is finished (or caught) before the worker looks at `stop` again.
                    loop {
                        let index = {
                            let mut state = lock(shared_ref);
                            loop {
                                if state.stop || state.next_start >= jobs_ref.len() {
                                    return;
                                }
                                // Jobs started ahead of the writer, but never more than one
                                // worker's worth: a slow job N does not let the whole input pile
                                // up as compressed frames.
                                if state.next_start < state.next_write + limit {
                                    break;
                                }
                                state = wake_ref
                                    .wait(state)
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                            }
                            let index = state.next_start;
                            state.next_start += 1;
                            index
                        };
                        // A matcher assertion inside one job must not take the process down in
                        // the middle of a frame; the panic message still reaches stderr through
                        // the default hook, and the coordinator gets an error to report.
                        let result = catch_unwind(AssertUnwindSafe(|| {
                            encode_job(
                                config,
                                input,
                                jobs_ref,
                                index,
                                overlap,
                                frame_checksum,
                                &mut encoder,
                            )
                        }))
                        .unwrap_or_else(|_| {
                            Err(format!("compression worker failed on job {index}"))
                        });
                        if sender.send((index, result)).is_err() {
                            return;
                        }
                    }
                });
            if let Err(error) = worker {
                return Err(format!("cannot create a compression thread: {error}"));
            }
        }
        // The workers own the sending ends now. Dropping this one makes a lost worker visible to
        // `recv` as an error instead of a wait that never ends when every sender is gone.
        drop(sender);

        let mut pending: BTreeMap<usize, Result<Vec<u8>, String>> = BTreeMap::new();
        let mut expected = 0usize;
        while expected < jobs.len() {
            let (index, result) = receiver.recv().map_err(|_| {
                "a compression worker stopped without finishing its job".to_string()
            })?;
            pending.insert(index, result);
            while let Some(result) = pending.remove(&expected) {
                let bytes = result?;
                out.write_all(&bytes)
                    .map_err(|error| format!("cannot write the output: {error}"))?;
                expected += 1;
                {
                    let mut state = lock(&shared);
                    state.next_write = expected;
                }
                wake.notify_all();
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// Cut the source into jobs exactly as the sequential layout does: `job_size` bytes each, and a
/// final empty job when the source ends on a boundary, so the last job can still carry the last
/// block and the checksum.
fn split(total: usize, job_size: usize) -> Vec<Job> {
    let mut jobs = Vec::new();
    let mut offset = 0usize;
    loop {
        let len = (total - offset).min(job_size);
        let last = offset + len == total;
        jobs.push(Job { offset, len, last });
        if last {
            return jobs;
        }
        offset += len;
    }
}

/// Compress job `index` on its own encoder. The prefix is the previous job's tail; the first job
/// carries any dictionary or `--patch-from` history, as the sequential layout does.
fn encode_job(
    config: &MtJobConfig,
    input: &[u8],
    jobs: &[Job],
    index: usize,
    overlap: usize,
    frame_checksum: Option<u32>,
    reused: &mut JobEncoder,
) -> Result<Vec<u8>, String> {
    let job = &jobs[index];
    let first = index == 0;
    let prefix = if first || overlap == 0 {
        None
    } else {
        Some(&input[job.offset - overlap..job.offset])
    };
    let bytes = &input[job.offset..job.offset + job.len];
    // The frame's first job is the only one that loads the dictionary or `--patch-from` history,
    // and only one worker ever gets it. Building a separate encoder for it keeps the reuse
    // correct for the rest, at the cost of one encoder for the whole frame.
    let mut owned;
    let encoder: &mut JobEncoder = if first {
        owned = config.encoder(true);
        &mut owned
    } else {
        reused
    };
    encoder.set_drain(Vec::new());
    encoder
        .try_compress_mt_job(bytes, prefix, first, job.last, frame_checksum)
        .map_err(|error| error.to_string())?;
    encoder
        .take_drain()
        .ok_or_else(|| "a job encoder lost its drain".to_string())
}
