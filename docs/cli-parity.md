# CLI parity with zstd 1.6.0

`scripts/cli-parity.sh` runs the reference's own suite (`tests/cli-tests`) against our binary. The
suite is the reference's, unmodified: it is checked out at `~/.cache/rrl-zstd-ref/1.6.0`, and
patching it would defeat the point.

    scripts/cli-parity.sh                 # our release build, the cached 1.6.0 sources
    scripts/cli-parity.sh -z /path/zstd -r /path/1.6.0

Current: **54 of 55 scripts pass**, 1 fails, `file-stat/*` excluded (9 scripts, see below).
ZSTD-4.46 added `compression/golden.sh` by implementing `--zstd=` and
`--target-compressed-block-size`; ZSTD-4.36 had added `compression/verbose-wlog.sh` by removing the
`--long`-on-stdin refusal and correcting the `-vv` parameter line; ZSTD-4.16 added
`basic/bench-decompress-multiple.sh` by implementing `-b`.

The one failure is on the encoder difference already documented, not on a crash or a wrong exit code
for something this binary claims to do:

| script | why it fails | status |
|---|---|---|
| `compression/adapt.sh` | `--adapt` is accepted and clamps like the no-MT reference, but the script needs `faster speed , lighter compression`, which only a build compiled with `ZSTD_MULTITHREAD` prints | scope: this port has no threads |

`determinism/basic.sh` used to be on this list. It passes now: the three records that differed were
one sequence at the first byte of the first window-truncated block, and closing it took three
separate mechanisms - the tree insertion bounded by its update target, the optimal parser's
`ip += (ip==prefixStart)`, and the insertion cursor reset at a non-contiguous chunk. See
`docs/ldm-parity.md` for the measurements behind each.

`basic/bench-decompress-multiple.sh` also used to be here, because `-b` was refused. ZSTD-4.16
implemented the benchmark mode and the script passes: the multi-file decode-only runs, the
zero-capacity `Error 30` and the summing `Error 32` are described in `## Benchmark mode` below.
`compression/verbose-wlog.sh` was checked line by line rather than inferred from the name: both `-vv`
in the encoder (`--zstd=wlog=23,...`) and `-l` in the decoder (`Window Size: 8388608 B`) already
match the expected globs, and `--long` on standard input is no longer refused: the frame it produces
is byte-identical to the reference's, window 27 included.

The control run - the same suite with `/bin/false` installed as `zstd` - passes 12 of 55. Comparing the
two failure lists, re-measured at this tally:

| | count | what it means |
|---|---|---|
| fails with `/bin/false`, passes here | 42 | evidence that this binary works |
| passes both here and with `/bin/false` | 12 | the harness ran; says nothing about this CLI |
| passes with `/bin/false`, fails here | 0 | nothing - and a sign the suite is not being gamed |
| fails both | 1 | the `compression/adapt.sh` report line left at this tally |

So **42 of 54 passes are evidence**. Re-measured after the benchmark work, not carried over: the
control run gives 12 of 55, the two failure lists intersect in exactly the one name above, and
nothing passes under `/bin/false` that fails here. The earlier reading of this
comparison - 23 of 27, with eight scripts passing only under `/bin/false` - no longer holds: those
eight now pass here as well, and every failure here also fails under `/bin/false`. The control run
lists `cltools/*` and `zstd-symlinks/*` in aggregate rather than per script, because their `setup`
runs `zstd file` and a broken binary aborts the whole directory - so those two entries stand for more
than two scripts, and the counts are report lines, not files.

    scripts/cli-parity.sh -z /bin/false     # 12/55 - these passes mean nothing
    scripts/cli-parity.sh                   # 54/55 - the difference is the real evidence

## `--zstd=` and `--target-compressed-block-size`

`--zstd=` is the reference's `parseCompressionParameters` (`zstdcli.c:650-676`): twelve keys, each
with a long and a short spelling, comma-separated, with an optional `K`/`M`/`G` suffix on each
value. A value of zero is the reference's "keep the level's row", not a request, and `--zstd=wlog=`
is therefore accepted silently. A key it does not know, a missing `=`, a trailing comma or a
character after the number is `Incorrect parameter: <argv> ` (exit 1) and the usage block. A value
that is syntactically right but outside `ZSTD_cParam_getBounds` is not a parse error: the reference
stores it and `FIO_createCResources` throws `zstd: error 11 : Parameter is out of bound ` (exit 11)
when it hands it to the library, so a help or decompression run never sees it. This port reports it
at the same point, with the same line and status. `overlapLog` is exempt because a build without
`ZSTD_MULTITHREAD` never forwards it, which is what `--zstd=ovlog=99` returning 0 on the no-MT
reference shows.

The seven `ZSTD_compressionParameters` fields go through the reference's three steps: the level's row
is resolved for the source size, a non-zero request replaces the field, and `ZSTD_adjustCParams_internal`
runs again. The second adjust is load-bearing: on 100 000 bytes of `datagen`,
`--zstd=wlog=23,clog=23,hlog=22,slog=6,mml=3,tlen=48,strat=6` resolves to `wlog` 17, `clog` 18 and
`hlog` 18 before the encoder sees it. The frames match the no-MT reference byte for byte:

| arguments | frame |
|---|---:|
| `-3` | 31 762 |
| `-3 --zstd=mml=7` | 32 931 |
| `-3 --zstd=wlog=18` | 31 762 |
| `-3 --zstd=strat=6` | 30 526 |
| `--zstd=wlog=23,clog=23,hlog=22,slog=6,mml=3,tlen=48,strat=6` | 30 252 |
| `-19 --zstd=mml=7` | 28 482 |

`minMatch` is clamped by the search that reads it, as the reference's match finders do: 3..=6 for
the optimal parsers (`zstd_opt.c` has the `hashLog3` path for three-byte matches), 4..=6 for the
lazy family, and 4..=7 for `fast`/`dfast`, where the number is the hash key length. `-vvvv` prints
the reference's own line, with the *raw* request pasted over the source-adjusted row - so `wlog=23`
appears even though the frame uses 17, exactly as `printActualCParams` does.

The four LDM keys (`lhlog`, `lmml`, `lblog`, `lhrlog`) are stored and passed to `LdmParams` when
`--long` turns the matcher on; without `--long` they are stored and never read, as in the reference.
The LDM frames themselves still differ from the reference where `docs/ldm-parity.md` says they do;
these four keys change the parameters of that matcher, not its port's remaining divergence.

`--target-compressed-block-size=#` is `ZSTD_c_targetCBlockSize`. A non-zero value is clamped up to
the library's floor of 1340 bytes (the CLI does this before the bound check, so 1024 means 1340) and
above 131 072 is error 11. The splitter divides one match pass at sequence boundaries so that each
partition's estimated compressed size is near the target: on 100 000 bytes at `-3` with 1024, the 24
blocks come out 1166..1774 bytes, median 1347. The reference's super-block path shares the first
sub-block's entropy tables; this port writes each partition with its own, so the block layout is a
best effort at the same target and **not** byte-identical. It is a real implementation, not a
swallowed flag: `compression/golden.sh` compresses with it and every output decodes, which is what
took that script from red to green.

## Multithreading

The default frame is the reference's multithreaded layout, and `-T#` selects it without a thread
pool: the source is cut into ZSTDMT jobs, each job is compressed with its own entropy state and the
previous job's tail as prefix, and the blocks are spliced into one frame. `--single-thread` is the
only spelling that keeps the old single-threaded layout; `-T0` is the reference's "auto", not zero
workers, so it is the MT layout. `-B`/`--jobsize` sets the MT job size, and `--rsyncable` with an
explicitly single-threaded run is refused with the reference's sentence. Decompression with `-T`
other than one keeps `Warning : decompression does not support multi-threading`. The layout,
the formulas and the measured table are in `docs/mt-layout.md`.

The shipped reference is a `ZSTD_MULTITHREAD` build, so it never prints
`Note : multi-threading is disabled`; neither does this port. `common/platform.sh:36` greps that
sentence out of `zstd -v -T2` to decide whether the upstream suite runs without threads; because
this port now writes real MT frames the probe sees an MT-capable build, which is the truth it is
asking about. Frames are byte-identical to the MT reference on levels 1, 3, 5, 9 and 19 at 1-16 MiB,
and `--single-thread` is byte-identical to the no-MT reference on the same table.

Seven of the eight `file-handling/*-parent-race.sh` scripts drive their race through an `LD_PRELOAD`
interposer that hooks `fopen`, while this port opens with `open64`, so the hook never fires: what they
check here is weaker than their names suggest even though they now pass. They are counted as evidence
because they fail under `/bin/false`, but that weight is the harness's, not theirs. See ZSTD-4.18 for
the re-check that this port does perform.

### `--adapt` without threads

`--adapt[=min=#,max=#]` is accepted and validated, and it adapts nothing. The adaptation lives in
the reference's worker job handler (`programs/fileio.c:1935-2022`) behind
`if (zfp.currentJobID > 1)`, and this port's MT layout runs its jobs sequentially without that
handler. Measured: the no-MT reference on 100 MB of `datagen` with
`--adapt -vvvv -19 --zstd=wlog=10` never prints `faster speed , lighter compression`, while the
multithreaded reference does; this port behaves like the former, which is the documented limitation
rather than a claim that the flag changes the frame.

Parsing is `parseAdaptParameters` (`zstdcli.c:627-647`): `min=` and `max=` comma-separated and
nothing else, values read by `readIntFromChar` (optional `-`, then `readU32FromCharChecked` with its
`K`/`MB`/`GiB` suffixes, then a signed 32-bit range check). Each bound is clamped on its own to
`ZSTD_minCLevel()`/`ZSTD_maxCLevel()` = -131072/22 **before** the two are compared, so
`--adapt=min=200000` is the range `[22, 22]` rather than a refusal. `min > max` after the clamps is
`Incorrect parameter: <argv> ` and the usage block; a value past `INT_MAX` is
`error: numeric value overflows 32-bit int ` - trailing space, no usage block, because
`readIntFromChar` exits before `parseAdaptParameters`.

On `datagen -g65537`, `-f ... -c`:

| argument | no-MT reference | this binary |
|---|---|---|
| `--adapt` | rc 0, 21075 B, md5 `90c89043…` | rc 0, same bytes |
| `--adapt=min=-200000` | rc 0, 21075 B, same md5 | rc 0, same bytes |
| `--adapt=min=200000` | rc 0, 18936 B, md5 `868b30d5…` (level pulled to 22) | rc 0, same bytes |
| `--adapt=min=9,max=1` | rc 1, `Incorrect parameter: --adapt=min=9,max=1 ` | the same line |
| `--adapt=max=3000000000` | rc 1, `error: numeric value overflows 32-bit int ` | the same line |
| `--adapt=foo`, `--adapt=min=abc`, `--adapt=`, `--adapt=min=1,max=` | rc 1, `Incorrect parameter: <argv> ` | the same lines |

The clamped range is visible at `-vvvv`. The reference prints `--adapt=min=%d,max=%d` on its
`FIO_displayCompressionParameters` line (`programs/fileio.c:2485`), a line this CLI does not emit at
all; the segment is appended to the `--zstd=` row instead, carrying the reference's values:

    ref: --zstd=wlog=17,clog=18,hlog=17,slog=5,mml=3,tlen=256,strat=9
         --format=.zst --no-sparse --jobsize=0 --adapt=min=-131072,max=22 --memory=134217728 ...
    our: --zstd=wlog=17,clog=18,hlog=17,slog=5,mml=3,tlen=256,strat=9 --adapt=min=-131072,max=22

`zstdcli.c:1649-1650` also pulls the level into the clamped range, and that is not adaptation, so it
is implemented here too: `--adapt=min=1,max=5 -19` is byte-identical to `-5` in both binaries
(591 271 B on `datagen -g2000000`; `-19` alone is 484 787 B), and `--adapt=min=200000 -19` is
byte-identical to level 22.

The flag does reach the frame, and not through the level: `fileio.c:1512` gives an adaptive run
`windowLog = ADAPT_WINDOWLOG_DEFAULT` (23, 8 MiB) when the caller named neither `--long` nor
`--zstd=wlog=`. With an 8 MiB window over a 2 MB source the frame is single-segment, so
`--adapt=max=-200000` is 2 000 061 B with no window descriptor (`fhd=0xa4`), while `--fast=131072`
alone is 2 000 062 B with one (`fhd=0x84`). Pinning the exponent on the reference reproduces the
split exactly - `--adapt=max=-200000 --zstd=wlog=19|20` gives the second shape, `21|22|23` the
first, and the value the reference picks is 23. This port forces the same window, and sixteen
combinations now match byte for byte: `--adapt`, `-3 --adapt`, `-19 --adapt=min=1,max=5` and
`--adapt=max=-200000` at 10 KB, 100 KB, 1 MB and 2 MB, all against `/tmp/ref-nomt/zstd`.

The floor of the fast axis used to be -999 here while the reference's is `ZSTD_minCLevel()` =
-131072, so `--fast=N` for N >= 1000 was clamped. That is fixed: `NumericLevel::MIN` is
`-ZSTD_TARGETLENGTH_MAX` = -131072, the same number the reference's `ZSTD_getCParams_internal`
puts in `targetLength`, and the fast loop's step is `targetLength + 1`. On 2 MB of a repeating
pattern the two binaries are now byte-identical at 999, 1000, 2000, 10 000 and 131 072 (1 108 735,
714 289, 1 453 391, 1 764 461 and 2 097 214 B on both sides), and so are 100 KB and 8 MB of
`datagen -P80` at the same values. The non-monotonic curve at `--fast=1024` (93 294 B) is the step
aliasing against the input's period, and it is reproduced rather than flattened.

That equality was a property of those inputs, not of the whole axis, and it is now closed. On
1.2 MB of the reference's own C sources (`real.c`) the frames were 403 bytes smaller at `--fast=50`
and 2 631 bytes larger at `--fast=100`; both binaries now produce the same bytes at every measured
level, 50/100/200/300/500/999/1000/2000/10000/131072 (837 950, 1 005 171, 1 126 317, 1 174 781,
1 204 550 and 1 218 935 B on both sides where those values repeat). The cause was not the search
loop's arithmetic; it was three decisions around it:

- `ZSTD_optimalBlockSize`'s `fromBorders` cut was treated as a prefix of the *next* 128 KiB block.
  The reference compresses the remainder of the same input chunk immediately, so a 64 KiB remainder
  is a 64 KiB block. Padding it back to 128 KiB from the following chunk moved every later
  boundary: `--fast=100` produced 10 blocks against 12, the first difference at block 5 (97 507
  against 52 408 B). The remainder is now returned as its own block.
- Once the reference's streaming input buffer refills, `ZSTD_window_hasExtDict` is true and
  `ZSTD_compressBlock_fast_extDict_generic` replaces the noDict loop for those blocks. Its hash
  table discipline differs: it writes `hash1` once after each match when `ip1 < ip0`, where noDict
  writes it in the branch that found the match. On `real.c` at `--fast=100` that missing write at
  702 084 changed block 9 by one byte; at `--fast=50` it changed blocks 6-11 by 324 bytes. The
  port now selects the same variant from the frame geometry (input buffer of
  `windowSize + blockSize` bytes, refilled at that stride) and applies the variant's repeat bound,
  prefix floor and overlap checks.
- The block type was decided from `all_equal` alone. `ZSTD_compressBlock_internal` decides it
  after compression (`cSize < rleMaxLength && ZSTD_isRLE`), so a 128 KiB run against earlier zeros
  is a 109-byte compressed block at `--fast=100` and a four-byte RLE block at level 1. Short
  all-equal blocks below seven bytes never reach the matcher and are raw. All three cases now
  match, including the 1..6-byte tails after 128 KiB of random data that used to be RLE here.

The split-remainder and block-type fixes are not specific to `fast`: they change the block
structure and the entropy payload of every level that builds them. On the same 1.2 MB `real.c`,
levels 1..19 went from two matching levels (3 and 4) to nineteen, all byte-identical to
`/tmp/ref-nomt/zstd`. Levels 1/2 additionally needed the extDict variant above.

Opening the axis also exposed a latent matcher bug that the 999 clamp had hidden: an attempted
block that was stored raw left the matcher's repeat history ahead of the decoder's, so the next
block's repeat codes named offsets the decoder never had. It first showed at `--fast=4000` on the
2 MB pattern, where block 0 is raw and block 1 decoded every match as offset 1 (the frame failed
its checksum). The matcher is now re-seeded from `state.rep_offsets` at the start of every block,
and that history advances by the block's sequences only when the block is compressed - see the
`set_rep_offsets` note in `Matcher`. With the fix the same input gives 1 005 069 B on both sides at
4000, and every frame above decodes byte for byte.

`compression/adapt.sh` needs a multithreaded build, and that is the whole of it. Its first line of
work is 22, `zstd --adapt -vvvv -19 --zstd=wlog=10 file100M -o /dev/null 2>&1 | grep -q "faster
speed , lighter compression"`. That sentence is emitted from inside `if (zfp.currentJobID >
lastJobID)` (`fileio.c:1971`), and `currentJobID` - a field of `ZSTD_frameProgression` - is advanced
only by the multithreaded compressor; a build without `ZSTD_MULTITHREAD` leaves it at zero and the
branch is unreachable. Measured on 100 MB of `datagen`: the no-MT reference prints the sentence 0
times and fails the script at line 22; the shipped MT reference prints it 2 to 3 times and **passes**
the script. `-T1` on the MT build still prints it (4 times at 20 MB), so the gate is "compiled with
ZSTD_MULTITHREAD", not "more than one worker".

So the red script is a statement about scope, not a defect: this port is a single-threaded build, so
it cannot print that sentence, exactly as `make zstd-nomt` cannot. Before ZSTD-4.23 the script died
earlier still, at line 4 (`zstd -f file --adapt -c | zstd -t`), where the flag itself was refused;
that part is closed.

`--rsyncable` is the same shape and is unchanged: a no-MT reference accepts it and does not change
the frame (599 117 B with and without, byte-identical), and this port behaves the same.

The tally moves by a script or two between runs of the *same* binary, because a few scripts depend on
what the previous one left in the scratch directory. So the number alone is not evidence of progress:
a change is measured by running the old binary and the new one in the same session and diffing the two
failure lists. That comparison is what the per-commit notes record.

The binary the script measures must be the one built after the change. A release build is not implied
by `cargo test`: an earlier reading of the level-parsing fix below was blocked only by a stale
`release/zstd`, and the two runs that produced 20/55 had to be checked against each other before the
number was believed. They agree, so 20/55 is what the tree is.

- ZSTD-4.46 (`--zstd=` and `--target-compressed-block-size`): `compression/golden.sh`. 51 → 52.
  The script's two failing lines were the flag's refusal and `Incorrect parameter: --zstd=mml=7 `;
  both now parse, apply to the frame and decode. The six-row `--zstd=` measurement in the section
  above matches the no-MT reference byte for byte.

## Why the script runs one directory at a time

`run.py` runs a whole tree in one pass and aborts the pass when a `setup_once` exits nonzero.
`dictionaries/setup_once` used to call `--train`, which this build refused, so a single-pass run
stopped there and everything after it was *unrun*, not *failed* — the tally came out looking better
than the tree was. `--train` now builds a dictionary, but running each directory separately is
still how the script counts, because the same abort applies to any future `setup_once` failure.

The per-directory split has a trap of its own, which the script now closes. `run.py` creates
`bin/symlinks/zstd` at every start and dies with `FileExistsError` if the link is already there, so
the second and every later directory exited before running a single script. A crashed run prints no
`FAIL:` line, and counting `FAIL:` lines alone therefore reported those directories as passing:
that produced a "55/55" that was pure artefact while the CLI still refused `--format=gzip`. The
script now clears `bin/symlinks` before each directory and treats a nonzero runner exit as that
whole directory failing.

## How the count moved

- `af7d4ba` (`-r`) and `af5c1d2` (pass-through, sizes): `decompression/golden.sh`,
  `decompression/pass-through.sh`, `decompression/skippable-overlap.sh`.
- `3406ebd` (`-l` as a header walk): `basic/list-short-skippable.sh`. 19 → 20.
- `022f919` (`--long` for every cuttable strategy, including `fast`): `compression/long-distance-matcher.sh`.
  20 → 21. That script is a 64 KiB `datagen` fixture compressed at the default level, which is `dfast`,
  so it needed the segment path in `zstd_double_fast.c`'s port and then in `zstd_fast.c`'s - and it
  checks the frame decodes, not that it matches, so it was red for a refusal rather than a byte.
- `989b515` (a level may sit inside a cluster, so `-7f` is level 7 with `--force`): no script moves.
- `17eb979` and its correction: the harness is now *tied* to the binary under test instead of
  inheriting whatever `bin/zstd` happened to point at. Two wrong readings came out of that before it
  was right - 21/55 with a stale link to an earlier build, then 30/55 with no link at all, where the
  scripts silently fell through to `/usr/bin/zstd` 1.5.7. 22/55 is the number with the tie in place.
- `4488d79` (`--[no-]row-match-finder`, plus the block-relative cursor the chain path had):
  `compression/row-match-finder.sh`. 21 → 22. The script does discriminate - it fails with
  `/bin/false` - it just could not be reached before, because the flag was refused.
- the window ceiling moved from `windowLog` 27 to the format's 31, and `--no-content-size` with it:
  `compression/window-resize.sh`. 22 → 23. That script is a 1 GiB `datagen` at `--long=30 -1
  --single-thread --no-content-size`, so it needed both, and the frame it writes is byte-identical to
  the reference's.
- `FIO_openSrcFile`'s five sentences, and the identity re-check that goes with them:
  `cltools/zstdgrep.sh`, `cltools/zstdless.sh`. 23 → 25. Both compare stderr character for
  character, and the answer for a missing input is `zstd: can't stat x : No such file or directory
  -- ignored ` - a trailing space, no `x: ` prefix, and the run continues rather than stopping. The
  name in those sentences is carried by their own grammar, so the open had to move out of `run_one`
  and into `main`, where the message can be printed without a prefix. `-f` widens the accepted kinds
  to block devices and no further (`/dev/null` stays refused), matching the reference.
- `--[no-]compress-literals`, `--stream-size`, `--size-hint`:
  `compression/compress-literals.sh`, `compression/stream-size.sh`. 25 → 27. The literal switch
  reaches four places - the literals section, the optimal parser's price (eight bits a literal), the
  base prices, and the block splitter's size estimate - and the last one was the one that moved the
  cuts: five blocks where the reference writes six. `--stream-size` pledges a size for a stream and
  refuses a broken pledge with the reference's `error 11`. `--size-hint` picks a parameter row and is
  exact from 128 KiB up; below that the window would be smaller than one block, which this matcher
  cannot express - see `docs/ldm-parity.md`.

- ZSTD-4.21 (the threading flags accepted like a build without `ZSTD_MULTITHREAD`):
  `compression/multi-threaded.sh`, `compression/mt-stream-size.sh`,
  `determinism/multithread.sh`. 47 → 50.

## What fails, by cause

| scripts | cause |
|---|---|
| `compression/adapt.sh` | the script greps for `faster speed , lighter compression`, which only a build with `ZSTD_MULTITHREAD` can print: the line sits inside `if (zfp.currentJobID > lastJobID)` (`fileio.c:1971`) and `currentJobID` is advanced only by the MT compressor. Our port has no threads, and neither has the reference built with `make zstd-nomt`. |

## A defect the suite exposes, not just a gap

`compression/gzip-compat.sh` fails for a reason worth separating from the missing flags. Invoked
through the `gzip` symlink the reference compresses **to gzip**, and this CLI writes a **zstd frame
to `file.zst`**:

    $ ln -s .../zstd gzip && ./gzip -k file
    file                 :316.67%   (     6 B =>     19 B, file.zst)
    $ file file.zst
    file.zst: Zstandard compressed data (v0.8+)

The invocation name is not consulted when the format is chosen. A wrong-format file under the right
name is worse than a refusal, because `gzip -d` on it later reads as corruption rather than as an
unsupported operation. The script also needs `--best` and `-n`/`--no-name`, so it stays red until
both the dispatch and those two flags exist; the dispatch is the part that should not wait.

## Excluded: `file-stat/*` (9 scripts)

Excluded by decision, and **not ported**. These scripts assert on the reference's
`--trace-file-stat` output, which prints the names of its own C functions:

    Trace:FileStat: > UTIL_isLink(file)
    Trace:FileStat: > UTIL_isConsole(2)

This crate has no UTIL layer and no such functions. Emitting the lines would mean inventing them,
and a test that matches invented output is not parity — it is a test of our own fiction. The
feature itself (`--trace-file-stat`) is out of scope for the same reason.

What those scripts protect from the outside is covered elsewhere: the input is not overwritten by
`-fo in in` (`ruzstd/tests/cli.rs`), the output lands in the named file or on standard output
(`basic/output_dir*.sh`, `decompression/*`), and a missing write permission is refused by the error
path in `run_one`. The exclusion is applied to the tally, not to the run, and the script prints how
many were dropped so the number is never quietly inflated.

## Diagnostics: `--show-default-cparams` and the trace flags

`--show-default-cparams` is implemented. It prints the reference's own seven columns from
`ZSTD_getCParams(cLevel, fileSize, dictSize)` to standard error, before `--zstd=` is pasted over
them and before the frame is written, and it continues to compress. The output was compared
against `/ref/build-mt/zstd` on 66 file/level cells (sizes 0 to 4 MiB, levels 1/3/5/9/13/19),
on standard input (unknown size) and on a recursive directory, all byte-identical; `-D` moves the
window and the band exactly as the reference does (the parameters line matches; the compressed
size in those cells still follows the dictionary parity recorded elsewhere), and
`--show-default-cparams -d` exits 1 with the reference's sentence.

The numbers cannot come from this crate's `CompressionParameters::window_log`: that field counts
128 KiB window blocks and reports 17 for a source whose `ZSTD_getCParams` answer is 16. The
diagnostic therefore has its own `default_parameters()` path, pinned by a unit test that copies the
reference's output for 1 000 000 bytes, a 70 000-byte dictionary, unknown size and the 128 KB band.

The remaining diagnostic keys of the reference are refused by name, with `Effect::Diagnostic`
(`would omit the requested diagnostic`):

* `--trace LOG` - the run-summary CSV (algorithm, level, sizes, duration, speed) is not written.
  Its duration and speed fields are not reproducible even between two reference runs, so a
  byte-for-byte comparison of the file is not the criterion here; the run is refused rather than
  producing a file with invented timings.
* `--trace-file-stat` - the excluded `file-stat/*` scripts above; it traces the reference's own
  `UTIL_*` C functions, which this port does not have.
* `--fake-stdin-is-console`, `--fake-stdout-is-console` - there is no stdin-is-a-console refusal
  in this port to fake, and the stdout refusal has its own sentence rather than the reference's
  `stdout is a console, aborting`.

`--mmap-dict` and `--no-mmap-dict` are accepted: the dictionary is read into memory instead of
mapped, which is a memory-source choice and changes neither the frame nor the result.

## What the suite already holds us to

Worth naming, because it is stricter than a hand-written test would be: `-h`, `-H` and `-V` are
compared byte for byte; `basic/args.sh` matches the two error shapes (`Incorrect parameter: <argv>`
followed by the usage block, and `error: missing command argument ` without it); `basic/memlimit*`
matches the suffix grammar and the two failure messages; `basic/output_dir*` matches the
empty-directory refusal and the collision sentence; `zstd-symlinks/zstdcat.sh` matches pass-through.

The decompression side matches on more than messages: `-d` picks the decoder by magic in the
reference's order, a skippable frame is walked over, a short input is `unknown header`, an unknown
one is `unsupported format `, and the per-file summary is `%-20s: %llu bytes ` character for
character.

`-l` is a header walk rather than a decode, as `FIO_analyzeFrames` is: frames are found by magic,
the header is parsed, blocks are skipped by their declared lengths and the checksum read when the
descriptor says it is there, so a frame whose dictionary is not installed still lists. Positions are
`fseek`'s — seeking past the end is allowed, and that is how a skippable frame declaring more bytes
than the file holds is reported (`seeked to position 4294967296, which is beyond file size of 8`)
rather than refused. The three short-input cases are three different sentences, and the row is
`%6d  %5d  %6.*f%4s  %8.*f%4s  %5.3f  %5s  %s` with the unit right-aligned in four columns.

Two deliberate differences remain, both named in the code: xz/lzma is recognised but has no decoder
here, and gzip/lz4 need their features enabled at build time.

## Non-regular destinations: `/dev/null` and a FIFO

The destination's kind decides two things in `FIO_openDstFile`, not just the flags it is opened
with. An existing name is refused as `already exists` only when
`dstExists && UTIL_isRegularFileStat(&dstStat)` holds (`fileio.c:935`); a character device, a FIFO
or a directory falls through to the open, where the "special" branch (`fileio.c:982`) opens it as it
is instead of unlinking and recreating it. Measured against `/tmp/ref-nomt/zstd` with
`datagen -g100000`:

| invocation | before | after |
|---|---|---|
| `-q -3 f -o /dev/null` | rc 1, `zstd: /dev/null already exists; not overwritten  ` | rc 0, empty stderr |
| `-3 f -o /dev/null` | rc 1, the same sentence | rc 0 |
| `-f -3 f -o /dev/null` | rc 0, plus two `cannot set the … of the output` lines | rc 0, empty stderr |
| `-q -3 f -o <fifo>` | rc 1, `zstd: p2 already exists; not overwritten  `, 0 bytes written | rc 0, 31762 bytes, byte-identical to the reference's frame |

The second half is the stat transfer. `UTIL_setFDStat` (`util.c:481`) begins with `fstat` and
returns -1 unless that descriptor is a regular file; both of its call sites discard the result.
`UTIL_utimeInDir` is *not* gated the same way - it is called for a device or a FIFO as well - but
its result is discarded too. A non-regular destination is therefore silent by construction rather
than by filtering a message: the mode and owner are not attempted, and a timestamp that `/dev/null`
refuses with `EPERM` is never mentioned. The timestamp step is still attempted, which is why a
FIFO's mtime is copied just as a regular file's is.

A regular destination is unchanged. Without `-f` it still gets
`zstd: <name> already exists; not overwritten  ` (two trailing spaces) and exit 1; under `-f` its
mode and mtime are copied: a 640 source stamped `2020-01-02 03:04:05` comes out as `640` with
mtime `1577934245` on both binaries. The FIFO frame is not merely decodable - it is byte for byte
the frame the regular-file path writes, and both binaries' `-d` read it back to the input.

## Keys that are accepted with a narrower meaning than the reference's

`--max` is the reference's extreme row (`zstdcli.c:1066`): `ultra = 1`, `ldmFlag = 1`, and
`setMaxCompression`, which pins every parameter - `windowLog` 31, the largest `chainLog`,
`hashLog`, `searchLog` and `targetLength`, `minMatch` 3, `btultra2`, and the long-distance matcher
with its largest bucket and hash logs.

This build answers it with level 22 and `--ultra` implied. That is byte-identical to the reference's
`--max` for a source no larger than one window - measured on `datagen`'s default 65 537 bytes, where
both frames come out at 18 936 bytes and compare equal. The long-distance matcher is not engaged,
because this engine's LDM still differs from the reference's at the `btultra2` search level 22 uses
(`docs/ldm-parity.md`), and on a source larger than a window the two frames will differ.

`compression/levels.sh` is the script that exercises it, and it passes on the size ordering and the
decode rather than on a byte comparison - which is why this note exists: the script does not measure
the difference, and a reader could otherwise take it as full parity.

## What `determinism/basic.sh` cannot see: a window slide below level 19

The suite's largest generated file is `files/g1000000` - **one megabyte**. That ceiling is what makes
"zero differing lines" a statement about blocks, not about window slides, and it is worth stating
plainly because this port has twice taken the clean script for a parity proof it does not give.

Windows, measured with `-vvvv`: level 1 is `wlog=19` (512 KiB), level 2 is `wlog=20` (1 MiB), levels
3 to 8 are `wlog=21` (2 MiB), level 9 and above `wlog=22` or more. So at 1 MiB of input:

- level 1 does slide once (512 KiB window) and is correct;
- levels 2 and up never exceed their window, so **no slide is exercised at all**;
- `--long=18` (256 KiB) does force slides, but the script only applies it to levels 1 and 19.

The strategies that slide untested are therefore exactly `strat=2` (dfast), `3` (greedy), `5` (lazy2)
and `6` (btlazy2). Before ZSTD-4.36.1, 8 MiB of `datagen -s7` had all four differ from the reference
(level 3 by 14 793 bytes, level 5 by 2, levels 9 and 15 in bytes but not in size) while levels 1, 7,
11, 13, 17 and 19 were byte-identical and the suite stayed at zero lines throughout.

ZSTD-4.36.1 closed that gap with four mechanisms, all selected by the reference's extDict branch:

- the lazy family starts the first block of every slid segment one byte in
  (`ip += (ip == prefixStart)`), as it does at the frame's first block;
- `dfast` runs the real `ZSTD_compressBlock_doubleFast_extDict_generic` loop after a slide - one
  cursor, both tables written at the top, `curr+1` re-inserted on a short-table hit - instead of
  folding it into the noDict pair loop;
- a tree node from the old segment is sorted only up to `dictBase + dictLimit`, never across the
  seam;
- the lazy catch-up stops at `prefixStart` for a prefix candidate and at `getLowestMatchIndex` for a
  one in the old segment, rather than at the frame's first byte.

The gate those fixes answer is inputs above each level's window, not one fixed size: 4 MiB and 8 MiB
across levels 3, 5, 9 and 15 on `datagen` seeds 1, 4242 and 7 are now byte-identical to the no-MT
reference, as is 16 MiB at seed 7; levels 1, 7, 11, 13, 17 and 19 stay byte-identical at 8 MiB for
all three seeds. `determinism/basic.sh` remains at zero differing lines and `cli-parity` at 54/55 (the
one failure is `compression/adapt.sh` above).

`scripts/window-slide-parity.sh` is that gate in a script: levels 1 to 19 against the reference at
4 MiB and 8 MiB on seeds 1, 7 and 4242 - 114 frames, each sized to cross its level's window. It is
worth having because the numbers above were, for a while, true only in a comment: nothing in the
repo failed when the property broke. Proved both ways before being trusted - 32 of 114 frames differ
at `166c488`, 114 of 114 match at `ff1c720`.

## A window equal to one block is its own case

`--long` accepts a window in powers of two, and one of them - 17, or 128 KiB - is exactly
`blockSize`. That coincidence makes `windowSize > blockSize` false, and any code that reads
"is the window larger than a block" as a proxy for "can this window slide" gets the opposite answer
there. Measured on the level ladder at 500 000, 1 000 000 and 2 000 000 bytes:

| window | frames differing (of 27: 3 sizes x 9 levels) |
|---|---|
| 17 | 18 |
| 18, 19, 20, 21 | 0 |

At window 17 the failures split by strategy and the split is clean:

    strat 1 (fast)      differs
    strat 3 (greedy)    differs
    strat 5 (lazy2)     differs
    strat 6 (btlazy2)   differs
    strat 7 (btopt)     matches
    strat 9 (btultra2)  matches

The tree strategies matched because ZSTD-4.47 and ZSTD-4.36.1 had already given them the segment
reset; the rest had none. `block_opens_segment` required `max_window_size > block_bytes` before it
would reset the cursors, which is false at window 17 and true at every other window the ladder
offers, so the reset never fired exactly where it was needed. ZSTD-4.49 removed that conjunct and
took those 15 points to zero. `fast` does not walk that branch at all - its flat window has no
search tables to reset - so level 1 is still open, in ZSTD-4.51. That one needed its own rule:
`ZSTD_compressBlock_fast_noDict_generic` opens with `ip0 += (ip0 == prefixStart)`, and with the window
equal to one block `ZSTD_window_enforceMaxDist` puts `prefixStart` at each block's first byte, so the
skip is not a frame-opening special case at all. Twenty-one of thirty seed-and-size combinations close
with that; nine remain.

The boundary is worth recording because it says the failure is not "a slide" as such: inputs of
131 072 and 262 144 bytes (one and two blocks) matched, and the divergence begins at the **third**
block. At window 17 the slide falls exactly at 262 144 - the end of the second block - so a two-block
input slides and then has no data left to compress with the wrong cursor. The third block is the
first one that is compressed *after* a slide, and that is where an unreset cursor first has anything
to get wrong.

`--size-hint` reaches the same corner from the other side: it is the flag that lets a caller ask for a
window smaller than a block, and for a while this port quantised every window up to 128 KiB. That is
closed, but checking it has a trap worth writing down. **The hint only acts when the source size is
unknown.** Compressing a file by path, the reference ignores it - `-19 --size-hint=1024` and
`--size-hint=2097152` both give 484 787 bytes on 2 MiB - and so does this port, so a comparison by
path passes for the wrong reason. Through stdin it bites: 65 536 bytes at level 19 give 30 421 /
22 102 / 19 394 / 19 039 / 18 972 for hints 1024 / 4096 / 16384 / 32768 / 65536, identical to the
reference at each. Feed the flag a path and you have measured nothing.

## The frame's first block is never RLE

`determinism/basic.sh` compares frames, not behaviour: it hashes the output of `zstd -1` … `-19` on
fourteen generated files. It failed with 156 differing lines, and the mismatches collapsed into two
distinct hashes — the same two frames repeated at every level, which meant the cause was content,
not level.

The two files were `files/g1` (one byte) and `files/g10000-P100` (the same byte 10 000 times). The
reference writes a **raw** block for the first and a 9-byte **compressed** block for the second; this
port wrote an RLE block for both. The reason is one guard in `ZSTD_compressBlock_internal`:

    if (frame && !zc->isFirstBlock && cSize < rleMaxLength && ZSTD_isRLE(ip, srcSize))

The comment above it explains why: a first block that is RLE makes decoders up to zstd 1.4.3 report
"should consume all input". The port had the RLE branch first, before anything else, so the first
block qualified whenever its bytes were equal.

Fixed by tracking the frame's block count (`CompressState::blocks_written`, reset at the frame start)
and taking the RLE branch only from the second block on. Measured against the reference binary
afterwards:

| source | levels | before | after |
|---|---|---|---|
| `files/g1`, 1 byte | 1, 3, 13, 19 | RLE block, 14 bytes, frame differs | raw block, 14 bytes, equal |
| `files/g10000-P100`, 10 000 zero bytes | 1, 3, 13, 19 | RLE, 15 bytes | compressed, 22–23 bytes, equal |
| 131 072 / 200 000 / 262 144 / 393 216 / 400 000 / 655 360 zero bytes | 1 and 19 | — | equal in 10 of 12 combinations |

The two combinations that still differ do so by one byte in the first block's compressed payload
(400 000 bytes at level 13, 262 144 at level 5) — the sequence-encoding residual, not the block type.

`determinism/basic.sh` went from 156 differing lines to 39. The rest splits into three groups, all
known: eighteen lines are `--long=18` frames (the long-distance matcher, `docs/ldm-parity.md`), two
are the refusal this port prints for a source larger than the window, and twenty-one are
`files/g10000-P*` at levels 4 to 10, where the compressed payload differs by a few bytes while the
block types agree.

Our own `block_types_are_chosen_per_block` test asserted the RLE first block, which is how the
divergence survived a green test run: the test agreed with the encoder instead of with the
reference. It now asserts the reference's behaviour, and the comment says where that behaviour comes
from.

## The position space starts two bytes in, as the reference's does

`ZSTD_WINDOW_START_INDEX` is 2 in the reference: its first real position is index 2, and 0 and 1 are
reserved so that zero can stay the "empty" marker in every table. This port had the constant and
used it for the tree's `bt_buf`, but the contiguous mirror and the row finder started at zero, which
made the frame's **first byte** unreachable as a match source - position zero meant "empty" to the
chain, the row table and the tree alike.

That single difference explained the whole band of levels that `determinism/basic` still failed on
after the first-block RLE fix. Its two visible consequences:

- the reference's first act in `ZSTD_compressBlock_lazy_generic` is `ip += (dictAndPrefixLength == 0)`,
  so a block with nothing before it searches from its **second** byte. `maxRep` is computed from that
  moved cursor, so it comes out 1 and the initial `rep[0] = 1` survives; greedy's pre-search test at
  `ip + 1` then lands one byte further in. `ZSTD_generateSequences` on 10 000 identical bytes shows
  the three shapes: greedy `litLength 2, matchLength 9998, rep 1`, lazy `litLength 1,
  matchLength 9999`, btlazy2 `litLength 2, matchLength 9998`. Before, all levels produced the lazy
  shape and levels 4 to 10 lost a byte each;
- the backwards catch-up (`while ((start > anchor) & (start - offset > prefixLowest) && ...)`) has to
  stop above the frame's first data byte. Without the guard the at-offset-1 match at level 5 extended
  back over the leading literal and the frame came out one byte shorter than the reference's.

With the mirror, `row_buf`, `bt_buf` and the LDM's `lowest_index` all floored at
`WINDOW_START_INDEX`, and the search started one byte in on a frame's first block:

| check | before | after |
|---|---|---|
| `datagen -g10000 -P75/-P90/-P100`, levels 1..19 (39 frames) | 21 differ | **0 differ** |
| `aaaaabaaaaabaaaaabaaaaab` at levels 4, 5, 6, 9, 10 | 4 of 5 differ | **0 differ** |
| `corpus/`, 15 files × 8 levels (120 frames) | 0 differ | 0 differ |
| `determinism/basic.sh`, differing lines | 39 | **28** |

The fourteen that remain are all `--long=18` records, out of twenty-four such records (twelve files at
level 1 and level 19). Twelve of the fourteen are byte differences and two are refusals: the one
mebibyte fixture is larger than the 256 KiB window `--long=18` declares, so `--long` is refused there
rather than emitted with a differing frame. The ten that match are `g10000-P100`, `g100000`, `g20000`,
`g30000`, `g50000` at level 1 and `g10000-P100`, `g100000`, `g10000-P50`, `g200000`, `g50000` at level
19. No record of any other level, and no `--fast=1` record, differs.

Checked against the binary from before the window fix as well: both report the same 28 differing
lines, record for record, so the narrow-window work did not move this number.

ZSTD-4.36 then took that 28 to **3**. The twenty-five that closed were the `--long=18` records the
window floor and the missing LDM path were responsible for: the effective window is now the
reference's (`srcLog`, floored at 10, not at 17), every strategy takes the flag, and the flat-window
LDM path was fixed at two points (see `docs/ldm-parity.md`). `compression/verbose-wlog.sh` passes as
well: `--long` on a pipe is accepted and its frame is the reference's.

ZSTD-4.47 took those three to **0**. They were one sequence, at the first byte of the first block the
window truncates; it took three mechanisms to place it correctly, and all three are the reference's,
none is an invention - the tree insertion bounded by its update target rather than by the node's own
position, the optimal parser's `ip += (ip==prefixStart)`, and the insertion cursor reset at a
non-contiguous chunk. `datagen -g500000 -19 --long=18` is now 130 051 bytes on both sides, and the
whole `determinism/basic.sh` is clean. `docs/ldm-parity.md` has the measurements for each.

One difference the change left in place: a match found by the search is coded as a **full** offset
even when its distance equals a repeat offset. `code_offset` already takes `is_rep` from the matcher
rather than re-deriving it from the distance, which is the reference's `offBase` rule, and the frames
above confirm it on the periodic fixture.

## Where `--long` used to differ, and why byte parity there is not a property of the algorithm

The `--long=18` records that headed this section are all closed now - the reference's input buffer is
`window + blockSize`, and the cursor reset and first-byte skip its slides cause are reproduced (see
`docs/ldm-parity.md`). What follows records the measurements that led there, because the reasoning
still governs anything built on top of them: the frame depends on how the CLI feeds the compressor,
so "the reference's frame" is only defined together with an input path.

Same input, same level, same binary, file versus pipe:

| input path | frame |
|---|---|
| `zstd -9 s -o out.zst` | 300 023 bytes, header `28 b5 2f fd a4 ...` |
| `zstd -9 -c < s > out.zst` | 300 023 bytes, header `28 b5 2f fd 04 ...` |

The descriptor byte differs because a pipe has no known content size: `0xa4` has the single-segment
bit set and a four-byte content size, `0x04` has neither. The frame is not the same frame. With
`--long=18` the two paths diverge in **length** as well - at level 9, 301 337 from a file against
300 832 from a pipe - and that gap is larger than everything this port is off by.

So "the frame the reference produces" is only defined together with an input path, and `cli-tests`
uses file paths. That is the path this port is measured against, and that part is exact.

What remains inside the file path is this port's search being **strictly more complete**. The
reference's row-insertion cursor does not reach the end of a block: in its own trace the cursor sits
fifteen to twenty-two positions short at each block boundary, and at some boundaries it resets to the
block start outright, so positions before that point are never inserted into the row table:

```
updateStartIdx=393187, updateEndIdx=393195
updateStartIdx=393218, updateEndIdx=393219    <- 393198..393217 never inserted
```

This port inserts up to the block's `ilimit`, so its table holds candidates the reference's does not.
At the first divergence - level 9, `--long=18`, one mebibyte, position 393 337 - this port's row
holds `393199` and the reference's does not, which yields a seven-byte match at offset 138 where the
reference finds a six-byte match at offset 3223. The reference codes one literal and a six-byte
match; this port codes none and seven bytes. Everything downstream - literal counts per block,
entropy tables, the 301 336 against 301 337 - follows from that one extra candidate.

Two experiments say the difference is not merely a wrong cursor value:

| variant | frame |
|---|---:|
| reference, file input | 301 337 |
| this port, as is | 301 336 |
| reset `next_to_insert` to the block start on **every** block | 301 339 |
| reset on every third block, matching the reference's cadence | 301 336 (unchanged) |

The last row is the informative one: by the time a block boundary arrives this port has already
inserted those positions while searching the previous block, so moving the cursor backwards does not
remove them from the table.

Closing this would mean reproducing two things the codec does not decide on its own - where the
search stops inserting at a block's end, and where the reference's window goes extDict. The second
is an inference from its trace, not something this port has reproduced: what is proven is the weaker
statement that the reference's frame depends on its input path, which is enough to make "the
reference's frame" undefined without one. That reasoning is why the work was left open for several
iterations - and the paragraph below says why it was wrong.

**ZSTD-4.47 settled this, and this port was wrong.** The cursor shortfall above is real, but it is
not the reference losing candidates - it is the reference resetting its insertion cursor to the new
segment's first byte at every non-contiguous chunk, which the same trace shows
(`ms->nextToUpdate = ms->window.dictLimit`, `zstd_compress.c:4789`). This port now does the same, and
with the other two mechanisms of ZSTD-4.47 the level-19 frames became byte-identical rather than
"within 725 bytes". The conclusion that ours was strictly more complete was a conclusion about a
cursor that should never have been ahead; `--long` beyond the window now matches the reference on the
file path at levels 1, 13 and 16-22.


## Benchmark mode

`-b` is `programs/benchzstd.c`. The name list is loaded into one buffer and benchmarked as one set
(`-S` benchmarks each name on its own), `-i#` is the seconds per test with `-i0` one pass, `-e#`
ends a level range, and `-d -b` measures decompression only. Compression is measured per independent
chunk: `-B#` at 32 bytes or more cuts every file at that boundary, and a smaller value leaves a file
whole. In decode-only mode the chunk size is ignored, exactly as `BMK_benchMemAdvanced` ignores it,
so a frame boundary inside a file does not become an independently decoded piece.

The decode-only path is the one the cli-tests exercise, and its three outcomes are the reference's:

| input | outcome |
|---|---|
| `padded.zst raw.zst`, `single.zst -B64` | exit 0; one destination per file, sized from the frame headers |
| `skippables.zst expanding.zst empty.zst` | exit 1, `Error 30 : decompression error ` (a zero-capacity destination) |
| `overflow1.zst overflow2.zst` | exit 1, `Error 32 : decompressed size is too large for local system `, checked before the addition |

The decoded-size walk is `ZSTD_findDecompressedSize`: skippable frames contribute zero, every zstd
frame contributes its declared content size, and a frame without that field is
`Error 32 : Decompressed size cannot be determined: cannot benchmark`. The sum is checked against
`size_t::MAX` before each add, which is why the two overflow fixtures are caught before anything is
allocated.

What is not exact: the *speed figures* and the level-2 progress drawing. The reference loops a timed
function and picks its fastest run; this port does the same shape (`-i0` one pass, a positive `-i`
until the budget is spent), but the compressor is a different implementation, so the MB/s values and
the compressed sizes in `-q` output are this build's. The level-1 line (`-q`), its column layout and
the header are the reference's. Scripts do not compare those columns - the suite runs `-qq`, which
prints nothing - so this is the remaining cosmetic difference, not a behavioural one.
