# Mutation measurement for the ruzstd crate.
#
# A separate image, and not a layer over `rust:1.99.1-bullseye` (the toolchain image,
# `docker/toolchain.Dockerfile`), because of the Python version:
# the `mutator` runner needs Python >= 3.11 for tree-sitter 0.24, and the toolchain image is
# bullseye with 3.9. That is not a preference - `pip install mutator` refuses to resolve on
# 3.9. The rust version stays pinned to the same 1.99.1 so the code under mutation is the
# code the gates build.
#
# The runner itself is not baked in: it is mounted read-only from the host and installed into
# a cache volume, because `pip install` from a read-only mount fails on
# `Cannot update time stamp of directory 'src/mutator.egg-info'`.
#
# `HOME` exists and is world-writable in the image: docker creates bind-mount points as root,
# and tree-sitter writes its grammar cache under `$HOME/.cache`. The cache directory must
# belong to the running uid and be private, or the library refuses it with
# `Refusing to use cache directory ... mode 777`.
FROM rust:1.99.1-bookworm

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
       python3 python3-venv python3-pip zstd \
    && rm -rf /var/lib/apt/lists/*

RUN mkdir -p /tmp/home && chmod 0777 /tmp/home

ENV HOME=/tmp/home

# The mutator reports a site as killed only when the test run is red, so a test that fails for
# an environmental reason turns every mutant in the file into a survivor. The suite needs the
# reference `zstd` CLI for the round-trip tests and a C compiler for the `zstd` dev-dependency.
RUN python3 --version && cargo --version && zstd --version
