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

# The version is part of the measurement, not an implementation detail: 1.4.x and 1.5.x do not
# always emit the same block at level 1. `xtask compare` prints it on every run.
RUN zstd --version
