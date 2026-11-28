# Mutation baseline

Замер `mutator` (unclebob, `~/DevOps/3part/mutator`, запуск `./mutator`) по `ruzstd/src`.
Числа ниже сняты из `.metrics/mutate/**/*.edn` скриптом, а не прочитаны глазами.

## Как запускалось

Репозиторий разложен на три независимые копии (`proj-g1..g3`, `tar` без `target/` и `.git/`),
у каждой свой `CARGO_HOME` и `CARGO_TARGET_DIR`, `--max-workers 3`, `--mutate-all`,
`--use-existing-coverage` с lcov того же коммита. Логи — по файлу на прогон
(`~/.hermes/cache/scratch/cov/g{1,2,3}.log`), но итог считается из EDN: stdout прогона
буферизуется и до конца остаётся пустым, так что лог как источник чисел не годится.

Счёт по формам (`:killed :survived :uncovered :sites`):
`score = killed/(killed+survived)`, `полнота = (killed+survived)/sites`.

Группы: `g1` — ringbuffer, dictionary, match_generator, compressed, block_header, decode_buffer,
literals_section_decoder, huff0/mod; `g2` — block_decoder, decode_buffer, frame, frame_decoder,
scratch; `g3` — literals_section, sequence_section, sequence_execution,
sequence_section_decoder, huff0_decoder, fse, streaming_decoder.

## Итог по файлам

| файл | убито | выжило | UNCOVERED | сайтов | score | полнота |
|---|---:|---:|---:|---:|---:|---:|
| `decoding/dictionary.rs` | 3 | 44 | 0 | 47 | 0.064 | 1.000 |
| `decoding/sequence_section_decoder.rs` | 65 | 23 | 0 | 88 | 0.739 | 1.000 |
| `fse/mod.rs` | 13 | 17 | 0 | 30 | 0.433 | 1.000 |
| `decoding/frame_decoder.rs` | 25 | 16 | 1 | 42 | 0.610 | 0.976 |
| `huff0/huff0_decoder.rs` | 90 | 14 | 0 | 104 | 0.865 | 1.000 |
| `decoding/block_decoder.rs` | 18 | 12 | 1 | 31 | 0.600 | 0.968 |
| `decoding/decode_buffer.rs` | 28 | 11 | 2 | 41 | 0.718 | 0.951 |
| `decoding/literals_section_decoder.rs` | 35 | 7 | 1 | 43 | 0.833 | 0.977 |
| `decoding/sequence_execution.rs` | 41 | 6 | 0 | 47 | 0.872 | 1.000 |
| `decoding/frame.rs` | 46 | 4 | 0 | 50 | 0.920 | 1.000 |
| `blocks/literals_section.rs` | 38 | 4 | 0 | 42 | 0.905 | 1.000 |
| `blocks/sequence_section.rs` | 28 | 4 | 0 | 32 | 0.875 | 1.000 |
| `decoding/streaming_decoder.rs` | 8 | 1 | 0 | 9 | 0.889 | 1.000 |
| `decoding/scratch.rs` | 2 | 0 | 0 | 2 | 1.000 | 1.000 |
| **итого** | **440** | **163** | **5** | **608** | **0.730** | **0.992** |

Полнота 0.992: пять сайтов не исполняются ни одним тестом, и они видны в `UNCOVERED` — это
честная дыра покрытия, а не выжившая мутация.

## literals_section.rs (детально)

Мутантов: 41 (строки 58–230). Убито 37, выжило 4.

| место | мутация | вердикт | что с этим сделано |
|---|---|---|---|
| :58 | `regenerated_size: 0` → `1` в `new()` | выжил | убит: тест читает начальное состояние раздела |
| :72 | `0 \| 2 =>` → `1 \| 2 =>` | выжил | убит: добавлен размерный формат 2 |
| :75 | `Ok(1)` → ветка raw | выжил | покрыт тем же тестом |
| :165 | `1..=3 =>` → `0..=3` | выжил | **эквивалентный**: ветка `0 =>` стоит в `match` раньше, шаблон недостижим |

## sequence_section.rs (детально)

Мутантов: 34. Убито 30, выжило 4.

| место | мутация | вердикт | что с этим сделано |
|---|---|---|---|
| :110 | `num_sequences: 0` → `1` в `new()` | выжил | убит: тест читает начальное состояние заголовка |
| :120 | `need_at_least: 1` в отказе для пустого источника | выжил | убит: добавлен случай пустого источника с точным текстом |
| :121 | `got: 0` в том же отказе | выжил | убит тем же случаем |
| :130 | `1..=127 =>` → `0..=127` | выжил | **эквивалентный**: ветка `0 =>` стоит раньше |

## Выжившие — три разных класса, а не один долг

**1. Мутации внутри тестового кода.** `mutator` мутирует и `#[test]`-функции, и их фикстуры;
такой мутант не может быть убит по построению, и в знаменателе score он завышает долг.
Сюда относятся 17 выживших в `fse/mod.rs` (`round_trip`, `roundtrip`, `tables_equal`) и 3 в
`sequence_section_decoder` (`test_ll_default`).

Отдельный случай — `dictionary.rs::truncated_dictionary`, 35 выживших. Это не мутационный шум:
тест вызывал `decode_dict` и ВЫБРАСЫВАЛ результат (`let _ = ...`), то есть не мог упасть
никогда. Исправлено: теперь он утверждает четыре разных исхода — меньше восьми байт
(`NotEnoughBytes`), чужая магия (`BadMagicNum`), одиннадцать из двенадцати байт истории
(`NotEnoughBytes`), полный словарь с `id = 0x47232101`, `offset_hist = [3, 10, 0x00ABCDEF]` и
содержимым ровно после истории.

**2. Эквивалентные мутанты.** Операторный набор механически двигает границы и меняет значения,
не зная ни порядка ветвей `match`, ни времени жизни полей. Проверенные примеры:

- `blocks/literals_section.rs` `1..=3` → `0..=3` и `blocks/sequence_section.rs` `1..=127` →
  `0..=127`: ветка `0 =>` стоит раньше, расширенный шаблон недостижим;
- `block_decoder.rs::reset_buffer` — обнуляет три байта, которые следующий `read_exact`
  перезаписывает целиком;
- `block_decoder.rs` RLE `content_size = 1` → `0`: RLE-ветка читает ровно один байт явно, поле
  на этом пути не читается вовсе;
- `dictionary.rs` `id: 0` в свежей структуре → `1`: идентификатор присваивается до первого
  чтения, а слишком короткий вход возвращает ошибку раньше;
- `sequence_section_decoder` `update_state_triple::<true>` → `<false>`: выбор проверенного или
  непроверенного refill'а, результат одинаков.

**3. Настоящие пробелы** — то, что предстоит закрыть:

| место | выживших | чего не хватает |
|---|---:|---|
| `sequence_section_decoder::decode_sequences_without_rle` | 13 | ни один тест не заходит в развёрнутый путь: нужны > 4 последовательностей И > 32 байт в потоке; границы `seq_idx < n - UNROLL`, `byte_idx() > 32` и `&&` между ними |
| `huff0_decoder::read_weights`, `build_table_from_weights` | 10 | ветви разбора весов, которых не даёт ни один вход в таблице |
| `literals_section_decoder::decompress_literals` | 7 | ветви по числу потоков и типу секции |
| `sequence_execution::execute_sequences`, `do_offset_history` | 6 | повторные смещения и история из словаря |
| `decode_buffer::repeat_from_dict` | 4 | копирование из словаря при декодировании |
| `frame_decoder::decode_blocks/decode_from_to/decode_all*` | 13 | границы стратегий `UptoBlocks`/`UptoBytes` и поведение на `last_block` |
| `blocks/*::parse_from_header` | 6 | редкие размерные формы (частично уже закрыто `5072c09`) |

## Ограничения замера

- Прогон снят на копиях дерева до коммитов `5072c09`, `b1edc27`, `112d0ba`, `745be36`. Часть
  выживших в `literals_section`, `sequence_section`, `dictionary` и `frame_decoder` уже убита
  этими коммитами; таблица выше — состояние ДО правок, повторный замер нужен отдельным шагом.
- `--max-workers 3` и общий `CARGO_HOME` внутри группы: числа сравнимы внутри группы, но не
  между прогонами при разной загрузке машины.
- lcov брался с того же коммита, что и копия дерева; иначе `UNCOVERED` был бы ложным.
- Откат мутаций проверялся сравнением с сохранённым текстом файла, а не `git diff`: один
  скрипт отката обнулил файл (`open(w)` вычисляется раньше `read()`), файл восстановлен из git.
