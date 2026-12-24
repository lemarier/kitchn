//! Which panes are kitchn's own, and how often keep-alive may bring a board
//! back.
//!
//! kitchn acts on a pane only on positive identity, from the program in it
//! or from how kitchn launched it, never from its title or screen:
//!
//! - the board writes `boards/<project>/<pane>.json` (its pane, the nonce
//!   kitchn launched it with, its pid and when) every few seconds; a board
//!   pane is ours while that record is fresh, names the pane the sous-chef
//!   records and its nonce, and its pid is the one Rex shows in the
//!   foreground. A board that finds another pane recorded quits;
//! - the sous-chef's own hooks and status line write `beats/<task>.json`
//!   (its pane, its task, the pid Rex showed in its foreground, and when);
//!   its pane is ours while Rex shows that same pid in the foreground. An
//!   idle agent runs no hook, so its record is not refreshed: the pid,
//!   which a restored or exited pane cannot keep, is what is checked. A
//!   sous-chef with no such record (started before its hooks wrote one) is
//!   ours when its foreground, descending from the pane's own process and
//!   running as the owner, was started with its `KR_TASK` and this pane's
//!   `REX_BLOCK`; the record is then written for it.
//!
//! A pane that is ours by its last record, where Rex now shows no program
//! (it exited, or only the login shell Rex restores), is idle: kitchn may
//! close and replace it. Anything else is unknown: never typed into, closed
//! or reused, looked at again later.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use kitchn_core::{BlockId, Home, PaneProcess, Rex, TaskId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::build::Build;

/// The environment variable that carries a board's launch nonce.
pub const BOARD_NONCE: &str = "KR_BOARD_NONCE";
/// How often a board writes its record.
const BOARD_EVERY: Duration = Duration::from_secs(5);
/// How old a board's record may be and still count.
const BOARD_FRESH: u64 = 30;
/// How long a board pane may stay unknown before a new board is opened
/// beside it.
pub const GRACE: u64 = 90;
/// How often an agent's hooks rewrite its record.
const AGENT_EVERY: u64 = 60;

/// What runs in a pane, as far as kitchn can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Running {
    /// Rex confirms the pane is gone (or none is recorded).
    Missing,
    /// Its program identified itself as kitchn's.
    Ours,
    /// Ours by its last record, and Rex shows no program there now: it
    /// exited (`exited`), or only a login shell is left.
    Idle {
        /// Its program exited and Rex kept the pane.
        exited: bool,
    },
    /// Rex shows a program there that has not identified itself: left
    /// alone (a board gets a new one beside it after [`GRACE`]).
    Unidentified,
    /// Rex could not say: left alone, looked at again later.
    Unknown,
}

impl Running {
    /// Whether an agent pane in this state is recovered like a missing one.
    #[must_use]
    pub fn agent_down(self) -> bool {
        match self {
            Self::Missing | Self::Idle { .. } => true,
            Self::Ours | Self::Unidentified | Self::Unknown => false,
        }
    }

    /// Alive, down, or not known: `souschef list` and the board's rail
    /// show the same.
    #[must_use]
    pub fn alive(self) -> Option<bool> {
        match self {
            Self::Ours => Some(true),
            Self::Missing | Self::Idle { .. } => Some(false),
            Self::Unidentified | Self::Unknown => None,
        }
    }
}

impl fmt::Display for Running {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "missing",
            Self::Ours => "running",
            Self::Idle { exited: true } => "exited",
            Self::Idle { exited: false } => "shell only",
            Self::Unidentified => "not identified",
            Self::Unknown => "unknown",
        })
    }
}

/// A board's own record of itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardBeat {
    /// Its pane.
    pub block: BlockId,
    /// The nonce kitchn launched it with.
    pub nonce: String,
    /// Its process.
    pub pid: u32,
    /// When it wrote this, in seconds since 1970.
    pub at: u64,
    /// The binary it runs; none from a kitchn too old to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
}

/// A sous-chef agent's own record of itself, from its hooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentBeat {
    /// Its pane.
    pub block: BlockId,
    /// Its task.
    pub task: String,
    /// The pid Rex showed in its pane's foreground.
    pub pid: u32,
    /// When it wrote this, in seconds since 1970.
    pub at: u64,
}

/// `project`'s board record for the pane `block`
/// (`boards/<project>/<id>.json`): one per pane, so two boards never write
/// over each other's. `None` for an id that is no plain file name.
fn board_beat_path(home: &Home, project: &str, block: &BlockId) -> Option<PathBuf> {
    let id = block.as_str().strip_prefix("block:")?;
    let plain = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then(|| {
        home.root()
            .join("boards")
            .join(project)
            .join(format!("{id}.json"))
    })
}

fn agent_beat_path(home: &Home, task: &TaskId) -> PathBuf {
    home.root().join("beats").join(format!("{task}.json"))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn read_beat<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn write_beat(path: &Path, beat: &impl Serialize) -> Result<()> {
    if let Some(dir) = path.parent() {
        kitchn_core::private::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    kitchn_core::private::write(&tmp, serde_json::to_string(beat)?)
        .and_then(|()| fs::rename(&tmp, path))
        .with_context(|| format!("writing {}", path.display()))
}

/// This process's Rex pane (`REX_BLOCK`), if it runs in one.
#[must_use]
pub fn own_block() -> Option<BlockId> {
    std::env::var("REX_BLOCK")
        .ok()
        .and_then(|b| BlockId::new(&b).ok())
}

/// Writes `project`'s board record: this process, running `build`, in
/// `block`, launched with `nonce`.
///
/// # Errors
/// When the record cannot be written.
pub fn board_beat(
    home: &Home,
    project: &str,
    block: BlockId,
    nonce: String,
    build: Build,
    at: u64,
) -> Result<()> {
    let path = board_beat_path(home, project, &block)
        .with_context(|| format!("{} is no plain pane id", block.as_str()))?;
    let beat = BoardBeat {
        block,
        nonce,
        pid: std::process::id(),
        at,
        build: Some(build),
    };
    write_beat(&path, &beat)
}

static SUPERSEDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this board found it is no longer its sous-chef's current one
/// (another was opened in its place): it then quits.
#[must_use]
pub fn superseded() -> bool {
    SUPERSEDED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the board in `block` is no longer `project`'s recorded board:
/// the sous-chef records another pane. No record, or none recorded (a
/// replacement being opened), is no such word.
fn replaced(home: &Home, project: &str, block: &BlockId) -> bool {
    crate::sous::Sous::new(home, project)
        .meta()
        .and_then(|m| m.board_block)
        .is_some_and(|current| &current != block)
}

/// Keeps `project`'s board record fresh while this board runs, when kitchn
/// launched it (in a Rex pane, with a nonce): a board the owner ran by hand
/// writes none.
pub fn spawn_board_beat(home: Home, project: String) {
    let (Some(block), Ok(nonce)) = (own_block(), std::env::var(BOARD_NONCE)) else {
        return;
    };
    let started = now();
    let build = Build::current();
    std::thread::spawn(move || {
        loop {
            // Past its start (the sous-chef records a new board just after
            // opening it), a board that is no longer the recorded one, as
            // after it was replaced while it hung, quits rather than run
            // beside its replacement.
            if now().saturating_sub(started) >= BOARD_FRESH && replaced(&home, &project, &block) {
                SUPERSEDED.store(true, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            // A record that cannot be written now is tried again next time;
            // the board itself goes on either way.
            let _ = board_beat(
                &home,
                &project,
                block.clone(),
                nonce.clone(),
                build.clone(),
                now(),
            );
            std::thread::sleep(BOARD_EVERY);
        }
    });
}

/// From a sous-chef's hook or status line, in `block`: records its pane,
/// task and the pid Rex shows in its pane's foreground (the agent, while
/// its hook runs). At most once a minute per pane.
///
/// # Errors
/// When Rex cannot say, or the record cannot be written.
pub fn agent_beat(
    home: &Home,
    rex: &impl Rex,
    task: &TaskId,
    block: BlockId,
    at: u64,
) -> Result<()> {
    let path = agent_beat_path(home, task);
    if read_beat::<AgentBeat>(&path)
        .is_some_and(|b| b.block == block && at.saturating_sub(b.at) < AGENT_EVERY)
    {
        return Ok(());
    }
    let Some(fg) = rex.pane_process(&block)?.and_then(|p| p.foreground) else {
        return Ok(());
    };
    let beat = AgentBeat {
        block,
        task: task.to_string(),
        pid: fg.pid,
        at,
    };
    write_beat(&path, &beat)
}

/// From inside an agent (its hook or status line): when it is a sous-chef
/// in a Rex pane, refreshes its record. Never fails: a hook must not.
pub fn beat_from_agent() {
    let (Ok(task), Ok(home), Some(block)) =
        (std::env::var("KR_TASK"), Home::from_env(), own_block())
    else {
        return;
    };
    if crate::sous::of_task(&home, &task).is_none() {
        return;
    }
    let Ok(id) = TaskId::new(&task) else { return };
    // Not written now is written by its next hook.
    let _ = agent_beat(&home, &kitchn_core::RexCli::from_env(), &id, block, now());
}

/// What Rex shows when no program runs in a pane: `Some(true)` when its
/// program exited, `Some(false)` when only the login shell Rex restores is
/// left (Rex names it `-zsh`, say), `None` when a program runs.
fn no_program(p: &PaneProcess) -> Option<bool> {
    match &p.foreground {
        None => p.last_exit.is_some().then_some(true),
        Some(fg) => fg
            .argv0
            .as_deref()
            .is_some_and(|a| a.starts_with('-'))
            .then_some(false),
    }
}

/// Rex's report for `block`, or the state it already settles.
fn report(rex: &impl Rex, block: Option<&BlockId>) -> Result<PaneProcess, Running> {
    let b = block.ok_or(Running::Missing)?;
    match rex.pane_process(b) {
        Ok(Some(p)) => Ok(p),
        Ok(None) => Err(Running::Missing),
        Err(_) => Err(Running::Unknown),
    }
}

/// `project`'s board pane `block`, launched with `nonce`.
#[must_use]
pub fn board(
    rex: &impl Rex,
    home: &Home,
    project: &str,
    block: Option<&BlockId>,
    nonce: Option<&str>,
    at: u64,
) -> Running {
    let p = match report(rex, block) {
        Ok(p) => p,
        Err(state) => return state,
    };
    let beat = block
        .and_then(|b| board_beat_path(home, project, b))
        .and_then(|path| read_beat::<BoardBeat>(&path))
        .filter(|b| Some(&b.block) == block && Some(b.nonce.as_str()) == nonce);
    let Some(beat) = beat else {
        return Running::Unidentified;
    };
    let foreground = p.foreground.as_ref().map(|f| f.pid);
    if at.saturating_sub(beat.at) <= BOARD_FRESH && foreground == Some(beat.pid) {
        return Running::Ours;
    }
    match no_program(&p) {
        Some(exited) => Running::Idle { exited },
        None => Running::Unidentified,
    }
}

/// When `project`'s board in `block` last identified itself, if it ever
/// did with `nonce`.
#[must_use]
pub fn board_seen(home: &Home, project: &str, block: &BlockId, nonce: Option<&str>) -> Option<u64> {
    read_beat::<BoardBeat>(&board_beat_path(home, project, block)?)
        .filter(|b| &b.block == block && Some(b.nonce.as_str()) == nonce)
        .map(|b| b.at)
}

/// Whether `project`'s board in `block`, launched with `nonce`, runs a
/// binary an install has since replaced. A record that names no binary was
/// written by a kitchn older than this one.
#[must_use]
pub fn board_outdated(
    home: &Home,
    project: &str,
    block: Option<&BlockId>,
    nonce: Option<&str>,
) -> bool {
    block
        .and_then(|b| board_beat_path(home, project, b))
        .and_then(|path| read_beat::<BoardBeat>(&path))
        .filter(|b| Some(&b.block) == block && Some(b.nonce.as_str()) == nonce)
        .is_some_and(|b| b.build.is_none_or(|build| build.replaced()))
}

/// Whether `project`'s board pane `block`, which has not identified
/// itself, has had its [`GRACE`]: counted from the latest of when it last
/// did, its last opening, and when a sweep first saw it unidentified. A
/// pane no sweep has seen so yet is not overdue.
#[must_use]
pub fn board_overdue(
    home: &Home,
    project: &str,
    block: Option<&BlockId>,
    nonce: Option<&str>,
    relaunches: &Relaunches,
    now: u64,
) -> bool {
    let Some(first) = relaunches.unidentified_since else {
        return false;
    };
    let seen = block.and_then(|b| board_seen(home, project, b, nonce));
    let since = first.max(relaunches.last).max(seen.unwrap_or(0));
    now.saturating_sub(since) >= GRACE
}

/// `project`'s sous-chef pane `block`.
#[must_use]
pub fn agent(rex: &impl Rex, home: &Home, project: &str, block: Option<&BlockId>) -> Running {
    agent_seen(rex, home, project, block, crate::proc_env::of, now())
}

/// [`agent`], reading a process's environment with `env_of`, at `at`.
///
/// Without a record that names the program in the foreground (a sous-chef
/// started before its hooks wrote one, or relaunched in its pane), the
/// program is still ours when it is the one kitchn launched there (see
/// [`launched_for`]). Its record is then written, so the next look needs
/// no more.
fn agent_seen(
    rex: &impl Rex,
    home: &Home,
    project: &str,
    block: Option<&BlockId>,
    env_of: impl Fn(u32) -> Option<Vec<String>>,
    at: u64,
) -> Running {
    let p = match report(rex, block) {
        Ok(p) => p,
        Err(state) => return state,
    };
    let Ok(task) = crate::sous::task_id(project) else {
        return Running::Unknown;
    };
    let path = agent_beat_path(home, &task);
    let beat = read_beat::<AgentBeat>(&path)
        .filter(|b| Some(&b.block) == block && b.task == task.as_str());
    let foreground = p.foreground.as_ref().map(|f| f.pid);
    if beat.as_ref().is_some_and(|b| foreground == Some(b.pid)) {
        return Running::Ours;
    }
    match no_program(&p) {
        Some(exited) if beat.is_some() => return Running::Idle { exited },
        Some(_) => return Running::Unidentified,
        None => {}
    }
    let (Some(block), Some(owner)) = (block, house_owner(home)) else {
        return Running::Unidentified;
    };
    let Some(pid) = launched_for(&p, &task, block, owner, env_of) else {
        return Running::Unidentified;
    };
    let beat = AgentBeat {
        block: block.clone(),
        task: task.to_string(),
        pid,
        at,
    };
    // Not written now, it is written at the next look or hook.
    let _ = write_beat(&path, &beat);
    Running::Ours
}

/// The foreground pid of `p` when it is the agent kitchn launched for
/// `task` in `block`: the pane's foreground, which is the pane's own
/// process or descends from it by Rex's ancestors (a login shell's
/// `login`, then `-zsh`), runs as `owner`, and was started with
/// `KR_TASK` set once, to `task`, and `REX_BLOCK` set once, to `block`.
/// Its title and screen prove nothing.
fn launched_for(
    p: &PaneProcess,
    task: &TaskId,
    block: &BlockId,
    owner: u32,
    env_of: impl Fn(u32) -> Option<Vec<String>>,
) -> Option<u32> {
    let fg = p.foreground.as_ref()?;
    let child = p.child.as_ref()?.pid;
    let top = p.ancestors.last().map_or(fg.pid, |a| a.pid);
    if top != child || fg.user_id != Some(owner) {
        return None;
    }
    let env = env_of(fg.pid)?;
    let ours = crate::proc_env::sole(&env, "KR_TASK") == Some(task.as_str())
        && crate::proc_env::sole(&env, "REX_BLOCK") == Some(block.as_str());
    ours.then_some(fg.pid)
}

/// The user who owns the house: its folder's owner.
fn house_owner(home: &Home) -> Option<u32> {
    use std::os::unix::fs::MetadataExt as _;
    fs::metadata(home.root()).ok().map(|m| m.uid())
}

/// The wait before the first relaunch's follow-up, doubling after each.
const FIRST_WAIT: u64 = 60;
/// The longest wait between two relaunches.
const MAX_WAIT: u64 = 3600;
/// After this many relaunches the sous-chef is told, once.
pub const TELL_AFTER: u32 = 3;
/// A board seen running this long after its last relaunch is steady: the
/// count starts again.
const STEADY: u64 = 600;

/// The board relaunches of one sous-chef (`sous/<name>/board-relaunch.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relaunches {
    /// Relaunches since the board last ran steadily.
    pub attempts: u32,
    /// When the last one was, in seconds since 1970.
    pub last: u64,
    /// When the first one of this incident was: names the incident.
    #[serde(default)]
    pub since: u64,
    /// Whether the sous-chef was told that the board keeps exiting.
    #[serde(default)]
    pub told: bool,
    /// Since when the board has been seen running without a break; any
    /// other reading (unknown included) starts it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healthy_since: Option<u64>,
    /// When a sweep first saw the current board pane not identified: its
    /// grace counts from then, even for a board that never wrote a record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unidentified_since: Option<u64>,
}

impl Relaunches {
    fn path(dir: &Path) -> PathBuf {
        dir.join("board-relaunch.json")
    }

    /// The record in a sous-chef's folder; none is a fresh count.
    ///
    /// # Errors
    /// When it cannot be read or parsed: a damaged record is no fresh
    /// count, so nothing is relaunched on it.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = Self::path(dir);
        match fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Writes it, or removes it when there is nothing to keep.
    ///
    /// # Errors
    /// When the file cannot be written or removed.
    pub fn save(&self, dir: &Path) -> Result<()> {
        let path = Self::path(dir);
        if *self == Self::default() {
            return match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
            };
        }
        let tmp = path.with_extension("json.tmp");
        kitchn_core::private::write(&tmp, serde_json::to_string(self)?)
            .and_then(|()| fs::rename(&tmp, &path))
            .with_context(|| format!("writing {}", path.display()))
    }

    /// How long to wait after the last relaunch before the next.
    fn wait(&self) -> u64 {
        let doublings = self.attempts.saturating_sub(1).min(6);
        FIRST_WAIT.saturating_mul(1 << doublings).min(MAX_WAIT)
    }

    /// Whether a board that is not running may be relaunched at `now`.
    #[must_use]
    pub fn may(&self, now: u64) -> bool {
        self.attempts == 0 || now.saturating_sub(self.last) >= self.wait()
    }

    /// The record after a relaunch at `now`.
    #[must_use]
    pub fn after_relaunch(self, now: u64) -> Self {
        Self {
            attempts: self.attempts.saturating_add(1),
            last: now,
            since: if self.attempts == 0 { now } else { self.since },
            healthy_since: None,
            unidentified_since: None,
            ..self
        }
    }

    /// The record once the board is seen running at `now`: a fresh count
    /// once it has been seen running, without a break, for [`STEADY`]
    /// seconds.
    #[must_use]
    pub fn seen_running(self, now: u64) -> Self {
        if self.attempts == 0 {
            return Self {
                unidentified_since: None,
                ..self
            };
        }
        let since = self.healthy_since.unwrap_or(now);
        if now.saturating_sub(since) >= STEADY {
            Self::default()
        } else {
            Self {
                healthy_since: Some(since),
                unidentified_since: None,
                ..self
            }
        }
    }

    /// The record once the board pane is seen not identified at `now`:
    /// its steady run starts again, and its grace starts if it had not.
    #[must_use]
    pub fn seen_unidentified(self, now: u64) -> Self {
        Self {
            healthy_since: None,
            unidentified_since: Some(self.unidentified_since.unwrap_or(now)),
            ..self
        }
    }

    /// The record once the board is seen anything but running: its steady
    /// run, if any, starts again.
    #[must_use]
    pub fn seen_not_running(self) -> Self {
        Self {
            healthy_since: None,
            ..self
        }
    }

    /// Whether the sous-chef is now due the one note that its board keeps
    /// exiting.
    #[must_use]
    pub fn due_telling(&self) -> bool {
        !self.told && self.attempts >= TELL_AFTER
    }

    /// Minutes until the next relaunch may happen, rounded up.
    #[must_use]
    pub fn next_in_minutes(&self) -> u64 {
        self.wait().div_ceil(60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::{PaneExit, PaneProcessInfo};

    fn fg(pid: u32, argv0: Option<&str>) -> PaneProcess {
        PaneProcess {
            last_exit: None,
            child: None,
            foreground: Some(PaneProcessInfo {
                pid,
                name: "x".into(),
                argv0: argv0.map(str::to_owned),
                ..PaneProcessInfo::default()
            }),
            ancestors: Vec::new(),
        }
    }

    /// A [`Rex`] with one pane's process report.
    struct Fake(Option<kitchn_core::Result<Option<PaneProcess>>>);

    impl Rex for Fake {
        fn program_status(
            &self,
            _: &BlockId,
        ) -> kitchn_core::Result<Option<kitchn_core::ProgramStatus>> {
            Ok(None)
        }
        fn screen_tail(&self, _: &BlockId, _: usize) -> kitchn_core::Result<Option<String>> {
            Ok(None)
        }
        fn pane_process(&self, _: &BlockId) -> kitchn_core::Result<Option<PaneProcess>> {
            match &self.0 {
                Some(Ok(r)) => Ok(r.clone()),
                _ => Err(kitchn_core::Error::Rex {
                    command: "process".into(),
                    message: "refused".into(),
                }),
            }
        }
    }

    fn shows(p: PaneProcess) -> Fake {
        Fake(Some(Ok(Some(p))))
    }

    fn block(n: u8) -> BlockId {
        BlockId::new(&format!("block:{n}")).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn board_record(home: &Home, b: u8, nonce: &str, pid: u32, at: u64) {
        let beat = BoardBeat {
            block: block(b),
            nonce: nonce.into(),
            pid,
            at,
            build: Some(Build::current()),
        };
        let path = board_beat_path(home, "shop", &block(b)).unwrap_or_else(|| unreachable!());
        write_beat(&path, &beat).unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn agent_record(home: &Home, b: u8, task: &str, pid: u32) {
        let id = TaskId::new(task).unwrap_or_else(|e| unreachable!("{e}"));
        let beat = AgentBeat {
            block: block(b),
            task: task.into(),
            pid,
            at: 0,
        };
        write_beat(&agent_beat_path(home, &id), &beat).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_board_is_ours_only_by_its_own_fresh_record_with_the_nonce() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let b = Some(block(2));
        let seen = |rex: &Fake, nonce: &str, at: u64| {
            board(rex, &home, "shop", b.as_ref(), Some(nonce), at)
        };
        // No record: whatever runs there is not identified.
        assert_eq!(seen(&shows(fg(6, None)), "n1", 100), Running::Unidentified);
        board_record(&home, 2, "n1", 6, 100);
        assert_eq!(
            seen(&shows(fg(6, None)), "n1", 100 + BOARD_FRESH),
            Running::Ours
        );
        // Another nonce (an older launch), another pid in the foreground
        // (an editor run from the pane), a stale record: not ours.
        assert_eq!(seen(&shows(fg(6, None)), "n2", 100), Running::Unidentified);
        assert_eq!(seen(&shows(fg(9, None)), "n1", 100), Running::Unidentified);
        assert_eq!(
            seen(&shows(fg(6, None)), "n1", 101 + BOARD_FRESH),
            Running::Unidentified
        );
        // Our stale record, and Rex shows no program: idle.
        assert_eq!(
            seen(&shows(fg(8, Some("-zsh"))), "n1", 1000),
            Running::Idle { exited: false }
        );
        let exited = PaneProcess {
            last_exit: Some(PaneExit { exit_code: 1 }),
            ..PaneProcess::default()
        };
        assert_eq!(
            seen(&shows(exited), "n1", 1000),
            Running::Idle { exited: true }
        );
        // A shell running a script is a program: unknown.
        assert_eq!(
            seen(&shows(fg(8, Some("bash"))), "n1", 1000),
            Running::Unidentified
        );
        // Rex's word: gone, refused, or nothing recorded.
        assert_eq!(seen(&Fake(Some(Ok(None))), "n1", 100), Running::Missing);
        assert_eq!(seen(&Fake(None), "n1", 100), Running::Unknown);
        assert_eq!(
            board(&Fake(None), &home, "shop", None, None, 0),
            Running::Missing
        );
        // A board in another pane writes its own record: this one's stays,
        // and neither names the other.
        board_record(&home, 3, "n9", 7, 100);
        assert_eq!(seen(&shows(fg(6, None)), "n1", 100), Running::Ours);
        let other = board(
            &shows(fg(7, None)),
            &home,
            "shop",
            Some(&block(3)),
            Some("n1"),
            100,
        );
        assert_eq!(other, Running::Unidentified, "its own nonce only");
        let other = board(
            &shows(fg(7, None)),
            &home,
            "shop",
            Some(&block(3)),
            Some("n9"),
            100,
        );
        assert_eq!(other, Running::Ours);
    }

    #[test]
    fn a_board_record_is_kept_only_for_a_plain_pane_id() {
        let home = Home::new("/h");
        assert_eq!(
            board_beat_path(&home, "shop", &block(2)),
            Some(PathBuf::from("/h/boards/shop/2.json"))
        );
        for odd in ["block:../x", "block:a/b", "block:a.b"] {
            let b = BlockId::new(odd).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(board_beat_path(&home, "shop", &b), None, "{odd}");
        }
        let long = BlockId::new(&format!("block:{}", "a".repeat(129)))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(board_beat_path(&home, "shop", &long), None);
    }

    #[test]
    fn a_board_that_never_said_anything_has_its_grace_from_when_a_sweep_first_saw_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let b = block(2);
        let overdue =
            |r: &Relaunches, now: u64| board_overdue(&home, "shop", Some(&b), None, r, now);
        // Never seen yet: not overdue, whatever the time.
        assert!(!overdue(&Relaunches::default(), 1_000_000));
        let first = Relaunches::default().seen_unidentified(1_000_000);
        assert!(!overdue(&first, 1_000_000 + GRACE - 1));
        // Seen again later: the first sighting stands.
        let again = first.clone().seen_unidentified(1_000_050);
        assert_eq!(again.unidentified_since, Some(1_000_000));
        assert!(overdue(&again, 1_000_000 + GRACE));
        // Seen running, or replaced: the sighting is forgotten.
        assert_eq!(
            again.clone().seen_running(1_000_100).unidentified_since,
            None
        );
        assert_eq!(again.after_relaunch(1_000_100).unidentified_since, None);
        // A record it wrote later counts from then.
        board_record(&home, 2, "n1", 6, 1_000_080);
        let said = Relaunches::default().seen_unidentified(1_000_000);
        assert!(!board_overdue(
            &home,
            "shop",
            Some(&b),
            Some("n1"),
            &said,
            1_000_000 + GRACE
        ));
    }

    #[test]
    fn a_board_is_replaced_only_once_another_pane_is_recorded() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let sous = crate::sous::Sous::new(&home, "shop");
        let save = |board: Option<&str>| {
            sous.save(&crate::sous::SousMeta {
                name: "shop".into(),
                board_block: board.and_then(|b| BlockId::new(b).ok()),
                ..crate::sous::SousMeta::default()
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        };
        assert!(!replaced(&home, "shop", &block(2)), "no record");
        save(Some("block:2"));
        assert!(!replaced(&home, "shop", &block(2)));
        save(None);
        assert!(
            !replaced(&home, "shop", &block(2)),
            "a replacement being opened"
        );
        save(Some("block:3"));
        assert!(replaced(&home, "shop", &block(2)));
    }

    #[test]
    fn a_sous_chef_is_ours_while_rex_shows_the_pid_its_hooks_recorded() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let b = Some(block(1));
        let seen = |rex: &Fake| agent_seen(rex, &home, "shop", b.as_ref(), |_| None, 0);
        assert_eq!(
            seen(&shows(fg(5, None))),
            Running::Unidentified,
            "no record"
        );
        agent_record(&home, 1, "shop-sous", 5);
        // Old, as an idle agent's record is: the pid still says so.
        assert_eq!(seen(&shows(fg(5, None))), Running::Ours);
        // Another program in its pane, or a restored login shell.
        assert_eq!(seen(&shows(fg(9, None))), Running::Unidentified);
        assert_eq!(seen(&Fake(None)), Running::Unknown, "Rex refused");
        assert_eq!(
            seen(&shows(fg(8, Some("-zsh")))),
            Running::Idle { exited: false }
        );
        assert!(Running::Idle { exited: false }.agent_down());
        // Another project's record says nothing about this one.
        agent_record(&home, 1, "cafe-sous", 5);
        let cafe = TaskId::new("shop-sous").unwrap_or_else(|e| unreachable!("{e}"));
        fs::remove_file(agent_beat_path(&home, &cafe)).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(seen(&shows(fg(5, None))), Running::Unidentified);
    }

    /// A process run by `uid`.
    fn info(pid: u32, uid: u32, name: &str, argv0: &str) -> PaneProcessInfo {
        PaneProcessInfo {
            pid,
            user_id: Some(uid),
            name: name.into(),
            argv0: Some(argv0.into()),
            ..PaneProcessInfo::default()
        }
    }

    /// The pane's own process `pid`, run by `uid`, in its foreground.
    fn launched(pid: u32, uid: u32) -> PaneProcess {
        let agent = info(pid, uid, "claude", "claude");
        PaneProcess {
            child: Some(agent.clone()),
            foreground: Some(agent),
            ..PaneProcess::default()
        }
    }

    /// As Rex reports a sous-chef started from a login shell: the pane's
    /// `login` (root), then `-zsh`, then the agent `pid` in the foreground.
    fn from_login_shell(pid: u32, uid: u32) -> PaneProcess {
        let login = info(1333, 0, "login", "login");
        PaneProcess {
            child: Some(login.clone()),
            foreground: Some(info(pid, uid, "claude", "claude")),
            ancestors: vec![info(1435, uid, "zsh", "-zsh"), login],
            ..PaneProcess::default()
        }
    }

    fn env_of(entries: &'static [&'static str]) -> impl Fn(u32) -> Option<Vec<String>> {
        move |_| Some(entries.iter().map(|e| (*e).to_owned()).collect())
    }

    const SHOP_IN_1: &[&str] = &["HOME=/h", "KR_TASK=shop-sous", "REX_BLOCK=block:1"];

    fn owner_of(home: &Home) -> u32 {
        house_owner(home).unwrap_or_else(|| unreachable!("the house is there"))
    }

    #[test]
    fn a_sous_chef_without_a_record_is_ours_by_its_launch_environment() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let me = owner_of(&home);
        let b = Some(block(1));
        let task = TaskId::new("shop-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let seen = agent_seen(
            &shows(launched(5, me)),
            &home,
            "shop",
            b.as_ref(),
            env_of(SHOP_IN_1),
            700,
        );
        assert_eq!(seen, Running::Ours);
        let beat: Option<AgentBeat> = read_beat(&agent_beat_path(&home, &task));
        assert_eq!(
            beat.map(|b| (b.block, b.task, b.pid, b.at)),
            Some((block(1), "shop-sous".into(), 5, 700)),
            "its record is written"
        );
        // Now the record alone says so: the environment is not read again.
        let again = agent_seen(
            &shows(launched(5, me)),
            &home,
            "shop",
            b.as_ref(),
            |_| None,
            800,
        );
        assert_eq!(again, Running::Ours);
    }

    #[test]
    fn a_sous_chef_started_from_a_login_shell_is_ours_by_its_launch_environment() {
        // login (root) -> -zsh -> claude, as the sous-chefs started before
        // agent records run.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let me = owner_of(&home);
        let b = Some(block(1));
        let seen = agent_seen(
            &shows(from_login_shell(3404, me)),
            &home,
            "shop",
            b.as_ref(),
            env_of(SHOP_IN_1),
            60,
        );
        assert_eq!(seen, Running::Ours);
        let task = TaskId::new("shop-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let beat: Option<AgentBeat> = read_beat(&agent_beat_path(&home, &task));
        assert_eq!(beat.map(|b| (b.block, b.pid)), Some((block(1), 3404)));
    }

    #[test]
    fn a_sous_chef_whose_record_names_another_pid_is_ours_by_its_launch_environment() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let me = owner_of(&home);
        let b = Some(block(1));
        agent_record(&home, 1, "shop-sous", 5);
        let env = env_of(SHOP_IN_1);
        let seen = agent_seen(&shows(launched(9, me)), &home, "shop", b.as_ref(), env, 50);
        assert_eq!(seen, Running::Ours, "relaunched in its pane");
        let task = TaskId::new("shop-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let beat: Option<AgentBeat> = read_beat(&agent_beat_path(&home, &task));
        assert_eq!(beat.map(|b| b.pid), Some(9));
    }

    #[test]
    fn a_program_not_launched_for_this_sous_chef_stays_unidentified() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let me = owner_of(&home);
        let b = Some(block(1));
        let seen = |p: PaneProcess, env: &'static [&'static str]| {
            agent_seen(&shows(p), &home, "shop", b.as_ref(), env_of(env), 50)
        };
        let unidentified = |p: PaneProcess, env: &'static [&'static str], why: &str| {
            assert_eq!(seen(p, env), Running::Unidentified, "{why}");
        };
        let shell = || from_login_shell(3404, me);
        unidentified(
            shell(),
            &["KR_TASK=cafe-sous", "REX_BLOCK=block:1"],
            "another sous-chef's",
        );
        unidentified(
            shell(),
            &["KR_TASK=shop-i1", "REX_BLOCK=block:1"],
            "a worker's",
        );
        unidentified(shell(), &["REX_BLOCK=block:1"], "no KR_TASK");
        unidentified(
            shell(),
            &[
                "KR_TASK=shop-sous",
                "KR_TASK=cafe-sous",
                "REX_BLOCK=block:1",
            ],
            "KR_TASK set twice",
        );
        unidentified(shell(), &["KR_TASK=shop-sous"], "no REX_BLOCK");
        unidentified(
            shell(),
            &["KR_TASK=shop-sous", "REX_BLOCK=block:2"],
            "started in another pane",
        );
        unidentified(
            shell(),
            &[
                "KR_TASK=shop-sous",
                "REX_BLOCK=block:1",
                "REX_BLOCK=block:2",
            ],
            "REX_BLOCK set twice",
        );
        unidentified(from_login_shell(3404, me + 1), SHOP_IN_1, "another user's");
        let mut no_user = shell();
        if let Some(f) = no_user.foreground.as_mut() {
            f.user_id = None;
        }
        unidentified(no_user, SHOP_IN_1, "a user Rex cannot say");
        // Ancestors that do not lead to the pane's own process.
        let mut astray = shell();
        astray.ancestors.pop();
        unidentified(
            astray,
            SHOP_IN_1,
            "ancestors stop short of the pane's process",
        );
        let mut child = launched(5, me);
        if let Some(c) = child.child.as_mut() {
            c.pid = 4;
        }
        unidentified(child, SHOP_IN_1, "no ancestors, and not the pane's process");
        let mut no_child = shell();
        no_child.child = None;
        unidentified(no_child, SHOP_IN_1, "Rex names no pane process");
        // A restored login shell is never read.
        unidentified(fg(8, Some("-zsh")), SHOP_IN_1, "a login shell");
        // An environment that cannot be read.
        let unread = agent_seen(&shows(shell()), &home, "shop", b.as_ref(), |_| None, 50);
        assert_eq!(unread, Running::Unidentified);
        let task = TaskId::new("shop-sous").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!agent_beat_path(&home, &task).exists(), "no record written");
    }

    #[test]
    fn an_agents_hook_records_the_pid_rex_shows_at_most_once_a_minute() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let task = TaskId::new("shop-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let path = agent_beat_path(&home, &task);
        assert!(agent_beat(&home, &shows(fg(5, None)), &task, block(1), 1000).is_ok());
        let beat: Option<AgentBeat> = read_beat(&path);
        assert_eq!(beat.map(|b| (b.pid, b.at)), Some((5, 1000)));
        let later = 1000 + AGENT_EVERY - 1;
        assert!(agent_beat(&home, &shows(fg(7, None)), &task, block(1), later).is_ok());
        assert_eq!(
            read_beat::<AgentBeat>(&path).map(|b| b.pid),
            Some(5),
            "not yet"
        );
        // Another pane: written at once.
        assert!(agent_beat(&home, &shows(fg(7, None)), &task, block(2), later).is_ok());
        assert_eq!(read_beat::<AgentBeat>(&path).map(|b| b.pid), Some(7));
        // Rex refusing is an error, and the record is kept.
        assert!(agent_beat(&home, &Fake(None), &task, block(3), 9000).is_err());
        assert_eq!(read_beat::<AgentBeat>(&path).map(|b| b.pid), Some(7));
    }

    #[test]
    fn a_board_writes_its_own_record() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert!(board_beat(&home, "shop", block(2), "n1".into(), Build::current(), 50).is_ok());
        assert_eq!(board_seen(&home, "shop", &block(2), Some("n1")), Some(50));
        assert_eq!(board_seen(&home, "shop", &block(2), Some("n2")), None);
        assert_eq!(board_seen(&home, "shop", &block(3), Some("n1")), None);
        assert_eq!(board_seen(&home, "cafe", &block(2), Some("n1")), None);
    }

    #[test]
    fn a_board_is_outdated_once_its_binary_is_replaced_or_when_it_names_none() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let exe = tmp.path().join("kitchn");
        fs::write(&exe, "one").unwrap_or_else(|e| unreachable!("{e}"));
        let b = block(2);
        let outdated = |nonce: &str| board_outdated(&home, "shop", Some(&b), Some(nonce));
        assert!(!outdated("n1"), "no record says nothing");
        board_beat(&home, "shop", b.clone(), "n1".into(), Build::at(&exe), 50)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!outdated("n1"));

        fs::write(tmp.path().join("new"), "newer").unwrap_or_else(|e| unreachable!("{e}"));
        fs::rename(tmp.path().join("new"), &exe).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(outdated("n1"));
        assert!(!outdated("n2"), "another launch's record");

        // As a kitchn from before boards named their binary wrote it.
        let path = board_beat_path(&home, "shop", &b).unwrap_or_else(|| unreachable!());
        fs::write(&path, r#"{"block":"block:2","nonce":"n1","pid":6,"at":50}"#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(outdated("n1"));
    }

    #[test]
    fn display_and_alive_name_each_state() {
        let all = [
            (Running::Ours, "running", Some(true)),
            (Running::Idle { exited: false }, "shell only", Some(false)),
            (Running::Idle { exited: true }, "exited", Some(false)),
            (Running::Missing, "missing", Some(false)),
            (Running::Unidentified, "not identified", None),
            (Running::Unknown, "unknown", None),
        ];
        for (r, s, alive) in all {
            assert_eq!(r.to_string(), s);
            assert_eq!(r.alive(), alive);
        }
    }

    #[test]
    fn relaunches_back_off_and_tell_once() {
        let r = Relaunches::default();
        assert!(r.may(0), "the first relaunch is at once");
        let r = r.after_relaunch(1000);
        assert_eq!(r.since, 1000, "the incident starts");
        assert!(!r.may(1000 + FIRST_WAIT - 1));
        assert!(r.may(1000 + FIRST_WAIT));
        let r = r.after_relaunch(1100);
        assert!(!r.may(1100 + 2 * FIRST_WAIT - 1), "the wait doubles");
        assert!(!r.due_telling());
        let r = r.after_relaunch(1300);
        assert_eq!(r.since, 1000, "the same incident");
        assert!(r.due_telling());
        assert_eq!(r.next_in_minutes(), 4);
        let told = Relaunches { told: true, ..r };
        assert!(!told.due_telling(), "said once");
        let many = Relaunches {
            attempts: 40,
            ..Relaunches::default()
        };
        assert_eq!(many.wait(), MAX_WAIT, "capped");
    }

    #[test]
    fn only_ten_minutes_seen_running_without_a_break_clear_the_count() {
        let r = Relaunches::default().after_relaunch(1000);
        // Unknown for nine minutes, then running once: not steady yet.
        let r = r.seen_not_running().seen_running(1000 + 540);
        assert_eq!(r.healthy_since, Some(1540));
        assert_eq!(r.attempts, 1);
        // A break starts it again.
        let broken = r.clone().seen_not_running().seen_running(1540 + STEADY);
        assert_eq!(broken.attempts, 1);
        assert_eq!(r.seen_running(1540 + STEADY), Relaunches::default());
        // No incident: running changes nothing.
        assert_eq!(Relaunches::default().seen_running(5), Relaunches::default());
    }

    #[test]
    fn the_record_round_trips_and_a_damaged_one_is_no_fresh_count() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let r = Relaunches::default().after_relaunch(5);
        assert!(r.save(tmp.path()).is_ok());
        assert_eq!(Relaunches::load(tmp.path()).ok(), Some(r));
        assert!(Relaunches::default().save(tmp.path()).is_ok());
        assert!(!Relaunches::path(tmp.path()).exists());
        assert_eq!(
            Relaunches::load(tmp.path()).ok(),
            Some(Relaunches::default())
        );
        fs::write(Relaunches::path(tmp.path()), "junk").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(Relaunches::load(tmp.path()).is_err());
    }
}
