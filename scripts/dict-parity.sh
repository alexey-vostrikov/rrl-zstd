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
# the `btultra_dictMatchState` parse, which also has to be byte-identical: it needs
# both the first-block `ip += (ip == prefixStart)` skip and the formatted
# dictionary's entropy-seeded price model, and this gate is what proves both.
#
# USAGE
#   scripts/dict-parity.sh                reference vs the built CLI, both shapes
#   RRL_DICT_OUR=/path/to/zstd scripts/dict-parity.sh
#   RRL_DICT_REF=/path/to/zstd scripts/dict-parity.sh
#
# It exits non-zero when a cell differs or when nothing was measured: an empty run
# printing `0 of 0` is a failure, not a pass.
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

LEVELS="1 3 19"
checked=0
failed=0

for shape in formatted raw; do
    for source in ModemManager.service NetworkManager.service systemd-journald.service; do
        cp "$FIXTURES/$source" source.bin
        for level in $LEVELS; do
            "$REF" -q -"$level" -D "$shape.dict" -c source.bin > ref.zst
            "$OUR" -q -"$level" -D "$shape.dict" -c source.bin > our.zst
            if [ ! -s ref.zst ] || [ ! -s our.zst ]; then
                echo "dict-parity: $shape $source L$level produced an empty frame" >&2
                exit 2
            fi
            ref_size=$(wc -c <ref.zst)
            our_size=$(wc -c <our.zst)
            checked=$((checked + 1))
            if cmp -s ref.zst our.zst; then
                printf '  %-9s %-24s L%-2s %6s = %-6s ok\n' \
                    "$shape" "$source" "$level" "$ref_size" "$our_size"
            else
                failed=$((failed + 1))
                printf '  %-9s %-24s L%-2s %6s / %-6s DIFF\n' \
                    "$shape" "$source" "$level" "$ref_size" "$our_size"
            fi
        done
    done
done

echo
if [ "$checked" -eq 0 ]; then
    echo "dict-parity: 0 of 0 checked - nothing was measured" >&2
    exit 1
fi
echo "dict-parity: $((checked - failed)) of $checked byte-identical (levels $LEVELS)"

if [ "$failed" -ne 0 ]; then
    echo "dict-parity: FAILED - $failed cell(s) differ" >&2
    exit 1
fi
