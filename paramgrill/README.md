# paramgrill

A port of zstd 1.4.8's `tests/paramgrill.c` onto `ruzstd`'s encoder: measure a parameter set and
print the result in the reference's own format, so the two outputs can be compared by a program.

```sh
cargo run --release -p paramgrill -- -Sw16c15h16s2l5t0S2 corpus/acl-single-domain-1818.bin
cargo run --release -p paramgrill -- --zstd=level=1 corpus/*.bin
cargo run --release -p paramgrill -- --zstd=level=1 -P50            # generated 10 MB sample
cargo run --release -p paramgrill -- --zstd=level=1 -s corpus/*.bin  # a line per file, plus a total
cargo run --release -p paramgrill -- --zstd=level=9 -P50 -t1         # stops after a second, says so
```

## What is ported

| flag | behaviour |
|---|---|
| `-S<params>` | `w<c> h<s> l<t> S` in any order; unset values fill with the reference's `mintable` only when printing |
| `--zstd=...` | `level=N`, or `wlog=..,clog=..,hlog=..,slog=..,mml=..,tlen=..,strat=..` |
| `-B#` | cut the input into blocks of `#` bytes; each block is its own frame, so the sizes grow |
| `-P#` | with no file: a generated sample of `#`% compressibility, byte-identical to `RDG_genBuffer` |
| `-t#` | stop after `#` seconds; an incomplete row says how many runs it rests on |
| `-T#` | level-1 target speed: recorded, not used (it feeds the level table, `ZSTD-3.5`) |
| `-s` | one job per file; without it all files are one buffer, as the reference does |

Not ported yet: `--optimize` and the level table (`ZSTD-3.4`, `ZSTD-3.5`), `-D`/dictionaries,
`--no-seed`, the `-P100` sparse branch (refused with a reason rather than approximated).

## What is not the reference's, and is said so

* **Speed.** Our row's speed column is measured by this binary, not by `benchfn.c`: one warm
  compressor, five repetitions, median. The ratio column is exact and comparable; the speeds are
  comparable in method, not in numbers - the matchers differ.
* **Window.** The matcher keeps the window in 128 KiB blocks, so `wlog` below 17 is quantised up
  and above 21 is capped. A translation that had to change a number says so on stderr.
* **`tlen`.** Carried and printed, not read: only the optimal parser and the reference's fast-loop
  step use it, and neither is here.
* **`chainLog`/`searchLog`.** `chain_depth = (1 << slog) - 1` is our spelling of the reference's
  probe count; the printed row keeps the reference's own number.

## Guarantees the binary checks on itself

Every printed row is parsed back with the same parser that reads the reference's output; a row that
does not round-trip stops the program instead of printing. Compressed sizes are compared across
repetitions (a size that drifts is an encoder defect, not noise), and every frame is decompressed
and compared with its input.
