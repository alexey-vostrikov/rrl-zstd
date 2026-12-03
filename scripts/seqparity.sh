#!/bin/sh
# Compare our sequence stream against the reference's, and refuse to report agreement it did not
# establish.
#
# WHY THIS EXISTS AS A SCRIPT. Every claim about parity in this repository is eventually a claim
# that two streams are equal. Three times now such a claim has been wrong for the same reason: the
# comparison itself failed and the failure read as zero. `diff A B 2>/dev/null | grep -c '^[<>]'`
# prints 0 when B does not exist, because diff complains into a discarded stderr and pipes nothing.
# So this script separates the three outcomes that matter, and never folds them together:
#
#   0   both files produced, every sequence equal
#   1   both files produced, they differ          -> prints the count and where
#   2   a file is missing, a tool is missing, a level is refused  -> says "not compared"
#
# Exit status 2 is not a weaker failure than 1: it means the question was never asked.
#
# USAGE
#
#   scripts/seqparity.sh <level> <file> [<maxBytes>]
#
#   RRL_ZSTD_REF   directory printed by scripts/ref-build.sh (default ~/.cache/rrl-zstd-ref)
#   SEQDUMP        path to the built `seqdump` example; built in the toolchain image when absent
#
# The reference reads at most <maxBytes>, defaulting to the file's size, so both sides see the same
# bytes. A prefix shorter than the file is a legitimate way to localise a divergence cheaply.
set -u

level=${1:-}
file=${2:-}
if [ -z "$level" ] || [ -z "$file" ]; then
    echo "usage: $0 <level> <file> [<maxBytes>]" >&2
    exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
refdir=${RRL_ZSTD_REF:-$HOME/.cache/rrl-zstd-ref}/1.6.0
refseq="$refdir/seqlist"

if [ ! -x "$refseq" ]; then
    echo "not compared: no reference at $refseq" >&2
    echo "run scripts/ref-build.sh and set RRL_ZSTD_REF" >&2
    exit 2
fi
if [ ! -f "$file" ]; then
    echo "not compared: no such input $file" >&2
    exit 2
fi

size=${3:-$(wc -c <"$file" | tr -d ' ')}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The reference first: it is the cheaper side, and a refused level should fail before we spend a
# compression pass on ours.
if ! "$refseq" "$file" "$level" "$size" >"$work/ref" 2>"$work/ref.err"; then
    echo "not compared: the reference refused level $level on $file" >&2
    sed 's/^/  /' "$work/ref.err" >&2
    exit 2
fi

# Ours. Without SEQDUMP the example is built in the toolchain image, once: the release profile is
# what every measurement uses, and a debug build would not be the same code path.
bin=${SEQDUMP:-}
if [ -z "$bin" ] || [ ! -x "$bin" ]; then
    bin=$(command -v cargo >/dev/null 2>&1 && echo "" ) || true
    cached=$(ls -t "$HOME/.cache/rrl/target-zstd/release/examples/seqdump" 2>/dev/null | head -1)
    if [ -n "$cached" ] && [ -x "$cached" ]; then
        bin=$cached
    else
        if ! command -v docker >/dev/null 2>&1; then
            echo "not compared: no seqdump and no docker to build one" >&2
            exit 2
        fi
        docker run --rm -v "$repo:/w" -v rrl-cargo-bullseye:/cargo -v "$HOME/.cache/rrl/target-zstd:/target" \
            -w /w -u "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
            rust:1.99.1-bullseye sh -c 'cargo build -q --release --features instrumentation -p ruzstd --example seqdump' \
            >/dev/null 2>"$work/build.err" || {
                echo "not compared: could not build seqdump" >&2
                sed 's/^/  /' "$work/build.err" >&2
                exit 2
            }
        bin="$HOME/.cache/rrl/target-zstd/release/examples/seqdump"
    fi
fi

if ! "$bin" "$level" "$file" >"$work/ours" 2>"$work/ours.err"; then
    echo "not compared: our encoder failed on $file at level $level" >&2
    sed 's/^/  /' "$work/ours.err" >&2
    exit 2
fi

if [ ! -s "$work/ours" ] && [ ! -s "$work/ref" ]; then
    echo "not compared: both streams are empty; an empty stream is a failed dump, not agreement" >&2
    exit 2
fi

# The comparison is keyed on the position a sequence starts at, not on its line number. One
# sequence that differs in length shifts every following line, so an index-keyed comparison reports
# thousands of differences for a single divergence - measured: 3 972 "differing" against 385 when
# the same streams are compared as text. Index-keyed numbers are also the ones that made a wrong
# claim look reasonable earlier in this project, because they move with the shift rather than with
# the disagreement. Keying on the position asks the question that matters: at this byte offset, did
# both encoders choose the same literals, the same offset and the same length?
exec python3 - "$level" "$file" "$work/ref" "$work/ours" <<'PY'
import sys

level, name, ref_path, our_path = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]

def walk(path):
    pos, out = 0, []
    with open(path) as fh:
        for line in fh:
            f = line.split()
            if len(f) < 3:
                continue
            ll, off, ml = int(f[0]), int(f[1]), int(f[2])
            # The repcode, when the dump carries it: 1..=3 for a repcode, 0 for a full offset. A
            # three-column comparison reports agreement on streams that code the same offsets and
            # lengths through different symbols - which is what an entire offset table difference
            # looked like. Missing fourth column is treated as "full offset", never as agreement.
            rep = int(f[3]) if len(f) > 3 else 0
            # `ZSTD_generateSequences` emits a zero-length sequence at the end of every block; it
            # carries no decision and this crate has no reason to produce one. Dropping it is not a
            # concession on parity: it is not a sequence.
            if ll == 0 and off == 0 and ml == 0:
                continue
            out.append((pos, ll, off, ml, rep))
            pos += ll + ml
    return out

ref, ours = walk(ref_path), walk(our_path)
ref_by_pos = {s[0]: s for s in ref}
our_by_pos = {s[0]: s for s in ours}

# Positions at which both sides emitted a sequence but chose differently, plus positions that only
# one side reached. `only_ref` and `only_ours` are named apart from `differing` because they mean
# different things: a position only the reference used is a match we failed to find, a position only
# we used is one we found that the reference did not.
both = sorted(set(ref_by_pos) & set(our_by_pos))
differing = [p for p in both if ref_by_pos[p] != our_by_pos[p]]
only_ref = sorted(set(ref_by_pos) - set(our_by_pos))
only_ours = sorted(set(our_by_pos) - set(ref_by_pos))

candidates = sorted(differing + only_ref + only_ours)
head = "level\tinput\tref\tours\tdiffering\tonly_ref\tonly_ours\tfirst_pos"
row = (f"{level}\t{name}\t{len(ref)}\t{len(ours)}\t{len(differing)}"
       f"\t{len(only_ref)}\t{len(only_ours)}")

print(head)
if not candidates:
    # Equal counts are not enough on their own: the two streams could disagree everywhere and still
    # have the same number of lines. This branch is only reached when every shared position matched
    # and neither side had a position the other lacked.
    print(row + "\t-")
    print("streams agree: same sequences at the same positions")
    sys.exit(0)

first = candidates[0]
print(f"{row}\t{first}")
def fmt(s):
    if s is None:
        return "none"
    rep = "" if s[4] == 0 else f" rep={s[4]}"
    return f"pos={s[0]} literals={s[1]} offset={s[2]} len={s[3]}{rep}"
print(f"  reference: {fmt(ref_by_pos.get(first))}")
print(f"  ours:      {fmt(our_by_pos.get(first))}")
sys.exit(1)
PY
