//! The parameter set `paramgrill` searches over, parsed the way the reference parses it.
//!
//! A parameter that was not named is *unset*, not zero: the reference keeps `PARAM_UNSET` and
//! fills the gaps with `cParamUnsetMin` right before printing, so a row shows the minimum the
//! library accepts rather than a value nobody chose. Keeping the distinction here means the
//! printed row says the same thing the reference's row says.

/// `PARAM_UNSET` from `paramgrill.c`.
pub const PARAM_UNSET: u32 = u32::MAX;

/// The parameters in the reference's own order - `wlog, clog, hlog, slog, mml, tlen, strat`.
///
/// The order is not cosmetic: `BMK_print_cLevelEntry` walks the enum and prints the values in it,
/// so this ordering is what makes a row comparable with the reference's table.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Var {
    Wlog,
    Clog,
    Hlog,
    Slog,
    Mml,
    Tlen,
    Strat,
}

impl Var {
    /// `varInds_t` order, for indexing [`Params::vals`].
    pub const ALL: [Var; 7] = [
        Var::Wlog,
        Var::Clog,
        Var::Hlog,
        Var::Slog,
        Var::Mml,
        Var::Tlen,
        Var::Strat,
    ];

    pub const fn index(self) -> usize {
        match self {
            Var::Wlog => 0,
            Var::Clog => 1,
            Var::Hlog => 2,
            Var::Slog => 3,
            Var::Mml => 4,
            Var::Tlen => 5,
            Var::Strat => 6,
        }
    }

    /// `mintable` from `paramgrill.c`, for the parameters this crate can honour.
    pub const fn min(self) -> u32 {
        match self {
            Var::Wlog => 10,
            Var::Clog => 6,
            Var::Hlog => 6,
            Var::Slog => 1,
            Var::Mml => 3,
            Var::Tlen => 0,
            Var::Strat => 1,
        }
    }

    /// `maxtable` from `paramgrill.c`, 64-bit values.
    pub const fn max(self) -> u32 {
        match self {
            Var::Wlog => 31,
            Var::Clog => 30,
            Var::Hlog => 30,
            Var::Slog => 30,
            Var::Mml => 7,
            Var::Tlen => 128 * 1024,
            Var::Strat => 9,
        }
    }

    /// The letters `-S` accepts, e.g. `-Sw16c15h16s2l5t0S2`.
    pub const fn spec_letter(self) -> char {
        match self {
            Var::Wlog => 'w',
            Var::Clog => 'c',
            Var::Hlog => 'h',
            Var::Slog => 's',
            Var::Mml => 'l',
            Var::Tlen => 't',
            Var::Strat => 'S',
        }
    }

    /// The `--zstd=` spelling.
    pub const fn long_name(self) -> &'static str {
        match self {
            Var::Wlog => "wlog",
            Var::Clog => "clog",
            Var::Hlog => "hlog",
            Var::Slog => "slog",
            Var::Mml => "mml",
            Var::Tlen => "tlen",
            Var::Strat => "strat",
        }
    }
}

/// `g_stratName` from `paramgrill.c`, indexed by the reference's strategy number.
///
/// Widths are part of the printed row: the reference prints the name into a three-wide field, so a
/// parser that splits on `,` and trims whitespace reads both sides the same way.
pub const STRATEGY_NAMES: [&str; 10] = [
    "(none)",
    "ZSTD_fast",
    "ZSTD_dfast",
    "ZSTD_greedy",
    "ZSTD_lazy",
    "ZSTD_lazy2",
    "ZSTD_btlazy2",
    "ZSTD_btopt",
    "ZSTD_btultra",
    "ZSTD_btultra2",
];

/// A parameter set: seven values, each or none.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Params {
    vals: [u32; 7],
}

impl Default for Params {
    fn default() -> Self {
        Self {
            vals: [PARAM_UNSET; 7],
        }
    }
}

impl Params {
    pub const fn new() -> Self {
        Self {
            vals: [PARAM_UNSET; 7],
        }
    }

    pub fn get(&self, var: Var) -> Option<u32> {
        match self.vals[var.index()] {
            PARAM_UNSET => None,
            value => Some(value),
        }
    }

    pub fn set(&mut self, var: Var, value: u32) {
        self.vals[var.index()] = value;
    }

    /// A row with the gaps filled by `mintable`, which is what the reference prints.
    pub fn with_minimums(self) -> Self {
        let mut out = self;
        for var in Var::ALL {
            if out.get(var).is_none() {
                out.set(var, var.min());
            }
        }
        out
    }

    /// Reject values outside `mintable..=maxtable`.
    ///
    /// The reference clamps instead (`sanitizeParams`) and, for a single run, refuses; a caller
    /// reading a number that was silently changed learns nothing, so this reports the value it
    /// refused. `ZSTD-3.6` is where the reference's clamping gets reproduced for the search.
    pub fn validate(&self) -> Result<(), String> {
        for var in Var::ALL {
            if let Some(value) = self.get(var) {
                if value < var.min() || value > var.max() {
                    return Err(format!(
                        "{}={} is outside {}..={}",
                        var.long_name(),
                        value,
                        var.min(),
                        var.max()
                    ));
                }
            }
        }
        Ok(())
    }

    /// Parse the tail of `-S`, e.g. `w16c15h16s2l5t0S2`.
    ///
    /// The letters and their numbers may repeat and may come in any order, as the reference's own
    /// loop allows; a number that is missing after a letter is an error, not a zero.
    pub fn parse_spec(spec: &str) -> Result<Self, String> {
        let mut out = Self::new();
        let bytes: Vec<char> = spec.chars().collect();
        let mut i = 0;
        while i < bytes.len() {
            let letter = bytes[i];
            let var = Var::ALL
                .iter()
                .copied()
                .find(|v| v.spec_letter() == letter)
                .ok_or_else(|| format!("unknown parameter letter '{letter}' in -S{spec}"))?;
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if start == i {
                return Err(format!(
                    "{} needs a number in -S{}, found '{}'",
                    var.spec_letter(),
                    spec,
                    bytes.get(i).copied().unwrap_or(' ')
                ));
            }
            let text: String = bytes[start..i].iter().collect();
            let value: u32 = text
                .parse()
                .map_err(|_| format!("{}={text} is not a number", var.long_name()))?;
            out.set(var, value);
        }
        out.validate()?;
        Ok(out)
    }

    /// Parse `--zstd=wlog=16,clog=15,strat=2` and its `level=N` form.
    ///
    /// Returns the parameters and, when `level=` was named, the level too - a level expands to a
    /// whole row, so it cannot be merged with individual values in one pass.
    pub fn parse_zstd_option(value: &str) -> Result<(Self, Option<u8>), String> {
        let mut params = Self::new();
        let mut level = None;
        for part in value.split(',').filter(|p| !p.is_empty()) {
            let (key, raw) = part
                .split_once('=')
                .ok_or_else(|| format!("'{part}' is not key=value"))?;
            let number: u32 = raw
                .parse()
                .map_err(|_| format!("{key}={raw} is not a number"))?;
            if key == "level" || key == "cLevel" {
                let level_number: u8 = number
                    .try_into()
                    .map_err(|_| format!("level={raw} does not fit a level number"))?;
                level = Some(level_number);
                continue;
            }
            let var = Var::ALL
                .iter()
                .copied()
                .find(|v| v.long_name() == key)
                .ok_or_else(|| {
                    let known: Vec<&str> = Var::ALL.iter().map(|v| v.long_name()).collect();
                    format!(
                        "unknown parameter '{key}'; known: level, {}",
                        known.join(", ")
                    )
                })?;
            params.set(var, number);
        }
        params.validate()?;
        Ok((params, level))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spec_sets_what_it_names_and_leaves_the_rest_unset() {
        let params = Params::parse_spec("w16c15h16s2l5t0S2").unwrap();
        assert_eq!(params.get(Var::Wlog), Some(16));
        assert_eq!(params.get(Var::Clog), Some(15));
        assert_eq!(params.get(Var::Hlog), Some(16));
        assert_eq!(params.get(Var::Slog), Some(2));
        assert_eq!(params.get(Var::Mml), Some(5));
        assert_eq!(params.get(Var::Tlen), Some(0));
        assert_eq!(params.get(Var::Strat), Some(2));
    }

    #[test]
    fn unset_parameters_are_not_zero() {
        let params = Params::parse_spec("w17").unwrap();
        assert_eq!(params.get(Var::Mml), None);
        let filled = params.with_minimums();
        assert_eq!(filled.get(Var::Mml), Some(3));
        assert_eq!(filled.get(Var::Wlog), Some(17));
    }

    /// The reference prints the filled row, so a spec that names nothing prints a legal row of
    /// minimums rather than a row of zeroes - `wlog=0` would not even be a table.
    #[test]
    fn an_empty_spec_is_all_minimums() {
        let filled = Params::parse_spec("").unwrap().with_minimums();
        for var in Var::ALL {
            assert_eq!(filled.get(var), Some(var.min()));
        }
    }

    #[test]
    fn letters_can_repeat_and_arrive_out_of_order() {
        let params = Params::parse_spec("l4w20l5").unwrap();
        assert_eq!(params.get(Var::Wlog), Some(20));
        assert_eq!(params.get(Var::Mml), Some(5), "the later value wins");
    }

    #[test]
    fn an_unknown_letter_is_named_in_the_error() {
        let error = Params::parse_spec("w16x2").unwrap_err();
        assert!(error.contains("'x'"), "{error}");
    }

    #[test]
    fn a_letter_without_a_number_is_an_error_not_a_zero() {
        let error = Params::parse_spec("w16c").unwrap_err();
        assert!(error.contains("needs a number"), "{error}");
    }

    #[test]
    fn a_value_outside_the_reference_range_is_refused_with_the_number() {
        let error = Params::parse_spec("w99").unwrap_err();
        assert!(
            error.contains("wlog=99") && error.contains("10..=31"),
            "{error}"
        );
        let error = Params::parse_spec("S11").unwrap_err();
        assert!(error.contains("strat=11"), "{error}");
    }

    #[test]
    fn the_zstd_form_parses_keys_and_a_level() {
        let (params, level) = Params::parse_zstd_option("wlog=16,clog=15,strat=2").unwrap();
        assert_eq!(level, None);
        assert_eq!(params.get(Var::Wlog), Some(16));
        assert_eq!(params.get(Var::Strat), Some(2));

        let (params, level) = Params::parse_zstd_option("level=3").unwrap();
        assert_eq!(level, Some(3));
        assert_eq!(params.get(Var::Wlog), None);
    }

    #[test]
    fn the_zstd_form_names_the_unknown_key() {
        let error = Params::parse_zstd_option("wlogg=16").unwrap_err();
        assert!(error.contains("wlogg"), "{error}");
        assert!(error.contains("known: level"), "{error}");
    }
}
