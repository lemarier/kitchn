//! What a job's log says: the patterns `kitchn job add` and `kitchn job
//! start` take (`--done-pattern`, `--fail-pattern`, `--progress-pattern`),
//! checked when they are given and compiled once per read record, and the
//! decisions they make on a log's last lines: how a job whose process is
//! gone ended, and how far a job is.

use std::fmt;

use anyhow::{Result, bail};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

/// The longest pattern, in characters.
pub const PATTERN_CHARS: usize = 200;

/// The most memory a compiled pattern may take, in bytes: a short pattern
/// can still compile to a huge automaton (`a{1000}{1000}`).
const COMPILED_BYTES: usize = 256 * 1024;

/// How many of a log's last lines with something in them decide how its
/// job ended, newest first.
pub const END_LINES: usize = 20;

/// A regular expression from the command line, checked and compiled once.
/// Recorded as its text; a record whose pattern no longer compiles is
/// unreadable, like any broken record.
#[derive(Debug, Clone)]
pub struct Pattern {
    source: String,
    re: Regex,
}

impl Pattern {
    /// `source` checked: one line, at most [`PATTERN_CHARS`] characters,
    /// and a regular expression that compiles within [`COMPILED_BYTES`].
    ///
    /// # Errors
    /// When it is empty, too long, spans lines or does not compile.
    pub fn new(source: &str) -> Result<Self> {
        if source.is_empty() || source.chars().any(char::is_control) {
            bail!("a pattern is one line of text");
        }
        if source.chars().count() > PATTERN_CHARS {
            bail!("a pattern has at most {PATTERN_CHARS} characters");
        }
        let re = RegexBuilder::new(source)
            .size_limit(COMPILED_BYTES)
            .dfa_size_limit(COMPILED_BYTES)
            .build()
            .map_err(|e| anyhow::anyhow!("{source:?} is not a pattern: {e}"))?;
        Ok(Self {
            source: source.to_owned(),
            re,
        })
    }

    /// How many capture groups it has.
    fn groups(&self) -> usize {
        self.re.captures_len().saturating_sub(1)
    }
}

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl Eq for Pattern {}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

impl Serialize for Pattern {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.source)
    }
}

impl<'de> Deserialize<'de> for Pattern {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let source = String::deserialize(d)?;
        Self::new(&source).map_err(serde::de::Error::custom)
    }
}

/// Where a job's total comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Total {
    /// Given with `--total`.
    Fixed(u64),
    /// The progress pattern's second capture group.
    Captured,
}

/// How a job's log tells how far it is: a pattern whose first capture
/// group is the count done, and the total.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ProgressRecord", into = "ProgressRecord")]
pub struct ProgressRule {
    pattern: Pattern,
    total: Total,
}

/// A [`ProgressRule`] as recorded.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProgressRecord {
    pattern: Pattern,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
}

impl ProgressRule {
    /// `pattern` with `total`: one capture group and a total above zero,
    /// or two capture groups (done, total) and no total.
    ///
    /// # Errors
    /// When the groups and the total do not agree.
    pub fn new(pattern: Pattern, total: Option<u64>) -> Result<Self> {
        let total = match (pattern.groups(), total) {
            (1, Some(0)) => bail!("--total is a number above 0"),
            (1, Some(n)) => Total::Fixed(n),
            (1, None) => bail!(
                "--progress-pattern {pattern:?} captures only the count done: give --total, or a second group for the total"
            ),
            (2, None) => Total::Captured,
            (2, Some(_)) => bail!(
                "--progress-pattern {pattern:?} captures the total already: leave out --total"
            ),
            (n, _) => bail!(
                "--progress-pattern needs one capture group (the count done) or two (done, total); {pattern:?} has {n}"
            ),
        };
        Ok(Self { pattern, total })
    }
}

impl TryFrom<ProgressRecord> for ProgressRule {
    type Error = anyhow::Error;
    fn try_from(r: ProgressRecord) -> Result<Self> {
        Self::new(r.pattern, r.total)
    }
}

impl From<ProgressRule> for ProgressRecord {
    fn from(r: ProgressRule) -> Self {
        Self {
            pattern: r.pattern,
            total: match r.total {
                Total::Fixed(n) => Some(n),
                Total::Captured => None,
            },
        }
    }
}

/// What a job's log patterns are: all optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Watch {
    /// A line that says the job finished well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<Pattern>,
    /// A line that says the job failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail: Option<Pattern>,
    /// How far it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<ProgressRule>,
}

impl Watch {
    /// The patterns from the command line, each checked.
    ///
    /// # Errors
    /// When a pattern is refused, or `--total` comes without a progress
    /// pattern or disagrees with it.
    pub fn new(
        done: Option<&str>,
        fail: Option<&str>,
        progress: Option<&str>,
        total: Option<u64>,
    ) -> Result<Self> {
        let progress = match (progress, total) {
            (Some(p), total) => Some(ProgressRule::new(Pattern::new(p)?, total)?),
            (None, Some(_)) => bail!("--total counts for --progress-pattern: give one"),
            (None, None) => None,
        };
        Ok(Self {
            done: done.map(Pattern::new).transpose()?,
            fail: fail.map(Pattern::new).transpose()?,
            progress,
        })
    }

    /// Whether no pattern is given.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.done.is_none() && self.fail.is_none() && self.progress.is_none()
    }
}

/// What a log's last lines say about how its job ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogEnd {
    /// The done pattern matched.
    Done,
    /// The fail pattern matched.
    Fail,
}

/// How `lines` (oldest first) say their job ended: the newest of the last
/// [`END_LINES`] with something in them that `fail` or `done` matches
/// decides, `fail` first on the same line. `None` when none does.
#[must_use]
pub fn end_of(lines: &[String], watch: &Watch) -> Option<LogEnd> {
    if watch.done.is_none() && watch.fail.is_none() {
        return None;
    }
    lines
        .iter()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(END_LINES)
        .find_map(|l| {
            if watch.fail.as_ref().is_some_and(|p| p.re.is_match(l)) {
                Some(LogEnd::Fail)
            } else if watch.done.as_ref().is_some_and(|p| p.re.is_match(l)) {
                Some(LogEnd::Done)
            } else {
                None
            }
        })
}

/// How far a job is: a count done of a total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Count {
    pub done: u64,
    pub total: u64,
}

/// How far `lines` (oldest first) say their job is: the newest line
/// `rule` matches whose groups read as whole numbers, with a total above
/// zero.
#[must_use]
pub fn progress_of(lines: &[String], rule: &ProgressRule) -> Option<Count> {
    lines.iter().rev().find_map(|l| {
        let caps = rule.pattern.re.captures(l)?;
        let done = caps.get(1)?.as_str().parse::<u64>().ok()?;
        let total = match rule.total {
            Total::Fixed(n) => n,
            Total::Captured => caps.get(2)?.as_str().parse::<u64>().ok()?,
        };
        (total > 0).then_some(Count { done, total })
    })
}

/// Seconds left for `count`, at the rate of the `elapsed` seconds so far;
/// `None` before anything is done, once all is, or with no time elapsed.
#[must_use]
pub fn eta_secs(count: Count, elapsed: u64) -> Option<u64> {
    if count.done == 0 || count.done >= count.total || elapsed == 0 {
        return None;
    }
    let left = u128::from(count.total - count.done);
    let secs = left * u128::from(elapsed) / u128::from(count.done);
    Some(u64::try_from(secs).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(ls: &[&str]) -> Vec<String> {
        ls.iter().map(|l| (*l).to_owned()).collect()
    }

    fn watch(done: Option<&str>, fail: Option<&str>) -> Watch {
        Watch::new(done, fail, None, None).unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn rule(p: &str, total: Option<u64>) -> ProgressRule {
        ProgressRule::new(
            Pattern::new(p).unwrap_or_else(|e| unreachable!("{e:#}")),
            total,
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    #[test]
    fn a_pattern_is_one_bounded_line_that_compiles() {
        assert_eq!(
            Pattern::new("^DONE$").map(|p| p.to_string()).ok(),
            Some("^DONE$".to_owned())
        );
        let max = "a".repeat(PATTERN_CHARS);
        assert!(Pattern::new(&max).is_ok());
        for bad in [
            String::new(),
            "a\nb".to_owned(),
            "a".repeat(PATTERN_CHARS + 1),
            "(unclosed".to_owned(),
            // Short, but its automaton is not.
            "\\w{1000}{1000}".to_owned(),
        ] {
            assert!(Pattern::new(&bad).is_err(), "{bad:?} was taken");
        }
    }

    #[test]
    fn a_pattern_is_recorded_as_its_text_and_checked_when_read() {
        let w = Watch::new(Some("DONE"), None, Some(r"(\d+)/(\d+)"), None)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        let text = serde_json::to_string(&w).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            text,
            r#"{"done":"DONE","progress":{"pattern":"(\\d+)/(\\d+)"}}"#
        );
        let back: Watch = serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back, w);
        assert!(serde_json::from_str::<Watch>(r#"{"done":"("}"#).is_err());
        assert!(
            serde_json::from_str::<Watch>(r#"{"progress":{"pattern":"(\\d+)"}}"#).is_err(),
            "one group and no total"
        );
        assert_eq!(
            serde_json::from_str::<Watch>("{}").ok(),
            Some(Watch::default())
        );
    }

    #[test]
    fn progress_needs_its_groups_and_total_to_agree() {
        assert_eq!(rule(r"(\d+) done", Some(17)).total, Total::Fixed(17));
        assert_eq!(rule(r"(\d+)/(\d+)", None).total, Total::Captured);
        let refused = |p: &str, t: Option<u64>| {
            Watch::new(None, None, Some(p), t)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
        };
        assert!(refused(r"(\d+) done", None).contains("give --total"));
        assert!(refused(r"(\d+) done", Some(0)).contains("above 0"));
        assert!(refused(r"(\d+)/(\d+)", Some(3)).contains("leave out --total"));
        assert!(refused("posted", Some(3)).contains("has 0"));
        assert!(refused(r"(\d+)(\d+)(\d+)", None).contains("has 3"));
        assert!(
            Watch::new(None, None, None, Some(3))
                .err()
                .is_some_and(|e| e.to_string().contains("--progress-pattern"))
        );
    }

    #[test]
    fn the_newest_end_line_decides() {
        let w = watch(Some("^DONE"), Some("^ERROR"));
        assert_eq!(
            end_of(&lines(&["ERROR retry", "posted 3/3", "DONE"]), &w),
            Some(LogEnd::Done)
        );
        assert_eq!(
            end_of(&lines(&["DONE part 1", "ERROR disk full", ""]), &w),
            Some(LogEnd::Fail)
        );
        assert_eq!(end_of(&lines(&["posted 3/3"]), &w), None);
        assert_eq!(end_of(&[], &w), None);
        // No pattern, no decision, whatever the log says.
        assert_eq!(end_of(&lines(&["DONE"]), &Watch::default()), None);
    }

    #[test]
    fn a_line_matching_both_fails_and_old_lines_do_not_count() {
        let w = watch(Some("finished"), Some("error"));
        assert_eq!(
            end_of(&lines(&["finished with error"]), &w),
            Some(LogEnd::Fail)
        );
        let mut log = lines(&["finished"]);
        log.extend((0..END_LINES).map(|n| format!("step {n}")));
        assert_eq!(end_of(&log, &w), None, "past the last {END_LINES} lines");
        log.remove(1);
        assert_eq!(end_of(&log, &w), Some(LogEnd::Done), "the oldest counted");
    }

    #[test]
    fn progress_is_the_newest_line_that_reads() {
        let r = rule(r"posted (\d+)/(\d+)", None);
        assert_eq!(
            progress_of(&lines(&["posted 3/17", "posted 9/17", "waiting"]), &r),
            Some(Count { done: 9, total: 17 })
        );
        let fixed = rule(r"posted (\d+)", Some(40));
        assert_eq!(
            progress_of(&lines(&["posted 13"]), &fixed),
            Some(Count {
                done: 13,
                total: 40
            })
        );
        // A number too big to read, or a total of zero, is skipped.
        assert_eq!(
            progress_of(
                &lines(&["posted 2/4", "posted 99999999999999999999/5", "posted 1/0"]),
                &r
            ),
            Some(Count { done: 2, total: 4 })
        );
        assert_eq!(progress_of(&lines(&["nothing yet"]), &r), None);
    }

    #[test]
    fn the_eta_follows_the_rate_so_far() {
        assert_eq!(eta_secs(Count { done: 9, total: 17 }, 900), Some(800));
        assert_eq!(eta_secs(Count { done: 0, total: 17 }, 900), None);
        assert_eq!(
            eta_secs(
                Count {
                    done: 17,
                    total: 17
                },
                900
            ),
            None
        );
        assert_eq!(
            eta_secs(
                Count {
                    done: 20,
                    total: 17
                },
                900
            ),
            None
        );
        assert_eq!(eta_secs(Count { done: 1, total: 2 }, 0), None);
        assert_eq!(
            eta_secs(
                Count {
                    done: 1,
                    total: u64::MAX
                },
                u64::MAX
            ),
            Some(u64::MAX)
        );
    }
}
