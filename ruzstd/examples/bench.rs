// Benchmark harness, identical in both checkouts so that the methodology is the same.
//
// Kept as an example rather than a test: it measures wall time, so it must not run under `cargo
// test` where the harness would parallelise it and report noise as a difference.
//
//   cargo run --release --example bench -- <level> <sized|unsized> <file>...
//
// `sized` means the encoder is told how many bytes the source holds, which is what any caller
// reading a file knows and what the reference gets from its command line. The distinction is not
// cosmetic: the reference picks a parameter row by source size, and a 1.5 KB descriptor compresses
// to 103 bytes when the size is known against 100 when it is not. Upstream ruzstd has no such entry
// point, so there the mode is accepted and ignored - said out loud rather than pretending both
// sides were configured alike.
//
// Prints one line per file: raw bytes, compressed bytes, median microseconds over five runs, min,
// and the round-trip status.

use std::env;
use std::fs;
use std::time::Instant;

use ruzstd::encoding::{CompressionLevel, FrameCompressor};

fn level_from_name(name: &str) -> CompressionLevel {
    match name {
        "0" => CompressionLevel::Uncompressed,
        "1" => CompressionLevel::Fastest,
        "3" => CompressionLevel::Default,
        "8" => CompressionLevel::Better,
        "19" => CompressionLevel::Best,
        other => panic!("unknown level {}", other),
    }
}

fn compress_once(raw: &[u8], level: CompressionLevel, sized: bool) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    if sized {
        let mut compressor = FrameCompressor::with_source_size(level, raw.len() as u64);
        compressor.set_source(raw);
        compressor.set_drain(&mut out);
        compressor.compress();
    } else {
        let mut compressor = FrameCompressor::new(level);
        compressor.set_source(raw);
        compressor.set_drain(&mut out);
        compressor.compress();
    }
    out
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: bench <level> <sized|unsized> <file>...");
        std::process::exit(2);
    }
    let level = level_from_name(&args[0]);
    let sized = match args[1].as_str() {
        "sized" => true,
        "unsized" => false,
        other => panic!("mode must be sized or unsized, got {}", other),
    };

    const RUNS: usize = 5;

    for path in &args[2..] {
        let raw = fs::read(path).expect("cannot read input");
        let mut out = compress_once(&raw, level, sized);
        let size = out.len();

        let mut times: Vec<u128> = Vec::with_capacity(RUNS);
        for _ in 0..RUNS {
            let start = Instant::now();
            out = compress_once(&raw, level, sized);
            times.push(start.elapsed().as_micros());
        }
        times.sort_unstable();
        let median = times[RUNS / 2];
        let min = times[0];

        let ok = match ruzstd::decoding::StreamingDecoder::new(std::io::Cursor::new(out.as_slice()))
        {
            Ok(mut decoder) => {
                let mut recovered = Vec::new();
                std::io::Read::read_to_end(&mut decoder, &mut recovered).is_ok() && recovered == raw
            }
            Err(_) => false,
        };

        println!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            path,
            raw.len(),
            size,
            median,
            min,
            if ok { "ok" } else { "DECODE-FAIL" }
        );
    }
}
