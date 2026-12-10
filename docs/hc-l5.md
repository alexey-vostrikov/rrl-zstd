# Level 5: the hash-chain search, from 2.43x to 2.33x

Measured with `scripts/ir-parity.sh` and `callgrind` on `corpus/README.md`, 5 953 bytes,
level 5 (greedy, hash chain, `mls` 4). Instruction counts are deterministic; no timing
appears here. The frame is byte-identical before and after (corpus parity 90/90, window
slide 114/114, determinism PASSED).

## The starting profile

`hc_candidate_at` was 790 361 Ir, 33.16% of the whole run and about 42% of the work above
the process baseline. The rest of the level-5 band was 1.34x-2.43x; `README.md` was the
worst cell at 2.43x.

Callgrind attributes the inlined body to that one symbol. Splitting it by address (the
out-of-line copy and the copies inlined into `next_sequence`/`hashed_candidate_at` all carry
the same function identity) gives:

| phase | our Ir | reference Ir |
|---|---:|---:|
| prologue, wrapper, `find_best` setup, insert preheader | 328 644 | 164 322 |
| catch-up insert loop | 124 824 | 74 371 |
| target hash | 24 344 | 27 387 |
| leg between the target hash and the chain loop | 36 299 | 14 482 |
| chain walk (including the count calls) | 208 761 | 66 346 |
| tail | 65 014 | 33 611 |
| total | 787 886 | 380 519 |

The reference column is `ZSTD_HcFindBestMatch_noDict_4.constprop.0` from the same
`zstd_lazy.c` (3 043 calls, 5 944 inserted positions in both). Its own phase split is
`setup` 164 322, `catchup` 74 371, `target` 27 387, `chain` (with `count`) 66 346,
`tail` 33 611, and 14 482 in the leg between the target hash and the chain loop.

## The hypothesis that was rejected

The hypothesis was that the reference keeps a two-slot `hashCache` with `hash4Index` and
`accel`, and that the next position's hash is taken from it when the previous one produced
`ml >= 3`.

It does not exist on this path. In zstd 1.6.0 `hashCache` is `ZSTD_row_nextCachedHash` in the
row matcher (`ZSTD_row_fillHashCache`, `zstd_lazy.c:851-897`), used by
`ZSTD_RowFindBestMatch`; `ZSTD_HcFindBestMatch` (`zstd_lazy.c:667`) computes
`ZSTD_insertAndFindFirstIndex_internal` and hashes every catch-up position exactly as this
port does. `hash4Index` and `accel` do not appear in `lib/compress` at all.

The line profile says the same thing independently: hashing (the insert loop's `hash_ptr`,
its multiply/shift, and the target hash) is 42 000-66 000 Ir, about 3-8% of the cell. A cache
that removes the target hash saves at most 24 344 Ir, 3% of the run. The other 92% of
`hc_candidate_at` is setup, range checks and the chain walk. The hypothesis was discarded
and the work went to those.

## What changed

1. The `match_index == 0` test at the bottom of the chain walk was removed. `low_limit` is
   never below `WINDOW_START_INDEX` (2), and zero is the tables' empty sentinel, so the loop
   condition already rejects it. The reference has no such test either.

2. The `if match_pos < curr` branch was replaced by a guard that breaks. Every chain entry
   is below the cursor by construction, so the test could never be taken, but it also kept
   the compiler from knowing that the candidate's word lies below the cursor's word.

3. The cursor's four-byte probe word depends on `ml`, not on the candidate. It is now read
   once before the walk and refreshed only when a candidate improves `ml`. The prefix it was
   read from ends four bytes past that word, so the candidate's word is inside it and its
   slice needs no second range check.

4. `find_best`'s setup (`low_limit`, `min_chain`, `attempts`, `best`, `iend`) was moved below
   the catch-up insert. Those values used to be live across the insert loop and forced the
   compiler to spill the chain and hash base pointers, reloading one per inserted position.

5. The insert loop holds `&mut self.chain` and `&mut self.hash` in locals, and the key width
   and hash log are copied out of `self` before the loop.

6. `[profile.release] lto = "fat"`. Cross-crate inlining removes the remaining library
   boundary calls in the encoder. `panic = "abort"` would save another ~3 000 Ir but makes
   `cargo test --release` unable to honour `#[should_panic]`, so it is deliberately not set.

Cumulative effect on `corpus/README.md` at level 5, same frame:

| step | raw Ir |
|---|---:|
| baseline `9e4a433` | 2 383 496 |
| remove the zero test | 2 379 437 |
| remove the dead candidate branch, restructure the loop | 2 353 642 |
| hoist the cursor probe word | 2 343 025 |
| split the insert borrows | 2 335 886 |
| move setup below the insert | 2 300 948 |
| fat LTO | 2 270 482 |

Raw A/B on all twelve level-5 inputs (two binaries, `PROGRAM TOTALS`): every cell fell,
`README.md` by 112 949, `acl-foreign-domains-111` by 89 360, `acl-single-domain-1818` by
71 163; the smallest fall is `acl-default-gpo` at 32 707. With the process baseline
subtracted (`ir-parity.sh 5`) the band is:

| file | our net | ref net | x |
|---|---:|---:|---:|
| `README.md` | 1 795 459 | 771 828 | 2.33x |
| `acl-foreign-domains-111` | 954 491 | 419 753 | 2.27x |
| `acl-delegated-050` | 351 764 | 157 897 | 2.23x |
| `gpo-gpttmpl.inf` | 617 638 | 278 989 | 2.21x |
| `acl-delegated-020` | 220 270 | 100 312 | 2.20x |
| `acl-single-domain-111` | 504 159 | 229 480 | 2.20x |
| `acl-delegated-012` | 187 896 | 81 043 | 2.32x |
| `random-001k` | 289 090 | 140 121 | 2.06x |
| `acl-default-gpo` | 118 450 | 61 532 | 1.93x |
| `random-016k` | 716 357 | 411 956 | 1.74x |
| `periodic-016k` | 299 989 | 195 472 | 1.53x |
| `acl-single-domain-1818` | 1 675 384 | 1 284 921 | 1.30x |

## Why the band stops at 2.33x and not 2.00x

The remaining `hc_candidate_at` is 691 379 Ir under LTO against the reference's 380 519.
The difference is almost entirely what safe indexing costs that the reference's pointer
loads do not:

* every catch-up position's eight-byte read carries a range check: eight instructions on
  the hot path, 5 944 times, about 47 000 Ir;
* every chain step's four-byte candidate read carries a range check, about 3 250 times;
* the prologue/wrapper/setup still re-derives a slice and an `Option` per search, which is
  why the prefix was 328 644 Ir against the reference's 164 322 before the reordering.

Two independent attempts to remove the catch-up range check without `unsafe` failed and
were reverted with measurements: `windows(8)` plus constant-index loads folded the check
away but the iterator's own bookkeeping cost more than it saved (+33 000 Ir), and an
eight-position block that builds the sliding words from two loads did not unroll
(+30 718 Ir). The check cannot be elided by the safe slice API while the length is a
runtime value, and `unsafe` is not allowed in `ruzstd/src/encoding` without the owner's
decision.

Matching the reference's 380 519 Ir would put `README.md` at roughly 1.49 M net, below
2.00x, but it requires unchecked loads. With safe Rust the measured floor of this line of
work is ~2.27-2.33x, and the 2.00x target was not reached. That ceiling is stated here
rather than fitted to the result: the acceptance table above is the real one.
