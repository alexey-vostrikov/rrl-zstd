# Оракул для legacy-форматов: как собрать и что он умеет

Проверено выполнением (на хосте и в контейнере `rust:1.99.1-bullseye`).

## Зачем

`zstd` в образе (`/usr/bin/zstd`, v1.4.8) **не читает legacy-архивы**. На кадре v0.4 он отвечает
`unsupported format`, и в нём есть только символы `ZSTDv05/06/07_findFrameSizeInfoLegacy` — то есть
собран с умолчанием `ZSTD_LEGACY_SUPPORT=5` (поддержка от v0.5 и новее).

Для порта legacy-декодеров нужен независимый оракул, который читает все версии. Его надо собрать.

## Как собрать (работает)

Проверено на исходнике zstd 1.6.0. Кэш эталона содержит дерево
`~/.cache/rrl-zstd-ref/1.6.0`, но сборка меняет `programs/`, поэтому оракул собирается в
отдельной копии:

```sh
D=$HOME/.cache/rrl-zstd-ref/1.6.0-legacy
mkdir -p "$D"
tar -xzf "$HOME/.cache/rrl-zstd-ref/zstd-1.6.0.tar.gz" -C "$D" --strip-components=1
make -C "$D/programs" zstd ZSTD_LEGACY_SUPPORT=1 -j3
```

Результат: `$D/programs/zstd`. В контейнере `rust:1.99.1-bullseye` команда та же; `make clean`
для свежего дерева не нужен.

**Что НЕ работает** (проверено, не повторять): передавать флаг через `CFLAGS`:

```bash
make zstd CFLAGS="-O2 -DZSTD_LEGACY_SUPPORT=4"   # НЕ РАБОТАЕТ — legacy не появляется
```

Причина: в `programs/Makefile` и `lib/Makefile` это отдельная переменная
`ZSTD_LEGACY_SUPPORT ?= 5`, а `CPPFLAGS += -DZSTD_LEGACY_SUPPORT=$(ZSTD_LEGACY_SUPPORT)` берётся
из неё, а не из `CFLAGS`. Задавать надо как переменную make (`make zstd ZSTD_LEGACY_SUPPORT=1`) или
через окружение.

## Значение флага

| значение | какие версии попадают |
|---|---|
| `1` | все: v0.1, v0.2, v0.3, v0.4, v0.5, v0.6, v0.7 |
| `4` | v0.4 и новее |
| `5` (умолчание) | v0.5 и новее |
| `0` | без legacy |

Проверка состава:

```bash
nm programs/zstd | grep -o 'ZSTDv0[0-9]' | sort -u
```

При `=1` даёт `ZSTDv01 ZSTDv02 ZSTDv03 ZSTDv04 ZSTDv05 ZSTDv06 ZSTDv07`.

## Что в выводе сборки не является ошибкой

```
==> no liblz4, building zstd without .lz4 support
```

`liblz4` в образе нет, поэтому CLI собирается без поддержки `.lz4`-контейнера. На чтение
zstd-кадров, тем более legacy, это не влияет: строка появляется и при `=1`, и при `=4`, а бинарь
после неё проверяется штатно. Не пытайтесь «починить» её установкой lz4 — это не относится к задаче.

Ещё одно наблюдение по порядку действий: число символов по маске различается — при `=4` их 84,
при `=1` — 109. Считать символы бесполезно для проверки состава (число зависит от того, сколько
функций экспортирует каждая версия), надёжнее явный список:
`nm … | grep -o 'ZSTDv0[0-9]' | sort -u`.

## Магические числа версий

Взяты из `lib/legacy/zstd_v0*.h` / `*.c`, не из документации:

| версия | магическое число | где определено |
|---|---|---|
| v0.1 | `0xFD2FB51E` | `zstd_v01.c:1309` (`3rd version : seqNb header`) |
| v0.2 | `0xFD2FB522` | `zstd_v02.c:943` |
| v0.3 | `0xFD2FB523` | `zstd_v03.c:944` |
| v0.4 | `0xFD2FB524` | `zstd_v04.c:346` |
| v0.5 | `0xFD2FB525` | `zstd_v05.h:153` |
| v0.6 | `0xFD2FB526` | `zstd_v06.h:164` |
| v0.7 | `0xFD2FB527` | `zstd_v07.h:180` |
| v0.8 | `0xFD2FB528` | `tests/legacy.c`, `FRAME_V08`; **та же магия, что у v1.x** |
| v1.x | `0xFD2FB528` | `common/mod.rs:6` (наш) |

Числа последовательные: `1E`, затем `22`–`28`. Пропущены `1F`, `20`, `21` — таких публичных
форматов не было.

У v0.1 магия на проводе записана big-endian (`FD 2F B5 1E`), поэтому `MEM_readLE32` видит
`0x1EB52FFD` (`ZSTDv01_magicNumberLE`), а не `0xFD2FB51E`. У v0.2–v0.8 — little-endian.
v0.8 по магии неотличима от v1.x: различать можно только по содержимому заголовка.

## Фикстуры всех восьми версий

В 1.6.0 в `tests/legacy.c` лежат кадры **всех** версий: `FRAME_V01` … `FRAME_V08` и текст
`BLOCK` (примерно строки 938–1052). Комментарий в файле говорит, что каждый кадр — это `BLOCK`,
сжатый настройками по умолчанию последним релизом, умевшим писать эту версию формата. Поэтому
архивы 2015–2017 годов не нужны: источник фикстур уже лежит в эталоне.

Кадры извлекаются одной командой:

```sh
sh scripts/legacy-fixtures.sh
RRL_ZSTD_SRC=/path/to/zstd-1.6.0 sh scripts/legacy-fixtures.sh   # другой эталон
```

Скрипт разбирает C-литералы и C-экранирования (`\xNN` и остальные) через python3 и пишет
`ruzstd/tests/fixtures/legacy/frame_v01.zst` … `frame_v08.zst` и `block.txt`. Размеры и sha256
всех файлов — в `ruzstd/tests/fixtures/legacy/README.md`.

Ожидаемый текст — ровно `BLOCK`, 239 байт:

```
snowden is snowed in / he's now then in his snow den / when does the snow end?
goodbye little dog / you dug some holes in your day / they'll be hard to fill.
when life shuts a door, / just open it. it’s a door. / that is how doors work.
```

Обратите внимание на `it’s` — там типографский апостроф (U+2019, байты `E2 80 99`), не ASCII.
Это важно для сравнения байт-в-байт: литерал в тесте должен содержать именно его.

## Что именно читает оракул: CLI и one-shot

`zstd -d -c` читает **v0.4 – v0.8** и выдаёт 239 байт, совпадающие с `block.txt`.

`zstd -d -c` **не читает v0.1 – v0.3**: печатает `Decoding error (36) : Version not supported`.
Это ограничение upstream, а не порча фикстуры. У CLI единственный путь распаковки —
`ZSTD_decompressStream`, а `ZSTD_decompressLegacyStream` в `lib/legacy/zstd_legacy.h` для версий
1–3 явно возвращает `ERROR(version_unsupported)`. One-shot путь
(`ZSTD_decompress` → `ZSTD_decompressLegacy`) для версий 1, 2, 3 настоящие case'ы имеет.

Поэтому для гейта собран маленький one-shot оракул из того же `libzstd.a`:

```sh
R=$HOME/.cache/rrl-zstd-ref/1.6.0-legacy
make -C "$R/lib" libzstd.a ZSTD_LEGACY_SUPPORT=1 -j3
cc -O2 -I"$R/lib" scripts/legacy-oneshot.c "$R/lib/libzstd.a" -pthread \
   -o "$R/programs/legacy-oneshot"
```

Он читает все восемь версий; для v0.4–v0.8 совпадает с CLI. Гейт:

```sh
sh scripts/legacy-fixtures-parity.sh
RRL_LEGACY_ORACLE=/path/to/reader sh scripts/legacy-fixtures-parity.sh
```

## Чего оракул не даёт

Он **читает**, но не **пишет** legacy. Старых энкодеров в upstream нет — только декодеры в
`lib/legacy/`. Придумать кадр нельзя: он должен быть настоящим, иначе тест проверит нашу же
фантазию. Для всех восьми версий настоящие кадры есть в `tests/legacy.c` 1.6.0; искать их в
архивах не нужно.
