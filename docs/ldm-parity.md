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

The streams agree up to input 454 021 and converge again at 454 133; the whole difference is one
decision inside an LDM literal segment:

    reference  13 literals        454021 .. 454034,   then off=3903 ml=99  -> 454133
    ours       off=84 ml=12       454021 .. 454033,   then 1 literal, off=3903 ml=99 -> 454133

We take a twelve-byte match at offset 84 where the reference writes thirteen literals; the long
match that follows is the same on both sides and starts one byte later here because of it.

Two readings that were wrong before this one, both corrected by traces rather than argument:

- "our segment bound is not the reference's" - no. Printing every segment the encoder hands the
  block compressor shows `lit_end=454063` before the 99-byte long match, which is the reference's
  `iend = 454065` in its own index space (it reserves two bytes at the front,
  `ZSTD_WINDOW_START_INDEX`). Segments agree.
- "the difference is at 454 052 and is a repeat" - no. The divergent sequence *ends* at 454 133; the
  decision is at 454 021, and the offset is 84, not a repcode. Summing `(lit, match)` columns gives
  endpoints, not starts; reading a row as a start moves every conclusion by one sequence.

So the question left is a single probe: why this crate searches at 454 021 in a segment that ends at
454 063 while the reference does not - the reference's loop bound there is `ilimit = iend - 16`, and
454 021 is well inside it, so the answer is not the bound but what the loop found and rejected.

The instrument for it already exists: the debug copy of the reference prints `LOOP ip=... ilimit=...
iend=... off1=... off2=...` for its own index space, and this crate's `TRACE_POS` prints what its
search returned. Comparing the two at 454 021 (reference index 454 023) is the next step.
