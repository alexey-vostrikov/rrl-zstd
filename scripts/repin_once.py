#!/usr/bin/env python3
"""Правит одну пришивку по паре left/right из вывода упавшего теста.

Печатает, что заменено. Ничего не делает, если пара неоднозначна: молчаливая
замена не того литерала - это ложный зелёный тест.
"""
import pathlib
import re
import sys

log = pathlib.Path(sys.argv[1]).read_text(errors="replace")
pairs = re.findall(r"^\s*left: (.+?)\n\s*right: (.+?)$", log, re.M)
if not pairs:
    print("нет пар left/right")
    sys.exit(2)

targets = [
    pathlib.Path("ruzstd/src/encoding/match_generator.rs"),
    pathlib.Path("ruzstd/src/tests/mod.rs"),
]

left, right = pairs[0]
left, right = left.strip(), right.strip()
if left == right:
    print(f"пара не различается: {left}")
    sys.exit(2)

for path in targets:
    text = path.read_text()
    count = text.count(left)
    if count == 1:
        path.write_text(text.replace(left, right, 1))
        print(f"{path.name}: {left} -> {right}")
        sys.exit(0)
    if count > 1:
        print(f"повтор: {left} встречается {count} раз в {path.name}")
        sys.exit(2)

print(f"не найден литерал: {left}")
sys.exit(2)
