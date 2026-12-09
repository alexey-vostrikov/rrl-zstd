#!/bin/sh
# Byte parity of frames on the ACL corpus against the no-MT reference, all levels.
# This is the safety gate for any speed work: an optimisation that changes a frame is scrap.
set -u
REF=${REF:-/tmp/ref-nomt/zstd}
OUR=${OUR:?usage: OUR=/path/to/zstd corpus-parity.sh}
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
cd "$(dirname "$0")/.." || exit 1
total=0; same=0; bad=""
for L in 1 3 5 9 13 19; do
    for f in corpus/*.bin corpus/*.inf corpus/*.md corpus/*.xml corpus/*.bat corpus/*.vbs corpus/*.ps1; do
        [ -f "$f" ] || continue
        total=$((total + 1))
        "$REF" -q -"$L" -c "$f" > "$W/r.zst" 2>/dev/null
        "$OUR" -q -"$L" -c "$f" > "$W/o.zst" 2>/dev/null
        if cmp -s "$W/r.zst" "$W/o.zst"; then
            same=$((same + 1))
        else
            bad="$bad $(basename "$f"):L$L"
        fi
    done
done
if [ "$same" -ne "$total" ]; then
    echo "FRAMES DIFFER:$bad" >&2
    echo "corpus-parity: $same of $total" >&2
    exit 1
fi
echo "corpus-parity: $same of $total byte-identical"
