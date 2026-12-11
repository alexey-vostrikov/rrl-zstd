#!/bin/sh
# Byte-for-byte parity with the reference for `-D` on the bigdict fixture, in both
# dictionary shapes.
#
# WHY THIS EXISTS. `ZSTD-5.13` brought six of nine formatted-dictionary cells to byte
# equality, but no gate locked it: turning the attached-CDict branch off left every
# test green, because the unit test only asserts "formatted differs from raw" and
# "streaming equals one-shot" - neither is parity. Measured, not assumed: with
# `let attach = false && ...` the whole `dict` test group still passed (27 passed).
#
# WHAT IT MEASURES. Nine cells per dictionary shape: three fixture sources x levels
# 1, 3 and 19, each compressed by both binaries and compared with `cmp`. Level 19 is
# expected to differ today (the `btultra_dictMatchState` parse is an incomplete port),
# so the gate separates "must match" from "known remainder" instead of hiding both in
# one number.
#
# USAGE
#   scripts/dict-parity.sh                reference vs the built CLI, both shapes
#   RRL_DICT_OUR=/path/to/zstd scripts/dict-parity.sh
#   RRL_DICT_REF=/path/to/zstd scripts/dict-parity.sh
#
# It exits non-zero when a "must match" cell differs or when nothing was measured:
# an empty run printing `0 of 0` is a failure, not a pass.
set -eu

REPO=$(cd "$(dirname "$0")/.." && pwd)
FIXTURES="$REPO/ruzstd/test_fixtures/bigdict"
OUR=${RRL_DICT_OUR:-${RRL_ZSTD_OUR:-$HOME/.cache/rrl/target-cli/release/zstd}}
REF=${RRL_DICT_REF:-${RRL_ZSTD_REF:-$HOME/.cache/rrl-zstd-ref/build-bullseye/zstd}}

# Both shapes of the same dictionary: the formatted file, and its content without the
# four-byte magic, which is what `ZSTD_dct_rawContent` sees.
FORMATTED="$FIXTURES/dictionary"

for binary in "$OUR" "$REF"; do
    if [ ! -x "$binary" ]; then
        echo "dict-parity: $binary is not executable" >&2
        exit 2
    fi
done
for fixture in "$FORMATTED" \
    "$FIXTURES/ModemManager.service" \
    "$FIXTURES/NetworkManager.service" \
    "$FIXTURES/systemd-journald.service"; do
    if [ ! -s "$fixture" ]; then
        echo "dict-parity: fixture $fixture is missing or empty" >&2
        exit 2
    fi
done

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cd "$WORK" || exit 2

cp "$FORMATTED" formatted.dict
# `tail -c +5` drops the magic and nothing else, which is exactly the raw-content view.
tail -c +5 "$FORMATTED" > raw.dict

# A remainder at level 19 is expected and named: the optimal parser for a dictionary
# frame is `btultra_dictMatchState`, and that port is incomplete (ZSTD-5.14). Anything
# that must match is listed here; a new divergence at L1/L3 fails the gate.
MUST="1 3"
KNOWN="19"

checked=0
failed=0
known=0
known_diff=0

for shape in formatted raw; do
    for source in ModemManager.service NetworkManager.service systemd-journald.service; do
        cp "$FIXTURES/$source" source.bin
        for level in $MUST $KNOWN; do
            "$REF" -q -"$level" -D "$shape.dict" -c source.bin > ref.zst
            "$OUR" -q -"$level" -D "$shape.dict" -c source.bin > our.zst
            if [ ! -s ref.zst ] || [ ! -s our.zst ]; then
                echo "dict-parity: $shape $source L$level produced an empty frame" >&2
                exit 2
            fi
            ref_size=$(wc -c <ref.zst)
            our_size=$(wc -c <our.zst)
            case " $MUST " in
                *" $level "*)
                    checked=$((checked + 1))
                    if cmp -s ref.zst our.zst; then
                        printf '  %-9s %-24s L%-2s %6s = %-6s ok\n' \
                            "$shape" "$source" "$level" "$ref_size" "$our_size"
                    else
                        failed=$((failed + 1))
                        printf '  %-9s %-24s L%-2s %6s / %-6s DIFF\n' \
                            "$shape" "$source" "$level" "$ref_size" "$our_size"
                    fi
                    ;;
                *)
                    known=$((known + 1))
                    cmp -s ref.zst our.zst && known_diff=$((known_diff + 1)) || true
                    printf '  %-9s %-24s L%-2s %6s %s %-6s known remainder\n' \
                        "$shape" "$source" "$level" "$ref_size" \
                        "$(cmp -s ref.zst our.zst && printf '=' || printf '/')" "$our_size"
                    ;;
            esac
        done
    done
done

echo
if [ "$checked" -eq 0 ]; then
    echo "dict-parity: 0 of 0 checked - nothing was measured" >&2
    exit 1
fi
echo "dict-parity: $((checked - failed)) of $checked byte-identical (levels $MUST)"
echo "dict-parity: $known known-remainder cells at level $KNOWN, $known_diff of them now equal"

if [ "$failed" -ne 0 ]; then
    echo "dict-parity: FAILED - $failed cell(s) that must match do not" >&2
    exit 1
fi
if [ "$known_diff" -ne "$known" ]; then
    echo "dict-parity: NOTE - $((known - known_diff)) L$KNOWN cell(s) still differ (ZSTD-5.14)"
fi
