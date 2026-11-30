//! `paramgrill` for the ruzstd encoder: measure parameter sets and print them in the reference's
//! own format.
//!
//! Ported from `tests/paramgrill.c` (zstd 1.4.8). Covered here: the single-run mode of `ZSTD-3.2`
//! (`-S<params>`, `--zstd=...`) and the input modes of `ZSTD-3.3` (`-B`, `-P`, `-T`, `-t`, `-s`,
//! several files). The search (`--optimize`) and the level table belong to `ZSTD-3.4`/`ZSTD-3.5`.
//!
//! Measurement is the crate's own harness, not a port of `benchfn.c`: one warm compressor reused
//! across blocks and runs, several repetitions, the median - the arrangement `zstd -b` uses, which
//! is what makes our speed column comparable with the reference's at all.

mod datagen;
mod input;
mod params;
mod params_map;
mod report;

use std::time::Instant;

use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::{CompressionLevel, CompressionParameters, FrameCompressor};

use input::Job;
use params::{Params, Var};
use report::Entry;

/// Repetitions per job. The reference benchmarks until a timer expires; a fixed count with a median
/// is the smallest arrangement that still reports a typical run rather than the luckiest.
const RUNS: usize = 5;

enum Mode {
    /// `-S` / `--zstd=wlog=..`: explicit parameters, printed as a custom row.
    Custom(Params),
    /// `--zstd=level=N`: the crate's own row for that level, printed as a table row.
    Level(u8),
}

struct Options {
    mode: Mode,
    files: Vec<String>,
    /// `-B#`: cut the input into blocks of this many bytes.
    block_size: Option<usize>,
    /// `-P#`: with no files, generate a sample at this compressibility.
    compressibility: Option<u32>,
    /// `-t#`: stop after this many seconds and say so.
    time_limit_s: Option<f64>,
    /// `-T#`: the level-1 target speed the level table is built against.
    target_speed: Option<u32>,
    /// `-s`: one job per file instead of one job over all of them.
    separate_files: bool,
}

fn main() {
    let options = parse_options();
    let jobs = match build_jobs(&options) {
        Ok(jobs) => jobs,
        Err(error) => fail(&error),
    };
    if let Some(target) = options.target_speed {
        // `-T` is an input to `BMK_init_level_constraints`, which is `ZSTD-3.5`. Recording it and
        // saying so beats accepting the flag and ignoring it in silence.
        eprintln!(
            "note: -T{target} is recorded but not used yet: the target speed feeds the level \
             table, which this build does not generate (ZSTD-3.5)"
        );
    }

    let mut totals = Totals::default();
    for job in &jobs {
        // The reference prints `using <name>:` before a result; both the generated sample and a
        // `-s` run get one so a reader knows which row is which without counting lines.
        match (&job.banner, options.separate_files) {
            (Some(banner), _) => println!("{banner}"),
            (None, true) => println!("using {}:", job.label),
            (None, false) => {}
        }
        if job.blocks.len() > 1 {
            println!("blocks: {}", job.block_sizes());
        }
        let (entry, completeness) = match run_job(job, &options) {
            Ok(result) => result,
            Err(error) => fail(&error),
        };
        let line = match entry.level {
            Some(_) => entry.level_line(),
            None => entry.custom_line(),
        };
        // Read the line back with the same parser that reads the reference's output. A format that
        // only *looks* right is the failure this catches: the row would print and then be rejected
        // by every tool that compares against `paramgrill.c`.
        match Entry::parse(&line) {
            Ok(parsed) => {
                if parsed.params.with_minimums() != entry.params.with_minimums()
                    || (parsed.ratio - entry.ratio).abs() > 5e-4
                {
                    fail(&format!("the printed row does not read back: {line}"));
                }
            }
            Err(error) => fail(&format!(
                "the printed row is not parseable ({error}): {line}"
            )),
        }
        println!("{line}");
        if let Some(note) = completeness {
            eprintln!("note: {note}");
        }
        totals.add(&entry, job.raw_len());
        for note in notes_for(&options.mode) {
            eprintln!("note: {note}");
        }
    }
    if options.separate_files && jobs.len() > 1 {
        // The reference prints nothing extra for `-s`; a reader comparing two runs wants the
        // combined number without adding rows by hand, so it is printed and labelled as a total.
        println!("{}", totals.line_with_label("Total"));
    }
}

fn parse_options() -> Options {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut mode: Option<Mode> = None;
    let mut files = Vec::new();
    let mut block_size: Option<usize> = None;
    let mut compressibility: Option<u32> = None;
    let mut time_limit_s: Option<f64> = None;
    let mut target_speed = None;
    let mut separate_files = false;
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        if let Some(spec) = arg.strip_prefix("-S") {
            match Params::parse_spec(spec) {
                Ok(params) => mode = Some(Mode::Custom(params)),
                Err(error) => fail(&error),
            }
        } else if let Some(value) = arg.strip_prefix("--zstd=") {
            match Params::parse_zstd_option(value) {
                Ok((params, Some(level))) => {
                    if params != Params::new() {
                        fail(
                            "--zstd=level= cannot be combined with individual parameters: a level \
                             names a whole row",
                        );
                    }
                    mode = Some(Mode::Level(level));
                }
                Ok((params, None)) => mode = Some(Mode::Custom(params)),
                Err(error) => fail(&error),
            }
        } else if arg == "--zstd" {
            // `--zstd 1` as a separate argument, the way the zstd CLI accepts it.
            index += 1;
            match args.get(index) {
                Some(other) => match other.parse::<u8>() {
                    Ok(level) => mode = Some(Mode::Level(level)),
                    Err(_) => fail(&format!("--zstd {other}: expected a level number")),
                },
                None => fail("--zstd needs a level"),
            }
        } else if let Some(number) = arg.strip_prefix("-B") {
            let size = read_usize("-B", number);
            if size == 0 {
                fail("-B0: a block size of zero is not a block");
            }
            block_size = Some(size);
        } else if let Some(number) = arg.strip_prefix("-P") {
            compressibility = Some(read_u32("-P", number));
        } else if let Some(number) = arg.strip_prefix("-t") {
            time_limit_s = Some(read_u32("-t", number) as f64);
        } else if let Some(number) = arg.strip_prefix("-T") {
            target_speed = Some(read_u32("-T", number));
        } else if arg == "-s" {
            separate_files = true;
        } else if arg == "-h" || arg == "--help" {
            usage();
        } else if arg.starts_with('-') {
            fail(&format!(
                "unknown option '{arg}'; this build supports -S<params>, --zstd=..., -B#, -P#, \
                 -t#, -T# and -s"
            ));
        } else {
            files.push(arg.clone());
        }
        index += 1;
    }

    let mode = match mode {
        Some(mode) => mode,
        None => fail("no parameters given: use -S<params> or --zstd=level=N"),
    };
    if files.is_empty() && compressibility.is_none() {
        fail("no input: name files, or -P<percent> to benchmark a generated sample");
    }
    if !files.is_empty() && compressibility.is_some() {
        fail("-P describes a generated sample and cannot be combined with files");
    }
    Options {
        mode,
        files,
        block_size,
        compressibility,
        time_limit_s,
        target_speed,
        separate_files,
    }
}

fn read_u32(flag: &str, value: &str) -> u32 {
    value
        .parse()
        .unwrap_or_else(|_| fail(&format!("{flag}{value}: expected a number")))
}

fn read_usize(flag: &str, value: &str) -> usize {
    value
        .parse()
        .unwrap_or_else(|_| fail(&format!("{flag}{value}: expected a number")))
}

fn usage() -> ! {
    println!(
        "paramgrill: measure ruzstd parameter sets\n\
         \n\
         usage: paramgrill -S<params> [options] [file...]\n\
         \x20      paramgrill --zstd=level=N [options] [file...]\n\
         \n\
         parameters  -S w<c> h<s> l<t> S ...   e.g. -Sw16c15h16s2l5t0S2\n\
         \x20           --zstd=wlog=16,clog=15,hlog=16,slog=2,mml=5,tlen=0,strat=2\n\
         options     -B#   cut the input into blocks of # bytes\n\
         \x20           -P#   generate a sample at #% compressibility (takes no file)\n\
         \x20           -t#   stop after # seconds; an incomplete row says so\n\
         \x20           -T#   level-1 target speed, for the level table (not built here)\n\
         \x20           -s    one job per file, plus a total row\n"
    );
    std::process::exit(0)
}

fn fail(message: &str) -> ! {
    eprintln!("paramgrill: {message}");
    std::process::exit(1);
}

fn build_jobs(options: &Options) -> Result<Vec<Job>, String> {
    match options.compressibility {
        Some(percent) => Ok(vec![input::sample(percent, options.block_size)?]),
        None => {
            if options.separate_files {
                input::separate(&options.files, options.block_size)
            } else {
                Ok(vec![input::combined(&options.files, options.block_size)?])
            }
        }
    }
}

fn notes_for(mode: &Mode) -> Vec<String> {
    match mode {
        Mode::Custom(params) => params_map::translate(params)
            .map(|translated| translated.notes)
            .unwrap_or_default(),
        Mode::Level(_) => Vec::new(),
    }
}

/// A measured job and, when a time limit cut it short, the sentence that says so.
type RunResult = (Entry, Option<String>);

fn run_job(job: &Job, options: &Options) -> Result<RunResult, String> {
    let raw_len = job.raw_len();
    let (parameters, level) = match &options.mode {
        Mode::Custom(params) => (params_map::translate(params)?.parameters, None),
        Mode::Level(number) => {
            let numeric = CompressionLevel::numeric(*number);
            (
                CompressionParameters::for_size(numeric, Some(raw_len)),
                Some(*number),
            )
        }
    };

    // One compressor for the whole job, reused across blocks and runs: the pledge is set per block,
    // so a `-B` run pays the per-block frame overhead without paying the constructor once per block
    // - which the reference does not pay either.
    let mut compressor = FrameCompressor::with_parameters(parameters, None);
    let mut compress_times = Vec::with_capacity(RUNS);
    let mut sizes = Vec::with_capacity(RUNS);
    let mut last_frames: Vec<Vec<u8>> = Vec::new();
    let mut runs_done = 0usize;
    let started = Instant::now();
    for _ in 0..RUNS {
        let run_started = Instant::now();
        let mut total = 0usize;
        let mut frames = Vec::with_capacity(job.blocks.len());
        for block in &job.blocks {
            compressor.set_source_size(Some(block.len() as u64));
            compressor.set_source(block.as_slice());
            compressor.set_drain(Vec::new());
            compressor.compress();
            let frame = compressor
                .take_drain()
                .ok_or("the compressor produced no drain")?;
            total += frame.len();
            frames.push(frame);
        }
        compress_times.push(run_started.elapsed().as_secs_f64());
        sizes.push(total);
        last_frames = frames;
        runs_done += 1;
        if let Some(limit) = options.time_limit_s {
            if started.elapsed().as_secs_f64() >= limit {
                break;
            }
        }
    }

    // The size is a property of the encoder, not of the machine: a different number on a second run
    // is a defect, and the reference's R would drift with it.
    if sizes.iter().any(|size| *size != sizes[0]) {
        return Err(format!(
            "compressed size is not deterministic across runs: {sizes:?}"
        ));
    }
    let c_size = sizes[0];
    if c_size == 0 {
        return Err("the encoder produced empty frames".to_string());
    }

    // Every frame is round-tripped, not just the last one: with `-B` a broken block is as broken as
    // a broken file, and the sum being plausible would hide it.
    let mut decode_seconds = 0.0;
    for (block, frame) in job.blocks.iter().zip(&last_frames) {
        let start = Instant::now();
        let mut decoder = StreamingDecoder::new(std::io::Cursor::new(frame.as_slice()))
            .map_err(|error| format!("a block does not decode: {error:?}"))?;
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut out)
            .map_err(|error| format!("a block does not decode: {error}"))?;
        decode_seconds += start.elapsed().as_secs_f64();
        if out != *block {
            return Err("a block round-trips to different bytes".to_string());
        }
    }

    let completeness = match options.time_limit_s {
        Some(limit) if runs_done < RUNS => Some(format!(
            "-t{} stopped after {runs_done} of {RUNS} runs ({:.2}s elapsed): the row is the median \
             of {runs_done} run{}, not of {RUNS}",
            limit as u32,
            started.elapsed().as_secs_f64(),
            if runs_done == 1 { "" } else { "s" }
        )),
        _ => None,
    };

    Ok((
        Entry {
            level,
            params: match &options.mode {
                Mode::Custom(params) => *params,
                Mode::Level(number) => level_params(*number, raw_len),
            },
            ratio: raw_len as f64 / c_size as f64,
            compress_mbps: mbps(raw_len, median(compress_times)),
            decompress_mbps: mbps(raw_len, decode_seconds),
        },
        completeness,
    ))
}

#[derive(Default)]
struct Totals {
    raw: u64,
    compressed: u64,
    compress_seconds: f64,
    decode_seconds: f64,
    entries: usize,
}

impl Totals {
    fn add(&mut self, entry: &Entry, raw_len: u64) {
        self.entries += 1;
        self.raw += raw_len;
        self.compressed += (raw_len as f64 / entry.ratio).round() as u64;
        self.compress_seconds += raw_len as f64 / (entry.compress_mbps * 1_000_000.0);
        self.decode_seconds += raw_len as f64 / (entry.decompress_mbps * 1_000_000.0);
    }

    /// The combined line for `-s`.
    ///
    /// Deliberately *not* in the row format: a total has no single parameter set, and printing one
    /// would mean printing the minimums, which reads as "these were the parameters" and is false.
    /// The numbers a reader needs are the ratio, the two speeds and the byte counts.
    fn line_with_label(&self, label: &str) -> String {
        if self.entries == 0 || self.compressed == 0 {
            return format!("/* {label} */       nothing measured");
        }
        format!(
            "/* {label}: {} job{} */  R={:5.3} at {:5.1} MB/s - {:5.1} MB/s   ({} -> {} bytes)",
            self.entries,
            if self.entries == 1 { "" } else { "s" },
            self.raw as f64 / self.compressed as f64,
            mbps(self.raw, self.compress_seconds),
            mbps(self.raw, self.decode_seconds),
            self.raw,
            self.compressed
        )
    }
}

/// The row a level resolves to, for the printed line's left-hand side.
///
/// Resolved against the source size, because that is what the encoder used: the reference's table
/// has four rows and picking one by the wrong band is exactly the mistake that made a 1.5 KB
/// descriptor compress 7 % worse than the reference. A row printed from `from_level` alone would
/// describe a large source no matter what was compressed.
fn level_params(number: u8, src_size: u64) -> Params {
    let level = CompressionLevel::numeric(number);
    let parameters = CompressionParameters::for_size(level, Some(src_size));
    let mut params = Params::new();
    // The window is reported as the log the frame advertises, which is what a reader comparing
    // against `ZSTD_defaultCParameters` looks at.
    params.set(
        Var::Wlog,
        params_map::effective_window_log(parameters.window_blocks),
    );
    if let Some(chain_log) = parameters.chain_log {
        params.set(Var::Clog, chain_log);
    }
    if let Some(hash_log) = parameters.hash_log {
        params.set(Var::Hlog, hash_log);
    }
    if let Some(search_log) = parameters.search_log {
        params.set(Var::Slog, search_log);
    }
    params.set(Var::Mml, parameters.min_match as u32);
    if let Some(target_length) = parameters.target_length {
        params.set(Var::Tlen, target_length);
    }
    params.set(Var::Strat, strategy_number(parameters.strategy));
    params
}

fn strategy_number(strategy: ruzstd::encoding::Strategy) -> u32 {
    match strategy {
        ruzstd::encoding::Strategy::Fast => 1,
        ruzstd::encoding::Strategy::DFast => 2,
        ruzstd::encoding::Strategy::Greedy => 3,
        ruzstd::encoding::Strategy::Lazy { depth: 1 } => 4,
        ruzstd::encoding::Strategy::Lazy { .. } => 5,
        ruzstd::encoding::Strategy::BtLazy2 => 6,
        ruzstd::encoding::Strategy::None => 0,
    }
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).expect("no NaN in a duration"));
    values[values.len() / 2]
}

/// MB/s at the reference's unit: one megabyte is 1 000 000 bytes, so bytes per microsecond is the
/// same number.
fn mbps(bytes: u64, seconds: f64) -> f64 {
    if seconds <= 0.0 {
        return 0.0;
    }
    bytes as f64 / seconds / 1_000_000.0
}
