//! `-l` / `--list`: a port of `FIO_analyzeFrames` and `displayInfo`.
//!
//! The listing is a *header walk*, not a decode: frames are found by magic, each frame header is
//! parsed, the blocks are skipped by length, and the checksum is read when the descriptor says one
//! is there. Nothing is decompressed, which is why the reference can list a frame whose dictionary
//! is not installed.
//!
//! Positions are the thing to get right, so this uses `Seek` on a `File` exactly as the reference
//! uses `fseek`: seeking past the end is allowed, and a later read returns nothing, which is how a
//! skippable frame that declares more bytes than the file holds is *reported* - `seeked to position
//! N, which is beyond file size of M` - rather than refused at the seek.

use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};

use ruzstd::decoding::read_frame_header;

use crate::format::{human_size, size_field_at};

/// `ZSTD_FRAMEHEADERSIZE_MAX`: magic, descriptor, window, dict id and the eight-byte content size.
const HEADER_MAX: usize = 18;
/// `ZSTD_FRAMEHEADERSIZE_MIN(zstd)`: below this there is not enough for a magic and a descriptor.
const HEADER_MIN: usize = 6;
const ZSTD_MAGIC: u32 = 0xfd2f_b528;
const SKIPPABLE_MASK: u32 = 0xffff_fff0;
const SKIPPABLE_START: u32 = 0x184d_2a50;

#[derive(Default)]
pub struct FileInfo {
    decompressed_size: u64,
    compressed_size: u64,
    window_size: u64,
    num_actual_frames: u32,
    num_skippable_frames: u32,
    decomp_unavailable: bool,
    uses_check: bool,
    checksum: [u8; 4],
    dict_id: u32,
}

/// `InfoError`, minus the C habit of folding "which error" into an `int`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InfoError {
    Success,
    FrameError,
    NotZstd,
    Truncated,
}

/// `FIO_analyzeFrames`. The messages are the reference's, trailing spaces included, and they go to
/// standard error because `ERROR_IF` uses `DISPLAYLEVEL(1, ...)`.
fn analyze(info: &mut FileInfo, file: &mut File) -> InfoError {
    loop {
        let mut header = [0u8; HEADER_MAX];
        let num_read = read_upto(file, &mut header);
        if num_read < HEADER_MIN {
            if num_read == 0 && info.compressed_size > 0 {
                // Everything so far was a frame, and the position is where the last one ended. If
                // that is the file size the file is complete; if it is past it, a frame's declared
                // length ran off the end and the last successful seek is the evidence.
                let position = file.stream_position().unwrap_or(0);
                if position != info.compressed_size {
                    eprintln!(
                        "Error: seeked to position {position}, which is beyond file size of {}",
                        info.compressed_size
                    );
                    eprintln!(" ");
                    return InfoError::Truncated;
                }
                return InfoError::Success;
            }
            // A short read is only possible at end of file, so the other two branches of the
            // reference's `ERROR_IF` chain collapse into this one.
            // `ERROR_IF` prints the message and then `" \n"`; this one carries no newline of its
            // own, so the space lands at the end of the same line.
            eprintln!("Error: reached end of file with incomplete frame ");
            return InfoError::NotZstd;
        }

        let magic = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        if magic == ZSTD_MAGIC {
            let mut cursor = Cursor::new(&header[..num_read]);
            let (parsed, header_size) = match read_frame_header(&mut cursor) {
                Ok(value) => value,
                Err(_) => {
                    eprintln!("Error: could not decode frame header");
                    eprintln!(" ");
                    return InfoError::FrameError;
                }
            };
            // A header without a content-size field cannot say how large the frame is; the
            // reference carries that as `ZSTD_CONTENTSIZE_UNKNOWN` and shows a blank column.
            let fcs_len = parsed.descriptor.frame_content_size_bytes().unwrap_or(0);
            if fcs_len == 0 {
                info.decomp_unavailable = true;
            } else {
                info.decompressed_size += parsed.frame_content_size();
            }
            let dict_id = parsed.dictionary_id().unwrap_or(0);
            if info.dict_id != 0 && info.dict_id != dict_id {
                println!("WARNING: File contains multiple frames with different dictionary IDs. Showing dictID 0 instead");
                info.dict_id = 0;
            } else {
                info.dict_id = dict_id;
            }
            info.window_size = parsed.window_size().unwrap_or(0);

            // Move to the end of the header, then skip the blocks by their declared lengths.
            if seek_cur(file, i64::from(header_size) - num_read as i64).is_err() {
                eprintln!("Error: could not move to end of frame header");
                eprintln!(" ");
                return InfoError::FrameError;
            }
            let mut last_block = false;
            while !last_block {
                let mut block = [0u8; 3];
                if file.read_exact(&mut block).is_err() {
                    eprintln!("Error while reading block header");
                    eprintln!(" ");
                    return InfoError::FrameError;
                }
                let block_header = u32::from_le_bytes([block[0], block[1], block[2], 0]);
                let block_type = (block_header >> 1) & 3;
                if block_type == 3 {
                    eprintln!("Error: unsupported block type");
                    eprintln!(" ");
                    return InfoError::FrameError;
                }
                let is_rle = block_type == 1;
                let block_size = if is_rle {
                    1
                } else {
                    i64::from(block_header >> 3)
                };
                last_block = block_header & 1 == 1;
                if seek_cur(file, block_size).is_err() {
                    eprintln!("Error: could not skip to end of block");
                    eprintln!(" ");
                    return InfoError::FrameError;
                }
            }

            // The descriptor says whether a checksum follows the last block.
            if parsed.descriptor.content_checksum_flag() {
                info.uses_check = true;
                if file.read_exact(&mut info.checksum).is_err() {
                    eprintln!("Error: could not read checksum");
                    eprintln!(" ");
                    return InfoError::FrameError;
                }
            }
            info.num_actual_frames += 1;
        } else if magic & SKIPPABLE_MASK == SKIPPABLE_START {
            // The generic minimum-header check lets six and seven bytes through, and a skippable
            // header needs eight: that is the case this branch exists to report.
            if num_read < 8 {
                eprintln!("Error: reached end of file with incomplete skippable frame ");
                return InfoError::Truncated;
            }
            let frame_size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
            let seek = 8 + i64::from(frame_size) - num_read as i64;
            if seek_cur(file, seek).is_err() {
                eprintln!("Error: could not find end of skippable frame");
                eprintln!(" ");
                return InfoError::FrameError;
            }
            info.num_skippable_frames += 1;
        } else {
            // Unknown content ends the walk without a word here; `list_file` prints the sentence.
            return InfoError::NotZstd;
        }
    }
}

/// Read as much as the input holds, up to `buf`. A short read is not an error: it is the signal
/// that the file ended.
fn read_upto(file: &mut File, buf: &mut [u8]) -> usize {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => break,
        }
    }
    filled
}

fn seek_cur(file: &mut File, offset: i64) -> std::io::Result<()> {
    file.seek(SeekFrom::Current(offset)).map(|_| ())
}

/// `displayInfo`: the one-line row, or the block a `-v` run gets instead.
fn display(info: &FileInfo, name: &str, display_level: i16) {
    let ratio = if info.compressed_size == 0 {
        0.0
    } else {
        info.decompressed_size as f64 / info.compressed_size as f64
    };
    let check = if info.uses_check { "XXH64" } else { "None" };
    // `util.c` stops scaling above display level 3, which is `-vv`.
    let verbose_sizes = display_level > 3;

    if display_level <= 2 {
        let frames = info.num_actual_frames + info.num_skippable_frames;
        let compressed = size_field_at(info.compressed_size, verbose_sizes, 6);
        if info.decomp_unavailable {
            // The uncompressed column is left as blanks rather than filled with a zero.
            println!(
                "{frames:>6}  {:>5}  {compressed}                       {check:>5}  {name}",
                info.num_skippable_frames
            );
        } else {
            let decompressed = size_field_at(info.decompressed_size, verbose_sizes, 8);
            println!(
                "{frames:>6}  {:>5}  {compressed}  {decompressed}  {ratio:>5.3}  {check:>5}  {name}",
                info.num_skippable_frames
            );
        }
        return;
    }

    let scaled = |size: u64| {
        let human = human_size(size, verbose_sizes);
        format!(
            "{:.precision$}{}",
            human.value,
            human.suffix,
            precision = human.precision
        )
    };
    println!("{name} ");
    println!("# Zstandard Frames: {}", info.num_actual_frames);
    if info.num_skippable_frames > 0 {
        println!("# Skippable Frames: {}", info.num_skippable_frames);
    }
    println!("DictID: {}", info.dict_id);
    println!(
        "Window Size: {} ({} B)",
        scaled(info.window_size),
        info.window_size
    );
    println!(
        "Compressed Size: {} ({} B)",
        scaled(info.compressed_size),
        info.compressed_size
    );
    if !info.decomp_unavailable {
        println!(
            "Decompressed Size: {} ({} B)",
            scaled(info.decompressed_size),
            info.decompressed_size
        );
        println!("Ratio: {ratio:.4}");
    }
    if info.uses_check && info.num_actual_frames == 1 {
        // The checksum is stored little-endian and printed big-endian, as `zstd -l` prints it.
        println!(
            "Check: {check} {:02x}{:02x}{:02x}{:02x}",
            info.checksum[3], info.checksum[2], info.checksum[1], info.checksum[0]
        );
    } else {
        println!("Check: {check}");
    }
    println!();
}

/// One file: open, analyze, and either display it or print the sentence that says why not.
fn list_file(total: &mut FileInfo, name: &str, display_level: i16) -> bool {
    let mut info = FileInfo::default();
    let mut file = match File::open(name) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("Error: could not open source file {name}");
            eprintln!(" ");
            let _ = error;
            if display_level > 2 {
                println!();
            }
            return false;
        }
    };
    let metadata = match file.metadata() {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => {
            eprintln!("Error : {name} is not a file");
            eprintln!(" ");
            return false;
        }
    };
    info.compressed_size = metadata.len();

    let status = analyze(&mut info, &mut file);
    match status {
        InfoError::FrameError => {
            // The parse failed but the counts up to that point are still worth showing.
            eprintln!("Error while parsing \"{name}\" ");
        }
        InfoError::NotZstd => {
            println!("File \"{name}\" not compressed by zstd ");
            if display_level > 2 {
                println!();
            }
            return false;
        }
        InfoError::Truncated => {
            println!("File \"{name}\" is truncated ");
            if display_level > 2 {
                println!();
            }
            return false;
        }
        InfoError::Success => {}
    }

    display(&info, name, display_level);
    total.num_actual_frames += info.num_actual_frames;
    total.num_skippable_frames += info.num_skippable_frames;
    total.compressed_size += info.compressed_size;
    total.decompressed_size += info.decompressed_size;
    total.decomp_unavailable |= info.decomp_unavailable;
    total.uses_check &= info.uses_check;
    status == InfoError::Success
}

/// `FIO_listMultipleFiles`: the column header, one row per file, and the total when several were
/// named. Returns whether every file was fine.
pub fn list_all(names: &[String], display_level: i16) -> bool {
    // A listing seeks, so it cannot be done on a pipe; the reference says so in as many words.
    for name in names {
        if name == "-" {
            eprintln!("zstd: --list does not support reading from standard input");
            return false;
        }
    }
    if names.is_empty() {
        eprintln!("zstd: --list does not support reading from standard input ");
        eprintln!("No files given ");
        return false;
    }

    if display_level <= 2 {
        println!("Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename");
    }
    // `total.uses_check` starts true and is ANDed with each file, so it is only true when every
    // frame carried a checksum.
    let mut total = FileInfo {
        uses_check: true,
        ..FileInfo::default()
    };
    let mut error = false;
    for name in names {
        if !list_file(&mut total, name, display_level) {
            error = true;
        }
    }
    if names.len() > 1 && display_level <= 2 {
        let ratio = if total.compressed_size == 0 {
            0.0
        } else {
            total.decompressed_size as f64 / total.compressed_size as f64
        };
        let check = if total.uses_check { "XXH64" } else { "" };
        let compressed = size_field_at(total.compressed_size, false, 6);
        let frames = total.num_actual_frames + total.num_skippable_frames;
        println!("----------------------------------------------------------------- ");
        if total.decomp_unavailable {
            // The uncompressed column is 29 blank columns wide: two separators, the eight-column
            // field, its four-column unit and two more separators, as `%8.*f%4s  ` would occupy.
            println!(
                "{frames:>6}  {:>5}  {compressed}                       {check:>5}  {} files",
                total.num_skippable_frames,
                names.len()
            );
        } else {
            let decompressed = size_field_at(total.decompressed_size, false, 8);
            println!(
                "{frames:>6}  {:>5}  {compressed}  {decompressed}  {ratio:>5.3}  {check:>5}  {} files",
                total.num_skippable_frames,
                names.len()
            );
        }
    }
    !error
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);

    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ruzstd-list-{name}-{}-{}",
                std::process::id(),
                NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    const PROBE_VAR: &str = "RUZSTD_LIST_PROBE";

    fn probe(scenario: &str, dir: &Path) -> (String, String) {
        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .arg("list_probe_child")
            .arg("--ignored")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .current_dir(dir)
            .env(PROBE_VAR, scenario)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let out_reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let err_reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                panic!("list probe {:?} did not finish within 10s", scenario);
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let stdout = String::from_utf8(out_reader.join().unwrap()).unwrap();
        let stderr = String::from_utf8(err_reader.join().unwrap()).unwrap();
        assert!(
            status.success(),
            "probe {:?} failed\nstdout:\n{}\nstderr:\n{}",
            scenario,
            stdout,
            stderr
        );
        let begin = stdout.find("@@BEGIN@@\n").expect("probe begin marker");
        let start = begin + "@@BEGIN@@\n".len();
        let end = stdout[start..].find("@@END@@").expect("probe end marker") + start;
        (stdout[start..end].to_string(), stderr)
    }

    const MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

    fn block_header(size: usize, block_type: u8, last: bool) -> [u8; 3] {
        let value = ((size as u32) << 3) | (u32::from(block_type) << 1) | u32::from(last);
        let bytes = value.to_le_bytes();
        [bytes[0], bytes[1], bytes[2]]
    }

    fn raw_frame(payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() <= 255);
        let mut frame = MAGIC.to_vec();
        frame.extend_from_slice(&[0x20, payload.len() as u8]);
        frame.extend_from_slice(&block_header(payload.len(), 0, true));
        frame.extend_from_slice(payload);
        frame
    }

    fn checksum_frame(payload: &[u8], checksum: [u8; 4]) -> Vec<u8> {
        let mut frame = MAGIC.to_vec();
        frame.extend_from_slice(&[0x24, payload.len() as u8]);
        frame.extend_from_slice(&block_header(payload.len(), 0, true));
        frame.extend_from_slice(payload);
        frame.extend_from_slice(&checksum);
        frame
    }

    fn multi_block_frame() -> Vec<u8> {
        let mut frame = MAGIC.to_vec();
        frame.extend_from_slice(&[0x20, 3]);
        frame.extend_from_slice(&block_header(2, 0, false));
        frame.extend_from_slice(b"AB");
        frame.extend_from_slice(&block_header(1, 0, true));
        frame.push(b'C');
        frame
    }

    fn rle_frame() -> Vec<u8> {
        let mut frame = MAGIC.to_vec();
        frame.extend_from_slice(&[0x20, 100]);
        frame.extend_from_slice(&block_header(100, 1, true));
        frame.push(b'Z');
        frame
    }

    fn no_size_frame(payload: &[u8]) -> Vec<u8> {
        let mut frame = MAGIC.to_vec();
        frame.extend_from_slice(&[0x00, 0x00]);
        frame.extend_from_slice(&block_header(payload.len(), 0, true));
        frame.extend_from_slice(payload);
        frame
    }

    fn dict_frame(dict_id: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = MAGIC.to_vec();
        frame.extend_from_slice(&[0x21, dict_id, payload.len() as u8]);
        frame.extend_from_slice(&block_header(payload.len(), 0, true));
        frame.extend_from_slice(payload);
        frame
    }

    fn skippable(payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x50, 0x2a, 0x4d, 0x18];
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    fn skippable_declared(frame_size: u32, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x50, 0x2a, 0x4d, 0x18];
        frame.extend_from_slice(&frame_size.to_le_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    fn status_name(status: InfoError) -> &'static str {
        match status {
            InfoError::Success => "Success",
            InfoError::FrameError => "FrameError",
            InfoError::NotZstd => "NotZstd",
            InfoError::Truncated => "Truncated",
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Test fixture builder mirrors FileInfo's nine fields in declaration order at each assertion."
    )]
    fn file_info(
        actual: u32,
        skips: u32,
        compressed: u64,
        decompressed: u64,
        decomp_unavailable: bool,
        uses_check: bool,
        checksum: [u8; 4],
        dict_id: u32,
        window_size: u64,
    ) -> FileInfo {
        FileInfo {
            decompressed_size: decompressed,
            compressed_size: compressed,
            window_size,
            num_actual_frames: actual,
            num_skippable_frames: skips,
            decomp_unavailable,
            uses_check,
            checksum,
            dict_id,
        }
    }

    #[test]
    #[ignore]
    fn list_probe_child() {
        let scenario = match std::env::var(PROBE_VAR) {
            Ok(value) => value,
            Err(_) => return,
        };
        println!("@@BEGIN@@");
        match scenario.as_str() {
            "analyze_success" => {
                let run = |name: &str, bytes: &[u8]| {
                    fs::write(name, bytes).unwrap();
                    let mut file = File::open(name).unwrap();
                    let mut info = FileInfo {
                        compressed_size: file.metadata().unwrap().len(),
                        ..FileInfo::default()
                    };
                    let status = analyze(&mut info, &mut file);
                    println!(
                        "{name} {} actual={} skip={} compressed={} decompressed={} unavailable={} uses_check={} checksum={:02x?} dict={} window={}",
                        status_name(status),
                        info.num_actual_frames,
                        info.num_skippable_frames,
                        info.compressed_size,
                        info.decompressed_size,
                        info.decomp_unavailable,
                        info.uses_check,
                        info.checksum,
                        info.dict_id,
                        info.window_size
                    );
                };
                run("raw", &raw_frame(b"ABCD"));
                run(
                    "checksum",
                    &checksum_frame(b"ABCD", [0xde, 0xad, 0xbe, 0xef]),
                );
                run("multiblock", &multi_block_frame());
                run("rle", &rle_frame());
                run("nosize", &no_size_frame(b"AB"));
                run("two", &[raw_frame(b"AB"), raw_frame(b"CDE")].concat());
                run(
                    "dict_same",
                    &[dict_frame(7, b"A"), dict_frame(7, b"BB")].concat(),
                );
                run(
                    "dict_diff",
                    &[dict_frame(7, b"A"), dict_frame(9, b"BB")].concat(),
                );
                run(
                    "dict_zero_then",
                    &[raw_frame(b"A"), dict_frame(7, b"BB")].concat(),
                );
                run(
                    "skip_ten_and_frame",
                    &[skippable(&[b'x'; 10]), raw_frame(b"ABCD")].concat(),
                );
                run(
                    "skip_short_and_frame",
                    &[skippable_declared(2, &[b'x'; 2]), raw_frame(b"ABCD")].concat(),
                );
                run(
                    "skip_long_and_frame",
                    &[skippable(&[b'x'; 20]), raw_frame(b"AB")].concat(),
                );
                run("skip_zero", &[0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0]);
            }
            "analyze_errors" => {
                let run = |name: &str, bytes: &[u8]| {
                    fs::write(name, bytes).unwrap();
                    let mut file = File::open(name).unwrap();
                    let mut info = FileInfo {
                        compressed_size: file.metadata().unwrap().len(),
                        ..FileInfo::default()
                    };
                    let status = analyze(&mut info, &mut file);
                    println!(
                        "{name} {} actual={} skip={} compressed={} decompressed={} unavailable={} uses_check={} checksum={:02x?} dict={} window={}",
                        status_name(status),
                        info.num_actual_frames,
                        info.num_skippable_frames,
                        info.compressed_size,
                        info.decompressed_size,
                        info.decomp_unavailable,
                        info.uses_check,
                        info.checksum,
                        info.dict_id,
                        info.window_size
                    );
                };
                run("incomplete5", &[0x28, 0xb5, 0x2f, 0xfd, 0]);
                run("empty", &[]);
                run("skip_seven", &[0x50, 0x2a, 0x4d, 0x18, 0, 0, 0]);
                run("six_byte_header", &[0x28, 0xb5, 0x2f, 0xfd, 0x20, 4]);
                let mut bad_header = MAGIC.to_vec();
                bad_header.extend_from_slice(&[0xff; 14]);
                run("bad_header", &bad_header);
                run(
                    "unsupported",
                    &[0x28, 0xb5, 0x2f, 0xfd, 0x20, 4, 0x0f, 0, 0],
                );
                let mut checksum_short = checksum_frame(b"ABCD", [1, 2, 3, 4]);
                checksum_short.truncate(checksum_short.len() - 1);
                run("checksum_short", &checksum_short);
                run("oversized", &[0x28, 0xb5, 0x2f, 0xfd, 0x20, 4, 0x21, 0, 0]);
                run("skip_beyond", &skippable_declared(9, b"x"));
                let mut garbage = raw_frame(b"A");
                garbage.extend_from_slice(&[0u8; 18]);
                run("garbage", &garbage);
                let mut near_miss = vec![0x28, 0, 0, 0];
                near_miss.extend_from_slice(&[0u8; 14]);
                run("near_miss", &near_miss);
            }
            "display_cases" => {
                println!("== typical ==");
                display(
                    &file_info(2, 1, 1024, 2048, false, true, [1, 2, 3, 4], 0, 4096),
                    "f.zst",
                    2,
                );
                println!("== unavailable ==");
                display(
                    &file_info(1, 0, 1024, 0, true, false, [0; 4], 0, 0),
                    "u.zst",
                    2,
                );
                println!("== zero ==");
                display(
                    &file_info(0, 0, 0, 0, false, false, [0; 4], 0, 0),
                    "z.zst",
                    2,
                );
                println!("== ratio ==");
                display(
                    &file_info(1, 0, 40, 100, false, false, [0; 4], 0, 0),
                    "r.zst",
                    2,
                );
                println!("== verbose3 ==");
                display(
                    &file_info(
                        1,
                        0,
                        2048,
                        4096,
                        false,
                        true,
                        [0x78, 0x56, 0x34, 0x12],
                        7,
                        1024,
                    ),
                    "f.zst",
                    3,
                );
                println!("== verbose4 ==");
                display(
                    &file_info(2, 2, 2048, 4096, false, true, [1, 2, 3, 4], 0, 1024),
                    "v.zst",
                    4,
                );
                println!("== verbose4 absent ==");
                display(
                    &file_info(0, 0, 0, 0, true, false, [0; 4], 0, 0),
                    "n.zst",
                    4,
                );
                println!("== verbose4 unchecked ==");
                display(
                    &file_info(1, 0, 10, 20, false, false, [9, 8, 7, 6], 0, 10),
                    "q.zst",
                    4,
                );
            }
            "list_single_level2" => {
                fs::write("one.zst", raw_frame(b"ABCD")).unwrap();
                let names = vec!["one.zst".to_string()];
                let ok = list_all(&names, 2);
                println!("RET:{ok}");
            }
            "list_multi_all_checked" => {
                fs::write("a.zst", checksum_frame(b"AB", [1, 2, 3, 4])).unwrap();
                fs::write("b.zst", checksum_frame(b"CDE", [5, 6, 7, 8])).unwrap();
                let names = vec!["a.zst".to_string(), "b.zst".to_string()];
                let ok = list_all(&names, 2);
                println!("RET:{ok}");
            }
            "list_multi_mixed" => {
                fs::write("c.zst", [raw_frame(b"A"), skippable(&[b'x'; 10])].concat()).unwrap();
                fs::write(
                    "d.zst",
                    [checksum_frame(b"BB", [5, 6, 7, 8]), skippable(&[b'y'; 2])].concat(),
                )
                .unwrap();
                let names = vec!["c.zst".to_string(), "d.zst".to_string()];
                let ok = list_all(&names, 2);
                println!("RET:{ok}");
            }
            "list_multi_no_decomp_mix" => {
                fs::write("f.zst", no_size_frame(b"AB")).unwrap();
                fs::write("g.zst", raw_frame(b"CD")).unwrap();
                let names = vec!["f.zst".to_string(), "g.zst".to_string()];
                let ok = list_all(&names, 2);
                println!("RET:{ok}");
            }
            "list_multi_one_error" => {
                fs::write("ok.zst", raw_frame(b"ABCD")).unwrap();
                fs::write("bad.txt", [0u8; 18]).unwrap();
                let names = vec!["ok.zst".to_string(), "bad.txt".to_string()];
                let ok = list_all(&names, 2);
                println!("RET:{ok}");
            }
            "list_multi_zero_total" => {
                fs::write("z1.txt", [0u8; 18]).unwrap();
                fs::write("z2.txt", [0u8; 18]).unwrap();
                let names = vec!["z1.txt".to_string(), "z2.txt".to_string()];
                let ok = list_all(&names, 2);
                println!("RET:{ok}");
            }
            "list_level3_multi" => {
                fs::write("a.zst", raw_frame(b"ABCD")).unwrap();
                fs::write("b.zst", raw_frame(b"EF")).unwrap();
                let names = vec!["a.zst".to_string(), "b.zst".to_string()];
                let ok = list_all(&names, 3);
                println!("RET:{ok}");
            }
            "list_empty_and_stdin" => {
                fs::write("a.zst", raw_frame(b"ABCD")).unwrap();
                println!("--empty--");
                let ok = list_all(&[], 2);
                println!("RET:{ok}");
                println!("--stdin--");
                let ok = list_all(&["-".to_string()], 2);
                println!("RET:{ok}");
                println!("--mixed--");
                let ok = list_all(&["a.zst".to_string(), "-".to_string()], 2);
                println!("RET:{ok}");
            }
            "list_missing_2" | "list_missing_3" => {
                let level = if scenario.ends_with('3') { 3 } else { 2 };
                let mut total = FileInfo::default();
                let ok = list_file(&mut total, "missing.zst", level);
                println!("RET:{ok}");
            }
            "list_dir" => {
                fs::create_dir_all("subdir").unwrap();
                let mut total = FileInfo::default();
                let ok = list_file(&mut total, "subdir", 2);
                println!("RET:{ok}");
            }
            "list_notzstd_2" | "list_notzstd_3" => {
                let level = if scenario.ends_with('3') { 3 } else { 2 };
                fs::write("plain.txt", [0u8; 18]).unwrap();
                let mut total = FileInfo::default();
                let ok = list_file(&mut total, "plain.txt", level);
                println!("RET:{ok}");
            }
            "list_truncated_2" | "list_truncated_3" => {
                let level = if scenario.ends_with('3') { 3 } else { 2 };
                fs::write("short.zst", [0x50, 0x2a, 0x4d, 0x18, 0, 0, 0]).unwrap();
                let mut total = FileInfo::default();
                let ok = list_file(&mut total, "short.zst", level);
                println!("RET:{ok}");
            }
            "list_frame_error" => {
                fs::write("bad.zst", [0x28, 0xb5, 0x2f, 0xfd, 0x20, 4, 0x0f, 0, 0]).unwrap();
                let mut total = FileInfo::default();
                let ok = list_file(&mut total, "bad.zst", 2);
                println!("RET:{ok}");
            }
            other => panic!("unknown list probe scenario {:?}", other),
        }
        println!("@@END@@");
    }

    #[test]
    fn analyze_marks_the_fields_and_counts_of_each_frame_shape() {
        let scratch = Scratch::new("analyze-success");
        let (stdout, stderr) = probe("analyze_success", &scratch.path);
        assert_eq!("", stderr);
        assert_eq!(EXPECTED_ANALYZE_SUCCESS, stdout);
    }

    #[test]
    fn analyze_reports_each_refusal_and_the_boundary_truncations() {
        let scratch = Scratch::new("analyze-errors");
        let (stdout, stderr) = probe("analyze_errors", &scratch.path);
        assert_eq!(EXPECTED_ANALYZE_ERRORS_STDOUT, stdout);
        assert_eq!(EXPECTED_ANALYZE_ERRORS_STDERR, stderr);
    }

    #[test]
    fn display_rows_and_verbose_blocks_are_golden_strings() {
        let scratch = Scratch::new("display");
        let (stdout, stderr) = probe("display_cases", &scratch.path);
        assert_eq!("", stderr);
        assert_eq!(EXPECTED_DISPLAY, stdout);
    }

    #[test]
    fn listing_a_single_file_is_a_golden_table_row() {
        let scratch = Scratch::new("single");
        let (stdout, stderr) = probe("list_single_level2", &scratch.path);
        assert_eq!("", stderr);
        assert_eq!(EXPECTED_SINGLE_LEVEL2, stdout);
    }

    #[test]
    fn listing_several_files_prints_the_golden_total_lines() {
        let scratch = Scratch::new("multi");
        let (stdout, stderr) = probe("list_multi_all_checked", &scratch.path);
        assert_eq!("", stderr);
        assert_eq!(EXPECTED_MULTI_ALL_CHECKED, stdout);

        let (stdout, stderr) = probe("list_multi_mixed", &scratch.path);
        assert_eq!("", stderr);
        assert_eq!(EXPECTED_MULTI_MIXED, stdout);

        let (stdout, stderr) = probe("list_multi_no_decomp_mix", &scratch.path);
        assert_eq!("", stderr);
        assert_eq!(EXPECTED_MULTI_NO_DECOMP_MIX, stdout);

        let (stdout, stderr) = probe("list_multi_one_error", &scratch.path);
        assert_eq!("", stderr);
        assert_eq!(EXPECTED_MULTI_ONE_ERROR, stdout);

        let (stdout, stderr) = probe("list_multi_zero_total", &scratch.path);
        assert_eq!("", stderr);
        assert_eq!(EXPECTED_MULTI_ZERO_TOTAL, stdout);
    }

    #[test]
    fn listing_at_verbose_level_prints_blocks_without_the_table_or_total() {
        let scratch = Scratch::new("verbose-list");
        let (stdout, stderr) = probe("list_level3_multi", &scratch.path);
        assert_eq!("", stderr);
        assert_eq!(EXPECTED_LEVEL3_MULTI, stdout);
    }

    #[test]
    fn list_all_refuses_stdin_and_empty_name_lists() {
        let scratch = Scratch::new("empty-stdin");
        let (stdout, stderr) = probe("list_empty_and_stdin", &scratch.path);
        assert_eq!(EXPECTED_EMPTY_AND_STDIN_STDOUT, stdout);
        assert_eq!(EXPECTED_EMPTY_AND_STDIN_STDERR, stderr);
    }

    #[test]
    fn list_file_reports_open_metadata_and_parse_failures_exactly() {
        let scratch = Scratch::new("file-errors");
        for (scenario, expected_stdout, expected_stderr) in [
            ("list_missing_2", "RET:false\n", EXPECTED_MISSING_STDERR),
            ("list_missing_3", "\nRET:false\n", EXPECTED_MISSING_STDERR),
            ("list_dir", "RET:false\n", EXPECTED_DIR_STDERR),
            (
                "list_notzstd_2",
                "File \"plain.txt\" not compressed by zstd \nRET:false\n",
                "",
            ),
            (
                "list_notzstd_3",
                "File \"plain.txt\" not compressed by zstd \n\nRET:false\n",
                "",
            ),
            (
                "list_truncated_2",
                "File \"short.zst\" is truncated \nRET:false\n",
                EXPECTED_TRUNCATED_STDERR,
            ),
            (
                "list_truncated_3",
                "File \"short.zst\" is truncated \n\nRET:false\n",
                EXPECTED_TRUNCATED_STDERR,
            ),
            (
                "list_frame_error",
                EXPECTED_FRAME_ERROR_STDOUT,
                EXPECTED_FRAME_ERROR_STDERR,
            ),
        ] {
            let (stdout, stderr) = probe(scenario, &scratch.path);
            assert_eq!(expected_stdout, stdout, "stdout for {}", scenario);
            assert_eq!(expected_stderr, stderr, "stderr for {}", scenario);
        }
    }

    const EXPECTED_ANALYZE_SUCCESS: &str = "raw Success actual=1 skip=0 compressed=13 decompressed=4 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=4\nchecksum Success actual=1 skip=0 compressed=17 decompressed=4 unavailable=false uses_check=true checksum=[de, ad, be, ef] dict=0 window=4\nmultiblock Success actual=1 skip=0 compressed=15 decompressed=3 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=3\nrle Success actual=1 skip=0 compressed=10 decompressed=100 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=100\nnosize Success actual=1 skip=0 compressed=11 decompressed=0 unavailable=true uses_check=false checksum=[00, 00, 00, 00] dict=0 window=1024\ntwo Success actual=2 skip=0 compressed=23 decompressed=5 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=3\ndict_same Success actual=2 skip=0 compressed=23 decompressed=3 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=7 window=2\nWARNING: File contains multiple frames with different dictionary IDs. Showing dictID 0 instead\ndict_diff Success actual=2 skip=0 compressed=23 decompressed=3 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=2\ndict_zero_then Success actual=2 skip=0 compressed=22 decompressed=3 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=7 window=2\nskip_ten_and_frame Success actual=1 skip=1 compressed=31 decompressed=4 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=4\nskip_short_and_frame Success actual=1 skip=1 compressed=23 decompressed=4 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=4\nskip_long_and_frame Success actual=1 skip=1 compressed=39 decompressed=2 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=2\nskip_zero Success actual=0 skip=1 compressed=8 decompressed=0 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=0\n";
    const EXPECTED_ANALYZE_ERRORS_STDOUT: &str = "incomplete5 NotZstd actual=0 skip=0 compressed=5 decompressed=0 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=0\nempty NotZstd actual=0 skip=0 compressed=0 decompressed=0 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=0\nskip_seven Truncated actual=0 skip=0 compressed=7 decompressed=0 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=0\nsix_byte_header FrameError actual=0 skip=0 compressed=6 decompressed=4 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=4\nbad_header FrameError actual=0 skip=0 compressed=18 decompressed=0 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=0\nunsupported FrameError actual=0 skip=0 compressed=9 decompressed=4 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=4\nchecksum_short FrameError actual=0 skip=0 compressed=16 decompressed=4 unavailable=false uses_check=true checksum=[01, 02, 03, 00] dict=0 window=4\noversized Truncated actual=1 skip=0 compressed=9 decompressed=4 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=4\nskip_beyond Truncated actual=0 skip=1 compressed=9 decompressed=0 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=0\ngarbage NotZstd actual=1 skip=0 compressed=28 decompressed=1 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=1\nnear_miss NotZstd actual=0 skip=0 compressed=18 decompressed=0 unavailable=false uses_check=false checksum=[00, 00, 00, 00] dict=0 window=0\n";
    const EXPECTED_ANALYZE_ERRORS_STDERR: &str = "Error: reached end of file with incomplete frame \nError: reached end of file with incomplete frame \nError: reached end of file with incomplete skippable frame \nError while reading block header\n \nError: could not decode frame header\n \nError: unsupported block type\n \nError: could not read checksum\n \nError: seeked to position 13, which is beyond file size of 9\n \nError: seeked to position 17, which is beyond file size of 9\n \n";
    const EXPECTED_DISPLAY: &str = "== typical ==\n     3      1   1.000 KiB      2.00 KiB  2.000  XXH64  f.zst\n== unavailable ==\n     1      0   1.000 KiB                        None  u.zst\n== zero ==\n     0      0       0   B         0   B  0.000   None  z.zst\n== ratio ==\n     1      0      40   B       100   B  2.500   None  r.zst\n== verbose3 ==\nf.zst \n# Zstandard Frames: 1\nDictID: 7\nWindow Size: 1.000 KiB (1024 B)\nCompressed Size: 2.00 KiB (2048 B)\nDecompressed Size: 4.00 KiB (4096 B)\nRatio: 2.0000\nCheck: XXH64 12345678\n\n== verbose4 ==\nv.zst \n# Zstandard Frames: 2\n# Skippable Frames: 2\nDictID: 0\nWindow Size: 1024 B (1024 B)\nCompressed Size: 2048 B (2048 B)\nDecompressed Size: 4096 B (4096 B)\nRatio: 2.0000\nCheck: XXH64\n\n== verbose4 absent ==\nn.zst \n# Zstandard Frames: 0\nDictID: 0\nWindow Size: 0 B (0 B)\nCompressed Size: 0 B (0 B)\nCheck: None\n\n== verbose4 unchecked ==\nq.zst \n# Zstandard Frames: 1\nDictID: 0\nWindow Size: 10 B (10 B)\nCompressed Size: 10 B (10 B)\nDecompressed Size: 20 B (20 B)\nRatio: 2.0000\nCheck: None\n\n";
    const EXPECTED_SINGLE_LEVEL2: &str = "Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename\n     1      0      13   B         4   B  0.308   None  one.zst\nRET:true\n";
    const EXPECTED_MULTI_ALL_CHECKED: &str = "Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename\n     1      0      15   B         2   B  0.133  XXH64  a.zst\n     1      0      16   B         3   B  0.188  XXH64  b.zst\n----------------------------------------------------------------- \n     2      0      31   B         5   B  0.161  XXH64  2 files\nRET:true\n";
    const EXPECTED_MULTI_MIXED: &str = "Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename\n     2      1      28   B         1   B  0.036   None  c.zst\n     2      1      25   B         2   B  0.080  XXH64  d.zst\n----------------------------------------------------------------- \n     4      2      53   B         3   B  0.057         2 files\nRET:true\n";
    const EXPECTED_MULTI_NO_DECOMP_MIX: &str = "Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename\n     1      0      11   B                        None  f.zst\n     1      0      11   B         2   B  0.182   None  g.zst\n----------------------------------------------------------------- \n     2      0      22   B                              2 files\nRET:true\n";
    const EXPECTED_MULTI_ONE_ERROR: &str = "Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename\n     1      0      13   B         4   B  0.308   None  ok.zst\nFile \"bad.txt\" not compressed by zstd \n----------------------------------------------------------------- \n     1      0      13   B         4   B  0.308         2 files\nRET:false\n";
    const EXPECTED_MULTI_ZERO_TOTAL: &str = "Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename\nFile \"z1.txt\" not compressed by zstd \nFile \"z2.txt\" not compressed by zstd \n----------------------------------------------------------------- \n     0      0       0   B         0   B  0.000  XXH64  2 files\nRET:false\n";
    const EXPECTED_LEVEL3_MULTI: &str = "a.zst \n# Zstandard Frames: 1\nDictID: 0\nWindow Size: 4 B (4 B)\nCompressed Size: 13 B (13 B)\nDecompressed Size: 4 B (4 B)\nRatio: 0.3077\nCheck: None\n\nb.zst \n# Zstandard Frames: 1\nDictID: 0\nWindow Size: 2 B (2 B)\nCompressed Size: 11 B (11 B)\nDecompressed Size: 2 B (2 B)\nRatio: 0.1818\nCheck: None\n\nRET:true\n";
    const EXPECTED_EMPTY_AND_STDIN_STDOUT: &str =
        "--empty--\nRET:false\n--stdin--\nRET:false\n--mixed--\nRET:false\n";
    const EXPECTED_EMPTY_AND_STDIN_STDERR: &str = "zstd: --list does not support reading from standard input \nNo files given \nzstd: --list does not support reading from standard input\nzstd: --list does not support reading from standard input\n";
    const EXPECTED_MISSING_STDERR: &str = "Error: could not open source file missing.zst\n \n";
    const EXPECTED_DIR_STDERR: &str = "Error : subdir is not a file\n \n";
    const EXPECTED_TRUNCATED_STDERR: &str =
        "Error: reached end of file with incomplete skippable frame \n";
    const EXPECTED_FRAME_ERROR_STDOUT: &str =
        "     0      0       9   B         4   B  0.444   None  bad.zst\nRET:false\n";
    const EXPECTED_FRAME_ERROR_STDERR: &str =
        "Error: unsupported block type\n \nError while parsing \"bad.zst\" \n";
}
