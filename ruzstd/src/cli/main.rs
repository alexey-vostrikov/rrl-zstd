//! `zstd`: the reference CLI's command line, over this crate's encoder and decoder.
//!
//! Built only with the `cli` feature, because a command line tool is not something a library
//! dependency should compile:
//!
//! ```sh
//! cargo build --release -p ruzstd --features cli
//! ```
//!
//! The point is that a script written for `zstd` runs unchanged: `-19`, `--fast=3`, `-o file`,
//! `-dcv`, `--`, and `-` for standard input all mean what they mean there. What cannot be honoured
//! is refused by name and reason rather than silently ignored - see `args.rs`, whose table covers
//! every key the reference documents and whose test reads that list from the reference's own help
//! text in `docs/zstd-cli-1.4.8-help.txt`.
//!
//! Three gaps are worth knowing before using it:
//!
//! * **Levels 16..=22 are refused.** They are the optimal parsers, which this crate does not
//!   implement; level 15 is the deepest that runs.
//! * **`--no-check` is refused.** The XXH64 checksum is compiled into the frame (`hash` feature),
//!   so dropping it would produce different bytes.
//! * **`-T#` is accepted and has no effect.** The frame written is a single-threaded one, which is
//!   a legal reading of the key; the speed is not.

mod args;
mod format;

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ruzstd::decoding::FrameDecoder;
use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::{CompressionLevel, CompressionParameters, FrameCompressor};

use args::{Effect, Mode, Options};
use format::fmt_size;

/// Suffixes a decompressed file loses, longest first so `.zstd` is not read as `.zst` plus `d`.
const SUFFIXES: [&str; 2] = [".zstd", ".zst"];

fn main() -> ExitCode {
    let options = match args::parse(std::env::args_os().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("zstd: {error}");
            return ExitCode::from(1);
        }
    };

    match options.mode {
        Mode::Help => {
            print!("{}", help());
            return ExitCode::SUCCESS;
        }
        Mode::Version => {
            // The reference's own version line, with the encoder named: a script that parses this
            // line gets the shape it expects, and a human gets told which encoder answered.
            println!(
                "*** zstd command line interface (ruzstd {}) ***",
                env!("CARGO_PKG_VERSION")
            );
            return ExitCode::SUCCESS;
        }
        _ => {}
    }

    // Accepted keys with no effect on the output. Printed unless -q, because a user who asked for
    // eight threads deserves to hear that one was used.
    if options.quiet == 0 {
        for (key, effect, why) in &options.unsupported {
            if *effect == Effect::None {
                eprintln!("zstd: note: {key} accepted, and it changes nothing here: {why}");
            }
        }
        for note in &options.notes {
            eprintln!("zstd: note: {note}");
        }
    }

    let refusals = options.refusals();
    if !refusals.is_empty() {
        for (key, effect, why) in refusals {
            let what = match effect {
                Effect::Frame => "would change the compressed bytes",
                Effect::Result => "would change which files are written",
                Effect::None => "changes nothing",
            };
            eprintln!("zstd: {key} refused: {what}: {why}");
        }
        return ExitCode::from(1);
    }

    if let Err(error) = check_level(&options) {
        eprintln!("zstd: {error}");
        return ExitCode::from(1);
    }
    if options.output.is_some() && inputs(&options).len() > 1 {
        eprintln!(
            "zstd: -o names one output file, and {} inputs were given",
            inputs(&options).len()
        );
        return ExitCode::from(1);
    }

    let mut failed = false;
    for input in inputs(&options) {
        if let Err(error) = run_one(&options, &input) {
            if options.quiet < 2 {
                eprintln!("zstd: {}: {error}", input.display());
            }
            failed = true;
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// The input list, with standard input standing in when nothing was named.
fn inputs(options: &Options) -> Vec<PathBuf> {
    if options.files.is_empty() {
        vec![PathBuf::from("-")]
    } else {
        options.files.clone()
    }
}

/// `-22` without `--ultra`, and the levels whose strategies are missing.
///
/// Both are the reference's own rules: `zstd` refuses 20..=22 without `--ultra`, and this crate
/// additionally has no optimal parsers, so 16..=22 are refused with the parser named.
fn check_level(options: &Options) -> Result<(), String> {
    // The level is already corrected by `args::resolve`, which follows the reference: too high a
    // number is reduced with a note rather than refused. What is left to check is whether the
    // resulting level names a parser this build has.
    let numeric = options.level.number();
    // Resolve against a large source: the deepest band, where a level's strategy is the one its
    // number names for any realistic input. The per-file check below repeats this at the real size,
    // because the four bands disagree about which level is `btopt`.
    let parameters =
        CompressionParameters::for_size(CompressionLevel::numeric(numeric), Some(1 << 30));
    if !parameters.strategy.is_implemented() {
        return Err(format!(
            "level {numeric} resolves to {:?}, which this build does not implement: the optimal              parsers (btopt, btultra, btultra2) are missing, and {} is the deepest that runs here",
            parameters.strategy,
            ceiling_text(None)
        ));
    }
    Ok(())
}

/// The deepest level that runs on a source of this size, or `None` if even level 1 does not.
///
/// The four bands of `ZSTD_defaultCParameters` disagree about which level is an optimal parser, so
/// "level 15 is the deepest" is only true above 256 KB: at 100 KB level 15 is `btopt` and the
/// deepest that runs is 12. A refusal that names the wrong ceiling sends the user to a level that
/// also fails.
fn deepest_runnable_level(src_size: Option<u64>) -> Option<i32> {
    (1..=22).rev().find(|level| {
        CompressionParameters::for_size(CompressionLevel::numeric(*level), src_size)
            .strategy
            .is_implemented()
    })
}

/// One input file, or standard input.
fn run_one(options: &Options, input: &Path) -> Result<(), String> {
    let from_stdin = input == Path::new("-");
    let reader: Box<dyn Read> = if from_stdin {
        Box::new(io::stdin())
    } else {
        let file = File::open(input).map_err(|error| format!("cannot open: {error}"))?;
        if file.metadata().map(|meta| meta.is_dir()).unwrap_or(false) {
            return Err("is a directory; -r is parsed but not implemented".to_string());
        }
        Box::new(file)
    };
    let source_size = if from_stdin {
        None
    } else {
        std::fs::metadata(input).ok().map(|meta| meta.len())
    };

    match options.mode {
        Mode::Compress => compress(options, input, reader, source_size),
        Mode::Decompress => decompress(options, input, reader, false),
        Mode::Test => decompress(options, input, reader, true),
        Mode::List => list(options, input, reader),
        Mode::Help | Mode::Version => Ok(()),
    }
}

fn compress(
    options: &Options,
    input: &Path,
    reader: Box<dyn Read>,
    source_size: Option<u64>,
) -> Result<(), String> {
    let numeric = options.level.number();
    // The strategy is per band, so the check that passed for a large source may not hold here.
    let parameters =
        CompressionParameters::for_size(CompressionLevel::numeric(numeric), source_size);
    if !parameters.strategy.is_implemented() {
        return Err(format!(
            "level {numeric} on this source resolves to {:?}, and the optimal parsers are not \
             implemented; {} is the deepest that runs for a source of this size",
            parameters.strategy,
            ceiling_text(source_size)
        ));
    }

    let sink = destination(options, input, true)?;
    if let Some(path) = &sink {
        if same_file(input, path) {
            return Err("the output would be the input; refusing to truncate the source".into());
        }
    }
    let target: Box<dyn Write> = match &sink {
        Some(path) => {
            Box::new(BufWriter::new(File::create(path).map_err(|error| {
                format!("cannot create {}: {error}", path.display())
            })?))
        }
        None => {
            refuse_console(options, true)?;
            Box::new(BufWriter::new(io::stdout()))
        }
    };
    // A pledged size of zero means "an empty file", not "unknown": `for_size(Some(0))` lands in the
    // <=16 KB band, where level 12 is `btopt` - so claiming zero for standard input would both pick
    // the wrong row and panic on a level that works everywhere else. Unknown is the `new` path,
    // which resolves against the large row, exactly as the reference does with
    // `ZSTD_CONTENTSIZE_UNKNOWN`.
    let level = CompressionLevel::numeric(numeric);
    let mut compressor = match source_size {
        Some(size) => FrameCompressor::with_source_size(level, size),
        None => FrameCompressor::new(level),
    };
    compressor.set_source(reader);
    let mut target = target;
    compressor.set_drain(&mut target);
    compressor.compress();
    target
        .flush()
        .map_err(|error| format!("cannot flush: {error}"))?;
    drop(target);

    if let Some(path) = &sink {
        report(options, input, path, source_size)?;
    }
    finish_source(options, input);
    Ok(())
}

/// Decode, to a file or to the sink. `test_only` is `--test`: the output goes nowhere and the
/// checksum is compared, which is the whole point of the mode.
fn decompress(
    options: &Options,
    input: &Path,
    reader: Box<dyn Read>,
    test_only: bool,
) -> Result<(), String> {
    // The destination is resolved once: asking twice would create the file twice, and the second
    // answer could differ from the first.
    let sink = if test_only {
        None
    } else {
        let sink = destination(options, input, false)?;
        if let Some(path) = &sink {
            if same_file(input, path) {
                return Err(
                    "the output would be the input; refusing to truncate the source".into(),
                );
            }
        }
        sink
    };
    let mut target: Box<dyn Write> = match &sink {
        Some(path) => {
            Box::new(BufWriter::new(File::create(path).map_err(|error| {
                format!("cannot create {}: {error}", path.display())
            })?))
        }
        None if test_only => Box::new(io::sink()),
        None => {
            refuse_console(options, false)?;
            Box::new(BufWriter::new(io::stdout()))
        }
    };

    let mut reader = BufReader::new(reader);
    let mut decoder = FrameDecoder::new();
    let mut frames = 0usize;
    let mut written = 0u64;
    loop {
        // A frame per turn: the reference decodes a concatenation of frames, and a decoder that
        // stopped after the first would truncate the output without saying so.
        if reader
            .fill_buf()
            .map_err(|error| format!("cannot read: {error}"))?
            .is_empty()
        {
            break;
        }
        {
            let mut stream = StreamingDecoder::new_with_decoder(&mut reader, &mut decoder)
                .map_err(|error| format!("not a zstd frame: {error}"))?;
            written += io::copy(&mut stream, &mut target)
                .map_err(|error| format!("cannot write: {error}"))?;
        }
        if let (Some(stored), Some(calculated)) = (
            decoder.get_checksum_from_data(),
            decoder.get_calculated_checksum(),
        ) {
            if stored != calculated {
                return Err(format!(
                    "checksum mismatch: the frame stores {stored:#010x} and the data is \
                     {calculated:#010x}"
                ));
            }
        }
        frames += 1;
    }
    target
        .flush()
        .map_err(|error| format!("cannot flush: {error}"))?;
    drop(target);

    if test_only {
        if options.quiet == 0 {
            eprintln!("{} : OK, {frames} frame(s)", input.display());
        }
    } else if let Some(path) = &sink {
        if options.quiet == 0 {
            eprintln!("{} : {}", path.display(), fmt_size(written as f64));
        }
    }
    if !test_only {
        finish_source(options, input);
    }
    Ok(())
}

/// `-l`: what the frame header says, without decoding the blocks.
fn list(options: &Options, input: &Path, reader: Box<dyn Read>) -> Result<(), String> {
    let compressed = std::fs::metadata(input).map(|meta| meta.len()).unwrap_or(0);
    let mut reader = BufReader::new(reader);
    let mut decoder = FrameDecoder::new();
    decoder
        .init(&mut reader)
        .map_err(|error| format!("not a zstd frame: {error}"))?;
    let content = decoder.content_size();
    // The checksum's four bytes sit after the last block, so reading the *value* would mean
    // decoding the frame. `-l` is a header read, and the header says whether a checksum is there:
    // that flag is what a reader of `zstd -l` is looking at, and reporting "None" from a value that
    // is simply not read yet would be wrong.
    let checksum = if decoder.content_checksum_flag() {
        "XXH64"
    } else {
        "None"
    };
    if options.quiet == 0 {
        println!("Frames  Compressed  Uncompressed  Check  Filename");
    }
    // A frame with no content size in its header - which is every frame this build writes - says
    // so rather than printing a zero that reads like an empty file.
    let uncompressed = if content == 0 {
        "unknown".to_string()
    } else {
        content.to_string()
    };
    println!(
        "{:>6}  {:>10}  {:>12}  {:>5}  {}",
        1,
        compressed,
        uncompressed,
        checksum,
        input.display()
    );
    Ok(())
}

/// Where the output goes, or `None` for standard output.
fn destination(
    options: &Options,
    input: &Path,
    compressing: bool,
) -> Result<Option<PathBuf>, String> {
    if options.to_stdout {
        return Ok(None);
    }
    if let Some(path) = &options.output {
        return overwrite_check(options, path).map(Some);
    }
    // Standard input with no `-o` goes to standard output, as in the reference.
    if input == Path::new("-") {
        return Ok(None);
    }
    let path = if compressing {
        append_suffix(input, ".zst")
    } else {
        match strip_suffix(input) {
            Some(path) => path,
            None => {
                return Err(format!(
                    "{}: not a .zst or .zstd file, so there is no name to decompress it to; use -o",
                    input.display()
                ))
            }
        }
    };
    overwrite_check(options, &path).map(Some)
}

fn overwrite_check(options: &Options, path: &Path) -> Result<PathBuf, String> {
    if path.exists() && !options.force {
        return Err(format!("{} exists; use -f to overwrite", path.display()));
    }
    Ok(path.to_path_buf())
}

/// The input must never be the output, with or without `-f`.
///
/// `-fo tmp tmp` truncates the source before a byte is read, and the frame written is then the
/// compression of nothing. The reference refuses it (`playTests.sh`: "zstd compression overwrote
/// the input file"), and `-f` does not make it acceptable - it is not an overwrite question, it is
/// the input disappearing.
fn same_file(input: &Path, output: &Path) -> bool {
    if input == Path::new("-") {
        return false;
    }
    if input == output {
        return true;
    }
    match (std::fs::canonicalize(input), std::fs::canonicalize(output)) {
        (Ok(input), Ok(output)) => input == output,
        // The output usually does not exist yet; comparing the parent's canonical form plus the
        // file name catches `./tmp` against `tmp`.
        _ => match (input.parent(), output.parent(), output.file_name()) {
            (Some(left), Some(right), Some(name)) => {
                match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
                    (Ok(left), Ok(right)) => {
                        left.join(input.file_name().unwrap_or_default()) == right.join(name)
                    }
                    _ => false,
                }
            }
            _ => false,
        },
    }
}

/// The reference refuses to write compressed data to a console: it would garble the terminal.
fn refuse_console(options: &Options, compressing: bool) -> Result<(), String> {
    if compressing && io::stdout().is_terminal() && !options.force {
        return Err(
            "refusing to write compressed data to the terminal; use -c with -f, or -o".into(),
        );
    }
    Ok(())
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn strip_suffix(path: &Path) -> Option<PathBuf> {
    let text = path.as_os_str().to_str()?;
    SUFFIXES
        .iter()
        .find_map(|suffix| text.strip_suffix(suffix).map(PathBuf::from))
}

/// The reference's closing line: `name : ratio% ( in => out bytes, target )`.
fn report(
    options: &Options,
    input: &Path,
    output: &Path,
    source_size: Option<u64>,
) -> Result<(), String> {
    if options.quiet > 0 {
        return Ok(());
    }
    let compressed = std::fs::metadata(output)
        .map(|meta| meta.len())
        .map_err(|error| format!("cannot stat {}: {error}", output.display()))?;
    // The reference's shape, with the two counts in units: `name : ratio%   ( in => out, target )`.
    match source_size {
        Some(source) if source > 0 => eprintln!(
            "{} : {:5.2}%   ( {} => {}, {} )",
            input.display(),
            100.0 * compressed as f64 / source as f64,
            fmt_size(source as f64),
            fmt_size(compressed as f64),
            output.display()
        ),
        _ => eprintln!(
            "{} => {}, {}",
            input.display(),
            fmt_size(compressed as f64),
            output.display()
        ),
    }
    Ok(())
}

fn finish_source(options: &Options, input: &Path) {
    if options.remove_source && input != Path::new("-") {
        if let Err(error) = std::fs::remove_file(input) {
            eprintln!("zstd: --rm: cannot remove {}: {error}", input.display());
        }
    }
}

/// "level 12" or "no level at all", for a refusal message.
fn ceiling_text(src_size: Option<u64>) -> String {
    match deepest_runnable_level(src_size) {
        Some(level) => format!("level {level}"),
        None => "no level at all".to_string(),
    }
}

fn help() -> String {
    let mut text = String::from(
        "zstd: the arguments of zstd 1.4.8, over this crate's encoder and decoder\n\
         \n\
         usage: zstd [args] [FILE(s)] [-o file]\n\
         \n\
         FILE     a filename; with no FILE, or when FILE is -, read standard input\n\
         \n\
          -#      compression level, 1..=15 here (20..=22 need --ultra and are refused)\n\
          -d      decompression\n\
          -o file result into `file` (one output file)\n\
          -f      overwrite without asking\n\
         --rm     remove the source after a successful run\n\
          -k      preserve the source (default)\n\
          -c      write to standard output\n\
          -l      print information about compressed files\n\
         --test   decompress and verify, write nothing\n\
         --fast[=#]  the very fast levels (negative levels in the reference's numbering)\n\
         --ultra  allow levels above 19\n\
          -v/-q   more/less output\n\
          -h      this help\n\
          -V      version\n\
         \n\
         Every other key the reference documents is either accepted with a note saying it changes\n\
         nothing here, or refused with the effect it would have had. Nothing is silently ignored.\n",
    );
    text.push_str("\nkeys refused, and why:\n");
    for entry in args::SUPPORT {
        if entry.effect != Effect::None {
            let what = match entry.effect {
                Effect::Frame => "changes the compressed bytes",
                Effect::Result => "changes which files are written",
                Effect::None => unreachable!(),
            };
            text.push_str(&format!("  {:<28} {what}\n", entry.key));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compressed_name_gains_the_suffix_and_loses_it_again() {
        assert_eq!(
            PathBuf::from("a.txt.zst"),
            append_suffix(Path::new("a.txt"), ".zst")
        );
        assert_eq!(
            Some(PathBuf::from("a.txt")),
            strip_suffix(Path::new("a.txt.zst"))
        );
        assert_eq!(Some(PathBuf::from("a")), strip_suffix(Path::new("a.zstd")));
        assert_eq!(None, strip_suffix(Path::new("a.txt")));
    }

    /// `--ultra` changes which level the number means, and the top of the axis names a parser this
    /// build lacks: the refusal has to say so, and name the deepest level that works.
    #[test]
    fn the_top_of_the_axis_names_a_missing_parser() {
        let options = Options {
            level: args::Level::Numeric(22),
            ..Options::default()
        };
        let error = check_level(&options).unwrap_err();
        assert!(error.contains("btultra2"), "{}", error);
        assert!(error.contains("level 15"), "{}", error);
    }

    /// Level 15 is `btlazy2` in the large band and runs; 16 is `btopt` and does not.
    #[test]
    fn the_deepest_runnable_level_is_fifteen() {
        let runnable = Options {
            level: args::Level::Numeric(15),
            ..Options::default()
        };
        assert!(check_level(&runnable).is_ok());
        let not = Options {
            level: args::Level::Numeric(16),
            ultra: true,
            ..Options::default()
        };
        assert!(check_level(&not).is_err());
    }

    /// A negative level runs: row 0 with the fast loop's step widened, no missing parser.
    #[test]
    fn the_fast_levels_run() {
        for acceleration in [1, 10, 999] {
            let options = Options {
                level: args::Level::Fast(acceleration),
                ..Options::default()
            };
            assert!(check_level(&options).is_ok(), "--fast={}", acceleration);
        }
    }

    /// Which level is deepest depends on the source size, and a refusal that names the ceiling for
    /// a large source sends the user to a level that also fails on a small one.
    #[test]
    fn the_named_ceiling_follows_the_source_size() {
        assert_eq!(Some(15), deepest_runnable_level(Some(8_600_000)));
        assert_eq!(Some(12), deepest_runnable_level(Some(100_000)));
        // No declared size resolves against the largest band, where 15 is `btlazy2` and runs.
        assert_eq!(Some(15), deepest_runnable_level(None));
    }
}
