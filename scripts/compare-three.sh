#!/usr/bin/env bash
# Three-way comparison: ours (size-aware), upstream ruzstd, reference C 1.4.8 (size known).
#
# Levels 1 to 9, the reference's numbering: ours runs `CompressionLevel::numeric(n)` so our row n
# is the reference's row n for the input's size band. Upstream is level 1 only, because that is
# the only level its `reset(_level)` actually implements.
#
#   scripts/compare-three.sh > out.tsv
#
# All three are told the source size, because that is what any caller reading a file knows and
# what the reference gets from its command line. Passing C its input on stdin (which the corpus
# harness `xtask compare` does) makes it take the unknown-size path and produced 100 bytes where
# the file path produces 103 - a difference that flatters us on small files and penalises us on
# large ones. Upstream cannot be told a size at all; that is recorded rather than hidden.
set -uo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd)
UPSTREAM=${UPSTREAM:-$HOME/.cache/rrl/wt-upstream}
BOOK=${BOOK:-$HOME/.hermes/cache/scratch/book/Kempbell_Tysyachelikiy-geroy.rLNS2Q.522513.fb2}
IMAGE=${IMAGE:-rrl-zstd-toolchain:1.99.3}
ZSTD_BENCH=${ZSTD_BENCH:-$HOME/.hermes/cache/scratch/zstd-src/programs/zstd}

CORPUS=$(cd "$REPO" && ls corpus/*.bin corpus/*.inf corpus/*.bat corpus/*.vbs corpus/*.ps1 | tr '\n' ' ')

run() {   # run <workdir> <target-dir> <shell command>
  docker run --rm \
    -v "$1:/w" -v rrl-cargo-bullseye:/cargo -v "$2:/target" \
    -v "$(dirname "$BOOK"):/book:ro" \
    -w /w -u 1000:1000 \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target -e CARGO_TERM_COLOR=never \
    -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    "$IMAGE" sh -c "$3"
}

printf 'encoder\tlevel\twindow\traw\tsize\tus\tstatus\n'

for L in 1 2 3 4 5 6 7 8 9; do
  run "$REPO" "$HOME/.cache/rrl/target-zstd" \
    "cd /w && cargo run -q --release -p ruzstd --example bench -- $L sized $CORPUS /book/\$(basename "$BOOK") 2>/dev/null" \
    | awk -v L="$L" '{printf "ours\t%s\t256K\t%s\t%s\t%s\t%s\n", L, $2, $3, $4, $5}'
done

for L in 1 2 3 4 5 6 7 8 9; do
  run "$REPO" "$HOME/.cache/rrl/target-zstd" \
    "cd /w && cargo run -q --release -p ruzstd --example bench -- $L unsized $CORPUS /book/\$(basename "$BOOK") 2>/dev/null" \
    | awk -v L="$L" '{printf "ours-unsized\t%s\t256K\t%s\t%s\t%s\t%s\n", L, $2, $3, $4, $5}'
done

for L in 1; do
  run "$UPSTREAM" "$HOME/.cache/rrl/target-upstream" \
    "cd /w && cargo run -q --release -p ruzstd --example bench -- $L sized $CORPUS /book/\$(basename "$BOOK") 2>/dev/null" \
    | awk '{printf "upstream\tignored\t128K\t%s\t%s\t%s\t%s\n", $2, $3, $4, $6}'
done

# The upstream checkout keeps its own `bench`, which still prints six columns (median of five,
# then min) - its numbers are read from $4/$6 above and are not comparable with ours in method,
# only in basis.

# C on the host, with the file path so the size is known. `zstd -b` prints to stderr.
for W in 17 18; do
  for L in 1 2 3 4 5 6 7 8 9; do
    for f in $CORPUS "$BOOK"; do
      raw=$(stat -c%s "$f")
      line=$("$ZSTD_BENCH" -b"$L" --zstd=wlog="$W" --no-check -i1 -q "$f" 2>&1 | grep -E "^-$L[[:space:]]" | head -1)
      size=$(echo "$line" | grep -oE '[0-9]+ \(' | tr -d ' (')
      mbs=$(echo "$line" | grep -oE '[0-9.]+ MB/s' | head -1 | grep -oE '[0-9.]+')
      us=$(awk -v r="$raw" -v m="$mbs" 'BEGIN{ if (m+0>0) printf "%.0f", r/m; else printf "0" }')
      printf 'c\t%s\twlog%s\t%s\t%s\t%s\tok\n' "$L" "$W" "$raw" "$size" "$us"
    done
  done
done
