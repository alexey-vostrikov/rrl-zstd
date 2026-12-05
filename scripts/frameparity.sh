#!/bin/bash
# Поток энкодера против потока, прочитанного из его же кадра.
#
# Зачем: эталонный `ZSTD_generateSequences` не описывает кадр — он выключает пост-сплиттер и
# склеивает соседние последовательности, поэтому сверка с ним ложно-отрицательна (ZSTD-1.28.19).
# Кадр же обе стороны выдают побайтно одинаковый, значит верный оракул — сам кадр.
#
#   scripts/frameparity.sh <file> <level>...
set -u
file=$1; shift
w=$(mktemp -d); trap 'rm -rf "$w"' EXIT
seqdump=$HOME/.cache/rrl/target-zstd/release/examples/seqdump
seqdecode=$HOME/.cache/rrl/target-zstd/release/examples/seqdecode
rc=0
for level in "$@"; do
    FRAME_OUT=$w/f.zst "$seqdump" "$level" "$file" >"$w/enc" 2>/dev/null || { echo "L$level: seqdump упал"; rc=2; continue; }
    "$seqdecode" "$w/f.zst" >"$w/dec" 2>/dev/null || { echo "L$level: seqdecode упал"; rc=2; continue; }
    # seqdump печатает и «хвостовую» запись блока (offset 0) — её в кадре нет, литералы просто
    # дописываются в конец блока.
    awk '$2!=0' "$w/enc" | cut -d' ' -f1-3 >"$w/enc_c"
    if cmp -s "$w/dec" "$w/enc_c"; then
        echo "L$level: РАВНО, $(wc -l <"$w/dec") последовательностей"
    else
        echo "L$level: РАСХОДЯТСЯ: кадр $(wc -l <"$w/dec") / энкодер $(wc -l <"$w/enc_c")"
        diff "$w/dec" "$w/enc_c" | head -4
        rc=1
    fi
done
exit $rc
