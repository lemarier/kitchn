//! The owner's checkout against origin's default branch: how far behind its
//! local default branch is, and a fast-forward offered as a board question.
//!
//! The fast-forward runs only on the owner's answer, and only when the
//! checkout is on the default branch, its tracked files are unchanged and
//! origin's branch only adds to it (`git merge --ff-only`). Otherwise kitchn
//! says why it will not. It never touches another branch or a changed tree.

use std::fmt;
use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Asking, Home, Pick};

use crate::repo::run;
use crate::util::now_utc;

/// The answer that fast-forwards.
pub const FAST_FORWARD: &str = "fast-forward";
/// The answer that leaves it.
pub const NOT_NOW: &str = "not now";

/// Where the checkout's local default branch stands with origin's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    /// The default branch: `main`.
    pub branch: String,
    /// Commits origin has that it lacks.
    pub behind: u32,
    /// Commits it has that origin lacks.
    pub ahead: u32,
    /// The branch the checkout is on; None when detached.
    pub current: Option<String>,
    /// Tracked files have changes (untracked files do not count: a
    /// fast-forward that would overwrite one is refused by git itself).
    pub dirty: bool,
}

/// Why a fast-forward will not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Nothing to bring in.
    UpToDate,
    /// The local branch has commits origin lacks: only a merge or a
    /// rebase would join them.
    Diverged {
        /// Its own commits.
        ahead: u32,
    },
    /// The checkout is on another branch, or detached.
    OffBranch(Option<String>),
    /// Tracked files have changes.
    Dirty,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UpToDate => f.write_str("it is up to date"),
            Self::Diverged { ahead } => write!(
                f,
                "it has {ahead} commit{} origin lacks: merge or rebase it yourself",
                if *ahead == 1 { "" } else { "s" }
            ),
            Self::OffBranch(Some(b)) => write!(f, "the checkout is on {b}, not the default branch"),
            Self::OffBranch(None) => f.write_str("the checkout's HEAD is detached"),
            Self::Dirty => f.write_str("the checkout has uncommitted changes"),
        }
    }
}

impl Standing {
    /// Why a fast-forward would not run now; None when it would.
    #[must_use]
    pub fn refusal(&self) -> Option<Refusal> {
        if self.behind == 0 {
            Some(Refusal::UpToDate)
        } else if self.ahead > 0 {
            Some(Refusal::Diverged { ahead: self.ahead })
        } else if self.current.as_deref() != Some(self.branch.as_str()) {
            Some(Refusal::OffBranch(self.current.clone()))
        } else if self.dirty {
            Some(Refusal::Dirty)
        } else {
            None
        }
    }

    /// `main is 78 behind origin`; None when it is not behind.
    #[must_use]
    pub fn line(&self) -> Option<String> {
        (self.behind > 0).then(|| format!("{} is {} behind origin", self.branch, self.behind))
    }

    /// What `kitchn new` and the board's Setup say: how far behind, and
    /// what to do about it.
    #[must_use]
    pub fn summary(&self) -> Option<String> {
        let line = self.line()?;
        Some(match self.refusal() {
            None => format!("{line}: a question on the board offers a fast-forward"),
            Some(why) => format!("{line}; no fast-forward offered: {why}"),
        })
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let mut all = vec![
        "-C",
        root.to_str().context("the checkout's path is not UTF-8")?,
    ];
    all.extend_from_slice(args);
    Ok(run("git", &all, None)?.trim().to_owned())
}

fn count(root: &Path, range: &str) -> Result<u32> {
    git(root, &["rev-list", "--count", range])?
        .parse()
        .with_context(|| format!("counting {range}"))
}

/// Where the checkout at `root` stands, read from git as it is (`fetch`
/// first brings origin's default branch up to date). None when there is no
/// origin or no local default branch to compare.
///
/// # Errors
/// When git fails.
pub fn standing(root: &Path, fetch: bool) -> Result<Option<Standing>> {
    if git(root, &["remote", "get-url", "origin"]).is_err() {
        return Ok(None);
    }
    let base = crate::repo::Repo::default_base_of(root);
    let Some(branch) = base.strip_prefix("origin/").map(str::to_owned) else {
        return Ok(None);
    };
    if fetch {
        git(
            root,
            &[
                "fetch",
                "-q",
                "origin",
                &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}"),
            ],
        )
        .with_context(|| format!("fetching origin's {branch}"))?;
    }
    let local = format!("refs/heads/{branch}");
    let remote = format!("refs/remotes/origin/{branch}");
    for r in [&local, &remote] {
        if git(root, &["show-ref", "-q", "--verify", r]).is_err() {
            return Ok(None);
        }
    }
    let current = git(root, &["symbolic-ref", "-q", "--short", "HEAD"])
        .ok()
        .filter(|b| !b.is_empty());
    let dirty = !git(root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty();
    Ok(Some(Standing {
        behind: count(root, &format!("{local}..{remote}"))?,
        ahead: count(root, &format!("{remote}..{local}"))?,
        branch,
        current,
        dirty,
    }))
}

/// The text the question starts with, for the project `name`.
fn question_start(name: &str) -> String {
    format!("{name}'s checkout:")
}

/// Whether `q` is the fast-forward question about `name`.
fn is_question(q: &kitchn_core::Question, name: &str) -> bool {
    q.action == Some(AskAction::Decision)
        && q.options
            .iter()
            .map(String::as_str)
            .eq([FAST_FORWARD, NOT_NOW])
        && q.text.starts_with(&question_start(name))
}

/// The open fast-forward question of the sous-chef `name`, by number.
fn open_question(home: &Home, name: &str) -> Option<u32> {
    let id = crate::sous::task_id(name).ok()?;
    kitchn_core::questions(home, &id)
        .iter()
        .filter(|q| q.is_open() && is_question(q, name))
        .map(|q| q.n)
        .max()
}

/// Puts the fast-forward question on the board for the project `name`,
/// once while it stays open, when `s` can be fast-forwarded. Returns its
/// number when it asked.
///
/// # Errors
/// When the question cannot be recorded.
pub fn offer(home: &Home, name: &str, s: &Standing) -> Result<Option<u32>> {
    if s.refusal().is_some() || open_question(home, name).is_some() {
        return Ok(None);
    }
    let text = format!(
        "{} {} is {} behind origin. Fast-forward it? (git merge --ff-only, only on {} with no uncommitted changes; checked again before it runs)",
        question_start(name),
        s.branch,
        s.behind,
        s.branch
    );
    let options = [FAST_FORWARD.to_owned(), NOT_NOW.to_owned()];
    let q = kitchn_core::record_question(
        home,
        &crate::sous::task_id(name)?,
        Asking {
            why: None,
            notes: &[],
            text: &text,
            options: &options,
            recommended: Some(1),
            action: Some(AskAction::Decision),
            about: None,
            incident: None,
        },
        &now_utc(),
    )?;
    Ok(Some(q.n))
}

/// The fast-forward question an answer is for: question `only` when it is
/// that question, or with no number when it is the only open question.
pub fn answered(home: &Home, name: &str, only: Option<u32>) -> Option<u32> {
    let n = open_question(home, name)?;
    if let Some(o) = only {
        return (o == n).then_some(n);
    }
    let id = crate::sous::task_id(name).ok()?;
    let open = kitchn_core::questions(home, &id)
        .iter()
        .filter(|q| q.is_open())
        .count();
    (open == 1).then_some(n)
}

/// Whether the sous-chef `name` has an open fast-forward question: an
/// unnumbered answer among several open ones never settles it.
pub fn is_open(home: &Home, name: &str) -> Option<u32> {
    open_question(home, name)
}

/// The owner's answer to question `n` about the checkout at `root`: a
/// fast-forward runs only when the checkout still allows it, checked again
/// now; otherwise nothing is recorded and the refusal says why. A branch
/// that already matches origin's closes the question as done, so a retry
/// after an interrupted fast-forward settles it.
///
/// # Errors
/// An answer that is neither option, a refusal, or a failed merge.
pub fn answer(home: &Home, name: &str, root: &Path, n: u32, text: &str, by: &str) -> Result<()> {
    let id = crate::sous::task_id(name)?;
    let go = match text.trim().to_lowercase().as_str() {
        FAST_FORWARD => true,
        NOT_NOW => false,
        other => bail!("answer \"{FAST_FORWARD}\" or \"{NOT_NOW}\", not \"{other}\""),
    };
    let done = if go {
        let s = standing(root, true)?
            .context("the checkout has no origin default branch to fast-forward to")?;
        if s.behind == 0 && s.ahead == 0 {
            // Already where the fast-forward goes: a retry after one that
            // merged but was stopped before recording it, or a pull by hand.
            let held = home.lock()?;
            kitchn_core::claim_answer(home, &held, &id, Pick::One(n), text, by, &now_utc())?;
            kitchn_core::answer_delivered(home, &held, &id, &[n])?;
            println!(
                "answered the sous-chef Q{n}: {} already matches origin's, nothing to fast-forward",
                s.branch
            );
            return Ok(());
        }
        if let Some(why) = s.refusal() {
            bail!("not fast-forwarded: {why}; Q{n} stays open (answer \"{NOT_NOW}\" to close it)");
        }
        {
            let held = home.lock()?;
            kitchn_core::claim_answer(home, &held, &id, Pick::One(n), text, by, &now_utc())?;
        }
        git(
            root,
            &[
                "merge",
                "--ff-only",
                "-q",
                &format!("refs/remotes/origin/{}", s.branch),
            ],
        )
        .with_context(|| format!("Q{n} is not applied yet: answer it again to finish"))?;
        format!(
            "fast-forwarded {} by {} commit{}",
            s.branch,
            s.behind,
            if s.behind == 1 { "" } else { "s" }
        )
    } else {
        let held = home.lock()?;
        kitchn_core::claim_answer(home, &held, &id, Pick::One(n), text, by, &now_utc())?;
        "left as it is".to_owned()
    };
    let held = home.lock()?;
    kitchn_core::answer_delivered(home, &held, &id, &[n])?;
    println!("answered the sous-chef Q{n}: {done}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standing(behind: u32, ahead: u32, current: Option<&str>, dirty: bool) -> Standing {
        Standing {
            branch: "main".into(),
            behind,
            ahead,
            current: current.map(str::to_owned),
            dirty,
        }
    }

    #[test]
    fn behind_and_clean_on_main_is_offered() {
        let s = standing(78, 0, Some("main"), false);
        assert_eq!(s.refusal(), None);
        assert_eq!(
            s.summary().as_deref(),
            Some("main is 78 behind origin: a question on the board offers a fast-forward")
        );
    }

    #[test]
    fn each_reason_not_to_fast_forward_is_said() {
        let said = |s: Standing| s.refusal().map(|r| r.to_string());
        assert_eq!(
            said(standing(0, 0, Some("main"), false)).as_deref(),
            Some("it is up to date")
        );
        assert_eq!(standing(0, 0, Some("main"), false).summary(), None);
        assert_eq!(
            said(standing(3, 1, Some("main"), false)).as_deref(),
            Some("it has 1 commit origin lacks: merge or rebase it yourself")
        );
        assert_eq!(
            said(standing(3, 0, Some("feat"), false)).as_deref(),
            Some("the checkout is on feat, not the default branch")
        );
        assert_eq!(
            said(standing(3, 0, None, false)).as_deref(),
            Some("the checkout's HEAD is detached")
        );
        assert_eq!(
            standing(3, 0, Some("main"), true).summary().as_deref(),
            Some(
                "main is 3 behind origin; no fast-forward offered: the checkout has uncommitted changes"
            )
        );
    }
}
