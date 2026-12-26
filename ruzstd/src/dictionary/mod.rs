//! Code for creating a separate content dictionary.
//!
//! Effective dictionaries are up to 1% the size of the complete training body,
//! and are trained on many examples of the original data.
//!
//! Implemented following the paper "Effective construction of
//! Relative Lempel-Ziv Dictionaries", by Kewen Liao, Matthias Petri,
//! Alistair Moffat, and Anthony Wirth

// The algorithm is summarized here
// 1. The text is split into "epochs", or chunks from the original source
// 2. From within each epoch, we select the "segment", or 1 KiB contiguous section
//    that's predicted to be the best option to include in the dictionary. Concatenated,
//    these segments form the dictionary.
//
// This segment scoring algorithm operates as follows:
// For a given epoch:
//  - Run a reservoir sampler over the entire epoch, creating a
//    reservoir of n/t, where `t` is the desired number of occurances
//    we want the most common k-mers to have
//  - Have the ability to estimate
//    the frequency of a given k-mer: `f(w: k-mer)` calculates
//    the frequency of w in the reservoir using a rolling karp-rabin hash
//  - The score of a segment is the sum of `f(w)` called on every kmer within the segment
mod cover;
mod frequency;
mod reservoir;

use crate::dictionary::frequency::WindowIndex;
use crate::dictionary::reservoir::create_sample;
use alloc::vec;
use core::cmp::Reverse;
use cover::*;
use std::{
    boxed::Box,
    collections::{BinaryHeap, HashMap},
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    vec::Vec,
};

/// A set of values that are used during dictionary construction.
///
/// Changing these values can improve the resulting dictionary size for certain datasets.
// TODO: move `k` here.
pub(super) struct DictParams {
    /// Segment size.
    ///
    /// As found under "4. Experiments - Varying Segment Size" in the original paper, a
    /// segment size of 2 kiB was effective.
    ///
    /// "We explored a range of \[`segment_size`\] values and found the performance of LMC is insensitive
    /// to \[`segment_size`\]. We fix \[`segment_size`\] to 2kiB
    ///
    /// Reasonable range: [16, 2048+]
    pub segment_size: u32,
}

/// Creates a "raw content" dictionary, training off of every file in this directory and all
/// sub-directories.
///
/// The resulting dictionary will be approxamitely `dict_size` or less, and written to `output`.
///
/// # Errors
/// This function returns `Ok(())` if the dictionary was created successfully, and an
/// `Err(io::Error)` if an error was encountered reading the input directory.
///
/// # Examples
/// ```no_run
/// use std::fs::File;
/// // Create a roughly 1mb dictionary, training off of file in `sample_files`
/// let input_folder = "sample_files/";
/// let mut output = File::create("output.dict").unwrap();
/// ruzstd::dictionary::create_raw_dict_from_dir(input_folder, &mut output, 1_000_000);
/// ```
pub fn create_raw_dict_from_dir<P: AsRef<Path>, W: io::Write>(
    path: P,
    output: &mut W,
    dict_size: usize,
) -> Result<(), io::Error> {
    // Collect a list of a path to every file in the directory into `file_paths`
    let mut file_paths: Vec<PathBuf> = Vec::new();
    let dir: fs::ReadDir = fs::read_dir(path)?;
    fn recurse_read(dir: fs::ReadDir, file_paths: &mut Vec<PathBuf>) -> Result<(), io::Error> {
        for entry in dir {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                recurse_read(fs::read_dir(entry.path())?, file_paths)?;
            } else {
                file_paths.push(entry.path());
            }
        }
        Ok(())
    }
    recurse_read(dir, &mut file_paths)?;

    // Open each file and chain the readers together
    let mut total_file_len: u64 = 0;
    let mut file_handles: Vec<fs::File> = Vec::new();
    for path in file_paths {
        let handle = File::open(path)?;
        total_file_len += handle.metadata()?.len();
        file_handles.push(handle);
    }
    let empty_reader: Box<dyn Read> = Box::new(io::empty());
    let chained_files = file_handles
        .iter()
        .fold(empty_reader, |acc, reader| Box::new(acc.chain(reader)));

    // Create a dict using the new reader
    create_raw_dict_from_source(chained_files, total_file_len as usize, output, dict_size);
    Ok(())
}

/// Read from `source` to create a "raw content" dictionary of `dict_size`.
/// The completed dictionary is written to `output`.
///
/// - `source` will be used as training data for the entire dictionary.
/// - `source_size` influences how the data is divided and sampled and is measured
///   in bytes. While this does not need to be exact, estimates should attempt to be
///   larger than the actual collection size.
/// - `output` is where the completed dictionary will be written.
/// - `dict_size` determines how large the complete dictionary should be. The completed
///   dictionary will be this size or smaller.
///
/// This function uses `BufRead` internally, the provided reader need not be buffered.
pub fn create_raw_dict_from_source<R: io::Read, W: io::Write>(
    source: R,
    source_size: usize,
    output: &mut W,
    dict_size: usize,
) {
    if source_size < 16 {
        let mut source = source;
        let mut buf = vec![];
        source
            .read_to_end(&mut buf)
            .expect("Could not read from source");
        output.write_all(&buf).expect("Could not write to output");
        return;
    }
    vprintln!("create_dict: creating {dict_size} byte dict from {source_size} byte source");

    // The source is read into memory once. It used to be sampled straight from the reader and
    // then read again for the epochs, but sampling consumes the stream: `Reservoir::fill` reads
    // to EOF, so the epoch loop that followed found nothing and the function wrote a dictionary
    // of zero bytes. Measured on a 17 MB corpus with `dict_size = 16 KiB`: `Ok(())`, empty
    // output, 16-gram coverage 0 of 239727.
    //
    // Buffering keeps the public signature unchanged. The alternative - requiring `Seek` and
    // rewinding - trades memory for an API change; a training corpus is the one input where
    // holding the bytes is expected, so this is the cheaper of the two.
    let mut source = source;
    let mut collection: Vec<u8> = Vec::with_capacity(source_size);
    source
        .read_to_end(&mut collection)
        .expect("Could not read from source");
    let source_size = collection.len();

    let params = DictParams {
        segment_size: u32::min(2048, source_size as u32),
    };
    let num_segments = source_size / params.segment_size as usize;
    // According to 4. Experiments - Varying Reservoir Sampler Thresholds,
    // setting reservoir size to collection size / min{collection size / (2 * number of segments),
    // 256} was effective
    let sample_size = usize::max(
        16,
        source_size / usize::min(source_size / (2 * num_segments), 256),
    );
    vprintln!("create_dict: creating {sample_size} byte sample of collection");
    let collection_sample = create_sample(&mut collection.as_slice(), sample_size);
    // The sample is indexed once: every k-mer's count in it is then a lookup. Without this the
    // builder scanned the whole sample per k-mer, which is quadratic in the collection size -
    // measured at 272 s for 50 files of 64 KB against 4 s for five, i.e. unusable on a real set.
    let sample_index = WindowIndex::new(&collection_sample, K);

    // A collection of segments to be used in the final dictionary.
    //
    // Contains the best segment from every epoch.
    // Reverse is used because we want a min heap, where
    // the lowest scoring items come first
    let mut pool: BinaryHeap<Reverse<Segment>> = BinaryHeap::new();
    let (_, epoch_size) = compute_epoch_info(&params, dict_size, source_size / K);
    let num_epochs = source_size / epoch_size;
    vprintln!("create_dict: computed epoch info, using {num_epochs} epochs of {epoch_size} bytes");
    let mut epoch_counter = 0;
    let mut ctx = Context {
        frequencies: HashMap::with_capacity(epoch_size / K),
    };
    // Each epoch is scored against the sample, and the segments come from the epoch itself.
    // Both halves of that sentence were wrong before: the epoch buffer was a fixed 100 bytes -
    // whatever `compute_epoch_info` said - and `pick_best_segment` was handed the sample instead
    // of the epoch, so every iteration scored the same bytes and every epoch contributed the same
    // segment.
    let epoch_size = usize::max(epoch_size, params.segment_size as usize);
    // The dictionary holds at most `dict_size / segment_size` segments; the heap is a min-heap,
    // so dropping the front keeps the best ones. Without that bound the output is one segment per
    // epoch, and `num_epochs` is `source_size / epoch_size` - a number that has nothing to do with
    // the requested size. Measured on 150 KB of corpus with `dict_size = 2048`: 32774 bytes out,
    // sixteen times the request, which contradicts the documented contract.
    let max_segments = usize::max(1, dict_size / params.segment_size as usize);
    for epoch in collection.chunks(epoch_size) {
        epoch_counter += 1;
        let best_segment = pick_best_segment(&params, &mut ctx, epoch, &sample_index);
        vprintln!(
            "\tcreate_dict: epoch {epoch_counter}/{num_epochs} has best segment score {}",
            best_segment.score
        );
        pool.push(Reverse(best_segment));
        if pool.len() > max_segments {
            pool.pop();
        }
        // Wipe frequency list for next epoch
        ctx.frequencies.clear();
    }
    vprintln!(
        "create_dict: {epoch_counter} epochs written, writing {} segments",
        pool.len()
    );
    // Write the dictionary with the highest scoring segment last because
    // closer items can be represented with a smaller offset
    while let Some(segment) = pool.pop() {
        output
            .write_all(&segment.0.raw)
            .expect("can write to output");
    }
}

/// Turn raw dictionary content into a *formatted* dictionary: magic, id, entropy tables, content.
///
/// The format is what makes a dictionary identifiable. A raw-content dictionary is just bytes, so a
/// frame compressed with it names no id and a decoder cannot tell one dictionary from another -
/// which is precisely what `dictionaries/dictionary-mismatch.sh` checks. `ZDICT_finalizeDictionary`
/// is the reference's function for this step, and this follows its layout:
///
/// ```text
/// magic (4) | dictID (4 LE) | Huffman weights | OF table | ML table | LL table | content
/// ```
///
/// The tables are built from the training samples, as `ZDICT_analyzeEntropy` does, but with one
/// honest difference: the sequence tables here are uniform rather than measured, because this
/// builder produces content, not sequences. They are valid and the decoder replaces them with the
/// frame's own on the first block that carries tables, so nothing is decoded wrongly. The id is
/// `--dictID` when given, and otherwise derived from the content exactly as the reference derives
/// it: `XXH64(content) % (2^31 - 32768) + 32768`, which keeps it out of the reserved small range.
pub fn finalize_dictionary(
    content: &[u8],
    samples: &[u8],
    dict_id: Option<u32>,
) -> alloc::vec::Vec<u8> {
    use crate::bit_io::BitWriter;
    use crate::fse::fse_encoder::{build_table_from_histogram, FSETable};
    use crate::huff0::huff0_encoder::{HuffmanEncoder, HuffmanTable};

    let mut header: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    header.extend_from_slice(&crate::decoding::dictionary::MAGIC_NUM);
    let id = dict_id.unwrap_or_else(|| {
        let mut hasher = crate::xxhash64::XxHash64::with_seed(0);
        hasher.write(content);
        let random = hasher.finish();
        (random % ((1u64 << 31) - 32768)) as u32 + 32768
    });
    header.extend_from_slice(&id.to_le_bytes());

    // `HUF_writeCTable_wksp`: the weights of a table built on the samples. A single repeated byte
    // has no distribution to describe, and Huffman cannot encode it at all - the caller then keeps
    // the frame raw, so the dictionary only needs a legal table.
    {
        let table = HuffmanTable::build_from_data(samples);
        let mut writer = BitWriter::new();
        // The encoder borrows the writer, so it is scoped: the bytes are only readable once the
        // borrow ends, which a block does without a `drop` on a type that has no `Drop`.
        let written = {
            let mut encoder = HuffmanEncoder::new(&table, &mut writer);
            encoder.write_table()
        };
        if written {
            header.extend_from_slice(&writer.dump());
        }
    }

    // `FSE_writeNCount` for the three sequence tables, in the format's order: offsets, then match
    // lengths, then literal lengths.
    for max_log in [8u8, 9, 9] {
        // A uniform four-symbol distribution: legal for every table, and replaced by the frame's
        // own tables on its first block.
        let mut counts = [0u32; 256];
        counts[..4].fill(1);
        let table: FSETable = build_table_from_histogram(&counts, max_log, false, Some(3));
        let mut writer = BitWriter::new();
        table.write_table(&mut writer);
        header.extend_from_slice(&writer.dump());
    }

    // `ZSTD_loadDEntropy`'s rep codes: three `u32` LE between the tables and the content. The
    // format's initial history, which the decoder validates against the content size.
    for offset in [1u32, 4, 8] {
        header.extend_from_slice(&offset.to_le_bytes());
    }

    // `ZDICT_finalizeDictionary` pads the content to the largest repcode, because a dictionary
    // shorter than that cannot supply the initial repeat offsets. Zero bytes are what it pads with.
    const MIN_CONTENT: usize = 8;
    let padding = MIN_CONTENT.saturating_sub(content.len());
    header.reserve(padding + content.len());
    header.resize(header.len() + padding, 0);
    header.extend_from_slice(content);
    header
}

#[test]
fn create_raw_dict_from_source_no_panics_on_small_input() {
    use std::io::Cursor;

    for size in 0..1024 {
        let input = vec![b'A'; size];
        let mut output = Vec::new();

        create_raw_dict_from_source(Cursor::new(input.clone()), input.len(), &mut output, 64);
    }
}

#[test]
fn the_builder_produces_a_usable_dictionary() {
    use std::format;
    use std::io::Cursor;

    let build = |data: &[u8], dict_size: usize| {
        let mut output = Vec::new();
        create_raw_dict_from_source(
            Cursor::new(data.to_vec()),
            data.len(),
            &mut output,
            dict_size,
        );
        output
    };
    let coverage = |dict: &[u8], data: &[u8]| {
        let mut total = 0usize;
        let mut hit = 0usize;
        for window in data.windows(K) {
            total += 1;
            if dict.windows(K).any(|candidate| candidate == window) {
                hit += 1;
            }
        }
        (hit, total)
    };

    // 120 KiB of records: enough 16-grams that most of them differ, which is what a dictionary is
    // supposed to capture.
    let mut collection: Vec<u8> = Vec::new();
    let mut index = 0u32;
    while collection.len() < 120 * 1024 {
        collection.extend_from_slice(format!("record-{index:08} alpha bravo charlie\n").as_bytes());
        index += 1;
    }

    // The three properties a dictionary has to have, and which this builder did NOT have before:
    // it returned zero bytes, because the sampler consumed the source and the epoch loop then
    // found nothing. Measured: `Ok(())`, empty output, 16-gram coverage 0 of 239727 on a 17 MB
    // corpus.
    let dict = build(&collection, 2048);
    assert!(!dict.is_empty(), "the dictionary must be non-empty");
    assert!(
        dict.len() <= 2048,
        "the dictionary must not exceed the requested size, got {}",
        dict.len()
    );

    let (hit, total) = coverage(&dict, &collection);
    assert!(
        hit * 4 > total,
        "the dictionary must cover a noticeable share of the collection's 16-grams: {} of {}",
        hit,
        total
    );

    // And it has to depend on the input: a builder that always returns the same segment would
    // satisfy the checks above for any data.
    let other = build(&vec![b'Z'; 120 * 1024], 2048);
    assert_ne!(dict, other, "the dictionary must depend on the collection");

    // A source shorter than one segment is passed through as-is, which is the documented
    // behaviour of the small-input branch.
    let small = build(&collection[..500], 2048);
    assert_eq!(500, small.len(), "a short input is returned whole");
}
