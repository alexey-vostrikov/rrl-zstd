//! Print the matcher's counters for one input at one level.
//!
//! The numbers are integers and identical on every run, which is the point: on a shared machine the
//! same binary measured 79 to 112 ms on the same input in fifteen consecutive runs, so a timing
//! comparison between two step constants cannot be made here. Loop iterations, probes and suffix
//! inserts can.
//!
//! ```sh
//! cargo run --release --features instrumentation -p ruzstd --example counts -- 1 corpus/gpo-gpttmpl.inf
//! cargo run --release --features "instrumentation fast-step-8" -p ruzstd --example counts -- 1 corpus/gpo-gpttmpl.inf
//! ```
//!
//! Built without the feature it prints a row of zeros and says so, rather than looking like a
//! measurement of nothing.

use std::fs;

use ruzstd::encoding::counters;
use ruzstd::encoding::{CompressionLevel, FrameCompressor};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: counts <level> <file>...");
        std::process::exit(2);
    }
    let level: i32 = args[0].parse().unwrap_or_else(|_| {
        eprintln!("level must be a number, got {}", args[0]);
        std::process::exit(2);
    });

    if !cfg!(feature = "instrumentation") {
        eprintln!("note: built without the `instrumentation` feature, so every counter is zero");
    }

    println!(
        "level\tfile\traw\tsize\titers\tprobes\tsuffixes\tback_scans\ttree_ins\ttree_searches\ttree_nodes\ttree_compared\ttrims\treinserts\tnodes_per_insert\tcmps_per_node"
    );
    for path in &args[1..] {
        let raw = match fs::read(path) {
            Ok(raw) => raw,
            Err(error) => {
                eprintln!("cannot read {}: {}", path, error);
                std::process::exit(2);
            }
        };
        counters::reset();
        let mut out: Vec<u8> = Vec::new();
        let mut compressor =
            FrameCompressor::with_source_size(CompressionLevel::numeric(level), raw.len() as u64);
        compressor.set_source(raw.as_slice());
        compressor.set_drain(&mut out);
        compressor.compress();
        let snapshot = counters::snapshot();
        println!(
            "{level}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.1}\t{:.1}",
            path,
            raw.len(),
            out.len(),
            snapshot.iterations,
            snapshot.probes,
            snapshot.suffix_inserts,
            snapshot.back_scans,
            snapshot.tree_inserts,
            snapshot.tree_searches,
            snapshot.tree_nodes,
            snapshot.tree_compared,
            snapshot.tree_trims,
            snapshot.tree_reinserts,
            snapshot.tree_nodes as f64 / snapshot.tree_inserts.max(1) as f64,
            snapshot.tree_compared as f64 / snapshot.tree_nodes.max(1) as f64
        );
    }
}
