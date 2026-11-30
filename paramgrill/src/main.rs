//! `paramgrill` for the ruzstd encoder: measure parameter sets, search for better ones, and print
//! the result in the reference's own format.
//!
//! Ported from `tests/paramgrill.c` (zstd 1.4.8). Covered here: the single run (`-S`, `--zstd=`),
//! the input modes (`-B`, `-P`, `-T`, `-t`, `-s`) and the search (`--optimize=...`) as far as this
//! crate's parameter space allows. The level table is `ZSTD-3.5`.
//!
//! Measurement is this crate's own harness, not a port of `benchfn.c`: one warm compressor reused
//! across blocks and repetitions, the median of several runs - the arrangement `zstd -b` uses, which
//! is what makes the speed column comparable with the reference's at all.

mod bench;
mod datagen;
mod input;
mod mapping;
mod memo;
mod optimizer;
mod params;
mod params_map;
mod report;
mod table;

use ruzstd::encoding::{CompressionLevel, CompressionParameters};

use input::Job;
use optimizer::{Candidate, Constraint, Optimizer};
use params::{Params, Rng, Var};
use report::{Columns, Entry};

/// How many levels seed the search; `--no-seed` narrows it to one.
const SEED_LEVELS: u8 = 9;

enum Mode {
    /// `-S` / `--zstd=wlog=..`: explicit parameters, printed as a custom row.
    Custom(Params),
    /// `--zstd=level=N`: the crate's own row for that level, printed as a table row.
    Level(u8),
}

struct Options {
    /// `None` means the reference's table-generation mode: no `-S`, no `--zstd=`, no `--optimize`.
    mode: Option<Mode>,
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
    /// `--optimize=...`: search instead of measuring one set.
    optimise: Option<Constraint>,
    /// `--no-seed`: seed from one level only.
    no_seed: bool,
    /// `--display=`: which columns a printed row carries.
    display: Columns,
    /// How long the table search may run. The reference defaults to about 27 hours; this build
    /// states a number it can finish, and says so before starting.
    table_seconds: f64,
}

fn main() {
    let options = parse_options();

    // Every run, before any measurement: which of the reference's parameters this build honours,
    // which it translates, and which it does not read at all. A run without this report would be a
    // run whose row looks complete and is not.
    for line in mapping::report() {
        eprintln!("{line}");
    }

    if options.mode.is_none() {
        generate_table(&options);
        return;
    }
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

    if let Some(constraint) = options.optimise {
        let vary = variables_for(&options);
        for line in mapping::search_report(&vary) {
            eprintln!("{line}");
        }
        if options.display != Columns::all() {
            eprintln!(
                "note: --display= narrows the printed row; the parse-back check is skipped, because \
                 a row with columns missing is not a row the reference's parser would accept"
            );
        }
        for job in &jobs {
            optimise_job(job, &options, constraint);
        }
        return;
    }

    let mut totals = Totals::default();
    for job in &jobs {
        print_banner(job, &options);
        let (entry, completeness) = match run_job(job, &options) {
            Ok(result) => result,
            Err(error) => fail(&error),
        };
        print_entry(&entry, completeness.as_deref(), &options.display);
        totals.add(&entry, job.raw_len());
        for note in notes_for(options.mode()) {
            eprintln!("note: {note}");
        }
        for note in unused_notes_for(options.mode()) {
            eprintln!("note: {note}");
        }
    }
    if options.separate_files && jobs.len() > 1 {
        // The reference prints nothing extra for `-s`; a reader comparing two runs wants the
        // combined number without adding rows by hand, so it is printed and labelled as a total.
        println!("{}", totals.line_with_label("Total"));
    }
}

fn print_banner(job: &Job, options: &Options) {
    // The reference prints `using <name>:` before a result; both the generated sample and a `-s`
    // run get one so a reader knows which row is which without counting lines.
    match (&job.banner, options.separate_files) {
        (Some(banner), _) => println!("{banner}"),
        (None, true) => println!("using {}:", job.label),
        (None, false) => {}
    }
    if job.blocks.len() > 1 {
        println!("blocks: {}", job.block_sizes());
    }
}

/// Print a row, after checking that the same parser that reads the reference's output can read it.
///
/// A format that only *looks* right is the failure this catches: the row would print and then be
/// rejected by every tool that compares against `paramgrill.c`.
fn print_entry(entry: &Entry, completeness: Option<&str>, columns: &Columns) {
    let line = if columns.is_full() {
        match entry.level {
            Some(_) => entry.level_line(),
            None => entry.custom_line(),
        }
    } else {
        match entry.level {
            Some(_) => entry.level_line_with(columns),
            None => entry.line_with_label_and("Custom Level", columns),
        }
    };
    if !columns.is_full() {
        // A narrow row is the reader's choice and cannot be parsed back as a full one; the point of
        // the check is that a *complete* row round-trips.
        println!("{line}");
        if let Some(note) = completeness {
            eprintln!("note: {note}");
        }
        return;
    }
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
}

impl Options {
    /// The mode, once the table branch has returned; `None` cannot reach the callers of this.
    fn mode(&self) -> &Mode {
        self.mode
            .as_ref()
            .expect("table mode returns before any caller asks for a mode")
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
    let mut optimise = None;
    let mut no_seed = false;
    let mut display = Columns::all();
    let mut table_seconds = 30.0;
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        if let Some(spec) = arg.strip_prefix("--optimize=") {
            optimise = Some(parse_optimize(spec));
        } else if let Some(spec) = arg.strip_prefix("-S") {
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
        } else if let Some(spec) = arg.strip_prefix("--display=") {
            match Columns::parse(spec) {
                Ok(columns) => display = columns,
                Err(error) => fail(&error),
            }
        } else if arg == "--no-seed" {
            no_seed = true;
        } else if let Some(number) = arg.strip_prefix("-B") {
            let size = read_usize("-B", number);
            if size == 0 {
                fail("-B0: a block size of zero is not a block");
            }
            block_size = Some(size);
        } else if let Some(number) = arg.strip_prefix("-P") {
            compressibility = Some(read_u32("-P", number));
        } else if let Some(number) = arg.strip_prefix("-t") {
            let seconds = read_u32("-t", number) as f64;
            time_limit_s = Some(seconds);
            // The same flag bounds the table search: a table has no "runs" to cut short, it has a
            // wall clock, and the reference's own `-t` is exactly that.
            table_seconds = seconds;
        } else if let Some(number) = arg.strip_prefix("-T") {
            target_speed = Some(read_u32("-T", number));
        } else if arg == "-s" {
            separate_files = true;
        } else if arg == "-h" || arg == "--help" {
            usage();
        } else if arg.starts_with('-') {
            fail(&format!(
                "unknown option '{arg}'; this build supports --optimize=..., -S<params>, \
                 --zstd=..., -B#, -P#, -t#, -T#, -s and --no-seed"
            ));
        } else {
            files.push(arg.clone());
        }
        index += 1;
    }

    // `--optimize` decides its own parameters: it starts from the levels and from whatever `-S`
    // fixes. Without `-S` nothing is held, which is also the reference's behaviour.
    if optimise.is_some() {
        mode = Some(mode.unwrap_or(Mode::Custom(Params::new())));
    }
    // No mode at all is the reference's table-generation mode, as `g_singleRun == 0` is there.
    if mode.is_none() && optimise.is_some() {
        fail("--optimize names a single configuration; a level table is built with no -S at all");
    }
    if mode.is_none() && files.is_empty() {
        fail(
            "no input: building a level table needs real data (a named file), because the table is \
             a distribution of configurations over measured speed",
        );
    }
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
        optimise,
        no_seed,
        display,
        table_seconds,
    }
}

/// `--optimize=cSpeed=...,level=...,tries=...` - the reference's own key names, both spellings.
fn parse_optimize(spec: &str) -> Constraint {
    let mut constraint = Constraint::default();
    for part in spec.split(',').filter(|part| !part.is_empty()) {
        let Some((key, raw)) = part.split_once('=') else {
            fail(&format!("'{part}' is not key=value in --optimize"));
        };
        let number = |what: &str| -> u64 {
            raw.parse()
                .unwrap_or_else(|_| fail(&format!("{what}={raw}: expected a number")))
        };
        match key {
            // The reference takes these in bytes per second, not MB/s: `cSpeed=1000` is one
            // kilobyte a second, so a target nobody can reach fails honestly instead of looking
            // gentle. Naming the unit in the error is cheaper than a search over a wrong scale.
            "compressionSpeed" | "cSpeed" => constraint.c_speed = number(key),
            "decompressionSpeed" | "dSpeed" => constraint.d_speed = number(key),
            "compressionMemory" | "cMem" => constraint.c_mem = Some(number(key)),
            "strict" | "stc" => constraint.strictness = Some(number(key) as u32),
            "maxTries" | "tries" => constraint.max_tries = number(key) as u32,
            "memoLimitLog" | "memLog" => constraint.memo_log = Some(number(key) as u32),
            "level" | "lvl" => {
                constraint.level = Some(number(key) as u8);
            }
            "speedForRatio" | "speedRatio" => {
                constraint.ratio_multiplier = raw
                    .parse()
                    .unwrap_or_else(|_| fail(&format!("{key}={raw}: expected a number")))
            }
            other => fail(&format!(
                "unknown key '{other}' in --optimize; known: compressionSpeed/cSpeed, \
                 decompressionSpeed/dSpeed, compressionMemory/cMem, strict/stc, maxTries/tries, \
                 memoLimitLog/memLog, level/lvl, speedForRatio/speedRatio"
            )),
        }
    }
    if let Some(strictness) = constraint.strictness {
        if strictness == 0 || strictness > 100 {
            fail("strict= must be 1..=100");
        }
    }
    constraint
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
        "paramgrill: measure and search ruzstd parameter sets\n\
         \n\
         usage: paramgrill -S<params> [options] [file...]\n\
         \x20      paramgrill --zstd=level=N [options] [file...]\n\
         \x20      paramgrill --optimize=<target> [-S<fixed params>] [options] [file...]\n\
         \n\
         parameters  -S w<c> h<s> l<t> S ...   e.g. -Sw16c15h16s2l5t0S2\n\
         \x20           --zstd=wlog=16,clog=15,hlog=16,slog=2,mml=5,tlen=0,strat=2\n\
         target      --optimize=compressionSpeed=<bytes/s>,decompressionSpeed=<bytes/s>,\n\
         \x20                      compressionMemory=<bytes>,strict=<percent>,maxTries=<n>,\n\
         \x20                      memoLimitLog=<log>,level=<n>,speedForRatio=<x>\n\
         options     -B#   cut the input into blocks of # bytes\n\
         \x20           -P#   generate a sample at #% compressibility (takes no file)\n\
         \x20           -t#   stop after # seconds; an incomplete row says so\n\
         \x20           -T#   level-1 target speed, for the level table (not built here)\n\
         \x20           -s    one job per file, plus a total row\n\
         \x20           --no-seed   seed the search from level 1 only\n\
         \x20           --display=wlog,mml   print only these columns (names as in the table)\n"
    );
    std::process::exit(0)
}

fn fail(message: &str) -> ! {
    eprintln!("paramgrill: {message}");
    std::process::exit(1);
}

/// What a search may move: everything `-S` did not name.
///
/// `strategy` is excluded because the loop over strategies moves it wholesale rather than one step
/// at a time, and it is reported separately by `mapping::search_report`.
fn variables_for(options: &Options) -> Vec<Var> {
    let fixed = match options.mode() {
        Mode::Custom(params) => *params,
        // `--zstd=level=N` names no `-S`, so the search is free over everything that exists.
        Mode::Level(_) => Params::new(),
    };
    fixed
        .free_variables()
        .into_iter()
        .filter(|var| *var != Var::Strat)
        .collect()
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

/// The parameters the caller named that the chosen strategy does not read.
///
/// Only for a set the caller wrote: a level's row carries numbers its own strategy ignores by
/// construction, and reporting those would be noise rather than honesty.
fn unused_notes_for(mode: &Mode) -> Vec<String> {
    match mode {
        Mode::Custom(params) => {
            let strategy = params.get(Var::Strat).unwrap_or(Var::Strat.min());
            params.unused_notes(strategy)
        }
        Mode::Level(_) => Vec::new(),
    }
}

/// A measured job and, when a time limit cut it short, the sentence that says so.
type RunResult = (Entry, Option<String>);

fn run_job(job: &Job, options: &Options) -> Result<RunResult, String> {
    let raw_len = job.raw_len();
    let (parameters, level) = match options.mode() {
        Mode::Custom(params) => (params_map::translate(params)?.parameters, None),
        Mode::Level(number) => {
            let numeric = CompressionLevel::numeric(i32::from(*number));
            (
                CompressionParameters::for_size(numeric, Some(raw_len)),
                Some(*number),
            )
        }
    };

    let (measured, runs) = bench::measure(job, parameters, options.time_limit_s)?;
    let completeness = match options.time_limit_s {
        Some(limit) if runs < bench::RUNS => Some(format!(
            "-t{} stopped after {runs} of {} runs: the row is the median of {runs} run{}, not of {}",
            limit as u32,
            bench::RUNS,
            if runs == 1 { "" } else { "s" },
            bench::RUNS
        )),
        _ => None,
    };

    Ok((
        Entry {
            level,
            params: match options.mode() {
                Mode::Custom(params) => *params,
                Mode::Level(number) => level_params(*number, raw_len),
            },
            ratio: measured.ratio(raw_len),
            compress_mbps: measured.c_speed_mbps(),
            decompress_mbps: measured.d_speed_mbps(),
        },
        completeness,
    ))
}

/// `BMK_generate_cLevelTable`: measure configurations and distribute them over the levels.
///
/// The level-1 speed floor comes from `-T#` when given, and otherwise from level 1's own measured
/// speed with the reference's 31/32 margin. Either way it is a measurement, so the floor - and with
/// it the table - depends on the machine; that is stated before the search, not after it.
fn generate_table(options: &Options) {
    let job = match input::combined(&options.files, options.block_size) {
        Ok(job) => job,
        Err(error) => fail(&error),
    };
    let raw_len = job.raw_len();
    if raw_len == 0 {
        fail("the input is empty: a level table built from nothing would be a table of noise");
    }
    let max_block_len = job
        .blocks
        .iter()
        .map(|block| block.len() as u64)
        .max()
        .unwrap_or(1);

    let mut bench_call = |params: &Params| -> Result<bench::Measured, String> {
        let translated = params_map::translate(params)?;
        bench::measure(&job, translated.parameters, None).map(|(measured, _)| measured)
    };

    // The level-1 floor.
    let level1_speed = match options.target_speed {
        Some(target) => {
            eprintln!(
                "note: -T{target} sets the level-1 floor to {} bytes/s; the table is built against \
                 the number you named",
                u64::from(target) * 1_000_000
            );
            u64::from(target) * 1_000_000
        }
        None => {
            let seed = table::seed_params(1, raw_len);
            let measured = match bench_call(&seed) {
                Ok(measured) => measured,
                Err(error) => fail(&error),
            };
            let speed = measured.c_speed * 31 / 32;
            eprintln!(
                "note: no -T: level 1 measured {} bytes/s, so the level-1 floor is 31/32 of that, \
                 {speed} bytes/s, as the reference does",
                measured.c_speed
            );
            speed
        }
    };

    eprintln!(
        "note: the table search is bounded by {} s of wall clock (-t# to change it); the reference \
         runs until its time limit, which defaults to about 27 hours",
        options.table_seconds as u32
    );
    eprintln!(
        "note: a level table distributes configurations by measured speed, so this one is a \
         property of this machine and this input; every row carries the speeds it was assigned on"
    );

    let constraints = table::constraints(level1_speed);
    let seeds: Vec<Params> = (1..=table::LEVELS)
        .map(|level| table::seed_params(i32::from(level), raw_len))
        .collect();
    let builder = table::Builder::new(
        table::LEVELS,
        raw_len,
        max_block_len,
        constraints.to_vec(),
        options.table_seconds,
        &mut bench_call,
    );
    let built = match builder.run(seeds) {
        Ok(built) => built,
        Err(error) => fail(&error),
    };

    for line in table::heading() {
        println!("{line}");
    }
    for row in built.rows() {
        // The same check every other row gets: it must read back with the reference's parser.
        match Entry::parse(&row) {
            Ok(parsed) => {
                if parsed.level.is_some() && parsed.params != Params::new() {
                    let line = parsed.level_line();
                    if line != row {
                        fail(&format!("a table row does not read back: {row}"));
                    }
                }
            }
            Err(error) => fail(&format!("a table row is not parseable ({error}): {row}")),
        }
        println!("{row}");
    }
    println!("{}", table::uncovered_note());
    eprintln!(
        "note: {} configurations measured, {} level assignments made, {} of {} levels filled",
        built.benchmarks,
        built.improvements,
        built.filled().len(),
        table::LEVELS
    );
    for (level, params, measured) in built.filled() {
        eprintln!(
            "note: level {level}: --zstd={} (R={:.3} at {:.1} MB/s - {:.1} MB/s)",
            zstd_line(&params),
            measured.ratio(raw_len),
            measured.c_speed_mbps(),
            measured.d_speed_mbps()
        );
    }

    // A level that repeats its predecessor is not a defect to hide: it means no configuration was
    // found between the two speed floors, and the reason is worth stating where the table is read.
    // Group consecutive levels that ended up with the same set: the run is what a reader sees, and
    // the reason a run exists is the ladder, not the search, so it is worth one sentence.
    let mut runs: Vec<(u8, u8, String)> = Vec::new();
    for (level, params, _) in built.filled() {
        let spec = zstd_line(&params);
        match runs.last_mut() {
            Some((_, end, previous)) if *end + 1 == level && *previous == spec => *end = level,
            _ => runs.push((level, level, spec)),
        }
    }
    let flat: Vec<String> = runs
        .iter()
        .filter(|(start, end, _)| start != end)
        .map(|(start, end, _)| format!("{start}..{end}"))
        .collect();
    if !flat.is_empty() {
        eprintln!(
            "note: levels {} share a row: no configuration was found between their speed floors. \
             The ladder is 23 % per level, so {} levels cover {:.1}x of speed; the strategies here \
             span far more than that, so the deepest levels end up with the best set that still \
             clears the highest floor. A longer -t# fills the middle of the table, not its ends.",
            flat.join(", "),
            table::LEVELS,
            1.0 / (49.0f64 / 64.0).powi(i32::from(table::LEVELS) - 1)
        );
    }
}

/// The search for one job: seed from the levels, climb, then move between strategies.
fn optimise_job(job: &Job, options: &Options, mut constraint: Constraint) {
    let raw_len = job.raw_len();
    let fixed = match options.mode() {
        Mode::Custom(params) => *params,
        Mode::Level(number) => level_params(*number, raw_len),
    };

    let mut bench_call = |params: &Params| -> Result<bench::Measured, String> {
        let translated = params_map::translate(params)?;
        bench::measure(job, translated.parameters, None).map(|(measured, _)| measured)
    };

    // Level mode: the level's own numbers are the thing to beat, not a wall to satisfy.
    let level_target = constraint.level.map(|level| {
        let numeric = CompressionLevel::numeric(i32::from(level));
        let parameters = CompressionParameters::for_size(numeric, Some(raw_len));
        match bench::measure(job, parameters, None) {
            Ok((measured, _)) => measured,
            Err(error) => fail(&error),
        }
    });
    if let Some(level) = level_target {
        let strictness = constraint.effective_strictness() as u64;
        constraint.c_speed = level.c_speed * strictness / 100;
        constraint.d_speed = level.d_speed * strictness / 100;
        // Said before the search, not after: on a loaded machine the same set measures 393 and 733
        // MB/s in two consecutive processes, so a floor taken from a measurement can move between
        // runs. The search is still steered by size, and the floor decides feasibility - which is
        // the reference's arrangement, and its limitation.
        eprintln!(
            "note: level={} takes its speed floor from a measurement ({} / {} bytes/s); on a \
             loaded machine the winner can differ between runs. A target with no measured term \
             (cSpeed/dSpeed/cMem only) is reproducible.",
            constraint.level.unwrap_or(0),
            constraint.c_speed,
            constraint.d_speed
        );
    }

    // Seeds: each level's row, with whatever `-S` fixed laid over it.
    let last_seed = if options.no_seed { 1 } else { SEED_LEVELS };
    let mut seeds = Vec::new();
    for level in 1..=last_seed {
        let mut params = level_params(level, raw_len);
        for var in Var::ALL {
            if let Some(value) = fixed.get(var) {
                params.set(var, value);
            }
        }
        params = params_map::effective(&params.sanitized());
        if !params.valid() {
            continue;
        }
        let translated = match params_map::translate(&params) {
            Ok(translated) => translated,
            Err(error) => fail(&error),
        };
        match bench_call(&params) {
            Ok(measured) => seeds.push(Candidate {
                params,
                measured,
                memory: optimizer::estimate_memory(&translated.parameters),
            }),
            Err(error) => fail(&error),
        }
    }
    if seeds.is_empty() {
        fail("no seed level produced a measurable parameter set");
    }
    let seed_benchmarks = seeds.len() as u64;

    let fixed_strategy = fixed.get(Var::Strat);
    let max_block_len = job
        .blocks
        .iter()
        .map(|block| block.len() as u64)
        .max()
        .unwrap_or(1);
    let vary = variables_for(options);
    let mut optimizer = Optimizer::new(
        constraint,
        level_target,
        raw_len,
        max_block_len,
        vary,
        Rng::new(0x5eed),
        &mut bench_call,
    );
    let winner = match optimizer.run(&seeds, fixed_strategy) {
        Ok(winner) => winner,
        Err(error) => fail(&error),
    };
    let (memo_hits, _memo_stores, memo_entries) = optimizer.memo_stats();

    if !optimizer.is_feasible(&winner) {
        // The reference's `No feasible solution found`. The best candidate is printed with the
        // reason it does not pass, because a search that returns its best-of-bad as a winner is
        // the failure mode this whole task exists to avoid.
        let measured = &winner.measured;
        eprintln!(
            "paramgrill: no feasible solution for {}\n\
             \x20 best measured: R={:.3} at {:.1} MB/s - {:.1} MB/s, memory {} bytes\n\
             \x20 it fails:{}",
            constraint.describe(),
            measured.ratio(raw_len),
            measured.c_speed_mbps(),
            measured.d_speed_mbps(),
            winner.memory,
            failures_against(&constraint, measured, winner.memory)
        );
        eprintln!(
            "note: {} parameter sets measured ({} seeds + {} in the search, {memo_hits} memo hits, {memo_entries} memo entries)",
            seed_benchmarks + optimizer.benchmarks,
            seed_benchmarks,
            optimizer.benchmarks
        );
        std::process::exit(1);
    }

    let entry = Entry {
        level: None,
        params: winner.params,
        ratio: winner.measured.ratio(raw_len),
        compress_mbps: winner.measured.c_speed_mbps(),
        decompress_mbps: winner.measured.d_speed_mbps(),
    };
    print_entry(&entry, None, &options.display);
    println!("--zstd={}", zstd_line(&winner.params));
    eprintln!(
        "note: {} parameter sets measured ({} seeds + {} in the search, {memo_hits} memo hits, {memo_entries} memo entries)",
        seed_benchmarks + optimizer.benchmarks,
        seed_benchmarks,
        optimizer.benchmarks
    );
}

/// Why a candidate failed, named one constraint at a time - not "did not pass".
fn failures_against(constraint: &Constraint, measured: &bench::Measured, memory: u64) -> String {
    let mut reasons = Vec::new();
    if constraint.c_speed != 0 && measured.c_speed < constraint.c_speed {
        reasons.push(format!(
            " cSpeed {} < {}",
            measured.c_speed, constraint.c_speed
        ));
    }
    if constraint.d_speed != 0 && measured.d_speed < constraint.d_speed {
        reasons.push(format!(
            " dSpeed {} < {}",
            measured.d_speed, constraint.d_speed
        ));
    }
    if let Some(limit) = constraint.c_mem {
        if memory > limit {
            reasons.push(format!(" cMem {memory} > {limit}"));
        }
    }
    if reasons.is_empty() {
        " nothing, which means the search lost its own winner".to_string()
    } else {
        reasons.join(";")
    }
}

/// The winner as a command line the reference's own binary would accept.
fn zstd_line(params: &Params) -> String {
    let params = params.with_minimums();
    Var::ALL
        .iter()
        .map(|var| {
            format!(
                "{}={}",
                var.long_name(),
                params.get(*var).unwrap_or(var.min())
            )
        })
        .collect::<Vec<_>>()
        .join(",")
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
    let level = CompressionLevel::numeric(i32::from(number));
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
        ruzstd::encoding::Strategy::BtOpt => 7,
        ruzstd::encoding::Strategy::BtUltra => 8,
        ruzstd::encoding::Strategy::BtUltra2 => 9,
        ruzstd::encoding::Strategy::None => 0,
    }
}

/// MB/s at the reference's unit: one megabyte is 1 000 000 bytes.
fn mbps(bytes: u64, seconds: f64) -> f64 {
    if seconds <= 0.0 {
        return 0.0;
    }
    bytes as f64 / seconds / 1_000_000.0
}
