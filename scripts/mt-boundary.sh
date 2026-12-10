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
# Optional: our own binary. With it set, each row also compares our MT default against the
# reference's `-T2` frame and our `--single-thread` against its `--single-thread` frame. Every row
# is then expected to read РАВЕН in the last column; the reference's own single-vs-MT verdict is
# kept in the column before it because that is the property this script was written to measure.
OUR=${RRL_OUR:-}

[ -x "$REF" ] || { echo "mt-boundary: no reference at $REF" >&2; exit 2; }
[ -x "$DATAGEN" ] || { echo "mt-boundary: no datagen at $DATAGEN" >&2; exit 2; }
if [ -n "$OUR" ] && [ ! -x "$OUR" ]; then
    echo "mt-boundary: our binary is not executable: $OUR" >&2
    exit 2
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [ -n "$OUR" ]; then
    printf '%-4s %-9s %10s %10s %8s %s %10s %10s %s\n' lvl size single mt2 delta ref our_mt our_st ours
else
    printf '%-4s %-9s %10s %10s %8s %s\n' lvl size single mt2 delta verdict
fi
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
        if [ -n "$OUR" ]; then
            "$OUR" -q -"$lvl" -T2 -c "$work/in.bin" > "$work/our-mt.zst"
            "$OUR" -q -"$lvl" --single-thread -c "$work/in.bin" > "$work/our-st.zst"
            c=$(wc -c < "$work/our-mt.zst")
            d=$(wc -c < "$work/our-st.zst")
            if cmp -s "$work/two.zst" "$work/our-mt.zst" \
               && cmp -s "$work/one.zst" "$work/our-st.zst"; then
                ours=РАВЕН
            else
                ours=РАЗН
            fi
            printf '%-4s %-9s %10s %10s %8s %s %10s %10s %s\n' \
                "$lvl" "$size" "$a" "$b" "$((b - a))" "$verdict" "$c" "$d" "$ours"
        else
            printf '%-4s %-9s %10s %10s %8s %s\n' "$lvl" "$size" "$a" "$b" "$((b - a))" "$verdict"
        fi
    done
done
