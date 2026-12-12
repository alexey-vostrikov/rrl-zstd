//! Parsing and arithmetic for the mutation measurement.
//!
//! `cargo-mutants` 27.1.0 has no machine-readable listing (`--list` is plain text, there is no
//! JSON), and its own summary counts RUNS, not mutants: a module declared twice under
//! complementary `cfg` is listed twice (see `docs/mutation-baseline.md`). Both facts used to be
//! handled by `awk` in `scripts/mutshard.sh`. This module is that arithmetic in Rust, so the
//! measurement path has one toolchain and the numbers can be unit-tested.
//!
//! The contract is deliberately the old one, down to the odd corner: categories are counted
//! independently after deduplication, and `caught` is the remainder of the site count. A mutant
//! caught in one build configuration and missed in the other therefore lands in `missed`, which
//! is the honest verdict and the one the published baseline used.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "\
ruzstd/src/fse/fse_encoder.rs:394:18: replace > with == in normalize_histogram
ruzstd/src/fse/fse_encoder.rs:394:18: replace > with < in normalize_histogram
ruzstd/src/fse/fse_encoder.rs:100:5: delete ! in foo
ruzstd/src/huff0/mod.rs:40:9: replace + with - in bar
ruzstd/src/fse/fse_encoder.rs:100:5: delete ! in foo
";

    #[test]
    fn site_counts_deduplicate_the_doubled_module_listing() {
        let counts = site_counts(LIST).unwrap();
        assert_eq!(counts.get("ruzstd/src/fse/fse_encoder.rs"), Some(&3));
        assert_eq!(counts.get("ruzstd/src/huff0/mod.rs"), Some(&1));
        assert_eq!(counts.len(), 2);
    }

    #[test]
    fn site_counts_reject_an_empty_list() {
        let err = site_counts("").unwrap_err();
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn shard_regexes_split_by_line_and_never_cut_a_line() {
        let shards = shard_regexes(LIST, 2).unwrap();
        assert_eq!(shards.len(), 2);
        assert_eq!(shards[0].as_deref(), Some("40|100"));
        assert_eq!(shards[1].as_deref(), Some("394"));
    }

    #[test]
    fn shard_regexes_use_the_same_threshold_as_the_awk_they_replace() {
        // Five sites over two shards, 2.5 per shard. The awk appends the line FIRST and then
        // advances the group, so the line that crosses the threshold stays in the old group and
        // the next one starts the new group. The port keeps that: it is what the published run did.
        let list = "\
a.rs:10:1: one
a.rs:20:1: two
a.rs:30:1: three
a.rs:40:1: four
a.rs:50:1: five
";
        let shards = shard_regexes(list, 2).unwrap();
        assert_eq!(shards[0].as_deref(), Some("10|20|30"));
        assert_eq!(shards[1].as_deref(), Some("40|50"));
    }

    #[test]
    fn shard_regexes_leave_empty_shards_empty() {
        let list = "a.rs:10:1: one\n";
        let shards = shard_regexes(list, 3).unwrap();
        assert_eq!(shards[0].as_deref(), Some("10"));
        assert_eq!(shards[1], None);
        assert_eq!(shards[2], None);
    }

    #[test]
    fn shard_regexes_reject_zero_shards() {
        let err = shard_regexes(LIST, 0).unwrap_err();
        assert!(err.contains("shards"), "{err}");
    }

    #[test]
    fn report_counts_categories_and_score_like_the_awk() {
        let inputs = vec![
            (
                Category::Caught,
                lines(&["a.rs:1:1: a", "a.rs:2:1: b", "a.rs:2:1: b"]),
            ),
            (Category::Missed, lines(&["a.rs:3:1: c"])),
            (Category::Timeout, lines(&["a.rs:4:1: d"])),
            (Category::Unviable, lines(&["a.rs:5:1: e"])),
        ];
        let report = report_from_inputs(&inputs, Some(5)).unwrap();
        let row = &report.files["a.rs"];
        assert_eq!(row.sites, 5);
        assert_eq!(row.caught, 2);
        assert_eq!(row.missed, 1);
        assert_eq!(row.timeout, 1);
        assert_eq!(row.unviable, 1);
        assert_eq!(row.score(), Some(0.5));
    }

    #[test]
    fn report_counts_a_mutant_in_every_category_it_appears_in() {
        // The doubled module tree can give one mutant two verdicts. The published baseline
        // counted both failures and took `caught` as the remainder; keep that so scores stay
        // comparable with docs/mutation-baseline.md.
        let inputs = vec![
            (Category::Caught, lines(&["a.rs:1:1: a", "a.rs:2:1: b"])),
            (Category::Missed, lines(&["a.rs:1:1: a"])),
            (Category::Timeout, lines(&["a.rs:1:1: a"])),
        ];
        let report = report_from_inputs(&inputs, Some(2)).unwrap();
        let row = &report.files["a.rs"];
        assert_eq!(row.caught, 0);
        assert_eq!(row.missed, 1);
        assert_eq!(row.timeout, 1);
        assert_eq!(row.score(), Some(0.0));
        assert_eq!(row.sum(), 2);
    }

    #[test]
    fn report_refuses_an_empty_report() {
        let inputs = vec![(Category::Caught, String::new())];
        let err = report_from_inputs(&inputs, None).unwrap_err();
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn report_refuses_a_site_count_that_does_not_match_the_outcomes() {
        let inputs = vec![(Category::Caught, lines(&["a.rs:1:1: a"]))];
        let err = report_from_inputs(&inputs, Some(9)).unwrap_err();
        assert!(err.contains("9") && err.contains("1"), "{err}");
    }

    #[test]
    fn report_refuses_a_malformed_outcome_line() {
        let inputs = vec![(Category::Caught, "not a mutant line\n".to_string())];
        let err = report_from_inputs(&inputs, None).unwrap_err();
        assert!(err.contains("malformed"), "{err}");
    }

    #[test]
    fn report_groups_by_file_and_formats_the_queue_line_last() {
        let inputs = vec![(Category::Caught, lines(&["a.rs:1:1: a", "b.rs:2:1: b"]))];
        let report = report_from_inputs(&inputs, Some(2)).unwrap();
        let text = report.render();
        let last = text.lines().last().unwrap();
        assert_eq!(
            last,
            "b.rs\tcaught=1 missed=0 timeout=0 unviable=0 score=1.000 sites=1"
        );
        assert!(text.contains("a.rs"));
    }

    #[test]
    fn report_has_no_score_when_nothing_can_be_killed() {
        let inputs = vec![(Category::Unviable, lines(&["a.rs:1:1: a"]))];
        let report = report_from_inputs(&inputs, Some(1)).unwrap();
        assert_eq!(report.files["a.rs"].score(), None);
        assert!(report.render().contains("score=n/a"));
    }

    #[test]
    fn reading_a_missing_directory_is_an_error() {
        let err = read_dirs(&[Path::new("/definitely/not/here")], None).unwrap_err();
        assert!(err.contains("cannot read"), "{err}");
    }

    fn lines(items: &[&str]) -> String {
        let mut s = items.join("\n");
        s.push('\n');
        s
    }
}

/// One mutant outcome category, in the order `cargo-mutants` writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Caught,
    Missed,
    Timeout,
    Unviable,
}

impl Category {
    pub fn file_name(self) -> &'static str {
        match self {
            Category::Caught => "caught.txt",
            Category::Missed => "missed.txt",
            Category::Timeout => "timeout.txt",
            Category::Unviable => "unviable.txt",
        }
    }

    pub const ALL: [Category; 4] = [
        Category::Caught,
        Category::Missed,
        Category::Timeout,
        Category::Unviable,
    ];
}

/// Count the mutants of one source file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub sites: usize,
    pub caught: usize,
    pub missed: usize,
    pub timeout: usize,
    pub unviable: usize,
}

impl Counts {
    /// The published score: `caught / (caught + missed + timeout)`, unviable excluded.
    pub fn score(&self) -> Option<f64> {
        let denom = self.caught + self.missed + self.timeout;
        if denom == 0 {
            None
        } else {
            Some(self.caught as f64 / denom as f64)
        }
    }

    #[cfg(test)]
    pub fn sum(&self) -> usize {
        self.caught + self.missed + self.timeout + self.unviable
    }
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub files: BTreeMap<String, Counts>,
}

/// `file:line:column: description`, as printed by `cargo mutants --list`.
///
/// Lines that are not mutants (warnings, the final count) are ignored here; the caller decides
/// whether an input that yields nothing is an error.
fn parse_line(line: &str) -> Option<(&str, u32)> {
    let mut parts = line.splitn(4, ':');
    let file = parts.next()?.trim_end();
    let number: u32 = parts.next()?.trim().parse().ok()?;
    // The old awk required at least three fields; a two-field line is not a mutant.
    if parts.next().is_none() || file.is_empty() {
        return None;
    }
    Some((file, number))
}

fn unique_lines(input: &str) -> BTreeSet<&str> {
    input
        .lines()
        .map(|line| line.trim_end())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Site counts by file, after removing the exact duplicates a doubled module tree produces.
pub fn site_counts(input: &str) -> Result<BTreeMap<String, usize>, String> {
    let mut counts = BTreeMap::new();
    for line in unique_lines(input) {
        let Some((file, _)) = parse_line(line) else {
            continue;
        };
        *counts.entry(file.to_string()).or_insert(0) += 1;
    }
    if counts.is_empty() {
        return Err("mutants: empty list — no `path:line:` entries to count".to_string());
    }
    Ok(counts)
}

/// Split line numbers into `shards` groups of roughly equal mutant count.
///
/// This is a direct port of the awk it replaces: mutants on one line are never split, the
/// thresholds are `total / shards`, and a group that receives nothing is printed as `None`.
pub fn shard_regexes(input: &str, shards: usize) -> Result<Vec<Option<String>>, String> {
    if shards == 0 {
        return Err("mutants: --shards must be at least 1".to_string());
    }
    let mut per_line: BTreeMap<u32, usize> = BTreeMap::new();
    let mut total = 0usize;
    for line in unique_lines(input) {
        let Some((_, number)) = parse_line(line) else {
            continue;
        };
        *per_line.entry(number).or_insert(0) += 1;
        total += 1;
    }
    if total == 0 {
        return Err("mutants: empty list — nothing to shard".to_string());
    }

    let per_shard = total as f64 / shards as f64;
    let mut out: Vec<Option<String>> = vec![None; shards];
    let mut group = 0usize;
    let mut accumulated = 0usize;
    for (number, count) in per_line {
        let slot = out[group].get_or_insert_with(String::new);
        if !slot.is_empty() {
            slot.push('|');
        }
        slot.push_str(&number.to_string());
        accumulated += count;
        while accumulated as f64 >= per_shard * (group + 1) as f64 && group + 1 < shards {
            group += 1;
        }
    }
    Ok(out)
}

/// Build a report from already-read category contents.
///
/// `sites` is the unique `--list` count when the caller has it. When it is absent the union of
/// the outcome lines is used; a mismatch is an error rather than a table that silently omits a
/// mutant that never ran.
pub fn report_from_inputs(
    inputs: &[(Category, String)],
    sites: Option<usize>,
) -> Result<Report, String> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut unique: BTreeMap<Category, BTreeSet<&str>> = BTreeMap::new();
    for (category, text) in inputs {
        for line in text.lines().map(str::trim_end).filter(|l| !l.is_empty()) {
            if parse_line(line).is_none() {
                return Err(format!(
                    "mutants: malformed outcome line in {}: {line}",
                    category.file_name()
                ));
            }
            seen.insert(line);
            unique.entry(*category).or_default().insert(line);
        }
    }
    if seen.is_empty() {
        return Err(
            "mutants: empty report — no caught/missed/timeout/unviable entries".to_string(),
        );
    }
    let unique_sites = seen.len();
    if let Some(expected) = sites {
        if expected != unique_sites {
            return Err(format!(
                "mutants: site count mismatch — --list says {expected}, outcomes cover {unique_sites}"
            ));
        }
    }

    let mut report = Report::default();
    for line in &seen {
        let (file, _) = parse_line(line).expect("checked above");
        report.files.entry(file.to_string()).or_default();
    }
    for (category, lines) in &unique {
        for line in lines {
            let (file, _) = parse_line(line).expect("checked above");
            let row = report.files.get_mut(file).expect("file created above");
            match category {
                Category::Caught => row.caught += 1,
                Category::Missed => row.missed += 1,
                Category::Timeout => row.timeout += 1,
                Category::Unviable => row.unviable += 1,
            }
        }
    }
    // `sites` is the unique list count, and `caught` is what remains after the failures - the
    // same derivation the old shell used for a doubled module tree. Counting the categories
    // independently is deliberate: a mutant with two verdicts appears in both, and the published
    // baseline did the same.
    let mut per_file_sites: BTreeMap<String, usize> = BTreeMap::new();
    for line in &seen {
        let (file, _) = parse_line(line).expect("checked above");
        *per_file_sites.entry(file.to_string()).or_insert(0) += 1;
    }
    for (file, row) in report.files.iter_mut() {
        row.sites = per_file_sites[file];
        let failures = row.missed + row.timeout + row.unviable;
        row.caught = row.sites.saturating_sub(failures);
    }
    if let Some(expected) = sites {
        let got: usize = report.files.values().map(|row| row.sites).sum();
        if got != expected {
            return Err(format!(
                "mutants: site count mismatch — --list says {expected}, table has {got}"
            ));
        }
    }
    Ok(report)
}

impl Report {
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("файл                                             сайтов поймано выжило таймаут unviable  score\n");
        for (file, row) in &self.files {
            let score = match row.score() {
                Some(value) => format!("{value:.3}"),
                None => "n/a".to_string(),
            };
            out.push_str(&format!(
                "{file:48} {:6} {:7} {:6} {:7} {:8} {:>6}\n",
                row.sites, row.caught, row.missed, row.timeout, row.unviable, score
            ));
        }
        for (file, row) in &self.files {
            let score = match row.score() {
                Some(value) => format!("{value:.3}"),
                None => "n/a".to_string(),
            };
            out.push_str(&format!(
                "{file}\tcaught={} missed={} timeout={} unviable={} score={} sites={}\n",
                row.caught, row.missed, row.timeout, row.unviable, score, row.sites
            ));
        }
        out
    }
}

/// Read `mutants.out/` directories, one per shard, and merge them.
pub fn read_dirs(dirs: &[&Path], sites: Option<usize>) -> Result<Report, String> {
    let mut inputs = Vec::new();
    for dir in dirs {
        if !dir.is_dir() {
            return Err(format!(
                "mutants: cannot read {}: not a directory",
                dir.display()
            ));
        }
        for category in Category::ALL {
            let path = dir.join(category.file_name());
            match fs::read_to_string(&path) {
                Ok(text) => inputs.push((category, text)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!("mutants: cannot read {}: {error}", path.display()))
                }
            }
        }
    }
    report_from_inputs(&inputs, sites)
}
