#!/usr/bin/env bash
# Перепришивает дайджесты под новое поведение матчера: прогон -> разбор left/right -> правка -> повтор.
set -u
cd "$(dirname "$0")/.."

for i in $(seq 1 40); do
  # Not `--all-features`: that also turns on `lzma`, which is a deliberate compile error (there is
  # no LZMA2 codec in this crate), and `rustc-dep-of-std`, whose `core`/`alloc` stubs only exist
  # inside a rustc bootstrap. The list is everything else, spelled out.
  docker run --rm -v "$PWD:/w" -v rrl-cargo-bullseye:/cargo \
    -v "$HOME/.cache/rrl/target-zstd:/target" -w /w -u 1000:1000 \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
    rust:1.99.1-bullseye \
    sh -c 'cd /w && cargo test -q -p ruzstd --lib \
      --features cli,dict_builder,fast-step-13,fuzz_exports,hash,instrumentation,lz4,std,zlib \
      -- --test-threads=1 2>&1' \
    > /tmp/pin_run.log 2>&1

  if grep -q 'test result: ok' /tmp/pin_run.log; then
    echo "раунд $i: зелено"
    exit 0
  fi

  out=$(python3 scripts/repin_once.py /tmp/pin_run.log)
  echo "раунд $i: $out"
  case "$out" in
    нет\ пар*|повтор*) exit 2 ;;
  esac
done
echo "раунды исчерпаны"
exit 1
