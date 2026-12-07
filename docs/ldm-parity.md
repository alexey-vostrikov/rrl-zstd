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

## What is left: the last block, and nothing else

Parsing the frame's block headers on both sides settles how much is left. At level 9 with window log
18 over the 512 KiB fixture, our frame and the reference's have **the same five blocks, cut in the
same places**, and the first four are byte-identical:

    block           0        1        2        3        4
    reference   32332     3766    30831    28170    20239
    ours        32332     3766    30831    28170    20209

The blocks are 131072, 16384, 131072, 131072 and 114688 bytes uncompressed - the second one is the
post-block splitter's cut, and both encoders make it. The whole remaining difference, 30 bytes, lives
in the final block, `[409600, 524288)`.

Inside it the divergence is one decision at 454 021, inside the literal segment `[453746, 454063)` of
the LDM stream (whose lists are identical on both sides, verified again for this exact region):

    reference  13 literals 454021..454034, then off=3903 ml=99 -> 454133
    ours       off=84 ml=12  454021..454033, then 1 literal, off=3903 ml=99 -> 454133

The reference's own loop is traced at that point: `LOOP ip=453989 ilimit=454049 iend=454065
off1=84 off2=6535`, and no loop iteration is printed between 453989 and 454164, even though 454 021 is
well inside `ilimit`. So the position is not reached by a fresh iteration: it is consumed inside the
post-store repeat loop (`while (ip < ilimit)` after `_storeSequence`), which runs with `offset_1 = 84`
and does not print. Ours takes a hash match there instead.

That is the question left, and it is one branch of one loop: what the post-store repeat loop does at
454 021 with `off1 = 84` in the reference, and why this crate's path at the same position decides to
search rather than to follow the repeat.

## The mechanism: the reference's sequences there are repeat stores

`ZSTD_compressBlock_lazy_generic` has a repeat loop after every stored sequence that prints nothing
in the `LOOP` trace:

```c
while ( ((ip <= ilimit) & (offset_2>0)) && (MEM_read32(ip) == MEM_read32(ip - offset_2)) ) {
    matchLength = ZSTD_count(ip+4, ip+4-offset_2, iend) + 4;
    offBase = offset_2; offset_2 = offset_1; offset_1 = offBase;   /* swap */
    ZSTD_storeSeq(seqStore, 0, anchor, iend, REPCODE1_TO_OFFBASE, matchLength);
    ip += matchLength; anchor = ip; continue;
}
```

It tests **`offset_2`**, not `offset_1`, and it stores with `REPCODE1_TO_OFFBASE`. So the two
sequences the reference writes at 454 021 and 454 034 are repeat stores: the frame's decoder resolves
them to offsets 6 619 and 3 903, but the encoder never searched for either. That is exactly why no
`LOOP` iteration appears between 453 989 and 454 164 - the position is consumed inside this loop.

Our encoder searches at 454 021 and finds a 12-byte match at offset 84, which means our repeat history
at that point is not the reference's: either `offset_2` differs when the long match ahead is stored, or
the long match's own store rotates the two offsets differently. The LDM path rotates by hand
(`rep[2] = rep[1]; rep[1] = rep[0]; rep[0] = offset`), and the reference's `ZSTD_storeSeq` for a
full-offset sequence does the same three-way shift - so the difference is more likely in what the two
sides carried into the segment than in the rotation itself.

A corollary worth keeping: `seqdecode` prints the *resolved* offset, so a repeat store and a hash match
are indistinguishable in that dump. Any comparison of streams that treats an equal offset as an equal
decision is blind to precisely this class of divergence.

## Why the reference writes thirteen literals: its loop exits on `ilimit`

The store trace of the reference in that segment, with positions in its own index space:

    STORE start=453968 ip=453970 lit=0 offBase=87   ml=21 off1=84   off2=6535
    STORE start=453989 ip=453991 lit=0 offBase=6622 ml=63 off1=6619 off2=84
    STORE start=454164 ip=454166 lit=0 offBase=71891 ml=17 ...

The 63-byte match starts at index 453 989 and advances the cursor to `454 052`. The loop's bound is
`ilimit = iend - 16 = 454 065 - 16 = 454 049`, so `ip = 454 052 > ilimit` and the loop **exits right
there**. The function then returns `iend - anchor = 454 065 - 454 052 = 13` tail literals - exactly the
thirteen bytes this note has been chasing.

So the reference does not decide anything at 454 021: by its own arithmetic the block compressor is
already finished with the segment, and the 13 bytes are the untouched remainder. The sequence after
them is the next LDM long match (offset 3 903, 99 bytes), which is where the two sides agree again.

Ours stores an extra 12-byte repeat there, which means our cursor is 29 bytes behind the reference's
when that 63-byte match is written. The triples `(lit, match, offset)` of the two streams agree up to
and including that match, so a comparison by triple cannot show the shift - only a comparison by
absolute position can. **That is the next measurement**: print the frame position of every store on
both sides and diff by position rather than by sequence index.

A note on the earlier attempt, because it misled twice: the reference's repeat-chase loop prints
`ip` *after* `ip += matchLength`, so its `RCHASE ip=453989 ... ml=21` belongs to the store that began
at 453 968, not to the one at 453 989.
