# The pinned toolchain for this repository: the same image the rest of the RRL family uses,
# plus `zstd`.
#
# Why the CLI. The comparison harness needs reference sizes from the C implementation, and
# without a reference the table is just numbers. Linking libzstd through a build script would
# add a C dependency to a repository whose point is pure Rust; shelling out to the pinned
# binary keeps the dependency out of the crate and makes the reference version explicit.
FROM rust:1.99.1-bullseye

RUN apt-get update \
    && apt-get install -y --no-install-recommends zstd \
    && rm -rf /var/lib/apt/lists/*

# Profiling. `perf` needs `kernel.perf_event_paranoid <= 2` on the host, which is not
# something a container can change, so `valgrind --tool=callgrind` is the fallback that
# always works: it counts instructions instead of sampling and therefore does not need
# perf events at all. Both are development tools; neither ends up in a shipped binary.
RUN apt-get update \
    && apt-get install -y --no-install-recommends linux-perf valgrind bpftrace bpftool \
    && rm -rf /var/lib/apt/lists/*

# Debian ships the binary under a kernel-versioned name and the metapackage does not
# create the plain `perf` entry point.
#
# The host sets `kernel.perf_event_paranoid = 4`, which denies perf events to every
# unprivileged process - and the container build/measure user is uid 1000, so a plain
# `perf` invocation is refused no matter what the image contains. Granting the capability
# on the file allows that user to profile; the container still has to be started with
# `--cap-add PERFMON` for the capability to survive the bounding set.
RUN ln -sf /usr/bin/perf_5.10 /usr/local/bin/perf \
    && apt-get update \
    && apt-get install -y --no-install-recommends libcap2-bin \
    && rm -rf /var/lib/apt/lists/* \
    && setcap cap_perfmon+ep /usr/bin/perf_5.10 \
    && getcap /usr/bin/perf_5.10

# The version is part of the measurement, not an implementation detail: 1.4.x and 1.5.x do not
# always emit the same block at level 1. `xtask compare` prints it on every run.
RUN zstd --version
