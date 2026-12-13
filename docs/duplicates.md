# Дубликаты ruzstd: что обобщать, а что нет (ZSTD-2.6)

Точка отсчёта — `70dbaa8` (числа из `docs/metrics-baseline.md`), работа — на `d7a6d23`.
Инструмент — `cargo-dupes 0.2.1`; артефакты — `target/metrics/dupes*.txt`, `dupes-final-report.txt`.

## Что измерено

| снимок | команда | единиц | точных групп | точных строк | % |
|---|---|---:|---:|---:|---:|
| `70dbaa8` | `--exclude-tests` | 1195 | 51 | 742 | 2.4 % (из 31 222) |
| `d7a6d23`, до работы | `--exclude-tests` | 1195 | 51 | 742 | 2.4 % (из 31 231) |
| `d7a6d23`, тесты вычищены | `--exclude-tests --exclude tests` | 1166 | 50 | 730 | 2.4 % (из 30 609) |
| **итог ZSTD-2.6** | `--exclude-tests --exclude tests` | **1095** | **33** | **368** | **1.2 % (из 30 336)** |

Почти-точные на итоге: 15 групп (31 единица, 271 строка), 0.9 % — не менялись: работа
касалась только точных групп.

Числа сравнимы только при одинаковом исключении тестов. Строка `d7a6d23` с одним
`--exclude-tests` отличается от итоговой не только кодом, но и тем, что в неё попадают
внешние тестовые модули (ниже).

## 51 группа: класс и решение

Классы: **а** — намеренный перенос/структура эталона, не обобщаем; **б** — наш повтор,
обобщён; **в** — тестовый код; **г** — совпадение формы, не дубликат. Четвёртый класс
нужен потому, что `cargo-dupes` нормализует имена полей, методов и литералы: `self.a.len()`
и `self.b.len()` дают один отпечаток, хотя это разные операции. Записывать их в «б» значило
бы обещать обобщение, которого не будет.

| № | файлы и строки | членов | строк | класс | решение |
|---:|---|---:|---:|---|---|
| 1 | `decoding/errors.rs`: 88-90, 262-264, 268-270, 385-387, 391-393, 397-399, 403-405, 409-411, 457-459, 554-556, 560-562, 893-895, 905-907, 911-913, 996-998, 1002-1004, 1008-1010, 1136-1138, 1142-1144, 1148-1150, 1191-1193, 1296-1298, 1330-1332, 1456-1458, 1462-1464, 1468-1470, 1497-1499 | 27 | 81 | b | обобщён: `impl_from!` — b57f371 |
| 2 | `encoding/match_generator.rs`: 304-306, 310-312, 316-318, 327-329, 332-334, 337-339, 347-349, 352-354, 357-359, 369-371, 395-397, 401-403, 407-409, 413-415, 419-421 | 15 | 45 | b | обобщён: `counter!` без аргумента — 2e5fa91 |
| 3 | `decoding/errors.rs`: 213-215, 256-258, 379-381, 746-748, 752-754, 899-901, 1058-1060 | 7 | 21 | b | обобщён: `impl_from!` с именем варианта — 4ce395a |
| 4 | `decoding/frame_decoder.rs`: 1138-1140; `decoding/decode_buffer.rs`: 52-54, 201-203; `encoding/match_generator.rs`: 3674-3676; `encoding/frame_compressor.rs`: 2312-2314, 2317-2319; `fse/fse_encoder.rs`: 115-117 | 7 | 21 | г | совпадение формы у разных типов; общего владельца нет |
| 5 | `encoding/match_generator.rs`: 322-324, 342-344, 363-365, 382-384, 425-427 | 5 | 15 | b | обобщён: `counter!(n)` — e7389e7 |
| 6 | `encoding/frame_compressor.rs`: 855-857, 864-866, 1320-1322; `encoding/opt.rs`: 282-284, 301-303 | 5 | 15 | г | сеттеры разных полей у разных типов; макрос-сеттер не оправдан |
| 7 | `decoding/errors.rs`: 79-84, 1049-1054, 1163-1168, 1257-1262, 1310-1315 | 5 | 30 | b | обобщён: `impl_source!`, один вариант — 8374274 |
| 8 | `cli/mt_pool/tests.rs`: 133-135, 247-249, 487-489, 551-553 | 4 | 12 | в | тестовый код; исключён `--exclude tests` |
| 9 | `encoding/frame_compressor.rs`: 2302-2304, 2307-2309, 2326-2328, 2331-2333 | 4 | 12 | г | аксессоры разных полей и разных типов |
| 10 | `encoding/match_generator.rs`: 3474-3476, 3478-3480, 3499-3501; `encoding/frame_compressor.rs`: 907-909 | 4 | 12 | г | сеттеры/делегаты разных типов |
| 11 | `decoding/frame_decoder.rs`: 380-382, 389-391, 398-400 | 3 | 9 | b | общий `legacy_frame()` — e117257; остаётся форма трёх именованных аксессоров |
| 12 | `cli/main.rs`: 1806-1806, 1834-1834, 1858-1858 | 3 | 3 | b | общий `path_error()` — 6772aa2 |
| 13 | `decoding/frame.rs`: 396-398, 404-406, 409-411 | 3 | 9 | г | три именованных битовых аксессора; разные биты, публичный API |
| 14 | `decoding/streaming_decoder.rs`: 143-145; `decoding/frame_decoder.rs`: 351-353; `io_nostd.rs`: 174-176 | 3 | 9 | г | сеттеры разных полей у разных типов |
| 15 | `decoding/errors.rs`: 934-941, 1082-1089, 1378-1385 | 3 | 24 | b | обобщён: `impl_source!`, три варианта — 6849315 |
| 16 | `encoding/match_generator.rs`: 3636-3638; `encoding/deflate/mod.rs`: 595-597 | 2 | 6 | а | `Deflater::put_byte` — перенос zlib; не трогаем |
| 17 | `xxhash64.rs`: 186-188; `encoding/match_generator.rs`: 3428-3430 | 2 | 6 | г | делегат трейта и аксессор; общего нет |
| 18 | `encoding/mod.rs`: 156-158; `fse/fse_encoder.rs`: 230-232 | 2 | 6 | г | разные операции с одинаковой формой |
| 19 | `encoding/opt.rs`: 70-76, 79-85 | 2 | 14 | b | общая формула `code(...)` — 3bef0f5; остаются две именованные обёртки |
| 20 | `encoding/frame_compressor.rs`: 1302-1304, 1309-1311 | 2 | 6 | г | два `Option::replace` у разных полей |
| 21 | `cli/main.rs`: 3375-3377, 3396-3398 | 2 | 6 | г | два именованных предиката над разными `enabled` |
| 22 | `decoding/streaming_decoder.rs`: 105-107; `io_nostd.rs`: 178-180 | 2 | 6 | г | `get_ref` у разных типов |
| 23 | `encoding/parameters.rs`: 175-180, 183-188 | 2 | 12 | b | `uses_opt_parser` делегирует — dee5c60 |
| 24 | `encoding/opt.rs`: 527-534, 538-545 | 2 | 16 | г | два кортежных геттера разных полей |
| 25 | `decoding/errors.rs`: 199-209, 339-349 | 2 | 22 | b | обобщён: `impl_source!`, шесть вариантов — 64f4a3c |
| 26 | `xxhash64.rs`: 182-184; `encoding/match_generator.rs`: 3432-3434 | 2 | 6 | г | делегат трейта и аксессор; общего нет |
| 27 | `cli/args.rs`: 1802-1804, 1841-1843 | 2 | 6 | b | общий `overflow_u32` — b55b9ea |
| 28 | `encoding/match_generator.rs`: 375-378, 388-391 | 2 | 8 | b | обобщён: `counter!` с двумя счётчиками — 39b1506 |
| 29 | `blocks/block.rs`: 19-26; `decoding/errors.rs`: 1197-1204 | 2 | 16 | г | `Display` разных enum с разными строками |
| 30 | `encoding/match_generator.rs`: 3503-3505, 3511-3513 | 2 | 6 | г | делегаты разных методов |
| 31 | `decoding/errors.rs`: 473-485; `bit_io/bit_reader.rs`: 111-132 | 2 | 35 | г | `Display` разных ошибок с разными строками |
| 32 | `huff0/huff0_decoder.rs`: 447-450; `fse/fse_decoder.rs`: 359-362 | 2 | 8 | b | общий `common::highest_bit_set` — 409bcda |
| 33 | `encoding/frame_compressor.rs`: 1237-1239; `fse/fse_decoder.rs`: 26-28 | 2 | 6 | г | геттер и состояние FSE; общего нет |
| 34 | `encoding/frame_compressor.rs`: 2467-2469, 2472-2474 | 2 | 6 | г | два предиката фазы; публичный API |
| 35 | `encoding/match_generator.rs`: 1590-1592, 1855-1857 | 2 | 6 | а | пара стратегий fast/dfast; разделение повторяет `zstd_fast.c`/`zstd_double_fast.c` |
| 36 | `encoding/match_generator.rs`: 1670-1675, 1681-1686 | 2 | 12 | а | та же пара стратегий; `FlatWindow` намеренно различает fast и dfast |
| 37 | `encoding/match_generator.rs`: 947-949, 2196-2198 | 2 | 6 | г | однострочный `base += amount` у двух разных структур |
| 38 | `decoding/ringbuffer.rs`: 30-39; `bit_io/bit_writer.rs`: 20-27 | 2 | 18 | г | конструкторы разных типов; общая только форма инициализации |
| 39 | `cli/main.rs`: 2859-2875, 2908-2923 | 2 | 33 | b | общий `decompress_whole` — 48be8c6 |
| 40 | `decoding/legacy.rs`: 1079-1083, 1106-1110 | 2 | 10 | b | общий `corrupt_v07_header` — 3115146 |
| 41 | `encoding/match_generator.rs`: 1403-1405, 1413-1415 | 2 | 6 | b | общий `read_word::<N>` — 41a9bbd; остаются две типизированные обёртки |
| 42 | `encoding/match_generator.rs`: 7286-7301, 8198-8213 | 2 | 32 | а | пара стратегий fast/dfast; отдельные входы повторяют C |
| 43 | `encoding/match_generator.rs`: 3491-3493, 3495-3497 | 2 | 6 | г | prefix/history — разные флаги и разные понятия |
| 44 | `encoding/match_generator.rs`: 7270-7279, 8182-8191 | 2 | 20 | а | пара стратегий fast/dfast; отдельные входы повторяют C |
| 45 | `blocks/sequence_section.rs`: 90-92, 95-97 | 2 | 6 | г | два именованных извлекателя поля; публичный API |
| 46 | `fse/fse_encoder.rs`: 904-908; `fse/fse_decoder.rs`: 367-371 | 2 | 10 | b | общий `fse::next_position` — 5865b2c |
| 47 | `decoding/lz4/mod.rs`: 586-591; `encoding/lz4/mod.rs`: 386-391 | 2 | 12 | b | общий `xxhash32::xxh32` — 4611cdf; это обёртка, не C-алгоритм |
| 48 | `decoding/streaming_decoder.rs`: 112-114; `io_nostd.rs`: 182-184 | 2 | 6 | г | `get_mut` у разных типов |
| 49 | `decoding/frame_decoder.rs`: 653-662, 684-693 | 2 | 20 | г | два счётчика с одинаковой развилкой legacy/state |
| 50 | `encoding/opt.rs`: 91-97; `fse/fse_encoder.rs`: 515-521 | 2 | 14 | b | общий `common::highbit` — 190fa8e |
| 51 | `decoding/decseqdump.rs`: 31-35; `encoding/blocks/compressed.rs`: 35-39 | 2 | 10 | г | два журнала с разными кортежами; общая только форма `lock`+`push` |

Сумма строк в таблице — 742, как в отчёте `70dbaa8`. Итоговые 33 группы — это 5 групп «а»,
3 остаточные группы «б» (11, 19, 41) и 25 групп «г»; группа 8 («в») выведена из счёта.

## Класс «а»: почему не обобщаем

Кодеки проверены по заголовкам, а не по предположению:

| файл | что это | источник |
|---|---|---|
| `encoding/deflate/mod.rs` | deflate для gzip | zlib 1.3.1, `deflate.c`/`trees.c`, строка в строку |
| `decoding/inflate/mod.rs` | gzip | zlib, `inflate.c` + `inftrees.c` |
| `encoding/lz4/mod.rs` | lz4-блоки | lz4 1.10.0, `LZ4_compress_generic` |
| `decoding/lz4/mod.rs` | lz4-блоки | lz4 1.10.0, `LZ4_decompress_generic` |
| `encoding/lzma.rs` | xz/lzma | `xz-core` — перенос XZ Utils 5.8 |

Точные группы касаются этих файлов только двумя:

* **16** — `Deflater::put_byte` (zlib) и `MatchGeneratorDriver::note_loaded_block`
  (делегат). `put_byte` — часть дословного переноса zlib; менять его ради сходства с
  чужим делегатом нельзя. Оставлено.
* **47** — два `xxh32` в lz4. Это **не** C-алгоритм из `LZ4_*`: обе стороны — шестистрочная
  обёртка над `twox_hash::XxHash32::with_seed(0)` для контрольных сумм кадра. Обёртка
  обобщена в `xxhash32.rs` (4611cdf); сам перенос lz4 не тронут.

Группы **35, 36, 42, 44** — пары fast/dfast в `match_generator.rs`. Это не случайные копии:
файл намеренно держит две стратегии раздельно, как `zstd_fast.c` и `zstd_double_fast.c`
(`ZSTD_compressBlock_fast*` против `..._doubleFast*`). Обобщение стёрло бы, к какому
C-циклу относится расхождение, — а именно по таким парам и ищутся расхождения с эталоном.

## Класс «б»: что обобщено

Каждый коммит отдельный; после каждого собирался release-CLI и гонялся
`REF=/tmp/ref-nomt/zstd OUR=… sh scripts/corpus-parity.sh`.

| группы | коммит | что стало общим |
|---|---|---|
| 1 | `b57f371` | `impl_from!`: 27 одинаковых `From` |
| 2 | `2e5fa91` | `counter!` без аргумента: 15 счётчиков |
| 3 | `4ce395a` | `impl_from!` с именем варианта: 7 `From` |
| 5 | `e7389e7` | `counter!(n)`: 5 счётчиков |
| 7 | `8374274` | `impl_source!`: 5 однорукавных `source` |
| 11 | `e117257` | `legacy_frame()`: один заём заголовка на три аксессора |
| 12 | `6772aa2` | `path_error()`: одна строка ошибки пути |
| 15 | `6849315` | `impl_source!`: 3 трёхрукавных `source` |
| 19 | `3bef0f5` | `code(value, limit, offset, table)` для LL/ML |
| 23 | `dee5c60` | `uses_opt_parser` делегирует `uses_block_splitter` |
| 25 | `64f4a3c` | `impl_source!`: 2 шестирукавных `source` |
| 27 | `b55b9ea` | `OVERFLOW_U32` + `overflow_u32` |
| 28 | `39b1506` | `counter!` с двумя счётчиками: 2 функции |
| 32 | `409bcda` | `common::highest_bit_set` |
| 39 | `48be8c6` | `decompress_whole` + `WholeFormat` |
| 40 | `3115146` | `corrupt_v07_header` |
| 41 | `41a9bbd` | `read_word::<N>` под `read32`/`read64` |
| 46 | `5865b2c` | `fse::next_position` |
| 47 | `4611cdf` | `xxhash32::xxh32` |
| 50 | `190fa8e` | `common::highbit` |

Проверка кадров: `corpus-parity: 90 of 90 byte-identical` после **каждого** коммита;
итоговый лог — `.work/zstd26-corpus-final.log`. Коммит `bc4d74a` — только `cargo fmt`.

Три группы «б» остались в отчёте, потому что обобщена реализация, а не публичное имя:
**11** — три именованных аксессора к разным полям; **19** — `ll_code`/`ml_code` теперь
одна формула, но две именованные обёртки; **41** — `read32`/`read64` теперь один загрузчик,
но две типизированные обёртки. `cargo-dupes` нормализует имена и типы, поэтому видит
обёртки как повтор; второй реализации под ними нет.

## Класс «в»: тесты и `--exclude-tests`

`cargo-dupes --exclude-tests` исключает встроенные `#[cfg(test)]`, но в 0.2.1 **не
заходит** во внешний `mod tests;`. Поэтому в счёт попадали `ruzstd/src/tests/` и
`ruzstd/src/cli/mt_pool/tests.rs`.

| состояние | единиц | групп | строк |
|---|---:|---:|---:|
| `d7a6d23`, без флага | 1911 | 78 | 1305 |
| `d7a6d23`, `--exclude-tests` | 1195 | 51 | 742 |
| `d7a6d23`, `--exclude-tests --exclude tests` | 1166 | 50 | 730 |
| итог, без флага | 1840 | 61 | 943 |
| итог, `--exclude-tests` | 1124 | 34 | 380 |
| итог, `--exclude-tests --exclude tests` | **1095** | **33** | **368** |

Разница `--exclude-tests` без флага: **716 единиц** и на `d7a6d23`, и на итоге. Внешние
тестовые модули добавляют ещё **29 единиц**; из них 20 единиц, 1 группа и 12 строк — это
`cli/mt_pool/tests.rs` (четыре одинаковых `Write::flush`), остальные 9 единиц — `src/tests/`
без точных групп. `--exclude tests` в `scripts/metrics.sh` убирает оба; цифра 1095 — это
число без тестового кода.

## Гейты

Запущено и зелено:

* `scripts/corpus-parity.sh` — 90/90 после каждого коммита и на итоге;
* `cargo check -p ruzstd --features instrumentation` — после каждого изменения счётчиков;
* `cargo check -p ruzstd --no-default-features`, `--features cli,zlib`, `--features cli,lz4`;
* `cargo check -p ruzstd --all-targets --features cli,dict_builder,zlib,lz4,lzma,fuzz_exports`
  (тесты компилируются; единственное предупреждение — уже существовавшее в `tests/cli.rs`);
* `cargo fmt --all -- --check`;
* сборка release-CLI с `cli,lzma,lz4,zlib`;
* `scripts/lz4-parity.sh` — 90 passed, 0 failed;
* `scripts/gzip-parity.sh` — 40 из 40 identical, 40 из 40 decoded;
* `scripts/lzma-parity.sh` — 273 passed, 0 failed;
* `scripts/legacy-fixtures-parity.sh` — 8 из 8.

Отложено из-за мутационной очереди (4 шарда, ~10 из 18 ядер; запуск запрещён условиями
задачи): `scripts/tests.sh`, `cargo mutants`, `scripts/mutqueue.sh`, `scripts/mutshard.sh`,
`cargo llvm-cov` / полный `scripts/metrics.sh`, `cargo clippy`. Также не запускались не
затронутые работой гейты: `scripts/dict-parity.sh`, `scripts/param-grid.sh`,
`scripts/window-slide-parity.sh`, `scripts/patch-from-matrix.sh`, `scripts/large-dictionary.sh`.
Итоговый процент и кадры от них не зависят.

Refs=ZSTD-2.6.
