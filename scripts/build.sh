#!/bin/sh
# Build the port in a directory that is reused, because cargo is already incremental.
#
# WHAT WAS ACTUALLY SLOW. Not the compiler: a build with nothing changed in a warm target
# directory takes 0.48 s, and a build after touching one crate takes 24.5 s. What took 306 s was
# starting from an empty directory - and the habit in this port was to make a new one per task
# (`target-449`, `target-12915`, `target-12916`, ...), so nearly every build was cold.
#
# WHY NOT `profile.release.incremental = true`. It builds, but it costs the thing the whole port
# is measured by: with `lto = "fat"` in the profile, level 5 on `corpus/README.md` came out at
# 2 355 033 Ir incremental against 2 270 482 without, +84 551 (+3.7 %), reproduced twice. rustc
# keeps incremental units and stops inlining across them, so fat LTO has nothing left to do.
# A slower build is cheaper than a metric that moves when the source does not.
#
# THE TWO DIRECTORIES ARE FIXED ON PURPOSE. `RUSTFLAGS` is part of cargo's fingerprint, so the
# CLI build and the `target-cpu=x86-64` build for callgrind cannot share one directory - the first
# would evict the second on every switch. Two directories, named once, reused for every task.
#
# USAGE
#   scripts/build.sh cli      release CLI, target-cli          (~24 s warm, 5 min cold)
#   scripts/build.sh ir       framedump for callgrind, zst-ir   (~24 s warm, 5 min cold)
#   scripts/build.sh check    dev-profile type check, seconds    - the edit loop
#   scripts/build.sh test     dev-profile tests
#   scripts/build.sh test-release   release-profile tests
#
# `test-release` exists because the suite had never been built in release: a test called a
# `#[cfg(debug_assertions)]` helper unconditionally, so `cargo test --release` stopped at seven
# `E0599`s and nobody noticed, since `tests.sh` only ran the dev profile. The release run is the
# faster one (8.3 s against 46.0 s of test time, 9 s against 50 s wall; see
# `docs/release-tests.md`), and it compiles the matcher's window-consistency check under
# `cfg(any(debug_assertions, test))`, so it is not a less-checked run. `scripts/tests.sh` keeps dev
# as its default and takes `RRL_TEST_PROFILE=release` for this one.
#
# `RRL_REFERENCE_MOUNT` adds a read-only mount of a host directory at the path the tests default
# to inside the container (`/tmp/.cache/rrl-zstd-ref/1.6.0`, because `HOME=/tmp` there). `none`
# means no mount. `scripts/tests.sh` sets it from `RRL_REFERENCE_MOUNT` or auto-detects the
# single-threaded reference build; see `docs/tests-from-upstream.md`.
#
# `RRL_MT_REFERENCE_MOUNT` does the same for the MT build at
# `/tmp/.cache/rrl-zstd-ref/build-mt`. The MT-layout test compares the default frame with that
# build, so `scripts/tests.sh` mounts it as well; without it the test fails instead of skipping.
#
# Every mode prints the elapsed time and the md5 of the binary it produced: a warm rebuild that
# reports the same number is a no-op, and a changed source that reports the same md5 did not
# rebuild.

set -eu

MODE=${1:-cli}

IMAGE=${RRL_IMAGE:-rust:1.99.1-bullseye}
CACHE=${RRL_CACHE:-$HOME/.cache/rrl}
CLI_DIR=${RRL_CLI_TARGET:-$CACHE/target-cli}
IR_DIR=${RRL_IR_TARGET:-$CACHE/zst-ir}
FEATURES="cli,lzma,lz4,zlib"
REFERENCE_MOUNT=${RRL_REFERENCE_MOUNT:-}
if [ "$REFERENCE_MOUNT" = none ]; then
    REFERENCE_MOUNT=
fi
MT_REFERENCE_MOUNT=${RRL_MT_REFERENCE_MOUNT:-}
if [ "$MT_REFERENCE_MOUNT" = none ]; then
    MT_REFERENCE_MOUNT=
fi
# The C oracles link against `libzstd.a`, which the CLI mount does not always include (it may be
# only `programs/`). Mount the full cached reference at the path `streamseq.c` documents, so the
# stream parity test can build its oracle inside the same image as the test binary.
REFERENCE_ROOT=${RRL_REFERENCE_ROOT:-$HOME/.cache/rrl-zstd-ref/1.6.0}

cd "$(dirname "$0")/.."

mkdir -p "$CLI_DIR" "$IR_DIR"

# One docker invocation, so the clock measures the build and not the container start.
run() {
    target_dir=$1
    shift
    start=$(date +%s)
    set -- -v "$PWD:/w" \
        -v rrl-cargo-bullseye:/cargo \
        -v "$target_dir:/target" \
        -w /w -u "$(id -u):$(id -g)" \
        -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
        "$@"
    # Prepended so the references are at the tests' default HOME paths, not checkout-relative ones.
    if [ -n "$REFERENCE_MOUNT" ]; then
        set -- -v "$REFERENCE_MOUNT:/tmp/.cache/rrl-zstd-ref/1.6.0:ro" "$@"
    fi
    if [ -n "$MT_REFERENCE_MOUNT" ]; then
        set -- -v "$MT_REFERENCE_MOUNT:/tmp/.cache/rrl-zstd-ref/build-mt:ro" "$@"
    fi
    if [ -d "$REFERENCE_ROOT" ]; then
        set -- -v "$REFERENCE_ROOT:/ref/1.6.0:ro" "$@"
    fi
    # Overrides name a path *inside* the container, so they have to survive the docker boundary.
    if [ -n "${RRL_ZSTD_REF:-}" ]; then
        set -- -e "RRL_ZSTD_REF=$RRL_ZSTD_REF" "$@"
    fi
    if [ -n "${RRL_ZSTD_REF_MT:-}" ]; then
        set -- -e "RRL_ZSTD_REF_MT=$RRL_ZSTD_REF_MT" "$@"
    fi
    if [ -n "${RRL_ZSTD_OUR:-}" ]; then
        set -- -e "RRL_ZSTD_OUR=$RRL_ZSTD_OUR" "$@"
    fi
    docker run --rm "$@"
    echo "build: $(($(date +%s) - start)) s in $target_dir"
}

report() {
    bin=$1
    if [ -x "$bin" ]; then
        printf 'build: %s bytes, md5 %s\n' "$(wc -c < "$bin")" "$(md5sum "$bin" | cut -d' ' -f1)"
    else
        echo "build: no binary at $bin" >&2
        exit 1
    fi
}

case "$MODE" in
cli)
    run "$CLI_DIR" "$IMAGE" sh -c \
        "cargo build --release --features $FEATURES"
    report "$CLI_DIR/release/zstd"
    ;;
ir)
    # `-C target-cpu=x86-64` is what makes the instruction counts comparable to the reference
    # build in `scripts/ir-parity.sh`; it is in the fingerprint, hence the separate directory.
    run "$IR_DIR" -e "RUSTFLAGS=-C target-cpu=x86-64" "$IMAGE" sh -c \
        'cargo build --release -p ruzstd --example framedump'
    report "$IR_DIR/release/examples/framedump"
    ;;
check)
    run "$CLI_DIR" "$IMAGE" sh -c "cargo check --features $FEATURES"
    ;;
test)
    run "$CLI_DIR" "$IMAGE" sh -c "cargo test --features $FEATURES --no-fail-fast"
    ;;
test-release)
    # Same target directory as `test`: cargo keeps `debug/` and `release/` apart, so the two
    # profiles do not evict each other and a switch costs no rebuild of the other one.
    run "$CLI_DIR" "$IMAGE" sh -c "cargo test --release --features $FEATURES --no-fail-fast"
    ;;
*)
    echo "build: unknown mode '$MODE' (cli, ir, check, test, test-release)" >&2
    exit 2
    ;;
esac
