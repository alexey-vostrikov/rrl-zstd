#!/bin/bash
# One table: wall time and instruction count, per input and level, ours against the reference.
#
# Two numbers because they answer different questions. Time is what a caller sees, but on this
# machine one binary measured 79 to 112 ms on the same input in fifteen consecutive runs, so a
# single timing is not evidence. Instructions are identical on every run and say where the code is
# wasteful; the gap between the two ratios says the waste is in memory, not in work.
#
#   scripts/perf-matrix.sh <core> <time-runs> <file>...
set -u
core=${1:-12}
runs=${2:-5}
shift 2 || true
files=("$@")

root=$(cd "$(dirname "$0")/.." && pwd)
bench=$HOME/.cache/rrl/target-zstd/release/examples/bench
framedump=$HOME/.cache/rrl/zst-ir/release/examples/framedump
ref=$HOME/.cache/rrl-zstd-ref/1.6.0/zstd
ref_oneshot=$HOME/.cache/rrl-zstd-ref/1.6.0/oneshot

printf 'input\tsize\tlevel\tours_us\tref_us\ttime\tours_ir\tref_ir\tir\n'
for f in "${files[@]}"; do
    path=$f
    [ -f "$path" ] || path="$root/corpus/$f"
    [ -f "$path" ] || { echo "нет $path" >&2; continue; }
    name=$(basename "$path"); sz=$(stat -c%s "$path")
    for lvl in ${LEVELS:-1 5 13 22}; do
        # Wall time: best of a series on one pinned core, for both sides.
        ours_us=""
        for _ in $(seq "$runs"); do
            line=$(taskset -c "$core" "$bench" "$lvl" sized "$path" 2>/dev/null | tail -1)
            us=$(printf '%s' "$line" | awk '{print $4}')
            [ -n "$us" ] || continue
            if [ -z "$ours_us" ] || [ "$us" -lt "$ours_us" ]; then ours_us=$us; fi
        done
        best=$(taskset -c "$core" "$ref" -b"$lvl" -i"$runs" "$path" 2>&1 |
               tr '\r' '\n' | sed -n 's/.*), *\([0-9.]*\) MB\/s *$/\1/p' | sort -g | tail -1)
        ref_us=$(awk -v s="$sz" -v m="${best:-0}" 'BEGIN{ if (m>0) printf "%.1f", s/m; else print "-" }')

        # Instructions: one callgrind run per side, from the same shape of invocation.
        one() { rm -f /tmp/pm.out; valgrind --tool=callgrind --callgrind-out-file=/tmp/pm.out "$@" >/dev/null 2>&1
                awk '/^totals:/{t=$2} END{if(t!="")print t}' /tmp/pm.out; }
        ours_ir=$(one "$framedump" /tmp/pm-frames "$lvl" "$path")
        ref_ir=$(one "$ref_oneshot" "$lvl" "$path" /tmp/pm-ref.zst)
        tr=$(awk -v a="$ours_us" -v b="$ref_us" 'BEGIN{ if (b+0>0) printf "%.2f", a/b; else print "-" }')
        ir=$(awk -v a="${ours_ir:-0}" -v b="${ref_ir:-0}" 'BEGIN{ if (b+0>0) printf "%.2f", a/b; else print "-" }')
        printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
            "$name" "$sz" "$lvl" "${ours_us:--}" "$ref_us" "$tr" "${ours_ir:-0}" "${ref_ir:-0}" "$ir"
    done
    echo "done $name" >&2
done
