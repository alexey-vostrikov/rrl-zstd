//! Print the raw long-distance sequences block by block, for diffing against the reference.
//!
//! The counterpart is a harness linked with the reference's `libzstd.a` that calls
//! `ZSTD_ldm_generateSequences` per block with the same parameters; the two outputs line up line
//! for line. Built with the `instrumentation` feature:
//!
//! ```sh
//! cargo run --release --features instrumentation -p ruzstd --example ldmseq -- 9 18 file.bin
//! ```

use std::fs;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: ldmseq <level> <windowLog> <file>");
        std::process::exit(2);
    }
    let level: i32 = args[0].parse().expect("level must be a number");
    let window_log: u32 = args[1].parse().expect("windowLog must be a number");
    let raw = fs::read(&args[2]).expect("read input");

    ruzstd::encoding::print_block_sequences(&raw, window_log, level, 128 * 1024);
}
