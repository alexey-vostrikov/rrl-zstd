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
`~/.cache/rrl-zstd-ref/1.6.0/oneshot`.

    scripts/seqparity.sh <level> <file>

Byte identity between two *CLI* runs is a separate question and a separate piece of work: it needs
the reference's streaming loop, its chunk sizes and its `ZSTD_e_continue` boundaries, not just its
parameter rows. Nothing in this note is a judgement on that.

## What the two corpora show

`text` is 3 000 642 bytes of Python source from `/usr/lib/python3*`. `bin` is the first 3 000 000
bytes of `libLLVM.so.21.1` — a shared library, so the closest thing to arbitrary binary at hand.

| level | text | bin |
|---|---|---|
| 1 | identical | identical |
| 2 | — | identical |
| 3 | identical | differs at byte 596 624, ours 10 B smaller |
| 4 | — | differs at byte 586 703, ours 13 B smaller |
| 5 | — | differs at byte 607 207, ours 14 B smaller |
| 7 | — | differs at byte 606 362, ours 21 B smaller |
| 9 | identical | differs at byte 621 015, ours 21 B smaller |
| 12 | — | differs at byte 618 670, ours 21 B smaller |
| 17 | — | differs, and *the encoder reports a stream its own frame does not contain* |
| 18 | — | same, first differing byte 162 791 |
| 19 | identical | differs at byte 10 — the first block header |

Two readings follow from the table. The encoder is not broken: on text it is byte-identical at every
level tried, including 19, and on binary it agrees at the two fastest levels. And the divergences are
not `--long`, dictionaries, or content size — those are absent from both sides here.

## The four signatures

### A. `dfast` (levels 3 and 4): we skip a position the reference matched

Decoded sequences, first difference at level 3, input offset 1 627 147:

    reference   (literals 358, offset 282 549, match_len 7)
    ours        (literals 359, offset 359 204, match_len 8)

and at level 4, offset 1 621 921:

    reference   (literals 272, offset 292 797, match_len 7)
    ours        (literals 273, offset 953 444, match_len 8)

The shape is the same both times: we emit one more literal, then a longer match at a farther offset.
We are not failing to find the reference's candidate; we never look for it, because we are one
position ahead.

The cause is a version, not a bug in a loop. `ruzstd/src/encoding/match_generator.rs` says its dfast
is `ZSTD_compressBlock_doubleFast_generic` from **1.4.8**, and 1.6.0 no longer has that function.
`lib/compress/zstd_double_fast.c` in 1.6.0 replaces it with
`ZSTD_compressBlock_doubleFast_noDict_generic`, which carries a long-hash lookup for both `ip` and
`ip+1` in one iteration, writes tagged indices into both tables (`ZSTD_SHORT_CACHE_TAG_BITS`), and
substitutes a `dummy[]` buffer for invalid indices so the candidate compare has no unpredictable
branch. A one-position head start with a longer, farther match is what that difference looks like from
the outside.

### B. Levels 5, 7, 12: a long literal run on one side and a far match on the other

All three levels diverge at almost the same input offset, and all three give the same shape:

    reference   (literals 2476, offset 160,     match_len 5)
    ours        (literals   46, offset 970 816, match_len 6)

The reference finds nothing for 2 476 bytes and then a 5-byte match at offset 160; we find a 6-byte
match at offset 970 816 after 46 literals. So the reference's tables no longer hold the entry we
match against. `970 816` is well inside the 3 MB window both sides use, so this is not a window
question — it is which entries the table still keeps. These are the levels the row match finder
serves, and the port has one (`row_finder` in the level row, `DFast`-independent `RowWindow`), so the
question is capacity and eviction inside it rather than its absence.

### C. Level 19: the first block is split in two

Walking the block headers of the two frames:

    reference   2867, 3073, 6013, 12183, 24485, 50436 …
    ours        1301, 1576, 3073, 6013, 12183, 24485 …

Ours cuts the first block in half (1301 + 1576 = 2877 against 2867) and then rejoins the reference's
sequence of block sizes from the third block on. That is the block splitter — `presplit.rs` against
1.6.0's `zstd_compress_superblock.c` — deciding on a smaller first cut when the input is only a few
megabytes and the parameters are the level-19 row.

### D. Levels 17 and 18: the reported stream is not the frame's stream

Here `seqparity.sh` fails with a different sentence: the sequence dump taken while compressing does
not equal the sequences read back out of the frame, 218 035 against 217 008 at level 19 and 218 316
against 217 288 at level 18. That is `seqdump` disagreeing with `seqdecode` on the same frame, which
the script treats as a failure in its own right and not as a parity result. Whatever the cause, it
means the instrumentation cannot currently be used to localise these levels, and it should be settled
before the frame difference at 17 and 18 is chased.

## What this means for the order of work

The cheapest real gain is A: porting 1.6.0's `_noDict_generic` dfast replaces the algorithm this port
transcribed from 1.4.8 and should flip levels 3 and 4 to identical. It is a bounded rewrite of one
function against a source file that is on disk.

B needs its own investigation inside the row finder, and it is the reason levels 5 through 12 cannot
be claimed either way.

C is the splitter and touches every level that uses it, but the symptom is confined to short inputs.

D is not a parity question at all: two of our own tools disagree about one frame, and until they agree
the levels above 17 have no usable oracle in this repository.

## Reproducing

    F=$HOME/.hermes/cache/scratch/brcmp/bin/lib.bin     # 3 MB prefix of libLLVM.so.21.1
    for L in 1 2 3 4 5 7 9 12 17 18 19; do
        printf 'L%-2s ' "$L"; scripts/seqparity.sh "$L" "$F" | tail -2
    done

`seqparity.sh` exit status 2 means the question was not asked — a missing tool, a missing reference,
or a refused level — and is not a pass.
