# ZSTD-2.11: мутационный замер cli (`args.rs`, `main.rs`)

Задача — не «закрыть долг», а сначала **измерить** его: у cli замера не было. Здесь записано,
какой поверхностью он снят, что было до правок и что стало после, и чем именно закрыт каждый
выживший.

## Поверхность

До этой задачи cli не попадал в мутационный замер вообще, и это видно по сборке, а не по
конфигу:

| конфигурация | сборка мутанта | вердикт |
|---|---:|---|
| `--features dict_builder,fuzz_exports` | 0 с | MISSED — `src/cli/main.rs` не компилируется, `args.rs` не пересобирается |
| `+ cli`, `additional_cargo_test_args = ["--lib"]` | 1 с | MISSED — `ruzstd/tests/cli.rs` не запускается |
| `+ cli`, `-C '--test=cli'` | 1 с | тесты идут (62 интеграционных) |

Третья строка уже измеряет, но не всё: `cargo test --test=cli` не запускает 43 unit-теста самого
бинаря, из них 24 в `args.rs`. Мутант, которого эти тесты уже убивают, иначе снова попал бы в
MISSED — тот же фантом, что и с фичей, на уровень глубже. Поэтому тест-таргетов два.

Измерение ведётся вторым конфигом `.cargo/mutants-cli.toml`; `scripts/mutshard.sh` выбирает его
по пути `ruzstd/src/cli/*` и печатает поверхность первой строкой. `--config` **заменяет**
`.cargo/mutants.toml`, а не сливается с ним, так что смешать поверхности нельзя.

```
features = ["cli", "dict_builder", "zlib", "lz4", "lzma", "fuzz_exports"]
additional_cargo_test_args = ["--test=cli", "--bin=zstd"]
```

Фичи — те же, что у `scripts/metrics.sh`: без `lzma` один из 62 cli-тестов выпадает по `cfg`, а
диспетчеризация `--format=gzip/lz4/xz/lzma` в `main` не компилируется. Тест-таргеты — 62
интеграционных теста плюс 43 unit-теста бинаря (24 из них `args.rs`).

Второй конфиг, а не ещё одна фича в первом: иначе каждый из остальных 58 файлов платил бы за
сборку бинаря и cli-прогон на каждом мутанте, не получая ни одного нового вердикта.

Прогон:

```
SNAPSHOT=<commit> SHARD_PREFIX=cli- TIMEOUT=90 \
  bash scripts/mutshard.sh ruzstd/src/cli/args.rs 3
SNAPSHOT=<commit> SHARD_PREFIX=cli- TIMEOUT=90 \
  bash scripts/mutshard.sh ruzstd/src/cli/main.rs 4
```

Оракул (`build-bullseye` по пути `1.6.0`) монтирует сам `mutshard.sh`; без него девять тестов
`stream.rs` краснеют и `cargo-mutants` не тестирует ни одного мутанта.

## Замер до/после

«До» — снимок `9849696` (поверхность исправлена, новых тестов нет). «После» — снимок `2605e12`
(84 cli-теста). Обе строки сняты одной поверхностью выше.

| файл | сайтов | до: caught/missed/timeout/unviable | до score | после: caught/missed/timeout/unviable | после score |
|---|---:|---|---:|---|---:|
| `ruzstd/src/cli/args.rs` | 278 | 199 / 71 / 0 / 8 | 0.737 | 248 / 22 / 0 / 8 | 0.919 |
| `ruzstd/src/cli/main.rs` | 549 | 311 / 222 / 3 / 13 | 0.580 | 374 / 158 / 4 / 13 | 0.698 |
| **итого** | **827** | **510 / 293 / 3 / 21** | **0.632** | **622 / 180 / 4 / 21** | **0.772** |

`score = caught / (caught + missed + timeout)`; `unviable` в знаменатель не входит. Счёт — из
`mutants.out/` через `cargo run -p xtask -- mutants report`, не из stdout прогона.

Число cli-тестов: **было 62, стало 84** (+22, все — в `ruzstd/tests/cli.rs`). Unit-тесты бинаря
(43) не менялись.

Замер «после» снят на `2605e12`. Последующий коммит `5e76a3c` заменил в тесте сигнала
`libc::kill` на `kill(1)` (чтобы не вносить `unsafe`) и не меняет ни одного вердикта: точечный
прогон пяти мутантов `main.rs` в строках 939/958/1014/1024 на `5e76a3c` дал те же 3 caught и
2 missed.

## Покрытие и CRAP

Снято `scripts/metrics.sh` на тех же фичах (`cli,dict_builder,zlib,lz4,lzma,fuzz_exports`), docker.

| место | до (`9849696`) | после (`2605e12`) |
|---|---:|---:|
| `ruzstd/src/cli/args.rs`, строки | 82.6 % (1067/1292) | 93.7 % (1211/1292) |
| `ruzstd/src/cli/main.rs`, строки | 77.1 % (1439/1866) | 89.0 % (1661/1866) |
| `apply_long`, CRAP / покрытие | 987.1 / 67.2 % | 188.7 / 88.6 % |
| `main`, CRAP / покрытие | 597.8 / 63.7 % | 108.1 / 91.6 % |
| `compress`, CRAP / покрытие | 123.0 / 77.5 % | 69.5 / 95.1 % |

## Мутация → какой тест покраснел

Проверено прогоном: для каждого мутанта взят его `mutants.out/log/...` из после-замера, тест —
из `test ... FAILED` в этом логе.

| файл:строка | мутация | упавший тест |
|---|---|---|
| `ruzstd/src/cli/args.rs:340:5` | replace apply_environment_level with () | `the_clevel_environment_is_read_like_the_reference` |
| `ruzstd/src/cli/args.rs:1179:19` | replace match guard options.gzip_name with true in apply_long | `the_gzip_name_selects_the_member_and_its_own_keys` |
| `ruzstd/src/cli/args.rs:1376:17` | delete match arm "zstd" in apply_long | `duplicate_refusals_are_recorded_once_and_notes_need_verbose` |
| `ruzstd/src/cli/args.rs:1433:44` | replace == with != in apply_long | `training_reports_the_size_cap_and_the_trainer_at_the_right_levels` |
| `ruzstd/src/cli/args.rs:1819:18` | replace > with == in read_size | `parser_suffix_boundaries_are_exact` |
| `ruzstd/src/cli/args.rs:893:9` | delete match arm "unzstd" in apply_name_presets | `every_name_preset_selects_its_own_meaning` |
| `ruzstd/src/cli/args.rs:909:9` | delete match arm "zstdcat" \| "zcat" \| "gzcat" in apply_name_presets | `every_name_preset_selects_its_own_meaning` |
| `ruzstd/src/cli/args.rs:1652:24` | replace > with == in note | `duplicate_refusals_are_recorded_once_and_notes_need_verbose` |
| `ruzstd/src/cli/args.rs:1660:5` | replace check_cover_parameters -> Result<(), ()> with Ok(()) | `training_reports_the_size_cap_and_the_trainer_at_the_right_levels` |
| `ruzstd/src/cli/args.rs:1557:20` | replace match guard options.gzip_name with true in apply_short | `the_gzip_name_selects_the_member_and_its_own_keys` |
| `ruzstd/src/cli/main.rs:125:9` | delete match arm Mode::FullHelp in main | `help_and_version_are_outputs_not_failures` |
| `ruzstd/src/cli/main.rs:129:9` | delete match arm Mode::Version in main | `help_and_version_are_outputs_not_failures` |
| `ruzstd/src/cli/main.rs:151:31` | replace && with || in main | `removing_a_source_is_cancelled_by_stdout_with_a_note_at_level_three` |
| `ruzstd/src/cli/main.rs:151:58` | replace >= with < in main | `removing_a_source_is_cancelled_by_stdout_with_a_note_at_level_three` |
| `ruzstd/src/cli/main.rs:214:24` | replace == with != in main | `accepted_no_effect_keys_are_noted_and_refused_keys_are_not` |
| `ruzstd/src/cli/main.rs:330:64` | replace > with == in main | `multiple_inputs_have_their_own_warnings_and_totals` |
| `ruzstd/src/cli/main.rs:481:32` | replace += with -= in main | `multiple_inputs_have_their_own_warnings_and_totals` |
| `ruzstd/src/cli/main.rs:1709:14` | replace < with == in train | `training_reports_the_size_cap_and_the_trainer_at_the_right_levels` |
| `ruzstd/src/cli/main.rs:1709:46` | replace * with + in train | `training_reports_the_size_cap_and_the_trainer_at_the_right_levels` |
| `ruzstd/src/cli/main.rs:1735:14` | replace >= with < in train | `training_reports_the_size_cap_and_the_trainer_at_the_right_levels` |
| `ruzstd/src/cli/main.rs:1808:18` | replace >= with < in load_dictionary | `short_and_unformatted_dictionaries_are_raw_content` |
| `ruzstd/src/cli/main.rs:3046:32` | replace || with && in frame_head | `multiple_inputs_have_their_own_warnings_and_totals` |
| `ruzstd/src/cli/main.rs:3060:51` | replace && with || in is_zstd_magic | `near_miss_magics_are_unsupported_and_a_skippable_tail_is_stepped_over` |
| `ruzstd/src/cli/main.rs:3135:40` | replace == with != in mirrored_dir | `the_output_directory_flags_place_the_frames` |

## Остаток после замера

### `args.rs`: 71 → 22

Из 22 выживших восемь `unviable` (мутация не собралась). Остальные — три класса.

**Эквивалентные на этой поверхности.** Пять удалений `#[cfg(not(feature = ...))]`-веток
(`--format=gzip/lz4/xz/lzma`): на поверхности со всеми кодеками они не компилируются, и удаление
ничего не меняет; чтобы они стали наблюдаемы, нужен прогон без соответствующей фичи. Туда же
`Level::Fast`/`Numeric` с одним и тем же `number()` (три мутанта `<` в `apply_environment_level`),
`*`→`/` в `read_int_from_char` (знак всегда ±1), `&&`→`||` в разборе `ZSTD_CLEVEL` (обе ветки дают
`None` для невалидного входа) и `worker_count`→1 (меняет скорость, не кадр).

**Граница, которую текущие тесты не пересекают.** `ZstdParameters::window_log`→`None`
(взаимодействие `--adapt` и `--zstd=wlog=`), `110 * 1024`→`+` (порог теста `>256` ниже 1134),
`-22 --ultra` (`>`→`>=` в `resolve`), точные границы `read_u32_from_char`/`read_size`/
`read_zstd_value` (`u32::MAX >> shift`, суффикс `K`, переполнение после умножения). Мутант
`>`→`>=` в клампе `--fast` эквивалентен: на самой границе значение уже равно пределу.

**Реальные пробелы для следующего прохода** — перечислены выше поимённо; каждый требует одного
узкого теста на конкретное число.

### `main.rs`: 222 → 158

Крупнейшие остатки: `compress` 23, `train` 14, `print_compress_progress` 13, `main` 9,
`same_file` 6, `stat_name`/`stat_mode`/`OutputFile`/`dup_fd` 5+4+3+4, `PinnedDir::holds`/`pin` 4+2,
`int_handler` 4, `collect_files` 4.

- **Гонки и сигналы.** `PinnedDir`, `add_artefact`/`clear_artefact`, `int_handler` — ветки,
  которые проверяют `parent-race.sh` и `sigint-parent-race.sh` через `LD_PRELOAD`. Базовый путь
  артефакта закрыт `an_interrupt_removes_the_created_output_and_exits_two`; ветку `dir < 0`
  он не покрывает (обычный `-o` идёт через дескриптор), а остальные требуют подмены
  родительского каталога и в `--test=cli` не воспроизводимы без interposer'а.
- **Метаданные и дескрипторы.** `stat_name`, `stat_mode`, `take_mode_on`, `take_time_in`,
  `dup_fd`, `SourceFile::metadata` — границы для устройств, FIFO, прав и неудачных `fstat`;
  обычный файл покрыт, крайние ветки — нет.
- **Прогресс.** Одиночный индикатор покрыт
  `progress_is_printed_only_when_asked_for_or_on_a_console`; префикс `Compress: i/N`, обрезка
  имени длиннее 18 символов, `verbose`-форма и декомпрессионный индикатор — нет (13 мутантов).
- **`compress`.** Остались отображение уровня gzip (`negative < 0` в `2055` не различается на
  уровнях, которые пишут те же байты), части `--patch-from`/окна и ветки side-format.
- **`train`.** Арифметика бюджета, точное равенство `dictionary.len() == max_dict_size` и
  ошибки записи; предупреждения и имена тренеров закрыты.
- **`main`.** Остались `display_level >= 1` в отказе bench (`273`), повторная печать
  `options.verbatim` (её первая копия уже напечатана выше, поэтому `203` эквивалентен),
  `--exclude-compressed` в режиме распаковки (`322`) и несколько границ `quiet < 2`.

Таймауты (3 до, 4 после) — мутанты, не уложившиеся в 90 с; они не считаются ни пойманными, ни
выжившими и в score не входят.

## Ворота

| ворота | результат |
|---|---|
| `sh scripts/tests.sh` | **792 passed, 0 failed** (было 770; +22 cli-теста), 12 сравнений с эталоном, 0 пропущено |
| corpus parity | **90/90** byte-identical |
| dict parity | **18/18** byte-identical (levels 1, 3, 19, обе формы словаря) |
| cli-parity | **53/55**; обе неудачи (`compression/adapt.sh`, `determinism/multithread.sh`) воспроизведены на бинаре из `b945d6a`, то есть этой задачей не внесены. `adapt.sh` документирован в `docs/cli-parity.md`; `multithread.sh` — расхождение хешей MT-раскладки, существовавшее до правок |
| `cargo clippy` | 0 предупреждений (ruzstd со всеми фичами и весь workspace, `-D warnings`) |
| `cargo fmt --all -- --check` | ok |
| `no_std` | `cargo check -p ruzstd --no-default-features` — ok |
| `unsafe` | нового `unsafe` нет ни в production, ни в тестах: тест сигнала использует `kill(1)`, а не `libc::kill`; production-код этой задачей не менялся |

Повторная проверка cli-parity на baseline: `b945d6a` даёт те же 53/55 и те же два failing-скрипта;
текущий HEAD — 53/55. Разница только в тестах, production-код не менялся.


## Остаток после задачи 2.11 (снимок `07dee9c`)

Поверхность та же: `.cargo/mutants-cli.toml`, `args.rs` — 3 шарда, `main.rs` — 4 шарда,
`SHARD_PREFIX=cli-`, потолок мутанта 300 с. Счёт — `xtask mutants report` по `mutants.out/`.

| файл | до: caught/missed/timeout/unviable | до score | после: caught/missed/timeout/unviable | после score |
|---|---:|---:|---:|---:|
| `ruzstd/src/cli/args.rs` | 248 / 22 / 0 / 8 | 0.919 | 260 / 9 / 1 / 9 | 0.963 |
| `ruzstd/src/cli/main.rs` | 374 / 158 / 4 / 13 | 0.698 | 509 / 35 / 4 / 13 | 0.929 |
| **итого** | **622 / 180 / 4 / 21** | **0.772** | **769 / 44 / 5 / 22** | **0.940** |

Сайтов стало 840 (279 + 561) вместо 827: `main.rs` получил 12 мест в вынесенных чистых
функциях, `args.rs` — одно место в тестовом модуле. Из 180 выживших до правок осталось 44
(минус 136); из них 37 — эквивалентные/недостижимые/не воспроизводимые без interposer'а и
7 — настоящий остаток тестов.

### До/после по группам

| группа | до | после | что осталось |
|---|---:|---:|---|
| гонки и сигналы (`PinnedDir`, `int_handler`, `add_artefact`, `open_source`-identity, `create_output`-guard) | ~25 | 9 | 5 недостижимых на этой поверхности (`int_handler` `dir<0`: дескриптор всегда ≥3; `unwrap_or(-1)` не берётся; статик `ARTEFACT_DIR` перезаписывается до установки обработчика), 3 требуют interposer'а (`create_output` guards, `open_source` source-swap), 1 эквивалентный (`O_PATH_DIRECTORY` `\|`→`^`: биты не пересекаются) |
| метаданные и дескрипторы (`stat_name`, `stat_mode`, `take_mode_on`, `take_time_in`, `dup_fd`, `SourceFile`, `OutputFile`) | ~20 | 15 | 2 `SourceFile::metadata` (`fd==0` невозможен: Rust std держит fd 0..2), 1 `take_mode_on` (`fd<=0`), 4 `stat_mode` (байты выше 16 бит маскируются), 2 `dup_fd` (`copy==0` недостижим), 5 `stat_name` (ветки `stat`/`fstatat`/`__fxstatat` не активны на glibc 2.31 контейнера — активная `__xstat` убита unit-тестом), 1 настоящий (`OutputFile::write` `&&`→`\|\|`: частичная запись с `ferror`) |
| прогресс (`clear_progress_line`, `print_compress_progress`, `print_decompress_progress`, `report_decompressed`, `report`) | 13 | 0 | — |
| `compress` / параметры / `--patch-from` | ~40 | 1 | 1 эквивалентный: `<`→`<=` уровня gzip при уже отклонённом нуле |
| `train` | ~20 | 1 | 1 эквивалентный: `>`→`>=` при обрезке словаря ровно до `max_dict_size` |
| `main` / сводка / прочее | ~15 | 9 | 1 эквивалентный `options.verbatim` (стр. 203, записан в `docs/mutation-equivalents.md`), 2 эквивалентных `decompress_inner` (`skips` не читается; `frames>0` на первой итерации всегда `Frame`), 1 `mirrored_dir` guard (меняет только `root/` на `root/.`), 2 `same_file` match-arm (нужен алиас с `..`, текущий тест берёт `./`), 3 `report_multiple` `verbose` (в тесте суммарный вывод меньше 1 KiB, поэтому scaled и raw совпадают) |
| `args.rs` (числовые границы, CFG-ветки, поля) | 22 | 9 | все 9 эквивалентные: 4 cfg(not)-ветки, `worker_count` (только время), `Fast`/`Numeric` при нуле и на границе клампа, `*`→`/` у знака ±1, `&&`→`\|\|` в разборе `ZSTD_CLEVEL` |
| **итого** | **180** | **44** | **37 эквивалентных/недостижимых/race-only + 7 настоящих пробелов** |

Недостижимые и race-only не считаются тестовым долгом: их причины перечислены выше, а
эквивалентные — в `docs/mutation-equivalents.md`. Таймауты: `main.rs` — те же 4 (мутанты
`Read`-обёрток и `main:261`, читающие бесконечно); `args.rs` — 1 (`at += 1` → `-=` в
`read_u32_from_char`, под 300 с уходит в underflow/panic в тестах). В score они входят в
знаменатель, как и раньше.

### Тесты и ворота после правок

Добавлено 16 cli-тестов (84 → 100) и 22 unit-теста бинаря (43 → 65). Каждый новый тест
проверен точечной мутацией: 41 мутант применён к дереву, соответствующий тест упал, дерево
восстановлено.

| ворота | результат |
|---|---|
| `sh scripts/tests.sh` | **862 passed, 0 failed** (13 сравнений с эталоном, 10 single + 3 mt; в снимке задачи было 792, на HEAD перед этой задачей — 824, +38 тестов этой задачи) |
| corpus parity | **90/90** byte-identical |
| dict parity | **18/18** byte-identical (levels 1, 3, 19, обе формы) |
| cli-parity | **53/55**; `compression/adapt.sh` и `determinism/multithread.sh` — оба известные и воспроизведённые до правок |
| `cargo clippy --workspace --features cli,dict_builder,zlib,lz4,lzma,fuzz_exports -- -D warnings` | 0 предупреждений |
| `cargo fmt --all -- --check` | ok |
| `cargo check -p ruzstd --no-default-features` | ok |
| `unsafe` | не добавлен: вынесенные функции безопасны; тест сигнала использует `kill(1)` |
