//! Print every sequence the encoder emits, one per line as `literals offset match_len`.
//!
//! The format is the reference's (`tests/seqlist.c` in the zstd tree prints the same three fields),
//! so the two streams can be diffed line by line. Built with the `instrumentation` feature:
//!
//! ```sh
//! cargo run --release --features instrumentation -p ruzstd --example seqdump -- 13 corpus/log.txt
//! ```

use std::fs;

use ruzstd::encoding::seqdump;
use ruzstd::encoding::{CompressionLevel, FrameCompressor};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: seqdump <level> <file> [long=<windowLog> | no-literals]");
        std::process::exit(2);
    }
    let level: i32 = args[0].parse().unwrap_or_else(|_| {
        eprintln!("level must be a number, got {}", args[0]);
        std::process::exit(2);
    });
    let raw = match fs::read(&args[1]) {
        Ok(raw) => raw,
        Err(error) => {
            eprintln!("cannot read {}: {}", args[1], error);
            std::process::exit(2);
        }
    };

    // An optional `long=<N>` third argument turns the long-distance matcher on, which is the only
    // way to dump the stream `--long` produces.
    let long = args.get(2).and_then(|arg| {
        arg.strip_prefix("long=")
            .map(|log| log.parse::<u32>().expect("long= takes a number"))
    });
    // `no-literals` is `--no-compress-literals`: the literals section goes raw and the optimal
    // parser prices a literal at eight bits. Needed to dump a stream that mode produces.
    let no_literals = args.get(2).is_some_and(|arg| arg == "no-literals");
    // `dict=<path>` is `-D <path>` on a compressing run: the dictionary's content becomes the
    // window's prefix. Without it the stream a `-D` frame was built from cannot be dumped at all,
    // which left dictionary frames with no view into the encoder's decisions.
    let dictionary = args.get(2).and_then(|arg| {
        arg.strip_prefix("dict=").map(|path| {
            fs::read(path)
                .unwrap_or_else(|error| panic!("cannot read dictionary {}: {}", path, error))
        })
    });

    let mut out: Vec<u8> = Vec::new();
    let mut compressor =
        FrameCompressor::with_source_size(CompressionLevel::numeric(level), raw.len() as u64);
    if let Some(window_log) = long {
        compressor.set_long_distance_matching(window_log);
    }
    if no_literals {
        compressor.set_literal_compression(false);
    }
    if let Some(content) = dictionary {
        // A raw-content dictionary: no id, which is what `-D` on a plain file gives.
        compressor.set_dictionary(content, None);
    }
    // `patch=<path>` is `--patch-from`: the file is history, verbatim, through the other
    // reference entry point. `window=<log>` is the `ZSTD_c_windowLog` the CLI computes for that
    // mode, so a frame can be dumped with the same search reach it was built with.
    let patch = args.iter().skip(2).find_map(|arg| {
        arg.strip_prefix("patch=")
            .map(|path| fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {}", path, e)))
    });
    let window_log = args.iter().skip(2).find_map(|arg| {
        arg.strip_prefix("window=")
            .map(|log| log.parse::<u32>().expect("window= takes a number"))
    });
    if let Some(window_log) = window_log {
        compressor.set_window_log(window_log);
    }
    // `RRL_MT=1` dumps the ZSTDMT job layout, whose one-job case is the reference's one-shot
    // frame. Kept as an environment switch so `scripts/seqparity.sh` can compare either layout.
    if std::env::var_os("RRL_MT").is_some() {
        compressor.set_mt_layout(true);
    }
    if args.iter().skip(2).any(|arg| arg == "no-row-match-finder") {
        compressor.set_row_match_finder(Some(false));
    }
    if let Some(content) = patch {
        compressor.set_prefix(content);
    }
    compressor.set_source(raw.as_slice());
    compressor.set_drain(&mut out);
    compressor.compress();

    let mut text = String::new();
    // Four columns, matching `ZSTD_Sequence`: the last one is the repcode, or 0 for a full offset.
    // Three columns could not show a stream that reported the same offsets and coded a third of
    // them as repcodes the reference never writes.
    for (literals, offset, match_len, rep) in seqdump::take() {
        text.push_str(&format!("{} {} {} {}\n", literals, offset, match_len, rep));
    }
    print!("{text}");
    eprintln!("FRAME_SIZE={}", out.len());
    if let Ok(path) = std::env::var("FRAME_OUT") {
        fs::write(&path, &out).expect("write frame");
    }
}
