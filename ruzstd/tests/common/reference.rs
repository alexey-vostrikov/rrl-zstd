//! The `zstd` 1.6.0 reference, built on demand from the pinned release tarball.
//!
//! Tests that compare bytes with the reference implementation need a `zstd` 1.6.0 build: the
//! binary that writes the frame, and `libzstd.a` + `zstd.h` for the C harnesses the stream tests
//! compile. A checkout carries none of it, and a run that skipped every comparison would be green
//! without having compared anything, so this helper resolves the build itself:
//!
//! * `RRL_ZSTD_REF` (for the single-threaded build) and `RRL_ZSTD_REF_MT` (for the multithreaded
//!   one) still win when set: a caller with an existing build pays nothing and gets exactly the
//!   binary it named.
//! * Otherwise the build lives under `${RRL_ZSTD_REF_ROOT:-$HOME/.cache/rrl-zstd-ref}`:
//!   `1.6.0/` is the single-threaded CLI (`make -C programs zstd-nomt`), `build-mt/` the build
//!   with `ZSTD_MULTITHREAD` (`make -C programs zstd`); both also carry `lib/libzstd.a`,
//!   `lib/zstd.h` and `programs/zstd`.
//! * The tarball comes from `RRL_ZSTD_REF_TARBALL` when set, from the cache root when it is
//!   already downloaded there, and from the release URL otherwise. Its SHA-256 is pinned and
//!   checked before anything is unpacked: a different tarball would silently change the yardstick.
//! * A missing tool, a digest mismatch or a failing build panics naming what was tried and the
//!   command's own output. Falling back to a distro `zstd`, or skipping, is not an option - the same
//!   fail-fast rule the oracle lookups follow elsewhere.
//!
//! One copy of this file serves both the integration tests (`tests/common/mod.rs` declares it) and
//! the crate's own unit tests (`src/tests/mod.rs` includes it through `#[path]`).

#![allow(dead_code)] // the crate's unit tests use a subset of these entry points

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::string::ToString;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The reference version every oracle comparison is pinned to.
pub const VERSION: &str = "1.6.0";

/// SHA-256 of `zstd-1.6.0.tar.gz` from the release page.
const SHA256: &str = "2ba599ae2a257976278e7e71e998433a387bfd18aa7b78678229fd5d84f5e9b8";
const TARBALL: &str = "zstd-1.6.0.tar.gz";
const URL: &str = "https://github.com/meta/zstd/releases/download/v1.6.0/zstd-1.6.0.tar.gz";
/// A build takes well under a minute; waiting longer than this for another process means the lock
/// was left behind by a killed run.
const LOCK_WAIT: Duration = Duration::from_secs(900);

fn non_empty(name: &str) -> Option<std::string::String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Where the reference builds live unless `RRL_ZSTD_REF_ROOT` says otherwise.
pub fn cache_root() -> PathBuf {
    if let Some(root) = non_empty("RRL_ZSTD_REF_ROOT") {
        return PathBuf::from(root);
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache/rrl-zstd-ref")
}

#[derive(Clone, Copy)]
enum Kind {
    /// `zstd-nomt`: the frames the single-threaded layout writes.
    Single,
    /// `zstd` with `ZSTD_MULTITHREAD`: the default ZSTDMT job layout.
    Multithreaded,
}

impl Kind {
    fn dir_name(self) -> &'static str {
        match self {
            Kind::Single => VERSION,
            Kind::Multithreaded => "build-mt",
        }
    }

    fn make_target(self) -> &'static str {
        match self {
            Kind::Single => "zstd-nomt",
            Kind::Multithreaded => "zstd",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Single => "single-threaded",
            Kind::Multithreaded => "multithreaded",
        }
    }

    fn multithreaded(self) -> bool {
        matches!(self, Kind::Multithreaded)
    }
}

/// The single-threaded `zstd` 1.6.0 binary: `RRL_ZSTD_REF` when set, otherwise the cached build
/// under `1.6.0/`, built on first use.
pub fn single_zstd() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        if let Some(path) = non_empty("RRL_ZSTD_REF") {
            return PathBuf::from(path);
        }
        ensure(Kind::Single).join("zstd")
    })
    .clone()
}

/// The multithreaded `zstd` 1.6.0 binary: `RRL_ZSTD_REF_MT` when set, otherwise the cached build
/// under `build-mt/`, built on first use.
pub fn mt_zstd() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        if let Some(path) = non_empty("RRL_ZSTD_REF_MT") {
            return PathBuf::from(path);
        }
        ensure(Kind::Multithreaded).join("zstd")
    })
    .clone()
}

/// A directory holding `libzstd.a` and `zstd.h` of the reference, for compiling a C oracle.
pub fn library_dir() -> PathBuf {
    single_dir().join("lib")
}

/// The directory of the single-threaded build, built on first use.
pub fn single_dir() -> PathBuf {
    ensure(Kind::Single)
}

fn ready(dir: &Path) -> bool {
    dir.join("zstd").is_file()
        && dir.join("programs/zstd").is_file()
        && dir.join("lib/libzstd.a").is_file()
        && dir.join("lib/zstd.h").is_file()
}

fn ensure(kind: Kind) -> PathBuf {
    let root = cache_root();
    let dir = root.join(kind.dir_name());
    if ready(&dir) {
        return dir;
    }
    std::fs::create_dir_all(&root).unwrap_or_else(|error| {
        panic!(
            "reference: cannot create the cache root {}: {error}",
            root.display()
        )
    });
    let lock = root.join(std::format!(".build-{}.lock", kind.dir_name()));
    let _guard = Wait::acquire(lock, &dir);
    if !ready(&dir) {
        build(&root, &dir, kind);
    }
    dir
}

/// Serialises the build between test binaries and concurrent `cargo test` runs.
struct Wait {
    path: Option<PathBuf>,
}

impl Wait {
    fn acquire(path: PathBuf, dir: &Path) -> Self {
        let started = Instant::now();
        loop {
            match std::fs::create_dir(&path) {
                Ok(()) => return Wait { path: Some(path) },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if ready(dir) {
                        return Wait { path: None };
                    }
                    // A killed build leaves the lock behind; do not wait forever on it.
                    let stale = std::fs::metadata(&path)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .map(|age| age > LOCK_WAIT)
                        .unwrap_or(false);
                    if stale {
                        let _ = std::fs::remove_dir(&path);
                        continue;
                    }
                    if started.elapsed() > LOCK_WAIT {
                        panic!(
                            "reference: another process is still building in {}; remove {} if it \
                             died",
                            dir.display(),
                            path.display()
                        );
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(error) => panic!(
                    "reference: cannot create the build lock {}: {error}",
                    path.display()
                ),
            }
        }
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_dir(path);
        }
    }
}

fn build(root: &Path, dir: &Path, kind: Kind) {
    let tarball = tarball_path(root);
    verify_digest(&tarball);
    if dir.exists() {
        std::fs::remove_dir_all(dir)
            .unwrap_or_else(|error| panic!("reference: cannot clear {}: {error}", dir.display()));
    }
    std::fs::create_dir_all(dir)
        .unwrap_or_else(|error| panic!("reference: cannot create {}: {error}", dir.display()));
    let status = Command::new("tar")
        .arg("-C")
        .arg(dir)
        .args(["--strip-components=1", "-xzf"])
        .arg(&tarball)
        .stdin(Stdio::null())
        .status()
        .unwrap_or_else(|error| panic!("reference: failed to start tar: {}", error));
    assert!(
        status.success(),
        "reference: unpacking {} into {} exited with {status}",
        tarball.display(),
        dir.display()
    );

    let jobs = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .to_string();
    run(
        Command::new("make")
            .current_dir(dir)
            .args(["-C", "lib", "-j", &jobs, "libzstd.a"]),
        &std::format!("make -C lib libzstd.a in {}", dir.display()),
    );
    run(
        Command::new("make").current_dir(dir).args([
            "-C",
            "programs",
            "-j",
            &jobs,
            kind.make_target(),
        ]),
        &std::format!(
            "make -C programs {} in {}",
            kind.make_target(),
            dir.display()
        ),
    );

    // `make` leaves the CLI in programs/; the cache layout keeps a copy at the top of the tree,
    // where the oracle lookups in the tests expect `zstd` beside `lib/`.
    let built = dir.join("programs/zstd");
    assert!(
        built.is_file(),
        "reference: make -C programs {} produced no {}",
        kind.make_target(),
        built.display()
    );
    let binary = dir.join("zstd");
    std::fs::copy(&built, &binary).unwrap_or_else(|error| {
        panic!(
            "reference: cannot copy {} to {}: {}",
            built.display(),
            binary.display(),
            error
        )
    });
    let output = Command::new(&binary)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "reference: the {} build finished without a runnable {}: {error}",
                kind.label(),
                binary.display()
            )
        });
    let version = std::format!(
        "{}{}",
        std::string::String::from_utf8_lossy(&output.stdout),
        std::string::String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success() && version.contains(VERSION),
        "reference: {} reports {version:?}, expected version {VERSION}",
        binary.display()
    );
    let help = Command::new(&binary)
        .arg("--help")
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|error| {
            panic!("reference: cannot run {} --help: {error}", binary.display())
        });
    let help = std::format!(
        "{}{}",
        std::string::String::from_utf8_lossy(&help.stdout),
        std::string::String::from_utf8_lossy(&help.stderr)
    );
    let multithreaded = help.contains("-T#") || help.contains("Spawn # compression threads");
    assert_eq!(
        kind.multithreaded(),
        multithreaded,
        "reference: {} is {} build, expected {}",
        binary.display(),
        if multithreaded {
            "a multithreaded"
        } else {
            "a single-threaded"
        },
        kind.label()
    );
    assert!(
        ready(dir),
        "reference: built {} but lib/libzstd.a or programs/zstd is missing",
        dir.display()
    );
}

fn run(command: &mut Command, what: &str) -> std::string::String {
    let output = command
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|error| panic!("reference: failed to start {}: {}", what, error));
    let text = std::format!(
        "{}{}",
        std::string::String::from_utf8_lossy(&output.stdout),
        std::string::String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "{what} failed with {}:\n{text}",
        output.status
    );
    text
}

fn tarball_path(root: &Path) -> PathBuf {
    if let Some(path) = non_empty("RRL_ZSTD_REF_TARBALL") {
        return PathBuf::from(path);
    }
    let local = root.join(TARBALL);
    if local.is_file() {
        return local;
    }
    let partial = root.join(std::format!("{TARBALL}.part-{}", std::process::id()));
    let downloads: [(&str, &[&str]); 2] = [("curl", &["-fsSL", "-o"]), ("wget", &["-q", "-O"])];
    let mut tried = std::vec::Vec::new();
    for (tool, flags) in downloads {
        let mut command = Command::new(tool);
        command
            .args(flags)
            .arg(&partial)
            .arg(URL)
            .stdin(Stdio::null());
        match command.output() {
            Ok(output) if output.status.success() => {
                std::fs::rename(&partial, &local).unwrap_or_else(|error| {
                    panic!(
                        "reference: cannot move the download {} into {}: {error}",
                        partial.display(),
                        local.display()
                    )
                });
                return local;
            }
            Ok(output) => {
                let _ = std::fs::remove_file(&partial);
                tried.push(std::format!(
                    "{tool}: {} {}",
                    output.status,
                    std::string::String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                tried.push(std::format!("{tool}: not found"));
            }
            Err(error) => tried.push(std::format!("{tool}: {error}")),
        }
    }
    panic!(
        "reference: {} is not in {} and could not be downloaded from {URL}; tried: {}",
        TARBALL,
        root.display(),
        tried.join("; ")
    );
}

fn verify_digest(tarball: &Path) -> std::string::String {
    let actual = sha256_of(tarball);
    assert_eq!(
        SHA256,
        actual,
        "reference: {} has SHA-256 {actual}, expected the pinned {SHA256} for zstd {VERSION}",
        tarball.display()
    );
    actual
}

fn sha256_of(path: &Path) -> std::string::String {
    let attempts: [(&str, std::vec::Vec<&std::ffi::OsStr>); 2] = [
        ("sha256sum", std::vec::Vec::from([path.as_os_str()])),
        (
            "shasum",
            std::vec::Vec::from([
                std::ffi::OsStr::new("-a"),
                std::ffi::OsStr::new("256"),
                path.as_os_str(),
            ]),
        ),
    ];
    for (tool, args) in attempts {
        match Command::new(tool).args(&args).stdin(Stdio::null()).output() {
            Ok(output) if output.status.success() => {
                let text = std::string::String::from_utf8_lossy(&output.stdout);
                if let Some(word) = text.split_whitespace().next() {
                    if word.len() == 64 && word.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                        return word.to_ascii_lowercase();
                    }
                }
            }
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => panic!("reference: failed to run {}: {}", tool, error),
        }
    }
    panic!(
        "reference: no sha256 tool (sha256sum, shasum) to check {}",
        path.display()
    );
}
