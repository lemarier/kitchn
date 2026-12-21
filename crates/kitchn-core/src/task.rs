//! Task records: who works on what, where, in which Rex pane.
//!
//! A record is `<home>/tasks/<id>/meta.json`.
//! Fields kitchn does not model are kept as they are, so older records keep
//! what they hold.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{Error, Result};

/// A task's id, such as `eu-fstp-i89` or `eu-fstp-i89-inspect-2`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct TaskId(String);

impl TaskId {
    /// An existing task's id: ASCII letters, digits, `.`, `_` and `-`, not
    /// empty. Uppercase letters are read because kitchn's earlier shell
    /// runner kept the checkout's case (`MyApp-i7`); new ids come from
    /// [`TaskId::fresh`].
    ///
    /// # Errors
    /// [`Error::InvalidTaskId`] for anything else, which keeps ids safe in paths.
    pub fn new(s: &str) -> Result<Self> {
        Self::checked(s, true)
    }

    /// A new task's id: lowercase letters, digits, `.`, `_` and `-`, not empty.
    ///
    /// # Errors
    /// [`Error::InvalidTaskId`] for anything else, uppercase included.
    pub fn fresh(s: &str) -> Result<Self> {
        Self::checked(s, false)
    }

    fn checked(s: &str, upper: bool) -> Result<Self> {
        let ok = !s.is_empty()
            && !s.starts_with('.')
            && s.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || (upper && b.is_ascii_uppercase())
                    || b.is_ascii_digit()
                    || matches!(b, b'.' | b'_' | b'-')
            });
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(Error::InvalidTaskId(s.to_owned()))
        }
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

impl FromStr for TaskId {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        Self::new(s)
    }
}

impl<'de> Deserialize<'de> for TaskId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::new(&s).map_err(serde::de::Error::custom)
    }
}

/// A Rex pane's id, such as `block:01a28006-…`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct BlockId(String);

impl BlockId {
    /// Checks that the id starts with `block:`.
    ///
    /// # Errors
    /// [`Error::InvalidBlockId`] otherwise.
    pub fn new(s: &str) -> Result<Self> {
        match s.strip_prefix("block:") {
            Some(rest) if !rest.is_empty() => Ok(Self(s.to_owned())),
            _ => Err(Error::InvalidBlockId(s.to_owned())),
        }
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

impl<'de> Deserialize<'de> for BlockId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::new(&s).map_err(serde::de::Error::custom)
    }
}

/// What a worker does, after kitchn's role cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// Writes the code for one issue (station cook).
    Cook,
    /// Reviews a pull request at an exact head.
    Expediter,
    /// Researches a question.
    Commis,
    /// Plans a goal into issues.
    Gardener,
    /// Checks another worker's result.
    Inspector,
    /// Drafts one issue with the owner (`kitchn issue draft`).
    Drafter,
}

impl Role {
    /// Headless roles run once in `kitchn headless` and end; the others are
    /// interactive agent sessions.
    #[must_use]
    pub const fn is_headless(self) -> bool {
        match self {
            Self::Expediter | Self::Commis | Self::Inspector => true,
            Self::Cook | Self::Gardener | Self::Drafter => false,
        }
    }

    /// The worker's result, relative to its task folder.
    #[must_use]
    pub const fn output_file(self) -> &'static str {
        match self {
            Self::Cook => "report.md",
            Self::Gardener => "plan/plan.md",
            Self::Expediter => "review.md",
            Self::Commis => "research.md",
            Self::Inspector => "inspection.md",
            Self::Drafter => "draft.md",
        }
    }

    /// The name used in records and on screen.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cook => "cook",
            Self::Expediter => "expediter",
            Self::Commis => "commis",
            Self::Gardener => "gardener",
            Self::Inspector => "inspector",
            Self::Drafter => "drafter",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for Role {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "cook" => Ok(Self::Cook),
            "expediter" => Ok(Self::Expediter),
            "commis" => Ok(Self::Commis),
            "gardener" => Ok(Self::Gardener),
            "inspector" => Ok(Self::Inspector),
            "drafter" => Ok(Self::Drafter),
            other => Err(Error::UnknownRole(other.to_owned())),
        }
    }
}

/// The coding agent a worker runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    /// Claude Code.
    Claude,
    /// Codex CLI.
    Codex,
}

impl Agent {
    /// The other agent: inspections and reviews use it for an independent look.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Claude => Self::Codex,
            Self::Codex => Self::Claude,
        }
    }

    /// The name used in records, on screen and as the program name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

impl fmt::Display for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for Agent {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim() {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            other => Err(Error::UnknownAgent(other.to_owned())),
        }
    }
}

/// One task record (`meta.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskMeta {
    /// The task's id; also its folder name.
    pub id: TaskId,
    /// What the worker does.
    pub role: Role,
    /// The GitHub repository, `owner/name`.
    pub repo: String,
    /// The repository's main checkout.
    pub root: PathBuf,
    /// The checkout the worker runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
    /// The agent the worker runs.
    pub agent: Agent,
    /// The Rex tab (window) it runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// The Rex pane (block) it runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<BlockId>,
    /// The issue a cook works on.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_u64"
    )]
    pub issue: Option<u64>,
    /// The pull request an expediter reviews.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_u64"
    )]
    pub pr: Option<u64>,
    /// A cook's branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// What an inspection inspects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<TaskId>,
    /// When the task started (UTC, RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// When the task was released; a released task is closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at: Option<String>,
    /// Marked finished by hand (`kitchn done`): it counts as done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<MarkedDone>,
    /// Fields kitchn does not model, kept as they are.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A task marked finished by hand, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkedDone {
    /// When (UTC, RFC 3339).
    pub at: String,
    /// Why it is done, in the marker's words.
    pub why: String,
}

/// The record's mark (in [`TaskMeta::extra`]) for a task whose last pane did
/// not open.
pub const LAUNCH_FAILED: &str = "launch_failed";

/// The record's mark (in [`TaskMeta::extra`]) for a task made without a
/// pane that waits for the owner to start it (`kitchn adopt` without
/// `--start`).
pub const AWAITING_START: &str = "awaiting_start";

/// The [`crate::TaskState::Blocked`] kind of a task that waits to be started.
pub const START: &str = "start";

impl TaskMeta {
    /// A field kitchn keeps as text in [`TaskMeta::extra`], such as `goal` or
    /// `requested_by`; numbers are given as text too.
    #[must_use]
    pub fn extra_str(&self, key: &str) -> Option<String> {
        match self.extra.get(key)? {
            serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    /// Whether the task is still open (not released).
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.released_at.is_none()
    }

    /// Whether the task's last launch failed: its pane never opened.
    #[must_use]
    pub fn launch_failed(&self) -> bool {
        self.extra.get(LAUNCH_FAILED) == Some(&serde_json::Value::Bool(true))
    }

    /// Whether the task waits for the owner to start it: no pane was ever
    /// asked for ([`AWAITING_START`]).
    #[must_use]
    pub fn awaiting_start(&self) -> bool {
        self.extra.get(AWAITING_START) == Some(&serde_json::Value::Bool(true))
    }
}

/// Older records store some numbers as text.
fn lenient_u64<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumOrText {
        Num(u64),
        Text(String),
    }
    match Option::<NumOrText>::deserialize(d)? {
        None => Ok(None),
        Some(NumOrText::Num(n)) => Ok(Some(n)),
        Some(NumOrText::Text(s)) if s.trim().is_empty() => Ok(None),
        Some(NumOrText::Text(s)) => s.trim().parse().map(Some).map_err(serde::de::Error::custom),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hand_marked_done_reads_and_writes() {
        let base = serde_json::json!({
            "id": "eu-i1", "role": "cook", "repo": "x/eu", "root": "/r", "agent": "claude"
        });
        let plain: TaskMeta =
            serde_json::from_value(base.clone()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(plain.done, None);
        let mut marked = base.clone();
        marked["done"] = serde_json::json!({ "at": "t", "why": "pushed to PR #113" });
        let m: TaskMeta = serde_json::from_value(marked).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            m.done.as_ref().map(|d| d.why.as_str()),
            Some("pushed to PR #113")
        );
        assert!(!m.extra.contains_key("done"));
        let back = serde_json::to_value(&m).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back["done"]["at"], "t");
        let mut bad = base;
        bad["done"] = serde_json::json!("yes");
        assert!(serde_json::from_value::<TaskMeta>(bad).is_err());
    }

    #[test]
    fn only_a_true_launch_failed_mark_counts() {
        let base = serde_json::json!({
            "id": "eu-i1", "role": "cook", "repo": "x/eu", "root": "/r", "agent": "claude"
        });
        let read = |v: serde_json::Value| -> TaskMeta {
            serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"))
        };
        assert!(!read(base.clone()).launch_failed());
        let mut marked = base.clone();
        marked[LAUNCH_FAILED] = serde_json::json!(true);
        assert!(read(marked).launch_failed());
        for odd in [serde_json::json!(false), serde_json::json!("true")] {
            let mut v = base.clone();
            v[LAUNCH_FAILED] = odd;
            assert!(!read(v).launch_failed());
        }
    }

    #[test]
    fn task_id_accepts_kr_ids() {
        assert!(TaskId::new("eu-fstp-i89-inspect-2").is_ok());
        assert!(TaskId::new("scratchrepo-plan-x.y_z").is_ok());
    }

    #[test]
    fn task_id_rejects_empty_and_path_tricks() {
        for bad in ["", "../x", "a/b", ".hidden", "a b", "É-i7"] {
            assert!(TaskId::new(bad).is_err(), "{bad:?} should be refused");
            assert!(TaskId::fresh(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn an_old_runners_id_reads_but_is_never_made() {
        assert_eq!(
            TaskId::new("MyApp-i7").ok().as_ref().map(TaskId::as_str),
            Some("MyApp-i7")
        );
        assert!(matches!(
            TaskId::fresh("MyApp-i7"),
            Err(Error::InvalidTaskId(id)) if id == "MyApp-i7"
        ));
        assert!(TaskId::fresh("myapp-i7").is_ok());
        let read: std::result::Result<TaskId, _> = serde_json::from_str("\"MyApp-i7\"");
        assert!(read.is_ok());
    }

    #[test]
    fn block_id_needs_prefix() {
        assert!(BlockId::new("block:01a2").is_ok());
        assert!(BlockId::new("block:").is_err());
        assert!(BlockId::new("window:01a2").is_err());
    }

    #[test]
    fn role_round_trips_and_rejects_unknown() {
        for r in [
            Role::Cook,
            Role::Expediter,
            Role::Commis,
            Role::Gardener,
            Role::Inspector,
        ] {
            assert_eq!(r.as_str().parse::<Role>().ok(), Some(r));
        }
        assert!("chef".parse::<Role>().is_err());
        assert!(Role::Inspector.is_headless());
        assert!(!Role::Cook.is_headless());
    }

    #[test]
    fn agent_other_and_parse() {
        assert_eq!(Agent::Claude.other(), Agent::Codex);
        assert_eq!("codex\n".parse::<Agent>().ok(), Some(Agent::Codex));
        assert!("gpt".parse::<Agent>().is_err());
    }

    #[test]
    fn reads_a_kr_cook_record_and_keeps_unknown_fields() {
        let json = r#"{"id":"eu-fstp-i89","role":"cook","repo":"o/r","root":"/r","issue":89,
            "branch":"david/x","base":"origin/main","worktree":"/w","agent":"claude",
            "window":"window:1","block":"block:1","created_at":"2026-12-16T18:03:34Z","fix_round":"2"}"#;
        let m: TaskMeta = serde_json::from_str(json).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(m.issue, Some(89));
        assert_eq!(m.extra_str("fix_round").as_deref(), Some("2"));
        assert_eq!(m.extra_str("base").as_deref(), Some("origin/main"));
        let back = serde_json::to_value(&m).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back["base"], "origin/main");
        assert_eq!(back["issue"], 89);
    }

    #[test]
    fn reads_numbers_written_as_text() {
        let json =
            r#"{"id":"a","role":"expediter","repo":"o/r","root":"/r","agent":"codex","pr":"113"}"#;
        let m: TaskMeta = serde_json::from_str(json).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(m.pr, Some(113));
    }

    #[test]
    fn refuses_a_record_with_a_bad_role() {
        let json = r#"{"id":"a","role":"chef","repo":"o/r","root":"/r","agent":"codex"}"#;
        assert!(serde_json::from_str::<TaskMeta>(json).is_err());
    }
}
