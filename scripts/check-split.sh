#!/usr/bin/env bash
# Pre-flight check for the line-range split: each shard's filter must find exactly its mutants,
# and the four counts must sum to the file's site count.
set -uo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd)
. "$REPO/scripts/image.sh"
ensure_image
K=${K:-4}
FILE=${1:?usage: check-split.sh <file>}
run() { docker run --rm -v "$REPO:/w" -v rrl-cargo-bullseye:/cargo -w /w -u 1000:1000 \
  -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TERM_COLOR=never \
  -e PATH=/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin "$IMAGE" sh -c "$1"; }

LIST=$(run "cd /w && cargo mutants --list --file $FILE" 2>&1)
SITES=$(printf '%s\n' "$LIST" | grep -c '\.rs:[0-9]')
echo "файл:  $FILE"
echo "сайтов: $SITES"

readarray -t R <<<"$(printf '%s\n' "$LIST" | awk -F: -v k="$K" '
  NF >= 3 && $2 ~ /^[0-9]+$/ { n[$2]++; total++ }
  END {
    m = 0; for (l in n) { m++; L[m] = l }
    for (i = 1; i < m; i++) for (j = i + 1; j <= m; j++)
      if (L[j] + 0 < L[i] + 0) { t = L[i]; L[i] = L[j]; L[j] = t }
    per = total / k; s = 1; acc = 0
    for (i = 1; i <= m; i++) {
      rx[s] = (c[s]++ ? rx[s] "|" : "") L[i]
      acc += n[L[i]]
      while (acc >= per * s && s < k) s++
    }
    for (i = 1; i <= k; i++) print i - 1 ":" (rx[i] == "" ? "-" : "(" rx[i] ")")
  }')"

T=0
for e in "${R[@]}"; do
  i=${e%%:*}; r=${e#*:}
  [ "$r" = "-" ] && { echo "shard$i: -"; continue; }
  cnt=$(run "cd /w && cargo mutants --list --file $FILE --re '\\.rs:$r:' 2>/dev/null" | grep -c '\.rs:[0-9]')
  echo "shard$i regex мутантов=$cnt  $r"
  T=$((T + cnt))
done
echo "сумма: $T / сайтов: $SITES"
if [ "$T" -eq "$SITES" ]; then echo "OK"; else echo "FAIL"; fi
