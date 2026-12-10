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
// Prints one line per file: raw bytes, compressed bytes, mean microseconds over the eight runs
// that survive the trim, and the round-trip status.
//
// `level` is the reference's own numbering: `0` stores literals, `1` to `22` are
// `CompressionLevel::numeric`, resolved to the reference's parameter row for the input's size
// band - so "our level 3" and "C's level 3" now mean the same row. The named levels are also
// accepted by name (`fastest`, `default`, `better`, `best`, `greedy`, `doublefast`), because the
// names are what the CLI exposes and they are not points on the numeric axis. Anything else
// panics rather than falling back to a nearby level.

use std::env;
use std::fs;
use std::time::Instant;

use ruzstd::encoding::{CompressionLevel, FrameCompressor};

fn level_from_name(name: &str) -> CompressionLevel {
    match name {
        "0" | "uncompressed" => CompressionLevel::Uncompressed,
        "fastest" => CompressionLevel::Fastest,
        "default" => CompressionLevel::Default,
        "better" => CompressionLevel::Better,
        "best" => CompressionLevel::Best,
        "greedy" => CompressionLevel::Greedy,
        "doublefast" => CompressionLevel::DoubleFast,
        other => {
            // Signed, because the reference's axis is: -1..=-131072 are the fast levels, 0 is
            // the default and 1..=22 are the table rows. Panics outside that range, which is the
            // point.
            let number: i32 = other
                .parse()
                .unwrap_or_else(|_| panic!("unknown level {}", other));
            CompressionLevel::numeric(number)
        }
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
        eprintln!("usage: bench <level> <sized|unsized|warm> <file>...");
        std::process::exit(2);
    }
    let level = level_from_name(&args[0]);
    // `warm` builds the compressor once and re-runs `compress` on it. It exists because the
    // reference figure comes from `zstd -b`, which reuses its context: the per-call setup the
    // reference does not pay is not part of the encoder's speed, and charging it to us made the
    // small-input comparison look like a codec problem when part of it is a constructor. `sized`
    // stays the honest end-to-end number for a caller that builds one compressor per document.
    let warm = args[1].as_str() == "warm";
    let sized = match args[1].as_str() {
        "sized" | "warm" => true,
        "unsized" => false,
        other => panic!("mode must be sized, unsized or warm, got {}", other),
    };

    /// Ten timed runs per input. The fastest and the slowest are discarded, and the remaining
    /// eight are averaged.
    ///
    /// Taking a median or a minimum instead was tried and is worse here. A single run is
    /// dominated by what else the machine is doing - the same binary measured 8.3 s and 6.1 s on
    /// the same 20 MB input back to back - and the minimum reports the luckiest run rather than
    /// the typical one, so it flatters whichever side happens to get a quiet moment. Dropping one
    /// value at each end leaves the average insensitive to both directions.
    const RUNS: usize = 10;

    for path in &args[2..] {
        let raw = fs::read(path).expect("cannot read input");
        let mut out = compress_once(&raw, level, sized);
        let size = out.len();

        let mut times: Vec<u128> = Vec::with_capacity(RUNS);
        if warm {
            // One compressor, one source, a fresh drain per run: what `zstd -b` measures.
            let mut compressor = FrameCompressor::with_source_size(level, raw.len() as u64);
            for _ in 0..RUNS {
                // The source is re-installed every run: `Read` for `&[u8]` advances the slice, so
                // a second `compress` on the same source would read nothing and emit an empty
                // frame - which the round-trip check below promptly reported as DECODE-FAIL.
                compressor.set_source(raw.as_slice());
                compressor.set_drain(Vec::new());
                let start = Instant::now();
                compressor.compress();
                times.push(start.elapsed().as_micros());
                out = compressor.take_drain().unwrap();
            }
        } else {
            for _ in 0..RUNS {
                let start = Instant::now();
                out = compress_once(&raw, level, sized);
                times.push(start.elapsed().as_micros());
            }
        }
        times.sort_unstable();
        let kept = &times[1..RUNS - 1];
        let mean = kept.iter().sum::<u128>() / kept.len() as u128;

        let ok = match ruzstd::decoding::StreamingDecoder::new(std::io::Cursor::new(out.as_slice()))
        {
            Ok(mut decoder) => {
                let mut recovered = Vec::new();
                std::io::Read::read_to_end(&mut decoder, &mut recovered).is_ok() && recovered == raw
            }
            Err(_) => false,
        };

        println!(
            "{}\t{}\t{}\t{}\t{}",
            path,
            raw.len(),
            size,
            mean,
            if ok { "ok" } else { "DECODE-FAIL" }
        );
    }
}
