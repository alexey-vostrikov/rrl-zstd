#!/usr/bin/env bash
# Runs the reference's own CLI test suite against our binary and reports the tally, with
# `file-stat/*` excluded by decision.
#
#   scripts/cli-parity.sh [-z path/to/zstd] [-r reference-source-dir]
#
# Defaults: our release build, and the 1.6.0 sources in ~/.cache/rrl-zstd-ref/1.6.0.
#
# Why `file-stat/*` is excluded and is not ported: those nine scripts assert on the reference's
# `--trace-file-stat` output, which prints the names of its own C functions -
# `Trace:FileStat: > UTIL_isLink(file)`, `Trace:FileStat: > UTIL_isConsole(2)`. There is no UTIL
# layer in this crate and no honest way to emit those lines; reproducing them would mean inventing
# them, which is not parity. What those scripts protect from the outside - the input is not
# overwritten, the output lands in the file or on stdout, a missing permission is refused - is
# covered by `ruzstd/tests/cli.rs` and by the scripts that remain.
#
# One directory per run, on purpose: `run.py` runs a whole tree in one pass, and a `setup_once`
# that exits nonzero - dictionaries, until `--train` exists - aborts the pass, leaving every test
# after it unrun rather than failed. That is how a tally can look better than the tree is.
# Per-directory runs keep the damage inside the directory that caused it.
set -euo pipefail

zstd_bin="${ZSTD_BIN:-$HOME/.cache/rrl/target-zstd/release/zstd}"
ref_dir="${ZSTD_REF:-$HOME/.cache/rrl-zstd-ref/1.6.0}"

while getopts "z:r:" key; do
    case "$key" in
        z) zstd_bin=$OPTARG ;;
        r) ref_dir=$OPTARG ;;
        *) echo "usage: $0 [-z zstd] [-r reference-src]" >&2; exit 2 ;;
    esac
done

tests=$ref_dir/tests/cli-tests
datagen=$ref_dir/tests/datagen
[ -x "$zstd_bin" ] || { echo "no binary at $zstd_bin" >&2; exit 2; }
[ -d "$tests" ] || { echo "no suite at $tests" >&2; exit 2; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
: > "$work/fails"

total=0
excluded=0

for dir in "$tests"/*/; do
    name=$(basename "$dir")
    case "$name" in
        # The runner's own machinery, not test suites.
        bin | common | scratch) continue ;;
    esac
    mapfile -t scripts < <(
        cd "$dir" && find . -maxdepth 1 -name '*.sh' | sed 's|^\./||' | sort
    )
    [ ${#scripts[@]} -eq 0 ] && continue

    if [ "$name" = "file-stat" ]; then
        excluded=$((excluded + ${#scripts[@]}))
        continue
    fi
    total=$((total + ${#scripts[@]}))

    set +e
    (cd "$tests" && python3 run.py --zstd "$zstd_bin" --datagen "$datagen" \
        "${scripts[@]/#/$name/}") >"$work/$name.log" 2>&1
    set -e

    # `FAIL: <dir>/<script>` marks a failing script; `.check_stderr` and friends are symptoms of
    # the same failure, so the count is one per script.
    grep -E '^FAIL: ' "$work/$name.log" | sed 's/^FAIL: //' | grep -v '\.check_' |
        sort -u >> "$work/fails" || true
done

failed=$(sort -u "$work/fails" | wc -l)
passed=$((total - failed))

sort -u "$work/fails" | sed 's|^|  failing: |' || true
echo "cli-parity: $passed/$total pass, $failed fail (file-stat/* excluded: $excluded scripts)"
[ "$failed" -eq 0 ]
