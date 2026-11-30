#!/usr/bin/env bash
# Run cargo-mutants sharded by SOURCE LINE RANGE, over separate worktrees.
#
# THIS IS NOT A CI TOOL. A single large file takes ~80 minutes across four shards, so this is for
# paying down mutation debt by hand, not for a pipeline. The CI-facing metric is scripts/metrics.sh
# (coverage, CRAP, duplication); this script answers a different question - do the tests tell right
# from wrong.
#
# Usage:
#   scripts/mutshard.sh <path/inside/repo> [shards]     # default 4 shards
#
# Environment: STATE (markers and logs), IMAGE, CARGO_VOLUME, SNAPSHOT, TIMEOUT, IO_SHARE_PCT,
# IO_DEVICE, IO_LIMIT.
#
# ---------------------------------------------------------------------------------------------
# WHY THE RUN IS THROTTLED, AND WHY `ionice` IS NOT HOW
#
# The run copies the build directory once per mutant (`copy_target = true`), so it writes hundreds
# of megabytes of SMALL files per shard. Unthrottled it competes with everything else on the machine
# at equal weight, and a loaded host is exactly what turns honest mutants into `timeout` verdicts.
#
# `ionice` does nothing here: the root filesystem sits on an NVMe whose scheduler is `[none]`, and
# `none` ignores ioprio. The limit applied below is cgroup v2 `io.max`, which sits below the
# scheduler and does take effect.
#
# The ceiling was measured on this machine with `oflag=direct` (bypassing the page cache):
#   sequential write 3.0 GB/s, sequential read 3.2 GB/s, 4 KiB writes 288 MB/s (~73 700 IOPS).
# `IO_SHARE_PCT` is a share of THAT, and it is the share of the whole run, not of one shard: the
# cgroup limit is per container, so four shards at 40 % each would ask for 160 % of the disk and
# throttle nothing. The per-shard numbers are derived by dividing.
#
# BOTH limits are needed. `wbps` alone does not bind: measured with only `--device-write-bps
# 1200mb`, 4 KiB writes still ran at 275 MB/s against 288 unthrottled, because the run never
# reaches the byte ceiling. `wiops` is the one that actually limits a run of small files.
#
# The device must be the one the FILESYSTEM sits on, not the physical disk under it: a limit on
# `/dev/nvme0n1` while the root is an LVM volume on that disk is accepted by docker and silently
# does nothing. It is resolved below with `findmnt`, and a device that cannot be resolved is fatal
# rather than silently unthrottled - a run that claims to be limited and is not is worse than one
# that says it is not. Set `IO_LIMIT=0` to opt out on purpose.
# ---------------------------------------------------------------------------------------------
#
# Two things had to be separate, both learned the hard way:
#
# - the BUILD CACHE: one process with `-j 4` and a copied target directory produced 68 mutants an
#   hour on this crate instead of the ~480 four independent workers give. `-j 4` in one container
#   is not a substitute either: on `frame_header.rs` it turned 12 of 24 mutants into timeouts that
#   four separate shards catch in seconds.
# - the OUTPUT DIRECTORY: `mutants.out/lock.json` lives in the tree, so four shards started in one
#   checkout all block on it with "Waiting for lock ... Resource temporarily unavailable" and
#   nothing runs. Each shard therefore gets its own `git worktree`.
#
# ---------------------------------------------------------------------------------------------
# WHY SHARDING IS DONE BY LINE RANGE AND NOT BY `--shard`
#
# Both sharding modes of cargo-mutants 27.1.0 divide mutants wrongly on this crate, and both fail
# in a way that looks like success:
#
# - `--sharding slice` (the default) gives different shard indices the SAME mutants when the site
#   count divides evenly by the shard count. On a file with 728 sites, `--shard 0/4 --list` and
#   `--shard 2/4 --list` returned byte-identical lists, and the summary added half the file up
#   twice - landing on exactly 728, the site count, which is why it read as correct.
# - `--sharding round-robin` does not duplicate across shards but runs the same set twice INSIDE a
#   shard: one shard's log held its 21 mutants twice, with different timings, and reported
#   "182 mutants tested". 728 sites came back as 93 unique survivors instead of 170.
#
# Verified after the change: `frame_header.rs` with 24 sites gave 7+5+6+6 = 24, zero overlap, zero
# loss. So the split below is by line, and each shard gets `--re` with the exact line numbers it
# owns.
#
# The filter is anchored on `.rs`: `--re '\.rs:(35|48):'`, and both boundaries matter:
#
# - without the leading `\.rs:` the line number also matches a COLUMN number: `:50:` is a substring
#   of `:636:50:`, so the shard that owns line 50 also pulled in every mutant whose column is 50.
#   On `match_generator.rs` that inflated the four shards to 249+178+176+176 = 779 for 711 sites,
#   and the extra mutants would have been counted twice.
# - without the trailing `:` the line number matches a prefix: `:15` hits `:154:`.
#
# Both were found by measuring, not by reading. The guard at the end of this script compares the
# measured total against the listed site count for the same reason.
# ---------------------------------------------------------------------------------------------
set -uo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
STATE=${STATE:-$HOME/.cache/rrl/mut-state}
IMAGE=${IMAGE:-rrl-zstd-toolchain:1.99.3}
CARGO_VOLUME=${CARGO_VOLUME:-rrl-cargo-bullseye}
FILE=${1:?usage: mutshard.sh <file> [shards]}
SHARDS=${2:-4}
# The commit the shards measure. Defaults to HEAD, but the queue pins it at launch so that a
# measurement describes one tree: the worktrees are created with `git worktree add --detach`, and
# a moving HEAD would put different shards on different commits without saying so.
SNAPSHOT=${SNAPSHOT:-HEAD}
# Explicit mutant timeout. The automatic one is 10x the baseline (192 s here) and every mutant that
# makes a search loop diverge burns three minutes of a four-worker run; the suite itself is 20 s,
# so 60 s is generous for a correct-but-slow mutant and cheap for a hang.
TIMEOUT=${TIMEOUT:-60}
mkdir -p "$STATE/logs"

# I/O and CPU share. The percentages are per RUN, split across shards below; see the header.
DISK_WRITE_MB=${DISK_WRITE_MB:-3000}   # measured ceiling, MiB/s
DISK_IOPS=${DISK_IOPS:-73700}          # measured ceiling, 4 KiB writes
IO_SHARE_PCT=${IO_SHARE_PCT:-40}
IO_DEVICE=${IO_DEVICE:-$(findmnt -no SOURCE --target "$REPO" 2>/dev/null)}
IO_FLAGS=()
if [ "${IO_LIMIT:-1}" != 0 ]; then
  if [ -z "$IO_DEVICE" ] || [ ! -b "$IO_DEVICE" ]; then
    printf 'ERROR: cannot resolve the block device backing %s (%s).\n' "$REPO" "${IO_DEVICE:-empty}" >&2
    printf '       Set IO_DEVICE=/dev/... or IO_LIMIT=0 to run unthrottled on purpose.\n' >&2
    exit 2
  fi
  shard_bps=${IO_WRITE_BPS:-$((DISK_WRITE_MB * IO_SHARE_PCT / 100 / SHARDS))}
  shard_iops=${IO_WRITE_IOPS:-$((DISK_IOPS * IO_SHARE_PCT / 100 / SHARDS))}
  IO_FLAGS=(--device-write-bps "$IO_DEVICE:${shard_bps}mb"
            --device-write-iops "$IO_DEVICE:$shard_iops")
fi
CPU_SHARES=${CPU_SHARES:-512}
NICE_LEVEL=${NICE_LEVEL:-10}

tag=$(printf '%s' "$FILE" | tr '/' '_')

run_in_container() {   # run_in_container <name> <workdir> <target-dir> <shell command>
  local name=$1 wd=$2 tgt=$3 cmd=$4
  docker run --rm --name "$name" \
    --memory=6g --memory-swap=6g --cpus=4 --cpu-shares="$CPU_SHARES" \
    "${IO_FLAGS[@]}" \
    -v "$wd:/w" -v "$CARGO_VOLUME:/cargo" -v "$tgt:/target" \
    -w /w -u 1000:1000 \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target -e CARGO_TERM_COLOR=never \
    -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_BUILD_JOBS=2 -e RUST_TEST_THREADS=2 \
    -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    "$IMAGE" nice -n "$NICE_LEVEL" sh -c "$cmd"
}

# 1. List the mutants once, up front, and DEDUPLICATE. A failure here is fatal: sharding a list we
#    could not read would divide nothing and report every shard as clean.
#
#    The deduplication is not defensive - it is required by this crate. `ruzstd/src/lib.rs` declares
#    `mod huff0` and `mod fse` TWICE, under complementary `cfg`:
#
#        #[cfg(feature = "fuzz_exports")]          pub mod fse;
#        #[cfg(not(feature = "fuzz_exports"))]     pub(crate) mod fse;
#
#    cargo-mutants does not evaluate `cfg` when it walks the module tree, so it visits each of those
#    files twice and lists every mutant twice. Measured: `huff0_encoder.rs` lists 728 lines that are
#    364 unique mutants repeated exactly once; `fse_encoder.rs` 754 / 377. Every other file in the
#    crate lists clean, because no other module is declared twice.
#
#    This one fact explains a whole afternoon of wrong conclusions, so it is worth writing down: the
#    doubled list was mistaken for broken sharding. With a doubled list `[A; A]`, `--sharding slice`
#    into four contiguous chunks gives chunk 0 = A[0:182] and chunk 2 = A[364:546] = A[0:182], and
#    `round-robin` gives every shard the same set twice whenever the half-length divides by the
#    shard count (364 = 4 x 91). Both "defects" were this duplication, not the shard modes.
LIST_RAW=$(run_in_container "mutlist-$$" "$REPO" "$HOME/.cache/rrl/mutcache-0/target" \
        "cd /w && cargo mutants --list --file $FILE" 2>&1)
if ! grep -q '\.rs:[0-9]' <<<"$LIST_RAW"; then
  printf 'ERROR: could not list mutants for %s\n%s\n' "$FILE" "$LIST_RAW" >&2
  exit 1
fi
LIST=$(printf '%s\n' "$LIST_RAW" | grep '\.rs:[0-9]' | sed 's/[[:space:]]*$//' | sort -u)
SITES=$(printf '%s\n' "$LIST" | grep -c '\.rs:[0-9]')
LISTED=$(printf '%s\n' "$LIST_RAW" | grep -c '\.rs:[0-9]')
[ "$LISTED" -eq "$SITES" ] && DUP=1 || DUP=$((LISTED / SITES))
printf 'sites: %s unique (%s listed, x%s from the doubled module tree)\n' "$SITES" "$LISTED" "$DUP"

# 2. Split the LINE NUMBERS into even groups, never breaking a line across groups: two mutants on
#    one line must be measured by the same shard, or the regex filters would both match them.
#
#    The awk pass counts mutants per line, then walks the sorted lines accumulating until it passes
#    the next threshold. Groups come out even by mutant count, not by line count, which matters:
#    one line can carry five mutants while twenty others carry one each.
readarray -t SHARD_RES <<<"$(printf '%s\n' "$LIST" | awk -F: -v k="$SHARDS" '
  NF >= 3 && $2 ~ /^[0-9]+$/ { n[$2]++; total++ }
  END {
    if (total == 0) { print "0:-"; exit 0 }
    m = 0; for (l in n) { m++; lines[m] = l }
    for (i = 1; i < m; i++) for (j = i + 1; j <= m; j++)
      if (lines[j] + 0 < lines[i] + 0) { t = lines[i]; lines[i] = lines[j]; lines[j] = t }
    per = total / k
    s = 1; acc = 0
    for (i = 1; i <= m; i++) {
      # cnt[s], not a single counter: a shared counter left the second and later groups starting
      # with an empty alternative, `(|49|66|...)`, which is a regex that matches everything.
      regex[s] = (cnt[s]++ ? regex[s] "|" : "") lines[i]
      acc += n[lines[i]]
      while (acc >= per * s && s < k) { s++ }
    }
    for (i = 1; i <= k; i++) print i - 1 ":" (regex[i] == "" ? "-" : "(" regex[i] ")")
  }')"

# 3. Pre-flight: verify the split before spending an hour. Each shard's own `--list` with its filter
#    must find exactly the mutants assigned to it, and the four counts must sum to the total. This
#    is cheap (a source parse, no build) and it is the check that would have caught both the column
#    collision and the off-by-prefix match before either cost a run.
PREFLIGHT=0
for entry in "${SHARD_RES[@]}"; do
  i=${entry%%:*}; rx=${entry#*:}
  [ "$rx" = "-" ] && continue
  n=$(run_in_container "mutcheck-$i-$$" "$REPO" "$HOME/.cache/rrl/mutcache-0/target" \
        "cd /w && cargo mutants --list --file $FILE --re '\\.rs:$rx:' 2>/dev/null" 2>&1 \
        | grep '\.rs:[0-9]' | sed 's/[[:space:]]*$//' | sort -u | grep -c '\.rs:[0-9]')
  PREFLIGHT=$((PREFLIGHT + n))
done
if [ "$PREFLIGHT" -ne "$SITES" ]; then
  printf 'ERROR: pre-flight found %s mutants across shards, the file lists %s\n' "$PREFLIGHT" "$SITES" >&2
  printf '       refusing to run: a split that does not add up measures some mutants twice\n' >&2
  exit 1
fi
printf 'pre-flight: %s mutants split over %s shards, sums to the site count\n' "$PREFLIGHT" "$SHARDS"

pids=(); idx=()
for entry in "${SHARD_RES[@]}"; do
  i=${entry%%:*}; rx=${entry#*:}
  if [ "$rx" = "-" ]; then
    printf 'shard %s: no mutants assigned\n' "$i"
    continue
  fi
  wt="$HOME/.cache/rrl/wt-shard$i"
  git -C "$REPO" worktree remove --force "$wt" >/dev/null 2>&1
  git -C "$REPO" worktree add --detach "$wt" "$SNAPSHOT" >/dev/null 2>&1
  rm -rf "$wt/mutants.out"
  cache="$HOME/.cache/rrl/mutcache-$i/target"
  mkdir -p "$cache"
  log="$STATE/logs/shard${i}_$tag.log"
  run_in_container "mutshard-$i-$$" "$wt" "$cache" \
    "cd /w && cargo mutants --file $FILE -j 1 --re '\\.rs:$rx:' --timeout $TIMEOUT" \
    > "$log" 2>&1 &
  pids+=($!); idx+=("$i")
done

for p in "${pids[@]}"; do wait "$p"; done

total_c=0; total_m=0; total_t=0; total_u=0; any=0
for i in "${idx[@]}"; do
  log="$STATE/logs/shard${i}_$tag.log"
  line=$(grep -E '^[0-9]+ mutants tested' "$log" | tail -1)
  printf 'shard %s: %s\n' "$i" "${line:-НЕТ ИТОГА}"
  # Keep the per-mutant record before the next file overwrites the worktree. The log only itemises
  # failures, so `outcomes.json` is the only place a later question about one mutant can be answered.
  if [ -d "$HOME/.cache/rrl/wt-shard$i/mutants.out" ]; then
    mkdir -p "$STATE/out/$tag/shard$i"
    cp -f "$HOME/.cache/rrl/wt-shard$i/mutants.out"/{caught,missed,timeout,unviable}.txt \
          "$HOME/.cache/rrl/wt-shard$i/mutants.out/outcomes.json" \
          "$STATE/out/$tag/shard$i/" 2>/dev/null
  fi
  [ -z "$line" ] && continue
  any=1
  # Parse by label, not by position: the labels are not always in the same order (shard 0 puts
  # `missed` first, the others put `caught` first), and `timeouts` is plural only when it follows
  # `unviable`. A positional parse silently reported zero for the whole run.
  c=$(grep -oE '[0-9]+ caught' <<<"$line" | grep -oE '[0-9]+');   c=${c:-0}
  m=$(grep -oE '[0-9]+ missed' <<<"$line" | grep -oE '[0-9]+');   m=${m:-0}
  t=$(grep -oE '[0-9]+ timeouts?' <<<"$line" | grep -oE '[0-9]+'); t=${t:-0}
  u=$(grep -oE '[0-9]+ unviable' <<<"$line" | grep -oE '[0-9]+'); u=${u:-0}
  total_c=$((total_c + c)); total_m=$((total_m + m)); total_t=$((total_t + t)); total_u=$((total_u + u))
done

# Zero shards with a result is a failure of the run, not a clean file.
#
# results.tsv is written by the QUEUE, not here: the queue is the only place that knows the
# snapshot, and two writers gave every first file two rows, one of them without a commit. This
# script prints; the caller records.
if [ "$any" = 0 ]; then
  printf '%s\tERROR нет ни одного итога\n' "$FILE"
  exit 1
fi

# The summary counts RUNS, not mutants, and for a module declared twice a run is doubled. So for
# those files the summary's numbers are `DUP` times the truth for every category.
#
# Failures are itemised in the log, so `missed` and `timeout` can be counted directly and exactly;
# `caught` is then what remains of the site count. This is not an estimate: on five of the six
# affected files the halved summary and this derivation agree to the mutant, and the one file where
# they differ (`huff0_decoder`, 271 caught is odd) differs by exactly one mutant that is caught in
# one configuration and missed in the other - which the derivation records as missed, the honest
# answer, since the tests only pin the behaviour in one of the two builds.
TESTED=$((total_c + total_m + total_t + total_u))
if [ "$DUP" -gt 1 ]; then
  tmp=/tmp/uniq_fail_$$.txt
  cat "$STATE"/logs/shard*_"$tag".log 2>/dev/null \
    | grep -E '^(MISSED|TIMEOUT)[[:space:]]+.*\.rs:[0-9]' \
    | sed -E 's/[[:space:]]+in [0-9]+s build.*$//' | sort -u > "$tmp"
  u_m=$(grep -c '^MISSED' "$tmp"); u_t=$(grep -c '^TIMEOUT' "$tmp")
  rm -f "$tmp"
  u_u=$((total_u / DUP))
  u_c=$((SITES - u_m - u_t - u_u))
  printf 'unique: caught=%s missed=%s timeout=%s unviable=%s of %s sites\n' "$u_c" "$u_m" "$u_t" "$u_u" "$SITES"
  total_c=$u_c; total_m=$u_m; total_t=$u_t; total_u=$u_u
else
  [ "$TESTED" -eq "$SITES" ] || printf 'ВНИМАНИЕ: измерено %s из %s сайтов\n' "$TESTED" "$SITES" >&2
fi
if [ $((total_c + total_m + total_t + total_u)) -ne "$SITES" ]; then
  printf 'ВНИМАНИЕ: сумма по категориям не равна числу сайтов\n' >&2
fi

printf '%s\tcaught=%s missed=%s timeout=%s unviable=%s score=%s sites=%s\n' \
  "$FILE" "$total_c" "$total_m" "$total_t" "$total_u" \
  "$(awk -v c="$total_c" -v m="$total_m" -v t="$total_t" 'BEGIN{ if (c+m+t==0) print "n/a"; else printf "%.3f", c/(c+m+t) }')" \
  "$SITES"
