#!/bin/sh
# Сверка таблицы уровней с дефолтными наборами: для каждого уровня размер с нашей строкой
# не должен быть больше, чем с дефолтной, плюс 1 %.
set -e
B=/target/release/paramgrill
FILE="${1:-/x/log.txt}"
SECS="${2:-45}"

$B -t"$SECS" "$FILE" >/tmp/tbl.out 2>/tmp/tbl.err

echo "=== наша таблица ==="
cat /tmp/tbl.out

echo
echo "=== поэлементная сверка (наша строка против дефолтного набора уровня) ==="
grep 'note: level [0-9]*: --zstd=' /tmp/tbl.err | sed 's/.*level \([0-9]*\): --zstd=\([^ ]*\).*/\1 \2/' >/tmp/rows.txt
while read -r level spec; do
  ours=$($B --zstd="$spec" "$FILE" 2>/dev/null | sed 's/.*R:\([0-9.]*\).*/\1/')
  base=$($B --zstd=level="$level" "$FILE" 2>/dev/null | sed 's/.*R=\([0-9.]*\).*/\1/')
  verdict=$(awk -v o="$ours" -v b="$base" 'BEGIN { if (o + 0 >= b / 1.01 - 1e-9) print "ok"; else print "ХУЖЕ" }')
  printf 'уровень %s: наша R=%s  дефолт R=%s  %s\n' "$level" "$ours" "$base" "$verdict"
done </tmp/rows.txt
