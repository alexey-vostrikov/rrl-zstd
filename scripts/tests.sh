#!/bin/sh
# Run the test suite, print how many comparisons against the reference were made, and fail if the
# reference was required but none was compared.
#
# WHY A GATE. "13 sets, 0 failed" says nothing about parity when the reference is absent: four
# tests used to return early and the only trace was an `eprintln!` that `cargo test` hides unless
# `--nocapture`. The command was retyped from chat messages each time, so a run without the mount
# looked exactly like a run with it. This script is that command, with the tally checked.
#
# THE MOUNT. Tests look for `$HOME/.cache/rrl-zstd-ref/1.6.0/zstd`; in the container `HOME=/tmp`,
# so the host directory is mounted there. By default this script mounts
# `~/.cache/rrl-zstd-ref/build-bullseye` if it exists - the single-threaded build documented in
# `docs/tests-from-upstream.md`. Set `RRL_REFERENCE_MOUNT` to another directory, or to `none` to
# prove the no-reference path.
#
# EXIT
#   non-zero if the suite fails, if it printed no tally at all, or if `RRL_REQUIRE_REFERENCE=1`
#   and `сверок с эталоном` is zero. An ordinary skip is green; a required-and-missing oracle is
#   not.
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

log=$(mktemp)
trap 'rm -f "$log"' EXIT

if [ -n "$mount" ]; then
    echo "tests: reference mounted from $mount"
else
    echo "tests: reference not mounted"
fi

RRL_REFERENCE_MOUNT=$mount sh scripts/build.sh test >"$log" 2>&1
status=$?
cat "$log"

tally=$(grep -E '^сверок с эталоном: [0-9]+, пропущено [0-9]+$' "$log" | tail -n 1)
if [ -z "$tally" ]; then
    echo "tests: the run printed no reference tally; that is a failure, not zero" >&2
    exit 1
fi

compared=$(printf '%s\n' "$tally" | sed -E 's/^сверок с эталоном: ([0-9]+), пропущено ([0-9]+)$/\1/')
skipped=$(printf '%s\n' "$tally" | sed -E 's/^сверок с эталоном: ([0-9]+), пропущено ([0-9]+)$/\2/')
echo "tests: $tally (сверок=$compared, пропущено=$skipped)"

if [ "$status" -ne 0 ]; then
    exit "$status"
fi
if [ "${RRL_REQUIRE_REFERENCE:-0}" = 1 ] && [ "$compared" -eq 0 ]; then
    echo "tests: RRL_REQUIRE_REFERENCE=1 but no reference comparison was made" >&2
    exit 1
fi
exit 0
