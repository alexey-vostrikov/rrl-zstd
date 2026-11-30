#!/usr/bin/env bash
# One command that prints the three numbers ub-mode asks for: coverage, CRAP, duplication.
#
# Why a script and not three remembered invocations: the interesting failure modes here are
# silent. `--summary-only` drops the `DA:` lines CRAP needs; a literal prefix in `SF:` makes
# cargo-crap match zero files and score every function at 0% coverage (which reads as a wall
# of CRAP 12.0 entries, not as an error); a `/target` created by a previous root-uid run turns
# the report into empty output. Each of those still exits 0, so the script checks the
# artefacts instead of trusting the exit code.
#
# Usage:
#   scripts/metrics.sh              # measure and print
#   scripts/metrics.sh --keep       # keep the raw lcov next to the output
#
# Environment: needs docker and the pinned image below. Nothing else.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
IMAGE=${IMAGE:-rrl-zstd-toolchain:1.99.3}
CARGO_VOLUME=${CARGO_VOLUME:-rrl-cargo-bullseye}
TARGET=${TARGET:-$HOME/.cache/rrl/target-zstd-cov}
OUT=${OUT:-$REPO/target/metrics}
# Features to build with. `--all-features` is not an option: it turns on
# `rustc-dep-of-std`, whose `core`/`alloc` stubs only exist inside a rustc bootstrap.
FEATURES=${FEATURES:-dict_builder,fuzz_exports}

mkdir -p "$OUT" "$TARGET"
COMMIT=$(git -C "$REPO" rev-parse --short HEAD)
BRANCH=$(git -C "$REPO" rev-parse --abbrev-ref HEAD)

# The catalogue must belong to us before the first mount: docker creates mount points as
# root, and `cargo llvm-cov` then dies on `failed to create directory ... Permission denied`
# while `cargo crap` quietly prints an empty report.
if [ "$(stat -c '%U' "$TARGET")" != "$(id -un)" ]; then
    echo "metrics: $TARGET is owned by $(stat -c '%U' "$TARGET"), not $(id -un)" >&2
    echo "metrics: recreate it as yourself; a root-owned target writes an empty report" >&2
    exit 1
fi

run() {
    docker run --rm \
        --memory=6g --memory-swap=6g --cpus=6 \
        -v "$REPO":/w \
        -v "$CARGO_VOLUME":/cargo \
        -v "$TARGET":/target \
        -v "$OUT":/out \
        -w /w -u "$(id -u):$(id -g)" \
        -e HOME=/tmp \
        -e CARGO_HOME=/cargo \
        -e CARGO_TARGET_DIR=/target \
        -e CARGO_TERM_COLOR=never \
        -e CARGO_INCREMENTAL=0 \
        -e RUST_TEST_THREADS=4 \
        -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
        "$IMAGE" sh -c "$*"
}

echo "== метрики ruzstd: $COMMIT ($BRANCH), фичи: $FEATURES"

# 1. Coverage. No `--summary-only`: it writes LF/LH counters and drops every `DA:` line, and
#    CRAP then sees 0% coverage for the whole crate.
run "cargo llvm-cov -p ruzstd --features $FEATURES --lcov --no-cfg-coverage \
     --output-path /out/lcov.info --no-fail-fast" > "$OUT/coverage.log" 2>&1
if ! grep -q 'Finished report saved' "$OUT/coverage.log"; then
    echo "metrics: llvm-cov did not write a report, see $OUT/coverage.log" >&2
    tail -20 "$OUT/coverage.log" >&2
    exit 1
fi
DA=$(grep -c '^DA:' "$OUT/lcov.info" || true)
if [ "${DA:-0}" -eq 0 ]; then
    echo "metrics: lcov has no DA: lines — CRAP would score every function at 0%" >&2
    exit 1
fi

# 2. Line coverage over our own non-test files. Test files are excluded on purpose: they are
#    written together with the tests and are covered by construction, so they only inflate.
run "python3 - <<'PY'
import collections
files, cur = {}, None
for line in open('/out/lcov.info'):
    line = line.strip()
    if line.startswith('SF:'):
        cur = line[3:].replace('/w/', '')
        files[cur] = {}
    elif line.startswith('DA:') and cur:
        n, c = line[3:].split(',')[:2]
        files[cur][int(n)] = int(c)
rows, tot, hit = [], 0, 0
for f, da in files.items():
    if '/src/tests/' in f or not da:
        continue
    t = len(da); h = sum(1 for v in da.values() if v > 0)
    rows.append((f, t, h, t - h, 100.0 * h / t)); tot += t; hit += h
rows.sort(key=lambda r: -r[3])
print('файл                                        строк  покрыто  пусто   %')
for f, t, h, m, p in rows[:10]:
    print(f'{f:44} {t:6} {h:8} {m:6} {p:6.1f}')
print()
print(f'всего своих файлов {len(rows)}, строк {tot}, покрыто {hit} = {100.0*hit/tot:.2f}%')
PY" | tee "$OUT/coverage-summary.txt"

# 3. CRAP against the same lcov. Run from the workspace root with an absolute `--path`: the
#    lcov records are `/w/ruzstd/src/...`, and any other base makes cargo-crap report
#    "0 matched" — after which every function scores as uncovered and the result is nonsense.
run "cargo crap --path /w/ruzstd --lcov /out/lcov.info --threshold 10 --min 0 --format json \
     > /out/crap.json 2> /out/crap.err; echo код=\$?" | tee "$OUT/crap-status.txt"
if grep -q 'no overlap between the analyzed sources' "$OUT/crap.err"; then
    echo "metrics: cargo-crap matched no files — check the lcov root prefix" >&2
    exit 1
fi
run "python3 - <<'PY'
import json, statistics, collections
d = json.load(open('/out/crap.json'))
e = d['entries']
for x in e:
    x['short'] = x['file'].replace('/w/ruzstd/', '')
med = statistics.median(x['crap'] for x in e)
over = [x for x in e if x['crap'] > 10]
print(f'функций {len(e)}, медиана CRAP {med:.1f}, выше порога 10: {len(over)}')
print()
print('ТОП-15 по CRAP')
for x in sorted(e, key=lambda y: -y['crap'])[:15]:
    print(f\"{x['crap']:7.1f}  CC={x['cyclomatic']:4.0f}  cov={x['coverage'] or 0:5.1f}%  \"
          f\"{x['short']:42} {x['function']}\")
PY" | tee "$OUT/crap-summary.txt"

# 4. Duplication, test code excluded.
run "cargo dupes -p /w/ruzstd/src --exclude-tests stats" | tee "$OUT/dupes.txt"

echo
echo "== артефакты: $OUT (lcov.info, coverage.log, crap.json)"
[ "${1:-}" = "--keep" ] || rm -f "$OUT/lcov.info"
