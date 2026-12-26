//! The one way kitchn types a line into a running sous-chef: update notes,
//! context notices, draft-ready notices and memory proposals all go through
//! [`tell_sous`].
//!
//! Each line names its [`Sender`]: the owner, a sous-chef or a task for a
//! message from the house's ledger (typed as "kitchn message <id> from
//! ..."), or kitchn itself for its own lines, which are typed as written.
//!
//! A line is first written to the sous-chef's outbox (`sous/<name>/outbox/
//! <key>.json`), then delivered under its lock when its pane is open and
//! its opening message was seen received: the input line is cleared
//! (Ctrl-U), the line typed and Enter pressed, and only then is the key's
//! marker written (`sous/<name>/delivered/<key>`). A line that cannot go
//! now stays in the outbox, and every ensure and keep-alive sweep drains it
//! the same way. A key is delivered at most once; a line no longer worth
//! saying (a version already received, a proposal decided, a draft
//! replaced, a cook no longer as its notice says) is dropped instead.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::{BlockId, Home, ProposalId, RexCli, TaskId};
use serde::{Deserialize, Serialize};

use crate::changes::{Receipt, Version};
use crate::keepalive::SousLock;
use crate::message::{MessageId, Waits};
use crate::pane_lock::LineLock;
use crate::ready::Said;
use crate::screen::{Busy, Look, Typed};
use crate::sous::Sous;

/// The folder of lines waiting to be delivered.
const OUTBOX: &str = "outbox";

/// The folder of delivered keys.
const DELIVERED: &str = "delivered";

/// The folder of messages being typed: a mark here without one in
/// [`DELIVERED`] means kitchn stopped between typing and recording, so the
/// message may have been typed and is never typed again.
const DELIVERING: &str = "delivering";

/// The folder of keys typed and not seen sent ([`crate::screen::NotSent`]):
/// never typed again, and not delivered.
const UNSENT: &str = "unsent";

/// How long a teller waits for another kitchn holding the sous-chef; past
/// it, the line waits in the outbox for the next drain.
pub const LOCK_PATIENCE: Duration = Duration::from_secs(5);

/// How long a delivered marker is kept: past it, each kind's own record
/// (the announced version, the told ledger, the context run) stops repeats.
const KEEP_DELIVERED: Duration = Duration::from_hours(30 * 24);

/// The longest key value, in bytes.
const MAX_VALUE: usize = 128;

/// How the file name of a run's failure starts.
const RUN_FAILED: &str = "run-failed.";

/// What a line is, and so whether it was already delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// The update note bringing the sous-chef to this version.
    News(Version),
    /// A worker's memory proposal.
    Proposal(ProposalId),
    /// The accepted context, made at this commit, has gone stale.
    ContextStale(String),
    /// A context draft (`<task>@<hash>`) waits for a decision.
    ContextDraft(String),
    /// A one-off line (`kitchn souschef tell` and kitchn's own notices),
    /// unique to its call.
    Line(String),
    /// A message in the house's ledger (`kitchn souschef tell` and
    /// `reply`): typed once, whenever it can be.
    Message(MessageId),
    /// Checks failed on a task's pull request at a head: said once, and
    /// only while the task still names that pull request and head.
    CiFailed {
        /// The cook.
        task: TaskId,
        /// Its pull request.
        pr: u64,
        /// The commit the checks ran on.
        head: String,
    },
    /// A worker's question kitchn filed itself (read from its agent's own
    /// dialog): said once, and only while the question is open.
    Question {
        /// The worker.
        task: TaskId,
        /// The question's number within the task.
        n: u32,
    },
    /// A headless run of `task` failed: said once, and only while the task
    /// is not marked done (`kitchn done`), read again under the line lock
    /// the mark is saved under. Its file is named by `run` alone, as a task's
    /// id may be nearly as long as a file name; the id is kept inside.
    RunFailed {
        /// The task the run worked for.
        task: TaskId,
        /// A fixed-length hash of the task and the run.
        run: String,
    },
    /// A notice about a cook ([`crate::ready`]): said once, and only while
    /// it still holds. Its file and its delivered mark are named by `once`
    /// alone, as a [`Key::once`] line's are; the cook and what was said are
    /// kept inside.
    Cook {
        /// The cook.
        task: TaskId,
        /// What was said of it.
        said: Said,
        /// The hash that names the notice.
        once: String,
    },
}

impl Key {
    /// A stale-context key for the accepted context's commit.
    ///
    /// # Errors
    /// When the commit is not a safe file name.
    pub fn context_stale(commit: &str) -> Result<Self> {
        Ok(Self::ContextStale(checked(commit)?))
    }

    /// A key unique to this call: the time, the process id and a count
    /// within the process (the clock may repeat between two calls).
    #[must_use]
    pub fn line() -> Self {
        static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let n = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self::Line(format!("{nanos}-{}-{n}", std::process::id()))
    }

    /// The key of one board-keeps-exiting incident: a fixed-length hash
    /// of the sous-chef's task and when the incident's first relaunch was,
    /// so it is queued once however often it is retried, for a project of
    /// any name length.
    ///
    /// # Errors
    /// Never in practice: the key is hex digits.
    pub fn board_exits(task: &TaskId, since: u64) -> Result<Self> {
        let digest = fnv1a(format!("{task}\0{since}").as_bytes());
        Ok(Self::Line(checked(&format!("board-exits-{digest:016x}"))?))
    }

    /// The key of the answer to `task`'s questions `ns`: a fixed-length
    /// hash of both, so an answer queued again after a stop keeps one
    /// line, typed once.
    ///
    /// # Errors
    /// Never in practice: the key is hex digits.
    pub fn answer(task: &TaskId, ns: &[u32]) -> Result<Self> {
        let ns: Vec<String> = ns.iter().map(u32::to_string).collect();
        let digest = fnv1a(format!("{task}\0{}", ns.join(",")).as_bytes());
        Ok(Self::Line(checked(&format!("answer-{digest:016x}"))?))
    }

    /// The key of a line said once about `what` (a run's end, a head ready
    /// to land): a fixed-length hash of it, so it is told once however
    /// often it is retried.
    ///
    /// # Errors
    /// Never in practice: the key is hex digits.
    pub fn once(what: &str) -> Result<Self> {
        Ok(Self::Line(once_name(what)?))
    }

    /// The key of the notice that cook `task` is as `said`, told once about
    /// `what` as [`Key::once`] is.
    ///
    /// # Errors
    /// Never in practice: the hash is hex digits.
    pub fn cook(task: &TaskId, said: Said, what: &str) -> Result<Self> {
        Ok(Self::Cook {
            task: task.clone(),
            said,
            once: once_name(what)?,
        })
    }

    /// The key of a failed run of `task`, `what` naming the run (its id,
    /// else its exit file): told once however often it is retried.
    ///
    /// # Errors
    /// Never in practice: the hash is hex digits.
    pub fn run_failed(task: &TaskId, what: &str) -> Result<Self> {
        Ok(Self::RunFailed {
            task: task.clone(),
            run: checked(&format!(
                "{:016x}",
                fnv1a(format!("{task}\0{what}").as_bytes())
            ))?,
        })
    }

    /// The key of the line `queued` in a file named `stem`: a run's failure
    /// keeps its task in the line, a notice about a cook also what it said;
    /// any other key is its name.
    fn of_queued(stem: &str, queued: Option<&Queued>) -> Result<Self> {
        let Some(run) = stem.strip_prefix(RUN_FAILED) else {
            let key = stem.parse()?;
            let about = queued.and_then(|q| q.task.clone().zip(q.said.clone()));
            return Ok(match (key, about) {
                (Self::Line(once), Some((task, said))) => Self::Cook { task, said, once },
                (key, _) => key,
            });
        };
        let task = queued
            .and_then(|q| q.task.clone())
            .ok_or_else(|| anyhow!("it names no task"))?;
        Ok(Self::RunFailed {
            task,
            run: checked(run)?,
        })
    }

    /// The task a queued line keeps because its file name does not.
    fn kept_task(&self) -> Option<&TaskId> {
        match self {
            Self::RunFailed { task, .. } | Self::Cook { task, .. } => Some(task),
            Self::News(_)
            | Self::Proposal(_)
            | Self::ContextStale(_)
            | Self::ContextDraft(_)
            | Self::Line(_)
            | Self::Message(_)
            | Self::CiFailed { .. }
            | Self::Question { .. } => None,
        }
    }

    /// What a queued line says of its cook, kept as its file name does not.
    fn kept_said(&self) -> Option<&Said> {
        match self {
            Self::Cook { said, .. } => Some(said),
            Self::News(_)
            | Self::Proposal(_)
            | Self::ContextStale(_)
            | Self::ContextDraft(_)
            | Self::Line(_)
            | Self::Message(_)
            | Self::CiFailed { .. }
            | Self::RunFailed { .. }
            | Self::Question { .. } => None,
        }
    }

    /// Whether a line under this key waits in the outbox until it is typed,
    /// never riding in a reopened sous-chef's opening message: its
    /// condition is read again right before it is typed.
    #[must_use]
    pub const fn checked_when_typed(&self) -> bool {
        match self {
            Self::RunFailed { .. } | Self::Cook { .. } => true,
            Self::News(_)
            | Self::Proposal(_)
            | Self::ContextStale(_)
            | Self::ContextDraft(_)
            | Self::Line(_)
            | Self::Message(_)
            | Self::CiFailed { .. }
            | Self::Question { .. } => false,
        }
    }

    /// A CI-failure key for `task`'s pull request `pr` at `head`.
    ///
    /// # Errors
    /// When the head is not a safe file name part.
    pub fn ci_failed(task: &TaskId, pr: u64, head: &str) -> Result<Self> {
        let head = checked(head)?;
        if head.contains('@') {
            bail!("{head:?} cannot name a sous-chef message");
        }
        Ok(Self::CiFailed {
            task: task.clone(),
            pr,
            head,
        })
    }

    /// A draft-ready key for a draft's `<task>@<hash>`.
    ///
    /// # Errors
    /// When the name is not a safe file name.
    pub fn context_draft(draft: &impl fmt::Display) -> Result<Self> {
        Ok(Self::ContextDraft(checked(&draft.to_string())?))
    }
}

/// The name of what is said once about `what`: a fixed-length hash of it.
fn once_name(what: &str) -> Result<String> {
    checked(&format!("once-{:016x}", fnv1a(what.as_bytes())))
}

/// 64-bit FNV-1a of `bytes`: stable across builds and Rust releases, unlike
/// the standard hasher, so a key made before an upgrade matches one made
/// after it.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// `value`, when it is a safe file name part.
fn checked(value: &str) -> Result<String> {
    let safe = !value.is_empty()
        && value.len() <= MAX_VALUE
        && !value.starts_with('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'));
    if !safe {
        bail!("{value:?} cannot name a sous-chef message");
    }
    Ok(value.to_owned())
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::News(v) => write!(f, "news.{v}"),
            Self::Proposal(id) => write!(f, "proposal.{}", id.as_str()),
            Self::ContextStale(c) => write!(f, "context-stale.{c}"),
            Self::ContextDraft(d) => write!(f, "context-draft.{d}"),
            Self::Line(id) | Self::Cook { once: id, .. } => write!(f, "line.{id}"),
            Self::Message(id) => write!(f, "message.{id}"),
            Self::CiFailed { task, pr, head } => write!(f, "ci-failed.{task}@{pr}@{head}"),
            Self::Question { task, n } => write!(f, "question.{task}@{n}"),
            Self::RunFailed { run, .. } => write!(f, "{RUN_FAILED}{run}"),
        }
    }
}

/// Every key but a run's failure and a notice about a cook, whose names
/// alone do not say their task ([`Key::of_queued`]).
impl FromStr for Key {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let (kind, value) = s
            .split_once('.')
            .ok_or_else(|| anyhow!("{s:?} is not a sous-chef message key"))?;
        match kind {
            "news" => Ok(Self::News(value.parse()?)),
            "proposal" => Ok(Self::Proposal(ProposalId::new(value)?)),
            "context-stale" => Ok(Self::ContextStale(checked(value)?)),
            "context-draft" => Ok(Self::ContextDraft(checked(value)?)),
            "line" => Ok(Self::Line(checked(value)?)),
            "message" => Ok(Self::Message(MessageId::new(value)?)),
            "ci-failed" => {
                let mut parts = value.splitn(3, '@');
                match (parts.next(), parts.next(), parts.next()) {
                    (Some(task), Some(pr), Some(head)) => {
                        Self::ci_failed(&TaskId::new(task)?, pr.parse()?, head)
                    }
                    _ => bail!("{s:?} is not a sous-chef message key"),
                }
            }
            "question" => match value.split_once('@') {
                Some((task, n)) => Ok(Self::Question {
                    task: TaskId::new(task)?,
                    n: n.parse()?,
                }),
                None => bail!("{s:?} is not a sous-chef message key"),
            },
            _ => bail!("{s:?} is not a sous-chef message key"),
        }
    }
}

/// Which part of kitchn wrote one of its own lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    /// The Rex watcher's batched task events ("kitchn events: ...").
    Watcher,
    /// The heartbeat, the watchdog and their notices.
    Heartbeat,
    /// The update note for a new kitchn version.
    Update,
    /// A worker's memory proposal.
    Memory,
    /// A context draft or a stale context.
    Context,
    /// Checks that failed on a pull request.
    Ci,
    /// A worker's question, or an inspection that waits.
    Board,
    /// A run that failed: retried once, or asked about.
    Incident,
    /// A background job that ended or went quiet.
    Job,
    /// A branch sent back while landing: by the pass, or by its batch's
    /// checks.
    Pass,
    /// A fresh conversation's handoff (`kitchn souschef refresh`).
    Refresh,
    /// A headless run (research, review, inspection) that ended.
    Run,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Watcher => "watcher",
            Self::Heartbeat => "heartbeat",
            Self::Update => "update",
            Self::Memory => "memory",
            Self::Context => "context",
            Self::Ci => "ci",
            Self::Board => "board",
            Self::Incident => "incident",
            Self::Job => "job",
            Self::Pass => "pass",
            Self::Refresh => "refresh",
            Self::Run => "run",
        })
    }
}

impl FromStr for Source {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "watcher" => Ok(Self::Watcher),
            "heartbeat" => Ok(Self::Heartbeat),
            "update" => Ok(Self::Update),
            "memory" => Ok(Self::Memory),
            "context" => Ok(Self::Context),
            "ci" => Ok(Self::Ci),
            "board" => Ok(Self::Board),
            "incident" => Ok(Self::Incident),
            "job" => Ok(Self::Job),
            "pass" => Ok(Self::Pass),
            "refresh" => Ok(Self::Refresh),
            "run" => Ok(Self::Run),
            _ => bail!("{s:?} is not a kitchn source"),
        }
    }
}

/// Who a line for a sous-chef comes from. Only a person's or another
/// agent's message is a ledger message, typed with "message <id> from";
/// kitchn's own lines are typed as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "of", rename_all = "camelCase")]
pub enum Sender {
    /// What the owner typed or answered.
    Owner,
    /// A project's sous-chef.
    SousChef(String),
    /// A worker.
    Task(TaskId),
    /// kitchn itself.
    Kitchn(Source),
}

impl Sender {
    /// Whether `key` may carry a line from this sender: a ledger message
    /// comes from a person or an agent, never from kitchn, and kitchn's
    /// own lines are never ledger messages.
    ///
    /// # Errors
    /// When the key and the sender do not go together.
    pub fn check(&self, key: &Key) -> Result<()> {
        match (self, key) {
            (Self::Kitchn(source), Key::Message(id)) => {
                bail!(
                    "kitchn's {source} line cannot be message {id}: only people and agents send messages"
                )
            }
            (Self::Owner | Self::SousChef(_) | Self::Task(_), Key::Message(_))
            | (
                Self::Owner | Self::SousChef(_) | Self::Task(_) | Self::Kitchn(_),
                Key::News(_)
                | Key::Proposal(_)
                | Key::ContextStale(_)
                | Key::ContextDraft(_)
                | Key::Line(_)
                | Key::CiFailed { .. }
                | Key::RunFailed { .. }
                | Key::Cook { .. }
                | Key::Question { .. },
            ) => Ok(()),
        }
    }
}

impl fmt::Display for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owner => f.write_str("the owner"),
            Self::SousChef(project) => write!(f, "{project}'s sous-chef"),
            Self::Task(task) => write!(f, "task {task}"),
            Self::Kitchn(source) => write!(f, "kitchn's {source}"),
        }
    }
}

/// What became of a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Told {
    /// Typed and entered now.
    Delivered,
    /// Its key was delivered before: nothing typed.
    Already,
    /// It waits in the outbox: the sous-chef is busy, off, closed, its
    /// opening message is not yet seen received, or the locks its last
    /// check needs are busy.
    Queued,
}

impl Told {
    /// Whether the sous-chef has the line.
    #[must_use]
    pub fn reached(self) -> bool {
        match self {
            Self::Delivered | Self::Already => true,
            Self::Queued => false,
        }
    }
}

/// Proof that the caller holds the sous-chef's lock.
pub struct Held<'a> {
    _lock: &'a SousLock,
}

impl<'a> Held<'a> {
    /// The caller's hold on the sous-chef.
    pub fn by(lock: &'a SousLock) -> Self {
        Self { _lock: lock }
    }
}

/// How long the prompt is waited for: the line before may not have left it.
const REDRAW: Duration = Duration::from_secs(2);

/// A line waiting in the outbox.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Queued {
    /// Who it comes from; absent in lines queued before senders were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<Sender>,
    /// The task its key names, when its file name does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task: Option<TaskId>,
    /// What its key says of that task, when it is a notice about a cook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    said: Option<Said>,
    text: String,
    /// When it was queued (UTC, to the millisecond), for the order.
    at: String,
    /// Why the last try did not type it, when its pane was looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    busy: Option<Busy>,
}

/// Tells `sous` the line `text` from `from` under `key`: delivered now
/// when it can be, else kept in its outbox for the next drain.
///
/// # Errors
/// When the key and the sender do not go together ([`Sender::check`]), the
/// sous-chef's folder is a link or outside the house, a record cannot be
/// read or written, or Rex refuses the line (it stays queued).
pub fn tell_sous(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    key: &Key,
    from: &Sender,
    text: &str,
) -> Result<Told> {
    from.check(key)?;
    let dir = own_folder(home, sous)?;
    queue_in(&dir, key, from, text, None)?;
    let Some(lock) = crate::steps::timed(crate::steps::Step::SousLock, || {
        SousLock::take(&dir, LOCK_PATIENCE)
    })?
    else {
        return Ok(Told::Queued);
    };
    let held = Held::by(&lock);
    if let Some(told) = settled(home, sous, &dir, key, &held)? {
        return Ok(told);
    }
    let Some(block) = ready(home, rex, sous)? else {
        return Ok(Told::Queued);
    };
    // A receipt confirmed just now may have made it unneeded.
    if let Some(told) = settled(home, sous, &dir, key, &held)? {
        return Ok(told);
    }
    deliver(home, rex, sous, &dir, &block, key, &held).map_err(Undelivered::into_error)
}

/// Whether `key` waits in `sous`'s outbox.
#[must_use]
pub fn waiting(sous: &Sous<'_>, key: &Key) -> bool {
    sous.dir().join(OUTBOX).join(format!("{key}.json")).exists()
}

/// Why `key` still waits in `sous`'s outbox; `None` when it does not.
///
/// # Errors
/// When the line cannot be read.
pub fn waits_for(sous: &Sous<'_>, key: &Key) -> Result<Option<Waits>> {
    let path = sous.dir().join(OUTBOX).join(format!("{key}.json"));
    Ok(read_queued(&path)?.map(|line| line.busy.into()))
}

/// Update notes waiting in `dir`'s outbox for a build other than `current`.
fn other_news(dir: &Path, current: Version) -> Result<Vec<Key>> {
    let mut keys = queued_keys(dir)?.keys;
    keys.retain(|key| matches!(key, Key::News(v) if *v != current));
    Ok(keys)
}

/// Whether an update note for a build other than `current` waits in
/// `sous`'s outbox.
///
/// # Errors
/// When the outbox cannot be read.
pub fn other_news_waits(sous: &Sous<'_>, current: Version) -> Result<bool> {
    Ok(!other_news(&sous.dir(), current)?.is_empty())
}

/// Drops the update notes waiting in `sous`'s outbox for a build other than
/// `current`, for a caller that holds the sous-chef's lock.
///
/// # Errors
/// When the outbox cannot be read or a note cannot be removed.
pub fn drop_other_news(sous: &Sous<'_>, current: Version, _held: &Held<'_>) -> Result<()> {
    let dir = sous.dir();
    for key in other_news(&dir, current)? {
        remove_if_there(&dir.join(OUTBOX).join(format!("{key}.json")))?;
    }
    Ok(())
}

/// Whether `key` was typed into `sous`'s tab.
#[must_use]
pub fn was_delivered(sous: &Sous<'_>, key: &Key) -> bool {
    sous.dir().join(DELIVERED).join(key.to_string()).exists()
}

/// Keeps `text` from `from` under `key` in `sous`'s outbox without
/// delivering it.
///
/// # Errors
/// When the key and the sender do not go together, the folder is not the
/// house's own or the line cannot be written.
pub fn queue(home: &Home, sous: &Sous<'_>, key: &Key, from: &Sender, text: &str) -> Result<()> {
    from.check(key)?;
    queue_in(&own_folder(home, sous)?, key, from, text, None)
}

/// [`queue`] for a line whose pane was just found `busy`.
///
/// # Errors
/// As [`queue`].
pub fn queue_busy(
    home: &Home,
    sous: &Sous<'_>,
    key: &Key,
    from: &Sender,
    text: &str,
    busy: Option<Busy>,
) -> Result<()> {
    from.check(key)?;
    queue_in(&own_folder(home, sous)?, key, from, text, busy)
}

/// Delivers what waits in `sous`'s outbox, in the order it was queued,
/// when it is free, open and its opening message was received. The number
/// delivered.
///
/// # Errors
/// As [`tell_sous`].
pub fn drain(home: &Home, rex: &RexCli, sous: &Sous<'_>) -> Result<usize> {
    let dir = own_folder(home, sous)?;
    let Some(lock) = crate::steps::timed(crate::steps::Step::SousLock, || {
        SousLock::take(&dir, LOCK_PATIENCE)
    })?
    else {
        return Ok(0);
    };
    drain_held(home, rex, sous, &Held::by(&lock))
}

/// [`drain`] for a caller that holds the sous-chef's lock.
///
/// # Errors
/// As [`tell_sous`].
pub fn drain_held(home: &Home, rex: &RexCli, sous: &Sous<'_>, held: &Held<'_>) -> Result<usize> {
    let dir = own_folder(home, sous)?;
    prune_delivered(&dir)?;
    let Waiting { keys, unread } = queued_keys(&dir)?;
    for why in &unread {
        stays(home, sous, why);
    }
    if keys.is_empty() {
        return Ok(0);
    }
    // Checked first: confirming the opening receipt updates the records
    // that make a line unneeded.
    let mut block = ready(home, rex, sous)?;
    let mut sent = 0;
    for key in &keys {
        match settled(home, sous, &dir, key, held) {
            Ok(Some(_)) => continue,
            Ok(None) => {}
            // It stays queued; the lines after it still go.
            Err(e) => {
                stays(home, sous, &format!("{key}: {e:#}"));
                continue;
            }
        }
        let Some(pane) = &block else { continue };
        match deliver(home, rex, sous, &dir, pane, key, held) {
            Ok(Told::Delivered) => sent += 1,
            Ok(Told::Already) => {}
            // It cannot take this line, nor then the ones after it.
            Ok(Told::Queued) => block = None,
            Err(Undelivered::Line(e)) => stays(home, sous, &format!("{key}: {e:#}")),
            Err(Undelivered::Pane(e)) => return Err(e),
        }
    }
    Ok(sent)
}

/// Says in watch.log, as most drains run where nobody reads their output,
/// which line stays in `sous`'s outbox and why, while the others go.
fn stays(home: &Home, sous: &Sous<'_>, why: &str) {
    let line = format!("a line for {} stays in its outbox: {why}", sous.name());
    if let Err(e) = crate::watch::append_event(home, crate::watch::EventLevel::Warn, &line) {
        eprintln!("kitchn: {line} (not in watch.log: {e:#})");
    }
}

/// Says in watch.log that a notice about `task` leaves `sous`'s outbox
/// untyped, and why.
fn dropped(home: &Home, sous: &Sous<'_>, task: &TaskId, why: &crate::ready::Outdated) {
    let line = format!(
        "a line for {} about {task} is dropped, not typed: {why}",
        sous.name()
    );
    if let Err(e) = crate::watch::append_event(home, crate::watch::EventLevel::Info, &line) {
        eprintln!("kitchn: {line} (not in watch.log: {e:#})");
    }
}

/// How many lines wait in `sous`'s outbox to be typed: not those that do not
/// read, which no drain can type.
///
/// # Errors
/// When the outbox cannot be read.
pub fn lines_waiting(sous: &Sous<'_>) -> Result<usize> {
    Ok(queued_keys(&sous.dir())?.keys.len())
}

/// Types `line` (one of its agent's own slash commands, or a to-do) into
/// `sous`'s pane now, or not at all: it is worth typing only at the moment it
/// was decided, so it is never queued. Nothing is typed when kitchn cannot
/// tell that its agent runs there, nor where any other line would wait.
///
/// # Errors
/// As [`tell_sous`]; the line may then stand in the prompt, unsent.
pub fn type_now(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    line: &str,
    _held: &Held<'_>,
) -> Result<Typed> {
    own_folder(home, sous)?;
    let Some(block) = ready(home, rex, sous)? else {
        return Ok(Typed::Busy(Busy::Closed));
    };
    let agent = crate::sous::task_id(sous.name())?;
    crate::screen::type_message(home, rex, &block, line, &agent)
}

/// The sous-chef's folder, when it is this house's own: neither `sous/`
/// nor it a link, and inside the house once resolved. Created when absent.
fn own_folder(home: &Home, sous: &Sous<'_>) -> Result<PathBuf> {
    let root = home.root().join("sous");
    let dir = sous.dir();
    if !crate::util::own_folder(home, [&root, &dir])? {
        for path in [&root, &dir] {
            match kitchn_core::private::create_dir(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
            }
        }
        // What was made meanwhile is looked at too.
        crate::util::own_folder(home, [&root, &dir])?;
    }
    Ok(dir)
}

fn queue_in(dir: &Path, key: &Key, from: &Sender, text: &str, busy: Option<Busy>) -> Result<()> {
    let folder = dir.join(OUTBOX);
    kitchn_core::private::create_dir_all(&folder)
        .with_context(|| format!("creating {}", folder.display()))?;
    let path = folder.join(format!("{key}.json"));
    // Queued again (a retry): it keeps its place. One that does not read is
    // the same key's line, so it is replaced.
    let at = read_queued(&path)
        .ok()
        .flatten()
        .map_or_else(kitchn_core::now_utc_millis, |q| q.at);
    let line = Queued {
        from: Some(from.clone()),
        task: key.kept_task().cloned(),
        said: key.kept_said().cloned(),
        // Kept on disk and typed into a pane: never with a secret.
        text: kitchn_core::redact(text).into_owned(),
        at,
        busy,
    };
    write_queued(&path, &line)
}

fn write_queued(path: &Path, line: &Queued) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    kitchn_core::private::write(&tmp, serde_json::to_string(line)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

/// Keeps `line` at `path`, with why its pane did not take it.
fn left_waiting(path: &Path, mut line: Queued, busy: Busy) -> Result<Told> {
    if line.busy != Some(busy) {
        line.busy = Some(busy);
        write_queued(path, &line)?;
    }
    Ok(Told::Queued)
}

/// The line at `path`; `None` when there is none.
fn read_queued(path: &Path) -> Result<Option<Queued>> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// What an outbox holds.
#[derive(Debug, Default)]
struct Waiting {
    /// The keys waiting, oldest first.
    keys: Vec<Key>,
    /// The files that do not read or name no key, each with why. They are
    /// left alone.
    unread: Vec<String>,
}

/// What waits in `dir`'s outbox.
fn queued_keys(dir: &Path) -> Result<Waiting> {
    let folder = dir.join(OUTBOX);
    let entries = match fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Waiting::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", folder.display())),
    };
    let mut keyed = Vec::new();
    let mut unread = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("reading {}", folder.display()))?;
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
            continue;
        };
        let queued = match read_queued(&entry.path()) {
            Ok(queued) => queued,
            Err(e) => {
                unread.push(format!("{e:#}"));
                continue;
            }
        };
        match Key::of_queued(stem, queued.as_ref()) {
            Ok(key) => {
                let at = queued.map_or_default(|q| q.at);
                keyed.push((at, stem.to_owned(), key));
            }
            Err(e) => unread.push(format!(
                "{} is not a sous-chef message: {e:#}",
                entry.path().display()
            )),
        }
    }
    keyed.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    Ok(Waiting {
        keys: keyed.into_iter().map(|(_, _, key)| key).collect(),
        unread,
    })
}

/// Under the lock: `Some` when `key` needs no typing (delivered before, or
/// no longer worth saying), its queued line dropped and its kind's record
/// brought up to date; `None` when it still waits.
fn settled(
    home: &Home,
    sous: &Sous<'_>,
    dir: &Path,
    key: &Key,
    _held: &Held<'_>,
) -> Result<Option<Told>> {
    let delivering = dir.join(DELIVERING).join(key.to_string());
    let told = if dir.join(DELIVERED).join(key.to_string()).exists() {
        record(home, sous, key)?;
        remove_if_there(&delivering)?;
        Told::Already
    } else if let Key::Message(id) = key
        && delivering.exists()
    {
        // Typed or not, unknown: said in the ledger, never typed again. The
        // queued line goes before the mark that keeps it from retyping.
        crate::message::uncertain(home, id)?;
        remove_if_there(&dir.join(OUTBOX).join(format!("{key}.json")))?;
        remove_if_there(&delivering)?;
        return Ok(Some(Told::Already));
    } else if dir.join(UNSENT).join(key.to_string()).exists() {
        // Typed, not seen sent: never typed again.
        remove_if_there(&delivering)?;
        Told::Already
    } else if obsolete(home, sous, key)? {
        Told::Already
    } else {
        return Ok(None);
    };
    remove_if_there(&dir.join(OUTBOX).join(format!("{key}.json")))?;
    Ok(Some(told))
}

/// Whether this project's sous-chef agent identifies itself in `block`
/// ([`crate::board_keep`]); anything else waits queued.
fn identified(home: &Home, rex: &RexCli, sous: &Sous<'_>, block: &BlockId) -> bool {
    crate::board_keep::agent(rex, home, sous.name(), Some(block))
        == crate::board_keep::Running::Ours
}

/// The sous-chef's pane, when it is on, open and its opening message was
/// seen received; `None` otherwise.
fn ready(home: &Home, rex: &RexCli, sous: &Sous<'_>) -> Result<Option<BlockId>> {
    if sous.is_off() {
        return Ok(None);
    }
    let Some(block) = sous.meta().and_then(|m| m.block) else {
        return Ok(None);
    };
    if !identified(home, rex, sous, &block) {
        return Ok(None);
    }
    match crate::changes::settle_given(home, rex, sous, Some(&block))? {
        Receipt::Clear => Ok(Some(block)),
        Receipt::Unconfirmed => Ok(None),
    }
}

/// What [`last_look`] found.
enum LastLook {
    /// Still worth saying. What would make it untrue waits for this lock.
    Say(Option<LineLock>),
    /// No longer worth saying.
    Obsolete,
    /// The locks were not free in time: it stays queued.
    Busy,
}

/// Reads a CI alert's pull request and head, or a failed run's done mark,
/// again right before the line is typed: under its task's line lock, which
/// `kitchn attach` and `kitchn done` take too, and the house lock for the
/// read alone. Both are waited for at most `patience` together. A notice
/// about a cook is read again without them: its report and its branch are
/// written under neither.
fn last_look(home: &Home, sous: &Sous<'_>, key: &Key, patience: Duration) -> Result<LastLook> {
    let task = match key {
        Key::CiFailed { task, .. } | Key::RunFailed { task, .. } => task,
        Key::Cook { .. } => {
            return Ok(if obsolete(home, sous, key)? {
                LastLook::Obsolete
            } else {
                LastLook::Say(None)
            });
        }
        Key::News(_)
        | Key::Proposal(_)
        | Key::ContextStale(_)
        | Key::ContextDraft(_)
        | Key::Line(_)
        | Key::Message(_)
        | Key::Question { .. } => return Ok(LastLook::Say(None)),
    };
    let began = Instant::now();
    let Some(lines) = LineLock::take_within(home, task, patience)? else {
        return Ok(LastLook::Busy);
    };
    let Some(_house) = home.try_lock(patience.saturating_sub(began.elapsed()))? else {
        return Ok(LastLook::Busy);
    };
    Ok(if obsolete(home, sous, key)? {
        LastLook::Obsolete
    } else {
        LastLook::Say(Some(lines))
    })
}

/// Why [`deliver`] failed.
enum Undelivered {
    /// Its own files or records: another line may go.
    Line(anyhow::Error),
    /// The pane, or Rex: no other line would go either.
    Pane(anyhow::Error),
}

impl From<anyhow::Error> for Undelivered {
    fn from(e: anyhow::Error) -> Self {
        Self::Line(e)
    }
}

impl Undelivered {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Line(e) | Self::Pane(e) => e,
        }
    }
}

/// Under the lock, with the pane ready: types the queued line and presses
/// Enter when the prompt is empty, then marks the key delivered. A refused
/// call or a covered prompt leaves it queued.
fn deliver(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    dir: &Path,
    block: &BlockId,
    key: &Key,
    _held: &Held<'_>,
) -> Result<Told, Undelivered> {
    let path = dir.join(OUTBOX).join(format!("{key}.json"));
    let Some(line) = read_queued(&path)? else {
        return Ok(Told::Already);
    };
    // A record whose sender cannot go with its key stays queued, untyped.
    if let Some(from) = &line.from {
        from.check(key)
            .with_context(|| format!("{} stays in the outbox", path.display()))?;
    }
    // Again for each line, right before typing: the agent may have exited
    // since the last one.
    if !identified(home, rex, sous, block) {
        return Ok(Told::Queued);
    }
    // Its prompt is empty, or the line waits: typed into a dialog it would
    // answer it, or be lost.
    match crate::screen::free(rex, block, REDRAW).map_err(|e| Undelivered::Pane(e.into()))? {
        Look::Free => {}
        Look::Busy(busy) => return Ok(left_waiting(&path, line, busy)?),
    }
    // Held until the line is marked delivered.
    let _lines = match last_look(home, sous, key, LOCK_PATIENCE)? {
        LastLook::Say(lines) => lines,
        LastLook::Obsolete => {
            remove_if_there(&path)?;
            return Ok(Told::Already);
        }
        LastLook::Busy => return Ok(Told::Queued),
    };
    // A message is marked as being typed first: a run that stops before
    // the delivered mark leaves it uncertain, never typed twice.
    let delivering = match key {
        Key::Message(_) => {
            let marks = dir.join(DELIVERING);
            kitchn_core::private::create_dir_all(&marks)
                .with_context(|| format!("creating {}", marks.display()))?;
            let mark = marks.join(key.to_string());
            kitchn_core::private::write(&mark, format!("{}\n", crate::util::now_utc()))
                .with_context(|| format!("writing {}", mark.display()))?;
            Some(mark)
        }
        Key::News(_)
        | Key::Proposal(_)
        | Key::ContextStale(_)
        | Key::ContextDraft(_)
        | Key::Line(_)
        | Key::CiFailed { .. }
        | Key::RunFailed { .. }
        | Key::Cook { .. }
        | Key::Question { .. } => None,
    };
    let typed = match key {
        Key::Message(_) => {
            let agent = crate::sous::task_id(sous.name())?;
            crate::screen::type_message(home, rex, block, &line.text, &agent)
        }
        Key::News(_)
        | Key::Proposal(_)
        | Key::ContextStale(_)
        | Key::ContextDraft(_)
        | Key::Line(_)
        | Key::CiFailed { .. }
        | Key::RunFailed { .. }
        | Key::Cook { .. }
        | Key::Question { .. } => crate::screen::type_line(home, rex, block, &line.text),
    };
    let at = match typed {
        Ok(Typed::Entered { at }) => at,
        // Not typed, so it may go again.
        Ok(Typed::Busy(busy)) => {
            if let Some(mark) = &delivering {
                remove_if_there(mark)?;
            }
            return Ok(left_waiting(&path, line, busy)?);
        }
        // Typed, not seen sent: kept from typing again, and not delivered.
        Err(e) if e.downcast_ref::<crate::screen::NotSent>().is_some() => {
            unsent(home, dir, key, &path, delivering.as_deref())?;
            return Err(Undelivered::Pane(e));
        }
        Err(e) => {
            if let Some(mark) = &delivering {
                remove_if_there(mark)?;
            }
            return Err(Undelivered::Pane(e));
        }
    };
    let marks = dir.join(DELIVERED);
    kitchn_core::private::create_dir_all(&marks)
        .with_context(|| format!("creating {}", marks.display()))?;
    let mark = marks.join(key.to_string());
    kitchn_core::private::write(&mark, format!("{at}\n"))
        .with_context(|| format!("writing {}", mark.display()))?;
    remove_if_there(&path)?;
    if let Some(mark) = &delivering {
        remove_if_there(mark)?;
    }
    record(home, sous, key)?;
    Ok(Told::Delivered)
}

/// Keeps `key`, typed into the pane and not seen sent, from being typed
/// again: its unsent mark, its queued line at `path` and its being-typed
/// mark gone; a message is uncertain in the ledger, not delivered.
fn unsent(
    home: &Home,
    dir: &Path,
    key: &Key,
    path: &Path,
    delivering: Option<&Path>,
) -> Result<()> {
    let marks = dir.join(UNSENT);
    kitchn_core::private::create_dir_all(&marks)
        .with_context(|| format!("creating {}", marks.display()))?;
    let mark = marks.join(key.to_string());
    kitchn_core::private::write(&mark, format!("{}\n", crate::util::now_utc()))
        .with_context(|| format!("writing {}", mark.display()))?;
    if let Key::Message(id) = key {
        crate::message::uncertain(home, id)?;
    }
    remove_if_there(path)?;
    if let Some(mark) = delivering {
        remove_if_there(mark)?;
    }
    Ok(())
}

/// Brings the kind's own record up to date with a delivered key.
fn record(home: &Home, sous: &Sous<'_>, key: &Key) -> Result<()> {
    match key {
        Key::News(v) => crate::changes::mark_announced(sous, *v),
        Key::Proposal(id) => {
            crate::memory::mark_told_ids(home, sous.name(), std::slice::from_ref(id))
        }
        // Typed already: a ledger it cannot update leaves the outbox's own
        // mark, which the listing reads.
        Key::Message(id) => {
            let mark = sous.dir().join(DELIVERED).join(key.to_string());
            let typed_at =
                fs::read_to_string(&mark).with_context(|| format!("reading {}", mark.display()))?;
            crate::message::record_delivered(home, id, typed_at.trim());
            Ok(())
        }
        // The heartbeat records these when it finds the key delivered.
        Key::ContextStale(_)
        | Key::ContextDraft(_)
        | Key::Line(_)
        | Key::CiFailed { .. }
        | Key::RunFailed { .. }
        | Key::Cook { .. }
        | Key::Question { .. } => Ok(()),
    }
}

/// Whether the line no longer needs saying. A notice about a cook that is
/// dropped is said in watch.log, with why.
fn obsolete(home: &Home, sous: &Sous<'_>, key: &Key) -> Result<bool> {
    match key {
        Key::News(v) => Ok(crate::changes::announced(sous).is_some_and(|told| told >= *v)),
        Key::Proposal(id) => {
            let memory = crate::memory::open(home, sous.name())?;
            Ok(!memory.untold()?.iter().any(|p| p.id == *id))
        }
        Key::ContextStale(commit) => {
            let memory = crate::memory::open(home, sous.name())?;
            let current = memory.context()?.is_some_and(|c| c.draft.commit == *commit);
            let run = memory.context_run()?;
            // A run or a draft on its way replaces the notice.
            Ok(!current
                || run.task.is_some()
                || memory.context_draft()?.is_some()
                || run.told_stale.as_deref() == Some(commit))
        }
        // Said once, whenever it can be.
        Key::Line(_) | Key::Message(_) => Ok(false),
        // Superseded once the task names another pull request or head, or
        // is gone. A record that cannot be read keeps the line queued.
        Key::CiFailed { task, pr, head } => match home.load(task) {
            Ok(m) => Ok(!m.is_open()
                || m.pr != Some(*pr)
                || m.extra_str("ci_head").as_deref() != Some(head.as_str())),
            Err(kitchn_core::Error::NoTask(_)) => Ok(true),
            Err(e) => Err(anyhow::Error::new(e)
                .context(format!("reading {task} for its CI alert: it stays queued"))),
        },
        // Marked done meanwhile, or gone: its run's end is not a failure to
        // tell. A record that cannot be read keeps the line queued.
        Key::RunFailed { task, .. } => match home.load(task) {
            Ok(m) => Ok(m.done.is_some()),
            Err(kitchn_core::Error::NoTask(_)) => Ok(true),
            Err(e) => Err(anyhow::Error::new(e).context(format!(
                "reading {task} for its run's failure: it stays queued"
            ))),
        },
        Key::Cook { task, said, .. } => {
            let why = crate::ready::outdated(home, task, said);
            if let Some(why) = &why {
                dropped(home, sous, task, why);
            }
            Ok(why.is_some())
        }
        // Answered meanwhile: nothing to say. A record that cannot be read
        // keeps the line queued.
        Key::Question { task, n } => {
            let open = kitchn_core::questions_checked(home, task)
                .with_context(|| format!("reading {task}'s questions: Q{n} stays queued"))?
                .iter()
                .any(|q| q.n == *n && q.is_open());
            Ok(!open)
        }
        Key::ContextDraft(name) => {
            let memory = crate::memory::open(home, sous.name())?;
            Ok(memory
                .context_draft()?
                .is_none_or(|d| d.key().to_string() != *name))
        }
    }
}

/// Removes delivered and unsent markers older than [`KEEP_DELIVERED`].
fn prune_delivered(dir: &Path) -> Result<()> {
    prune(&dir.join(DELIVERED))?;
    prune(&dir.join(UNSENT))
}

/// Removes the markers in `folder` older than [`KEEP_DELIVERED`].
fn prune(folder: &Path) -> Result<()> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", folder.display())),
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age > KEEP_DELIVERED);
        if old {
            remove_if_there(&entry.path())?;
        }
    }
    Ok(())
}

fn remove_if_there(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::{Changes, Moment, Notes};
    use crate::sous::SousMeta;

    const NOTES: &str =
        "# What's new\n\nIntro.\n\n## 0.4.0\n\n- Cooks ping.\n\n## 0.3.0\n\n- Usage.\n";

    fn v(s: &str) -> Version {
        s.parse().unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// The sender of a line under `key` in these tests: the owner for a
    /// ledger message, else kitchn's heartbeat.
    fn sender(key: &Key) -> Sender {
        match key {
            Key::Message(_) => Sender::Owner,
            Key::News(_)
            | Key::Proposal(_)
            | Key::ContextStale(_)
            | Key::ContextDraft(_)
            | Key::Line(_)
            | Key::CiFailed { .. }
            | Key::Question { .. } => Sender::Kitchn(Source::Heartbeat),
            Key::RunFailed { .. } | Key::Cook { .. } => Sender::Kitchn(Source::Run),
        }
    }

    /// [`super::tell_sous`] from [`sender`].
    fn tell_sous(
        home: &Home,
        rex: &RexCli,
        sous: &Sous<'_>,
        key: &Key,
        text: &str,
    ) -> Result<Told> {
        super::tell_sous(home, rex, sous, key, &sender(key), text)
    }

    /// [`super::queue`] from [`sender`].
    fn queue(home: &Home, sous: &Sous<'_>, key: &Key, text: &str) -> Result<()> {
        super::queue(home, sous, key, &sender(key), text)
    }

    /// A house and a fake `rex` whose panes are open and take every line,
    /// unless `cases` says otherwise first.
    fn house(dir: &Path, cases: &str) -> (Home, RexCli) {
        let home = Home::new(dir.join("home"));
        ok(fs::create_dir_all(home.root()).map_err(anyhow::Error::from));
        let rex = crate::test_rex::script(
            dir,
            &format!(
                "{cases}\n{}\n  'block inspect'*|send*) exit 0 ;;",
                crate::test_rex::AGENT_RUNNING
            ),
        );
        (home, rex)
    }

    fn sous_chef<'a>(home: &'a Home, name: &str, block: Option<&str>) -> Sous<'a> {
        let sous = Sous::new(home, name);
        ok(sous.save(&SousMeta {
            name: name.into(),
            block: block.and_then(|b| BlockId::new(b).ok()),
            ..SousMeta::default()
        }));
        // Its agent's own record: pid 5, the arm's.
        if let Some(b) = block {
            crate::test_rex::agent_said(home, name, b);
        }
        sous
    }

    fn calls(dir: &Path) -> String {
        crate::test_rex::calls(dir)
    }

    fn news() -> Key {
        Key::News(v("0.4.0"))
    }

    #[test]
    fn an_answer_key_is_the_same_for_the_same_questions_only() {
        let task = |t: &str| ok(TaskId::new(t).map_err(anyhow::Error::from));
        let key = |t: &str, ns: &[u32]| ok(Key::answer(&task(t), ns));
        assert_eq!(key("shop-sous", &[1]), key("shop-sous", &[1]));
        assert_ne!(key("shop-sous", &[1]), key("shop-sous", &[2]));
        assert_ne!(key("shop-sous", &[1, 2]), key("shop-sous", &[12]));
        assert_ne!(key("shop-sous", &[1]), key("cafe-sous", &[1]));
        assert_ne!(key("shop-sous", &[]), key("shop-sous", &[1]));
    }

    #[test]
    fn keys_round_trip_and_unsafe_names_are_refused() {
        for key in [
            news(),
            Key::Proposal(ok(ProposalId::new("0a-1f").map_err(anyhow::Error::from))),
            ok(Key::context_stale("abc123")),
            ok(Key::context_draft(&"shop-context-1@0123456789abcdef")),
            Key::line(),
            ok(Key::answer(
                &ok(TaskId::new("shop-sous").map_err(anyhow::Error::from)),
                &[3, 4],
            )),
            ok(Key::ci_failed(
                &ok(TaskId::new("shop-i7").map_err(anyhow::Error::from)),
                42,
                "d4349a69aa",
            )),
            Key::Question {
                task: ok(TaskId::new("shop-i7").map_err(anyhow::Error::from)),
                n: 3,
            },
        ] {
            assert_eq!(ok(key.to_string().parse::<Key>()), key);
        }
        for bad in [
            "",
            "news",
            "other.x",
            "proposal.zz",
            "context-stale.a/b",
            "context-stale..x",
            "ci-failed.shop-i7@42",
            "ci-failed.shop-i7@x@d4349a69aa",
            "ci-failed.shop/i7@42@d4349a69aa",
            "ci-failed.shop-i7@42@a@b",
            "question.shop-i7",
            "question.shop-i7@x",
            "question.shop/i7@3",
            "run-failed.00ff",
        ] {
            assert!(bad.parse::<Key>().is_err(), "{bad:?} parsed");
        }
        assert!(Key::context_stale("../up").is_err());
        assert!(Key::context_draft(&"").is_err());
        assert_ne!(Key::line(), Key::line(), "unique per call");
    }

    #[test]
    fn a_filed_question_is_typed_once_and_only_while_it_is_open() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let mut task: kitchn_core::TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "shop-i7", "role": "cook", "repo": "acme/shop", "root": "/r",
            "agent": "claude"
        }))
        .map_err(anyhow::Error::from));
        ok(home.save(&task).map_err(anyhow::Error::from));
        for text in ["Which base?", "Run the e2e tests?"] {
            ok(
                kitchn_core::ask(&home, &mut task, kitchn_core::Asking::text(text), "t1")
                    .map_err(anyhow::Error::from),
            );
        }
        let key = |n| Key::Question {
            task: task.id.clone(),
            n,
        };
        // Q1 is answered before its line goes out: dropped, never typed.
        ok(queue(&home, &shop, &key(1), "Q1 line"));
        {
            let held = ok(home.lock().map_err(anyhow::Error::from));
            let claimed = ok(kitchn_core::claim_answer(
                &home,
                &held,
                &task.id,
                kitchn_core::Pick::One(1),
                "main",
                "sous-chef",
                "t2",
            )
            .map_err(anyhow::Error::from));
            ok(
                kitchn_core::answer_delivered(&home, &held, &task.id, &claimed)
                    .map_err(anyhow::Error::from),
            );
        }
        assert_eq!(ok(drain(&home, &rex, &shop)), 0);
        // Q2, told twice (a look that retried it): typed once.
        assert_eq!(
            ok(tell_sous(&home, &rex, &shop, &key(2), "Q2 line")),
            Told::Delivered
        );
        assert_eq!(
            ok(tell_sous(&home, &rex, &shop, &key(2), "Q2 line")),
            Told::Already
        );
        let sent = calls(tmp.path());
        assert!(!sent.contains("Q1 line"), "{sent}");
        assert_eq!(sent.matches("Q2 line").count(), 1, "{sent}");
    }

    #[test]
    fn a_ci_failure_is_typed_only_while_its_task_names_that_pr_and_head() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let task: kitchn_core::TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "shop-i7", "role": "cook", "repo": "acme/shop", "root": "/r",
            "agent": "claude", "pr": 42, "ci_head": "aaaa"
        }))
        .map_err(anyhow::Error::from));
        assert_eq!(task.extra_str("ci_head").as_deref(), Some("aaaa"));
        ok(home.save(&task).map_err(anyhow::Error::from));
        let key = |pr, head| ok(Key::ci_failed(&task.id, pr, head));

        // Queued for #42 at aaaa; the task moved to #43 before delivery.
        ok(queue(&home, &shop, &key(42, "aaaa"), "CI failed on PR #42"));
        ok(home
            .update(&task.id, |m| m.pr = Some(43))
            .map_err(anyhow::Error::from));
        assert_eq!(ok(drain(&home, &rex, &shop)), 0);
        assert!(!calls(tmp.path()).contains("CI failed"));
        assert!(
            !shop
                .dir()
                .join("outbox/ci-failed.shop-i7@42@aaaa.json")
                .exists()
        );

        // A head the task no longer has is dropped too; the current one goes.
        ok(home
            .update(&task.id, |m| {
                m.extra.insert("ci_head".into(), "bbbb".into());
            })
            .map_err(anyhow::Error::from));
        assert_eq!(
            ok(tell_sous(&home, &rex, &shop, &key(43, "aaaa"), "old head")),
            Told::Already
        );
        assert_eq!(
            ok(tell_sous(
                &home,
                &rex,
                &shop,
                &key(43, "bbbb"),
                "CI failed on PR #43"
            )),
            Told::Delivered
        );
        let sent = calls(tmp.path());
        assert!(!sent.contains("old head"), "{sent}");
        assert!(sent.contains("CI failed on PR #43"), "{sent}");
    }

    /// A cook `shop-i7` on pull request 42, its checks read at `aaaa`.
    fn ci_cook(home: &Home) -> kitchn_core::TaskMeta {
        let task: kitchn_core::TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "shop-i7", "role": "cook", "repo": "acme/shop", "root": "/r",
            "agent": "claude", "pr": 42, "ci_head": "aaaa"
        }))
        .map_err(anyhow::Error::from));
        ok(home.save(&task).map_err(anyhow::Error::from));
        task
    }

    #[test]
    fn a_pr_attached_while_a_ci_alert_waits_for_the_house_lock_drops_it() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let task = ci_cook(&home);
        let key = ok(Key::ci_failed(&task.id, 42, "aaaa"));
        let held = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            // `kitchn attach` holds the house lock while it saves PR #43.
            scope.spawn(|| {
                let lock = ok(home.lock().map_err(anyhow::Error::from));
                held.wait();
                std::thread::sleep(Duration::from_millis(300));
                ok(home
                    .update_held(&lock, &task.id, |m| m.pr = Some(43))
                    .map_err(anyhow::Error::from));
            });
            held.wait();
            assert_eq!(
                ok(tell_sous(&home, &rex, &shop, &key, "CI failed on PR #42")),
                Told::Already
            );
        });
        assert!(
            !calls(tmp.path()).contains("CI failed"),
            "{}",
            calls(tmp.path())
        );
    }

    /// An inspection `shop-i7-inspect-1` and the key of its run's failure.
    fn inspection(home: &Home) -> (kitchn_core::TaskMeta, Key) {
        let task: kitchn_core::TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "shop-i7-inspect-1", "role": "inspector", "repo": "acme/shop",
            "root": "/r", "agent": "codex"
        }))
        .map_err(anyhow::Error::from));
        ok(home.save(&task).map_err(anyhow::Error::from));
        let key = ok(Key::run_failed(&task.id, "shop-i7-inspect-1#1"));
        (task, key)
    }

    #[test]
    fn a_run_failure_of_a_task_with_a_long_id_is_queued_checked_and_typed() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (mut task, short) = inspection(&home);
        // Two ids of 220 bytes that differ only in their last one.
        let mut long = |last: &str| {
            let id = format!("{}{last}", "a".repeat(219));
            task.id = ok(TaskId::new(&id).map_err(anyhow::Error::from));
            ok(home.save(&task).map_err(anyhow::Error::from));
            let key = ok(Key::run_failed(&task.id, "run#1"));
            (task.id.clone(), key)
        };
        let (marked, marked_key) = long("b");
        let (_, open_key) = long("c");
        assert_ne!(marked_key.to_string(), open_key.to_string());
        assert_eq!(marked_key.to_string().len(), short.to_string().len());
        ok(queue(&home, &shop, &marked_key, "first failed"));
        ok(queue(&home, &shop, &open_key, "second failed"));
        // Read back from the outbox, each key names its whole task.
        let keys = ok(queued_keys(&shop.dir())).keys;
        assert_eq!(keys.len(), 2);
        assert!(keys.contains(&marked_key) && keys.contains(&open_key));
        ok(crate::done::mark(&home, &marked, "stopped by hand").map(drop));
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        let sent = calls(tmp.path());
        assert!(!sent.contains("first failed"), "{sent}");
        assert!(sent.contains("second failed"), "{sent}");
        assert_eq!(ok(lines_waiting(&shop)), 0);
    }

    #[test]
    fn a_queued_run_failure_that_names_no_task_is_left_and_never_typed() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (_, key) = inspection(&home);
        let outbox = shop.dir().join(OUTBOX);
        ok(fs::create_dir_all(&outbox).map_err(anyhow::Error::from));
        ok(fs::write(
            outbox.join(format!("{key}.json")),
            r#"{"text":"it failed","at":"2026-12-24T13:22:20.000Z"}"#,
        )
        .map_err(anyhow::Error::from));
        assert_eq!(ok(drain(&home, &rex, &shop)), 0);
        assert!(waiting(&shop, &key));
        assert!(!calls(tmp.path()).contains("it failed"));
    }

    #[test]
    fn a_run_failure_queued_before_its_task_is_marked_done_is_never_typed() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (task, key) = inspection(&home);
        ok(queue(&home, &shop, &key, "kitchn: inspection failed"));
        ok(crate::done::mark(&home, &task.id, "stopped by hand").map(drop));
        assert_eq!(ok(drain(&home, &rex, &shop)), 0);
        assert!(!calls(tmp.path()).contains("inspection failed"));
        assert!(!waiting(&shop, &key));
        // Told again after the mark: dropped, not typed.
        assert_eq!(
            ok(tell_sous(
                &home,
                &rex,
                &shop,
                &key,
                "kitchn: inspection failed"
            )),
            Told::Already
        );
        assert!(!calls(tmp.path()).contains("inspection failed"));
    }

    #[test]
    fn a_run_failure_is_typed_while_its_task_is_not_marked_done() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (_, key) = inspection(&home);
        assert_eq!(
            ok(tell_sous(
                &home,
                &rex,
                &shop,
                &key,
                "kitchn: inspection failed"
            )),
            Told::Delivered
        );
        assert!(calls(tmp.path()).contains("kitchn: inspection failed"));
    }

    #[test]
    fn a_done_mark_saved_between_the_first_read_and_the_house_lock_drops_a_run_failure() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (task, key) = inspection(&home);
        ok(queue(&home, &shop, &key, "kitchn: inspection failed"));
        // The steps of `tell_sous`, with `kitchn done` between them.
        let dir = ok(own_folder(&home, &shop));
        let lock = ok(SousLock::take(&dir, LOCK_PATIENCE)).unwrap_or_else(|| unreachable!());
        let held = Held::by(&lock);
        let block = ok(ready(&home, &rex, &shop)).unwrap_or_else(|| unreachable!());
        let (first_read, was_read) = std::sync::mpsc::channel();
        let (locked, is_locked) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let (home, id) = (&home, &task.id);
            scope.spawn(move || {
                ok(was_read.recv().map_err(anyhow::Error::from));
                let house = ok(home.lock().map_err(anyhow::Error::from));
                ok(locked.send(()).map_err(anyhow::Error::from));
                ok(home
                    .update_held(&house, id, |m| {
                        m.done = Some(kitchn_core::MarkedDone {
                            at: "2026-12-24T13:22:20Z".into(),
                            why: "stopped by hand".into(),
                        });
                    })
                    .map_err(anyhow::Error::from));
            });
            // Not marked yet: the first read lets the line through.
            assert_eq!(ok(settled(home, &shop, &dir, &key, &held)), None);
            ok(first_read.send(()).map_err(anyhow::Error::from));
            // `kitchn done` has the house lock: delivery waits for it.
            ok(is_locked.recv().map_err(anyhow::Error::from));
            assert_eq!(
                ok(deliver(home, &rex, &shop, &dir, &block, &key, &held)
                    .map_err(Undelivered::into_error)),
                Told::Already
            );
        });
        assert!(!calls(tmp.path()).contains("inspection failed"));
        assert!(!waiting(&shop, &key));
    }

    #[test]
    fn a_task_marked_done_while_its_run_failure_is_typed_waits_for_it() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), &crate::test_rex::slow_enter(tmp.path()));
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (task, key) = inspection(&home);
        let done = || {
            let meta = ok(home.load(&task.id).map_err(anyhow::Error::from));
            meta.done.is_some()
        };
        std::thread::scope(|scope| {
            let told = scope.spawn(|| tell_sous(&home, &rex, &shop, &key, "inspection failed"));
            // Past its last check, at its Enter.
            crate::test_rex::typing(tmp.path());
            let marked = scope.spawn(|| {
                ok(crate::done::mark(&home, &task.id, "stopped by hand").map(drop));
                was_delivered(&shop, &key)
            });
            std::thread::sleep(Duration::from_millis(300));
            assert!(!done(), "marked done under its failure");
            // The house itself is free meanwhile.
            assert!(matches!(home.try_lock(Duration::ZERO), Ok(Some(_))));
            crate::test_rex::let_go(tmp.path());
            assert!(matches!(told.join(), Ok(Ok(Told::Delivered))));
            assert!(marked.join().unwrap_or(false), "marked first");
        });
        assert!(done());
    }

    #[test]
    fn a_run_failure_or_ci_alert_stays_queued_while_the_locks_are_busy() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (task, key) = inspection(&home);
        let cook = ci_cook(&home);
        let ci = ok(Key::ci_failed(&cook.id, 42, "aaaa"));
        let short = Duration::from_millis(100);
        let busy = |key: &Key| matches!(last_look(&home, &shop, key, short), Ok(LastLook::Busy));
        // Another kitchn keeps the house for longer than the line waits.
        let house = ok(home.lock().map_err(anyhow::Error::from));
        std::thread::scope(|scope| {
            let told = scope.spawn(|| tell_sous(&home, &rex, &shop, &key, "inspection failed"));
            let looks = scope.spawn(|| busy(&key) && busy(&ci));
            assert!(looks.join().unwrap_or(false));
            assert!(matches!(told.join(), Ok(Ok(Told::Queued))));
        });
        drop(house);
        assert!(waiting(&shop, &key));
        // So does a line on its way to the task.
        let lines = ok(LineLock::take(&home, &task.id));
        assert!(busy(&key));
        drop(lines);
        assert!(!calls(tmp.path()).contains("inspection failed"));
        // Free again: the next sweep types it.
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(calls(tmp.path()).contains("inspection failed"));
    }

    #[test]
    fn a_run_failure_whose_task_cannot_be_read_stays_queued() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (task, key) = inspection(&home);
        ok(queue(&home, &shop, &key, "kitchn: inspection failed"));
        let meta = home.task_dir(&task.id).join("meta.json");
        ok(fs::write(&meta, "{ not json").map_err(anyhow::Error::from));
        assert_eq!(ok(drain(&home, &rex, &shop)), 0);
        assert!(waiting(&shop, &key));
        assert!(!calls(tmp.path()).contains("inspection failed"));
        ok(home.save(&task).map_err(anyhow::Error::from));
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(calls(tmp.path()).contains("kitchn: inspection failed"));
    }

    #[test]
    fn a_pr_attached_while_a_ci_alert_is_typed_waits_for_it() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), &crate::test_rex::slow_enter(tmp.path()));
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let task = ci_cook(&home);
        let key = ok(Key::ci_failed(&task.id, 42, "aaaa"));
        let pr = || ok(home.load(&task.id).map_err(anyhow::Error::from)).pr;
        std::thread::scope(|scope| {
            let told = scope.spawn(|| tell_sous(&home, &rex, &shop, &key, "CI failed on PR #42"));
            // Past its last check, at its Enter.
            crate::test_rex::typing(tmp.path());
            let attached = scope.spawn(|| {
                ok(crate::ci::attach_in(&home, &task.id, 43));
                was_delivered(&shop, &key)
            });
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(pr(), Some(42), "attached under the alert");
            crate::test_rex::let_go(tmp.path());
            assert!(matches!(told.join(), Ok(Ok(Told::Delivered))));
            assert!(attached.join().unwrap_or(false), "attached first");
        });
        assert_eq!(pr(), Some(43));
    }

    #[test]
    fn a_ci_alert_whose_task_cannot_be_read_stays_queued() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let task = ci_cook(&home);
        let key = ok(Key::ci_failed(&task.id, 42, "aaaa"));
        ok(queue(&home, &shop, &key, "CI failed on PR #42"));
        ok(queue(&home, &shop, &news(), "later line"));
        let meta = home.task_dir(&task.id).join("meta.json");
        ok(fs::write(&meta, "{ not json").map_err(anyhow::Error::from));

        // The unreadable one waits; the line after it still goes.
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(shop.dir().join(format!("outbox/{key}.json")).exists());
        assert!(!calls(tmp.path()).contains("CI failed"));
        assert!(calls(tmp.path()).contains("later line"));

        ok(home.save(&task).map_err(anyhow::Error::from));
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(calls(tmp.path()).contains("CI failed on PR #42"));
    }

    #[test]
    fn a_line_is_typed_entered_then_marked_once() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));

        assert_eq!(
            ok(tell_sous(&home, &rex, &shop, &news(), "hello")),
            Told::Delivered
        );
        let sent = calls(tmp.path());
        let at = |s: &str| sent.find(s).unwrap_or(usize::MAX);
        assert!(!sent.contains("ctrl+u"), "nothing to clear: {sent}");
        assert!(
            at("send -s block:1 -b block:1 hello") < at(" enter"),
            "{sent}"
        );
        assert!(shop.dir().join("delivered/news.0.4.0").exists());
        assert!(!shop.dir().join("outbox/news.0.4.0.json").exists());
        assert_eq!(crate::changes::announced(&shop), Some(v("0.4.0")));

        // The same key again types nothing.
        assert_eq!(
            ok(tell_sous(&home, &rex, &shop, &news(), "hello")),
            Told::Already
        );
        assert_eq!(calls(tmp.path()), sent);
    }

    #[test]
    fn a_covered_prompt_keeps_every_line_queued_and_untyped() {
        let card = include_str!("../tests/fixtures/screens/claude-announcement.txt");
        let shown = [
            format!("  capture*) cat <<'CARD'\n{card}\nCARD\nexit 0 ;;"),
            crate::test_rex::unsent("a line the owner is writing"),
        ];
        for screen in shown {
            let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
            let (home, rex) = house(tmp.path(), &screen);
            let shop = sous_chef(&home, "shop", Some("block:1"));
            assert_eq!(
                ok(tell_sous(&home, &rex, &shop, &Key::line(), "one")),
                Told::Queued
            );
            ok(queue(&home, &shop, &Key::line(), "two"));
            assert_eq!(ok(drain(&home, &rex, &shop)), 0);
            assert!(!calls(tmp.path()).contains("send"), "{screen}");
            // Its prompt is empty again: both, in order.
            let (_, rex) = house(tmp.path(), "");
            assert_eq!(ok(drain(&home, &rex, &shop)), 2);
            let sent = calls(tmp.path());
            assert!(
                sent.find("block:1 one") < sent.find("block:1 two"),
                "{sent}"
            );
        }
    }

    #[test]
    fn a_line_typed_and_not_seen_sent_is_never_typed_again() {
        let prompt = crate::test_rex::PROMPT;
        let draft = prompt.replace("❯\u{a0}\n", "❯\u{a0}hello\n");
        for refused in [true, false] {
            let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
            let d = tmp.path().display();
            ok(fs::write(tmp.path().join("prompt"), prompt).map_err(anyhow::Error::from));
            ok(fs::write(tmp.path().join("draft"), &draft).map_err(anyhow::Error::from));
            // The prompt shows the line once it is typed, until an Enter
            // the agent never takes, or Rex refuses.
            let enter = if refused { "exit 1" } else { "exit 0" };
            let cases = format!(
                "  capture*) if [ -e '{d}/typed' ]; then cat '{d}/draft'; else cat '{d}/prompt'; fi; exit 0 ;;\n  'send -s block:1 -b block:1 hello') touch '{d}/typed'; exit 0 ;;\n  *' enter') {enter} ;;"
            );
            let (home, rex) = house(tmp.path(), &cases);
            let shop = sous_chef(&home, "shop", Some("block:1"));
            let Err(e) = tell_sous(&home, &rex, &shop, &news(), "hello") else {
                unreachable!("a line not seen sent is not delivered");
            };
            assert!(
                e.downcast_ref::<crate::screen::NotSent>().is_some(),
                "{e:#}"
            );
            assert!(!shop.dir().join("delivered/news.0.4.0").exists());
            assert!(shop.dir().join("unsent/news.0.4.0").exists());
            assert!(!shop.dir().join("outbox/news.0.4.0.json").exists());
            assert_eq!(crate::changes::announced(&shop), None);
            // Told again with its prompt empty: nothing is typed.
            let (_, rex) = house(tmp.path(), "");
            let before = calls(tmp.path()).matches("block:1 hello").count();
            assert_eq!(
                ok(tell_sous(&home, &rex, &shop, &news(), "hello")),
                Told::Already
            );
            assert_eq!(calls(tmp.path()).matches("block:1 hello").count(), before);
        }
    }

    #[test]
    fn lines_wait_for_the_opening_message_then_drain_in_order() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        ok(crate::changes::mark_announced(&shop, v("0.3.0")));
        let changes = ok(Changes::parse(NOTES));
        ok(Notes::gather(&home, &shop, Moment::Start, &changes, v("0.4.0")).record_given(&shop));

        let stale = ok(Key::context_stale("c1"));
        let draft = ok(Key::context_draft(&"shop-context-1@0123456789abcdef"));
        // Not typed over an opening message its agent has not run.
        ok(queue(&home, &shop, &draft, "second"));
        std::thread::sleep(Duration::from_millis(5));
        ok(queue(&home, &shop, &stale, "third"));
        assert_eq!(ok(drain(&home, &rex, &shop)), 0);
        assert!(
            !calls(tmp.path()).contains("send -s"),
            "{}",
            calls(tmp.path())
        );

        // Its first turn ends: drained oldest first, once.
        // A turn ending after the notes were given (to the millisecond).
        crate::changes::turn_after_the_notes(&home, &shop);
        let order = |c: &str| {
            c.lines()
                .filter_map(|l| l.strip_prefix("send -s block:1 -b block:1 "))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        // No context in memory: the draft and stale notices are obsolete.
        assert_eq!(ok(drain(&home, &rex, &shop)), 0);
        assert_eq!(order(&calls(tmp.path())), [] as [String; 0]);
        assert_eq!(ok(queued_keys(&shop.dir())).keys, [] as [Key; 0]);

        // Two live lines are delivered in the order they were queued.
        ok(queue(&home, &shop, &Key::News(v("0.5.0")), "first"));
        std::thread::sleep(Duration::from_millis(5));
        ok(queue(&home, &shop, &Key::News(v("0.6.0")), "later"));
        assert_eq!(ok(drain(&home, &rex, &shop)), 2);
        assert_eq!(order(&calls(tmp.path())), vec!["first", "later"]);
        assert_eq!(ok(drain(&home, &rex, &shop)), 0);
    }

    #[test]
    fn a_note_its_opening_message_gave_is_not_typed_once_received() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        ok(crate::changes::mark_announced(&shop, v("0.3.0")));
        let changes = ok(Changes::parse(NOTES));
        // Queued while it was off, then given again in its opening message.
        ok(queue(&home, &shop, &news(), "kitchn 0.4.0 is installed"));
        ok(Notes::gather(&home, &shop, Moment::Start, &changes, v("0.4.0")).record_given(&shop));
        // A turn ending after the notes were given (to the millisecond).
        crate::changes::turn_after_the_notes(&home, &shop);

        // Telling confirms the receipt, which records the version: dropped.
        assert_eq!(
            ok(tell_sous(
                &home,
                &rex,
                &shop,
                &news(),
                "kitchn 0.4.0 is installed"
            )),
            Told::Already
        );
        assert!(
            !calls(tmp.path()).contains("send -s"),
            "{}",
            calls(tmp.path())
        );
        assert_eq!(crate::changes::announced(&shop), Some(v("0.4.0")));
        assert_eq!(ok(queued_keys(&shop.dir())).keys, [] as [Key; 0]);
    }

    fn message_key() -> Key {
        Key::Message(ok(MessageId::new("ab12cd")))
    }

    #[test]
    fn a_message_comes_from_a_person_or_agent_and_never_from_kitchn() {
        let task = ok(TaskId::new("shop-i7").map_err(anyhow::Error::from));
        for person in [
            Sender::Owner,
            Sender::SousChef("shop".into()),
            Sender::Task(task),
        ] {
            ok(person.check(&message_key()));
            ok(person.check(&Key::line()));
        }
        for source in [
            Source::Watcher,
            Source::Heartbeat,
            Source::Update,
            Source::Memory,
            Source::Context,
            Source::Ci,
            Source::Board,
            Source::Incident,
            Source::Job,
            Source::Pass,
            Source::Refresh,
            Source::Run,
        ] {
            let kitchn = Sender::Kitchn(source);
            ok(kitchn.check(&Key::line()));
            ok(kitchn.check(&news()));
            let err = kitchn
                .check(&message_key())
                .err()
                .map_or_default(|e| e.to_string());
            assert!(
                err.contains("only people and agents send messages"),
                "{err}"
            );
            assert_eq!(ok(source.to_string().parse::<Source>()), source);
        }
        assert!("owner".parse::<Source>().is_err());
        assert!("".parse::<Source>().is_err());
    }

    #[test]
    fn each_sender_names_itself() {
        let task = ok(TaskId::new("shop-i7").map_err(anyhow::Error::from));
        assert_eq!(Sender::Owner.to_string(), "the owner");
        assert_eq!(
            Sender::SousChef("mill".into()).to_string(),
            "mill's sous-chef"
        );
        assert_eq!(Sender::Task(task).to_string(), "task shop-i7");
        assert_eq!(
            Sender::Kitchn(Source::Watcher).to_string(),
            "kitchn's watcher"
        );
    }

    #[test]
    fn a_kitchn_line_is_typed_as_written_and_queued_with_its_sender() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let line = "kitchn events: inspection shop-i9 started";
        let watcher = Sender::Kitchn(Source::Watcher);
        assert_eq!(
            ok(super::tell_sous(
                &home,
                &rex,
                &shop,
                &Key::line(),
                &watcher,
                line
            )),
            Told::Delivered
        );
        let sent = calls(tmp.path());
        assert!(sent.contains(&format!("-b block:1 {line}")), "{sent}");
        assert!(!sent.contains("kitchn message"), "{sent}");
        assert!(!sent.contains("the owner"), "{sent}");

        // Kept with its sender while it waits.
        let closed = sous_chef(&home, "closed", None);
        let key = Key::line();
        assert_eq!(
            ok(super::tell_sous(&home, &rex, &closed, &key, &watcher, line)),
            Told::Queued
        );
        let path = closed.dir().join(format!("outbox/{key}.json"));
        let queued = ok(read_queued(&path)).unwrap_or_else(|| unreachable!("not queued"));
        assert_eq!(queued.from, Some(watcher));
        assert_eq!(queued.text, line);
    }

    #[test]
    fn a_queued_line_is_kept_and_typed_without_its_secret() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let watcher = Sender::Kitchn(Source::Watcher);
        let line = "kitchn jobs: serve failed: GITHUB_TOKEN=abc123 is not valid";
        let closed = sous_chef(&home, "closed", None);
        let key = Key::line();
        assert_eq!(
            ok(super::tell_sous(&home, &rex, &closed, &key, &watcher, line)),
            Told::Queued
        );
        let path = closed.dir().join(format!("outbox/{key}.json"));
        let raw = fs::read_to_string(&path).unwrap_or_default();
        assert!(!raw.contains("abc123"), "{raw}");
        let open = sous_chef(&home, "shop", Some("block:1"));
        assert_eq!(
            ok(super::tell_sous(
                &home,
                &rex,
                &open,
                &Key::line(),
                &watcher,
                line
            )),
            Told::Delivered
        );
        let sent = calls(tmp.path());
        assert!(
            sent.contains("GITHUB_TOKEN=[redacted] is not valid"),
            "{sent}"
        );
        assert!(!sent.contains("abc123"), "{sent}");
    }

    #[test]
    fn a_kitchn_line_under_a_message_key_is_refused_and_never_typed() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let watcher = Sender::Kitchn(Source::Watcher);
        assert!(super::tell_sous(&home, &rex, &shop, &message_key(), &watcher, "x").is_err());
        assert!(super::queue(&home, &shop, &message_key(), &watcher, "x").is_err());
        assert!(
            !shop
                .dir()
                .join("outbox")
                .join("message.ab12cd.json")
                .exists()
        );

        // A record that pairs them anyway stays queued, untyped.
        let outbox = shop.dir().join("outbox");
        ok(fs::create_dir_all(&outbox).map_err(anyhow::Error::from));
        let forged = Queued {
            from: Some(watcher),
            task: None,
            said: None,
            text: "forged".into(),
            at: "2026-12-21T00:00:00.000Z".into(),
            busy: None,
        };
        ok(fs::write(
            outbox.join("message.ab12cd.json"),
            ok(serde_json::to_string(&forged).map_err(anyhow::Error::from)),
        )
        .map_err(anyhow::Error::from));
        // The line after it still goes.
        ok(queue(&home, &shop, &news(), "later line"));
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(calls(tmp.path()).contains("later line"));
        assert!(!calls(tmp.path()).contains("forged"));
        assert!(watch_log(&home).contains("message.ab12cd"));
        assert!(outbox.join("message.ab12cd.json").exists());
    }

    fn watch_log(home: &Home) -> String {
        fs::read_to_string(home.root().join("watch.log")).unwrap_or_default()
    }

    #[test]
    fn a_file_that_does_not_read_stays_named_and_the_other_lines_go() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let outbox = shop.dir().join("outbox");
        // One the system refuses to read, one torn.
        ok(fs::create_dir_all(outbox.join("line.odd-1.json")).map_err(anyhow::Error::from));
        let torn = outbox.join("line.torn-1.json");
        ok(fs::write(&torn, "{ torn").map_err(anyhow::Error::from));
        ok(queue(&home, &shop, &news(), "later line"));
        assert_eq!(ok(lines_waiting(&shop)), 1, "only what can be typed");

        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(calls(tmp.path()).contains("later line"));
        assert!(outbox.join("line.odd-1.json").exists());
        assert!(torn.exists());
        let log = watch_log(&home);
        for name in ["line.odd-1.json", "line.torn-1.json"] {
            assert!(log.contains(name), "{name}: {log}");
        }
        // Nothing else waits: nothing more is typed.
        let typed = calls(tmp.path()).matches("later line").count();
        assert_eq!(ok(drain(&home, &rex, &shop)), 0);
        assert_eq!(calls(tmp.path()).matches("later line").count(), typed);

        // Queued again under its key, the torn one is whole and goes.
        let key = ok("line.torn-1".parse::<Key>());
        ok(queue(&home, &shop, &key, "whole again"));
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(calls(tmp.path()).contains("whole again"));
    }

    #[test]
    fn a_line_whose_mark_cannot_be_written_lets_the_next_one_go() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        ok(queue(&home, &shop, &message_key(), "first message"));
        std::thread::sleep(Duration::from_millis(5));
        ok(queue(&home, &shop, &news(), "later line"));
        // Its being-typed mark has nowhere to go.
        ok(fs::write(shop.dir().join(DELIVERING), "").map_err(anyhow::Error::from));

        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(calls(tmp.path()).contains("later line"));
        assert!(!calls(tmp.path()).contains("first message"));
        assert!(waiting(&shop, &message_key()));
        assert!(watch_log(&home).contains("message.ab12cd"));
    }

    #[test]
    fn a_rex_that_refuses_a_line_ends_the_drain() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "  'send -s'*) exit 1 ;;");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        ok(queue(&home, &shop, &Key::line(), "first line"));
        std::thread::sleep(Duration::from_millis(5));
        ok(queue(&home, &shop, &news(), "later line"));
        assert!(drain(&home, &rex, &shop).is_err());
        assert!(!calls(tmp.path()).contains("later line"));
        assert_eq!(ok(lines_waiting(&shop)), 2, "both wait");
    }

    /// Cook `shop-i7`, its report saying `outcome`, and its report's file.
    fn reporting_cook(home: &Home, outcome: &str) -> (TaskId, PathBuf) {
        let wt = home.root().join("wt");
        ok(fs::create_dir_all(&wt).map_err(anyhow::Error::from));
        let task: kitchn_core::TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "shop-i7", "role": "cook", "repo": "acme/shop", "root": "/r",
            "agent": "claude", "worktree": wt
        }))
        .map_err(anyhow::Error::from));
        ok(home.save(&task).map_err(anyhow::Error::from));
        let report = wt.join(kitchn_core::COOK_REPORT);
        ok(fs::write(&report, format!("Outcome: {outcome}\n")).map_err(anyhow::Error::from));
        (task.id, report)
    }

    #[test]
    fn a_notice_that_no_longer_holds_is_dropped_and_the_newer_one_goes() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (task, _) = reporting_cook(&home, "blocked");
        let ready = Said::Ready {
            head: "a".repeat(40),
        };
        let old = ok(Key::cook(&task, ready, "ready"));
        let newer = ok(Key::cook(&task, Said::Blocked, "blocked"));
        ok(queue(&home, &shop, &old, "it is ready"));
        ok(queue(&home, &shop, &newer, "it is blocked"));
        // Read back from the outbox, each key says what its line said.
        let keys = ok(queued_keys(&shop.dir())).keys;
        assert!(keys.contains(&old) && keys.contains(&newer), "{keys:?}");

        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        let sent = calls(tmp.path());
        assert!(!sent.contains("it is ready"), "{sent}");
        assert!(sent.contains("it is blocked"), "{sent}");
        assert_eq!(ok(lines_waiting(&shop)), 0);
        // Dropped is not told: were it true again, it would go.
        assert!(!was_delivered(&shop, &old) && was_delivered(&shop, &newer));
        let log = watch_log(&home);
        assert_eq!(log.matches("is dropped, not typed").count(), 1, "{log}");
        assert!(
            log.contains(
                "a line for shop about shop-i7 is dropped, not typed: its report says it is blocked"
            ),
            "{log}"
        );
    }

    #[test]
    fn a_notice_is_read_again_right_before_it_is_typed() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (task, report) = reporting_cook(&home, "blocked");
        let key = ok(Key::cook(&task, Said::Blocked, "blocked"));
        ok(queue(&home, &shop, &key, "it is blocked"));
        // The steps of `tell_sous`, with a new report between them.
        let dir = ok(own_folder(&home, &shop));
        let lock = ok(SousLock::take(&dir, LOCK_PATIENCE)).unwrap_or_else(|| unreachable!());
        let held = Held::by(&lock);
        assert_eq!(ok(settled(&home, &shop, &dir, &key, &held)), None);
        ok(fs::write(&report, "Outcome: done\n").map_err(anyhow::Error::from));
        let block = ok(BlockId::new("block:1").map_err(anyhow::Error::from));
        assert_eq!(
            ok(deliver(&home, &rex, &shop, &dir, &block, &key, &held)
                .map_err(Undelivered::into_error)),
            Told::Already
        );
        assert!(!calls(tmp.path()).contains("it is blocked"));
        assert!(!waiting(&shop, &key) && !was_delivered(&shop, &key));
    }

    #[test]
    fn a_notice_whose_cook_cannot_be_read_is_typed() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (task, _) = reporting_cook(&home, "done");
        let key = ok(Key::cook(&task, Said::Blocked, "blocked"));
        ok(fs::write(home.task_dir(&task).join("meta.json"), "{ torn")
            .map_err(anyhow::Error::from));
        assert_eq!(
            ok(tell_sous(&home, &rex, &shop, &key, "it is blocked")),
            Told::Delivered
        );
        assert!(calls(tmp.path()).contains("it is blocked"));
    }

    #[test]
    fn a_notice_kitchn_0_0_2_queued_is_typed_and_told_once() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let (task, _) = reporting_cook(&home, "done");
        // As 0.0.2 wrote it: its file names the hash and nothing else does.
        let outbox = shop.dir().join(OUTBOX);
        ok(fs::create_dir_all(&outbox).map_err(anyhow::Error::from));
        ok(fs::write(
            outbox.join("line.once-0f9d9fdeb24de7f4.json"),
            r#"{"from":{"kind":"kitchn","of":"run"},"text":"it is blocked","at":"2026-12-25T00:00:00.000Z"}"#,
        )
        .map_err(anyhow::Error::from));
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(calls(tmp.path()).contains("it is blocked"));
        // The same notice, from this version, is one told before.
        let key = ok(Key::cook(&task, Said::Blocked, "blocked\0shop-i7\0x"));
        assert_eq!(key.to_string(), "line.once-0f9d9fdeb24de7f4");
        assert_eq!(
            key.to_string(),
            ok(Key::once("blocked\0shop-i7\0x")).to_string()
        );
        assert!(was_delivered(&shop, &key));
    }

    #[test]
    fn a_line_queued_before_senders_were_kept_still_goes() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let outbox = shop.dir().join("outbox");
        ok(fs::create_dir_all(&outbox).map_err(anyhow::Error::from));
        ok(fs::write(
            outbox.join("line.old-1.json"),
            r#"{"text":"kitchn heartbeat: older","at":"2026-12-20T00:00:00.000Z"}"#,
        )
        .map_err(anyhow::Error::from));
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        assert!(calls(tmp.path()).contains("kitchn heartbeat: older"));
    }

    #[test]
    fn a_closed_or_off_sous_chef_keeps_the_line_queued() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let closed = sous_chef(&home, "closed", None);
        assert_eq!(
            ok(tell_sous(&home, &rex, &closed, &news(), "x")),
            Told::Queued
        );
        let off = sous_chef(&home, "off", Some("block:2"));
        ok(fs::write(off.dir().join("off"), "").map_err(anyhow::Error::from));
        assert_eq!(ok(tell_sous(&home, &rex, &off, &news(), "x")), Told::Queued);
        assert!(!calls(tmp.path()).contains("send"), "{}", calls(tmp.path()));
        assert!(off.dir().join("outbox/news.0.4.0.json").exists());

        // Turned on again: the next drain delivers it.
        ok(fs::remove_file(off.dir().join("off")).map_err(anyhow::Error::from));
        assert_eq!(ok(drain(&home, &rex, &off)), 1);
    }

    #[test]
    fn nothing_is_typed_without_the_agent_identifying_itself() {
        for process in [
            // Rex restored the pane as a bare login shell.
            r#"echo '{"child":{"pid":7,"name":"login"},"foreground":{"pid":8,"name":"zsh","argv0":"-zsh"}}'; exit 0"#,
            // A report that says nothing either way.
            "echo '{}'; exit 0",
            // Rex could not describe the pane, though it has it.
            "exit 1",
            // An editor started from the sous-chef's pane, or another
            // agent: not the pid its hooks recorded.
            r#"echo '{"foreground":{"pid":9,"name":"vim"}}'; exit 0"#,
            r#"echo '{"foreground":{"pid":12,"name":"claude"}}'; exit 0"#,
        ] {
            let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
            let (home, rex) = house(tmp.path(), &format!("  'block call'*process) {process} ;;"));
            let shop = sous_chef(&home, "shop", Some("block:1"));
            assert_eq!(
                ok(tell_sous(&home, &rex, &shop, &news(), "x")),
                Told::Queued,
                "{process}"
            );
            assert!(!calls(tmp.path()).contains("send"), "{}", calls(tmp.path()));
            assert!(shop.dir().join("outbox/news.0.4.0.json").exists());
        }
    }

    #[test]
    fn each_line_checks_the_agent_again_right_before_it_is_typed() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        // The agent is there for the first two looks (ready, then the
        // first line), then exits and leaves the restored shell.
        let count = tmp.path().join("looks");
        let (home, rex) = house(
            tmp.path(),
            &format!(
                r#"  'block call'*process) n=$(cat '{c}' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{c}'; if [ $n -le 2 ]; then echo '{{"foreground":{{"pid":5,"name":"claude"}}}}'; else echo '{{"foreground":{{"pid":8,"name":"zsh","argv0":"-zsh"}}}}'; fi; exit 0 ;;"#,
                c = count.display()
            ),
        );
        let shop = sous_chef(&home, "shop", Some("block:1"));
        ok(queue(&home, &shop, &Key::line(), "first"));
        ok(queue(&home, &shop, &Key::line(), "second"));
        assert_eq!(ok(drain(&home, &rex, &shop)), 1);
        let typed: Vec<String> = calls(tmp.path())
            .lines()
            .filter(|l| l.starts_with("send "))
            .map(str::to_owned)
            .collect();
        assert_eq!(typed.len(), 1, "{typed:?}");
        assert_eq!(
            fs::read_dir(shop.dir().join(OUTBOX)).map_or(0, Iterator::count),
            1,
            "the second stays queued"
        );
    }

    #[test]
    fn a_board_exits_key_names_its_incident() {
        let task = ok(TaskId::new("shop-sous").map_err(anyhow::Error::from));
        let key = ok(Key::board_exits(&task, 1000));
        assert_eq!(key, ok(Key::board_exits(&task, 1000)), "stable");
        assert_eq!(ok(key.to_string().parse::<Key>()), key);
        assert_ne!(ok(Key::board_exits(&task, 2000)), key);
        // Fixed length, whatever the project's name.
        let long =
            ok(TaskId::new(&format!("{}-sous", "a".repeat(101))).map_err(anyhow::Error::from));
        let long = ok(Key::board_exits(&long, u64::MAX));
        assert_eq!(long.to_string().len(), key.to_string().len());
        assert_eq!(key.to_string().len(), "line.board-exits-".len() + 16);
    }

    #[test]
    fn a_key_another_kitchn_delivered_is_not_typed_again() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let shop = sous_chef(&home, "shop", Some("block:1"));
        let stale = ok(Key::context_stale("c1"));
        // Another heartbeat delivered it after this one decided to tell.
        ok(fs::create_dir_all(shop.dir().join(DELIVERED)).map_err(anyhow::Error::from));
        ok(
            fs::write(shop.dir().join(DELIVERED).join(stale.to_string()), "")
                .map_err(anyhow::Error::from),
        );
        assert_eq!(
            ok(tell_sous(&home, &rex, &shop, &stale, "stale")),
            Told::Already
        );
        assert_eq!(calls(tmp.path()), "");
        assert_eq!(ok(queued_keys(&shop.dir())).keys, [] as [Key; 0]);
    }

    #[test]
    fn a_linked_folder_is_refused_before_anything_is_written() {
        let tmp = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home, rex) = house(tmp.path(), "");
        let other = Home::new(tmp.path().join("other"));
        let theirs = sous_chef(&other, "theirs", Some("block:7"));
        ok(fs::create_dir_all(home.root().join("sous")).map_err(anyhow::Error::from));
        ok(
            std::os::unix::fs::symlink(theirs.dir(), home.root().join("sous/theirs"))
                .map_err(anyhow::Error::from),
        );
        let linked = Sous::new(&home, "theirs");
        let err = tell_sous(&home, &rex, &linked, &news(), "x")
            .err()
            .map(|e| e.to_string());
        assert!(
            err.as_deref().is_some_and(|e| e.contains("is a link")),
            "{err:?}"
        );

        // A linked sous/ is refused the same way.
        let tmp2 = ok(tempfile::tempdir().map_err(anyhow::Error::from));
        let (home2, rex2) = house(tmp2.path(), "");
        ok(
            std::os::unix::fs::symlink(other.root().join("sous"), home2.root().join("sous"))
                .map_err(anyhow::Error::from),
        );
        let through = Sous::new(&home2, "theirs");
        assert!(tell_sous(&home2, &rex2, &through, &news(), "x").is_err());
        assert!(drain(&home2, &rex2, &through).is_err());

        assert_eq!(calls(tmp.path()), "");
        assert_eq!(calls(tmp2.path()), "");
        let written: Vec<_> = ok(fs::read_dir(theirs.dir()).map_err(anyhow::Error::from))
            .filter_map(std::result::Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(written, vec![std::ffi::OsString::from("meta.json")]);
    }
}
