# Legacy frame fixtures (v0.1 – v0.8)

These are the real frames from the reference source, not hand-written bytes. They live in
`tests/legacy.c` of zstd 1.6.0 as `FRAME_V01` … `FRAME_V08`, and every one of them decodes to the
same text `BLOCK`. The comment there says each frame is the `BLOCK` text compressed with default
settings by the last release able to produce that format version.

Regenerate all fixtures from the reference source with one command:

```sh
sh scripts/legacy-fixtures.sh
# or, with another reference tree:
RRL_ZSTD_SRC=/path/to/zstd-1.6.0 sh scripts/legacy-fixtures.sh
```

The script decodes the C string literals with python3 (`\xNN` and the other C escapes), concatenates
the adjacent literals, and writes `frame_v01.zst` … `frame_v08.zst` plus `block.txt`. It does not
copy bytes from anywhere else.

## Registry

block.txt: 239 bytes, sha256 `b4edb1542c8d4e75fe53c0e05a0adbd63f291152f85a2ba40686b455dae917d4`

| version | magic (number) | frame bytes | frame sha256 | expected bytes | expected sha256 |
|---|---|---:|---|---:|---|
| v0.1 | `0xFD2FB51E` | 189 | `83556b8b48ec86ffb8caf3a58a99b701e325b16edf84f151df09a888dca130e8` | 239 | `b4edb1542c8d4e75fe53c0e05a0adbd63f291152f85a2ba40686b455dae917d4` |
| v0.2 | `0xFD2FB522` | 187 | `007d4d9e13854b263f89170fd0d44ab8acfbbbaaf98c2d9ccb3f79caab5176fb` | 239 | `b4edb1542c8d4e75fe53c0e05a0adbd63f291152f85a2ba40686b455dae917d4` |
| v0.3 | `0xFD2FB523` | 187 | `23fba5397d22c05ff29bc9e6b7b1fa8fb3613a62be458a597335ac207c804363` | 239 | `b4edb1542c8d4e75fe53c0e05a0adbd63f291152f85a2ba40686b455dae917d4` |
| v0.4 | `0xFD2FB524` | 198 | `c6e57841916ebd4598abbe163dee54315b7bcfaeae3a6acdba8b96bc09a41ed4` | 239 | `b4edb1542c8d4e75fe53c0e05a0adbd63f291152f85a2ba40686b455dae917d4` |
| v0.5 | `0xFD2FB525` | 184 | `e1a4da2f3af5a8705979265fbe67e4761773c2763221ea1b476280b3c22a3ceb` | 239 | `b4edb1542c8d4e75fe53c0e05a0adbd63f291152f85a2ba40686b455dae917d4` |
| v0.6 | `0xFD2FB526` | 178 | `8cf3ef0eba73b56d8693d8829b77ca55868b4409c28e4843f12dcb2af164dfe6` | 239 | `b4edb1542c8d4e75fe53c0e05a0adbd63f291152f85a2ba40686b455dae917d4` |
| v0.7 | `0xFD2FB527` | 178 | `3d70d578e89f45b01cd02f7daccb8a1ac49d8031404fc7b51d660302083868cf` | 239 | `b4edb1542c8d4e75fe53c0e05a0adbd63f291152f85a2ba40686b455dae917d4` |
| v0.8 | `0xFD2FB528` | 179 | `47ba63c53c892070addbf891a75edbdfd6f40549751c578e6be42418f3e6bae7` | 239 | `b4edb1542c8d4e75fe53c0e05a0adbd63f291152f85a2ba40686b455dae917d4` |

The magic column is the number from the corresponding `lib/legacy/zstd_v0N.c` constant. For
v0.2-v0.8 it is also the little-endian value of the first four bytes. **v0.1 is the exception**:
its four bytes on the wire are `FD 2F B5 1E`, i.e. big-endian, so `MEM_readLE32` sees
`0x1EB52FFD` (the decoder's `ZSTDv01_magicNumberLE`), while the format constant is `0xFD2FB51E`.

## The U+2019 apostrophe

`block.txt` is compared byte for byte. The word `it’s` in its third line contains U+2019
(`E2 80 99`), not ASCII `'` (`27`). Its bytes are `69 74 E2 80 99 73` for `it’s`. Replacing the
apostrophe with ASCII makes a correct decoder look wrong.

## v0.8 has the v1.x magic

`FRAME_V08` starts with `28 B5 2F FD`, so its magic number is `0xFD2FB528` — exactly the magic of
v1.x. The format is not distinguishable from v1.x by magic alone; only the frame header contents
tell them apart. **Do not classify v0.8 as legacy by magic.**

Fact for our current decoder, checked with `zstd -d -c frame_v08.zst` on the CLI built from this
tree: it succeeds, writes **239 bytes**, and the output is byte-identical to `block.txt` (`cmp`
clean). The same CLI rejects v0.1-v0.7 with `unsupported format`, as expected before the legacy
decoders land. v0.8 needs no legacy path in this port.

## Which oracle reads what

The oracle is the 1.6.0 reference built with `make zstd ZSTD_LEGACY_SUPPORT=1` (see
`docs/legacy-oracle.md`). It contains `ZSTDv01` … `ZSTDv07`.

- `zstd -d -c` reads **v0.4 – v0.8** correctly. The output is byte-identical to `block.txt`.
- `zstd -d -c` does **not** read **v0.1 – v0.3**: it prints `Decoding error (36) : Version not
  supported`. This is an upstream limitation, not a bad fixture. The CLI has only the streaming
  decompression path (`ZSTD_decompressStream`), and `ZSTD_decompressLegacyStream` in
  `lib/legacy/zstd_legacy.h` explicitly returns `ERROR(version_unsupported)` for versions 1–3.
  The one-shot API does support them (`ZSTD_decompressLegacy` has real cases for 1, 2 and 3).
- Therefore the parity gate uses `scripts/legacy-oneshot.c`, a one-shot reader linked against the
  same reference `libzstd.a`, which reads all eight versions. For v0.4-v0.8 it agrees with the CLI.

Build the one-shot oracle once:

```sh
R=$HOME/.cache/rrl-zstd-ref/1.6.0-legacy
make -C "$R/lib" libzstd.a ZSTD_LEGACY_SUPPORT=1 -j3
cc -O2 -I"$R/lib" scripts/legacy-oneshot.c "$R/lib/libzstd.a" -pthread \
   -o "$R/programs/legacy-oneshot"
```

Then run the gate:

```sh
sh scripts/legacy-fixtures-parity.sh
# another oracle command, or a deliberately broken path:
RRL_LEGACY_ORACLE=/path/to/reader sh scripts/legacy-fixtures-parity.sh
```

The gate reads this table, checks every frame's size and sha256, decompresses the frame with the
oracle, and compares the result with `block.txt` (and `block.txt` with its registry sha256) using
`cmp`. It prints `N из M`, where M is the number of registry rows, so deleting a fixture gives
`7 из 8` rather than a green `7 из 7`. An empty run and a non-executable oracle both exit 2, never
green.
