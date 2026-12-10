# The optimal parser's tree search at levels 16-22

Task `ZSTD-1.29.6`. The metric is `Ir` from callgrind, `-C target-cpu=x86-64`;
unless stated otherwise the input is `corpus/acl-single-domain-1818.bin`
(65 520 bytes, one block) and the numbers are raw `PROGRAM TOTALS`.

## Result

| level | `d977f97` | now | change | stated ceiling |
|---:|---:|---:|---:|---:|
| 16 | 433 233 909 | 352 533 518 | -80 700 391 (-18.6%) | 433 233 915 |
| 19 | 572 155 940 | 490 566 969 | -81 588 971 (-14.3%) | 572 155 972 |
| 22 | 1 793 268 763 | 1 382 707 856 | -410 560 907 (-22.9%) | 1 524 278 476 |

The stated L22 ceiling is met with 141 570 620 Ir of margin. Frames at L16-L22
are byte-identical to the reference (`cmp`, each level), `corpus-parity` is
90/90 and `large-dictionary` is 2/2.

## The work is the reference's, to the unit

`instrumentation` counters and a patched reference `zstd_opt.c` that counts the
same events (`ZSTD_insertBt1` and `ZSTD_insertBtAndGetAllMatches`):

| level | searches ours / ref | nodes ours / ref | compared bytes ours / ref | candidates ours / ref |
|---:|---:|---:|---:|---:|
| 16 | 65 513 / 65 512 | 2 967 791 / 2 967 791 | 2 357 325 / 2 357 325 | 76 648 / 76 648 |
| 19 | 131 026 / 131 024 | 3 154 814 / 3 154 814 | 4 410 906 / 4 410 906 | 141 688 / 141 688 |
| 22 | 131 026 / 131 024 | 14 677 888 / 14 677 888 | 6 444 654 / 6 444 654 | 227 866 / 227 866 |

Insertions, the other candidate for "we update the tree too often": 2 / 2 at
L22 and L19, 0 / 1 at L16 (the reference's single insertion there visits no
node). So the algorithm walks exactly the tree the reference walks; nothing was
collected that the parser did not see, and no extra position was inserted.

## Where the Ir was

The profile's `BtTree::get_all_matches  1 312 718 831 (73.20%)` row is not the
whole cost: the counter it calls is a function of its own.  On the canonical
`d977f97` binary the two rows are

| function | Ir |
|---|---:|
| `BtTree::get_all_matches` | 1 312 718 831 (73.2%) |
| `MatchGenerator::common_prefix_len_words` | 307 442 234 (17.1%) |
| **total** | **1 620 161 065 (90.4% of the run)** |

and a debug-info build shows where the second row's instructions come from:
`slice/index.rs` (sub-slice construction and bounds checks) 178 540 064 and
`uint_macros.rs` (`trailing_zeros`) 155 593 022.  The work table says why that
price was absurd: 14 677 888 node visits compare 6 444 654 bytes, 0.44 bytes
per visit.  Almost every visit ends in the first eight-byte word, and the
generic counter still built two slices, entered a `chunks_exact` iterator, and
went out of line to discover it.

The descent (`BtTree::descend`) had already been given the cheap form in
`97d1938` (`common_prefix_len_from`: one inline word, cold word loop).  The
optimal parser's search had not.

### 56a3647 - the same inline first word in `get_all_matches`

Hoist `data[..iend - base]`, pass the two narrowed tails, use
`common_prefix_len_from`.  `match_length == iend - curr` is already checked
before the branch byte is read, so both indices are in bounds.

`L22 1 793 268 963 -> 1 438 662 151`, `L19 -70 581 892`, `L16 -69 722 957`.

### 0c72808 - the branch byte comes from the word already loaded

The search also needs the ordering at the first differing byte
(`match[matchLength] < ip[matchLength]`), and after 56a3647 it loaded those two
bytes again through two bounds checks.  `common_prefix_len_and_order` returns
both the count and the ordering from `x ^ y`; only the all-equal word (857 304
of 14 677 888 visits) calls the cold counter.  Two details the gates caught:

* the byte index is `8 * (trailing_zeros / 8)`, not the raw bit offset; the
  bit-offset form split a byte and wrote a 2217-byte frame where the reference
  writes 2199;
* when the count reaches the end of the buffer there is no branch byte; the
  helper returns `false` and the caller's end check stops first.  Without that
  the 64 MiB `large_dictionary` fixture panicked at 262 146 of 262 146 bytes.

`L22 1 438 662 151 -> 1 382 707 856`, `L19 -11 007 111`, `L16 -10 977 440`.

On the canonical binary the two rows are now 1 185 600 633 + 18 083 562 =
1 203 684 195 Ir (87.1% of the run): 82.0 Ir per node against the reference's
43.1 (632 989 530 Ir over the same 14 677 888 visits).  The same work, still
about 1.9x the price per step.  What is left is the loop's own book-
keeping (budget, two `Option` slot tags, four pointer writes) and the
`read64` bounds checks; no further change in this task moved the frame-free
part of that below the acceptance line by more than the two above.

## A note on the 333 360 697 yardstick

The reference this repository measures against (`scripts/ir-parity.sh`, pinned
zstd 1.6.0 `libzstd.a`, `ZSTD_compress2` with the size known) reports L22 net
`813 492 452` Ir on this input, not 333 360 697.  The stated number reproduces
almost exactly as the reference's **L19** net (`329 282 400`), so it looks like
an L19 measurement labelled L22.  Against the reference actually built here the
L22 ratio is `1 382 208 446 / 813 492 452 = 1.70x`; against the stated number
it is `4.15x`.

## Levels 1-13: raw totals of the two binaries

The new binary has three more dynamic relocations, and the extra `.text` moves
the end of `.bss` across a page boundary, which moves the program break and with
it every heap address.  Either alone shifts the raw Ir of a cell that executes
no changed instruction.  For the A/B the baseline binary is therefore padded in
`.bss` only, by 552 bytes, so that its last `PT_LOAD` ends at the same address
as the new binary's (`0x8d0c2`) and the heap starts on the same page.  The
padding adds no instruction and no relocation; it only removes the layout
accident.  Both binaries run in fresh output directories: reusing one makes the
second run skip `mkdir` and take a different `fs::write` path, worth up to
~350 Ir on level 1 and mistaken for a compiler difference in the first version
of this table.

Raw `PROGRAM TOTALS`, base `d977f97` (BSS-matched) against the final binary:

* L1: +27 to +47 Ir across 15 inputs (0.002-0.01%);
* L3, L5: +27 to +47;
* L9: +23 to +47;
* L13: -71 to -235 906 Ir, and no cell grows.

The constant ~+40 is the loader's share of the three extra
`String as fmt::Write` vtable relocations (663 -> 666 `R_X86_64_RELATIVE`), not
compressor work: no changed instruction executes at L1-L9, and at L13, which is
`btopt` for this size class, every cell improves.  Full raw table:

| level | file | base (BSS-matched) | current | raw diff |
|---:|---|---:|---:|---:|
| 1 | `acl-default-gpo.bin` | 545,260 | 545,307 | +47 |
| 1 | `acl-delegated-012.bin` | 559,815 | 559,862 | +47 |
| 1 | `acl-delegated-020.bin` | 582,662 | 582,709 | +47 |
| 1 | `acl-delegated-050.bin` | 661,849 | 661,896 | +47 |
| 1 | `acl-foreign-domains-111.bin` | 823,451 | 823,478 | +27 |
| 1 | `acl-single-domain-111.bin` | 693,280 | 693,327 | +47 |
| 1 | `acl-single-domain-1818.bin` | 1,881,145 | 1,881,192 | +47 |
| 1 | `periodic-016k.bin` | 537,207 | 537,254 | +47 |
| 1 | `random-001k.bin` | 618,580 | 618,627 | +47 |
| 1 | `random-016k.bin` | 677,126 | 677,173 | +47 |
| 1 | `gpo-gpttmpl.inf` | 737,430 | 737,477 | +47 |
| 1 | `README.md` | 1,106,048 | 1,106,088 | +40 |
| 1 | `netlogon-logon.bat` | 556,518 | 556,565 | +47 |
| 1 | `netlogon-map.vbs` | 574,501 | 574,548 | +47 |
| 1 | `netlogon-setup.ps1` | 588,292 | 588,339 | +47 |
| 3 | `acl-default-gpo.bin` | 557,448 | 557,495 | +47 |
| 3 | `acl-delegated-012.bin` | 590,802 | 590,849 | +47 |
| 3 | `acl-delegated-020.bin` | 603,181 | 603,228 | +47 |
| 3 | `acl-delegated-050.bin` | 693,009 | 693,056 | +47 |
| 3 | `acl-foreign-domains-111.bin` | 986,548 | 986,575 | +27 |
| 3 | `acl-single-domain-111.bin` | 729,052 | 729,099 | +47 |
| 3 | `acl-single-domain-1818.bin` | 2,136,940 | 2,136,987 | +47 |
| 3 | `periodic-016k.bin` | 606,819 | 606,866 | +47 |
| 3 | `random-001k.bin` | 673,377 | 673,424 | +47 |
| 3 | `random-016k.bin` | 851,839 | 851,886 | +47 |
| 3 | `gpo-gpttmpl.inf` | 842,936 | 842,983 | +47 |
| 3 | `README.md` | 1,460,603 | 1,460,643 | +40 |
| 3 | `netlogon-logon.bat` | 587,991 | 588,038 | +47 |
| 3 | `netlogon-map.vbs` | 629,359 | 629,406 | +47 |
| 3 | `netlogon-setup.ps1` | 658,097 | 658,144 | +47 |
| 5 | `acl-default-gpo.bin` | 595,806 | 595,853 | +47 |
| 5 | `acl-delegated-012.bin` | 664,540 | 664,587 | +47 |
| 5 | `acl-delegated-020.bin` | 696,457 | 696,504 | +47 |
| 5 | `acl-delegated-050.bin` | 826,188 | 826,235 | +47 |
| 5 | `acl-foreign-domains-111.bin` | 1,427,143 | 1,427,170 | +27 |
| 5 | `acl-single-domain-111.bin` | 976,433 | 976,480 | +47 |
| 5 | `acl-single-domain-1818.bin` | 2,152,158 | 2,152,205 | +47 |
| 5 | `periodic-016k.bin` | 777,545 | 777,592 | +47 |
| 5 | `random-001k.bin` | 766,679 | 766,726 | +47 |
| 5 | `random-016k.bin` | 1,193,930 | 1,193,977 | +47 |
| 5 | `gpo-gpttmpl.inf` | 1,092,868 | 1,092,915 | +47 |
| 5 | `README.md` | 2,261,824 | 2,261,864 | +40 |
| 5 | `netlogon-logon.bat` | 667,437 | 667,484 | +47 |
| 5 | `netlogon-map.vbs` | 731,443 | 731,490 | +47 |
| 5 | `netlogon-setup.ps1` | 781,840 | 781,887 | +47 |
| 9 | `acl-default-gpo.bin` | 614,733 | 614,780 | +47 |
| 9 | `acl-delegated-012.bin` | 714,316 | 714,363 | +47 |
| 9 | `acl-delegated-020.bin` | 771,894 | 771,937 | +43 |
| 9 | `acl-delegated-050.bin` | 1,077,827 | 1,077,870 | +43 |
| 9 | `acl-foreign-domains-111.bin` | 2,138,944 | 2,138,967 | +23 |
| 9 | `acl-single-domain-111.bin` | 1,656,388 | 1,656,431 | +43 |
| 9 | `acl-single-domain-1818.bin` | 11,642,068 | 11,642,111 | +43 |
| 9 | `periodic-016k.bin` | 718,154 | 718,197 | +43 |
| 9 | `random-001k.bin` | 811,435 | 811,478 | +43 |
| 9 | `random-016k.bin` | 1,790,989 | 1,791,032 | +43 |
| 9 | `gpo-gpttmpl.inf` | 1,411,986 | 1,412,029 | +43 |
| 9 | `README.md` | 3,210,163 | 3,210,199 | +36 |
| 9 | `netlogon-logon.bat` | 705,309 | 705,352 | +43 |
| 9 | `netlogon-map.vbs` | 798,599 | 798,642 | +43 |
| 9 | `netlogon-setup.ps1` | 844,019 | 844,062 | +43 |
| 13 | `acl-default-gpo.bin` | 933,419 | 931,598 | -1,821 |
| 13 | `acl-delegated-012.bin` | 1,271,410 | 1,265,496 | -5,914 |
| 13 | `acl-delegated-020.bin` | 1,631,554 | 1,621,569 | -9,985 |
| 13 | `acl-delegated-050.bin` | 2,804,484 | 2,776,628 | -27,856 |
| 13 | `acl-foreign-domains-111.bin` | 7,469,767 | 7,243,487 | -226,280 |
| 13 | `acl-single-domain-111.bin` | 2,742,528 | 2,737,138 | -5,390 |
| 13 | `acl-single-domain-1818.bin` | 52,066,403 | 52,050,579 | -15,824 |
| 13 | `periodic-016k.bin` | 831,408 | 831,337 | -71 |
| 13 | `random-001k.bin` | 1,433,378 | 1,424,802 | -8,576 |
| 13 | `random-016k.bin` | 12,048,492 | 11,812,586 | -235,906 |
| 13 | `gpo-gpttmpl.inf` | 3,440,816 | 3,421,723 | -19,093 |
| 13 | `README.md` | 8,152,651 | 7,965,639 | -187,012 |
| 13 | `netlogon-logon.bat` | 1,203,864 | 1,202,612 | -1,252 |
| 13 | `netlogon-map.vbs` | 1,294,371 | 1,285,344 | -9,027 |
| 13 | `netlogon-setup.ps1` | 1,427,210 | 1,419,128 | -8,082 |