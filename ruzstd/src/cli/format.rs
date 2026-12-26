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
    use super::{fmt_duration, fmt_size};
    use std::time::Duration;

    #[test]
    fn human_readable_filesize() {
        // Bytes
        assert_eq!(&fmt_size(100.0), "100B");
        // Kibibytes
        assert_eq!(&fmt_size(12.0 * 2.0_f64.powi(10)), "12.00KiB");
        // Mebibytes
        assert_eq!(&fmt_size(7.0 * 2.0_f64.powi(20)), "7.00MiB");
        // Gibibytes
        assert_eq!(&fmt_size(123.0 * 2.0_f64.powi(30)), "123.00GiB");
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

    /// The reference's closing line prints raw byte counts; this build prints the same numbers in
    /// units a person reads. The pair is one tested function each, so the line cannot show "0B" for
    /// an empty file and "1.00KiB" for 1024 bytes without a test failing.
    #[test]
    fn sizes_read_as_units_not_digits() {
        assert_eq!(fmt_size(0.0), "0B");
        assert_eq!(fmt_size(1024.0), "1.00KiB");
        assert_eq!(fmt_size(1023.0), "1023B");
    }
}
