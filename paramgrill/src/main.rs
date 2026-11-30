//! `paramgrill` for the ruzstd encoder: one parameter set, measured and printed in the reference's
//! own format.
//!
//! Ported from `tests/paramgrill.c` (zstd 1.4.8). This binary covers the single-run mode of
//! `ZSTD-3.2`: `-S<params>` and `--zstd=<key=value,...>`. The search (`--optimize`), the input
//! modes (`-B`, `-P`, `-T`, `-t`, `-s`) and the level table belong to `ZSTD-3.3`..`ZSTD-3.5`.
//!
//! Measurement is the crate's own harness, not a port of `benchfn.c`: a warm compressor, five
//! compressions, median - the same arrangement `zstd -b` uses, which is what makes our speed
//! comparable with the reference's column at all.

mod params;
mod params_map;
mod report;

use std::fs;
use std::time::Instant;

use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::{CompressionLevel, FrameCompressor};

use params::Params;
use report::Entry;

const RUNS: usize = 5;

enum Mode {
    /// `-S`: explicit parameters, printed as a custom row.
    Custom(Params),
    /// `--zstd=wlog=..`: explicit parameters, printed as a custom row.
    CustomFromOption(Params),
    /// `--zstd=level=N`: the crate's own row for that level, printed as a table row.
    Level(u8),
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut mode: Option<Mode> = None;
    let mut files: Vec<String> = Vec::new();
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
                Ok((params, None)) => mode = Some(Mode::CustomFromOption(params)),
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
        } else if arg.starts_with('-') {
            fail(&format!(
                "unknown option '{arg}'; this build supports -S<params> and --zstd=..."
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
    if files.is_empty() {
        fail("no input files");
    }

    for path in &files {
        let raw = match fs::read(path) {
            Ok(raw) => raw,
            Err(error) => fail(&format!("cannot read {path}: {error}")),
        };
        match run_one(&mode, &raw) {
            Ok(entry) => {
                let line = match entry.level {
                    Some(_) => entry.level_line(),
                    None => entry.custom_line(),
                };
                // Read the line back with the same parser that reads the reference's output. A
                // format that only *looks* right is the failure this catches: the row would print
                // and then be rejected by every tool that compares against `paramgrill.c`.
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
                for note in notes_for(&mode) {
                    eprintln!("note: {note}");
                }
            }
            Err(error) => fail(&error),
        }
    }
}

fn notes_for(mode: &Mode) -> Vec<String> {
    match mode {
        Mode::Custom(params) | Mode::CustomFromOption(params) => {
            match params_map::translate(params) {
                Ok(translated) => translated.notes,
                Err(_) => Vec::new(),
            }
        }
        Mode::Level(_) => Vec::new(),
    }
}

fn fail(message: &str) -> ! {
    eprintln!("paramgrill: {message}");
    std::process::exit(1);
}

fn run_one(mode: &Mode, raw: &[u8]) -> Result<Entry, String> {
    let src_size = raw.len() as u64;
    let (parameters, level) = match mode {
        Mode::Custom(params) | Mode::CustomFromOption(params) => {
            (params_map::translate(params)?.parameters, None)
        }
        Mode::Level(number) => {
            let numeric = ruzstd::encoding::CompressionLevel::numeric(*number);
            (
                ruzstd::encoding::CompressionParameters::for_size(numeric, Some(src_size)),
                Some(*number),
            )
        }
    };

    // A warm compressor: built once, then `compress` per run. This is what `zstd -b` measures, and
    // the constructor is not part of the encoder's speed.
    let mut compressor = FrameCompressor::with_parameters(parameters, Some(src_size));
    let mut sizes = Vec::with_capacity(RUNS);
    let mut times = Vec::with_capacity(RUNS);
    let mut frame: Vec<u8> = Vec::new();
    for _ in 0..RUNS {
        compressor.set_source(raw);
        compressor.set_drain(Vec::new());
        let start = Instant::now();
        compressor.compress();
        times.push(start.elapsed().as_secs_f64());
        frame = compressor
            .take_drain()
            .ok_or("the compressor produced no drain")?;
        sizes.push(frame.len());
    }
    // The size is a property of the encoder, not of the machine: a different number on a second run
    // is a defect in the encoder, and the reference's R would drift with it.
    if sizes.iter().any(|size| *size != sizes[0]) {
        return Err(format!(
            "compressed size is not deterministic across runs: {sizes:?}"
        ));
    }
    let c_size = sizes[0];

    let mut decode_times = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let start = Instant::now();
        let mut decoder = StreamingDecoder::new(std::io::Cursor::new(frame.as_slice()))
            .map_err(|error| format!("the frame does not decode: {error:?}"))?;
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut out)
            .map_err(|error| format!("the frame does not decode: {error}"))?;
        decode_times.push(start.elapsed().as_secs_f64());
        if out != raw {
            return Err("the frame round-trips to different bytes".to_string());
        }
    }

    Ok(Entry {
        level,
        params: match mode {
            Mode::Custom(params) | Mode::CustomFromOption(params) => *params,
            Mode::Level(number) => level_params(*number, src_size),
        },
        ratio: src_size as f64 / c_size as f64,
        compress_mbps: mbps(src_size, median(times)),
        decompress_mbps: mbps(src_size, median(decode_times)),
    })
}

/// The row a level resolves to, for the printed line's left-hand side.
///
/// Resolved against the source size, because that is what the encoder used: the reference's table
/// has four rows and picking one by the wrong band is exactly the mistake that made a 1.5 KB
/// descriptor compress 7 % worse than the reference. A row printed from `from_level` alone would
/// describe a large source no matter what was compressed.
fn level_params(number: u8, src_size: u64) -> Params {
    let level = CompressionLevel::numeric(number);
    let parameters = ruzstd::encoding::CompressionParameters::for_size(level, Some(src_size));
    let mut params = Params::new();
    // The window is reported as the log the frame advertises, which is what a reader comparing
    // against `ZSTD_defaultCParameters` looks at.
    params.set(
        params::Var::Wlog,
        params_map::effective_window_log(parameters.window_blocks),
    );
    if let Some(chain_log) = parameters.chain_log {
        params.set(params::Var::Clog, chain_log);
    }
    if let Some(hash_log) = parameters.hash_log {
        params.set(params::Var::Hlog, hash_log);
    }
    if let Some(search_log) = parameters.search_log {
        params.set(params::Var::Slog, search_log);
    }
    params.set(params::Var::Mml, parameters.min_match as u32);
    if let Some(target_length) = parameters.target_length {
        params.set(params::Var::Tlen, target_length);
    }
    params.set(params::Var::Strat, strategy_number(parameters.strategy));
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
