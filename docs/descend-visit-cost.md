# The cost of one `BtTree::descend` visit

All numbers are instruction counts (`Ir`, callgrind, `-C target-cpu=x86-64`) and,
unless stated otherwise, raw `PROGRAM TOTALS` of the two binaries on the same input.

## Where the baseline went

At `72d27b4`, `acl-single-domain-1818.bin` at level 13 cost 62 158 734 Ir. The tree
counters agree with the reference to the unit: 416 765 visits and 2 090 303 compared
bytes. Per visit the profile split as

| row | Ir | per visit |
| --- | ---: | ---: |
| `BtTree::descend` (self) | 44 717 758 | 107.3 |
| `MatchGenerator::common_prefix_len_words` | 9 789 431 | 23.0 |

The loop body (`0x4b8d0..0x4ba8d` in that build) executed about 95 instructions per
visit, and it did not keep its state in registers across the comparison call. The
disassembly showed the call saving and restoring

* `r9d`, the remaining budget, through `0x1c(%rsp)`;
* `r10`, the slot that still has to be nullified (`smaller_ptr`), through `0x50(%rsp)`;
* `r14`, the other slot (`larger_ptr`), through `0x48(%rsp)`;
* `r11`, the `nodes` pointer, through `r14`;

and reloading `base` (`0x10(%rsp)`), the `data` pointer (`0x38(%rsp)`), `iend`
(`0x8(%rsp)`), `best_length` (`0x70(%rsp)`) and `match_end_idx` (`0x68/0x60(%rsp)`).

That is a call-ABI cost, not an aliasing accident: the `nodes` slice was already a
local `&mut [u32]` and `data` a shared `&[u8]`. What made the step expensive was that
the whole comparison - including `count_forward`'s `saturating_sub`, its `max` of the
two positions and two slice-bound checks - lived behind an out-of-line call.

## Negative result: inlining the whole counter

Putting `#[inline(always)]` on `common_prefix_len_words` made both level-13 cells
worse:

* `acl-single-domain-1818`: 62 158 734 -> 62 933 726 (+1.25 %);
* `random-016k`: 12 046 771 -> 12 300 139 (+2.10 %).

The descent's loop then carries the word loop and the byte tail as well, and the
larger loop costs more than the call it replaces. The attribute was not kept.

## Accepted steps

1. `eb91124`: pass the two already-narrowed tails to `common_prefix_len_words`.
   `match_index < curr` and `curr + match_length <= iend` are loop invariants, so the
   counter needs no bound of its own. `acl` 62 158 734 -> 57 314 640 (-7.79 %);
   `random-016k` unchanged.
2. `97d1938`: compare the first eight-byte word inline (`common_prefix_len_from`) and
   keep the word loop and byte tail in a `#[cold]` function. The average visit compares
   five bytes, so the first word is the whole comparison almost every time.
   `acl` 57 314 640 -> 52 063 406 (-9.16 %, -10 095 328 from `72d27b4`); `random-016k`
   unchanged.

Against the reference's 33 201 087 net Ir the acl cell is 1.55x, down from 1.86x.

## Regression proof

`scripts/ir-parity.sh` subtracts a per-binary start-up baseline, so its small-cell
differences move with that baseline. The A/B evidence is raw totals of the two
binaries on the same input. Across all twelve corpus files at L1/L3/L5/L9/L13 every
cell is either improved or differs by exactly +91/+111 Ir, the loader's share after
the binary changed: both binaries on a one-byte input differ by +118 Ir. The cells
that do run this descent improve; no cell grows by compressor work.
