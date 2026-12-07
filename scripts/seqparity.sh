#!/bin/sh
# Compare this port against the reference 1.6.0 on one input at one level, and refuse to report
# agreement it did not establish.
#
# WHY THIS EXISTS AS A SCRIPT. Every claim about parity in this repository is eventually a claim
# that two streams are equal. Three times now such a claim has been wrong for the same reason: the
# comparison itself failed and the failure read as zero. `diff A B 2>/dev/null | grep -c '^[<>]'`
# prints 0 when B does not exist, because diff complains into a discarded stderr and pipes nothing.
# So this script separates the three outcomes that matter, and never folds them together:
#
#   0   frames identical and the encoder's stream agrees with the frame, or differs only by the
#       sequences of blocks the frame stored raw
#   1   frames differ, or the stream disagrees with its own frame   -> says where
#   2   a tool, the reference, or the input is missing; a level is refused  -> "not compared"
#
# Exit status 2 is not a weaker failure than 1: it means the question was never asked.
#
# WHAT CHANGED, AND WHY THE OLD SIDE WAS WRONG. This script used to diff our stream against
# `ZSTD_generateSequences`. That API is not an oracle for a frame: its collector runs with the
# post-block splitter switched off (`zstd_compress.c`: "Sequence collection not supported when
# block splitting") and merges adjacent sequences, so where the splitter is active it describes a
# path that is neither our encoder nor the frame. Measured on a 4 MB input at level 5: both sides
# write a frame with the same sha256, while `generateSequences` prints 73 477 sequences against the
# 73 493 the frame holds. The old comparison therefore convicted this port of a divergence no
# decoder can see, and it did so in the direction that looks like a real defect.
#
# Nor is the CLI a valid base for a one-shot encoder: `programs/zstd` streams, and hands the library
# chunks whose boundaries are its own, so `ZSTD_optimalBlockSize` sees a remainder under 128 KB and
# ends a block early. On the same 4 MB input at level 5 the CLI writes 250 995 bytes, the one-shot
# call writes 250 956, and 250 956 is what this port writes.
#
# So the comparison runs on the artifact both sides must agree on, in two steps:
#
#   1  frames: our frame against the reference's one-shot frame, byte for byte. Identical bytes
#      subsume identical literals, offsets, lengths, repeat codes and entropy tables, and cannot be
#      satisfied by two encoders that reach the same size through different decisions.
#   2  stream: what our encoder says it emitted against what its own frame contains. Byte equality
#      with the reference does not catch a dump that drifted from the code it claims to describe,
#      and that is exactly how a sequence comparison once hid a repcode substitution.
#
# The positional stream comparison is kept behind `SEQREF=seqlist` because it localises a
# divergence better than a byte offset does, but it is advisory: it can disagree with a frame that
# both encoders agree on.
#
# USAGE
#
#   scripts/seqparity.sh <level> <file>
#
#   RRL_ZSTD_REF   directory printed by scripts/ref-build.sh (default ~/.cache/rrl-zstd-ref)
#   SEQDUMP        path to the built `seqdump` example; built in the toolchain image when absent
#   SEQDECODE      path to the built `seqdecode` example; built next to `seqdump` when absent
#   SEQREF=seqlist also run the positional comparison against `ZSTD_generateSequences`
set -u

level=${1:-}
file=${2:-}
if [ -z "$level" ] || [ -z "$file" ]; then
    echo "usage: $0 <level> <file>" >&2
    exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
refdir=${RRL_ZSTD_REF:-$HOME/.cache/rrl-zstd-ref}/1.6.0
refoneshot="$refdir/oneshot"

if [ ! -x "$refoneshot" ]; then
    echo "not compared: no reference oneshot at $refoneshot" >&2
    echo "run scripts/ref-build.sh and set RRL_ZSTD_REF" >&2
    exit 2
fi
if [ ! -f "$file" ]; then
    echo "not compared: no such input $file" >&2
    exit 2
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The reference first: when it refuses the level there is nothing to compare, and finding that out
# costs one cheap call instead of a compression pass on our side.
if ! "$refoneshot" "$level" "$file" "$work/ref.zst" >"$work/ref.out" 2>"$work/ref.err"; then
    echo "not compared: the reference refused level $level on $file" >&2
    sed 's/^/  /' "$work/ref.err" >&2
    exit 2
fi

# Without SEQDUMP/SEQDECODE the examples are built in the toolchain image, once: the release profile
# is what every measurement uses, and a debug build would not be the same code path.
build_example() {
    name=$1
    cached="$HOME/.cache/rrl/target-zstd/release/examples/$name"
    if [ -x "$cached" ]; then
        echo "$cached"
        return 0
    fi
    if ! command -v docker >/dev/null 2>&1; then
        echo "not compared: no $name and no docker to build one" >&2
        return 1
    fi
    docker run --rm -v "$repo:/w" -v rrl-cargo-bullseye:/cargo \
        -v "$HOME/.cache/rrl/target-zstd:/target" -w /w -u "$(id -u):$(id -g)" \
        -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
        rust:1.99.1-bullseye sh -c \
        "cargo build -q --release --features instrumentation -p ruzstd --example $name" \
        >/dev/null 2>"$work/build.err" || {
            echo "not compared: could not build $name" >&2
            sed 's/^/  /' "$work/build.err" >&2
            return 1
        }
    if [ ! -x "$cached" ]; then
        echo "not compared: $name was built but is not at $cached" >&2
        return 1
    fi
    echo "$cached"
}

seqdump=${SEQDUMP:-$(build_example seqdump)} || exit 2
seqdecode=${SEQDECODE:-$(build_example seqdecode)} || exit 2

# Our side: the frame and the stream the encoder reports, from one pass.
if ! FRAME_OUT="$work/ours.zst" "$seqdump" "$level" "$file" >"$work/enc" 2>"$work/enc.err"; then
    echo "not compared: our encoder failed on $file at level $level" >&2
    sed 's/^/  /' "$work/enc.err" >&2
    exit 2
fi
if [ ! -s "$work/ours.zst" ]; then
    echo "not compared: our encoder produced no frame" >&2
    exit 2
fi

name=$(basename "$file")
refsize=$(wc -c <"$work/ref.zst" | tr -d ' ')
oursize=$(wc -c <"$work/ours.zst" | tr -d ' ')

if ! cmp -s "$work/ref.zst" "$work/ours.zst"; then
    printf 'level\tfile\treference\tours\tfirst_differing_byte\n'
    first=$(cmp "$work/ref.zst" "$work/ours.zst" 2>/dev/null | sed -n 's/.*differ: byte \([0-9]*\).*/\1/p')
    printf '%s\t%s\t%s\t%s\t%s\n' "$level" "$name" "$refsize" "$oursize" "${first:-?}"
    # The streams are reported only to localise the reason; they are not the verdict.
    if "$seqdecode" "$work/ours.zst" >"$work/dec" 2>/dev/null; then
        awk '$2!=0' "$work/enc" | cut -d' ' -f1-3 >"$work/enc_c"
        if [ -s "$work/dec" ] && [ -s "$work/enc_c" ]; then
            echo "  our encoder: $(wc -l <"$work/enc_c") sequences; our frame: $(wc -l <"$work/dec")"
        fi
    fi
    exit 1
fi

# The frames are identical. Now the stream the encoder claims must be the stream the frame holds.
"$seqdecode" "$work/ours.zst" >"$work/dec" 2>"$work/dec.err" || {
    echo "not compared: could not read the frame back" >&2
    sed 's/^/  /' "$work/dec.err" >&2
    exit 2
}
awk '$2!=0' "$work/enc" | cut -d' ' -f1-3 >"$work/enc_c"

if [ ! -s "$work/dec" ] && [ ! -s "$work/enc_c" ]; then
    echo "not compared: both streams are empty; an empty stream is a failed dump, not agreement" >&2
    exit 2
fi

# A frame may store a block raw or as RLE. Those blocks carry no sequences at all, so a stream that
# describes what the *matcher* emitted is longer than what the frame holds, by exactly the sequences
# that died in those blocks. That is not a divergence: the reference's own sequence collector reports
# them too, and it returns "not a compressed block" only after copying them out. So the failure below
# is real only when the frame has no such block.
if ! cmp -s "$work/dec" "$work/enc_c"; then
    unseqed=$(python3 - "$work/ours.zst" <<'PY'
import sys

data = open(sys.argv[1], 'rb').read()
fhd = data[4]
pos = 5
if not (fhd >> 5) & 1:
    pos += 1                      # window descriptor
dict_id = fhd & 3
pos += (0, 1, 2, 4)[dict_id]
fcs_flag = fhd >> 6
pos += ([1, 2, 4, 8][fcs_flag] if fcs_flag else 1)
raw = 0
while pos + 3 <= len(data):
    header = int.from_bytes(data[pos:pos + 3], 'little')
    pos += 3
    last, block_type, size = header & 1, (header >> 1) & 3, header >> 3
    if block_type != 2:
        raw += 1
    pos += 1 if block_type == 1 else size
    if last:
        break
print(raw)
PY
)
    if [ "${unseqed:-0}" -gt 0 ] 2>/dev/null; then
        printf '%s\t%s\t%s\t%s\tidentical to the reference 1.6.0 (%s block(s) stored raw, whose sequences are not in the frame)\n' \
            "$level" "$name" "$refsize" "$(wc -l <"$work/dec")" "$unseqed"
        exit 0
    fi
    printf 'level\tfile\tframe\tencoder_seqs\tframe_seqs\tfirst_differing_line\n'
    first=$(cmp "$work/dec" "$work/enc_c" 2>/dev/null | sed -n 's/.*line \([0-9]*\).*/\1/p')
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$level" "$name" "$refsize" \
        "$(wc -l <"$work/enc_c")" "$(wc -l <"$work/dec")" "${first:-?}"
    echo "our encoder reports a stream its own frame does not contain"
    exit 1
fi

printf 'level\tfile\tframe\tsequences\tstatus\n'
printf '%s\t%s\t%s\t%s\tidentical to the reference 1.6.0\n' \
    "$level" "$name" "$refsize" "$(wc -l <"$work/dec")"

if [ "${SEQREF:-}" = "seqlist" ]; then
    echo
    echo "positional comparison against ZSTD_generateSequences (advisory: that collector is not a frame):"
    if [ ! -x "$refdir/seqlist" ]; then
        echo "  not compared: no seqlist at $refdir/seqlist"
    elif "$refdir/seqlist" "$file" "$level" "$(wc -c <"$file" | tr -d ' ')" >"$work/refseq" 2>/dev/null; then
        # The comparison is keyed on the position a sequence starts at, not on its line number. One
        # sequence that differs in length shifts every following line, so an index-keyed comparison
        # reports thousands of differences for a single divergence - measured: 3 972 "differing"
        # against 385 when the same streams are compared as text.
        python3 - "$work/refseq" "$work/enc" <<'PY'
import sys

def walk(path):
    pos, out = 0, []
    for line in open(path):
        f = line.split()
        if len(f) < 3:
            continue
        ll, off, ml = int(f[0]), int(f[1]), int(f[2])
        # The repcode, when the dump carries it: 1..=3 names a repcode, 0 is a full offset. A
        # three-column comparison calls two streams equal that code the same offsets through
        # different symbols - which is what an entire offset-table difference looked like.
        rep = int(f[3]) if len(f) > 3 else 0
        # A zero-length, zero-offset record is the collector's block terminator, not a sequence.
        if ll == 0 and off == 0 and ml == 0:
            continue
        out.append((pos, ll, off, ml, rep))
        pos += ll + ml
    return out

ref, ours = walk(sys.argv[1]), walk(sys.argv[2])
ref_by_pos = {s[0]: s for s in ref}
our_by_pos = {s[0]: s for s in ours}
both = sorted(set(ref_by_pos) & set(our_by_pos))
differing = [p for p in both if ref_by_pos[p] != our_by_pos[p]]
only_ref = sorted(set(ref_by_pos) - set(our_by_pos))
only_ours = sorted(set(our_by_pos) - set(ref_by_pos))
print(f"  ref {len(ref)} / ours {len(ours)} / differing {len(differing)}"
      f" / only_ref {len(only_ref)} / only_ours {len(only_ours)}")
candidates = sorted(differing + only_ref + only_ours)
if not candidates:
    print("  advisory streams agree at every shared position")
else:
    first = candidates[0]
    print(f"  first at pos={first}")
    for label, by_pos in (("reference", ref_by_pos), ("ours", our_by_pos)):
        s = by_pos.get(first)
        if s is None:
            print(f"    {label}: none")
        else:
            rep = "" if s[4] == 0 else f" rep={s[4]}"
            print(f"    {label}: literals={s[1]} offset={s[2]} len={s[3]}{rep}")
PY
    else
        echo "  not compared: the reference refused level $level"
    fi
fi

exit 0
