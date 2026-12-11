# The multithreaded frame layout

The reference built with `ZSTD_MULTITHREAD` writes a different frame from the one built without
it, and it does so by default: `init_nbWorkers` starts at 1, so `zstd -3 file` is the MT layout
while `zstd --single-thread -3 file` is the old one. The layout is a deterministic function of the
input and the parameters, and the worker count only changes how long it takes. ZSTD-4.52
reproduced it by running the reference's jobs sequentially; ZSTD-4.53 runs them on real workers
(see [Real workers](#real-workers)), and the library's `FrameCompressor::try_compress` without a
caller-supplied pool still walks the same jobs in order.

Measured on the reference itself: 8 MiB and 16 MiB at levels 3, 5 and 9 give the same frame for
`-T1`, `-T2`, `-T4` and `-T8`. Our CLI gives the same frame for `-T1`, `-T2`, `-T4` and `-T8` on the
boundary table below. `-T0` means the reference's "auto", which is the MT layout - at 8 MiB, level
3, our default, our `-T0` and the reference's `-T0` are all 2 502 095 bytes and byte-identical,
while `--single-thread` is 2 516 572 and also matches. `--single-thread` is the only flag that
selects the single-threaded layout.

## What the reference does

`lib/compress/zstdmt_compress.c`:

* `targetSectionSize = 1 << ZSTDMT_computeTargetJobLog(params)`, where the log is
  `MAX(20, windowLog + 2)` without LDM (and `MAX(21, cycleLog + 3)` with it), capped at 30.
  A caller's `-B`/`--jobsize` replaces it, clamped to `[512 KiB, 1 GiB]`.
* `targetPrefixSize = ZSTDMT_computeOverlapSize(params)`. The overlap log defaults by strategy:
  9 for `btultra2`, 8 for `btopt`/`btultra`, 7 for `btlazy2`/`lazy2`, 6 otherwise; then
  `ovLog = windowLog - (9 - overlapLog)` (or a fraction of the job size with LDM).
* The input is cut into jobs of `targetSectionSize`. Job *i* is compressed by a fresh context,
  with the previous job's last `targetPrefixSize` bytes seeded as history and with repeat offsets
  invalidated. Only the first job writes a frame header; only the last writes the last block and
  the frame checksum. Entropy tables are per job.

All of this is in `FrameCompressor::try_compress_mt` and `mt_plan`, selected by
`set_mt_layout`. The CLI turns it on for the default and every `-T#` above zero.

## The second factor the job size alone does not explain

For level 3 the job size is 8 MiB, yet MT and single-thread already differ at 3 MiB. The boundary
is not the job size: it is the point where the *single-threaded CLI's input buffer* slides. That
buffer is `windowSize + blockSize` bytes; when it is refilled the next block is non-contiguous,
`ZSTD_window_update` returns 0, and the reference resets the insertion cursor and opens an extDict
segment. A ZSTDMT job - and a one-shot `ZSTD_compress2` - hands the compressor one contiguous range,
so none of that happens. One job of 3 MiB therefore equals the one-shot API, not the CLI's
single-threaded path.

The measured windows explain every row of `scripts/mt-boundary.sh`: level 1 is 19 (512 KiB),
levels 3 and 5 are 21 while the source is at least 2 MiB, level 9 is 22 at 3 MiB and up, level 19
is 23 at 8 MiB and up. The first differing row is the first size above the window - 3 MiB for
levels 3 and 5, 8 MiB for level 9, 9 MiB for level 19. Level 1 additionally splits at its 2 MiB
job size, so it first differs at 3 MiB there too.

`MatchGeneratorDriver::set_streaming_slides(false)` is the switch: it suppresses the
`window + blockSize` segment starts and the optimal parser's independent slide test, so a job is
the contiguous case. The prefix between jobs is seeded with `Matcher::seed_history`, which loads it
as ordinary window-bounded history rather than as a dictionary whose whole body is valid.

## Real workers

The CLI now runs the jobs on `std::thread`s, one pool per input. The pool lives in
`ruzstd/src/cli/mt_pool.rs`, outside the `no_std` encoder: the core crate gained only job-shaped
entry points (`mt_job_plan`, `mt_job_config`, `try_compress_mt_job`), and it owns no threads and
no `unsafe`. The `std` feature was already required by the CLI; no new feature gate was needed.

* **One worker is the default.** The reference's `init_nbWorkers = 1` compresses the MT layout
  with one worker, so a run without `-T` uses one. `-T#` is that many; `-T0` is
  `std::thread::available_parallelism`; `--single-thread` is the other layout and has no jobs.
* **Written in job order, not completion order.** Jobs are independent - each has its own entropy
  context, a prefix from the previous job's tail and an invalidated repeat history, and only the
  first writes the header while only the last writes the last block and the checksum - so
  workers may finish in any order. The coordinator writes job `0`, then `1`, ... as they become
  available and holds later results until their turn. Writing by completion would produce a
  different byte stream while still passing any single-threaded test; the gate for this is
  `the_frame_does_not_depend_on_the_worker_count` in `tests/cli.rs`, which compares frames with
  `cmp`, not sizes.
* **Reads while it compresses.** The coordinator reads job `i + 1` while the workers compress
  job `i`, and writes each result as soon as it is next in order. The XXH64 checksum is accumulated
  by the reader over the bytes it already has, so there is no second pass over the input; the job
  buffer is handed to the worker by value and encoded from a slice, not copied into a request.
* **Bounded memory.** A fixed pool of `workers + 2` job buffers is recycled from the writer back to
  the reader: a job keeps its buffer until its bytes are written, so at most that many source jobs
  and their compressed results are alive at once, whatever the input length. The source is never
  held whole and is never kept as a list of finished frames. A source that is known to fit in one
  job and is run with one worker takes an inline path with no pool at all.
* **Failures are values.** A count above the core count (or above the number of jobs) is clamped,
  not refused; a count above the reference's `ZSTDMT_NBWORKERS_MAX` (256 on 64-bit) is clamped the
  same way. Zero is not a clamp: `-T0` is resolved to the machine's parallelism before the pool is
  called, so a zero reaching `compress_mt` is an error, as is a zero `job_size`. If the operating
  system refuses a thread, the run stops before writing a frame and the CLI returns an error code
  with the system's message. A panic inside one job's encoder is caught
  in the worker and reported as an error too, so it cannot unwind through a half-written frame.

### No `POOL_resize`

The reference's `POOL_ctx` is process-global and reused by several compression contexts, which ask
for different `nbWorkers`; that is why it has `POOL_resize`. This port's pool is created inside
`compress_mt` for one frame, its width is read once from `MtOptions.workers`, and the threads are
joined before the call returns. There is no owner left to resize, and the width does not change the
frame - only how long it takes - so a resize API would be machinery without a caller. The refusal,
with its reason, is recorded in [mt-pool-tests.md](mt-pool-tests.md), together with the table that
maps every property of the reference's `poolTests.c` to `compress_mt` or marks it as having no
analogue. The width that remains observable is covered by
`the_pool_has_exactly_the_requested_workers` in `ruzstd/src/cli/mt_pool/tests.rs`.

### Measured throughput

256 MiB of `datagen`, level 3, three runs per cell, best of the three, file cache warmed with
`cat /tmp/w/big.bin > /dev/null` before the first run. Milliseconds:

| | `-T1` | `-T2` | `-T4` | `-T8` |
|---|---:|---:|---:|---:|
| this build, final code | 1 829 | 1 154 | 682 | 491 |
| reference build-mt, same container | 1 082 | 567 | 459 | 328 |

`-T4` is 2.68x `-T1` on this run. The serial share from `T1 = S + P` and `T4 = S + P/4` is
`S = (4*682 - 1829) / 3 = 300 ms`, 16.4 % of `-T4`; before ZSTD-4.54 it was 43 %. Repeated sessions
measured 2.44x to 3.04x for this build and 1.99x to 2.73x for the reference in the same container.

The machine is a hybrid (4 P-cores, 8 E-cores, 2 LP E-cores) under the `powersave` governor: a
session that runs the slower binary longer heats it up more, and the four heavy workers then land on
different core kinds. That is why the spread is wide. Comparing a session against the reference run
in that session, not against a fixed number, is the only stable reading; the 2.5x floor is met
whenever the host is not throttling the four workers.

Where the time goes on the same 256 MiB input (main-thread stages; worker compression is the sum of
the jobs' encode times, and the coordinator waits for it). This is a separate run at higher clocks
than the table above - `-T1` 1 956 ms, `-T4` 657 ms - and it is the run the stage clocks are from:

| stage | `-T1` | `-T4` |
|---|---:|---:|
| read the source (main thread) | 74 ms | 76 ms |
| XXH64 while reading (main thread) | 44 ms | 30 ms |
| worker compression, sum over 32 jobs | 1 944 ms | 2 360 ms |
| write the frame (main thread) | 0.2 ms | 0.2 ms |
| whole run, wall | 1 956 ms | 657 ms |

The main thread's 120 ms of read and hash overlaps the workers; that is why the wall time is not
their sum plus compression. Two quadratic costs were removed on the way: `Vec::drain` per 128 KiB
block in the job input (it moved the rest of the 8 MiB job every block), and the same drain in
dfast's flat window for a contiguous job, where the source is already bounded by the job buffer.

Every cell is byte-identical to every other cell's frame (`cmp`), and to the reference's:
80 023 318 bytes, md5 `70b834b3fafb80c2d96db2b3d6810be4`.

Determinism is checked separately: ten `-T4` runs over the same 256 MiB input produce one md5
(`70b834b3fafb80c2d96db2b3d6810be4` at the time of writing; the gate compares the bytes, not the recorded value).

### Race checks

There is no `unsafe` in the pool and the compiler enforces the sharing rules: the only mutable
state shared by threads is `Shared` (two integers and a stop flag) behind a `Mutex`, results move
through an `mpsc` channel, and the input, the job list and the encoder snapshot are immutable
borrows. Beyond that type-level argument, these checks were run:

* **ThreadSanitizer was not available.** The pinned image is the stable 1.99.1 toolchain and the
  registry has no nightly image, so `-Z sanitizer=thread` could not be built. This is a gap, not a
  clean result.
* **Helgrind could not be used as a verdict.** It runs (debug binary, 512 KiB jobs, three
  workers) but reports 39 contexts, every one inside `std::thread`'s lifecycle refcounts or
  `std::sync::mpsc`'s futex queues - structures Helgrind does not model - and none in
  `mt_pool`'s own state. Its exit status is therefore not evidence either way.
* **Release with checks.** A release build with `-C debug-assertions=on` compressed six
  configurations (`-B512K` level 1 on 17 MiB; default jobs levels 3, 5, 9 and 19 on 17 MiB;
  level 3 `-B1M` on 9 MiB) with `-T1` and `-T8`; every pair was byte-identical and every
  internal assertion held. That build also exposed a pre-existing overflow in the optimal
  parser's repeat-code guard (`match_generator.rs`, `curr - self.base` on `-B1M` level 19),
  which fires identically on the single-threaded `-T1` path, so it is not a pool defect; in the
  pool it is caught by the worker and reported as an error rather than a panic through the frame.
* **Repeated and concurrent runs.** Ten sequential `-T4` runs produced one md5. Three rounds of
  eight concurrent `-T8` processes over 1, 9 and 17 MiB inputs (with `-B1M`) reproduced the
  `-T1` frames exactly, and two more rounds did the same with two extra four/eight-thread CPU
  burners running.
* **Thread-creation failure is a value.** With a 12-pid cgroup limit, `-T64` on 16 MiB prints
  `cannot create a compression thread: Resource temporarily unavailable (os error 11)` and exits
  1; no frame panic.

## Measured parity

`RRL_OUR=target-cli/release/zstd scripts/mt-boundary.sh 1 3 5 9 19` on the reference build-mt:

| level | 1M | 2M | 3M | 4M | 8M | 9M | 16M |
|---:|---|---|---|---|---|---|---|
| 1 | EQ | EQ | EQ | EQ | EQ | EQ | EQ |
| 3 | EQ | EQ | EQ | EQ | EQ | EQ | EQ |
| 5 | EQ | EQ | EQ | EQ | EQ | EQ | EQ |
| 9 | EQ | EQ | EQ | EQ | EQ | EQ | EQ |
| 19 | EQ | EQ | EQ | EQ | EQ | EQ | EQ |

The same table with our `--single-thread` against the no-MT reference is EQ everywhere. `EQ` is
`cmp`, not equal sizes: level 5 at 8 MiB is 2 473 698 bytes in both layouts and differs in bytes,
and level 9 at 8 MiB differs by one byte.

The corpus (`scripts/corpus-parity.sh`) remains 90/90 byte-identical with the MT layout, because
every corpus file is at most 65 KiB, below the first boundary.

## Gates

* `ruzstd/tests/mt_layout.rs` runs inside `cargo test`. At 1, 4 and 8 MiB, level 3, it compares the
  default frame with the `build-mt` reference and the `--single-thread` frame with the
  `build-bullseye` reference (`cmp`, with both md5s printed). The 1 MiB control requires both
  layouts to be the same frame; 4 and 8 MiB require both the frames and the references to differ.
  It also requires `-T1 = -T2 = -T4` at levels 3, 5 and 9 on 8 MiB, and ten runs of one
  `-T4 -B512K` command on 4 MiB (eight jobs) to produce one md5. A missing or empty reference is a
  panic naming the path, not a skip.
* `scripts/tests.sh` mounts both references, sums every test binary's tally, and prints the
  breakdown, for example `сверок с эталоном: 12, пропущено 0 — 9 single + 3 mt`. It fails if the
  breakdown line is missing, if any comparison was skipped, or if the MT column is zero, so the MT
  half cannot silently disappear. `RRL_MT_REFERENCE_MOUNT=none` makes the MT test fail with the
  paths it searched.
* `scripts/mt-boundary.sh` prints the reference's single-vs-MT verdict as before; with `RRL_OUR`
  it adds our MT and single-thread sizes and a final column that reads РАВЕН only when both match
  the corresponding reference frame.
* `scripts/window-slide-parity.sh` takes `OUR_FLAGS`; run it once with the no-MT reference and
  `OUR_FLAGS=--single-thread`, and once with the MT reference and no flags.
* The single-threaded scenario in `tests/cli.rs` passes `--single-thread` explicitly, because the
  no-MT oracle is the wrong oracle for the default layout.
* `the_frame_does_not_depend_on_the_worker_count` compresses 17 MiB at level 3 (three jobs) with
  `-T1`, `-T2`, `-T4`, `-T8` and `-T64` and requires one frame, then repeats `-T4` twice.
