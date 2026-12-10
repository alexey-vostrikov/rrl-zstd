#!/bin/sh
# Byte parity of the `mml` x `strategy` grid against the reference, at the default level and at
# -19, in both the default and the `--single-thread` layouts.
#
# Why this exists: ZSTD-4.58 found that `--zstd=mml=7,strategy=7` at the default level produced
# a 312 733-byte frame against the reference's 314 783 - smaller, and different. `minMatch` is
# clamped per match finder, and the clamp was taken from the level's row (`dfast`, 4..=7) before
# the `strategy` override moved the row onto `btopt` (3..=6), so this port hashed a seven-byte
# tree key where `zstd_opt.c` clamps at use to six. Either knob alone was equal; only the pair
# crossed the two code paths.
#
# The grid is 5 x 7 x 2 = 70 cells per layout. Every cell is judged by `cmp`, never by length:
# equal lengths with different bytes have already happened three times in this project.
#
# USAGE
#   scripts/param-grid.sh              - the default layout only
#   scripts/param-grid.sh -v           - also the `--single-thread` layout
#
# Which binary: `RRL_TARGET` names the cargo target directory (default `~/.cache/rrl/target-cli`),
# and the container runs `release/zstd` from it. A path is not passed through as-is on purpose:
# the container sees only the directories that are mounted, so a host path would silently fall
# back to the default and measure the same binary twice. To prove the gate can fail, point
# RRL_TARGET at a directory holding an older build:
#   RRL_TARGET=~/.cache/rrl/target-prev scripts/param-grid.sh
#
# `RRL_MMLS` and `RRL_STRATS` narrow or empty the axes; an empty axis is a failed run, not a pass.
#   RRL_MMLS="" scripts/param-grid.sh     prints `0 из 0` and exits 1
#
# Prints one line per cell and a total per layout. Exits non-zero if any cell differs, and also
# if the grid ran zero cells - an empty run must not look green.
set -eu

MODE=${1:-}
REFROOT=${RRL_ZSTD_REF:-$HOME/.cache/rrl-zstd-ref}
TARGET=${RRL_TARGET:-$HOME/.cache/rrl/target-cli}
OUR=$TARGET/release/zstd
REF=$REFROOT/build-mt/zstd
DATAGEN=$REFROOT/build-mt/tests/datagen
IMAGE=${RRL_IMAGE:-rust:1.99.1-bullseye}

[ -x "$OUR" ] || { echo "param-grid: no binary at $OUR (sh scripts/build.sh cli)" >&2; exit 2; }
[ -x "$REF" ] || { echo "param-grid: no reference at $REF" >&2; exit 2; }
[ -x "$DATAGEN" ] || { echo "param-grid: no datagen at $DATAGEN" >&2; exit 2; }

case "$MODE" in
    "") LAYOUTS="default" ;;
    -v|--single-thread) LAYOUTS="default single" ;;
    *) echo "param-grid: unknown mode '$MODE' (-v for both layouts)" >&2; exit 2 ;;
esac

exec docker run --rm \
    -v "$REFROOT:/ref:ro" \
    -v "$TARGET:/t:ro" \
    -u "$(id -u):$(id -g)" \
    -e RRL_LAYOUTS="$LAYOUTS" \
    -e RRL_MMLS="${RRL_MMLS-3 4 5 6 7}" \
    -e RRL_STRATS="${RRL_STRATS-3 4 5 6 7 8 9}" \
    "$IMAGE" sh -c '
set -eu
REF=/ref/build-mt/zstd
OUR=/t/release/zstd
DATAGEN=/ref/build-mt/tests/datagen
work=$(mktemp -d)
trap "rm -rf \"$work\"" EXIT

"$DATAGEN" -g1M -s3 > "$work/in.bin"
[ -s "$work/in.bin" ] || { echo "param-grid: datagen produced an empty input" >&2; exit 2; }

failed_total=0
for layout in $RRL_LAYOUTS; do
    case "$layout" in
        default) flags="" ;;
        single)  flags="--single-thread" ;;
    esac
    checked=0; same=0; bad=0
    printf "%-8s %-8s %-4s %-4s %10s %10s  %s\n" layout level mml strat our ref verdict
    for level in default 19; do
        case "$level" in
            default) level_flag="" ;;
            19)      level_flag="-19" ;;
        esac
        for mml in $RRL_MMLS; do
            for strat in $RRL_STRATS; do
                $OUR -q $flags $level_flag --zstd=mml=$mml,strategy=$strat -c "$work/in.bin" > "$work/our.zst"
                $REF -q $flags $level_flag --zstd=mml=$mml,strategy=$strat -c "$work/in.bin" > "$work/ref.zst"
                if [ ! -s "$work/our.zst" ] || [ ! -s "$work/ref.zst" ]; then
                    echo "param-grid: empty output for $layout/$level/mml=$mml/strat=$strat" >&2
                    exit 2
                fi
                a=$(wc -c < "$work/our.zst")
                b=$(wc -c < "$work/ref.zst")
                if cmp -s "$work/our.zst" "$work/ref.zst"; then
                    verdict=РАВЕН; same=$((same + 1))
                else
                    verdict=РАЗН; bad=$((bad + 1))
                fi
                checked=$((checked + 1))
                printf "%-8s %-8s %-4s %-4s %10s %10s  %s\n" "$layout" "$level" "$mml" "$strat" "$a" "$b" "$verdict"
            done
        done
    done
    echo "param-grid [$layout]: $same of $checked byte-identical ($bad differ)"
    if [ "$checked" -eq 0 ]; then
        echo "param-grid: 0 из 0 - the grid ran no cells" >&2
        exit 1
    fi
    [ "$bad" -eq 0 ] || failed_total=$((failed_total + 1))
done

[ "$failed_total" -eq 0 ] || exit 1
'
