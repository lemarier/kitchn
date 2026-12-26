//! Keeping each project's sous-chef open: `kitchn souschef ensure --all`
//! finds the sous-chefs that are on and have lost their pane (or their
//! board), and reopens each in its own `kitchn souschef ensure --cause`
//! process, which holds the project's lock, checks again and acts. The
//! watcher runs it every minute and when Rex reports a closed pane.
//!
//! Past [`crate::sous`]'s start cap it stops and asks the owner once, as a
//! question under `<project>-sous`: answering "reopen it" forces one start,
//! "leave it closed" turns the sous-chef off.

use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::{
    Activity, ActivityKind, AskAction, Asking, BlockId, Home, Pick, RexCli, TaskId, record_activity,
};

use crate::sous::{Ensured, Sous, SousMeta};
use crate::util::{now_utc, side_by_side};

/// What found a sous-chef closed, for an automatic reopen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Cause {
    /// News for it arrived (`kitchn souschef tell`) and its pane was gone.
    PaneGone,
    /// Rex reported one of its panes closed.
    RexEvent,
    /// The per-minute sweep found it closed.
    Sweep,
}

/// Who asked for a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// The owner, or a kitchn command run for them (`souschef`, `new`, `on`).
    Owner,
    /// Keep-alive, for this cause: past the cap it raises the notice instead
    /// of failing.
    Auto(Cause),
    /// The owner answered the notice "reopen it": one start past the cap.
    Answer,
    /// The owner said yes to a fresh conversation (`kitchn souschef
    /// refresh`): one start past the cap, without its old session.
    Refresh,
}

impl fmt::Display for Trigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Owner => "the owner",
            Self::Auto(Cause::PaneGone) => "news for it while its pane was gone",
            Self::Auto(Cause::RexEvent) => "Rex reporting its pane closed",
            Self::Auto(Cause::Sweep) => "the keep-alive sweep",
            Self::Answer => "the owner's answer to the keeps-closing notice",
            Self::Refresh => "the owner's yes to a fresh conversation",
        })
    }
}

impl Trigger {
    /// How long it waits for another kitchn working on the same sous-chef:
    /// keep-alive gives way at once (the next sweep looks again); a person,
    /// or news that must be delivered, waits a little.
    fn patience(self) -> Duration {
        match self {
            Self::Auto(Cause::RexEvent | Cause::Sweep) => Duration::ZERO,
            Self::Owner | Self::Answer | Self::Refresh | Self::Auto(Cause::PaneGone) => {
                Duration::from_secs(60)
            }
        }
    }

    /// Whether it also starts or restarts the watcher. A pass over every
    /// project does that itself, once, at its end: a project it stops for
    /// taking too long then never takes a new watcher down with it.
    pub fn brings_the_watcher(self) -> bool {
        match self {
            Self::Auto(Cause::RexEvent | Cause::Sweep) => false,
            Self::Owner | Self::Answer | Self::Refresh | Self::Auto(Cause::PaneGone) => true,
        }
    }
}

/// One project's hold on its sous-chef (`sous/<name>/keep.lock`): an
/// exclusive lock the operating system frees when the holder ends, so two
/// kitchns never open the same sous-chef or board twice.
#[must_use = "the lock is released when this is dropped"]
pub struct SousLock {
    file: fs::File,
}

impl Drop for SousLock {
    fn drop(&mut self) {
        // Unlocked here, not only by closing: a child forked meanwhile by
        // another thread shares this open file, and flock keeps the lock
        // until every copy is closed.
        let _ = self.file.unlock();
    }
}

impl SousLock {
    /// Takes the lock in `dir`, trying for up to `patience`; `None` when
    /// another holder keeps it that long.
    pub fn take(dir: &Path, patience: Duration) -> Result<Option<Self>> {
        kitchn_core::private::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("keep.lock");
        let mut file = kitchn_core::private::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        let until = Instant::now() + patience;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(fs::TryLockError::WouldBlock) => return Ok(None),
                Err(fs::TryLockError::Error(e)) => {
                    return Err(anyhow!("locking {}: {e}", path.display()));
                }
            }
        }
        file.set_len(0)
            .and_then(|()| writeln!(file, "{}", std::process::id()))
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(Some(Self { file }))
    }

    /// [`Self::take`] with the trigger's patience: keep-alive gets `None`
    /// when another holds it; anyone who waited gets an error.
    pub fn for_trigger(dir: &Path, trigger: Trigger) -> Result<Option<Self>> {
        let patience = trigger.patience();
        match Self::take(dir, patience)? {
            Some(lock) => Ok(Some(lock)),
            None if patience.is_zero() => Ok(None),
            None => bail!(
                "another kitchn is starting this sous-chef ({}); try again in a minute",
                dir.display()
            ),
        }
    }
}

/// What keep-alive does for one sous-chef.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// Turned off: left closed.
    Off,
    /// Its pane and its board are there: nothing.
    Open,
    /// Its pane is there, its board is not, or runs a replaced binary: open
    /// the board again. Or its board opened lately: look at its share.
    Board,
    /// Its pane is gone: reopen it.
    Reopen,
    /// Its pane is gone, but it started too often: ask the owner once.
    Notice,
    /// Gone and capped, and the owner was already asked: nothing.
    Asked,
}

impl Keep {
    /// Whether a `souschef ensure --cause` run has something to do.
    pub fn acts(self) -> bool {
        match self {
            Self::Board | Self::Reopen | Self::Notice => true,
            Self::Off | Self::Open | Self::Asked => false,
        }
    }
}

/// Which of a sous-chef's panes Rex still has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panes {
    /// The agent and its board.
    Both,
    /// The agent, without its board.
    AgentOnly,
    /// Not the agent (its board alone does not count).
    Gone,
}

/// Where its starts stand against the cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cap {
    /// Fewer than the cap in the window.
    Under,
    /// At the cap; `asked`: a notice is open.
    Reached { asked: bool },
}

/// What to do for a sous-chef that is on (`on`), given its panes and cap.
pub fn decide(on: bool, panes: Panes, cap: Cap) -> Keep {
    if !on {
        return Keep::Off;
    }
    match (panes, cap) {
        (Panes::Both, _) => Keep::Open,
        (Panes::AgentOnly, _) => Keep::Board,
        (Panes::Gone, Cap::Under) => Keep::Reopen,
        (Panes::Gone, Cap::Reached { asked: false }) => Keep::Notice,
        (Panes::Gone, Cap::Reached { asked: true }) => Keep::Asked,
    }
}

/// Whether `block` is there; a record without one counts as gone. Only a
/// confirmed absence is gone: a Rex failure is an error, never a reopen.
pub fn present(rex: &RexCli, block: Option<&BlockId>) -> Result<bool> {
    match block {
        Some(b) => Ok(rex.pane_exists(b)?),
        None => Ok(false),
    }
}

/// Whether the sous-chef's agent pane is open: not missing, nor idle (its
/// agent exited, or Rex restored only a shell there) ([`crate::board_keep`]).
/// A pane kitchn cannot identify counts as open: it is never replaced on a
/// guess.
pub fn agent_open(rex: &RexCli, home: &Home, block: Option<&BlockId>, name: &str) -> bool {
    !crate::board_keep::agent(rex, home, name, block).agent_down()
}

/// The task id the sous-chef's questions and activity live under.
pub fn task_id(name: &str) -> Result<TaskId> {
    crate::sous::task_id(name)
}

/// The decision for one recorded sous-chef, asking Rex only when it is on.
pub fn look(home: &Home, rex: &RexCli, sous: &Sous<'_>, meta: &SousMeta, now: u64) -> Keep {
    if sous.is_off() {
        return Keep::Off;
    }
    let panes = if !agent_open(rex, home, meta.block.as_ref(), sous.name()) {
        Panes::Gone
    } else if board_needs_work(rex, home, sous, meta, now) {
        Panes::AgentOnly
    } else {
        Panes::Both
    };
    let cap = if sous.capped(now) {
        Cap::Reached {
            asked: open_notice(home, sous.name()).is_some(),
        }
    } else {
        Cap::Under
    };
    decide(true, panes, cap)
}

/// Whether the board needs `souschef ensure`: gone or idle and past its
/// back-off, unidentified past its grace, running a binary an install
/// replaced, with looks at its share left, or with a retry record its
/// reading changes (ensure updates both records under the project's lock).
fn board_needs_work(rex: &RexCli, home: &Home, sous: &Sous<'_>, meta: &SousMeta, now: u64) -> bool {
    use crate::board_keep::{Relaunches, Running};
    // A damaged record is no fresh count: nothing is relaunched on it.
    let Ok(relaunches) = Relaunches::load(&sous.dir()) else {
        return false;
    };
    let state = crate::board_keep::board(
        rex,
        home,
        sous.name(),
        meta.board_block.as_ref(),
        meta.board_nonce.as_deref(),
        now,
    );
    match state {
        Running::Missing | Running::Idle { .. } => relaunches.may(now),
        Running::Ours => {
            crate::board_keep::board_outdated(
                home,
                sous.name(),
                meta.board_block.as_ref(),
                meta.board_nonce.as_deref(),
            ) || meta.share_check.is_some()
                || relaunches.clone().seen_running(now) != relaunches
        }
        Running::Unknown => relaunches.clone().seen_not_running() != relaunches,
        Running::Unidentified => {
            let seen = relaunches.clone().seen_unidentified(now);
            let overdue = crate::board_keep::board_overdue(
                home,
                sous.name(),
                meta.board_block.as_ref(),
                meta.board_nonce.as_deref(),
                &seen,
                now,
            );
            (overdue && relaunches.may(now)) || seen != relaunches
        }
    }
}

/// The recorded sous-chefs, by name, sorted: none when kitchn never started
/// one; an error when their folder cannot be read.
pub(crate) fn recorded(home: &Home) -> Result<Vec<String>> {
    let dir = home.root().join("sous");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(anyhow!("reading {}: {e}", dir.display())),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        if entry.path().join("meta.json").is_file() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).with_context(|| {
                format!("a sous-chef folder that is not UTF-8: {}", path.display())
            })?;
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// A sous-chef's record, read strictly: unlike [`Sous::meta`], an unreadable
/// or malformed one is an error, not "never started".
pub(crate) fn record(sous: &Sous<'_>) -> Result<SousMeta> {
    let path = sous.dir().join("meta.json");
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
}

/// One sous-chef [`scan`] looked at: its name, and its checkout and what to
/// do, or why it could not tell.
pub type Found = (String, Result<(PathBuf, Keep)>);

/// Each recorded sous-chef keep-alive has to act on, with its checkout:
/// all of them, or with `closed` only the one that pane belonged to.
/// Errors are per sous-chef and do not stop the others; an unreadable
/// record is an error even with `closed`, since it may be that pane's.
pub fn scan(home: &Home, rex: &RexCli, closed: Option<&BlockId>, now: u64) -> Result<Vec<Found>> {
    Ok(recorded(home)?
        .into_iter()
        .filter_map(|name| {
            let sous = Sous::new(home, &name);
            let meta = match record(&sous) {
                Ok(meta) => meta,
                Err(e) => return Some((name, Err(e))),
            };
            if let Some(b) = closed
                && meta.block.as_ref() != Some(b)
                && meta.board_block.as_ref() != Some(b)
            {
                return None;
            }
            let keep = Ok((meta.root.clone(), look(home, rex, &sous, &meta, now)));
            Some((name, keep))
        })
        .collect())
}

/// How long one project's `kitchn souschef ensure` may take in a pass: a
/// start waits for Rex to lay out several panes.
const PROJECT_LIMIT: Duration = Duration::from_secs(120);
/// How many projects a pass works on side by side: most of their time is
/// waiting for Rex to lay out a pane, and each is a process and its agent.
const PROJECTS_AT_ONCE: usize = 4;
/// How long all of them may take together.
const PROJECTS_LIMIT: Duration = Duration::from_secs(240);
/// How long telling the sous-chefs what's new may take in a pass.
const NEWS_LIMIT: Duration = Duration::from_secs(60);
/// How long a whole pass may take: the limits above, the watcher's restart
/// and a margin. Whoever waits for `kitchn souschef ensure --all` waits
/// this long.
pub const PASS_LIMIT: Duration = Duration::from_secs(480);

/// When a pass last tried this project, in milliseconds since 1970.
fn tried_file(home: &Home, name: &str) -> PathBuf {
    Sous::new(home, name).dir().join("tried")
}

/// What [`tried_file`] says; 0 when no pass has, or it does not read.
fn last_tried(home: &Home, name: &str) -> u64 {
    fs::read_to_string(tried_file(home, name))
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0)
}

/// Records that a pass tries this project now.
fn note_tried(home: &Home, name: &str) -> Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("reading the clock")?
        .as_millis();
    let file = tried_file(home, name);
    kitchn_core::private::create_dir_all(Sous::new(home, name).dir())
        .and_then(|()| kitchn_core::private::write(&file, now.to_string()))
        .with_context(|| format!("writing {}", file.display()))
}

/// Runs `exe souschef ensure --cause <cause>` for each project, each in its
/// own process (one account and lock each) and for at most `each`, none
/// past `until`, `most` of them at once. Gives what failed: a stuck project
/// is stopped and named, and the next one runs. They are taken in
/// order, the one tried longest ago first, several at once, so projects that
/// use up a pass every time do not keep the others from theirs for long.
fn ensure_each(
    home: &Home,
    projects: &[(String, PathBuf)],
    exe: &str,
    cause: &str,
    most: usize,
    (each, until): (Duration, Instant),
) -> Vec<String> {
    use crate::bounded::Ended;
    let run = |root: &Path| -> std::io::Result<Ended> {
        let mut child = std::process::Command::new(exe)
            .args(["souschef", "ensure", "--cause", cause, "-C"])
            .arg(root)
            .spawn()?;
        crate::bounded::wait(&mut child, until.min(Instant::now() + each))
    };
    let mut order: Vec<_> = projects.iter().collect();
    order.sort_by_cached_key(|(name, _)| last_tried(home, name));
    let failed = side_by_side(&order, most, |(name, root)| {
        if Instant::now() >= until {
            return Some(format!(
                "{name}: skipped, the pass ran out of time; it goes first in the next one, \
                     or run kitchn souschef ensure -C {}",
                root.display()
            ));
        }
        // Before it runs, so that one that never ends counts too.
        if let Err(e) = note_tried(home, name) {
            eprintln!("kitchn: {name}: its place in the next pass: {e:#}");
        }
        match run(root) {
            Ok(Ended::Exited(s)) if s.success() => None,
            Ok(Ended::Exited(s)) => Some(format!("{name}: kitchn souschef ensure exited {s}")),
            Ok(Ended::OutOfTime) => Some(format!(
                "{name}: kitchn souschef ensure did not finish in time and was stopped; \
                     kitchn souschef ensure -C {} tries again",
                root.display()
            )),
            Err(e) => Some(format!("{name}: {e}")),
        }
    });
    failed.into_iter().flatten().collect()
}

/// Tells the open sous-chefs what's new, for at most `limit`: past it the
/// rest is left to a later pass, and this process's end stops it.
fn announce_within(home: &Home, limit: Duration) -> Vec<String> {
    let (done, told) = std::sync::mpsc::channel();
    let home = home.clone();
    std::thread::spawn(move || {
        let failed = crate::changes::announce_built_in(&home, &RexCli::from_env(), false);
        // Nobody listens once the time is up.
        let _ = done.send(failed);
    });
    match told.recv_timeout(limit) {
        Ok(failed) => failed
            .into_iter()
            .map(|e| format!("what's new: {e}"))
            .collect(),
        Err(_) => vec!["what's new: not every sous-chef was told in time".to_owned()],
    }
}

/// `kitchn souschef ensure --all [--closed BLOCK]`: reopens every sous-chef
/// that is on and closed, and re-adds missing boards, each in its own
/// `kitchn souschef ensure --cause` process. Touches no pane when all are open.
pub fn ensure_all(closed: Option<&str>) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let closed = closed.map(BlockId::new).transpose()?;
    let cause = if closed.is_some() {
        Cause::RexEvent
    } else {
        Cause::Sweep
    };
    let cause_arg = match cause {
        Cause::PaneGone => "pane-gone",
        Cause::RexEvent => "rex-event",
        Cause::Sweep => "sweep",
    };
    let mut failed = Vec::new();
    let mut projects = Vec::new();
    for (name, keep) in scan(&home, &rex, closed.as_ref(), crate::sous::unix_now())? {
        match keep {
            Ok((root, k)) if k.acts() => projects.push((name, root)),
            Ok(_) => {}
            Err(e) => failed.push(format!("{name}: {e:#}")),
        }
    }
    failed.extend(ensure_each(
        &home,
        &projects,
        &crate::launch::kitchn_exe(),
        cause_arg,
        PROJECTS_AT_ONCE,
        (PROJECT_LIMIT, Instant::now() + PROJECTS_LIMIT),
    ));
    // An open sous-chef not yet told what's new (its earlier tell failed,
    // or it was busy when the watcher started) is told now.
    if closed.is_none() {
        failed.extend(announce_within(&home, NEWS_LIMIT));
    }
    // Once a sweep, whatever the projects' state: open panes alone do not
    // mean events reach them.
    if let Err(e) = house_watcher(&home, &rex, &crate::launch::kitchn_exe()) {
        failed.push(format!("watcher: {e:#}"));
    }
    if failed.is_empty() {
        Ok(())
    } else {
        bail!("keep-alive: {}", failed.join("; "))
    }
}

/// Starts the house's watcher (`exe watch`, in the background) when it is
/// not running and a sous-chef that is on has its agent open, and restarts
/// a running one whose binary was replaced. `Ok(false)` when none has:
/// there is nothing yet for it to serve.
fn house_watcher(home: &Home, rex: &RexCli, exe: &str) -> Result<bool> {
    if crate::watch::held(home)? {
        crate::watch::start_with(home, exe)?;
        return Ok(true);
    }
    for name in recorded(home)? {
        let sous = Sous::new(home, &name);
        if sous.is_off() {
            continue;
        }
        let Ok(meta) = record(&sous) else { continue };
        if agent_open(rex, home, meta.block.as_ref(), &name) {
            crate::watch::start_with(home, exe)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Records `text` in the sous-chef's activity feed. Never fails the caller:
/// the feed is a record, not a step.
pub fn note(home: &Home, name: &str, kind: ActivityKind, text: &str) {
    let done = task_id(name).and_then(|id| {
        kitchn_core::private::create_dir_all(home.task_dir(&id))?;
        Ok(record_activity(
            home,
            &id,
            &Activity::new(&now_utc(), kind, text),
        )?)
    });
    if let Err(e) = done {
        eprintln!("kitchn: activity of the {name} sous-chef: {e:#}");
    }
}

const REOPEN: &str = "reopen it";
const LEAVE: &str = "leave it closed";

/// The notice's first words, which with its two answers and its action
/// make it known in the question record itself.
fn notice_start(name: &str) -> String {
    format!("sous-chef for {name} keeps closing;")
}

/// Whether `q` is the keeps-closing notice about `name`.
fn is_notice(q: &kitchn_core::Question, name: &str) -> bool {
    q.action == Some(AskAction::Restart)
        && q.options.iter().map(String::as_str).eq([REOPEN, LEAVE])
        && q.text.starts_with(&notice_start(name))
}

/// The keeps-closing notice still waiting for the owner, by its number
/// (the latest, should there be more than one).
pub fn open_notice(home: &Home, name: &str) -> Option<u32> {
    let id = task_id(name).ok()?;
    kitchn_core::questions(home, &id)
        .iter()
        .filter(|q| q.is_open() && is_notice(q, name))
        .map(|q| q.n)
        .max()
}

/// The notice an answer is for: question `only` when that is the open
/// notice, or with no number the open notice when it is the only open
/// question (with others open, an unnumbered answer is not the notice's).
pub fn notice_answered(home: &Home, name: &str, only: Option<u32>) -> Option<u32> {
    let n = open_notice(home, name)?;
    if let Some(o) = only {
        return (o == n).then_some(n);
    }
    let id = task_id(name).ok()?;
    let open = kitchn_core::questions(home, &id)
        .iter()
        .filter(|q| q.is_open())
        .count();
    (open == 1).then_some(n)
}

/// Which of the sous-chef `name`'s questions an answer that is not the
/// keeps-closing notice's takes: question `only`, or with no number the
/// one open question but the notice, which stays open for its own numbered
/// answer (answering it here would apply no decision). Read it under the
/// house lock that claims the answer.
pub fn pick_others(home: &Home, name: &str, only: Option<u32>) -> Pick {
    match only {
        Some(n) => Pick::One(n),
        None => Pick::Sole {
            except: open_notice(home, name),
        },
    }
}

/// Asks the owner, once while it stays open, what to do with a sous-chef
/// that keeps closing. `None` when one is already open.
pub fn raise_notice(home: &Home, name: &str) -> Result<Option<u32>> {
    if open_notice(home, name).is_some() {
        return Ok(None);
    }
    let text = format!(
        "{} reopen with kitchn souschef ensure --force \
         (it started {} times in 10 minutes, so kitchn stopped reopening it)",
        notice_start(name),
        crate::sous::MAX_STARTS
    );
    let options = [REOPEN.to_owned(), LEAVE.to_owned()];
    let q = kitchn_core::record_question(
        home,
        &task_id(name)?,
        Asking {
            text: &text,
            options: &options,
            recommended: Some(1),
            action: Some(AskAction::Restart),
            about: None,
            incident: None,
            why: None,
            notes: &[],
        },
        &now_utc(),
    )?;
    note(
        home,
        name,
        ActivityKind::Guard,
        &format!(
            "keeps closing: not reopened past the cap; asked the owner (Q{})",
            q.n
        ),
    );
    Ok(Some(q.n))
}

/// The owner's choice on the notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// One forced start.
    Reopen,
    /// Turn it off.
    Leave,
}

impl std::str::FromStr for Choice {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_lowercase().as_str() {
            REOPEN => Ok(Self::Reopen),
            LEAVE => Ok(Self::Leave),
            other => bail!("answer \"{REOPEN}\" or \"{LEAVE}\", not \"{other}\""),
        }
    }
}

/// Acts on the owner's answer to notice `n` of the sous-chef in `root`,
/// then records the answer.
pub fn answer_notice(
    home: &Home,
    name: &str,
    root: &Path,
    n: u32,
    text: &str,
    by: &str,
) -> Result<()> {
    let choice = text.parse::<Choice>()?;
    let id = task_id(name)?;
    // Claimed first, so a second answer to the notice is refused once this
    // one is applied; marked applied only once its action is done, so an
    // answer whose action failed is applied again by a retry (closing what
    // is still open, or starting what did not start).
    {
        let held = home.lock()?;
        kitchn_core::claim_answer(home, &held, &id, Pick::One(n), text, by, &now_utc())?;
    }
    match choice {
        Choice::Reopen => crate::sous::ensure_by(root, None, true, Trigger::Answer).map(drop),
        Choice::Leave => crate::sous::switch(root, false),
    }
    .with_context(|| format!("Q{n} is not applied yet: answer it again to finish"))?;
    let held = home.lock()?;
    kitchn_core::answer_delivered(home, &held, &id, &[n])?;
    println!("answered the sous-chef Q{n}");
    Ok(())
}

/// What a start did, for the activity feed.
pub fn started_note(trigger: Trigger, ensured: Ensured) -> Option<String> {
    let how = match ensured {
        Ensured::Resumed => "reopened, resuming its session",
        Ensured::Fresh => "started fresh with its brief",
        Ensured::FreshNoSession => "started fresh with its brief: its session could not be resumed",
        Ensured::BoardAdded => "its board was re-added",
        Ensured::BoardRestarted => "its board was restarted on the installed kitchn",
        Ensured::Off | Ensured::Open | Ensured::Busy | Ensured::Waiting | Ensured::Capped => {
            return None;
        }
    };
    Some(format!("{how} (by {trigger})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPS: [Cap; 3] = [
        Cap::Under,
        Cap::Reached { asked: false },
        Cap::Reached { asked: true },
    ];

    /// Two projects, and a kitchn that never finishes the first and logs
    /// the second.
    fn stuck_then_fine(dir: &Path) -> (Vec<(String, PathBuf)>, String) {
        let exe = dir.join("kitchn");
        crate::test_exe::write(
            &exe,
            &format!(
                "#!/bin/sh\ncase \"$*\" in *stuck) while :; do sleep 1; done ;; esac\necho \"$*\" >> '{}'\n",
                dir.join("ran").display()
            ),
        );
        let projects = ["stuck", "fine"].map(|n| (n.to_owned(), dir.join(n)));
        (projects.into(), exe.display().to_string())
    }

    #[test]
    fn a_stuck_project_is_named_and_the_next_one_still_runs() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (projects, exe) = stuck_then_fine(tmp.path());
        let until = Instant::now() + Duration::from_secs(60);
        let home = Home::new(tmp.path().join("home"));
        // Long enough for the second to run on a busy machine.
        let each = Duration::from_secs(5);
        let failed = ensure_each(
            &home,
            &projects,
            &exe,
            "sweep",
            PROJECTS_AT_ONCE,
            (each, until),
        );
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(
            failed[0].starts_with("stuck: ") && failed[0].contains("did not finish in time"),
            "{failed:?}"
        );
        assert!(
            last_tried(&home, "stuck") > 0,
            "its turn counts all the same"
        );
        let ran = fs::read_to_string(tmp.path().join("ran")).unwrap_or_default();
        assert_eq!(
            ran.trim(),
            format!(
                "souschef ensure --cause sweep -C {}",
                tmp.path().join("fine").display()
            )
        );
    }

    #[test]
    fn projects_are_worked_on_side_by_side() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let exe = tmp.path().join("kitchn");
        // Each ends only once the other has started.
        crate::test_exe::write(
            &exe,
            "#!/bin/sh\n: > \"$6.started\"\nuntil [ -e \"${6%/*}/a.started\" ] && [ -e \"${6%/*}/b.started\" ]; do sleep 0.05; done\n",
        );
        let projects = ["a", "b"].map(|n| (n.to_owned(), tmp.path().join(n)));
        let limits = (PROJECT_LIMIT, Instant::now() + Duration::from_secs(60));
        let exe = exe.display().to_string();
        let failed = ensure_each(&home, &projects, &exe, "sweep", 2, limits);
        assert_eq!(failed, [] as [String; 0]);
    }

    #[test]
    fn a_pass_out_of_time_names_the_projects_it_skips() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (projects, exe) = stuck_then_fine(tmp.path());
        let home = Home::new(tmp.path().join("home"));
        let now = Instant::now();
        let failed = ensure_each(
            &home,
            &projects,
            &exe,
            "sweep",
            PROJECTS_AT_ONCE,
            (PROJECT_LIMIT, now),
        );
        assert_eq!(failed.len(), 2, "{failed:?}");
        assert!(failed.iter().all(|f| f.contains("skipped")), "{failed:?}");
        assert!(!tmp.path().join("ran").exists(), "nothing ran");
    }

    #[test]
    fn the_project_tried_longest_ago_goes_first() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let exe = tmp.path().join("kitchn");
        crate::test_exe::write(
            &exe,
            &format!(
                "#!/bin/sh\nbasename \"$6\" >> '{}'\n",
                tmp.path().join("ran").display()
            ),
        );
        let projects = ["a", "b", "c", "d"].map(|n| (n.to_owned(), tmp.path().join(n)));
        let pass = |until| {
            let exe = exe.display().to_string();
            // One at a time, so that the order they ran in is on record.
            ensure_each(&home, &projects, &exe, "sweep", 1, (PROJECT_LIMIT, until))
        };
        // A pass that reached a and b only, which come first by name.
        for name in ["a", "b"] {
            assert!(note_tried(&home, name).is_ok());
        }
        // One out of time tries nobody, so nobody loses their turn by it.
        assert_eq!(pass(Instant::now()).len(), 4);
        assert_eq!(last_tried(&home, "c"), 0);

        assert_eq!(pass(Instant::now() + PROJECTS_LIMIT), [] as [String; 0]);
        let ran = fs::read_to_string(tmp.path().join("ran")).unwrap_or_default();
        assert_eq!(ran.lines().collect::<Vec<_>>(), ["c", "d", "a", "b"]);
    }

    /// A house with an open `eu` sous-chef in `block:1`, watch.pid naming
    /// `pid`, and a fake `rex` where block:1 is there and tabs open.
    fn house_with_open_sous(dir: &Path, pid: &str) -> (Home, RexCli) {
        let home = Home::new(dir.join("home"));
        let sous = Sous::new(&home, "eu");
        sous.save(&SousMeta {
            name: "eu".into(),
            root: dir.join("eu"),
            block: BlockId::new("block:1").ok(),
            board_block: BlockId::new("block:2").ok(),
            ..SousMeta::default()
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(home.root().join("watch.pid"), pid).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(
            dir,
            "  'block inspect'*) exit 0 ;;\n  'block ls'*) echo '{\"blocks\":[]}'; exit 0 ;;\n  'window new'*) echo '{\"window_id\":\"window:9\",\"block_ids\":[\"block:9\"]}'; exit 0 ;;",
        );
        (home, rex)
    }

    #[test]
    fn a_sweep_with_every_pane_open_starts_a_dead_watcher() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house_with_open_sous(tmp.path(), "999999999");
        let exe = crate::watch::test_kitchn::stand_in(tmp.path());
        assert!(matches!(house_watcher(&home, &rex, &exe), Ok(true)));
        let started = crate::watch::test_kitchn::starts(tmp.path(), 1);
        assert_eq!(started.len(), 1, "{started:?}");
        let calls = crate::test_rex::calls(tmp.path());
        assert!(!calls.contains("window new"), "no tab: {calls}");
    }

    #[test]
    fn a_sweep_leaves_a_running_watcher_alone() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house_with_open_sous(tmp.path(), "999999999");
        let _watcher =
            crate::watch::test_kitchn::live_watcher(&home, &crate::test_rex::installed(&home));
        let exe = crate::watch::test_kitchn::stand_in(tmp.path());
        assert!(matches!(house_watcher(&home, &rex, &exe), Ok(true)));
        assert_eq!(crate::test_rex::calls(tmp.path()), "");
        assert_eq!(
            crate::watch::test_kitchn::starts(tmp.path(), 0),
            [] as [String; 0]
        );
    }

    #[test]
    fn with_no_open_sous_chef_there_is_nowhere_to_start_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house_with_open_sous(tmp.path(), "999999999");
        let gone = crate::test_rex::script(
            tmp.path(),
            "  'block inspect'*|*process) echo 'no such block' >&2; exit 3 ;;",
        );
        let exe = crate::watch::test_kitchn::stand_in(tmp.path());
        assert!(matches!(house_watcher(&home, &gone, &exe), Ok(false)));
        assert!(
            crate::watch::test_kitchn::starts(tmp.path(), 0).is_empty(),
            "a watcher started with no sous-chef open"
        );
    }

    #[test]
    fn off_stays_closed_whatever_else_holds() {
        for panes in [Panes::Both, Panes::AgentOnly, Panes::Gone] {
            for cap in CAPS {
                assert_eq!(decide(false, panes, cap), Keep::Off);
            }
        }
        assert!(!Keep::Off.acts());
    }

    #[test]
    fn an_open_sous_chef_and_board_need_nothing() {
        for cap in CAPS {
            assert_eq!(decide(true, Panes::Both, cap), Keep::Open);
        }
        assert!(!Keep::Open.acts());
    }

    #[test]
    fn a_missing_board_is_re_added_even_at_the_cap() {
        for cap in CAPS {
            assert_eq!(decide(true, Panes::AgentOnly, cap), Keep::Board);
        }
        assert!(Keep::Board.acts());
    }

    #[test]
    fn a_gone_pane_reopens_until_the_cap_then_asks_once() {
        assert_eq!(decide(true, Panes::Gone, Cap::Under), Keep::Reopen);
        assert_eq!(
            decide(true, Panes::Gone, Cap::Reached { asked: false }),
            Keep::Notice
        );
        assert_eq!(
            decide(true, Panes::Gone, Cap::Reached { asked: true }),
            Keep::Asked
        );
        assert!(Keep::Reopen.acts() && Keep::Notice.acts() && !Keep::Asked.acts());
    }

    /// A home with the sous-chef `eu` recorded at panes `block:1` (agent)
    /// and `block:2` (board).
    fn recorded_home(tmp: &Path) -> Home {
        let home = Home::new(tmp.join("home"));
        let sous = Sous::new(&home, "eu");
        sous.save(&SousMeta {
            name: "eu".into(),
            root: "/r/eu".into(),
            block: BlockId::new("block:1").ok(),
            board_block: BlockId::new("block:2").ok(),
            board_nonce: Some("n1".into()),
            ..SousMeta::default()
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        home
    }

    fn scanned(home: &Home, rex: &RexCli, closed: Option<&BlockId>) -> Vec<Found> {
        scan(home, rex, closed, 10_000).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn opening_calls(calls: &str) -> Vec<&str> {
        calls
            .lines()
            .filter(|l| !l.starts_with("block inspect") && !l.ends_with(" process"))
            .collect()
    }

    #[test]
    fn all_open_asks_rex_only_what_runs_in_each_pane() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let rex = panes_running(tmp.path(), CLAUDE, KITCHN);
        let found = scanned(&home, &rex, None);
        assert!(matches!(found.as_slice(), [(n, Ok((_, Keep::Open)))] if n == "eu"));
        let calls = crate::test_rex::calls(tmp.path());
        assert_eq!(calls.lines().count(), 2, "agent and board: {calls}");
        assert!(opening_calls(&calls).is_empty(), "{calls}");
    }

    /// `rex block call process` answers.
    const CLAUDE: &str =
        r#"{"child":{"pid":5,"name":"claude"},"foreground":{"pid":5,"name":"claude"}}"#;
    const KITCHN: &str =
        r#"{"child":{"pid":6,"name":"kitchn"},"foreground":{"pid":6,"name":"kitchn"}}"#;
    const RESTORED: &str =
        r#"{"child":{"pid":7,"name":"login"},"foreground":{"pid":8,"name":"zsh","argv0":"-zsh"}}"#;

    /// A Rex where the agent (block:1) and the board (block:2) run these,
    /// pids 5 and 6 being eu's agent and board by their own records (the
    /// board's written at the sweep's time).
    fn panes_running(dir: &Path, agent: &str, board: &str) -> RexCli {
        let home = Home::new(dir.join("home"));
        crate::test_rex::agent_said(&home, "eu", "block:1");
        crate::test_rex::board_said(&home, "eu", "block:2", "n1", 6, 10_000);
        crate::test_rex::script(
            dir,
            &format!(
                "  *block:1*process) echo '{agent}'; exit 0 ;;\n  *block:2*process) echo '{board}'; exit 0 ;;\n  'block inspect'*) exit 0 ;;"
            ),
        )
    }

    #[test]
    fn a_board_pane_restored_as_a_shell_needs_work_until_its_back_off() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let rex = panes_running(tmp.path(), CLAUDE, RESTORED);
        let found = scanned(&home, &rex, None);
        assert!(
            matches!(found.as_slice(), [(_, Ok((_, Keep::Board)))]),
            "{found:?}"
        );
        // Just relaunched: the next try waits.
        let sous = Sous::new(&home, "eu");
        crate::board_keep::Relaunches::default()
            .after_relaunch(10_000)
            .save(&sous.dir())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let found = scanned(&home, &rex, None);
        assert!(
            matches!(found.as_slice(), [(_, Ok((_, Keep::Open)))]),
            "{found:?}"
        );
    }

    /// Records, as opening it does, that the pane `id` is on `server`.
    fn on_server(home: &Home, id: &str, server: &str) {
        let dir = home.root().join("pane-servers");
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join(id), server).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_house_on_two_servers_asks_each_agent_of_its_own() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        // Alive on the other server (1), closed there (2), alive on this
        // one (3), closed here (4), on a server that is stopped (5), and
        // recorded nowhere, so perhaps alive on another (6).
        for (project, block) in [("eu", "block:1"), ("us", "block:3")] {
            crate::test_rex::agent_said(&home, project, block);
        }
        for (id, server) in [
            ("1", "unix:///other"),
            ("2", "unix:///other"),
            ("3", "unix:///mine"),
            ("4", "unix:///mine"),
            ("5", "unix:///stopped"),
        ] {
            on_server(&home, id, server);
        }
        let rex = crate::test_rex::script(
            tmp.path(),
            &format!(
                "  '-S unix:///other '*block:1*process) echo '{CLAUDE}'; exit 0 ;;\n  \
                 '-S unix:///stopped '*) exit 4 ;;\n  \
                 'block call'*block:3*process) echo '{CLAUDE}'; exit 0 ;;\n  *) exit 3 ;;"
            ),
        )
        .in_house(&home, Some("unix:///mine"));
        for (project, id, open) in [
            ("eu", "block:1", true),
            ("eu", "block:2", false),
            ("us", "block:3", true),
            ("us", "block:4", false),
            ("us", "block:5", true),
            ("us", "block:6", true),
        ] {
            let block = BlockId::new(id).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(agent_open(&rex, &home, Some(&block), project), open, "{id}");
        }
        assert!(!agent_open(&rex, &home, None, "eu"), "no pane recorded");
    }

    #[test]
    fn an_agent_rex_confirms_exited_is_reopened() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let exited = r#"{"foreground":null,"last_exit":{"exit_code":0}}"#;
        let rex = panes_running(tmp.path(), exited, KITCHN);
        let found = scanned(&home, &rex, None);
        assert!(
            matches!(found.as_slice(), [(_, Ok((_, Keep::Reopen)))]),
            "{found:?}"
        );
        // Some other program in its pane is not ours to replace.
        let rex = panes_running(
            tmp.path(),
            r#"{"foreground":{"pid":9,"name":"vim"}}"#,
            KITCHN,
        );
        let found = scanned(&home, &rex, None);
        assert!(
            matches!(found.as_slice(), [(_, Ok((_, Keep::Open)))]),
            "{found:?}"
        );
    }

    #[test]
    fn a_healthy_sweep_records_and_then_clears_a_steady_boards_count() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let rex = panes_running(tmp.path(), CLAUDE, KITCHN);
        let dir = Sous::new(&home, "eu").dir();
        let record = |healthy_since: Option<u64>| {
            crate::board_keep::Relaunches {
                healthy_since,
                ..crate::board_keep::Relaunches::default().after_relaunch(0)
            }
            .save(&dir)
            .unwrap_or_else(|e| unreachable!("{e}"));
        };
        let keep = |home: &Home| match scanned(home, &rex, None).as_slice() {
            [(_, Ok((_, keep)))] => *keep,
            other => unreachable!("{other:?}"),
        };
        // First seen running: ensure records since when.
        record(None);
        assert_eq!(keep(&home), Keep::Board);
        // Running for less than ten minutes without a break: nothing to do.
        record(Some(10_000 - 1));
        assert_eq!(keep(&home), Keep::Open);
        // Ten minutes: ensure clears it.
        record(Some(10_000 - 600));
        assert_eq!(keep(&home), Keep::Board);
    }

    #[test]
    fn a_board_that_never_identifies_itself_gets_a_new_one_after_its_grace() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let rex = panes_running(
            tmp.path(),
            CLAUDE,
            r#"{"foreground":{"pid":9,"name":"vim"}}"#,
        );
        let keep = |home: &Home| match scanned(home, &rex, None).as_slice() {
            [(_, Ok((_, keep)))] => *keep,
            other => unreachable!("{other:?}"),
        };
        let dir = Sous::new(&home, "eu").dir();
        let first_seen = |at: u64| {
            crate::board_keep::Relaunches::default()
                .seen_unidentified(at)
                .save(&dir)
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        // Not seen so yet: ensure records the first sighting.
        crate::test_rex::board_said(&home, "eu", "block:2", "n1", 6, 0);
        assert_eq!(keep(&home), Keep::Board);
        // Seen long ago, but its board said so a moment ago: within grace.
        first_seen(0);
        crate::test_rex::board_said(&home, "eu", "block:2", "n1", 6, 10_000 - 10);
        assert_eq!(keep(&home), Keep::Open);
        // First seen a moment ago, never said anything since: within grace.
        first_seen(10_000 - 10);
        crate::test_rex::board_said(&home, "eu", "block:2", "n1", 6, 0);
        assert_eq!(keep(&home), Keep::Open);
        // Silent for the grace since: a new board.
        first_seen(10_000 - crate::board_keep::GRACE);
        assert_eq!(keep(&home), Keep::Board);
        // A damaged retry record: nothing is relaunched on it.
        fs::write(
            Sous::new(&home, "eu").dir().join("board-relaunch.json"),
            "junk",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(keep(&home), Keep::Open);
    }

    #[test]
    fn panes_rex_cannot_describe_are_left_alone() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let rex = panes_running(tmp.path(), "{}", "{}");
        // Its first sighting is recorded (that is all ensure does with it).
        crate::board_keep::Relaunches::default()
            .seen_unidentified(10_000)
            .save(&Sous::new(&home, "eu").dir())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let found = scanned(&home, &rex, None);
        assert!(
            matches!(found.as_slice(), [(_, Ok((_, Keep::Open)))]),
            "{found:?}"
        );
    }

    #[test]
    fn an_agent_pane_restored_as_a_shell_is_reopened() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let rex = panes_running(tmp.path(), RESTORED, KITCHN);
        let found = scanned(&home, &rex, None);
        assert!(
            matches!(found.as_slice(), [(_, Ok((_, Keep::Reopen)))]),
            "{found:?}"
        );
    }

    /// What Rex shows once it resumed the agent after a restart: the agent
    /// as a job of the login shell, with a new pid (as seen on a scratch Rex
    /// server).
    const RESUMED: &str = r#"{"last_exit":null,"child":{"pid":7,"name":"login","path":"/usr/bin/login"},"foreground":{"pid":9,"name":"claude","path":"/u/.local/bin/claude","argv0":"/u/.local/bin/claude"},"ancestors":[{"pid":8,"name":"zsh","argv0":"-zsh"},{"pid":7,"name":"login"}]}"#;

    #[test]
    fn an_agent_rex_resumed_is_not_launched_again_and_its_board_is_re_added() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        // Rex resumed the agent (pid 9, not the 5 its last beat names) and
        // restored the board's pane as a shell.
        let rex = panes_running(tmp.path(), RESUMED, RESTORED);
        let found = scanned(&home, &rex, None);
        assert!(
            matches!(found.as_slice(), [(_, Ok((_, Keep::Board)))]),
            "the agent is left alone, only the board comes back: {found:?}"
        );
        let block = BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            crate::board_keep::agent(&rex, &home, "eu", Some(&block)),
            crate::board_keep::Running::Unidentified
        );
        // Its first hook says it is the sous-chef again.
        let beat = serde_json::json!({ "block": "block:1", "task": "eu-sous", "pid": 9, "at": 0 });
        fs::write(home.root().join("beats/eu-sous.json"), beat.to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            crate::board_keep::agent(&rex, &home, "eu", Some(&block)),
            crate::board_keep::Running::Ours
        );
        assert_eq!(
            opening_calls(&crate::test_rex::calls(tmp.path())),
            [] as [&str; 0]
        );
    }

    #[test]
    fn a_gone_pane_is_reopened_and_a_gone_board_re_added() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let gone = crate::test_rex::script(tmp.path(), "  'block inspect'*|*process) exit 3 ;;");
        let found = scanned(&home, &gone, None);
        assert!(
            matches!(found.as_slice(), [(_, Ok((r, Keep::Reopen)))] if r == Path::new("/r/eu"))
        );
        crate::test_rex::agent_said(&home, "eu", "block:1");
        let board_gone = crate::test_rex::script(
            tmp.path(),
            &format!(
                "  *block:1*process) echo '{CLAUDE}'; exit 0 ;;\n  *block:1) exit 0 ;;\n  *block:2*) exit 3 ;;"
            ),
        );
        let found = scanned(&home, &board_gone, None);
        assert!(matches!(found.as_slice(), [(_, Ok((_, Keep::Board)))]));
    }

    #[test]
    fn a_rex_failure_is_no_verdict_and_nothing_is_reopened() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let down = crate::test_rex::script(tmp.path(), "  *) exit 4 ;;");
        let found = scanned(&home, &down, None);
        assert!(
            matches!(found.as_slice(), [(_, Ok((_, Keep::Open)))]),
            "{found:?}"
        );
        assert_eq!(
            opening_calls(&crate::test_rex::calls(tmp.path())),
            [] as [&str; 0]
        );
    }

    #[test]
    fn an_off_sous_chef_is_not_even_looked_at() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        fs::write(Sous::new(&home, "eu").dir().join("off"), "")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 3 ;;");
        for _ in 0..3 {
            let found = scanned(&home, &rex, None);
            assert!(matches!(found.as_slice(), [(_, Ok((_, Keep::Off)))]));
        }
        assert_eq!(crate::test_rex::calls(tmp.path()), "");
    }

    #[test]
    fn a_closed_pane_that_is_no_sous_chefs_is_ignored() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 3 ;;");
        let other = BlockId::new("block:9").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(scanned(&home, &rex, Some(&other)).is_empty());
        assert_eq!(crate::test_rex::calls(tmp.path()), "");
        let board = BlockId::new("block:2").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            scanned(&home, &rex, Some(&board)).as_slice(),
            [(_, Ok((_, Keep::Reopen)))]
        ));
    }

    #[test]
    fn the_cap_turns_a_reopen_into_one_notice() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let sous = Sous::new(&home, "eu");
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 3 ;;");
        for t in [1_000, 1_100, 1_200] {
            sous.note_start(t, false)
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let keep = |now| {
            scan(&home, &rex, None, now)
                .ok()
                .and_then(|mut f| f.pop())
                .and_then(|(_, k)| k.ok())
        };
        assert_eq!(keep(1_300).map(|(_, k)| k), Some(Keep::Notice));
        let first = raise_notice(&home, "eu").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(first.is_some());
        assert_eq!(keep(1_300).map(|(_, k)| k), Some(Keep::Asked));
        assert_eq!(
            raise_notice(&home, "eu").unwrap_or_else(|e| unreachable!("{e}")),
            None,
            "one open notice per project"
        );
        let id = task_id("eu").unwrap_or_else(|e| unreachable!("{e}"));
        let qs = kitchn_core::questions(&home, &id);
        assert_eq!(qs.len(), 1);
        assert_eq!(
            qs.first().map(|q| q.options.clone()),
            Some(vec![REOPEN.to_owned(), LEAVE.to_owned()])
        );
        assert!(qs.first().is_some_and(|q| q.text.starts_with(
            "sous-chef for eu keeps closing; reopen with kitchn souschef ensure --force"
        )));
        assert_eq!(
            keep(1_200 + crate::sous::START_WINDOW).map(|(_, k)| k),
            Some(Keep::Reopen),
            "the window passed"
        );
    }

    #[test]
    fn an_answered_notice_lets_the_next_one_be_raised() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let n = raise_notice(&home, "eu")
            .unwrap_or_else(|e| unreachable!("{e}"))
            .unwrap_or_else(|| unreachable!("raised"));
        let id = task_id("eu").unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::answer_open_questions(&home, &id, Pick::One(n), LEAVE, "owner", "t")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(open_notice(&home, "eu"), None);
        let again = raise_notice(&home, "eu").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(again, Some(n + 1));
    }

    #[test]
    fn an_unnumbered_answer_is_the_notices_only_when_nothing_else_is_open() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        assert_eq!(notice_answered(&home, "eu", None), None, "no notice");
        let n = raise_notice(&home, "eu")
            .unwrap_or_else(|e| unreachable!("{e}"))
            .unwrap_or_else(|| unreachable!("raised"));
        assert_eq!(notice_answered(&home, "eu", None), Some(n));
        assert_eq!(notice_answered(&home, "eu", Some(n)), Some(n));
        assert_eq!(notice_answered(&home, "eu", Some(n + 7)), None);
        let id = task_id("eu").unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::record_question(&home, &id, Asking::text("which issue next?"), "t")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(notice_answered(&home, "eu", None), None, "ambiguous");
        assert_eq!(notice_answered(&home, "eu", Some(n)), Some(n));
    }

    #[test]
    fn an_unnumbered_answer_with_others_open_leaves_the_notice_open() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let id = task_id("eu").unwrap_or_else(|e| unreachable!("{e}"));
        let n = raise_notice(&home, "eu")
            .unwrap_or_else(|e| unreachable!("{e}"))
            .unwrap_or_else(|| unreachable!("raised"));
        let other = kitchn_core::record_question(&home, &id, Asking::text("which issue?"), "t")
            .map_or_else(|e| unreachable!("{e}"), |q| q.n);
        let answer_others = |only, text: &str, now: &str| {
            let pick = pick_others(&home, "eu", only);
            kitchn_core::answer_open_questions(&home, &id, pick, text, "owner", now)
        };
        let answered = answer_others(None, "i12", "t2").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(answered, vec![other]);
        assert_eq!(open_notice(&home, "eu"), Some(n), "the notice still waits");
        // Nothing else open: an unnumbered answer answers nothing here.
        let again = answer_others(None, "x", "t3");
        assert!(matches!(again, Err(kitchn_core::Error::NothingOpen { .. })));
        assert_eq!(open_notice(&home, "eu"), Some(n));
        // A numbered answer to another question still answers it.
        let third = kitchn_core::record_question(&home, &id, Asking::text("merge?"), "t")
            .map_or_else(|e| unreachable!("{e}"), |q| q.n);
        let numbered =
            answer_others(Some(third), "yes", "t4").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(numbered, vec![third]);
        let twice = answer_others(Some(third), "yes", "t5");
        assert!(matches!(
            twice,
            Err(kitchn_core::Error::AlreadyAnswered { n, .. }) if n == third
        ));
    }

    #[test]
    fn a_question_that_only_looks_like_the_notice_is_not_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = recorded_home(tmp.path());
        let id = task_id("eu").unwrap_or_else(|e| unreachable!("{e}"));
        let options = [REOPEN.to_owned(), LEAVE.to_owned()];
        kitchn_core::record_question(
            &home,
            &id,
            Asking {
                text: "restart the cook?",
                options: &options,
                recommended: None,
                action: Some(AskAction::Restart),
                about: None,
                incident: None,
                why: None,
                notes: &[],
            },
            "t",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(open_notice(&home, "eu"), None);
    }

    #[test]
    fn an_unreadable_house_or_record_is_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 0 ;;");
        let empty = Home::new(tmp.path().join("never"));
        assert!(
            scan(&empty, &rex, None, 1).is_ok_and(|f| f.is_empty()),
            "no house yet"
        );
        fs::create_dir_all(tmp.path().join("h")).unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("h"));
        fs::write(home.root().join("sous"), "not a folder").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(scan(&home, &rex, None, 1).is_err(), "sous is a file");
        let home = recorded_home(&tmp.path().join("bad"));
        fs::write(Sous::new(&home, "eu").dir().join("meta.json"), "{")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            scan(&home, &rex, None, 1).ok().as_deref(),
            Some([(_, Err(_))])
        ));
    }

    #[test]
    fn the_notice_takes_only_its_two_answers() {
        assert_eq!(" Reopen it ".parse::<Choice>().ok(), Some(Choice::Reopen));
        assert_eq!(
            "leave it closed".parse::<Choice>().ok(),
            Some(Choice::Leave)
        );
        assert!("maybe".parse::<Choice>().is_err());
        assert!("".parse::<Choice>().is_err());
    }

    #[test]
    fn a_held_lock_turns_keep_alive_away_and_frees_on_drop() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let held =
            SousLock::take(tmp.path(), Duration::ZERO).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(held.is_some());
        let second = SousLock::for_trigger(tmp.path(), Trigger::Auto(Cause::Sweep))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(second.is_none(), "the sweep gives way");
        drop(held);
        let third =
            SousLock::take(tmp.path(), Duration::ZERO).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(third.is_some());
    }

    #[test]
    fn each_start_is_noted_with_its_cause() {
        assert_eq!(
            started_note(Trigger::Auto(Cause::Sweep), Ensured::Resumed).as_deref(),
            Some("reopened, resuming its session (by the keep-alive sweep)")
        );
        assert_eq!(
            started_note(Trigger::Auto(Cause::RexEvent), Ensured::FreshNoSession).as_deref(),
            Some(
                "started fresh with its brief: its session could not be resumed (by Rex reporting its pane closed)"
            )
        );
        assert_eq!(started_note(Trigger::Owner, Ensured::Open), None);
    }
}
