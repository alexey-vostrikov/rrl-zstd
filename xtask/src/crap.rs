//! CRAP summary from `cargo-crap --format json`.
//!
//! The human format prints a pretty table of the top N, but it does not carry the two numbers the
//! baseline publishes — how many functions exist and the median CRAP — and its footer counts only
//! the rows it printed. Replacing the old `python3` block with that table would have changed the
//! report, so this renders the same summary from the JSON that `cargo-crap` already writes. The
//! human table is still produced by `scripts/metrics.sh` as a separate artefact.

use crate::json;

#[derive(Debug)]
pub struct Entry {
    pub file: String,
    pub function: String,
    pub cyclomatic: f64,
    pub coverage: Option<f64>,
    pub crap: f64,
}

pub fn parse_entries(input: &str) -> Result<Vec<Entry>, String> {
    let root = json::parse(input)?;
    let entries = root
        .get("entries")
        .and_then(json::Value::as_array)
        .ok_or_else(|| "crap: JSON has no `entries` array".to_string())?;
    let mut out = Vec::with_capacity(entries.len());
    for value in entries {
        let file = value
            .get("file")
            .and_then(json::Value::as_str)
            .ok_or_else(|| "crap: entry without a file".to_string())?;
        let function = value
            .get("function")
            .and_then(json::Value::as_str)
            .ok_or_else(|| format!("crap: entry in {file} without a function"))?;
        let cyclomatic = value
            .get("cyclomatic")
            .and_then(json::Value::as_f64)
            .ok_or_else(|| format!("crap: {file}:{function} has no cyclomatic complexity"))?;
        let crap = value
            .get("crap")
            .and_then(json::Value::as_f64)
            .ok_or_else(|| format!("crap: {file}:{function} has no CRAP value"))?;
        let coverage =
            match value.get("coverage") {
                Some(json::Value::Null) | None => None,
                Some(other) => Some(other.as_f64().ok_or_else(|| {
                    format!("crap: {file}:{function} has a non-numeric coverage")
                })?),
            };
        out.push(Entry {
            file: file.to_string(),
            function: function.to_string(),
            cyclomatic,
            coverage,
            crap,
        });
    }
    if out.is_empty() {
        return Err("crap: empty report — cargo-crap matched no functions".to_string());
    }
    // A path mismatch in cargo-crap is not an error to it: every function comes back at
    // `coverage = null`, which it scores as 0%. That report looks like a wall of huge CRAP
    // numbers rather than a configuration mistake, so refuse it here.
    if out
        .iter()
        .all(|entry| entry.coverage.is_none_or(|value| value <= 0.0))
    {
        return Err(
            "crap: every function has 0% coverage — the lcov paths do not match the sources"
                .to_string(),
        );
    }
    Ok(out)
}

pub fn render(entries: &[Entry], strip_prefix: &str, threshold: f64, top: usize) -> String {
    let mut craps: Vec<f64> = entries.iter().map(|entry| entry.crap).collect();
    craps.sort_by(|a, b| a.partial_cmp(b).expect("CRAP values are finite"));
    let median = if craps.len().is_multiple_of(2) {
        (craps[craps.len() / 2 - 1] + craps[craps.len() / 2]) / 2.0
    } else {
        craps[craps.len() / 2]
    };
    let over = entries
        .iter()
        .filter(|entry| entry.crap > threshold)
        .count();

    let mut out = String::new();
    out.push_str(&format!(
        "функций {}, медиана CRAP {:.1}, выше порога {:.0}: {}\n",
        entries.len(),
        median,
        threshold,
        over
    ));
    out.push('\n');
    out.push_str(&format!("ТОП-{} по CRAP\n", top));
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| b.crap.partial_cmp(&a.crap).expect("finite"));
    for entry in sorted.iter().take(top) {
        let short = entry.file.replace(strip_prefix, "");
        out.push_str(&format!(
            "{:>7.1}  CC={:>4.0}  cov={:>5.1}%  {:<42} {}\n",
            entry.crap,
            entry.cyclomatic,
            entry.coverage.unwrap_or(0.0),
            short,
            entry.function
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON: &str = r#"{
      "entries": [
        {"file": "/w/ruzstd/src/a.rs", "function": "f",  "cyclomatic": 3.0,
         "coverage": 50.0, "crap": 12.0, "line": 1},
        {"file": "/w/ruzstd/src/b.rs", "function": "g",  "cyclomatic": 2.0,
         "coverage": null, "crap": 2.0, "line": 2},
        {"file": "/w/ruzstd/src/c.rs", "function": "h",  "cyclomatic": 4.0,
         "coverage": 0.0, "crap": 7.0, "line": 3}
      ]
    }"#;

    #[test]
    fn renders_the_same_lines_as_the_python_block() {
        let entries = parse_entries(JSON).unwrap();
        let text = render(&entries, "/w/ruzstd/", 10.0, 15);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "функций 3, медиана CRAP 7.0, выше порога 10: 1");
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], "ТОП-15 по CRAP");
        assert_eq!(
            lines[3],
            "   12.0  CC=   3  cov= 50.0%  src/a.rs                                   f"
        );
        assert_eq!(
            lines[4],
            "    7.0  CC=   4  cov=  0.0%  src/c.rs                                   h"
        );
        assert_eq!(
            lines[5],
            "    2.0  CC=   2  cov=  0.0%  src/b.rs                                   g"
        );
    }

    #[test]
    fn the_median_is_the_mean_of_the_two_middle_values() {
        let mut entries = parse_entries(JSON).unwrap();
        entries.push(Entry {
            file: "x".into(),
            function: "x".into(),
            cyclomatic: 1.0,
            coverage: Some(100.0),
            crap: 101.0,
        });
        let text = render(&entries, "/w/ruzstd/", 10.0, 15);
        assert!(text.starts_with("функций 4, медиана CRAP 9.5"), "{text}");
    }

    #[test]
    fn an_empty_report_is_refused() {
        let err = parse_entries(r#"{"entries": []}"#).unwrap_err();
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn an_all_uncovered_report_is_refused() {
        let json = r#"{"entries": [
            {"file": "a", "function": "f", "cyclomatic": 1.0, "coverage": null, "crap": 2.0},
            {"file": "a", "function": "g", "cyclomatic": 1.0, "coverage": 0.0, "crap": 2.0}
        ]}"#;
        let err = parse_entries(json).unwrap_err();
        assert!(err.contains("0% coverage"), "{err}");
    }

    #[test]
    fn missing_fields_are_named() {
        let err = parse_entries(r#"{"entries": [{"file": "a"}]}"#).unwrap_err();
        assert!(err.contains("without a function"), "{err}");
    }
}
