//! Each project keeps its disk in check by itself.
//!
//! The watcher runs `kitchn disk --tend` every [`PASS_EVERY`] seconds. In
//! each worktree an open task names under kitchn's `worktrees/` folder,
//! protected ones included (protection keeps code and branches, not build
//! output), it trims the build output when the worktree is idle:
//!
//! - no task using it is working, blocked or starting;
//! - no agent process of those tasks is alive, idle or not, in their panes
//!   or in the worktree: it may build again any moment;
//! - no job of those tasks runs, no other work runs in their panes'
//!   process trees or in the worktree (shells aside), and no process has a
//!   file in it open; processes or open files that cannot all be read keep
//!   it;
//! - it is not the project's warm build (`projects.<name>.warmTarget`);
//! - no file outside build output changed, and no commit was made, for
//!   `trimIdleHours` (2 by default; 0: never while space is not low).
//!
//! Under `minFreeGb` free (50 by default) or a tenth of the disk, 15 idle
//! minutes are enough. The largest outputs go first. Trimming is what
//! `kitchn dishwash --trim` does: `cargo clean` with the target folder
//! cargo names, and each `node_modules/` next to a tracked lockfile that
//! holds no tracked file. Source, other untracked files and anything else
//! stay. Under the house lock, right before the trim, each worktree is
//! judged again and its build output assessed again: when that plan is
//! not the one judged (a folder became tracked, a file appeared), it is
//! kept and the reason recorded. No agent starts in it meanwhile.
//!
//! Under `diskFloorGb` (10 by default), every sous-chef and the System view
//! get a warning with the biggest consumers, at most every [`FLOOR_EVERY`]
//! seconds.
//!
//! At most every [`RELEASE_EVERY`] seconds, each project's finished cooks
//! that stay protected and whose pull request merged or closed, or whose
//! branch is pushed and `releaseAfterDays` (3) old, are listed in one
//! question to the owner on the board: release all, keep, or pick. A cook
//! is listed once. Released ones are unprotected and handed to `kitchn
//! dishwash --confirm`, which still proves nothing would be lost; one it
//! keeps comes back to the board with the reason ([`crate::release_kept`]).
//!
//! Every trim goes in the task's feed and in the watcher's events, which the
//! System view shows; both go through the shared redaction filter.
//! `kitchn disk` shows what the next pass would trim, and when.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kitchn_core::{
    ActivityKind, AskAction, Asking, Config, Home, Pick, RexCli, Role, TaskMeta, TaskState,
    state_of,
};
use serde::{Deserialize, Serialize};

use crate::activity::note;
use crate::dishwash::{Build, build_output, trim_build};
use crate::steps::{self, Step};
use crate::util::{now_secs, now_utc, unix_from_utc};
use crate::watch::{EventLevel, append_event};

/// How often the watcher runs a pass, in seconds (`watch.lua`).
pub const PASS_EVERY: u64 = 300;
/// Idle long enough while space is low, in seconds.
const LOW_IDLE: u64 = 15 * 60;
/// How often the floor warning is repeated while under it, in seconds.
const FLOOR_EVERY: u64 = 6 * 3600;
/// How often finished cooks are looked at for release, in seconds: each
/// look asks the code host and origin.
const RELEASE_EVERY: u64 = 3600;
/// The most entries read to find a worktree's newest change; past it, the
/// worktree is kept.
const WALK_LIMIT: usize = 500_000;
/// Folders whose changes are build output, not work.
const OUTPUT_DIRS: [&str; 2] = ["target", "node_modules"];
/// How many consumers a warning names.
const BIGGEST: usize = 3;

/// The record mark naming the release question a cook was listed in.
const RELEASE_Q: &str = "release_question";
/// The release question's answers.
const RELEASE_ALL: &str = "release all";
const KEEP: &str = "keep";
const PICK: &str = "pick";

/// The disk kitchn's home is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disk {
    /// Free bytes.
    pub free: u64,
    /// Its size in bytes.
    pub total: u64,
}

impl Disk {
    /// The disk under `dir`, from `df -kP`; `None` when it cannot be read.
    #[must_use]
    pub fn of(dir: &Path) -> Option<Self> {
        let out = kitchn_core::child::output(
            std::process::Command::new("df").arg("-kP").arg(dir),
            std::time::Duration::from_secs(30),
        )
        .ok()?;
        Self::parse(&String::from_utf8_lossy(&out.stdout))
    }

    /// `df -kP`'s output: its second line's size and available 1024-byte
    /// blocks.
    fn parse(text: &str) -> Option<Self> {
        let fields: Vec<&str> = text.lines().nth(1)?.split_whitespace().collect();
        let blocks =
            |i: usize| -> Option<u64> { fields.get(i)?.parse::<u64>().ok()?.checked_mul(1024) };
        Some(Self {
            total: blocks(1)?,
            free: blocks(3)?,
        })
    }

    /// Under a tenth of it is free.
    #[must_use]
    pub fn low(self) -> bool {
        self.free.saturating_mul(10) < self.total
    }

    /// "182 GB free".
    #[must_use]
    pub fn free_text(self) -> String {
        format!("{} free", size(self.free))
    }
}

/// Bytes in decimal units: "182 GB", "9.4 GB", "850 MB".
#[must_use]
pub fn size(bytes: u64) -> String {
    const GB: u64 = 1_000_000_000;
    if bytes >= 10 * GB {
        format!("{} GB", bytes / GB)
    } else if bytes >= GB {
        let tenths = bytes / (GB / 10);
        format!("{}.{} GB", tenths / 10, tenths % 10)
    } else {
        format!("{} MB", bytes / 1_000_000)
    }
}

/// A span of seconds, roughly: "40 min", "3 h", "2 d".
fn span(secs: u64) -> String {
    match secs {
        s if s < 3600 => format!("{} min", s / 60),
        s if s < 2 * 86_400 => format!("{} h", s / 3600),
        s => format!("{} d", s / 86_400),
    }
}

const GB: u64 = 1_000_000_000;

/// How short of space the disk is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressure {
    /// Enough free.
    Normal,
    /// Under `minFreeGb` or a tenth: idle output goes sooner.
    Low,
    /// Under `diskFloorGb`: low, and the owner is warned.
    Floor,
}

impl Pressure {
    /// The pressure on `disk` under `cfg`; unknown space counts as enough.
    #[must_use]
    pub fn of(disk: Option<Disk>, cfg: &Config) -> Self {
        let Some(d) = disk else {
            return Self::Normal;
        };
        if d.free < cfg.disk_floor_gb.saturating_mul(GB) {
            Self::Floor
        } else if d.free < cfg.min_free_gb.saturating_mul(GB) || d.low() {
            Self::Low
        } else {
            Self::Normal
        }
    }

    /// How long a worktree must stay unchanged before its build output is
    /// trimmed, in seconds; `None`: not trimmed.
    #[must_use]
    pub fn idle_after(self, cfg: &Config) -> Option<u64> {
        match self {
            Self::Normal => {
                (cfg.trim_idle_hours > 0).then(|| u64::from(cfg.trim_idle_hours) * 3600)
            }
            Self::Low | Self::Floor => Some(LOW_IDLE),
        }
    }
}

/// When the last passes ran and warned, in `disk.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Passes {
    /// The last pass, in seconds since 1970.
    last_pass: u64,
    /// The last floor warning.
    floor_warned: u64,
    /// The last look at finished cooks for release.
    release_checked: u64,
}

impl Passes {
    fn path(home: &Home) -> PathBuf {
        home.root().join("disk.json")
    }

    fn load(home: &Home) -> Self {
        fs::read_to_string(Self::path(home))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn save(&self, home: &Home) -> Result<()> {
        let text = serde_json::to_string(self)?;
        kitchn_core::private::write(Self::path(home), text).context("writing disk.json")
    }
}

/// How a cook's pull request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Merged.
    Merged,
    /// Closed without merging.
    Closed,
}

/// What a pass reads and does beyond kitchn's records: Rex, the processes,
/// the code host, origin, the sous-chefs and notifications. The tests
/// stand in for it.
pub trait Outside {
    /// The disk under kitchn's home.
    fn disk(&self, home: &Home) -> Option<Disk>;
    /// A task's state, as the board reads it.
    ///
    /// # Errors
    /// When it cannot be read.
    fn state(&self, home: &Home, m: &TaskMeta) -> Result<TaskState>;
    /// Why the worktree `wt` is held: a job of `users` or in it runs, an
    /// agent is alive in their panes or in it (idle or not), work runs
    /// there, or a process has a file in it open.
    ///
    /// # Errors
    /// When the jobs or processes cannot all be read.
    fn held(&self, home: &Home, users: &[TaskMeta], wt: &Path) -> Result<Option<String>>;
    /// How the task's pull request ended, if it did.
    fn ended(&self, m: &TaskMeta) -> Option<Ended>;
    /// Whether origin has the task's branch at its HEAD.
    fn pushed(&self, m: &TaskMeta) -> bool;
    /// Tells the sous-chef of the project at `root` one line.
    ///
    /// # Errors
    /// When it could not be told.
    fn tell(&self, root: &Path, text: &str) -> Result<()>;
    /// Shows the owner a desktop notification.
    fn notify(&self, title: &str, body: &str);
}

/// The real [`Outside`].
struct Live {
    rex: RexCli,
}

impl Outside for Live {
    fn disk(&self, home: &Home) -> Option<Disk> {
        Disk::of(home.root())
    }

    fn state(&self, home: &Home, m: &TaskMeta) -> Result<TaskState> {
        Ok(state_of(home, m, &self.rex)?)
    }

    fn held(&self, home: &Home, users: &[TaskMeta], wt: &Path) -> Result<Option<String>> {
        if let Some(why) = users.iter().find_map(|m| crate::jobs::keeps(home, m)) {
            return Ok(Some(why));
        }
        let mut panes = Vec::new();
        for m in users {
            let Some(block) = &m.block else {
                continue;
            };
            let pane = self
                .rex
                .pane_process(block)
                .with_context(|| format!("reading {}'s pane", m.id))?;
            panes.extend(pane.and_then(|p| p.child).map(|c| c.pid));
        }
        let holders = crate::procs::work_in(wt, &panes)?;
        if let Some(p) = holders.agents.first() {
            return Ok(Some(format!(
                "its agent {} is alive (pid {}) and may build again",
                p.program(),
                p.pid
            )));
        }
        if let Some(p) = holders.work.first() {
            return Ok(Some(format!("{} runs in it (pid {})", p.program(), p.pid)));
        }
        Ok(crate::procs::open_under(wt)?
            .map(|(pid, file)| format!("pid {pid} has {} open", file.display())))
    }

    fn ended(&self, m: &TaskMeta) -> Option<Ended> {
        let end = |state: &str| match state {
            "MERGED" => Some(Ended::Merged),
            "CLOSED" => Some(Ended::Closed),
            _ => None,
        };
        // The heartbeat keeps the pull request GitHub has for it, until it
        // ends. A closed one may have been reopened since: it is asked about.
        if m.pr.is_some()
            && crate::github_status::on_github(&m.repo)
            && let Some(saved) = Home::from_env().ok().and_then(|h| crate::ci::saved(&h, m))
            && saved.state != "CLOSED"
        {
            return end(&saved.state);
        }
        // Tasks of every project: each asks as its own account.
        let home = Home::from_env().ok()?;
        let project = crate::workspace::project_of(&home, &m.root);
        let gh = crate::account::gh_for(&home, &project).ok()?;
        let host = crate::code_host::CodeHost::detect(&m.root, gh);
        let n = m.pr.or_else(|| {
            m.branch
                .as_deref()
                .and_then(|b| host.change_for_branch(b, true))
        })?;
        end(&host.change(n, &now_utc()).ok()?.state)
    }

    fn pushed(&self, m: &TaskMeta) -> bool {
        match (&m.worktree, &m.branch) {
            (Some(wt), Some(branch)) => crate::dishwash::pushed(wt, branch),
            _ => false,
        }
    }

    fn tell(&self, root: &Path, text: &str) -> Result<()> {
        crate::sous::tell(
            root,
            &crate::outbox::Sender::Kitchn(crate::outbox::Source::Watcher),
            text,
        )
    }

    fn notify(&self, title: &str, body: &str) {
        // Best effort: the sous-chefs and the System view are told anyway.
        let notice = crate::notify::Notice::new(title, body);
        let _posted = crate::notify::post(&kitchn_core::RexCli::from_env(), None, &notice);
    }
}

/// A worktree and the open tasks that use it, a cook first.
#[derive(Debug, Clone)]
struct Tree {
    project: String,
    path: PathBuf,
    users: Vec<TaskMeta>,
    /// The project's warm build (`warmTarget`): never trimmed.
    warm: bool,
}

impl Tree {
    /// How the owner knows it: its cook's issue, else its first task's id.
    fn label(&self) -> String {
        self.users.first().map_or_else(
            || self.path.display().to_string(),
            |m| {
                m.issue
                    .map_or_else(|| m.id.to_string(), |n| format!("#{n}"))
            },
        )
    }
}

/// Whether `path` is inside kitchn's `worktrees/` folder: only worktrees
/// kitchn made are trimmed, never a checkout of the owner's.
fn kitchns(home: &Home, path: &Path) -> bool {
    let (Ok(root), Ok(path)) = (
        fs::canonicalize(home.root().join("worktrees")),
        fs::canonicalize(path),
    ) else {
        return false;
    };
    path.starts_with(&root) && path != root
}

/// Whether `path` is `project`'s warm build in `cfg`.
fn is_warm(cfg: &Config, project: &str, path: &Path) -> bool {
    cfg.projects
        .get(project)
        .and_then(|p| p.warm_target.as_deref())
        .is_some_and(|w| {
            w == path
                || matches!(
                    (fs::canonicalize(w), fs::canonicalize(path)),
                    (Ok(a), Ok(b)) if a == b
                )
        })
}

/// The worktrees open tasks use, each with its users.
fn trees(home: &Home, cfg: &Config) -> Result<Vec<Tree>> {
    let (open, _unreadable) = home.open_tasks()?;
    let mut by: BTreeMap<PathBuf, Vec<TaskMeta>> = BTreeMap::new();
    for m in open {
        if let Some(wt) = m.worktree.clone().filter(|w| kitchns(home, w)) {
            by.entry(wt).or_default().push(m);
        }
    }
    Ok(by
        .into_iter()
        .filter_map(|(path, mut users)| {
            users.sort_by_key(|m| (m.role != Role::Cook, m.id.to_string()));
            let project = crate::workspace::project_of(home, &users.first()?.root);
            Some(Tree {
                warm: is_warm(cfg, &project, &path),
                project,
                path,
                users,
            })
        })
        .collect())
}

/// Seconds since 1970 of `meta`'s modification time; 0 when unknown.
fn mtime(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// The Git files of the worktree at `wt` that change with a commit or a
/// checkout: HEAD and its log. Not the index: any `git status` (kitchn's
/// own included) may rewrite it.
fn git_marks(wt: &Path) -> Vec<PathBuf> {
    let dot = wt.join(".git");
    let dir = if dot.is_dir() {
        dot
    } else {
        let Some(dir) = fs::read_to_string(&dot).ok().and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("gitdir:"))
                .map(|d| wt.join(d.trim()))
        }) else {
            return Vec::new();
        };
        dir
    };
    ["HEAD", "logs/HEAD"].iter().map(|f| dir.join(f)).collect()
}

/// The newest change in the worktree at `wt`, in seconds since 1970: its
/// files' and folders' modification times outside build output, and its
/// HEAD's ([`git_marks`]). `None` when it cannot all be read, or holds more than
/// [`WALK_LIMIT`] entries.
fn last_change(wt: &Path) -> Option<u64> {
    let mut newest = git_marks(wt)
        .iter()
        .filter_map(|p| fs::metadata(p).ok())
        .map(|m| mtime(&m))
        .max()
        .unwrap_or(0);
    let mut stack = vec![wt.to_path_buf()];
    let mut seen = 0_usize;
    while let Some(dir) = stack.pop() {
        newest = newest.max(mtime(&fs::symlink_metadata(&dir).ok()?));
        for entry in fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            seen = seen.saturating_add(1);
            if seen > WALK_LIMIT {
                return None;
            }
            let kind = entry.file_type().ok()?;
            let name = entry.file_name();
            if kind.is_dir() {
                let skip = name == ".git" || OUTPUT_DIRS.iter().any(|o| name == *o);
                if !skip {
                    stack.push(entry.path());
                }
            } else {
                newest = newest.max(mtime(&entry.metadata().ok()?));
            }
        }
    }
    Some(newest)
}

/// What a pass makes of a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    /// Kept: an agent or some work runs in it, or that cannot be told.
    Busy(String),
    /// Changed `ago` seconds back; idle enough at `due`.
    Recent { ago: u64, due: u64 },
    /// Unchanged for `ago` seconds, past the limit, and nothing runs.
    Idle { ago: u64 },
    /// Not trimmed: `trimIdleHours` is 0 and space is not low.
    Off,
}

/// Judges `tree` at `now` with `idle_after` ([`Pressure::idle_after`]):
/// the cheap checks first, the processes last.
fn judge(
    home: &Home,
    outside: &impl Outside,
    tree: &Tree,
    now: u64,
    idle_after: Option<u64>,
) -> Verdict {
    if tree.warm {
        return Verdict::Busy(format!(
            "the warm build of {} (projects.{}.warmTarget)",
            tree.project, tree.project
        ));
    }
    let Some(changed) = last_change(&tree.path) else {
        return Verdict::Busy("its files could not all be read".to_owned());
    };
    let ago = now.saturating_sub(changed);
    let Some(limit) = idle_after else {
        return Verdict::Off;
    };
    if ago < limit {
        return Verdict::Recent {
            ago,
            due: changed.saturating_add(limit),
        };
    }
    for m in &tree.users {
        match outside.state(home, m) {
            Ok(s @ (TaskState::Working | TaskState::Blocked(_) | TaskState::Starting)) => {
                return Verdict::Busy(format!("{} is {s}", m.id));
            }
            Ok(TaskState::Done | TaskState::Failed) => {}
            Err(e) => return Verdict::Busy(format!("{}'s state is unknown: {e:#}", m.id)),
        }
    }
    match outside.held(home, &tree.users, &tree.path) {
        Ok(None) => Verdict::Idle { ago },
        Ok(Some(why)) => Verdict::Busy(why),
        Err(e) => Verdict::Busy(format!("its processes are unknown: {e:#}")),
    }
}

/// The same worktree with its users read again: `None` when one is gone,
/// released or moved, so nothing is trimmed on an old reading.
fn reread(home: &Home, tree: &Tree) -> Option<Tree> {
    let mut users = Vec::with_capacity(tree.users.len());
    for m in &tree.users {
        let now = home.load(&m.id).ok()?;
        if !now.is_open() || now.worktree.as_deref() != Some(tree.path.as_path()) {
            return None;
        }
        users.push(now);
    }
    Some(Tree {
        users,
        ..tree.clone()
    })
}

/// One worktree's build output trimmed by a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trimmed {
    /// Its project.
    pub project: String,
    /// Its cook's issue (`#89`) or first task's id.
    pub label: String,
    /// Bytes of build output it held.
    pub bytes: u64,
    /// How long it had been idle, in seconds.
    pub idle: u64,
}

impl Trimmed {
    /// The System view's line: "eu: trimmed 71 GB from #89 (idle 3 h)".
    fn line(&self) -> String {
        format!(
            "{}: trimmed {} from {} (idle {})",
            self.project,
            size(self.bytes),
            self.label,
            span(self.idle)
        )
    }
}

/// Records a trim in each user's feed and the watcher's events.
fn record(home: &Home, tree: &Tree, done: &Trimmed) {
    for m in &tree.users {
        note(
            home,
            m,
            ActivityKind::Guard,
            &format!(
                "trimmed {} of build output (idle {})",
                size(done.bytes),
                span(done.idle)
            ),
        );
    }
    if let Err(e) = append_event(home, EventLevel::Info, &done.line()) {
        eprintln!("kitchn: watch.log: {e:#}");
    }
}

/// Records why `tree`'s build output was kept at the last moment, in its
/// users' feeds and the watcher's events.
fn kept(home: &Home, tree: &Tree, why: &str) {
    for m in &tree.users {
        note(
            home,
            m,
            ActivityKind::Guard,
            &format!("build output not trimmed: {why}"),
        );
    }
    let line = format!(
        "{}: kept {}'s build output: {why}",
        tree.project,
        tree.label()
    );
    if let Err(e) = append_event(home, EventLevel::Info, &line) {
        eprintln!("kitchn: watch.log: {e:#}");
    }
}

/// One pass: trims idle build output, largest first, warns under the
/// floor, and asks about finished cooks. Returns what it trimmed.
///
/// # Errors
/// When the settings or the tasks cannot be read, or the house cannot be
/// locked.
pub fn tend_in(
    home: &Home,
    outside: &impl Outside,
    cargo: &Path,
    now: u64,
) -> Result<Vec<Trimmed>> {
    let cfg = Config::load(home)?;
    // One pass at a time: a long trim outlasts the watcher's timer.
    let lock_path = home.root().join("disk.lock");
    let pass_lock = kitchn_core::private::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    match pass_lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(Vec::new()),
        Err(fs::TryLockError::Error(e)) => bail!("locking {}: {e}", lock_path.display()),
    }
    let mut passes = Passes::load(home);
    let disk = outside.disk(home);
    let pressure = Pressure::of(disk, &cfg);
    let idle_after = pressure.idle_after(&cfg);
    let mut idle: Vec<(Tree, u64, Build)> = Vec::new();
    for tree in trees(home, &cfg)? {
        let Verdict::Idle { ago } = judge(home, outside, &tree, now, idle_after) else {
            continue;
        };
        match build_output(cargo, &tree.path) {
            Ok(build) if !build.is_empty() => idle.push((tree, ago, build)),
            Ok(_) => {}
            Err(why) => eprintln!("kitchn disk: {} kept: {why}", tree.label()),
        }
    }
    idle.sort_by_key(|(_, _, b)| std::cmp::Reverse(b.bytes));
    let mut trimmed = Vec::new();
    for (tree, ago, build) in idle {
        let lock = home.lock()?;
        // Judged again with the records as they are now, under the lock
        // every launch takes: no agent starts in it before the trim ends.
        let Some(tree) = reread(home, &tree) else {
            continue;
        };
        if !matches!(
            judge(home, outside, &tree, now, idle_after),
            Verdict::Idle { .. }
        ) {
            continue;
        }
        // The plan assessed again: only what is still build output goes.
        let fresh = match build_output(cargo, &tree.path) {
            Ok(fresh) if fresh.same_plan(&build) => fresh,
            Ok(_) => {
                drop(lock);
                kept(home, &tree, "its build output changed since it was judged");
                continue;
            }
            Err(why) => {
                drop(lock);
                kept(home, &tree, &why.to_string());
                continue;
            }
        };
        let result = trim_build(cargo, &tree.path, &fresh);
        drop(lock);
        match result {
            Ok(()) => {
                let done = Trimmed {
                    project: tree.project.clone(),
                    label: tree.label(),
                    bytes: build.bytes,
                    idle: ago,
                };
                record(home, &tree, &done);
                trimmed.push(done);
            }
            Err(why) => {
                let line = format!("{}: trimming {} stopped: {why}", tree.project, tree.label());
                if let Err(e) = append_event(home, EventLevel::Warn, &line) {
                    eprintln!("kitchn: watch.log: {e:#}");
                }
            }
        }
    }
    if pressure == Pressure::Floor && now.saturating_sub(passes.floor_warned) >= FLOOR_EVERY {
        warn_floor(home, outside, &cfg, disk)?;
        passes.floor_warned = now;
    }
    if now.saturating_sub(passes.release_checked) >= RELEASE_EVERY {
        ask_release(home, outside, &cfg, now)?;
        passes.release_checked = now;
    }
    passes.last_pass = now;
    passes.save(home)?;
    Ok(trimmed)
}

/// Warns every project's sous-chef, the System view and the owner's desktop
/// that space is under the floor, naming the biggest worktrees.
fn warn_floor(home: &Home, outside: &impl Outside, cfg: &Config, disk: Option<Disk>) -> Result<()> {
    let trees = trees(home, cfg)?;
    let mut sized: Vec<(u64, String)> = trees
        .iter()
        .map(|t| {
            (
                crate::dishwash::size_of(&t.path),
                format!("{} {}", t.project, t.label()),
            )
        })
        .collect();
    sized.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let biggest = sized
        .iter()
        .take(BIGGEST)
        .map(|(bytes, name)| format!("{name} {}", size(*bytes)))
        .collect::<Vec<_>>()
        .join(", ");
    let free = disk.map_or_else(|| "little space".to_owned(), Disk::free_text);
    let text = format!(
        "kitchn disk: {free}, under the {} GB floor; biggest worktrees: {}. Idle build output is trimmed after 15 minutes; kitchn disk shows what goes next.",
        cfg.disk_floor_gb,
        if biggest.is_empty() { "none" } else { &biggest }
    );
    if let Err(e) = append_event(home, EventLevel::Error, &text) {
        eprintln!("kitchn: watch.log: {e:#}");
    }
    outside.notify("kitchn: disk nearly full", &text);
    let mut told: Vec<&str> = Vec::new();
    for t in &trees {
        if told.contains(&t.project.as_str()) {
            continue;
        }
        told.push(&t.project);
        if let Some(m) = t.users.first()
            && let Err(e) = outside.tell(&m.root, &text)
        {
            eprintln!("kitchn disk: telling {}'s sous-chef: {e:#}", t.project);
        }
    }
    Ok(())
}

/// Why a finished cook may be let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    Ended(Ended),
    /// Pushed, this many days since it finished.
    Pushed(u64),
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ended(Ended::Merged) => f.write_str("PR merged"),
            Self::Ended(Ended::Closed) => f.write_str("PR closed"),
            Self::Pushed(days) => write!(f, "pushed, {days} days"),
        }
    }
}

/// The cook's issue (`#89`) or its id.
#[must_use]
pub fn cook_label(m: &TaskMeta) -> String {
    m.issue
        .map_or_else(|| m.id.to_string(), |n| format!("#{n}"))
}

/// When `m` finished, in seconds: its done mark, else when its report was
/// last written; `None` when neither says, so the age rule waits.
fn finished_at(m: &TaskMeta) -> Option<u64> {
    if let Some(done) = &m.done {
        return unix_from_utc(&done.at);
    }
    let report = m.worktree.as_ref()?.join(kitchn_core::COOK_REPORT);
    fs::metadata(report).ok().map(|meta| mtime(&meta))
}

/// Why `m` may be let go, if it may: a protected, finished cook not yet
/// listed, whose pull request ended or whose branch is pushed and old.
fn releasable(
    home: &Home,
    outside: &impl Outside,
    cfg: &Config,
    m: &TaskMeta,
    now: u64,
) -> Option<Why> {
    if m.role != Role::Cook
        || m.extra_str("protected_at").is_none()
        || m.extra.contains_key(RELEASE_Q)
    {
        return None;
    }
    match outside.state(home, m).ok()? {
        TaskState::Done | TaskState::Failed => {}
        TaskState::Working | TaskState::Blocked(_) | TaskState::Starting => return None,
    }
    if let Some(end) = outside.ended(m) {
        return Some(Why::Ended(end));
    }
    let days = now.saturating_sub(finished_at(m)?) / 86_400;
    (cfg.release_after_days > 0 && days >= u64::from(cfg.release_after_days) && outside.pushed(m))
        .then_some(Why::Pushed(days))
}

/// The release question's first words, which with its answers and its
/// action make it known in the question record itself.
fn release_start(project: &str) -> String {
    format!("Release finished cooks in {project}?")
}

/// Whether `q` is the release question of `project`.
fn is_release(q: &kitchn_core::Question, project: &str) -> bool {
    q.action == Some(AskAction::Cleanup)
        && q.options
            .iter()
            .map(String::as_str)
            .eq([RELEASE_ALL, KEEP, PICK])
        && q.text.starts_with(&release_start(project))
}

/// The release question of `project` still waiting for the owner.
#[must_use]
pub fn open_release(home: &Home, project: &str) -> Option<u32> {
    let id = crate::sous::task_id(project).ok()?;
    kitchn_core::questions(home, &id)
        .iter()
        .filter(|q| q.is_open() && is_release(q, project))
        .map(|q| q.n)
        .max()
}

/// The release question an answer is for: question `only` when that is
/// it, or with no number when it is the only open question.
#[must_use]
pub fn release_answered(home: &Home, project: &str, only: Option<u32>) -> Option<u32> {
    let n = open_release(home, project)?;
    if let Some(o) = only {
        return (o == n).then_some(n);
    }
    let id = crate::sous::task_id(project).ok()?;
    let open = kitchn_core::questions(home, &id)
        .iter()
        .filter(|q| q.is_open())
        .count();
    (open == 1).then_some(n)
}

/// Asks, per project with a sous-chef and no release question open, about
/// the finished cooks that may be let go, and marks them listed.
fn ask_release(home: &Home, outside: &impl Outside, cfg: &Config, now: u64) -> Result<()> {
    let (open, _) = home.open_tasks()?;
    let mut by: BTreeMap<String, Vec<(TaskMeta, Why)>> = BTreeMap::new();
    for m in open {
        let project = crate::workspace::project_of(home, &m.root);
        if crate::sous::Sous::new(home, &project).meta().is_none()
            || open_release(home, &project).is_some()
        {
            continue;
        }
        if let Some(why) = releasable(home, outside, cfg, &m, now) {
            by.entry(project).or_default().push((m, why));
        }
    }
    for (project, cooks) in by {
        let listed = cooks
            .iter()
            .map(|(m, why)| format!("{} ({why})", cook_label(m)))
            .collect::<Vec<_>>()
            .join(", ");
        let text = format!(
            "{} {listed}. Each keeps a pin and can be restored; to choose, answer \"pick\" with them, as \"pick {}\".",
            release_start(&project),
            cooks
                .first()
                .map(|(m, _)| cook_label(m))
                .unwrap_or_default()
        );
        let options = [RELEASE_ALL.to_owned(), KEEP.to_owned(), PICK.to_owned()];
        let held = home.lock()?;
        let q = kitchn_core::record_question_held(
            home,
            &held,
            &crate::sous::task_id(&project)?,
            Asking {
                why: None,
                notes: &[],
                text: &text,
                options: &options,
                recommended: Some(1),
                action: Some(AskAction::Cleanup),
                about: None,
                incident: None,
            },
            &now_utc(),
        )?;
        for (m, _) in &cooks {
            home.update_held(&held, &m.id, |m| {
                m.extra.insert(RELEASE_Q.into(), q.n.into());
            })?;
        }
        drop(held);
        for (m, why) in &cooks {
            note(
                home,
                m,
                ActivityKind::Guard,
                &format!("offered to the owner for release ({why}; Q{})", q.n),
            );
        }
    }
    Ok(())
}

/// The owner's choice on the release question.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Choice {
    All,
    Keep,
    /// These cooks, by issue (`#89`, `89`) or task id.
    Pick(Vec<String>),
}

impl std::str::FromStr for Choice {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let s = s.trim().to_lowercase();
        if s == RELEASE_ALL {
            return Ok(Self::All);
        }
        if s == KEEP {
            return Ok(Self::Keep);
        }
        if let Some(rest) = s.strip_prefix(PICK) {
            let names: Vec<String> = rest
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect();
            if names.is_empty() {
                bail!("name the cooks to release after pick, as \"pick #89 #91\"");
            }
            return Ok(Self::Pick(names));
        }
        bail!("answer \"{RELEASE_ALL}\", \"{KEEP}\" or \"{PICK} #89 …\", not \"{s}\"")
    }
}

/// Whether `name` (`#89`, `89` or a task id) names `m`.
fn names(m: &TaskMeta, name: &str) -> bool {
    let issue = name.trim_start_matches('#');
    m.id.as_str() == name || m.issue.is_some_and(|i| i.to_string() == issue)
}

/// Acts on the owner's answer to release question `n` of `project`:
/// unprotects the chosen cooks and starts `kitchn dishwash --confirm` on
/// them (which keeps any whose commits are not safe elsewhere, and says so
/// on the board and to the sous-chef), then records the answer. Until both are done the
/// answer stays open, so answering again finishes it.
///
/// # Errors
/// When the answer is not one it takes, names a cook the question did not
/// list, or a record cannot be written; the answer is then applied again
/// by a retry.
pub fn answer_release(home: &Home, project: &str, n: u32, text: &str, by: &str) -> Result<()> {
    answer_release_with(home, project, n, text, by, |ids| {
        std::process::Command::new(crate::launch::kitchn_exe())
            .args(["dishwash", "--confirm"])
            .args(ids)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(drop)
            .context("starting kitchn dishwash --confirm")
    })
}

fn answer_release_with(
    home: &Home,
    project: &str,
    n: u32,
    text: &str,
    by: &str,
    dishwash: impl FnOnce(&[String]) -> Result<()>,
) -> Result<()> {
    let choice = text.parse::<Choice>()?;
    let (open, _) = steps::timed(Step::Check, || home.open_tasks())?;
    let listed: Vec<TaskMeta> = open
        .into_iter()
        .filter(|m| {
            m.extra.get(RELEASE_Q).and_then(serde_json::Value::as_u64) == Some(u64::from(n))
                && crate::workspace::project_of(home, &m.root) == project
        })
        .collect();
    let chosen: Vec<&TaskMeta> = match &choice {
        Choice::All => listed.iter().collect(),
        Choice::Keep => Vec::new(),
        Choice::Pick(wanted) => {
            let mut chosen = Vec::new();
            for w in wanted {
                let Some(m) = listed.iter().find(|m| names(m, w)) else {
                    bail!("Q{n} does not list {w}");
                };
                chosen.push(m);
            }
            chosen
        }
    };
    let id = crate::sous::task_id(project)?;
    {
        let held = steps::timed(Step::HouseLock, || home.lock())?;
        steps::timed(Step::Record, || {
            kitchn_core::claim_answer(home, &held, &id, Pick::One(n), text, by, &now_utc())
        })?;
    }
    let ids: Vec<String> = chosen.iter().map(|m| m.id.to_string()).collect();
    if !ids.is_empty() {
        // Marked first: whatever dishwash then keeps is told to the owner.
        crate::release_kept::choose(home, &ids, Some(n))
            .and_then(|()| crate::ops::protect_in(home, true, &ids))
            .with_context(|| format!("Q{n} is not applied yet: answer it again to finish"))?;
        if let Err(e) = dishwash(&ids) {
            // Protected again before the failure is told: a later "keep"
            // finds them as they were.
            let restored = crate::ops::protect_in(home, false, &ids)
                .and_then(|()| crate::release_kept::choose(home, &ids, None));
            let e = e.context(format!(
                "Q{n} is not applied yet: answer it again to finish"
            ));
            return Err(match restored {
                Ok(()) => e,
                Err(r) => e.context(format!("protecting them again failed too: {r:#}")),
            });
        }
    }
    let held = steps::timed(Step::HouseLock, || home.lock())?;
    steps::timed(Step::Record, || {
        kitchn_core::answer_delivered(home, &held, &id, &[n])
    })?;
    drop(held);
    for m in &listed {
        let what = if ids.contains(&m.id.to_string()) {
            "released by the owner: unprotected and handed to dishwash"
        } else {
            "kept protected by the owner"
        };
        note(home, m, ActivityKind::Guard, &format!("{what} (Q{n})"));
    }
    println!("answered the sous-chef Q{n}");
    Ok(())
}

/// `kitchn disk [--tend]`: what the next pass would trim and when; with
/// `tend`, the pass itself (the watcher's).
///
/// # Errors
/// When the house cannot be read.
pub fn run(tend: bool) -> Result<()> {
    let home = Home::from_env()?;
    let outside = Live {
        rex: RexCli::from_env(),
    };
    let cargo = Path::new("cargo");
    if tend {
        for t in tend_in(&home, &outside, cargo, now_secs())? {
            println!("{}", t.line());
        }
        return Ok(());
    }
    print!("{}", show(&home, &outside, cargo, now_secs())?);
    Ok(())
}

/// `kitchn disk`'s text: the disk, the pressure, when the next pass runs,
/// and each worktree's build output with when it goes or why it stays.
fn show(home: &Home, outside: &impl Outside, cargo: &Path, now: u64) -> Result<String> {
    let cfg = Config::load(home)?;
    let disk = outside.disk(home);
    let pressure = Pressure::of(disk, &cfg);
    let idle_after = pressure.idle_after(&cfg);
    let mut out = String::new();
    let free = disk.map_or_else(
        || "free space unknown".to_owned(),
        |d| format!("{} of {}", d.free_text(), size(d.total)),
    );
    let state = match pressure {
        Pressure::Normal => String::new(),
        Pressure::Low => format!(" · low (under {} GB or 10%)", cfg.min_free_gb),
        Pressure::Floor => format!(" · under the {} GB floor", cfg.disk_floor_gb),
    };
    writeln!(out, "disk: {free}{state}")?;
    let rule = idle_after.map_or_else(
        || "idle build output is not trimmed (trimIdleHours is 0)".to_owned(),
        |s| format!("idle build output is trimmed after {}", span(s)),
    );
    let last = Passes::load(home).last_pass;
    let next = if last == 0 {
        "once the watcher runs".to_owned()
    } else {
        let at = last.saturating_add(PASS_EVERY);
        format!("in {}", span(at.saturating_sub(now).max(60)))
    };
    writeln!(out, "{rule}; next pass {next}")?;
    let trees = trees(home, &cfg)?;
    if trees.is_empty() {
        writeln!(out, "no worktrees in use")?;
    }
    for tree in trees {
        let bytes = match build_output(cargo, &tree.path) {
            Ok(b) if b.is_empty() => {
                writeln!(out, "{} {}: no build output", tree.project, tree.label())?;
                continue;
            }
            Ok(b) => b.bytes,
            Err(why) => {
                writeln!(out, "{} {}: kept ({why})", tree.project, tree.label())?;
                continue;
            }
        };
        let when = match judge(home, outside, &tree, now, idle_after) {
            Verdict::Idle { ago } => format!("trimmed next pass (idle {})", span(ago)),
            Verdict::Recent { ago, due } => format!(
                "trimmed in {} (changed {} ago)",
                span(due.saturating_sub(now).max(60)),
                span(ago)
            ),
            Verdict::Busy(why) => format!("kept: {why}"),
            Verdict::Off => "kept: trimming is off".to_owned(),
        };
        writeln!(
            out,
            "{} {}: {} · {when}",
            tree.project,
            tree.label(),
            size(bytes)
        )?;
    }
    Ok(out)
}

#[cfg(test)]
#[path = "disk_tests.rs"]
mod tests;
