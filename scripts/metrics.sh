#!/usr/bin/env bash
# One command that prints the three numbers ub-mode asks for: coverage, CRAP, duplication.
#
# Why a script and not three remembered invocations: the interesting failure modes here are
# silent. `--summary-only` drops the `DA:` lines CRAP needs; a literal prefix in `SF:` makes
# cargo-crap match zero files and score every function at 0% coverage (which reads as a wall
# of CRAP 12.0 entries, not as an error); a `/target` created by a previous root-uid run turns
# the report into empty output. Each of those still exits 0, so the script checks the
# artefacts instead of trusting the exit code.
#
# The measurement path is Rust only: cargo-llvm-cov, cargo-crap, cargo-dupes and `xtask`. The
# two small summaries that used to be interpreter heredocs now live in `xtask` because the
# native tables cannot carry the published numbers. This is not cosmetic:
#
# - `cargo llvm-cov report --text --summary-only` silently ignores `--summary-only` in
#   cargo-llvm-cov 0.6.18 (the flag is documented for --json/--lcov/--cobertura only) and
#   prints an annotated listing instead of a table. The JSON summary counts lines differently
#   from LCOV: on one run, 23 832 lines / 87.50% against 23 529 / 87.94%, so it cannot replace
#   the old number either. `xtask coverage` therefore reads the same LCOV the old block read.
# - `cargo crap --format human` prints a pretty top-N table, but no function count and no
#   median, and its footer counts only the rows shown. Dropping those two numbers would break
#   comparison with docs/metrics-baseline.md, so `xtask crap` renders them from the JSON that
#   cargo-crap already writes. The human table is still saved as an artefact.
#
# Usage:
#   scripts/metrics.sh                      # measure and print
#   scripts/metrics.sh --keep               # keep the raw lcov next to the output
#   METRICS_LCOV=path scripts/metrics.sh    # re-render summaries from a saved lcov
#   METRICS_IN_DOCKER=0 scripts/metrics.sh  # run the pinned tools already on PATH (CI)
#
# Environment: needs docker and the pinned image below unless METRICS_IN_DOCKER=0.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
IN_DOCKER=${METRICS_IN_DOCKER:-1}
if [ "$IN_DOCKER" = 1 ]; then
    . "$REPO/scripts/image.sh"
    ensure_image
fi
CARGO_VOLUME=${CARGO_VOLUME:-rrl-cargo-bullseye}
TARGET=${TARGET:-$HOME/.cache/rrl/target-zstd-cov}
OUT=${OUT:-$REPO/target/metrics}
# Features to build with. This list is the shipped surface: every feature that compiles code
# under `ruzstd/src`. It is not a convenience default. `cargo-crap` analyzes every file under
# `--path`, but `cargo llvm-cov` instruments only what these features compile; with a subset,
# functions from `cli`, `zlib`, `lz4` and `lzma` have `coverage = null`, which cargo-crap scores
# as 0% and turns into CRAP = CC² + CC. The top of such a report is the list of unmeasured code,
# not the list of the worst code. `--all-features` is still not an option: it turns on
# `rustc-dep-of-std`, whose `core`/`alloc` stubs only exist inside a rustc bootstrap.
# `instrumentation` is excluded because it changes the code being measured.
FEATURES=${FEATURES:-cli,dict_builder,zlib,lz4,lzma,fuzz_exports}
# Percentage of functions allowed to have no coverage data (cargo-crap `coverage = null`).
# The honest shipped-surface run has 26 such functions (2.1%: test helpers and the dump
# helpers); a feature subset has hundreds. 5% is above the honest noise and far below a subset.
MAX_MISSING=${METRICS_MAX_MISSING:-5}

mkdir -p "$OUT" "$TARGET"
COMMIT=$(git -C "$REPO" rev-parse --short HEAD)
BRANCH=$(git -C "$REPO" rev-parse --abbrev-ref HEAD)

# Paths as the measured process sees them. In docker the repository is /w and the artefact
# directory is /out; without docker they are the host paths, so one set of command strings
# serves both modes.
if [ "$IN_DOCKER" = 1 ]; then
    W=/w
    OUTD=/out
else
    W=$REPO
    OUTD=$OUT
    export CARGO_TARGET_DIR=$TARGET
fi

# Reference binaries for the tests that refuse to skip without an oracle. `scripts/tests.sh`
# mounts build-bullseye under the 1.6.0 name; the same layout is used here. On a host without
# the cache (CI) the tests fail, and `--ignore-run-fail` still produces the coverage report:
# the separate test job owns "tests pass", this job owns "the report exists".
MOUNT_ARGS=()
if [ "$IN_DOCKER" = 1 ]; then
    REF_MOUNT=${RRL_REFERENCE_MOUNT:-$HOME/.cache/rrl-zstd-ref/build-bullseye}
    if [ "$REF_MOUNT" != none ] && [ -e "$REF_MOUNT/programs/zstd" ] && [ ! -e "$REF_MOUNT/zstd" ]; then
        REF_MOUNT=$REF_MOUNT/programs
    fi
    if [ "$REF_MOUNT" != none ] && [ -e "$REF_MOUNT/zstd" ]; then
        MOUNT_ARGS+=(-v "$REF_MOUNT:/tmp/.cache/rrl-zstd-ref/1.6.0:ro")
    fi
    MT_MOUNT=${RRL_MT_REFERENCE_MOUNT:-$HOME/.cache/rrl-zstd-ref/build-mt}
    if [ "$MT_MOUNT" != none ] && [ -e "$MT_MOUNT/programs/zstd" ] && [ ! -e "$MT_MOUNT/zstd" ]; then
        MT_MOUNT=$MT_MOUNT/programs
    fi
    if [ "$MT_MOUNT" != none ] && [ -e "$MT_MOUNT/zstd" ]; then
        MOUNT_ARGS+=(-v "$MT_MOUNT:/tmp/.cache/rrl-zstd-ref/build-mt:ro")
    fi
fi

# The catalogue must belong to us before the first mount: docker creates mount points as
# root, and `cargo llvm-cov` then dies on `failed to create directory ... Permission denied`
# while `cargo crap` quietly prints an empty report.
if [ "$IN_DOCKER" = 1 ] && [ "$(stat -c '%U' "$TARGET")" != "$(id -un)" ]; then
    echo "metrics: $TARGET is owned by $(stat -c '%U' "$TARGET"), not $(id -un)" >&2
    echo "metrics: recreate it as yourself; a root-owned target writes an empty report" >&2
    exit 2
fi

run() {
    if [ "$IN_DOCKER" != 1 ]; then
        # `.cargo-crap.toml` is read from the working directory, so a no-docker run must start
        # where the docker run starts.
        ( cd "$REPO" && sh -c "$*" )
        return
    fi
    docker run --rm \
        --memory=6g --memory-swap=6g --cpus=6 \
        -v "$REPO":/w \
        -v "$CARGO_VOLUME":/cargo \
        -v "$TARGET":/target \
        -v "$OUT":/out \
        "${MOUNT_ARGS[@]}" \
        -w /w -u "$(id -u):$(id -g)" \
        -e HOME=/tmp \
        -e CARGO_HOME=/cargo \
        -e CARGO_TARGET_DIR=/target \
        -e CARGO_TERM_COLOR=never \
        -e CARGO_INCREMENTAL=0 \
        -e RUST_TEST_THREADS=4 \
        -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
        "$IMAGE" sh -c "$*"
}

echo "== метрики ruzstd: $COMMIT ($BRANCH), фичи: $FEATURES, docker: $IN_DOCKER"

# 1. Coverage. No `--summary-only`: it writes LF/LH counters and drops every `DA:` line, and
#    CRAP then sees 0% coverage for the whole crate.
if [ -n "${METRICS_LCOV:-}" ]; then
    if [ ! -e "$METRICS_LCOV" ]; then
        echo "metrics: METRICS_LCOV=$METRICS_LCOV does not exist" >&2
        exit 2
    fi
    cp "$METRICS_LCOV" "$OUT/lcov.info"
    echo "== пересчёт по сохранённому lcov: $METRICS_LCOV"
else
    run "cargo llvm-cov -p ruzstd --features $FEATURES --lcov --no-cfg-coverage \
         --output-path '$OUTD/lcov.info' --ignore-run-fail" > "$OUT/coverage.log" 2>&1 || true
    if ! grep -q 'Finished report saved' "$OUT/coverage.log"; then
        echo "metrics: llvm-cov did not write a report, see $OUT/coverage.log" >&2
        tail -20 "$OUT/coverage.log" >&2
        exit 2
    fi
fi
if [ ! -f "$OUT/lcov.info" ]; then
    echo "metrics: llvm-cov produced no lcov.info" >&2
    exit 2
fi
DA=$(grep -c '^DA:' "$OUT/lcov.info" || true)
if [ "${DA:-0}" -eq 0 ]; then
    echo "metrics: lcov has no DA: lines — CRAP would score every function at 0%" >&2
    exit 2
fi

# 2. Line coverage over our own non-test files. Test files are excluded on purpose: they are
#    written together with the tests and are covered by construction, so they only inflate.
run "cargo run -q -p xtask -- coverage --lcov '$OUTD/lcov.info' --strip-prefix '$W/'" \
    | tee "$OUT/coverage-summary.txt"
if ! grep -q '^всего своих файлов ' "$OUT/coverage-summary.txt"; then
    echo "metrics: coverage summary is empty — refusing to publish zeros" >&2
    exit 2
fi

# 3. CRAP against the same lcov. Run from the workspace root with an absolute `--path`: the
#    lcov records are `/w/ruzstd/src/...`, and any other base makes cargo-crap report
#    "0 matched" — after which every function scores as uncovered and the result is nonsense.
run "cargo crap --path '$W/ruzstd' --lcov '$OUTD/lcov.info' --threshold 10 --min 0 --format json \
     > '$OUTD/crap.json' 2> '$OUTD/crap.err'; echo код=\$?" | tee "$OUT/crap-status.txt"
if grep -q 'no overlap between the analyzed sources' "$OUT/crap.err"; then
    echo "metrics: cargo-crap matched no files — check the lcov root prefix" >&2
    exit 2
fi
# The native human table, kept as an artefact for readers. Its numbers are not parsed: the
# table has no function count and no median, so `xtask crap` renders those from the JSON.
run "cargo crap --path '$W/ruzstd' --lcov '$OUTD/lcov.info' --threshold 10 --min 0 \
     --format human --top 15 > '$OUTD/crap-human.txt' 2>> '$OUTD/crap.err'"
if [ ! -s "$OUT/crap-human.txt" ]; then
    echo "metrics: cargo-crap human report is empty" >&2
    exit 2
fi
# The phantom gate lives in the same `xtask crap` run: it counts functions whose `coverage` is
# `null` (the file was analyzed but never built for coverage) and exits 2 when their share is
# above `$MAX_MISSING`, naming the files. The gate runs before the summary is printed, so a
# subset run fails with the phantom list instead of publishing a plausible 285.
crap_status=0
run "cargo run -q -p xtask -- crap --json '$OUTD/crap.json' --strip-prefix '$W/ruzstd/' \
     --threshold 10 --top 15 --max-missing '$MAX_MISSING'" | tee "$OUT/crap-summary.txt" \
    || crap_status=$?
if [ "$crap_status" -ne 0 ]; then
    echo "metrics: CRAP report does not cover the shipped surface (gate) — see the file list above" >&2
    exit 2
fi
if ! grep -q '^функций ' "$OUT/crap-summary.txt"; then
    echo "metrics: CRAP summary is empty — refusing to publish zeros" >&2
    exit 2
fi

# 4. Duplication, test code excluded.
#
# `--exclude-tests` covers inline `#[cfg(test)]` items, but cargo-dupes 0.2.1 does not follow an
# out-of-line `mod tests;` into its file. `src/tests/` and `src/cli/mt_pool/tests.rs` were therefore
# still analyzed: 29 units, one 12-line group. `--exclude tests` matches the `tests` path component
# and removes both. Measured at the ZSTD-2.6 tip: no flag 1840 units, `--exclude-tests` 1124,
# both flags 1095. Without this line the published number includes test code.
run "cargo dupes -p '$W/ruzstd/src' --exclude-tests --exclude tests stats" | tee "$OUT/dupes.txt"

echo
echo "== артефакты: $OUT (lcov.info, coverage.log, crap.json, crap-human.txt, crap-summary.txt)"
[ "${1:-}" = "--keep" ] || rm -f "$OUT/lcov.info"
