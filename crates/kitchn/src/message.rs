//! Messages between sous-chefs, tasks and the owner: `kitchn souschef tell`,
//! `reply` and `messages`.
//!
//! Each message is a record in the house's ledger (`messages/<id>.json`)
//! with a short id. A message for a sous-chef goes through its outbox
//! ([`crate::outbox`]) under the key `message.<id>`, so it is typed at most
//! once; a reply to a task is typed into the task's pane under the house
//! lock. A message counts as read once the receiving agent starts a turn
//! after it was typed: its `UserPromptSubmit` hook (`kitchn hook prompt`)
//! records the turn. A reply to it counts too, for an agent started
//! without that hook.

use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::{Home, RexCli, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::keepalive::SousLock;
use crate::orders::{Given, Line, Turn, Weight};
use crate::outbox::{Key, Sender};
use crate::screen::{Busy, Look};
use crate::sous::{Delivery, Sous};

/// The ledger's folder under the house.
const LEDGER: &str = "messages";

/// The folder, under the ledger, of each agent's last turn start.
const TURNS: &str = "turns";

/// How long a writer waits for the ledger.
const LEDGER_PATIENCE: Duration = Duration::from_secs(5);

/// How long the prompt hook waits for the ledger: hooks have 5 seconds.
const HOOK_PATIENCE: Duration = Duration::from_secs(1);

/// How long a message is kept.
const KEEP: Duration = Duration::from_hours(30 * 24);

/// The longest message, in bytes.
const MAX_TEXT: usize = 2000;

/// A message id's length.
const ID_LEN: usize = 6;

/// The characters of a message id.
const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// How many ids are tried before giving up on a free one.
const ID_TRIES: u64 = 16;

/// A message's id: six lowercase letters or digits.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MessageId(String);

impl MessageId {
    /// The id `s`, when it is one.
    ///
    /// # Errors
    /// When `s` is not six lowercase letters or digits.
    pub fn new(s: &str) -> Result<Self> {
        if s.len() == ID_LEN && s.bytes().all(|b| ALPHABET.contains(&b)) {
            Ok(Self(s.to_owned()))
        } else {
            bail!("{s:?} is not a message id (six lowercase letters or digits)")
        }
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// An id drawn from `seed`.
    fn drawn(seed: u64) -> Self {
        let mut n = mix(seed);
        let mut s = String::with_capacity(ID_LEN);
        for _ in 0..ID_LEN {
            let at = usize::try_from(n % 36).unwrap_or_default();
            s.push(ALPHABET.get(at).map_or('0', |b| char::from(*b)));
            n /= 36;
        }
        Self(s)
    }
}

/// splitmix64: spreads close seeds (one call after another) apart.
const fn mix(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl fmt::Display for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for MessageId {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Self::new(s)
    }
}

impl TryFrom<String> for MessageId {
    type Error = anyhow::Error;
    fn try_from(s: String) -> Result<Self> {
        Self::new(&s)
    }
}

impl From<MessageId> for String {
    fn from(id: MessageId) -> Self {
        id.0
    }
}

/// Who sends or receives a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Party {
    /// The owner, from a terminal of their own: nothing to reply into.
    Owner,
    /// A project's sous-chef.
    Sous {
        /// The project's name.
        project: String,
    },
    /// A worker.
    Task {
        /// Its id.
        task: TaskId,
    },
}

impl Party {
    /// Who runs with `KR_TASK` set to `kr_task` (none or empty: the owner).
    ///
    /// # Errors
    /// When `kr_task` names no sous-chef or task this house knows: it is
    /// no one's authority.
    pub fn caller(home: &Home, kr_task: Option<&str>) -> Result<Self> {
        let Some(t) = kr_task.filter(|t| !t.is_empty()) else {
            return Ok(Self::Owner);
        };
        if let Some(m) = crate::sous::of_task(home, t) {
            return Ok(Self::Sous { project: m.name });
        }
        let task = TaskId::new(t).with_context(|| format!("KR_TASK {t:?} is not a task id"))?;
        match home.load(&task) {
            Ok(_) => Ok(Self::Task { task }),
            Err(kitchn_core::Error::NoTask(_)) => {
                bail!(
                    "KR_TASK {t:?} names no task kitchn knows: run it from a kitchn tab or your own terminal"
                )
            }
            Err(e) => Err(e).with_context(|| format!("reading task {t}")),
        }
    }

    /// The task its agent runs as, when it has a pane.
    fn task(&self) -> Option<TaskId> {
        match self {
            Self::Owner => None,
            Self::Sous { project } => crate::sous::task_id(project).ok(),
            Self::Task { task } => Some(task.clone()),
        }
    }
}

impl From<&Party> for Sender {
    fn from(party: &Party) -> Self {
        match party {
            Party::Owner => Self::Owner,
            Party::Sous { project } => Self::SousChef(project.clone()),
            Party::Task { task } => Self::Task(task.clone()),
        }
    }
}

impl fmt::Display for Party {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owner => f.write_str("the owner"),
            Self::Sous { project } => write!(f, "{project}'s sous-chef"),
            Self::Task { task } => write!(f, "task {task}"),
        }
    }
}

/// What became of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Waiting in the receiver's outbox.
    Queued,
    /// Typed into the receiver's pane.
    Delivered,
    /// The receiver started a turn after it was typed.
    Read,
    /// kitchn stopped between typing it and recording it: it may have been
    /// typed, and is never typed again.
    Uncertain,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Queued => "queued",
            Self::Delivered => "delivered",
            Self::Read => "read",
            Self::Uncertain => "uncertain",
        })
    }
}

/// A message's record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    /// Its id.
    pub id: MessageId,
    /// The sender.
    pub from: Party,
    /// The receiver.
    pub to: Party,
    /// What it says, on one line.
    pub text: String,
    /// When it was sent (UTC, to the millisecond).
    pub sent_at: String,
    /// The message it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<MessageId>,
    /// Just before its Enter was pressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed_at: Option<String>,
    /// When it was typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<String>,
    /// When the receiver started a turn after it was typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<String>,
    /// When a drain found it marked as being typed but never recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertain_at: Option<String>,
}

impl Message {
    /// The line typed into the receiver's pane.
    fn line(&self) -> String {
        let kitchn = crate::launch::kitchn_exe();
        match &self.reply_to {
            Some(to) => format!(
                "kitchn reply {} to message {to} from {}: {}",
                self.id, self.from, self.text
            ),
            None if self.from.task().is_some() => format!(
                "kitchn message {} from {}: {} (reply with: {kitchn} souschef reply {} \"<text>\")",
                self.id, self.from, self.text, self.id
            ),
            None => format!(
                "kitchn message {} from {}: {}",
                self.id, self.from, self.text
            ),
        }
    }
}

/// The house's message ledger.
struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    /// The ledger of `home`, created when absent; refused when it is a link.
    fn open(home: &Home) -> Result<Self> {
        let dir = home.root().join(LEDGER);
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_symlink() => {
                bail!(
                    "{} is a link: kitchn keeps no messages through it",
                    dir.display()
                )
            }
            Ok(m) if !m.is_dir() => bail!("{} is not a folder", dir.display()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                kitchn_core::private::create_dir_all(&dir)
                    .with_context(|| format!("creating {}", dir.display()))?;
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
        }
        Ok(Self { dir })
    }

    /// The ledger's lock, waiting up to `patience`.
    fn lock(&self, patience: Duration) -> Result<SousLock> {
        SousLock::take(&self.dir, patience)?.ok_or_else(|| {
            anyhow!(
                "the message ledger ({}) stayed busy for {}s: try again in a moment",
                self.dir.display(),
                patience.as_secs()
            )
        })
    }

    fn path(&self, id: &MessageId) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// A new record under a free id.
    fn create(
        &self,
        from: Party,
        to: Party,
        text: String,
        reply_to: Option<MessageId>,
    ) -> Result<Message> {
        // Kept on disk and typed into a pane: never with a secret.
        let redacted = match kitchn_core::redact(&text) {
            std::borrow::Cow::Owned(redacted) => Some(redacted),
            std::borrow::Cow::Borrowed(_) => None,
        };
        let text = redacted.unwrap_or(text);
        let _lock = self.lock(LEDGER_PATIENCE)?;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let seed = now.as_secs().wrapping_mul(1_000_000_007)
            ^ u64::from(now.subsec_nanos())
            ^ u64::from(std::process::id()).rotate_left(32);
        for n in 0..ID_TRIES {
            let id = MessageId::drawn(seed.wrapping_add(n));
            let path = self.path(&id);
            match kitchn_core::private::options()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
            }
            let at = kitchn_core::now_utc_millis();
            let message = Message {
                id,
                from,
                to,
                text,
                sent_at: at,
                reply_to,
                typed_at: None,
                delivered_at: None,
                read_at: None,
                uncertain_at: None,
            };
            self.save(&message)?;
            return Ok(message);
        }
        bail!("no free message id after {ID_TRIES} tries")
    }

    fn load(&self, id: &MessageId) -> Result<Option<Message>> {
        let path = self.path(id);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn save(&self, message: &Message) -> Result<()> {
        let path = self.path(&message.id);
        let tmp = self.dir.join(format!("{}.json.tmp", message.id));
        kitchn_core::private::write(&tmp, serde_json::to_string_pretty(message)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
    }

    fn remove(&self, id: &MessageId) -> Result<()> {
        let path = self.path(id);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }

    /// Every record kept, oldest first; delivered or read records past
    /// [`KEEP`] are removed (a queued or uncertain one stays) and
    /// unreadable ones skipped. The caller holds the lock.
    fn all(&self, home: &Home, _lock: &SousLock) -> Result<Vec<Message>> {
        let entries =
            fs::read_dir(&self.dir).with_context(|| format!("reading {}", self.dir.display()))?;
        let now = SystemTime::now();
        let mut all = Vec::new();
        for entry in entries {
            let entry = entry.with_context(|| format!("reading {}", self.dir.display()))?;
            let path = entry.path();
            let Some(id) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".json"))
                .and_then(|n| MessageId::new(n).ok())
            else {
                continue;
            };
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|age| age > KEEP);
            let Ok(Some(m)) = self.load(&id) else {
                continue;
            };
            let settled = match state_of(home, &m) {
                State::Delivered | State::Read => true,
                State::Queued | State::Uncertain => false,
            };
            if old && settled {
                self.remove(&id)?;
                continue;
            }
            all.push(m);
        }
        all.sort_by(|a, b| (&a.sent_at, a.id.as_str()).cmp(&(&b.sent_at, b.id.as_str())));
        Ok(all)
    }

    fn turn_path(&self, task: &TaskId) -> PathBuf {
        self.dir.join(TURNS).join(task.as_str())
    }

    /// When `task`'s agent last started a turn.
    fn last_turn(&self, task: &TaskId) -> Option<String> {
        fs::read_to_string(self.turn_path(task))
            .ok()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
    }

    /// Changes the record `id` under the lock; nothing when it is gone.
    fn update(&self, id: &MessageId, change: impl FnOnce(&Self, &mut Message)) -> Result<()> {
        let _lock = self.lock(LEDGER_PATIENCE)?;
        let Some(mut message) = self.load(id)? else {
            return Ok(());
        };
        change(self, &mut message);
        self.save(&message)
    }
}

/// Whether `turn` started at or after `typed`.
fn turn_after(turn: &str, typed: &str) -> bool {
    !crate::hook::later_than(typed, turn)
}

/// What a message's state is now.
fn state_of(home: &Home, message: &Message) -> State {
    if message.read_at.is_some() {
        return State::Read;
    }
    if message.delivered_at.is_some() {
        return State::Delivered;
    }
    if message.uncertain_at.is_some() {
        return State::Uncertain;
    }
    // Typed, with the ledger not yet told: the outbox's own mark stands.
    let marked = match &message.to {
        Party::Sous { project } => Sous::new(home, project)
            .dir()
            .join("delivered")
            .join(Key::Message(message.id.clone()).to_string())
            .exists(),
        Party::Owner | Party::Task { .. } => false,
    };
    if marked {
        State::Delivered
    } else {
        State::Queued
    }
}

/// What message `id` is now, if it is there.
#[cfg(test)]
pub fn listed_state(home: &Home, id: &MessageId) -> Result<Option<State>> {
    Ok(Ledger::open(home)?.load(id)?.map(|m| state_of(home, &m)))
}

/// Records, before message `id` is typed, that it may have been: a kitchn
/// that stops before it says more leaves it uncertain, not queued.
///
/// # Errors
/// When the ledger cannot be read or written.
pub fn typing(home: &Home, id: &MessageId) -> Result<()> {
    Ledger::open(home)?.update(id, |_, m| {
        m.uncertain_at = Some(kitchn_core::now_utc_millis());
    })
}

/// Takes [`typing`] back: message `id` was not typed after all.
///
/// # Errors
/// When the ledger cannot be read or written.
pub fn not_typed(home: &Home, id: &MessageId) -> Result<()> {
    Ledger::open(home)?.update(id, |_, m| m.uncertain_at = None)
}

/// Records that message `id` was typed, its Enter pressed just after
/// `typed_at`; read at once when its receiver started a turn since (its hook
/// fired before this record).
///
/// # Errors
/// When the ledger cannot be read or written.
pub fn delivered(home: &Home, id: &MessageId, typed_at: &str) -> Result<()> {
    Ledger::open(home)?.update(id, |ledger, m| {
        m.typed_at = Some(typed_at.to_owned());
        m.uncertain_at = None;
        if m.delivered_at.is_none() {
            m.delivered_at = Some(kitchn_core::now_utc_millis());
        }
        if m.read_at.is_none()
            && let Some(task) = m.to.task()
            && let Some(turn) = ledger.last_turn(&task)
            && turn_after(&turn, typed_at)
        {
            m.read_at = Some(turn);
        }
    })
}

/// Records that a drain found message `id` marked as being typed but never
/// recorded delivered: it may have been typed, and is not typed again.
///
/// # Errors
/// When the ledger cannot be read or written.
pub fn uncertain(home: &Home, id: &MessageId) -> Result<()> {
    Ledger::open(home)?.update(id, |_, m| {
        if m.uncertain_at.is_none() && m.delivered_at.is_none() {
            m.uncertain_at = Some(kitchn_core::now_utc_millis());
        }
    })
}

/// [`delivered`] after the line went: a ledger it cannot update is said,
/// not an error, since the line was typed.
pub fn record_delivered(home: &Home, id: &MessageId, typed_at: &str) {
    if let Err(e) = delivered(home, id, typed_at) {
        eprintln!("kitchn: message {id} was typed but not recorded as delivered: {e:#}");
    }
}

/// Whether a message to `task` sent at or after `since_ms` (milliseconds
/// since 1970, `sent_at`'s own precision) is not read yet. It reads every
/// record as it is and removes none, unlike the listing that drops old
/// ones; a sending time it cannot read counts as after `since_ms`.
///
/// # Errors
/// When the ledger or one of its records cannot be read: whose it is and
/// whether it was read are then unknown.
pub fn unread_to(home: &Home, task: &TaskId, since_ms: u128) -> Result<bool> {
    let dir = home.root().join(LEDGER);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    for entry in entries {
        let path = entry
            .with_context(|| format!("reading {}", dir.display()))?
            .path();
        // A record is `<id>.json`; a `.tmp` being written is not one yet.
        let is_record = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".json"))
            .is_some_and(|n| MessageId::new(n).is_ok());
        if !is_record {
            continue;
        }
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let m: Message =
            serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
        let after = kitchn_core::unix_nanos_from_utc(&m.sent_at)
            .is_none_or(|at| at / 1_000_000 >= since_ms);
        if m.to.task().as_ref() == Some(task) && m.read_at.is_none() && after {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `kitchn hook prompt`: `task`'s agent started a turn at `now`, so what was
/// typed into its pane before is read. Best effort: a hook never fails.
pub fn turn_started(home: &Home, task: &TaskId, now: &str) {
    if let Err(e) = mark_read(home, task, now) {
        crate::util::say(&format!("kitchn: read receipts for {task}: {e:#}"));
    }
}

fn mark_read(home: &Home, task: &TaskId, now: &str) -> Result<()> {
    let ledger = Ledger::open(home)?;
    let lock = ledger.lock(HOOK_PATIENCE)?;
    let turn = ledger.turn_path(task);
    if let Some(folder) = turn.parent() {
        kitchn_core::private::create_dir_all(folder)
            .with_context(|| format!("creating {}", folder.display()))?;
    }
    kitchn_core::private::write(&turn, format!("{now}\n"))
        .with_context(|| format!("writing {}", turn.display()))?;
    for mut m in ledger.all(home, &lock)? {
        let typed_before = m.typed_at.as_deref().is_some_and(|t| turn_after(now, t));
        if m.read_at.is_none()
            && m.delivered_at.is_some()
            && typed_before
            && m.to.task().as_ref() == Some(task)
        {
            m.read_at = Some(now.to_owned());
            ledger.save(&m)?;
        }
    }
    Ok(())
}

/// A message sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// Its id.
    pub id: MessageId,
    /// Its receiver.
    pub to: Party,
    /// What became of it.
    pub state: State,
    /// Why it waits, when it does.
    pub reason: Option<Waits>,
}

/// Why a message waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waits {
    /// Its receiver's pane cannot take a line now.
    Busy(Busy),
    /// Its receiver is not known to run there yet.
    Starting,
}

impl From<Option<Busy>> for Waits {
    /// From why the last try did not type it; `None` when none looked at
    /// the pane.
    fn from(busy: Option<Busy>) -> Self {
        busy.map_or(Self::Starting, Self::Busy)
    }
}

impl fmt::Display for Waits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(busy) => write!(f, "{busy}"),
            Self::Starting => {
                f.write_str("it is busy or starting; it is typed once it can take it")
            }
        }
    }
}

impl fmt::Display for Sent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.state, self.reason) {
            (State::Queued, reason) => write!(
                f,
                "queued for {}: {} (message {})",
                self.to,
                reason.unwrap_or(Waits::Starting),
                self.id
            ),
            (State::Read, _) => write!(f, "delivered to {} (message {})", self.to, self.id),
            (State::Delivered, _) => write!(
                f,
                "typed for {}, but it has not started a turn on it (message {})",
                self.to, self.id
            ),
            (State::Uncertain, _) => write!(
                f,
                "maybe delivered to {}: kitchn stopped while typing it, and never types it twice (message {})",
                self.to, self.id
            ),
        }
    }
}

/// `text` on one line, refused when empty or too long.
fn one_line(text: &str) -> Result<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        bail!("an empty message says nothing");
    }
    if line.len() > MAX_TEXT {
        bail!(
            "the message is {} bytes; the most is {MAX_TEXT}: shorten it",
            line.len()
        );
    }
    Ok(line)
}

/// Sends `text` from `from` to `to`, answering `reply_to` when given.
///
/// # Errors
/// When the receiver is unknown, off, closed (a task) or the owner, when
/// the sender is the receiver, or when the line could not be typed. A line
/// Rex refused stays queued, and the error says so.
pub fn send(
    home: &Home,
    rex: &RexCli,
    from: Party,
    to: &Party,
    text: &str,
    reply_to: Option<MessageId>,
) -> Result<Sent> {
    let text = one_line(text)?;
    if from == *to {
        bail!("{from} cannot message itself");
    }
    match to {
        Party::Owner => bail!(
            "the owner sent it from their own terminal: there is no pane to type a reply into"
        ),
        Party::Sous { project } => send_to_sous(home, rex, from, project, text, reply_to),
        Party::Task { task } => send_to_task(home, rex, from, task, text, reply_to),
    }
}

fn send_to_sous(
    home: &Home,
    rex: &RexCli,
    from: Party,
    project: &str,
    text: String,
    reply_to: Option<MessageId>,
) -> Result<Sent> {
    let sous = Sous::new(home, project);
    let meta = sous.meta().ok_or_else(|| {
        anyhow!("kitchn has no project {project}: run kitchn new in its checkout first")
    })?;
    let on = || {
        format!(
            "{project}'s sous-chef is off: turn it on with kitchn souschef -C {} on, then send it again",
            meta.root.display()
        )
    };
    if sous.is_off() {
        bail!(on());
    }
    let ledger = Ledger::open(home)?;
    let to = Party::Sous {
        project: project.to_owned(),
    };
    let message = ledger.create(from, to.clone(), text, reply_to)?;
    let id = message.id.clone();
    let key = Key::Message(id.clone());
    match crate::sous::tell_keyed(
        home,
        rex,
        &sous,
        &meta.root,
        &key,
        &Sender::from(&message.from),
        &message.line(),
    ) {
        Ok(Delivery::Told) => {
            let state = ledger
                .load(&id)?
                .map_or(State::Delivered, |m| state_of(home, &m));
            Ok(Sent {
                id,
                to,
                state,
                reason: None,
            })
        }
        Ok(Delivery::Queued) => {
            let waits = match sous.meta().and_then(|m| m.block) {
                Some(b) if crate::keepalive::present(rex, Some(&b)).unwrap_or(false) => {
                    match crate::screen::free(rex, &b, Duration::ZERO) {
                        Ok(Look::Busy(busy)) => Waits::Busy(busy),
                        Ok(Look::Free) | Err(_) => Waits::Starting,
                    }
                }
                Some(_) | None => Waits::Busy(Busy::Closed),
            };
            Ok(Sent {
                id,
                to,
                state: State::Queued,
                reason: Some(waits),
            })
        }
        Ok(Delivery::Off) => {
            ledger.remove(&id)?;
            bail!(on())
        }
        Err(e) if crate::outbox::waiting(&sous, &key) => Err(e.context(format!(
            "message {id} was not typed: it stays queued for {project}'s sous-chef and is typed once Rex takes it"
        ))),
        Err(e) => {
            ledger.remove(&id)?;
            Err(e.context(format!("nothing was sent to {project}'s sous-chef")))
        }
    }
}

fn send_to_task(
    home: &Home,
    rex: &RexCli,
    from: Party,
    task: &TaskId,
    text: String,
    reply_to: Option<MessageId>,
) -> Result<Sent> {
    if let Ok(TaskMeta {
        block: Some(block), ..
    }) = home.load(task)
    {
        crate::orders::await_prompt(rex, &block)?;
    }
    // Under the house lock, as `kitchn tell`: tidy never closes the pane
    // between this look and the line.
    let house = home
        .lock()
        .context("the house is busy (another kitchn holds its lock): try again in a moment")?;
    let meta = match home.load(task) {
        Ok(m) => m,
        Err(kitchn_core::Error::NoTask(_)) => bail!("task {task} is gone: nothing to reply into"),
        Err(e) => return Err(e).with_context(|| format!("reading task {task}")),
    };
    let block = meta
        .block
        .as_ref()
        .with_context(|| format!("task {task} has no tab"))?;
    if !rex.pane_exists(block)? {
        bail!("task {task}'s tab is closed: kitchn reopen {task}, then reply again");
    }
    let ledger = Ledger::open(home)?;
    let to = Party::Task { task: task.clone() };
    let message = ledger.create(from, to.clone(), text, reply_to)?;
    let id = message.id.clone();
    let line = Line {
        message: Some(id.clone()),
        ..Line::new(Weight::News, message.line())
    };
    let given = match crate::orders::give(home, rex, &house, &meta, line) {
        Ok(given) => given,
        Err(e) => {
            ledger.remove(&id)?;
            return Err(e.context(format!(
                "the line for task {task} was refused: nothing was sent; reply again once its tab answers"
            )));
        }
    };
    let (state, reason) = match given {
        Given::Typed { since } => {
            record_delivered(home, &id, &since);
            (State::Delivered, None)
        }
        Given::Queued(busy) => (State::Queued, Some(Waits::Busy(busy))),
    };
    Ok(Sent {
        id,
        to,
        state,
        reason,
    })
}

/// Replies `text` to message `id`, as `caller`, its receiver.
///
/// # Errors
/// When there is no such message, `caller` did not receive it, or the
/// reply cannot be sent ([`send`]).
pub fn reply(home: &Home, rex: &RexCli, caller: Party, id: &MessageId, text: &str) -> Result<Sent> {
    let ledger = Ledger::open(home)?;
    let Some(original) = ledger.load(id)? else {
        bail!("no message {id}: kitchn souschef messages lists them");
    };
    if caller != original.to {
        bail!(
            "message {id} went to {}, not to {caller}: only its receiver replies",
            original.to
        );
    }
    let sent = send(home, rex, caller, &original.from, text, Some(id.clone()))?;
    // A reply proves its message was read, whether or not a turn hook said
    // so: sous-chefs started before that hook existed run without it.
    // The reply went either way, so a receipt not written is only said.
    if let Err(e) = read_by_reply(&ledger, id) {
        eprintln!("kitchn: message {id} was answered but not marked read: {e:#}");
    }
    Ok(sent)
}

/// Marks message `id` read now, unless it was read before.
fn read_by_reply(ledger: &Ledger, id: &MessageId) -> Result<()> {
    ledger.update(id, |_, m| {
        if m.read_at.is_none() {
            m.read_at = Some(kitchn_core::now_utc_millis());
        }
    })
}

/// A message as `kitchn souschef messages` lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listed {
    /// The record.
    #[serde(flatten)]
    pub message: Message,
    /// Sent by the project's sous-chef, or received by it.
    pub direction: Direction,
    /// What became of it.
    pub state: State,
    /// The replies to it, oldest first.
    pub replies: Vec<MessageId>,
}

/// Which way a listed message went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// From the project's sous-chef.
    Sent,
    /// To it.
    Received,
}

/// The messages `project`'s sous-chef sent or received, oldest first.
///
/// # Errors
/// When the ledger cannot be read.
pub fn listed(home: &Home, project: &str) -> Result<Vec<Listed>> {
    let ledger = Ledger::open(home)?;
    let lock = ledger.lock(LEDGER_PATIENCE)?;
    let all = ledger.all(home, &lock)?;
    let me = Party::Sous {
        project: project.to_owned(),
    };
    Ok(all
        .iter()
        .filter_map(|m| {
            let direction = if m.from == me {
                Direction::Sent
            } else if m.to == me {
                Direction::Received
            } else {
                return None;
            };
            Some(Listed {
                message: m.clone(),
                direction,
                state: state_of(home, m),
                replies: all
                    .iter()
                    .filter(|r| r.reply_to.as_ref() == Some(&m.id))
                    .map(|r| r.id.clone())
                    .collect(),
            })
        })
        .collect())
}

/// The human listing: one line per message, its replies under it.
fn render(rows: &[Listed]) -> String {
    if rows.is_empty() {
        return "no messages\n".to_owned();
    }
    let mut out = String::new();
    for row in rows {
        let m = &row.message;
        let peer = match row.direction {
            Direction::Sent => format!("to {}", m.to),
            Direction::Received => format!("from {}", m.from),
        };
        let when = match row.state {
            State::Read => m.read_at.as_deref(),
            State::Delivered => m.delivered_at.as_deref(),
            State::Queued => Some(m.sent_at.as_str()),
            State::Uncertain => m.uncertain_at.as_deref(),
        }
        .unwrap_or_default();
        let answers = m
            .reply_to
            .as_ref()
            .map(|r| format!(" (reply to {r})"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{} {peer}{answers}: {} at {when}\n  {}",
            m.id, row.state, m.text
        );
        for r in &row.replies {
            let _ = writeln!(out, "  replied: {r}");
        }
    }
    out
}

/// Refuses a reply from a pane (`REX_BLOCK`) other than the one kitchn
/// recorded for `caller`, when both are known. `KR_TASK` stays the identity,
/// as everywhere in kitchn; this only catches a name borrowed in the wrong
/// pane.
///
/// # Errors
/// When the panes differ, or the caller's record cannot be read.
fn own_pane(home: &Home, caller: &Party, rex_block: Option<&str>) -> Result<()> {
    let Some(here) = rex_block.filter(|b| !b.is_empty()) else {
        return Ok(());
    };
    let recorded = match caller {
        Party::Owner => None,
        Party::Sous { project } => Sous::new(home, project).meta().and_then(|m| m.block),
        Party::Task { task } => {
            home.load(task)
                .with_context(|| format!("reading task {task}"))?
                .block
        }
    };
    match recorded {
        Some(b) if b.as_str() != here => {
            bail!("this pane ({here}) is not {caller}'s ({b}): reply from its own pane")
        }
        Some(_) | None => Ok(()),
    }
}

/// The sender's `KR_TASK`.
fn kr_task() -> Option<String> {
    std::env::var("KR_TASK").ok()
}

/// `kitchn souschef tell TEXT`: a message for `dir`'s sous-chef.
///
/// # Errors
/// As [`send`], with a line saying why and what to do.
pub fn run_tell(dir: &Path, text: &str, json: bool) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let project = crate::sous::project_name(&home, dir).with_context(|| {
        format!(
            "no project at {}: run it in a project's checkout or pass -C <dir>",
            dir.display()
        )
    })?;
    let from = Party::caller(&home, kr_task().as_deref())?;
    let sent = send(
        &home,
        &rex,
        from,
        &Party::Sous {
            project: project.clone(),
        },
        text,
        None,
    )?;
    flush_queued(&home, &sent);
    let sent = taken(&home, sent)?;
    if json {
        println!(
            "{}",
            serde_json::json!({ "id": sent.id, "project": project, "state": sent.state })
        );
    } else {
        println!("{sent}");
    }
    Ok(())
}

/// Has a message that waits typed at its receiver's next empty prompt.
fn flush_queued(home: &Home, sent: &Sent) {
    match sent.state {
        State::Queued => {
            if let Some(task) = sent.to.task() {
                crate::flush::soon(home, &task);
            }
        }
        State::Delivered | State::Read | State::Uncertain => {}
    }
}

/// `sent` once its receiver had time to start a turn on it: read, when its
/// prompt hook said so.
fn taken(home: &Home, mut sent: Sent) -> Result<Sent> {
    match sent.state {
        State::Delivered => {
            let typed_at = Ledger::open(home)?.load(&sent.id)?.and_then(|m| m.typed_at);
            if let (Some(task), Some(typed_at)) = (sent.to.task(), typed_at)
                && crate::orders::turn_after(home, &task, &typed_at) == Turn::Started
            {
                // The hook marks it read; it may have run before the record
                // said delivered.
                read_by_reply(&Ledger::open(home)?, &sent.id)?;
                sent.state = State::Read;
            }
            Ok(sent)
        }
        State::Queued | State::Read | State::Uncertain => Ok(sent),
    }
}

/// `kitchn souschef reply ID TEXT`: answers a message, as its receiver.
///
/// # Errors
/// As [`reply`].
pub fn run_reply(id: &str, text: &str, json: bool) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let id = MessageId::new(id)?;
    let caller = Party::caller(&home, kr_task().as_deref())?;
    own_pane(&home, &caller, std::env::var("REX_BLOCK").ok().as_deref())?;
    let sent = reply(&home, &rex, caller, &id, text)?;
    flush_queued(&home, &sent);
    let sent = taken(&home, sent)?;
    if json {
        println!(
            "{}",
            serde_json::json!({ "id": sent.id, "to": sent.to, "state": sent.state, "replyTo": id })
        );
    } else {
        println!("{sent}");
    }
    Ok(())
}

/// `kitchn souschef messages`: what `dir`'s sous-chef sent and received.
///
/// # Errors
/// When the project or the ledger cannot be read.
pub fn run_messages(dir: &Path, json: bool) -> Result<()> {
    let home = Home::from_env()?;
    let project = crate::sous::project_name(&home, dir)?;
    let rows = listed(&home, &project)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        print!("{}", render(&rows));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sous::SousMeta;
    use kitchn_core::{BlockId, TaskMeta};

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// A house and a fake `rex` running `cases` first, then taking every
    /// pane as open and every line.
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

    /// The sous-chef of `name`, open in `block` when given, its agent there
    /// by its own record (pid 5, as the fake `rex` shows it).
    fn sous_chef(home: &Home, name: &str, block: Option<&str>) {
        ok(Sous::new(home, name).save(&SousMeta {
            name: name.into(),
            root: PathBuf::from("/src").join(name),
            block: block.and_then(|b| BlockId::new(b).ok()),
            ..SousMeta::default()
        }));
        if let Some(b) = block {
            crate::test_rex::agent_said(home, name, b);
        }
    }

    fn task(home: &Home, id: &str, block: Option<&str>) -> TaskId {
        let id = ok(TaskId::new(id).map_err(anyhow::Error::from));
        let meta = TaskMeta {
            id: id.clone(),
            role: kitchn_core::Role::Cook,
            repo: "acme/shop".into(),
            root: "/src/shop".into(),
            worktree: None,
            agent: kitchn_core::Agent::Claude,
            window: None,
            block: block.and_then(|b| BlockId::new(b).ok()),
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: std::collections::BTreeMap::new(),
        };
        ok(home.save(&meta).map_err(anyhow::Error::from));
        id
    }

    fn sous(project: &str) -> Party {
        Party::Sous {
            project: project.into(),
        }
    }

    fn sous_task(project: &str) -> TaskId {
        ok(crate::sous::task_id(project))
    }

    fn record(home: &Home, id: &MessageId) -> Message {
        ok(ok(Ledger::open(home)).load(id)).unwrap_or_else(|| unreachable!("no record {id}"))
    }

    fn records(home: &Home) -> usize {
        fs::read_dir(home.root().join(LEDGER))
            .map(|d| {
                d.filter_map(std::result::Result::ok)
                    .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
                    .count()
            })
            .unwrap_or_default()
    }

    fn err_text<T: fmt::Debug>(r: Result<T>) -> String {
        match r {
            Ok(v) => unreachable!("expected an error, got {v:?}"),
            Err(e) => format!("{e:#}"),
        }
    }

    #[test]
    fn ids_are_six_characters_and_round_trip() {
        let ids: Vec<MessageId> = (0..50).map(MessageId::drawn).collect();
        for id in &ids {
            assert_eq!(id.as_str().len(), ID_LEN);
            assert_eq!(&ok(id.to_string().parse::<MessageId>()), id);
            let json = ok(serde_json::to_string(id).map_err(anyhow::Error::from));
            assert_eq!(
                &ok(serde_json::from_str::<MessageId>(&json).map_err(anyhow::Error::from)),
                id
            );
        }
        // Seeds a call apart give different ids.
        assert!(ids.windows(2).all(|w| w.first() != w.get(1)));
        for bad in ["", "abc", "abcdefg", "ABCDEF", "../abc", "ab cd1"] {
            assert!(MessageId::new(bad).is_err(), "{bad:?}");
        }
        assert!(serde_json::from_str::<MessageId>("\"../x\"").is_err());
    }

    #[test]
    fn a_message_is_one_line_and_bounded() {
        assert_eq!(ok(one_line("ship\n the fix\t now")), "ship the fix now");
        assert!(err_text(one_line(" \n ")).contains("empty"));
        assert!(err_text(one_line(&"x".repeat(MAX_TEXT + 1))).contains("the most is"));
        assert_eq!(ok(one_line(&"x".repeat(MAX_TEXT))).len(), MAX_TEXT);
    }

    #[test]
    fn the_caller_is_the_owner_a_sous_chef_or_a_known_task() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(dir.path(), "");
        sous_chef(&home, "shop", None);
        let t = task(&home, "shop-i7", None);
        assert_eq!(ok(Party::caller(&home, None)), Party::Owner);
        assert_eq!(ok(Party::caller(&home, Some(""))), Party::Owner);
        assert_eq!(ok(Party::caller(&home, Some("shop-sous"))), sous("shop"));
        assert_eq!(
            ok(Party::caller(&home, Some("shop-i7"))),
            Party::Task { task: t }
        );
        assert!(err_text(Party::caller(&home, Some("ghost-i1"))).contains("no task kitchn knows"));
        assert!(err_text(Party::caller(&home, Some("../x"))).contains("not a task id"));
    }

    #[test]
    fn an_open_sous_chef_gets_the_line_once_and_it_reads_delivered() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        sous_chef(&home, "mill", Some("block:2"));
        let sent = ok(send(
            &home,
            &rex,
            sous("mill"),
            &sous("shop"),
            "merge #9?",
            None,
        ));
        assert_eq!(sent.state, State::Delivered);
        assert_eq!(
            sent.to_string(),
            format!(
                "typed for shop's sous-chef, but it has not started a turn on it (message {})",
                sent.id
            )
        );
        let typed = crate::test_rex::calls(dir.path());
        assert!(
            typed.contains(&format!(
                "kitchn message {} from mill's sous-chef: merge #9? (reply with:",
                sent.id
            )),
            "{typed}"
        );
        assert!(
            typed.contains(&format!("souschef reply {}", sent.id)),
            "{typed}"
        );
        let m = record(&home, &sent.id);
        assert!(m.delivered_at.is_some() && m.read_at.is_none());
        // Keyed: a drain types nothing again.
        assert_eq!(
            ok(crate::outbox::drain(&home, &rex, &Sous::new(&home, "shop"))),
            0
        );
        assert_eq!(crate::test_rex::calls(dir.path()), typed);
    }

    #[test]
    fn a_line_from_a_task_names_it_and_offers_a_reply() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        let t = task(&home, "shop-i7", Some("block:7"));
        let from = Party::Task { task: t };
        assert_eq!(
            Sender::from(&from),
            Sender::Task(ok(TaskId::new("shop-i7").map_err(anyhow::Error::from)))
        );
        let sent = ok(send(&home, &rex, from, &sous("shop"), "done?", None));
        let typed = crate::test_rex::calls(dir.path());
        assert!(
            typed.contains(&format!(
                "kitchn message {} from task shop-i7: done? (reply with:",
                sent.id
            )),
            "{typed}"
        );
    }

    #[test]
    fn a_line_from_the_owner_offers_no_reply() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        let sent = ok(send(&home, &rex, Party::Owner, &sous("shop"), "hi", None));
        let typed = crate::test_rex::calls(dir.path());
        assert!(
            typed.contains(&format!("kitchn message {} from the owner: hi", sent.id)),
            "{typed}"
        );
        assert!(!typed.contains("souschef reply"), "{typed}");
    }

    #[test]
    fn a_sous_chef_still_taking_its_opening_message_queues_it() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        // Notes given in its opening message, not yet seen received.
        ok(fs::write(
            Sous::new(&home, "shop").dir().join("notes-given.json"),
            r#"{"at":"2999-01-01T00:00:00.000Z"}"#,
        )
        .map_err(anyhow::Error::from));
        let sent = ok(send(&home, &rex, Party::Owner, &sous("shop"), "hi", None));
        assert_eq!(sent.state, State::Queued);
        assert!(
            sent.to_string()
                .starts_with("queued for shop's sous-chef: it is busy or starting"),
            "{sent}"
        );
        assert!(
            sent.to_string()
                .ends_with(&format!("(message {})", sent.id))
        );
        assert_eq!(state_of(&home, &record(&home, &sent.id)), State::Queued);
        assert!(crate::outbox::waiting(
            &Sous::new(&home, "shop"),
            &Key::Message(sent.id)
        ));
    }

    #[test]
    fn a_closed_pane_reads_as_the_reason_it_waits() {
        let sent = Sent {
            id: ok(MessageId::new("abc123")),
            to: sous("shop"),
            state: State::Queued,
            reason: Some(Waits::Busy(Busy::Closed)),
        };
        assert_eq!(
            sent.to_string(),
            "queued for shop's sous-chef: the pane is closed (message abc123)"
        );
    }

    #[test]
    fn an_off_or_unknown_sous_chef_is_refused_and_nothing_is_kept() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        ok(fs::write(Sous::new(&home, "shop").dir().join("off"), "").map_err(anyhow::Error::from));
        let off = err_text(send(&home, &rex, Party::Owner, &sous("shop"), "hi", None));
        assert!(off.contains("shop's sous-chef is off"), "{off}");
        assert!(off.contains("kitchn souschef -C /src/shop on"), "{off}");
        let none = err_text(send(&home, &rex, Party::Owner, &sous("mill"), "hi", None));
        assert!(none.contains("kitchn has no project mill"), "{none}");
        assert_eq!(records(&home), 0);
        assert_eq!(crate::test_rex::calls(dir.path()), "");
    }

    #[test]
    fn a_line_rex_refuses_fails_and_stays_queued() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "  send*) exit 1 ;;");
        sous_chef(&home, "shop", Some("block:1"));
        let e = err_text(send(&home, &rex, Party::Owner, &sous("shop"), "hi", None));
        assert!(e.contains("stays queued for shop's sous-chef"), "{e}");
        assert_eq!(records(&home), 1);
        let ledger = ok(Ledger::open(&home));
        let lock = ok(ledger.lock(LEDGER_PATIENCE));
        let all = ok(ledger.all(&home, &lock));
        let m = all.first().unwrap_or_else(|| unreachable!("no record"));
        assert_eq!(state_of(&home, m), State::Queued);
    }

    #[test]
    fn a_sous_chef_cannot_message_itself() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        let e = err_text(send(&home, &rex, sous("shop"), &sous("shop"), "hi", None));
        assert!(e.contains("cannot message itself"), "{e}");
    }

    #[test]
    fn a_turn_after_the_line_marks_it_read_and_one_before_does_not() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        // A turn before the message: not its read receipt.
        turn_started(&home, &sous_task("shop"), &kitchn_core::now_utc_millis());
        std::thread::sleep(Duration::from_millis(5));
        let sent = ok(send(&home, &rex, Party::Owner, &sous("shop"), "hi", None));
        assert_eq!(sent.state, State::Delivered);
        // Another agent's turn says nothing about it.
        turn_started(&home, &sous_task("mill"), &kitchn_core::now_utc_millis());
        assert_eq!(state_of(&home, &record(&home, &sent.id)), State::Delivered);
        turn_started(&home, &sous_task("shop"), &kitchn_core::now_utc_millis());
        let m = record(&home, &sent.id);
        assert_eq!(state_of(&home, &m), State::Read);
        assert!(m.read_at.is_some());
    }

    #[test]
    fn a_reply_marks_the_message_it_answers_read() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        sous_chef(&home, "mill", Some("block:2"));
        // shop runs without the turn hook: nothing records its turns.
        let asked = ok(send(
            &home,
            &rex,
            sous("mill"),
            &sous("shop"),
            "merge?",
            None,
        ));
        let other = ok(send(
            &home,
            &rex,
            sous("mill"),
            &sous("shop"),
            "and #4?",
            None,
        ));
        assert_eq!(state_of(&home, &record(&home, &asked.id)), State::Delivered);
        let answer = ok(reply(&home, &rex, sous("shop"), &asked.id, "merged"));
        let m = record(&home, &asked.id);
        assert_eq!(state_of(&home, &m), State::Read);
        let first = m.read_at.clone();
        assert!(first.is_some());
        // Only the message answered: another one waits for a turn on the
        // first, and the reply itself is not read.
        assert_eq!(state_of(&home, &record(&home, &other.id)), State::Queued);
        assert_eq!(
            state_of(&home, &record(&home, &answer.id)),
            State::Delivered
        );
        // Answered again: its first receipt stands.
        std::thread::sleep(Duration::from_millis(5));
        ok(reply(&home, &rex, sous("shop"), &asked.id, "and tagged"));
        assert_eq!(record(&home, &asked.id).read_at, first);
    }

    #[test]
    fn a_refused_reply_marks_nothing_read() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        sous_chef(&home, "mill", Some("block:2"));
        let asked = ok(send(
            &home,
            &rex,
            sous("mill"),
            &sous("shop"),
            "merge?",
            None,
        ));
        // Not its receiver: refused, and the message stays unread.
        assert!(reply(&home, &rex, sous("mill"), &asked.id, "yes").is_err());
        assert_eq!(state_of(&home, &record(&home, &asked.id)), State::Delivered);
    }

    #[test]
    fn a_message_is_kept_without_its_secret() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(dir.path(), "");
        let ledger = ok(Ledger::open(&home));
        let m = ok(ledger.create(
            Party::Owner,
            sous("shop"),
            "deploy with https://deploy:s3cret@ci.acme.test/hook".into(),
            None,
        ));
        assert_eq!(m.text, "deploy with https://[redacted]@ci.acme.test/hook");
        let raw = fs::read_to_string(ledger.path(&m.id)).unwrap_or_default();
        assert!(!raw.contains("s3cret"), "{raw}");
        assert_eq!(record(&home, &m.id).text, m.text);
    }

    #[test]
    fn a_turn_recorded_before_the_delivery_record_still_reads() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(dir.path(), "");
        let ledger = ok(Ledger::open(&home));
        let m = ok(ledger.create(Party::Owner, sous("shop"), "hi".into(), None));
        // Typed, and its agent's hook fires before the ledger hears of it.
        let typed_at = kitchn_core::now_utc_millis();
        std::thread::sleep(Duration::from_millis(5));
        turn_started(&home, &sous_task("shop"), &kitchn_core::now_utc_millis());
        assert_eq!(state_of(&home, &record(&home, &m.id)), State::Queued);
        ok(delivered(&home, &m.id, &typed_at));
        assert_eq!(state_of(&home, &record(&home, &m.id)), State::Read);
        // A record that is gone is nothing to update.
        ok(delivered(&home, &ok(MessageId::new("zzzzzz")), &typed_at));
    }

    #[test]
    fn the_receiver_replies_to_the_sender_linked_to_the_message() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        sous_chef(&home, "mill", Some("block:2"));
        let asked = ok(send(
            &home,
            &rex,
            sous("mill"),
            &sous("shop"),
            "merge #9?",
            None,
        ));
        // Only its receiver answers it.
        let wrong = err_text(reply(&home, &rex, sous("mill"), &asked.id, "yes"));
        assert!(wrong.contains("only its receiver replies"), "{wrong}");
        let owner = err_text(reply(&home, &rex, Party::Owner, &asked.id, "yes"));
        assert!(owner.contains("only its receiver replies"), "{owner}");
        let answer = ok(reply(&home, &rex, sous("shop"), &asked.id, "merged"));
        assert_eq!(answer.to, sous("mill"));
        assert_eq!(answer.state, State::Delivered);
        assert_eq!(record(&home, &answer.id).reply_to, Some(asked.id.clone()));
        let typed = crate::test_rex::calls(dir.path());
        assert!(
            typed.contains(&format!(
                "kitchn reply {} to message {} from shop's sous-chef: merged",
                answer.id, asked.id
            )),
            "{typed}"
        );
        // Each side lists both, the reply under the message it answers.
        let shop = ok(listed(&home, "shop"));
        assert_eq!(shop.len(), 2);
        let first = shop.first().unwrap_or_else(|| unreachable!("empty"));
        assert_eq!(first.direction, Direction::Received);
        assert_eq!(first.replies, vec![answer.id.clone()]);
        let mill = ok(listed(&home, "mill"));
        assert_eq!(
            mill.iter().map(|r| r.direction).collect::<Vec<_>>(),
            vec![Direction::Sent, Direction::Received]
        );
        let text = render(&mill);
        // Answered, so read, though no turn hook said so.
        assert!(
            text.contains(&format!("{} to shop's sous-chef: read at", asked.id)),
            "{text}"
        );
        assert!(
            text.contains(&format!("  replied: {}", answer.id)),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "{} from shop's sous-chef (reply to {})",
                answer.id, asked.id
            )),
            "{text}"
        );
        assert!(ok(listed(&home, "kiln")).is_empty());
        assert_eq!(render(&[]), "no messages\n");
    }

    #[test]
    fn a_reply_goes_back_into_a_task_pane_and_a_closed_one_is_refused() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "  'block inspect -s block:9'*) exit 3 ;;");
        sous_chef(&home, "shop", Some("block:1"));
        let cook = task(&home, "shop-i7", Some("block:3"));
        let gone = task(&home, "shop-i8", Some("block:9"));
        let from_cook = Party::Task { task: cook.clone() };
        let asked = ok(send(
            &home,
            &rex,
            from_cook.clone(),
            &sous("shop"),
            "may I push?",
            None,
        ));
        let answer = ok(reply(&home, &rex, sous("shop"), &asked.id, "yes"));
        assert_eq!(answer.to, from_cook);
        assert!(crate::test_rex::calls(dir.path()).contains(&format!(
            "kitchn reply {} to message {}",
            answer.id, asked.id
        )));
        // A turn of the cook's reads it.
        turn_started(&home, &cook, &kitchn_core::now_utc_millis());
        assert_eq!(state_of(&home, &record(&home, &answer.id)), State::Read);

        let from_gone = Party::Task { task: gone };
        let asked = ok(send(
            &home,
            &rex,
            from_gone,
            &sous("shop"),
            "still there?",
            None,
        ));
        let before = records(&home);
        let e = err_text(reply(&home, &rex, sous("shop"), &asked.id, "yes"));
        assert!(e.contains("tab is closed: kitchn reopen shop-i8"), "{e}");
        assert_eq!(records(&home), before);
        // Nothing to reply into for the owner, nor for a message unknown.
        let owners = ok(send(&home, &rex, Party::Owner, &sous("shop"), "hi", None));
        let e = err_text(reply(&home, &rex, sous("shop"), &owners.id, "ok"));
        assert!(e.contains("no pane to type a reply into"), "{e}");
        let e = err_text(reply(
            &home,
            &rex,
            sous("shop"),
            &ok(MessageId::new("zzzzzz")),
            "ok",
        ));
        assert!(e.contains("no message zzzzzz"), "{e}");
    }

    #[test]
    fn an_old_settled_record_is_pruned_and_an_old_queued_one_kept() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(dir.path(), "");
        let ledger = ok(Ledger::open(&home));
        let queued = ok(ledger.create(Party::Owner, sous("shop"), "a".into(), None));
        let settled = ok(ledger.create(Party::Owner, sous("shop"), "b".into(), None));
        ok(delivered(
            &home,
            &settled.id,
            &kitchn_core::now_utc_millis(),
        ));
        let long_ago = SystemTime::now() - KEEP - Duration::from_hours(1);
        for id in [&queued.id, &settled.id] {
            let f = ok(fs::File::options()
                .write(true)
                .open(ledger.path(id))
                .map_err(anyhow::Error::from));
            ok(f.set_modified(long_ago).map_err(anyhow::Error::from));
        }
        let lock = ok(ledger.lock(LEDGER_PATIENCE));
        let kept: Vec<MessageId> = ok(ledger.all(&home, &lock))
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(kept, vec![queued.id]);
        assert!(!ledger.path(&settled.id).exists());
    }

    #[test]
    fn a_reply_from_another_pane_than_the_callers_is_refused() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        sous_chef(&home, "mill", None);
        let cook = task(&home, "shop-i7", Some("block:3"));
        let e = err_text(own_pane(&home, &sous("shop"), Some("block:3")));
        assert!(e.contains("is not shop's sous-chef's (block:1)"), "{e}");
        let e = err_text(own_pane(
            &home,
            &Party::Task { task: cook.clone() },
            Some("block:1"),
        ));
        assert!(e.contains("not task shop-i7's"), "{e}");
        ok(own_pane(&home, &sous("shop"), Some("block:1")));
        ok(own_pane(
            &home,
            &Party::Task { task: cook },
            Some("block:3"),
        ));
        // Unknown on either side: KR_TASK alone decides.
        ok(own_pane(&home, &sous("shop"), None));
        ok(own_pane(&home, &sous("shop"), Some("")));
        ok(own_pane(&home, &sous("mill"), Some("block:9")));
        ok(own_pane(&home, &Party::Owner, Some("block:9")));
    }

    #[test]
    fn a_message_typed_before_a_stop_is_never_typed_again() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, rex) = house(dir.path(), "");
        sous_chef(&home, "shop", Some("block:1"));
        let shop = Sous::new(&home, "shop");
        // Queued, then a run marks it as being typed, types it and stops
        // before the delivered mark.
        let m = ok(ok(Ledger::open(&home)).create(Party::Owner, sous("shop"), "hi".into(), None));
        let key = Key::Message(m.id.clone());
        ok(crate::outbox::queue(
            &home,
            &shop,
            &key,
            &Sender::Owner,
            &m.line(),
        ));
        let delivering = shop.dir().join("delivering");
        ok(fs::create_dir_all(&delivering).map_err(anyhow::Error::from));
        ok(fs::write(delivering.join(key.to_string()), "now\n").map_err(anyhow::Error::from));
        assert_eq!(ok(crate::outbox::drain(&home, &rex, &shop)), 0);
        assert!(!crate::test_rex::calls(dir.path()).contains("hi"));
        assert!(!crate::outbox::waiting(&shop, &key));
        assert!(!delivering.join(key.to_string()).exists());
        let record = record(&home, &m.id);
        assert_eq!(state_of(&home, &record), State::Uncertain);
        let rows = ok(listed(&home, "shop"));
        assert!(render(&rows).contains(&format!("{} from the owner: uncertain at", m.id)));
        // Kept past the 30 days, as a queued one is.
        let long_ago = SystemTime::now() - KEEP - Duration::from_hours(1);
        let ledger = ok(Ledger::open(&home));
        let f = ok(fs::File::options()
            .write(true)
            .open(ledger.path(&m.id))
            .map_err(anyhow::Error::from));
        ok(f.set_modified(long_ago).map_err(anyhow::Error::from));
        let lock = ok(ledger.lock(LEDGER_PATIENCE));
        assert_eq!(ok(ledger.all(&home, &lock)).len(), 1);
    }

    #[test]
    fn a_refused_line_is_not_marked_as_being_typed_and_goes_later() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, refusing) = house(dir.path(), "  send*) exit 1 ;;");
        sous_chef(&home, "shop", Some("block:1"));
        assert!(send(&home, &refusing, Party::Owner, &sous("shop"), "hi", None).is_err());
        let shop = Sous::new(&home, "shop");
        let marks = shop.dir().join("delivering");
        assert_eq!(
            fs::read_dir(&marks)
                .map(Iterator::count)
                .unwrap_or_default(),
            0
        );
        let (_, taking) = house(dir.path(), "");
        assert_eq!(ok(crate::outbox::drain(&home, &taking, &shop)), 1);
        let ledger = ok(Ledger::open(&home));
        let lock = ok(ledger.lock(LEDGER_PATIENCE));
        let all = ok(ledger.all(&home, &lock));
        let m = all.first().unwrap_or_else(|| unreachable!("no record"));
        assert_eq!(state_of(&home, m), State::Delivered);
    }

    #[test]
    fn a_link_in_place_of_the_ledger_is_refused() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, _) = house(dir.path(), "");
        let elsewhere = dir.path().join("elsewhere");
        ok(fs::create_dir_all(&elsewhere).map_err(anyhow::Error::from));
        ok(
            std::os::unix::fs::symlink(&elsewhere, home.root().join(LEDGER))
                .map_err(anyhow::Error::from),
        );
        assert!(err_text(Ledger::open(&home).map(|_| ())).contains("is a link"));
    }
}
