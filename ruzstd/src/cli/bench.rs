//! `-b`: the benchmark mode of `programs/benchzstd.c`.
//!
//! This file is filled in by the next commits: the mode exists so the argument parser can stop
//! refusing `-b`, and the measurement itself comes with the implementation.
use std::path::PathBuf;

use crate::args::Options;

/// A failure in the benchmark, in the reference's numbered form.
pub struct BenchError {
    pub code: u32,
    pub message: String,
}

/// Run `-b` over the name list.
pub fn run(_options: &Options, _files: &[PathBuf]) -> Result<(), BenchError> {
    Ok(())
}
