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

## The corpus is twelve files, and all of them fit in one block

Every band in this document comes from `corpus/`: twelve files of at most 65 520 bytes. One block
is 128 KiB, so the multi-block paths - the window slide, the segment reset, the catch-up insert, a
job of the MT layout - never run under measurement. The bands therefore describe a single-block
encoder and nothing else. `RRL_INPUTS` points the same gate at another set.

Measured at level 1 on generated inputs (`.ir-large/`, git-ignored):

| input | ours | reference | x |
|---|---:|---:|---:|
| corpus, worst cell | | | 2.37 |
| datagen 1 MiB | 93 820 392 | 34 248 193 | 2.74 |
| datagen 8 MiB | 759 558 667 | 273 182 029 | 2.78 |
| periodic 1 MiB | 10 220 660 | 2 638 639 | 3.87 |
| text 1 MiB (README x180) | 6 053 504 | 2 602 252 | 2.33 |
| 1 MiB of `/dev/urandom` | 9 389 217 | 5 000 427 | 1.88 |

So the corpus understated the gap rather than overstating it.

The periodic axis used to be the sharp finding, because the sign reversed with size. After the
RLE check was fixed (next section) the same axis reads:

| size | ours | reference | x |
|---|---:|---:|---:|
| 16 KiB | 70 595 | 174 148 | 0.41 |
| 64 KiB | 277 559 | 172 745 | 1.61 |
| 128 KiB | 485 359 | 298 889 | 1.62 |
| 256 KiB | 1 204 231 | 661 914 | 1.82 |
| 512 KiB | 2 576 854 | 1 320 804 | 1.95 |
| 1 MiB | 5 322 391 | 2 638 639 | 2.02 |

The step from 128 KiB to 256 KiB - the first block boundary - was 1.75x and is now 1.12x; the
per-byte cost no longer grows with the block count. `periodic-016k.bin` in the corpus reads 0.43x,
and that number is true for 16 KiB only.

### The RLE check was a byte loop

`ZSTD_isRLE` runs after a block is encoded, but before it is written, and only when the compressed
size is below `rleMaxLength` (25) - which includes the zero the reference returns for a block it
will store raw. The frame's first block is exempt (`!zc->isFirstBlock`), so a periodic input pays
the check on every block after the first, over the **whole** block.

This port asked the question one byte at a time through an iterator. On strictly periodic data
every such block compresses to fewer than 25 bytes, so the scan ran on every later block: 1.39 M Ir
per 128 KiB block at level 1. That is exactly why 16 KiB, 64 KiB and 128 KiB (one block) looked
fast and 256 KiB jumped: the second block was the first one to be scanned.

`is_rle` now compares eight bytes per turn, the same test as the reference's four `size_t` words.
Level 1, net Ir:

| input | before | after | ratio before -> after |
|---|---:|---:|---:|
| per-256K | 1 875 135 | 1 204 231 | 2.83x -> 1.82x |
| per-512K | 4 657 103 | 2 576 854 | 3.53x -> 1.95x |
| periodic-1M | 10 220 656 | 5 322 391 | 3.87x -> 2.02x |

Raw `PROGRAM TOTALS` of the two binaries on the same input:

| input | before | after |
|---|---:|---:|
| per-256K | 2 337 466 | 1 666 249 |
| per-512K | 5 119 097 | 3 038 872 |
| periodic-1M | 10 682 487 | 5 784 246 |

The answer and every frame are unchanged. `datagen-1M`, `datagen-8M`, `urandom-1M` and `text-1M`
do not take the RLE branch on their blocks, and their raw totals are unchanged (+0) as well. On
all 60 corpus cells (12 files at levels 1, 3, 5, 9, 13) the old and new binaries report identical
raw totals, because a corpus file fits in one block and the first block is never RLE. Two rows of
that A/B, both on the same input: `acl-single-domain-1818.bin` at level 1 is 2 037 472 against
2 037 472, and `README.md` at level 13 is 8 150 473 against 8 150 473.

High entropy is *not* the problem, which is worth stating because it is the natural expectation: an
incompressible megabyte is 1.88x against 2.21x for a kilobyte of the same kind, and a megabyte of
repeated README is 1.25x at level 5 against 2.31x for 5 953 bytes of it.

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
