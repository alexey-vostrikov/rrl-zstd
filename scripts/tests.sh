#!/bin/sh
# Run the test suite, print how many comparisons against the reference were made, and fail if the
# reference was required but none was compared.
#
# WHY A GATE. "13 sets, 0 failed" says nothing about parity when the reference is absent: four
# tests used to return early and the only trace was an `eprintln!` that `cargo test` hides unless
# `--nocapture`. The command was retyped from chat messages each time, so a run without the mount
# looked exactly like a run with it. This script is that command, with the tally checked.
#
# THE TWO MOUNTS. Tests look for `$HOME/.cache/rrl-zstd-ref/1.6.0/zstd` and
# `$HOME/.cache/rrl-zstd-ref/build-mt/zstd`; in the container `HOME=/tmp`, so the host directories
# are mounted there. By default this script mounts `~/.cache/rrl-zstd-ref/build-bullseye` - the
# single-threaded build documented in `docs/tests-from-upstream.md` - and
# `~/.cache/rrl-zstd-ref/build-mt`, the multithreaded build whose layout is the CLI's default.
# Set `RRL_REFERENCE_MOUNT` or `RRL_MT_REFERENCE_MOUNT` to another directory, or to `none`.
#
# PROFILE. The default is the dev profile, the one the gates have always run.
# `RRL_TEST_PROFILE=release` runs the same suite, the same references and the same tallies
# through `scripts/build.sh test-release`; it is several times faster and it still compiles the
# matcher's window-consistency check, because that check is gated on
# `cfg(any(debug_assertions, test))`. See `docs/release-tests.md` for the numbers. Anything else
# than `dev` and `release` is refused rather than silently falling back to dev.
#
# EXIT
#   non-zero if the suite fails, if it printed no tally or no layout breakdown, if any comparison
#   was skipped, if no MT-layout comparison was made, or if `RRL_REQUIRE_REFERENCE=1` and
#   `сверок с эталоном` is zero. There is no green no-reference path any more: the MT layout is a
#   required half of the gate, not an optional extra.
#
# CLIPPY. This script runs the tests only and does not lint. The clippy gate lives only in CI
# (`.github/workflows/ci.yml`): the feature-powerset step covers lib/bin targets, and a separate
# all-targets step with every feature covers tests, examples and benches.
set -u

cd "$(dirname "$0")/.." || exit 1

# Explicit `RRL_REFERENCE_MOUNT` wins, including `none`; otherwise auto-detect the no-MT build.
if [ "${RRL_REFERENCE_MOUNT+x}" = x ]; then
    mount=$RRL_REFERENCE_MOUNT
else
    mount="$HOME/.cache/rrl-zstd-ref/build-bullseye"
    [ -d "$mount" ] || mount=
fi
case "$mount" in
    ""|none) mount= ;;
    *)
        if [ ! -d "$mount" ]; then
            echo "tests: no reference directory at $mount" >&2
            exit 2
        fi
        mount=$(cd "$mount" && pwd) || exit 2
        # A fresh `build-bullseye` has the binary under `programs/` and no top-level symlink.
        if [ ! -e "$mount/zstd" ] && [ -e "$mount/programs/zstd" ]; then
            mount=$mount/programs
        fi
        if [ ! -e "$mount/zstd" ]; then
            echo "tests: reference directory $mount has no zstd" >&2
            exit 2
        fi
        ;;
esac

# The MT reference is the second oracle: the default frame is compared with it, and the
# single-threaded build is the wrong oracle for that layout. `scripts/build.sh` mounts it at the
# tests' default path. `none` removes the mount on purpose; the MT test then fails with the path it
# searched, which is the loud refusal this gate wants.
if [ "${RRL_MT_REFERENCE_MOUNT+x}" = x ]; then
    mt_mount=$RRL_MT_REFERENCE_MOUNT
else
    mt_mount="$HOME/.cache/rrl-zstd-ref/build-mt"
    [ -d "$mt_mount" ] || mt_mount=
fi
case "$mt_mount" in
    ""|none) mt_mount= ;;
    *)
        if [ ! -d "$mt_mount" ]; then
            echo "tests: no MT reference directory at $mt_mount" >&2
            exit 2
        fi
        mt_mount=$(cd "$mt_mount" && pwd) || exit 2
        if [ ! -e "$mt_mount/zstd" ] && [ -e "$mt_mount/programs/zstd" ]; then
            mt_mount=$mt_mount/programs
        fi
        if [ ! -e "$mt_mount/zstd" ]; then
            echo "tests: MT reference directory $mt_mount has no zstd" >&2
            exit 2
        fi
        ;;
esac

profile=${RRL_TEST_PROFILE:-dev}
case "$profile" in
    dev) mode=test ;;
    release) mode=test-release ;;
    *)
        echo "tests: unknown RRL_TEST_PROFILE '$profile' (dev, release)" >&2
        exit 2
        ;;
esac

log=$(mktemp)
trap 'rm -f "$log"' EXIT

echo "tests: profile $profile"

if [ -n "$mount" ]; then
    echo "tests: reference mounted from $mount"
else
    echo "tests: reference not mounted"
fi
if [ -n "$mt_mount" ]; then
    echo "tests: MT reference mounted from $mt_mount"
else
    echo "tests: MT reference not mounted; the MT-layout test must fail, not skip"
fi

RRL_REFERENCE_MOUNT=$mount RRL_MT_REFERENCE_MOUNT=$mt_mount sh scripts/build.sh "$mode" >"$log" 2>&1
status=$?
cat "$log"

# The suite's own count. The reference tally below says how many oracle comparisons were made; it
# says nothing about how many tests ran, so a filter typo or a target that was not built could
# still print a plausible tally. Sum the `test result:` lines and require the pool tests by name,
# the same way the tally requires the MT layout.
passed=$(sed -nE 's/^test result: (ok|FAILED)\. ([0-9]+) passed; ([0-9]+) failed.*/\2/p' "$log" | awk '{ total += $1 } END { print total + 0 }')
failed=$(sed -nE 's/^test result: (ok|FAILED)\. ([0-9]+) passed; ([0-9]+) failed.*/\3/p' "$log" | awk '{ total += $1 } END { print total + 0 }')
pool_tests=$(grep -cE '^test mt_pool::tests::.* \.\.\. ok$' "$log" || true)
echo "tests: $passed passed, $failed failed ($pool_tests in mt_pool::tests)"
if [ "$passed" -eq 0 ]; then
    echo "tests: the run passed no tests; that is a failure, not zero" >&2
    exit 1
fi
if [ "$pool_tests" -eq 0 ]; then
    echo "tests: no mt_pool::tests test ran; the pool property gate was not exercised" >&2
    exit 1
fi

# Each test binary that compares against an oracle prints one total line. Sum them: more than one
# binary contributes (the CLI suite and the MT-layout suite).
tally_lines=$(grep -E '^сверок с эталоном: [0-9]+, пропущено [0-9]+$' "$log")
if [ -z "$tally_lines" ]; then
    echo "tests: the run printed no reference tally; that is a failure, not zero" >&2
    exit 1
fi
compared=0
skipped=0
while IFS= read -r tally; do
    compared=$((compared + $(printf '%s\n' "$tally" | sed -E 's/^сверок с эталоном: ([0-9]+), пропущено ([0-9]+)$/\1/')))
    skipped=$((skipped + $(printf '%s\n' "$tally" | sed -E 's/^сверок с эталоном: ([0-9]+), пропущено ([0-9]+)$/\2/')))
done <<EOF
$tally_lines
EOF

# The breakdown is printed by the same binaries from counters, not recomputed from the total. A
# missing line means a whole layout was not exercised, so it is a failure even when the total line
# happens to exist.
layout_lines=$(grep -E '^сверок по раскладкам: [0-9]+ single \+ [0-9]+ mt$' "$log")
if [ -z "$layout_lines" ]; then
    echo "tests: the run printed no layout breakdown; the MT layout was not exercised" >&2
    exit 1
fi
single=0
mt=0
while IFS= read -r layout; do
    single=$((single + $(printf '%s\n' "$layout" | sed -E 's/^сверок по раскладкам: ([0-9]+) single \+ ([0-9]+) mt$/\1/')))
    mt=$((mt + $(printf '%s\n' "$layout" | sed -E 's/^сверок по раскладкам: ([0-9]+) single \+ ([0-9]+) mt$/\2/')))
done <<EOF
$layout_lines
EOF

echo "tests: сверок с эталоном: $compared, пропущено $skipped — $single single + $mt mt"

if [ "$status" -ne 0 ]; then
    exit "$status"
fi
if [ "$skipped" -ne 0 ]; then
    echo "tests: $skipped comparison(s) were skipped; this gate requires both references" >&2
    exit 1
fi
if [ "$mt" -eq 0 ]; then
    echo "tests: no MT-layout comparison was made; a green run must not skip the MT frame" >&2
    exit 1
fi
if [ "$compared" -ne $((single + mt)) ]; then
    echo "tests: $compared comparisons but only $((single + mt)) in the layout breakdown" >&2
    exit 1
fi
if [ "${RRL_REQUIRE_REFERENCE:-0}" = 1 ] && [ "$compared" -eq 0 ]; then
    echo "tests: RRL_REQUIRE_REFERENCE=1 but no reference comparison was made" >&2
    exit 1
fi
exit 0
