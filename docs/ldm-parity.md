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

## Where the frames stand

At window log 18, against the one-shot reference, after the four segment-bound fixes:

| input | levels 5, 6, 7, 9, 12 | levels 13, 14, 15 |
|---|---|---|
| 512 KiB | byte-identical | byte-identical |
| 8 MiB | byte-identical | refused, not written |

Without `--long` every one of those level and size pairs is byte-identical, which is the check that
none of the fixes touched the ordinary path: `block_end()` equals the block's own end when no LDM
segment is active.

## The bound was wrong in three places, not one

`ZSTD_ldm_blockCompress` hands its block compressor `(src, srcSize)` once per literal segment, so
inside the LDM path the reference's `iend` - and therefore its `ilimit = iend - 16` - is measured from
the segment. Three sites here measured from the block instead:

| site | symptom |
|---|---|
| the post-store repeat chase | a 12-byte repeat the reference never writes, 13 tail literals lost, 30 bytes |
| the depth-1/depth-2 lookahead | a 13-byte match at a position the reference never searches |
| `BtTree::best_match` | levels 13 to 15 produced a **corrupt** frame: a block decoding to 131 093 bytes against a maximum of 131 072 |

The first two are byte differences; the third is a wrong file. It was there before any of this work
and it is the reason `--long` is now refused for `btlazy2` once the tree's buffer is trimmed, i.e. past
two windows - below that the path is exact, above it the tree drops its front and the long-match
sequences built from it stop describing the input.

## Instruments, and the two that were lying

A comparison needs absolute positions and complete coverage, and both were missing:

- `seqdecode` reported no positions, so a caller reconstructed them by summing `literal + match` - a
  sum that drifts behind the true position by every block's tail literals (595 bytes over 87 blocks on
  the 8 MiB fixture, larger than any divergence being hunted).
- tail literals were not recorded at all, so the dump summed to 524 259 on a 524 288-byte input. That
  29-byte hole was the divergence itself.
- a diff by sequence index cannot show a store the other side never made: the triples agree through
  it. Only a diff by position can.
- `RCHASE ip=...` in the reference's own trace prints the cursor *after* `ip += matchLength`, so it
  belongs to the store that began earlier. Reading it as the current position moves every conclusion
  by one sequence.

`seqdecode` now records positions and tails behind `SEQ_POS`, and both dumps sum exactly to the input
size - the check that the instrument describes the whole frame rather than most of it.

## What is left for this task

Not the long matcher: the LDM sequence lists are identical to the reference's, verified block by block
and again after every fix here. What remains is the tree's behaviour across a buffer trim, which is
also the reason levels 13 to 15 refuse above two windows. That is a separate task from `--long`.

## Acceptance, against the criteria the task set

| criterion | state |
|---|---|
| `--long=18` on 8 MiB, byte-identical at levels 1, 3, 9, 19 | 5, 6, 7, 9, 12 identical; 1 and 3 are `fast`/`dfast` and refused; 19 is `btultra2` and refused |
| `determinism/basic.sh`, `determinism/multithread.sh` | still red: `basic.sh` compares md5s across the reference's chunking, which needs its streaming loop; `multithread.sh` needs multithreading |
| `compression/long-distance-matcher.sh` | still red: the fixture is 64 KiB, where the default level is 3 = `dfast` |
| window above 2 MiB recorded rather than glossed over | done: the cap is 27 blocks-worth and the source clamp matches the reference's |

The two red scripts are not long-matcher failures. `long-distance-matcher.sh` and the level-1/3 half of
the first criterion need `fast` and `dfast` to be driven over a literal segment the way
`ZSTD_ldm_blockCompress` drives them - the reference supports both, this port refuses them because its
fast and dfast passes walk a whole block and cannot be cut. That is the next task, and it is a porting
job of its own rather than a bound.

## `fast` and `dfast`: implemented, measured, and still refused

The two strategies `--long` still refuses can be driven over a literal segment, and an afternoon of
doing it established both how and why it is not ready.

**How.** `ZSTD_ldm_blockCompress` calls the block compressor once per literal segment, and
`ZSTD_compressBlock_doubleFast_generic(ms, seqStore, rep, src, srcSize)` derives everything from that
pair: `iend`, `ilimit = iend - 8`, and `prefixLowestIndex = getLowestPrefixIndex(ms, endIndex,
windowLog)` with `endIndex` the segment's end. Two things follow, neither visible from the algorithm's
description:

- the pass needs an explicit `(start, end)`, not the block. A version taking the block's end produced a
  frame whose checksum did not match its own input, because a match ran past the segment.
- the tables must be filled ahead of each segment: `ZSTD_ldm_fillFastTables` runs
  `ZSTD_fillDoubleHashTable(..., ZSTD_dtlm_fast)`, which walks the range in **steps of three** and
  writes the short table at the step and the long table at the step too - the two extra positions are
  only loaded for dictionaries. It does *not* advance `nextToUpdate`; only
  `ZSTD_ldm_limitTableUpdate` moves that cursor.

With both in place, level 3 over the 64 KiB `datagen` fixture is byte-identical to the reference CLI
(21 075 bytes), which is what `compression/long-distance-matcher.sh` and the level-1/3 half of the
acceptance criterion need.

**Why it is still refused.** On the larger fixtures the frames stay structurally valid but differ by
+461 bytes (512 KiB) and +10 678 (8 MiB), and the first divergence is a coding decision, not a search:
at frame position 369 the reference stores `offBase = 1`, i.e. repeat offset 1, while this port stores
`offBase = 53`, i.e. the literal offset 50. Both describe the same four bytes - the repeat history at
that moment differs, so the reference recognises offset 50 as `rep[0]` where this port does not.

A wrong-but-valid frame is worse than a refusal: it decodes, it has a plausible size, and nothing in
it says the two encoders disagreed. So the scaffolding was reverted and the refusal kept. The next
attempt starts from the repeat history inside the segment pass - the one place where dfast's two
offsets and the LDM path's three do not agree yet.
