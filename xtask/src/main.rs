//! Corpus generation and the comparison harness against the C implementation.
//!
//! Corpus, measurement and mutant commands:
//!
//! ```text
//! cargo run -p xtask -- gen-corpus [--dir corpus]
//! cargo run -p xtask -- compare    [--dir corpus] [--level N]
//! cargo run -p xtask -- blob FILE  # our frame on stdout, byte-identical to what compare measures
//! cargo run -p xtask -- mutants sites  [--file LIST]
//! cargo run -p xtask -- mutants shard  --shards N [--file LIST]
//! cargo run -p xtask -- mutants report --dir MUTANTS_OUT [--dir ...] [--sites N]
//! cargo run -p xtask -- coverage --lcov FILE [--strip-prefix P] [--top N]
//! cargo run -p xtask -- crap --json FILE [--threshold 10] [--top 15] [--max-missing 5]
//! ```
//!
//! `crap --max-missing 5` is the phantom gate: it refuses a report where more than 5% of
//! functions have `coverage = null`, because that means `cargo-crap` analyzed files the
//! coverage run never compiled.
//!
//! `gen-corpus` is deterministic: the same seed produces the same bytes, so a size that moves
//! between runs moved because of the codec.
//!
//! `compare` measures three numbers per file — raw, C zstd at the same level, and ours — and
//! verifies on the way that our frame decodes with the C implementation. A size table nobody
//! checked for round-trip is a table of numbers that mean nothing.

mod coverage;
mod crap;
mod json;
mod mutants;
mod sd;

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Instant;

/// The reference binary chosen by [`require_zstd`], so every later call runs the same one.
static REFERENCE_BIN: OnceLock<String> = OnceLock::new();

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let dir = flag(&args, "--dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("corpus"));
    let level: i32 = flag(&args, "--level")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);

    match cmd {
        "gen-corpus" => gen_corpus(&dir),
        "compare" => compare(&dir, level),
        "blob" => blob(&args),
        "mutants" => mutants_command(&args[1..]),
        "coverage" => finish(coverage_command(&args)),
        "crap" => finish(crap_command(&args)),
        other => {
            eprintln!("usage: xtask <gen-corpus|compare|blob|mutants|coverage|crap> [options]");
            if !other.is_empty() {
                eprintln!("unknown command: {other}");
            }
            std::process::exit(2);
        }
    }
}

/// Write our frame for one file to stdout, byte-identical to what `compare` measures.
/// The byte-level budget diff against the C reference starts from this blob.
fn blob(args: &[String]) {
    let path = args
        .iter()
        .skip(1)
        .find(|a| !a.starts_with('-'))
        .cloned()
        .unwrap_or_else(|| panic!("blob FILE"));
    let raw = fs::read(&path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
    // `--level N` so the profiler can look at the other levels; without it this is
    // level 1, which is what `compare` measures.
    let level = match flag(args, "--level").as_deref() {
        Some("1") | None => ruzstd::encoding::CompressionLevel::Fastest,
        Some("3") => ruzstd::encoding::CompressionLevel::Default,
        Some("8") => ruzstd::encoding::CompressionLevel::Better,
        Some(other) => panic!("no such level: {other}"),
    };
    let ours = ruzstd::encoding::compress_to_vec(raw.as_slice(), level);
    std::io::stdout().write_all(&ours).unwrap();
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn flags(args: &[String], name: &str) -> Vec<String> {
    args.iter()
        .enumerate()
        .filter(|(_, a)| a.as_str() == name)
        .filter_map(|(i, _)| args.get(i + 1).cloned())
        .collect()
}

/// The mutation-reporting half of the measurement path.
///
/// `cargo-mutants` prints a list and four outcome files, and nothing machine-readable. This
/// command owns the arithmetic that used to live in `awk`, so `scripts/mutshard.sh` can stay a
/// shell script without a second interpreter in the measurement path.
fn mutants_command(args: &[String]) {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let result = match sub {
        "sites" => mutants_sites(&read_mutants_input(args)),
        "shard" => {
            let shards = match flag(args, "--shards") {
                Some(value) => match value.parse::<usize>() {
                    Ok(shards) => shards,
                    Err(_) => {
                        eprintln!("mutants: --shards is not a number: {value}");
                        std::process::exit(2);
                    }
                },
                None => 4,
            };
            mutants_shard(&read_mutants_input(args), shards)
        }
        "report" => mutants_report(args),
        other => {
            eprintln!("usage: xtask mutants <sites|shard|report> [options]");
            if !other.is_empty() {
                eprintln!("unknown mutants command: {other}");
            }
            std::process::exit(2);
        }
    };
    if let Err(message) = result {
        eprintln!("{message}");
        std::process::exit(2);
    }
}

fn finish(result: Result<(), String>) {
    if let Err(message) = result {
        eprintln!("{message}");
        std::process::exit(2);
    }
}

fn coverage_command(args: &[String]) -> Result<(), String> {
    let path =
        flag(args, "--lcov").ok_or_else(|| "coverage: --lcov PATH is required".to_string())?;
    let input = fs::read_to_string(&path)
        .map_err(|error| format!("coverage: cannot read {path}: {error}"))?;
    let strip_prefix = flag(args, "--strip-prefix").unwrap_or_default();
    let top = number_flag(args, "--top", 10)?;
    print!("{}", coverage::summarize_lcov(&input, &strip_prefix, top)?);
    Ok(())
}

fn crap_command(args: &[String]) -> Result<(), String> {
    let path = flag(args, "--json").ok_or_else(|| "crap: --json PATH is required".to_string())?;
    let input =
        fs::read_to_string(&path).map_err(|error| format!("crap: cannot read {path}: {error}"))?;
    let strip_prefix = flag(args, "--strip-prefix").unwrap_or_default();
    let threshold = flag(args, "--threshold")
        .map(|value| {
            value
                .parse::<f64>()
                .map_err(|_| format!("crap: --threshold is not a number: {value}"))
        })
        .transpose()?
        .unwrap_or(10.0);
    let top = number_flag(args, "--top", 15)?;
    let max_missing = percent_flag(args, "--max-missing")?;
    let entries = crap::parse_entries(&input)?;
    // Gate first: a report scored against code the coverage run never built must not print a
    // plausible function count and top-15 before it fails.
    if let Some(max_missing) = max_missing {
        crap::check_missing(&entries, &strip_prefix, max_missing)?;
    }
    print!("{}", crap::render(&entries, &strip_prefix, threshold, top));
    Ok(())
}

fn percent_flag(args: &[String], name: &str) -> Result<Option<f64>, String> {
    match flag(args, name) {
        Some(value) => {
            let parsed = value
                .parse::<f64>()
                .map_err(|_| format!("{name} is not a number: {value}"))?;
            if !(0.0..=100.0).contains(&parsed) {
                return Err(format!("{name} must be between 0 and 100: {value}"));
            }
            Ok(Some(parsed))
        }
        None => Ok(None),
    }
}

fn number_flag(args: &[String], name: &str, default: usize) -> Result<usize, String> {
    match flag(args, name) {
        Some(value) => {
            let parsed = value
                .parse::<usize>()
                .map_err(|_| format!("{name} is not a number: {value}"))?;
            if parsed == 0 {
                return Err(format!("{name} must be at least 1"));
            }
            Ok(parsed)
        }
        None => Ok(default),
    }
}

fn read_mutants_input(args: &[String]) -> Result<String, String> {
    match flag(args, "--file") {
        Some(path) => fs::read_to_string(&path)
            .map_err(|error| format!("mutants: cannot read {path}: {error}")),
        None => {
            let mut input = String::new();
            std::io::stdin()
                .read_to_string(&mut input)
                .map_err(|error| format!("mutants: cannot read stdin: {error}"))?;
            Ok(input)
        }
    }
}

fn mutants_sites(input: &Result<String, String>) -> Result<(), String> {
    let input = input.as_ref().map_err(Clone::clone)?;
    let counts = mutants::site_counts(input)?;
    let mut total = 0;
    for (file, sites) in &counts {
        println!("{file}\t{sites}");
        total += sites;
    }
    println!("total\t{total}");
    Ok(())
}

fn mutants_shard(input: &Result<String, String>, shards: usize) -> Result<(), String> {
    let input = input.as_ref().map_err(Clone::clone)?;
    for (index, regex) in mutants::shard_regexes(input, shards)?.iter().enumerate() {
        match regex {
            Some(regex) => println!("{index}:({regex})"),
            None => println!("{index}:-"),
        }
    }
    Ok(())
}

fn mutants_report(args: &[String]) -> Result<(), String> {
    let dirs = flags(args, "--dir");
    if dirs.is_empty() {
        return Err("mutants: report needs at least one --dir with mutants.out files".to_string());
    }
    let paths: Vec<PathBuf> = dirs.iter().map(PathBuf::from).collect();
    let paths: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let sites = match flag(args, "--sites") {
        Some(value) => Some(
            value
                .parse::<usize>()
                .map_err(|_| format!("mutants: --sites is not a number: {value}"))?,
        ),
        None => None,
    };
    let report = mutants::read_dirs(&paths, sites)?;
    print!("{}", report.render());
    Ok(())
}

fn gen_corpus(dir: &Path) {
    fs::create_dir_all(dir).expect("cannot create corpus directory");

    let items: Vec<(&str, Vec<u8>)> = vec![
        ("acl-default-gpo.bin", sd::default_gpo()),
        ("acl-delegated-012.bin", sd::delegated(12, 0x5EED_0001)),
        ("acl-delegated-020.bin", sd::delegated(20, 0x5EED_0002)),
        ("acl-delegated-050.bin", sd::delegated(50, 0x5EED_0003)),
        ("acl-single-domain-111.bin", sd::single_domain(111)),
        ("acl-single-domain-1818.bin", sd::single_domain(1818)),
        (
            "acl-foreign-domains-111.bin",
            sd::foreign_domains(111, 0x5EED_0004),
        ),
        ("gpo-gpttmpl.inf", gpttmpl()),
        ("netlogon-logon.bat", logon_bat()),
        ("netlogon-map.vbs", map_vbs()),
        ("netlogon-setup.ps1", setup_ps1()),
    ];

    // Random bytes of the same orders of magnitude. Compression must lose here, which is the
    // only way to notice that the "store raw when compression loses" path is missing.
    let mut rng = sd::Rng::new(0x5EED_0005);
    let random_1k = rng.bytes(1 << 10);
    let random_16k = rng.bytes(16 << 10);

    // A perfectly periodic input. Every match has the same literal length, match
    // length and offset code, which is the only way to reach the RLE table mode -
    // on real descriptors the codes are merely *nearly* constant.
    let mut periodic_16k = Vec::new();
    while periodic_16k.len() < 16 << 10 {
        periodic_16k.push(0xAA);
        periodic_16k.extend(0u8..40);
    }
    periodic_16k.truncate(16 << 10);

    let mut total = 0usize;
    for (name, data) in items.iter().map(|(n, d)| (*n, d.clone())).chain([
        ("random-001k.bin", random_1k),
        ("random-016k.bin", random_16k),
        ("periodic-016k.bin", periodic_16k),
    ]) {
        let path = dir.join(name);
        fs::write(&path, &data).expect("cannot write corpus file");
        total += data.len();
        println!("{:32} {:7} bytes", name, data.len());
    }
    println!("{:32} {:7} bytes", "TOTAL", total);
}

/// `compare` prints one row per corpus file. `diff` is ours against C at the same level:
/// positive means we are smaller, negative means we lost.
fn compare(dir: &Path, level: i32) {
    require_zstd();

    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| {
            eprintln!("cannot read {}: {e}", dir.display());
            eprintln!("run `xtask gen-corpus` first");
            std::process::exit(1);
        })
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    paths.sort();

    println!(
        "{:34} {:>8} {:>8} {:>8} {:>9} {:>10}",
        "file", "raw", "C", "ours", "diff", "ours, µs"
    );

    let mut total_raw = 0usize;
    let mut total_c = 0usize;
    let mut total_ours = 0usize;
    let mut failures = 0;

    for path in &paths {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name == "README.md" {
            continue;
        }
        let raw = fs::read(path).expect("cannot read corpus file");
        let reference = c_size(&raw, level);

        // The harness level maps onto ours the way the API documents it:
        // 1 -> Fastest (the fast strategy), 3 -> Default (lazy), 8 -> Better (lazy2).
        let our_level = match level {
            ..=2 => ruzstd::encoding::CompressionLevel::Fastest,
            3..=5 => ruzstd::encoding::CompressionLevel::Default,
            _ => ruzstd::encoding::CompressionLevel::Better,
        };

        // Timed with the same allocation shape the caller will use: a fresh Vec each time.
        let mut elapsed_us = u128::MAX;
        let mut ours = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            ours = ruzstd::encoding::compress_to_vec(raw.as_slice(), our_level);
            elapsed_us = elapsed_us.min(start.elapsed().as_micros());
        }

        if !decodes_with_c(&ours, &raw) {
            eprintln!("{name}: our frame does not decode with the C implementation");
            failures += 1;
        }

        let diff = (reference as f64 - ours.len() as f64) / reference as f64 * 100.0;
        let raw_len = raw.len();
        println!(
            "{name:34} {raw_len:>8} {reference:>8} {:>8} {diff:>8.1}% {elapsed_us:>10}",
            ours.len()
        );

        total_raw += raw.len();
        total_c += reference;
        total_ours += ours.len();
    }

    let diff = (total_c as f64 - total_ours as f64) / total_c as f64 * 100.0;
    println!(
        "{:34} {total_raw:>8} {total_c:>8} {total_ours:>8} {diff:>8.1}%",
        "TOTAL"
    );
    if failures > 0 {
        eprintln!("{failures} file(s) failed round-trip through the C implementation");
        std::process::exit(1);
    }
}

/// The one reference version this project measures against.
///
/// Not "whatever zstd the image has": the reference used to be 1.4.8 because that is what `apt` in
/// bullseye ships, and the image is pinned for glibc rather than for zstd. A yardstick that is a
/// side effect of a base image cannot answer whether we are competitive, and it moves without
/// anyone deciding it should. `scripts/ref-build.sh` builds this version from a digest-checked
/// tarball; `docs/level-mapping.md` and every size table assume it.
const REFERENCE_VERSION: &str = "1.6.0";

/// The binary to run, honouring `RRL_ZSTD_REF` so one build is shared between checkouts.
fn reference_zstd() -> String {
    match std::env::var("RRL_ZSTD_REF") {
        Ok(dir) => format!("{dir}/{REFERENCE_VERSION}/zstd"),
        Err(_) => "zstd".to_string(),
    }
}

/// Refuse anything but the pinned reference, and say how to get it.
///
/// A wrong version is a hard error rather than a warning: a table compared against another
/// zstd is not a slightly stale measurement, it is a measurement of something else. 1.6.0 and
/// 1.4.8 disagree on 80 of the 297 rows of `ZSTD_defaultCParameters` and on whether the greedy
/// through lazy2 strategies use the row-based match finder at all.
fn require_zstd() -> String {
    let binary = reference_zstd();
    match Command::new(&binary).arg("--version").output() {
        Ok(out) if out.status.success() => {
            let banner = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let found = banner
                .split(|c: char| !(c.is_ascii_digit() || c == '.'))
                .find(|s| s.matches('.').count() >= 2)
                .unwrap_or("")
                .to_string();
            if found != REFERENCE_VERSION {
                eprintln!("the reference is zstd {found}, this project measures against {REFERENCE_VERSION}");
                eprintln!("  binary: {binary}");
                eprintln!(
                    "run scripts/ref-build.sh and set RRL_ZSTD_REF to the directory it prints"
                );
                std::process::exit(1);
            }
            println!("reference: zstd {found} ({binary})");
            REFERENCE_BIN.set(binary.clone()).ok();
            binary
        }
        _ => {
            eprintln!("`{binary}` did not run; is the reference built?");
            eprintln!("run scripts/ref-build.sh and set RRL_ZSTD_REF to the directory it prints");
            std::process::exit(1);
        }
    }
}

/// The match finder keeps two 128 KiB slices (`MatchGeneratorDriver::new(1024 * 128, 2)`
/// in `encoding::match_generator`), so our frames describe `windowLog = 18`. Matching
/// against the previous block is worth ~6 percentage points on prose: with a single
/// slice the matcher could not refer to anything before the current 128 KiB block. The reference has to be
/// run with the same window: reading from stdin leaves the content size unknown, and C then
/// declares its default window for the level (512 KiB at level 1). The declared window never
/// changes a size here - every offset we emit is below 128 KiB - but an unequal declaration makes
/// the frames differ in the descriptor byte and invites the wrong explanation for it.
const REFERENCE_WINDOW_LOG: u32 = 18;

/// Run `zstd` with `input` on its stdin and return (succeeded, stdout).
///
/// The input is written from a separate thread: `zstd` starts producing output before
/// it has consumed the whole input, and the two pipes (64 KiB each on Linux) deadlock
/// if the payload does not fit into them - the parent blocks writing, the child blocks
/// writing its result. That never showed on the corpus, where every frame is a couple
/// of kilobytes, but a multi-megabyte file hangs `compare` forever.
fn run_zstd(args: &[&str], input: &[u8]) -> (bool, Vec<u8>) {
    let binary = REFERENCE_BIN.get().cloned().unwrap_or_else(reference_zstd);
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("cannot start zstd");
    let mut stdin = child.stdin.take().expect("no stdin");
    let payload = input.to_vec();
    let writer = std::thread::spawn(move || {
        // A broken pipe here means zstd exited early; the status below reports it.
        let _ = stdin.write_all(&payload);
    });
    let out = child.wait_with_output().expect("zstd did not finish");
    let _ = writer.join();
    (out.status.success(), out.stdout)
}

fn c_size(raw: &[u8], level: i32) -> usize {
    // `--no-check` puts both sides on the same basis: our frame is built without the
    // `hash` feature and stores no checksum, and the xattr consumer does not want to pay
    // 4 bytes per blob for integrity the filesystem already provides. Comparing a
    // checksummed reference against an unchecksummed frame inflates every small-file
    // gap by 4.
    let level_arg = format!("-{level}");
    let window_arg = format!("--zstd=wlog={REFERENCE_WINDOW_LOG}");
    let (ok, stdout) = run_zstd(
        &[&level_arg, "-q", "--no-check", &window_arg, "--stdout", "-"],
        raw,
    );
    assert!(ok, "reference zstd failed on a corpus file");
    assert!(!stdout.is_empty(), "reference zstd produced no output");
    stdout.len()
}

fn decodes_with_c(ours: &[u8], raw: &[u8]) -> bool {
    let (ok, stdout) = run_zstd(&["-d", "-q", "--stdout", "-"], ours);
    ok && stdout == raw
}

/// A secedit security template. Real templates run to several kilobytes of privilege and
/// registry entries, and their text is what a GPO actually stores in SYSVOL.
fn gpttmpl() -> Vec<u8> {
    let privileges = [
        (
            "SeAssignPrimaryTokenPrivilege",
            &["*S-1-5-20", "*S-1-5-19"][..],
        ),
        ("SeAuditPrivilege", &["*S-1-5-19", "*S-1-5-20"][..]),
        ("SeBackupPrivilege", &["*S-1-5-32-544", "*S-1-5-32-551"][..]),
        ("SeBatchLogonRight", &["*S-1-5-32-544", "*S-1-5-32-559"][..]),
        (
            "SeChangeNotifyPrivilege",
            &["*S-1-1-0", "*S-1-5-11", "*S-1-5-32-544"][..],
        ),
        (
            "SeCreateGlobalPrivilege",
            &["*S-1-5-19", "*S-1-5-20", "*S-1-5-32-544"][..],
        ),
        ("SeDebugPrivilege", &["*S-1-5-32-544"][..]),
        ("SeDenyNetworkLogonRight", &["*S-1-5-32-546"][..]),
        ("SeDenyRemoteInteractiveLogonRight", &["*S-1-5-32-546"][..]),
        ("SeEnableDelegationPrivilege", &["*S-1-5-32-544"][..]),
        (
            "SeImpersonatePrivilege",
            &["*S-1-5-19", "*S-1-5-20", "*S-1-5-32-544", "*S-1-5-32-555"][..],
        ),
        (
            "SeInteractiveLogonRight",
            &["*S-1-5-32-544", "*S-1-5-32-555"][..],
        ),
        ("SeLoadDriverPrivilege", &["*S-1-5-32-544"][..]),
        (
            "SeNetworkLogonRight",
            &["*S-1-1-0", "*S-1-5-11", "*S-1-5-32-544"][..],
        ),
        (
            "SeRemoteInteractiveLogonRight",
            &["*S-1-5-32-544", "*S-1-5-32-555"][..],
        ),
        (
            "SeRestorePrivilege",
            &["*S-1-5-32-544", "*S-1-5-32-551"][..],
        ),
        ("SeSecurityPrivilege", &["*S-1-5-32-544"][..]),
        (
            "SeShutdownPrivilege",
            &["*S-1-5-32-544", "*S-1-5-32-549"][..],
        ),
        ("SeSystemEnvironmentPrivilege", &["*S-1-5-32-544"][..]),
        (
            "SeSystemtimePrivilege",
            &["*S-1-5-32-544", "*S-1-5-32-549"][..],
        ),
        ("SeTakeOwnershipPrivilege", &["*S-1-5-32-544"][..]),
        ("SeTcbPrivilege", &["*S-1-5-18"][..]),
    ];

    let mut s = String::new();
    s.push_str("[Unicode]\r\nUnicode=yes\r\n[System Access]\r\n");
    s.push_str("MinimumPasswordAge = 1\r\nMaximumPasswordAge = 60\r\n");
    s.push_str("MinimumPasswordLength = 12\r\nPasswordComplexity = 1\r\n");
    s.push_str("PasswordHistorySize = 24\r\nLockoutBadCount = 5\r\n");
    s.push_str("ResetLockoutCount = 15\r\nLockoutDuration = 15\r\n");
    s.push_str("RequireLogonToChangePassword = 0\r\nClearTextPassword = 0\r\n");
    s.push_str("EnableAdminAccount = 0\r\nEnableGuestAccount = 0\r\n");
    s.push_str("[Event Audit]\r\nAuditSystemEvents = 3\r\nAuditLogonEvents = 3\r\n");
    s.push_str("AuditObjectAccess = 2\r\nAuditPrivilegeUse = 3\r\n");
    s.push_str("AuditPolicyChange = 3\r\nAuditAccountManage = 3\r\n");
    s.push_str("AuditProcessTracking = 0\r\nAuditDSAccess = 2\r\nAuditAccountLogon = 3\r\n");
    s.push_str("[Registry Values]\r\n");
    s.push_str("MACHINE\\System\\CurrentControlSet\\Control\\Lsa\\LimitBlankPasswordUse=4,1\r\n");
    s.push_str("MACHINE\\System\\CurrentControlSet\\Control\\Lsa\\RestrictAnonymous=4,1\r\n");
    s.push_str("MACHINE\\System\\CurrentControlSet\\Services\\LanmanServer\\Parameters\\RequireSecuritySignature=4,1\r\n");
    s.push_str("MACHINE\\System\\CurrentControlSet\\Services\\LanmanServer\\Parameters\\EnableSecuritySignature=4,1\r\n");
    s.push_str("MACHINE\\System\\CurrentControlSet\\Services\\LanmanWorkstation\\Parameters\\RequireSecuritySignature=4,1\r\n");
    s.push_str("MACHINE\\Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\System\\ConsentPromptBehaviorAdmin=4,1\r\n");
    s.push_str("MACHINE\\Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\System\\EnableLUA=4,1\r\n");
    s.push_str("[Privilege Rights]\r\n");
    for (name, sids) in privileges {
        s.push_str(&format!("{name} = {}\r\n", sids.join(",")));
    }
    s.push_str("[Group Membership]\r\n");
    s.push_str("*S-1-5-32-544__Members = *S-1-5-21-1041538422-176691946-3890690068-500\r\n");
    s.push_str("*S-1-5-32-555__Members = *S-1-5-21-1041538422-176691946-3890690068-1602\r\n");
    s.push_str("[Version]\r\nsignature=\"$CHICAGO$\"\r\nRevision=1\r\n");
    s.into_bytes()
}

fn logon_bat() -> Vec<u8> {
    let mut s = String::new();
    s.push_str("@echo off\r\n");
    s.push_str("rem Logon script distributed through NETLOGON.\r\n");
    s.push_str("setlocal\r\n");
    s.push_str("if \"%LOGONSERVER%\"==\"\" goto :end\r\n");
    for share in [
        "dfs-public",
        "dfs-departments",
        "dfs-profiles",
        "dfs-archive",
    ] {
        s.push_str(&format!(
            "net use \\\\%LOGONSERVER%\\{share} /persistent:no >nul 2>&1\r\n"
        ));
    }
    for printer in [
        "\\\\print01\\PRN-FLOOR-1",
        "\\\\print01\\PRN-FLOOR-2",
        "\\\\print02\\PRN-ACCOUNTING",
    ] {
        s.push_str(&format!(
            "rundll32 printui.dll,PrintUIEntry /in /n \"{printer}\"\r\n"
        ));
    }
    s.push_str("if exist \"%LOGONSERVER%\\NETLOGON\\%USERNAME%.bat\" call \"%LOGONSERVER%\\NETLOGON\\%USERNAME%.bat\"\r\n");
    s.push_str(":end\r\nendlocal\r\nexit /b 0\r\n");
    s.into_bytes()
}

fn map_vbs() -> Vec<u8> {
    let mut s = String::new();
    s.push_str("' Drive mapping for the logon script; kept in VBScript for policy reasons.\r\n");
    s.push_str("Option Explicit\r\n");
    s.push_str("Dim net, server, share, letter, i\r\n");
    s.push_str("Set net = CreateObject(\"WScript.Network\")\r\n");
    s.push_str("server = net.ComputerName\r\n");
    s.push_str("For i = 0 To 3\r\n");
    s.push_str("    Select Case i\r\n");
    for (i, (letter, share)) in [
        ("P", "dfs-public"),
        ("H", "dfs-profiles"),
        ("S", "dfs-departments"),
        ("A", "dfs-archive"),
    ]
    .iter()
    .enumerate()
    {
        s.push_str(&format!(
            "        Case {i}: letter = \"{letter}:\": share = \"\\\\%LOGONSERVER%\\{share}\"\r\n"
        ));
    }
    s.push_str("    End Select\r\n");
    s.push_str("    On Error Resume Next\r\n");
    s.push_str("    net.MapNetworkDrive letter, share, False\r\n");
    s.push_str("    If Err.Number <> 0 Then WScript.Echo \"mapping \" & letter & \" failed\"\r\n");
    s.push_str("    On Error Goto 0\r\n");
    s.push_str("Next\r\n");
    s.into_bytes()
}

fn setup_ps1() -> Vec<u8> {
    let mut s = String::new();
    s.push_str("<#\r\n  Runs once per machine at startup, from NETLOGON.\r\n#>\r\n");
    s.push_str("param([string]$Domain = $env:USERDNSDOMAIN)\r\n");
    s.push_str("$ErrorActionPreference = 'Stop'\r\n");
    s.push_str("$log = Join-Path $env:ProgramData 'rrl-setup.log'\r\n");
    s.push_str("function Write-Log($msg) {\r\n");
    s.push_str("    $line = '{0} {1}' -f (Get-Date -Format o), $msg\r\n");
    s.push_str("    Add-Content -Path $log -Value $line\r\n");
    s.push_str("}\r\n");
    s.push_str("Write-Log \"joining domain $Domain\"\r\n");
    s.push_str("$reg = 'HKLM:\\SOFTWARE\\Policies\\SkalaR\\Client'\r\n");
    s.push_str("New-Item -Path $reg -Force | Out-Null\r\n");
    s.push_str("Set-ItemProperty -Path $reg -Name 'Domain' -Value $Domain\r\n");
    s.push_str("Set-ItemProperty -Path $reg -Name 'LdapServer' -Value \"ldap://$Domain\"\r\n");
    s.push_str("Set-ItemProperty -Path $reg -Name 'Ssysvol' -Value \"\\\\$Domain\\SYSVOL\"\r\n");
    s.push_str("foreach ($svc in 'LanmanWorkstation','LanmanServer') {\r\n");
    s.push_str("    Write-Log \"configuring $svc\"\r\n");
    s.push_str("    Set-Service -Name $svc -StartupType Automatic\r\n");
    s.push_str("    Restart-Service -Name $svc -Force\r\n");
    s.push_str("}\r\n");
    s.push_str("Write-Log 'done'\r\n");
    s.into_bytes()
}
