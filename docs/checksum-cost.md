# The frame checksum: 0.72 Ir/byte against twox's 0.75, not against 0.97

Task `ZSTD-1.29.8`. The metric is `Ir` from callgrind, `-C target-cpu=x86-64`. The question was why
replacing `twox-hash` with our own XXH64 gave only 0.3 % end to end when the isolated profile said
the hash was a third cheaper. The short answer is that the isolated comparison was against the C
reference's `ZSTD_XXH64_update` (0.969 Ir/byte), while the code actually replaced was `twox-hash`
at 0.752 Ir/byte. The replacement buys 0.031 Ir/byte, and that is 0.12 % of a level-5 run on the
65 520-byte ACL input and 0.68 % in the best corpus cell, not 2.4 %.

## How the two profiles were taken

Both binaries are built from `f66d753` with `scripts/build.sh ir` (same rustc, same
`-C target-cpu=x86-64`, fat LTO). The "before" binary differs by one edit only: `frame_compressor`
and `ContentChecksum` use `twox_hash::XxHash64::with_seed(0)` instead of `crate::xxhash64`. Nothing
else in the tree is touched, so the delta is the checksum implementation and its layout.

Each run is:

```sh
valgrind --tool=callgrind --callgrind-out-file=/tmp/i.out framedump /tmp/out <level> <input>
callgrind_annotate --threshold=100 --auto=no /tmp/i.out > ann.txt
```

`--auto=no` keeps annotate from parsing source and `--threshold=100` annotates the whole profile.
On these runs annotate printed exactly **one** `PROGRAM TOTALS` line and its number equalled the
file's own trailing `totals:` line (checked for every cell below), so there was no multi-part
split to sum and no dependence of the total on how much of the file was annotated. The 1-byte
input is profiled at the same level and subtracted from the same side, because the binary's layout
and process start-up are not the compressor.

The staged layout shift is real but small for this pair: the before binary's 1-byte baseline is
7-8 Ir higher than the after binary's at every level (461 343 vs 461 336 at level 1, 475 311 vs
475 303 at level 5). It is subtracted anyway; it cannot mask a 2 033-Ir effect and does not create
one.

## Both profiles, one cell

`corpus/acl-single-domain-1818.bin` (65 520 bytes, one block), level 5:

| | before (`twox-hash`) | after (ours) | before - after |
|---|---:|---:|---:|
| `PROGRAM TOTALS` | 2 118 980 | 2 116 939 | 2 041 |
| 1-byte baseline | 475 311 | 475 303 | 8 |
| **net Ir** | **1 643 669** | **1 641 636** | **2 033** |
| hash `write` (self) | *inlined into `encode_block`* | 47 124 | |
| hash `finish` (self) | *inlined* | 111 | |
| hash pass, end to end (1 call) | 49 268 = 47 235 + 2 033 | 47 235 | 2 033 |
| hash pass, isolated harness | 49 296 | 47 248 | 2 048 |
| hash share of net | 3.00 % | 2.88 % | |
| hash Ir/byte | 0.752 | 0.721 | 0.031 |

`callgrind_annotate --tree=caller` shows `XxHash64::write` called **once** from `encode_block`
(1x, 47 135 inclusive), which is one call per 65 520-byte block. On the before side there is no
symbol: LLVM inlined twox's write into `encode_block`, whose self cost is therefore 65 822 against
16 678 after, +49 144. That is the same inlined pass: it is within 152 Ir (0.3 %) of the isolated
49 296, the residue being the call and `finish` framing. The end-to-end delta of 2 033 puts twox
at 49 268, within 28 Ir (0.06 %) of the isolated number; the isolated delta of 2 048 differs from
the net 2 033 by 15 Ir (0.7 %).

The same cell at level 1, where the encoder itself is cheapest and the hash share is largest
(`corpus/periodic-016k.bin`, 16 384 bytes):

| | before | after |
|---|---:|---:|
| net Ir | 73 699 | 73 195 |
| hash pass (1 call) | 12 402 end to end / 12 409 isolated | 11 898 |
| hash share | 16.8 % | 16.3 % |
| delta | 504 Ir = 0.68 % | |

## The isolated harness: ours vs twox vs C

A temporary example, built into the same binary, hashed one 65 520-byte input `n` times through
`content_checksum` (ours) and through `twox_hash::XxHash64` (theirs), with `n=1` and `n=101`; the
difference divided by 100 is one call, and process start-up cancels:

| implementation | Ir per call | Ir/byte | vs ours |
|---|---:|---:|---:|
| ours (`crate::xxhash64`) | 47 248 | 0.721 | - |
| `twox-hash` 2.1.5 | 49 296 | 0.752 | +4.2 % |
| C reference `ZSTD_XXH64_update` | 63 513 | 0.969 | +34.4 % |

The C row is `ZSTD_XXH64_update` on the same input in a profile of `oneshot-c` (level 5):
`1 491 731` total against `206 850` for a 1-byte input, with `ZSTD_XXH64_update` 63 513 and
`digest`/`reset` another 134. That is where the "0.97 against 0.72" came from. It describes the C
implementation, and never described the crate the port replaced. Twox is only 4.2 % slower than
ours, so the largest end-to-end gain this replacement can have is 4.2 % of the hash's share.

## The share is 2.9 %, not a third

On the level-5 ACL run the whole hash is 47 235 of 1 641 636 net Ir, 2.88 %. A replacement that
removes 4.2 % of it therefore removes 0.12 % of the run, which is the 2 033 Ir above. Even a free
checksum on that cell would be worth under 3 %. At level 1 on `periodic-016k` the hash is 16 % of
the run and the measured saving is 0.68 %; that is the corpus's best cell, not 2.4 %.

The same cancellation appears per byte across the corpus. Both binaries over 15 inputs at levels
1/3/5/9, each cell with its own level's 1-byte baseline and the same output-directory shape (raw
rows in `docs/checksum-cost.tsv`):

| input size | cells | mean (before - after) / byte | range |
|---:|---:|---:|---:|
| 172 B | 4 | -0.032 | -0.035..-0.029 (layout noise; the hash is under 1 Ir) |
| 392-624 B | 8 | 0.0063 | 0.0026..0.0096 |
| 678-1 024 B | 16 | 0.0223 | 0.0179..0.0244 |
| 1 508-5 953 B | 20 | 0.0281 | 0.0239..0.0304 |
| 16 384 B | 8 | 0.0308 | 0.0307..0.0308 |
| 65 520 B | 4 | 0.0310 | 0.0310 |

The saving is 0.031 Ir per input byte once the input is big enough for the two hashes to be the
only difference, exactly `(49 296 - 47 248) / 65 520 = 0.03125`. Across all 60 cells the mean is
0.047 %, across the 12 cells of at least 16 KiB it is 0.19 %, and the maximum is 0.679 %
(`periodic-016k`, level 1). The old "0.3 % average, best 2.4 %" table is not reproducible with
the code it named: the 2.4 % cell is the one measured above at 0.68 %, and 0.3 % would require
twox to be about 0.90 Ir/byte rather than its measured 0.752.

## The copy audit on the write path

`callgrind_annotate --tree=caller` on the level-5 ACL run, `__memcpy_avx_unaligned_erms` totals
203 702 Ir of 2 117 109 (9.6 %), and its callers are:

| caller | calls | Ir | what it is |
|---|---:|---:|---|
| `Matcher::commit_space` | 2 | 131 086 | the block into the matcher's window (two 65 520-byte copies on this input) |
| `read_block_from` | 1 | 65 543 | source file into the block vector |
| `write_payload` | 5 | 757 | Huffman/sequence payload assembly, small slices |
| `framedump::main` | 10 | 595 | `fs::read`/`fs::write` and path strings |
| `encode_block` | 2 | 496 | the compressed block pushed into the drain |
| `BitWriter::append_bytes` | 2 | 70 + 231 | 70 Ir self, 231 Ir of `memcpy` for the literal payload |
| `XxHash64::write` | 1 | 11 | the 16-byte tail of a non-stripe input |

So on levels 1-13 the frame write path is not where copies are. `BitWriter::append_bytes` is the
only one of the three with a self row: 70 Ir for two calls, plus 231 Ir of `memcpy` for the bytes
it moves. `BitWriter::flush` is inlined and has no self row; it emits at most the seven whole bytes
held in `partial` and its output goes through the same extends. `Matcher::get_last_space` is
inlined and returns a slice: on this path its only consumer is the RLE check, which this input does
not reach, and it copies nothing. The 197 KB is two full-block copies that both binaries pay
equally: the source into a vector, and that vector into the matcher's window.

There is one avoidable full-block copy, and it is only on the split path (`Strategy::BtOpt`,
`BtUltra`, `BtUltra2`, i.e. levels 16-22, or a non-zero `targetCBlockSize`):
`compress_block_split` starts with `state.matcher.get_last_space().to_vec()` because it then needs
`&mut state` for `collect_sequences`. On the level-19 ACL profile the memcpy total is 269 486:
`commit_space` 131 086, `read_block_from` 65 543, and `encode_block` 66 052 over three calls, of
which 65 520 is that clone and the rest is the compressed block. At level 19 the run is
490 535 803 Ir, so the clone is 0.013 % (0.019 % at level 16, 0.005 % at level 22). It is not the
hash and it is identical in both binaries. It is left in place: removing it needs a borrow split
through `collect_sequences` and `write_payload`, and 0.013 % does not pay for that risk. It is
recorded here so the next profile does not attribute it to something else.

## Does the isolated third converge with the end to end?

Yes, once both sides are measured against the same baseline. The isolated comparison that gave "a
third cheaper" was ours against C; it is not a quantity the end-to-end run could show, because the
port never shipped C's hash. Against twox the isolated saving is 4.2 %, and multiplying it by the
measured share gives the end-to-end cell: 4.2 % x 2.9 % = 0.12 % on the ACL at level 5 (measured
0.124 %, 2 033 / 1 643 669) and 4.2 % x 16.8 % = 0.70 % on `periodic-016k` at level 1 (measured
0.68 %, 504 / 73 699). The two profiles and the isolated harness agree to within 15 Ir on the ACL
and 7 Ir on `periodic-016k`; there is no missing effect left to explain. The 0.3 % in the task's
premise is the average of a matrix whose best cell was 2.4 %; the same matrix rebuilt with the
actual twox binary averages 0.047 % and peaks at 0.679 %.

## What was wrong with the earlier story

1. **Twox was never 0.97.** It is 0.752 on the same input. The 0.97 is the C implementation's
   price, and the 26 % gap to 0.72 is a comparison between our code and code this crate does not
   ship.
2. **Annotate did not split these profiles.** Each run had one `PROGRAM TOTALS` equal to the
   file's `totals:`; the failure mode is real in general but is not what happened here.
3. **The hash is not a third of the run.** It is one call per block, 0.72 Ir/byte, 2.9 % of the
   level-5 ACL run and 16 % of the cheapest level-1 cell. The rest of the encoder is the other
   97 %.
4. **Baseline shift is 7-8 Ir here, not 2 000.** It was subtracted regardless; it neither hides
   nor creates the 2 033 Ir.

The earlier matrix's 0.3 % average and 2.4 % best cell are therefore not evidence that something
masked the effect. The effect is what the two implementations' measured per-byte costs allow, and
the replacement is correctly described as a dependency and control change, not a speed win.

## `twox-hash` in the feature graph

The zstd path does not call twox any more. It remains in two places, both recorded rather than
assumed:

* `lz4` needs it for `XXH32` in `src/encoding/lz4` and `src/decoding/lz4` - that is production
  code, so `lz4 = ["dep:twox-hash"]` and the dependency is optional. `cargo tree
  --no-default-features --features std` lists `ruzstd` alone, with no `twox-hash`; `--features lz4`
  lists it.
* The unit tests pin our XXH64 against twox for every length 0..=80, and the lz4 tests build
  frame headers with its XXH32, so `twox-hash` is a dev-dependency as well. It is not a dependency
  of a default build.

## Files and gates

The only source change outside documentation is the feature split above. Frames are unchanged,
checked with `cmp` and not by size: a CLI built from `f66d753` and the new CLI produce identical
frames in 120 of 120 cells (15 corpus files, levels 1/5/9/19, default and `--single-thread`), and
`corpus-parity` against the reference is 90/90. The complete gate set passes: windows 114/114 in
both layouts, `param-grid` 70/70 in both, `patch-from-matrix` 64/64 in both, `large-dictionary`
2/2, tests 562 passed, clippy 0, fmt ok. The `hash,std` build without `lz4` also passes its 291
unit tests after the split.
