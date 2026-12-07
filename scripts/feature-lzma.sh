#!/usr/bin/env bash
# Checks that the `lzma` feature refuses to build, and that it refuses with the reason.
#
#   scripts/feature-lzma.sh
#
# The feature exists to fail: this crate has no LZMA2 codec, and a `lzma` feature that compiled
# into a binary accepting `--format=xz` would move the failure from the build to somebody's data.
# The reference's own xz support is liblzma (`fileio.c` + `HAVE_LZMA` in `programs/Makefile`), not
# code in its sources, so there is nothing here to port a flag over to.
#
# This is therefore a gate with the polarity reversed: green means the build failed *and* said why.
# Three things are checked, because each can rot separately:
#
#   1. `cargo check` with the feature exits nonzero.
#   2. The error is the module's `compile_error!`, not some unrelated syntax or dependency error.
#   3. The message names what is missing (LZMA2) and the way out (`xz`), so a user is not left
#      guessing whether a flag or a download would fix it.
#
# A build *without* the feature must still succeed and still refuse the formats at run time; the
# last check covers that the feature is the only thing that changed.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
. "$REPO/scripts/image.sh"
ensure_image
CARGO_VOLUME=${CARGO_VOLUME:-rrl-cargo-bullseye}
TARGET=${TARGET:-$HOME/.cache/rrl/target-zstd}

run() {
    docker run --rm -v "$REPO:/w" -v "$CARGO_VOLUME:/cargo" -v "$TARGET:/target" \
        -w /w -u 1000:1000 -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
        "$IMAGE" bash -c "cd /w && $1"
}

fail=0
say() { printf '%s\n' "$*"; }

# 1 and 2: the build must fail, and fail on our message.
log=$(mktemp)
if run 'cargo check -q -p ruzstd --features lzma' >"$log" 2>&1; then
    say "FAIL  cargo check --features lzma succeeded; it must be a compile error"
    fail=1
else
    if grep -q 'this crate has no LZMA2 encoder or decoder' "$log"; then
        say "ok    build refused with the reason"
    else
        say "FAIL  the build failed, but not on the lzma refusal:"
        tail -20 "$log" | sed 's/^/        /'
        fail=1
    fi
    # 3: the message must point at `xz`, not just say "no".
    if grep -q 'Use the `xz` program' "$log"; then
        say "ok    the message names the way out"
    else
        say "FAIL  the refusal does not mention the xz program"
        fail=1
    fi
fi
rm -f "$log"

# The feature is the only difference: without it the same command must pass.
if run 'cargo check -q -p ruzstd' >/dev/null 2>&1; then
    say "ok    builds without the feature"
else
    say "FAIL  cargo check -p ruzstd failed without the feature"
    fail=1
fi

if [ "$fail" -eq 0 ]; then
    say "lzma feature: 3 of 3 checked"
else
    say "lzma feature: FAILED"
fi
exit "$fail"
