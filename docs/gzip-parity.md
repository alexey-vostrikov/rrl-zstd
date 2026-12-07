# gzip parity: `--format=gzip` against zlib 1.3.1

## What the reference actually does

`--format=gzip` does not use zstd's coder. `programs/fileio.c` has its own frame writer,
`FIO_compressGzFrame`, and it links the **system zlib**:

```c
deflateInit2(&strm, compressionLevel, Z_DEFLATED,
             15 /* maxWindowLogSize */ + 16 /* gzip only */,
             8, Z_DEFAULT_STRATEGY);
```

then feeds 128 KiB chunks with `Z_NO_FLUSH` and finishes with `Z_FINISH`. `programs/Makefile`
enables that path through `HAVE_ZLIB` (`-DZSTD_GZCOMPRESS`, `ZLIBLD = -lz`).

So the target is not "a deflate stream", it is **that zlib's stream**. Anything that compresses
better, or the same size by different decisions, is a different file and a failed comparison.
Measured on the host: `/usr/lib/x86_64-linux-gnu/libz.so.1.3.1` and `programs/zstd --format=gzip`
agree byte for byte at levels 1, 3, 6 and 9 (32 259 / 29 971 / 24 990 / 23 367 bytes on the
300 000-byte fixture), so the target is stable across the 1.2.11 → 1.3.1 line and pinning 1.3.1 is
not arbitrary.

`flate2` with `zlib-rs` is not a substitute: on the same input it produces 23 384 bytes and writes
`ff` as the OS byte instead of `03`, i.e. its *decisions* differ, not just its container.

## What is ported

`ruzstd/src/encoding/deflate/` is a transcription of zlib 1.3.1's `deflate.c` and `trees.c`, and
`ruzstd/src/encoding/gzip.rs` is the container around it. Behind the `zlib` feature, off by default.

| reference | here |
| --- | --- |
| `configuration_table`, `deflate_fast`, `deflate_slow` | same 10 rows, same two loops |
| `longest_match`, `insert_string`, `fill_window`, `slide_hash`, `read_buf` | same, with the whole input as the source |
| `build_tree`, `pqdownheap`, `gen_bitlen`, `gen_codes` | same, ties broken by `depth` |
| `scan_tree`, `send_tree`, `build_bl_tree`, `send_all_trees`, `compress_block` | same |
| `_tr_flush_block` (stored / static / dynamic choice), `_tr_tally` | same, including `+ 3 + 7` rounding |
| `trees.h` tables (`static_ltree`, `_dist_code`, `_length_code`, …) | generated from `trees.h`, not retyped |
| gzip header, CRC32, trailer | `gzip::{header, crc32, trailer, wrap}` |

The tables are extracted by a script into `deflate/tables.rs`; zlib ships them pre-generated
(`GEN_TREES_H` output of `tr_static_init`), so copying is the same as recomputing them without a
startup pass that could drift.

Level 0 is zlib's `deflate_stored`, a verbatim copy with block framing. It is **refused by name**
rather than approximated; the CLI clamps at the top like the reference (anything above 9 becomes 9)
and refuses below 1, which the reference would feed to `deflateInit2` and get `Z_STREAM_ERROR`.

## Verification

Two independent checks, both comparing whole gzip members with `cmp`:

```
scripts/gzip-parity.sh -z <our zstd> -r <reference sources>   ->  gzip parity: 40 of 40 identical
```

The script builds its own corpus (the reference's C sources, 32 KiB, 32 KiB + 1, 96 KiB, zeros,
deterministic noise, empty, one byte) and compares at levels 1, 3, 5, 9 and 19 — the last one pins
the clamp to 9.

A wider matrix was run by hand while the port was being written: 12 inputs × levels 1–9 = **108 of
108 identical**, the inputs including a 3 MB text built from `lib/` and `programs/`, `libz.so.1.3.1`
itself, a repeated 8-byte block, and the empty input. The library-level comparison used
`zlib.compressobj` with `wbits=31`, chunked at 128 KiB, which is `FIO_compressGzFrame`'s loop.

`ruzstd/tests/gzip_zlib.rs` pins the cases that broke: a 16 KiB text at levels 1/6/9, 96 KiB (one
window slide), 24 KiB of noise (stored blocks), the empty input (a 20-byte member) and the
header/trailer fields.

## How the divergences were found

A byte difference of one in a 30 KB frame says nothing about where it came from. Both sides were
instrumented instead, and the intermediates compared:

* the token stream — zlib's `_tr_tally_lit`/`_tr_tally_dist` macros and our `tally` print
  `dist len` per symbol; comparing those proved the LZ77 loop was already exact when the *frames*
  still differed, which moved the search into the tree code;
* the tree summary — a checksum over `dyn_ltree[i].Len` and `dyn_dtree[i].Len` plus `opt_len`,
  `static_len` and the bit-length tree's own lengths. Matching `opt`/`stat` with differing output
  narrowed one case to the code *emission* rather than the code *lengths*.

Four rules came out of that, each worth keeping:

1. **`scan_tree` writes a `0xffff` guard** one past the last code, and `send_tree` depends on it:
   without the guard a trailing run of zero lengths compares equal to itself and is swallowed, so
   the header comes out short. This was the entire 1-byte difference at level 4.
2. **`deflate_slow` flushes before it advances.** `FLUSH_BLOCK_ONLY` closes the block at
   `strstart`; advancing first moved every stored block of an incompressible input by one byte.
3. **`d_code` needs the second half of `_dist_code`** — `dist < 256 ? t[dist] : t[256 + (dist >> 7)]`
   — not just the table's first half. Getting this wrong gave wrong distance-code lengths at level 4
   while the token stream was identical.
4. **`opt_len` and `static_len` are `ulg`.** The "force two codes" path subtracts from zero on an
   empty block, so the arithmetic has to wrap exactly as C does. Compressing nothing is a legal
   20-byte member; panicking on it was ours alone.

## Reading

`--format=gzip -d` and `-t` now work: `ruzstd/src/decoding/inflate/` is a port of zlib's `inflate.c`
and `inftrees.c`, and the container parse (`HEAD`..`HCRC`, then the trailer) follows `inflate`'s
gzip path - `inflateInit2(15 + 16)`, which is what `FIO_decompressGzFrame` calls.

Two things decide how faithful this is, and neither is the decode loop:

* **the Huffman tables.** `inftrees.c` builds a root table plus sub-tables and marks unused entries
  invalid; that is where a wrong bit pattern becomes `invalid literal/length code` instead of a
  wrong byte. Building the tables some other way (canonical codes plus a search) decodes the same
  valid streams and reports different errors. The port keeps the structure, the `ENOUGH_LENS` /
  `ENOUGH_DISTS` budgets and the reversal trick that walks the canonical codes backwards.
* **the incomplete-code rule.** `inftrees.c` refuses an incomplete set "unless it is a single
  one-bit code", but `fixedtables()` builds the fixed distance code - 30 five-bit codes in 32 slots -
  and *ignores* the refusal. Both behaviours are reproduced separately, because collapsing them
  would either reject every fixed block or accept dynamic blocks the reference rejects.

Not ported, and why: the resumable states (`Z_BLOCK`, `Z_TREES`, dictionary resumption), because the
input here is a slice; `inflate_fast`'s 32-bit path, because it changes speed and not results; and
the zlib wrapper with Adler-32, because the reference only asks for gzip.

Members are decoded one after another, so `cat a.gz b.gz` decodes to both payloads, which is what
the reference does with a concatenation. Every rejection zlib makes is an error here with the same
message text: trailer CRC (`incorrect data check`), ISIZE (`incorrect length check`), a match
reaching before the output (`invalid distance too far back`), an over-subscribed code, a repeat with
nothing to repeat, and a truncated member.

Checked by `scripts/gzip-parity.sh`, which now reports two numbers: the 40 encoder cases against
`programs/zstd --format=gzip`, and 40 of 40 decode cases - our decoder returning the input from the
reference's member and from our own, plus `-t` on both. `tests/gzip_decoder.rs` adds the zlib-written
fixtures (`level1/6/9`, `noise`, `slide`, `empty`), flate2's `good-file.gz` and `multi-member.gz`,
round trips at all nine levels over three corpus shapes, and the corruption cases.

## Not done
* The `gzip` symlink mode (`tests/cli-tests/compression/gzip-compat.sh`): it requires `--fast`,
  `--best`, `-n`/`--no-name` and, in the default case, the original file name embedded in the
  header (`FNAME`). Our `--format=gzip` writes no `FNAME`, which is what the reference's
  `--format=gzip` also does — the 48/48 comparison against `programs/zstd --format=gzip` could not
  have matched otherwise.
* `--format=xz` and `--format=lzma`: refused by value name as **unimplemented** - this crate has no
  LZMA2 codec, so it is not a feature that could be switched on. The message says so and points at
  the `xz` program; a typo gets "unknown value" instead, which is a different thing. The `lzma`
  feature is declared and cannot be built (`compile_error!` in `src/encoding/lzma.rs`), so the same
  refusal also arrives at build time instead of only when the flag is used.
