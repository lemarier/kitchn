//! `kitchn dishwash`: release finished tasks and remove their worktrees, only
//! with proof that nothing in them would be lost.
//!
//! A task is kept while its worker is not done or failed (a task whose pane
//! has not opened yet is starting), while it is protected (`kitchn protect
//! --off` lifts that), and while the worktree it would remove has uncommitted
//! or untracked changes or commits not proven safe elsewhere. The commit check
//! runs for every role, since an inspection shares its cook's worktree:
//!
//! - with an `origin` remote, every commit must be reachable from a branch
//!   tip origin lists now (`git ls-remote`); a tracking ref left from an
//!   earlier fetch proves nothing. A remote that does not answer keeps the
//!   task;
//! - without one (a cook started in a repository with no remote), every commit
//!   must be on another branch, a remote-tracking branch or a tag. The branch
//!   itself survives `git worktree remove`, but work that lives on that one
//!   branch only is not proven safe, so the task stays until it is merged.
//!
//! A worktree another open task uses stays; only the task is released. Every
//! decision uses the open tasks as they were when the run started, so
//! `--confirm` does what the preview showed. A task record that cannot be read
//! might share any worktree, so no worktree is removed while one exists.
//!
//! The preview writes nothing in kitchn's home: it reads worker output where
//! it is. In each repository it only fetches the objects of origin's tips,
//! without changing a ref (`--no-write-fetch-head`).
//!
//! `--confirm` takes the worktree's lock (`kitchn inspect` takes it to start
//! an inspection there), then checks once more that no other open task uses
//! the worktree, that the task is not protected and that its HEAD is the one
//! judged, before it closes the pane and removes anything.

use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, RexCli, Role, TaskId, TaskMeta, TaskState, collect, observe};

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
    /// Git could not answer; nothing is proven.
    Unknown(String),
    /// A task record could not be read, so nothing proves no other task uses
    /// the worktree.
    Unreadable(String),
    /// Another open task started using the worktree after the preview.
    InUse(TaskId),
    /// The worktree's HEAD moved after it was judged.
    Moved,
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
            Self::Unreadable(why) => {
                write!(
                    f,
                    "a task record is unreadable, it may use this worktree: {why}"
                )
            }
            Self::InUse(other) => write!(f, "{other} started using the worktree"),
            Self::Moved => f.write_str("its HEAD moved since it was judged"),
        }
    }
}

/// A worktree to remove, and the HEAD whose commits were proven safe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// The worktree.
    pub worktree: PathBuf,
    /// Its HEAD when judged.
    pub head: String,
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
        /// What to remove; `None` when the task has no worktree or it is gone.
        remove: Option<Removal>,
    },
}

/// The open tasks.
#[derive(Debug, Default)]
pub struct Inventory {
    /// The records that could be read.
    pub open: Vec<TaskMeta>,
    /// Why the others could not.
    pub unreadable: Vec<String>,
}

impl Inventory {
    fn load(home: &Home) -> Result<Self> {
        let (open, bad) = home.open_tasks()?;
        Ok(Self {
            open,
            unreadable: bad.iter().map(ToString::to_string).collect(),
        })
    }

    /// An open task other than `except` that uses `wt`.
    fn user_of(&self, wt: &Path, except: &TaskId) -> Option<TaskId> {
        self.open
            .iter()
            .find(|o| &o.id != except && o.worktree.as_deref() == Some(wt))
            .map(|o| o.id.clone())
    }
}

/// What happens to a task in this state, given the open tasks. Runs git in
/// its worktree and asks `origin` for its branches; changes no ref.
pub fn judge(meta: &TaskMeta, state: &TaskState, inventory: &Inventory) -> Plan {
    match state {
        TaskState::Done | TaskState::Failed => {}
        TaskState::Working | TaskState::Blocked(_) | TaskState::Starting => {
            return Plan::Keep(Keep::Worker(state.clone()));
        }
    }
    if meta.extra_str("protected_at").is_some() {
        return Plan::Keep(Keep::Protected);
    }
    if let Some(with) = meta
        .worktree
        .as_ref()
        .and_then(|wt| inventory.user_of(wt, &meta.id))
    {
        return Plan::ReleaseShared { with };
    }
    let Some(wt) = meta.worktree.as_ref().filter(|w| w.is_dir()) else {
        return Plan::Release { remove: None };
    };
    if let Some(why) = inventory.unreadable.first() {
        return Plan::Keep(Keep::Unreadable(why.clone()));
    }
    match worktree_keep(wt) {
        Ok(head) => Plan::Release {
            remove: Some(Removal {
                worktree: wt.clone(),
                head,
            }),
        },
        Err(keep) => Plan::Keep(keep),
    }
}

/// `git -C wt args`, with `input` on its stdin: its exit code and output,
/// or `Keep::Unknown` when git cannot be run.
fn git_in(
    wt: &Path,
    args: &[&str],
    input: &str,
) -> std::result::Result<(Option<i32>, String), Keep> {
    let unknown = |e: std::io::Error| Keep::Unknown(format!("running git: {e}"));
    let mut child = Command::new("git")
        .arg("-C")
        .arg(wt)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(unknown)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes()).map_err(unknown)?;
    }
    let out = child.wait_with_output().map_err(unknown)?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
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

fn head_of(wt: &Path) -> std::result::Result<String, Keep> {
    Ok(git_ok(wt, &["rev-parse", "HEAD"])?.trim().to_owned())
}

/// Whether `s` is a full object name (SHA-1 or SHA-256).
fn is_object_name(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The branch tips in `git ls-remote --heads` output.
fn parse_ls_remote(text: &str) -> std::result::Result<Vec<String>, Keep> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match l.split_once('\t') {
            Some((sha, name)) if is_object_name(sha) && name.starts_with("refs/heads/") => {
                Ok(sha.to_owned())
            }
            _ => Err(Keep::Unknown(format!("unexpected ls-remote line {l:?}"))),
        })
        .collect()
}

/// The objects of every ref in `git for-each-ref --format='%(objectname)
/// %(refname)'` output except `own` (a full ref name).
fn other_tips(text: &str, own: Option<&str>) -> std::result::Result<Vec<String>, Keep> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| match l.split_once(' ') {
            Some((_, name)) if Some(name) == own => None,
            Some((sha, _)) if is_object_name(sha) => Some(Ok(sha.to_owned())),
            _ => Some(Err(Keep::Unknown(format!(
                "unexpected for-each-ref line {l:?}"
            )))),
        })
        .collect()
}

/// Each of `items` on its own line, after `prefix`.
fn lines(prefix: &str, items: &[String]) -> String {
    items.iter().fold(String::new(), |mut all, item| {
        // Writing to a String cannot fail.
        let _ = writeln!(all, "{prefix}{item}");
        all
    })
}

/// How many commits of HEAD none of `tips` reaches.
fn count_not(wt: &Path, tips: &[String]) -> std::result::Result<u64, Keep> {
    let input = lines("^", tips);
    match git_in(wt, &["rev-list", "--count", "HEAD", "--stdin"], &input)? {
        (Some(0), out) => out
            .trim()
            .parse()
            .map_err(|e| Keep::Unknown(format!("counting commits: {e}"))),
        (code, _) => Err(Keep::Unknown(format!("git rev-list exited with {code:?}"))),
    }
}

/// The worktree's HEAD when nothing in it would be lost, else why it stays.
fn worktree_keep(wt: &Path) -> std::result::Result<String, Keep> {
    // Untracked files explicitly: `status.showUntrackedFiles=no` would hide them.
    if !git_ok(wt, &["status", "--porcelain", "--untracked-files=all"])?
        .trim()
        .is_empty()
    {
        return Err(Keep::Dirty);
    }
    let head = head_of(wt)?;
    commits_keep(wt)?;
    Ok(head)
}

/// `Err` with the reason when the worktree's commits are not proven safe.
fn commits_keep(wt: &Path) -> std::result::Result<(), Keep> {
    let remotes = git_ok(wt, &["remote"])?;
    let ahead = if remotes.lines().any(|r| r.trim() == "origin") {
        // Origin's branches now, not tracking refs an earlier fetch left.
        let tips = match git(wt, &["ls-remote", "--heads", "origin"])? {
            (Some(0), out) => parse_ls_remote(&out)?,
            _ => return Err(Keep::Unreachable),
        };
        if !tips.is_empty() {
            // Their objects, to count against; no ref is written.
            let input = lines("", &tips);
            let fetch = ["fetch", "-q", "--no-write-fetch-head", "--stdin", "origin"];
            if git_in(wt, &fetch, &input)?.0 != Some(0) {
                return Err(Keep::Unreachable);
            }
        }
        Keep::Unpushed(count_not(wt, &tips)?)
    } else {
        // `symbolic-ref -q` exits 1 only when HEAD is detached. The full
        // name: a tag named like the branch would make the short one
        // `heads/<branch>`.
        let own = match git(wt, &["symbolic-ref", "-q", "HEAD"])? {
            (Some(0), name) => Some(name.trim().to_owned()),
            (Some(1), _) => None,
            (code, _) => {
                return Err(Keep::Unknown(format!(
                    "git symbolic-ref exited with {code:?}"
                )));
            }
        };
        let refs = git_ok(
            wt,
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ],
        )?;
        Keep::Unshared(count_not(wt, &other_tips(&refs, own.as_deref())?)?)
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
        Plan::Release { remove: Some(r) } => format!("release {id}: {}", r.worktree.display()),
        Plan::Release { remove: None } => format!("release {id}: no worktree"),
    }
}

/// Whether `name` is a program on `PATH`.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// Checks, under the worktree's lock, that nothing changed since the plan.
fn recheck(home: &Home, id: &TaskId, removal: &Removal) -> Result<Option<Keep>> {
    let now = Inventory::load(home)?;
    if let Some(why) = now.unreadable.first() {
        return Ok(Some(Keep::Unreadable(why.clone())));
    }
    if let Some(other) = now.user_of(&removal.worktree, id) {
        return Ok(Some(Keep::InUse(other)));
    }
    Ok(match head_of(&removal.worktree) {
        Ok(head) if head == removal.head => None,
        Ok(_) => Some(Keep::Moved),
        Err(keep) => Some(keep),
    })
}

/// Releases a task dishwash judged releasable. Holding the worktree's lock,
/// it rereads the record and rechecks the worktree's users and HEAD; then it
/// collects the task's files, closes its pane (stopping when Rex refuses),
/// hands a cook's build output to git-cow when `cow`, removes the worktree
/// (never forced: git refuses one with changes) and records the release.
/// `Some` names why it was kept after all.
fn release(home: &Home, rex: &RexCli, id: &TaskId, plan: &Plan, cow: bool) -> Result<Option<Keep>> {
    let removal = match plan {
        Plan::Release { remove } => remove.as_ref(),
        Plan::ReleaseShared { .. } | Plan::Keep(_) => None,
    };
    let _lock = removal
        .map(|r| home.lock_worktree(&r.worktree))
        .transpose()?;
    let fresh = home.load(id)?;
    if fresh.extra_str("protected_at").is_some() {
        return Ok(Some(Keep::Protected));
    }
    if fresh.released_at.is_some() {
        bail!("{id} was released by someone else meanwhile");
    }
    if let Some(r) = removal
        && let Some(keep) = recheck(home, id, r)?
    {
        return Ok(Some(keep));
    }
    let meta = collect(home, &fresh)?;
    if let Some(block) = &meta.block {
        rex.close_block(block)
            .with_context(|| format!("closing {id}'s pane; nothing removed"))?;
    }
    if let Some(r) = removal {
        let wt = &r.worktree;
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
            .with_context(|| format!("removing {id}'s worktree"))?;
    }
    // Reread once more so a field written meanwhile is not lost.
    let mut done = home.load(id)?;
    done.released_at = Some(now_utc());
    home.save(&done)?;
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
    let tasks = crate::status::load_tasks(home, ids)?;
    if tasks.is_empty() {
        eprintln!("no open tasks");
        return Ok(0);
    }
    let inventory = Inventory::load(home)?;
    let mut released = 0_u32;
    for task in &tasks {
        let meta = home.load(&task.id)?;
        if let Some(at) = &meta.released_at {
            writeln!(out, "skip    {}: released at {at}", meta.id)?;
            continue;
        }
        let state = observe(home, &meta, rex)?;
        let plan = judge(&meta, &state, &inventory);
        if !confirm || matches!(plan, Plan::Keep(_)) {
            writeln!(out, "{}", preview_line(&meta.id, &plan))?;
            continue;
        }
        if let Some(keep) = release(home, rex, &meta.id, &plan, cow)? {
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
            remove: Some(Removal {
                worktree: wt.to_path_buf(),
                head: sh(wt, &["rev-parse", "HEAD"]).trim().to_owned(),
            }),
        }
    }

    fn none() -> Inventory {
        Inventory::default()
    }

    fn task_id(s: &str) -> TaskId {
        TaskId::new(s).unwrap_or_else(|e| unreachable!("{e}"))
    }

    const SHA_A: &str = "0de8d84cbcbeaaa307d07eb991a15d970af8deb5";
    const SHA_B: &str = "56a810a5aa68e3cfd33f81bb3820265b75f9f957";

    #[test]
    fn ls_remote_output_gives_the_branch_tips() {
        let text = format!("{SHA_A}\trefs/heads/cook\n{SHA_B}\trefs/heads/main\n");
        assert_eq!(parse_ls_remote(&text), Ok(vec![SHA_A.into(), SHA_B.into()]));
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
    fn other_tips_leave_out_only_the_own_full_ref() {
        let text =
            format!("{SHA_A} refs/heads/cook\n{SHA_B} refs/heads/main\n{SHA_A} refs/tags/cook\n");
        assert_eq!(
            other_tips(&text, Some("refs/heads/cook")),
            Ok(vec![SHA_B.into(), SHA_A.into()])
        );
        assert_eq!(other_tips(&text, None).map(|t| t.len()), Ok(3));
        assert_eq!(other_tips("", None), Ok(vec![]));
        assert!(matches!(
            other_tips("garbage\n", None),
            Err(Keep::Unknown(_))
        ));
    }

    #[test]
    fn a_pushed_clean_cook_is_released() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = with_origin(tmp.path());
        commit(&wt, "b.txt");
        sh(&wt, &["push", "-q", "origin", "cook"]);
        let m = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(judge(&m, &TaskState::Done, &none()), removes(&wt));
        assert_eq!(judge(&m, &TaskState::Failed, &none()), removes(&wt));
    }

    #[test]
    fn a_working_blocked_or_starting_worker_is_kept() {
        let m = meta("r-c1", Role::Cook, Path::new("/nowhere"), None);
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
        let mut m = meta("r-c1", Role::Cook, Path::new("/nowhere"), None);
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
        // An inspection left alone in its cook's worktree must not remove
        // the cook's unpushed work.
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
        assert_eq!(judge(&cook, &TaskState::Done, &none()), removes(&wt));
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
        // origin/cook is still here: the narrowed refspec does not prune it.
        assert!(!sh(&root, &["branch", "-r", "--list", "origin/cook"]).is_empty());
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unpushed(1))
        );
    }

    #[test]
    fn without_origin_commits_must_be_on_another_branch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        // No commits of its own: everything is on main.
        assert_eq!(judge(&cook, &TaskState::Done, &none()), removes(&wt));
        commit(&wt, "b.txt");
        assert_eq!(
            judge(&cook, &TaskState::Done, &none()),
            Plan::Keep(Keep::Unshared(1))
        );
        sh(&root, &["merge", "-q", "--ff-only", "cook"]);
        assert_eq!(judge(&cook, &TaskState::Done, &none()), removes(&wt));
    }

    #[test]
    fn without_origin_a_tag_named_like_the_branch_is_not_the_branch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        // An older tag named `cook` makes the short name `heads/cook`.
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
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        // Still on branch `cook`, which is another ref once detached.
        assert_eq!(judge(&cook, &TaskState::Done, &none()), removes(&wt));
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
    fn a_shared_worktree_stays_and_only_the_task_goes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (root, wt) = repo_with_worktree(tmp.path());
        // Dirty, but the other task keeps the worktree, so it is not judged.
        fs::write(wt.join("new.txt"), "n\n").unwrap_or_else(|e| unreachable!("{e}"));
        let cook = meta("r-c1", Role::Cook, &root, Some(&wt));
        let insp = meta("r-i1", Role::Inspector, &root, Some(&wt));
        let inventory = Inventory {
            open: vec![cook.clone(), insp.clone()],
            unreadable: Vec::new(),
        };
        assert_eq!(
            preview_line(&insp.id, &judge(&insp, &TaskState::Done, &inventory)),
            "release r-i1 (worktree stays: r-c1 uses it)"
        );
        assert_eq!(
            judge(&cook, &TaskState::Done, &inventory),
            Plan::ReleaseShared { with: insp.id }
        );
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
    /// printing an idle agent, `block close` exits `close`. Every call is
    /// appended to `calls`.
    fn fake_rex(dir: &Path, status: i32, close: i32) -> RexCli {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("rex");
        let calls = dir.join("calls");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n  'session list') exit 0 ;;\n  *program_status*) printf '%s' '{{\"records\":[{{\"state\":\"idle\"}}]}}'; exit {status} ;;\n  'block close'*) exit {close} ;;\nesac\nexit 1\n",
            calls.display()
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
        let id = task_id("r-c1");
        let saved = k.home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(saved.released_at.is_some());
        // Collected on release: the report is in the house now.
        assert!(k.home.task_dir(&id).join("report.md").is_file());
    }

    #[test]
    fn a_refused_status_stops_the_run_and_keeps_everything() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 1, 0);
        assert!(run_out(&k, &rex, true, &["r-c1"]).is_err());
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
        let saved = k
            .home
            .load(&task_id("r-c1"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(saved.released_at.is_none());
    }

    #[test]
    fn a_refused_close_stops_before_removal() {
        let k = kitchen();
        let rex = fake_rex(&k.dir, 0, 1);
        assert!(run_out(&k, &rex, true, &["r-c1"]).is_err());
        assert!(k.wt.is_dir());
        let saved = k
            .home
            .load(&task_id("r-c1"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(saved.released_at.is_none());
    }

    #[test]
    fn a_missing_rex_stops_the_run() {
        let k = kitchen();
        let rex = RexCli::with_bin(k.dir.join("no-such-rex"));
        assert!(run_out(&k, &rex, true, &[]).is_err());
        assert!(k.wt.is_dir());
    }

    #[test]
    fn a_cook_and_its_inspection_keep_their_worktree_in_either_order() {
        for order in [["r-c1", "r-c1-inspect-1"], ["r-c1-inspect-1", "r-c1"]] {
            let k = kitchen();
            commit(&k.wt, "b.txt");
            let mut insp = meta("r-c1-inspect-1", Role::Inspector, &k.root, Some(&k.wt));
            insp.block = Some(BlockId::new("block:2").unwrap_or_else(|e| unreachable!("{e}")));
            k.home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
            let dir = k.home.task_dir(&insp.id);
            fs::write(dir.join("exit.code"), "0\n").unwrap_or_else(|e| unreachable!("{e}"));
            fs::write(dir.join("inspection.md"), "Verdict: sound\n")
                .unwrap_or_else(|e| unreachable!("{e}"));
            let rex = fake_rex(&k.dir, 0, 0);
            let out = run_out(&k, &rex, true, &order).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(out.lines().count(), 2, "{out}");
            assert!(out.lines().all(|l| l.starts_with("released ")), "{out}");
            assert!(k.wt.is_dir(), "the unpushed commit's worktree stays");
        }
    }

    #[test]
    fn release_keeps_a_task_protected_after_the_judgment() {
        let k = kitchen();
        let id = task_id("r-c1");
        let plan = removes(&k.wt);
        let mut m = k.home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        m.extra
            .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        k.home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let kept =
            release(&k.home, &rex, &id, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept, Some(Keep::Protected));
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
    }

    #[test]
    fn release_keeps_a_worktree_a_new_task_started_using() {
        let k = kitchen();
        let id = task_id("r-c1");
        let plan = removes(&k.wt);
        // An inspection saved its record after the plan was made.
        let insp = meta("r-c1-inspect-1", Role::Inspector, &k.root, Some(&k.wt));
        k.home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = fake_rex(&k.dir, 0, 0);
        let kept =
            release(&k.home, &rex, &id, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept, Some(Keep::InUse(insp.id)));
        assert!(k.wt.is_dir());
        assert!(!calls(&k.dir).contains("block close"));
    }

    #[test]
    fn release_keeps_a_worktree_whose_head_moved() {
        let k = kitchen();
        let id = task_id("r-c1");
        let plan = removes(&k.wt);
        commit(&k.wt, "late.txt");
        let rex = fake_rex(&k.dir, 0, 0);
        let kept =
            release(&k.home, &rex, &id, &plan, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(kept, Some(Keep::Moved));
        assert!(k.wt.is_dir());
    }

    #[test]
    fn release_waits_for_the_worktree_lock() {
        let k = kitchen();
        let id = task_id("r-c1");
        let plan = removes(&k.wt);
        let rex = fake_rex(&k.dir, 0, 0);
        let held = k
            .home
            .lock_worktree(&k.wt)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let insp = meta("r-c1-inspect-1", Role::Inspector, &k.root, Some(&k.wt));
        std::thread::scope(|s| {
            let worker = s.spawn(|| release(&k.home, &rex, &id, &plan, false));
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(k.wt.is_dir(), "nothing removed while the lock is held");
            // What inspect does under the lock: it now uses the worktree.
            k.home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
            drop(held);
            let kept = worker
                .join()
                .unwrap_or_else(|_| unreachable!("release panicked"))
                .unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(kept, Some(Keep::InUse(insp.id.clone())));
        });
        assert!(k.wt.is_dir());
    }
}
