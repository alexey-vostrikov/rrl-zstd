# CLI parity with zstd 1.6.0

`scripts/cli-parity.sh` runs the reference's own suite (`tests/cli-tests`) against our binary. The
suite is the reference's, unmodified: it is checked out at `~/.cache/rrl-zstd-ref/1.6.0`, and
patching it would defeat the point.

    scripts/cli-parity.sh                 # our release build, the cached 1.6.0 sources
    scripts/cli-parity.sh -z /path/zstd -r /path/1.6.0

Current: **19 of 55 scripts pass**, 36 fail, `file-stat/*` excluded (9 scripts, see below).

The tally moves by a script or two between runs of the *same* binary, because a few scripts depend on
what the previous one left in the scratch directory. So the number alone is not evidence of progress:
a change is measured by running the old binary and the new one in the same session and diffing the two
failure lists. That comparison is what the per-commit notes record.

## Why the script runs one directory at a time

`run.py` runs a whole tree in one pass and aborts the pass when a `setup_once` exits nonzero.
`dictionaries/setup_once` calls `--train`, which this build refuses, so a single-pass run stops
there and everything after it is *unrun*, not *failed* — the tally comes out looking better than
the tree is. Running each directory separately keeps that damage inside the directory that caused
it. An earlier single-pass count of "48 of 64" was measured this way by accident and was wrong.

The per-directory split has a trap of its own, which the script now closes. `run.py` creates
`bin/symlinks/zstd` at every start and dies with `FileExistsError` if the link is already there, so
the second and every later directory exited before running a single script. A crashed run prints no
`FAIL:` line, and counting `FAIL:` lines alone therefore reported those directories as passing:
that produced a "55/55" that was pure artefact while the CLI still refused `--format=gzip`. The
script now clears `bin/symlinks` before each directory and treats a nonzero runner exit as that
whole directory failing. 19/55 is what the tree actually is.

## What fails, by class

| scripts | cause | task |
|---|---|---|
| `compression/*` (11) | flags this CLI refuses because they change the frame: `--adapt` and `--rsyncable` (4.23), `--patch-from` (4.22), `--long`/LDM (4.20), MT (`-T`, `--jobsize`, 4.21); `--no-compress-literals` and `--stream-size` are the honest refusals named below | 4.20–4.24 |
| `file-handling/*` (11) | the reference's source-identity and parent-directory race guards: exact sentences (`zstd: <name> changed while opening -- ignored`), inode/size re-checks, and the `LD_PRELOAD` interposer in `tests/cli-tests/common/*.c` | ZSTD-4.18 |
| `determinism/{basic,multithread}` (2) | md5 of the stream at every level 1..19 and with `--long=18`; the level part already matches - `--long` is what is missing | ZSTD-4.20, 4.21 |
| `dict-builder/*` (3) | `--train` through `dict_builder` | ZSTD-4.14 |
| `progress/*` (2) | the progress meter | ZSTD-4.15 |
| `basic/{list-short-skippable,bench-decompress-multiple}` (2) | `-l` over a skippable frame ahead of the header; `-b` over several files | ZSTD-4.13, ZSTD-4.16 |
| `cltools/{zstdgrep,zstdless}` (2) | the `zstdgrep`/`zstdless` wrappers, which the suite installs next to the binary | ZSTD-4.19 |
| `dictionaries/*` | the runner aborts the directory on its failing `setup_once` (`--train`) | ZSTD-4.14 |
| `compression/golden.sh` (1) | needs `--output-dir-mirror` beside `-rf` and `--target-compressed-block-size` | 4.24 follow-up |

Fixed by the `-r` and pass-through work (`af7d4ba`, `af5c1d2`): `decompression/golden.sh`,
`decompression/pass-through.sh`, `decompression/skippable-overlap.sh`.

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

## What the suite already holds us to

Worth naming, because it is stricter than a hand-written test would be: `-h`, `-H` and `-V` are
compared byte for byte; `basic/args.sh` matches the two error shapes (`Incorrect parameter: <argv>`
followed by the usage block, and `error: missing command argument ` without it); `basic/memlimit*`
matches the suffix grammar and the two failure messages; `basic/output_dir*` matches the
empty-directory refusal and the collision sentence; `zstd-symlinks/zstdcat.sh` matches pass-through.

Since the pass-through work the decompression side matches on more than messages: `-d` picks the
decoder by magic in the reference's order, a skippable frame is walked over, a short input is
`unknown header`, an unknown one is `unsupported format `, and the per-file summary is
`%-20s: %llu bytes ` character for character. Two deliberate differences remain, both named in the
code: xz/lzma is recognised but has no decoder here, and gzip/lz4 need their features enabled at
build time.
