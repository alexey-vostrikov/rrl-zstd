//! Print the parameter row this crate resolves for a level and a source size.
//!
//! Written to compare rows against the reference's `ZSTD_getCParams`, which is how a `--size-hint`
//! divergence is told apart from a divergence in the encoder itself:
//!
//! ```sh
//! cargo run --release -p ruzstd --example params -- 13 1000
//! ```

use ruzstd::encoding::parameters::CompressionParameters;
use ruzstd::encoding::CompressionLevel;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: params <level> <size>");
        std::process::exit(2);
    }
    let level: i32 = args[0].parse().expect("level");
    let size: u64 = args[1].parse().expect("size");
    let parameters = CompressionParameters::for_size(CompressionLevel::numeric(level), Some(size));
    println!(
        "wlog={} blocks={} hlog={:?} clog={:?} slog={:?} mml={} tlen={:?} strat={:?}",
        parameters.window_log,
        parameters.window_blocks,
        parameters.hash_log,
        parameters.chain_log,
        parameters.search_log,
        parameters.min_match,
        parameters.target_length,
        parameters.strategy
    );
}
