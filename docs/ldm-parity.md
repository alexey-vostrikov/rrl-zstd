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

## What is left, on the 512 KiB fixture at level 9

The streams agree up to input 454 052 - they disagreed at 34 112 before - and there the shapes
differ:

    reference  lit=13  off= 3903  ml=99
    ours       lit= 0  rep=1      ml=12   then lit=1 off=3903 ml=99

Both then continue identically, so the whole difference is twelve bytes.

The reference does not search that region at all. Its lazy loop at input 453 989 runs with
`ilimit = iend - 16` (the row path's `iend - 8 - ZSTD_ROW_HASH_CACHE_SIZE`), `iend = 454 065`, so
after the 63-byte match that ends at 454 052 the loop exits and the last thirteen bytes become tail
literals. Traced, not inferred:

    LOOP ip=453968 ilimit=454049 iend=454065 anchor=453968 off1=6535 off2=6534
    LOOP ip=453989 ilimit=454049 iend=454065 anchor=453989 off1=84  off2=6535
    LOOP ip=454164 ilimit=454964 iend=454980 anchor=454164 off1=3903 off2=6619

Ours searches there, which means our bound is not 454 065: with a trace on the search loop the same
position reports `block_end=64827` (`seg=Some(64827)`, i.e. 457 043 in frame coordinates) on one pass
and `70464` on another, neither of which is the reference's segment end.

That is the next question, and it is narrower than it looks: our LDM *list* was verified identical to
the reference's on this fixture, yet the segment end the encoder uses differs from the one the
harness prints. Either the encoder feeds `ZSTD_ldm_generateSequences` different block boundaries than
the harness does, or the anchor the sequence's `litLength` is measured from differs. Comparing
`ruzstd`'s `ldmseq` output with what the encoder's own run reports for this block settles it.

A pitfall worth recording, because it cost time twice: `suffix_idx` and `block_end` are **indices into
the current block**, not frame positions. A diagnostic keyed on a frame offset prints nothing and
reads as "the search never happens".

