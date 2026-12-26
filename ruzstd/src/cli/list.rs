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
