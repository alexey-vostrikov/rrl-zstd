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
#[test]
fn encoding_error_source_returns_the_destination_error() {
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
