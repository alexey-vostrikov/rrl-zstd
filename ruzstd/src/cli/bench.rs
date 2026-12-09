//! `-b`: the benchmark mode of `programs/benchzstd.c`.
//!
//! The reference loads every named file into one buffer, cuts that buffer into independent chunks,
//! and times the compression of every chunk followed by the decompression of every resulting frame.
//! `-d -b` skips the compression half: the input is already frames, one chunk per file, and the
//! decoded size of each file comes from its frame headers rather than from a decode.
//!
//! The shape that matters to a script is the outcome, not the speed: the exit code, the exact
//! `Error 30`/`Error 32` sentences, and the fact that a multi-file decode-only run never writes
//! past the sum of the decoded sizes. The timings themselves are this build's own.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ruzstd::decoding::read_frame_header;
use ruzstd::decoding::FrameDecoder;
use ruzstd::encoding::{CompressionLevel, FrameCompressor};

use crate::args::Options;

/// `MB_UNIT` (`benchzstd.c`): decimal megabytes, as the reference prints them.
const MB_UNIT: f64 = 1_000_000.0;
/// `ZSTD_maxCLevel()`: `-e` is clamped to this, exactly as the reference clamps it.
const MAX_CLEVEL: i32 = 22;
/// `ZSTD_MAGICNUMBER` and `ZSTD_MAGIC_SKIPPABLE_START`, little-endian words.
const ZSTD_MAGIC: u32 = 0xfd2f_b528;
const SKIPPABLE_MASK: u32 = 0xffff_fff0;
const SKIPPABLE_START: u32 = 0x184d_2a50;
/// `ZSTD_startingInputLength(ZSTD_f_zstd1)`: below six bytes there is not even a frame prefix.
const FRAME_PREFIX: usize = 6;

/// A failure in the benchmark, in the reference's numbered form.
///
/// The number is printed as `Error <code> : <message> ` at display level 1 and above, and the
/// process answers 1: `BMK_benchCLevels` folds every failed outcome into `return 1`.
#[derive(Debug)]
pub struct BenchError {
    pub code: u32,
    pub message: String,
}

impl BenchError {
    fn new(code: u32, message: &str) -> Self {
        Self {
            code,
            message: message.to_string(),
        }
    }

    /// `RETURN_ERROR(30, ..., "decompression error")`, the sentence `check_zero_output` greps.
    fn decompression() -> Self {
        Self::new(30, "decompression error")
    }
}

/// Run `-b`. `files` is the name list after `-r` expansion.
pub fn run(options: &Options, files: &[PathBuf]) -> Result<(), BenchError> {
    // `-S`: the reference calls `BMK_benchFilesAdvanced` once per name, so each file gets its own
    // header and its own display name. Without it, the whole list is one benchmark set.
    if options.bench_separate && !files.is_empty() {
        for file in files {
            bench_files(options, std::slice::from_ref(file))?;
        }
        return Ok(());
    }
    if files.is_empty() {
        return synthetic(options);
    }
    bench_files(options, files)
}

/// `BMK_benchFilesAdvanced` followed by `BMK_benchCLevels`: load one set, then benchmark the
/// requested level range over it.
fn bench_files(options: &Options, files: &[PathBuf]) -> Result<(), BenchError> {
    let (buffer, file_sizes) = load(files, options)?;
    let display_name = if file_sizes.len() > 1 {
        // `formatString_u(mfName, " %u files", nbFiles)`, leading space included.
        format!(" {} files", file_sizes.len())
    } else {
        files[0]
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| files[0].display().to_string())
    };

    let (start, end) = level_range(options);
    // `displayLevel == 1`: the one-line header the `-q` (level 1) mode prints before the levels.
    if options.display_level() == 1 {
        let chunk_kb = match options.block_size {
            Some(size) => size >> 10,
            None => 0,
        };
        println!(
            "bench 1.6.0 : input {} bytes, {} seconds, {} KB chunks",
            buffer.len(),
            options.bench_seconds,
            chunk_kb
        );
    }

    for level in start..=end {
        bench_one_level(options, &buffer, &file_sizes, &display_name, level)?;
    }
    Ok(())
}

/// The level interval, before the decode-only override.
///
/// `zstdcli.c:1463-1466`: a decode-only run benches level 0 and nothing else; otherwise both ends
/// are clamped to `ZSTD_maxCLevel()`, and `-e` below the starting level means the starting level.
fn level_range(options: &Options) -> (i32, i32) {
    if options.bench_decode_only {
        return (0, 0);
    }
    let start = options.level.number().min(MAX_CLEVEL);
    let mut end = match options.bench_level_last {
        Some(value) => (value as i64).min(i64::from(MAX_CLEVEL)) as i32,
        None => i32::MIN,
    };
    if end < start {
        end = start;
    }
    (start, end)
}

/// `BMK_loadFiles`: read every name into one buffer, keeping the per-file sizes.
///
/// A directory is skipped with a zero size, as the reference's `UTIL_isDirectory` branch does.
fn load(files: &[PathBuf], options: &Options) -> Result<(Vec<u8>, Vec<usize>), BenchError> {
    let mut buffer = Vec::new();
    let mut sizes = Vec::with_capacity(files.len());
    for file in files {
        if file != Path::new("-") && file.is_dir() {
            if options.display_level() >= 2 {
                eprintln!("Ignoring {} directory...       ", file.display());
            }
            sizes.push(0);
            continue;
        }
        let mut bytes = Vec::new();
        if file == Path::new("-") {
            std::io::stdin()
                .read_to_end(&mut bytes)
                .map_err(|_| BenchError::new(11, "invalid read -"))?;
        } else {
            if options.display_level() >= 2 {
                print!("Loading {}...       \r", file.display());
                let _ = std::io::stdout().flush();
            }
            bytes = fs::read(file).map_err(|_| {
                BenchError::new(10, &format!("cannot open file {}", file.display()))
            })?;
        }
        sizes.push(bytes.len());
        buffer.extend_from_slice(&bytes);
    }
    if buffer.is_empty() {
        return Err(BenchError::new(12, "no data to bench"));
    }
    Ok((buffer, sizes))
}

/// One `BMK_benchMemAdvanced` call for one level.
fn bench_one_level(
    options: &Options,
    buffer: &[u8],
    file_sizes: &[usize],
    display_name: &str,
    level: i32,
) -> Result<(), BenchError> {
    if options.bench_decode_only {
        bench_decode_only(options, buffer, file_sizes, display_name)
    } else {
        bench_both(options, buffer, file_sizes, display_name, level)
    }
}

/// The `-d -b` path: one chunk per file, every decoded size taken from the frame headers.
fn bench_decode_only(
    options: &Options,
    buffer: &[u8],
    file_sizes: &[usize],
    display_name: &str,
) -> Result<(), BenchError> {
    let mut decoded_sizes = Vec::with_capacity(file_sizes.len());
    let mut total_decoded: u64 = 0;
    let mut offset = 0usize;
    for &size in file_sizes {
        let source = &buffer[offset..offset + size];
        offset += size;
        let decoded = find_decompressed_size(source)?;
        // Checked before adding and before narrowing to `usize`, exactly as the reference does:
        // `overflow1.zst` alone fits, the second file's size pushes the sum past `U64::MAX`.
        if decoded > (usize::MAX as u64).wrapping_sub(total_decoded) {
            return Err(BenchError::new(
                32,
                "decompressed size is too large for local system",
            ));
        }
        total_decoded += decoded;
        decoded_sizes.push(decoded as usize);
    }

    // `BMK_benchFunction` hands each chunk a destination of exactly its decoded size. A zero-sized
    // frame reaches the reference's decoder with a zero-capacity buffer and fails there; this port
    // reproduces that outcome rather than decoding into a growing vector.
    if decoded_sizes.contains(&0) {
        return Err(BenchError::decompression());
    }

    let mut outputs: Vec<Vec<u8>> = decoded_sizes.iter().map(|&size| vec![0u8; size]).collect();
    let sources: Vec<&[u8]> = {
        let mut offset = 0usize;
        file_sizes
            .iter()
            .map(|&size| {
                let source = &buffer[offset..offset + size];
                offset += size;
                source
            })
            .collect()
    };

    let decode_once = |outputs: &mut [Vec<u8>]| -> Result<(), BenchError> {
        for (source, output) in sources.iter().zip(outputs.iter_mut()) {
            decode_chunk(source, output)?;
        }
        Ok(())
    };
    let ((), decode_seconds) = measure(options.bench_seconds, || decode_once(&mut outputs))?;

    let compressed = buffer.len() as f64;
    let decoded = total_decoded as f64;
    let ratio = decoded / compressed;
    let speed = decoded / decode_seconds / MB_UNIT;
    report(
        options,
        display_name,
        &Measurement {
            level: 0,
            source_size: total_decoded,
            compressed_size: buffer.len() as u64,
            ratio,
            compression_speed: 0.0,
            decompression_speed: speed,
        },
    );
    Ok(())
}

/// The compression-and-decompression path (`BMK_both`).
fn bench_both(
    options: &Options,
    buffer: &[u8],
    file_sizes: &[usize],
    display_name: &str,
    level: i32,
) -> Result<(), BenchError> {
    // `chunkSizeMax`: `-B#` when it is at least 32 bytes, otherwise the whole input. The reference
    // keeps the two meanings of `-B` on one variable, so a smaller value is not an error - it
    // simply does not chunk.
    let chunk_size = match options.block_size {
        Some(size) if size >= 32 => size as usize,
        _ => buffer.len().max(1),
    };
    let chunks = split_chunks(buffer, file_sizes, chunk_size);
    let mut compressed: Vec<Vec<u8>> = chunks.iter().map(|_| Vec::new()).collect();
    let compression_level = CompressionLevel::numeric(level);

    let compress_once = |compressed: &mut [Vec<u8>]| -> Result<u64, BenchError> {
        let mut total = 0u64;
        for (chunk, sink) in chunks.iter().zip(compressed.iter_mut()) {
            sink.clear();
            let mut compressor =
                FrameCompressor::with_source_size(compression_level, chunk.len() as u64);
            compressor.set_source(Cursor::new(*chunk));
            compressor.set_drain(&mut *sink);
            compressor.compress();
            total += sink.len() as u64;
        }
        Ok(total)
    };
    let (compressed_size, compress_seconds) =
        measure(options.bench_seconds, || compress_once(&mut compressed))?;

    let mut decoded: Vec<Vec<u8>> = chunks.iter().map(|chunk| vec![0u8; chunk.len()]).collect();
    let plain_sizes: Vec<usize> = chunks.iter().map(|chunk| chunk.len()).collect();
    let decode_once = |decoded: &mut [Vec<u8>]| -> Result<(), BenchError> {
        for ((source, output), &plain) in compressed
            .iter()
            .zip(decoded.iter_mut())
            .zip(plain_sizes.iter())
        {
            debug_assert_eq!(output.len(), plain);
            decode_chunk(source, output)?;
        }
        Ok(())
    };
    let ((), decode_seconds) = measure(options.bench_seconds, || decode_once(&mut decoded))?;

    let source_size = buffer.len() as f64;
    let ratio = source_size / compressed_size as f64;
    let compression_speed = source_size / compress_seconds / MB_UNIT;
    let decompression_speed = source_size / decode_seconds / MB_UNIT;
    report(
        options,
        display_name,
        &Measurement {
            level,
            source_size: buffer.len() as u64,
            compressed_size,
            ratio,
            compression_speed,
            decompression_speed,
        },
    );
    Ok(())
}

/// Cut the loaded set into independent chunks. Without `-B#` a file is one chunk, which is what
/// makes a frame spanning a file's length decode as one unit.
fn split_chunks<'a>(buffer: &'a [u8], file_sizes: &[usize], chunk_size: usize) -> Vec<&'a [u8]> {
    let mut chunks = Vec::new();
    let mut offset = 0usize;
    for &size in file_sizes {
        let mut remaining = size;
        while remaining > 0 {
            let take = remaining.min(chunk_size);
            chunks.push(&buffer[offset..offset + take]);
            offset += take;
            remaining -= take;
        }
    }
    chunks
}

/// `ZSTD_findDecompressedSize`: walk the frame headers and sum the declared content sizes,
/// including the zero a skippable frame contributes.
///
/// Returns the reference's two error shapes: the size cannot be known at all, or the walk itself
/// failed. The numeric overflow inside one file is the second - the same place the reference
/// answers `ZSTD_CONTENTSIZE_ERROR`.
fn find_decompressed_size(source: &[u8]) -> Result<u64, BenchError> {
    let mut position = 0usize;
    let mut total: u64 = 0;
    while source.len() - position >= FRAME_PREFIX {
        let rest = &source[position..];
        let magic = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
        if magic & SKIPPABLE_MASK == SKIPPABLE_START {
            // A skippable frame is eight bytes of header and as many bytes of payload; it
            // contributes nothing to the decoded size.
            if rest.len() < 8 {
                return Err(invalid_size());
            }
            let payload = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
            let frame_size = 8usize.checked_add(payload).ok_or_else(invalid_size)?;
            if frame_size > rest.len() {
                return Err(invalid_size());
            }
            position += frame_size;
            continue;
        }
        if magic != ZSTD_MAGIC {
            return Err(invalid_size());
        }
        let (header, header_size) =
            read_frame_header(&mut Cursor::new(rest)).map_err(|_| invalid_size())?;
        // A frame without a content-size field cannot say how much it decodes to.
        let fcs_bytes = header.descriptor.frame_content_size_bytes().unwrap_or(0);
        if fcs_bytes == 0 {
            return Err(BenchError::new(
                32,
                "Decompressed size cannot be determined: cannot benchmark",
            ));
        }
        total = total
            .checked_add(header.frame_content_size())
            .ok_or_else(invalid_size)?;
        let frame_size = frame_size(rest, header_size as usize, &header)?;
        position += frame_size;
    }
    if position != source.len() {
        return Err(invalid_size());
    }
    Ok(total)
}

/// `ZSTD_findFrameCompressedSize`: header, three-byte block headers and their payloads, then the
/// checksum when the descriptor says one follows.
fn frame_size(
    source: &[u8],
    header_size: usize,
    header: &ruzstd::decoding::FrameHeader,
) -> Result<usize, BenchError> {
    let mut position = header_size;
    loop {
        if position + 3 > source.len() {
            return Err(invalid_size());
        }
        let raw = u32::from_le_bytes([
            source[position],
            source[position + 1],
            source[position + 2],
            0,
        ]);
        let block_type = (raw >> 1) & 3;
        if block_type == 3 {
            return Err(invalid_size());
        }
        // An RLE block stores one byte regardless of its declared decoded size.
        let block_size = if block_type == 1 {
            1
        } else {
            (raw >> 3) as usize
        };
        let last = raw & 1 == 1;
        position = position
            .checked_add(3)
            .and_then(|value| value.checked_add(block_size))
            .ok_or_else(invalid_size)?;
        if position > source.len() {
            return Err(invalid_size());
        }
        if last {
            break;
        }
    }
    if header.descriptor.content_checksum_flag() {
        position = position.checked_add(4).ok_or_else(invalid_size)?;
        if position > source.len() {
            return Err(invalid_size());
        }
    }
    Ok(position)
}

fn invalid_size() -> BenchError {
    BenchError::new(
        32,
        "Error while trying to assess decompressed size: data may be invalid",
    )
}

/// Decode one chunk into a destination of exactly the size the frame headers promised.
///
/// `FrameDecoder::decode_all` walks concatenated frames and skippable frames and answers
/// `TargetTooSmall` when the destination cannot hold the result - the two properties the reference
/// gets from `ZSTD_decompressDCtx`.
fn decode_chunk(source: &[u8], output: &mut [u8]) -> Result<(), BenchError> {
    let mut decoder = FrameDecoder::new();
    decoder
        .decode_all(source, output)
        .map(|_| ())
        .map_err(|_| BenchError::decompression())
}

/// Time `body`. Zero seconds means one pass, which is the whole point of `-i0`; a positive budget
/// repeats until it is spent and keeps the fastest single pass.
fn measure<T>(
    seconds: u32,
    mut body: impl FnMut() -> Result<T, BenchError>,
) -> Result<(T, f64), BenchError> {
    if seconds == 0 {
        let started = Instant::now();
        let value = body()?;
        return Ok((value, non_zero(started.elapsed())));
    }
    let budget = Duration::from_secs(u64::from(seconds));
    let overall = Instant::now();
    let mut best = Duration::from_secs(u64::MAX);
    let mut value;
    let mut runs = 0u32;
    loop {
        let started = Instant::now();
        value = body()?;
        let elapsed = started.elapsed();
        runs += 1;
        if elapsed < best {
            best = elapsed;
        }
        if overall.elapsed() >= budget || runs >= 1_000_000 {
            break;
        }
    }
    Ok((value, non_zero(best)))
}

fn non_zero(duration: Duration) -> f64 {
    let seconds = duration.as_secs_f64();
    if seconds > 0.0 {
        seconds
    } else {
        f64::MIN_POSITIVE
    }
}

/// `BMK_syntheticTest`: no file names means `10 MB` (or `-B#`) of generated data. The generator
/// is this crate's own; it only has to be deterministic and roughly as compressible as the
/// reference's 50% fill, since no script compares the timings.
fn synthetic(options: &Options) -> Result<(), BenchError> {
    let size = match options.block_size {
        Some(size) if size > 0 => size as usize,
        _ => 10_000_000,
    };
    let mut buffer = Vec::with_capacity(size);
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    for _ in 0..size {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        // Keep the high bits only, then mix in runs: a plain LCG is incompressible, and the
        // reference's RDG fill is not.
        let byte = if state >> 63 == 0 {
            (state >> 33) as u8
        } else {
            (state >> 56) as u8 & 0x0f
        };
        buffer.push(byte);
    }
    let display_name = "Synthetic 50%";
    let (start, end) = level_range(options);
    if options.display_level() == 1 {
        let chunk_kb = match options.block_size {
            Some(size) => size >> 10,
            None => 0,
        };
        println!(
            "bench 1.6.0 : input {} bytes, {} seconds, {} KB chunks",
            buffer.len(),
            options.bench_seconds,
            chunk_kb
        );
    }
    for level in start..=end {
        bench_one_level(options, &buffer, &[buffer.len()], display_name, level)?;
    }
    Ok(())
}

/// The final lines. Level 1 is the compact `-q` form; level 2 and above redraw one progress line
/// and end it with the reference's `%2i#` mark.
/// One row of the reference's `BMK_benchResult_t`, plus the sizes the line prints.
struct Measurement {
    level: i32,
    source_size: u64,
    compressed_size: u64,
    ratio: f64,
    compression_speed: f64,
    decompression_speed: f64,
}

fn report(options: &Options, display_name: &str, measurement: &Measurement) {
    let display_level = options.display_level();
    let level = measurement.level;
    let compressed_size = measurement.compressed_size;
    let ratio = measurement.ratio;
    let compression_speed = measurement.compression_speed;
    let decompression_speed = measurement.decompression_speed;
    if display_level == 1 {
        // `OUTPUT("-%-3i%11i (%5.3f) %6.2f MB/s %6.1f MB/s  %s\n", ...)`
        println!(
            "-{level:<3}{compressed:>11} ({ratio:5.3}) {cspeed:6.2} MB/s {dspeed:6.1} MB/s  {name}",
            compressed = compressed_size,
            cspeed = compression_speed,
            dspeed = decompression_speed,
            name = display_name
        );
    } else if display_level >= 2 {
        let name = truncated_name(display_name);
        print!(
            "\r{mark:>2}-{name:<17.17} :{source:>10} ->{compressed:>10} (x{ratio:5.3}), {cspeed:6.2} MB/s, {decompression_speed:6.1} MB/s\r",
            mark = " |",
            source = measurement.source_size,
            compressed = compressed_size,
            cspeed = compression_speed,
        );
        let _ = std::io::stdout().flush();
        print!("\n{level:>2}#\n");
    }
}

/// `%-17.17s`: the last seventeen characters of the name, as the reference's `displayName`
/// adjustment does.
fn truncated_name(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= 17 {
        name.to_string()
    } else {
        chars[chars.len() - 17..].iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A single-segment frame whose header states `fcs` and whose only block is an empty raw one.
    /// This is the shape of the reference's `overflow1.zst`/`overflow2.zst`.
    fn frame_with_fcs(fcs: u64) -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0xe0];
        frame.extend_from_slice(&fcs.to_le_bytes());
        frame.extend_from_slice(&[0x01, 0x00, 0x00]);
        frame
    }

    /// The script's four-byte raw frame: descriptor 0x20, one-byte size 4, raw last block.
    fn four_byte_frame() -> Vec<u8> {
        vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x04, 0x21, 0x00, 0x00]
            .into_iter()
            .chain([b'A'; 4])
            .collect()
    }

    fn skippable(payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x50, 0x2a, 0x4d, 0x18];
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn frame_sizes_sum_and_skippables_contribute_zero() {
        let mut input = skippable(&[0u8; 16]);
        input.extend_from_slice(&four_byte_frame());
        assert_eq!(4, find_decompressed_size(&input).expect("a known size"));

        let mut two = four_byte_frame();
        two.extend_from_slice(&four_byte_frame());
        assert_eq!(8, find_decompressed_size(&two).expect("two frames"));
    }

    /// A frame without a content-size field is the reference's `ZSTD_CONTENTSIZE_UNKNOWN`.
    #[test]
    fn a_frame_without_a_size_is_refused() {
        let input = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x00, 0x01, 0x00, 0x00];
        let error = find_decompressed_size(&input).unwrap_err();
        assert_eq!(32, error.code);
        assert_eq!(
            "Decompressed size cannot be determined: cannot benchmark",
            error.message
        );
    }

    #[test]
    fn truncated_input_is_an_assessment_error() {
        let mut input = frame_with_fcs(4);
        input.truncate(input.len() - 1);
        let error = find_decompressed_size(&input).unwrap_err();
        assert_eq!(32, error.code);
        assert_eq!(
            "Error while trying to assess decompressed size: data may be invalid",
            error.message
        );
    }

    /// The sum is checked before it is added: `overflow1.zst` alone is representable, the second
    /// frame pushes the total past `usize::MAX`.
    #[test]
    fn a_decoded_size_sum_overflow_is_refused_before_it_is_added() {
        let first = frame_with_fcs(u64::MAX - 255);
        let second = frame_with_fcs(272);
        let mut buffer = first.clone();
        buffer.extend_from_slice(&second);

        let options = Options {
            quiet: 2,
            ..Options::default()
        };
        let error = bench_decode_only(&options, &buffer, &[first.len(), second.len()], "two files")
            .unwrap_err();
        assert_eq!(32, error.code);
        assert_eq!(
            "decompressed size is too large for local system",
            error.message
        );
    }

    /// A zero decoded size is the reference's zero-capacity decode, which fails as Error 30.
    #[test]
    fn zero_output_capacity_is_a_decompression_error() {
        let empty = frame_with_fcs(0);
        let options = Options {
            quiet: 2,
            ..Options::default()
        };
        let error = bench_decode_only(&options, &empty, &[empty.len()], "empty").unwrap_err();
        assert_eq!(30, error.code);
        assert_eq!("decompression error", error.message);
    }

    #[test]
    fn a_known_size_decodes_into_exactly_that_much() {
        let frame = four_byte_frame();
        let options = Options {
            quiet: 2,
            ..Options::default()
        };
        bench_decode_only(&options, &frame, &[frame.len()], "raw").expect("four bytes decode");
    }
}
