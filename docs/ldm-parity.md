# `--long`: what matches, and where it stops matching

`--long[=N]` in the reference does three things (`zstdcli.c:1155`): it sets `windowLog`, it sets
`ldmFlag`, and it raises the level ceiling as `--ultra` does. This crate now implements the first
two for every strategy: the flag is accepted, the window resolves the way the reference resolves it
(`ZSTD_adjustCParams_internal`), and every strategy takes the path `ZSTD_ldm_blockCompress` takes -
the block cut at each long match for the strategies below `btopt`, the sequences offered to the
optimal parser as candidates from `btopt` up. What still differs from the reference on some corners
is listed at the end of this note; the parts that are byte-identical are measured below.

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
| `--long=18` on 8 MiB, byte-identical at levels 1, 3, 9, 19 | 5, 6, 7, 9, 12 identical; 1 and 3 are `fast`/`dfast` and refused, 19 is `btultra2` and refused - moved to ZSTD-4.30 |
| `determinism/basic.sh` | still red: it compares md5s across the reference's chunking, which needs its streaming loop. `determinism/multithread.sh` now skips as it does for a reference build without multithreading, so it is no longer a long-matcher question. |
| `compression/long-distance-matcher.sh` | still red for the same reason as levels 1 and 3: a 64 KiB fixture whose default level is 3 = `dfast`. ZSTD-4.30 |
| window above 2 MiB recorded rather than glossed over | done: the cap is what the matcher builds and the source clamp is the reference's own |

**Closed here (ZSTD-4.20):** the long matcher itself, the window, the segment bounds, and the
instruments. What the task title names - `--long`, the LDM and a window past 2 MiB - is implemented and
verified byte for byte on every strategy that can be cut into segments:

    512 KiB   levels 5, 6, 7, 9, 12, 13, 14, 15   byte-identical
    8 MiB     levels 5, 6, 7, 9, 12               byte-identical
    8 MiB     levels 13, 14, 15                   refused: the tree buffer trim breaks the path

without `--long` every level and size measured here is byte-identical, which is the check that none of
the fixes moved the ordinary path.

**Carried out (ZSTD-4.30):** `fast` and `dfast` over literal segments. The scaffolding was written,
measured and reverted - the section above records how it works and what is missing, so that task starts
from that instead of from the algorithm. The two remaining red scripts belong to it.

## ZSTD-4.30: the scaffolding, second attempt, and what it narrowed to

The scaffolding was rebuilt (explicit `(start, end)` pass, `dfast_fill_upto`, `@` cursor field) and
measured. Two results, one of them an improvement that did not move the frame size.

**A real bug was found and fixed on the way.** Storing the block's own tail literals - as opposed to a
segment's trailing literals, which belong to the long match that follows - moved the first divergent
position from **369 to 18 268**. Everything before that now matches store for store, including the
`lit=1, offBase=1` case that looked like a repeat-history problem: replaying `ZSTD_updateRep` over the
reference's own dump shows its history at that point is `[50, 61, 233]`, identical to this port's, and
the code is right on both sides.

**What is left is a table-state difference, not a coding one.** At 18 268 the two encoders both take a
five-byte match and both code it as a full offset, but through different sources: the reference finds
offset 250, this port offset 778. So the short/long hash tables hold different entries by then.

Two candidate causes were tested and ruled out:

- the per-block cursor nudge. `ZSTD_buildSeqStore` runs `if (curr > nextToUpdate + 384) nextToUpdate =
  curr - MIN(192, curr - nextToUpdate - 384)` before selecting sequences; the row path here already
  has it, dfast had no cursor at all until this work. Adding it to `commit_flat_window` changed the
  output by **zero bytes** on both fixtures, so it is not the cause - which also means the cursor was
  already close enough that the rule never fires.
- the fill phase. `ZSTD_fillDoubleHashTable(..., ZSTD_dtlm_fast)` starts at the cursor and steps by
  three; the port does the same and the write positions agree.

Not yet ruled out, and the next thing to instrument: what the *pass itself* writes into the tables
between two segments. The reference's dfast writes at `ip`, at `ip1` when `step < 4`, in the rep chase,
and in the "complementary insertion" after each stored match (`curr + 2`, `ip - 2`, `ip - 1`); the port
is byte-identical to it without `--long`, so the discrepancy has to come from the interaction - most
likely a write the reference skips because it is inside a stretch the fill already covered, or a write
the port repeats because its cursor still points behind the fill's start.

## ZSTD-4.30, third attempt: four bugs, and the gap down to 95 bytes

`dfast` under `--long` went from +461 bytes (512 KiB) and +10 678 (8 MiB) to **+95 and +5 523**. Four
bugs came out of it, and each one needed a different instrument.

**One: the fill never ran.** The LDM path takes the dfast window out of `self` for the whole block, so a
fill written as `self.dfast.as_mut()` finds nothing there and returns without filling. Segments after a
long match searched a table the reference had already populated. Fixed by making the fill a function
over the window (`dfast_fill_in`). +461 → +114.

**Two: no fill before a block's tail literals.** `ZSTD_ldm_blockCompress` ends with
`ZSTD_ldm_limitTableUpdate(ms, ip); ZSTD_ldm_fillFastTables(ms, ip);` before compressing the rest of the
block - one extra fill per block, four on 512 KiB, exactly the count by which the reference's fill list
was longer than this port's. +114 → +95.

**Three: the per-block cursor nudge.** `ZSTD_buildSeqStore` runs `if (curr > nextToUpdate + 384)
nextToUpdate = curr - MIN(192, curr - nextToUpdate - 384)` before selecting sequences. dfast never reads
that cursor unless LDM fills from it, so it is skipped without `--long`. With it, **all 249 fill ranges
the reference performs on the 512 KiB fixture match this port's element for element**, at every block
boundary.

**Four, and not fixed: the pass's own writes.** With the fills now identical the frame still differs -
by 98 bytes instead of 95, so the nudge is right and something else is wrong - and the first divergence
is at 262 217, i.e. 73 bytes into the third block:

    reference  0 literals, offBase 237382, 5 bytes      (a table find at offset 237 379)
    ours       4 literals, offBase  1327, 6 bytes

The entry the reference uses is not in this port's table at that point. Both streams are identical up
to that position, both encoders cut the same four blocks with the same compressed sizes for the first
three, and the fills are identical - so the difference is inside the pass's own insertions: the probe
write, `ip1` when `step < 4`, the repeat chase, and the "complementary insertion" of `curr+2`, `ip-2`,
`ip-1` after every stored match. That is where the next attempt starts, and it needs the same treatment
this one got: print who writes the missing slot on both sides (`WATCH_HASH` prints
`probe`/`fill`/`curr+2`/`repchase` with the position on the reference side already).

## What is recorded outside the repository

The scaffolding plus all three fixes reproduces the 95/98-byte state and lives in
`~/.hermes/cache/scratch/apply-dfast-scaffold.py`; it is not committed because what ships is still the
refusal - a frame that decodes correctly while differing from the reference's is the quiet divergence
this repository refuses to emit. Without `--long` nothing moves: levels 3, 5, 9 and 13 on both fixtures
stay byte-identical.

## ZSTD-4.30: the flat-window strategies over literal segments

`--long` now works for every strategy that can be cut into segments, and the frames are byte-identical
to the one-shot reference at window log 18:

    512 KiB  levels 1, 2, 3, 4, 5, 6, 7, 9, 12, 13, 15   byte-identical
    8 MiB    levels 1, 2, 3, 4, 5, 6, 7, 9, 12, 13, 15   byte-identical

`compression/long-distance-matcher.sh` passes and the CLI parity count moves 20 → 21. Only `btopt` and
above (level 19) still refuse, and that is a different path: the reference hands those strategies the
long matches as *candidates* instead of storing them, and that port does not exist.

Two corrections were made to this section after it was first written, both against a run rather than a
re-reading of the tables: the claim that levels 13 and 15 were identical at 8 MiB (they were refused at
the time - see ZSTD-4.31 below), and then the refusal itself, which is gone now that the cause was found.

Seven bugs stood between the first refusal and this, and the last five were only visible once the
instrument could compare positions rather than sequence indices:

1. **the pass had no segment.** `ZSTD_compressBlock_doubleFast_generic` derives `iend`,
   `ilimit = iend - 8` and `prefixLowestIndex` from its `(src, srcSize)` pair, so a whole-block pass
   searches past the segment - and once produced a frame whose checksum did not match its own input.
   `fast` has the same contract.
2. **the fill never ran.** The LDM path takes the window out of `self` for the whole block, so a fill
   written as `self.dfast.as_mut()` finds nothing; it has to be a function over the window.
3. **no fill before a block's tail literals.** `ZSTD_ldm_blockCompress` ends with
   `ZSTD_ldm_limitTableUpdate` + `ZSTD_ldm_fillFastTables`, one extra fill per block.
4. **no per-block cursor nudge.** `ZSTD_buildSeqStore`'s `curr - MIN(192, curr - nextToUpdate - 384)`,
   applied only when `--long` is on. With it, all 249 fill ranges on the 512 KiB fixture match - for
   `fast` as well as `dfast`, and the second time it was this nudge that closed `fast`'s last 19 bytes.
5. **the dfast window trim kept a window in total, not a window of history.** `append` drained to
   `window_size` where it should have drained to `window_size + data.len()`:
   `ZSTD_getLowestPrefixIndex` measures the reach from the segment's *end*, a block deeper than the
   block's start.
6. **the fast fill stored raw positions.** That table keeps `position + 1` so a zeroed slot stays
   unambiguously empty - the probe writes `current0 + 1` for exactly that reason - so `fill` and `probe`
   disagreed by one byte and a slot filled with position 0 read back as "empty". 1 751 bytes → 19.
7. **`fast` and `dfast` were about to be two copies of one walk.** They are driven identically by
   `ZSTD_ldm_blockCompress` and differ only in the pass, so the walk is written once against a
   `FlatWindow` enum. Not a bug, but the reason the sixth one had to be found twice.

## The instrument, before any of that

One round went into a divergence that did not exist. `seqdecode` recorded positions as
`scratch.buffer.len()`, and the decoder hands `execute_sequences` a fresh output buffer per block, so
every position was block-relative - 82 resets on the 8 MiB fixture - and two dumps compared by position
paired the right sequences with the wrong numbers.

It now reads `DecodeBuffer::total_output()`, the frame-wide counter the buffer already kept. The check
that it is honest: positions monotonic, no resets, max inside the input, and
`sum(literals + matches + tails) == input size` - four properties the old version satisfied none of past
the first block.

## ZSTD-4.31: `btlazy2` and the trimmed tree

`btlazy2` (levels 11 to 15) used to refuse `--long` past two windows. The reason on the refusal was
honest - a frame that decoded to different bytes - and there were two bugs under it, both in the binary
tree's descent.

**The comparison ran through the wrong `base`.** `descend` holds the window twice: as `data`, indexed by
absolute position, and as `s = &data[..iend - base]`, indexed relative to the base. The direction test
used the second, correctly; the length count handed the *relative* slice to `count_forward` with
`base = 0` while passing absolute positions, so `limit = end - max(a, b)` went negative as soon as the
window trimmed and `saturating_sub` turned it into an empty range. Every candidate then compared as zero
bytes equal. A tree carries no lengths - it carries links, and the links are written from the comparison's
outcome - so the descent linked children the reference leaves empty. Seven hundredths of a percent of the
time it showed as a frame that decoded to something else: at level 13 on the 8 MiB fixture, a block that
generated 131 093 bytes against a maximum of 131 072.

**The count was bounded by the buffer, not by the segment.** `ZSTD_insertBt1` and `ZSTD_insertDUBT1` both
take the caller's `iend`, and inside `ZSTD_ldm_blockCompress` that is the end of the literal segment.
This port's descent derived `iend` from `base + data.len()`, i.e. the end of the whole window buffer, so a
descent could count past the segment and past the block. Measured at level 13, window log 18, position
3 989 787: the reference's bound was 3 989 838 and it stopped after seven nodes; the buffer's end was
4 014 082, so this port counted 51 bytes where the segment allowed 9, kept descending, and wrote node
3 989 267 a child the reference leaves empty. The search at 3 990 940 then followed that child to a 16-byte
match that is not there, and emitted one 17-byte sequence where the reference emits 12 bytes at offset 178
followed by 5 at 2875 - one byte on the frame at level 13, four at 14, and three the other way at 15.

Both are fixed, and the refusal is gone with them:

    512 KiB, window log 18, levels 11..15   byte-identical, with and without --long
    8 MiB,   window log 18, levels 11..15   byte-identical, with and without --long
    8 MiB,   window log 20, levels 13, 15   byte-identical

Nothing else moves: levels 1, 3, 5, 9, 12, 13, 15, 16, 17 and 19 without `--long` are byte-identical on
both fixtures, except level 19 at 8 MiB, which is off by 17 bytes - an optimal-parser gap that measures
the same before and after this work and is not part of it.

The lesson worth keeping is the one both bugs share: a search structure's *state* is not what it returns.
Two encoders can return the same match at the same position and still have built different trees, and the
difference shows up thousands of positions later, as one sequence instead of two.

## The window ceiling: 27 was not the format's

`--long=N` refused anything above 27, on the grounds that the matcher builds 1 024 blocks of 128 KiB.
That is what the parameter table asked for, not what the format allows: `ZSTD_WINDOWLOG_MAX_64` is 31,
and the reference's own documentation recommends `--long=31` for archival. Two earlier values of the
same constant (8, then 16) had each been "the widest the table asks for" and each turned out to refuse
a window the reference accepts. This was the third.

The ceiling is now the format's: 16 384 blocks, `windowLog` 31. `--long=32` is the first value still
refused, and the message names it as a window the descriptor cannot express rather than as a limit of
this matcher.

What it costs, measured rather than argued. The same 1 GiB `datagen` input at `--long=30 -1
--single-thread`:

| | peak RSS | time |
|---|---|---|
| reference 1.6.0 | 1 116 712 KiB | 7.98 s |
| this port | 1 117 448 KiB | 15.7 s |

So the window materialises in one mirror here too, not in three: 1.09 GiB of peak for a 1 GiB window,
the same figure the reference spends. The frame is byte-identical.

`--no-content-size` came with it, because that is what the reference's own `compression/window-resize.sh`
runs beside `--long=30`. It clears `ZSTD_c_contentSizeFlag` and, with it, `singleSegment` - the
reference computes `singleSegment = contentSizeFlag && (windowSize >= pledgedSrcSize)`, so a frame that
will not state its size cannot claim the window *is* the content either.

## The window cannot go below one block, and `--size-hint` shows it

The matcher sizes its window in whole 128 KiB blocks, so the smallest window it can build is
`windowLog` 17. That is exact for every level and every window the table asks for, because the table
never asks for less - but `--size-hint` can, and the header then advertises a window the reference
would not.

The parameter row is not the problem: it matches the reference exactly. Measured with
`examples/params` against `ZSTD_getCParams` at level 13:

| hint | windowLog | row |
|---|---|---|
| 1 000 | 10 | matches |
| 7 000 | 13 | matches |
| 65 537 | 17 | matches |
| 400 000 | 19 | matches |

The frame differs only where the row's window is below 17, because that is where this port rounds up:

| hint | ours | reference | |
|---|---|---|---|
| 4 096 | 19 730 | 22 095 | differs |
| 16 384 | 19 186 | 19 431 | differs |
| 32 768 | 19 584 | 19 509 | differs |
| 65 536 | 19 577 | 19 580 | differs |
| 65 537 | 19 515 | 19 515 | equal |
| 200 000 | 19 247 | 19 247 | equal |

So the boundary is the block: hints up to 65 536 (`windowLog` 16) are compressed with a 128 KiB
window where the reference uses the smaller one, and every hint from 65 537 up is byte-identical.
The frames are valid and round-trip - a larger window is legal - but they are not the reference's,
which is the only thing this port counts as parity.

**That table does not name its fixture, and the fixture matters.** Re-measured on a source this note
does name - one mebibyte from `tests/datagen -g1048576`, fed from a pipe on both sides, level 13 -
every hint from 1 024 to 131 072 differs, *including* 65 537, which the table above records as equal:

| hint | ours | reference | |
|---|---:|---:|---|
| 1 024 | 336 263 | 484 890 | differs |
| 4 096 | 304 070 | 346 539 | differs |
| 16 384 | 291 335 | 299 437 | differs |
| 32 768 | 296 552 | 298 304 | differs |
| 65 536 | 295 129 | 294 680 | differs |
| 65 537 | 294 246 | 294 258 | differs |
| 131 072 | 294 246 | 294 258 | differs |

So either the earlier reading used a source smaller than 64 KiB, where a hint above it changes
nothing, or something else differs at 65 537 as well. The window descriptor is not the explanation
there: at 65 537 both sides write `0x38` (exponent 7, 131 072) - measured. Until the earlier fixture
is named, the safe statement is the descriptor one, which *is* reproduced exactly:

| hint | this port's descriptor | reference's |
|---|---|---|
| 1 024 | `0x38` exponent 7 | `0x00` exponent 0 |
| 2 048 | `0x38` | `0x08` |
| 4 096 | `0x38` | `0x10` |
| 16 384 | `0x38` | `0x20` |
| 65 536 | `0x38` | `0x30` |
| 65 537 | `0x38` | `0x38` |

Recorded rather than smoothed over: the fix is a window that is not a whole number of blocks, which
is a change to the matcher's structuring and not a flag.

**That fix is in, and the boundary moved.** The window is now bytes rather than a block count, and
the block follows it (`min(128 KiB, window)`) because the format ties the two: a decoder sets
`blockSizeMax = MIN(windowSize, ZSTD_BLOCKSIZE_MAX)` and rejects a wider block. Every hint from 1 024
to 131 072 now writes the reference's own window descriptor -

| hint | descriptor | this port | reference |
|---|---|---:|---:|
| 1 024 | `0x00` | 483 953 | 484 890 |
| 4 096 | `0x10` | 346 454 | 346 539 |
| 16 384 | `0x20` | 299 367 | 299 437 |
| 65 536 | `0x30` | 294 668 | 294 680 |
| 65 537 | `0x38` | 294 246 | 294 258 |

- and every one of those frames decodes. Before, 1 024 and 4 096 aborted in the pre-splitter and
  16 384 / 65 536 produced frames this crate rejected: the tree's descent was bounded by the buffer
  (`window_blocks * SLICE_SIZE`) instead of by the declared window, so it returned offsets up to
  131 072 under a 16 KiB window. What remains is the same encoder-side difference as everywhere else
  in this document, not a window difference: the descriptors are identical and the sizes are within
  0.02 % to 0.2 %.

## Dictionaries: indexed, not merely appended

`ZSTD_loadDictionaryContent` does two things, and only the first was here until now: it appends the
dictionary to the window **and** fills the search tables with every position of it
(`ZSTD_fillHashTable`, `ZSTD_fillDoubleHashTable`, `ZSTD_insertAndFindFirstIndex`, per strategy).
Appending alone leaves the dictionary reachable by offset but invisible to the search, so no match
into it is ever found.

Measured with a dictionary trained by the reference on 50 samples of 1 000 bytes, applied to a
1 000-byte source:

| | bytes |
|---|---:|
| reference `-D` | 315 |
| this build, dictionary appended only | 555 |
| this build, without a dictionary at all | 551 |
| this build, dictionary indexed | 388 |

The 300 000-byte case shows the remaining difference is not in this path: the reference writes
92 355 with the dictionary, this build 91 344, and both write 92 167 without one. Using the
dictionary more effectively than the reference is not parity, it is the same search difference
documented above - which is why dictionary frames are not claimed as byte-identical.

### The strategies the section above did not reach

`fast`, `dfast` and the suffix store were filled at load. The row finder (levels 5..12), the hash
chain (narrow windows) and the binary tree (levels 13 and up) were not: `load_dictionary_content`
called `register_upto`, which is a suffix-store fill and returns immediately for those levels. Their
lazy catch-up would have indexed the dictionary on the first search, except that the block path's
"limited update after a very long match" (`ZSTD_buildSeqStore`) moves their cursors to `blockStart -
192` before that search: of a 40 000-byte dictionary only its last 192 bytes were ever entered.

The flat strategies had a second, independent bound: `window_low` was measured from the end of the
block (`iend - window`), while `ZSTD_getLowestPrefixIndex` answers `window.dictLimit` whenever
`loadedDictEnd != 0` - the whole dictionary is valid while its last byte is inside the window,
whatever the distance. With a 40 000-byte source and a 65 536-byte window the bound landed at 14 464
and cut the dictionary out.

Measured with a raw-content dictionary equal to the input (`datagen -g40000`, the dictionary is the
same 40 000 bytes, so each block is one long match at offset 40 000):

| level | before | after | reference |
|---:|---:|---:|---:|
| 1 | 4 932 | 48 | 48 |
| 2 | 4 824 | 47 | 36 |
| 3 | 4 584 | 27 | 23 |
| 4 | 4 695 | 27 | 23 |
| 5 | 12 956 | 35 | 23 |
| 9 | 12 630 | 28 | 23 |
| 19 | 11 937 | 23 | 24 |

Without a dictionary the same seven levels are unchanged (13 798 / 13 648 / 13 179 / 13 342 /
13 044 / 12 732 / 12 006), and every frame above decodes to the original with this crate and with
the reference, both given `-D`.

A raw-content dictionary has no id, so frames written against one carry no dictionary-id field.
`FrameDecoder::reset` used to look the dictionary up by that field alone and therefore never applied
the attached one; it now falls back to the single attached dictionary when the frame names none, as
`ZSTD_decompressBegin_usingDict` does. The fallback is not keyed on id zero - a formatted dictionary
lives under its non-zero id, and a frame written against one with `--no-dictID` (now honoured: the
id is withheld from the header, the dictionary is still searched) carries no field either. More than
one attachment with no id in the frame is refused as ambiguous, since the reference's context holds
exactly one dictionary and this API's map can hold several.

## Where `--long` reaches the stream: the flag on a covered window (ZSTD-4.36)

The previous section ends by refusing `--long` beyond the window because the reference's frame
depends on its input path. That is true, but the refusal was applied to a second case it did not
cover: a window that **covers the source**. The reasoning was that the long-distance matcher has
nothing to add there, so not engaging it must reproduce the reference. That holds for the optimal
parsers on the `datagen -P25` 10 KiB fixture and nowhere else. On the same 10 KiB at level 1 the
reference's frame changes with the flag (`c64b5f51` → `ff6cd15b`), and at level 19 it changes on
`-P75` (`d3171f29` → `f0ea1993`). The reference runs `ZSTD_ldm_blockCompress` whenever `enableLdm`
is set, and on the strategies below `btopt` that path cuts the block at every long match even when
the window covers the source; the literal segmentation alone changes the frame.

Three encoder defects sat behind the mismatch, all of them measured:

1. **The window floor was 17 bits.** `--long=18` on a 10 KiB source resolves to `windowLog` 14 in
   the reference (`ZSTD_adjustCParams_internal`: `srcLog = MAX(ZSTD_HASHLOG_MIN,
   highbit32(srcSize-1)+1)`, then `WINDOWLOG_ABSOLUTEMIN`). This port clamped to `max(srcLog, 17)`
   because the matcher's window was a count of 128 KiB blocks. That made `hashLog` 18 against the
   reference's 15, switched the row finder on (`windowLog > 14`) where the reference leaves it off,
   and switched the optimal parser's block splitter on (`windowLog >= 17`) where the reference
   leaves that off too. Level 19 on 10 KiB: `f1240a66` before, `6676c9b5` after - the reference's
   own frame, with and without the flag.

2. **`OptLdm` generated its sequences twice per block.** `ZSTD_buildSeqStore` calls
   `ZSTD_ldm_generateSequences` once and hands the same store to `ZSTD_compressBlock_btultra2`,
   which runs the parser twice on its first block (statistics seeding, then the real pass); each
   pass copies the store's cursor. Generating inside `opt_pass` ran the finder again for the second
   pass, with the first pass's insertions already in its table. On 100 KiB at level 19 the second
   run found nothing usable and the frame came out as the no-`--long` frame (`84fb11ae`) against
   the reference's `b1443ec8`. Now generated once, before either pass.

3. **Two bugs in the flat-window LDM path.** The post-match hash write is bounded by the segment
   end in this port and by the buffer in the reference (`current0 + 2` may sit past `iend - 8`; the
   reference says so in a comment). Skipping it left an older entry that the next segment then took
   as a match - 10 bytes at 32 311 against 13 446 on 100 KiB at level 1. And the inner fast loop's
   `ip3 >= ilimit` exit broke only the inner loop instead of the whole segment (`goto _cleanup` in
   the reference), so `_start` restarted at the same `ip0` with `step` back to 2 and re-searched the
   positions the reference abandons. Both are fixed; level 1 on 100 KiB went from `a0520705` to
   `6accec6f`, the reference's frame.

The CLI no longer refuses `--long` on standard input, either. A stream has no pledged size, so the
reference keeps the requested window (`--long` alone is 27) and writes a non-single-segment frame
with a 128 MiB window; this port now does the same. Measured on 200 000 bytes of `datagen -P25`
through a pipe, levels 1, 3, 5, 9, 13, 16 and 19 are byte-identical to the reference
(`85c3f04d`, `1fda0191`, `98bbb6ed`, `fb783001`, `f71a386e`, `ebe80b14`, `f3de4791`).

The `-vv` parameter line moved after `--size-hint` and `--long` for the same reason: the reference
prints `ZSTD_getCParamsFromCCtxParams` with the explicit override applied, so a `--long` stream
prints `wlog=27` and not the row's 23. `compression/verbose-wlog.sh` passes with that and the frame
it lists is byte-identical.

### The input buffer is part of the frame

One more difference is not a matcher bug at all. The reference's streaming input buffer is
`window + blockSize` bytes (`ZSTD_estimateCStreamSize_usingCCtxParams`), and when it slides, the
next block is non-contiguous: `ZSTD_window_update` returns 0 and `ZSTD_compressContinue_internal`
does `ms->nextToUpdate = ms->window.dictLimit`. With `--long=18` that happens every third 128 KiB
block, and the LDM path's fill then has nothing to do, where this port's ordinary catch-up would
rewrite sixty-four positions the reference leaves alone. At level 1 on 500 000 bytes the two frames
were 163 106 and 163 108 bytes; reproducing the reset at the same block boundaries makes them equal
(`f035223d`). The rule implemented is `(blockStart - WINDOW_START_INDEX) % (window + block) == 0`,
stated in `MatchGenerator::slides_at`. It is a property of the CLI's streaming path, not of the
algorithm, which is why it applies only while the LDM path is engaged: nothing else reads the cursor
the reset moves.

### What still differs

Measured with the final build, `--long=18`, `reference --single-thread` against this port:

| source | level | reference | ours | note |
|---|---:|---|---|---|
| 10 KiB `-P75` | 19 | `f0ea1993` | `49c7d76d` | `btultra2`, covered window, in the seeding pass |
| 500 000 | 3 | `68a3f33d` | `0cb7ad70` | window < source |
| 500 000 | 5 | `873c01e2` | `cf817d91` | window < source |
| 500 000 | 9 | `f31f72f6` | `3e6b4923` | window < source |
| 500 000 | 16 | `da73d1f9` | `4688a001` | window < source |
| 500 000 | 19 | `97093f71` | `4af79bea` | window < source |
| 1 MiB | 3 | `a803d448` | `ffe906bc` | window < source |
| 1 MiB | 5 | `0f1c7293` | `dcc85bf8` | window < source |
| 1 MiB | 9 | `2a93a773` | `676a7f50` | window < source |
| 1 MiB | 16 | `8fadf32d` | `c532b4b4` | window < source |
| 1 MiB | 19 | `db54f06b` | `e3f5ef02` | window < source |

Levels 1 and 13 match at both sizes. The `-P75` level-19 case is inside the window and is the one
covered-window divergence left: the seeding pass codes one match at 2 130 with the full offset
`1755` where the reference codes repeat 1, so the statistics it feeds differ by one literal
(`litLengthSum` 103 against 102) and the real pass then diverges. Everything below `btultra2`
matches on that fixture (level 16 included), so the difference is in how the seeding pass prices a
tree match whose distance happens to equal a repeat offset, not in the LDM candidates themselves -
those are identical.

The rest of the table is the window-continuity corner the previous section describes: a source
larger than the window makes the reference's window `extDict`, and the optimal parser's candidate
bounds (`dictLimit` versus `lowLimit`) and the hash-chain/row fill are not reproduced there. The
frames decode correctly and are within 725 bytes of the reference's at worst (level 3,
1 000 000: 303 543 against 304 268; on 500 000 the same level is 226 bytes apart, 152 320
against 152 546); they are not byte-identical.

## ZSTD-4.55: a patch dictionary larger than its source

The reported frame was 339 786 bytes at level 1 against the reference's 191, on a 2 MiB
`datagen` dictionary and a 1 MiB `datagen -s9` source. Both frames decoded to the source, so the
difference was matches not found, not a corrupt frame. Six separate causes sat under it, each one
measured:

1. **`set_long_distance_matching` clamped the window to the source alone.** The reference's
   `ZSTD_adjustCParams_internal` measures `srcLog` against `srcSize + dictSize`; with a 1 MiB
   source and a 2 MiB prefix the requested 21-bit window stays 21, while measuring the source
   alone shrank it to 20 and dropped half the prefix. `CompressionParameters::
   with_window_log_and_dict` now does the sum.
2. **A prefix was cut to the window in `begin_job`.** The reference keeps a prefix whole in
   external memory and `ZSTD_getLowestPrefixIndex` answers `window.dictLimit` while
   `loadedDictEnd` is set, so a dictionary larger than the window is reachable in full. The
   default 1 MiB/2 MiB cell emits a 130 948-byte match at offset 2 091 610 - the whole dictionary
   is in the window. A 1 MiB patch with a 256 KiB source and a 19-bit window emits offset
   1 043 034, larger than the declared window, and decodes only because the dictionary supplies
   it. This port truncated the dictionary, so that match was never found.
3. **The ordinary tables indexed the whole dictionary.** `ZSTD_loadDictionaryContent` indexes
   only `1 << MIN(MAX(hashLog + 3, chainLog + 1), 31)` bytes of it; the LDM indexes all. With an
   8 MiB dictionary and a 256 KiB source at level 5 the reference's row table sees the last
   4 MiB, while indexing all eight found a long match it never takes: 424 bytes against 154 900.
4. **The dictionary span was set after the structural fills.** `ZSTD_insertBt1` asks
   `ZSTD_getLowestMatchIndex`, which answers the dictionary's first byte only while
   `loadedDictEnd` is set. Setting it after the fill built a tree whose links stopped at the
   window: with a 4 MiB patch and a 300-byte source at level 19 the reference matched the
   dictionary's first bytes and this port found nothing. The span is now announced before the
   fill.
5. **The backward catch-up floor for a dictionary candidate was the window, not the dictionary.**
   The reference's extDict loop takes `dictStart = getLowestMatchIndex`; using the window's low
   limit kept a literal in front of every dictionary match that could absorb one. Eight MiB
   patch, 256 KiB source, level 5: 10 bytes.
6. **The dictionary fill could start at absolute zero.** When the dictionary was smaller than the
   table cap, `end - cap` saturated to zero and the fill hashed the frame's two reserved bytes,
   shifting every dictionary position by two. Small commensurate dictionaries then went from
   byte-identical to one byte off.

The first two together close the reported case:

    2 MiB dictionary, 1 MiB source, --patch-from
                     ours    reference
    L1, default        191         191    byte-identical
    L1, --single-thread 191        191    byte-identical
    L9, default        123         123    byte-identical
    L9, --single-thread 123        123    byte-identical

## ZSTD-4.55: the multithreaded job's LDM is not per block

While measuring the 64-cell matrix, the MT frames still differed at level 5 on an 8 MiB patch and
a 2 MiB source (39 043 against 286). The reference's serial LDM thread calls
`ZSTD_ldm_generateSequences` over the **whole job**, in 1 MiB chunks
(`ZSTDMT_serialState_genSequences`), and hands that store to `ZSTD_ldm_blockCompress` for every
block; `maybeSplitSequence` cuts a sequence at a block end and leaves the tail for the next block.
Generating per block cannot see a match that starts 212 027 bytes into the job and reaches back
211 903. `RawSeqStore` and `generate_job` implement the store and the 1 MiB chunking, and the
first job of the MT layout precomputes it.

A job of at most 512 KiB keeps the per-block path on purpose: `ZSTD_compressStream2` clears
`nbWorkers` when the pledged size is at most `ZSTDMT_JOBSIZE_MIN` (512 KiB), so the reference never
reaches the serial thread for one - measured at 512 KiB (28 per-block LDM calls) against 1 MiB
(one job, two 1 MiB chunks). With that, the two 8 MiB/2 MiB cells became byte-identical
(L5 286, L1 292).

## ZSTD-4.55: where the 64-cell matrix stands

Dictionary {1, 2, 4, 8} MiB x input {0.25, 0.5, 1, 2} MiB x level {1, 5, 9, 19}, `datagen`
dictionaries and `datagen -s9` sources, `--patch-from`, default layout:

| | equal |
|---|---|
| default (MT) | 62 / 64 |
| `--single-thread` | 45 / 64 |
| commensurate 4.22 matrix (dict = input, 20 KB..1 MB, levels 1/5/9/19), both layouts | 24 / 24 |

The two default-layout cells that still differ are both `strategy=fast`, level 1, with a
dictionary: dict 1 MiB/input 2 MiB (342 550 bytes both, different bytes) and dict 8 MiB/input
1 MiB (339 587 against 339 597). The first divergence is an ordinary prefix match, not an LDM one:
at 141 982 the reference takes offset 17 856 and this port 10 986. In the MT layout the reference
converts `--patch-from` history into an attached CDict (`ZSTDMT_initCStream_internal`:
"a loadPrefix becomes an internal CDict") and runs
`ZSTD_compressBlock_fast_dictMatchState_generic`: a **separate**, tag-packed dictionary table,
consulted only when the prefix table has no candidate, over a prefix table that starts empty. This
port keeps one table that the dictionary prefills. Matching it needs that second loop, not a
window-bound change; it is the same family as the known `-D` note above ("dictionary frames are
not claimed byte-identical") and is left here with the measurement rather than guessed at.

The `--single-thread` column is the per-block row/hash-chain boundary corner: every difference is
one or two bytes, at a block boundary, with the same offset and the whole match. It is not
introduced by the MT work - the reference's own MT and single-thread frames differ on those
inputs - and the 4.22 commensurate matrix is equal in both layouts.
