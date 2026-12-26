#!/usr/bin/env python3
"""Fixes a single patch for a left/right pair from the output of a failed test.

Prints what was replaced. Does nothing if the pair is ambiguous: a silent
replacement of the wrong literal is a false green test.
"""
import pathlib
import re
import sys

log = pathlib.Path(sys.argv[1]).read_text(errors="replace")
pairs = re.findall(r"^\s*left: (.+?)\n\s*right: (.+?)$", log, re.M)
if not pairs:
    print("no left/right pairs")
    sys.exit(2)

targets = [
    pathlib.Path("ruzstd/src/encoding/match_generator.rs"),
    pathlib.Path("ruzstd/src/tests/mod.rs"),
]

left, right = pairs[0]
left, right = left.strip(), right.strip()
if left == right:
    print(f"the pair does not differ: {left}")
    sys.exit(2)

for path in targets:
    text = path.read_text()
    count = text.count(left)
    if count == 1:
        path.write_text(text.replace(left, right, 1))
        print(f"{path.name}: {left} -> {right}")
        sys.exit(0)
    if count > 1:
        print(f"repeat: {left} occurs {count} times in {path.name}")
        sys.exit(2)

print(f"literal not found: {left}")
sys.exit(2)
