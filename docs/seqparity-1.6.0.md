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

Reference: zstd 1.6.0, built by `scripts/ref-build.sh`.

| level | ref | ours | differing | only_ref | only_ours | first_pos |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 6 030 | 6 407 | 1 573 | 796 | 1 176 | 375 |
| 2 | 6 598 | 6 986 | 1 532 | 618 | 1 009 | 375 |
| 3 | 7 245 | 7 284 | 897 | 469 | 511 | 478 |
| 4 | 7 258 | 7 288 | 909 | 470 | 503 | 478 |
| 5 | 6 888 | 6 842 | 1 001 | 855 | 811 | 3 247 |
| 6 | 6 064 | 6 737 | 1 443 | 981 | 1 657 | 1 705 |
| 7 | 5 869 | 5 791 | 856 | 686 | 611 | 1 462 |
| 8 | 5 315 | 5 249 | 788 | 684 | 621 | 2 001 |
| 9 | 5 315 | 5 116 | 713 | 735 | 539 | 3 247 |
| 10 | 5 081 | 5 116 | 792 | 722 | 760 | 3 247 |
| 11 | 4 952 | 5 116 | 849 | 700 | 867 | 3 247 |
| 12 | 4 952 | 4 885 | 652 | 522 | 458 | 3 247 |
| 13 | 4 783 | 4 723 | 227 | 163 | 106 | 4 034 |
| 14 | 4 726 | 4 723 | 135 | 56 | 56 | 4 034 |
| 15 | 4 698 | 4 695 | 132 | 53 | 53 | 4 034 |

## What the table says

**The tree levels are nearly there and the chain levels are not.** Levels 13..15 disagree on about
3 % of positions; levels 1..12 on 10 to 25 %. That is the expected shape given the history: the
`btlazy2` binary tree was ported carefully, while levels 1..12 still run a hash chain that
1.6.0 replaced with a row-based match finder for every greedy/lazy/lazy2 row.

**We emit more sequences than the reference at the fast levels.** Level 1: 6 407 against 6 030,
with 1 176 positions only we use. `only_ours` exceeding `only_ref` there is consistent with the
same strategy running at different `hashLog`/`searchLog`, not with a search that misses.

**Levels 9 through 12 and level 5 share their first divergence, at offset 3 247.** One position
explaining four levels points at a single mechanism rather than at per-level parameters, and it is
the cheapest thing to chase first.

**Levels 13..15 share theirs, at 4 034**: the reference takes `offset 44, length 5`, we take
`offset 220, length 6`. A longer match at a dearer offset is a policy difference, not a missed
candidate - worth naming so it is not mistaken for a defect.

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
