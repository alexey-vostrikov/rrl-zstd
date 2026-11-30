#!/usr/bin/env bash
# Full matrix: our encoder and the reference C, levels 1 to 9, every input, size and time.
#
# The levels are the reference's own numbers. Our side runs `CompressionLevel::numeric(n)`, which
# resolves to the reference's parameter row for the input's size band, so row `n` on both sides is
# the same row - including the rows whose strategy changes with the size, and not monotonically:
# 2 is fast in three bands and dfast only at or below 256 KiB, 4 is dfast in the large band and at
# or below 128 KiB but greedy in the other two, 5 is lazy only at or below 16 KiB.
#
#   scripts/entropy-matrix.sh <dir-with-inputs> [ours|c|all]
#
# Output: TSV `encoder, level, file, raw, size, mean_us, ok`. One file per line, no aggregation -
# the point of the exercise is to see which shapes of data behave differently, and a total would
# hide exactly that.
#
# The time bases differ and the difference is stated rather than hidden: our side is the mean of
# ten in-process runs from `examples/bench` after discarding the fastest and the slowest, C is
# `zstd -b`'s own in-process measurement over `-i2` passes. Neither
# includes process startup, so they are comparable; the CLI `-c` path is deliberately not used,
# because it streams and produces a different frame on large inputs.
set -uo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd)
DIR=${1:?usage: entropy-matrix.sh <dir> [ours|c|all]}
WHICH=${2:-all}
IMAGE=${IMAGE:-rrl-zstd-toolchain:1.99.3}
ZSTD_BENCH=${ZSTD_BENCH:-$HOME/.hermes/cache/scratch/zstd-src/programs/zstd}

mapfile -t FILES < <(find "$DIR" -maxdepth 1 -type f \( -name '*.xml' -o -name '*.jsonl' -o -name '*.txt' -o -name '*.bin' -o -name '*.pdf' -o -name '*.jpg' -o -name '*.bmp' -o -name '*.doc' \) -printf '%f\n' | sort)
if [ ${#FILES[@]} -eq 0 ]; then echo "no inputs in $DIR" >&2; exit 1; fi

printf 'encoder\tlevel\tfile\traw\tsize\tus\tok\n'

if [ "$WHICH" = all ] || [ "$WHICH" = ours ]; then
  for L in 1 2 3 4 5 6 7 8 9; do
    docker run --rm \
      -v "$REPO:/w" -v "rrl-cargo-bullseye:/cargo" -v "$HOME/.cache/rrl/target-zstd:/target" \
      -v "$DIR:/x:ro" -w /w -u 1000:1000 \
      -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target -e CARGO_TERM_COLOR=never \
      -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
      "$IMAGE" \
      sh -c "cd /w && cargo run -q --release -p ruzstd --example bench -- $L sized $(printf '/x/%s ' "${FILES[@]}") 2>/dev/null" \
      | awk -v L="$L" 'NF>=5 { n=split($1,p,"/"); printf "ours\t%s\t%s\t%s\t%s\t%s\t%s\n", L, p[n], $2, $3, $4, $5 }'
  done
fi

if [ "$WHICH" = all ] || [ "$WHICH" = c ]; then
  for L in 1 2 3 4 5 6 7 8 9; do
    for f in "${FILES[@]}"; do
      raw=$(stat -c%s "$DIR/$f")
      line=$("$ZSTD_BENCH" -b"$L" -i2 -q "$DIR/$f" 2>&1 | grep -E "^-${L}[[:space:]]" | head -1)
      size=$(echo "$line" | grep -oE '[0-9]+ \(' | tr -d ' (')
      mbs=$(echo "$line" | grep -oE '[0-9.]+ MB/s' | head -1 | grep -oE '[0-9.]+')
      us=$(awk -v r="$raw" -v m="$mbs" 'BEGIN{ if (m+0>0) printf "%.0f", r/m; else printf "0" }')
      printf 'c\t%s\t%s\t%s\t%s\t%s\tok\n' "$L" "$f" "$raw" "$size" "$us"
    done
  done
fi
