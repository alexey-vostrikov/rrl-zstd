#!/bin/sh
# Where the instructions of one cell go: totals, then the functions of our own binary.
#
# WHY THIS EXISTS. Every optimisation in this port has started by asking which function owns the
# run, and the answer has twice been wrong for the same reason: the input was passed as a bare
# name and picked up the file next to the shell rather than the corpus file. `corpus/README.md` and
# `README.md` are different documents; profiling the second one produced a top ten made of the
# dynamic loader - `_dl_addr`, `do_lookup_x`, `_dl_relocate_object`, `__vfscanf_internal` - which
# reads like a slow encoder and is actually process start-up. The path is therefore taken as
# written, echoed back, and checked against the corpus directory.
#
# WHAT IT DOES NOT DO. It does not subtract a baseline. A profile is a map of shares inside one
# run; the baseline only matters when the question is how much work the compression itself is, and
# that is `scripts/ir-parity.sh`. On a small input the loader share below is the baseline and the
# rows of interest are the ones under it.
#
# USAGE
#   scripts/profile.sh LEVEL FILE [THRESHOLD]
#   scripts/profile.sh 5 corpus/README.md
#   scripts/profile.sh 9 corpus/acl-single-domain-1818.bin 92
#
# The threshold is a percentage of the run to annotate, as `callgrind_annotate` takes it.

set -eu

LEVEL=${1:?usage: scripts/profile.sh LEVEL FILE [THRESHOLD]}
FILE=${2:?usage: scripts/profile.sh LEVEL FILE [THRESHOLD]}
THRESHOLD=${3:-95}

IMAGE=${RRL_IMAGE:-rust:1.99.1-bullseye}
REF=${RRL_ZSTD_REF:-$HOME/.cache/rrl-zstd-ref}
IR_TARGET=${RRL_IR_TARGET:-$HOME/.cache/rrl/zst-ir}

cd "$(dirname "$0")/.."

[ -f "$FILE" ] || { echo "profile: no such file: $FILE" >&2; exit 2; }

# The trap this script was written for: a bare name that resolves outside the corpus.
case "$FILE" in
    corpus/*) ;;
    *) echo "profile: warning: $FILE is not under corpus/ - is this the input you meant?" >&2 ;;
esac

echo "profile: level $LEVEL, input $FILE ($(wc -c < "$FILE") bytes)"

docker run --rm \
    -v "$PWD:/w" \
    -v "$REF:/ref" \
    -v "$IR_TARGET:/ir" \
    -v rrl-cargo-bullseye:/cargo \
    -w /w -u "$(id -u):$(id -g)" \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/ir \
    -e RRL_LEVEL="$LEVEL" -e RRL_INPUT="$FILE" -e RRL_THRESHOLD="$THRESHOLD" \
    "$IMAGE" sh -c '
set -eu
cd /w
RUSTFLAGS="-C target-cpu=x86-64" cargo build -q --release -p ruzstd --example framedump

# framedump takes a DIRECTORY first and writes <level>-<basename>.zst into it. Handing it a file
# path panics, and the profile of a panic is ~497 000 Ir - a number that looks like a fast run.
rm -rf /tmp/frames && mkdir -p /tmp/frames

valgrind --tool=callgrind --callgrind-out-file=/tmp/callgrind.out \
    /ir/release/examples/framedump /tmp/frames "$RRL_LEVEL" "$RRL_INPUT" >/dev/null 2>&1

if [ ! -s "/tmp/frames/L$RRL_LEVEL-$(basename "$RRL_INPUT").zst" ]; then
    echo "profile: framedump wrote no frame - it panicked, the numbers below are start-up" >&2
    exit 3
fi

callgrind_annotate --threshold=100 /tmp/callgrind.out 2>/dev/null \
    | grep "PROGRAM TOTALS"

# Only our binary: the reference is not in this process, and libc rows are the loader and memset.
# The symbols are legacy Rust mangling, which `c++filt` in this image does not read.
callgrind_annotate --threshold="$RRL_THRESHOLD" /tmp/callgrind.out 2>/dev/null \
    | grep framedump \
    | awk -f /w/scripts/demangle-rust.awk \
    | head -15
'
