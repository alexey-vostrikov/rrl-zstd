#!/bin/sh
# Build the one reference this project measures against: zstd 1.6.0, from the release tarball,
# checked against a pinned digest.
#
# WHY A PINNED TARBALL RATHER THAN THE DISTRO PACKAGE. The reference used to be whatever zstd the
# toolchain image happened to carry - `apt` in bullseye gives 1.4.8, and that version was never
# chosen, it came along with the Debian release the image is built on (which is pinned for glibc,
# not for zstd). A measurement whose yardstick is a side effect of a base image cannot answer
# "are we competitive", and two of them cannot be reconciled at all. So the version is pinned here,
# by digest, and `xtask` refuses anything else.
#
# The repository moved: releases live under `meta/zstd` now, not `facebook/zstd`.
#
# WHERE IT GOES. `${RRL_ZSTD_REF:-$HOME/.cache/rrl-zstd-ref}/1.6.0`, outside the tree: the tarball
# is 2.5 MB and the build products more, and neither belongs in git. Set RRL_ZSTD_REF to share one
# build between checkouts.
#
# WHAT IT PRODUCES
#
#   zstd                  the CLI, for frame sizes
#   cparams_dump          `ZSTD_getCParams(level, srcSize, 0)` for the sizes we tabulate
#   seqlist               one sequence per line, from `ZSTD_generateSequences`
#   oneshot               one `ZSTD_compress2` call for a whole file, the shape our port has
#   magicless             the same one-shot call into a magicless frame; the CLI cannot write
#                         one (`--format` has no magicless value), so this oracle is the only way
#   ldmseq                the long-distance matcher's own sequences, block by block, for `--long`
#   streamseq             `ZSTD_compressStream2` with explicit Continue/Flush/End directives
#   streamreturn          the same call-by-call, printing what each call returned and moved
#   pledge                `ZSTD_CCtx_setPledgedSrcSize` plus one `End` or `Continue`/`End`, and
#                         the frame it writes or the error it answers
#   dictoneshot           one-shot or chunked streaming with `ZSTD_CCtx_loadDictionary`, for a
#                         raw or formatted dictionary
#   lib/libzstd.a         what the harnesses are built against
#
# `seqlist.c`, `cparams_dump.c`, `oneshot.c`, `magicless.c`, `ldmseq.c`, `streamseq.c`,
# `streamreturn.c` and `pledge.c` are
# OURS, not the reference's: they are small programs that call the reference's API and print what
# it decided.
# They live in this repository under `scripts/reference/` so that the harness is versioned with the
# code it checks.
#
# FAIL-FAST. A digest mismatch, a missing tool, or a build failure exits non-zero with the reason.
# Falling back to another version, or to a binary already in PATH, would silently change the
# yardstick - and a table compared against the wrong reference is worse than no table.
set -eu

VERSION=1.6.0
SHA256=2ba599ae2a257976278e7e71e998433a387bfd18aa7b78678229fd5d84f5e9b8
URL="https://github.com/meta/zstd/releases/download/v${VERSION}/zstd-${VERSION}.tar.gz"

here=$(cd "$(dirname "$0")" && pwd)
root=${RRL_ZSTD_REF:-$HOME/.cache/rrl-zstd-ref}
dest="$root/$VERSION"

mkdir -p "$root"

if [ ! -f "$root/zstd-$VERSION.tar.gz" ]; then
    echo "downloading $URL"
    curl -fsSL -o "$root/zstd-$VERSION.tar.gz.part" "$URL"
    mv "$root/zstd-$VERSION.tar.gz.part" "$root/zstd-$VERSION.tar.gz"
fi

got=$(sha256sum "$root/zstd-$VERSION.tar.gz" | cut -d' ' -f1)
if [ "$got" != "$SHA256" ]; then
    echo "sha256 mismatch for zstd-$VERSION.tar.gz" >&2
    echo "  expected $SHA256" >&2
    echo "  got      $got" >&2
    exit 1
fi

# The build runs in the toolchain image when docker is present: the image carries the compiler the
# crates use, and the reference then cannot differ because of the host's gcc. Without docker the
# host compiler is used, which is fine for a reference but is said out loud.
run() {
    if command -v docker >/dev/null 2>&1; then
        docker run --rm -v "$root:/work" -v "$here:/scripts:ro" -w /work -u "$(id -u):$(id -g)" \
            -e HOME=/tmp rust:1.99.1-bullseye sh -c "$1"
    else
        ( cd "$root" && sh -c "CC=${CC:-cc} $1" )
    fi
}

if [ ! -f "$dest/seqlist" ] || [ ! -f "$dest/oneshot" ] || [ ! -f "$dest/ldmseq" ] || [ ! -f "$dest/lib/libzstd.a" ] || [ ! -f "$dest/zstd" ]; then
    rm -rf "$dest"
    mkdir -p "$dest"
    echo "unpacking into $dest"
    tar -C "$dest" --strip-components=1 -xzf "$root/zstd-$VERSION.tar.gz"
    cp "$here/reference/seqlist.c" "$here/reference/cparams_dump.c" "$here/reference/oneshot.c" "$here/reference/magicless.c" "$here/reference/ldmseq.c" "$here/reference/streamseq.c" "$here/reference/streamreturn.c" "$here/reference/pledge.c" "$here/reference/dictoneshot.c" "$dest/tests/"

    echo "building the static library, then the CLI"
    # The library first and on its own: `make -j zstd` in the root drives the same `obj/` tree
    # from `programs/Makefile` with a different configuration hash, and a second `make -C lib`
    # afterwards finds that directory absent and dies on a dependency file
    # (`obj/conf_<hash>/static/zstd_lazy.d: No such file or directory`). Measured on a clean tree,
    # so the order here is not cosmetic.
    run 'cd /work/1.6.0 && make -C lib -j"$(nproc)" libzstd.a >/dev/null \
         && make -j"$(nproc)" zstd >/dev/null' \
        || { echo "reference build failed" >&2; exit 1; }

    echo "building the harnesses"
    run 'cd /work/1.6.0 && cc -O2 -Ilib tests/cparams_dump.c lib/libzstd.a -pthread -o cparams_dump \
         && cc -O2 -Ilib tests/seqlist.c lib/libzstd.a -pthread -o seqlist \
         && cc -O2 -Ilib tests/oneshot.c lib/libzstd.a -pthread -o oneshot \
         && cc -O2 -Ilib tests/magicless.c lib/libzstd.a -pthread -o magicless \
         && cc -O2 -Ilib -Ilib/compress tests/ldmseq.c lib/libzstd.a -pthread -o ldmseq \
         && cc -O2 -Ilib tests/streamseq.c lib/libzstd.a -pthread -o streamseq \
         && cc -O2 -Ilib tests/streamreturn.c lib/libzstd.a -pthread -o streamreturn \
         && cc -O2 -Ilib tests/pledge.c lib/libzstd.a -pthread -o pledge \
         && cc -O2 -Ilib tests/dictoneshot.c lib/libzstd.a -pthread -o dictoneshot' \
        || { echo "harness build failed" >&2; exit 1; }
fi

# A cache built before `streamseq` or `magicless` existed still has the library and compiler; add
# the harness without throwing the whole reference away.
if [ ! -f "$dest/magicless" ]; then
    cp "$here/reference/magicless.c" "$dest/tests/"
    run 'cd /work/1.6.0 && cc -O2 -Ilib tests/magicless.c lib/libzstd.a -pthread -o magicless' \
        || { echo "magicless build failed" >&2; exit 1; }
fi

if [ ! -f "$dest/streamseq" ]; then
    cp "$here/reference/streamseq.c" "$dest/tests/"
    run 'cd /work/1.6.0 && cc -O2 -Ilib tests/streamseq.c lib/libzstd.a -pthread -o streamseq' \
        || { echo "streamseq build failed" >&2; exit 1; }
fi

if [ ! -f "$dest/streamreturn" ]; then
    cp "$here/reference/streamreturn.c" "$dest/tests/"
    run 'cd /work/1.6.0 && cc -O2 -Ilib tests/streamreturn.c lib/libzstd.a -pthread -o streamreturn' \
        || { echo "streamreturn build failed" >&2; exit 1; }
fi

if [ ! -f "$dest/pledge" ]; then
    cp "$here/reference/pledge.c" "$dest/tests/"
    run 'cd /work/1.6.0 && cc -O2 -Ilib tests/pledge.c lib/libzstd.a -pthread -o pledge' \
        || { echo "pledge build failed" >&2; exit 1; }
fi

if [ ! -f "$dest/dictoneshot" ]; then
    cp "$here/reference/dictoneshot.c" "$dest/tests/"
    run 'cd /work/1.6.0 && cc -O2 -Ilib tests/dictoneshot.c lib/libzstd.a -pthread -o dictoneshot' \
        || { echo "dictoneshot build failed" >&2; exit 1; }
fi

got_version=$("$dest/zstd" --version 2>&1 | sed -n 's/.*v\([0-9][0-9.]*\).*/\1/p')
if [ "$got_version" != "$VERSION" ]; then
    echo "the built reference reports version '${got_version}', expected $VERSION" >&2
    exit 1
fi

echo "reference: zstd $VERSION at $dest"
echo "RRL_ZSTD_REF=$dest"
