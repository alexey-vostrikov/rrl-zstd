#!/bin/sh
# Instruction counts for our encoder against the reference, with the process baseline subtracted.
#
# WHY A BASELINE. On a 172-byte input the profile is mostly the loader: `_dl_relocate_object`,
# `__vfscanf_internal` from argument parsing, `ptmalloc_init`. The two binaries do not pay the same
# amount of it - `framedump` 484 844 Ir against `oneshot-c` 207 992 - so comparing totals compares
# process start-up, not compression. Each binary is therefore also run on a one-byte file, and that
# number is subtracted from every row of that side.
#
# WHY INSTRUCTIONS AND NOT TIME. The same binary measured the same input at 79 to 112 ms across
# fifteen consecutive runs on this machine, and one cell of `bench-acl.sh` produced 3.85x, 4.34x and
# 5.00x in three runs of unchanged code. Instruction counts are identical on every run.
#
# The reference side is `ZSTD_compress2` over the whole file - the shape this port has - built from
# `libzstd.a` inside the same container, so both sides see the same libc and the same valgrind.
#
# USAGE
#   scripts/ir-parity.sh [level...]        (default: 1 13)
#
# Prints one row per input and level: our net Ir, the reference's, and the ratio.

set -eu

LEVELS=${*:-1 13}
IMAGE=${RRL_IMAGE:-rust:1.99.1-bullseye}
REF=${RRL_ZSTD_REF:-$HOME/.cache/rrl-zstd-ref}
IR_TARGET=${RRL_IR_TARGET:-$HOME/.cache/rrl/zst-ir}

cd "$(dirname "$0")/.."

docker run --rm \
    -v "$PWD:/w" \
    -v "$REF:/ref" \
    -v "$IR_TARGET:/ir" \
    -v rrl-cargo-bullseye:/cargo \
    -w /w -u "$(id -u):$(id -g)" \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/ir \
    -e "RRL_INPUTS=${RRL_INPUTS:-}" \
    "$IMAGE" sh -c '
set -eu
cd /w
RUSTFLAGS="-C target-cpu=x86-64" cargo build -q --release -p ruzstd --example framedump
gcc -O2 -I/ref/1.6.0/lib -o /tmp/oneshot-c scripts/reference/oneshot.c /ref/1.6.0/lib/libzstd.a

printf "x" > /tmp/one-byte.bin

# Ir of one run, digits only.
ir() {
    valgrind --tool=callgrind --callgrind-out-file=/tmp/ir.out "$@" >/dev/null 2>&1
    callgrind_annotate --threshold=100 /tmp/ir.out 2>/dev/null \
        | grep "PROGRAM TOTALS" | tr -d "," | awk "{print \$1}"
}

# The baseline is per level: the level decides how much of the encoder is even constructed.
printf "%-32s %3s %12s %12s %7s\n" file lvl our_net ref_net x
for lvl in '"$LEVELS"'; do
    our_base=$(ir /ir/release/examples/framedump /tmp/base.zst "$lvl" /tmp/one-byte.bin)
    ref_base=$(ir /tmp/oneshot-c "$lvl" /tmp/one-byte.bin /tmp/base-ref.zst)
    # `RRL_INPUTS` lets a caller measure a different set - the corpus is twelve files of at most
    # 65 520 bytes, so everything in it fits in ONE block and the multi-block paths (window slide,
    # segment reset, catch-up, a job of a MT layout) never run. Numbers from the corpus alone cannot
    # say anything about them. Default keeps the historical set.
    for f in ${RRL_INPUTS:-corpus/*.bin corpus/*.inf corpus/*.md corpus/*.xml}; do
        [ -f "$f" ] || continue
        our=$(ir /ir/release/examples/framedump /tmp/ours.zst "$lvl" "$f")
        ref=$(ir /tmp/oneshot-c "$lvl" "$f" /tmp/ref.zst)
        our_net=$((our - our_base))
        ref_net=$((ref - ref_base))
        printf "%-32s %3s %12d %12d %6.2fx\n" \
            "$(basename "$f")" "$lvl" "$our_net" "$ref_net" \
            "$(awk "BEGIN {printf \"%.2f\", $our_net / $ref_net}")"
    done
done
'
