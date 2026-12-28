//! Unit tests for the encoding module's trait defaults, checksum, and error surface.
//!
//! These pin the observable behaviour of the default `Matcher` methods (not the overrides in
//! `MatchGeneratorDriver`), the exact XXH64 low words the frame checksum stores, and the error
//! chain exposed by `EncodingError`.

use alloc::vec;
use alloc::vec::Vec;

use super::{
    content_checksum, CompressionLevel, ContentChecksum, MatchGeneratorDriver, Matcher, Sequence,
};
use crate::encoding::parameters::CompressionParameters;

/// A matcher with no search of its own: it implements only the required methods and records the
/// calls the default trait methods are supposed to route through it.
struct RecordingMatcher {
    space: Vec<u8>,
    resets: Vec<CompressionLevel>,
    seeds: Vec<Vec<u8>>,
}

impl RecordingMatcher {
    fn new() -> Self {
        Self {
            space: Vec::new(),
            resets: Vec::new(),
            seeds: Vec::new(),
        }
    }
}

impl Matcher for RecordingMatcher {
    fn get_next_space(&mut self) -> Vec<u8> {
        Vec::new()
    }

    fn get_last_space(&mut self) -> &[u8] {
        &self.space
    }

    fn commit_space(&mut self, space: Vec<u8>) {
        self.space = space;
    }

    fn skip_matching(&mut self) {}

    fn start_matching(&mut self, _handle_sequence: impl for<'a> FnMut(Sequence<'a>)) {}

    fn reset(&mut self, level: CompressionLevel) {
        self.resets.push(level);
    }

    fn window_size(&self) -> u64 {
        0
    }

    fn seed_dictionary(&mut self, content: &[u8]) {
        self.seeds.push(content.to_vec());
    }
}

/// A matcher that overrides `reset_with_parameters` to prove `reset_for_frame`'s default routes
/// through it (with the same parameters, level and ignored `keep_flat_window` flag) rather than
/// skipping the reset or calling `reset` directly.
struct RoutingMatcher {
    calls: Vec<(CompressionParameters, CompressionLevel)>,
}

impl Matcher for RoutingMatcher {
    fn get_next_space(&mut self) -> Vec<u8> {
        Vec::new()
    }

    fn get_last_space(&mut self) -> &[u8] {
        &[]
    }

    fn commit_space(&mut self, _space: Vec<u8>) {}

    fn skip_matching(&mut self) {}

    fn start_matching(&mut self, _handle_sequence: impl for<'a> FnMut(Sequence<'a>)) {}

    fn reset(&mut self, _level: CompressionLevel) {
        panic!("the default reset_for_frame must call reset_with_parameters, not reset");
    }

    fn reset_with_parameters(
        &mut self,
        parameters: &CompressionParameters,
        level: CompressionLevel,
    ) {
        self.calls.push((*parameters, level));
    }

    fn window_size(&self) -> u64 {
        0
    }
}

#[test]
fn matcher_defaults_report_block_size_and_job_ldm() {
    let matcher = RecordingMatcher::new();
    assert_eq!(matcher.block_size(), 131_072);
    assert_eq!(matcher.block_size(), 1024 * 128);
    assert!(!matcher.job_ldm_applies());
}

#[test]
fn matcher_default_resets_fall_back_to_the_level() {
    let mut matcher = RecordingMatcher::new();
    let parameters = CompressionParameters::from_level(CompressionLevel::Best);

    matcher.reset_with_parameters(&parameters, CompressionLevel::Fastest);
    assert_eq!(matcher.resets, vec![CompressionLevel::Fastest]);

    matcher.reset_for_frame(&parameters, CompressionLevel::Better, true);
    matcher.reset_for_frame(&parameters, CompressionLevel::Greedy, false);
    assert_eq!(
        matcher.resets,
        vec![
            CompressionLevel::Fastest,
            CompressionLevel::Better,
            CompressionLevel::Greedy,
        ]
    );
}

#[test]
fn matcher_default_reset_for_frame_routes_parameters() {
    let mut matcher = RoutingMatcher { calls: Vec::new() };
    let parameters = CompressionParameters::from_level(CompressionLevel::numeric(12));

    matcher.reset_for_frame(&parameters, CompressionLevel::Better, true);
    matcher.reset_for_frame(&parameters, CompressionLevel::Better, false);
    assert_eq!(
        matcher.calls,
        vec![
            (parameters, CompressionLevel::Better),
            (parameters, CompressionLevel::Better),
        ]
    );
}

#[test]
fn matcher_default_seeds_fall_back_to_the_dictionary_seed() {
    let mut matcher = RecordingMatcher::new();
    let prefix = b"non-contiguous prefix";
    let history = b"contiguous history tail";

    matcher.seed_prefix(prefix);
    assert_eq!(matcher.seeds, vec![prefix.to_vec()]);

    matcher.seed_history(history);
    assert_eq!(matcher.seeds, vec![prefix.to_vec(), history.to_vec()]);

    // Even an empty seed must still reach the dictionary hook.
    matcher.seed_prefix(&[]);
    assert_eq!(matcher.seeds.len(), 3);
    assert!(matcher.seeds[2].is_empty());
}

#[test]
fn match_generator_driver_block_size_follows_the_window() {
    let mut matcher = MatchGeneratorDriver::new(128 * 1024, 4);
    assert_eq!(matcher.block_size(), 131_072);

    // A narrow window narrows the block, and resetting with different parameter rows and
    // strategies must not widen it past that window.
    matcher.set_window_size(4096);
    assert_eq!(matcher.block_size(), 4096);
    let levels = [
        CompressionLevel::Fastest,
        CompressionLevel::Default,
        CompressionLevel::Better,
        CompressionLevel::Best,
        CompressionLevel::Greedy,
        CompressionLevel::DoubleFast,
        CompressionLevel::numeric(1),
        CompressionLevel::numeric(22),
    ];
    for level in levels {
        let parameters = CompressionParameters::from_level(level);
        matcher.reset_with_parameters(&parameters, level);
        assert_eq!(matcher.window_size(), 4096, "level {level:?}");
        assert_eq!(matcher.block_size(), 4096, "level {level:?}");
    }

    matcher.set_window_size(131_072);
    assert_eq!(matcher.block_size(), 131_072);

    matcher.set_window_size(262_144);
    assert_eq!(matcher.block_size(), 131_072);
}

#[test]
fn content_checksum_matches_published_xxh64_low_words() {
    let cases: &[(&[u8], u32)] = &[
        (b"", 0x51D8_E999),
        (b"a", 0xA98C_6E5B),
        (b"abc", 0xAD77_0999),
        (b"message digest", 0xFCEE_B3BE),
        (
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            0xD304_7814,
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(
            content_checksum(input),
            *expected,
            "content_checksum({input:?})"
        );
    }
}

#[test]
fn content_checksum_update_and_finish_are_exact_and_incremental() {
    let data = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

    // `finish` before any update is the published digest of the empty input, not 0 or 1.
    let fresh = ContentChecksum::new();
    assert_eq!(fresh.finish(), 0x51D8_E999);
    assert_eq!(ContentChecksum::default().finish(), 0x51D8_E999);

    // One byte through `update` reaches the published one-byte digest.
    let mut one = ContentChecksum::new();
    one.update(b"a");
    assert_eq!(one.finish(), 0xA98C_6E5B);

    // The same bytes split into chunks must give the published whole-input digest.
    let mut chunked = ContentChecksum::new();
    for chunk in data.chunks(7) {
        chunked.update(chunk);
    }
    assert_eq!(chunked.finish(), 0xD304_7814);
    assert_eq!(chunked.clone().finish(), 0xD304_7814);
    assert_eq!(content_checksum(data), chunked.finish());
}

#[cfg(feature = "std")]
#[test]
fn encoding_error_source_returns_the_destination_error() {
    use super::EncodingError;
    use alloc::string::ToString;
    use std::error::Error;

    let inner = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "drain refused the write");
    let error = EncodingError::Destination(inner);

    let source = error
        .source()
        .expect("EncodingError::Destination must expose its inner io error as source");
    assert_eq!(source.to_string(), "drain refused the write");
    assert!(EncodingError::InvalidDirective("invalid")
        .source()
        .is_none());
    assert!(EncodingError::SourceSize("wrong size").source().is_none());
}
