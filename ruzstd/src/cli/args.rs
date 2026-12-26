//! The reference CLI's arguments, parsed the way `zstdcli.c` parses them.
//!
//! Two things are being honoured here and they are different:
//!
//! * **The spelling.** `-19`, `--fast=3`, `-o file`, `-ofile`, `-dcv`, `--` and `-` for standard
//!   input all have to be accepted exactly as the reference accepts them, because a script that
//!   calls `zstd` must be able to call this binary unchanged.
//! * **The honesty about what cannot be done.** Every key the reference documents is in [`SUPPORT`],
//!   with the effect of not honouring it: [`Effect::Frame`] when the output bytes would differ,
//!   [`Effect::Result`] when the outcome (which files exist where) would differ, [`Effect::None`]
//!   when nothing observable changes. A key nobody classified is a compile error in the test, not a
//!   silent pass-through - `every_documented_key_is_classified` reads the reference's own help text
//!   from `docs/zstd-cli-1.4.8-help.txt` and checks the table against it.

use std::path::{Path, PathBuf};

/// `--format`: which container to write.
///
/// The reference writes zstd by default and switches to another container when asked: gzip around
/// zlib's deflate, an lz4 frame, or `xz`/`lzma` around liblzma. All three are implemented, each
/// behind its own feature: `xz` and `lzma` wrap the same LZMA2/LZMA1 codec the reference links,
/// through `xz-core`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
#[allow(dead_code)] // which variants are reachable depends on the enabled codec features
pub enum OutputFormat {
    #[default]
    Zstd,
    /// `--format=gzip`: the `zlib` feature's deflate inside a gzip member.
    Gzip,
    /// `--format=lz4`: the `lz4` feature's frame and block compressor.
    Lz4,
    /// `--format=xz`: LZMA2 inside the xz container, as liblzma's `lzma_easy_encoder` writes it.
    Xz,
    /// `--format=lzma`: LZMA1 in the `.lzma` container, as `lzma_alone_encoder` writes it.
    Lzma,
}

/// What the run is for - the reference's `g_decompress`, `g_testMode`, `g_listMode` and friends.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    Compress,
    Decompress,
    /// `--test`: decode and verify, write nothing.
    Test,
    /// `-l`: print frame information.
    List,
    /// `--train`: build a dictionary from a sample set. Handled before the file loop, because it
    /// writes one output for many inputs rather than one output per input.
    Train,
    /// `-b`: benchmark compression and/or decompression. Handled before the file loop, because
    /// the reference loads every named file into one buffer and measures the whole set at once.
    Bench,
    /// `-h`: the short usage block, the one an `Incorrect parameter` is followed by.
    Help,
    /// `-H`/`--help`: the full help text.
    FullHelp,
    Version,
}

/// The level, in the reference's two spellings.
///
/// `-19` and `--fast=19` are not the same thing at all: the first selects row 19 of
/// `ZSTD_defaultCParameters`, the second selects row 0 with `targetLength` 19, which the fast loop
/// reads as its step. Keeping them apart in the type is what stops the CLI from turning one into
/// the other.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Level {
    /// `-#`: a row of the parameter table, 1 to 22 (20 and above need `--ultra`).
    Numeric(i32),
    /// `--fast[=#]`: the negative levels, i.e. row 0 with a widened fast step.
    Fast(i32),
}

impl Level {
    /// The reference's number for this level, negative for the fast spellings.
    pub const fn number(self) -> i32 {
        match self {
            Level::Numeric(level) => level,
            Level::Fast(acceleration) => -acceleration,
        }
    }
}

impl Default for Level {
    /// The reference's default is level 3.
    fn default() -> Self {
        Level::Numeric(3)
    }
}

/// How a parse failure is reported.
///
/// The reference distinguishes two: a key it does not accept prints `Incorrect parameter: <argv> `
/// and then the short usage block, while a key that is right but has no argument prints
/// `error: missing command argument ` and nothing else. A script can tell them apart by the shape of
/// stderr, so they are separate variants rather than one string.
#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    /// `Incorrect parameter: <arg>` followed by the usage block; exit code 1.
    Incorrect(String),
    /// `error: <message>` alone; exit code 1.
    Fatal(String),
}

impl ParseError {
    /// The line the reference prints, trailing space included.
    pub fn message(&self) -> String {
        match self {
            ParseError::Incorrect(argument) => format!("Incorrect parameter: {argument} "),
            ParseError::Fatal(message) => format!("error: {message}"),
        }
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

/// What not honouring a key costs.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effect {
    /// Acceptable: the frame and the outcome are the same as the reference's.
    None,
    /// The outcome differs: which files are written, where, or whether at all.
    Result,
    /// The compressed bytes differ.
    Frame,
    /// A diagnostic the user asked for is not produced; the frame and the files are unaffected.
    Diagnostic,
}

/// One documented key and what this build does with it.
pub struct Support {
    /// The key as the reference documents it, minus any `#`/`[=#]` argument placeholder.
    pub key: &'static str,
    pub effect: Effect,
    /// Why, in the terms a user can act on.
    pub why: &'static str,
}

const fn ok(key: &'static str) -> Support {
    Support {
        key,
        effect: Effect::None,
        why: "",
    }
}

const fn no(key: &'static str, effect: Effect, why: &'static str) -> Support {
    Support { key, effect, why }
}

/// Every key `zstd -H` documents, and what this build does with it.
///
/// The order follows the reference's help text so a reader can walk the two side by side.
pub const SUPPORT: &[Support] = &[
    // Usage
    // The optimal parsers arrived with the `btopt`/`btultra`/`btultra2` work, so the whole axis
    // runs: 1..=22, with 20..=22 needing `--ultra` exactly as in the reference.
    ok("-#"),
    ok("-d"),
    ok("-D"),
    ok("-o"),
    ok("-f"),
    ok("--rm"),
    ok("-k"),
    ok("-h"),
    ok("-H"),
    // Advanced
    ok("-V"),
    ok("-c"),
    ok("-v"),
    ok("-q"),
    ok("--progress"),
    ok("--no-progress"),
    ok("--show-default-cparams"),
    // Diagnostics of the reference's own C I/O layer. They cannot be reproduced here by a
    // compile-time switch, so the run is refused with the reason instead of pretending.
    no(
        "--trace",
        Effect::Diagnostic,
        "not implemented; the run-summary CSV of timing and sizes is not written",
    ),
    no(
        "--trace-file-stat",
        Effect::Diagnostic,
        "not implemented; this traces the reference's own stdio calls, which have no counterpart in this port",
    ),
    no(
        "--fake-stdin-is-console",
        Effect::Diagnostic,
        "not implemented; this port has no stdin-is-a-console refusal to fake",
    ),
    no(
        "--fake-stdout-is-console",
        Effect::Diagnostic,
        "not implemented; the stdout console refusal is this port's own sentence and has no test hook",
    ),
    // The dictionary is read into memory rather than mapped; that is a memory-source choice and
    // does not change a byte of the frame or the outcome.
    ok("--mmap-dict"),
    ok("--no-mmap-dict"),
    ok("--fake-stderr-is-console"),
    ok("-r"),
    no(
        "--filelist",
        Effect::Result,
        "not implemented; name the files on the command line",
    ),
    no(
        "--output-dir-flat",
        Effect::Result,
        "not implemented; the output path is <input>.zst next to the input",
    ),
    // `--output-dir-mirror` is implemented: the input's own path is reproduced under the root.
    ok("--output-dir-mirror"),
    // `--max`: the reference's extreme parameter row. Accepted as level 22 with `--ultra`, which is
    // byte-identical to the reference for a source no larger than a window; the LDM half is absent
    // and `docs/cli-parity.md` says so against `compression/levels.sh`.
    ok("--max"),
    ok("--check"),
    ok("--no-check"),
    ok("--"),
    // Compression
    ok("--ultra"),
    ok("--long"),
    ok("--fast"),
    // `--stream-size` pledges a size for a streamed source, `--size-hint` picks the parameter row
    // for one, and `--[no-]compress-literals` drives `ZSTD_c_literalCompressionMode`. All four
    // change the frame, and all four are implemented, so they are `ok` rather than refusals.
    ok("--stream-size"),
    ok("--size-hint"),
    ok("--compress-literals"),
    ok("--no-compress-literals"),
    // `--adapt`: validated and clamped like the no-MT reference, which never reaches the
    // adaptation loop - it sits in the worker's job handler, so a single-threaded frame is the
    // one without the flag. `docs/cli-parity.md` records this against `compression/adapt.sh`.
    ok("--adapt"),
    // The threading and job-size keys are accepted the way a reference build without
    // `ZSTD_MULTITHREAD` accepts them: the frame is single-threaded, `-T` above zero says so at
    // display level 2, and a job size in single-thread mode is ignored with the reference's own
    // note. `--rsyncable` only conflicts with an explicitly single-threaded run.
    ok("-T"),
    ok("-B"),
    ok("--single-thread"),
    ok("--rsyncable"),
    no(
        "--exclude-compressed",
        Effect::Result,
        "not implemented; every named file is compressed",
    ),
    // `ZSTD_c_targetCBlockSize`: the splitter divides one match pass into blocks whose
    // compressed size is around the request. The reference's super-block path shares the first
    // sub-block's entropy tables; this one writes each partition with its own, so the layout is
    // close to the target but not byte-identical. `Effect::Frame` is therefore the honest
    // classification even though the flag is honoured, and no `record` call turns it into a
    // refusal - `docs/cli-parity.md` says which half is exact.
    no(
        "--target-compressed-block-size",
        Effect::Frame,
        "implemented as sequence-boundary partitions around the target; the reference shares          sub-block entropy, so the bytes differ",
    ),
    // `ZSTD_c_dictIDFlag = 0`: the frame omits the field, the dictionary is still applied.
    ok("--no-dictID"),
    // With `zlib` the flag is honoured for `zstd` and `gzip`; the other values are refused by the
    // parser, which can name the value the user actually asked for. Without it, gzip is refusable
    // here with the flag itself as the reason.
    #[cfg(any(feature = "zlib", feature = "lz4", feature = "lzma"))]
    ok("--format"),
    #[cfg(not(any(feature = "zlib", feature = "lz4", feature = "lzma")))]
    no(
        "--format",
        Effect::Frame,
        "only --format=zstd is written here; gzip, lz4, xz and lzma need their features",
    ),
    // Decompression
    ok("-l"),
    // Asynchronous I/O changes when bytes are read, not which bytes or what they become: the frame
    // is identical either way, so accepting it silently is the honest thing. The reference has both
    // spellings and its own tests pass them.
    no(
        "--asyncio",
        Effect::None,
        "this build reads synchronously; the bytes and the frame are the same either way",
    ),
    no(
        "--no-asyncio",
        Effect::None,
        "this build already reads synchronously",
    ),
    ok("--test"),
    ok("-M"),
    no(
        "--sparse",
        Effect::None,
        "files are written densely, which is a legal result of asking for sparse output",
    ),
    no(
        "--no-sparse",
        Effect::None,
        "files are already written densely",
    ),
    // Dictionary builder. Training runs here: the crate carries a builder
    // (`dictionary::create_raw_dict_from_source`) and the CLI walks the sample set the way
    // `programs/dibio.c` does, so `--train` writes a dictionary rather than explaining itself.
    ok("--train"),
    ok("--train-cover"),
    ok("--train-fastcover"),
    ok("--train-legacy"),
    ok("--maxdict"),
    ok("--dictID"),
    ok("--split"),
    // Benchmark. `-b` is the mode, `-e` its last level, `-i` the seconds per test and `-S` the
    // "one file at a time" switch; `-B` above doubles as the chunk size in this mode.
    ok("-b"),
    ok("-e"),
    ok("-i"),
    ok("-S"),
    no(
        "--priority",
        Effect::None,
        "process priority is not set; the scheduler decides",
    ),
];

/// The classification of a key, with `#` placeholders and `--no-`/`[no-]` handled by the caller.
pub fn support_for(key: &str) -> Option<&'static Support> {
    SUPPORT.iter().find(|entry| entry.key == key)
}

/// `init_cLevel` (`zstdcli.c:793`): the level `ZSTD_CLEVEL` asks for, if it asks for a valid one.
///
/// The grammar is the reference's, and narrow on purpose: an optional `-` or `+`, then decimal
/// digits, then end of string. Anything else - the empty string, a lone sign, `3a7`, a value past
/// `UINT32_MAX` - is ignored with a sentence at display level 2 and the default level 3 is kept. The
/// sign says which family: `-10` is `--fast=10`, `+19` is `-19`, and unsigned reads as positive.
fn apply_environment_level(options: &mut Options) {
    const NAME: &str = "ZSTD_CLEVEL";
    let Some(raw) = std::env::var_os(NAME) else {
        return;
    };
    let text = raw.to_string_lossy().into_owned();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.strip_prefix('+').unwrap_or(&text)),
    };
    // A value past the reference's 32-bit reader is its own sentence, not the general one.
    let parsed = if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        digits.parse::<u32>().ok()
    } else {
        None
    };
    match parsed {
        Some(abs) => {
            let signed = sign * abs as i64;
            options.level = if signed < 0 {
                Level::Fast((-signed) as i32)
            } else {
                Level::Numeric(signed as i32)
            };
        }
        None if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            // All digits, but past `UINT32_MAX`: `readU32FromCharChecked` overflowed.
            options.verbatim.push(format!(
                "Ignore environment variable setting {NAME}={text}: numeric value too large "
            ));
        }
        None => options.verbatim.push(format!(
            "Ignore environment variable setting {NAME}={text}: not a valid integer value "
        )),
    }
}

/// `--[no-]progress`: the reference's `FIO_progressSetting_e`.
///
/// The three states matter because the default depends on where standard error points: a console
/// gets progress, a redirected stderr does not, and `--progress` overrides both. See
/// `zstdcli.c:1599`, which resolves `auto` to `never` when stderr is not a console.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProgressSetting {
    /// Show progress only when standard error is a console, or when `--fake-stderr-is-console`
    /// says to treat it as one.
    #[default]
    Auto,
    /// `--no-progress`.
    Never,
    /// `--progress`: show it even when stderr is redirected, and even under `-q`.
    Always,
}

/// Which trainer `--train` was asked for.
///
/// The reference's `zstdcli.c:945` starts from `dict = fastCover`, so plain `--train` is
/// **fastCover**, not COVER and not legacy - measured, not guessed: `zstd --train` on a sample set
/// prints `k=… d=… f=… steps=… split=… accel=…`, which only the fastCover path prints.
///
/// This port has one builder, `dictionary::create_raw_dict_from_source`, which follows the LMC
/// paper rather than the COVER family. The three names are accepted because the reference accepts
/// them and because the sample-count checks that gate training are identical for all three, but the
/// dictionary bytes are this crate's own - a raw-content dictionary, which `zstd -D` accepts.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Trainer {
    #[default]
    FastCover,
    Cover,
    Legacy,
}

/// `--train` and the keys that shape it: `--maxdict`, `--split`/`-B`, `--dictID`.
#[derive(Clone, Debug)]
pub struct Training {
    pub trainer: Trainer,
    /// `--maxdict`: the ceiling for the dictionary. The reference's default is 110 KB
    /// (`g_defaultMaxDictSize` in `zstdcli.c:85`), and the size the builder aims for.
    pub max_dict_size: usize,
    /// `--split`/`--block-size`/`-B`: cut every input into samples of this many bytes instead of
    /// treating one file as one sample.
    pub split: Option<usize>,
    /// `--dictID`: the id written into a formatted dictionary. Carried for the interface; the
    /// raw-content dictionary this build writes has no header field to put it in.
    pub dict_id: Option<u32>,
}

impl Default for Training {
    fn default() -> Self {
        Self {
            trainer: Trainer::default(),
            // `g_defaultMaxDictSize = 110 KB`, and KB is 1024 here as everywhere in the reference.
            max_dict_size: 110 * 1024,
            split: None,
            dict_id: None,
        }
    }
}

/// `--zstd=`: the parameters of `ZSTD_compressionParameters` plus the long-distance matcher's.
///
/// The reference stores these in one `ZSTD_compressionParameters` and five globals
/// (`zstdcli.c:650-676`), and a zero field means "keep the level's value". [`Self`] keeps that
/// spelling: `Some(0)` is what an empty value or a literal `0` produces, and every reader here
/// treats it exactly as `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZstdParameters {
    pub window_log: Option<u32>,
    pub chain_log: Option<u32>,
    pub hash_log: Option<u32>,
    pub search_log: Option<u32>,
    pub min_match: Option<u32>,
    pub target_length: Option<u32>,
    pub strategy: Option<u32>,
    pub overlap_log: Option<u32>,
    pub ldm_hash_log: Option<u32>,
    pub ldm_min_match: Option<u32>,
    pub ldm_bucket_size_log: Option<u32>,
    pub ldm_hash_rate_log: Option<u32>,
}

impl ZstdParameters {
    /// The value if it was set to something other than zero.
    const fn set(value: Option<u32>) -> Option<u32> {
        match value {
            Some(0) | None => None,
            Some(value) => Some(value),
        }
    }

    /// Whether a window was asked for. `--long` does not replace it.
    pub fn window_log(&self) -> Option<u32> {
        Self::set(self.window_log)
    }

    /// Whether any parameter would change the frame or its bounds.
    pub fn is_set(&self) -> bool {
        [
            self.window_log,
            self.chain_log,
            self.hash_log,
            self.search_log,
            self.min_match,
            self.target_length,
            self.strategy,
            self.overlap_log,
            self.ldm_hash_log,
            self.ldm_min_match,
            self.ldm_bucket_size_log,
            self.ldm_hash_rate_log,
        ]
        .iter()
        .any(|value| Self::set(*value).is_some())
    }

    /// The seven compression fields as the encoder's override type.
    pub fn compression_overrides(
        &self,
    ) -> ruzstd::encoding::parameters::CompressionParameterOverrides {
        ruzstd::encoding::parameters::CompressionParameterOverrides {
            window_log: self.window_log,
            chain_log: self.chain_log,
            hash_log: self.hash_log,
            search_log: self.search_log,
            min_match: self.min_match,
            target_length: self.target_length,
            strategy: self.strategy,
        }
    }

    /// Whether one of the values is past the bound `ZSTD_CCtx_setParameter` enforces.
    ///
    /// The order is the reference's: `FIO_createCResources` sets the four LDM parameters first,
    /// then the seven `ZSTD_compressionParameters`, and the first one out of bounds is the one its
    /// `CHECK` reports. `overlapLog` is not checked: a build without `ZSTD_MULTITHREAD` never
    /// forwards it to the library (`fileio.c:1550`), so any number is accepted there.
    pub fn out_of_bounds(&self) -> bool {
        let value = Self::set;
        let ldm_hash_log = value(self.ldm_hash_log);
        let ldm_min_match = value(self.ldm_min_match);
        let ldm_bucket_size_log = value(self.ldm_bucket_size_log);
        let ldm_hash_rate_log = value(self.ldm_hash_rate_log);
        let window_log = value(self.window_log);
        let chain_log = value(self.chain_log);
        let hash_log = value(self.hash_log);
        let search_log = value(self.search_log);
        let min_match = value(self.min_match);
        let target_length = value(self.target_length);
        let strategy = value(self.strategy);
        matches!(ldm_hash_log, Some(n) if !(6..=30).contains(&n))
            || matches!(ldm_min_match, Some(n) if !(4..=4096).contains(&n))
            || matches!(ldm_bucket_size_log, Some(n) if !(1..=8).contains(&n))
            || matches!(ldm_hash_rate_log, Some(n) if n > 25)
            || matches!(window_log, Some(n) if !(10..=31).contains(&n))
            || matches!(chain_log, Some(n) if !(6..=30).contains(&n))
            || matches!(hash_log, Some(n) if !(6..=30).contains(&n))
            || matches!(search_log, Some(n) if !(1..=30).contains(&n))
            || matches!(min_match, Some(n) if !(3..=7).contains(&n))
            || matches!(target_length, Some(n) if n > 131_072)
            || matches!(strategy, Some(n) if !(1..=9).contains(&n))
    }
}

/// Everything the command line said, resolved.
#[derive(Debug)]
pub struct Options {
    pub mode: Mode,
    pub level: Level,
    /// `--format`: the container to write.
    // Parsed in every configuration so a value this build cannot write is refused by name, but
    // only read when a second codec is compiled in.
    #[cfg_attr(
        not(any(feature = "zlib", feature = "lz4", feature = "lzma")),
        allow(dead_code)
    )]
    pub format: OutputFormat,
    pub ultra: bool,
    /// `--show-default-cparams`: print `ZSTD_getCParams(level, fileSize, dictSize)` for every
    /// input before compressing it. Diagnostic only - it does not change a frame.
    pub show_default_cparams: bool,
    /// `--long[=N]`: `windowLog` for the long-distance matcher, `None` when the flag is absent.
    ///
    /// The reference's `--long` sets three things (`zstdcli.c:1155`): this window, `ldmFlag`, and
    /// the `--ultra` ceiling. The ceiling is applied where `ultra` is, because the reference raises
    /// the same flag there; the window and the matcher go to the compressor together.
    pub long: Option<u32>,
    /// `--content-size` / `--no-content-size`: `ZSTD_c_contentSizeFlag`, the header's size field.
    ///
    /// `None` keeps the default, which is "write it when the size is known". `Some(false)` is
    /// `--no-content-size`, which also turns `singleSegment` off - see
    /// `FrameCompressor::set_content_size`.
    pub content_size: Option<bool>,
    /// `--[no-]compress-literals`: `ZSTD_c_literalCompressionMode`.
    ///
    /// `None` is the reference's `ZSTD_ps_auto`, which lets the strategy decide inside the
    /// encoder - the `fast` rule that stores literals raw when the loop is widened. `Some(false)` is
    /// `ZSTD_ps_disable` and forces the raw form at every level.
    pub literal_compression: Option<bool>,
    /// `--stream-size=N`: the size of a streamed input, pledged to the encoder.
    ///
    /// Only for standard input, and only when the file's own size is unknown - the reference reads
    /// it as `FIO_setStreamSrcSize` and turns it into `ZSTD_CCtx_setPledgedSrcSize`, so the frame
    /// states its size and the block loop knows how much is left.
    pub stream_size: Option<u64>,
    /// `--size-hint=N`: the size to choose parameters for, when the real size is unknown.
    ///
    /// `ZSTD_c_srcSizeHint`. It does not state the size in the frame: it only lets the parameter
    /// table pick the row it would for an input of that length.
    pub size_hint: Option<u64>,
    /// `--zstd=`: the seven compression parameters and the five LDM ones, as written.
    ///
    /// The values are raw, in the reference's numbering, and a zero means "not set" there -
    /// `ZSTD_overrideCParams` skips an override of zero. They are applied in
    /// `compress_file`, after the level's row has been resolved for the source size, which is the
    /// order `ZSTD_getCParamsFromCCtxParams` uses.
    pub zstd: ZstdParameters,
    /// `--target-compressed-block-size=#`: `ZSTD_c_targetCBlockSize`, zero meaning "not set".
    pub target_c_block_size: Option<u32>,
    /// `--train` and everything that shapes it, when the run is a training run.
    ///
    /// Kept as separate fields rather than one struct because each key may appear before or after
    /// `--train`; `Options::training` assembles them once the whole command line has been read.
    pub trainer: Option<Trainer>,
    /// `--maxdict=N`.
    pub max_dict_size: Option<usize>,
    /// `--split=N`.
    pub split: Option<usize>,
    /// `--dictID=N`.
    pub dict_id: Option<u32>,
    /// `--no-dictID`: `ZSTD_c_dictIDFlag = 0` on a compressing run.
    ///
    /// The dictionary is still loaded and searched; only the header's dictionary-id field is
    /// suppressed, so a decoder must be given the same dictionary by hand. The reference keeps
    /// this in the frame parameters (`fParams.dictIDFlag`), which is why it is a separate field
    /// from `dict_id`, the training run's chosen id.
    pub no_dict_id: bool,
    /// `-B`/`--jobsize`/`--block-size`: the reference's one `chunkSize` variable. It is the job
    /// size on a compressing run (where a build without threads ignores it), `--split`'s twin in
    /// a training run, and the chunk size a `-b` run cuts its input into.
    pub block_size: Option<u64>,
    /// `-i#`: seconds each benchmark is allowed to run. Zero means the reference's one-millisecond
    /// budget, which in practice is a single pass over the input.
    pub bench_seconds: u32,
    /// `-e#`: the last level of a benchmark range. `None` is the reference's `MINCLEVEL - 1`
    /// sentinel, which the run resolves to the first level.
    pub bench_level_last: Option<u32>,
    /// `-d` in a `-b` run: benchmark decompression only. The reference's `benchParams.mode` is
    /// set by every `-d`, and only the `-b` operation reads it.
    pub bench_decode_only: bool,
    /// `-S`: benchmark each named file separately instead of as one set.
    pub bench_separate: bool,
    /// `-T#`/`--threads`: the requested worker count, or `None` when only the reference's default
    /// applies. The frame layout does not depend on the number - the layout is the same for every
    /// count, and only the number of jobs in flight changes. The field also feeds the reference's
    /// messages and the `-T0`/`--single-thread` distinction.
    pub threads: Option<u32>,
    /// `--single-thread`, as opposed to `-T0`. The reference treats them differently: `-T0` asks
    /// for as many workers as the machine has, so it is the MT layout with real workers, while
    /// `--single-thread` really means zero workers and the single-threaded frame.
    pub single_thread: bool,
    /// Whether `-T`/`--threads` last asked for a count other than one. `--single-thread` also stores
    /// zero in [`Self::threads`] but does not set this: the reference's decompression warning keys
    /// on `setThreads_non1`, which only the two thread-count spellings touch.
    pub threads_non1: bool,
    /// `--rsyncable`: accepted when workers were asked for, refused verbatim when the run is
    /// explicitly single-threaded, exactly as `FIO_setRsyncable` does.
    pub rsyncable: bool,
    /// `--adapt[=min=#,max=#]`: the clamped adaptation range, `None` when the flag is absent.
    ///
    /// A build without `ZSTD_MULTITHREAD` accepts the flag and changes nothing: the adaptation
    /// loop is inside the worker's job handler (`fileio.c:1935-2022`, under
    /// `zfp.currentJobID > 1`, "only possible if nbWorkers >= 1"), so the frame is byte-identical
    /// to a run without it. The range is kept because `-vvvv` prints it.
    pub adapt: Option<(i32, i32)>,
    /// `--row-match-finder` / `--no-row-match-finder`: `ZSTD_c_useRowMatchFinder`.
    ///
    /// `None` is the reference's `ZSTD_ps_auto`, which is what every level normally runs: the row
    /// finder for `greedy`/`lazy`/`lazy2` with a window above 14 bits, the hash chain below that.
    /// `Some` forces the answer, and only those three strategies have an answer to force - see
    /// `CompressionParameters::with_row_match_finder`.
    pub row_match_finder: Option<bool>,
    /// `-c`: write to standard output.
    pub to_stdout: bool,
    /// `-o FILE`.
    pub output: Option<PathBuf>,
    /// `-f`: overwrite without asking, follow links.
    pub force: bool,
    /// `--rm`.
    pub remove_source: bool,

    /// `--[no-]check` and `-C`: whether the frame carries the XXH64 checksum. `None` keeps the
    /// default, which is on.
    pub checksum_flag: Option<bool>,
    /// `--[no-]pass-through`, `None` means "not given", and then the reference's default applies:
    /// pass-through is on when writing to standard output with `-f`, which is what makes
    /// `zstdcat file-without-a-frame` print the file unchanged.
    pub pass_through: Option<bool>,
    /// `-D FILE`: the dictionary to decompress with. `None` is no dictionary, which the reference
    /// spells as an absent `dictFileName`.
    ///
    /// Kept as a path rather than a loaded `Dictionary` because parsing must not touch the file: a
    /// run that ends in a usage error should not have opened anything, and the reference reads the
    /// dictionary in `FIO_loadDecompressDictionary` after the arguments are settled.
    pub dictionary: Option<PathBuf>,
    /// `--patch-from=FILE` / `--patch-apply=FILE`: the reference file the encoder uses as a
    /// prefix, or the decoder as its history.
    ///
    /// One field for both spellings because the reference keeps one variable
    /// (`patchFromDictFileName`) and gives it to the same machinery in both directions; the
    /// spelling decides the direction (`--patch-apply` is `-d`) and the decoder's memory ceiling,
    /// both settled at parse time.
    ///
    /// This is deliberately *not* [`Self::dictionary`]: `-D` loads a dictionary (a formatted file
    /// has its header parsed and its id used), while a patch is a verbatim prefix - its bytes are
    /// history, no header is read and the frame names no id. The two are also mutually exclusive,
    /// which the reference states after the argument loop.
    pub patch_from: Option<PathBuf>,
    /// `-q` count.
    pub quiet: u8,
    /// `--[no-]progress`.
    pub progress: ProgressSetting,
    /// How many files this run was given (`fCtx->nbFilesTotal`).
    ///
    /// Set by `main` once the input list is expanded. It decides whether the summary is per file or
    /// one line for the run, which is the reference's `FIO_shouldDisplayFileSummary`.
    pub file_count: usize,
    /// `--fake-stderr-is-console`: the reference's own test hook, which makes `UTIL_isConsole` say
    /// yes for stderr without one. Its `cli-tests` drive the progress paths through it.
    pub fake_stderr_is_console: bool,
    /// `--output-dir-flat`: every output goes into this directory, without the input's own path.
    pub output_dir: Option<PathBuf>,
    /// Whether the program was invoked under the gzip name, which is what makes `--best` and
    /// `-n`/`--no-name` meaningful (`zstdcli.c:1043`). They are refused under any other name,
    /// because the reference's `--best` lives inside that `exeNameMatch` block.
    pub gzip_name: bool,
    /// Set when `--rm` (or a name preset that implies it) was switched off because the output is
    /// the console; the reference says so at display level 3.
    pub stdout_rm_note: bool,
    /// `--output-dir-mirror`: the input's own path is reproduced under this root, so `a/b/x`
    /// becomes `ROOT/a/b/x.zst`.
    pub output_dir_mirror: Option<PathBuf>,
    /// `--exclude-compressed`: skip an input that is already a zstd file.
    pub exclude_compressed: bool,
    /// `-M`, `--memory`, `--memlimit*`: the memory ceiling, in bytes, resolved from a 32-bit
    /// number with the reference's suffixes (`K`, `KB`, `KiB`, `M`, `MB`, `MiB`, `G`, `GB`, `GiB`).
    pub memory_limit: Option<u32>,
    /// `-v` count.
    pub verbose: u8,
    /// `-r`.
    pub recursive: bool,
    /// Files to act on; empty means standard input.
    pub files: Vec<PathBuf>,
    /// Keys accepted with no effect, already worded for the user.
    pub notes: Vec<String>,
    /// Lines printed exactly as written, at display level 2 and above.
    ///
    /// The reference prints its `ZSTD_CLEVEL` diagnostics with a bare `DISPLAYLEVEL(2, ...)`, with
    /// no `Warning :` prefix and no `zstd: `, so they cannot go through `warnings` or `notes`.
    pub verbatim: Vec<String>,
    /// `Warning :` lines, one per key whose value had to be corrected. Kept apart from `notes`
    /// because the reference gives them a different prefix and a different severity.
    pub warnings: Vec<String>,
    /// Keys whose effect cannot be delivered, with the effect and the reason.
    pub unsupported: Vec<(&'static str, Effect, &'static str)>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mode: Mode::Compress,
            level: Level::default(),
            verbatim: Vec::new(),
            format: OutputFormat::default(),
            ultra: false,
            show_default_cparams: false,
            long: None,
            content_size: None,
            literal_compression: None,
            stream_size: None,
            size_hint: None,
            zstd: ZstdParameters::default(),
            target_c_block_size: None,
            trainer: None,
            max_dict_size: None,
            split: None,
            dict_id: None,
            no_dict_id: false,
            block_size: None,
            bench_seconds: 3,
            bench_level_last: None,
            bench_decode_only: false,
            bench_separate: false,
            threads: None,
            single_thread: false,
            threads_non1: false,
            rsyncable: false,
            adapt: None,
            row_match_finder: None,
            to_stdout: false,
            output: None,
            force: false,
            remove_source: false,
            checksum_flag: None,
            pass_through: None,
            quiet: 0,
            progress: ProgressSetting::Auto,
            fake_stderr_is_console: false,
            file_count: 0,
            dictionary: None,
            patch_from: None,
            output_dir: None,
            gzip_name: false,
            stdout_rm_note: false,
            output_dir_mirror: None,
            exclude_compressed: false,
            memory_limit: None,
            verbose: 0,
            recursive: false,
            files: Vec::new(),
            notes: Vec::new(),
            warnings: Vec::new(),
            unsupported: Vec::new(),
        }
    }
}

impl Options {
    /// The worker count the run behaves as if it had. The reference's build without
    /// `ZSTD_MULTITHREAD` defaults `init_nbWorkers` to 1 and stores whatever `-T` asked for, so an
    /// unset count is one worker and only an explicit 0 (`-T0`, `--single-thread`) means none.
    pub fn effective_threads(&self) -> u32 {
        // `-T0` is "auto", not "none": the reference resolves it to the machine's core count, so
        // any run that did not spell `--single-thread` has at least one worker. The number itself
        // never reaches the frame; it only decides which of the two layouts is written.
        if self.single_thread {
            0
        } else {
            1
        }
    }

    /// The number of worker threads this run asks for.
    ///
    /// The layout does not depend on it, but the time does: the reference's build starts at one
    /// worker (`init_nbWorkers = 1`), `-T0` resolves to the machine's parallelism, and `-T#` is
    /// the number itself. `--single-thread` is zero and selects the single-threaded frame, which
    /// has no jobs to run.
    pub fn worker_count(&self) -> u32 {
        if self.single_thread {
            return 0;
        }
        match self.threads {
            None => 1,
            Some(0) => std::thread::available_parallelism()
                .map(|count| count.get() as u32)
                .unwrap_or(1),
            Some(count) => count,
        }
    }

    /// Whether `--rsyncable` names the one combination `FIO_setRsyncable` refuses.
    pub fn rsyncable_conflict(&self) -> bool {
        self.rsyncable && self.effective_threads() == 0
    }

    /// The frame-changing refusals, which have to be raised before any file is touched.
    pub fn refusals(&self) -> Vec<(&'static str, Effect, &'static str)> {
        let refusals: Vec<_> = self
            .unsupported
            .iter()
            .copied()
            .filter(|(_, effect, _)| *effect != Effect::None)
            .collect();
        // `-D FILE` is honoured on both directions now: the decoder reads dictionaries with `add_dict`,
        // and the encoder seeds its window with the content and names the id in the header.
        refusals
    }

    /// The training run's parameters, or `None` when this is not a training run.
    ///
    /// `--train` alone is legitimate and means "defaults": fastCover, 110 KB ceiling, one file per
    /// sample. The individual keys are resolved here rather than where they are read, because any
    /// of them may appear on either side of `--train`.
    pub fn training(&self) -> Option<Training> {
        if self.mode != Mode::Train {
            return None;
        }
        Some(Training {
            trainer: self.trainer.unwrap_or_default(),
            max_dict_size: self.max_dict_size.unwrap_or(110 * 1024),
            // `--split` wins over `-B` only because it is the documented name; the reference stores
            // both into the same `chunkSize` variable, so at most one of them is ever given.
            split: self.split.or(self.block_size.map(|n| n as usize)),
            dict_id: self.dict_id,
        })
    }
}

/// The presets the reference applies from its own name, before any argument is read.
///
/// `zstdcli.c` does this with `exeNameMatch(programName, ZSTD_ZCAT)` and friends, so a symlink named
/// `zstdcat` decompresses to standard output without being told to. Scripts and `cli-tests` rely on
/// it: `zstd-symlinks/zstdcat.sh` invokes the binary by that name and expects the data on stdout.
///
/// `unzstd` decompresses and nothing more; `zstdcat`/`zcat`/`gzcat` decompress to stdout, overwrite,
/// follow links and lower the display level to 1, which is the reference's own preset.
pub fn apply_name_presets(options: &mut Options, program: &std::ffi::OsStr) {
    let name = std::path::Path::new(program)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // `exeNameMatch` ignores a trailing `.exe`, which is what makes this work on Windows builds.
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    match name {
        "unzstd" => options.mode = Mode::Decompress,
        // The family presets, from `zstdcli.c:965-976`: each name sets a suffix, a compression
        // type and whether the source is removed, and the two gzip names also set level 6 - gzip's
        // own default, not zstd's 3. `exeNameMatch` compares a prefix, so `gzip.exe` and `gzip2`
        // would both match; the names are listed explicitly because that is what a shell symlink
        // is called here, and a name this does not recognise keeps zstd's behaviour.
        "gzip" => {
            options.format = OutputFormat::Gzip;
            options.level = Level::Numeric(6);
            options.remove_source = true;
            options.gzip_name = true;
        }
        "gunzip" => {
            options.mode = Mode::Decompress;
            options.remove_source = true;
        }
        "zstdcat" | "zcat" | "gzcat" => {
            options.mode = Mode::Decompress;
            options.to_stdout = true;
            options.force = true;
            // `zstdcat` also enables pass-through, so a file that is not a frame is copied
            // unchanged instead of being refused.
            options.pass_through = Some(true);
            // The reference sets its display level to 1 here, which is one `-q`.
            options.quiet = options.quiet.max(1);
        }
        "lzma" => {
            options.format = OutputFormat::Lzma;
            options.remove_source = true;
        }
        "unlzma" => {
            options.mode = Mode::Decompress;
            options.format = OutputFormat::Lzma;
            options.remove_source = true;
        }
        "xz" => {
            options.format = OutputFormat::Xz;
            options.remove_source = true;
        }
        "unxz" => {
            options.mode = Mode::Decompress;
            options.format = OutputFormat::Xz;
            options.remove_source = true;
        }
        "lz4" => options.format = OutputFormat::Lz4,
        "unlz4" => {
            options.mode = Mode::Decompress;
            options.format = OutputFormat::Lz4;
        }
        _ => {}
    }
}

/// Parse `argv` (without the program name), the way `zstdcli.c` does.
#[cfg(test)]
pub fn parse<I: IntoIterator<Item = std::ffi::OsString>>(args: I) -> Result<Options, ParseError> {
    parse_named(std::ffi::OsStr::new("zstd"), args)
}

/// The same parse, with the presets of `program` applied first - the reference's order, where
/// `exeNameMatch` runs before the argument loop so an explicit argument still wins.
pub fn parse_named<I: IntoIterator<Item = std::ffi::OsString>>(
    program: &std::ffi::OsStr,
    args: I,
) -> Result<Options, ParseError> {
    let mut options = Options::default();
    apply_name_presets(&mut options, program);
    // `init_cLevel` (`zstdcli.c:793`): the environment picks the starting level, and any `-#` or
    // `--fast` on the command line overrides it, because those assign `options.level` later in the
    // loop.
    apply_environment_level(&mut options);
    // `g_displayLevel` is a global in the reference and it is read by `badUsage` *while* the
    // arguments are still being parsed, so the level a refused key sees is the one reached by the
    // keys before it. `-q --bogus` prints one line, `--bogus -q` prints the usage block too.
    display_level_at_parse_store(options.display_level());
    let mut args: Vec<std::ffi::OsString> = args.into_iter().collect();
    args.reverse();
    // A stack, so `-o` can take the next argument without an index to thread through.
    let mut rest = args;

    while let Some(argument) = rest.pop() {
        let text = argument.to_string_lossy().into_owned();
        if text == "--" {
            // Everything after this is a file, including things that look like keys. `rest` is a
            // reversed stack, so draining it yields the tail backwards.
            let mut tail: Vec<PathBuf> = rest.drain(..).map(PathBuf::from).collect();
            tail.reverse();
            options.files.extend(tail);
            break;
        }
        if text == "-" {
            // Standard input, spelled as a file.
            options.files.push(PathBuf::from("-"));
            continue;
        }
        if let Some(long) = text.strip_prefix("--") {
            apply_long(&mut options, long, &text, &mut rest)?;
        } else if let Some(short) = text.strip_prefix('-') {
            apply_short(&mut options, short, &text, &mut rest)?;
        } else {
            options.files.push(PathBuf::from(argument));
        }
    }
    resolve(&mut options);
    Ok(options)
}

/// The reference's own corrections, applied once every key has been read.
///
/// `zstd` does not reject a level that is too high: it prints `Warning : compression level higher
/// than max, reduced to 19` and carries on (`-99` works, `tests/playTests.sh` says so). It does
/// reject a number that does not fit (`-5000000000`: `numeric value overflows 32-bit unsigned
/// int`), and `--fast=200000` is accepted and clamped to `(U32)-ZSTD_minCLevel()` = 131072
/// (`zstdcli.c:1179-1183`). Reproducing the corrections keeps a script that asks for `-99`
/// working; inventing refusals would not.
impl Options {
    /// `passThrough = prefs->overwrite && !strcmp(dstFileName, stdoutmark)` when the flag was not
    /// given: the reference passes a non-frame through only when it would have written to standard
    /// output and is allowed to overwrite.
    /// The reference's `g_displayLevel`: it starts at 2, `-v` adds one and `-q` takes one away, and
    /// several messages - the summary line included - are gated on the value rather than on a flag.
    pub fn display_level(&self) -> i16 {
        2 + i16::from(self.verbose) - i16::from(self.quiet)
    }

    /// Whether an input this build cannot read is copied unchanged - `FIO_decompressDstFile`'s
    /// `passThrough = prefs->overwrite && dstFileName == stdoutmark`, plus the explicit flag.
    ///
    /// `to_stdout` is not just `-c`: a decompression whose input is standard input writes to
    /// standard output by default, and `zstd -df < file` passes the file through for that reason.
    /// Passing it in keeps this a question about the *job*, which is what the reference asks too.
    /// The same rule for one job, whose destination is known.
    pub fn passes_through_to(&self, to_stdout: bool) -> bool {
        self.pass_through.unwrap_or(self.force && to_stdout)
    }
}

/// `g_displayLevel` as `badUsage` sees it: the level reached so far, not the final one.
///
/// The reference keeps this in a global that `zstdcli.c:326-327` reads while the arguments are
/// still being read, so a refused key prints the usage block only when `-q` has not come before it.
/// A process reads its own arguments once, so a single cell is enough; the parser resets it on
/// entry so a second parse in one process starts from the same place.
static DISPLAY_LEVEL_AT_PARSE: std::sync::atomic::AtomicI16 = std::sync::atomic::AtomicI16::new(2);

fn display_level_at_parse_store(level: i16) {
    DISPLAY_LEVEL_AT_PARSE.store(level, std::sync::atomic::Ordering::Relaxed);
}

/// The display level when the parser stopped, for the caller that has to print the refusal.
pub fn display_level_at_parse() -> i16 {
    DISPLAY_LEVEL_AT_PARSE.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn resolve(options: &mut Options) {
    // `zstdcli.c:1603`: a run whose output is the console does not remove its sources - `--rm`,
    // and the presets that imply it (the `gzip`, `xz` and `lzma` names), are switched off, and the
    // note is printed at level 3. Measured: without this, `gzip -c file` deleted `file`, which is
    // what `compression/basic.sh` catches by testing that the input still exists afterwards.
    if options.remove_source
        && (options.to_stdout || options.output.as_deref() == Some(Path::new("-")))
    {
        options.remove_source = false;
        options.stdout_rm_note = true;
    }
    // The ceilings are checked from the top of the axis down, and `--ultra` decides which one
    // applies: without it 19 is the maximum even if the number says 22 or 99.
    // The second sentence is the reference's, verbatim, including its trailing space. It is printed
    // with the `Warning : ` prefix - the odd space before the colon is the reference's too.
    const SENTENCE: &str =
        "Specify --ultra to raise the limit to 22 and use --long=31 for maximum \
        compression. Note that this requires high amounts of memory, and the resulting data might \
        be rejected by third-party decoders and is therefore only recommended for archival \
        purposes.";
    match options.level {
        Level::Numeric(level) if level > 19 && !options.ultra => {
            options.level = Level::Numeric(19);
            options.warnings.push(format!(
                "compression level higher than max, reduced to 19. {SENTENCE}"
            ));
        }
        Level::Numeric(level) if level > 22 => {
            options.level = Level::Numeric(22);
            options.warnings.push(format!(
                "compression level higher than max, reduced to 22. {SENTENCE}"
            ));
        }
        // The reference clamps the acceleration silently: `--fast=2000` prints nothing.
        // `maxFast` is `(U32)-ZSTD_minCLevel()` (`zstdcli.c:1179`), and in 1.6.0 that is
        // `ZSTD_TARGETLENGTH_MAX` = `ZSTD_BLOCKSIZE_MAX` = 131072 (`lib/zstd.h:1377`), not the
        // legacy format's 999.
        Level::Fast(acceleration) if acceleration > -ruzstd::encoding::NumericLevel::MIN => {
            options.level = Level::Fast(-ruzstd::encoding::NumericLevel::MIN);
        }
        _ => {}
    }
    // `zstdcli.c:1649-1650`: the level itself is pulled into the clamped adaptation range
    // (`if (adaptMin > cLevel) cLevel = adaptMin; if (adaptMax < cLevel) cLevel = adaptMax;`),
    // so `--adapt=min=1,max=5 -19` compresses at 5 even though a single-threaded run never
    // adapts. Measured against the no-MT reference on 2 MB: `--adapt=min=1,max=5 -19` and `-5`
    // are byte-identical, and `-19` alone is not.
    //
    // The floor is `ZSTD_minCLevel()` = -131072, which is now the fast axis's floor too
    // (`NumericLevel::MIN`), so a range below it is pulled to -131072 exactly as the reference's
    // `if (adaptMax < cLevel) cLevel = adaptMax` does after `parseAdaptParameters` clamped both
    // bounds. What `--adapt` puts in the frame is the window (see the note in `compress_file`);
    // the level only decides the frame's contents.
    if let Some((min, max)) = options.adapt {
        let level = options.level.number();
        let floor = ruzstd::encoding::NumericLevel::MIN;
        let clamped = level.clamp(min.max(floor), max.max(floor));
        if clamped != level {
            options.level = Level::Numeric(clamped);
        }
    }

    // `--long` is accepted only where this build can honour it. Both refusals below are by name and
    // with the number, because the alternative is a frame that looks like it used the flag.
    if let Some(window_log) = options.long {
        // `ZSTD_WINDOWLOG_MAX_64`: the reference refuses above 31 and so does this. The bound is
        // the format's, not the matcher's - `MAX_WINDOW_BLOCKS` is 16 384 blocks, which is exactly
        // window log 31.
        const MAX_WINDOW_LOG: u32 = 31;
        if window_log > MAX_WINDOW_LOG {
            options.long = None;
            options.unsupported.push((
                "--long",
                Effect::Frame,
                "--long above 31 is not a window the format can express: the window descriptor \
                 carries an exponent up to 31, and the reference refuses the same values",
            ));
        }
    }
}

/// A long key: `--name`, `--name=value`, or `--name value` for the ones that take an argument.
fn apply_long(
    options: &mut Options,
    body: &str,
    whole: &str,
    rest: &mut Vec<std::ffi::OsString>,
) -> Result<(), ParseError> {
    let (name, value) = match body.split_once('=') {
        Some((name, value)) => (name, Some(value.to_string())),
        None => (body, None),
    };
    let value_or_next =
        |rest: &mut Vec<std::ffi::OsString>, _flag: &str| -> Result<String, ParseError> {
            match rest.pop() {
                Some(next) => Ok(next.to_string_lossy().into_owned()),
                None => Err(ParseError::Fatal("missing command argument ".to_string())),
            }
        };

    match name {
        // Long spellings the reference accepts but does not list in `-H`: `playTests.sh` itself uses
        // `--stdout` and `--decompress`, so a script written against `zstd` will.
        "stdout" => options.to_stdout = true,
        "decompress" => options.mode = Mode::Decompress,
        "compress" => options.mode = Mode::Compress,
        "force" => options.force = true,
        "show-default-cparams" => options.show_default_cparams = true,
        "keep" => (),
        "quiet" => {
            options.quiet = options.quiet.saturating_add(1);
            display_level_at_parse_store(options.display_level());
        }
        "verbose" => {
            options.verbose = options.verbose.saturating_add(1);
            display_level_at_parse_store(options.display_level());
        }
        "recursive" => options.recursive = true,
        "version" => options.mode = Mode::Version,
        "help" => options.mode = Mode::FullHelp,
        "fast" => {
            let acceleration = match &value {
                Some(raw) => read_number("--fast", raw)?,
                None => 1,
            };
            if acceleration < 1 {
                return Err(ParseError::Incorrect("--fast=0".to_string()));
            }
            options.level = Level::Fast(acceleration);
        }
        "ultra" => options.ultra = true,
        // `--best` under the gzip name only (`zstdcli.c:1044`): `-9`, gzip's own ceiling.
        "best" if options.gzip_name => options.level = Level::Numeric(9),
        // `--no-name`: accepted and ignored, because this gzip member never carries FNAME - the
        // reference's does not either, which is what `gzip-compat.sh` greps for.
        "no-name" if options.gzip_name => (),
        // `--max` (`zstdcli.c:1066`): `ultra = 1`, `ldmFlag = 1`, and `setMaxCompression` - the
        // extreme row for every parameter. On a 64-bit build the reference applies it; only a 32-bit
        // one refuses.
        //
        // The level is 22 with `--ultra` implied, which is byte-identical to the reference's `--max`
        // for a source the size of a window or smaller (measured on `datagen`'s default 64 KiB).
        // The long-distance matcher half is not engaged: this engine's LDM still differs from the
        // reference's at the btultra2 search level 22 uses, so a larger source would compress
        // differently. `docs/cli-parity.md` records that against `compression/levels.sh` rather than
        // letting the flag look fully honoured.
        "max" => {
            options.ultra = true;
            options.level = Level::Numeric(22);
        }
        "rm" => options.remove_source = true,
        "check" => options.checksum_flag = Some(true),
        "no-check" => options.checksum_flag = Some(false),
        "test" => options.mode = Mode::Test,
        // `--long[=#]`: the value is optional and attached, never a separate argument -
        // `longCommandWArg` matches the whole word, so `--long 18` leaves `18` to be read as the
        // next argument, which here makes it an input file. `--long` alone means window log 27
        // (`g_defaultMaxWindowLog`), and the flag also raises the level ceiling as `--ultra does`.
        "long" => {
            options.long = Some(match &value {
                Some(raw) => read_number("--long", raw)? as u32,
                None => 27,
            });
            options.ultra = true;
        }
        // `FIO_setPassThroughFlag`: `--pass-through` copies an input that is not a frame as-is,
        // `--no-pass-through` refuses it. The default is resolved in `Options::passes_through_to`.
        // `--memory` and its two aliases: the number carries the reference's suffixes, so `32LB`
        // is an incorrect parameter and `4G` overflows a 32-bit unsigned int.
        // `--output-dir-flat`: the reference refuses an empty name with this exact sentence, and
        // uses the directory for every input without keeping the input's own path.
        "output-dir-flat" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, "")?,
            };
            if raw.is_empty() {
                return Err(ParseError::Fatal(
                    "output dir cannot be empty string (did you mean to pass '.' instead?)"
                        .to_string(),
                ));
            }
            options.output_dir = Some(PathBuf::from(raw));
        }
        // `--output-dir-mirror`: the input's own path is reproduced under this root, so `a/b/x`
        // becomes `ROOT/a/b/x.zst`. The empty name is refused with the same sentence as
        // `--output-dir-flat`, because both go through `FIO_setOutputDir`.
        "output-dir-mirror" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, "")?,
            };
            if raw.is_empty() {
                return Err(ParseError::Fatal(
                    "output dir cannot be empty string (did you mean to pass '.' instead?)"
                        .to_string(),
                ));
            }
            options.output_dir_mirror = Some(PathBuf::from(raw));
        }
        "exclude-compressed" => options.exclude_compressed = true,
        "memory" | "memlimit" | "memlimit-decompress" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, "")?,
            };
            options.memory_limit = Some(read_size(&format!("--{name}"), &raw)?);
        }
        "pass-through" => options.pass_through = Some(true),
        "no-pass-through" => options.pass_through = Some(false),
        // `--adapt[=min=#,max=#]`: a build without `ZSTD_MULTITHREAD` accepts the flag and
        // validates the bounds exactly as `parseAdaptParameters` does, but the adaptation itself
        // lives in the worker's job handler (`fileio.c:1935-2022`, guarded by
        // `zfp.currentJobID > 1`), which a single-threaded run never enters. So the clamped bounds
        // are kept - they are what `-vvvv` reports - and the frame is the one without the flag.
        "adapt" => {
            options.adapt = Some(match &value {
                Some(raw) => parse_adapt_parameters(raw, whole)?,
                None => (MIN_ADAPT_LEVEL, MAX_ADAPT_LEVEL),
            });
        }
        // `ZSTD_c_useRowMatchFinder`, both spellings. Not `record`ed: the choice is real in this
        // port - the row finder and the hash chain are both implemented and already swap on the
        // resolved flag - so these are honoured rather than refused.
        "content-size" => options.content_size = Some(true),
        "no-content-size" => options.content_size = Some(false),
        "row-match-finder" => options.row_match_finder = Some(true),
        "no-row-match-finder" => options.row_match_finder = Some(false),
        "single-thread" => {
            options.single_thread = true;
            options.threads = Some(0);
        }
        "rsyncable" => options.rsyncable = true,
        "threads" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, "--threads")?,
            };
            let threads = read_u32("--threads", &raw)?;
            options.single_thread = false;
            options.threads = Some(threads);
            options.threads_non1 = threads != 1;
        }
        "jobsize" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, "--jobsize")?,
            };
            options.block_size = Some(u64::from(read_size("--jobsize", &raw)?));
        }
        // The reference accepts any field here and only `logical` changes a choice; with
        // multithreading compiled out that choice is never read, so the field is parsed and dropped.
        "auto-threads" => {
            if value.is_none() {
                value_or_next(rest, "--auto-threads")?;
            }
        }
        "asyncio" => record(options, "--asyncio"),
        "no-asyncio" => record(options, "--no-asyncio"),
        "no-dictID" => options.no_dict_id = true,
        "compress-literals" => options.literal_compression = Some(true),
        "no-compress-literals" => options.literal_compression = Some(false),
        "progress" => options.progress = ProgressSetting::Always,
        "no-progress" => options.progress = ProgressSetting::Never,
        "fake-stderr-is-console" => options.fake_stderr_is_console = true,
        "sparse" | "no-sparse" => record(options, &format!("--{name}")),
        "priority" => {
            if value.is_none() {
                value_or_next(rest, "--priority")?;
            }
            record(options, "--priority");
        }
        "stream-size" => {
            let raw = match value {
                Some(raw) => raw,
                None => value_or_next(rest, whole)?,
            };
            options.stream_size = Some(u64::from(read_size("--stream-size", &raw)?));
        }
        "size-hint" => {
            let raw = match value {
                Some(raw) => raw,
                None => value_or_next(rest, whole)?,
            };
            options.size_hint = Some(u64::from(read_size("--size-hint", &raw)?));
        }
        // `ZSTD_c_targetCBlockSize`. The reference clamps a non-zero value up to
        // `ZSTD_TARGETCBLOCKSIZE_MIN` (1340) and lets the library reject the upper bound at
        // compression time; `0` is "not set". The splitter reads it as the budget for the blocks
        // one match pass is divided into.
        "target-compressed-block-size" => {
            let raw = match value {
                Some(raw) => raw,
                None => value_or_next(rest, whole)?,
            };
            options.target_c_block_size = Some(read_size(&format!("--{name}"), &raw)?);
        }
        // `--zstd=`: the reference's `parseCompressionParameters` (`zstdcli.c:650-676`). Every
        // value is optional and attached; there is no separate-argument spelling.
        "zstd" => {
            let Some(raw) = value else {
                return Err(ParseError::Incorrect(whole.to_string()));
            };
            parse_zstd_parameters(&raw, whole, options)?;
        }
        // Both are training keys; outside `--train` the reference stores them and never reads them,
        // so accepting the number without a run is the reference's own behaviour, not a silent
        // ignore on our side.
        "maxdict" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, "--maxdict")?,
            };
            options.max_dict_size = Some(read_size("--maxdict", &raw)? as usize);
        }
        "dictID" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, "--dictID")?,
            };
            options.dict_id = Some(read_number("--dictID", &raw)? as u32);
        }
        "format" => {
            let format = match value {
                Some(value) => value,
                None => value_or_next(rest, "--format")?,
            };
            match format.as_str() {
                // The reference's default, stated explicitly.
                "zstd" => note(options, "--format=zstd", "this is the default format"),
                #[cfg(feature = "zlib")]
                "gzip" => options.format = OutputFormat::Gzip,
                #[cfg(not(feature = "zlib"))]
                "gzip" => options.unsupported.push((
                    "--format",
                    Effect::Frame,
                    "--format=gzip is not compiled in: this build has no zlib codec",
                )),
                #[cfg(feature = "lz4")]
                "lz4" => options.format = OutputFormat::Lz4,
                #[cfg(not(feature = "lz4"))]
                "lz4" => options.unsupported.push((
                    "--format",
                    Effect::Frame,
                    "--format=lz4 is not compiled in: this build has no lz4 codec",
                )),
                #[cfg(feature = "lzma")]
                "xz" => options.format = OutputFormat::Xz,
                #[cfg(not(feature = "lzma"))]
                "xz" => options.unsupported.push((
                    "--format",
                    Effect::Frame,
                    "--format=xz is not compiled in: this build has no LZMA2 codec",
                )),
                #[cfg(feature = "lzma")]
                "lzma" => options.format = OutputFormat::Lzma,
                #[cfg(not(feature = "lzma"))]
                "lzma" => options.unsupported.push((
                    "--format",
                    Effect::Frame,
                    "--format=lzma is not compiled in: this build has no LZMA1 codec",
                )),
                // A typo also lands here. Naming the accepted values is more useful than calling the
                // value unimplemented, which would suggest it exists somewhere.
                "" => options.unsupported.push((
                    "--format",
                    Effect::Frame,
                    "--format needs a value: zstd, gzip, lz4, xz or lzma",
                )),
                _ => options.unsupported.push((
                    "--format",
                    Effect::Frame,
                    "unknown value; the reference accepts zstd, gzip, xz, lzma and lz4",
                )),
            }
        }
        // `parseCoverParameters` / `parseFastCoverParameters` accept `k=`, `d=`, `steps=`, `split=`,
        // `shrink[=#]` (plus `f=` and `accel=` for the fast variant) and refuse anything else, so
        // `steps32` - a missing `=` - is an `Incorrect parameter` there.
        "train-cover" | "train-fastcover" => {
            if let Some(raw) = &value {
                let fast = name == "train-fastcover";
                check_cover_parameters(raw, fast)
                    .map_err(|()| ParseError::Incorrect(whole.to_string()))?;
            }
            options.mode = Mode::Train;
            options.trainer = Some(if name == "train-fastcover" {
                Trainer::FastCover
            } else {
                Trainer::Cover
            });
        }
        // `--train` is fastCover in the reference (`zstdcli.c:945` starts at `dict = fastCover`),
        // not legacy - a fact only a run shows, since the fastCover path is the one that prints
        // `f=` and `accel=`.
        "train" => {
            options.mode = Mode::Train;
            options.trainer.get_or_insert(Trainer::FastCover);
        }
        // `--train-legacy=#` carries a selectivity level; without one the trainer's default is used.
        "train-legacy" => {
            options.mode = Mode::Train;
            options.trainer = Some(Trainer::Legacy);
        }
        // `--split` and its hidden alias `--block-size` both feed the reference's `chunkSize`.
        "split" | "block-size" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, &format!("--{name}"))?,
            };
            options.block_size = Some(u64::from(read_size(&format!("--{name}"), &raw)?));
        }
        // `--patch-from=FILE` and `--patch-apply=FILE` (`zstdcli.c:1153-1154`). The first raises
        // the level ceiling as `--ultra` does, because a patch is usually asked for at the top
        // levels. The second is the decompressing spelling and raises the decoder's memory ceiling
        // to `ZSTD_WINDOWLOG_MAX`, since the frame may name a window the default limit refuses.
        "patch-from" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, "--patch-from")?,
            };
            options.patch_from = Some(PathBuf::from(raw));
            options.ultra = true;
        }
        "patch-apply" => {
            let raw = match &value {
                Some(raw) => raw.clone(),
                None => value_or_next(rest, "--patch-apply")?,
            };
            options.patch_from = Some(PathBuf::from(raw));
            options.mode = Mode::Decompress;
            // `memLimit = 1U << ZSTD_WINDOWLOG_MAX`, which is 2^31 on every platform the
            // reference builds for. A later `-M` still wins, because the reference assigns both
            // while walking the arguments.
            options.memory_limit = Some(1u32 << 31);
        }
        "filelist" => record(options, "--filelist"),
        "trace" => {
            // `--trace LOG` takes its file name as the next argument when it is not `=`.
            if value.is_none() {
                let _ = value_or_next(rest, "--trace")?;
            }
            record(options, "--trace");
        }
        "trace-file-stat" => record(options, "--trace-file-stat"),
        "fake-stdin-is-console" => record(options, "--fake-stdin-is-console"),
        "fake-stdout-is-console" => record(options, "--fake-stdout-is-console"),
        // `ZSTD_dictLoadMethod_e`: the dictionary ends up in memory either way.
        "mmap-dict" | "no-mmap-dict" => {}
        _other => return Err(ParseError::Incorrect(whole.to_string())),
    }
    Ok(())
}

/// A short key or a cluster of them: `-19`, `-dcv`, `-o file`, `-ofile`.
fn apply_short(
    options: &mut Options,
    body: &str,
    _whole: &str,
    rest: &mut Vec<std::ffi::OsString>,
) -> Result<(), ParseError> {
    let mut chars = body.char_indices().peekable();
    while let Some((index, letter)) = chars.next() {
        // `-#` is the level, and the reference keeps walking the cluster afterwards: `-7f` is level
        // seven with `--force`, not a malformed level. `readU32FromChar` takes every following
        // digit, so `-19f` is level nineteen and force.
        if letter.is_ascii_digit() {
            let digits: String = body[index..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            // No range check here: a level past the maximum is reduced, not refused, and that
            // correction is `resolve`'s job.
            options.level = Level::Numeric(read_number("-#", &digits)?);
            for _ in 1..digits.len() {
                chars.next();
            }
            continue;
        }
        // The argument of a key that takes one: the rest of this cluster, or the next argument.
        let mut take_value = |rest: &mut Vec<std::ffi::OsString>| -> Result<String, ParseError> {
            let tail: String = body[index + letter.len_utf8()..].to_string();
            if !tail.is_empty() {
                // Consume the cluster: the argument is the rest of it.
                while chars.next().is_some() {}
                return Ok(tail);
            }
            match rest.pop() {
                Some(next) => Ok(next.to_string_lossy().into_owned()),
                None => Err(ParseError::Fatal("missing command argument ".to_string())),
            }
        };
        match letter {
            'd' => {
                // In a `-b` run `-d` only picks the decode-only benchmark; the operation stays
                // the benchmark. The reference's `case 'd'` does exactly this.
                options.bench_decode_only = true;
                if options.mode != Mode::Bench {
                    options.mode = Mode::Decompress;
                }
            }
            'z' => options.mode = Mode::Compress,
            'c' => options.to_stdout = true,
            // `-C` is the reference's short spelling of `--check`; `-c` above is stdout.
            'C' => options.checksum_flag = Some(true),
            'f' => options.force = true,
            'k' => (), // preserve the source: our behaviour already
            // `-n`/`--no-name`: gzip's "do not store the original filename". Only the gzip name
            // knows the key (`zstdcli.c:1044`), and the reference ignores it - its gzip member
            // never carries FNAME, which the flag comparison in `gzip-compat.sh` checks.
            'n' if options.gzip_name => (),
            'q' => {
                options.quiet = options.quiet.saturating_add(1);
                display_level_at_parse_store(options.display_level());
            }
            'v' => {
                options.verbose = options.verbose.saturating_add(1);
                display_level_at_parse_store(options.display_level());
            }
            'r' => options.recursive = true,
            'l' => options.mode = Mode::List,
            't' => {
                // `-t` is the test mode; `-T#` is the thread count, which is upper case.
                options.mode = Mode::Test;
            }
            'h' => options.mode = Mode::Help,
            'H' => options.mode = Mode::FullHelp,
            'V' => options.mode = Mode::Version,
            'o' => options.output = Some(PathBuf::from(take_value(rest)?)),
            'D' => options.dictionary = Some(PathBuf::from(take_value(rest)?)),
            'T' => {
                let threads = take_value(rest)?;
                let threads = read_u32("-T", &threads)?;
                options.single_thread = false;
                options.threads = Some(threads);
                options.threads_non1 = threads != 1;
            }
            'B' => {
                // `-B` is the reference's hidden spelling of `--jobsize` (`zstdcli.c:1302`) and,
                // in a training run, of `--split`: both are its one `chunkSize` variable, so the
                // number is stored once and the run decides which meaning applies.
                let size = take_value(rest)?;
                options.block_size = Some(u64::from(read_size("-B", &size)?));
            }
            'M' => {
                let limit = take_value(rest)?;
                options.memory_limit = Some(read_size("-M", &limit)?);
            }
            'b' => options.mode = Mode::Bench,
            // `-e#` and `-i#`: the reference's `readU32FromChar` takes the digits that follow the
            // key and leaves the rest of the cluster alone. No digits is zero, not an error:
            // `-e` alone asks for the starting level's row and `-i` for no waiting.
            'e' | 'i' => {
                let digits: String = body[index + letter.len_utf8()..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                let value = if digits.is_empty() {
                    0
                } else {
                    read_u32(&format!("-{letter}"), &digits)?
                };
                if letter == 'e' {
                    options.bench_level_last = Some(value);
                } else {
                    options.bench_seconds = value;
                }
                for _ in 0..digits.len() {
                    chars.next();
                }
            }
            // `-S`: the hidden "benchmark files separately" switch.
            'S' => options.bench_separate = true,
            'p' => record(options, "--priority"),
            other => return Err(ParseError::Incorrect(format!("-{other}"))),
        }
    }
    Ok(())
}

/// Add the key to the unsupported list, if it is not there already.
fn record(options: &mut Options, key: &str) {
    let Some(support) = support_for(key) else {
        // Only reachable for a key the table forgot; the test catches it, and the user gets the
        // same refusal rather than a silent ignore.
        options.unsupported.push((
            "--unknown",
            Effect::Frame,
            "a documented key with no entry in this build's table",
        ));
        return;
    };
    if !options
        .unsupported
        .iter()
        .any(|(seen, _, _)| *seen == support.key)
    {
        options
            .unsupported
            .push((support.key, support.effect, support.why));
    }
}

/// Add a note about a key that is honoured, so `-v` can repeat what was understood.
fn note(options: &mut Options, key: &str, what: &str) {
    if options.verbose > 0 {
        options.notes.push(format!("{key}: {what}"));
    }
}

/// `parseCoverParameters`: `k=`, `d=`, `steps=`, `split=`, `shrink[=#]`, and for the fast variant
/// `f=` and `accel=`; comma-separated, nothing else.
fn check_cover_parameters(raw: &str, fast: bool) -> Result<(), ()> {
    for part in raw.split(',') {
        if part == "shrink" {
            continue;
        }
        let mut keys: &[&str] = &["k=", "d=", "steps=", "split="];
        if fast {
            keys = &["k=", "d=", "f=", "steps=", "split=", "accel="];
        }
        if let Some(rest) = part.strip_prefix("shrink=") {
            rest.parse::<u32>().map_err(|_| ())?;
            continue;
        }
        let rest = keys
            .iter()
            .find_map(|key| part.strip_prefix(key))
            .ok_or(())?;
        rest.parse::<u32>().map_err(|_| ())?;
    }
    Ok(())
}

/// `MINCLEVEL` and `MAXCLEVEL` (`zstdcli.c:613-617`) for a build with the compression library:
/// `ZSTD_minCLevel()` is `-(1 << 17)` and `ZSTD_maxCLevel()` is 22. Measured, not guessed: the
/// no-MT reference prints `--adapt=min=-131072,max=22` for a bare `--adapt`, and clamps both
/// bounds to this range.
const MIN_ADAPT_LEVEL: i32 = -131_072;
const MAX_ADAPT_LEVEL: i32 = 22;

/// `errorOut`'s sentence from `readIntFromChar`, trailing space included.
const OVERFLOW_INT: &str = "numeric value overflows 32-bit int ";

/// `parseAdaptParameters` (`zstdcli.c:627-647`): `min=<n>` and `max=<n>`, comma-separated,
/// nothing else. Each bound is clamped to `[MIN_ADAPT_LEVEL, MAX_ADAPT_LEVEL]` on its own and
/// only then compared, so `min=200000` alone becomes 22 rather than an incoherent range.
///
/// A value past `INT_MAX` is `readIntFromChar`'s own sentence, not a bad usage: the reference
/// exits from the reader before `parseAdaptParameters` sees it.
fn parse_adapt_parameters(raw: &str, whole: &str) -> Result<(i32, i32), ParseError> {
    let bad_usage = || ParseError::Incorrect(whole.to_string());
    let mut min = MIN_ADAPT_LEVEL;
    let mut max = MAX_ADAPT_LEVEL;
    let mut rest = raw;
    loop {
        let (slot, after) = if let Some(after) = rest.strip_prefix("min=") {
            (&mut min, after)
        } else if let Some(after) = rest.strip_prefix("max=") {
            (&mut max, after)
        } else {
            return Err(bad_usage());
        };
        let (value, used) = read_int_from_char(after)?;
        *slot = value;
        rest = &after[used..];
        match rest.strip_prefix(',') {
            Some(after) => rest = after,
            None => break,
        }
    }
    if !rest.is_empty() {
        return Err(bad_usage());
    }
    min = min.clamp(MIN_ADAPT_LEVEL, MAX_ADAPT_LEVEL);
    max = max.clamp(MIN_ADAPT_LEVEL, MAX_ADAPT_LEVEL);
    if min > max {
        return Err(bad_usage());
    }
    Ok((min, max))
}

/// `readIntFromChar` (`zstdcli.c:403-417`): an optional `-`, then `readU32FromCharChecked`, then a
/// range check against `INT_MAX`. Returns the value and how many bytes it consumed.
fn read_int_from_char(raw: &str) -> Result<(i32, usize), ParseError> {
    let (sign, offset) = match raw.as_bytes().first() {
        Some(b'-') => (-1i32, 1usize),
        _ => (1i32, 0usize),
    };
    let (value, used) = read_u32_from_char(&raw[offset..])?;
    if value > i32::MAX as u32 {
        return Err(ParseError::Fatal(OVERFLOW_INT.to_string()));
    }
    Ok((value as i32 * sign, offset + used))
}

/// `readU32FromCharChecked` (`zstdcli.c:300-330`): digits, then an optional `K`/`M`/`G` suffix
/// with an optional `i` and an optional `B`, each step checked for overflow. Returns the value and
/// how many bytes it consumed; a byte it does not understand simply ends the number, the way the
/// reference leaves `stringPtr` on it.
fn read_u32_from_char(raw: &str) -> Result<(u32, usize), ParseError> {
    let bytes = raw.as_bytes();
    let mut at = 0;
    let mut result: u32 = 0;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        let last = result;
        if result > u32::MAX / 10 {
            return Err(ParseError::Fatal(OVERFLOW_INT.to_string()));
        }
        result *= 10;
        result += u32::from(bytes[at] - b'0');
        if result < last {
            return Err(ParseError::Fatal(OVERFLOW_INT.to_string()));
        }
        at += 1;
    }
    let shift = match bytes.get(at) {
        Some(b'K') => 10,
        Some(b'M') => 20,
        Some(b'G') => 30,
        _ => 0,
    };
    if shift != 0 {
        if result > (u32::MAX >> shift) {
            return Err(ParseError::Fatal(OVERFLOW_INT.to_string()));
        }
        result <<= shift;
        at += 1;
        if bytes.get(at) == Some(&b'i') {
            at += 1;
        }
        if bytes.get(at) == Some(&b'B') {
            at += 1;
        }
    }
    Ok((result, at))
}

/// `NEXT_UINT32`'s own message when the suffix is not one of the accepted spellings.
const SUFFIX_MESSAGE: &str =
    "only numeric values with optional suffixes K, KB, KiB, M, MB, MiB, G, GB, GiB are allowed ";

/// The reference's fatal sentence for a value that does not fit in 32 unsigned bits.
const OVERFLOW_U32: &str = "numeric value overflows 32-bit unsigned int ";

/// `map_err` target for a parse whose overflow means the same fatal sentence.
fn overflow_u32<T>(_: T) -> ParseError {
    ParseError::Fatal(OVERFLOW_U32.to_string())
}

/// `readU32FromCharChecked`, suffix rules included: `K`, `KB`, `KiB`, `M`, `MB`, `MiB`, `G`, `GB`,
/// `GiB`, and nothing else. Uppercase only - the reference does not accept `kb` or `Kb`.
///
/// Overflow of the 32-bit accumulator is fatal (`numeric value overflows 32-bit unsigned int`);
/// a bad suffix is an `Incorrect parameter`. `4G` is the former: 4 << 30 does not fit.
fn read_size(flag: &str, raw: &str) -> Result<u32, ParseError> {
    let digits_end = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    let (digits, suffix) = raw.split_at(digits_end);
    // No digits at all is zero, not an overflow: `readU32FromCharChecked` leaves the accumulator
    // at zero and lets the suffix check produce the message, so `--memory=hello` is a suffix error.
    let mut value: u32 = if digits.is_empty() {
        0
    } else {
        digits.parse().map_err(overflow_u32)?
    };
    if !suffix.is_empty() {
        let (shift, rest) = match suffix.as_bytes()[0] {
            b'K' => (10, &suffix[1..]),
            b'M' => (20, &suffix[1..]),
            b'G' => (30, &suffix[1..]),
            _ => return Err(ParseError::Fatal(SUFFIX_MESSAGE.to_string())),
        };
        // `KiB`, `KB` and the bare letter; `i` may only be followed by `B`, `B` must end it.
        let rest = rest.strip_prefix('i').unwrap_or(rest);
        let rest = rest.strip_prefix('B').unwrap_or(rest);
        if !rest.is_empty() {
            return Err(ParseError::Fatal(SUFFIX_MESSAGE.to_string()));
        }
        if value > (u32::MAX >> shift) {
            return Err(ParseError::Fatal(
                "numeric value overflows 32-bit unsigned int ".to_string(),
            ));
        }
        value <<= shift;
    }
    let _ = flag;
    Ok(value)
}

/// `readU32FromChar` as `parseCompressionParameters` uses it: digits, an optional `K`/`M`/`G`
/// suffix in any of the three spellings (`K`, `KB`, `KiB`), and then nothing else.
///
/// Overflow keeps `errorOut`'s sentence; any other character after the number makes the whole
/// argument an `Incorrect parameter`, which is how the reference reaches `badUsage`.
fn read_zstd_value(whole: &str, raw: &str) -> Result<u32, ParseError> {
    let digits_end = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    let (digits, suffix) = raw.split_at(digits_end);
    let mut value: u32 = if digits.is_empty() {
        0
    } else {
        digits.parse().map_err(overflow_u32)?
    };
    if suffix.is_empty() {
        return Ok(value);
    }
    let (shift, rest) = match suffix.as_bytes()[0] {
        b'K' => (10, &suffix[1..]),
        b'M' => (20, &suffix[1..]),
        b'G' => (30, &suffix[1..]),
        _ => return Err(ParseError::Incorrect(whole.to_string())),
    };
    let rest = rest.strip_prefix('i').unwrap_or(rest);
    let rest = rest.strip_prefix('B').unwrap_or(rest);
    if !rest.is_empty() {
        return Err(ParseError::Incorrect(whole.to_string()));
    }
    if value > (u32::MAX >> shift) {
        return Err(ParseError::Fatal(
            "numeric value overflows 32-bit unsigned int ".to_string(),
        ));
    }
    value <<= shift;
    Ok(value)
}

/// `parseCompressionParameters`: comma-separated `key=value`, twelve keys, each with a long and a
/// short spelling. An unknown key, a missing `=`, an empty field or a trailing comma is the
/// reference's `badUsage`, which this reports as the whole argument.
fn parse_zstd_parameters(raw: &str, whole: &str, options: &mut Options) -> Result<(), ParseError> {
    let incorrect = || ParseError::Incorrect(whole.to_string());
    if raw.is_empty() {
        return Err(incorrect());
    }
    for field in raw.split(',') {
        if field.is_empty() {
            return Err(incorrect());
        }
        let Some((key, value)) = field.split_once('=') else {
            return Err(incorrect());
        };
        let value = read_zstd_value(whole, value)?;
        let slot = match key {
            "windowLog" | "wlog" => &mut options.zstd.window_log,
            "chainLog" | "clog" => &mut options.zstd.chain_log,
            "hashLog" | "hlog" => &mut options.zstd.hash_log,
            "searchLog" | "slog" => &mut options.zstd.search_log,
            "minMatch" | "mml" => &mut options.zstd.min_match,
            "targetLength" | "tlen" => &mut options.zstd.target_length,
            "strategy" | "strat" => &mut options.zstd.strategy,
            "overlapLog" | "ovlog" => &mut options.zstd.overlap_log,
            "ldmHashLog" | "lhlog" => &mut options.zstd.ldm_hash_log,
            "ldmMinMatch" | "lmml" => &mut options.zstd.ldm_min_match,
            "ldmBucketSizeLog" | "lblog" => &mut options.zstd.ldm_bucket_size_log,
            "ldmHashRateLog" | "lhrlog" => &mut options.zstd.ldm_hash_rate_log,
            _ => return Err(incorrect()),
        };
        *slot = Some(value);
    }
    Ok(())
}

/// The reference's `readU32FromChar` for the thread count: a non-negative decimal, with the same
/// `Incorrect parameter` answer as any other malformed key.
fn read_u32(flag: &str, raw: &str) -> Result<u32, ParseError> {
    raw.parse::<u32>().map_err(|error| match error.kind() {
        std::num::IntErrorKind::PosOverflow => ParseError::Fatal(OVERFLOW_U32.to_string()),
        _ => ParseError::Incorrect(format!("{flag}{raw}")),
    })
}

fn read_number(flag: &str, raw: &str) -> Result<i32, ParseError> {
    // The reference's `readU32FromChar` accepts digits only, and reports an overflow with its own
    // sentence; a suffix like `-19MB` would be a different key there too, so it is not guessed at.
    raw.parse::<i32>().map_err(|error| match error.kind() {
        std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow => {
            ParseError::Fatal(OVERFLOW_U32.to_string())
        }
        // The reference reports a malformed number the way it reports any key it does not accept:
        // the whole argument, then the usage block.
        _ => ParseError::Incorrect(format!("{flag}{raw}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Options {
        parse(args.iter().map(std::ffi::OsString::from)).expect("the arguments must parse")
    }

    fn refused(args: &[&str]) -> Vec<&'static str> {
        let mut options = parsed(args);
        options.unsupported.sort();
        options
            .refusals()
            .into_iter()
            .map(|(key, _, _)| key)
            .collect()
    }

    /// `--patch-from` raises the ceiling like `--ultra`; `--patch-apply` is `-d` with the
    /// decoder's memory ceiling. Both name the same file, and neither touches `-D`'s field.
    #[test]
    fn a_patch_names_one_file_and_its_direction() {
        let from = parsed(&["-9", "--patch-from=old", "new"]);
        assert_eq!(Some(PathBuf::from("old")), from.patch_from);
        assert!(from.ultra, "--patch-from sets ultra");
        assert_eq!(Mode::Compress, from.mode);
        assert_eq!(None, from.dictionary);

        let apply = parsed(&["--patch-apply", "old", "p.zst"]);
        assert_eq!(Some(PathBuf::from("old")), apply.patch_from);
        assert_eq!(Mode::Decompress, apply.mode);
        assert_eq!(Some(1u32 << 31), apply.memory_limit);

        // A later `-M` wins, as it does in the reference: both assign while walking the list.
        let limited = parsed(&["--patch-apply=old", "-M", "64M", "p.zst"]);
        assert_eq!(Some(64 * 1024 * 1024), limited.memory_limit);
    }

    #[test]
    fn a_numeric_level_is_one_argument() {
        assert_eq!(Level::Numeric(19), parsed(&["-19", "f"]).level);
        assert_eq!(Level::Numeric(1), parsed(&["-1", "f"]).level);
        // `-22` without `--ultra` is reduced to 19, as the reference does.
        assert_eq!(Level::Numeric(19), parsed(&["-22", "f"]).level);
        assert_eq!(Level::Numeric(22), parsed(&["-22", "--ultra", "f"]).level);
    }

    #[test]
    fn a_fast_level_is_a_different_thing_from_the_same_number() {
        assert_eq!(Level::Fast(1), parsed(&["--fast", "f"]).level);
        assert_eq!(Level::Fast(5), parsed(&["--fast=5", "f"]).level);
        // The numbers are equal in magnitude and not in meaning: this is the assertion that the
        // two spellings never collapse into one.
        assert_eq!(19, Level::Numeric(19).number());
        assert_eq!(-19, Level::Fast(19).number());
    }

    #[test]
    fn keys_cluster_and_take_their_arguments_both_ways() {
        let options = parsed(&["-dcv", "-o", "out.zst", "in.zst"]);
        assert_eq!(Mode::Decompress, options.mode);
        assert!(options.to_stdout);
        assert_eq!(1, options.verbose);
        assert_eq!(Some(PathBuf::from("out.zst")), options.output);

        // `-ofile`, the reference's glued form.
        assert_eq!(
            Some(PathBuf::from("out.zst")),
            parsed(&["-oout.zst", "in.zst"]).output
        );
    }

    /// A cluster keeps going after its digits. `-7f` is level seven with `--force` - the reference
    /// walks the characters of a short argument and takes a level as one of them, so the level does
    /// not have to be alone. `compression/row-match-finder.sh` writes exactly that.
    #[test]
    fn a_level_does_not_have_to_be_the_whole_cluster() {
        let options = parsed(&["-7f", "file"]);
        assert_eq!(Level::Numeric(7), options.level);
        assert!(options.force);

        // Several digits, then a key: `-19q`.
        let options = parsed(&["-19q", "file"]);
        assert_eq!(Level::Numeric(19), options.level);
        assert_eq!(1, options.quiet);

        // And the level is not mistaken for the head of a longer number when a key follows at once.
        assert_eq!(Level::Numeric(1), parsed(&["-1q", "file"]).level);
    }

    #[test]
    fn double_dash_stops_option_parsing() {
        let options = parsed(&["-d", "--", "-19", "--fast"]);
        assert_eq!(
            vec![PathBuf::from("-19"), PathBuf::from("--fast")],
            options.files
        );
    }

    #[test]
    fn a_bare_dash_is_standard_input() {
        assert_eq!(vec![PathBuf::from("-")], parsed(&["-"]).files);
    }

    /// The reference does not refuse a level that is too high, it reduces it - and it does refuse a
    /// number that does not fit, and an acceleration of zero. `tests/playTests.sh` pins all three:
    /// `zstd -99` must work, `-5000000000` must fail, `--fast=0` must fail.
    #[test]
    fn levels_are_corrected_the_way_the_reference_corrects_them() {
        // `-99` is reduced to 19 without `--ultra` and to 22 with it.
        assert_eq!(Level::Numeric(19), parsed(&["-99", "f"]).level);
        assert_eq!(Level::Numeric(22), parsed(&["-99", "--ultra", "f"]).level);
        // `--fast=200000` is accepted and clamped to `(U32)-ZSTD_minCLevel()` = 131072
        // (`zstdcli.c:1179-1183`), not to the legacy format's 999.
        assert_eq!(Level::Fast(131_072), parsed(&["--fast=200000", "f"]).level);
        assert_eq!(
            Level::Fast(131_072),
            parsed(&["--fast=131072", "f"]).level,
            "the reference's floor is accepted unchanged"
        );
        assert_eq!(
            Level::Fast(131_072),
            parsed(&["--fast=131073", "f"]).level,
            "one past the floor is clamped too"
        );
        // A number that does not fit is an error with the reference's own sentence.
        let error = parse([std::ffi::OsString::from("-5000000000")]).unwrap_err();
        assert!(error.message().contains("overflows 32-bit"), "{}", error);
        // Zero acceleration is not a level.
        assert!(parse([std::ffi::OsString::from("--fast=0")]).is_err());
        // `-0` is the reference's "default level", which resolves to level 3's row.
        assert_eq!(Level::Numeric(0), parsed(&["-0", "f"]).level);
    }

    /// The keys that would change the compressed bytes must stop the run before any file is
    /// touched, and they must never be reported as merely noted.
    #[test]
    fn the_longest_supported_window_is_accepted() {
        // The ceiling is the format's, `ZSTD_WINDOWLOG_MAX_64` = 31: the window descriptor carries
        // an exponent up to 31 and the matcher builds 16 384 blocks, which is exactly that. Two
        // earlier caps here (21, then 27) were "the widest the table asks for" rather than the
        // widest the format allows, and each refused a window the reference accepts.
        for (text, expected) in [
            ("--long", 27),
            ("--long=27", 27),
            ("--long=30", 30),
            ("--long=31", 31),
        ] {
            let options = parse([std::ffi::OsString::from(text), "f".into()]).expect("accepted");
            assert_eq!(Some(expected), options.long, "{text} must set the window");
            assert!(options.unsupported.is_empty(), "{} must not be noted", text);
        }
        // `--long=32` is beyond the format and stays refused, by name.
        let refused = parse(["--long=32".into(), "f".into()]).expect("parsed");
        assert_eq!(None, refused.long, "a refused window must not be set");
        assert_eq!(1, refused.unsupported.len());
    }

    #[test]
    fn frame_changing_keys_are_refused() {
        #[allow(unused_mut)]
        // `--adapt` is not here: a no-MT reference accepts it, clamps the bounds and produces the
        // same frame, and this parser now does the same - see `adapt_is_clamped_like_the_reference`.
        let mut cases: Vec<(Vec<&str>, &str)> = vec![(vec!["--long=32", "f"], "--long")];
        // `--format=gzip` and `--format=lz4` are only refusable when their feature is compiled out;
        // with it, the format is written and the test below pins the value that is still refused.
        #[cfg(not(feature = "zlib"))]
        cases.push((vec!["--format=gzip", "f"], "--format"));
        #[cfg(not(feature = "lz4"))]
        cases.push((vec!["--format=lz4", "f"], "--format"));
        for (args, key) in cases {
            assert_eq!(vec![key], refused(&args), "{args:?} must refuse {key}");
        }
    }

    /// `--adapt[=min=#,max=#]` as the no-MT reference resolves it; every expected pair below was
    /// measured with `-vvvv` against `/tmp/ref-nomt/zstd` 1.6.0. A bare flag keeps
    /// `ZSTD_minCLevel()`/`ZSTD_maxCLevel()`, and each bound is clamped on its own before the
    /// `min > max` comparison, so `min=200000` alone is 22, not a refusal.
    #[test]
    fn adapt_is_clamped_like_the_reference() {
        for (text, expected) in [
            ("--adapt", (-131_072, 22)),
            ("--adapt=min=-200000", (-131_072, 22)),
            ("--adapt=max=-200000", (-131_072, -131_072)),
            ("--adapt=min=200000", (22, 22)),
            ("--adapt=min=-200000,max=-200000", (-131_072, -131_072)),
            ("--adapt=min=1,max=200000", (1, 22)),
            ("--adapt=min=200000,max=200000", (22, 22)),
            ("--adapt=min=9,max=9", (9, 9)),
            // `readIntFromChar` carries `readU32FromCharChecked`'s suffixes: `1K` is 1024, which
            // the clamp then reduces to 22; `K` alone is zero.
            ("--adapt=min=K", (0, 22)),
            ("--adapt=min=1K", (22, 22)),
            ("--adapt=min=-1K", (-1024, 22)),
            ("--adapt=min=1KiB,max=2MiB", (22, 22)),
            ("--adapt=min=2,max=2MiB", (2, 22)),
            ("--adapt=min=", (0, 22)),
        ] {
            let options = parsed(&[text, "f"]);
            assert_eq!(Some(expected), options.adapt, "{text}");
            assert!(
                options.refusals().is_empty(),
                "{text} must not be refused: {:?}",
                options.refusals()
            );
        }
        assert_eq!(None, parsed(&["f"]).adapt, "no flag, no range");
    }

    /// `zstdcli.c:1649-1650` pulls the level into the clamped range even in a build that never
    /// adapts. Measured: `--adapt=min=1,max=5 -19` and `-5` produce the same 2 MB frame, and
    /// `-19` alone does not.
    #[test]
    fn adapt_pulls_the_level_into_its_range() {
        let mut inside = parsed(&["-3", "--adapt", "f"]);
        resolve(&mut inside);
        assert_eq!(Level::Numeric(3), inside.level, "the default range holds 3");

        let mut narrowed = parsed(&["-19", "--adapt=min=1,max=5", "f"]);
        resolve(&mut narrowed);
        assert_eq!(Level::Numeric(5), narrowed.level);

        let mut raised = parsed(&["-19", "--adapt=min=200000", "f"]);
        resolve(&mut raised);
        assert_eq!(Level::Numeric(22), raised.level);

        let mut fast = parsed(&["--fast=5", "--adapt=min=1,max=2", "f"]);
        resolve(&mut fast);
        assert_eq!(
            Level::Numeric(1),
            fast.level,
            "-5 is below the range, so it becomes 1"
        );

        // The ceiling-only range runs at the reference's floor, -131072: the same number the
        // fast axis now reaches.
        let mut floored = parsed(&["--adapt=max=-200000", "f"]);
        resolve(&mut floored);
        assert_eq!(Level::Numeric(-131_072), floored.level);
    }

    /// The two failure shapes `parseAdaptParameters` has: a malformed or incoherent range is
    /// `badUsage` - the whole argument and the usage block - while a number past `INT_MAX` exits
    /// from `readIntFromChar` with its own sentence. Both measured against the no-MT reference.
    #[test]
    fn adapt_refuses_what_the_reference_refuses() {
        for text in [
            "--adapt=min=9,max=1",
            "--adapt=",
            "--adapt=min=1,max=",
            "--adapt=min=1,maxx=2",
            "--adapt=min=+5",
            "--adapt=min=1,",
            "--adapt=min=1,junk",
            "--adapt=1",
        ] {
            let error = parse([text.into(), "f".into()]).unwrap_err();
            assert_eq!(
                format!("Incorrect parameter: {text} "),
                error.message(),
                "{text}"
            );
        }
        // 3 000 000 000 fits a `u32` but not an `int`; 4G overflows the 32-bit accumulator's
        // shift. Both are `readIntFromChar`'s sentence, trailing space included.
        for text in [
            "--adapt=max=3000000000",
            "--adapt=min=3000000000",
            "--adapt=min=4G",
            "--adapt=min=99999999999999999999",
            "--adapt=min=-3000000000",
        ] {
            let error = parse([text.into(), "f".into()]).unwrap_err();
            assert_eq!(
                "error: numeric value overflows 32-bit int ",
                error.message(),
                "{text}"
            );
        }
    }

    /// `--format` takes five values in the reference's help. Whatever this build writes is parsed,
    /// and the rest have to be refused by the value's name rather than silently ignored - `xz` and
    /// `lzma` are refused by value in every configuration, `gzip` and `lz4` unless their feature is
    /// compiled in.
    #[test]
    fn format_values_are_either_written_or_named() {
        assert!(parse([std::ffi::OsString::from("--format=zstd"), "f".into()]).is_ok());
        #[cfg(feature = "lzma")]
        {
            assert_eq!(OutputFormat::Xz, parsed(&["--format=xz", "f"]).format);
            assert_eq!(OutputFormat::Lzma, parsed(&["--format=lzma", "f"]).format);
            assert!(parsed(&["--format=xz", "f"]).refusals().is_empty());
            assert!(parsed(&["--format=lzma", "f"]).refusals().is_empty());
        }
        #[cfg(not(feature = "lzma"))]
        {
            assert_eq!(vec!["--format"], refused(&["--format=xz", "f"]));
            assert_eq!(vec!["--format"], refused(&["--format=lzma", "f"]));
        }
        #[cfg(feature = "zlib")]
        {
            let options = parsed(&["--format=gzip", "f"]);
            assert_eq!(OutputFormat::Gzip, options.format);
            assert!(options.refusals().is_empty());
        }
        #[cfg(not(feature = "zlib"))]
        assert_eq!(vec!["--format"], refused(&["--format=gzip", "f"]));
        #[cfg(feature = "lz4")]
        {
            let options = parsed(&["--format=lz4", "f"]);
            assert_eq!(OutputFormat::Lz4, options.format);
            assert!(options.refusals().is_empty());
        }
        #[cfg(not(feature = "lz4"))]
        assert_eq!(vec!["--format"], refused(&["--format=lz4", "f"]));
    }

    /// With the feature off, `xz` and `lzma` are refusals that name the missing codec - not a flag
    /// the user forgot, and not "unimplemented": `xz-core` exists, it is simply not compiled in.
    /// With it on, both values parse into a format. A typo is a different matter again and must not
    /// be called a missing codec - that would suggest the value exists somewhere.
    #[test]
    fn format_values_name_what_is_missing() {
        #[cfg(not(feature = "lzma"))]
        for value in ["xz", "lzma"] {
            let options = parsed(&[&format!("--format={value}"), "f"]);
            let refusals = options.refusals();
            assert_eq!(
                vec!["--format"],
                refusals.iter().map(|(key, _, _)| *key).collect::<Vec<_>>()
            );
            let why = refusals[0].2;
            assert!(
                why.contains("not compiled in"),
                "{}: the reason must name the build, not a missing codec: {}",
                value,
                why
            );
            assert!(
                refusals
                    .iter()
                    .all(|(_, effect, _)| *effect == Effect::Frame),
                "a different container changes the bytes, not just the outcome"
            );
        }
        #[cfg(feature = "lzma")]
        for (value, expected) in [("xz", OutputFormat::Xz), ("lzma", OutputFormat::Lzma)] {
            let options = parsed(&[&format!("--format={value}"), "f"]);
            assert_eq!(
                expected, options.format,
                "{} must select its container",
                value
            );
            assert!(
                options.refusals().is_empty(),
                "{} is written, so nothing may be refused",
                value
            );
        }
        let typo = parsed(&["--format=ztsd", "f"]);
        let why = typo.refusals()[0].2;
        assert!(why.contains("unknown value"), "{}", why);
        assert!(
            !why.contains("unimplemented") && !why.contains("not compiled in"),
            "a typo is not a missing codec: {}",
            why
        );
    }

    /// `-T#` and `-M#` do not change the frame, so they are accepted; the run says so on stderr.
    #[test]
    fn keys_without_an_observable_effect_are_accepted() {
        let options = parsed(&["-T4", "-M1G", "--sparse", "f"]);
        assert!(options.refusals().is_empty());
        // `-M` is enforced now rather than recorded: it resolves to a window ceiling.
        assert_eq!(Some(1 << 30), options.memory_limit);
        assert_eq!(Some(4), options.threads);
        let seen: Vec<&str> = options.unsupported.iter().map(|(key, _, _)| *key).collect();
        assert_eq!(vec!["--sparse"], seen);
        assert!(options
            .unsupported
            .iter()
            .all(|(_, effect, _)| *effect == Effect::None));
    }

    /// `-T0` is the reference's "auto" and therefore the MT layout, not zero workers;
    /// `--single-thread` is the only explicitly single-threaded spelling. `-B` is `--jobsize`,
    /// not a benchmark-only refusal.
    #[test]
    fn threading_keys_distinguish_auto_from_single_thread() {
        let default = parsed(&["f"]);
        assert_eq!(None, default.threads);
        assert!(!default.single_thread);
        assert_eq!(1, default.effective_threads());
        assert!(!default.rsyncable_conflict());

        let aliases = parsed(&["-T0", "--jobsize=1M", "--auto-threads=physical", "f"]);
        assert_eq!(Some(0), aliases.threads);
        assert!(!aliases.single_thread, "-T0 is auto");
        assert_eq!(Some(1024 * 1024), aliases.block_size);
        assert_eq!(1, aliases.effective_threads());

        let single = parsed(&["--single-thread", "--rsyncable", "f"]);
        assert_eq!(Some(0), single.threads);
        assert!(single.single_thread);
        assert_eq!(0, single.effective_threads());
        assert!(!single.threads_non1, "--single-thread is not a -T spelling");
        assert!(single.rsyncable_conflict());

        assert!(parsed(&["-T0", "f"]).threads_non1);
        assert!(!parsed(&["-T1", "f"]).threads_non1);
        assert!(!parsed(&["-T2", "-T1", "f"]).threads_non1);
        assert!(parsed(&["--threads=2", "f"]).threads_non1);

        // A job size is accepted on its own; with the default worker it is not a conflict.
        assert!(parsed(&["--rsyncable", "-B512K", "f"])
            .refusals()
            .is_empty());
        assert!(!parsed(&["--rsyncable", "-B512K", "f"]).rsyncable_conflict());
        assert!(parsed(&["--threads=2", "-B1048576", "f"])
            .refusals()
            .is_empty());
    }

    /// Every key the reference documents is classified. The list comes from the reference's own
    /// help text, so a key added to a newer `zstd` fails here rather than slipping through.
    #[test]
    fn every_documented_key_is_classified() {
        let help = include_str!("../../../docs/zstd-cli-1.4.8-help.txt");
        let mut keys: Vec<String> = Vec::new();
        for line in help.lines() {
            // Keys are the leading `-...` tokens of a help line, before the `:` or the argument.
            let Some(head) = line.split(':').next() else {
                continue;
            };
            for token in head.split_whitespace() {
                if !token.starts_with('-') {
                    continue;
                }
                keys.extend(documented_keys(token));
            }
        }
        assert!(keys.len() > 40, "the help text must yield keys: {:?}", keys);
        for key in &keys {
            assert!(
                support_for(key).is_some(),
                "{} is documented by the reference and has no entry in SUPPORT",
                key
            );
        }
    }

    /// `parseCompressionParameters` (`zstdcli.c:650-676`): twelve keys, each with a long and a
    /// short spelling, values comma-separated. A zero is the reference's "keep the row's value"
    /// and is stored as it was written; [`ZstdParameters::out_of_bounds`] is asked separately.
    #[test]
    fn zstd_parameters_take_all_twelve_keys() {
        let options = parsed(&[
            "--zstd=windowLog=18,chainLog=19,hashLog=20,searchLog=5,minMatch=6,targetLength=48,strategy=7",
            "--zstd=overlapLog=3,ldmHashLog=21,ldmMinMatch=32,ldmBucketSizeLog=6,ldmHashRateLog=4",
            "f",
        ]);
        let zstd = options.zstd;
        assert_eq!(zstd.window_log, Some(18));
        assert_eq!(zstd.chain_log, Some(19));
        assert_eq!(zstd.hash_log, Some(20));
        assert_eq!(zstd.search_log, Some(5));
        assert_eq!(zstd.min_match, Some(6));
        assert_eq!(zstd.target_length, Some(48));
        assert_eq!(zstd.strategy, Some(7));
        assert_eq!(zstd.overlap_log, Some(3));
        assert_eq!(zstd.ldm_hash_log, Some(21));
        assert_eq!(zstd.ldm_min_match, Some(32));
        assert_eq!(zstd.ldm_bucket_size_log, Some(6));
        assert_eq!(zstd.ldm_hash_rate_log, Some(4));
        assert!(!zstd.out_of_bounds());

        // The short spellings are the same keys.
        let options = parsed(&[
            "--zstd=wlog=18,clog=19,hlog=20,slog=5,mml=6,tlen=48,strat=7,ovlog=3,lhlog=21,lmml=32,lblog=6,lhrlog=4",
            "f",
        ]);
        assert_eq!(
            options.zstd, zstd,
            "both spellings must fill the same fields"
        );

        // A later `--zstd` wins for the fields it names and leaves the others alone.
        let options = parsed(&["--zstd=wlog=18", "--zstd=mml=7", "f"]);
        assert_eq!(options.zstd.window_log, Some(18));
        assert_eq!(options.zstd.min_match, Some(7));
        assert_eq!(options.zstd.chain_log, None);
    }

    /// The reference answers `badUsage` for a key it does not know and for a trailing comma; both
    /// are the whole argument followed by the usage block. A malformed value never reaches the
    /// library, so it is a parse error rather than error 11.
    #[test]
    fn zstd_parameter_syntax_is_the_reference_syntax() {
        for text in [
            "--zstd=",
            "--zstd=foo",
            "--zstd=bogus=1",
            "--zstd=wlog",
            "--zstd=wlog=18,",
            "--zstd=wlog=18,,mml=7",
            "--zstd=wlog=18,mml",
            "--zstd=wlog=18=1",
            "--zstd=wlog=18x",
        ] {
            let error = parse([text.into(), "f".into()]).unwrap_err();
            assert_eq!(
                format!("Incorrect parameter: {text} "),
                error.message(),
                "{text}"
            );
        }
        // An empty value is zero, which is "not set" - the reference accepts it silently.
        let options = parsed(&["--zstd=wlog=", "f"]);
        assert_eq!(options.zstd.window_log, Some(0));
        assert!(!options.zstd.is_set());
    }

    /// Bounds are the library's, not the parser's: `ZSTD_CCtx_setParameter` reports them as
    /// error 11 at compression time. `overlapLog` is exempt because a build without
    /// `ZSTD_MULTITHREAD` never forwards it.
    #[test]
    fn zstd_parameter_bounds_are_the_library_bounds() {
        for text in [
            "--zstd=wlog=9",
            "--zstd=wlog=32",
            "--zstd=clog=5",
            "--zstd=clog=31",
            "--zstd=hlog=5",
            "--zstd=hlog=31",
            "--zstd=slog=31",
            "--zstd=mml=2",
            "--zstd=mml=8",
            "--zstd=tlen=131073",
            "--zstd=strat=10",
            "--zstd=lhlog=5",
            "--zstd=lhlog=31",
            "--zstd=lmml=3",
            "--zstd=lmml=4097",
            "--zstd=lblog=9",
            "--zstd=lhrlog=26",
        ] {
            let options = parsed(&[text, "f"]);
            assert!(options.zstd.out_of_bounds(), "{}", text);
        }
        for text in [
            "--zstd=wlog=10",
            "--zstd=wlog=31",
            "--zstd=clog=6",
            "--zstd=clog=30",
            "--zstd=hlog=6",
            "--zstd=hlog=30",
            "--zstd=slog=1",
            "--zstd=slog=30",
            "--zstd=mml=3",
            "--zstd=mml=7",
            "--zstd=tlen=131072",
            "--zstd=strat=1",
            "--zstd=strat=9",
            "--zstd=lhlog=6",
            "--zstd=lmml=4",
            "--zstd=lmml=4096",
            "--zstd=lblog=1",
            "--zstd=lblog=8",
            "--zstd=lhrlog=25",
            // A zero is "not set" everywhere, so it is never out of bounds.
            "--zstd=wlog=0,mml=0,strat=0",
            // No-MT builds accept any overlapLog and never pass it to the library.
            "--zstd=ovlog=99",
        ] {
            let options = parsed(&[text, "f"]);
            assert!(!options.zstd.out_of_bounds(), "{}", text);
        }
    }

    /// `--target-compressed-block-size=#` is `NEXT_TSIZE`: attached or as the next argument, and
    /// zero is the library's "not set".
    #[test]
    fn target_compressed_block_size_takes_both_spellings() {
        assert_eq!(
            parsed(&["--target-compressed-block-size=1024", "f"]).target_c_block_size,
            Some(1024)
        );
        assert_eq!(
            parsed(&["--target-compressed-block-size", "1024", "f"]).target_c_block_size,
            Some(1024)
        );
        assert_eq!(
            parsed(&["--target-compressed-block-size=0", "f"]).target_c_block_size,
            Some(0)
        );
        let error = parse(["--target-compressed-block-size".into()]).unwrap_err();
        assert_eq!("error: missing command argument ", error.message());
    }

    /// One help token to the keys it names.
    ///
    /// Three shapes occur: `--[no-]check` names two keys, `--long[=#]` and `-b#` name one and hide
    /// an argument placeholder, and `-#` is the numeric level and must survive as itself.
    fn documented_keys(token: &str) -> Vec<String> {
        if let Some(at) = token.find("[no-]") {
            let (head, tail) = (&token[..at], &token[at + "[no-]".len()..]);
            let bare = tail.trim_end_matches(']');
            return vec![format!("{head}{bare}"), format!("{head}no-{bare}")];
        }
        let head = token
            // `-h/-H` is one entry naming two keys, and `--long[=#]` hides an argument.
            .split(['[', '=', '/'])
            .next()
            .unwrap_or(token)
            .trim_end_matches('#');
        if head.is_empty() || head == "-" {
            return vec!["-#".to_string()];
        }
        vec![head.to_string()]
    }

    /// `-b` and its companions used to be `Effect::Result` refusals; they are an operation now.
    #[test]
    fn benchmark_flags_are_parsed_not_refused() {
        let options = parsed(&["-b", "-i0", "-e7", "-S", "-B64", "plain"]);
        assert_eq!(Mode::Bench, options.mode);
        assert_eq!(0, options.bench_seconds);
        assert_eq!(Some(7), options.bench_level_last);
        assert!(options.bench_separate);
        assert_eq!(Some(64), options.block_size);
        assert!(options.refusals().is_empty());

        // The defaults are the reference's: three seconds, no upper level of its own, one set.
        let plain = parsed(&["-b", "plain"]);
        assert_eq!(3, plain.bench_seconds);
        assert_eq!(None, plain.bench_level_last);
        assert!(!plain.bench_separate);
        assert!(!plain.bench_decode_only);
    }

    /// `zstdcli.c:1228-1232`: `-d` sets `BMK_decodeOnly`, and only keeps the operation when it is
    /// not already the benchmark, so both orders mean a decode-only bench.
    #[test]
    fn d_means_decode_only_inside_a_benchmark_in_either_order() {
        for arguments in [["-d", "-b"], ["-b", "-d"]] {
            let options = parsed(&arguments);
            assert_eq!(Mode::Bench, options.mode, "{arguments:?}");
            assert!(options.bench_decode_only, "{:?}", arguments);
        }
        // Outside a benchmark `-d` is still ordinary decompression.
        let ordinary = parsed(&["-d", "f.zst"]);
        assert_eq!(Mode::Decompress, ordinary.mode);
    }

    #[test]
    fn the_unsigned_reader_keeps_its_equality_and_suffix_boundaries() {
        // Leading zeros are digits: the multiply-overflow guard must be strict, not `<=` or `==`,
        // or `0` and `00` are refused as if the accumulator had wrapped.
        assert_eq!((0, 1), read_u32_from_char("0").unwrap());
        assert_eq!((0, 2), read_u32_from_char("00").unwrap());
        assert_eq!((5, 1), read_u32_from_char("5").unwrap());
        // A prefix exactly `u32::MAX / 10` still multiplies by ten: `>=` would reject it.
        assert_eq!(
            (4_294_967_290, 10),
            read_u32_from_char("4294967290").unwrap()
        );
        // A suffix value exactly `u32::MAX >> shift` still shifts: `>=` would reject all three.
        assert_eq!(
            (u32::MAX >> 10 << 10, 8),
            read_u32_from_char("4194303K").unwrap()
        );
        assert_eq!(
            (u32::MAX >> 20 << 20, 5),
            read_u32_from_char("4095M").unwrap()
        );
        assert_eq!((u32::MAX >> 30 << 30, 2), read_u32_from_char("3G").unwrap());
        assert!(read_u32_from_char("9999999999").is_err());
        assert!(read_u32_from_char("4194304K").is_err());
        assert!(read_u32_from_char("4G").is_err());
    }

    #[test]
    fn the_zstd_parameter_reader_accepts_k_and_checks_each_suffix_at_its_limit() {
        assert_eq!(1024, read_zstd_value("--zstd=wlog=1K", "1K").unwrap());
        assert_eq!(1 << 20, read_zstd_value("--zstd=wlog=1M", "1M").unwrap());
        assert_eq!(1 << 30, read_zstd_value("--zstd=wlog=1G", "1G").unwrap());
        // `K` is its own arm: deleting it turns a valid suffix into a syntax error.
        assert_eq!(7, read_zstd_value("--zstd=wlog=7", "7").unwrap());
        // The 32-bit limit is strict: the boundary value is accepted by the reader and left to
        // `out_of_bounds`, one past it is the unsigned-overflow error.
        assert_eq!(
            u32::MAX >> 10 << 10,
            read_zstd_value("--zstd=wlog=4194303K", "4194303K").unwrap()
        );
        assert_eq!(
            u32::MAX >> 30 << 30,
            read_zstd_value("--zstd=wlog=3G", "3G").unwrap()
        );
        assert!(read_zstd_value("--zstd=wlog=4194304K", "4194304K").is_err());
        assert!(read_zstd_value("--zstd=wlog=4G", "4G").is_err());
        // The shifted value is the suffix value, not the masked limit (`>>` versus `<<`).
        assert_eq!(1 << 30, read_zstd_value("--zstd=wlog=1G", "1G").unwrap());
    }

    #[test]
    fn window_log_and_training_defaults_are_read_through_their_methods() {
        let params = ZstdParameters {
            window_log: Some(20),
            ..ZstdParameters::default()
        };
        assert_eq!(Some(20), params.window_log());
        assert_eq!(
            None,
            ZstdParameters {
                window_log: Some(0),
                ..ZstdParameters::default()
            }
            .window_log()
        );
        assert_eq!(None, ZstdParameters::default().window_log());

        let training = parsed(&["--train", "f"])
            .training()
            .expect("--train selects the trainer");
        assert_eq!(110 * 1024, training.max_dict_size);
        assert!(parsed(&["f"]).training().is_none());
    }

    #[test]
    fn minus_twenty_two_with_ultra_is_not_reduced() {
        let options = parsed(&["-22", "--ultra", "f"]);
        assert_eq!(Level::Numeric(22), options.level);
        assert!(
            options.warnings.is_empty(),
            "-22 with --ultra is already at the ceiling: {:?}",
            options.warnings
        );
        let over = parsed(&["-99", "--ultra", "f"]);
        assert_eq!(Level::Numeric(22), over.level);
        assert!(
            over.warnings[0].contains("reduced to 22"),
            "{:?}",
            over.warnings
        );
    }
}
