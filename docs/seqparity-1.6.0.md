# Sequence parity against zstd 1.6.0

How far our encoder's sequence stream is from the reference's, per level, measured with
`scripts/seqparity.sh`. This is the number the parity work is judged by: a frame that decodes
and is close in size can still come from a different set of decisions, and only the stream shows
which.

> **The oracle changed (`ZSTD-1.28.19`).** The table below compares against
> `ZSTD_generateSequences`, and that API does not describe a frame: its collector runs with the
> post-block splitter switched off (`zstd_compress.c`: "Sequence collection not supported when
> block splitting") and merges adjacent sequences. On a 4 MB input at level 5 both encoders now
> write a frame with the same sha256, while `generateSequences` prints 73 477 sequences against
> the 73 493 the frame holds. Every column below is therefore a measurement of a *third* path, not
> of the frame - the numbers are real, but they answer a question the format does not ask. They are
> kept as the historical record of how the middle levels converged, and they are reproducible only
> with `SEQREF=seqlist`.
>
> `seqparity.sh` now compares frames byte for byte against a one-shot reference call, and then
> checks that our encoder's stream matches what its own frame contains. The CLI was not a valid
> base either: it streams, so `ZSTD_optimalBlockSize` ends blocks where the CLI refilled rather than
> where the data said to (250 995 against 250 956 on the same 4 MB input).

## What the columns mean

The comparison is keyed on the byte position a sequence starts at, not on its line number. One
sequence that differs in length shifts every following line, so a line-keyed comparison reports
thousands of differences for a single divergence - on level 13 below, 3 972 "differing lines"
against 227 "differing positions" for the same two streams. Line-keyed counts move with the shift
rather than with the disagreement and are not used here.

| column | meaning |
|---|---|
| `differing` | positions both encoders reached with different `literals / offset / len` |
| `only_ref` | positions the reference emitted and we did not - matches we failed to find |
| `only_ours` | positions we emitted and the reference did not - matches it did not take |
| `first_pos` | the first byte offset at which the two disagreed |

`only_ref` and `only_ours` are separated deliberately. They point at different mechanisms: a match
the reference found and we missed is a defect in search, while a match we took that it passed over
is a difference in policy.

## Measured: log.txt prefix, 400 000 bytes, level by level

Reference: zstd 1.6.0, built by `scripts/ref-build.sh`. Measured after `ZSTD-1.28.2` moved the level
table to `clevels.h`; the "before" column is the same measurement on the 1.4.8 table, kept so the
effect of that change is visible rather than asserted.

| level | ref | ours | differing | only_ref | only_ours | first_pos | differing before |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 6 030 | 6 407 | 1 573 | 796 | 1 176 | 375 | 1 573 |
| 2 | 6 598 | 6 986 | 1 532 | 618 | 1 009 | 375 | 1 532 |
| 3 | 7 241 | 7 241 | 0 | 0 | 0 | - | 897 |
| 4 | 7 254 | 7 254 | 0 | 0 | 0 | - | 909 |
| 5 | 6 888 | 6 737 | 872 | 798 | 649 | 3 247 | 1 001 |
| 6 | 6 064 | 5 791 | 858 | 786 | 516 | 1 462 | 1 443 |
| 7 | 5 869 | 5 634 | 793 | 717 | 485 | 1 462 | 856 |
| 8 | 5 315 | 5 116 | 713 | 735 | 539 | 3 247 | 788 |
| 9 | 5 315 | 5 116 | 713 | 735 | 539 | 3 247 | 713 |
| 10 | 5 081 | 4 885 | 625 | 585 | 392 | 3 247 | 792 |
| 11 | 4 952 | 4 752 | 622 | 565 | 368 | 3 247 | 849 |
| 12 | 4 952 | 4 752 | 622 | 565 | 368 | 3 247 | 652 |
| 13 | 4 783 | 4 780 | 145 | 55 | 55 | 4 034 | 227 |
| 14 | 4 726 | 4 723 | 135 | 56 | 56 | 4 034 | 135 |
| 15 | 4 698 | 4 695 | 132 | 53 | 53 | 4 034 | 132 |

## What the table says

**Levels 3 and 4 agree with the reference exactly** on this input and on the 1 MB prefix: every
sequence at every position, 7 241 and 7 254 of them. Four differences in the double-fast loop
accounted for it, all found by comparing the stream of hash-table *writes* rather than the
sequences: a missing `ip1` registration, the 1.6.0 step rule, the order of the complementary
writes, and a short-match length comparison that was skipped (see "Short against one-ahead" below).

The agreement stops where the window starts to slide. On a 2 MB input both levels diverge first at
byte 1 572 860, which is twelve 128 KiB blocks - the point at which the matcher's window has to
drop history that the reference still holds. That is window management, not the double-fast loop,
and it is the next task rather than a defect of this one.

**The table change moved the middle levels and left the ends alone.** Levels 6, 10 and 11 lost
around 40 % of their differing positions, level 13 nearly 40 %, while levels 1..4 did not move at
all - the fast and double-fast rows are unchanged between the versions - and levels 14 and 15 were
already on their 1.6.0 values.

**The tree levels are nearly there and the chain levels are not.** Levels 13..15 disagree on about
3 % of positions; levels 1..12 on 10 to 22 %. The tree was ported carefully, while levels 1..12 run
a hash chain that 1.6.0 replaced with a row-based match finder for every greedy/lazy/lazy2 row.

**We emit more sequences than the reference at the fast levels.** Level 1: 6 407 against 6 030,
with 1 176 positions only we use. `only_ours` exceeding `only_ref` there is consistent with the
same strategy running at different `hashLog`/`searchLog`, not with a search that misses.

**Levels 5 and 8 through 12 share their first divergence, at offset 3 247.** One position
explaining six levels points at a single mechanism rather than at per-level parameters, and it is
the cheapest thing to chase first.

**Levels 13..15 share theirs, at 4 034**: the reference takes `offset 44, length 5`, we take
`offset 220, length 6`. A longer match at a dearer offset is a policy difference, not a missed
candidate - worth naming so it is not mistaken for a defect.

**We are not uniformly behind on size.** At level 9 on the 8.6 MB log our frame is 490 393 bytes
against the reference's 510 508, and at level 15 478 044 against 484 371. A stream that differs
from the reference's can still be smaller than it; parity and size are separate targets and this
table measures only the first.


## Reproducing

```sh
RRL_ZSTD_REF=~/.cache/rrl-zstd-ref scripts/ref-build.sh   # once
scripts/seqparity.sh 13 /path/to/input.log                # one level
SEQREF=seqlist scripts/seqparity.sh 13 input.log          # plus the advisory stream comparison
```

Exit status carries the verdict, and the three outcomes are never folded together:

```
0   frames identical to the reference and the encoder's stream agrees with its own frame
1   frames differ, or the stream disagrees with its own frame - offset and counts printed
2   not compared: no reference, no input, or a level the reference refused
```

`rc=2` is not a weaker failure than `1`. It means the question was never asked, which is exactly
how two earlier claims of parity in this project went wrong.

## Instrumenting the tables

Three attempts at explaining a 400 KB sequence diff by reading it produced three wrong
explanations. What worked was comparing the stream of writes into the match finder's tables
instead: each write is `(operation, table, position)`, and the operation is named after the line of
C that performs it - `curr`, `ip1`, `curr+2`, `ip-2`, `ip-1`, `rep`. The first position at which the
two streams differ names the missing or extra write directly.

Both sides can be made to emit it:

```sh
# reference: build from a tree with the INS() macro inserted at each table write
INS_TRACE=1 ./seqlist input.bin 3 400000 2>&1 >/dev/null | grep '^INS'

# this crate
INS_TRACE=1 cargo run --release --features instrumentation -p ruzstd --example seqdump -- 3 input.bin
```

Two details cost time here and are worth writing down. The reference's positions are relative to a
`base` that sits two bytes before the input (its first block starts at `curr` 3 for input offset 1),
so the streams align only after subtracting two. And the short and long tables have distinct roles:
a write into one says nothing about the other, so the table column must stay in the comparison.

## Short against one-ahead

The double-fast loop has one place where two candidates compete for the same sequence: when the
short table hits at `ip` and the long table hits one byte further on. `_search_next_long` compares
the two raw lengths and takes the long one only `if (l1len > mLength)`; this port took it whenever
its eight-byte pre-check passed, which discards a longer short match.

On the 400 KB log at level 3 that single comparison was the difference between 69 remaining
divergences and none: at position 5 267 the short table holds a 24-byte candidate at offset 432,
the long table offers 23 bytes at offset 189 one byte on, and the reference keeps the former.

The comparison is made before any backward extension, and the catch-up runs once, on the winner.
Doing it the other way round - extending both and then comparing - gives the same answer here but
is not what the reference does, so it was not kept.

## Tree shape

Sequence parity can fail while every individual decision is right, because the tree the next decision
reads is built by all the previous ones. When that happens, comparing streams is no longer enough:
the node arrays have to be compared directly.

```sh
# the reference, built from the sources in ~/.cache/rrl-zstd-ref
TREEDUMP=/tmp/tree/ref ./seqlist input.bin 15 8600000

# this crate
TREEDUMP=/tmp/tree/our cargo run --release --features instrumentation -p ruzstd --example seqdump -- 15 input.bin
```

Each block writes `<prefix>_b<N>.bin`: two little-endian 32-bit slots per node, smaller then larger.
Two things make the comparison non-trivial and both produce false differences if ignored. The
reference stores `ZSTD_DUBT_UNSORTED_MARK` (the value 1) in a node's odd slot to mark it unsorted,
where this port keeps that state in a side bitmap, so the pair `(ref 1, ours 0)` in an odd slot is not
a divergence. And positions are relative to a `base` two bytes before the input, as above.

This is how the descent's lower bound was found: the arrays agreed through the first 16 blocks and
diverged at node 1325712, which narrowed the search to what differs between block 15 and block 16
rather than to the whole encoder.

## When the sequences match and the frame still does not

Level 19 on the 8 MiB fixture was 17 bytes larger with an *identical* sequence stream: 493 645
sequences on both sides, compared position by position, no divergence. The difference was where the
frame cut those sequences into blocks - our 90 blocks against the reference's 89, and the first
divergence a reference block of 30 596 against our 14 888 + 15 722.

That is the post-block splitter, `ZSTD_deriveBlockSplits`: it prices the first and second half of a
sequence store against the whole and cuts while the halves are cheaper. It prices with
`ZSTD_buildBlockEntropyStats`, and there the strategy decides which Huffman table the estimate is
built from - `HUF_flags_optimalDepth` from `btultra` up, so those levels probe each table depth and
keep the cheapest, while everything below takes the size-based estimate. This crate's estimator took
the estimate at every level.

One chunk of 2 065 literals was the whole difference: the cheap table described itself in 69 bytes
and paid 1 322 for the data, the probed table in 62 and 1 328. Seven bytes of header for six of
data, net one. That byte turned the halves' 30 854 into a tie with the whole's 30 855, and a tie is
not `halves < whole` - the reference kept the block, we split it, and five blocks' worth of
segmentation followed from the first.

The lesson is the same shape as the tree one: a size that matches is not a stream that matches, and a
stream that matches is not a frame that matches. The three have to be compared in that order, and the
last one is the only one the format cares about.

## When the levels are not the levels

Two days of this port were spent chasing a divergence at "level 21" that did not exist. The CLI and
the reference harness were not running the same level.

`zstd -21` is level 19. The reference CLI clamps anything above 19 unless `--ultra` is given, and
prints `Warning : compression level higher than max, reduced to 19.` - this crate copies that
behaviour deliberately, including the sentence. The one-shot harness used as the oracle
(`scripts/reference/oneshot.c`) sets the level through `ZSTD_CCtx_setParameter`, where no such clamp
exists. So `zstd -21` against `oneshot 21` compared level 19 against level 21, and the difference it
reported was entirely the difference between those two rows.

What that produced: a frame 1 496 bytes larger than "the reference", a plausible story about the
seeding pass's window shift, one commit that "fixed" 1 350 of those bytes, and a documented
divergence at levels 21 and 22 that was not there. With `--ultra` on both sides, levels 19, 20, 21
and 22 are byte-identical on both fixtures, and the "fix" measures nothing - it was reverted once the
clamp was found.

The rule that would have caught it: assert that both sides ran what you think they ran, before
believing a difference. A warning on stderr was printed on every one of those runs and discarded,
because the sizes were being read and the text was not. When a comparison disagrees, read the tool's
own output before instrumenting the encoder.

Measured after the clamp was accounted for - `--ultra` for the levels above 19, this crate's CLI
against the one-shot harness, no `--long`:

    512 KiB  levels 1, 3, 5, 9, 12, 13, 15, 16, 17, 18, 19, 20, 21, 22   byte-identical
    8 MiB    levels 1, 3, 5, 9, 12, 13, 15, 16, 17, 18, 19, 20, 21, 22   byte-identical
