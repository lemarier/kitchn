//! Ready to land: a finished cook whose branch fast-forwards its target,
//! with every commit committed by the project's identity. Agents commit
//! unsigned, so a missing signature holds nothing back: the line says to
//! sign it first (`kitchn fold`), and landing requires it. Two
//! triggers run `kitchn ready <task>` when a cook finishes: its own stop
//! hook, once the turn's end is recorded ([`start`]), and the watcher,
//! when Rex shows it idle. Either may come first, and either alone is
//! enough; the sous-chef is told once per head whichever does. Every result
//! goes to watch.log, with why when nobody was told.
//!
//! A cook whose report says it is blocked is ready for nothing: its
//! sous-chef is told that instead, once per report ([`blocked_line`]).
//!
//! Either notice may wait in the outbox for a closed or busy sous-chef; it
//! is dropped there once it no longer holds ([`outdated`]).
//!
//! A cook whose own job (`kitchn job`) runs has not finished: its record
//! says which one it waits for ([`waits`]), and the job sweep asks again
//! once that job has ended ([`look_again`]). The board and
//! `kitchn status` show what it is ready for ([`ReadyFor`]).
//!
//! How the branch goes on depends on the project: through `kitchn land`, or
//! through a pull request when the task has one or its target takes nothing
//! else ([`Way`]). A pull request that already holds the work needs nothing,
//! so nobody is told.
//!
//! kitchn moves no ref here and never lands or pushes on its own; that stays
//! the sous-chef's, with the owner's approval.

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use kitchn_core::{
    Cause, Home, Mark, Observation, Report, ReportOutcome, RexCli, Role, TaskId, TaskMeta,
    TaskState,
};

use crate::change_head::ChangeState;
use crate::change_work::{Files, Standing};
use crate::code_host::CodeHost;
use crate::jobs::Pending;
use crate::outbox::{Key, Sender, Source};
use crate::stack::Below;
use crate::watch::{EventLevel, append_event};

/// The record's mark: the head found ready to land (full SHA).
pub const READY_HEAD: &str = "ready_head";

/// The record's mark: the commit its target was at then (full SHA).
pub const READY_TARGET: &str = "ready_target";

/// The record's mark: what the head found ready goes on through, a
/// [`ReadyFor`]; landing when it is not there.
pub const READY_FOR: &str = "ready_for";

/// The record's mark: what of its own jobs a cook with a final report
/// waits for, a [`Pending`].
pub const READY_WAITS: &str = "ready_waits";

/// The record's mark: the last report that said the cook is blocked, as a
/// fingerprint. What is ready after it is news, even at a head told before.
const BLOCKED_REPORT: &str = "blocked_report";

/// What a finished branch is ready for, as the board and `status` say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReadyFor {
    /// `kitchn land`.
    Landing,
    /// Its pull request, opened or updated.
    PullRequest,
}

impl fmt::Display for ReadyFor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Landing => "ready to land",
            Self::PullRequest => "ready for its pull request",
        })
    }
}

/// What a notice said of its cook: kept with the line while it waits, for
/// [`outdated`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Said {
    /// Its branch is ready at this head, or is once rebased.
    Ready {
        /// Full SHA.
        head: String,
    },
    /// Its report says it is blocked.
    Blocked,
}

/// Why a notice no longer holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outdated {
    /// The task has no record any more.
    Gone,
    /// It is marked done.
    Done,
    /// It is released.
    Released,
    /// Said ready, and its report says it is blocked.
    Blocked,
    /// Said blocked, and its report says so no longer.
    Unblocked,
    /// Said ready, and its report is a draft: its work goes on.
    Draft,
    /// Said ready, and its branch is at this head now.
    Moved(String),
}

impl fmt::Display for Outdated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gone => f.write_str("it has no record any more"),
            Self::Done => f.write_str("it is marked done"),
            Self::Released => f.write_str("it is released"),
            Self::Blocked => f.write_str("its report says it is blocked"),
            Self::Unblocked => f.write_str("its report no longer says it is blocked"),
            Self::Draft => f.write_str("its report is a draft again"),
            Self::Moved(head) => {
                let short: String = head.chars().take(8).collect();
                write!(f, "its branch is at {short} now")
            }
        }
    }
}

/// The longest [`outdated`] waits for git: it runs under the sous-chef's
/// lock, right before a line is typed.
const HEAD_LIMIT: Duration = Duration::from_secs(5);

/// The most commits a branch ready to land may add: a longer one is never
/// called ready, since not all of it would be checked.
const MAX_COMMITS: usize = 500;

/// A branch ready to land.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    /// The branch's head.
    pub head: String,
    /// The ref it fast-forwards.
    pub target: String,
    /// The commit that ref is at.
    pub target_sha: String,
    /// How many commits it adds.
    pub commits: usize,
    /// The identity that committed them.
    pub email: String,
    /// Whether the project signs and one of them is not signed yet.
    pub to_sign: bool,
}

/// Why a cook's branch is not ready to land.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotReady {
    /// The task is no cook.
    Role(Role),
    /// The cook has not finished: its state, and what decided it.
    Unfinished(Observation),
    /// The cook's report is final, but not the work of its own jobs.
    Waits(Pending),
    /// The cook's report says it is blocked.
    Blocked(Report),
    /// Its record lacks this.
    Unrecorded(&'static str),
    /// Neither `origin/<base>` nor `<base>` names a commit.
    NoTarget(String),
    /// Its branch names no commit.
    NoBranch(String),
    /// The target has commits the branch lacks.
    Behind {
        /// The target.
        target: String,
        /// How many.
        by: String,
    },
    /// The worktree has no `user.email`.
    NoIdentity,
    /// The branch adds nothing to the target.
    NoCommits,
    /// The branch adds more than [`MAX_COMMITS`].
    TooMany,
    /// This commit is not committed by the project's identity, or carries a
    /// signature that is not its own.
    Foreign(String),
    /// Git failed.
    Git(String),
}

impl fmt::Display for NotReady {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Role(role) => write!(f, "it is a {role}, not a cook"),
            Self::Unfinished(seen) => write!(f, "it is {} ({seen})", seen.state),
            Self::Waits(pending) => write!(f, "it {pending}"),
            Self::Blocked(_) => f.write_str("its report says it is blocked"),
            Self::Unrecorded(what) => write!(f, "its record has no {what}"),
            Self::NoTarget(base) => write!(f, "its target {base} names no commit"),
            Self::NoBranch(branch) => write!(f, "its branch {branch} names no commit"),
            Self::Behind { target, by } => {
                write!(f, "{target} has {by} commit(s) its branch lacks")
            }
            Self::NoIdentity => f.write_str("its worktree has no user.email"),
            Self::NoCommits => f.write_str("its branch adds no commit"),
            Self::TooMany => write!(f, "its branch adds more than {MAX_COMMITS} commits"),
            Self::Foreign(sha) => write!(
                f,
                "commit {sha} is not committed by the project's identity, or its signature is another's"
            ),
            Self::Git(why) => write!(f, "git failed: {why}"),
        }
    }
}

/// The commits a branch adds, as git log lists them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Listed {
    /// How many.
    count: usize,
    /// Those git finds no signature on, or none it can check (SSH without
    /// an allowed signers' file).
    unsigned: Vec<String>,
}

/// The commits `log` lists when each is committed as `email` and signed, if
/// at all (`%G?` N: not), with a good signature (G, or U: of unknown
/// validity) by a key whose identity names `email` (`%GS`: the allowed
/// signer's principal, or a GPG key's user id); why not when one is not, or
/// there are none or too many.
/// `log` is `git log --format=%H%x09%G?%x09%ce%x09%GS`.
fn commits_ok(log: &str, email: &str) -> Result<Listed, NotReady> {
    let mut listed = Listed::default();
    let email = email.to_ascii_lowercase();
    for line in log.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.split('\t');
        let sha = parts.next().unwrap_or_default();
        let foreign = || NotReady::Foreign(sha.chars().take(8).collect());
        let (Some(sig), Some(committer)) = (parts.next(), parts.next()) else {
            return Err(foreign());
        };
        // Empty without a signature, and then maybe trimmed off the last line.
        let signer = parts.next().unwrap_or_default().to_ascii_lowercase();
        let signer_is = signer == email || signer.contains(&format!("<{email}>"));
        let signature_ok = match sig {
            "N" => true,
            "G" | "U" => signer_is,
            _ => false,
        };
        if !signature_ok || !committer.eq_ignore_ascii_case(&email) {
            return Err(foreign());
        }
        if sig == "N" {
            listed.unsigned.push(sha.to_owned());
        }
        listed.count = listed.count.saturating_add(1);
    }
    match listed.count {
        0 => Err(NotReady::NoCommits),
        n if n > MAX_COMMITS => Err(NotReady::TooMany),
        _ => Ok(listed),
    }
}

fn git(wt: &Path, args: &[&str]) -> Result<String, NotReady> {
    crate::repo::run("git", args, Some(wt))
        .map(|s| s.trim().to_owned())
        .map_err(|e| NotReady::Git(format!("{e:#}")))
}

/// The commit `rev` names in `wt`, if any.
fn commit_of(wt: &Path, rev: &str) -> Option<String> {
    git(
        wt,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .ok()
    .filter(|h| !h.is_empty())
}

/// The ref `base` names locally, and its commit: `origin/<base>` when there
/// is one, else `base` itself.
fn target_ref(wt: &Path, base: &str) -> Option<(String, String)> {
    let remote = (!base.starts_with("origin/")).then(|| format!("origin/{base}"));
    remote
        .into_iter()
        .chain(std::iter::once(base.to_owned()))
        .find_map(|r| commit_of(wt, &r).map(|sha| (r, sha)))
}

/// Whether the project of `wt` signs and one of `unsigned` has no signature.
fn to_sign(home: &Home, wt: &Path, unsigned: &[String]) -> Result<bool> {
    if unsigned.is_empty() || !crate::identity::signs(home, wt)? {
        return Ok(false);
    }
    for sha in unsigned {
        if !crate::rebase::signed(wt, sha)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `meta`'s branch is ready to land, read from git in its worktree.
///
/// # Errors
/// Why it is not, or what could not be read.
pub fn check(home: &Home, meta: &TaskMeta) -> Result<Ready, NotReady> {
    let wt = meta
        .worktree
        .as_deref()
        .ok_or(NotReady::Unrecorded("worktree"))?;
    let branch = meta
        .branch
        .as_deref()
        .ok_or(NotReady::Unrecorded("branch"))?;
    let base = meta.extra_str("base").ok_or(NotReady::Unrecorded("base"))?;
    let (target, target_sha) = target_ref(wt, &base).ok_or(NotReady::NoTarget(base))?;
    let head = crate::pipeline::branch_head(wt, Some(branch))
        .ok_or_else(|| NotReady::NoBranch(branch.to_owned()))?;
    let by = git(
        wt,
        &["rev-list", "--count", &format!("{head}..{target_sha}")],
    )?;
    if by != "0" {
        return Err(NotReady::Behind { target, by });
    }
    // The project's identity, which its tabs commit as; else git's own.
    // Unset, git fails without a word.
    let email = crate::identity::identity_for(home, wt)
        .map(|id| id.email)
        .or_else(|| git(wt, &["config", "user.email"]).ok())
        .filter(|e| !e.is_empty())
        .ok_or(NotReady::NoIdentity)?;
    let log = git(
        wt,
        &[
            "log",
            // One past the limit, so a longer branch is seen as such.
            &format!("--max-count={}", MAX_COMMITS.saturating_add(1)),
            "--format=%H%x09%G?%x09%ce%x09%GS",
            &format!("{target_sha}..{head}"),
        ],
    )?;
    let listed = commits_ok(&log, &email)?;
    let to_sign =
        to_sign(home, wt, &listed.unsigned).map_err(|e| NotReady::Git(format!("{e:#}")))?;
    Ok(Ready {
        head,
        target,
        target_sha,
        commits: listed.count,
        email,
        to_sign,
    })
}

/// How a ready branch goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Way {
    /// Through `kitchn land`.
    Land,
    /// Through a pull request.
    Change(Pull),
    /// Its pull request already holds this work: nothing to do.
    Held(u64),
    /// Onto another base first, for this reason.
    Rebase(String),
    /// Whether its target takes only pull requests could not be read.
    Unknown(String),
}

/// The pull request a ready branch goes through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pull {
    /// It has none yet.
    New,
    /// It has none yet, and goes on top of another branch's.
    Stacked {
        /// The branch it goes into.
        base: String,
        /// The pull requests under it, lowest first; empty when that branch
        /// has none.
        below: Vec<u64>,
        /// The cook's own branch.
        branch: String,
    },
    /// It has none yet, and what it is on top of was closed without merging.
    OnClosed {
        /// That pull request's number.
        below: u64,
    },
    /// It has this one, without this work.
    At {
        /// Its number.
        number: u64,
        /// Open, merged or closed.
        state: ChangeState,
    },
    /// It has this one, which could not be read.
    Unread {
        /// Its number.
        number: u64,
        /// Why.
        why: String,
    },
}

impl fmt::Display for Pull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::Stacked {
            base,
            below,
            branch,
        } = self
        {
            let numbers: Vec<String> = below.iter().map(u64::to_string).collect();
            return match below.last() {
                Some(top) => write!(
                    f,
                    "It is stacked on #{top}: open the pull request of {branch} with kitchn pr open --base {base}, then gh stack link {} {branch}",
                    numbers.join(" ")
                ),
                None => write!(
                    f,
                    "It is stacked on {base}, which has no open pull request kitchn knows: open that one first, then this one with kitchn pr open --base {base}, and gh stack link {base} {branch}"
                ),
            };
        }
        if let Self::OnClosed { below } = self {
            return write!(
                f,
                "#{below}, which it is stacked on, was closed without merging, and its commits are still under the cook's: before its pull request is opened, ask the owner with kitchn ask whether that work is dropped or goes on"
            );
        }
        f.write_str("Open or update its pull request")?;
        match self {
            Self::New | Self::Stacked { .. } | Self::OnClosed { .. } => Ok(()),
            Self::At { number, state } => {
                write!(f, " (#{number} is {state}, without this work)")
            }
            Self::Unread { number, why } => {
                write!(f, " (#{number}, which kitchn could not read: {why})")
            }
        }
    }
}

/// How `meta`'s `ready` branch goes on, as `host` tells. The copy `home`
/// shares is enough to see that a pull request holds the work.
#[must_use]
pub fn way(home: &Home, host: &CodeHost, meta: &TaskMeta, ready: &Ready) -> Way {
    let copy = crate::change_work::shared(home, host);
    if let Some(number) = crate::change_work::number_of(copy.as_ref(), host, meta) {
        let standing = meta
            .worktree
            .as_deref()
            .context("it has no worktree")
            .and_then(|wt| {
                let held = |s: &Standing| s.files == Files::Same;
                crate::change_work::standing_from(
                    copy.as_ref(),
                    held,
                    host,
                    number,
                    &[],
                    wt,
                    &ready.head,
                )
            });
        return match standing {
            Ok(Standing {
                files: Files::Same, ..
            }) => Way::Held(number),
            Ok(Standing {
                files: Files::Differ,
                state,
                ..
            }) => Way::Change(Pull::At { number, state }),
            Err(e) => Way::Change(Pull::Unread {
                number,
                why: crate::change_work::reason(&format!("{e:#}")),
            }),
        };
    }
    let base = ready
        .target
        .strip_prefix("origin/")
        .unwrap_or(&ready.target);
    // On top of an unmerged branch: landing would push onto it.
    if let (CodeHost::GitHub { .. }, Some(stack)) = (host, crate::stack::of(meta)) {
        return Way::Change(match crate::stack::below(copy.as_ref(), &stack) {
            Below::Closed(below) => Pull::OnClosed { below },
            Below::Pulls(below) => Pull::Stacked {
                below,
                base: stack.branch,
                branch: meta.branch.clone().unwrap_or_default(),
            },
        });
    }
    match crate::change_work::only_by_change(host, base) {
        Ok(true) => Way::Change(Pull::New),
        Ok(false) => Way::Land,
        Err(e) => Way::Unknown(crate::change_work::reason(&format!("{e:#}"))),
    }
}

/// The line for the sous-chef; `None` when there is nothing to do.
#[must_use]
pub fn line(meta: &TaskMeta, ready: &Ready, way: &Way) -> Option<String> {
    let (what, next) = match way {
        Way::Held(_) => return None,
        Way::Land => (
            "ready to land",
            "Take it through kitchn land now; kitchn lands nothing on its own.".to_owned(),
        ),
        Way::Change(pull) => (
            "ready for its pull request",
            format!("{pull}; kitchn pushes nothing on its own."),
        ),
        Way::Rebase(why) => (
            "done but to rebase first",
            format!(
                "{why}: have it run kitchn rebase {} (kitchn tell), or run that yourself, then open its pull request.",
                meta.id
            ),
        ),
        Way::Unknown(why) => (
            "ready to land",
            format!(
                "Take it through kitchn land, or open its pull request if {} takes only those (kitchn could not tell: {why}).",
                ready.target
            ),
        ),
    };
    let id = &meta.id;
    let branch = meta.branch.as_deref().unwrap_or_default();
    let short: String = ready.head.chars().take(8).collect();
    let n = ready.commits;
    let s = if n == 1 { "" } else { "s" };
    let sign = if ready.to_sign && !matches!(way, Way::Rebase(_)) {
        format!("Not signed yet: once reviewed, kitchn fold {id} signs it. Then: ")
    } else {
        String::new()
    };
    Some(format!(
        "kitchn: {id} is {what}: {branch} at {short} fast-forwards {}, {n} commit{s} by {}, its last order done. {sign}{next}",
        ready.target, ready.email
    ))
}

/// The line for the sous-chef of a cook whose `report` says it is blocked.
fn blocked_line(id: &TaskId, report: &Report) -> String {
    format!(
        "kitchn: {id} is blocked, its report says: nothing of it is ready. Read {}, then give it its next order (kitchn tell {id}) or bring it to the owner with kitchn ask.",
        report.path.display()
    )
}

/// The key a blocked `report` is told under: once per task and report.
fn blocked_key(id: &TaskId, report: &Report) -> Result<Key> {
    Key::cook(
        id,
        Said::Blocked,
        &format!("blocked\0{id}\0{}", report.text),
    )
}

/// Whether cook `meta`'s report says it is blocked. One that cannot be read
/// says nothing here: its state is an error already.
#[must_use]
pub fn blocked(home: &Home, meta: &TaskMeta) -> bool {
    meta.role == Role::Cook
        && kitchn_core::cook_report(home, meta)
            .is_ok_and(|r| r.is_some_and(|r| r.outcome() == Some(ReportOutcome::Blocked)))
}

/// Why what was `said` of cook `id` no longer holds, from its record, its
/// report and its branch's head as they are now; `None` while it holds. What
/// cannot be read decides nothing: a notice too many is better than one
/// lost. Nor does a tab tidy closed, as the work may still have to go on, or
/// a target that moved on: `kitchn land` rebases a branch only behind it. It reads two files and, for a ready head, runs one
/// `git rev-parse`.
#[must_use]
pub fn outdated(home: &Home, id: &TaskId, said: &Said) -> Option<Outdated> {
    let meta = match home.load(id) {
        Ok(meta) => meta,
        Err(kitchn_core::Error::NoTask(_)) => return Some(Outdated::Gone),
        Err(_) => return None,
    };
    if meta.done.is_some() {
        return Some(Outdated::Done);
    }
    if !meta.is_open() {
        return Some(Outdated::Released);
    }
    let report = kitchn_core::cook_report(home, &meta).ok().flatten();
    let outcome = report.as_ref().and_then(kitchn_core::Report::outcome);
    match said {
        Said::Blocked => (report.is_some() && outcome != Some(ReportOutcome::Blocked))
            .then_some(Outdated::Unblocked),
        Said::Ready { head } => {
            match outcome {
                Some(ReportOutcome::Blocked) => return Some(Outdated::Blocked),
                Some(ReportOutcome::Draft) => return Some(Outdated::Draft),
                Some(ReportOutcome::Done | ReportOutcome::Partial | ReportOutcome::Other)
                | None => {}
            }
            let wt = meta.worktree.as_deref()?;
            kitchn_core::child::Scope::new(HEAD_LIMIT)
                .enter(|| crate::pipeline::branch_head(wt, meta.branch.as_deref()))
                .filter(|now| now != head)
                .map(Outdated::Moved)
        }
    }
}

/// The key a ready head is told under: once per task, head and the `pulls`
/// its advice names, so that a new overlap is told, and once more when the
/// pull request under it is `closed` without merging. After a report that
/// said the cook was `blocked`, it is told again.
///
/// # Errors
/// Never in practice: the key is hex digits.
pub fn key(
    task: &TaskId,
    head: &str,
    pulls: &BTreeSet<u64>,
    closed: Option<u64>,
    blocked: Option<&str>,
) -> Result<Key> {
    let mut of = format!("ready\0{task}\0{head}");
    for n in pulls {
        // Writing to a String does not fail.
        let _ = write!(of, "\0{n}");
    }
    if let Some(n) = closed {
        let _ = write!(of, "\0closed\0{n}");
    }
    if let Some(report) = blocked {
        let _ = write!(of, "\0blocked\0{report}");
    }
    Key::cook(task, Said::Ready { head: head.into() }, &of)
}

/// What the board shows `meta` ready for in `state`: only when finished, not
/// settled, its branch and its target still where they were when it was
/// found ready (`heads` reads them: branch head, target commit).
#[must_use]
pub fn shown_with(
    meta: &TaskMeta,
    state: &TaskState,
    heads: impl FnOnce(&TaskMeta) -> Option<(String, String)>,
) -> Option<ReadyFor> {
    let (head, target) = (meta.extra_str(READY_HEAD)?, meta.extra_str(READY_TARGET)?);
    let ready = *state == TaskState::Done
        && !crate::lane::record_settles(meta)
        && heads(meta).is_some_and(|(h, t)| h == head && t == target);
    ready.then(|| {
        meta.extra
            .get(READY_FOR)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or(ReadyFor::Landing)
    })
}

/// What of its own jobs `meta` was last found to wait for.
#[must_use]
pub fn waits(meta: &TaskMeta) -> Option<Pending> {
    serde_json::from_value(meta.extra.get(READY_WAITS)?.clone()).ok()
}

/// [`shown_with`], read from the cook's report and git in its worktree.
#[must_use]
pub fn shown(home: &Home, meta: &TaskMeta, state: &TaskState) -> Option<ReadyFor> {
    shown_with(meta, state, |m| {
        // Blocked since it was found ready: the mark is about to go.
        if blocked(home, m) {
            return None;
        }
        let wt = m.worktree.as_deref()?;
        let head = crate::pipeline::branch_head(wt, m.branch.as_deref())?;
        let (_, target) = target_ref(wt, &m.extra_str("base")?)?;
        Some((head, target))
    })
}

/// Whether a cook seen as `seen` has finished. `turn_over`: its stop hook
/// recorded its last turn's end, and no turn started since. Rex may still
/// say working then, as its own look at the agent can come after the hook.
fn finished(seen: &Observation, turn_over: bool) -> bool {
    let rex_lags = matches!(&seen.cause, Cause::RexStatus(s) if s == "working")
        && matches!(seen.result, Mark::Final | Mark::MarkedDone);
    seen.state == TaskState::Done || (turn_over && rex_lags)
}

/// Whether the last turn `id`'s agent started has a recorded end.
fn turn_over(home: &Home, id: &TaskId) -> bool {
    crate::hook::last_turn(home, id).is_some_and(|turn| {
        crate::hook::last_prompt_at(home, id)
            .is_none_or(|prompt| crate::hook::later_than(&turn.at, &prompt))
    })
}

/// What one `kitchn ready` came to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// Not ready: nobody told.
    Skipped(NotReady),
    /// Its report says it is blocked, and what became of that notice.
    Blocked(Notice),
    /// Ready, how it goes on, and what became of the notice.
    Ready {
        head: String,
        way: Way,
        notice: Notice,
    },
}

/// What became of a notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Notice {
    /// Typed into the sous-chef's tab.
    Told,
    /// Typed there before.
    Already,
    /// In its outbox, typed once it can take it.
    Queued,
    /// Gone from its outbox, and not seen typed: it no longer held
    /// ([`outdated`]), as watch.log then says.
    Dropped,
    /// The sous-chef is off.
    Off,
    /// Nothing to tell: its pull request holds the work.
    Needless,
}

impl fmt::Display for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Told => "sous-chef told",
            Self::Already => "sous-chef told before",
            Self::Queued => "notice waits in the sous-chef's outbox",
            Self::Dropped => "notice left the sous-chef's outbox, not seen typed",
            Self::Off => "nobody told: the sous-chef is off",
            Self::Needless => "nobody told",
        })
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Skipped(why) => write!(f, "not ready to land: {why}"),
            Self::Blocked(notice) => write!(f, "blocked, its report says: {notice}"),
            Self::Ready { head, way, notice } => {
                let short: String = head.chars().take(8).collect();
                let ready = match way {
                    Way::Land => format!("ready to land at {short}"),
                    Way::Unknown(why) => {
                        format!("ready to land at {short} (branch rules unread: {why})")
                    }
                    Way::Change(_) => format!("ready for its pull request at {short}"),
                    Way::Held(n) => format!("pull request #{n} holds {short}"),
                    Way::Rebase(why) => format!("to rebase first at {short} ({why})"),
                };
                write!(f, "{ready}: {notice}")
            }
        }
    }
}

/// Tells the sous-chef of `meta`'s project `text` under `key`. The line is
/// kept in its outbox first: two triggers at once type it once, and a
/// sous-chef that is closed or starting gets it later.
pub(crate) fn tell(
    home: &Home,
    meta: &TaskMeta,
    key: &Key,
    from: Source,
    text: &str,
) -> Result<Notice> {
    let name = crate::sous::project_name(home, &meta.root)?;
    let sous = crate::sous::Sous::new(home, &name);
    if crate::outbox::was_delivered(&sous, key) {
        return Ok(Notice::Already);
    }
    if !crate::sous::queue(&meta.root, key, &Sender::Kitchn(from), text)? {
        return Ok(Notice::Off);
    }
    crate::sous::deliver_queued(&meta.root).context("the notice waits in the outbox")?;
    Ok(if crate::outbox::waiting(&sous, key) {
        Notice::Queued
    } else if crate::outbox::was_delivered(&sous, key) {
        Notice::Told
    } else {
        Notice::Dropped
    })
}

/// `way` as the look at the other open pull requests leaves it, and what the
/// line adds, with the pull requests that names.
fn compared(way: Way, checked: crate::stack::Checked) -> (Way, Option<String>, BTreeSet<u64>) {
    use crate::stack::Checked;
    match checked {
        Checked::Clear => (way, None, BTreeSet::new()),
        Checked::Rebase(why) => (Way::Rebase(why), None, BTreeSet::new()),
        Checked::Advice { what, pulls } => {
            let note = format!(" {what}. Nothing waits on that.");
            (way, Some(note), pulls)
        }
        Checked::Unread(why) => {
            let note = format!(
                " Its files could not be compared with the open pull requests' ({why}); nothing waits on that."
            );
            (way, Some(note), BTreeSet::new())
        }
    }
}

/// Decides whether `id` is ready and marks its record with the head found
/// (or clears the mark), all under the record's lock: two triggers can
/// overlap, and an older `look` at the cook must not clear what a newer one
/// marked. The record as saved, and the decision.
fn mark(
    home: &Home,
    id: &TaskId,
    look: impl FnOnce(&TaskMeta) -> Result<Observation>,
) -> Result<(TaskMeta, Result<Ready, NotReady>)> {
    let held = home.lock()?;
    let meta = home.load(id)?;
    let ready = if meta.role == Role::Cook {
        // Read before Rex: a turn that starts meanwhile shows as working
        // with its order newer than the report.
        let over = turn_over(home, id);
        let seen = look(&meta)?;
        let tab_open = !matches!(seen.cause, Cause::PaneGone | Cause::NoPane);
        if !finished(&seen, over) {
            Err(NotReady::Unfinished(seen))
        } else if let Some(pending) = crate::jobs::pending(home, id, tab_open) {
            Err(NotReady::Waits(pending))
        } else {
            match kitchn_core::cook_report(home, &meta)? {
                Some(r) if r.outcome() == Some(ReportOutcome::Blocked) => Err(NotReady::Blocked(r)),
                Some(_) | None => check(home, &meta),
            }
        }
    } else {
        Err(NotReady::Role(meta.role))
    };
    let waits = match &ready {
        Err(NotReady::Waits(pending)) => Some(serde_json::to_value(pending)?),
        Ok(_) | Err(_) => None,
    };
    let blocked = match &ready {
        Err(NotReady::Blocked(report)) => Some(blocked_key(id, report)?.to_string()),
        Ok(_) | Err(_) => None,
    };
    let (meta, ()) = home.update_held(&held, id, |m| {
        m.extra.remove(READY_WAITS);
        if let Ok(r) = &ready {
            // How another head went on says nothing of this one.
            if m.extra_str(READY_HEAD).as_ref() != Some(&r.head) {
                m.extra.remove(READY_FOR);
            }
            m.extra.insert(READY_HEAD.into(), r.head.clone().into());
            m.extra
                .insert(READY_TARGET.into(), r.target_sha.clone().into());
        } else {
            clear(m);
            m.extra
                .extend(waits.map(|pending| (READY_WAITS.to_owned(), pending)));
            m.extra
                .extend(blocked.map(|key| (BLOCKED_REPORT.to_owned(), key.into())));
        }
    })?;
    Ok((meta, ready))
}

/// Marks `id`'s record ([`mark`]) and, when it is ready, tells its
/// sous-chef, with the record's lock let go.
fn settle(home: &Home, id: &TaskId) -> Result<Outcome> {
    let (meta, ready) = mark(home, id, |meta| {
        Ok(kitchn_core::observe_why(home, meta, &RexCli::from_env())?)
    })?;
    let ready = match ready {
        Ok(ready) => ready,
        Err(NotReady::Blocked(report)) => {
            let text = blocked_line(id, &report);
            let key = blocked_key(id, &report)?;
            return Ok(Outcome::Blocked(tell(
                home,
                &meta,
                &key,
                Source::Run,
                &text,
            )?));
        }
        Err(why) => return Ok(Outcome::Skipped(why)),
    };
    // Asked with the lock let go: the code host may be slow.
    let host = crate::ci::host_for(home, &meta);
    let (way, note, pulls) = match way(home, &host, &meta, &ready) {
        Way::Held(n) => (Way::Held(n), None, BTreeSet::new()),
        way => compared(way, crate::stack::check(home, &host, &meta)),
    };
    match &way {
        // Not read this time: what an earlier check of this head found stays.
        Way::Unknown(_) => {}
        Way::Land => goes_on(home, id, &ready.head, Some(ReadyFor::Landing))?,
        Way::Change(_) => goes_on(home, id, &ready.head, Some(ReadyFor::PullRequest))?,
        Way::Held(_) | Way::Rebase(_) => goes_on(home, id, &ready.head, None)?,
    }
    // The rebase may leave the head as it is: its line is not the last one.
    let after = meta.extra_str(BLOCKED_REPORT);
    let after = after.as_deref();
    let key = match &way {
        Way::Rebase(_) => {
            let after = after.map_or_default(|r| format!("\0blocked\0{r}"));
            let head = ready.head.clone();
            let what = format!("ready-rebase\0{id}\0{head}{after}");
            Key::cook(id, Said::Ready { head }, &what)?
        }
        Way::Change(Pull::OnClosed { below }) => key(id, &ready.head, &pulls, Some(*below), after)?,
        Way::Land | Way::Unknown(_) | Way::Change(_) | Way::Held(_) => {
            key(id, &ready.head, &pulls, None, after)?
        }
    };
    let notice = match line(&meta, &ready, &way) {
        Some(text) => {
            let text = text + &note.unwrap_or_default();
            let sent = unless_job_runs(home, id, &ready.head, || {
                tell(home, &meta, &key, Source::Run, &text)
            })?;
            match sent {
                Ok(notice) => notice,
                Err(pending) => return Ok(Outcome::Skipped(NotReady::Waits(pending))),
            }
        }
        None => Notice::Needless,
    };
    Ok(Outcome::Ready {
        head: ready.head,
        way,
        notice,
    })
}

/// Sends the ready line of `head` with `send`, unless one of `id`'s jobs
/// runs by now: the code host's answer may have taken a while since
/// [`mark`]. `head`'s mark then goes, for what the cook waits for. No lock
/// is held from this look to the line: a job started in between is missed.
fn unless_job_runs(
    home: &Home,
    id: &TaskId,
    head: &str,
    send: impl FnOnce() -> Result<Notice>,
) -> Result<Result<Notice, Pending>> {
    // As for a closed tab: only a job that runs counts, not an untold end.
    let Some(pending) = crate::jobs::pending(home, id, false) else {
        return send().map(Ok);
    };
    let waits = serde_json::to_value(&pending)?;
    home.update(id, |m| {
        if m.extra_str(READY_HEAD).as_deref() == Some(head) {
            clear(m);
            m.extra.insert(READY_WAITS.into(), waits);
        }
    })?;
    Ok(Err(pending))
}

/// Marks what `head` is ready for; with `None`, its pull request holds the
/// work already or it must be rebased first, the mark goes. A head marked
/// since keeps its own.
fn goes_on(home: &Home, id: &TaskId, head: &str, to: Option<ReadyFor>) -> Result<()> {
    let to = to.map(serde_json::to_value).transpose()?;
    home.update(id, |m| {
        if m.extra_str(READY_HEAD).as_deref() == Some(head) {
            match to {
                Some(to) => {
                    m.extra.insert(READY_FOR.into(), to);
                }
                None => clear(m),
            }
        }
    })?;
    Ok(())
}

/// Keeps `m`'s ready marks when kitchn folded and signed the head `from`
/// they name into `to`: what is ready is the same work.
pub(crate) fn moved(m: &mut TaskMeta, from: &str, to: &str) {
    if m.extra_str(READY_HEAD).as_deref() == Some(from) {
        m.extra.insert(READY_HEAD.into(), to.into());
    }
}

/// Clears the marks of a ready head.
fn clear(m: &mut TaskMeta) {
    for mark in [READY_HEAD, READY_TARGET, READY_FOR] {
        m.extra.remove(mark);
    }
}

/// `kitchn ready <task>`: when the cook has finished and its branch is
/// ready to land, records the head and tells its sous-chef once; else
/// clears the mark. What came of it is printed and kept in watch.log: its
/// callers run it detached, where nobody reads its output.
///
/// # Errors
/// When the task or its state cannot be read, the record not written or
/// the sous-chef not reached.
pub fn run(task: &str) -> Result<()> {
    let home = Home::from_env()?;
    let outcome = TaskId::new(task)
        .map_err(anyhow::Error::from)
        .and_then(|id| settle(&home, &id));
    let (level, text) = match &outcome {
        Ok(o) => (EventLevel::Info, format!("kitchn ready {task}: {o}")),
        Err(e) => (
            EventLevel::Warn,
            format!("kitchn ready {task} failed: {e:#}"),
        ),
    };
    if let Err(e) = append_event(&home, level, &text) {
        eprintln!("kitchn: watch.log: {e:#}");
    }
    println!("{task}: {}", outcome?);
    Ok(())
}

/// Asks again for each open cook held back by a job that holds it no
/// longer. One that cannot be read is said and stays held for the next
/// sweep.
pub fn look_again(home: &Home, rex: &RexCli) {
    let open = match home.open_tasks() {
        Ok((open, _)) => open,
        Err(e) => {
            eprintln!("kitchn ready: {e:#}");
            return;
        }
    };
    for meta in open.iter().filter(|m| m.extra.contains_key(READY_WAITS)) {
        match meta
            .block
            .as_ref()
            .map_or(Ok(false), |b| rex.pane_exists(b))
        {
            Ok(tab_open) => {
                if crate::jobs::pending(home, &meta.id, tab_open).is_none() {
                    start(home, &meta.id);
                }
            }
            Err(e) => eprintln!("kitchn ready: {}: {e:#}", meta.id),
        }
    }
}

/// Runs `kitchn ready` for cook `id` without waiting for it: a stop hook
/// must not hold its agent. It runs the kitchn installed now, so it works
/// beside a watcher started by an older one.
pub fn start(home: &Home, id: &TaskId) {
    use std::os::unix::process::CommandExt as _;
    let started = Command::new(crate::launch::kitchn_exe())
        .args(["ready", id.as_str()])
        .current_dir(home.root())
        .env("KR_HOME", home.root())
        // It speaks for kitchn, not for the cook's pane.
        .env_remove("KR_TASK")
        .env_remove("KR_SESSION")
        .env_remove("REX_BLOCK")
        .env_remove("REX_SESSION")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own group: ending the agent's does not end it.
        .process_group(0)
        .spawn();
    if let Err(e) = started {
        // A hook says nothing to its agent; the log is where this is read.
        let _ = append_event(
            home,
            EventLevel::Warn,
            &format!("kitchn ready {id} did not start: {e}"),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;

    use super::*;
    use crate::test_git::run as git_in;

    /// [`check`] in a house with no settings of its own.
    fn check_in(meta: &TaskMeta) -> Result<Ready, NotReady> {
        check(&Home::new("/nonexistent"), meta)
    }

    fn cook(wt: &Path) -> TaskMeta {
        serde_json::from_value(serde_json::json!({
            "id": "acme-1", "role": "cook", "repo": "o/r", "root": "/r", "agent": "claude",
            "worktree": wt, "branch": "dana/feature", "base": "main",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// A repository on `main` and a branch `dana/feature` with one commit,
    /// committed by `committer`; commits are unsigned (no key in tests).
    fn repo(dir: &Path, committer: &str) {
        git_in(dir, &["init", "-q", "-b", "main"]);
        git_in(dir, &["config", "user.name", "Dana"]);
        git_in(dir, &["config", "user.email", "dana@acme.test"]);
        git_in(dir, &["config", "commit.gpgsign", "false"]);
        git_in(dir, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git_in(dir, &["checkout", "-q", "-b", "dana/feature"]);
        let id = format!("user.email={committer}");
        git_in(
            dir,
            &["-c", &id, "commit", "-q", "--allow-empty", "-m", "feat: x"],
        );
    }

    /// [`repo`] in `tmp`, its commit signed by dana's key: the checkout, the
    /// allowed signers' file and dana's public key.
    fn signed_repo(tmp: &Path) -> (PathBuf, PathBuf, String) {
        let dir = tmp.join("repo");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let key = tmp.join("key");
        crate::repo::run(
            "ssh-keygen",
            &[
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "test",
                "-f",
                &key.to_string_lossy(),
            ],
            None,
        )
        .unwrap_or_else(|e| unreachable!("ssh-keygen: {e}"));
        let public = std::fs::read_to_string(key.with_extension("pub"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let signers = tmp.join("allowed_signers");
        std::fs::write(&signers, format!("dana@acme.test {public}"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        repo(&dir, "dana@acme.test");
        for (k, v) in [
            ("gpg.format", "ssh".to_owned()),
            ("user.signingkey", key.display().to_string()),
            ("gpg.ssh.allowedSignersFile", signers.display().to_string()),
        ] {
            git_in(&dir, &["config", k, &v]);
        }
        git_in(
            &dir,
            &[
                "commit",
                "-q",
                "-S",
                "--amend",
                "--allow-empty",
                "-m",
                "feat: x",
            ],
        );
        (dir, signers, public)
    }

    #[test]
    fn a_signed_fast_forward_by_the_project_identity_is_ready() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (dir, signers, public) = signed_repo(tmp.path());
        let head = git_in(&dir, &["rev-parse", "dana/feature"]);
        assert_eq!(
            check_in(&cook(&dir)),
            Ok(Ready {
                head,
                target: "main".into(),
                target_sha: git_in(&dir, &["rev-parse", "main"]),
                commits: 1,
                email: "dana@acme.test".into(),
                to_sign: false,
            })
        );
        // Signed by another key, still committed as dana: not ready.
        let other = tmp.path().join("other");
        crate::repo::run(
            "ssh-keygen",
            &[
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "o",
                "-f",
                &other.to_string_lossy(),
            ],
            None,
        )
        .unwrap_or_else(|e| unreachable!("ssh-keygen: {e}"));
        let other_pub = std::fs::read_to_string(other.with_extension("pub"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(
            &signers,
            format!("dana@acme.test {public}mallory@acme.test {other_pub}"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let signing = format!("user.signingkey={}", other.display());
        git_in(
            &dir,
            &[
                "-c",
                &signing,
                "commit",
                "-q",
                "-S",
                "--amend",
                "--allow-empty",
                "-m",
                "feat: x",
            ],
        );
        let foreign = git_in(&dir, &["rev-parse", "--short=8", "dana/feature"]);
        assert_eq!(check_in(&cook(&dir)), Err(NotReady::Foreign(foreign)));
    }

    #[test]
    fn commits_by_the_project_identity_are_required_and_no_signature_but_its_own() {
        let listed = |count, unsigned: &[&str]| {
            Ok(Listed {
                count,
                unsigned: unsigned.iter().map(|s| (*s).to_owned()).collect(),
            })
        };
        let email = "dana@acme.test";
        let good =
            "a\tG\tdana@acme.test\tdana@acme.test\nb\tU\tDANA@acme.test\tDana <dana@acme.test>\n";
        assert_eq!(commits_ok(good, email), listed(2, &[]));
        // An agent's own commit has no signature: the fold signs it.
        let mixed = format!("{good}c\tN\tdana@acme.test\t\n");
        assert_eq!(commits_ok(&mixed, email), listed(3, &["c"]));
        for (log, why) in [
            ("a\tN\tother@acme.test\t\n", "unsigned, by another"),
            ("a\tE\tdana@acme.test\t\n", "a signature nobody can check"),
            ("a\tB\tdana@acme.test\tdana@acme.test\n", "bad signature"),
            (
                "a\tG\tother@acme.test\tdana@acme.test\n",
                "another committer",
            ),
            (
                "a\tG\tdana@acme.test\tother@acme.test\n",
                "signed by another key",
            ),
            (
                "a\tG\tdana@acme.test\tmallory-dana@acme.test\n",
                "a look-alike signer",
            ),
            ("a\tG\tdana@acme.test\n", "no signer column"),
        ] {
            assert_eq!(
                commits_ok(log, email),
                Err(NotReady::Foreign("a".into())),
                "{why}"
            );
        }
        assert_eq!(commits_ok("", email), Err(NotReady::NoCommits));
        assert_eq!(
            commits_ok("garbage", email),
            Err(NotReady::Foreign("garbage".into()))
        );
        let line = "a\tG\tdana@acme.test\tdana@acme.test\n";
        assert_eq!(
            commits_ok(&line.repeat(MAX_COMMITS), email),
            listed(MAX_COMMITS, &[])
        );
        assert_eq!(
            commits_ok(&line.repeat(MAX_COMMITS + 1), email),
            Err(NotReady::TooMany),
            "past the limit, not every commit was looked at"
        );
    }

    #[test]
    fn an_unsigned_branch_is_ready_a_diverged_one_is_not_and_nothing_is_written() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let dir = tmp.path();
        repo(dir, "dana@acme.test");
        let before = git_in(dir, &["rev-parse", "dana/feature"]);
        // Unsigned, as agents commit: ready, and to sign only where git signs.
        let ready = |to_sign| {
            Ok(Ready {
                head: before.clone(),
                target: "main".into(),
                target_sha: git_in(dir, &["rev-parse", "main"]),
                commits: 1,
                email: "dana@acme.test".into(),
                to_sign,
            })
        };
        assert_eq!(check_in(&cook(dir)), ready(false));
        git_in(dir, &["config", "commit.gpgsign", "true"]);
        assert_eq!(check_in(&cook(dir)), ready(true));
        git_in(dir, &["config", "commit.gpgsign", "false"]);
        // The project's identity decides, whatever git's own says here.
        let house = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(house.path());
        let as_project = |email: &str| {
            let project = crate::workspace::project_of(&home, dir);
            let commit = serde_json::json!({"name": "Dana", "email": email});
            let config = serde_json::json!({"projects": {project: {"commit": commit}}});
            std::fs::write(house.path().join("config.json"), config.to_string())
                .unwrap_or_else(|e| unreachable!("{e}"));
            check(&home, &cook(dir))
        };
        git_in(dir, &["config", "user.email", "else@acme.test"]);
        assert_eq!(as_project("dana@acme.test"), ready(false));
        assert!(matches!(
            as_project("shop@acme.test"),
            Err(NotReady::Foreign(_))
        ));
        git_in(dir, &["config", "user.email", "dana@acme.test"]);
        // main moved: no fast-forward either.
        git_in(dir, &["checkout", "-q", "main"]);
        git_in(dir, &["commit", "-q", "--allow-empty", "-m", "other"]);
        assert_eq!(
            check_in(&cook(dir)),
            Err(NotReady::Behind {
                target: "main".into(),
                by: "1".into()
            })
        );
        assert_eq!(
            git_in(dir, &["rev-parse", "dana/feature"]),
            before,
            "read only"
        );
        // No base recorded: nothing to compare against.
        let mut no_base = cook(dir);
        no_base.extra.remove("base");
        assert_eq!(check_in(&no_base), Err(NotReady::Unrecorded("base")));
        let mut gone = cook(dir);
        gone.extra.insert("base".into(), "nowhere".into());
        assert_eq!(check_in(&gone), Err(NotReady::NoTarget("nowhere".into())));
    }

    fn seen(state: TaskState, rex: &str, result: Mark) -> Observation {
        Observation {
            state,
            cause: Cause::RexStatus(rex.into()),
            result,
        }
    }

    #[test]
    fn a_recorded_turn_end_outranks_only_a_lagging_working_status() {
        let working = |result| seen(TaskState::Working, "working", result);
        // Rex's own word is enough, turn recorded or not.
        assert!(finished(&seen(TaskState::Done, "idle", Mark::Final), false));
        // The hook ran before Rex noticed the end.
        assert!(finished(&working(Mark::Final), true));
        assert!(!finished(&working(Mark::Final), false), "a turn is on");
        for result in [Mark::Missing, Mark::Draft, Mark::BeforeNewWork] {
            assert!(!finished(&working(result), true), "{result}");
        }
        let blocked = seen(
            TaskState::Blocked("permission".into()),
            "blocked",
            Mark::Final,
        );
        assert!(!finished(&blocked, true));
        assert!(!finished(
            &seen(TaskState::Failed, "error", Mark::Final),
            true
        ));
    }

    #[test]
    fn a_turn_is_over_only_once_its_own_end_is_recorded() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("acme-1").unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&id);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let put = |file: &str, text: &str| {
            std::fs::write(dir.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
        };
        assert!(!turn_over(&home, &id), "no turn ended yet");
        put(
            "turn.json",
            r#"{"at":"2026-12-22T10:00:05.000Z","message":"Done."}"#,
        );
        assert!(turn_over(&home, &id), "no prompt recorded");
        put("prompt.at", "2026-12-22T10:00:01.000Z");
        assert!(turn_over(&home, &id));
        put("prompt.at", "2026-12-22T10:00:05.001Z");
        assert!(!turn_over(&home, &id), "a turn started since");
    }

    #[test]
    fn an_older_check_cannot_clear_a_newer_mark() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (dir, _, _) = signed_repo(tmp.path());
        let home = Home::new(tmp.path().join("home"));
        let cook = cook(&dir);
        let id = cook.id.clone();
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let (looked, look_done) = mpsc::channel();
        let (go_on, wait) = mpsc::channel::<()>();
        std::thread::scope(|s| {
            // Looks while the cook works, and is slow to go on.
            let older = s.spawn(|| {
                mark(&home, &id, move |_| {
                    let _ = looked.send(());
                    let _ = wait.recv();
                    Ok(seen(TaskState::Working, "working", Mark::Final))
                })
            });
            look_done.recv().unwrap_or_else(|e| unreachable!("{e}"));
            // Nobody can mark the record between its look and its write.
            assert!(
                home.try_lock(Duration::ZERO)
                    .is_ok_and(|held| held.is_none())
            );
            let newer = s.spawn(|| {
                mark(&home, &id, |_| {
                    Ok(seen(TaskState::Done, "idle", Mark::Final))
                })
            });
            let _ = go_on.send(());
            let older = older.join().ok().and_then(Result::ok);
            assert!(matches!(older, Some((_, Err(NotReady::Unfinished(_))))));
            let newer = newer.join().ok().and_then(Result::ok);
            assert!(matches!(newer, Some((_, Ok(_)))));
        });
        let head = git_in(&dir, &["rev-parse", "dana/feature"]);
        let saved = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(saved.extra_str(READY_HEAD), Some(head));
    }

    /// A finished cook in a house of its own, and how to look at it once its
    /// report says `text`.
    fn reporting(tmp: &Path) -> (Home, TaskMeta, impl Fn(&str) -> Result<Ready, NotReady>) {
        let (dir, _, _) = signed_repo(tmp);
        let home = Home::new(tmp.join("home"));
        let cook = cook(&dir);
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let (h, id) = (home.clone(), cook.id.clone());
        let look = move |text: &str| {
            std::fs::write(dir.join(kitchn_core::COOK_REPORT), text)
                .unwrap_or_else(|e| unreachable!("{e}"));
            mark(&h, &id, |_| Ok(seen(TaskState::Done, "idle", Mark::Final)))
                .unwrap_or_else(|e| unreachable!("{e:#}"))
                .1
        };
        (home, cook, look)
    }

    #[test]
    fn a_blocked_report_is_ready_for_nothing_until_a_later_one_is_done() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook, look) = reporting(tmp.path());
        let saved = || home.load(&cook.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(look("Outcome: done\n").is_ok());
        assert_eq!(
            shown(&home, &saved(), &TaskState::Done),
            Some(ReadyFor::Landing)
        );

        // Same branch, same head: only the report changed.
        std::fs::write(
            cook.worktree
                .clone()
                .unwrap_or_default()
                .join(kitchn_core::COOK_REPORT),
            "Outcome: blocked\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            shown(&home, &saved(), &TaskState::Done),
            None,
            "not even before kitchn ready looks again"
        );
        assert!(matches!(
            look("Outcome: blocked\n"),
            Err(NotReady::Blocked(_))
        ));
        assert_eq!(saved().extra_str(READY_HEAD), None, "the mark is dropped");
        let after = saved().extra_str(BLOCKED_REPORT);
        assert!(after.is_some());

        assert!(look("Outcome: blocked\n\n## Later\nOutcome: done\n").is_ok());
        assert_eq!(
            shown(&home, &saved(), &TaskState::Done),
            Some(ReadyFor::Landing)
        );
        // A head told before the cook was blocked is news again after it.
        let of = |after: Option<&str>| {
            key(&cook.id, "0123", &BTreeSet::new(), None, after)
                .unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        assert_ne!(of(None), of(after.as_deref()));
    }

    #[test]
    fn every_other_final_report_leaves_it_to_the_branch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (_, _, look) = reporting(tmp.path());
        for text in [
            "Outcome: done\n",
            "Outcome: partial (one left)\n",
            "Outcome: superseded by the plan\n",
            "# Report\nAll built.\n",
        ] {
            assert!(look(text).is_ok(), "{text}");
        }
    }

    #[test]
    fn a_blocked_report_is_told_once_and_a_changed_one_again() {
        let id = TaskId::new("acme-1").unwrap_or_else(|e| unreachable!("{e}"));
        let report = |text: &str| Report {
            path: "/w/.kr-report.md".into(),
            text: text.into(),
        };
        let key = |text| blocked_key(&id, &report(text)).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(key("Outcome: blocked"), key("Outcome: blocked"));
        assert_ne!(key("Outcome: blocked"), key("Outcome: blocked\nNo access"));
        assert_eq!(
            blocked_line(&id, &report("Outcome: blocked")),
            "kitchn: acme-1 is blocked, its report says: nothing of it is ready. Read /w/.kr-report.md, then give it its next order (kitchn tell acme-1) or bring it to the owner with kitchn ask."
        );
    }

    #[test]
    fn a_notice_holds_only_while_its_cook_is_as_it_said() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook, look) = reporting(tmp.path());
        let id = &cook.id;
        let wt = cook.worktree.clone().unwrap_or_default();
        let head = look("Outcome: done\n")
            .unwrap_or_else(|e| unreachable!("{e}"))
            .head;
        let ready = Said::Ready { head: head.clone() };
        let now = |said: &Said| outdated(&home, id, said);
        assert_eq!(now(&ready), None);
        assert_eq!(now(&Said::Blocked), Some(Outdated::Unblocked));

        // A tab tidy closed says nothing of the work.
        let set = |change: &dyn Fn(&mut TaskMeta)| {
            home.update(id, |m| change(m))
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        set(&|m| {
            m.extra
                .insert("closed_at".into(), "2026-12-25T10:00:00Z".into());
        });
        assert_eq!(now(&ready), None);

        let report = wt.join(kitchn_core::COOK_REPORT);
        std::fs::write(&report, "Outcome: blocked\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(now(&ready), Some(Outdated::Blocked));
        assert_eq!(now(&Said::Blocked), None);
        // At work again, at the same head.
        std::fs::write(&report, "Outcome: draft\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(now(&ready), Some(Outdated::Draft));
        assert_eq!(now(&Said::Blocked), Some(Outdated::Unblocked));

        // No report, or one that does not read, decides nothing.
        std::fs::remove_file(&report).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((now(&ready), now(&Said::Blocked)), (None, None));
        let collected = home.task_dir(id).join(Role::Cook.output_file());
        std::fs::create_dir(&collected).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(kitchn_core::cook_report(&home, &cook).is_err());
        assert_eq!((now(&ready), now(&Said::Blocked)), (None, None));

        git_in(&wt, &["commit", "-q", "--allow-empty", "-m", "fix: size"]);
        let next = git_in(&wt, &["rev-parse", "HEAD"]);
        assert_eq!(now(&ready), Some(Outdated::Moved(next)));
        // A branch git cannot read decides nothing.
        set(&|m| m.branch = Some("dana/none".into()));
        assert_eq!(now(&ready), None);

        set(&|m| {
            m.done = Some(kitchn_core::MarkedDone {
                at: "2026-12-25T10:00:00Z".into(),
                why: "landed".into(),
            });
        });
        for said in [&ready, &Said::Blocked] {
            assert_eq!(now(said), Some(Outdated::Done));
        }
        set(&|m| {
            m.done = None;
            m.released_at = Some("2026-12-25T10:00:00Z".into());
        });
        assert_eq!(now(&ready), Some(Outdated::Released));
        let gone = TaskId::new("acme-2").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(outdated(&home, &gone, &ready), Some(Outdated::Gone));
        std::fs::write(home.task_dir(id).join("meta.json"), "{ torn")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(now(&ready), None, "an unreadable record");
    }

    #[test]
    fn a_job_recorded_between_the_mark_and_the_line_holds_it_back() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (dir, _, _) = signed_repo(tmp.path());
        let home = Home::new(tmp.path().join("home"));
        let cook = cook(&dir);
        let id = cook.id.clone();
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let marked = || {
            mark(&home, &id, |_| {
                Ok(Observation {
                    state: TaskState::Done,
                    // No tab: a job's end has nobody to be told to.
                    cause: Cause::PaneGone,
                    result: Mark::Final,
                })
            })
            .ok()
            .and_then(|(_, ready)| ready.ok())
            .unwrap_or_else(|| unreachable!("not ready"))
        };
        let head = marked().head;
        let lines = std::cell::Cell::new(0);
        let send = || {
            unless_job_runs(&home, &id, &head, || {
                lines.set(lines.get() + 1);
                Ok(Notice::Told)
            })
            .unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        let (job, mut child) = crate::jobs::start_in(
            &home,
            id.clone(),
            Some("check"),
            crate::jobs::JobRun {
                log: Path::new("check.log"),
                cwd: tmp.path(),
                command: &["sleep".to_owned(), "300".to_owned()],
            },
            crate::job_log::Watch::default(),
            None,
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        let refused = send();
        let saved = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        // Ended before any assertion: nothing outlives a failure.
        crate::repo::run("kill", &["-KILL", "--", &format!("-{}", job.pgid)], None)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        let _ = child.wait();
        let pending = Pending::Job {
            id: job.id,
            name: "check".into(),
        };
        assert_eq!(refused, Err(pending.clone()));
        assert_eq!(lines.get(), 0, "no line");
        assert_eq!(saved.extra_str(READY_HEAD), None, "the mark is dropped");
        assert_eq!(waits(&saved), Some(pending));

        // Nothing runs any more: marked again, the line goes.
        assert_eq!(marked().head, head);
        assert_eq!(send(), Ok(Notice::Told));
        assert_eq!(lines.get(), 1);
        let saved = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(saved.extra_str(READY_HEAD), Some(head.clone()));
        assert_eq!(waits(&saved), None);
    }

    #[test]
    fn a_stacked_branch_goes_on_top_of_every_pull_request_below() {
        let on = |below: &[u64]| {
            Pull::Stacked {
                base: "dana/lower".into(),
                below: below.to_vec(),
                branch: "dana/upper".into(),
            }
            .to_string()
        };
        assert_eq!(
            on(&[5, 7]),
            "It is stacked on #7: open the pull request of dana/upper with kitchn pr open --base dana/lower, then gh stack link 5 7 dana/upper"
        );
        assert_eq!(
            on(&[]),
            "It is stacked on dana/lower, which has no open pull request kitchn knows: open that one first, then this one with kitchn pr open --base dana/lower, and gh stack link dana/lower dana/upper"
        );
    }

    #[test]
    fn a_result_says_why_nobody_was_told() {
        let skipped = |why| Outcome::Skipped(why).to_string();
        assert_eq!(
            skipped(NotReady::Unfinished(seen(
                TaskState::Working,
                "working",
                Mark::Draft
            ))),
            "not ready to land: it is working (rex status working, draft report)"
        );
        assert_eq!(
            skipped(NotReady::Behind {
                target: "origin/main".into(),
                by: "2".into()
            }),
            "not ready to land: origin/main has 2 commit(s) its branch lacks"
        );
        assert_eq!(
            Outcome::Ready {
                head: "0123456789abcdef".into(),
                way: Way::Land,
                notice: Notice::Queued
            }
            .to_string(),
            "ready to land at 01234567: notice waits in the sous-chef's outbox"
        );
        assert_eq!(
            Outcome::Ready {
                head: "0123456789abcdef".into(),
                way: Way::Held(12),
                notice: Notice::Needless
            }
            .to_string(),
            "pull request #12 holds 01234567: nobody told"
        );
        assert_eq!(
            Outcome::Blocked(Notice::Told).to_string(),
            "blocked, its report says: sous-chef told"
        );
    }

    #[test]
    fn the_notice_names_the_head_target_and_identity_once_per_head() {
        let meta = cook(Path::new("/w"));
        let ready = Ready {
            head: "0123456789abcdef0123456789abcdef01234567".into(),
            target: "origin/main".into(),
            target_sha: "f".repeat(40),
            commits: 3,
            email: "dana@acme.test".into(),
            to_sign: false,
        };
        assert_eq!(
            line(&meta, &ready, &Way::Land).as_deref(),
            Some(
                "kitchn: acme-1 is ready to land: dana/feature at 01234567 fast-forwards origin/main, 3 commits by dana@acme.test, its last order done. Take it through kitchn land now; kitchn lands nothing on its own."
            )
        );
        let unsigned = Ready {
            to_sign: true,
            ..ready.clone()
        };
        let sign = "its last order done. Not signed yet: once reviewed, kitchn fold acme-1 signs it. Then: ";
        for way in [Way::Land, Way::Change(Pull::New)] {
            let text = line(&meta, &unsigned, &way).unwrap_or_default();
            assert!(text.contains(sign), "{text}");
        }
        let rebase = line(&meta, &unsigned, &Way::Rebase("#7 moved".into())).unwrap_or_default();
        assert!(
            !rebase.contains("kitchn fold"),
            "the rebase first: {rebase}"
        );
        let pull = |p: Pull| line(&meta, &ready, &Way::Change(p)).unwrap_or_default();
        assert_eq!(
            pull(Pull::New),
            "kitchn: acme-1 is ready for its pull request: dana/feature at 01234567 fast-forwards origin/main, 3 commits by dana@acme.test, its last order done. Open or update its pull request; kitchn pushes nothing on its own."
        );
        let at = pull(Pull::At {
            number: 12,
            state: ChangeState::Merged,
        });
        assert!(
            at.contains("its pull request (#12 is merged, without this work);"),
            "{at}"
        );
        let unread = pull(Pull::Unread {
            number: 12,
            why: "no answer".into(),
        });
        assert!(
            unread.contains("(#12, which kitchn could not read: no answer)"),
            "{unread}"
        );
        for text in [pull(Pull::New), at, unread] {
            assert!(!text.contains("kitchn land"), "{text}");
        }
        assert_eq!(line(&meta, &ready, &Way::Held(12)), None);
        let unknown = line(&meta, &ready, &Way::Unknown("no answer".into())).unwrap_or_default();
        assert!(
            unknown.contains("if origin/main takes only those (kitchn could not tell: no answer)"),
            "{unknown}"
        );
        let id = meta.id.clone();
        let of = |head: &str, pulls: &[u64]| {
            key(&id, head, &pulls.iter().copied().collect(), None, None)
                .unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        assert_eq!(of(&ready.head, &[]), of(&ready.head, &[]));
        assert_ne!(of(&ready.head, &[]), of("other", &[]));
        // A new overlap is another notice, whatever order they are found in.
        assert_ne!(of(&ready.head, &[]), of(&ready.head, &[7]));
        assert_ne!(of(&ready.head, &[7]), of(&ready.head, &[7, 8]));
        assert_eq!(of(&ready.head, &[8, 7]), of(&ready.head, &[7, 8]));
    }

    #[test]
    fn the_way_on_follows_the_pull_request_and_the_targets_rules() {
        use crate::change_work::fake::github;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let wt = tmp.path().join("wt");
        std::fs::create_dir(&wt).unwrap_or_else(|e| unreachable!("{e}"));
        repo(&wt, "dana@acme.test");
        std::fs::write(wt.join("x.txt"), "x").unwrap_or_else(|e| unreachable!("{e}"));
        git_in(&wt, &["add", "x.txt"]);
        git_in(&wt, &["commit", "-q", "-m", "feat: a file"]);
        let mut meta = cook(&wt);
        let head = git_in(&wt, &["rev-parse", "dana/feature"]);
        let main = git_in(&wt, &["rev-parse", "main"]);
        git_in(&wt, &["update-ref", "refs/remotes/origin/main", &main]);
        let ready = Ready {
            head: head.clone(),
            target: "origin/main".into(),
            target_sha: main.clone(),
            commits: 1,
            email: "dana@acme.test".into(),
            to_sign: false,
        };
        let at = |pr_head: &str, state, meta: &TaskMeta| {
            way(&home, &github(tmp.path(), state, pr_head, ""), meta, &ready)
        };
        // Found by its branch, then named in its record.
        assert_eq!(at(&head, ChangeState::Open, &meta), Way::Held(12));
        meta.pr = Some(12);
        assert_eq!(at(&head, ChangeState::Merged, &meta), Way::Held(12));
        assert_eq!(
            at(&main, ChangeState::Open, &meta),
            Way::Change(Pull::At {
                number: 12,
                state: ChangeState::Open
            })
        );
        meta.pr = Some(13);
        assert!(matches!(
            at(&head, ChangeState::Open, &meta),
            Way::Change(Pull::Unread { number: 13, .. })
        ));
        // No pull request, and no branch to find one by: the rules decide.
        meta.pr = None;
        meta.branch = None;
        let ruled = |on: bool| {
            let rules = format!(
                "{{\"data\":{{\"repository\":{{\"ref\":{{\"branchProtectionRule\":{{\"requiresApprovingReviews\":{on}}},\"rules\":null}}}}}}}}"
            );
            way(
                &home,
                &github(tmp.path(), ChangeState::Open, &head, &rules),
                &meta,
                &ready,
            )
        };
        assert_eq!(ruled(true), Way::Change(Pull::New));
        assert_eq!(ruled(false), Way::Land);
        assert!(matches!(
            at(&head, ChangeState::Open, &meta),
            Way::Unknown(_)
        ));
        let local = CodeHost::Local { name: "app".into() };
        assert_eq!(way(&home, &local, &meta, &ready), Way::Land);
    }

    #[test]
    fn only_the_head_judged_is_marked_with_how_it_goes_on() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let mut meta = cook(Path::new("/w"));
        meta.extra.insert(READY_HEAD.into(), "h2".into());
        meta.extra.insert(READY_TARGET.into(), "t".into());
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let after = |head: &str, to| {
            goes_on(&home, &meta.id, head, to).unwrap_or_else(|e| unreachable!("{e:#}"));
            let m = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
            shown_with(&m, &TaskState::Done, |_| Some(("h2".into(), "t".into())))
        };
        let landing = Some(ReadyFor::Landing);
        let pull = Some(ReadyFor::PullRequest);
        assert_eq!(after("h1", pull), landing, "h2 was marked since");
        assert_eq!(after("h1", None), landing);
        assert_eq!(after("h2", pull), pull);
        assert_eq!(after("h2", None), None, "its pull request holds it");
    }

    #[test]
    fn the_board_shows_it_only_while_branch_and_target_stay_put() {
        let mut meta = cook(Path::new("/w"));
        let at = |h: &str, t: &str| {
            let (h, t) = (h.to_owned(), t.to_owned());
            move |_: &TaskMeta| Some((h, t))
        };
        assert!(
            shown_with(&meta, &TaskState::Done, at("h", "t")).is_none(),
            "no mark"
        );
        meta.extra.insert(READY_HEAD.into(), "h".into());
        meta.extra.insert(READY_TARGET.into(), "t".into());
        assert_eq!(
            shown_with(&meta, &TaskState::Done, at("h", "t")),
            Some(ReadyFor::Landing)
        );
        assert!(
            shown_with(&meta, &TaskState::Done, at("h2", "t")).is_none(),
            "branch moved"
        );
        assert!(
            shown_with(&meta, &TaskState::Done, at("h", "t2")).is_none(),
            "target moved"
        );
        assert!(
            shown_with(&meta, &TaskState::Done, |_| None).is_none(),
            "unreadable"
        );
        assert!(
            shown_with(&meta, &TaskState::Working, at("h", "t")).is_none(),
            "new work"
        );
        meta.done = Some(kitchn_core::MarkedDone {
            at: "2026-12-21T10:00:00Z".into(),
            why: "landed".into(),
        });
        assert!(
            shown_with(&meta, &TaskState::Done, at("h", "t")).is_none(),
            "settled"
        );
    }
}
