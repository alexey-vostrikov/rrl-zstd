//! Writes one lz4 frame for a file, so `scripts/lz4-parity.sh` can compare it with the reference's.
//!
//! `lz4probe <file> <level> [check|nocheck] [size|nosize]` - the last two mirror the reference's
//! `--check`/`--no-check` and `--content-size`/`--no-content-size`.

#[cfg(feature = "lz4")]
fn main() {
    use std::io::Write;

    let args: Vec<String> = std::env::args().collect();
    let file = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| panic!("lz4probe <file> <level> [check|nocheck] [size|nosize]"));
    let level = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let check = args.get(3).map(|s| s != "nocheck").unwrap_or(true);
    let size = args.get(4).map(|s| s != "nosize").unwrap_or(true);

    let data = std::fs::read(&file).expect("input");
    let frame =
        ruzstd::encoding::lz4::wrap(&data, level, check, size).unwrap_or_else(|e| panic!("{}", e));
    std::io::stdout().write_all(&frame).expect("write");
}

#[cfg(not(feature = "lz4"))]
fn main() {
    eprintln!("build with --features lz4");
}
