# Changelog

This document records the changes made between versions, starting with version 0.5.0

# After 0.9.1 (Current)

* Clippy: the all-targets, all-features gate (`cargo clippy --all-targets --all-features -- -D warnings`)
  is clean, down from 38 distinct diagnostics to 0. One `dead_code` was real: the
  `raw_dict_source_5000` test helper was compiled into the non-test library, and is now gated with
  `cfg(all(test, feature = "dict_builder", feature = "std"))`. The remaining 37 were test-code
  rewrites across the lib-test and bin-test targets (27 and 10 respectively), including removed
  no-op self-assignments. Three test helpers with fixed parameter lists keep a local
  `#[allow(..., reason = ...)]` (`gall_run`, `ofp_call`, `file_info`); there is no global
  suppression and product code is untouched. The workspace suite with the CI feature set is clean
  as well.

* Tests: the two in-test watchdog families now wait 90 s instead of 30 s. Under the three-shard q8
  load a healthy heavy test can take 18.26 s (`every_numeric_level_compresses_and_round_trips`)
  or 16.63 s (`test_encode_corpus_lazy_levels`), so the 30 s deadline occasionally fired and
  `std::process::exit(101)` dropped the unmutated baseline before `failures:` was printed. The 280
  `with_deadline` call-site literals in the eight files that take a `seconds: u64`, the four
  hardcoded `from_secs(30)` definitions in `cli/bench.rs`, `frame_decoder_edges.rs`,
  `sequence_execution.rs` and `stream.rs`, and `with_watchdog` in `ruzstd/src/tests/mod.rs` now use
  90 s (all 340 `with_deadline` call sites in total), still well below the mutation queue's 600 s
  per-mutant timeout. Product code is untouched.

* Mutation baseline: the q8 measurement across all 55 `ruzstd/src` files is complete on snapshot
  `5cd6fe1`: 10283 sites, 9511 caught, 477 missed, 2 timeout, 293 unviable, weighted score
  **0.952** (mean per-file 0.938, 24 files at 1.000). Both timeouts are in `cli/bench.rs`; the
  other 54 files have none. The 477 missed are classified as 392 equivalent/non-observable,
  62 phantoms outside the measured surface (59 `instrumentation`, 3 `cfg(not(feature = "std"))`)
  and 23 unreachable. The `encoding/match_generator.rs` verdict (4195 sites, 3928/234/0/33 =
  0.944) was recorded in a separate commit; the other 54 table rows matched `results.tsv` and the
  `done/` markers. Details are in `docs/mutation-baseline.md`.

* Metrics: the exact-duplicate report is now classified instead of chased to zero. On the
  shipped surface the number is **1.2 %** — 33 groups, 81 units, 368 lines of 30 336 — down
  from 2.4 % (51 groups, 170 units, 742 lines). Twenty groups were our own repeats and were
  generalized one commit at a time (error `From`/`source` impls, instrumentation counters,
  shared FSE/Huffman bit helpers, the lz4 checksum, the CLI read paths); the remaining groups
  are the reference's deliberately parallel fast/dfast strategies (5), named-API-residual groups
  (3) and shape coincidences that `cargo-dupes` normalizes into one fingerprint (25). No frame
  changed: `corpus-parity` is 90 of 90 after every commit. `cargo-dupes --exclude-tests` does
  not follow an out-of-line `mod tests;`, so `scripts/metrics.sh` now also passes
  `--exclude tests`; that removes 29 units, one 12-line group. The table, the class-«a»
  reasons and the deferred gates are in `docs/duplicates.md`.

* Decoder: v0.7 frames decode. `frame_v07.zst` (178 bytes) produces the registered 239-byte
  `block.txt` byte for byte through `decode_all`, the CLI and `decompress_chunk`, so the supported
  legacy fixtures are **6 of 6** (v0.2-v0.7). v0.1 remains the named
  `UnsupportedLegacyVersion { version: 1 }` because its on-disk magic is big-endian, a separate
  decision from the little-endian v0.2-v0.7 family.

  The fixture is **direct mode**: byte 4 is `0x20` (`dictID`/checksum/reserved clear, bit 5 set,
  `fcsID` 0), so there is no window byte and byte 5 is the one-byte content size `0xEF` = 239.
  The header is six bytes and `windowSize` is the content size, 239. The fractional-window branch
  cannot be reached by this fixture; it is covered by synthetic frames.

  v0.7 is the v1.x header, not v0.6 with extra fields:

  * `windowLog = (windowLogByte >> 3) + 10` (the third value of this minimum, after 11 for
    v0.4/v0.5 and 12 for v0.6), with a fractional window
    `windowSize = base + base/8 * mantissa`;
  * the descriptor is parsed through the v1.x `FrameDescriptor`: bits 0-1 `dictID` (0/1/2/4 bytes),
    bit 2 `checksumFlag`, bit 3 reserved (`0x08`), bit 5 `directMode`, bits 6-7 `fcsID`;
  * a direct-mode frame has no window byte and always carries at least a one-byte content size;
  * `fcsID` 1 stores `LE16 + 256`, 2 stores `LE32`, 3 stores `LE64`; a window or content size above
    `1 << 27` is the named `WindowSizeTooLarge`, and a log above 27 is `WindowLogTooLarge`.

  Literals-block type `1` changed meaning at the same number: v0.5/v0.6 `IS_PCH` (a precomputed
  dictionary table, still refused) became v0.7 `lbt_repeat` (the frame context's table). The new
  `literal_type_one` parameter selects the arm. A fresh Huffman block builds the table into
  `LegacyFrameContext` and sets `litEntropy`; `lbt_repeat` reads only `litSize`/`litCSize` and
  reuses that table. A repeat before any fresh block is the named
  `HuffmanTableNotInContext { block_index }`. `HuffmanTableScope::FrameContext` is therefore live
  and `HuffmanTableScope` no longer has an unimplemented variant.

  The frame context also carries what v0.7 shares between blocks: the three sequence tables
  (`fseEntropy`, so type 2 `STATIC` now reuses a previous block's table) and the three repeat
  offsets, which start at `[1, 4, 8]` instead of v0.6's `[1, 1, 1]`. v0.6 still resets them per
  block. v0.7's `OF_base` is algebraically v0.6's with two subtracted, so the sequence decoder is
  shared; the offset/repeat predicate agrees for every reachable code.

  Header, dictionary and checksum fields are exposed as `legacy_window_size`,
  `legacy_dictionary_id`, `legacy_checksum_flag`, and `content_checksum_flag` now reflects the
  v0.7 descriptor bit. A non-zero dictionary id is read and reported but not enforced: this
  decoder has no legacy dictionary API. v0.7 keeps its checksum in the end-block header rather
  than as four trailing bytes; the one-shot reference only updates its hash and never compares it,
  and neither does this decoder.

  The final schema table is in the `legacy.rs` module documentation, one row per element and one
  column per version including v0.1, which is outside the decoder.

  Synthetic coverage the fixture cannot provide: direct and non-direct headers, the fractional
  window at logarithms 10/11/25, all dictionary-id widths, all content-size field lengths, the
  reserved bit both ways, and both window limits. The repeat proof builds a large four-stream
  Huffman block (which makes the reference build an X4 table) followed by a block that reuses that
  table on 500 new literals; the reference's output is 8 692 bytes and matches the expected bytes
  exactly. The negative frame starts with the repeat and returns `HuffmanTableNotInContext`.

  Mutation proof in a separate tree and target directory:
  `.work/zstd67-red-window.txt` changes the v0.7 window minimum from 10 to 11 and
  `v07_non_direct_window_is_fractional_and_starts_at_ten` fails (`Some(11)` against `Some(10)`);
  `.work/zstd67-red-huffman.txt` stops setting `litEntropy` and
  `v07_repeated_huffman_table_decodes_across_blocks` fails with
  `HuffmanTableNotInContext { block_index: 1 }`. Both exit 101.

  Gates: corpus 90/90; windows 114/114 default and 114/114 `--single-thread`; param-grid 70/70 in
  both layouts; patch-from 64/64 in both; large-dictionary 2/2 (1 ignored); dict-parity 18/18;
  legacy-fixtures 8/8; tests 669 dev / 668 release, 0 failed; clippy 0 with `-D warnings` (workspace
  and `--no-default-features`); fmt clean; `cargo check -p ruzstd --no-default-features` green;
  no `unsafe` added. Logs are under `.work/zstd67-*`.

* Decoder: v0.6 frames decode. `frame_v06.zst` (178 bytes) produces the registered 239-byte
  `block.txt` byte for byte through `decode_all`, the CLI and `decompress_chunk`, so the supported
  legacy fixtures are **5 of 5** (v0.2, v0.3, v0.4, v0.5, v0.6). v0.7 still returns
  `UnsupportedLegacyVersion { version: 7 }`.

  The v0.6 header is six bytes, not five: descriptor `0x42` selects one content-size byte,
  `0xEF` = 239, and `windowLog = (0x42 & 15) + 12 = 14`. The absolute window base really moved
  from 11 to 12, and descriptor bit 5 is the only reserved bit. The content-size field is read and
  applied: descriptor bits 6-7 select 0/1/2/8 bytes, the two-byte spelling stores `size - 256`,
  and a mismatch is the named `LegacyDecodeError::ContentSizeMismatch { declared, actual }`.
  Tests cover all four field lengths and both one-byte and eight-byte mismatches.

  Descriptor bit 4 measured differently from the task's premise. `zstd_v06.c` calls it
  "minmatch 4(0) or 3(1)", but `ZSTDv06_getFrameParams` stores only `windowLog` and
  `frameContentSize`, and `ZSTDv06_decodeSequence` hardcodes `MINMATCH` = 3. Setting bit 4 on the
  fixture leaves the reference decoder's 239-byte output unchanged (built `zstd_v06.c` and compared
  directly), and the fixture needs 3: using 4 produced 253 bytes, exactly one extra byte for each
  of its 14 sequences. v0.6 therefore keeps `min_match: 3`; bit 4 is outside the reserved mask
  (`0x20`), so it is accepted but does not move match length. The `min_match_from_descriptor`
  field stays in `LegacyFormatParams` for versions that do consume such a selector.

  The task's "does not change" table was incomplete for decoding. The fixture proved five further
  differences, all parameterised rather than branched on a version in the frame loop:

  * sequence section: v0.6 removed the `dumps` field (`dumps_field: false`); length extras above
    the base tables are in the sequence bitstream;
  * `MaxLL`/`MaxML`/`MaxOff`: 35/52/28, not v0.5's 63/127/31
    (`max_literal_length`, `max_match_length`, `max_offset_code`);
  * a "raw" sequence table means the default FSE distribution at logs 9/8/9, not the fixed
    six/five/seven-bit table (`RawSequenceTable::DefaultNorm`);
  * repeat offsets: three values with the reference's exchange-and-rotate rules instead of one
    (`RepeatOffsetSchema::Triple`);
  * sequence-bit order: peek LL, ML and Off, read offset extras, then ML and LL extras, then
    update LL, ML and Off (`SequenceDecodeOrder::V06`).

  The Huffman table reader also selects by parameter: v0.5 keeps the old state-zero FSE weight
  termination, while v0.6 uses the shared v1.x/v0.6 bitstream-overflow reader
  (`HuffmanTableReader`). The literals header itself is v0.5's, and the FSE table-type numbers
  remain `0` raw, `1` RLE, `2` static, `3` dynamic.

  `NbSeqSchema::EscapedMarker` is now live: first byte `0xFF` reads a little-endian `u16` and adds
  `LONGNBSEQ` (`0x7F00`). The unit test pins `0x7F00 + n`, the ordinary `0x80` two-byte form, and
  a cut long form; an end-to-end synthetic frame with `0x7F00 + 1` sequences produces 97 547
  bytes.

  Mutation proof: `.work/zstd64-red-nbseq.txt` changes `LONG_NBSEQ` from `0x7F00` to zero and the
  end-to-end long-count test goes red (11 bytes instead of 97 547). `.work/zstd64-red-window.txt`
  changes v0.6's absolute window minimum from 12 to 11 and the fixture header test goes red
  (`windowLog` 13 instead of 14). The red runs used a separate copy and target directory.

  Gates: corpus 90/90; windows 114/114 default and 114/114 `--single-thread`; param-grid 70/70 in
  both layouts; patch-from 64/64 in both; large-dictionary 2/2 (1 ignored); dict-parity 18/18;
  legacy-fixtures 8/8; tests 660 dev / 659 release, 0 failed; clippy 0 with `-D warnings` (workspace
  and `--no-default-features`); fmt clean; `cargo check -p ruzstd --no-default-features` green;
  no `unsafe` added. Logs are under `.work/zstd64-*`.

* Decoder: v0.5 frames decode. `frame_v05.zst` (184 bytes) produces the registered 239-byte
  `block.txt` byte for byte through `decode_all`, the CLI and `decompress_chunk`, so the supported
  legacy fixtures are **4 of 4** (v0.2, v0.3, v0.4, v0.5). The fifth byte is `00`, so
  `windowLog = (0 & 15) + 11 = 11`; the sequence-count byte at offset 136 is `0x0E`, not the
  one-byte maximum. v0.5 turned out to be a parsing-schema break, not the `IS_HUFv05` constant the
  task expected:

  * literals header: selector in the high two bits, header length in bits 5-4, and a Huffman
    payload that may be one stream or four (`LegacyLiteralsHeader::V05`);
  * sequence-table type numbers: `0` raw, `1` RLE, `2` static, `3` dynamic
    (`SequenceTableEncoding::V05`);
  * `MaxLL`/`MaxML` replacement above 255: shifted little-endian `u16`, optionally extended by one
    high byte (`LengthExtension::ShiftedU16`);
  * `nbSeq`: one byte, `0` means none, `>= 0x80` is `((first - 0x80) << 8) | second`, and `0xFF`
    has no long form (`NbSeqSchema::OneByte`);
  * initial repeat offset and initial sequence offset are both 1, not v0.4's 4;
  * sequence-bit order: v0.5 peeks LL and Off, reads the offset's extra bits, then updates Off and
    LL, then decodes ML (`SequenceDecodeOrder::V05`).

  Each difference is a parameter of `LegacyFormatParams`; no `FrameFormat` branch enters the frame
  loop. The parameter table also gained `min_compressed_block` (11 -> 3) and
  `require_exact_sequence_bitstream` (v0.5 stops on the sequence count, so trailing padding is not
  an error).

  What did **not** become a flag, and why:

  * `IS_HUFv05`: the premise was wrong. `IS_HUFv05`/`IS_PCH`/`IS_RAW`/`IS_RLE` are `0`/`1`/`2`/`3`,
    exactly the same values as `IS_HUF`/`IS_PCH`/`IS_RAW`/`IS_RLE`; only the names differ.
  * Huffman table wire format: the table *syntax* is shared, but the weight stream's FSE
    termination is not. The fixture's table is accepted by the shared `huff0` reader (31 bytes,
    max 8 bits) yet that reader builds 229 weights against the legacy reader's 227 and decodes
    U+2019 as `E4 80 99` instead of `E2 80 99`. v0.5 ends on the FSE state becoming zero; the
    shared reader ends on bitstream overflow. The legacy `read_huffman_table` therefore stays,
    and `v05_huffman_weights_need_the_legacy_fse_termination` records the evidence.
  * Single-stream literals: selected by bit 4 of the block's own literals header, not by a version
    parameter, so it is handled inline.
  * `IS_PCH` (precomputed Huffman table): needs a dictionary's static table; a standalone frame
    cannot reach it, so it is a named refusal rather than a flag.
  * The v0.6/v0.7 `0xFF` long form: `NbSeqSchema::EscapedMarker` is not selected by `params_for`,
    but `decode_nb_sequences` writes it next to `OneByte` so the sole difference is one `if`.
  * v0.5 adds `MINMATCH` to every ML symbol and has no separate `matchLength < MINMATCH` guard, so
    `require_min_match_length` stays false; `op > oend_8` remains a wild-copy guard with no
    counterpart in a `Vec`-buffered decoder.

  Mutation proof: treating `0x7F` as v0.6's `0xFF` long form in the reachable one-byte path turns
  `v05_one_byte_sequence_count_is_not_the_v06_escape` red (exit 101; the mutated count runs past
  the output buffer). The fixture does not contain `0x7F`, so the red proof uses a synthetic
  8-byte compressed block with 127 sequences; its output is `ABCDEFGH` plus 508 `H` bytes. The
  log is `.work/zstd65-red-nbseq.txt`.

  Gates: corpus 90/90; windows 114/114 default and 114/114 `--single-thread`; param-grid 70/70 in
  both layouts; patch-from 64/64 in both; large-dictionary 2/2 (1 ignored); dict-parity 18/18;
  legacy-fixtures 8/8; tests 654 dev / 653 release, 0 failed; clippy 0 with `-D warnings`; fmt
  clean; `cargo check -p ruzstd --no-default-features` green; no `unsafe` added. Logs are under
  `.work/zstd65-*`.

* Decoder: v0.4 frames decode. `frame_v04.zst` (198 bytes) produces the registered 239-byte
  `block.txt` byte for byte through `decode_all`, the CLI and `decompress_chunk`, so the three
  supported legacy fixtures are 3 of 3. The fixture's fifth byte is `00`; `windowLog = (0 & 15) +
  11 = 11` is asserted in `v04_fixture_has_the_minimum_window_log`, not assumed. The header path
  reads the descriptor as `windowLog = (byte & 15) + 11`, refuses a non-zero high nibble with the
  named `LegacyDecodeError::ReservedWindowDescriptorBits { descriptor }` (tested with `0x10`,
  `0x80`, `0xF0`), and names a cut descriptor as `TruncatedFrame { section: FrameHeader }`.
  `LegacyFormatParams` grew `window_descriptor`, `prev_offset_update` (`Always` for v0.2/v0.3,
  `UnlessRepeatWithLiterals` for v0.4 - the `offsetCode | !litLength` repeat rule) and
  `require_min_match_length`; `initial_prev_offset` already carried the v0.4 initial 4.

  Correction to the premise: the reference v0.4 source still sets `sequence.offset = 4`
  (`zstd_v04.c:2936`), merely as a separate statement from `seqState.prevOffset = 4`. "Stopped
  touching `sequence.offset`" is therefore not a v0.3-to-v0.4 behaviour change. Modelling the
  value as `initial_sequence_offset` exposed a real v0.3 bug instead: v0.3's first sequence with
  LL>0 and offset code 0 reads `sequence.offset = 4`, not zero. `ZSTDv03_decompress` gives
  `ABCDEFGHwxyzwxyz`; the old synthetic test expected zero fill and now asserts the reference
  bytes.

  The fixture cannot distinguish most of the parameters (its descriptor nibble is zero and no
  sequence repeats with literals), so the red proofs use synthetic frames built by the tests.
  `v04_prev_offset_update_is_conditional` uses a 57-byte frame whose third sequence repeats with
  a literal and whose fourth reads the stale value: v0.4 ends `...abW`, v0.3 `...aVc`, both
  checked against `ZSTDv04_decompress`/`ZSTDv03_decompress`. `v04_initial_repeat_values_are_four`
  covers both initial values. Mutating `window_descriptor` to false, `prev_offset_update` to
  `Always`, `initial_prev_offset` to 1, `initial_sequence_offset` to 0 or
  `require_min_match_length` to false each turns its test red, and removing the reserved-nibble
  check turns the named-error test red; logs are
  `.work/zstd-6.6-red-{window_descriptor,prev_offset,initial_prev_offset,initial_sequence_offset,min_match,reserved_check}.txt`.
  `op > oend_8` is a wild-copy guard tied to a fixed destination end and has no counterpart in a
  `Vec`-buffered decoder; `matchLength < MINMATCH` cannot be produced by a decoded ML symbol
  (which adds `MINMATCH`), so the v0.4 floor is a directly-called named guard, not a frame path.

  Gates: corpus 90/90; windows 114/114 in both layouts; param-grid 70/70 in both; patch-from
  64/64 in both; large-dictionary 2/2; dict-parity 18/18; legacy-fixtures 8/8; tests 645 dev /
  644 release, 0 failed; clippy 0 with `-D warnings`; fmt clean;
  `cargo check -p ruzstd --no-default-features` green; no `unsafe` added.

* Decoder: v0.2 and v0.3 frames decode. `frame_v02.zst` and `frame_v03.zst` both produce the
  registered 239-byte `block.txt`, U+2019 apostrophe included, through `decode_all`, the CLI and
  `decompress_chunk` with input arriving in three-byte pieces. This is one legacy decoder, not two:
  the normalised reference diff has 22 meaningful lines and only two change behaviour, so
  `LegacyFormatParams` carries `initial_prev_offset` (1 for v0.2, 4 for v0.3 - the first two v1.x
  `INITIAL_REP_OFFSETS`) and `reject_zero_offset` (true for v0.2, false for v0.3). `params_for` is
  the single version-selection point; the frame loop reads header, blocks, literals/sequences and
  output without a version branch. `NbSeqSchema` and `HuffmanTableScope` reserve the v0.5-v0.7
  sequence-count and v0.7 frame-context Huffman shapes, and `LegacyDecodeError` names truncation by
  section, block and byte count instead of the reference's one `corruption_detected`. At that point
  v0.4-v0.7 and v0.1 stayed `UnsupportedLegacyVersion`, never a panic.

  The repository fixtures cannot redden a swap of `initial_prev_offset`: both first sequences have
  LL=11, so the reference reads `seq->offset` (0), not `seqState.prevOffset`. A synthetic 33-byte
  frame whose second block's first sequence is LL=0/offset-code=0/ML=4 makes the difference visible:
  v0.2 yields `ABCDEFGHHHHH`, v0.3 `ABCDEFGHEFGH`. Swapping the two values in the parameter table
  fails `initial_prev_offset_is_observable_across_a_block_boundary` (the fixture test still passes);
  swapping `reject_zero_offset` fails `v02_rejects_a_zero_offset_and_v03_does_not`. Both red runs
  are in `.work/zstd63/red-initial-prev.txt` and `.work/zstd63/red-zero-offset.txt`. Gates: corpus
  90/90; windows 114/114 in both layouts; param-grid 70/70 in both; patch-from 64/64 in both;
  large-dictionary 2/2; dict-parity 18/18; legacy-fixtures 8/8; tests 636 dev / 635 release;
  clippy 0 with `-D warnings`; fmt clean; `cargo check -p ruzstd --no-default-features` green; no
  `unsafe` added.

* Encoder: level 19 with a dictionary now matches the reference byte for byte in both dictionary
  shapes. `btultra2` has no dictionary variant; the reference runs `btultra_dictMatchState`, and
  two differences kept the parse apart. First, a loaded dictionary puts the reference's
  `dictLimit` at the source's first byte, so `prefixStart == istart` and
  `ip += (ip == prefixStart)` skips it - our optimal parser searched that byte and emitted
  `ll=0 off=19 len=11` where the reference has `ll=1 off=19 len=18`. Second, on the first block
  `ZSTD_rescaleFreqs` takes its `HUF_repeat_valid` branch for a formatted dictionary and derives
  all four price tables from the dictionary's Huffman/FSE tables instead of the source histogram
  and the fixed distributions; that is why the same content as a raw dictionary already parsed
  identically. `PriceModel` now keeps that seed, and a frame reset forces the statistics back to
  zero as `ZSTD_invalidateMatchState` does. Measured: `scripts/dict-parity.sh` 18 of 18
  byte-identical (was 12 of 18, with 0 of 6 at level 19); a 480 930-byte multi-block source with
  `-D` is 6 of 6 identical (both shapes, levels 1, 3, 19). Breaking either the skip or the seed
  turns the gate red: 12 of 18 and 15 of 18 respectively. Gates: corpus 90/90; windows 114/114 in
  both layouts; param-grid 70/70 in both; patch-from-matrix 64/64 in both; large-dictionary 2/2;
  dict-parity 18/18; tests 616 dev / 615 release; clippy 0; fmt ok.

* Decoder: `decode_stream_in_size()` and `decode_stream_out_size()` are the reference's
  `ZSTD_DStreamInSize()` and `ZSTD_DStreamOutSize()`: 131 075 and 131 072, both `const fn` and
  pinned to literals. The input is one 128 KiB block plus its three-byte header; the output is
  exactly one block. They are not the encoder's numbers (input 131 072, output 131 591), which
  measure a different quantity: the encoder writes its own headers and its output is a
  `compressBound`. `FrameDecoder::set_format(FrameFormat::Zstd1Magicless)` decodes a frame that
  starts at its header descriptor, with no four-byte magic number; `FrameFormat::Zstd1` remains
  the default. The branch is the magic read in `read_frame_header_with_format`, and in magicless
  mode the header byte count starts at one rather than five. Skippable frames stay a normal-format
  feature, as they are in `ZSTD_getFrameHeader_advanced`. The reference CLI cannot write a
  magicless frame (`--format` has no such value, `strings` finds none), so
  `scripts/reference/magicless.c` - `oneshot.c` plus `ZSTD_c_format`, behind
  `ZSTD_STATIC_LINKING_ONLY` - is the oracle and `scripts/ref-build.sh` builds it. A frame from it
  decodes to the source byte for byte; with the format off it is refused with
  `ReadFrameHeaderError::BadMagicNumber(0x65140A64)` (`Read wrong magic number: 0x65140A64`),
  while the reference library says `Unknown frame descriptor` and the reference CLI - whose
  pre-decoder magic check we match, with identical stderr and stdout on the same fixture - says
  `unsupported format `. The divergence is recorded in `docs/magicless-format.md`, not silent.
  Breaking the fork to read the magic in magicless mode turns the fixture test red with that same
  `BadMagicNumber`. One `decompress_chunk` call with an output buffer of `decode_stream_out_size()`
  hands back a whole 131 072-byte block. No unsafe added. Gates: corpus 90/90; windows 114/114 in
  both layouts; param-grid 70/70 in both; patch-from-matrix 64/64 in both; large-dictionary 2/2;
  tests 615 dev / 614 release; clippy 0; fmt ok.

* Encoder: `CompressStream::reset` and `ResetDirective` add the reference's three reset modes.
  `SessionOnly` abandons the frame in progress - dropped source, queued output, header and pledge -
  and the next chunk starts a new frame; it never fails, even mid-frame. `Parameters` is refused
  mid-frame with the reference's literal `Operation not authorized at current processing stage`
  (`RESET_PARAMETERS_ERROR`); the refusal changes nothing, so the frame can be continued or
  abandoned. `EncodingError::InvalidDirective`'s `Display` now prints its message verbatim (it
  used to add a Russian prefix), so the text a caller sees is the reference's own error name. With no frame in progress it restores the defaults of `CompressStream::new`, as the
  reference's `ZSTD_CCtxParams_reset` does. `SessionAndParameters` performs the session reset first
  and is therefore never refused. A frame written after `SessionOnly` is byte-identical to one from
  a fresh `CompressStream` of the same level (compared with `assert_eq!`, not sizes), which proves
  no hash chain, repeat offset or entropy table survives. `scripts/reference/streamreturn.c` gained
  the step `r:<s|p|a>` and a `call <i> reset <mode> ret ok|err:<name>` line, so the error text and
  the frame after each reset are measured against `libzstd.a` 1.6.0 rather than assumed. Tests
  cover: buffered input dropped without a junk frame; a partially written frame left truncated while
  the next one decodes whole; the refused parameter reset continuing and then abandoning the frame;
  a completed `End` followed by a parameter reset into the default context; and `SessionOnly`
  recovering from both an empty-output `WouldBlock` and a `Src size is incorrect` pledge mismatch.
  No unsafe added. Gates: corpus 90/90; windows 114/114 in both layouts; param-grid 70/70 in both;
  patch-from-matrix 64/64; large-dictionary 2/2; tests 607 dev / 606 release; clippy 0; fmt ok.

* Decoder: the streaming wrapper no longer stops silently after the first frame. `StreamingDecoder`
  used to return `Ok` with four bytes of a twelve-byte three-frame stream, because the `Read` impl
  treated the end of the first frame as end of input. It now walks concatenated frames and consumes
  skippable frames (including a leading one and one cut by a read boundary) inside the decoder, so
  no `SkipFrame` reaches the caller. If the source ends in the middle of a header, block, checksum,
  or skippable payload, `read` returns the new `FrameDecoderError::TruncatedFrame` with the literal
  message `Unexpected end of input in the middle of a zstd frame` instead of a short `Ok`; trailing
  bytes that are not a frame are malformed input, not a clean end. `FrameDecoder::decompress_chunk`
  adds the explicit-buffer counterpart of `ZSTD_decompressStream`: input may be one byte at a time
  and output may be smaller than a block, `DecompressChunkResult` reports `read`, `written`,
  buffered `remaining`, and the exact number of frame boundaries passed (`frame_finished` is the
  boolean form), and incomplete input is a successful wait while only malformed data is an error.
  `FrameDecoder::at_frame_boundary` is the clean-EOF test. The CLI's frame loop owns each frame's
  checksum and the `unsupported format` decision, so it opts into the old stop-at-one-frame
  behaviour with `StreamingDecoder::set_multi_frame(false)`; the library default is the whole
  chain. The probe now gives 12 bytes for three frames plus a skippable frame, one-byte and
  4096-byte chunking produce byte-identical output, and a deliberately broken frame transition
  turns that test red with 58 bytes still buffered. Gates: corpus 90/90, `window-slide-parity`
  114/114 in both layouts, `param-grid` 70/70 in both, `patch-from-matrix` 64/64 in both,
  `large-dictionary` 2/2, tests 599 passed (dev) and 598 (release) with 12 reference comparisons
  and 0 skipped, clippy 0, fmt ok.

* Encoder: a pledged source size can no longer silently truncate the input. `FrameCompressor`'s
  blocking path used the pledge as the end of its `Read`, so `with_source_size(90)` on a 100-byte
  source returned `Ok` with a frame that decoded to 90 bytes, and a pledge of 0 dropped all ten
  bytes of a ten-byte source. The reference's rule is now the rule here: a one-shot `End`
  replaces the pledge with the input size it was given (`ZSTD_CCtx_init_compressStream2`), while
  a stream initialized by `Continue`/`Flush` keeps the pledge and refuses an `End` at any other
  total. `try_compress` defers the header until the first block has been read; if that block ends
  the source, or runs past a shorter pledge, the whole source is re-blocked with its real size
  (measured on the probe: `(90,100)` and `(0,10)` now decode to 100 and 10 bytes, and their frames
  are byte-identical to the reference's 21 and 23 bytes). A mismatch discovered only after a
  header has left is `EncodingError::SourceSize("Src size is incorrect")`, never a short frame
  reported as success. `CompressStream` gains `with_pledged_size(level, size)` and the same
  accounting: too much input on `Continue`/`Flush` is refused at once, and `End` must arrive at
  exactly the pledged total. A fresh stream's first `End` also overrides the pledge, matching the
  reference, and the next frame after `End` starts with no pledge. The new oracle
  `scripts/reference/pledge.c` drives `ZSTD_CCtx_setPledgedSrcSize` plus either one `End` or
  `Continue` then an empty `End`, printing fhd, frame size and the exact error; the gate compares
  eight `(pledged, actual)` pairs - `(100,90)`, `(90,100)`, `(0,0)`, `(0,10)`, `(1000,1000)`,
  `(1000,999)`, `(1000,1001)`, `(100,100)` - in both layouts, plus an `UNKNOWN` stream, and checks
  that the error text appears only in the `Continue`/`End` shape. `pledged = 0` writes the reference's
  single-segment content-size-zero frame, while `UNKNOWN` writes no content size. Gates: corpus
  90/90, `window-slide-parity` 114/114 in both layouts, `param-grid` 70/70 in both,
  `patch-from-matrix` 64/64 in both, `large-dictionary` 2/2, tests 593 passed (dev) and 592
  (release) with 12 reference comparisons and 0 skipped, clippy 0, fmt ok.

* Encoder: the streaming API now exposes the reference's recommended buffer sizes as
  `encoding::stream::stream_in_size()` and `stream_out_size()`, both `const fn` so they can size a
  `[u8; N]`. `InSize` is `MAX_BLOCK_SIZE` = 131 072, one block, so a read boundary never cuts a
  block; `OutSize` is `compress_bound(131072) + 3 + 4` = 131 591, the worst-case stored block, its
  3-byte header and the 4-byte checksum, enough to push one full block out in a single call. The
  private `compress_bound` mirrors `ZSTD_compressBound`; for a full block the formula is
  `131072 + (131072 >> 8)` = 131 584, so the reference's 131 591 is that sum and not a number
  fitted to it. Measured against `libzstd.a` 1.6.0: `ZSTD_CStreamInSize` 131 072,
  `ZSTD_CStreamOutSize` 131 591, `ZSTD_compressBound(131072)` 131 584. The measurement the
  recommendation rests on is a test: one block of 128 KiB of SplitMix64 bytes (stored raw)
  through one `OutSize` slice takes exactly one `Continue`, which writes 131 081 bytes (6-byte
  frame header + 3-byte block header + 131 072 source) and reports `remaining == 0`; the `End`
  then writes 7 bytes and closes a 131 088-byte frame that decodes to the source. `OutSize - 1`
  would still swallow that frame because the bound is conservative, so the lower-bound test uses
  a 1 000-byte slice: the block leaves over several `Continue` calls and the resulting frame is
  byte-identical to the one above, compared with `assert_eq!` on the whole frame, not on lengths.
  Gates: corpus 90/90, `window-slide-parity` 114/114 in both layouts, `param-grid` 70/70 in
  both, `patch-from-matrix` 64/64 in both, `large-dictionary` 2/2, tests 589 passed (dev) and
  588 (release) with 0 comparisons skipped, clippy 0, fmt ok.

* Encoder: the streaming API's `remaining` now means what it says. `StreamProgress::remaining`
  used to count everything the encoder held, including source buffered while waiting for a full
  block, so ten thousand bytes of `Continue` reported 10 000 even though another call would do
  nothing; the reference's standard "call again while the return is non-zero" loop would spin.
  The new contract is the reference's: on `Continue`, only compressed output already queued (the
  reference returns 0 for a short piece); on `Flush`/`End`, the queued output exactly, falling back
  to the accepted source once the queue empties and at least 1 for an unfinished `End` epilogue.
  The frame header is now held until the first block exists, as `ZSTD_compressStream2` holds it, so
  per-call counts match the reference even under output pressure. `scripts/reference/streamreturn.c`
  prints every call's return and both `pos` fields; six profiles (a short continue / empty
  continue / end / new-frame sequence, fifty-kilobyte continues, fifty-kilobyte flushes, a
  continue-then-flush, whole-block pieces, and a seven-byte output slice) agree call for call. A `Continue` after `End` whose tail is still
  buffered is refused with the new `EncodingError::InvalidDirective` and the literal message
  `Continue after End while the frame's tail is still buffered; call End or Flush until remaining
  == 0`; the reference silently ignores such input instead, which is recorded in
  `docs/stream-return-contract.md` along with the input-consumption difference (this port always
  takes the whole slice, the reference stops at its buffer target). After the tail is out,
  `Continue` starts a new frame; the test decodes that two-frame stream with the reference `zstd
  -d`. The documented loop is exercised for 10 000 and 300 000 source bytes against 1-byte and
  64 KiB outputs with a 100 000-call tripwire and byte-equality against `streamseq`, and an
  empty-input/zero-output call is guarded by a five-second watchdog. The oracle tests no longer
  skip when the reference is absent: both `streamseq` and `streamreturn` panic with the searched
  path. Gates: corpus 90/90, `window-slide-parity` 114/114 in both layouts, `param-grid` 70/70
  in both, `patch-from-matrix` 64/64 in both, `large-dictionary` 2/2, tests 586 passed (dev) and
  585 (release) with 0 comparisons skipped, clippy 0, fmt ok.

* Decoder: the window limit is now part of the documented public contract. A frame may declare a
  window up to the format's 3.75 TB, and a single-segment frame takes its window from
  `Frame_Content_Size`, a full `u64` with no 32-bit bound; `FrameDecoder::init`/`reset` refuse a
  window above `DEFAULT_MAX_WINDOW_SIZE` (128 MiB, matching libzstd's default
  `ZSTD_d_windowLogMax = 27`) before `DecoderScratch` reserves anything. The `FrameDecoder` docs
  and `ruzstd/Readme.md` now give the number, the three window-sized allocations it bounds
  (`DecodeBuffer::reset`, `drain`, `drain_to_window_size`), the `WindowSizeTooBig` error, and the
  `set_max_window_size` line for untrusted input. A new test builds single-segment headers with a
  content size above 2^32 and above the format maximum, on both the `new` and `reset` paths: each
  returns `WindowSizeTooBig` without allocating or panicking, and a failed later-frame reset
  leaves the previous header in place. Gates: corpus 90/90, `param-grid` 70/70 in both layouts,
  `window-slide-parity` 114/114 in both, `patch-from-matrix` 64/64 in both, `large-dictionary`
  2/2, tests 580 passed (dev) and 579 (release), clippy 0, fmt ok.

* Encoder: a small frame no longer pays per-frame work that a frame boundary does not change.
  `corpus/gpo-gpttmpl.inf` (2 497 B) at level 3, `bench 3 warm` min of 15 processes on core 12:
  31–36 µs (3.03–3.57x) → **20 µs, 2.32x** against the reference's 8.63 µs; repeated batches of
  the same series read 18 µs (2.09x) and 23 µs (2.67x), the host's clock state moving between
  them. The pre-splitter's
  two 4 KiB fingerprint tables are built on first use and kept (they are cleared by every
  `split_block`), so a frame that is not a full block never builds them; the dfast window and
  both hash tables are kept across frames of a reused compressor — positions are absolute and
  only grow and the search's low bound is the frame's first byte, so the previous frame's entries
  are rejected rather than cleared, which removes a 48 KiB per-frame allocation and zeroing;
  FSE table construction uses stack buffers up to the format's `1 << 9` slots (heap above, for
  the tests' `FSE_MAX_TABLELOG` cases) and walks only the symbols the spread names, the Huffman
  sort array is on the stack, and the literal histogram computed for the table decision is the
  one the table is built from; the Huffman and three sequence tables of the previous frame are
  reused, keyed by the exact histogram that produced them; and the Huffman table description is
  cached as whole bytes and replayed at the writer's bit offset (the description pads its own
  stream to a byte boundary, so this is exact), which removes the weight-FSE build+encode that
  was the largest fixed item left in the literal path. The caches skip a re-derivation, never a
  description the frame has to write, so a first frame is unchanged and only repeats drop the
  ~6.6 µs of construction. Measured with the constructor outside the clock, a fresh compressor's
  one frame is 22.9 µs (2.65x) at this cell and 6.1 µs (1.43x) at 172 B, so the threshold does
  not depend on a cache hit. The acceptance frame stays byte-identical, and
  `tests/compressor_reuse.rs` pins a reused compressor to the frames a fresh one writes,
  including a multi-block frame and an input built from the previous frame's tail. All ten
  ZSTD-1.29 cells improved (2.12→0.47, 1.86→0.68, 2.50→1.40, 2.77→1.48, 2.86→1.65,
  3.03–3.57→2.32, 2.54→1.74, 2.98→2.44, 1.98→1.50, 2.53→2.09; the first two cells are 0.47 and
  0.68 because the warm caches skip the table build the reference repeats). Gates: corpus 90/90,
  `param-grid` 70/70 in both layouts, `window-slide-parity` 114/114 in both, `patch-from-matrix`
  64/64 in both, `large-dictionary` 2/2, tests 576 passed, clippy 0, fmt ok. The phase breakdown
  is in `docs/small-frame-fixed-cost.md`.

* Encoder: `Best` is no longer a second copy of `Better`. It is now the numeric 19 row
  (`btultra2`, `windowLog` 23 with the table widths and `minMatch` 3), resolved through the
  numeric path so the window follows the source instead of taking `DEFAULT_WINDOW_BLOCKS`. On the
  13 non-degenerate inputs (11 ACL/logon/GPO files, `README.md` and the 3 859-byte golden fixture)
  the total falls from `Better`'s 10 406 to 10 216 bytes (-190, -1.8 %) and the aggregate order is
  `Fastest 10 812 > Greedy 10 573 > Default 10 462 > Better 10 406 > Best 10 216`; `Best` equals
  `numeric(19)` byte for byte on every input. The one per-input exception is
  `acl-single-domain-111`, where `btultra2` costs 1 byte (238 -> 239) and the reference's own `-19`
  is also 239. `Greedy` keeps its measured greedy row: by total it sits between `Fastest` and
  `Default`, with the per-input ties and crossings written down in `docs/named-level-strength.md`.
  The parameter test now pins `Best == for_size(numeric(19), size)` for unknown and known sizes,
  and `examples/bench` accepts the named levels as well as numbers.
* Encoder: the frame checksum is our own XXH64, and its end-to-end worth is now measured against
  the code it replaced rather than against C. In one harness on the same 65 520-byte ACL input ours
  costs 47 248 Ir (0.721 per byte), `twox-hash` 49 296 (0.752) and the reference's
  `ZSTD_XXH64_update` 63 513 (0.969), so the "a third cheaper" comparison was against C; twox was
  only 4.2 % slower. The measured effect is 0.031 Ir/byte: 2 033 Ir at level 5 on that input
  (0.12 % of the net run, hash share 2.9 %), 0.68 % in the best corpus cell (`periodic-016k`,
  level 1, hash share 16 %), mean 0.047 % over 60 cells. The `hash` feature no longer depends on
  `twox-hash`: the zstd path does not call it, `lz4` needs it for XXH32 and the tests use it as a
  dev-dependency. `docs/checksum-cost.md` has both profiles and the write-path copy audit.
* CLI: `--patch-from` with a source of 1, 4, 8, 16, 60 or 64 KiB and a 1 or 8 MiB patch is
  byte-identical to the reference in both layouts (60/60 cells, `cmp`). Two decisions were taken
  from a window the patch mode had already changed: the row finder was resolved before
  `FIO_adjustParamsForPatchFromMode` installed the source-sized window, so levels 5 and 9 ran the
  row finder where the reference runs the hash chain, and dfast kept `segment_start` at the
  reserved index whenever the patch window was at most one block. It therefore ran the noDict loop
  over a whole-prefix bound instead of the reference's extDict loop, and its loaded-dictionary
  bound was end-relative even though `ZSTD_getLowestMatchIndex` answers the dictionary's first
  byte while it is valid. Largest cell: 8 MiB/64 KiB/level 3, 19 802 -> 19 920 bytes, now equal.
  `scripts/patch-from-matrix.sh` now covers those inputs (2 patches x 8 inputs x 4 levels, 64
  cells per layout) and prints `0 из 0` and fails on an empty run
* CLI: `--zstd=mml=7,strategy=7` is byte-identical to the reference again. Two port artefacts
  read `minMatch` where the reference reads the strategy's own floor: the per-finder clamp was
  applied before the `strategy` override (level 3's `dfast` row kept a seven-byte key for
  `btopt`, 312 733 bytes against 314 783 on 1 MiB of `datagen -s3`), and the repeat-offset count
  rejected runs shorter than `minMatch` although the reference tests four bytes
  (`MEM_read32` / `count_match_back_at`). The `largeDictionary.c` parameters are now equal at
  1/16/64 MiB, and the 70-cell `mml` x `strategy` grid is 70/70 in both layouts
* `scripts/param-grid.sh`: the `mml` x `strategy` x {default, -19} byte-parity gate, 70 cells per
  layout, `cmp` only; an empty run prints `0 из 0` and exits 1
* CLI: implement `--show-default-cparams`, the reference's seven-column `ZSTD_getCParams` table,
  including dictionary size, unknown-size input, recursive input and the decompression refusal;
  `--trace`, `--trace-file-stat` and the two `--fake-*-is-console` flags are refused by name, and
  `--mmap-dict`/`--no-mmap-dict` are accepted (the dictionary is read into memory)
* CLI: implement the `-b` benchmark mode: `-e`/`-i`/`-S`/`-B`, compression and decompression
  measurement, multi-file decode-only with `ZSTD_findDecompressedSize` and the reference's
  `Error 30`/`Error 32` outcomes
* CLI: `--patch-from` frames are byte-identical to the reference's across levels 1, 5, 9, 13 and
  19 at 20 KB to 1 MiB. The prefix is now indexed for long-distance matching and is treated as
  the first source block's extDict, which starts the lazy and optimal searches one byte in
* CLI: `--patch-from` with a dictionary larger than its window: the prefix is no longer cut to the
  window, the window/table clamp is measured against `srcSize + dictSize`, the ordinary tables
  index only the dictionary suffix the reference indexes while the LDM indexes all of it, and the
  dictionary span is visible to the structural fills. 2 MiB dictionary/1 MiB source: L1 339 786 ->
  191 bytes and L9 179 -> 123, byte-identical to the reference in both layouts. The 64-cell matrix
  (dict 1/2/4/8 MiB x input 0.25/0.5/1/2 MiB x level 1/5/9/19) is 62/64 by default; the two
  remaining cells are the MT attached-CDict `fast` loop, recorded in `docs/ldm-parity.md`. The
  commensurate 4.22 matrix stays 24/24 in both layouts
* CLI: the multithreaded layout runs the job's long-distance matcher over the whole job, as the
  reference's serial LDM thread does, in 1 MiB chunks, and splits a sequence at a block boundary
  with `maybeSplitSequence`. An 8 MiB patch with a 2 MiB source at level 5 goes from 39 043 to 286
  bytes, byte-identical; level 1 from 215 178 to 292. Jobs of at most 512 KiB keep the per-block
  path because the reference clears `nbWorkers` below `ZSTDMT_JOBSIZE_MIN`
* CLI: implement the reference's multithreaded frame layout. The default and every `-T#` above
  zero slice the source into ZSTDMT jobs (job size and overlap from the window log and strategy,
  a per-job entropy state, the previous job's tail as prefix) and splice them into one frame;
  `--single-thread` keeps the old single-threaded layout, while `-T0` is the reference's auto and
  therefore the MT one. Parity with the MT reference is byte-for-byte on levels 1/3/5/9/19 at
  1-16 MiB, and `-T1`/`-T2`/`-T4` produce the same frame. `corpus-parity` stays 90/90; `-T`,
  `--threads`, `--jobsize`/`-B`, `--auto-threads` and `--rsyncable` keep the reference's messages
  and refusals
* CLI: the MT jobs now run on real workers. The default is one worker (the reference's
  `init_nbWorkers = 1`), `-T#` is that many, `-T0` is the machine's parallelism; results are
  written in job order, never completion order, so `-T1`/`-T2`/`-T4`/`-T8` stay byte-identical.
  A fixed-size window of jobs in flight bounds memory by the worker count, independently of the
  input; a thread that cannot be created is an error with a return code, not a panic
* CLI: the MT pool now reads the source job by job instead of reading it whole first: reading the
  next job overlaps compression, and a finished job is written without waiting for the rest. The
  XXH64 checksum is accumulated while reading, removing the separate pass over the input, and the
  job buffer is handed to the worker by value rather than copied. A quadratic `Vec::drain` per
  block in the job buffer and in dfast's contiguous window is gone, and a job no longer hashes its
  own slice when the caller already supplied the frame checksum. 256 MiB at level 3: `-T1`
  1 829 ms, `-T4` 682 ms (2.68x, serial share 16.4 %; before this change 2 456 ms, serial share
  43 %), frame unchanged at 80 023 318 bytes, md5 `70b834b3fafb80c2d96db2b3d6810be4`. Across
  sessions on this hybrid host the ratio measured 2.44x to 3.04x
* Reject oversized compressed block bodies before growing the decoder buffer

* Apply the per-block decoded size limit to a block's literals, including blocks with no sequences
* Reject a sequences section header whose Symbol_Compression_Modes sets its reserved bits
* Tests: the MT frame layout is now a `cargo test` gate instead of only two scripts.
  `ruzstd/tests/mt_layout.rs` compares the default frame with `build-mt` and `--single-thread`
  with `build-bullseye` at 1, 4 and 8 MiB, level 3 (`cmp`, both md5s printed): 6 comparisons,
  3 single + 3 mt. It also requires `-T1 = -T2 = -T4` on 8 MiB at levels 3, 5 and 9, and ten
  `-T4 -B512K` runs on a 4 MiB input with one expensive and seven cheap jobs to produce the `-T1`
  frame (`30a423d0427acd0147bc0b0e2603b044`, 524 502 bytes). Release: 2.44 s for the new test,
  5.86 s to build it. `scripts/tests.sh` mounts both oracles and prints the summed breakdown,
  `сверок с эталоном: 12, пропущено 0 — 9 single + 3 mt`, failing on a missing breakdown, any
  skip, or zero MT comparisons. Full run: 566 passed, 0 failed, 57 s. A missing or empty `build-mt`
  panics with the path (`RRL_MT_REFERENCE_MOUNT=none` exits 101). Red proof: the binary from
  `9cbebfb^` writes the single-thread frame for the default layout, 1 375 396 bytes, md5
  `fc1cd1c6d1dd97c9d3d07a4e8f9d2748`, against the MT reference's 1 375 163 bytes, md5
  `d2196eee98bdd4abc65afee1dd2f132f`, and the test reports both numbers and fails

# After 0.9.0

* Reduce memory footprint while decoding
* Match zstd default maximum window size of 128MiB
* Avoid decoding more bytes than allowed per block to protect agains malformed blocks triggering an OOM panic

# After 0.8.3

* Avoid emitting compressed blocks when the compressed payload is not smaller
  than the raw block.
* Fix Dictionary decoding. It should not panic on invalid inputs.
* Make the decode window size limit configurable via `FrameDecoder::set_max_window_size`/`max_window_size`, `StreamingDecoder::new_with_max_window_size`, and the `DEFAULT_MAX_WINDOW_SIZE` constant. The default stays 100mb.
* Apply the window size limit to the first frame of a stream, not just later frames.
* **Breaking** `FrameDecoderError::WindowSizeTooBig` gained a `max` field and now reports the effective limit.

# After 0.8.2
* Introduce the `rust-version` field
* Fix checksum generation when repeatedly using the encoder
* Expose decoding::Dictionary as public
* Add Debug derive to CompressionLevel enum
* Make RLE and Raw block decoding more efficient and not use intermediary buffer on the stack

# After 0.8.1
* The CLI has been refactored to use `clap`
* The MatchDriverGenerator has been made public so users can name it as `M` in `FrameCompressor<R,W,M>`

# After 0.8.0
* The compressor now includes a `content_checksum` when the `hash` feature is enabled
* Dictionary generation has been added

# After 0.7.3
* Add initial compression support
* **Breaking** Refactor modules to reflect that this is now also a compression library

# After 0.7.2
* Soundness fix in decoding::RingBuffer. The lengths of the diferent regions where sometimes calculated wrongly, resulting in reads of heap memory not belonging to that ringbuffer
    * Fixed by https://github.com/paolobarbolini
    * Affected versions: 0.7.0 up to and including 0.7.2

* Added convenience functions to FrameDecoder to decode multiple frames from a buffer (https://github.com/philipc)

# After 0.7.1

* Remove byteorder dependency (https://github.com/workingjubilee)
* Preparations to become a std dependency (https://github.com/workingjubilee)

# After 0.7.0
* Fix for drain_to functions into limited targets (https://github.com/michaelkirk)

# After 0.6.0
* Small fix in the zstd binary, progress tracking was slighty off for skippable frames resulting in an error only when the last frame in a file was skippable
* Small performance improvement by reorganizing code with `#[cold]` annotations
* Documentation for `StreamDecoder` mentioning the limitations around multiple frames (https://github.com/Sorseg)
* Documentation around skippable frames (https://github.com/Sorseg)
* **Breaking** `StreamDecoder` API changes to get access to the inner parts (https://github.com/ifd3f)
* Big internal documentation contribution (https://github.com/zleyyij)
* Dropped derive_more as a dependency (https://github.com/xd009642)
* Small improvement by removing the error cases from the reverse bitreader (and making sure invalid requests can't even happen)

# After 0.5.0
* Make the hashing checksum optional (thanks to [@tamird](https://github.com/tamird))
    * breaking change as the public API changes based on features
* The FrameDecoder is now Send + Sync (RingBuffer impls these traits now)
