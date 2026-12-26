//! A pure Rust implementation of the [Zstandard compression format](https://www.rfc-editor.org/rfc/rfc8878.pdf).
//!
//! ## Decompression
//! The [decoding] module contains the code for decompression.
//! Decompression can be achieved by using the [`decoding::StreamingDecoder`]
//! or the more low-level [`decoding::FrameDecoder`]
//!
//! ## Compression
//! The [encoding] module contains the code for compression.
//! Compression can be achieved by using the [`encoding::compress`]/[`encoding::compress_to_vec`]
//! functions or [`encoding::FrameCompressor`]
//!
#![doc = include_str!("../Readme.md")]
#![no_std]
#![deny(trivial_casts, trivial_numeric_casts, rust_2018_idioms)]

#[cfg(feature = "std")]
extern crate std;

#[cfg(not(feature = "rustc-dep-of-std"))]
extern crate alloc;

#[cfg(feature = "std")]
pub(crate) const VERBOSE: bool = false;

macro_rules! vprintln {
    ($($x:expr),*) => {
        #[cfg(feature = "std")]
        if crate::VERBOSE {
            std::println!($($x),*);
        }
    }
}

mod bit_io;
mod common;
pub mod decoding;
#[cfg(feature = "dict_builder")]
#[cfg_attr(docsrs, doc(cfg(feature = "dict_builder")))]
pub mod dictionary;
/// The encoder. It needs `hash`: the hash tables are how it finds matches, so a build without
/// that feature has only the decoder rather than an encoder that cannot run.
#[cfg(feature = "hash")]
pub mod encoding;

pub(crate) mod blocks;

/// XXH64 over the frame's bytes, for the checksum the format carries.
///
/// Ours rather than `twox-hash`: 0.721 instructions per byte against twox-hash's 0.752 and the C
/// reference's `ZSTD_XXH64_update` at 0.969 on the same 65 520-byte input. The replacement is
/// worth the measured 0.031 Ir/byte - 0.12 % of a level-5 run on that input, 0.68 % in the best
/// corpus cell - so it is here for control of a fixed cost and for dropping the dependency from a
/// default build, not as a headline win. `docs/checksum-cost.md` has both profiles.
#[cfg(feature = "hash")]
pub(crate) mod xxhash64;

#[cfg(feature = "fuzz_exports")]
pub mod fse;
#[cfg(feature = "fuzz_exports")]
pub mod huff0;

#[cfg(not(feature = "fuzz_exports"))]
pub(crate) mod fse;
#[cfg(not(feature = "fuzz_exports"))]
pub(crate) mod huff0;

#[cfg(feature = "std")]
pub mod io_std;

#[cfg(feature = "std")]
pub use io_std as io;

#[cfg(not(feature = "std"))]
pub mod io_nostd;

#[cfg(not(feature = "std"))]
pub use io_nostd as io;

mod tests;
