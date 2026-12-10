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
# The 1, 4, 8, 16, 60 and 64 KiB entries are the axis of ZSTD-10.1. Their source is `head -c` of the
# patch, so it is exactly contained, and the reference's table loading (`maxDictSize`) and row
# finder (`windowLog > 14`) both change behaviour across that range: a gate with a 256 KiB minimum
# cannot see either. The two larger entries keep the old small-dictionary/large-source and
# large-dictionary/small-source corners in the same 64-cell matrix (2 patches x 8 inputs x 4
# levels).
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
    -e RRL_DICTS="${RRL_DICTS-1M 8M}" \
    -e RRL_INPUTS="${RRL_INPUTS-1K 4K 8K 16K 60K 64K 256K 2M}" \
    -e RRL_LEVELS="${RRL_LEVELS-1 5 9 19}" \
    "$IMAGE" sh -c '
set -eu
REF=/ref/build-mt/zstd
OUR=/t/release/zstd
DATAGEN=/ref/build-mt/tests/datagen
work=$(mktemp -d)
trap "rm -rf \"$work\"" EXIT

same=0; total=0; bad=0
printf "%-6s %-7s %-4s %10s %10s  %s\n" dict input lvl our ref verdict
for dict in $RRL_DICTS; do
    "$DATAGEN" -g"$dict" -s1 > "$work/dict.bin"
    [ -s "$work/dict.bin" ] || { echo "patch-from-matrix: datagen produced an empty dictionary for $dict" >&2; exit 2; }
    for input in $RRL_INPUTS; do
        case "$input" in
            1K|4K|8K|16K|60K|64K)
                # The source is from the first bytes of the patch, exactly contained, as in ZSTD-10.1.
                head -c "$input" "$work/dict.bin" > "$work/in.bin"
                ;;
            *)
                # A source that overlaps the dictionary in size, as the older cells did.
                "$DATAGEN" -g"$input" -s9 > "$work/in.bin"
                ;;
        esac
        [ -s "$work/in.bin" ] || { echo "patch-from-matrix: empty source for $dict/$input" >&2; exit 2; }
        for lvl in $RRL_LEVELS; do
            "$OUR" -q -"$lvl" $RRL_FLAGS --patch-from="$work/dict.bin" -c "$work/in.bin" > "$work/our.zst"
            "$REF" -q -"$lvl" $RRL_FLAGS --patch-from="$work/dict.bin" -c "$work/in.bin" > "$work/ref.zst"
            [ -s "$work/our.zst" ] || { echo "patch-from-matrix: our encoder produced an empty frame for $dict/$input/$lvl" >&2; exit 2; }
            [ -s "$work/ref.zst" ] || { echo "patch-from-matrix: reference produced an empty frame for $dict/$input/$lvl" >&2; exit 2; }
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
if [ "$total" -eq 0 ]; then
    echo "patch-from-matrix: 0 из 0 - the matrix ran no cells" >&2
    exit 1
fi
[ "$bad" -eq 0 ] || exit 1
'
