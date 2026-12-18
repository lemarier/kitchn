//! `kitchn dishwash`: release finished tasks and remove their worktrees, only
//! with proof that nothing in them would be lost.
//!
//! A task is kept while its worker is not done or failed (a task whose pane
//! has not opened yet is starting), while it is protected (`kitchn protect
//! --off` lifts that), and while the worktree it would remove has uncommitted
//! or untracked changes or commits not proven safe elsewhere. The commit check
//! runs for every role, since an inspection shares its cook's worktree. The
//! proof is the set of refs that contain HEAD:
//!
//! - with an `origin` remote, branch tips origin lists now (`git ls-remote`);
//!   a tracking ref left from an earlier fetch proves nothing. A remote that
//!   does not answer keeps the task;
//! - without one (a cook started in a repository with no remote), another
//!   branch, a remote-tracking branch or a tag, never the worktree's own
//!   branch. The branch survives `git worktree remove`, but work that lives on
//!   that one branch only is not proven safe, so the task stays until merged.
//!
//! Tasks that share a worktree are planned together. When every user of a
//! worktree is in the run and finished, one of them (the cook, else the first)
//! owns the decision: the others are released and the owner is judged as the
//! worktree's last user, so the worktree is either removed or keeps an open
//! owner. A released task whose worktree still exists and no open task uses is
//! judged again, so such a worktree is never left behind. Any task folder or
//! worktree path that cannot be read keeps every worktree.
//!
//! The preview writes nothing in kitchn's home: it reads worker output where
//! it is. In each repository it only fetches the objects of origin's tips,
//! with no tags and no ref written.
//!
//! `--confirm` holds the house lock ([`Home::lock`]) for its whole pass; every
//! command that launches a worker or changes protection takes it around its
//! record save. Under it the plan is made from scratch, and before closing a
//! pane and again before removing a worktree each task is checked once more:
//! same pane, not protected, no other user, and the same refs still contain
//! the same HEAD.

use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, RexCli, Role, TaskId, TaskMeta, TaskState, observe, stage};

use crate::launch::{kitchn_exe, spawn_detached};
use crate::repo::{self, Repo};
use crate::util::{now_utc, say};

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
            Self::Unknown(why) => write!(f, "could not prove the work is safe: {why}"),
            Self::Unreadable(why) => {
                write!(
                    f,
                    "a task record is unreadable, it may use this worktree: {why}"
                )
            }
            Self::InUse(other) => write!(f, "{other} uses the worktree"),
            Self::Changed(what) => write!(f, "{what} changed since it was judged"),
        }
    }
}

/// A ref that contains a worktree's HEAD, with the commit it pointed at.
pub type Proof = Vec<(String, String)>;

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
    /// Whether the proof is origin's branches (else local refs).
    origin: bool,
    /// The refs (name, commit) that contained HEAD, sorted.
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

/// The users of worktrees: open tasks, and released tasks the owner
/// protected (a protection keeps the worktree whatever its task's state).
#[derive(Debug, Default, Clone)]
pub struct Inventory {
    /// The open and the protected records.
    pub open: Vec<TaskMeta>,
    /// Why the others could not.
    pub unreadable: Vec<String>,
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
        Ok((inventory, released))
    }

    /// A user other than `except` of `wt`.
    fn user_of(&self, wt: &Path, except: &TaskId) -> Option<TaskId> {
        self.open
            .iter()
            .find(|o| &o.id != except && o.worktree.as_deref() == Some(wt))
            .map(|o| o.id.clone())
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
const CHECKOUT: &str = "worktree_checkout";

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
    match &meta.branch {
        Some(b) if now.branch.as_deref() != Some(format!("refs/heads/{b}").as_str()) => changed,
        Some(_) | None => None,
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
    if let Some(with) = meta
        .worktree
        .as_ref()
        .and_then(|wt| inventory.user_of(wt, &meta.id))
    {
        return Plan::ReleaseShared { with };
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
    match prove(wt) {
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
            .filter(|(m, _)| settled.contains(&&m.id) && m.worktree.as_deref() == Some(wt))
            .min_by_key(|(m, _)| (m.role != Role::Cook, m.id.as_str().to_owned()))
            .map(|(m, _)| m.id.clone())
    };
    let mut plans: Vec<(bool, TaskMeta, Plan)> = Vec::with_capacity(tasks.len());
    for (meta, state) in tasks {
        let plan = match (gate(meta, state), meta.worktree.as_deref()) {
            (Some(keep), _) => Plan::Keep(keep),
            (None, None) => judge(meta, state, inventory),
            (None, Some(wt)) => {
                let users: Vec<&TaskMeta> = inventory
                    .open
                    .iter()
                    .filter(|o| o.id != meta.id && o.worktree.as_deref() == Some(wt))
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
        plans.push((!leaves, meta.clone(), plan));
    }
    // Stable: the tasks that leave their worktree to another go first, so a
    // worktree's owner is judged and released after them.
    plans.sort_by_key(|(after, _, _)| *after);
    plans.into_iter().map(|(_, m, p)| (m, p)).collect()
}

/// How long `git ls-remote` and `git fetch` may take: dishwash holds the
/// house lock meanwhile, and a stalled remote must not hold it for ever.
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
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            kill_group(&mut child);
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if let Ok(read) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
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
fn count_not(wt: &Path, refs: &Proof) -> std::result::Result<u64, Keep> {
    let input = lines("^", refs.iter().map(|(_, sha)| sha.as_str()));
    match git_in(wt, &["rev-list", "--count", "HEAD", "--stdin"], &input)? {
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

/// The worktree's HEAD and the refs that contain it when nothing in it would
/// be lost, else why it stays.
fn prove(wt: &Path) -> std::result::Result<Removal, Keep> {
    clean(wt)?;
    let checkout = checkout_of(wt)?;
    let head = checkout.head.clone();
    let remotes = git_ok(wt, &["remote"])?;
    let with_origin = remotes.lines().any(|r| r.trim() == "origin");
    let refs = if with_origin {
        // Origin's branches now, not tracking refs an earlier fetch left.
        let tips = parse_ls_remote(&git_remote(wt, &["ls-remote", "--heads", "origin"], "")?)?;
        if !tips.is_empty() {
            // Their objects, to compare with; no tag and no ref is written.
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
        tips
    } else {
        let own = checkout.branch.clone();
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
        other_refs(&text, own.as_deref())?
    };
    let ahead = count_not(wt, &refs)?;
    if ahead > 0 {
        return Err(if with_origin {
            Keep::Unpushed(ahead)
        } else {
            Keep::Unshared(ahead)
        });
    }
    let proof = containing(wt, &head, refs)?;
    if proof.is_empty() {
        return Err(Keep::Unknown("no ref contains HEAD".into()));
    }
    Ok(Removal {
        worktree: wt.to_path_buf(),
        head,
        checkout,
        origin: with_origin,
        proof,
    })
}

/// Whether the worktree is clean (untracked files count, explicitly:
/// `status.showUntrackedFiles=no` would hide them).
fn clean(wt: &Path) -> std::result::Result<(), Keep> {
    if git_ok(wt, &["status", "--porcelain", "--untracked-files=all"])?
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
/// branches are read by [`prove`] just before.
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
    if r.origin {
        return None;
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

/// The preview line for a task.
pub fn preview_line(id: &TaskId, plan: &Plan) -> String {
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

/// The last look before an effect, with nothing slow after it: the record
/// reread from its folder (same pane, not protected), the worker observed
/// again and still settled, and for a removal: no other user, the worktree
/// still the task's own checkout and still as proven.
fn final_check(
    home: &Home,
    rex: &RexCli,
    planned: &TaskMeta,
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
    if fresh.released_at.is_none() {
        let state = observe(home, &fresh, rex)?;
        if let Some(keep) = gate(&fresh, &state) {
            return Ok(Some(keep));
        }
    }
    let Some(r) = removal else {
        return Ok(None);
    };
    let (now, _) = Inventory::scan(home)?;
    if let Some(why) = now.unreadable.first() {
        return Ok(Some(Keep::Unreadable(why.clone())));
    }
    if let Some(other) = now.user_of(&r.worktree, &planned.id) {
        return Ok(Some(Keep::InUse(other)));
    }
    if let Some(keep) = still_holds(r) {
        return Ok(Some(keep));
    }
    Ok(not_its_checkout(&fresh, &r.checkout))
}

/// Hands a cook's build output to git-cow before its worktree goes.
fn warm(wt: &Path) {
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

/// Releases a task as planned, under the house lock the caller holds. The
/// slow work first: proving the worktree again from origin, git-cow for a
/// cook's build output when `cow`, copying the worker's files aside (never
/// for a task already released: its copy stays). Then [`final_check`], and
/// right after it the effects: the copy moved into place, the pane closed
/// (stopping when Rex refuses), the worktree removed (never forced: git
/// refuses one with changes), the release recorded. `Some` names why it was
/// kept after all.
fn release(
    home: &Home,
    rex: &RexCli,
    planned: &TaskMeta,
    plan: &Plan,
    cow: bool,
) -> Result<Option<Keep>> {
    let id = &planned.id;
    let removal = match plan {
        Plan::Release { remove: Some(r) } => match prove(&r.worktree) {
            Ok(now) if now == *r => Some(now),
            Ok(_) => return Ok(Some(Keep::Changed("its HEAD or the refs that contain it"))),
            Err(keep) => return Ok(Some(keep)),
        },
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
        Some(stage(home, planned)?)
    } else {
        None
    };
    if let Some(keep) = final_check(home, rex, planned, removal.as_ref())? {
        return Ok(Some(keep));
    }
    let meta = match staged {
        Some(staged) => staged.install(home, &home.load(id)?)?,
        None => home.load(id)?,
    };
    if meta.released_at.is_none()
        && let Some(block) = &meta.block
    {
        rex.close_block(block)
            .with_context(|| format!("closing {id}'s pane; nothing removed"))?;
    }
    if let Some(r) = &removal {
        let wt_arg = r.worktree.to_str().context("worktree path is not UTF-8")?;
        repo::run("git", &["worktree", "remove", wt_arg], Some(&meta.root))
            .with_context(|| format!("removing {id}'s worktree"))?;
    }
    let mut done = home.load(id)?;
    if done.released_at.is_none() {
        done.released_at = Some(now_utc());
        // A worktree left to another task: record which checkout it was.
        if let Plan::ReleaseShared { .. } = plan
            && let Some(wt) = done.worktree.as_deref()
            && present(wt).unwrap_or(false)
            && let Ok(left) = checkout_of(wt)
            && let Ok(value) = serde_json::to_value(left)
        {
            done.extra.insert(CHECKOUT.into(), value);
        }
        home.save(&done)?;
    }
    Ok(None)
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
        m.worktree
            .as_deref()
            .is_some_and(|wt| present(wt).unwrap_or(true) && inventory.user_of(wt, &m.id).is_none())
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
            && !seen.contains(&wt)
        {
            seen.push(wt);
            tasks.push(m);
        }
    }
    Ok((tasks, inventory))
}

/// `kitchn dishwash [--confirm] [ids…]`: previews, or with `confirm` does,
/// the release of the listed tasks (default: every open one).
pub fn run(confirm: bool, ids: &[String]) -> Result<()> {
    let cow = std::env::var_os("KR_NO_COW").is_none_or(|v| v.is_empty()) && on_path("git-cow");
    let released = run_in(
        &Home::from_env()?,
        &RexCli::from_env(),
        confirm,
        ids,
        cow,
        &mut std::io::stdout().lock(),
    )?;
    if released > 0 {
        say(&format!("Released {released} task(s)"));
    }
    Ok(())
}

/// [`run`] with its home, Rex and output given; returns how many tasks it
/// released.
fn run_in(
    home: &Home,
    rex: &RexCli,
    confirm: bool,
    ids: &[String],
    cow: bool,
    out: &mut impl std::io::Write,
) -> Result<u32> {
    // A Rex that does not answer makes every pane look gone, and every
    // worker failed: nothing could be told apart.
    if !rex.answers()? {
        bail!("Rex does not answer; dishwash cannot tell a running worker from a gone one");
    }
    let _lock = if confirm { Some(home.lock()?) } else { None };
    let (tasks, inventory) = select(home, ids)?;
    if tasks.is_empty() {
        if !inventory.unreadable.is_empty() {
            bail!(
                "no task to judge, and records that cannot be read:\n{}",
                inventory.unreadable.join("\n")
            );
        }
        eprintln!("no open tasks");
        return Ok(0);
    }
    let mut judged = Vec::with_capacity(tasks.len());
    for meta in tasks {
        if let Some(at) = &meta.released_at
            && !meta
                .worktree
                .as_deref()
                .is_some_and(|wt| present(wt).unwrap_or(true))
        {
            writeln!(out, "skip    {}: released at {at}", meta.id)?;
            continue;
        }
        let state = observe(home, &meta, rex)?;
        judged.push((meta, state));
    }
    let mut released = 0_u32;
    for (meta, plan) in plan_batch(&judged, &inventory) {
        if !confirm || matches!(plan, Plan::Keep(_)) {
            writeln!(out, "{}", preview_line(&meta.id, &plan))?;
            continue;
        }
        if let Some(keep) = release(home, rex, &meta, &plan, cow)? {
            writeln!(out, "{}", preview_line(&meta.id, &Plan::Keep(keep)))?;
            continue;
        }
        if meta.role == Role::Cook {
            refresh_next(&meta.root);
        }
        released += 1;
        writeln!(out, "released {}", meta.id)?;
    }
    if !confirm {
        eprintln!("preview only; rerun with --confirm after the owner approves");
    }
    Ok(released)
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
        assert!(!r.proof.is_empty());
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
            Command::new("sleep").arg("5"),
            &input,
            Duration::from_millis(300),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(r, None);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_helper_holding_the_output_open_is_killed_with_its_group() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let marker = tmp.path().join("marker");
        let script = format!("(sleep 1; touch '{}') & echo hi", marker.display());
        let started = Instant::now();
        let r = run_bounded(
            Command::new("sh").args(["-c", &script]),
            "",
            Duration::from_millis(300),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(r, None, "the direct child exited, its helper kept stdout");
        assert!(started.elapsed() < Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!marker.exists(), "the helper was killed with the group");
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
        assert!(started.elapsed() < Duration::from_secs(5));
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
        assert!(r.origin);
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
        assert!(!sh(&root, &["branch", "-r", "--list", "origin/cook"]).is_empty());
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
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("rex");
        let calls = dir.join("calls");
        let state = dir.join("state");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n  'session list') exit 0 ;;\n  *program_status*) s=$(cat '{}' 2>/dev/null || echo idle); printf '{{\"records\":[{{\"state\":\"%s\"}}]}}' \"$s\"; exit {status} ;;\n  'block close'*) exit {close} ;;\nesac\nexit 1\n",
            calls.display(),
            state.display()
        );
        fs::write(&bin, script).unwrap_or_else(|e| unreachable!("{e}"));
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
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

    fn run_out(k: &Kitchen, rex: &RexCli, confirm: bool, list: &[&str]) -> Result<String> {
        let ids: Vec<String> = list.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        run_in(&k.home, rex, confirm, &ids, false, &mut out)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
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
        assert!(!sh(&k.root, &["branch", "--list", "cook"]).is_empty());
        assert!(k.load("r-c1").released_at.is_some());
        assert!(
            k.home
                .task_dir(&task_id("r-c1"))
                .join("report.md")
                .is_file()
        );
    }

    #[test]
    fn a_refused_status_stops_the_run_and_keeps_everything() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 1, 0);
        assert!(run_out(&k, &rex, true, &["r-c1"]).is_err());
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
        assert!(k.load("r-c1").released_at.is_none());
    }

    #[test]
    fn a_refused_close_stops_before_removal() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 1);
        assert!(run_out(&k, &rex, true, &["r-c1"]).is_err());
        assert!(k.wt.is_dir());
        assert!(k.load("r-c1").released_at.is_none());
    }

    #[test]
    fn a_missing_rex_stops_the_run() {
        let k = kitchen();
        let rex = RexCli::with_bin(k.dir.join("no-such-rex"));
        assert!(run_out(&k, &rex, true, &[]).is_err());
        assert!(k.wt.is_dir());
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
        use std::os::unix::fs::PermissionsExt;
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
        fs::write(
            &pack,
            format!("#!/bin/sh\n{hook}\nexec git-upload-pack \"$@\"\n"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        fs::set_permissions(&pack, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| unreachable!("{e}"));
        sh(
            &k.root,
            &[
                "config",
                "remote.origin.uploadpack",
                pack.to_str().unwrap_or(""),
            ],
        );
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
        assert_eq!(kept, Some(Keep::Worker(TaskState::Working)));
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
            Some(Keep::Changed("the checkout at its worktree path"))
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
            let mut out = Vec::new();
            let r = run_in(&home, &rex, confirm, &[], false, &mut out);
            assert!(
                r.as_ref()
                    .is_err_and(|e| e.to_string().contains("cannot be read")),
                "{r:?}"
            );
        }
        // An empty house is not an error.
        let empty = Home::new(tmp.path().join("empty"));
        let mut out = Vec::new();
        assert_eq!(
            run_in(&empty, &rex, false, &[], false, &mut out).ok(),
            Some(0)
        );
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
        assert_eq!(kept, Some(Keep::Protected));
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
        assert_eq!(kept, Some(Keep::Changed("its pane")));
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
        assert_eq!(kept, Some(Keep::InUse(insp.id)));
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
        assert!(matches!(kept, Some(Keep::Unshared(1))), "{kept:?}");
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
        assert_eq!(kept, Some(Keep::Unshared(1)));
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
    }

    #[test]
    fn confirm_waits_for_the_house_lock() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 0);
        let held = k.home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        std::thread::scope(|s| {
            let worker = s.spawn(|| run_out(&k, &rex, true, &["r-c1"]));
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(k.wt.is_dir(), "nothing removed while the lock is held");
            // What a launcher does under the lock: it now uses the worktree.
            let insp = meta("r-c1-inspect-1", Role::Inspector, &k.root, Some(&k.wt));
            k.home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
            drop(held);
            let out = worker
                .join()
                .unwrap_or_else(|_| unreachable!("dishwash panicked"))
                .unwrap_or_else(|e| unreachable!("{e}"));
            // The cook goes; the worktree stays for the new inspection.
            assert_eq!(out, "released r-c1\n");
        });
        assert!(k.wt.is_dir());
    }
}
