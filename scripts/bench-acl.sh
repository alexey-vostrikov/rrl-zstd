#!/bin/bash
# Сверка скорости с эталоном 1.6.0 на корпусе ACL.
#
# Методика зафиксирована в ZSTD-1.29: наш — bench <ур> sized (warm, минимум из серии), эталон —
# `zstd -b<ур> -i10` (лучшая итерация). Оба на одном привязанном ядре. Числа в мкс, отношение
# "наш / эталон".
#
#   scripts/bench-acl.sh <core> <runs> [files...]
set -u
core=${1:-12}
runs=${2:-10}
shift 2 || true
files=("$@")
if [ ${#files[@]} -eq 0 ]; then
    files=(acl-default-gpo.bin acl-delegated-050.bin gpo-gpttmpl.inf acl-foreign-domains-111.bin acl-single-domain-1818.bin)
fi
root=$(cd "$(dirname "$0")/.." && pwd)
bench=$HOME/.cache/rrl/target-zstd/release/examples/bench
ref=$HOME/.cache/rrl-zstd-ref/1.6.0/zstd

printf '%-28s %8s %3s %9s %9s %6s\n' file bytes lvl ours_us c_us ratio
worst=0
for f in "${files[@]}"; do
    path="$root/corpus/$f"
    [ -f "$path" ] || { echo "нет $path" >&2; continue; }
    sz=$(stat -c%s "$path")
    for lvl in 1 3; do
        ours=""
        for _ in $(seq "$runs"); do
            line=$(taskset -c "$core" "$bench" "$lvl" sized "$path" 2>/dev/null | tail -1)
            us=$(printf '%s' "$line" | awk '{print $4}')
            if [ -n "$us" ]; then
                if [ -z "$ours" ] || awk -v a="$us" -v b="$ours" 'BEGIN{exit !(a<b)}'; then ours=$us; fi
            fi
        done
        # Эталон: bench-режим печатает MB/s, берём лучший (максимальный) и считаем мкс.
        best=$(taskset -c "$core" "$ref" -b"$lvl" -i"$runs" "$path" 2>&1 |
               tr '\r' '\n' | sed -n 's/.*), *\([0-9.]*\) MB\/s *$/\1/p' | sort -g | tail -1)
        [ -n "$best" ] || { echo "эталон не дал MB/s для $f L$lvl" >&2; continue; }
        cus=$(awk -v s="$sz" -v m="$best" 'BEGIN{printf "%.1f", s/m}')
        # Наш bench печатает мкс; проверим, что это они.
        ratio=$(awk -v a="$ours" -v b="$cus" 'BEGIN{printf "%.2f", a/b}')
        printf '%-28s %8d %3d %9s %9s %6s\n' "$f" "$sz" "$lvl" "$ours" "$cus" "$ratio"
        if awk -v r="$ratio" -v w="$worst" 'BEGIN{exit !(r>w)}'; then worst=$ratio; fi
    done
done
echo "худшее отношение: ${worst}x (приёмка: не хуже 3x)"
