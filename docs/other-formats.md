# Форматы эталона, которых у нас нет: xz, lzma, lz4

## Откуда эталон их берёт

Ни одного из этих кодеков в исходниках zstd нет. `programs/Makefile` проверяет
наличие библиотеки пробной компиляцией и включает макрос:

| формат | макрос | библиотека | функция-обёртка |
|---|---|---|---|
| `.gz` | `ZSTD_GZCOMPRESS` | системная zlib (`-lz`) | `FIO_compressGzFrame` |
| `.xz` | `ZSTD_LZMACOMPRESS` | системная liblzma (`-llzma`) | `lzma_easy_encoder(…, LZMA_CHECK_CRC64)` |
| `.lzma` | `ZSTD_LZMACOMPRESS` | системная liblzma | `lzma_alone_encoder` |
| `.lz4` | `ZSTD_LZ4COMPRESS` | системная liblz4 (`-llz4`) | `LZ4F_*` из `lz4frame.h` |

Типы закреплены перечислением `programs/fileio_types.h:31`. Есть цель `zstd-noxz`,
вычищающая xz/lzma.

Параметры lz4-кадра (`programs/fileio.c:1755-1783`): `blockSizeID = LZ4F_max64KB`,
`blockMode = LZ4F_blockLinked`, `autoFlush = 0`, `contentChecksumFlag` из `--check`
(**по умолчанию включён**), `contentSize` из размера файла.

## Сборка эталона с lz4 без root

Заголовки и `liblz4.so` берутся распаковкой `.deb` в префикс, `make` находит их
через `CPATH`/`LIBRARY_PATH` — системные пакеты не трогаются:

```
apt-get download liblz4-dev libxxhash-dev            # без установки
D=~/.cache/rrl-zstd-ref/deps
dpkg -x liblz4-dev_*.deb $D && dpkg -x libxxhash-dev_*.deb $D   # накатывает usr/…
mkdir -p $D/lib && cp $D/usr/lib/x86_64-linux-gnu/liblz4.so.1.10.0 $D/lib/
ln -sf liblz4.so.1.10.0 $D/lib/liblz4.so
cd ~/.cache/rrl-zstd-ref/1.6.0 && make -C programs clean
CPATH=$D/usr/include LIBRARY_PATH=$D/lib make -C programs zstd -j8
```

`CPPFLAGS=`/`LDFLAGS=` в командной строке подставлять нельзя: они перекрывают
`CPPFLAGS += $(ZLIBCPP) $(LZMACPP) $(LZ4CPP)` в Makefile, и все макросы исчезают —
`--help` печатает один `--format=zstd` вместо пяти.

Статический `liblz4.a` не годится: он собран с зависимостью от `XXH32`, а
`-lxxhash` Makefile не добавляет. Берётся `liblz4.so.1` из runtime-пакета.

Проверка: `--help` печатает пять строк `--format=`, `ldd` показывает
`liblz4.so.1`, а zstd/gzip/xz/lzma-выходы побайтно равны сборке без lz4 (16 из 16
на 64 КиБ текста и 20 КиБ шума, уровни 1 и 9).

## С чем сверять xz/lzma

Эталон делегирует liblzma, поэтому `zstd --format=xz -L` обязан совпадать с `xz -L`,
но только однопоточным: `xz -6` по умолчанию пишет 12-байтовый заголовок блока,
`xz -6 -T1` — 4-байтовый.

```
xz   L1/L3/L6/L9  побайтно равно xz -T1   16844 / 16524 / 15684 / 15684
lzma L1/L3/L6/L9  побайтно равно xz --format=lzma  16799 / 16477 / 15640 / 15640
```

## Крейты экосистемы

| крейт | что это | паритет |
|---|---|---|
| `liblzma` 0.4.9 | биндинги к liblzma | по построению, та же C-библиотека |
| `xz2` 0.1.7 | биндинги, заброшен | то же |
| `lz4` 1.28.1 | биндинги к liblz4 | по построению |
| `lzma-rs` 0.3.0 | чистый Rust, LZMA/LZMA2/XZ | **нет** |
| `lz4_flex` 0.11.7 | чистый Rust, блоки LZ4 + кадры | **нет** |

### lzma-rs 0.3.0: 0 из 6

`lzma_compress` вызывает `encode::dumbencoder::Encoder`, XZ-путь пишет
`CheckMethod::None` вместо CRC64. Поток валиден, но матчей не ищет.

| вход | формат | lzma-rs | эталон |
|---|---|---|---|
| 4 КБ текст | xz | 4148 | 1304 |
| 4 КБ текст | lzma | 2448 | 1259 |
| 64 КБ текст | xz | 65588 | 16524 |
| 64 КБ текст | lzma | 36477 | 16477 |
| 20 КБ шум | xz | 20052 | 20060 |
| 20 КБ шум | lzma | 20288 | 20316 |

### lz4_flex 0.11.7: контейнер совпадает, компрессор — нет

На несжимаемом входе совпадает побайтно (3 из 3): контейнер кадра, stored-блоки,
content size — всё точно. Различие начинается там, где блок действительно сжимается.

| вход | L1 | L6 | L9 |
|---|---|---|---|
| 4 КБ текст | +25 Б | +167 Б | +167 Б |
| 64 КБ текст | +50 Б | +5244 Б | +5280 Б |
| 20 КБ шум | 0 Б (совпало) | 0 Б (совпало) | 0 Б (совпало) |

Причины, по которым паритета не будет:

1. **Нет high-compression вообще.** У `lz4_flex::frame::FrameEncoder` нет параметра
   уровня: размер выхода одинаков для L1 и L12 (26481 Б на 64 КиБ). `-#` в CLI
   эталона управляет `prefs.compressionLevel`, то есть LZ4HC.
2. **Fast-путь отличается.** Даже L1 расходится: разбор матчей не тот, что в
   liblz4 (1819 против 1794 на 4 КБ).
3. **Заголовок по умолчанию другой.** FLG `0x48` (только content size) против
   `0x4c` у эталона (content size + content checksum): `--check` у zstd включён.
   `content_checksum = true` в `FrameInfo` это лечит, но блоки всё равно расходятся.

Выход `lz4_flex` при этом декодируется liblz4 верно (round-trip совпадает), то есть
формат корректен — не совпадает *выбор матчей*.

## Вывод

`xz`, `lzma`, `lz4` паритетны только линковкой соответствующей C-библиотеки.
Чистый Rust сегодня не даёт ни одного из трёх, а порт LZMA2 (range coder, LZMA2,
optimal parser `bt4`) по объёму заметно больше deflate.

Отказ CLI в `--format=xz|lzma` остаётся верным по решению, но формулировка «gz, xz и
lzma — другие кодеки» неточна для lz4: эталон его умеет, когда собран с liblz4.
