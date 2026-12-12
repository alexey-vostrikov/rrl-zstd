//! Line-coverage summary from the LCOV that `cargo llvm-cov` writes.
//!
//! Why LCOV and not `cargo llvm-cov report --text --summary-only`: in the pinned
//! `cargo-llvm-cov 0.6.18`, `--summary-only` is silently ignored together with `--text` (it is
//! documented for `--json`, `--lcov` and `--cobertura` only) and the command prints an annotated
//! listing. The JSON summary it *does* produce counts lines differently from LCOV — on the same
//! run 23 832 lines and 87.50 % against 23 529 and 87.94 % — because LLVM's line table includes
//! zero-count entries LCOV omits. Neither path reproduces the published number, so the summary
//! is computed from the same LCOV file the old `python3` block read, with the same exclusions.
//!
//! This is the arithmetic, not a second measurement: `cargo llvm-cov` still owns which lines ran.

const HEADER: &str = "файл                                        строк  покрыто  пусто   %";

struct Row {
    file: String,
    total: usize,
    hit: usize,
}

/// Render the per-file table and the total line. `strip_prefix` is removed from every path, the
/// way the old block removed `/w/`.
pub fn summarize_lcov(input: &str, strip_prefix: &str, top: usize) -> Result<String, String> {
    let mut files: Vec<(String, std::collections::BTreeMap<u32, u32>)> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut current: Option<usize> = None;
    let mut saw_source = false;
    let mut saw_da = false;

    for raw in input.lines() {
        let line = raw.trim();
        if let Some(path) = line.strip_prefix("SF:") {
            saw_source = true;
            let name = path.replace(strip_prefix, "");
            let at = *index.entry(name.clone()).or_insert_with(|| {
                files.push((name, std::collections::BTreeMap::new()));
                files.len() - 1
            });
            files[at].1.clear();
            current = Some(at);
        } else if let Some(record) = line.strip_prefix("DA:") {
            let Some(at) = current else { continue };
            let mut fields = record.split(',');
            let number = fields
                .next()
                .and_then(|value| value.trim().parse::<u32>().ok())
                .ok_or_else(|| format!("coverage: malformed DA record: {line}"))?;
            let count = fields
                .next()
                .and_then(|value| value.trim().parse::<u32>().ok())
                .ok_or_else(|| format!("coverage: malformed DA record: {line}"))?;
            files[at].1.insert(number, count);
            saw_da = true;
        }
    }

    if !saw_source {
        return Err("coverage: lcov has no SF: records — nothing to summarize".to_string());
    }
    if !saw_da {
        return Err(
            "coverage: lcov has no DA: lines — CRAP would score every function at 0%".to_string(),
        );
    }

    let mut rows: Vec<Row> = Vec::new();
    let mut total = 0usize;
    let mut hit = 0usize;
    for (file, lines) in files {
        // Test files are written together with the tests and covered by construction; keeping
        // them in the denominator is free percentage. Same rule as the block this replaces.
        if file.contains("/src/tests/") || lines.is_empty() {
            continue;
        }
        let file_total = lines.len();
        let file_hit = lines.values().filter(|count| **count > 0).count();
        total += file_total;
        hit += file_hit;
        rows.push(Row {
            file,
            total: file_total,
            hit: file_hit,
        });
    }
    if rows.is_empty() || total == 0 {
        return Err("coverage: no own source files with DA: lines (only tests?)".to_string());
    }
    if hit == 0 {
        return Err(
            "coverage: every line is uncovered — refusing to print a silent 0.00%".to_string(),
        );
    }

    // Stable, by uncovered lines descending: the old block sorted a list built in LCOV order.
    rows.sort_by_key(|row| std::cmp::Reverse(row.total - row.hit));

    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');
    for row in rows.iter().take(top) {
        let missing = row.total - row.hit;
        let percent = 100.0 * row.hit as f64 / row.total as f64;
        out.push_str(&format!(
            "{:<44} {:>6} {:>8} {:>6} {:>6.1}\n",
            row.file, row.total, row.hit, missing, percent
        ));
    }
    out.push('\n');
    out.push_str(&format!(
        "всего своих файлов {}, строк {}, покрыто {} = {:.2}%\n",
        rows.len(),
        total,
        hit,
        100.0 * hit as f64 / total as f64
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LCOV: &str = "\
SF:/w/ruzstd/src/encoding/a.rs
DA:1,1
DA:2,0
DA:3,0
end_of_record
SF:/w/ruzstd/src/tests/helper.rs
DA:1,0
DA:2,1
end_of_record
SF:/w/ruzstd/src/decoding/b.rs
DA:10,5
DA:11,5
end_of_record
";

    #[test]
    fn summarises_the_same_lines_and_excludes_tests() {
        let text = summarize_lcov(LCOV, "/w/", 10).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], HEADER);
        assert_eq!(
            lines[1],
            "ruzstd/src/encoding/a.rs                          3        1      2   33.3"
        );
        assert_eq!(
            lines[2],
            "ruzstd/src/decoding/b.rs                          2        2      0  100.0"
        );
        assert_eq!(lines[3], "");
        assert_eq!(
            lines[4],
            "всего своих файлов 2, строк 5, покрыто 3 = 60.00%"
        );
    }

    #[test]
    fn top_limits_the_rows_but_not_the_total() {
        let text = summarize_lcov(LCOV, "/w/", 1).unwrap();
        assert!(text.contains("encoding/a.rs"));
        assert!(!text.contains("decoding/b.rs"));
        assert!(text.contains("всего своих файлов 2, строк 5"));
    }

    #[test]
    fn an_empty_file_is_named_as_missing_da() {
        let err = summarize_lcov("", "/w/", 10).unwrap_err();
        assert!(err.contains("no SF"), "{err}");
        let err = summarize_lcov("SF:/w/ruzstd/src/a.rs\nend_of_record\n", "/w/", 10).unwrap_err();
        assert!(err.contains("no DA"), "{err}");
    }

    #[test]
    fn an_all_zero_run_is_refused() {
        let lcov = "SF:/w/ruzstd/src/a.rs\nDA:1,0\nDA:2,0\nend_of_record\n";
        let err = summarize_lcov(lcov, "/w/", 10).unwrap_err();
        assert!(err.contains("0.00%"), "{err}");
    }

    #[test]
    fn a_malformed_da_record_is_an_error_not_a_zero() {
        let lcov = "SF:/w/ruzstd/src/a.rs\nDA:not,a,number\nend_of_record\n";
        let err = summarize_lcov(lcov, "/w/", 10).unwrap_err();
        assert!(err.contains("malformed DA"), "{err}");
    }
}
