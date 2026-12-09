# Instruction budget by level, and why time is not in this table

Measured with `scripts/ir-parity.sh` on `26bf407` (code-identical to `b2f53e9` after the
ZSTD-1.29.7 revert). Twelve corpus inputs, levels 1, 3, 5, 9, 13. Our net Ir against the
reference built from the same `libzstd.a` in the same image, process baseline subtracted.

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
| 5 | greedy | 1.36x - 2.43x | `README.md` 2.43x |
| 9 | lazy2 | 0.95x - 2.58x | `acl-single-domain-1818` 2.58x |
| 13 | btlazy2 | 0.83x - 2.11x | `random-016k` 2.11x |

`periodic-016k` is below 1.0x at every level: this port is faster than the reference on
strictly periodic input. The two `random` inputs sit between 1.7x and 2.2x, and they are the
ones the reference has the least to do on.

## Where the work actually is

Level 9 on `acl-single-domain-1818` is the largest single remaining target and it is not the
matcher in general - it is one function:

    row_candidate_at     13 744 758   65.94% of a 20 843 458 Ir run
    RowFinder::insert     3 777 543   18.12%
    next_sequence           737 677    3.54%
    count_match_back_at     687 015    3.30%

Two functions, 84%. For scale: all of Huffman on a small frame is 1.72%, and ZSTD-1.29.7
showed a correct change there cannot pay - the numbers are in that task.

## What changed the bands over time

The December 2026 picture was 4x to 6.8x at levels 5 and 9. Between then and now:

- ZSTD-4.36.1 and ZSTD-4.49/4.50/4.51 gave every strategy the reference's segment reset at
  a window slide, which removed a second, larger search on multi-block inputs;
- ZSTD-1.29.11 removed a `format!` that ran on every probe;
- ZSTD-1.29.14 (level 5) took the four-byte pre-check ahead of `count`, tightened the hash
  chain catch-up, and moved the chain's fixed parameters into fields;
- ZSTD-1.29.10 took `read32` from four bounds-checked indices to one checked load, and
  replaced the Huffman weight sort with a counting sort.

Each of those is a commit with its own before/after in its message. Reproduce the table above
with `sh scripts/ir-parity.sh 1 3 5 9 13`.
