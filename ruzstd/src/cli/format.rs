//! Human-readable sizes and durations, with their tests.
//!
//! The reference prints raw byte counts (`1234 => 567 bytes`); this build prints the same numbers in
//! units a person reads, because that is the one place the two outputs deliberately differ and it
//! has to be pinned by a test rather than by memory.
//!
//! `fmt_duration` is used by nothing yet: the reference prints elapsed time only under `-v -v`, and
//! that is not ported. It is kept with its test because dropping a tested function is a decision to
//! make deliberately, not a side effect of moving files.

use std::fmt::Write;

/// Converts a quantity in bytes to a human readable size, "GiB, MiB, KiB, etc".
pub fn fmt_size(size_in_bytes: f64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    // 1024 per step, not a decimal order of magnitude: 1023 bytes is 1023 bytes, and showing it as
    // "1.00KiB" would overstate a size a reader is comparing against a limit.
    let mut unit_index = 0usize;
    let mut value = size_in_bytes;
    while value >= 1024.0 && unit_index + 1 < units.len() {
        value /= 1024.0;
        unit_index += 1;
    }
    if unit_index > 0 {
        format!("{:.2}{}", value, units[unit_index])
    } else {
        format!("{:.0}{}", value, units[unit_index])
    }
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
