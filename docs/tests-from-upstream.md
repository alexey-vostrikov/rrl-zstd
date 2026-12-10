# Что взято из чужих тестов

Четыре источника: zlib 1.3.1, lz4 1.10.0, `lz4_flex` 0.14.2, `flate2` 1.1.11. Ниже — по каждому,
что перенесено, откуда именно, что изменено при переносе и что осталось за бортом с причиной.
Описание «у нас нет декодеров» устарело: lz4 и gzip-инфлятор появились, поэтому чужие
декодерные наборы теперь переносятся, а не отбрасываются.

Источники закреплены в `~/.cache`: `lz4-src` (1.10.0), `zlib-src/zlib-1.3.1`,
`rrl-zstd-ref/1.6.0` (эталонный zstd). Дерево lz4 раньше жило в `/tmp` и исчезало.

## lz4 1.10.0

### Генератор корпуса

`ruzstd/tests/common/datagen.rs` — построчный порт `tests/datagen.c`. Тождественность проверена
против C по восьми конфигурациям: `RDG_genBuffer` на `(4096, P0/P50/P100, seed 1)`,
`(70000, P80, 7)`, `(1000000, P90, 42)` и `RDG_genOut` на `(200000, P70, 3)`, `(300000, P0, 9)`,
`(500000, P100, 5)`, `(1000000, P50, 11)` — байт в байт. Два подводных камня, на которых порт
сначала разошёлся, оба помечены в коде:

* `RDG_RANDLENGTH` в ветке «короткая длина» берёт **второе** слово генератора, а не переиспользует
  первое;
* `RDG_genOut` ограничивает вызов для словаря его размером (`RDG_genBlock(buff, RDG_DICTSIZE, 0, …)`),
  а не всем буфером.

### Энкодер: `tests/lz4_upstream.rs`, 8 проверок

Свойства из `tests/fuzzer.c`, которые проверяют энкодер и не требуют распаковки:

| свойство | откуда |
| --- | --- |
| сжимаемый блок обязан уменьшиться | `FUZ_CHECKTEST(cSize < srcSize)` |
| буфер ровно нужного размера работает, на байт меньше — отказ | блок «Compression with limited output size» |
| несжимаемый блок пишется сырым (бит 31) | поведение `LZ4F` при `cSize >= srcSize - 1` |
| два прогона совпадают | отсутствие скрытого состояния между вызовами |
| отрицательный уровень = acceleration, ≥ `LZ4HC_CLEVEL_MIN` — отказ | `LZ4F_selectCompression` |
| FLG/BD/content size/checksum | заголовок кадра, `lz4_Frame_format.md` |

Побайтные эталоны — `tests/fixtures/lz4/` (10 файлов, 5 корпусов × check/nocheck), сгенерированы
бинарём эталона; перегенерация — игнорируемый тест `regenerate` с `LZ4_REF_BIN`.

### Декодер: `tests/lz4_decoder.rs`, 16 проверок

| проверка | откуда / что изменено |
| --- | --- |
| эталонные кадры декодируются в свой корпус (5 корпусов × check/nocheck) | round trip `fuzzer.c`, но вход — байты эталона, а не нашего энкодера |
| наш энкодер ↔ наш декодер на границах блоков 0…1 МиБ | `fuzzer.c` `roundTripTest`; добавлены размеры вокруг 64 КиБ |
| кадр без content size | `frametest.c`; поле необязательно |
| склеенные кадры декодируются оба | `LZ4IO_decompressMultipleFrames` |
| skippable-кадр пропускается | `LZ4IO_isSkippableMagicNumber` |
| битые header/block/content checksum | `FUZ_CHECKTEST` на порчу входа |
| обрезка кадра | `decompress-partial`-ветка `fuzzer.c`, но без target-контракта (см. ниже) |
| stored-блоки | `fuzzer.c`, ветка несжимаемого блока |
| блок шире буфера — ошибка | `LZ4_decompress_safe` отрицательный счёт |
| **канарейка**: блок пишет только `n` байт, `dst[n..]` не тронут | `FUZ_CHECKTEST(decodedBuffer[targetSize] != sentinel)` из `fuzzer.c`; здесь проверяется весь хвост буфера, а не один байт |
| блок ровно в `n` байт помещается, в `n-1` — ошибка | `LZ4_decompress_safe` контракт ёмкости |
| **случайные размеры блоков** от PRNG, 24 прогона до 256 КиБ | `fuzzer.c` берёт размеры из генератора; фиксированные seed оставляют целые классы длин непроверенными |
| **каждый префикс кадра отвергается** | замена `frametest.c` partial I/O у API без потока (см. ниже) |
| кадр с `dictID` отвергается по имени с этим id | `LZ4_loadDict`/`LZ4F` dictID (см. ниже) |

### `LZ4_decompress_safe_partial` — не реализована, закрыто с замером

Контракт из `tests/decompress-partial.c`: блок сжимается, затем `srcSize` пробегает
`cmpSize..cmpSize+10` — то есть **больше** настоящего размера блока, — `targetOutputSize = srcLen`,
`dstCapacity = 2048`; требуется `result == srcLen` и совпадение всех байт. Это работает только
потому, что декодер останавливается ровно на target и не читает хвост. `lz4.h:308` добавляет
Note 5: если `srcSize` больше блока, target **обязан** быть ≤ распакованного размера, иначе
«silent corruption».

Замеры, почему в CLI этого нет:

* `grep -c decompress_safe_partial` по `~/.cache/lz4-src/programs/` — **0**;
* по `~/.cache/rrl-zstd-ref/1.6.0/programs/` — **0**; `FIO_decompressLz4Frame` вызывает только
  `LZ4F_decompress` (`fileio.c:3082`), а он передаёт точный размер блока из кадра;
* наш `decompress_lz4` читает кадр целиком и отдаёт блоку ровно его байты из заголовка.

API с target-параметром означал бы остановку внутри последовательности, частичное копирование
совпадения и новую ветку ошибок — без единого вызывающего. Поэтому функция не добавлялась;
контракт «лишние байты после блока» сознательно не поддержан: кадр их не даёт.

### Внешние словари `LZ4_loadDict` — отказ по имени, решение окончательное

`LZ4_loadDict` — **энкодерный** API: словарь делает историей для последующего сжатия. В кадре
переносятся только байты и необязательный `dictID`, самого словаря там нет. На приёме словарь
может дать только пользователь. Эталонный zstd этого не делает: `FIO_decompressLz4Frame` зовёт
`LZ4F_decompress(..., NULL)` (`fileio.c:3082`), то есть `dctx->dict` не выставляется, и `dictID`
ни с чем не сверяется. Наш декодер на кадре с ненулевым `dictID` возвращает
`Error::DictionaryNotSupported { id }` — отказ называет id, а не притворяется, что словаря не
нужно. Это строже эталона (он бы декодировал без истории и упал максимум на checksum), но
принимает/отвергает те же кадры, которые реально используют словарь.

История связанных блоков (до 64 КиБ) — другое: она поддержана
`decompress_block_using_dict` и покрыта канарейкой на втором и последующих блоках.
Тест `a_frame_naming_a_dictionary_is_refused_by_id` строит кадр с `dictID` и проверяет именно
именованный отказ.

### `decompress_fast` — у нас один режим, и это safe

`LZ4_decompress_fast` — устаревший API без проверки границ; кадровый путь `LZ4F_decompress`
использует safe-декодер. Здесь ровно один декодер: каждая запись проверяется по длине `dst`,
поэтому «рядом с fast» ставить нечего. Проверки `a_block_one_byte_short_is_refused` и канарейка
фиксируют именно checked-семантику.

### Частичный ввод-вывод (`frametest.c`) — нет потокового API

`frametest.c` кормит `LZ4F_decompress` по нескольку байт за вызов и проверяет все промежуточные
состояния. Наш `decompress` принимает `&[u8]`: потокового состояния нет (и CLI читает файл
целиком — это записано в `decompress_lz4`). Перенести пошаговую подачу без написания state machine
нельзя. Наблюдаемое свойство, которое важно для `-t`, — «обрезок не должен сходить за успех» —
закреплено тестом `every_prefix_of_a_frame_is_refused` для lz4 и таким же тестом для gzip.

## zlib 1.3.1

### Сжимающая половина: `tests/deflate_upstream.rs`, 4 проверки

* диапазон уровней `1..=9` и отказ на 0/10/19 — `test/example.c`;
* потолок `compressBound` (`len + (len>>12) + (len>>14) + (len>>25) + 13`) на тексте и на шуме;
* повторный вызов даёт те же байты;
* пустой вход — ровно `03 00`.

### `test/example.c`: что взято и что нет

`inflateInit` в `example.c` — это zlib-wrapper, а эталонный zstd просит у zlib только gzip:
`inflateInit2(15 + 16)` в `FIO_decompressGzFrame`. Поэтому переносить zlib-wrapper буквально
некуда.

| проверка `example.c` | перенесено? | где / почему нет |
| --- | --- | --- |
| `test_inflate` (`hello, hello!`) | да, в gzip-обёртке | `example_cs_hello_round_trips` в `tests/gzip_upstream.rs` |
| `test_large_inflate` | по свойству | большие потоки — фикстуры `good-file.gz` и round trip всех уровней в `tests/gzip_decoder.rs`; пошаговый вывод в API отсутствует |
| `test_sync` | нет | `inflateSync` не реализован; эталонный zstd его не вызывает |
| `test_dict_inflate` | нет | preset dictionary — поле zlib-wrapper (`FDICT`); в gzip его нет и эталон его не задаёт |
| `test_gzio` | нет | API `gzopen/gzread`, не наш уровень |
| `test_deflate`, `test_large_deflate` | по выходу | побайтные фикстуры `tests/gzip_zlib.rs` (уровни 1/6/9, slide, stored, пустой вход) |
| `test_flush` | нет | `Z_SYNC_FLUSH` посреди потока; `FIO_compressGzFrame` пишет `Z_NO_FLUSH` и заканчивает `Z_FINISH` |
| `test_dict_deflate` | нет | `deflateSetDictionary`; gzip-путь эталона словарь не ставит |
| `test_compress` | нет | `compress()`/`uncompress()` — zlib-wrapper, см. выше |

### `test/infcover.c`: декодер, `tests/gzip_upstream.rs`, 6 проверок

`infcover.c` подаёт `inflate` вручную собранные битовые потоки и сверяет точный `strm->msg`.
Его deflate-векторы — raw (`windowBits = -15`), а наш декодер читает только gzip-контейнер
(эталон просит `15 + 16`). Поэтому каждый вектор обёрнут в gzip-заголовок и трейлер; байты
deflate — upstream'ные, без изменений. Для принимаемых векторов трейлер несёт CRC32 и длину,
которые посчитал сам zlib, — так контейнер проверяет и байты, а не только «не было ошибки».

| что | сколько | как перенесено |
| --- | --- | --- |
| `try()` из `cover_inflate`/`cover_fast`, отвергаемые zlib | 17 векторов | один тест `the_crafted_streams_infcover_rejects_fail_the_same_way`; сверяется текст `strm->msg` |
| те же, принимаемые zlib | 12 векторов | `the_crafted_streams_infcover_accepts_decode_the_bytes_zlib_did`; длина + CRC32 из zlib |
| `cover_wrap`: неверный метод, reserved FLG, `bad header crc`, валидный `FHCRC` | 4 случая | `the_gzip_header_cases_from_infcover_are_checked` |
| необязательные поля FEXTRA/FNAME/FCOMMENT + FHCRC | 1 кадр | `optional_header_fields_are_skipped`; в `infcover` они проходятся только внутри вектора с битым CRC |
| обрезки | все префиксы двух членов (непустой и пустой) | `every_prefix_of_a_member_is_refused` |

Три принимаемых вектора (`very common case`, `contiguous and wrap around window`,
`copy direct from output`) в `infcover` оставляют хвост в `unused_data`; `try()` его игнорирует,
а gzip-трейлер обязан начинаться сразу за потоком, поэтому в тесте взяты только реально
прочитанные zlib байты (7, 14 и 4 соответственно) — это отмечено в таблице `ACCEPTED`.

**Не перенесено из `infcover.c`:**

* `cover_support`, `cover_wrap` (не-gzip часть), `cover_back`, `cover_trees` — `inflatePrime`,
  `inflateCopy`, `inflateBack`, `inflateSync`, `inflate_table` напрямую, лимиты памяти и
  zlib-wrapper (`adler32`, окно 256 байт) не входят в наш API; их ошибки достигаются
  векторами выше там, где это тот же код;
* `inflate_fast` как отдельный путь — у нас его нет (меняется скорость, не результат); его
  векторы `cover_fast` перенесены через обычный декодер;
* resumable-состояния (`Z_TREES`, `Z_BLOCK`) — API без потока.

### Две ошибки, которые нашлись при переносе

1. **FHCRC считался без magic.** `read_header` брал CRC32 от байтов после magic, а zlib
   (`CRC2(state->check, hold)` в `inflate.c`) и RFC 1952 — включая magic. Валидный член из
   `cover_wrap` («check gzip length», хранит `0x261d`) наш декодер отвергал бы. Исправлено;
   ловят `the_gzip_header_cases_from_infcover_are_checked` и
   `optional_header_fields_are_skipped`.
2. **Фиксированная таблица расстояний собиралась из 30 кодов.** Два незаполненных слота
   оставались `{op: 0, val: 0}` и читались как расстояние 0, что упиралось в debug-assert
   вместо `invalid distance code`. В zlib `dext[30..32] = 64`, то есть символы 30/31 —
   заведомо неверные коды (`inffixed.h`: два `{64,5,0}`). Таблица теперь строится из 32 кодов,
   а незаполненные слоты `tables::build` — всегда `Code::INVALID`. Ловит вектор `2 7e ff ff`
   («invalid distance code»).

## lz4_flex 0.14.2 — только формат кадра

Перенесены утверждения о заголовке кадра (версия, флаг content size, флаг checksum, BD = 64 КиБ,
поле размера) — тест `the_frame_header_says_what_it_should`. Его собственные тесты
(`src/block/compress.rs`, `decompress*.rs`, `fastcpy*.rs`) — round trip через его же декодер и
проверки внутренних помощников (`count_same_bytes`), которых у нас нет. Кадрового модуля в
0.14.2 в поставке крейта нет вовсе.

## flate2 1.1.11 — своих тестов не переносим, фикстуры используем

`tests/` flate2 — `gunzip.rs`, `gzip-read-errors.rs`, `corrupt-input`, `capabilities.rs`,
`write-after-finish.rs`, `good-file.gz`, `multi.gz`. Это про чтение gzip (ошибки, частичные
записи, многокамерные файлы); декодер у нас теперь есть, но сами проверки flate2 — round trip
через `miniz_oxide` и его же API. Полезное взято как **данные**: `good-file.gz` (многомегабайтный
регресс) и `multi-member.gz` декодируются в `tests/gzip_decoder.rs`.

## Мутационная проверка перенесённых тестов

Каждая новая проверка обязана краснеть от своей мутации декодера. Ниже — 22 мутации, каждая
краснит ровно названный тест (прогон — `cargo test --features cli,lzma,lz4,zlib --test <target>
<фильтр>` в том же контейнере; исходники восстанавливались после каждой):

| # | мутация | краснеет |
| --- | --- | --- |
| L1 | lz4: сняты обе проверки границы выхода (`after_literals > oend` и `match_end + LASTLITERALS`) | `a_block_one_byte_short_is_refused` |
| L2 | lz4: запись одного байта за `after_literals` | `a_block_touches_only_the_bytes_it_reports` |
| L3 | lz4: `HISTORY_SIZE` 1 КиБ вместо 64 КиБ | `random_block_sizes_round_trip` |
| L4 | lz4: `dictID != 0` больше не отвергается | `a_frame_naming_a_dictionary_is_refused_by_id` |
| L5 | lz4: короткое u32-поле читается как 0 | `every_prefix_of_a_frame_is_refused` |
| G1 | inflate: снята сверка `LEN`/`NLEN` | `the_crafted_streams_infcover_rejects_…` |
| G2 | inflate: `BTYPE=3` декодируется как fixed | то же |
| G3 | inflate: снята проверка `distance > produced` | то же |
| G4 | inflate: принимаются reserved FLG | `the_gzip_header_cases_from_infcover_are_checked` |
| G5 | inflate: пропущена сверка FHCRC | то же |
| G6 | inflate: fixed-таблица из 30 кодов + `Code::default()` в пустых слотах | `the_crafted_streams_infcover_rejects_…` |
| G7 | inflate: принимается >286 length / >30 distance символов | то же |
| G8 | inflate: принимается код без end-of-block | то же |
| G9 | inflate: принимается неверный distance-код | то же |
| G10 | inflate: принимается неверный literal/length-код | то же |
| G11 | inflate: `invalid code lengths set` подменён на `invalid literal/lengths set` | то же |
| G12 | inflate: `invalid bit length repeat` подменён | то же |
| G13 | inflate: подменён `invalid literal/lengths set` | то же |
| G14 | inflate: подменён `invalid distances set` | то же |
| G15 | inflate: каждое совпадение длиннее на 1 байт | `the_crafted_streams_infcover_accepts_…` |
| G16 | inflate: FEXTRA не пропускается | `optional_header_fields_are_skipped` |
| G17 | inflate: короткий трейлер читается как нули | `every_prefix_of_a_member_is_refused` |

## Итог

| проект | файлов тестов у нас | тестовых функций | чего не хватает, чтобы взять больше |
| --- | --- | --- | --- |
| lz4 1.10.0 | 2 (+ генератор) | 8 энкодер + 16 декодер, 10 эталонных кадров | `destSize`, LZ4HC, `decompress_safe_partial` (закрыто выше), внешние словари (закрыто выше), потоковый `LZ4F_decompress` |
| zlib 1.3.1 | 3 | 4 deflate + 10 gzip-фикстур + 6 gzip_zlib + 6 gzip_upstream | `inflate_fast`, resumable states, `inflateSync`, zlib-wrapper, preset dictionary |
| lz4_flex 0.14.2 | (в `lz4_upstream.rs`) | 1 | — |
| flate2 1.1.11 | 0 | 0 (фикстуры — в `gzip_decoder.rs`) | — |

Полный прогон на `b1a41c7` + этой работе: **550 passed**, 0 failed (было 539; +5 в
`lz4_decoder`, +6 в `gzip_upstream`).

## Эталон для CLI-тестов: как смонтировать и как читать счёт

`ruzstd/tests/cli.rs` сверяет кадры и сообщения с бинарём zstd 1.6.0, когда он есть. Это
локальный артефакт, а не зависимость: без него четыре теста раньше делали `return` после
`eprintln!`, который `cargo test` показывает только под `--nocapture`. Поэтому «13 наборов,
0 failed» внутри контейнера не доказывало ни одной сверки. Теперь каждый тест, которому нужен
эталон, сообщает об этом в общий счётчик, а счётчик печатается при выходе тестового процесса:

```
сверок с эталоном: 6, пропущено 0
сверок по раскладкам: 6 single + 0 mt
```

`сверок` — число тестов, которые действительно получили пригодный эталон; `пропущено` — число
тех, кто без него обошёлся. Вторая строка делит успешные сверки по раскладке эталона. Без
однопоточного эталона первая строка выглядит как `сверок с эталоном: 0, пропущено 6` (шесть
тестов: словарь, patch, два `--fast`, `--zstd=` и `--target-compressed-block-size`), а
`tests/mt_layout.rs` падает, потому что ему нужны оба эталона. Числа берутся из фактических
счётчиков, а не из констант в скрипте.

### Сборка эталона под glibc контейнера

Хостовый бинарник требует `GLIBC_2.38` и в `rust:1.99.1-bullseye` не запускается. Нужен бинарник,
собранный в том же образе, и обязательно **без** многопоточности: многопоточный `zstd` режет кадр
на задания, и его байты — не тот эталон, с которым сравнивается этот порт.

```sh
mkdir -p ~/.cache/rrl-zstd-ref/build-bullseye
cp -r ~/.cache/rrl-zstd-ref/1.6.0/{lib,programs,Makefile} ~/.cache/rrl-zstd-ref/build-bullseye/

docker run --rm -v ~/.cache/rrl-zstd-ref/build-bullseye:/src -w /src -u 1000:1000 \
    rust:1.99.1-bullseye bash -c 'make -C programs -j8 zstd-nomt'

# Тесты ищут <каталог>/zstd, а make -C programs кладёт бинарник в programs/zstd.
ln -sf programs/zstd ~/.cache/rrl-zstd-ref/build-bullseye/zstd
```

Важно: `ZSTD_MULTITHREAD=0` — переменная CMake, Makefile её не читает. Рецепт
`make zstd ZSTD_MULTITHREAD=0` молча собирает **многопоточный** бинарник; в нём есть `-T#` и
`pthread`, и сверки `--fast` тогда пропускаются с `Multithreaded`. Цель Makefile — `zstd-nomt`
(в каталоге `programs`), и только она убирает `-T#` из `--help` и `worker threads` из `-vvvv`.

Проверка, что бинарник действительно однопоточный:

```sh
~/.cache/rrl-zstd-ref/build-bullseye/programs/zstd --help | grep -c -- '-T#'   # 0
ldd ~/.cache/rrl-zstd-ref/build-bullseye/programs/zstd | grep pthread          # пусто
```

### Прогон с эталоном

Контейнер запускается с `-e HOME=/tmp`, поэтому тесты по умолчанию ищут
`/tmp/.cache/rrl-zstd-ref/1.6.0/zstd` и `/tmp/.cache/rrl-zstd-ref/build-mt/zstd`.
Монтировать надо каталоги, в которых лежит `zstd` (симлинк на `programs/zstd`):

```sh
docker run --rm -v "$PWD:/w" -v rrl-cargo-bullseye:/cargo \
  -v ~/.cache/rrl/target-cli:/target -w /w -u 1000:1000 -e HOME=/tmp \
  -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
  -v "$HOME/.cache/rrl-zstd-ref/build-bullseye:/tmp/.cache/rrl-zstd-ref/1.6.0:ro" \
  -v "$HOME/.cache/rrl-zstd-ref/build-mt:/tmp/.cache/rrl-zstd-ref/build-mt:ro" \
  rust:1.99.1-bullseye bash -c \
  'cargo test --features cli,lzma,lz4,zlib --no-fail-fast'
```

Ожидаемый хвост: `test result: ok`; `cli.rs` печатает `сверок с эталоном: 6, пропущено 0` и
`сверок по раскладкам: 6 single + 0 mt`, `mt_layout.rs` — ещё `6` и `3 single + 3 mt`. Итого 12
сверок: 9 single + 3 mt. Без `build-mt` `tests/mt_layout.rs` падает с путями, которые он искал.

### Гейт `scripts/tests.sh`

Скрипт собирает через `scripts/build.sh test`, суммирует счётчики всех тестовых бинарников и
печатает общий итог с разбивкой:

```
tests: сверок с эталоном: 12, пропущено 0 — 9 single + 3 mt
```

Он падает, если не напечатан ни один счёт, если в разбивке нет ни одной MT-сверки, если итог не
равен разбивке или если что-то было пропущено. По умолчанию он монтирует оба эталона:
`~/.cache/rrl-zstd-ref/build-bullseye` в `/tmp/.cache/rrl-zstd-ref/1.6.0` и
`~/.cache/rrl-zstd-ref/build-mt` в `/tmp/.cache/rrl-zstd-ref/build-mt`.

```sh
sh scripts/tests.sh                              # оба эталона, если они собраны
RRL_MT_REFERENCE_MOUNT=none sh scripts/tests.sh  # MT-тест обязан упасть, а не пропустить
RRL_REFERENCE_MOUNT=none sh scripts/tests.sh     # тоже падение: эталонов нет
```

`RRL_ZSTD_REF` и `RRL_ZSTD_REF_MT` переопределяют пути к бинарникам внутри контейнера;
`RRL_REFERENCE_MOUNT` и `RRL_MT_REFERENCE_MOUNT` — каталоги на хосте, которые монтируются в
`/tmp/.cache/rrl-zstd-ref/1.6.0` и `/tmp/.cache/rrl-zstd-ref/build-mt`.

### Четыре состояния эталона

`reference()` возвращает одно из четырёх, и тесты больше не смешивают их:

| состояние | что делает тест |
| --- | --- |
| файла нет | пропуск, счётчик `пропущено` растёт, прогон зелёный |
| файл есть, но не запускается / не называет себя zstd | **паника** с путём и причиной |
| запускается, но многопоточный | `--fast`-сверки пропускаются; остальные сверяются |
| запускается, однопоточный | сверка, счётчик `сверок` растёт |

Проверка fail-fast: пустой файл на месте эталона даёт
`эталон ... есть, но не запускается: Exec format error`, а бинарник под чужую glibc —
`эталон ... есть, но не запускается: ... version 'GLIBC_2.38' not found`. Оба случая — красный
прогон, а не зелёный пропуск.
