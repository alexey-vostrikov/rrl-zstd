//! One line of the report, in the reference's own spelling - and a parser for that spelling.
//!
//! Two shapes matter, both from `paramgrill.c` 1.4.8:
//!
//! * `BMK_printWinner` + `BMK_displayOneResult` for a single run -
//!   `/* Custom Level */       { 16, 15, 16,  2,  5,  0,ZSTD_dfast   ,  0 },     /* R:29.850 at 1916.9 MB/s - 4030.2 MB/s */`
//! * `BMK_print_cLevelEntry` for a table row -
//!   `   { 19, 13, 14,  1,  7,  0,ZSTD_fast    ,  0 },   /* level  1:  R=4.174 at 512.0 MB/s - 1200.0 MB/s */`
//!
//! The parser accepts both, because the point of printing in this shape is that a diff against the
//! reference's output can be read by one program. The `forceAttachDict` column is printed as `0`:
//! this crate has no dictionary attachment, so the column exists to keep the field count the same
//! and a reader can see it was not honoured.

use crate::params::{Params, Var, STRATEGY_NAMES};

/// `g_stratName` entries are padded to 13 characters; the padded name is part of the line.
fn strategy_name(number: u32) -> String {
    let name = STRATEGY_NAMES
        .get(number as usize)
        .copied()
        .unwrap_or("(none)");
    format!("{name:<13}")
}

/// How many columns a row has: the reference's seven parameters and the dictionary column.
pub const COLUMNS: usize = 8;

/// Which columns `--display=` asks for.
///
/// The reference's `--display=` silences every parameter and then un-silences the ones named, so a
/// row printed with `--display=mml` carries one number and still carries the comment. `g_silenceParams`
/// is that mask; this is its port, with `compressionParameters`/`cParams` meaning the first seven -
/// all but the dictionary column, which the reference also leaves out of that particular sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Columns {
    shown: [bool; COLUMNS],
}

impl Default for Columns {
    fn default() -> Self {
        Self::all()
    }
}

impl Columns {
    pub fn all() -> Self {
        Self {
            shown: [true; COLUMNS],
        }
    }

    pub fn none() -> Self {
        Self {
            shown: [false; COLUMNS],
        }
    }

    /// The column of a parameter, or `None` for a name this build does not know.
    fn column_of(name: &str) -> Option<usize> {
        crate::mapping::ROWS
            .iter()
            .position(|row| row.name == name || row.short == name)
    }

    /// Port of the `--display=` parser: a comma-separated list of names, both spellings accepted.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let mut columns = Self::none();
        for part in spec.split(',').filter(|part| !part.is_empty()) {
            if part == "compressionParameters" || part == "cParams" {
                for shown in columns.shown.iter_mut().take(COLUMNS - 1) {
                    *shown = true;
                }
                continue;
            }
            let column = Self::column_of(part)
                .ok_or_else(|| format!("'--display={part}': no such parameter"))?;
            columns.shown[column] = true;
        }
        Ok(columns)
    }

    pub fn is_full(&self) -> bool {
        self.shown.iter().all(|shown| *shown)
    }

    /// The same choice with the dictionary column off - a table row never carries it.
    pub fn without_dictionary(&self) -> Self {
        let mut out = *self;
        out.shown[COLUMNS - 1] = false;
        out
    }
}

/// One measured row.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// `None` is the reference's `CUSTOM_LEVEL`.
    pub level: Option<u8>,
    pub params: Params,
    /// `srcSize / cSize`.
    pub ratio: f64,
    /// Compression speed in MB/s (1e6 bytes per second), as `BMK_benchFullTable` reports it.
    pub compress_mbps: f64,
    /// Decompression speed in MB/s.
    pub decompress_mbps: f64,
}

impl Entry {
    /// The values of the columns `columns` asks for, in the reference's order.
    ///
    /// A silenced column is skipped together with its comma - `BMK_displayOneResult` does the same,
    /// `first` tracking whether a comma has been written yet - so a one-column row reads `{  5 }`.
    fn values_with(&self, columns: &Columns) -> String {
        let params = self.params.with_minimums();
        let mut out = String::new();
        let mut first = true;
        for (index, var) in Var::ALL.iter().enumerate() {
            if !columns.shown[index] {
                continue;
            }
            if !first {
                out.push(',');
            }
            first = false;
            let value = params.get(*var).unwrap_or(var.min());
            if *var == Var::Strat {
                out.push_str(&strategy_name(value));
            } else {
                out.push_str(&format!("{value:>3}"));
            }
        }
        // `forceAttachDict` - not supported, printed as the reference prints an unused one.
        if columns.shown[COLUMNS - 1] {
            if !first {
                out.push(',');
            }
            out.push_str("  0");
        }
        out
    }

    /// The single-run line: `/* Custom Level */       { ... },     /* R:... */`.
    pub fn custom_line(&self) -> String {
        self.line_with_label("Custom Level")
    }

    /// The same shape with a caller-chosen label, for a total row.
    ///
    /// `BMK_printWinner` prints `/* %s */` with the level's name or `Custom Level`, so a different
    /// label is what the reference itself would do for a run that has no level - and a reader of
    /// the row can still tell which line it is.
    pub fn line_with_label(&self, label: &str) -> String {
        self.line_with_label_and(label, &Columns::all())
    }

    /// The same line with a chosen set of columns, for `--display=`.
    pub fn line_with_label_and(&self, label: &str, columns: &Columns) -> String {
        format!(
            "/* {label:<12} */       {{{} }},     /* R:{:5.3} at {:5.1} MB/s - {:5.1} MB/s */",
            self.values_with(columns),
            self.ratio,
            self.compress_mbps,
            self.decompress_mbps
        )
    }

    /// The table-row line - `BMK_print_cLevelEntry`, which is *seven* columns.
    ///
    /// The reference's table has no dictionary column: `BMK_print_cLevelEntry` prints
    /// `v <= strt_ind`, while the single-run line (`BMK_displayOneResult`) prints all eight. The
    /// strategy is padded to 13 and the closing brace follows one space later, which is what makes
    /// a table row one character wider than the custom row's strategy field.
    pub fn level_line(&self) -> String {
        self.level_line_with(&Columns::all())
    }

    /// The table row with a chosen set of columns, for `--display=`.
    pub fn level_line_with(&self, columns: &Columns) -> String {
        let level = self.level.unwrap_or(0);
        format!(
            "   {{{} }},   /* level {level:2}:  R={:5.3} at {:5.1} MB/s - {:5.1} MB/s */",
            self.values_with(&columns.without_dictionary()),
            self.ratio,
            self.compress_mbps,
            self.decompress_mbps
        )
    }

    /// The empty row the reference prints for a level nothing claimed - level 0, always.
    ///
    /// `ZSTD`'s own level 0 is "no compression": it has `strategy_max = 0`, so no configuration can
    /// claim it, and `BMK_displayOneResult` renders the zeroed winner. Printing the minimums
    /// instead - which is what a `Params::new()` would give - would read as a configuration nobody
    /// measured and nobody chose.
    pub fn empty_level_line(level: u8) -> String {
        format!(
            "   {{  0,  0,  0,  0,  0,  0,{} }},   /* level {level:2}:  R=0.000 at   0.0 MB/s -   0.0 MB/s */",
            strategy_name(0)
        )
    }

    /// Parse either shape, or a plain reference row.
    ///
    /// Deliberately tolerant about the comment (`R=` and `R:` both occur, and the level column is
    /// absent for a custom row) and strict about the values: seven parameters plus the
    /// dictionary column must all be there.
    pub fn parse(line: &str) -> Result<Entry, String> {
        let open = line.find('{').ok_or("no '{' in the line")?;
        let close = line[open..]
            .find('}')
            .map(|at| at + open)
            .ok_or("no '}' in the line")?;
        let body = &line[open + 1..close];
        let mut params = Params::new();
        let mut columns = body.split(',');
        for var in Var::ALL {
            let raw = columns
                .next()
                .ok_or_else(|| format!("the row has fewer than {} values", Var::ALL.len()))?
                .trim();
            let value = if var == Var::Strat {
                STRATEGY_NAMES
                    .iter()
                    .position(|name| *name == raw)
                    .map(|index| index as u32)
                    .or_else(|| raw.parse::<u32>().ok())
                    .ok_or_else(|| format!("'{raw}' is not a strategy"))?
            } else {
                raw.parse::<u32>()
                    .map_err(|_| format!("'{raw}' is not a number for {}", var.long_name()))?
            };
            params.set(var, value);
        }
        // `forceAttachDict` follows a single-run row and is absent from a table row - the reference
        // prints seven columns there. Either shape parses; what must not happen is a row cut short
        // in the middle of its seven parameters, which is caught above.
        if let Some(dictionary) = columns.next() {
            let raw = dictionary.trim();
            if !raw.is_empty() {
                raw.parse::<i32>()
                    .map_err(|_| format!("'{raw}' is not a forceAttachDict value"))?;
            }
        }

        let comment = &line[close..];
        let level = comment.find("level").and_then(|at| {
            comment[at + "level".len()..]
                .split(':')
                .next()
                .and_then(|n| n.trim().parse::<u8>().ok())
        });
        let ratio = number_after(comment, "R=").or_else(|| number_after(comment, "R:"));
        // `at <c> MB/s - <d> MB/s`: the two speeds are separated by a dash, not by a second "at".
        let speeds: Vec<f64> = {
            let after_at = comment.find(" at ").ok_or("no ' at ' in the comment")?;
            let rest = &comment[after_at + 4..];
            let mut found = Vec::new();
            let mut cursor = 0usize;
            while found.len() < 2 {
                // Skip everything up to the next number: spaces, the dash between the speeds and
                // the "MB/s" of the previous one.
                while cursor < rest.len() && !rest.as_bytes()[cursor].is_ascii_digit() {
                    cursor += 1;
                }
                let end = rest[cursor..]
                    .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                    .map(|at| cursor + at)
                    .unwrap_or(rest.len());
                if end == cursor {
                    break;
                }
                let value: f64 = rest[cursor..end]
                    .parse()
                    .map_err(|_| format!("'{}' is not a speed", &rest[cursor..end]))?;
                found.push(value);
                cursor = end;
            }
            found
        };
        Ok(Entry {
            level,
            params,
            ratio: ratio.ok_or("no R in the comment")?,
            compress_mbps: *speeds.first().ok_or("no compression speed")?,
            decompress_mbps: *speeds.get(1).unwrap_or(&0.0),
        })
    }
}

fn number_after(text: &str, marker: &str) -> Option<f64> {
    let at = text.find(marker)? + marker.len();
    let rest = &text[at..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
        .unwrap_or(rest.len());
    rest[..end].trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from the reference binary itself:
    /// `tests/paramgrill -Sw16c15h16s2l5t0S2 corpus/acl-single-domain-1818.bin`
    const REFERENCE_CUSTOM: &str = "/* Custom Level */       { 16, 15, 16,  2,  5,  0,ZSTD_dfast   ,  0 },     /* R:29.850 at 1916.9 MB/s - 4030.2 MB/s */";

    /// A row of the reference's own generated table, captured from
    /// `tests/paramgrill -t45 <file>` on zstd 1.4.8: seven columns, no dictionary one.
    const REFERENCE_TABLE_ROW: &str = "   { 19, 13, 14,  1,  7,  0,ZSTD_fast     },   /* level  1:  R=176.118 at 5848.1 MB/s - 16425.4 MB/s */";

    #[test]
    fn our_custom_line_is_the_reference_line() {
        let entry = Entry::parse(REFERENCE_CUSTOM).unwrap();
        assert_eq!(entry.custom_line(), REFERENCE_CUSTOM);
    }

    #[test]
    fn our_table_row_is_the_reference_row() {
        let entry = Entry::parse(REFERENCE_TABLE_ROW).unwrap();
        assert_eq!(entry.level, Some(1));
        assert_eq!(entry.level_line(), REFERENCE_TABLE_ROW);
    }

    #[test]
    fn the_values_come_back_as_they_went_in() {
        let entry = Entry::parse(REFERENCE_CUSTOM).unwrap();
        assert_eq!(entry.level, None);
        assert_eq!(entry.params.get(Var::Wlog), Some(16));
        assert_eq!(entry.params.get(Var::Clog), Some(15));
        assert_eq!(entry.params.get(Var::Slog), Some(2));
        assert_eq!(entry.params.get(Var::Mml), Some(5));
        assert_eq!(entry.params.get(Var::Strat), Some(2));
        assert!((entry.ratio - 29.850).abs() < 1e-9);
        assert!((entry.compress_mbps - 1916.9).abs() < 1e-9);
        assert!((entry.decompress_mbps - 4030.2).abs() < 1e-9);
    }

    /// `--display=` in the reference's spelling: both names per parameter, a comma-separated list,
    /// and `cParams` for the seven that `ZSTD_CCtx_setParameter` covers.
    #[test]
    fn display_names_are_the_reference_names() {
        assert_eq!(Columns::parse("mml").unwrap(), {
            let mut columns = Columns::none();
            columns.shown[Var::Mml.index()] = true;
            columns
        });
        assert_eq!(
            Columns::parse("minMatch").unwrap(),
            Columns::parse("mml").unwrap()
        );
        let two = Columns::parse("wlog,mml").unwrap();
        assert!(two.shown[Var::Wlog.index()] && two.shown[Var::Mml.index()]);
        assert!(!two.shown[Var::Hlog.index()]);

        let cparams = Columns::parse("cParams").unwrap();
        assert!(cparams.shown[Var::Strat.index()]);
        assert!(
            !cparams.shown[COLUMNS - 1],
            "cParams leaves the dictionary column out"
        );
        assert!(!cparams.is_full());

        assert!(Columns::parse("wlog,nonsense")
            .unwrap_err()
            .contains("nonsense"));
        assert!(!Columns::none().is_full());
        assert!(Columns::all().is_full());
    }

    /// A row with one column is still the reference's line, and it is what `--display=mml` prints.
    #[test]
    fn a_partial_row_carries_only_the_named_columns() {
        let entry = Entry::parse(REFERENCE_CUSTOM).unwrap();
        let one = entry.line_with_label_and("Custom Level", &Columns::parse("mml").unwrap());
        assert!(one.contains("{  5 },"), "{one}");
        assert!(!one.contains("ZSTD_dfast"), "{one}");
        assert!(one.contains("R:29.850"), "{one}");

        let dictionary =
            entry.line_with_label_and("Custom Level", &Columns::parse("fadt").unwrap());
        assert!(dictionary.contains("{  0 },"), "{dictionary}");
    }

    #[test]
    fn a_truncated_row_is_refused() {
        let error = Entry::parse("   { 19, 13, 14,  1,  7,  0 },  /* level 1 */").unwrap_err();
        assert!(
            error.contains("fewer than") || error.contains("forceAttachDict"),
            "{error}"
        );
        let error = Entry::parse("no braces here").unwrap_err();
        assert!(error.contains("'{'"), "{error}");
    }
}
