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

## The frames still differ, and the difference is in the segments

Frames, against the one-shot reference with the same window (`4cb5864` onwards; the numbers before
that fix are in its message):

| input | level | ours | reference | difference |
|---|---|---|---|---|
| 512 KiB | 5 | 121 162 | 121 193 | −31 |
| 512 KiB | 9 | 115 311 | 115 367 | −56 |
| 8 MiB | 5 | 1 756 789 | 1 757 458 | −669 |
| 8 MiB | 9 | 1 662 420 | 1 664 323 | −1 903 |

Localised on the 512 KiB fixture at level 9. Decoding both frames (`seqdecode`) gives streams that
agree until offset 34 112 and converge again at 34 151; the first differing sequence is:

    reference  lit=0  off=  5676  ml=5      then lit=0  off=17220  ml=5
    ours       lit=0  off= 19080  ml=6      then lit=3  off=   57  ml=12

That position sits inside a literal segment, not inside a long match: the LDM sequence before it
ends at 33 766 and the next one starts at 34 604, so `ZSTD_ldm_blockCompress` handed the block
compressor an 838-byte segment and the two compressions of that segment disagree. Since the LDM
lists are identical, the finder is not the cause. What remains is the state the block compressor
enters the segment with - the repeat history rotated to the long match's offset, the table update
catch-up (`ZSTD_ldm_limitTableUpdate`), and the trailing literals the segment returns.

The direction is consistent: ours is smaller on all four rows, so we are accepting a match the
reference rejects rather than missing one, which points at a table entry that exists here and not
there.

## The entry, by position

That guess is now a measurement. A debug copy of the reference prints the row candidate list
(`matchBuffer`, the indices `ZSTD_RowFindBestMatch` is about to compare) for the position in
question. The reference's index space starts at 0 for its own base, and `curr = input offset + 2`
(`ZSTD_WINDOW_START_INDEX`), so input 34 112 is `curr = 34 114`:

    CAND curr=34114 nbMatches=10 lowLimit=2 nextToUpdate=34114
         idxs: 28438 25025 23809 23362 22644 22623 22474 21774 21730 19618

    CAND curr=34115 nbMatches=1 nextToUpdate=34115
         idxs: 15035

and the two searches returned, at those positions, `ml=5 offBase=5679` (offset 5 676, source 28 438 -
the first candidate) and `ml=5 offBase=19083` (offset 19 080, source 15 035).

Two things follow, and neither is a counting difference:

- at the position where the two encoders part ways, the reference's row does **not** hold the entry
  for input 15 032 (`curr` 15 034). Ours does - that is the entry our row search returns, and the
  bytes there really do match six of them, which is why our frame is the smaller one;
- the reference does hold the *next* position, 15 033 (`curr` 15 035), and sees it one position
  later as a five-byte match.

**A first reading of that was "the entry was never inserted", and it is wrong.** Tracing
`ZSTD_row_update_internalImpl` shows the opposite - 15 034 is inserted, in the batch that also
carries its neighbours:

    INS start=15029 end=15029 useCache=1
    INS start=15030 end=15035 useCache=1      <- 15030 .. 15034, one cached-hash run
    INS start=15036 end=15036 useCache=1

So the reference inserts it and still does not list it 19 080 bytes later. Look at the oldest
candidate it does list, 19 618: the query is 34 114, so nothing in that row is older than 14 496
bytes. A row of `2^rowLog` slots cycles through its entries, and in 19 080 bytes this one cycled
often enough to drop a position that was inserted. Retention, not insertion, is what differs: our
row still holds something 19 080 back.

Which moves the question to the row's occupancy in our port - either far fewer insertions land in
it (the skip rules), or its `rowLog`/salt differ so the same bytes hash to a different, less loaded
row. Both are testable by printing the row index and the oldest slot in each of the two rows at the
query.

## What the harness itself taught

Two mistakes in `ldmseq.c` looked like results before they were fixed, and both are noted in the
file: `RawSeqStore_t` is `{seq, pos, posInSequence, size, capacity}`, so a positional initializer
in the obvious order leaves `capacity` at zero and the reference prints zero sequences; and the
running position must start at the block start, or the first block agrees and every later one looks
different while the sequences are equal.
