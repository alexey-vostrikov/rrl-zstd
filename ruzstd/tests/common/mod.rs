//! Test-only helpers shared by the integration tests.

#![allow(dead_code)] // each test binary uses a different subset

pub mod datagen;
pub mod reference;

use std::sync::mpsc;
use std::time::Duration;

/// Deadline wrapper for a test body: a mutation that turns a progress loop into a spin would
/// otherwise hang the whole suite until cargo-mutants' 300 s cap (TIMEOUT instead of CAUGHT).
/// A timeout exits the test process with 101; a panic is re-raised unchanged.
pub fn with_deadline<T, F>(what: &'static str, seconds: u64, f: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = sender.send(result);
    });
    match receiver.recv_timeout(Duration::from_secs(seconds)) {
        Ok(Ok(value)) => value,
        Ok(Err(payload)) => std::panic::resume_unwind(payload),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            eprintln!("{what}: did not finish within {seconds} s (deadline)");
            std::process::exit(101);
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("{}: worker thread sent no result", what)
        }
    }
}
