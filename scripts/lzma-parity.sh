#!/usr/bin/env bash
# Checks that `--format=xz` and `--format=lzma` write the reference's bytes, case by case, with `cmp`.
#
#   scripts/lzma-parity.sh [-z path/to/zstd] [-r reference-source-dir] [-c corpus-dir]
#
# Defaults: our release build with `cli,lzma`, the 1.6.0 sources in ~/.cache/rrl-zstd-ref/1.6.0,
# and a corpus cut from the reference's own sources plus sizes around the LZMA2 chunk limit.
#
# Neither format is written by the reference: `programs/fileio.c:FIO_compressLzmaFrame` links
# liblzma and calls `lzma_easy_encoder` / `lzma_alone_encoder`. So the comparison has to be against
# that binary's output on the same input, not against a description of the format - and it has to be
# byte equality, because an LZMA2 encoder that picks a different match or price still produces a
# valid, readable file.
#
# Levels: `fileio.c` clamps to 0..=9 before both init calls, so `-19` is a case worth checking - it
# must equal `-9`, not fail and not use the extreme preset. That is one of the checks below.
#
# Sizes straddle the LZMA2 uncompressed chunk limit (2 MiB), where the encoder closes a chunk: a port
# that forgets that boundary writes a valid frame with different chunk headers.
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
    echo "lzma-parity: no binary at $zstd_bin" >&2
    exit 2
fi
if [[ ! -x $ref_bin ]]; then
    echo "lzma-parity: no reference binary at $ref_bin" >&2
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
    for n in 65535 65536 65537 2097151 2097152 2097153; do
        head -c "$n" "$corpus/text.bin" > "$corpus/b$n.bin" 2>/dev/null || true
    done
    dd if=/dev/zero of="$corpus/zeros.bin" bs=65536 count=3 status=none
    # Deterministic pseudo-noise: incompressible, so every block ends up stored raw and the container
    # alone decides the bytes.
    python3 - "$corpus/noise.bin" <<'PY'
import random, sys
random.seed(20261207)
open(sys.argv[1], "wb").write(bytes(random.getrandbits(8) for _ in range(196608)))
PY
fi

pass=0
fail=0
note() { printf '%-22s %-14s %s\n' "$1" "$2" "$3"; }

for input in "$corpus"/*.bin; do
    name=$(basename "$input")
    size=$(stat -c%s "$input")
    # Above the chunk limit the high levels get slow without testing anything the smaller cases do
    # not, so they are exercised once rather than five times.
    if [[ $size -gt 1048576 ]]; then
        levels="6"
    else
        levels="1 3 6 9 19"
    fi
    for format in xz lzma; do
        for level in $levels; do
            tag="$format -$level"
            if ! "$zstd_bin" -q "--format=$format" "-$level" -c "$input" > "$work/ours.$format" 2>"$work/ours.err"; then
                note "$name" "$tag" "ours failed: $(head -1 "$work/ours.err")"
                fail=$((fail + 1))
                continue
            fi
            if ! "$ref_bin" -q "--format=$format" "-$level" -c "$input" > "$work/ref.$format" 2>"$work/ref.err"; then
                note "$name" "$tag" "the reference refused: $(head -1 "$work/ref.err")"
                fail=$((fail + 1))
                continue
            fi
            if cmp -s "$work/ours.$format" "$work/ref.$format"; then
                pass=$((pass + 1))
                # Same bytes are not the same as a readable stream: the reference must decode ours.
                if "$ref_bin" -q -d -c "$work/ours.$format" | cmp -s - "$input"; then
                    pass=$((pass + 1))
                else
                    note "$name" "$tag" "decodes wrong through the reference"
                    fail=$((fail + 1))
                fi
                # And the half that needs a decoder of our own: the reference's stream, read by us.
                if "$zstd_bin" -q -d -c "$work/ref.$format" | cmp -s - "$input"; then
                    pass=$((pass + 1))
                else
                    note "$name" "$tag" "the reference's stream decodes wrong through ours"
                    fail=$((fail + 1))
                fi
                # `-t` reads the stream and reports, without writing a file.
                if "$zstd_bin" -q -t "$work/ref.$format" >/dev/null 2>&1; then
                    pass=$((pass + 1))
                else
                    note "$name" "$tag" "-t rejects the reference's stream"
                    fail=$((fail + 1))
                fi
            else
                note "$name" "$tag" "differs: ours=$(stat -c%s "$work/ours.$format") ref=$(stat -c%s "$work/ref.$format") at byte $(cmp "$work/ours.$format" "$work/ref.$format" 2>&1 | sed 's/.*byte //; s/,.*//')"
                fail=$((fail + 1))
            fi
        done
    done
done

# The reference clamps the level rather than refusing it, so `-19` cannot be a different frame.
"$zstd_bin" -q --format=xz -19 -c "$corpus/text.bin" > "$work/l19.xz" 2>/dev/null
"$zstd_bin" -q --format=xz -9 -c "$corpus/text.bin" > "$work/l9.xz" 2>/dev/null
if cmp -s "$work/l19.xz" "$work/l9.xz"; then
    pass=$((pass + 1))
else
    note "text.bin" "clamped -19" "differs from -9, but fileio.c clamps before the call"
    fail=$((fail + 1))
fi

echo "lzma-parity: $pass passed, $fail failed"
[[ $fail -eq 0 ]]
