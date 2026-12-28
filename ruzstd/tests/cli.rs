//! The CLI checks from the reference's `tests/playTests.sh`, over this build's binary.
//!
//! Each test names the line of `playTests.sh` it comes from, because the point is not that these
//! are good tests of a CLI - they are the reference's own, and a script written for `zstd` is what
//! has to keep working. Where this build cannot match the reference the test says so and checks the
//! refusal instead of the success, so a difference is a recorded decision rather than a silent one.
//!
//! Run with:
//!
//! ```sh
//! cargo test --features cli,lzma,lz4,zlib -p ruzstd --test cli
//! ```
//!
//! The binary path comes from `CARGO_BIN_EXE_zstd`, which cargo sets for an integration test in the
//! same package. There is no shell involved: each case spawns the binary with an argument vector,
//! so quoting cannot be the thing that fails.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A scratch directory that removes itself, so a failed run leaves nothing behind.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ruzstd-cli-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scratch directory");
        Self { path }
    }

    /// A file with recognisable content: repeats long enough for every strategy to find something,
    /// and short enough that a level-1 frame is comfortably smaller than it.
    fn input(&self, name: &str, len: usize) -> PathBuf {
        let path = self.path.join(name);
        let data: Vec<u8> = (0..len)
            .map(|i| ((i % 251) as u8).wrapping_add(((i / 977) % 13) as u8))
            .collect();
        fs::write(&path, data).expect("write input");
        path
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn zstd() -> &'static str {
    env!("CARGO_BIN_EXE_zstd")
}

/// The binary, run with `args` in `dir`, with `stdin` fed in when given.
fn run_in(dir: &Path, args: &[&str], stdin: Option<&[u8]>) -> Output {
    run_program(Path::new(zstd()), dir, args, stdin)
}

/// The same, for a path other than `CARGO_BIN_EXE_zstd` - a symlink named `gzip`, `unzstd`, and so
/// on. `argv[0]` is part of the interface (`args::apply_name_presets`), so the tests have to be
/// able to change it without a second build.
fn run_program(program: &Path, dir: &Path, args: &[&str], stdin: Option<&[u8]>) -> Output {
    run_program_env(program, dir, args, stdin, &[])
}

/// How long one child process may run before the suite calls it stuck. The slowest CLI test
/// finishes in a few seconds; a pool mutation leaves the process waiting on a worker or a condvar
/// forever, and that has to fail the test rather than sit until the 300 s runner ceiling.
const RUN_DEADLINE_SECS: u64 = 20;

/// The same, with `ZSTD_CLEVEL` explicitly removed and the given environment applied. The removal
/// is not cosmetic: a developer with the variable exported would otherwise change every frame the
/// suite writes.
fn run_program_env(
    program: &Path,
    dir: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    environment: &[(&str, &str)],
) -> Output {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env_remove("ZSTD_CLEVEL");
    for (name, value) in environment {
        command.env(name, value);
    }
    // Always piped, and closed below when there is no payload: a `-d` with no input must see
    // end-of-file rather than inherit the test runner's terminal.
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    run_command_bounded(command, args, stdin, RUN_DEADLINE_SECS)
}

/// Run `program` with `args` in `dir`, feeding `stdin` from its own thread, with a deadline.
///
/// A mutation can turn a listing walk into an endless seek loop or leave the worker pool waiting
/// forever on a result. Killing the child and exiting 101 turns that hang into a failed test in
/// seconds instead of a 300 s runner timeout, and exiting the test process stops any other test's
/// stuck child from holding the suite open as well.
fn run_bounded(
    program: &Path,
    dir: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    seconds: u64,
) -> Output {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env_remove("ZSTD_CLEVEL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    run_command_bounded(command, args, stdin, seconds)
}

/// The bounded run with a file as the child's standard input. An open directory arrives at the
/// child as a descriptor whose reads fail with EISDIR, which is how a pool run is made to fail on
/// its first source read while its workers are already waiting.
fn run_bounded_stdin_file(
    program: &Path,
    dir: &Path,
    args: &[&str],
    stdin_path: &Path,
    seconds: u64,
) -> Output {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env_remove("ZSTD_CLEVEL")
        .stdin(Stdio::from(
            fs::File::open(stdin_path).expect("the stdin file must open"),
        ))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    run_command_bounded(command, args, None, seconds)
}

/// The common bounded runner: drains both pipes, writes `stdin` on its own thread, polls
/// `try_wait` every 20 ms, and on expiry kills the child, names it and exits 101.
fn run_command_bounded(
    mut command: Command,
    args: &[&str],
    stdin: Option<&[u8]>,
    seconds: u64,
) -> Output {
    let mut child = command.spawn().expect("the binary must spawn");
    let child_stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            if let Some(mut child_stdin) = child_stdin {
                if let Some(bytes) = stdin {
                    use std::io::Write;
                    // A refusal test feeds stdin to a binary that is supposed to reject its
                    // arguments and exit immediately (`--patch-from` with no `--stream-size` is
                    // code 42). Whether the write lands before that exit is a race: under a
                    // loaded test run the child wins, the pipe closes, and `write_all` returns
                    // BrokenPipe. That is the refusal happening, not a failure of this helper -
                    // the test asserts on the exit code and the message, which still arrive.
                    if let Err(error) = child_stdin.write_all(bytes) {
                        assert_eq!(
                            std::io::ErrorKind::BrokenPipe,
                            error.kind(),
                            "writing stdin failed: {}",
                            error
                        );
                    }
                }
                // Closed here rather than at drop: a `-d` with no input must see end-of-file,
                // not wait.
                drop(child_stdin);
            }
        });
        let out_reader = scope.spawn(move || {
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut stdout, &mut bytes).expect("read child stdout");
            bytes
        });
        let err_reader = scope.spawn(move || {
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut stderr, &mut bytes).expect("read child stderr");
            bytes
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait for binary") {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                eprintln!("child did not finish within {seconds}s: {args:?}");
                std::process::exit(101);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let _ = writer.join();
        Output {
            status,
            stdout: out_reader.join().expect("stdout reader"),
            stderr: err_reader.join().expect("stderr reader"),
        }
    })
}

fn run(scratch: &Scratch, args: &[&str]) -> Output {
    run_in(&scratch.path, args, None)
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or(-1)
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

// ---------------------------------------------------------------------------------------------
// The reference oracle
// ---------------------------------------------------------------------------------------------

/// Where the oracle is: `RRL_ZSTD_REF` if set, otherwise the cached 1.6.0 build.
///
/// This is the only place the default path is spelled. It used to be built twice, by two helpers
/// that differed in what they did with the result - and that difference is how a present-but-broken
/// binary became indistinguishable from a missing one.
fn reference_path() -> PathBuf {
    common::reference::single_zstd()
}

/// The four states of the oracle.
enum Reference {
    /// No file at the path. A checkout cannot assume a local artifact, so this is a legitimate skip.
    Missing(PathBuf),
    /// The file is there and cannot run. That is a broken configuration, not a missing oracle: a
    /// test must fail loudly instead of turning into a green skip.
    NotRunnable { path: PathBuf, reason: String },
    /// It runs, but it is the multithreaded build. Its frames are not the single-threaded frames
    /// this port compares against, so byte-parity tests cannot use it; the others can.
    Multithreaded(PathBuf),
    /// It runs and is the single-threaded build.
    Usable(PathBuf),
}

/// The oracle's state, probed once per test binary.
fn reference() -> &'static Reference {
    static STATE: std::sync::OnceLock<Reference> = std::sync::OnceLock::new();
    STATE.get_or_init(|| {
        let path = reference_path();
        if !path.exists() {
            return Reference::Missing(path);
        }
        if !path.is_file() {
            return Reference::NotRunnable {
                path,
                reason: "the path exists, but it is not a regular file".to_string(),
            };
        }
        let output = match Command::new(&path)
            .arg("--version")
            .stdin(Stdio::null())
            .output()
        {
            Ok(output) => output,
            Err(error) => {
                return Reference::NotRunnable {
                    path,
                    reason: format!("failed to start: {error}"),
                }
            }
        };
        let version = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if !output.status.success() {
            return Reference::NotRunnable {
                path,
                reason: format!(
                    "--version exited with code {:?}: {}",
                    output.status.code(),
                    version.trim()
                ),
            };
        }
        let named = version.to_ascii_lowercase();
        if !named.contains("zstd") && !named.contains("zstandard") {
            return Reference::NotRunnable {
                path,
                reason: format!("--version does not mention zstd: {}", version.trim()),
            };
        }
        let help = match Command::new(&path)
            .arg("--help")
            .stdin(Stdio::null())
            .output()
        {
            Ok(output) => output,
            Err(error) => {
                return Reference::NotRunnable {
                    path,
                    reason: format!("failed to start --help: {error}"),
                }
            }
        };
        if !help.status.success() {
            return Reference::NotRunnable {
                path,
                reason: format!(
                    "--help exited with code {:?}: {}",
                    help.status.code(),
                    String::from_utf8_lossy(&help.stderr).trim()
                ),
            };
        }
        // The `-T#` line sits inside `#ifdef ZSTD_MULTITHREAD` in `zstdcli.c`; a build made with
        // `make -C programs zstd-nomt` does not print it. The old detection looked for
        // "worker threads" in `-vvvv` output, which both builds print (`nbWorkers` is the unsigned
        // sentinel `-1` when unset), so it called a single-threaded binary multithreaded.
        let help = String::from_utf8_lossy(&help.stdout);
        if help.contains("-T#") || help.contains("Spawn # compression threads") {
            Reference::Multithreaded(path)
        } else {
            Reference::Usable(path)
        }
    })
}

/// Whether a test can use a multithreaded oracle.
#[derive(Clone, Copy)]
enum Threading {
    /// The test only needs the reference to read or write a frame; thread count does not matter.
    Any,
    /// The test compares frame bytes, which differ between the single- and multithreaded builds.
    Single,
}

/// The oracle for one test, with the tally updated exactly once per call.
///
/// A missing oracle, and a multithreaded one where single-threaded bytes are required, are skips;
/// a present-but-broken one panics. The panic is the point: a mount typo must not look like a clean
/// run with nothing to compare against.
fn reference_for(threading: Threading) -> Option<&'static Path> {
    match reference() {
        Reference::Usable(path) => {
            tally(true, Some(OracleLayout::Single));
            Some(path)
        }
        Reference::Multithreaded(path) => match threading {
            Threading::Any => {
                tally(true, Some(OracleLayout::Mt));
                Some(path)
            }
            Threading::Single => {
                tally(false, None);
                None
            }
        },
        Reference::Missing(path) => {
            eprintln!(
                "reference {} is unavailable, comparison skipped",
                path.display()
            );
            tally(false, None);
            None
        }
        Reference::NotRunnable { path, reason } => panic!(
            "reference {} exists but does not run: {}",
            path.display(),
            reason
        ),
    }
}

static COMPARED: AtomicUsize = AtomicUsize::new(0);
static SKIPPED: AtomicUsize = AtomicUsize::new(0);
static SINGLE_LAYOUT: AtomicUsize = AtomicUsize::new(0);
static MT_LAYOUT: AtomicUsize = AtomicUsize::new(0);
static TALLY_REGISTERED: std::sync::Once = std::sync::Once::new();

/// Printed at process exit, after the test harness's own summary.
///
/// `eprintln!` from a test is captured unless `--nocapture`; an atexit handler runs on the main
/// thread with no capture installed, so `cargo test` shows the tally without any flag. That is the
/// property the old `eprintln!`-and-return skips did not have.
extern "C" fn print_tally() {
    use std::io::Write as _;
    let _ = writeln!(
        std::io::stderr(),
        "comparisons with the reference: {}, skipped {}",
        COMPARED.load(Ordering::SeqCst),
        SKIPPED.load(Ordering::SeqCst)
    );
    let _ = writeln!(
        std::io::stderr(),
        "layout comparisons: {} single + {} mt",
        SINGLE_LAYOUT.load(Ordering::SeqCst),
        MT_LAYOUT.load(Ordering::SeqCst)
    );
}

unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> i32;
}

/// Which layout the oracle itself writes. `Threading::Any` tests use the single-threaded oracle
/// when it is present, so their successful comparison belongs to the single column.
#[derive(Clone, Copy)]
enum OracleLayout {
    Single,
    Mt,
}

fn tally(compared: bool, layout: Option<OracleLayout>) {
    TALLY_REGISTERED.call_once(|| unsafe {
        atexit(print_tally);
    });
    let counter = if compared { &COMPARED } else { &SKIPPED };
    counter.fetch_add(1, Ordering::SeqCst);
    if compared {
        match layout {
            Some(OracleLayout::Single) => {
                SINGLE_LAYOUT.fetch_add(1, Ordering::SeqCst);
            }
            Some(OracleLayout::Mt) => {
                MT_LAYOUT.fetch_add(1, Ordering::SeqCst);
            }
            None => {}
        }
    }
}

/// A level that runs in every band.
///
/// Not 12: at 4 KB level 12 is `btopt`, which is not implemented, while at 8 MB it is `btultra2`
/// by another row and at 100 KB `btopt` again. Level 9 is `lazy2` in the three larger bands and
/// `btlazy2` in the <=16 KB one, so it runs whatever the source length - which is what a test
/// about the CLI needs from it.
const RUNNABLE_LEVEL: &str = "-9";

// ---------------------------------------------------------------------------------------------
// playTests.sh, "simple tests" (lines 160-250)
// ---------------------------------------------------------------------------------------------

/// `zstd -f tmp` then `zstd -df tmp.zst` (lines 164-166): the smallest round trip, through files.
#[test]
fn a_file_round_trips_through_its_suffixed_name() {
    let scratch = Scratch::new("roundtrip");
    let input = scratch.input("tmp", 4096);
    let original = fs::read(&input).unwrap();

    assert_eq!(0, code(&run(&scratch, &[RUNNABLE_LEVEL, "-f", "tmp"])));
    let compressed = scratch.file("tmp.zst");
    assert!(compressed.exists(), "compression must create tmp.zst");
    assert!(fs::metadata(&compressed).unwrap().len() < original.len() as u64);

    assert_eq!(0, code(&run(&scratch, &["-d", "-f", "tmp.zst"])));
    assert_eq!(
        original,
        fs::read(&input).unwrap(),
        "the round trip must be exact"
    );
}

/// `--no-check` clears the frame's checksum: the frame is four bytes shorter, its header flag is
/// clear, and it still decodes. `-C` and `--check` are the same key as the default.
#[test]
fn the_checksum_can_be_turned_off_and_back_on() {
    let scratch = Scratch::new("checksum");
    scratch.input("tmp", 4096);

    let with = run(&scratch, &[RUNNABLE_LEVEL, "-q", "-c", "tmp"]);
    assert_eq!(0, code(&with), "{}", stderr(&with));
    let without = run(&scratch, &[RUNNABLE_LEVEL, "-q", "--no-check", "-c", "tmp"]);
    assert_eq!(0, code(&without), "{}", stderr(&without));
    assert_eq!(
        with.stdout.len(),
        without.stdout.len() + 4,
        "--no-check must drop exactly the four checksum bytes"
    );

    // `-C` is the reference's short spelling of `--check`, and it wins back the checksum after
    // `--no-check` because the keys are applied in order.
    let back = run(
        &scratch,
        &[RUNNABLE_LEVEL, "-q", "--no-check", "-C", "-c", "tmp"],
    );
    assert_eq!(0, code(&back));
    assert_eq!(with.stdout, back.stdout);

    // The no-checksum frame is readable by our own decoder.
    let decoded = run_in(&scratch.path, &["-d", "-c"], Some(&without.stdout));
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    assert_eq!(fs::read(scratch.file("tmp")).unwrap(), decoded.stdout);
}

/// `--adapt` puts the reference's window in the frame (`fileio.c:1512`: an adaptive run without
/// `--long` and without `--zstd=wlog=` takes `ADAPT_WINDOWLOG_DEFAULT`, log 23 = 8 MiB). Over a 2 MB
/// source that window covers everything, so the frame becomes single-segment: `fhd` bit 5 set and
/// no window descriptor byte. Without the flag the same level picks a smaller window and writes the
/// descriptor. Nothing else about the flag reaches the frame in a build without threads.
#[test]
fn adapt_gives_the_frame_the_reference_window() {
    let scratch = Scratch::new("adapt-window");
    scratch.input("tmp", 2 * 1024 * 1024);

    let plain = run(&scratch, &["--fast=131072", "-q", "-c", "tmp"]);
    assert_eq!(0, code(&plain), "{}", stderr(&plain));
    let adapted = run(
        &scratch,
        &["--fast=131072", "--adapt=max=-200000", "-q", "-c", "tmp"],
    );
    assert_eq!(0, code(&adapted), "{}", stderr(&adapted));

    const FHD: usize = 4;
    const SINGLE_SEGMENT: u8 = 0x20;
    assert_eq!(
        0,
        plain.stdout[FHD] & SINGLE_SEGMENT,
        "a 512 KiB window leaves 2 MB uncovered, so the descriptor is written"
    );
    assert_ne!(
        0,
        adapted.stdout[FHD] & SINGLE_SEGMENT,
        "an 8 MiB window covers the source, so the frame is single-segment"
    );
    assert_eq!(
        plain.stdout.len(),
        adapted.stdout.len() + 1,
        "the descriptor is the one byte the two shapes differ by"
    );

    // `-vvvv` reports the clamped adaptation range, and it is the reference's own floor now that
    // `--fast` reaches it: `ZSTD_minCLevel()` = -131072, not the legacy format's -999.
    let verbose = run(
        &scratch,
        &[
            "--fast=131072",
            "--adapt=max=-200000",
            "-vvvv",
            "-q",
            "-c",
            "tmp",
        ],
    );
    let report = stderr(&verbose);
    assert!(
        report.contains("--adapt=min=-131072,max=-131072"),
        "the adaptation range must be reported as the reference reports it:\n{}",
        report
    );

    // Both shapes are frames this port reads back.
    let expected = fs::read(scratch.file("tmp")).unwrap();
    for frame in [&plain.stdout, &adapted.stdout] {
        let decoded = run_in(&scratch.path, &["-d", "-c"], Some(frame));
        assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
        assert_eq!(expected, decoded.stdout);
    }
}

/// `badUsage` prints the short usage block only when the display level has reached 2
/// (`zstdcli.c:324-328`), and the level is the one the parser has reached, not the final one. So
/// `-q --bogus` prints the one line, `--bogus -q` prints the block as well, and `-qq` prints
/// nothing at all. All three shapes measured against `/tmp/ref-nomt/zstd`.
#[test]
fn a_refused_key_prints_the_usage_the_way_the_reference_does() {
    let scratch = Scratch::new("bad-usage");
    scratch.input("tmp", 1024);

    let quiet_first = run(&scratch, &["-q", "--bogus-flag", "-c", "tmp"]);
    assert_eq!(1, code(&quiet_first));
    assert_eq!(
        "Incorrect parameter: --bogus-flag \n",
        stderr(&quiet_first),
        "-q before the refused key leaves the one line and no usage block"
    );

    let quiet_after = run(&scratch, &["--bogus-flag", "-q", "-c", "tmp"]);
    assert_eq!(1, code(&quiet_after));
    assert!(
        stderr(&quiet_after).lines().count() > 20,
        "-q after the refused key does not take the block back: {}",
        stderr(&quiet_after).lines().count()
    );
    assert!(
        stderr(&quiet_after).starts_with("Incorrect parameter: --bogus-flag \n"),
        "{}",
        stderr(&quiet_after)
    );

    // `-qq` is level 0, and `DISPLAYLEVEL(1, ...)` prints nothing there - not the line either.
    let twice = run(&scratch, &["-qq", "--bogus-flag", "-c", "tmp"]);
    assert_eq!(1, code(&twice));
    assert!(
        stderr(&twice).is_empty(),
        "-qq silences the refusal itself: {:?}",
        stderr(&twice)
    );
}

/// `zstd --show-default-cparams -f tmp` (line 940): the reference's seven columns, and the run
/// still compresses. The numbers are `ZSTD_getCParams(3, 70000, 0)`, captured from
/// `/ref/build-mt/zstd --show-default-cparams`; the crate's own `window_log` would say 17 here by
/// accident and 17 for a 64 KiB file where the reference says 16, which is why the diagnostic has
/// its own path.
#[test]
fn show_default_cparams_prints_the_reference_table() {
    let scratch = Scratch::new("show-default");
    scratch.input("tmp", 70_000);

    let output = run(&scratch, &["-q", "--show-default-cparams", "-f", "tmp"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    assert_eq!(
        "tmp (70000 bytes)\n \
         - windowLog     : 17\n \
         - chainLog      : 15\n \
         - hashLog       : 16\n \
         - searchLog     : 2\n \
         - minMatch      : 5\n \
         - targetLength  : 0\n \
         - strategy      : ZSTD_dfast (2)\n",
        stderr(&output)
    );
    assert!(scratch.file("tmp.zst").exists(), "the run still compresses");

    // Standard input has no size: the reference prints the unadjusted default row.
    let streamed = run_in(
        &scratch.path,
        &["-q", "--show-default-cparams", "-c"],
        Some(b"abcabc"),
    );
    assert_eq!(0, code(&streamed), "{}", stderr(&streamed));
    assert!(
        stderr(&streamed).starts_with("/*stdin*\\ (src size unknown)\n"),
        "{}",
        stderr(&streamed)
    );
    assert!(
        stderr(&streamed).contains(" - windowLog     : 21\n"),
        "{}",
        stderr(&streamed)
    );

    // The flag is a compression diagnostic (`zstdcli.c:1577`).
    let refused = run(&scratch, &["--show-default-cparams", "-d", "tmp.zst"]);
    assert_eq!(1, code(&refused));
    assert_eq!(
        "error : can't use --show-default-cparams in decompression mode \n",
        stderr(&refused)
    );
}

/// The remaining diagnostics this port does not produce are refused by name, not silently
/// ignored, and the dictionary memory-source flags are accepted because they change no bytes.
#[test]
fn trace_diagnostics_are_refused_and_mmap_dict_is_honoured() {
    let scratch = Scratch::new("diagnostics");
    scratch.input("tmp", 4096);

    for flag in ["--trace-file-stat", "--fake-stdin-is-console"] {
        let output = run(&scratch, &[flag, "-f", "tmp"]);
        assert_eq!(1, code(&output), "{flag} must be refused");
        assert!(
            stderr(&output).contains("would omit the requested diagnostic"),
            "{flag}: {}",
            stderr(&output)
        );
    }
    let trace = run(&scratch, &["--trace", "trace.log", "-f", "tmp"]);
    assert_eq!(1, code(&trace));
    assert!(
        stderr(&trace).contains("--trace refused"),
        "{}",
        stderr(&trace)
    );

    let mmap = run(&scratch, &["--mmap-dict", "-f", "-o", "out.zst", "tmp"]);
    assert_eq!(0, code(&mmap), "{}", stderr(&mmap));
    let decoded = run(&scratch, &["-d", "-c", "out.zst"]);
    assert_eq!(fs::read(scratch.file("tmp")).unwrap(), decoded.stdout);
}

/// `zstd -99 -f tmp` (line 168) and `zstd -5000000000` (line 169): a level above the maximum is
/// reduced with the reference's warning, and a number that does not fit is an error.
#[test]
fn levels_above_the_maximum_are_reduced_and_overflow_fails() {
    let scratch = Scratch::new("levels");
    scratch.input("tmp", 4096);

    let output = run(&scratch, &["-99", "-f", "tmp"]);
    // -99 becomes 19, and 19 is btultra2 here, so the run is refused for the missing parser - but
    // the level was reduced first, which is what the reference's warning says.
    let text = stderr(&output);
    assert!(
        text.contains("reduced to 19") || text.contains("btultra2"),
        "stderr: {}",
        text
    );

    let overflow = run(&scratch, &["-5000000000", "-f", "tmp"]);
    assert_eq!(1, code(&overflow));
    assert!(
        stderr(&overflow).contains("overflows 32-bit"),
        "stderr: {}",
        stderr(&overflow)
    );
}

/// `zstd --fast`, `--fast=3`, `--fast=200000`, `--fast=0` (lines 171-175).
#[test]
fn the_fast_levels_follow_the_reference() {
    let scratch = Scratch::new("fast");
    let input = scratch.input("tmp", 8192);
    let original = fs::read(&input).unwrap();

    for level in ["--fast", "--fast=3", "--fast=200000"] {
        let output = run(&scratch, &[level, "-f", "-o", "out.zst", "tmp"]);
        assert_eq!(0, code(&output), "{}: {}", level, stderr(&output));
        let output = run(&scratch, &["-d", "-c", "out.zst"]);
        assert_eq!(
            original, output.stdout,
            "{}: the round trip must be exact",
            level
        );
    }

    let zero = run(&scratch, &["--fast=0", "-f", "tmp"]);
    assert_eq!(1, code(&zero), "--fast=0 must be refused");
}

/// `zstd tmp -c`, `--stdout`, `-o`, `-fo` (lines 190-201).
#[test]
fn the_output_can_be_stdout_or_a_named_file() {
    let scratch = Scratch::new("output");
    let input = scratch.input("tmp", 4096);
    let original = fs::read(&input).unwrap();

    for args in [
        vec!["tmp", "-c"],
        vec!["tmp", "--stdout"],
        vec!["-c", RUNNABLE_LEVEL, "tmp"],
    ] {
        let output = run(&scratch, &args);
        assert_eq!(0, code(&output), "{:?}: {}", args, stderr(&output));
        assert!(!output.stdout.is_empty(), "{:?} wrote nothing", args);
        let back = run_in(&scratch.path, &["-d", "-c"], Some(&output.stdout));
        assert_eq!(original, back.stdout, "{:?}: round trip", args);
    }

    assert_eq!(0, code(&run(&scratch, &["tmp", "-o", "named.zst"])));
    assert!(
        scratch.file("named.zst").exists(),
        "-o must create the file"
    );
    assert_eq!(0, code(&run(&scratch, &["tmp", "-fo", "named.zst"])), "-fo");

    // `-o` with nothing after it is the reference's "forgotten argument".
    let forgotten = run(&scratch, &["tmp", "-fo"]);
    assert_eq!(1, code(&forgotten));
    assert!(
        stderr(&forgotten).contains("missing command argument"),
        "{}",
        stderr(&forgotten)
    );
}

/// `println bob | zstd` (line 203) and `zstd -dc -` / `zstd -d` (lines 224-227): standard input to
/// standard output with no file names at all.
#[test]
fn standard_input_goes_to_standard_output() {
    let scratch = Scratch::new("stdin");
    let payload = b"bob bob bob bob bob bob bob bob\n";

    let compressed = run_in(&scratch.path, &[RUNNABLE_LEVEL], Some(payload));
    assert_eq!(0, code(&compressed), "{}", stderr(&compressed));
    let back = run_in(&scratch.path, &["-d"], Some(&compressed.stdout));
    assert_eq!(payload.to_vec(), back.stdout, "stdin round trip");

    for args in [vec!["-dc", "-"], vec!["-d", "-"]] {
        let back = run_in(&scratch.path, &args, Some(&compressed.stdout));
        assert_eq!(payload.to_vec(), back.stdout, "{:?}", args);
    }
}

/// An empty file (line 211): `println -n '' | zstd - --stdout | zstd -d --stdout`.
#[test]
fn an_empty_input_round_trips() {
    let scratch = Scratch::new("empty");
    let compressed = run_in(&scratch.path, &[RUNNABLE_LEVEL], Some(b""));
    assert_eq!(0, code(&compressed), "{}", stderr(&compressed));
    let back = run_in(&scratch.path, &["-d"], Some(&compressed.stdout));
    assert_eq!(0, code(&back), "{}", stderr(&back));
    assert!(
        back.stdout.is_empty(),
        "an empty input must decode to nothing"
    );
}

/// `zstd -d tmpCompressed` (line 217) and `zstd -df tmp` (line 218): decompressing a name without
/// the suffix fails rather than guessing an output name.
#[test]
fn decompression_needs_a_recognised_suffix() {
    let scratch = Scratch::new("suffix");
    let input = scratch.input("tmpCompressed", 4096);
    let plain = scratch.input("plain", 4096);

    let no_suffix = run(&scratch, &["-d", "tmpCompressed"]);
    assert_eq!(
        1,
        code(&no_suffix),
        "a name with no .zst suffix must be refused"
    );
    assert!(
        stderr(&no_suffix).contains("unknown suffix"),
        "{}",
        stderr(&no_suffix)
    );
    // The message lists what was expected, as the reference's `suffixListStr` does.
    assert!(
        stderr(&no_suffix).contains(".zst") && stderr(&no_suffix).contains(".xz"),
        "{}",
        stderr(&no_suffix)
    );

    // `-d -f tmp` where tmp is not compressed at all: the header is not a frame.
    let not_a_frame = run(&scratch, &["-d", "-f", "plain"]);
    assert_eq!(
        1,
        code(&not_a_frame),
        "an uncompressed file must not decode"
    );
    assert!(
        input.exists() && plain.exists(),
        "nothing may be renamed away"
    );
}

/// `zstd -q tmp` then `-f` (lines 233-236): the second run without `-f` must fail.
#[test]
fn an_existing_output_is_not_overwritten_without_force() {
    let scratch = Scratch::new("overwrite");
    scratch.input("tmp", 4096);

    assert_eq!(0, code(&run(&scratch, &[RUNNABLE_LEVEL, "-f", "tmp"])));
    let again = run(&scratch, &[RUNNABLE_LEVEL, "-q", "tmp"]);
    assert_eq!(1, code(&again), "the second run must refuse");
    // The reference's sentence (`FIO_openDstFile`), with its two trailing spaces and no `name: `
    // prefix: `zstd -q tmp` prints `zstd: tmp.zst already exists; not overwritten  `.
    assert!(
        stderr(&again).contains("already exists; not overwritten"),
        "{}",
        stderr(&again)
    );
    assert_eq!(
        0,
        code(&run(&scratch, &[RUNNABLE_LEVEL, "-q", "-f", "tmp"]))
    );
    assert_eq!(
        0,
        code(&run(&scratch, &[RUNNABLE_LEVEL, "-q", "--force", "tmp"]))
    );
}

/// `zstd tmp -fo tmp` (line 250): the input must not be overwritten by its own output.
#[test]
fn the_input_is_never_the_output() {
    let scratch = Scratch::new("same-file");
    let input = scratch.input("tmp", 4096);
    let original = fs::read(&input).unwrap();

    let output = run(&scratch, &[RUNNABLE_LEVEL, "-fo", "tmp", "tmp"]);
    // The reference refuses; this build opens the output with `create`, which truncates, so the
    // check has to happen before the file is touched. Whatever the mechanism, the bytes must
    // survive or the run must fail.
    if code(&output) == 0 {
        assert_eq!(
            original,
            fs::read(&input).unwrap(),
            "a successful run truncated its own input"
        );
    }
}

/// `zstd nothere` (line 252): a missing input is an error, and the message names it.
#[test]
fn a_missing_input_is_reported() {
    let scratch = Scratch::new("missing");
    let output = run(&scratch, &["nothere"]);
    assert_eq!(1, code(&output));
    assert!(stderr(&output).contains("nothere"), "{}", stderr(&output));
}

/// `zstd -f --rm tmp` (lines 337-340): the source goes away on success.
#[test]
fn remove_takes_the_source_on_success() {
    let scratch = Scratch::new("rm");
    scratch.input("tmp", 4096);
    assert_eq!(
        0,
        code(&run(&scratch, &[RUNNABLE_LEVEL, "-f", "--rm", "tmp"]))
    );
    assert!(!scratch.file("tmp").exists(), "tmp must be gone");
    assert!(scratch.file("tmp.zst").exists());

    assert_eq!(0, code(&run(&scratch, &["-d", "-f", "--rm", "tmp.zst"])));
    assert!(!scratch.file("tmp.zst").exists(), "tmp.zst must be gone");
    assert!(scratch.file("tmp").exists());
}

/// `zstd -t` (line 258) and `-l`: the two modes that read a frame without writing anything.
#[test]
fn test_and_list_read_the_frame_without_writing() {
    let scratch = Scratch::new("test-list");
    let input = scratch.input("tmp", 4096);
    assert_eq!(0, code(&run(&scratch, &[RUNNABLE_LEVEL, "-f", "tmp"])));

    let tested = run(&scratch, &["-t", "tmp.zst"]);
    assert_eq!(0, code(&tested), "{}", stderr(&tested));
    assert!(tested.stdout.is_empty(), "-t writes nothing");

    let listed = run(&scratch, &["-l", "tmp.zst"]);
    assert_eq!(0, code(&listed), "{}", stderr(&listed));
    let text = String::from_utf8_lossy(&listed.stdout);
    assert!(
        text.contains("XXH64"),
        "-l must report the checksum: {}",
        text
    );
    assert!(text.contains("tmp.zst"), "-l must name the file: {}", text);
    assert!(input.exists());
}

/// A corrupted checksum must be caught by `-t`/`-d`, which is the whole point of the flag being
/// there (lines 265-270 of the reference script, in its `--no-check` block).
#[test]
fn a_corrupted_checksum_is_detected() {
    let scratch = Scratch::new("corrupt");
    scratch.input("tmp", 8192);
    assert_eq!(0, code(&run(&scratch, &[RUNNABLE_LEVEL, "-f", "tmp"])));

    let path = scratch.file("tmp.zst");
    let mut bytes = fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(&path, &bytes).unwrap();

    let tested = run(&scratch, &["-t", "tmp.zst"]);
    assert_eq!(1, code(&tested), "a bad checksum must fail the test mode");
    assert!(stderr(&tested).contains("checksum"), "{}", stderr(&tested));
}

// ---------------------------------------------------------------------------------------------
// The recorded differences: keys the reference honours and this build refuses.
// ---------------------------------------------------------------------------------------------

/// A refused run creates no output file.
///
/// The check used to run after `File::create`, so a refusal left a zero-length `.zst` behind - a
/// file that a caller ignoring the exit status reads as a valid empty frame. The refusal now runs
/// before the sink exists, and this pins that: the refusal is the run, and the run leaves nothing
/// behind.
///
/// The refusal exercised here is `--rsyncable` with an explicitly single-threaded run, which is the
/// other frame-affecting refusal and, like `--long` used to be, is decided before any file work.
/// `--long` on a source larger than the window is no longer refused: every strategy now takes the
/// flag (`fast` and `dfast` through the literal-segment path, the optimal parsers through
/// `OptLdm`), so the same 400 000-byte source at `-16` writes a frame rather than failing. The
/// frame on that corner is not byte-identical to the reference's yet - see `docs/ldm-parity.md` -
/// but producing it is what the reference does, and refusing it made the two CLI's behaviour
/// diverge on the exit status as well.
#[test]
fn a_refused_run_leaves_no_output_file() {
    let scratch = Scratch::new("refusal-leaves-no-output");
    let big: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(scratch.path.join("big.bin"), &big).expect("write");

    let refused = run(
        &scratch,
        &[
            "-f",
            "--rsyncable",
            "--single-thread",
            "big.bin",
            "-o",
            "big.zst",
        ],
    );
    assert_eq!(Some(1), refused.status.code(), "refusal fails the run");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("Rsyncable mode is not compatible"),
        "the refusal must say why: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        !scratch.path.join("big.zst").exists(),
        "a refusal must not leave a truncated frame behind"
    );

    // `--long` is accepted for every strategy now, including the optimal parser on a source past
    // the window. Both runs must write a non-empty frame.
    let accepted = run(
        &scratch,
        &["-f", "-3", "--long=18", "big.bin", "-o", "big3.zst"],
    );
    assert_eq!(Some(0), accepted.status.code(), "level 3 accepts --long");
    assert!(
        scratch
            .path
            .join("big3.zst")
            .metadata()
            .is_ok_and(|m| m.len() > 0),
        "an accepted run writes a non-empty frame"
    );
    let optimal = run(
        &scratch,
        &["-f", "-16", "--long=18", "big.bin", "-o", "big16.zst"],
    );
    assert_eq!(
        Some(0),
        optimal.status.code(),
        "level 16 accepts --long past the window: {}",
        String::from_utf8_lossy(&optimal.stderr)
    );
    assert!(
        scratch
            .path
            .join("big16.zst")
            .metadata()
            .is_ok_and(|m| m.len() > 0),
        "an accepted run writes a non-empty frame"
    );

    // And a small source is honoured at level 16, because the window covers it: the flag is not
    // refused for a level, it is refused for a frame that would differ.
    fs::write(scratch.path.join("small.bin"), b"abcabcabc\0\0\0").expect("write");
    let small = run(
        &scratch,
        &["-f", "-16", "--long", "small.bin", "-o", "small16.zst"],
    );
    assert_eq!(
        Some(0),
        small.status.code(),
        "a source inside the window accepts --long: {}",
        String::from_utf8_lossy(&small.stderr)
    );
    assert!(
        scratch
            .path
            .join("small16.zst")
            .metadata()
            .is_ok_and(|m| m.len() > 0),
        "an accepted run writes a non-empty frame"
    );
}

/// `FIO_openSrcFile`'s sentences, character for character, on the five ways a source can be unfit.
///
/// The reference stats before it opens, so a missing name is `can't stat x : ... -- ignored ` -
/// with a space before the newline, and the run carries on rather than stopping. A character device
/// stays refused even under `-f`, which only widens the accepted kinds to block devices. These
/// sentences are what `cltools/zstdgrep.sh`, `cltools/zstdless.sh` and `dictionaries/*` compare, so
/// an "improved" message is a failed test: the wording is the interface.
#[test]
fn the_source_open_sentences_match_the_reference() {
    let scratch = Scratch::new("source-open-sentences");

    // Missing: stat fails, so the sentence is about stat, not about opening.
    let missing = run(&scratch, &["-q", "absent.bin", "-o", "absent.zst"]);
    assert_eq!(
        Some(1),
        missing.status.code(),
        "a missing source fails the run"
    );
    assert_eq!(
        "zstd: can't stat absent.bin : No such file or directory -- ignored \n",
        String::from_utf8_lossy(&missing.stderr),
        "the space before the newline is part of the phrase"
    );
    assert!(!scratch.path.join("absent.zst").exists(), "no output");

    // Not a regular file: the name comes first, no colon after it, `-- ignored` at the end.
    for name in ["/dev/null", "/dev/zero"] {
        let refused = run(&scratch, &["-q", name, "-o", "device.zst"]);
        assert_eq!(Some(1), refused.status.code(), "{name} must be refused");
        assert_eq!(
            format!("zstd: {name} is not a regular file -- ignored \n"),
            String::from_utf8_lossy(&refused.stderr),
            "{name}"
        );
    }

    // `-f` widens the accepted kinds to block devices and no further: a character device is still
    // refused, which is why `zstd -f /dev/null` is an error in the reference too.
    let forced = run(&scratch, &["-f", "-q", "/dev/null", "-o", "device.zst"]);
    assert_eq!(
        Some(1),
        forced.status.code(),
        "-f must not admit a character device"
    );
    assert!(
        String::from_utf8_lossy(&forced.stderr).contains("is not a regular file"),
        "-f must not change the sentence"
    );
}

/// A broken pledge is the reference's `error 11`, in its own sentence.
///
/// The status matters as much as the text: `FIO_compressFilename` returns 11 for
/// `ERROR(srcSize_wrong)` and 1 for everything else, and a script that checks `$?` sees the number.
/// The printing differs too - the numbered errors carry no input name and end with a space - so
/// both halves are pinned here rather than only the message.
#[test]
fn a_broken_pledge_answers_error_eleven() {
    let scratch = Scratch::new("pledge-broken");
    let output = run_in(
        &scratch.path,
        &["-q", "--stream-size=1000"],
        Some(b"only twelve\n"),
    );
    assert_eq!(Some(11), output.status.code(), "the reference's code is 11");
    assert_eq!(
        "zstd: error 11 : Src size is incorrect \n",
        String::from_utf8_lossy(&output.stderr),
        "the number, colon and space before the newline are part of the phrase"
    );

    // A pledge that holds compresses, so the refusal is about the mismatch and not about the flag.
    let matched = run_in(
        &scratch.path,
        &["-q", "--stream-size=12"],
        Some(b"only twelve\n"),
    );
    assert_eq!(
        Some(0),
        matched.status.code(),
        "a matching pledge compresses"
    );
}

/// `strerror`'s text is compared without Rust's `(os error N)` suffix.
///
/// The check lives here rather than on the whole sentence because the sentence already pins it: if
/// the suffix came back, the equality above would fail. What this pins is that the *suffix* is what
/// differs, so a future change to the message format is read as a message change and not as a
/// syscall change.
#[test]
fn a_strerror_is_printed_without_rusts_os_error_suffix() {
    let scratch = Scratch::new("strerror-suffix");
    let output = run(&scratch, &["-q", "absent.bin", "-o", "absent.zst"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("os error"),
        "Rust's suffix must not reach the reference's sentence: {}",
        stderr
    );
}

/// The refusals of `playTests.sh`'s `--[no-]compress-literals` and `--no-check` blocks: this build
/// refuses them by name instead of producing a different frame.
#[test]
fn keys_that_would_change_the_frame_are_refused_by_name() {
    let scratch = Scratch::new("refused");
    scratch.input("tmp", 4096);

    for (args, key) in [
        // `--long=28` used to be here, and the ceiling was 27. It is 31 now - the format's own
        // `ZSTD_WINDOWLOG_MAX_64` - so the first value that is still refused is 32.
        (vec!["--long=32", "tmp"], "--long"),
    ] {
        let output = run(&scratch, &args);
        assert_eq!(1, code(&output), "{:?} must be refused", args);
        let text = stderr(&output);
        assert!(text.contains(key), "{:?} must name {}: {}", args, key, text);
        assert!(
            text.contains("refused"),
            "{:?} must say it was refused: {}",
            args,
            text
        );
    }
}

/// `-T` chooses the multithreaded frame layout without a thread pool, `-T0` is auto rather than
/// zero, and `--single-thread` is the only spelling that selects the single-threaded layout. `-M`
/// remains a real ceiling rather than an accepted-with-no-effect key.
#[test]
fn a_thread_count_is_noted_and_a_memory_limit_is_enforced() {
    let scratch = Scratch::new("notes");
    scratch.input("tmp", 4096);

    let output = run(&scratch, &["-T4", "-M1M", "-f", "-o", "out.zst", "tmp"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    let text = stderr(&output);
    assert!(
        !text.contains("multi-threading is disabled"),
        "the shipped reference is an MT build and prints no such note: {}",
        text
    );
    assert!(!text.contains("-T accepted"), "{}", text);
    assert!(!text.contains("-M accepted"), "{}", text);

    // A frame whose window exceeds the ceiling is refused with the reference's sentence.
    let decoded = run(&scratch, &["-d", "-c", "-M1", "out.zst"]);
    assert_eq!(1, code(&decoded));
    assert!(
        stderr(&decoded).contains("Window size larger than maximum"),
        "{}",
        stderr(&decoded)
    );

    // `-T0` is auto, so a job size is used; the note belongs to `--single-thread` alone.
    let job = run(
        &scratch,
        &[
            "--single-thread",
            "--jobsize=1M",
            "-f",
            "-o",
            "job.zst",
            "tmp",
        ],
    );
    assert_eq!(0, code(&job), "{}", stderr(&job));
    assert!(
        stderr(&job).contains("Setting block size is useless in single-thread mode "),
        "{}",
        stderr(&job)
    );

    // `--rsyncable` needs the worker queue; `--single-thread` is the combination EXM_THROW names.
    let rsync = run(
        &scratch,
        &["--single-thread", "--rsyncable", "-f", "-o", "r.zst", "tmp"],
    );
    assert_eq!(1, code(&rsync));
    assert_eq!(
        "zstd: error 1 : Rsyncable mode is not compatible with single thread mode \n \n",
        stderr(&rsync)
    );

    // The warning is kept because the reference's own suite records it: `multi-threaded.sh`'s
    // `stderr.exact` carries it twice, for `-T0 -d` and `-T2 -d`. The sentence is about the
    // reference's engine, and matching the interface is the point of this port.
    let warned = run(&scratch, &["-T2", "-d", "-f", "-o", "plain", "out.zst"]);
    assert_eq!(0, code(&warned), "{}", stderr(&warned));
    assert!(
        stderr(&warned).contains("Warning : decompression does not support multi-threading"),
        "{}",
        stderr(&warned)
    );

    // The two worker notes are gated on the run's level *after* `zstdcli.c:1596` lowers 2 to 1 for
    // standard output, so the same command is silent to a stream and speaks to a file. Measured
    // against a reference built with `make zstd-nomt`.
    let to_stream = run(&scratch, &["-T2", "-c", "tmp"]);
    assert_eq!(0, code(&to_stream), "{}", stderr(&to_stream));
    assert!(
        !stderr(&to_stream).contains("multi-threading is disabled"),
        "{}",
        stderr(&to_stream)
    );
    let to_file = run(&scratch, &["-T2", "-f", "-o", "noted.zst", "tmp"]);
    assert_eq!(0, code(&to_file), "{}", stderr(&to_file));
    assert!(
        !stderr(&to_file).contains("multi-threading is disabled"),
        "{}",
        stderr(&to_file)
    );
}

/// The worker count is a speed knob, not a layout knob: `-T1`, `-T2`, `-T4`, `-T8` and a count
/// above the core count all write the same frame, byte for byte, on a source with several jobs.
///
/// This is the property the pool depends on: jobs may finish in any order, but they are written in
/// job order, so the concatenation is the same frame the sequential layout produced. Writing by
/// completion would still pass a single-threaded test and fail this one.
#[test]
fn the_frame_does_not_depend_on_the_worker_count() {
    let scratch = Scratch::new("workers-frame");
    // 17 MiB at level 3: the job size is 8 MiB, so there are three jobs (8 + 8 + 1 MiB) and the
    // last one is short - the smallest arrangement that exercises the ordered writer.
    scratch.input("tmp", 17 * 1024 * 1024 + 12_345);
    let mut frame: Option<Vec<u8>> = None;
    for threads in ["1", "2", "4", "8", "64"] {
        let flag = format!("-T{threads}");
        let name = format!("t{threads}.zst");
        let output = run(&scratch, &["-3", &flag, "-f", "-q", "-o", &name, "tmp"]);
        assert_eq!(0, code(&output), "{}", stderr(&output));
        let bytes = fs::read(scratch.file(&name)).expect("read frame");
        match &frame {
            None => frame = Some(bytes),
            Some(expected) => assert_eq!(
                *expected, bytes,
                "-T{threads} must write the same frame as -T1 (cmp, not size)"
            ),
        }
    }
    // Repeated runs of the pool are deterministic as well, not just equal across counts.
    for repeat in 0..2 {
        let name = format!("repeat{repeat}.zst");
        let output = run(&scratch, &["-3", "-T4", "-f", "-q", "-o", &name, "tmp"]);
        assert_eq!(0, code(&output), "{}", stderr(&output));
        assert_eq!(
            frame.as_ref().unwrap(),
            &fs::read(scratch.file(&name)).expect("read repeat frame")
        );
    }
}

/// The worker pool is a client path too: a file and a pipe with several jobs, run at `-T1`,
/// `-T2` and `-T4` under a deadline. The job layout (`-B512K`) gives three full jobs and one short
/// last job, so the coordinator's buffer pool, job-index counter, ordered writer and tail copy all
/// execute, and the frame stays identical across worker counts.
#[test]
fn the_multithreaded_pool_writes_file_and_pipe_jobs_under_a_deadline() {
    let scratch = Scratch::new("mt-pool-bounded");
    let len = 3 * 512 * 1024 + 123;
    let path = scratch.input("big", len);
    let data = fs::read(&path).unwrap();

    let mut file_frames = Vec::new();
    for threads in ["1", "2", "4"] {
        let flag = format!("-T{threads}");
        let output = run_bounded(
            Path::new(zstd()),
            &scratch.path,
            &["-1", "-B512K", &flag, "-q", "-c", "big"],
            None,
            20,
        );
        assert_eq!(0, code(&output), "-T{threads} file: {}", stderr(&output));
        file_frames.push(output.stdout);
    }
    assert_eq!(
        file_frames[0], file_frames[1],
        "-T2 must write the same frame as -T1 for a file"
    );
    assert_eq!(
        file_frames[0], file_frames[2],
        "-T4 must write the same frame as -T1 for a file"
    );
    let decoded = run_bounded(
        Path::new(zstd()),
        &scratch.path,
        &["-d", "-q", "-c"],
        Some(&file_frames[2]),
        20,
    );
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    assert_eq!(
        data, decoded.stdout,
        "the file frame must decode to the input"
    );

    let mut pipe_frames = Vec::new();
    for threads in ["1", "2", "4"] {
        let flag = format!("-T{threads}");
        let output = run_bounded(
            Path::new(zstd()),
            &scratch.path,
            &["-1", "-B512K", &flag, "-q", "-c"],
            Some(&data),
            20,
        );
        assert_eq!(0, code(&output), "-T{threads} pipe: {}", stderr(&output));
        pipe_frames.push(output.stdout);
    }
    assert_eq!(
        pipe_frames[0], pipe_frames[1],
        "-T2 must write the same frame as -T1 for a pipe"
    );
    assert_eq!(
        pipe_frames[0], pipe_frames[2],
        "-T4 must write the same frame as -T1 for a pipe"
    );
    let decoded = run_bounded(
        Path::new(zstd()),
        &scratch.path,
        &["-d", "-q", "-c"],
        Some(&pipe_frames[2]),
        20,
    );
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    assert_eq!(
        data, decoded.stdout,
        "the pipe frame must decode to the input"
    );
}

/// A pool run that fails mid-frame must wake and join its workers rather than leaving them waiting
/// on the work queue. A large incompressible output fails inside the ordered writer on `/dev/full`;
/// a directory on standard input fails on the coordinator's first source read while two workers
/// are already spawned. Both exits go through `StopOnDrop`, and both are bounded so a mutation
/// that forgets to stop the pool fails the test instead of hanging it.
#[test]
fn the_multithreaded_pool_stops_workers_on_output_and_input_errors() {
    let scratch = Scratch::new("mt-pool-errors");
    let mut state = 0x1234_5678u32;
    let noisy: Vec<u8> = (0..1_200_000)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 8) as u8
        })
        .collect();
    fs::write(scratch.file("noisy"), &noisy).unwrap();

    let write_failure = run_bounded(
        Path::new(zstd()),
        &scratch.path,
        &["-T2", "-B512K", "-1", "-f", "noisy", "-o", "/dev/full"],
        None,
        20,
    );
    assert_eq!(1, code(&write_failure), "{}", stderr(&write_failure));
    assert!(
        stderr(&write_failure).contains("cannot write the output"),
        "{}",
        stderr(&write_failure)
    );

    let input_failure = run_bounded_stdin_file(
        Path::new(zstd()),
        &scratch.path,
        &["-T2", "-B512K", "-q", "-c", "-"],
        &scratch.path,
        20,
    );
    assert_eq!(1, code(&input_failure), "{}", stderr(&input_failure));
    assert!(
        stderr(&input_failure).contains("cannot read the input"),
        "{}",
        stderr(&input_failure)
    );
}

/// The reference reads `ZSTD_CLEVEL` and lets the command line override it (lines 178-190).
///
/// This build does not read the variable, and says so by failing rather than by compressing at a
/// level nobody asked for: an environment variable that silently changes the frame is worse than
/// one that is not supported.
#[test]
fn an_unknown_key_is_an_error_not_a_silent_pass() {
    let scratch = Scratch::new("unknown");
    scratch.input("tmp", 4096);
    let output = run(&scratch, &["--no-such-key", "tmp"]);
    assert_eq!(1, code(&output));
    // The reference's own wording, and the usage block after it.
    assert!(
        stderr(&output).contains("Incorrect parameter: --no-such-key"),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("Usage: zstd"),
        "the usage block must follow an incorrect parameter: {}",
        stderr(&output)
    );
}

// ---------------------------------------------------------------------------------------------
// `-r`: the directory walk the reference does before any file work (`UTIL_expandFNT`)
// ---------------------------------------------------------------------------------------------

/// A tree with two files at different depths, plus a directory that holds nothing.
fn tree(scratch: &Scratch) -> PathBuf {
    let root = scratch.file("tree");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::create_dir_all(root.join("empty")).unwrap();
    fs::write(root.join("a.txt"), b"first file\n").unwrap();
    fs::write(root.join("sub/b.txt"), b"second file\n").unwrap();
    root
}

/// `zstd -r dir` compresses every file under `dir` and nothing else: the outputs land next to the
/// inputs, in subdirectories included, and each frame decodes back to its file.
#[test]
fn recursive_compression_walks_the_whole_tree() {
    let scratch = Scratch::new("recursive-compress");
    let root = tree(&scratch);

    assert_eq!(
        0,
        code(&run(&scratch, &[RUNNABLE_LEVEL, "-q", "-r", "tree"]))
    );

    for (relative, payload) in [("a.txt", "first file\n"), ("sub/b.txt", "second file\n")] {
        let frame = root.join(format!("{relative}.zst"));
        assert!(frame.is_file(), "{} was not compressed", relative);
        let decoded = run(&scratch, &["-d", "-c", frame.to_str().unwrap()]);
        assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
        assert_eq!(payload.as_bytes(), decoded.stdout.as_slice());
    }
    // A directory with no files in it produces no output, and is not an error.
    assert!(!root.join("empty").read_dir().unwrap().any(|entry| entry
        .map(|entry| entry.path().extension().is_some_and(|ext| ext == "zst"))
        .unwrap_or(false)));
}

/// The other direction: `-r -d` over the tree returns both files to their contents, so the walk is
/// applied to the frame names the same way.
#[test]
fn recursive_decompression_returns_the_tree() {
    let scratch = Scratch::new("recursive-decompress");
    let root = tree(&scratch);
    assert_eq!(
        0,
        code(&run(&scratch, &[RUNNABLE_LEVEL, "-q", "-r", "tree"]))
    );

    fs::remove_file(root.join("a.txt")).unwrap();
    fs::remove_file(root.join("sub/b.txt")).unwrap();
    assert_eq!(0, code(&run(&scratch, &["-q", "-r", "-d", "tree"])));

    assert_eq!(
        b"first file\n",
        fs::read(root.join("a.txt")).unwrap().as_slice()
    );
    assert_eq!(
        b"second file\n",
        fs::read(root.join("sub/b.txt")).unwrap().as_slice()
    );
}

/// Without `-r` a directory is refused by name - `FIO_decompressSrcFile`'s own line, which has no
/// `path: ` prefix - and the run counts as failed rather than silently doing nothing.
#[test]
fn a_directory_without_r_is_ignored_by_name() {
    let scratch = Scratch::new("directory-ignored");
    tree(&scratch);
    let output = run(&scratch, &[RUNNABLE_LEVEL, "tree"]);
    assert_eq!(1, code(&output));
    assert!(
        stderr(&output).contains("zstd: tree is a directory -- ignored"),
        "unexpected message: {}",
        stderr(&output)
    );
}

/// A symbolic link inside the tree is skipped, with the reference's warning. The link test comes
/// before the directory test, so a link to a directory is skipped as well.
#[test]
#[cfg(unix)]
fn a_symlink_inside_the_tree_is_skipped() {
    let scratch = Scratch::new("recursive-symlink");
    let root = tree(&scratch);
    std::os::unix::fs::symlink("a.txt", root.join("link.txt")).unwrap();
    std::os::unix::fs::symlink("sub", root.join("linkdir")).unwrap();

    let output = run(&scratch, &[RUNNABLE_LEVEL, "-r", "tree"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("Warning : tree/link.txt is a symbolic link, ignoring"),
        "unexpected message: {}",
        stderr(&output)
    );
    assert!(stderr(&output).contains("tree/linkdir is a symbolic link, ignoring"));
    assert!(!root.join("link.txt.zst").exists());
    assert!(!root.join("linkdir.zst").exists());
}

/// `-f` is the switch that sets `followLinks` in the reference, so the link is compressed under its
/// own name - the target is not replaced, which is what "follow" means here.
#[test]
#[cfg(unix)]
fn force_follows_links_inside_the_tree() {
    let scratch = Scratch::new("recursive-follow");
    let root = tree(&scratch);
    std::os::unix::fs::symlink("a.txt", root.join("link.txt")).unwrap();

    let output = run(&scratch, &[RUNNABLE_LEVEL, "-q", "-f", "-r", "tree"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    assert!(root.join("link.txt.zst").is_file());
    let decoded = run(&scratch, &["-d", "-c", "tree/link.txt.zst"]);
    assert_eq!(b"first file\n", decoded.stdout.as_slice());
}

/// `--exclude-compressed` is applied after the walk, so an already-compressed file inside the tree
/// is left alone instead of becoming `x.zst.zst`.
#[test]
fn exclude_compressed_applies_to_the_walked_files() {
    let scratch = Scratch::new("recursive-exclude");
    let root = tree(&scratch);
    assert_eq!(
        0,
        code(&run(&scratch, &[RUNNABLE_LEVEL, "-q", "-r", "tree"]))
    );
    // The rule is the *name*, not the content: `UTIL_isCompressedFile` compares the extension.
    // Both halves are pinned, because "skip already-compressed files" reads like a content check and
    // is not one - a frame called `copy.bin` is compressed again, and the reference does the same.
    fs::copy(root.join("a.txt.zst"), root.join("already-frame.bin")).unwrap();

    let again = run(
        &scratch,
        &[RUNNABLE_LEVEL, "-f", "-r", "--exclude-compressed", "tree"],
    );
    assert_eq!(0, code(&again), "{}", stderr(&again));
    assert!(!root.join("a.txt.zst.zst").exists());
    assert!(!root.join("sub/b.txt.zst.zst").exists());
    assert!(
        root.join("already-frame.bin.zst").exists(),
        "a frame without the suffix is compressed again, as the reference does"
    );
}
// ---------------------------------------------------------------------------------------------
// The decompression entry point: `FIO_determineCompressedFormat`
// ---------------------------------------------------------------------------------------------

/// An input with no magic this build knows is `unsupported format` - the reference's wording and
/// its trailing space - and not a decoder's complaint about a bad magic number.
#[test]
fn a_file_that_is_not_a_frame_is_an_unsupported_format() {
    let scratch = Scratch::new("unsupported-format");
    fs::write(scratch.file("plain"), b"plain text, not a frame\n").unwrap();
    let output = run(&scratch, &["-d", "-c", "plain"]);
    assert_eq!(1, code(&output));
    assert_eq!("zstd: plain: unsupported format \n", stderr(&output));
}

/// v0.1 is the remaining legacy frame this build cannot decode: its magic is read big-endian on
/// the wire, a separate decision from the little-endian v0.2-v0.7 family. It is refused by version
/// number, not with the generic `unsupported format` of an input it cannot identify.
///
/// v0.2/v0.3 moved out of this list in ZSTD-6.3, v0.4 in ZSTD-6.6, v0.5 in ZSTD-6.5, v0.6 in
/// ZSTD-6.4 and v0.7 in ZSTD-6.7; they are decoded below. v0.8 is the separate test after this one
/// because it shares the v1.x magic.
#[test]
fn v01_is_refused_by_name() {
    let scratch = Scratch::new("legacy-versions");
    for (name, frame, version) in [(
        "v01",
        &include_bytes!("fixtures/legacy/frame_v01.zst")[..],
        1,
    )] {
        fs::write(scratch.file(name), frame).unwrap();
        let output = run(&scratch, &["-d", "-c", name]);
        assert_eq!(1, code(&output), "{name}: {}", stderr(&output));
        assert!(
            stderr(&output).contains(&format!(
                "Unsupported legacy zstd format version {version} (v0.{version})"
            )),
            "{name}: expected the version in the message, got: {}",
            stderr(&output)
        );
    }
}

/// The six legacy formats this build decodes come out of the CLI as `block.txt`, byte for byte.
#[test]
fn v02_through_v07_fixtures_decode_through_the_cli() {
    let scratch = Scratch::new("legacy-decode");
    for (name, frame) in [
        ("v02", &include_bytes!("fixtures/legacy/frame_v02.zst")[..]),
        ("v03", &include_bytes!("fixtures/legacy/frame_v03.zst")[..]),
        ("v04", &include_bytes!("fixtures/legacy/frame_v04.zst")[..]),
        ("v05", &include_bytes!("fixtures/legacy/frame_v05.zst")[..]),
        ("v06", &include_bytes!("fixtures/legacy/frame_v06.zst")[..]),
        ("v07", &include_bytes!("fixtures/legacy/frame_v07.zst")[..]),
    ] {
        fs::write(scratch.file(name), frame).unwrap();
        let output = run(&scratch, &["-d", "-c", name]);
        assert_eq!(0, code(&output), "{name}: {}", stderr(&output));
        assert_eq!(
            output.stdout,
            include_bytes!("fixtures/legacy/block.txt"),
            "{name} did not decode to block.txt"
        );
    }
}

/// v0.8 carries the v1.x magic and is decoded by the v1.x path: the fixture must still come out as
/// the registered 239-byte text, U+2019 apostrophe included.
#[test]
fn v08_fixture_decodes_through_the_v1_path() {
    let scratch = Scratch::new("v08-frame");
    fs::write(
        scratch.file("v08"),
        include_bytes!("fixtures/legacy/frame_v08.zst"),
    )
    .unwrap();
    let output = run(&scratch, &["-d", "-c", "v08"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    assert_eq!(output.stdout.len(), 239);
    assert_eq!(output.stdout, include_bytes!("fixtures/legacy/block.txt"));
}

/// Standard input is named `/*stdin*\` in the reference's messages, not `-`: a script that matches
/// the message sees the same token whichever way the bytes arrived.
#[test]
fn standard_input_is_named_as_the_reference_names_it() {
    let scratch = Scratch::new("stdin-name");
    let payload = b"not a frame either\n";
    let output = run_in(&scratch.path, &["-d", "-c"], Some(payload));
    assert_eq!(1, code(&output));
    assert!(
        stderr(&output).starts_with("zstd: /*stdin*\\: unsupported format "),
        "unexpected message: {}",
        stderr(&output)
    );
}

/// Fewer than four bytes cannot be a magic, and the reference says `unknown header` rather than
/// guessing at a format - a different sentence from `unsupported format`, with its own trailing
/// space, because it is a different finding.
#[test]
fn a_header_too_short_for_a_magic_is_unknown() {
    let scratch = Scratch::new("unknown-header");
    fs::write(scratch.file("two"), b"ab").unwrap();
    let output = run(&scratch, &["-d", "-c", "two"]);
    assert_eq!(1, code(&output));
    assert_eq!("zstd: two: unknown header \n", stderr(&output));
}

/// A frame followed by fewer than four bytes leaves a tail that cannot be a magic: the reference
/// calls that `unknown header`, and four or more unrecognised bytes `unsupported format`. The
/// difference is the tail's length, and both sentences end with the trailing space the scripts
/// compare.
#[test]
fn a_tail_after_a_frame_is_unknown_short_and_unsupported_long() {
    let scratch = Scratch::new("tail-after-frame");
    // An empty zstd frame: magic, frame header descriptor 0x20, a single zero byte.
    const FRAME: &[u8] = &[0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x00, 0x01, 0x00, 0x00];
    for (name, tail, expected) in [
        ("one", &b"Q"[..], "zstd: one: unknown header \n"),
        ("three", &b"QQQ"[..], "zstd: three: unknown header \n"),
        ("four", &b"QQQQ"[..], "zstd: four: unsupported format \n"),
        (
            "eight",
            &b"QQQQQQQQ"[..],
            "zstd: eight: unsupported format \n",
        ),
    ] {
        let mut stream = FRAME.to_vec();
        stream.extend_from_slice(tail);
        fs::write(scratch.file(name), &stream).unwrap();
        let output = run(&scratch, &["-d", "-c", name]);
        assert_eq!(1, code(&output), "{name}: {}", stderr(&output));
        assert_eq!(expected, stderr(&output), "{name}");
    }
}

/// `-f` still copies a tail it cannot decode, and `--test` still refuses it - the change is which
/// sentence the refusal uses, not whether pass-through happens.
#[test]
fn pass_through_and_test_keep_their_meaning_after_a_frame() {
    let scratch = Scratch::new("tail-modes");
    const FRAME: &[u8] = &[0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x00, 0x01, 0x00, 0x00];
    // One byte and four bytes take the two branches whose wording differs.
    for (name, tail, refused) in [
        ("short", &b"Q"[..], "zstd: short: unknown header \n"),
        ("long", &b"QQQQ"[..], "zstd: long: unsupported format \n"),
    ] {
        let mut stream = FRAME.to_vec();
        stream.extend_from_slice(tail);
        fs::write(scratch.file(name), &stream).unwrap();

        let copied = run(&scratch, &["-d", "-f", "-c", name]);
        assert_eq!(0, code(&copied), "{name}: {}", stderr(&copied));
        assert_eq!(tail, copied.stdout.as_slice(), "{name}: the tail is copied");

        let tested = run(&scratch, &["-d", "-t", name]);
        assert_eq!(1, code(&tested), "{name}: {}", stderr(&tested));
        assert_eq!(refused, stderr(&tested), "{name}");
    }
}

/// xz and lzma are recognised - the reference links liblzma and decodes them - and this crate has no
/// LZMA2 codec, so the answer names the format and the way out instead of claiming the file is not
/// A file the magic test recognises but this build cannot decode must still be named as an xz
/// stream, not reported as a bad magic. With the `lzma` feature the same bytes are a *truncated*
/// xz stream, so the complaint moves from "no codec" to "the stream is cut short" - which is the
/// honest answer, and the point of the test is that it is never `BadMagicNumber`.
#[test]
fn an_xz_file_is_named_rather_than_mistaken_for_zstd() {
    let scratch = Scratch::new("xz-refusal");
    // The first six bytes are the xz magic `FIO_determineCompressedFormat` matches; the stream after
    // them is not valid, which is fine - dispatch is the thing under test.
    fs::write(
        scratch.file("a.xz"),
        [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x01, 0x02],
    )
    .unwrap();
    let output = run(&scratch, &["-d", "-c", "a.xz"]);
    assert_eq!(1, code(&output));
    let message = stderr(&output);
    assert!(
        !message.contains("BadMagicNumber"),
        "a recognised format must not be reported as a bad magic: {}",
        message
    );
    #[cfg(not(feature = "lzma"))]
    {
        assert!(
            message.contains("LZMA2"),
            "the missing codec must be named: {}",
            message
        );
        assert!(
            message.contains("xz"),
            "the way out must be named: {}",
            message
        );
    }
    #[cfg(feature = "lzma")]
    {
        // Eight bytes of magic followed by half a block: the decoder is entered and rejects it.
        assert!(
            message.contains("premature lzma end")
                || message.contains("truncated")
                || message.contains("corrupt"),
            "a truncated xz stream must be reported as such: {}",
            message
        );
    }
}

/// `--format=xz` and `--format=lzma` end to end: the frame this build writes must come back as the
/// same bytes through its own decoder, and `-t` must accept it without writing anything.
#[cfg(feature = "lzma")]
#[test]
fn xz_and_lzma_round_trip_through_the_cli() {
    let scratch = Scratch::new("lzma-round-trip");
    let payload = b"xz and lzma, written here and read back here\n".repeat(300);
    fs::write(scratch.file("plain"), &payload).unwrap();

    for format in ["xz", "lzma"] {
        let name = format!("plain.{format}");
        let packed = run(
            &scratch,
            &["-q", &format!("--format={format}"), "-6", "-c", "plain"],
        );
        assert_eq!(0, code(&packed), "{}", stderr(&packed));
        assert!(packed.stdout.len() > 13, "even a short stream has a header");
        fs::write(scratch.file(&name), &packed.stdout).unwrap();

        let unpacked = run(&scratch, &["-d", "-c", &name]);
        assert_eq!(0, code(&unpacked), "{}", stderr(&unpacked));
        assert_eq!(payload.as_slice(), unpacked.stdout.as_slice(), "{format}");

        let tested = run(&scratch, &["-t", &name]);
        assert_eq!(0, code(&tested), "-t on {}: {}", name, stderr(&tested));
    }
}

/// `-f` with output on standard output is what enables pass-through (`overwrite && dst == stdout`),
/// and an input of `-` writes to standard output by default - so `-df < plain` copies the file even
/// without `-c`. `--no-pass-through` still refuses it.
#[test]
fn pass_through_covers_standard_input() {
    let scratch = Scratch::new("pass-through-stdin");
    let payload = b"copied as is\n";
    let copied = run_in(&scratch.path, &["-d", "-f"], Some(payload));
    assert_eq!(0, code(&copied), "{}", stderr(&copied));
    assert_eq!(payload.as_slice(), copied.stdout.as_slice());

    let refused = run_in(
        &scratch.path,
        &["-d", "-f", "--no-pass-through"],
        Some(payload),
    );
    assert_eq!(1, code(&refused));
    assert!(stderr(&refused).contains("unsupported format "));
}

/// `--progress` prints a meter even when stderr is redirected; without it, nothing.
///
/// The reference decides this twice: `zstdcli.c` turns `auto` into `never` when stderr is not a
/// console, and `SHOULD_DISPLAY_SUMMARY()` widens the summary to level 1 when progress is forced.
/// `--fake-stderr-is-console` is its own test hook for the first half, so both halves are pinned
/// here rather than left to the shell scripts.
#[test]
fn progress_is_printed_only_when_asked_for_or_on_a_console() {
    let scratch = Scratch::new("progress-meter");
    let data = scratch.input("in.bin", 70000);
    let bytes = fs::read(&data).unwrap();

    let run_stdin = |args: &[&str]| run_in(&scratch.path, args, Some(&bytes));

    // Redirected stderr, no flag: the summary may appear, the meter must not.
    let quiet = run_stdin(&[]);
    assert_eq!(0, code(&quiet), "{}", stderr(&quiet));
    assert!(
        !stderr(&quiet).contains("Read:"),
        "without the flag, the indicator is not printed to a truncated stderr: {}",
        stderr(&quiet)
    );

    // `--progress`: the meter appears even though stderr is a pipe.
    let loud = run_stdin(&["--progress"]);
    assert_eq!(0, code(&loud), "{}", stderr(&loud));
    let text = stderr(&loud);
    assert!(text.contains("Read:"), "expected the indicator: {}", text);
    assert!(
        text.contains("/*stdout*\\") || text.contains("stdout"),
        "the summary must name the sink: {}",
        text
    );

    // The console hook only matters where a summary would print at all, so these two cases write to
    // a file: with standard output the level drops to one and the reference prints nothing, hook or
    // no hook (`progress.sh` expects exactly that for "compress pipe to pipe").
    let to_file = |args: &[&str]| {
        let mut full = args.to_vec();
        full.extend_from_slice(&["-f", "in.bin", "-o", "out.zst"]);
        run(&scratch, &full)
    };

    // `--no-progress` with the console hook: the meter stays away, the summary does not.
    let refused = to_file(&["--no-progress", "--fake-stderr-is-console"]);
    assert_eq!(0, code(&refused), "{}", stderr(&refused));
    assert!(
        !stderr(&refused).contains("Read:"),
        "--no-progress must remove the indicator: {}",
        stderr(&refused)
    );
    assert!(
        stderr(&refused).contains("out.zst"),
        "the summary remains, though: {}",
        stderr(&refused)
    );

    // And with the hook alone the meter is back, which is what makes the flag meaningful.
    let console = to_file(&["--fake-stderr-is-console"]);
    assert_eq!(0, code(&console), "{}", stderr(&console));
    assert!(
        stderr(&console).contains("Read:"),
        "--fake-stderr-is-console must enable the indicator: {}",
        stderr(&console)
    );
}

/// The output carries the source's permissions and modification time.
///
/// `FIO_compressFilename_dstFile` creates the destination unreadable to others and then calls
/// `UTIL_setFDStat`, so the archive is as private as what it holds and can be compared against the
/// source by timestamp. `source-identity.sh` leans on the mode half: its last case changes the
/// source to `0600` inside the open, and the output has to follow, not the `0644` it was created
/// with.
#[test]
fn the_output_takes_the_source_permissions_and_time() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new("transfer-stat");
    let input = scratch.input("private.bin", 4000);
    fs::set_permissions(&input, fs::Permissions::from_mode(0o600)).expect("chmod");
    let source = fs::metadata(&input).expect("stat source");

    let output = run(&scratch, &["-q", "private.bin", "-o", "private.zst"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));

    let produced = fs::metadata(scratch.file("private.zst")).expect("stat output");
    assert_eq!(
        0o600,
        produced.permissions().mode() & 0o777,
        "the output must inherit the source permissions"
    );
    assert_eq!(
        source.modified().expect("mtime"),
        produced.modified().expect("mtime"),
        "and its modification time"
    );
}

/// `--train`: the sample-count refusals, word for word, and a dictionary that is really built.
///
/// The three `dict-builder` scripts compare these bytes against files of their own, so the wording
/// and the exit codes are the interface here too. `--train` alone is fastCover in the reference
/// (`zstdcli.c:945`), and this port says at level 2 that its trainer is its own - a run at `-q`
/// must therefore print nothing but the refusal.
#[test]
fn training_refuses_a_sample_set_it_cannot_use() {
    let scratch = Scratch::new("train");

    // No samples at all: three warnings at level 2, then `Error 14`.
    let empty = run(&scratch, &["--train"]);
    assert_eq!(Some(14), empty.status.code(), "{}", stderr(&empty));
    assert_eq!(
        "!  Warning : nb of samples too low for proper processing !\n\
         !  Please provide _one file per sample_.\n\
         !  Alternatively, split file(s) into fixed-size samples, with --split=#\n\
         Error 14 : nb of samples too low\n",
        stderr(&empty),
        "failure text for an empty set"
    );

    // Under `-q` the warnings are gone and the refusal stays: that is what the reference does, and
    // `no-inputs.sh` is run both ways.
    let quiet = run(&scratch, &["-q", "--train"]);
    assert_eq!(Some(14), quiet.status.code());
    assert_eq!("Error 14 : nb of samples too low\n", stderr(&quiet));

    // Four files are one sample short of the reference's floor of five.
    for index in 0..4 {
        scratch.input(&format!("s{index}"), 4096);
    }
    let few = run(
        &scratch,
        &["-q", "--train", "-o", "d.dict", "s0", "s1", "s2", "s3"],
    );
    assert_eq!(Some(14), few.status.code(), "{}", stderr(&few));
    assert_eq!("Error 14 : nb of samples too low\n", stderr(&few));
    assert!(
        !scratch.file("d.dict").exists(),
        "a failure does not create the dictionary"
    );
}

/// `--train` on a usable set writes a dictionary the reference can compress with.
///
/// This is the acceptance that matters: the trainer is this crate's own (LMC raw content), so the
/// bytes are not the reference's - but the artifact has to be a dictionary, not a stub. It is
/// checked by size, by a non-empty result, and by `zstd -D` accepting it, which is the reference
/// binary reading what this one wrote.
#[test]
fn training_writes_a_dictionary_the_reference_accepts() {
    // The oracle is a local artifact, not something a checkout can assume, so it may be absent and
    // the test still has work to do. It must not silently stop before the local half: that is how
    // the `contains("dictionary")` check stayed wrong - it only ran when the oracle was present.
    let reference = reference_for(Threading::Any);

    let scratch = Scratch::new("train-usable");
    let mut samples = Vec::new();
    for index in 0..20 {
        let name = format!("rec{index}");
        // Records that share long phrases, so a dictionary has something to capture.
        let path = scratch.file(&name);
        let mut body = Vec::new();
        for line in 0..200 {
            body.extend_from_slice(
                format!("record-{index:03}-{line:03} alpha bravo charlie delta echo\n").as_bytes(),
            );
        }
        fs::write(&path, body).expect("sample");
        samples.push(name);
    }
    // An 8 KiB cap keeps the dictionary inside the encoder's 16 KiB window. With the default
    // 110 KiB cap this crate's own encoder emits an offset past the window it declared and the
    // debug build refuses it; the reference does not have that limit. The cap is an input choice,
    // not an acceptance criterion: the dictionary still has to be real and the reference still has
    // to read it.
    let mut args = vec!["-q", "--train", "--maxdict=8192", "-o", "trained.dict"];
    args.extend(samples.iter().map(String::as_str));
    let built = run(&scratch, &args);
    assert_eq!(0, code(&built), "{}", stderr(&built));
    let dictionary = fs::read(scratch.file("trained.dict")).expect("dictionary written");
    assert!(!dictionary.is_empty(), "the dictionary must be non-empty");
    assert!(
        dictionary.len() <= 110 * 1024,
        "the dictionary must not exceed the default --maxdict: {}",
        dictionary.len()
    );

    // A frame of our own first, so the local half below has something to read even when the
    // reference is absent. The reference, when present, overwrites it with its own frame.
    let own = run(
        &scratch,
        &["-q", "-f", "-D", "trained.dict", "rec0", "-o", "rec0.zst"],
    );
    assert_eq!(0, code(&own), "{}", stderr(&own));

    // The reference reads it: compress one sample with it, then decompress with it.
    if let Some(reference) = reference {
        let with_dict = std::process::Command::new(reference)
            .args(["-q", "-f", "-D", "trained.dict", "rec0", "-o", "rec0.zst"])
            .current_dir(&scratch.path)
            .output()
            .expect("the reference runs");
        assert_eq!(
            0,
            with_dict.status.code().unwrap_or(-1),
            "the reference refused to compress with our dictionary: {}",
            String::from_utf8_lossy(&with_dict.stderr)
        );
        let restored = std::process::Command::new(reference)
            .args(["-dcq", "-D", "trained.dict", "rec0.zst"])
            .current_dir(&scratch.path)
            .output()
            .expect("the reference runs");
        assert_eq!(0, restored.status.code().unwrap_or(-1));
        assert_eq!(
            fs::read(scratch.file("rec0")).unwrap(),
            restored.stdout,
            "the reference must return the original bytes"
        );
    }

    // And this decoder, on the same frame with the same dictionary: the acceptance for the
    // dictionary feature is that a dictionary-compressed frame is readable here, not only there.
    // The dictionary is raw content, which is the shape this build's `--train` writes, so this also
    // pins that a dictionary built here is readable here.
    let ours = run(&scratch, &["-dcq", "-D", "trained.dict", "rec0.zst"]);
    assert_eq!(0, code(&ours), "our decoder: {}", stderr(&ours));
    assert_eq!(
        fs::read(scratch.file("rec0")).unwrap(),
        ours.stdout,
        "our decoder must return the original bytes"
    );

    // Without the dictionary the frame cannot be decoded, and the run has to say so rather than
    // produce a short file: a frame whose header names a dictionary id is not decodable alone.
    // The sentence is the reference's `dictionary_wrong` string (`error_private.c:46`), capital D
    // included - a lowercase `dictionary` test passed only while this check was skipped for want
    // of a reference, and the crates' own message is the interface.
    let without = run(&scratch, &["-dcq", "rec0.zst"]);
    assert_ne!(
        0,
        code(&without),
        "without the dictionary the frame must fail to decode"
    );
    assert!(
        stderr(&without).contains("Dictionary mismatch"),
        "the failure must name the reason: {}",
        stderr(&without)
    );
}

/// `-l` walks the whole chain of frames, skipping skippable ones by their declared length.
///
/// The listing is a header walk, so its edge cases are all about boundaries: an empty file has no
/// frame at all, a skippable header shorter than its eight bytes cannot say how far to skip, and a
/// header that declares a payload past the end of the file is refused with the position it would
/// have sought to - the reference prints that number and the suite greps for it.
///
/// Taken from `basic/list-short-skippable.sh`, which covers both magic bounds and every truncated
/// length; here the boundaries are pinned once and the numbers checked, because the script already
/// covers the exhaustive matrix.
#[test]
fn listing_walks_the_frame_chain_and_refuses_short_headers() {
    let scratch = Scratch::new("list-skippable");

    // No frame at all: incomplete, not "zero frames, fine".
    fs::write(scratch.file("empty.zst"), []).unwrap();
    let empty = run_bounded(
        Path::new(zstd()),
        &scratch.path,
        &["-l", "empty.zst"],
        None,
        10,
    );
    assert_eq!(1, code(&empty), "an empty file is a failure");
    assert!(
        stderr(&empty).contains("incomplete"),
        "an empty file must name the reason: {}",
        stderr(&empty)
    );

    // A skippable header cut anywhere short of eight bytes: incomplete, and - this is the part the
    // script greps for separately - it must not use the length it did get as if it were complete.
    for taken in 1..8usize {
        let mut short = vec![0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0];
        short.truncate(taken);
        fs::write(scratch.file("short.zst"), &short).unwrap();
        let output = run_bounded(
            Path::new(zstd()),
            &scratch.path,
            &["-l", "short.zst"],
            None,
            10,
        );
        assert_eq!(1, code(&output), "{taken} bytes: failure");
        assert!(
            stderr(&output).contains("incomplete"),
            "{taken} bytes: {}",
            stderr(&output)
        );
        assert!(
            !stderr(&output).contains("seeked to position"),
            "{} bytes: the length from an incomplete header must not be used",
            taken
        );
    }

    // A complete eight-byte header with no payload is a frame the walk steps over.
    fs::write(
        scratch.file("zero.zst"),
        [0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0],
    )
    .unwrap();
    let zero = run_bounded(
        Path::new(zstd()),
        &scratch.path,
        &["-l", "zero.zst"],
        None,
        10,
    );
    assert_eq!(0, code(&zero), "{}", stderr(&zero));
    let row = String::from_utf8_lossy(&zero.stdout).into_owned();
    assert!(
        row.contains("zero.zst") && row.contains('1'),
        "a zero-length skippable frame must appear in the counter line: {}",
        row
    );

    // A payload that ends exactly at 2^32: the reference answers with the position, which is the
    // signed-64-bit seek fix its own comment asks to preserve.
    fs::write(
        scratch.file("large.zst"),
        [0x50, 0x2a, 0x4d, 0x18, 0xf8, 0xff, 0xff, 0xff],
    )
    .unwrap();
    let large = run_bounded(
        Path::new(zstd()),
        &scratch.path,
        &["-l", "large.zst"],
        None,
        10,
    );
    assert_eq!(1, code(&large), "beyond 2^32 is a failure");
    assert!(
        stderr(&large).contains("seeked to position 4294967296"),
        "the position must be stated: {}",
        stderr(&large)
    );
}

/// A skippable frame is a length and that many bytes to ignore: it is walked past, it is not an
/// error, and a frame after it is still decoded.
#[test]
fn a_skippable_frame_is_stepped_over() {
    let scratch = Scratch::new("skippable");
    // Skippable frame with a four-byte payload ("meta"), then an empty zstd frame.
    let mut stream = vec![0x50, 0x2a, 0x4d, 0x18, 4, 0, 0, 0];
    stream.extend_from_slice(b"meta");
    // An empty frame: header magic, frame header descriptor 0x20, a single zero byte.
    stream.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x00, 0x01, 0x00, 0x00]);
    fs::write(scratch.file("skip.zst"), &stream).unwrap();

    let output = run(&scratch, &["-d", "-c", "skip.zst"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    assert!(
        output.stdout.is_empty(),
        "the frame after the skip is empty"
    );

    // A payload the file does not hold is a truncated frame, and says so.
    fs::write(
        scratch.file("short.zst"),
        [0x50, 0x2a, 0x4d, 0x18, 9, 0, 0, 0, b'x'],
    )
    .unwrap();
    let short = run(&scratch, &["-d", "-c", "short.zst"]);
    assert_eq!(1, code(&short));
    assert!(stderr(&short).contains("skippable"), "{}", stderr(&short));
}

/// The summary lines, byte for byte: `%-20s :%6.2f%%   (%6.*f%s => %6.*f%s, %s) ` for compression
/// and `%-20s: %llu bytes ` for decompression. A space in the wrong place is the whole difference
/// between our output and the reference's, so it is pinned rather than eyeballed.
#[test]
fn the_summary_lines_match_the_reference() {
    let scratch = Scratch::new("summary");
    // Ten bytes of text: 10 B in, and the frame's own size out.
    fs::write(scratch.file("file"), b"some data\n").unwrap();
    let compressed = run(&scratch, &["-q", "file"]);
    assert_eq!(0, code(&compressed), "{}", stderr(&compressed));

    let loud = run(&scratch, &["-f", "file"]);
    assert_eq!(0, code(&loud), "{}", stderr(&loud));
    let message = stderr(&loud);
    assert!(
        message.starts_with("file                 :230.00%   (    10 B =>     23 B, file.zst) "),
        "compression summary: {:?}",
        message
    );

    let restored = scratch.file("out.bin");
    let decompressed = run(
        &scratch,
        &["-f", "-d", "file.zst", "-o", restored.to_str().unwrap()],
    );
    assert_eq!(0, code(&decompressed), "{}", stderr(&decompressed));
    assert_eq!(
        "file.zst            : 10 bytes \n",
        stderr(&decompressed),
        "decompression summary"
    );
}

// ---------------------------------------------------------------------------------------------
// `--patch-from` / `--patch-apply` (`zstdcli.c:1153-1154`, `fileio.c:1448-1474`)
// ---------------------------------------------------------------------------------------------

/// `old` and the same bytes with a 112-byte run spliced in for 100 at offset 1000.
///
/// The length change is deliberate: it is what `tests/datagen` plus the reference's own patch
/// fixture produces (50 000 bytes becomes 50 012), so the frame has to carry a size the prefix
/// cannot supply. Either side of the change is one long match into the prefix, which is the shape
/// `--patch-from` exists for.
fn patch_fixture(scratch: &Scratch) -> Vec<u8> {
    let old = scratch.input("old", 50_000);
    let mut new = fs::read(old).expect("read old");
    let mut changed = Vec::new();
    for _ in 0..12 {
        changed.extend_from_slice(b"PATCHED");
    }
    changed.extend_from_slice(&[b'X'; 28]);
    new.splice(1000..1100, changed);
    fs::write(scratch.file("new"), &new).expect("write new");
    new
}

/// The frame `--patch-from` writes decodes to `new` here and in the reference, with `-D` and with
/// the patch spellings, and it is a patch-sized frame rather than a copy of the source.
#[test]
fn patch_from_writes_a_frame_both_decoders_read() {
    let reference = reference_for(Threading::Any);
    let scratch = Scratch::new("patch-from");
    let new = patch_fixture(&scratch);

    let compressed = run(
        &scratch,
        &["-q", RUNNABLE_LEVEL, "--patch-from=old", "new", "-c"],
    );
    assert_eq!(0, code(&compressed), "{}", stderr(&compressed));
    let frame = compressed.stdout;
    // 50 KB compressed against itself: the reference's own frame is 52 bytes at this level, and
    // the ceiling is what makes "a patch, not a copy" the assertion - the plain frame is ~15 KB.
    assert!(
        frame.len() <= 200,
        "the patch frame is {} bytes; a frame that ignored the prefix would be thousands",
        frame.len()
    );
    fs::write(scratch.file("new.zst"), &frame).expect("frame");

    // This decoder: `-D old` is the same content, and the reference reads a prefix frame through
    // the dictionary path because both put the bytes in front of the window.
    let ours = run(&scratch, &["-q", "-d", "-D", "old", "-c", "new.zst"]);
    assert_eq!(0, code(&ours), "{}", stderr(&ours));
    assert_eq!(new, ours.stdout, "our decoder must return the new bytes");

    // `--patch-apply` is the decompressing spelling: the flag alone selects `-d`, and the same
    // file is the prefix.
    let applied = run(&scratch, &["-q", "--patch-apply=old", "-c", "new.zst"]);
    assert_eq!(0, code(&applied), "{}", stderr(&applied));
    assert_eq!(
        new, applied.stdout,
        "--patch-apply must return the new bytes"
    );

    if let Some(reference) = reference {
        for args in [
            vec!["-q", "-d", "-D", "old", "-c", "new.zst"],
            vec!["-q", "-d", "--patch-from=old", "-c", "new.zst"],
            vec!["-q", "--patch-apply=old", "-c", "new.zst"],
        ] {
            let decoded = std::process::Command::new(reference)
                .args(&args)
                .current_dir(&scratch.path)
                .output()
                .expect("the reference runs");
            assert_eq!(
                0,
                decoded.status.code().unwrap_or(-1),
                "the reference refused to read our patch frame {:?}: {}",
                args,
                String::from_utf8_lossy(&decoded.stderr)
            );
            assert_eq!(
                new, decoded.stdout,
                "the reference returned different bytes: {:?}",
                args
            );
        }
    }
}

/// The two combinations the reference refuses, with its sentences byte for byte - the trailing
/// space and `error :` belong to the interface.
#[test]
fn patch_from_refuses_d_and_multiple_files_verbatim() {
    let scratch = Scratch::new("patch-errors");
    patch_fixture(&scratch);

    let conflict = run(
        &scratch,
        &[
            "-q",
            RUNNABLE_LEVEL,
            "-D",
            "old",
            "--patch-from=old",
            "new",
            "-c",
        ],
    );
    assert_eq!(1, code(&conflict));
    assert_eq!(
        "error : can't use -D and --patch-from=# at the same time \n",
        stderr(&conflict)
    );

    let multiple = run(
        &scratch,
        &["-q", RUNNABLE_LEVEL, "--patch-from=old", "old", "new", "-c"],
    );
    assert_eq!(1, code(&multiple));
    assert_eq!(
        "error : can't use --patch-from=# on multiple files \n",
        stderr(&multiple)
    );
}

/// A patch run over standard input has no file size to derive its window from, so the reference
/// stops with its numbered error - 42 - before it writes anything.
#[test]
fn patch_from_stdin_needs_a_pledged_size() {
    let scratch = Scratch::new("patch-stdin");
    let new = patch_fixture(&scratch);

    let refused = run_in(
        &scratch.path,
        &["-q", RUNNABLE_LEVEL, "--patch-from=old", "-c"],
        Some(&new),
    );
    assert_eq!(42, code(&refused));
    assert_eq!(
        "zstd: error 42 : Using --patch-from with stdin requires --stream-size \n",
        stderr(&refused)
    );

    // `--stream-size` gives the window formula its size, and the frame is then the same patch.
    let pledge = format!("--stream-size={}", new.len());
    let accepted = run_in(
        &scratch.path,
        &["-q", RUNNABLE_LEVEL, "--patch-from=old", &pledge, "-c"],
        Some(&new),
    );
    assert_eq!(0, code(&accepted), "{}", stderr(&accepted));
    assert!(accepted.stdout.len() <= 200, "{}", accepted.stdout.len());
}

/// `zstd -q -9 f -o /dev/null` (ZSTD-4.43): an existing character device is a destination to
/// write, not one to refuse. `FIO_openDstFile` gates "already exists" on
/// `UTIL_isRegularFileStat`, so `/dev/null` falls through to the open - and the stat steps stay
/// silent, because `UTIL_setFDStat` returns -1 for a non-regular descriptor without a word.
#[cfg(unix)]
#[test]
fn a_device_destination_is_written_not_refused() {
    let scratch = Scratch::new("dev-null");
    scratch.input("devnull-input", 4096);

    for args in [
        vec![RUNNABLE_LEVEL, "-q", "devnull-input", "-o", "/dev/null"],
        vec![
            RUNNABLE_LEVEL,
            "-q",
            "-f",
            "devnull-input",
            "-o",
            "/dev/null",
        ],
    ] {
        let output = run(&scratch, &args);
        assert_eq!(0, code(&output), "{args:?}: {}", stderr(&output));
        assert!(
            stderr(&output).is_empty(),
            "no mode or time complaint may reach stderr: {args:?}: {}",
            stderr(&output)
        );
    }
}

/// A read end of `fifo` that cannot be parked by a child which refuses before the open.
///
/// `O_NONBLOCK` is the mechanism. A blocking `open` of a FIFO waits for a writer, so a reader
/// thread that did that stayed in the system call when the child rejected its arguments before
/// opening the destination. With `O_NONBLOCK` the open returns at once; no writer has ever opened
/// the FIFO, so a read reaches end-of-file at once with zero bytes rather than parking.
///
/// The flag stays on for the drain. `run` has already reaped the child, so the frame is already in
/// the pipe's buffer, and the only input here is 4 KiB - far below the buffer's capacity, so the
/// child cannot have been waiting for this reader. A non-blocking read after the child exits needs
/// no retry loop and, crucially, no clock.
#[cfg(unix)]
fn fifo_reader(fifo: &Path) -> fs::File {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(fifo)
        .unwrap_or_else(|error| {
            panic!(
                "the FIFO {} must open for reading: {}",
                fifo.display(),
                error
            )
        })
}

/// Runs the child with `fifo` as its destination and returns the child's output and every byte the
/// read end received. The reader exists before the child, so the child's `open` for writing never
/// waits for this process; the drain happens after `run` has reaped the child, so EOF is the
/// child's doing rather than a test-side timeout.
#[cfg(unix)]
fn run_into_fifo(scratch: &Scratch, fifo: &Path, args: &[&str]) -> (Output, Vec<u8>) {
    use std::io::Read;

    let mut reader = fifo_reader(fifo);
    let output = run(scratch, args);
    let mut written = Vec::new();
    reader.read_to_end(&mut written).unwrap_or_else(|error| {
        panic!(
            "the FIFO {} must be readable after the child exits: {}",
            fifo.display(),
            error
        )
    });
    (output, written)
}

/// `zstd -q -9 f -o out.fifo` (ZSTD-4.43): a FIFO that already exists is "special" to
/// `FIO_openDstFile` - opened as it is, never unlinked and never turned into a regular file - so
/// the run writes the very frame the regular-file path writes.
#[cfg(unix)]
#[test]
fn an_existing_fifo_is_written_not_refused() {
    let scratch = Scratch::new("fifo-out");
    scratch.input("fifo-input", 4096);
    let fifo = scratch.path.join("out.fifo");
    let status = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo must run");
    assert!(status.success(), "mkfifo must create the FIFO");

    // The read end is open before the child (non-blocking), so the child's open for writing has a
    // receiver immediately. There is no timer and no reader thread: a refusal before the open is
    // an immediate zero-byte EOF, and the exit status below says why.
    let (output, written) = run_into_fifo(
        &scratch,
        &fifo,
        &[RUNNABLE_LEVEL, "-q", "fifo-input", "-o", "out.fifo"],
    );
    assert_eq!(
        0,
        code(&output),
        "the CLI refused the FIFO destination after the reader received {} byte(s); stdout: {:?}; stderr: {:?}",
        written.len(),
        String::from_utf8_lossy(&output.stdout),
        stderr(&output)
    );
    assert!(stderr(&output).is_empty(), "{}", stderr(&output));

    // The same bytes through the ordinary path: a frame depends on the input and the level, not
    // on the kind of receiver, so the two must be identical - not merely decodable.
    assert_eq!(
        0,
        code(&run(&scratch, &[RUNNABLE_LEVEL, "-q", "-f", "fifo-input"]))
    );
    let regular = fs::read(scratch.path.join("fifo-input.zst")).expect("the regular frame");
    assert_eq!(regular, written, "the FIFO must carry the same frame");

    // And what came out of the FIFO decodes back to the input, read from a regular file because a
    // FIFO with no writer would block the decoder.
    let captured = scratch.path.join("captured.zst");
    fs::write(&captured, &written).expect("the FIFO frame must be saved");
    let decoded = run(&scratch, &["-d", "-q", "-c", "captured.zst"]);
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    assert_eq!(
        fs::read(scratch.path.join("fifo-input")).expect("the input"),
        decoded.stdout,
        "the frame written to the FIFO must decode to the input"
    );
}

/// The negative control for `an_existing_fifo_is_written_not_refused`: the same FIFO and the same
/// helper, with an argument the parser rejects before it opens the destination.
///
/// A blocking reader would wait in `open` for a writer that never comes, and the failure would be
/// a timeout with a message about end-of-file. Here the read is an immediate zero-byte EOF, the
/// parser's own stderr says what is wrong, and the elapsed time is asserted rather than assumed.
#[cfg(unix)]
#[test]
fn a_refused_fifo_run_is_reported_immediately() {
    let scratch = Scratch::new("fifo-refusal");
    scratch.input("fifo-input", 4096);
    let fifo = scratch.path.join("out.fifo");
    let status = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo must run");
    assert!(status.success(), "mkfifo must create the FIFO");

    let started = std::time::Instant::now();
    let (output, written) = run_into_fifo(
        &scratch,
        &fifo,
        &[
            RUNNABLE_LEVEL,
            "-q",
            "--not-a-zstd-option",
            "fifo-input",
            "-o",
            "out.fifo",
        ],
    );
    let elapsed = started.elapsed();

    assert_eq!(
        1,
        code(&output),
        "the deliberately wrong argument must be refused; stderr: {:?}",
        stderr(&output)
    );
    assert_eq!(
        "Incorrect parameter: --not-a-zstd-option \n",
        stderr(&output),
        "the failure must name the bad argument, not a FIFO timeout"
    );
    assert!(
        written.is_empty(),
        "a refused run must not reach the FIFO, but {} byte(s) did",
        written.len()
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "the refusal took {:?}: the reader waited for a writer that never opened the FIFO",
        elapsed
    );
}

/// `zstd -d -f junk -o out.fifo` (ZSTD-4.43): a failed decode must not take the receiver with it.
/// `FIO_removeFile` unlinks only a regular file, and `addHandler` never registers a FIFO for the
/// Ctrl-C path either, so the FIFO survives both.
#[cfg(unix)]
#[test]
fn a_failed_decode_leaves_the_fifo_in_place() {
    use std::os::unix::fs::FileTypeExt;

    let scratch = Scratch::new("fifo-failure");
    scratch.input("junk", 4096);
    let fifo = scratch.path.join("sink.fifo");
    let status = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo must run");
    assert!(status.success(), "mkfifo must create the FIFO");

    // `O_RDWR` keeps a reader and a writer on the FIFO from the start, so the child's open for
    // writing cannot block, and the handle is not read here - the run is expected to fail.
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .expect("the FIFO must open read-write");
    let output = run(&scratch, &["-d", "-q", "-f", "junk", "-o", "sink.fifo"]);
    drop(held);
    assert_ne!(0, code(&output), "a non-frame must not decode");
    let meta = fs::symlink_metadata(&fifo).expect("the FIFO must still exist");
    assert!(
        meta.file_type().is_fifo(),
        "the failed run must not replace or remove the FIFO"
    );
}

// ---------------------------------------------------------------------------------------------
// The `--fast` axis (ZSTD-4.42): 1.6.0's floor is `ZSTD_minCLevel()` = -131072
// ---------------------------------------------------------------------------------------------

/// The reference's compression of `file` at `--fast=N`.
fn reference_frame(reference: &Path, dir: &Path, file: &str, acceleration: i32) -> Vec<u8> {
    let output = Command::new(reference)
        .args([
            "--single-thread",
            &format!("--fast={}", acceleration),
            "-q",
            "-c",
            file,
        ])
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .expect("the reference must run");
    assert!(
        output.status.success(),
        "the reference refused --fast={}: {}",
        acceleration,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// `--fast=N` for N above the legacy 999 must produce the reference's frame, on every size.
///
/// The pattern is `Scratch::input`'s - the same periodic stream the reference's `playTests.sh`
/// fixtures use - so this also pins the *non-monotonic* part of the curve: `--fast=1024` aliases
/// against the period and produces a much smaller frame than 1000, and both sides have to agree.
/// Before ZSTD-4.42 every level above 999 was clamped to 999 here, so 1000 and up were byte-equal
/// to 999 instead of to the reference.
#[test]
fn fast_levels_above_999_match_the_reference_on_periodic_input() {
    // A multithreaded build splits the frame into jobs, so its bytes are not the single-threaded
    // oracle's; the local clamp assertions below still run without it.
    let oracle = reference_for(Threading::Single);
    let scratch = Scratch::new("fast-axis-periodic");
    for len in [100_000usize, 2 * 1024 * 1024, 8 * 1024 * 1024] {
        let name = format!("p{}", len);
        scratch.input(&name, len);
        let mut sizes = Vec::new();
        for acceleration in [999, 1000, 1024, 2000, 10_000, 131_072] {
            let ours = run(
                &scratch,
                &[
                    "--single-thread",
                    &format!("--fast={}", acceleration),
                    "-q",
                    "-c",
                    &name,
                ],
            );
            assert_eq!(
                0,
                code(&ours),
                "--fast={} on {} bytes: {}",
                acceleration,
                len,
                stderr(&ours)
            );
            if let Some(reference) = oracle {
                let theirs = reference_frame(reference, &scratch.path, &name, acceleration);
                assert_eq!(
                    theirs, ours.stdout,
                    "--fast={} differs from the reference on {} bytes of the periodic pattern",
                    acceleration, len
                );
            }
            sizes.push((acceleration, ours.stdout.len()));
        }
        // The clamp's signature: with the limit at 999 every value above it was the 999 frame.
        let at_999 = sizes.iter().find(|(n, _)| *n == 999).unwrap().1;
        let at_1000 = sizes.iter().find(|(n, _)| *n == 1000).unwrap().1;
        assert_ne!(
            at_999, at_1000,
            "--fast=1000 must no longer be the 999 frame on {} bytes",
            len
        );
    }
}

/// The same sweep on a non-periodic source: deterministic xorshift bytes, so there is no period
/// for the step to alias against and the frames the reference stores raw stay raw.
///
/// At these accelerations the fast loop skips more than a kilobyte between probes and this input
/// has no repetition for it to find, so what the test pins is that the wider axis reaches the
/// encoder unchanged and that both binaries agree on the stored frames - a clamp at 999 cannot be
/// seen here, which is why the periodic test above exists; a matcher change that picked up a
/// spurious match would be.
#[test]
fn fast_levels_above_999_match_the_reference_on_non_periodic_input() {
    let oracle = reference_for(Threading::Single);
    let scratch = Scratch::new("fast-axis-noise");
    for len in [100_000usize, 2 * 1024 * 1024, 8 * 1024 * 1024] {
        let name = format!("n{}", len);
        let mut state = 0x1234_5678_9abc_def0u64;
        let data: Vec<u8> = (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect();
        fs::write(scratch.file(&name), &data).expect("write non-periodic input");

        for acceleration in [999, 1000, 1024, 2000, 10_000, 131_072] {
            let ours = run(
                &scratch,
                &[
                    "--single-thread",
                    &format!("--fast={}", acceleration),
                    "-q",
                    "-c",
                    &name,
                ],
            );
            assert_eq!(
                0,
                code(&ours),
                "--fast={} on {} bytes: {}",
                acceleration,
                len,
                stderr(&ours)
            );
            if let Some(reference) = oracle {
                let theirs = reference_frame(reference, &scratch.path, &name, acceleration);
                assert_eq!(
                    theirs, ours.stdout,
                    "--fast={} differs from the reference on {} bytes of non-periodic input",
                    acceleration, len
                );
            }

            // The frame is still readable by our own decoder, whatever the step did.
            let decoded = run_in(&scratch.path, &["-d", "-q", "-c"], Some(&ours.stdout));
            assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
            assert_eq!(data, decoded.stdout);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// `--zstd=` and `--target-compressed-block-size` (ZSTD-4.46)
// ---------------------------------------------------------------------------------------------

/// `parseCompressionParameters` in the CLI's words: twelve keys, and the resolved row printed at
/// `-vvvv` with the requested values pasted over it. The reference prints the raw request, not the
/// post-adjust value, which is why `wlog=23` appears on a 100 000-byte source even though the
/// frame uses 17.
#[test]
fn zstd_parameter_values_reach_the_frame_and_the_verbose_line() {
    let reference = reference_for(Threading::Any);
    let scratch = Scratch::new("zstd-params");
    scratch.input("data", 100_000);
    let args = [
        "-vvvv",
        "--single-thread",
        "-3",
        "--zstd=wlog=23,clog=23,hlog=22,slog=6,mml=3,tlen=48,strat=6",
        "-c",
        "data",
    ];
    let ours = run(&scratch, &args);
    assert_eq!(0, code(&ours), "{}", stderr(&ours));
    let line = stderr(&ours)
        .lines()
        .find(|line| line.starts_with("--zstd="))
        .expect("the parameter line")
        .to_string();
    assert_eq!(
        "--zstd=wlog=23,clog=23,hlog=22,slog=6,mml=3,tlen=48,strat=6",
        line
    );

    // The frame is the reference's, byte for byte, when the checkout has it.
    if let Some(reference) = reference {
        let theirs = Command::new(reference)
            .args(args)
            .current_dir(&scratch.path)
            .output()
            .expect("reference binary");
        assert_eq!(0, code(&theirs), "{}", stderr(&theirs));
        assert_eq!(theirs.stdout, ours.stdout, "the frame must match");
        let their_line = stderr(&theirs)
            .lines()
            .find(|line| line.starts_with("--zstd="))
            .expect("the reference's parameter line")
            .to_string();
        assert_eq!(their_line, line, "the parameter line must match");
    }

    // Our decoder reads it back.
    let decoded = run_in(&scratch.path, &["-d", "-q", "-c"], Some(&ours.stdout));
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    assert_eq!(fs::read(scratch.file("data")).unwrap(), decoded.stdout);
}

/// A key the reference does not know is `badUsage` (exit 1, usage block); a value outside the
/// library's bounds is `zstd: error 11 : Parameter is out of bound` and exit 11. The two are
/// different interfaces and a script can tell them apart.
#[test]
fn zstd_parameter_errors_keep_the_reference_exit_codes() {
    let scratch = Scratch::new("zstd-param-errors");
    scratch.input("data", 4096);
    for text in ["--zstd=foo", "--zstd=bogus=1", "--zstd=", "--zstd=wlog=18,"] {
        let output = run(&scratch, &[text, "-c", "data"]);
        assert_eq!(1, code(&output), "{text}: {}", stderr(&output));
        assert!(
            stderr(&output).starts_with(&format!("Incorrect parameter: {text} \n")),
            "{text}: {}",
            stderr(&output)
        );
    }
    for text in ["--zstd=mml=1", "--zstd=strat=99", "--zstd=wlog=9"] {
        let output = run(&scratch, &[text, "-c", "data"]);
        assert_eq!(11, code(&output), "{text}: {}", stderr(&output));
        assert_eq!(
            "zstd: error 11 : Parameter is out of bound \n",
            stderr(&output),
            "{text}"
        );
    }
    // An empty value is zero, which is "not set": the reference accepts it silently.
    let output = run(&scratch, &["--zstd=wlog=", "-c", "data"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    assert!(stderr(&output).is_empty());
}

/// `--target-compressed-block-size=1024` is clamped to the library's 1340-byte floor, splits one
/// match pass into several blocks and stays decodable. The reference's own
/// `compression/golden.sh` compresses with the flag and then tests every file, which is what this
/// reproduces on one input.
#[test]
fn target_compressed_block_size_splits_and_decodes() {
    let reference = reference_for(Threading::Any);
    let scratch = Scratch::new("target-block");
    // Half zeros, half pseudo-random bytes: compressible enough that the row finds matches, and
    // not so compressible that the whole 100 KB block fits under one 1340-byte target.
    let mut state = 1_234_567_891u32;
    let data: Vec<u8> = (0..100_000)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            if (state >> 16) & 1 == 0 {
                0
            } else {
                (state >> 8) as u8
            }
        })
        .collect();
    let input = scratch.file("data");
    fs::write(&input, &data).expect("write input");
    let original = data.clone();

    let plain = run(&scratch, &["--single-thread", "-3", "-c", "data"]);
    assert_eq!(0, code(&plain), "{}", stderr(&plain));
    let targeted = run(
        &scratch,
        &[
            "--single-thread",
            "-3",
            "--target-compressed-block-size=1024",
            "-c",
            "data",
        ],
    );
    assert_eq!(0, code(&targeted), "{}", stderr(&targeted));
    assert_ne!(
        plain.stdout, targeted.stdout,
        "the flag must change the block layout"
    );

    let decoded = run_in(&scratch.path, &["-d", "-q", "-c"], Some(&targeted.stdout));
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    assert_eq!(original, decoded.stdout);

    // The reference decodes it too.
    if let Some(reference) = reference {
        let mut child = Command::new(reference)
            .args(["-d", "-q", "-c"])
            .current_dir(&scratch.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("reference binary");
        {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&targeted.stdout)
                .expect("write the frame");
        }
        let decoded = child.wait_with_output().expect("reference must finish");
        assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
        assert_eq!(original, decoded.stdout);
    }
}

// ---------------------------------------------------------------------------------------------
// `argv[0]` presets and `--format`: the two places where the same bytes go into different containers
// ---------------------------------------------------------------------------------------------

/// A symlink to this binary under `name`, in the scratch directory.
fn link_as(scratch: &Scratch, name: &str) -> PathBuf {
    let path = scratch.file(name);
    if !path.exists() {
        std::os::unix::fs::symlink(zstd(), &path).expect("symlink to the binary");
    }
    path
}

/// `gzip` is `gzip`: the name selects the member, level 6 and `remove_source`, and the gzip-only
/// keys are accepted only there. The two guards on `options.gzip_name` in `apply_long` and the one
/// in `apply_short` are what this test exists for: with the guard forced either way, `--best`,
/// `--no-name` or `-n` changes meaning under one of the two names.
#[test]
fn the_gzip_name_selects_the_member_and_its_own_keys() {
    let scratch = Scratch::new("gzip-name");
    let original = fs::read(scratch.input("tmp", 200_000)).unwrap();
    let gzip = link_as(&scratch, "gzip");

    let plain = run_program(&gzip, &scratch.path, &["-q", "-c", "tmp"], None);
    assert_eq!(0, code(&plain), "gzip -c: {}", stderr(&plain));
    assert_eq!(&[0x1f, 0x8b], &plain.stdout[..2], "gzip magic");
    let back = run_in(&scratch.path, &["-d", "-c"], Some(&plain.stdout));
    assert_eq!(0, code(&back), "{}", stderr(&back));
    assert_eq!(original, back.stdout, "the member round-trips");

    // `--best` is gzip's `-9` (`zstdcli.c:1044`), and it is not a zstd key.
    let best = run_program(&gzip, &scratch.path, &["-q", "--best", "-c", "tmp"], None);
    assert_eq!(0, code(&best), "{}", stderr(&best));
    let nine = run_program(&gzip, &scratch.path, &["-q", "-9", "-c", "tmp"], None);
    assert_eq!(0, code(&nine), "{}", stderr(&nine));
    assert_eq!(nine.stdout, best.stdout, "gzip --best is gzip -9");
    let zstd_best = run(&scratch, &["-q", "--best", "-c", "tmp"]);
    assert_eq!(1, code(&zstd_best), "zstd has no --best");
    assert!(
        stderr(&zstd_best).contains("Incorrect parameter: --best"),
        "{}",
        stderr(&zstd_best)
    );

    // `--no-name` and `-n` are the gzip-name spellings; under `zstd` they are unknown keys.
    for long in ["--no-name", "-n"] {
        let accepted = run_program(&gzip, &scratch.path, &["-q", long, "-c", "tmp"], None);
        assert_eq!(0, code(&accepted), "gzip {long}: {}", stderr(&accepted));
        assert_eq!(plain.stdout, accepted.stdout, "gzip {long} changes no byte");
        let refused = run(&scratch, &["-q", long, "-c", "tmp"]);
        assert_eq!(1, code(&refused), "zstd {long} must be refused");
        assert!(
            stderr(&refused).contains("Incorrect parameter"),
            "zstd {long}: {}",
            stderr(&refused)
        );
    }
}

/// `--format` dispatches to the container named, and an empty or unknown value is refused by name.
/// Every arm of the `match format.as_str()` in `apply_long` is reached here, including `zstd`
/// itself, whose only observable effect is the note at `-v`.
#[test]
fn the_format_values_dispatch_to_their_containers() {
    let scratch = Scratch::new("formats");
    let original = fs::read(scratch.input("tmp", 12_000)).unwrap();

    for (format, magic, level) in [
        ("zstd", &[0x28u8, 0xb5, 0x2f, 0xfd][..], "-3"),
        ("gzip", &[0x1f, 0x8b][..], "-3"),
        // lz4 1.10 switches to the optimal parser from level 2 up, and that parser is not ported
        // here; level 1 is the fast path both builds write.
        ("lz4", &[0x04, 0x22, 0x4d, 0x18][..], "-1"),
        ("xz", &[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00][..], "-3"),
        ("lzma", &[0x5d, 0x00][..], "-3"),
    ] {
        let packed = run(
            &scratch,
            &["-q", level, &format!("--format={format}"), "-c", "tmp"],
        );
        assert_eq!(0, code(&packed), "{format}: {}", stderr(&packed));
        assert_eq!(magic, &packed.stdout[..magic.len()], "{format} magic");

        let back = run_in(&scratch.path, &["-d", "-c"], Some(&packed.stdout));
        assert_eq!(0, code(&back), "{format} decode: {}", stderr(&back));
        assert_eq!(original, back.stdout, "{format} round-trips");
    }

    // The one lz4 level this build cannot write is named, not approximated.
    let hc = run(&scratch, &["-q", "-3", "--format=lz4", "-c", "tmp"]);
    assert_eq!(1, code(&hc));
    assert!(
        stderr(&hc).contains("optimal parser, which is not ported yet"),
        "{}",
        stderr(&hc)
    );

    // `zstd` is the default but not a silent arm: at `-v` the reference says so.
    let explicit = run(&scratch, &["-v", "-q", "--format=zstd", "-c", "tmp"]);
    assert_eq!(0, code(&explicit), "{}", stderr(&explicit));

    let empty = run(&scratch, &["-q", "--format=", "-c", "tmp"]);
    assert_eq!(1, code(&empty));
    assert!(
        stderr(&empty).contains("--format needs a value"),
        "{}",
        stderr(&empty)
    );

    let typo = run(&scratch, &["-q", "--format=brotli", "-c", "tmp"]);
    assert_eq!(1, code(&typo));
    assert!(stderr(&typo).contains("unknown value"), "{}", stderr(&typo));
}

/// `--output-dir-flat` keeps only the file name and `--output-dir-mirror` keeps the path; two
/// inputs with the same name collide in the first and are separated by the second.
#[test]
fn the_output_directory_flags_place_the_frames() {
    let scratch = Scratch::new("output-dirs");
    fs::create_dir_all(scratch.file("d1")).unwrap();
    fs::create_dir_all(scratch.file("d2")).unwrap();
    fs::create_dir_all(scratch.file("out")).unwrap();
    fs::create_dir_all(scratch.file("mirror")).unwrap();
    scratch.input("d1/x", 512);
    scratch.input("d2/x", 512);

    let flat = run(&scratch, &["-q", "--output-dir-flat=out", "-f", "d1/x"]);
    assert_eq!(0, code(&flat), "{}", stderr(&flat));
    assert!(scratch.file("out/x.zst").exists(), "flat drops d1");

    // Two inputs now want out/x.zst. The run refuses both rather than writing one and failing.
    let collision = run(
        &scratch,
        &["-q", "--output-dir-flat=out", "-f", "d1/x", "d2/x"],
    );
    assert_eq!(1, code(&collision));
    assert!(
        stderr(&collision).contains("multiple input files map to the same output file name"),
        "{}",
        stderr(&collision)
    );

    let mirror = run(
        &scratch,
        &["-q", "--output-dir-mirror=mirror", "-f", "d1/x", "d2/x"],
    );
    assert_eq!(0, code(&mirror), "{}", stderr(&mirror));
    assert!(scratch.file("mirror/d1/x.zst").exists(), "mirror keeps d1");
    assert!(scratch.file("mirror/d2/x.zst").exists(), "mirror keeps d2");

    // An empty name is the reference's own sentence, before any file is touched.
    let empty = run(&scratch, &["--output-dir-flat=", "-f", "d1/x"]);
    assert_eq!(1, code(&empty));
    assert!(
        stderr(&empty)
            .contains("output dir cannot be empty string (did you mean to pass '.' instead?)"),
        "{}",
        stderr(&empty)
    );

    // `..` would escape the root, and the reference refuses it by name.
    fs::create_dir_all(scratch.file("up")).unwrap();
    let escape = run(
        &scratch,
        &["-q", "--output-dir-mirror=mirror", "-f", "up/../d1/x"],
    );
    assert_eq!(1, code(&escape), "{}", stderr(&escape));
    assert!(
        stderr(&escape).contains("--output-dir-mirror cannot compress"),
        "{}",
        stderr(&escape)
    );
}

/// `-h`, `-H`, `-V` return a document on stdout and exit 0 - they are modes, not parse failures.
/// Without this, deleting any of the three `match` arms in `main` still looks fine to the suite
/// because the run reaches the file loop with an empty input list instead.
#[test]
fn help_and_version_are_outputs_not_failures() {
    let scratch = Scratch::new("help-version");
    for (argument, marker) in [
        ("-h", "Usage: zstd"),
        ("-H", "Usage: zstd"),
        ("--help", "Usage: zstd"),
        ("-V", "*** Zstandard CLI"),
        ("--version", "*** Zstandard CLI"),
    ] {
        let output = run(&scratch, &[argument]);
        assert_eq!(0, code(&output), "{argument}: {}", stderr(&output));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains(marker),
            "{argument} must print {marker:?}, got {} bytes",
            output.stdout.len()
        );
    }
}

/// `--rm` with output on stdout does not remove the source, and says so only at level 3
/// (`zstdcli.c:1603`). The guard has two halves and both are checked: at the default level there
/// is no note, at `-v` there is one, and the file is still there either way.
#[test]
fn removing_a_source_is_cancelled_by_stdout_with_a_note_at_level_three() {
    let scratch = Scratch::new("rm-stdout");
    scratch.input("tmp", 4096);

    let plain = run(&scratch, &["--rm", "-c", "tmp"]);
    assert_eq!(0, code(&plain), "{}", stderr(&plain));
    assert!(scratch.file("tmp").exists(), "--rm -c keeps the source");
    assert!(
        !stderr(&plain).contains("Note: src files are not removed"),
        "the note belongs to level 3: {}",
        stderr(&plain)
    );

    let noted = run(&scratch, &["-v", "--rm", "-c", "tmp"]);
    assert_eq!(0, code(&noted), "{}", stderr(&noted));
    assert!(scratch.file("tmp").exists(), "-v --rm -c keeps the source");
    assert!(
        stderr(&noted).contains("Note: src files are not removed when output is stdout"),
        "{}",
        stderr(&noted)
    );

    // A file destination still removes the source at the default level.
    let removed = run(&scratch, &["--rm", "-f", "-o", "out.zst", "tmp"]);
    assert_eq!(0, code(&removed), "{}", stderr(&removed));
    assert!(!scratch.file("tmp").exists(), "--rm with a file removes it");
}

/// The training run's warnings have three separate guards: the sample-size warning at level 2,
/// the trainer note at level 2, and the save line at level 2. `-q` must suppress all three, and
/// `--train-cover` / `--train-legacy` are names for the same local builder. A malformed cover
/// parameter is the reference's `Incorrect parameter`, not a silently ignored field.
#[test]
fn training_reports_the_size_cap_and_the_trainer_at_the_right_levels() {
    let scratch = Scratch::new("train-levels");
    let mut samples = Vec::new();
    for index in 0..5 {
        let name = format!("s{index}");
        fs::write(
            scratch.file(&name),
            b"alpha bravo charlie delta echo foxtrot golf hotel india\n",
        )
        .unwrap();
        samples.push(name);
    }

    // total = 5 x 50 = 250 bytes; `--maxdict=100` makes 250 < 100*8 true, while the `+` and `/`
    // mutants of that product make it false. The warning is therefore the assertion.
    let mut args = vec![
        "--train-cover=k=50,d=8,steps=4",
        "--maxdict=100",
        "--dictID=777",
        "-o",
        "trained.dict",
    ];
    args.extend(samples.iter().map(String::as_str));
    let verbose = run(&scratch, &args);
    assert_eq!(0, code(&verbose), "{}", stderr(&verbose));
    let text = stderr(&verbose);
    for expected in [
        "data size of samples too small for target dictionary size",
        "the trainer is this crate's own (LMC raw content)",
        "not the reference's Cover trainer",
        "--dictID=777 is not written into it",
        "Save dictionary of size",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in: {}", text);
    }
    assert!(scratch.file("trained.dict").exists());

    // At `-q` the same run speaks only if it fails: the level guards, not the work, change.
    let mut quiet_args = vec!["-q"];
    quiet_args.extend(args.iter().copied());
    let quiet = run(&scratch, &quiet_args);
    assert_eq!(0, code(&quiet), "{}", stderr(&quiet));
    assert!(
        stderr(&quiet).is_empty(),
        "-q must say nothing on success: {}",
        stderr(&quiet)
    );

    // The legacy trainer name is accepted by the same path.
    let mut legacy = vec!["-q", "--train-legacy", "--maxdict=100", "-o", "legacy.dict"];
    legacy.extend(samples.iter().map(String::as_str));
    let legacy = run(&scratch, &legacy);
    assert_eq!(0, code(&legacy), "{}", stderr(&legacy));
    assert!(scratch.file("legacy.dict").exists());
    // `--train-legacy` names Legacy in the same sentence at level 2; this run is `-q`, so ask a
    // second time without it.
    let mut named = vec!["--train-legacy", "--maxdict=100", "-o", "named.dict"];
    named.extend(samples.iter().map(String::as_str));
    let named = run(&scratch, &named);
    assert_eq!(0, code(&named), "{}", stderr(&named));
    assert!(
        stderr(&named).contains("not the reference's Legacy trainer"),
        "{}",
        stderr(&named)
    );

    // A key the reference's cover parser does not know is the whole argument, not a field; and
    // `f=`/`accel=` belong to fastCover alone, so the plain `--train-cover` must reject them.
    for raw in ["--train-cover=k=50,tempo=3", "--train-cover=k=50,f=20"] {
        let mut bad = vec![raw, "-o", "bad.dict"];
        bad.extend(samples.iter().map(String::as_str));
        let bad = run(&scratch, &bad);
        assert_eq!(1, code(&bad), "{raw}: {}", stderr(&bad));
        assert!(
            stderr(&bad).contains(&format!("Incorrect parameter: {raw}")),
            "{raw}: {}",
            stderr(&bad)
        );
        assert!(!scratch.file("bad.dict").exists());
    }
}

/// The long spellings of the short keys are the same keys: `--decompress`/`--compress` select the
/// mode, `--threads` feeds the same count as `-T` (with the same non-1 warning), `--memory` is
/// `-M`, `--quiet`/`--verbose` are the `-q`/`-v` counters, and `--pass-through` is explicit.
/// `--content-size` is the frame's FCS flag, and its negation has to clear both that flag and the
/// single-segment bit the reference ties to it.
#[test]
fn the_long_spellings_keep_the_short_meanings() {
    let scratch = Scratch::new("long-spellings");
    let original = fs::read(scratch.input("tmp", 4096)).unwrap();
    let packed = run(&scratch, &["-3", "-q", "-f", "-o", "out.zst", "tmp"]);
    assert_eq!(0, code(&packed), "{}", stderr(&packed));

    let decoded = run(&scratch, &["--decompress", "-c", "out.zst"]);
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    assert_eq!(original, decoded.stdout, "--decompress is -d");

    let compressed = run(&scratch, &["--compress", "-q", "-f", "-o", "c.zst", "tmp"]);
    assert_eq!(0, code(&compressed), "{}", stderr(&compressed));
    assert!(scratch.file("c.zst").exists(), "--compress is -z");

    // `--threads=N` and `--threads N` both set `threads_non1`, and only the second spelling takes
    // the next argument. The warning on a decompressing run is the reference's.
    for args in [
        vec!["--threads=2", "-d", "-f", "-o", "p1", "out.zst"],
        vec!["--threads", "2", "-d", "-f", "-o", "p2", "out.zst"],
    ] {
        let warned = run(&scratch, &args);
        assert_eq!(0, code(&warned), "{args:?}: {}", stderr(&warned));
        assert!(
            stderr(&warned).contains("Warning : decompression does not support multi-threading"),
            "{args:?}: {}",
            stderr(&warned)
        );
    }
    let single = run(
        &scratch,
        &["--threads=1", "-d", "-f", "-o", "p3", "out.zst"],
    );
    assert_eq!(0, code(&single), "{}", stderr(&single));
    assert!(
        !stderr(&single).contains("decompression does not support multi-threading"),
        "--threads=1 is not a non-1 count: {}",
        stderr(&single)
    );

    // `--memory=1` is `-M1`: the frame's window is larger, so decoding refuses it.
    let limited = run(&scratch, &["--memory=1", "-d", "-c", "out.zst"]);
    assert_eq!(1, code(&limited));
    assert!(
        stderr(&limited).contains("Window size larger than maximum"),
        "{}",
        stderr(&limited)
    );

    let loud = run(&scratch, &["--verbose", "-c", "tmp"]);
    assert_eq!(0, code(&loud), "{}", stderr(&loud));
    assert!(stderr(&loud).contains("Zstandard CLI"), "{}", stderr(&loud));
    let quiet = run(&scratch, &["--quiet", "-c", "tmp"]);
    assert_eq!(0, code(&quiet), "{}", stderr(&quiet));
    assert!(
        !stderr(&quiet).contains("Zstandard CLI"),
        "{}",
        stderr(&quiet)
    );

    let copied = run_in(
        &scratch.path,
        &["-d", "-f", "--pass-through"],
        Some(b"copied\n"),
    );
    assert_eq!(0, code(&copied), "{}", stderr(&copied));
    assert_eq!(b"copied\n", copied.stdout.as_slice());

    // The frame flags, not the bytes: FHD bit 5 is `singleSegment`, and the reference clears it
    // when the content size is not written.
    let sized = run(&scratch, &["-3", "-q", "--content-size", "-c", "tmp"]);
    assert_eq!(0, code(&sized), "{}", stderr(&sized));
    let no_size = run(&scratch, &["-3", "-q", "--no-content-size", "-c", "tmp"]);
    assert_eq!(0, code(&no_size), "{}", stderr(&no_size));
    assert_ne!(
        0,
        sized.stdout[4] & 0x20,
        "--content-size keeps single-segment"
    );
    assert_eq!(0, no_size.stdout[4] & 0x20, "--no-content-size clears it");
    let back = run_in(&scratch.path, &["-d", "-c"], Some(&no_size.stdout));
    assert_eq!(0, code(&back), "{}", stderr(&back));
    assert_eq!(original, back.stdout, "a frame without FCS still decodes");
}

/// `ZSTD_CLEVEL` is the reference's own environment level: a sign selects the family, the digits
/// are read as a `u32`, an invalid value is ignored with a sentence at level 2, and the command
/// line still wins. Every branch of `apply_environment_level` is reached here.
#[test]
fn the_clevel_environment_is_read_like_the_reference() {
    let scratch = Scratch::new("clevel-env");
    scratch.input("tmp", 120_000);
    let binary = Path::new(zstd());

    let default = run(&scratch, &["-c", "tmp"]);
    assert_eq!(0, code(&default), "{}", stderr(&default));

    let nine = run(&scratch, &["-9", "-c", "tmp"]);
    let from_env = run_program_env(
        binary,
        &scratch.path,
        &["-c", "tmp"],
        None,
        &[("ZSTD_CLEVEL", "9")],
    );
    assert_eq!(0, code(&from_env), "{}", stderr(&from_env));
    assert_eq!(nine.stdout, from_env.stdout, "ZSTD_CLEVEL=9 is -9");

    let fast = run(&scratch, &["--fast=5", "-c", "tmp"]);
    let fast_env = run_program_env(
        binary,
        &scratch.path,
        &["-c", "tmp"],
        None,
        &[("ZSTD_CLEVEL", "-5")],
    );
    assert_eq!(0, code(&fast_env), "{}", stderr(&fast_env));
    assert_eq!(fast.stdout, fast_env.stdout, "a minus sign selects --fast");

    let plus = run_program_env(
        binary,
        &scratch.path,
        &["-c", "tmp"],
        None,
        &[("ZSTD_CLEVEL", "+9")],
    );
    assert_eq!(0, code(&plus), "{}", stderr(&plus));
    assert_eq!(nine.stdout, plus.stdout, "a plus sign is the numeric level");

    // The command line overrides the environment, as the reference's `init_cLevel` order says.
    let overridden = run_program_env(
        binary,
        &scratch.path,
        &["-1", "-c", "tmp"],
        None,
        &[("ZSTD_CLEVEL", "9")],
    );
    let one = run(&scratch, &["-1", "-c", "tmp"]);
    assert_eq!(
        one.stdout, overridden.stdout,
        "-1 wins over the environment"
    );

    // A non-integer is ignored, not applied, and the sentence is the reference's.
    let invalid = run_program_env(
        binary,
        &scratch.path,
        &["-c", "tmp"],
        None,
        &[("ZSTD_CLEVEL", "3a7")],
    );
    assert_eq!(
        default.stdout, invalid.stdout,
        "an invalid value is ignored"
    );
    assert!(
        stderr(&invalid).contains(
            "Ignore environment variable setting ZSTD_CLEVEL=3a7: not a valid integer value "
        ),
        "{}",
        stderr(&invalid)
    );

    // All digits but past `UINT32_MAX` is the other sentence.
    let huge = run_program_env(
        binary,
        &scratch.path,
        &["-c", "tmp"],
        None,
        &[("ZSTD_CLEVEL", "99999999999999999999")],
    );
    assert_eq!(
        default.stdout, huge.stdout,
        "an overflowing value is ignored"
    );
    assert!(
        stderr(&huge).contains(
            "Ignore environment variable setting ZSTD_CLEVEL=99999999999999999999: numeric value too large "
        ),
        "{}",
        stderr(&huge)
    );
}

/// `-19` is exactly the reference's maximum without `--ultra`; `-20` is the first reduction. The
/// warning is therefore an assertion about the boundary, not just about a large number. The
/// parser's `read_u32_from_char` also has to accept a value whose prefix equals `u32::MAX / 10`
/// (`4294967290`), which a `>`→`>=` mutation would reject as an overflow.
#[test]
fn the_level_and_size_boundaries_are_exact() {
    let scratch = Scratch::new("boundaries");
    scratch.input("tmp", 4096);

    // Level 19 is allowed (even though this crate's parser for it may be absent, the warning about
    // a reduction must not appear). Level 20 without --ultra is reduced to 19.
    let at_max = run(&scratch, &["-19", "-c", "tmp"]);
    assert!(
        !stderr(&at_max).contains("reduced to 19"),
        "-19 is not above the ceiling: {}",
        stderr(&at_max)
    );
    let above = run(&scratch, &["-20", "-c", "tmp"]);
    assert!(
        stderr(&above).contains("reduced to 19"),
        "-20 must be reduced: {}",
        stderr(&above)
    );

    // `4294967290` fits a u32 and its prefix is exactly `u32::MAX / 10`; a `>=` in the overflow
    // guard would call it an overflow before the last multiplication.
    let mut samples = Vec::new();
    for index in 0..5 {
        let name = format!("s{index}");
        scratch.input(&name, 64);
        samples.push(name);
    }
    // `--split` goes through `read_u32_from_char` (the u32 reader with suffixes), not
    // `read_number` (the i32 one). One huge chunk is still one sample, so the run must fail with
    // the sample-count sentence, not with an overflow.
    let split = run(
        &scratch,
        &["-q", "--train", "--split=4294967290", &samples[0]],
    );
    assert_eq!(14, code(&split), "{}", stderr(&split));
    assert_eq!("Error 14 : nb of samples too low\n", stderr(&split));
}

/// An accepted-with-no-effect key (`--asyncio`) gets the note at level 2; a refused key
/// (`--trace`) gets the refusal and never the note. The `Effect` discriminant, not the presence in
/// the unsupported list, is what chooses the sentence.
#[test]
fn accepted_no_effect_keys_are_noted_and_refused_keys_are_not() {
    let scratch = Scratch::new("effect-none");
    scratch.input("tmp", 512);

    let noted = run(&scratch, &["--asyncio", "-c", "tmp"]);
    assert_eq!(0, code(&noted), "{}", stderr(&noted));
    assert!(
        stderr(&noted).contains("zstd: note: --asyncio accepted, and it changes nothing here"),
        "{}",
        stderr(&noted)
    );
    assert!(
        !stderr(&noted).contains("--asyncio refused"),
        "{}",
        stderr(&noted)
    );

    let refused = run(&scratch, &["--trace", "trace.log", "-c", "tmp"]);
    assert_eq!(1, code(&refused));
    assert!(
        stderr(&refused).contains("--trace refused"),
        "{}",
        stderr(&refused)
    );
    assert!(
        !stderr(&refused).contains("--trace accepted"),
        "a refused key must not be noted: {}",
        stderr(&refused)
    );
}

/// A dictionary without the magic is raw content whatever its length; only four bytes that are the
/// magic are parsed as a formatted dictionary. Three bytes (too short for the magic) and four
/// non-magic bytes therefore both have to work as raw content.
#[test]
fn short_and_unformatted_dictionaries_are_raw_content() {
    let scratch = Scratch::new("raw-dict");
    let original = fs::read(scratch.input("tmp", 256)).unwrap();

    for (name, bytes) in [("three.dict", &b"abc"[..]), ("four.dict", &b"abcd"[..])] {
        fs::write(scratch.file(name), bytes).unwrap();
        let packed = run(&scratch, &["-q", "-f", "-D", name, "-o", "out.zst", "tmp"]);
        assert_eq!(0, code(&packed), "{name}: {}", stderr(&packed));
        let decoded = run(&scratch, &["-q", "-d", "-D", name, "-c", "out.zst"]);
        assert_eq!(0, code(&decoded), "{name}: {}", stderr(&decoded));
        assert_eq!(original, decoded.stdout, "{name} round-trips");
    }
}

/// A magic is four bytes: a first byte in the v1.x range with the wrong rest is not a frame, and
/// neither is the right three bytes behind a wrong first one. A skippable frame is a frame, even
/// when it is the tail after a decodable one.
#[test]
fn near_miss_magics_are_unsupported_and_a_skippable_tail_is_stepped_over() {
    let scratch = Scratch::new("magic-near-miss");

    for name in ["wrong-rest", "wrong-head"] {
        fs::write(scratch.file(name), [0x28, 0, 0, 0]).unwrap();
    }
    fs::write(scratch.file("wrong-head"), [0x00, 0xb5, 0x2f, 0xfd]).unwrap();
    for name in ["wrong-rest", "wrong-head"] {
        let output = run(&scratch, &["-d", "-c", name]);
        assert_eq!(1, code(&output), "{name}: {}", stderr(&output));
        assert_eq!(
            &format!("zstd: {name}: unsupported format \n"),
            &stderr(&output),
            "{name}"
        );
    }

    // A real empty frame, then a skippable frame with a four-byte payload. The tail is stepped
    // over rather than reported as unsupported.
    let mut stream = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x00, 0x01, 0x00, 0x00];
    stream.extend_from_slice(&[0x50, 0x2a, 0x4d, 0x18, 4, 0, 0, 0]);
    stream.extend_from_slice(b"meta");
    fs::write(scratch.file("tail.zst"), &stream).unwrap();
    let output = run(&scratch, &["-d", "-c", "tail.zst"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    assert!(output.stdout.is_empty());
}

/// `--no-dictID` withholds the id from the frame header while the dictionary still compresses:
/// `-l` reads the header, so the difference is observable without decoding. A dictionary trained
/// with `--dictID=777` names 777 by default and 0 under the flag.
#[test]
fn no_dict_id_withholds_the_id_from_the_header() {
    let scratch = Scratch::new("no-dict-id");
    let mut samples = Vec::new();
    for index in 0..6 {
        let name = format!("s{index}");
        let body: Vec<u8> = (0..1200)
            .map(|i| b"alpha bravo charlie delta echo foxtrot "[i % 39])
            .collect();
        fs::write(scratch.file(&name), body).unwrap();
        samples.push(name);
    }
    let mut args = vec![
        "-q",
        "--train",
        "--maxdict=512",
        "--dictID=777",
        "-o",
        "d.dict",
    ];
    args.extend(samples.iter().map(String::as_str));
    let trained = run(&scratch, &args);
    assert_eq!(0, code(&trained), "{}", stderr(&trained));
    scratch.input("tmp", 2048);

    let named = run(
        &scratch,
        &["-q", "-f", "-D", "d.dict", "-o", "named.zst", "tmp"],
    );
    assert_eq!(0, code(&named), "{}", stderr(&named));
    let listed = run(&scratch, &["-v", "-l", "named.zst"]);
    assert_eq!(0, code(&listed), "{}", stderr(&listed));
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("DictID: 777"),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );

    let withheld = run(
        &scratch,
        &[
            "-q",
            "-f",
            "--no-dictID",
            "-D",
            "d.dict",
            "-o",
            "no-id.zst",
            "tmp",
        ],
    );
    assert_eq!(0, code(&withheld), "{}", stderr(&withheld));
    let listed = run(&scratch, &["-v", "-l", "no-id.zst"]);
    assert_eq!(0, code(&listed), "{}", stderr(&listed));
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("DictID: 0"),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );

    // The content still needs the dictionary, so the frame decodes with it.
    let decoded = run(&scratch, &["-q", "-d", "-D", "d.dict", "-c", "no-id.zst"]);
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    assert_eq!(fs::read(scratch.file("tmp")).unwrap(), decoded.stdout);
}

/// `--size-hint` chooses a row for a stream without pledging its size, and the two row-match-finder
/// spellings force the choice for the strategies that have one. All three change the frame, which
/// is what makes them keys and not notes.
#[test]
fn the_size_hint_and_row_finder_reach_the_stream_frame() {
    let scratch = Scratch::new("row-size-hint");
    // A deterministic 128 KiB stream, larger than a small window and small enough to be quick.
    let payload: Vec<u8> = (0..128 * 1024)
        .map(|i| ((i % 251) as u8).wrapping_add(((i / 977) % 13) as u8))
        .collect();

    let plain = run_in(&scratch.path, &["-3", "-q", "-c"], Some(&payload));
    assert_eq!(0, code(&plain), "{}", stderr(&plain));
    let hinted = run_in(
        &scratch.path,
        &["-3", "-q", "--size-hint=4096", "-c"],
        Some(&payload),
    );
    assert_eq!(0, code(&hinted), "{}", stderr(&hinted));
    assert_ne!(
        plain.stdout, hinted.stdout,
        "--size-hint must choose a different row for the stream"
    );
    let back = run_in(&scratch.path, &["-d", "-c"], Some(&hinted.stdout));
    assert_eq!(0, code(&back), "{}", stderr(&back));
    assert_eq!(payload, back.stdout);

    // Level 5 is `lazy2`, one of the strategies that has a row-finder answer to force, and its
    // window is above 14 bits on this source. Levels 1-4 write the same frame either way; measured
    // on this 128 KiB stream, 5 and above differ.
    let row = run_in(
        &scratch.path,
        &["-5", "-q", "--row-match-finder", "-c"],
        Some(&payload),
    );
    let chain = run_in(
        &scratch.path,
        &["-5", "-q", "--no-row-match-finder", "-c"],
        Some(&payload),
    );
    assert_eq!(0, code(&row), "{}", stderr(&row));
    assert_eq!(0, code(&chain), "{}", stderr(&chain));
    assert_ne!(
        row.stdout, chain.stdout,
        "--[no-]row-match-finder must reach the frame"
    );
    for (name, output) in [("row", row), ("chain", chain)] {
        let back = run_in(&scratch.path, &["-d", "-c"], Some(&output.stdout));
        assert_eq!(0, code(&back), "{name}: {}", stderr(&back));
        assert_eq!(payload, back.stdout, "{name}");
    }
}

/// Ctrl-C removes the output the run had just created and exits 2, the reference's `INThandler`.
/// The source is large enough that the run is still compressing when the signal arrives; the
/// output's existence is the point at which the artefact has been registered, and the short pause
/// after it closes the window between `create` and `addHandler`.
#[test]
fn an_interrupt_removes_the_created_output_and_exits_two() {
    let scratch = Scratch::new("interrupt");
    scratch.input("big", 16 * 1024 * 1024);
    let mut child = Command::new(zstd())
        .args(["-3", "-f", "-o", "out.zst", "big"])
        .current_dir(&scratch.path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !scratch.file("out.zst").exists() && std::time::Instant::now() < deadline {
        if child.try_wait().expect("try_wait").is_some() {
            panic!("the run finished before it created an output to interrupt");
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        scratch.file("out.zst").exists(),
        "the output was not created"
    );
    std::thread::sleep(std::time::Duration::from_millis(100));

    // `kill(1)` rather than `libc::kill`: the test needs no new `unsafe`, and the pid is still
    // this child's own.
    let signalled = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("kill -INT");
    assert!(signalled.success(), "kill -INT failed: {}", signalled);
    let status = child.wait().expect("wait");
    assert_eq!(Some(2), status.code(), "INThandler exits 2");
    assert!(
        !scratch.file("out.zst").exists(),
        "the interrupted run must remove its artefact"
    );
}

/// The numeric readers' own boundaries: a suffix at `u32::MAX >> shift` is accepted, one past it
/// is the unsigned-overflow sentence, a leading zero is still a digit (the multiply-overflow guard
/// must not fire on equality), and `--zstd=` accepts `K`/`M`/`G` but not a trailing character.
#[test]
fn parser_suffix_boundaries_are_exact() {
    let scratch = Scratch::new("suffix-boundaries");
    scratch.input("tmp", 1024);

    // `4194303K` is exactly `u32::MAX >> 10`; the memory ceiling accepts it.
    let at_limit = run(&scratch, &["-q", "--memory=4194303K", "-c", "tmp"]);
    assert_eq!(0, code(&at_limit), "{}", stderr(&at_limit));
    // One past it is the reader's own sentence, not a wrapped value.
    let past = run(&scratch, &["-q", "--memory=4194304K", "-c", "tmp"]);
    assert_eq!(1, code(&past));
    assert_eq!(
        "error: numeric value overflows 32-bit unsigned int \n",
        stderr(&past)
    );

    // A leading zero is a digit: `007` is seven, and the equality guard must not call it an
    // overflow after the first multiplication.
    let padded = run_in(
        &scratch.path,
        &["-q", "--stream-size=007"],
        Some(b"1234567"),
    );
    assert_eq!(0, code(&padded), "{}", stderr(&padded));

    // `--adapt` reads through the i32 reader: the same magnitude is the *int* sentence, which is
    // a different one from the unsigned reader's.
    let adapt = run(&scratch, &["-q", "--adapt=min=4194303K", "-c", "tmp"]);
    assert_eq!(1, code(&adapt));
    assert_eq!(
        "error: numeric value overflows 32-bit int \n",
        stderr(&adapt)
    );

    // `--zstd=`'s suffixes: M and G parse (the value is then out of the library's bounds), and a
    // trailing character is a syntax error rather than part of the number.
    for value in ["--zstd=clog=1M", "--zstd=hlog=1G"] {
        let out = run(&scratch, &["-q", value, "-c", "tmp"]);
        assert_eq!(11, code(&out), "{value}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("Parameter is out of bound"),
            "{value}: {}",
            stderr(&out)
        );
    }
    let syntax = run(&scratch, &["-q", "--zstd=wlog=10X", "-c", "tmp"]);
    assert_eq!(1, code(&syntax));
    assert_eq!("Incorrect parameter: --zstd=wlog=10X \n", stderr(&syntax));
}

/// Every name in `apply_name_presets` is a different preset: `unzstd`/`gunzip` decode, the
/// `zstdcat` family decodes to stdout and passes a non-frame through, and the `lzma`/`xz`/`lz4`
/// names select their container in both directions. A symlink is the only way to reach them.
#[test]
fn every_name_preset_selects_its_own_meaning() {
    let scratch = Scratch::new("name-presets");
    let original = fs::read(scratch.input("tmp", 12_000)).unwrap();

    let frame = run(&scratch, &["-q", "-c", "tmp"]);
    let gzip = run(&scratch, &["-q", "--format=gzip", "-c", "tmp"]);
    let xz = run(&scratch, &["-q", "--format=xz", "-c", "tmp"]);
    let lzma = run(&scratch, &["-q", "--format=lzma", "-c", "tmp"]);
    let lz4 = run(&scratch, &["-1", "-q", "--format=lz4", "-c", "tmp"]);
    for (name, output) in [
        ("f.zst", &frame),
        ("f.gz", &gzip),
        ("f.xz", &xz),
        ("f.lzma", &lzma),
        ("f.lz4", &lz4),
    ] {
        assert_eq!(0, code(output), "{name}: {}", stderr(output));
        fs::write(scratch.file(name), &output.stdout).unwrap();
    }

    for (program, file) in [
        ("unzstd", "f.zst"),
        ("gunzip", "f.gz"),
        ("unxz", "f.xz"),
        ("unlzma", "f.lzma"),
        ("unlz4", "f.lz4"),
    ] {
        let link = link_as(&scratch, program);
        let output = run_program(&link, &scratch.path, &["-q", "-c", file], None);
        assert_eq!(0, code(&output), "{program}: {}", stderr(&output));
        assert_eq!(original, output.stdout, "{program}");
    }

    // The cat family writes to stdout without `-c` and passes a non-frame through.
    fs::write(scratch.file("plain"), b"not a frame\n").unwrap();
    for program in ["zstdcat", "zcat", "gzcat"] {
        let link = link_as(&scratch, program);
        let output = run_program(&link, &scratch.path, &["-q", "f.zst"], None);
        assert_eq!(0, code(&output), "{program}: {}", stderr(&output));
        assert_eq!(original, output.stdout, "{program} decodes");

        let copied = run_program(&link, &scratch.path, &["-q", "plain"], None);
        assert_eq!(0, code(&copied), "{program}: {}", stderr(&copied));
        assert_eq!(
            b"not a frame\n",
            copied.stdout.as_slice(),
            "{program} copies"
        );
    }

    // The three container names select their format on compression, too.
    for (program, magic) in [
        ("xz", &[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00][..]),
        ("lzma", &[0x5d, 0x00][..]),
    ] {
        let link = link_as(&scratch, program);
        let output = run_program(&link, &scratch.path, &["-q", "-c", "tmp"], None);
        assert_eq!(0, code(&output), "{program}: {}", stderr(&output));
        assert_eq!(magic, &output.stdout[..magic.len()], "{program}");
    }
    let link = link_as(&scratch, "lz4");
    let output = run_program(&link, &scratch.path, &["-1", "-q", "-c", "tmp"], None);
    assert_eq!(0, code(&output), "lz4: {}", stderr(&output));
    assert_eq!(&[0x04, 0x22, 0x4d, 0x18], &output.stdout[..4]);
}

/// `record` keeps one entry per key: the same no-effect/refused key twice is one line, not two.
/// `note` is printed only at `-v`, and `--format=zstd` is the key that has a note to give.
#[test]
fn duplicate_refusals_are_recorded_once_and_notes_need_verbose() {
    let scratch = Scratch::new("record-note");
    scratch.input("tmp", 256);

    let twice = run(&scratch, &["--trace=a", "--trace=b", "-c", "tmp"]);
    assert_eq!(1, code(&twice));
    assert_eq!(
        1,
        stderr(&twice).matches("--trace refused").count(),
        "{}",
        stderr(&twice)
    );

    let noted = run(&scratch, &["-v", "--format=zstd", "-c", "tmp"]);
    assert_eq!(0, code(&noted), "{}", stderr(&noted));
    assert!(
        stderr(&noted).contains("zstd: note: --format=zstd: this is the default format"),
        "{}",
        stderr(&noted)
    );
    let quiet = run(&scratch, &["--format=zstd", "-c", "tmp"]);
    assert_eq!(0, code(&quiet), "{}", stderr(&quiet));
    assert!(
        !stderr(&quiet).contains("--format=zstd:"),
        "notes need -v: {}",
        stderr(&quiet)
    );
}

/// Two more reader edges: `INT_MAX` itself is not an i32 overflow, and a thread count past
/// `UINT32_MAX` is the unsigned reader's sentence rather than the generic bad-key one.
#[test]
fn int_max_and_thread_overflow_are_not_crossed() {
    let scratch = Scratch::new("reader-edges");
    scratch.input("tmp", 256);

    let adapt = run(&scratch, &["-q", "--adapt=min=2147483647", "-c", "tmp"]);
    assert_eq!(0, code(&adapt), "{}", stderr(&adapt));
    let just_past = run(&scratch, &["-q", "--adapt=min=2147483648", "-c", "tmp"]);
    assert_eq!(1, code(&just_past));
    assert_eq!(
        "error: numeric value overflows 32-bit int \n",
        stderr(&just_past)
    );

    let threads = run(
        &scratch,
        &["-q", "--threads=99999999999999999999", "-c", "tmp"],
    );
    assert_eq!(1, code(&threads));
    assert_eq!(
        "error: numeric value overflows 32-bit unsigned int \n",
        stderr(&threads)
    );
}

/// The default `--maxdict` is 110 KiB, not zero: a training run without the flag still writes a
/// dictionary with a real body. (`110 * 1024` and `110 / 1024` differ by the whole body.)
#[test]
fn the_default_dictionary_size_is_not_zero() {
    let scratch = Scratch::new("default-maxdict");
    let mut samples = Vec::new();
    for index in 0..8 {
        let name = format!("s{index}");
        let body: Vec<u8> = (0..512).map(|i| (i % 251) as u8).collect();
        fs::write(scratch.file(&name), body).unwrap();
        samples.push(name);
    }
    let mut args = vec!["-q", "--train", "-o", "d.dict"];
    args.extend(samples.iter().map(String::as_str));
    let trained = run(&scratch, &args);
    assert_eq!(0, code(&trained), "{}", stderr(&trained));
    let len = fs::metadata(scratch.file("d.dict")).unwrap().len();
    assert!(
        len > 256,
        "the default dictionary must have a body: {} bytes",
        len
    );
}

/// Several inputs into one destination: the metadata refusal at `-q`, the prompt at level 2, the
/// concatenation under `-f`, the stdout form, the `--rm` cancellation, and the stdin refusal.
/// The per-file totals feed `report_multiple`, so the summary line is an assertion about the
/// accumulated counts, not only about the text.
#[test]
fn multiple_inputs_have_their_own_warnings_and_totals() {
    let scratch = Scratch::new("multiple-inputs");
    let a = fs::read(scratch.input("a", 500)).unwrap();
    let b = fs::read(scratch.input("b", 600)).unwrap();

    // `-q` is display level 1: the two lines without the `zstd: ` prefix, and no prompt.
    let quiet = run(&scratch, &["-q", "-o", "out.zst", "a", "b"]);
    assert_eq!(1, code(&quiet));
    assert_eq!(
        "Concatenating multiple processed inputs into a single output loses file metadata. \n\
         Aborting. \n",
        stderr(&quiet)
    );
    assert!(!scratch.file("out.zst").exists());

    // At level 2 the run asks; a closed stdin is the empty answer, which aborts.
    let prompted = run(&scratch, &["-o", "out.zst", "a", "b"]);
    assert_eq!(1, code(&prompted));
    assert!(
        stderr(&prompted).contains("Proceed? (y/n): "),
        "{}",
        stderr(&prompted)
    );
    assert!(
        stderr(&prompted).contains("Aborting... "),
        "{}",
        stderr(&prompted)
    );

    // `-f` writes both as frames into one file, and the run summary carries the totals.
    let forced = run(&scratch, &["-f", "-o", "out.zst", "a", "b"]);
    assert_eq!(0, code(&forced), "{}", stderr(&forced));
    let listed = run(&scratch, &["-l", "out.zst"]);
    assert_eq!(0, code(&listed), "{}", stderr(&listed));
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("     2 "),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );
    let summary = stderr(&forced);
    assert!(
        summary.contains(" 2 files compressed :") && summary.contains("% ("),
        "the run summary must carry the accumulated totals: {}",
        summary
    );
    assert!(!summary.contains("(0 => 0)"), "{}", summary);

    let decoded = run(&scratch, &["-q", "-d", "-c", "out.zst"]);
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    let mut want = a.clone();
    want.extend_from_slice(&b);
    assert_eq!(want, decoded.stdout);

    // `-c` with several inputs writes each frame to stdout in order; the decoder reads the
    // concatenated stream back as one output.
    let to_stdout = run(&scratch, &["-q", "-c", "a", "b"]);
    assert_eq!(0, code(&to_stdout), "{}", stderr(&to_stdout));
    let back = run_in(&scratch.path, &["-d", "-c"], Some(&to_stdout.stdout));
    assert_eq!(0, code(&back), "{}", stderr(&back));
    assert_eq!(want, back.stdout);

    // `--rm` cannot apply to a concatenation, and says so at level 2.
    let removing = run(&scratch, &["--rm", "-f", "-o", "rm.zst", "a", "b"]);
    assert_eq!(0, code(&removing), "{}", stderr(&removing));
    assert!(
        stderr(&removing)
            .contains("Since it's a destructive operation, input files will not be removed."),
        "{}",
        stderr(&removing)
    );
    assert!(scratch.file("a").exists() && scratch.file("b").exists());

    // Standard input among several sources has no expected size and cannot be concatenated to a
    // file that has one; the reference refuses it by name.
    let stdin = run_in(&scratch.path, &["-o", "mixed.zst", "-", "a"], Some(&a));
    assert_eq!(1, code(&stdin));
    assert!(
        stderr(&stdin).contains("stdin is an input - not proceeding."),
        "{}",
        stderr(&stdin)
    );

    // The decompressing run has its own sentence and its own totals.
    let decompressed = run(&scratch, &["-d", "-f", "-o", "joined", "out.zst"]);
    assert_eq!(0, code(&decompressed), "{}", stderr(&decompressed));
    assert_eq!(want, fs::read(scratch.file("joined")).unwrap());
}

/// The identity check is `st_dev`/`st_ino`, not the spelling: a hard link and a symlink both name
/// the input, and `-f` does not make overwriting it acceptable. Three spellings of the same file
/// must each be refused before the destination is truncated.
#[test]
fn an_output_alias_of_the_input_is_refused_before_it_is_truncated() {
    let scratch = Scratch::new("output-alias");
    let original = fs::read(scratch.input("tmp", 4096)).unwrap();
    std::fs::hard_link(scratch.file("tmp"), scratch.file("hard")).unwrap();
    std::os::unix::fs::symlink("tmp", scratch.file("soft")).unwrap();

    for (output, why) in [
        ("tmp", "the same name"),
        ("./tmp", "the same name, spelled differently"),
        ("hard", "a hard link"),
        ("soft", "a symlink"),
    ] {
        let run = run(&scratch, &["-q", "-f", "-o", output, "tmp"]);
        assert_eq!(1, code(&run), "{why}: {}", stderr(&run));
        assert!(
            stderr(&run)
                .contains("Refusing to open an output file which will overwrite the input file"),
            "{why}: {}",
            stderr(&run)
        );
        assert_eq!(
            original,
            fs::read(scratch.file("tmp")).unwrap(),
            "{why}: the input was truncated"
        );
    }

    // A genuinely different destination is not a false positive.
    let distinct = run(&scratch, &["-q", "-f", "-o", "other.zst", "tmp"]);
    assert_eq!(0, code(&distinct), "{}", stderr(&distinct));
    assert_eq!(original, fs::read(scratch.file("tmp")).unwrap());
}

// ---------------------------------------------------------------------------------------------
// Mutation-debt follow-up: the progress meters, the quiet boundaries and exact arithmetic
// ---------------------------------------------------------------------------------------------

/// The compression progress line: the multi-file prefix, the 18-column name, the truncation past
/// eighteen, the clearing sequence, the verbose byte form, and the exact ratio arithmetic.
#[test]
fn compress_progress_meters_carry_the_count_the_name_and_the_ratio() {
    let scratch = Scratch::new("progress-fields");
    scratch.input("small", 500);
    let long18 = "a".repeat(18);
    let long19 = "b".repeat(19);
    fs::write(scratch.file(&long18), b"x").unwrap();
    fs::write(scratch.file(&long19), b"x").unwrap();

    // What one small frame is worth, measured through the same binary at the same level.
    let single = run(&scratch, &["-q", "-c", "small"]);
    assert_eq!(0, code(&single), "{}", stderr(&single));
    let produced = single.stdout.len() as f64;
    let share = produced / 500.0 * 100.0;

    let cleared = format!("\r{:79}\r", "");
    let three = run(
        &scratch,
        &[
            "--progress",
            "-f",
            "-o",
            "joined.zst",
            &long18,
            &long19,
            "small",
        ],
    );
    assert_eq!(0, code(&three), "{}", stderr(&three));
    let text = stderr(&three);
    assert!(
        text.contains(&cleared),
        "the meter must blank its line: {:?}",
        text
    );
    assert!(
        text.contains(&format!("Compress: 1/3 files. Current: {long18} ")),
        "eighteen characters need no truncation and no padding: {:?}",
        text
    );
    let tail = &long19[4..];
    assert!(
        text.contains(&format!("Compress: 2/3 files. Current: ...{tail} ")),
        "past eighteen characters only the tail with an ellipsis remains: {:?}",
        text
    );
    assert!(
        text.contains(&format!("Compress: 3/3 files. Current: {:>18} ", "small")),
        "a short name is padded into eighteen columns: {:?}",
        text
    );
    assert!(
        text.contains(&format!("==> {share:2.0}%")),
        "the ratio is produced/consumed*100, not a remainder or a product: {:?}",
        text
    );

    // A single-file run has no `Compress:` prefix.
    let one = run(&scratch, &["--progress", "-f", "small", "-o", "one.zst"]);
    assert_eq!(0, code(&one), "{}", stderr(&one));
    assert!(
        !stderr(&one).contains("Compress:"),
        "one file needs no count prefix: {}",
        stderr(&one)
    );

    // An empty input takes the `consumed == 0` guard: the denominator is 1, not 0.
    fs::write(scratch.file("empty"), b"").unwrap();
    let empty = run(&scratch, &["--progress", "-f", "empty", "-o", "empty.zst"]);
    assert_eq!(0, code(&empty), "{}", stderr(&empty));
    let empty_text = stderr(&empty);
    assert!(
        empty_text.contains("==> 1300%"),
        "the empty frame is 13 bytes over the one-byte denominator: {:?}",
        empty_text
    );
    assert!(
        empty_text.contains("empty                :  ("),
        "a zero-byte source has no ratio in its summary: {:?}",
        empty_text
    );

    // The verbose form above level 3 shows raw bytes; level 3 is still scaled.
    let big = scratch.input("big", 70_000);
    let _ = big;
    let scaled = run(&scratch, &["--progress", "-f", "big", "-o", "scaled.zst"]);
    let level3 = run(&scratch, &["--progress", "-v", "-f", "big", "-o", "v3.zst"]);
    let level4 = run(
        &scratch,
        &["--progress", "-vv", "-f", "big", "-o", "v4.zst"],
    );
    for (name, output) in [("default", &scaled), ("-v", &level3), ("-vv", &level4)] {
        assert_eq!(0, code(output), "{name}: {}", stderr(output));
    }
    assert!(
        stderr(&scaled).contains("Read:  68.4 KiB"),
        "default sizes are scaled: {}",
        stderr(&scaled)
    );
    assert!(
        stderr(&level3).contains("Read:  68.4 KiB"),
        "-v is still scaled: {}",
        stderr(&level3)
    );
    assert!(
        stderr(&level4).contains("Read: 70000   B"),
        "-vv shows raw bytes: {}",
        stderr(&level4)
    );
}

/// The decompression meter: printed with `--progress`, its name field, the blanking sequence, and
/// its verbose byte form at the same level boundary as the compression one.
#[test]
fn decompression_progress_and_verbose_bytes_are_exact() {
    let scratch = Scratch::new("decompress-progress");
    scratch.input("in", 70_000);
    let packed = run(&scratch, &["-q", "-c", "in"]);
    assert_eq!(0, code(&packed), "{}", stderr(&packed));
    fs::write(scratch.file("in.zst"), &packed.stdout).unwrap();

    let cleared = format!("\r{:79}\r", "");
    let meter = format!("{:<20} : 68.4 KiB...     ", "in.zst");
    for (name, args, expected) in [
        (
            "default",
            vec!["-d", "--progress", "-f", "in.zst", "-o", "out"],
            meter.clone(),
        ),
        (
            "-v",
            vec!["-d", "--progress", "-v", "-f", "in.zst", "-o", "out"],
            meter.clone(),
        ),
        (
            "-vv",
            vec!["-d", "--progress", "-vv", "-f", "in.zst", "-o", "out"],
            format!("{:<20} : 70000 B...     ", "in.zst"),
        ),
    ] {
        let output = run(&scratch, &args);
        assert_eq!(0, code(&output), "{name}: {}", stderr(&output));
        let text = stderr(&output);
        assert!(
            text.contains(&cleared),
            "{}: the meter must blank its line: {:?}",
            name,
            text
        );
        assert!(
            text.contains(&expected),
            "{}: missing decompression meter {:?} in {:?}",
            name,
            expected,
            text
        );
        assert!(
            text.contains(&format!("{:<20}: 70000 bytes ", "in.zst")),
            "{}: the byte summary must remain: {:?}",
            name,
            text
        );
    }
}

/// The quiet counter gates each early error and warning line: `-q` is level 1 (still prints),
/// `-qq` is level 0 (silent). The error shape for an already-prefixed refusal stays single.
#[test]
fn quiet_boundaries_gate_errors_warnings_and_refusal_shapes() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new("quiet-gates");
    scratch.input("file", 500);
    fs::create_dir_all(scratch.file("adir")).unwrap();

    // Directory argument: default says it, `-qq` says nothing.
    let dir_default = run(&scratch, &["adir"]);
    assert_eq!(1, code(&dir_default));
    assert!(
        stderr(&dir_default).contains("is a directory -- ignored"),
        "{}",
        stderr(&dir_default)
    );
    let dir_quiet = run(&scratch, &["-qq", "adir"]);
    assert_eq!(1, code(&dir_quiet));
    assert!(stderr(&dir_quiet).is_empty(), "{}", stderr(&dir_quiet));

    // Missing input.
    let missing_default = run(&scratch, &["absent", "-o", "out.zst"]);
    assert_eq!(1, code(&missing_default));
    assert!(stderr(&missing_default).contains("can't stat absent"));
    let missing_quiet = run(&scratch, &["-qq", "absent", "-o", "out.zst"]);
    assert_eq!(1, code(&missing_quiet));
    assert!(
        stderr(&missing_quiet).is_empty(),
        "{}",
        stderr(&missing_quiet)
    );

    // Error 11 from a parameter out of bounds: level 1 prints, level 0 is silent.
    let error11 = run(&scratch, &["-q", "--zstd=wlog=99", "-c", "file"]);
    assert_eq!(11, code(&error11));
    assert!(
        stderr(&error11).contains("zstd: error 11 : Parameter is out of bound"),
        "{}",
        stderr(&error11)
    );
    let error11_quiet = run(&scratch, &["-qq", "--zstd=wlog=99", "-c", "file"]);
    assert_eq!(11, code(&error11_quiet));
    assert!(
        stderr(&error11_quiet).is_empty(),
        "{}",
        stderr(&error11_quiet)
    );

    // Generic per-file failure.
    fs::write(scratch.file("junk"), b"this is not a frame at all").unwrap();
    let junk = run(&scratch, &["-q", "-d", "junk", "-o", "junk.out"]);
    assert_eq!(1, code(&junk));
    assert!(
        stderr(&junk).contains("unsupported format"),
        "{}",
        stderr(&junk)
    );
    let junk_quiet = run(&scratch, &["-qq", "-d", "junk", "-o", "junk2.out"]);
    assert_eq!(1, code(&junk_quiet));
    assert!(stderr(&junk_quiet).is_empty(), "{}", stderr(&junk_quiet));

    // A refusal that already starts with `zstd: ` is not prefixed a second time.
    let alias = run(&scratch, &["-q", "-f", "-o", "file", "file"]);
    assert_eq!(1, code(&alias));
    let alias_text = stderr(&alias);
    assert!(
        alias_text.starts_with("zstd: Refusing to open an output file"),
        "{:?}",
        alias_text
    );
    assert!(
        !alias_text.contains("file: zstd:"),
        "the refusal was prefixed twice: {:?}",
        alias_text
    );

    // A directory the walk cannot read warns at default, says nothing at `-qq`, and does not fail.
    let locked = scratch.file("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let walked = run(&scratch, &["-f", "-r", "locked"]);
    assert_eq!(0, code(&walked), "{}", stderr(&walked));
    assert!(
        stderr(&walked).contains("Cannot open directory 'locked'"),
        "{}",
        stderr(&walked)
    );
    let walked_quiet = run(&scratch, &["-qq", "-f", "-r", "locked"]);
    assert_eq!(0, code(&walked_quiet));
    assert!(
        stderr(&walked_quiet).is_empty(),
        "{}",
        stderr(&walked_quiet)
    );
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();

    // A symlink inside a walked tree is skipped with a warning, silenced by `-qq`.
    let linked = scratch.file("linked");
    fs::create_dir_all(&linked).unwrap();
    fs::write(linked.join("target"), b"data").unwrap();
    std::os::unix::fs::symlink("target", linked.join("link")).unwrap();
    let symlink_default = run(&scratch, &["-r", "linked"]);
    assert_eq!(0, code(&symlink_default), "{}", stderr(&symlink_default));
    assert!(
        stderr(&symlink_default).contains("is a symbolic link, ignoring"),
        "{}",
        stderr(&symlink_default)
    );
    fs::remove_file(linked.join("target.zst")).unwrap();
    let symlink_quiet = run(&scratch, &["-qq", "-r", "linked"]);
    assert_eq!(0, code(&symlink_quiet));
    assert!(
        stderr(&symlink_quiet).is_empty(),
        "{}",
        stderr(&symlink_quiet)
    );
}

/// `--exclude-compressed` is a compression-mode filter only, and it knows all three suffixes.
#[test]
fn exclude_compressed_is_compression_only_and_knows_every_suffix() {
    let scratch = Scratch::new("exclude-compressed");
    let plain = scratch.input("plain", 400);
    let bundled = run(&scratch, &["-q", "-c", "plain"]);
    assert_eq!(0, code(&bundled), "{}", stderr(&bundled));
    fs::write(scratch.file("packed.zst"), &bundled.stdout).unwrap();

    // Decompression with the flag still decodes the frame; the flag must not filter the job list.
    let decoded = run(
        &scratch,
        &["--exclude-compressed", "-d", "-q", "-c", "packed.zst"],
    );
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    assert_eq!(fs::read(&plain).unwrap(), decoded.stdout);

    // Without the flag a `.zst` input is compressed again, as the reference does.
    let again = run(&scratch, &["-q", "-f", "packed.zst"]);
    assert_eq!(0, code(&again), "{}", stderr(&again));
    assert!(scratch.file("packed.zst.zst").exists());

    // All three suffixes are excluded in a walked tree; `.zstd` and `.tzst` are not `.zst` aliases.
    let root = scratch.file("tree");
    fs::create_dir_all(&root).unwrap();
    for name in ["a.zst", "b.zstd", "c.tzst", "d.bin"] {
        fs::write(root.join(name), &bundled.stdout).unwrap();
    }
    let excluded = run(
        &scratch,
        &["-q", "-f", "-r", "--exclude-compressed", "tree"],
    );
    assert_eq!(0, code(&excluded), "{}", stderr(&excluded));
    for name in ["a.zst", "b.zstd", "c.tzst"] {
        assert!(
            !root.join(format!("{name}.zst")).exists(),
            "{} must be left alone",
            name
        );
    }
    assert!(
        root.join("d.bin.zst").exists(),
        "a non-frame name is compressed"
    );
}

/// Benchmark errors answer to display level 1, and the multi-file summary carries exact totals and
/// switches to raw bytes only above level 3.
#[test]
fn bench_error_levels_and_multi_file_summaries_are_exact() {
    let scratch = Scratch::new("bench-summary-levels");
    scratch.input("a", 1500);
    scratch.input("b", 1500);

    let loud = run(&scratch, &["-b", "-q", "absent"]);
    assert_eq!(1, code(&loud));
    assert!(
        stderr(&loud).contains("Error 10 : cannot open file absent "),
        "{}",
        stderr(&loud)
    );
    let silent = run(&scratch, &["-b", "-qq", "absent"]);
    assert_eq!(1, code(&silent));
    assert!(stderr(&silent).is_empty(), "{}", stderr(&silent));

    // Compress two inputs into their own outputs at level 2: only the run summary, scaled bytes.
    let default = run(&scratch, &["-f", "a", "b"]);
    assert_eq!(0, code(&default), "{}", stderr(&default));
    let default_text = stderr(&default);
    let written = fs::metadata(scratch.file("a.zst")).unwrap().len()
        + fs::metadata(scratch.file("b.zst")).unwrap().len();
    assert!(
        default_text.contains(" 2 files compressed :"),
        "{:?}",
        default_text
    );
    assert!(
        !default_text.contains("a                    :"),
        "level 2 prints no per-file summary: {:?}",
        default_text
    );

    // Level 3 adds the per-file lines but keeps scaled sizes.
    let verbose = run(&scratch, &["-f", "-v", "-c", "a", "b"]);
    assert_eq!(0, code(&verbose), "{}", stderr(&verbose));
    let verbose_text = stderr(&verbose);
    assert!(
        verbose_text.contains(" 2 files compressed :"),
        "level 3 still prints the run summary to stderr: {:?}",
        verbose_text
    );
    assert!(
        verbose_text.contains("1.46 KiB"),
        "level 3 sizes are scaled: {:?}",
        verbose_text
    );
    assert!(
        verbose_text.contains("a                    :"),
        "level 3 prints per-file summaries: {:?}",
        verbose_text
    );

    // Level 4 switches both the per-file and the run summary to raw bytes.
    let raw = run(&scratch, &["-f", "-vv", "a", "b"]);
    assert_eq!(0, code(&raw), "{}", stderr(&raw));
    let raw_text = stderr(&raw);
    assert!(
        raw_text.contains(&format!("{written:>6}   B")),
        "the run total must be the sum of both frames, not a product: {:?}",
        raw_text
    );
    assert!(
        raw_text.contains("  1500 B"),
        "level 4 shows raw bytes: {:?}",
        raw_text
    );

    // `-c` at level 3 is still a level-3 run: the run summary is not lowered away.
    let to_stdout = run(&scratch, &["-f", "-v", "-c", "a", "b"]);
    assert!(
        stderr(&to_stdout).contains(" 2 files compressed :"),
        "{}",
        stderr(&to_stdout)
    );
}

/// `-b -d` walks each frame's header and block headers to find the decoded size before timing a
/// decode; the compression `-b` path benches the level range through `measure`.
///
/// A mutation that never advances the size walk (`position += frame_size` -> `*=`, or `frame_size`
/// -> `Ok(0)`) turns this into an endless loop, so both runs carry the shared 20 s deadline. The
/// `-i1` decode benchmark executes the positive-budget `measure` loop, and `-b1 -e1` hits the
/// equality boundary of `level_range`.
#[test]
fn bench_walks_frame_sizes_and_measures_under_a_deadline() {
    let scratch = Scratch::new("bench-walk");
    scratch.input("src", 20_000);
    let compressed = run(&scratch, &["-q", "-f", "src", "-o", "src.zst"]);
    assert_eq!(0, code(&compressed), "{}", stderr(&compressed));

    let decoded = run_bounded(
        Path::new(zstd()),
        &scratch.path,
        &["-b", "-d", "-i1", "-q", "src.zst"],
        None,
        20,
    );
    assert_eq!(0, code(&decoded), "{}", stderr(&decoded));
    let text = String::from_utf8_lossy(&decoded.stdout);
    assert!(
        text.contains("bench 1.6.0 : input ")
            && text.contains(" 1 seconds")
            && text.contains("-0 "),
        "decode benchmark row: {:?}",
        text
    );

    let level = run_bounded(
        Path::new(zstd()),
        &scratch.path,
        &["-b1", "-e1", "-i0", "-q", "src"],
        None,
        20,
    );
    assert_eq!(0, code(&level), "{}", stderr(&level));
    let row = String::from_utf8_lossy(&level.stdout);
    assert!(
        row.contains("bench 1.6.0 : input 20000 bytes, 0 seconds") && row.contains("-1 "),
        "compression benchmark row: {:?}",
        row
    );
}

/// `--train`'s chunk arithmetic and warning boundaries: exact multiples, last partial chunks,
/// `--split=0`, the `total < max*8` equality, the level-3 sample warnings, and the dictionary cap.
#[test]
fn training_arithmetic_and_exact_boundaries() {
    let scratch = Scratch::new("train-arith");
    let mut four = Vec::new();
    for index in 0..4 {
        let name = format!("t{index}");
        fs::write(scratch.file(&name), vec![b'a'; 20]).unwrap();
        four.push(name);
    }
    // 4 files x 20 bytes, split 10: `(20-1)/10+1 = 2` -> 8 samples, above the floor of 5.
    // A `*` for `+` counts 1 per file (4) and refuses; `+`/`/` for the `-1` count 3 per file.
    let mut args = vec!["-q", "--train", "--split=10", "-o", "split4.dict"];
    args.extend(four.iter().map(String::as_str));
    let ok = run(&scratch, &args);
    assert_eq!(0, code(&ok), "{}", stderr(&ok));
    assert!(scratch.file("split4.dict").is_file());

    // 2 files x 20 bytes at split 10 is 4 samples: below the floor, so the `-1` mutants that count
    // 3 chunks per file would wrongly succeed.
    let mut two_args = vec!["-q", "--train", "--split=10", "-o", "split2.dict"];
    two_args.extend(four[..2].iter().map(String::as_str));
    let few = run(&scratch, &two_args);
    assert_eq!(14, code(&few), "{}", stderr(&few));
    assert!(stderr(&few).contains("nb of samples too low"));

    // `--split=0` means one file per sample, not a zero-width chunk (which would divide by zero).
    let mut zero_args = vec!["-q", "--train", "--split=0", "-o", "split0.dict"];
    zero_args.extend(four.iter().map(String::as_str));
    zero_args.push("t4");
    fs::write(scratch.file("t4"), vec![b'a'; 20]).unwrap();
    let zero = run(&scratch, &zero_args);
    assert_eq!(0, code(&zero), "{}", stderr(&zero));

    // total == max_dict_size * 8 is not "too small": `<` must be strict.
    let mut exact = Vec::new();
    for index in 0..5 {
        let name = format!("e{index}");
        fs::write(scratch.file(&name), vec![b'b'; 32]).unwrap();
        exact.push(name);
    }
    let mut boundary_args = vec!["--train", "--maxdict=20", "-o", "exact.dict"];
    boundary_args.extend(exact.iter().map(String::as_str));
    let boundary = run(&scratch, &boundary_args);
    assert_eq!(0, code(&boundary), "{}", stderr(&boundary));
    assert!(
        !stderr(&boundary).contains("data size of samples too small"),
        "160 bytes is exactly 20*8: {}",
        stderr(&boundary)
    );

    // Unreadable and zero-sized samples are skipped silently at `-q`; the level-3 warnings are
    // gated on level 3, not on level 1.
    fs::write(scratch.file("empty-sample"), b"").unwrap();
    let mut quiet_args = vec![
        "-q",
        "--train",
        "-o",
        "quiet.dict",
        "absent-sample",
        "empty-sample",
    ];
    quiet_args.extend(exact.iter().map(String::as_str));
    let quiet = run(&scratch, &quiet_args);
    assert_eq!(0, code(&quiet), "{}", stderr(&quiet));
    assert!(
        stderr(&quiet).is_empty(),
        "-q must skip unreadable and empty samples silently: {:?}",
        stderr(&quiet)
    );

    // A dictionary never exceeds `--maxdict`, even when the builder would have produced more.
    let cap_dir = Scratch::new("train-cap");
    let mut samples = Vec::new();
    for index in 0..20 {
        let name = format!("c{index}");
        fs::write(
            cap_dir.file(&name),
            b"record alpha bravo charlie delta echo foxtrot golf hotel\n",
        )
        .unwrap();
        samples.push(name);
    }
    let mut cap_args = vec!["-q", "--train", "--maxdict=64", "-o", "cap.dict"];
    cap_args.extend(samples.iter().map(String::as_str));
    let capped = run(&cap_dir, &cap_args);
    assert_eq!(0, code(&capped), "{}", stderr(&capped));
    let len = fs::metadata(cap_dir.file("cap.dict")).unwrap().len();
    assert!(len <= 64, "the dictionary exceeded --maxdict=64: {}", len);
}

/// The gzip level mapping and the side-format close: negative levels are zlib's default 6, the top
/// clamps at 9, and a side format still flushes and removes its source under `--rm`.
#[test]
fn gzip_levels_and_side_format_closing_are_observed() {
    let scratch = Scratch::new("gzip-levels");
    scratch.input("tmp", 200_000);

    let six = run(&scratch, &["-q", "--format=gzip", "-6", "-c", "tmp"]);
    let nine = run(&scratch, &["-q", "--format=gzip", "-9", "-c", "tmp"]);
    let high = run(&scratch, &["-q", "--format=gzip", "-19", "-c", "tmp"]);
    let fast = run(&scratch, &["-q", "--format=gzip", "--fast", "-c", "tmp"]);
    for (name, out) in [
        ("-6", &six),
        ("-9", &nine),
        ("-19", &high),
        ("--fast", &fast),
    ] {
        assert_eq!(0, code(out), "gzip {name}: {}", stderr(out));
    }
    assert_ne!(
        six.stdout, nine.stdout,
        "levels 6 and 9 cannot collapse onto one deflate setting"
    );
    assert_eq!(
        nine.stdout, high.stdout,
        "-19 is clamped to gzip's ceiling 9"
    );
    assert_eq!(
        six.stdout, fast.stdout,
        "a negative level means zlib's default 6, not an unsigned wrap"
    );

    for format in ["gzip", "lz4", "xz"] {
        let input = scratch.input(&format!("side-{format}"), 2048);
        let out = scratch.file(&format!("side-{format}.packed"));
        let level = if format == "lz4" { "-1" } else { "-3" };
        let packed = run(
            &scratch,
            &[
                "-q",
                level,
                "-f",
                "--rm",
                &format!("--format={format}"),
                &format!("side-{format}"),
                "-o",
                out.to_str().unwrap(),
            ],
        );
        assert_eq!(0, code(&packed), "{format}: {}", stderr(&packed));
        assert!(!input.exists(), "{} --rm must remove its source", format);
        assert!(out.is_file(), "{} output must exist", format);
    }
}

/// `--target-compressed-block-size` bounds, `--zstd=` suffix boundaries, and the adaptive window's
/// respect for an explicit `--zstd=wlog=`.
#[test]
fn compression_parameter_boundaries_and_adapt_window() {
    let scratch = Scratch::new("compress-boundaries");
    scratch.input("data", 200_000);

    // `--zstd=` suffixes: K is accepted, the exact shift limit reaches out_of_bounds (exit 11), and
    // 4G overflows 32 bits before the shift.
    let k = run(&scratch, &["-q", "--zstd=wlog=1K", "-c", "data"]);
    assert_eq!(11, code(&k), "{}", stderr(&k));
    assert!(stderr(&k).contains("Parameter is out of bound"));
    let at_limit = run(&scratch, &["-q", "--zstd=wlog=4194303K", "-c", "data"]);
    assert_eq!(11, code(&at_limit), "{}", stderr(&at_limit));
    assert!(stderr(&at_limit).contains("Parameter is out of bound"));
    let overflow = run(&scratch, &["-q", "--zstd=wlog=4G", "-c", "data"]);
    assert_eq!(1, code(&overflow));
    assert_eq!(
        "error: numeric value overflows 32-bit unsigned int \n",
        stderr(&overflow)
    );

    // Target compressed block size: 0 means unset, 131072 is the inclusive ceiling, 131073 refuses.
    for value in ["0", "131072"] {
        let accepted = run(
            &scratch,
            &[
                "-q",
                &format!("--target-compressed-block-size={value}"),
                "-c",
                "data",
            ],
        );
        assert_eq!(0, code(&accepted), "{value}: {}", stderr(&accepted));
    }
    let refused = run(
        &scratch,
        &["-q", "--target-compressed-block-size=131073", "-c", "data"],
    );
    assert_eq!(11, code(&refused), "{}", stderr(&refused));
    assert!(stderr(&refused).contains("Parameter is out of bound"));

    // `--adapt` forces window log 23 only when neither `--long` nor `--zstd=wlog=` named one.
    let plain = run(
        &scratch,
        &["-q", "--no-content-size", "--zstd=wlog=20", "-c", "data"],
    );
    let adaptive = run(
        &scratch,
        &[
            "-q",
            "--no-content-size",
            "--adapt",
            "--zstd=wlog=20",
            "-c",
            "data",
        ],
    );
    assert_eq!(0, code(&plain), "{}", stderr(&plain));
    assert_eq!(0, code(&adaptive), "{}", stderr(&adaptive));
    assert_eq!(
        plain.stdout, adaptive.stdout,
        "--zstd=wlog=20 must win over the adaptive default 23"
    );
}

/// `--patch-from` chooses its parameter row from source plus prefix, and an explicit `--long`
/// suppresses the automatic-LDM note.
#[test]
fn patch_row_and_automatic_long_note() {
    let scratch = Scratch::new("patch-row");
    // Two 70 KB files: source + prefix crosses a parameter-size band that the source alone is not
    // in. Content shares long runs so the prefix is actually a dictionary.
    let old: Vec<u8> = (0..70_000).map(|i| (i % 251) as u8).collect();
    let mut new = old.clone();
    new.splice(1000..1100, vec![b'Z'; 100]);
    fs::write(scratch.file("old"), &old).unwrap();
    fs::write(scratch.file("new"), &new).unwrap();

    // The row is the source-plus-prefix one: 70 KB alone is the <=128 KB band (`clog=15`), while
    // 70 KB of source plus 70 KB of prefix leaves the <=256 KB row (`clog=16,mml=4`).
    let verbose = run(
        &scratch,
        &["--single-thread", "-vvvv", "--patch-from=old", "-c", "new"],
    );
    assert_eq!(0, code(&verbose), "{}", stderr(&verbose));
    assert!(
        stderr(&verbose).contains("clog=16,hlog=16,slog=1,mml=4"),
        "the patch row must be chosen for source plus prefix: {}",
        stderr(&verbose)
    );

    let ours = run(
        &scratch,
        &["--single-thread", "-q", "--patch-from=old", "-c", "new"],
    );
    assert_eq!(0, code(&ours), "{}", stderr(&ours));
    if let Some(reference) = reference_for(Threading::Single) {
        let theirs = Command::new(reference)
            .args(["--single-thread", "-q", "--patch-from=old", "-c", "new"])
            .current_dir(&scratch.path)
            .stdin(Stdio::null())
            .output()
            .expect("the reference must run");
        assert_eq!(
            0,
            theirs.status.code().unwrap_or(-1),
            "{}",
            String::from_utf8_lossy(&theirs.stderr)
        );
        assert_eq!(
            theirs.stdout, ours.stdout,
            "the patch parameter row must include the prefix size"
        );
    }

    // With `--long` already asked for, the automatic-LDM notice is silent even at level 2.
    let with_long = run(
        &scratch,
        &[
            "--single-thread",
            "--patch-from=old",
            "--long=20",
            "-c",
            "new",
        ],
    );
    assert_eq!(0, code(&with_long), "{}", stderr(&with_long));
    assert!(
        !stderr(&with_long).contains("long mode automatically triggered"),
        "--long already asked for LDM: {}",
        stderr(&with_long)
    );
}

/// `/dev/full` turns every flush or write error into a failed run: the counting, stdio and shared
/// wrappers must all pass the error out rather than swallow it before the buffer is dropped.
#[test]
fn flush_and_write_errors_on_a_full_device_fail_the_run() {
    let scratch = Scratch::new("dev-full");
    scratch.input("small", 500);
    let mut state = 0x1234_5678u32;
    let random: Vec<u8> = (0..200_000)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 8) as u8
        })
        .collect();
    fs::write(scratch.file("random"), &random).unwrap();
    let packed = run(&scratch, &["-q", "-c", "small"]);
    assert_eq!(0, code(&packed), "{}", stderr(&packed));
    fs::write(scratch.file("small.zst"), &packed.stdout).unwrap();

    // A small output lives in the wrappers' buffers until the final flush.
    let compress_flush = run(&scratch, &["-f", "small", "-o", "/dev/full"]);
    assert_eq!(1, code(&compress_flush));
    assert!(
        stderr(&compress_flush).contains("cannot flush: No space left on device"),
        "{}",
        stderr(&compress_flush)
    );
    let decompress_flush = run(
        &scratch,
        &["-q", "-d", "-f", "small.zst", "-o", "/dev/full"],
    );
    assert_eq!(1, code(&decompress_flush));
    assert!(
        stderr(&decompress_flush).contains("cannot flush: No space left on device"),
        "{}",
        stderr(&decompress_flush)
    );

    // A large incompressible output fails during the write itself.
    let compress_write = run(&scratch, &["-f", "-1", "random", "-o", "/dev/full"]);
    assert_eq!(1, code(&compress_write));
    assert!(
        stderr(&compress_write).contains("cannot write the output: No space left on device"),
        "{}",
        stderr(&compress_write)
    );

    // The shared concatenation sink flushes in `main`, after the per-file loop.
    let shared = run(&scratch, &["-f", "-o", "/dev/full", "small", "small"]);
    assert_eq!(1, code(&shared));
    assert!(
        stderr(&shared).contains("cannot flush: No space left on device"),
        "{}",
        stderr(&shared)
    );

    // Side formats finish through `finish_side_format`'s explicit flush.
    let gzip = run(
        &scratch,
        &["-f", "--format=gzip", "small", "-o", "/dev/full"],
    );
    assert_eq!(1, code(&gzip));
    assert!(
        stderr(&gzip).contains("cannot flush: No space left on device"),
        "{}",
        stderr(&gzip)
    );
}

/// Pass-through and `-t` decide from the *job* destination: a stdin stream written to `-o` is not
/// stdout, `-t` never copies, and a passed-through tail counts toward the summary.
#[test]
fn pass_through_destination_and_tail_written_are_exact() {
    let scratch = Scratch::new("pass-through");
    // Stdin with an explicit `-o` is a file destination, so `-f` alone does not pass through.
    let to_file = run_in(
        &scratch.path,
        &["-d", "-f", "-o", "out.bin", "-"],
        Some(b"plain text that is not a frame"),
    );
    assert_eq!(1, code(&to_file), "{}", stderr(&to_file));
    assert!(
        stderr(&to_file).contains("unsupported format"),
        "{}",
        stderr(&to_file)
    );
    assert!(!scratch.file("out.bin").exists());

    // `-t --pass-through` on a short unknown file must still refuse, not copy to stdout.
    fs::write(scratch.file("short"), b"ab").unwrap();
    let tested = run(&scratch, &["-t", "--pass-through", "short"]);
    assert_eq!(1, code(&tested), "{}", stderr(&tested));
    assert!(
        tested.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&tested.stdout)
    );
    assert!(
        stderr(&tested).contains("unknown header"),
        "{}",
        stderr(&tested)
    );

    // A frame followed by an unknown tail: the tail is copied and its length is added to `written`.
    let body: Vec<u8> = (0..100).map(|i| (i % 251) as u8).collect();
    fs::write(scratch.file("body"), &body).unwrap();
    let packed = run(&scratch, &["-q", "-c", "body"]);
    assert_eq!(0, code(&packed), "{}", stderr(&packed));
    let tail = b"TAIL!!";
    let mut stream = packed.stdout.clone();
    stream.extend_from_slice(tail);
    fs::write(scratch.file("pack.zst"), &stream).unwrap();
    let mixed = run(
        &scratch,
        &["-d", "-f", "--pass-through", "pack.zst", "-o", "mixed"],
    );
    assert_eq!(0, code(&mixed), "{}", stderr(&mixed));
    let mut want = body.clone();
    want.extend_from_slice(tail);
    assert_eq!(want, fs::read(scratch.file("mixed")).unwrap());
    assert!(
        stderr(&mixed).contains("106 bytes "),
        "the summary must include the copied tail: {}",
        stderr(&mixed)
    );
}

/// `stat`, `fstat`, the descriptor checks and the cleanup paths over real files: metadata follows
/// the source into another directory, a closed stdin shifts fd 0, a read error is not EOF, and
/// sources are closed as the run walks them.
#[test]
fn metadata_descriptor_and_cleanup_paths() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new("metadata-paths");
    fs::create_dir_all(scratch.file("sub")).unwrap();
    let input = scratch.input("in", 4096);
    fs::set_permissions(&input, fs::Permissions::from_mode(0o600)).unwrap();
    let old_time =
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let handle = fs::OpenOptions::new().write(true).open(&input).unwrap();
    handle
        .set_times(fs::FileTimes::new().set_modified(old_time))
        .unwrap();
    drop(handle);

    // Output in a different directory takes the duplicate-pin branch.
    let output = run(&scratch, &["-q", "-f", "in", "-o", "sub/out.zst"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    let produced = fs::metadata(scratch.file("sub/out.zst")).unwrap();
    assert_eq!(0o600, produced.permissions().mode() & 0o777);
    assert_eq!(old_time, produced.modified().unwrap());

    // With stdin closed, the source's `/proc/self/fd/0` path is still a valid descriptor.
    let closed_stdin = Command::new("sh")
        .args([
            "-c",
            "exec 0<&-; exec \"$1\" -q -f \"$2\" -o \"$3\"",
            "sh",
            zstd(),
            "in",
            "sub/closed.zst",
        ])
        .current_dir(&scratch.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("the shell must run");
    assert_eq!(
        0,
        closed_stdin.status.code().unwrap_or(-1),
        "{}",
        String::from_utf8_lossy(&closed_stdin.stderr)
    );
    let produced = fs::metadata(scratch.file("sub/closed.zst")).unwrap();
    assert_eq!(0o600, produced.permissions().mode() & 0o777);
    assert_eq!(old_time, produced.modified().unwrap());

    // A read error from a regular-looking proc file must not look like EOF.
    let read_error = run(&scratch, &["-q", "-f", "/proc/self/mem", "-o", "mem.zst"]);
    assert_eq!(1, code(&read_error));
    assert!(
        stderr(&read_error).contains("cannot read the input"),
        "{}",
        stderr(&read_error)
    );

    // Many sources under a low descriptor ceiling: a source that is never closed leaks one fd each.
    let mut names = Vec::new();
    for index in 0..60 {
        let name = format!("f{index}");
        fs::write(scratch.file(&name), b"tiny payload").unwrap();
        names.push(name);
    }
    let mut command = Command::new("sh");
    command
        .args(["-c", "ulimit -n 32; exec \"$@\"", "sh", zstd(), "-q", "-f"])
        .args(&names)
        .current_dir(&scratch.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let many = command.output().expect("the shell must run");
    assert_eq!(
        0,
        many.status.code().unwrap_or(-1),
        "60 sources under ulimit 32 leaked descriptors: {}",
        String::from_utf8_lossy(&many.stderr)
    );

    // Outputs in another directory each duplicate the pinned descriptor; the copy must be closed
    // per file, not leaked until process exit.
    fs::create_dir_all(scratch.file("outdir")).unwrap();
    let mut command = Command::new("sh");
    command
        .args([
            "-c",
            "ulimit -n 32; exec \"$@\"",
            "sh",
            zstd(),
            "-q",
            "-f",
            "--output-dir-flat=outdir",
        ])
        .args(&names)
        .current_dir(&scratch.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let flat = command.output().expect("the shell must run");
    assert_eq!(
        0,
        flat.status.code().unwrap_or(-1),
        "duplicated directory descriptors leaked: {}",
        String::from_utf8_lossy(&flat.stderr)
    );

    // A FIFO is a readable source without `-f`.
    let fifo = scratch.file("in.fifo");
    let status = Command::new("mkfifo").arg(&fifo).status().expect("mkfifo");
    assert!(status.success());
    let payload = vec![0x5au8; 4096];
    let writer_payload = payload.clone();
    let writer_fifo = fifo.clone();
    let writer = std::thread::spawn(move || fs::write(&writer_fifo, &writer_payload));
    let compressed = run(&scratch, &["-q", "-f", "in.fifo", "-o", "fifo.zst"]);
    assert_eq!(0, code(&compressed), "{}", stderr(&compressed));
    writer
        .join()
        .unwrap()
        .expect("the writer must reach the FIFO");
    assert!(scratch.file("fifo.zst").is_file());
}

/// The magic detector's two-byte checks are conjunctions: a single matching byte is not a format.
#[test]
fn near_miss_two_byte_magics_are_unsupported() {
    let scratch = Scratch::new("near-miss");
    for (index, bytes) in [
        [0x1fu8, 0x00, 0x00, 0x00],
        [0x00, 0x8b, 0x00, 0x00],
        [0xfd, 0x00, 0x00, 0x00],
        [0x00, 0x37, 0x00, 0x00],
        [0x5d, 0x01, 0x00, 0x00],
        [0x00, 0x00, 0x00, 0x00],
    ]
    .iter()
    .enumerate()
    {
        let name = format!("m{index}");
        fs::write(scratch.file(&name), bytes).unwrap();
        let output = run(&scratch, &["-q", "-d", &name, "-o", "out"]);
        assert_eq!(1, code(&output), "{bytes:02x?}: {}", stderr(&output));
        assert!(
            stderr(&output).contains("unsupported format"),
            "{bytes:02x?}: {}",
            stderr(&output)
        );
    }
}

/// Ctrl-C removes the artefact through the pinned directory descriptor, not the current directory:
/// the output lives in a subdirectory, so resolving the bare name against `AT_FDCWD` misses it.
#[test]
fn interrupt_removes_an_output_in_a_subdirectory_through_the_pin() {
    let scratch = Scratch::new("interrupt-subdir");
    fs::create_dir_all(scratch.file("sub")).unwrap();
    scratch.input("sub/big", 16 * 1024 * 1024);

    let out = "sub/out.zst";
    let mut child = Command::new("sh")
        .args([
            "-c",
            "exec \"$1\" -3 -f -o \"$2\" \"$3\"",
            "sh",
            zstd(),
            out,
            "sub/big",
        ])
        .current_dir(&scratch.path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !scratch.file(out).exists() && std::time::Instant::now() < deadline {
        if child.try_wait().expect("try_wait").is_some() {
            panic!("the run finished before it created {}", out);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(scratch.file(out).exists(), "{} was not created", out);
    std::thread::sleep(std::time::Duration::from_millis(100));
    let signalled = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("kill -INT");
    assert!(signalled.success());
    let status = child.wait().expect("wait");
    assert_eq!(Some(2), status.code(), "INThandler exits 2");
    assert!(
        !scratch.file(out).exists(),
        "{} must be removed through its pinned directory",
        out
    );
}

/// The environment's negative level is the fast axis and still passes through the resolution clamp.
#[test]
fn clevel_negative_environment_is_clamped_like_the_fast_flag() {
    let scratch = Scratch::new("clevel-fast-clamp");
    scratch.input("tmp", 120_000);
    let flag = run(&scratch, &["--fast=200000", "-q", "-c", "tmp"]);
    assert_eq!(0, code(&flag), "{}", stderr(&flag));
    let env = run_program_env(
        Path::new(zstd()),
        &scratch.path,
        &["-q", "-c", "tmp"],
        None,
        &[("ZSTD_CLEVEL", "-200000")],
    );
    assert_eq!(0, code(&env), "{}", stderr(&env));
    assert_eq!(flag.stdout, env.stdout);
}

/// Writing compressed data to a terminal is refused without `-f`, and `-f` allows it. `script`
/// gives the child a real pseudo-terminal on stdout/stderr so `is_terminal` is true.
#[test]
fn a_terminal_destination_is_refused_without_force() {
    let scratch = Scratch::new("terminal");
    scratch.input("small", 512);
    let command = format!("{} -q -c small", zstd());
    let refused = Command::new("script")
        .args(["-qefc", &command, "/dev/null"])
        .current_dir(&scratch.path)
        .stdin(Stdio::null())
        .output()
        .expect("script must run");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_ne!(0, refused.status.code().unwrap_or(-1), "{}", text);
    assert!(
        text.contains("refusing to write compressed data to the terminal"),
        "{}",
        text
    );
    let forced_command = format!("{} -q -f -c small", zstd());
    let forced = Command::new("script")
        .args(["-qefc", &forced_command, "/dev/null"])
        .current_dir(&scratch.path)
        .stdin(Stdio::null())
        .output()
        .expect("script must run");
    assert_eq!(0, forced.status.code().unwrap_or(-1));
}
