#!/usr/bin/env bash
# One place that says where the toolchain image comes from, and that builds it when it is missing.
#
# Why this exists now that the image has a name that looks official. `rust:1.99.1-bullseye` is NOT
# published by the Rust project - official bullseye variants stopped at 1.90 - so the tag on this
# machine is a local build of `docker/toolchain.Dockerfile` in this repository. A tag that looks
# official but is assembled by hand is the failure the file's own header warns about: the build
# starts depending on somebody's laptop, and a fresh clone fails with "pull access denied" in a way
# that reads as a broken script.
#
# So: resolve the name, and if the image is absent, build it from the Dockerfile in this repository
# and say so. Building on demand rather than refusing keeps every gate runnable on a clean host.
#
# Meant to be sourced after the caller has computed `$REPO`; it sets `IMAGE` and `TAG` and defines
# `ensure_image`. The default name is the one the rest of the RRL family uses, so the same image
# serves every project and one build fills the cache for all of them.
#
# Environment:
#   IMAGE    override the image name (default: rust:1.99.1-bullseye)
#   NO_BUILD set to skip the on-demand build and fail if the image is absent

IMAGE=${IMAGE:-rust:1.99.1-bullseye}
# `rust:1.99.1-bullseye` -> `bullseye`, for the per-image cache and target directories.
TAG=$(printf '%s' "$IMAGE" | sed 's/.*://')

ensure_image() {
    if docker image inspect "$IMAGE" >/dev/null 2>&1; then
        return 0
    fi
    if [ -n "${NO_BUILD:-}" ]; then
        echo "no image $IMAGE and NO_BUILD is set" >&2
        exit 1
    fi
    echo "building $IMAGE from docker/toolchain.Dockerfile (first run only)" >&2
    docker build -t "$IMAGE" -f "$REPO/docker/toolchain.Dockerfile" "$REPO" >&2 || {
        echo "could not build $IMAGE; the gates cannot run without it" >&2
        exit 1
    }
}
