#![cfg(feature = "lzma")]

//! Golden vectors for `--format=xz` and `--format=lzma`, taken from the reference binary.
//!
//! The reference does not implement either format: `programs/fileio.c` calls liblzma. The frames
//! here were written by `~/.cache/rrl-zstd-ref/1.6.0/programs/zstd` on this machine, which links
//! the same `liblzma.so.5` (XZ Utils 5.8.3) `xz-core` was ported from. They are checked in rather
//! than regenerated at test time so `cargo test` needs neither `zstd` nor `xz` on the path.
//!
//! The input is one repeated line, which is why levels 0/1/6/9 have the same compressed length but
//! different bytes: the `.lzma` header names the preset's dictionary and the xz block header names
//! its LZMA2 properties. Comparing only the length would leave `MAX_LEVEL` 9 -> 8 alive; comparing
//! the bytes pins it. This is the test target the codec mutation config runs for `encoding/lzma.rs`.
//!
//! To regenerate: write [`TEXT`] 512 times to a file and run the reference binary, for example
//! `zstd -q --format=xz -6 -c text.bin > text-xz-6.xz` (and `--format=lzma` for the `.lzma`
//! fixtures); the empty fixtures use an empty input file.

use ruzstd::encoding::lzma::{compress, decompress};

/// The line every fixture compresses.
const TEXT: &[u8] = b"the quick brown fox jumps over the lazy dog\n";
/// 22 528 bytes of input: long enough for the match finder to make level-dependent choices.
const REPEATS: usize = 512;

fn text() -> Vec<u8> {
    TEXT.repeat(REPEATS)
}

fn fixture(plain: bool, level: i32, empty: bool) -> &'static [u8] {
    match (plain, level, empty) {
        (false, 0, false) => include_bytes!("fixtures/lzma/text-xz-0.xz"),
        (false, 1, false) => include_bytes!("fixtures/lzma/text-xz-1.xz"),
        (false, 6, false) => include_bytes!("fixtures/lzma/text-xz-6.xz"),
        (false, 9, false) => include_bytes!("fixtures/lzma/text-xz-9.xz"),
        (false, 19, false) => include_bytes!("fixtures/lzma/text-xz-19.xz"),
        (true, 0, false) => include_bytes!("fixtures/lzma/text-lzma-0.lzma"),
        (true, 1, false) => include_bytes!("fixtures/lzma/text-lzma-1.lzma"),
        (true, 6, false) => include_bytes!("fixtures/lzma/text-lzma-6.lzma"),
        (true, 9, false) => include_bytes!("fixtures/lzma/text-lzma-9.lzma"),
        (true, 19, false) => include_bytes!("fixtures/lzma/text-lzma-19.lzma"),
        (false, 6, true) => include_bytes!("fixtures/lzma/empty-xz-6.xz"),
        (false, 9, true) => include_bytes!("fixtures/lzma/empty-xz-9.xz"),
        (true, 6, true) => include_bytes!("fixtures/lzma/empty-lzma-6.lzma"),
        (true, 9, true) => include_bytes!("fixtures/lzma/empty-lzma-9.lzma"),
        _ => panic!(
            "no fixture for plain={}, level={}, empty={}",
            plain, level, empty
        ),
    }
}

/// The whole stream, byte for byte: length, header and payload. This is the assertion a mutation
/// in the level clamp or in the stream loop has to survive, and the reason the codec config has a
/// target to run.
#[test]
fn the_frames_match_the_reference_byte_for_byte() {
    for plain in [false, true] {
        let container = if plain { "lzma" } else { "xz" };
        for level in [0, 1, 6, 9, 19] {
            let got = compress(level, plain, &text()).expect("compress");
            let want = fixture(plain, level, false);
            assert_eq!(
                got.len(),
                want.len(),
                "{container} level {level}: length differs from the reference"
            );
            assert_eq!(
                got, want,
                "{container} level {level}: bytes differ from the reference"
            );
        }
    }
}

/// Empty input is still a container: the `.lzma` header and the xz block header carry the preset,
/// so levels 6 and 9 differ even when the payload is empty.
#[test]
fn the_empty_frames_match_the_reference_byte_for_byte() {
    for plain in [false, true] {
        let container = if plain { "lzma" } else { "xz" };
        for level in [6, 9] {
            let got = compress(level, plain, &[]).expect("compress");
            let want = fixture(plain, level, true);
            assert_eq!(
                got, want,
                "{container} level {level}: empty stream differs from the reference"
            );
        }
    }
}

/// `fileio.c` clamps `-19` to 9 before both init calls, so the frame must equal the level-9 one.
/// This also pins the upper end of `MAX_LEVEL`: with `MAX_LEVEL = 8` both calls would move to 8 and
/// the golden fixtures above would stop matching.
#[test]
fn level_nineteen_is_level_nine() {
    for plain in [false, true] {
        let nineteen = compress(19, plain, &text()).expect("compress at 19");
        let nine = compress(9, plain, &text()).expect("compress at 9");
        assert_eq!(
            nineteen, nine,
            "plain={plain}: -19 must be the level-9 frame"
        );
        assert_eq!(nineteen, fixture(plain, 9, false), "plain={plain}");
    }
}

/// The other half: the reference's streams decode back to the input. A golden encoder test alone
/// would not notice a decoder that reads only its own output.
#[test]
fn the_reference_frames_decode_to_their_input() {
    for plain in [false, true] {
        let container = if plain { "lzma" } else { "xz" };
        for level in [0, 1, 6, 9, 19] {
            assert_eq!(
                decompress(fixture(plain, level, false), u64::MAX).expect("decompress"),
                text(),
                "{container} level {level}"
            );
        }
        for level in [6, 9] {
            assert_eq!(
                decompress(fixture(plain, level, true), u64::MAX).expect("decompress"),
                Vec::<u8>::new(),
                "{container} level {level}, empty"
            );
        }
    }
}
