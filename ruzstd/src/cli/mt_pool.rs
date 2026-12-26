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
//! The source is read as the frame is built, not before it: the coordinator reads job `i + 1`
//! while the workers compress job `i`, and writes each result as soon as it is next in order. The
//! XXH64 checksum is accumulated by the reader over the bytes it already has, so there is no
//! second pass over the input. Memory is bounded by the worker count: a fixed pool of
//! `workers + 2` job buffers is recycled from the writer back to the reader, and a job keeps its
//! buffer until its bytes are written, so at most that many source jobs are alive at once. The
//! buffer is handed to the worker by value and the worker encodes a slice of it directly; the job
//! is never copied into a request.
//!
//! Failures are values, not panics: a thread that cannot be created is reported with the
//! operating system's message, and a panic inside an encoder is caught and turned into an error
//! rather than unwinding through a half-written frame.

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread;

use ruzstd::encoding::{ContentChecksum, FrameCompressor, MatchGeneratorDriver, MtJobConfig};

/// The reference's 64-bit `ZSTDMT_NBWORKERS_MAX`. `-T` above this is not an error - it is clamped,
/// as `ZSTDMT_compressStream_generic` clamps before creating the pool.
const MAX_WORKERS: usize = 256;

/// A job encoder owned by one worker and reused across the jobs it runs.
type JobEncoder = FrameCompressor<&'static [u8], Vec<u8>, MatchGeneratorDriver>;

/// One job's compressed bytes, or the error that stopped it.
type JobBytes = Result<Vec<u8>, String>;

/// A finished job on its way back to the writer: its bytes and the source buffer to recycle.
type CompletedJob = (JobBytes, Vec<u8>);

/// One slice of the source, and where it sits in the frame.
///
/// `buffer` is owned by the job from the moment it is read until its compressed bytes are written:
/// its first `prefix_len` bytes are the previous job's tail and the next `len` are this job's
/// source. Handing the buffer over rather than copying its slices is what keeps the handoff free
/// of a second 8 MiB copy per job.
struct Job {
    index: usize,
    first: bool,
    last: bool,
    prefix_len: usize,
    len: usize,
    /// The whole source's checksum, present only on the last job (and only when the frame carries
    /// one).
    frame_checksum: Option<u32>,
    buffer: Vec<u8>,
}

/// The work the coordinator hands to the workers.
#[derive(Default)]
struct WorkQueue {
    jobs: VecDeque<Job>,
    /// Set when the coordinator stops for any reason, so workers waiting on the condition do not
    /// outlive a failed run and block the scope's join.
    stop: bool,
}

/// Set when the coordinator stops for any reason, so workers waiting on the condition do not
/// outlive a failed run and block the scope's join.
struct StopOnDrop<'a> {
    queue: &'a Mutex<WorkQueue>,
    wake: &'a Condvar,
}

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let mut state = lock(self.queue);
        state.stop = true;
        drop(state);
        self.wake.notify_all();
    }
}

fn lock(queue: &Mutex<WorkQueue>) -> MutexGuard<'_, WorkQueue> {
    // A worker cannot leave this mutex inconsistent - every critical section is a few queue
    // updates - and turning a poisoned mutex into a panic here would be the one panic the pool is
    // not allowed to have.
    queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The shape of one frame that the pool needs beyond the encoder configuration and the source.
///
/// A struct rather than five more parameters: they travel together from the job plan and the
/// command line, and none of them means anything without the other four.
pub struct MtOptions {
    /// `mt_job_plan`'s first number, in source bytes.
    pub job_size: usize,
    /// `mt_job_plan`'s second number: the previous job's tail seeded as history.
    pub overlap: usize,
    /// How many jobs may run at once. Clamped to `[1, 256]` by the pool.
    pub workers: usize,
    /// Whether the frame ends with the XXH64 checksum.
    pub frame_checksum: bool,
    /// The source's size when the caller knows it, which lets a one-job source stay inline.
    pub source_size: Option<u64>,
}

/// Compress `source` as one ZSTDMT frame, `workers` jobs at a time, writing the frame to `out` in
/// job order.
///
/// `job_size` and `overlap` come from [`ruzstd::encoding::FrameCompressor::mt_job_plan`];
/// `frame_checksum` says whether the frame ends with the XXH64 checksum, which this function
/// computes while it reads rather than in a pass of its own. `source_size`, when known, lets a
/// single-worker run of a one-job source take the inline path - the same frame, without a thread
/// or a pool for a file smaller than a job.
///
/// `workers` of one still reads ahead: the reader fills the next job while the worker compresses
/// the current one, which is the reference's own shape and the reason `-T1` is not a sequential
/// read followed by a sequential compression.
///
/// `workers` must be at least one and `job_size` must be non-zero; both are refused with an
/// error rather than clamped or asserted, because a panic in a worker and a loop that never
/// finishes are both worse than a message. A count above [`MAX_WORKERS`], or above the number of
/// jobs a known source has, is clamped - the reference clamps `nbWorkers` the same way. There is
/// no resize: the width is fixed when the pool is created and the pool is not reused, see
/// `docs/mt-pool-tests.md`.
pub fn compress_mt<R: Read + ?Sized>(
    config: &MtJobConfig,
    source: &mut R,
    options: MtOptions,
    out: &mut dyn Write,
) -> Result<(), String> {
    let MtOptions {
        job_size,
        overlap,
        workers,
        frame_checksum,
        source_size,
    } = options;
    if job_size == 0 {
        return Err("the job size must be at least one byte; a job must make progress".to_string());
    }
    if workers == 0 {
        return Err(
            "the worker count must be at least one; zero is not \"auto\" in the pool".to_string(),
        );
    }
    let workers = workers.clamp(1, MAX_WORKERS);
    // A known source cannot use more workers than it has jobs; asking for them would allocate
    // buffers and threads for nothing. An unknown source keeps the requested count.
    let workers = source_size.map_or(workers, |size| {
        workers.min((size as usize).div_ceil(job_size).max(1))
    });

    // One job and one worker needs no pool: read, compress and write it in place, exactly as the
    // job walk would. Small files are the common case for the CLI, and a thread would be pure
    // overhead there. Any larger or unknown source goes through the pipelined path below.
    if workers == 1 && source_size.is_some_and(|size| size <= job_size as u64) {
        return compress_inline(config, source, job_size, overlap, frame_checksum, out);
    }

    // One buffer is being read while the workers hold the rest; two beyond the workers keep the
    // reader one job ahead even when every worker is busy. That is the whole memory bound: the
    // input is never held whole, only this many jobs.
    let capacity = workers + 2;
    let queue = Mutex::new(WorkQueue::default());
    let wake = Condvar::new();
    let (sender, receiver) = mpsc::channel::<(usize, JobBytes, Vec<u8>)>();
    let mut buffers: Vec<Vec<u8>> = (0..capacity)
        .map(|_| vec![0u8; overlap + job_size])
        .collect();
    let mut checksum = frame_checksum.then(ContentChecksum::new);
    let mut tail = vec![0u8; overlap];
    let mut pending = None;
    let mut index = 0usize;
    let mut sent = 0usize;
    let mut expected = 0usize;
    let mut ready: BTreeMap<usize, CompletedJob> = BTreeMap::new();

    thread::scope(|scope| -> Result<(), String> {
        let _stop = StopOnDrop {
            queue: &queue,
            wake: &wake,
        };
        let queue_ref: &Mutex<WorkQueue> = &queue;
        let wake_ref: &Condvar = &wake;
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
                    loop {
                        let job = {
                            let mut state = lock(queue_ref);
                            loop {
                                if state.stop {
                                    return;
                                }
                                if let Some(job) = state.jobs.pop_front() {
                                    break job;
                                }
                                state = wake_ref
                                    .wait(state)
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                            }
                        };
                        let index = job.index;
                        // A matcher assertion inside one job must not take the process down in
                        // the middle of a frame; the panic message still reaches stderr through
                        // the default hook, and the coordinator gets an error to report.
                        let result = catch_unwind(AssertUnwindSafe(|| {
                            encode_job(config, &job, &mut encoder)
                        }))
                        .unwrap_or_else(|_| {
                            Err(format!("compression worker failed on job {index}"))
                        });
                        if sender.send((index, result, job.buffer)).is_err() {
                            return;
                        }
                    }
                });
            if let Err(error) = worker {
                return Err(format!("cannot create a compression thread: {error}"));
            }
        }
        // The workers own the sending ends now. Dropping this one makes a lost worker visible to
        // `recv` as a channel error instead of a wait that never ends.
        drop(sender);

        let mut done = false;
        while !done {
            match buffers.pop() {
                Some(buffer) => {
                    let mut job = read_next_job(
                        source,
                        buffer,
                        index,
                        job_size,
                        overlap,
                        &mut tail,
                        &mut pending,
                    )?;
                    if let Some(checksum) = checksum.as_mut() {
                        checksum.update(&job.buffer[job.prefix_len..job.prefix_len + job.len]);
                    }
                    if job.last {
                        job.frame_checksum = checksum.as_ref().map(ContentChecksum::finish);
                    }
                    done = job.last;
                    index += 1;
                    sent += 1;
                    lock(&queue).jobs.push_back(job);
                    wake.notify_one();
                }
                // Every buffer is alive - read, queued or compressed but not yet written. Waiting
                // for one result is the only way forward, and it is progress: the oldest job's
                // bytes are written and its buffer comes back.
                None => {
                    let result = receiver.recv().map_err(|_| {
                        "a compression worker stopped without finishing its job".to_string()
                    })?;
                    accept(result, out, &mut buffers, &mut ready, &mut expected)?;
                }
            }
            while let Ok(result) = receiver.try_recv() {
                accept(result, out, &mut buffers, &mut ready, &mut expected)?;
            }
        }
        while expected < sent {
            let result = receiver.recv().map_err(|_| {
                "a compression worker stopped without finishing its job".to_string()
            })?;
            accept(result, out, &mut buffers, &mut ready, &mut expected)?;
        }
        Ok(())
    })
}

/// Write every result that is next in frame order, and hold the later ones until their turn.
///
/// The buffer of a written job goes straight back to the reader; that is what keeps the pool
/// bounded by `workers + 2` source buffers whatever the input length.
fn accept(
    result: (usize, JobBytes, Vec<u8>),
    out: &mut dyn Write,
    buffers: &mut Vec<Vec<u8>>,
    ready: &mut BTreeMap<usize, CompletedJob>,
    expected: &mut usize,
) -> Result<(), String> {
    let (index, result, buffer) = result;
    ready.insert(index, (result, buffer));
    while let Some((result, buffer)) = ready.remove(expected) {
        let bytes = result?;
        out.write_all(&bytes)
            .map_err(|error| format!("cannot write the output: {error}"))?;
        *expected += 1;
        buffers.push(buffer);
    }
    Ok(())
}

/// The single-worker walk for a source that is known to fit in one job.
fn compress_inline<R: Read + ?Sized>(
    config: &MtJobConfig,
    source: &mut R,
    job_size: usize,
    overlap: usize,
    frame_checksum: bool,
    out: &mut dyn Write,
) -> Result<(), String> {
    let mut encoder = config.encoder(false);
    let mut checksum = frame_checksum.then(ContentChecksum::new);
    let mut tail = vec![0u8; overlap];
    let mut pending = None;
    let mut buffer = vec![0u8; overlap + job_size];
    let mut index = 0usize;
    loop {
        let mut job = read_next_job(
            source,
            buffer,
            index,
            job_size,
            overlap,
            &mut tail,
            &mut pending,
        )?;
        if let Some(checksum) = checksum.as_mut() {
            checksum.update(&job.buffer[job.prefix_len..job.prefix_len + job.len]);
        }
        let last = job.last;
        if last {
            job.frame_checksum = checksum.as_ref().map(ContentChecksum::finish);
        }
        let bytes = encode_job(config, &job, &mut encoder)?;
        out.write_all(&bytes)
            .map_err(|error| format!("cannot write the output: {error}"))?;
        buffer = job.buffer;
        if last {
            return Ok(());
        }
        index += 1;
    }
}

/// Read job `index` into `buffer`: the previous job's tail first, then this job's source bytes.
///
/// The reader fills the job exactly. When the buffer comes back full, one more byte is read to
/// learn whether a next job exists; it is kept in `pending` and becomes the first byte of that
/// job, so it is neither lost nor counted in this job's checksum. The caller hashes the returned
/// job's bytes, in source order, which is what makes the checksum one pass with the read.
#[allow(clippy::too_many_arguments)]
fn read_next_job<R: Read + ?Sized>(
    source: &mut R,
    mut buffer: Vec<u8>,
    index: usize,
    job_size: usize,
    overlap: usize,
    tail: &mut [u8],
    pending: &mut Option<u8>,
) -> Result<Job, String> {
    let first = index == 0;
    let prefix_len = if first { 0 } else { overlap };
    if prefix_len > 0 {
        buffer[..prefix_len].copy_from_slice(tail);
    }
    let (len, last) = read_into(source, &mut buffer, prefix_len, job_size, pending)?;
    if !last && overlap > 0 {
        tail.copy_from_slice(&buffer[prefix_len + len - overlap..prefix_len + len]);
    }
    Ok(Job {
        index,
        first,
        last,
        prefix_len,
        len,
        frame_checksum: None,
        buffer,
    })
}

/// Fill `buffer[start..start + want]` from `source`, returning how many bytes were read and
/// whether the source ended.
///
/// A short read is not end of file; only a zero-length read is. `pending` carries the lookahead
/// byte that proved the previous full job was not the last one.
fn read_into<R: Read + ?Sized>(
    source: &mut R,
    buffer: &mut [u8],
    start: usize,
    want: usize,
    pending: &mut Option<u8>,
) -> Result<(usize, bool), String> {
    let mut filled = 0usize;
    if let Some(byte) = pending.take() {
        buffer[start] = byte;
        filled = 1;
    }
    while filled < want {
        match source.read(&mut buffer[start + filled..start + want]) {
            Ok(0) => return Ok((filled, true)),
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("cannot read the input: {error}")),
        }
    }
    let mut one = [0u8; 1];
    loop {
        match source.read(&mut one) {
            Ok(0) => return Ok((filled, true)),
            Ok(_) => {
                *pending = Some(one[0]);
                return Ok((filled, false));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("cannot read the input: {error}")),
        }
    }
}

/// Compress job `job` on its own encoder. The prefix is the previous job's tail; the first job
/// carries any dictionary or `--patch-from` history, as the sequential layout does.
fn encode_job(config: &MtJobConfig, job: &Job, reused: &mut JobEncoder) -> Result<Vec<u8>, String> {
    let prefix = if job.first || job.prefix_len == 0 {
        None
    } else {
        Some(&job.buffer[..job.prefix_len])
    };
    let bytes = &job.buffer[job.prefix_len..job.prefix_len + job.len];
    // The frame's first job is the only one that loads the dictionary or `--patch-from` history,
    // and only one worker ever gets it. Building a separate encoder for it keeps the reuse
    // correct for the rest, at the cost of one encoder for the whole frame.
    let mut owned;
    let encoder: &mut JobEncoder = if job.first {
        owned = config.encoder(true);
        &mut owned
    } else {
        reused
    };
    encoder.set_drain(Vec::new());
    encoder
        .try_compress_mt_job(bytes, prefix, job.first, job.last, job.frame_checksum)
        .map_err(|error| error.to_string())?;
    encoder
        .take_drain()
        .ok_or_else(|| "a job encoder lost its drain".to_string())
}

#[cfg(test)]
mod tests;
