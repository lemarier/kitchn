//! The run ledger: which role, agent and model each run used, and what came
//! of it, for `kitchn stats models`.
//!
//! The house keeps `runs.jsonl`, appended to and never rewritten. A launch
//! writes a [`Started`] line; a headless run writes an [`Ended`] line when
//! its agent exits, with the tokens the agent reported and, for a review or
//! an inspection, its verdict and findings. Interactive runs have no end
//! line: kitchn does not see them end.

use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::config::Post;
use crate::error::{Error, Result};
use crate::home::Home;
use crate::task::{Agent, TaskId};

/// Who a run worked as: a station, or the issue drafter, which has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum RunRole {
    /// The project's coordinator.
    SousChef,
    /// Writes code, and its fix rounds.
    Cook,
    /// Checks a finished result.
    Inspector,
    /// Reviews pull requests.
    Expediter,
    /// Researches a question.
    Commis,
    /// Plans and keeps issues tidy.
    Gardener,
    /// Drafts an issue with the owner (`kitchn issue draft`).
    IssueDrafter,
    /// Judges a history before it is pushed.
    Pass,
}

impl RunRole {
    /// The name used in the ledger and on screen.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SousChef => "sous-chef",
            Self::Cook => "cook",
            Self::Inspector => "inspector",
            Self::Expediter => "expediter",
            Self::Commis => "commis",
            Self::Gardener => "gardener",
            Self::IssueDrafter => "issue-drafter",
            Self::Pass => "pass",
        }
    }
}

impl fmt::Display for RunRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl RunRole {
    /// The station it works at; `None` for the issue drafter, which has none.
    #[must_use]
    pub const fn post(self) -> Option<Post> {
        match self {
            Self::SousChef => Some(Post::SousChef),
            Self::Cook => Some(Post::Cook),
            Self::Inspector => Some(Post::Inspector),
            Self::Expediter => Some(Post::Expediter),
            Self::Commis => Some(Post::Commis),
            Self::Gardener => Some(Post::Gardener),
            Self::Pass => Some(Post::Pass),
            Self::IssueDrafter => None,
        }
    }
}

impl From<Post> for RunRole {
    fn from(post: Post) -> Self {
        match post {
            Post::SousChef => Self::SousChef,
            // A quick step is a run of the cook it serves.
            Post::Cook | Post::Quick => Self::Cook,
            Post::Inspector => Self::Inspector,
            Post::Expediter => Self::Expediter,
            Post::Commis => Self::Commis,
            Post::Gardener => Self::Gardener,
            Post::Pass => Self::Pass,
        }
    }
}

/// The verdict of a review or an inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// An inspection found the result sound.
    Sound,
    /// An inspection asks for changes.
    Revise,
    /// The worker could not judge.
    Blocked,
    /// A review approves.
    Approve,
    /// A review asks for changes.
    ChangesRequested,
}

impl Verdict {
    /// Whether the result passed.
    #[must_use]
    pub const fn passes(self) -> bool {
        match self {
            Self::Sound | Self::Approve => true,
            Self::Revise | Self::Blocked | Self::ChangesRequested => false,
        }
    }

    /// The word written in a result's `Verdict:` line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sound => "sound",
            Self::Revise => "revise",
            Self::Blocked => "blocked",
            Self::Approve => "approve",
            Self::ChangesRequested => "changes-requested",
        }
    }
}

impl FromStr for Verdict {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "sound" => Ok(Self::Sound),
            "revise" => Ok(Self::Revise),
            "blocked" => Ok(Self::Blocked),
            "approve" => Ok(Self::Approve),
            "changes-requested" => Ok(Self::ChangesRequested),
            other => Err(Error::Invalid(format!("{other:?} is not a verdict"))),
        }
    }
}

/// Tokens an agent reported for one run. Never estimated: a run whose
/// agent reported none has no usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// Input tokens, cache reads and writes excluded.
    pub input_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// Input tokens read from the prompt cache.
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// Input tokens written to the prompt cache.
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl Usage {
    /// `self` and `other` together, saturating.
    #[must_use]
    pub const fn plus(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_add(other.input_tokens),
            output_tokens: self.output_tokens.saturating_add(other.output_tokens),
            cache_read_tokens: self
                .cache_read_tokens
                .saturating_add(other.cache_read_tokens),
            cache_write_tokens: self
                .cache_write_tokens
                .saturating_add(other.cache_write_tokens),
        }
    }
}

/// An inspection's findings, by severity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Findings {
    /// `[high]` findings.
    pub high: u32,
    /// `[medium]` findings.
    pub medium: u32,
    /// `[low]` findings.
    pub low: u32,
}

impl Findings {
    /// The findings listed in a result: lines such as
    /// `1. [high] parse: …`, as the inspector's brief asks for them.
    #[must_use]
    pub fn parse(result: &str) -> Self {
        let mut found = Self::default();
        for line in result.lines() {
            let Some((number, rest)) = line.trim_start().split_once('.') else {
                continue;
            };
            if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Some(tag) = rest
                .trim_start()
                .strip_prefix('[')
                .and_then(|r| r.split_once(']'))
                .map(|(t, _)| t.trim().to_ascii_lowercase())
            else {
                continue;
            };
            let slot = match tag.as_str() {
                "high" => &mut found.high,
                "medium" => &mut found.medium,
                "low" => &mut found.low,
                _ => continue,
            };
            *slot = slot.saturating_add(1);
        }
        found
    }

    /// `self` and `other` together, saturating.
    #[must_use]
    pub const fn plus(self, other: Self) -> Self {
        Self {
            high: self.high.saturating_add(other.high),
            medium: self.medium.saturating_add(other.medium),
            low: self.low.saturating_add(other.low),
        }
    }
}

/// One run: its task and when it was launched, written
/// `acme-i1#1766300000123456789`. A task has one run per launch (a cook and
/// each fix round, every reopening), so the ledger pairs a run's lines by
/// this id, in whatever order they were written.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunId {
    task: TaskId,
    nanos: u128,
}

impl RunId {
    /// The run of `task` launched at `nanos` since the Unix epoch.
    #[must_use]
    pub const fn new(task: TaskId, nanos: u128) -> Self {
        Self { task, nanos }
    }

    /// A run of `task` launched now.
    #[must_use]
    pub fn fresh(task: TaskId) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        Self::new(task, nanos)
    }

    /// The task it runs for.
    #[must_use]
    pub const fn task(&self) -> &TaskId {
        &self.task
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.task, self.nanos)
    }
}

impl FromStr for RunId {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        let bad = || Error::Invalid(format!("{s:?} is not a run id"));
        let (task, nanos) = s.rsplit_once('#').ok_or_else(bad)?;
        Ok(Self::new(
            TaskId::new(task)?,
            nanos.parse().map_err(|_| bad())?,
        ))
    }
}

impl Serialize for RunId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for RunId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// A run began: its pane opened, or kitchn started its agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Started {
    /// When (UTC, RFC 3339).
    pub at: String,
    /// The run.
    pub run: RunId,
    /// Who it works as.
    pub role: RunRole,
    /// The agent launched.
    pub agent: Agent,
    /// The model passed to it; `None`: none passed, the agent's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// For an inspection: the run whose work it inspects, its subject's
    /// latest run when it was launched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspects: Option<RunId>,
}

/// A headless run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ended {
    /// When (UTC, RFC 3339).
    pub at: String,
    /// The run.
    pub run: RunId,
    /// The agent that ran it: another than the launched one when Codex could
    /// not run it and Claude did.
    pub agent: Agent,
    /// The model passed to the agent that ran it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The agent's exit code; 1 when it could not be started.
    pub exit: i32,
    /// The tokens the agent reported, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// A review's or an inspection's verdict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// A review's or an inspection's findings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<Findings>,
}

/// A run failed: why, as kitchn read it, under the task's incident that
/// followed it. Every failure of a run keeps its own line, whatever the
/// task's later incidents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Failed {
    /// When it was seen (UTC, RFC 3339).
    pub at: String,
    /// The run.
    pub run: RunId,
    /// The task's incident it belongs to, from 1.
    pub incident: u32,
    /// The cause's kind (`model`, `auth`, `quota`, `network`, `unknown`).
    pub kind: String,
    /// The line the agent printed that says so, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

/// One line of the ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum RunEntry {
    /// A run began.
    Started(Started),
    /// A headless run ended.
    Ended(Ended),
    /// A run failed, and why.
    Failed(Failed),
}

/// The ledger as read: its entries, and how many lines did not read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ledger {
    /// Its entries, oldest first.
    pub entries: Vec<RunEntry>,
    /// Lines that are not an entry kitchn knows (blank lines aside).
    pub unreadable: usize,
}

impl Ledger {
    /// The latest run of `task` the ledger names, if any.
    #[must_use]
    pub fn latest_run(&self, task: &TaskId) -> Option<&RunId> {
        self.entries.iter().rev().find_map(|e| match e {
            RunEntry::Started(s) if s.run.task() == task => Some(&s.run),
            RunEntry::Started(_) | RunEntry::Ended(_) | RunEntry::Failed(_) => None,
        })
    }
}

/// The ledger's file.
fn path(home: &Home) -> PathBuf {
    home.root().join("runs.jsonl")
}

/// Appends `entry` to the house's ledger, as one write, with secrets taken
/// out ([`crate::redact`]).
///
/// # Errors
/// [`Error::Record`] when it cannot be written as JSON, [`Error::Write`]
/// when the ledger cannot be written.
pub fn record(home: &Home, entry: &RunEntry) -> Result<()> {
    let p = path(home);
    let line = serde_json::to_string(entry).map_err(|source| Error::Record {
        path: p.clone(),
        source,
    })?;
    let line = format!("{}\n", crate::redact(&line));
    let mut f = crate::private::options()
        .create(true)
        .append(true)
        .open(&p)
        .map_err(|source| Error::Write {
            path: p.clone(),
            source,
        })?;
    f.write_all(line.as_bytes())
        .map_err(|source| Error::Write { path: p, source })
}

/// The house's ledger; none yet reads as empty.
///
/// # Errors
/// [`Error::Read`] when the ledger exists but cannot be read.
pub fn read(home: &Home) -> Result<Ledger> {
    let p = path(home);
    match fs::read_to_string(&p) {
        Ok(text) => Ok(parse(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
        Err(source) => Err(Error::Read { path: p, source }),
    }
}

/// The ledger in `text`, counting the lines that do not read.
#[must_use]
pub fn parse(text: &str) -> Ledger {
    let mut ledger = Ledger::default();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str(line) {
            Ok(entry) => ledger.entries.push(entry),
            Err(_) => ledger.unreadable = ledger.unreadable.saturating_add(1),
        }
    }
    ledger
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> TaskId {
        TaskId::new(s).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn run(task: &str, nanos: u128) -> RunId {
        RunId::new(id(task), nanos)
    }

    #[test]
    fn every_post_maps_back_to_its_role_and_the_drafter_has_none() {
        for post in Post::ALL {
            let back = match post {
                // A quick step runs as the cook it serves, under its station.
                Post::Quick => Post::Cook,
                Post::SousChef
                | Post::Cook
                | Post::Inspector
                | Post::Expediter
                | Post::Commis
                | Post::Gardener
                | Post::Pass => post,
            };
            assert_eq!(RunRole::from(post).post(), Some(back), "{post:?}");
        }
        assert_eq!(RunRole::IssueDrafter.post(), None);
    }

    #[test]
    fn entries_round_trip_through_the_ledger_in_order() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(
            read(&home).ok(),
            Some(Ledger::default()),
            "no ledger: no runs"
        );
        let started = RunEntry::Started(Started {
            at: "2026-12-21T10:00:00Z".into(),
            run: run("acme-i1-inspect-1", 7),
            role: RunRole::Inspector,
            agent: Agent::Claude,
            model: Some("opus".into()),
            inspects: Some(run("acme-i1", 5)),
        });
        let ended = RunEntry::Ended(Ended {
            at: "2026-12-21T10:05:00Z".into(),
            run: run("acme-i1-inspect-1", 7),
            agent: Agent::Codex,
            model: None,
            exit: 0,
            usage: Some(Usage {
                input_tokens: 10,
                output_tokens: 2,
                ..Usage::default()
            }),
            verdict: Some(Verdict::Revise),
            findings: Some(Findings {
                high: 1,
                medium: 0,
                low: 2,
            }),
        });
        for e in [&started, &ended] {
            record(&home, e).unwrap_or_else(|e| unreachable!("{e}"));
        }
        let ledger = read(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(ledger.entries, [started, ended]);
        assert_eq!(ledger.unreadable, 0);
        assert_eq!(
            ledger.latest_run(&id("acme-i1-inspect-1")),
            Some(&run("acme-i1-inspect-1", 7))
        );
        assert_eq!(
            ledger.latest_run(&id("acme-i1")),
            None,
            "named, never started"
        );
        let text = fs::read_to_string(path(&home)).unwrap_or_default();
        assert!(
            text.starts_with(r#"{"event":"started","at":"#)
                && text.contains(r#""run":"acme-i1-inspect-1#7""#),
            "one tagged line each: {text}"
        );
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn a_failure_keeps_its_cause_on_its_run() {
        let failed = RunEntry::Failed(Failed {
            at: "2026-12-21T10:00:00Z".into(),
            run: run("acme-i1", 7),
            incident: 2,
            kind: "model".into(),
            line: Some("model_not_found".into()),
        });
        let line = serde_json::to_string(&failed).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(line.starts_with(r#"{"event":"failed","#), "{line}");
        let ledger = parse(&format!("{line}\n"));
        assert_eq!(ledger.entries, [failed]);
        assert_eq!(ledger.unreadable, 0);
        // A failure line names no new run.
        assert_eq!(ledger.latest_run(&id("acme-i1")), None);
    }

    #[test]
    fn the_ledger_keeps_counts_and_drops_a_secret_in_a_cause() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let failed = |line: &str| {
            RunEntry::Failed(Failed {
                at: "2026-12-21T10:00:00Z".into(),
                run: run("acme-i1", 7),
                incident: 1,
                kind: "auth".into(),
                line: Some(line.into()),
            })
        };
        record(
            &home,
            &failed("401: Authorization: Bearer sk-ant-api03-0123456789abcdefghijkl"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let text = fs::read_to_string(path(&home)).unwrap_or_default();
        assert!(!text.contains("sk-ant"), "{text}");
        assert_eq!(
            parse(&text).entries,
            [failed("401: Authorization: [redacted]")]
        );
        let usage = Usage {
            input_tokens: 10,
            output_tokens: 2,
            cache_read_tokens: 3,
            cache_write_tokens: 4,
        };
        let line = serde_json::to_string(&usage).unwrap_or_default();
        assert_eq!(crate::redact(&line), line);
    }

    #[test]
    fn run_ids_read_back_and_refuse_what_is_not_one() {
        let r = run("acme-i1.x", 1_766_300_000_123_456_789);
        assert_eq!(r.to_string(), "acme-i1.x#1766300000123456789");
        assert_eq!(r.to_string().parse::<RunId>().ok(), Some(r));
        for bad in ["acme-i1", "acme-i1#", "#5", "acme i1#5", "acme-i1#x"] {
            assert!(bad.parse::<RunId>().is_err(), "{bad}");
        }
        let fresh = RunId::fresh(id("acme-i2"));
        assert_eq!(fresh.task().as_str(), "acme-i2");
        assert_ne!(fresh, RunId::new(id("acme-i2"), 0));
    }

    #[test]
    fn lines_that_do_not_read_are_counted_not_dropped_silently() {
        let text = concat!(
            "not json\n",
            r#"{"event":"started","at":"t","run":"a-i1#1","role":"cook","agent":"claude"}"#,
            "\n\n",
            r#"{"event":"started","at":"t","run":"a-i2#1","role":"chef","agent":"claude"}"#,
            "\n",
            r#"{"event":"started","at":"t","run":"a-i3","role":"cook","agent":"claude"}"#,
            "\n",
            r#"{"event":"lunch"}"#,
            "\n"
        );
        let ledger = parse(text);
        assert_eq!(ledger.entries.len(), 1, "{ledger:?}");
        assert_eq!(ledger.unreadable, 4, "the blank line is not one");
        assert!(matches!(
            ledger.entries.first(),
            Some(RunEntry::Started(s)) if s.model.is_none() && s.role == RunRole::Cook
        ));
        assert_eq!(parse(""), Ledger::default());
    }

    #[test]
    fn findings_are_counted_by_severity_from_numbered_lines_only() {
        let result = "Subject: a-i1\nVerdict: revise\nFindings:\n\
            1. [high] parse: panics. Evidence: src/a.rs:3\n\
            2. [Medium] docs: stale\n\
            3. [low] name\n  10. [low] another\n\
            - [high] not numbered\n\
            4. [critical] unknown severity\n\
            Confirmed: 1. [high] is quoted here, not listed\n";
        assert_eq!(
            Findings::parse(result),
            Findings {
                high: 1,
                medium: 1,
                low: 2
            }
        );
        assert_eq!(Findings::parse(""), Findings::default());
    }

    #[test]
    fn verdicts_read_their_words_and_say_whether_they_pass() {
        for v in [
            Verdict::Sound,
            Verdict::Revise,
            Verdict::Blocked,
            Verdict::Approve,
            Verdict::ChangesRequested,
        ] {
            assert_eq!(v.as_str().parse::<Verdict>().ok(), Some(v));
        }
        assert!(Verdict::Sound.passes() && Verdict::Approve.passes());
        assert!(!Verdict::Revise.passes() && !Verdict::Blocked.passes());
        assert!("fine".parse::<Verdict>().is_err());
    }

    #[test]
    fn usage_and_findings_add_up_without_overflow() {
        let big = Usage {
            input_tokens: u64::MAX,
            output_tokens: 1,
            ..Usage::default()
        };
        assert_eq!(big.plus(big).input_tokens, u64::MAX);
        assert_eq!(big.plus(Usage::default()).output_tokens, 1);
        let f = Findings {
            high: u32::MAX,
            medium: 1,
            low: 0,
        };
        assert_eq!(f.plus(f).high, u32::MAX);
        assert_eq!(f.plus(f).medium, 2);
    }

    #[test]
    fn every_post_is_a_run_role_of_the_same_name() {
        for post in Post::ALL.into_iter().filter(|p| *p != Post::Quick) {
            let role = RunRole::from(post);
            assert_eq!(role.as_str(), post.label().to_lowercase());
        }
        assert_eq!(RunRole::from(Post::Quick), RunRole::Cook);
        assert_eq!(RunRole::IssueDrafter.to_string(), "issue-drafter");
    }
}
