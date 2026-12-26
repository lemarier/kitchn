//! `kitchn dishwash`: release finished tasks and move their worktrees to
//! the trash, only with proof that nothing in them would be lost. Nothing in
//! kitchn deletes a `refs/kitchn/kept/` pin. Only `--empty` (`git worktree
//! remove`) and `--trim` (`cargo clean`, `node_modules/`) delete from the
//! trash (`dishwash/empty.rs`), each only on the owner's command.
//!
//! A task is kept while its worker is not done or failed (a task whose pane
//! has not opened yet is starting), while a background job of its own or in
//! its worktree runs (`kitchn job`), while it is protected (`kitchn protect
//! --off` lifts that), and while the worktree it would move has uncommitted
//! or untracked changes, commits not proven safe elsewhere, or a Git lock
//! (`git worktree lock`). The commit check runs for every role, since an
//! inspection shares its cook's worktree. The proof is the set of refs that
//! contain HEAD:
//!
//! - with an `origin` remote, branch tips origin lists now (`git ls-remote`);
//!   a tracking ref left from an earlier fetch proves nothing. A remote that
//!   does not answer keeps the task. A squash merge leaves the commits on no
//!   branch, so a pull request that merged or closed at a head holding
//!   HEAD's work proves them too, even rebased (`change_work`; `changes_of`
//!   asks before anything is judged);
//! - without one (a cook started in a repository with no remote), another
//!   branch, a remote-tracking branch or a tag, never the worktree's own
//!   branch, so the task stays until merged.
//!
//! A preview reads each worktree, origin and pull request once and side by
//! side, and moves nothing. A confirmed run shares no such answer: it reads
//! them for each task, and again before each move.
//!
//! Tasks that share a worktree are planned together. When every user of a
//! worktree is in the run and finished, one of them (the cook, else the first)
//! owns the decision: the others are released and the owner is judged as the
//! worktree's last user, so the worktree is either moved or keeps an open
//! owner. A run given task ids also takes the inspections of those tasks that
//! are in their worktree, and leaves them alone when their task stays; a
//! running one keeps the worktree. A released task whose worktree still
//! exists and no open task uses is judged again, so such a worktree is never
//! left behind. Any task folder or worktree path that cannot be read keeps
//! every worktree.
//!
//! The preview writes nothing in kitchn's home: it reads worker output where
//! it is. In each repository it only adds objects (origin's tips, a pull
//! request's head, a merge tried in memory), with no tags and no ref written.
//!
//! `--confirm` judges the tasks with no lock, then releases them one by one.
//! Per task it does the slow work first, still with no lock (origin asked
//! again, the worker's files copied aside). Then it takes the house lock
//! ([`Home::lock`]) for that task alone, as answers and orders wait for it.
//! Every command that launches a worker or changes protection takes it
//! around its record save, so under it one last check holds until the
//! release is done: the record reread and still the one judged, the worker
//! observed idle (an unclear Rex answer keeps it), no job, no other user, the
//! same checkout and proof, the worker's files as copied. Two passes at once
//! take turns task by task: the second finds a task the first released, and
//! says so. Then, in order:
//!
//! 1. HEAD is pinned: `refs/kitchn/kept/<task>-<time>` (`git update-ref
//!    --no-deref`, never moving an existing ref) names its commit (the reflog
//!    message names the branch). A pin that cannot be made keeps the task;
//! 2. the pane is closed;
//! 3. `git worktree move <worktree> <home>/trash/<task>-<time>`: the checkout
//!    with its branch, build output and ignored files, all intact. The record
//!    gets `trashed_at` and `trash_path`.
//!
//! To restore a trashed worktree: `kitchn dishwash --restore <task>`, then
//! `kitchn reopen <task>` for a cook. Its pin stays.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, Rex, RexCli, Role, TaskId, TaskMeta, TaskState, observe, stage};

use crate::change_head::ChangeState;
use crate::change_work::{Files, Standing, Tips};
use crate::code_host::CodeHost;
use crate::launch::{kitchn_exe, spawn_detached};
use crate::pane_lock::LineLock;
use crate::repo::{self, Repo};
use crate::util::{now_utc, say, side_by_side};

mod empty;
pub use empty::{Build, build_output, empty, size_of, trash_line, trim, trim_build};

/// Why a task stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keep {
    /// Its worker is still working, starting or waiting on someone.
    Worker(TaskState),
    /// The owner protected it.
    Protected,
    /// Its worktree has uncommitted or untracked changes.
    Dirty,
    /// Its `origin` did not answer, so nothing proves its commits are there.
    Unreachable,
    /// Commits that are not on a branch of `origin`.
    Unpushed(u64),
    /// Commits that are not on origin, and its pull request ended without
    /// them.
    PastChange {
        /// How many.
        ahead: u64,
        /// The pull request.
        number: u64,
        /// Merged or closed.
        state: ChangeState,
    },
    /// Commits that are not on origin, and its pull request, which may hold
    /// them, could not be read.
    ChangeUnread {
        /// How many.
        ahead: u64,
        /// Why it was not read.
        why: String,
    },
    /// No `origin`: commits on no other branch, remote-tracking branch or tag.
    Unshared(u64),
    /// Git or the file system could not answer; nothing is proven.
    Unknown(String),
    /// A task record could not be read, so nothing proves no other task uses
    /// the worktree.
    Unreadable(String),
    /// Another open task uses the worktree now.
    InUse(TaskId),
    /// Something the plan relied on changed before the effect.
    Changed(&'static str),
    /// Git has the worktree locked (`git worktree lock`).
    Locked,
    /// Rex did not answer clearly about its pane.
    Rex(String),
    /// Another kitchn is giving it a line.
    Typing,
    /// Its HEAD could not be pinned before the effects.
    Unpinned(String),
    /// Moving the worktree to the trash failed; it is where it was.
    NotMoved(String),
    /// A background job of the task, or in its worktree, runs (or the
    /// jobs could not be read).
    Job(String),
}

impl fmt::Display for Keep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Worker(state) => write!(f, "worker is {state}"),
            Self::Protected => f.write_str("protected until you decide on it"),
            Self::Dirty => f.write_str("worktree has uncommitted or untracked changes"),
            Self::Unreachable => f.write_str("cannot reach origin to prove commits are pushed"),
            Self::Unpushed(n) => write!(f, "{n} commit(s) not on origin"),
            Self::PastChange {
                ahead,
                number,
                state,
            } => write!(
                f,
                "{ahead} commit(s) not on origin, and PR #{number} is {state} without this work"
            ),
            Self::ChangeUnread { ahead, why } => write!(
                f,
                "{ahead} commit(s) not on origin, and its PR could not be read: {why}"
            ),
            Self::Unshared(n) => write!(f, "{n} commit(s) on no other branch (no origin remote)"),
            Self::Unknown(why) => write!(f, "could not prove the work is safe: {why}"),
            Self::Unreadable(why) => {
                write!(
                    f,
                    "a task record is unreadable, it may use this worktree: {why}"
                )
            }
            Self::InUse(other) => write!(f, "{other} uses the worktree"),
            Self::Changed(what) => write!(f, "{what} changed since it was judged"),
            Self::Locked => f.write_str("git has the worktree locked (git worktree unlock)"),
            Self::Rex(why) => write!(f, "Rex did not answer clearly about its pane: {why}"),
            Self::Typing => f.write_str("another kitchn is giving it a line"),
            Self::Unpinned(why) => write!(f, "could not pin its HEAD: {why}"),
            Self::NotMoved(why) => write!(f, "could not move the worktree to the trash: {why}"),
            Self::Job(why) => f.write_str(why),
        }
    }
}

/// A ref that contains a worktree's HEAD, with the commit it pointed at.
pub type Proof = Vec<(String, String)>;

/// A pull request that ended holding a worktree's work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landed {
    /// Its number.
    number: u64,
    /// The commit it ended at.
    change_head: String,
    /// The worktree's HEAD it was compared with: the pull request holds its work.
    head: String,
}

/// What a task's pull request says of its worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChangeProof {
    /// It ended holding the work.
    Holds(Landed),
    /// It ended without it.
    Past {
        /// Its number.
        number: u64,
        /// Merged or closed.
        state: ChangeState,
    },
    /// It could not be read.
    Unread(String),
}

/// What proves a worktree's HEAD safe.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Evidence {
    /// Branches origin listed.
    Origin,
    /// Local refs.
    Local,
    /// A pull request that ended with its files.
    Change(Landed),
}

/// A worktree to remove: the checkout judged in it and the refs that
/// contain its HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// The worktree.
    pub worktree: PathBuf,
    /// Its HEAD when judged.
    pub head: String,
    /// The checkout judged: git dir, branch, HEAD.
    checkout: Checkout,
    /// What kind of proof it is.
    evidence: Evidence,
    /// The refs (name, commit) that contained HEAD, sorted; for a pull
    /// request, its number and head.
    pub proof: Proof,
}

/// What dishwash does with a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// It stays, with the reason.
    Keep(Keep),
    /// The task is released; its worktree stays because another task uses it.
    ReleaseShared {
        /// The other task.
        with: TaskId,
    },
    /// The task is released and its worktree removed, when there is one on disk.
    Release {
        /// What to remove; `None` when the task has no worktree or it is gone.
        remove: Option<Removal>,
    },
}

/// What a worktree path is on disk: nothing, or a resolved directory and
/// the git dir Git sees there.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    /// Nothing exists at the path.
    Absent,
    /// A directory.
    At {
        /// `fs::canonicalize`d.
        path: PathBuf,
        /// `git rev-parse --absolute-git-dir` there, when it is in a checkout.
        git_dir: Option<String>,
    },
}

/// What `p` is; `Keep::Unknown` when it cannot be resolved.
fn place_of(p: &Path) -> std::result::Result<Place, Keep> {
    let path = match std::fs::canonicalize(p) {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Place::Absent),
        Err(e) => return Err(Keep::Unknown(format!("resolving {}: {e}", p.display()))),
    };
    let git_dir = match git(&path, &["rev-parse", "--absolute-git-dir"])? {
        (Some(0), out) => Some(out.trim().to_owned()),
        _ => None,
    };
    Ok(Place::At { path, git_dir })
}

/// Whether two places are one worktree: the same directory, or the same
/// git dir. Nothing is the same as an absent path.
fn same_place(a: &Place, b: &Place) -> bool {
    match (a, b) {
        (
            Place::At {
                path: pa,
                git_dir: ga,
            },
            Place::At {
                path: pb,
                git_dir: gb,
            },
        ) => pa == pb || (ga.is_some() && ga == gb),
        (Place::Absent, _) | (_, Place::Absent) => false,
    }
}

/// Answers read once per key, by whichever thread asks first; the others
/// wait for that one, and other keys are read meanwhile.
#[derive(Debug)]
struct Once<K, T>(Mutex<BTreeMap<K, Arc<OnceLock<T>>>>);

impl<K, T> Default for Once<K, T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Ord, T: Clone> Once<K, T> {
    fn get(&self, key: K, read: impl FnOnce() -> T) -> T {
        let slot = {
            let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(known.entry(key).or_default())
        };
        slot.get_or_init(read).clone()
    }
}

/// [`place_of`] for each path once per run.
#[derive(Debug, Default, Clone)]
struct Places(Arc<Once<PathBuf, std::result::Result<Place, Keep>>>);

impl Places {
    fn of(&self, p: &Path) -> std::result::Result<Place, Keep> {
        self.0.get(p.to_path_buf(), || place_of(p))
    }

    /// Whether `a` and `b` name one worktree, by identity, never by
    /// spelling alone; `Err` when either cannot be resolved.
    fn same(&self, a: &Path, b: &Path) -> std::result::Result<bool, Keep> {
        Ok(a == b || same_place(&self.of(a)?, &self.of(b)?))
    }
}

/// A checkout's repository (its common git dir), the URL of its origin, and
/// the worktree when that URL is [`relative`]: it leads elsewhere from each.
type OriginKey = (String, String, Option<PathBuf>);

/// Whether git reads `url` as a path from the worktree it runs in: not an
/// absolute path, `scheme://…` or `host:path` (a colon before any slash).
fn relative(url: &str) -> bool {
    !url.starts_with('/') && !url.split('/').next().is_some_and(|s| s.contains(':'))
}

/// A worktree's checkout and [`proof_refs`], or why it stays.
type Settled = std::result::Result<(Checkout, bool, Proof), Keep>;

/// How worktrees and the branches their origins have now are read.
#[derive(Debug, Default, Clone)]
enum Reads {
    /// Anew each time: a run that moves worktrees.
    #[default]
    Anew,
    /// Once each: a preview, which moves nothing.
    Once(Arc<Known>),
}

/// What a preview has read: each worktree once, and each repository's origin
/// once, its answer (or that it gave none) taken for every worktree of it,
/// and each cook's pull request once, for the cook and its inspections.
#[derive(Debug, Default)]
struct Known {
    settled: Once<PathBuf, Settled>,
    tips: Once<OriginKey, std::result::Result<Proof, Keep>>,
    changes: Once<TaskId, Option<ChangeProof>>,
}

impl Reads {
    /// [`settle`] of `wt`.
    fn settled(&self, wt: &Path) -> Settled {
        match self {
            Self::Anew => settle(wt, self),
            Self::Once(known) => known.settled.get(wt.to_path_buf(), || settle(wt, self)),
        }
    }

    /// What `cook`'s pull request says, as `read` finds it.
    fn change(
        &self,
        cook: &TaskMeta,
        read: impl FnOnce() -> Option<ChangeProof>,
    ) -> Option<ChangeProof> {
        match self {
            Self::Anew => read(),
            Self::Once(known) => known.changes.get(cook.id.clone(), read),
        }
    }

    /// The branch tips of `wt`'s origin, their objects fetched.
    fn tips(&self, wt: &Path) -> std::result::Result<Proof, Keep> {
        match self {
            Self::Anew => origin_tips(wt),
            Self::Once(known) => {
                let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
                let url = git_ok(wt, &["remote", "get-url", "origin"])?;
                let from = relative(&url).then(|| wt.to_path_buf());
                let key = (git_ok(wt, &common)?, url, from);
                known.tips.get(key, || origin_tips(wt))
            }
        }
    }
}

/// How many tasks are read side by side: what each waits for is mostly its
/// remote and its code host, and the rest must not load the machine.
const SIDE_BY_SIDE: usize = 8;

/// The users of worktrees: open tasks, and released tasks the owner
/// protected (a protection keeps the worktree whatever its task's state).
#[derive(Debug, Default, Clone)]
pub struct Inventory {
    /// The open and the protected records.
    pub open: Vec<TaskMeta>,
    /// Why the others could not.
    pub unreadable: Vec<String>,
    /// What the tasks' pull requests say, read before the run.
    changes: BTreeMap<TaskId, ChangeProof>,
    /// Worktree identities, resolved once.
    places: Places,
    /// How worktrees and their origins are read.
    reads: Reads,
}

impl Inventory {
    /// Every task record: the users, the other released records, and why
    /// some could not be read.
    fn scan(home: &Home) -> Result<(Self, Vec<TaskMeta>)> {
        let mut inventory = Self::default();
        let mut released = Vec::new();
        for id in home.task_ids()? {
            match home.load(&id) {
                Ok(m) if m.is_open() || m.extra_str("protected_at").is_some() => {
                    inventory.open.push(m);
                }
                Ok(m) => released.push(m),
                Err(e) => inventory.unreadable.push(e.to_string()),
            }
        }
        inventory.unreadable.extend(
            home.unlisted_task_folders()?
                .into_iter()
                .map(|name| format!("tasks/{name}: its name is no task id")),
        );
        Ok((inventory, released))
    }

    /// A user of `wt` other than `except` (every task when `None`),
    /// compared by identity; `Err` when a path cannot be resolved.
    fn user_of(
        &self,
        wt: &Path,
        except: Option<&TaskId>,
    ) -> std::result::Result<Option<TaskId>, Keep> {
        for o in &self.open {
            if Some(&o.id) == except {
                continue;
            }
            if let Some(p) = o.worktree.as_deref()
                && self.places.same(p, wt)?
            {
                return Ok(Some(o.id.clone()));
            }
        }
        Ok(None)
    }

    /// Why a user of `wt` cannot be told apart from it, if one cannot.
    fn unresolved(&self, wt: &Path) -> Option<Keep> {
        self.open.iter().find_map(|o| {
            o.worktree
                .as_deref()
                .and_then(|p| self.places.same(p, wt).err())
        })
    }

    /// Whether `a` and `b` are one worktree; uncertain counts as the same.
    fn same_or_unsure(&self, a: &Path, b: &Path) -> bool {
        self.places.same(a, b).unwrap_or(true)
    }

    /// Without the tasks in `ids`.
    fn without(&self, ids: &[&TaskId]) -> Self {
        Self {
            open: self
                .open
                .iter()
                .filter(|o| !ids.contains(&&o.id))
                .cloned()
                .collect(),
            unreadable: self.unreadable.clone(),
            changes: self.changes.clone(),
            places: self.places.clone(),
            reads: self.reads.clone(),
        }
    }
}

/// The checkout a released task left in a worktree another task still used,
/// recorded in its record so a later run removes that checkout and no other.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Checkout {
    /// `git rev-parse --absolute-git-dir`.
    git_dir: String,
    /// The full branch ref, `None` when detached.
    branch: Option<String>,
    /// Its HEAD.
    head: String,
}

/// Where a released task's record keeps the [`Checkout`] it left.
pub(crate) const CHECKOUT: &str = "worktree_checkout";

/// The checkout in `wt` now.
fn checkout_of(wt: &Path) -> std::result::Result<Checkout, Keep> {
    Ok(Checkout {
        git_dir: git_ok(wt, &["rev-parse", "--absolute-git-dir"])?
            .trim()
            .to_owned(),
        branch: own_branch(wt)?,
        head: head_of(wt)?,
    })
}

/// Why the checkout `now` at a task's worktree path is not the task's, if
/// it is not. A recorded checkout (what a released task left) must match
/// exactly; a released task that recorded none proves nothing. An open
/// task's checkout must be of its repository and on its branch.
fn not_its_checkout(meta: &TaskMeta, now: &Checkout) -> Option<Keep> {
    let changed = Some(Keep::Changed("the checkout at its worktree path"));
    if let Some(recorded) = meta.extra.get(CHECKOUT) {
        return match serde_json::from_value::<Checkout>(recorded.clone()) {
            Ok(left) if left == *now => None,
            Ok(_) => changed,
            Err(e) => Some(Keep::Unknown(format!("its recorded checkout: {e}"))),
        };
    }
    if meta.released_at.is_some() {
        return Some(Keep::Unknown(
            "its record does not say which checkout it left".into(),
        ));
    }
    let common = match git_ok(
        &meta.root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ) {
        Ok(dir) => PathBuf::from(dir.trim()),
        Err(keep) => return Some(keep),
    };
    if !Path::new(&now.git_dir).starts_with(&common) {
        return changed;
    }
    if let Some(b) = &meta.branch {
        return (now.branch.as_deref() != Some(format!("refs/heads/{b}").as_str()))
            .then_some(Keep::Changed("the checkout at its worktree path"));
    }
    // A cook or an inspector: nothing more to check.
    let key = detached_commit_key(meta.role)?;
    match meta.extra_str(key) {
        // A branch there, or another commit, is a replacement.
        Some(commit) if now.branch.is_none() && now.head == commit => None,
        Some(_) => changed,
        None => Some(Keep::Unknown(format!(
            "its record does not say which commit it checked out ({key})"
        ))),
    }
}

/// Where a role that works in a detached checkout records its commit:
/// research and plans their `base`, a review its `head`. `None` for a cook
/// (on its branch), an inspector (in its subject's checkout) and an issue
/// drafter (no checkout of its own).
fn detached_commit_key(role: Role) -> Option<&'static str> {
    match role {
        Role::Commis | Role::Gardener => Some("base"),
        Role::Expediter => Some("head"),
        Role::Cook | Role::Inspector | Role::Drafter => None,
    }
}

/// Whether a worktree is there: `Ok(false)` only when the file system says
/// it does not exist; a path it cannot read is an error.
fn present(wt: &Path) -> std::result::Result<bool, Keep> {
    match std::fs::metadata(wt) {
        Ok(m) if m.is_dir() => Ok(true),
        Ok(_) => Err(Keep::Unknown(format!(
            "{} is not a directory",
            wt.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Keep::Unknown(format!("reading {}: {e}", wt.display()))),
    }
}

/// Why a task stays whatever its worktree holds.
fn gate(meta: &TaskMeta, state: &TaskState) -> Option<Keep> {
    match state {
        TaskState::Done | TaskState::Failed => {}
        TaskState::Working | TaskState::Blocked(_) | TaskState::Starting => {
            return Some(Keep::Worker(state.clone()));
        }
    }
    meta.extra_str("protected_at").map(|_| Keep::Protected)
}

/// What happens to one task in this state, given the open tasks. Runs git in
/// its worktree and asks `origin` for its branches; changes no ref.
pub fn judge(meta: &TaskMeta, state: &TaskState, inventory: &Inventory) -> Plan {
    if let Some(keep) = gate(meta, state) {
        return Plan::Keep(keep);
    }
    if let Some(wt) = meta.worktree.as_ref() {
        match inventory.user_of(wt, Some(&meta.id)) {
            Ok(Some(with)) => return Plan::ReleaseShared { with },
            Ok(None) => {}
            Err(keep) => return Plan::Keep(keep),
        }
    }
    let Some(wt) = meta.worktree.as_ref() else {
        return Plan::Release { remove: None };
    };
    match present(wt) {
        Ok(false) => return Plan::Release { remove: None },
        Ok(true) => {}
        Err(keep) => return Plan::Keep(keep),
    }
    if let Some(why) = inventory.unreadable.first() {
        return Plan::Keep(Keep::Unreadable(why.clone()));
    }
    match prove(wt, inventory.changes.get(&meta.id), &inventory.reads) {
        Ok(removal) => match not_its_checkout(meta, &removal.checkout) {
            Some(keep) => Plan::Keep(keep),
            None => Plan::Release {
                remove: Some(removal),
            },
        },
        Err(keep) => Plan::Keep(keep),
    }
}

/// Plans a run: each task with its plan, in the order to carry them out
/// (a worktree's owner after the tasks that share it with it).
pub fn plan_batch(tasks: &[(TaskMeta, TaskState)], inventory: &Inventory) -> Vec<(TaskMeta, Plan)> {
    let settled: Vec<&TaskId> = tasks
        .iter()
        .filter(|(m, s)| gate(m, s).is_none())
        .map(|(m, _)| &m.id)
        .collect();
    let owner_of = |wt: &Path| -> Option<TaskId> {
        tasks
            .iter()
            .filter(|(m, _)| {
                settled.contains(&&m.id)
                    && m.worktree
                        .as_deref()
                        .is_some_and(|p| inventory.same_or_unsure(p, wt))
            })
            .min_by_key(|(m, _)| (m.role != Role::Cook, m.id.as_str().to_owned()))
            .map(|(m, _)| m.id.clone())
    };
    let mut plans = side_by_side(tasks, SIDE_BY_SIDE, |(meta, state)| {
        let plan = match (gate(meta, state), meta.worktree.as_deref()) {
            (Some(keep), _) => Plan::Keep(keep),
            (None, None) => judge(meta, state, inventory),
            (None, Some(wt)) if let Some(keep) = inventory.unresolved(wt) => Plan::Keep(keep),
            (None, Some(wt)) => {
                let users: Vec<&TaskMeta> = inventory
                    .open
                    .iter()
                    .filter(|o| {
                        o.id != meta.id
                            && o.worktree
                                .as_deref()
                                .is_some_and(|p| inventory.same_or_unsure(p, wt))
                    })
                    .collect();
                match users.iter().find(|u| !settled.contains(&&u.id)) {
                    Some(outside) => Plan::ReleaseShared {
                        with: outside.id.clone(),
                    },
                    None => match owner_of(wt) {
                        Some(owner) if owner != meta.id => Plan::ReleaseShared { with: owner },
                        _ => {
                            let peers: Vec<&TaskId> = users.iter().map(|u| &u.id).collect();
                            judge(meta, state, &inventory.without(&peers))
                        }
                    },
                }
            }
        };
        let leaves = matches!(plan, Plan::ReleaseShared { .. });
        (!leaves, meta.clone(), plan)
    });
    // Stable: the tasks that leave their worktree to another go first, so a
    // worktree's owner is judged and released after them.
    plans.sort_by_key(|(after, _, _)| *after);
    plans.into_iter().map(|(_, m, p)| (m, p)).collect()
}

/// How long `git ls-remote` and `git fetch` may take: a stalled remote must
/// not hold up the tasks after it for ever.
const NETWORK_LIMIT: Duration = Duration::from_secs(60);

/// Runs `cmd` with `input` on its stdin: its exit code and output, or `None`
/// when writing the input, the run or reading the output went past `limit`.
/// It runs in its own process group, killed whole on expiry (git's helpers
/// such as ssh with it) and reaped.
fn run_bounded(
    cmd: &mut Command,
    input: &str,
    limit: Duration,
) -> std::io::Result<Option<(Option<i32>, String)>> {
    use std::os::unix::process::CommandExt;
    let deadline = Instant::now() + limit;
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    // Both pipes on the side, so a child that does not read its input or a
    // helper that keeps the output open cannot stall past the deadline.
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_owned();
        std::thread::spawn(move || {
            // A child that stops reading ends this with a broken pipe.
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut text = String::new();
            let read = std::io::Read::read_to_string(&mut out, &mut text).map(|_| text);
            let _ = tx.send(read);
        });
    }
    let mut out = None;
    let ended = kitchn_core::child::wait_with(&mut child, &rx, deadline, |r| out = Some(r))?;
    if let (Some(status), Some(read)) = (ended, out) {
        Ok(Some((status.code(), read?)))
    } else {
        kill_group(&mut child);
        Ok(None)
    }
}

/// Kills `child`'s process group and reaps `child`.
fn kill_group(child: &mut std::process::Child) {
    let _ = Command::new("kill")
        .arg("-KILL")
        .arg(format!("-{}", child.id()))
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

fn git_cmd(wt: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(wt)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

/// `git -C wt args`, with `input` on its stdin: its exit code and output,
/// or `Keep::Unknown` when git cannot be run.
fn git_in(
    wt: &Path,
    args: &[&str],
    input: &str,
) -> std::result::Result<(Option<i32>, String), Keep> {
    let out = git_cmd(wt, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .and_then(|mut child| {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(input.as_bytes())?;
            }
            child.wait_with_output()
        })
        .map_err(|e| Keep::Unknown(format!("running git: {e}")))?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

/// A git command that talks to origin, within [`NETWORK_LIMIT`]: its
/// output when it succeeds; `Keep::Unreachable` when it fails, cannot run
/// or runs out of time.
fn git_remote(wt: &Path, args: &[&str], input: &str) -> std::result::Result<String, Keep> {
    match run_bounded(&mut git_cmd(wt, args), input, NETWORK_LIMIT) {
        Ok(Some((Some(0), out))) => Ok(out),
        Ok(_) | Err(_) => Err(Keep::Unreachable),
    }
}

fn git(wt: &Path, args: &[&str]) -> std::result::Result<(Option<i32>, String), Keep> {
    git_in(wt, args, "")
}

/// The output of a git command that must succeed.
fn git_ok(wt: &Path, args: &[&str]) -> std::result::Result<String, Keep> {
    match git(wt, args)? {
        (Some(0), out) => Ok(out),
        (code, _) => Err(Keep::Unknown(format!(
            "git {} exited with {code:?}",
            args.join(" ")
        ))),
    }
}

/// The worktree's branch as a full ref, `None` when HEAD is detached
/// (`symbolic-ref -q` exits 1 only then). The full name: a tag named like
/// the branch would make the short one `heads/<branch>`.
fn own_branch(wt: &Path) -> std::result::Result<Option<String>, Keep> {
    match git(wt, &["symbolic-ref", "-q", "HEAD"])? {
        (Some(0), name) => Ok(Some(name.trim().to_owned())),
        (Some(1), _) => Ok(None),
        (code, _) => Err(Keep::Unknown(format!(
            "git symbolic-ref exited with {code:?}"
        ))),
    }
}

fn head_of(wt: &Path) -> std::result::Result<String, Keep> {
    Ok(git_ok(wt, &["rev-parse", "HEAD"])?.trim().to_owned())
}

/// Whether origin's branch `branch` is at the worktree's HEAD now, as
/// `git ls-remote` says; false when origin does not answer.
#[must_use]
pub fn pushed(wt: &Path, branch: &str) -> bool {
    let Ok(head) = head_of(wt) else {
        return false;
    };
    let full = format!("refs/heads/{branch}");
    git_remote(wt, &["ls-remote", "--heads", "origin", &full], "")
        .ok()
        .and_then(|out| parse_ls_remote(&out).ok())
        .is_some_and(|tips| tips.iter().any(|(name, sha)| *name == full && *sha == head))
}

/// Whether `s` is a full object name (SHA-1 or SHA-256).
fn is_object_name(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The branch tips (name, commit) in `git ls-remote --heads` output.
fn parse_ls_remote(text: &str) -> std::result::Result<Proof, Keep> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match l.split_once('\t') {
            Some((sha, name)) if is_object_name(sha) && name.starts_with("refs/heads/") => {
                Ok((name.to_owned(), sha.to_owned()))
            }
            _ => Err(Keep::Unknown(format!("unexpected ls-remote line {l:?}"))),
        })
        .collect()
}

/// What `for-each-ref` prints for [`other_refs`]: object, type, the commit
/// a tag peels to and its type, name; tab-separated.
const REF_FORMAT: &str =
    "--format=%(objectname)\t%(objecttype)\t%(*objectname)\t%(*objecttype)\t%(refname)";

/// The refs (name, commit) in [`REF_FORMAT`] output that are or peel to a
/// commit, except `own` (a full ref name). A tag of a tree or blob proves
/// nothing and is left out.
fn other_refs(text: &str, own: Option<&str>) -> std::result::Result<Proof, Keep> {
    let mut refs = Vec::new();
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        let fields: Vec<&str> = l.split('\t').collect();
        let [sha, kind, peeled, peeled_kind, name] = fields.as_slice() else {
            return Err(Keep::Unknown(format!("unexpected for-each-ref line {l:?}")));
        };
        if Some(*name) == own {
            continue;
        }
        let commit = match (*kind, *peeled_kind) {
            ("commit", _) => sha,
            ("tag", "commit") => peeled,
            _ => continue,
        };
        if !is_object_name(commit) {
            return Err(Keep::Unknown(format!("unexpected for-each-ref line {l:?}")));
        }
        refs.push(((*name).to_owned(), (*commit).to_owned()));
    }
    Ok(refs)
}

/// Each of `items` on its own line, after `prefix`.
fn lines<'a>(prefix: &str, items: impl Iterator<Item = &'a str>) -> String {
    items.fold(String::new(), |mut all, item| {
        // Writing to a String cannot fail.
        let _ = writeln!(all, "{prefix}{item}");
        all
    })
}

/// How many commits of HEAD none of `refs` reaches.
fn count_not(wt: &Path, head: &str, refs: &Proof) -> std::result::Result<u64, Keep> {
    let input = lines("^", refs.iter().map(|(_, sha)| sha.as_str()));
    match git_in(wt, &["rev-list", "--count", head, "--stdin"], &input)? {
        (Some(0), out) => out
            .trim()
            .parse()
            .map_err(|e| Keep::Unknown(format!("counting commits: {e}"))),
        (code, _) => Err(Keep::Unknown(format!("git rev-list exited with {code:?}"))),
    }
}

/// Of `refs`, those that contain `head`, sorted.
fn containing(wt: &Path, head: &str, refs: Proof) -> std::result::Result<Proof, Keep> {
    let mut proof = Vec::new();
    for (name, sha) in refs {
        match git(wt, &["merge-base", "--is-ancestor", head, &sha])?.0 {
            Some(0) => proof.push((name, sha)),
            Some(1) => {}
            code => {
                return Err(Keep::Unknown(format!(
                    "git merge-base exited with {code:?}"
                )));
            }
        }
    }
    proof.sort();
    Ok(proof)
}

/// The branch tips `wt`'s origin lists now, not tracking refs an earlier
/// fetch left, with their objects fetched to compare with: no tag and no ref
/// is written.
fn origin_tips(wt: &Path) -> std::result::Result<Proof, Keep> {
    let tips = parse_ls_remote(&git_remote(wt, &["ls-remote", "--heads", "origin"], "")?)?;
    if !tips.is_empty() {
        let input = lines("", tips.iter().map(|(_, sha)| sha.as_str()));
        let fetch = [
            "fetch",
            "-q",
            "--no-tags",
            "--no-write-fetch-head",
            "--stdin",
            "origin",
        ];
        git_remote(wt, &fetch, &input)?;
    }
    Ok(tips)
}

/// The refs a commit must be in for it to be safe: with an
/// `origin` remote, the branch tips it lists now (their objects fetched, no
/// ref written); without one, the local branches, remote-tracking branches
/// and tags except `own` (a full ref name). Read in `wt`. Whether origin
/// was used, and the refs.
fn proof_refs(
    wt: &Path,
    own: Option<&str>,
    reads: &Reads,
) -> std::result::Result<(bool, Proof), Keep> {
    let remotes = git_ok(wt, &["remote"])?;
    let with_origin = remotes.lines().any(|r| r.trim() == "origin");
    let refs = if with_origin {
        reads.tips(wt)?
    } else {
        let text = git_ok(
            wt,
            &[
                "for-each-ref",
                REF_FORMAT,
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ],
        )?;
        other_refs(&text, own)?
    };
    Ok((with_origin, refs))
}

/// The checkout of a clean, unlocked worktree, and its [`proof_refs`].
fn settle(wt: &Path, reads: &Reads) -> Settled {
    clean(wt)?;
    let checkout = checkout_of(wt)?;
    unlocked(&checkout)?;
    let (with_origin, refs) = proof_refs(wt, checkout.branch.as_deref(), reads)?;
    Ok((checkout, with_origin, refs))
}

/// The worktree's HEAD and the refs that contain it when nothing in it would
/// be lost, else why it stays. `change` is what its pull request says, used
/// only for commits origin's branches do not have.
fn prove(
    wt: &Path,
    change: Option<&ChangeProof>,
    reads: &Reads,
) -> std::result::Result<Removal, Keep> {
    let (checkout, with_origin, refs) = reads.settled(wt)?;
    let head = checkout.head.clone();
    let ahead = count_not(wt, &head, &refs)?;
    if ahead > 0 && !with_origin {
        return Err(Keep::Unshared(ahead));
    }
    if ahead > 0 {
        return match change {
            Some(ChangeProof::Holds(landed)) if landed.head == head => Ok(Removal {
                worktree: wt.to_path_buf(),
                head,
                checkout,
                proof: vec![(format!("PR #{}", landed.number), landed.change_head.clone())],
                evidence: Evidence::Change(landed.clone()),
            }),
            // Read for another HEAD: it says nothing of this one.
            Some(ChangeProof::Holds(_)) | None => Err(Keep::Unpushed(ahead)),
            Some(ChangeProof::Past { number, state }) => Err(Keep::PastChange {
                ahead,
                number: *number,
                state: *state,
            }),
            Some(ChangeProof::Unread(why)) => Err(Keep::ChangeUnread {
                ahead,
                why: why.clone(),
            }),
        };
    }
    let proof = containing(wt, &head, refs)?;
    if proof.is_empty() {
        return Err(Keep::Unknown("no ref contains HEAD".into()));
    }
    Ok(Removal {
        worktree: wt.to_path_buf(),
        head,
        checkout,
        evidence: if with_origin {
            Evidence::Origin
        } else {
            Evidence::Local
        },
        proof,
    })
}

/// The cook whose pull request holds the work in `meta`'s worktree: itself,
/// or for an inspection its subject when it left it the worktree.
fn cook_of(home: &Home, meta: &TaskMeta) -> Option<TaskMeta> {
    match meta.role {
        Role::Cook => Some(meta.clone()),
        Role::Inspector => home
            .load(meta.subject.as_ref()?)
            .ok()
            .filter(|c| c.role == Role::Cook && c.worktree == meta.worktree),
        Role::Commis | Role::Gardener | Role::Expediter | Role::Drafter => None,
    }
}

/// What the pull request of the cook in `wt` says of its HEAD, when it has
/// one that ended. `tips` are origin's branches now.
fn change_proof(
    home: &Home,
    host: &CodeHost,
    cook: &TaskMeta,
    tips: &Tips,
    wt: &Path,
) -> Option<ChangeProof> {
    let copy = crate::change_work::shared(home, host);
    let number = crate::change_work::number_of(copy.as_ref(), host, cook)?;
    let head = match head_of(wt) {
        Ok(head) => head,
        Err(keep) => return Some(ChangeProof::Unread(keep.to_string())),
    };
    let ended = |s: &Standing| s.state != ChangeState::Open && s.files == Files::Same;
    match crate::change_work::standing_from(copy.as_ref(), ended, host, number, tips, wt, &head) {
        Err(e) => Some(ChangeProof::Unread(crate::change_work::reason(&format!(
            "{e:#}"
        )))),
        Ok(s) => match (s.state, s.files) {
            (ChangeState::Open, _) => None,
            (ChangeState::Merged | ChangeState::Closed, Files::Same) => {
                Some(ChangeProof::Holds(Landed {
                    number,
                    change_head: s.head,
                    head,
                }))
            }
            (state @ (ChangeState::Merged | ChangeState::Closed), Files::Differ) => {
                Some(ChangeProof::Past { number, state })
            }
        },
    }
}

/// What the pull requests of the tasks to judge say, for those whose commits
/// origin's branches lack. Read before anything is judged, side by side: a
/// pull request that ended keeps its head, and the worktree's own HEAD is
/// compared again under the lock.
fn changes_of(
    home: &Home,
    ids: &[String],
    host_of: &(dyn Fn(&TaskMeta) -> CodeHost + Sync),
    reads: &Reads,
) -> Result<BTreeMap<TaskId, ChangeProof>> {
    let (tasks, _) = select(home, ids)?;
    let read = side_by_side(&tasks, SIDE_BY_SIDE, |meta| {
        let wt = meta.worktree.as_deref()?;
        if meta.extra_str("protected_at").is_some() || !matches!(present(wt), Ok(true)) {
            return None;
        }
        let Ok((checkout, true, tips)) = reads.settled(wt) else {
            return None;
        };
        if !count_not(wt, &checkout.head, &tips).is_ok_and(|ahead| ahead > 0) {
            return None;
        }
        let cook = cook_of(home, meta)?;
        let read = || change_proof(home, &host_of(&cook), &cook, &tips, wt);
        let proof = reads.change(&cook, read)?;
        Some((meta.id.clone(), proof))
    });
    Ok(read.into_iter().flatten().collect())
}

/// Whether Git has the checkout locked: a `locked` file in its git dir.
fn unlocked(checkout: &Checkout) -> std::result::Result<(), Keep> {
    match Path::new(&checkout.git_dir).join("locked").try_exists() {
        Ok(false) => Ok(()),
        Ok(true) => Err(Keep::Locked),
        Err(e) => Err(Keep::Unknown(format!("reading its git dir: {e}"))),
    }
}

/// Whether the worktree is clean (untracked files count, explicitly:
/// `status.showUntrackedFiles=no` would hide them).
fn clean(wt: &Path) -> std::result::Result<(), Keep> {
    if git_ok(
        wt,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=all",
        ],
    )?
    .trim()
    .is_empty()
    {
        Ok(())
    } else {
        Err(Keep::Dirty)
    }
}

/// Why a removal judged earlier no longer holds, from local reads only: the
/// worktree is clean, holds the same checkout (git dir, branch, HEAD) and,
/// for a local proof, the same refs still name the same commits. Origin's
/// branches are read by [`prove`] just before, and an ended pull request
/// keeps its head.
fn still_holds(r: &Removal) -> Option<Keep> {
    let wt = &r.worktree;
    if let Err(keep) = clean(wt) {
        return Some(keep);
    }
    match checkout_of(wt) {
        Ok(now) if now == r.checkout => {}
        Ok(_) => return Some(Keep::Changed("the checkout at its worktree path")),
        Err(keep) => return Some(keep),
    }
    if let Err(keep) = unlocked(&r.checkout) {
        return Some(keep);
    }
    match r.evidence {
        Evidence::Origin | Evidence::Change(_) => return None,
        Evidence::Local => {}
    }
    let mut args = vec!["for-each-ref", REF_FORMAT];
    args.extend(r.proof.iter().map(|(name, _)| name.as_str()));
    let now = git_ok(wt, &args).and_then(|text| other_refs(&text, None));
    match now {
        Ok(mut refs) => {
            refs.sort();
            (refs != r.proof).then_some(Keep::Changed("the refs that contain its HEAD"))
        }
        Err(keep) => Some(keep),
    }
}

/// The preview line for a task, as dishwash's tests read decisions.
#[cfg(test)]
fn preview_line(id: &TaskId, plan: &Plan) -> String {
    match plan {
        Plan::Keep(why) => format!("keep    {id}: {why}"),
        Plan::ReleaseShared { with } => format!("release {id} (worktree stays: {with} uses it)"),
        Plan::Release { remove: Some(r) } => format!("release {id}: {}", r.worktree.display()),
        Plan::Release { remove: None } => format!("release {id}: no worktree"),
    }
}

/// Whether `name` is a program on `PATH`.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// What of `planned`'s record is no longer as it was judged, if anything
/// dishwash relies on: released or moved by another pass, opened again, or
/// given another worktree.
fn moved_on(planned: &TaskMeta, now: &TaskMeta) -> Option<Keep> {
    let same = now.released_at == planned.released_at
        && now.extra_str("trash_path") == planned.extra_str("trash_path")
        && now.worktree == planned.worktree
        && now.branch == planned.branch
        && now.root == planned.root
        && now.role == planned.role;
    (!same).then_some(Keep::Changed("its record"))
}

/// Why a release that moves no worktree no longer holds, if so: the task the
/// worktree is left to names another one now, or one that was gone is back.
fn still_unmoved(home: &Home, planned: &TaskMeta, plan: &Plan) -> Option<Keep> {
    let wt = planned.worktree.as_deref()?;
    match plan {
        Plan::ReleaseShared { with } => {
            let other = match home.load(with) {
                Ok(other) => other,
                Err(e) => return Some(Keep::Unreadable(e.to_string())),
            };
            let same = other
                .worktree
                .is_some_and(|p| Places::default().same(&p, wt).unwrap_or(false));
            (!same).then_some(Keep::Changed("the task that shares its worktree"))
        }
        Plan::Release { .. } => match present(wt) {
            Ok(false) => None,
            Ok(true) => Some(Keep::Changed("its worktree path")),
            Err(keep) => Some(keep),
        },
        Plan::Keep(why) => Some(why.clone()),
    }
}

/// The last look before an effect, under the house lock, with nothing slow
/// after it: the record reread from its folder (same pane, not protected,
/// still as judged), the worker observed again and still settled, no job,
/// and for a removal: no other user, the worktree still the task's own
/// checkout and still as proven.
fn final_check(
    home: &Home,
    rex: &RexCli,
    planned: &TaskMeta,
    plan: &Plan,
    removal: Option<&Removal>,
) -> Result<Option<Keep>> {
    let fresh = match home.load(&planned.id) {
        Ok(m) => m,
        Err(e) => return Ok(Some(Keep::Unreadable(e.to_string()))),
    };
    if fresh.block != planned.block {
        return Ok(Some(Keep::Changed("its pane")));
    }
    if fresh.extra_str("protected_at").is_some() {
        return Ok(Some(Keep::Protected));
    }
    if let Some(keep) = moved_on(planned, &fresh) {
        return Ok(Some(keep));
    }
    if fresh.released_at.is_none() {
        let state = match observe(home, &fresh, rex) {
            Ok(state) => state,
            Err(e) => return Ok(Some(Keep::Rex(e.to_string()))),
        };
        if let Some(keep) = gate(&fresh, &state).or_else(|| pane_settled(rex, &fresh)) {
            return Ok(Some(keep));
        }
    }
    if let Some(why) = crate::jobs::keeps(home, &fresh) {
        return Ok(Some(Keep::Job(why)));
    }
    let Some(r) = removal else {
        return Ok(still_unmoved(home, planned, plan));
    };
    let (now, _) = Inventory::scan(home)?;
    if let Some(why) = now.unreadable.first() {
        return Ok(Some(Keep::Unreadable(why.clone())));
    }
    match now.user_of(&r.worktree, Some(&planned.id)) {
        Ok(Some(other)) => return Ok(Some(Keep::InUse(other))),
        Ok(None) => {}
        Err(keep) => return Ok(Some(keep)),
    }
    if let Some(keep) = still_holds(r) {
        return Ok(Some(keep));
    }
    Ok(not_its_checkout(&fresh, &r.checkout))
}

/// A task released before the move that left the same checkout behind:
/// its id, the worktree path its own record names, and its release.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Peer {
    task: String,
    worktree: PathBuf,
    released_at: String,
}

/// One worktree in the trash, as its manifest (`<home>/trash/<name>.json`)
/// records it. The manifest, not the task record, is what `--restore`
/// goes by: a re-cooked task id never hides an older entry.
/// It is written before the move, so an interrupted move is found again.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrashEntry {
    /// The task.
    task: String,
    /// Its repository (the main checkout).
    repo: PathBuf,
    /// Where the worktree was.
    worktree: PathBuf,
    /// Where it is in the trash.
    path: PathBuf,
    /// The ref that pins its HEAD.
    pin: String,
    /// The checkout moved: git dir, branch, HEAD.
    checkout: Checkout,
    /// The repository's `refs/stash` when it was moved.
    #[serde(default)]
    stash: Option<String>,
    /// The tasks released earlier that left this same checkout behind (a
    /// cook whose inspection moved it): restore opens them again too.
    #[serde(default)]
    with: Vec<Peer>,
    /// Set by a restore before it changes anything; a restore cut short is
    /// finished by the next one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restoring_at: Option<String>,
    /// When `--empty` removed the checkout; set only in `trash/emptied/`,
    /// from which `--restore` checks the commit out again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    emptied_at: Option<String>,
    /// When.
    trashed_at: String,
}

/// The house's trash folder.
fn trash_dir(home: &Home) -> PathBuf {
    home.root().join("trash")
}

/// A trash entry's name: the task and the time, so entries and pins of
/// one task id never collide.
fn entry_name(id: &TaskId, now: &str) -> String {
    format!("{id}-{}", now.replace(':', ""))
}

fn manifest_path(home: &Home, name: &str) -> PathBuf {
    trash_dir(home).join(format!("{name}.json"))
}

/// Writes a manifest through a temporary file.
fn write_entry(home: &Home, name: &str, entry: &TrashEntry) -> std::result::Result<(), String> {
    let dir = trash_dir(home);
    kitchn_core::private::create_dir_all(&dir)
        .map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let text = serde_json::to_string_pretty(entry).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".{name}.json.tmp"));
    kitchn_core::private::write(&tmp, text)
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, manifest_path(home, name))
        .map_err(|e| format!("saving the manifest: {e}"))
}

/// Every manifest in the trash, by name, oldest name first; one that cannot
/// be read comes with why.
fn entries(home: &Home) -> Result<Vec<(String, std::result::Result<TrashEntry, String>)>> {
    let dir = trash_dir(home);
    let list = match std::fs::read_dir(&dir) {
        Ok(list) => list,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let mut all = Vec::new();
    for item in list {
        let path = item
            .with_context(|| format!("reading {}", dir.display()))?
            .path();
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".json"))
            .filter(|n| !n.starts_with('.'))
            .map(str::to_owned)
        else {
            continue;
        };
        let entry = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()));
        all.push((name, entry));
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(all)
}

/// What `name` names in `repo`, if it exists.
fn ref_value(repo: &Path, name: &str) -> std::result::Result<Option<String>, Keep> {
    match git(
        repo,
        &["rev-parse", "-q", "--verify", &format!("{name}^{{commit}}")],
    )? {
        (Some(0), sha) => Ok(Some(sha.trim().to_owned())),
        (Some(1), _) => Ok(None),
        (code, _) => Err(Keep::Unknown(format!("git rev-parse exited with {code:?}"))),
    }
}

/// Pins `checkout`'s HEAD at `pin` in `repo` (a new ref: one that exists is
/// never moved), the task and branch named in its reflog.
fn make_pin(
    repo: &Path,
    pin: &str,
    id: &TaskId,
    checkout: &Checkout,
) -> std::result::Result<(), Keep> {
    let message = format!(
        "kitchn dishwash: {id} on {}",
        checkout.branch.as_deref().unwrap_or("a detached HEAD")
    );
    // The empty old value: create it only if it does not exist.
    let args = [
        "update-ref",
        "--no-deref",
        "--create-reflog",
        "-m",
        &message,
        pin,
        &checkout.head,
        "",
    ];
    match git(repo, &args) {
        Ok((Some(0), _)) => Ok(()),
        Ok((code, _)) => Err(Keep::Unpinned(format!(
            "git update-ref {pin} exited with {code:?}"
        ))),
        Err(keep) => Err(Keep::Unpinned(keep.to_string())),
    }
}

/// Hands a cook's build output to git-cow.
fn warm(wt: &Path) {
    let warmed = Command::new("git")
        .arg("-C")
        .arg(wt)
        .args(["cow", "warm"])
        .arg(wt)
        .output()
        .is_ok_and(|o| o.status.success());
    if !warmed {
        eprintln!("kitchn: git cow warm failed for {}", wt.display());
    }
}

/// What happened to a task.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// It stays, with the reason.
    Kept(Keep),
    /// Released; its worktree moved to this path, if it had one to move.
    Released(Option<PathBuf>),
    /// Another pass released it since it was judged, at this time.
    ReleasedMeanwhile(String),
}

/// When another pass released `planned` since it was judged, if one did.
/// Asked only before this pass did anything to it: that, not what this pass
/// then finds in its place, is what to say. A record that cannot be read
/// says no such thing, and the task is kept.
fn released_meanwhile(home: &Home, planned: &TaskMeta) -> Option<String> {
    let now = home.load(&planned.id).ok()?;
    let news = planned.released_at.is_none()
        || now.extra_str("trash_path") != planned.extra_str("trash_path");
    now.released_at.filter(|_| news)
}

/// Whether a worker's pane positively says it is settled: an interactive
/// agent reports idle or done, a headless runner (`kitchn` record) done or
/// error, or Rex confirms the pane is gone. Anything else (no such record,
/// another state, a refused answer) keeps it.
fn pane_settled(rex: &RexCli, meta: &TaskMeta) -> Option<Keep> {
    let block = meta.block.as_ref()?;
    if meta.released_at.is_some() {
        return None;
    }
    let status = match rex.program_status(block) {
        Ok(None) => return None,
        Ok(Some(status)) => status,
        Err(e) => return Some(Keep::Rex(e.to_string())),
    };
    let (record, settled): (Option<&kitchn_core::StatusRecord>, &[&str]) =
        if meta.role.is_headless() {
            (
                status
                    .records
                    .iter()
                    .find(|r| r.id.as_deref() == Some("kitchn")),
                &["done", "error"],
            )
        } else {
            (status.agent_record(), &["idle", "done"])
        };
    match record.map(|r| r.state.as_str()) {
        Some(state) if settled.contains(&state) => None,
        Some(other) => Some(Keep::Rex(format!("its pane reports {other}"))),
        None => Some(Keep::Rex("its pane reports no settled status".into())),
    }
}

/// The trash entry for moving `r`'s worktree at `now`, and its name: the
/// task and the time, with a suffix when that name is taken (a manifest,
/// a folder or a pin already has it).
fn new_entry(
    home: &Home,
    meta: &TaskMeta,
    r: &Removal,
    now: &str,
) -> std::result::Result<(String, TrashEntry), Keep> {
    let base = entry_name(&meta.id, now);
    let mut name = base.clone();
    for n in 2..=100_u32 {
        let pin = format!("refs/kitchn/kept/{name}");
        let taken = manifest_path(home, &name).try_exists().unwrap_or(true)
            || trash_dir(home).join(&name).try_exists().unwrap_or(true)
            || !matches!(ref_value(&meta.root, &pin), Ok(None));
        if !taken {
            let with = released_with(home, meta, &r.worktree, &r.checkout);
            let entry = TrashEntry {
                task: meta.id.to_string(),
                repo: meta.root.clone(),
                worktree: r.worktree.clone(),
                path: trash_dir(home).join(&name),
                pin,
                checkout: r.checkout.clone(),
                stash: ref_value(&meta.root, "refs/stash").unwrap_or(None),
                with,
                restoring_at: None,
                emptied_at: None,
                trashed_at: now.to_owned(),
            };
            return Ok((name, entry));
        }
        name = format!("{base}-{n}");
    }
    Err(Keep::NotMoved(format!("no free trash name for {base}")))
}

/// The released tasks other than `meta` that left this checkout behind:
/// their worktree is `wt` by identity and their release recorded `checkout`.
fn released_with(home: &Home, meta: &TaskMeta, wt: &Path, checkout: &Checkout) -> Vec<Peer> {
    let places = Places::default();
    home.task_ids()
        .unwrap_or_default()
        .into_iter()
        .filter(|id| *id != meta.id)
        .filter_map(|id| home.load(&id).ok())
        .filter(|m| checkout_of_record(m).as_ref() == Some(checkout))
        .filter_map(|m| {
            let worktree = m.worktree?;
            let released_at = m.released_at?;
            places.same(&worktree, wt).unwrap_or(false).then(|| Peer {
                task: m.id.to_string(),
                worktree,
                released_at,
            })
        })
        .collect()
}

/// The checkout a released record says it left behind.
fn checkout_of_record(m: &TaskMeta) -> Option<Checkout> {
    m.extra
        .get(CHECKOUT)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// Takes back what [`release`] wrote for a move that did not happen: the
/// manifest and the record's trash fields. The pin stays: nothing in
/// kitchn deletes one.
fn undo_trash(home: &Home, id: &TaskId, name: &str) {
    let _ = std::fs::remove_file(manifest_path(home, name));
    if let Ok(mut m) = home.load(id) {
        m.extra.remove("trash_path");
        m.extra.remove("trashed_at");
        if let Err(e) = home.save(&m) {
            eprintln!("kitchn: {id}: {e}");
        }
    }
}

/// Releases a task as planned; the caller does not hold the house lock. The
/// slow work first, with no lock: proving the worktree again from origin,
/// git-cow for a cook's build output when `cow`, copying the worker's files
/// aside (never for a task already released: its copy stays). Then, under
/// the house lock until this returns, [`final_check`], and right after it
/// the effects: the copy moved into place, HEAD pinned, then [`effects`].
/// Every failure keeps the task: one before the move takes back the
/// manifest, the record's trash fields and the pin; the caller goes on with
/// the next task.
fn release(
    home: &Home,
    rex: &RexCli,
    planned: &TaskMeta,
    plan: &Plan,
    cow: bool,
) -> Result<Outcome> {
    let unknown =
        |what: &str, e: &dyn fmt::Display| Ok(Outcome::Kept(Keep::Unknown(format!("{what}: {e}"))));
    // Before any effect: another pass may have released it meanwhile.
    let kept =
        |why: Keep| {
            Ok(released_meanwhile(home, planned)
                .map_or(Outcome::Kept(why), Outcome::ReleasedMeanwhile))
        };
    let id = &planned.id;
    let removal = match plan {
        Plan::Release { remove: Some(r) } => {
            let change = match &r.evidence {
                Evidence::Change(landed) => Some(ChangeProof::Holds(landed.clone())),
                Evidence::Origin | Evidence::Local => None,
            };
            match prove(&r.worktree, change.as_ref(), &Reads::Anew) {
                Ok(now) if now == *r => Some(now),
                Ok(_) => return kept(Keep::Changed("its HEAD or the refs that contain it")),
                Err(keep) => return kept(keep),
            }
        }
        Plan::Release { remove: None } | Plan::ReleaseShared { .. } | Plan::Keep(_) => None,
    };
    if let Some(r) = &removal
        && cow
        && planned.role == Role::Cook
        && r.worktree.join("target").is_dir()
    {
        warm(&r.worktree);
    }
    let staged = if planned.released_at.is_none() {
        match stage(home, planned) {
            Ok(staged) => Some(staged),
            Err(e) => return kept(Keep::Unknown(format!("copying its files: {e}"))),
        }
    } else {
        None
    };
    // From the last look to the end of the release: no record changes, so no
    // worker starts, no protection is set and no other pass acts on it.
    let _house = match home.lock() {
        Ok(held) => held,
        Err(e) => return unknown("taking the house lock", &e),
    };
    // Nor is a line typed into its pane.
    let _lines = match LineLock::try_take(home, id) {
        Ok(Some(lines)) => lines,
        Ok(None) => return kept(Keep::Typing),
        Err(e) => return unknown("holding its lines", &format!("{e:#}")),
    };
    match final_check(home, rex, planned, plan, removal.as_ref()) {
        Ok(None) => {}
        Ok(Some(keep)) => return kept(keep),
        Err(e) => return unknown("checking it", &e),
    }
    if staged.as_ref().is_some_and(|s| !s.is_current(planned)) {
        return kept(Keep::Changed("its report or plan"));
    }
    let meta = match home
        .load(id)
        .map_err(anyhow::Error::from)
        .and_then(|m| match staged {
            Some(s) => s.install(home, &m).map_err(anyhow::Error::from),
            None => Ok(m),
        }) {
        Ok(m) => m,
        Err(e) => return unknown("archiving its files", &e),
    };
    let now = now_utc();
    let entry = match &removal {
        Some(r) => {
            let (name, entry) = match new_entry(home, &meta, r, &now) {
                Ok(named) => named,
                Err(keep) => return Ok(Outcome::Kept(keep)),
            };
            if let Err(keep) = make_pin(&meta.root, &entry.pin, id, &r.checkout) {
                return Ok(Outcome::Kept(keep));
            }
            Some((name, entry))
        }
        None => None,
    };
    match effects(home, rex, &meta, plan, entry.as_ref(), &now) {
        Ok(()) => Ok(Outcome::Released(entry.map(|(_, e)| e.path))),
        Err((false, keep)) => {
            if let Some((name, _)) = &entry {
                undo_trash(home, id, name);
            }
            Ok(Outcome::Kept(keep))
        }
        Err((true, keep)) => Ok(Outcome::Kept(keep)),
    }
}

/// The effects of a release, in order: the pane closed, the trash entry
/// recorded (manifest, then the record's trash fields), the worktree moved,
/// the release saved. `Err((moved, why))`: whether the worktree had moved.
fn effects(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    plan: &Plan,
    entry: Option<&(String, TrashEntry)>,
    now: &str,
) -> std::result::Result<(), (bool, Keep)> {
    let id = &meta.id;
    let before = |e: &dyn fmt::Display| (false, Keep::NotMoved(e.to_string()));
    if meta.released_at.is_none()
        && let Some(block) = &meta.block
        && let Err(e) = rex
            .close_block(block)
            .map_err(anyhow::Error::from)
            .and_then(|_| crate::jobs_pane::close(rex, meta))
    {
        return Err((false, Keep::Rex(format!("{e:#}"))));
    }
    if let Some((name, entry)) = entry {
        // Recorded before the move: a run cut short after it finds the entry.
        write_entry(home, name, entry).map_err(|e| before(&e))?;
        let mut m = home.load(id).map_err(|e| before(&e))?;
        m.extra.insert("trashed_at".into(), now.into());
        m.extra
            .insert("trash_path".into(), entry.path.display().to_string().into());
        home.save(&m).map_err(|e| before(&e))?;
        let from = entry
            .worktree
            .to_str()
            .ok_or_else(|| before(&"worktree path is not UTF-8"))?;
        let to = entry
            .path
            .to_str()
            .ok_or_else(|| before(&"trash path is not UTF-8"))?;
        if let Err(e) = repo::run("git", &["worktree", "move", from, to], Some(&meta.root)) {
            // Git renames the folder before it writes its links: only a
            // checkout still in place, with nothing at the trash path, is
            // taken back. Otherwise the manifest, pin and record stay.
            let stayed = matches!(entry.path.try_exists(), Ok(false))
                && checkout_of(&entry.worktree).is_ok_and(|c| c == entry.checkout);
            if stayed {
                return Err(before(&format!("{e:#}")));
            }
            return Err((
                true,
                Keep::Unknown(format!(
                    "git worktree move failed and the checkout may be in the trash ({e:#}); its manifest and pin stay: kitchn dishwash --restore {id}"
                )),
            ));
        }
    }
    let after = |e: &dyn fmt::Display| {
        (
            entry.is_some(),
            Keep::Unknown(format!(
                "recording the release: {e}; the next run finishes it"
            )),
        )
    };
    let mut done = home.load(id).map_err(|e| after(&e))?;
    if done.released_at.is_none() {
        done.released_at = Some(now.to_owned());
        // A worktree left to another task: record which checkout it was.
        if let Plan::ReleaseShared { .. } = plan
            && let Some(wt) = done.worktree.as_deref()
            && present(wt).unwrap_or(false)
            && let Ok(left) = checkout_of(wt)
            && let Ok(value) = serde_json::to_value(left)
        {
            done.extra.insert(CHECKOUT.into(), value);
        }
        home.save(&done).map_err(|e| after(&e))?;
    }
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

/// The tasks to judge and the open tasks. Without `ids`: every open task,
/// and each worktree still on disk that only released tasks name (one task
/// for it: one that recorded the checkout it left, the cook first). Unreadable records go into the inventory.
fn select(home: &Home, ids: &[String]) -> Result<(Vec<TaskMeta>, Inventory)> {
    let (inventory, mut released) = Inventory::scan(home)?;
    let left_behind = |m: &TaskMeta| {
        m.worktree.as_deref().is_some_and(|wt| {
            present(wt).unwrap_or(true) && matches!(inventory.user_of(wt, Some(&m.id)), Ok(None))
        })
    };
    if !ids.is_empty() {
        let tasks = ids
            .iter()
            .map(|s| {
                let id = TaskId::new(s)?;
                home.load(&id).with_context(|| format!("loading task {id}"))
            })
            .collect::<Result<Vec<_>>>()?;
        return Ok((tasks, inventory));
    }
    let mut tasks: Vec<TaskMeta> = inventory
        .open
        .iter()
        .filter(|m| m.is_open())
        .cloned()
        .collect();
    // Every path compared below, resolved first: one Git each.
    let paths: Vec<&Path> = inventory
        .open
        .iter()
        .chain(&released)
        .filter_map(|m| m.worktree.as_deref())
        .collect();
    side_by_side(&paths, SIDE_BY_SIDE, |p| inventory.places.of(p).is_ok());
    released.retain(left_behind);
    // The record that says which checkout it left first, then the cook.
    released.sort_by_key(|m| {
        (
            !m.extra.contains_key(CHECKOUT),
            m.role != Role::Cook,
            m.id.as_str().to_owned(),
        )
    });
    let mut seen: Vec<PathBuf> = Vec::new();
    for m in released {
        if let Some(wt) = m.worktree.clone()
            && !seen.iter().any(|s| inventory.same_or_unsure(s, &wt))
        {
            seen.push(wt);
            tasks.push(m);
        }
    }
    Ok((tasks, inventory))
}

/// The open inspections of `tasks`, in their worktree, that `tasks` lacks.
fn inspections_of(tasks: &[TaskMeta], inventory: &Inventory) -> Vec<TaskMeta> {
    let inspects = |i: &TaskMeta, t: &TaskMeta| {
        i.subject.as_ref() == Some(&t.id)
            && i.worktree
                .as_deref()
                .zip(t.worktree.as_deref())
                .is_some_and(|(a, b)| inventory.same_or_unsure(a, b))
    };
    inventory
        .open
        .iter()
        .filter(|i| {
            i.is_open()
                && i.role == Role::Inspector
                && !tasks.iter().any(|t| t.id == i.id)
                && tasks.iter().any(|t| inspects(i, t))
        })
        .cloned()
        .collect()
}

/// `kitchn dishwash [--confirm] [ids…]`: previews, or with `confirm` does,
/// the release of the listed tasks and their inspections (default: every
/// open one).
pub fn run(confirm: bool, ids: &[String]) -> Result<()> {
    let cow = std::env::var_os("KR_NO_COW").is_none_or(|v| v.is_empty()) && on_path("git-cow");
    let home = Home::from_env()?;
    let host_of = |m: &TaskMeta| crate::ci::host_for(&home, m);
    let washed = run_in(&home, &RexCli::from_env(), confirm, ids, cow, &host_of);
    if confirm {
        report_kept(&home, &fates(&washed, ids)?);
    }
    let washed = washed?;
    let trash = home.root().join("trash");
    print!(
        "{}",
        render(&crate::human::Look::stdout(), &washed, confirm, &trash, ids)
    );
    let released = washed
        .iter()
        .filter(|w| matches!(w, Washed::Released { .. }))
        .count();
    if released > 0 {
        say(&format!("Released {released} task(s)"));
    }
    Ok(())
}

/// What a confirmed run did with each task, for the owner who chose to
/// release it: a run that failed kept every task it was given. One the owner
/// protected since is left out: that is their own later choice.
fn fates(
    washed: &Result<Vec<Washed>>,
    ids: &[String],
) -> Result<Vec<(TaskId, crate::release_kept::Fate)>> {
    use crate::release_kept::Fate;
    match washed {
        Ok(washed) => Ok(washed
            .iter()
            .filter_map(|w| {
                let fate = match w {
                    Washed::Kept {
                        why: Keep::Protected,
                        ..
                    }
                    | Washed::WouldRelease { .. } => return None,
                    Washed::Kept { why, .. } => Fate::Kept(why.to_string()),
                    Washed::Released { .. } | Washed::Skipped { .. } => Fate::Released,
                };
                Some((w.meta().id.clone(), fate))
            })
            .collect()),
        Err(e) => ids
            .iter()
            .map(|id| Ok((TaskId::new(id)?, Fate::Kept(format!("{e:#}")))))
            .collect(),
    }
}

/// Tells the owner and the sous-chef of released cooks that stay. A failure
/// to tell undoes no release: it goes to watch.log, as the board starts this
/// run with nobody reading its output.
fn report_kept(home: &Home, fates: &[(TaskId, crate::release_kept::Fate)]) {
    let from = crate::outbox::Sender::Kitchn(crate::outbox::Source::Watcher);
    let told = crate::release_kept::report(home, fates, |root, text| {
        crate::sous::tell(root, &from, text)
    });
    if let Err(e) = told {
        let line = format!("kitchn dishwash: telling what was kept: {e:#}");
        eprintln!("{line}");
        if let Err(e) = crate::watch::append_event(home, crate::watch::EventLevel::Warn, &line) {
            eprintln!("kitchn: watch.log: {e:#}");
        }
    }
}

/// What dishwash decided, or did, about one task.
#[derive(Debug)]
pub enum Washed {
    /// Released before, its worktree gone: nothing to do.
    Skipped {
        /// The task.
        meta: TaskMeta,
        /// When it was released.
        at: String,
    },
    /// It stays.
    Kept {
        /// The task.
        meta: TaskMeta,
        /// Why.
        why: Keep,
    },
    /// The preview's plan to release it: [`Plan::Release`] or
    /// [`Plan::ReleaseShared`].
    WouldRelease {
        /// The task.
        meta: TaskMeta,
        /// What its release does.
        plan: Plan,
    },
    /// Released, as planned.
    Released {
        /// The task.
        meta: TaskMeta,
        /// Where its worktree went in the trash, if it had one to move.
        trash: Option<PathBuf>,
        /// The task its worktree was left to, if one uses it.
        with: Option<TaskId>,
    },
}

impl Washed {
    const fn meta(&self) -> &TaskMeta {
        match self {
            Self::Skipped { meta, .. }
            | Self::Kept { meta, .. }
            | Self::WouldRelease { meta, .. }
            | Self::Released { meta, .. } => meta,
        }
    }

    /// A task a confirmed run keeps for `why`, unless another released it.
    fn staying(home: &Home, meta: TaskMeta, why: Keep) -> Self {
        match released_meanwhile(home, &meta) {
            Some(at) => Self::Skipped { meta, at },
            None => Self::Kept { meta, why },
        }
    }

    /// The line dishwash's tests read: what was decided, by task id.
    #[cfg(test)]
    fn ledger(&self) -> String {
        match self {
            Self::Skipped { meta, at } => format!("skip    {}: released at {at}", meta.id),
            Self::Kept { meta, why } => preview_line(&meta.id, &Plan::Keep(why.clone())),
            Self::WouldRelease { meta, plan } => preview_line(&meta.id, plan),
            Self::Released { meta, .. } => format!("released {}", meta.id),
        }
    }
}

/// The sections of dishwash's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Release,
    Keep,
    Before,
}

impl Washed {
    /// Its section, what happens to its worktree or why it stays, and how
    /// that reads, in a run that decided `all`.
    fn shown(
        &self,
        look: &crate::human::Look,
        all: &[Self],
    ) -> (Section, String, crate::human::Tone) {
        use crate::human::Tone;
        match self {
            Self::WouldRelease {
                plan: Plan::Release { remove: Some(r) },
                ..
            } => (Section::Release, look.path(&r.worktree), Tone::Done),
            Self::WouldRelease {
                plan: Plan::ReleaseShared { with },
                ..
            }
            | Self::Released {
                with: Some(with), ..
            } => {
                let moves = all.iter().any(|w| w.meta().id == *with && w.moves());
                let what = if moves {
                    format!("worktree moves with {with}")
                } else {
                    format!("worktree stays: {with} uses it")
                };
                (Section::Release, what, Tone::Dim)
            }
            Self::WouldRelease { .. } | Self::Released { trash: None, .. } => {
                (Section::Release, "no worktree to move".into(), Tone::Dim)
            }
            Self::Released { trash: Some(t), .. } => (
                Section::Release,
                format!("moved to {}", look.path(t)),
                Tone::Done,
            ),
            Self::Kept { why, .. } => (Section::Keep, why.to_string(), Tone::Owner),
            Self::Skipped { at, .. } => (Section::Before, format!("released at {at}"), Tone::Dim),
        }
    }

    /// Whether it moves (or moved) a worktree to the trash.
    const fn moves(&self) -> bool {
        matches!(
            self,
            Self::WouldRelease {
                plan: Plan::Release { remove: Some(_) },
                ..
            } | Self::Released { trash: Some(_), .. }
        )
    }
}

/// What dishwash prints: a summary, the tasks it releases (or released)
/// and those it keeps with why, then the next step: `--confirm` after a
/// preview, for the same `ids` it was given, how to restore each worktree
/// moved to `trash` after it.
fn render(
    look: &crate::human::Look,
    washed: &[Washed],
    confirm: bool,
    trash: &Path,
    ids: &[String],
) -> String {
    use crate::human::{Cell, Glyph, Table};
    use std::fmt::Write as _;
    if washed.is_empty() {
        return "Nothing open to wash.\n".into();
    }
    let count = |section| {
        washed
            .iter()
            .filter(|w| w.shown(look, washed).0 == section)
            .count()
    };
    let (released, kept, before) = (
        count(Section::Release),
        count(Section::Keep),
        count(Section::Before),
    );
    let mut summary = if confirm {
        format!("released {released} · kept {kept}")
    } else {
        format!("{released} can be released · {kept} kept")
    };
    if before > 0 {
        let _ = write!(summary, " · {before} released before");
    }
    let mut text = if confirm {
        look.summary(Glyph::Done, &summary)
    } else {
        format!("{summary}   (preview: nothing was moved)")
    };
    text.push('\n');
    let headings = [
        (
            Section::Release,
            if confirm { "RELEASED" } else { "RELEASE" },
        ),
        (Section::Keep, "KEEP"),
        (Section::Before, "RELEASED BEFORE"),
    ];
    for (section, heading) in headings {
        let mut table = Table::with_flex(1);
        for w in washed {
            let (at, what, tone) = w.shown(look, washed);
            if at == section {
                table.row(vec![
                    Cell::new(w.meta().id.as_str()),
                    Cell::new(crate::human::named(w.meta())),
                    Cell::new(what).tone(tone),
                ]);
            }
        }
        if table.is_empty() {
            continue;
        }
        let _ = write!(text, "\n{}\n", look.section(heading));
        for line in table.lines(look, 2) {
            let _ = writeln!(text, "{line}");
        }
    }
    let moves = washed.iter().filter(|w| w.moves()).count();
    if confirm && moves > 0 {
        text.push_str("\nto bring a worktree back:\n");
        for w in washed.iter().filter(|w| w.moves()) {
            let _ = writeln!(text, "  kitchn dishwash --restore {}", w.meta().id);
        }
    } else if !confirm && released > 0 {
        let to = match moves {
            0 => "moves no worktree".to_owned(),
            1 => format!("moves 1 worktree to {}", look.path(trash)),
            n => format!("moves {n} worktrees to {}", look.path(trash)),
        };
        let _ = writeln!(
            text,
            "\n{}",
            look.next(&format!(
                "kitchn dishwash --confirm{}, once the owner approves   ({to}; kitchn dishwash --restore <task> brings one back)",
                ids.iter()
                    .map(|id| " ".to_owned() + &crate::human::shell_word(id))
                    .collect::<String>()
            ))
        );
    }
    text
}

/// What a first look at a task says, before its worktree is judged.
enum Look {
    /// Nothing more to ask.
    Decided(Washed),
    /// Its worktree decides, its worker being in this state.
    Judge(TaskMeta, TaskState),
}

/// Looks at `meta`'s jobs, worker and pane.
fn look_at(home: &Home, rex: &RexCli, meta: &TaskMeta) -> Look {
    let meta = meta.clone();
    if let Some(at) = meta.released_at.clone()
        && !meta
            .worktree
            .as_deref()
            .is_some_and(|wt| present(wt).unwrap_or(true))
    {
        return Look::Decided(Washed::Skipped { meta, at });
    }
    // An unclear Rex answer keeps the task; it stays a user of its
    // worktree through the inventory.
    let state = match observe(home, &meta, rex) {
        Ok(state) => state,
        Err(e) => {
            let why = Keep::Rex(e.to_string());
            return Look::Decided(Washed::Kept { meta, why });
        }
    };
    // A background job of the task runs on whatever its worker does.
    if let Some(why) = crate::jobs::keeps(home, &meta) {
        let why = Keep::Job(why);
        return Look::Decided(Washed::Kept { meta, why });
    }
    // A settled worker whose pane does not say so stays.
    if gate(&meta, &state).is_none()
        && let Some(why) = pane_settled(rex, &meta)
    {
        return Look::Decided(Washed::Kept { meta, why });
    }
    Look::Judge(meta, state)
}

/// How long a confirmed run leaves the house lock free between two tasks. A
/// process that takes a file lock again at once can win over one that waits
/// for it, and a task with nothing slow to read would leave no gap.
const GIVE_WAY: Duration = Duration::from_millis(20);

/// [`run`] with its home, Rex and each task's code host given: what it decided, or did, for each
/// task.
fn run_in(
    home: &Home,
    rex: &RexCli,
    confirm: bool,
    ids: &[String],
    cow: bool,
    host_of: &(dyn Fn(&TaskMeta) -> CodeHost + Sync),
) -> Result<Vec<Washed>> {
    // A Rex that does not answer makes every pane look gone, and every
    // worker failed: nothing could be told apart.
    if !rex.answers()? {
        bail!("Rex does not answer; dishwash cannot tell a running worker from a gone one");
    }
    let reads = if confirm {
        Reads::Anew
    } else {
        Reads::Once(Arc::default())
    };
    let changes = changes_of(home, ids, host_of, &reads)?;
    let (tasks, mut inventory) = select(home, ids)?;
    inventory.changes = changes;
    inventory.reads = reads;
    if tasks.is_empty() && !inventory.unreadable.is_empty() {
        bail!(
            "no task to judge, and records that cannot be read:\n{}",
            inventory.unreadable.join("\n")
        );
    }
    let inspections = if ids.is_empty() {
        Vec::new()
    } else {
        inspections_of(&tasks, &inventory)
    };
    let added: Vec<TaskId> = inspections.iter().map(|i| i.id.clone()).collect();
    let mut washed = Vec::with_capacity(tasks.len());
    let mut judged = Vec::with_capacity(tasks.len());
    let all: Vec<TaskMeta> = tasks.into_iter().chain(inspections).collect();
    for look in side_by_side(&all, SIDE_BY_SIDE, |meta| look_at(home, rex, meta)) {
        match look {
            Look::Decided(Washed::Kept { meta, why }) if confirm => {
                washed.push(Washed::staying(home, meta, why));
            }
            Look::Decided(w) => washed.push(w),
            Look::Judge(meta, state) => judged.push((meta, state)),
        }
    }
    let plans = plan_batch(&judged, &inventory);
    let going: Vec<TaskId> = plans
        .iter()
        .filter(|(_, plan)| !matches!(plan, Plan::Keep(_)))
        .map(|(m, _)| m.id.clone())
        .collect();
    // An inspection nobody named goes only with its task.
    let left_alone = |m: &TaskMeta| {
        added.contains(&m.id) && !m.subject.as_ref().is_some_and(|s| going.contains(s))
    };
    washed.retain(|w: &Washed| !left_alone(w.meta()));
    for (meta, plan) in plans {
        if left_alone(&meta) {
            continue;
        }
        if let Plan::Keep(why) = plan {
            washed.push(if confirm {
                Washed::staying(home, meta, why)
            } else {
                Washed::Kept { meta, why }
            });
            continue;
        }
        if !confirm {
            washed.push(Washed::WouldRelease { meta, plan });
            continue;
        }
        let outcome = release(home, rex, &meta, &plan, cow)
            .unwrap_or_else(|e| Outcome::Kept(Keep::Unknown(format!("{e:#}"))));
        // An answer that waited for the lock goes before the next task.
        std::thread::sleep(GIVE_WAY);
        match outcome {
            Outcome::Kept(why) => washed.push(Washed::Kept { meta, why }),
            Outcome::ReleasedMeanwhile(at) => washed.push(Washed::Skipped { meta, at }),
            Outcome::Released(trash) => {
                if meta.role == Role::Cook {
                    refresh_next(&meta.root);
                }
                let with = match plan {
                    Plan::ReleaseShared { with } => Some(with),
                    Plan::Release { .. } | Plan::Keep(_) => None,
                };
                washed.push(Washed::Released { meta, trash, with });
            }
        }
    }
    Ok(washed)
}

/// Whether `t` is a UTC time as kitchn writes it: `YYYY-MM-DDTHH:MM:SSZ`.
fn is_utc(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

/// Where a manifest sorts among others: its time, then its suffix (`-2`
/// and on for a name already taken that second); `None` when its name is
/// not its task, its time and such a suffix.
fn order_key(name: &str, entry: &TrashEntry) -> Option<(String, u32)> {
    if !is_utc(&entry.trashed_at) {
        return None;
    }
    let base = format!("{}-{}", entry.task, entry.trashed_at.replace(':', ""));
    let rest = name.strip_prefix(&base)?;
    if rest.is_empty() {
        return Some((entry.trashed_at.clone(), 1));
    }
    let n = rest.strip_prefix('-')?;
    if n.starts_with('0') || !n.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    n.parse::<u32>()
        .ok()
        .filter(|n| *n >= 2)
        .map(|n| (entry.trashed_at.clone(), n))
}

/// Why a manifest cannot be acted on, if so: its name must be its task's,
/// its time and a suffix; its path this house's entry of that name; its pin
/// `refs/kitchn/kept/<name>`; its HEAD an object name; its checkout's git
/// dir in the repository's common git dir, as release proves it.
fn invalid(home: &Home, name: &str, entry: &TrashEntry) -> Option<String> {
    if TaskId::new(&entry.task).is_err() {
        return Some(format!("its task {:?} is not a task id", entry.task));
    }
    if order_key(name, entry).is_none() {
        return Some(format!(
            "its name does not match its task and time {:?}",
            entry.trashed_at
        ));
    }
    if entry.path != trash_dir(home).join(name) {
        return Some(format!("it names {}, not this entry", entry.path.display()));
    }
    if entry.pin != format!("refs/kitchn/kept/{name}") {
        return Some(format!(
            "its pin {:?} is not refs/kitchn/kept/{name}",
            entry.pin
        ));
    }
    if !is_object_name(&entry.checkout.head) {
        return Some(format!(
            "its HEAD {:?} is not an object name",
            entry.checkout.head
        ));
    }
    let common = git(
        &entry.repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    match common {
        Ok((Some(0), dir)) if Path::new(&entry.checkout.git_dir).starts_with(dir.trim()) => None,
        Ok((Some(0), _)) => Some(format!(
            "its checkout's git dir is not in {}'s",
            entry.repo.display()
        )),
        Ok(_) | Err(_) => Some(format!("{} is not a git repository", entry.repo.display())),
    }
}

/// Whether a task uses `path`, by identity; `Some` keeps it.
fn used(home: &Home, path: &Path) -> Option<Keep> {
    match Inventory::scan(home) {
        Ok((users, _)) => {
            if let Some(why) = users.unreadable.first() {
                return Some(Keep::Unreadable(why.clone()));
            }
            match users.user_of(path, None) {
                Ok(Some(other)) => Some(Keep::InUse(other)),
                Ok(None) => None,
                Err(keep) => Some(keep),
            }
        }
        Err(e) => Some(Keep::Unknown(e.to_string())),
    }
}

/// `kitchn dishwash --restore <task>`: moves the task's latest trashed
/// checkout back where it was, under the house lock, and opens again every
/// task released with it (protected, so they stay until the owner decides):
/// release, trash and checkout-proof fields cleared, so `kitchn reopen`
/// works. Its pin stays. A restore cut short is finished by the next one.
///
/// # Errors
/// When there is nothing to restore, the checkout changed, a task uses it,
/// its old path is taken or is not the task's, or the record has moved on
/// to another task.
pub fn restore(task: &str) -> Result<()> {
    let home = Home::from_env()?;
    let id = TaskId::new(task)?;
    let (to, opened) = restore_in(&home, &id)?;
    crate::warm::start(&id, &to);
    let opened: Vec<String> = opened.iter().map(ToString::to_string).collect();
    say(&format!(
        "Restored {} to {} ({})",
        task,
        to.display(),
        opened.join(", ")
    ));
    Ok(())
}

/// Where a trash entry's checkout is now: `Some(true)` in the trash,
/// `Some(false)` back at its old path already (a restore cut short).
fn whereabouts(entry: &TrashEntry) -> Option<bool> {
    if entry.path.try_exists().ok()? {
        return Some(true);
    }
    (entry.worktree.try_exists().ok()? && checkout_of(&entry.worktree).ok()? == entry.checkout)
        .then_some(false)
}

/// `p` resolved, or for a path not there yet its resolved folder and name.
fn resolved(p: &Path) -> Option<PathBuf> {
    match std::fs::canonicalize(p) {
        Ok(path) => Some(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = std::fs::canonicalize(p.parent()?).ok()?;
            Some(parent.join(p.file_name()?))
        }
        Err(_) => None,
    }
}

/// Whether `a` and `b` are one path by identity, there or not yet.
fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((resolved(a), resolved(b)), (Some(x), Some(y)) if x == y)
}

/// The newest valid entry `id` can restore (as its task or a peer), by
/// time and suffix, with where its checkout is.
fn latest_entry(home: &Home, id: &TaskId) -> Result<(String, TrashEntry, bool)> {
    entries(home)?
        .into_iter()
        .filter_map(|(n, e)| e.ok().map(|e| (n, e)))
        .filter(|(n, e)| {
            (e.task == id.as_str() || e.with.iter().any(|w| w.task == id.as_str()))
                && invalid(home, n, e).is_none()
        })
        .filter_map(|(n, e)| whereabouts(&e).map(|w| (n, e, w)))
        .max_by_key(|(n, e, _)| order_key(n, e))
        .with_context(|| format!("{id} has no worktree in the trash"))
}

/// Opens a restored record again: protected, its release, trash and
/// checkout-proof fields cleared.
fn reopen_restored(mut m: TaskMeta, stamp: &str) -> TaskMeta {
    for key in ["trash_path", "trashed_at", "trash_emptied_at", CHECKOUT] {
        m.extra.remove(key);
    }
    m.released_at = None;
    m.extra.insert("protected_at".into(), stamp.into());
    m
}

fn restore_in(home: &Home, id: &TaskId) -> Result<(PathBuf, Vec<TaskId>)> {
    let _lock = home.lock()?;
    let (name, mut entry, in_trash) = match latest_entry(home, id) {
        Ok(found) => found,
        Err(e) => match empty::latest_emptied(home, id) {
            Some((name, entry)) => return empty::recreate(home, &name, &entry),
            None => return Err(e),
        },
    };
    let primary = TaskId::new(&entry.task)?;
    let main = home.load(&primary)?;
    let names_it = main.extra_str("trash_path").as_deref() == entry.path.to_str();
    // A restore cut short already opened it: its marker says so.
    let restored_before = entry.restoring_at.is_some() && main.released_at.is_none();
    if !names_it && !restored_before {
        bail!(
            "{primary}'s record no longer names {} (the id was used again); restore by hand: git -C {} worktree move {} <path>",
            entry.path.display(),
            entry.repo.display(),
            entry.path.display()
        );
    }
    if !main
        .worktree
        .as_deref()
        .is_some_and(|wt| same_path(wt, &entry.worktree))
    {
        bail!(
            "{} is not {primary}'s recorded worktree; restore by hand",
            entry.worktree.display()
        );
    }
    if in_trash {
        match checkout_of(&entry.path) {
            Ok(now) if now == entry.checkout => {}
            Ok(_) => bail!(
                "the checkout in {} changed in the trash; restore it by hand",
                entry.path.display()
            ),
            Err(keep) => bail!("reading {}: {keep}", entry.path.display()),
        }
        if let Some(keep) = used(home, &entry.path) {
            bail!("{} stays in the trash: {keep}", entry.path.display());
        }
        if entry.worktree.try_exists().unwrap_or(true) {
            bail!("{} is taken; restore by hand", entry.worktree.display());
        }
    }
    let stamp = now_utc();
    if entry.restoring_at.is_none() {
        entry.restoring_at = Some(stamp.clone());
        write_entry(home, &name, &entry).map_err(anyhow::Error::msg)?;
    }
    if in_trash {
        let from = entry.path.to_str().context("trash path is not UTF-8")?;
        let to = entry
            .worktree
            .to_str()
            .context("worktree path is not UTF-8")?;
        repo::run("git", &["worktree", "move", from, to], Some(&entry.repo))
            .with_context(|| format!("moving {primary}'s worktree back"))?;
    }
    let opened = reopen_all(home, &entry, main, names_it, &stamp)?;
    std::fs::remove_file(manifest_path(home, &name))
        .with_context(|| format!("removing the manifest of {name}"))?;
    Ok((entry.worktree, opened))
}

/// Opens again every task released with `entry` whose record still says
/// so, then its own task (`main`): the peers first, the task last, since its
/// record is what a retry goes by.
fn reopen_all(
    home: &Home,
    entry: &TrashEntry,
    main: TaskMeta,
    names_it: bool,
    stamp: &str,
) -> Result<Vec<TaskId>> {
    let primary = main.id.clone();
    let mut opened = Vec::new();
    for peer in &entry.with {
        let oid = TaskId::new(&peer.task)?;
        let m = home.load(&oid)?;
        if m.released_at.as_deref() == Some(peer.released_at.as_str())
            && m.worktree.as_deref() == Some(peer.worktree.as_path())
            && same_path(&peer.worktree, &entry.worktree)
        {
            home.save(&reopen_restored(m, stamp))?;
            opened.push(oid);
        } else if m.released_at.is_some() {
            eprintln!(
                "kitchn: {} was released with {primary} but its record moved on; left as it is",
                peer.task
            );
        }
    }
    if main.released_at.is_some() || names_it {
        home.save(&reopen_restored(main, stamp))?;
    }
    opened.push(primary);
    Ok(opened)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::BlockId;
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
                "-c",
                "tag.gpgsign=false",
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
    /// `tmp/wt` on branch `cook`. Git ignores the cook's report, as kitchn
    /// arranges in real repositories.
    fn repo_with_worktree(tmp: &Path) -> (PathBuf, PathBuf) {
        let root = tmp.join("repo");
        fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        sh(&root, &["init", "-q"]);
        fs::create_dir_all(root.join(".git/info")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(root.join(".git/info/exclude"), ".kr-report.md\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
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

    fn head(wt: &Path) -> String {
        sh(wt, &["rev-parse", "HEAD"]).trim().to_owned()
    }

    #[test]
    fn a_release_closes_the_cook_before_its_jobs_pane() {
        // How Rex answers each close, and what is then closed and released.
        for (cook_exit, jobs_exit, asked, released) in [
            (0, 0, vec!["block:1", "block:2"], true),
            (1, 0, vec!["block:1"], false),
            (0, 1, vec!["block:1", "block:2"], false),
        ] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = Home::new(tmp.path().join("kr"));
            let rex = crate::test_rex::script(
                tmp.path(),
                &format!(
                    "  'block close'*block:1) exit {cook_exit} ;;\n  'block close'*block:2) exit {jobs_exit} ;;"
                ),
            );
            let mut cook = meta("shop-i7", Role::Cook, tmp.path(), None);
            cook.block = BlockId::new("block:1").ok();
            cook.extra.insert("jobs_block".into(), "block:2".into());
            home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
            let plan = Plan::Release { remove: None };
            let done = effects(&home, &rex, &cook, &plan, None, "2026-12-24T00:00:00Z");
            assert_eq!(done.is_ok(), released, "{cook_exit} {jobs_exit}");
            let calls = crate::test_rex::calls(tmp.path());
            let closes: Vec<&str> = calls
                .lines()
                .filter_map(|l| l.strip_prefix("block close -s "))
                .filter_map(|l| l.split(' ').next())
                .collect();
            assert_eq!(closes, asked);
            let after = home.load(&cook.id).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(after.released_at.is_some(), released);
        }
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
            // The branch `repo_with_worktree` makes.
            branch: (role == Role::Cook && wt.is_some()).then(|| "cook".to_owned()),
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: BTreeMap::new(),
        }
    }

    /// The plan removes `wt` at its current HEAD.
    #[track_caller]
    fn assert_removes(plan: &Plan, wt: &Path) {
        let Plan::Release { remove: Some(r) } = plan else {
            unreachable!("expected a removal of {}, got {plan:?}", wt.display())
        };
        assert_eq!(r.worktree, wt);
        assert_eq!(r.head, head(wt));
        assert_ne!(r.proof, [] as [(String, String); 0]);
    }

    fn none() -> Inventory {
        Inventory::default()
    }

    fn task_id(s: &str) -> TaskId {
        TaskId::new(s).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn pair(name: &str, sha: &str) -> (String, String) {
        (name.to_owned(), sha.to_owned())
    }

    const SHA_A: &str = "0de8d84cbcbeaaa307d07eb991a15d970af8deb5";
    const SHA_B: &str = "56a810a5aa68e3cfd33f81bb3820265b75f9f957";

    #[test]
    fn ls_remote_output_gives_the_branch_tips() {
        let text = format!("{SHA_A}\trefs/heads/cook\n{SHA_B}\trefs/heads/main\n");
        assert_eq!(
            parse_ls_remote(&text),
            Ok(vec![
                pair("refs/heads/cook", SHA_A),
                pair("refs/heads/main", SHA_B)
            ])
        );
        assert_eq!(parse_ls_remote(""), Ok(vec![]));
    }

    #[test]
    fn odd_ls_remote_output_proves_nothing() {
        for text in [
            "not a line\n".to_owned(),
            format!("{SHA_A}\trefs/tags/v1\n"),
            "abc\trefs/heads/main\n".to_owned(),
        ] {
            assert!(
                matches!(parse_ls_remote(&text), Err(Keep::Unknown(_))),
                "{text:?}"
            );
        }
    }

    #[test]
    fn other_refs_leave_out_the_own_ref_and_tags_of_no_commit() {
        let tree = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
        let text = format!(
            "{SHA_A}\tcommit\t\t\trefs/heads/cook\n\
             {SHA_B}\tcommit\t\t\trefs/heads/main\n\
             {SHA_A}\tcommit\t\t\trefs/tags/cook\n\
             {tree}\ttag\t{SHA_B}\tcommit\trefs/tags/v1\n\
             {tree}\ttree\t\t\trefs/tags/a-tree\n\
             {tree}\ttag\t{tree}\ttree\trefs/tags/tree-note\n"
        );
        assert_eq!(
            other_refs(&text, Some("refs/heads/cook")),
            Ok(vec![
                pair("refs/heads/main", SHA_B),
                pair("refs/tags/cook", SHA_A),
                pair("refs/tags/v1", SHA_B),
            ])
        );
        assert_eq!(other_refs(&text, None).map(|t| t.len()), Ok(4));
        assert_eq!(other_refs("", None), Ok(vec![]));
    }

    #[test]
    fn odd_for_each_ref_output_proves_nothing() {
        for text in [
            "garbage\n".to_owned(),
            format!("{SHA_A} refs/heads/main\n"),
            "abc\tcommit\t\t\trefs/heads/main\n".to_owned(),
        ] {
            assert!(
                matches!(other_refs(&text, None), Err(Keep::Unknown(_))),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_tag_of_a_tree_does_not_spoil_a_valid_proof() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        commit(&wt, "b.txt");
        sh(&root, &["merge", "-q", "--ff-only", "cook"]);
        sh(&root, &["tag", "a-tree", "main^{tree}"]);
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_removes(&judge(&cook, &TaskState::Done, &none()), &wt);
    }

    #[test]
    fn a_child_that_reads_no_input_cannot_outlast_the_limit() {
        let started = Instant::now();
        let input = "x".repeat(4 << 20);
        let r = run_bounded(
            Command::new("sleep").arg("30"),
            &input,
            Duration::from_millis(300),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(r, None);
        // Far below the child's 30 s, with room for a loaded machine.
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_helper_holding_the_output_open_is_killed_with_its_group() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let pid_file = tmp.path().join("helper.pid");
        let exited = tmp.path().join("exited");
        // The helper records itself; the direct child waits for that, prints,
        // marks that it reached its end and exits, leaving the helper
        // holding stdout. Paths go in as quoted arguments.
        let script = r#"sh -c 'echo $$ > "$1"; exec sleep 30' helper "$1" &
            while [ ! -s "$1" ]; do sleep 0.01; done
            echo hi
            : > "$2""#;
        let started = Instant::now();
        let r = run_bounded(
            Command::new("sh")
                .args(["-c", script, "child"])
                .arg(&pid_file)
                .arg(&exited),
            "",
            // Seconds for the child's own work on a loaded machine; the
            // helper's 30 s is what the bound below rules out.
            Duration::from_secs(5),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(r, None, "the helper kept stdout past the limit");
        assert!(
            exited.exists(),
            "the direct child exited: the helper, not the child, held the run"
        );
        assert!(started.elapsed() < Duration::from_secs(20));
        let pid = fs::read_to_string(&pid_file).unwrap_or_default();
        let pid = pid.trim();
        assert_ne!(pid, "");
        let alive = || {
            Command::new("kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        let waiting = Instant::now();
        while alive() && waiting.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(), "the helper {pid} was killed with the group");
    }

    #[test]
    fn a_bounded_command_finishes_or_is_killed_at_its_limit() {
        let done = run_bounded(
            Command::new("sh").args(["-c", "cat; printf ' out'"]),
            "in",
            Duration::from_secs(5),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(done, Some((Some(0), "in out".to_owned())));
        let started = Instant::now();
        let stalled = run_bounded(
            Command::new("sleep").arg("30"),
            "",
            Duration::from_millis(200),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(stalled, None);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(
            run_bounded(
                &mut Command::new("/no/such/program"),
                "",
                Duration::from_secs(1)
            )
            .is_err()
        );
    }

    #[test]
    fn a_pushed_clean_cook_is_released_with_origin_s_branch_as_proof() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = with_origin(tmp.path());
        commit(&wt, "b.txt");
        sh(&wt, &["push", "-q", "origin", "cook"]);
        let m = meta("r-c1", Role::Cook, &root, Some(&wt));
        let plan = judge(&m, &TaskState::Done, &none());
        let Plan::Release { remove: Some(r) } = &plan else {
            unreachable!("{plan:?}")
        };
        assert_eq!(r.worktree, wt);
        assert_eq!(r.head, head(&wt));
        assert_eq!(r.evidence, Evidence::Origin);
        assert_eq!(r.checkout.branch.as_deref(), Some("refs/heads/cook"));
        assert_eq!(r.proof, vec![pair("refs/heads/cook", &head(&wt))]);
        assert_removes(&judge(&m, &TaskState::Failed, &none()), &wt);
    }

    #[test]
    fn a_working_blocked_or_starting_worker_is_kept() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let m = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_removes(&judge(&m, &TaskState::Done, &none()), &wt);
        for state in [
            TaskState::Working,
            TaskState::Blocked("question".into()),
            TaskState::Starting,
        ] {
            assert_eq!(
                judge(&m, &state, &none()),
                Plan::Keep(Keep::Worker(state.clone()))
            );
        }
    }

    #[test]
    fn a_protected_task_is_kept() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let mut m = meta("r-c1", Role::Cook, &root, Some(&wt));
        m.extra
            .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        assert_eq!(
            judge(&m, &TaskState::Done, &none()),
            Plan::Keep(Keep::Protected)
        );
    }

    #[test]
    fn a_detached_task_s_checkout_is_its_recorded_commit_detached() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let at = head(&wt);
        sh(&wt, &["checkout", "-q", "--detach"]);
        let now = checkout_of(&wt).unwrap_or_else(|e| unreachable!("{e:?}"));
        let mut commis = meta("r-x1", Role::Commis, &root, Some(&wt));
        commis.extra.insert("base".into(), at.clone().into());
        assert_eq!(not_its_checkout(&commis, &now), None);
        let mut review = meta("r-pr1", Role::Expediter, &root, Some(&wt));
        review.extra.insert("head".into(), at.into());
        assert_eq!(not_its_checkout(&review, &now), None);
    }

    #[test]
    fn a_branch_or_another_commit_at_a_detached_task_s_path_is_kept() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let changed = Some(Keep::Changed("the checkout at its worktree path"));
        let mut commis = meta("r-x1", Role::Commis, &root, Some(&wt));
        commis.extra.insert("base".into(), head(&wt).into());
        // The same commit, but on a branch: another task's checkout.
        let on_branch = checkout_of(&wt).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!(not_its_checkout(&commis, &on_branch), changed);
        // Detached, at another commit.
        sh(&wt, &["checkout", "-q", "--detach"]);
        let mut other = commis.clone();
        other.extra.insert("base".into(), "0".repeat(40).into());
        let detached = checkout_of(&wt).unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!(not_its_checkout(&other, &detached), changed);
    }

    #[test]
    fn a_detached_task_with_no_recorded_commit_is_kept() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        sh(&wt, &["checkout", "-q", "--detach"]);
        let now = checkout_of(&wt).unwrap_or_else(|e| unreachable!("{e:?}"));
        let plan = meta("r-plan", Role::Gardener, &root, Some(&wt));
        assert!(matches!(
            not_its_checkout(&plan, &now),
            Some(Keep::Unknown(why)) if why.contains("base")
        ));
    }

    #[test]
    fn untracked_or_uncommitted_changes_keep_any_role() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        fs::write(wt.join("new.txt"), "n\n").unwrap_or_else(|e| unreachable!("{e}"));
        let commis = meta("r-x1", Role::Commis, &root, Some(&wt));
        assert_eq!(
            judge(&commis, &TaskState::Done, &none()),
            Plan::Keep(Keep::Dirty)
        );
        fs::remove_file(wt.join("new.txt")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join("a.txt"), "changed\n").unwrap_or_else(|e| unreachable!("{e}"));
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Dirty)
        );
    }

    #[test]
    fn untracked_files_count_even_when_git_hides_them() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        sh(&root, &["config", "status.showUntrackedFiles", "no"]);
        fs::create_dir_all(wt.join("new")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join("new/n.txt"), "n\n").unwrap_or_else(|e| unreachable!("{e}"));
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Dirty)
        );
    }

    #[test]
    fn commits_not_on_origin_keep_any_role() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = with_origin(tmp.path());
        commit(&wt, "b.txt");
        commit(&wt, "c.txt");
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unpushed(2))
        );
        let insp = meta("r-i1", Role::Inspector, &root, Some(&wt));
        assert_eq!(
            judge(&insp, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unpushed(2))
        );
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
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unreachable)
        );
    }

    #[test]
    fn a_branch_deleted_on_origin_is_no_proof() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = with_origin(tmp.path());
        commit(&wt, "b.txt");
        sh(&wt, &["push", "-q", "origin", "cook"]);
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_removes(&judge(&cook, &TaskState::Done, &none()), &wt);
        sh(&tmp.path().join("origin.git"), &["branch", "-qD", "cook"]);
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unpushed(1))
        );
    }

    #[test]
    fn a_stale_tracking_ref_outside_a_narrowed_refspec_is_no_proof() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = with_origin(tmp.path());
        commit(&wt, "b.txt");
        sh(&wt, &["push", "-q", "origin", "cook"]);
        sh(
            &root,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/main:refs/remotes/origin/main",
            ],
        );
        sh(&tmp.path().join("origin.git"), &["branch", "-qD", "cook"]);
        sh(&root, &["fetch", "-q", "--prune", "origin"]);
        assert_ne!(sh(&root, &["branch", "-r", "--list", "origin/cook"]), "");
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unpushed(1))
        );
    }

    #[test]
    fn judging_changes_no_ref_even_when_origin_offers_tags() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = with_origin(tmp.path());
        let bare = tmp.path().join("origin.git");
        sh(&bare, &["tag", "v9", "main"]);
        sh(&root, &["config", "remote.origin.tagOpt", "--tags"]);
        let refs = || {
            sh(
                &root,
                &["for-each-ref", "--format=%(objectname) %(refname)"],
            )
        };
        let before = refs();
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_removes(&judge(&cook, &TaskState::Done, &none()), &wt);
        assert_eq!(refs(), before);
        assert!(!before.contains("refs/tags/v9"));
    }

    #[test]
    fn without_origin_commits_must_be_on_another_branch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_removes(&judge(&cook, &TaskState::Done, &none()), &wt);
        commit(&wt, "b.txt");
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unshared(1))
        );
        sh(&root, &["merge", "-q", "--ff-only", "cook"]);
        assert_removes(&judge(&cook, &TaskState::Done, &none()), &wt);
    }

    #[test]
    fn without_origin_a_tag_named_like_the_branch_is_not_the_branch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        sh(&root, &["tag", "cook", "main"]);
        commit(&wt, "b.txt");
        commit(&wt, "c.txt");
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unshared(2))
        );
    }

    #[test]
    fn without_origin_a_detached_head_counts_against_every_branch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        commit(&wt, "b.txt");
        sh(&wt, &["checkout", "-q", "--detach"]);
        // A task that records no branch: only the proof decides.
        let mut cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        cook.branch = None;
        assert_removes(&judge(&cook, &TaskState::Done, &none()), &wt);
        commit(&wt, "c.txt");
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unshared(1))
        );
    }

    #[test]
    fn a_worktree_git_cannot_read_is_kept() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let plain = tmp.path().join("plain");
        fs::create_dir_all(&plain).unwrap_or_else(|e| unreachable!("{e}"));
        let cook = meta("r-c1", Role::Cook, tmp.path(), Some(&plain));
        assert!(matches!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unknown(_))
        ));
    }

    #[test]
    fn a_worktree_path_that_cannot_be_read_is_not_absence() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let locked = tmp.path().join("locked");
        fs::create_dir_all(locked.join("wt")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let cook = meta("r-c1", Role::Cook, &root, Some(&locked.join("wt")));
        let plan = judge(&cook, &TaskState::Done, &none());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(plan, Plan::Keep(Keep::Unknown(_))), "{plan:?}");
        drop(wt);
    }

    #[test]
    fn an_unreadable_record_keeps_every_worktree() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        let inventory = Inventory {
            open: vec![cook.clone()],
            unreadable: vec!["tasks/r-i1/meta.json: bad JSON".into()],
            ..Inventory::default()
        };
        assert_eq!(
            judge(&cook, &TaskState::Done, &inventory),
            Plan::Keep(Keep::Unreadable("tasks/r-i1/meta.json: bad JSON".into()))
        );
        let bare = meta("r-c2", Role::Cook, &root, None);
        assert_eq!(
            judge(&bare, &TaskState::Done, &inventory),
            Plan::Release { remove: None }
        );
    }

    #[test]
    fn a_worktree_used_outside_the_run_stays_for_its_user() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        let insp = meta("r-i1", Role::Inspector, &root, Some(&wt));
        let inventory = Inventory {
            open: vec![cook.clone(), insp.clone()],
            unreadable: Vec::new(),
            ..Inventory::default()
        };
        // The cook is still working: the inspection goes, the worktree stays.
        let plans = plan_batch(
            &[(cook, TaskState::Working), (insp.clone(), TaskState::Done)],
            &inventory,
        );
        let lines: Vec<String> = plans.iter().map(|(m, p)| preview_line(&m.id, p)).collect();
        assert_eq!(
            lines,
            [
                "release r-i1 (worktree stays: r-c1 uses it)",
                "keep    r-c1: worker is working"
            ]
        );
    }

    #[test]
    fn a_finished_pair_has_one_owner_judged_last() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        commit(&wt, "b.txt");
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        let insp = meta("r-c1-inspect-1", Role::Inspector, &root, Some(&wt));
        let inventory = Inventory {
            open: vec![cook.clone(), insp.clone()],
            unreadable: Vec::new(),
            ..Inventory::default()
        };
        for tasks in [
            vec![
                (cook.clone(), TaskState::Done),
                (insp.clone(), TaskState::Done),
            ],
            vec![
                (insp.clone(), TaskState::Done),
                (cook.clone(), TaskState::Done),
            ],
        ] {
            let plans = plan_batch(&tasks, &inventory);
            let lines: Vec<String> = plans.iter().map(|(m, p)| preview_line(&m.id, p)).collect();
            assert_eq!(
                lines,
                [
                    "release r-c1-inspect-1 (worktree stays: r-c1 uses it)",
                    "keep    r-c1: 1 commit(s) on no other branch (no origin remote)"
                ]
            );
        }
    }

    #[test]
    fn no_worktree_or_a_missing_one_releases_without_removal() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let bare = meta("r-c1", Role::Cook, tmp.path(), None);
        assert_eq!(
            judge(&bare, &TaskState::Done, &none()),
            Plan::Release { remove: None }
        );
        let gone = meta(
            "r-c2",
            Role::Cook,
            tmp.path(),
            Some(&tmp.path().join("gone")),
        );
        assert_eq!(
            preview_line(&gone.id, &judge(&gone, &TaskState::Failed, &none())),
            "release r-c2: no worktree"
        );
    }

    #[test]
    fn keep_lines_say_why() {
        let id = task_id("r-c1");
        assert_eq!(
            preview_line(&id, &Plan::Keep(Keep::Unpushed(3))),
            "keep    r-c1: 3 commit(s) not on origin"
        );
        assert_eq!(
            preview_line(&id, &Plan::Keep(Keep::Worker(TaskState::Starting))),
            "keep    r-c1: worker is starting"
        );
    }

    // ---- the command, through the production Rex adapter ----

    /// A fake `rex`: `session list` answers, `program_status` exits `status`
    /// printing the agent state in `dir/state` (default idle), `block close`
    /// exits `close`. Every call is appended to `calls`.
    fn fake_rex(dir: &Path, status: i32, close: i32) -> RexCli {
        let bin = dir.join("rex");
        let calls = dir.join("calls");
        let state = dir.join("state");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n  'session list') exit 0 ;;\n  *program_status*) s=$(cat '{}' 2>/dev/null || echo idle); r=$(cat '{}.runner' 2>/dev/null || echo done); printf '{{\"records\":[{{\"state\":\"%s\"}},{{\"id\":\"kitchn\",\"state\":\"%s\"}}]}}' \"$s\" \"$r\"; exit {status} ;;\n  'block close'*) exit {close} ;;\nesac\nexit 1\n",
            calls.display(),
            state.display(),
            state.display()
        );
        crate::test_exe::write(&bin, &script);
        RexCli::with_bin(bin)
    }

    fn calls(dir: &Path) -> String {
        fs::read_to_string(dir.join("calls")).unwrap_or_default()
    }

    struct Kitchen {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
        home: Home,
        root: PathBuf,
        wt: PathBuf,
    }

    impl Kitchen {
        fn load(&self, id: &str) -> TaskMeta {
            self.home
                .load(&task_id(id))
                .unwrap_or_else(|e| unreachable!("{e}"))
        }

        /// What dishwash plans for `id` now.
        fn plan(&self, id: &str) -> (TaskMeta, Plan) {
            let m = self.load(id);
            let plan = judge(&m, &TaskState::Done, &none());
            (m, plan)
        }

        /// A finished inspection of the cook, in its worktree.
        fn inspection(&self) -> TaskMeta {
            let mut insp = meta(
                "r-c1-inspect-1",
                Role::Inspector,
                &self.root,
                Some(&self.wt),
            );
            insp.block = Some(BlockId::new("block:2").unwrap_or_else(|e| unreachable!("{e}")));
            self.home
                .save(&insp)
                .unwrap_or_else(|e| unreachable!("{e}"));
            let dir = self.home.task_dir(&insp.id);
            fs::write(dir.join("exit.code"), "0\n").unwrap_or_else(|e| unreachable!("{e}"));
            fs::write(dir.join("inspection.md"), "Verdict: sound\n")
                .unwrap_or_else(|e| unreachable!("{e}"));
            insp
        }
    }

    /// A house with a finished cook `r-c1` (pane `block:1`) in a clean
    /// worktree whose work is all on main (no origin): dishwash would remove
    /// it. Its report sits in the worktree until collected.
    fn kitchen() -> Kitchen {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let dir = tmp.path().to_path_buf();
        let (root, wt) = repo_with_worktree(&dir);
        let home = Home::new(dir.join("home"));
        let mut cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        cook.block = Some(BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")));
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join(".kr-report.md"), "Outcome: done\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        Kitchen {
            _tmp: tmp,
            dir,
            home,
            root,
            wt,
        }
    }

    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut all = BTreeMap::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for entry in fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let bytes = fs::read(&p).unwrap_or_else(|e| unreachable!("{e}"));
                    all.insert(p, bytes);
                }
            }
        }
        all
    }

    /// No code host: a test that needs one gives its own.
    fn no_host(_: &TaskMeta) -> CodeHost {
        CodeHost::Local { name: "app".into() }
    }

    fn run_out(k: &Kitchen, rex: &RexCli, confirm: bool, list: &[&str]) -> Result<String> {
        let ids: Vec<String> = list.iter().map(|s| (*s).to_owned()).collect();
        let washed = run_in(&k.home, rex, confirm, &ids, false, &no_host)?;
        Ok(washed.iter().map(|w| w.ledger() + "\n").collect())
    }

    /// [`kitchen`] with a GitHub origin whose #12 ended in `state`: the cook
    /// made two commits, the sous-chef folded them into one, pushed as #12's
    /// head, and origin squash-merged it and deleted the branch.
    fn squashed(state: ChangeState) -> (Kitchen, CodeHost) {
        let k = kitchen();
        let bare = k.dir.join("origin.git");
        let url = bare.display().to_string();
        sh(&k.dir, &["init", "-q", "--bare", &url]);
        sh(&k.root, &["remote", "add", "origin", &url]);
        commit(&k.wt, "b.txt");
        commit(&k.wt, "c.txt");
        let tree = format!("{}^{{tree}}", head(&k.wt));
        let fold = sh(&k.root, &["commit-tree", &tree, "-p", "main", "-m", "fold"]);
        let fold = fold.trim().to_owned();
        let squash = sh(
            &k.root,
            &["commit-tree", &tree, "-p", "main", "-m", "(#12)"],
        );
        sh(
            &k.root,
            &[
                "push",
                "-q",
                "origin",
                &format!("{fold}:refs/pull/12/head"),
                &format!("{}:refs/heads/main", squash.trim()),
            ],
        );
        let host = crate::change_work::fake::github(&k.dir, state, &fold, "");
        (k, host)
    }

    fn wash(k: &Kitchen, host: &CodeHost, ids: &[&str]) -> String {
        let rex = fake_rex(&k.dir, 0, 0);
        let ids: Vec<String> = ids.iter().map(|s| (*s).to_owned()).collect();
        let host_of = |_: &TaskMeta| host.clone();
        run_in(&k.home, &rex, true, &ids, false, &host_of)
            .unwrap_or_else(|e| unreachable!("{e:#}"))
            .iter()
            .map(|w| w.ledger() + "\n")
            .collect()
    }

    #[test]
    fn a_squash_merged_or_closed_pull_request_with_the_same_files_releases_the_cook() {
        for state in [ChangeState::Merged, ChangeState::Closed] {
            let (k, host) = squashed(state);
            let own = head(&k.wt);
            assert_eq!(
                wash(&k, &no_host(&k.load("r-c1")), &["r-c1"]),
                "keep    r-c1: 2 commit(s) not on origin\n"
            );
            assert_eq!(wash(&k, &host, &["r-c1"]), "released r-c1\n");
            assert!(!k.wt.exists());
            assert_eq!(pinned(&k), Some(own), "its own commits stay pinned");
        }
    }

    #[test]
    fn a_pull_request_merged_at_an_older_head_keeps_the_cook() {
        let (k, host) = squashed(ChangeState::Merged);
        commit(&k.wt, "d.txt");
        assert_eq!(
            wash(&k, &host, &["r-c1"]),
            "keep    r-c1: 3 commit(s) not on origin, and PR #12 is merged without this work\n"
        );
        assert!(k.wt.is_dir());
        assert_eq!(pinned(&k), None);
    }

    /// [`squashed`], but main moved on before the landing: #12's head is the
    /// fold rebased onto it, its `b.txt` as `resolved` when that is given.
    /// Origin squash-merged it; the checkout fetched main at neither step.
    fn rebased(resolved: Option<&str>) -> (Kitchen, CodeHost) {
        let (k, _) = squashed(ChangeState::Merged);
        let sous = k.dir.join("sous");
        let url = k.dir.join("origin.git").display().to_string();
        sh(&k.root, &["push", "-qf", "origin", "main:main"]);
        sh(&k.dir, &["clone", "-q", "-b", "main", &url, "sous"]);
        commit(&sous, "main.txt");
        sh(&sous, &["push", "-q", "origin", "HEAD:main"]);
        for file in ["b.txt", "c.txt"] {
            fs::copy(k.wt.join(file), sous.join(file)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        if let Some(text) = resolved {
            fs::write(sous.join("b.txt"), text).unwrap_or_else(|e| unreachable!("{e}"));
        }
        sh(&sous, &["add", "b.txt"]);
        commit(&sous, "c.txt");
        let theirs = head(&sous);
        sh(&sous, &["push", "-qf", "origin", "HEAD:refs/pull/12/head"]);
        let squash = sh(
            &sous,
            &["commit-tree", "HEAD^{tree}", "-p", "HEAD~1", "-m", "(#12)"],
        );
        let onto_main = format!("{}:refs/heads/main", squash.trim());
        sh(&sous, &["push", "-q", "origin", &onto_main]);
        let host = crate::change_work::fake::github(&k.dir, ChangeState::Merged, &theirs, "");
        (k, host)
    }

    #[test]
    fn a_pull_request_rebased_before_its_merge_releases_the_cook() {
        let (k, host) = rebased(None);
        let own = head(&k.wt);
        let main = |k: &Kitchen| sh(&k.root, &["rev-parse", "origin/main"]);
        let stale = main(&k);
        assert_eq!(wash(&k, &host, &["r-c1"]), "released r-c1\n");
        assert!(!k.wt.exists());
        assert_eq!(pinned(&k), Some(own));
        assert_eq!(main(&k), stale, "no tracking ref moved");
    }

    #[test]
    fn a_rebased_pull_request_without_all_the_work_keeps_the_cook() {
        let (k, host) = rebased(None);
        commit(&k.wt, "d.txt");
        assert_eq!(
            wash(&k, &host, &["r-c1"]),
            "keep    r-c1: 3 commit(s) not on origin, and PR #12 is merged without this work\n"
        );
        let (k, host) = rebased(Some("resolved"));
        assert_eq!(
            wash(&k, &host, &["r-c1"]),
            "keep    r-c1: 2 commit(s) not on origin, and PR #12 is merged without this work\n"
        );
        assert!(k.wt.is_dir());
        assert_eq!(pinned(&k), None);
    }

    #[test]
    fn a_pull_request_whose_head_origin_lacks_keeps_the_cook() {
        let (k, _) = rebased(None);
        let gone = "1".repeat(40);
        let host = crate::change_work::fake::github(&k.dir, ChangeState::Merged, &gone, "");
        let kept = wash(&k, &host, &["r-c1"]);
        assert!(
            kept.contains("its PR could not be read: origin did not give its head 1111"),
            "{kept}"
        );
        assert!(k.wt.is_dir());
    }

    #[test]
    fn a_dirty_worktree_stays_whatever_its_pull_request_says() {
        let (k, host) = squashed(ChangeState::Merged);
        fs::write(k.wt.join("new.txt"), "x").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            wash(&k, &host, &["r-c1"]),
            "keep    r-c1: worktree has uncommitted or untracked changes\n"
        );
        assert!(k.wt.join("new.txt").is_file());
    }

    #[test]
    fn an_open_or_unread_pull_request_proves_nothing() {
        let (k, host) = squashed(ChangeState::Open);
        assert_eq!(
            wash(&k, &host, &["r-c1"]),
            "keep    r-c1: 2 commit(s) not on origin\n"
        );
        let mut cook = k.load("r-c1");
        cook.pr = Some(13);
        k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let kept = wash(&k, &host, &["r-c1"]);
        assert!(
            kept.starts_with(
                "keep    r-c1: 2 commit(s) not on origin, and its PR could not be read: "
            ),
            "{kept}"
        );
        assert!(k.wt.is_dir());
    }

    #[test]
    fn a_commit_made_after_the_pull_request_was_read_keeps_the_worktree() {
        let (k, host) = squashed(ChangeState::Merged);
        let changes = changes_of(&k.home, &["r-c1".into()], &|_| host.clone(), &Reads::Anew)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(matches!(
            changes.values().next(),
            Some(ChangeProof::Holds(_))
        ));
        commit(&k.wt, "late.txt");
        assert_eq!(
            prove(&k.wt, changes.values().next(), &Reads::Anew),
            Err(Keep::Unpushed(3))
        );
    }

    /// [`Kitchen::inspection`] of `r-c1`, as `kitchn inspect` records it.
    fn inspected(k: &Kitchen) -> TaskMeta {
        let mut insp = k.inspection();
        insp.subject = Some(task_id("r-c1"));
        k.home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        insp
    }

    /// The cook released by an earlier run while its inspection ran, which
    /// has finished since.
    fn released_before_its_inspection(k: &Kitchen, host: &CodeHost) {
        let insp = inspected(k);
        let code = k.home.task_dir(&insp.id).join("exit.code");
        fs::remove_file(&code).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            wash(k, host, &["r-c1"]),
            "released r-c1\nkeep    r-c1-inspect-1: worker is working\n"
        );
        fs::write(&code, "0\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(k.wt.is_dir(), "its running inspection uses it");
        assert_eq!(pinned(k), None);
    }

    #[test]
    fn releasing_a_cook_releases_its_finished_inspection_and_moves_the_worktree() {
        let (k, host) = squashed(ChangeState::Merged);
        let own = head(&k.wt);
        inspected(&k);
        let rex = fake_rex(&k.dir, 0, 0);
        assert_eq!(
            run_in(&k.home, &rex, false, &["r-c1".into()], false, &|_| host
                .clone())
            .unwrap_or_else(|e| unreachable!("{e:#}"))
            .iter()
            .map(Washed::ledger)
            .collect::<Vec<_>>(),
            [
                "release r-c1-inspect-1 (worktree stays: r-c1 uses it)".to_owned(),
                format!("release r-c1: {}", k.wt.display()),
            ]
        );
        assert_eq!(
            wash(&k, &host, &["r-c1"]),
            "released r-c1-inspect-1\nreleased r-c1\n"
        );
        assert!(!k.wt.exists());
        assert_eq!(pinned(&k), Some(own));
        assert!(!k.load("r-c1-inspect-1").is_open());
    }

    #[test]
    fn a_cook_that_stays_keeps_its_finished_inspection() {
        let (k, host) = squashed(ChangeState::Merged);
        inspected(&k);
        fs::write(k.wt.join("new.txt"), "x").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            wash(&k, &host, &["r-c1"]),
            "keep    r-c1: worktree has uncommitted or untracked changes\n"
        );
        fs::remove_file(k.wt.join("new.txt")).unwrap_or_else(|e| unreachable!("{e}"));
        let mut cook = k.load("r-c1");
        cook.extra
            .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            wash(&k, &host, &["r-c1"]),
            "keep    r-c1: protected until you decide on it\n"
        );
        assert!(k.load("r-c1-inspect-1").is_open() && k.wt.is_dir());
    }

    #[test]
    fn a_cook_whose_pane_would_not_close_is_finished_by_a_later_run() {
        let (k, host) = squashed(ChangeState::Merged);
        inspected(&k);
        // Rex closes the inspection's pane and refuses the cook's.
        let rex = fake_rex(&k.dir, 0, 0);
        let bin = k.dir.join("rex");
        let script =
            fs::read_to_string(k.dir.join("rex.text")).unwrap_or_else(|e| unreachable!("{e}"));
        let refuses = script.replace(
            "  'block close'*)",
            "  'block close'*block:1*) exit 1 ;;\n  'block close'*)",
        );
        assert_ne!(refuses, script);
        crate::test_exe::write(&bin, &refuses);
        let washed = run_in(&k.home, &rex, true, &["r-c1".into()], false, &|_| {
            host.clone()
        })
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(
            matches!(
                washed.as_slice(),
                [Washed::Released { meta: insp, trash: None, .. }, Washed::Kept { meta: cook, why: Keep::Rex(_) }]
                    if insp.role == Role::Inspector && cook.role == Role::Cook
            ),
            "{washed:?}"
        );
        assert!(k.load("r-c1").is_open() && k.wt.is_dir());
        assert_eq!(wash(&k, &host, &["r-c1"]), "released r-c1\n");
        assert!(!k.wt.exists());
    }

    #[test]
    fn an_inspection_in_another_worktree_is_not_released_with_the_cook() {
        let (k, host) = squashed(ChangeState::Merged);
        let mut insp = inspected(&k);
        insp.worktree = Some(k.root.clone());
        k.home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(wash(&k, &host, &["r-c1"]), "released r-c1\n");
        assert!(k.load("r-c1-inspect-1").is_open());
    }

    #[test]
    fn a_worktree_an_earlier_release_left_is_moved_by_a_later_run() {
        for (ids, released) in [
            (&[][..], "released r-c1-inspect-1\n"),
            (&["r-c1"][..], "released r-c1-inspect-1\nreleased r-c1\n"),
            (&["r-c1-inspect-1"][..], "released r-c1-inspect-1\n"),
        ] {
            let (k, host) = squashed(ChangeState::Merged);
            released_before_its_inspection(&k, &host);
            assert_eq!(wash(&k, &host, ids), released, "{ids:?}");
            assert!(!k.wt.exists(), "{ids:?}");
            assert!(pinned(&k).is_some(), "{ids:?}");
        }
    }

    #[test]
    fn a_result_names_what_uses_a_worktree_that_stays() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/Users/dana");
        let (k, host) = squashed(ChangeState::Merged);
        let insp = inspected(&k);
        let code = k.home.task_dir(&insp.id).join("exit.code");
        fs::remove_file(&code).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let shown = || {
            let ids = ["r-c1".to_owned()];
            let washed = run_in(&k.home, &rex, true, &ids, false, &|_| host.clone())
                .unwrap_or_else(|e| unreachable!("{e:#}"));
            render(&look, &washed, true, Path::new(TRASH), &ids)
        };
        let text = shown();
        assert!(
            text.contains("worktree stays: r-c1-inspect-1 uses it"),
            "{text}"
        );
        assert!(!text.contains("no worktree to move"), "{text}");
        // Once it moves, nothing says that it stays.
        fs::write(&code, "0\n").unwrap_or_else(|e| unreachable!("{e}"));
        let text = shown();
        assert!(text.contains("worktree moves with r-c1"), "{text}");
        assert!(!text.contains("worktree stays"), "{text}");
    }

    #[test]
    fn a_failed_run_kept_every_task_and_a_later_protection_is_not_reported() {
        use crate::release_kept::Fate;
        let ids = ["r-c1".to_owned()];
        assert_eq!(
            fates(&Err(anyhow::anyhow!("Rex does not answer")), &ids).ok(),
            Some(vec![(
                task_id("r-c1"),
                Fate::Kept("Rex does not answer".into())
            )])
        );
        let m = |id: &str| meta(id, Role::Cook, Path::new("/r"), None);
        let washed = Ok(vec![
            Washed::Kept {
                meta: m("r-c1"),
                why: Keep::Protected,
            },
            Washed::Kept {
                meta: m("r-c2"),
                why: Keep::Dirty,
            },
            Washed::Released {
                meta: m("r-c3"),
                trash: None,
                with: None,
            },
        ]);
        assert_eq!(
            fates(&washed, &[]).ok(),
            Some(vec![
                (
                    task_id("r-c2"),
                    Fate::Kept("worktree has uncommitted or untracked changes".into())
                ),
                (task_id("r-c3"), Fate::Released)
            ])
        );
    }

    #[test]
    fn preview_leaves_the_house_byte_identical() {
        let k = kitchen();
        // A fallback marker, which collecting would record in meta.json.
        let dir = k.home.task_dir(&task_id("r-c1"));
        fs::write(dir.join("agent.used"), "codex\n").unwrap_or_else(|e| unreachable!("{e}"));
        let before = snapshot(k.home.root());
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, false, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, format!("release r-c1: {}\n", k.wt.display()));
        assert_eq!(snapshot(k.home.root()), before);
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.wt.is_dir());
    }

    #[test]
    fn confirm_closes_the_pane_removes_the_worktree_and_records_it() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1\n");
        assert!(calls(&k.dir).contains("block close -s block:1 block:1"));
        assert!(!k.wt.exists());
        assert_ne!(sh(&k.root, &["branch", "--list", "cook"]), "");
        assert!(k.load("r-c1").released_at.is_some());
        assert!(
            k.home
                .task_dir(&task_id("r-c1"))
                .join("report.md")
                .is_file()
        );
    }

    #[test]
    fn a_running_job_in_the_worktree_keeps_the_task_until_it_ends() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        // The sous-chef's job, running in the cook's worktree.
        let (job, mut child) = crate::jobs::start_in(
            &k.home,
            task_id("shop-sous"),
            Some("poster"),
            crate::jobs::JobRun {
                log: &k.dir.join("post.log"),
                cwd: &k.wt,
                command: &["sleep".to_owned(), "30".to_owned()],
            },
            crate::job_log::Watch::default(),
            None,
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        let out = run_out(&k, &rex, true, &["r-c1"]);
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", job.pgid)])
            .status();
        let _ = child.wait();
        assert_eq!(
            out.ok().as_deref(),
            Some("keep    r-c1: its job 1 (poster) runs\n")
        );
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.load("r-c1").released_at.is_none());
        let out = run_out(&k, &rex, false, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, format!("release r-c1: {}\n", k.wt.display()));
    }

    #[test]
    fn a_refused_status_keeps_the_task_and_its_worktree() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 1, 0);
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.starts_with("keep    r-c1: Rex did not answer clearly about its pane"),
            "{out}"
        );
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.load("r-c1").released_at.is_none());
        assert_eq!(pinned(&k), None);
    }

    #[test]
    fn a_refused_close_keeps_the_task_and_its_pin() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 1);
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.starts_with("keep    r-c1: Rex did not answer clearly about its pane"),
            "{out}"
        );
        assert!(calls(&k.dir).contains("block close"));
        assert!(k.wt.is_dir());
        assert!(k.load("r-c1").released_at.is_none());
        assert_eq!(
            pinned(&k),
            Some(head(&k.wt)),
            "the pin stays: kitchn deletes none"
        );
    }

    /// The pins in the kitchen's repository (ref, commit).
    fn pins(k: &Kitchen) -> Vec<(String, String)> {
        sh(
            &k.root,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/kitchn/kept/",
            ],
        )
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .collect()
    }

    /// The commit the kitchen's only pin names, if there is one.
    fn pinned(k: &Kitchen) -> Option<String> {
        let all = pins(k);
        assert!(all.len() <= 1, "{all:?}");
        all.into_iter().next().map(|(_, sha)| sha)
    }

    #[test]
    fn the_pin_exists_before_the_pane_closes_and_the_worktree_moves() {
        let k = kitchen();
        let seen = k.dir.join("seen");
        let rex = crate::test_rex::script(
            &k.dir,
            &format!(
                "  'session list') exit 0 ;;\n  *program_status*) printf '{{\"records\":[{{\"state\":\"idle\"}}]}}'; exit 0 ;;\n  'block close'*) git -C '{r}' for-each-ref --format='%(objectname)' refs/kitchn/kept/ > '{s}'; test -d '{w}' && echo in-place >> '{s}'; exit 0 ;;",
                r = k.root.display(),
                s = seen.display(),
                w = k.wt.display()
            ),
        );
        let head = head(&k.wt);
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1\n");
        assert_eq!(
            fs::read_to_string(&seen).ok(),
            Some(format!("{head}\nin-place\n")),
            "pinned before the close, moved after it"
        );
        let all = pins(&k);
        assert_eq!(all.len(), 1);
        assert!(
            all.iter()
                .all(|(name, sha)| name.starts_with("refs/kitchn/kept/r-c1-2") && *sha == head),
            "{all:?}"
        );
    }

    #[test]
    fn a_pin_that_cannot_be_made_keeps_the_task() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        // A ref named refs/kitchn/kept leaves no room for pins under it.
        sh(&k.root, &["update-ref", "refs/kitchn/kept", "main"]);
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.starts_with("keep    r-c1: could not pin its HEAD"),
            "{out}"
        );
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.wt.is_dir());
        assert!(k.load("r-c1").released_at.is_none());
        assert_eq!(
            entries(&k.home).unwrap_or_default(),
            [] as [(String, Result<TrashEntry, String>); 0]
        );
    }

    /// Releases the kitchen's cook; returns its trash path.
    fn trashed(k: &Kitchen) -> PathBuf {
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1\n");
        let m = k.load("r-c1");
        PathBuf::from(m.extra_str("trash_path").unwrap_or_default())
    }

    /// A trash entry's name: its folder's.
    fn name_of(trash: &Path) -> String {
        trash
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned())
    }

    #[test]
    fn a_released_worktree_moves_to_the_trash_with_its_record() {
        let k = kitchen();
        let head = head(&k.wt);
        let trash = trashed(&k);
        let m = k.load("r-c1");
        assert!(m.released_at.is_some());
        assert_eq!(m.extra_str("trashed_at"), m.released_at.clone());
        assert!(
            trash.starts_with(k.home.root().join("trash")),
            "{}",
            trash.display()
        );
        assert!(
            trash
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("r-c1-2")),
            "{}",
            trash.display()
        );
        assert!(!trash.to_string_lossy().contains(':'));
        assert!(!k.wt.exists());
        // The checkout is intact there, ignored files included.
        assert_eq!(sh(&trash, &["rev-parse", "HEAD"]).trim(), head);
        assert_eq!(
            sh(&trash, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/cook"
        );
        assert!(trash.join(".kr-report.md").is_file());
    }

    #[test]
    fn a_trashed_worktree_moves_back() {
        let k = kitchen();
        let head = head(&k.wt);
        let trash = trashed(&k);
        sh(
            &k.root,
            &[
                "worktree",
                "move",
                trash.to_str().unwrap_or(""),
                k.wt.to_str().unwrap_or(""),
            ],
        );
        assert!(!trash.exists());
        assert_eq!(sh(&k.wt, &["rev-parse", "HEAD"]).trim(), head);
        assert_eq!(
            sh(&k.wt, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/cook"
        );
        assert_eq!(sh(&k.wt, &["status", "--porcelain"]).trim(), "");
        assert!(k.wt.join(".kr-report.md").is_file());
        assert!(sh(&k.root, &["worktree", "list"]).contains(k.wt.to_str().unwrap_or("?")));
    }

    #[test]
    fn a_git_locked_worktree_is_kept() {
        let k = kitchen();
        sh(&k.root, &["worktree", "lock", k.wt.to_str().unwrap_or("")]);
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            out,
            "keep    r-c1: git has the worktree locked (git worktree unlock)\n"
        );
        assert!(k.wt.is_dir());
        assert_eq!(pinned(&k), None);
    }

    #[test]
    fn restore_brings_the_checkout_back_and_reopen_accepts_the_task() {
        let k = kitchen();
        let head = head(&k.wt);
        let trash = trashed(&k);
        let (back, opened) =
            restore_in(&k.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back, k.wt);
        assert_eq!(opened, vec![task_id("r-c1")]);
        assert!(!trash.exists());
        assert_eq!(sh(&k.wt, &["rev-parse", "HEAD"]).trim(), head);
        assert_eq!(
            sh(&k.wt, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/cook"
        );
        assert!(k.wt.join(".kr-report.md").is_file());
        let m = k.load("r-c1");
        assert!(m.is_open());
        assert!(
            m.extra_str("protected_at").is_some(),
            "restored tasks stay until decided"
        );
        assert!(m.extra_str("trash_path").is_none() && m.extra_str("trashed_at").is_none());
        assert_eq!(pinned(&k), Some(head.clone()), "the pin stays");
        assert_eq!(
            entries(&k.home).unwrap_or_default(),
            [] as [(String, Result<TrashEntry, String>); 0]
        );
        // reopen starts from it: the old pane is gone, the task is open.
        let rex = crate::test_rex::script(&k.dir, "  'block inspect'*) exit 3 ;;");
        assert!(matches!(
            crate::tidy::base(&k.home, &rex, &task_id("r-c1")),
            Ok(crate::tidy::Reopen::From(_))
        ));
        // Nothing left to restore.
        assert!(restore_in(&k.home, &task_id("r-c1")).is_err());
    }

    #[test]
    fn restore_refuses_a_taken_path_or_a_changed_checkout() {
        let k = kitchen();
        let trash = trashed(&k);
        fs::create_dir_all(&k.wt).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(restore_in(&k.home, &task_id("r-c1")).is_err());
        fs::remove_dir(&k.wt).unwrap_or_else(|e| unreachable!("{e}"));
        sh(&trash, &["checkout", "-q", "-b", "other"]);
        assert!(restore_in(&k.home, &task_id("r-c1")).is_err());
        assert!(trash.is_dir());
        assert!(k.load("r-c1").released_at.is_some());
    }

    #[test]
    fn a_release_cut_short_after_the_move_is_finished_by_the_next_run() {
        let k = kitchen();
        let trash = trashed(&k);
        // As if the run stopped right after git worktree move.
        let mut m = k.load("r-c1");
        m.released_at = None;
        k.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1\n");
        let m = k.load("r-c1");
        assert!(m.released_at.is_some());
        assert_eq!(m.extra_str("trash_path"), trash.to_str().map(str::to_owned));
        assert_eq!(entries(&k.home).unwrap_or_default().len(), 1);
        let (back, _) =
            restore_in(&k.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back, k.wt);
    }

    #[test]
    fn empty_agent_records_keep_the_pane() {
        let k = kitchen();
        let rex = crate::test_rex::script(
            &k.dir,
            "  'session list') exit 0 ;;\n  *program_status*) printf '{\"records\":[]}'; exit 0 ;;\n  capture*) printf 'all good'; exit 0 ;;\n  'block close'*) exit 0 ;;",
        );
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            out,
            "keep    r-c1: Rex did not answer clearly about its pane: its pane reports no settled status\n"
        );
        assert!(!crate::test_rex::calls(&k.dir).contains("block close"));
        assert!(k.wt.is_dir());
    }

    #[test]
    fn a_failure_before_the_move_takes_everything_back_and_the_batch_goes_on() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        // A link where the cook's report would be archived.
        let outside = k.dir.join("outside.md");
        fs::write(&outside, "mine\n").unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(
            &outside,
            k.home.task_dir(&task_id("r-c1")).join("report.md"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        // A second finished task after it.
        let mut next = meta("r-c2", Role::Cook, &k.root, None);
        next.done = Some(kitchn_core::MarkedDone {
            at: "2026-12-18T00:00:00Z".into(),
            why: "finished".into(),
        });
        k.home.save(&next).unwrap_or_else(|e| unreachable!("{e}"));
        let out = run_out(&k, &rex, true, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.starts_with("keep    r-c1: could not prove the work is safe: archiving its files"),
            "{out}"
        );
        assert!(out.ends_with("released r-c2\n"), "{out}");
        assert_eq!(fs::read_to_string(&outside).ok().as_deref(), Some("mine\n"));
        assert_eq!(pinned(&k), None);
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.wt.is_dir());
    }

    #[test]
    fn a_reused_task_id_hides_no_trash_entry_and_gets_its_own_pin() {
        let k = kitchen();
        let first = trashed(&k);
        // The same id cooked again, on a new branch at the same path.
        let wt_arg = k.wt.to_str().unwrap_or("");
        sh(
            &k.root,
            &["worktree", "add", "-qb", "cook2", wt_arg, "main"],
        );
        fs::write(k.wt.join(".kr-report.md"), "Outcome: done\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut again = meta("r-c1", Role::Cook, &k.root, Some(&k.wt));
        again.branch = Some("cook2".into());
        again.block = Some(BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")));
        k.home.save(&again).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            entries(&k.home)
                .unwrap_or_default()
                .iter()
                .any(|(n, _)| *n == name_of(&first)),
            "the older entry is still there"
        );
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1\n");
        assert_eq!(entries(&k.home).unwrap_or_default().len(), 2);
        assert_eq!(pins(&k).len(), 2);
        assert!(first.is_dir());
    }

    #[test]
    fn a_cook_with_unshared_work_keeps_the_worktree_its_inspection_leaves() {
        for order in [["r-c1", "r-c1-inspect-1"], ["r-c1-inspect-1", "r-c1"]] {
            let k = kitchen();
            commit(&k.wt, "b.txt");
            k.inspection();
            let rex = fake_rex(&k.dir, 0, 0);
            let out = run_out(&k, &rex, true, &order).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(
                out,
                "released r-c1-inspect-1\nkeep    r-c1: 1 commit(s) on no other branch (no origin remote)\n"
            );
            assert!(k.wt.is_dir());
            assert!(k.load("r-c1").is_open(), "the worktree keeps an open owner");
        }
    }

    #[test]
    fn a_finished_clean_pair_releases_both_and_removes_the_worktree() {
        let k = kitchen();
        k.inspection();
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1-inspect-1\nreleased r-c1\n");
        assert!(!k.wt.exists());
    }

    /// The cook released by hand after dishwash released its inspection
    /// and recorded the checkout it left: only released records name the
    /// worktree now.
    fn left_behind(k: &Kitchen, rex: &RexCli) {
        k.inspection();
        let out =
            run_out(k, rex, true, &["r-c1-inspect-1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1-inspect-1\n");
        let mut cook = k.load("r-c1");
        cook.released_at = Some("2026-12-18T00:00:00Z".into());
        k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_worktree_only_released_tasks_name_is_judged_again() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        left_behind(&k, &rex);
        // The cook recorded no checkout it left: judged alone, it is kept.
        let kept = judge(&k.load("r-c1"), &TaskState::Done, &none());
        assert!(matches!(kept, Plan::Keep(Keep::Unknown(_))), "{kept:?}");
        let preview = run_out(&k, &rex, false, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            preview,
            format!("release r-c1-inspect-1: {}\n", k.wt.display())
        );
        let out = run_out(&k, &rex, true, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1-inspect-1\n");
        assert!(!k.wt.exists());
    }

    #[test]
    fn a_different_checkout_at_a_released_task_s_path_is_never_removed() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        left_behind(&k, &rex);
        // The path now holds another checkout, clean and on a preserved commit.
        let wt_arg = k.wt.to_str().unwrap_or("");
        sh(&k.root, &["worktree", "remove", "--force", wt_arg]);
        sh(
            &k.root,
            &["worktree", "add", "-qb", "other", wt_arg, "main"],
        );
        let out =
            run_out(&k, &rex, true, &["r-c1-inspect-1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            out,
            "keep    r-c1-inspect-1: the checkout at its worktree path changed since it was judged\n"
        );
        assert!(k.wt.is_dir());
    }

    #[test]
    fn a_protected_released_task_keeps_its_worktree() {
        for ids in [&[][..], &["r-c1"][..]] {
            let k = kitchen();
            let insp = k.inspection();
            let rex = fake_rex(&k.dir, 0, 0);
            // Released while the cook used the worktree, then protected.
            let mut m = k.load(insp.id.as_str());
            m.released_at = Some("2026-12-18T00:00:00Z".into());
            m.extra
                .insert("protected_at".into(), "2026-12-18T00:00:01Z".into());
            k.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
            let out = run_out(&k, &rex, true, ids).unwrap_or_else(|e| unreachable!("{e}"));
            assert!(
                out.contains("released r-c1\n") && !out.contains("r-c1-inspect-1\n"),
                "{ids:?}: {out}"
            );
            assert!(
                k.wt.is_dir(),
                "{ids:?}: the protected task's worktree stays"
            );
        }
    }

    /// Gives the kitchen's repository a bare origin whose every answer
    /// first runs `hook` (shell): something happening while dishwash asks.
    fn hooked_origin(k: &Kitchen, hook: &str) {
        let bare = k.dir.join("origin.git");
        sh(
            &k.dir,
            &["init", "-q", "--bare", bare.to_str().unwrap_or("")],
        );
        sh(
            &k.root,
            &["remote", "add", "origin", bare.to_str().unwrap_or("")],
        );
        sh(&k.root, &["push", "-q", "origin", "main", "cook"]);
        let pack = k.dir.join("upload-pack");
        crate::test_exe::write(
            &pack,
            &format!("#!/bin/sh\n{hook}\nexec git-upload-pack \"$@\"\n"),
        );
        sh(
            &k.root,
            &[
                "config",
                "remote.origin.uploadpack",
                pack.to_str().unwrap_or(""),
            ],
        );
    }

    /// [`kitchen`] with two more finished cooks, `r-c2` and `r-c3`, each
    /// pushed from its own worktree, and an origin that runs `hook` too each
    /// time it is asked, after noting it in `asked`.
    fn three_cooks(hook: &str) -> Kitchen {
        let k = kitchen();
        let asked = k.dir.join("asked");
        hooked_origin(&k, &format!("echo asked >> '{}'\n{hook}", asked.display()));
        for n in ["2", "3"] {
            let (branch, wt) = (format!("cook{n}"), k.dir.join(format!("wt{n}")));
            let path = wt.display().to_string();
            sh(&k.root, &["worktree", "add", "-qb", &branch, &path]);
            let mut cook = meta(&format!("r-c{n}"), Role::Cook, &k.root, Some(&wt));
            cook.branch = Some(branch);
            cook.block = BlockId::new(&format!("block:{n}")).ok();
            k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
            fs::write(wt.join(".kr-report.md"), "Outcome: done\n")
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        k
    }

    /// How often [`three_cooks`]' origin was asked since the last look.
    fn times_asked(k: &Kitchen) -> usize {
        let file = k.dir.join("asked");
        let asked = fs::read_to_string(&file).unwrap_or_default();
        let _ = fs::remove_file(&file);
        asked.lines().count()
    }

    #[test]
    fn a_preview_asks_an_origin_once_and_a_release_once_more_for_each_worktree() {
        let k = three_cooks("");
        let rex = fake_rex(&k.dir, 0, 0);
        // The second has work of its own, which origin lacks.
        commit(&k.dir.join("wt2"), "b.txt");
        let shown = run_out(&k, &rex, false, &[]).unwrap_or_else(|e| unreachable!("{e:#}"));
        let lines: Vec<&str> = shown.lines().collect();
        assert_eq!(lines.len(), 3, "{shown}");
        assert!(lines[0].starts_with("release r-c1"), "{shown}");
        assert_eq!(lines[1], "keep    r-c2: 1 commit(s) not on origin");
        assert!(lines[2].starts_with("release r-c3"), "{shown}");
        // Its branches are all here, so listing them is the one connection,
        // however many worktrees.
        assert_eq!(times_asked(&k), 1);

        let done = run_out(&k, &rex, true, &[]).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(
            done,
            "released r-c1\nkeep    r-c2: 1 commit(s) not on origin\nreleased r-c3\n"
        );
        // Each worktree's own: read twice to judge it, and once more before
        // each of the two moves.
        assert_eq!(times_asked(&k), 3 * 2 + 2);
    }

    #[test]
    fn a_relative_origin_is_asked_from_each_worktree() {
        for (url, is) in [
            ("../origin.git", true),
            ("origin.git", true),
            ("./a:b", true),
            ("/srv/origin.git", false),
            ("file:///srv/origin.git", false),
            ("https://example.org/acme/app.git", false),
            ("git@example.org:acme/app.git", false),
        ] {
            assert_eq!(relative(url), is, "{url}");
        }

        let k = three_cooks("");
        let rex = fake_rex(&k.dir, 0, 0);
        let url = ["config", "remote.origin.url", "../origin.git"];
        sh(&k.root, &url);
        // From one folder deeper, the same URL leads nowhere.
        let deep = k.dir.join("deep/wt3");
        fs::create_dir_all(k.dir.join("deep")).unwrap_or_else(|e| unreachable!("{e}"));
        let (from, to) = (k.dir.join("wt3"), deep.display().to_string());
        let from = from.display().to_string();
        sh(&k.root, &["worktree", "move", &from, &to]);
        let mut third = k.load("r-c3");
        third.worktree = Some(deep);
        k.home.save(&third).unwrap_or_else(|e| unreachable!("{e}"));

        let shown = run_out(&k, &rex, false, &[]).unwrap_or_else(|e| unreachable!("{e:#}"));
        let lines: Vec<&str> = shown.lines().collect();
        assert_eq!(lines.len(), 3, "{shown}");
        assert!(lines[0].starts_with("release r-c1"), "{shown}");
        assert!(lines[1].starts_with("release r-c2"), "{shown}");
        assert_eq!(
            lines[2],
            "keep    r-c3: cannot reach origin to prove commits are pushed"
        );
    }

    #[test]
    fn a_preview_asks_a_pull_request_once_for_a_cook_and_its_inspection() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (k, host) = squashed(ChangeState::Merged);
        inspected(&k);
        let rex = fake_rex(&k.dir, 0, 0);
        let asked = AtomicUsize::new(0);
        let host_of = |_: &TaskMeta| {
            asked.fetch_add(1, Ordering::SeqCst);
            host.clone()
        };
        let washed = run_in(&k.home, &rex, false, &[], false, &host_of)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        let goes = |id: &str| {
            washed
                .iter()
                .any(|w| w.meta().id.as_str() == id && matches!(w, Washed::WouldRelease { .. }))
        };
        assert!(goes("r-c1") && goes("r-c1-inspect-1"), "{washed:?}");
        assert_eq!(asked.into_inner(), 1);
    }

    #[test]
    fn an_origin_that_does_not_answer_a_preview_keeps_every_worktree_of_it() {
        let k = three_cooks("exit 1");
        let rex = fake_rex(&k.dir, 0, 0);
        let shown = run_out(&k, &rex, false, &[]).unwrap_or_else(|e| unreachable!("{e:#}"));
        let why = "cannot reach origin to prove commits are pushed";
        assert_eq!(
            shown,
            format!("keep    r-c1: {why}\nkeep    r-c2: {why}\nkeep    r-c3: {why}\n")
        );
        assert_eq!(times_asked(&k), 1, "not waited for again");
    }

    #[test]
    fn a_preview_takes_no_origin_s_answer_for_another_s() {
        let k = three_cooks("");
        let rex = fake_rex(&k.dir, 0, 0);
        // In the third's worktree, origin is elsewhere, and not there.
        sh(&k.root, &["config", "extensions.worktreeConfig", "true"]);
        let gone = k.dir.join("gone.git").display().to_string();
        let bare = k.dir.join("origin.git").display().to_string();
        let elsewhere = format!("url.{gone}.insteadOf");
        let own = ["config", "--worktree", &elsewhere, &bare];
        sh(&k.dir.join("wt3"), &own);
        let shown = run_out(&k, &rex, false, &[]).unwrap_or_else(|e| unreachable!("{e:#}"));
        let last = shown.lines().last().unwrap_or_default();
        assert_eq!(
            last,
            "keep    r-c3: cannot reach origin to prove commits are pushed"
        );
        assert!(shown.starts_with("release r-c1"), "{shown}");
    }

    #[test]
    fn release_keeps_a_worker_that_resumes_while_origin_is_asked() {
        let k = kitchen();
        // `kitchn tell` reaches the worker while dishwash asks origin: it
        // resumes in the same pane.
        let state = k.dir.join("state");
        hooked_origin(&k, &format!("echo working > '{}'", state.display()));
        let (planned, plan) = k.plan("r-c1");
        assert_removes(&plan, &k.wt);
        fs::write(&state, "idle\n").unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let kept =
            release(&k.home, &rex, &planned, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept, Outcome::Kept(Keep::Worker(TaskState::Working)));
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.wt.is_dir());
        assert!(k.load("r-c1").released_at.is_none());
    }

    #[test]
    fn an_open_task_s_path_holding_another_checkout_is_kept() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        let wt_arg = k.wt.to_str().unwrap_or("");
        sh(&k.root, &["worktree", "remove", "--force", wt_arg]);
        sh(
            &k.root,
            &["worktree", "add", "-qb", "other", wt_arg, "main"],
        );
        fs::write(k.wt.join(".kr-report.md"), "Outcome: done\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let out = run_out(&k, &rex, true, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            out,
            "keep    r-c1: the checkout at its worktree path changed since it was judged\n"
        );
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
    }

    #[test]
    fn a_checkout_switched_after_the_proof_is_kept() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        // Once armed, origin's answer switches the worktree to another
        // branch at the same commit, after release read its checkout.
        let arm = k.dir.join("arm");
        hooked_origin(
            &k,
            &format!(
                "if [ -e '{a}' ]; then rm '{a}'; git -C '{w}' checkout -q -b swapped; fi",
                a = arm.display(),
                w = k.wt.display()
            ),
        );
        let (planned, plan) = k.plan("r-c1");
        assert_removes(&plan, &k.wt);
        fs::write(&arm, "").unwrap_or_else(|e| unreachable!("{e}"));
        let kept =
            release(&k.home, &rex, &planned, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            kept,
            Outcome::Kept(Keep::Changed("the checkout at its worktree path"))
        );
        assert!(!arm.exists(), "the switch happened during release");
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
    }

    #[test]
    fn a_folder_holding_another_task_s_record_releases_nothing() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        let other = k.home.task_dir(&task_id("r-x"));
        fs::create_dir_all(&other).unwrap_or_else(|e| unreachable!("{e}"));
        fs::copy(
            k.home.task_dir(&task_id("r-c1")).join("meta.json"),
            other.join("meta.json"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let named = run_out(&k, &rex, true, &["r-x"]);
        assert!(named.is_err(), "{named:?}");
        // Unnamed, the copy is an unreadable record: every worktree stays.
        let all = run_out(&k, &rex, true, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            all.starts_with("keep    r-c1: a task record is unreadable"),
            "{all}"
        );
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.wt.is_dir());
        assert!(k.load("r-c1").released_at.is_none());
    }

    #[test]
    fn a_released_task_is_never_collected_again() {
        let k = kitchen();
        k.inspection();
        let rex = fake_rex(&k.dir, 0, 0);
        let mut cook = k.load("r-c1");
        cook.released_at = Some("2026-12-18T00:00:00Z".into());
        k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let archived = k.home.task_dir(&cook.id).join("report.md");
        fs::write(&archived, "Outcome: done\narchived\n").unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(k.wt.join(".kr-report.md"), "Outcome: done\nnewer\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1\n");
        assert_eq!(
            fs::read_to_string(&archived).ok().as_deref(),
            Some("Outcome: done\narchived\n")
        );
    }

    #[test]
    fn a_house_with_only_unreadable_records_fails_loudly() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let bad = home.task_dir(&task_id("r-bad"));
        fs::create_dir_all(&bad).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(bad.join("meta.json"), "{").unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(tmp.path(), 0, 0);
        for confirm in [false, true] {
            let r = run_in(&home, &rex, confirm, &[], false, &no_host);
            assert!(
                r.as_ref()
                    .is_err_and(|e| e.to_string().contains("cannot be read")),
                "{r:?}"
            );
        }
        // An empty house is not an error.
        let empty = Home::new(tmp.path().join("empty"));
        assert!(run_in(&empty, &rex, false, &[], false, &no_host).is_ok_and(|w| w.is_empty()));
    }

    #[test]
    fn release_keeps_a_task_protected_after_the_judgment() {
        let k = kitchen();
        let (planned, plan) = k.plan("r-c1");
        let mut m = k.load("r-c1");
        m.extra
            .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        k.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let kept =
            release(&k.home, &rex, &planned, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept, Outcome::Kept(Keep::Protected));
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
    }

    #[test]
    fn release_keeps_a_task_whose_pane_changed() {
        let k = kitchen();
        let (planned, plan) = k.plan("r-c1");
        // `kitchn fix` opened a new pane for it.
        let mut m = k.load("r-c1");
        m.block = Some(BlockId::new("block:9").unwrap_or_else(|e| unreachable!("{e}")));
        k.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let kept =
            release(&k.home, &rex, &planned, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept, Outcome::Kept(Keep::Changed("its pane")));
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.wt.is_dir());
    }

    #[test]
    fn release_keeps_a_worktree_a_new_task_started_using() {
        let k = kitchen();
        let (planned, plan) = k.plan("r-c1");
        let insp = meta("r-c1-inspect-1", Role::Inspector, &k.root, Some(&k.wt));
        k.home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let kept =
            release(&k.home, &rex, &planned, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept, Outcome::Kept(Keep::InUse(insp.id)));
        assert!(k.wt.is_dir());
    }

    #[test]
    fn release_keeps_a_worktree_whose_head_moved() {
        let k = kitchen();
        let (planned, plan) = k.plan("r-c1");
        commit(&k.wt, "late.txt");
        let rex = fake_rex(&k.dir, 0, 0);
        let kept =
            release(&k.home, &rex, &planned, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(kept, Outcome::Kept(Keep::Unshared(1))), "{kept:?}");
        assert!(k.wt.is_dir());
    }

    #[test]
    fn release_keeps_a_commit_whose_only_ref_went_away() {
        let k = kitchen();
        commit(&k.wt, "b.txt");
        sh(&k.wt, &["checkout", "-q", "--detach"]);
        sh(&k.root, &["tag", "keep-b", "cook"]);
        sh(&k.root, &["branch", "-qD", "cook"]);
        // A task that records no branch: only the proof decides.
        let mut cook = k.load("r-c1");
        cook.branch = None;
        k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let (planned, plan) = k.plan("r-c1");
        let Plan::Release { remove: Some(r) } = &plan else {
            unreachable!("{plan:?}")
        };
        assert_eq!(r.proof, vec![pair("refs/tags/keep-b", &head(&k.wt))]);
        // Same HEAD, but the tag that kept it is gone.
        sh(&k.root, &["tag", "-d", "keep-b"]);
        let rex = fake_rex(&k.dir, 0, 0);
        let kept =
            release(&k.home, &rex, &planned, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept, Outcome::Kept(Keep::Unshared(1)));
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
    }

    #[test]
    fn a_task_being_given_a_line_is_kept_until_it_is_typed() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        let lines =
            LineLock::take(&k.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e:#}"));
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(out.contains("another kitchn is giving it a line"), "{out}");
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
        drop(lines);
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(out.contains("released r-c1"), "{out}");
    }

    /// A line for a fake program's script: appends to `log` whether another
    /// process holds `home`'s lock now, after `what`.
    /// Asked as a shared lock, so two probes at once do not see each other.
    fn probe(home: &Home, what: &str, log: &Path) -> String {
        format!(
            "perl -e 'use Fcntl qw(:flock); open(F, \">>\", $ARGV[0]) or die; print flock(F, LOCK_SH|LOCK_NB) ? \"{what} free\\n\" : \"{what} held\\n\"' '{}' >> '{}'",
            home.root().join("house.lock").display(),
            log.display()
        )
    }

    /// A Rex under which every worker is idle, that runs `close` (shell) as
    /// a pane closes.
    fn closing_rex(dir: &Path, close: &str) -> RexCli {
        crate::test_rex::script(
            dir,
            &format!(
                "  'session list') exit 0 ;;\n  *program_status*) printf '{{\"records\":[{{\"state\":\"idle\"}}]}}'; exit 0 ;;\n  'block close'*) {close}; exit 0 ;;"
            ),
        )
    }

    #[test]
    fn origin_is_asked_with_no_house_lock_and_each_pane_closes_under_it() {
        let k = three_cooks("");
        let log = k.dir.join("locks");
        let pack = k.dir.join("upload-pack");
        let asks = probe(&k.home, "ask", &log);
        crate::test_exe::write(
            &pack,
            &format!("#!/bin/sh\n{asks}\nexec git-upload-pack \"$@\"\n"),
        );
        let rex = closing_rex(&k.dir, &probe(&k.home, "close", &log));
        let out = run_out(&k, &rex, true, &[]).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(out, "released r-c1\nreleased r-c2\nreleased r-c3\n");
        // Twice each to judge them, then one by one: asked again, released.
        let seen = fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            seen,
            "ask free\n".repeat(3 * 2) + &"ask free\nclose held\n".repeat(3)
        );
    }

    /// A shell line that stops origin's answer number `n` (as [`three_cooks`]
    /// counts them) until the test lets it go, and both ends of that.
    fn stop_at(dir: &Path, n: usize) -> (String, Stop) {
        let (reached, go) = (dir.join("reached"), dir.join("go"));
        for fifo in [&reached, &go] {
            let made = Command::new("mkfifo").arg(fifo).status();
            assert!(made.is_ok_and(|s| s.success()));
        }
        let hook = format!(
            "if [ $(wc -l < '{}') -eq {n} ]; then echo at > '{}'; read go < '{}'; fi",
            dir.join("asked").display(),
            reached.display(),
            go.display()
        );
        // Open both ways, so letting go never waits for a reader.
        let go = fs::OpenOptions::new().read(true).write(true).open(&go);
        let go = go.unwrap_or_else(|e| unreachable!("{e}"));
        let stop = Stop { reached, go };
        (hook, stop)
    }

    /// Where [`stop_at`] stops a pass.
    struct Stop {
        reached: PathBuf,
        go: fs::File,
    }

    impl Stop {
        fn wait(&self) {
            let at = fs::read_to_string(&self.reached).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(at, "at\n");
        }

        fn go(&self) {
            (&self.go)
                .write_all(b"go\n")
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
    }

    #[test]
    fn a_pass_between_two_tasks_lets_records_change_and_keeps_what_changed() {
        let k = three_cooks("");
        // Six answers judge the three cooks, one releases the first: the pass
        // stops as it asks for the second.
        let (hook, stop) = stop_at(&k.dir, 8);
        crate::test_exe::write(
            &k.dir.join("upload-pack"),
            &format!(
                "#!/bin/sh\necho asked >> '{}'\n{hook}\nexec git-upload-pack \"$@\"\n",
                k.dir.join("asked").display()
            ),
        );
        let rex = fake_rex(&k.dir, 0, 0);
        let (free, out) = std::thread::scope(|s| {
            let pass = s.spawn(|| run_out(&k, &rex, true, &[]));
            stop.wait();
            // What an answer, `kitchn protect` and `kitchn reopen` do.
            let held = k.home.try_lock(Duration::ZERO);
            let free = matches!(held, Ok(Some(_)));
            assert!(k.load("r-c1").released_at.is_some());
            let mut second = k.load("r-c2");
            second
                .extra
                .insert("protected_at".into(), "2026-12-26T00:00:00Z".into());
            let mut third = k.load("r-c3");
            third.block = BlockId::new("block:9").ok();
            for m in [&second, &third] {
                k.home.save(m).unwrap_or_else(|e| unreachable!("{e}"));
            }
            drop(held);
            stop.go();
            let out = pass
                .join()
                .unwrap_or_else(|_| unreachable!("dishwash panicked"))
                .unwrap_or_else(|e| unreachable!("{e:#}"));
            (free, out)
        });
        assert!(free, "the pass held the house lock while it asked origin");
        assert_eq!(
            out,
            "released r-c1\nkeep    r-c2: protected until you decide on it\nkeep    r-c3: its pane changed since it was judged\n"
        );
        for wt in ["wt2", "wt3"] {
            assert!(k.dir.join(wt).is_dir(), "{wt}");
        }
        assert_eq!(entries(&k.home).map_or(0, |e| e.len()), 1);
    }

    #[test]
    fn a_second_pass_releases_a_task_once_and_the_first_says_so() {
        let k = kitchen();
        // The first pass stops as it asks origin once more, to release it.
        let (hook, stop) = stop_at(&k.dir, 3);
        let asked = k.dir.join("asked");
        hooked_origin(&k, &format!("echo asked >> '{}'\n{hook}", asked.display()));
        let rex = fake_rex(&k.dir, 0, 0);
        let (first, second) = std::thread::scope(|s| {
            let first = s.spawn(|| run_out(&k, &rex, true, &["r-c1"]));
            stop.wait();
            let second = run_out(&k, &rex, true, &["r-c1"]);
            stop.go();
            (
                first
                    .join()
                    .unwrap_or_else(|_| unreachable!("dishwash panicked")),
                second,
            )
        });
        assert_eq!(second.ok().as_deref(), Some("released r-c1\n"));
        let at = k.load("r-c1").released_at.unwrap_or_default();
        assert_eq!(
            first.ok(),
            Some(format!("skip    r-c1: released at {at}\n"))
        );
        assert_eq!(entries(&k.home).map_or(0, |e| e.len()), 1);
        assert_eq!(pins(&k).len(), 1);
        assert_eq!(calls(&k.dir).matches("block close").count(), 1);
    }

    #[test]
    fn the_last_check_keeps_a_task_whose_record_moved_on() {
        type Change = fn(&mut TaskMeta);
        let changes: [(&str, Change); 4] = [
            ("released", |m| {
                m.released_at = Some("2026-12-26T00:00:00Z".into());
            }),
            ("another worktree", |m| m.worktree = None),
            ("another branch", |m| m.branch = Some("other".into())),
            ("in the trash", |m| {
                m.extra.insert("trash_path".into(), "/trash/x".into());
            }),
        ];
        for (what, change) in changes {
            let k = kitchen();
            let rex = fake_rex(&k.dir, 0, 0);
            let (planned, plan) = k.plan("r-c1");
            let Plan::Release { remove } = &plan else {
                unreachable!("{plan:?}")
            };
            let check = || {
                final_check(&k.home, &rex, &planned, &plan, remove.as_ref())
                    .unwrap_or_else(|e| unreachable!("{e:#}"))
            };
            assert_eq!(check(), None, "{what}");
            let mut m = k.load("r-c1");
            change(&mut m);
            k.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(check(), Some(Keep::Changed("its record")), "{what}");
        }
    }

    #[test]
    fn a_release_that_moves_nothing_is_kept_once_its_worktree_changed() {
        // Its worktree was gone when it was judged, and is back.
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        let cook = k.load("r-c1");
        let gone = Plan::Release { remove: None };
        let kept = release(&k.home, &rex, &cook, &gone, false).ok();
        assert_eq!(
            kept,
            Some(Outcome::Kept(Keep::Changed("its worktree path")))
        );
        // The task it was left to works elsewhere now.
        let insp = k.inspection();
        let shared = Plan::ReleaseShared {
            with: insp.id.clone(),
        };
        let mut moved = insp;
        moved.worktree = Some(k.root.clone());
        k.home.save(&moved).unwrap_or_else(|e| unreachable!("{e}"));
        let kept = release(&k.home, &rex, &cook, &shared, false).ok();
        assert_eq!(
            kept,
            Some(Outcome::Kept(Keep::Changed(
                "the task that shares its worktree"
            )))
        );
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.load("r-c1").released_at.is_none());
    }

    #[test]
    fn a_report_written_after_it_was_copied_keeps_the_task() {
        let k = kitchen();
        // The worker writes it anew as the last check asks about its pane.
        let report = k.wt.join(".kr-report.md");
        let rex = crate::test_rex::script(
            &k.dir,
            &format!(
                "  *program_status*) echo 'Outcome: partial' > '{}'; printf '{{\"records\":[{{\"state\":\"idle\"}}]}}'; exit 0 ;;\n  'block close'*) exit 0 ;;",
                report.display()
            ),
        );
        let (planned, plan) = k.plan("r-c1");
        let kept = release(&k.home, &rex, &planned, &plan, false).ok();
        assert_eq!(
            kept,
            Some(Outcome::Kept(Keep::Changed("its report or plan")))
        );
        assert!(k.wt.is_dir());
        assert!(!k.home.task_dir(&planned.id).join("report.md").exists());
        // Its next run takes the new one with it.
        let done = release(&k.home, &rex, &planned, &plan, false).ok();
        assert!(matches!(done, Some(Outcome::Released(Some(_)))), "{done:?}");
        let kept = fs::read_to_string(k.home.task_dir(&planned.id).join("report.md"));
        assert_eq!(kept.ok().as_deref(), Some("Outcome: partial\n"));
    }

    #[test]
    fn a_trashed_checkout_used_under_another_spelling_is_kept() {
        for (label, spell) in [
            ("symlink", 0_u8),
            ("dot-dot", 1),
            ("an id like the old sentinel", 2),
        ] {
            let k = kitchen();
            let trash = trashed(&k);
            let name = name_of(&trash);
            let (id, path) = match spell {
                0 => {
                    let link = k.dir.join("alias");
                    std::os::unix::fs::symlink(&trash, &link)
                        .unwrap_or_else(|e| unreachable!("{e}"));
                    ("r-c9", link)
                }
                1 => (
                    "r-c9",
                    trash.join("..").join("..").join("trash").join(&name),
                ),
                _ => ("dishwash-trash", trash.clone()),
            };
            let mut other = meta(id, Role::Cook, &k.root, Some(&path));
            other.block = None;
            k.home.save(&other).unwrap_or_else(|e| unreachable!("{e}"));
            let refused = restore_in(&k.home, &task_id("r-c1"))
                .err()
                .map_or_default(|e| e.to_string());
            assert!(
                refused.ends_with(&format!("stays in the trash: {id} uses the worktree")),
                "{label}: {refused}"
            );
            assert!(trash.is_dir(), "{label}");
            assert!(k.load("r-c1").released_at.is_some(), "{label}");
        }
    }

    #[test]
    fn planning_sees_a_user_under_another_spelling() {
        let k = kitchen();
        let insp = k.inspection();
        // The inspection still runs and names the worktree through `..`.
        let mut m = k.load(insp.id.as_str());
        m.worktree = Some(k.wt.join("..").join("wt"));
        k.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        fs::remove_file(k.home.task_dir(&insp.id).join("exit.code"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &["r-c1"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c1\n");
        assert!(k.wt.is_dir(), "the inspection's worktree stays");
        assert_eq!(
            entries(&k.home).unwrap_or_default(),
            [] as [(String, Result<TrashEntry, String>); 0]
        );
    }

    #[test]
    fn a_user_path_that_cannot_be_resolved_keeps_the_worktree() {
        use std::os::unix::fs::PermissionsExt;
        let k = kitchen();
        let closed = k.dir.join("closed");
        fs::create_dir_all(closed.join("inside")).unwrap_or_else(|e| unreachable!("{e}"));
        let mut other = meta("r-c9", Role::Cook, &k.root, Some(&closed.join("inside")));
        other.block = None;
        k.home.save(&other).unwrap_or_else(|e| unreachable!("{e}"));
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &["r-c1"]);
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let out = out.unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.starts_with("keep    r-c1: could not prove the work is safe: resolving"),
            "{out}"
        );
        assert!(k.wt.is_dir());
    }

    /// Rewrites the kitchen's only manifest with `change`.
    fn forge(k: &Kitchen, change: impl FnOnce(&mut TrashEntry)) -> String {
        let all = entries(&k.home).unwrap_or_else(|e| unreachable!("{e}"));
        let Some((name, Ok(mut entry))) = all.into_iter().next() else {
            unreachable!("one manifest")
        };
        change(&mut entry);
        let text = serde_json::to_string(&entry).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(manifest_path(&k.home, &name), text).unwrap_or_else(|e| unreachable!("{e}"));
        name
    }

    #[test]
    fn a_forged_manifest_is_never_acted_on() {
        type Forge = fn(&mut TrashEntry, &Path);
        let cases: [(&str, Forge); 7] = [
            ("pin", |e, _| e.pin = "refs/heads/main".into()),
            ("repo", |e, dir| e.repo = dir.join("nowhere")),
            ("head", |e, _| e.checkout.head = "HEAD~1".into()),
            ("path", |e, dir| e.path = dir.join("elsewhere")),
            ("empty time", |e, _| e.trashed_at = String::new()),
            ("other time", |e, _| {
                e.trashed_at = "2001-01-01T00:00:00Z".into();
            }),
            // A vacant path that is not the task's worktree.
            ("destination", |e, dir| e.worktree = dir.join("vacant")),
        ];
        for (what, change) in cases {
            let k = kitchen();
            let trash = trashed(&k);
            let dir = k.dir.clone();
            forge(&k, |e| change(e, &dir));
            assert!(restore_in(&k.home, &task_id("r-c1")).is_err(), "{what}");
            assert!(trash.is_dir(), "{what}: the checkout stays in the trash");
            assert!(!k.wt.exists() && !k.dir.join("vacant").exists(), "{what}");
            assert!(k.load("r-c1").released_at.is_some(), "{what}");
            assert!(pinned(&k).is_some(), "{what}: the pin stays");
            assert_eq!(entries(&k.home).unwrap_or_default().len(), 1, "{what}");
        }
    }

    #[test]
    fn a_headless_pane_closes_only_on_its_runner_s_settled_status() {
        for (label, runner, status) in [
            ("working", "working", 0),
            ("no runner record", "", 0),
            ("refused", "done", 1),
        ] {
            let k = kitchen();
            let insp = k.inspection();
            // The cook is gone; the inspection is the worktree's last user.
            let mut cook = k.load("r-c1");
            cook.released_at = Some("2026-12-18T00:00:00Z".into());
            k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
            let rex = if runner.is_empty() {
                crate::test_rex::script(
                    &k.dir,
                    "  'session list') exit 0 ;;\n  *program_status*) printf '{\"records\":[{\"state\":\"idle\"}]}'; exit 0 ;;\n  'block close'*) exit 0 ;;",
                )
            } else {
                fs::write(k.dir.join("state.runner"), runner)
                    .unwrap_or_else(|e| unreachable!("{e}"));
                fake_rex(&k.dir, status, 0)
            };
            let out = run_out(&k, &rex, true, &[insp.id.as_str()])
                .unwrap_or_else(|e| unreachable!("{e}"));
            assert!(
                out.starts_with(
                    "keep    r-c1-inspect-1: Rex did not answer clearly about its pane"
                ),
                "{label}: {out}"
            );
            assert!(!calls(&k.dir).contains("block close"), "{label}");
            assert!(k.wt.is_dir(), "{label}");
        }
    }

    #[test]
    fn restore_finishes_a_restore_cut_short_after_the_move() {
        let k = kitchen();
        let trash = trashed(&k);
        // The move back happened, the record was never saved.
        sh(
            &k.root,
            &[
                "worktree",
                "move",
                trash.to_str().unwrap_or(""),
                k.wt.to_str().unwrap_or(""),
            ],
        );
        assert!(k.load("r-c1").released_at.is_some());
        let (back, opened) =
            restore_in(&k.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((back, opened), (k.wt.clone(), vec![task_id("r-c1")]));
        assert!(k.load("r-c1").is_open());
        assert_eq!(pinned(&k), Some(head(&k.wt)), "the pin stays");
        assert_eq!(
            entries(&k.home).unwrap_or_default(),
            [] as [(String, Result<TrashEntry, String>); 0]
        );
    }

    #[test]
    fn restore_reopens_every_task_released_with_the_worktree() {
        let k = kitchen();
        let insp = k.inspection();
        let rex = fake_rex(&k.dir, 0, 0);
        let code = k.home.task_dir(&insp.id).join("exit.code");
        fs::remove_file(&code).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            run_out(&k, &rex, true, &["r-c1"]).unwrap_or_default(),
            "released r-c1\n"
        );
        fs::write(&code, "0\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            run_out(&k, &rex, true, &["r-c1-inspect-1"]).unwrap_or_default(),
            "released r-c1-inspect-1\n"
        );
        assert!(!k.wt.exists());
        // The cook names it, though its inspection moved it.
        let (_, opened) =
            restore_in(&k.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(opened, vec![task_id("r-c1"), task_id("r-c1-inspect-1")]);
        assert!(k.wt.is_dir());
        assert!(k.load("r-c1").is_open() && k.load("r-c1-inspect-1").is_open());
        let gone = crate::test_rex::script(&k.dir, "  'block inspect'*) exit 3 ;;");
        assert!(matches!(
            crate::tidy::base(&k.home, &gone, &task_id("r-c1")),
            Ok(crate::tidy::Reopen::From(_))
        ));
    }

    /// A second finished task with no worktree, after r-c1.
    fn second_task(k: &Kitchen) {
        let mut next = meta("r-c2", Role::Cook, &k.root, None);
        next.done = Some(kitchn_core::MarkedDone {
            at: "2026-12-18T00:00:00Z".into(),
            why: "finished".into(),
        });
        k.home.save(&next).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_copy_that_fails_keeps_the_task_and_the_batch_goes_on() {
        use std::os::unix::fs::PermissionsExt;
        let k = kitchen();
        second_task(&k);
        let dir = k.home.task_dir(&task_id("r-c1"));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &[]);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let out = out.unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.starts_with("keep    r-c1: could not prove the work is safe: copying its files"),
            "{out}"
        );
        assert!(out.ends_with("released r-c2\n"), "{out}");
        assert!(k.wt.is_dir());
        assert_eq!(pinned(&k), None);
    }

    #[test]
    fn a_record_that_cannot_be_saved_before_the_move_takes_everything_back() {
        use std::os::unix::fs::PermissionsExt;
        let k = kitchen();
        second_task(&k);
        let dir = k.home.task_dir(&task_id("r-c1"));
        // The task folder turns read-only while the pane closes.
        let rex = crate::test_rex::script(
            &k.dir,
            &format!(
                "  'session list') exit 0 ;;\n  *program_status*) printf '{{\"records\":[{{\"state\":\"idle\"}}]}}'; exit 0 ;;\n  'block close'*) chmod 500 '{}'; exit 0 ;;",
                dir.display()
            ),
        );
        let out = run_out(&k, &rex, true, &[]);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let out = out.unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.starts_with("keep    r-c1: could not move the worktree to the trash"),
            "{out}"
        );
        assert!(out.ends_with("released r-c2\n"), "{out}");
        assert!(k.wt.is_dir());
        assert_eq!(pinned(&k), Some(head(&k.wt)), "the pin stays");
        assert_eq!(
            entries(&k.home).unwrap_or_default(),
            [] as [(String, Result<TrashEntry, String>); 0]
        );
        assert!(k.load("r-c1").released_at.is_none());
    }

    #[test]
    fn two_entries_at_the_same_second_get_their_own_names_and_pins() {
        let k = kitchen();
        let r = match k.plan("r-c1").1 {
            Plan::Release { remove: Some(r) } => r,
            other => unreachable!("{other:?}"),
        };
        let m = k.load("r-c1");
        let now = "2026-12-18T10:00:00Z";
        let (first, entry) =
            new_entry(&k.home, &m, &r, now).unwrap_or_else(|e| unreachable!("{e}"));
        write_entry(&k.home, &first, &entry).unwrap_or_else(|e| unreachable!("{e}"));
        make_pin(&k.root, &entry.pin, &m.id, &r.checkout).unwrap_or_else(|e| unreachable!("{e}"));
        let (second, again) =
            new_entry(&k.home, &m, &r, now).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(first, "r-c1-2026-12-18T100000Z");
        assert_eq!(second, "r-c1-2026-12-18T100000Z-2");
        assert_ne!(entry.pin, again.pin);
        // A pin alone, with no manifest, takes the name too.
        let _ = std::fs::remove_file(manifest_path(&k.home, &first));
        let (third, _) = new_entry(&k.home, &m, &r, now).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(third, second);
    }

    /// The cook `r-c1` named through a symlinked folder, released while its
    /// inspection runs, then the inspection, which moves the worktree. A
    /// task released long ago at the same path is no peer.
    fn shared_trash(k: &Kitchen) {
        let alias = k.dir.join("alias");
        std::os::unix::fs::symlink(&k.dir, &alias).unwrap_or_else(|e| unreachable!("{e}"));
        let mut cook = k.load("r-c1");
        cook.worktree = Some(alias.join("wt"));
        k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let mut old = meta("r-c0", Role::Cook, &k.root, Some(&k.wt));
        old.released_at = Some("2026-01-01T00:00:00Z".into());
        let stale = Checkout {
            git_dir: format!("{}/.git/worktrees/wt", k.root.display()),
            branch: Some("refs/heads/cook".into()),
            head: "0".repeat(40),
        };
        old.extra.insert(
            CHECKOUT.into(),
            serde_json::to_value(stale).unwrap_or_else(|e| unreachable!("{e}")),
        );
        k.home.save(&old).unwrap_or_else(|e| unreachable!("{e}"));
        let insp = k.inspection();
        let rex = fake_rex(&k.dir, 0, 0);
        let code = k.home.task_dir(&insp.id).join("exit.code");
        fs::remove_file(&code).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            run_out(k, &rex, true, &["r-c1"]).unwrap_or_default(),
            "released r-c1\n"
        );
        fs::write(&code, "0\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            run_out(k, &rex, true, &["r-c1-inspect-1"]).unwrap_or_default(),
            "released r-c1-inspect-1\n"
        );
        assert!(!k.wt.exists());
    }

    #[test]
    fn a_shared_entry_names_the_aliased_cook_and_not_an_old_task_at_the_path() {
        let k = kitchen();
        shared_trash(&k);
        let all = entries(&k.home).unwrap_or_default();
        let [(_, Ok(entry))] = all.as_slice() else {
            unreachable!("{all:?}")
        };
        let cook = k.load("r-c1");
        assert_eq!(
            entry.with,
            vec![Peer {
                task: "r-c1".into(),
                worktree: k.dir.join("alias").join("wt"),
                released_at: cook.released_at.unwrap_or_default(),
            }]
        );
        let (_, opened) =
            restore_in(&k.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(opened, vec![task_id("r-c1"), task_id("r-c1-inspect-1")]);
        assert!(
            k.load("r-c0").released_at.is_some(),
            "the old task stays released"
        );
        // The release-only proof is gone: new pushed work releases it again.
        let cook = k.load("r-c1");
        assert!(!cook.extra.contains_key(CHECKOUT));
        for id in ["r-c1", "r-c1-inspect-1"] {
            let mut m = k.load(id);
            m.extra.remove("protected_at");
            k.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        }
        commit(&k.wt, "c.txt");
        sh(&k.root, &["merge", "-q", "--ff-only", "cook"]);
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &[]).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.contains("released r-c1\n") && out.contains("released r-c1-inspect-1\n"),
            "{out}"
        );
        assert!(!k.wt.exists());
    }

    #[test]
    fn a_shared_restore_cut_short_after_the_move_is_finished_by_a_retry() {
        use std::os::unix::fs::PermissionsExt;
        let k = kitchen();
        shared_trash(&k);
        // The cook's record cannot be saved: the checkout is back, the
        // cook still released.
        let dir = k.home.task_dir(&task_id("r-c1"));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let first = restore_in(&k.home, &task_id("r-c1"));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(first.is_err());
        assert!(k.wt.is_dir());
        assert!(k.load("r-c1").released_at.is_some());
        let (_, opened) =
            restore_in(&k.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(opened, vec![task_id("r-c1"), task_id("r-c1-inspect-1")]);
        assert!(k.load("r-c1").is_open() && k.load("r-c1-inspect-1").is_open());
        assert_eq!(
            entries(&k.home).unwrap_or_default(),
            [] as [(String, Result<TrashEntry, String>); 0]
        );
    }

    #[test]
    fn a_restore_cut_short_after_every_record_is_saved_is_finished_by_a_retry() {
        let k = kitchen();
        trashed(&k);
        let all = entries(&k.home).unwrap_or_default();
        let [(name, Ok(entry))] = all.as_slice() else {
            unreachable!("{all:?}")
        };
        let (name, mut entry) = (name.clone(), entry.clone());
        restore_in(&k.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
        // As if it stopped before removing its manifest, marker set.
        entry.restoring_at = Some("2026-12-18T00:00:00Z".into());
        write_entry(&k.home, &name, &entry).unwrap_or_else(|e| unreachable!("{e}"));
        let (back, opened) =
            restore_in(&k.home, &task_id("r-c1")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((back, opened), (k.wt.clone(), vec![task_id("r-c1")]));
        assert_eq!(
            entries(&k.home).unwrap_or_default(),
            [] as [(String, Result<TrashEntry, String>); 0]
        );
        assert!(k.load("r-c1").is_open());
    }

    #[test]
    fn a_move_that_fails_after_the_rename_keeps_the_manifest_pin_and_record() {
        use std::os::unix::fs::PermissionsExt;
        let k = kitchen();
        let gitdir = k.root.join(".git/worktrees/wt/gitdir");
        fs::set_permissions(&gitdir, fs::Permissions::from_mode(0o444))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let head = head(&k.wt);
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &["r-c1"]);
        fs::set_permissions(&gitdir, fs::Permissions::from_mode(0o644))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let out = out.unwrap_or_else(|e| unreachable!("{e}"));
        assert!(out.contains("the checkout may be in the trash"), "{out}");
        assert!(!k.wt.exists());
        let m = k.load("r-c1");
        let trash = PathBuf::from(m.extra_str("trash_path").unwrap_or_default());
        assert!(trash.is_dir(), "the checkout is in the trash");
        assert_eq!(entries(&k.home).unwrap_or_default().len(), 1);
        assert_eq!(pinned(&k), Some(head));
    }

    #[test]
    fn a_cook_started_from_a_linked_checkout_is_trashed_and_restored() {
        let k = kitchen();
        let start = k.dir.join("start");
        sh(
            &k.root,
            &[
                "worktree",
                "add",
                "-qb",
                "start",
                start.to_str().unwrap_or(""),
            ],
        );
        let wt = k.dir.join("wt2");
        sh(
            &start,
            &["worktree", "add", "-qb", "cook2", wt.to_str().unwrap_or("")],
        );
        fs::write(wt.join(".kr-report.md"), "Outcome: done\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut cook = meta("r-c3", Role::Cook, &start, Some(&wt));
        cook.branch = Some("cook2".into());
        cook.block = Some(BlockId::new("block:3").unwrap_or_else(|e| unreachable!("{e}")));
        k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let out = run_out(&k, &rex, true, &["r-c3"]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out, "released r-c3\n");
        assert!(!wt.exists());
        let (back, _) =
            restore_in(&k.home, &task_id("r-c3")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back, wt);
        assert!(wt.is_dir() && k.load("r-c3").is_open());
    }

    #[test]
    fn entries_order_by_time_then_numeric_suffix() {
        let entry = |task: &str, at: &str| TrashEntry {
            task: task.into(),
            repo: PathBuf::from("/r"),
            worktree: PathBuf::from("/w"),
            path: PathBuf::from("/t"),
            pin: String::new(),
            checkout: Checkout {
                git_dir: String::new(),
                branch: None,
                head: String::new(),
            },
            stash: None,
            with: Vec::new(),
            restoring_at: None,
            emptied_at: None,
            trashed_at: at.into(),
        };
        let t = "2026-12-18T10:00:00Z";
        let a = entry("r-c1", t);
        let key = |name: &str, e: &TrashEntry| order_key(name, e);
        assert_eq!(key("r-c1-2026-12-18T100000Z", &a), Some((t.into(), 1)));
        assert!(key("r-c1-2026-12-18T100000Z-10", &a) > key("r-c1-2026-12-18T100000Z-9", &a));
        // A later time wins whatever the owner's name.
        let later = entry("a-i1", "2026-12-18T10:00:01Z");
        assert!(key("a-i1-2026-12-18T100001Z", &later) > key("r-c1-2026-12-18T100000Z-9", &a));
        // Rejected: no time, another time, a bad suffix.
        assert_eq!(key("r-c1-", &entry("r-c1", "")), None);
        assert_eq!(
            key(
                "r-c1-2026-12-18T100000Z",
                &entry("r-c1", "2001-01-01T00:00:00Z")
            ),
            None
        );
        for bad in ["-1", "-02", "-x", "x"] {
            assert_eq!(
                key(&format!("r-c1-2026-12-18T100000Z{bad}"), &a),
                None,
                "{bad}"
            );
        }
        assert!(!is_utc("2026-12-18 10:00:00Z") && is_utc(t));
    }

    fn washed_meta(id: &str, issue: Option<u64>) -> TaskMeta {
        serde_json::from_value(serde_json::json!({
            "id": id, "role": "cook", "repo": "acme/shop", "root": "/r", "agent": "codex",
            "issue": issue, "branch": format!("dana/{id}"),
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn removal(wt: &str) -> Removal {
        Removal {
            worktree: wt.into(),
            head: "abc".into(),
            checkout: Checkout {
                git_dir: "/r/.git".into(),
                branch: None,
                head: "abc".into(),
            },
            evidence: Evidence::Origin,
            proof: Vec::new(),
        }
    }

    const TRASH: &str = "/Users/dana/.kitchn-rex/trash";

    #[test]
    fn the_preview_groups_releases_and_keeps_and_says_how_to_confirm() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/Users/dana");
        let washed = [
            Washed::Kept {
                meta: washed_meta("shop-i37", Some(37)),
                why: Keep::Unpushed(3),
            },
            Washed::WouldRelease {
                meta: washed_meta("shop-i29", Some(29)),
                plan: Plan::Release {
                    remove: Some(removal("/Users/dana/.kitchn-rex/worktrees/shop/i29")),
                },
            },
            Washed::WouldRelease {
                meta: washed_meta("shop-plan", None),
                plan: Plan::Release { remove: None },
            },
        ];
        assert_eq!(
            render(&look, &washed, false, Path::new(TRASH), &[]),
            "2 can be released · 1 kept   (preview: nothing was moved)\n\
             \n\
             RELEASE\n\
             \x20 shop-i29   #29 shop i29  ~/.kitchn-rex/worktrees/shop/i29\n\
             \x20 shop-plan  shop plan     no worktree to move\n\
             \n\
             KEEP\n\
             \x20 shop-i37  #37 shop i37  3 commit(s) not on origin\n\
             \n\
             next: kitchn dishwash --confirm, once the owner approves   (moves 1 worktree to \
             ~/.kitchn-rex/trash; kitchn dishwash --restore <task> brings one back)\n"
        );
    }

    #[test]
    fn after_confirming_each_moved_worktree_says_how_to_restore_it() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/Users/dana");
        let washed = [
            Washed::Skipped {
                meta: washed_meta("shop-i2", Some(2)),
                at: "2026-12-01T00:00:00Z".into(),
            },
            Washed::Released {
                meta: washed_meta("shop-i29", Some(29)),
                trash: Some(format!("{TRASH}/shop-i29").into()),
                with: None,
            },
            Washed::Released {
                meta: washed_meta("shop-i30", Some(30)),
                trash: None,
                with: None,
            },
        ];
        assert_eq!(
            render(&look, &washed, true, Path::new(TRASH), &[]),
            "released 2 · kept 0 · 1 released before\n\
             \n\
             RELEASED\n\
             \x20 shop-i29  #29 shop i29  moved to ~/.kitchn-rex/trash/shop-i29\n\
             \x20 shop-i30  #30 shop i30  no worktree to move\n\
             \n\
             RELEASED BEFORE\n\
             \x20 shop-i2  #2 shop i2  released at 2026-12-01T00:00:00Z\n\
             \n\
             to bring a worktree back:\n\
             \x20 kitchn dishwash --restore shop-i29\n"
        );
        assert_eq!(
            render(&look, &[], true, Path::new(TRASH), &[]),
            "Nothing open to wash.\n"
        );
    }

    #[test]
    fn a_scoped_preview_suggests_confirming_only_its_tasks() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/Users/dana");
        let washed = [Washed::WouldRelease {
            meta: washed_meta("shop-i29", Some(29)),
            plan: Plan::Release { remove: None },
        }];
        let ids = ["shop-i29".to_owned()];
        let text = render(&look, &washed, false, Path::new(TRASH), &ids);
        assert!(
            text.contains("\nnext: kitchn dishwash --confirm shop-i29, once the owner approves"),
            "{text}"
        );
    }
}
