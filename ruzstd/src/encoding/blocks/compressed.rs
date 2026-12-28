use alloc::vec::Vec;

use crate::{
    bit_io::BitWriter,
    common::MAX_BLOCK_SIZE,
    encoding::frame_compressor::CompressState,
    encoding::offset_history::code_offset,
    encoding::{Matcher, Sequence},
    fse::fse_encoder::{
        build_table_from_histogram, build_table_from_probabilities, description_bits,
        normalize_histogram, FSETable,
    },
    huff0::huff0_encoder,
};

/// Every sequence the encoder emits, in order, behind the `instrumentation` feature.
///
/// Exists to diff this port's stream against the reference's line by line - the only way to tell a
/// search that finds worse matches from one that finds the same matches and codes them worse. It
/// hangs off `compress_block`, the one place both the plain and the repeat-chase sequences pass
/// through, so a dump taken here cannot drift from what the frame actually contains.
#[cfg(feature = "instrumentation")]
pub mod seqdump {
    use alloc::vec::Vec;
    use std::cell::RefCell;

    // `(literals, offset, match_len, rep)`, in emission order.
    //
    // `rep` is the `offBase` when it names a repcode and 0 when it is a full offset - the same
    // convention `ZSTD_Sequence.rep` uses, so the reference's own dump compares column for column.
    // Without it a port can report an identical offset and length stream while coding a third of
    // the offset symbols differently; that is exactly how a repcode divergence stayed invisible.
    //
    // Per thread: the crate's own tests compress in parallel, and a shared log meant the
    // `seqdump` tests saw sequences pushed by every other test in the binary.
    std::thread_local! {
        static SEQS: RefCell<Vec<(u32, u32, u32, u32)>> = const { RefCell::new(Vec::new()) };
    }

    pub fn push(literals: u32, offset: u32, match_len: u32, rep: u32) {
        SEQS.with(|seqs| seqs.borrow_mut().push((literals, offset, match_len, rep)));
    }

    #[must_use]
    pub fn take() -> Vec<(u32, u32, u32, u32)> {
        SEQS.with(|seqs| core::mem::take(&mut *seqs.borrow_mut()))
    }
}

/// Append a match's literal run, without a libc `memcpy` call for the one-byte run.
///
/// Level 1 on repetitive input emits one literal byte per sequence: 1 819 of the 1 821 literal
/// runs on `acl-single-domain-1818.bin` are shorter than eight bytes, 1 834 bytes in total. The
/// 1 887 literal bytes cost 27 313 Ir (1.45 % of the run) in `__memcpy_avx_unaligned_erms`
/// across 1 821 calls - call setup for a byte. The block-closing `Literals` case is left alone:
/// it runs once per block and carries the long tail.
#[inline(never)]
fn extend_match_literals(dst: &mut Vec<u8>, src: &[u8]) {
    if src.len() == 1 && dst.len() < dst.capacity() {
        dst.push(src[0]);
    } else {
        extend_long_literals(dst, src);
    }
}

/// The slow path of [`extend_match_literals`]: a long run, or a one-byte run with no spare
/// capacity. Out of line so the hot path has no `memcpy` and no allocator call in its body.
#[cold]
#[inline(never)]
fn extend_long_literals(dst: &mut Vec<u8>, src: &[u8]) {
    if src.len() == 1 {
        dst.push(src[0]);
    } else {
        dst.extend_from_slice(src);
    }
}

#[cfg(test)]
mod literal_append {
    use super::extend_match_literals;
    use alloc::vec::Vec;

    /// Every length the helper distinguishes, including the 8/16 boundaries it hands to the
    /// library and the zero-length run a match can report.
    #[test]
    fn appends_runs_of_every_length_between_empty_and_long() {
        for len in 0..=40 {
            let src: Vec<u8> = (0..len)
                .map(|i| (i as u8).wrapping_mul(7).wrapping_add(3))
                .collect();
            let mut dst = alloc::vec![0xAAu8; 3];
            extend_match_literals(&mut dst, &src);
            assert_eq!(&dst[..3], &[0xAA, 0xAA, 0xAA], "prefix at length {len}");
            assert_eq!(&dst[3..], &src[..], "append at length {len}");
        }
    }

    /// No spare capacity: the one-byte fast path is skipped, and the slow path must still grow
    /// the vector rather than drop the literal.
    #[test]
    fn a_full_buffer_still_appends_one_byte() {
        let mut dst: Vec<u8> = Vec::with_capacity(4);
        dst.extend_from_slice(b"abcd");
        extend_match_literals(&mut dst, b"z");
        assert_eq!(dst, b"abcdz");
    }
}

/// A block of [`crate::common::BlockType::Compressed`]
/// One pass of the matcher: fills the block's literal buffer and sequence list.
///
/// Split out of [`compress_block`] so one match pass can feed several encoded partitions: the
/// reference matches once per block and then divides the resulting seqStore
/// (`ZSTD_compressBlock_splitBlock`), which is only possible if collection and encoding are
/// separate steps.
fn collect_sequences<M: Matcher>(
    state: &mut CompressState<M>,
    literals_out: &mut Vec<u8>,
    sequences: &mut Vec<crate::blocks::sequence_section::Sequence>,
) {
    let mut rep_offsets = state.rep_offsets;
    // Whether the block's last emitted sequence was a match rather than a literal run, which
    // decides if the dump needs a closing zero-length sequence.
    #[cfg(feature = "instrumentation")]
    let mut ended_on_match = false;
    // `prevCBlock->entropy` in the reference: the table in force before this block. `compress_literals`
    // below replaces `last_huff_table` with what this block writes, so the snapshot has to be taken
    // before it - the splitter prices its chunks against the *previous* block's table.
    // `ZSTD_buildSeqStore` seeds the matcher with `prevCBlock->rep`, the history the decoder
    // actually has - not with the matcher's own state from an attempted block that was stored
    // raw. Without this reseed a raw block leaves the matcher's repeats ahead of the decoder's
    // and the following block's repeat codes resolve to the wrong offsets.
    state.matcher.set_rep_offsets(state.rep_offsets);
    state.matcher.start_matching(|seq| match seq {
        Sequence::Literals { literals } => {
            literals_out.extend_from_slice(literals);
            // The reference's `ZSTD_generateSequences` reports the literals that close a block as
            // a sequence of their own, with a zero offset and a zero match length. Not reporting
            // them here made every stream that does not end a block on a match look shifted by the
            // length of the tail: on the 400 KB-per-12-blocks boundary it put the first divergence
            // at 1 572 860, where the two encoders were emitting the same four literals and only
            // one of them said so.
            #[cfg(feature = "instrumentation")]
            {
                ended_on_match = false;
                seqdump::push(literals.len() as u32, 0, 0, 0);
            }
        }
        Sequence::Triple {
            literals,
            offset,
            match_len,
            off_base,
        } => {
            extend_match_literals(literals_out, literals);
            let ll = literals.len() as u32;
            // The matcher's code is authoritative - it is the reference's `offBase`, produced where
            // the match was found. Deriving it here from the distance needs a repeat history that
            // evolves exactly like the matcher's; it does not, across block boundaries, which cost
            // the decoder a desynchronised history. `None` is only the hand-built test sequences.
            let of = match off_base {
                Some(code) => {
                    let _ = &mut rep_offsets;
                    code
                }
                None => code_offset(&mut rep_offsets, offset as u32, ll, false),
            };
            #[cfg(feature = "instrumentation")]
            {
                ended_on_match = true;
                seqdump::push(
                    ll,
                    offset as u32,
                    match_len as u32,
                    if of <= 3 { of } else { 0 },
                );
            }
            sequences.push(crate::blocks::sequence_section::Sequence {
                ll,
                ml: match_len as u32,
                of,
            });
        }
    });
    // `ZSTD_copyBlockSequences` emits a closing sequence for **every** block, including one that
    // ends exactly on a match: that case gets a zero-length triple. Without it a dump has a marker
    // only where a block ends on literals, so per-block accounting from it is impossible - measured
    // on the 1 MiB `--long=18` frame, where the reference reported 11 markers and this dump 3, and
    // every per-block literal count read off the dump was therefore wrong.
    #[cfg(feature = "instrumentation")]
    if ended_on_match {
        seqdump::push(0, 0, 0, 0);
    }
    state.rep_offsets = rep_offsets;
}

/// Write one block's literal and sequence sections. No block header - that is the caller's job.
///
/// Takes the codes rather than deriving them, so a partition is encoded from the same `SeqCode`
/// list the splitter priced.
fn write_payload<M: Matcher>(
    state: &mut CompressState<M>,
    literals: &[u8],
    codes: &[SeqCode],
    output: &mut Vec<u8>,
) {
    let mut writer = BitWriter::from(output);
    // Whether to try Huffman at all is decided inside `compress_literals`, which keeps the
    // reference's own bound (`srcSize <= 63`, or 6 with a reusable table) and then, above it,
    // still rolls back to raw literals when the table does not pay for itself. Skipping the
    // attempt below that bound is not the same as skipping the rollback: it saves the histogram,
    // the sort and the table description, which the size test then throws away.
    let lit_result = compress_literals(
        literals,
        codes.len(),
        state.last_huff_table.as_ref(),
        state.huf_repeat,
        &mut state.huff_cache,
        state.parameters.strategy,
        state.parameters.target_length.unwrap_or(0),
        state.compressed_literals,
        &mut writer,
    );
    if let Some(table) = lit_result {
        state.last_huff_table.replace(table);
        // A table this block built is `Check` for the next one; a table it reused keeps the mode
        // it had (`Valid` from a dictionary stays valid), and raw/RLE literals leave both alone.
        state.huf_repeat = crate::encoding::frame_compressor::HufRepeat::Check;
    }

    // sequences section

    if codes.is_empty() {
        writer.write_bits(0u8, 8);
    } else {
        encode_seqnum(codes.len(), &mut writer);

        // Each sequence needs three FSE symbols plus the extra bits that go with
        // them, and both the table choice and the bit stream need them. One pass
        // computes everything; the previous version derived the codes here and then
        // re-derived the extra bits inside `encode_sequences`, doing the same
        // match on the same numbers twice for every sequence.
        let hist = Histograms::of(codes);
        let (first_ll, first_ml, first_of) = match codes.first() {
            Some(code) => (code.ll, code.ml, code.of),
            None => (0, 0, 0),
        };
        // The reference splits the table decision by strategy, and the split is not
        // cosmetic. Below `ZSTD_lazy` it uses plain heuristics, and there a repeated
        // table is only ever offered when `repeatMode` is `FSE_repeat_valid` - which in
        // 1.4.8 only a dictionary can produce (`ZSTD_dictNCountRepeat`). A plain frame
        // therefore never repeats a table at these levels. `ZSTD_lazy` and above compare
        // estimated bit costs instead, and repeat there when it is cheaper.
        //
        // Mirroring only half of that cost 6 460 bytes on `log.txt` at level 3: the
        // literal-length table repeats a distribution that shifts from block to block,
        // so it saved a ~100-byte description and paid about a bit per symbol.
        let (compare_costs, dynamic_mult) = match state.parameters.strategy {
            crate::encoding::parameters::Strategy::Fast => (false, 9),
            crate::encoding::parameters::Strategy::DFast => (false, 8),
            crate::encoding::parameters::Strategy::Greedy => (false, 7),
            crate::encoding::parameters::Strategy::Lazy { .. } => (true, 9),
            // `ZSTD_btlazy2` sits above `ZSTD_lazy` in the reference's strategy ordering, so it
            // takes the same cost comparison `lazy`/`lazy2` do. The three optimal parsers are
            // above *it*, and are listed for the same reason: this branch is never reached for
            // them - the matcher refuses an unimplemented strategy before a block is encoded - but
            // a match that fell through to the wrong table mode would be a silent difference.
            crate::encoding::parameters::Strategy::BtLazy2
            | crate::encoding::parameters::Strategy::BtOpt
            | crate::encoding::parameters::Strategy::BtUltra
            | crate::encoding::parameters::Strategy::BtUltra2 => (true, 9),
            crate::encoding::parameters::Strategy::None => (false, 9),
        };
        let ll_mode = choose_table(
            state.fse_tables.ll_previous.as_ref(),
            state.fse_tables.ll_repeat,
            Some(&*state.fse_tables.ll_default),
            LL_DEFAULT_LOG,
            &Stream {
                codes,
                counts: &hist.ll,
                most_frequent: hist.ll_max,
                first: first_ll,
                last: codes.last().map_or(0, |c| c.ll),
            },
            9,
            compare_costs,
            dynamic_mult,
            &mut state.fse_cache[0],
        );
        let ml_mode = choose_table(
            state.fse_tables.ml_previous.as_ref(),
            state.fse_tables.ml_repeat,
            Some(&*state.fse_tables.ml_default),
            ML_DEFAULT_LOG,
            &Stream {
                codes,
                counts: &hist.ml,
                most_frequent: hist.ml_max,
                first: first_ml,
                last: codes.last().map_or(0, |c| c.ml),
            },
            9,
            compare_costs,
            dynamic_mult,
            &mut state.fse_cache[1],
        );
        // The default offset table stops at code 28; a block with a larger code
        // cannot be expressed by it at all.
        let of_default = codes
            .iter()
            .all(|c| c.of as usize <= 28)
            .then_some(&*state.fse_tables.of_default);
        let of_mode = choose_table(
            state.fse_tables.of_previous.as_ref(),
            state.fse_tables.of_repeat,
            of_default,
            OF_DEFAULT_LOG,
            &Stream {
                codes,
                counts: &hist.of,
                most_frequent: hist.of_max,
                first: first_of,
                last: codes.last().map_or(0, |c| c.of),
            },
            8,
            compare_costs,
            dynamic_mult,
            &mut state.fse_cache[2],
        );

        writer.write_bits(encode_fse_table_modes(&ll_mode, &ml_mode, &of_mode), 8);

        encode_table(&ll_mode, &mut writer);
        encode_table(&of_mode, &mut writer);
        encode_table(&ml_mode, &mut writer);

        encode_sequences(codes, &ll_mode, &ml_mode, &of_mode, &mut writer);

        // A later `Repeat` may only refer to a table this block emitted itself: the
        // reference cancels its repeat mode on `Predefined` and `Rle`, and a decoder
        // that tracks the same way must see the same state.
        match ll_mode {
            FseTableMode::Encoded(table) => {
                state.fse_tables.ll_previous = Some(table);
                state.fse_tables.ll_repeat = crate::encoding::frame_compressor::FseRepeat::Check;
            }
            FseTableMode::Predefined(_) | FseTableMode::Rle(_) => {
                state.fse_tables.ll_previous = None;
                state.fse_tables.ll_repeat = crate::encoding::frame_compressor::FseRepeat::None;
            }
            FseTableMode::RepeateLast(_) => {}
        }
        match ml_mode {
            FseTableMode::Encoded(table) => {
                state.fse_tables.ml_previous = Some(table);
                state.fse_tables.ml_repeat = crate::encoding::frame_compressor::FseRepeat::Check;
            }
            FseTableMode::Predefined(_) | FseTableMode::Rle(_) => {
                state.fse_tables.ml_previous = None;
                state.fse_tables.ml_repeat = crate::encoding::frame_compressor::FseRepeat::None;
            }
            FseTableMode::RepeateLast(_) => {}
        }
        match of_mode {
            FseTableMode::Encoded(table) => {
                state.fse_tables.of_previous = Some(table);
                state.fse_tables.of_repeat = crate::encoding::frame_compressor::FseRepeat::Check;
            }
            FseTableMode::Predefined(_) | FseTableMode::Rle(_) => {
                state.fse_tables.of_previous = None;
                state.fse_tables.of_repeat = crate::encoding::frame_compressor::FseRepeat::None;
            }
            FseTableMode::RepeateLast(_) => {}
        }
    }
    writer.flush();
}

/// Encode a block as several partitions, the reference's `ZSTD_compressBlock_splitBlock`.
///
/// Always writes the block: one encoded block when the splitter cuts nothing, or one block per
/// partition when it does. The caller must not follow this with another `compress_block` - the
/// match pass has already happened.
///
/// Everything here follows `ZSTD_compressBlock_splitBlock_internal` (`zstd_compress.c:4232`), and
/// the one part worth calling out is the pair of repcode histories. A partition that goes out raw
/// or RLE moves the *decoder's* offset history but not the encoder's, so `cRep` (what the seqStore
/// implies) and `dRep` (what the decoder will have) are simulated side by side, and a repcode that
/// they disagree on is rewritten to the full offset it means (`ZSTD_seqStore_resolveOffCodes`).
/// `ZSTD_minGain(srcSize, strategy)`: how much smaller a compressed block has to be before it is
/// worth writing at all.
///
/// The reference applies this in `ZSTD_entropyCompressSeqStore`, which both of its block paths go
/// through, so a block - split or not - that comes within this margin of the source goes out raw.
/// Using the bare source size instead keeps blocks that save a handful of bytes, and a 8 KiB
/// partition of high-entropy input is exactly that: the reference writes it raw, this port wrote
/// 8183 bytes of compressed block, and the frames differed by those nine bytes.
pub(crate) fn min_gain(src_size: usize, strategy: crate::encoding::Strategy) -> usize {
    let minlog = if strategy.reference_index() >= 8 {
        strategy.reference_index() - 1
    } else {
        6
    };
    (src_size >> minlog) + 2
}

pub fn compress_block_split<M: Matcher>(
    state: &mut CompressState<M>,
    last_block: bool,
    output: &mut Vec<u8>,
) -> Option<usize> {
    use crate::encoding::block_header::BlockHeader;
    use crate::encoding::levels::is_rle;

    let mut literals = core::mem::take(&mut state.literals);
    let mut sequences = core::mem::take(&mut state.sequences);
    let mut codes = core::mem::take(&mut state.codes);
    literals.clear();
    sequences.clear();

    let prev_table = state.last_huff_table.clone();
    let rep_before = state.rep_offsets;
    let block_src = state.matcher.get_last_space().to_vec();
    collect_sequences(state, &mut literals, &mut sequences);

    let start = output.len();
    // `ZSTD_buildSeqStore` refuses a block shorter than seven bytes before any matcher or entropy
    // work, and `ZSTD_compressBlock_splitBlock` then writes it raw. The split path used to run the
    // rule below on such a block and turned a one-byte trailing zero into an RLE block where the
    // reference writes raw.
    if block_src.len() < 7 {
        state.rep_offsets = rep_before;
        BlockHeader {
            last_block,
            block_type: crate::blocks::block::BlockType::Raw,
            block_size: block_src.len() as u32,
        }
        .serialize(output);
        output.extend_from_slice(&block_src);
        state.literals = literals;
        state.sequences = sequences;
        state.codes = codes;
        return Some(output.len() - start);
    }

    // Literal offsets per sequence, which the splitter prices against and the emission slices by.
    let mut lit_offsets = alloc::vec::Vec::with_capacity(sequences.len() + 1);
    let mut src_offsets = alloc::vec::Vec::with_capacity(sequences.len() + 1);
    let mut lits = 0usize;
    let mut srcs = 0usize;
    lit_offsets.push(0usize);
    src_offsets.push(0usize);
    for sequence in sequences.iter() {
        lits += sequence.ll as usize;
        srcs += (sequence.ll + sequence.ml) as usize;
        lit_offsets.push(lits);
        src_offsets.push(srcs);
    }

    seq_codes_into(&sequences, &mut codes);
    // `ZSTD_resolveBlockSplitterMode` is `strategy >= btopt && windowLog >= 17`, and the second half
    // is not decoration: at `windowLog` 16 the reference emits one block where this port split it in
    // two, and the split cost 63 bytes on a 65 536-byte input with an identical sequence stream.
    //
    // Turning it off here rather than returning early is what keeps the block written at all: this
    // function owns the whole block for the optimal parsers - one match pass, then either one
    // encoded block or one per partition - so an early `None` means no block, and the caller has
    // already committed the source. With no partitions the `splits.is_empty()` path below emits the
    // single block exactly as the reference does when its splitter is off.
    let splits = if state.target_c_block_size != 0 {
        // `ZSTD_c_targetCBlockSize`: the reference divides the sequence store into sub-blocks
        // whose compressed size is around the target (`ZSTD_compressSubBlock_multi`). Its own
        // budget is an entropy estimate over the sequences, and so is this one - the difference
        // is that this port writes each partition as an independent block with its own tables
        // instead of sharing the first sub-block's entropy. The blocks are therefore valid and
        // close to the requested size, but not the reference's bytes.
        derive_target_splits(
            block_src.len(),
            &literals,
            &codes,
            &state.fse_tables,
            prev_table.as_ref(),
            state.parameters.strategy,
            &src_offsets,
            state.compressed_literals,
            state.target_c_block_size,
        )
    } else if state.parameters.block_splitter {
        derive_block_splits(
            &literals,
            &codes,
            &state.fse_tables,
            prev_table.as_ref(),
            state.parameters.strategy,
            &lit_offsets,
            state.compressed_literals,
        )
    } else {
        alloc::vec::Vec::new()
    };

    if splits.is_empty() {
        // Single block: same rule the caller applies, but from the pass already done. Collecting
        // again would advance the matcher's cursor twice.
        let mut payload = alloc::vec::Vec::new();
        write_payload(state, &literals, &codes, &mut payload);
        let src_len = block_src.len();
        // `ZSTD_entropyCompressSeqStore`'s compressibility check, which the reference's
        // single-block path runs too. Without the margin a partition that saves a few bytes is kept
        // as a compressed block where the reference writes it raw.
        let max_c_size = src_len.saturating_sub(min_gain(src_len, state.parameters.strategy));
        let usable = !payload.is_empty()
            && payload.len() < max_c_size
            && payload.len() <= MAX_BLOCK_SIZE as usize;
        // `ZSTD_compressSeqStore_singleBlock` applies the same RLE rule the unsplit path in
        // `compress_fastest` applies: after entropy compression, and only off the frame's first
        // block, an all-equal block whose compressed size is under 25 becomes one payload byte.
        // The splitter owning the block used to skip this rule, so a run of zeros - one match and
        // no literals - stayed a compressed block forever instead of becoming an RLE block after
        // the first one. On the large-dictionary input that was 8 bytes per block against the
        // reference's 4, and 4 915 against 2 428 over 64 MiB.
        let rle_candidate = state.blocks_written != 0 && (payload.len() < 25 || !usable);
        let rle = rle_candidate && is_rle(&block_src);
        if rle {
            BlockHeader {
                last_block,
                block_type: crate::blocks::block::BlockType::RLE,
                block_size: src_len as u32,
            }
            .serialize(output);
            output.push(block_src[0]);
            // An RLE block, like a raw one, does not advance the decoder's repeat history.
            state.rep_offsets = rep_before;
        } else if usable {
            BlockHeader {
                last_block,
                block_type: crate::blocks::block::BlockType::Compressed,
                block_size: payload.len() as u32,
            }
            .serialize(output);
            output.extend_from_slice(&payload);
            state.rep_offsets = crate::encoding::offset_history::rep_after(rep_before, &sequences);
        } else {
            BlockHeader {
                last_block,
                block_type: crate::blocks::block::BlockType::Raw,
                block_size: src_len as u32,
            }
            .serialize(output);
            output.extend_from_slice(&block_src);
            state.rep_offsets = rep_before;
        }
        state.literals = literals;
        state.sequences = sequences;
        state.codes = codes;
        return None;
    }

    // `partitions` ends with the block end, as the reference's array does.
    let mut partitions: alloc::vec::Vec<usize> = splits.iter().map(|&p| p as usize).collect();
    partitions.push(sequences.len());

    let nb_seq = sequences.len();
    // `dRep` and `cRep` both start from the history the matcher left behind, which is what
    // `zc->blockState.prevCBlock->rep` holds when the splitter runs.
    let mut d_rep = state.rep_offsets;
    let mut c_rep = state.rep_offsets;
    let mut seq_start = 0usize;

    for (index, &seq_end) in partitions.iter().enumerate() {
        let is_last = index + 1 == partitions.len();
        // `ZSTD_deriveSeqStoreChunk`: a chunk that reaches the end of the block also owns the
        // trailing literals, the ones no sequence accounts for. Without this the last partition is
        // short by that many bytes - three of them in the 8.6 MB log's block at 4 612 098 - and the
        // decoder would stop short of the block end.
        let (src_end, lit_end) = if is_last {
            (block_src.len(), literals.len())
        } else {
            (src_offsets[seq_end], lit_offsets[seq_end])
        };
        let src_bytes = src_end - src_offsets[seq_start];
        let lit_slice = &literals[lit_offsets[seq_start]..lit_end];
        let src_slice = &block_src[src_offsets[seq_start]..src_end];
        let d_rep_before = d_rep;

        // `ZSTD_seqStore_resolveOffCodes` over this partition: rewrite repcodes the two histories
        // disagree on, and advance both.
        for sequence in sequences[seq_start..seq_end].iter_mut() {
            let ll0 = sequence.ll == 0;
            let mut off_base = sequence.of;
            if off_base <= 3 {
                let d_raw = resolve_repcode(&d_rep, off_base, ll0);
                let c_raw = resolve_repcode(&c_rep, off_base, ll0);
                if d_raw != c_raw {
                    off_base = c_raw + 3;
                    sequence.of = off_base;
                }
            }
            crate::encoding::offset_history::update_rep(&mut d_rep, off_base, ll0);
            crate::encoding::offset_history::update_rep(&mut c_rep, sequence.of, ll0);
        }
        seq_codes_into(&sequences[seq_start..seq_end], &mut codes);

        let mut payload = alloc::vec::Vec::new();
        if !codes.is_empty() {
            write_payload(state, lit_slice, &codes, &mut payload);
        }

        // `ZSTD_minGain`: a partition that does not pay for itself goes out raw, and the decoder's
        // history then skips it entirely.
        let max_c_size = src_bytes.saturating_sub(min_gain(src_bytes, state.parameters.strategy));
        let usable = !payload.is_empty()
            && payload.len() < max_c_size
            && payload.len() <= MAX_BLOCK_SIZE as usize;

        let this_last = last_block && is_last;
        // `ZSTD_compressSeqStore_singleBlock`'s RLE rule, per partition. The first block of the
        // frame is excluded for the reference's decoder-compatibility reason, and the rule is
        // tested on the compressed size, not on the bytes alone.
        let rle_candidate =
            state.blocks_written != 0 && !src_slice.is_empty() && (payload.len() < 25 || !usable);
        let rle = rle_candidate && is_rle(src_slice);
        if rle {
            BlockHeader {
                last_block: this_last,
                block_type: crate::blocks::block::BlockType::RLE,
                block_size: src_slice.len() as u32,
            }
            .serialize(output);
            output.push(src_slice[0]);
            // `*dRep = dRepOriginal`: the decoder never saw this partition's sequences.
            d_rep = d_rep_before;
        } else if usable {
            BlockHeader {
                last_block: this_last,
                block_type: crate::blocks::block::BlockType::Compressed,
                block_size: payload.len() as u32,
            }
            .serialize(output);
            output.extend_from_slice(&payload);
        } else {
            BlockHeader {
                last_block: this_last,
                block_type: crate::blocks::block::BlockType::Raw,
                block_size: src_slice.len() as u32,
            }
            .serialize(output);
            output.extend_from_slice(src_slice);
            // `*dRep = dRepOriginal`: the decoder never saw this partition's sequences.
            d_rep = d_rep_before;
        }

        seq_start = seq_end;
        let _ = nb_seq;
    }

    state.rep_offsets = d_rep;
    state.literals = literals;
    state.sequences = sequences;
    state.codes = codes;
    Some(output.len() - start)
}

/// `ZSTD_resolveRepcodeToRawOffset`: the offset a repcode stands for in a given history.
fn resolve_repcode(rep: &[u32; 3], off_base: u32, ll0: bool) -> u32 {
    let adjusted = off_base - 1 + u32::from(ll0);
    if adjusted == 3 {
        // Only reachable with `ll0`: code 2 with no literals means `rep[0] - 1`.
        return rep[0] - 1;
    }
    rep[adjusted as usize]
}

/// Collect and encode as a single block.
pub fn compress_block<M: Matcher>(state: &mut CompressState<M>, output: &mut Vec<u8>) {
    let mut literals = core::mem::take(&mut state.literals);
    let mut sequences = core::mem::take(&mut state.sequences);
    let mut codes = core::mem::take(&mut state.codes);
    literals.clear();
    sequences.clear();
    collect_sequences(state, &mut literals, &mut sequences);
    seq_codes_into(&sequences, &mut codes);
    write_payload(state, &literals, &codes, output);
    state.literals = literals;
    state.sequences = sequences;
    state.codes = codes;
}

/// Everything one sequence contributes to the sequences section: three FSE symbols
/// and the raw bits each of them carries.
///
/// `encode_literal_length`, `encode_match_len` and `encode_offset` all return that
/// triple, and both the table choice and the bit writer need it, so it is computed
/// once here instead of twice.
#[derive(Clone, Copy)]
/// One sequence, as the three FSE symbols and the raw bits each carries.
///
/// The bit counts are `u8`: nothing in the format carries more than 31 extra bits
/// (`of_bits` reaches 17 in a 128 KiB window, `ll_bits` and `ml_bits` 16). As `usize`
/// they forced eight-byte alignment and padded the struct to 48 bytes; this is 20, and
/// a block's worth of them is allocated and walked for every block.
pub(crate) struct SeqCode {
    ll: u8,
    ll_bits: u8,
    ml: u8,
    ml_bits: u8,
    of: u8,
    of_bits: u8,
    ll_add: u32,
    ml_add: u32,
    of_add: u32,
}

/// Turn the raw sequences into the symbols and extra bits the section is written from.
///
/// Fills a buffer the caller owns and reuses: this runs once per block, and a fresh
/// allocation per block is a fresh allocation per 128 KiB of input.
fn seq_codes_into(sequences: &[crate::blocks::sequence_section::Sequence], out: &mut Vec<SeqCode>) {
    out.clear();
    out.reserve(sequences.len().saturating_sub(out.capacity()));
    for s in sequences {
        let (ll, ll_add, ll_bits) = encode_literal_length(s.ll);
        let (ml, ml_add, ml_bits) = encode_match_len(s.ml);
        let (of, of_add, of_bits) = encode_offset(s.of);
        out.push(SeqCode {
            ll,
            ll_bits: ll_bits as u8,
            ml,
            ml_bits: ml_bits as u8,
            of,
            of_bits: of_bits as u8,
            ll_add,
            ml_add,
            of_add,
        });
    }
}

/// A Huffman table built for an earlier frame, with the histogram that produced it.
///
/// A table is a pure function of the counts; the exact-histogram key therefore makes reuse a
/// re-derivation skipped, never a different answer. Only a compressor that is reused sees a hit -
/// the table is still described in this frame's first block, because a frame cannot refer to the
/// previous one's table.
pub(crate) struct HuffmanFrameCache {
    counts: [u32; 256],
    max_symbol: usize,
    table: huff0_encoder::HuffmanTable,
    /// `table`'s weight description, whole bytes, once a frame has needed it. A pure function
    /// of the table, so replaying it writes exactly the bits `write_table` would.
    description: Option<Vec<u8>>,
}

/// The same idea for one of the three sequence tables: the counts, the stream's last symbol
/// (which the normalisation removes one occurrence of) and the table log decide the table.
pub(crate) struct FseFrameCache {
    counts: [u32; 256],
    last: u8,
    max_log: u8,
    table: FSETable,
}

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
enum FseTableMode<'a> {
    /// The default distribution from RFC 8878: no description bytes at all.
    Predefined(&'a FSETable),
    /// The table from an earlier block in this frame: no description is written.
    RepeateLast(&'a FSETable),
    /// One symbol for the whole block: the table description is that single byte
    /// and every symbol costs zero bits, so no state is written either.
    Rle(u8),
    Encoded(FSETable),
}

/// The default distributions from RFC 8878, in the same form the reference keeps
/// them: a normalized count per code, `-1` marking the low-probability states.
///
/// A block with a few dozen sequences pays 13-24 bytes for the descriptions of
/// three custom tables; these cost nothing and are what the reference picks for
/// exactly those blocks. The distributions are designed for text, so they are only
/// a candidate for small blocks - the selection below is the reference's.
pub(crate) const LL_DEFAULT: [i32; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];
pub(crate) const LL_DEFAULT_LOG: u8 = 6;
pub(crate) const ML_DEFAULT: [i32; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
pub(crate) const ML_DEFAULT_LOG: u8 = 6;
/// `DefaultMaxOff`: the default offset table cannot express a code above 28.
pub(crate) const OF_DEFAULT: [i32; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];
pub(crate) const OF_DEFAULT_LOG: u8 = 5;

impl FseTableMode<'_> {
    /// The table to run the state machine over, or `None` when the stream is RLE
    /// and has no state machine at all.
    fn table(&self) -> Option<&FSETable> {
        match self {
            Self::Rle(_) => None,
            Self::RepeateLast(t) | Self::Predefined(t) => Some(t),
            Self::Encoded(t) => Some(t),
        }
    }
}

/// Port of the reference's `ZSTD_selectEncodingType` for the fast strategy, which is
/// the strategy this encoder implements.
///
/// The reference does not measure here: it has a small, cheap rule. A block with a
/// handful of sequences cannot pay for a table description, so it uses the default
/// distribution; a block with many sequences cannot pay for the default distribution
/// (it is designed for text, not for codes with a single dominant value), so it
/// builds its own. `previous` is the table of the last block that emitted one - the
/// caller clears it after `Predefined`/`Rle`, which is what the format requires for
/// a later `Repeat` to be meaningful.
/// The three histograms the table choice needs, collected in one pass over the codes
/// instead of three.
struct Histograms {
    ll: [u32; 256],
    ml: [u32; 256],
    of: [u32; 256],
    ll_max: u32,
    ml_max: u32,
    of_max: u32,
}

impl Histograms {
    fn of(codes: &[SeqCode]) -> Self {
        let mut h = Self {
            ll: [0; 256],
            ml: [0; 256],
            of: [0; 256],
            ll_max: 0,
            ml_max: 0,
            of_max: 0,
        };
        for code in codes {
            let ll = &mut h.ll[code.ll as usize];
            *ll += 1;
            h.ll_max = h.ll_max.max(*ll);
            let ml = &mut h.ml[code.ml as usize];
            *ml += 1;
            h.ml_max = h.ml_max.max(*ml);
            let of = &mut h.of[code.of as usize];
            *of += 1;
            h.of_max = h.of_max.max(*of);
        }
        h
    }
}

/// What the table choice needs to know about one of the three streams.
///
/// Grouped because the three streams are chosen the same way and each needs the same
/// five things; passing them loose made the function's signature longer than its body.
struct Stream<'a> {
    /// Every sequence in the block, for the "does the previous table know them all"
    /// question.
    codes: &'a [SeqCode],
    /// Histogram of this stream's symbols, counted once for all three streams.
    counts: &'a [u32; 256],
    /// How often the most frequent symbol of this stream occurs.
    most_frequent: u32,
    /// The symbol of the first sequence.
    first: u8,
    /// The symbol of the *last* sequence. `ZSTD_buildCTable` takes one occurrence of it out of the
    /// histogram before normalising, because the last symbol is written by the state initialisation
    /// rather than by a transition.
    last: u8,
}

/// `kInverseProbabilityLog256` from `zstd_compress_sequences.c`: `-log2(p / 256)` in
/// units of 1/256 of a bit.
///
/// The reference compares candidate tables by estimated cost, and this table is how it
/// turns a probability into bits without a floating point unit. Reproduced value for
/// value: the comparison only has to be right relative to itself, but a different
/// rounding would occasionally pick a different table and change the frame.
const INVERSE_PROBABILITY_LOG_256: [u32; 256] = [
    0, 2048, 1792, 1642, 1536, 1453, 1386, 1329, 1280, 1236, 1197, 1162, 1130, 1100, 1073, 1047,
    1024, 1001, 980, 960, 941, 923, 906, 889, 874, 859, 844, 830, 817, 804, 791, 779, 768, 756,
    745, 734, 724, 714, 704, 694, 685, 676, 667, 658, 650, 642, 633, 626, 618, 610, 603, 595, 588,
    581, 574, 567, 561, 554, 548, 542, 535, 529, 523, 517, 512, 506, 500, 495, 489, 484, 478, 473,
    468, 463, 458, 453, 448, 443, 438, 434, 429, 424, 420, 415, 411, 407, 402, 398, 394, 390, 386,
    382, 377, 373, 370, 366, 362, 358, 354, 350, 347, 343, 339, 336, 332, 329, 325, 322, 318, 315,
    311, 308, 305, 302, 298, 295, 292, 289, 286, 282, 279, 276, 273, 270, 267, 264, 261, 258, 256,
    253, 250, 247, 244, 241, 239, 236, 233, 230, 228, 225, 222, 220, 217, 215, 212, 209, 207, 204,
    202, 199, 197, 194, 192, 190, 187, 185, 182, 180, 178, 175, 173, 171, 168, 166, 164, 162, 159,
    157, 155, 153, 151, 149, 146, 144, 142, 140, 138, 136, 134, 132, 130, 128, 126, 123, 121, 119,
    117, 115, 114, 112, 110, 108, 106, 104, 102, 100, 98, 96, 94, 93, 91, 89, 87, 85, 83, 82, 80,
    78, 76, 74, 73, 71, 69, 67, 66, 64, 62, 61, 59, 57, 55, 54, 52, 50, 49, 47, 46, 44, 42, 41, 39,
    37, 36, 34, 33, 31, 30, 28, 26, 25, 23, 22, 20, 19, 17, 16, 14, 13, 11, 10, 8, 7, 5, 4, 2, 1,
];

/// `ZSTD_entropyCost`: the bits `counts` would take with a table built for them.
///
/// Used for the fresh-table side of the comparison: the built table is not measured
/// directly, because part of its cost is the description written before the stream.
fn entropy_cost(counts: &[u32; 256], max: usize, total: usize) -> usize {
    let mut cost: u64 = 0;
    for &count in counts.iter().take(max + 1) {
        let mut norm = (256 * count as u64 / total as u64) as usize;
        if count != 0 && norm == 0 {
            norm = 1;
        }
        cost += count as u64 * INVERSE_PROBABILITY_LOG_256[norm] as u64;
    }
    (cost >> 8) as usize
}

/// `ZSTD_crossEntropyCost`: the bits `counts` would take with `table`'s distribution.
fn cross_entropy_cost(table: &FSETable, norm_log: u8, counts: &[u32; 256], max: usize) -> usize {
    let shift = 8 - norm_log as usize;
    let mut cost: u64 = 0;
    for (symbol, &count) in counts.iter().enumerate().take(max + 1) {
        if count == 0 {
            continue;
        }
        let probability = table.probability(symbol);
        let norm = if probability < 0 {
            1
        } else {
            probability as usize
        };
        cost += count as u64 * INVERSE_PROBABILITY_LOG_256[norm << shift] as u64;
    }
    (cost >> 8) as usize
}

/// `ZSTD_fseBitCost`: the bits `counts` would take with `table`, or `None` when the
/// table gives some symbol a probability of zero and cannot encode it at all.
///
/// The cost is not `tableLog - log2(probability)`. The reference reads it off the symbol's
/// compression transform (`symbolTT.deltaNbBits`) and interpolates linearly inside the
/// interval, which is an approximation of the real cost and differs from it by a few
/// thousandths of a bit per symbol. On 288 sequences that is tens of bits, which is enough to
/// pick a different table than the reference picks.
fn fse_bit_cost(table: &FSETable, counts: &[u32; 256], max: usize) -> Option<usize> {
    let log = table.acc_log() as u32;
    let table_size = 1u32 << log;
    let bad_cost = (log + 1) << 8;
    let mut cost: u64 = 0;
    for (symbol, &count) in counts.iter().enumerate().take(max + 1) {
        if count == 0 {
            continue;
        }
        let probability = table.probability(symbol);
        // `FSE_buildCTable`'s symbol transformation table, from the normalised count. `0` means
        // the table has no slot for the symbol at all and the reference prices it at
        // `tableLog + 1` bits, which can never pass the check below; `-1` and `1` share the
        // "one slot" transform.
        let delta_nb_bits = match probability {
            0 => return None,
            1 | -1 => (log << 16).wrapping_sub(table_size),
            _ => {
                let max_bits_out = log - (probability as u32 - 1).ilog2();
                let min_state_plus = (probability as u32) << max_bits_out;
                (max_bits_out << 16).wrapping_sub(min_state_plus)
            }
        };
        let min_nb_bits = delta_nb_bits >> 16;
        let threshold = (min_nb_bits + 1) << 16;
        let delta_from_threshold = threshold.wrapping_sub(delta_nb_bits.wrapping_add(table_size));
        let normalized = (delta_from_threshold << 8) >> log;
        let bit_cost = (min_nb_bits + 1) * 256 - normalized;
        if bit_cost >= bad_cost {
            return None;
        }
        cost += count as u64 * bit_cost as u64;
    }
    Some((cost >> 8) as usize)
}

/// `ZSTD_NCountCost`: the bytes the table description takes, in bits.
///
/// Kept for the tests below, which check the distribution-based estimate against a built table -
/// the estimate replaced the build in `choose_table`, so this is what keeps the two honest.
#[cfg(test)]
fn ncount_bits(table: &FSETable) -> usize {
    let mut writer = BitWriter::new();
    table.write_table(&mut writer);
    writer.index()
}

#[allow(clippy::too_many_arguments)]
fn choose_table<'a>(
    previous: Option<&'a FSETable>,
    repeat_mode: crate::encoding::frame_compressor::FseRepeat,
    default: Option<&'a FSETable>,
    default_log: u8,
    stream: &Stream<'_>,
    max_log: u8,
    compare_costs: bool,
    dynamic_mult: usize,
    cache: &mut Option<FseFrameCache>,
) -> FseTableMode<'a> {
    let nb_seq = stream.codes.len();
    let most_frequent = stream.most_frequent;

    // One symbol for the whole block. RLE costs one byte and no bits; the default
    // table costs 5-6 bits per symbol, which wins only for one or two sequences.
    if most_frequent as usize == nb_seq {
        return match (default, nb_seq <= 2) {
            (Some(default), true) => FseTableMode::Predefined(default),
            _ => FseTableMode::Rle(stream.first),
        };
    }

    let mut max = 0usize;
    for (symbol, &count) in stream.counts.iter().enumerate() {
        if count > 0 {
            max = symbol;
        }
    }

    if let Some(default) = default {
        if compare_costs {
            // `ZSTD_lazy` and above: estimate what each of the three choices would cost
            // and take the cheapest, which is what `ZSTD_selectEncodingType` does above
            // `ZSTD_lazy`. The units are the reference's: bits, with `ncount_bits`
            // counting the table description and `entropy_cost` assuming an ideal table.
            // The cost of the encoded option, without building its transitions: the description
            // bits come from the distribution and the payload from the counts. The table itself is
            // built at the end, and only if this option wins - on small blocks the predefined or
            // repeat table usually does, and building a table to measure it and then discarding it
            // was a third of the encode.
            // `ZSTD_NCountCost` normalises the *undiminished* histogram - unlike
            // `ZSTD_buildCTable`, which drops one occurrence of the last symbol. The estimate is
            // only ever compared against other estimates, so it answers a slightly different
            // question than the build does, and that is the reference's behaviour.
            let mut probs = [0i32; 256];
            let (len, acc_log) =
                normalize_histogram(stream.counts, max_log, false, None, &mut probs);
            // `compressedCost = (NCountCost << 3) + ZSTD_entropyCost(...)`: the description is
            // rounded up to whole bytes before being priced, because `FSE_writeNCount` returns a
            // byte count. Pricing the exact bits made the encoded option look up to seven bits
            // cheaper than the reference thinks it is, which is enough to lose a comparison it
            // wins.
            let compressed =
                description_bits(&probs[..len], acc_log) + entropy_cost(stream.counts, max, nb_seq);
            let basic = cross_entropy_cost(default, default_log, stream.counts, max);
            // `ERROR(GENERIC)` in the reference is a huge number, so an unusable repeat
            // simply loses every comparison; `None` says the same thing.
            // `ZSTD_selectEncodingType`: a repeat is only priced when `repeatMode` is not
            // `None`. After a block writes its own table the mode is `Check`, so the next
            // block may still repeat; after a default or RLE table it is `None`, so it may not.
            let repeat = if repeat_mode == crate::encoding::frame_compressor::FseRepeat::None {
                None
            } else {
                previous.and_then(|table| fse_bit_cost(table, stream.counts, max))
            };
            match repeat {
                Some(repeat) if basic <= repeat && basic <= compressed => {
                    return FseTableMode::Predefined(default)
                }
                Some(repeat) if repeat <= compressed => {
                    return FseTableMode::RepeateLast(
                        previous.expect("a repeat cost implies a table"),
                    )
                }
                None if basic <= compressed => return FseTableMode::Predefined(default),
                _ => {}
            }
            // The estimate above asked what a table built from the *undiminished* histogram would
            // cost; the table written to the frame is built from the diminished one, because
            // `ZSTD_buildCTable` normalises a count with the last symbol's occurrence removed. Two
            // different distributions, and using the estimate's one here wrote a description the
            // reference never writes - a single differing bit in the first byte, and a frame that
            // was one byte short.
            let mut probs = [0i32; 256];
            let (len, acc_log) =
                normalize_histogram(stream.counts, max_log, false, Some(stream.last), &mut probs);
            return FseTableMode::Encoded(cached_or_built(stream, max_log, cache, || {
                build_table_from_probabilities(&probs[..len], acc_log)
            }));
        }

        // Below `ZSTD_lazy` the reference repeats a table only when `ZSTD_dictNCountRepeat`
        // marked it valid - which in 1.6.0 only a formatted dictionary does. This branch used to
        // have no repeat at all because such a table could not exist; now it can.
        if repeat_mode == crate::encoding::frame_compressor::FseRepeat::Valid && nb_seq < 1000 {
            if let Some(previous) = previous {
                return FseTableMode::RepeateLast(previous);
            }
        }
        // `dynamicFse_nbSeq_min` = `((1 << defaultLog) * (10 - strategy)) >> 3`. The
        // multiplier is the reference's hedge against building a table for a block that
        // cannot repay its description, and it shrinks as the strategy gets slower
        // because a slower strategy tends to emit fewer, more predictable sequences.
        let dynamic_min = ((1usize << default_log) * dynamic_mult) >> 3;
        if nb_seq < dynamic_min || (most_frequent as usize) < (nb_seq >> (default_log - 1)) {
            return FseTableMode::Predefined(default);
        }
    }

    FseTableMode::Encoded(cached_or_built(stream, max_log, cache, || {
        build_table_from_histogram(stream.counts, max_log, false, Some(stream.last))
    }))
}

/// The table a stream's histogram produces, reusing the previous frame's build when nothing that
/// decides it has changed.
///
/// `build` is a pure function of the three fields of the key, so a hit writes the same bytes a
/// miss would - including the description, which the caller still emits for this frame.
fn cached_or_built(
    stream: &Stream<'_>,
    max_log: u8,
    cache: &mut Option<FseFrameCache>,
    build: impl FnOnce() -> FSETable,
) -> FSETable {
    if let Some(cached) = cache.as_ref().filter(|cached| {
        cached.max_log == max_log && cached.last == stream.last && cached.counts == *stream.counts
    }) {
        return cached.table.clone();
    }
    let table = build();
    *cache = Some(FseFrameCache {
        counts: *stream.counts,
        last: stream.last,
        max_log,
        table: table.clone(),
    });
    table
}

fn encode_table(mode: &FseTableMode<'_>, writer: &mut BitWriter<&mut Vec<u8>>) {
    match mode {
        FseTableMode::RepeateLast(_) | FseTableMode::Predefined(_) => {}
        FseTableMode::Rle(symbol) => writer.write_bits(u32::from(*symbol), 8),
        FseTableMode::Encoded(table) => table.write_table(writer),
    }
}

fn encode_fse_table_modes(
    ll_mode: &FseTableMode<'_>,
    ml_mode: &FseTableMode<'_>,
    of_mode: &FseTableMode<'_>,
) -> u8 {
    fn mode_to_bits(mode: &FseTableMode<'_>) -> u8 {
        match mode {
            FseTableMode::Predefined(_) => 0,
            FseTableMode::Rle(_) => 1,
            FseTableMode::Encoded(_) => 2,
            FseTableMode::RepeateLast(_) => 3,
        }
    }
    mode_to_bits(ll_mode) << 6 | mode_to_bits(of_mode) << 4 | mode_to_bits(ml_mode) << 2
}

#[allow(clippy::too_many_arguments)]
fn encode_sequences(
    codes: &[SeqCode],
    ll_mode: &FseTableMode<'_>,
    ml_mode: &FseTableMode<'_>,
    of_mode: &FseTableMode<'_>,
    writer: &mut BitWriter<&mut Vec<u8>>,
) {
    let last = codes.len() - 1;
    let code = codes[last];
    // The three tables are resolved once, outside the loop. `write_transition` used to take the
    // `FseTableMode` and call `table()` itself, which is a match per symbol per lane: three of them
    // for every sequence, on the hottest loop of the sequences section.
    let ll_table = ll_mode.table();
    let ml_table = ml_mode.table();
    let of_table = of_mode.table();
    let mut ll_state = ll_table.map(|t| t.start_slot(code.ll));
    let mut ml_state = ml_table.map(|t| t.start_slot(code.ml));
    let mut of_state = of_table.map(|t| t.start_slot(code.of));

    writer.write_bits(code.ll_add, code.ll_bits as usize);
    writer.write_bits(code.ml_add, code.ml_bits as usize);
    writer.write_bits(code.of_add, code.of_bits as usize);

    // encode backwards so the decoder reads the first sequence first
    if codes.len() > 1 {
        for code in codes[..last].iter().rev() {
            write_transition(of_table, code.of, &mut of_state, writer);
            write_transition(ml_table, code.ml, &mut ml_state, writer);
            write_transition(ll_table, code.ll, &mut ll_state, writer);

            writer.write_bits(code.ll_add, code.ll_bits as usize);
            writer.write_bits(code.ml_add, code.ml_bits as usize);
            writer.write_bits(code.of_add, code.of_bits as usize);
        }
    }
    write_state(ml_table, ml_state, writer);
    write_state(of_table, of_state, writer);
    write_state(ll_table, ll_state, writer);

    #[cfg(feature = "instrumentation")]
    if std::env::var_os("EST_TRACE").is_some() {
        std::eprintln!(
            "EST nbSeq={} ll_log={} ml_log={} of_log={} llv={:?} mlv={:?} ofv={:?} at_bit={}",
            codes.len(),
            ll_mode.table().map_or(0, |t| t.table_size.ilog2()),
            ml_mode.table().map_or(0, |t| t.table_size.ilog2()),
            of_mode.table().map_or(0, |t| t.table_size.ilog2()),
            ll_state,
            ml_state,
            of_state,
            writer.misaligned()
        );
    }
    let bits_to_fill = writer.misaligned();
    if bits_to_fill == 0 {
        writer.write_bits(1u32, 8);
    } else {
        writer.write_bits(1u32, bits_to_fill);
    }
}

/// Writes the bits that move the decoder from `state` to the state for `code`.
/// An RLE stream has no state and spends no bits here.
#[inline]
fn write_transition(
    table: Option<&FSETable>,
    code: u8,
    state: &mut Option<usize>,
    writer: &mut BitWriter<&mut Vec<u8>>,
) {
    let (Some(table), Some(slot)) = (table, state.as_mut()) else {
        return;
    };
    // One arithmetic step and two array reads, where this used to search the symbol's
    // state list for the entry covering the current value.
    let (bits, num_bits, next) = table.transition(code, *slot);
    writer.write_bits(bits, num_bits);
    *slot = next;
}

/// Writes the state the decoder starts from, which is the state we ended at
/// because the stream is read backwards.
#[inline]
fn write_state(
    table: Option<&FSETable>,
    slot: Option<usize>,
    writer: &mut BitWriter<&mut Vec<u8>>,
) {
    let (Some(table), Some(slot)) = (table, slot) else {
        return;
    };
    writer.write_bits(slot as u64, table.table_size.ilog2() as usize);
}

fn encode_seqnum(seqnum: usize, writer: &mut BitWriter<impl AsMut<Vec<u8>>>) {
    const UPPER_LIMIT: usize = 0xFFFF + 0x7F00;
    match seqnum {
        1..=127 => writer.write_bits(seqnum as u32, 8),
        128..=0x7FFF => {
            let upper = ((seqnum >> 8) | 0x80) as u8;
            let lower = seqnum as u8;
            writer.write_bits(upper, 8);
            writer.write_bits(lower, 8);
        }
        0x8000..=UPPER_LIMIT => {
            let encode = seqnum - 0x7F00;
            let upper = (encode >> 8) as u8;
            let lower = encode as u8;
            writer.write_bits(255u8, 8);
            writer.write_bits(upper, 8);
            writer.write_bits(lower, 8);
        }
        _ => unreachable!(),
    }
}

/// The literal-length code and its extra bits, for tests that check another implementation of the
/// same table against this one.
#[cfg(test)]
pub(crate) fn encode_literal_length_for_test(len: u32) -> (u8, u32, usize) {
    encode_literal_length(len)
}

/// The match-length code and its extra bits, likewise.
#[cfg(test)]
pub(crate) fn encode_match_len_for_test(len: u32) -> (u8, u32, usize) {
    encode_match_len(len)
}

fn encode_literal_length(len: u32) -> (u8, u32, usize) {
    match len {
        0..=15 => (len as u8, 0, 0),
        16..=17 => (16, len - 16, 1),
        18..=19 => (17, len - 18, 1),
        20..=21 => (18, len - 20, 1),
        22..=23 => (19, len - 22, 1),
        24..=27 => (20, len - 24, 2),
        28..=31 => (21, len - 28, 2),
        32..=39 => (22, len - 32, 3),
        40..=47 => (23, len - 40, 3),
        48..=63 => (24, len - 48, 4),
        64..=127 => (25, len - 64, 6),
        128..=255 => (26, len - 128, 7),
        256..=511 => (27, len - 256, 8),
        512..=1023 => (28, len - 512, 9),
        1024..=2047 => (29, len - 1024, 10),
        2048..=4095 => (30, len - 2048, 11),
        4096..=8191 => (31, len - 4096, 12),
        8192..=16383 => (32, len - 8192, 13),
        16384..=32767 => (33, len - 16384, 14),
        32768..=65535 => (34, len - 32768, 15),
        65536..=131071 => (35, len - 65536, 16),
        131072.. => unreachable!(),
    }
}

fn encode_match_len(len: u32) -> (u8, u32, usize) {
    match len {
        0..=2 => unreachable!(),
        3..=34 => (len as u8 - 3, 0, 0),
        35..=36 => (32, len - 35, 1),
        37..=38 => (33, len - 37, 1),
        39..=40 => (34, len - 39, 1),
        41..=42 => (35, len - 41, 1),
        43..=46 => (36, len - 43, 2),
        47..=50 => (37, len - 47, 2),
        51..=58 => (38, len - 51, 3),
        59..=66 => (39, len - 59, 3),
        67..=82 => (40, len - 67, 4),
        83..=98 => (41, len - 83, 4),
        99..=130 => (42, len - 99, 5),
        131..=258 => (43, len - 131, 7),
        259..=514 => (44, len - 259, 8),
        515..=1026 => (45, len - 515, 9),
        1027..=2050 => (46, len - 1027, 10),
        2051..=4098 => (47, len - 2051, 11),
        4099..=8194 => (48, len - 4099, 12),
        8195..=16386 => (49, len - 8195, 13),
        16387..=32770 => (50, len - 16387, 14),
        32771..=65538 => (51, len - 32771, 15),
        65539..=131074 => (52, len - 65539, 16),
        131075.. => unreachable!(),
    }
}

fn encode_offset(len: u32) -> (u8, u32, usize) {
    let log = len.ilog2();
    let lower = len & ((1 << log) - 1);
    (log as u8, lower, log as usize)
}

fn raw_literals(literals: &[u8], writer: &mut BitWriter<&mut Vec<u8>>) {
    write_uncompressed_literals(0, literals, writer);
}

/// RLE literals: one byte on the wire, `regenerated_size` copies on the way out.
///
/// The reference takes this path whenever every literal is the same byte (`ZSTD_compressLiterals`
/// checks for it before building a tree). Ours went to Huffman instead, and a one-symbol histogram
/// has no code to give that symbol - the table comes out with a zero length for it - so a treeless
/// block inherited the previous table and the encoder asserted on a symbol with no code. Data as
/// ordinary as text whose block literals happen to be one repeated byte hit it.
fn rle_literals(literals: &[u8], writer: &mut BitWriter<&mut Vec<u8>>) {
    let value = literals[0];
    write_uncompressed_literals(1, literals, writer);
    writer.append_bytes(&[value]);
}

/// Header shared by the raw and RLE literal sections: the type in two bits, then the size in the
/// same three widths `ZSTD_noCompressLiterals` uses, then the body.
fn write_uncompressed_literals(
    section_type: u8,
    literals: &[u8],
    writer: &mut BitWriter<&mut Vec<u8>>,
) {
    writer.write_bits(section_type, 2);
    // One byte for <= 31 literals, two for <= 4095, three above. The 5-bit form writes
    // `(len << 3)` in C, which puts bit 2 (the low Size_Format bit) always zero and uses len's own
    // low bit as the high Size_Format bit - the field below encodes that directly.
    let len = literals.len();
    if len <= 31 {
        writer.write_bits((len << 1) as u32, 6);
    } else if len <= 4095 {
        writer.write_bits(0b01u8, 2);
        writer.write_bits(len as u32, 12);
    } else {
        writer.write_bits(0b11u8, 2);
        writer.write_bits(len as u32, 20);
    }
    if section_type == 0 {
        writer.append_bytes(literals);
    }
}

/// The count of the most frequent byte in `data`, which is what `HIST_count_simple` returns as
/// `largest`. Used only by the uncompressibility sample, so it allocates nothing and counts into a
/// stack array.
fn largest_count(data: &[u8]) -> usize {
    let mut counts = [0u32; 256];
    for &byte in data {
        counts[byte as usize] += 1;
    }
    counts.iter().copied().max().unwrap_or(0) as usize
}

/// The description bits of `table`, from a frame cache when they are already known.
///
/// A description is a pure function of the table: the count of weights, their FSE table and its
/// header. Computing it means building an FSE table for the weights and encoding them, which on a
/// small block is the largest fixed item left in the literal path; replaying the bytes costs a
/// few `write_bits`.
fn description_for(
    table: &huff0_encoder::HuffmanTable,
    frame_cache: &mut Option<HuffmanFrameCache>,
    cacheable: bool,
) -> Option<Vec<u8>> {
    if cacheable {
        if let Some(cached) = frame_cache
            .as_ref()
            .and_then(|cached| cached.description.as_ref())
        {
            return Some(cached.clone());
        }
    }
    let description = huff0_encoder::table_description(table)?;
    if cacheable {
        if let Some(cached) = frame_cache.as_mut() {
            cached.description = Some(description.clone());
        }
    }
    Some(description)
}

/// Append a cached description, byte for byte, to a writer that may be at any bit offset.
fn write_description(writer: &mut BitWriter<&mut Vec<u8>>, description: &[u8]) {
    let mut chunks = description.chunks_exact(4);
    for chunk in &mut chunks {
        writer.write_bits(
            u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
            32,
        );
    }
    for &byte in chunks.remainder() {
        writer.write_bits(byte, 8);
    }
}

#[allow(clippy::too_many_arguments)]
fn compress_literals(
    literals: &[u8],
    num_sequences: usize,
    last_table: Option<&huff0_encoder::HuffmanTable>,
    huf_repeat: crate::encoding::frame_compressor::HufRepeat,
    frame_cache: &mut Option<HuffmanFrameCache>,
    strategy: crate::encoding::parameters::Strategy,
    target_length: u32,
    compressed: bool,
    writer: &mut BitWriter<&mut Vec<u8>>,
) -> Option<huff0_encoder::HuffmanTable> {
    let reset_idx = writer.index();

    // `--no-compress-literals`: `ZSTD_literalsCompressionIsDisabled` is true because the mode is
    // `ZSTD_ps_disable` rather than because of the `fast` rule below, and the answer is the same -
    // `ZSTD_noCompressLiterals`, which is the raw form with no table.
    if !compressed {
        raw_literals(literals, writer);
        return None;
    }

    // `ZSTD_literalsCompressionIsDisabled`: the `fast` strategy with a widened step never
    // compresses literals at all.
    //
    // ```c
    // return (cctxParams->cParams.strategy == ZSTD_fast) && (cctxParams->cParams.targetLength > 0);
    // ```
    //
    // `targetLength` is the fast loop's step, so it is set exactly by the `--fast=N` levels and by
    // no positive level: level 1's row has `targetLength = 0`, row 0 - the baseline the negative
    // levels are built on - has 1. That asymmetry is the whole reason level 1 matched the reference
    // byte for byte on the 8.6 MB log while `-1` was 21 % smaller than it: we compressed literals
    // the reference stores raw. Measured on `log.txt`, `-1`: 583 281 against 743 121.
    //
    // The check comes before every other one in the reference, including the "too small to bother"
    // floor, so it is first here too.
    if strategy == crate::encoding::parameters::Strategy::Fast && target_length > 0 {
        raw_literals(literals, writer);
        return None;
    }

    // A block whose bytes are all matches has no literals at all. An empty histogram has no
    // Huffman tree to build - `build_from_data` would walk an all-zero count array backwards and
    // index out of bounds - and there is nothing to compress, so write the raw form directly:
    // a one-byte header declaring zero literals, exactly as `ZSTD_noCompressLiterals` does.
    if literals.is_empty() {
        raw_literals(literals, writer);
        return None;
    }

    // The reference does not even attempt Huffman on a short literal run: `srcSize <=
    // COMPRESS_LITERALS_SIZE_MIN` (63) goes straight to `ZSTD_noCompressLiterals`, and the
    // threshold drops to 6 when a previous table is reusable, because then only the treeless
    // header is at stake. Building the tree costs a histogram over the run, a sort, and the
    // table description - all of which is wasted when the description cannot pay for itself.
    //
    // Measured on a 172-byte ACL descriptor, where the whole fixed cost is 18 us: this is
    // where a large part of it sat. `literals.len() == 0` and the all-equal case are handled
    // above, so the comparison happens only for a run that could have been compressed.
    // `ZSTD_minLiteralsToCompress`: `8 << min(9 - strategy, 3)`, which falls from 64 bytes at the
    // fast and greedy strategies to 8 at `btultra2`, because a slower parser emits fewer and more
    // skewed literal runs. It used to be a flat 63 - the `fast` row's value - which made every
    // level above `greedy` skip compression on runs the reference compresses.
    //
    // The reference also has a 6-byte floor, but only when `HUF_repeat_valid`, and that state is
    // unreachable in the frame path: a block that writes a new table leaves `HUF_repeat_check`
    // behind, and a reuse leaves the previous value untouched - `ZSTD_compressLiterals` writes
    // `nextHuf->repeatMode` only in the `set_compressed` branch. Measured on nine frames (400 KB,
    // 1 MB, 2 MB at levels 5, 9, 13): `repeatMode` is 0 on the first block and 1 on every other,
    // never 2. `valid` comes from a dictionary that ships a validated table, which this port does
    // not support. Treating "a table exists" as `valid` applied a 6-byte threshold to runs the
    // reference weighs against 64, and cost the last block of the 1 MB frame at level 5: 58
    // literals went out treeless in 30 bytes where the reference writes them raw in 58, a 27-byte
    // frame difference that had been misread as a matcher defect.
    //
    // The comparison is `<`, not `<=`: a run of exactly the threshold is attempted.
    let shift = core::cmp::min(9 - strategy.reference_index(), 3);
    // `ZSTD_minLiteralsToCompress`: a dictionary-valid table lowers the floor from 64 to 6,
    // because reusing it costs only the treeless header.
    let min_lit_size = if huf_repeat == crate::encoding::frame_compressor::HufRepeat::Valid {
        6
    } else {
        8usize << shift
    };
    if literals.len() < min_lit_size {
        raw_literals(literals, writer);
        return None;
    }

    // `HUF_compress_internal`'s first move when the dictionary table is `valid` and the caller
    // passed `HUF_flags_preferRepeat`: encode with the old table immediately. It comes before the
    // RLE check, the sample heuristic and the histogram heuristic, so a small run is treeless even
    // when its histogram would have refused a new table. That is the whole point of a validated
    // dictionary table: its description is already paid for. Measured on the 15-literal first
    // block of `NetworkManager.service` at level 1: the reference writes a treeless section of 12
    // bytes, and applying the `largest <= (len >> 7) + 4` test first stored them raw.
    let valid_prefer_repeat = huf_repeat == crate::encoding::frame_compressor::HufRepeat::Valid
        && strategy.reference_index() < 4
        && literals.len() <= 1024
        && last_table.is_some();

    // RLE comes *after* the size floor, not before it. `ZSTD_compressLiterals` reaches the RLE form
    // only through `HUF_compress` returning 1, so a run shorter than `ZSTD_minLiteralsToCompress`
    // is stored raw even when every byte is identical - and the type byte is what shows it: on a
    // 20 MB input the final block holds one literal, we wrote `0x09` (type 01, RLE) where the
    // reference writes `0x08` (type 00, raw). A Huffman table over a one-symbol histogram has a
    // zero-length code, so RLE is the only compression left at that size.
    if !valid_prefer_repeat && literals.iter().all(|&byte| byte == literals[0]) {
        rle_literals(literals, writer);
        return None;
    }

    // `ZSTD_entropyCompressSeqStore_internal` (`zstd_compress.c:2892`) decides first whether the run
    // even looks compressible, from the ratio of literals to sequences:
    //
    // ```c
    // int const suspectUncompressible = (numSequences == 0) || (litSize / numSequences >= 20);
    // ```
    //
    // A block where every sequence carries 20 literals or more is a block the match finder barely
    // touched, and `HUF_compress_internal` then spends a *sample* before the histogram - the first
    // and last `SUSPECT_INCOMPRESSIBLE_SAMPLE_SIZE` (4096) bytes - and gives up if those two samples
    // hold no symbol more than `((2 * 4096) >> 7) + 4` times:
    //
    // ```c
    // if (largestTotal <= ((2 * SUSPECT_INCOMPRESSIBLE_SAMPLE_SIZE) >> 7)+4) return 0;
    // ```
    //
    // This port had neither check, so it built a full Huffman table - histogram, sort, table
    // construction, description - and then priced the result, only to throw it away on
    // incompressible input. Measured on 65 520 bytes of random data at level 1: `compress_literals`
    // was 639 516 Ir of a 1 372 282 Ir run, 34 % of the level, against 7.9 % for the matcher.
    const SUSPECT_SAMPLE_SIZE: usize = 4096;
    const SUSPECT_SAMPLE_RATIO: usize = 10;
    const SUSPECT_LITERAL_RATIO: usize = 20;
    let suspect_uncompressible =
        num_sequences == 0 || literals.len() / num_sequences >= SUSPECT_LITERAL_RATIO;
    if !valid_prefer_repeat
        && suspect_uncompressible
        && literals.len() >= SUSPECT_SAMPLE_SIZE * SUSPECT_SAMPLE_RATIO
    {
        let largest_begin = largest_count(&literals[..SUSPECT_SAMPLE_SIZE]);
        let largest_end = largest_count(&literals[literals.len() - SUSPECT_SAMPLE_SIZE..]);
        if largest_begin + largest_end <= ((2 * SUSPECT_SAMPLE_SIZE) >> 7) + 4 {
            raw_literals(literals, writer);
            return None;
        }
    }

    let mut counts = [0u32; 256];
    for &byte in literals {
        counts[byte as usize] += 1;
    }
    let largest = counts.iter().copied().max().unwrap_or(0) as usize;
    // The highest byte that occurs at all, which is how much of the alphabet the table needs.
    // Taken with a second scan rather than a branch inside the counting loop: that branch is
    // almost never taken and costs more than the 256-entry scan it saves.
    let max_symbol = counts.iter().rposition(|&count| count != 0).unwrap_or(0);

    // `HUF_compress_internal` (`huf_compress.c:1387`), immediately after the histogram and before
    // any table work: "heuristic : probably not compressible enough". Uniform-looking data cannot
    // pay for a table description, and the check is one comparison.
    if !valid_prefer_repeat && largest <= (literals.len() >> 7) + 4 {
        raw_literals(literals, writer);
        return None;
    }

    // `HUF_flags_preferRepeat` is set by `ZSTD_compressLiterals` when the strategy is below
    // `ZSTD_lazy` and the run is at most 1 KiB: on such a run the table description is a large
    // part of the cost, so the reference reuses the previous table whenever it can encode the
    // bytes at all, without pricing anything. Above that it compares estimates.
    let prefer_repeat = strategy.reference_index() < 4 && literals.len() <= 1024;
    let reusable = last_table.filter(|table| table.covers(literals));

    // `HUF_flags_optimalDepth` is set from `ZSTD_btultra` up (`huf.h:117`), so those levels probe
    // the Huffman depth instead of taking the FSE estimate. Levels 16 and 17 keep the estimate -
    // which is why they matched byte for byte while 18 did not.
    let optimal_depth = strategy.reference_index() >= 8;
    let new_encoder_table = if optimal_depth {
        huff0_encoder::HuffmanTable::build_from_data_optimal(literals)
    } else if let Some(cached) = frame_cache.as_ref().filter(|cached| {
        cached.max_symbol == max_symbol && cached.counts[..=max_symbol] == counts[..=max_symbol]
    }) {
        // Same histogram as the previous frame: the table is the same table.
        cached.table.clone()
    } else {
        // The histogram above is the one the table is built from; `build_from_data` would walk
        // the literal run a second time to count the same bytes again.
        let wide: [usize; 256] = core::array::from_fn(|symbol| counts[symbol] as usize);
        let table = huff0_encoder::HuffmanTable::build_from_counts(&wide[..=max_symbol]);
        *frame_cache = Some(HuffmanFrameCache {
            counts,
            max_symbol,
            table: table.clone(),
            description: None,
        });
        table
    };
    let (encoder_table, new_table) = match reusable {
        Some(previous) if prefer_repeat => (previous, false),
        Some(previous) => match new_encoder_table.description_len() {
            Some(description) => {
                let old_size = previous.estimated_compressed_size(&counts);
                let new_size = new_encoder_table.estimated_compressed_size(&counts);
                // `oldSize <= hSize + newSize`: the old table wins when reusing it costs no more
                // than describing a new one and paying for its payload. `hSize + 12 >= srcSize` is
                // the reference's second way out - a description that eats the run is never worth
                // writing.
                if old_size <= description + new_size || description + 12 >= literals.len() {
                    (previous, false)
                } else {
                    (&new_encoder_table, true)
                }
            }
            // No legal description: only the previous table can carry these literals.
            None => (previous, false),
        },
        None => (&new_encoder_table, true),
    };

    if new_table {
        writer.write_bits(2u8, 2); // compressed literals type
    } else {
        writer.write_bits(3u8, 2); // treeless compressed literals type
    }

    // `ZSTD_compressLiterals` picks a single stream below 256 literals; the jump
    // table of the 4-stream mode costs 6 bytes and buys nothing at this size. A valid dictionary
    // table forces the single-stream form up to the 1 KiB header boundary (`if (repeat ==
    // HUF_repeat_valid && lhSize == 3) singleStream = 1`).
    let single_stream = literals.len() < 256
        || (huf_repeat == crate::encoding::frame_compressor::HufRepeat::Valid
            && literals.len() < 1024);
    let (size_format, size_bits) = match literals.len() {
        _ if single_stream => (0b00u8, 10),
        0..1024 => (0b01, 10),
        1024..16384 => (0b10, 14),
        16384..262144 => (0b11, 18),
        _ => unimplemented!("too many literals"),
    };

    writer.write_bits(size_format, 2);
    writer.write_bits(literals.len() as u32, size_bits);
    let size_index = writer.index();
    writer.write_bits(0u32, size_bits);
    let index_before = writer.index();
    // The description is written here, from the cache when this frame's histogram repeats the
    // previous one; the payload is always encoded from the actual literals.
    let table_written = if new_table {
        match description_for(encoder_table, frame_cache, !optimal_depth) {
            Some(description) => {
                write_description(writer, &description);
                true
            }
            None => false,
        }
    } else {
        true
    };
    let mut encoder = huff0_encoder::HuffmanEncoder::new(encoder_table, writer);
    if table_written {
        if size_format == 0 {
            encoder.encode_payload(literals);
        } else {
            encoder.encode_payload4x(literals);
        }
    }
    // The weight table may have no legal description at all (a degenerate FSE
    // table, see `HuffmanEncoder::write_table`); such literals are stored raw.
    if !table_written {
        writer.reset_to(reset_idx);
        raw_literals(literals, writer);
        return None;
    }
    let encoded_len = (writer.index() - index_before) / 8;
    writer.change_bits(size_index, encoded_len as u64, size_bits);

    // `ZSTD_minGain`: `(srcSize >> minlog) + 2`, where `minlog` is 6 below `btultra` and one less
    // than the strategy number above it. The reference stores the literals raw when the compressed
    // payload comes within that margin of the run itself - `cLitSize >= srcSize - minGain`. The
    // margin exists because a compressed run still costs its header; comparing the payload against
    // the run with no margin was a byte-level difference on short runs.
    let minlog = if strategy.reference_index() >= 8 {
        strategy.reference_index() - 1
    } else {
        6
    };
    let min_gain = (literals.len() >> minlog) + 2;

    // If the payload is too close to the run, raw literals are cheaper.
    if encoded_len + min_gain >= literals.len() {
        writer.reset_to(reset_idx);
        raw_literals(literals, writer);
        None
    } else if new_table {
        Some(new_encoder_table)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Post-block splitter: `ZSTD_deriveBlockSplits` from `zstd_compress.c:4210`.
//
// The reference has two splitter stages and this crate only had the first. `presplit.rs` cuts the
// *input* into 8 KiB chunks before matching; this one cuts the finished sequence store, and only
// for `strategy >= btopt` with `windowLog >= 17` (`ZSTD_resolveBlockSplitterMode`). On the 8.6 MB
// log at levels 16 and 17 the sequence stream is identical to the reference's and the frames still
// differ by 22 and 56 bytes: this stage is the whole remainder.
// ---------------------------------------------------------------------------------------------

/// `MIN_SEQUENCES_BLOCK_SPLITTING`: below this a half is not worth pricing.
const MIN_SEQUENCES_BLOCK_SPLITTING: usize = 300;
/// `ZSTD_MAX_NB_BLOCK_SPLITS`: a 128 KiB block of 3-byte matches has enough sequences for more.
const MAX_NB_BLOCK_SPLITS: usize = 196;
/// `LONGNBSEQ`: above this the sequence count is written in three bytes.
#[allow(dead_code)]
const LONG_NB_SEQ: usize = 0x7F00;

/// `ZSTD_estimateBlockSize_literal` (`zstd_compress.c:4490`).
///
/// Note what `set_basic` returns: the raw run's own length, with **no** section header added, while
/// every compressed branch pays `3 + (>=1 KiB) + (>=16 KiB)` plus six bytes for the four-stream jump
/// table. Getting that asymmetry wrong shifts every comparison by a few bytes per chunk and picks
/// different cut points.
#[allow(dead_code)]
fn estimate_literals(
    literals: &[u8],
    last_table: Option<&huff0_encoder::HuffmanTable>,
    strategy: crate::encoding::parameters::Strategy,
    compressed: bool,
) -> usize {
    let lit_size = literals.len();
    let header = 3 + usize::from(lit_size >= 1024) + usize::from(lit_size >= 16384);

    // `if (hufMetadata->hType == set_basic) return litSize;`: with literal compression disabled the
    // metadata says `set_basic` for every chunk, so the estimate is the raw run and no tree is
    // grown for it. This is what the block splitter reads, so getting it wrong moves the cuts.
    if !compressed {
        return lit_size;
    }
    if literals.is_empty() {
        return lit_size; // `set_basic`: nothing to write but the run itself
    }
    if literals.iter().all(|&b| b == literals[0]) {
        return 1; // `set_rle`
    }
    // `ZSTD_buildBlockEntropyStats_literals` refuses to attempt a tree at or below
    // `COMPRESS_LITERALS_SIZE_MIN` (63) - the flat value, not the encoder's `8 << min(9 - strat, 3)`.
    if lit_size <= 63 {
        return lit_size;
    }

    let mut counts = [0u32; 256];
    let mut max_symbol = 0usize;
    for &byte in literals {
        counts[byte as usize] += 1;
        max_symbol = max_symbol.max(byte as usize);
    }
    // `heuristic: likely not compressible`
    let largest = counts.iter().copied().max().unwrap_or(0) as usize;
    if largest <= (lit_size >> 7) + 4 {
        return lit_size;
    }

    // `ZSTD_buildBlockEntropyStats` passes `HUF_flags_optimalDepth` when the strategy is
    // `btultra` or above (`zstd_compress.c:3775`, `huf.h:117`), so the *estimator* probes the
    // depth there exactly as the encoder does. Taking the cheap path here priced a table the
    // reference never builds: at level 19 on the 8 MiB fixture the chunk of 2 065 literals came
    // out 69 bytes of description against 62, and 1 322 of payload against 1 328 - seven bytes
    // more of header and six fewer of data, a net one. That one byte decided a split: the halves
    // estimated 30 854 against 30 855 for the whole, where the reference saw 30 854 against
    // 30 854 and kept the block, and the frame came out 17 bytes larger through five levels'
    // worth of segmentation that followed from it.
    let candidate = if strategy.reference_index() >= 8 {
        huff0_encoder::HuffmanTable::build_from_data_optimal(literals)
    } else {
        huff0_encoder::HuffmanTable::build_from_data(literals)
    };
    // `if (repeat == HUF_repeat_check && !HUF_validateCTable(...)) repeat = HUF_repeat_none;`
    //
    // This is the rule this estimate was missing, and it is not the same question as `covers()`:
    // the reference validates against the chunk's *histogram* and first demands that the previous
    // table's header covers the chunk's widest symbol. Measured at L16 on a 4.7 MB input, the
    // chunk of 1 788 literals: the reference refuses the repeat here, we accepted it and priced a
    // description-free 1 037 bytes against the reference's 1 027 + 39.
    let reusable = last_table.filter(|table| table.validate(&counts, max_symbol));

    let description = candidate.description_len();
    let new_size = candidate.estimated_compressed_size(&counts);
    // `if (newCSize + hSize >= srcSize)` -> `set_basic`: a table that does not pay for itself is
    // never written, and the run goes out raw.
    let new_total = description.map_or(usize::MAX, |d| d + new_size);
    if new_total >= lit_size {
        return lit_size;
    }

    let (payload, description) = match reusable {
        Some(previous) => {
            let old_size = previous.estimated_compressed_size(&counts);
            let h_size = description.unwrap_or(0);
            // `oldCSize < srcSize && (oldCSize <= hSize + newCSize || hSize + 12 >= srcSize)`
            if old_size < lit_size && (old_size <= h_size + new_size || h_size + 12 >= lit_size) {
                (old_size, 0)
            } else {
                (new_size, h_size)
            }
        }
        None => (new_size, description.unwrap_or(0)),
    };

    description + payload + if lit_size < 256 { 0 } else { 6 } + header
}

#[allow(dead_code)]
fn estimate_stream(
    mode: &FseTableMode<'_>,
    norm_log: u8,
    counts: &[u32; 256],
    codes: &[SeqCode],
    extra: impl Fn(&SeqCode) -> u32,
) -> usize {
    let max = counts.iter().rposition(|&c| c > 0).unwrap_or(0);
    let bits = match mode {
        FseTableMode::Rle(_) => 0,
        // `ZSTD_crossEntropyCost` against the RFC 8878 distribution this mode carries.
        FseTableMode::Predefined(table) => cross_entropy_cost(table, norm_log, counts, max),
        FseTableMode::RepeateLast(table) => {
            // `ZSTD_fseBitCost` returns an error when the table cannot encode a symbol at all; the
            // reference then falls back to ten bits per sequence.
            fse_bit_cost(table, counts, max).unwrap_or(codes.len() * 10)
        }
        FseTableMode::Encoded(table) => {
            fse_bit_cost(table, counts, max).unwrap_or(codes.len() * 10)
        }
    };
    let extra_bits: u32 = codes.iter().map(&extra).sum();
    (bits + extra_bits as usize) >> 3
}

/// `ZSTD_estimateBlockSize_sequences` (`zstd_compress.c:4518`).
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
fn estimate_sequences(
    counts: &Histograms,
    codes: &[SeqCode],
    fse_tables: &crate::encoding::frame_compressor::FseTables,
    strategy: crate::encoding::parameters::Strategy,
) -> usize {
    if codes.is_empty() {
        return 1; // a single zero byte: "no sequences"
    }
    let nb_seq = codes.len();
    let header = 1 + 1 + usize::from(nb_seq >= 128) + usize::from(nb_seq >= LONG_NB_SEQ);

    let (compare_costs, dynamic_mult) = cost_comparison(strategy);
    let (first, last) = (&codes[0], codes.last().expect("checked non-empty"));
    let of_default = codes
        .iter()
        .all(|c| c.of as usize <= 28)
        .then_some(&*fse_tables.of_default);

    let ll_mode = choose_table(
        fse_tables.ll_previous.as_ref(),
        fse_tables.ll_repeat,
        Some(&*fse_tables.ll_default),
        LL_DEFAULT_LOG,
        &Stream {
            codes,
            counts: &counts.ll,
            most_frequent: counts.ll_max,
            first: first.ll,
            last: last.ll,
        },
        9,
        compare_costs,
        dynamic_mult,
        &mut None,
    );
    let ml_mode = choose_table(
        fse_tables.ml_previous.as_ref(),
        fse_tables.ml_repeat,
        Some(&*fse_tables.ml_default),
        ML_DEFAULT_LOG,
        &Stream {
            codes,
            counts: &counts.ml,
            most_frequent: counts.ml_max,
            first: first.ml,
            last: last.ml,
        },
        9,
        compare_costs,
        dynamic_mult,
        &mut None,
    );
    let of_mode = choose_table(
        fse_tables.of_previous.as_ref(),
        fse_tables.of_repeat,
        of_default,
        OF_DEFAULT_LOG,
        &Stream {
            codes,
            counts: &counts.of,
            most_frequent: counts.of_max,
            first: first.of,
            last: last.of,
        },
        8,
        compare_costs,
        dynamic_mult,
        &mut None,
    );

    let mut total = header;
    total += estimate_stream(&of_mode, OF_DEFAULT_LOG, &counts.of, codes, |c| {
        c.of_bits as u32
    });
    total += estimate_stream(&ll_mode, LL_DEFAULT_LOG, &counts.ll, codes, |c| {
        c.ll_bits as u32
    });
    total += estimate_stream(&ml_mode, ML_DEFAULT_LOG, &counts.ml, codes, |c| {
        c.ml_bits as u32
    });
    // The table descriptions of the streams that write one.
    for mode in [&of_mode, &ll_mode, &ml_mode] {
        if let FseTableMode::Encoded(table) = mode {
            total += table_description_bytes(table);
        }
    }
    total
}

/// `FSE_writeNCount`'s output length in bytes: what a written table description costs.
///
/// The reference carries this number in `fseMetadata->fseTablesSize`; it is not derivable from the
/// distribution alone, so it has to be measured the way the writer will.
#[allow(dead_code)]
fn table_description_bytes(table: &FSETable) -> usize {
    let mut probs = [0i32; 256];
    for (symbol, slot) in probs.iter_mut().enumerate() {
        *slot = table.probability(symbol);
    }
    description_bits(&probs, table.acc_log()).div_ceil(8)
}

/// The table choice's two switch values, which depend only on the strategy.
#[allow(dead_code)]
fn cost_comparison(strategy: crate::encoding::parameters::Strategy) -> (bool, usize) {
    use crate::encoding::parameters::Strategy;
    match strategy {
        Strategy::Fast => (false, 9),
        Strategy::DFast => (false, 8),
        Strategy::Greedy => (false, 7),
        Strategy::Lazy { .. } => (true, 9),
        Strategy::BtLazy2 | Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2 => (true, 9),
        Strategy::None => (false, 9),
    }
}

/// `ZSTD_estimateBlockSize`: the three-byte block header is part of the estimate.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
fn estimate_block_size(
    literals: &[u8],
    codes: &[SeqCode],
    fse_tables: &crate::encoding::frame_compressor::FseTables,
    last_huff_table: Option<&huff0_encoder::HuffmanTable>,
    strategy: crate::encoding::parameters::Strategy,
    compressed_literals: bool,
) -> usize {
    let counts = Histograms::of(codes);
    let seq_size = estimate_sequences(&counts, codes, fse_tables, strategy);
    let lit_size_est = estimate_literals(literals, last_huff_table, strategy, compressed_literals);
    #[cfg(feature = "instrumentation")]
    if std::env::var_os("CMP").is_some() && matches!(codes.len(), 1909 | 954 | 477 | 478 | 955) {
        std::eprintln!(
            "CMPO nbSeq={} lit={} litSize={} seqSize={}",
            codes.len(),
            lit_size_est,
            literals.len(),
            seq_size
        );
    }
    seq_size + lit_size_est + 3
}

/// Cut points that aim each partition's compressed size at `target` bytes.
///
/// One estimate for the whole block gives the block's compression ratio; the uncompressed bytes
/// that should land near `target` are then `target / ratio`, and every sequence boundary past
/// that budget starts a new partition. This is the same "best effort" contract
/// `ZSTD_compressSubBlock_multi` states, with a simpler budget: the reference prices each
/// sub-block from the sequence histograms, while this uses the block's own estimate.
#[allow(clippy::too_many_arguments)]
fn derive_target_splits(
    block_src_len: usize,
    literals: &[u8],
    codes: &[SeqCode],
    fse_tables: &crate::encoding::frame_compressor::FseTables,
    last_huff_table: Option<&huff0_encoder::HuffmanTable>,
    strategy: crate::encoding::parameters::Strategy,
    src_offsets: &[usize],
    compressed_literals: bool,
    target: u32,
) -> alloc::vec::Vec<u32> {
    let mut splits = alloc::vec::Vec::new();
    if codes.len() < 2 || block_src_len == 0 {
        return splits;
    }
    let target = target as usize;
    let total = estimate_block_size(
        literals,
        codes,
        fse_tables,
        last_huff_table,
        strategy,
        compressed_literals,
    );
    // The block already fits, or does not compress at all: the reference emits it as one block
    // (`ZSTD_compressSuperBlock` returns 0, and its caller writes the source raw).
    if total <= target || total >= block_src_len {
        return splits;
    }
    let budget = (target.saturating_mul(block_src_len) / total).max(1);
    let mut partition_start = 0usize;
    for (index, &position) in src_offsets.iter().enumerate().take(codes.len()).skip(1) {
        if position - partition_start >= budget {
            splits.push(index as u32);
            partition_start = position;
        }
    }
    splits
}

/// `ZSTD_deriveBlockSplitsHelper` (`zstd_compress.c:4172`): price the two halves against the whole
/// and recurse while the halves are cheaper.
///
/// The order matters and is the reference's: left half first, then the cut point, then the right
/// half. That is what makes `partitions` ascending.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
fn derive_splits_helper(
    splits: &mut alloc::vec::Vec<u32>,
    start: usize,
    end: usize,
    seq_lit_offsets: &[usize],
    literals: &[u8],
    codes: &[SeqCode],
    fse_tables: &crate::encoding::frame_compressor::FseTables,
    last_huff_table: Option<&huff0_encoder::HuffmanTable>,
    strategy: crate::encoding::parameters::Strategy,
    compressed_literals: bool,
) {
    if end - start < MIN_SEQUENCES_BLOCK_SPLITTING || splits.len() >= MAX_NB_BLOCK_SPLITS {
        return;
    }
    let mid = (start + end) / 2;
    let e0 = estimate_chunk(
        start,
        end,
        seq_lit_offsets,
        literals,
        codes,
        fse_tables,
        last_huff_table,
        strategy,
        compressed_literals,
    );
    let e1 = estimate_chunk(
        start,
        mid,
        seq_lit_offsets,
        literals,
        codes,
        fse_tables,
        last_huff_table,
        strategy,
        compressed_literals,
    );
    let e2 = estimate_chunk(
        mid,
        end,
        seq_lit_offsets,
        literals,
        codes,
        fse_tables,
        last_huff_table,
        strategy,
        compressed_literals,
    );
    #[cfg(feature = "instrumentation")]
    if std::env::var_os("SPLIT2").is_some() {
        std::eprintln!("EST {} {} {} {} {}", start, end, e0, e1, e2);
    }
    if e1 + e2 < e0 {
        derive_splits_helper(
            splits,
            start,
            mid,
            seq_lit_offsets,
            literals,
            codes,
            fse_tables,
            last_huff_table,
            strategy,
            compressed_literals,
        );
        if splits.len() >= MAX_NB_BLOCK_SPLITS {
            return;
        }
        splits.push(mid as u32);
        derive_splits_helper(
            splits,
            mid,
            end,
            seq_lit_offsets,
            literals,
            codes,
            fse_tables,
            last_huff_table,
            strategy,
            compressed_literals,
        );
    }
}

/// `ZSTD_deriveSeqStoreChunk` reduced to what the estimate needs: the literals and the codes of
/// `[start, end)`.
///
/// The literals of a chunk are contiguous in the block's literal buffer, and a chunk that reaches
/// the end of the block also carries the trailing literals that no sequence accounts for.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
fn estimate_chunk(
    start: usize,
    end: usize,
    seq_lit_offsets: &[usize],
    literals: &[u8],
    codes: &[SeqCode],
    fse_tables: &crate::encoding::frame_compressor::FseTables,
    last_huff_table: Option<&huff0_encoder::HuffmanTable>,
    strategy: crate::encoding::parameters::Strategy,
    compressed_literals: bool,
) -> usize {
    let lit_start = seq_lit_offsets[start];
    let lit_end = if end == codes.len() {
        literals.len()
    } else {
        seq_lit_offsets[end]
    };
    estimate_block_size(
        &literals[lit_start..lit_end],
        &codes[start..end],
        fse_tables,
        last_huff_table,
        strategy,
        compressed_literals,
    )
}

/// `ZSTD_deriveBlockSplits` (`zstd_compress.c:4210`): the cut points, ascending, and the block end
/// appended by the caller.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub(crate) fn derive_block_splits(
    literals: &[u8],
    codes: &[SeqCode],
    fse_tables: &crate::encoding::frame_compressor::FseTables,
    last_huff_table: Option<&huff0_encoder::HuffmanTable>,
    strategy: crate::encoding::parameters::Strategy,
    seq_lit_offsets: &[usize],
    compressed_literals: bool,
) -> alloc::vec::Vec<u32> {
    let mut splits = alloc::vec::Vec::new();
    if codes.len() <= 4 {
        return splits;
    }
    derive_splits_helper(
        &mut splits,
        0,
        codes.len(),
        seq_lit_offsets,
        literals,
        codes,
        fse_tables,
        last_huff_table,
        strategy,
        compressed_literals,
    );
    splits
}

#[cfg(test)]
mod literal_estimate_depth {
    use super::estimate_literals;
    use crate::encoding::parameters::Strategy;
    use crate::huff0::huff0_encoder::HuffmanTable;
    use alloc::vec::Vec;

    /// The 2 065-literal chunk of the 8 MiB fixture's 89th block, where the depth probe and the
    /// cheap estimate disagree - the only witness this crate has of the two paths pricing
    /// differently at the same size.
    const CHUNK: &[u8] = include_bytes!("../../../tests/fixtures/literal-chunk-depth-2065.bin");

    fn price_of(table: &HuffmanTable, literals: &[u8]) -> usize {
        let mut counts = [0u32; 256];
        for &byte in literals {
            counts[byte as usize] += 1;
        }
        let header = 3 + usize::from(literals.len() >= 1024) + usize::from(literals.len() >= 16384);
        let payload = table.estimated_compressed_size(&counts);
        let description = table.description_len().unwrap_or(usize::MAX);
        description + payload + if literals.len() < 256 { 0 } else { 6 } + header
    }

    /// `ZSTD_buildBlockEntropyStats` passes `HUF_flags_optimalDepth` from `btultra` up
    /// (`zstd_compress.c:3775`, `huf.h:117`), so the estimator probes the depth there exactly as
    /// the encoder does. The cheap path is not a substitute: on this chunk it prices 1 401 where
    /// the probe prices 1 400.
    ///
    /// Why one byte matters: the estimate feeds
    /// `estimatedFirstHalfSize + estimatedSecondHalfSize < estimatedOriginalSize`, and on this
    /// block the halves came to 30 854 either way while the whole came to 30 855 with the cheap
    /// table and 30 854 with the probe. One byte decided a split, the reference kept the block
    /// whole, and the frame came out 17 bytes larger at level 19 on the 8 MiB fixture.
    #[test]
    fn the_estimate_uses_the_depth_the_encoder_would() {
        let literals: Vec<u8> = CHUNK.to_vec();
        let optimal = HuffmanTable::build_from_data_optimal(&literals);
        let cheap = HuffmanTable::build_from_data(&literals);

        // The premise: on this chunk the two tables differ, and the cheap one is the larger.
        assert_eq!(
            cheap.description_len(),
            Some(69),
            "description of the cheap table"
        );
        assert_eq!(
            optimal.description_len(),
            Some(62),
            "description of the search table"
        );
        assert_eq!(price_of(&cheap, &literals), 1401, "cheap estimate");
        assert_eq!(price_of(&optimal, &literals), 1400, "search estimate");

        assert_eq!(
            estimate_literals(&literals, None, Strategy::BtUltra2, true),
            1400,
            "from btultra on, the estimate must use a depth-search table"
        );
        assert_eq!(
            estimate_literals(&literals, None, Strategy::Lazy { depth: 2 }, true),
            1401,
            "below btultra there is no search, and the estimate stays on the cheap table"
        );
    }
}

#[cfg(test)]
mod table_choice {
    use super::{choose_table, FseTableMode, SeqCode};
    use crate::fse::fse_encoder::build_table_from_data;
    use alloc::vec::Vec;

    /// `choose_table` works on whole sequences; the tests only care about one of the
    /// three symbols, so the rest are left at zero and that symbol is selected.
    fn codes(values: &[u8]) -> alloc::vec::Vec<SeqCode> {
        values
            .iter()
            .map(|&value| SeqCode {
                ll: value,
                ll_add: 0,
                ll_bits: 0,
                ml: 0,
                ml_add: 0,
                ml_bits: 0,
                of: 0,
                of_add: 0,
                of_bits: 0,
            })
            .collect()
    }

    /// The real path counts the three histograms in one pass and hands them over; the
    /// tests exercise one stream, so they count just that one.
    fn choose_ll<'a>(
        previous: Option<&'a crate::fse::fse_encoder::FSETable>,
        default: Option<&'a crate::fse::fse_encoder::FSETable>,
        default_log: u8,
        codes: &[SeqCode],
        max_log: u8,
        compare_costs: bool,
        dynamic_mult: usize,
    ) -> FseTableMode<'a> {
        let mut counts = [0u32; 256];
        let mut most_frequent = 0;
        for code in codes {
            counts[code.ll as usize] += 1;
            most_frequent = most_frequent.max(counts[code.ll as usize]);
        }
        let first = codes.first().map(|code| code.ll).unwrap_or(0);
        let last = codes.last().map(|code| code.ll).unwrap_or(0);
        choose_table(
            previous,
            // These tests model a table from an earlier block of the same frame, which is
            // `FSE_repeat_check`: still a candidate, still priced.
            crate::encoding::frame_compressor::FseRepeat::Check,
            default,
            default_log,
            &super::Stream {
                codes,
                counts: &counts,
                most_frequent,
                first,
                last,
            },
            max_log,
            compare_costs,
            dynamic_mult,
            &mut None,
        )
    }

    /// A stream of one repeated symbol needs no table at all.
    #[test]
    fn one_symbol_chooses_rle() {
        let codes = codes(&[7u8; 500]);
        match choose_ll(None, None, 6, &codes, 9, true, 9) {
            FseTableMode::Rle(symbol) => assert_eq!(symbol, 7),
            _ => panic!("expected an RLE table for a single-symbol stream"),
        }
    }

    /// A block with a handful of sequences cannot pay for a description, so the
    /// default distribution is used - the reference's rule for the fast strategy.
    #[test]
    fn few_sequences_choose_the_default_table() {
        let default = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 6, false);
        let codes = codes(&[1u8, 2, 3, 1, 2, 3, 1, 2]);
        assert!(matches!(
            choose_ll(None, Some(&default), 6, &codes, 9, false, 9),
            FseTableMode::Predefined(_)
        ));
    }

    /// A block big enough to amortise a description builds its own table.
    #[test]
    fn many_sequences_build_a_table() {
        let default = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 6, false);
        let codes = codes(&(0..300).map(|i| (i % 5) as u8).collect::<Vec<u8>>());
        assert!(matches!(
            choose_ll(None, Some(&default), 6, &codes, 9, false, 9),
            FseTableMode::Encoded(_)
        ));
    }

    /// A table that already knows every symbol of the block is repeated instead of
    /// written again, which is what makes multi-block frames cheaper.
    #[test]
    fn known_symbols_repeat_the_previous_table() {
        let previous = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 9, false);
        let default = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 6, false);
        let codes = codes(&[1u8, 2, 3, 1, 2, 3]);
        assert!(matches!(
            choose_ll(Some(&previous), Some(&default), 6, &codes, 9, true, 9),
            FseTableMode::RepeateLast(_)
        ));
    }

    /// `ZSTD_lazy` and below never repeat a table in a plain frame, and this is the
    /// branch that says so: the reference only offers `set_repeat` there when
    /// `repeatMode` is `FSE_repeat_valid`, and in 1.4.8 only a dictionary can set that
    /// (`ZSTD_dictNCountRepeat`). A block whose symbols the previous table could encode
    /// perfectly still builds a new one, which is what level 3 does on `log.txt`.
    #[test]
    fn a_repeatable_stream_builds_a_table_when_repeat_is_closed() {
        let previous = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 9, false);
        let default = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 6, false);
        // Long enough that the `dynamicFse_nbSeq_min` heuristic cannot send the block to the
        // default table: 300 sequences against a floor of 72 at `defaultNormLog` 6 and
        // multiplier 9.
        let codes = codes(&(0..300).map(|i| [1u8, 2, 3][i % 3]).collect::<Vec<u8>>());
        assert!(
            matches!(
                choose_ll(Some(&previous), Some(&default), 6, &codes, 9, true, 9),
                FseTableMode::RepeateLast(_)
            ),
            "with an open repeat the table must repeat"
        );
        assert!(
            matches!(
                choose_ll(Some(&previous), Some(&default), 6, &codes, 9, false, 9),
                FseTableMode::Encoded(_)
            ),
            "with a closed repeat the table must be rebuilt"
        );
    }

    /// Repeating a table that never saw a symbol in this block would look up an
    /// empty state list, so a fresh table is built instead.
    #[test]
    fn unseen_symbol_builds_a_new_table() {
        let previous = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 9, false);
        let default = build_table_from_data([1u8, 1, 2, 3].iter().copied(), 6, false);
        let codes = codes(&(0..300).map(|i| [1u8, 2, 9][i % 3]).collect::<Vec<u8>>());
        assert!(matches!(
            choose_ll(Some(&previous), Some(&default), 6, &codes, 9, false, 9),
            FseTableMode::Encoded(_)
        ));
    }

    /// The encoded option's cost is now measured from the distribution instead of from a built
    /// table, so that a table is built only for the option that wins. The two numbers must be the
    /// same bits: this pins the estimate against the real description written by
    /// `FSETable::write_table`, across the shapes the corpus produces - one dominant symbol, a
    /// flat distribution, and zeros in between.
    ///
    /// Without this the estimate could drift from the writer and `choose_table` would start
    /// preferring a table that costs more than it thought, which shows up as a frame a few bytes
    /// larger and nothing failing.
    #[test]
    fn the_cost_of_an_encoded_table_is_what_the_writer_writes() {
        let shapes: [&[u8]; 4] = [
            &[1u8; 64],
            &(0..64u8).map(|i| i % 2).collect::<Vec<u8>>(),
            &(0..64u8).map(|i| i % 7).collect::<Vec<u8>>(),
            &[
                0u8, 0, 0, 0, 1, 1, 1, 2, 2, 3, 4, 5, 6, 7, 8, 9, 9, 9, 9, 9, 10, 11, 12, 12,
            ],
        ];
        for shape in shapes {
            for max_log in [5u8, 6, 9] {
                for counts in [
                    shape.to_vec(),
                    shape.iter().cycle().take(600).copied().collect(),
                ] {
                    let mut histogram = [0u32; 256];
                    for symbol in &counts {
                        histogram[*symbol as usize] += 1;
                    }
                    let mut probs = [0i32; 256];
                    let (len, acc_log) =
                        super::normalize_histogram(&histogram, max_log, false, None, &mut probs);
                    let probs = &probs[..len];
                    let table = super::build_table_from_probabilities(probs, acc_log);
                    assert_eq!(
                        super::description_bits(probs, acc_log),
                        super::ncount_bits(&table),
                        "estimate and writer disagree for {counts:?} at max_log {max_log}"
                    );
                }
            }
        }
    }
}

/// The sequences section fed directly, with no matcher involved.
///
/// Ported from the reference's `tests/seqgen.c`. That file exists because every other test of the
/// encoder goes through "data -> matcher -> sequences -> FSE", where a wrong sequence and a wrong
/// encoding of a right sequence look the same: the frame differs, and nothing says which half is
/// at fault. This module removes the matcher from the picture entirely - `write_payload` takes the
/// codes rather than deriving them - so a failure here is a failure of the section encoder.
///
/// The oracle is an independent byte-by-byte expansion of the sequences written in the test, not
/// our decoder's own output compared with itself. A shared mistake in "offset is a distance" vs
/// "offset is a code" would cancel out in a self-comparison; here the expansion is written from the
/// format's definition, so it cannot.
#[cfg(test)]
mod section_direct {
    use super::{seq_codes_into, write_payload};
    use crate::blocks::sequence_section::Sequence;
    use crate::decoding::block_decoder;
    use crate::decoding::scratch::DecoderScratch;
    use crate::encoding::frame_compressor::{CompressState, FseTables};
    use crate::encoding::match_generator::{MatchGeneratorDriver, SLICE_SIZE};
    use crate::encoding::parameters::CompressionParameters;
    use crate::encoding::CompressionLevel;
    use alloc::vec::Vec;

    /// A window one 128 KiB block wide: the largest offset the format can express in one block, and
    /// the value the block decoder is told about below.
    const WINDOW: usize = SLICE_SIZE;

    /// A block may not decode to more than 128 KiB; the decoder in `decode_buffer` enforces it.
    const BLOCK_MAX: usize = 1 << 17;

    /// `MAX_MATCH_LEN` from the matcher: the longest match the format carries in one sequence code.
    /// A longer run has to be split, which the section encoder never sees because the matcher does
    /// the splitting - so this is the largest value the section itself must handle.
    const MAX_MATCH_LEN: u32 = 131_074;

    fn state(level: CompressionLevel) -> CompressState<MatchGeneratorDriver> {
        let parameters = CompressionParameters::for_size(level, Some(WINDOW as u64));
        CompressState {
            matcher: MatchGeneratorDriver::new(SLICE_SIZE, parameters.window_blocks),
            parameters,
            last_huff_table: None,
            huf_repeat: crate::encoding::frame_compressor::HufRepeat::None,
            huff_cache: None,
            fse_cache: [None, None, None],
            fse_tables: FseTables::new(),
            rep_offsets: crate::encoding::offset_history::INITIAL_REP_OFFSETS,
            rep_start: crate::encoding::offset_history::INITIAL_REP_OFFSETS,
            literals: Vec::new(),
            sequences: Vec::new(),
            codes: Vec::new(),
            src_size: None,
            compressed_literals: true,
            history: None,
            dictionary_id: None,
            dictionary_table_hash_log: None,
            dictionary_table_chain_log: None,
            dictionary_parameters: None,
            blocks_written: 0,
            target_c_block_size: 0,
            ldm_hash_log: 0,
            ldm_min_match: 0,
            ldm_bucket_size_log: 0,
            ldm_hash_rate_log: 0,
        }
    }

    /// Encode the block payload, wrap it in a one-block frame body and decode it back.
    ///
    /// The block header is the caller's job in the encoder, and it is the decoder's entry point, so
    /// building it here is what makes this a real block rather than an exercise in private
    /// functions: three bytes, `last | compressed | size`, little-endian.
    fn encode_and_decode(payload: &[u8]) -> Vec<u8> {
        let mut block = Vec::with_capacity(payload.len() + 3);
        let header = ((payload.len() as u32) << 3) | (2 << 1) | 1;
        block.extend_from_slice(&header.to_le_bytes()[..3]);
        block.extend_from_slice(payload);

        let mut decoder = block_decoder::new();
        let mut scratch = DecoderScratch::new(WINDOW);
        let mut source = block.as_slice();
        let (header, read) = decoder
            .read_block_header(&mut source)
            .expect("the block header must be read");
        assert_eq!(3, read, "the block header is exactly three bytes");
        decoder
            .decode_block_content(&header, &mut scratch, &mut source)
            .expect("the block must decode");
        assert!(source.is_empty(), "the whole block must be read");
        scratch.buffer.drain()
    }

    fn encode(
        state: &mut CompressState<MatchGeneratorDriver>,
        literals: &[u8],
        sequences: &[Sequence],
    ) -> Vec<u8> {
        let mut codes = Vec::new();
        seq_codes_into(sequences, &mut codes);
        let mut output = Vec::new();
        write_payload(state, literals, &codes, &mut output);
        output
    }

    /// A small deterministic source of bytes. xorshift64* - the same family `seqgen.c` reaches for
    /// through `XXH64`, chosen here only so that a seed reproduces a block exactly.
    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Self {
            // Zero is a fixed point of xorshift: a seed of 0 would produce an endless run of zeros.
            Self(seed | 1)
        }

        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        /// A value in `0..bound`, and zero when the bound is zero.
        fn up_to(&mut self, bound: u64) -> u64 {
            if bound == 0 {
                0
            } else {
                self.next() % bound
            }
        }
    }

    struct Block {
        literals: Vec<u8>,
        sequences: Vec<Sequence>,
        /// What executing the sequences has to produce, expanded here byte by byte.
        expected: Vec<u8>,
    }

    /// Build `count` sequences with the given bounds, and expand them the way a decoder would.
    ///
    /// The expansion is the point: `expected` is computed from the format's definition - copy the
    /// literals, then copy `ml` bytes from `distance` back, one at a time, so a match longer than its
    /// own distance repeats what it is in the middle of writing - rather than by calling our decoder.
    fn generate(seed: u64, count: usize, max_ll: u32, max_ml: u32) -> Block {
        let mut rng = Rng::new(seed);
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut expected: Vec<u8> = Vec::new();

        for _ in 0..count {
            // A block may not decode to more than 128 KiB, and the decoder enforces it. Stopping
            // here rather than letting the generator overshoot keeps the failing test about the
            // section encoder instead of about the block limit.
            if expected.len() >= BLOCK_MAX {
                break;
            }
            let ll = rng.up_to(max_ll as u64 + 1) as u32;
            let ll = ll.min((BLOCK_MAX - expected.len()) as u32);
            // The first sequence has no history, so a match in it would point at nothing. Give it a
            // literal - and give it to the *sequence*, not just to the literals section: a literal
            // pushed without `ll` naming it is a byte the decoder never consumes, and the first
            // offset then finds an empty buffer. That mistake is what the first run of this test
            // caught, as `NotEnoughBytesInDictionary { got: 0, need: 1 }`.
            let ll = if expected.is_empty() && ll == 0 {
                1
            } else {
                ll
            };
            for _ in 0..ll {
                let byte = rng.next() as u8;
                literals.push(byte);
                expected.push(byte);
            }

            // Offset codes 1..=3 are the repeat offsets, so a distance is written as
            // `distance + 3`. The distance is capped by what the block has produced so far: a
            // decoder may reach past the block into the window, but this block has no earlier data
            // and no dictionary, so anything further is a match against nothing.
            let distance = 1 + rng.up_to(expected.len() as u64);
            let ml = (3 + rng.up_to((max_ml - 2) as u64) as u32)
                .min((BLOCK_MAX - expected.len()) as u32);
            let of = distance as u32 + 3;

            for _ in 0..ml {
                let byte = expected[expected.len() - distance as usize];
                expected.push(byte);
            }

            sequences.push(Sequence { ll, ml, of });
        }

        Block {
            literals,
            sequences,
            expected,
        }
    }

    fn check(seed: u64, count: usize, max_ll: u32, max_ml: u32, level: CompressionLevel) {
        for level in [level] {
            let block = generate(seed, count, max_ll, max_ml);
            let mut state = state(level);
            let payload = encode(&mut state, &block.literals, &block.sequences);
            let decoded = encode_and_decode(&payload);
            assert_eq!(
                block.expected.len(),
                decoded.len(),
                "seed {seed}, {count} sequences: decompressed {} bytes instead of {}",
                decoded.len(),
                block.expected.len()
            );
            assert_eq!(
                block.expected, decoded,
                "seed {seed}, {count} sequences: content diverged"
            );
        }
    }

    /// Sequences go in and the same bytes come out, across several shapes of histogram.
    ///
    /// The four shapes are what makes this more than one round trip: a flat histogram (every
    /// offset code equally likely, so every table is a description rather than a repeat), a skewed
    /// one (one code dominant, which is where the normaliser's remainder distribution shows), few
    /// sequences (below the point where a description pays for itself, so the tables come from the
    /// RFC's predefined rows) and many (where they do).
    #[test]
    fn sequences_fed_directly_decode_to_their_expansion() {
        let level = CompressionLevel::numeric(5);
        // Few sequences: the block is small enough that the section takes the predefined tables.
        check(1, 3, 4, 8, level);
        check(2, 8, 2, 6, level);
        // Many, with a wide range of lengths and offsets.
        check(3, 400, 20, 40, level);
        check(4, 900, 5, 300, level);
        // Zero literals throughout: every sequence is a match on its own history.
        check(5, 200, 0, 40, level);
    }

    /// Edge shapes the format can express and a matcher rarely produces: the longest match a block
    /// can hold, the furthest offset its own history allows, zero literals after the first, and a
    /// section holding a single sequence.
    ///
    /// The first two are worth stating precisely, because the obvious versions of both are outside
    /// the format rather than at its edge.
    ///
    /// `MAX_MATCH_LEN` is 131 074, but a block may not decode to more than 128 KiB, so the longest
    /// match a block can carry is 131 071 bytes after one literal. The matcher splits anything
    /// longer, which is why the section encoder never sees it - and why an earlier version of this
    /// test, asserting 131 074, failed with `TooManyBytesGenerated`.
    ///
    /// Likewise an offset of a full window cannot occur inside one block: reaching 131 072 bytes
    /// back requires 131 072 bytes already decoded, and then no room is left in the block for the
    /// match itself.
    #[test]
    fn the_shapes_at_the_edges_of_the_format_stay_inside_it() {
        const BLOCK_MAX: usize = 1 << 17;

        let level = CompressionLevel::numeric(5);
        let mut state = state(level);

        // (literals, sequences, expected) - the expected bytes are expanded by hand for each case so
        // that the oracle does not depend on the same helper the general test uses.
        let cases: [(Vec<u8>, Vec<Sequence>, Vec<u8>); 4] = [
            // The longest match a block can hold: one literal, then fill the block with copies.
            // The matcher splits at `MAX_MATCH_LEN`, so the value here has to stay below it - and
            // the block limit has to be what stops it, not the code's reach.
            {
                assert!((BLOCK_MAX - 1) < MAX_MATCH_LEN as usize);
                let literals = alloc::vec![0x7Au8];
                let expected = alloc::vec![0x7Au8; BLOCK_MAX];
                let sequences = alloc::vec![Sequence {
                    ll: 1,
                    ml: (BLOCK_MAX - 1) as u32,
                    of: 4,
                }];
                (literals, sequences, expected)
            },
            // The furthest offset this block's history allows: build 4 096 distinct bytes, then
            // reach back over all of them at once. The distance is written as `4096 + 3`.
            {
                let mut literals = Vec::new();
                let mut expected = Vec::new();
                for i in 0..4096u32 {
                    let byte = (i * 7 + 11) as u8;
                    literals.push(byte);
                    expected.push(byte);
                }
                let sequences = alloc::vec![Sequence {
                    ll: 4096,
                    ml: 64,
                    of: 4096 + 3,
                }];
                for i in 0..64 {
                    let byte = expected[i];
                    expected.push(byte);
                }
                (literals, sequences, expected)
            },
            // Zero literals after the first: every further sequence repeats the byte before it.
            {
                let literals = alloc::vec![0x41u8];
                let sequences = alloc::vec![
                    Sequence {
                        ll: 1,
                        ml: 100,
                        of: 4
                    },
                    Sequence {
                        ll: 0,
                        ml: 100,
                        of: 4
                    },
                    Sequence {
                        ll: 0,
                        ml: 100,
                        of: 4
                    },
                ];
                let expected = alloc::vec![0x41u8; 301];
                (literals, sequences, expected)
            },
            // A single sequence: the smallest section that still has anything in it. The offset is
            // written as `4 + 3`: a code of 4 would mean a distance of one, and this case asserted
            // exactly that wrong expansion - `[1,2,3,4,4,4,4,4]` - before the code was spelled out.
            {
                let literals = alloc::vec![1u8, 2, 3, 4];
                let sequences = alloc::vec![Sequence {
                    ll: 4,
                    ml: 4,
                    of: 7
                }];
                let expected = alloc::vec![1u8, 2, 3, 4, 1, 2, 3, 4];
                (literals, sequences, expected)
            },
        ];

        for (index, (literals, sequences, expected)) in cases.iter().enumerate() {
            let payload = encode(&mut state, literals, sequences);
            let decoded = encode_and_decode(&payload);
            assert_eq!(
                *expected,
                decoded,
                "case {index}: content diverged ({} bytes vs {})",
                decoded.len(),
                expected.len()
            );
        }
    }

    /// The same seed has to produce the same block, or a failure cannot be reproduced.
    #[test]
    fn the_generator_repeats_itself_for_a_seed() {
        let first = generate(77, 200, 10, 50);
        let second = generate(77, 200, 10, 50);
        assert_eq!(first.literals, second.literals, "literals must match");
        assert_eq!(
            first.sequences.len(),
            second.sequences.len(),
            "the number of sequences must match"
        );
        for (a, b) in first.sequences.iter().zip(second.sequences.iter()) {
            assert_eq!(
                (a.ll, a.ml, a.of),
                (b.ll, b.ml, b.of),
                "the sequence diverged"
            );
        }
        assert_eq!(
            first.expected, second.expected,
            "the expected bytes must match"
        );

        // And a different seed has to produce something else, or the seed would not be doing
        // anything and every "reproducible" failure above would be meaningless.
        let other = generate(78, 200, 10, 50);
        assert_ne!(
            first.expected, other.expected,
            "a different seed must produce different data"
        );
    }
}

#[cfg(test)]
mod mutation_debt {
    use super::*;
    use crate::encoding::frame_compressor::{FseRepeat, HufRepeat};
    use crate::encoding::parameters::Strategy;
    use crate::fse::fse_encoder::{build_table_from_data, build_table_from_probabilities};
    use crate::huff0::huff0_encoder::HuffmanTable;
    use alloc::vec::Vec;

    fn code(ll: u8, ll_bits: u8, ml: u8, ml_bits: u8, of: u8, of_bits: u8) -> SeqCode {
        SeqCode {
            ll,
            ll_bits,
            ml,
            ml_bits,
            of,
            of_bits,
            ll_add: 0,
            ml_add: 0,
            of_add: 0,
        }
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| if i % 2 == 0 { b'A' } else { b'B' })
            .collect()
    }

    fn skew(n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| {
                if i % 4 != 0 {
                    b'A'
                } else {
                    b'B' + ((i / 4) % 7) as u8
                }
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn run_literals(
        literals: &[u8],
        num_sequences: usize,
        last: Option<&HuffmanTable>,
        repeat: HufRepeat,
        cache: &mut Option<HuffmanFrameCache>,
        strategy: Strategy,
        target_length: u32,
        compressed: bool,
    ) -> (Option<HuffmanTable>, Vec<u8>) {
        let mut out = Vec::new();
        let mut writer = BitWriter::from(&mut out);
        let table = compress_literals(
            literals,
            num_sequences,
            last,
            repeat,
            cache,
            strategy,
            target_length,
            compressed,
            &mut writer,
        );
        writer.flush();
        (table, out)
    }

    #[test]
    fn default_fse_distributions_match_rfc_8878() {
        assert_eq!(
            LL_DEFAULT,
            [
                4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1,
                1, 1, 1, 1, -1, -1, -1, -1
            ]
        );
        assert_eq!(LL_DEFAULT_LOG, 6);
        assert_eq!(
            ML_DEFAULT,
            [
                1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
                1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1
            ]
        );
        assert_eq!(ML_DEFAULT_LOG, 6);
        assert_eq!(
            OF_DEFAULT,
            [
                1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1,
                -1, -1
            ]
        );
        assert_eq!(OF_DEFAULT_LOG, 5);
    }

    #[test]
    fn fse_bit_cost_prices_each_transform_and_rejects_missing_symbols() {
        let t1 = build_table_from_probabilities(&[8, 8, 8, 7, -1], 5);
        let t2 = build_table_from_probabilities(&[1, 2, 4, 25], 5);
        let t3 = build_table_from_data([0u8, 0, 1, 1].iter().copied(), 5, false);
        assert_eq!(
            (0..5).map(|i| t1.probability(i)).collect::<Vec<_>>(),
            alloc::vec![8, 8, 8, 7, -1]
        );
        assert_eq!(
            (0..5).map(|i| t2.probability(i)).collect::<Vec<_>>(),
            alloc::vec![1, 2, 4, 25, 0]
        );
        assert_eq!(
            (0..4).map(|i| t3.probability(i)).collect::<Vec<_>>(),
            alloc::vec![16, 16, 0, 0]
        );

        let mut counts = [0u32; 256];
        counts[0] = 100;
        counts[1] = 50;
        counts[2] = 1;
        assert_eq!(fse_bit_cost(&t1, &counts, 2), Some(302));
        counts[3] = 1;
        assert_eq!(fse_bit_cost(&t1, &counts, 3), Some(304));
        // The same counts beyond `max` are not priced.
        counts[5] = 2;
        assert_eq!(fse_bit_cost(&t1, &counts, 3), Some(304));
        // A symbol the table does not contain makes the cost unusable.
        assert_eq!(fse_bit_cost(&t1, &counts, 5), None);
        // Zero counts in the middle are skipped, not priced.
        counts[5] = 0;
        counts[3] = 0;
        counts[2] = 0;
        counts[0] = 7;
        counts[1] = 3;
        assert_eq!(fse_bit_cost(&t1, &counts, 3), Some(20));
        assert_eq!(fse_bit_cost(&t2, &counts, 1), Some(47));
        assert_eq!(fse_bit_cost(&t3, &counts, 1), Some(10));
    }

    #[test]
    fn entropy_and_cross_entropy_cost_pin_the_reference_formulas() {
        let mut counts = [0u32; 256];
        counts[0] = 7;
        counts[1] = 3;
        assert_eq!(entropy_cost(&counts, 2, 10), 8);
        let t1 = build_table_from_probabilities(&[8, 8, 8, 7, -1], 5);
        let t2 = build_table_from_probabilities(&[1, 2, 4, 25], 5);
        assert_eq!(cross_entropy_cost(&t1, 5, &counts, 2), 20);
        assert_eq!(cross_entropy_cost(&t2, 5, &counts, 2), 47);
        let mut c2 = [0u32; 256];
        c2[0] = 4;
        c2[1] = 3;
        c2[2] = 2;
        c2[3] = 1;
        assert_eq!(entropy_cost(&c2, 3, 10), 18);
        assert_eq!(cross_entropy_cost(&t1, 5, &c2, 3), 20);
        // A one-occurrence symbol in a large total has norm 0 and is priced at norm 1.
        let mut rare = [0u32; 256];
        rare[0] = 999;
        rare[1] = 1;
        assert_eq!(entropy_cost(&rare, 1, 1000), 11);
    }

    #[test]
    fn table_description_and_cost_switches_are_exact() {
        let t1 = build_table_from_probabilities(&[8, 8, 8, 7, -1], 5);
        let t2 = build_table_from_probabilities(&[1, 2, 4, 25], 5);
        let t3 = build_table_from_data([0u8, 0, 1, 1].iter().copied(), 5, false);
        assert_eq!(table_description_bytes(&t1), 3);
        assert_eq!(table_description_bytes(&t2), 3);
        assert_eq!(table_description_bytes(&t3), 2);

        use crate::encoding::parameters::Strategy as S;
        let cases = [
            (S::Fast, (false, 9)),
            (S::DFast, (false, 8)),
            (S::Greedy, (false, 7)),
            (S::Lazy { depth: 0 }, (true, 9)),
            (S::Lazy { depth: 1 }, (true, 9)),
            (S::Lazy { depth: 2 }, (true, 9)),
            (S::BtLazy2, (true, 9)),
            (S::BtOpt, (true, 9)),
            (S::BtUltra, (true, 9)),
            (S::BtUltra2, (true, 9)),
            (S::None, (false, 9)),
        ];
        for (strategy, expected) in cases {
            assert_eq!(cost_comparison(strategy), expected, "{strategy:?}");
        }
    }

    #[test]
    fn min_gain_resolve_repcode_seqnum_and_modes_are_pinned() {
        use crate::encoding::parameters::Strategy as S;
        assert_eq!(min_gain(1024, S::Fast), 18);
        assert_eq!(min_gain(1024, S::Lazy { depth: 2 }), 18);
        assert_eq!(min_gain(1024, S::BtUltra), 10);
        assert_eq!(min_gain(1024, S::BtUltra2), 6);
        assert_eq!(min_gain(1024, S::None), 18);
        assert_eq!(min_gain(0, S::Fast), 2);

        let rep = [10u32, 20, 30];
        assert_eq!(
            [
                resolve_repcode(&rep, 1, false),
                resolve_repcode(&rep, 2, false),
                resolve_repcode(&rep, 3, false),
                resolve_repcode(&rep, 1, true),
                resolve_repcode(&rep, 2, true),
                resolve_repcode(&rep, 3, true),
            ],
            [10, 20, 30, 20, 30, 9]
        );

        let seqnum = |n: usize| {
            let mut writer = BitWriter::new();
            encode_seqnum(n, &mut writer);
            writer.dump()
        };
        assert_eq!(seqnum(1), alloc::vec![0x01]);
        assert_eq!(seqnum(127), alloc::vec![0x7f]);
        assert_eq!(seqnum(128), alloc::vec![0x80, 0x80]);
        assert_eq!(seqnum(0x7FFF), alloc::vec![0xff, 0xff]);
        assert_eq!(seqnum(0x8000), alloc::vec![0xff, 0x01, 0x00]);
        assert_eq!(seqnum(0x7F01), alloc::vec![0xff, 0x01]);
        assert_eq!(seqnum(0x17EFF), alloc::vec![0xff, 0xff, 0xff]);

        let d = build_table_from_data([1u8, 2, 3].iter().copied(), 6, false);
        let ll = FseTableMode::RepeateLast(&d);
        let ml = FseTableMode::Rle(4);
        let of = FseTableMode::Encoded(d.clone());
        assert_eq!(encode_fse_table_modes(&ll, &ml, &of), 0xE4);
        assert_eq!(
            encode_fse_table_modes(
                &FseTableMode::Predefined(&d),
                &FseTableMode::Encoded(d.clone()),
                &FseTableMode::Rle(0),
            ),
            0x18
        );
    }

    #[test]
    fn largest_count_and_literal_append_cover_every_path() {
        assert_eq!(largest_count(b"aaabbc"), 3);
        assert_eq!(largest_count(b""), 0);
        assert_eq!(largest_count(b"\xff\xff\x00"), 2);
        assert_eq!(largest_count(b"abc"), 1);

        // Spare capacity: the one-byte fast path must not truncate longer runs.
        for len in 0..=40 {
            let src: Vec<u8> = (0..len)
                .map(|i| (i as u8).wrapping_mul(7).wrapping_add(3))
                .collect();
            let mut dst = Vec::with_capacity(64);
            dst.extend_from_slice(b"pre");
            extend_match_literals(&mut dst, &src);
            assert_eq!(&dst[..3], b"pre");
            assert_eq!(&dst[3..], &src[..], "length {len}");
        }
    }

    #[test]
    fn estimate_stream_prices_modes_and_falls_back_without_a_symbol() {
        let t1 = build_table_from_probabilities(&[8, 8, 8, 7, -1], 5);
        let t2 = build_table_from_probabilities(&[1, 2, 4, 25], 5);
        let t3 = build_table_from_data([0u8, 0, 1, 1].iter().copied(), 5, false);
        let codes = alloc::vec![
            code(2, 1, 4, 2, 5, 3),
            code(3, 0, 5, 1, 6, 2),
            code(1, 2, 3, 0, 4, 1),
        ];
        let mut counts = [0u32; 256];
        counts[2] = 2;
        counts[3] = 1;
        let extra = |c: &SeqCode| c.ll_bits as u32;
        assert_eq!(
            estimate_stream(&FseTableMode::Rle(2), 5, &counts, &codes, extra),
            0
        );
        assert_eq!(
            estimate_stream(&FseTableMode::Predefined(&t1), 5, &counts, &codes, extra),
            1
        );
        assert_eq!(
            estimate_stream(&FseTableMode::RepeateLast(&t1), 5, &counts, &codes, extra),
            1
        );
        assert_eq!(
            estimate_stream(
                &FseTableMode::Encoded(t2.clone()),
                5,
                &counts,
                &codes,
                extra
            ),
            1
        );
        // The table cannot encode symbols 2 and 3: ten bits per sequence, plus the extras.
        assert_eq!(
            estimate_stream(&FseTableMode::RepeateLast(&t3), 5, &counts, &codes, extra),
            4
        );
        assert_eq!(
            estimate_stream(
                &FseTableMode::Encoded(t3.clone()),
                5,
                &counts,
                &codes,
                extra
            ),
            4
        );
        // A nonzero symbol at index 255 must be inside `max`.
        let mut high = [0u32; 256];
        high[0] = 100;
        high[255] = 100;
        let one = alloc::vec![code(0, 0, 0, 0, 0, 0)];
        assert_eq!(
            estimate_stream(&FseTableMode::Encoded(t2), 5, &high, &one, |_| 0),
            1
        );
    }

    #[test]
    fn estimate_literals_returns_the_reference_size_for_each_branch() {
        let lazy = Strategy::Lazy { depth: 2 };
        assert_eq!(estimate_literals(&pattern(100), None, lazy, false), 100);
        assert_eq!(estimate_literals(&[], None, lazy, true), 0);
        assert_eq!(estimate_literals(&[7u8; 10], None, lazy, true), 1);
        assert_eq!(estimate_literals(&skew(63), None, lazy, true), 63);
        assert_eq!(estimate_literals(&skew(64), None, lazy, true), 26);
        for (len, expected) in [
            (128usize, 24usize),
            (255, 39),
            (256, 46),
            (1023, 141),
            (1024, 143),
            (16383, 2062),
            (16384, 2064),
        ] {
            assert_eq!(
                estimate_literals(&pattern(len), None, lazy, true),
                expected,
                "len {len}"
            );
        }
        let uni: Vec<u8> = (0..128usize).map(|i| (i % 32) as u8).collect();
        assert_eq!(estimate_literals(&uni, None, lazy, true), 128);
        let slight: Vec<u8> = (0..64usize)
            .map(|i| if i < 5 { 0 } else { 1 + ((i - 5) % 12) as u8 })
            .collect();
        assert_eq!(estimate_literals(&slight, None, lazy, true), 40);
        // Boundary of `largest <= (litSize >> 7) + 4` at 128 bytes: 4 is raw, 5 is raw,
        // 6 has to be attempted and compresses below the input size.
        let mk = |top: usize| -> Vec<u8> {
            let mut v = alloc::vec![0u8; top];
            let mut s = 1u8;
            while v.len() < 128 {
                v.push(s);
                s = if s == 25 { 1 } else { s + 1 };
            }
            v
        };
        assert_eq!(estimate_literals(&mk(5), None, lazy, true), 128);
        let six = mk(6);
        let six_est = estimate_literals(&six, None, lazy, true);
        assert!(
            six_est < 128,
            "largest 6 must pass the heuristic, got {}",
            six_est
        );

        let s2000 = skew(2000);
        let prev_same = HuffmanTable::build_from_data(&s2000);
        let uni2000: Vec<u8> = (0..2000usize).map(|i| (i % 256) as u8).collect();
        let prev_bad = HuffmanTable::build_from_data(&uni2000);
        assert_eq!(estimate_literals(&s2000, None, lazy, true), 448);
        assert_eq!(estimate_literals(&s2000, Some(&prev_same), lazy, true), 438);
        assert_eq!(estimate_literals(&s2000, Some(&prev_bad), lazy, true), 448);
        let s300 = skew(300);
        let prev_same300 = HuffmanTable::build_from_data(&s300);
        assert_eq!(estimate_literals(&s300, None, lazy, true), 83);
        assert_eq!(
            estimate_literals(&s300, Some(&prev_same300), lazy, true),
            73
        );
        // A valid table that is worse than the fresh one is rejected by the outer `&&`,
        // not accepted through the second disjunct (`hSize + 12 >= srcSize`).
        let uniform_letters: Vec<u8> = (0..2000usize).map(|i| b'A' + (i % 8) as u8).collect();
        let prev_uniform = HuffmanTable::build_from_data(&uniform_letters);
        let mut s300_counts = [0u32; 256];
        for &b in &s300 {
            s300_counts[b as usize] += 1;
        }
        let s300_max = s300_counts.iter().rposition(|&c| c != 0).unwrap();
        assert!(prev_uniform.validate(&s300_counts, s300_max));
        assert_eq!(
            estimate_literals(&s300, Some(&prev_uniform), lazy, true),
            83
        );
    }

    #[test]
    fn estimate_sequences_and_block_size_match_the_pinned_totals() {
        let tables = crate::encoding::frame_compressor::FseTables::new();
        let lazy = Strategy::Lazy { depth: 2 };
        let one = alloc::vec![code(4, 0, 5, 0, 4, 2); 1];
        let many: Vec<SeqCode> = (0..300usize)
            .map(|i| {
                code(
                    (i % 5) as u8,
                    0,
                    (i % 3) as u8,
                    0,
                    (i % 7) as u8,
                    (i % 2) as u8,
                )
            })
            .collect();
        let b128: Vec<SeqCode> = (0..128usize)
            .map(|i| code((i % 4) as u8, 0, (i % 4) as u8, 0, (i % 6) as u8, 0))
            .collect();
        let b32512: Vec<SeqCode> = (0..0x7F00usize)
            .map(|i| code((i % 3) as u8, 0, (i % 4) as u8, 0, (i % 5) as u8, 0))
            .collect();
        let lit = pattern(200);
        let cases: [(&str, &[SeqCode], usize, usize); 4] = [
            ("one", &one, 2, 38),
            ("many", &many, 292, 328),
            ("b128", &b128, 119, 155),
            ("b32512", &b32512, 24679, 24715),
        ];
        for (name, codes, seq_expected, block_expected) in cases {
            let hist = Histograms::of(codes);
            assert_eq!(
                estimate_sequences(&hist, codes, &tables, lazy),
                seq_expected,
                "{name}"
            );
            assert_eq!(
                estimate_block_size(&lit, codes, &tables, None, lazy, true),
                block_expected,
                "{name}"
            );
        }
        let empty = Histograms::of(&[]);
        assert_eq!(estimate_sequences(&empty, &[], &tables, lazy), 1);

        // Offset codes up to 28 may use the predefined table; 29 disables it.
        let pattern_of: Vec<u8> = {
            let mut v = Vec::new();
            for _ in 0..30 {
                for s in 0..=23usize {
                    let n = if (6..=8).contains(&s) { 2 } else { 1 };
                    for _ in 0..n {
                        v.push(s as u8);
                    }
                }
                for s in 24..=28usize {
                    v.push(s as u8);
                }
            }
            v
        };
        let cs2: Vec<SeqCode> = pattern_of.iter().map(|&s| code(1, 0, 1, 0, s, 0)).collect();
        let h2 = Histograms::of(&cs2);
        assert_eq!(estimate_sequences(&h2, &cs2, &tables, lazy), 580);
        let mut cs3 = cs2.clone();
        for c in &mut cs3 {
            if c.of == 28 {
                c.of = 29;
            }
        }
        let h3 = Histograms::of(&cs3);
        assert_eq!(estimate_sequences(&h3, &cs3, &tables, lazy), 601);
    }

    #[test]
    fn estimate_chunk_and_target_splits_have_exact_boundaries() {
        let tables = crate::encoding::frame_compressor::FseTables::new();
        let lazy = Strategy::Lazy { depth: 2 };
        let cs = alloc::vec![code(2, 0, 3, 0, 4, 0); 5];
        let lits = skew(30);
        assert_eq!(
            estimate_chunk(
                0,
                cs.len(),
                &[0, 2, 4, 6, 8, 10],
                &lits,
                &cs,
                &tables,
                None,
                lazy,
                true,
            ),
            35
        );
        assert_eq!(
            estimate_chunk(
                0,
                4,
                &[0, 2, 4, 6, 8, 10],
                &lits,
                &cs,
                &tables,
                None,
                lazy,
                true,
            ),
            13
        );

        let codes: Vec<SeqCode> = (0..20usize)
            .map(|i| code((i % 3) as u8, 0, (i % 2) as u8, 0, 4, 1))
            .collect();
        let lits = skew(400);
        let offsets: Vec<usize> = (0..=codes.len()).map(|i| i * 10).collect();
        assert_eq!(
            estimate_block_size(&lits, &codes, &tables, None, lazy, true),
            122
        );
        assert_eq!(
            derive_target_splits(400, &lits, &codes, &tables, None, lazy, &offsets, true, 0),
            (1..20).collect::<Vec<u32>>()
        );
        assert_eq!(
            derive_target_splits(400, &lits, &codes, &tables, None, lazy, &offsets, true, 20),
            alloc::vec![7u32, 14]
        );
        assert!(
            derive_target_splits(400, &lits, &codes, &tables, None, lazy, &offsets, true, 121)
                .is_empty()
        );
        // `total <= target` and `total >= block_src_len` are the two ways to emit one block.
        assert!(
            derive_target_splits(400, &lits, &codes, &tables, None, lazy, &offsets, true, 122)
                .is_empty()
        );
        assert!(
            derive_target_splits(122, &lits, &codes, &tables, None, lazy, &offsets, true, 20)
                .is_empty()
        );
        assert!(
            derive_target_splits(0, &lits, &codes, &tables, None, lazy, &offsets, true, 20)
                .is_empty()
        );
        // Two codes are enough to split; one is not.
        assert_eq!(
            derive_target_splits(
                400,
                &lits,
                &codes[..2],
                &tables,
                None,
                lazy,
                &[0, 10, 20],
                true,
                0
            ),
            alloc::vec![1u32]
        );
        assert!(derive_target_splits(
            400,
            &lits,
            &codes[..1],
            &tables,
            None,
            lazy,
            &[0, 10],
            true,
            20
        )
        .is_empty());
        // A source position exactly at the budget cuts there, and the next cut restarts there.
        let mut cut_offsets = alloc::vec![0usize, 65, 70];
        cut_offsets.extend(71..=87usize);
        assert_eq!(
            derive_target_splits(
                400,
                &lits,
                &codes,
                &tables,
                None,
                lazy,
                &cut_offsets,
                true,
                20
            ),
            alloc::vec![1u32]
        );
    }

    fn split_codes(count: usize, quarters: usize) -> (Vec<SeqCode>, Vec<u8>, Vec<usize>) {
        let syms = *b"ABCD";
        let mut codes = Vec::new();
        let mut lits = Vec::new();
        for i in 0..count {
            let q = if quarters <= 2 {
                if i < count / 2 {
                    0
                } else {
                    1
                }
            } else {
                i / (count / quarters)
            };
            codes.push(code((q as u8) + 1, 0, (q as u8) + 1, 0, 4, 1));
            lits.extend(core::iter::repeat_n(syms[q], 20));
        }
        let offsets = (0..=count).map(|i| i * 20).collect();
        (codes, lits, offsets)
    }

    #[test]
    fn derive_splits_helper_recurses_and_respects_both_limits() {
        let tables = crate::encoding::frame_compressor::FseTables::new();
        let (codes4, lits4, offs4) = split_codes(700, 4);
        assert_eq!(
            derive_block_splits(
                &lits4,
                &codes4,
                &tables,
                None,
                Strategy::BtUltra2,
                &offs4,
                true
            ),
            alloc::vec![175u32, 350, 525]
        );
        let (codes3, lits3, offs3) = split_codes(300, 2);
        assert_eq!(
            derive_block_splits(
                &lits3,
                &codes3,
                &tables,
                None,
                Strategy::BtUltra2,
                &offs3,
                true
            ),
            alloc::vec![150u32]
        );
        assert!(derive_block_splits(
            &lits3[..299 * 20],
            &codes3[..299],
            &tables,
            None,
            Strategy::BtUltra2,
            &offs3[..300],
            true
        )
        .is_empty());

        // The sequence cap is checked before and after the left recursion.
        let mut full = alloc::vec![999u32; MAX_NB_BLOCK_SPLITS];
        derive_splits_helper(
            &mut full,
            0,
            700,
            &offs4,
            &lits4,
            &codes4,
            &tables,
            None,
            Strategy::BtUltra2,
            true,
        );
        assert_eq!(full.len(), MAX_NB_BLOCK_SPLITS);

        let mut almost = alloc::vec![999u32; MAX_NB_BLOCK_SPLITS - 1];
        derive_splits_helper(
            &mut almost,
            0,
            700,
            &offs4,
            &lits4,
            &codes4,
            &tables,
            None,
            Strategy::BtUltra2,
            true,
        );
        assert_eq!(almost.len(), MAX_NB_BLOCK_SPLITS);
        assert_eq!(
            *almost.last().unwrap(),
            175,
            "the left recursion filled the last slot"
        );
        assert!(
            !almost.contains(&350),
            "the post-recursion check must stop before the right half"
        );
    }

    #[test]
    fn choose_table_covers_every_cost_comparison_branch() {
        fn kind(mode: &FseTableMode<'_>) -> &'static str {
            match mode {
                FseTableMode::Rle(_) => "rle",
                FseTableMode::Predefined(_) => "pre",
                FseTableMode::RepeateLast(_) => "rep",
                FseTableMode::Encoded(_) => "enc",
            }
        }
        // Snapshot helper returning (kind, description-bytes) without borrowing the inputs.
        #[allow(clippy::too_many_arguments)]
        fn run(
            previous: Option<&crate::fse::fse_encoder::FSETable>,
            repeat: FseRepeat,
            default: Option<&crate::fse::fse_encoder::FSETable>,
            default_log: u8,
            codes: &[SeqCode],
            max_log: u8,
            compare: bool,
            mult: usize,
        ) -> (&'static str, usize) {
            let mut counts = [0u32; 256];
            let mut most_frequent = 0;
            for code in codes {
                counts[code.ll as usize] += 1;
                most_frequent = most_frequent.max(counts[code.ll as usize]);
            }
            let stream = Stream {
                codes,
                counts: &counts,
                most_frequent,
                first: codes.first().map_or(0, |c| c.ll),
                last: codes.last().map_or(0, |c| c.ll),
            };
            let mode = choose_table(
                previous,
                repeat,
                default,
                default_log,
                &stream,
                max_log,
                compare,
                mult,
                &mut None,
            );
            let desc = match &mode {
                FseTableMode::Encoded(t) => table_description_bytes(t),
                _ => 0,
            };
            (kind(&mode), desc)
        }

        let default = build_table_from_data([0u8, 0, 1, 1, 2, 3, 4, 5].iter().copied(), 6, false);
        let skew_codes: Vec<SeqCode> = (0..300)
            .map(|i| code(if i % 10 == 0 { 1 } else { 0 }, 0, 0, 0, 0, 0))
            .collect();
        let prev_skew = build_table_from_data(skew_codes.iter().map(|c| c.ll), 9, false);
        let prev_bad = build_table_from_data([0u8, 0, 1, 1, 2, 3, 4, 5].iter().copied(), 9, false);
        let default_match = build_table_from_data(skew_codes.iter().map(|c| c.ll), 6, false);

        assert_eq!(
            run(
                Some(&prev_bad),
                FseRepeat::Check,
                Some(&default_match),
                6,
                &skew_codes,
                9,
                true,
                9
            )
            .0,
            "pre",
            "the matching default wins over both repeat and encoded"
        );
        assert_eq!(
            run(
                Some(&prev_bad),
                FseRepeat::Check,
                Some(&default),
                6,
                &skew_codes,
                9,
                true,
                9
            )
            .0,
            "enc"
        );
        assert_eq!(
            run(
                Some(&prev_skew),
                FseRepeat::Check,
                Some(&default),
                6,
                &skew_codes,
                9,
                true,
                9
            )
            .0,
            "rep",
            "the matching previous table wins over the encoded table"
        );
        assert_eq!(
            run(
                Some(&prev_skew),
                FseRepeat::None,
                Some(&default),
                6,
                &skew_codes,
                9,
                true,
                9
            )
            .0,
            "enc",
            "a closed repeat must not be offered"
        );
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&default),
                6,
                &skew_codes,
                9,
                true,
                9
            )
            .0,
            "enc"
        );
        // A previous table missing symbol 1 cannot encode the stream: repeat is None,
        // and the matching default wins.
        let prev_miss = build_table_from_data([0u8, 2, 2, 2].iter().copied(), 9, false);
        assert_eq!(
            run(
                Some(&prev_miss),
                FseRepeat::Check,
                Some(&default_match),
                6,
                &skew_codes,
                9,
                true,
                9
            )
            .0,
            "pre"
        );

        let valid999: Vec<SeqCode> = (0..999)
            .map(|i| code([1u8, 2, 3][i % 3], 0, 0, 0, 0, 0))
            .collect();
        let valid1000: Vec<SeqCode> = (0..1000)
            .map(|i| code([1u8, 2, 3][i % 3], 0, 0, 0, 0, 0))
            .collect();
        let prev_valid = build_table_from_data([1u8, 2, 3].iter().copied(), 9, false);
        let def_valid = build_table_from_data([1u8, 2, 3].iter().copied(), 6, false);
        assert_eq!(
            run(
                Some(&prev_valid),
                FseRepeat::Valid,
                Some(&def_valid),
                6,
                &valid999,
                9,
                false,
                9
            )
            .0,
            "rep"
        );
        assert_eq!(
            run(
                Some(&prev_valid),
                FseRepeat::Valid,
                Some(&def_valid),
                6,
                &valid1000,
                9,
                false,
                9
            )
            .0,
            "enc"
        );
        assert_eq!(
            run(
                None,
                FseRepeat::Valid,
                Some(&def_valid),
                6,
                &valid999,
                9,
                false,
                9
            )
            .0,
            "enc"
        );
        assert_eq!(
            run(
                Some(&prev_valid),
                FseRepeat::Check,
                Some(&def_valid),
                6,
                &valid999,
                9,
                false,
                9
            )
            .0,
            "enc"
        );

        let d71: Vec<SeqCode> = (0..71)
            .map(|i| code([1u8, 2, 3][i % 3], 0, 0, 0, 0, 0))
            .collect();
        let d72: Vec<SeqCode> = (0..72)
            .map(|i| code([1u8, 2, 3][i % 3], 0, 0, 0, 0, 0))
            .collect();
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&def_valid),
                6,
                &d71,
                9,
                false,
                9
            )
            .0,
            "pre"
        );
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&def_valid),
                6,
                &d72,
                9,
                false,
                9
            )
            .0,
            "enc"
        );

        let mut mf4 = alloc::vec![code(0, 0, 0, 0, 0, 0); 4];
        for s in 1..=124u8 {
            mf4.push(code(s, 0, 0, 0, 0, 0));
        }
        let mut mf3 = alloc::vec![code(0, 0, 0, 0, 0, 0); 3];
        for s in 1..=125u8 {
            mf3.push(code(s, 0, 0, 0, 0, 0));
        }
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&def_valid),
                6,
                &mf4,
                9,
                false,
                9
            )
            .0,
            "enc"
        );
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&def_valid),
                6,
                &mf3,
                9,
                false,
                9
            )
            .0,
            "pre"
        );

        let two_same = alloc::vec![code(7, 0, 0, 0, 0, 0); 2];
        let three_same = alloc::vec![code(7, 0, 0, 0, 0, 0); 3];
        let one_same = alloc::vec![code(7, 0, 0, 0, 0, 0); 1];
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&def_valid),
                6,
                &one_same,
                9,
                false,
                9
            )
            .0,
            "pre"
        );
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&def_valid),
                6,
                &two_same,
                9,
                false,
                9
            )
            .0,
            "pre"
        );
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&def_valid),
                6,
                &three_same,
                9,
                false,
                9
            )
            .0,
            "rle"
        );
        assert_eq!(
            run(None, FseRepeat::None, None, 6, &two_same, 9, false, 9).0,
            "rle"
        );

        // A symbol at 255 must be seen by the `max` scan.
        let mut high255: Vec<SeqCode> = (0..72)
            .map(|i| code([255u8, 1, 2][i % 3], 0, 0, 0, 0, 0))
            .collect();
        high255.push(code(255, 0, 0, 0, 0, 0));
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&def_valid),
                6,
                &high255,
                9,
                true,
                9
            )
            .0,
            "pre"
        );
        let mut symbols = alloc::vec![0u8; 100];
        symbols.extend(core::iter::repeat_n(255u8, 900));
        let mut probs255 = [0i32; 256];
        probs255[0] = 1;
        probs255[255] = 63;
        let default255 = build_table_from_probabilities(&probs255, 6);
        let codes255: Vec<SeqCode> = symbols.iter().map(|&s| code(s, 0, 0, 0, 0, 0)).collect();
        assert_eq!(
            run(
                None,
                FseRepeat::None,
                Some(&default255),
                6,
                &codes255,
                9,
                true,
                9
            )
            .0,
            "pre"
        );
    }

    #[test]
    fn cached_or_built_reuses_only_on_an_exact_key() {
        let mut counts = [0u32; 256];
        counts[0] = 3;
        counts[1] = 2;
        let codes = alloc::vec![code(0, 0, 2, 0, 1, 0); 5];
        let table_a = build_table_from_probabilities(&[2, 1, 1], 2);
        let table_b = build_table_from_probabilities(&[1, 1, 2], 2);
        assert_eq!(table_a.probability(0), 2);
        assert_eq!(table_b.probability(0), 1);
        let stream = Stream {
            codes: &codes,
            counts: &counts,
            most_frequent: 3,
            first: 0,
            last: 1,
        };

        let case = |change: fn(&mut [u32; 256], &mut u8, &mut u8)| {
            let mut key_counts = counts;
            let mut key_max_log = 9u8;
            let mut key_last = 1u8;
            change(&mut key_counts, &mut key_max_log, &mut key_last);
            let changed = Stream {
                codes: &codes,
                counts: &key_counts,
                most_frequent: 3,
                first: 0,
                last: key_last,
            };
            let calls = core::cell::Cell::new(0u32);
            let mut cache = None;
            let first = cached_or_built(&stream, 9, &mut cache, || {
                calls.set(calls.get() + 1);
                table_a.clone()
            });
            let second = cached_or_built(&stream, 9, &mut cache, || {
                calls.set(calls.get() + 1);
                table_b.clone()
            });
            assert_eq!(calls.get(), 1, "same key must hit");
            assert_eq!(second.probability(0), table_a.probability(0));
            let _ = first;
            let third = cached_or_built(&changed, key_max_log, &mut cache, || {
                calls.set(calls.get() + 1);
                table_b.clone()
            });
            assert_eq!(calls.get(), 2, "changed key must rebuild");
            assert_eq!(third.probability(0), table_b.probability(0));
        };
        case(|c, _, _| c[2] = 1);
        case(|_, m, _| *m = 8);
        case(|_, _, l| *l = 2);
    }

    #[test]
    fn compress_literals_covers_raw_rle_valid_and_table_choices() {
        let lazy = Strategy::Lazy { depth: 2 };
        let mut cache = None;
        let (table, out) =
            run_literals(b"abc", 1, None, HufRepeat::None, &mut cache, lazy, 0, false);
        assert!(table.is_none());
        assert_eq!(out, alloc::vec![0x18, 0x61, 0x62, 0x63]);

        let (table, out) = run_literals(
            &pattern(100),
            1,
            None,
            HufRepeat::None,
            &mut cache,
            Strategy::Fast,
            1,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out.len(), 102);
        assert_eq!(&out[..2], &[0x44, 0x06]);
        let (table, out) = run_literals(&[], 1, None, HufRepeat::None, &mut cache, lazy, 0, true);
        assert!(table.is_none());
        assert_eq!(out, alloc::vec![0x00]);

        let (table, out) = run_literals(
            &[7u8; 7],
            1,
            None,
            HufRepeat::None,
            &mut cache,
            Strategy::BtUltra2,
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out, alloc::vec![0x38, 7, 7, 7, 7, 7, 7, 7]);
        let (table, out) = run_literals(
            &[7u8; 8],
            1,
            None,
            HufRepeat::None,
            &mut cache,
            Strategy::BtUltra2,
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out, alloc::vec![0x41, 0x07]);
        let (table, out) = run_literals(
            &[7u8; 5],
            1,
            None,
            HufRepeat::Valid,
            &mut cache,
            Strategy::BtUltra2,
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out, alloc::vec![0x28, 7, 7, 7, 7, 7]);
        let (table, out) = run_literals(
            &[7u8; 6],
            1,
            None,
            HufRepeat::Valid,
            &mut cache,
            Strategy::BtUltra2,
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out, alloc::vec![0x31, 0x07]);
        let (table, out) = run_literals(
            &[b'Z'; 64],
            1,
            None,
            HufRepeat::None,
            &mut cache,
            lazy,
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out, alloc::vec![0x05, 0x04, b'Z']);

        let ab = pattern(64);
        let last_ab = HuffmanTable::build_from_data(&ab);
        let all_a = alloc::vec![b'A'; 16];
        let mut c = None;
        let (table, out) = run_literals(
            &all_a,
            1,
            Some(&last_ab),
            HufRepeat::Valid,
            &mut c,
            Strategy::Greedy,
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out, alloc::vec![0x03, 0xc1, 0x00, 0x00, 0x00, 0x01]);
        let mut c = None;
        let (table, out) = run_literals(
            &all_a,
            1,
            Some(&last_ab),
            HufRepeat::Valid,
            &mut c,
            Strategy::Lazy { depth: 1 },
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out, alloc::vec![0x81, 0x41]);

        // `huf_repeat == Valid` is part of `valid_prefer_repeat`: Check must take RLE.
        let mut c = None;
        let (_, out) = run_literals(
            &[b'A'; 64],
            1,
            Some(&last_ab),
            HufRepeat::Check,
            &mut c,
            Strategy::Greedy,
            0,
            true,
        );
        assert_eq!(out, alloc::vec![0x05, 0x04, b'A']);
        // Length above 1024 also disables the valid-table shortcut.
        let mut c = None;
        let (_, out) = run_literals(
            &[b'A'; 1025],
            1,
            Some(&last_ab),
            HufRepeat::Valid,
            &mut c,
            Strategy::Greedy,
            0,
            true,
        );
        assert_eq!(out, alloc::vec![0x15, 0x40, b'A']);
        // With a valid repeat the histogram heuristic must not override it.
        let four = alloc::vec![b'A', b'B', b'C', b'D'].repeat(4);
        let last_four = HuffmanTable::build_from_data(&four);
        let mut c = None;
        let (_, out) = run_literals(
            &four[..16],
            1,
            Some(&last_four),
            HufRepeat::Valid,
            &mut c,
            Strategy::Greedy,
            0,
            true,
        );
        assert_ne!(out[0] & 3, 0, "a treeless compressed section, not raw");

        // Suspect-uncompressible sampling: first/last 4096 largest totals 68 vs 69.
        let make_sample = |top: usize| -> Vec<u8> {
            let mut v = alloc::vec![0u8; top];
            let mut s = 1u8;
            while v.len() < 4096 {
                v.push(s);
                s = if s == 255 { 1 } else { s + 1 };
            }
            v.extend(core::iter::repeat_n(b'A', 32768));
            v.extend(alloc::vec![0u8; top]);
            let mut s = 1u8;
            while v.len() < 40960 {
                v.push(s);
                s = if s == 255 { 1 } else { s + 1 };
            }
            v
        };
        let sample68 = make_sample(34);
        let sample69 = make_sample(35);
        assert_eq!(largest_count(&sample68[..4096]), 34);
        assert_eq!(largest_count(&sample68[40960 - 4096..]), 34);
        let mut c = None;
        let (_, out) = run_literals(&sample68, 0, None, HufRepeat::None, &mut c, lazy, 0, true);
        assert_eq!(out.len(), 40963);
        assert!(c.is_none());
        let mut c = None;
        let (table, out) = run_literals(&sample69, 0, None, HufRepeat::None, &mut c, lazy, 0, true);
        assert!(table.is_some());
        assert_eq!(out.len(), 13296);
        assert!(c.is_some());
        let mut c = None;
        let (table, out) = run_literals(
            &sample68,
            0,
            None,
            HufRepeat::None,
            &mut c,
            Strategy::Lazy { depth: 2 },
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out.len(), 40963);
        // A block with plenty of sequences skips the sample and compresses.
        let mut sample_cyc: Vec<u8> = (0..4096usize).map(|i| (i % 256) as u8).collect();
        sample_cyc.extend(core::iter::repeat_n(b'A', 32768));
        sample_cyc.extend((0..4096usize).map(|i| (i % 256) as u8));
        let mut c = None;
        let (table, out) = run_literals(
            &sample_cyc,
            3000,
            None,
            HufRepeat::None,
            &mut c,
            lazy,
            0,
            true,
        );
        assert!(table.is_some());
        assert_eq!(out.len(), 13302);
        assert!(c.is_some());

        // Histogram heuristic boundary at 4096 bytes: largest 36 raw, 37 proceeds.
        let make_hist = |top: usize| -> Vec<u8> {
            let mut v = alloc::vec![0u8; top];
            let mut s = 1u8;
            while v.len() < 4096 {
                v.push(s);
                s = if s == 255 { 1 } else { s + 1 };
            }
            v
        };
        let h36 = make_hist(36);
        let h37 = make_hist(37);
        let mut c = None;
        let (_, out) = run_literals(&h36, 1000, None, HufRepeat::None, &mut c, lazy, 0, true);
        assert_eq!(out.len(), 4099);
        assert!(c.is_none());
        let mut c = None;
        let (_, out) = run_literals(&h37, 1000, None, HufRepeat::None, &mut c, lazy, 0, true);
        assert_eq!(out.len(), 4099);
        assert!(c.is_some());

        // Reusing a worse previous table vs building a new one.
        let skew2000 = skew(2000);
        let prev_bad = HuffmanTable::build_from_data(
            &(0..2000usize).map(|i| (i % 256) as u8).collect::<Vec<_>>(),
        );
        let prev_same = HuffmanTable::build_from_data(&skew2000);
        let mut c = None;
        let (table, out) = run_literals(
            &skew2000,
            1000,
            Some(&prev_bad),
            HufRepeat::Check,
            &mut c,
            Strategy::BtUltra2,
            0,
            true,
        );
        assert!(table.is_some());
        assert_eq!(out.len(), 452);
        assert_eq!(&out[..6], &[0x0a, 0x7d, 0x00, 0x07, 0x09, 0xd0]);
        let mut c = None;
        let (table, out) = run_literals(
            &skew2000,
            1000,
            Some(&prev_same),
            HufRepeat::Check,
            &mut c,
            Strategy::BtUltra2,
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out.len(), 442);
        assert_eq!(&out[..6], &[0x0b, 0x7d, 0xd8, 0x06, 0x6c, 0x00]);

        let skew300 = skew(300);
        let prev_same300 = HuffmanTable::build_from_data(&skew300);
        let mut c = None;
        let (table, out) = run_literals(
            &skew300,
            100,
            Some(&prev_same300),
            HufRepeat::Check,
            &mut c,
            Strategy::Lazy { depth: 2 },
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out.len(), 76);
        assert_eq!(&out[..6], &[0xc7, 0x52, 0x12, 0x11, 0x00, 0x11]);

        let prev_bad300 = HuffmanTable::build_from_data(
            &(0..300usize).map(|i| (i % 256) as u8).collect::<Vec<_>>(),
        );
        let mut c = None;
        let (table, out) = run_literals(
            &skew300,
            100,
            Some(&prev_bad300),
            HufRepeat::Check,
            &mut c,
            Strategy::Greedy,
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out.len(), 302);
        assert_eq!(&out[..6], &[0xc4, 0x12, 0x42, 0x41, 0x41, 0x41]);
        assert!(
            c.is_some(),
            "the table was built and the payload rolled back to raw"
        );
        let mut c = None;
        let (table, out) = run_literals(
            &skew300,
            100,
            Some(&prev_bad300),
            HufRepeat::Check,
            &mut c,
            Strategy::Lazy { depth: 1 },
            0,
            true,
        );
        assert!(table.is_some());
        assert_eq!(out.len(), 86);
        assert_eq!(&out[..6], &[0xc6, 0xd2, 0x14, 0x09, 0xd0, 0x67]);

        // Size-format boundaries and the single-stream rule.
        for (len, expected_len, prefix) in [
            (255usize, 68usize, [0xf2u8, 0x4f, 0x10, 0x09, 0xd0, 0x67]),
            (256, 75, [0x06, 0x10, 0x12, 0x09, 0xd0, 0x67]),
            (1023, 239, [0xf6, 0x3f, 0x3b, 0x09, 0xd0, 0x67]),
            (1024, 240, [0x0a, 0x40, 0xb0, 0x03, 0x09, 0xd0]),
        ] {
            let data = skew(len);
            let mut c = None;
            let (table, out) =
                run_literals(&data, 1000, None, HufRepeat::None, &mut c, lazy, 0, true);
            assert!(table.is_some());
            assert_eq!(out.len(), expected_len, "len {len}");
            assert_eq!(&out[..6], &prefix, "len {len}");
        }
        let d300 = skew(300);
        let mut c = None;
        let (table, out) = run_literals(&d300, 1000, None, HufRepeat::None, &mut c, lazy, 0, true);
        assert!(table.is_some());
        assert_eq!(out.len(), 86);
        assert_eq!(&out[..6], &[0xc6, 0xd2, 0x14, 0x09, 0xd0, 0x67]);
        let mut c = None;
        let (table, out) = run_literals(
            &d300,
            1000,
            Some(&last_ab),
            HufRepeat::Valid,
            &mut c,
            Strategy::BtUltra2,
            0,
            true,
        );
        assert!(table.is_some());
        assert_eq!(out.len(), 78);
        assert_eq!(&out[..6], &[0xc2, 0xd2, 0x12, 0x09, 0xd0, 0x67]);
    }

    #[test]
    fn compress_literals_extra_edges_for_floor_preference_and_format() {
        let lazy = Strategy::Lazy { depth: 2 };
        // Fast target_length 0 is the positive level 1 row and must still compress.
        let mut c = None;
        let (table, out) = run_literals(
            &pattern(100),
            1,
            None,
            HufRepeat::None,
            &mut c,
            Strategy::Fast,
            0,
            true,
        );
        assert!(table.is_some());
        assert_eq!(out[0] & 3, 2);
        assert!(out.len() < 100);

        // Below the strategy floor: 32 bytes are raw for lazy (floor 64), and the cache must
        // not have been touched because the early return happens before any table build.
        for strategy in [Strategy::Greedy, Strategy::Lazy { depth: 1 }, lazy] {
            let mut c = None;
            let (table, out) = run_literals(
                &skew(32),
                1,
                None,
                HufRepeat::None,
                &mut c,
                strategy,
                0,
                true,
            );
            assert!(table.is_none(), "{:?}", strategy);
            assert!(c.is_none(), "{:?}", strategy);
            assert_eq!(out.len(), 34, "{strategy:?}");
            assert_eq!(out[0] & 3, 0, "{strategy:?}");
        }

        // Above 1024 literals `prefer_repeat` is off even for greedy.
        let skew2000 = skew(2000);
        let prev_bad = HuffmanTable::build_from_data(
            &(0..2000usize).map(|i| (i % 256) as u8).collect::<Vec<_>>(),
        );
        let mut c = None;
        let (table, out) = run_literals(
            &skew2000,
            1000,
            Some(&prev_bad),
            HufRepeat::Check,
            &mut c,
            Strategy::Greedy,
            0,
            true,
        );
        assert!(table.is_some());
        assert_eq!(out[0] & 3, 2);

        // The optimal-depth path must not reuse a cached description belonging to another table.
        let data_a = skew(500);
        let mut c = None;
        let _ = run_literals(&data_a, 100, None, HufRepeat::None, &mut c, lazy, 0, true);
        assert!(c.as_ref().unwrap().description.is_some());
        let data_b = pattern(700);
        let fresh = {
            let mut cc = None;
            let (_, out) = run_literals(
                &data_b,
                100,
                None,
                HufRepeat::None,
                &mut cc,
                Strategy::BtUltra2,
                0,
                true,
            );
            out
        };
        let with_cache = {
            let (_, out) = run_literals(
                &data_b,
                100,
                None,
                HufRepeat::None,
                &mut c,
                Strategy::BtUltra2,
                0,
                true,
            );
            out
        };
        assert_eq!(with_cache, fresh);

        // A literals section of 16384 bytes uses the 18-bit four-stream size format.
        let big = skew(16384);
        let mut c = None;
        let (table, out) = run_literals(&big, 10000, None, HufRepeat::None, &mut c, lazy, 0, true);
        assert!(table.is_some());
        assert!(out.len() < 16384);
        assert_eq!(out[0] & 0x0f, 0x0e, "type 2 and size format 3");

        // Valid repeat and exactly 1024 literals is not the single-stream form.
        let d1024 = skew(1024);
        let mut c = None;
        let (table, out) = run_literals(
            &d1024,
            1000,
            None,
            HufRepeat::Valid,
            &mut c,
            Strategy::BtUltra2,
            0,
            true,
        );
        assert!(table.is_some());
        assert_eq!(out[0] & 0x0f, 0x0a, "type 2 and size format 2");

        // Nearly flat 256-symbol histograms at level 19 build tables whose payload is within
        // `minGain` of the run: the optimal-depth path rolls them back to raw.
        for (n, top) in [(2048usize, 21usize), (4096, 37), (8192, 69)] {
            let rem = n - top;
            let mut flat = alloc::vec![0u8; top];
            for symbol in 1..=255u8 {
                let count = rem / 255 + usize::from((symbol as usize) <= rem % 255);
                flat.extend(core::iter::repeat_n(symbol, count));
            }
            assert_eq!(flat.len(), n);
            let mut c = None;
            let (table, out) = run_literals(
                &flat,
                1000,
                None,
                HufRepeat::None,
                &mut c,
                Strategy::BtUltra2,
                0,
                true,
            );
            assert!(table.is_none(), "n {}", n);
            let raw_header = if n <= 4095 { 2 } else { 3 };
            assert_eq!(out.len(), n + raw_header, "n {}", n);
            assert_eq!(
                out[0] & 3,
                0,
                "raw literals after the minGain rollback at n {n}"
            );
        }

        // Between 8192 and 40960 bytes the sampling heuristic does not run.
        let mut mid = Vec::new();
        mid.extend((0..4096usize).map(|i| (i % 256) as u8));
        mid.extend(core::iter::repeat_n(b'A', 12000 - 8192));
        mid.extend((0..4096usize).map(|i| (i % 256) as u8));
        let mut c = None;
        let (table, out) = run_literals(&mid, 0, None, HufRepeat::None, &mut c, lazy, 0, true);
        assert!(table.is_some());
        assert!(c.is_some());
        assert!(out.len() < 12000);
    }

    #[test]
    fn compress_literals_frame_cache_hits_only_its_exact_histogram() {
        let lazy = Strategy::Lazy { depth: 2 };
        let skew4: Vec<u8> = (0..200usize)
            .map(|i| {
                if i % 10 == 0 {
                    1 + ((i / 10) % 3) as u8
                } else {
                    0
                }
            })
            .collect();
        let mut counts = [0u32; 256];
        for &b in &skew4 {
            counts[b as usize] += 1;
        }
        let max_symbol = counts.iter().rposition(|&c| c != 0).unwrap();
        let sentinel = HuffmanTable::build_from_data(&[0u8, 1, 2, 3].repeat(10));
        let fresh = {
            let mut c = None;
            let (_, out) = run_literals(&skew4, 100, None, HufRepeat::None, &mut c, lazy, 0, true);
            out
        };
        let hit = {
            let mut c = Some(HuffmanFrameCache {
                counts,
                max_symbol,
                table: sentinel.clone(),
                description: None,
            });
            let (_, out) = run_literals(&skew4, 100, None, HufRepeat::None, &mut c, lazy, 0, true);
            out
        };
        assert_ne!(hit, fresh, "the cache hit must use the cached table");

        // One key field changed must miss and rebuild.
        let mut wrong_counts = counts;
        wrong_counts[0] += 1;
        let mismatch_counts = {
            let mut c = Some(HuffmanFrameCache {
                counts: wrong_counts,
                max_symbol,
                table: sentinel.clone(),
                description: None,
            });
            let (_, out) = run_literals(&skew4, 100, None, HufRepeat::None, &mut c, lazy, 0, true);
            out
        };
        assert_eq!(mismatch_counts, fresh);
        let mismatch_max = {
            let mut c = Some(HuffmanFrameCache {
                counts,
                max_symbol: max_symbol + 1,
                table: sentinel,
                description: None,
            });
            let (_, out) = run_literals(&skew4, 100, None, HufRepeat::None, &mut c, lazy, 0, true);
            out
        };
        assert_eq!(mismatch_max, fresh);
    }

    struct MockMatcher {
        space: Vec<u8>,
        lits: Vec<u8>,
        seqs: Vec<(usize, usize, u32)>,
        tail: usize,
    }

    impl crate::encoding::Matcher for MockMatcher {
        fn get_next_space(&mut self) -> Vec<u8> {
            Vec::new()
        }
        fn get_last_space(&mut self) -> &[u8] {
            &self.space
        }
        fn commit_space(&mut self, space: Vec<u8>) {
            self.space = space;
        }
        fn skip_matching(&mut self) {}
        fn start_matching(
            &mut self,
            mut handle: impl for<'a> FnMut(crate::encoding::Sequence<'a>),
        ) {
            let mut pos = 0usize;
            for &(ll, ml, of) in &self.seqs {
                let slice = &self.lits[pos..pos + ll];
                pos += ll;
                handle(crate::encoding::Sequence::Triple {
                    literals: slice,
                    offset: 4,
                    match_len: ml,
                    off_base: Some(of),
                });
            }
            if self.tail > 0 {
                handle(crate::encoding::Sequence::Literals {
                    literals: &self.lits[pos..pos + self.tail],
                });
            }
        }
        fn reset(&mut self, _level: crate::encoding::CompressionLevel) {}
        fn window_size(&self) -> u64 {
            1 << 20
        }
    }

    fn mock_state(
        level: i32,
        matcher: MockMatcher,
        blocks_written: u32,
    ) -> crate::encoding::frame_compressor::CompressState<MockMatcher> {
        use crate::encoding::frame_compressor::{CompressState, FseTables};
        use crate::encoding::offset_history::INITIAL_REP_OFFSETS;
        use crate::encoding::parameters::CompressionParameters;
        let level = crate::encoding::CompressionLevel::numeric(level);
        let parameters = CompressionParameters::for_size(level, Some(1 << 20));
        CompressState {
            matcher,
            parameters,
            last_huff_table: None,
            huf_repeat: HufRepeat::None,
            huff_cache: None,
            fse_cache: [None, None, None],
            fse_tables: FseTables::new(),
            rep_offsets: INITIAL_REP_OFFSETS,
            rep_start: INITIAL_REP_OFFSETS,
            literals: Vec::new(),
            sequences: Vec::new(),
            codes: Vec::new(),
            src_size: Some(1 << 20),
            compressed_literals: true,
            history: None,
            dictionary_id: None,
            dictionary_table_hash_log: None,
            dictionary_table_chain_log: None,
            dictionary_parameters: None,
            blocks_written,
            target_c_block_size: 0,
            ldm_hash_log: 0,
            ldm_min_match: 0,
            ldm_bucket_size_log: 0,
            ldm_hash_rate_log: 0,
        }
    }

    #[test]
    fn compress_block_split_writes_each_block_shape_directly() {
        // Below seven bytes: raw block, returned length is the block written.
        let m = MockMatcher {
            space: b"abcdef".to_vec(),
            lits: Vec::new(),
            seqs: Vec::new(),
            tail: 0,
        };
        let mut st = mock_state(19, m, 0);
        let mut out = alloc::vec![0xaa, 0xbb];
        assert_eq!(compress_block_split(&mut st, true, &mut out), Some(9));
        assert_eq!(
            out,
            alloc::vec![0xaa, 0xbb, 0x31, 0x00, 0x00, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66]
        );

        // Seven bytes is past the raw floor.
        let m = MockMatcher {
            space: b"abcdefg".to_vec(),
            lits: b"a".to_vec(),
            seqs: alloc::vec![(1, 6, 4)],
            tail: 0,
        };
        let mut st = mock_state(19, m, 0);
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, true, &mut out), None);

        // One usable compressed block.
        let lits = b"HelloHelloHelloHelloHelloHelloHello".to_vec();
        let m = MockMatcher {
            space: lits.clone(),
            lits: lits.clone(),
            seqs: alloc::vec![(3, 5, 4)],
            tail: lits.len() - 3,
        };
        let mut st = mock_state(19, m, 0);
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, false, &mut out), None);
        assert_eq!(out.len(), 28);
        assert_eq!(&out[..8], &[0xcc, 0x00, 0x00, 0x32, 0x42, 0x04, 0x07, 0xe0]);
        assert_eq!(st.rep_offsets, [1, 1, 4]);

        // A non-all-equal block after the first stays compressed.
        let lits = pattern(40);
        let m = MockMatcher {
            space: lits.clone(),
            lits: lits.clone(),
            seqs: alloc::vec![(1, 3, 4)],
            tail: lits.len() - 1 - 3,
        };
        let mut st = mock_state(19, m, 1);
        let mut out = Vec::new();
        let ret = compress_block_split(&mut st, false, &mut out);
        assert_eq!(ret, None);
        assert_eq!((out[0] >> 1) & 3, 2, "compressed block type");

        // Single-block raw path: literals do not fit under minGain.
        let raw: Vec<u8> = (0..100usize).map(|i| (i * 37 + 11) as u8).collect();
        let m = MockMatcher {
            space: raw.clone(),
            lits: raw.clone(),
            seqs: Vec::new(),
            tail: raw.len(),
        };
        let mut st = mock_state(19, m, 0);
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, false, &mut out), None);
        assert_eq!(out.len(), 103);
        assert_eq!((out[0] >> 1) & 3, 0, "raw block type");
        assert_eq!(&out[3..], &raw[..]);

        // RLE after the first block; the first block is never RLE.
        let rle_output = |blocks_written: u32, last: bool, compressed_literals: bool| {
            let m = MockMatcher {
                space: alloc::vec![0u8; 100],
                lits: alloc::vec![0u8],
                seqs: alloc::vec![(1, 99, 4)],
                tail: 0,
            };
            let mut st = mock_state(19, m, blocks_written);
            st.compressed_literals = compressed_literals;
            let mut out = Vec::new();
            let ret = compress_block_split(&mut st, last, &mut out);
            (ret, out, st.rep_offsets)
        };
        let (ret, out, rep) = rle_output(1, true, true);
        assert_eq!(ret, None);
        assert_eq!(out, alloc::vec![0x23, 0x03, 0x00, 0x00]);
        assert_eq!(rep, crate::encoding::offset_history::INITIAL_REP_OFFSETS);
        let (ret, out, rep) = rle_output(1, false, false);
        assert_eq!(ret, None);
        assert_eq!(out, alloc::vec![0x22, 0x03, 0x00, 0x00]);
        assert_eq!(rep, crate::encoding::offset_history::INITIAL_REP_OFFSETS);
        let (ret, out, _) = rle_output(0, false, true);
        assert_eq!(ret, None);
        assert_eq!(
            (out[0] >> 1) & 3,
            2,
            "first block must be compressed, not RLE"
        );

        // Target-compressed-block-size path splits and returns the written length.
        let lits: Vec<u8> = (0..340usize)
            .map(|i| {
                if i % 4 != 0 {
                    b'A'
                } else {
                    b'B' + ((i / 4) % 7) as u8
                }
            })
            .collect();
        let seqs: Vec<(usize, usize, u32)> = (0..20).map(|_| (17usize, 3usize, 4u32)).collect();
        let src: Vec<u8> = (0..400usize).map(|i| i as u8).collect();
        let m = MockMatcher {
            space: src,
            lits,
            seqs,
            tail: 0,
        };
        let mut st = mock_state(19, m, 0);
        st.target_c_block_size = 20;
        let mut out = alloc::vec![0xaa];
        assert_eq!(compress_block_split(&mut st, true, &mut out), Some(150));
        assert_eq!(out.len(), 151);
        assert_eq!(out[0], 0xaa);
        assert_eq!(
            &out[1..11],
            &[0x1c, 0x01, 0x00, 0x42, 0x44, 0x06, 0x09, 0xd0, 0x67, 0x0c]
        );
        assert_eq!(st.rep_offsets, [1, 1, 1]);

        // The post-block splitter with 350 sequences recurses once at the midpoint.
        let lits: Vec<u8> = (0..350usize)
            .flat_map(|i| core::iter::repeat_n(if i < 175 { b'X' } else { b'Y' }, 17))
            .collect();
        let seqs: Vec<(usize, usize, u32)> = (0..350).map(|_| (17usize, 3usize, 4u32)).collect();
        let m = MockMatcher {
            space: alloc::vec![b'Q'; 350 * 20],
            lits,
            seqs,
            tail: 0,
        };
        let mut st = mock_state(19, m, 0);
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, true, &mut out), Some(156));
        assert_eq!(out.len(), 156);
        assert_eq!(
            &out[..10],
            &[0x5c, 0x02, 0x00, 0xf5, 0xb9, 0x58, 0x80, 0xaf, 0x54, 0x10]
        );
        assert_eq!(st.rep_offsets, [1, 1, 1]);
    }

    #[test]
    fn a_raw_partition_resolves_repeat_codes_against_the_decoder_history() {
        // The first partition's literals are incompressible so it goes out raw, which resets
        // the decoder's repeat history without undoing the encoder's. The next partition's
        // repeat code must therefore be rewritten to a full offset.
        let mut lits: Vec<u8> = (0..17usize).map(|i| (i * 37 + 13) as u8).collect();
        lits.extend(core::iter::repeat_n(b'A', 19 * 17));
        let mut seqs: Vec<(usize, usize, u32)> = alloc::vec![(17usize, 3usize, 4u32)];
        seqs.push((17, 3, 2));
        for _ in 0..18 {
            seqs.push((17, 3, 1));
        }
        let mut src: Vec<u8> = (0..20usize).map(|i| (i * 53 + 7) as u8).collect();
        src.extend(core::iter::repeat_n(b'A', 19 * 20));
        let m = MockMatcher {
            space: src,
            lits,
            seqs,
            tail: 0,
        };
        let mut st = mock_state(19, m, 0);
        st.target_c_block_size = 1;
        let mut out = Vec::new();
        let ret = compress_block_split(&mut st, true, &mut out);
        assert!(ret.unwrap() > 0);
        assert_eq!(
            out[..3],
            [0xa0, 0x00, 0x00],
            "first partition is raw, 20 bytes"
        );
        assert_eq!(
            st.rep_offsets,
            [1, 1, 4],
            "the second partition's repeat code was rewritten to the full offset 4"
        );
    }

    #[test]
    #[allow(clippy::type_complexity)]
    fn golden_split_frames_match_the_reference_byte_for_byte() {
        use crate::encoding::{CompressionLevel, FrameCompressor};
        use crate::xxhash64::XxHash64;
        let readme: &[u8] = include_bytes!("../../../../corpus/README.md");
        let acl: &[u8] = include_bytes!("../../../../corpus/acl-single-domain-1818.bin");
        let inf: &[u8] = include_bytes!("../../../../corpus/gpo-gpttmpl.inf");
        let rnd: &[u8] = include_bytes!("../../../../corpus/random-016k.bin");
        fn rep_to(data: &[u8], len: usize) -> Vec<u8> {
            (0..len).map(|i| data[i % data.len()]).collect()
        }
        let mut mixed = Vec::new();
        for _ in 0..8 {
            mixed.extend(rep_to(readme, 4096));
            mixed.extend(rep_to(acl, 4096));
            mixed.extend(rep_to(inf, 4096));
            mixed.extend(rep_to(rnd, 4096));
        }
        let cases: [(&str, Vec<u8>, &[(i32, usize, u64)]); 4] = [
            (
                "readme+acl",
                [rep_to(readme, 65536), rep_to(acl, 65536)].concat(),
                &[
                    (16, 4895, 0xbbc3_00d6_b4f8_efb3),
                    (17, 4895, 0xbbc3_00d6_b4f8_efb3),
                    (19, 4899, 0x74d0_5c17_a228_f8c4),
                ],
            ),
            (
                "acl+inf",
                [rep_to(acl, 65536), rep_to(inf, 65536)].concat(),
                &[
                    (16, 3193, 0x67e8_bd49_a835_deab),
                    (17, 3193, 0x67e8_bd49_a835_deab),
                    (19, 3199, 0x6073_84c5_90c3_f1eb),
                ],
            ),
            (
                "readme+rnd",
                [rep_to(readme, 65536), rep_to(rnd, 65536)].concat(),
                &[
                    (16, 19212, 0xf4ab_234c_ad6e_b599),
                    (17, 19212, 0xf4ab_234c_ad6e_b599),
                    (19, 19167, 0x9d38_176e_307d_16bb),
                ],
            ),
            (
                "mixed4",
                mixed,
                &[
                    (16, 7371, 0x495a_2fdc_66c2_893a),
                    (17, 7371, 0x495a_2fdc_66c2_893a),
                    (19, 7392, 0xb029_e394_84b8_4f4f),
                ],
            ),
        ];
        for (name, data, levels) in &cases {
            for &(level, expected_len, expected_hash) in *levels {
                let mut out = Vec::new();
                let mut compressor = FrameCompressor::with_source_size(
                    CompressionLevel::numeric(level),
                    data.len() as u64,
                );
                compressor.set_source(data.as_slice());
                compressor.set_drain(&mut out);
                compressor.compress();
                let mut hasher = XxHash64::with_seed(0);
                hasher.write(&out);
                assert_eq!(out.len(), expected_len, "{name} L{level}");
                assert_eq!(hasher.finish(), expected_hash, "{name} L{level}");
            }
        }
    }

    #[test]
    fn single_block_payload_at_max_c_size_stays_raw() {
        let space = alloc::vec![0x63, 0x88, 0xad, 0xd2, 0xf7, 0x1c, 0x41, 0x66];
        let m = MockMatcher {
            space: space.clone(),
            lits: Vec::new(),
            seqs: alloc::vec![(0, 8, 4)],
            tail: 0,
        };
        let mut st = mock_state(1, m, 0);
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, true, &mut out), None);
        let mut expected = alloc::vec![0x41, 0x00, 0x00];
        expected.extend_from_slice(&space);
        assert_eq!(out, expected);
    }

    #[test]
    fn single_block_rle_boundary_size_25_is_a_compressed_block() {
        let lits = alloc::vec![0u8; 4 * 3 + 4];
        let seqs: Vec<(usize, usize, u32)> = (0..4).map(|_| (3usize, 50usize, 4u32)).collect();
        let m = MockMatcher {
            space: alloc::vec![0u8; 216],
            lits,
            seqs,
            tail: 4,
        };
        let mut st = mock_state(1, m, 1);
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, true, &mut out), None);
        assert_eq!(out.len(), 28);
        assert_eq!(&out[..3], &[0xcd, 0x00, 0x00]);
    }

    #[test]
    fn partition_source_length_subtracts_the_partition_start() {
        let mut space = alloc::vec![b'A'; 50];
        space.extend_from_slice(&[0x9b, b'C', b'C', b'C']);
        let lits = alloc::vec![b'A', 0x9b];
        let seqs = alloc::vec![(1usize, 49usize, 4u32), (1usize, 3usize, 4u32)];
        let m = MockMatcher {
            space,
            lits,
            seqs,
            tail: 0,
        };
        let mut st = mock_state(1, m, 1);
        st.target_c_block_size = 1;
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, true, &mut out), Some(11));
        assert_eq!(
            out,
            alloc::vec![0x92, 0x01, 0x00, 0x41, 0x21, 0x00, 0x00, 0x9b, 0x43, 0x43, 0x43]
        );
    }

    #[test]
    fn partition_payload_at_max_c_size_stays_raw() {
        let mut x = 85u32;
        let rng: Vec<u8> = (0..54usize)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 16) as u8
            })
            .collect();
        let mut space = alloc::vec![b'A'; 50];
        space.extend_from_slice(&rng);
        space.extend(core::iter::repeat_n(b'C', 10));
        let mut lits = alloc::vec![b'A'];
        lits.extend_from_slice(&rng);
        let seqs = alloc::vec![(1usize, 49usize, 4u32), (54usize, 10usize, 4u32)];
        let m = MockMatcher {
            space: space.clone(),
            lits,
            seqs,
            tail: 0,
        };
        let mut st = mock_state(1, m, 1);
        st.target_c_block_size = 1;
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, true, &mut out), Some(71));
        assert_eq!(&out[..7], &[0x92, 0x01, 0x00, 0x41, 0x01, 0x02, 0x00]);
        assert_eq!(&out[7..], &space[50..]);
    }

    #[test]
    fn partition_rle_boundary_matches_the_single_block_rule() {
        // Exactly 25 payload bytes is not RLE even though the partition is all equal.
        let mut space = alloc::vec![b'A'; 30];
        space.extend(core::iter::repeat_n(b'B', 29));
        let mut lits = alloc::vec![b'A'];
        lits.extend(core::iter::repeat_n(b'B', 19));
        let seqs = alloc::vec![(1usize, 29usize, 4u32), (19usize, 10usize, 4u32)];
        let m = MockMatcher {
            space,
            lits,
            seqs,
            tail: 0,
        };
        let mut st = mock_state(1, m, 1);
        st.compressed_literals = false;
        st.target_c_block_size = 1;
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, true, &mut out), Some(32));
        let mut expected = alloc::vec![0xf2, 0x00, 0x00, 0x41, 0xcd, 0x00, 0x00, 0x98];
        expected.extend(core::iter::repeat_n(0x42, 19));
        expected.extend_from_slice(&[0x01, 0x00, 0xd9, 0x5c, 0x18]);
        assert_eq!(out, expected);

        // Below 25 and usable is RLE: both equal-source partitions become RLE blocks.
        let mut space = alloc::vec![b'A'; 50];
        space.extend(core::iter::repeat_n(b'C', 50));
        let m = MockMatcher {
            space,
            lits: alloc::vec![b'A'],
            seqs: alloc::vec![(1usize, 49usize, 4u32), (0usize, 50usize, 4u32)],
            tail: 0,
        };
        let mut st = mock_state(1, m, 1);
        st.target_c_block_size = 1;
        let mut out = Vec::new();
        assert_eq!(compress_block_split(&mut st, true, &mut out), Some(8));
        assert_eq!(
            out,
            alloc::vec![0x92, 0x01, 0x00, 0x41, 0x93, 0x01, 0x00, 0x43]
        );
    }

    #[test]
    fn cross_entropy_cost_prices_a_missing_symbol_at_zero() {
        let t2 = build_table_from_probabilities(&[1, 2, 4, 25], 5);
        let mut counts = [0u32; 256];
        counts[0] = 10;
        counts[4] = 3;
        assert_eq!(t2.probability(4), 0);
        assert_eq!(cross_entropy_cost(&t2, 5, &counts, 4), 50);
    }

    #[test]
    fn fse_bit_cost_prices_a_full_table_probability() {
        let table = build_table_from_probabilities(&[32], 5);
        assert_eq!(table.probability(0), 32);
        let mut counts = [0u32; 256];
        counts[0] = 5;
        assert_eq!(fse_bit_cost(&table, &counts, 0), Some(0));
    }

    #[test]
    fn estimate_literals_reuse_margin_uses_addition_of_twelve() {
        let lazy = Strategy::Lazy { depth: 2 };
        let data: Vec<u8> = (0..64usize)
            .map(|i| if i % 4 == 0 { (i / 4) as u8 } else { 0 })
            .collect();
        let prev = HuffmanTable::build_from_data(
            &(0..1000usize).map(|i| (i % 16) as u8).collect::<Vec<_>>(),
        );
        assert_eq!(estimate_literals(&data, Some(&prev), lazy, true), 27);
    }

    #[test]
    fn derive_block_splits_keeps_the_whole_block_when_halves_tie() {
        let n = 300usize;
        let mid = n / 2;
        let mut codes = Vec::new();
        let mut lits = Vec::new();
        let mut offs = alloc::vec![0usize];
        for i in 0..n {
            let ll = if i < mid { 1usize } else { 17 };
            let sym = if i < mid {
                (i % 4) as u8
            } else {
                (i % 8) as u8
            };
            codes.push(code(((i % 5) as u8) + 1, 0, ((i % 3) as u8) + 1, 0, 4, 0));
            lits.extend(core::iter::repeat_n(sym, ll));
            offs.push(lits.len());
        }
        let tables = crate::encoding::frame_compressor::FseTables::new();
        let lazy = Strategy::Lazy { depth: 2 };
        assert_eq!(
            estimate_chunk(0, n, &offs, &lits, &codes, &tables, None, lazy, true),
            1194
        );
        assert_eq!(
            estimate_chunk(0, mid, &offs, &lits, &codes, &tables, None, lazy, true),
            133
        );
        assert_eq!(
            estimate_chunk(mid, n, &offs, &lits, &codes, &tables, None, lazy, true),
            1061
        );
        assert!(derive_block_splits(&lits, &codes, &tables, None, lazy, &offs, true).is_empty());
    }

    #[test]
    fn compress_literals_table_choice_and_min_gain_boundaries_are_exact() {
        let lazy = Strategy::Lazy { depth: 2 };
        let table_data: Vec<u8> = (0..80usize).map(|i| (i % 16) as u8).collect();
        let prev = HuffmanTable::build_from_data(
            &(0..500usize).map(|i| (i % 32) as u8).collect::<Vec<_>>(),
        );
        let mut cache = None;
        let (table, out) = run_literals(
            &table_data,
            1000,
            Some(&prev),
            HufRepeat::Check,
            &mut cache,
            lazy,
            0,
            true,
        );
        assert!(table.is_some());
        assert_eq!(out.len(), 53);
        assert_eq!(out[0], 0x02);

        let mk = |n: usize, k: usize, top: usize| -> Vec<u8> {
            let rem = n - top;
            let mut data = alloc::vec![0u8; top];
            for s in 1..=k {
                let count = rem / k + usize::from(s <= rem % k);
                data.extend(core::iter::repeat_n((s % 255) as u8, count));
            }
            assert_eq!(data.len(), n);
            data
        };
        // BtUltra: the original minGain (9) rolls this run back to raw; both narrowed
        // `reference_index() - 1` mutants (to `+ 1` and `/ 1`) let it compress.
        let raw_at_ultra = mk(1000, 192, 12);
        let mut cache = None;
        let (table, out) = run_literals(
            &raw_at_ultra,
            1000,
            None,
            HufRepeat::None,
            &mut cache,
            Strategy::BtUltra,
            0,
            true,
        );
        assert!(table.is_none());
        assert_eq!(out.len(), 1002);
        assert_eq!(out[0] & 3, 0);

        // Here the original minGain (6) compresses; doubling the +2 term in minGain (to *2)
        // pushes the run back to raw.
        let compress_at_ultra = mk(512, 192, 48);
        let mut cache = None;
        let (table, out) = run_literals(
            &compress_at_ultra,
            1000,
            None,
            HufRepeat::None,
            &mut cache,
            Strategy::BtUltra,
            0,
            true,
        );
        assert!(table.is_some());
        assert_eq!(out.len(), 507);
        assert_eq!(out[0] & 3, 2);
    }

    #[test]
    fn encode_seqnum_rejects_values_above_the_upper_limit() {
        let mut writer = BitWriter::new();
        encode_seqnum(0x17EFF, &mut writer);
        assert_eq!(writer.dump(), alloc::vec![0xff, 0xff, 0xff]);
        assert!(std::panic::catch_unwind(|| {
            let mut writer = BitWriter::new();
            encode_seqnum(0x17F00, &mut writer);
        })
        .is_err());
    }

    #[cfg(feature = "instrumentation")]
    #[test]
    fn seqdump_push_and_take_are_a_drainable_log() {
        let _ = seqdump::take();
        seqdump::push(1, 2, 3, 4);
        seqdump::push(5, 6, 7, 8);
        assert_eq!(seqdump::take(), alloc::vec![(1, 2, 3, 4), (5, 6, 7, 8)]);
        assert!(seqdump::take().is_empty());

        // `collect_sequences` records repcodes <= 3 in the rep column, 0 for full offsets,
        // and closes a match-ending block with a zero-length sequence.
        let m = MockMatcher {
            space: alloc::vec![b'a'; 10],
            lits: alloc::vec![b'a'; 4],
            seqs: alloc::vec![(1, 3, 1), (1, 3, 4)],
            tail: 2,
        };
        let mut st = mock_state(19, m, 0);
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        collect_sequences(&mut st, &mut literals, &mut sequences);
        assert_eq!(
            seqdump::take(),
            alloc::vec![(1, 4, 3, 1), (1, 4, 3, 0), (2, 0, 0, 0)]
        );
    }
}
