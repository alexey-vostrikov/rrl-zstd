# The pool tests: `poolTests.c` properties over `compress_mt`

The reference's `tests/poolTests.c` (271 lines) tests `POOL_create`/`POOL_add`/`POOL_free`/
`POOL_resize` directly. This port has no such surface: `ruzstd/src/cli/mt_pool.rs` is a job
pipeline created inside one `compress_mt` call, with `MtOptions.workers` as its width. A literal
port is impossible, so this file states which property of each reference test survives, where it
lives in the port, and where there is nothing to port.

The tests are the `#[cfg(test)] mod tests` inside `mt_pool.rs` (`ruzstd/src/cli/mt_pool/tests.rs`),
because `compress_mt` is part of the CLI binary and is not visible from an integration test. They
run under the ordinary `cargo test --features cli,...` in `scripts/tests.sh`.

## Correspondence

| `poolTests.c` | What it proves there | Where it is in this port | Test | Verdict |
|---|---|---|---|---|
| `testOrder(threads, queueSize)`, 16 jobs, threads 1..4, queueSize 0..2 | all 16 jobs ran (`data.i == 16`) and job *i* wrote slot *i*: submission order is output order | Output must be the jobs in **job order**, whatever the worker count: job *i* is a deterministic slice, and the frame is the concatenation in index order (`docs/mt-layout.md`). The pool writes a later job only after every earlier one. | `all_jobs_run_and_are_written_in_job_order`: workers 1, 2, 4 over 17 jobs; the bytes must equal a frame assembled job by job in the test, and must decode back to the source | ported; `queueSize` has **no analogue** (the capacity is `workers + 2`) |
| `testWait(threads, queueSize)` | a full queue does not deadlock: 16 jobs of 1 ms, then `POOL_free` returns | More jobs than `workers + 2` buffers, a reader that yields seven bytes per call and a writer that yields on every job: the coordinator must keep making progress through the "no free buffer, wait for a result" branch | `a_full_pipeline_does_not_deadlock`, workers 1, 2, 4, own 30 s `recv_timeout` | ported without sleeps; the pressure is the small job size and the narrow reads |
| `testThreadReduction` | peak concurrency is 4 with `POOL_create(4, 2)`, then 2 after `POOL_resize(ctx, 2)` | The width is fixed per call, but it is observable from outside: each worker is a thread named `zstd-job-N`, and all of them exist before the first job is written | `the_pool_has_exactly_the_requested_workers` (Linux, `/proc/self/task/*/comm`), workers 1, 2, 4 | first half ported as "the pool creates exactly `MtOptions.workers` threads"; second half is the `resize` refusal below |
| `testAbruptEnding` | 3 threads, queue of 16, everything enqueued, then `POOL_resize(..., 1)` and `POOL_free`: all 16 jobs finish before control returns | `compress_mt` returns `Ok` only after every job it read has been written; there is no early-free call to race against. The cancellation path is a value: a failing sink/reader makes it return `Err`, never a complete-looking frame | normal teardown: `all_jobs_run_and_are_written_in_job_order` (all 17 jobs are in the frame); cancellation: `a_sink_failure_is_an_error_and_not_a_frame` | normal half **stronger** by construction; the resize-then-free half has **no analogue** |
| `POOL_create(0, 1)` returns NULL | zero workers is refused, not accepted | `workers == 0` (and `job_size == 0`) is an `Err`; a huge count is clamped to 256, as the reference clamps `ZSTDMT_NBWORKERS_MAX` | `zero_workers_is_refused_without_panicking_or_hanging`, `zero_job_size_is_refused_without_panicking_or_hanging`, `an_absurd_worker_count_is_clamped_not_a_panic` | ported as an error value; each runs under a 10-30 s timeout so a hang is red |

## Rows with no analogue

* **`POOL_create` / `POOL_free`.** There is no pool object to create and free. `compress_mt` opens a
  `thread::scope` for the duration of one frame and joins it before returning; a caller cannot
  obtain, retain or reuse the pool.
* **`POOL_add`.** Jobs are not caller-supplied closures. The coordinator derives them from the
  source stream with `job_size` and `overlap`; the unit of work is a source slice, not a function
  pointer.
* **`queueSize`.** Not configurable. The buffer pool is exactly `workers + 2` jobs so that the
  reader can stay one job ahead of the workers while a written job's buffer is recycled. A
  `queueSize` argument would only change that constant without changing the frame.
* **A process-global, cross-context pool.** The reference's pool is shared by `ZSTD_CCtx`es that may
  ask for different `nbWorkers`; that is why it needs `resize`. This pool is per-frame and its width
  is read once from `MtOptions`.
* **Caller-visible job results.** The reference caller sees the jobs' side effects in its own
  memory. Here the only result is the frame; the per-job bytes are internal. The order test
  therefore rebuilds the expected frame job by job and compares bytes, rather than inspecting a
  result array.

## `POOL_resize`: refused, on purpose

`POOL_resize` is **not implemented**. The reference needs it because `POOL_ctx` outlives a
compression context and several contexts share it; changing `nbWorkers` between runs must not
destroy the pool. Here the pool is created inside `compress_mt` for exactly one frame, its
`workers` come from that call's `MtOptions`, and the threads are joined before it returns. There is
no caller that could resize anything: a resize call would have to be made from outside the only
function that owns the pool.

Adding it would mean moving pool ownership out of `compress_mt`, adding a cross-call lifetime and
a worker-count control path, and exposing a mutable pool object - for a knob that does not change
the frame, only its speed. That is a worse API for the port. If a future task introduces a
long-lived pool for other reasons, the resize half of `testThreadReduction` becomes relevant and
should be ported then; until then the width property is covered by
`the_pool_has_exactly_the_requested_workers`, and the refusal is recorded here rather than silently
omitted.

## Sensitivity: the tests fail when the property breaks

Proven against the real code, not argued. Both mutations were applied to `accept`, the function
that decides what reaches the sink, then reverted.

1. **Write completion order instead of frame order** - `ready.remove(expected)` replaced with
   `ready.pop_last()`, still writing and recycling each result:

   ```
   test mt_pool::tests::all_jobs_run_and_are_written_in_job_order ... FAILED
   assertion `left == right` failed: workers=2: the frame is not the jobs in job order
   test result: FAILED. 0 passed; 1 failed; ... finished in 0.00s
   ```

2. **Break the frame-order accounting** - `ready.pop_first()` with `expected` left at zero. The
   coordinator then waits for a result that can never arrive, and the test's own timeout fires:

   ```
   job order: no result within 30 s; the pool is stuck
   test mt_pool::tests::all_jobs_run_and_are_written_in_job_order ... FAILED
   test result: FAILED. 0 passed; 1 failed; ... finished in 30.00s
   ```

The second run is also the reason every test that enters the pool carries a `recv_timeout`: the
same bug that reorders writes also strands the coordinator, and an untimed test would hang CI
instead of failing it.
