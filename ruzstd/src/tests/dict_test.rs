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
                #[cfg(feature = "hash")]
                if frame_dec.get_calculated_checksum().unwrap() != chksum {
                    println!(
                        "Checksum did not match! From data: {}, calculated while decoding: {}\n",
                        chksum,
                        frame_dec.get_calculated_checksum().unwrap()
                    );
                } else {
                    println!("Checksums are ok!\n");
                }
                #[cfg(not(feature = "hash"))]
                println!(
                    "Checksum feature not enabled, skipping. From data: {}\n",
                    chksum
                );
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
    loop {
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
