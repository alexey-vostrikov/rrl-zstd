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
| `--long=18` on 8 MiB, byte-identical at levels 1, 3, 9, 19 | 5, 6, 7, 9, 12 identical; 1 and 3 are `fast`/`dfast` and refused, 19 is `btultra2` and refused - moved to ZSTD-4.30 |
| `determinism/basic.sh`, `determinism/multithread.sh` | still red: `basic.sh` compares md5s across the reference's chunking, which needs its streaming loop; `multithread.sh` needs multithreading. Neither is a long-matcher question |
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
    8 MiB    levels 1, 2, 3, 4, 5, 6, 7, 9, 12          byte-identical
    8 MiB    levels 13, 15                              refused: the tree buffer trim

`compression/long-distance-matcher.sh` passes and the CLI parity count moves 20 → 21. What still refuses,
and why neither is this task's business:

- `btopt` and above (level 19): the reference hands those strategies the long matches as *candidates*
  instead of storing them, and that port does not exist.
- levels 13 and 15 **at 8 MiB only**: the binary tree's buffer is trimmed past two windows and the
  long-match path does not survive the trim, so those two are refused above 512 KiB. The same levels are
  byte-identical at 512 KiB, where no trim happens.

An earlier version of this section claimed levels 13 and 15 identical on 8 MiB as well. They are not -
that sentence was written from the 512 KiB rows. Corrected against a run on the current binary, which
prints `8 MiB 13 отказ` and `8 MiB 15 отказ`.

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
