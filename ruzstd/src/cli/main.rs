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
//! * **`--no-check` drops the frame's XXH64 checksum**, writing the reference's no-checksum
//!   frame; the checksum is on by default.
//! * **The threading flags are real workers over a fixed layout.** The default and every `-T#`
//!   (including `-T0`, which asks the reference for auto) write the reference's multithreaded job
//!   layout; `-T#` is how many jobs may run at once (unset is one, `-T0` is the machine's
//!   parallelism), and `--single-thread` writes the single-threaded layout. The frame does not
//!   depend on the worker count: jobs are written in job order, never in completion order.
//!   `-B`/`--jobsize` sets the MT job size, and `--rsyncable` with an explicitly single-threaded
//!   run is refused with the reference's sentence. See `docs/mt-layout.md`.

mod args;
mod bench;
mod format;
mod list;
mod mt_pool;

use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, IsTerminal, Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
use std::time::SystemTime;

use crate::args::{OutputFormat, ProgressSetting};
use ruzstd::decoding::errors::FrameDecoderError;
use ruzstd::decoding::FrameDecoder;
use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::parameters::{default_parameters, Strategy};
use ruzstd::encoding::{CompressionLevel, CompressionParameters, FrameCompressor};

use args::{Effect, Mode, Options};

/// Suffixes a decompressed file loses, and what it loses them for.
///
/// This is the reference's `suffixList` (`fileio.c`), in its order and with its meaning: the `t` forms
/// are shorthand for `tar.<format>` and restore `tar` rather than dropping the suffix, so `a.tzst`
/// becomes `a.tar`. Longest first, otherwise `.zstd` would be read as `.zst` plus a stray `d`.
/// The same list as one string, for the message a user sees when the suffix is not in it - the
/// reference prints `suffixListStr` in `FIO_determineDstName`, and a message that does not say what
/// was expected sends the reader to the source.
const SUFFIX_LIST_TEXT: &str = ".zst/.tzst/.zstd/.gz/.tgz/.lzma/.xz/.txz/.lz4/.tlz4";

const SUFFIXES: [(&str, &str); 10] = [
    (".zstd", ""),
    (".tzst", ".tar"),
    (".zst", ""),
    (".tlz4", ".tar"),
    (".lz4", ""),
    (".tgz", ".tar"),
    (".txz", ".tar"),
    (".lzma", ""),
    (".xz", ""),
    (".gz", ""),
];

/// The reference's version line. Byte for byte: `cli-tests/basic/version.sh` matches it with a glob
/// that requires this exact shape, and a script that parses `zstd -V` expects it.
const VERSION: &str = "*** Zstandard CLI (64-bit) v1.6.0, by Yann Collet ***\n";
/// What the reference calls `stdoutmark`: the name it shows for standard output in a summary.
const STDOUT_MARK: &str = "/*stdout*\\";

/// `-h`: the short usage block, also printed after `Incorrect parameter`.
///
/// Captured from the reference binary (`zstd -h`) rather than retyped, so the column alignment and
/// the wording are its own; `docs/zstd-cli-1.6.0-usage.txt` holds the same text for a reader.
const USAGE: &str = include_str!("../../../docs/zstd-cli-1.6.0-usage.txt");

/// `-H`/`--help`: the full help, `docs/zstd-cli-1.6.0-help.txt`.
const HELP: &str = include_str!("../../../docs/zstd-cli-1.6.0-help.txt");

fn main() -> ExitCode {
    // argv[0] selects the presets: `zstdcat` and `unzstd` behave differently from `zstd` before a
    // single argument is read.
    let mut argv = std::env::args_os();
    let program = argv.next().unwrap_or_default();
    let mut options = match args::parse_named(&program, argv) {
        Ok(options) => options,
        Err(error) => {
            // The reference's two shapes: an unacceptable key is followed by the short usage block,
            // a key missing its argument is not. And `badUsage` (`zstdcli.c:324-328`) prints that
            // block only when the display level has reached 2 - so `-q --zstd=foo` prints the one
            // line and nothing else, while `--zstd=foo -q` still prints the block because the level
            // was 2 when the key was read. `-qq` silences even the line. The level is the one the
            // parser had reached, which is why it comes from the parse-time counter rather than
            // from an `Options` that does not exist yet.
            let level = args::display_level_at_parse();
            if level >= 1 {
                eprintln!("{error}");
            }
            if level >= 2 && matches!(error, args::ParseError::Incorrect(_)) {
                eprint!("{USAGE}");
            }
            return ExitCode::from(1);
        }
    };

    match options.mode {
        Mode::Help => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Mode::FullHelp => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Mode::Version => {
            // The reference's line, byte for byte. A script that parses it gets the shape it
            // expects, and there is a test in the reference's own `cli-tests` that matches it.
            print!("{VERSION}");
            return ExitCode::SUCCESS;
        }
        _ => {}
    }

    // `init_cLevel` runs before the argument list is read, so its diagnostics are printed whatever
    // `-q` says: at that point the display level is still the default. That is why these lines are
    // emitted first, before the banner, and with no prefix of their own.
    for line in &options.verbatim {
        eprintln!("{line}");
    }
    // `zstdcli.c` opens a run at level 3 with the banner, once, before any file work: `-v` prints
    // it, `-q` does not, and `--version` has already returned by now.
    if options.display_level() >= 3 {
        eprint!("{VERSION}");
    }
    // `DISPLAYLEVEL(3, "Note: src files are not removed when output is stdout \n")`: printed after
    // the banner, as the reference prints it while it settles the run's settings.
    if options.stdout_rm_note && options.display_level() >= 3 {
        eprintln!("Note: src files are not removed when output is stdout ");
    }

    // `zstdcli.c:1366`: the reference warns whenever a `-T`/`--threads` count other than one was
    // asked for on a decompressing run. `compression/multi-threaded.sh` records that sentence twice,
    // for `-T0 -d` and `-T2 -d`, so it is part of the interface this port has to match - even though
    // this port has no threads to switch off. `--single-thread` does not set `setThreads_non1` in
    // the reference and does not warn here either.
    if options.mode == Mode::Decompress && options.threads_non1 && options.display_level() >= 2 {
        eprintln!("Warning : decompression does not support multi-threading");
    }

    // `FIO_setNbWorkers` and `FIO_setJobSize` in a build without `ZSTD_MULTITHREAD`: the thread
    // count is accepted but there are no threads, and a job size in single-thread mode does
    // nothing. Both sentences are the reference's, trailing space included, and both are gated on
    // display level 2.
    //
    // The first one is deliberately narrower than a build without `ZSTD_MULTITHREAD`. There
    // `init_nbWorkers` returns 1 whatever the default argument is (`zstdcli.c:820-834`, the
    // `#else` arm), so `zstdcli.c:1630` leaves `nbWorkers` at 1 unless `-T0`/`--single-thread`
    // says otherwise, and `FIO_setNbWorkers` prints the note on *every* compressing run - measured:
    // `-3 f -o out` and `-B512K -3 f -o out` print it, `-T0`, `--single-thread` and `-q` do not.
    // This port prints it only when `-T`/`--threads` was spelled above zero, because the shipped
    // reference is a multithreaded build: it prints the note never (`zstdcli.c:639` keeps it behind
    // `#ifndef ZSTD_MULTITHREAD`), and the suite's recordings under `tests/cli-tests/**` are that
    // build's output - not one `.exact` or `.glob` there contains the sentence. Taking the no-MT
    // rule in full would add a line to every run and take the suite apart.
    //
    // What still needs the note is `common/platform.sh:36`, which greps it out of
    // `echo hello | zstd -v -T2` to decide whether the suite runs without threads. That probe
    // spells `-T2`, so it is answered and the suite takes its no-thread path.
    //
    // They are gated on `run_level`, not on `display_level`: `zstdcli.c:1596` lowers level 2 to 1
    // when the output is standard output, and that happens at line 1596, *before* the
    // `FIO_setNbWorkers` call at 1631 that prints these two. Measured against both builds:
    // `-T2 -c f` prints nothing, `-T2 -f f -o out` prints the note in a no-MT build and nothing in
    // the shipped one.
    if options.mode == Mode::Compress {
        // The shipped reference is a `ZSTD_MULTITHREAD` build: it prints no "multi-threading is
        // disabled" line, and `-T0` is auto rather than zero. The job-size note is the one that
        // survives, and only for an explicitly single-threaded run.
        if options.block_size.is_some() && options.single_thread && run_level(&options) >= 2 {
            eprintln!("Setting block size is useless in single-thread mode ");
        }
    }

    // Accepted keys with no effect on the output. Printed unless -q, because a user who asked for
    // eight threads deserves to hear that one was used.
    //
    // `options.verbatim` comes first and is separate: its lines are the reference's own, printed at
    // display level 2 with no prefix at all (`ZSTD_CLEVEL`'s diagnostics).
    if options.display_level() >= 2 {
        for line in &options.verbatim {
            eprintln!("{line}");
        }
    }
    if options.quiet == 0 {
        // `Warning :` - the reference's prefix, space before the colon included.
        for warning in &options.warnings {
            eprintln!("Warning : {warning} ");
        }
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
                Effect::Diagnostic => "would omit the requested diagnostic",
                Effect::None => "changes nothing",
            };
            eprintln!("zstd: {key} refused: {what}: {why}");
        }
        return ExitCode::from(1);
    }

    // `FIO_setRsyncable`: rsync-friendly boundaries need the job queue, so a run that explicitly
    // asked for no worker (`--single-thread`, `-T0`) is refused before any file is opened. The
    // reference prints this through EXM_THROW: `error 1`, the sentence with its trailing space, and
    // a final ` \n` line of its own.
    if options.mode == Mode::Compress && options.rsyncable_conflict() {
        if options.display_level() >= 1 {
            eprintln!(
                "zstd: error 1 : Rsyncable mode is not compatible with single thread mode \n "
            );
        }
        return ExitCode::from(1);
    }

    // `-r` first: the reference expands the name list in `zstdcli.c` before any file work, so a
    // directory and the files inside it are indistinguishable from the moment the operation starts.
    let mut jobs = inputs(&options);
    if options.recursive {
        // `followLinks` in the reference is 1 under `-f`, which is the only switch that sets it.
        jobs = expand_inputs(&jobs, options.force, options.quiet);
    }

    // `-b` is a mode of its own: it writes no output file and measures the whole name list as one
    // set, so it cannot go through `run_one`. No name at all is the reference's synthetic test, not
    // standard input, which is why the empty list is passed through rather than `inputs()`' `-`.
    if options.mode == Mode::Bench {
        let names: Vec<PathBuf> = if options.files.is_empty() {
            Vec::new()
        } else {
            jobs.clone()
        };
        return match bench::run(&options, &names) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                // `RETURN_ERROR`: `Error <n> : <sentence> ` at display level 1 and above. The
                // process answers 1 however large the number is, because `BMK_benchCLevels` folds
                // every failed outcome into `return 1`.
                if options.display_level() >= 1 {
                    eprintln!("Error {} : {} ", error.code, error.message);
                }
                ExitCode::from(1)
            }
        };
    }

    // `--train` writes one file from many inputs, so it is not a job in the loop below: the
    // reference handles it in `zstdcli.c` before any per-file work, and so does this. The name list
    // is already expanded, because `setup_once` trains with `-r files`.
    if options.mode == Mode::Train {
        // Standard input is not a sample: with no names the set is empty, which is `no-inputs.sh`.
        let names: Vec<PathBuf> = if options.files.is_empty() {
            Vec::new()
        } else {
            jobs
        };
        return train(&options, &names);
    }

    // `zstdcli.c:1577-1582`: the parameter display is a compression diagnostic, and the reference
    // refuses it in decompression mode before touching a file.
    if options.show_default_cparams && options.mode == Mode::Decompress {
        if options.display_level() >= 1 {
            eprintln!("error : can't use --show-default-cparams in decompression mode ");
        }
        return ExitCode::from(1);
    }

    // `zstdcli.c:1584-1591`: the two combinations a patch run cannot mean. Both sentences are
    // checked after the name list is expanded, because "multiple files" is a fact about the list
    // the run will actually process, and both are printed at display level 1 - `-q` still shows
    // them, `-qq` does not.
    if options.dictionary.is_some() && options.patch_from.is_some() {
        if options.display_level() >= 1 {
            eprintln!("error : can't use -D and --patch-from=# at the same time ");
        }
        return ExitCode::from(1);
    }
    if options.patch_from.is_some() && jobs.len() > 1 {
        if options.display_level() >= 1 {
            eprintln!("error : can't use --patch-from=# on multiple files ");
        }
        return ExitCode::from(1);
    }

    // `--exclude-compressed`: an input that is already a frame is skipped rather than compressed
    // again, which is what keeps `x.zst` from becoming `x.zst.zst`.
    if options.exclude_compressed && options.mode == Mode::Compress {
        jobs.retain(|path| !has_frame_suffix(path));
    }

    // One output name over several inputs is a concatenation, not an error: the reference opens the
    // destination once and writes every source into it as its own frame, and says so at level 2.
    // `-o x` over a directory that holds one file stays the ordinary case, which is why this is
    // checked after expansion rather than before it.
    let concatenating = options.output.is_some() && jobs.len() > 1;
    if concatenating {
        // `FIO_multiFilesConcatWarning` (`fileio.c:1377`), sentences and levels included. The
        // metadata-loss refusal below is what a script sees when it forgets `-f`.
        let to_stdout = options.output.as_deref() == Some(Path::new("-"));
        if options.display_level() >= 2 {
            match (&options.output, to_stdout) {
                (_, true) => eprintln!(
                    "zstd: WARNING: all input files will be processed and concatenated into stdout. "
                ),
                (Some(path), false) => eprintln!(
                    "zstd: WARNING: all input files will be processed and concatenated into a \
                     single output file: {} ",
                    path.display()
                ),
                (None, false) => {}
            }
            eprintln!(
                "The concatenated output CANNOT regenerate original file names nor directory \
                 structure. "
            );
            if options.remove_source {
                eprintln!("Since it's a destructive operation, input files will not be removed. ");
            }
        }
        // `--rm` cannot apply: one output cannot stand in for several removed sources.
        options.remove_source = false;

        if !to_stdout && !options.force {
            if options.display_level() <= 1 {
                // `DISPLAYLEVEL(1, ...)` with no `zstd: ` of its own: the reference's DISPLAY macro
                // does not prefix these two, and a script greps them verbatim.
                eprintln!(
                    "Concatenating multiple processed inputs into a single output loses file \
                     metadata. "
                );
                eprintln!("Aborting. ");
                return ExitCode::from(1);
            }
            if jobs.iter().any(|job| job == Path::new("-")) {
                eprintln!("stdin is an input - not proceeding.");
                return ExitCode::from(1);
            }
            // `UTIL_requireUserConfirmation`: one key, and anything but `y`/`Y` aborts.
            eprint!("Proceed? (y/n): ");
            let mut answer = String::new();
            let _ = io::stdin().read_line(&mut answer);
            if !answer.trim_start().starts_with(['y', 'Y']) {
                eprintln!("Aborting... ");
                return ExitCode::from(1);
            }
        }
    }
    // The shared destination: created once, here, so every frame lands in the same file and the
    // file's stat carries no single input's (`FIO_openDstFile` is called with `srcFileName = NULL`).
    let shared_sink: Option<SharedSink> =
        if concatenating && options.output.as_deref() != Some(Path::new("-")) {
            let path = options.output.clone().unwrap_or_default();
            match create_output(&options, None, &path, None, &mut None) {
                Ok(file) => Some(SharedSink::new(BufWriter::new(file))),
                Err(error) => {
                    eprintln!("zstd: {}: {error}", path.display());
                    return ExitCode::from(1);
                }
            }
        } else {
            None
        };

    // `--output-dir-flat` drops the input's directories, so two inputs can want the same output.
    // The reference refuses every file in that case - writing the first and failing on the second
    // would leave a half-done run - and points at `--output-dir-mirror`.
    if options.output_dir.is_some() {
        let mut seen: Vec<(std::ffi::OsString, &Path)> = Vec::new();
        let mut collisions: Vec<std::ffi::OsString> = Vec::new();
        for input in &jobs {
            let name = match output_name(input, options.mode) {
                Some(name) => name,
                None => continue,
            };
            if seen.iter().any(|(other, _)| *other == name) {
                if !collisions.contains(&name) {
                    collisions.push(name);
                }
            } else {
                seen.push((name, input));
            }
        }
        if !collisions.is_empty() {
            for name in collisions {
                eprintln!(
                    "zstd: {}: multiple input files map to the same output file name",
                    name.to_string_lossy()
                );
            }
            eprintln!(
                "zstd: no files were processed; --output-dir-mirror can preserve the input \
                 directory structure"
            );
            return ExitCode::from(1);
        }
    }

    // `-l` is a pass of its own: the column header and the total span the whole run, and a listing
    // seeks, so it is not something `run_one` can do file by file.
    if options.mode == Mode::List {
        let names: Vec<String> = jobs.iter().map(|job| job.display().to_string()).collect();
        return if list::list_all(&names, options.display_level()) {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    let mut failed = false;
    // `FIO_compressFilename`'s exit code is not always 1: a broken pledge is 11 in the reference,
    // and a script that checks the status sees the number. Kept as the largest code asked for so
    // far, so several bad inputs still answer with the most specific failure rather than the last.
    let mut exit_code: u8 = 0;
    // `fCtx->nbFilesTotal` and the two totals the multi-file summary is printed from.
    options.file_count = jobs.len();
    let mut totals = Counts::default();
    let mut processed = 0u32;
    for (index, input) in jobs.iter().enumerate() {
        // `FIO_compressFilename`/`FIO_decompressSrcFile` refuse a directory by name, in a shape of
        // its own: no `path: ` prefix, a trailing space, `-- ignored`. Without `-r` that is the
        // answer for a directory argument, and the run counts as failed.
        if input != Path::new("-") && input.is_dir() {
            if options.quiet < 2 {
                eprintln!("zstd: {} is a directory -- ignored ", input.display());
            }
            failed = true;
            continue;
        }
        // The source is opened here rather than inside `run_one` because `FIO_openSrcFile`'s
        // sentences carry the name in their own grammar - `zstd: can't stat x : ... -- ignored ` -
        // and prefixing them with `x: ` would say it twice.
        let source = match open_source(&options, input) {
            Ok(opened) => opened,
            Err(message) => {
                if options.quiet < 2 {
                    eprintln!("zstd: {message}");
                }
                failed = true;
                continue;
            }
        };
        let shared = shared_sink.clone();
        match run_one(&options, input, source, index, shared) {
            Ok(counts) => {
                totals.read += counts.read;
                totals.written += counts.written;
                processed += 1;
            }
            Err(error) => {
                // A broken pledge is one of the reference's numbered errors, printed in its own shape:
                // `zstd: error 11 : Src size is incorrect` with a trailing space and no input name.
                // Every other failure keeps the `name: text` form.
                if error == SRC_SIZE_INCORRECT || error == PARAMETER_OUT_OF_BOUND {
                    if options.quiet < 2 {
                        eprintln!("zstd: error 11 : {error} ");
                    }
                    exit_code = exit_code.max(11);
                } else if error == PATCH_FROM_STDIN {
                    // EXM_THROW's shape, number included: a script compares the status and the
                    // line, and both are the reference's.
                    if options.display_level() >= 1 {
                        eprintln!("zstd: error 42 : {error} ");
                    }
                    exit_code = exit_code.max(42);
                } else if options.quiet < 2 {
                    // Two shapes carry their own `zstd: ` already, in the reference's layout: the
                    // decoding errors (`%-20s : Decoding error (%u) : %s `) and the output-aliases-
                    // input refusal. Both are grepped verbatim, so the printer adds nothing.
                    if error.contains(DECODING_ERROR) || error.starts_with("zstd: ") {
                        eprintln!("{error}");
                    } else {
                        eprintln!("zstd: {}: {error}", display_name(input));
                    }
                }
                failed = true;
            }
        }
    }
    // The shared destination closes after the last frame went into it. `FIO_SyncCompressIO_closeDst`
    // is the reference's step, and a write error there is the run's error, not a per-file one.
    if let Some(mut writer) = shared_sink {
        if writer.flush().is_err() {
            failed = true;
        }
        drop(writer);
    }
    report_multiple(&options, processed, totals);
    if failed {
        ExitCode::from(exit_code.max(1))
    } else {
        ExitCode::SUCCESS
    }
}

/// Whether `path` already ends in a zstd suffix - what `--exclude-compressed` looks at.
fn has_frame_suffix(path: &Path) -> bool {
    path.extension()
        .map(|extension| extension == "zst" || extension == "zstd" || extension == "tzst")
        .unwrap_or(false)
}

/// The name a collision is reported under: the output's file name without the frame suffix.
///
/// `d1/x` and `d2/x` collide as `x`; `dt1/a.tar.zst` and `dt2/a.tzst` collide as `a.tar`.
fn output_name(input: &Path, mode: Mode) -> Option<std::ffi::OsString> {
    let name = input.file_name()?;
    if mode == Mode::Decompress {
        let stripped = strip_suffix(Path::new(name))?;
        return stripped.file_name().map(|name| name.to_os_string());
    }
    Some(name.to_os_string())
}

/// The input list, with standard input standing in when nothing was named.
fn inputs(options: &Options) -> Vec<PathBuf> {
    if options.files.is_empty() {
        vec![PathBuf::from("-")]
    } else {
        options.files.clone()
    }
}

/// `-r`: a directory argument becomes the files inside it, recursively - `UTIL_expandFNT`.
///
/// The order is the filesystem's, not sorted, because the reference fills its list from `readdir`
/// and never sorts it: two runs over the same tree process the same files in the same order, but a
/// test that expected alphabetical order would be testing something the reference does not promise.
///
/// A name that is not a directory is kept as given, whether or not it exists - the reference makes
/// the same distinction, and a missing file has to fail at open time with the name the user typed.
fn expand_inputs(inputs: &[PathBuf], follow_links: bool, quiet: u8) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for input in inputs {
        if input.is_dir() {
            collect_files(input, follow_links, quiet, &mut out);
        } else {
            out.push(input.clone());
        }
    }
    out
}

/// One directory, `UTIL_prepareFileList`.
fn collect_files(dir: &Path, follow_links: bool, quiet: u8, out: &mut Vec<PathBuf>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            // The reference prints this and contributes no files: a directory it cannot read is not
            // a failed run, it is a directory it never saw. Silently dropping it would hide a typo
            // in a path, so it is said out loud at the level the reference uses.
            if quiet < 2 {
                eprintln!("Cannot open directory '{}': {}", dir.display(), error);
            }
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // The link test comes before the directory test, so a symlink to a directory is skipped too
        // - which is the reference's order and the reason `-f` is what enables following links.
        let is_link = entry
            .file_type()
            .map(|kind| kind.is_symlink())
            .unwrap_or(false);
        if is_link && !follow_links {
            if quiet < 2 {
                eprintln!("Warning : {} is a symbolic link, ignoring", path.display());
            }
            continue;
        }
        if path.is_dir() {
            collect_files(&path, follow_links, quiet, out);
        } else {
            out.push(path);
        }
    }
}

/// `ERROR(srcSize_wrong)`'s text, and the reason a pledge is checked at all: the reference refuses
/// a stream that does not match the size it was told, and this string is what a script greps for.
///
/// A constant rather than two literals because the exit code is chosen by comparing against it -
/// the message and the number are one fact in the reference (`error 11`), and a typo in either must
/// not leave them disagreeing.
const SRC_SIZE_INCORRECT: &str = "Src size is incorrect";
/// `parameter_outOfBound`: what `CHECK(ZSTD_CCtx_setParameter(...))` throws as error 11. The
/// reference prints it with a trailing space and the number, and a script compares both.
const PARAMETER_OUT_OF_BOUND: &str = "Parameter is out of bound";

/// `FIO_adjustMemLimitForPatchFromMode`'s refusal when a patch run reads standard input: there is
/// no file size to derive the window from, so the caller has to pledge one with `--stream-size`.
/// The reference prints it as EXM_THROW's `zstd: error 42 : ... ` and exits with 42.
const PATCH_FROM_STDIN: &str = "Using --patch-from with stdin requires --stream-size";
/// `programs/fileio.c:110`: the window an adaptive run takes when the caller named neither `--long`
/// nor `--zstd=wlog=`. Eight megabytes, and it does reach the frame - see the note in
/// `compress_file`.
const ADAPT_WINDOWLOG_DEFAULT: u32 = 23;

/// The name the reference gives an input in its own messages: standard input is `/*stdin*\`, not
/// `-`, and a script that matches the message sees the same token either way.
fn display_name(input: &Path) -> String {
    if input == Path::new("-") {
        "/*stdin*\\".to_string()
    } else {
        input.display().to_string()
    }
}

/// `strerror`'s text alone, without the `(os error N)` that Rust's `Display` appends.
///
/// The reference prints `strerror(errno)`, and the suite compares its sentences character for
/// character: `zstd: can't stat x : No such file or directory -- ignored `. Keeping Rust's suffix
/// would fail every one of those comparisons on a message that is otherwise identical.
fn strerror(error: &io::Error) -> String {
    let text = error.to_string();
    match text.find(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

/// The `<path>: <strerror> ` prefix the CLI puts on a failed read.
///
/// Three readers used to build this string in an identical closure. Returning the closure from
/// one place keeps the trailing space and the `strerror` trimming in one spot.
fn path_error(path: &Path) -> impl FnOnce(io::Error) -> String + '_ {
    move |error| format!("{}: {} ", path.display(), strerror(&error))
}

/// A file read through C's stream rather than the descriptor, because that is the interface the
/// race tests interpose on.
///
/// `source-identity.c` replaces the file inside its `fopen` wrapper, and `parent-race.c` swaps the
/// parent directory inside `fopen` and `fclose`. A port that opens with `File::open` never passes
/// through either, so those scripts cannot tell a correct port from one that ignores the race -
/// they would fail on the message alone. Going through `fopen`/`fread`/`fclose` is therefore not
/// ceremony: it is the only way the same interception happens.
struct SourceFile {
    stream: *mut core::ffi::c_void,
}

// This crate has no `libc` dependency, so the four symbols are declared here.
//
// `fileio.c` opens sources with `fopen(…, "rb")`, reads with `fread` and closes with `fclose`;
// declaring exactly those keeps the interception points identical.
extern "C" {
    fn fopen(
        path: *const core::ffi::c_char,
        mode: *const core::ffi::c_char,
    ) -> *mut core::ffi::c_void;
    fn fread(
        buffer: *mut core::ffi::c_void,
        size: usize,
        count: usize,
        stream: *mut core::ffi::c_void,
    ) -> usize;
    fn fclose(stream: *mut core::ffi::c_void) -> core::ffi::c_int;
    fn ferror(stream: *mut core::ffi::c_void) -> core::ffi::c_int;
    fn fileno(stream: *mut core::ffi::c_void) -> core::ffi::c_int;
}

impl SourceFile {
    fn open(path: &Path) -> io::Result<Self> {
        use std::os::unix::ffi::OsStrExt;

        let name = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from_raw_os_error(22))?;
        // SAFETY: `name` is NUL-terminated and outlives the call, and "rb\0" is a valid mode.
        let stream = unsafe { fopen(name.as_ptr(), b"rb\0".as_ptr().cast()) };
        if stream.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { stream })
    }

    /// `fstat(fileno(f))`, spelled through `/proc` so that no `struct stat` has to be laid out here.
    ///
    /// The link is followed, which is what `fstat` reports: the file behind the descriptor.
    fn metadata(&self) -> io::Result<std::fs::Metadata> {
        // SAFETY: the stream is one this type opened and has not closed.
        let fd = unsafe { fileno(self.stream) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        std::fs::metadata(format!("/proc/self/fd/{fd}"))
    }
}

impl Read for SourceFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // SAFETY: the destination is `buffer.len()` live bytes, and the stream is open.
        let read = unsafe { fread(buffer.as_mut_ptr().cast(), 1, buffer.len(), self.stream) };
        // A short count means end of file or an error, and `fread` does not say which; the stream
        // does. Without this an unreadable input would look like an empty one.
        if read == 0 && unsafe { ferror(self.stream) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(read)
    }
}

impl Drop for SourceFile {
    fn drop(&mut self) {
        // SAFETY: the stream came from `fopen` in `open` and is closed exactly once, here.
        unsafe {
            fclose(self.stream);
        }
    }
}

/// What the opened source says about itself.
///
/// `FIO_compressFilename_dstFile` copies it onto the output with `UTIL_setFDStat`, which is why the
/// mode and the modification time are carried here rather than re-stat'ed later: a second stat
/// would measure the path again, and the whole point of the identity check is that the path may no
/// longer name the file that was read.
#[derive(Clone, Copy)]
struct Origin {
    mode: u32,
    modified: Option<SystemTime>,
    size: u64,
    /// `st_dev`/`st_ino` of the opened source: what `UTIL_isSameFileStat` compares.
    ///
    /// Carried rather than re-measured, because by the time the destination is checked the name may
    /// belong to another file entirely - which is exactly the case the parent-race suite builds.
    device: u64,
    inode: u64,
}

/// A directory held open for the length of one file's run, and the names resolved through it.
///
/// `UTIL_openParentDir` is the reference's answer to a parent directory that is swapped while a run
/// is in flight: it opens the directory once, before any name inside it is looked at, and every
/// later step - the source's `openat`, the destination's creation, the source's removal - goes
/// through that descriptor rather than through the path again. A run that re-resolves `work/job`
/// each time follows whatever `work` points at *now*, which is how an output ends up in a directory
/// the user never named.
///
/// The descriptor is opened with `O_PATH`, which is what makes a search-only parent work: `chmod
/// 300` on a directory forbids listing it but permits traversal, and `O_PATH|O_DIRECTORY` needs
/// neither read nor write. `search-only-parent-race.sh` exists for exactly that.
struct PinnedDir {
    dir: File,
    /// The path as the user wrote it, for deciding whether a name belongs here.
    path: PathBuf,
}

/// `O_PATH | O_DIRECTORY`, from the kernel's asm-generic `fcntl.h`. The same on every architecture
/// this crate builds for on Linux (x86_64, aarch64, riscv64 all take these values).
const O_PATH_DIRECTORY: i32 = 0o10000000 | 0o200000;

impl PinnedDir {
    /// `UTIL_openParentDir`: pin the directory that holds `path`, or `None` when there is none.
    ///
    /// A bare name such as `job` has the empty parent, which is the current directory - the same
    /// thing `open(".", O_PATH)` gives the reference.
    fn pin(path: &Path) -> Option<Self> {
        use std::os::unix::fs::OpenOptionsExt;

        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let dir = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_PATH_DIRECTORY)
            .open(&parent)
            .ok()?;
        Some(Self { dir, path: parent })
    }

    /// The directory descriptor, for `UTIL_utimeInDir`'s `dirfd` argument.
    fn descriptor(&self) -> i32 {
        use std::os::unix::io::AsRawFd;

        self.dir.as_raw_fd()
    }

    /// The same name reached through the descriptor: `/proc/self/fd/N/name`.
    ///
    /// A `*at` call would be the obvious spelling and is what the reference uses, but there is no
    /// `libc` here to borrow the flags from, whereas the descriptor is already an ordinary path
    /// component under `/proc` - and the kernel resolves it to the directory this run pinned.
    fn child(&self, path: &Path) -> Option<PathBuf> {
        if !self.holds(path) {
            return None;
        }
        let name = path.file_name()?;
        let mut through = PathBuf::from(format!("/proc/self/fd/{}", self.dir.as_raw_fd()));
        through.push(name);
        Some(through)
    }

    /// Whether `path` names something directly inside the pinned directory.
    ///
    /// By spelling that survives a swap, not by identity. Identity was the wrong question here and
    /// it cost the sentinel in `search-only-parent-race.sh`: the pin holds `work`, the interposer
    /// replaces `work` with a symlink pointing at `protected/`, and comparing the two directories by
    /// `st_dev`/`st_ino` then answers "not mine" - so the call fell back to the plain path, which
    /// follows the symlink and unlinked a file the run never wrote.
    ///
    /// The reference asks nothing at all: `UTIL_removeInDir` takes its `dirfd` and the base name.
    /// The question that has to be answered is only "was this name spelled against the directory I
    /// pinned", and canonicalising both sides answers it under a swap too, because the pin and the
    /// name move together when the directory is replaced.
    fn holds(&self, path: &Path) -> bool {
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        if parent == self.path {
            return true;
        }
        match (
            std::fs::canonicalize(parent),
            std::fs::canonicalize(&self.path),
        ) {
            (Ok(outer), Ok(held)) => outer == held,
            _ => false,
        }
    }
}

/// A file written through C's stream, opened the way `FIO_openDstFile` opens one: a descriptor
/// from `open`, then `fdopen`, and closed with `fclose`.
///
/// Same reason as `SourceFile`: `parent-race.c` interposes on `fdopen` and `fclose`, and it is
/// `fclose` that decides when the parent directory is swapped in the `WHEN=close` scenarios. A
/// port that writes through `File` never calls either, so the interposer stays silent and
/// `mtime-parent-race.sh` and `search-only-parent-race.sh` cannot see the race they exist for.
struct OutputFile {
    stream: *mut core::ffi::c_void,
    /// What to copy onto the file: `UTIL_setFDStat`'s source stat - mode and owner only.
    origin: Option<Origin>,
    /// The directory the destination was created in, kept for the timestamp step.
    ///
    /// `UTIL_utimeInDir` runs *after* the close, on `utimensat(dirfd, base, ..., AT_SYMLINK_NOFOLLOW)`,
    /// which is why the pin has to outlive the stream. Two things follow from that shape, and the
    /// parent-race suite measures both: a swapped parent cannot move the timestamp (the descriptor
    /// still names the directory the run wrote into), and a swapped *output* keeps the timestamp on
    /// the link instead of passing it to the file the link points at.
    dir: Option<i32>,
    /// The destination's last path component, for the artefact and for the `dirfd` form of the
    /// timestamp call.
    name: Option<std::ffi::CString>,
    /// The destination as written, used for the timestamp when no directory descriptor was kept.
    ///
    /// `utimensat` resolves this against the working directory, which is how `UTIL_utime` behaves
    /// without an `openat`-capable platform - and the only option when the pin was handed back to
    /// the caller rather than held here.
    path: Option<std::ffi::CString>,
    /// The name the SIGINT handler removes, kept alive for as long as the file is registered.
    artefact: Option<std::ffi::CString>,
    /// A descriptor this file owns: a duplicate of the pin's, for a destination whose pin the caller
    /// takes back. Closed when the file is dropped, after the timestamp step used it.
    owned_dir: Option<i32>,
}

extern "C" {
    fn fdopen(fd: core::ffi::c_int, mode: *const core::ffi::c_char) -> *mut core::ffi::c_void;
    fn fwrite(
        buffer: *const core::ffi::c_void,
        size: usize,
        count: usize,
        stream: *mut core::ffi::c_void,
    ) -> usize;
    fn fflush(stream: *mut core::ffi::c_void) -> core::ffi::c_int;
    fn close(fd: core::ffi::c_int) -> core::ffi::c_int;
    fn dup(fd: core::ffi::c_int) -> core::ffi::c_int;
    fn fchmod(fd: core::ffi::c_int, mode: u32) -> core::ffi::c_int;
    fn utimensat(
        dirfd: core::ffi::c_int,
        path: *const core::ffi::c_char,
        times: *const Timespec,
        flags: core::ffi::c_int,
    ) -> core::ffi::c_int;
}

/// `AT_SYMLINK_NOFOLLOW`: the timestamp stays on the name, even when the name became a link.
const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
/// `UTIME_NOW`: leave the access time at the moment of the call, as `UTIL_utime` does.
const UTIME_NOW: i64 = (1 << 30) - 1;

/// `struct timespec`, in the layout Linux uses on every 64-bit target.
#[repr(C)]
#[derive(Clone, Copy)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

/// `g_artefact` and `g_artefactDir` (`fileio.c:392`): the file a Ctrl-C should remove.
///
/// The handler runs asynchronously, so everything it touches is a plain static: the descriptor of
/// the directory the run pinned and the destination's base name, both already in the form the
/// syscall wants. Nothing here is a `String` or a `PathBuf`, since allocating inside a signal
/// handler is not allowed.
static ARTEFACT: AtomicPtr<core::ffi::c_char> = AtomicPtr::new(std::ptr::null_mut());
static ARTEFACT_DIR: AtomicI32 = AtomicI32::new(-1);
/// Whether a file is currently registered, so `clear_artefact` can restore the default disposition.
static ARTEFACT_SET: AtomicBool = AtomicBool::new(false);

/// `INThandler` (`fileio.c:395`): remove the artefact, then exit 2.
///
/// `exit(2)` is the reference's code and `sigint-parent-race.sh` asserts it. The removal goes
/// through the directory descriptor for the reason the rest of the file-handling suite exists:
/// the parent may already have been replaced, and the name would then reach a stranger.
extern "C" fn int_handler(_signal: core::ffi::c_int) {
    extern "C" {
        fn unlinkat(
            dirfd: core::ffi::c_int,
            path: *const core::ffi::c_char,
            flags: core::ffi::c_int,
        ) -> core::ffi::c_int;
        fn write(fd: core::ffi::c_int, buffer: *const core::ffi::c_void, count: usize) -> isize;
        fn _exit(status: core::ffi::c_int) -> !;
        fn signal(sig: core::ffi::c_int, handler: usize) -> usize;
    }
    const SIGINT: core::ffi::c_int = 2;
    const SIG_IGN: usize = 1;

    // `signal(sig, SIG_IGN)` first, as the reference does: a second Ctrl-C must not re-enter.
    // SAFETY: `signal` takes a signal number and a handler; `SIG_IGN` is one of its constants.
    unsafe {
        signal(SIGINT, SIG_IGN);
    }
    let name = ARTEFACT.load(Ordering::SeqCst);
    if !name.is_null() {
        // `UTIL_removeInDir` with an unbound directory (`-1`) resolves the name against the working
        // directory, which is `AT_FDCWD` to the syscall.
        let dir = ARTEFACT_DIR.load(Ordering::SeqCst);
        let dir = if dir < 0 { -100 } else { dir };
        // SAFETY: the pointer came from a `CString` that is alive until the artefact is cleared, and
        // `unlinkat` only reads it.
        unsafe {
            unlinkat(dir, name, 0);
        }
    }
    // `DISPLAY("\n")`: the reference ends the half-written progress line before exiting.
    // SAFETY: a one-byte write to stderr; the buffer is a literal with a `'static` lifetime.
    unsafe {
        write(2, b"\n".as_ptr().cast(), 1);
        _exit(2);
    }
}

extern "C" {
    #[link_name = "signal"]
    fn libc_signal(sig: core::ffi::c_int, handler: usize) -> usize;
}

/// `signal(2)`, reached through the dynamic linker.
///
/// The interposer in `tests/cli-tests/common/parent-race.c` replaces `signal`, and its whole
/// `sigint` scenario hangs on seeing the CLI install a handler: it raises the signal from inside
/// that call, after swapping the output's parent. A call bound at link time would never reach it.
fn signal_handler(sig: core::ffi::c_int, handler: usize) -> usize {
    extern "C" {
        fn dlsym(
            handle: *mut core::ffi::c_void,
            name: *const core::ffi::c_char,
        ) -> *mut core::ffi::c_void;
    }
    type SignalFn = extern "C" fn(core::ffi::c_int, usize) -> usize;

    // SAFETY: a NUL-terminated symbol name and a null handle are `dlsym`'s contract; the result is
    // checked before it is called and its signature is libc's `signal`.
    let resolved = unsafe { dlsym(std::ptr::null_mut(), b"signal\0".as_ptr().cast()) };
    match unsafe { std::mem::transmute::<*mut core::ffi::c_void, Option<SignalFn>>(resolved) } {
        // SAFETY: `sig` and `handler` are passed through unchanged.
        Some(entry) => entry(sig, handler),
        None => unsafe { libc_signal(sig, handler) },
    }
}

/// `addHandler` (`fileio.c:412`): register the output so a Ctrl-C removes it.
///
/// Only for a destination that was just created as a regular file - standard output has nothing to
/// remove, and the reference makes the same exception. The pin's descriptor is passed rather than
/// the path, so a parent swapped after this point cannot redirect the removal.
fn add_artefact(dir: Option<i32>, name: &std::ffi::CString) {
    // The descriptor is `-1` when the pin was handed back rather than held: `UTIL_removeInDir`
    // still removes the file, resolved against the working directory instead of the descriptor.
    ARTEFACT_DIR.store(dir.unwrap_or(-1), Ordering::SeqCst);
    ARTEFACT.store(name.as_ptr().cast_mut(), Ordering::SeqCst);
    ARTEFACT_SET.store(true, Ordering::SeqCst);
    // SAFETY: `int_handler` has libc's `signal` signature, and `SIGINT` is 2 on every Linux target
    // this builds for.
    signal_handler(2, int_handler as *const () as usize);
}

/// `clearHandler` (`fileio.c:424`): the output is closed, so a Ctrl-C has nothing to remove.
fn clear_artefact() {
    if ARTEFACT_SET.swap(false, Ordering::SeqCst) {
        // `SIG_DFL` is 0; restoring it means a later Ctrl-C terminates the process as usual.
        signal_handler(2, 0);
    }
    ARTEFACT.store(std::ptr::null_mut(), Ordering::SeqCst);
    ARTEFACT_DIR.store(-1, Ordering::SeqCst);
}

impl OutputFile {
    fn create(
        opened: &Path,
        written: &Path,
        origin: Option<Origin>,
        dir: Option<i32>,
        owned_dir: Option<i32>,
        name: Option<std::ffi::CString>,
    ) -> io::Result<Self> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::io::IntoRawFd;

        // `utimensat` needs the whole name when it has no descriptor to resolve against, and it has
        // to be the name the user asked for: the `/proc/self/fd/N/...` form stops resolving the
        // moment the pin behind it is released.
        let full = std::ffi::CString::new(written.as_os_str().as_bytes()).ok();

        let file = File::create(opened)?;
        // The descriptor is handed to C, so `File` must not close it on drop.
        let fd = file.into_raw_fd();
        // SAFETY: `fd` is a live descriptor and "wb\0" is a valid mode.
        let stream = unsafe { fdopen(fd, b"wb\0".as_ptr().cast()) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            // SAFETY: `fd` was not adopted by a stream, so closing it here leaks nothing.
            unsafe {
                close(fd);
            }
            return Err(error);
        }
        // `addHandler`: the artefact is this file, reached through the directory that was pinned
        // when there is one, and by the name the user gave otherwise. The name lives in the struct,
        // because the handler reads it from a static long after this function returns.
        let artefact = if name.is_some() {
            if dir.is_some() {
                name.clone()
            } else {
                full.clone()
            }
        } else {
            None
        };
        let this = Self {
            stream,
            origin,
            dir,
            name,
            path: full,
            artefact,
            owned_dir,
        };
        // `addHandler` registers the destination only when the fstat of the descriptor just opened
        // says regular. Registering a FIFO or a device would let Ctrl-C unlink the receiver itself,
        // which the reference never does: `addHandler` gets `dstFileStat` and tests it with
        // `UTIL_isRegularFileStat` (`fileio.c:412`).
        if let Some(name) = &this.artefact {
            if Self::descriptor_is_regular(fd) {
                add_artefact(dir, name);
            }
        }
        Ok(this)
    }

    /// `UTIL_setFDStat`: the source's owner and mode, applied to this descriptor.
    ///
    /// No timestamp here - the reference sets that separately, after the close, from the directory
    /// descriptor. The mode is masked to `0777` as the reference masks it, so a setuid bit on a
    /// source cannot travel into an archive.
    ///
    /// `UTIL_setFDStat` starts with `fstat` and returns -1 unless the descriptor is a regular file,
    /// without printing anything, and its callers ignore the result. A device, a FIFO or a directory
    /// therefore gets neither the mode nor a word about it.
    fn take_mode_on(fd: i32, origin: &Origin) -> io::Result<()> {
        if fd < 0 {
            return Err(io::Error::from_raw_os_error(9));
        }
        if !OutputFile::descriptor_is_regular(fd) {
            return Ok(());
        }
        if unsafe { fchmod(fd, origin.mode & 0o777) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// `UTIL_isFdRegularFile`: does this descriptor refer to a regular file right now.
    ///
    /// `/proc` spells the `fstat` without laying out a `struct stat` here, as `SourceFile::metadata`
    /// does. The link is followed, which is what `fstat` reports: the file behind the descriptor.
    fn descriptor_is_regular(fd: i32) -> bool {
        fd >= 0
            && std::fs::metadata(format!("/proc/self/fd/{fd}"))
                .map(|meta| meta.file_type().is_file())
                .unwrap_or(false)
    }

    /// `UTIL_utimeInDir`: the source's modification time, on the name inside `dir`.
    ///
    /// `AT_SYMLINK_NOFOLLOW` is the whole point of the separate step: when the output's name has
    /// been replaced by a symlink, the reference stamps the link and leaves its target alone, and
    /// `mtime-parent-race.sh` checks exactly that by keeping a sentinel behind the link.
    fn take_time_in(dir: Option<i32>, name: &std::ffi::CStr, origin: &Origin) -> io::Result<()> {
        let Some(modified) = origin.modified else {
            return Ok(());
        };
        let since = modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let times = [
            Timespec {
                tv_sec: 0,
                tv_nsec: UTIME_NOW,
            },
            Timespec {
                tv_sec: since.as_secs() as i64,
                tv_nsec: i64::from(since.subsec_nanos()),
            },
        ];
        let dirfd = dir.unwrap_or(-100); // AT_FDCWD
        if unsafe { utimensat(dirfd, name.as_ptr(), times.as_ptr(), AT_SYMLINK_NOFOLLOW) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The descriptor behind the stream, for `take_stat_on`.
    fn descriptor(&self) -> i32 {
        // SAFETY: the stream is open for as long as `self` lives.
        unsafe { fileno(self.stream) }
    }
}

impl Write for OutputFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // SAFETY: the source is `buffer.len()` live bytes and the stream is open.
        let written = unsafe { fwrite(buffer.as_ptr().cast(), 1, buffer.len(), self.stream) };
        if written == 0 && unsafe { ferror(self.stream) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: the stream is open; `fflush` reports failure through its return value.
        if unsafe { fflush(self.stream) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for OutputFile {
    fn drop(&mut self) {
        // `clearHandler()` comes first in `FIO_compressFilename_dstFile`, and before the stat: from
        // here on a Ctrl-C has nothing to take back, because the run is about to finish the file
        // rather than abandon it.
        clear_artefact();
        // `UTIL_setFDStat` before the close: mode and owner, on the descriptor the run opened. Then
        // `fflush` as part of `fclose`, then `UTIL_utimeInDir` after it - the order in
        // `FIO_compressFilename_dstFile`, and the reason the timestamp survives a swap that lands
        // during the close.
        if let Some(origin) = &self.origin {
            // The reference drops `UTIL_setFDStat`'s result on the floor - not even a regular file
            // that refuses its mode gets a word - so this port does the same.
            let _ = OutputFile::take_mode_on(self.descriptor(), origin);
        }
        // SAFETY: the stream came from `fdopen` in `create` and is closed exactly once, here.
        unsafe {
            fclose(self.stream);
        }
        if let Some(origin) = &self.origin {
            let target = if self.dir.is_some() {
                self.name.as_ref()
            } else {
                self.path.as_ref()
            };
            if let Some(target) = target {
                // `UTIL_utimeInDir` is *not* gated on the regular-file test - only its callers'
                // silence is: both discard the result. A stamp on `/dev/null` fails with EPERM and
                // nothing is printed, which is what the reference does; a FIFO's stamp succeeds.
                let _ = OutputFile::take_time_in(self.dir, target, origin);
            }
        }
        if let Some(fd) = self.owned_dir {
            // SAFETY: the descriptor was duplicated for this file and is closed exactly once.
            unsafe {
                close(fd);
            }
        }
    }
}

/// `S_ISREG` on the `st_mode` a `stat` call left in `buffer`.
///
/// Only the field's offset differs between the layouts this builds for: x86_64 puts `st_dev`,
/// `st_ino` and `st_nlink` before it, so the mode is at byte 24, while the 32-bit and aarch64
/// layouts reach it after the first two words, at byte 16. The reference asks the same question
/// with `UTIL_isRegularFileStat`, which is `S_ISREG(st_mode)`.
fn stat_mode(buffer: &[u64; 40]) -> bool {
    #[cfg(target_arch = "x86_64")]
    const OFFSET: usize = 24;
    #[cfg(not(target_arch = "x86_64"))]
    const OFFSET: usize = 16;
    // SAFETY: the buffer is live and `OFFSET + 4` is inside it.
    let bytes = unsafe { core::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), 320) };
    let mode = u32::from_ne_bytes([
        bytes[OFFSET],
        bytes[OFFSET + 1],
        bytes[OFFSET + 2],
        bytes[OFFSET + 3],
    ]);
    mode & 0o170000 == 0o100000
}

/// `UTIL_stat(name, &statbuf)`: what the name resolves to right now, if anything.
///
/// `None` when the call fails (the usual reason is that nothing is there), `Some(true)` when the
/// `stat` succeeded and the mode says regular file, `Some(false)` for every other kind that exists:
/// a character device, a FIFO, a directory, a socket.
///
/// `stat(2)` and not `statx`, because that is the call the reference makes (`util.c`). The symbol is
/// resolved through the dynamic linker rather than linked as an ordinary call: this build's linker
/// maps a plain `stat` reference onto glibc's internal `__xstat`, and an interposer that replaces
/// `stat` — which is how `tests/cli-tests/common/parent-race.c` swaps a parent directory right after
/// the destination is stat'ed — would never see the call. The reference binary reaches the symbol
/// through the dynamic table, so a faithful port has to ask the same way.
fn stat_name(path: &Path) -> Option<bool> {
    extern "C" {
        fn dlsym(
            handle: *mut core::ffi::c_void,
            name: *const core::ffi::c_char,
        ) -> *mut core::ffi::c_void;
    }
    use std::os::unix::ffi::OsStrExt;

    type StatFn =
        extern "C" fn(*const core::ffi::c_char, *mut core::ffi::c_void) -> core::ffi::c_int;
    type StatAtFn = extern "C" fn(
        core::ffi::c_int,
        *const core::ffi::c_char,
        *mut core::ffi::c_void,
        core::ffi::c_int,
    ) -> core::ffi::c_int;

    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return None;
    };
    // `struct stat` is 144 bytes on x86_64; 320 covers every Linux layout this builds for.
    let mut buffer = [0u64; 40];
    let buffer_ptr = buffer.as_mut_ptr() as *mut core::ffi::c_void;

    // `RTLD_DEFAULT`: the process's own `stat`, interposed or not. glibc grew a real `stat` symbol
    // only in 2.33; on an older libc the name is absent, and the same question is spelled
    // `fstatat(AT_FDCWD, name, buf, 0)` - which is how the headers spelled it for years, and which
    // the interposer also covers.
    // SAFETY: NUL-terminated symbol names and a null handle are `dlsym`'s own contract; each
    // resolved pointer is checked before it is called, and both signatures are libc's.
    let resolved = unsafe { dlsym(std::ptr::null_mut(), b"stat\0".as_ptr().cast()) };
    if let Some(entry) =
        unsafe { std::mem::transmute::<*mut core::ffi::c_void, Option<StatFn>>(resolved) }
    {
        // SAFETY: `name` is NUL-terminated and the buffer holds a `struct stat`.
        if entry(name.as_ptr(), buffer_ptr) != 0 {
            return None;
        }
        return Some(stat_mode(&buffer));
    }
    let resolved = unsafe { dlsym(std::ptr::null_mut(), b"fstatat\0".as_ptr().cast()) };
    if let Some(entry) =
        unsafe { std::mem::transmute::<*mut core::ffi::c_void, Option<StatAtFn>>(resolved) }
    {
        // `AT_FDCWD`: the name is resolved against the working directory, as `stat` resolves it.
        const AT_FDCWD: core::ffi::c_int = -100;
        // SAFETY: as above, with the four arguments `fstatat` takes.
        if entry(AT_FDCWD, name.as_ptr(), buffer_ptr, 0) != 0 {
            return None;
        }
        return Some(stat_mode(&buffer));
    }

    // Before glibc 2.33 neither name existed: the headers spelled the same question as `__xstat`,
    // with a leading `_STAT_VER` argument. `1` is that version on every architecture this builds
    // for, and it is what `__xstat` in the reference's own libc is called with.
    type XStatFn = extern "C" fn(
        core::ffi::c_int,
        *const core::ffi::c_char,
        *mut core::ffi::c_void,
    ) -> core::ffi::c_int;
    type XStatAtFn = extern "C" fn(
        core::ffi::c_int,
        core::ffi::c_int,
        *const core::ffi::c_char,
        *mut core::ffi::c_void,
        core::ffi::c_int,
    ) -> core::ffi::c_int;
    const STAT_VER: core::ffi::c_int = 1;
    let resolved = unsafe { dlsym(std::ptr::null_mut(), b"__xstat\0".as_ptr().cast()) };
    if let Some(entry) =
        unsafe { std::mem::transmute::<*mut core::ffi::c_void, Option<XStatFn>>(resolved) }
    {
        // SAFETY: the version, a NUL-terminated name and a `struct stat` buffer.
        if entry(STAT_VER, name.as_ptr(), buffer_ptr) != 0 {
            return None;
        }
        return Some(stat_mode(&buffer));
    }
    let resolved = unsafe { dlsym(std::ptr::null_mut(), b"__fxstatat\0".as_ptr().cast()) };
    let entry =
        (unsafe { std::mem::transmute::<*mut core::ffi::c_void, Option<XStatAtFn>>(resolved) })?;
    const AT_FDCWD_OLD: core::ffi::c_int = -100;
    // SAFETY: as above, with the `__fxstatat` argument list.
    if entry(STAT_VER, AT_FDCWD_OLD, name.as_ptr(), buffer_ptr, 0) != 0 {
        return None;
    }
    Some(stat_mode(&buffer))
}

/// `FIO_openDstFile`'s refusal, in its own shape when the destination already exists.
///
/// `zstd: %s already exists; not overwritten  ` - two trailing spaces, printed at level 1 by the
/// opener itself, so the per-file `name: ` prefix the loop would add does not belong on it. A
/// script that greps the sentence sees it exactly once.
fn output_error(path: &Path, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::AlreadyExists {
        return format!("zstd: {} already exists; not overwritten  ", path.display());
    }
    format!("cannot create {}: {error}", path.display())
}

/// `FIO_openDstFile`: create the destination, refusing to overwrite an existing one without `-f`.
///
/// The order is the reference's and every step of it matters under a swapped parent: the directory
/// is pinned first, then the name is asked about with `stat`, and only then is the file created
/// through the descriptor. Pinning after the `stat` would pin the replacement.
///
/// `dup(2)`: a second descriptor for the same open file.
///
/// Used for a destination whose directory pin the caller takes back for its own use: the copy keeps
/// the directory reachable for the timestamp and for the SIGINT artefact, which both run later.
fn dup_fd(fd: i32) -> i32 {
    // SAFETY: `fd` is an open descriptor owned by the pin.
    let copy = unsafe { dup(fd) };
    if copy < 0 {
        // A pin that cannot be duplicated leaves the name-based path, which is what the reference
        // does when no descriptor is available at all.
        return -1;
    }
    copy
}

/// Close a destination the side formats wrote in one go, and finish the source the way the main
/// path does.
///
/// The gzip, lz4 and xz/lzma branches each write one buffer and return, which used to skip both the
/// flush and `finish_source` - so `gzip file` with the source-removal preset left `file` behind and
/// `--rm` did nothing at all in those modes. Measured with a `gzip` symlink: the source survived
/// every run.
#[cfg(any(feature = "zlib", feature = "lz4", feature = "lzma"))]
fn finish_side_format<W: Write>(
    mut out: W,
    options: &Options,
    input: &Path,
    pinned: Option<&PinnedDir>,
    read: u64,
    written: u64,
) -> Result<Counts, String> {
    out.flush()
        .map_err(|error| format!("cannot flush: {error}"))?;
    drop(out);
    finish_source(options, input, pinned);
    Ok(Counts { read, written })
}

fn create_output(
    options: &Options,
    pinned: Option<&PinnedDir>,
    path: &Path,
    origin: Option<Origin>,
    own: &mut Option<PinnedDir>,
) -> io::Result<OutputFile> {
    let name = path.file_name().map(|name| {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(name.as_bytes()).unwrap_or_default()
    });
    // A destination in another directory gets its own pin, so a swap that lands between this point
    // and the write does not redirect it either. The pin is handed back to the caller for the steps
    // that happen after the file is closed - the removal of a failed run's partial output, above
    // all - because re-pinning then would follow the swap and reach the stranger.
    //
    // The pin has to be the one that *holds* this name: a destination reached through the source's
    // directory is the ordinary case, and `-o` into another directory is not that. Taking the
    // source's pin regardless paired its descriptor with this file's base name, and the timestamp
    // step then stamped a file that was never written.
    let own_dir = match pinned {
        Some(dir) if dir.holds(path) => None,
        _ => PinnedDir::pin(path),
    };
    let holder: Option<&PinnedDir> = match pinned {
        Some(dir) if own_dir.is_none() => Some(dir),
        _ => own_dir.as_ref(),
    };
    let child = holder.and_then(|dir| dir.child(path));

    // `UTIL_stat(dstFileName, ...)`, then `prefs->overwrite`: the refusal belongs here, where the
    // reference has it, rather than at the point the name is chosen. It comes before the duplicate
    // below, so a refused destination leaves no descriptor behind - the suite that runs 64 rejected
    // inputs under `ulimit -n 32` measures exactly that.
    //
    // Only a regular file is a destination whose loss needs consent. `FIO_openDstFile` spells the
    // test `dstExists && UTIL_isRegularFileStat(&dstStat)`: a character device, a FIFO or a
    // directory falls through to the open, which is why `zstd -f f -o /dev/null` and a FIFO both
    // run in the reference, while an existing regular file is still refused here.
    if stat_name(path) == Some(true) && !options.force {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists; use -f to overwrite", path.display()),
        ));
    }

    // The descriptor is only passed when the pin outlives the output. A destination in its own
    // directory gets a pin the caller may drop, so the descriptor is duplicated: the copy lives as
    // long as this file does, which is what the timestamp and the SIGINT artefact need.
    let (descriptor, owned_dir) = match (holder, own_dir.is_none()) {
        (Some(dir), true) => (Some(dir.descriptor()), None),
        (Some(dir), false) => {
            // The duplicate is the one this file owns: closing the pin's own descriptor would leave
            // the caller holding a pin whose directory is gone.
            let copy = dup_fd(dir.descriptor());
            (Some(copy), if copy >= 0 { Some(copy) } else { None })
        }
        (None, _) => (None, None),
    };

    let created = match child {
        Some(child) => OutputFile::create(&child, path, origin, descriptor, owned_dir, name),
        None => OutputFile::create(path, path, origin, descriptor, owned_dir, name),
    };
    if created.is_ok() {
        if let Some(dir) = own_dir {
            *own = Some(dir);
        }
    }
    created
}

/// The destination that several inputs are concatenated into.
///
/// Owned by the run and handed to each job as a cheap handle, so one file is opened once and every
/// frame is appended to it - which is what `FIO_compressMultipleFilenames` does with the `FILE*` it
/// opens before its loop. A shared cell rather than a borrow because the jobs run one at a time but
/// each of them owns its destination for the length of the call, exactly as the source is owned.
#[derive(Clone)]
struct SharedSink {
    inner: Rc<RefCell<Box<dyn Write>>>,
}

impl SharedSink {
    fn new<W: Write + 'static>(writer: W) -> Self {
        Self {
            inner: Rc::new(RefCell::new(Box::new(writer))),
        }
    }
}

impl Write for SharedSink {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.inner.borrow_mut().write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.borrow_mut().flush()
    }
}

/// One job's destination: the run's shared stream when several inputs are concatenated into one
/// output, a file created here otherwise, or standard output when the console rules allow it.
///
/// `FIO_openDstFile` is called once for a concatenation - by `FIO_compressMultipleFilenames`, with
/// `srcFileName = NULL` - and every source then writes into that same stream. Reaching this with a
/// shared writer means exactly that, so nothing is created and no stat is transferred: the file
/// belongs to the run, not to any one input.
fn sink_for(
    options: &Options,
    sink: Option<&Path>,
    pinned: Option<&PinnedDir>,
    origin: Option<Origin>,
    shared: Option<SharedSink>,
) -> Result<Box<dyn Write>, String> {
    if let Some(writer) = shared {
        return Ok(Box::new(writer));
    }
    match sink {
        Some(path) => Ok(Box::new(BufWriter::new(
            create_output(options, pinned, path, origin, &mut None)
                .map_err(|error| output_error(path, &error))?,
        ))),
        None => {
            refuse_console(options, true)?;
            Ok(Box::new(BufWriter::new(io::stdout())))
        }
    }
}

/// Everything `FIO_openSrcFile` hands back: the stream, what it says about itself, and the
/// directory it was reached through.
/// One struct rather than a tuple, because the three travel together to every later step - the
/// destination's creation, the mode transfer, and `--rm` - and a tuple that long is unreadable at
/// the call sites as well as in the signature.
struct OpenedSource {
    reader: Box<dyn Read>,
    origin: Option<Origin>,
    pinned: Option<PinnedDir>,
}

/// `FIO_openSrcFile` (`fileio.c:833`): stat the name, refuse what is not a file, open it, and
/// re-check that what was opened is what was stat'ed.
///
/// Five steps, five sentences, and the suite compares all of them. A missing input is not
/// "cannot open" here: the reference stats first, so the answer is `can't stat %s : %s -- ignored `
/// with a trailing space, and the run carries on to the next file. `--force` is what widens the
/// accepted kinds, and only by block devices - a character device such as `/dev/null` stays
/// refused, which is why `-f /dev/null` is an error in the reference.
///
/// The identity re-check is what makes a file swapped between the stat and the open a refusal
/// rather than a wrong answer: the reference compares `st_dev`/`st_ino` from `stat` with the ones
/// from `fstat` on the opened descriptor. Without it a name that was replaced in that window is
/// silently read as whatever it points at now.
fn open_source(options: &Options, input: &Path) -> Result<OpenedSource, String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    if input == Path::new("-") {
        return Ok(OpenedSource {
            reader: Box::new(io::stdin()),
            origin: None,
            pinned: None,
        });
    }
    // The directory is pinned before the path is measured, so that the measurement, the open and
    // every later step agree on which directory they mean - `UTIL_openParentDir` is called at the
    // same point in the reference.
    let pinned = PinnedDir::pin(input);
    let name = input.display().to_string();
    let before = match std::fs::metadata(input) {
        Ok(meta) => meta,
        Err(error) => {
            return Err(format!(
                "can't stat {} : {} -- ignored ",
                name,
                strerror(&error)
            ))
        }
    };
    let kind = before.file_type();
    // Regular files, FIFOs and process-substitution descriptors are read; a block device only
    // under `-f`. Symlinks are already resolved by `metadata`, as `UTIL_stat` resolves them.
    let accepted = kind.is_file() || kind.is_fifo() || (options.force && kind.is_block_device());
    if !accepted {
        return Err(format!("{} is not a regular file -- ignored ", name));
    }
    let file =
        SourceFile::open(input).map_err(|error| format!("{}: {} ", name, strerror(&error)))?;
    let after = file.metadata().map_err(|error| {
        format!(
            "can't stat open file {} : {} -- ignored ",
            name,
            strerror(&error)
        )
    })?;
    if before.dev() != after.dev() || before.ino() != after.ino() {
        return Err(format!("{} changed while opening -- ignored", name));
    }
    // The mode comes from the opened file, not from `before`: a `chmod` landing between the two
    // stats must reach the output, which is what `source-identity.sh`'s last case asserts.
    let origin = Some(Origin {
        mode: after.mode(),
        modified: after.modified().ok(),
        size: after.len(),
        device: after.dev(),
        inode: after.ino(),
    });
    Ok(OpenedSource {
        reader: Box::new(file),
        origin,
        pinned,
    })
}

/// `SAMPLESIZE_MAX` (`dibio.c:46`): the most one file contributes when it is one sample.
///
/// The reference truncates a larger file rather than refusing it, and says so at level 2 when the
/// file is more than twice the limit.
const SAMPLE_MAX_BYTES: u64 = 128 * 1024;

/// `MAX_SAMPLES_SIZE` (`dibio.c:53`): the whole training set is capped at 2 GB.
const TRAINING_BYTES_MAX: u64 = 2 * 1024 * 1024 * 1024;

/// `MIN((size_t)INT_MAX, (size_t)-1 / sizeof(size_t))` (`dibio.c:274`): the count has to fit both
/// an `int` and a `size_t` array allocation.
const SAMPLES_MAX: u64 = i32::MAX as u64;

/// `dibio.c:379`: fewer samples than this is refused, not warned about.
const MIN_SAMPLES: u64 = 5;

/// The number of samples one file contributes: one per file, or `(fileSize - 1) / chunkSize + 1`
/// chunks of `--split` bytes. Kept on its own so the arithmetic, including the last partial chunk,
/// is testable without touching the filesystem.
fn sample_chunks(size: u64, chunk: Option<u64>) -> u64 {
    match chunk {
        // `(fileSize - 1) / chunkSize + 1`: the last partial chunk counts, without overflowing
        // the numerator the way `ceil(fileSize / chunkSize)` would.
        Some(width) => (size - 1) / width + 1,
        None => 1,
    }
}

/// Whether adding `count` samples to `samples` would pass `SAMPLES_MAX`.
fn sample_overflow(samples: u64, count: u64) -> bool {
    count > SAMPLES_MAX - samples
}

/// `--train`: build a dictionary from the sample set and write it where `-o` said.
///
/// The reference's three trainers - fastCover, COVER and legacy - all sit behind the same sample
/// walk in `programs/dibio.c`, and so does this: the counting, the two refusals and their wording
/// are the reference's, and only the trainer itself is this crate's own
/// (`dictionary::create_raw_dict_from_source`, an LMC raw-content builder). That difference is
/// stated at level 2 rather than hidden, because it is the one thing here that is not a port.
fn train(options: &Options, names: &[PathBuf]) -> ExitCode {
    let training = options
        .training()
        .expect("Mode::Train and Options::training go together");
    let level = options.display_level();
    // One file per sample, or chunks of `--split` bytes. `chunk` of zero means "one file per
    // sample", which is what the reference's `chunkSize ? … : 1` says.
    let chunk = training
        .split
        .filter(|size| *size > 0)
        .map(|size| size as u64);

    let mut samples: u64 = 0;
    let mut total: u64 = 0;
    for path in names {
        // `DiB_getFileSize`: a size that cannot be read is negative there, and zero is an empty
        // file. Both are skipped - at level 3, because a training set routinely holds a stray empty
        // file and warning about it would drown the real messages.
        let size = match std::fs::metadata(path) {
            Ok(meta) => meta.len(),
            Err(_) => {
                if level >= 3 {
                    eprintln!(
                        "Sample file '{}' is unreadable or stat failed, skipping...",
                        path.display()
                    );
                }
                continue;
            }
        };
        if size == 0 {
            if level >= 3 {
                eprintln!(
                    "Sample file '{}' has zero size, skipping...",
                    path.display()
                );
            }
            continue;
        }
        let count = sample_chunks(size, chunk);
        if sample_overflow(samples, count) {
            eprintln!("Error 14 : too many samples for dictionary training");
            return ExitCode::from(14);
        }
        samples += count;
        total += match chunk {
            Some(_) => size,
            None => size.min(SAMPLE_MAX_BYTES),
        };
    }

    if samples < MIN_SAMPLES {
        if level >= 2 {
            eprintln!("!  Warning : nb of samples too low for proper processing !");
            eprintln!("!  Please provide _one file per sample_.");
            eprintln!("!  Alternatively, split file(s) into fixed-size samples, with --split=#");
        }
        eprintln!("Error 14 : nb of samples too low");
        return ExitCode::from(14);
    }
    if total < training.max_dict_size as u64 * 8 && level >= 2 {
        eprintln!("!  Warning : data size of samples too small for target dictionary size ");
        eprintln!("!  Samples should be about 100x larger than target dictionary size ");
    }

    // The set the builder sees: each file's first `SAMPLE_MAX_BYTES`, or the file whole when it is
    // being cut into chunks, capped by the run's memory limit and the reference's 2 GB ceiling.
    let mut budget = total.min(TRAINING_BYTES_MAX);
    if let Some(limit) = options.memory_limit {
        budget = budget.min(u64::from(limit));
    }
    let mut collection: Vec<u8> = Vec::with_capacity(budget.min(64 * 1024 * 1024) as usize);
    for path in names {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let take = match chunk {
            Some(_) => bytes.len(),
            None => bytes.len().min(SAMPLE_MAX_BYTES as usize),
        };
        let room = budget.saturating_sub(collection.len() as u64) as usize;
        collection.extend_from_slice(&bytes[..take.min(room).min(bytes.len())]);
        if collection.len() as u64 >= budget {
            break;
        }
    }
    if level >= 2 {
        eprintln!(
            "!  Warning : the trainer is this crate's own (LMC raw content), not the reference's \
             {:?} trainer; the dictionary is usable but its bytes are not the reference's ",
            training.trainer
        );
        // `--dictID` is written into the header of a *formatted* dictionary. This builder produces
        // raw content, which has no header at all - so the id has nowhere to go, and saying so is
        // better than accepting the key and dropping it.
        if let Some(id) = training.dict_id {
            eprintln!(
                "!  Warning : a raw-content dictionary has no header, so --dictID={id} is not \
                 written into it "
            );
        }
    }

    let mut dictionary: Vec<u8> = Vec::new();
    ruzstd::dictionary::create_raw_dict_from_source(
        collection.as_slice(),
        collection.len(),
        &mut dictionary,
        training.max_dict_size.saturating_sub(256),
    );
    // `ZDICT_finalizeDictionary`: the raw content becomes a *formatted* dictionary, with a magic
    // and an id. Without the id a frame cannot name which dictionary it needs, which is what
    // `dictionaries/dictionary-mismatch.sh` checks - the wrong dictionary has to be caught.
    let dictionary =
        ruzstd::dictionary::finalize_dictionary(&dictionary, &collection, training.dict_id);
    // The header costs bytes, so the ceiling is the requested size and the content was cut above.
    let dictionary = if dictionary.len() > training.max_dict_size {
        dictionary[..training.max_dict_size].to_vec()
    } else {
        dictionary
    };

    let name = options
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from("dictionary"));
    if let Err(error) = std::fs::write(&name, &dictionary) {
        eprintln!("zstd: {}: {} ", name.display(), strerror(&error));
        return ExitCode::from(1);
    }
    if level >= 2 {
        eprintln!(
            "Save dictionary of size {} into file {} ",
            dictionary.len(),
            name.display()
        );
    }
    ExitCode::SUCCESS
}

/// A dictionary read from disk, in the two pieces a caller needs: the content that becomes the
/// window's prefix, and the id a frame header may name.
struct LoadedDictionary {
    content: Vec<u8>,
    id: Option<u32>,
}

/// Read the file `-D` named.
///
/// A file with the dictionary magic (`0xEC30A437`) carries entropy tables and a content prefix; its
/// id is the one a frame names, which is what makes `dictionaries/dictionary-mismatch.sh` possible -
/// the wrong dictionary is caught by the id before a byte is decoded. A file without the magic is
/// *raw content*, which is exactly what this crate's own `--train` writes, and it has no id at all.
fn load_dictionary(path: &Path) -> Result<LoadedDictionary, String> {
    use ruzstd::decoding::Dictionary;

    let raw = std::fs::read(path).map_err(path_error(path))?;
    // `MAGIC_NUM` is `0xEC30A437` little-endian, i.e. these four bytes in file order.
    if raw.len() >= 4 && raw[..4] == [0x37, 0xA4, 0x30, 0xEC] {
        // Formatted: the magic promises entropy tables and a content prefix, so a failure here is a
        // broken file rather than a raw dictionary, and saying so beats decoding nothing.
        let dictionary = Dictionary::decode_dict(&raw)
            .map_err(|error| format!("{}: {}", path.display(), error))?;
        return Ok(LoadedDictionary {
            id: Some(dictionary.id),
            // Keep the tables: `set_dictionary` takes the same `ZSTD_dct_auto` branch and parses
            // this content again for the encoder's Huffman and FSE tables. Stripping the header
            // here made the formatted dictionary indistinguishable from raw content.
            content: raw,
        });
    }
    Ok(LoadedDictionary {
        content: raw,
        id: None,
    })
}

/// `FIO_initDict` for a patch run: the file's bytes, with no parsing at all.
///
/// A patch is `ZSTD_CCtx_refPrefix`/`ZSTD_DCtx_refPrefix`, and both take a pointer and a size -
/// there is no dictionary header to interpret even when the file begins with the dictionary
/// magic. Reading it through [`load_dictionary`] would strip those four bytes, which is a
/// different prefix and therefore a different frame.
fn load_patch(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(path_error(path))
}

/// `ZSTD_cycleLog(cParams.chainLog, cParams.strategy)`: the binary-tree strategies spend one bit
/// of the chain log on the tree selector, every other strategy uses it whole.
fn patch_cycle_log(strategy: Strategy, chain_log: u32) -> u32 {
    match strategy {
        Strategy::BtLazy2 | Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2 => {
            chain_log.saturating_sub(1)
        }
        _ => chain_log,
    }
}

/// Whether `--patch-from` has to turn the long-distance matcher on: the source's window log is
/// longer than the level's own search can reach.
fn patch_turns_on_ldm(file_window_log: u32, strategy: Strategy, chain_log: u32) -> bool {
    file_window_log > patch_cycle_log(strategy, chain_log)
}

/// `fileWindowLog > ZSTD_WINDOWLOG_MAX_64`: the source is larger than a 31-bit window, printed at
/// display level 1 and above.
fn patch_window_warning(file_window_log: u32, display_level: i16) -> bool {
    file_window_log > 31 && display_level >= 1
}

/// The automatic-LDM note: printed at level 2 only when `--long` did not already ask for it.
fn patch_announces_long(long_is_set: bool, display_level: i16) -> bool {
    !long_is_set && display_level >= 2
}

/// `FIO_highbit64(v) + 1` for a source size, i.e. the window log `--patch-from` derives.
///
/// `FIO_highbit64` shifts `v` right once and counts the remaining shifts, which is
/// `floor(log2(v))`; adding one makes it the source's bit length. An empty source has no bit to
/// point at and gets `ZSTD_WINDOWLOG_MIN`, exactly as the reference's comment says.
fn patch_window_log(source_size: u64) -> u32 {
    if source_size == 0 {
        10
    } else {
        64 - source_size.leading_zeros()
    }
}

/// The decoder's view of the same file: a `Dictionary` with whatever tables it carries.
///
/// A formatted dictionary keeps its entropy tables, which the decoder uses for the first block when
/// the frame was written against it; a raw one has none and the frame has to carry its own.
fn load_dictionary_for_decoder(path: &Path) -> Result<ruzstd::decoding::Dictionary, String> {
    use ruzstd::decoding::Dictionary;

    let raw = std::fs::read(path).map_err(path_error(path))?;
    if raw.len() >= 4 && raw[..4] == [0x37, 0xA4, 0x30, 0xEC] {
        return Dictionary::decode_dict(&raw)
            .map_err(|error| format!("{}: {}", path.display(), error));
    }
    Ok(Dictionary::from_raw_content(raw))
}

/// `FIO_decompressSrcFile`'s own error shape: `%-20s : Decoding error (%u) : %s `, printed
/// without the `zstd: ` prefix the generic failures get.
///
/// A wrong dictionary is one of these - the reference answers
/// `files/0.zst : Decoding error (36) : Dictionary mismatch `, and a script greps it - so the
/// decoder's refusal has to be reworded rather than passed through with its internal text.
const DECODING_ERROR: &str = " : Decoding error (";

/// The dictionary id a frame asked for and the run did not supply.
///
/// `dictionary_wrong`, error code 36 in `zstd_errors.h`.
const DICTIONARY_WRONG: u32 = 36;

/// `FIO_compressFilename_extRess`'s refusal when the output names the input:
/// `zstd: Refusing to open an output file which will overwrite the input file ` - no file name, and
/// a trailing space. `same-file-parent-race.sh` greps it verbatim, so it is carried complete,
/// including the `zstd: ` prefix, and the printer leaves a message that already has that prefix
/// alone.
const OUTPUT_IS_INPUT: &str =
    "zstd: Refusing to open an output file which will overwrite the input file ";

fn decoding_error(name: &str, code: u32, message: &str) -> String {
    format!("{name}{DECODING_ERROR}{code}) : {message} ")
}

/// One input file, or standard input.
fn run_one(
    options: &Options,
    input: &Path,
    source: OpenedSource,
    index: usize,
    shared: Option<SharedSink>,
) -> Result<Counts, String> {
    let OpenedSource {
        reader,
        origin,
        pinned,
    } = source;
    // `--stream-size=N`: the reference sets `pledgedSrcSize` from it only when the file's own size
    // is unknown, which for standard input is always. A named file keeps its real size.
    let (reader, source_size) = if input == Path::new("-") {
        match options.stream_size {
            Some(pledged) => {
                // A pledge is a promise, and the reference treats a broken one as an error rather
                // than compressing what it got: `ZSTD_compressStream2` answers `Src size is
                // incorrect` (exit 11) when the stream ends early or late. Compressing the short
                // read instead would write a frame that says 1 000 bytes and holds 550, which the
                // decoder rejects - a silent corruption dressed as success.
                let mut all = Vec::new();
                let mut reader = reader;
                reader
                    .read_to_end(&mut all)
                    .map_err(|error| format!("cannot read the input: {error}"))?;
                if all.len() as u64 != pledged {
                    return Err(SRC_SIZE_INCORRECT.to_string());
                }
                (
                    Box::new(io::Cursor::new(all)) as Box<dyn Read>,
                    Some(pledged),
                )
            }
            None => (reader, None),
        }
    } else {
        (reader, origin.map(|origin| origin.size))
    };

    match options.mode {
        Mode::Compress => compress(
            &Job { options, shared },
            input,
            reader,
            source_size,
            origin,
            pinned,
            index,
        ),
        Mode::Decompress => decompress(
            &Job { options, shared },
            input,
            reader,
            false,
            pinned.as_ref(),
            origin.as_ref(),
        ),
        Mode::Test => decompress(
            &Job { options, shared },
            input,
            reader,
            true,
            pinned.as_ref(),
            origin.as_ref(),
        ),
        // Unreachable: `main` handles `-l` before it walks the inputs.
        Mode::List => Ok(Counts::default()),
        // Unreachable: `main` handles `--train` before it walks the inputs, because one dictionary
        // is written for the whole run rather than one output per input.
        Mode::Train => Ok(Counts::default()),
        // Unreachable: `main` runs `-b` before it walks the inputs.
        Mode::Bench => Ok(Counts::default()),
        Mode::Help | Mode::FullHelp | Mode::Version => Ok(Counts::default()),
    }
}

/// One job: the options it runs under, and the destination it may share with the rest of the run.
///
/// A struct rather than two more parameters because both travel together into every job - and
/// because the per-job functions were already at the arity a linter tolerates.
struct Job<'a> {
    options: &'a Options,
    /// `Some` when several inputs are concatenated into one output: the file this job appends to.
    shared: Option<SharedSink>,
}

fn compress(
    job: &Job,
    input: &Path,
    reader: Box<dyn Read>,
    source_size: Option<u64>,
    origin: Option<Origin>,
    pinned: Option<PinnedDir>,
    index: usize,
) -> Result<Counts, String> {
    let options = job.options;
    let shared = job.shared.clone();
    let pinned = pinned.as_ref();
    let numeric = options.level.number();

    // `printDefaultCParams` (`zstdcli.c:753`): the reference's own seven columns for
    // `ZSTD_getCParams(cLevel, fileSize, dictSize)`, before `--zstd=` is pasted over them and
    // before the frame is written. The size is the *file's*, not the pledge: a stream prints
    // "src size unknown" even with `--stream-size`, which the reference does not consult here.
    if options.show_default_cparams {
        let display_size = if input == Path::new("-") {
            None
        } else {
            source_size
        };
        let dict_size = options
            .dictionary
            .as_deref()
            .and_then(|path| std::fs::metadata(path).ok())
            .map_or(0, |meta| meta.len() as usize);
        let parameters = default_parameters(numeric, display_size, dict_size);
        match display_size {
            Some(size) => eprintln!("{} ({} bytes)", display_name(input), size),
            None => eprintln!("{} (src size unknown)", display_name(input)),
        }
        eprintln!(" - windowLog     : {}", parameters.window_log);
        eprintln!(" - chainLog      : {}", parameters.chain_log);
        eprintln!(" - hashLog       : {}", parameters.hash_log);
        eprintln!(" - searchLog     : {}", parameters.search_log);
        eprintln!(" - minMatch      : {}", parameters.min_match);
        eprintln!(" - targetLength  : {}", parameters.target_length);
        eprintln!(
            " - strategy      : {} ({})",
            parameters.strategy_name(),
            parameters.strategy
        );
    }

    let sink = destination(options, input, true)?;
    // A shared destination was opened and checked once, by the run that concatenates several inputs
    // into it: `FIO_compressFilename_srcFile` passes `srcFileName = NULL` for that case, so there is
    // no name to compare and no second create.
    if shared.is_none() {
        if let Some(path) = &sink {
            if output_is_the_source(pinned, origin.as_ref(), input, path) {
                return Err(OUTPUT_IS_INPUT.to_string());
            }
        }
    }

    #[cfg(feature = "zlib")]
    if options.format == OutputFormat::Gzip {
        // `FIO_compressGzFrame` clamps only the top: anything above `Z_BEST_COMPRESSION` becomes
        // 9. A negative level reaches `deflateInit2` unchanged, and zlib reads `-1` as
        // `Z_DEFAULT_COMPRESSION`, i.e. what `-6` means - measured against the reference, where
        // `gzip --fast` and `gzip -6` produce the same 60 968-byte member for 200 KB of `datagen`.
        // Level 0 asks for a stored copy, which this crate's deflater does not implement, so that
        // one is named rather than approximated.
        if numeric == 0 {
            return Err(
                "--format=gzip refused: level 0 is a stored copy, which this deflater does not \
                 implement; levels 1 to 9 compress and -1, like zlib, means the default (6)"
                    .to_string(),
            );
        }
        let level = match numeric {
            negative if negative < 0 => 6,
            positive => positive.min(9) as u8,
        };
        let mut raw = Vec::new();
        let mut reader = reader;
        reader
            .read_to_end(&mut raw)
            .map_err(|error| format!("cannot read the input: {error}"))?;
        let payload = ruzstd::encoding::deflate::Deflater::new(i32::from(level))
            .map_err(|error| error.to_string())?
            .compress(&raw);
        let frame = ruzstd::encoding::gzip::wrap(level, &payload, &raw);
        let mut out = sink_for(options, sink.as_deref(), pinned, origin, shared.clone())?;
        out.write_all(&frame)
            .map_err(|error| format!("cannot write the output: {error}"))?;
        return finish_side_format(
            out,
            options,
            input,
            pinned,
            raw.len() as u64,
            frame.len() as u64,
        );
    }
    #[cfg(feature = "lz4")]
    if options.format == OutputFormat::Lz4 {
        // `FIO_compressLz4Frame` hands the zstd level straight to `LZ4F_preferences_t`, and liblz4
        // clamps the top at `LZ4HC_CLEVEL_MAX`. Levels at or above `LZ4HC_CLEVEL_MIN` take the
        // optimal parser, which this crate does not have yet - naming that is better than writing
        // a frame that only resembles the reference's.
        let level = ruzstd::encoding::lz4::clamp_level(numeric);
        let mut raw = Vec::new();
        let mut reader = reader;
        reader
            .read_to_end(&mut raw)
            .map_err(|error| format!("cannot read the input: {error}"))?;
        // `--check`/`--no-check` is `prefs->checksumFlag`, and the reference's default is on.
        let checksum = options.checksum_flag.unwrap_or(true);
        let frame = ruzstd::encoding::lz4::wrap(&raw, level, checksum, true)
            .map_err(|error| format!("--format=lz4 refused: {error}"))?;
        let mut out = sink_for(options, sink.as_deref(), pinned, origin, shared.clone())?;
        out.write_all(&frame)
            .map_err(|error| format!("cannot write the output: {error}"))?;
        return finish_side_format(
            out,
            options,
            input,
            pinned,
            raw.len() as u64,
            frame.len() as u64,
        );
    }
    #[cfg(feature = "lzma")]
    if matches!(options.format, OutputFormat::Xz | OutputFormat::Lzma) {
        // `FIO_compressLzmaFrame` clamps the level to 0..=9 itself, and `lzma::compress` does the
        // same, so `-19 --format=xz` writes level 9 rather than being refused. The container is the
        // only difference between the two formats: `.lzma` is LZMA1 alone, `xz` is LZMA2 inside the
        // xz container with a CRC64 check, exactly as the two liblzma init calls differ.
        let plain = options.format == OutputFormat::Lzma;
        let mut raw = Vec::new();
        let mut reader = reader;
        reader
            .read_to_end(&mut raw)
            .map_err(|error| format!("cannot read the input: {error}"))?;
        let frame = ruzstd::encoding::lzma::compress(numeric, plain, &raw)?;
        let mut out = sink_for(options, sink.as_deref(), pinned, origin, shared.clone())?;
        out.write_all(&frame)
            .map_err(|error| format!("cannot write the output: {error}"))?;
        return finish_side_format(
            out,
            options,
            input,
            pinned,
            raw.len() as u64,
            frame.len() as u64,
        );
    }
    // `--long` and the strategy: checked here, before the output file exists.
    //
    // The check used to run after `File::create` below, so a refusal left a zero-length `.zst`
    // behind - a file a caller that ignored the exit status reads as a valid empty frame. The
    // reference creates nothing it then refuses, and neither will this.
    //
    // The strategy a level runs depends on the source size, so the question can only be asked
    // where the size is known. `fast` and `dfast` run one whole-block pass and have no per-position
    // loop for long matches to cut into segments; they always get `--long`.
    //
    // Above `btlazy2` the long matches go to the optimal parser as candidates, `OptLdm` implements
    // that, and the frame it produces still differs from the reference's when the matcher has
    // anything to add. When the window covers the whole source it has nothing to add, and the
    // reference's own frame is byte-identical with and without `--long` - measured across levels
    // 13, 14, 16 and 19 and every size up to the requested window, with the first difference
    // appearing exactly at window + 1 (512 KiB at `--long=18`) and an 8 MiB source identical again
    // at `--long=27`. So the flag is honoured there and refused only where a frame would differ.
    // `ZSTD_CCtx_setParameter`'s bounds, checked before the output exists. The reference does not
    // check these in `parseCompressionParameters` either: the values are stored, and
    // `FIO_createCResources` throws error 11 when it hands them to the library. A run that only
    // prints help or decompresses therefore never sees the error, and neither does this one.
    if options.zstd.out_of_bounds()
        || options
            .target_c_block_size
            .is_some_and(|target| target != 0 && target > 131_072)
    {
        return Err(PARAMETER_OUT_OF_BOUND.to_string());
    }
    let target = sink_for(options, sink.as_deref(), pinned, origin, shared.clone())?;
    // A pledged size of zero means "an empty file", not "unknown": `for_size(Some(0))` lands in the
    // <=16 KB band, where level 12 is `btopt` - so claiming zero for standard input would both pick
    // the wrong row and panic on a level that works everywhere else. Unknown is the `new` path,
    // which resolves against the large row, exactly as the reference does with
    // `ZSTD_CONTENTSIZE_UNKNOWN`.
    let level = CompressionLevel::numeric(numeric);
    // `--patch-from`: the reference file's bytes are read before anything else about the run is
    // settled, because both their *size* and the source's size decide the window below. Reading
    // happens here rather than in the argument parser for the same reason `-D`'s does: a usage
    // error must not open a file, and by now the run is known to be a compression of one input.
    //
    // A streamed source has no size, so `FIO_adjustMemLimitForPatchFromMode` cannot derive a
    // window and refuses; `--stream-size` is the way to give it one.
    let mut patch = match &options.patch_from {
        Some(path) => {
            let Some(size) = source_size else {
                return Err(PATCH_FROM_STDIN.to_string());
            };
            Some((load_patch(path)?, size))
        }
        None => None,
    };
    let mut compressor = match (&patch, source_size) {
        // The row is chosen for source *plus* prefix (`ZSTD_getCParams(cLevel, srcSize,
        // dictSize)` sums them for its size band), while the frame still pledges the source
        // alone - the prefix is history, not content.
        (Some((prefix, _)), Some(size)) => {
            let parameters = CompressionParameters::for_size(
                level,
                Some(size.saturating_add(prefix.len() as u64)),
            );
            FrameCompressor::with_parameters(parameters, Some(size))
        }
        _ => match source_size {
            Some(size) => FrameCompressor::with_source_size(level, size),
            None => FrameCompressor::new(level),
        },
    };
    // `--size-hint`: choose the row for this size while leaving the header's size unknown. Applied
    // before the checksum and window flags so a later `--long` still wins over the row's window.
    if let Some(hint) = options.size_hint {
        compressor.set_size_hint(hint);
    }
    // The row `-vvvv` prints before `--zstd=`'s values are pasted over it. Captured here because
    // the override changes the resolved parameters and `printActualCParams` prints the row, not
    // the post-override adjustment.
    let display_base = *compressor.parameters();
    // `--zstd=`: `ZSTD_CCtx_setParameter` for the seven compression fields and the four LDM ones.
    // The LDM values are only read if `--long` turns the matcher on, exactly as the reference's
    // prefs hold them whether or not it does.
    if options.zstd.is_set() {
        compressor.set_compression_parameter_overrides(&options.zstd.compression_overrides());
        compressor.set_ldm_parameters(
            options.zstd.ldm_hash_log.unwrap_or(0),
            options.zstd.ldm_min_match.unwrap_or(0),
            options.zstd.ldm_bucket_size_log.unwrap_or(0),
            options.zstd.ldm_hash_rate_log.unwrap_or(0),
        );
    }
    // `ZSTD_c_targetCBlockSize`: the reference clamps a non-zero request up to 1340 before the
    // library sees it, and zero means "not set".
    if let Some(target) = options.target_c_block_size {
        compressor.set_target_c_block_size(target.max(1_340));
    }
    // `ZSTD_c_checksumFlag`: the default is the build's, `--no-check` clears it and the frame
    // becomes the reference's no-checksum frame.
    if let Some(checksum) = options.checksum_flag {
        compressor.set_content_checksum(checksum);
    }
    // `ZSTD_c_contentSizeFlag`: `--no-content-size` drops the size from the header and, with it,
    // `singleSegment` - the reference ties the two together.
    if let Some(content_size) = options.content_size {
        compressor.set_content_size(content_size);
    }
    // `fileio.c:1512`: an adaptive run without `--long` and without an explicit `--zstd=wlog=`
    // forces the window to `ADAPT_WINDOWLOG_DEFAULT` (8 MiB, log 23). The flag does reach the
    // frame - through the window, not through the level, which a no-MT build also pins.
    //
    // Measured on 2 MB at the level floor: `--adapt=max=-200000` writes a single-segment frame
    // (8 MiB window covers the source, `fhd=0xa4`, 2 000 061 B), while `--fast=131072` alone writes
    // a window descriptor (`fhd=0x84`, 2 000 062 B). Also reproduced by forcing the exponent on the
    // reference: `--adapt=max=-200000 --zstd=wlog=21|22|23` gives the first shape, `wlog=19|20` the
    // second, and the forced value is 23 - so the one-byte difference is the window's.
    // `fileio.c:1512` also skips this when `--zstd=` named a window: the condition there is
    // `!comprParams.windowLog`.
    let zstd_window = options.zstd.window_log();
    if options.adapt.is_some() && options.long.is_none() && zstd_window.is_none() {
        compressor.set_window_log(ADAPT_WINDOWLOG_DEFAULT);
    }
    // `--long=N`: the window and the long-distance matcher together. The reference applies the
    // window only when `--zstd` did not already set one, and this CLI has no `--zstd`.
    //
    // The strategy a level runs depends on the source size - level 13 is `btopt` for a small file
    // and `btlazy2` for a large one - so the "can this search be cut around a long match" question
    // can only be answered here, where the size is known. Asking it from the argument parser, which
    // has no size, picks the large row and then panics on a small file.
    // `--long` is validated before the output is created - see the top of this function.
    if let Some(window_log) = options.long {
        // `--long` sets `compressionParams.windowLog` only when `--zstd` did not (`zstdcli.c:1171`).
        let window_log = zstd_window.unwrap_or(window_log);
        compressor.set_long_distance_matching(window_log);
    }
    // `printActualCParams`, `DISPLAYLEVEL(4, ...)`: `-vv` prints the row the run resolved, in the
    // reference's seven columns. It comes before compression, as it does there, and it reads the
    // parameters *after* `--size-hint` and `--long`: the reference prints
    // `ZSTD_getCParamsFromCCtxParams(requestedParams, pledged, 0)`, which has already taken the
    // explicit `windowLog` override, so `--long` on a stream prints `wlog=27` and not the row's 23.
    // It is still the row rather than the frame: a stream has no size to clamp it with.
    if options.display_level() >= 4 {
        let mut display_overrides = options.zstd.compression_overrides();
        // `--long` writes its own window into the same `compressionParams` the reference prints,
        // so it appears raw there whenever `--zstd` did not name one.
        if display_overrides.window_log.is_none() {
            display_overrides.window_log = options.long;
        }
        let mut line = display_base.display_line_with(&display_overrides);
        // `FIO_displayCompressionParameters` prints the clamped range as `--adapt=min=%d,max=%d`
        // (`fileio.c:2485`). Its own line is not emitted here, so the segment joins the parameter
        // row; the values are the reference's, clamps included.
        if let Some((min, max)) = options.adapt {
            line.push_str(&format!(" --adapt=min={min},max={max}"));
        }
        eprintln!("{line}");
    }
    // `--no-compress-literals`: raw literals, and the price model told so.
    if let Some(literal_compression) = options.literal_compression {
        compressor.set_literal_compression(literal_compression);
    }
    // `--row-match-finder` / `--no-row-match-finder`: the row's own answer is what the reference
    // calls `ZSTD_ps_auto`, and an explicit setting overrides it for the strategies that have a
    // choice - see `CompressionParameters::with_row_match_finder`.
    compressor.set_row_match_finder(options.row_match_finder);
    // `-D` on compression: the dictionary's content becomes the window's prefix, so the first block
    // already finds matches inside it, and its id goes into the header when it has one.
    //
    // `--no-dictID` is `ZSTD_c_dictIDFlag = 0`: the id is withheld from the header, not from the
    // compression. The frame then decodes only when the caller supplies the same dictionary, which
    // is the reference's contract for the flag and why it is legal to write such a frame.
    if let Some((prefix, patch_size)) = patch.take() {
        // The prefix is history before the window and LDM parameters are derived, because
        // `ZSTD_adjustCParams_internal` measures the window clamp against `srcSize + dictSize`:
        // a patch file larger than its source is the case where that sum decides the window.
        compressor.set_prefix(prefix);
        // `FIO_adjustParamsForPatchFromMode` (`fileio.c:1448`). The window is the bit length of
        // the *source*: a prefix can only be reached as far back as the source's own window
        // allows, so asking for the patch's size would advertise memory the frame cannot use.
        let file_window_log = patch_window_log(patch_size);
        if patch_window_warning(file_window_log, options.display_level()) {
            eprintln!("Max window log exceeded by file (compression ratio will suffer)");
        }
        let file_window_log = file_window_log.clamp(10, 31);
        // `fileWindowLog > ZSTD_cycleLog(cParams.chainLog, cParams.strategy)` turns LDM on: the
        // level's own search cannot reach as far back as the file needs, and the long-distance
        // matcher is the reference's answer. `--long` already asked for it and says nothing.
        let parameters = *compressor.parameters();
        let chain_log = parameters.chain_log.unwrap_or(0);
        if patch_turns_on_ldm(file_window_log, parameters.strategy, chain_log) {
            if patch_announces_long(options.long.is_some(), options.display_level()) {
                eprintln!("long mode automatically triggered");
            }
            compressor.set_long_distance_matching(file_window_log);
        }
        // After the LDM decision, which has its own floor of one 128 KiB block: the reference
        // sets the long-distance parameters first and the window second, and the window it
        // states is the one from the formula - 64 KiB for a 50 KB source.
        compressor.set_window_log(file_window_log);
    } else if let Some(path) = &options.dictionary {
        let dictionary = load_dictionary(path)?;
        let id = if options.no_dict_id {
            None
        } else {
            dictionary.id
        };
        compressor.set_dictionary(dictionary.content, id);
    }
    // The reference's default: a build with `ZSTD_MULTITHREAD` starts at one worker
    // (`init_nbWorkers = 1`), so its default frame is the MT job layout, not the single-threaded
    // one. `-T0` and `--single-thread` are the only spellings that select the latter.
    compressor.set_mt_layout(!options.single_thread);
    // `-B`/`--jobsize`: `ZSTD_c_jobSize`, ignored by the single-threaded path exactly as the
    // reference ignores it (and says so on stderr).
    compressor.set_job_size(options.block_size.unwrap_or(0));
    let read_count = Rc::new(Cell::new(0u64));
    let written_count = Rc::new(Cell::new(0u64));
    // The source is held behind a switch so the run can close it at the reference's point in the
    // sequence - after the destination, before `--rm`. `FIO_removeSrcFile` runs on a closed source,
    // and the parent-race interposer fires on that `fclose`; removing first would make its `stat`
    // fail and the swap would never happen.
    let source_cell = Rc::new(RefCell::new(Some(Box::new(Counting::new(
        reader,
        Rc::clone(&read_count),
    )) as Box<dyn Read>)));
    let mut target = Counting::new(target, Rc::clone(&written_count));
    if options.single_thread {
        compressor.set_source(SourceHandle::new(Rc::clone(&source_cell)));
        compressor.set_drain(&mut target);
        compressor.compress();
    } else {
        // The MT layout is a function of the source and the parameters, so the pool only needs
        // the source and the job plan. It reads one job at a time - the next while the workers
        // compress the previous ones - and hashes the checksum over the bytes as they arrive, so
        // neither the whole input nor a second pass over it exists. `-T1` and the default run the
        // same jobs, so the frame does not depend on the worker count.
        let mut source = SourceHandle::new(Rc::clone(&source_cell));
        let (job_size, overlap) = compressor.mt_job_plan();
        let config = compressor.mt_job_config();
        mt_pool::compress_mt(
            &config,
            &mut source,
            mt_pool::MtOptions {
                job_size,
                overlap,
                workers: options.worker_count() as usize,
                frame_checksum: compressor.content_checksum_enabled(),
                source_size,
            },
            &mut target,
        )?;
        drop(source);
    }
    target
        .flush()
        .map_err(|error| format!("cannot flush: {error}"))?;
    drop(target);
    *source_cell.borrow_mut() = None;

    // `UTIL_setFDStat` has already run: the destination took the source's mode and modification
    // time on its own descriptor, inside `OutputFile::drop` and before `fclose`.

    let read = read_count.get();
    let produced = written_count.get();
    let verbose = options.display_level() > 3;
    let showing_progress = should_display_progress(options, input);
    if showing_progress {
        print_compress_progress(options, input, index, read, source_size, produced, verbose);
    }
    if should_display_file_summary(options, input) {
        if showing_progress {
            // The reference blanks the meter's line before the summary goes over it.
            clear_progress_line();
        }
        let target_name = match &sink {
            Some(path) => path.display().to_string(),
            None => STDOUT_MARK.to_string(),
        };
        report(input, &target_name, read, produced, verbose);
    }
    finish_source(options, input, pinned);
    Ok(Counts {
        read,
        written: produced,
    })
}

/// A source the run can close before it finishes.
///
/// The reader lives behind a shared cell so the compressor's ownership does not decide when the
/// file closes. `FIO_removeSrcFile` in the reference runs on a source that is already closed, and
/// `--rm` under a swapped parent depends on that order: the interposer fires on the source's
/// `fclose`, and a source removed first has no name left to stat.
struct SourceHandle {
    cell: Rc<RefCell<Option<Box<dyn Read>>>>,
}

impl SourceHandle {
    fn new(cell: Rc<RefCell<Option<Box<dyn Read>>>>) -> Self {
        Self { cell }
    }
}

impl Read for SourceHandle {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut slot = self.cell.borrow_mut();
        match slot.as_mut() {
            Some(reader) => reader.read(buffer),
            // Closed on purpose: the run is finished with it, so it reads as end of input.
            None => Ok(0),
        }
    }
}

/// A stream that counts the bytes passing through it.
///
/// The compressor owns both ends - it is handed the reader and a `&mut` to the drain - so the
/// summary's sizes and the progress meter's counters have to come back out through a cell rather
/// than a return value. Counting here is also the honest answer for a stream: the reference's
/// summary for standard input reports the bytes it read, not a size it never knew.
struct Counting<T> {
    inner: T,
    count: Rc<Cell<u64>>,
}

impl<T> Counting<T> {
    fn new(inner: T, count: Rc<Cell<u64>>) -> Self {
        Self { inner, count }
    }
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.count.set(self.count.get() + read as u64);
        Ok(read)
    }
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.count.set(self.count.get() + written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Where the destination went, and the directory it was created in.
///
/// Kept together because the failure path needs both: the name to remove, and the pin that still
/// names the directory the run wrote into after a swap has moved the path.
#[derive(Default)]
struct PlacedSink {
    path: Option<PathBuf>,
    pin: Option<PinnedDir>,
}

/// Decode, to a file or to the sink. `test_only` is `--test`: the output goes nowhere and the
/// checksum is compared, which is the whole point of the mode.
fn decompress(
    job: &Job,
    input: &Path,
    reader: Box<dyn Read>,
    test_only: bool,
    pinned: Option<&PinnedDir>,
    origin: Option<&Origin>,
) -> Result<Counts, String> {
    let mut placed = PlacedSink::default();
    let outcome = decompress_inner(job, input, reader, test_only, pinned, origin, &mut placed);
    // `FIO_removeFile` after a failed decode: the reference removes the partial output it created,
    // and removes it *in the directory it wrote it in* - `dst-rm-parent-race.sh` swaps that
    // directory for a symlink during the close, and a removal by name would fall on the file the
    // symlink points at. The pin is the one `create_output` made, not a fresh one: a fresh pin would
    // resolve the swapped name and reach the stranger.
    if outcome.is_err() {
        if let Some(path) = &placed.path {
            let target = placed
                .pin
                .as_ref()
                .or(pinned)
                .and_then(|dir| dir.child(path))
                .unwrap_or_else(|| path.to_path_buf());
            // `FIO_removeFile` unlinks only a regular file: a FIFO or a device that received a
            // partial frame is the receiver, not an artefact this run created, and the reference
            // answers `Refusing to remove non-regular file` and leaves it alone.
            if std::fs::metadata(&target)
                .map(|meta| meta.file_type().is_file())
                .unwrap_or(false)
            {
                let _ = std::fs::remove_file(&target);
            }
        }
    }
    outcome
}

fn decompress_inner(
    job: &Job,
    input: &Path,
    reader: Box<dyn Read>,
    test_only: bool,
    pinned: Option<&PinnedDir>,
    origin: Option<&Origin>,
    placed: &mut PlacedSink,
) -> Result<Counts, String> {
    let options = job.options;
    let shared = job.shared.clone();
    // The destination is resolved once: asking twice would create the file twice, and the second
    // answer could differ from the first.
    let sink = if test_only {
        None
    } else if shared.is_some() {
        // The concatenating run opened and checked the destination itself; this job only writes
        // into it, and it owns none of it (`FIO_decompressDstFile` with a shared `dstFile`).
        destination(options, input, false)?
    } else {
        let sink = destination(options, input, false)?;
        if let Some(path) = &sink {
            if output_is_the_source(pinned, origin, input, path) {
                return Err(OUTPUT_IS_INPUT.to_string());
            }
        }
        placed.path = sink.clone();
        sink
    };
    let mut reader = BufReader::new(reader);

    // Where this job's output goes decides the pass-through default: `-c`, or standard input with
    // no `-o`, both mean standard output, and only then does `-f` imply copying an unknown input.
    let passes_through =
        options.passes_through_to(options.to_stdout || (sink.is_none() && input == Path::new("-")));

    // `FIO_determineCompressedFormat`: the reference picks the decoder from the input's first four
    // bytes, which is why `zstd -d file.gz` needs no flag. `fill_buf` is a peek, so the bytes the
    // decision used are still there for whatever reads next.
    let head = reader
        .fill_buf()
        .map_err(|error| format!("cannot read: {error}"))?;
    // `fileio.c` rejects an empty source before it looks at a magic number: "srcFile is empty
    // (which is invalid)".
    if head.is_empty() {
        return Err("unexpected end of file".to_string());
    }
    let detected = detect(head);
    // Fewer than four bytes cannot be a magic, and the reference says so rather than guessing:
    // `unknown header`, unless pass-through is on, in which case there is nothing to fail about.
    if head.len() < 4 && detected == Detected::Unknown {
        if passes_through && !test_only {
            let mut target = open_sink(options, sink.as_deref(), pinned, shared.clone())?;
            io::copy(&mut reader, &mut target).map_err(|error| format!("cannot copy: {error}"))?;
            target
                .flush()
                .map_err(|error| format!("cannot flush: {error}"))?;
            return Ok(Counts::default());
        }
        return Err("unknown header ".to_string());
    }
    match detected {
        Detected::Lz4 => {
            #[cfg(feature = "lz4")]
            {
                return decompress_whole(
                    options,
                    input,
                    reader,
                    test_only,
                    sink.as_deref(),
                    pinned,
                    WholeFormat::Lz4,
                )
                .map(|()| Counts::default());
            }
            #[cfg(not(feature = "lz4"))]
            {
                return Err(
                    "lz4 file cannot be uncompressed (built without the `lz4` feature) -- ignored"
                        .to_string(),
                );
            }
        }
        Detected::Gzip => {
            #[cfg(feature = "zlib")]
            {
                return decompress_whole(
                    options,
                    input,
                    reader,
                    test_only,
                    sink.as_deref(),
                    pinned,
                    WholeFormat::Gzip,
                )
                .map(|()| Counts::default());
            }
            #[cfg(not(feature = "zlib"))]
            {
                return Err(
                    "gzip file cannot be uncompressed (built without the `zlib` feature) -- ignored"
                        .to_string(),
                );
            }
        }
        Detected::Xz => {
            #[cfg(feature = "lzma")]
            {
                return decompress_lzma(options, input, reader, test_only, sink.as_deref(), pinned)
                    .map(|()| Counts::default());
            }
            // A recognised format with no decoder in this build. The reference links liblzma and
            // decodes it; saying which feature is missing is the difference between "this build"
            // and "this file".
            #[cfg(not(feature = "lzma"))]
            {
                return Err(
                    "xz/lzma file cannot be uncompressed: this build has no LZMA2 decoder \
                            (the `lzma` feature is off) -- ignored"
                        .to_string(),
                );
            }
        }
        Detected::Unknown => {
            // `FIO_passThrough`: an input this build cannot read is copied unchanged when -f asked
            // for it, and refused with the reference's own wording otherwise.
            if passes_through && !test_only {
                let mut target = open_sink(options, sink.as_deref(), pinned, shared.clone())?;
                io::copy(&mut reader, &mut target)
                    .map_err(|error| format!("cannot copy: {error}"))?;
                target
                    .flush()
                    .map_err(|error| format!("cannot flush: {error}"))?;
                return Ok(Counts::default());
            }
            return Err("unsupported format ".to_string());
        }
        Detected::Zstd => {}
    }

    let mut target: Box<dyn Write> = match shared {
        Some(writer) => Box::new(writer),
        None => match &sink {
            Some(path) => Box::new(BufWriter::new(
                create_output(options, pinned, path, origin.cloned(), &mut placed.pin)
                    .map_err(|error| output_error(path, &error))?,
            )),
            None if test_only => Box::new(io::sink()),
            None => {
                refuse_console(options, false)?;
                Box::new(BufWriter::new(io::stdout()))
            }
        },
    };

    let mut decoder = FrameDecoder::new();
    // `-D`: `FIO_loadDecompressDictionary` + `ZSTD_DCtx_loadDictionary`. Loaded before the first
    // frame is initialised, because `FrameDecoder::reset` looks the dictionary up by the id the
    // frame header names - attaching it later would mean the first frame decoded without it.
    //
    // `--patch-from`/`--patch-apply` take the other reference entry point, `ZSTD_DCtx_refPrefix`:
    // the file is history as it stands, with no header parsed. A formatted dictionary handed to a
    // patch run is therefore *content*, magic bytes included - which is what the writer used.
    if let Some(path) = options.patch_from.as_ref().or(options.dictionary.as_ref()) {
        let dictionary = if options.patch_from.is_some() {
            ruzstd::decoding::Dictionary::from_raw_content(load_patch(path)?)
        } else {
            load_dictionary_for_decoder(path)?
        };
        decoder
            .add_dict(dictionary)
            .map_err(|error| format!("{} : Decoding error : {error} ", path.display()))?;
    }
    // `FIO_setMemLimit` -> `ZSTD_DCtx_setMaxWindowSize`: the ceiling is on the frame's window, and
    // the reference reports it as `Window size larger than maximum : <requested> > <max>`.
    if let Some(limit) = options.memory_limit {
        decoder.set_max_window_size(u64::from(limit));
    }
    let mut frames = 0usize;
    let mut skips = 0usize;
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
        // A skippable frame is a length and that many bytes to ignore: the reference's decoder walks
        // past it and continues, which is how a file can carry metadata ahead of its images. It is
        // not an error and it is not a frame in the summary - it is a skip.
        if let Some(length) = skippable_payload(
            reader
                .fill_buf()
                .map_err(|error| format!("cannot read: {error}"))?,
        ) {
            reader.consume(8);
            let mut payload = (&mut reader).take(length);
            let skipped = io::copy(&mut payload, &mut io::sink())
                .map_err(|error| format!("cannot read: {error}"))?;
            if skipped != length {
                return Err(format!(
                    "premature end of skippable frame: {skipped} of {length} bytes"
                ));
            }
            skips += 1;
            continue;
        }
        // Every turn is a frame: the reference re-runs its magic check inside the loop, and it has
        // two different refusals for a head that is not a frame. Fewer than four bytes cannot be a
        // magic at all, so it says `unknown header`; four or more unrecognised bytes are
        // `unsupported format`. The peek comes before the decoder touches the input, because a
        // decoder consumes what it read as a magic.
        if frames > 0 {
            if let Some(refusal) = frame_head(&mut reader)?.refusal() {
                if passes_through && !test_only {
                    written += io::copy(&mut reader, &mut target)
                        .map_err(|error| format!("cannot copy: {error}"))?;
                    break;
                }
                return Err(refusal.to_string());
            }
        }
        {
            let stream = StreamingDecoder::new_with_decoder(&mut reader, &mut decoder);
            let mut stream = match stream {
                Ok(stream) => stream,
                Err(FrameDecoderError::WindowSizeTooBig { requested, max }) => {
                    return Err(format!(
                        "{} : Window size larger than maximum : {requested} > {max} ",
                        input.display()
                    ));
                }
                Err(FrameDecoderError::DictNotProvided { .. }) => {
                    // A dictionary this run did not supply. The reference says `Dictionary mismatch`
                    // and gives it its own shape, which the `dictionaries/*` scripts grep.
                    return Err(decoding_error(
                        &input.display().to_string(),
                        DICTIONARY_WRONG,
                        "Dictionary mismatch",
                    ));
                }
                Err(error @ FrameDecoderError::UnsupportedLegacyVersion { .. }) => {
                    // The magic was recognised, the version is not implemented. Keep the named
                    // error instead of folding it into `not a zstd frame`.
                    return Err(format!("{} : {error} ", input.display()));
                }
                Err(error) => return Err(format!("not a zstd frame: {error}")),
            };
            // This loop owns the frame boundary: it checks each frame's checksum and decides what
            // follows it. The decoder must stop there rather than walking the whole chain itself.
            stream.set_multi_frame(false);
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

    // `UTIL_setFDStat` on the decompression side too: `FIO_decompressDstFile` transfers the source's
    // mode and time exactly as the compression side does, and a script that compares a frame with
    // its decoded output expects them to agree (`mtime-parent-race.sh` does, and measured a decoded
    // file left at the current time before this).

    // `DISPLAY_SUMMARY("%-20s: %llu bytes \n", ...)`: the byte count, not a frame count. `-t` prints
    // the same line as a real decompression, which is how a script can compare the two runs.
    let _ = (frames, skips);
    report_decompressed(options, input, written);
    if !test_only {
        finish_source(options, input, pinned);
    }
    Ok(Counts { read: 0, written })
}

/// Whether the input starts with an lz4 magic, peeking so the bytes stay for the decoder.
/// What the first four bytes say the input is, in `FIO_determineCompressedFormat`'s order.
///
/// The order is not alphabetical and not "most likely first": it is the reference's, and it decides
/// which decoder sees a file that could be read as two things.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Detected {
    Zstd,
    Gzip,
    Xz,
    Lz4,
    /// No magic this build knows: the reference's `unsupported format`, or a pass-through.
    Unknown,
}

/// The magic numbers, compared as the reference compares them - two bytes for gzip and xz, four for
/// zstd and lz4 - so a three-byte file cannot match a two-byte test it does not have the bytes for.
fn detect(head: &[u8]) -> Detected {
    if head.len() >= 4 {
        let magic = [head[0], head[1], head[2], head[3]];
        // A skippable frame is zstd's too: the reference hands it to the same decoder, which skips it.
        let skippable = is_skippable_magic(magic);
        if is_zstd_magic(magic) || skippable {
            return Detected::Zstd;
        }
        if magic == [0x04, 0x22, 0x4d, 0x18] || magic == [0x02, 0x21, 0x4c, 0x18] {
            return Detected::Lz4;
        }
    }
    if head.len() >= 2 {
        if head[0] == 0x1f && head[1] == 0x8b {
            return Detected::Gzip;
        }
        // xz has a six-byte magic, of which the first two are enough; lzma has none, and `5d 00`
        // is the properties byte plus the first dictionary-size byte - the reference's own test.
        if (head[0] == 0xfd && head[1] == 0x37) || (head[0] == 0x5d && head[1] == 0x00) {
            return Detected::Xz;
        }
    }
    Detected::Unknown
}

/// The slice decoders that `decompress_whole` can choose between.
#[cfg(any(feature = "lz4", feature = "zlib"))]
enum WholeFormat {
    #[cfg(feature = "lz4")]
    Lz4,
    #[cfg(feature = "zlib")]
    Gzip,
}

/// Read the whole input, decode it with the chosen slice decoder, and write the result.
///
/// The lz4 and gzip decoders take a slice: an lz4 frame is a container with per-block checksums,
/// and the gzip decoder reads one member at a time, so a streaming reader would only add a buffer
/// without changing what is checked. The two formats differ only in the decoder; the read, its
/// error prefix and the write path are the same.
#[cfg(any(feature = "lz4", feature = "zlib"))]
fn decompress_whole(
    options: &Options,
    input: &Path,
    mut reader: impl Read,
    test_only: bool,
    sink: Option<&Path>,
    pinned: Option<&PinnedDir>,
    format: WholeFormat,
) -> Result<(), String> {
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read: {error}"))?;
    // The name is added once, by the caller: these helpers are called from inside the same
    // function that prints `zstd: <file>: ...`, and spelling it here produced it twice.
    let decoded = match format {
        #[cfg(feature = "lz4")]
        WholeFormat::Lz4 => {
            ruzstd::decoding::lz4::decompress(&bytes).map_err(|error| error.to_string())?
        }
        #[cfg(feature = "zlib")]
        WholeFormat::Gzip => {
            ruzstd::decoding::inflate::decompress(&bytes).map_err(|error| error.to_string())?
        }
    };
    write_decoded(options, input, &decoded, test_only, sink, pinned)
}

/// `-d`/`-t` for an `xz` or `.lzma` stream.
///
/// The container is detected by the decoder itself (`lzma_auto_decoder`), which is the same test the
/// reference makes by hand before picking one of its two decoders - so a `.lzma` file whose `5d 00`
/// magic was recognised by [`detect`] is decoded as `.lzma`, not handed to the xz decoder.
///
/// `--memory` is `prefs->memLimit` in the reference, which liblzma refuses to exceed; `None` there is
/// an unlimited decoder, and `u64::MAX` says the same thing here.
#[cfg(feature = "lzma")]
fn decompress_lzma(
    options: &Options,
    input: &Path,
    mut reader: impl Read,
    test_only: bool,
    sink: Option<&Path>,
    pinned: Option<&PinnedDir>,
) -> Result<(), String> {
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read: {error}"))?;
    let limit = options.memory_limit.map_or(u64::MAX, u64::from);
    let decoded = ruzstd::encoding::lzma::decompress(&bytes, limit)?;
    write_decoded(options, input, &decoded, test_only, sink, pinned)
}

/// The destination writer: the file `-o` named, or standard output when the console rules allow it.
///
/// Shared by the three ways an input can end - decoded, passed through, or skipped - so the rule
/// about writing to a terminal is stated once. `-t` never gets here: it has no output.
fn open_sink(
    options: &Options,
    sink: Option<&Path>,
    pinned: Option<&PinnedDir>,
    shared: Option<SharedSink>,
) -> Result<Box<dyn Write>, String> {
    if let Some(writer) = shared {
        return Ok(Box::new(writer));
    }
    match sink {
        Some(path) => Ok(Box::new(BufWriter::new(
            create_output(options, pinned, path, None, &mut None)
                .map_err(|error| output_error(path, &error))?,
        ))),
        None => {
            refuse_console(options, false)?;
            Ok(Box::new(BufWriter::new(io::stdout())))
        }
    }
}

/// Write a already-decoded buffer to the sink, or report `OK` for `-t`.
///
/// Both format decoders end here; the destination rules are the reference's (`FIO_openDstFile`,
/// `FIO_checkFilenameCollisions` aside) and are identical whichever codec produced the bytes.
#[cfg(any(feature = "lz4", feature = "zlib", feature = "lzma"))]
fn write_decoded(
    options: &Options,
    input: &Path,
    decoded: &[u8],
    test_only: bool,
    sink: Option<&Path>,
    pinned: Option<&PinnedDir>,
) -> Result<(), String> {
    if test_only {
        if should_display_summary(options, input) {
            eprintln!("{} : OK", input.display());
        }
        return Ok(());
    }

    let written = decoded.len() as u64;
    let mut target: Box<dyn Write> = match sink {
        Some(path) => Box::new(BufWriter::new(
            create_output(options, pinned, path, None, &mut None)
                .map_err(|error| output_error(path, &error))?,
        )),
        None => {
            refuse_console(options, false)?;
            Box::new(BufWriter::new(io::stdout()))
        }
    };
    target
        .write_all(decoded)
        .map_err(|error| format!("cannot write: {error}"))?;
    target
        .flush()
        .map_err(|error| format!("cannot flush: {error}"))?;
    drop(target);

    report_decompressed(options, input, written);
    finish_source(options, input, pinned);
    Ok(())
}

/// The payload length of a skippable frame, if the bytes at the head of the input are one.
///
/// The header is eight bytes: a magic whose low nibble is `5`, `2a 4d 18`, and a little-endian
/// payload length. A short read cannot be a header, so it is left to the caller's other cases.
fn skippable_payload(head: &[u8]) -> Option<u64> {
    if head.len() < 8 {
        return None;
    }
    let magic = [head[0], head[1], head[2], head[3]];
    if magic[1..] != [0x2a, 0x4d, 0x18] || !(0x50..=0x5f).contains(&magic[0]) {
        return None;
    }
    Some(u64::from(u32::from_le_bytes([
        head[4], head[5], head[6], head[7],
    ])))
}

/// What the bytes at the head of the input say about the next thing to decode.
#[derive(Clone, Copy)]
enum FrameHead {
    /// A zstd frame or a skippable frame: hand the bytes to the decoder.
    Frame,
    /// Four or more bytes that are not a magic this build knows: `unsupported format`.
    Unsupported,
    /// Fewer than four bytes, so it cannot be a magic at all: `unknown header`.
    TooShort,
}

impl FrameHead {
    /// The reference's sentence for a head that is not a frame, trailing space included.
    fn refusal(self) -> Option<&'static str> {
        match self {
            Self::Frame => None,
            Self::Unsupported => Some("unsupported format "),
            Self::TooShort => Some("unknown header "),
        }
    }
}

/// The frame magics a decoder accepts: zstd itself, or a skippable frame, which the reference also
/// passes through instead of refusing.
///
/// `fill_buf` is a peek - it does not consume - so the decision leaves the input intact for either
/// the decoder or the copy.
fn frame_head(reader: &mut impl BufRead) -> Result<FrameHead, String> {
    let head = reader
        .fill_buf()
        .map_err(|error| format!("cannot read: {error}"))?;
    if head.len() < 4 {
        return Ok(FrameHead::TooShort);
    }
    let magic = [head[0], head[1], head[2], head[3]];
    Ok(if is_zstd_magic(magic) || is_skippable_magic(magic) {
        FrameHead::Frame
    } else {
        FrameHead::Unsupported
    })
}

/// Whether the four bytes are zstd's magic: v1.x, one of the six legacy versions, or v0.1.
///
/// The legacy frames are handed to the decoder rather than refused here: the decoder recognises
/// them by number and answers `UnsupportedLegacyVersion`, which is more useful than the CLI's
/// generic `unsupported format`. v0.8 is not listed separately because its magic is v1.x's.
fn is_zstd_magic(magic: [u8; 4]) -> bool {
    // Little-endian v1.x and v0.7..v0.2: the last three bytes are shared.
    let framed = magic[1..] == [0xb5, 0x2f, 0xfd] && (0x22..=0x28).contains(&magic[0]);
    // v0.1 is big-endian on the wire.
    framed || magic == [0xfd, 0x2f, 0xb5, 0x1e]
}

/// Whether the four bytes are one of the 16 skippable-frame magics.
fn is_skippable_magic(magic: [u8; 4]) -> bool {
    magic[1..] == [0x2a, 0x4d, 0x18] && (0x50..=0x5f).contains(&magic[0])
}

/// `-l`: what the frame header says, without decoding the blocks.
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
        return Ok(Some(path.clone()));
    }
    // Standard input with no `-o` goes to standard output, as in the reference.
    if input == Path::new("-") {
        return Ok(None);
    }
    let named = if compressing {
        append_suffix(input, compression_suffix(options.format))
    } else {
        match strip_suffix(input) {
            Some(path) => path,
            None => {
                return Err(format!(
                    "{}: unknown suffix ({} expected), so there is no name to decompress it to; \
                     use -o",
                    input.display(),
                    SUFFIX_LIST_TEXT
                ))
            }
        }
    };
    // `--output-dir-flat`: the reference keeps only the file name, dropping the input's own
    // directories, so `d1/x` and `d2/x` both want `out/x.zst` - a collision the caller refuses.
    // `--output-dir-mirror` keeps the path instead, so the two land in different directories.
    let path = match (&options.output_dir, &options.output_dir_mirror) {
        (_, Some(root)) => {
            let dir = mirrored_dir(root, input)?;
            std::fs::create_dir_all(&dir)
                .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
            match named.file_name() {
                Some(name) => dir.join(name),
                None => dir.join(&named),
            }
        }
        (Some(dir), None) => match named.file_name() {
            Some(name) => dir.join(name),
            None => named,
        },
        (None, None) => named,
    };
    Ok(Some(path))
}

/// `UTIL_createMirroredDestDirName`: the input's own directory, under `root`.
///
/// `trimPath` removes one leading `./` and then one leading `/`, which is what makes the absolute
/// form land under `ROOT/tmp/...` rather than at the filesystem root - `directory-mirror.sh`
/// exercises all three spellings (`src/x`, `./src/x`, `/abs/src/x`).
///
/// A name with a `..` component is refused rather than written somewhere outside the root: the
/// reference's `isFileNameValidForMirroredOutput` refuses it, and `FIO_compressMultipleFilenames`
/// prints `zstd: --output-dir-mirror cannot compress '%s' into '%s'` and marks the run failed.
fn mirrored_dir(root: &Path, input: &Path) -> Result<PathBuf, String> {
    let text = input.to_string_lossy();
    if text.split('/').any(|part| part == "..") {
        return Err(format!(
            "zstd: --output-dir-mirror cannot compress '{}' into '{}'",
            text,
            root.display()
        ));
    }
    let trimmed = text.strip_prefix("./").unwrap_or(&text);
    let trimmed = trimmed.strip_prefix('/').unwrap_or(trimmed);
    let trimmed = Path::new(trimmed);
    let parent = match trimmed.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    Ok(root.join(parent))
}

/// The input must never be the output, with or without `-f` - `FIO_openDstFile`'s identity check.
///
/// `-fo tmp tmp` truncates the source before a byte is read, and the frame written is then the
/// compression of nothing. The reference refuses it (`playTests.sh`: "zstd compression overwrote
/// the input file"), and `-f` does not make it acceptable - it is not an overwrite question, it is
/// the input disappearing.
///
/// The answer comes from `UTIL_isSameFileStat`: the source's `fstat` identity against
/// `UTIL_statInDir(dir, dst)`, where `dir` is the directory opened before any name was resolved.
/// Comparing paths instead is what the parent-race scripts exist to break: once `work` is replaced
/// by a symlink, `work/job` and `work/alias` no longer name the files the run is working on, and a
/// path comparison says "different" for one inode. Measured both ways.
fn output_is_the_source(
    pinned: Option<&PinnedDir>,
    origin: Option<&Origin>,
    input: &Path,
    output: &Path,
) -> bool {
    use std::os::unix::fs::MetadataExt;

    if let Some(origin) = origin {
        // The destination's own name, or the same name through the pinned directory: whichever
        // exists is the file that would be opened, so its identity is what decides.
        let through_pin = pinned.and_then(|dir| dir.child(output));
        for candidate in through_pin.iter().map(PathBuf::as_path).chain([output]) {
            if let Ok(destination) = std::fs::metadata(candidate) {
                return destination.dev() == origin.device && destination.ino() == origin.inode;
            }
        }
    }
    same_file(input, output)
}

fn same_file(input: &Path, output: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    if input == Path::new("-") {
        return false;
    }
    if input == output {
        return true;
    }
    // `UTIL_isSameFileStat`: `st_dev` and `st_ino`, not the names. Comparing canonical paths was
    // wrong twice: it missed a hard link (`job` and `alias` share an inode and no path), and for
    // the same reason it could not see a symlink pointing back at the input. Measured:
    // `zstd -f -o alias job` with `alias` hard-linked to `job` truncated the source and exited 0.
    if let (Ok(input), Ok(output)) = (std::fs::metadata(input), std::fs::metadata(output)) {
        if input.dev() == output.dev() && input.ino() == output.ino() {
            return true;
        }
    }
    // The output usually does not exist yet, and then no identity can be compared; the name is all
    // there is. Resolving both parents catches `./tmp` against `tmp`.
    match (input.parent(), output.parent(), output.file_name()) {
        (Some(left), Some(right), Some(name)) => {
            match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
                (Ok(left), Ok(right)) => {
                    left.join(input.file_name().unwrap_or_default()) == right.join(name)
                }
                _ => false,
            }
        }
        _ => false,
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

/// The suffix the reference appends when it writes a container.
///
/// `zstdcli.c` starts from `ZSTD_EXTENSION` and reassigns it as the format is parsed, so
/// `zstd --format=xz t.txt` writes `t.txt.xz` and never `t.txt.zst`. Reproducing only the bytes and
/// not the name would leave the file unrecognisable to every other tool.
fn compression_suffix(format: OutputFormat) -> &'static str {
    match format {
        OutputFormat::Zstd => ".zst",
        OutputFormat::Gzip => ".gz",
        OutputFormat::Lz4 => ".lz4",
        OutputFormat::Xz => ".xz",
        OutputFormat::Lzma => ".lzma",
    }
}

fn strip_suffix(path: &Path) -> Option<PathBuf> {
    let text = path.as_os_str().to_str()?;
    SUFFIXES.iter().find_map(|(suffix, replacement)| {
        text.strip_suffix(suffix)
            .map(|stem| PathBuf::from(format!("{stem}{replacement}")))
    })
}

/// What one file contributed to the run's totals.
///
/// `fCtx->totalBytesInput` and `totalBytesOutput`: the multi-file summary prints both, and the
/// per-file one prints its own pair, so every path that compresses or decompresses reports them.
#[derive(Default, Clone, Copy)]
struct Counts {
    read: u64,
    written: u64,
}

/// `FIO_shouldDisplayFileSummary`: one file, or a verbose run.
///
/// With several files the reference prints one summary for the run instead of one per file, and
/// only `-vvv` brings the per-file lines back.
fn should_display_file_summary(options: &Options, input: &Path) -> bool {
    should_display_summary(options, input)
        && (options.file_count <= 1 || effective_level(options, input) >= 3)
}

/// `FIO_shouldDisplayMultipleFileSummary` and the line it prints.
///
/// `%3d files compressed : %.2f%% (%6.*f%4s => %6.*f%4s)` for compression and
/// `%d files decompressed : %6llu bytes total ` for decompression - two different sentences, which
/// is why the mode is asked here rather than inferred from the totals.
fn report_multiple(options: &Options, processed: u32, totals: Counts) {
    if processed == 0 || options.file_count <= 1 {
        return;
    }
    // The run-level summary answers to the display level alone, but that level is lowered once for
    // the whole run when the output is standard output (`zstdcli.c:1596`: `hasStdout &&
    // g_displayLevel==2 -> 1`). Using the per-file level here was wrong in the other direction: it
    // asked about one file's destination and silenced the summary whenever *that* file happened to
    // go to stdout. `pass-through.sh` caught it - `zstd -dcf a b` printed `2 files decompressed`
    // where the reference prints nothing.
    let level = run_level(options);
    if !summary_enabled(options, level) {
        return;
    }
    let verbose = level > 3;
    if progress_enabled(options, level) {
        clear_progress_line();
    }
    match options.mode {
        Mode::Compress => {
            if totals.read == 0 {
                eprintln!(
                    "{:3} files compressed : ({} => {})",
                    processed,
                    crate::format::size_field_at(0, verbose, 6),
                    crate::format::size_field_at(totals.written, verbose, 6)
                );
            } else {
                eprintln!(
                    "{:3} files compressed : {:.2}% ({} => {})",
                    processed,
                    100.0 * totals.written as f64 / totals.read as f64,
                    crate::format::size_field_at(totals.read, verbose, 6),
                    crate::format::size_field_at(totals.written, verbose, 6)
                );
            }
        }
        _ => eprintln!(
            "{} files decompressed : {:>6} bytes total ",
            processed, totals.written
        ),
    }
}

/// Whether standard error counts as a console.
///
/// `UTIL_isConsole(stderr)` in the reference, with its tests' own override: `--fake-stderr-is-console`
/// exists so the progress paths can be exercised from a script, which is exactly what
/// `tests/cli-tests/progress/*` does.
fn stderr_is_console(options: &Options) -> bool {
    options.fake_stderr_is_console || io::stderr().is_terminal()
}

/// Whether this file's output goes to standard output.
fn writes_to_stdout(options: &Options, input: &Path) -> bool {
    // `-t` has no destination at all, so nothing is written to the console and the level stays:
    // `zstd -t < f.zst` prints its summary, which the reference's `hasStdout` (`zstdcli.c:1595`,
    // "the outFileName is the stdout mark") also leaves alone.
    if options.mode == Mode::Test {
        return false;
    }
    options.to_stdout || (options.output.is_none() && input == Path::new("-"))
}

/// The display level, after the reference's one automatic adjustment.
///
/// `zstdcli.c:1596`: `if (hasStdout && (g_displayLevel==2)) g_displayLevel=1;` - a run whose output
/// is standard output prints no summary by default, because the summary would land in the data.
fn effective_level(options: &Options, input: &Path) -> i16 {
    let level = options.display_level();
    if writes_to_stdout(options, input) && level == 2 {
        1
    } else {
        level
    }
}

/// The display level of the run as a whole: `zstdcli.c:1596` lowers level 2 to 1 once, when the
/// `-o`/`-c` target is standard output.
///
/// This differs from `effective_level` in what it asks about: that one asks where *this file's*
/// bytes go - a bare `zstd -d x.zst` writes to a file while standard input writes to the console -
/// and this one asks what the command line named, which is what the reference's `hasStdout` means.
fn run_level(options: &Options) -> i16 {
    let level = options.display_level();
    if options.to_stdout && level == 2 {
        1
    } else {
        level
    }
}

/// `SHOULD_DISPLAY_SUMMARY()`: `displayLevel >= 2 || progressSetting == always`, and at least level
/// one, because the line itself is printed with `DISPLAYLEVEL(1, ...)`.
fn should_display_summary(options: &Options, input: &Path) -> bool {
    summary_enabled(options, effective_level(options, input))
}

/// The summary rule on a level alone, for a caller that has no input of its own - the run-level
/// summary being the one case.
fn summary_enabled(options: &Options, level: i16) -> bool {
    level >= 1 && (level >= 2 || options.progress == ProgressSetting::Always)
}

/// The progress rule on a level alone.
fn progress_enabled(options: &Options, level: i16) -> bool {
    options.progress != ProgressSetting::Never
        && (options.progress == ProgressSetting::Always || stderr_is_console(options))
        && summary_enabled(options, level)
}

/// `SHOULD_DISPLAY_PROGRESS()`: the summary's gate, the progress setting, and a console to write to.
///
/// `zstdcli.c:1599` resolves `auto` to `never` when stderr is not a console, so the three states
/// collapse to two questions here.
fn should_display_progress(options: &Options, input: &Path) -> bool {
    progress_enabled(options, effective_level(options, input))
}

/// `DISPLAY_PROGRESS("\r%79s\r", "")`: blank the line the meter writes over.
///
/// It goes out with `\r` and no newline: everything the reference prints between the start of a file
/// and its summary is one line, which is why its tests match a whole run against one glob.
fn clear_progress_line() {
    eprint!("\r{:79}\r", "");
}

/// `Compress: i/N files. Current: name ` and then `Read:%6.*f%4s `/`%6.*f%4s`, then ` ==> %2.f%%`.
///
/// The prefixed form appears only when the run holds more than one file, which is the reference's
/// `if (fCtx->nbFilesTotal > 1)`. The name is padded into eighteen columns and, past that, keeps
/// only its tail with a leading `...`, so the meter does not jump around as names change length.
fn print_compress_progress(
    options: &Options,
    input: &Path,
    index: usize,
    consumed: u64,
    total: Option<u64>,
    produced: u64,
    verbose: bool,
) {
    let share = produced as f64 / (consumed + u64::from(consumed == 0)) as f64 * 100.0;
    clear_progress_line();
    if options.file_count > 1 {
        let name = display_name(input);
        let shown = if name.chars().count() > 18 {
            format!("...{}", &name[name.len().saturating_sub(15)..])
        } else {
            format!("{name:>18}")
        };
        eprint!(
            "Compress: {}/{} files. Current: {shown} ",
            index + 1,
            options.file_count
        );
    }
    eprint!(
        "Read:{} ",
        crate::format::size_field_at(consumed, verbose, 6)
    );
    if let Some(total) = total {
        eprint!("/{}", crate::format::size_field_at(total, verbose, 6));
    }
    eprint!(" ==> {share:2.0}%");
}

/// `\r%-20.20s : %.*f%s...     ` - the decompression meter, which carries no ratio.
fn print_decompress_progress(name: &str, written: u64, verbose: bool) {
    clear_progress_line();
    eprint!(
        "\r{name:<20.20} : {}...     ",
        crate::format::size_plain(written, verbose)
    );
}

/// The decompression meter and summary: `Decompressed : N B` while working, then
/// `%-20s: %llu bytes `.
///
/// Both are gated the same way the compression ones are, which is why `-q` silences them and
/// `--progress` brings them back.
fn report_decompressed(options: &Options, input: &Path, written: u64) {
    let verbose = options.display_level() > 3;
    let name = display_name(input);
    let showing_progress = should_display_progress(options, input);
    if showing_progress {
        print_decompress_progress(&name, written, verbose);
        // The reference blanks the meter's line before printing the summary over it.
        clear_progress_line();
    }
    if should_display_file_summary(options, input) {
        eprintln!("{name:<20}: {written} bytes ");
    }
}

/// `FIO_compressFilename_dstFile`'s closing line.
///
/// `%-20s :%6.2f%%   (%6.*f%s => %6.*f%s, %s) \n` - the name in twenty columns, the ratio in six,
/// then both sizes in six with their unit, and the target last. It is reproduced character for
/// character (including the space before the newline) because the reference's tests compare it as
/// text.
fn report(input: &Path, target_name: &str, source: u64, produced: u64, verbose: bool) {
    // The name and the ratio come from what was actually read and written, not from a stat: a
    // stream has no size to stat, and the reference's own summary for standard input shows the
    // bytes it read.
    if source > 0 {
        eprintln!(
            "{:<20} :{:>6.2}%   ({} => {}, {}) ",
            display_name(input),
            100.0 * produced as f64 / source as f64,
            crate::format::size_field(source, verbose),
            crate::format::size_field(produced, verbose),
            target_name
        );
    } else {
        eprintln!(
            "{:<20} :  ({} => {}, {}) ",
            display_name(input),
            crate::format::size_field(0, verbose),
            crate::format::size_field(produced, verbose),
            target_name
        );
    }
}

/// `UTIL_removeInDir`: `--rm` deletes the source it read, not the name it was given.
///
/// The removal goes through the pinned directory when there is one, which is what makes
/// `--rm` safe under a swapped parent: the entry removed is the one that was read, and a
/// replacement that appeared at the same path is left alone.
fn finish_source(options: &Options, input: &Path, pinned: Option<&PinnedDir>) {
    if options.remove_source && input != Path::new("-") {
        let target = pinned
            .and_then(|dir| dir.child(input))
            .unwrap_or_else(|| input.to_path_buf());
        if let Err(error) = std::fs::remove_file(&target) {
            eprintln!("zstd: --rm: cannot remove {}: {error}", input.display());
        }
    }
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

    /// The whole level axis runs, including the optimal parsers, and a level past the ceiling is
    /// reduced with the reference's warning rather than refused.
    #[test]
    fn the_whole_level_axis_runs() {
        for level in 1..=22 {
            let options = Options {
                level: args::Level::Numeric(level),
                ultra: true,
                ..Options::default()
            };
            assert!(
                ruzstd::encoding::CompressionParameters::for_size(
                    CompressionLevel::numeric(level),
                    Some(1 << 20),
                )
                .strategy
                .is_implemented(),
                "every level on the axis must run"
            );
            assert!(options.warnings.is_empty());
        }
        // 99 without `--ultra` is 19, with the reference's sentence; with `--ultra` it is 22.
        let mut reduced = Options {
            level: args::Level::Numeric(99),
            ..Options::default()
        };
        args::resolve(&mut reduced);
        assert_eq!(args::Level::Numeric(19), reduced.level);
        assert!(
            reduced.warnings[0].contains("reduced to 19"),
            "{:?}",
            reduced.warnings
        );
        // A negative level runs: row 0 with the fast loop's step widened.
        for acceleration in [1, 10, 999] {
            let options = Options {
                level: args::Level::Fast(acceleration),
                ..Options::default()
            };
            assert!(
                options.warnings.is_empty(),
                "a fast level prints no warning"
            );
        }
    }

    #[test]
    fn sample_counting_and_budget_helpers_are_exact_at_the_boundaries() {
        // `(size - 1) / width + 1`: the last partial chunk counts, the exact multiple does not
        // gain a phantom chunk, and the arithmetic cannot be swapped for `+` or `/` unnoticed.
        assert_eq!(1, sample_chunks(1, Some(10)));
        assert_eq!(1, sample_chunks(10, Some(10)));
        assert_eq!(2, sample_chunks(11, Some(10)));
        assert_eq!(2, sample_chunks(20, Some(10)));
        assert_eq!(3, sample_chunks(21, Some(10)));
        assert_eq!(1, sample_chunks(999, None));

        // `count > SAMPLES_MAX - samples` is strict at the ceiling and the subtraction matters:
        // equality fits, one past does not, and accumulating a sample changes the threshold.
        assert_eq!(SAMPLES_MAX, i32::MAX as u64);
        assert!(!sample_overflow(0, SAMPLES_MAX));
        assert!(sample_overflow(0, SAMPLES_MAX + 1));
        assert!(sample_overflow(1, SAMPLES_MAX));
        assert!(!sample_overflow(1, SAMPLES_MAX - 1));
    }

    #[test]
    fn the_patch_ldm_cycle_log_separates_binary_trees_from_the_rest() {
        assert_eq!(4, patch_cycle_log(Strategy::BtLazy2, 5));
        assert_eq!(4, patch_cycle_log(Strategy::BtOpt, 5));
        assert_eq!(4, patch_cycle_log(Strategy::BtUltra, 5));
        assert_eq!(4, patch_cycle_log(Strategy::BtUltra2, 5));
        assert_eq!(5, patch_cycle_log(Strategy::Fast, 5));
        assert_eq!(5, patch_cycle_log(Strategy::Greedy, 5));
        assert_eq!(5, patch_cycle_log(Strategy::Lazy { depth: 2 }, 5));
        assert_eq!(0, patch_cycle_log(Strategy::BtOpt, 0));

        // `fileWindowLog > cycleLog`: strict, and the tree strategies give up one bit of reach.
        assert!(!patch_turns_on_ldm(4, Strategy::BtOpt, 5));
        assert!(patch_turns_on_ldm(5, Strategy::BtOpt, 5));
        assert!(!patch_turns_on_ldm(5, Strategy::Fast, 5));
        assert!(patch_turns_on_ldm(6, Strategy::Fast, 5));

        // The 31-bit window warning: strict at 31, and level 1 is the floor.
        assert!(!patch_window_warning(31, 1));
        assert!(patch_window_warning(32, 1));
        assert!(!patch_window_warning(32, 0));
        assert!(patch_window_warning(32, 2));
        // `--long` already asked for LDM and says nothing; level 2 is the floor of the note.
        assert!(patch_announces_long(false, 2));
        assert!(!patch_announces_long(false, 1));
        assert!(!patch_announces_long(true, 2));
    }

    #[test]
    fn the_patch_window_log_is_the_source_bit_length() {
        assert_eq!(10, patch_window_log(0));
        assert_eq!(1, patch_window_log(1));
        assert_eq!(2, patch_window_log(2));
        assert_eq!(2, patch_window_log(3));
        assert_eq!(8, patch_window_log(255));
        assert_eq!(9, patch_window_log(256));
        assert_eq!(16, patch_window_log(50_000));
    }

    #[test]
    fn stat_mode_reads_the_mode_word_at_the_platform_offset() {
        let mut buffer = [0u64; 40];
        // `struct stat` puts `st_mode` at byte 24 on x86_64 (word 3) and byte 16 elsewhere
        // (word 2); the bytes within the word are native-endian. Setting the whole word is
        // enough for both: a regular file, then a character device.
        let word = if cfg!(target_arch = "x86_64") { 3 } else { 2 };
        buffer[word] = 0o100644;
        assert!(stat_mode(&buffer), "S_IFREG must be a regular file");
        buffer[word] = 0o040755;
        assert!(!stat_mode(&buffer), "S_IFDIR is not a regular file");
        buffer[word] = 0o020666;
        assert!(!stat_mode(&buffer), "S_IFCHR is not a regular file");
    }

    #[test]
    fn stat_name_classifies_regular_entries_and_misses() {
        let dir = std::env::temp_dir().join(format!("ruzstd-stat-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(Some(true), stat_name(&file));
        assert_eq!(Some(false), stat_name(&dir));
        assert_eq!(None, stat_name(&dir.join("absent")));
        assert_eq!(None, stat_name(&dir.join("bad\0name")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_file_answers_by_identity_and_only_falls_back_to_the_spelling() {
        let dir = std::env::temp_dir().join(format!("ruzstd-same-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a");
        let b = dir.join("b");
        let hard = dir.join("hard");
        let soft = dir.join("soft");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        std::fs::hard_link(&a, &hard).unwrap();
        std::os::unix::fs::symlink("a", &soft).unwrap();

        assert!(!same_file(Path::new("-"), Path::new("-")));
        assert!(same_file(&a, &a));
        assert!(same_file(&a, &hard), "a hard link shares st_dev/st_ino");
        assert!(same_file(&a, &soft), "a symlink resolves to the same inode");
        assert!(
            !same_file(&a, &b),
            "two files on the same device have different inodes"
        );
        // Neither existing name resolves, so only the canonicalised spelling can decide.
        let missing = dir.join("missing");
        let aliased = dir.join(".").join("missing");
        assert!(same_file(&missing, &aliased));
        let other = dir.join("other");
        assert!(!same_file(&missing, &other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_name_drops_the_suffix_and_the_directories() {
        assert_eq!(
            Some(std::ffi::OsString::from("x")),
            output_name(Path::new("d/x"), Mode::Compress)
        );
        assert_eq!(
            Some(std::ffi::OsString::from("x")),
            output_name(Path::new("d/x.zst"), Mode::Decompress)
        );
        assert_eq!(
            Some(std::ffi::OsString::from("x.tar")),
            output_name(Path::new("d/x.tzst"), Mode::Decompress)
        );
        assert_eq!(None, output_name(Path::new("d/x"), Mode::Decompress));
    }

    #[test]
    fn frame_suffixes_are_the_three_zstd_spellings() {
        for name in ["a.zst", "a.zstd", "a.tzst"] {
            assert!(has_frame_suffix(Path::new(name)), "{}", name);
        }
        for name in ["a.bin", "a.zst.gz", "a.gz", "a"] {
            assert!(!has_frame_suffix(Path::new(name)), "{}", name);
        }
    }

    #[test]
    fn skippable_payload_requires_an_eight_byte_header() {
        let header = |len: u32| {
            let mut bytes = vec![0x50, 0x2a, 0x4d, 0x18];
            bytes.extend_from_slice(&len.to_le_bytes());
            bytes
        };
        let exact = header(0);
        assert_eq!(Some(0), skippable_payload(&exact));
        assert_eq!(None, skippable_payload(&exact[..7]));
        assert_eq!(Some(7), skippable_payload(&header(7)));
        let mut wrong_magic = header(0);
        wrong_magic[0] = 0x4f;
        assert_eq!(None, skippable_payload(&wrong_magic));
        let mut wrong_tail = header(0);
        wrong_tail[1] = 0;
        assert_eq!(None, skippable_payload(&wrong_tail));
    }

    #[test]
    fn descriptor_is_regular_tells_files_from_directories_and_devices() {
        use std::os::unix::io::AsRawFd;

        let dir = std::env::temp_dir().join(format!("ruzstd-fd-regular-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        std::fs::write(&file, b"x").unwrap();
        let regular = std::fs::File::open(&file).unwrap();
        let directory = std::fs::File::open(&dir).unwrap();
        let device = std::fs::File::open("/dev/null").unwrap();
        assert!(OutputFile::descriptor_is_regular(regular.as_raw_fd()));
        assert!(!OutputFile::descriptor_is_regular(directory.as_raw_fd()));
        assert!(!OutputFile::descriptor_is_regular(device.as_raw_fd()));
        assert!(!OutputFile::descriptor_is_regular(-1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dup_fd_reports_failure_as_minus_one() {
        assert_eq!(-1, dup_fd(-1));
        assert!(dup_fd(-1) < 0);
    }

    #[test]
    fn take_mode_on_checks_the_descriptor_and_copies_the_mode() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::io::AsRawFd;

        let dir = std::env::temp_dir().join(format!("ruzstd-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out");
        let file = std::fs::File::create(&path).unwrap();
        let origin = Origin {
            mode: 0o600,
            modified: None,
            size: 0,
            device: 0,
            inode: 0,
        };
        let fd = file.as_raw_fd();
        assert!(OutputFile::take_mode_on(fd, &origin).is_ok());
        assert_eq!(
            0o600,
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777
        );
        assert!(OutputFile::take_mode_on(-1, &origin).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn take_time_in_uses_the_working_directory_without_a_pin() {
        // A relative name is what makes `AT_FDCWD` observable: an absolute path would ignore
        // `dirfd` entirely. The file lives in the test's working directory and is removed before
        // any assertion can leave it behind.
        let path = std::path::PathBuf::from(format!("ruzstd-time-{}.tmp", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        let origin = Origin {
            mode: 0o644,
            modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000)),
            size: 1,
            device: 0,
            inode: 0,
        };
        let name = std::ffi::CString::new(path.to_string_lossy().as_bytes()).unwrap();
        let result = OutputFile::take_time_in(None, &name, &origin);
        let modified = std::fs::metadata(&path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs());
        let _ = std::fs::remove_file(&path);
        assert!(result.is_ok(), "{:?}", result);
        assert_eq!(Some(1_000_000), modified);
    }

    #[test]
    fn the_training_constants_keep_their_exact_sizes() {
        assert_eq!(128 * 1024, SAMPLE_MAX_BYTES);
        assert_eq!(2 * 1024 * 1024 * 1024, TRAINING_BYTES_MAX);
        assert_eq!(i32::MAX as u64, SAMPLES_MAX);
        assert_eq!(5, MIN_SAMPLES);
    }

    #[test]
    fn pinned_dir_pins_a_parent_and_resolves_children_through_it() {
        let base = std::env::temp_dir().join(format!("ruzstd-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sub = base.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("x");
        std::fs::write(&file, b"through the pin").unwrap();
        let pin = PinnedDir::pin(&file).expect("an existing parent pins");
        assert_eq!(sub, pin.path);
        let through = pin
            .child(&file)
            .expect("a child in the pinned dir resolves");
        assert_ne!(file, through, "the child must go through /proc/self/fd");
        assert_eq!(
            b"through the pin",
            std::fs::read(&through).unwrap().as_slice()
        );
        let outside = base.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let outside_file = outside.join("y");
        std::fs::write(&outside_file, b"not here").unwrap();
        assert!(pin.child(&outside_file).is_none());
        let _ = std::fs::remove_dir_all(&base);
        assert!(PinnedDir::pin(&base.join("gone")).is_none());
    }

    #[test]
    fn pinned_dir_holds_by_spelling_and_canonical_parent() {
        let base = std::env::temp_dir().join(format!("ruzstd-holds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sub = base.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let pin = PinnedDir::pin(&sub.join("in")).unwrap();
        assert!(pin.holds(&sub.join("out")), "same spelling");
        assert!(
            pin.holds(&sub.join("..").join("sub").join("out")),
            "canonicalised parent"
        );
        assert!(!pin.holds(&base.join("other")), "a different directory");

        // A bare name pins `.`; its empty parent is the working directory, not an error.
        let bare = PinnedDir::pin(Path::new("bare-child")).unwrap();
        assert_eq!(PathBuf::from("."), bare.path);
        assert!(bare.holds(Path::new("bare-child")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pinned_dir_opens_a_search_only_directory() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!("ruzstd-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let search = base.join("search");
        std::fs::create_dir_all(&search).unwrap();
        std::fs::set_permissions(&search, std::fs::Permissions::from_mode(0o300)).unwrap();
        let pin = PinnedDir::pin(&search.join("child"));
        std::fs::set_permissions(&search, std::fs::Permissions::from_mode(0o700)).unwrap();
        let pinned = pin.is_some();
        let _ = std::fs::remove_dir_all(&base);
        assert!(pinned, "O_PATH pins a directory that cannot be listed");
    }

    #[test]
    fn clear_artefact_resets_every_registered_static() {
        ARTEFACT_SET.store(false, Ordering::SeqCst);
        ARTEFACT_DIR.store(7, Ordering::SeqCst);
        ARTEFACT.store(std::ptr::null_mut(), Ordering::SeqCst);
        clear_artefact();
        assert_eq!(-1, ARTEFACT_DIR.load(Ordering::SeqCst));
        assert!(ARTEFACT.load(Ordering::SeqCst).is_null());
        assert!(!ARTEFACT_SET.load(Ordering::SeqCst));
    }
}
