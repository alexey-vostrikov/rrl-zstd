# Instruction budget by level, and why time is not in this table

Measured with `scripts/ir-parity.sh`: levels 1, 3, 5 and 13 at `26bf407`, level 9 re-measured
at `53ce582` after ZSTD-1.29.15. Twelve corpus inputs; our net Ir against the reference built
from the same `libzstd.a` in the same image, process baseline subtracted.

## Why instructions and not time

The same binary measured the same input at 79 to 112 ms across fifteen consecutive runs on
this machine, and one cell of `bench-acl.sh` produced 3.85x, 4.34x and 5.00x in three runs of
unchanged code. Instruction counts are identical on every run, so every conclusion below is
about Ir. Time appears nowhere: a number that moves by 30% while the code does not change
cannot rank anything.

The baseline subtraction matters too: `framedump` pays about 485 000 Ir of process start-up
and `oneshot-c` about 208 000, so dividing full totals mixes two different quantities. The
script subtracts each side's own one-byte run.

## Bands

| level | strategy | range | worst cell |
|---|---|---|---|
| 1 | fast | 0.43x - 2.33x | `acl-foreign-domains-111` 2.33x |
| 3 | dfast | 0.57x - 2.37x | `acl-foreign-domains-111` 2.37x |
| 5 | greedy | 1.30x - 2.33x | `README.md` 2.33x |
| 9 | lazy2 | 0.96x - 2.19x | `acl-single-domain-111` 2.19x |
| 13 | btlazy2 | 0.83x - 2.11x | `random-016k` 2.11x |

`periodic-016k` is below 1.0x at every level: this port is faster than the reference on
strictly periodic input. The two `random` inputs sit between 1.7x and 2.2x, and they are the
ones the reference has the least to do on.

## Where the work actually is

Level 9 used to be dominated by one function. ZSTD-1.29.15 gave the row finder the
reference's own gates and the picture moved: on `acl-single-domain-1818` a level 9 run went
from 20 842 703 to 11 604 314 Ir (-44%), and the level 9 band closed from 2.58x to 2.19x.
The row path is no longer the largest target; the widest remaining band is level 3 at 2.37x
on `acl-foreign-domains-111`, then level 5 at 2.33x on `README.md` after ZSTD-1.29.16
(`docs/hc-l5.md`).

For scale of what is *not* worth optimising: all of Huffman on a small frame is 1.72% of its
run, and ZSTD-1.29.7 showed a correct change there cannot pay - the numbers are in that task.

## Reading two `ir-parity` tables against each other

`scripts/ir-parity.sh` subtracts a per-level baseline taken from the same binary on a
one-byte input. That makes two tables built from **different binaries** non-comparable at the
small end: the same code change showed +378 Ir on nine level 9 cells when the tables were
diffed, while a direct A/B of the two binaries on the same inputs showed -12, -125 and -9.2 M.
A constant delta across inputs of different sizes is a baseline shift, never real work. To
decide whether a cell regressed, run both binaries on that input and compare raw totals.

## What changed the bands over time

The December 2026 picture was 4x to 6.8x at levels 5 and 9. Between then and now:

- ZSTD-4.36.1 and ZSTD-4.49/4.50/4.51 gave every strategy the reference's segment reset at
  a window slide, which removed a second, larger search on multi-block inputs;
- ZSTD-1.29.11 removed a `format!` that ran on every probe;
- ZSTD-1.29.14 (level 5) took the four-byte pre-check ahead of `count`, tightened the hash
  chain catch-up, and moved the chain's fixed parameters into fields;
- ZSTD-1.29.10 took `read32` from four bounds-checked indices to one checked load, and
  replaced the Huffman weight sort with a counting sort;
- ZSTD-1.29.15 (level 9) gave the row finder the reference's four-byte gate before counting,
  its `ml` tracking from `4 - 1`, eight-at-a-time tag comparison, an inlined row insert, and
  the reference's own `assert` instead of a runtime skip.

Each of those is a commit with its own before/after in its message. Reproduce the table above
with `sh scripts/ir-parity.sh 1 3 5 9 13`.
