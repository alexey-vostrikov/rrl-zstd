//! The multithreaded frame layout, compared against both reference builds.
//!
//! The ordinary CLI tests compare against the no-MT oracle and pass `--single-thread`, because that
//! is the layout the no-MT reference writes. The default frame - the ZSTDMT job layout - is then
//! only covered by `scripts/mt-boundary.sh` and `scripts/window-slide-parity.sh`. This test puts
//! that layout back into `cargo test`: the default frame is compared with the MT reference and the
//! `--single-thread` frame with the no-MT one, byte for byte, at sizes on both sides of the first
//! boundary.
//!
//! The inputs are generated here, from the same port of `RDG_genBuffer` the other integration
//! tests use. Nothing megabyte-sized is checked in, and nothing calls the reference's `datagen`,
//! which needs a newer glibc than the test image.
//!
//! A missing or empty reference is a failure, not a skip. The two references are different layout
//! oracles; a run that lost one of them cannot say anything about the layout it represents.
//!
//! Run with:
//!
//! ```sh
//! cargo test --features cli -p ruzstd --test mt_layout
//! ```

mod common;

use common::datagen;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Direct writes to stderr bypass libtest's per-test capture, so the md5s and the tally are visible
/// in `cargo test` without `--nocapture`. The tally is the contract `scripts/tests.sh` checks.
fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ruzstd-mt-layout-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scratch directory");
        Self { path }
    }

    /// `RDG_genBuffer(size, P50, literal auto, seed 0)`: the same deterministic source the reference
    /// `datagen` produces when asked for a compressible buffer, without the host-only binary.
    fn input(&self, name: &str, size: usize) -> PathBuf {
        let bytes = datagen::gen_buffer(size, 0.5, 0.0, 0);
        self.write(name, bytes, size)
    }

    /// An input whose first job is expensive and whose later jobs are cheap. A writer that emits
    /// jobs as they finish then has a reason to put job 1 before job 0; the uniform input above
    /// can hide that by finishing in start order by accident.
    fn mixed_input(&self, name: &str, size: usize, first_job: usize) -> PathBuf {
        let mut bytes = datagen::gen_buffer(size, 1.0, 0.0, 0);
        let hard = datagen::gen_buffer(first_job, 0.0, 0.0, 1);
        bytes[..first_job].copy_from_slice(&hard);
        self.write(name, bytes, size)
    }

    fn write(&self, name: &str, bytes: Vec<u8>, size: usize) -> PathBuf {
        assert_eq!(
            size,
            bytes.len(),
            "the generator must produce the requested size"
        );
        let path = self.path.join(name);
        fs::write(&path, bytes).expect("write input");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// The binary under test. `RRL_ZSTD_OUR` makes the red proof cheap: point a gate at an older build
/// without replacing the binary cargo just produced.
fn ours() -> PathBuf {
    match std::env::var_os("RRL_ZSTD_OUR") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("CARGO_BIN_EXE_zstd")),
    }
}

/// Resolve one of the two oracles. An explicit variable wins even when its path is wrong: falling
/// back would turn a typo into a comparison against the wrong layout.
fn reference(
    label: &str,
    variables: &[&str],
    candidates: &[PathBuf],
    multithreaded: bool,
) -> PathBuf {
    let explicit = variables
        .iter()
        .find_map(|name| std::env::var_os(name).map(PathBuf::from));
    let path = match explicit {
        Some(path) => path,
        None => candidates
            .iter()
            .find(|path| path.is_file())
            .cloned()
            .unwrap_or_else(|| {
                let searched = candidates
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                panic!(
                    "mt-layout: no {} reference; looked in {}. \
                     The reference is built on demand from the pinned zstd tarball (tests/common/reference.rs)",
                    label, searched
                )
            }),
    };

    if !path.is_file() {
        panic!("mt-layout: {label} reference {} not found", path.display());
    }
    let size = fs::metadata(&path)
        .unwrap_or_else(|error| panic!("mt-layout: cannot read {}: {error}", path.display()))
        .len();
    if size == 0 {
        panic!(
            "mt-layout: {label} reference {} is empty (0 bytes)",
            path.display()
        );
    }

    let output = Command::new(&path)
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "mt-layout: {label} reference {} does not run: {error}",
                path.display()
            )
        });
    if !output.status.success() {
        panic!(
            "mt-layout: {label} reference {} --help exited with code {:?}: {}",
            path.display(),
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let help = String::from_utf8_lossy(&output.stdout);
    let is_multithreaded = help.contains("-T#") || help.contains("Spawn # compression threads");
    if is_multithreaded != multithreaded {
        panic!(
            "mt-layout: {label} reference {} is a {} build, but {} is needed",
            path.display(),
            if is_multithreaded {
                "multithreaded"
            } else {
                "single-threaded"
            },
            if multithreaded {
                "multithreaded"
            } else {
                "single-threaded"
            }
        );
    }
    path
}

fn single_reference() -> PathBuf {
    reference(
        "single-threaded",
        &["RRL_ZSTD_REF"],
        &[common::reference::single_zstd()],
        false,
    )
}

fn mt_reference() -> PathBuf {
    reference(
        "multithreaded",
        &["RRL_ZSTD_REF_MT"],
        &[common::reference::mt_zstd()],
        true,
    )
}

/// Run a binary with `-q` and the requested flags, returning the frame it wrote to stdout.
fn compress(binary: &Path, input: &Path, flags: &[&str]) -> Vec<u8> {
    let output: Output = Command::new(binary)
        .arg("-q")
        .args(flags)
        .arg("-c")
        .arg(input)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|error| panic!("failed to start {}: {error}", binary.display()));
    assert!(
        output.status.success(),
        "{} {:?} exited with code {:?}: {}",
        binary.display(),
        flags,
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    assert!(
        !output.stdout.is_empty(),
        "{} {:?} wrote an empty frame",
        binary.display(),
        flags
    );
    output.stdout
}

fn md5(bytes: &[u8]) -> String {
    let mut child = Command::new("md5sum")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("md5sum must run");
    child
        .stdin
        .take()
        .expect("md5sum stdin")
        .write_all(bytes)
        .expect("feed the frame to md5sum");
    let output = child.wait_with_output().expect("md5sum must exit");
    assert!(output.status.success(), "md5sum exited with an error");
    String::from_utf8(output.stdout)
        .expect("md5sum prints ASCII")
        .split_whitespace()
        .next()
        .expect("md5sum prints the digest")
        .to_string()
}

/// Byte equality, never size equality. The project has already seen equal-sized frames with
/// different bytes three times, one of them exactly on the level-5 MT boundary.
fn assert_same(label: &str, ours: &[u8], reference: &[u8]) {
    let our_md5 = md5(ours);
    let reference_md5 = md5(reference);
    if ours != reference {
        panic!(
            "{label}: our frame {} B, md5 {our_md5}; reference {} B, md5 {reference_md5} \
             - cmp diverged (equal sizes with different bytes also count as an error)",
            ours.len(),
            reference.len()
        );
    }
    say(&format!(
        "{label}: {} B, md5 {our_md5} - EQUAL to the reference",
        ours.len()
    ));
}

const LEVEL: &str = "-3";
const MIB: usize = 1024 * 1024;

/// The default layout against the MT reference and `--single-thread` against the no-MT one.
///
/// 1 MiB is the control: both layouts are the same frame there. At 4 MiB and 8 MiB the level-3
/// boundary (3 MiB) is already behind us, so the *references* disagree as well; requiring both
/// layouts to match their own oracle is what stops one oracle from standing in for the other.
#[test]
fn both_layouts_match_their_reference_at_the_boundary() {
    let scratch = Scratch::new("parity");
    let ours = ours();
    let mt_reference = mt_reference();
    let single_reference = single_reference();
    say(&format!(
        "mt-layout: ours {}, MT reference {}, single reference {}",
        ours.display(),
        mt_reference.display(),
        single_reference.display()
    ));

    let mut single_compared = 0usize;
    let mut mt_compared = 0usize;
    for size in [MIB, 4 * MIB, 8 * MIB] {
        let input = scratch.input(&format!("in-{size}"), size);
        let label = format!("L3 {} MiB", size / MIB);

        let our_mt = compress(&ours, &input, &[LEVEL]);
        let reference_mt = compress(&mt_reference, &input, &[LEVEL]);
        assert_same(&format!("{label}, default (MT)"), &our_mt, &reference_mt);
        mt_compared += 1;

        let our_single = compress(&ours, &input, &[LEVEL, "--single-thread"]);
        let reference_single = compress(&single_reference, &input, &[LEVEL, "--single-thread"]);
        assert_same(
            &format!("{label}, --single-thread"),
            &our_single,
            &reference_single,
        );
        single_compared += 1;

        // The control and the boundary are both part of the gate: at 1 MiB the layout is invisible,
        // and from 4 MiB it must be visible. If a flag stopped selecting a layout, the references
        // would still match but this assertion would fail.
        if size == MIB {
            assert_eq!(
                our_mt, our_single,
                "1 MiB: layouts must match below the first boundary (3 MiB for L3)"
            );
            assert_eq!(
                reference_mt, reference_single,
                "1 MiB: reference layouts must match below the first boundary"
            );
        } else {
            assert_ne!(
                our_mt, our_single,
                "{label}: above the boundary, default and --single-thread must differ byte for byte"
            );
            assert_ne!(
                reference_mt, reference_single,
                "{label}: reference builds must differ above the boundary"
            );
        }
    }

    say(&format!(
        "comparisons with the reference: {}, skipped 0",
        single_compared + mt_compared
    ));
    say(&format!(
        "layout comparisons: {single_compared} single + {mt_compared} mt"
    ));
}

/// `-T1`, `-T2` and `-T4` are the same layout: the worker count changes speed, not bytes.
///
/// The levels are the ones whose windows and strategies differ (3 = dfast, 5 = lazy, 9 = lazy2),
/// so a per-level layout change cannot hide behind one level's job plan.
#[test]
fn the_frame_does_not_depend_on_the_worker_count_at_levels_3_5_9() {
    let scratch = Scratch::new("threads");
    let ours = ours();
    let input = scratch.input("in-8M", 8 * MIB);

    for level in ["-3", "-5", "-9"] {
        let mut first: Option<Vec<u8>> = None;
        let mut first_md5 = String::new();
        for threads in ["1", "2", "4"] {
            let flag = format!("-T{threads}");
            let frame = compress(&ours, &input, &[level, &flag]);
            let sum = md5(&frame);
            match &first {
                None => {
                    first = Some(frame);
                    first_md5 = sum;
                }
                Some(expected) => {
                    if *expected != frame {
                        panic!(
                            "{level}: -T{threads} gave {} B, md5 {sum}; -T1 gave {} B, md5 {first_md5} \
                             - the frame depends on the thread count (cmp, not size)",
                            frame.len(),
                            expected.len()
                        );
                    }
                }
            }
        }
        say(&format!(
            "mt-layout: L{} 8 MiB: -T1 = -T2 = -T4, {} B, md5 {first_md5}",
            &level[1..],
            first.as_ref().unwrap().len()
        ));
    }
}

/// Ten runs of one command must print one md5, and that frame must be the `-T1` one.
///
/// A writer that emits jobs in completion order passes both a single-thread test and a short MT
/// test. It needs many jobs and several workers before scheduling can reorder them, and it needs
/// jobs of different cost before reordering is likely at all - hence the random first job and the
/// compressible rest.
#[test]
fn ten_runs_write_one_frame_with_jobs_in_order() {
    let scratch = Scratch::new("determinism");
    let ours = ours();
    const JOB: usize = 512 * 1024;
    let input = scratch.mixed_input("in-4M", 4 * MIB, JOB);
    // 4 MiB in 512 KiB jobs is eight jobs on four workers; the first is incompressible and the
    // other seven are long runs, so later jobs finish first if completion drives the writer.
    let flags = ["-3", "-T4", "-B512K"];

    let mut expected: Option<Vec<u8>> = None;
    let mut expected_md5 = String::new();
    for run in 0..10 {
        let frame = compress(&ours, &input, &flags);
        let sum = md5(&frame);
        match &expected {
            None => {
                expected = Some(frame);
                expected_md5 = sum;
            }
            Some(expected) => {
                if *expected != frame {
                    panic!(
                        "run {} of 10: {} B, md5 {sum}; run 1: {} B, md5 {expected_md5} \
                         - the output depends on job completion order",
                        run + 1,
                        frame.len(),
                        expected.len()
                    );
                }
            }
        }
    }

    // Repeated output alone would accept a writer that always emits the same wrong order. The
    // sequential `-T1` run is the ordered frame, so equality with it is the actual job-order gate.
    let ordered = compress(&ours, &input, &["-3", "-T1", "-B512K"]);
    let ordered_md5 = md5(&ordered);
    let expected = expected.as_ref().unwrap();
    if *expected != ordered {
        panic!(
            "-T4: {} B, md5 {expected_md5}; -T1: {} B, md5 {ordered_md5} \
             - the output is not in job-number order (cmp, not size)",
            expected.len(),
            ordered.len()
        );
    }
    say(&format!(
        "mt-layout: 10 runs of -T4 -B512K on 4 MiB (8 jobs) = -T1: {} B, md5 {expected_md5}",
        expected.len()
    ));
}
