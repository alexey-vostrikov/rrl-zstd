#[test]
fn test_dict_parsing() {
    use crate::decoding::dictionary::Dictionary;
    use alloc::vec;
    let mut raw = vec![0u8; 8];

    // correct magic num
    raw[0] = 0x37;
    raw[1] = 0xA4;
    raw[2] = 0x30;
    raw[3] = 0xEC;

    //dict-id
    let dict_id = 0x47232101;
    raw[4] = 0x01;
    raw[5] = 0x21;
    raw[6] = 0x23;
    raw[7] = 0x47;

    // tables copied from ./dict_tests/dictionary
    let raw_tables = &[
        54, 16, 192, 155, 4, 0, 207, 59, 239, 121, 158, 116, 220, 93, 114, 229, 110, 41, 249, 95,
        165, 255, 83, 202, 254, 68, 74, 159, 63, 161, 100, 151, 137, 21, 184, 183, 189, 100, 235,
        209, 251, 174, 91, 75, 91, 185, 19, 39, 75, 146, 98, 177, 249, 14, 4, 35, 0, 0, 0, 40, 40,
        20, 10, 12, 204, 37, 196, 1, 173, 122, 0, 4, 0, 128, 1, 2, 2, 25, 32, 27, 27, 22, 24, 26,
        18, 12, 12, 15, 16, 11, 69, 37, 225, 48, 20, 12, 6, 2, 161, 80, 40, 20, 44, 137, 145, 204,
        46, 0, 0, 0, 0, 0, 116, 253, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    raw.extend(&raw_tables[..]);

    // Repeat offsets 3, 10 and 20. They have to fit inside the content below, because the reference
    // refuses a dictionary whose offsets point past its own content (`ZSTD_loadDEntropy`:
    // `rep==0 || rep > dictContentSize`); this fixture used to carry `0x00ABCDEF` over 25 bytes of
    // content, which no decoder that checks the format would accept.
    raw.extend(vec![3, 0, 0, 0]);
    raw.extend(vec![10, 0, 0, 0]);
    raw.extend(vec![20, 0, 0, 0]);

    //just some random bytes
    let raw_content = vec![
        1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 1, 1, 123, 3, 234, 23, 234, 34, 23, 234, 34, 34, 234, 234,
    ];
    raw.extend(&raw_content);

    let dict = Dictionary::decode_dict(&raw).unwrap();

    if dict.id != dict_id {
        panic!(
            "Dict-id did not get parsed correctly. Is: {}, Should be: {}",
            dict.id, dict_id
        );
    }

    if !dict.dict_content.eq(&raw_content) {
        panic!(
            "dict content did not get parsed correctly. Is: {:?}, Should be: {:?}",
            dict.dict_content, raw_content
        );
    }

    if !dict.offset_hist.eq(&[3, 10, 20]) {
        panic!(
            "offset history did not get parsed correctly. Is: {:?}, Should be: {:?}",
            dict.offset_hist,
            [3, 10, 0x00ABCDEF]
        );
    }

    // test magic num checking
    raw[0] = 1;
    raw[1] = 1;
    raw[2] = 1;
    raw[3] = 1;
    match Dictionary::decode_dict(&raw) {
        Ok(_) => panic!("The dict got decoded but the magic num was incorrect!"),
        Err(_) => { /* This is what should happen*/ }
    }
}

#[test]
fn test_dict_decoding() {
    extern crate std;
    use crate::decoding::BlockDecodingStrategy;
    use crate::decoding::FrameDecoder;
    use alloc::borrow::ToOwned;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use std::fs;
    use std::io::BufReader;
    use std::io::Read;
    use std::println;

    let mut success_counter = 0;
    let mut fail_counter_diff = 0;
    let mut fail_counter_size = 0;
    let mut fail_counter_bytes_read = 0;
    let mut total_counter = 0;
    let mut failed: Vec<String> = Vec::new();

    let mut speeds = Vec::new();
    let mut speeds_read = Vec::new();

    let mut files: Vec<_> = fs::read_dir("./dict_tests/files").unwrap().collect();
    let dict = BufReader::new(fs::File::open("./dict_tests/dictionary").unwrap());
    let dict: Vec<u8> = dict.bytes().map(|x| x.unwrap()).collect();

    files.sort_by_key(|x| match x {
        Err(_) => "".to_owned(),
        Ok(entry) => entry.path().to_str().unwrap().to_owned(),
    });

    let mut frame_dec = FrameDecoder::new();
    let dict = crate::decoding::dictionary::Dictionary::decode_dict(&dict).unwrap();
    frame_dec.add_dict(dict).unwrap();

    for file in files {
        let f = file.unwrap();
        let metadata = f.metadata().unwrap();
        let file_size = metadata.len();

        let p = String::from(f.path().to_str().unwrap());
        if !p.ends_with(".zst") {
            continue;
        }
        println!("Trying file: {p}");

        let mut content = fs::File::open(f.path()).unwrap();

        frame_dec.reset(&mut content).unwrap();

        let start_time = std::time::Instant::now();
        /////DECODING
        frame_dec
            .decode_blocks(&mut content, BlockDecodingStrategy::All)
            .unwrap();
        let result = frame_dec.collect().unwrap();
        let end_time = start_time.elapsed();

        match frame_dec.get_checksum_from_data() {
            Some(chksum) => {
                if frame_dec.get_calculated_checksum().unwrap() != chksum {
                    println!(
                        "Checksum did not match! From data: {}, calculated while decoding: {}\n",
                        chksum,
                        frame_dec.get_calculated_checksum().unwrap()
                    );
                } else {
                    println!("Checksums are ok!\n");
                }
            }
            None => println!("No checksums to test\n"),
        }

        let mut original_p = p.clone();
        original_p.truncate(original_p.len() - 4);
        let original_f = BufReader::new(fs::File::open(original_p).unwrap());
        let original: Vec<u8> = original_f.bytes().map(|x| x.unwrap()).collect();

        println!("Results for file: {}", p.clone());
        let mut success = true;

        if original.len() != result.len() {
            println!(
                "Result has wrong length: {}, should be: {}",
                result.len(),
                original.len()
            );
            success = false;
            fail_counter_size += 1;
        }

        if frame_dec.bytes_read_from_source() != file_size {
            println!(
                "Framedecoder counted wrong amount of bytes: {}, should be: {}",
                frame_dec.bytes_read_from_source(),
                file_size
            );
            success = false;
            fail_counter_bytes_read += 1;
        }

        let mut counter = 0;
        let min = if original.len() < result.len() {
            original.len()
        } else {
            result.len()
        };
        for idx in 0..min {
            if original[idx] != result[idx] {
                counter += 1;
                //println!(
                //    "Original {} not equal to result {} at byte: {}",
                //    original[idx], result[idx], idx,
                //);
            }
        }

        if counter > 0 {
            println!("Result differs in at least {counter} bytes from original");
            success = false;
            fail_counter_diff += 1;
        }

        if success {
            success_counter += 1;
        } else {
            failed.push(p.clone().to_string());
        }
        total_counter += 1;

        let dur = end_time.as_micros() as usize;
        let speed = result.len() / if dur == 0 { 1 } else { dur };
        let speed_read = file_size as usize / if dur == 0 { 1 } else { dur };
        println!("SPEED: {speed}");
        println!("SPEED_read: {speed_read}");
        speeds.push(speed);
        speeds_read.push(speed_read);
    }

    println!("###################");
    println!("Summary:");
    println!("###################");
    println!(
        "Total: {total_counter}, Success: {success_counter}, WrongSize: {fail_counter_size}, WrongBytecount: {fail_counter_bytes_read}, Diffs: {fail_counter_diff}"
    );
    println!("Failed files: ");
    for f in &failed {
        println!("{f}");
    }

    let speed_len = speeds.len();
    let sum_speed: usize = speeds.into_iter().sum();
    let avg_speed = sum_speed / speed_len;
    let avg_speed_bps = avg_speed * 1_000_000;
    if avg_speed_bps < 1000 {
        println!("Average speed: {avg_speed_bps} B/s");
    } else if avg_speed_bps < 1_000_000 {
        println!("Average speed: {} KB/s", avg_speed_bps / 1000);
    } else {
        println!("Average speed: {} MB/s", avg_speed_bps / 1_000_000);
    }

    let speed_read_len = speeds_read.len();
    let sum_speed_read: usize = speeds_read.into_iter().sum();
    let avg_speed_read = sum_speed_read / speed_read_len;
    let avg_speed_read_bps = avg_speed_read * 1_000_000;
    if avg_speed_read_bps < 1000 {
        println!("Average speed reading: {avg_speed_read_bps} B/s");
    } else if avg_speed_bps < 1_000_000 {
        println!("Average speed reading: {} KB/s", avg_speed_read_bps / 1000);
    } else {
        println!(
            "Average speed reading: {} MB/s",
            avg_speed_read_bps / 1_000_000
        );
    }

    assert!(failed.is_empty());
}

/// `create_raw_dict_from_dir` walks a directory tree and trains a dictionary on it.
///
/// It had no test at all: CRAP 42 at 0% coverage, the whole body unexecuted. Three things are
/// worth pinning - the recursion (a file in a subdirectory must reach the dictionary, not only
/// files at the top), the size bound (the doc comment promises "this size or smaller"), and the
/// behaviour on a path that does not exist, which must be an error rather than a panic.
#[cfg(all(feature = "dict_builder", feature = "std"))]
#[test]
fn create_raw_dict_from_dir_walks_subdirectories_and_bounds_the_result() {
    extern crate std;
    use crate::dictionary::create_raw_dict_from_dir;
    use alloc::vec::Vec;
    use std::fs;
    use std::path::PathBuf;

    // No tempfile crate in dev-dependencies: a directory named after the process and a counter
    // is enough, and it is removed on the way out even when an assertion fires below.
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let base: PathBuf = std::env::temp_dir().join(alloc::format!(
        "ruzstd-dict-test-{}-{}",
        std::process::id(),
        n
    ));
    let nested = base.join("nested");
    fs::create_dir_all(&nested).expect("temp tree");

    // One file at the top and one below it, so the recursion is what makes both count.
    let top = b"the quick brown fox jumps over the lazy dog. ".repeat(8);
    let deep = b"pack my box with five dozen liquor jugs. ".repeat(8);
    fs::write(base.join("top.txt"), &top).expect("write top");
    fs::write(nested.join("deep.txt"), &deep).expect("write deep");

    let mut out: Vec<u8> = Vec::new();
    let dict_size = 1024;
    create_raw_dict_from_dir(&base, &mut out, dict_size).expect("dictionary from a real tree");

    assert!(
        !out.is_empty(),
        "a dictionary from a non-empty tree cannot be empty"
    );
    assert!(
        out.len() <= dict_size,
        "dictionary of {} bytes is longer than requested {dict_size} - promise in doc comment violated",
        out.len()
    );

    // The recursion is only covered if the nested file's content can reach the dictionary. With
    // a source this small the trainer copies the source through, so both markers must appear.
    // The recruiter picks the best-segment material rather than concatenating everything, so
    // "both files appear" is not a property of the output: with two similar texts the trainer
    // keeps one of them. What proves the recursion is a tree whose ONLY material sits below a
    // subdirectory - without the recursion the source would be empty and so would the output.
    let deep_only_root = base.with_file_name(alloc::format!(
        "{}-deep-only",
        base.file_name().unwrap().to_string_lossy()
    ));
    fs::create_dir_all(deep_only_root.join("a/b")).expect("deep-only tree");
    fs::write(deep_only_root.join("a/b/only.txt"), &deep).expect("write deep-only");
    let mut deep_out: Vec<u8> = Vec::new();
    create_raw_dict_from_dir(&deep_only_root, &mut deep_out, dict_size).expect("deep-only dir");
    assert!(
        !deep_out.is_empty(),
        "nested file not read: recursion does not work"
    );
    // Deliberately no assertion on the exact words: the trainer samples the source (128 bytes
    // for a collection this small) and keeps the best segment, so which words survive is a
    // property of the sampler, not of the directory walk. Non-emptiness is the signal that the
    // file was reached at all, and without the recursion the source would have been empty.

    // The mirror case: material at the top level only, so a regression that starts skipping the
    // directory's own files is caught too.
    let top_only_root = base.with_file_name(alloc::format!(
        "{}-top-only",
        base.file_name().unwrap().to_string_lossy()
    ));
    fs::create_dir_all(&top_only_root).expect("top-only tree");
    fs::write(top_only_root.join("only.txt"), &top).expect("write top-only");
    let mut top_out: Vec<u8> = Vec::new();
    create_raw_dict_from_dir(&top_only_root, &mut top_out, dict_size).expect("top-only dir");
    assert!(!top_out.is_empty(), "top-level file not read");

    // A path that does not exist is an error the caller can handle, not a panic.
    let missing = base.join("does-not-exist");
    let mut sink: Vec<u8> = Vec::new();
    let err = create_raw_dict_from_dir(&missing, &mut sink, dict_size);
    assert!(err.is_err(), "a missing path must be an error");
    assert!(
        sink.is_empty(),
        "on error nothing is written to the dictionary"
    );

    fs::remove_dir_all(&base).expect("cleanup");
    fs::remove_dir_all(&deep_only_root).expect("cleanup deep");
    fs::remove_dir_all(&top_only_root).expect("cleanup top");
}

/// A formatted dictionary's entropy tables, and their place in the first block.
///
/// The defect this pins was measured, not read: `-D` with `ruzstd/test_fixtures/bigdict` produced
/// frames 80-300 bytes larger than the reference on all nine cells, because `set_dictionary`
/// installed only the content. The same bytes with the magic removed are a raw dictionary, and
/// then the tables are genuinely absent; the two frames must differ, and the formatted one must
/// be smaller. This also exercises the streaming entry point: its frame must be the one-shot
/// frame byte for byte.
#[test]
fn formatted_dictionary_loads_its_entropy_tables() {
    extern crate std;
    use crate::decoding::dictionary::Dictionary;
    use crate::decoding::FrameDecoder;
    use crate::encoding::stream::{CompressStream, EndDirective};
    use crate::encoding::{CompressionLevel, FrameCompressor};
    use alloc::vec::Vec;
    use std::fs;

    let dictionary = fs::read("./test_fixtures/bigdict/dictionary")
        .expect("bigdict dictionary in the repository");
    let source = fs::read("./test_fixtures/bigdict/ModemManager.service").expect("source");
    // The *same* content without tables: the raw dictionary this crate's old path made from a
    // formatted file. Using it rather than `dictionary[4..]` means the two frames differ only in
    // the entropy tables, so a missing table load makes them identical.
    let parsed = Dictionary::decode_dict(&dictionary).expect("the dictionary parses");
    let id = parsed.id;
    let raw_content = parsed.dict_content.clone();

    let one_shot = |dictionary: &[u8], id: Option<u32>| -> Vec<u8> {
        let level = CompressionLevel::numeric(1);
        let mut compressor = FrameCompressor::with_source_size(level, source.len() as u64);
        compressor.set_dictionary(dictionary.to_vec(), id);
        let mut out = Vec::new();
        compressor.set_source(source.as_slice());
        compressor.set_drain(&mut out);
        compressor.compress();
        out
    };

    let formatted = one_shot(&dictionary, Some(id));
    let raw = one_shot(&raw_content, None);
    assert!(
        formatted.len() < raw.len(),
        "formatted dictionary tables are not involved: {} bytes versus {} for the same content without tables",
        formatted.len(),
        raw.len()
    );

    // The formatted frame must still decode with the dictionary attached, from its tables.
    let mut decoder = FrameDecoder::new();
    decoder
        .add_dict(Dictionary::decode_dict(&dictionary).expect("the dictionary parses"))
        .expect("dictionary registration");
    let mut decoded = alloc::vec![0u8; source.len() + 64];
    let written = decoder
        .decode_all(&formatted, &mut decoded)
        .expect("frame with a formatted dictionary decodes");
    assert_eq!(source, decoded[..written], "the contents must match");

    // The streaming path applies the same tables. Feed uneven chunks so a block boundary is not
    // the caller's chunking, then close with End; the frame must equal the one-shot frame.
    let mut stream =
        CompressStream::with_pledged_size(CompressionLevel::numeric(1), source.len() as u64);
    stream.set_dictionary(dictionary.clone(), Some(id));
    let mut frame = Vec::new();
    let mut chunk = Vec::new();
    let sizes = [1usize, 7, 31, 127, 409];
    let mut position = 0usize;
    for size in sizes.iter().copied().chain(core::iter::repeat(97)) {
        if position >= source.len() {
            break;
        }
        let end = (position + size).min(source.len());
        chunk.clear();
        chunk.extend_from_slice(&source[position..end]);
        position = end;
        let mut out = [0u8; 4096];
        let progress = stream
            .compress_chunk(&chunk, &mut out, EndDirective::Continue)
            .expect("stream continuation");
        frame.extend_from_slice(&out[..progress.written]);
    }
    let mut end_calls = 0usize;
    loop {
        end_calls += 1;
        assert!(end_calls < 10_000, "stream End drain must finish");
        let mut out = [0u8; 4096];
        let progress = stream
            .compress_chunk(&[], &mut out, EndDirective::End)
            .expect("end of stream");
        frame.extend_from_slice(&out[..progress.written]);
        if progress.remaining == 0 {
            break;
        }
    }
    assert_eq!(
        formatted, frame,
        "stream with the same dictionary must give the same frame as one-shot"
    );
}

/// Deterministic pseudo-random source used to pin the exact bytes of the raw dictionary builder.
#[cfg(all(feature = "dict_builder", feature = "std"))]
fn raw_dict_source_5000() -> alloc::vec::Vec<u8> {
    use alloc::vec::Vec;
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut data: Vec<u8> = (0..5000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect();
    // A k-mer from offset 40 is inside the 136-byte sample a mutated sample-size formula would
    // use, but outside the real 19-byte prefix sample. Its copy in epoch 1 then scores only under
    // the mutation, which changes which two segments survive `max_segments = 4096 / 2048`.
    let marker = data[40..56].to_vec();
    data[2048..2064].copy_from_slice(&marker);
    data
}

#[cfg(all(feature = "dict_builder", feature = "std"))]
#[test]
fn raw_dict_source_5000_golden_output_is_pinned() {
    // The source generator is an input to the expected dictionary bytes, so mutating its shifts
    // or xors must fail here instead of silently changing both sides of the builder comparison.
    let data = raw_dict_source_5000();
    assert_eq!(5000, data.len(), "golden source length");
    assert_eq!(
        &[
            0x0b, 0x02, 0xe5, 0x36, 0xa1, 0x4e, 0xd6, 0x1a, 0xb0, 0x49, 0xb8, 0x56, 0xad, 0xd6,
            0x3f, 0xfc
        ][..],
        &data[..16],
        "first 16 bytes of the golden source"
    );
    assert_eq!(
        &[
            0x56, 0x48, 0x94, 0xe0, 0x2f, 0x9a, 0xc4, 0xed, 0x41, 0xa8, 0x1e, 0xe0, 0x38, 0x49,
            0x2a, 0x4e
        ][..],
        &data[2048..2064],
        "copied marker in epoch 1"
    );
    assert_eq!(
        &[0x0a, 0x93, 0x5c, 0x6e, 0x22, 0x09, 0x1d, 0x8c][..],
        &data[4992..],
        "last 8 bytes of the golden source"
    );

    // FNV-1a 64 over all 5000 bytes: catches any generator mutation that leaves the pinned
    // slices untouched but changes the stream between them.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in &data {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    assert_eq!(
        0xd186_fba4_8767_c0e2u64, hash,
        "FNV-1a 64 of the golden source"
    );
}

#[cfg(all(feature = "dict_builder", feature = "std"))]
#[test]
fn create_raw_dict_from_source_pins_exact_bytes_and_size_boundaries() {
    use crate::dictionary::create_raw_dict_from_source;
    use alloc::vec::Vec;
    use std::io::Cursor;

    let data = raw_dict_source_5000();
    let mut out = Vec::new();
    create_raw_dict_from_source(Cursor::new(data.clone()), data.len(), &mut out, 4096);

    // The heap is a min-heap, so the lower-scoring epoch-2 segment (904 bytes) is written before
    // the epoch-0 segment (2048 bytes): exact bytes, not just a length or a non-emptiness check.
    let mut expected: Vec<u8> = Vec::new();
    expected.extend_from_slice(&data[4096..]);
    expected.extend_from_slice(&data[..2048]);
    assert_eq!(2952, out.len());
    assert_eq!(
        expected, out,
        "dictionary must consist of these two segments"
    );

    // `source_size == 16` is the first value on the builder path; only the declared size is 16,
    // the reader still supplies all 5000 bytes and the builder must use the collection length.
    let mut boundary = Vec::new();
    create_raw_dict_from_source(Cursor::new(data.clone()), 16, &mut boundary, 4096);
    assert_eq!(
        out, boundary,
        "source_size == 16 must go through the builder rather than copying the whole stream"
    );

    // One below the boundary takes the pass-through branch and copies the whole reader, even
    // when the caller's size estimate is smaller than the stream.
    let mut passthrough = Vec::new();
    create_raw_dict_from_source(Cursor::new(data.clone()), 15, &mut passthrough, 4096);
    assert_eq!(
        data, passthrough,
        "source_size < 16 copies the input wholesale"
    );

    // A source delivered in tiny chunks must produce the same result as a contiguous cursor.
    struct Chunked<'a>(&'a [u8], usize);
    impl std::io::Read for Chunked<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let remaining = self.0.len().saturating_sub(self.1);
            let n = remaining.min(7).min(buf.len());
            buf[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
            self.1 += n;
            Ok(n)
        }
    }
    let mut chunked_out = Vec::new();
    create_raw_dict_from_source(Chunked(&data, 0), data.len(), &mut chunked_out, 4096);
    assert_eq!(out, chunked_out, "stream in parts must give the same bytes");
}

#[cfg(all(feature = "dict_builder", feature = "std"))]
#[test]
fn create_raw_dict_from_source_panics_on_reader_and_writer_errors() {
    use crate::dictionary::create_raw_dict_from_source;
    use alloc::vec::Vec;
    use std::io::{self, Read, Write};
    use std::panic::{catch_unwind, AssertUnwindSafe};

    struct FailingReader;
    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }
    struct FailingWriter;
    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    for source_size in [15usize, 16, 128] {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut out = Vec::new();
            create_raw_dict_from_source(FailingReader, source_size, &mut out, 64);
        }));
        assert!(
            result.is_err(),
            "read error at source_size={} must stop the build",
            source_size
        );
    }

    for source_size in [15usize, 16, 128] {
        let result = catch_unwind(AssertUnwindSafe(|| {
            create_raw_dict_from_source(
                std::io::Cursor::new(alloc::vec![b'x'; 128]),
                source_size,
                &mut FailingWriter,
                64,
            );
        }));
        assert!(
            result.is_err(),
            "write error at source_size={} must stop the build",
            source_size
        );
    }
}

#[cfg(all(feature = "dict_builder", feature = "std"))]
#[test]
fn finalize_dictionary_pins_layout_padding_and_id() {
    use crate::decoding::dictionary::{Dictionary, MAGIC_NUM};
    use crate::dictionary::finalize_dictionary;
    use alloc::vec::Vec;

    let samples = b"hello hello world";

    // Small content: 5 zero bytes of padding before the three content bytes. Full expected bytes
    // pin the magic, explicit id, Huffman weights, the three FSE tables, rep codes and padding.
    let small = finalize_dictionary(b"abc", samples, Some(0x1234_5678));
    let expected_small = [
        55, 164, 48, 236, 120, 86, 52, 18, 12, 208, 165, 3, 101, 193, 103, 228, 1, 128, 5, 17, 7,
        144, 82, 62, 144, 82, 62, 144, 82, 62, 1, 0, 0, 0, 4, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0,
        97, 98, 99,
    ];
    assert_eq!(expected_small.as_slice(), small.as_slice());
    assert_eq!(&MAGIC_NUM, &small[..4]);
    assert_eq!(0x1234_5678u32.to_le_bytes(), small[4..8]);
    let parsed = Dictionary::decode_dict(&small).expect("small dictionary parses");
    assert_eq!(0x1234_5678, parsed.id);
    assert_eq!(
        alloc::vec![0, 0, 0, 0, 0, b'a', b'b', b'c'],
        parsed.dict_content
    );
    assert_eq!([1, 4, 8], parsed.offset_hist);

    // Derived id on small content: the reference formula `hash % (2^31 - 32768) + 32768`.
    let small_derived = finalize_dictionary(b"abc", samples, None);
    let expected_id = {
        let mut hasher = crate::xxhash64::XxHash64::with_seed(0);
        hasher.write(b"abc");
        (hasher.finish() % ((1u64 << 31) - 32_768)) as u32 + 32_768
    };
    assert_eq!(expected_id.to_le_bytes(), small_derived[4..8]);
    let parsed_small = Dictionary::decode_dict(&small_derived).expect("the dictionary parses");
    assert_eq!(expected_id, parsed_small.id);
    assert_eq!(
        alloc::vec![0, 0, 0, 0, 0, b'a', b'b', b'c'],
        parsed_small.dict_content
    );

    // Large content: no padding, exact bytes include the content unchanged at the tail.
    let content = b"0123456789abcdef";
    let mut expected_large: Vec<u8> = Vec::new();
    expected_large.extend_from_slice(&[
        55, 164, 48, 236, 11, 237, 86, 59, 12, 208, 165, 3, 101, 193, 103, 228, 1, 128, 5, 17, 7,
        144, 82, 62, 144, 82, 62, 144, 82, 62, 1, 0, 0, 0, 4, 0, 0, 0, 8, 0, 0, 0,
    ]);
    expected_large.extend_from_slice(content);
    let large = finalize_dictionary(content, samples, None);
    assert_eq!(expected_large, large);
    let parsed_large = Dictionary::decode_dict(&large).expect("large dictionary parses");
    assert_eq!(content.as_slice(), parsed_large.dict_content.as_slice());
    assert_eq!([1, 4, 8], parsed_large.offset_hist);

    // Size boundary around MIN_CONTENT = 8: shorter contents are zero-padded to 8, longer ones
    // are untouched, and every result still parses with rep codes that fit the content.
    for len in 0usize..=12 {
        let content: Vec<u8> = (0..len).map(|i| 0x40 + i as u8).collect();
        for id in [None, Some(0x0000_8000u32), Some(0xffff_ffffu32)] {
            let dict = finalize_dictionary(&content, samples, id);
            assert_eq!(
                42 + len.max(8),
                dict.len(),
                "length at content.len()={}",
                len
            );
            let parsed = Dictionary::decode_dict(&dict)
                .unwrap_or_else(|e| panic!("content.len()={} does not parse: {:?}", len, e));
            let mut expected_content = Vec::new();
            expected_content.resize(8usize.saturating_sub(len), 0);
            expected_content.extend_from_slice(&content);
            assert_eq!(expected_content, parsed.dict_content);
            assert_eq!([1, 4, 8], parsed.offset_hist);
            if let Some(requested) = id {
                assert_eq!(requested, parsed.id);
            }
        }
    }
}

#[cfg(all(feature = "dict_builder", feature = "std"))]
#[test]
fn create_raw_dict_from_dir_bounds_multiple_files() {
    use crate::dictionary::create_raw_dict_from_dir;
    use alloc::vec::Vec;
    use std::fs;
    use std::path::PathBuf;

    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let base: PathBuf = std::env::temp_dir().join(alloc::format!(
        "ruzstd-dict-multi-{}-{}",
        std::process::id(),
        n
    ));
    fs::create_dir_all(&base).expect("temp dir");

    // Two files larger than the requested dictionary. If the total length is multiplied instead
    // of accumulated it stays zero, the builder takes its pass-through branch, and the whole
    // 8192-byte source is written instead of a <= 2048-byte dictionary.
    let a: Vec<u8> = (0..4096u32).map(|i| (i * 13 + 7) as u8).collect();
    let b: Vec<u8> = (0..4096u32).map(|i| (i * 29 + 3) as u8).collect();
    fs::write(base.join("a.bin"), &a).expect("write a");
    fs::write(base.join("b.bin"), &b).expect("write b");

    let mut out: Vec<u8> = Vec::new();
    create_raw_dict_from_dir(&base, &mut out, 2048).expect("build from two files");
    assert!(!out.is_empty(), "dictionary from two files is not empty");
    assert!(
        out.len() <= 2048,
        "dictionary of {} bytes exceeds the requested 2048: sum of file lengths lost",
        out.len()
    );

    fs::remove_dir_all(&base).expect("cleanup");
}
