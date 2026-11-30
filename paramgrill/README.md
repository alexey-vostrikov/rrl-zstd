# paramgrill

A port of zstd 1.4.8's `tests/paramgrill.c` onto `ruzstd`'s encoder: measure a parameter set and
print the result in the reference's own format, so the two outputs can be compared by a program.

```sh
cargo run --release -p paramgrill -- -Sw16c15h16s2l5t0S2 corpus/acl-single-domain-1818.bin
cargo run --release -p paramgrill -- --zstd=level=1 corpus/*.bin
cargo run --release -p paramgrill -- --zstd=level=1 -P50            # generated 10 MB sample
cargo run --release -p paramgrill -- --zstd=level=1 -s corpus/*.bin  # a line per file, plus a total
cargo run --release -p paramgrill -- --zstd=level=9 -P50 -t1         # stops after a second, says so
cargo run --release -p paramgrill -- --optimize=level=1 --no-seed corpus/acl-single-domain-1818.bin
cargo run --release -p paramgrill -- --optimize=cSpeed=300000000,strict=90 -Sw17S1 corpus/*.bin
cargo run --release -p paramgrill -- -t45 log.txt      # no mode: build a level table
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
| `--optimize=...` | search instead of measure: `compressionSpeed`/`cSpeed`, `decompressionSpeed`/`dSpeed`, `compressionMemory`/`cMem`, `strict`, `maxTries`/`tries`, `memoLimitLog`/`memLog`, `level`, `speedForRatio` |
| `--no-seed` | seed the search from level 1 only |
| `--display=` | print only the named columns, both spellings per parameter (`wlog`/`windowLog`), `cParams` for the seven parameters proper; a partial row skips the parse-back check |
| *(no mode)* | with no `-S`, no `--zstd=` and no `--optimize`: build the level table, as `BMK_generate_cLevelTable` does. `-t#` bounds the search, `-T#` sets the level-1 floor |
| `-s` | one job per file; without it all files are one buffer, as the reference does |

Not ported yet: `-D`/dictionaries, the `-P100` sparse branch (refused with a reason rather than
approximated), and levels 10..22 of the table, which need `btopt`/`btultra`/`btultra2`.

## The search

`--optimize` reads the reference's own key names, in both spellings, and its structure:

* **seeds** - each level's row with whatever `-S` fixed laid over it (`--no-seed`: level 1 only);
* **climb** - one step up and down on each parameter the caller did not fix, until a pass brings no
  improvement;
* **strategy swap** - the winner of one strategy seeds the search over the others;
* **memo** - results are keyed by the *effective* parameter set, so two reference numbers our window
  quantises to the same block count are one measurement; `memoLimitLog` caps the table;
* **redundant sets are not measured** - a window wider than the data, a chain longer than the
  window, a hash table wider than the window plus one, or a set over the memory limit.

### Reproducibility

The search is a function of its seeds and its generator, with one exception that is stated rather
than hidden: **a speed target taken from a measurement**. On this machine the same parameter set
measured 393 and 733 MB/s in two consecutive processes, so any decision that compares a measured
speed with a threshold - `level=N`'s floor, or an explicit `cSpeed=` - can land differently between
runs. Measured on `corpus/acl-single-domain-1818.bin`:

| target | result |
|---|---|
| `--optimize=tries=2 --no-seed -Sw17S1` | same winner, same 65 measurements, three runs |
| `--optimize=tries=2 --no-seed` | same winner, same 18 measurements, three runs |
| `--optimize=level=1 --no-seed` | R=29.809 every time, the parameter set differs between runs |

The winner is chosen by frame size, and a tie keeps the incumbent. The reference breaks ties by
speed, which is what makes its own winner machine-dependent; sizes are exact integers, so the
tie-break costs nothing but the preference for a faster set at equal size.

### Against the default level

`--optimize=level=1 --no-seed` on `corpus/acl-single-domain-1818.bin`: 2 198 bytes against level 1's
2 203, at 771 MB/s against level 1's 388 MB/s measured in the same run (R:29.809 against R:29.741).
`tries=1` measures 18 sets against the default's 67; `memLog=2` measures 78, the table being too
small to reuse anything. A target nobody can reach (`cSpeed=10000000000`) exits non-zero and names
the constraint that failed and by how much.

## The level table

With no `-S`, `--zstd=` or `--optimize` the binary builds a level table: it measures configurations
and hands each to the highest level whose speed and memory ceilings it satisfies, keeping a
different one only when it is within `2/level` percent of the frame size. The output is the
reference's own table format, seven columns and all, and every row is parsed back before it is
printed.

Two facts about it are stated rather than left to be discovered:

* **The ladder is anchored to a measured speed.** Level 1 takes `-T#` or 31/32 of its own measured
  speed; each level above it is 49/64 of the one below. Nine levels are eight 23 % steps, which cover
  8.5x of speed - while this encoder's strategies span about 50x, so everything below the level-9
  floor cannot claim any level and the deep levels end up with one shared row. The binary says so:
  `levels 3..9 share a row: no configuration was found between their speed floors`.
* **Levels 10..22 are not generated.** No default rows and no optimal parsers; the output ends with
  a comment that no parser will mistake for a row.

`docs/cparams-table-comparison.md` has the comparison against the reference's own table on the same
file, row by row, with each difference and its reason.

## What it says about itself, on every run

Before measuring, the binary prints the mapping between the reference's eight parameters and what
this build has, one line each, with a status: **exact**, **translated** (the number arrives in
another spelling), **partial** (a strategy or a range restricts where it applies), or **skipped**
(nothing here reads it). Two are skipped - `targetLength` and `forceAttachDict` - and three of the
reference's nine strategies are absent, so a run that stayed quiet about either would be a run whose
row looks complete and is not.

A parameter the caller names that the chosen strategy cannot read is printed in the row and called
out on stderr: `-Sh20l5S5` says `hashLog=20 (hlog) does not affect the output: strategy 5
(ZSTD_lazy2) does not read it`. Refusing the set outright would reject what the reference accepts;
silence would let a reader believe the number counted.

The table lives in `paramgrill/src/mapping.rs` and is the same table the epic records - one place of
truth, checked by a test that every reference parameter has a row.

## What is not the reference's, and is said so

* **Speed.** Our row's speed column is measured by this binary, not by `benchfn.c`: one warm
  compressor, one untimed pass, five repetitions, median. The ratio column is exact and comparable;
  the speeds are comparable in method, not in numbers - the matchers differ. The untimed pass is
  there because the first compression in a process runs cold and moved the same set by 2x.
* **Window.** The matcher keeps the window in 128 KiB blocks, so `wlog` below 17 is quantised up
  and above 21 is capped. A translation that had to change a number says so on stderr, and the
  search stores the effective value rather than the one it asked for.
* **Memory.** `cMem` is compared against this crate's own estimate (window blocks, hash tables,
  one block of scratch), not `ZSTD_estimateCStreamSize_usingCParams`, which has no counterpart here.
* **`tlen`.** Carried and printed, not read: only the optimal parser and the reference's fast-loop
  step use it, and neither is here.
* **`chainLog`/`searchLog`.** `chain_depth = (1 << slog) - 1` is our spelling of the reference's
  probe count; the printed row keeps the reference's own number.

## Guarantees the binary checks on itself

Every printed row is parsed back with the same parser that reads the reference's output; a row that
does not round-trip stops the program instead of printing. Compressed sizes are compared across
repetitions (a size that drifts is an encoder defect, not noise), and every frame is decompressed
and compared with its input. A search that finds nothing that satisfies the target prints its best
candidate, the constraint it failed and the margin, and exits non-zero - "best of what failed" is
never returned as a winner.
