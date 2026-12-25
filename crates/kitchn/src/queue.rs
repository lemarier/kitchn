//! Admission: `kitchn cook`, `inspect`, `expedite`, `fix` and `recover`
//! start an agent only when the house has room (fewer agents at work than
//! the settings' `maxActiveAgents`, the load under `loadThresholdPercent`,
//! memory not critical). Otherwise the command is queued, "waiting for
//! room", in `<home>/queue/<id>.json`, and the watcher's minute
//! (`kitchn load --confirm`) runs it once there is room, oldest first. A
//! cook's `--from` file is read as it is queued and its text kept in the
//! entry: the file may change or go before the cook starts. A paused cook
//! keeps its slot and resumes before anything here starts, and nothing
//! starts in the minutes after a pause for load ([`crate::pause`]).
//!
//! Every start, the queue's and a command's own, reserves its slot under
//! one lock: the count, the decision and an entry marked starting with the
//! process that starts it. The entry holds the slot until that process
//! ends, then settles from what it left (the task it started, its exit).
//!
//! The owner and the sous-chef jump the queue with `--now`; a worker
//! cannot ([`crate::caller`]). A worker's inspection of its own task runs
//! on the worker's slot: the worker waits on it, so it never waits behind
//! the queue. With no reading of the load, nothing starts but by `--now`.
//!
//! `kitchn cancel` drops what still waits. A `kitchn fix` whose cook is idle
//! at its prompt is not queued: that cook gets the round ([`Admit::Hand`]),
//! unless pauses hold every start ([`crate::pause::hold`]).

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{Config, Home, Rex, RexCli, Role, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::caller::Caller;
use crate::load::{Full, Sample, max_agents, room};
use crate::util::now_secs;

/// The command an entry runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// `kitchn cook`.
    Cook,
    /// `kitchn inspect`.
    Inspect,
    /// `kitchn expedite`.
    Expedite,
    /// `kitchn fix`.
    Fix,
    /// `kitchn recover`.
    Recover,
    /// `kitchn adopt --start`.
    Adopt,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Cook => "cook",
            Self::Inspect => "inspect",
            Self::Expedite => "expedite",
            Self::Fix => "fix",
            Self::Recover => "recover",
            Self::Adopt => "adopt",
        })
    }
}

/// Where a queued entry is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum State {
    /// Waiting for room; `why` is the latest reason.
    Waiting {
        /// Why it waits, as last read.
        why: String,
    },
    /// Its command runs now, and holds a slot until its process ends.
    Starting {
        /// When (seconds since 1970).
        at: u64,
        /// The process starting it.
        pid: u32,
    },
    /// Its command finished well.
    Started {
        /// When (seconds since 1970).
        at: u64,
        /// The task it started, when it said.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<TaskId>,
    },
    /// Its command failed.
    Failed {
        /// When (seconds since 1970).
        at: u64,
        /// Why, from its exit and log.
        why: String,
    },
    /// Dropped before it started (`kitchn cancel`).
    Cancelled {
        /// When (seconds since 1970).
        at: u64,
    },
}

/// One queued command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// `queued-<8 hex>`.
    pub id: String,
    /// What it runs.
    pub kind: Kind,
    /// kitchn's arguments, as typed.
    pub args: Vec<String>,
    /// The task its `--from` file held when it was queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_text: Option<String>,
    /// The folder it was typed in.
    pub cwd: PathBuf,
    /// The kitchn settings in its environment that change what it does.
    pub env: Vec<(String, String)>,
    /// When it was queued (seconds since 1970).
    pub queued_at: u64,
    /// Where it is.
    #[serde(flatten)]
    pub state: State,
}

impl Entry {
    /// "cook 41", "inspect acme-i7": what it runs, in short.
    #[must_use]
    pub fn what(&self) -> String {
        let words: Vec<&str> = self
            .args
            .iter()
            .skip(1)
            .filter(|a| !a.starts_with('-'))
            .map(String::as_str)
            .take(6)
            .collect();
        let tail = words.join(" ");
        let tail: String = tail.chars().take(60).collect();
        format!("{} {tail}", self.kind).trim_end().to_owned()
    }

    /// The `--from` file of a cook whose text the entry does not hold:
    /// there is nothing to start it from. (`kitchn fix --from` names a task.)
    fn missing_task_file(&self) -> Option<&str> {
        if self.kind != Kind::Cook || self.task_text.is_some() {
            return None;
        }
        let mut args = self
            .args
            .iter()
            .map(String::as_str)
            .take_while(|a| *a != "--");
        while let Some(arg) = args.next() {
            if arg == "--from" {
                return args.next();
            }
            if let Some(path) = arg.strip_prefix("--from=") {
                return Some(path);
            }
        }
        None
    }

    /// Whether it still waits for room.
    #[must_use]
    pub fn waits(&self) -> bool {
        matches!(self.state, State::Waiting { .. })
    }
}

/// The environment kept with an entry: kitchn's own settings and where its
/// programs are, never credentials.
const KEPT_ENV: &[&str] = &[
    "PATH",
    "KR_TASK",
    "KR_SESSION",
    "KR_PATH",
    "KR_CLAUDE_BIN",
    "KR_CODEX_BIN",
    "KR_BRANCH_PREFIX",
    "KR_LEAN_DEBUG",
    "KR_MIN_FREE_GB",
    "KR_NO_COW",
    "KR_GH_DIR",
    "KITCHN_LOAD_FILE",
];

/// Set on a command the queue runs: names its entry, which lets it start.
pub const ADMITTED: &str = "KITCHN_ADMITTED";

/// Whether the queue runs this command, its start reserved already.
#[must_use]
pub fn admitted() -> bool {
    std::env::var_os(ADMITTED).is_some_and(|v| !v.is_empty())
}

/// The most entries that may wait at once.
pub const MAX_WAITING: usize = 100;

/// How many queued commands one minute starts at most: the load they add
/// shows only in later readings.
pub const PER_TICK: usize = 2;

/// Finished entries are kept this long for the board, then removed.
const KEEP_SECS: u64 = 24 * 3600;

fn dir(home: &Home) -> PathBuf {
    home.root().join("queue")
}

fn entry_path(home: &Home, id: &str) -> Result<PathBuf> {
    let ok = id
        .strip_prefix("queued-")
        .is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
    if !ok {
        bail!("{id:?} is not a queued entry's id");
    }
    Ok(dir(home).join(format!("{id}.json")))
}

/// Whether `id` names a queued entry rather than a task.
#[must_use]
pub fn is_queue_id(id: &str) -> bool {
    id.starts_with("queued-")
}

/// Writes `entry`, whole or not at all.
fn save(home: &Home, entry: &Entry) -> Result<()> {
    let path = entry_path(home, &entry.id)?;
    kitchn_core::private::create_dir_all(dir(home))
        .with_context(|| format!("creating {}", dir(home).display()))?;
    let tmp = path.with_extension("json.tmp");
    kitchn_core::private::write(&tmp, serde_json::to_vec_pretty(entry)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// One entry.
///
/// # Errors
/// When it is missing or unreadable.
pub fn load(home: &Home, id: &str) -> Result<Entry> {
    let path = entry_path(home, id)?;
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
}

/// Every entry, oldest first; unreadable ones are skipped.
#[must_use]
pub fn all(home: &Home) -> Vec<Entry> {
    let Ok(read) = fs::read_dir(dir(home)) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = read
        .filter_map(std::result::Result::ok)
        .filter(|d| d.path().extension().is_some_and(|e| e == "json"))
        .filter_map(|d| fs::read_to_string(d.path()).ok())
        .filter_map(|t| serde_json::from_str(&t).ok())
        .collect();
    entries.sort_by(|a, b| (a.queued_at, &a.id).cmp(&(b.queued_at, &b.id)));
    entries
}

/// The entries still waiting, oldest first.
#[must_use]
pub fn waiting(home: &Home) -> Vec<Entry> {
    all(home).into_iter().filter(Entry::waits).collect()
}

/// The lock every admission holds around its count, decision and
/// reservation, and that a queued command's own check waits on.
struct AdmitLock {
    /// Held open: the lock goes with it.
    _file: fs::File,
}

impl AdmitLock {
    fn take(home: &Home) -> Result<Self> {
        kitchn_core::private::create_dir_all(dir(home))
            .with_context(|| format!("creating {}", dir(home).display()))?;
        let path = dir(home).join("admit.lock");
        let file = kitchn_core::private::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        file.lock()
            .with_context(|| format!("locking {}", path.display()))?;
        Ok(Self { _file: file })
    }
}

/// Whether a process with this id runs.
pub fn running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Settles each starting entry whose process is gone (`alive` says), from
/// what it left: the task it named (`<id>.task`) and its exit (`<id>.exit`,
/// `0` when it went well). One gone with neither failed without a word.
/// Entries whose process still runs keep their slot, however long.
fn settle_ended(home: &Home, alive: &dyn Fn(u32) -> bool) -> Result<()> {
    for e in all(home) {
        let State::Starting { pid, .. } = e.state else {
            continue;
        };
        if !alive(pid) {
            settle(home, e, true)?;
        }
    }
    Ok(())
}

/// Settles a start whose command ended, from what it left: the task it
/// named (`<id>.task`) and its exit (`<id>.exit`, `0` when it went well).
/// With `tell`, the watcher's events say how it went.
fn settle(home: &Home, mut e: Entry, tell: bool) -> Result<()> {
    let side = |ext: &str| dir(home).join(format!("{}.{ext}", e.id));
    let task = fs::read_to_string(side("task"))
        .ok()
        .and_then(|t| TaskId::new(t.trim()).ok());
    let exit = fs::read_to_string(side("exit")).ok();
    let at = now_secs();
    e.state = match (exit.as_deref().map(str::trim), task) {
        (Some("0"), task) | (None, task @ Some(_)) => State::Started { at, task },
        (Some(_), _) => State::Failed {
            at,
            why: last_line(home, &e.id).unwrap_or_else(|| "it failed".into()),
        },
        (None, None) => State::Failed {
            at,
            why: "its process ended without a result".into(),
        },
    };
    save(home, &e)?;
    let _ = fs::remove_file(side("task"));
    let _ = fs::remove_file(side("exit"));
    let text = match &e.state {
        State::Started { .. } => format!("started {} ({})", e.what(), e.id),
        State::Failed { why, .. } => format!("{} failed to start: {why}", e.what()),
        State::Waiting { .. } | State::Starting { .. } | State::Cancelled { .. } => return Ok(()),
    };
    if tell {
        crate::watch::append_event(home, crate::watch::EventLevel::Info, &text)?;
    }
    Ok(())
}

/// The last line an entry's command printed, redacted.
fn last_line(home: &Home, id: &str) -> Option<String> {
    let text = fs::read_to_string(dir(home).join(format!("{id}.log"))).ok()?;
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?;
    Some(crate::watch::redact(line))
}

/// Agent slots taken in the house: open tasks with a pane that start or
/// work (a planner that waits does not: [`crate::planner`]), and paused
/// cooks (each keeps its slot until it resumes), but not an inspection one of
/// them asked for (it runs on that task's slot), plus starts under way whose
/// task is not among them yet. Hold the admission lock, after
/// [`settle_ended`].
///
/// # Errors
/// When the tasks cannot be listed.
pub fn active(home: &Home, rex: &impl Rex) -> Result<u16> {
    let (open, _) = home.open_tasks()?;
    let live: Vec<&TaskMeta> = open
        .iter()
        // One that cannot be read takes no slot here.
        .filter(|m| takes_slot(home, m, rex).unwrap_or(false))
        .collect();
    Ok(with_starts(home, &live))
}

/// Whether the open task `m` takes one of the house's agent slots: the one
/// rule of [`active`] and [`active_seen`].
///
/// # Errors
/// When its state cannot be read.
fn takes_slot(home: &Home, m: &TaskMeta, rex: &impl Rex) -> Result<bool> {
    if m.block.is_none() || m.done.is_some() {
        return Ok(false);
    }
    Ok(crate::pause::comes_back(m).is_some() || crate::status::at_work(home, m, rex)?)
}

/// [`active`]'s count, but only when every task was read.
///
/// # Errors
/// When a task's record or state cannot be read: it may be at work.
pub fn active_seen(home: &Home, rex: &impl Rex) -> Result<u16> {
    let (open, unreadable) = home.open_tasks()?;
    if let Some(e) = unreadable.first() {
        bail!("a task that may be at work cannot be read: {e}");
    }
    let mut live = Vec::new();
    for m in &open {
        if takes_slot(home, m, rex).with_context(|| format!("whether {} is at work", m.id))? {
            live.push(m);
        }
    }
    Ok(with_starts(home, &live))
}

/// The agents at work: the `live` tasks', plus the starts under way whose
/// task is not among them yet.
fn with_starts(home: &Home, live: &[&TaskMeta]) -> u16 {
    let starting = all(home)
        .iter()
        .filter(|e| matches!(e.state, State::Starting { .. }))
        .filter(|e| {
            let named = fs::read_to_string(dir(home).join(format!("{}.task", e.id)))
                .ok()
                .map(|t| t.trim().to_owned());
            named.is_none_or(|t| !live.iter().any(|m| m.id.as_str() == t))
        })
        .count();
    count_active(live).saturating_add(u16::try_from(starting).unwrap_or(u16::MAX))
}

/// [`active`]'s count over the live tasks.
fn count_active(live: &[&TaskMeta]) -> u16 {
    let on_slot = |m: &TaskMeta| {
        m.role == Role::Inspector
            && m.extra_str("requested_by")
                .is_some_and(|r| live.iter().any(|o| o.id.as_str() == r && o.id != m.id))
    };
    let n = live.iter().filter(|m| !on_slot(m)).count();
    u16::try_from(n).unwrap_or(u16::MAX)
}

/// What a command does at the door.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Door {
    /// Starts now.
    Go,
    /// Waits for room, for this reason.
    Queue(String),
}

/// The decision at the door, from what is known: `now` (`--now`), who asks,
/// whether it is an inspection of the asker's own task, whether others
/// wait already, and the room.
///
/// # Errors
/// When a worker asks for `--now`.
pub fn door(
    now: bool,
    by: &Caller,
    own_inspection: bool,
    others_wait: bool,
    room: Result<(), Full>,
) -> Result<Door> {
    if now {
        crate::caller::lead_only(by, "--now")?;
        return Ok(Door::Go);
    }
    if own_inspection {
        return Ok(Door::Go);
    }
    match room {
        Err(full) => Ok(Door::Queue(full.to_string())),
        Ok(()) if others_wait => Ok(Door::Queue("others wait ahead".into())),
        Ok(()) => Ok(Door::Go),
    }
}

/// This process's reservation, once admitted: the entry the task it starts
/// is recorded in.
static RESERVATION: OnceLock<String> = OnceLock::new();

/// What admission decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admit {
    /// Run it, with the task its `--from` file held when it was typed; call
    /// [`finish`] once it ends.
    Go(Option<String>),
    /// It was queued (and said so).
    Queued,
    /// No room for a new agent, and none is needed: the caller gives the
    /// work to the idle one.
    Hand,
}

/// The admission check for a launching command: under the admission lock,
/// counts, decides and reserves a slot (an entry starting, held by this
/// process) or queues the command. `from` is a cook's `--from` file, read
/// before anything is reserved or queued. With no room, `idle_taker` says
/// whether an agent idle at its prompt can take the work: it is then not
/// queued.
///
/// # Errors
/// When `from` holds no usable task, when `idle_taker` cannot tell, when a
/// worker asks for `--now`, when a command claiming to be admitted names no
/// entry it holds, or when the queue cannot be written.
pub fn admit(
    kind: Kind,
    now: bool,
    inspect_subject: Option<&str>,
    from: Option<&Path>,
    idle_taker: &dyn Fn(&Home) -> Result<bool>,
) -> Result<Admit> {
    let home = Home::from_env()?;
    if let Some(id) = std::env::var(ADMITTED).ok().filter(|v| !v.is_empty()) {
        // Waits for the queue to finish recording this start.
        let _lock = AdmitLock::take(&home)?;
        let entry = load(&home, &id)?;
        if entry.state
            != (State::Starting {
                at: match entry.state {
                    State::Starting { at, .. } => at,
                    State::Waiting { .. }
                    | State::Started { .. }
                    | State::Failed { .. }
                    | State::Cancelled { .. } => 0,
                },
                pid: std::process::id(),
            })
        {
            bail!("{id} is not this process's start: {ADMITTED} names only the queue's own run");
        }
        let _ = RESERVATION.set(id);
        return Ok(Admit::Go(entry.task_text));
    }
    let task_text = from.map(crate::cook::read_task).transpose()?;
    // Who asks matters only for --now and an inspection (finding out reads
    // the panes, so the others skip it).
    let by = if now || kind == Kind::Inspect {
        crate::caller::identify(&home)?
    } else {
        Caller::Owner
    };
    let own_inspection = kind == Kind::Inspect
        && crate::caller::task_of(&by).is_some_and(|t| Some(t.as_str()) == inspect_subject);
    if own_inspection && door(now, &by, true, false, Ok(()))? == Door::Go {
        return Ok(Admit::Go(task_text));
    }
    let config = Config::load(&home)?;
    let rex = RexCli::from_env();
    let ask = Asking {
        kind,
        now,
        by: &by,
        pid: std::process::id(),
        task_text: task_text.as_deref(),
        // Read before the admission lock: it asks Rex.
        taker: !now && idle_taker(&home)?,
    };
    let read = Reading {
        max: max_agents(&config),
        threshold: config.load_threshold_percent,
        sample: &|| crate::load::now_or_read(&home),
        count: &|| active(&home, &rex),
        alive: &running,
    };
    match reserve(&home, &ask, &read)? {
        Reserved::Slot(entry) => {
            let _ = RESERVATION.set(entry.id);
            Ok(Admit::Go(task_text))
        }
        Reserved::Hand => Ok(Admit::Hand),
        Reserved::Waits { entry, why } => {
            let ahead = waiting(&home)
                .iter()
                .filter(|e| e.queued_at <= entry.queued_at && e.id != entry.id)
                .count();
            println!(
                "{}\twaiting for room: {why} ({ahead} ahead); it starts by itself (kitchn status shows it; --now to start anyway, kitchn cancel {} to drop it)",
                entry.id, entry.id
            );
            Ok(Admit::Queued)
        }
    }
}

/// Who asks at the door, for what, from which process.
struct Asking<'a> {
    kind: Kind,
    now: bool,
    by: &'a Caller,
    pid: u32,
    /// The task its `--from` file holds.
    task_text: Option<&'a str>,
    /// Whether an idle agent can take the work when there is no room.
    taker: bool,
}

/// What [`reserve`] did.
#[derive(Debug)]
enum Reserved {
    /// A slot is held by this entry, starting.
    Slot(Entry),
    /// The command waits, for this reason.
    Waits {
        /// Its entry.
        entry: Entry,
        /// Why.
        why: String,
    },
    /// Nothing recorded: an idle agent takes the work.
    Hand,
}

/// What the door reads, under the admission lock.
struct Reading<'a> {
    /// The most agents at once.
    max: u16,
    /// The load threshold, in percent per core.
    threshold: u16,
    /// The machine now; `None` when it cannot be read.
    sample: &'a dyn Fn() -> Option<Sample>,
    /// Agents at work, reservations included.
    count: &'a dyn Fn() -> Result<u16>,
    /// Whether a process runs.
    alive: &'a dyn Fn(u32) -> bool,
}

/// The door, under the admission lock: settles starts whose process ended,
/// counts, decides, and either reserves a slot (an entry starting, held by
/// `ask.pid`, released when its agent's task is at work or its process
/// ends) or queues the command with the reason, unless an idle agent can
/// take it (`ask.taker`) and no pause holds what starts. No reading of the load
/// queues it ("load unknown"); only `--now` starts without one.
///
/// # Errors
/// When a worker asks for `--now`, or the queue cannot be written.
fn reserve(home: &Home, ask: &Asking<'_>, read: &Reading<'_>) -> Result<Reserved> {
    let _lock = AdmitLock::take(home)?;
    settle_ended(home, read.alive)?;
    // New work is new work: a hold keeps it from an idle agent too.
    let mut taker = ask.taker;
    let full = if ask.now {
        Ok(())
    } else if let Some(held) = crate::pause::hold(home, now_secs())? {
        taker = false;
        Err(held)
    } else {
        let sample = (read.sample)();
        room((read.count)()?, read.max, sample.as_ref(), read.threshold)
    };
    let others = !waiting(home).is_empty();
    match door(ask.now, ask.by, false, others, full)? {
        Door::Go => {
            let entry = new_entry(
                ask.kind,
                State::Starting {
                    at: now_secs(),
                    pid: ask.pid,
                },
            )?;
            save(home, &entry)?;
            Ok(Reserved::Slot(entry))
        }
        Door::Queue(_) if taker => Ok(Reserved::Hand),
        Door::Queue(why) => {
            let entry = enqueue(home, ask, &why)?;
            Ok(Reserved::Waits { entry, why })
        }
    }
}

/// Records how an admitted command ended and settles its reservation; the
/// watcher settles it instead when the command dies first. Best effort.
pub fn finish(ok: bool) {
    let Some(id) = RESERVATION.get() else {
        return;
    };
    let Ok(home) = Home::from_env() else {
        return;
    };
    let _ = kitchn_core::private::write(
        dir(&home).join(format!("{id}.exit")),
        if ok { "0" } else { "1" },
    );
    let _ = release(&home, id, std::process::id());
}

/// Settles the reservation `id` that process `pid` holds, as that process
/// ends: its slot goes to the agent it started, or frees. A command the
/// queue ran is told in the watcher's events; one typed is not.
fn release(home: &Home, id: &str, pid: u32) -> Result<()> {
    let _lock = AdmitLock::take(home)?;
    let entry = load(home, id)?;
    if !matches!(entry.state, State::Starting { pid: p, .. } if p == pid) {
        return Ok(());
    }
    let queued = entry.queued_at
        < match entry.state {
            State::Starting { at, .. } => at,
            State::Waiting { .. }
            | State::Started { .. }
            | State::Failed { .. }
            | State::Cancelled { .. } => 0,
        };
    settle(home, entry, queued)
}

/// An entry for this process's command, in `state`.
fn new_entry(kind: Kind, state: State) -> Result<Entry> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect::<std::result::Result<_, _>>()
        .map_err(|a| {
            anyhow::anyhow!(
                "cannot queue an argument that is not UTF-8: {}",
                a.display()
            )
        })?;
    let env = KEPT_ENV
        .iter()
        .filter_map(|k| Some(((*k).to_owned(), std::env::var(k).ok()?)))
        .collect();
    let simple = uuid::Uuid::new_v4().simple().to_string();
    Ok(Entry {
        id: format!("queued-{}", simple.get(..8).unwrap_or(&simple)),
        kind,
        args,
        task_text: None,
        cwd: std::env::current_dir().context("reading the current folder")?,
        env,
        queued_at: now_secs(),
        state,
    })
}

/// Queues this process's command.
fn enqueue(home: &Home, ask: &Asking<'_>, why: &str) -> Result<Entry> {
    if waiting(home).len() >= MAX_WAITING {
        bail!("{MAX_WAITING} commands wait already; try again later or use --now");
    }
    let mut entry = new_entry(
        ask.kind,
        State::Waiting {
            why: why.to_owned(),
        },
    )?;
    entry.task_text = ask.task_text.map(str::to_owned);
    save(home, &entry)?;
    crate::watch::append_event(
        home,
        crate::watch::EventLevel::Info,
        &format!("queued {} ({}): {why}", entry.what(), entry.id),
    )?;
    Ok(entry)
}

/// Records, from the admitted command, the task it started, or the running
/// inspection it joined: the queue reads
/// it once the command ends. Called where every run starts
/// ([`crate::launch::Worker::note_started`]) and where one is joined; best
/// effort.
pub fn note_started(home: &Home, task: &TaskId) {
    let Some(id) = RESERVATION.get() else {
        return;
    };
    if let Ok(path) = entry_path(home, id) {
        let _ = kitchn_core::private::write(path.with_extension("task"), task.as_str());
    }
}

/// Starts waiting entries while there is room, oldest first, at most
/// [`PER_TICK`]: each under the admission lock, `room_now` counts and
/// decides, `start` starts its command and gives its process, recorded as
/// the entry's start. Each still waiting keeps the latest reason. A cook
/// whose `--from` text the entry lacks fails at once, room or not; its file
/// is not read. Returns the ids started.
///
/// # Errors
/// When an entry cannot be saved or the lock taken.
pub fn admit_waiting(
    home: &Home,
    room_now: &mut impl FnMut() -> Result<(), Full>,
    start: &mut impl FnMut(&Entry) -> Result<u32>,
) -> Result<Vec<String>> {
    let mut started = Vec::new();
    for seen in waiting(home) {
        let lock = AdmitLock::take(home)?;
        // Read again under the lock: it may have been cancelled or started.
        let mut entry = load(home, &seen.id)?;
        if !entry.waits() {
            continue;
        }
        if let Some(path) = entry.missing_task_file() {
            let why = format!("its task was not kept; queue it again: kitchn cook --from {path}");
            fail(home, entry, why)?;
            continue;
        }
        let why = match room_now() {
            Ok(()) if started.len() < PER_TICK => None,
            Ok(()) => Some("others started this minute".to_owned()),
            Err(full) => Some(full.to_string()),
        };
        if let Some(why) = why {
            if entry.state != (State::Waiting { why: why.clone() }) {
                entry.state = State::Waiting { why };
                save(home, &entry)?;
            }
            continue;
        }
        match start(&entry) {
            Ok(pid) => {
                entry.state = State::Starting {
                    at: now_secs(),
                    pid,
                };
                save(home, &entry)?;
                started.push(entry.id.clone());
            }
            Err(e) => fail(home, entry, format!("{e:#}"))?,
        }
        drop(lock);
    }
    Ok(started)
}

/// Records that a waiting entry could not start, and says so in the
/// watcher's events.
fn fail(home: &Home, mut entry: Entry, why: String) -> Result<()> {
    let text = format!("{} failed to start: {why}", entry.what());
    entry.state = State::Failed {
        at: now_secs(),
        why,
    };
    save(home, &entry)?;
    crate::watch::append_event(home, crate::watch::EventLevel::Info, &text)
}

/// Starts one entry's command as it was typed, in its folder, with its kept
/// environment and [`ADMITTED`]; its output goes to `<id>.log`. Not waited
/// on: its entry holds the slot until its process ends.
fn spawn_entry(home: &Home, entry: &Entry) -> Result<u32> {
    let log_path = dir(home).join(format!("{}.log", entry.id));
    let log = kitchn_core::private::create(&log_path)
        .with_context(|| format!("creating {}", log_path.display()))?;
    let err = log.try_clone()?;
    let child = Command::new(crate::launch::kitchn_exe())
        .args(&entry.args)
        .current_dir(&entry.cwd)
        .envs(entry.env.iter().map(|(k, v)| (k, v)))
        .env("KR_HOME", home.root())
        .env(ADMITTED, &entry.id)
        .env_remove(crate::sous::CALLER_VAR)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err)
        .spawn()
        .context("starting kitchn")?;
    Ok(child.id())
}

/// Removes finished entries older than a day, and their logs.
fn prune(home: &Home, now: u64) {
    for e in all(home) {
        let ended = match e.state {
            State::Started { at, .. } | State::Failed { at, .. } | State::Cancelled { at } => at,
            State::Waiting { .. } | State::Starting { .. } => continue,
        };
        if now.saturating_sub(ended) > KEEP_SECS
            && let Ok(path) = entry_path(home, &e.id)
        {
            let _ = fs::remove_file(path.with_extension("log"));
            let _ = fs::remove_file(path);
        }
    }
}

/// The watcher's minute: settles starts whose process ended, then starts
/// what waits while there is room.
///
/// # Errors
/// When the queue cannot be read or written.
pub fn tick(home: &Home, config: &Config, sample: Option<&Sample>) -> Result<()> {
    prune(home, now_secs());
    {
        let _lock = AdmitLock::take(home)?;
        settle_ended(home, &running)?;
    }
    if waiting(home).is_empty() {
        return Ok(());
    }
    let rex = RexCli::from_env();
    let max = max_agents(config);
    let mut room_now = || {
        // Tasks that cannot be read start nothing, as below.
        if let Some(held) = crate::pause::hold(home, now_secs()).unwrap_or(Some(Full::Unknown)) {
            return Err(held);
        }
        let n = active(home, &rex).unwrap_or(u16::MAX);
        room(n, max, sample, config.load_threshold_percent)
    };
    admit_waiting(home, &mut room_now, &mut |e| spawn_entry(home, e))?;
    Ok(())
}

/// `kitchn cancel QUEUED-ID`: drops one command that still waits for room
/// and says which.
///
/// # Errors
/// When a worker asks, or the command does not wait.
pub fn run_cancel(id: &str) -> Result<()> {
    let home = Home::from_env()?;
    crate::caller::require_lead(&home, "kitchn cancel")?;
    let entry = cancel(&home, id)?;
    println!("cancelled {} ({})", entry.what(), entry.id);
    Ok(())
}

/// Marks the waiting entry `id` cancelled, under the admission lock, so it
/// never starts meanwhile. The record is kept a day, for `kitchn wait`.
///
/// # Errors
/// When there is no such entry, or it does not wait any more.
fn cancel(home: &Home, id: &str) -> Result<Entry> {
    let path = entry_path(home, id)?;
    let _lock = AdmitLock::take(home)?;
    if !path.exists() {
        bail!("nothing queued as {id}; kitchn status lists what waits");
    }
    let mut entry = load(home, id)?;
    match &entry.state {
        State::Waiting { .. } => {}
        State::Starting { .. } => bail!("{id} ({}) is starting already", entry.what()),
        State::Started { task: Some(t), .. } => {
            bail!("{id} ({}) started already, as {t}", entry.what())
        }
        State::Started { task: None, .. } => bail!("{id} ({}) started already", entry.what()),
        State::Failed { why, .. } => {
            bail!("{id} ({}) already failed to start: {why}", entry.what())
        }
        State::Cancelled { .. } => bail!("{id} ({}) was cancelled already", entry.what()),
    }
    entry.state = State::Cancelled { at: now_secs() };
    save(home, &entry)?;
    // Cancelled already: a log that cannot be written does not undo it.
    if let Err(e) = crate::watch::append_event(
        home,
        crate::watch::EventLevel::Info,
        &format!("cancelled {} ({})", entry.what(), entry.id),
    ) {
        crate::human::warn(&format!(
            "the cancel is not in the watcher's log: {}",
            crate::human::short(&e)
        ));
    }
    Ok(entry)
}

/// For `kitchn wait`: the task each queued id started, waiting for it
/// (polling every few seconds) until `deadline`; task ids pass as given.
///
/// # Errors
/// When an entry failed, started no task it named, or the deadline passed.
pub fn resolve(home: &Home, ids: &[String], deadline: Option<Instant>) -> Result<Vec<String>> {
    ids.iter()
        .map(|id| {
            if !is_queue_id(id) {
                return Ok(id.clone());
            }
            loop {
                match load(home, id)?.state {
                    State::Started { task: Some(t), .. } => return Ok(t.to_string()),
                    State::Started { task: None, .. } => {
                        bail!("{id} started, but named no task; kitchn status lists them")
                    }
                    State::Failed { why, .. } => bail!("{id} failed to start: {why}"),
                    State::Cancelled { .. } => bail!("{id} was cancelled"),
                    State::Waiting { .. } | State::Starting { .. } => {}
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    bail!("{id} still waits for room");
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        })
        .collect()
}

/// The lines `kitchn status` and the board show for what waits: one per
/// entry waiting or starting, oldest first.
#[must_use]
pub fn lines(entries: &[Entry], now: u64) -> Vec<String> {
    entries
        .iter()
        .filter_map(|e| {
            let age = now.saturating_sub(e.queued_at) / 60;
            match &e.state {
                State::Waiting { why } => {
                    Some(format!("{} · waiting {age}m · {why} ({})", e.what(), e.id))
                }
                State::Starting { at, .. } => Some(format!(
                    "{} · starting {}m ({})",
                    e.what(),
                    now.saturating_sub(*at) / 60,
                    e.id
                )),
                State::Started { .. } | State::Failed { .. } | State::Cancelled { .. } => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A waiting cook entry, saved.
    fn fixture(home: &Home, id: &str, queued_at: u64) -> Entry {
        let e = Entry {
            id: id.into(),
            kind: Kind::Cook,
            args: vec!["cook".into(), "-C".into(), "/r/app".into(), "41".into()],
            task_text: None,
            cwd: "/r/app".into(),
            env: vec![],
            queued_at,
            state: State::Waiting {
                why: "6 of 6 agents at work".into(),
            },
        };
        save(home, &e).unwrap_or_else(|e| unreachable!("{e}"));
        e
    }

    fn full() -> Result<(), Full> {
        Err(Full::Agents { active: 6, max: 6 })
    }

    #[test]
    fn the_door_queues_past_the_limit_and_lets_now_jump() {
        let w = Caller::Worker("acme-i7".into());
        assert_eq!(
            door(false, &Caller::Owner, false, false, Ok(())).ok(),
            Some(Door::Go)
        );
        assert_eq!(
            door(false, &Caller::Owner, false, false, full()).ok(),
            Some(Door::Queue("6 of 6 agents at work".into()))
        );
        assert_eq!(
            door(true, &Caller::Owner, false, true, full()).ok(),
            Some(Door::Go)
        );
        assert_eq!(
            door(true, &Caller::Sous, false, true, full()).ok(),
            Some(Door::Go)
        );
        assert!(
            door(true, &w, false, false, Ok(())).is_err(),
            "workers cannot jump"
        );
        assert!(
            door(true, &w, true, false, Ok(())).is_err(),
            "not even for their own inspection"
        );
        // Room, but others wait ahead: it joins them.
        assert_eq!(
            door(false, &Caller::Sous, false, true, Ok(())).ok(),
            Some(Door::Queue("others wait ahead".into()))
        );
        // A worker's own inspection runs on its slot.
        assert_eq!(door(false, &w, true, true, full()).ok(), Some(Door::Go));
        assert_eq!(
            door(false, &w, false, false, full()).ok(),
            Some(Door::Queue("6 of 6 agents at work".into()))
        );
    }

    fn task(id: &str, role: &str, requested_by: Option<&str>) -> TaskMeta {
        let mut v = serde_json::json!({
            "id": id, "role": role, "repo": "acme/app", "root": "/r", "agent": "claude"
        });
        if let Some(r) = requested_by {
            v["requested_by"] = r.into();
        }
        serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn an_inspection_a_live_task_asked_for_takes_no_slot() {
        let cook = task("acme-i7", "cook", None);
        let own = task("acme-i7-inspect-1", "inspector", Some("acme-i7"));
        let other = task("acme-i8-inspect-1", "inspector", Some("acme-i8"));
        let owner = task("acme-i9-inspect-1", "inspector", Some(""));
        assert_eq!(count_active(&[&cook, &own]), 1);
        assert_eq!(count_active(&[&own]), 1, "its asker is not at work");
        assert_eq!(count_active(&[&cook, &own, &other, &owner]), 3);
        assert_eq!(count_active(&[]), 0);
    }

    #[test]
    fn queued_work_starts_oldest_first_when_a_slot_frees() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        fixture(&home, "queued-0002", 200);
        fixture(&home, "queued-0001", 100);
        fixture(&home, "queued-0003", 300);
        // Full: nothing starts; each keeps the reason.
        let calm = crate::load::Sample {
            at: 0,
            load_milli: 1_000,
            cores: 12,
            memory: crate::load::Pressure::Normal,
            free_disk: None,
        };
        let mut active = 6;
        let mut ran = Vec::new();
        let none = admit_waiting(&home, &mut || room(active, 6, Some(&calm), 150), &mut |e| {
            ran.push(e.id.clone());
            Ok(7)
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(none.is_empty() && ran.is_empty());
        // One slot frees: the oldest starts, and its start fills it.
        active = 5;
        let one = admit_waiting(
            &home,
            &mut || {
                let r = room(active, 6, Some(&calm), 150);
                active += 1;
                r
            },
            &mut |e| {
                ran.push(e.id.clone());
                Ok(4242)
            },
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(one, ["queued-0001"]);
        assert_eq!(ran, ["queued-0001"]);
        assert!(matches!(
            load(&home, "queued-0001").map(|e| e.state),
            Ok(State::Starting { pid: 4242, .. })
        ));
        let left: Vec<String> = waiting(&home).into_iter().map(|e| e.id).collect();
        assert_eq!(left, ["queued-0002", "queued-0003"]);
        // Plenty of room: at most two a minute; a failure is recorded.
        let mut ran = Vec::new();
        fixture(&home, "queued-0004", 400);
        fixture(&home, "queued-0005", 500);
        let two = admit_waiting(&home, &mut || Ok(()), &mut |e| {
            ran.push(e.id.clone());
            if e.id == "queued-0002" {
                bail!("no such program")
            }
            Ok(43)
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        // A start that failed takes no place: two still start.
        assert_eq!(two, ["queued-0003", "queued-0004"]);
        assert_eq!(ran, ["queued-0002", "queued-0003", "queued-0004"]);
        assert!(matches!(
            load(&home, "queued-0002").map(|e| e.state),
            Ok(State::Failed { why, .. }) if why == "no such program"
        ));
        assert!(matches!(
            load(&home, "queued-0005").map(|e| e.state),
            Ok(State::Waiting { why }) if why == "others started this minute"
        ));
    }

    /// A Rex with no panes: tasks count by their records alone.
    struct NoRex;

    impl Rex for NoRex {
        fn program_status(
            &self,
            _: &kitchn_core::BlockId,
        ) -> kitchn_core::Result<Option<kitchn_core::ProgramStatus>> {
            Ok(None)
        }
        fn screen_tail(
            &self,
            _: &kitchn_core::BlockId,
            _: usize,
        ) -> kitchn_core::Result<Option<String>> {
            Ok(None)
        }
    }

    fn starting(home: &Home, id: &str, pid: u32) {
        let mut e = fixture(home, id, 10);
        e.state = State::Starting { at: 11, pid };
        save(home, &e).unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn side(home: &Home, id: &str, ext: &str, text: &str) {
        fs::write(dir(home).join(format!("{id}.{ext}")), text)
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn calm() -> Sample {
        Sample {
            at: 0,
            load_milli: 1_000,
            cores: 12,
            memory: crate::load::Pressure::Normal,
            free_disk: None,
        }
    }

    #[test]
    fn two_commands_at_once_never_share_the_last_slot() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        // One slot left: 2 of 3 at work, as reservations of running starts.
        starting(&home, "queued-00c1", 1);
        starting(&home, "queued-00c2", 2);
        let slots: Vec<bool> = std::thread::scope(|s| {
            let runs: Vec<_> = (0..4_u32)
                .map(|n| {
                    let home = &home;
                    s.spawn(move || {
                        let by = Caller::Owner;
                        let ask = Asking {
                            kind: Kind::Cook,
                            now: false,
                            by: &by,
                            pid: 100 + n,
                            task_text: None,
                            taker: false,
                        };
                        let read = Reading {
                            max: 3,
                            threshold: 150,
                            sample: &|| Some(calm()),
                            count: &|| active(home, &NoRex),
                            alive: &|_| true,
                        };
                        reserve(home, &ask, &read).map(|r| matches!(r, Reserved::Slot(_)))
                    })
                })
                .collect();
            runs.into_iter()
                .map(|r| {
                    r.join()
                        .unwrap_or_else(|_| unreachable!("a thread panicked"))
                        .unwrap_or_else(|e| unreachable!("{e:#}"))
                })
                .collect()
        });
        assert_eq!(slots.iter().filter(|s| **s).count(), 1, "{slots:?}");
        assert_eq!(waiting(&home).len(), 3);
        assert_eq!(active(&home, &NoRex).unwrap_or_default(), 3);
    }

    #[test]
    fn a_paused_cook_keeps_its_slot_and_goes_before_a_new_start() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut cook = task("acme-i7", "cook", None);
        cook.block = kitchn_core::BlockId::new("block:1").ok();
        cook.extra.insert(
            kitchn_core::PAUSED.into(),
            serde_json::json!({"at": "2026-12-24T14:10:00Z", "why": "load", "auto": true}),
        );
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(active(&home, &NoRex).unwrap_or_default(), 1);
        let by = Caller::Owner;
        let read = Reading {
            max: 6,
            threshold: 150,
            sample: &|| Some(calm()),
            count: &|| active(&home, &NoRex),
            alive: &|_| true,
        };
        let ask = |now| {
            let ask = Asking {
                kind: Kind::Cook,
                now,
                by: &by,
                pid: 7,
                task_text: None,
                taker: false,
            };
            reserve(&home, &ask, &read).unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        let held = ask(false);
        assert!(
            matches!(&held, Reserved::Waits { why, .. } if why == "1 paused cook resumes first"),
            "{held:?}"
        );
        let jumped = ask(true);
        assert!(
            matches!(jumped, Reserved::Slot(_)),
            "--now still starts: {jumped:?}"
        );
        // Parked, it gives its slot back: only the --now start holds one.
        cook.extra.insert(
            crate::lane::PARKED.into(),
            serde_json::json!({"at": "2026-12-24T15:00:00Z", "why": "later"}),
        );
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(active(&home, &NoRex).unwrap_or_default(), 1);
    }

    #[test]
    fn a_command_ending_releases_its_own_reservation_at_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        // Typed: reserved when it started (queued that same second).
        let mut typed = fixture(&home, "queued-00f1", 11);
        typed.state = State::Starting { at: 11, pid: 31 };
        save(&home, &typed).unwrap_or_else(|e| unreachable!("{e}"));
        side(&home, "queued-00f1", "task", "acme-i51");
        side(&home, "queued-00f1", "exit", "0");
        // Another process's reservation is not this one's to release.
        release(&home, "queued-00f1", 32).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(matches!(
            load(&home, "queued-00f1").map(|e| e.state),
            Ok(State::Starting { .. })
        ));
        release(&home, "queued-00f1", 31).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(matches!(
            load(&home, "queued-00f1").map(|e| e.state),
            Ok(State::Started { task: Some(t), .. }) if t.as_str() == "acme-i51"
        ));
        assert_eq!(active(&home, &NoRex).unwrap_or_default(), 0);
        assert!(
            lines(&all(&home), 20).is_empty(),
            "nothing shown as starting"
        );
        // A typed start tells nothing; a queued one is in the events.
        let events = crate::watch::recent_events(&home, 10);
        assert!(events.is_empty(), "{events:?}");
        let mut queued = fixture(&home, "queued-00f2", 5);
        queued.state = State::Starting { at: 9, pid: 33 };
        save(&home, &queued).unwrap_or_else(|e| unreachable!("{e}"));
        side(&home, "queued-00f2", "exit", "1");
        release(&home, "queued-00f2", 33).unwrap_or_else(|e| unreachable!("{e:#}"));
        let events = crate::watch::recent_events(&home, 10);
        assert!(
            events
                .iter()
                .any(|e| e.contains("failed to start: it failed")),
            "{events:?}"
        );
    }

    #[test]
    fn a_reservation_is_released_when_its_agent_works_or_its_start_fails() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        starting(&home, "queued-00d1", 1);
        assert_eq!(active(&home, &NoRex).unwrap_or_default(), 1);
        // Its process ended in failure: the slot is free again.
        side(&home, "queued-00d1", "exit", "1");
        settle_ended(&home, &|_| false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(active(&home, &NoRex).unwrap_or_default(), 0);
    }

    /// A Rex whose every pane is only a login shell, as after a restart.
    struct Shells;

    impl Rex for Shells {
        fn program_status(
            &self,
            _: &kitchn_core::BlockId,
        ) -> kitchn_core::Result<Option<kitchn_core::ProgramStatus>> {
            Ok(Some(kitchn_core::ProgramStatus::default()))
        }
        fn screen_tail(
            &self,
            _: &kitchn_core::BlockId,
            _: usize,
        ) -> kitchn_core::Result<Option<String>> {
            Ok(None)
        }
        fn agent_process(&self, _: &kitchn_core::BlockId) -> kitchn_core::AgentProcess {
            kitchn_core::AgentProcess::Shell
        }
    }

    #[test]
    fn both_counts_of_the_agents_at_work_follow_one_rule() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let cook: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-c1", "role": "cook", "repo": "acme/app", "root": "/r/app",
            "agent": "claude", "block": "block:1", "worktree": tmp.path().join("tree"),
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let counts = || {
            (
                active(&home, &Shells).ok(),
                active_seen(&home, &Shells).ok(),
            )
        };
        // Rex may still bring its agent back: it keeps its slot.
        assert_eq!(counts(), (Some(1), Some(1)));
        // The watcher settled that it did not.
        let settled = r#"{"state":"failed","cause":"only a shell","at":"2026-12-25T10:00:00Z"}"#;
        fs::write(home.task_dir(&cook.id).join("observed.json"), settled)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(counts(), (Some(0), Some(0)));
        // Paused, it keeps its slot in both.
        let mut paused = cook.clone();
        paused.extra.insert(
            kitchn_core::PAUSED.into(),
            serde_json::json!({"at": "2026-12-25T10:00:00Z", "why": "load"}),
        );
        home.save(&paused).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(counts(), (Some(1), Some(1)));
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        // They differ on a record that cannot be read alone.
        let broken = tmp.path().join("tasks/acme-c2");
        fs::create_dir_all(&broken).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(broken.join("meta.json"), "{not json").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(counts(), (Some(0), None));
    }

    #[test]
    fn with_no_reading_of_the_load_nothing_starts_but_by_now() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let by = Caller::Owner;
        let read = Reading {
            max: 6,
            threshold: 150,
            sample: &|| None,
            count: &|| Ok(0),
            alive: &|_| true,
        };
        let ask = |now| Asking {
            kind: Kind::Cook,
            now,
            by: &by,
            pid: 7,
            task_text: None,
            taker: false,
        };
        let door = reserve(&home, &ask(false), &read).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(
            matches!(
                &door,
                Reserved::Waits { entry, why } if why == "load unknown"
                    && entry.state == State::Waiting { why: why.clone() }
            ),
            "{door:?}"
        );
        // The owner's --now still starts.
        let door = reserve(&home, &ask(true), &read).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(matches!(door, Reserved::Slot(_)), "{door:?}");
        // A worker's --now is refused, reading or not.
        let worker = Caller::Worker("acme-i7".into());
        let refused = reserve(
            &home,
            &Asking {
                kind: Kind::Cook,
                now: true,
                by: &worker,
                pid: 8,
                task_text: None,
                taker: false,
            },
            &read,
        );
        assert!(refused.is_err());
    }

    #[test]
    fn a_queued_entry_keeps_its_files_task() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let by = Caller::Owner;
        let ask = Asking {
            kind: Kind::Cook,
            now: false,
            by: &by,
            pid: 7,
            task_text: Some("Add a footer\n\nIn blue.\n"),
            taker: false,
        };
        let read = Reading {
            max: 6,
            threshold: 150,
            sample: &|| None,
            count: &|| Ok(0),
            alive: &|_| true,
        };
        let Reserved::Waits { entry, .. } =
            reserve(&home, &ask, &read).unwrap_or_else(|e| unreachable!("{e:#}"))
        else {
            unreachable!("it was not queued")
        };
        assert_eq!(
            load(&home, &entry.id).ok().and_then(|e| e.task_text),
            Some("Add a footer\n\nIn blue.\n".to_owned())
        );
    }

    #[test]
    fn a_cook_without_its_files_task_fails_at_once_and_the_next_one_starts() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        // The files are there: they must not be read.
        let file = tmp.path().join("task.md");
        fs::write(&file, "Add a footer").unwrap_or_else(|e| unreachable!("{e}"));
        let path = file.display().to_string();
        let without = |id: &str, at, args: Vec<String>| {
            let mut e = fixture(&home, id, at);
            e.args = args;
            save(&home, &e).unwrap_or_else(|e| unreachable!("{e}"));
        };
        without(
            "queued-0001",
            100,
            vec!["cook".into(), "--from".into(), path.clone()],
        );
        without(
            "queued-0002",
            200,
            vec!["cook".into(), format!("--from={path}")],
        );
        let mut kept = fixture(&home, "queued-0003", 300);
        kept.args = vec!["cook".into(), "--from".into(), path.clone()];
        kept.task_text = Some("Add a footer".into());
        save(&home, &kept).unwrap_or_else(|e| unreachable!("{e}"));
        // A fix's --from names a task, not a file.
        let mut fix = fixture(&home, "queued-0004", 400);
        fix.kind = Kind::Fix;
        fix.args = ["fix", "acme-i7", "--from", "acme-i7-inspect-1"]
            .map(str::to_owned)
            .to_vec();
        save(&home, &fix).unwrap_or_else(|e| unreachable!("{e}"));

        let why = format!("its task was not kept; queue it again: kitchn cook --from {path}");
        let failed = |id: &str| {
            matches!(load(&home, id).map(|e| e.state),
                Ok(State::Failed { why: w, .. }) if w == why)
        };
        // At once: even with no room for the others.
        let none = admit_waiting(&home, &mut full, &mut |_| Ok(7))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(none.is_empty());
        assert!(failed("queued-0001") && failed("queued-0002"));
        let events = crate::watch::recent_events(&home, 10);
        let told = events
            .iter()
            .filter(|e| e.contains("failed to start: its task was not kept") && e.contains(&path))
            .count();
        assert_eq!(told, 2, "{events:?}");

        // In front of the line again, it takes no place from the next ones.
        without(
            "queued-0001",
            100,
            vec!["cook".into(), "--from".into(), path.clone()],
        );
        let mut ran = Vec::new();
        let started = admit_waiting(&home, &mut || Ok(()), &mut |e| {
            ran.push(e.id.clone());
            Ok(43)
        })
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(started, ["queued-0003", "queued-0004"]);
        assert_eq!(ran, started, "the one without its task was never started");
        assert!(failed("queued-0001"));
    }

    #[test]
    fn an_idle_taker_gets_the_work_only_when_there_is_no_room() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let by = Caller::Owner;
        let ask = Asking {
            kind: Kind::Fix,
            now: false,
            by: &by,
            pid: 7,
            task_text: None,
            taker: true,
        };
        let at_work = |n: u16| {
            let count = move || Ok(n);
            let read = Reading {
                max: 6,
                threshold: 150,
                sample: &|| Some(calm()),
                count: &count,
                alive: &|_| true,
            };
            reserve(&home, &ask, &read).unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        assert!(matches!(at_work(6), Reserved::Hand));
        assert!(all(&home).is_empty(), "nothing queued, no slot held");
        assert!(matches!(at_work(5), Reserved::Slot(_)));
    }

    #[test]
    fn an_idle_taker_gets_nothing_while_a_pause_holds() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let by = Caller::Owner;
        let read = Reading {
            max: 6,
            threshold: 150,
            sample: &|| Some(calm()),
            count: &|| Ok(6),
            alive: &|_| true,
        };
        // Handed over, or why it was queued; the queue is left empty.
        let fix = || {
            let ask = Asking {
                kind: Kind::Fix,
                now: false,
                by: &by,
                pid: 7,
                task_text: None,
                taker: true,
            };
            match reserve(&home, &ask, &read).unwrap_or_else(|e| unreachable!("{e:#}")) {
                Reserved::Hand => None,
                Reserved::Waits { entry, why } => {
                    cancel(&home, &entry.id).unwrap_or_else(|e| unreachable!("{e:#}"));
                    Some(why)
                }
                Reserved::Slot(entry) => unreachable!("started: {entry:?}"),
            }
        };
        let mark = |key: &str, value: Option<serde_json::Value>| {
            let mut cook = task("acme-i7", "cook", None);
            if let Some(v) = value {
                cook.extra.insert(key.into(), v);
            }
            home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        };
        assert_eq!(fix(), None, "full, no hold: handed over");

        let auto = serde_json::json!({"at": "2026-12-24T14:10:00Z", "why": "load", "auto": true});
        mark(kitchn_core::PAUSED, Some(auto.clone()));
        assert_eq!(fix(), Some(Full::Paused { cooks: 1 }.to_string()));
        mark(crate::pause::PAUSE_ASKED, Some(auto));
        assert_eq!(fix(), Some(Full::Pausing.to_string()));
        mark("", None);
        assert_eq!(fix(), None, "the hold is over");

        let just = crate::load::History {
            paused_at: Some(now_secs()),
            ..Default::default()
        };
        just.save(&home).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(fix(), Some(Full::JustPaused.to_string()));
    }

    #[test]
    fn cancel_drops_what_waits_and_refuses_the_rest() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let refused = |id: &str| {
            cancel(&home, id)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
        };
        fixture(&home, "queued-00e1", 10);
        fixture(&home, "queued-00e2", 20);
        let dropped = cancel(&home, "queued-00e1").unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(dropped.what(), "cook /r/app 41");
        let left: Vec<String> = waiting(&home).into_iter().map(|e| e.id).collect();
        assert_eq!(left, ["queued-00e2"], "only the one named");
        assert!(
            crate::watch::recent_events(&home, 10)
                .iter()
                .any(|e| e.contains("cancelled cook /r/app 41 (queued-00e1)"))
        );
        assert!(refused("queued-00e1").contains("was cancelled already"));

        starting(&home, "queued-00e3", 7);
        assert!(refused("queued-00e3").contains("is starting already"));
        assert!(matches!(
            load(&home, "queued-00e3").map(|e| e.state),
            Ok(State::Starting { pid: 7, .. })
        ));
        let mut e = fixture(&home, "queued-00e4", 40);
        e.state = State::Started {
            at: 41,
            task: TaskId::new("acme-i41").ok(),
        };
        save(&home, &e).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(refused("queued-00e4").contains("started already, as acme-i41"));
        e.state = State::Failed {
            at: 41,
            why: "exit 1".into(),
        };
        save(&home, &e).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(refused("queued-00e4").contains("already failed to start: exit 1"));

        assert!(refused("queued-00ff").contains("nothing queued as queued-00ff"));
        assert!(refused("acme-i41").contains("is not a queued entry's id"));
    }

    #[test]
    fn a_cancel_stands_when_the_log_cannot_be_written() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        fixture(&home, "queued-00e7", 10);
        fs::create_dir(tmp.path().join("watch.log")).unwrap_or_else(|e| unreachable!("{e}"));
        let dropped = cancel(&home, "queued-00e7").unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(dropped.id, "queued-00e7");
        assert!(waiting(&home).is_empty());
    }

    #[test]
    fn an_entry_cancelled_during_a_pass_is_not_started() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        fixture(&home, "queued-00e5", 10);
        let mut second = fixture(&home, "queued-00e6", 20);
        // The pass has listed both; the second is cancelled as the first starts.
        second.state = State::Cancelled { at: 30 };
        let started = admit_waiting(&home, &mut || Ok(()), &mut |_| {
            save(&home, &second)?;
            Ok(7)
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(started, ["queued-00e5"]);
        assert_eq!(
            load(&home, "queued-00e6").map(|e| e.state).ok(),
            Some(State::Cancelled { at: 30 })
        );
    }

    #[test]
    fn a_start_holds_its_slot_while_its_process_runs_however_long() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        // Started hours ago, still running: it keeps counting.
        starting(&home, "queued-00a1", 101);
        settle_ended(&home, &|pid| pid == 101).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            load(&home, "queued-00a1").map(|e| e.state),
            Ok(State::Starting { pid: 101, .. })
        ));
        assert_eq!(
            active(&home, &NoRex).unwrap_or_else(|e| unreachable!("{e}")),
            1
        );
        // Its process gone with nothing left: failed, slot freed.
        settle_ended(&home, &|_| false).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            load(&home, "queued-00a1").map(|e| e.state),
            Ok(State::Failed { why, .. }) if why.contains("without a result")
        ));
        assert_eq!(
            active(&home, &NoRex).unwrap_or_else(|e| unreachable!("{e}")),
            0
        );
    }

    #[test]
    fn a_start_settles_from_what_its_process_left() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        starting(&home, "queued-00b1", 1);
        side(&home, "queued-00b1", "task", "acme-i42\n");
        side(&home, "queued-00b1", "exit", "0");
        starting(&home, "queued-00b2", 2);
        side(&home, "queued-00b2", "exit", "1");
        side(
            &home,
            "queued-00b2",
            "log",
            "starting\nerror: no such issue #9\n",
        );
        starting(&home, "queued-00b3", 3);
        side(&home, "queued-00b3", "task", "acme-i43");
        fixture(&home, "queued-00b4", 14);
        settle_ended(&home, &|_| false).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            load(&home, "queued-00b1").map(|e| e.state),
            Ok(State::Started { task: Some(t), .. }) if t.as_str() == "acme-i42"
        ));
        assert!(matches!(
            load(&home, "queued-00b2").map(|e| e.state),
            Ok(State::Failed { why, .. }) if why == "error: no such issue #9"
        ));
        // Killed before it wrote its exit, after naming its task.
        assert!(matches!(
            load(&home, "queued-00b3").map(|e| e.state),
            Ok(State::Started { task: Some(t), .. }) if t.as_str() == "acme-i43"
        ));
        assert!(
            load(&home, "queued-00b4").is_ok_and(|e| e.waits()),
            "waiting ones stay"
        );
        assert!(!dir(&home).join("queued-00b1.task").exists());
    }

    #[test]
    fn entry_ids_are_checked_and_finished_ones_pruned_after_a_day() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert!(load(&home, "../x").is_err());
        assert!(load(&home, "queued-").is_err());
        assert!(load(&home, "queued-zz").is_err());
        let mut e = fixture(&home, "queued-00aa", 10);
        e.state = State::Started {
            at: 100,
            task: None,
        };
        save(&home, &e).unwrap_or_else(|e| unreachable!("{e}"));
        fixture(&home, "queued-00bb", 20);
        prune(&home, 100 + KEEP_SECS);
        assert_eq!(all(&home).len(), 2, "a day exactly: kept");
        prune(&home, 101 + KEEP_SECS);
        let ids: Vec<String> = all(&home).into_iter().map(|e| e.id).collect();
        assert_eq!(ids, ["queued-00bb"], "waiting entries are never pruned");
    }

    #[test]
    fn wait_follows_a_queued_id_to_its_task() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut e = fixture(&home, "queued-00cc", 10);
        let past = Some(Instant::now());
        assert!(
            resolve(&home, &["queued-00cc".into()], past).is_err(),
            "still waits"
        );
        e.state = State::Started {
            at: 20,
            task: TaskId::new("acme-i41").ok(),
        };
        save(&home, &e).unwrap_or_else(|e| unreachable!("{e}"));
        let got = resolve(&home, &["acme-i1".into(), "queued-00cc".into()], past)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(got, ["acme-i1", "acme-i41"]);
        e.state = State::Failed {
            at: 30,
            why: "exit 1".into(),
        };
        save(&home, &e).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(resolve(&home, &["queued-00cc".into()], None).is_err());
    }

    #[test]
    fn lines_show_what_waits_and_why() {
        let e = Entry {
            id: "queued-00dd".into(),
            kind: Kind::Cook,
            args: vec!["cook".into(), "--agent".into(), "codex".into(), "41".into()],
            task_text: None,
            cwd: "/r".into(),
            env: vec![],
            queued_at: 0,
            state: State::Waiting {
                why: "6 of 6 agents at work".into(),
            },
        };
        // Flag values are kept in the summary; only flags are dropped.
        assert_eq!(
            lines(std::slice::from_ref(&e), 300),
            ["cook codex 41 · waiting 5m · 6 of 6 agents at work (queued-00dd)"]
        );
        let done = Entry {
            state: State::Started { at: 1, task: None },
            ..e
        };
        assert!(lines(&[done], 300).is_empty());
    }
}
