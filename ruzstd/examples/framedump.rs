// Frames for a whole corpus at the numeric levels, written to a directory.
//
// Why this exists next to `bench`: `bench` prints sizes and times, and a size that stays the same
// while the bytes change is exactly the failure a size comparison cannot see. Dropping the frames
// on disk makes the stronger check available with `cmp` and `sha256sum` outside the crate, without
// a hashing dependency here.
//
//   cargo run --release -p ruzstd --example framedump -- <outdir> <level> <file>...
//
// Level 0 is `Uncompressed`, 1..=9 are `CompressionLevel::numeric` - the reference's numbering,
// resolved against the reference's parameter row for the input's size, so a frame here is the
// frame `bench <level> sized` measures.
//
// The output name is `L<level>-<file>.zst`, so two dumps of the same corpus at the same levels
// are comparable with `diff -r` / `cmp` without bookkeeping.

use std::env;
use std::fs;
use std::path::Path;

use ruzstd::encoding::{CompressionLevel, FrameCompressor};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: framedump <outdir> <level> <file>...");
        std::process::exit(2);
    }
    let outdir = &args[0];
    let number: i32 = args[1]
        .parse()
        .unwrap_or_else(|_| panic!("level must be a number, got {}", args[1]));
    // Level 0 is the reference's "default", not its "no compression": `numeric(0)` resolves to
    // level 3's row. `Uncompressed` has no number and is asked for by name elsewhere.
    let level = CompressionLevel::numeric(number);
    fs::create_dir_all(outdir).unwrap_or_else(|e| panic!("cannot create {}: {e}", outdir));

    for path in &args[2..] {
        let raw = fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path));
        let mut out: Vec<u8> = Vec::new();
        let mut compressor = FrameCompressor::with_source_size(level, raw.len() as u64);
        compressor.set_source(raw.as_slice());
        compressor.set_drain(&mut out);
        compressor.compress();
        let name = Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_else(|| panic!("bad path {}", path));
        let target = format!("{outdir}/L{number}-{name}.zst");
        fs::write(&target, &out).unwrap_or_else(|e| panic!("cannot write {}: {e}", target));
        println!("{number}\t{name}\t{}\t{}", raw.len(), out.len());
    }
}
