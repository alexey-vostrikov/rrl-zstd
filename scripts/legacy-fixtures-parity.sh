#!/bin/sh
# Gate: every legacy fixture must decompress to the registered text, through an oracle.
#
# WHAT IT CHECKS. For every version in the registry table in `README.md`:
#   - the fixture exists, and its size and first four magic bytes match the registry;
#   - the frame sha256 matches the registry;
#   - the oracle decompresses it successfully;
#   - the oracle output has the registered size and sha256, and `cmp` says it is byte-identical
#     to `block.txt`;
#   - `block.txt` itself matches its registered size and sha256.
# It also rejects a frame in the directory that has no registry row. It prints `N из M` and exits
# 0 only when N == M, where M is the number of registry rows, not the number of files that happen
# to be present: deleting a fixture gives `7 из 8`, not a green `7 из 7`.
#
# EXIT 2, NEVER GREEN. An empty run (no fixture files, printed as `0 из 0`), an empty registry, a
# missing `block.txt`, or an oracle path that is not executable all exit 2. A fixture that is
# present but wrong, or a registered fixture that is missing, exits 1.
#
# THE ORACLE. The reference CLI (`zstd -d -c`) reads v0.4-v0.8, but not v0.1-v0.3: upstream's
# legacy stream dispatcher returns `version_unsupported` for 1-3, and the CLI has no one-shot
# path. `scripts/legacy-oneshot.c` uses the same reference libzstd one-shot API and reads all
# eight; the build command is in `docs/legacy-oracle.md` and in the fixture README. Point
# `RRL_LEGACY_ORACLE` at another oracle command if needed.
set -u

cd "$(dirname "$0")/.." || exit 2
fixtures=${RRL_LEGACY_FIXTURES:-ruzstd/tests/fixtures/legacy}
registry=$fixtures/README.md
block=$fixtures/block.txt
oracle=${RRL_LEGACY_ORACLE:-"$HOME/.cache/rrl-zstd-ref/1.6.0-legacy/programs/legacy-oneshot"}

tmp=$(mktemp -d) || exit 2
trap 'rm -rf "$tmp"' EXIT INT TERM

if [ ! -x "$oracle" ]; then
    echo "legacy-fixtures-parity: oracle is not executable: $oracle" >&2
    echo "legacy-fixtures-parity: build it as described in docs/legacy-oracle.md, or set RRL_LEGACY_ORACLE" >&2
    exit 2
fi
if [ ! -f "$registry" ]; then
    echo "legacy-fixtures-parity: no registry at $registry" >&2
    exit 2
fi
if [ ! -f "$block" ]; then
    echo "legacy-fixtures-parity: no expected text at $block" >&2
    exit 2
fi

# The registry's machine-readable line for the expected text.
block_size=$(awk '$1 == "block.txt:" { print $2; exit }' "$registry")
block_sha=$(awk '$1 == "block.txt:" { gsub(/`/, "", $5); print $5; exit }' "$registry")
if [ -z "$block_size" ] || [ ${#block_sha} -ne 64 ]; then
    echo "legacy-fixtures-parity: registry has no usable block.txt size/sha256 line" >&2
    exit 2
fi

# Registry rows, one version each. M comes from here, so a deleted fixture is still counted.
registered=$(awk -F'|' '
    $0 ~ /^[[:space:]]*\|[[:space:]]*v0\./ {
        for (i = 1; i <= NF; i++) {
            gsub(/^[[:space:]`]+/, "", $i)
            gsub(/[[:space:]`]+$/, "", $i)
        }
        if ($2 ~ /^v0\.[0-9]+$/) print $2
    }
' "$registry" | sort -u)
total=$(printf '%s\n' "$registered" | sed '/^$/d' | wc -l | tr -d ' ')
present=$(find "$fixtures" -maxdepth 1 -type f -name 'frame_v??.zst' | wc -l | tr -d ' ')
if [ "$total" -eq 0 ] || [ "$present" -eq 0 ]; then
    echo "legacy-fixtures-parity: 0 из 0 — no fixture was checked; that is a failure, not green" >&2
    exit 2
fi

checked=0
failed=0
for version in $registered; do
    number=${version#v0.}
    frame_number=$(printf '%02d' "$number")
    name=frame_v$frame_number.zst
    frame=$fixtures/$name

    row=$(awk -F'|' -v v="$version" '
        $0 ~ /^[[:space:]]*\|[[:space:]]*v0\./ {
            for (i = 1; i <= NF; i++) {
                gsub(/^[[:space:]`]+/, "", $i)
                gsub(/[[:space:]`]+$/, "", $i)
            }
            if ($2 == v) { print $3, $4, $5, $6, $7; exit }
        }
    ' "$registry")
    if [ -z "$row" ]; then
        echo "$version: no registry row"
        failed=$((failed + 1))
        continue
    fi

    # shellcheck disable=SC2086 # the row is five whitespace-free fields
    set -- $row
    if [ $# -ne 5 ]; then
        echo "$version: registry row does not have six columns"
        failed=$((failed + 1))
        continue
    fi
    magic=$1
    frame_size=$2
    frame_sha=$3
    expected_size=$4
    expected_sha=$5

    if [ ! -f "$frame" ]; then
        echo "$version: FAIL: missing $name"
        failed=$((failed + 1))
        continue
    fi

    actual_size=$(wc -c < "$frame" | tr -d ' ')
    actual_sha=$(sha256sum "$frame" | awk '{ print $1 }')
    reasons=

    [ "$actual_size" = "$frame_size" ] || reasons="$reasons frame-size($actual_size!=$frame_size)"
    [ "$actual_sha" = "$frame_sha" ] || reasons="$reasons frame-sha256"

    # v0.1 stores its magic big-endian; every later version little-endian.
    hex=${magic#0x}
    if [ "$version" = "v0.1" ]; then
        expected_bytes=$(printf '%s\n' "$hex" | sed 's/../& /g' | sed 's/ $//' | tr 'a-f' 'A-F')
    else
        expected_bytes=$(printf '%s\n' "$hex" | sed 's/../& /g' | awk '{ print $4, $3, $2, $1 }' | tr 'a-f' 'A-F')
    fi
    actual_bytes=$(od -An -tx1 -N4 "$frame" | tr -s ' ' | sed 's/^ //; s/ $//' | tr 'a-f' 'A-F')
    [ "$actual_bytes" = "$expected_bytes" ] || reasons="$reasons magic($actual_bytes!=$expected_bytes)"

    out=$tmp/out.$frame_number
    err=$tmp/err.$frame_number
    if ! "$oracle" "$frame" > "$out" 2> "$err"; then
        reasons="$reasons oracle($(tr '\n' ' ' < "$err"))"
    else
        out_size=$(wc -c < "$out" | tr -d ' ')
        out_sha=$(sha256sum "$out" | awk '{ print $1 }')
        [ "$out_size" = "$expected_size" ] || reasons="$reasons output-size($out_size!=$expected_size)"
        [ "$out_sha" = "$expected_sha" ] || reasons="$reasons output-sha256"
        cmp -s "$out" "$block" || reasons="$reasons cmp-block.txt"
    fi
    actual_block_size=$(wc -c < "$block" | tr -d ' ')
    actual_block_sha=$(sha256sum "$block" | awk '{ print $1 }')
    [ "$actual_block_size" = "$block_size" ] || reasons="$reasons block.txt-size"
    [ "$actual_block_sha" = "$block_sha" ] || reasons="$reasons block.txt-sha256"

    if [ -z "$reasons" ]; then
        echo "$version: $frame_size B -> $expected_size B, magic $magic, ok"
        checked=$((checked + 1))
    else
        echo "$version: FAIL:$reasons"
        failed=$((failed + 1))
    fi
done

# A fixture without a registry row is not silently ignored.
for frame in "$fixtures"/frame_v??.zst; do
    [ -f "$frame" ] || continue
    version=v0.$(basename "$frame" | sed 's/^frame_v//; s/\.zst$//; s/^0*//')
    if ! printf '%s\n' "$registered" | grep -qxF "$version"; then
        echo "$version: FAIL: $(basename "$frame") is not in the registry"
        failed=$((failed + 1))
    fi
done

printf 'legacy-fixtures-parity: %d из %d\n' "$checked" "$total"
if [ "$checked" -ne "$total" ] || [ "$failed" -ne 0 ]; then
    exit 1
fi
exit 0
