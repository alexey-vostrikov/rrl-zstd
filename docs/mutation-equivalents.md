# Известные эквивалентные мутанты и ручной прогон

Мутационный замер **не входит в CI**. Один крупный файл — это около 80 минут на четырёх
шардах, а очередь по всему крейту — часы; гейт с такой ценой либо отключают, либо он
перестаёт запускаться. CI-отчёт (`scripts/metrics.sh`) отвечает на другой вопрос — покрытие,
CRAP, дубликаты, — и тоже не блокирует мерж.

Ручной прогон:

```sh
scripts/mutqueue.sh                                  # очередь по файлам, с места остановки
scripts/mutshard.sh ruzstd/src/fse/fse_encoder.rs 4  # один файл, четыре шарда
```

Обе команды пишут `mutants.out/` в отдельных worktree, копируют результаты в
`~/.cache/rrl/mut-state/out/<файл>/shardN` и печатают итог через
`cargo run -p xtask -- mutants report`. Считать по логу прогона нельзя: `cargo-mutants`
буферизует stdout. Считать по четырём файлам `caught/missed/timeout/unviable.txt`, как это
делает `xtask`, можно и после завершения.

## Что означает «эквивалентный»

Мутант эквивалентен, если **ни один** вход не различает его поведение от исходного: изменённая
строка либо недостижима, либо её результат перезаписывается до чтения, либо две ветви
формально различны, но дают одно и то же. Такой мутант нельзя убить тестом, и его выживание —
не долг тестов.

Это не то же самое, что «не хочется писать тест». Прежде чем записывать мутанта сюда, нужно
показать **почему** его не различает ни один вход. Запись без такого объяснения — это
непроверенное выживание, и она остаётся в отчёте как долг.

## Список

Снят на замерах `mutator` (см. `docs/mutation-baseline.md`, разделы «literals_section.rs»,
«sequence_section.rs» и «Выжившие — три разных класса»). Номера строк — из того дерева;
для `cargo-mutants` место ищется по описанию мутации, а не по номеру.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `blocks/literals_section.rs` | `:165` | `1..=3` → `0..=3` | ветка `0 =>` стоит в `match` раньше, расширенный шаблон недостижим |
| `blocks/sequence_section.rs` | `:130` | `1..=127` → `0..=127` | ветка `0 =>` стоит раньше |
| `decoding/block_decoder.rs` | `reset_buffer` | обнуление трёх байт | следующий `read_exact` перезаписывает их целиком |
| `decoding/block_decoder.rs` | RLE-ветка | `content_size = 1` → `0` | RLE-ветка читает ровно один байт явно, поле на этом пути не читается |
| `decoding/block_decoder.rs` | `block_content_size_unchecked` `:299:13` | `\|` → `^` (слагаемое байта 1) | слагаемые занимают непересекающиеся биты: `header_buffer[0] >> 3` — биты 0..=4, `header_buffer[1] << 5` — 5..=12, `header_buffer[2] << 13` — 13..=20; OR и XOR совпадают на любом 21-битном значении. Снимок `edcc11a` (q6); одиночный прогон с откатом файла — **806 passed, 0 failed, `rc=0`** |
| `decoding/block_decoder.rs` | `block_content_size_unchecked` `:300:13` | `\|` → `^` (слагаемое байта 2) | то же: слагаемые 0..=4, 5..=12 и 13..=20 не пересекаются, поэтому OR и XOR дают одно и то же 21-битное значение на любом входе. Снимок `edcc11a` (q6); одиночный прогон с откатом файла — **806 passed, 0 failed, `rc=0`** |
| `decoding/dictionary.rs` | `Dictionary::new` | `id: 0` → `1` | идентификатор присваивается до первого чтения; слишком короткий вход возвращает ошибку раньше |
| `decoding/ringbuffer.rs` | `copy_bytes_overshooting` | `if after_tail < len` → `<=` | при равенстве первая копия уже покрывает диапазон, второй передаётся длина 0 |
| `decoding/ringbuffer.rs` | `copy_bytes_overshooting` | арифметика `src.1`/`dst.1` | функция копирует «не меньше» запрошенного; длины выбирают только последовательность инструкций |
| `decoding/ringbuffer.rs` | `extend` `:184:22` | `if in_f1 > 0` → `>=` | `in_f1 == min(len, f1_len)`, где `f1_len = len_after_tail > 0` на любом достигающем копирования входе (`len > 0`, после `reserve` `cap > 0`): при `tail < head` это `head - tail > 0`, иначе `cap - tail > 0` по инварианту `tail < cap`. Значит `in_f1 >= 1`, и обе формы условия всегда истинны; проба по 806 lib-тестам ни разу не увидела `in_f1 == 0` |
| `decoding/ringbuffer.rs` | `extend` `:187:22` | `if in_f2 > 0` → `>=` | при `in_f2 == 0` (непрерывный хвост) копируется 0 байт из `ptr.add(len)` (валидный one-past-end непустого среза) в `buf` (валидный указатель аллокации); нулевая длина — no-op, указатели при count=0 не читаются и не пишутся. Проба по 806 lib-тестам: 1 542 260 попаданий `in_f2 == 0` |
| `decoding/ringbuffer.rs` | `extend_and_fill` `:478:18` | `if fill1 < fill_length` → `<=` | при `fill1 == fill_length` во вторую ветку передаётся `fill2 = 0`; `ptr2.write_bytes(fill_with, 0)` в начало уже зарезервированной непустой аллокации ничего не читает и не пишет, `debug_assert_eq!` и `tail` те же. Проба по 806 lib-тестам: 793 попадания `fill1 == fill_length` |
| `decoding/sequence_section_decoder.rs` | `update_state_triple` | `<true>` → `<false>` | проверенный и непроверенный refill дают одинаковый результат |
| `bit_io/bit_writer.rs` | `write_bits_64_cold` `:162:21` | `if num_bits > 0` → `>=` | при `num_bits == 0` маска `(1 << 0) - 1` равна 0, поэтому мутант записывает `partial = 0`, `bits_in_partial = 0` — ровно то состояние, которое уже установлено до цикла. Строка из снимка `edcc11a` (q6); мутант применён поодиночке в контейнере с откатом файла из `/tmp`: **806 passed, 0 failed, `rc=0`** |

Список не применяется автоматически: `cargo-mutants` не знает об этих местах, а слепое
`--exclude-re` спрячет и настоящий дефект, если строка сдвинется. Порядок такой:

1. Прогнать файл и получить выжившего.
2. Сверить описание с таблицей и объяснением.
3. Если объяснение всё ещё верно — оставить выжившего в отчёте и сослаться на эту таблицу;
   если строка изменилась так, что объяснение перестало работать, — это снова долг.

## Формула score

`score = caught / (caught + missed + timeout)`. `unviable` в знаменатель не входит: такой
мутант не собрался, и утверждать по нему нечего. Формула закреплена в
`xtask/src/mutants.rs` и проверена на сохранённых `mutants.out/` диффом со старым расчётом;
менять её нельзя — иначе числа перестанут быть сравнимы с `docs/mutation-baseline.md`.

Модуль, объявленный дважды под взаимоисключающими `cfg` (`huff0`, `fse`), даёт удвоенный
список. `xtask mutants sites` и `xtask mutants shard` дедуплицируют его до подсчёта; в отчёте
`catches/missed/timeout/unviable` тоже считаются по уникальным строкам, а `caught` — остаток
от числа сайтов. Поэтому «пойман в одной конфигурации, пропущен в другой» честно попадает в
`missed`.

## Энтропийный слой (`cargo-mutants`, снимки `8d7d6e9`, `d0bbc72`, `10f7e0f`)

Места найдены по описанию мутации; строки — из перечисленных снимков. Полный разбор
классов — в `docs/mutation-baseline.md`, раздел «Энтропийный слой».

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `fse/fse_encoder.rs` | `max_nb_bits` `229:37` | `- 1` -> `+ 1`, `/ 1` | вычитаемое `count << (acc_log - highbit(count-1))` ≤ 8192, граница округления — кратное 65536 |
| `fse/fse_encoder.rs` | `fse_normalize_count` `540:25` | `1 << table_log` -> `>>` | значение перезаписывается `fse_normalize_m2` (проба на 4 односимвольных гистограммах) |
| `fse/fse_encoder.rs` | `fse_normalize_m2` `585:35` | сентинел `-2` -> `2` | пишется и читается через одну константу; ранние проходы дают только `-1`, `0`, `1` |
| `fse/fse_encoder.rs` | `build_table_from_probabilities` `679:39` | `1 << 9` -> `1 >> 9` | константа выбирает стек или кучу; обе ветки зовут один построитель |
| `fse/fse_encoder.rs` | `build_table_with_storage` `722:17`, `724:24`, `724:27` | сравнения в `reserve_exact` | меняются только ёмкости |
| `fse/fse_encoder.rs` | `build_table_with_storage` `751:46` | `states[s].probability = -1` -> `1` | поле пишется и нигде не читается |
| `fse/fse_encoder.rs` | `build_table_with_storage` `820:28` | `> max_used` -> `>=` | пишет то же значение |
| `fse/fse_encoder.rs` | `fse_optimal_table_log` `500:21`, `503:17` | `<` -> `<=`, `>` -> `>=` | при равенстве присваивается то же значение |
| `fse/fse_encoder.rs` | `fse_normalize_count` `557:25` | `rest > rest_to_beat` -> `>=` | **ненаблюдаемо**: нужен точный ничейный остаток; перебор логов 5..8 и сумм до 20000 не нашёл |
| `huff0/huff0_encoder.rs` | `build_from_weights` `706:78` | `weight < 64` -> `<=`, `==`, `>` | counting sort и сравнение дают один порядок; вес 64 не встречается |
| `huff0/huff0_encoder.rs` | `huf_optimal_table_log` `886:21`, `889:17` | `<` -> `<=`, `>` -> `>=` | при равенстве присваивается то же значение |
| `huff0/huff0_encoder.rs` | `set_max_height` `467:17` | `pos -= 1` -> `/= 1` | `pos` остаётся, следующий шаг уменьшает его |
| `huff0/huff0_encoder.rs` | `simple_quick_sort` `350:24` | `bucket_size > 1` -> `>=` | сортировка одного элемента — no-op |
| `huff0/huff0_encoder.rs` | `round_trips` `1155:21`, `1156:34` | счётчик пропущенных бит | то же, что у `fse/mod.rs` |
| `huff0/huff0_decoder.rs` | `read_weights` `251:43` | `> 255` -> `>=` | проверка `TooManyWeights` не достижима; это заявляет тест `the_weights_length_check_cannot_fire` |
| `fse/fse_decoder.rs` | `build_decoding_table` `186:30`, `187:44` | `<` -> `<=`/`==`/`>`, `-` -> `+` | перед этим `decode.clear()`, `len == 0`; `- 0` и `+ 0` одно и то же |
| `fse/fse_decoder.rs` | `read_probabilities` `301:25` | `prob > 0` -> `>=` | ветка под `if prob != 0` |

## CLI (`cargo-mutants`, `.cargo/mutants-cli.toml`, снимок `07dee9c`)

Числа после замера: `args.rs` 279 сайтов, 260 caught / 9 missed / 1 timeout / 9 unviable
(score 0.963; до — 248/22/0/8, 0.919). Строки ниже — из этого снимка.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `cli/args.rs` | `:350:40` | `&&` → `\|\|` in `apply_environment_level` | обе ветки дают `parsed = None`: пустая/нецифровая строка и так не парсится в `u32`, а для валидной цифровой строки обе условия истинны; текст диагностики выбирает отдельный `match` |
| `cli/args.rs` | `:358:39` | `<` → `<=` in `apply_environment_level` | при `signed == 0` получается `Fast(0)` вместо `Numeric(0)`; у обоих `number() == 0`, а `resolve` ни один вариант не меняет (`Numeric(0)` не выше потолка, `Fast(0)` не за пределом ускорения) |
| `cli/args.rs` | `:827:9` | `worker_count` → `1` | число воркеров меняет только время, не байты кадра и не сводку: раскладка MT детерминирована и пишется в порядке задач |
| `cli/args.rs` | `:1084:51` | `>` → `>=` in `resolve` | на самой границе `acceleration == -MIN` мутант записывает то же значение `Fast(-MIN)`; предупреждения у клампа нет |
| `cli/args.rs` | `:1379:17`, `:1387:17`, `:1395:17`, `:1403:17` | delete match arm `"gzip"`/`"lz4"`/`"xz"`/`"lzma"` | это ветки под `#[cfg(not(feature = ...))]`: на поверхности замера `zlib,lz4,lzma` включены, удалённый код не компилируется |
| `cli/args.rs` | `:1740:22` | `*` → `/` in `read_int_from_char` | `sign` всегда ±1: `v * 1 == v / 1`, `v * -1 == v / -1`; `i32::MIN / -1` недостижим, потому что `value > i32::MAX` отсеивается выше |
| `cli/main.rs` | `:203:32` | `>=` → `<` in `main` (повторная печать `options.verbatim`) | первая копия `options.verbatim` уже напечатана выше в том же проходе; повторная печать на строке 203 не добавляет нового различающего вывода |
| `cli/main.rs` | `:788:42` | `\|` → `^` in `O_PATH_DIRECTORY` | биты `0o10000000` и `0o200000` не пересекаются, поэтому `\|` и `^` дают одну и ту же константу |
| `cli/main.rs` | `:1251:22`, `:1252:22` | `+` → `*`/`-` в `stat_mode` (`bytes[OFFSET+2]`, `bytes[OFFSET+3]`) | `st_mode` — 16-битное поле, а маска `0o170000` сохраняет только байты 0 и 1; байты 2 и 3 маскируются целиком при любом значении |
| `cli/main.rs` | `:1385:13` | `<` → `<=`, `==` в `dup_fd` | Rust std держит fd 0..2 открытыми к старту `main`, поэтому успешный `dup` возвращает fd ≥ 3, а ошибка — `-1`: ветка `copy == 0` недостижима, для остальных значений все три сравнения ведут в одну ветку |
| `cli/main.rs` | `:1785:42` | `>` → `>=` в `train` (обрезка словаря) | при `dictionary.len() == max_dict_size` обе ветки дают одни и те же байты: `dictionary[..max].to_vec()` равен исходному вектору |
| `cli/main.rs` | `:2101:34` | `<` → `<=` в `compress` (уровень gzip) | `numeric == 0` уже отклонён веткой выше, поэтому `negative <= 0` и `negative < 0` различаются только на недостижимом нуле |
| `cli/main.rs` | `:2783:19` | `skips += 1` → `*=` | счётчик только связывается в `let _ = (frames, skips)` в конце функции и нигде не читается; `0 * 1` оставляет то же нечитаемое значение |
| `cli/main.rs` | `:2791:19` | `frames > 0` → `>=` | на первой итерации `frames == 0`, но `detect` уже подтвердил zstd/сквиппабль-магию (или вернул ошибку/пас-тру раньше), поэтому `frame_head` всё равно отвечает `Frame`, и тело под условием ничего не делает |

## Кодек блоков (`cargo-mutants`, снимок `84695de`)

Разбор замера — `docs/mutation-baseline.md`, раздел «Долг `blocks/compressed.rs`: закрыто
тестами». Все места ниже не убиваются новыми тестами, потому что различающий вход
отсутствует или ветка не компилируется в конфигурации замера.

| файл | место | мутация | почему эквивалентна / не измерена |
|---|---|---|---|
| `encoding/blocks/compressed.rs` | `seqdump::push` / `seqdump::take` (18 сайтов) | подмена/очистка журнала | модуль под `#[cfg(feature = "instrumentation")]`, а `.cargo/mutants.toml` эту фичу не включает: в замере код не компилируется, 18 вердиктов — фантом. Тест `seqdump_push_and_take_are_a_drainable_log` проверяет журнал при включённой фиче |
| `encoding/blocks/compressed.rs` | `collect_sequences` `:174` | `of <= 3` -> `>` в `seqdump::push` | та же причина: строка внутри `#[cfg(feature = "instrumentation")]`; тест с фичей проверяет rep-колонку |
| `encoding/blocks/compressed.rs` | `estimate_block_size` `:2020` | `&&` -> `\|\|` в проверке `CMP` | та же причина: строка внутри `#[cfg(feature = "instrumentation")]`, в замере не компилируется — фантом. С фичей мутант меняет только условие печати отладочной строки `CMPO`; `--lib`-тесты не смотрят stderr |
| `encoding/blocks/compressed.rs` | `extend_match_literals` `:58` | `<` -> `==`, `>`, `<=` в `dst.len() < dst.capacity()` | при `src.len() == 1` обе ветки делают `dst.push(src[0])`; условие выбирает только инструкции, не результат. `&&` -> `||` и `==` -> `!=` **не** эквивалентны и убиты тестом с запасом ёмкости |
| `encoding/blocks/compressed.rs` | `encode_fse_table_modes` `:1153` | `\|` -> `^` (две позиции) | поля `ll << 6`, `of << 4`, `ml << 2` занимают непересекающиеся биты, поэтому OR и XOR дают одно значение |
| `encoding/blocks/compressed.rs` | `choose_table` `:1016` | `count > 0` -> `>= 0` | `max` становится 255; циклы `entropy_cost`/`cross_entropy_cost` пропускают нулевые счётчики, а у них вклад 0. Вариант `>` -> `==` не эквивалентен и убит тестом с символом 255 |
| `encoding/blocks/compressed.rs` | `estimate_stream` `:1867` | `c > 0` -> `>= 0` | то же: `max` поднимается до 255, хвост из нулевых счётчиков ничего не стоит; `>` -> `==` убит тестом с символом 255 |
| `encoding/blocks/compressed.rs` | `derive_block_splits` `:2220` | `codes.len() <= 4` -> `>` | при `len <= 4` помощник всё равно возвращается на `end - start < 300`; при `len > 4` исходное условие ложно для обеих сторон, результат один |
| `encoding/blocks/compressed.rs` | `derive_target_splits` `:2052` | `codes.len() < 2` -> `>` | для 0/1 последовательности цикл `.skip(1)` не делает ни одной итерации и возвращает пустой список, как ранний выход; для `>= 2` обе ветки идут дальше. `<=` и `==` убиты тестом с двумя кодами |
| `encoding/blocks/compressed.rs` | `encode_sequences` `:1181` | `codes.len() > 1` -> `>= 1` | при `codes.len() == 1` срез `&codes[..0]` пуст, поэтому цикл не исполняется ни в одной ветке; при `> 1` обе ветки истинны |

## Фантомы `feature = "instrumentation"` (снимок `8e7eb09`)

52 сайта в семи файлах под `#[cfg(feature = "instrumentation")]`; в `.cargo/mutants.toml` и
`.cargo/mutants-cli.toml` фича не входит, поэтому в текущем замере все 52 — фантомные
`MISSED` (не компилируются), а не долг тестов. Разбор и цена включения —
`docs/mutation-baseline.md`, раздел «Фантомы `feature = "instrumentation"`».

| файл | сайтов под `instrumentation` | что это |
|---|---:|---|
| `encoding/blocks/compressed.rs` | 20 | `seqdump::push`/`take` 18, `collect_sequences` `:174` 1, `estimate_block_size` `:2020` 1 |
| `encoding/match_generator.rs` | 16 | `counters::{trace_pos, trace, snapshot, reset}` 7, `debug_dump_tree` 9 |
| `encoding/ldm.rs` | 14 | `print_block_sequences` |
| `encoding/frame_compressor.rs` | 2 | `block_index += 1` `:2266` |
| `decoding/mod.rs`, `decoding/sequence_execution.rs`, `encoding/mod.rs` | 0 | объявления, вызовы, реэкспорты без мутируемых операций |
| **итого** | **52** | |

## `encoding/lz4/mod.rs` (`cargo-mutants`, снимок `edcc11a`)

Строки — из снимка `edcc11a` (q7: 278 сайтов, 236 caught / 28 missed / 2 timeout / 12 unviable,
score 0.887). После закрытия тестами q7 остаются 27 эквивалентных/недостижимых `missed`;
прежняя запись о `wrap :367:52` (`take - 1` -> `take / 1`) была неверной и удалена: минимальный
матч в формате — 4 байта (`MINMATCH`), несмотря на 8-байтовый хеш `LZ4_hash5`, и блок
`ABCDABCDEFGHIJKL` (16 байт) с матчем из 4 байт по смещению 4 сжимается ровно в 16 байт.

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `encoding/lz4/mod.rs` | `Fast::hash_at` `:100:24`, `:100:57`, `:100:64` (2) | `>>`/`-` в ветке `else` | ветка `cfg!(target_endian = "little") == false`; на измеряемой x86_64 не исполняется ни при каком входе |
| `encoding/lz4/mod.rs` | `Fast::compress` `:155:29`, `:155:55` | `<` -> `<=` в `dict_small` | при `ds == BLOCK_SIZE` отсекаемые индексы старше `start - 65536` уже отсеяны `DISTANCE_MAX = 65535`; при `ds == start` `prefix_idx_limit == 0`, и `< 0` для `u32` ложно |
| `encoding/lz4/mod.rs` | `Fast::compress` `:219:44` (2), `:219:48`, `:219:64` (`-`), `:246:35` | уменьшение консервативной оценки бюджета литералов/матча | оценка `:219` и `:246` не больше реальной длины выхода; каждый путь `Some` заканчивается точной проверкой `last_literals :303`, поэтому уменьшение промежуточной проверки не меняет `Some`/`None` |
| `encoding/lz4/mod.rs` | `Fast::compress` `:278` (9), `:279` (2), `:280` (2) | условия и тело `catch up` в `next_match` | в этой точке `ip == anchor` (anchor выставлен на конце предыдущего матча, до проверки следующего), поэтому первое условие `ip > anchor` ложно, а остальные операнды и тело не исполняются |
| `encoding/lz4/mod.rs` | `wrap` `:366:37` | `<` -> `<=` в `level < 0` | при `level == 0` обе ветви дают `acceleration = 1` |
| `encoding/lz4/mod.rs` | `wrap` `:373:55` | `\|` -> `^` | `take <= BLOCK_SIZE = 65536`, старший бит `0x8000_0000` равен нулю, OR и XOR совпадают |
| `encoding/lz4/mod.rs` | `wrap` `:379:55` | `-` -> `/` в срезе `previous` | для полного блока `len == BLOCK_SIZE`, `len / min == 1`: срез теряет первый байт (`dict[0]`); его абсолютный индекс отстоит от следующего блока на `65536 + ip > DISTANCE_MAX = 65535`, а `catch up` сохраняет смещение `start + ip - match_index`, поэтому этот байт недостижим ни как кандидат, ни обратным продолжением; отображение остальных индексов то же |

## Параметры кодировщика (`cargo-mutants`, снимок `84695de`; q7 — `edcc11a`)

Разбор замеров — `docs/mutation-baseline.md`, разделы «Долг `encoding/parameters.rs`: закрыто
тестами» и «`encoding/parameters.rs` — q7 (снимок `edcc11a`): 5 сайтов закрыты тестом».
Новые golden-тесты убивают 82 из 128 выживших; 41 сайт ниже меняет только эквивалентное
выражение или недостижимую ветку. Строки — из снимка `84695de` (в `edcc11a` они те же).

Пять мест, ещё стоявших в предыдущей редакции этой таблицы (`default_parameters` `:795:43`,
`:802:53`, `:805:49` `+`/`/`, `:805:62` `*`), оказались не эквивалентны: при размере словаря
`2^64 - 2^W + k` сложение `dict + window_size` оборачивается в `k`, и `else`-ветка
`highbit32(d - 1) + 1` получает малое `d`, после чего мутации меняют `hashLog`/`chainLog`.
Они убиты тестом `default_parameters_wrapped_dictionary_matches_the_reference` (30 строк из
`ZSTD_getCParams` 1.6.0); подробности — в `docs/mutation-baseline.md`.

| файл | место | мутация | почему эквивалентна / недостижима |
|---|---|---|---|
| `encoding/parameters.rs` | `Strategy::opt_level` `:166` | delete match arm `BtOpt` | оставшийся `_ => 0` возвращает то же `0` |
| `encoding/parameters.rs` | `default_parameters` `:769:30`, `:775:14` | `<` -> `<=` в guard/`if level < 0` | уровень 0 уже пойман веткой `0 =>`; его `targetLength` и так 0, запись `-0` ничего не меняет |
| `encoding/parameters.rs` | `default_parameters` `:784:32` | `<` -> `<=` в `total < 64` | при `total == 64` обе ветки дают `HASH_LOG_MIN` = 6 (`highbit32(63)+1`) |
| `encoding/parameters.rs` | `default_parameters` `:789:23`, `:816:21`, `:819:22`, `:823:19` | `>` -> `>=`, `<` -> `<=` | при равенстве присваивается то же значение (window/hash/chain/10) |
| `encoding/parameters.rs` | `default_parameters` `:816:43`, `:1188:43`, `:1333:42`, with_window `:1058:43` | `+ 1` -> `* 1` в условии cap | условие `x > W` вместо `x > W + 1`; при `x == W + 1` ветка только записывает `W + 1`, то есть то же значение, а при остальных сравнениях результат совпадает |
| `encoding/parameters.rs` | `default_parameters` `:832:29`, `:832:43` (3), `:834:31`, `:835:21` (`==`, `>=`) | условия row-finder cap | `max_hash_log = 32 - 8 + clamp(searchLog,4,6) >= 28`, а `hashLog` всех строк `<= 25` и размером только уменьшается: блок не меняет ничего. `-` -> `+` поднимает порог ещё выше; `>` -> `<` и `+` -> `-`/`*` не эквивалентны и убиты golden-таблицей |
| `encoding/parameters.rs` | `with_window_log_and_dict` `:1058:21`, `:1069:26` | `>` -> `>=` | при равенстве `hashLog = D + 1` / `cycleLog = D` пишут то же значение |
| `encoding/parameters.rs` | `adjusted_to_source` `:1176:31` | `<` -> `<=` в `size < 64` | при размере 64 оба пути дают `srcLog = 6`; для остальных размеров сравнения совпадают |
| `encoding/parameters.rs` | `adjusted_to_source` `:1181:28`, `:1184:28`, `:1188:25`, `:1199:26` | `>` -> `>=`, `<` -> `<=` | при равенстве присваивается то же значение (window/10/hash/chain) |
| `encoding/parameters.rs` | `for_numeric_level` `:1307:34` | `<` -> `<=` в guard отрицательных | ветка `0` стоит раньше |
| `encoding/parameters.rs` | `for_numeric_level` `:1320:39` | `<` -> `<=` в `size < 64` | при 64 оба пути дают `srcLog = 6` |
| `encoding/parameters.rs` | `for_numeric_level` `:1326:31`, `:1329:31`, `:1333:29`, `:1349:30`, `:1371:27` | `>` -> `>=`, `<` -> `<=` | при равенстве присваивается то же значение (window/10/hash/chain/cap) |
| `encoding/parameters.rs` | `for_numeric_level` `:1386:44`, `:1392:36` | `>` -> `==`/`>=`, `>` -> `==`/`>=` | `searchLog` таблицы `>= 8` уже насыщает `chain_depth` в 255 (`(1 << 8) - 1`); локальный `depth` никогда не больше 255, поэтому `depth > 255` всегда ложно, а `== 255`/`>= 255` пишут те же 255 |
| `encoding/parameters.rs` | `for_numeric_level` `:1408:42` | `<` -> `==`/`<=` в `row_min_match < floor` | ни одна строка `DEFAULT_PARAMETERS` не опускается ниже пола своего поиска: ветка не исполняется, а при равенстве оба варианта дают `floor` |
| `encoding/parameters.rs` | `for_named_level` `:1503:13` | delete match arm `(Best, _)` | `panic!` для `Best` в `min_match` выше срабатывает раньше; удалённый арм недостижим |
| `encoding/parameters.rs` | `for_named_level` `:1519:27` | `>` -> `>=` в `needed > window_cap` | при равенстве `needed = window_cap` присваивает то же значение |

## `encoding/frame_compressor.rs` (`cargo-mutants`, снимки `84695de` и `edcc11a`)

Разбор замеров — `docs/mutation-baseline.md`, разделы «Долг `encoding/frame_compressor.rs`:
закрыто тестами» и «`encoding/frame_compressor.rs` — q7 (снимок `edcc11a`): 9 missed и
20 timeout закрыты тестами». После новых тестов в прогретом `target` прогнано 218
токен-мутантов затронутых функций; ниже — оставшиеся выжившие, которые не различает ни
один вход (кроме двух фантомов `instrumentation`, уже учтённых в таблице фантомов).
Перезамер q7 на `edcc11a` оставил ровно 13 `missed` — это строки таблицы ниже
(`FormattedDictionary::parse` ×4, `set_long_distance_matching`, `mt_plan`, `begin_job` ×2,
`read_block_from` ×2, `encode_block` ×2, `FseTables::defaults`); 9 неэквивалентных
`missed` и 20 `timeout` закрыты тестами в q7.

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `encoding/frame_compressor.rs` | `FormattedDictionary::parse` `:380:62` | `-` -> `+`, `/` в условии `content_size <= u32::MAX as u64 - 128 * 1024` | порог остаётся `> u32::MAX`; ветка `else` отличается только для словаря размером около 4 ГиБ, недостижимого как вход теста |
| `encoding/frame_compressor.rs` | `FormattedDictionary::parse` `:380:68` | `*` -> `+`, `/` в `128 * 1024` того же условия | при `+` порог `u32::MAX - 1152`, при `/` — `u32::MAX`; снова различие только для словаря ~4 ГиБ |
| `encoding/frame_compressor.rs` | `set_long_distance_matching` `:963:39` | `<` -> `<=` в `size < (1 << 6)` | при `size == 64` ветка `if` даёт `src_log = 6`, ветка `else` — `ilog2(63) + 1 = 6`; на остальных размерах сравнения совпадают |
| `encoding/frame_compressor.rs` | `mt_plan` `:1392:21` | `<` -> `<=` в `job_size < overlap` | при равенстве обе ветки оставляют `job_size == overlap` |
| `encoding/frame_compressor.rs` | `begin_job` `:1836:79`, `:1852:40` | `>` -> `>=` в `content.len() > window` / `prefix.len() > window` | при равенстве срез `[len - window..]` — весь буфер, то же, что не обрезать; на остальных размерах сравнения совпадают |
| `encoding/frame_compressor.rs` | `read_block_from` `:2073:38` | `<` -> `<=` в `wanted = if left < block_size` | при `left == block_size` обе ветки дают `block_size` |
| `encoding/frame_compressor.rs` | `read_block_from` `:2090:48` | `-` -> `+` в `room = uncompressed_data.len() - read_bytes` | `read_bytes` инициализирован нулём строкой выше и до этой точки не меняется: `len - 0 == len + 0` |
| `encoding/frame_compressor.rs` | `encode_block` `:2266:36` | `+=` -> `-=`, `*=` в `block_index` | внутри `#[cfg(feature = "instrumentation")]`, в `.cargo/mutants.toml` фича не компилируется — 2 фантома (см. таблицу фантомов) |
| `encoding/frame_compressor.rs` | `FseTables::defaults` `:266:9` | замена тела `[Arc::new(Default::default()); 3]` | версия под `#[cfg(not(feature = "std"))]` не компилируется на поверхности замера (`std` включён); std-версия `:246` не собирается, потому что у `FSETable` нет `Default` |

## `encoding/ldm.rs` (`cargo-mutants`, снимки `84695de` и `edcc11a`)

Локальный replay после 20 новых тестов `debt_*` (разбор — `docs/mutation-baseline.md`, разделы
«Результат: `encoding/ldm.rs` 0.537» и «`encoding/ldm.rs` — q7 (снимок `edcc11a`)»). На q7
(`edcc11a`): 18 `MISSED` = 4 сайта ниже, не различающие входы, + 14 фантомов
`print_block_sequences` из таблицы фантомов (`instrumentation` в поверхность не входит). Все
12 `TIMEOUT` q7 (петли прогресса) закрыты deadline-обёрткой тестов; строка `:338` и остальные
номера совпадают с текущим деревом.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `encoding/ldm.rs` | `LdmParams::adjust` `:338:36` | `window_log > hash_log` -> `>=` | различие только при `window_log == hash_log > 0`, где обе ветки оставляют `hash_rate_log = 0` (`window - hash` равен нулю) |
| `encoding/ldm.rs` | `RawSeqStore::skip_sequences` `:514:24` | `src_size > 0` -> `>=` | различие только при `src_size == 0`: цикл входит, но ветка `0 <= lit_length` сразу вычитает 0 и возвращает, состояние не меняется |
| `encoding/ldm.rs` | `LdmState::generate_chunk` `:698:50` | длина блока `< min_match` -> `<=` | при длине ровно `min_match` исходный код делает reset над `min_match` байтами, затем `ip == block_end`, а `ilimit = block_end - HASH_READ_SIZE`: цикл не исполняется, результат тот же пустой `Vec` |
| `encoding/ldm.rs` | `LdmState::generate_chunk` `:810:53` | `anchor - min_match` -> `anchor / min_match` в `reset` | ветка входит только при `anchor > ip + hashed >= block_start + min_match + 1`; для `min_match >= 2` начало среза `anchor / min_match` даёт длину `anchor - anchor/min_match >= min_match`. `GearHash::reset` кормит все байты среза, но маска и будущие решения зависят только от последних `min_match` байт (при `min_match < 64` — младшие биты маски, старшие вклады сдвинуты влево; при `min_match == 64` вклад старше 64 байт выходит за `u64`), поэтому лишний префикс среза ничего не меняет |

## `decoding/lz4/mod.rs` (`cargo-mutants`, снимок `84695de`)

После boundary-тестов из `ruzstd/tests/lz4_decoder.rs` остаются 4 `MISS`, которые не
различают входы. Строки — из снимка `84695de`. В q6 (`edcc11a`) это те же 4 сайта с теми же
номерами строк; аргументы переподтверждены одиночным прогоном в контейнере (4/4 зелёные).

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `decoding/lz4/mod.rs` | `decompress_block_inner` `:287:19` | `>` -> `>=` в `offset > op` | при `offset == op` словарная ветка даёт `dict_start = dict_size`, `from_dict = 0`, затем `copy_match(dst, op, op, match_length)` — те же аргументы, что у обычной ветки; условия отказа `match_end + 12 > oend && match_end + 5 > oend` и `match_end + 5 > oend` совпадают, потому что первое влечёт второе |
| `decoding/lz4/mod.rs` | `decompress_block_inner` `:299:23` | `<` -> `<=` в `copied < match_length` | при `copied == match_length` дополнительный `copy_match` вызывается с `length = 0`: пустой `copy_within` не пишет ничего, а `match_end <= oend` уже гарантирован проверкой выше |
| `decoding/lz4/mod.rs` | `decompress_block_inner` `:312:49` | `>` -> `>=` в `match_end + MATCH_SAFEGUARD_DISTANCE > oend` | выражение стоит в `&&` с более сильным `match_end + LASTLITERALS > oend`; при равенстве первого `oend = match_end + 12` второе ложно, поэтому обе формы дают `false` |
| `decoding/lz4/mod.rs` | `decompress_block_inner` `:312:22` | `+` -> `*` в `match_end + MATCH_SAFEGUARD_DISTANCE > oend` | при `match_end >= MINMATCH = 4` выполняется `12 * match_end > match_end + 5`; если второе условие `&&` истинно, то `oend < match_end + 5 < 12 * match_end`, а если ложно, весь конъюнкт ложен в обеих формах |

## `decoding/frame_decoder.rs` (`cargo-mutants`, снимок `edcc11a`)

В q6 на снимке `edcc11a` (230 сайтов, 210 caught / 6 missed / 9 timeout / 5 unviable)
оставшиеся 6 `MISS` распались на две части. Два мутанта `decode_all` `:1180:86`
(`1024 * 1024` -> `1024 + 1024` и `-> 1024 / 1024`) оказались различимы на ошибочном кадре:
при порогах 2048 и 1 `decode_blocks` останавливается между блоками, и `decode_all` успевает
сдренировать часть вывода в буфер вызывающего до ошибки на следующем блоке; они убиты тестом
`decode_all_errors_before_draining_a_partial_block_to_output` (полный `--lib` под каждым:
`FAILED`, `rc=101`). Прежние строки этой таблицы про `:1180:86` сняты. Остальные 4 `MISS`
не различают входы; строки — из снимка `edcc11a`:

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `decoding/frame_decoder.rs` | `decode_from_to` `:878:66` | `-` -> `+` в свежем legacy-init пути | до этой строки доходим только при `self.state.is_none()`: если `self.legacy` уже `Some`, функция возвращается раньше (ветка `if let Some(legacy) = &mut self.legacy` до `init`). При `state.is_none()` и `legacy.is_none()` `bytes_read_from_source()` возвращает 0, поэтому старт всегда 0. После `init` открытый legacy-кадр даёт `bytes_read_from_source() == len`, и `len - 0 == len + 0` |
| `decoding/frame_decoder.rs` | `decompress_chunk_inner` `:1040:64` | `&&` -> `||` в `(state.is_some() \|\| legacy.is_some()) && can_collect() > 0` | мутант раскрывается в `state.is_some() \|\| legacy.is_some() \|\| can_collect() > 0`. При отсутствии `state` и `legacy` `can_collect()` возвращает 0, и обе формы ложны. При открытом кадре и `can_collect() == 0` лишний `read` возвращает `Ok(0)` без побочных эффектов во всех трёх состояниях (`legacy` с `remaining() == 0` даёт `read_into` нуля байт, `state.frame_finished` вызывает `read_all` при пустом буфере, незаконченный кадр — `buffer.read` с `can_drain_to_window_size() == None/0`); `written` и состояние те же, поэтому ветка no-op |
| `decoding/frame_decoder.rs` | `decompress_chunk_inner` `:1040:86` | `>` -> `>=` в `can_collect() > 0` | `can_collect() >= 0` всегда истинно, поэтому условие сводится к `state.is_some() \|\| legacy.is_some()`; при `can_collect() == 0` лишний `read` — тот же no-op, что и в строке `:1040:64`, а при `> 0` формы совпадают буквально |
| `decoding/frame_decoder.rs` | `<impl Read for PrefixedRead<R>>::read` `:1245:44` | `-` -> `+` в `(prefix.len() - position).min(target.len())` | `PrefixedRead` создаётся только в `reset` для v1.x magic (4 байта) и передаётся в `read_frame_header_with_format`, который первым же `read_exact(&mut [u8; 4])` вызывает `read` при `position == 0` и `target.len() == 4`. Тогда `(4 - 0).min(4) == (4 + 0).min(4) == 4`; после вызова `position == 4`, ветка `position < prefix.len()` больше не входит, и все чтения делегируются `inner`. Другого места создания `PrefixedRead` нет |

Все четыре мутанта применены поодиночке в контейнере `rust:1.99.1-bullseye` с монтированием
эталона и прогнаны полным `--lib --features dict_builder,fuzz_exports,zlib,lz4,lzma`:
**4/4 — `rc=0`, 805 passed, 0 failed** (база до мутаций зелёная), эквивалентность
подтверждена прогоном.

## `decoding/inflate/mod.rs` (`cargo-mutants`, снимки `84695de` / `edcc11a`)

После тестов `starts_with_frame` в `ruzstd/tests/gzip_decoder.rs` остаются 6 `MISS`, которые не
различают входы. Строки — из снимка `84695de`. Три из них сводка замера назвала «константы
(строка вне функции)»; это арифметика `Bits::stream_pos` (`:519`), а не константы.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `decoding/inflate/mod.rs` | `dynamic_tables` `:329:31` | `+` -> `*` в `[0u16; 286 + 30]` | длина массива 8580 вместо 316, но индексы не выходят за `total = nlen + ndist <= 316`: `lens[256]`, `lens[..19]`, `lens[..nlen]` и `lens[nlen..total]` читают те же нули/длины. Меняется только размер массива (`+ -> -` даёт 256 и отсеивается компилятором как выход за границы `lens[256]`) |
| `decoding/inflate/mod.rs` | `inflate_codes` `:398:18` | `>` -> `>=` в `if extra > 0` (длина) | `extra = u32::from(entry.op & 15)` всегда `>= 0`; при `extra == 0` мутант вызывает `bits.take(0)`, который сразу возвращает `Ok(0)` до `need`, и прибавляет 0. Выход и позиция битов те же |
| `decoding/inflate/mod.rs` | `inflate_codes` `:408:18` | `>` -> `>=` в `if extra > 0` (расстояние) | то же для расстояния: `take(0)` ничего не читает, `distance += 0` |
| `decoding/inflate/mod.rs` | `Bits::stream_pos` `:519:18` | `-` -> `+` в `self.pos - (self.count / 8) as usize` | в каждом из трёх вызовов `stream_pos` значение `count` равно нулю. В `read_header` `start` берётся у нового читателя (`count = 0`), а `crc_position` — после полей, кратных 8 битам, которые при `count = 0` загружают ровно столько байт, сколько читают, и возвращают `count` к 0. В `decompress_member` вызов стоит после `take(32)` и `take(32)`: `align` оставляет `count` кратным 8 и не больше 16, а `need(32)` добирает ровно до 32, после `drop(32)` снова 0. Поэтому `pos - 0 == pos + 0` |
| `decoding/inflate/mod.rs` | `Bits::stream_pos` `:519:32` | `/` -> `%` в `(self.count / 8)` | тот же инвариант `count == 0`: `0 / 8 == 0 % 8 == 0`, результат `pos` |
| `decoding/inflate/mod.rs` | `Bits::stream_pos` `:519:32` | `/` -> `*` в `(self.count / 8)` | `0 / 8 == 0 * 8 == 0`, результат `pos` |

В q6 на снимке `edcc11a` (208 сайтов, 188 caught / 6 missed / 11 timeout / 3 unviable)
выжившие `missed` — ровно эти шесть строк; продуктовый код файла между `84695de` и `edcc11a`
не менялся. Каждый из шести мутантов применён поодиночке в контейнере
`rust:1.99.1-bullseye` (эталон смонтирован) и прогнан по всей поверхности
`.cargo/mutants-codecs.toml` (7 таргетов) с deadline-обёрткой: **6/6 — `rc=0`, все тесты
зелёные** (база до мутаций зелёная), эквивалентность подтверждена прогоном. Одиннадцать
`timeout` q6 — петли прогресса (`decompress` `:165:16`, `decompress_member` `:172:5` ×3,
`copy_match` `:435:18` ×2, `:436:39`, `:436:57` ×2, `:439:16`, `Bits::stream_pos` `:519:9`);
они закрыты deadline-обёрткой, см. `docs/mutation-baseline.md`.

## `decoding/sequence_section_decoder.rs` (`cargo-mutants`, снимки `84695de` / `693bddf`)

После тестов `mutation_debt` остаются 9 `MISS`, которые не различают входы. Два прежних
кандидата `:193:73 > -> ==` и `> -> >=` из этой таблицы оказались убиваемыми и сняты (см.
`docs/mutation-baseline.md`, раздел «`decoding/sequence_section_decoder.rs` — q7»). Строки —
из снимков `84695de` / `693bddf`; продуктовый код файла между ними не менялся.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `decoding/sequence_section_decoder.rs` | `decode_sequences_without_rle` `:185:39`, `:185:44` | `+` -> `-` в `16 + 16 + MAX_OFFSET_CODE` | значение `max_bits_read_per_triple` идёт только в `max_bits_read_per_loop`, а тот — только в `debug_assert!(max_bytes_read_per_loop <= 32)` и больше нигде не читается. Мутант даёт 31 или 1 вместо 63: утверждение по-прежнему истинно, наблюдаемого поведения нет |
| `decoding/sequence_section_decoder.rs` | `decode_sequences_without_rle` `:187:75` | `*` -> `+`, `/` в `max_bits_read_per_triple as u32 + max_bits_read_per_update as u32 * UNROLL` | тот же `debug_assert`-only путь. Для максимальных логов 9+9+8 исходное значение 63+26*4=167 бит (21 байт) <= 32; мутанты дают 63+26+4 и 63+26/4 — меньше и тоже <= 32 |
| `decoding/sequence_section_decoder.rs` | `decode_sequences_without_rle` `:192:30` | `>` -> `==`, `>=` в `if section.num_sequences > UNROLL` | `>` -> `>=` меняет только `n == 4`, где внутреннее условие `seq_idx < n - UNROLL` равно `0 < 0` и цикл не исполняется. `>` -> `==` включает ветку только при `n == 4` (тоже ноль итераций), а при `n > 4` оставляет только хвостовой цикл. Быстрый и хвостовой циклы декодируют одинаковые последовательности и обновляют состояния в одном порядке; на всех входах, где быстрый цикл не падает в непроверяемом refill (все корректные потоки), перенос работы в хвост не меняет ни результат, ни ошибки. На усечённом потоке, на котором исходный быстрый цикл падает в debug, отличие только panic против `Err` — тестом без фиксации паники не различается |
| `decoding/sequence_section_decoder.rs` | `decode_sequences_without_rle` `:193:23` | `<` -> `==`, `>` в `while seq_idx < section.num_sequences - UNROLL` | `seq_idx` стартует с 0 и при `n > 4` не равен и не больше `n - 4`, поэтому быстрый цикл не входит ни разу и все последовательности декодирует хвостовой цикл — тот же порядок и те же проверки; различие только на усечённом потоке с debug-паникой исходного быстрого цикла (panic против `Err`) |
| `decoding/sequence_section_decoder.rs` | `decode_sequences_without_rle` `:193:47` | `-` -> `/` в `n - UNROLL` | порог `n / 4` не больше `n - 4`; быстрый цикл делает меньше итераций, но всегда оставляет не меньше четырёх последовательностей хвосту. Разбиение fast/tail не меняет последовательности, состояния и итоговый `bits_remaining`; на усечённом потоке с debug-паникой исходного быстрого цикла отличие только panic против `Err` |

Перезамер q7 на `693bddf` (181 сайт: 166 caught / 11 missed / 1 timeout / 3 unviable,
score 0.933) оставил 9 из этих 11 `missed`; каждый прогнан по одному в контейнере
`rust:1.99.1-bullseye` с обязательными монтированиями эталона (`--lib --features
dict_builder,fuzz_exports,zlib,lz4,lzma`): **9/9 — `804 passed; 0 failed`** (базовая
линия — 804). Два прежних `missed` `:193:73 > -> ==` и `> -> >=` не эквивалентны: старое
объяснение про «не более 21 байта на пакет» опиралось на `max_bits_read_per_loop`
(`63 + 26 * 4 = 167`), а он умножает на `UNROLL` только обновления состояний, но не
дополнительные биты четырёх последовательностей (`4 * 57 = 228`): пакет читает до 332 бит =
41.5 байта. При 40-байтном потоке `byte_idx() == 32`: исходный `> 32` уходит в хвостовой цикл
и возвращает `NotEnoughBytesForNumSequences` после четырёх последовательностей, а мутанты
входят в непроверяемый цикл и падают в `refill_unchecked` (`attempt to subtract with
overflow`). Тест `without_rle_truncated_stream_at_the_32_byte_guard_returns_error` убивает
оба.

## `decoding/inflate/tables.rs` (`cargo-mutants`, снимки `84695de` / `edcc11a`)

После unit-тестов `build` остаются 16 `MISS`, которые не различают ни один допустимый вход.
Продуктовый код `build` в `edcc11a` совпадает с `84695de` (добавлены только тесты), поэтому
q7-перезамер на `edcc11a` (155 сайтов: 135 caught / 16 missed / 0 timeout / 4 unviable,
score 0.894) даёт те же 16 `MISSED` в тех же строках. Перебор на точной модели `build` (все
профили длин до `max = 6` — 133 441 вход, полные деревья до 15 бит и 150 тыс. случайных
полных/неполных наборов) не нашёл ни одного входа, различающего любую из этих мутаций от
оригинала. Разбор — `docs/mutation-baseline.md`, раздел «`decoding/inflate/tables.rs` — q7».

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `decoding/inflate/tables.rs` | `build` `:100:13` | `root > max` -> `>=` | при равенстве `root = max` присваивает то же значение |
| `decoding/inflate/tables.rs` | `build` `:112:15` | `min < max` -> `<=` | при `min == max` значение `count[max] > 0` по построению `max`, поэтому тело цикла с `count[min] == 0` ложно в обеих формах |
| `decoding/inflate/tables.rs` | `build` `:115:24` | `root < min` -> `<=` | при равенстве `root = min` присваивает то же значение |
| `decoding/inflate/tables.rs` | `build` `:168:13` | `used > limit` -> `>=` | начальное `used = 1 << root` — степень двойки, а `ENOUGH_LENS = 852` и `ENOUGH_DISTS = 592` степенями двойки не являются; равенство недостижимо |
| `decoding/inflate/tables.rs` | `build` `:207:38` | `resize(index + 1)` -> `-`, `*` (2 сайта) | условие `index >= entries.len()` на строке 206 недостижимо для допустимых таблиц: корневая таблица и каждая подтаблица заранее имеют длину не меньше `next + 2^curr`, а индекс заполнения всегда меньше неё. Обе мутации мёртвого тела не наблюдаемы |
| `decoding/inflate/tables.rs` | `build` `:244:31` | `curr + drop < max` -> `<=` | при `curr + drop == max` оставшихся кодов длины `max` не меньше свободных слотов префикса: `count[max] >= left` (равенство на типичном полном наборе, больше — когда коды длины `max` есть и в следующих префиксах); лишняя итерация вычитает `count[max]` и делает `left <= 0`, не меняя `curr`. Неполный набор допускается только при `max == 1`, где `root == 1` и подтаблиц нет |
| `decoding/inflate/tables.rs` | `build` `:259:41` | `1usize << curr` -> `>>` (в `sub_table_size`) | `curr = len - drop >= 1`, поэтому мутант даёт размер 0 и пропускает предварительный `resize`; строка 206/207 доращивает `entries` до каждого записанного индекса, а полная подтаблица записывает все слоты, так что итоговый вектор тот же |
| `decoding/inflate/tables.rs` | `build` `:260:21` | `next + sub_table_size` -> `*` (в условии) | к моменту создания подтаблицы `next == entries.len()` и `sub_table_size >= 2`, поэтому и `next + sub > len`, и `next * sub > len` истинны; размер для `resize` на строке 261 не мутирован и остаётся `next + sub` |
| `decoding/inflate/tables.rs` | `build` `:260:38` | условие `>` -> `==`, `<`, `>=` (3 сайта) | `next == entries.len()` и `sub_table_size >= 1`: `next + sub == len` и `next + sub < len` ложны в обеих формах, а `>=` отличается только равенством, которого нет (`sub > 0`). Пропущенный `resize` доращивается строкой 206/207 до тех же `next + sub` записей, и все слоты полной подтаблицы перезаписываются |
| `decoding/inflate/tables.rs` | `build` `:275:18` | `index >= entries.len()` -> `<` | блок неполного кода входит только для одиночного one-bit кода: `root` поднят до 1, `entries.len() == 2`, `next == 0`, `huff == 1`, поэтому `index == 1 < 2`; мутант вызывает `resize(2)`, что не меняет длину. Для полных наборов `huff == 0`, и блок не исполняется |
| `decoding/inflate/tables.rs` | `build` `:276:34` | `resize(index + 1)` -> `-`, `*` (2 сайта) | условие на строке 275 для допустимых входов ложно (см. выше), поэтому тело строки 276 не исполняется ни в одной форме |
| `decoding/inflate/tables.rs` | `build` `:280:24` | `len - drop` -> `+` в `bits` финальной невалидной записи | блок исполняется только для одиночного one-bit кода, где `len == 1` и `drop == 0` (подтаблицы нет), поэтому `1 - 0 == 1 + 0 == 1` |

## `encoding/frame_header.rs` (`cargo-mutants`, снимок `84695de`; q6 — `edcc11a`)

После golden-теста границ FCS остаётся один `MISS`, который не различает входы. Строка — из
снимка `84695de` и совпадает с `edcc11a` (q6: 35 сайтов, 31 caught / 1 missed / 0 timeout /
3 unviable, score 0.969). Мутант применён поодиночке с откатом файла в контейнере
`rust:1.99.1-bullseye` (`--lib --features dict_builder,fuzz_exports,zlib,lz4,lzma`):
**806 passed, 0 failed, `rc=0`**.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `encoding/frame_header.rs` | `FrameHeader::descriptor` `:127:17` | delete match arm `0 => 0` в `match find_min_size(id)` | `find_min_size` (`encoding/util.rs`) возвращает только `1`, `2`, `4` или `8`: `0` явно отображён в `1` первой проверкой (`if val == 0 { return 1; }`). Ветка `0` недостижима ни при одном `u64`, поэтому её удаление не меняет ни один вход: значение 0 идёт в арм `1 => 1`, а `_ => panic!()` не становится достижимым |

## `dictionary/mod.rs` (`cargo-mutants`, снимки `84695de` / `edcc11a`)

После новых тестов в `ruzstd/src/tests/dict_test.rs` остаются 7 `MISS`, которые не различают
поведение словаря. Строки — из снимка `84695de`; продуктовый код `dictionary/mod.rs` в
`edcc11a` совпадает с `84695de` (менялись только тесты), поэтому q6-перезамер на `edcc11a`
(41 сайт: 33 caught / 7 missed / 0 timeout / 1 unviable, score 0.825) даёт те же 7 `MISSED`
в тех же строках. Каждый из 7 мутантов перепроверен по свежему коду и прогнан поодиночке в
контейнере `rust:1.99.1-bullseye` (обязательные монтирования эталона, `--lib --features
dict_builder,fuzz_exports,zlib,lz4,lzma`, откат файла после каждого): **7/7 — `rc=0`,
806 passed, 0 failed** (базовая линия — 806 passed).

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `dictionary/mod.rs` | `create_raw_dict_from_source` `:170:46` | `source_size / (2 * num_segments)` -> `*` | знаменатель внутри `usize::min(..., 256)`: при `source_size >= 2048` `num_segments = source_size / 2048`, произведение `source_size * 2 * num_segments >= 4096`, поэтому `min` равен 256 — как и у исходного деления (`source_size / (2 * num_segments) >= 1024`); при `16 <= source_size < 2048` `num_segments == 1`, исходное `min(source_size / 2, 256)` и мутантное `min(2 * source_size, 256)` оба дают `sample_size == 16` после `usize::max(16, ...)`. Значение `sample_size` совпадает на всех входах с `L >= 16` (после чтения `source_size` — это фактическая длина коллекции); при `1 <= L < 16` (оценка `source_size >= 16`, поток короче) обе формы падают с тем же сообщением «attempt to divide by zero» (для `L == 1` оригинал падает на `:170`, мутант — в `cover.rs:137`; для `2 <= L <= 15` оба — в `cover.rs:137`), а при `L == 0` обе падают раньше на `segment_size == 0`. Переполнение `source_size * 2 * num_segments` в debug требует коллекции порядка 2^34 байт |
| `dictionary/mod.rs` | `create_raw_dict_from_source` `:170:51` | `2 * num_segments` -> `2 + num_segments` | при `source_size >= 2048` `source_size / (num_segments + 2) >= 2048N / (N + 2) >= 682 > 256`, значит `min` снова 256; при `16 <= source_size < 2048` `num_segments == 1`, и `max(16, source_size / min(source_size / 3, 256))` равно 16 так же, как исходные 16 (для `source_size < 512` частное 2, для `512..2048` частное не больше 7). `sample_size` совпадает на всех входах с `L >= 16`; при `1 <= L < 16` обе формы падают с тем же сообщением «attempt to divide by zero» (у мутанта `:170` для `L <= 2`, у оригинала `:170` для `L == 1` или `cover.rs:137` иначе), вывода не появляется |
| `dictionary/mod.rs` | `create_raw_dict_from_source` `:186:34` | `source_size / epoch_size` -> `%`, `*` (2 сайта) | `num_epochs` нигде не читается, кроме двух `vprintln!` (расчёт эпох и печать номера эпохи), а макрос раскрывается в `if crate::VERBOSE`, где `VERBOSE` — `const false`. `compute_epoch_info` при `num_kmers == 0` (`L < 16` после чтения) падает в `num_kmers / epoch_size` внутри себя (`cover.rs:137`) до возврата, а при `num_kmers >= 1` всегда возвращает `epoch_size >= 1`, поэтому `/`, `%` и `*` не падают и не меняют ни байты, ни ошибки; значение не наблюдаемо |
| `dictionary/mod.rs` | `create_raw_dict_from_source` `:205:23` | `epoch_counter += 1` -> `-=`, `*=` (2 сайта) | `epoch_counter` читается только в `vprintln!` при `VERBOSE = false`; присваивание мёртвое. Тип переменной — `i32` по умолчанию (только литерал `0`, `+= 1` и вывод в `vprintln!`), поэтому `-= 1` даёт `-1` без отладочной паники, а `*= 1` оставляет `0`; обе формы не наблюдаемы |
| `dictionary/mod.rs` | `finalize_dictionary` `:307:28` | `header.reserve(padding + content.len())` -> `padding * content.len()` | `reserve` — только подсказка ёмкости; для `content.len() >= 8` `padding == 0`, и следующий `extend_from_slice` резервирует те же `content.len()` при той же длине; для `content.len() == 0` `resize` резервирует те же 8 байт; для `1..7` меняется только итоговая ёмкость, байты результата те же |

### Подтверждение q6 (снимок `edcc11a`): 7 missed эквивалентны, floor 0.825

Логи q6 (`~/.cache/rrl/mut-state-q6/logs/shard*_ruzstd_src_dictionary_mod.rs.log`) содержат
те же 7 `MISSED` в тех же строках. Повторный одиночный прогон полного `--lib` в контейнере
`rust:1.99.1-bullseye` с монтированием эталона: база — **806 passed, 0 failed**; семь
мутантов применены поодиночке с откатом файла и проверкой `git status --short == 0`:
**7/7 — `rc=0`, 806 passed, 0 failed**:

- `:170:46` `source_size / (2 * num_segments)` -> `*` — `sample_size` совпадает для `L >= 16`;
  при `L < 16` обе формы падают делением на ноль с одинаковым payload;
- `:170:51` `2 * num_segments` -> `2 + num_segments` — то же;
- `:186:34` `/` -> `%` и `/` -> `*` (2 сайта) — `compute_epoch_info` либо падает внутри себя
  при `num_kmers == 0`, либо возвращает `epoch_size >= 1`; `num_epochs` читается только в
  `vprintln!` при `const VERBOSE = false`;
- `:205:23` `epoch_counter += 1` -> `-=`, `*=` (2 сайта) — мёртвое присваивание при
  `VERBOSE = false`; `i32` не переполняется на счётчике с нуля;
- `:307:28` `padding + content.len()` -> `padding * content.len()` в `reserve` — подсказка
  ёмкости, байты результата и разбор `Dictionary::decode_dict` не меняются.

Новых тестов нет: аргументы эквивалентности подтверждены одиночными прогонами, поэтому
33/40 = 0.825 — floor файла на этом коде.

## `decoding/sequence_execution.rs` (`cargo-mutants`, снимок `84695de`)

После новых тестов в `ruzstd/src/tests/mod.rs` остаются 3 `MISS`, которые не различают входы.
Строки — из снимка `84695de`; разбор — `docs/mutation-baseline.md`, раздел «Долг
`decoding/sequence_execution.rs`: закрыто тестами».

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `decoding/sequence_execution.rs` | `execute_sequences` `:25:19` | `>` -> `>=` в `if seq.ll > 0` | при `seq.ll == 0` лишняя ветка считает `high = literals_copy_counter + 0`; инвариант `literals_copy_counter <= literals_buffer.len()` держится после каждой предыдущей итерации, поэтому проверка `high > len` ложна, срез `[counter..counter]` пуст, `push` пустого среза — ранний `return` в `RingBuffer::extend` и `total_output_counter += 0`, счётчик литерал не меняется. История смещений и `seq_sum` те же |
| `decoding/sequence_execution.rs` | `execute_sequences` `:61:30` | `<` -> `<=` в `if literals_copy_counter < scratch.literals_buffer.len()` | при равенстве `literals_copy_counter == len` мутант берёт `&literals_buffer[len..]` — пустой срез; `push` пустого среза ничего не пишет и не двигает `total_output_counter`, `seq_sum += 0`, проверка предела блока и финальный `assert` те же. Отличие видно только в `record_tail` под `#[cfg(feature = "instrumentation")]`, а эта фича в поверхность замера (`--lib` с фичами из `.cargo/mutants.toml`) не входит |
| `decoding/sequence_execution.rs` | `do_offset_history` `:140:13` | delete match arm `2` в ветке `lit_len == 0` | тело удалённого арма `2` текстуально совпадает с `_`-армом (`scratch[2] = scratch[1]; scratch[1] = scratch[0]; scratch[0] = actual_offset`), поэтому `offset_value == 2` после удаления исполняет те же три присваивания и возвращает тот же `actual_offset` |

## `cli/bench.rs` (`cargo-mutants`, снимок `edcc11a`; q6)

В q6 на `edcc11a` — **175 сайтов, 166 caught / 2 missed / 2 timeout / 5 unviable, score
0.976**. Оба `timeout` (`find_decompressed_size :382:18` `+=` -> `*=` и `frame_size :397:5`
fn-level -> `Ok(0)`) закрыты в заходе 11 CLI-тестом
`bench_walks_frame_sizes_and_measures_under_a_deadline` с дедлайном 20 с (поверхность
`--test=cli`), а в `ZSTD-2.2.58` — также юнит-тестами `mod tests` в `cli/bench.rs` под
`with_deadline` 30 с (поверхность `--bin=zstd`); на полной поверхности `--test=cli
--bin=zstd` оба дают `rc=101` за 20–31 с (см. `docs/mutation-baseline.md`). Оба `missed` не
различают входы; каждый применён поодиночке с откатом файла в контейнере
`rust:1.99.1-bullseye` на полной поверхности `--test=cli --bin=zstd` с фичами
`cli,dict_builder,zlib,lz4,lzma,fuzz_exports`: база — **105 passed в `--bin=zstd` +
103 passed в `--test=cli`, 0 failed**; **2/2 — `rc=0`, 105 + 103 passed, 0 failed**. Строки —
из `edcc11a` (совпадают с текущим кодом).

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `cli/bench.rs` | `level_range` `:122:12` | `<` -> `<=` в `if end < start { end = start; }` | при `end == start` мутант присваивает `end = start`, то есть то же самое значение, что уже лежит в `end`; при `end < start` обе формы присваивают `start`, при `end > start` обе не входят в ветку. Возвращаемая пара `(start, end)` совпадает на любом входе. Тест `-b1 -e1` проходит через равенство |
| `cli/bench.rs` | `measure` `:480:20` | `<` -> `<=` в `if elapsed < best { best = elapsed; }` | `best` стартует с `Duration::MAX`; при равенстве `elapsed == best` мутант записывает в `best` то же значение, что уже там лежит. Для любого другого сравнения `<` и `<=` дают одну ветку, а `best` используется только как возвращаемое время. `-b -d -i1` в CLI-тесте исполняет положительный бюджет `measure` |

## `cli/format.rs` (`cargo-mutants`, снимок `84695de`; q7 — `693bddf`)

После golden-тестов границ в `human_size` и `fmt_duration` остаётся один `MISS`, который не
различает входы. Строка — из снимка `84695de`. В q7 на `693bddf` (текущий код, номера строк
те же) — **66 сайтов, 64 caught / 1 missed / 0 timeout / 1 unviable, score 0.985**.
`fmt_duration` не вызывается из CLI (`ruzstd/src/cli/format.rs:8`: «used by nothing yet»),
поэтому для поверхности `--test=cli` сайт вне достижимого CLI-пути; мутация при этом
эквивалентна и подтверждена одиночным прогоном полного `--test=cli` (мутация применена, файл
возвращён): **`rc=0`, 103 passed, 0 failed**.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `cli/format.rs` | `fmt_duration` `:134:16` | `as_secs > 60.0` -> `>=` в `if as_secs > 60.0 && secs_portion != 0.0` | при `as_secs == 60.0` `secs_portion = as_secs % 60.0 = 0.0`, поэтому второй конъюнкт `secs_portion != 0.0` ложен в обеих формах и ветка не исполняется; для любого `as_secs != 60.0` строгий и нестрогий знак дают одинаковый результат. Golden-тест `duration_thresholds_are_golden_strings` с `Duration::from_secs(60) == "1m"` остаётся зелёным под мутантом |

## `cli/list.rs` (`cargo-mutants`, снимок `84695de`; q6 — `edcc11a`)

После golden-тестов `analyze`/`display`/`list_file`/`list_all` остаётся один `MISS`, который не
различает входы. Строка — из снимка `84695de`. В q6 на `edcc11a` (текущий код, номера строк
те же) — **108 сайтов, 106 caught / 1 missed / 0 timeout / 1 unviable, score 0.991**.
`read_upto` исполняется CLI-листингом (`-l`); мутация применена поодиночке на полном
`--test=cli` с откатом файла: **`rc=0`, 103 passed, 0 failed**.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `cli/list.rs` | `read_upto` `:179:18` | `while filled < buf.len()` -> `<=` | при `filled == buf.len()` тело исполняется ещё раз с пустым срезом `&mut buf[filled..]`; `File::read` на пустом срезе возвращает `Ok(0)`, `match` делает `break`, и функция возвращает то же `filled`. Для `filled != buf.len()` строгий и нестрогий знак дают одинаковое условие |

## `cli/mt_pool.rs` (`cargo-mutants`, снимок `84695de`)

После unit-тестов в `ruzstd/src/cli/mt_pool/tests.rs` остаются два `MISS`, которые не
различают входы. Строки — из снимка `84695de`. В q6 (`edcc11a`) это те же два сайта с теми
же номерами строк (`read_next_job :380:25`, `compress_mt :172:28`); аргументы
переподтверждены одиночным прогоном полного surface `--test=cli --bin=zstd` в контейнере
(2/2 — `rc=0`, 0 failed).

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `cli/mt_pool.rs` | `read_next_job` `:380:25` | `overlap > 0` -> `>=` в `if !last && overlap > 0` | при `overlap > 0` обе формы истинны; при `overlap == 0` `tail` пуст, и мутант копирует пустой срез `prefix_len + len .. prefix_len + len` в пустой `tail`, то есть `copy_from_slice` пустого в пустой ничего не меняет — состояние после вызова совпадает |
| `cli/mt_pool.rs` | `compress_mt` `:172:28` | `workers + 2` -> `workers * 2` в `capacity` | `capacity` задаёт только число заранее выделенных буферов источника (для `workers == 1` 3 -> 2, для `workers == 2` 4 -> 4, для `workers > 2` больше). При любом `workers >= 1` `capacity >= 2`, поэтому читатель всегда получает буфер обратно после записи очередного job и конвейер завершается; порядок, байты кадра, ошибки и число потоков не меняются, а число живых буферов через API не наблюдаемо — меняется только потребление памяти |

## `decoding/dictionary.rs` (`cargo-mutants`, снимок `84695de`; q6 — `edcc11a`)

После golden-тестов границ таблиц остаются два `MISS` в одной строке; входы их не различают.
Строки — из снимка `84695de` и совпадают с `edcc11a` (q6: 28 сайтов, 23 caught / 2 missed /
0 timeout / 3 unviable, score 0.920); разбор — `docs/mutation-baseline.md`, раздел «Долг
`decoding/dictionary.rs`: закрыто тестами». Оба мутанта применены поодиночке с откатом файла
в контейнере `rust:1.99.1-bullseye` (`--lib --features dict_builder,fuzz_exports,zlib,lz4,lzma`):
**806 passed, 0 failed, `rc=0`**.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `decoding/dictionary.rs` | `Dictionary::decode_dict` `:118:29` | `<` -> `<=`, `==` в `if raw_tables.len() < ll_size` | `FSETable::build_decoder` возвращает `ceil(bits_read / 8)`, а `BitReader` не читает дальше длины среза, поэтому `ll_size <= raw_tables.len()` всегда: `<` и `<=`/`==` различаются только при равенстве. При равенстве исходный код срезает остаток в пустой срез и на следующей проверке `raw_tables.len() < 12` возвращает `DictionaryDecodeError::NotEnoughBytes`; мутант возвращает ровно тот же `NotEnoughBytes` строкой раньше. Для `len > ll_size` оба условия ложны, для `len < ll_size` входов нет. Golden-тест `dictionary_table_boundaries_are_golden` фиксирует `NotEnoughBytes` на срезе 130 (ровно конец всех четырёх таблиц) |

## `encoding/opt.rs` (`cargo-mutants`, снимок `84695de`; q6 — `edcc11a`)

После golden- и boundary-тестов в `ruzstd/src/encoding/opt.rs` остаются три `MISS`, которые не
различают входы. Строки — из снимка `84695de` и совпадают с `edcc11a` (q6: 146 сайтов,
114 caught / 3 missed / 0 timeout / 29 unviable, score 0.974). В заходе 10 все три применены
поодиночке с откатом файла в контейнере `rust:1.99.1-bullseye` (`--lib --features
dict_builder,fuzz_exports,zlib,lz4,lzma`, `RUST_TEST_THREADS=2`): база — **806 passed,
0 failed**; **3/3 — `rc=0`, 806 passed, 0 failed** (`:77:14` `>`→`>=`, `:208:33` `<`→`<=`,
`:423:26` `>`→`>=`). Аргументы перепроверены по свежему коду.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `encoding/opt.rs` | `code` `:77:14` | `value > limit` -> `>=` | при `value == limit` таблица и логарифм совпадают по построению: `LL_CODE[63] = 24 = ilog2(63) + 19` и `ML_CODE[127] = 42 = ilog2(127) + 36`. Оба вызова `code` (`ll_code` с границей 63 и `ml_code` с границей 127) на равенстве дают тот же код, что и ветка таблицы; при `value != limit` знак сравнения не меняет ветку |
| `encoding/opt.rs` | `freq_from_bit_cost` `:208:33` | `bit_cost < scale_log` -> `<=` | при `bit_cost == scale_log` исходное условие ложно и возвращает `1`; мутант входит в ветку и вычисляет `1u32 << (scale_log - scale_log) = 1u32 << 0 = 1`. При `bit_cost == 0` и `bit_cost > scale_log` ветку по-прежнему отсекает первый конъюнкт `bit_cost > 0` или ложность второго; на остальных значениях сравнение не меняется |
| `encoding/opt.rs` | `raw_literals_cost` `:423:26` | `lit_price > lit_price_max` -> `>=` | при `lit_price == lit_price_max` исходный код пропускает присваивание, мутант присваивает `lit_price = lit_price_max`, то есть то же самое значение; ветка `lit_price > lit_price_max` остаётся одинаковой. На любом входе итоговая цена литерала совпадает |

## `encoding/presplit.rs` (`cargo-mutants`, снимок `84695de`; q6 — `edcc11a`)

После golden- и boundary-тестов остаются два `MISS` в `split_from_borders`, которые не
различают ни один вход. Строки — из снимка `84695de` и совпадают с `edcc11a` (q6: 107 сайтов,
101 caught / 2 missed / 1 timeout / 3 unviable, score 0.971); разбор —
`docs/mutation-baseline.md`, раздел «Замер: `encoding/presplit.rs` 0.819» и «Заход 10».
Таймаут `add_events` `:85:11` (`n += rate` → `n *= rate`) в заходе 10 снят
`with_watchdog`: шесть тестов, исполняющих `add_events` через `split_block`/`by_chunks`
(`a_uniform_block_is_not_split`, `a_content_change_splits_in_the_middle_at_every_level`,
`a_split_lands_on_a_chunk_boundary_inside_the_block`,
`the_chunk_walk_decrements_the_penalty_and_stops_it_at_zero`,
`the_chunk_walk_cuts_around_chunk_boundaries_like_the_reference`,
`the_chunk_walk_handles_chunk_size_boundaries_and_odd_lengths`), обёрнуты в
`crate::tests::with_watchdog` (30 с, таймаут — `eprintln!` и `exit(101)`, паника через
`resume_unwind`); одиночный прогон мутанта: **`rc=101` за 34 с** (процесс завершён
дедлайном, без внешнего 300-секундного таймаута), то есть мутант теперь ловится. Оба `MISS`
применены поодиночке с откатом файла в контейнере `rust:1.99.1-bullseye` (`--lib --features
dict_builder,fuzz_exports,zlib,lz4,lzma`): база — **806 passed, 0 failed**; **2/2 — `rc=0`,
806 passed, 0 failed** (`:258:52` `<`→`<=`, `:261:28` `>`→`>=`).

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `encoding/presplit.rs` | `PreSplitter::split_from_borders` `:258:52` | `abs_diff(...) < min_distance` -> `<=` | обе границы и середина — 512-байтовые `hist_add`-гистограммы, поэтому каждое расстояние `distance` равно `512 * sum|a_i - b_i|`. Обе суммы равны 512, значит сумма положительных разностей равна сумме отрицательных, `sum|a_i - b_i|` чётна, и расстояние кратно 1024. Разность двух таких расстояний тоже кратна 1024, а `min_distance = 512 * 512 / 3 = 87381` на 1024 не делится: равенство недостижимо, строгое и нестрогое сравнение дают один результат на любом блоке |
| `encoding/presplit.rs` | `PreSplitter::split_from_borders` `:261:28` | `dist_from_begin > dist_from_end` -> `>=` | в эту ветку попадают только после `abs_diff >= min_distance = 87381`; при `dist_from_begin == dist_from_end` разность равна нулю и срабатывает ранний `return 64 << 10`, поэтому равенство в ветке недостижимо. На всех входах, куда ветка доходит, расстояния различны и `>` совпадает с `>=` |

## `encoding/stream.rs` (`cargo-mutants`, снимок `84695de`)

После golden-таблицы `compress_bound`, тестов `compress_chunk` и fn-level сеттеров остаются
пять `MISS`, которые не различают входы. Строки — из снимка `84695de`. В q6 (`edcc11a`) это те
же 5 сайтов с теми же номерами строк (`compress_bound :258`, `compress_chunk :536:47` x3,
`:556:25`); аргументы переподтверждены одиночным прогоном полного `--lib` в контейнере
(5/5 — 805 passed, 0 failed, `rc=0`).

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `encoding/stream.rs` | `compress_bound` `:258` | `<` -> `<=` | при `src_size == BLOCK` обе ветки дают одно и то же: `BLOCK + (BLOCK >> 8) + ((BLOCK - BLOCK) >> 11) = BLOCK + (BLOCK >> 8)`, потому что `0 >> 11 == 0`. При `src_size < BLOCK` условие истинно в обеих формах, при `src_size > BLOCK` ложно в обеих |
| `encoding/stream.rs` | `CompressStream::compress_chunk` `:536:47` | `buffered > 0` -> `==`, `<`, `>=` в ветке `End` (3 сайта) | внутри цикла блока `self.inner.stream_finished()` всегда false: `FramePhase::Done` либо разбирается ранней веткой `:452`, либо снимается `stream_restart` на `:469` до входа в цикл, а `finish_frame` выставляет `Done` только вместе с `finished == true`, после чего цикл сразу выходит на `:556`. Поэтому `!stream_finished()` — всегда true, дизъюнкция с любым сравнением `buffered` всегда true и все три мутанта возвращают то же истинное `make_block` |
| `encoding/stream.rs` | `CompressStream::compress_chunk` `:556:25` | `finished \|\| written == output.len()` -> `&&` | второй дизъюнкт дублирует условие самого `while written < output.len()`: при `written == output.len()` цикл всё равно не войдёт в следующую итерацию. Если `finished` истинно при `written < output.len()`, исходный код выходит сразу, а мутант делает ещё одну итерацию; последний блок потока уже израсходовал буфер, поэтому `End`-ветка `:536` ложна и мутант выходит на `:538` без изменения кадра, счётчиков и возвращаемого `StreamProgress`. Для `End` с пустым буфером `finished` достигается только на последнем (пустом) блоке, после чего буфер пуст |

## `xxhash64.rs` (`cargo-mutants`, снимок `84695de`; q6 — `edcc11a`)

После golden-теста границ остаётся один `MISS`, который не различает входы. Строка — из снимка
`84695de` и совпадает с `edcc11a` (q6: 46 сайтов, 44 caught / 1 missed / 0 timeout / 1 unviable,
score 0.978). Мутант применён поодиночке с откатом файла в контейнере `rust:1.99.1-bullseye`
(`--lib --features dict_builder,fuzz_exports,zlib,lz4,lzma`): **806 passed, 0 failed, `rc=0`**.

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `xxhash64.rs` | `XxHash64::write` `:79:26` | `if self.buffered > 0` -> `>=` | при `buffered == 0` мутант входит в top-up: если `data.len() < 32`, он копирует весь срез в `buffer` и возвращается (`buffered == data.len()`), ровно как ветка остатка `chunks_exact` в исходнике; если `data.len() >= 32`, он копирует первую полную полосу в `buffer`, потребляет её, обнуляет `buffered` и дальше обрабатывает остаток тем же циклом `chunks_exact`, с тем же `buffered` и тем же `buffer[..buffered]`. Различаются только байты `buffer` за пределами `buffered`: `finish` режет `buffer[..buffered]`, а следующий top-up перезаписывает нужный диапазон до `consume_stripe`, поэтому ни хеш, ни наблюдаемое состояние не меняются. Golden-тест `stripe_boundary_digests_are_golden` остаётся зелёным под мутантом |

## `decoding/legacy.rs` (`cargo-mutants`, снимок `84695de`)

Замер: 750 сайтов, 728 caught / 15 missed / 2 timeout / 5 unviable, score 0.977.
Коммит `5d4cd03` (test-only, 9 lib-тестов и watchdog-обёртки) убил 6 из 17:
`:864:43 & -> ^, & -> |`, `:864:50 != -> ==`, `:2062:21 + -> *`,
`:1221:27` (match guard `Interrupted` -> true), `:1897:17` (`+= -> *=`).
Оставшиеся 11 не различают входы:

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `decoding/legacy.rs` | `read_content_size` `:1193:9` | `delete match arm 1` | ветка `_ => u64::from_le_bytes(bytes)` на zero-padded `[u8; 8]` даёт то же значение, что `bytes[0] as u64` |
| `decoding/legacy.rs` | `decode_repeated_literals` `:1579:21` | `> -> ==`, `> -> >=` | `literal_size` — 10-битное поле (`((body[0]&15)<<6) + (body[1]>>2)`, максимум 1023), `LEGACY_BLOCK_SIZE` = `128 * 1024` = 131072 (128 KiB): ни равенства, ни превышения не бывает |
| `decoding/legacy.rs` | `decode_nb_sequences` `:2009:50` | `\| -> ^` | `(first - 0x80) << 8` имеет младшие 8 бит нулевыми, `source[1] as usize` — только младшие: операнды не пересекаются |
| `decoding/legacy.rs` | `decode_sequences` `:2198:45` | `> -> >=` | `match_code == 31`: `V06_ML_BITS[31] == 0`, `get_bits(0) == 0` без refill/consume (`bits_consumed <= 64`, `peek_bits(0)` сразу 0, `consume(0)` — no-op) — тот же результат, что без входа в ветку |
| `decoding/legacy.rs` | `decode_sequences` `:2204:49` | `> -> >=` | `literal_code == 15`: `V06_LL_BITS[15] == 0`, `get_bits(0) == 0` без refill/consume (те же условия) |
| `decoding/legacy.rs` | `extend_length` `:2384:25`, `:2385:25`, `:2392:51` | `\| -> ^` | склейка байтов со сдвигами 0/8/16 — битовые поля не пересекаются |
| `decoding/legacy.rs` | `read_symbol_table` `:2584:44` | `+ -> *`, `+ -> -` | ветка `used == 0` недостижима: `build_decoder` Ok всегда читает ≥ 4 бит, то есть ≥ 1 байт |

Ожидание после `5d4cd03` (полный перезамер не запускался): 734 caught / 11 missed /
0 timeout / 5 unviable = 0.985.

### Подтверждение q7 (снимок `edcc11a`): 11 missed эквивалентны, floor 0.985

Перезамер q7 (`STATE=mut-state-q6`, 4 шарда) на `edcc11a`: **750 сайтов, 734 caught /
11 missed / 0 timeout / 5 unviable, score 0.985** (в q5 на `84695de` было 728/15/2/5 =
0.977). Продуктовый код `legacy.rs` между `84695de` и `edcc11a` не менялся, менялись только
тесты (`5d4cd03`); на `a9ab40c` файл побайтно тот же, что на `edcc11a`.

Все 11 `missed` перепроверены по свежему коду и прогнаны по одному в контейнере
`rust:1.99.1-bullseye` (обязательные монтирования эталона, `--features
dict_builder,fuzz_exports,zlib,lz4,lzma`, `--lib`, откат файла после каждого сайта):
**каждый мутант даёт `802 passed; 0 failed`** (базовая линия там же — 802 passed).
Проверенные аргументы:

- `read_content_size :1193:9` `delete match arm 1` — `bytes = [0u8; 8]`,
  `read_exact(&mut bytes[..1])` заполняет только `bytes[0]`, `bytes[1..]` остаются нулями;
  arm `_ => u64::from_le_bytes(bytes)` даёт ровно `bytes[0] as u64`;
- `decode_repeated_literals :1579:21` `>` -> `==`, `>=` — `literal_size =
  ((body[0] & 15) << 6) + (body[1] >> 2)` максимум `15 * 64 + 63 = 1023`, а
  `LEGACY_BLOCK_SIZE = 128 * 1024 = 131072` (в прежней таблице было ошибочно «8 MiB»,
  исправлено): ни равенства, ни превышения нет;
- `decode_nb_sequences :2009:50` `|` -> `^` — после отсева `first <= 0x7F` (и `0xFF` в
  `EscapedMarker`) `first >= 0x80`, поэтому `(first - 0x80) << 8` имеет младшие 8 бит
  нулевыми, а `source[1] as usize` занимает только младшие 8 бит; `|` и `^` совпадают;
- `decode_sequences :2198:45` `>` -> `>=` — при `match_code == 31`
  `V06_ML_BITS[31] == 0` (все `V06_ML_BITS[0..=31]` равны 0), а `get_bits(0)` возвращает 0
  без побочных эффектов: `bits_consumed <= 64` (проверка `> 64` ложна, refill не нужен),
  `peek_bits(0)` сразу возвращает 0, `consume(0)` не меняет состояние; результат равен
  `else`-ветке `0`;
- `decode_sequences :2204:49` `>` -> `>=` — при `literal_code == 15`
  `V06_LL_BITS[15] == 0` (все `V06_LL_BITS[0..=15]` равны 0), `get_bits(0) == 0` по той же
  причине; результат равен `else`-ветке `0`;
- `extend_length :2384:25`, `:2385:25`, `:2392:51` `|` -> `^` — склейка байтов со сдвигами
  0/8/16 (`LittleEndian24`) и 0/8 (`ShiftedU16`): байты занимают непересекающиеся битовые
  поля, `|` и `^` дают одно значение;
- `read_symbol_table :2584:44` `+` -> `*`, `+` -> `-` — ветка `if used == 0` недостижима:
  `FSETable::build_decoder` при `Ok` возвращает `bytes_read` из `read_probabilities`, который
  первым же `br.get_bits(4)?` читает 4 бита (и далее крутится до `probability_sum`), поэтому
  `bytes_read = ceil(bits_read / 8) >= 1`; арифметика `section_offset + *position as u64`
  исполняется только внутри мёртвой ветки.

Новых тестов нет: все 11 не различают входы, поэтому 734/745 (без 5 unviable) = 0.985 —
floor файла на этом коде.

## `encoding/match_generator.rs` (`cargo-mutants`, снимок `84695de`)

Замер очереди `ZSTD-2.2` (`mut-state-q5`, 4 шарда): 4195 сайтов, 2522 caught / 1571 missed /
69 timeout / 33 unviable, score 0.606. Новые 45 `--lib`-тестов в модуле `mutation_debt`
подтвердили локальными прогонами 44 выживших сайта (по одному на тест) и закрыли быстрые
fn/векторные ветви. Ниже — места, где выживший не различает входы. Строки — из снимка
`84695de`.

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `encoding/match_generator.rs` | `BtTree::prepare` `:2143` | `2 * nodes + 1` условие: `*`→`+`, `*`→`/`, `+`→`*`, `+`→`-` | меняется только условие «переаллоцировать или занулить»; обе ветви дают нулевой `Vec` длины `2 * nodes + 1` (аллокация `:2144` не мутирует), `mask = nodes - 1` в обеих формах совпадает, наблюдаемое состояние таблицы то же; меняется лишь аллокация |
| `encoding/match_generator.rs` | `MatchGenerator::short_eq` `:6432:13`, `:6433:13`, `:6434:13`, `:6435:13`, `:6438:13`, `:6442:13` | delete match arm `0`, `1`, `2`, `3`, `4`, `5..=8` (6 сайтов) | все удалённые армы — только ускоренные формы проверки равенства; fallback `_ => common_prefix_len(a, b) == a.len()` на тех же входах возвращает тот же `bool` (существующий `short_eq_agrees_with_bytewise_over_every_length` покрывает длины 0..16) |
| `encoding/match_generator.rs` | `HashChain::trim_front` `:4193` | `<`→`<=`, `<`→`==` | при `next_to_update == dropped` ветка пишет `dropped`, то есть уже стоящее значение; для остальных значений сравнения совпадают со строгим `<` |
| `encoding/match_generator.rs` | `BtTree::lowest_match_index` `:2105` | `>`→`>=` | при `curr - lowest_valid == reach` ветка `curr - reach` равна `lowest_valid`, то есть другому плечу; остальные значения не меняются |
| `encoding/match_generator.rs` | `BtTree::best_match_within` `:2864` | `self.next_to_update - pos` → `+` (и `/` в соседнем мутанте) в аргументе `counters::tree_ahead` | счётчики — no-op на поставляемой поверхности (`instrumentation` не входит в замер), аргумент не читается и состояния не меняет |
| `encoding/match_generator.rs` | `MatchGenerator::fast_range_in` `:7654:25` | `iend - start > FAST_HASH_READ` → `>=` | при равенстве 8 ветка входит с `ilimit = start`; стартовая проверка `ip3 >= ilimit` сразу выходит из цикла, `rep` восстанавливается в исходное значение, а хвост эмитится теми же литералами, что и в `else`-ветке; наблюдаемое состояние совпадает |
| `encoding/match_generator.rs` | `MatchGenerator::fast_range_in` `:7841:36` | `ip2 + 4 <= iend` → `-` | инвариант входа во внутренний цикл `ip3 = ip2 + 1 < ilimit = iend - 8`, поэтому `ip2 + 4 < iend - 3`; обе формы сравнения всегда истинны |
| `encoding/match_generator.rs` | `MatchGenerator::fast_range_in` `:7863:37` | `len += 1` → `*= 1`, `-= 1` в однобайтовом catch-up repeat-пути | `at` и `m0` уже сдвинуты на 1, `read32` гарантирует 4 равных байта; при `len = 4` или `3` старт `count_forward_fast` остаётся внутри этого гарантированного отрезка, и суммарная длина/конец матча не меняются |
| `encoding/match_generator.rs` | `MatchGenerator::fast_range_in` `:8083:36` | первый `+` в `cur_idx + 2 + FAST_HASH_READ <= buf.len()` → `-` | после матча и при `ip0 <= ilimit` выполняется `cur_idx + 10 <= buf.len() - 2`; обе формы условия всегда истинны |
| `encoding/match_generator.rs` | `MatchGenerator::fast_range_in` `:7889`–`:7902`, `:7911`, `:7928`, `:7973`–`:7984`, `:7993`, `:8004` | мутации внутри `source_ok`/`attach_dict` и `from_dict`-ветвей (42 сайта: `&&`/`||`, `!=`, `+`/`-`/`*`, `<=`/`>=`, `delete !`, `match guard`) | `fast_range_in` начинается с `if !fast.dict_table.is_empty() { return fast_dict_range_in(...) }` (`:7585`), поэтому здесь `dict_table` всегда пуст, `attach_dict == !dict_table.is_empty()` всегда `false`; ветка `if !source_ok && attach_dict` и присваивание `from_dict = true` недостижимы, а `from_dict` всегда `false`; внешняя проверка кандидата (`:7909`, `:7991`) повторяет `at >= source_floor && ...` независимо. Мутации не меняют наблюдаемого состояния |
| `encoding/match_generator.rs` | `MatchGenerator::fast_dict_range_in` `:7410:36` | первый `+` в `ip0 + 1 + 4 <= iend` → `*` / `-` | на входе внутреннего цикла `ip1 = ip0 + dict_step <= ilimit = iend - 8`, значит `ip0 + 5 <= iend - 4`; обе мутированные формы (`ip0 + 4`, `ip0 + 3`) тоже всегда истинны |
| `encoding/match_generator.rs` | `MatchGenerator::fast_dict_range_in` `:7446:41`, `:7468:37` | `len += 1` → `*= 1` в catch-up циклах (словарный и рабочий кандидат) | как в `fast_range_in :7863`: `at`/`m0` уже сдвинуты, `len = 4` остаётся внутри гарантированного `read32`-отрезка, суммарная длина и конец матча совпадают; мутация `-= 1` уже различается на больших catch-up и убита |
| `encoding/match_generator.rs` | `MatchGenerator::fast_dict_range_in` `:7491:47` | `+` → `-` в `found_curr + 2 + FAST_HASH_READ <= dropped + buf.len()` | при `ip0 <= ilimit = iend - 8` имеем `found_curr + 10 <= dropped + buf.len() - 2`; обе формы всегда истинны (мутация `+`→`*` различается на матче у конца блока и убита) |
| `encoding/match_generator.rs` | `MatchGenerator::fast_dict_range_in` `:7496:41` | `&&` → `||` в `ip0 >= 2 && ip0 - 2 + FAST_HASH_READ <= iend` | после любого матча `ip0 >= 4 >= 2`, а из `ip0 <= ilimit` следует `ip0 - 2 + 8 <= iend - 2 <= iend`; оба операнда всегда истинны, `&&` и `||` неразличимы |
| `encoding/match_generator.rs` | `MatchGenerator::fast_dict_range_in` `:7513:37` | второй `||` в chase-условии → `&&` | в цикле `while ip0 <= ilimit` имеем `ip0 + 4 <= iend - 4 <= iend` и `rep_idx = ip0 - offset2 < ip0`, значит `rep_idx + 4 <= iend <= buf.len()`; оба операнда всегда ложны, `||` и `&&` дают `false` |

## `encoding/match_generator.rs` — третий заход (снимок `84695de`, q5)

После golden-батарей optimal-парсера, LDM и btree четыре выживших сайта не различают
входы (строки — из снимка `84695de`):

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `encoding/match_generator.rs` | `BtTree::descend` `:2326:33` | `>` → `>=` в `if match_length > match_end_idx - match_index { match_end_idx = match_index + match_length; }` | при равенстве `match_length == match_end_idx - match_index` присваивание записывает `match_index + (match_end_idx - match_index) == match_end_idx`, то есть уже стоящее значение; при `>` ветка не входит, при `>=` входит и получает то же состояние. Остальные поля и переходы не меняются |
| `encoding/match_generator.rs` | `BtTree::get_all_matches` `:2780:33` | `>` → `>=` в том же присваивании `match_end_idx = match_index + match_length` | то же тождество: на границе равенства записывается то же значение `match_end_idx`, дальше исполняется общий код сравнения/перехода; наблюдаемое состояние узлов, кандидаты и `next_to_update` совпадают |
| `encoding/match_generator.rs` | `BtTree::best_match_within` `:2978:33` | `>` → `>=` в том же присваивании `match_end_idx = match_index + match_length` | то же тождество; граница `match_length == match_end_idx - match_index` даёт `match_end_idx` без изменения, а `best_length`/`best_off_base`/`best` обновляются одинаково |
| `encoding/match_generator.rs` | `BtTree::get_dict_matches` `:2554:35` | `<` → `<=` в `let bt_low = if self.mask < high.saturating_sub(low) { high - self.mask } else { low };` | при `self.mask == high.saturating_sub(low)` обе ветви дают одно и то же: `high - self.mask == low`; на остальных значениях сравнение совпадает со строгим `<` |
| `encoding/match_generator.rs` | `BtTree::get_dict_matches` `:2598:28` | `<` → `<=` в `if data[m_rel] < data[c_rel]` | равенство байтов недостижимо: `match_length` получен `count_forward` как длина общего префикса, а выше стоит ранний выход `if curr + match_length >= iend { break; }`; значит сравнение идёт по позициям внутри `data`, где `count_forward` остановился именно на различии, поэтому `data[m_rel] != data[c_rel]` на любом входе |

## `dictionary/reservoir.rs` (`cargo-mutants`, снимок `84695de`)

Замер `ZSTD-2.2.38` (`mut-state-fix`, 4 шарда): 32 сайта, 9 caught / 21 missed / 2 timeout /
0 unviable, score 0.281. Локальными одиночными прогонами подтверждено 5 убийств (`:51`, `:55`,
`:71` обе мутации, `:100`); оставшиеся 18 мутантов не различают входы. Строки — из снимка
`84695de`.

Почему `:91`, `:92`, `:94` и `:103` недостижимы: после первичного заполнения
`counter = ceil(n / 16) / 16 < n = next` для любого `n >= 1`; при `n == 0` ветка
`counter == next` падает на `lake_chunks[fastrand::usize(0..0)]` ещё до вычисления `next`.
Первую итерацию всегда исполняет `else`: `dumpster = Vec::with_capacity(k)` имеет `len == 0`,
поэтому `source.read(&mut dumpster)` читает в пустой срез и возвращает `Ok(0)`, а `:100`
(`num_bytes_read == 0`) выходит из цикла. До `next += ...` (`:91`), `next * k` (`:92`),
`threshold *= ...` (`:94`) и `counter += ...` (`:103`) исполнение не доходит ни при каком
входе. `threshold` из `:60` читается только в `:91`/`:94`, поэтому его мутации тоже
ненаблюдаемы.

Перепроверено на свежем коде: `ruzstd/src/dictionary/reservoir.rs` на `ba24825` побайтно
совпадает с `693bddf`, аргумент держится, в перезамере q7 все 18 сайтов по-прежнему `MISSED`
(12 caught / 18 missed / 2 timeout, score 0.375). Два таймаута (`:51:33`, `:100:31`) закрыты
дедлайном в `mod tests`; см. `docs/mutation-baseline.md`, раздел `dictionary/reservoir.rs` —
q7.

| файл | место | мутация | почему эквивалентна / недостижима |
|---|---|---|---|
| `dictionary/reservoir.rs` | `Reservoir::fill` `:60:57` | `/` → `%`, `/` → `*` в `f64::from(self.k)` | `threshold` читается только в недостижимых `:91`/`:94`; на результат `fill` не влияет |
| `dictionary/reservoir.rs` | `Reservoir::fill` `:91:22` | `next +=` → `next -=`, `next *=` | тело `if counter == next` недостижимо: до `:91` не доходит исполнение |
| `dictionary/reservoir.rs` | `Reservoir::fill` `:91:93` | `+ 1` → `- 1`, `* 1` в скипе | та же недостижимая ветка |
| `dictionary/reservoir.rs` | `Reservoir::fill` `:91:48` | `/` → `%`, `/` → `*` в отношении логарифмов | та же недостижимая ветка |
| `dictionary/reservoir.rs` | `Reservoir::fill` `:91:62` | `1.0 - threshold` → `+`, `/` | та же недостижимая ветка |
| `dictionary/reservoir.rs` | `Reservoir::fill` `:92:21` | `* self.k` → `+ self.k`, `/ self.k` | та же недостижимая ветка |
| `dictionary/reservoir.rs` | `Reservoir::fill` `:94:27` | `threshold *=` → `+=`, `/=` | обновление порога внутри недостижимой ветки |
| `dictionary/reservoir.rs` | `Reservoir::fill` `:94:58` | `/` → `%`, `/` → `*` в `end_of_lake` | то же: ветка недостижима |
| `dictionary/reservoir.rs` | `Reservoir::fill` `:103:21` | `counter +=` → `-=`, `*=` | цикл всегда выходит на `:100` в первой итерации, до инкремента счётчика не доходит |

## `decoding/decode_buffer.rs` (`cargo-mutants`, снимок `84695de`; q7 — `693bddf`)

Замер `ZSTD-2.2.38` (`mut-state-fix`, 4 шарда, снимок `84695de`): 104 сайта, 86 caught /
7 missed / 5 timeout / 6 unviable, score 0.878. Свежий перезамер q7 на `693bddf`: **104 сайта,
96 caught / 2 missed / 0 timeout / 6 unviable, score 0.980**; оба оставшихся `missed` — эти
два сайта (строки в `693bddf` не сдвинулись). Каждый применён поодиночке с откатом файла в
контейнере `rust:1.99.1-bullseye` (`--lib --features dict_builder,fuzz_exports,zlib,lz4,lzma`):
**806 passed, 0 failed, `rc=0`**. Два выживших сайта не различают входы (строки — из снимка
`84695de`):

| файл | место | мутация | почему эквивалентна |
|---|---|---|---|
| `decoding/decode_buffer.rs` | `DecodeBuffer::repeat` `:93:24` | `>` → `>=` в `if end_idx > buf_len` | равенство `end_idx == buf_len` означает `start_idx + match_length == buf_len`, а `start_idx = buf_len - offset`, значит `match_length == offset`. Альтернативная ветка `repeat_in_chunks` делает ровно одну итерацию с `chunksize = min(offset, match_length) = match_length` и вызывает `extend_from_within_unchecked(start_idx, match_length)` с теми же аргументами, что и прямая ветка; счётчик кадра и содержимое буфера совпадают. При `match_length == offset == 0` обе ветки — no-op |
| `decoding/decode_buffer.rs` | `DecodeBuffer::repeat_from_dict` `:165:32` | `<` → `<=` в `if bytes_from_dict < match_length` | в `repeat_from_dict` всегда `offset > buffer.len()`, поэтому `bytes_from_dict = offset - buffer.len() >= 1`. При равенстве `bytes_from_dict == match_length` обе ветки расширяют буфер последними `bytes_from_dict` байтами словаря (`low..high` совпадает с `len - bytes_from_dict..`) и прибавляют к `total_output_counter` одно и то же число. Мутант дополнительно вызывает `repeat(buffer.len(), 0)`: это копирование нулевой длины в непустой уже выделенный буфер, которое не меняет ни длину, ни содержимое, ни счётчик (увеличение на 0) |

## `tests/mod.rs` и `tests/dict_test.rs` (`cargo-mutants`, снимки `84695de`, `edcc11a`, `693bddf`)

После golden-теста генератора в `dict_test.rs` не осталось эквивалентных мутантов: 10 бывших
`MISSED` в `raw_dict_source_5000` (`:460`–`:463`) убиты локальным прогоном (таблица — в
`docs/mutation-baseline.md`).

В `tests/mod.rs` на q6 (`edcc11a`) было 4 `MISSED`: два сайта `impl io_nostd::Read for
std::fs::File` (`:81:9` в снимке, `:84:9` в текущем коде) и замены тел
`assure_error_impl`/`assure_decoder_send_sync` на `()` (`:99:5`, `:108:5` в снимке;
`:102:5`, `:115:5` в текущем коде). В заходе 10 проверено поодиночке в контейнере
`rust:1.99.1-bullseye` (`--lib --features dict_builder,fuzz_exports,zlib,lz4,lzma`):
- обе замены тел `assure_*` на `()` уже убиты существующим тестом
  `compile_time_assurances_are_observed_at_runtime` (добавлен в `5fe3eaf`): каждая даёт
  **805 passed, 1 failed, `rc=101`** — это не `MISSED`, а `CAUGHT`;
- два сайта `impl crate::io_nostd::Read for std::fs::File` (`read -> Ok(0)` и `Ok(1)`)
  по-прежнему дают **806 passed, 0 failed, `rc=0`** — фантомные `MISSED` вне измеряемой
  поверхности, потому что impl под `#[cfg(all(test, not(feature = "std")))]`.

На q7 (`693bddf`, текущий код) у файла 6 сайтов, 3 caught / 3 missed (score 0.500): два
фантомных `read` и `replace && with || in assure_error_impl` `:106:44` (одиночный прогон
— `rc=0`, 806 passed, 0 failed). Последний эквивалентен на этом коде: `assure_error_impl`
вызывается только с `FrameDecoderError::NotYetInitialized`, у которого `source()` — `None`
(истина), а `Display` непуст (истина), поэтому `true && true` и `true || true` дают одно и
то же `true`; `delete !` в той же строке (`:106:47`) этим тестом убит (caught в q7).

| файл | место | мутация | почему эквивалентна / вне поверхности |
|---|---|---|---|
| `tests/mod.rs` | `impl crate::io_nostd::Read for std::fs::File` `:81:9` (q6; сейчас `:84:9`) | `read -> Ok(0)`, `read -> Ok(1)` (2 сайта) | impl под `#[cfg(all(test, not(feature = "std")))]`. Измеряемая std-поверхность (`.cargo/mutants.toml`: `dict_builder`, `fuzz_exports`, `zlib`, `lz4`, `lzma`, default `std`) его не компилирует, поэтому мутация не меняет ни одного исполняемого теста — это фантомный `MISSED`, а не слабость тестов. Отдельная поверхность `.cargo/mutants-nostd.toml` исполняет `--test=checksum_integrity` (2 теста, без `--lib`), а `--lib --no-default-features` не собирается (67 ошибок: тестовые модули используют `std`); честно покрыть эти два сайта на существующей no_std-поверхности нельзя |
| `tests/mod.rs` | `assure_error_impl` `:106:44` (q7 `693bddf`) | `&&` -> `||` | вызывается только с `FrameDecoderError::NotYetInitialized`: `source().is_none()` истинно и `!to_string().is_empty()` истинно, поэтому обе формы возвращают `true`; другого входа у хелпера нет |

## `io_nostd.rs` (`cargo-mutants`, снимок `84695de`)

После добавления тестов в `ruzstd/tests/checksum_integrity.rs` (модуль `io_nostd_tests` под
`#[cfg(not(feature = "std"))]`) все 29 бывших `MISSED` на поверхности
`.cargo/mutants-nostd.toml` убиты локальными одиночными прогонами (таблица — в
`docs/mutation-baseline.md`, раздел «Долг `io_nostd.rs`: закрыто тестами»). Эквивалентных
или недостижимых сайтов среди них нет, поэтому в этот файл по `io_nostd.rs` ничего не
вносится.

## `encoding/match_generator.rs` — четвёртый заход (снимок `84695de`, q5)

Локальный обход q5-выживших в целевых функциях (343 сайта, из них 330 после отдельно
подтверждённых 13 сайтов `limited_cursor`) с прогоном `cargo test --lib ... -- mutation_debt`
нашёл среди оставшихся 91 `MISSED` 33 новых эквивалентных/ненаблюдаемых сайта; ещё 6
эквивалентов `short_eq` уже описаны в таблице первого захода выше. Строки — из снимка
`84695de`.

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `encoding/match_generator.rs` | `RowFinder::search` `:1120:33` | `|` → `^` в `(matches >> cursor) \| (matches << (entries - cursor))` | `matches` содержит только биты `0..entries` (по одному на слот строки), поэтому сдвинутые вправо и влево части не пересекаются: побитовое `\|` и `^` дают одинаковый результат для любого входа |
| `encoding/match_generator.rs` | `RowFinder::search` `:1159:25` | `<` → `<=`, `==`, `>` в `if best_len < max_len` | проверка `read32` — только отсечка кандидата, который не может побить `best_len`: при промахе `count_forward` дал бы `<= best_len` и не обновил бы `best`, а при `best_len == max_len` (возможно только `max_len == 3`, пока `best_len` ещё 3) любая длина ограничена `end - pos <= 3` и результат всё равно отфильтруется `>= MATCH_ACCEPT_LEN`. Пропуск/вход в отсечку меняет только число чтений, но не `best`, не длину и не состояние |
| `encoding/match_generator.rs` | `RowFinder::search` `:1177:23` | `>` → `>=` в `if length > best_len` | предыдущая отсечка `read32(data, cursor + best_len - 3) == read32(data, candidate + best_len - 3)` читает четыре байта с индексами `best_len-3..=best_len`; чтобы её пройти при `best_len < max_len`, кандидат обязан совпасть в байтах `0..=best_len`, то есть `count_forward >= best_len + 1`. Поэтому до сравнения длин доходят только строго более длинные кандидаты, и `>`/`>=` неразличимы |
| `encoding/match_generator.rs` | `load_dictionary_content` `:3774:42` | `end = WINDOW_START_INDEX + len` → `*` | значение `end` попадает только в `fast.dict_end`/`dfast.dict_end` перед `commit_space`, где `append` проверяет лишь `dict_end != 0`; при `len >= 1` обе формы ненулевые, а после коммита `dict_end` перезаписывается на `end_abs` (`:3863`, `:3893`) |
| `encoding/match_generator.rs` | `load_dictionary_content` `:3776:46` | `fast.dict_low = fast.dropped + WINDOW_START_INDEX` → `*` | `FastWindow::append` `dict_low` не читает; после коммита поле перезаписывается на `fast.dropped + WINDOW_START_INDEX` (`:3862`) |
| `encoding/match_generator.rs` | `load_dictionary_content` `:3779:48` | `dfast.dict_low = dfast.dropped + WINDOW_START_INDEX` → `*` | `DFastWindow::append` проверяет только `contiguous && dict_low == 0` для раннего выхода; при `dropped == 0` мутант делает `dict_low == 0` и выходит, но исходная ветка при `dict_low == 2` тоже сразу выходит по `dict_end != 0` — оба варианта ничего не обрезают; после коммита поле перезаписывается (`:3892`) |
| `encoding/match_generator.rs` | `next_sequence_impl` `:4987:48` | `literals_len = suffix_idx - last_idx_in_sequence` → `+` | значение уходит только в `candidate_at` → `first_repeat_candidate_at(pos + 1, literals_len + 1)` → `repeat_offsets(rep, lit_len)`, где проверяется лишь `lit_len > 0`; исходное и мутированное значения всегда положительны (`suffix_idx >= last_idx_in_sequence`, плюс 1) |
| `encoding/match_generator.rs` | `next_sequence_impl` `:5046:39`, `:5089:43` | `lits = ip - last_idx_in_sequence` → `+` в двух местах lazy-lookahead | `ip > suffix_idx >= last_idx_in_sequence`, значит обе формы всегда `> 0`, а `first_repeat_candidate_at` использует лишь факт `lits > 0` для выбора `rep[0]`/`rep[1]` |
| `encoding/match_generator.rs` | `next_sequence_impl` `:5118:30` | `if start > self.suffix_idx` → `<`, `==`, `>=` | `start` из `candidate_at` равен `pos` или `pos+1` (`>= suffix_idx`); при `start > suffix_idx` присваивание `suffix_idx = start` повторяется/заменяется следующим `best_pos >= start`, который в `:5124` всё равно ставит `suffix_idx` и вызывает `register_upto`; при равенстве присваивание — no-op. Побочный `register_upto` в `:5124` покрывается последующим `store_match` (`register_upto(match_start + match_len)`) |
| `encoding/match_generator.rs` | `next_sequence_impl` `:5124:33` | `if best_pos > self.suffix_idx` → `>=` | при равенстве ветка лишь вызывает `register_upto(best_pos, false)` без изменения `suffix_idx`; следующий `store_match` вызывает `register_upto(match_start + match_len)` с `match_start = best_pos` и тем же `suffix_idx`, то есть регистрирует тот же префикс и оставляет то же состояние `insert_idx`/суффиксного стора |
| `encoding/match_generator.rs` | `next_sequence_impl` `:5141:29` | `if back > 0` → `>=` | при `back == 0` выполняются `suffix_idx -= 0`, `match_len += 0` и `start = suffix_idx`; для hashed-кандидата `start == suffix_idx`, поэтому состояние и аргументы `store_match` не меняются |
| `encoding/match_generator.rs` | `short_eq` `:6444:25` | `while i + 4 <= a.len()` → `i * 4` | на первой итерации `i == 0`, `0 * 4 == 0 <= len` совпадает с `0 + 4 <= len` для `len` из ветки `5..=8`; после `i += 4` условие `16 <= len` ложно, но оставшиеся байты проверяются хвостовым побайтовым циклом, поэтому результат тот же |
| `encoding/match_generator.rs` | `short_eq` `:6444:29` | `<=` → `>` в том же условии | для `len` из `5..=8` `4 > len` всегда ложно: цикл слов пропускается, но побайтовый хвост с `i = 0` проверяет все байты и возвращает тот же `bool` |
| `encoding/match_generator.rs` | `common_prefix_len_and_order` `:6517:37`, `:6523:38`, `:6529:38` | `<` → `<=` в сравнении первых различающихся байт | по построению `counted` — длина общего префикса, а ранний выход `a + counted == s.len()` гарантирует существование `s[a + counted]`; в этой точке байты обязательно различны, поэтому `yb <= xb` равносильно `yb < xb` |
| `encoding/match_generator.rs` | `dfast_fill_copy` `:6124:49` | `(at + i)` → `at - i` внутри `if i == 0` | ветка исполняется только при `i == 0`, где `at + 0 == at - 0` |
| `encoding/match_generator.rs` | `commit_flat_window` `:9443:36`, `:9528:37` | `next_to_update < low` → `<=` | при равенстве присваивается то же значение `low`, остальные поля не меняются |
| `encoding/match_generator.rs` | `add_data` `:9647:26` | `keep_from_abs > self.flat_dropped` → `>=` | равенство даёт `excess == 0`: `drain(..0)`, `flat_dropped += 0`, `chain.trim_front(flat_dropped)` с тем же значением — no-op |
| `encoding/match_generator.rs` | `add_data` `:9779:59` | `bt_buf.len() - WINDOW_START_INDEX` → `+` | для непустого блока `excess = bt_buf.len() - window - data.len()`; при `window >= 1`, `data.len() >= 1` имеем `excess <= bt_buf.len() - 2`, поэтому `min(excess, len-2) == min(excess, len+2) == excess` |
| `encoding/match_generator.rs` | `add_data` `:9907:24`, `:9910:39`, `:9921:38`, `:9926:36`, `:9931:48` | `<`/`>` → `<=`/`>=` в присваиваниях курсоров и пределов окна | на границе равенства в поле записывается ровно уже стоящее значение (`low_limit = new_low`, `dict_limit = low`, `next_to_insert = low`, `next_to_update = low`), наблюдаемое состояние не меняется |

## `encoding/match_generator.rs` — пятый заход (dfast range, снимок `84695de`, q5)

Локальная проверка новых батарей и разбор выживших в `dfast_range_in` и
`dfast_dict_range_in`/`dfast_dict_insert`. Строки — из снимка `84695de`. Ниже — места, где
мутация не меняет наблюдаемого поведения на измеряемой поверхности (без
`instrumentation`).

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `encoding/match_generator.rs` | `dfast_range_in` `:8905`, `:8910`, `:8915`, `:8919`, `:9201`, `:9221`, `:9226`, `:9231`, `:9235`, `:9257`, `:9261` | 21 арифметическая мутация внутри аргументов `ins_trace(...)` | `ins_trace` под `#[cfg(not(feature = "instrumentation"))]` — пустая функция (`let _ = (tag, table, idx);`), аргументы не читаются и состояние таблиц/последовательностей не меняют. В замере `instrumentation` выключен |
| `encoding/match_generator.rs` | `dfast_range_in` `:8888`, `:9186` | 6 арифметических мутаций аргумента `counters::skipped(...)` (`step - 1`, `next_ip - ip - 1`) | в поверхности без `instrumentation` `counters::skipped` — пустая `#[inline(always)] fn skipped(_n: usize) {}`; аргумент не читается, на наблюдаемое состояние не влияет |
| `encoding/match_generator.rs` | `dfast_dict_range_in` `:8342:27`, `:8342:31`, `:8342:35`, `:8342:39` | четыре мутации `+` в `ip + 1 + 4 <= iend`: `+`→`*` и `+`→`-` | в цикле `while ip < ilimit` с `ilimit = iend.saturating_sub(8)` при `iend >= 8` выполнено `ip <= iend - 9`, поэтому `ip + 1 + 4 <= iend - 4 < iend` всегда истинно. Формы `(ip * 1) + 4`, `(ip - 1) + 4`, `ip + (1 * 4)` и `ip + 1 - 4` при `ip >= 3` (блок идёт после словаря, `dict_end >= 3`) дают `ip+4`, `ip+3`, `ip+4`, `ip-3` — все `<= iend`, ветка не меняется. Мутация `<=`→`>` не эквивалентна и убивается (`dict_repeat_at_dict_low`) |
| `encoding/match_generator.rs` | `dfast_range_in` `:9030:22` | `<`→`<=` в `while ip < ilimit` | при входе с `ip == ilimit` тело сразу вычисляет `ip1 = ip + step > ilimit` и делает `break` до любых записей в таблицы и в `found`/`rep`; наблюдение совпадает с невыполнением итерации |
| `encoding/match_generator.rs` | `dfast_range_in` `:9084:31`, `:9119:31`, `:9136:33` | `>`→`>=` в `match_index_l > dropped`, `match_index_s > dropped`, `match_index_l1 > dropped` | при равенстве `match_index == dropped` соответствующий относительный индекс равен `0`, а следующая проверка `at > window_low` (`short_at > window_low`, `at3 > window_low`) строго отвергает `0`, поскольку `window_low` — `usize`-максимум из `saturating_sub`/`max`, всегда `>= 0`. Кандидат не принимается ни при каком входе; меняется только лишняя арифметика |
| `encoding/match_generator.rs` | `dfast_range_in` `:9249:30`, `:9249:33`, `:9249:37` | `ip + 4 > iend` в chase-цикле: `+`→`-`, `>`→`==`, `>`→`>=` | цикл исполняется при `ip <= ilimit = iend - 8`, значит `ip + 4 <= iend - 4 < iend` и `ip - 4 <= iend - 4 < iend`; все три сравнения всегда ложны, как и исходное; разрыв цикла определяется только сравнением `read32` |

## `encoding/match_generator.rs` — пятый заход: результаты локальных прогонов

Подтверждённые убийства (48 уникальных q5-сайтов проверено по одному в
`rust:1.99.1-bullseye`, откат после каждого; тест-команда
`cargo test --lib --no-default-features --features std --quiet -- mutation_debt`):
**47 убито**, **1 выжил и разобран как эквивалентный** (`dfast_dict_range_in :8342:31`,
`+`→`*` в `ip + 1 + 4 <= iend`).

- `dfast_range_in` (38 убито): `:8772` (`>`→`>=`), `:8773`, `:8774`, `:8788`, `:8790`,
  `:8794`, `:8807`, `:8808`, `:8832`, `:8833`, `:8847`, `:8887`, `:8899`, `:8923` (`<=`→`>`),
  `:8925` (`||`→`&&`), `:8928`, `:8931` (обе), `:8934`, `:8935`, `:8941`, `:8943`, `:8952`
  (три: `<`→`<=`, `<`→`==`, `<`→`>`), `:8957`, `:9015`, `:9028`, `:9087`, `:9100`, `:9121`,
  `:9143`, `:9178`, `:9182`, `:9183`, `:9198`, `:9270`, `:9275`.
- `dfast_dict_range_in` (9 убито): `:8299`, `:8337`, `:8342` (`<=`→`>`), `:8343`, `:8344`,
  `:8403` (обе: `+`→`*`, `-`→`+`), `:8423`, `:8595`.

Новые батареи (2 теста в `mod mutation_debt`, всего 96 тестов): 36 кейсов
`dfast_range_extra_battery` и 6 кейсов `dfast_dict_range_extra_battery`. Обе батареи
проверены отдельно: каждая падает на своей правке (`:8957:32` для range-батареи и
`:8299:37` для dict-батареи). Остальные q5-сайты целевых функций (517 всего = 292
`dfast_range_in` + 217 `dfast_dict_range_in` + 8 `dfast_dict_insert`) в этом заходе
поштучно не перепроверялись; полный перезамер отложен до очереди q6.

## `encoding/match_generator.rs` — шестой заход (снимок `84695de`, q5)

Локальные одиночные прогоны в `rust:1.99.1-bullseye` (откат после каждого сайта,
`cargo test --lib --no-default-features --features std --quiet -- ...`) и разбор
выживших в целевых группах шестого захода. Ниже — новые места, где мутация не
меняет наблюдаемого поведения на измеряемой поверхности (без `instrumentation`).
Строки — из снимка `84695de`.

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `encoding/match_generator.rs` | `fast_dict_range_in` `:7373:17`, `:7373:25` | `iend - start > FAST_HASH_READ`: `-` → `+`, `>` → `>=` | при ложном исходном условии `iend - start <= 8` имеем `start >= iend - 8`, а `ilimit = iend.saturating_sub(8)`; поэтому `ip1 = start + dict_step >= start + 1 > ilimit`, и вход в блок сразу делает `break` до изменения `rep`, таблиц или `anchor`. Для мутации `-` → `+` при `iend + start <= 8` обе ветви тоже ложны, а при истинной ветке происходит тот же немедленный `break`. Хвост литералов и состояние совпадают |
| `encoding/match_generator.rs` | `fast_range_in` `:7699:59`, `:7700:26` | `if attach_dict && dict_end != 0`: `!=` → `==`; `dict_end - dropped`: `-` → `+`, `/` | `fast_range_in` начинается с `if !fast.dict_table.is_empty() { return fast_dict_range_in(...) }`; внутри него `attach_dict == !dict_table.is_empty()` всегда `false`, поэтому условие независимо от `dict_end` всегда ложно, а ветка `dict_end - dropped` недостижима. `source_floor` всегда берётся из `prefix_start` (`:7701`) |
| `encoding/match_generator.rs` | `fast_range_in` `:7938:37`, `:8014:37` | `len += 1` → `len *= 1` в catch-up циклах `while at > anchor && m0 > floor && buf[at - 1] == buf[m0 - 1]` | после `k` шагов catch-up `at` и `m0` оба уменьшены на `k`. При `len = 4` мутант оставляет `len = 4`, но `count_forward_fast` стартует с `(m0, at) = (m0_orig - k + 4, at_orig - k + 4)`; байты между новым стартом и старым (`m0_orig + 4`, `at_orig + 4`) уже гарантированно равны из `read32` и проверок catch-up, поэтому `count_forward_fast` пересчитывает их и даёт тот же конец матча и ту же суммарную длину. Граница `iend` тоже совпадает: оба конца отсчитываются от одной пары сдвинутых индексов |
| `encoding/match_generator.rs` | `fast_range_in` `:8108:47`, `:8108:51` | в chase-цикле `ip0 + 4 > iend`: `+` → `-`, `>` → `==`, `>` → `>=` | цикл исполняется под `while rep2 > 0 && ip0 <= ilimit`, где `ilimit = iend - 8`; значит `ip0 + 4 <= iend - 4 < iend` и `ip0 - 4 <= iend - 12 < iend`. Все формы сравнения (`>`, `==`, `>=`) для этих значений ложны, как и исходная. Условие выхода определяется соседними `outside` и `read32 != read32` |
| `encoding/match_generator.rs` | `fast_dict_range_in` `:7512:44`, `:7512:48`, `:7513:48`, `:7513:52` | в chase-цикле `ip0 + 4 > iend` (`+` → `-`, `>` → `==`, `>` → `>=`) и `rep_idx + 4 > buf.len()` (те же три) | цикл идёт под `while ip0 <= ilimit`, `ilimit = iend - 8`, и `rep_idx = ip0 - offset2 < ip0` (положительный `offset2`). Поэтому `ip0 ± 4 < iend <= buf.len()` и `rep_idx + 4 < ip0 + 4 <= iend - 4 < iend <= buf.len()`. Все три замены на каждой из двух строк оставляют сравнение ложным; `||` → `&&` на `:7512:37` не эквивалентна и убивается батареей `fast_battery_dict_range`/`fast_dict_extra_edges`, а `:7513:37` уже описана в пятом заходе выше |
| `encoding/match_generator.rs` | `BtTree::get_all_matches` `:2643:54` | `counters::tree_ahead(self.next_to_update - curr)`: `-` → `+`, `/` | без фичи `instrumentation` `counters::tree_ahead(_n: usize)` — пустая `#[inline(always)]`-функция, аргумент не читается и не влияет на состояние дерева/кандидатов |
| `encoding/match_generator.rs` | `BtTree::best_match_within` `:3004:61` | `<` → `<=` в `data[match_index + match_length - base] < data[pos + match_length - base]` | к этой строке доходят только при `match_length < end - pos`: если `match_length == end - pos` и `match_length > best_length`, то срабатывает ранний `break` на `:2999`; случай `match_length == end - pos <= best_length` невозможен, потому что первый же кандидат с длиной до конца входит в `match_length > best_length` и выходит по тому же `break`. Значит `count_forward` остановился на реальном различии байт, и равенство невозможно: `<` и `<=` дают одно значение |

## `encoding/match_generator.rs` — седьмой заход (снимок `84695de`, q5)

Локальный обход уникальных q5-выживших в целевых группах (`cargo test --lib
--no-default-features --features std --quiet -- mutation_debt` в `rust:1.99.1-bullseye`,
по одному сайту, откат после каждого): 299 записей, из них полностью пройдены `OptLdm`
(74), `opt_forward_pass` (67), `opt_pass` (37) и `commit_flat_window` (43); `add_data`
остановлен после 4 записей, так как все 78 его записей уже учтены четвёртым заходом.
Новые эквивалентные/ненаблюдаемые места (строки — из снимка `84695de`):

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `encoding/match_generator.rs` | `OptLdm::next_match` `:1295:58` | `<` → `<=` в `pos_in_sequence < seq.lit_length` | при равенстве `pos_in_sequence == lit_length` обе ветки дают `literals_remaining = 0` (`lit_length - pos_in_sequence == 0`), поэтому `start`/`end` и последующий `skip_bytes` совпадают |
| `encoding/match_generator.rs` | `OptLdm::next_match` `:1315:21` | `>` → `>=` в `if self.end > block_end` | при равенстве `end == block_end` ветка `if` присваивает то же значение `end = block_end` и вызывает `skip_bytes(block_end - curr)`; ветка `else` вызывает `skip_bytes(literals_remaining + match_remaining)`, а `start = curr + literals_remaining` и `end = start + match_remaining`, значит сумма равна `end - curr = block_end - curr` — состояние и кандидат те же |
| `encoding/match_generator.rs` | `OptLdm::process` `:1343:21` | `>` → `>=` в `if curr > self.end` | при равенстве `curr == self.end` мутант вызывает `skip_bytes(0)`. На достижимом состоянии `pos_in_sequence` либо `0`, либо `0 < pos_in_sequence < span` текущей последовательности: при `0` цикл `skip_bytes` не входит, при положительном повторно выставляет то же `pos_in_sequence` и выходит, поэтому вызов — no-op и `next_match` получает то же состояние |
| `encoding/match_generator.rs` | `opt_forward_pass` `:6699:41` | `<` → `<=` в `if last_pos < cur + 1` | при равенстве `last_pos == cur + 1` тело только присваивает `last_pos = cur + 1`, то есть записывает уже стоящее значение; при `last_pos < cur + 1` обе формы истинны, при большем — обе ложны |
| `encoding/match_generator.rs` | `opt_pass` `:6934:41` | `+` → `*` в `const OPT_SIZE: usize = OPT_NUM + 3` | меняется только размер локального вектора `opt` (`4099` → `12288` слотов); все индексы к нему ограничены `OPT_NUM + 2`, содержимое читаемых слотов и последовательности вывода не меняются |
| `encoding/match_generator.rs` | `opt_pass` `:7048:45` | `>` → `>=` в `if opens_segment && abs_block_start > WINDOW_START_INDEX` | равенство возможно только при `abs_block_start == WINDOW_START_INDEX` (2), то есть у первого блока кадра, перед которым в `bt_buf` нет истории (словарь/префикс дописывают свои байты в `bt_buf`, поэтому их блоки имеют `abs_block_start > 2`). В таком состоянии при `ip = 0` дерево пусто, а повторы `[1,4,8]` с `ll0 = true` пробуют смещения `4`, `8`, `0` (все `> cur - base = 2`, либо `0` пропускается), так что кандидатов в позиции 0 нет; `get_all_matches` вставляет позицию 2 в хеш, и к следующей итерации (`ip = 1`) состояние дерева совпадает с вариантом, который сразу начал с `ip = 1`. Последовательности и итоговое состояние те же |
| `encoding/match_generator.rs` | `opt_pass` `:7145:25` | удалить поле `price` из `OptNode { price: MAX_PRICE, ... }` | `OptNode::default()` уже имеет `price = MAX_PRICE`, поэтому удалённое поле даёт ровно то же значение |
| `encoding/match_generator.rs` | `opt_pass` `:7146:25`, `:7146:40` | удалить поле `litlen`; `litlen + pos` → `litlen * pos` в seed-цикле `while pos < min_match` | позиции `1..min_match` получают `price = MAX_PRICE`; в `opt_forward_pass` при первом посещении каждой такой позиции `cur` условие `price <= opt[cur].price` истинно (цена литерала с предыдущего слота мала по сравнению с `MAX_PRICE`), поэтому `opt[cur] = opt[cur - 1]` перезаписывает и `price`, и `litlen` до любого чтения seed-значения. Значение `litlen` в этих слотах не читается |
| `encoding/match_generator.rs` | `opt_pass` `:7245:25` | `pos += 1` → `pos -= 1` и `pos *= 1` в `if ml == 0` внутри второго цикла цепочки | ветка недостижима: в этот цикл попадает только `last_stretch.mlen != 0` (иначе выше стоит `if last_stretch.mlen == 0 { ip += last_pos; continue; }`), а цикл построения цепочки пишет `opt[store_end] = last_stretch` и копирует в каждый следующий слот узел с `next.mlen > 0`; при `next.mlen == 0` он выходит до сдвига `store_start`. Поэтому все слоты `store_start..=store_end` имеют `mlen > 0`, и `ml == 0` в теле второго цикла никогда не выполняется |

## `encoding/match_generator.rs` — восьмой заход (снимок `84695de`, q5)

Локальный обход q5-выживших в четырёх диапазонных функциях
(`dfast_range_in`, `dfast_dict_range_in`, `fast_range_in`, `fast_dict_range_in`):
675 записей `MISSED`/`TIMEOUT` прогнаны по одной через `rust:1.99.1-bullseye`
(откат после каждого сайта, `cargo test --lib --no-default-features --features std
--quiet -- mutation_debt`). До новых тестов 472 записи уже ловились существующей
батареей, 200 выживали и 3 были таймаутами. Новые тесты восьмого захода убили **67**
записей; оставшиеся **133** записи разобраны ниже как эквивалентные/ненаблюдаемые,
ещё **3** — мутанты-петли (отмечены в `docs/mutation-baseline.md`). Строки — из
снимка `84695de`.

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `encoding/match_generator.rs` | `fast_dict_range_in` `:7373:17`, `:7373:25` | `iend - start > FAST_HASH_READ`: `-`→`+`, `>`→`>=` | при ложном исходном условии `start >= iend - 8 >= ilimit`; вход в блок сразу делает `ip1 = start + dict_step > ilimit` и `break` до записей в таблицы/`rep`, а хвост литералов `start..iend` совпадает с внешней ветвью; равенство `diff == 8` так же даёт немедленный `break` |
| `encoding/match_generator.rs` | `fast_dict_range_in` `:7410:36`, `:7410:40` (4 мутации) | `ip0 + 1 + 4 <= iend`: `+`→`*`/`-` в обоих `+` | цикл идёт при `ip0 < ilimit = iend - 8` (верхняя проверка `if ip1 > ilimit`), поэтому все формы `ip0+4`, `ip0-1+4`, `ip0+1*4`, `ip0+1-4` ≤ `iend`; `ip0 >= block_start >= 3` для загруженного словаря, вычитание не переполняется |
| `encoding/match_generator.rs` | `fast_dict_range_in` `:7420:37` (`*=`,`-=`), `:7446:41` (`*=`), `:7468:37` (`*=`) | `len += 1` в catch-up | `count_forward_fast` после сдвига `at`/`m0` стартует внутри уже подтверждённых равных байт: при `*=1` — на `k` байт раньше, при `-=1` в одиночном `if` — на 2 байта раньше; он пересчитывает эти байты и даёт тот же конец матча и сумму `len` |
| `encoding/match_generator.rs` | `fast_dict_range_in` `:7491:43` | `found_curr + 2 + FAST_HASH_READ` → `found_curr - 2 + ...` | исходное условие всегда истинно: матч заканчивается на `ip0 = at + len >= found_curr + 4`, а `ip0 <= ilimit = iend - 8 <= buf.len - 8`, значит `found_curr + 10 <= dropped + buf.len`; мутант `found_curr + 6` тоже истинен и не переполняется при `found_curr >= 2` |
| `encoding/match_generator.rs` | `fast_dict_range_in` `:7496:41`, `:7496:48` | `ip0 >= 2 && ip0 - 2 + 8 <= iend`: `&&`→`\|\|`; `-`→`/` | оба операнда истинны на каждом входе: `ip0` после матча ≥ 4 ≥ 2, `ip0 - 2 + 8 = ip0 + 6 <= iend - 2`; `ip0 / 2 + 8 <= (iend - 8)/2 + 8 = iend/2 + 4 <= iend` при `iend >= 8`. Запись тела не меняется |
| `encoding/match_generator.rs` | `fast_dict_range_in` `:7512:44`, `:7512:48` (×2), `:7513:37`, `:7513:52` (×2) | chase-цикл: `ip0 + 4 > iend` (`+`→`-`, `>`→`==`/`>=`) и `rep_idx + 4 > buf.len()` (`\|\|`→`&&`, `>`→`==`/`>=`) | цикл идёт под `while ip0 <= ilimit = iend - 8`, `rep_idx = ip0 - offset2 < ip0`; поэтому `ip0 ± 4 < iend <= buf.len` и `rep_idx + 4 < ip0 + 4 <= iend - 4 < buf.len`. Все сравнения ложны, `false && false == false`; выход определяют `overlap`/`read32` |
| `encoding/match_generator.rs` | `fast_range_in` `:7654:25` | `iend - start > FAST_HASH_READ`: `>`→`>=` | при `iend - start == 8` (и `iend >= 8`) имеем `ilimit = iend - 8 <= start`, пара `ip3 = start + step + 1 > ilimit` ломается до хеширования и записей; `anchor = start`, хвост литералов совпадает с ветвью `else if iend > start`. Мутация `:7654:17` (`-`→`+`) не эквивалентна при `iend < 8`: в этом случае `ilimit = iend - 8` переполняется, и она убита тестом `fast_range_in_segment_below_hash_read_stays_literals` десятого захода |
| `encoding/match_generator.rs` | `fast_range_in` `:7699:59`, `:7700:26` (×2), `:7889:32`, `:7890:33`, `:7890:39`, `:7890:43`, `:7891:33`, `:7891:53`, `:7893:28`, `:7893:39`, `:7900:40` (×3), `:7901:37`, `:7901:43` (×2), `:7901:47`, `:7902:37`, `:7902:57`, `:7911:42` (×2), `:7928:42` (×2), `:7973:32`, `:7974:33`, `:7974:39`, `:7974:43`, `:7975:33`, `:7975:53`, `:7977:28`, `:7977:39`, `:7982:40` (×3), `:7983:37`, `:7983:43` (×2), `:7983:47`, `:7984:37`, `:7984:57`, `:7993:42` (×2), `:8004:42` (×2) | 45 мутаций мёртвой ветки прикреплённого словаря (`source_floor`, `source_ok`, `attach_dict`, `from_dict`, `dict_low` ternary) | `fast_range_in` начинается с `if !fast.dict_table.is_empty() { return fast_dict_range_in(...) }`, поэтому `attach_dict = !dict_table.is_empty()` в остатке функции всегда `false`; блок `if !source_ok && attach_dict` и ветка `dict_low - dropped` недостижимы, `dict_table` пуст (`fast_dict_candidate` → `None`), а `source_ok` читается только в этой мёртвой ветке — окончательная приёмка кандидата ниже повторно вычисляет условия `at >= source_floor`, `at + 4 <= iend`, `read32(...) == read32(...)` |
| `encoding/match_generator.rs` | `fast_range_in` `:7863:37` (×2), `:7938:37`, `:8014:37` | `len += 1` в catch-up (`*=1`, `-=1` в одиночном `if`) | тот же пересчёт уже подтверждённых равных байт в `count_forward_fast`: сдвиг старта назад на 1–2 байта внутри `read32`/catch-up не меняет итоговую длину и конец матча |
| `encoding/match_generator.rs` | `fast_range_in` `:8087:37`, `:8087:44` | `ip0 >= 2 && ip0 - 2 + 8 <= iend`: `&&`→`\|\|`, `-`→`/` | после матча `ip0 >= 4 >= 2` и `ip0 + 6 <= iend - 2 < iend`; `ip0/2 + 8 <= iend/2 + 4 <= iend` при `iend >= 8`; оба операнда всегда истинны, тело выполняется одинаково |
| `encoding/match_generator.rs` | `fast_range_in` `:8108:47`, `:8108:51` (×2) | chase-цикл `ip0 + 4 > iend`: `+`→`-`, `>`→`==`/`>=` | цикл идёт под `while rep2 > 0 && ip0 <= ilimit = iend - 8`; `ip0 - 4 <= iend - 12 < iend`, `ip0 + 4 <= iend - 4 < iend`, поэтому все сравнения ложны, как и исходное; выход по `outside`/`read32` |
| `encoding/match_generator.rs` | `dfast_dict_range_in` `:8342:27`, `:8342:31` (4 мутации) | `ip + 1 + 4 <= iend`: `+`→`*`/`-` в обоих `+` | уже описано в пятом заходе (строка выше): `while ip < ilimit = iend - 8` даёт `ip <= iend - 9`, все четыре формы ≤ `iend` |
| `encoding/match_generator.rs` | `dfast_dict_range_in` `:8432:25`, `:8538:25` | `len += 1` → `len *= 1` в catch-up | пересчёт `count_forward_fast` от сдвинутого `m+len`/`at+len` захватывает уже подтверждённые равные байты, итоговый конец матча и суммарная длина те же |
| `encoding/match_generator.rs` | `dfast_dict_range_in` `:8376:39`, `:8376:43` (×2), `:8377:33`, `:8377:48` (×2), `:8464:35`, `:8464:39` (×2), `:8465:29`, `:8465:44` (×2), `:8570:35`, `:8570:39` (×2), `:8571:29`, `:8571:44` (×2) | 18 мутаций chase-условий `ip + 4 > iend` (`+`→`-`, `>`→`==`/`>=`) и `rep_idx + 4 > buf.len()` (`\|\|`→`&&`, `>`→`==`/`>=`) в обоих chase-циклах (long и short ветки) | циклы выполняются при `ip <= ilimit = iend - 8` и `rep_idx = rep_abs - dropped < ip`; поэтому `ip - 4 > iend` ложно, `ip + 4 ==/>= iend` ложно, `rep_idx + 4 ==/>= buf.len` ложно; `false && false == false`. Выход определяют `!overlap`/`read32` |
| `encoding/match_generator.rs` | `dfast_dict_range_in` `:8496:34` | `match_short_abs > prefix_lowest_abs` → `>=` в source-ветке | в эту ветку попадают только при `short_from_dict = match_short_abs <= prefix_lowest_abs == false`, то есть строго `>`, поэтому `>` и `>=` дают одинаковый результат; мутации `==`/`<` убиты тестами |
| `encoding/match_generator.rs` | `dfast_dict_range_in` `:8531:60` | `cand_abs < prefix_lowest_abs` → `<=` (флаг `from_dict` short-кандидата без long3) | равенство недостижимо для достижимых кандидатов: source-ветка уже требует `match_short_abs > prefix_lowest_abs`, а dictionary-кандидат лежит внутри словаря `dict_low < abs < dict_end <= prefix_lowest_abs` (при `dict_end == 0` словарных кандидатов нет). Поэтому `<` и `<=` всегда совпадают |
| `encoding/match_generator.rs` | `dfast_range_in` `:8905:58`, `:8910:61` (×2), `:8915:58`, `:8919:57` (×2), `:9201:51`, `:9221:58`, `:9226:61` (×2), `:9231:58`, `:9235:57` (×2), `:9257:55`, `:9261:59` | 15 арифметических мутаций аргументов `ins_trace(...)` | `ins_trace` под `#[cfg(not(feature = "instrumentation"))]` пустая (`let _ = (tag, table, idx);`); аргументы не читаются и состояние таблиц/последовательностей не меняют (уже отмечено в пятом заходе) |
| `encoding/match_generator.rs` | `dfast_range_in` `:8888:44` (×2), `:9186:47`, `:9186:52` (×2) | 5 арифметических мутаций аргумента `counters::skipped(...)` | в поверхности без `instrumentation` `counters::skipped` — пустая `#[inline(always)] fn skipped(_n: usize) {}`; аргумент не влияет на наблюдаемое состояние (уже отмечено в пятом заходе) |
| `encoding/match_generator.rs` | `dfast_range_in` `:8907:32`, `:8907:38`, `:9223:32`, `:9223:38` | `if ip >= 2 && ip - 2 + 8 <= iend`: `&&`→`\|\|`; `-`→`/` | после матча `ip >= 4 >= 2`, `ip - 2 + 8 = ip + 6 <= iend - 2 < iend`; `ip / 2 + 8 <= iend / 2 + 4 <= iend` при `iend >= 8`; оба операнда всегда истинны, поэтому `&&` и `\|\|` совпадают, а `/` сохраняет истинность ветки |
| `encoding/match_generator.rs` | `dfast_range_in` `:8941:31`, `:9258:31` | `if ip + FAST_HASH_READ <= iend` → `ip - FAST_HASH_READ <= iend` в chase-цикле | тело chase-цикла исполняется только после успешного `read32` на позиции `ip`; при `ip <= ilimit = iend - 8` исходное `ip + 8 <= iend` истинно, а `ip >= 8` в этой точке (минимальный конец предыдущего матча с учётом проверок `offset`/`dict_start`; для меньшего `ip` сравнение `read32` с источником требует совпадения с уже равным байтом и удлиняет матч). Значит `ip - 8 <= iend` истинно и не переполняется |
| `encoding/match_generator.rs` | `dfast_range_in` `:9084:53`, `:9119:53`, `:9136:43` | `match_index_l > dropped`, `match_index_s > dropped`, `match_index_l1 > dropped` → `>=` | при равенстве `match_index == dropped` соответствующий относительный индекс равен `0`, а следующая проверка `at > window_low` / `short_at > window_low` / `at3 > window_low` строго отвергает `0`, так как `window_low >= 0`; кандидат не принимается, меняется только лишняя арифметика |
| `encoding/match_generator.rs` | `dfast_range_in` `:9249:31`, `:9249:35` (×2) | `if ip + 4 > iend \|\| read32(...) != read32(...)`: `+`→`-`, `>`→`==`/`>=` | chase-цикл идёт при `ip <= ilimit = iend - 8`, поэтому `ip - 4 <= iend - 12 < iend`, `ip + 4 <= iend - 4 < iend`: все три сравнения ложны, как исходное; выход по `read32` |
| `encoding/match_generator.rs` | `dfast_range_in` `:9030:22` | `while ip < ilimit` → `<=` | при входе с `ip == ilimit` тело сразу считает `ip1 = ip + step > ilimit` и делает `break` до хеширования и записей; наблюдение совпадает с невыполнением итерации (уже отмечено в пятом заходе; локальный прогон восьмого захода подтвердил эквивалентность) |


## `encoding/match_generator.rs` — девятый заход (снимок `84695de`, q5)

Полный перезамер очереди не запускался (активна `ZSTD-2.2.39` на `q6`). Из q5-логов
взяты все `MISSED`/`TIMEOUT`-записи файла вне уже пройденных групп — **444 записи**,
не входившие в диапазоны fast/dfast, opt-проходы, OptLdm, add_data/commit_flat_window,
RowFinder::search, load_dictionary_content, next_sequence_impl, limit_table_update,
fast_fill_in/dfast_fill_in/dfast_fill_copy, short_eq, common_prefix_len_and_order,
HashChain::insert_range, limited_cursor. Все 444 записи локально прогнаны по одной в
`rust:1.99.1-bullseye` с откатом после каждого сайта против тестов HEAD `d285aa9`
(`cargo test --lib --no-default-features --features std --quiet -- mutation_debt`):
**277** уже ловились существующими тестами, **147** выживали, **20** были
таймаутами-петлями. Затем новые тесты девятого захода прогнаны на 159 записях из
выживших/таймаутов: **91** из 147 выживавших убит новыми тестами (ещё **2** сайта
`HashChain::find_best` добиты после того, как тест был переведён на ненулевой `base`),
**53** классифицированы эквивалентными/ненаблюдаемыми, **1** — мутант-петля
(`HashChain::insert_and_find_first` `:4294:17`, в текущих тестах цикл не входит),
**20** таймаутов оставлены отдельно. По каждой из 15 новых test-функций локально
проверена своя характерная мутация (19 одиночных прогонов с фильтром только по этой
функции): все 19 падают именно на своей правке.

| функция | записей q5 | уже ловилось | убито новыми | эквивалент | timeout/петля |
|---|---:|---:|---:|---:|---:|
| `MatchGenerator::ldm_over_flat` | 52 | 50 | 2 | 0 | 0 |
| `BtTree::get_all_matches` | 45 | 34 | 5 | 3 | 3 |
| `BtTree::best_match_within` | 34 | 28 | 1 | 4 | 1 |
| `MatchGenerator::start_matching_with_ldm` | 26 | 22 | 4 | 0 | 0 |
| `BtTree::get_dict_matches` | 14 | 1 | 10 | 3 | 0 |
| `BtTree::descend` | 11 | 8 | 0 | 2 | 1 |
| `MatchGenerator::fast_fill_dict` | 10 | 7 | 1 | 2 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::debug_dump_tree` | 9 | 0 | 0 | 9 | 0 |
| `BtTree::insert_and_find_first_index_hash3` | 9 | 8 | 0 | 0 | 1 |
| `HashChain::find_best` | 9 | 4 | 3 | 2 | 0 |
| `BtTree::insert_bt1` | 8 | 6 | 0 | 1 | 1 |
| `MatchGenerator::combine` | 8 | 6 | 0 | 1 | 1 |
| `MatchGenerator::dfast_dict_insert` | 8 | 7 | 1 | 0 | 0 |
| `MatchGeneratorDriver::reset_impl` | 8 | 3 | 5 | 0 | 0 |
| `RowFinder::update_internal` | 8 | 2 | 4 | 0 | 2 |
| `MatchGenerator::dfast_fill_dict` | 7 | 4 | 0 | 3 | 0 |
| `MatchGenerator::extend_backwards` | 7 | 6 | 0 | 0 | 1 |
| `MatchGenerator::store_match` | 6 | 4 | 0 | 0 | 2 |
| `MatchGeneratorDriver::reset_for_frame` | 6 | 0 | 6 | 0 | 0 |
| `HashChain::hash_ptr` | 5 | 5 | 0 | 0 | 0 |
| `MatchGenerator::count_match_back_at` | 5 | 0 | 1 | 4 | 0 |
| `MatchGenerator::dfast_dict_candidate` | 5 | 5 | 0 | 0 | 0 |
| `fast_dict_candidate` | 5 | 5 | 0 | 0 | 0 |
| `BtTree::prepare` | 4 | 0 | 0 | 4 | 0 |
| `DFastWindow::begin_frame` | 4 | 0 | 4 | 0 | 0 |
| `FlatWindow<'_>::block_start` | 4 | 4 | 0 | 0 | 0 |
| `HashChain::hash_tail_word` | 4 | 4 | 0 | 0 | 0 |
| `HashChain::trim_front` | 4 | 3 | 0 | 1 | 0 |
| `MatchGenerator::candidate_at` | 4 | 4 | 0 | 0 | 0 |
| `MatchGenerator::register_upto` | 4 | 3 | 0 | 0 | 1 |
| `MatchGenerator::search_tail` | 4 | 3 | 1 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::start_matching` | 3 | 0 | 3 | 0 | 0 |
| `BtTree::lowest_match_index` | 3 | 2 | 0 | 1 | 0 |
| `BtTree::update_dubt` | 3 | 2 | 0 | 0 | 1 |
| `MatchGenerator::common_prefix_len_from` | 3 | 3 | 0 | 0 | 0 |
| `MatchGenerator::ldm_applies` | 3 | 0 | 3 | 0 | 0 |
| `MatchGenerator::start_matching_opt` | 3 | 2 | 1 | 0 | 0 |
| `MatchGeneratorDriver::precompute_job_ldm` | 3 | 0 | 3 | 0 | 0 |
| `RowFinder::insert` | 3 | 3 | 0 | 0 | 0 |
| `RowFinder::trim_front` | 3 | 3 | 0 | 0 | 0 |
| `count_forward_fast` | 3 | 3 | 0 | 0 | 0 |
| `counters::trace_pos` | 3 | 0 | 0 | 3 | 0 |
| `salted_hash` | 3 | 3 | 0 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::block_size` | 2 | 1 | 0 | 0 | 1 |
| `<impl Matcher for MatchGeneratorDriver>::job_ldm_applies` | 2 | 0 | 2 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::set_dictionary_entropy_tables` | 2 | 0 | 2 | 0 | 0 |
| `BtTree::insert_dubt1` | 2 | 2 | 0 | 0 | 0 |
| `DFastWindow::append` | 2 | 1 | 0 | 1 | 0 |
| `FlatWindow<'_>::base` | 2 | 2 | 0 | 0 | 0 |
| `FlatWindow<'_>::cur_len` | 2 | 2 | 0 | 0 | 0 |
| `MatchGenerator::evaluate_at` | 2 | 0 | 2 | 0 | 0 |
| `MatchGenerator::first_repeat_candidate_at` | 2 | 0 | 2 | 0 | 0 |
| `MatchGenerator::next_sequence` | 2 | 1 | 0 | 0 | 1 |
| `MatchGeneratorDriver::job_ldm_applies` | 2 | 0 | 2 | 0 | 0 |
| `MatchGeneratorDriver::job_ldm_exhausted` | 2 | 0 | 2 | 0 | 0 |
| `RowFinder::update_full` | 2 | 1 | 0 | 0 | 1 |
| `counters::snapshot` | 2 | 0 | 0 | 2 | 0 |
| `counters::trace` | 2 | 0 | 0 | 2 | 0 |
| `highbit` | 2 | 2 | 0 | 0 | 0 |
| `probe_stats::bump` | 2 | 0 | 2 | 0 | 0 |
| `probe_stats::take` | 2 | 0 | 2 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::commit_space` | 1 | 0 | 1 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::precompute_job_ldm` | 1 | 0 | 1 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::reset_stream_segment` | 1 | 0 | 1 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::reset_with_parameters` | 1 | 0 | 1 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::seed_history` | 1 | 0 | 1 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::set_rep_offsets` | 1 | 0 | 1 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::set_stream_segments_exact` | 1 | 0 | 1 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::set_streaming_slides` | 1 | 0 | 1 | 0 | 0 |
| `<impl Matcher for MatchGeneratorDriver>::skip_matching` | 1 | 0 | 1 | 0 | 0 |
| `BtTree::update_tree` | 1 | 0 | 0 | 0 | 1 |
| `FlatWindow<'_>::buf` | 1 | 1 | 0 | 0 | 0 |
| `FlatWindow<'_>::fill` | 1 | 1 | 0 | 0 | 0 |
| `FlatWindow<'_>::limit_cursor` | 1 | 0 | 1 | 0 | 0 |
| `FlatWindow<'_>::range` | 1 | 1 | 0 | 0 | 0 |
| `HashChain::insert_and_find_first` | 1 | 0 | 0 | 0 | 1 |
| `MatchGenerator::bt_candidate_at` | 1 | 0 | 0 | 0 | 1 |
| `MatchGenerator::common_prefix_len_words` | 1 | 1 | 0 | 0 | 0 |
| `MatchGenerator::gain` | 1 | 1 | 0 | 0 | 0 |
| `MatchGenerator::hash_candidate_at` | 1 | 0 | 1 | 0 | 0 |
| `MatchGenerator::hc_candidate_at` | 1 | 0 | 1 | 0 | 0 |
| `MatchGenerator::mismatch_chunks` | 1 | 0 | 0 | 1 | 0 |
| `MatchGenerator::probe_byte_matches` | 1 | 0 | 1 | 0 | 0 |
| `MatchGenerator::row_candidate_at` | 1 | 1 | 0 | 0 | 0 |
| `MatchGenerator::set_rep_offsets` | 1 | 0 | 1 | 0 | 0 |
| `MatchGenerator::slides_at` | 1 | 0 | 0 | 1 | 0 |
| `MatchGenerator::start_matching_with_ldm_flat` | 1 | 1 | 0 | 0 | 0 |
| `MatchGeneratorDriver::ldm_params` | 1 | 0 | 1 | 0 | 0 |
| `MatchGeneratorDriver::reset_stream_segment` | 1 | 0 | 1 | 0 | 0 |
| `MatchGeneratorDriver::set_compressed_literals` | 1 | 0 | 1 | 0 | 0 |
| `MatchGeneratorDriver::set_ldm` | 1 | 1 | 0 | 0 | 0 |
| `MatchGeneratorDriver::set_stream_segments_exact` | 1 | 0 | 1 | 0 | 0 |
| `MatchGeneratorDriver::take_pooled` | 1 | 0 | 1 | 0 | 0 |
| `counters::reset` | 1 | 0 | 0 | 1 | 0 |
| `ins_trace` | 1 | 0 | 0 | 1 | 0 |
| `seq_trace` | 1 | 0 | 0 | 1 | 0 |
| **итого** | **444** | **277** | **93** | **53** | **21** |

Подтверждённые убийства новыми тестами (сгруппировано; все сайты — из q5-логов
`84695de` и подтверждены одиночным локальным прогоном):

- `BtTree::get_dict_matches` (10): `:2553:44` (base в хеше), `:2554:35` (`==`),
  `:2555:18` (`/`), `:2562:40` (`>=`), `:2581:33` (`==`, `>=`), `:2581:40` (`&&`),
  `:2581:48` (`*`), `:2596:51`, `:2597:45` (base в m_rel/c_rel).
- `BtTree::get_all_matches` (5): `:2669:57`, `:2713:51`, `:2713:66`, `:2790:40`,
  `:2790:48`.
- `BtTree::best_match_within` (1): `:2977:29`.
- `RowFinder::update_internal` (4): `:1018:17`, `:1020:23` (×2), `:1026:19`.
- `DFastWindow::begin_frame` (4): `:1854:25` (×2), `:1854:42` (×2), плюс `:1859:44`.
- `FlatWindow::limit_cursor` (1): `:1702:9`.
- `HashChain::find_best` (3): `:4354:29`, `:4395:29`, `:4403:23`.
- `MatchGeneratorDriver::reset_for_frame` (6), `reset_impl` (5):
  `:3199:13`, `:3199:36`, `:3200:13`, `:3201:13`, `:3201:63`, `:3202:13`;
  `:3291:13`, `:3292:37` (×2), `:3292:56` (×2).
- `MatchGeneratorDriver`/`Matcher`-обёртки (18): `set_compressed_literals`,
  `take_pooled`, `set_rep_offsets` (trait+inherent), `reset_with_parameters`,
  `job_ldm_applies` (trait+inherent), `job_ldm_exhausted`, `precompute_job_ldm`
  (trait+inherent, включая `:3724:65` `+`→`*`/`-`), `set_dictionary_entropy_tables`
  (обе), `seed_history`, `set_streaming_slides`, `set_stream_segments_exact`
  (trait+inherent), `reset_stream_segment` (trait+inherent), `commit_space`,
  `skip_matching`, `ldm_params`, `start_matching` (три сайта: `:3614:50`,
  `:3618:43`, `:3618:47`).
- `MatchGenerator::start_matching_opt` (1): `:6908:26` (граница
  `block_len == MIN_SRC_FOR_SEEDING`).
- LDM: `ldm_applies` (3: `:6144:9`, `:6144:46`, `:6144:54`),
  `start_matching_with_ldm` (4: `:6181:24` ×2, `:6204:69` ×2),
  `ldm_over_flat` (2: `:6307:24` ×2).
- Прочее: `probe_stats::bump`/`take` (4), `search_tail` (`:5464:25`),
  `hc_candidate_at` (`:5499:85`), `hash_candidate_at` (`:5607:24`),
  `first_repeat_candidate_at` (`:5683:49` `<=`), `probe_byte_matches` (`:5790:9`),
  `evaluate_at` (`:5816:22` ×2), `fast_fill_dict` (`:5972:43`),
  `count_match_back_at` (`:6386:18`), `dfast_dict_insert` (`:8647:36`).

Все 53 эквивалентных/ненаблюдаемых сайта (строки — из `84695de`):

| файл | место | мутация | почему эквивалентна / ненаблюдаема |
|---|---|---|---|
| `encoding/match_generator.rs` | `counters` `:205:9` (×3), `:215:9`, `:215:24`, `:279:9`, `:307:9` | `trace_pos` → `None`/`Some(0)`/`Some(1)`, `trace` → `()`, `==`→`!=`, `snapshot`/`reset` | весь модуль `counters` объявлен под `#[cfg(feature = "instrumentation")]`; в тестовой сборке без этой фичи компилируется только заглушка (`#[cfg(not(feature = "instrumentation"))]`, строки 440+), а её `trace` пуст, `snapshot` возвращает `Default::default()`, `reset` пуст — мутации в некомпилируемом модуле не меняют бинарник |
| `encoding/match_generator.rs` | `counters` `:470:9` | `snapshot` → `Snapshot::default()` | это и так заглушка без `instrumentation`, возвращает `Snapshot::default()`; замена тождественна |
| `encoding/match_generator.rs` | `ins_trace` `:590:5`, `seq_trace` `:610:5` | замена функции на `()` | при `not(feature = "instrumentation")` тело — `let _ = (...)` без побочных эффектов; замена на `()` не меняет наблюдаемое состояние |
| `encoding/match_generator.rs` | `debug_dump_tree` `:3406:9`, `:3410:75` (×2), `:3411:29` (×2), `:3411:40` (×2), `:3411:44` (×2) | замена/арифметика внутри `debug_dump_tree` | метод целиком под `#[cfg(feature = "instrumentation")]`; без фичи его нет в трейте и он не компилируется |
| `encoding/match_generator.rs` | `DFastWindow::append` `:1906:27` | `self.buf.len() > limit` → `>=` | при равенстве `excess = len - limit = 0`, `drain(..0)` и `dropped += 0` — no-op, совпадает с невходом в ветку |
| `encoding/match_generator.rs` | `BtTree::lowest_match_index` `:2105:46` | `>` → `>=` | при `curr.saturating_sub(lowest_valid) == reach` в исходной `else`-ветке возвращается `lowest_valid`, а мутант возвращает `curr - reach == lowest_valid`; значения совпадают |
| `encoding/match_generator.rs` | `BtTree::prepare` `:2143:34` (`*`→`+`, `*`→`/`), `:2143:42` (`+`→`*`, `+`→`-`) | условие `self.nodes.len() != 2 * nodes + 1` | условие лишь выбирает между переаллокацией `alloc::vec![0; 2*nodes+1]` с `mask = nodes - 1` и `nodes.fill(0)` с уже установленным `mask == nodes - 1`; итоговое состояние (`nodes` из нулей, тот же `mask`) одинаково |
| `encoding/match_generator.rs` | `BtTree::descend` `:2326:33` | `match_length > match_end_idx - match_index` → `>=` | при равенстве присваивание `match_end_idx = match_index + match_length` записывает существующее значение; состояние не меняется |
| `encoding/match_generator.rs` | `BtTree::descend` `:2336:53` | `<` → `<=` при сравнении байт | до этой строки `common_prefix_len_from` остановился на несовпадающем байте (равенство до конца `iend` отсечено `break` выше), поэтому байты различны и `<`/`<=` выбирают одну ветку |
| `encoding/match_generator.rs` | `BtTree::insert_bt1` `:2401:40` | `best_length > 384` → `>=` | при `best_length == 384` исходно `positions = 0`, а мутант даёт `192.min(384 - 384) = 0`; результат тот же |
| `encoding/match_generator.rs` | `BtTree::get_dict_matches` `:2554:35` | `self.mask < high - low` → `<=` | при `mask == high - low` исходная `else` даёт `low`, мутант даёт `high - mask == low`; то же значение |
| `encoding/match_generator.rs` | `BtTree::get_dict_matches` `:2598:28` | `data[m_rel] < data[c_rel]` → `<=` | `count_forward` перед строкой останавливается на несовпадении (случай `curr + match_length == iend` отсечён строкой `:2593`), поэтому байты различны; ветки совпадают |
| `encoding/match_generator.rs` | `BtTree::get_all_matches` `:2643:54` (×2) | `next_to_update - curr` → `+`/`/` в аргументе `counters::tree_ahead` | без `instrumentation` `counters::tree_ahead(_n: usize)` — пустая inline-функция, аргумент не читается |
| `encoding/match_generator.rs` | `BtTree::get_all_matches` `:2780:33` | `match_length > match_end_idx - match_index` → `>=` | при равенстве присваивается то же значение `match_end_idx` |
| `encoding/match_generator.rs` | `BtTree::best_match_within` `:2864:54` (×2) | `next_to_update - pos` → `+`/`/` в аргументе `counters::tree_ahead` | аргумент пустой заглушки `counters::tree_ahead` без `instrumentation` |
| `encoding/match_generator.rs` | `BtTree::best_match_within` `:2978:33` | `match_length > match_end_idx - match_index` → `>=` | при равенстве присваивается то же значение |
| `encoding/match_generator.rs` | `BtTree::best_match_within` `:3004:61` | `<` → `<=` при сравнении байт | на достижимом входе `pos + match_length < iend` (иначе предыдущий `break`/выход за блок), а `count_forward` остановился на несовпадении; байты различны |
| `encoding/match_generator.rs` | `HashChain::trim_front` `:4193:43` | `next_to_update < dropped` → `<=` | при равенстве `next_to_update == dropped` исходная ветка ничего не делает, мутант присваивает `dropped` — то же значение |
| `encoding/match_generator.rs` | `HashChain::find_best` `:4337:53` | `curr - lowest_valid > max_distance` → `>=` | при равенстве исходная `else` возвращает `lowest_valid`, а мутант `curr - max_distance == lowest_valid`; значение одинаково |
| `encoding/match_generator.rs` | `HashChain::find_best` `:4393:27` | `current_ml > ml` → `>=` | `current_ml` после проверки 4-байтного слова (`probe`) либо `0`, либо строго `> ml` (при длине ровно `ml` байт на позиции `ml` различается, слово не совпадает); равенство невозможно |
| `encoding/match_generator.rs` | `MatchGenerator::combine` `:5371:54` | `repeat.1 + REP_MATCH_SLACK` → `-` | `REP_MATCH_SLACK == 0`, поэтому `+ 0` и `- 0` тождественны |
| `encoding/match_generator.rs` | `MatchGenerator::first_repeat_candidate_at` `:5683:49` | `block_end - pos < 4` → `==` | при `remaining < 4` мутант идёт дальше, но `count_match_back_at` в конце имеет тот же порог `limit < 4` и вернёт 0, после чего `len >= 4` ложно; результат `None` в обоих вариантах |
| `encoding/match_generator.rs` | `MatchGenerator::fast_fill_dict` `:5969:43`, `:5978:61` | `\|` → `^` в упаковке `(pos << 8) \| (hash & 0xff)` | младшие 8 бит сдвинутой позиции нулевые, а тег занимает ровно младшие 8 бит; множества бит не пересекаются, `\|` и `^` дают одинаковое слово |
| `encoding/match_generator.rs` | `MatchGenerator::dfast_fill_dict` `:6090:31` | `(at + i)` → `(at - i)` | присваивание внутри `if i == 0`, где `i` всегда 0; `at + 0 == at - 0` |
| `encoding/match_generator.rs` | `MatchGenerator::dfast_fill_dict` `:6090:57`, `:6095:57` | `\|` → `^` в упаковке `((at + i) << 8) \| (hash & 0xff)` | те же непересекающиеся биты, что и в `fast_fill_dict` |
| `encoding/match_generator.rs` | `MatchGenerator::count_match_back_at` `:6401:28` | `self.flat.len() - source_idx < 4` → `+` | на достижимом входе `limit = block_end - pos >= 4`, `cursor_idx = flat.len() - (last.data.len() - pos)`, `source_idx = cursor_idx - offset`, поэтому `flat.len() - source_idx = (last.data.len() - pos) + offset >= limit + 1 >= 5`; исходное условие всегда ложно. Сумма `flat.len() + source_idx` тоже `>= 4` при `flat.len() >= 4` (из `limit >= 4`), поэтому мутант тоже ложен |
| `encoding/match_generator.rs` | `MatchGenerator::count_match_back_at` `:6401:41` | `< 4` → `<=` / `==` | то же значение `flat.len() - source_idx >= 5`: ни `<= 4`, ни `== 4` не выполняется; обе формы всегда ложны, как и исходное `< 4` |
| `encoding/match_generator.rs` | `MatchGenerator::count_match_back_at` `:6413:16` | `pre > 0` → `>=` | `offset == 0` отсечён выше, `limit >= 4`, значит `pre = min(offset, 4, limit) >= 1`; `pre > 0` и `pre >= 0` обе истинны |
| `encoding/match_generator.rs` | `MatchGenerator::mismatch_chunks` `:6589:13` | `count * N` → `/ N` | обе формы возвращают позицию первого несовпадения/конца: исходная `off = k*N` и хвост с `off`, мутант начинает хвост с меньшего `off' = k/N`, но все байты до первого несовпадения равны, и `off' + (m - off') == m == off + (m - off)` |
| `encoding/match_generator.rs` | `MatchGenerator::slides_at` `:9416:30` | `period > 0` → `>=` | при `period == 0` и `offset > 0` `offset.is_multiple_of(0)` в Rust возвращает `false` (для `offset != 0`), поэтому мутант всё равно возвращает `false`; при `offset == 0` оба варианта короткозамыкаются в `false` |


## `encoding/match_generator.rs` — десятый заход (снимок q7, `693bddf`)

Перезамер q7 на `693bddf` (4 шарда, `TIMEOUT=300`, `STATE=mut-state-q7`) дал для файла
**4195 сайтов, 3838 caught / 239 missed / 85 timeout / 33 unviable, score 0.922**.
Из 239 `missed`:
- **234** уже описаны эквивалентными/ненаблюдаемыми в таблицах выше (строки q5/q6;
  `short_eq` delete-arm сайты `:6433`–`:6438` покрыты строкой `:6432:13`–`:6442:13`);
- **5** сайтов убиты тестами этого захода (по одному локальному прогону в контейнере
  `rust:1.99.1-bullseye`, с откатом):
  `fast_range_in :7654:17` (`-`→`+`, `iend < 8` переполняет `iend - 8`),
  `fast_range_in :8007:53` (guard `dropped + m0 >= prefix` → `false`),
  `fast_range_in :8007:86` (`prefix - dropped` → `prefix + dropped`),
  `dfast_range_in :8868:47` (`match_start > anchor` → `>=`),
  `BtTree::get_dict_matches :2581:48` (`curr + match_length == iend` →
  `curr - match_length == iend`, переполняется при `curr < match_length`).
  Первый (`:7654:17`) и последний (`:2581:48`) пункты снимают прежние записи об
  эквивалентности `:7654` и `:2581:48`, которые не учитывали переполнение в `debug`-сборке;
- **85 timeout** — мутанты-петли/зависания существующих lib-тестов; они не считаются
  ни убитыми, ни эквивалентными и перечислены по функциям в `docs/mutation-baseline.md`
  (раздел «Десятый заход»).

Новые тесты десятого захода (`mod mutation_debt`, 120 → 124 теста):
`fast_range_in_segment_below_hash_read_stays_literals`,
`fast_range_ext_second_probe_floor_guards`,
`dfast_ext_short_match_at_anchor_does_not_catch_up`,
`btree_get_dict_matches_small_curr_end_check_does_not_underflow`.

## Кодек блоков — q7 (снимок `edcc11a`)

Перезамер q7 (`~/.cache/rrl/mut-state-q6`, 642 сайта: 577 caught / 51 missed / 0 timeout /
14 unviable) оставил после закрытия тестами три новых неразличаемых места в
`encoding/blocks/compressed.rs`. Остальные `missed` — 20 фантомов `instrumentation` и 9 мест
из таблицы «Кодек блоков» выше (`extend_match_literals` ×3, `encode_fse_table_modes` ×2,
`choose_table`, `estimate_stream`, `derive_target_splits`, `encode_sequences`).

| файл | место | мутация | почему эквивалентна / недостижима |
|---|---|---|---|
| `encoding/blocks/compressed.rs` | `encode_seqnum` `:1256:40` | `\|` → `^` в `((seqnum >> 8) \| 0x80)` | ветка `128..=0x7FFF`: `seqnum >> 8` лежит в `0..=0x7F`, бит `0x80` в нём всегда нулевой; OR и XOR с `0x80` дают ту же константу |
| `encoding/blocks/compressed.rs` | `compress_block_split` `:621:42` | удаление `!` в `!src_slice.is_empty()` | каждая партиция содержит хотя бы одну последовательность, а `encode_match_len` для `0..=2` уходит в `unreachable!`, поэтому `src_offsets[seq_end] - src_offsets[seq_start] >= 3`; последняя партиция заканчивается на `block_src.len()`, который по контракту матчера содержит все байты последовательностей. Значит `src_slice` непуст на любом непаникующем входе, и условие совпадает с исходным |
| `encoding/blocks/compressed.rs` | `estimate_literals` `:1847:25` | `<` → `<=` в `old_size < lit_size` | равенство `old_size == lit_size` может изменить ветку только при `h_size + 12 >= lit_size`; но раньше уже отобрано `h_size + new_size < lit_size`, а каждая встречающаяся буква имеет код шириной ≥ 1 бит, поэтому `new_size >= lit_size / 8` и `lit_size < 96`. В оставшемся окне `64..=95` перебор распределений (сетка по поддержке/`max_symbol` и 260 тыс. случайных) ни разу не дал `h_size >= lit_size - 12`: максимум `h_size + 12 - lit_size = -26` |

## `decoding/sequence_execution.rs` — q6 (снимок `edcc11a`)

Перезамер q6 на `edcc11a`: **53 сайта, 47 caught / 3 missed / 1 timeout / 2 unviable,
score 0.922**. Три `missed` — эквивалентные места; каждое подтверждено одиночным прогоном
полного `--lib` в контейнере `rust:1.99.1-bullseye` с монтированием эталона
(`--features dict_builder,fuzz_exports,zlib,lz4,lzma`): **3/3 — `rc=0`, 806 passed,
0 failed**.

| файл | место | мутация | почему эквивалентна / недостижима |
|---|---|---|---|
| `decoding/sequence_execution.rs` | `execute_sequences` `:25:19` | `seq.ll > 0` → `>=` | при `ll == 0` ветка вычисляет `high = literals_copy_counter`; инвариант `literals_copy_counter <= literals_buffer.len()` (поддерживается проверкой перед срезом на каждом шаге) делает `high > len` ложным, срез `[counter..counter]` пуст, `literals_copy_counter += 0`, а `DecodeBuffer::push` пустого среза — no-op (`RingBuffer::extend` выходит на `len == 0`, `total_output_counter += 0`). Наблюдаемое состояние совпадает с пропуском ветки |
| `decoding/sequence_execution.rs` | `execute_sequences` `:61:30` | `literals_copy_counter < scratch.literals_buffer.len()` → `<=` | при равенстве хвост пуст: `rest_literals` — пустой срез, `push` — no-op, `seq_sum += 0`, проверка `max_block_decoded_len` и финальный `assert` не меняются. При `instrumentation` появилась бы лишняя запись `record_tail` с нулевой длиной, но в поверхности без `instrumentation` её нет |
| `decoding/sequence_execution.rs` | `do_offset_history` `:140:13` | delete match arm `2` в ветке `lit_len == 0` | тело `2 =>` текстуально совпадает с телом `_ =>` (`scratch[2] = scratch[1]; scratch[1] = scratch[0]; scratch[0] = actual_offset;`), поэтому после удаления `offset_value == 2` попадает в `_` с тем же результатом; `actual_offset` для `2` вычисляется раньше в отдельном match (`1..=2 => scratch[2]`) и не затронут |

## `decoding/ringbuffer.rs` — q6 (снимок `edcc11a`)

Перезамер q6 на `edcc11a`: **133 сайта, 121 caught / 3 missed / 0 timeout / 9 unviable,
score 0.976**. Все три `missed` (`:184:22`, `:187:22`, `:478:18`) — эквивалентные места
из таблицы выше. Каждое применено поодиночке в контейнере `rust:1.99.1-bullseye` с
обязательными монтированиями эталона (`--lib --features dict_builder,fuzz_exports,zlib,lz4,lzma`):
база — **806 passed, 0 failed**; **3/3 — применено поодиночке, rc=0, 806 passed, 0 failed**,
после каждого отката `git status --short` чист.

Достижимость изменённых путей отдельно проверена временной пробой (вставки `eprintln!` в
`extend`/`extend_and_fill`, затем откат файла): по полному `--lib` с `--nocapture`
`in_f2 == 0` сработало **1 542 260** раз, `fill1 == fill_length` — **793** раза,
`in_f1 == 0` — **0** раз. Последнее согласуется с инвариантом: после раннего возврата
`len == 0` и `reserve(len)` ёмкость `cap > 0`, а первая свободная часть (`buf + tail`,
длина `len_after_tail`) непуста всегда (`head - tail` при `tail < head`, иначе `cap - tail`
при `tail < cap`), поэтому `in_f1 >= 1` и мутация `> 0` → `>=` не меняет ни одного условия.

При нулевой длине копирование/заполнение — семантический no-op: `copy_from_nonoverlapping`
и `write_bytes` с count=0 не читают и не пишут байты; все задействованные указатели
(`buf`, `buf + tail`, `ptr.add(len)` как one-past-end) валидны и не нулевые, так что ни
`debug_assert`, ни тесты не ловят нулевой указатель.
