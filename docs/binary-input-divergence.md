# Frames on inputs the size of a real file

The parity claim this repository makes is about bytes, so it has to survive inputs that are not the
small fixtures. This note records what a 3 MB input shows, at which levels, and what each divergence
turned out to be. It exists because the first reading of the same question was wrong, and the way it
was wrong is worth keeping.

## The oracle is the one-shot call, not `programs/zstd`

Compressing with the reference's CLI and comparing our CLI's output measures two different things at
once. `programs/zstd` streams: it hands the library buffers of its own size, so `ZSTD_optimalBlockSize`
sees a remainder under 128 KB and ends a block early. On a 3 MB input at level 1 the CLI writes
754 868 bytes where the one-shot call writes 754 311, and 754 311 is what this port writes. Read
against the CLI, that looks like a divergence in the encoder. Read against `oneshot`, it is agreement.

So every number below comes from `scripts/seqparity.sh`, which compares our frame against
`~/.cache/rrl-zstd-ref/1.6.0/oneshot`:

    scripts/seqparity.sh <level> <file>

Byte identity between two *CLI* runs is a separate question and a separate piece of work: it needs
the reference's streaming loop, its chunk sizes and its `ZSTD_e_continue` boundaries, not just its
parameter rows. Nothing in this note is a judgement on that.

## Where the two corpora stand

`text` is 3 000 642 bytes of Python source from `/usr/lib/python3*`. `bin` is the first 3 000 000
bytes of `libLLVM.so.21.1` — a shared library, so the closest thing to arbitrary binary at hand.

| level | text | bin |
|---|---|---|
| 1 | identical | identical, 1 120 866 B |
| 2 | — | identical, 1 047 725 B |
| 3 | identical | identical, 1 049 260 B |
| 4 | identical | identical, 1 039 277 B |
| 5 | identical | identical, 1 013 899 B |
| 7 | identical | identical, 1 001 500 B |
| 9 | identical | identical, 1 013 940 B |
| 12 | identical | identical, 1 009 340 B |
| 17 | identical | identical, 1 031 974 B |
| 18 | — | identical, 966 989 B |
| 19 | identical | differs, reference 965 700 B against ours 965 713 B |

Eleven of eleven levels on text, eighteen of nineteen on binary. The one open divergence is the block
splitter, described at the end; everything else here is history that explains how it was closed.

## What was wrong: three causes, none of them where the first guess pointed

### A. `dfast` (levels 3 and 4): one position ahead, and it was a version difference

The first decoded-sequence difference at level 3, input offset 1 627 147:

    reference   (literals 358, offset 282 549, match_len 7)
    ours        (literals 359, offset 359 204, match_len 8)

one literal more, then a longer match at a farther offset — the shape of never looking for the
reference's candidate. The cause was a version: this port transcribed
`ZSTD_compressBlock_doubleFast_generic` from **1.4.8**, and 1.6.0 no longer has that function.
`ZSTD_compressBlock_doubleFast_noDict_generic` probes the long table at `ip1 = ip + step` rather than
`ip + 1`, reads that slot after writing `curr` into the same table, guards the `curr + 1` write with
`step < 4`, breaks out to `_cleanup` when `ip1 > ilimit`, and clamps repeat offsets against a `maxRep`
measured at the block's first position. Porting it (commit `95b4c62`) made the insertion stream and
the stored-sequence stream identical to the reference's own instrumentation: 2 236 200 table writes
and 231 943 sequences, zero differences, where the port used to diverge first at sequence 166 685.

### B. A block that saves nine bytes is not worth a compressed block

With the matcher fixed the frames still differed by nine bytes, and not in the matcher: walking the
block headers showed fifty blocks, forty-nine of them equal, and one 8 KiB partition of the binary
(source offset 1 761 280) that the reference stored **raw**, 8 192 bytes, while the port compressed it
to 8 183. `ZSTD_entropyCompressSeqStore` stores a block raw when the encoded section is not at least
`(srcSize >> 6) + 2` bytes smaller than the source — 8 183 is above 8 192 − 130 — and the port applied
that margin on the partition path but compared against the bare block size on the plain path. One
rule, two halves, drifted apart (commit `cfd9327`).

### C. The row-eviction guess in the previous version of this note was wrong

Levels 5, 7 and 12 used to diverge at almost the same offset, with 2 476 literals and a 5-byte match
at offset 160 on the reference's side against 46 literals and a 6-byte match at offset 970 816 on
ours. That was read here as row-finder capacity and eviction. It was not: those levels run the same
double-fast family, the sequences at those offsets were the ones A describes, and once A and B were
right the frames became identical with no change to `RowFinder`. The lesson is the one this file
exists for — a divergence in a level's output is not evidence about the component named in that
level's parameter row.

### D. "The encoder reports a stream its own frame does not contain" was not a defect

The old note treated this as two of our own tools disagreeing about one frame. They were both right.
A block the frame stores raw or as RLE carries no sequences at all, so a dump of what the *matcher*
emitted is longer than what the frame holds by exactly the sequences that died in those blocks — the
reference's own collector behaves the same way, copying the sequences out before returning "not a
compressed block". `seqparity.sh` now counts the frame's non-compressed blocks and treats the stream
difference as agreement when there are any, and keeps failing when there are none.

## What is still open: the splitter, level 19

Walking the block headers of the two frames at level 19:

    reference   2867, 3073, 6013, 12183, 24485, 50436 …
    ours        1301, 1576, 3073, 6013, 12183, 24485 …

Ours cuts the first block in half (1301 + 1576 = 2877 against 2867) and then rejoins the reference's
sequence of block sizes from the third block on. That is the block splitter — `presplit.rs` against
1.6.0's `zstd_compress_superblock.c` — deciding on a smaller first cut when the input is a few
megabytes and the parameters are the level-19 row. It is the only remaining divergence on this input,
and it is 13 bytes.

## Reproducing

    F=$HOME/.hermes/cache/scratch/brcmp/bin/lib.bin     # 3 MB prefix of libLLVM.so.21.1
    for L in 1 2 3 4 5 7 9 12 17 18 19; do
        printf 'L%-2s ' "$L"; scripts/seqparity.sh "$L" "$F" | tail -2
    done

`seqparity.sh` exit status 2 means the question was not asked — a missing tool, a missing reference,
or a refused level — and is not a pass.
