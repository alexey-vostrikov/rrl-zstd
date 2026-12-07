#!/usr/bin/env bash
# Checks that `--format=lz4` writes the reference's bytes, case by case, with `cmp`.
#
#   scripts/lz4-parity.sh [-z path/to/zstd] [-r reference-source-dir] [-c corpus-dir]
#
# Defaults: our release build with `cli,lz4`, the 1.6.0 sources in ~/.cache/rrl-zstd-ref/1.6.0,
# and a corpus cut from the reference's own sources plus block-boundary sizes.
#
# The reference does not write lz4 itself: `programs/fileio.c:FIO_compressLz4Frame` links liblz4 and
# drives `LZ4F_*` with a 64 KiB block, linked blocks and `autoFlush = 0`. So the only honest
# comparison is against that binary's output on the same input, which is what this does.
#
# Sizes matter more than usual here. `LZ4F` compresses every block except the first from a *copy* of
# the previous 64 KiB, and the backward extension step stops at the start of the block rather than
# reaching into that copy; a port that models the dictionary as a prefix still gets single-block
# frames right and drifts by a few bytes per block after that. Hence 64 KiB - 1, 64 KiB, 64 KiB + 1,
# 128 KiB and 192 KiB, all of which straddle a block edge.
#
# Levels: only the fast path is written so far. `LZ4F_selectCompression` switches to the optimal
# parser at `LZ4HC_CLEVEL_MIN` (2), so levels 2..12 must be *refused* - naming a limitation is the
# point - and this checks that they are, rather than comparing bytes that cannot yet match.
#
# A nonzero exit means at least one case differed; the count is printed either way, because "N of M"
# is the number that belongs in a report.
set -euo pipefail

zstd_bin="${ZSTD_BIN:-$HOME/.cache/rrl/target-zstd/release/zstd}"
ref_dir="${ZSTD_REF:-$HOME/.cache/rrl-zstd-ref/1.6.0}"
corpus=""

while getopts "z:r:c:" key; do
    case "$key" in
        z) zstd_bin=$OPTARG ;;
        r) ref_dir=$OPTARG ;;
        c) corpus=$OPTARG ;;
        *) echo "usage: $0 [-z zstd] [-r reference-src] [-c corpus]" >&2; exit 2 ;;
    esac
done

ref_bin="$ref_dir/programs/zstd"
if [[ ! -x $zstd_bin ]]; then
    echo "lz4-parity: no binary at $zstd_bin" >&2
    exit 2
fi
if [[ ! -x $ref_bin ]]; then
    echo "lz4-parity: no reference binary at $ref_bin" >&2
    exit 2
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [[ -z $corpus ]]; then
    corpus="$work/corpus"
    mkdir -p "$corpus"
    # The reference's own sources: real text, with the repetition and the entropy that goes with it.
    find "$ref_dir/lib" "$ref_dir/programs" -name '*.[ch]' -print0 |
        sort -z | xargs -0 cat > "$corpus/text.bin"
    : > "$corpus/empty.bin"
    for n in 4096 65535 65536 65537 131072 204800; do
        head -c "$n" "$corpus/text.bin" > "$corpus/b$n.bin" 2>/dev/null || true
    done
    dd if=/dev/zero of="$corpus/zeros.bin" bs=65536 count=3 status=none
    # Deterministic pseudo-noise: incompressible, so the blocks stay raw and the frame layer alone
    # decides the bytes.
    python3 - "$corpus/noise.bin" <<'PY'
import random, sys
random.seed(20261207)
open(sys.argv[1], "wb").write(bytes(random.getrandbits(8) for _ in range(196608)))
PY
fi

pass=0
fail=0
note() { printf '%-34s %-10s %s\n' "$1" "$2" "$3"; }

for input in "$corpus"/*.bin; do
    name=$(basename "$input")
    for check in "" "--no-check"; do
        tag="level 1 ${check:-with checksum}"
        if ! "$zstd_bin" -q --format=lz4 -1 $check -c "$input" > "$work/ours.lz4" 2>"$work/ours.err"; then
            note "$name" "$tag" "ours failed: $(head -1 "$work/ours.err")"
            fail=$((fail + 1))
            continue
        fi
        "$ref_bin" -q --format=lz4 -1 $check -c "$input" > "$work/ref.lz4" 2>/dev/null
        if cmp -s "$work/ours.lz4" "$work/ref.lz4"; then
            pass=$((pass + 1))
            # The frame must also decode back to the input through the reference's decoder, because
            # two implementations can agree on bytes that neither can read.
            if "$ref_bin" -q -d -c "$work/ours.lz4" | cmp -s - "$input"; then
                pass=$((pass + 1))
            else
                note "$name" "$tag" "decodes wrong through the reference"
                fail=$((fail + 1))
            fi
            # And the other direction, which is the half that used to fail with BadMagicNumber:
            # this crate's decoder on the reference's frame. Two decoders that both read one
            # encoder's output are not the same as a decoder that reads its own.
            if "$zstd_bin" -q -d -c "$work/ref.lz4" | cmp -s - "$input"; then
                pass=$((pass + 1))
            else
                note "$name" "$tag" "the reference's frame decodes wrong through ours"
                fail=$((fail + 1))
            fi
        else
            note "$name" "$tag" "differs: ours=$(stat -c%s "$work/ours.lz4") ref=$(stat -c%s "$work/ref.lz4")"
            fail=$((fail + 1))
        fi
    done
    # Levels the optimal parser owns must be refused, not approximated.
    for level in 2 9 12; do
        if "$zstd_bin" -q --format=lz4 "-$level" -c "$input" >/dev/null 2>"$work/ours.err"; then
            note "$name" "level $level" "wrote a frame instead of refusing"
            fail=$((fail + 1))
        elif grep -q 'optimal parser' "$work/ours.err"; then
            pass=$((pass + 1))
        else
            note "$name" "level $level" "refused for the wrong reason: $(head -1 "$work/ours.err")"
            fail=$((fail + 1))
        fi
    done
done

echo "lz4-parity: $pass passed, $fail failed"
[[ $fail -eq 0 ]]
