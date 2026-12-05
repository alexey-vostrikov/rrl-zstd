#!/bin/bash
# Instruction counts per (input, level, side), with the fixed process-startup cost subtracted.
#
# Why instructions and not microseconds: on this machine the same binary measured 79 to 112 ms on
# one input in fifteen consecutive runs, while callgrind's Ir total is identical on every run. A
# ratio of instruction counts is the only number here that a change can be judged by.
#
# Startup is subtracted through a zero-byte input: dynamic linking costs the reference ~200 000
# instructions per process, which would otherwise be most of a small file's total.
set -u
out=${1:-/tmp/cg/matrix.tsv}
shift || true
files=("$@")

: >"$out"
printf 'input\tsize\tlevel\tside\tir\n' >>"$out"

if ! command -v valgrind >/dev/null 2>&1; then
    apt-get update -qq >/dev/null 2>&1
    apt-get install -y -qq valgrind >/dev/null 2>&1
fi
command -v valgrind >/dev/null 2>&1 || { echo "no valgrind" >&2; exit 1; }

cg() { # binary args... -> Ir total, read from the callgrind file itself
    local bin=$1; shift
    rm -f /cg/t.out
    valgrind --tool=callgrind --callgrind-out-file=/cg/t.out "$bin" "$@" >/dev/null 2>&1
    # `callgrind_annotate` is not used: it auto-annotates source and can abort before printing the
    # total. The `totals:` line at the end of the file is the same number without the middleman.
    awk '/^totals:/ { total = $2 } END { if (total != "") print total }' /cg/t.out
}

# Baseline: an empty file, compressed by each side. Constant per binary, so it subtracts exactly.
# A one-byte input, not an empty one: the empty frame makes the measurement abort before the total
# is written, and one byte of input is a few thousand instructions against the ~200 000 of startup.
printf 'a' >/cg/onebyte
base_ours=$(cg "${OUR_BIN:-/target/release/examples/framedump}" /cg/out 1 /cg/onebyte)
base_ref=$(cg /ref/1.6.0/oneshot-cg 1 /cg/onebyte /cg/r.zst)
: "${base_ours:=0}"
: "${base_ref:=0}"
echo "baseline ours=$base_ours ref=$base_ref" >&2

for path in "${files[@]}"; do
    name=$(basename "$path"); size=$(stat -c%s "$path")
    for level in ${LEVELS:-1 3 5 13 19 22}; do
        ours=$(cg "${OUR_BIN:-/target/release/examples/framedump}" /cg/out "$level" "$path")
        ref=$(cg /ref/1.6.0/oneshot-cg "$level" "$path" /cg/r.zst)
        : "${ours:=0}"; : "${ref:=0}"
        printf '%s\t%s\t%s\tours\t%s\n' "$name" "$size" "$level" "$((ours - base_ours))" >>"$out"
        printf '%s\t%s\t%s\tref\t%s\n' "$name" "$size" "$level" "$((ref - base_ref))" >>"$out"
    done
    echo "done $name" >&2
done
