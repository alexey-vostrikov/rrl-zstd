# The multithreaded frame layout

The reference built with `ZSTD_MULTITHREAD` writes a different frame from the one built without
it, and it does so by default: `init_nbWorkers` starts at 1, so `zstd -3 file` is the MT layout
while `zstd --single-thread -3 file` is the old one. ZSTD-4.52 reproduces the MT layout, byte for
byte, by running the reference's jobs sequentially - the layout is a deterministic function of the
input and the parameters, and the worker count only changes how long it takes.

Measured on the reference itself: 8 MiB and 16 MiB at levels 3, 5 and 9 give the same frame for
`-T1`, `-T2`, `-T4` and `-T8`. Our CLI gives the same frame for `-T1`, `-T2` and `-T4` on the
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

* `scripts/mt-boundary.sh` prints the reference's single-vs-MT verdict as before; with `RRL_OUR`
  it adds our MT and single-thread sizes and a final column that reads РАВЕН only when both match
  the corresponding reference frame.
* `scripts/window-slide-parity.sh` takes `OUR_FLAGS`; run it once with the no-MT reference and
  `OUR_FLAGS=--single-thread`, and once with the MT reference and no flags.
* The single-threaded scenario in `tests/cli.rs` passes `--single-thread` explicitly, because the
  no-MT oracle is the wrong oracle for the default layout.
