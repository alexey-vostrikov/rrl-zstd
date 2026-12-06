# CLI parity with zstd 1.6.0

`scripts/cli-parity.sh` runs the reference's own suite (`tests/cli-tests`) against our binary. The
suite is the reference's, unmodified: it is checked out at `~/.cache/rrl-zstd-ref/1.6.0`, and
patching it would defeat the point.

    scripts/cli-parity.sh                 # our release build, the cached 1.6.0 sources
    scripts/cli-parity.sh -z /path/zstd -r /path/1.6.0

Current: **28 of 55 scripts pass**, 27 fail, `file-stat/*` excluded (9 scripts, see below).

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
whole directory failing. 28/55 is what the tree actually is.

## What fails, by class

| scripts | cause | task |
|---|---|---|
| `compression/*` (11) | flags this CLI refuses because they change the frame: `--adapt` and `--rsyncable` (4.23), `--patch-from` (4.22), `--long`/LDM (4.20), MT (`-T`, `--jobsize`, 4.21), `--format=gzip` (4.24) | 4.20–4.24 |
| `file-handling/*` (12) | the reference's source-identity and parent-directory race guards: exact sentences (`zstd: <name> changed while opening -- ignored`), inode/size re-checks, and the `LD_PRELOAD` interposer in `tests/cli-tests/common/*.c` | ZSTD-4.18 |
| `decompression/{golden,pass-through,skippable-overlap}` (3) | `-l`/`-d` over skippable frames and overlaps, pass-through edge cases | ZSTD-4.19 |
| `determinism/{basic,multithread}` (2) | md5 of the stream at every level 1..19 and with `--long=18`; the level part already matches - `--long` is what is missing | ZSTD-4.20, 4.21 |
| `dict-builder/*` (3) | `--train` through `dict_builder` | ZSTD-4.14 |
| `progress/*` (2) | the progress meter | ZSTD-4.15 |
| `basic/{list-short-skippable,bench-decompress-multiple}` (2) | `-l` over skippable/truncated headers; `-b` over several files | ZSTD-4.13, ZSTD-4.16 |
| `cltools/{zstdgrep,zstdless}` (2) | the `zstdgrep`/`zstdless` wrappers, which the suite installs next to the binary | ZSTD-4.19 |
| `basic/memlimit_alias.sh` (1) | `--memory`'s alias spelling beside a `--long` window | ZSTD-4.24 follow-up |
| `compression/*` (whole directory) | the runner aborts the directory on a failing `setup_once`; the per-script reasons are listed above | 4.20–4.24 |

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
