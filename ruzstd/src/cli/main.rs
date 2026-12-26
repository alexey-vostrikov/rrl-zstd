#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compressed_name_gains_the_suffix_and_loses_it_again() {
        assert_eq!(
            PathBuf::from("a.txt.zst"),
            append_suffix(Path::new("a.txt"), ".zst")
        );
        assert_eq!(
            Some(PathBuf::from("a.txt")),
            strip_suffix(Path::new("a.txt.zst"))
        );
        assert_eq!(Some(PathBuf::from("a")), strip_suffix(Path::new("a.zstd")));
        assert_eq!(None, strip_suffix(Path::new("a.txt")));
    }

    /// `--ultra` changes which level the number means, and the top of the axis names a parser this
    /// build lacks: the refusal has to say so, and name the deepest level that works.
    #[test]
    fn the_top_of_the_axis_names_a_missing_parser() {
        let options = Options {
            level: args::Level::Numeric(22),
            ..Options::default()
        };
        let error = check_level(&options).unwrap_err();
        assert!(error.contains("btultra2"), "{}", error);
        assert!(error.contains("level 15"), "{}", error);
    }

    /// Level 15 is `btlazy2` in the large band and runs; 16 is `btopt` and does not.
    #[test]
    fn the_deepest_runnable_level_is_fifteen() {
        let runnable = Options {
            level: args::Level::Numeric(15),
            ..Options::default()
        };
        assert!(check_level(&runnable).is_ok());
        let not = Options {
            level: args::Level::Numeric(16),
            ultra: true,
            ..Options::default()
        };
        assert!(check_level(&not).is_err());
    }

    /// A negative level runs: row 0 with the fast loop's step widened, no missing parser.
    #[test]
    fn the_fast_levels_run() {
        for acceleration in [1, 10, 999] {
            let options = Options {
                level: args::Level::Fast(acceleration),
                ..Options::default()
            };
            assert!(check_level(&options).is_ok(), "--fast={}", acceleration);
        }
    }

    /// Which level is deepest depends on the source size, and a refusal that names the ceiling for
    /// a large source sends the user to a level that also fails on a small one.
    #[test]
    fn the_named_ceiling_follows_the_source_size() {
        assert_eq!(Some(15), deepest_runnable_level(Some(8_600_000)));
        assert_eq!(Some(12), deepest_runnable_level(Some(100_000)));
        // No declared size resolves against the largest band, where 15 is `btlazy2` and runs.
        assert_eq!(Some(15), deepest_runnable_level(None));
    }
}
