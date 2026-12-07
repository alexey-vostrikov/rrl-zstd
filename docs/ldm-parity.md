# `--long`: what matches, and where it stops matching

`--long[=N]` in the reference does three things (`zstdcli.c:1155`): it sets `windowLog`, it sets
`ldmFlag`, and it raises the level ceiling as `--ultra` does. This crate implements the first two
for the strategies whose block compressor can be cut around a long match - `greedy`, `lazy`,
`lazy2`, `btlazy2` - and refuses the rest by name (`fast`, `dfast`, and the optimal parsers from
`btopt` up). The refusals are recorded in `docs/cli-parity.md`; this note is about the part that
does run.

## The oracle has to be one-shot, and it has to have `--long` too

Comparing our CLI with `programs/zstd` measures two things at once, because the reference CLI
streams and ends blocks where it refilled. On the 512 KiB Python fixture the two CLIs disagree by
55 bytes at level 5 and 49 at level 9 **without `--long` at all** - and against the one-shot
reference the same inputs are byte-identical:

    level 5   our CLI 120 541   programs/zstd 120 596   oneshot 120 541   identical
    level 9   our CLI 114 480   programs/zstd 114 529   oneshot 114 480   identical

So `scripts/reference/oneshot.c` takes an optional window log and sets `ZSTD_c_windowLog` plus
`ZSTD_c_enableLongDistanceMatching`, which is the same pair the CLI sets. Every number below comes
from that call against `ruzstd`'s `FrameCompressor`, the shape both sides share.

## The finder is exact

`ZSTD_ldm_generateSequences` produces a list of `(literals, match length, offset)` per 128 KiB
block, before any entropy coding. `ruzstd`'s `ldmseq` example prints our list and
`scripts/reference/ldmseq.c` prints the reference's, in the same three columns and with the same
running position. With `--long=18`:

| input | level | sequences | lists |
|---|---|---|---|
| 512 KiB Python corpus | 5 | 343 | identical |
| 512 KiB Python corpus | 9 | 343 | identical |
| 8 MiB Python corpus | 5 | 3 573 | identical |
| 8 MiB Python corpus | 9 | 3 572 | identical |

The bound the backward count needs is the window's low limit, not the current block's `anchor`; the
equality above certifies that bound and nothing else.

## The window does not only move the window

The frames differed, and the first cause was not in the matcher at all. `--long=N` sets
`windowLog` by hand, and the reference **re-runs `ZSTD_adjustCParams_internal` afterwards**, whose
second half shrinks the tables to the window it now sees: `hashLog` to at most `windowLog + 1`, and
`chainLog` so that the strategy's `cycleLog` stays within the window. This crate set the window and
left the tables at the size the level's row had asked for.

Measured at level 9 over 512 KiB: the row's `hashLog` is 20, the reference under `--long=18` reports
`rowHashLog` 15 with `rowLog` 4, i.e. a table of 19 bits - one bit narrower. A row of a one-bit-wider
table keeps different entries alive, and the difference is visible in the frame: at input 34 112 this
crate returned a six-byte match at offset 19 080 (source 15 032) where the reference returns five at
5 676 (source 28 438). Both are real matches; only one of them is in a table the reference built.

With the clamp (`CompressionParameters::with_window_log`, applied by `set_long_distance_matching`),
difference from the reference's size:

| input | level | ours | reference | difference | before |
|---|---|---|---|---|---|
| 512 KiB | 5 | 121 162 | 121 193 | −31 | −31 |
| 512 KiB | 9 | 115 337 | 115 367 | −30 | −56 |
| 8 MiB | 5 | 1 756 789 | 1 757 458 | −669 | −1 695 |
| 8 MiB | 9 | 1 663 871 | 1 664 323 | −452 | −2 764 |

Without `--long` nothing moves, which is the check that the clamp is where it belongs: level 9 on
both fixtures is still byte-identical to the reference.

## What closed the last block: the repeat chase's bound

The 30 bytes that this note spent several commits circling came from one bound. `ZSTD_ldm_blockCompress`
hands the block compressor `(src, srcSize)` once per literal segment, so inside the LDM path the
reference's `iend` is the segment's end and `ilimit = iend - 16`. The post-store repeat chase in this
port measured `remaining` from `entry.data.len()`, the whole block, and therefore kept chasing past the
segment.

Positional traces - the reference's `ZSTD_storeSeq` with the source as base, ours cumulative over
`seqdump` - agree store for store up to the long match at 453 987 and then split:

    reference  (453987, lit=0, off=6619, ml=63)  -> next store at 454050, 13 literals
    ours       (453987, lit=0, off=6619, ml=63)  -> store at 454050, off=84, ml=12

454 050 is where that match ends, in a segment ending at 454 063; the reference's `ilimit` is 454 047,
so its loop has already returned and those 13 bytes are tail literals. Ours converted them into a
sequence.

Frames against the one-shot reference at window log 18, after `b508468`:

| input | L5 | L6 | L7 | L9 | L12 |
|---|---|---|---|---|---|
| 512 KiB | identical | identical | identical | identical | identical |
| 8 MiB | identical | identical | identical | -46 | -42 |

## Two methods that were wrong, and why

- **Sequence-index diffing cannot see this class of divergence.** The `(literals, match, offset)`
  triples of the two streams agree through the long match, so a comparison by index reports the first
  difference one sequence later and at the wrong position. Only a comparison by absolute position
  shows a store the other side never made.
- **A `ZSTD_storeSeq`-only dump is missing the tail literals.** They are counted with
  `ZSTD_storeLastLiterals` and never become a sequence: the dump summed to 524 259 on a 524 288-byte
  input, and that 29-byte hole is precisely the difference being chased. Both dumps now add the tails,
  and both sum to the input size - which is the check that the instrument is not itself wrong.

## What is left

The levels that search a binary tree: 512 KiB L13 (+33) and L15 (-42), 8 MiB L9 (-46), L12 (-42),
L13 (+63 548) and L15 (+71 014). The large L13/L15 gaps predate this work and are a different
question from the long matcher - the LDM list there is identical too, and the divergence is in the
tree's own search.
