#!/bin/sh
# Where does a multithreaded build stop agreeing with a single-threaded one?
#
# The port refused `-T` for a reason worth re-testing before undoing: a reference built with
# ZSTD_MULTITHREAD produces a *different frame* from the same reference built without it, so
# "support -T" is not a flag change but a different frame layout. This measures exactly where the
# layouts start to differ, by level and by input size, so a task can be sized from numbers instead
# of from the claim "MT is a different frame".
#
# Usage: scripts/mt-boundary.sh [level...]
#
# Prints one row per level and size: the single-threaded and the -T2 frame sizes from the same
# reference binary, and whether they are identical.
set -eu

LEVELS=${*:-1 3 5 9 19}
REF=${RRL_MT_REF:-$HOME/.cache/rrl-zstd-ref/build-mt/zstd}
DATAGEN=${RRL_DATAGEN:-$HOME/.cache/rrl-zstd-ref/1.6.0/tests/datagen}

[ -x "$REF" ] || { echo "mt-boundary: no reference at $REF" >&2; exit 2; }
[ -x "$DATAGEN" ] || { echo "mt-boundary: no datagen at $DATAGEN" >&2; exit 2; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

printf '%-4s %-9s %10s %10s %8s %s\n' lvl size single mt2 delta verdict
for lvl in $LEVELS; do
    for size in 1M 2M 3M 4M 8M 9M 16M; do
        # No `2>/dev/null` on the generator: a datagen that cannot start (the host build needs a
        # newer glibc than this image) is the whole measurement, and swallowing its complaint with
        # `set -e` turned this script's first version into a header and nothing else.
        if ! "$DATAGEN" -g"$size" > "$work/in.bin"; then
            echo "mt-boundary: datagen failed for -g$size" >&2
            exit 3
        fi
        if [ ! -s "$work/in.bin" ]; then
            echo "mt-boundary: datagen produced no bytes for -g$size" >&2
            exit 3
        fi
        "$REF" -q -"$lvl" --single-thread -c "$work/in.bin" > "$work/one.zst"
        "$REF" -q -"$lvl" -T2 -c "$work/in.bin" > "$work/two.zst"
        a=$(wc -c < "$work/one.zst")
        b=$(wc -c < "$work/two.zst")
        if cmp -s "$work/one.zst" "$work/two.zst"; then verdict=РАВЕН; else verdict=РАЗН; fi
        printf '%-4s %-9s %10s %10s %8s %s\n' "$lvl" "$size" "$a" "$b" "$((b - a))" "$verdict"
    done
done
