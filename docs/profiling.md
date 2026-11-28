# Profiling the encoder

Everything here runs inside the pinned toolchain image. Two instruments, and they
are not interchangeable - pick by what you need to know.

## callgrind: instruction counts, always available

```bash
docker run --rm -v "$PWD:/w" -v ~/.hermes/cache/scratch:/scratch \
  -v ~/.cache/rrl/target-zstd:/target -w /w -u 1000:1000 \
  rrl-zstd-toolchain:1.99.3 \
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
docker run --rm --cap-add PERFMON ... rrl-zstd-toolchain:1.99.3 \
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
  rrl-zstd-toolchain:1.99.3 bash -c '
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
