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
# IO_DEVICE, IO_LIMIT, XTASK_TARGET.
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
. "$REPO/scripts/image.sh"
ensure_image
CARGO_VOLUME=${CARGO_VOLUME:-rrl-cargo-bullseye}
FILE=${1:?usage: mutshard.sh <file> [shards]}
SHARDS=${2:-4}
# A prefix for the per-shard worktree and build directories. Empty by default so existing runs keep
# their paths; a second concurrent measurement sets it (for example `SHARD_PREFIX=cli-`) and cannot
# remove or overwrite another file's worktrees - `git worktree remove --force` at step 3 would do
# exactly that, silently, to a run that was already in progress.
SHARD_PREFIX=${SHARD_PREFIX:-}
# The commit the shards measure. Defaults to HEAD, but the queue pins it at launch so that a
# measurement describes one tree: the worktrees are created with `git worktree add --detach`, and
# a moving HEAD would put different shards on different commits without saying so.
SNAPSHOT=${SNAPSHOT:-HEAD}
# Explicit mutant timeout. The automatic one is 10x the baseline and every mutant that makes a
# search loop diverge burns that whole time; the suite is what sets a sane floor.
#
# WHY 300 AND NOT 60. 60 was derived from a 20 s suite and died when the measurement surface grew:
# adding `zlib`, `lz4` and `lzma` to the features took the lib suite to 47 s of test time, so a
# 60 s cap left 13 s of headroom and EVERY mutant that did not fail fast came back TIMEOUT —
# measured on `encoding/deflate/mod.rs`, four shards, four timeouts out of four verdicts. A timeout
# must be several times the baseline, never a fixed number that happens to fit today's suite.
TIMEOUT=${TIMEOUT:-300}
mkdir -p "$STATE/logs"

# A SECOND RUN OVERWRITES THE FIRST. The worktrees are per `SHARD_PREFIX`, not per pid: a run with
# the default prefix removes and re-adds `~/.cache/rrl/wt-shard0..3` and then deletes their
# `mutants.out`. Start a second run while the first is alive and the first's shards lose their
# result files mid-flight; the report then fails its own consistency check. Measured twice:
#
#   mutants: site count mismatch — --list says 391, outcomes cover 2
#   ruzstd/src/fse/fse_encoder.rs     ERROR xtask mutants report failed
#
# ...after three shards had produced 584 verdicts. The same collision at the CPU level (six shard
# containers, load 24 on 18 cores) also inflates the timeout count, so the loss is not only the
# summary: the verdicts themselves are polluted.
#
# `SHARD_PREFIX` is the supported way to run two at once (see line 92); without it, refuse. Exit 4
# so the caller does not mark the file `done` — a measurement that was clobbered is not one.
#
# The filter carries the prefix: with SHARD_PREFIX=pr- the worktrees are wt-pr-shardN and the
# containers mutshard-pr-N, so a prefixed run is genuinely isolated and must not be refused because
# the unprefixed queue is busy. Measured need: re-measuring one file after a test commit while the
# queue keeps working the rest.
foreign=$(docker ps --filter "name=mutshard-${SHARD_PREFIX}" --format '{{.Names}}' 2>/dev/null \
          | grep -v -- "-$$$" | head -1)
if [ -n "$foreign" ]; then
  printf 'ERROR: %s is running; the worktrees are shared, so this run would overwrite its results\n' \
    "$foreign" >&2
  printf '       wait for it to finish, or set SHARD_PREFIX=something- to get separate worktrees\n' >&2
  exit 4
fi

# The LIST and PRE-FLIGHT steps must read the SAME tree the shards measure. `$REPO` is the live
# checkout: a queue runs for hours while commits land, so listing from `$REPO` and sharding from a
# worktree at `$SNAPSHOT` made the two disagree. Measured in the ZSTD-2.2 queue: tests/mod.rs and
# tests/dict_test.rs were listed from HEAD (4 and 13 sites added after the snapshot), then every
# shard at 84695de found 0 mutants under those line filters. One detached worktree at SNAPSHOT
# keeps list, pre-flight and shards on one tree; it is per prefix, like the shard worktrees.
LIST_WT="$HOME/.cache/rrl/wt-${SHARD_PREFIX}list"
git -C "$REPO" worktree remove --force "$LIST_WT" >/dev/null 2>&1
if ! git -C "$REPO" worktree add --detach "$LIST_WT" "$SNAPSHOT" >/dev/null 2>&1; then
  printf 'ERROR: cannot create list worktree %s at %s\n' "$LIST_WT" "$SNAPSHOT" >&2
  exit 2
fi

# The LIST and PRE-FLIGHT containers mount this directory before any shard has made it. Docker
# creates a missing bind-mount source on the HOST as root, and every later build in it then dies on
# `/target/debug: Permission denied` - so it is created here, as us, and checked by name.
LIST_CACHE="$HOME/.cache/rrl/mutcache-${SHARD_PREFIX}0/target"
if [ -e "$LIST_CACHE" ] && [ "$(stat -c %u "$LIST_CACHE")" != "$(id -u)" ]; then
  printf 'ERROR: %s belongs to uid %s, not %s\n' "$LIST_CACHE" "$(stat -c %u "$LIST_CACHE")" "$(id -u)" >&2
  exit 2
fi
mkdir -p "$LIST_CACHE"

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

# Which measurement surface this path belongs to. `--config` REPLACES `.cargo/mutants.toml`
# (cargo-mutants 27.1.0: "Read configuration from this file instead of ..."), so the choice is one
# file or the other, never a merge. The CLI needs both a feature and a test target that the library
# surface deliberately does not pay for; `.cargo/mutants-cli.toml` states the measured reason.
#
# The printed line is READ FROM THE CONFIG, not written out by hand: a hand-kept copy said
# "features=dict_builder,fuzz_exports" for a whole run after the config had grown zlib, lz4 and
# lzma, which sent a reader looking for a feature bug that was not there. A log line that lies
# costs more than a log line that is missing.
case "$FILE" in
  ruzstd/src/cli/*|ruzstd/src/cli.rs)
    CONFIG_OPT="--config .cargo/mutants-cli.toml"
    CONFIG_FILE=.cargo/mutants-cli.toml
    TEST_ARGS="--test=cli+--bin=zstd"
    ;;
  # The table builder is crate-private and tested by unit tests in its own file; the codec
  # surface runs integration targets only, so it gets a filtered `--lib` surface instead.
  ruzstd/src/decoding/inflate/tables.rs)
    CONFIG_OPT="--config .cargo/mutants-tables.toml"
    CONFIG_FILE=.cargo/mutants-tables.toml
    TEST_ARGS="$(sed -n 's/^additional_cargo_test_args *= *\[\(.*\)\]/\1/p' "$LIST_WT/$CONFIG_FILE" | head -1 | tr -d '"')"
    ;;
  ruzstd/src/encoding/deflate/*|ruzstd/src/decoding/inflate/*|\
  ruzstd/src/encoding/lz4/*|ruzstd/src/decoding/lz4/*|ruzstd/src/encoding/lzma*)
    CONFIG_OPT="--config .cargo/mutants-codecs.toml"
    CONFIG_FILE=.cargo/mutants-codecs.toml
    TEST_ARGS="$(sed -n 's/^additional_cargo_test_args *= *\[\(.*\)\]/\1/p' "$LIST_WT/$CONFIG_FILE" | head -1 | tr -d '"')"
    ;;
  # `io_nostd.rs` is compiled only under `#[cfg(not(feature = "std"))]`; the shipped surface
  # enables `std` (default), so on the default config all 55 sites are phantom MISSED. It gets a
  # separate `--no-default-features` surface without `dict_builder`, which requires `std`.
  ruzstd/src/io_nostd.rs)
    CONFIG_OPT="--config .cargo/mutants-nostd.toml"
    CONFIG_FILE=.cargo/mutants-nostd.toml
    # cargo-mutants passes `additional_cargo_test_args` only to the test phase, so the target
    # filter that keeps the baseline build from compiling every no-std-incompatible integration
    # test lives in `additional_cargo_args`; read that for the printed surface line.
    TEST_ARGS="$(sed -n 's/^additional_cargo_args *= *\[\(.*\)\]/\1/p' "$LIST_WT/$CONFIG_FILE" | head -1 | tr -d '"')"
    ;;
  *)
    CONFIG_OPT=""
    CONFIG_FILE=.cargo/mutants.toml
    TEST_ARGS="$(sed -n 's/^additional_cargo_test_args *= *\["\(.*\)"\]/\1/p' "$LIST_WT/$CONFIG_FILE" | head -1)"
    ;;
esac
if [ ! -f "$LIST_WT/$CONFIG_FILE" ]; then
  printf 'ERROR: %s has no %s at snapshot %s\n' "$FILE" "$CONFIG_FILE" "$SNAPSHOT" >&2
  exit 2
fi
SURFACE_FEATURES="$(sed -n 's/^features *= *\[\(.*\)\]/\1/p' "$LIST_WT/$CONFIG_FILE" | head -1 | tr -d '" ' )"
if grep -q '^no_default_features *= *true' "$LIST_WT/$CONFIG_FILE"; then
  SURFACE_FEATURES="none (--no-default-features)"
fi
SURFACE="$(basename "$CONFIG_FILE" .toml): features=$SURFACE_FEATURES, tests=${TEST_ARGS:-default}"
printf 'surface: %s\n' "$SURFACE"

tag=$(printf '%s' "$FILE" | tr '/' '_')
# Outcomes from an earlier run of the same file must not be mixed into this one: the report reads
# these directories, not the logs, and a stale category would move a count.
rm -rf "$STATE/out/$tag" "$STATE/list_$tag.txt"

run_in_container() {   # run_in_container <name> <workdir> <target-dir> <shell command>
  local name=$1 wd=$2 tgt=$3 cmd=$4
  # The reference oracle is mounted at the paths the tests look for. `HOME` inside the container is
  # `/tmp`, so a test that resolves `$HOME/.cache/rrl-zstd-ref` asks for `/tmp/.cache/rrl-zstd-ref`.
  # The mount source is `build-bullseye`, not `1.6.0`: the host-built `1.6.0/zstd` wants
  # `GLIBC_2.38` and cannot run in this image at all, so mounting the raw host tree trades a missing
  # oracle for a failing one. Read-only: the tests only execute the binary and read `libzstd.a`.
  local ref_mount=()
  if [ -d "$HOME/.cache/rrl-zstd-ref/build-bullseye" ]; then
    ref_mount=(-v "$HOME/.cache/rrl-zstd-ref/build-bullseye:/tmp/.cache/rrl-zstd-ref/1.6.0:ro")
    if [ -d "$HOME/.cache/rrl-zstd-ref/build-mt" ]; then
      ref_mount+=(-v "$HOME/.cache/rrl-zstd-ref/build-mt:/tmp/.cache/rrl-zstd-ref/build-mt:ro")
    fi
  fi
  docker run --rm --name "$name" \
    --memory=6g --memory-swap=6g --cpus=4 --cpu-shares="$CPU_SHARES" \
    "${IO_FLAGS[@]}" \
    -v "$wd:/w" -v "$CARGO_VOLUME:/cargo" -v "$tgt:/target" "${ref_mount[@]}" \
    -w /w -u 1000:1000 \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target -e CARGO_TERM_COLOR=never \
    -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_BUILD_JOBS=2 -e RUST_TEST_THREADS=2 \
    -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    "$IMAGE" nice -n "$NICE_LEVEL" sh -c "$cmd"
}

# The measurement arithmetic — line grouping and the score — is Rust (`xtask mutants`), not a second text-processing language.
# It runs in the same image but does not need the shard's worktree or its throttled I/O: it reads
# a list from `$STATE` (mounted read-only) and prints text.
XTASK_TARGET=${XTASK_TARGET:-$HOME/.cache/rrl/xtask-target}
mkdir -p "$XTASK_TARGET"

run_xtask() {   # run_xtask <args for xtask mutants ...>
  docker run --rm \
    --memory=2g --memory-swap=2g --cpus=2 \
    -v "$REPO:/w" -v "$CARGO_VOLUME:/cargo" -v "$STATE:/state:ro" -v "$XTASK_TARGET:/target" \
    -w /w -u 1000:1000 \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target -e CARGO_TERM_COLOR=never \
    -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_BUILD_JOBS=2 \
    -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    "$IMAGE" cargo run -q -p xtask -- "$@"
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
LIST_RAW=$(run_in_container "mutlist-$$" "$LIST_WT" "$LIST_CACHE" \
        "cd /w && cargo mutants $CONFIG_OPT --list --file $FILE" 2>&1)
if ! grep -q '\.rs:[0-9]' <<<"$LIST_RAW"; then
  printf 'ERROR: could not list mutants for %s\n%s\n' "$FILE" "$LIST_RAW" >&2
  exit 2
fi
LIST=$(printf '%s\n' "$LIST_RAW" | grep '\.rs:[0-9]' | sed 's/[[:space:]]*$//' | sort -u)
SITES=$(printf '%s\n' "$LIST" | grep -c '\.rs:[0-9]')
LISTED=$(printf '%s\n' "$LIST_RAW" | grep -c '\.rs:[0-9]')
[ "$LISTED" -eq "$SITES" ] && DUP=1 || DUP=$((LISTED / SITES))
printf 'sites: %s unique (%s listed, x%s from the doubled module tree)\n' "$SITES" "$LISTED" "$DUP"

# 2. Split the LINE NUMBERS into even groups, never breaking a line across groups: two mutants on
#    one line must be measured by the same shard, or the regex filters would both match them.
#
#    `xtask mutants shard` counts mutants per line, walks the sorted lines accumulating until the
#    next threshold, and prints one `index:(regex)` line per shard. Groups come out even by mutant
#    count, not by line count: one line can carry five mutants while twenty others carry one each.
#    The port is deliberately literal, including the point where the line that crosses the
#    threshold stays in the old group — that is what the published runs did.
printf '%s\n' "$LIST" > "$STATE/list_$tag.txt"
# Capture stdout and stderr of the sharding call instead of reading it through a process
# substitution. If `cargo run -p xtask` fails, its stderr is the only explanation; in the
# ZSTD-2.2 queue it went to the mutqueue tail and was lost, leaving "got 0" with no cause.
xtask_out=$(mktemp)
xtask_err=$(mktemp)
xtask_rc=0
run_xtask mutants shard --shards "$SHARDS" --file "/state/list_$tag.txt" \
  >"$xtask_out" 2>"$xtask_err" || xtask_rc=$?
mapfile -t SHARD_RES < "$xtask_out"
if [ "$xtask_rc" -ne 0 ] || [ "${#SHARD_RES[@]}" -ne "$SHARDS" ]; then
  xtask_log="$STATE/logs/xtask-shard_$tag.log"
  {
    printf 'command: cargo run -q -p xtask -- mutants shard --shards %s --file /state/list_%s.txt\n' "$SHARDS" "$tag"
    printf 'exit: %s\n' "$xtask_rc"
    printf '%s\n' '--- stdout ---'
    cat "$xtask_out"
    printf '%s\n' '--- stderr ---'
    cat "$xtask_err"
  } > "$xtask_log"
  printf 'ERROR: xtask did not produce %s shards (got %s), rc=%s; full output in %s\n' \
    "$SHARDS" "${#SHARD_RES[@]}" "$xtask_rc" "$xtask_log" >&2
  cat "$xtask_log" >&2
  rm -f "$xtask_out" "$xtask_err"
  exit 2
fi
rm -f "$xtask_out" "$xtask_err"

# 3. Pre-flight: verify the split before spending an hour. Each shard's own `--list` with its filter
#    must find the mutants assigned to it. This is cheap (a source parse, no build) and it is the
#    check that would have caught both the column collision and the off-by-prefix match before
#    either cost a run.
#
#    The check is on the UNION, not on the sum. Measured on `match_generator.rs` (4214 sites): the
#    two shard listings hold 2111 + 2105 = 4216 entries, yet their union is exactly 4214 — two
#    mutants appear in both listings while none is invented and none is lost. Summing is therefore
#    too strict: it fails a split that is sound. What must be refused is a split that LOSES a mutant
#    or INVENTS one, and the union answers exactly that. The duplicate count is printed rather than
#    hidden: `xtask mutants report` deduplicates by description across shard directories, so a
#    twice-tested mutant costs time and does not move a number.
PREFLIGHT=0
union_list="$(mktemp)"
dup_list="$(mktemp)"
for entry in "${SHARD_RES[@]}"; do
  i=${entry%%:*}; rx=${entry#*:}
  [ "$rx" = "-" ] && continue
  run_in_container "mutcheck-$i-$$" "$LIST_WT" "$LIST_CACHE" \
        "cd /w && cargo mutants $CONFIG_OPT --list --file $FILE --re '\\.rs:$rx:' 2>/dev/null" 2>&1 \
        | grep '\.rs:[0-9]' | sed 's/[[:space:]]*$//' | sort -u >> "$union_list"
done
total_listed=$(grep -c '\.rs:[0-9]' "$union_list" || true)
sort -u "$union_list" -o "$union_list"
PREFLIGHT=$(grep -c '\.rs:[0-9]' "$union_list" || true)
DUPLICATES=$(( total_listed - PREFLIGHT ))
if [ "$PREFLIGHT" -ne "$SITES" ]; then
  printf 'ERROR: pre-flight union is %s mutants across shards, the file lists %s\n' "$PREFLIGHT" "$SITES" >&2
  printf '       refusing to run: the split loses or invents mutants\n' >&2
  printf '       present in shards but not in the list: %s\n' "$(comm -13 <(printf '%s\n' "$LIST") "$union_list" | grep -c '\.rs:[0-9]' || true)" >&2
  printf '       in the list but in no shard:         %s\n' "$(comm -23 <(printf '%s\n' "$LIST") "$union_list" | grep -c '\.rs:[0-9]' || true)" >&2
  rm -f "$union_list" "$dup_list"
  exit 2
fi
rm -f "$union_list" "$dup_list"
printf 'pre-flight: %s mutants over %s shards, union equals the site count' "$PREFLIGHT" "$SHARDS"
if [ "$DUPLICATES" -ne 0 ]; then
  printf ' (%s listed twice, deduplicated by the report)' "$DUPLICATES"
fi
printf '\n'

pids=(); idx=()
for entry in "${SHARD_RES[@]}"; do
  i=${entry%%:*}; rx=${entry#*:}
  if [ "$rx" = "-" ]; then
    printf 'shard %s: no mutants assigned\n' "$i"
    continue
  fi
  wt="$HOME/.cache/rrl/wt-${SHARD_PREFIX}shard$i"
  git -C "$REPO" worktree remove --force "$wt" >/dev/null 2>&1
  git -C "$REPO" worktree add --detach "$wt" "$SNAPSHOT" >/dev/null 2>&1
  rm -rf "$wt/mutants.out"
  cache="$HOME/.cache/rrl/mutcache-${SHARD_PREFIX}$i/target"
  # A cache created by a root-uid container makes every later build fail on `/target/debug` with
  # Permission denied, and the shard then reports no summary. Stop by name instead.
  if [ -e "$cache" ] && [ "$(stat -c %u "$cache")" != "$(id -u)" ]; then
    printf 'ERROR: %s belongs to uid %s, not %s\n' "$cache" "$(stat -c %u "$cache")" "$(id -u)" >&2
    printf '       remove it as that uid; a root-owned target cannot be written by the shard\n' >&2
    exit 2
  fi
  mkdir -p "$cache"
  log="$STATE/logs/shard${i}_$tag.log"
  run_in_container "mutshard-${SHARD_PREFIX}$i-$$" "$wt" "$cache" \
    "cd /w && cargo mutants $CONFIG_OPT --file $FILE -j 1 --re '\\.rs:$rx:' --timeout $TIMEOUT" \
    > "$log" 2>&1 &
  pids+=($!); idx+=("$i")
done

for p in "${pids[@]}"; do wait "$p"; done

# A shard whose filter matches nothing is a broken split, not a clean shard. cargo-mutants prints
# "Found 0 mutants to test" and exits 0; letting that reach the report turned an empty shard into
# a generic report error (tests/mod.rs and tests/dict_test.rs in ZSTD-2.2), and an older draft
# skipped it silently. Fail here with the filter, the listed site count and the log.
for entry in "${SHARD_RES[@]}"; do
  i=${entry%%:*}; rx=${entry#*:}
  [ "$rx" = "-" ] && continue
  log="$STATE/logs/shard${i}_$tag.log"
  if [ -f "$log" ] && grep -q 'Found 0 mutants to test' "$log"; then
    printf 'ERROR: shard%s found 0 of %s listed sites (filter \\.rs:%s:); log %s\n' \
      "$i" "$SITES" "$rx" "$log" >&2
    printf '%s\tERROR shard%s found 0 of %s listed sites (filter \\.rs:%s:)\n' \
      "$FILE" "$i" "$SITES" "$rx"
    exit 2
  fi
done

# Guard against a timeout that is too tight to be meaningful. `cargo-mutants` prints the baseline
# as "Unmutated baseline in Xs build + Ys test"; a cap below three times that Y turns every mutant
# that merely runs slowly into TIMEOUT, and a timeout verdict is indistinguishable from a hang in
# the report. Measured once: a 60 s cap against a 47 s suite gave four timeouts out of four
# verdicts on `encoding/deflate/mod.rs`, and nothing said the cap was the cause.
# Exit 3 so the caller does NOT mark the file done: a bad measurement must not be filed as one.
for i in "${idx[@]}"; do
  log="$STATE/logs/shard${i}_$tag.log"
  [ -f "$log" ] || continue
  base=$(sed -n 's/.*Unmutated baseline in [0-9]*s build + \([0-9]*\)s test.*/\1/p' "$log" | tail -1)
  [ -n "$base" ] || continue
  timeouts=$(wc -l < "$HOME/.cache/rrl/wt-${SHARD_PREFIX}shard$i/mutants.out/timeout.txt" 2>/dev/null || echo 0)
  if [ "$timeouts" -gt 0 ] && [ "$TIMEOUT" -lt $((base * 3)) ]; then
    printf 'ERROR: shard%s timeout %ss is under 3x its %ss baseline; %s verdict(s) are TIMEOUT\n' \
      "$i" "$TIMEOUT" "$base" "$timeouts" >&2
    printf '       raise TIMEOUT (or shrink the surface); these verdicts are the cap, not the tests\n' >&2
    exit 3
  fi
done

# Collect each shard's result files BEFORE the report: `cargo-mutants` writes them inside the
# worktree, while `xtask mutants report` reads `$STATE/out/$tag/shardN`. The copy lived here until
# the Rust rewrite and was dropped with the old shell summary; the report then found no directory
# and called every run an error even though the mutants had been measured.
for i in "${idx[@]}"; do
  wt="$HOME/.cache/rrl/wt-${SHARD_PREFIX}shard$i"
  dst="$STATE/out/$tag/shard$i"
  mkdir -p "$dst"
  cp -f "$wt/mutants.out"/{caught,missed,timeout,unviable}.txt "$dst/" 2>/dev/null || true
  cp -f "$wt/mutants.out/outcomes.json" "$dst/" 2>/dev/null || true
done

# The summary counts RUNS, not mutants, and for a module declared twice a run is doubled. The old
# shell derived the unique numbers from the log; `xtask mutants report` derives them from the same
# `mutants.out/` files this loop has just copied, category by category after deduplication. That
# is the published derivation (a mutant caught in one configuration and missed in the other is
# counted as missed, and `caught` is the remainder of the site count) in Rust.
report_args=()
for i in "${idx[@]}"; do
  if [ -d "$STATE/out/$tag/shard$i" ]; then
    report_args+=(--dir "/state/out/$tag/shard$i")
  fi
done

# Zero shards with a result is a failure of the run, not a clean file.
#
# results.tsv is written by the QUEUE, not here: the queue is the only place that knows the
# snapshot, and two writers gave every first file two rows, one of them without a commit. This
# script prints; the caller records.
if [ "${#report_args[@]}" -eq 0 ]; then
  printf '%s\tERROR нет ни одного итога\n' "$FILE"
  exit 2
fi

report_err=$(mktemp)
if ! report=$(run_xtask mutants report --sites "$SITES" "${report_args[@]}" 2>"$report_err"); then
  report_log="$STATE/logs/xtask-report_$tag.log"
  {
    printf 'command: cargo run -q -p xtask -- mutants report --sites %s' "$SITES"
    for i in "${idx[@]}"; do
      printf ' --dir /state/out/%s/shard%s' "$tag" "$i"
    done
    printf '\nstderr:\n'
    cat "$report_err"
  } > "$report_log"
  printf '%s\tERROR xtask mutants report failed (log %s)\n' "$FILE" "$report_log"
  cat "$report_log" >&2
  rm -f "$report_err"
  exit 2
fi
rm -f "$report_err"
printf '%s\n' "$report"
