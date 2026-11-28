# Оракул для legacy-форматов: как собрать и что он умеет

Проверено выполнением. Все команды — в контейнере `rrl-zstd-toolchain:1.99.3`.

## Зачем

`zstd` в образе (`/usr/bin/zstd`, v1.4.8) **не читает legacy-архивы**. На кадре v0.4 он отвечает
`unsupported format`, и в нём есть только символы `ZSTDv05/06/07_findFrameSizeInfoLegacy` — то есть
собран с умолчанием `ZSTD_LEGACY_SUPPORT=5` (поддержка от v0.5 и новее).

Для порта legacy-декодеров нужен независимый оракул, который читает все версии. Его надо собрать.

## Как собрать (работает)

Исходники zstd 1.4.8: `~/.hermes/cache/scratch/zstd-src/`.

```bash
cd ~/.hermes/cache/scratch/zstd-src
docker run --rm --memory=5g --cpus=3 \
  -v /home/avostrikov/.hermes/cache/scratch/zstd-src:/src \
  -w /src/programs -u 1000:1000 \
  rrl-zstd-toolchain:1.99.3 \
  sh -c 'make clean >/dev/null 2>&1; make zstd ZSTD_LEGACY_SUPPORT=1 -j3'
```

Результат: `programs/zstd`, 1 138 760 байт.

**Что НЕ работает** (проверено, не повторять): передавать флаг через `CFLAGS`:

```bash
make zstd CFLAGS="-O2 -DZSTD_LEGACY_SUPPORT=4"   # НЕ РАБОТАЕТ — legacy не появляется
```

Причина: в `programs/Makefile:81` и `lib/Makefile:97` это отдельная переменная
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
| v1.x | `0xFD2FB528` | `common/mod.rs:6` (наш) |

Числа последовательные: `1E`, затем `22`–`28`. Пропущены `1F`, `20`, `21` — таких публичных
форматов не было.

## Первая фикстура: v0.4

В `tests/legacy.c` лежит готовый кадр: `COMPRESSED` (917 байт) и `EXPECTED` (текст). Извлечён в
`~/.hermes/cache/scratch/zstd-src/legacy04.zst`, первые байты `24 b5 2f fd` — LE-число
`0xFD2FB524`, то есть v0.4.

Оракул читает его и выдаёт:

```
snowden is snowed in / he's now then in his snow den / when does the snow end?
goodbye little dog / you dug some holes in your day / they'll be hard to fill.
when life shuts a door, / just open it. it’s a door. / that is how doors work.
```

Обратите внимание на `it’s` — там типографский апостроф (U+2019), не ASCII. Это важно для
сравнения байт-в-байт: литерал в тесте должен содержать именно его.

## Чего оракул не даёт

Он **читает**, но не **пишет** legacy. Старых энкодеров в upstream нет — только декодеры в
`lib/legacy/`. Значит:

- фикстуры для версий, которых нет в `tests/legacy.c`, надо искать извне (архивы 2015–2017 годов);
- придумать кадр нельзя: он должен быть настоящим, иначе тест проверит нашу же фантазию.

Если фикстуры для версии нет — это надо записать прямым текстом в задаче, а не закрывать её
«успешно» на единственной версии.
