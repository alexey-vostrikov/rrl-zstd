#!/usr/bin/env bash
# Measure mutation scores for every source file of the crate, one file at a time, four shards each.
#
# THIS IS NOT A CI TOOL. A large file takes ~80 minutes across four shards and the whole queue is
# hours; it exists to pay down mutation debt by hand. The CI-facing metric is scripts/metrics.sh.
#
# Usage:
#   scripts/mutqueue.sh                    # pick up where it left off
#   STATE=/tmp/somewhere scripts/mutqueue.sh
#
# Environment: STATE (markers, logs, results.tsv), IMAGE, CARGO_VOLUME, SHARDS, SNAPSHOT.
#
# Why a queue on disk and not one command: `cargo-mutants` has no resume. A crate-wide run that
# dies at hour nine starts again from zero, while a file is minutes to an hour. The markers in
# $STATE are the only memory that survives a restart.
#
# Each result line records the commit it measured, because the shards are created with
# `git worktree add --detach`: the numbers describe the tree at launch, not at reading.
#
# The per-file work is delegated to mutshard.sh, which owns the two requirements that took a
# failure each to find: a private build directory per shard (a shared one serialises on its lock and
# the report comes back as timeouts) and a private worktree (`mutants.out/lock.json` lives in the
# tree, so four shards in one checkout block on it and measure nothing).
set -uo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
STATE=${STATE:-$HOME/.cache/rrl/mut-state}
. "$REPO/scripts/image.sh"
ensure_image
CARGO_VOLUME=${CARGO_VOLUME:-rrl-cargo-bullseye}
SHARDS=${SHARDS:-4}
SHARD_SCRIPT=$(cd "$(dirname "$0")" && pwd)/mutshard.sh
export IMAGE CARGO_VOLUME

# The commit the whole queue measures, pinned once at launch.
#
# Why not just let each file measure HEAD: work continues while the queue runs - tests are added,
# tests are committed - and then files measured before the last commit would be measured again, and
# again, and the queue would never finish. A measurement describes one tree or it describes
# nothing; this is the same reasoning that made an earlier run invalid when it mixed two snapshots.
#
# The trade-off is stated rather than hidden: tests committed after the snapshot do not count as
# caught in these numbers, so a later improvement is shown by re-measuring the file that improved.
SNAPSHOT=${SNAPSHOT:-$(git -C "$REPO" rev-parse --short HEAD)}
export SNAPSHOT

mkdir -p "$STATE/done" "$STATE/logs" "$STATE/tries"

# Site counts come from the same detached snapshot the shards measure. Listing from `$REPO`
# instead let a queue that ran for hours pair new HEAD line numbers with an older worktree.
QUEUE_WT="$HOME/.cache/rrl/wt-queue-list"
git -C "$REPO" worktree remove --force "$QUEUE_WT" >/dev/null 2>&1
if ! git -C "$REPO" worktree add --detach "$QUEUE_WT" "$SNAPSHOT" >/dev/null 2>&1; then
  printf 'ERROR: cannot create queue worktree %s at %s\n' "$QUEUE_WT" "$SNAPSHOT" >&2
  exit 1
fi

# Files measured first, in the order they were worth measuring: the biggest and the least covered.
# Everything else under ruzstd/src is appended by `queue()` below, unless it is in LISTED.
LISTED='match_generator\.rs$|deflate/mod\.rs$|inflate/mod\.rs$|inflate/tables\.rs$|lz4/mod\.rs$|lzma\.rs$|huff0_encoder\.rs$|fse_encoder\.rs$|sequence_section_decoder\.rs$|blocks/compressed\.rs$|huff0_decoder\.rs$|block_decoder\.rs$|frame_decoder\.rs$|decode_buffer\.rs$|fse_decoder\.rs$|sequence_execution\.rs$|decoding/frame\.rs$|frame_compressor\.rs$|frame_header\.rs$|dictionary/mod\.rs$|dictionary/cover\.rs$|dictionary/reservoir\.rs$|blocks/literals_section\.rs$|blocks/sequence_section\.rs$|literals_section_decoder\.rs$|cli/args\.rs$|cli/main\.rs$|parameters\.rs$|ldm\.rs$|cli/bench\.rs$|decoding/legacy\.rs$'

queue() {
  # Order by what yields the most new information per hour, not by size alone.
  #
  # ALREADY MEASURED AND VALID — not in the printf list and excluded from the `find` below, so this
  # run does not spend hours re-confirming them: `deflate/mod.rs` (759 sites, 0.782),
  # `lzma.rs` (38, 0.421), the entropy layer (`huff0_encoder` 514, `fse_encoder` 391,
  # `huff0_decoder` 156, `fse_decoder` 136, `fse/mod.rs` 37, `huff0/mod.rs` 21) and `cli/args.rs` +
  # `cli/main.rs` (840, 0.940). Their numbers are in `docs/mutation-baseline.md` with the snapshot.
  #
  # NEXT are the files with no measurement at all, largest first: compressed 642, parameters 355,
  # frame_compressor 354, ldm 306, lz4 286+266, frame_decoder 228, inflate 208, sequence section
  # decoder 181, bench 175, inflate/tables 155.
  #
  # LAST are the two whose numbers went stale because the code changed after the run: `legacy.rs`
  # (750 sites, 2.6 refactored it) and `match_generator.rs` (4214 sites — a third of the crate,
  # 16 hours, refactored by 2.6 and given nine digest tests by 2.3). Putting them at the end means
  # the first day produces numbers for everything else before the one long re-run starts.
  printf '%s\n' \
    ruzstd/src/encoding/blocks/compressed.rs \
    ruzstd/src/encoding/parameters.rs \
    ruzstd/src/encoding/frame_compressor.rs \
    ruzstd/src/encoding/ldm.rs \
    ruzstd/src/encoding/lz4/mod.rs \
    ruzstd/src/decoding/lz4/mod.rs \
    ruzstd/src/decoding/frame_decoder.rs \
    ruzstd/src/decoding/inflate/mod.rs \
    ruzstd/src/decoding/sequence_section_decoder.rs \
    ruzstd/src/cli/bench.rs \
    ruzstd/src/decoding/inflate/tables.rs \
    ruzstd/src/decoding/block_decoder.rs \
    ruzstd/src/decoding/decode_buffer.rs \
    ruzstd/src/decoding/sequence_execution.rs \
    ruzstd/src/decoding/frame.rs \
    ruzstd/src/encoding/frame_header.rs \
    ruzstd/src/dictionary/mod.rs \
    ruzstd/src/dictionary/cover.rs \
    ruzstd/src/dictionary/reservoir.rs \
    ruzstd/src/blocks/literals_section.rs \
    ruzstd/src/blocks/sequence_section.rs \
    ruzstd/src/decoding/literals_section_decoder.rs
  ( cd "$REPO" && find ruzstd/src -name '*.rs' | sort ) | grep -v -E "$LISTED"
  printf '%s\n' \
    ruzstd/src/decoding/legacy.rs \
    ruzstd/src/encoding/match_generator.rs
}

# Files with no mutation sites at all: `mod.rs` re-exports, `lib.rs`, the std I/O shim.
#
# This check has to be fail-fast. An earlier version named the container `mutlist-$$` - one name
# for every call - and `--rm` did not always finish before the next call, so docker refused to
# start and printed nothing. The check read "no output" as "no sites" and skipped all 55 files in a
# minute, marking each one done, and exited 0. A measurement tool that silently skips its subject
# is worse than one that stops: a failure to run `--list` now aborts the queue.
site_count() {
  local out config_opt=""
  # The CLI files are measured with `.cargo/mutants-cli.toml` (see its header): the listing itself
  # finds their sites either way, but the queue must not pair a cli file with the library surface.
  case "$1" in
    ruzstd/src/cli/*|ruzstd/src/cli.rs) config_opt="--config .cargo/mutants-cli.toml" ;;
    ruzstd/src/io_nostd.rs) config_opt="--config .cargo/mutants-nostd.toml" ;;
  esac
  out=$(docker run --rm \
        -v "$QUEUE_WT:/w" -v "$CARGO_VOLUME:/cargo" \
        -w /w -u 1000:1000 -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TERM_COLOR=never \
        -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
        "$IMAGE" sh -c "cd /w && cargo mutants $config_opt --list --file $1; echo __EXIT=\$?" 2>&1)
  case "$out" in
    *__EXIT=0*) ;;
    *)
      printf 'ERROR: could not list mutants for %s\n%s\n' "$1" "$out" >&2
      return 1
      ;;
  esac
  # The `__EXIT=0` line itself is counted, so the caller subtracts one.
  printf '%s\n' "$out" | grep -c .
}

has_mutants() {
  local n
  n=$(site_count "$1") || return 2
  n=$((n - 1))
  [ "$n" -gt 0 ]
}

for file in $(queue); do
  key=$(printf '%s' "$file" | tr '/' '_')
  [ -f "$STATE/done/$key" ] && continue

  # No mutation sites: nothing to measure, and the file must not be retried. A failure to determine
  # the count aborts the whole queue rather than being read as "no sites".
  #
  # `$?` is captured explicitly: right after `if ! cmd`, `$?` is the status of the negation, not of
  # `cmd`, and reading it there would turn every failure into "no sites" - the bug this whole block
  # exists to prevent.
  has_mutants "$file"; sites=$?
  if [ "$sites" -eq 2 ]; then
    printf '%s\t%s\tLISTING-ERROR\n' "$SNAPSHOT" "$file" >> "$STATE/results.tsv"
    printf 'stopping: could not list mutants for %s\n' "$file" >&2
    exit 1
  fi
  if [ "$sites" -ne 0 ]; then
    printf '%s\t%s\tSKIPPED-NO-SITES\n' "$SNAPSHOT" "$file" >> "$STATE/results.tsv"
    : > "$STATE/done/$key"
    printf '%s %s -> no mutation sites, skipped\n' "$SNAPSHOT" "$file"
    continue
  fi

  # Keep the WHOLE output of mutshard, not just the last line: when `cargo run -p xtask`
  # failed on decoding/decode_buffer.rs, `2>&1 | tail -1` kept only the generic "got 0" line and
  # threw away the error that explained it. Every run gets a log; a non-zero exit puts the log
  # path in results.tsv so the failure is diagnosable without re-running.
  shard_log="$STATE/logs/queue_$key.log"
  "$SHARD_SCRIPT" "$file" "$SHARDS" >"$shard_log" 2>&1
  shard_rc=$?
  out=$(tail -n 1 "$shard_log")
  if [ "$shard_rc" -ne 0 ] || [ -z "$out" ]; then
    [ -n "$out" ] || out="ERROR empty output"
    printf '%s\t%s\tERROR rc=%s log=logs/queue_%s.log: %s\n' \
      "$SNAPSHOT" "$file" "$shard_rc" "$key" "$out" >> "$STATE/results.tsv"
  else
    printf '%s\t%s\t%s\n' "$SNAPSHOT" "$file" "$out" >> "$STATE/results.tsv"
  fi
  # A shard run that produced no summary is retried, but only twice: a file that keeps failing has
  # to be recorded as failed and left behind, or the queue never converges - the same mistake as the
  # moving-HEAD rule, one layer down.
  case "$out" in
    *caught=*)
      : > "$STATE/done/$key"
      ;;
    *)
      tries_file="$STATE/tries/$key"
      tries=$(cat "$tries_file" 2>/dev/null || echo 0)
      tries=$((tries + 1))
      printf '%s' "$tries" > "$tries_file"
      if [ "$tries" -ge 2 ]; then
        printf '%s\t%s\tFAILED-AFTER-%s-TRIES\n' "$SNAPSHOT" "$file" "$tries" >> "$STATE/results.tsv"
        : > "$STATE/done/$key"
      fi
      ;;
  esac
  printf '%s %s -> %s\n' "$SNAPSHOT" "$file" "$out"
done
printf 'QUEUE-DONE %s\n' "$SNAPSHOT" >> "$STATE/results.tsv"
