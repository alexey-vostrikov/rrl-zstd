#!/bin/sh
# `--patch-from` across the size axis, in both directions.
#
# The axis that found the defect ZSTD-4.55 fixed: every cell of the previous matrix had a dictionary
# of the same order as the input, and all 20 were equal while a dictionary twice the input gave a
# frame 1 779 times the reference's. A matrix that only covers comparable sizes cannot see a
# dictionary that is larger than the window the source needs.
#
# Sizes are chosen so the dictionary is sometimes smaller, sometimes equal, sometimes several times
# larger than the input. The comparison is `cmp`, never a size: equal lengths with different bytes
# happened in the MT layout table and would pass a length check.
#
# USAGE
#   scripts/patch-from-matrix.sh [-v]      -v also runs --single-thread
#
# Which binary: `RRL_TARGET` names the cargo target directory (default `~/.cache/rrl/target-cli`),
# and the container runs `release/zstd` from it. A path is not passed through as-is on purpose: the
# container sees only the directories that are mounted, so `RRL_OUR=/some/path` from the host would
# silently fall back to the default - which is how a "before" run once measured the "after" binary
# twice. To compare against another build, point RRL_TARGET at its directory:
#   RRL_TARGET=~/.cache/rrl/target-prev scripts/patch-from-matrix.sh
#
# Prints one row per cell: both sizes and the verdict, then a total. Exits non-zero if any cell
# differs, so it can be a gate rather than a report.
set -eu

MODE=${1:-}
REF=${RRL_MT_REF:-$HOME/.cache/rrl-zstd-ref/build-mt/zstd}
TARGET=${RRL_TARGET:-$HOME/.cache/rrl/target-cli}
OUR=$TARGET/release/zstd
DATAGEN=${RRL_DATAGEN:-$HOME/.cache/rrl-zstd-ref/build-mt/tests/datagen}
IMAGE=${RRL_IMAGE:-rust:1.99.1-bullseye}
REFROOT=${RRL_ZSTD_REF:-$HOME/.cache/rrl-zstd-ref}

[ -x "$REF" ] || { echo "patch-from-matrix: no reference at $REF" >&2; exit 2; }
[ -x "$OUR" ] || { echo "patch-from-matrix: no binary at $OUR (sh scripts/build.sh cli)" >&2; exit 2; }
[ -x "$DATAGEN" ] || { echo "patch-from-matrix: no datagen at $DATAGEN" >&2; exit 2; }

# The flags are passed through so the caller can ask for the other layout.
case "$MODE" in
    ""|default) FLAGS="" ;;
    -v|--single-thread) FLAGS="--single-thread" ;;
    *) echo "patch-from-matrix: unknown mode '$MODE'" >&2; exit 2 ;;
esac

exec docker run --rm \
    -v "$REFROOT:/ref:ro" \
    -v "$TARGET:/t:ro" \
    -u "$(id -u):$(id -g)" \
    -e RRL_FLAGS="$FLAGS" \
    "$IMAGE" sh -c '
set -eu
REF=/ref/build-mt/zstd
OUR=/t/release/zstd
DATAGEN=/ref/build-mt/tests/datagen
work=$(mktemp -d)
trap "rm -rf \"$work\"" EXIT

same=0; total=0; bad=0
printf "%-6s %-7s %-4s %10s %10s  %s\n" dict input lvl our ref verdict
for dict in 1M 2M 4M 8M; do
    "$DATAGEN" -g"$dict" > "$work/dict.bin"
    for input in 256K 512K 1M 2M; do
        # A source that overlaps the dictionary, as a patch does.
        "$DATAGEN" -g"$input" -s9 > "$work/in.bin"
        for lvl in 1 5 9 19; do
            "$OUR" -q -"$lvl" $RRL_FLAGS --patch-from="$work/dict.bin" -c "$work/in.bin" > "$work/our.zst"
            "$REF" -q -"$lvl" $RRL_FLAGS --patch-from="$work/dict.bin" -c "$work/in.bin" > "$work/ref.zst"
            a=$(wc -c < "$work/our.zst")
            b=$(wc -c < "$work/ref.zst")
            if cmp -s "$work/our.zst" "$work/ref.zst"; then verdict=РАВЕН; same=$((same+1))
            else verdict=РАЗН; bad=$((bad+1)); fi
            total=$((total+1))
            printf "%-6s %-7s %-4s %10s %10s  %s\n" "$dict" "$input" "$lvl" "$a" "$b" "$verdict"
        done
    done
done
echo "patch-from-matrix: $same of $total byte-identical ($bad differ)"
[ "$bad" -eq 0 ] || exit 1
'
