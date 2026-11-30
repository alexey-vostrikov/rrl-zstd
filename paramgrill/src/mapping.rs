//! The reference's eight parameters against what this crate actually has.
//!
//! One table, printed on every run and repeated in the epic's description, because the alternative
//! is a report that quietly drops a column and a reader who cannot tell whether a number was
//! honoured, translated or ignored. `paramgrill.c` has no equivalent: it owns all eight numbers, so
//! it never has to say which of them it does not use.
//!
//! The statuses are the four the epic uses: *exact*, *translated* (the number reaches the encoder
//! but through a different spelling), *partial* (a strategy or a range restricts where it applies),
//! and *skipped* (nothing here reads it). The wording of each row is the epic's wording.

use crate::params::Var;

/// One row: the reference's name, its short form, our field, and what happens to it.
pub struct Row {
    /// The reference's own spelling, `g_paramNames` in `paramgrill.c`.
    pub name: &'static str,
    /// The reference's short form, `g_shortParamNames`.
    pub short: &'static str,
    /// Where the number lands here, or why it does not.
    pub ours: &'static str,
    /// `exact`, `translated`, `partial` or `skipped`.
    pub status: &'static str,
}

/// The eight rows: seven parameters and the dictionary column the line still carries.
pub const ROWS: [Row; 8] = [
    Row {
        name: "windowLog",
        short: "wlog",
        ours: "`window_blocks`, the window in 128 KiB blocks: wlog = 17 + log2(blocks), \
               1..=8 blocks, so only 17..=21 is reachable",
        status: "translated",
    },
    Row {
        name: "chainLog",
        short: "clog",
        ours: "`chain_log`, the short table of `dfast` only; the suffix-store strategies size \
               their buckets from the block, not from this",
        status: "partial",
    },
    Row {
        name: "hashLog",
        short: "hlog",
        ours: "`hash_log`, the tables of `fast` and `dfast` only",
        status: "partial",
    },
    Row {
        name: "searchLog",
        short: "slog",
        ours: "`chain_depth = (1 << slog) - 1`, a probe count rather than a logarithm",
        status: "translated",
    },
    Row {
        name: "minMatch",
        short: "mml",
        ours: "`min_match`, and for `fast` also the hash key length",
        status: "exact",
    },
    Row {
        name: "targetLength",
        short: "tlen",
        ours: "nothing here reads it: only the optimal parsers and the reference's fast-loop \
               step do",
        status: "skipped",
    },
    Row {
        name: "strategy",
        short: "strat",
        ours: "`Strategy`: fast, dfast, greedy, lazy, lazy2, btlazy2 - six of the reference's \
               nine, without btopt, btultra and btultra2",
        status: "partial",
    },
    Row {
        name: "forceAttachDict",
        short: "fadt",
        ours: "nothing here reads it: there is no dictionary attachment to force or forbid",
        status: "skipped",
    },
];

/// The report, one line per parameter, for stderr on every run.
///
/// Printed before any measurement: a reader who sees a row needs to know which of its numbers were
/// theirs before the frame was written.
pub fn report() -> Vec<String> {
    let mut lines = vec![format!(
        "the reference's {} parameters, and what this build does with each:",
        ROWS.len()
    )];
    for row in &ROWS {
        lines.push(format!(
            "  {:<16}{:<7} {:<11} {}",
            row.name, row.short, row.status, row.ours
        ));
    }
    lines
}

/// Which of those parameters a search may actually move, and which it leaves alone.
///
/// This is the difference between "the search looked at everything" and "the search looked at what
/// exists": three of the reference's nine strategies are absent, and two parameters are read by
/// nobody, so a space described as complete would be a lie of omission.
pub fn search_report(vary: &[Var]) -> Vec<String> {
    // `Var::long_name` is the reference's *short* spelling (`wlog`), which is what `-S` and
    // `--zstd=` take; the table's first column is the name a reader of the reference's docs knows.
    let movable: Vec<&str> = vary.iter().map(|var| ROWS[var.index()].name).collect();
    let skipped: Vec<&str> = ROWS
        .iter()
        .filter(|row| row.status == "skipped")
        .map(|row| row.name)
        .collect();
    vec![
        format!(
            "the search moves: {}",
            if movable.is_empty() {
                "nothing - every parameter was fixed".to_string()
            } else {
                movable.join(", ")
            }
        ),
        format!(
            "the search skips: {} - see the table above for why",
            skipped.join(", ")
        ),
        "the search moves strategy wholesale, not by one step: btopt, btultra and btultra2 are \
         absent, so the space is six strategies, not nine"
            .to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table is the epic's, row for row. A row that disappears here is a parameter that would
    /// disappear from the report without anyone deciding to drop it.
    #[test]
    fn every_reference_parameter_has_a_row() {
        let names: Vec<&str> = ROWS.iter().map(|row| row.name).collect();
        assert_eq!(
            names,
            [
                "windowLog",
                "chainLog",
                "hashLog",
                "searchLog",
                "minMatch",
                "targetLength",
                "strategy",
                "forceAttachDict"
            ]
        );
    }

    #[test]
    fn the_statuses_are_the_four_the_epic_allows() {
        for row in &ROWS {
            assert!(
                ["exact", "translated", "partial", "skipped"].contains(&row.status),
                "{} has status {}",
                row.name,
                row.status
            );
        }
    }

    /// Two parameters are read by nothing here, and a report that does not name them is the defect
    /// this module exists to prevent.
    #[test]
    fn the_two_unread_parameters_are_named() {
        let skipped: Vec<&str> = ROWS
            .iter()
            .filter(|row| row.status == "skipped")
            .map(|row| row.name)
            .collect();
        assert_eq!(skipped, ["targetLength", "forceAttachDict"]);
    }

    #[test]
    fn the_report_has_a_line_per_parameter() {
        let lines = report();
        assert_eq!(lines.len(), ROWS.len() + 1);
        for row in &ROWS {
            assert!(
                lines.iter().any(|line| line.contains(row.name)),
                "{} is missing from the report",
                row.name
            );
        }
    }

    #[test]
    fn the_search_report_names_what_it_moves_and_what_it_skips() {
        let lines = search_report(&[Var::Wlog, Var::Mml]);
        assert!(
            lines[0].contains("windowLog") && lines[0].contains("minMatch"),
            "{}",
            lines[0]
        );
        assert!(lines[1].contains("targetLength") && lines[1].contains("forceAttachDict"));
        assert!(lines[2].contains("btopt"));
    }

    #[test]
    fn a_search_with_nothing_free_says_so() {
        let lines = search_report(&[]);
        assert!(
            lines[0].contains("every parameter was fixed"),
            "{}",
            lines[0]
        );
    }
}
