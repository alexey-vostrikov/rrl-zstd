#!/bin/sh
# The scaled `tests/largeDictionary.c` port, in both frame layouts, against the reference.
#
# WHY A SCRIPT ON TOP OF THE TEST. The Rust test owns the input generator and the mid-stream
# comparison, but a gate also has to say which binary was measured and which reference it was
# measured against. `RRL_ZSTD_OUR` does that: point it at a build from before a fix and the same
# gate must go red. The test runs inside the toolchain image because it compiles the library; the
# binary it drives is the one mounted here, not the one cargo just built.
#
# USAGE
#   scripts/large-dictionary.sh                 scaled 64 MiB, both layouts
#   scripts/large-dictionary.sh --full          the ignored 1 GiB x 11 run, in release
#   RRL_LAYOUTS="" scripts/large-dictionary.sh  prints `0 из 0` and fails
#   RRL_OUR=~/.cache/rrl/target-old/release/zstd scripts/large-dictionary.sh
#
# The full run is deliberately not part of `scripts/tests.sh`: it needs a 1 GiB source, a
# ~1 GiB output slice and a multi-GiB decoder window, and it takes minutes.
set -eu

MODE=${1:-}
REFROOT=${RRL_ZSTD_REF_ROOT:-$HOME/.cache/rrl-zstd-ref}
TARGET=${RRL_TARGET:-$HOME/.cache/rrl/target-cli}
IMAGE=${RRL_IMAGE:-rust:1.99.1-bullseye}
OUR_OVERRIDE=${RRL_OUR:-}

# Prefer the multithreaded reference build, whose default layout is the one the CLI emits by
# default; the single-threaded build is byte-identical on this 64 MiB source (measured), so it is
# an acceptable fallback.
if [ -x "$REFROOT/build-mt/zstd" ]; then
    REF=$REFROOT/build-mt/zstd
elif [ -x "$REFROOT/build-bullseye/programs/zstd" ]; then
    REF=$REFROOT/build-bullseye/programs/zstd
elif [ -x "$REFROOT/build-bullseye/zstd" ]; then
    REF=$REFROOT/build-bullseye/zstd
else
    echo "large-dictionary: no reference under $REFROOT (build-mt or build-bullseye)" >&2
    exit 2
fi
[ -s "$REF" ] || { echo "large-dictionary: reference $REF is empty" >&2; exit 2; }
[ -d "$TARGET" ] || { echo "large-dictionary: no cargo target at $TARGET (sh scripts/build.sh cli)" >&2; exit 2; }

case "$MODE" in
    ""|--scaled) PROFILE=; CARGO_ARGS="" ;;
    --full)      PROFILE=--release; CARGO_ARGS="--ignored" ;;
    *) echo "large-dictionary: unknown mode '$MODE' (--full for the 11 GiB run)" >&2; exit 2 ;;
esac

# Where the container finds the reference and the binary under test. `RRL_OUR` is a host path to
# a binary; its directory is what gets mounted, so a path outside the workspace cannot silently
# fall back to the freshly built one.
OUR_IN_CONTAINER=/target/release/zstd
set -- docker run --rm \
    -v "$PWD:/w" \
    -v rrl-cargo-bullseye:/cargo \
    -v "$TARGET:/target" \
    -v "$REFROOT:/ref:ro"
if [ -n "$OUR_OVERRIDE" ]; then
    [ -x "$OUR_OVERRIDE" ] || { echo "large-dictionary: no binary at $OUR_OVERRIDE" >&2; exit 2; }
    MOUNT_OUR=$(cd "$(dirname "$OUR_OVERRIDE")" && pwd)
    OUR_NAME=$(basename "$OUR_OVERRIDE")
    set -- "$@" -v "$MOUNT_OUR:/our:ro"
    OUR_IN_CONTAINER=/our/$OUR_NAME
fi
set -- "$@" \
    -w /w -u "$(id -u):$(id -g)" \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
    -e "RRL_ZSTD_REF=/ref/${REF#"$REFROOT/"}" \
    -e "RRL_ZSTD_OUR=$OUR_IN_CONTAINER"
if [ "${RRL_LAYOUTS+x}" = x ]; then
    set -- "$@" -e "RRL_LAYOUTS=$RRL_LAYOUTS"
fi
# `--ignored` with a release build: the full run's point is the data volume, not a debug loop.
set -- "$@" "$IMAGE" sh -c \
    "cargo test $PROFILE --features cli,lzma,lz4,zlib --test large_dictionary -- $CARGO_ARGS --nocapture --test-threads=1"
exec "$@"
