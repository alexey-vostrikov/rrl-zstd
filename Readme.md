# Ruzstd (a pure rust zstd format implementation)

[![Released API docs](https://docs.rs/ruzstd/badge.svg)](https://docs.rs/ruzstd)
[![CI](https://github.com/killingspark/zstd-rs/workflows/CI/badge.svg)](https://github.com/killingspark/zstd-rs/actions?query=workflow%3ACI)


# What is this

A pure Rust implementation of the Zstandard compression format, as defined in [RFC8878](https://www.rfc-editor.org/rfc/rfc8878.pdf).

Both halves of the format are implemented: a complete decompressor, and an encoder that is a port
of the reference implementation (`zstd` 1.6.0). For the same input, level and parameters the
encoder writes the same bytes as the reference: the same block layout, the same FSE and Huffman
tables, the same sequence stream and the same frame header.

This crate is currently actively maintained.

# Current Status

## Decompression

The `decoding` module provides a complete implementation of a Zstandard decompressor: all block
types, the entropy decoding modes, repeat offsets, content checksums, skippable and magicless
frames, concatenated frames, and dictionaries (raw-content and formatted).

Legacy frames of versions 0.2 through 0.7 decode as well; they are recognised by their magic. A
v0.1 frame is refused with `UnsupportedLegacyVersion`.

In terms of speed, `ruzstd` is behind the original C implementation
which has a rust binding located [here](https://github.com/gyscos/zstd-rs).

Measuring with the 'time' utility the original zstd and my decoder both
decoding the same enwik9.zst file from a ramfs, my decoder is about 3.5
times slower. Enwik9 is highly compressible, for less compressible data
(like a ubuntu installation .iso) my decoder comes close to only being
1.4 times slower.

## Compression

The encoder ports the reference encoder of `zstd` 1.6.0. The parameter table
(`ZSTD_defaultCParameters`) is transcribed for the whole level axis and all source-size bands, and
the match finders and entropy coders are the reference's algorithms. What the reference does at
level `N` for a given source size, this crate does at `CompressionLevel::numeric(N)`, down to the
bytes.

What is implemented:

- All levels: `Uncompressed`, `Fastest` (level 1), `Default` (level 3), `DoubleFast` (`dfast`),
  `Greedy` (level 5), `Better` (the `lazy2` rows), `Best` (level 19, `btultra2`), and
  `Numeric(n)` for the whole reference axis `-131072..=22` (negative levels are the `--fast`
  levels)
- All strategies: `fast`, `dfast`, `greedy`, `lazy`, `lazy2`, `btlazy2`, `btopt`, `btultra`,
  `btultra2`
- Match finders: the hash chain with the row match finder, and the binary tree
- The optimal parser and the reference's price model (levels 16..=22)
- Block splitters: pre-block, post-block and border
- Long-distance matching (`--long`)
- Repeat offsets, RLE and repeated FSE tables, the predefined FSE distributions, Huffman literals
  and the literals header
- Checksums, computed by the crate's own XXH64 (and XXH32 for LZ4), so a default build has no hash
  dependency; the `hash` feature is kept as an empty alias for manifests that name it
- Dictionaries: content dictionaries, prefixes (`--patch-from`), formatted dictionaries, and a
  dictionary builder behind the `dict_builder` feature
- Streaming: `CompressStream`, which takes chunks, honours the flush/end directives, resets and
  pledges the source size
- The `ZSTDMT` frame layout: it is the default frame (the layout the multithreaded reference
  writes). `MtJobConfig` and `try_compress_mt_job` are the job API, and the CLI compresses the
  jobs on worker threads (`-T#`)

### Container formats

Three container formats of the reference are available behind features that are off by default:
`zlib` (gzip/deflate encoder and inflate decoder, `--format=gzip`), `lz4` (LZ4 frame encoder at
the reference's fast-path levels and a frame decoder, `--format=lz4`) and `lzma` (xz and lzma
through the `xz-core` crate, `--format=xz` and `--format=lzma`).

## Command line

With the `cli` feature, which is not in the default set, the crate builds a binary named `zstd`
that takes the reference's arguments, so a script written for the C tool runs unchanged:

```sh
cargo build --release -p ruzstd --features cli
target/release/zstd -19 -o data.zst data
target/release/zstd -d data.zst
target/release/zstd --fast=3 < data > data.zst
```

The level axis is the reference's, `-131072..=22` (negative levels are the `--fast` levels), with
the reference's parameter rows per source size. `--long`, `-B#`, `-D`, `--train`, `--patch-from`,
`--zstd=`, `--target-compressed-block-size`, `-b`, `-r`, `-l`, `--no-check` and
`--no-content-size` are implemented; `--format=gzip|lz4|xz|lzma` need the matching feature
(`zlib`, `lz4`, `lzma`). `-T#` selects the multithreaded frame layout - which is the default -
and compresses the jobs on a pool of worker threads; `--single-thread` is the spelling that
selects the single-threaded layout. `--adapt` is accepted and validated but adapts nothing: in
the reference the adaptation lives in the worker job handler, which this port does not have.

The reference's own CLI test suite (`tests/cli-tests`, unmodified) passes 54 of the 55 scripts.
The one failure is `compression/adapt.sh`, which greps for a line that only a build compiled with
`ZSTD_MULTITHREAD` prints. `cargo test --features cli,zlib,lz4,lzma -p ruzstd --test cli` runs the checks
ported from the reference's `tests/playTests.sh`.

## Dictionary Generation
When the `dict_builder` feature is enabled, the `dictionary` module
provides the ability to create new dictionaries.

`create_raw_dict_from_dir` and `create_raw_dict_from_source` build a raw-content dictionary, and
`finalize_dictionary` turns content into a formatted dictionary (magic, dictionary id, entropy
tables, content) - the shape `ZDICT_finalizeDictionary` writes.

On the `github-users` sample set, our implementation benchmarks within
0.2% of the official implementation (as of commit 
`09e52d07340acdb2e13817b066e8be6e424f7258`):
```no_build
uncompressed: 100.00% (7484607 bytes)
no dict: 34.99% of original size (2618872 bytes)
reference dict: 16.16% of no dict size (2195672 bytes smaller)
our dict: 16.28% of no dict size (2192400 bytes smaller)
```

See <https://github.com/facebook/zstd/blob/dev/doc/zstd_compression_format.md#dictionary-format>
for clarification of the dictionary format.


# How can you use it?

## Compression

The easiest is to use the provided `compress`/`compress_to_vec` functions

```rust, no_run
use ruzstd::encoding::{compress, compress_to_vec, CompressionLevel};
let data: &[u8] = todo!();
// Either
let mut compressed = Vec::new();
compress(data, &mut compressed, CompressionLevel::Fastest);
// or
let compressed = compress_to_vec(data, CompressionLevel::Fastest);
 ```

 Or you can use the `FrameCompressor` manually to compress data. This allows you to process encoded data while it is being encoded instead of collecting into a big vector.

## Decompression

Additionally to the descriptions and the docs you can have a look at the zstd / zstd_streaming binaries. They showcase how this library can be used.

### Easy

The easiest is to wrap the io::Read into a StreamingDecoder which itself implements io::Read. It will decode blocks as necessary to fulfill the read requests

```rust, no_run
use ruzstd::decoding::StreamingDecoder;
use ruzstd::io::Read;

let mut source: &[u8] = todo!("Get a reader from a File or any other source");
let mut decoder = StreamingDecoder::new(&mut source).unwrap();

let mut result = Vec::new();
decoder.read_to_end(&mut result).unwrap();
```

This might be a problem if you are accepting user provided data. Frames can be REALLY big when decoded. If this is the case you should either check how big the frame
actually is or use the memory efficient approach described below.

### Window size limit

Every zstd frame declares the window it needs before any block is decoded. A decoder refuses a
frame whose window is larger than its limit, and the default limit is **128 MiB**:
`DEFAULT_MAX_WINDOW_SIZE` is 134 217 728 bytes, the same as the reference's default
`ZSTD_d_windowLogMax = 27`. A frame that libzstd accepts by default is therefore accepted here.

The limit is what bounds the decoder's window-sized allocations. `DecodeBuffer::reset` reserves
the window, and `drain` / `drain_to_window_size` allocate the output they hand back, sized from
the same window. The check runs after the frame header is parsed and before `DecoderScratch::new`
or `DecoderScratch::reset` touches the buffer, so a hostile header cannot make the decoder
reserve a window larger than the configured limit. This is the only useful guard against a frame
that announces an enormous window: the format itself permits windows up to 3.75 TB, and a
single-segment frame takes its window from `Frame_Content_Size`, which is a full `u64` with no
32-bit bound.

Change the limit with `FrameDecoder::set_max_window_size`, in bytes:

```rust,no_run
use ruzstd::decoding::FrameDecoder;

let mut decoder = FrameDecoder::new();
// Pick a bound your process can afford; a larger declared window is refused before allocation.
decoder.set_max_window_size(16 * 1024 * 1024);
```

A window above the limit makes `init`/`reset` return
`FrameDecoderError::WindowSizeTooBig { requested, max }`; it is an error, not a panic and not an
allocation. Raising the limit is appropriate only for input you trust.

**For untrusted input**, write this before the first `reset`, `init` or `decode_all`:

```rust,no_run
# use ruzstd::decoding::FrameDecoder;
let mut decoder = FrameDecoder::new();
decoder.set_max_window_size(16 * 1024 * 1024); // or any bound your process can afford
```

The streaming wrapper has the same control:
`StreamingDecoder::new_with_max_window_size(reader, 16 * 1024 * 1024)`.

### Memory efficient

If memory is a concern you can decode frames partially. There are two ways to do this:

#### Streaming decoder

Use the StreamingDecoder and use a while loop to fill your buffer (see src/bin/zstd_stream.rs for an example). This is the
recommended approach.

#### Use the lower level FrameDecoder

For an example see the src/bin/zstd.rs file. Basically you can decode the frame until either a
given block count has been decoded or the decodebuffer has reached a certain size. Then you can collect no longer needed bytes from the buffer and do something with them, discard them and resume decoding the frame in a loop until the frame has been decoded completely.

## Roadmap

1. More performance work, in both directions
    1. decoding: sequence_decoding and reverse_bitreader::get_bits
    2. encoding: the match finders
2. The remaining encoder features
    1. `--adapt` (it needs the worker job handler of the reference)
    2. the LZ4 HC compressor for `--format=lz4`

## Testing

Tests take two forms.

1. Tests using well-formed files that have to decode correctly and are checked against their originals
1. Tests using malformed input that have been generated by the fuzzer. These don't have to decode (they are garbage) but they must not make the decoder panic

Where the reference implementation is the oracle, a test compiles a small C program against the
reference's `libzstd.a` and compares bytes. The `zstd` 1.6.0 reference is built on demand from the
pinned release tarball (`zstd-1.6.0.tar.gz`, SHA-256 checked) into
`${RRL_ZSTD_REF_ROOT:-$HOME/.cache/rrl-zstd-ref}` by `ruzstd/tests/common/reference.rs`: `1.6.0/`
holds the single-threaded CLI, `build-mt/` the multithreaded one. `RRL_ZSTD_REF` and
`RRL_ZSTD_REF_MT` point at an existing build instead. A missing tool or a failed build panics with
the paths it searched rather than skipping the comparison.

## Fuzzing

Fuzzing has been done on

1. Random input with no initial corpus
2. The \*.zst in /fuzz_decodecorpus


### You want to help fuzz?

Use `cargo +nightly fuzz run decode` or some other fuzz target to run the fuzzer. It is seeded with files created with decodecorpus.

If the fuzzer finds a crash it will be saved to the artifacts dir by the fuzzer. Run `cargo test artifacts` to run the artifacts tests.
This will tell you where the decoder panics exactly. If you are able to fix the issue please feel free to do a pull request. If not please still submit the offending input and I will see how to fix it myself.

# Contributing

Contributions will be published under the same MIT license as this project. Please make an entry in the Changelog.md file when you make a PR.

## AI Contributions
Contributions may be created by using whatever tools you like. They must be read, verified and decided to be a value added to the project by a human (you! not a maintainer) before submitting a PR and the communication about the PR must be handled by a human and not an agent. This is meant to be more or less in the spirit of the [LLVM policy](https://llvm.org/docs/AIToolPolicy.html) adapted to a much smaller project.
