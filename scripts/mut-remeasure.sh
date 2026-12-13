#!/usr/bin/env bash
# Re-measure the files that ZSTD-2.6 refactored, on a snapshot taken AFTER it.
#
# Why this exists: the crate-wide queue runs for many hours against one fixed snapshot, while work
# on the repository continues. `queue()` in `scripts/mutqueue.sh` marks a file `done` by name, so a
# second run with the same STATE silently skips it and the stale numbers stay. This script uses its
# own STATE directory, so every listed file is measured again, and it fails loudly when a path no
# longer exists instead of skipping it.
#
# Usage:
#   scripts/mut-remeasure.sh                 # measure the 15 files 2.6 touched, at HEAD
#   SNAPSHOT=<commit> scripts/mut-remeasure.sh
#   SHARDS=2 scripts/mut-remeasure.sh
#
# The list is the measured intersection of "files 2.6 changed" and "files with mutation sites":
#   git diff --name-only 5b71068..a7f40cb -- ruzstd/src
#   joined with .work/zstd2base/sites-all.txt
#
# Stop the crate-wide queue first. Two shard sets at once compete for the disk and the CPU, and the
# extra load turns honest mutants into `timeout` verdicts — measured, not assumed.
set -u

REPO=$(cd "$(dirname "$0")/.." && pwd)
STATE=${STATE:-$HOME/.cache/rrl/mut-state-remeasure}
SHARDS=${SHARDS:-4}
SNAPSHOT=${SNAPSHOT:-$(git -C "$REPO" rev-parse --short HEAD)}
SHARD_SCRIPT="$REPO/scripts/mutshard.sh"

FILES=(
    ruzstd/src/encoding/match_generator.rs
    ruzstd/src/fse/fse_encoder.rs
    ruzstd/src/decoding/legacy.rs
    ruzstd/src/cli/main.rs
    ruzstd/src/encoding/parameters.rs
    ruzstd/src/huff0/huff0_decoder.rs
    ruzstd/src/fse/fse_decoder.rs
    ruzstd/src/encoding/lz4/mod.rs
    ruzstd/src/cli/args.rs
    ruzstd/src/decoding/lz4/mod.rs
    ruzstd/src/decoding/frame_decoder.rs
    ruzstd/src/encoding/opt.rs
    ruzstd/src/decoding/errors.rs
    ruzstd/src/fse/mod.rs
    ruzstd/src/common/mod.rs
)

# Fail fast: a path that moved is a defect in this list, not a file to skip.
missing=0
for f in "${FILES[@]}"; do
    if [ ! -f "$REPO/$f" ]; then
        printf 're-measure: no such file: %s\n' "$f" >&2
        missing=$((missing + 1))
    fi
done
if [ "$missing" -ne 0 ]; then
    printf 're-measure: %s path(s) moved; update the list before measuring\n' "$missing" >&2
    exit 2
fi

# Two shard sets at once spoil both runs. Check, do not hope.
live=$(docker ps --format '{{.Names}}' 2>/dev/null | grep -c 'mutshard')
if [ "$live" -ne 0 ]; then
    printf 're-measure: %s shard container(s) are running; stop them first\n' "$live" >&2
    exit 2
fi

mkdir -p "$STATE/done" "$STATE/logs" "$STATE/tries"
printf 're-measure: snapshot %s, %s files, %s shards, state %s\n' \
    "$SNAPSHOT" "${#FILES[@]}" "$SHARDS" "$STATE"

for f in "${FILES[@]}"; do
    key=$(printf '%s' "$f" | tr '/' '_')
    if [ -f "$STATE/done/$key" ]; then
        printf '  %s: already measured\n' "$f"
        continue
    fi
    printf '  %s: measuring...\n' "$f"
    out=$(SNAPSHOT="$SNAPSHOT" SHARDS="$SHARDS" STATE="$STATE" \
          "$SHARD_SCRIPT" "$f" "$SHARDS" 2>&1 | tail -1)
    printf '%s\t%s\t%s\n' "$SNAPSHOT" "$f" "$out" >> "$STATE/results.tsv"
    case "$out" in
        *caught=*) : > "$STATE/done/$key" ;;
        *) printf '  %s: FAILED (%s)\n' "$f" "$out" >&2 ;;
    esac
done

printf 're-measure: done; results in %s/results.tsv\n' "$STATE"
