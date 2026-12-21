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
    use crate::args::Level;

    /// Run a test body on a worker thread and fail the process if it has not finished in 90 s.
    ///
    /// `find_decompressed_size`/`frame_size` walk frame headers with progress loops; a mutation
    /// that turns the progress into a spin would otherwise hang this unit-test binary until
    /// cargo-mutants' timeout and be reported as TIMEOUT instead of CAUGHT. A panic in the worker
    /// is re-raised unchanged in the test thread; a timeout exits the process with 101 so the
    /// harness stops without waiting on other stuck tests.
    fn with_deadline<T, F>(what: &'static str, f: F) -> T
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(Duration::from_secs(90)) {
            Ok(Ok(value)) => value,
            Ok(Err(payload)) => std::panic::resume_unwind(payload),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                eprintln!("{what}: did not finish within 90 s (deadline)");
                std::process::exit(101);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("{}: worker thread sent no result", what)
            }
        }
    }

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
        with_deadline(
            "frame_sizes_sum_and_skippables_contribute_zero",
            move || {
                let mut input = four_byte_frame();
                input.extend_from_slice(&skippable(&[0u8; 16]));
                input.extend_from_slice(&four_byte_frame());
                assert_eq!(8, find_decompressed_size(&input).expect("a known size"));

                let mut two = four_byte_frame();
                two.extend_from_slice(&four_byte_frame());
                assert_eq!(8, find_decompressed_size(&two).expect("two frames"));
            },
        );
    }

    /// A frame without a content-size field is the reference's `ZSTD_CONTENTSIZE_UNKNOWN`.
    #[test]
    fn a_frame_without_a_size_is_refused() {
        with_deadline("a_frame_without_a_size_is_refused", move || {
            let input = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x00, 0x01, 0x00, 0x00];
            let error = find_decompressed_size(&input).unwrap_err();
            assert_eq!(32, error.code);
            assert_eq!(
                "Decompressed size cannot be determined: cannot benchmark",
                error.message
            );
        });
    }

    #[test]
    fn truncated_input_is_an_assessment_error() {
        with_deadline("truncated_input_is_an_assessment_error", move || {
            let mut input = frame_with_fcs(4);
            input.truncate(input.len() - 1);
            let error = find_decompressed_size(&input).unwrap_err();
            assert_eq!(32, error.code);
            assert_eq!(
                "Error while trying to assess decompressed size: data may be invalid",
                error.message
            );
        });
    }

    /// The sum is checked before it is added: `overflow1.zst` alone is representable, the second
    /// frame pushes the total past `usize::MAX`.
    #[test]
    fn a_decoded_size_sum_overflow_is_refused_before_it_is_added() {
        with_deadline(
            "a_decoded_size_sum_overflow_is_refused_before_it_is_added",
            move || {
                let first = frame_with_fcs(u64::MAX - 255);
                let second = frame_with_fcs(272);
                let mut buffer = first.clone();
                buffer.extend_from_slice(&second);

                let options = Options {
                    quiet: 2,
                    ..Options::default()
                };
                let error =
                    bench_decode_only(&options, &buffer, &[first.len(), second.len()], "two files")
                        .unwrap_err();
                assert_eq!(32, error.code);
                assert_eq!(
                    "decompressed size is too large for local system",
                    error.message
                );
            },
        );
    }

    /// A zero decoded size is the reference's zero-capacity decode, which fails as Error 30.
    #[test]
    fn zero_output_capacity_is_a_decompression_error() {
        with_deadline("zero_output_capacity_is_a_decompression_error", move || {
            let empty = frame_with_fcs(0);
            let options = Options {
                quiet: 2,
                ..Options::default()
            };
            let error = bench_decode_only(&options, &empty, &[empty.len()], "empty").unwrap_err();
            assert_eq!(30, error.code);
            assert_eq!("decompression error", error.message);
        });
    }

    #[test]
    fn a_known_size_decodes_into_exactly_that_much() {
        with_deadline("a_known_size_decodes_into_exactly_that_much", move || {
            let frame = four_byte_frame();
            let options = Options {
                quiet: 2,
                ..Options::default()
            };
            bench_decode_only(&options, &frame, &[frame.len()], "raw").expect("four bytes decode");
        });
    }

    fn two_byte_frame() -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x02, 0x11, 0x00, 0x00];
        frame.extend_from_slice(b"AB");
        frame
    }

    fn raw_frame(len: u8) -> Vec<u8> {
        assert!(len > 0);
        let raw = (u32::from(len) << 3) | 1;
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, len];
        frame.extend_from_slice(&raw.to_le_bytes()[..3]);
        frame.extend(std::iter::repeat(b'A').take(usize::from(len)));
        frame
    }

    fn rle_frame() -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 100, 0x23, 0x03, 0x00];
        frame.push(b'Z');
        frame
    }

    fn multi_block_frame() -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 3];
        frame.extend_from_slice(&[0x10, 0x00, 0x00]);
        frame.extend_from_slice(b"AB");
        frame.extend_from_slice(&[0x09, 0x00, 0x00]);
        frame.push(b'C');
        frame
    }

    fn checksum_byte_frame() -> Vec<u8> {
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x24, 4];
        frame.extend_from_slice(&[0x21, 0x00, 0x00]);
        frame.extend_from_slice(b"ABCD");
        frame.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        frame
    }

    fn reserved_block_frame() -> Vec<u8> {
        vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 4, 0x07, 0x00, 0x00]
    }

    fn oversized_block() -> Vec<u8> {
        vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 4, 0x21, 0x00, 0x00]
    }

    fn header_of(source: &[u8]) -> (ruzstd::decoding::FrameHeader, usize) {
        let mut cursor = Cursor::new(source);
        let (header, size) = read_frame_header(&mut cursor).expect("frame header");
        (header, size as usize)
    }

    fn compressed_frame(data: &[u8]) -> Vec<u8> {
        let mut sink = Vec::new();
        let mut compressor =
            FrameCompressor::with_source_size(CompressionLevel::numeric(1), data.len() as u64);
        compressor.set_source(Cursor::new(data));
        compressor.set_drain(&mut sink);
        compressor.compress();
        sink
    }

    struct Scratch {
        dir: PathBuf,
    }

    impl Scratch {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "ruzstd-bench-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self { dir }
        }

        fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.dir.join(name);
            fs::write(&path, bytes).unwrap();
            path
        }

        fn dir(&self, name: &str) -> PathBuf {
            let path = self.dir.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    const PROBE_VAR: &str = "RUZSTD_BENCH_PROBE";

    fn probe_output(
        scenario: &str,
        envs: &[(&str, &str)],
        stdin: Option<&[u8]>,
    ) -> std::process::Output {
        use std::process::{Command, Stdio};
        let exe = std::env::current_exe().unwrap();
        let mut command = Command::new(exe);
        command
            .arg("bench_probe_child")
            .arg("--ignored")
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env(PROBE_VAR, scenario);
        for (key, value) in envs {
            command.env(key, value);
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        if stdin.is_some() {
            command.stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }
        let mut child = command.spawn().unwrap();
        if let Some(data) = stdin {
            use std::io::Write as _;
            child.stdin.take().unwrap().write_all(data).unwrap();
        }
        child.wait_with_output().unwrap()
    }

    fn probe_ok(scenario: &str, envs: &[(&str, &str)], stdin: Option<&[u8]>) -> String {
        let output = probe_output(scenario, envs, stdin);
        assert!(
            output.status.success(),
            "probe {scenario} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn probe_section(scenario: &str, envs: &[(&str, &str)], stdin: Option<&[u8]>) -> String {
        let raw = probe_ok(scenario, envs, stdin);
        let begin = raw.find("@@BEGIN@@\n").expect("probe begin marker");
        let start = begin + "@@BEGIN@@\n".len();
        let end = raw[start..].find("@@END@@").expect("probe end marker") + start;
        raw[start..end].to_string()
    }

    fn report_lines(text: &str) -> Vec<&str> {
        text.lines()
            .filter(|line| {
                line.starts_with("-0") || line.starts_with("-1") || line.starts_with("-3")
            })
            .collect()
    }

    fn speeds(line: &str) -> (f64, f64) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // -<level> <compressed> (<ratio>) <cspeed> MB/s <dspeed> MB/s [name...]
        assert_eq!("MB/s", fields[4], "speed line: {line:?}");
        assert_eq!("MB/s", fields[6], "speed line: {line:?}");
        (
            fields[3].parse().expect("compression speed"),
            fields[5].parse().expect("decompression speed"),
        )
    }

    #[test]
    #[ignore]
    fn bench_probe_child() {
        let scenario = match std::env::var(PROBE_VAR) {
            Ok(value) => value,
            Err(_) => return,
        };
        let path = |key: &str| PathBuf::from(std::env::var(key).expect(key));
        let quiet2 = || Options {
            quiet: 2,
            ..Options::default()
        };
        println!("@@BEGIN@@");
        match scenario.as_str() {
            "load_files" => {
                let files = vec![path("P_A"), path("P_DIR"), path("P_B")];
                let (buffer, sizes) = load(&files, &quiet2()).expect("load files");
                println!("BUF:{buffer:?}");
                println!("SIZES:{sizes:?}");
            }
            "load_stdin" => {
                let (buffer, sizes) = load(&[PathBuf::from("-")], &quiet2()).expect("load stdin");
                println!("BUF:{buffer:?}");
                println!("SIZES:{sizes:?}");
            }
            "load_loud" => {
                let options = Options {
                    quiet: 0,
                    ..Options::default()
                };
                let files = vec![path("P_DIR"), path("P_A")];
                let (buffer, sizes) = load(&files, &options).expect("load loud");
                println!("BUF:{buffer:?} SIZES:{sizes:?}");
            }
            "load_quiet" => {
                let files = vec![path("P_DIR"), path("P_A")];
                let (buffer, sizes) = load(&files, &quiet2()).expect("load quiet");
                println!("BUF:{buffer:?} SIZES:{sizes:?}");
            }
            "load_missing" => {
                let error = load(&[path("P_MISSING")], &quiet2()).unwrap_err();
                println!("ERR:{}:{}", error.code, error.message);
            }
            "load_only_directory" => {
                let error = load(&[path("P_DIR")], &quiet2()).unwrap_err();
                println!("ERR:{}:{}", error.code, error.message);
            }
            "bench_files_options" => {
                let file = path("P_A");
                let plain = Options {
                    quiet: 1,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    ..Options::default()
                };
                bench_files(&plain, std::slice::from_ref(&file)).expect("plain bench");
                let chunked = Options {
                    quiet: 1,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    block_size: Some(2048),
                    ..Options::default()
                };
                bench_files(&chunked, std::slice::from_ref(&file)).expect("chunked bench");
            }
            "bench_files_loud" => {
                let file = path("P_A");
                let options = Options {
                    quiet: 0,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    ..Options::default()
                };
                bench_files(&options, std::slice::from_ref(&file)).expect("loud bench");
            }
            "run_multi_files" => {
                let files = vec![path("P_A"), path("P_B")];
                let options = Options {
                    quiet: 1,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    ..Options::default()
                };
                run(&options, &files).expect("multi bench");
            }
            "run_separate_files" => {
                let files = vec![path("P_A"), path("P_B")];
                let options = Options {
                    quiet: 1,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    bench_separate: true,
                    ..Options::default()
                };
                run(&options, &files).expect("separate bench");
            }
            "run_separate_no_files" => {
                let options = Options {
                    quiet: 1,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    block_size: Some(8),
                    bench_decode_only: true,
                    bench_separate: true,
                    ..Options::default()
                };
                match run(&options, &[]) {
                    Ok(()) => println!("OK"),
                    Err(error) => println!("ERR:{}:{}", error.code, error.message),
                }
            }
            "run_invalid" => {
                let file = path("P_INVALID");
                let options = Options {
                    quiet: 2,
                    bench_seconds: 0,
                    bench_decode_only: true,
                    ..Options::default()
                };
                match run(&options, &[file]) {
                    Ok(()) => println!("OK"),
                    Err(error) => println!("ERR:{}:{}", error.code, error.message),
                }
            }
            "decode_only_lines" => {
                let first = raw_frame(200);
                let second = raw_frame(100);
                let mut buffer = first.clone();
                buffer.extend_from_slice(&second);
                let options = Options {
                    quiet: 1,
                    bench_seconds: 0,
                    ..Options::default()
                };
                bench_decode_only(&options, &buffer, &[first.len(), second.len()], "dec")
                    .expect("multi decode");
                bench_decode_only(&options, &first, &[first.len()], "one").expect("one decode");
                let big = compressed_frame(&vec![b'x'; 2000]);
                bench_decode_only(&options, &big, &[big.len()], "big").expect("big decode");
            }
            "bench_both_lines" => {
                let buffer = vec![b'A'; 100];
                let options = |block_size| Options {
                    quiet: 1,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    block_size,
                    ..Options::default()
                };
                bench_both(&options(Some(31)), &buffer, &[100], "b31", 1).expect("b31");
                bench_both(&options(Some(32)), &buffer, &[100], "b32", 1).expect("b32");
                bench_both(&options(None), &buffer, &[100], "bnone", 1).expect("bnone");
                bench_both(&options(Some(32)), &buffer, &[40, 60], "split", 1).expect("split");
            }
            "synthetic_generator" => {
                for size in [64u64, 512, 1000] {
                    let options = Options {
                        quiet: 1,
                        level: Level::Numeric(1),
                        bench_seconds: 0,
                        block_size: Some(size),
                        ..Options::default()
                    };
                    synthetic(&options).expect("synthetic");
                }
            }
            "synthetic_guards" => {
                let small = Options {
                    quiet: 1,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    block_size: Some(8),
                    bench_decode_only: true,
                    ..Options::default()
                };
                match synthetic(&small) {
                    Ok(()) => println!("SMALL:OK"),
                    Err(error) => println!("SMALL:{}:{}", error.code, error.message),
                }
                let zero = Options {
                    block_size: Some(0),
                    ..Options::default()
                };
                let zero = Options {
                    quiet: small.quiet,
                    level: small.level,
                    bench_seconds: small.bench_seconds,
                    bench_decode_only: small.bench_decode_only,
                    ..zero
                };
                match synthetic(&zero) {
                    Ok(()) => println!("ZERO:OK"),
                    Err(error) => println!("ZERO:{}:{}", error.code, error.message),
                }
            }
            "synthetic_chunks" => {
                let options = Options {
                    quiet: 1,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    block_size: Some(2048),
                    bench_decode_only: true,
                    ..Options::default()
                };
                match synthetic(&options) {
                    Ok(()) => println!("OK"),
                    Err(error) => println!("ERR:{}:{}", error.code, error.message),
                }
            }
            "synthetic_quiet" => {
                let options = Options {
                    quiet: 2,
                    level: Level::Numeric(1),
                    bench_seconds: 0,
                    block_size: Some(8),
                    bench_decode_only: true,
                    ..Options::default()
                };
                let _ = synthetic(&options);
            }
            "report_one" => {
                let options = Options {
                    quiet: 1,
                    ..Options::default()
                };
                report(
                    &options,
                    "sample-name",
                    &Measurement {
                        level: 3,
                        source_size: 123456,
                        compressed_size: 7890,
                        ratio: 1.234,
                        compression_speed: 5.67,
                        decompression_speed: 890.1,
                    },
                );
            }
            "report_two" => {
                let options = Options {
                    quiet: 0,
                    ..Options::default()
                };
                report(
                    &options,
                    "abcdefghijklmnopqrstuvwxyz",
                    &Measurement {
                        level: 3,
                        source_size: 123456,
                        compressed_size: 7890,
                        ratio: 1.234,
                        compression_speed: 5.67,
                        decompression_speed: 890.1,
                    },
                );
            }
            "report_zero" => {
                let options = quiet2();
                report(
                    &options,
                    "sample-name",
                    &Measurement {
                        level: 3,
                        source_size: 123456,
                        compressed_size: 7890,
                        ratio: 1.234,
                        compression_speed: 5.67,
                        decompression_speed: 890.1,
                    },
                );
            }
            other => panic!("unknown probe scenario {}", other),
        }
        print!("@@END@@");
    }

    const GENERATOR_64: u64 = 77;
    const GENERATOR_512: u64 = 502;
    const GENERATOR_1000: u64 = 915;

    #[test]
    fn level_range_clamps_and_fills_the_interval() {
        let range = |level: Level, last: Option<u32>, decode_only: bool| {
            level_range(&Options {
                level,
                bench_level_last: last,
                bench_decode_only: decode_only,
                ..Options::default()
            })
        };
        assert_eq!((0, 0), range(Level::Numeric(5), Some(9), true));
        assert_eq!((3, 3), range(Level::Numeric(3), None, false));
        assert_eq!((3, 8), range(Level::Numeric(3), Some(8), false));
        assert_eq!((3, 3), range(Level::Numeric(3), Some(3), false));
        assert_eq!((3, 3), range(Level::Numeric(3), Some(0), false));
        assert_eq!((1, 22), range(Level::Numeric(1), Some(40), false));
        assert_eq!((22, 22), range(Level::Numeric(99), None, false));
        assert_eq!((22, 22), range(Level::Numeric(99), Some(30), false));
        assert_eq!((1, 22), range(Level::Numeric(1), Some(u32::MAX), false));
        assert_eq!((-5, -5), range(Level::Fast(5), None, false));
        assert_eq!((-5, 2), range(Level::Fast(5), Some(2), false));
    }

    #[test]
    fn split_chunks_cuts_each_file_independently() {
        let buffer = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let chunks = split_chunks(buffer, &[5, 7], 4);
        assert_eq!(4, chunks.len());
        assert_eq!(b"0123", chunks[0]);
        assert_eq!(b"4", chunks[1]);
        assert_eq!(b"5678", chunks[2]);
        assert_eq!(b"9ab", chunks[3]);

        let exact = split_chunks(buffer, &[8], 8);
        assert_eq!(vec![&buffer[..8]], exact);
        let bigger = split_chunks(buffer, &[5], 9);
        assert_eq!(vec![&buffer[..5]], bigger);
        let bytewise = split_chunks(buffer, &[3], 1);
        assert_eq!(3, bytewise.len());
        assert_eq!(b"0", bytewise[0]);
        assert_eq!(b"1", bytewise[1]);
        assert_eq!(b"2", bytewise[2]);
        assert!(split_chunks(buffer, &[], 4).is_empty());
    }

    #[test]
    fn non_zero_maps_zero_to_min_positive_and_keeps_positive() {
        assert_eq!(f64::MIN_POSITIVE, non_zero(Duration::ZERO));
        let one_ns = Duration::from_nanos(1);
        assert_eq!(one_ns.as_secs_f64(), non_zero(one_ns));
        assert_eq!(
            Duration::from_millis(2).as_secs_f64(),
            non_zero(Duration::from_millis(2))
        );
    }

    #[test]
    fn truncated_name_keeps_seventeen_characters() {
        assert_eq!("short", truncated_name("short"));
        let seventeen = "abcdefghijklmnopq";
        assert_eq!(seventeen, truncated_name(seventeen));
        assert_eq!("bcdefghijklmnopqr", truncated_name("abcdefghijklmnopqr"));
        assert_eq!("abcdefghijklmnopq", truncated_name("éabcdefghijklmnopq"));
        let long = "0123456789abcdefghijklmnopqrstuvwxyzABCD";
        assert_eq!("nopqrstuvwxyzABCD", truncated_name(long));
    }

    #[test]
    fn find_decompressed_size_walks_and_rejects_boundaries() {
        with_deadline(
            "find_decompressed_size_walks_and_rejects_boundaries",
            move || {
                assert_eq!(4, find_decompressed_size(&four_byte_frame()).unwrap());
                assert_eq!(2, find_decompressed_size(&two_byte_frame()).unwrap());
                assert_eq!(100, find_decompressed_size(&rle_frame()).unwrap());
                assert_eq!(3, find_decompressed_size(&multi_block_frame()).unwrap());
                assert_eq!(4, find_decompressed_size(&checksum_byte_frame()).unwrap());

                let mut mixed = four_byte_frame();
                mixed.extend_from_slice(&skippable(&[]));
                mixed.extend_from_slice(&skippable(&[7, 8, 9]));
                mixed.extend_from_slice(&two_byte_frame());
                assert_eq!(6, find_decompressed_size(&mixed).unwrap());
                assert_eq!(0, find_decompressed_size(&skippable(&[])).unwrap());
                assert_eq!(0, find_decompressed_size(&skippable(&[1, 2, 3])).unwrap());

                let error = find_decompressed_size(&skippable(&[1, 2, 3])[..7]).unwrap_err();
                assert_eq!(32, error.code);
                assert_eq!(
                    "Error while trying to assess decompressed size: data may be invalid",
                    error.message
                );
                let mut truncated_skippable = vec![0x50, 0x2a, 0x4d, 0x18, 5, 0, 0, 0];
                truncated_skippable.extend_from_slice(&[0, 0]);
                assert_eq!(
                    32,
                    find_decompressed_size(&truncated_skippable)
                        .unwrap_err()
                        .code
                );
                assert_eq!(
                    32,
                    find_decompressed_size(&reserved_block_frame())
                        .unwrap_err()
                        .code
                );
                assert_eq!(32, find_decompressed_size(&[0u8; 8]).unwrap_err().code);
                let mut trailing = four_byte_frame();
                trailing.push(0);
                assert_eq!(32, find_decompressed_size(&trailing).unwrap_err().code);
                let mut overflow = frame_with_fcs(u64::MAX);
                overflow.extend_from_slice(&four_byte_frame());
                let error = find_decompressed_size(&overflow).unwrap_err();
                assert_eq!(32, error.code);
                assert_eq!(
                    "Error while trying to assess decompressed size: data may be invalid",
                    error.message
                );
            },
        );
    }

    #[test]
    fn frame_size_walks_raw_rle_multi_block_and_checksum_frames() {
        with_deadline(
            "frame_size_walks_raw_rle_multi_block_and_checksum_frames",
            move || {
                let raw = four_byte_frame();
                let (header, header_size) = header_of(&raw);
                assert_eq!(raw.len(), frame_size(&raw, header_size, &header).unwrap());

                let two = two_byte_frame();
                let (header, header_size) = header_of(&two);
                assert_eq!(two.len(), frame_size(&two, header_size, &header).unwrap());

                let rle = rle_frame();
                let (header, header_size) = header_of(&rle);
                assert_eq!(10, frame_size(&rle, header_size, &header).unwrap());

                let multi = multi_block_frame();
                let (header, header_size) = header_of(&multi);
                assert_eq!(15, frame_size(&multi, header_size, &header).unwrap());

                let empty = frame_with_fcs(4);
                let (header, header_size) = header_of(&empty);
                assert_eq!(16, frame_size(&empty, header_size, &header).unwrap());

                let checksum = checksum_byte_frame();
                let (header, header_size) = header_of(&checksum);
                assert_eq!(17, frame_size(&checksum, header_size, &header).unwrap());
                let error = frame_size(&checksum[..16], header_size, &header).unwrap_err();
                assert_eq!(32, error.code);
                assert_eq!(
                    "Error while trying to assess decompressed size: data may be invalid",
                    error.message
                );

                let reserved = reserved_block_frame();
                let (header, header_size) = header_of(&reserved);
                assert_eq!(
                    32,
                    frame_size(&reserved, header_size, &header)
                        .unwrap_err()
                        .code
                );

                let truncated_frame = four_byte_frame();
                let truncated = &truncated_frame[..6];
                let (header, header_size) = header_of(truncated);
                assert_eq!(
                    32,
                    frame_size(truncated, header_size, &header)
                        .unwrap_err()
                        .code
                );

                let oversized = oversized_block();
                let (header, header_size) = header_of(&oversized);
                assert_eq!(
                    32,
                    frame_size(&oversized, header_size, &header)
                        .unwrap_err()
                        .code
                );
            },
        );
    }

    #[test]
    fn decode_chunk_writes_the_promised_bytes_and_errors_cleanly() {
        let frame = four_byte_frame();
        let mut output = [0u8; 4];
        decode_chunk(&frame, &mut output).unwrap();
        assert_eq!(*b"AAAA", output);

        let mut small = [0u8; 3];
        let error = decode_chunk(&frame, &mut small).unwrap_err();
        assert_eq!(30, error.code);
        assert_eq!("decompression error", error.message);

        let error = decode_chunk(&[0u8; 8], &mut output).unwrap_err();
        assert_eq!(30, error.code);
        assert_eq!("decompression error", error.message);
    }

    #[test]
    fn decoded_size_equal_to_remaining_capacity_falls_through_to_the_zero_check() {
        with_deadline(
            "decoded_size_equal_to_remaining_capacity_falls_through_to_the_zero_check",
            move || {
                let first = frame_with_fcs(usize::MAX as u64 - 5);
                let second = frame_with_fcs(5);
                let third = frame_with_fcs(0);
                let mut buffer = first.clone();
                buffer.extend_from_slice(&second);
                buffer.extend_from_slice(&third);
                let options = Options {
                    quiet: 2,
                    ..Options::default()
                };
                let error = bench_decode_only(
                    &options,
                    &buffer,
                    &[first.len(), second.len(), third.len()],
                    "boundary",
                )
                .unwrap_err();
                assert_eq!(30, error.code);
                assert_eq!("decompression error", error.message);
            },
        );
    }

    #[test]
    fn measure_zero_budget_runs_once_and_positive_budget_keeps_the_fastest_pass() {
        use std::cell::Cell;
        use std::thread;

        let calls = Cell::new(0u32);
        let (value, seconds) = measure(0, || {
            calls.set(calls.get() + 1);
            Ok(7u32)
        })
        .unwrap();
        assert_eq!(7, value);
        assert_eq!(1, calls.get());
        assert!(seconds > 0.0);

        let calls = Cell::new(0u32);
        let result = measure(1u32, || {
            let n = calls.get() + 1;
            calls.set(n);
            if n > 1 {
                thread::sleep(Duration::from_millis(20));
            }
            if n > 60 {
                return Err(BenchError::new(99, "too many rounds"));
            }
            Ok(n)
        });
        let (value, seconds) = result.expect("the budget expires before the guard");
        assert!(value > 1, "the positive budget must repeat the body");
        assert!(value < 60, "the budget must stop the loop, got {}", value);
        assert!(
            seconds > 0.0 && seconds < Duration::from_millis(10).as_secs_f64(),
            "the first fast pass must remain the best, got {} s",
            seconds
        );
    }

    #[test]
    fn measure_stops_after_one_million_runs() {
        use std::cell::Cell;
        let calls = Cell::new(0u32);
        let result = measure(u32::MAX, || {
            let n = calls.get() + 1;
            calls.set(n);
            if n > 1_000_000 {
                Err(BenchError::new(98, "past the cap"))
            } else {
                Ok(n)
            }
        });
        let (value, _) = result.expect("the run cap terminates the loop");
        assert_eq!(1_000_000, value);
        assert_eq!(1_000_000, calls.get());
    }

    #[test]
    fn run_reports_errors_from_decode_only_benchmarks() {
        with_deadline(
            "run_reports_errors_from_decode_only_benchmarks",
            move || {
                let scratch = Scratch::new("run-invalid");
                let file = scratch.write("bad", b"notaframe");
                let options = Options {
                    quiet: 2,
                    bench_seconds: 0,
                    bench_decode_only: true,
                    ..Options::default()
                };
                let error = run(&options, &[file]).unwrap_err();
                assert_eq!(32, error.code);
                assert_eq!(
                    "Error while trying to assess decompressed size: data may be invalid",
                    error.message
                );
            },
        );
    }

    #[test]
    fn load_concatenates_files_and_skips_directories() {
        let scratch = Scratch::new("load");
        let a = scratch.write("a", b"abc");
        let b = scratch.write("b", b"de");
        let dir = scratch.dir("sub");
        let missing = scratch.dir.join("missing");
        let env = [
            ("P_A", a.to_str().unwrap()),
            ("P_B", b.to_str().unwrap()),
            ("P_DIR", dir.to_str().unwrap()),
            ("P_MISSING", missing.to_str().unwrap()),
        ];
        let text = probe_section("load_files", &env, None);
        assert!(text.contains("BUF:[97, 98, 99, 100, 101]"), "{}", text);
        assert!(text.contains("SIZES:[3, 0, 2]"), "{}", text);

        let text = probe_section("load_stdin", &[], Some(b"xyz"));
        assert!(text.contains("BUF:[120, 121, 122]"), "{}", text);
        assert!(text.contains("SIZES:[3]"), "{}", text);

        let text = probe_section("load_missing", &env, None);
        assert!(text.contains("ERR:10:cannot open file "), "{}", text);
        let text = probe_section("load_only_directory", &env, None);
        assert!(text.contains("ERR:12:no data to bench"), "{}", text);
    }

    #[test]
    fn load_prints_progress_and_directory_warnings_only_when_loud() {
        let scratch = Scratch::new("load-progress");
        let a = scratch.write("a", b"abc");
        let dir = scratch.dir("sub");
        let env = [
            ("P_A", a.to_str().unwrap()),
            ("P_DIR", dir.to_str().unwrap()),
        ];

        let loud = probe_output("load_loud", &env, None);
        assert!(loud.status.success(), "{:?}", loud);
        let loud_out = String::from_utf8_lossy(&loud.stdout);
        let loud_err = String::from_utf8_lossy(&loud.stderr);
        assert!(
            loud_out.contains(&format!("Loading {}...", a.display())),
            "{:?}",
            loud_out
        );
        assert!(
            loud_err.contains(&format!("Ignoring {} directory...", dir.display())),
            "{:?}",
            loud_err
        );

        let quiet = probe_output("load_quiet", &env, None);
        assert!(quiet.status.success(), "{:?}", quiet);
        let quiet_out = String::from_utf8_lossy(&quiet.stdout);
        let quiet_err = String::from_utf8_lossy(&quiet.stderr);
        assert!(!quiet_out.contains("Loading "), "{:?}", quiet_out);
        assert!(!quiet_err.contains("Ignoring "), "{:?}", quiet_err);
    }

    #[test]
    fn bench_files_prints_the_level_one_header_and_uses_file_names() {
        let scratch = Scratch::new("bench-files");
        let a = scratch.write("a", &vec![b'A'; 50]);
        let b = scratch.write("b", &vec![b'B'; 70]);
        let env = [("P_A", a.to_str().unwrap()), ("P_B", b.to_str().unwrap())];

        let options = probe_section("bench_files_options", &env, None);
        assert!(
            options.contains("bench 1.6.0 : input 50 bytes, 0 seconds, 0 KB chunks"),
            "{}",
            options
        );
        assert!(
            options.contains("bench 1.6.0 : input 50 bytes, 0 seconds, 2 KB chunks"),
            "{}",
            options
        );
        let lines = report_lines(&options);
        assert_eq!(2, lines.len(), "{}", options);
        for line in lines {
            assert!(line.ends_with("  a"), "{:?}", line);
        }

        let loud = probe_section("bench_files_loud", &env, None);
        assert!(!loud.contains("bench 1.6.0"), "{}", loud);

        let multi = probe_section("run_multi_files", &env, None);
        assert_eq!(1, multi.matches("bench 1.6.0").count(), "{}", multi);
        assert!(
            multi.contains("bench 1.6.0 : input 120 bytes, 0 seconds, 0 KB chunks"),
            "{}",
            multi
        );
        assert!(multi.contains("  2 files"), "{}", multi);

        let separate = probe_section("run_separate_files", &env, None);
        assert_eq!(2, separate.matches("bench 1.6.0").count(), "{}", separate);
        assert!(separate.contains("input 50 bytes"), "{}", separate);
        assert!(separate.contains("input 70 bytes"), "{}", separate);
        assert!(!separate.contains("2 files"), "{}", separate);
        let lines = report_lines(&separate);
        assert_eq!(2, lines.len(), "{}", separate);
        assert!(lines[0].ends_with("  a"), "{:?}", lines[0]);
        assert!(lines[1].ends_with("  b"), "{:?}", lines[1]);
    }

    #[test]
    fn run_without_files_benchmarks_synthetic_and_separate_does_not_skip_it() {
        with_deadline(
            "run_without_files_benchmarks_synthetic_and_separate_does_not_skip_it",
            move || {
                let text = probe_section("run_separate_no_files", &[], None);
                assert!(
                    text.contains("bench 1.6.0 : input 8 bytes, 0 seconds, 0 KB chunks"),
                    "{}",
                    text
                );
                assert!(
                text.contains(
                    "ERR:32:Error while trying to assess decompressed size: data may be invalid"
                ),
                "{}",
                text
            );
            },
        );
    }

    #[test]
    fn decode_only_reports_exact_sizes_and_plausible_speeds() {
        with_deadline(
            "decode_only_reports_exact_sizes_and_plausible_speeds",
            move || {
                let text = probe_section("decode_only_lines", &[], None);
                let lines = report_lines(&text);
                assert_eq!(3, lines.len(), "{}", text);
                assert!(lines[0].contains(" 318 (0.943) "), "{:?}", lines[0]);
                assert!(lines[0].contains("   0.00 MB/s "), "{:?}", lines[0]);
                assert!(lines[0].ends_with("  dec"), "{:?}", lines[0]);
                assert!(lines[1].ends_with("  one"), "{:?}", lines[1]);
                assert!(lines[2].ends_with("  big"), "{:?}", lines[2]);
                for line in lines {
                    let (compression, decompression) = speeds(line);
                    assert_eq!(0.0, compression, "{:?}", line);
                    assert!(
                        decompression > 0.0 && decompression < 1000.0,
                        "decompression speed is not plausible: {:?}",
                        line
                    );
                }
            },
        );
    }

    #[test]
    fn bench_both_reports_chunk_boundaries_and_plausible_speeds() {
        let text = probe_section("bench_both_lines", &[], None);
        let lines = report_lines(&text);
        assert_eq!(4, lines.len(), "{}", text);
        // Golden compressed sizes at level 1 for a 100-byte run of 'A'. The 31-byte
        // boundary takes the whole buffer while 32 splits it into four frames.
        assert!(lines[0].ends_with("  b31"), "{:?}", lines[0]);
        assert!(lines[1].ends_with("  b32"), "{:?}", lines[1]);
        assert!(lines[2].ends_with("  bnone"), "{:?}", lines[2]);
        assert!(lines[3].ends_with("  split"), "{:?}", lines[3]);
        assert_ne!(
            lines[0], lines[2],
            "31 must not chunk, unset must not either"
        );
        let b31: u64 = lines[0].split_whitespace().nth(1).unwrap().parse().unwrap();
        let b32: u64 = lines[1].split_whitespace().nth(1).unwrap().parse().unwrap();
        let bnone: u64 = lines[2].split_whitespace().nth(1).unwrap().parse().unwrap();
        let split: u64 = lines[3].split_whitespace().nth(1).unwrap().parse().unwrap();
        assert_eq!(b31, bnone);
        assert!(
            b32 > bnone,
            "32-byte chunks add frame headers: {} vs {}",
            b32,
            bnone
        );
        assert_ne!(split, b32, "file boundaries cut the chunks independently");
        for &line in &lines {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let compressed: f64 = fields[1].parse().unwrap();
            let ratio: f64 = fields[2]
                .trim_start_matches('(')
                .trim_end_matches(')')
                .parse()
                .unwrap();
            let expected = 100.0 / compressed;
            assert!(
                (ratio - expected).abs() < 0.0006,
                "ratio {} should be 100/{} = {} in {:?}",
                ratio,
                compressed,
                expected,
                line
            );
        }
        for line in lines {
            let (compression, decompression) = speeds(line);
            assert!(
                compression > 0.0 && compression < 1000.0,
                "compression speed is not plausible: {:?}",
                line
            );
            assert!(
                decompression > 0.0 && decompression < 1000.0,
                "decompression speed is not plausible: {:?}",
                line
            );
        }
    }

    #[test]
    fn synthetic_is_deterministic_and_honours_block_size() {
        with_deadline(
            "synthetic_is_deterministic_and_honours_block_size",
            move || {
                let text = probe_section("synthetic_generator", &[], None);
                let lines = report_lines(&text);
                assert_eq!(3, lines.len(), "{}", text);
                let sizes: Vec<u64> = lines
                    .iter()
                    .map(|line| line.split_whitespace().nth(1).unwrap().parse().unwrap())
                    .collect();
                assert_eq!(
                    vec![GENERATOR_64, GENERATOR_512, GENERATOR_1000],
                    sizes,
                    "{}",
                    text
                );
                assert_eq!(3, text.matches("bench 1.6.0").count(), "{}", text);

                let chunks = probe_section("synthetic_chunks", &[], None);
                assert!(
                    chunks.contains("bench 1.6.0 : input 2048 bytes, 0 seconds, 2 KB chunks"),
                    "{}",
                    chunks
                );

                let quiet = probe_section("synthetic_quiet", &[], None);
                assert!(
                    quiet.is_empty(),
                    "display level 0 prints nothing: {:?}",
                    quiet
                );
            },
        );
    }

    #[test]
    fn synthetic_guard_chooses_block_size_or_ten_megabytes() {
        with_deadline(
            "synthetic_guard_chooses_block_size_or_ten_megabytes",
            move || {
                let text = probe_section("synthetic_guards", &[], None);
                assert!(
                    text.contains("bench 1.6.0 : input 8 bytes, 0 seconds, 0 KB chunks"),
                    "{}",
                    text
                );
                assert!(
                text.contains(
                    "SMALL:32:Error while trying to assess decompressed size: data may be invalid"
                ),
                "{}",
                text
            );
                assert!(
                    text.contains("bench 1.6.0 : input 10000000 bytes, 0 seconds, 0 KB chunks"),
                    "{}",
                    text
                );
                assert!(
                text.contains(
                    "ZERO:32:Error while trying to assess decompressed size: data may be invalid"
                ),
                "{}",
                text
            );
            },
        );
    }

    #[test]
    fn report_prints_exact_level_one_and_level_two_lines() {
        let one = probe_section("report_one", &[], None);
        assert_eq!(
            "-3         7890 (1.234)   5.67 MB/s  890.1 MB/s  sample-name\n",
            one
        );
        let two = probe_section("report_two", &[], None);
        assert_eq!(
            "\r |-jklmnopqrstuvwxyz :    123456 ->      7890 (x1.234),   5.67 MB/s,  890.1 MB/s\r\n 3#\n",
            two
        );
        let zero = probe_section("report_zero", &[], None);
        assert_eq!("", zero);
    }
}
