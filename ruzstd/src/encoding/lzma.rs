//! `--format=xz` and `--format=lzma`, behind the `lzma` feature - which does not build.
//!
//! The reference does not implement either format itself. `FIO_compressLzmaFrame` and
//! `FIO_decompressLzmaFrame` (`programs/fileio.c`) are thin wrappers around liblzma's
//! `lzma_stream_encoder` and `lzma_stream_decoder`, and `programs/Makefile` only compiles and links
//! them when the `HAVE_LZMA` probe succeeds (`-DZSTD_LZMACOMPRESS`, `-llzma`). Without liblzma the
//! reference's own `--format=xz` is not "another feature you can enable" either: the flag is
//! accepted, and the attempt fails there too.
//!
//! This crate has neither an LZMA2 encoder nor a decoder, and it will not grow one by accident.
//! A feature that silently did nothing would be the worst of the three options: `cargo build
//! --features lzma` would succeed, the binary would accept `--format=xz`, and the failure would
//! surface at run time on somebody's data. So the feature is declared and then refused here, at
//! build time, with the reason and the way out.
//!
//! The CLI still parses `--format=xz` and `--format=lzma` in builds *without* the feature and
//! refuses them at run time as `unimplemented` (see `cli/args.rs`); that is the same reason, given
//! where the user can act on it. Use the `xz` program for those frames.
compile_error!(
    "feature `lzma` is not implemented: this crate has no LZMA2 encoder or decoder, so \
     `--format=xz` and `--format=lzma` cannot be written or read. Use the `xz` program for those \
     frames, or build without this feature - the CLI then refuses both formats at run time with \
     the same reason"
);
