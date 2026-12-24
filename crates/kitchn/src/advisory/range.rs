//! The version ranges of an advisory, as GitHub writes them: comparisons
//! that all hold, such as `>= 4.0.0, < 4.17.21`.

use std::cmp::Ordering;
use std::fmt;

use anyhow::{Context, Result, bail};

/// A comparison with a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Below,
    AtMost,
    Exactly,
    AtLeast,
    Above,
}

impl Op {
    /// Whether a version that compares as `order` with the bound passes.
    fn holds(self, order: Ordering) -> bool {
        match self {
            Self::Below => order.is_lt(),
            Self::AtMost => order.is_le(),
            Self::Exactly => order.is_eq(),
            Self::AtLeast => order.is_ge(),
            Self::Above => order.is_gt(),
        }
    }
}

/// A range of versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Range {
    bounds: Vec<(Op, semver::Version)>,
    text: String,
}

impl Range {
    /// Reads `text`.
    ///
    /// # Errors
    /// When any part of it is not a comparison with a version: a range read
    /// in part would call a vulnerable version safe.
    pub fn parse(text: &str) -> Result<Self> {
        let bounds = text
            .split(',')
            .map(|part| {
                let part = part.trim();
                // The longer signs first: `<` also starts `<=`.
                let (op, rest) = [
                    ("<=", Op::AtMost),
                    (">=", Op::AtLeast),
                    ("<", Op::Below),
                    (">", Op::Above),
                    ("=", Op::Exactly),
                ]
                .into_iter()
                .find_map(|(sign, op)| Some((op, part.strip_prefix(sign)?)))
                .with_context(|| format!("{part:?} in the range {text:?} is no comparison"))?;
                let Some(bound) = version(rest) else {
                    bail!("{part:?} in the range {text:?} names no version");
                };
                Ok((op, bound))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            bounds,
            text: text.trim().to_owned(),
        })
    }

    /// Whether `version` is in it. A prerelease is ordered before its
    /// release, so `4.17.21-rc.1` is below `4.17.21`.
    #[must_use]
    pub fn contains(&self, version: &semver::Version) -> bool {
        self.bounds
            .iter()
            .all(|(op, bound)| op.holds(version.cmp_precedence(bound)))
    }
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// `text` as a version, `2` and `2.1` read as `2.0.0` and `2.1.0`; `None`
/// when it is none (a git commit, a URL).
#[must_use]
pub fn version(text: &str) -> Option<semver::Version> {
    let text = text.trim();
    let end = text.find(['-', '+']).unwrap_or(text.len());
    let (core, rest) = text.split_at(end);
    let missing = 2_usize.checked_sub(core.matches('.').count())?;
    semver::Version::parse(&format!("{core}{}{rest}", ".0".repeat(missing))).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holds(range: &str, v: &str) -> bool {
        let range = Range::parse(range).unwrap_or_else(|e| unreachable!("{e:#}"));
        let v = version(v).unwrap_or_else(|| unreachable!("a version: {v}"));
        range.contains(&v)
    }

    #[test]
    fn a_range_holds_between_its_bounds() {
        for (v, inside) in [
            ("3.9.9", false),
            ("4.0.0", true),
            ("4.17.20", true),
            ("4.17.21", false),
            ("10.0.0", false),
        ] {
            assert_eq!(holds(">= 4.0.0, < 4.17.21", v), inside, "{v}");
        }
        assert!(holds("<= 4.5.0", "4.5.0") && !holds("<= 4.5.0", "4.5.1"));
        assert!(holds("= 1.2.3", "1.2.3") && !holds("= 1.2.3", "1.2.4"));
        assert!(holds("> 1.0.0", "1.0.1") && !holds("> 1.0.0", "1.0.0"));
    }

    #[test]
    fn a_prerelease_of_the_patched_version_is_still_vulnerable() {
        assert!(holds("< 4.17.21", "4.17.21-rc.1"));
        // Build metadata orders nothing.
        assert!(!holds("< 4.17.21", "4.17.21+build.5"));
    }

    #[test]
    fn a_short_version_is_filled_with_zeros() {
        assert!(holds("< 2", "1.9.9") && !holds("< 2", "2.0.0"));
        assert_eq!(version("2.1-beta"), version("2.1.0-beta"));
        for other in ["", "next", "git+https://example.org/x.git", "1.2.3.4"] {
            assert_eq!(version(other), None, "{other}");
        }
    }

    #[test]
    fn a_range_read_in_part_is_refused() {
        for bad in ["", "4.17.21", "< 2, or so", "~> 1.2", "< next"] {
            assert!(Range::parse(bad).is_err(), "{bad:?}");
        }
    }
}
