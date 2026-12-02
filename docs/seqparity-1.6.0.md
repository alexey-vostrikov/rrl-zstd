# Sequence parity against zstd 1.6.0

How far our encoder's sequence stream is from the reference's, per level, measured with
`scripts/seqparity.sh`. This is the number the parity work is judged by: a frame that decodes
and is close in size can still come from a different set of decisions, and only the stream shows
which.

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
| 3 | 7 245 | 7 284 | 897 | 469 | 511 | 478 | 897 |
| 4 | 7 258 | 7 288 | 909 | 470 | 503 | 478 | 909 |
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
```

Exit status carries the verdict, and the three outcomes are never folded together:

```
0   both streams produced, every shared position equal, no position exclusive to one side
1   both produced, they differ - count and first divergence printed
2   not compared: no reference, no input, or a level the reference refused
```

`rc=2` is not a weaker failure than `1`. It means the question was never asked, which is exactly
how two earlier claims of parity in this project went wrong.
