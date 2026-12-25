//! Keeping a cook's branch on its target's current head: `kitchn rebase`,
//! run by the cook before it reports, and by `kitchn inspect` before an
//! inspection starts, so nobody reviews against a stale base.
//!
//! kitchn rebases only when that is clean: the checkout is on the branch
//! with no tracked change, the branch is not published (a pushed branch is
//! rewritten only with the owner's push), and `git rebase` finishes without
//! a conflict. Commits that were signed are signed again with the
//! repository's own identity, or the rebase is undone; unsigned ones stay
//! unsigned, whatever git's settings say. A conflict is
//! aborted, leaving the branch as it was, and handed to the cook as an order.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, Rex, Role, TaskId, TaskMeta};

use crate::orders::{Given, Line, Weight};
use crate::pane_lock::LineLock;
use crate::repo::{probe, run, run_within};
use crate::stack::Stacking;

/// Where a branch stands against its target, once [`sync_cook`] is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Synced {
    /// It already contained the target's head.
    Current {
        /// The target's head.
        target: String,
    },
    /// It was rebased onto the target's head.
    Rebased {
        /// The target's head.
        target: String,
        /// The branch's head before.
        from: String,
        /// Its head now.
        to: String,
    },
    /// It is published and behind: left as it is.
    Published {
        /// The target's head.
        target: String,
        /// Where the branch left the target.
        fork: String,
        /// Target commits the branch does not have.
        behind: u32,
    },
}

impl Synced {
    /// The commit the branch's own changes start from: the target's head,
    /// or for a published branch left behind, where it forked.
    #[must_use]
    pub fn diff_base(&self) -> &str {
        match self {
            Self::Current { target } | Self::Rebased { target, .. } => target,
            Self::Published { fork, .. } => fork,
        }
    }

    /// The target's head.
    #[must_use]
    pub fn target(&self) -> &str {
        match self {
            Self::Current { target }
            | Self::Rebased { target, .. }
            | Self::Published { target, .. } => target,
        }
    }

    /// Target commits the branch does not have (0 unless published).
    #[must_use]
    pub const fn behind(&self) -> u32 {
        match self {
            Self::Current { .. } | Self::Rebased { .. } => 0,
            Self::Published { behind, .. } => *behind,
        }
    }
}

/// Why [`sync_cook`] left a branch behind its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotSynced {
    /// `git rebase` stopped on conflicts in these files; it was aborted.
    Conflict {
        /// The target's head.
        target: String,
        /// The conflicting files.
        files: Vec<String>,
    },
    /// The checkout has tracked changes not committed.
    Dirty,
    /// The checkout is on another branch, or none.
    NotCheckedOut {
        /// What it is on.
        on: String,
    },
    /// Signed commits came out unsigned; the rebase was undone.
    Unsigned,
    /// Behind, and not to be rewritten now (its writer is at work).
    Behind {
        /// The target's head.
        target: String,
    },
}

impl fmt::Display for NotSynced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict { target, files } => write!(
                f,
                "rebasing onto {} conflicts in {}",
                short(target),
                if files.is_empty() {
                    "files git did not name".to_owned()
                } else {
                    files.join(", ")
                }
            ),
            Self::Dirty => f.write_str("the checkout has uncommitted changes"),
            Self::NotCheckedOut { on } => write!(f, "the checkout is on {on}, not the branch"),
            Self::Unsigned => f.write_str(
                "the rebased commits came out unsigned, so the rebase was undone (check the repository's signing setup)",
            ),
            Self::Behind { target } => {
                write!(f, "it is behind {} and its cook is at work", short(target))
            }
        }
    }
}

/// The first 8 characters of a commit id.
fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

/// `git` in `wt`, its output trimmed.
fn git(wt: &Path, args: &[&str]) -> Result<String> {
    Ok(run("git", args, Some(wt))?.trim().to_owned())
}

/// The commit `rev` names in `wt`.
fn commit(wt: &Path, rev: &str) -> Result<String> {
    git(
        wt,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .with_context(|| format!("{rev} names no commit in {}", wt.display()))
}

/// Fetches `base` when it is a remote-tracking branch (`origin/main`), so
/// "current" means the remote's head, not the last fetch. `None` for a
/// local base; the error when the fetch failed.
fn fetch(wt: &Path, base: &str) -> Option<anyhow::Error> {
    let tracking = format!("refs/remotes/{base}");
    probe(
        "git",
        &["rev-parse", "--verify", "--quiet", &tracking],
        Some(wt),
    )?;
    let (remote, branch) = base.split_once('/')?;
    run(
        "git",
        &["fetch", "--quiet", "--no-tags", remote, branch],
        Some(wt),
    )
    .err()
}

/// Whether `head` has commit `sha` in its history.
pub(crate) fn holds(wt: &Path, head: &str, sha: &str) -> bool {
    probe("git", &["merge-base", "--is-ancestor", sha, head], Some(wt)).is_some()
}

/// `from`, the commit a branch at `head` was recorded to start after, when
/// a rebase onto `target` has to be told it. Not when `head` lost it (moved
/// by hand), nor when `target` has it: git finds a start at least as late.
pub(crate) fn starts_after<'a>(
    wt: &Path,
    head: &str,
    target: &str,
    from: Option<&'a str>,
) -> Option<&'a str> {
    from.filter(|from| holds(wt, head, from) && !holds(wt, target, from))
}

/// Whether `branch` is on a remote: pushed, so rewriting it would need a
/// force push.
pub(crate) fn published(wt: &Path, branch: &str) -> bool {
    probe(
        "git",
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/remotes/*/{branch}"),
        ],
        Some(wt),
    )
    .is_some_and(|out| !out.trim().is_empty())
}

/// Whether commit `sha` carries a signature.
pub(crate) fn signed(wt: &Path, sha: &str) -> Result<bool> {
    let raw = git(wt, &["cat-file", "commit", sha])?;
    Ok(raw
        .lines()
        .take_while(|l| !l.is_empty())
        .any(|l| l.starts_with("gpgsig")))
}

/// The commits in `range`, oldest first.
fn commits(wt: &Path, range: &str) -> Result<Vec<String>> {
    Ok(git(wt, &["rev-list", "--reverse", range])?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// What [`sync_cook`] did: where the branch stands, and a fetch that failed (the
/// target is then as last fetched).
#[derive(Debug)]
pub struct Outcome {
    /// Where it stands, or why it was left behind.
    pub synced: std::result::Result<Synced, NotSynced>,
    /// The fetch of the target that failed, if it did.
    pub fetch_failed: Option<String>,
}

/// Puts `branch`, checked out in `wt`, on `base`'s current head when that
/// is a clean rebase and `rewrite` allows it; see the module's rules. With
/// `from`, only the commits after it are the branch's own and go there. `base`
/// was fetched just before (`fetch_failed` says how that went). An error is
/// a git failure that says nothing about the branch (a missing commit, say).
fn settle(
    wt: &Path,
    branch: &str,
    base: &str,
    from: Option<&str>,
    rewrite: bool,
    fetch_failed: Option<&str>,
) -> Result<Outcome> {
    let target = commit(wt, base)?;
    let head = commit(wt, &format!("refs/heads/{branch}"))?;
    let done = |synced| {
        Ok(Outcome {
            synced,
            fetch_failed: fetch_failed.map(str::to_owned),
        })
    };
    if holds(wt, &head, &target) {
        return done(Ok(Synced::Current { target }));
    }
    if published(wt, branch) {
        let fork = git(wt, &["merge-base", &target, &head])?;
        let behind = git(wt, &["rev-list", "--count", &format!("{head}..{target}")])?
            .parse()
            .unwrap_or(u32::MAX);
        return done(Ok(Synced::Published {
            target,
            fork,
            behind,
        }));
    }
    if !rewrite {
        return done(Err(NotSynced::Behind { target }));
    }
    if let Some(why) = not_clean(wt, branch)? {
        return done(Err(why));
    }
    let replayed = match starts_after(wt, &head, &target, from) {
        Some(from) => replay_after(wt, &head, from, &target)?,
        None => replay(wt, &head, &target, Duration::MAX, &[], Sign::AsBefore)?,
    };
    done(replayed.map(|to| Synced::Rebased {
        target,
        from: head,
        to,
    }))
}

/// Why `wt` cannot have `branch` moved under it: it is on another branch,
/// or holds tracked changes.
fn not_clean(wt: &Path, branch: &str) -> Result<Option<NotSynced>> {
    let on = probe(
        "git",
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        Some(wt),
    )
    .map_or_else(|| "a detached head".to_owned(), |s| s.trim().to_owned());
    if on != branch {
        return Ok(Some(NotSynced::NotCheckedOut { on }));
    }
    let changed = git(wt, &["status", "--porcelain", "--untracked-files=no"])?;
    Ok((!changed.is_empty()).then_some(NotSynced::Dirty))
}

/// How the commits a rebase makes are signed: git's `commit.gpgsign` never
/// decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sign {
    /// All of them when one was signed before; else none.
    AsBefore,
    /// All of them.
    Always,
    /// None: the result is only looked at.
    Never,
}

/// Rebases what is checked out in `wt`, a clean checkout at `head` (on a
/// branch or detached), onto `target`: the new head, its commits signed as
/// `sign` says with the repository's own identity, or the rebase is
/// undone; a conflict is aborted. Either way `wt` is back at `head`. The
/// rebase is stopped after `limit`, or git's usual limit if that is sooner.
///
/// # Errors
/// When git fails without a file in conflict (it ran out of time, or could
/// not sign), or `wt` could not be put back.
pub(crate) fn replay(
    wt: &Path,
    head: &str,
    target: &str,
    limit: Duration,
    env: &[(String, String)],
    sign: Sign,
) -> Result<std::result::Result<String, NotSynced>> {
    let start = ["git", "rebase"];
    replay_with(wt, head, (target, target), limit, env, sign, &start)
}

/// [`replay`] of only the commits after `from`, which `head` holds: what is
/// below them (another branch's work, already in `target` in other commits)
/// stays behind.
///
/// # Errors
/// As [`replay`]'s.
fn replay_after(
    wt: &Path,
    head: &str,
    from: &str,
    target: &str,
) -> Result<std::result::Result<String, NotSynced>> {
    let start = ["git", "rebase", "--onto", target];
    let no_limit = Duration::MAX;
    replay_with(
        wt,
        head,
        (from, target),
        no_limit,
        &[],
        Sign::AsBefore,
        &start,
    )
}

/// [`replay`] that also folds each `fixup!`, `squash!` and `amend!` commit
/// after `target` into the commit it names. No editor opens, and no other
/// branch moves, whatever git's settings say. Every commit is made anew.
///
/// # Errors
/// As [`replay`]'s.
pub(crate) fn fold(
    wt: &Path,
    head: &str,
    target: &str,
    limit: Duration,
    env: &[(String, String)],
    sign: Sign,
) -> Result<std::result::Result<String, NotSynced>> {
    let start = [
        "GIT_SEQUENCE_EDITOR=true",
        "GIT_EDITOR=true",
        "git",
        "rebase",
        "--interactive",
        "--autosquash",
        "--force-rebase",
        "--empty=drop",
        "--no-update-refs",
    ];
    replay_with(wt, head, (target, target), limit, env, sign, &start)
}

/// [`replay`] of the commits after `from` onto `target`, the rebase started
/// with `start`.
fn replay_with(
    wt: &Path,
    head: &str,
    (from, target): (&str, &str),
    limit: Duration,
    env: &[(String, String)],
    sign: Sign,
    start: &[&str],
) -> Result<std::result::Result<String, NotSynced>> {
    let signs = match sign {
        Sign::Always => true,
        Sign::Never => false,
        Sign::AsBefore => {
            let mut was_signed = false;
            for c in commits(wt, &format!("{from}..{head}"))? {
                was_signed |= signed(wt, &c)?;
            }
            was_signed
        }
    };
    let env: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mut args: Vec<&str> = env.iter().map(String::as_str).collect();
    args.extend(start);
    args.extend(["--quiet", "--no-autostash"]);
    args.push(if signs { "--gpg-sign" } else { "--no-gpg-sign" });
    args.push(from);
    if let Err(e) = run_within("env", &args, Some(wt), limit) {
        let files: Vec<String> =
            probe("git", &["diff", "--name-only", "--diff-filter=U"], Some(wt))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect();
        abort(wt, head).with_context(|| format!("after a failed rebase ({e:#})"))?;
        if files.is_empty() {
            return Err(e.context("no file conflicts, yet the rebase did not finish"));
        }
        return Ok(Err(NotSynced::Conflict {
            target: target.to_owned(),
            files,
        }));
    }
    let to = commit(wt, "HEAD")?;
    if signs {
        for c in commits(wt, &format!("{target}..{to}"))? {
            if !signed(wt, &c)? {
                git(wt, &["reset", "--quiet", "--keep", head])
                    .context("undoing a rebase whose commits came out unsigned")?;
                return Ok(Err(NotSynced::Unsigned));
            }
        }
    }
    Ok(Ok(to))
}

/// Aborts a rebase in progress and checks the branch is back at `head`.
fn abort(wt: &Path, head: &str) -> Result<()> {
    // No rebase in progress (it refused to start) is fine.
    let _aborted = probe("git", &["rebase", "--abort"], Some(wt));
    let now = commit(wt, "HEAD")?;
    if now != head {
        bail!(
            "the branch is at {} after aborting, not {}: check {}",
            short(&now),
            short(head),
            wt.display()
        );
    }
    Ok(())
}

/// The order a cook gets when its branch does not rebase cleanly.
#[must_use]
pub fn order(meta: &TaskMeta, base: &str, why: &NotSynced) -> String {
    let branch = meta.branch.as_deref().unwrap_or("your branch");
    let onto = crate::stack::own_from(meta)
        .map_or_else(|| base.to_owned(), |from| format!("--onto {base} {from}"));
    match why {
        NotSynced::Conflict { target, .. } => format!(
            "{branch} does not rebase cleanly onto {base} ({}): {why}. Rebase it yourself (git rebase {onto}), resolve the conflicts keeping both sides' intent, run the checks, then kitchn rebase {} and inspect again.",
            short(target),
            meta.id
        ),
        NotSynced::Dirty
        | NotSynced::NotCheckedOut { .. }
        | NotSynced::Unsigned
        | NotSynced::Behind { .. } => format!(
            "{branch} could not be rebased onto {base}: {why}. Put it right, then kitchn rebase {} again.",
            meta.id
        ),
    }
}

/// One line for the cook's feed and terminal.
#[must_use]
pub fn said(base: &str, synced: &Synced) -> String {
    match synced {
        Synced::Current { target } => format!("on {base} ({}): nothing to rebase", short(target)),
        Synced::Rebased { target, from, to } => format!(
            "rebased onto {base} ({}): {} is now {}",
            short(target),
            short(from),
            short(to)
        ),
        Synced::Published { target, behind, .. } => format!(
            "published and {behind} commit(s) behind {base} ({}): left as it is; the owner's push brings it up to date",
            short(target)
        ),
    }
}

/// The cook `task` with its worktree, branch and base, or why not.
fn cook_parts(meta: &TaskMeta) -> Result<(&Path, &str, String)> {
    if meta.role != Role::Cook {
        bail!(
            "{} is a {}, not a cook: only a cook's branch is rebased",
            meta.id,
            meta.role
        );
    }
    let wt = meta
        .worktree
        .as_deref()
        .filter(|w| w.is_dir())
        .with_context(|| format!("{}: its worktree is gone", meta.id))?;
    let branch = meta
        .branch
        .as_deref()
        .with_context(|| format!("{} has no branch", meta.id))?;
    let base = meta
        .extra_str("base")
        .with_context(|| format!("{} has no base recorded", meta.id))?;
    Ok((wt, branch, base))
}

/// Whether the cook `meta` may have its branch rewritten now, asked by
/// `requester` (`KR_TASK`, empty for the owner): never while a fix round
/// is starting (its new agent takes the branch), else when the cook asks
/// itself, or when it is not at work (done or failed). Read under the house
/// lock that `kitchn fix` claims a round under.
fn may_rewrite(home: &Home, rex: &impl Rex, meta: &TaskMeta, requester: &str) -> Result<bool> {
    if crate::fix::round_starting(meta) {
        return Ok(false);
    }
    if requester == meta.id.as_str() {
        return Ok(true);
    }
    let state = kitchn_core::state_of(home, meta, rex)?;
    Ok(matches!(
        state,
        kitchn_core::TaskState::Done | kitchn_core::TaskState::Failed
    ))
}

/// [`settle`] for the cook `id`, asked by `requester`: the target fetched
/// first, then under the house lock (which `kitchn fix` claims a round
/// under) the record read again, whether it may be rewritten decided, and
/// the rebase done, so no fix round starts a writer on the branch while it
/// is rewritten. Never rewritten without `may`: a branch whose checks still
/// run reads as behind. Returns the record as read, the base and the
/// outcome.
///
/// # Errors
/// When it is not a cook with a worktree, branch and base, or git fails.
pub fn sync_cook(
    home: &Home,
    rex: &impl Rex,
    id: &TaskId,
    requester: &str,
    may: bool,
) -> Result<(TaskMeta, String, Outcome)> {
    let first = home.load(id)?;
    let (wt, branch, base) = cook_parts(&first)?;
    let fetch_failed = fetch(wt, &base).map(|e| format!("{e:#}"));
    let lock = home.lock()?;
    let meta = home.load(id)?;
    if cook_parts(&meta)? != (wt, branch, base.clone()) {
        bail!("{id} changed worktree, branch or base meanwhile: run it again");
    }
    let rewrite = may && may_rewrite(home, rex, &meta, requester)?;
    let from = crate::stack::own_from(&meta);
    let outcome = settle(
        wt,
        branch,
        &base,
        from.as_deref(),
        rewrite,
        fetch_failed.as_deref(),
    )?;
    let on = match &outcome.synced {
        Ok(Synced::Current { target } | Synced::Rebased { target, .. }) => Some(target),
        Ok(Synced::Published { .. }) | Err(_) => None,
    };
    let stacked = from.is_some() || crate::stack::of(&meta).is_some();
    let meta = match on.filter(|_| stacked) {
        Some(on) => {
            home.update_held(&lock, id, |m| crate::stack::put_on(m, on))?
                .0
        }
        None => meta.clone(),
    };
    drop(lock);
    Ok((meta, base, outcome))
}

/// Puts the cook `id`'s branch, still at `from`, on `to`, what landing made
/// of it. `Err` inside says why it stays: it moved on, its cook is at work,
/// or its checkout is not clean. Under the house lock, like [`sync_cook`].
///
/// # Errors
/// When the record or git cannot be read, or the branch did not move.
pub(crate) fn follow(
    home: &Home,
    rex: &impl Rex,
    id: &TaskId,
    from: &str,
    to: &str,
) -> Result<std::result::Result<(), String>> {
    let _lock = home.lock()?;
    let meta = home.load(id)?;
    let (wt, branch, _) = cook_parts(&meta)?;
    if commit(wt, &format!("refs/heads/{branch}"))? != from {
        return Ok(Err("it has moved on since".into()));
    }
    if !may_rewrite(home, rex, &meta, "")? {
        return Ok(Err("its cook is at work".into()));
    }
    if let Some(why) = not_clean(wt, branch)? {
        return Ok(Err(why.to_string()));
    }
    git(wt, &["reset", "--quiet", "--keep", to])?;
    let now = commit(wt, &format!("refs/heads/{branch}"))?;
    if now != to {
        bail!("it is at {}, not {}", short(&now), short(to));
    }
    Ok(Ok(()))
}

/// Types `text` into the cook `id`'s tab, if it is open, once its prompt is
/// empty. News, not an
/// order: the cook's state is left as it is.
///
/// # Errors
/// When its record cannot be read or Rex refuses the line.
pub(crate) fn tell(home: &Home, rex: &kitchn_core::RexCli, id: &TaskId, text: &str) -> Result<()> {
    // Tidy closes no pane between the look and the line.
    let lines = LineLock::take(home, id)?;
    let meta = home.load(id)?;
    let Some(block) = &meta.block else {
        return Ok(());
    };
    if rex.pane_exists(block)? {
        match crate::orders::give(home, rex, &lines, &meta, Line::new(Weight::News, text))? {
            Given::Typed { .. } | Given::Queued(_) => {}
        }
    }
    Ok(())
}

/// Refuses a caller other than the cook itself, its project's sous-chef or
/// the owner: rewriting a branch is the writer's call.
fn may_rebase(home: &Home, meta: &TaskMeta, kr_task: Option<&str>) -> Result<()> {
    use crate::memory::Caller;
    match Caller::of(home, kr_task)? {
        Caller::Owner => Ok(()),
        Caller::SousChef { project }
            if project == crate::workspace::project_of(home, &meta.root) =>
        {
            Ok(())
        }
        Caller::Worker(w) if w.id == meta.id => Ok(()),
        Caller::SousChef { .. } | Caller::Worker(_) => {
            bail!(
                "only {} itself, its sous-chef or the owner rebases its branch",
                meta.id
            )
        }
    }
}

/// `kitchn rebase [TASK] [--stack]`: the task defaults to the caller's own.
///
/// # Errors
/// When the caller may not, the branch does not rebase, or the stacking
/// asked for cannot be done.
pub fn run_rebase(task: Option<&str>, stacking: Stacking) -> Result<()> {
    let home = Home::from_env()?;
    let kr_task = std::env::var("KR_TASK").ok();
    let task = task
        .or(kr_task.as_deref())
        .filter(|t| !t.is_empty())
        .context("name the cook: kitchn rebase <task>")?;
    let id = TaskId::new(task)?;
    let meta = home.load(&id)?;
    may_rebase(&home, &meta, kr_task.as_deref())?;
    let rex = kitchn_core::RexCli::from_env();
    // Its base moves only when its branch may: `sync_cook` decides again.
    if may_rewrite(&home, &rex, &meta, kr_task.as_deref().unwrap_or_default())? {
        let default = crate::repo::Repo::default_base_of(&meta.root);
        crate::stack::before_rebase(&home, &meta, &default, stacking)?;
    } else if stacking == Stacking::Asked {
        bail!("{id} is not stacked: it is at work. Have it run kitchn rebase --stack itself");
    }
    let (meta, base, outcome) = sync_cook(
        &home,
        &rex,
        &id,
        kr_task.as_deref().unwrap_or_default(),
        true,
    )?;
    if let Some(e) = &outcome.fetch_failed {
        crate::human::warn(&format!(
            "fetching {base} failed, so it is as last fetched: {e}"
        ));
    }
    match outcome.synced {
        Ok(synced) => {
            let line = said(&base, &synced);
            crate::activity::note(&home, &meta, kitchn_core::ActivityKind::Event, &line);
            let head = match &synced {
                Synced::Rebased { to, .. } => to.clone(),
                Synced::Current { .. } | Synced::Published { .. } => {
                    commit(cook_parts(&meta)?.0, "HEAD")?
                }
            };
            println!("{head}\t{line}");
            Ok(())
        }
        Err(why) => bail!(order(&meta, &base, &why)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// git with a scratch identity and signing off: tests never read the
    /// owner's identity or keys.
    fn g(dir: &Path, args: &[&str]) -> String {
        run(
            "git",
            &[
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "tag.gpgsign=false",
                ],
                args,
            ]
            .concat(),
            Some(dir),
        )
        .unwrap_or_else(|e| unreachable!("{e}"))
        .trim()
        .to_owned()
    }

    fn write(dir: &Path, file: &str, text: &str) {
        fs::write(dir.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
    }

    /// A repository whose local config is scratch (no signing), with `main`
    /// at one commit and the branch `feat` from it with one commit, checked
    /// out in a worktree. Returns (repo, worktree).
    fn repo(tmp: &Path) -> (PathBuf, PathBuf) {
        let r = tmp.join("r");
        fs::create_dir_all(&r).unwrap_or_else(|e| unreachable!("{e}"));
        g(&r, &["init", "-q", "-b", "main"]);
        for (k, v) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            g(&r, &["config", k, v]);
        }
        write(&r, "a.txt", "one\ntwo\nthree\n");
        g(&r, &["add", "."]);
        g(&r, &["commit", "-q", "-m", "base"]);
        let wt = tmp.join("wt");
        g(
            &r,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat",
                &wt.display().to_string(),
            ],
        );
        write(&wt, "b.txt", "mine\n");
        g(&wt, &["add", "."]);
        g(&wt, &["commit", "-q", "-m", "feat: b"]);
        (r, wt)
    }

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// Fetch, then settle, as [`sync_cook`] does without its record.
    fn sync(wt: &Path, branch: &str, base: &str, rewrite: bool) -> Result<Outcome> {
        let failed = fetch(wt, base).map(|e| format!("{e:#}"));
        settle(wt, branch, base, None, rewrite, failed.as_deref())
    }

    #[test]
    fn a_branch_on_its_base_is_current() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        let main = g(&r, &["rev-parse", "main"]);
        let out = ok(sync(&wt, "feat", "main", true));
        assert_eq!(out.synced, Ok(Synced::Current { target: main }));
        assert!(out.fetch_failed.is_none(), "a local base is not fetched");
    }

    #[test]
    fn only_the_branchs_own_commits_move_when_told_where_they_start() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        // `feat` is the work below: main takes it squashed, then changes it.
        let below = g(&wt, &["rev-parse", "HEAD"]);
        write(&wt, "c.txt", "own\n");
        g(&wt, &["add", "."]);
        g(&wt, &["commit", "-q", "-m", "feat: c"]);
        write(&r, "b.txt", "mine, squashed\n");
        g(&r, &["add", "."]);
        g(&r, &["commit", "-q", "-m", "feat: b (#7)"]);
        let head = g(&wt, &["rev-parse", "HEAD"]);
        let whole = ok(settle(&wt, "feat", "main", None, true, None));
        assert!(
            matches!(&whole.synced, Err(NotSynced::Conflict { files, .. }) if files == &["b.txt"]),
            "{:?}",
            whole.synced
        );
        assert_eq!(g(&wt, &["rev-parse", "HEAD"]), head);
        let own = ok(settle(&wt, "feat", "main", Some(&below), true, None));
        assert!(matches!(own.synced, Ok(Synced::Rebased { .. })));
        assert_eq!(g(&wt, &["log", "--format=%s", "main..HEAD"]), "feat: c");
        // A commit the branch no longer holds, even one git dropped, says
        // nothing of where its own start.
        g(&r, &["commit", "-q", "--allow-empty", "-m", "on"]);
        let gone = "1".repeat(40);
        let moved = ok(settle(&wt, "feat", "main", Some(&gone), true, None));
        assert!(matches!(moved.synced, Ok(Synced::Rebased { .. })));
        assert_eq!(g(&wt, &["log", "--format=%s", "main..HEAD"]), "feat: c");
    }

    #[test]
    fn a_branch_behind_is_rebased_when_clean() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        let before = g(&wt, &["rev-parse", "HEAD"]);
        write(&r, "c.txt", "theirs\n");
        g(&r, &["add", "."]);
        g(&r, &["commit", "-q", "-m", "base moves"]);
        let main = g(&r, &["rev-parse", "main"]);
        let out = ok(sync(&wt, "feat", "main", true));
        let Ok(Synced::Rebased { target, from, to }) = out.synced else {
            unreachable!("{:?}", out.synced)
        };
        assert_eq!(
            (target.as_str(), from.as_str()),
            (main.as_str(), before.as_str())
        );
        assert_eq!(g(&wt, &["rev-parse", "HEAD"]), to);
        assert_eq!(g(&wt, &["rev-parse", "HEAD~1"]), main);
        // Rebased again, it is current.
        assert!(matches!(
            ok(sync(&wt, "feat", "main", true)).synced,
            Ok(Synced::Current { .. })
        ));
    }

    #[test]
    fn a_conflict_is_aborted_and_left_to_the_cook() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        write(&wt, "a.txt", "one\nmine\nthree\n");
        g(&wt, &["commit", "-qam", "feat: a"]);
        let before = g(&wt, &["rev-parse", "HEAD"]);
        write(&r, "a.txt", "one\ntheirs\nthree\n");
        g(&r, &["commit", "-qam", "base: a"]);
        let out = ok(sync(&wt, "feat", "main", true));
        let Err(NotSynced::Conflict { files, .. }) = &out.synced else {
            unreachable!("{:?}", out.synced)
        };
        assert_eq!(files, &["a.txt"]);
        assert_eq!(g(&wt, &["rev-parse", "HEAD"]), before, "left as it was");
        assert_eq!(
            g(&wt, &["status", "--porcelain"]),
            "",
            "no rebase left half done"
        );
        let mut meta: TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "r-c1", "role": "cook", "repo": "acme/r", "root": "/r",
            "agent": "claude", "branch": "feat"
        }))
        .map_err(Into::into));
        meta.extra.insert("base".into(), "main".into());
        let Err(why) = out.synced else { unreachable!() };
        let text = order(&meta, "main", &why);
        assert!(
            text.contains("feat does not rebase cleanly onto main"),
            "{text}"
        );
        assert!(text.contains("conflicts in a.txt"), "{text}");
        assert!(
            text.contains("kitchn rebase r-c1 and inspect again"),
            "{text}"
        );
    }

    #[test]
    fn uncommitted_work_or_another_branch_is_never_rebased() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        write(&r, "c.txt", "theirs\n");
        g(&r, &["add", "."]);
        g(&r, &["commit", "-q", "-m", "base moves"]);
        write(&wt, "b.txt", "half done\n");
        assert_eq!(
            ok(sync(&wt, "feat", "main", true)).synced,
            Err(NotSynced::Dirty)
        );
        // Not to be rewritten: said behind, whatever the checkout holds.
        assert!(matches!(
            ok(sync(&wt, "feat", "main", false)).synced,
            Err(NotSynced::Behind { .. })
        ));
        g(&wt, &["checkout", "-q", "--", "b.txt"]);
        g(&wt, &["checkout", "-q", "-b", "other"]);
        assert_eq!(
            ok(sync(&wt, "feat", "main", true)).synced,
            Err(NotSynced::NotCheckedOut { on: "other".into() })
        );
    }

    #[test]
    fn a_published_branch_is_left_as_it_is_with_its_fork_point() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        let fork = g(&r, &["rev-parse", "main"]);
        // Pushed: a remote-tracking ref of the branch exists.
        let head = g(&wt, &["rev-parse", "HEAD"]);
        g(&r, &["update-ref", "refs/remotes/origin/feat", &head]);
        write(&r, "c.txt", "theirs\n");
        g(&r, &["add", "."]);
        g(&r, &["commit", "-q", "-m", "base moves"]);
        let out = ok(sync(&wt, "feat", "main", true)).synced;
        let Ok(synced @ Synced::Published { .. }) = out else {
            unreachable!("{out:?}")
        };
        assert_eq!((synced.diff_base(), synced.behind()), (fork.as_str(), 1));
        assert_eq!(g(&wt, &["rev-parse", "HEAD"]), head, "not rewritten");
    }

    #[test]
    fn a_remote_base_is_fetched_first_and_a_failed_fetch_is_said() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        // A bare "remote" whose main moved past what was fetched.
        let remote = tmp.path().join("remote.git");
        g(
            tmp.path(),
            &[
                "clone",
                "-q",
                "--bare",
                "--single-branch",
                "--branch",
                "main",
                &r.display().to_string(),
                &remote.display().to_string(),
            ],
        );
        g(
            &r,
            &["remote", "add", "origin", &remote.display().to_string()],
        );
        g(&r, &["fetch", "-q", "origin"]);
        let other = tmp.path().join("other");
        g(
            tmp.path(),
            &[
                "clone",
                "-q",
                &remote.display().to_string(),
                &other.display().to_string(),
            ],
        );
        write(&other, "c.txt", "theirs\n");
        g(&other, &["add", "."]);
        g(&other, &["commit", "-q", "-m", "remote moves"]);
        g(&other, &["push", "-q", "origin", "main"]);
        let moved = g(&other, &["rev-parse", "HEAD"]);
        let out = ok(sync(&wt, "feat", "origin/main", true));
        assert!(out.fetch_failed.is_none());
        assert!(
            matches!(&out.synced, Ok(Synced::Rebased { target, .. }) if *target == moved),
            "{:?}",
            out.synced
        );
        // The remote gone: the fetch fails, said, and the last fetch stands.
        fs::remove_dir_all(&remote).unwrap_or_else(|e| unreachable!("{e}"));
        let out = ok(sync(&wt, "feat", "origin/main", true));
        assert!(out.fetch_failed.is_some());
        assert!(
            matches!(out.synced, Ok(Synced::Current { .. })),
            "{:?}",
            out.synced
        );
    }

    #[test]
    fn a_fix_round_starting_forbids_a_rewrite_even_by_the_cook() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = Home::new(tmp.path());
        let rex = crate::test_rex::script(tmp.path(), "");
        let mut cook: TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "r-c1", "role": "cook", "repo": "acme/r", "root": "/r",
            "agent": "claude"
        }))
        .map_err(Into::into));
        assert!(
            ok(may_rewrite(&home, &rex, &cook, "r-c1")),
            "the cook itself"
        );
        // A kitchn fix claimed the next round under the house lock.
        cook.extra.insert("fix_claim".into(), "c-1".into());
        assert!(crate::fix::round_starting(&cook));
        assert!(!ok(may_rewrite(&home, &rex, &cook, "r-c1")));
        assert!(!ok(may_rewrite(&home, &rex, &cook, "")));
        assert_eq!(
            crate::test_rex::calls(tmp.path()),
            "",
            "decided without Rex"
        );
    }

    #[test]
    fn a_branch_whose_checks_still_run_is_never_rewritten() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        write(&r, "c.txt", "theirs\n");
        g(&r, &["add", "."]);
        g(&r, &["commit", "-q", "-m", "base moves"]);
        let main = g(&r, &["rev-parse", "main"]);
        let before = g(&wt, &["rev-parse", "HEAD"]);
        let home = Home::new(tmp.path().join("home"));
        let rex = crate::test_rex::script(tmp.path(), "");
        let mut cook: TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "r-c1", "role": "cook", "repo": "acme/r", "root": "/r",
            "agent": "claude", "branch": "feat", "worktree": wt,
        }))
        .map_err(Into::into));
        cook.extra.insert("base".into(), "main".into());
        ok(home.save(&cook).map_err(Into::into));
        let (_, _, out) = ok(sync_cook(&home, &rex, &cook.id, "r-c1", false));
        assert_eq!(out.synced, Err(NotSynced::Behind { target: main }));
        assert_eq!(g(&wt, &["rev-parse", "HEAD"]), before, "left as it was");
        // Allowed, the cook's own call rebases it.
        let (_, _, out) = ok(sync_cook(&home, &rex, &cook.id, "r-c1", true));
        assert!(
            matches!(out.synced, Ok(Synced::Rebased { .. })),
            "{:?}",
            out.synced
        );
    }

    #[test]
    fn a_branch_follows_its_landing_only_when_it_is_still_and_clean() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        let home = Home::new(tmp.path().join("kr"));
        // Its pane is gone and its report says done: not at work.
        let rex = crate::test_rex::script(tmp.path(), "");
        let mut cook: TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "r-c1", "role": "cook", "repo": "acme/r", "root": r,
            "agent": "claude", "branch": "feat", "worktree": wt, "base": "main",
            "done": {"at": "2026-12-18T10:00:00Z", "why": "settled"}
        }))
        .map_err(Into::into));
        ok(home.save(&cook).map_err(Into::into));
        let from = g(&wt, &["rev-parse", "HEAD"]);
        // What landing made of it: the same change on a newer main.
        write(&r, "c.txt", "theirs\n");
        g(&r, &["add", "."]);
        g(&r, &["commit", "-q", "-m", "base moves"]);
        let side = tmp.path().join("side");
        g(
            &r,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &side.display().to_string(),
                "main",
            ],
        );
        g(&side, &["cherry-pick", &from]);
        let to = g(&side, &["rev-parse", "HEAD"]);
        let go = |from: &str| ok(follow(&home, &rex, &cook.id, from, &to));

        write(&wt, "b.txt", "half done\n");
        assert_eq!(
            go(&from),
            Err("the checkout has uncommitted changes".to_owned())
        );
        assert_eq!(g(&wt, &["rev-parse", "feat"]), from);
        g(&wt, &["checkout", "-q", "--", "b.txt"]);
        assert_eq!(go(&to), Err("it has moved on since".to_owned()));
        assert_eq!(go(&from), Ok(()));
        assert_eq!(g(&wt, &["rev-parse", "feat"]), to);
        assert_eq!(g(&wt, &["status", "--porcelain"]), "");
        assert!(wt.join("c.txt").exists(), "the files follow too");

        // A fix round starting takes the branch: it stays.
        cook.extra.insert("fix_claim".into(), "c-1".into());
        ok(home.save(&cook).map_err(Into::into));
        assert_eq!(
            ok(follow(&home, &rex, &cook.id, &to, &from)),
            Err("its cook is at work".to_owned())
        );
        assert_eq!(g(&wt, &["rev-parse", "feat"]), to);
    }

    #[test]
    fn a_rebase_that_cannot_sign_or_runs_out_of_time_is_not_a_conflict() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (r, wt) = repo(tmp.path());
        write(&r, "c.txt", "theirs\n");
        g(&r, &["add", "."]);
        g(&r, &["commit", "-q", "-m", "base moves"]);
        let (head, target) = (
            g(&wt, &["rev-parse", "HEAD"]),
            g(&r, &["rev-parse", "main"]),
        );
        g(&r, &["config", "commit.gpgsign", "true"]);
        g(&r, &["config", "gpg.format", "openpgp"]);
        for (signer, limit) in [
            ("/usr/bin/false", Duration::MAX),
            ("/bin/cat", Duration::ZERO),
        ] {
            g(&r, &["config", "gpg.program", signer]);
            let e = replay(&wt, &head, &target, limit, &[], Sign::Always)
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default();
            assert!(e.contains("no file conflicts"), "{signer}: {e}");
            assert_eq!(g(&wt, &["rev-parse", "feat"]), head, "put back");
        }
        // Unsigned commits stay unsigned: that signer is never asked.
        let to = replay(&wt, &head, &target, Duration::MAX, &[], Sign::AsBefore)
            .unwrap_or_else(|e| unreachable!("{e:#}"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!ok(signed(&wt, &to)));
    }

    #[test]
    fn a_base_that_names_nothing_is_an_error() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let (_, wt) = repo(tmp.path());
        assert!(sync(&wt, "feat", "nowhere", true).is_err());
        assert!(sync(&wt, "gone", "main", true).is_err());
    }

    #[test]
    fn only_the_cook_its_sous_chef_or_the_owner_rebases() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = Home::new(tmp.path());
        let save = |id: &str| {
            let m: TaskMeta = ok(serde_json::from_value(serde_json::json!({
                "id": id, "role": "cook", "repo": "acme/r", "root": "/r",
                "agent": "claude"
            }))
            .map_err(Into::into));
            ok(home.save(&m).map_err(Into::into));
            m
        };
        let cook = save("r-c1");
        save("r-c2");
        assert!(may_rebase(&home, &cook, None).is_ok(), "the owner");
        assert!(may_rebase(&home, &cook, Some("r-c1")).is_ok(), "itself");
        let err = may_rebase(&home, &cook, Some("r-c2"))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("only r-c1 itself"), "{err}");
        assert!(may_rebase(&home, &cook, Some("nobody")).is_err());
    }
}
