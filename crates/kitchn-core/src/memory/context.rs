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

use super::{Memory, capped, write_private};
use crate::error::{Error, Result};

const ACCEPTED: &str = "context.json";
const DRAFT: &str = "context-draft.json";
const RUN: &str = "context-run.json";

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
    /// When a run last ended without a draft: no refresh for a day after.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<String>,
    /// Why it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// When the heartbeat last compared the context with its branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    /// How many commits the accepted context was behind then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<u64>,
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
                "a context draft from {task} waits for a decision: kitchn context accept, or kitchn context reject --why \"<reason>\""
            ),
        }
    }
}

impl Memory {
    fn json<T: for<'de> Deserialize<'de>>(&self, name: &str) -> Result<Option<T>> {
        self.checked()?;
        let path = self.dir.join(name);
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
        let tmp = self.dir.join(format!("{name}.tmp"));
        write_private(&tmp, &json)?;
        fs::rename(&tmp, &path).map_err(|source| Error::Write { path, source })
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
    fn busy(&self, run: &ContextRun) -> Result<Option<Busy>> {
        if let Some(task) = &run.task {
            return Ok(Some(Busy::Running(task.clone())));
        }
        Ok(self.context_draft()?.map(|d| Busy::Pending(d.task)))
    }

    /// Records a run as started, unless one is at work or a draft waits
    /// (checked and written under the folder's lock: at most one at a time).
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
        self.put_json(RUN, &run)
    }

    /// Ends the run of `task` without a draft: its launch failed, or it
    /// ended with nothing. The failure holds back refreshes for a day.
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

    /// Records a refresh that could not start (no run was recorded): it
    /// holds back refreshes for a day, as a failed run does.
    ///
    /// # Errors
    /// When the state cannot be written.
    pub fn note_context_failure(&self, why: &str, now: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut run = self.context_run()?;
        if run.task.is_none() {
            run.failed_at = Some(now.to_owned());
            run.failure = Some(why.to_owned());
        }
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
        if text.is_empty() {
            run.failed_at = Some(now.to_owned());
            run.failure = Some("the commis wrote no overview".into());
            self.put_json(RUN, &run)?;
            return Err(Error::Invalid(format!("{task} wrote no overview")));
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

    /// Records what the heartbeat found: `behind` commits at `now`.
    ///
    /// # Errors
    /// When the state cannot be written.
    pub fn note_context_check(&self, behind: Option<u64>, now: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut run = self.context_run()?;
        run.checked_at = Some(now.to_owned());
        run.behind = behind;
        self.put_json(RUN, &run)
    }

    /// Accepts the pending draft: it replaces the accepted context and goes
    /// into the next briefs. Over the cap nothing changes.
    ///
    /// # Errors
    /// [`Error::Invalid`] without a draft; [`Error::ContextFull`] over the
    /// cap; a write error.
    pub fn accept_context(&self, by: &str, now: &str) -> Result<AcceptedContext> {
        let _lock = self.lock()?;
        let Some(draft) = self.context_draft()? else {
            return Err(Error::Invalid("no context draft waits".into()));
        };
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
        self.put_json(ACCEPTED, &accepted)?;
        self.remove(DRAFT)?;
        let mut run = self.context_run()?;
        run.behind = Some(0);
        self.put_json(RUN, &run)?;
        self.note_in_ledger(
            "decided.log",
            &[format!(
                "context-{} accepted by {by}",
                accepted.draft.commit
            )],
        )?;
        Ok(accepted)
    }

    /// Rejects the pending draft: it is removed and noted with `why`; the
    /// accepted context stays.
    ///
    /// # Errors
    /// [`Error::Invalid`] without a draft; a write error.
    pub fn reject_context(&self, by: &str, why: &str) -> Result<ContextDraft> {
        let _lock = self.lock()?;
        let Some(draft) = self.context_draft()? else {
            return Err(Error::Invalid("no context draft waits".into()));
        };
        self.remove(DRAFT)?;
        let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
        self.note_in_ledger(
            "decided.log",
            &[format!("context-{} rejected by {by}: {why}", draft.commit)],
        )?;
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

fn clear_task(run: &mut ContextRun) {
    run.task = None;
    run.commit = None;
    run.branch = None;
    run.root = None;
    run.started_at = None;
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

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_finished_run_becomes_a_draft_that_reaches_briefs_only_once_accepted() {
        let (_tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "abc123def4567890"));
        let draft = ok(m.draft_context("shop-context-1", "\n# Shop\n\nA store.\n", NOW));
        assert_eq!(draft.text, "# Shop\n\nA store.");
        assert_eq!(draft.commit, "abc123def4567890");
        assert_eq!(draft.branch, "main");
        assert_eq!(ok(m.context_run()).task, None);
        // Pending: not in briefs.
        assert_eq!(ok(m.context_for_brief()), "");
        let accepted = ok(m.accept_context("owner", NOW));
        assert_eq!(accepted.accepted_by, "owner");
        assert_eq!(ok(m.context_draft()), None);
        assert_eq!(
            ok(m.context_for_brief()),
            "Made from main at abc123def456 on 2026-12-18.\n\n# Shop\n\nA store."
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
        ok(m.draft_context("shop-context-1", "overview", NOW));
        let third = start(&m, "shop-context-3", "c2");
        assert!(
            matches!(&third, Err(Error::Invalid(w)) if w.contains("waits for a decision")),
            "{third:?}"
        );
        let rejected = ok(m.reject_context("sous-chef", "too long"));
        assert_eq!(rejected.task, "shop-context-1");
        ok(start(&m, "shop-context-3", "c2"));
        let log = fs::read_to_string(m.dir().join("decided.log")).unwrap_or_default();
        assert!(
            log.contains("context-c1 rejected by sous-chef: too long"),
            "{log}"
        );
    }

    #[test]
    fn an_empty_result_or_a_failure_ends_the_run_and_is_dated() {
        let (_tmp, m) = mem(4096);
        ok(start(&m, "shop-context-1", "c1"));
        assert!(m.draft_context("shop-context-1", "  \n", NOW).is_err());
        let run = ok(m.context_run());
        assert_eq!((run.task, run.failed_at.as_deref()), (None, Some(NOW)));
        assert_eq!(ok(m.context_draft()), None);
        ok(start(&m, "shop-context-2", "c1"));
        // Another task's failure changes nothing.
        ok(m.fail_context_run("shop-context-9", "gone", "2026-12-19T00:00:00Z"));
        assert_eq!(ok(m.context_run()).task.as_deref(), Some("shop-context-2"));
        // A refresh that could not start does not touch a run at work.
        ok(m.note_context_failure("no checkout", "2026-12-19T00:00:00Z"));
        assert_eq!(ok(m.context_run()).failed_at.as_deref(), Some(NOW));
        ok(m.fail_context_run("shop-context-2", "pane gone", "2026-12-19T00:00:00Z"));
        let run = ok(m.context_run());
        assert_eq!(run.failure.as_deref(), Some("pane gone"));
        assert_eq!(run.failed_at.as_deref(), Some("2026-12-19T00:00:00Z"));
    }

    #[test]
    fn a_draft_over_the_cap_is_not_accepted_and_the_old_context_stays() {
        let (_tmp, m) = mem(64);
        ok(start(&m, "shop-context-1", "c1"));
        ok(m.draft_context("shop-context-1", "short", NOW));
        ok(m.accept_context("owner", NOW));
        ok(start(&m, "shop-context-2", "c2"));
        ok(m.draft_context("shop-context-2", &"x".repeat(65), NOW));
        assert!(matches!(
            m.accept_context("owner", NOW),
            Err(Error::ContextFull { size: 65, cap: 64 })
        ));
        assert_eq!(ok(m.context()).map(|c| c.draft.text), Some("short".into()));
        assert!(ok(m.context_draft()).is_some());
    }

    #[test]
    fn deciding_without_a_draft_and_a_draft_from_another_task_are_refused() {
        let (_tmp, m) = mem(4096);
        assert!(matches!(
            m.accept_context("owner", NOW),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            m.reject_context("owner", "x"),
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
        ok(m.draft_context("shop-context-1", "x", NOW));
        ok(m.accept_context("owner", NOW));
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
        assert!(line_diff("", "").is_empty());
    }
}
