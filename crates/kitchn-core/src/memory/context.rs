//! The project context: an overview of the project a read-only commis wrote
//! from the default branch, put ahead of the memory in every brief once the
//! owner or the sous-chef accepted it.
//!
//! It lives in the memory folder, with its privacy, lock and size cap:
//! `context.json` holds the accepted overview, `context-draft.json` the one
//! proposal waiting for a decision, and `context-run.json` the commis that
//! is writing one (and when the last one failed). A draft never replaces
//! the accepted overview by itself.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{Memory, capped, not_a_link, replace_private};
use crate::error::{Error, Result};

const ACCEPTED: &str = "context.json";
const DRAFT: &str = "context-draft.json";
const RUN: &str = "context-run.json";

/// The shortest draft kept, in bytes: the brief asks for 2 to 3 KB.
pub const MIN_DRAFT_BYTES: u64 = 1024;

/// An overview and where it was made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextDraft {
    /// The overview, as the commis wrote it.
    pub text: String,
    /// The default branch it read (`main`).
    pub branch: String,
    /// That branch's commit it read.
    pub commit: String,
    /// The repository's main checkout, for the refresh to compare against.
    pub root: PathBuf,
    /// The commis task that wrote it.
    pub task: String,
    /// When it was written (UTC).
    pub made_at: String,
}

impl ContextDraft {
    /// Its text's content hash: 16 hex digits (64-bit FNV-1a), to name the
    /// exact draft someone reviewed. Not a security measure.
    #[must_use]
    pub fn hash(&self) -> String {
        let h = self.text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        format!("{h:016x}")
    }

    /// The name a decision gives it: `<task>@<hash>`.
    pub fn key(&self) -> DraftKey {
        DraftKey {
            task: self.task.clone(),
            hash: self.hash(),
        }
    }
}

/// A draft as someone reviewed it: its task and content hash. A decision
/// naming it is refused once the pending draft is another.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct DraftKey {
    task: String,
    hash: String,
}

impl std::str::FromStr for DraftKey {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        let bad = || {
            Error::Invalid(format!(
                "{s:?} does not name a context draft: use the <task>@<hash> kitchn context show prints"
            ))
        };
        let (task, hash) = s.split_once('@').ok_or_else(bad)?;
        if task.is_empty() || hash.len() != 16 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(bad());
        }
        Ok(Self {
            task: task.to_owned(),
            hash: hash.to_ascii_lowercase(),
        })
    }
}

impl std::fmt::Display for DraftKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.task, self.hash)
    }
}

/// The accepted overview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptedContext {
    /// The overview and its origin.
    #[serde(flatten)]
    pub draft: ContextDraft,
    /// Who accepted it: `owner` or `sous-chef`.
    pub accepted_by: String,
    /// When (UTC).
    pub accepted_at: String,
}

/// A commis writing a draft, and how the last one went.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContextRun {
    /// The commis at work, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The commit it reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The branch that commit is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The repository's main checkout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<PathBuf>,
    /// When it started (UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// When a run last ended without a draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<String>,
    /// Why it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// How many commits the accepted context was behind its branch when
    /// the heartbeat last compared them (local refs only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<u64>,
    /// The accepted commit the sous-chef was last told is stale: told once
    /// per staleness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub told_stale: Option<String>,
    /// Whether its worker was seen open: `starting` from before the launch
    /// until it returns. A record without it is running.
    #[serde(skip_serializing_if = "RunState::is_running")]
    pub state: RunState,
}

/// Where a context run's launch stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunState {
    /// Its worker was seen open (or the record predates this field).
    #[default]
    Running,
    /// Recorded before its worker opened; kept when the launch's outcome
    /// is uncertain, so a second worker is never started over it.
    Starting,
}

impl RunState {
    /// Whether the worker was seen open.
    #[must_use]
    pub fn is_running(&self) -> bool {
        match self {
            Self::Running => true,
            Self::Starting => false,
        }
    }
}

/// A run to record as started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStart<'a> {
    /// The commis task.
    pub task: &'a str,
    /// The commit it reads.
    pub commit: &'a str,
    /// Its branch.
    pub branch: &'a str,
    /// The main checkout.
    pub root: PathBuf,
    /// Now (UTC).
    pub now: &'a str,
}

/// Why a context run may not start now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Busy {
    /// A commis is writing one.
    Running(String),
    /// A draft waits for a decision.
    Pending(String),
}

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running(task) => write!(
                f,
                "a context commis is already at work ({task}); wait for its draft"
            ),
            Self::Pending(task) => write!(
                f,
                "a context draft from {task} waits for a decision: kitchn context show, then accept or reject it"
            ),
        }
    }
}

impl Memory {
    /// Reads a context file; a link is refused, not followed.
    fn json<T: for<'de> Deserialize<'de>>(&self, name: &str) -> Result<Option<T>> {
        self.checked()?;
        let path = self.dir.join(name);
        not_a_link(&path)?;
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(Error::Read { path, source }),
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|source| Error::Record { path, source })
    }

    fn put_json(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let path = self.dir.join(name);
        let json = serde_json::to_string_pretty(value).map_err(|source| Error::Record {
            path: path.clone(),
            source,
        })?;
        replace_private(&path, &json)
    }

    fn remove(&self, name: &str) -> Result<()> {
        let path = self.dir.join(name);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(Error::Write { path, source }),
        }
    }

    /// The accepted context, if any.
    ///
    /// # Errors
    /// When it cannot be read or parsed.
    pub fn context(&self) -> Result<Option<AcceptedContext>> {
        self.json(ACCEPTED)
    }

    /// The draft waiting for a decision, if any.
    ///
    /// # Errors
    /// When it cannot be read or parsed.
    pub fn context_draft(&self) -> Result<Option<ContextDraft>> {
        self.json(DRAFT)
    }

    /// The run state (empty when none was recorded).
    ///
    /// # Errors
    /// When it cannot be read or parsed.
    pub fn context_run(&self) -> Result<ContextRun> {
        Ok(self.json(RUN)?.unwrap_or_default())
    }

    /// Why no run may start now, if so: one is at work or a draft waits.
    ///
    /// # Errors
    /// When the state cannot be read.
    pub fn context_busy(&self) -> Result<Option<Busy>> {
        self.busy(&self.context_run()?)
    }

    fn busy(&self, run: &ContextRun) -> Result<Option<Busy>> {
        if let Some(task) = &run.task {
            return Ok(Some(Busy::Running(task.clone())));
        }
        Ok(self.context_draft()?.map(|d| Busy::Pending(d.task)))
    }

    /// Records a run as starting, before its worker is opened, unless one
    /// is at work or a draft waits: at most one at a time, and a launch
    /// that dies half-way leaves its run on record. Mark it opened with
    /// [`Self::context_run_opened`], or end it with
    /// [`Self::fail_context_run`] when it was not opened.
    ///
    /// # Errors
    /// [`Error::Invalid`] naming what is in the way; a write error.
    pub fn start_context_run(&self, start: &RunStart<'_>) -> Result<()> {
        let _lock = self.lock()?;
        let mut run = self.context_run()?;
        if let Some(busy) = self.busy(&run)? {
            return Err(Error::Invalid(busy.to_string()));
        }
        run.task = Some(start.task.to_owned());
        run.commit = Some(start.commit.to_owned());
        run.branch = Some(start.branch.to_owned());
        run.root = Some(start.root.clone());
        run.started_at = Some(start.now.to_owned());
        run.state = RunState::Starting;
        self.put_json(RUN, &run)
    }

    /// Records that `task`'s worker opened; another run's record is left
    /// alone.
    ///
    /// # Errors
    /// When the state cannot be read or written.
    pub fn context_run_opened(&self, task: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut run = self.context_run()?;
        if run.task.as_deref() != Some(task) {
            return Ok(());
        }
        run.state = RunState::Running;
        self.put_json(RUN, &run)
    }

    /// Ends the run of `task` without a draft: it ended with nothing.
    ///
    /// # Errors
    /// When the state cannot be written.
    pub fn fail_context_run(&self, task: &str, why: &str, now: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut run = self.context_run()?;
        if run.task.as_deref() != Some(task) {
            return Ok(());
        }
        clear_task(&mut run);
        run.failed_at = Some(now.to_owned());
        run.failure = Some(why.to_owned());
        self.put_json(RUN, &run)
    }

    /// Turns the run of `task`'s final message into the pending draft and
    /// ends the run. An empty message fails the run instead.
    ///
    /// # Errors
    /// [`Error::Invalid`] when `task` is not the run at work; a write error.
    pub fn draft_context(&self, task: &str, text: &str, now: &str) -> Result<ContextDraft> {
        let _lock = self.lock()?;
        let mut run = self.context_run()?;
        if run.task.as_deref() != Some(task) {
            return Err(Error::Invalid(format!(
                "{task} is not the context run at work"
            )));
        }
        let text = overview(text);
        let (Some(commit), Some(branch), Some(root)) =
            (run.commit.clone(), run.branch.clone(), run.root.clone())
        else {
            return Err(Error::Invalid(
                "the context run has no commit recorded".into(),
            ));
        };
        clear_task(&mut run);
        let size = u64::try_from(text.len()).unwrap_or(u64::MAX);
        let refused = if size < MIN_DRAFT_BYTES {
            Some((
                format!("the draft was {size} bytes: too short, under {MIN_DRAFT_BYTES}"),
                Error::Invalid(format!(
                    "{task}'s draft is {size} bytes: too short, under {MIN_DRAFT_BYTES}"
                )),
            ))
        } else if size > self.cap {
            Some((
                format!("the draft was {size} bytes, over the {}-byte cap", self.cap),
                Error::ContextFull {
                    size,
                    cap: self.cap,
                },
            ))
        } else {
            None
        };
        if let Some((why, e)) = refused {
            run.failed_at = Some(now.to_owned());
            run.failure = Some(why);
            self.put_json(RUN, &run)?;
            return Err(e);
        }
        let draft = ContextDraft {
            text,
            branch,
            commit,
            root,
            task: task.to_owned(),
            made_at: now.to_owned(),
        };
        self.put_json(DRAFT, &draft)?;
        run.failed_at = None;
        run.failure = None;
        self.put_json(RUN, &run)?;
        Ok(draft)
    }

    /// Records how many commits the accepted context is behind, and
    /// whether the sous-chef was told about its commit being stale.
    ///
    /// # Errors
    /// When the state cannot be written.
    pub fn note_context_staleness(&self, behind: u64, told: Option<&str>) -> Result<()> {
        let _lock = self.lock()?;
        let mut run = self.context_run()?;
        run.behind = Some(behind);
        if let Some(commit) = told {
            run.told_stale = Some(commit.to_owned());
        }
        self.put_json(RUN, &run)
    }

    /// The pending draft, if it is the one `key` names.
    fn draft_named(&self, key: &DraftKey) -> Result<ContextDraft> {
        match self.context_draft()? {
            Some(d) if d.key() == *key => Ok(d),
            Some(d) => Err(Error::Invalid(format!(
                "the pending context draft is {}, not {key}: read it again with kitchn context show",
                d.key()
            ))),
            None => Err(Error::Invalid(format!(
                "no context draft waits (not {key})"
            ))),
        }
    }

    /// Accepts the pending draft `key` names: it replaces the accepted
    /// context and goes into the next briefs; then the decision is logged
    /// and the draft removed. A retry after an interruption completes the
    /// rest. Over the cap, or when the pending draft is another, nothing
    /// changes.
    ///
    /// # Errors
    /// [`Error::Invalid`] without that draft; [`Error::ContextFull`] over
    /// the cap; a write error.
    pub fn accept_context(&self, key: &DraftKey, by: &str, now: &str) -> Result<AcceptedContext> {
        let _lock = self.lock()?;
        let draft = self.draft_named(key)?;
        let size = u64::try_from(draft.text.len()).unwrap_or(u64::MAX);
        if size > self.cap {
            return Err(Error::ContextFull {
                size,
                cap: self.cap,
            });
        }
        let accepted = AcceptedContext {
            draft,
            accepted_by: by.to_owned(),
            accepted_at: now.to_owned(),
        };
        // Installed first: a failed install records nothing. A retry after a
        // later failure finds the draft still pending and finishes.
        self.put_json(ACCEPTED, &accepted)?;
        self.note_in_ledger("decided.log", &[format!("context {key} accepted by {by}")])?;
        self.remove(DRAFT)?;
        let mut run = self.context_run()?;
        run.behind = Some(0);
        self.put_json(RUN, &run)?;
        Ok(accepted)
    }

    /// Rejects the pending draft `key` names, logging `why` first, then
    /// removing it; the accepted context stays.
    ///
    /// # Errors
    /// [`Error::Invalid`] without that draft; a write error.
    pub fn reject_context(&self, key: &DraftKey, by: &str, why: &str) -> Result<ContextDraft> {
        let _lock = self.lock()?;
        let draft = self.draft_named(key)?;
        if self.context()?.is_some_and(|c| c.draft == draft) {
            return Err(Error::Invalid(format!(
                "{key} is installed already: an accept was interrupted; finish it with kitchn context accept {key}"
            )));
        }
        let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
        self.note_in_ledger(
            "decided.log",
            &[format!("context {key} rejected by {by}: {why}")],
        )?;
        self.remove(DRAFT)?;
        Ok(draft)
    }

    /// The brief's context section: the accepted overview, cut to the cap,
    /// with where it was made from. Empty without one.
    ///
    /// # Errors
    /// When it cannot be read.
    pub fn context_for_brief(&self) -> Result<String> {
        let Some(c) = self.context()? else {
            return Ok(String::new());
        };
        let text = c.draft.text.trim();
        if text.is_empty() {
            return Ok(String::new());
        }
        let (kept, cut) = capped(text, self.cap);
        let short = c.draft.commit.get(..12).unwrap_or(&c.draft.commit);
        let date = c.draft.made_at.get(..10).unwrap_or(&c.draft.made_at);
        let note = if cut {
            format!("\n\n(Cut: the context is over its {}-byte cap.)", self.cap)
        } else {
            String::new()
        };
        Ok(format!(
            "Made from {} at {short} on {date}.\n\n{kept}{note}",
            c.draft.branch
        ))
    }
}

/// The most cells [`line_diff`]'s table may take; past it, the diff is the
/// old lines removed and the new ones added.
const MAX_DIFF_CELLS: usize = 250_000;

fn clear_task(run: &mut ContextRun) {
    run.task = None;
    run.commit = None;
    run.branch = None;
    run.root = None;
    run.started_at = None;
    run.state = RunState::Running;
}

/// The overview in a commis's final message: trimmed, and without a code
/// fence wrapped around all of it.
fn overview(message: &str) -> String {
    let t = message.trim();
    let inner = t
        .strip_prefix("```")
        .and_then(|rest| rest.split_once('\n'))
        .and_then(|(_, body)| body.trim_end().strip_suffix("```"));
    inner.unwrap_or(t).trim().to_owned()
}

/// One line of a diff between two overviews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    /// In both.
    Same(String),
    /// Only in the old one.
    Removed(String),
    /// Only in the new one.
    Added(String),
}

impl std::fmt::Display for DiffLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Same(l) => write!(f, "  {l}"),
            Self::Removed(l) => write!(f, "- {l}"),
            Self::Added(l) => write!(f, "+ {l}"),
        }
    }
}

/// The lines from `old` to `new` (longest common subsequence). Overviews
/// are a few kilobytes, so the table stays small.
#[must_use]
pub fn line_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let olds: Vec<&str> = old.lines().collect();
    let news: Vec<&str> = new.lines().collect();
    let width = news.len().saturating_add(1);
    if olds.len().saturating_add(1).saturating_mul(width) > MAX_DIFF_CELLS {
        let mut out: Vec<DiffLine> = olds
            .iter()
            .map(|l| DiffLine::Removed((*l).to_owned()))
            .collect();
        out.extend(news.iter().map(|l| DiffLine::Added((*l).to_owned())));
        return out;
    }
    // lcs[i * width + j]: the common length of a[i..] and b[j..].
    let mut lcs = vec![0_usize; olds.len().saturating_add(1).saturating_mul(width)];
    for i in (0..olds.len()).rev() {
        for j in (0..news.len()).rev() {
            let v = if olds.get(i) == news.get(j) {
                lcs.get((i + 1) * width + j + 1).copied().unwrap_or(0) + 1
            } else {
                let down = lcs.get((i + 1) * width + j).copied().unwrap_or(0);
                let right = lcs.get(i * width + j + 1).copied().unwrap_or(0);
                down.max(right)
            };
            if let Some(cell) = lcs.get_mut(i * width + j) {
                *cell = v;
            }
        }
    }
    let at = |i: usize, j: usize| lcs.get(i * width + j).copied().unwrap_or(0);
    let mut out = Vec::with_capacity(olds.len().max(news.len()));
    let (mut i, mut j) = (0, 0);
    while let (Some(x), Some(y)) = (olds.get(i), news.get(j)) {
        if x == y {
            out.push(DiffLine::Same((*x).to_owned()));
            i += 1;
            j += 1;
        } else if at(i + 1, j) >= at(i, j + 1) {
            out.push(DiffLine::Removed((*x).to_owned()));
            i += 1;
        } else {
            out.push(DiffLine::Added((*y).to_owned()));
            j += 1;
        }
    }
    out.extend(
        olds.iter()
            .skip(i)
            .map(|l| DiffLine::Removed((*l).to_owned())),
    );
    out.extend(
        news.iter()
            .skip(j)
            .map(|l| DiffLine::Added((*l).to_owned())),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::Home;

    const NOW: &str = "2026-12-18T10:15:00Z";

    fn mem(cap: u64) -> (tempfile::TempDir, Memory) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let m = Memory::new(&Home::new(tmp.path()), "shop", cap)
            .unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, m)
    }

    fn start(m: &Memory, task: &str, commit: &str) -> Result<()> {
        m.start_context_run(&RunStart {
            task,
            commit,
            branch: "main",
            root: PathBuf::from("/src/shop"),
            now: NOW,
        })
    }

    fn key(m: &Memory) -> DraftKey {
        ok(m.context_draft()).map_or_else(|| unreachable!("a draft"), |d| d.key())
    }

    /// A draft long enough to keep: `tag`, then filler.
    fn long(tag: &str) -> String {
        format!("{tag}\n{}", "x".repeat(1100))
    }

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_finished_run_becomes_a_draft_that_reaches_briefs_only_once_accepted() {
        let (_tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "abc123def4567890"));
        let body = long("# Shop\n\nA store.");
        let draft = ok(m.draft_context("shop-context-1", &format!("\n{body}\n"), NOW));
        assert_eq!(draft.text, body);
        assert_eq!(draft.commit, "abc123def4567890");
        assert_eq!(draft.branch, "main");
        assert_eq!(ok(m.context_run()).task, None);
        // Pending: not in briefs.
        assert_eq!(ok(m.context_for_brief()), "");
        let accepted = ok(m.accept_context(&key(&m), "owner", NOW));
        assert_eq!(accepted.accepted_by, "owner");
        assert_eq!(ok(m.context_draft()), None);
        assert_eq!(
            ok(m.context_for_brief()),
            format!("Made from main at abc123def456 on 2026-12-18.\n\n{body}")
        );
    }

    #[test]
    fn only_one_run_at_a_time_and_none_while_a_draft_waits() {
        let (_tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "c1"));
        let second = start(&m, "shop-context-2", "c1");
        assert!(
            matches!(&second, Err(Error::Invalid(w)) if w.contains("already at work (shop-context-1)")),
            "{second:?}"
        );
        ok(m.draft_context("shop-context-1", &long("overview"), NOW));
        let third = start(&m, "shop-context-3", "c2");
        assert!(
            matches!(&third, Err(Error::Invalid(w)) if w.contains("waits for a decision")),
            "{third:?}"
        );
        let rejected = ok(m.reject_context(&key(&m), "sous-chef", "too long"));
        assert_eq!(rejected.task, "shop-context-1");
        ok(start(&m, "shop-context-3", "c2"));
        let log = fs::read_to_string(m.dir().join("decided.log")).unwrap_or_default();
        assert!(
            log.contains(&format!(
                "context {} rejected by sous-chef: too long",
                rejected.key()
            )),
            "{log}"
        );
    }

    #[test]
    fn a_short_result_or_a_failure_ends_the_run_and_is_dated() {
        let (_tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "c1"));
        let short = m.draft_context("shop-context-1", &"y".repeat(1023), NOW);
        assert!(
            matches!(&short, Err(Error::Invalid(w)) if w.contains("is 1023 bytes: too short, under 1024")),
            "{short:?}"
        );
        assert_eq!(
            ok(m.context_run()).failure.as_deref(),
            Some("the draft was 1023 bytes: too short, under 1024")
        );
        ok(start(&m, "shop-context-0", "c1"));
        assert!(m.draft_context("shop-context-0", "  \n", NOW).is_err());
        let run = ok(m.context_run());
        assert_eq!((run.task, run.failed_at.as_deref()), (None, Some(NOW)));
        assert_eq!(ok(m.context_draft()), None);
        ok(start(&m, "shop-context-2", "c1"));
        // Another task's failure changes nothing.
        ok(m.fail_context_run("shop-context-9", "gone", "2026-12-19T00:00:00Z"));
        assert_eq!(ok(m.context_run()).task.as_deref(), Some("shop-context-2"));
        ok(m.fail_context_run("shop-context-2", "pane gone", "2026-12-19T00:00:00Z"));
        let run = ok(m.context_run());
        assert_eq!(run.failure.as_deref(), Some("pane gone"));
        assert_eq!(run.failed_at.as_deref(), Some("2026-12-19T00:00:00Z"));
    }

    #[test]
    fn a_draft_over_the_cap_is_refused_at_collection_with_its_size() {
        let (_tmp, m) = mem(2048);
        ok(start(&m, "shop-context-1", "c1"));
        ok(m.draft_context("shop-context-1", &long("short"), NOW));
        ok(m.accept_context(&key(&m), "owner", NOW));
        ok(start(&m, "shop-context-2", "c2"));
        assert!(matches!(
            m.draft_context("shop-context-2", &"x".repeat(2049), NOW),
            Err(Error::ContextFull {
                size: 2049,
                cap: 2048
            })
        ));
        let run = ok(m.context_run());
        assert_eq!(
            (run.task, run.failure.as_deref()),
            (
                None,
                Some("the draft was 2049 bytes, over the 2048-byte cap")
            )
        );
        assert_eq!(ok(m.context_draft()), None);
        assert_eq!(ok(m.context()).map(|c| c.draft.text), Some(long("short")));
        // Exactly the cap is kept.
        ok(start(&m, "shop-context-3", "c3"));
        ok(m.draft_context("shop-context-3", &"y".repeat(2048), NOW));
    }

    #[test]
    fn a_decision_names_the_draft_it_saw_and_a_changed_one_is_refused() {
        let (_tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "c1"));
        ok(m.draft_context("shop-context-1", &long("seen"), NOW));
        let seen = key(&m);
        // Replaced meanwhile (another decider rejected it, a new run drafted).
        ok(m.reject_context(&seen, "owner", "redo"));
        ok(start(&m, "shop-context-2", "c2"));
        ok(m.draft_context("shop-context-2", &long("unseen"), NOW));
        for refused in [
            m.accept_context(&seen, "sous-chef", NOW).map(drop),
            m.reject_context(&seen, "sous-chef", "x").map(drop),
        ] {
            assert!(
                matches!(&refused, Err(Error::Invalid(w)) if w.contains("not shop-context-1@")),
                "{refused:?}"
            );
        }
        assert_eq!(ok(m.context()), None);
        // Same task, other text: another hash.
        let tampered: DraftKey = format!("shop-context-2@{}", "0".repeat(16))
            .parse()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(m.accept_context(&tampered, "owner", NOW).is_err());
        ok(m.accept_context(&key(&m), "owner", NOW));
        assert_eq!(ok(m.context()).map(|c| c.draft.text), Some(long("unseen")));
    }

    #[test]
    fn a_failed_install_records_nothing_and_an_interrupted_accept_finishes() {
        let (tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "c1"));
        ok(m.draft_context("shop-context-1", &long("one"), NOW));
        let k = key(&m);
        // The install fails (a link where context.json goes): nothing logged.
        let outside = tmp.path().join("outside");
        let _ = fs::write(&outside, "{}");
        let _ = std::os::unix::fs::symlink(&outside, m.dir().join(ACCEPTED));
        assert!(m.accept_context(&k, "owner", NOW).is_err());
        let log = || fs::read_to_string(m.dir().join("decided.log")).unwrap_or_default();
        assert_eq!(log(), "");
        let _ = fs::remove_file(m.dir().join(ACCEPTED));
        // Installed, then interrupted before the log: a reject is refused,
        // and accepting again finishes with one decision.
        ok(m.put_json(
            ACCEPTED,
            &AcceptedContext {
                draft: ok(m.context_draft()).unwrap_or_else(|| unreachable!("a draft")),
                accepted_by: "owner".into(),
                accepted_at: NOW.into(),
            },
        ));
        let refused = m.reject_context(&k, "sous-chef", "no");
        assert!(
            matches!(&refused, Err(Error::Invalid(w)) if w.contains("installed already")),
            "{refused:?}"
        );
        ok(m.accept_context(&k, "owner", NOW));
        assert_eq!(log(), format!("context {k} accepted by owner\n"));
        assert_eq!(ok(m.context_draft()), None);
    }

    #[test]
    fn a_draft_key_parses_only_task_at_sixteen_hex_digits() {
        let k: DraftKey = "shop-context-1@00ff00ff00ff00FF"
            .parse()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(k.to_string(), "shop-context-1@00ff00ff00ff00ff");
        for bad in ["shop", "@00ff00ff00ff00ff", "t@00ff", "t@zzzzzzzzzzzzzzzz"] {
            assert!(bad.parse::<DraftKey>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_run_is_on_record_as_starting_before_its_worker_opens() {
        let (_tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "c1"));
        let run = ok(m.context_run());
        assert_eq!(run.state, RunState::Starting);
        assert_eq!(run.task.as_deref(), Some("shop-context-1"));
        // A second start is refused while the first may be opening.
        assert!(start(&m, "shop-context-2", "c1").is_err());
        // Another task's opening changes nothing; its own marks it running.
        ok(m.context_run_opened("shop-context-9"));
        assert_eq!(ok(m.context_run()).state, RunState::Starting);
        ok(m.context_run_opened("shop-context-1"));
        assert_eq!(ok(m.context_run()).state, RunState::Running);
    }

    #[test]
    fn a_launch_that_did_not_open_ends_its_run() {
        let (_tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "c1"));
        ok(m.fail_context_run("shop-context-1", "not opened: rex refused", NOW));
        let run = ok(m.context_run());
        assert_eq!(run.task, None);
        assert_eq!(run.failure.as_deref(), Some("not opened: rex refused"));
        ok(start(&m, "shop-context-2", "c1"));
    }

    #[test]
    fn a_run_record_without_a_state_reads_as_running() {
        let run: ContextRun = ok(serde_json::from_str(r#"{"task":"shop-context-1"}"#)
            .map_err(|e| Error::Invalid(e.to_string())));
        assert_eq!(run.state, RunState::Running);
        let written = ok(serde_json::to_string(&run).map_err(|e| Error::Invalid(e.to_string())));
        assert!(!written.contains("state"), "{written}");
        let starting = ContextRun {
            state: RunState::Starting,
            ..run
        };
        let written =
            ok(serde_json::to_string(&starting).map_err(|e| Error::Invalid(e.to_string())));
        assert!(written.contains(r#""state":"starting""#), "{written}");
    }

    #[test]
    fn linked_context_files_are_refused_for_reads_and_writes() {
        let (tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "c1"));
        let elsewhere = tmp.path().join("elsewhere.json");
        let _ = fs::write(&elsewhere, "{}");
        // A linked draft is not read.
        let _ = std::os::unix::fs::symlink(&elsewhere, m.dir().join(DRAFT));
        assert!(matches!(m.context_draft(), Err(Error::Invalid(_))));
        let _ = fs::remove_file(m.dir().join(DRAFT));
        // A linked aside copy is replaced, never written through.
        let _ = std::os::unix::fs::symlink(&elsewhere, m.dir().join("context-draft.json.tmp"));
        ok(m.draft_context("shop-context-1", &long("kept here"), NOW));
        assert_eq!(fs::read_to_string(&elsewhere).unwrap_or_default(), "{}");
        // A linked accepted file is neither read nor written through.
        let _ = std::os::unix::fs::symlink(&elsewhere, m.dir().join(ACCEPTED));
        assert!(matches!(m.context(), Err(Error::Invalid(_))));
        assert!(m.accept_context(&key(&m), "owner", NOW).is_err());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap_or_default(), "{}");
        assert!(ok(m.context_draft()).is_some(), "the draft still waits");
    }

    #[test]
    fn a_huge_diff_falls_back_to_removed_then_added() {
        let old = "o\n".repeat(600);
        let new = "n\n".repeat(600);
        let d = line_diff(&old, &new);
        assert_eq!(d.len(), 1200);
        assert_eq!(d.first(), Some(&DiffLine::Removed("o".into())));
        assert_eq!(d.last(), Some(&DiffLine::Added("n".into())));
    }

    #[test]
    fn deciding_without_a_draft_and_a_draft_from_another_task_are_refused() {
        let (_tmp, m) = mem(4096);
        let none: DraftKey = format!("shop-context-1@{}", "0".repeat(16))
            .parse()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            m.accept_context(&none, "owner", NOW),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            m.reject_context(&none, "owner", "x"),
            Err(Error::Invalid(_))
        ));
        ok(start(&m, "shop-context-1", "c1"));
        assert!(matches!(
            m.draft_context("shop-context-2", "x", NOW),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn the_context_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "c1"));
        ok(m.draft_context("shop-context-1", &long("x"), NOW));
        ok(m.accept_context(&key(&m), "owner", NOW));
        for name in [ACCEPTED, RUN] {
            let mode = ok(
                fs::metadata(m.dir().join(name)).map_err(|source| Error::Read {
                    path: m.dir().join(name),
                    source,
                }),
            )
            .permissions()
            .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
    }

    #[test]
    fn a_fenced_message_keeps_only_its_body() {
        assert_eq!(overview("```markdown\n# A\nb\n```\n"), "# A\nb");
        assert_eq!(overview("# A\n```sh\njust\n```"), "# A\n```sh\njust\n```");
        assert_eq!(overview(""), "");
    }

    #[test]
    fn the_diff_shows_removed_then_added_lines_around_common_ones() {
        let d: Vec<String> = line_diff("a\nb\nc", "a\nx\nc\nd")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(d, ["  a", "- b", "+ x", "  c", "+ d"]);
        assert_eq!(line_diff("", "n"), [DiffLine::Added("n".into())]);
        assert_eq!(line_diff("o", ""), [DiffLine::Removed("o".into())]);
        assert_eq!(line_diff("", ""), [] as [DiffLine; 0]);
    }
}
