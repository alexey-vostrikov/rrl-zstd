# Decoder stream buffer sizes and the magicless frame format (ZSTD-5.11)

The decoder's streaming buffer sizes are not the encoder's, and a magicless frame is the only zstd
frame the reference CLI cannot write. Both were measured against `libzstd.a` from zstd 1.6.0.

## The two buffer sizes

A program compiled against the reference library prints:

```
DStreamInSize  = 131075
DStreamOutSize = 131072
CStreamInSize  = 131072
CStreamOutSize = 131591
BLOCKSIZE_MAX  = 131072
```

The decoder's input size is **131 075** = `ZSTD_BLOCKSIZE_MAX + 3`: a whole 128 KiB block plus
its three-byte block header, so a block and its header always fit in one input buffer. Its output
size is **131 072** = exactly one block. The encoder's pair is a different quantity with a
different reason: `CStreamInSize` is exactly one block (the encoder writes the header itself), and
`CStreamOutSize` is a `ZSTD_compressBound` (131 591) because encoded output can include headers
and grow on incompressible data. Copying the encoder's numbers into the decoder would be wrong in
both directions.

The port exposes them as `ruzstd::decoding::decode_stream_in_size()` and
`decode_stream_out_size()`, both `const fn`. The test
`decoder_stream_buffer_sizes_are_the_reference_values` evaluates them in a `const` and compares
both with the literals above.

One output-sized call: a frame holding one 131 072-byte zero block, fed whole to
`FrameDecoder::decompress_chunk` with an output buffer of `decode_stream_out_size()`, returns
`written = 131 072`, `frame_finished = true`, and leaves the decoder at a frame boundary. That is
the test `one_output_sized_call_hands_back_a_whole_block`.

## The magicless format

`ZSTD_c_format = ZSTD_f_zstd1_magicless` writes the same frame without its first four bytes
(`28 b5 2f fd`); it starts at the frame header descriptor. Measured with the C oracle below:

```
normal frame:    28 b5 2f fd ...    2618 bytes
magicless frame: 60 ... (example)   2614 bytes
cmp magicless <(tail -c +5 normal)  equal
```

The reference **CLI cannot produce one**: `--help` lists `--format=zstd|gzip|lz4|xz`, and
`strings programs/zstd | grep -ci magicless` is 0. The format is also not in the public API:
`ZSTD_c_format` and `ZSTD_f_zstd1_magicless` need `#define ZSTD_STATIC_LINKING_ONLY` before
`#include "zstd.h"`. Hence `scripts/reference/magicless.c`, which is `oneshot.c` with the format
parameter set and the define in place. `scripts/ref-build.sh` builds it as `magicless`.

```sh
magicless <level> <in> <out>    # one ZSTD_compress2 call, checksum on
```

The port selects the format with `FrameDecoder::set_format(FrameFormat)` and `FrameFormat::{Zstd1,
Zstd1Magicless}`; `FrameFormat::Zstd1` is the default. In the magicless branch
`read_frame_header_with_format` reads the descriptor as the first byte instead of reading four
magic bytes, and the returned header size starts at one rather than five. Skippable frames are
recognised by their magic number, so they do not exist in a magicless stream - the same choice the
reference's `ZSTD_getFrameHeader_advanced` makes.

The fixture `ruzstd/tests/fixtures/magicless/` was written by the oracle:

```sh
oneshot   3 source.bin level3.zst
magicless 3 source.bin level3.magicless.zst
cmp level3.magicless.zst <(tail -c +5 level3.zst)
```

`a_magicless_frame_decodes_byte_for_byte_in_magicless_mode` reads the magicless fixture and gets
`source.bin` byte for byte. `normal_frames_still_decode_with_the_default_format` decodes three
different normal frames byte for byte with the default format, and the CLI gates (corpus, windows,
parameter grids) compare normal frames against the reference unchanged.

## The refusal when the format is off

The reference library on a magicless frame decoded with a normal context answers exactly:

```
Unknown frame descriptor
```

The reference **CLI** on the same file answers:

```
zstd: <file>: unsupported format
```

That is a different layer: the CLI looks at the first four bytes before it picks a decoder
(`FIO_determineCompressedFormat`), does not recognise them, and never calls the decoder. The port's
CLI does the same: both binaries print the sentence above for the same magicless fixture, and
their stderr and stdout compare equal with `cmp`.

Inside the library the port reports `ReadFrameHeaderError::BadMagicNumber(0x65140A64)`, whose
`Display` is `Read wrong magic number: 0x65140A64` - the test pins that literal. This is a recorded
divergence from the reference library's `Unknown frame descriptor`, not a silent one:

* the CLI path does not reach it, because the same pre-decoder check that the reference has
  refuses the file first, with the reference's own `unsupported format ` wording;
* `BadMagicNumber` is part of this crate's public error surface, is matched by existing tests and
  names the offending value, which the reference's generic sentence does not;
* `Unknown frame descriptor` is the reference's wording for the *library* error
  (`ZSTD_error_prefix_unknown`); rewriting only the `Display` while the variant is still
  `BadMagicNumber` would leave the code and the message describing two different things.

Turning magicless mode on and feeding a normal frame is refused as well: the first byte of the
magic number is not a valid header descriptor, and decoding stops at the malformed header instead
of guessing the format.

## Red proof

The fork is the `if format == FrameFormat::Zstd1` around the magic read in
`ruzstd/src/decoding/frame.rs`. Making the magic read unconditional (the old code) turns
`a_magicless_frame_decodes_byte_for_byte_in_magicless_mode` red with
`BadMagicNumber(0x65140A64)`; restoring the branch turns it green. The exact run is in the task
report and the changelog entry.
