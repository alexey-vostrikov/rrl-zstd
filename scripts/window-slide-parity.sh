#!/bin/sh
# Fail if a level produces a different frame once its input outgrows its window.
#
# Why this exists: `determinism/basic.sh` generates nothing larger than one megabyte, and
# measured with `-vvvv` the windows are wlog=19 (512 KiB) at level 1, wlog=20 at level 2,
# wlog=21 at levels 3-8 and wlog=22 or more from level 9. So on a 1 MiB input only level 1
# ever exceeds its window, and levels 2 and up never slide at all. The suite reported zero
# differing lines for months while levels 3, 4, 5, 6, 7, 8, 9, 14 and 15 differed from the
# reference on inputs above their windows - see ZSTD-4.36.1 and docs/cli-parity.md.
#
# The inputs here are therefore sized to cross every window, and each level is checked at
# both sizes so a fix that only moves the threshold does not pass.
#
# usage: window-slide-parity.sh [-z /path/to/our/zstd] [-r /path/to/reference/zstd]
set -eu

OUR="${ZSTD_BIN:-$PWD/target-zstd/release/zstd}"
REF="${ZSTD_REF:-$HOME/.cache/rrl-zstd-ref/build-bullseye/programs/zstd}"
SIZES="${SIZES:-4194304 8388608}"
SEEDS="${SEEDS:-1 7 4242}"
LEVELS="${LEVELS:-1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19}"

while [ $# -gt 0 ]; do
    case "$1" in
        -z) OUR="${2:?}"; shift 2 ;;
        -r) REF="${2:?}"; shift 2 ;;
        -h|--help) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

[ -x "$OUR" ] || { echo "our binary is not executable: $OUR" >&2; exit 2; }
[ -x "$REF" ] || { echo "reference is not executable: $REF" >&2; exit 2; }

# The corpus generator comes from the reference tree, so the input is the one the upstream
# suite uses rather than something invented here.
DATAGEN="${DATAGEN:-$HOME/.cache/rrl-zstd-ref/1.6.0/tests/datagen}"
[ -x "$DATAGEN" ] || { echo "datagen not found: $DATAGEN" >&2; exit 2; }

WORK="${TMPDIR:-/tmp}/window-slide.$$"
mkdir -p "$WORK"
trap 'rm -rf "$WORK"' EXIT

checked=0
failed=0
differs=""

for size in $SIZES; do
    for seed in $SEEDS; do
        "$DATAGEN" -g"$size" -s"$seed" > "$WORK/input"
        for level in $LEVELS; do
            checked=$((checked + 1))
            "$REF" -q -"$level" "$WORK/input" -o "$WORK/ref.zst" -f
            "$OUR" -q -"$level" "$WORK/input" -o "$WORK/our.zst" -f
            if ! cmp -s "$WORK/ref.zst" "$WORK/our.zst"; then
                failed=$((failed + 1))
                refsize=$(wc -c < "$WORK/ref.zst")
                oursize=$(wc -c < "$WORK/our.zst")
                echo "DIFFERS: ${size}B seed $seed level $level: reference $refsize, ours $oursize"
                differs="$differs $level/$size/$seed"
            fi
        done
    done
done

if [ "$failed" -ne 0 ]; then
    echo "window-slide-parity: $failed of $checked frames differ:$differs" >&2
    exit 1
fi

echo "window-slide-parity: $checked frames byte-identical (sizes $SIZES, seeds $SEEDS)"
