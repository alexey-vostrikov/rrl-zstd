#!/usr/bin/env bash
# Checks that `--format=gzip` writes the reference's bytes, case by case, with `cmp`.
#
#   scripts/gzip-parity.sh [-z path/to/zstd] [-r reference-source-dir] [-c corpus-dir]
#
# Defaults: our release build with `cli,zlib`, the 1.6.0 sources in ~/.cache/rrl-zstd-ref/1.6.0,
# and 128 KiB of the reference's own C sources as the corpus.
#
# The reference writes gzip through the system zlib, not through zstd:
# `programs/fileio.c:FIO_compressGzFrame` calls `deflateInit2(level, Z_DEFLATED, 15 + 16, 8,
# Z_DEFAULT_STRATEGY)` and feeds 128 KiB chunks with `Z_NO_FLUSH`. So the only honest comparison is
# against that binary's output on the same input, which is what this does.
#
# Levels: 1, 5, 9 and 19. The last one is not a deflate level - the reference clamps anything above
# `Z_BEST_COMPRESSION` down to 9 - so it also pins the clamp.
#
# Each case is checked twice: the bytes have to match the reference, and our decoder has to return
# the input from both members. A nonzero exit means at least one case differed; the counts are
# printed either way, because "N of M" is the number that belongs in a report.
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
    echo "gzip-parity: no binary at $zstd_bin" >&2
    exit 2
fi
if [[ ! -x $ref_bin ]]; then
    echo "gzip-parity: no reference binary at $ref_bin" >&2
    exit 2
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [[ -z $corpus ]]; then
    corpus="$work/corpus"
    mkdir -p "$corpus"
    # The reference's own sources: real text, with the repetition and the entropy that goes with it.
    # Concatenated twice so the window still has something to find after the first pass.
    find "$ref_dir/lib" "$ref_dir/programs" -name '*.[ch]' -print0 |
        sort -z | xargs -0 cat > "$corpus/text.bin"
    head -c 32768 "$corpus/text.bin" > "$corpus/k32.bin"
    head -c 32769 "$corpus/text.bin" > "$corpus/k33.bin"
    head -c 98304 "$corpus/text.bin" > "$corpus/k96.bin"
    dd if=/dev/zero of="$corpus/zeros.bin" bs=1024 count=96 status=none
    # Deterministic pseudo-noise: stored blocks, and the block boundaries the symbol buffer sets.
    python3 - "$corpus/noise.bin" <<'PY'
import random, sys
rnd = random.Random(20261207)
open(sys.argv[1], 'wb').write(bytes(rnd.getrandbits(8) for _ in range(96 * 1024)))
PY
    : > "$corpus/empty.bin"
    printf 'A' > "$corpus/one.bin"
fi

identical=0
differ=0
decoded=0
undecodable=0
for file in "$corpus"/*; do
    for level in 1 3 5 9 19; do
        if ! "$zstd_bin" -q --format=gzip -"$level" -c "$file" > "$work/ours.gz" 2>"$work/err"; then
            differ=$((differ + 1))
            printf 'FAIL %s L%s: %s\n' "$(basename "$file")" "$level" "$(head -1 "$work/err")"
            continue
        fi
        "$ref_bin" -q --format=gzip -"$level" -c "$file" > "$work/ref.gz"
        if cmp -s "$work/ours.gz" "$work/ref.gz"; then
            identical=$((identical + 1))
        else
            differ=$((differ + 1))
            printf 'FAIL %s L%s: ours %s bytes, reference %s bytes\n' \
                "$(basename "$file")" "$level" \
                "$(stat -c%s "$work/ours.gz")" "$(stat -c%s "$work/ref.gz")"
        fi
        # And the reading half, which used to answer `BadMagicNumber`: our decoder on the
        # reference's member, then on our own, and `-t` on both. The bytes have to come back.
        readable=1
        "$zstd_bin" -q -d -c "$work/ref.gz" | cmp -s - "$file" || readable=0
        "$zstd_bin" -q -d -c "$work/ours.gz" | cmp -s - "$file" || readable=0
        "$zstd_bin" -q -t "$work/ref.gz" 2>/dev/null || readable=0
        "$zstd_bin" -q -t "$work/ours.gz" 2>/dev/null || readable=0
        if [[ $readable -eq 1 ]]; then
            decoded=$((decoded + 1))
        else
            undecodable=$((undecodable + 1))
            printf 'FAIL %s L%s: our decoder did not return the input\n' \
                "$(basename "$file")" "$level"
        fi
    done
done

printf 'gzip parity: %d of %d identical, %d of %d decoded\n' \
    "$identical" "$((identical + differ))" "$decoded" "$((decoded + undecodable))"
[[ $((differ + undecodable)) -eq 0 ]]
