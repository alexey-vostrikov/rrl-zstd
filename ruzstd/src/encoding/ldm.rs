//! The long-distance matcher: the reference's `lib/compress/zstd_ldm.c`.
//!
//! `--long=N` turns this on (`ldmFlag = 1` in `zstdcli.c`), and it changes the frame: a matcher
//! limited to the level's own window cannot see a repetition 100 KB back, and the reference's LDM
//! can. Without it `--long` is only a wider window, which is not the same frame - measured at
//! level 3 on 8 MB of text: 1 243 243 bytes with the window alone against the reference's
//! 1 243 525.
//!
//! This file is the *finder*: it produces the reference's `RawSeq` list for one block, and
//! `MatchGenerator` feeds those sequences through `ZSTD_ldm_blockCompress` in both frame layouts.
//! `print_block_sequences` is only the diagnostic printer behind `instrumentation`; it is not
//! needed by the encoder itself.
//!
//! Why the gear hash: the reference splits the input by a rolling hash that triggers, on average,
//! once every `2^hashRateLog` bytes, and only at those points does it look for a match. Bits of the
//! gear hash depend on the last `n` bytes, so it uses high bits to keep the split window near
//! `minMatchLength`. Copying the mask arithmetic exactly is what makes the split points identical.
//!
//! There is deliberately no module-wide `#![allow(dead_code)]`. Every item below is reachable:
//! the finder and its types from `match_generator.rs`, the printer from `instrumentation`, and
//! the test helpers from `mod tests`. An item that stops being used gets an item-level decision
//! and its reason, so "kept for reference parity" stays distinguishable from "forgotten".

/// `ZSTD_ldm_gearTab`, 256 words, copied from `lib/compress/zstd_ldm_geartab.h`.
///
/// Transcribed rather than generated: it is a table of random-looking constants and there is no
/// formula for it. A single wrong word moves every split point after it.
const GEAR_TABLE: [u64; 256] = [
    0xf5b8f72c5f77775c,
    0x84935f266b7ac412,
    0xb647ada9ca730ccc,
    0xb065bb4b114fb1de,
    0x34584e7e8c3a9fd0,
    0x4e97e17c6ae26b05,
    0x3a03d743bc99a604,
    0xcecd042422c4044f,
    0x76de76c58524259e,
    0x9c8528f65badeaca,
    0x86563706e2097529,
    0x2902475fa375d889,
    0xafb32a9739a5ebe6,
    0xce2714da3883e639,
    0x021eaf821722e69e,
    0x00037b628620b628,
    0x049a8d455d88caf5,
    0x8556d711e6958140,
    0x04f7ae74fc605c1f,
    0x829f0c3468bd3a20,
    0x4ffdc885c625179e,
    0x8473de048a3daf1b,
    0x51008822b05646b2,
    0x69d75d12b2d1cc5f,
    0x8c9d4a19159154bc,
    0xc3cc10f4abbd4003,
    0xd06ddc1cecb97391,
    0xbe48e6e7ed80302e,
    0x3481db31cee03547,
    0xacc3f67cdaa1d210,
    0x65cb771d8c7f96cc,
    0x8eb27177055723dd,
    0xc789950d44cd94be,
    0x934feadc3700b12b,
    0x5e485f11edbdf182,
    0x1e2e2a46fd64767a,
    0x2969ca71d82efa7c,
    0x9d46e9935ebbba2e,
    0xe056b67e05e6822b,
    0x94d73f55739d03a0,
    0xcd7010bdb69b5a03,
    0x455ef9fcd79b82f4,
    0x869cb54a8749c161,
    0x38d1a4fa6185d225,
    0xb475166f94bbe9bb,
    0xa4143548720959f1,
    0x7aed4780ba6b26ba,
    0xd0ce264439e02312,
    0x84366d746078d508,
    0xa8ce973c72ed17be,
    0x21c323a29a430b01,
    0x9962d617e3af80ee,
    0xab0ce91d9c8cf75b,
    0x530e8ee6d19a4dbc,
    0x2ef68c0cf53f5d72,
    0xc03a681640a85506,
    0x496e4e9f9c310967,
    0x78580472b59b14a0,
    0x273824c23b388577,
    0x66bf923ad45cb553,
    0x47ae1a5a2492ba86,
    0x35e304569e229659,
    0x4765182a46870b6f,
    0x6cbab625e9099412,
    0xddac9a2e598522c1,
    0x7172086e666624f2,
    0xdf5003ca503b7837,
    0x88c0c1db78563d09,
    0x58d51865acfc289d,
    0x177671aec65224f1,
    0xfb79d8a241e967d7,
    0x2be1e101cad9a49a,
    0x6625682f6e29186b,
    0x399553457ac06e50,
    0x035dffb4c23abb74,
    0x429db2591f54aade,
    0xc52802a8037d1009,
    0x6acb27381f0b25f3,
    0xf45e2551ee4f823b,
    0x8b0ea2d99580c2f7,
    0x3bed519cbcb4e1e1,
    0x0ff452823dbb010a,
    0x9d42ed614f3dd267,
    0x5b9313c06257c57b,
    0xa114b8008b5e1442,
    0xc1fe311c11c13d4b,
    0x66e8763ea34c5568,
    0x8b982af1c262f05d,
    0xee8876faaa75fbb7,
    0x8a62a4d0d172bb2a,
    0xc13d94a3b7449a97,
    0x6dbbba9dc15d037c,
    0xc786101f1d92e0f1,
    0xd78681a907a0b79b,
    0xf61aaf2962c9abb9,
    0x2cfd16fcd3cb7ad9,
    0x868c5b6744624d21,
    0x25e650899c74ddd7,
    0xba042af4a7c37463,
    0x4eb1a539465a3eca,
    0xbe09dbf03b05d5ca,
    0x774e5a362b5472ba,
    0x47a1221229d183cd,
    0x504b0ca18ef5a2df,
    0xdffbdfbde2456eb9,
    0x46cd2b2fbee34634,
    0xf2aef8fe819d98c3,
    0x357f5276d4599d61,
    0x24a5483879c453e3,
    0x088026889192b4b9,
    0x28da96671782dbec,
    0x4ef37c40588e9aaa,
    0x8837b90651bc9fb3,
    0xc164f741d3f0e5d6,
    0xbc135a0a704b70ba,
    0x069cd868f7622ada,
    0xbc37ba89e0b9c0ab,
    0x47c14a01323552f6,
    0x4f00794bacee98bb,
    0x7107de7d637a69d5,
    0x88af793bb6f2255e,
    0xf3c6466b8799b598,
    0xc288c616aa7f3b59,
    0x81ca63cf42fca3fd,
    0x88d85ace36a2674b,
    0x0d056bd3792389e7,
    0xe55c396c4e9dd32d,
    0xbefb504571e6c0a6,
    0x96ab32115e91e8cc,
    0xbf8acb18de8f38d1,
    0x66dae58801672606,
    0x833b6017872317fb,
    0xb87c16f2d1c92864,
    0xdb766a74e58b669c,
    0x89659f85c61417be,
    0xc8daad856011ea0c,
    0x76a4b565b6fe7eae,
    0xa469d085f6237312,
    0xaaf0365683a3e96c,
    0x4dbb746f8424f7b8,
    0x0638755af4e4acc1,
    0x3d7807f5bde64486,
    0x17be6d8f5bbb7639,
    0x0903f0cd44dc35dc,
    0x67b672eafdf1196c,
    0xa676ff93ed4c82f1,
    0x521d1004c5053d9d,
    0x37ba9ad09ccc9202,
    0x84e54d297aacfb51,
    0x0a0b4b776a143445,
    0x0820d471e20b348e,
    0x1874383cb83d46dc,
    0x97edeec7a1efe11c,
    0xb330e50b1bdc42aa,
    0x1dd91955ce70e032,
    0xa514cdb88f2939d5,
    0x2791233fd90db9d3,
    0x7b670a4cc50f7a9b,
    0x77c07d2a05c6dfa5,
    0xe3778b6646d0a6fa,
    0xb39c8eda47b56749,
    0x933ed448addbef28,
    0xaf846af6ab7d0bf4,
    0x0e5af208eb666e49,
    0x5e6622f73534cd6a,
    0x297daeca42ef5b6e,
    0x862daef3d35539a6,
    0xe68722498f8e1ea9,
    0x981c53093dc0d572,
    0xfa09b0bfbf86fbf5,
    0x30b1e96166219f15,
    0x70e7d466bdc4fb83,
    0x5a66736e35f2a8e9,
    0xcddb59d2b7c1baef,
    0xd6c7d247d26d8996,
    0xea4e39eac8de1ba3,
    0x539c8bb19fa3aff2,
    0x09f90e4c5fd508d8,
    0xa34e5956fbaf3385,
    0x2e2f8e151d3ef375,
    0x173691e9b83faec1,
    0xb85a8d56bf016379,
    0x8382381267408ae3,
    0xb90f901bbdc0096d,
    0x7c6ad32933bcec65,
    0x76bb5e2f2c8ad595,
    0x390f851a6cf46d28,
    0xc3e6064da1c2da72,
    0xc52a0c101cfa5389,
    0xd78eaf84a3fbc530,
    0x3781b9e2288b997e,
    0x73c2f6dea83d05c4,
    0x04228e364c5b5ed7,
    0x9d7a3edf0da43911,
    0x8edcfeda24686756,
    0x5e7667a7b7a9b3a1,
    0x4c4f389fa143791d,
    0xb08bc1023da7cddc,
    0x7ab4be3ae529b1cc,
    0x754e6132dbe74ff9,
    0x71635442a839df45,
    0x2f6fb1643fbe52de,
    0x961e0a42cf7a8177,
    0xf3b45d83d89ef2ea,
    0xee3de4cf4a6e3e9b,
    0xcd6848542c3295e7,
    0xe4cee1664c78662f,
    0x9947548b474c68c4,
    0x25d73777a5ed8b0b,
    0x00c915b1d636b7fc,
    0x21c2ba75d9b0d2da,
    0x5f6b5dcf608a64a1,
    0xdcf333255ff9570c,
    0x633b922418ced4ee,
    0xc136dde0b004b34a,
    0x58cc83b05d4b2f5a,
    0x5eb424dda28e42d2,
    0x62df47369739cd98,
    0xb4e0b42485e4ce17,
    0x16e1f0c1f9a8d1e7,
    0x8ec3916707560ebf,
    0x62ba6e2df2cc9db3,
    0xcbf9f4ff77d83a16,
    0x78d9d7d07d2bbcc4,
    0xef554ce1e02c41f4,
    0x8d7581127eccf94d,
    0xa9b53336cb3c8a05,
    0x38c42c0bf45c4f91,
    0x640893cdf4488863,
    0x80ec34bc575ea568,
    0x39f324f5b48eaa40,
    0xe9d9ed1f8eff527f,
    0x9224fc058cc5a214,
    0xbaba00b04cfe7741,
    0x309a9f120fcf52af,
    0xa558f3ec65626212,
    0x424bec8b7adabe2f,
    0x41622513a6aea433,
    0xb88da2d5324ca798,
    0xd287733b245528a4,
    0x9a44697e6d68aec3,
    0x7b1093be2f49bb28,
    0x50bbec632e3d8aad,
    0x6cd90723e1ea8283,
    0x897b9e7431b02bf3,
    0x219efdcb338a7047,
    0x3b0311f0a27c0656,
    0xdb17bf91c0db96e7,
    0x8cd4fd6b4e85a5b2,
    0xfab071054ba6409d,
    0x40d6fe831fa9dfd9,
    0xaf358debad7d791e,
    0xeb8d0e25a65e3e58,
    0xbbcbd3df14e08580,
    0x0cf751f27ecdab2b,
    0x2b4da14f2613d8f4,
];

/// `LDM_BUCKET_SIZE_LOG`: entries per bucket, before `adjust` raises it with the strategy.
const LDM_BUCKET_SIZE_LOG: u32 = 4;
/// `LDM_MIN_MATCH_LENGTH`: shorter matches belong to the ordinary matcher, not to LDM.
const LDM_MIN_MATCH_LENGTH: u32 = 64;
/// `LDM_HASH_RLOG`: the default split rate, in bits per split.
const LDM_HASH_RLOG: u32 = 7;
/// `LDM_BATCH_SIZE`: how many split points one pass of the rolling hash collects.
const LDM_BATCH_SIZE: usize = 64;
/// `HASH_READ_SIZE`: bytes the bucket hash reads at a split.
const HASH_READ_SIZE: usize = 8;

/// `ZSTD_HASHLOG_MIN` and `ZSTD_WINDOWLOG_ABSOLUTEMIN`, as in the reference.
const HASH_LOG_MIN: u32 = 6;
const WINDOW_LOG_ABSOLUTEMIN: u32 = 10;
const HASH_LOG_MAX: u32 = 30;
const LDM_BUCKETSIZELOG_MAX: u32 = 8;

/// The reference's `ldmParams_t`, after `ZSTD_ldm_adjustParameters` has filled it in.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct LdmParams {
    /// `ZSTD_c_windowLog`: the furthest a match may point back.
    pub(crate) window_log: u32,
    /// `ZSTD_c_ldmHashLog`: log2 of the number of buckets.
    pub(crate) hash_log: u32,
    /// `ZSTD_c_ldmHashRateLog`: bits per split point.
    pub(crate) hash_rate_log: u32,
    /// `ZSTD_c_ldmMinMatch`: the shortest match LDM will accept.
    pub(crate) min_match_length: u32,
    /// `ZSTD_c_ldmBucketSizeLog`: log2 of entries per bucket.
    pub(crate) bucket_size_log: u32,
}

impl LdmParams {
    /// The values `--long` starts from, before `adjust`.
    pub(crate) fn new(window_log: u32) -> Self {
        Self {
            window_log,
            hash_log: 0,
            hash_rate_log: 0,
            min_match_length: 0,
            bucket_size_log: 0,
        }
    }

    /// `ZSTD_ldm_adjustParameters`: derive the zero fields from the window and the strategy.
    ///
    /// `strategy` is the reference's numeric id (`ZSTD_fast` == 1 .. `ZSTD_btultra2` == 9), which
    /// is what decides both the split rate and the minimum length.
    pub(crate) fn adjust(&mut self, strategy: u8) {
        if self.hash_rate_log == 0 {
            if self.hash_log > 0 {
                if self.window_log > self.hash_log {
                    self.hash_rate_log = self.window_log - self.hash_log;
                }
            } else {
                // "mapping from [fast, rate7] to [btultra2, rate4]"
                self.hash_rate_log = LDM_HASH_RLOG - u32::from(strategy / 3);
            }
        }
        if self.hash_log == 0 {
            self.hash_log = if self.window_log <= self.hash_rate_log {
                HASH_LOG_MIN
            } else {
                (self.window_log - self.hash_rate_log).clamp(HASH_LOG_MIN, HASH_LOG_MAX)
            };
        }
        if self.min_match_length == 0 {
            // `ZSTD_btultra` and above halve it: the optimal parser can use shorter long matches.
            // The threshold is 8, not 7 - `btopt` is 7 and keeps the full length, which is what
            // `cParams->strategy >= ZSTD_btultra` says. Reading it as "any optimal parser" made
            // level 16's candidates 32 bytes long where the reference's are 64, and shifted the
            // frame by 331 bytes on an 8 MiB input.
            self.min_match_length = if strategy >= 8 {
                LDM_MIN_MATCH_LENGTH / 2
            } else {
                LDM_MIN_MATCH_LENGTH
            };
        }
        if self.bucket_size_log == 0 {
            self.bucket_size_log =
                u32::from(strategy).clamp(LDM_BUCKET_SIZE_LOG, LDM_BUCKETSIZELOG_MAX);
        }
        self.bucket_size_log = self.bucket_size_log.min(self.hash_log);
        self.window_log = self.window_log.max(WINDOW_LOG_ABSOLUTEMIN);
    }
}

/// `ldmRollingHashState_t`.
#[derive(Copy, Clone, Debug)]
pub(crate) struct GearHash {
    rolling: u64,
    stop_mask: u64,
}

impl GearHash {
    /// `ZSTD_ldm_gear_init`.
    pub(crate) fn new(params: &LdmParams) -> Self {
        let max_bits_in_mask = params.min_match_length.min(64);
        let hash_rate_log = params.hash_rate_log;
        let stop_mask = if hash_rate_log > 0 && hash_rate_log <= max_bits_in_mask {
            (((1u64) << hash_rate_log) - 1) << (max_bits_in_mask - hash_rate_log)
        } else {
            ((1u64) << hash_rate_log) - 1
        };
        Self {
            rolling: u64::MAX,
            stop_mask,
        }
    }

    /// `ZSTD_ldm_gear_reset`: feed `min_match_length` bytes without registering any split.
    pub(crate) fn reset(&mut self, data: &[u8]) {
        let mut hash = self.rolling;
        for &byte in data {
            hash = (hash << 1).wrapping_add(GEAR_TABLE[usize::from(byte)]);
        }
        self.rolling = hash;
    }

    /// `ZSTD_ldm_gear_feed`: collect up to [`LDM_BATCH_SIZE`] split points in `data`.
    ///
    /// Returns how many bytes were consumed and how many splits were written. Both are needed:
    /// the caller advances by the first and processes the second.
    pub(crate) fn feed(
        &mut self,
        data: &[u8],
        splits: &mut [usize; LDM_BATCH_SIZE],
    ) -> (usize, usize) {
        let mut hash = self.rolling;
        let mask = self.stop_mask;
        let mut n = 0usize;
        let mut num_splits = 0usize;
        while n < data.len() {
            hash = (hash << 1).wrapping_add(GEAR_TABLE[usize::from(data[n])]);
            n += 1;
            if hash & mask == 0 {
                splits[num_splits] = n;
                num_splits += 1;
                if num_splits == LDM_BATCH_SIZE {
                    break;
                }
            }
        }
        self.rolling = hash;
        (n, num_splits)
    }
}

/// One of the reference's `rawSeq`: literals, then a match at `offset`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawSeq {
    pub(crate) lit_length: u32,
    pub(crate) match_length: u32,
    pub(crate) offset: u32,
}

/// `RawSeqStore_t`: a job's long-match list, consumed one block at a time.
///
/// The reference's multithreaded layout generates the LDM sequences for a whole *job* on a serial
/// thread and hands the same store to `ZSTD_ldm_blockCompress` for every block of that job.
/// `maybeSplitSequence` truncates a sequence that crosses the block's end and leaves the rest for
/// the next block, so the store's position and the current sequence's lengths are mutable state.
pub(crate) struct RawSeqStore {
    seqs: alloc::vec::Vec<RawSeq>,
    pos: usize,
}

impl RawSeqStore {
    pub(crate) fn new(seqs: alloc::vec::Vec<RawSeq>) -> Self {
        Self { seqs, pos: 0 }
    }

    /// Whether every sequence of the job has been handed to a block.
    ///
    /// `ZSTD_buildSeqStore` takes the LDM path only while `externSeqStore.pos < size`. Once the
    /// store is drained the reference calls the ordinary block compressor, with no
    /// `ZSTD_ldm_limitTableUpdate`/`ZSTD_ldm_fillFastTables` before it. Keeping the LDM fill on
    /// the drained blocks writes table entries the reference never writes: on a 1 MiB prefix and a
    /// 2 MiB source at level 1 the block after the last long match filled the slot with position
    /// 1 048 498, and that changed the chosen offset from 1200 to 621.
    pub(crate) fn is_exhausted(&self) -> bool {
        self.pos >= self.seqs.len()
    }

    /// `maybeSplitSequence` + `ZSTD_ldm_skipSequences`, for one block.
    ///
    /// Returns the sequences this block can take, in block-relative coordinates. A sequence that
    /// does not fit is cut at the block's end; when less than `min_match` would remain it becomes
    /// literals and its tail is folded into the next sequence, exactly as the reference does.
    pub(crate) fn take_block(
        &mut self,
        block_len: usize,
        min_match: usize,
    ) -> alloc::vec::Vec<RawSeq> {
        let mut out = alloc::vec::Vec::new();
        let mut consumed = 0usize;
        while consumed < block_len && self.pos < self.seqs.len() {
            let sequence = self.seqs[self.pos];
            let span = sequence.lit_length as usize + sequence.match_length as usize;
            let remaining = block_len - consumed;
            if remaining >= span {
                self.pos += 1;
                out.push(sequence);
                consumed += span;
                continue;
            }
            let mut partial = sequence;
            if remaining <= sequence.lit_length as usize {
                partial.offset = 0;
            } else {
                partial.match_length = (remaining - sequence.lit_length as usize) as u32;
                if (partial.match_length as usize) < min_match {
                    partial.offset = 0;
                }
            }
            self.skip_sequences(remaining, min_match);
            if partial.offset != 0 {
                out.push(partial);
            }
            break;
        }
        out
    }

    /// `ZSTD_ldm_skipSequences`: drop `src_size` bytes from the front of the store, mutating the
    /// sequence it lands in and folding a too-short remainder into its successor.
    fn skip_sequences(&mut self, mut src_size: usize, min_match: usize) {
        while src_size > 0 && self.pos < self.seqs.len() {
            let seq = &mut self.seqs[self.pos];
            if src_size <= seq.lit_length as usize {
                seq.lit_length -= src_size as u32;
                return;
            }
            src_size -= seq.lit_length as usize;
            seq.lit_length = 0;
            if src_size < seq.match_length as usize {
                seq.match_length -= src_size as u32;
                if (seq.match_length as usize) < min_match {
                    if self.pos + 1 < self.seqs.len() {
                        let tail = self.seqs[self.pos].match_length;
                        self.seqs[self.pos + 1].lit_length += tail;
                    }
                    self.pos += 1;
                }
                return;
            }
            src_size -= seq.match_length as usize;
            seq.match_length = 0;
            self.pos += 1;
        }
    }
}

/// `ldmEntry_t`: where a `minMatchLength`-byte string starts, plus the top half of its XXH64.
#[derive(Copy, Clone, Default, Debug)]
struct LdmEntry {
    offset: u32,
    checksum: u32,
}

/// The state `ZSTD_ldm_generateSequences` keeps across blocks: the bucket table, the per-bucket
/// insertion offsets, and the scratch arrays for one pass of the rolling hash.
pub(crate) struct LdmState {
    pub(crate) params: LdmParams,
    table: alloc::vec::Vec<LdmEntry>,
    bucket_offsets: alloc::vec::Vec<u8>,
    splits: [usize; LDM_BATCH_SIZE],
    /// `ldmState->window.dictLimit`, in absolute frame positions: the lowest index a candidate
    /// may have. Without a dictionary it follows `chunkEnd - maxDist`; with one it stays at the
    /// dictionary's first byte for as long as the whole dictionary is in reach of the chunk end.
    dict_limit: usize,
    /// `ldmState->loadedDictEnd`: the dictionary's end, or zero once it has fallen out of the
    /// window. `ZSTD_window_enforceMaxDist` is what moves both this and `dict_limit`.
    loaded_dict_end: usize,
}

impl LdmState {
    pub(crate) fn new(params: LdmParams) -> Self {
        let h_bits = params.hash_log - params.bucket_size_log;
        Self {
            table: alloc::vec![LdmEntry::default(); 1usize << params.hash_log],
            bucket_offsets: alloc::vec![0u8; 1usize << h_bits],
            splits: [0; LDM_BATCH_SIZE],
            dict_limit: crate::encoding::match_generator::WINDOW_START_INDEX,
            loaded_dict_end: 0,
            params,
        }
    }

    /// `ZSTD_ldm_insertEntry`: store at the bucket's next slot and advance its cursor.
    fn insert(&mut self, hash: usize, entry: LdmEntry) {
        let bucket_log = self.params.bucket_size_log;
        let slot = self.bucket_offsets[hash] as usize;
        self.table[(hash << bucket_log) + slot] = entry;
        self.bucket_offsets[hash] = ((slot + 1) & ((1usize << bucket_log) - 1)) as u8;
    }

    fn bucket(&self, hash: usize) -> &[LdmEntry] {
        let start = hash << self.params.bucket_size_log;
        &self.table[start..start + (1usize << self.params.bucket_size_log)]
    }

    /// `ZSTD_ldm_fillHashTable`: index a dictionary's positions without searching them.
    ///
    /// The reference calls this from `ZSTD_loadDictionaryContent` when LDM is on, before the
    /// dictionary is handed to the block compressor. Without it the first block's long-match
    /// search starts from an empty table, and on `--patch-from` the prefix buys nothing: at level 1
    /// on 1 MiB the reference's first block was one long match into the prefix (28 bytes) while
    /// this port's was 14 779 bytes. The level's own hash table is filled elsewhere; this is the
    /// LDM half.
    ///
    /// `start..end` index `window`; `base` is the absolute position of `window[0]`, the same two
    /// coordinates [`Self::generate`] uses.
    pub(crate) fn fill_hash_table(&mut self, window: &[u8], base: usize, start: usize, end: usize) {
        let min_match = self.params.min_match_length as usize;
        // `ls->loadedDictEnd = iend - base;` and the window's `dictLimit` is the first byte of the
        // dictionary. Both are absolute, like every offset in the table.
        self.dict_limit = base + start;
        self.loaded_dict_end = base + end;
        let mut hash_state = GearHash::new(&self.params);
        let mut ip = start;
        while ip < end {
            let (hashed, num_splits) = hash_state.feed(&window[ip..end], &mut self.splits);
            for n in 0..num_splits {
                let split = self.splits[n];
                // `if (ip + splits[n] >= istart + minMatchLength)`: the first match worth
                // registering begins at the dictionary's first byte.
                if ip + split >= start + min_match {
                    let split = ip + split - min_match;
                    let (hash, checksum) = self.hash_at(window, split);
                    self.insert(
                        hash,
                        LdmEntry {
                            offset: (base + split) as u32,
                            checksum,
                        },
                    );
                }
            }
            ip += hashed;
        }
    }

    /// `ZSTD_ldm_generateSequences` for one block, without a dictionary.
    ///
    /// `window` is the whole matched region so far and `block_start` is where this block begins, so
    /// offsets are distances inside `window` - the same frame of reference the reference uses with
    /// `window.base`. Entries from earlier blocks stay in the table, which is what makes the match
    /// reach further back than the level's window.
    pub(crate) fn generate(
        &mut self,
        window: &[u8],
        base: usize,
        block_start: usize,
        block_end: usize,
    ) -> alloc::vec::Vec<RawSeq> {
        self.generate_chunk(window, base, block_start, block_end)
    }

    /// `ZSTD_ldm_generateSequences` over a whole **job**, in `1 << 20`-byte chunks.
    ///
    /// The reference's wrapper is not a formality: it calls the finder once per 1 MiB chunk and
    /// carries the trailing literals of a chunk into the first sequence of the next one. The
    /// rolling hash restarts at every chunk, so the split points after a boundary differ from a
    /// single pass - and in the multithreaded layout this is the call the serial LDM thread makes
    /// over the whole job, before the block compressor sees any of it. A 2 MiB job has two chunks;
    /// a 128 KiB single-threaded block has one, which is why the single-threaded frames are
    /// unchanged by this.
    pub(crate) fn generate_job(
        &mut self,
        window: &[u8],
        base: usize,
        start: usize,
        end: usize,
    ) -> alloc::vec::Vec<RawSeq> {
        const MAX_CHUNK_SIZE: usize = 1 << 20;
        let mut out = alloc::vec::Vec::new();
        let mut leftover = 0u32;
        let mut chunk_start = start;
        while chunk_start < end {
            let chunk_end = (chunk_start + MAX_CHUNK_SIZE).min(end);
            let chunk_len = chunk_end - chunk_start;
            let mut seqs = self.generate_chunk(window, base, chunk_start, chunk_end);
            let consumed: usize = seqs
                .iter()
                .map(|seq| seq.lit_length as usize + seq.match_length as usize)
                .sum();
            // The reference's leftover accounting: trailing literals are prepended to the next
            // chunk's first sequence, or accumulated when a chunk has none.
            if !seqs.is_empty() {
                seqs[0].lit_length += leftover;
                leftover = (chunk_len - consumed) as u32;
                out.append(&mut seqs);
            } else {
                leftover += chunk_len as u32;
            }
            chunk_start = chunk_end;
        }
        out
    }

    /// `ZSTD_ldm_generateSequences_internal` for one chunk.
    fn generate_chunk(
        &mut self,
        window: &[u8],
        base: usize,
        block_start: usize,
        block_end: usize,
    ) -> alloc::vec::Vec<RawSeq> {
        let mut out = alloc::vec::Vec::new();
        let min_match = self.params.min_match_length as usize;
        if block_end.saturating_sub(block_start) < min_match {
            return out;
        }
        let mut hash_state = GearHash::new(&self.params);
        let mut ip = block_start;
        hash_state.reset(&window[ip..ip + min_match]);
        ip += min_match;
        let ilimit = block_end.saturating_sub(HASH_READ_SIZE);
        let mut anchor = block_start;

        while ip < ilimit {
            let (hashed, num_splits) = hash_state.feed(&window[ip..ilimit], &mut self.splits);
            // First pass: hash each split and remember its bucket, so the lookups below can be
            // separated from the hashing - the reference prefetches the bucket in between.
            let mut pending: alloc::vec::Vec<(usize, usize, u32)> = alloc::vec::Vec::new();
            for &split in &self.splits[..num_splits] {
                let split = ip + split - min_match;
                let (hash, checksum) = self.hash_at(window, split);
                pending.push((split, hash, checksum));
            }

            for (split, hash, checksum) in pending {
                let new_entry = LdmEntry {
                    // Absolute in the frame, not in `window`: the mirror is trimmed between
                    // blocks, and an entry stored as a slice index would change meaning.
                    offset: (base + split) as u32,
                    checksum,
                };
                // A split that would overlap the previous sequence is only registered.
                if split < anchor {
                    self.insert(hash, new_entry);
                    continue;
                }
                let mut best: Option<(usize, usize, LdmEntry)> = None;
                // `cur->offset <= lowestIndex` in the reference: an entry further back than the
                // window cannot be used, however good the match. Without this an LDM match may
                // point past the window the frame declares - `ZSTD_window_enforceMaxDist` sets the
                // bound from `maxDist = 1 << windowLog` at the *end* of the chunk, which is why it
                // is computed from `block_end` and not from the position being searched.
                let max_dist = 1usize << self.params.window_log;
                // `ZSTD_ldm_generateSequences_internal` keeps `lowestIndex = dictLimit`, the
                // window's low limit in absolute frame positions, and skips a candidate with
                // `cur->offset <= lowestIndex`. `dictLimit` starts at `ZSTD_WINDOW_START_INDEX`,
                // so the frame's first byte - index 2 - is never an LDM source. Without that floor
                // the bound saturated to zero at the start of a frame and the first split became a
                // candidate: on the `ldm.rs` fixture the frame then differed from the reference at
                // byte 1 042 of 1 075.
                //
                // With a loaded dictionary the bound is *not* `chunkEnd - maxDist`: the reference's
                // `ZSTD_window_enforceMaxDist` leaves `dictLimit` at the dictionary's first byte
                // while the dictionary's end is still within one window of the chunk end. Using the
                // ordinary bound cut every prefix entry out of the 1 MiB `--patch-from` fixture:
                // the reference found a 1 000-byte match at offset 1 000 000 from the first byte,
                // and this port found nothing.
                let chunk_end = base + block_end;
                if self.loaded_dict_end != 0
                    && chunk_end.saturating_sub(self.loaded_dict_end) > max_dist
                {
                    self.dict_limit = chunk_end.saturating_sub(max_dist);
                    self.loaded_dict_end = 0;
                }
                let lowest_index = if self.loaded_dict_end != 0 {
                    self.dict_limit
                } else {
                    chunk_end
                        .saturating_sub(max_dist)
                        .max(crate::encoding::match_generator::WINDOW_START_INDEX)
                };
                // The same bound in `window` coordinates, which is what the byte comparisons use.
                let low_limit = lowest_index.saturating_sub(base);
                for &entry in self.bucket(hash) {
                    if entry.checksum != checksum
                        || entry.offset == 0
                        || entry.offset as usize <= lowest_index
                    {
                        continue;
                    }
                    let match_pos = entry.offset as usize - base;
                    let forward = common_length(window, split, match_pos, block_end);
                    if forward < min_match {
                        continue;
                    }
                    let backward = backwards_length(window, split, anchor, match_pos, low_limit);
                    let total = forward + backward;
                    if best
                        .map(|(best_total, _, _)| total > best_total)
                        .unwrap_or(true)
                    {
                        best = Some((total, forward, entry));
                    }
                }
                let Some((_total, forward, entry)) = best else {
                    self.insert(hash, new_entry);
                    continue;
                };
                let match_pos = entry.offset as usize - base;
                // The reference bounds the backward match by `lowPrefixPtr = base + dictLimit`, the
                // window's low limit - not by `anchor`. That is what `ZSTD_window_enforceMaxDist`
                // sets, and it is what stops a long match from being extended back past the window:
                // on the 512 KiB case at level 9 the reference stops 177 bytes back while going to
                // `anchor` would reach 62 321 bytes back, because the bytes happen to repeat.
                let backward = backwards_length(window, split, anchor, match_pos, low_limit);
                out.push(RawSeq {
                    lit_length: (split - backward - anchor) as u32,
                    match_length: (forward + backward) as u32,
                    offset: (split - match_pos) as u32,
                });
                self.insert(hash, new_entry);
                anchor = split + forward;
                // A match that runs past what this pass hashed is a repeating pattern; skipping it
                // is the reference's 20x speedup on runs of one byte.
                if anchor > ip + hashed {
                    hash_state.reset(&window[anchor - min_match..anchor]);
                    ip = anchor - hashed;
                    break;
                }
            }
            ip += hashed;
        }
        out
    }

    /// `XXH64(split, minMatchLength, 0)`: the low `hBits` index the bucket and the high half the
    /// checksum, exactly as `ZSTD_ldm_generateSequences_internal` splits it.
    fn hash_at(&self, window: &[u8], split: usize) -> (usize, u32) {
        let min_match = self.params.min_match_length as usize;
        let mut hasher = crate::xxhash64::XxHash64::with_seed(0);
        hasher.write(&window[split..split + min_match]);
        let xxhash = hasher.finish();
        let h_bits = self.params.hash_log - self.params.bucket_size_log;
        (
            (xxhash & ((1u64 << h_bits) - 1)) as usize,
            (xxhash >> 32) as u32,
        )
    }
}

/// `ZSTD_count`: bytes equal at `a` and `b`, not past `end`.
fn common_length(window: &[u8], a: usize, b: usize, end: usize) -> usize {
    let mut len = 0;
    while a + len < end && b + len < end && window[a + len] == window[b + len] {
        len += 1;
    }
    len
}

/// `ZSTD_ldm_countBackwardsMatch`: bytes equal before `a` and `b`, not before `anchor`/`base`.
fn backwards_length(window: &[u8], a: usize, anchor: usize, b: usize, base: usize) -> usize {
    let mut len = 0;
    // The reference walks the pointers down, so the bound is tested against the current position,
    // not the original one: `a - len > anchor`, not `a > anchor`.
    while a > anchor + len && b > base + len && window[a - 1 - len] == window[b - 1 - len] {
        len += 1;
    }
    len
}

/// Print the raw LDM sequences block by block, for diffing against a harness linked with the
/// reference's `libzstd.a` that calls `ZSTD_ldm_generateSequences` with the same parameters.
///
/// Under `instrumentation` for the same reason `seqdump` is: the only way to tell a search that
/// finds different matches from one that finds the same matches and codes them differently is to
/// put both streams side by side.
#[cfg(feature = "instrumentation")]
pub fn print_block_sequences(data: &[u8], window_log: u32, level: i32, block_size: usize) {
    let parameters = crate::encoding::parameters::CompressionParameters::for_size(
        crate::encoding::CompressionLevel::numeric(level),
        Some(data.len() as u64),
    );
    let mut params = LdmParams::new(window_log);
    params.adjust(parameters.strategy.reference_id());
    let mut state = LdmState::new(params);
    let mut pos = 0;
    while pos < data.len() {
        let take = block_size.min(data.len() - pos);
        let seqs = state.generate(data, 0, pos, pos + take);
        std::println!("BLOCK at {pos} size {take} seqs {}", seqs.len());
        let mut at = pos;
        for seq in &seqs {
            std::println!(
                "  lit={} ml={} off={}  -> lit_end={} match_end={}",
                seq.lit_length,
                seq.match_length,
                seq.offset,
                at + seq.lit_length as usize,
                at + seq.lit_length as usize + seq.match_length as usize,
            );
            at += seq.lit_length as usize + seq.match_length as usize;
        }
        pos += take;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    /// Deadline wrapper for a mutation that turns a progress loop into a spin. A timeout exits
    /// the test process instead of hanging the suite until cargo-mutants' 300 s cap.
    fn with_deadline<T, F>(what: &'static str, seconds: u64, f: F) -> T
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(std::time::Duration::from_secs(seconds)) {
            Ok(Ok(value)) => value,
            Ok(Err(payload)) => std::panic::resume_unwind(payload),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                std::eprintln!("{what}: did not finish within {seconds} s (deadline)");
                std::process::exit(101);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("{}: worker thread did not send a result", what)
            }
        }
    }

    /// The same input as the reference harness: `state = state * 1103515245 + 12345`,
    /// `byte = (state >> 16) & 0xff`, from `state = 12345`.
    fn lcg_input(len: usize) -> Vec<u8> {
        let mut state: u32 = 12345;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            out.push(((state >> 16) & 0xff) as u8);
        }
        out
    }

    /// Split points must be the reference's, not merely plausible ones. The expected values come
    /// from a harness that calls the reference's own `ZSTD_ldm_gear_reset` and `ZSTD_ldm_gear_feed`
    /// on this input with the parameters level 3 gets from `--long=18`; a single wrong word in
    /// `GEAR_TABLE` or a wrong shift in `stop_mask` moves every one of them.
    #[test]
    fn gear_splits_match_the_reference() {
        with_deadline("gear_splits_match_the_reference", 90, || {
            let data = lcg_input(4096);
            let mut params = LdmParams {
                window_log: 18,
                hash_log: 11,
                hash_rate_log: 7,
                min_match_length: 64,
                bucket_size_log: 4,
            };
            // `adjust` must leave these alone: they are what it would derive.
            params.adjust(2);
            assert_eq!(
                LdmParams {
                    window_log: 18,
                    hash_log: 11,
                    hash_rate_log: 7,
                    min_match_length: 64,
                    bucket_size_log: 4,
                },
                params
            );

            let mut hash = GearHash::new(&params);
            hash.reset(&data[..params.min_match_length as usize]);
            let mut splits = [0usize; LDM_BATCH_SIZE];
            let mut pos = params.min_match_length as usize;
            let mut collected: Vec<usize> = Vec::new();
            while pos < data.len() {
                let (hashed, count) = hash.feed(&data[pos..], &mut splits);
                for &split in &splits[..count] {
                    collected.push(pos + split);
                }
                if hashed == 0 {
                    break;
                }
                pos += hashed;
            }

            assert_eq!(32, collected.len(), "split count");
            assert_eq!(
                vec![
                    708, 712, 995, 1028, 1113, 1141, 1167, 1204, 1522, 1688, 1790, 1850, 2071,
                    2098, 2290, 2434
                ],
                collected[..16].to_vec()
            );
        });
    }

    #[test]
    fn debt_gear_reset_affects_the_first_feed_batch() {
        with_deadline("debt_gear_reset_affects_the_first_feed_batch", 90, || {
            let p = params(10, 6, 1, 8, 2);
            let prefix = [68u8, 32, 130, 60, 253, 230, 241, 194];
            let data = [
                107u8, 48, 249, 14, 199, 221, 1, 228, 136, 117, 52, 162, 15, 11, 13, 4, 195, 110,
                216, 14,
            ];
            let mut hash = GearHash::new(&p);
            hash.reset(&prefix);
            let mut splits = [0usize; LDM_BATCH_SIZE];
            let (hashed, count) = hash.feed(&data, &mut splits);
            assert_eq!((20, 11), (hashed, count));
            assert_eq!(
                vec![3, 4, 6, 7, 8, 13, 14, 17, 18, 19, 20],
                splits[..count].to_vec()
            );

            // Without reset the rolling state starts at u64::MAX and the first split differs.
            let mut hash = GearHash::new(&p);
            let mut splits = [0usize; LDM_BATCH_SIZE];
            let (hashed, count) = hash.feed(&data, &mut splits);
            assert_eq!((20, 10), (hashed, count));
            assert_eq!(1, splits[0]);
        });
    }

    /// The same 16 KiB input as the reference harness: 512 bytes of LCG, then each byte copied
    /// from 512 back with bit 6 flipped for the first eight bytes of every 4096.
    fn repeating_input(n: usize) -> Vec<u8> {
        let mut state: u32 = 999;
        let mut out = vec![0u8; n];
        for i in 0..n {
            if i < 512 {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                out[i] = ((state >> 16) & 0xff) as u8;
            } else {
                let flip = if i % 4096 < 8 { 0x40 } else { 0x00 };
                out[i] = out[i - 512] ^ flip;
            }
        }
        out
    }

    /// Sequences must be the reference's own, from `ZSTD_ldm_generateSequences` in a harness linked
    /// against `libzstd.a`. The offsets are the interesting part: 512 for the near repeats and
    /// 8192 once the whole 8 KiB period lines up, which is well outside the level's 256 KiB
    /// window only in the larger cases but already beyond what a 512-byte matcher would find.
    #[test]
    fn sequences_match_the_reference() {
        with_deadline("sequences_match_the_reference", 90, || {
            // The two reserved bytes every frame carries in front of its window: positions below
            // `WINDOW_START_INDEX` are not data, and the LDM's low bound starts there. Without them
            // this call describes a frame shape the compressor never produces.
            let mut data = alloc::vec![0u8; crate::encoding::match_generator::WINDOW_START_INDEX];
            data.extend_from_slice(&repeating_input(16384));
            let params = LdmParams {
                window_log: 18,
                hash_log: 11,
                hash_rate_log: 7,
                min_match_length: 64,
                bucket_size_log: 4,
            };
            let mut state = LdmState::new(params);
            let seqs = state.generate(
                &data,
                0,
                crate::encoding::match_generator::WINDOW_START_INDEX,
                data.len(),
            );

            let got: Vec<(u32, u32, u32)> = seqs
                .iter()
                .map(|s| (s.lit_length, s.match_length, s.offset))
                .collect();
            assert_eq!(vec![(512, 3584, 512), (8, 4088, 512), (0, 8192, 8192)], got);
        });
    }

    /// A loaded prefix is indexed, and its start stays reachable for the whole first block.
    ///
    /// `ZSTD_loadDictionaryContent` calls `ZSTD_ldm_fillHashTable` when LDM is on. Without the
    /// fill the table is empty on the first block and a `--patch-from` prefix buys nothing - on
    /// the 1 MiB level-1 fixture the frame was 19 813 bytes against the reference's 135. The
    /// second half is `ZSTD_ldm_generateSequences`' window state: `loadedDictEnd` keeps
    /// `lowestIndex` at the dictionary's first byte, not at `chunkEnd - maxDist`, while the
    /// dictionary's end is still within one window of the block end.
    #[test]
    fn a_filled_dictionary_is_reachable_from_the_first_block() {
        with_deadline(
            "a_filled_dictionary_is_reachable_from_the_first_block",
            90,
            || {
                const PREFIX: usize = 8192;
                let mut data =
                    alloc::vec![0u8; crate::encoding::match_generator::WINDOW_START_INDEX];
                data.extend_from_slice(&lcg_input(PREFIX));
                let mut state = LdmState::new(LdmParams {
                    window_log: 13,
                    hash_log: 10,
                    hash_rate_log: 4,
                    min_match_length: 64,
                    bucket_size_log: 4,
                });
                state.fill_hash_table(
                    &data,
                    0,
                    crate::encoding::match_generator::WINDOW_START_INDEX,
                    data.len(),
                );

                // The table holds the dictionary's split points, each in its own bucket with the key's
                // checksum. `ZSTD_ldm_fillHashTable` indexes only the rolling hash's splits, not every
                // offset, so the test reads back a position the fill actually produced.
                let indexed = state
                    .table
                    .iter()
                    .find(|entry| entry.offset != 0)
                    .expect("the dictionary's split points must be indexed");
                let split = indexed.offset as usize;
                let (hash, checksum) = state.hash_at(&data, split);
                assert_eq!(checksum, indexed.checksum);
                assert!(
                    state
                        .bucket(hash)
                        .iter()
                        .any(|entry| entry.offset as usize == split && entry.checksum == checksum),
                    "position {} was not indexed",
                    split
                );
                assert_eq!(
                    crate::encoding::match_generator::WINDOW_START_INDEX,
                    state.dict_limit
                );
                assert_eq!(data.len(), state.loaded_dict_end);

                // A block that repeats the prefix's first 1024 bytes. Its key only exists there, so an
                // empty table (or a `chunkEnd - maxDist` bound, which would cut the prefix out) produces
                // no sequence at all.
                let source: Vec<u8> =
                    data[crate::encoding::match_generator::WINDOW_START_INDEX..][..1024].to_vec();
                let block_start = data.len();
                data.extend_from_slice(&source);
                let seqs = state.generate(&data, 0, block_start, data.len());
                assert_eq!(
                    vec![(0, 1024, PREFIX as u32)],
                    seqs.iter()
                        .map(|sequence| {
                            (sequence.lit_length, sequence.match_length, sequence.offset)
                        })
                        .collect::<Vec<_>>(),
                    "the prefix match must start at the block's first byte, not after a literal"
                );
            },
        );
    }

    /// `ZSTD_ldm_adjustParameters` on the rows `--long` actually starts from: the split rate comes
    /// from the strategy, the minimum length halves at `btultra` and above.
    #[test]
    fn parameters_follow_the_reference() {
        with_deadline("parameters_follow_the_reference", 90, || {
            let mut dfast = LdmParams::new(18);
            dfast.adjust(2);
            assert_eq!(7, dfast.hash_rate_log);
            assert_eq!(11, dfast.hash_log);
            assert_eq!(64, dfast.min_match_length);
            assert_eq!(4, dfast.bucket_size_log);

            let mut btultra2 = LdmParams::new(27);
            btultra2.adjust(9);
            // 7 - 9/3 = 4
            assert_eq!(4, btultra2.hash_rate_log);
            assert_eq!(23, btultra2.hash_log);
            assert_eq!(32, btultra2.min_match_length);
            assert_eq!(8, btultra2.bucket_size_log);
        });
    }

    // ---------------------------------------------------------------------------------------
    // Debt tests for the surviving mutants of `ZSTD-2.2` (ldm.rs). Each case below pins a
    // boundary or a state transition that the earlier frame-level tests did not reach.
    // ---------------------------------------------------------------------------------------

    fn seq(lit_length: u32, match_length: u32, offset: u32) -> RawSeq {
        RawSeq {
            lit_length,
            match_length,
            offset,
        }
    }

    fn store_state(store: &RawSeqStore) -> (usize, Vec<RawSeq>) {
        (store.pos, store.seqs.clone())
    }

    fn params(
        window_log: u32,
        hash_log: u32,
        hash_rate_log: u32,
        min_match_length: u32,
        bucket_size_log: u32,
    ) -> LdmParams {
        LdmParams {
            window_log,
            hash_log,
            hash_rate_log,
            min_match_length,
            bucket_size_log,
        }
    }

    #[test]
    fn debt_adjust_derives_each_zero_field_and_keeps_given_ones() {
        with_deadline(
            "debt_adjust_derives_each_zero_field_and_keeps_given_ones",
            90,
            || {
                let adjusted = |initial: LdmParams, strategy: u8| {
                    let mut p = initial;
                    p.adjust(strategy);
                    p
                };

                // Every strategy id: the rate comes from `7 - strategy / 3`, the minimum halves at 8,
                // the bucket log clamps strategy into 4..8.
                for (strategy, rate, min_match, bucket) in [
                    (1u8, 7u32, 64u32, 4u32),
                    (2, 7, 64, 4),
                    (3, 6, 64, 4),
                    (4, 6, 64, 4),
                    (5, 6, 64, 5),
                    (6, 5, 64, 6),
                    (7, 5, 64, 7),
                    (8, 5, 32, 8),
                    (9, 4, 32, 8),
                ] {
                    let p = adjusted(LdmParams::new(18), strategy);
                    assert_eq!(
                        params(18, 18 - rate, rate, min_match, bucket.min(18 - rate)),
                        p,
                        "strategy {strategy}"
                    );
                }

                // A given hash rate is kept, even when it differs from the derived one.
                assert_eq!(
                    params(18, 11, 5, 64, 4),
                    adjusted(params(18, 11, 5, 64, 4), 2)
                );
                // A given hash log picks the rate from the window, and is not replaced afterwards.
                assert_eq!(
                    params(18, 4, 14, 64, 4),
                    adjusted(params(18, 4, 0, 64, 4), 2)
                );
                // A given rate and no hash log derives the hash log from the window minus the rate.
                assert_eq!(
                    params(18, 13, 5, 64, 4),
                    adjusted(params(18, 0, 5, 64, 4), 2)
                );
                // `window_log <= hash_rate_log` uses the floor hash log, then the window floor is applied.
                assert_eq!(params(10, 6, 7, 64, 4), adjusted(params(5, 0, 7, 64, 4), 2));
                // Given minimum and bucket values are preserved.
                assert_eq!(
                    params(18, 11, 7, 40, 3),
                    adjusted(params(18, 11, 7, 40, 3), 2)
                );
                // Bucket log is capped by the hash log.
                assert_eq!(
                    params(18, 5, 7, 64, 4),
                    adjusted(params(18, 5, 7, 64, 4), 2)
                );
                // Bit-identical result with a zero hash rate and a hash log wider than the window.
                assert_eq!(
                    params(18, 11, 7, 64, 4),
                    adjusted(params(18, 11, 0, 64, 4), 2)
                );
                assert_eq!(
                    params(30, 30, 0, 64, 4),
                    adjusted(params(30, 30, 0, 64, 4), 2)
                );
            },
        );
    }

    #[test]
    fn debt_raw_seq_store_is_exhausted_tracks_pos() {
        with_deadline("debt_raw_seq_store_is_exhausted_tracks_pos", 90, || {
            assert!(RawSeqStore::new(Vec::new()).is_exhausted());
            let mut store = RawSeqStore::new(vec![seq(1, 2, 3)]);
            assert!(!store.is_exhausted());
            let taken = store.take_block(10, 1);
            assert_eq!(vec![seq(1, 2, 3)], taken);
            assert!(store.is_exhausted());
            // A store drained exactly at pos == len is exhausted, not one past the end.
            let mut two = RawSeqStore::new(vec![seq(0, 1, 1), seq(0, 1, 2)]);
            assert!(!two.is_exhausted());
            assert_eq!(vec![seq(0, 1, 1)], two.take_block(1, 1));
            assert!(!two.is_exhausted());
            assert_eq!(vec![seq(0, 1, 2)], two.take_block(1, 1));
            assert!(two.is_exhausted());
            assert_eq!(2, two.pos);
        });
    }

    #[test]
    fn debt_skip_sequences_golden() {
        with_deadline("debt_skip_sequences_golden", 90, || {
            // Empty store and zero skip are no-ops.
            let mut empty = RawSeqStore::new(Vec::new());
            empty.skip_sequences(5, 4);
            assert_eq!((0, vec![]), store_state(&empty));

            let mut untouched = RawSeqStore::new(vec![seq(10, 20, 5)]);
            untouched.skip_sequences(0, 4);
            assert_eq!((0, vec![seq(10, 20, 5)]), store_state(&untouched));

            // Skip strictly inside the literals.
            let mut inside_lit = RawSeqStore::new(vec![seq(10, 20, 5)]);
            inside_lit.skip_sequences(3, 4);
            assert_eq!((0, vec![seq(7, 20, 5)]), store_state(&inside_lit));

            // Skip exactly the literals of a sequence whose match is long enough to keep the position.
            let mut exact_lit = RawSeqStore::new(vec![seq(10, 20, 5)]);
            exact_lit.skip_sequences(10, 4);
            assert_eq!((0, vec![seq(0, 20, 5)]), store_state(&exact_lit));

            // Equality with a zero match advances: this distinguishes `<=` from `<` at the literal edge.
            let mut exact_lit_zero_match = RawSeqStore::new(vec![seq(10, 0, 5)]);
            exact_lit_zero_match.skip_sequences(10, 4);
            assert_eq!((0, vec![seq(0, 0, 5)]), store_state(&exact_lit_zero_match));

            // Skip inside a match, leaving more than min_match.
            let mut inside_match = RawSeqStore::new(vec![seq(10, 20, 5)]);
            inside_match.skip_sequences(15, 4);
            assert_eq!((0, vec![seq(0, 15, 5)]), store_state(&inside_match));

            // Skip inside a match, leaving less than min_match: the position advances, no successor.
            let mut short_match = RawSeqStore::new(vec![seq(10, 20, 5)]);
            short_match.skip_sequences(25, 10);
            assert_eq!((1, vec![seq(0, 5, 5)]), store_state(&short_match));

            // The too-short tail is folded into the successor's literals.
            let mut fold = RawSeqStore::new(vec![seq(0, 10, 5), seq(3, 7, 2)]);
            fold.skip_sequences(7, 8);
            assert_eq!((1, vec![seq(0, 3, 5), seq(6, 7, 2)]), store_state(&fold));

            // A single sequence left after folding, with pos + 1 == len: no successor to fold into.
            let mut fold_last = RawSeqStore::new(vec![seq(10, 20, 5), seq(0, 10, 2)]);
            fold_last.skip_sequences(37, 8);
            assert_eq!(
                (2, vec![seq(0, 0, 5), seq(0, 3, 2)]),
                store_state(&fold_last)
            );

            // Skipping whole sequences and stopping exactly on a sequence boundary.
            let mut whole = RawSeqStore::new(vec![seq(3, 5, 7), seq(2, 4, 9), seq(1, 10, 11)]);
            whole.skip_sequences(14, 4);
            assert_eq!(
                (2, vec![seq(0, 0, 7), seq(0, 0, 9), seq(1, 10, 11)]),
                store_state(&whole)
            );

            // A skip past the end drains the store.
            let mut drained = RawSeqStore::new(vec![seq(3, 5, 7), seq(2, 4, 9)]);
            drained.skip_sequences(100, 4);
            assert_eq!((2, vec![seq(0, 0, 7), seq(0, 0, 9)]), store_state(&drained));

            // A skip that crosses one match and lands inside the next literal.
            let mut cross = RawSeqStore::new(vec![seq(2, 5, 7), seq(10, 10, 9)]);
            cross.skip_sequences(10, 4);
            assert_eq!((1, vec![seq(0, 0, 7), seq(7, 10, 9)]), store_state(&cross));

            // match_length exactly min_match is not folded; min_match - 1 is.
            let mut at_min = RawSeqStore::new(vec![seq(0, 10, 5)]);
            at_min.skip_sequences(5, 5);
            assert_eq!((0, vec![seq(0, 5, 5)]), store_state(&at_min));

            let mut below_min = RawSeqStore::new(vec![seq(0, 10, 5)]);
            below_min.skip_sequences(6, 5);
            assert_eq!((1, vec![seq(0, 4, 5)]), store_state(&below_min));

            // Folding adds into a non-zero successor literal sum.
            let mut fold_add = RawSeqStore::new(vec![seq(0, 10, 5), seq(4, 7, 2)]);
            fold_add.skip_sequences(7, 8);
            assert_eq!(
                (1, vec![seq(0, 3, 5), seq(7, 7, 2)]),
                store_state(&fold_add)
            );

            // Skipping exactly a match's length advances to the next sequence.
            let mut exact_match = RawSeqStore::new(vec![seq(2, 5, 7), seq(3, 4, 9)]);
            exact_match.skip_sequences(7, 4);
            assert_eq!(
                (1, vec![seq(0, 0, 7), seq(3, 4, 9)]),
                store_state(&exact_match)
            );

            // At equality with min_match = 0, the match is consumed whole and pos advances.
            let mut equality_zero_min = RawSeqStore::new(vec![seq(0, 5, 7), seq(3, 4, 9)]);
            equality_zero_min.skip_sequences(5, 0);
            assert_eq!(
                (1, vec![seq(0, 0, 7), seq(3, 4, 9)]),
                store_state(&equality_zero_min)
            );
        });
    }

    #[test]
    fn debt_take_block_golden() {
        with_deadline("debt_take_block_golden", 90, || {
            // An exhausted store with a non-empty block does nothing.
            let mut exhausted = RawSeqStore::new(Vec::new());
            assert_eq!(Vec::<RawSeq>::new(), exhausted.take_block(10, 4));
            assert_eq!((0, vec![]), store_state(&exhausted));

            // A zero-length block with a zero-span sequence: `<` vs `<=` at the loop guard.
            let mut zero_block = RawSeqStore::new(vec![seq(0, 0, 0)]);
            assert_eq!(Vec::<RawSeq>::new(), zero_block.take_block(0, 4));
            assert_eq!((0, vec![seq(0, 0, 0)]), store_state(&zero_block));

            // Two complete sequences exactly fill the block.
            let mut full = RawSeqStore::new(vec![seq(10, 20, 5), seq(3, 7, 9)]);
            assert_eq!(vec![seq(10, 20, 5), seq(3, 7, 9)], full.take_block(40, 4));
            assert_eq!((2, vec![seq(10, 20, 5), seq(3, 7, 9)]), store_state(&full));
            assert!(full.is_exhausted());

            // `remaining >= span` at equality with a match shorter than min_match: the whole
            // sequence is still emitted, unlike the partial path which would drop the offset.
            let mut equality_short = RawSeqStore::new(vec![seq(10, 5, 5)]);
            assert_eq!(vec![seq(10, 5, 5)], equality_short.take_block(15, 10));
            assert_eq!((1, vec![seq(10, 5, 5)]), store_state(&equality_short));

            // The block ends inside the literals: the partial has offset zero and is not emitted.
            let mut in_lit = RawSeqStore::new(vec![seq(10, 20, 5), seq(5, 5, 7)]);
            assert_eq!(Vec::<RawSeq>::new(), in_lit.take_block(6, 4));
            assert_eq!((0, vec![seq(4, 20, 5), seq(5, 5, 7)]), store_state(&in_lit));

            // Exactly at the literal boundary with min_match = 0: still a literal-only partial.
            let mut at_lit = RawSeqStore::new(vec![seq(10, 20, 5)]);
            assert_eq!(Vec::<RawSeq>::new(), at_lit.take_block(10, 0));
            assert_eq!((0, vec![seq(0, 20, 5)]), store_state(&at_lit));

            // Partial match longer than min_match is emitted, truncated to the block's end.
            let mut partial = RawSeqStore::new(vec![seq(5, 20, 5)]);
            assert_eq!(vec![seq(5, 10, 5)], partial.take_block(15, 4));
            assert_eq!((0, vec![seq(0, 10, 5)]), store_state(&partial));

            // Partial match shorter than min_match is not emitted.
            let mut partial_short = RawSeqStore::new(vec![seq(10, 20, 5)]);
            assert_eq!(Vec::<RawSeq>::new(), partial_short.take_block(13, 4));
            assert_eq!((0, vec![seq(0, 17, 5)]), store_state(&partial_short));

            // Partial match exactly min_match is emitted.
            let mut partial_equal = RawSeqStore::new(vec![seq(5, 20, 5)]);
            assert_eq!(vec![seq(5, 4, 5)], partial_equal.take_block(9, 4));
            assert_eq!((0, vec![seq(0, 16, 5)]), store_state(&partial_equal));

            // One complete sequence then a partial whose match is too short.
            let mut multi = RawSeqStore::new(vec![seq(4, 6, 5), seq(8, 10, 9), seq(0, 5, 11)]);
            assert_eq!(vec![seq(4, 6, 5)], multi.take_block(20, 3));
            assert_eq!(
                (1, vec![seq(4, 6, 5), seq(0, 8, 9), seq(0, 5, 11)]),
                store_state(&multi)
            );

            // `consumed += span` must advance by the full span, not remain at zero.
            let mut consumed = RawSeqStore::new(vec![seq(5, 5, 5), seq(5, 5, 6), seq(5, 5, 7)]);
            assert_eq!(vec![seq(5, 5, 5)], consumed.take_block(10, 3));
            assert_eq!(
                (1, vec![seq(5, 5, 5), seq(5, 5, 6), seq(5, 5, 7)]),
                store_state(&consumed)
            );

            // `remaining` is block_len minus consumed after the first sequence.
            let mut remaining = RawSeqStore::new(vec![seq(2, 3, 5), seq(1, 30, 8)]);
            assert_eq!(
                vec![seq(2, 3, 5), seq(1, 4, 8)],
                remaining.take_block(10, 3)
            );
            assert_eq!(
                (1, vec![seq(2, 3, 5), seq(0, 26, 8)]),
                store_state(&remaining)
            );
        });
    }

    #[test]
    fn debt_common_length_golden() {
        with_deadline("debt_common_length_golden", 90, || {
            // mismatch immediately
            let w = [1u8, 2, 3, 4, 5, 6];
            assert_eq!(0, common_length(&w, 0, 3, 6));
            // a = 5, b = 1, period 4 by construction, end = 9: stops on a's bound at 4.
            let w: Vec<u8> = (0..12).map(|i| (i % 4) as u8).collect();
            assert_eq!(4, common_length(&w, 5, 1, 9));
            assert_eq!(4, common_length(&w, 1, 5, 9));
            // mismatch after a short run of 3
            let w = [1u8, 2, 3, 4, 1, 2, 3, 9];
            assert_eq!(3, common_length(&w, 0, 4, 8));
            // zero equal bytes when a == end
            assert_eq!(0, common_length(&w, 8, 0, 8));
        });
    }

    #[test]
    fn debt_backwards_length_golden() {
        with_deadline("debt_backwards_length_golden", 90, || {
            // mismatch right before both positions
            let mut w = vec![0u8; 24];
            w[4] = 1;
            w[9] = 2;
            assert_eq!(0, backwards_length(&w, 5, 2, 10, 1));

            // Run of 3 before a=8 and b=16, bounded by the first differing byte.
            let mut w = vec![0u8; 24];
            w[7] = 30;
            w[6] = 20;
            w[5] = 10;
            w[4] = 40;
            w[15] = 30;
            w[14] = 20;
            w[13] = 10;
            w[12] = 41;
            assert_eq!(3, backwards_length(&w, 8, 2, 16, 10));
            // The same on the b side.
            assert_eq!(0, backwards_length(&w, 16, 2, 8, 10));

            // Anchor stops the match at exactly 1: `a > anchor + len` boundary.
            let mut w = vec![0u8; 24];
            w[7] = 30;
            w[6] = 20;
            w[5] = 10;
            w[4] = 40;
            w[15] = 30;
            w[14] = 20;
            w[13] = 10;
            w[12] = 41;
            assert_eq!(1, backwards_length(&w, 8, 7, 16, 10));

            // Base stops the match at exactly 1: `b > base + len` boundary.
            assert_eq!(1, backwards_length(&w, 8, 2, 16, 15));

            // The b-side bound is independent: a's bound permits more than b's.
            assert_eq!(1, backwards_length(&w, 8, 1, 16, 15));
            // And the a-side bound independently.
            assert_eq!(1, backwards_length(&w, 8, 7, 16, 1));
        });
    }

    #[test]
    fn debt_hash_at_bucket_and_insert_golden() {
        with_deadline("debt_hash_at_bucket_and_insert_golden", 90, || {
            // Golden XXH64-derived split for a fixed slice: pins the byte range, the h-bits
            // mask and the high-half checksum independently of any candidate lookup.
            let data = lcg_input(128);
            let p = params(18, 12, 7, 8, 2);
            let state = LdmState::new(p);
            assert_eq!((972usize, 2_062_190_987u32), state.hash_at(&data, 3));

            // Bucket slice and cursor wrap.
            let p = params(18, 6, 7, 8, 2);
            let mut state = LdmState::new(p);
            assert_eq!(4, state.bucket(3).len());
            let e1 = LdmEntry {
                offset: 11,
                checksum: 22,
            };
            let e2 = LdmEntry {
                offset: 33,
                checksum: 44,
            };
            let e3 = LdmEntry {
                offset: 55,
                checksum: 66,
            };
            let e4 = LdmEntry {
                offset: 77,
                checksum: 88,
            };
            state.insert(3, e1);
            assert_eq!(1, state.bucket_offsets[3]);
            let slots = |state: &LdmState| -> Vec<(u32, u32)> {
                state
                    .bucket(3)
                    .iter()
                    .map(|e| (e.offset, e.checksum))
                    .collect()
            };
            let one = |e: LdmEntry| (e.offset, e.checksum);
            assert_eq!(
                one(e1),
                (state.table[3 << 2].offset, state.table[3 << 2].checksum)
            );
            assert_eq!(vec![one(e1), (0, 0), (0, 0), (0, 0)], slots(&state));
            state.insert(3, e2);
            state.insert(3, e3);
            assert_eq!(3, state.bucket_offsets[3]);
            state.insert(3, e4);
            assert_eq!(0, state.bucket_offsets[3]);
            assert_eq!(vec![one(e1), one(e2), one(e3), one(e4)], slots(&state));
            // A fifth insert overwrites the first slot.
            let e5 = LdmEntry {
                offset: 99,
                checksum: 111,
            };
            state.insert(3, e5);
            assert_eq!(1, state.bucket_offsets[3]);
            assert_eq!(vec![one(e5), one(e2), one(e3), one(e4)], slots(&state));
            assert_eq!(
                one(e5),
                (state.table[3 << 2].offset, state.table[3 << 2].checksum)
            );
        });
    }

    #[test]
    fn debt_fill_hash_table_golden() {
        with_deadline("debt_fill_hash_table_golden", 90, || {
            // Custom small minimum: splits are filtered by `ip + split >= start + min_match`.
            // Zeros with rate 3 split at 2 and 5; start 2 and min 8 filters both (7 < 10).
            let p = params(10, 8, 3, 8, 2);
            let zeros = alloc::vec![0u8; 40];
            let mut state = LdmState::new(p);
            state.fill_hash_table(&zeros, 100, 2, zeros.len());
            assert_eq!(102, state.dict_limit);
            assert_eq!(140, state.loaded_dict_end);
            assert!(state.table.iter().all(|entry| entry.offset == 0));

            // The same start/min with LCG data: the feed's splits 10, 15, ... pass the threshold
            // and are indexed at `start + split - min_match`, i.e. 4, 9, ...
            let lcg = lcg_input(60);
            let mut state = LdmState::new(p);
            state.fill_hash_table(&lcg, 100, 2, lcg.len());
            assert_eq!(102, state.dict_limit);
            assert_eq!(160, state.loaded_dict_end);
            let mut indexed: Vec<(u32, u32)> = state
                .table
                .iter()
                .filter(|entry| entry.offset != 0)
                .map(|entry| (entry.offset, entry.checksum))
                .collect();
            indexed.sort_unstable();
            assert_eq!(
                vec![104u32, 109, 115, 121, 123, 124, 128, 138, 139],
                indexed.iter().map(|entry| entry.0).collect::<Vec<_>>()
            );
            assert!(indexed.contains(&(104, state.hash_at(&lcg, 4).1)));

            // Many splits: force several feed batches so the `ip += hashed` advance is visible.
            let p = params(10, 12, 1, 8, 4);
            let data = lcg_input(200);
            let mut state = LdmState::new(p);
            state.fill_hash_table(&data, 0, 2, data.len());
            assert_eq!(data.len(), state.loaded_dict_end);
            let entries = state.table.iter().filter(|entry| entry.offset != 0).count();
            assert_eq!(102, entries, "wrong number of indexed entries");
            assert!(state.table.iter().any(|entry| entry.offset as usize == 192));
            // Every indexed offset is past `start` and within `end`.
            for entry in state.table.iter().filter(|entry| entry.offset != 0) {
                assert!(entry.offset as usize >= 2 && (entry.offset as usize) < data.len());
            }
        });
    }

    /// Builds a window and inserts an entry for the first split, with the bytes at
    /// `match_pos` matching the split for `forward` bytes. Returns `(window, state, split)`.
    fn crafted_first_split(
        p: LdmParams,
        base: usize,
        block_start: usize,
        block_end: usize,
        match_pos: usize,
        forward: usize,
    ) -> (Vec<u8>, LdmState, usize) {
        let min_match = p.min_match_length as usize;
        let mut window = lcg_input(block_end.max(2048));
        // Find the first split the generator will process.
        let ilimit = block_end - HASH_READ_SIZE;
        let mut hash = GearHash::new(&p);
        hash.reset(&window[block_start..block_start + min_match]);
        let mut ip = block_start + min_match;
        let mut splits = [0usize; LDM_BATCH_SIZE];
        let mut splits_out = Vec::new();
        while ip < ilimit {
            let (hashed, n) = hash.feed(&window[ip..ilimit], &mut splits);
            for &s in &splits[..n] {
                splits_out.push(ip + s - min_match);
            }
            if hashed == 0 {
                break;
            }
            ip += hashed;
        }
        let split = *splits_out
            .first()
            .expect("the block has at least one split");
        for k in 0..forward {
            window[match_pos + k] = window[split + k];
        }
        window[match_pos + forward] = window[split + forward] ^ 0xff;
        window[match_pos.saturating_sub(1)] = window[split - 1] ^ 0xff;
        let mut state = LdmState::new(p);
        let (hash_idx, checksum) = state.hash_at(&window, split);
        state.insert(
            hash_idx,
            LdmEntry {
                offset: (base + match_pos) as u32,
                checksum,
            },
        );
        (window, state, split)
    }

    #[test]
    fn debt_generate_forward_thresholds() {
        with_deadline("debt_generate_forward_thresholds", 90, || {
            let p = params(11, 8, 7, 8, 2);
            let (block_start, block_end, base, match_pos) =
                (512usize, 2048usize, 100usize, 100usize);

            // forward == min_match: accepted, with the exact sequence and offset.
            let (window, mut state, split) =
                crafted_first_split(p, base, block_start, block_end, match_pos, 8);
            let seqs = state.generate(&window, base, block_start, block_end);
            assert_eq!(1, seqs.len());
            assert_eq!(
                seq((split - block_start) as u32, 8, (split - match_pos) as u32),
                seqs[0]
            );

            // forward > min_match: accepted.
            let (window, mut state, split) =
                crafted_first_split(p, base, block_start, block_end, match_pos, 11);
            let seqs = state.generate(&window, base, block_start, block_end);
            assert_eq!(1, seqs.len());
            assert_eq!(11, seqs[0].match_length);
            assert_eq!((split - match_pos) as u32, seqs[0].offset);
            assert_eq!((split - block_start) as u32, seqs[0].lit_length);

            // forward < min_match: rejected.
            let (window, mut state, _) =
                crafted_first_split(p, base, block_start, block_end, match_pos, 7);
            let seqs = state.generate(&window, base, block_start, block_end);
            assert!(
                seqs.is_empty(),
                "short forward match must be skipped: {:?}",
                seqs
            );
        });
    }

    #[test]
    fn debt_generate_filters_bad_entries() {
        with_deadline("debt_generate_filters_bad_entries", 90, || {
            let p = params(11, 8, 7, 8, 2);
            let (block_start, block_end, match_pos) = (512usize, 2048usize, 100usize);
            let min_match = 8usize;

            // Wrong checksum with matching bytes must be skipped.
            let mut window = lcg_input(2048);
            let ilimit = block_end - HASH_READ_SIZE;
            let mut hash = GearHash::new(&p);
            hash.reset(&window[block_start..block_start + min_match]);
            let mut splits = [0usize; LDM_BATCH_SIZE];
            let (mut ip, mut split) = (block_start + min_match, 0usize);
            while ip < ilimit {
                let (hashed, n) = hash.feed(&window[ip..ilimit], &mut splits);
                if n > 0 {
                    split = ip + splits[0] - min_match;
                    break;
                }
                ip += hashed;
            }
            for k in 0..min_match {
                window[match_pos + k] = window[split + k];
            }
            window[match_pos - 1] = window[split - 1] ^ 0xff;
            let mut state = LdmState::new(p);
            let (hash_idx, checksum) = state.hash_at(&window, split);
            state.insert(
                hash_idx,
                LdmEntry {
                    offset: match_pos as u32,
                    checksum: checksum ^ 1,
                },
            );
            assert!(state
                .generate(&window, 0, block_start, block_end)
                .is_empty());

            // Entry at offset zero with matching bytes must be skipped as well.
            let mut window = lcg_input(2048);
            let mut hash = GearHash::new(&p);
            hash.reset(&window[block_start..block_start + min_match]);
            let (mut ip, mut split) = (block_start + min_match, 0usize);
            while ip < ilimit {
                let (hashed, n) = hash.feed(&window[ip..ilimit], &mut splits);
                if n > 0 {
                    split = ip + splits[0] - min_match;
                    break;
                }
                ip += hashed;
            }
            for k in 0..min_match {
                window[k] = window[split + k];
            }
            let mut state = LdmState::new(p);
            let (hash_idx, checksum) = state.hash_at(&window, split);
            state.insert(
                hash_idx,
                LdmEntry {
                    offset: 0,
                    checksum,
                },
            );
            assert!(state
                .generate(&window, 0, block_start, block_end)
                .is_empty());
        });
    }

    #[test]
    fn debt_generate_low_limit_boundary() {
        with_deadline("debt_generate_low_limit_boundary", 90, || {
            let p = params(11, 8, 7, 8, 2);
            let (block_start, block_end) = (512usize, 2048usize);
            let min_match = 8usize;
            let ilimit = block_end - HASH_READ_SIZE;

            // Match position exactly at `lowest_index` (2) must be rejected; one past it accepted.
            for (match_pos, expect_seq) in [(2usize, false), (3usize, true)] {
                let mut window = lcg_input(2048);
                let mut hash = GearHash::new(&p);
                hash.reset(&window[block_start..block_start + min_match]);
                let mut splits = [0usize; LDM_BATCH_SIZE];
                let (mut ip, mut split) = (block_start + min_match, 0usize);
                while ip < ilimit {
                    let (hashed, n) = hash.feed(&window[ip..ilimit], &mut splits);
                    if n > 0 {
                        split = ip + splits[0] - min_match;
                        break;
                    }
                    ip += hashed;
                }
                for k in 0..min_match {
                    window[match_pos + k] = window[split + k];
                }
                if match_pos > 0 {
                    window[match_pos - 1] = window[split - 1] ^ 0xff;
                }
                let mut state = LdmState::new(p);
                let (hash_idx, checksum) = state.hash_at(&window, split);
                state.insert(
                    hash_idx,
                    LdmEntry {
                        offset: match_pos as u32,
                        checksum,
                    },
                );
                let seqs = state.generate(&window, 0, block_start, block_end);
                assert_eq!(
                    expect_seq,
                    !seqs.is_empty(),
                    "match_pos {match_pos}: {seqs:?}"
                );
            }
        });
    }

    #[test]
    fn debt_generate_best_candidate_selection() {
        with_deadline("debt_generate_best_candidate_selection", 90, || {
            let p = params(11, 8, 7, 8, 2);
            let (block_start, block_end, base) = (512usize, 2048usize, 0usize);
            let min_match = 8usize;
            let ilimit = block_end - HASH_READ_SIZE;

            // Find the first split and copy its bytes into two candidate positions with explicit
            // forward and backward lengths.
            let mut window = lcg_input(2048);
            let mut hash = GearHash::new(&p);
            hash.reset(&window[block_start..block_start + min_match]);
            let mut splits = [0usize; LDM_BATCH_SIZE];
            let (mut ip, mut split) = (block_start + min_match, 0usize);
            while ip < ilimit {
                let (hashed, n) = hash.feed(&window[ip..ilimit], &mut splits);
                if n > 0 {
                    split = ip + splits[0] - min_match;
                    break;
                }
                ip += hashed;
            }

            // Place candidate bytes with explicit forward/backward lengths around `at`.
            let place =
                |w: &mut Vec<u8>, at: usize, pos: usize, forward: usize, backward: usize| {
                    for k in 0..forward {
                        w[pos + k] = w[at + k];
                    }
                    w[pos + forward] = w[at + forward] ^ 0xff;
                    for k in 0..backward {
                        w[pos - 1 - k] = w[at - 1 - k];
                    }
                    w[pos - 1 - backward] = w[at - 1 - backward] ^ 0xff;
                };

            // Sum: A wins the original (20+5 > 19+2), subtraction flips to B (15 < 17).
            place(&mut window, split, 100, 20, 5);
            place(&mut window, split, 220, 19, 2);
            let mut state = LdmState::new(p);
            let (hash_idx, checksum) = state.hash_at(&window, split);
            state.insert(
                hash_idx,
                LdmEntry {
                    offset: 100,
                    checksum,
                },
            );
            state.insert(
                hash_idx,
                LdmEntry {
                    offset: 220,
                    checksum,
                },
            );
            let seqs = state.generate(&window, base, block_start, block_end);
            assert_eq!(1, seqs.len());
            assert_eq!(
                seq((split - 5 - block_start) as u32, 25, (split - 100) as u32),
                seqs[0]
            );

            // Product: B wins the sum (22+4 > 20+5), multiplication flips to A (100 > 88).
            let mut window = lcg_input(2048);
            let mut h = GearHash::new(&p);
            h.reset(&window[block_start..block_start + min_match]);
            let (mut ip, mut split) = (block_start + min_match, 0usize);
            while ip < ilimit {
                let (hashed, n) = h.feed(&window[ip..ilimit], &mut splits);
                if n > 0 {
                    split = ip + splits[0] - min_match;
                    break;
                }
                ip += hashed;
            }
            place(&mut window, split, 100, 20, 5);
            place(&mut window, split, 220, 22, 4);
            let mut state = LdmState::new(p);
            let (hash_idx, checksum) = state.hash_at(&window, split);
            state.insert(
                hash_idx,
                LdmEntry {
                    offset: 100,
                    checksum,
                },
            );
            state.insert(
                hash_idx,
                LdmEntry {
                    offset: 220,
                    checksum,
                },
            );
            let seqs = state.generate(&window, base, block_start, block_end);
            assert_eq!(1, seqs.len());
            assert_eq!(
                seq((split - 4 - block_start) as u32, 26, (split - 220) as u32),
                seqs[0]
            );

            // Tie: the earlier candidate stays on strict `>`, `>=` would replace it.
            let mut window = lcg_input(2048);
            let mut h = GearHash::new(&p);
            h.reset(&window[block_start..block_start + min_match]);
            let (mut ip, mut split) = (block_start + min_match, 0usize);
            while ip < ilimit {
                let (hashed, n) = h.feed(&window[ip..ilimit], &mut splits);
                if n > 0 {
                    split = ip + splits[0] - min_match;
                    break;
                }
                ip += hashed;
            }
            place(&mut window, split, 100, 20, 5);
            place(&mut window, split, 220, 19, 6);
            let mut state = LdmState::new(p);
            let (hash_idx, checksum) = state.hash_at(&window, split);
            state.insert(
                hash_idx,
                LdmEntry {
                    offset: 100,
                    checksum,
                },
            );
            state.insert(
                hash_idx,
                LdmEntry {
                    offset: 220,
                    checksum,
                },
            );
            let seqs = state.generate(&window, base, block_start, block_end);
            assert_eq!(1, seqs.len());
            assert_eq!(
                seq((split - 5 - block_start) as u32, 25, (split - 100) as u32),
                seqs[0]
            );
        });
    }

    #[test]
    fn debt_generate_dictionary_falls_out_of_window() {
        with_deadline("debt_generate_dictionary_falls_out_of_window", 90, || {
            // Dictionary at the start, then a gap longer than the window, then a block that
            // copies the dictionary's first bytes. Once the dictionary has fallen out of the
            // window the old entry must not be used.
            let p = params(13, 10, 4, 64, 4);
            let start = crate::encoding::match_generator::WINDOW_START_INDEX;
            let dict_len = 4096usize;
            let max_dist = 1usize << p.window_log;
            let mut window = alloc::vec![0u8; start];
            let dict = lcg_input(dict_len);
            window.extend_from_slice(&dict);
            let dict_end = window.len();
            // Gap so that the block end is more than max_dist past the dictionary's end.
            let gap = max_dist + 100;
            window.extend(core::iter::repeat_n(0x5au8, gap));
            let block_start = window.len();
            window.extend_from_slice(&dict[..1024]);
            let block_end = window.len();
            assert!(block_end - dict_end > max_dist);

            let mut state = LdmState::new(p);
            state.fill_hash_table(&window, 0, start, dict_end);
            let seqs = state.generate(&window, 0, block_start, block_end);
            assert!(
                seqs.is_empty(),
                "dictionary entry past the window must not match: {:?}",
                seqs
            );
            assert_eq!(0, state.loaded_dict_end);
        });
    }

    #[test]
    fn debt_generate_dictionary_at_window_boundary() {
        with_deadline("debt_generate_dictionary_at_window_boundary", 90, || {
            // Dictionary end within one window of the chunk end: the dictionary's first byte
            // is still the lowest index (`chunk_end - loaded_dict_end == max_dist`).
            let p = params(13, 10, 4, 64, 4);
            let start = crate::encoding::match_generator::WINDOW_START_INDEX;
            let max_dist = 1usize << p.window_log;
            let dict = lcg_input(4096);
            let mut window = alloc::vec![0u8; start];
            window.extend_from_slice(&dict);
            let dict_end = window.len();
            // Choose block length so chunk_end - dict_end == max_dist exactly.
            let gap = max_dist - 1024;
            window.extend(core::iter::repeat_n(0x5au8, gap));
            let block_start = window.len();
            window.extend_from_slice(&dict[..1024]);
            let block_end = window.len();
            assert_eq!(max_dist, block_end - dict_end);

            let mut state = LdmState::new(p);
            state.fill_hash_table(&window, 0, start, dict_end);
            let seqs = state.generate(&window, 0, block_start, block_end);
            assert!(
                !seqs.is_empty(),
                "the dictionary is still reachable at the exact window boundary"
            );
            assert!(state.loaded_dict_end != 0);
        });
    }

    #[test]
    fn debt_generate_short_block_returns_empty() {
        with_deadline("debt_generate_short_block_returns_empty", 90, || {
            let p = params(11, 8, 7, 8, 2);
            // The window ends exactly at block_end; a block shorter than min_match must return
            // before the reset slice tries to read min_match bytes past `block_end`.
            let window = lcg_input(512);
            let mut state = LdmState::new(p);
            let seqs = state.generate(&window, 0, 508, 512);
            assert!(seqs.is_empty());
        });
    }

    #[test]
    fn debt_generate_split_equal_to_anchor_is_searched() {
        with_deadline(
            "debt_generate_split_equal_to_anchor_is_searched",
            90,
            || {
                let p = params(11, 8, 7, 8, 2);
                let (block_start, block_end) = (512usize, 2048usize);
                let min_match = 8usize;
                let mut window = lcg_input(block_end);
                let mut hash = GearHash::new(&p);
                hash.reset(&window[block_start..block_start + min_match]);
                let mut splits = [0usize; LDM_BATCH_SIZE];
                let (mut ip, mut first) = (block_start + min_match, Vec::new());
                while ip < block_end - HASH_READ_SIZE {
                    let (hashed, n) =
                        hash.feed(&window[ip..block_end - HASH_READ_SIZE], &mut splits);
                    for &s in &splits[..n] {
                        first.push(ip + s - min_match);
                    }
                    if hashed == 0 {
                        break;
                    }
                    ip += hashed;
                    if first.len() >= 2 {
                        break;
                    }
                }
                let s1 = first[0];
                let s2 = first[1];
                let forward = s2 - s1;
                assert!(forward >= min_match);

                // Candidate 1 matches at s1 for exactly `s2 - s1` bytes, so anchor becomes s2.
                let pos1 = 100usize;
                for k in 0..forward {
                    window[pos1 + k] = window[s1 + k];
                }
                window[pos1 + forward] = window[s1 + forward] ^ 0xff;
                window[pos1 - 1] = window[s1 - 1] ^ 0xff;

                // Candidate 2 matches at s2 for min_match bytes.
                let pos2 = 300usize;
                for k in 0..min_match {
                    window[pos2 + k] = window[s2 + k];
                }
                window[pos2 + min_match] = window[s2 + min_match] ^ 0xff;
                window[pos2 - 1] = window[s2 - 1] ^ 0xff;

                let mut state = LdmState::new(p);
                let (h1, c1) = state.hash_at(&window, s1);
                state.insert(
                    h1,
                    LdmEntry {
                        offset: pos1 as u32,
                        checksum: c1,
                    },
                );
                let (h2, c2) = state.hash_at(&window, s2);
                state.insert(
                    h2,
                    LdmEntry {
                        offset: pos2 as u32,
                        checksum: c2,
                    },
                );

                let seqs = state.generate(&window, 0, block_start, block_end);
                assert_eq!(
                    vec![
                        seq(
                            (s1 - block_start) as u32,
                            forward as u32,
                            (s1 - pos1) as u32
                        ),
                        seq(0, min_match as u32, (s2 - pos2) as u32),
                    ],
                    seqs
                );
            },
        );
    }

    /// Builds a rate-1 block whose first match extends past the first feed batch, with a
    /// candidate entry at the first split. Returns the pieces needed to assert the fast-skip.
    struct BranchFixture {
        window: Vec<u8>,
        state: LdmState,
        s1: usize,
        anchor: usize,
        pos2: Option<usize>,
        s_after: Option<usize>,
        forward: usize,
        block_end: usize,
    }

    fn branch_fixture(forward_extra: usize, with_second_match: bool) -> BranchFixture {
        let p = params(11, 8, 1, 8, 2);
        let (block_start, block_end) = (512usize, 900usize);
        let min_match = 8usize;
        let mut window = lcg_input(block_end);
        // First split and the first feed batch's end (ip + hashed).
        let mut hash = GearHash::new(&p);
        hash.reset(&window[block_start..block_start + min_match]);
        let mut splits = [0usize; LDM_BATCH_SIZE];
        let ip = block_start + min_match;
        let (hashed, n) = hash.feed(&window[ip..block_end - HASH_READ_SIZE], &mut splits);
        assert!(n == LDM_BATCH_SIZE);
        let s1 = ip + splits[0] - min_match;
        let batch_end = ip + hashed;

        let pos1 = 100usize;
        let forward = (batch_end - s1) + forward_extra;
        for k in 0..forward {
            window[pos1 + k] = window[s1 + k];
        }
        window[pos1 + forward] = window[s1 + forward] ^ 0xff;
        window[pos1 - 1] = window[s1 - 1] ^ 0xff;
        let anchor = s1 + forward;
        assert!(anchor <= block_end);

        let mut state = LdmState::new(p);
        let (h1, c1) = state.hash_at(&window, s1);
        state.insert(
            h1,
            LdmEntry {
                offset: pos1 as u32,
                checksum: c1,
            },
        );

        let mut pos2 = None;
        let mut split_after = None;
        if with_second_match {
            // Recompute the first split after the branch using the reset the reference does.
            let mut h = GearHash::new(&p);
            h.reset(&window[block_start..block_start + min_match]);
            let mut sp = [0usize; LDM_BATCH_SIZE];
            let (h1c, _) = h.feed(&window[ip..block_end - HASH_READ_SIZE], &mut sp);
            assert_eq!(hashed, h1c);
            h.reset(&window[anchor - min_match..anchor]);
            let next_ip = anchor;
            let (_, count2) = h.feed(&window[next_ip..block_end - HASH_READ_SIZE], &mut sp);
            let s_after = sp[..count2]
                .iter()
                .map(|&rel| next_ip + rel - min_match)
                .find(|&split| split >= anchor)
                .expect("no split at or after the skipped match");
            let p2 = 350usize;
            for k in 0..min_match {
                window[p2 + k] = window[s_after + k];
            }
            window[p2 + min_match] = window[s_after + min_match] ^ 0xff;
            window[p2 - 1] = window[s_after - 1] ^ 0xff;
            let (h2, c2) = state.hash_at(&window, s_after);
            state.insert(
                h2,
                LdmEntry {
                    offset: p2 as u32,
                    checksum: c2,
                },
            );
            pos2 = Some(p2);
            split_after = Some(s_after);
        }
        BranchFixture {
            window,
            state,
            s1,
            anchor,
            pos2,
            s_after: split_after,
            forward,
            block_end,
        }
    }

    #[test]
    fn debt_generate_fast_skip_branch() {
        with_deadline("debt_generate_fast_skip_branch", 90, || {
            let block_start = 512usize;
            // Strict >: the branch is taken, so no splits between s1 and anchor are inserted.
            let fx = branch_fixture(60, false);
            let (window, mut state, s1, anchor, forward, block_end) = (
                fx.window,
                fx.state,
                fx.s1,
                fx.anchor,
                fx.forward,
                fx.block_end,
            );
            let seqs = state.generate(&window, 0, block_start, block_end);
            assert_eq!(
                vec![seq(
                    (s1 - block_start) as u32,
                    forward as u32,
                    (s1 - 100) as u32
                )],
                seqs
            );
            assert!(
                !state
                    .table
                    .iter()
                    .any(|e| { e.offset as usize > s1 && (e.offset as usize) < anchor - 8 }),
                "splits inside the skipped match were inserted"
            );

            // Equality: `anchor == ip + hashed`. Strict `>` does not enter the branch, so pending
            // splits after s1 are processed and inserted until anchor.
            let fx = branch_fixture(0, false);
            let (window, mut state, s1, anchor, block_end) =
                (fx.window, fx.state, fx.s1, fx.anchor, fx.block_end);
            let seqs = state.generate(&window, 0, block_start, block_end);
            assert_eq!(1, seqs.len());
            assert!(
                state
                    .table
                    .iter()
                    .any(|e| { e.offset as usize > s1 && (e.offset as usize) < anchor - 8 }),
                "pending splits before anchor were not processed"
            );

            // Branch taken with a match after the skipped region: the reset and ip arithmetic
            // must land exactly on the anchor, so the second match is found.
            let fx = branch_fixture(60, true);
            let (window, mut state, s1, anchor, block_end) =
                (fx.window, fx.state, fx.s1, fx.anchor, fx.block_end);
            let pos2 = fx.pos2.expect("second candidate");
            let s_after = fx.s_after.expect("post-anchor split");
            let seqs = state.generate(&window, 0, block_start, block_end);
            assert_eq!(
                vec![
                    seq(
                        (s1 - block_start) as u32,
                        (anchor - s1) as u32,
                        (s1 - 100) as u32
                    ),
                    seq((s_after - anchor) as u32, 8, (s_after - pos2) as u32),
                ],
                seqs
            );
        });
    }

    #[test]
    fn debt_generate_job_chunk_leftover() {
        with_deadline("debt_generate_job_chunk_leftover", 90, || {
            // Two chunks: the first has a sequence and trailing literals, the second repeats a
            // segment of the first so its first sequence carries the first chunk's leftover.
            let p = params(20, 12, 10, 64, 4);
            let start = crate::encoding::match_generator::WINDOW_START_INDEX;
            let first_len = 1usize << 20;
            let stream = lcg_input(first_len);
            let block_a = stream[..128 * 1024].to_vec();
            let mut data = alloc::vec![0u8; start];
            data.extend_from_slice(&block_a);
            data.extend_from_slice(&block_a);
            data.extend_from_slice(&stream[256 * 1024..]);
            assert_eq!(start + first_len, data.len());
            // Second chunk copies a slice from the first chunk's second copy.
            let second_len = 64 * 1024;
            let copy_at = start + 128 * 1024 + 8 * 1024;
            let copied = data[copy_at..copy_at + second_len].to_vec();
            data.extend_from_slice(&copied);
            let end = data.len();

            let mut state = LdmState::new(p);
            let seqs = state.generate_job(&data, 0, start, end);
            assert_eq!(
                vec![
                    seq(131_072, 131_072, 131_072),
                    seq(843_776, 8_192, 1_040_384),
                ],
                seqs
            );
        });
    }

    #[test]
    fn debt_generate_job_empty_first_chunk_accumulates_leftover() {
        with_deadline(
            "debt_generate_job_empty_first_chunk_accumulates_leftover",
            90,
            || {
                // First chunk has no sequences; its whole length accumulates as leftover for the
                // second chunk's first sequence.
                let p = params(20, 12, 10, 64, 4);
                let start = crate::encoding::match_generator::WINDOW_START_INDEX;
                let first_len = 1usize << 20;
                let mut data = alloc::vec![0u8; start];
                data.extend_from_slice(&lcg_input(first_len));
                let copy_at = start + first_len - 64 * 1024;
                let second_len = 32 * 1024;
                let copied = data[copy_at..copy_at + second_len].to_vec();
                data.extend_from_slice(&copied);
                let end = data.len();

                let mut state = LdmState::new(p);
                let seqs = state.generate_job(&data, 0, start, end);
                assert!(!seqs.is_empty());
                assert!(
                    seqs[0].lit_length as usize >= first_len,
                    "leftover of the empty first chunk must be prepended: {:?}",
                    seqs[0]
                );
            },
        );
    }
}
