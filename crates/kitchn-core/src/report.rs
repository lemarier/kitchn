//! What a cook's report says its work came to.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// What a cook's report says its work came to, by the first word after
/// `Outcome:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportOutcome {
    /// Written for its own inspection: its work goes on.
    Draft,
    /// Finished.
    Done,
    /// Finished, with something left out or still open, which it lists.
    Partial,
    /// It cannot go on: its work is not ready for anything.
    Blocked,
    /// A word the briefs do not ask for: finished, as with no outcome at
    /// all, since its report is read before its work goes further.
    Other,
}

impl From<&str> for ReportOutcome {
    fn from(said: &str) -> Self {
        let word: String = said
            .chars()
            .skip_while(|c| !c.is_alphabetic())
            .take_while(|c| c.is_alphabetic())
            .collect();
        match word.to_ascii_lowercase().as_str() {
            "draft" => Self::Draft,
            "done" => Self::Done,
            "partial" => Self::Partial,
            "blocked" => Self::Blocked,
            _ => Self::Other,
        }
    }
}

/// What `line` says after `Outcome:` when it starts with that (case
/// ignored, bold or not).
#[must_use]
pub fn outcome_line(line: &str) -> Option<&str> {
    const FIELD: &str = "outcome";
    let line = line.trim_start_matches('*');
    let field = line.get(..FIELD.len())?;
    let rest = line.get(FIELD.len()..)?;
    let said = rest.trim_start_matches('*').strip_prefix(':')?;
    field
        .eq_ignore_ascii_case(FIELD)
        .then(|| said.trim().trim_matches('*').trim())
}

/// The outcome of the report `text`, as written: its last `Outcome:` line,
/// since a report is brought up to date by a section added below.
#[must_use]
pub fn outcome_said(text: &str) -> Option<&str> {
    text.lines().filter_map(outcome_line).next_back()
}

/// A report as read from its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Where it is.
    pub path: PathBuf,
    /// What it says.
    pub text: String,
}

impl Report {
    /// The report at `path`; `None` when there is none.
    ///
    /// # Errors
    /// When it is there and cannot be read.
    pub fn read(path: &Path) -> Result<Option<Self>> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(Self {
                path: path.to_path_buf(),
                text: String::from_utf8_lossy(&bytes).into_owned(),
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(Error::Read {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Its outcome; `None` when it has no `Outcome:` line.
    #[must_use]
    pub fn outcome(&self) -> Option<ReportOutcome> {
        outcome_said(&self.text).map(ReportOutcome::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(text: &str) -> Option<ReportOutcome> {
        outcome_said(text).map(ReportOutcome::from)
    }

    #[test]
    fn each_outcome_the_briefs_ask_for_is_read_by_its_first_word() {
        for (line, want) in [
            ("Outcome: draft", ReportOutcome::Draft),
            ("Outcome: done. All nine built", ReportOutcome::Done),
            ("Outcome: done; rebased", ReportOutcome::Done),
            ("outcome:PARTIAL (one left)", ReportOutcome::Partial),
            ("Outcome: blocked, no access", ReportOutcome::Blocked),
            ("**Outcome:** Blocked", ReportOutcome::Blocked),
            ("**Outcome**: `blocked`", ReportOutcome::Blocked),
        ] {
            assert_eq!(outcome(line), Some(want), "{line}");
        }
    }

    #[test]
    fn a_word_nobody_asked_for_is_not_guessed_at() {
        for line in [
            "Outcome: superseded by the plan",
            "Outcome: unblocked",
            "Outcome: not blocked",
            "Outcome:",
        ] {
            assert_eq!(outcome(line), Some(ReportOutcome::Other), "{line}");
        }
    }

    #[test]
    fn a_report_without_an_outcome_line_has_none() {
        for text in [
            "",
            "just prose",
            "The Outcome: blocked",
            "Outcomes: blocked",
            "Outcome blocked",
            "é: Outcom",
        ] {
            assert_eq!(outcome(text), None, "{text}");
        }
    }

    #[test]
    fn the_last_outcome_line_counts() {
        let two = |a: &str, b: &str| outcome(&format!("Outcome: {a}\n\n## Later\nOutcome: {b}\n"));
        assert_eq!(two("blocked", "done"), Some(ReportOutcome::Done));
        assert_eq!(two("done", "blocked"), Some(ReportOutcome::Blocked));
        assert_eq!(two("draft", "done"), Some(ReportOutcome::Done));
        assert_eq!(two("done", "draft"), Some(ReportOutcome::Draft));
    }

    #[test]
    fn a_report_that_cannot_be_read_is_an_error_and_a_missing_one_is_none() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(Report::read(&tmp.path().join("none")), Ok(None)));
        assert!(Report::read(tmp.path()).is_err(), "a folder");
        let path = tmp.path().join("report.md");
        fs::write(&path, b"\xff\nOutcome: blocked\n").unwrap_or_else(|e| unreachable!("{e}"));
        let read = Report::read(&path).ok().flatten();
        assert_eq!(
            read.and_then(|r| r.outcome()),
            Some(ReportOutcome::Blocked),
            "one bad byte hides nothing"
        );
    }
}
