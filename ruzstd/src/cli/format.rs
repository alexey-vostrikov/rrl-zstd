//! The reference's number formatting, in one place.
//!
//! `util.c` scales a size before printing it (`UTIL_makeHumanReadableSize`), and every summary line
//! then renders it as `%6.*f%s` - the value in a six-wide field with the suffix hard against it.
//! Both halves are copied rather than approximated: the reference's own tests compare these lines
//! byte for byte, so a space in the wrong place fails a script exactly like a wrong number does.
//!
//! `fmt_duration` is used by nothing yet: the reference prints elapsed time only under `-v -v`, and
//! that is not ported. It is kept with its test because dropping a tested function is a decision to
//! make deliberately, not a side effect of moving files.

use std::fmt::Write;

/// A size after scaling, with the precision and suffix the reference would print it with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HumanSize {
    pub value: f64,
    pub precision: usize,
    pub suffix: &'static str,
}

/// `UTIL_makeHumanReadableSize`: scale a size the way the reference does.
///
/// Two behaviours are worth naming. Above `-v` (`display level > 3`) sizes are *not* scaled, except
/// past 2^53, where a `double` can no longer hold every integer - so a verbose run shows bytes. And
/// the precision follows the magnitude rather than the caller: three decimals below 1, two below 10,
/// one below 100, none above. That is why `1024` prints as `1.00 KiB`, `1536` as `1.50 KiB`, and
/// `1023` still prints as `1023 B`.
pub fn human_size(size: u64, verbose: bool) -> HumanSize {
    if verbose {
        if size >= 1 << 53 {
            return HumanSize {
                value: size as f64 / (1u64 << 20) as f64,
                precision: 2,
                suffix: " MiB",
            };
        }
        return HumanSize {
            value: size as f64,
            precision: 0,
            suffix: " B",
        };
    }

    const STEPS: [(u64, &str); 6] = [
        (1u64 << 60, " EiB"),
        (1u64 << 50, " PiB"),
        (1u64 << 40, " TiB"),
        (1u64 << 30, " GiB"),
        (1u64 << 20, " MiB"),
        (1u64 << 10, " KiB"),
    ];
    let (value, suffix) = STEPS
        .iter()
        .find(|(scale, _)| size >= *scale)
        .map(|(scale, suffix)| (size as f64 / *scale as f64, *suffix))
        .unwrap_or((size as f64, " B"));

    let precision = if value >= 100.0 || value as u64 == size {
        0
    } else if value >= 10.0 {
        1
    } else if value > 1.0 {
        2
    } else {
        3
    };
    HumanSize {
        value,
        precision,
        suffix,
    }
}

/// The size as `%6.*f%s` renders it: six columns, the number right-aligned, the suffix against it
/// (`    10 B`, `  1.00 KiB`).
pub fn size_field(size: u64, verbose: bool) -> String {
    let human = human_size(size, verbose);
    format!(
        "{:>width$.precision$}{}",
        human.value,
        human.suffix,
        width = 6,
        precision = human.precision
    )
}

/// The size the way `%*.*f%s` renders it, with no field width: `6 B`, `1.5 KiB`.
///
/// The progress lines use this form - `Read:%6.*f%4s` writes the number and the unit separately,
/// and the decompression line writes them joined - so the human-readable conversion is shared with
/// [`size_field`] rather than reimplemented beside it.
pub fn size_plain(size: u64, verbose: bool) -> String {
    let human = human_size(size, verbose);
    format!("{:.*}{}", human.precision, human.value, human.suffix)
}

/// The size in a field of `width` columns with the suffix right-aligned in four (`%*.*f%4s`).
///
/// The listing needs two widths of the same shape - six for a single file's compressed size, eight
/// for its uncompressed size - so the width is a parameter rather than a second function.
pub fn size_field_at(size: u64, verbose: bool, width: usize) -> String {
    let human = human_size(size, verbose);
    let number = format!(
        "{:>width$.precision$}",
        human.value,
        width = width,
        precision = human.precision
    );
    // `%4s` right-aligns the *unit* in four columns, so `" B"` renders as `"   B"` and `" KiB"`
    // fills its field exactly.
    format!("{number}{:>4}", human.suffix)
}

/// Converts a [`std::time::Duration`] to a human readable format.
#[allow(dead_code)]
pub fn fmt_duration(duration: std::time::Duration) -> String {
    let as_secs = duration.as_secs_f64();
    let as_min = (as_secs / 60.0).floor() as usize;
    // When displayed in long form, the value shown
    let secs_portion: f64 = as_secs % 60.0;
    let min_portion: usize = ((as_secs - secs_portion) as usize / 60) % 60;
    let hr_portion: usize = ((as_min - min_portion) / 60) % 60;

    let mut output = String::with_capacity(8);
    if hr_portion > 0 {
        write!(&mut output, "{hr_portion}h ").unwrap();
    }
    if min_portion > 0 {
        write!(&mut output, "{min_portion}m ").unwrap();
    }
    // Formatting for seconds is fairly manual
    // to provide a "useful" level of precision
    if as_secs > 60.0 && secs_portion != 0.0 {
        // Zero points of precision
        write!(&mut output, "{:.0}s", secs_portion.round()).unwrap();
    } else if secs_portion > 4.0 {
        // One point of precision
        write!(&mut output, "{secs_portion:.1}s").unwrap();
    } else if secs_portion > 1.0 {
        // Two points of precision
        write!(&mut output, "{secs_portion:.2}s").unwrap();
    } else if secs_portion > 0.0 {
        // Display as ms with two units of precision
        write!(&mut output, "{:.2}ms", secs_portion * 1000.0).unwrap();
    }
    output.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::{fmt_duration, human_size, size_field};
    use std::time::Duration;

    /// The scaling rule, case by case from `UTIL_makeHumanReadableSize`. The expectations are what
    /// the reference prints, not what looks tidy: exactly 1024 bytes is `1.000 KiB` while 2048 is
    /// `2.00 KiB`, because the precision test is `value > 1` and 1.0 is not greater than one.
    #[test]
    fn sizes_scale_as_the_reference_scales_them() {
        assert_eq!(human_size(0, false).suffix, " B");
        assert_eq!(human_size(1023, false).precision, 0);
        assert_eq!(
            human_size(1024, false),
            super::HumanSize {
                value: 1.0,
                precision: 3,
                suffix: " KiB"
            }
        );
        assert_eq!(human_size(1536, false).value, 1.5);
        assert_eq!(human_size(1536, false).precision, 2);
        assert_eq!(human_size(2048, false).precision, 2);
        // 10 KiB and up to 100 KiB: one decimal.
        assert_eq!(human_size(10 * 1024, false).precision, 1);
        // 100 KiB and up: none at all.
        assert_eq!(human_size(100 * 1024, false).precision, 0);
    }

    /// Above `-v` the size is not scaled at all, which is what makes `-v` output show byte counts.
    #[test]
    fn a_verbose_run_shows_bytes() {
        let human = human_size(1536, true);
        assert_eq!(human.suffix, " B");
        assert_eq!(human.precision, 0);
        assert_eq!(human.value, 1536.0);
    }

    /// `%6.*f%s`: six columns, suffix attached. The two shapes the summaries use are pinned here so
    /// that a change to one cannot quietly change the other.
    #[test]
    fn the_size_field_is_six_columns_wide() {
        assert_eq!(size_field(10, false), "    10 B");
        assert_eq!(size_field(23, false), "    23 B");
        assert_eq!(size_field(1024, false), " 1.000 KiB");
        assert_eq!(size_field(2048, false), "  2.00 KiB");
        assert_eq!(size_field(10 * 1024, false), "  10.0 KiB");
        assert_eq!(size_field(100 * 1024, false), "   100 KiB");
    }

    /// Golden strings around every non-verbose scaling boundary. Exact powers are the surprising
    /// cases: `1.000` because `1.0` is not greater than one, but `2.00`; 1023 stays in bytes while
    /// 1024 becomes `1.000 KiB`.
    #[test]
    fn human_size_boundaries_are_golden_strings() {
        assert_eq!(size_field(0, false), "     0 B");
        assert_eq!(size_field(1, false), "     1 B");
        assert_eq!(size_field(1023, false), "  1023 B");
        assert_eq!(size_field(1024, false), " 1.000 KiB");
        assert_eq!(size_field(1025, false), "  1.00 KiB");
        assert_eq!(size_field(2 * 1024, false), "  2.00 KiB");
        assert_eq!(size_field(1024 * 1024 - 1, false), "  1024 KiB");
        assert_eq!(size_field(1024 * 1024, false), " 1.000 MiB");
        assert_eq!(size_field(1024 * 1024 + 1, false), "  1.00 MiB");
        assert_eq!(size_field(2 * 1024 * 1024, false), "  2.00 MiB");
        assert_eq!(size_field(10 * 1024 * 1024, false), "  10.0 MiB");
        assert_eq!(size_field(100 * 1024 * 1024, false), "   100 MiB");
        assert_eq!(size_field(1024 * 1024 * 1024 - 1, false), "  1024 MiB");
        assert_eq!(size_field(1024 * 1024 * 1024, false), " 1.000 GiB");
        assert_eq!(size_field(2 * 1024 * 1024 * 1024, false), "  2.00 GiB");
        assert_eq!(size_field(1u64 << 40, false), " 1.000 TiB");
        assert_eq!(size_field(1u64 << 50, false), " 1.000 PiB");
        assert_eq!(size_field(1u64 << 60, false), " 1.000 EiB");
        assert_eq!(size_field(u64::MAX, false), "  16.0 EiB");
    }

    /// Above `-v` the 2^53 cutoff is the other half of `human_size`: below it the byte count is
    /// printed as an integer, at and above it the double is scaled to MiB with two decimals.
    #[test]
    fn verbose_size_cutoff_is_golden_strings() {
        assert_eq!(size_field((1u64 << 53) - 1, true), "9007199254740991 B");
        assert_eq!(size_field(1u64 << 53, true), "8589934592.00 MiB");
        assert_eq!(size_field(u64::MAX, true), "17592186044416.00 MiB");
    }

    /// Exact unit thresholds in `fmt_duration`: at 1 s it still prints milliseconds, at 4 s it
    /// still prints two decimals, and at 60 s the minutes branch takes over with an empty seconds
    /// part. The hour subtraction is pinned by 90 minutes, where `as_min - min_portion` and
    /// `as_min + min_portion` land in different hours.
    #[test]
    fn duration_thresholds_are_golden_strings() {
        assert_eq!(fmt_duration(Duration::ZERO), "");
        assert_eq!(fmt_duration(Duration::from_millis(1)), "1.00ms");
        assert_eq!(fmt_duration(Duration::from_millis(1000)), "1000.00ms");
        assert_eq!(fmt_duration(Duration::from_millis(1001)), "1.00s");
        assert_eq!(fmt_duration(Duration::from_millis(4000)), "4.00s");
        assert_eq!(fmt_duration(Duration::from_millis(4001)), "4.0s");
        assert_eq!(fmt_duration(Duration::from_millis(4500)), "4.5s");
        assert_eq!(fmt_duration(Duration::from_secs(59)), "59.0s");
        assert_eq!(fmt_duration(Duration::from_secs(60)), "1m");
        assert_eq!(fmt_duration(Duration::from_secs(61)), "1m 1s");
        assert_eq!(fmt_duration(Duration::from_secs(90)), "1m 30s");
        assert_eq!(fmt_duration(Duration::from_secs(90 * 60)), "1h 30m");
        assert_eq!(fmt_duration(Duration::from_secs(3599)), "59m 59s");
        assert_eq!(fmt_duration(Duration::from_secs(3600)), "1h");
    }

    #[test]
    fn human_readable_duration() {
        assert_eq!(&fmt_duration(Duration::from_millis(7)), "7.00ms");
        assert_eq!(&fmt_duration(Duration::from_millis(1500)), "1.50s");
        assert_eq!(&fmt_duration(Duration::from_secs(30)), "30.0s");
        assert_eq!(&fmt_duration(Duration::from_secs(90)), "1m 30s");
        assert_eq!(&fmt_duration(Duration::from_secs(5 * 60)), "5m");
        assert_eq!(&fmt_duration(Duration::from_secs(3 * 60 * 60)), "3h");
        assert_eq!(
            &fmt_duration(Duration::from_secs(60 * 60 + 20 * 60 + 30)),
            "1h 20m 30s"
        );
    }
}
