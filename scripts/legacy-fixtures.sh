#!/bin/sh
# Extract the legacy frame fixtures from the reference source, instead of pasting bytes by hand.
#
# WHERE THEY LIVE. Upstream 1.6.0 keeps one real frame for every legacy version in
# `tests/legacy.c`: the constants `FRAME_V01` ... `FRAME_V07`, `FRAME_V08` and the plain text
# `BLOCK` they all decode to. The comment above them says each frame is the BLOCK text compressed
# with default settings by the last release able to write that format. So no 2015-2017 archives
# are needed: the frames are in the source of the reference we already keep.
#
# WHAT THIS WRITES. `ruzstd/tests/fixtures/legacy/frame_v01.zst` ... `frame_v08.zst` and
# `block.txt`. The C string literals are concatenated and C escapes are decoded by python3; in
# particular `BLOCK` holds a UTF-8 U+2019 in `it’s`, and it is written as the bytes from the
# source, not normalized.
#
# USAGE
#   sh scripts/legacy-fixtures.sh
#   RRL_ZSTD_SRC=/path/to/zstd-1.6.0 sh scripts/legacy-fixtures.sh
set -eu

cd "$(dirname "$0")/.." || exit 2
src=${RRL_ZSTD_SRC:-"$HOME/.cache/rrl-zstd-ref/1.6.0"}
legacy_c=$src/tests/legacy.c
out=ruzstd/tests/fixtures/legacy

if [ ! -f "$legacy_c" ]; then
    echo "legacy-fixtures: no reference source at $legacy_c" >&2
    echo "legacy-fixtures: set RRL_ZSTD_SRC to a zstd tree with tests/legacy.c" >&2
    exit 2
fi

mkdir -p "$out"
python3 - "$legacy_c" "$out" <<'PY'
import hashlib
import pathlib
import re
import sys

source, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
data = source.read_bytes()

SIMPLE = {
    ord("a"): 0x07, ord("b"): 0x08, ord("f"): 0x0C, ord("n"): 0x0A,
    ord("r"): 0x0D, ord("t"): 0x09, ord("v"): 0x0B, ord("\\"): 0x5C,
    ord("'"): 0x27, ord('"'): 0x22, ord("?"): 0x3F,
}


def decode_c(text: bytes) -> bytes:
    """Decode the escapes used in C string literals; bytes stay bytes (UTF-8 passes through)."""
    result = bytearray()
    i = 0
    while i < len(text):
        ch = text[i]
        if ch != 0x5C:
            result.append(ch)
            i += 1
            continue
        i += 1
        if i == len(text):
            raise SystemExit("legacy-fixtures: trailing backslash in a C string")
        esc = text[i]
        if esc == ord("x"):
            digits = text[i + 1:i + 3]
            if len(digits) != 2 or not re.fullmatch(rb"[0-9A-Fa-f]{2}", digits):
                raise SystemExit("legacy-fixtures: malformed \\x escape")
            result.append(int(digits, 16))
            i += 3
        elif 0x30 <= esc <= 0x37:
            j = i
            while j < len(text) and j < i + 3 and 0x30 <= text[j] <= 0x37:
                j += 1
            result.append(int(text[i:j], 8))
            i = j
        elif esc in SIMPLE:
            result.append(SIMPLE[esc])
            i += 1
        elif esc == 0x0A:  # backslash-newline: C line continuation
            i += 1
        else:
            raise SystemExit("legacy-fixtures: unsupported escape \\%c" % esc)
    return bytes(result)


def c_string(name: bytes) -> bytes:
    match = re.search(
        rb"const\s+char\s*\*\s*const\s+" + re.escape(name) + rb"\s*=\s*(.*?);",
        data,
        re.S,
    )
    if match is None:
        raise SystemExit("legacy-fixtures: no %s in %s" % (name.decode(), source))
    literals = re.findall(rb'"((?:[^"\\]|\\.)*)"', match.group(1), re.S)
    if not literals:
        raise SystemExit("legacy-fixtures: %s has no string literal" % name.decode())
    return b"".join(decode_c(literal) for literal in literals)


written = []
for version in range(1, 9):
    frame = c_string(("FRAME_V%02d" % version).encode())
    path = out / ("frame_v%02d.zst" % version)
    path.write_bytes(frame)
    written.append((path, frame))

block = c_string(b"BLOCK")
block_path = out / "block.txt"
block_path.write_bytes(block)
written.append((block_path, block))

for path, payload in written:
    print("%s: %d bytes sha256 %s" % (
        path, len(payload), hashlib.sha256(payload).hexdigest()))
PY
