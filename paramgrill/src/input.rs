//! What gets compressed: the files or the generated sample, cut into blocks the way the reference
//! cuts them.
//!
//! The reference benches a list of blocks, not a list of files. Without `-B` a block is a whole
//! file and, without `-s`, all files are one buffer - so "one line" means "one block set". With
//! `-B#` every file is cut at `#` bytes and the last block of each file is short, which is the
//! arrangement `ZSTD_compressBound` and the frame overhead are paid per block rather than per file.
//!
//! Keeping this separate from measurement is deliberate: `-B` changing the numbers is the whole
//! acceptance for that flag, and it can only be seen if the block set is a value one can print.

use std::fs;

use crate::datagen;

/// The reference's sample: 10 MB, the name it prints.
pub const SAMPLE_SIZE: usize = 10 * 1024 * 1024;

/// One benchmark job: the blocks to compress and what to call the result.
#[derive(Debug)]
pub struct Job {
    /// Printed before the row when the input was generated rather than read.
    pub banner: Option<String>,
    /// The label a total row carries.
    pub label: String,
    pub blocks: Vec<Vec<u8>>,
}

impl Job {
    pub fn raw_len(&self) -> u64 {
        self.blocks.iter().map(|block| block.len() as u64).sum()
    }

    pub fn block_sizes(&self) -> String {
        let mut sizes: Vec<String> = self.blocks.iter().map(|b| b.len().to_string()).collect();
        if sizes.len() > 6 {
            sizes.truncate(5);
            sizes.push(format!("… ({} blocks)", self.blocks.len()));
        }
        sizes.join(", ")
    }
}

/// The generated sample, cut by `block_size` if one was asked for.
pub fn sample(compressibility_percent: u32, block_size: Option<usize>) -> Result<Job, String> {
    if compressibility_percent == 0 || compressibility_percent > 100 {
        return Err(format!(
            "-P{compressibility_percent}: compressibility is a percentage in 1..=100"
        ));
    }
    let data = datagen::generate(SAMPLE_SIZE, compressibility_percent as f64 / 100.0, 0)?;
    Ok(Job {
        banner: Some(format!(
            "using Sample {}MB {compressibility_percent}%:",
            SAMPLE_SIZE / (1024 * 1024)
        )),
        label: format!("Sample {}MB", SAMPLE_SIZE / (1024 * 1024)),
        blocks: split(data, block_size),
    })
}

/// The files as one buffer, cut by `block_size`.
///
/// Without `-B` this is the reference's combined run: every file concatenated into one block, so
/// the row describes the whole set rather than any one file.
pub fn combined(paths: &[String], block_size: Option<usize>) -> Result<Job, String> {
    let mut data = Vec::new();
    for path in paths {
        let bytes = fs::read(path).map_err(|error| format!("cannot read {path}: {error}"))?;
        data.extend_from_slice(&bytes);
    }
    if data.is_empty() {
        return Err("the inputs hold no data".to_string());
    }
    Ok(Job {
        banner: None,
        label: format!(
            "{} file{}",
            paths.len(),
            if paths.len() == 1 { "" } else { "s" }
        ),
        blocks: split(data, block_size),
    })
}

/// One job per file, which is the reference's `-s`.
pub fn separate(paths: &[String], block_size: Option<usize>) -> Result<Vec<Job>, String> {
    let mut jobs = Vec::with_capacity(paths.len());
    for path in paths {
        let data = fs::read(path).map_err(|error| format!("cannot read {path}: {error}"))?;
        if data.is_empty() {
            return Err(format!("{path} is empty"));
        }
        jobs.push(Job {
            banner: None,
            label: path.clone(),
            blocks: split(data, block_size),
        });
    }
    Ok(jobs)
}

/// Cut `data` into blocks of `block_size`, or leave it as one block.
fn split(data: Vec<u8>, block_size: Option<usize>) -> Vec<Vec<u8>> {
    match block_size {
        None => vec![data],
        Some(size) => data.chunks(size).map(|chunk| chunk.to_vec()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `-B` has to change the block set, or the flag is decorative: acceptance for `ZSTD-3.3`.
    #[test]
    fn a_block_size_cuts_the_input_and_keeps_the_tail_short() {
        let data: Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
        let blocks = split(data.clone(), Some(4096));
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].len(), 4096);
        assert_eq!(blocks[1].len(), 4096);
        assert_eq!(blocks[2].len(), 1808, "the last block is what is left");
        let rejoined: Vec<u8> = blocks.concat();
        assert_eq!(rejoined, data, "cutting must not lose a byte");
    }

    #[test]
    fn without_a_block_size_the_input_is_one_block() {
        let blocks = split(vec![7u8; 5000], None);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].len(), 5000);
    }

    /// A block size larger than the input still yields exactly one block, not a panic and not an
    /// empty set.
    #[test]
    fn an_oversized_block_size_is_harmless() {
        let blocks = split(vec![1u8; 100], Some(4096));
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].len(), 100);
    }

    #[test]
    fn the_sample_is_the_reference_size() {
        let job = sample(50, None).unwrap();
        assert_eq!(job.raw_len(), SAMPLE_SIZE as u64);
        assert!(job.banner.unwrap().contains("Sample 10MB 50%"));
    }

    #[test]
    fn a_percentage_outside_the_range_is_refused() {
        assert!(sample(0, None).unwrap_err().contains("1..=100"));
        assert!(sample(101, None).unwrap_err().contains("1..=100"));
    }
}
