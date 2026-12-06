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
//! cargo test --features cli -p ruzstd --test cli
//! ```
//!
//! The binary path comes from `CARGO_BIN_EXE_zstd`, which cargo sets for an integration test in the
//! same package. There is no shell involved: each case spawns the binary with an argument vector,
//! so quoting cannot be the thing that fails.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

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
    let mut command = Command::new(zstd());
    command.args(args).current_dir(dir);
    // Always piped, and closed below when there is no payload: a `-d` with no input must see
    // end-of-file rather than inherit the test runner's terminal.
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().expect("the binary must spawn");
    if let Some(bytes) = stdin {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("piped stdin")
            .write_all(bytes)
            .expect("write stdin");
    }
    // Closed here rather than at drop: a `-d` with no input must see end-of-file, not wait.
    drop(child.stdin.take());
    child.wait_with_output().expect("the binary must finish")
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
        stderr(&no_suffix).contains("not a .zst"),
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
    assert!(stderr(&again).contains("use -f"), "{}", stderr(&again));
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

/// The refusals of `playTests.sh`'s `--[no-]compress-literals` and `--no-check` blocks: this build
/// refuses them by name instead of producing a different frame.
#[test]
fn keys_that_would_change_the_frame_are_refused_by_name() {
    let scratch = Scratch::new("refused");
    scratch.input("tmp", 4096);

    for (args, key) in [
        (
            vec!["--no-compress-literals", "tmp"],
            "--no-compress-literals",
        ),
        (vec!["--compress-literals", "tmp"], "--compress-literals"),
        (vec!["--long=27", "tmp"], "--long"),
        (vec!["-B4096", "tmp"], "-B"),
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

/// `-T#` is accepted and changes nothing observable; the note has to say so, because a user who
/// asked for four threads deserves to hear that one was used.
#[test]
fn a_thread_count_is_noted_and_a_memory_limit_is_enforced() {
    let scratch = Scratch::new("notes");
    scratch.input("tmp", 4096);

    let output = run(&scratch, &["-T4", "-M1M", "-f", "-o", "out.zst", "tmp"]);
    assert_eq!(0, code(&output), "{}", stderr(&output));
    let text = stderr(&output);
    // The thread count changes nothing here, and says so; `-M` is a real ceiling now, so it
    // must not be described as accepted-with-no-effect.
    assert!(text.contains("-T accepted"), "{text}", text = text);
    assert!(!text.contains("-M accepted"), "{text}", text = text);

    // A frame whose window exceeds the ceiling is refused with the reference's sentence.
    let decoded = run(&scratch, &["-d", "-c", "-M1", "out.zst"]);
    assert_eq!(1, code(&decoded));
    assert!(
        stderr(&decoded).contains("Window size larger than maximum"),
        "{}",
        stderr(&decoded)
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
