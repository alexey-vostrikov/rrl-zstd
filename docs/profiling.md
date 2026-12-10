# Profiling the encoder

Everything here runs inside the pinned toolchain image. Two instruments, and they
are not interchangeable - pick by what you need to know.

## callgrind: instruction counts, always available

```bash
docker run --rm -v "$PWD:/w" -v ~/.hermes/cache/scratch:/scratch \
  -v ~/.cache/rrl/target-zstd:/target -w /w -u 1000:1000 \
  rust:1.99.1-bullseye \
  bash -c 'valgrind --tool=callgrind --callgrind-out-file=/scratch/cg.out --quiet \
             /target/release/xtask blob /scratch/fbc2/book2.fb2 > /dev/null 2>/dev/null
           callgrind_annotate --threshold=95 /scratch/cg.out | sed -n "/file:function/,+14p"'
```

This is the reference instrument. It counts instructions instead of sampling, so
the numbers are deterministic, symbol attribution is exact, and no privileges are
needed. Wall-clock timing inside the container is noisy enough to mislead: the
same binary on the same file was measured at 83 555, 85 293 and 94 773 us.

Caveat that cost a wrong conclusion once: `a[..n] == b[..n]` compiles to a
`memcmp` call. For the four-byte comparisons this codebase makes, that call cost
more than the byte loop it replaced (10.7 M instructions against 4.5 M). Compare
with `short_eq`, which widens to `u16`/`u32` and stays inline.

## perf: sampling, needs a capability

The host sets `kernel.perf_event_paranoid = 4`, which denies perf events to
anything without `CAP_PERFMON`. The binary carries the capability
(`setcap cap_perfmon+ep` at build time), so the container only has to keep it:

```bash
docker run --rm --cap-add PERFMON ... rust:1.99.1-bullseye \
  perf stat -e task-clock,instructions /target/release/xtask blob FILE
```

Measured: 336 999 801 instructions for the 1.1 MB book, in agreement with
callgrind. Do not trust its symbols on this machine: bullseye's perf 5.10 against
a 7.0 kernel reported 39 % of the run in `std::env::var`/`getenv`, of which the
crate contains no calls at all. Use it for totals and for a rough map.

## eBPF: exact call counts, needs two capabilities

`kernel.unprivileged_bpf_disabled = 2` closes the BPF syscall to anything without
`CAP_BPF`. bpftrace additionally mounts tracefs, which needs `CAP_SYS_ADMIN`;
`bpftrace -l` works without it but attaching a probe does not. So:

```bash
docker run --rm --cap-add BPF --cap-add SYS_ADMIN \
  -v "$PWD:/w" -v ~/.cache/rrl/target-zstd:/target -w /w \
  rust:1.99.1-bullseye bash -c '
    cat > /tmp/c.bt <<EOF
uprobe:/target/release/xtask:_RNvMs1_...14MatchGenerator17hash_candidate_at { @hash = count(); }
uprobe:/target/release/xtask:_RNvMs1_...14MatchGenerator19repeat_candidate_at { @repeat = count(); }
EOF
    bpftrace /tmp/c.bt -c "/target/release/xtask blob FILE"'
```

`--privileged` also works and is the shortest path when debugging the setup
itself, but it is a much bigger hammer than the two capabilities above.

What it is good for here: exact per-function call counts, without the `int3`-per-
call noise distorting the measurement the way an upped sample rate would. First
measurement taken this way, 1.1 MB book at level 8: `candidate_at`,
`hash_candidate_at` and `repeat_candidate_at` are each called 249 105 times -
22.5 % of the positions, the rest being covered by emitted matches - and they
account for 223 and 173 instructions per call respectively.

Where eBPF would be the right tool and this codebase has nothing to show yet:
off-CPU time, block IO, page faults, syscall latency. The encoder's hot path makes
no syscalls at all, so there is nothing of that kind to find in it.

## Splitting `memcpy` by caller

Valgrind 3.16's `callgrind_annotate` has no `--separate-callers` option (it prints
its usage and exits), even though the profile generator does. Pass the flag to
valgrind and read the caller line above each `*` entry with `--tree=caller`:

```bash
valgrind --tool=callgrind --callgrind-out-file=/tmp/cg.out --separate-callers=4 \
  /t/release/examples/framedump /tmp/o 1 corpus/acl-single-domain-1818.bin
callgrind_annotate --threshold=100 --tree=caller /tmp/cg.out
```

On level 1 over `corpus/acl-single-domain-1818.bin` (65 520 bytes, baseline
`PROGRAM TOTALS` 1 880 738 Ir), the 165 551 Ir in
`__memcpy_avx_unaligned_erms` split as follows. Shares are of the whole run.

| caller | Ir | share | removable? |
|---|---:|---:|---|
| `FrameCompressor::read_block_from` | 65 543 | 3.48 % | input into the block buffer; the `Read` path needs it |
| `MatchGenerator::commit_flat_window` | 65 543 | 3.48 % | block into the matcher's contiguous mirror; architecture |
| `start_matching` / `collect_sequences` literal runs | 28 103 | 1.49 % | yes, and removed below |
| harness (`framedump`/`main`/stdio) | 2 087 | 0.11 % | not encoder code |
| `write_payload` | 1 635 | 0.09 % | entropy section, not literal staging |
| libc `getdelim` (reading the input) | 1 009 | 0.05 % | not encoder code |
| `FrameCompressor::begin_job` | 948 | 0.05 % | frame setup |
| FSE `build_table_from_probabilities` | 372 | 0.02 % | table build |
| `BitWriter::append_bytes` | 279 | 0.01 % | bitstream flush |
| allocator | 32 | 0.00 % | `realloc`/`malloc` internals |

The literal runs are the only part that is a per-sequence cost rather than a
per-block or per-frame one. On this input the matcher emitted 1 821 runs totalling
1 887 literal bytes; 1 819 runs were shorter than eight bytes (1 834 bytes), and
the other two were 18 and 35 bytes. An `extend_from_slice` of one byte became a
call to `__memcpy_avx_unaligned_erms`: 27 313 Ir of library code for 1 821 calls,
plus the call setup in the matcher.

The fix is deliberately small. A `#[inline(never)]` helper copies the one-byte
run with `Vec::push` when there is spare capacity and calls a `#[cold]` slow path
otherwise; the block-closing `Literals` arm, once per block, is left alone. Inlined
as `match len { 0..=7 => ... }`, the branch matrix made LLVM stop inlining the
`collect_sequences` closure into `start_matching`: that attempt measured
1 940 896 Ir (+60 158), with the closure outlined at 98 540 Ir. The out-of-line
helper keeps the closure inlined.

Result on the same input and binary layout build:

| | baseline | after |
|---|---:|---:|
| `PROGRAM TOTALS` | 1 880 738 | 1 853 726 |
| `memcpy` total | 165 551 (8.80 %) | 138 394 (7.47 %) |
| `memcpy` under `start_matching` | 28 103 | 619 |

That is −27 012 Ir (−1.44 %) overall and −27 157 Ir in `memcpy` (−16.4 % of its
share); the residual 619 Ir is the 18- and 35-byte runs. A one-byte input is the
control for code-layout drift: the two binaries measure 463 537 and 461 540 Ir
there, so about 2 000 Ir of the level-1 difference is layout, not the removed
calls. The remaining two top copies are not short-slice overhead: each moves one
65 536-byte block (65 543 Ir at this size) and lives in the streaming read path and
the matcher's window, respectively.
