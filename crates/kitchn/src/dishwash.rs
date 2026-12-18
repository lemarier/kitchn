//! `kitchn dishwash`: release finished tasks and remove their worktrees, only
//! with proof that nothing in them would be lost.
//!
//! A task is kept while its worker is not done or failed, while it is
//! protected (`kitchn protect --off` lifts that), while its worktree has
//! uncommitted or untracked changes, and, for a cook, while its commits are not
//! proven safe elsewhere:
//!
//! - with an `origin` remote, every commit must be on origin after a fetch; a
//!   fetch that fails keeps the task, since nothing is proven then;
//! - without one (a cook started in a repository with no remote), every commit
//!   must be on another branch, a remote-tracking branch or a tag. The branch
//!   itself survives `git worktree remove`, but work that lives on that one
//!   branch only is not proven safe, so the task stays until it is merged.
//!
//! A worktree another open task uses stays; only the task is released. Without
//! `--confirm` nothing changes.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use kitchn_core::{BlockId, Home, RexCli, Role, TaskId, TaskMeta, TaskState, collect, state_of};

use crate::launch::{kitchn_exe, spawn_detached};
use crate::repo::{self, Repo};
use crate::util::{now_utc, say};

/// Why a task stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keep {
    /// Its worker is still working or waits on someone.
    Worker(TaskState),
    /// The owner protected it.
    Protected,
    /// Its worktree has uncommitted or untracked changes.
    Dirty,
    /// Its `origin` could not be fetched, so nothing proves its commits are there.
    Unreachable,
    /// Commits that are not on `origin`.
    Unpushed(u64),
    /// No `origin`: commits on no other branch, remote-tracking branch or tag.
    Unshared(u64),
    /// Git could not answer; nothing is proven.
    Unknown(String),
}

impl fmt::Display for Keep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Worker(state) => write!(f, "worker is {state}"),
            Self::Protected => f.write_str("protected until you decide on it"),
            Self::Dirty => f.write_str("worktree has uncommitted or untracked changes"),
            Self::Unreachable => f.write_str("cannot reach origin to prove commits are pushed"),
            Self::Unpushed(n) => write!(f, "{n} commit(s) not on origin"),
            Self::Unshared(n) => write!(f, "{n} commit(s) on no other branch (no origin remote)"),
            Self::Unknown(why) => write!(f, "git could not prove the work is safe: {why}"),
        }
    }
}

/// What dishwash does with a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// It stays, with the reason.
    Keep(Keep),
    /// The task is released; its worktree stays because another open task uses it.
    ReleaseShared {
        /// The other open task.
        with: TaskId,
    },
    /// The task is released and its worktree removed, when there is one on disk.
    Release {
        /// The worktree to remove; `None` when the task has none or it is gone.
        remove: Option<PathBuf>,
    },
}

/// What happens to a task in this state with these other open tasks. Runs
/// read-only git commands (and `git fetch` for a cook with `origin`).
pub fn judge(meta: &TaskMeta, state: &TaskState, open: &[TaskMeta]) -> Plan {
    match state {
        TaskState::Done | TaskState::Failed => {}
        TaskState::Working | TaskState::Blocked(_) => {
            return Plan::Keep(Keep::Worker(state.clone()));
        }
    }
    if meta.extra_str("protected_at").is_some() {
        return Plan::Keep(Keep::Protected);
    }
    let shared = meta.worktree.as_ref().and_then(|wt| {
        open.iter()
            .find(|o| o.id != meta.id && o.worktree.as_ref() == Some(wt))
            .map(|o| o.id.clone())
    });
    if let Some(with) = shared {
        return Plan::ReleaseShared { with };
    }
    let Some(wt) = meta.worktree.as_ref().filter(|w| w.is_dir()) else {
        return Plan::Release { remove: None };
    };
    match worktree_keep(wt, meta.role) {
        Some(keep) => Plan::Keep(keep),
        None => Plan::Release {
            remove: Some(wt.clone()),
        },
    }
}

fn git(wt: &Path, args: &[&str]) -> Result<String> {
    let mut all = vec!["-C", wt.to_str().context("worktree path is not UTF-8")?];
    all.extend_from_slice(args);
    repo::run("git", &all, None)
}

fn count(wt: &Path, args: &[&str]) -> std::result::Result<u64, Keep> {
    git(wt, args)
        .map_err(|e| Keep::Unknown(format!("{e:#}")))?
        .trim()
        .parse()
        .map_err(|e| Keep::Unknown(format!("counting commits: {e}")))
}

/// Why this worktree must stay, if it must.
fn worktree_keep(wt: &Path, role: Role) -> Option<Keep> {
    match git(wt, &["status", "--porcelain"]) {
        Ok(out) if !out.trim().is_empty() => return Some(Keep::Dirty),
        Ok(_) => {}
        Err(e) => return Some(Keep::Unknown(format!("{e:#}"))),
    }
    match role {
        Role::Cook => commits_keep(wt).err(),
        Role::Gardener | Role::Expediter | Role::Commis | Role::Inspector => None,
    }
}

/// `Err` with the reason when the cook's commits are not proven safe.
fn commits_keep(wt: &Path) -> std::result::Result<(), Keep> {
    let ahead = if git(wt, &["remote", "get-url", "origin"]).is_ok() {
        let fetched = Command::new("git")
            .arg("-C")
            .arg(wt)
            .args(["fetch", "-q", "origin"])
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .is_ok_and(|o| o.status.success());
        if !fetched {
            return Err(Keep::Unreachable);
        }
        Keep::Unpushed(count(
            wt,
            &["rev-list", "--count", "HEAD", "--not", "--remotes=origin"],
        )?)
    } else {
        // Every branch but this worktree's own (none when detached), every
        // remote-tracking branch and tag. `--exclude` takes the short name.
        let own = git(wt, &["symbolic-ref", "-q", "--short", "HEAD"]).unwrap_or_default();
        let exclude = format!("--exclude={}", own.trim());
        let mut args = vec!["rev-list", "--count", "HEAD", "--not"];
        if !own.trim().is_empty() {
            args.push(&exclude);
        }
        args.extend(["--branches", "--remotes", "--tags"]);
        Keep::Unshared(count(wt, &args)?)
    };
    match ahead {
        Keep::Unpushed(0) | Keep::Unshared(0) => Ok(()),
        keep => Err(keep),
    }
}

/// The preview line for a task.
pub fn preview_line(id: &TaskId, plan: &Plan) -> String {
    match plan {
        Plan::Keep(why) => format!("keep    {id}: {why}"),
        Plan::ReleaseShared { with } => format!("release {id} (worktree stays: {with} uses it)"),
        Plan::Release { remove: Some(wt) } => format!("release {id}: {}", wt.display()),
        Plan::Release { remove: None } => format!("release {id}: no worktree"),
    }
}

/// Whether `name` is a program on `PATH`.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// Releases a task dishwash judged releasable: collects its files, closes its
/// pane, hands a cook's build output to git-cow when `cow`, removes the
/// worktree (never forced: git refuses one with changes) and records the
/// release.
fn release(
    home: &Home,
    meta: &TaskMeta,
    plan: &Plan,
    cow: bool,
    close_pane: &dyn Fn(&BlockId) -> Result<()>,
) -> Result<()> {
    let mut meta = collect(home, meta)?;
    if let Some(block) = &meta.block
        && let Err(e) = close_pane(block)
    {
        eprintln!("kitchn: could not close {}'s pane: {e:#}", meta.id);
    }
    if let Plan::Release { remove: Some(wt) } = plan {
        if cow && meta.role == Role::Cook && wt.join("target").is_dir() {
            let warmed = Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(["cow", "warm"])
                .arg(wt)
                .output()
                .is_ok_and(|o| o.status.success());
            if !warmed {
                eprintln!(
                    "kitchn: git cow warm failed for {}; removing it anyway",
                    wt.display()
                );
            }
        }
        let wt_arg = wt.to_str().context("worktree path is not UTF-8")?;
        repo::run("git", &["worktree", "remove", wt_arg], Some(&meta.root))
            .with_context(|| format!("removing {}'s worktree", meta.id))?;
    }
    meta.released_at = Some(now_utc());
    home.save(&meta)?;
    Ok(())
}

/// Refreshes the Cook picker's list for a GitHub repository, in the background.
fn refresh_next(root: &Path) {
    if let Ok(repo) = Repo::resolve(root)
        && let crate::code_host::CodeHost::GitHub { .. } = repo.host
    {
        let root = root.display().to_string();
        spawn_detached(Path::new(&kitchn_exe()), &["next", "-C", &root, "--json"]);
    }
}

/// `kitchn dishwash [--confirm] [ids…]`: previews, or with `confirm` does,
/// the release of the listed tasks (default: every open one).
pub fn run(confirm: bool, ids: &[String]) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let tasks = crate::status::load_tasks(&home, ids)?;
    if tasks.is_empty() {
        eprintln!("no open tasks");
        return Ok(());
    }
    let cow = std::env::var_os("KR_NO_COW").is_none_or(|v| v.is_empty()) && on_path("git-cow");
    let close = |b: &BlockId| rex.close_block(b).map(drop).map_err(Into::into);
    let mut released = 0_u32;
    for task in &tasks {
        // Judge from the record as it is now, just before any effect.
        let meta = home.load(&task.id)?;
        if let Some(at) = &meta.released_at {
            println!("skip    {}: released at {at}", meta.id);
            continue;
        }
        let (open, _) = home.open_tasks()?;
        let state = state_of(&home, &meta, &rex)?;
        let plan = judge(&meta, &state, &open);
        if !confirm || matches!(plan, Plan::Keep(_)) {
            println!("{}", preview_line(&meta.id, &plan));
            continue;
        }
        release(&home, &meta, &plan, cow, &close)?;
        if meta.role == Role::Cook {
            refresh_next(&meta.root);
        }
        released += 1;
        println!("released {}", meta.id);
    }
    if confirm {
        if released > 0 {
            say(&format!("Released {released} task(s)"));
        }
    } else {
        eprintln!("preview only; rerun with --confirm after the owner approves");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A repository at `tmp/repo` with one commit on main and a worktree at
    /// `tmp/wt` on branch `cook`.
    fn repo_with_worktree(tmp: &Path) -> (PathBuf, PathBuf) {
        let root = tmp.join("repo");
        fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        sh(&root, &["init", "-q"]);
        fs::write(root.join("a.txt"), "a\n").unwrap_or_else(|e| unreachable!("{e}"));
        sh(&root, &["add", "a.txt"]);
        sh(&root, &["commit", "-qm", "first"]);
        let wt = tmp.join("wt");
        sh(
            &root,
            &["worktree", "add", "-qb", "cook", wt.to_str().unwrap_or("")],
        );
        (root, wt)
    }

    /// `repo_with_worktree` plus a bare `origin` that has main and `cook`.
    fn with_origin(tmp: &Path) -> (PathBuf, PathBuf) {
        let (root, wt) = repo_with_worktree(tmp);
        let bare = tmp.join("origin.git");
        sh(tmp, &["init", "-q", "--bare", bare.to_str().unwrap_or("")]);
        sh(
            &root,
            &["remote", "add", "origin", bare.to_str().unwrap_or("")],
        );
        sh(&root, &["push", "-q", "origin", "main", "cook"]);
        (root, wt)
    }

    fn commit(wt: &Path, file: &str) {
        fs::write(wt.join(file), "x\n").unwrap_or_else(|e| unreachable!("{e}"));
        sh(wt, &["add", file]);
        sh(wt, &["commit", "-qm", file]);
    }

    fn meta(id: &str, role: Role, root: &Path, wt: Option<&Path>) -> TaskMeta {
        TaskMeta {
            id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            role,
            repo: "acme/app".into(),
            root: root.to_path_buf(),
            worktree: wt.map(Path::to_path_buf),
            agent: kitchn_core::Agent::Claude,
            window: None,
            block: None,
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: BTreeMap::new(),
        }
    }

    fn removes(wt: &Path) -> Plan {
        Plan::Release {
            remove: Some(wt.to_path_buf()),
        }
    }

    #[test]
    fn a_pushed_clean_cook_is_released() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = with_origin(tmp.path());
        commit(&wt, "b.txt");
        sh(&wt, &["push", "-q", "origin", "cook"]);
        let m = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(judge(&m, &TaskState::Done, &[]), removes(&wt));
        assert_eq!(judge(&m, &TaskState::Failed, &[]), removes(&wt));
    }

    #[test]
    fn a_working_or_blocked_worker_is_kept() {
        let m = meta("r-c1", Role::Cook, Path::new("/nowhere"), None);
        for state in [TaskState::Working, TaskState::Blocked("question".into())] {
            assert_eq!(
                judge(&m, &state, &[]),
                Plan::Keep(Keep::Worker(state.clone()))
            );
        }
    }

    #[test]
    fn a_protected_task_is_kept() {
        let mut m = meta("r-c1", Role::Cook, Path::new("/nowhere"), None);
        m.extra
            .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        assert_eq!(
            judge(&m, &TaskState::Done, &[]),
            Plan::Keep(Keep::Protected)
        );
    }

    #[test]
    fn untracked_or_uncommitted_changes_keep_any_role() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        fs::write(wt.join("new.txt"), "n\n").unwrap_or_else(|e| unreachable!("{e}"));
        let commis = meta("r-x1", Role::Commis, &root, Some(&wt));
        assert_eq!(
            judge(&commis, &TaskState::Done, &[]),
            Plan::Keep(Keep::Dirty)
        );
        fs::remove_file(wt.join("new.txt")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join("a.txt"), "changed\n").unwrap_or_else(|e| unreachable!("{e}"));
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(judge(&cook, &TaskState::Done, &[]), Plan::Keep(Keep::Dirty));
    }

    #[test]
    fn commits_not_on_origin_keep_a_cook_only() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = with_origin(tmp.path());
        commit(&wt, "b.txt");
        commit(&wt, "c.txt");
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(
            judge(&cook, &TaskState::Done, &[]),
            Plan::Keep(Keep::Unpushed(2))
        );
        // Kr checks commits for cooks only; another role's worktree goes.
        let gardener = meta("r-g1", Role::Gardener, &root, Some(&wt));
        assert_eq!(judge(&gardener, &TaskState::Done, &[]), removes(&wt));
    }

    #[test]
    fn an_unreachable_origin_keeps_a_cook() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let gone = tmp.path().join("gone.git");
        sh(
            &root,
            &["remote", "add", "origin", gone.to_str().unwrap_or("")],
        );
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(
            judge(&cook, &TaskState::Done, &[]),
            Plan::Keep(Keep::Unreachable)
        );
    }

    #[test]
    fn without_origin_commits_must_be_on_another_branch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        // No commits of its own: everything is on main.
        assert_eq!(judge(&cook, &TaskState::Done, &[]), removes(&wt));
        commit(&wt, "b.txt");
        assert_eq!(
            judge(&cook, &TaskState::Done, &[]),
            Plan::Keep(Keep::Unshared(1))
        );
        sh(&root, &["merge", "-q", "--ff-only", "cook"]);
        assert_eq!(judge(&cook, &TaskState::Done, &[]), removes(&wt));
    }

    #[test]
    fn without_origin_a_detached_head_counts_against_every_branch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        commit(&wt, "b.txt");
        sh(&wt, &["checkout", "-q", "--detach"]);
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        // Still on branch `cook`, which is another ref once detached.
        assert_eq!(judge(&cook, &TaskState::Done, &[]), removes(&wt));
        commit(&wt, "c.txt");
        assert_eq!(
            judge(&cook, &TaskState::Done, &[]),
            Plan::Keep(Keep::Unshared(1))
        );
    }

    #[test]
    fn a_shared_worktree_stays_and_only_the_task_goes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        // Dirty, but the other task keeps the worktree, so it is not judged.
        fs::write(wt.join("new.txt"), "n\n").unwrap_or_else(|e| unreachable!("{e}"));
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        let insp = meta("r-i1", Role::Inspector, &root, Some(&wt));
        let open = [cook.clone(), insp.clone()];
        assert_eq!(
            judge(&insp, &TaskState::Done, &open),
            Plan::ReleaseShared { with: cook.id }
        );
        assert_eq!(
            preview_line(&insp.id, &judge(&insp, &TaskState::Done, &open)),
            "release r-i1 (worktree stays: r-c1 uses it)"
        );
    }

    #[test]
    fn no_worktree_or_a_missing_one_releases_without_removal() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let none = meta("r-c1", Role::Cook, tmp.path(), None);
        assert_eq!(
            judge(&none, &TaskState::Done, &[]),
            Plan::Release { remove: None }
        );
        let gone = meta(
            "r-c2",
            Role::Cook,
            tmp.path(),
            Some(&tmp.path().join("gone")),
        );
        assert_eq!(
            judge(&gone, &TaskState::Failed, &[]),
            Plan::Release { remove: None }
        );
        assert_eq!(
            preview_line(&gone.id, &Plan::Release { remove: None }),
            "release r-c2: no worktree"
        );
    }

    #[test]
    fn keep_lines_say_why() {
        let id = TaskId::new("r-c1").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            preview_line(&id, &Plan::Keep(Keep::Unpushed(3))),
            "keep    r-c1: 3 commit(s) not on origin"
        );
        assert_eq!(
            preview_line(&id, &Plan::Keep(Keep::Worker(TaskState::Working))),
            "keep    r-c1: worker is working"
        );
    }

    #[test]
    fn release_removes_the_worktree_keeps_the_branch_and_records_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let home = Home::new(tmp.path().join("home"));
        let mut m = meta("r-c1", Role::Cook, &root, Some(&wt));
        m.block = Some(BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")));
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let closed = std::cell::Cell::new(false);
        let close = |_: &BlockId| {
            closed.set(true);
            Ok(())
        };
        release(&home, &m, &removes(&wt), false, &close).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(closed.get());
        assert!(!wt.exists());
        assert!(sh(&root, &["branch", "--list", "cook"]).contains("cook"));
        let saved = home.load(&m.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(saved.released_at.is_some());
    }

    #[test]
    fn release_refuses_a_worktree_that_changed_since_the_judgment() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let home = Home::new(tmp.path().join("home"));
        let m = meta("r-c1", Role::Cook, &root, Some(&wt));
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join("a.txt"), "late edit\n").unwrap_or_else(|e| unreachable!("{e}"));
        let result = release(&home, &m, &removes(&wt), false, &|_| Ok(()));
        assert!(result.is_err(), "git worktree remove is never forced");
        assert!(wt.join("a.txt").is_file());
        let saved = home.load(&m.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(saved.released_at.is_none());
    }
}
