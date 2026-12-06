//! Compress a file to gzip with the ported zlib, for comparing against the reference's frames.
//!
//! ```sh
//! cargo run --release --features zlib -p ruzstd --example gzprobe -- 9 input.bin out.gz
//! ```

use std::fs;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: gzprobe <level> <in> <out>");
        std::process::exit(2);
    }
    let level: i32 = args[0].parse().expect("level");
    let input = fs::read(&args[1]).expect("read input");
    let payload = ruzstd::encoding::deflate::Deflater::new(level)
        .expect("level")
        .compress(&input);
    let frame = ruzstd::encoding::gzip::wrap(level as u8, &payload, &input);
    fs::write(&args[2], &frame).expect("write output");
    eprintln!("{} -> {} bytes", input.len(), frame.len());
}
