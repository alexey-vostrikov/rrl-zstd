#!/bin/sh
# Print one line per (input, level): the frame's sha256 and size.
#
# Used to prove a refactor changed no byte. The inputs are chosen for what they exercise:
# a short structured text (the golden-size test's own input), a repetitive 512 KiB, an 8 MiB
# that crosses many windows, two fixtures with different entropy, and an empty file.
set -eu
Z="${1:?usage: frames-baseline.sh <zstd-binary>}"
OUT="${2:-/dev/stdout}"
WORK="${TMPDIR:-/tmp}/frames-baseline.$$"
mkdir -p "$WORK"
trap 'rm -rf "$WORK"' EXIT

# The golden test's input: repeated words, a number every seventh word, a newline every fortieth.
python3 - "$WORK/golden.txt" <<'PY'
import sys
words = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"]
data = []
i = 0
while sum(len(w) + 1 for w in data) < 3800:
    w = words[i % len(words)]
    if i % 7 == 0:
        w = w + str(i)
    data.append(w)
    i += 1
    if i % 40 == 0:
        data.append("\n")
text = " ".join(data).encode()
open(sys.argv[1], "wb").write(text)
PY

: > "$WORK/empty.bin"
printf 'a' > "$WORK/one.bin"

INPUTS="$WORK/golden.txt $WORK/empty.bin $WORK/one.bin"
for extra in "$HOME/.cache/rrl/ldm/rep512k.bin" \
             "$HOME/.cache/rrl/ldm/rep8m.bin" \
             "$HOME/DevOps/rrl-zstd/ruzstd/tests/fixtures/gzip/input.bin"; do
    [ -f "$extra" ] && INPUTS="$INPUTS $extra"
done

{
    for input in $INPUTS; do
        name=$(basename "$input")
        for level in 1 2 3 5 6 9 12 13 16 17 18 19; do
            "$Z" -f -q -"$level" "$input" -o "$WORK/f.zst" 2>/dev/null || { echo "$name L$level REFUSED"; continue; }
            printf '%s L%-2s %s %s\n' "$name" "$level" "$(stat -c%s "$WORK/f.zst")" \
                "$(sha256sum "$WORK/f.zst" | cut -c1-16)"
        done
        for level in 20 21 22; do
            "$Z" -f -q --ultra -"$level" "$input" -o "$WORK/f.zst" 2>/dev/null || { echo "$name L$level REFUSED"; continue; }
            printf '%s L%-2s %s %s\n' "$name" "$level" "$(stat -c%s "$WORK/f.zst")" \
                "$(sha256sum "$WORK/f.zst" | cut -c1-16)"
        done
    done
} | tee "$OUT"
