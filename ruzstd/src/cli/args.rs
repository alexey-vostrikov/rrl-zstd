#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Options {
        parse(args.iter().map(std::ffi::OsString::from)).expect("the arguments must parse")
    }

    fn refused(args: &[&str]) -> Vec<&'static str> {
        let mut options = parsed(args);
        options.unsupported.sort();
        options
            .refusals()
            .into_iter()
            .map(|(key, _, _)| key)
            .collect()
    }

    #[test]
    fn a_numeric_level_is_one_argument() {
        assert_eq!(Level::Numeric(19), parsed(&["-19", "f"]).level);
        assert_eq!(Level::Numeric(1), parsed(&["-1", "f"]).level);
        // `-22` without `--ultra` is reduced to 19, as the reference does.
        assert_eq!(Level::Numeric(19), parsed(&["-22", "f"]).level);
        assert_eq!(Level::Numeric(22), parsed(&["-22", "--ultra", "f"]).level);
    }

    #[test]
    fn a_fast_level_is_a_different_thing_from_the_same_number() {
        assert_eq!(Level::Fast(1), parsed(&["--fast", "f"]).level);
        assert_eq!(Level::Fast(5), parsed(&["--fast=5", "f"]).level);
        // The numbers are equal in magnitude and not in meaning: this is the assertion that the
        // two spellings never collapse into one.
        assert_eq!(19, Level::Numeric(19).number());
        assert_eq!(-19, Level::Fast(19).number());
    }

    #[test]
    fn keys_cluster_and_take_their_arguments_both_ways() {
        let options = parsed(&["-dcv", "-o", "out.zst", "in.zst"]);
        assert_eq!(Mode::Decompress, options.mode);
        assert!(options.to_stdout);
        assert_eq!(1, options.verbose);
        assert_eq!(Some(PathBuf::from("out.zst")), options.output);

        // `-ofile`, the reference's glued form.
        assert_eq!(
            Some(PathBuf::from("out.zst")),
            parsed(&["-oout.zst", "in.zst"]).output
        );
    }

    #[test]
    fn double_dash_stops_option_parsing() {
        let options = parsed(&["-d", "--", "-19", "--fast"]);
        assert_eq!(
            vec![PathBuf::from("-19"), PathBuf::from("--fast")],
            options.files
        );
    }

    #[test]
    fn a_bare_dash_is_standard_input() {
        assert_eq!(vec![PathBuf::from("-")], parsed(&["-"]).files);
    }

    /// The reference does not refuse a level that is too high, it reduces it - and it does refuse a
    /// number that does not fit, and an acceleration of zero. `tests/playTests.sh` pins all three:
    /// `zstd -99` must work, `-5000000000` must fail, `--fast=0` must fail.
    #[test]
    fn levels_are_corrected_the_way_the_reference_corrects_them() {
        // `-99` is reduced to 19 without `--ultra` and to 22 with it.
        assert_eq!(Level::Numeric(19), parsed(&["-99", "f"]).level);
        assert_eq!(Level::Numeric(22), parsed(&["-99", "--ultra", "f"]).level);
        // `--fast=200000` is accepted and clamped to 999.
        assert_eq!(Level::Fast(999), parsed(&["--fast=200000", "f"]).level);
        // A number that does not fit is an error with the reference's own sentence.
        let error = parse([std::ffi::OsString::from("-5000000000")]).unwrap_err();
        assert!(error.contains("overflows 32-bit"), "{}", error);
        // Zero acceleration is not a level.
        assert!(parse([std::ffi::OsString::from("--fast=0")]).is_err());
        // `-0` is the reference's "default level", which resolves to level 3's row.
        assert_eq!(Level::Numeric(0), parsed(&["-0", "f"]).level);
    }

    /// The keys that would change the compressed bytes must stop the run before any file is
    /// touched, and they must never be reported as merely noted.
    #[test]
    fn frame_changing_keys_are_refused() {
        for (args, key) in [
            (vec!["--long=27", "f"], "--long"),
            (vec!["--adapt", "f"], "--adapt"),
            (vec!["-B1024", "f"], "-B"),
            (vec!["--rsyncable", "f"], "--rsyncable"),
            (vec!["--no-check", "f"], "--no-check"),
            (vec!["--compress-literals", "f"], "--compress-literals"),
            (
                vec!["--no-compress-literals", "f"],
                "--no-compress-literals",
            ),
            (vec!["--format=gzip", "f"], "--format"),
            (vec!["--stream-size=100", "f"], "--stream-size"),
            (vec!["--size-hint=1000", "f"], "--size-hint"),
            (vec!["-D", "dict", "f"], "-D"),
        ] {
            assert_eq!(vec![key], refused(&args), "{args:?} must refuse {key}");
        }
    }

    /// `-T#` and `-M#` do not change the frame, so they are accepted; the run says so on stderr.
    #[test]
    fn keys_without_an_observable_effect_are_accepted() {
        let options = parsed(&["-T4", "-M100", "--sparse", "f"]);
        assert!(options.refusals().is_empty());
        let mut seen: Vec<&str> = options.unsupported.iter().map(|(key, _, _)| *key).collect();
        seen.sort_unstable();
        // Sorted by byte: `--` sorts before `-M` and `-T` because its second byte is `-`.
        assert_eq!(vec!["--sparse", "-M", "-T"], seen);
        assert!(options
            .unsupported
            .iter()
            .all(|(_, effect, _)| *effect == Effect::None));
    }

    /// Every key the reference documents is classified. The list comes from the reference's own
    /// help text, so a key added to a newer `zstd` fails here rather than slipping through.
    #[test]
    fn every_documented_key_is_classified() {
        let help = include_str!("../../../docs/zstd-cli-1.4.8-help.txt");
        let mut keys: Vec<String> = Vec::new();
        for line in help.lines() {
            // Keys are the leading `-...` tokens of a help line, before the `:` or the argument.
            let Some(head) = line.split(':').next() else {
                continue;
            };
            for token in head.split_whitespace() {
                if !token.starts_with('-') {
                    continue;
                }
                keys.extend(documented_keys(token));
            }
        }
        assert!(keys.len() > 40, "the help text must yield keys: {:?}", keys);
        for key in &keys {
            assert!(
                support_for(key).is_some(),
                "{} is documented by the reference and has no entry in SUPPORT",
                key
            );
        }
    }

    /// One help token to the keys it names.
    ///
    /// Three shapes occur: `--[no-]check` names two keys, `--long[=#]` and `-b#` name one and hide
    /// an argument placeholder, and `-#` is the numeric level and must survive as itself.
    fn documented_keys(token: &str) -> Vec<String> {
        if let Some(at) = token.find("[no-]") {
            let (head, tail) = (&token[..at], &token[at + "[no-]".len()..]);
            let bare = tail.trim_end_matches(']');
            return vec![format!("{head}{bare}"), format!("{head}no-{bare}")];
        }
        let head = token
            // `-h/-H` is one entry naming two keys, and `--long[=#]` hides an argument.
            .split(['[', '=', '/'])
            .next()
            .unwrap_or(token)
            .trim_end_matches('#');
        if head.is_empty() || head == "-" {
            return vec!["-#".to_string()];
        }
        vec![head.to_string()]
    }
}
