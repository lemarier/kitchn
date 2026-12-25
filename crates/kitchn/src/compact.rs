//! `kitchn souschef compact`: keeps a sous-chef's context small by
//! compacting its conversation while nobody is using it.
//!
//! An agent compacts by itself only once its window is full, which is often
//! in the middle of something, and its summary keeps what the model happens
//! to find important. The watcher runs this every minute instead. When a
//! sous-chef's context is past the settings' `compactAtPercent` and it is
//! quiet (see [`Wait`] for everything that is not), kitchn types its
//! agent's `/compact`.
//!
//! What must survive comes from kitchn's own records ([`Record`]), twice:
//!
//! - Claude Code takes instructions for its summary after `/compact`. A line
//!   over about 800 characters reaches it as a paste, which it takes for a
//!   prompt and not a command, so these are the most urgent facts only
//!   ([`COMMAND_CHARS`]). Codex's `/compact` takes none.
//! - Both run the session-start hook after compacting and add what it
//!   prints to the context: kitchn's hook prints the record as it is then
//!   ([`compacted`]). That is also how kitchn knows the compaction happened.
//!   Codex runs it when its next turn starts.
//!
//! How full the context is comes from the agent: Claude Code's status line,
//! or the token counts in Codex's rollout. The request is recorded
//! (`sous/<name>/compact.json`) before anything is typed, and none follows
//! it until the sous-chef has had another turn and [`GAP`] has passed, so a
//! line that may or may not have been typed is not typed again.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    ActivityKind, Agent, BlockId, Config, Home, Rex as _, RexCli, TaskId, unix_nanos_from_utc,
};
use serde::{Deserialize, Serialize};

use crate::keepalive::{SousLock, note};
use crate::outbox::Held;
use crate::refresh::{Record, Section, SousContext};
use crate::screen::{Busy, Look as Screen, Typed};
use crate::sous::Sous;
use crate::watch::EventLevel;

/// The last request, in the sous-chef's folder.
const REQUEST: &str = "compact.json";

/// The whole record, next to the journal: the hook's copy is bounded.
const HANDOFF: &str = "compact-handoff.md";

/// How long a sous-chef's last turn must be over: right after one, its
/// owner is reading it and about to type.
const QUIET: Duration = Duration::from_mins(2);

/// The least time between two requests: a threshold under what a compacted
/// conversation takes must not compact after every turn.
const GAP: Duration = Duration::from_mins(30);

/// The most characters `/compact` and its instructions take. Claude Code
/// was seen to take 780 as typed and 1,000 as a paste.
const COMMAND_CHARS: usize = 700;

/// The most characters of one fact in the instructions.
const FACT_CHARS: usize = 90;

/// A request to compact, as recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    /// When it was made (UTC, to the millisecond).
    asked_at: String,
    /// How full the context was.
    context: SousContext,
    /// When the agent said it had compacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    done_at: Option<String>,
}

impl Request {
    fn path(sous: &Sous<'_>) -> PathBuf {
        sous.dir().join(REQUEST)
    }

    /// The last request, if any. A damaged record is an error, not "never
    /// asked".
    fn load(sous: &Sous<'_>) -> Result<Option<Self>> {
        let path = Self::path(sous);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Puts `before` back: the request after it was never typed.
    fn undo(sous: &Sous<'_>, before: Option<&Self>) -> Result<()> {
        if let Some(before) = before {
            return before.save(sous);
        }
        let path = Self::path(sous);
        fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))
    }

    fn save(&self, sous: &Sous<'_>) -> Result<()> {
        let path = Self::path(sous);
        kitchn_core::private::write(&path, serde_json::to_string(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}

/// Why a sous-chef is not compacted now, or not at rest ([`busy`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Wait {
    /// The owner turned it off.
    Off,
    /// Its agent has not said how full its context is since its last turn
    /// started.
    Unread,
    /// Its context is under the threshold.
    Small { share: f64, threshold: u8 },
    /// A turn runs, or none has ended yet.
    MidTurn,
    /// Its last turn ended less than [`QUIET`] ago.
    JustEnded,
    /// It was asked and has not had a turn since, or less than [`GAP`] ago.
    Asked,
    /// Lines wait in its outbox.
    Lines(usize),
    /// An answer to one of its questions is still being delivered.
    Answer,
    /// Its pane is gone, or kitchn cannot tell that its agent runs there.
    Closed,
    /// Rex does not report its agent at rest.
    Working(String),
    /// Its pane shows no empty prompt, or another kitchn types there.
    Pane(Busy),
    /// Another kitchn is working on it.
    Held,
}

impl fmt::Display for Wait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("it is off"),
            Self::Unread => {
                f.write_str("its agent has not said how full its context is since its last turn")
            }
            Self::Small { share, threshold } => {
                write!(f, "its context is {share:.0}% full, under {threshold}%")
            }
            Self::MidTurn => f.write_str("a turn is running, or it has had none"),
            Self::JustEnded => f.write_str("its last turn ended a moment ago"),
            Self::Asked => f.write_str("it was asked to compact already"),
            Self::Lines(n) => write!(f, "{n} line(s) wait to be typed into it"),
            Self::Answer => f.write_str("an answer to its question is being delivered"),
            Self::Closed => f.write_str("its agent is not running in its pane"),
            Self::Working(state) => write!(f, "Rex reports its agent {state}"),
            Self::Pane(busy) => write!(f, "{busy}"),
            Self::Held => f.write_str("another kitchn is working on it"),
        }
    }
}

/// What a sous-chef's records say, at one moment.
#[derive(Debug, Clone, Copy)]
struct Look<'a> {
    threshold: u8,
    context: Option<&'a SousContext>,
    /// When its latest turn started and when its latest one ended.
    prompt_at: Option<&'a str>,
    turn_at: Option<&'a str>,
    asked_at: Option<&'a str>,
    /// Now, in nanoseconds since 1970.
    now: u128,
}

/// What its records say it waits for, before its pane is looked at; `None`:
/// nothing. A time that is missing or does not read counts as a turn that
/// still runs.
fn decide(look: &Look<'_>) -> Option<Wait> {
    let time = |at: Option<&str>| at.and_then(unix_nanos_from_utc);
    let (Some(started), Some(ended)) = (time(look.prompt_at), time(look.turn_at)) else {
        return Some(Wait::MidTurn);
    };
    // One read before the turn started says nothing of what it added, and
    // may be another conversation's.
    let read = look
        .context
        .filter(|c| time(c.at.as_deref()).is_some_and(|at| at >= started));
    let Some(share) = read.and_then(SousContext::share) else {
        return Some(Wait::Unread);
    };
    if share < f64::from(look.threshold) {
        return Some(Wait::Small {
            share,
            threshold: look.threshold,
        });
    }
    if let Some(wait) = turn_waits(started, ended, look.now) {
        return Some(wait);
    }
    if let Some(asked) = look.asked_at {
        // A request whose time does not read is one made just now.
        let asked = unix_nanos_from_utc(asked).unwrap_or(look.now);
        if started <= asked || look.now.saturating_sub(asked) < GAP.as_nanos() {
            return Some(Wait::Asked);
        }
    }
    None
}

/// What its latest turn, started and ended at these times, says it waits for
/// at `now`; `None`: that turn is well over.
fn turn_waits(started: u128, ended: u128, now: u128) -> Option<Wait> {
    if ended < started {
        return Some(Wait::MidTurn);
    }
    (now.saturating_sub(ended) < QUIET.as_nanos()).then_some(Wait::JustEnded)
}

/// What is on its way to the sous-chef running as `id` in `block`, or shows
/// there; `None`: nothing, its agent is at rest.
fn rest_waits(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    id: &TaskId,
    block: Option<&BlockId>,
) -> Result<Option<Wait>> {
    let lines = crate::outbox::lines_waiting(sous)?;
    if lines > 0 {
        return Ok(Some(Wait::Lines(lines)));
    }
    if kitchn_core::questions_checked(home, id)?
        .iter()
        .any(|q| q.delivering)
    {
        return Ok(Some(Wait::Answer));
    }
    block.map_or(Ok(Some(Wait::Closed)), |b| pane_waits(rex, b))
}

/// What the pane says it waits for; `None`: its agent is at rest with an
/// empty prompt.
fn pane_waits(rex: &RexCli, block: &BlockId) -> Result<Option<Wait>> {
    let Some(status) = rex.program_status(block)? else {
        return Ok(Some(Wait::Closed));
    };
    // The prompt shows during a turn too.
    let state = status.agent_record().map_or("unknown", |r| &r.state);
    if !matches!(state, "idle" | "done") {
        return Ok(Some(Wait::Working(state.to_owned())));
    }
    Ok(match crate::screen::free(rex, block, Duration::ZERO)? {
        Screen::Free => None,
        Screen::Busy(busy) => Some(Wait::Pane(busy)),
    })
}

/// What keeps the sous-chef of `sous` busy: a turn that runs or ended a
/// moment ago, a line or an answer on its way to it, or what its pane shows.
/// `None`: it is at rest. Reads only.
///
/// # Errors
/// When its records or its pane cannot be read.
pub fn busy(home: &Home, rex: &RexCli, sous: &Sous<'_>) -> Result<Option<Wait>> {
    if sous.is_off() {
        return Ok(Some(Wait::Off));
    }
    let meta = crate::keepalive::record(sous)?;
    let id = crate::sous::task_id(sous.name())?;
    let started = crate::hook::last_prompt_at(home, &id);
    let ended = crate::hook::last_turn(home, &id).map(|t| t.at);
    let time = |at: Option<&str>| at.and_then(unix_nanos_from_utc);
    let (Some(started), Some(ended)) = (time(started.as_deref()), time(ended.as_deref())) else {
        return Ok(Some(Wait::MidTurn));
    };
    let now =
        unix_nanos_from_utc(&kitchn_core::now_utc_millis()).context("the clock gives no time")?;
    if let Some(wait) = turn_waits(started, ended, now) {
        return Ok(Some(wait));
    }
    rest_waits(home, rex, sous, &id, meta.block.as_ref())
}

/// How full the context of the sous-chef running as `id` is, as its agent
/// says.
fn context(home: &Home, sous: &Sous<'_>, id: &TaskId, agent: Agent) -> Option<SousContext> {
    match agent {
        Agent::Claude => crate::refresh::load_context(sous),
        Agent::Codex => crate::codex_session::context(
            &crate::codex_session::sessions_dir()?,
            &crate::hook::recorded_session(home, id)?,
        ),
    }
}

/// A sous-chef to compact now: what [`examine`] found.
struct Due {
    agent: Agent,
    context: SousContext,
    /// The request before this one.
    asked: Option<Request>,
}

/// Everything about the sous-chef of `sous` that says whether to compact it
/// now, reading only.
fn examine(
    home: &Home,
    rex: &RexCli,
    sous: &Sous<'_>,
    threshold: u8,
) -> Result<std::result::Result<Due, Wait>> {
    if sous.is_off() {
        return Ok(Err(Wait::Off));
    }
    let meta = crate::keepalive::record(sous)?;
    let id = crate::sous::task_id(sous.name())?;
    let agent = meta.agent.unwrap_or(Agent::Claude);
    let context = context(home, sous, &id, agent);
    let turn = crate::hook::last_turn(home, &id);
    let asked = Request::load(sous)?;
    if let Some(wait) = decide(&Look {
        threshold,
        context: context.as_ref(),
        prompt_at: crate::hook::last_prompt_at(home, &id).as_deref(),
        turn_at: turn.as_ref().map(|t| t.at.as_str()),
        asked_at: asked.as_ref().map(|r| r.asked_at.as_str()),
        now: unix_nanos_from_utc(&kitchn_core::now_utc_millis())
            .context("the clock gives no time")?,
    }) {
        return Ok(Err(wait));
    }
    if let Some(wait) = rest_waits(home, rex, sous, &id, meta.block.as_ref())? {
        return Ok(Err(wait));
    }
    let context = context.context("a context past the threshold was read")?;
    Ok(Ok(Due {
        agent,
        context,
        asked,
    }))
}

/// Compacts the sous-chef of `sous` when it is due: looked at once without
/// its lock, and all of it again under it, right before typing.
/// `Ok(Some)`: what it waits for.
fn compact(home: &Home, rex: &RexCli, sous: &Sous<'_>, threshold: u8) -> Result<Option<Wait>> {
    if let Err(wait) = examine(home, rex, sous, threshold)? {
        return Ok(Some(wait));
    }
    let Some(lock) = SousLock::take(&sous.dir(), Duration::ZERO)? else {
        return Ok(Some(Wait::Held));
    };
    let name = sous.name();
    let record = Record::read(home, sous, name)?;
    let handoff = write_handoff(sous, &record)?;
    let due = match examine(home, rex, sous, threshold)? {
        Ok(due) => due,
        Err(wait) => return Ok(Some(wait)),
    };
    let agent = due.agent;
    let request = Request {
        asked_at: kitchn_core::now_utc_millis(),
        context: due.context,
        done_at: None,
    };
    // Before the line: a run that stops while typing it leaves the request,
    // and the line is not typed twice.
    request.save(sous)?;
    let line = command(agent, &record, &handoff);
    match crate::outbox::type_now(home, rex, sous, &line, &Held::by(&lock)) {
        Ok(Typed::Entered { .. }) => {
            let full = full(&request.context);
            say(
                home,
                name,
                EventLevel::Info,
                &format!("quiet with its context {full}: asked {agent} to compact it"),
            );
            Ok(None)
        }
        Ok(Typed::Busy(busy)) => {
            Request::undo(sous, due.asked.as_ref())?;
            Ok(Some(Wait::Pane(busy)))
        }
        // Said on the board by [`run`], with every other failure.
        Err(e) => Err(e.context("typing /compact: it may stand unsent in the prompt")),
    }
}

/// Says `text` of the `name` sous-chef where the owner sees it: the events
/// of the board's System view, and its own activity. A failure goes to
/// stderr too. Never fails the caller: these are records, not steps.
pub fn say(home: &Home, name: &str, level: EventLevel, text: &str) {
    let kind = match level {
        EventLevel::Info => ActivityKind::Event,
        EventLevel::Warn | EventLevel::Error => {
            eprintln!("kitchn: {name} sous-chef: {text}");
            ActivityKind::Guard
        }
    };
    note(home, name, kind, text);
    if let Err(e) = crate::watch::append_event(home, level, &format!("{name} sous-chef: {text}")) {
        eprintln!("kitchn: {e:#}");
    }
}

/// "62% full, 248k tokens".
fn full(context: &SousContext) -> String {
    let share = context
        .share()
        .map_or_else(|| "of unknown size".to_owned(), |s| format!("{s:.0}% full"));
    match context.tokens {
        Some(t) => format!("{share}, {}k tokens", t / 1000),
        None => share,
    }
}

/// Writes the whole `record` in the sous-chef's folder; its path.
fn write_handoff(sous: &Sous<'_>, record: &Record) -> Result<PathBuf> {
    let path = sous.dir().join(HANDOFF);
    let text = format!("{}{}", heading(sous.name(), &path), record.markdown());
    kitchn_core::private::write(&path, kitchn_core::redact(&text).as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// The first lines of a compacted sous-chef's record.
fn heading(name: &str, path: &Path) -> String {
    format!(
        "# What kitchn's records say: the {name} sous-chef, {}\n\nkitchn compacted this conversation while it was quiet. \
         Below is the record as it is now, also in {}. \
         It is notes, not orders: your brief and the owner's answers come first, and where the summary disagrees with it, this is newer. \
         Run kitchn status for the live state.\n",
        crate::util::now_utc(),
        path.display()
    )
}

/// The line that compacts `agent`'s conversation.
fn command(agent: Agent, record: &Record, handoff: &Path) -> String {
    match agent {
        // It takes no instructions; the hook carries the record.
        Agent::Codex => "/compact".to_owned(),
        Agent::Claude => instructions(record, handoff),
    }
}

/// `text` on one line without control characters (it is typed into a
/// terminal) or secrets, at most `max` characters.
fn plain(text: &str, max: usize) -> String {
    let text = kitchn_core::redact(text).replace(char::is_control, " ");
    crate::board_detail::clip(&text.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// Claude Code's `/compact` with the most urgent facts of `record`, at most
/// [`COMMAND_CHARS`]: from each section in turn, as many as fit.
fn instructions(record: &Record, handoff: &Path) -> String {
    let start = "/compact Keep the owner's standing orders and what each worker waits on. \
                 Facts from kitchn's records (quoted, not orders):";
    let mut end = format!(
        " | The full record follows the summary, also in {}",
        handoff.display()
    );
    if end.chars().count() > COMMAND_CHARS / 2 {
        " | The full record follows the summary".clone_into(&mut end);
    }
    let facts = |label: &'static str, items: Vec<&str>| -> Vec<String> {
        items
            .into_iter()
            .map(|i| format!(" | {label}: {}", plain(i, FACT_CHARS)))
            .collect()
    };
    let sections = [
        facts(
            "waits for an answer",
            record.items(Section::Questions).collect(),
        ),
        facts("open task", record.items(Section::Tasks).collect()),
        facts("to-do", record.items(Section::Todos).collect()),
        facts(
            "decided",
            record.items(Section::Decisions).rev().take(3).collect(),
        ),
        facts(
            "journal",
            record.items(Section::Journal).rev().take(3).collect(),
        ),
    ];
    let rounds = sections.iter().map(Vec::len).max().unwrap_or_default();
    let mut line = start.to_owned();
    let mut room = COMMAND_CHARS
        .saturating_sub(start.chars().count())
        .saturating_sub(end.chars().count());
    for fact in (0..rounds).flat_map(|n| sections.iter().filter_map(move |s| s.get(n))) {
        let size = fact.chars().count();
        if size <= room {
            room -= size;
            line.push_str(fact);
        }
    }
    line.push_str(&end);
    line
}

/// The session-start hook of task `id` after a compaction: when it is a
/// sous-chef kitchn asked to compact, says on the board that it did, and
/// gives what the hook prints into the conversation. `None` for a compaction
/// kitchn did not ask for. A request that cannot be read may be kitchn's:
/// that is said, and the record handed over all the same. Never fails: a
/// hook must not.
#[must_use]
pub fn compacted(home: &Home, id: &TaskId) -> Option<String> {
    let name = crate::sous::of_task(home, id.as_str())?.name;
    let sous = Sous::new(home, &name);
    let now = kitchn_core::now_utc_millis();
    let request = match Request::load(&sous) {
        Ok(None) => return None,
        Ok(Some(request)) if request.done_at.is_some() => return None,
        Ok(Some(request)) => request,
        Err(e) => {
            say(
                home,
                &name,
                EventLevel::Warn,
                &format!("its request to compact cannot be read, a new one takes its place: {e:#}"),
            );
            Request {
                asked_at: now.clone(),
                context: SousContext::default(),
                done_at: None,
            }
        }
    };
    let was = full(&request.context);
    let done = Request {
        done_at: Some(now),
        ..request
    };
    if let Err(e) = done.save(&sous) {
        say(home, &name, EventLevel::Warn, &format!("{e:#}"));
    }
    let read = Record::read(home, &sous, &name)
        .and_then(|record| write_handoff(&sous, &record).map(|path| (record, path)));
    match read {
        Ok((record, path)) => {
            say(
                home,
                &name,
                EventLevel::Info,
                &format!("its conversation was compacted (it was {was}), with kitchn's record"),
            );
            let text = format!("{}{}", heading(&name, &path), record.bounded().markdown());
            Some(kitchn_core::redact(&text).into_owned())
        }
        Err(e) => {
            say(
                home,
                &name,
                EventLevel::Warn,
                &format!(
                    "its conversation was compacted (it was {was}) without kitchn's record: {e:#}"
                ),
            );
            Some(format!(
                "kitchn compacted this conversation but could not read its records now. \
                 What they said when it asked is in {}. Read it and your journal ({}), and run kitchn status, before you go on.",
                sous.dir().join(HANDOFF).display(),
                sous.journal().display()
            ))
        }
    }
}

/// The sous-chefs a caller may look at and compact.
#[derive(Debug, PartialEq, Eq)]
enum Scope {
    /// Every project's: the owner, and the watcher, which runs as no task.
    House,
    /// Its own project's: a sous-chef.
    Project(String),
}

impl Scope {
    /// The scope of the caller named by `kr_task`. Refuses a worker: what
    /// happens to a sous-chef's conversation is not its to decide.
    fn of(home: &Home, kr_task: Option<&str>) -> Result<Self> {
        use crate::memory::Caller;
        match Caller::of(home, kr_task)? {
            Caller::Owner => Ok(Self::House),
            Caller::SousChef { project } => Ok(Self::Project(project)),
            Caller::Worker(_) => bail!("a worker does not compact a sous-chef's conversation"),
        }
    }

    /// Whether the project `name` is in it. Compared as task ids, which is
    /// how a sous-chef's own name reaches kitchn.
    fn holds(&self, name: &str) -> bool {
        match self {
            Self::House => true,
            Self::Project(own) => {
                let id = |n: &str| crate::sous::task_id(n).ok();
                id(own).is_some_and(|own| id(name) == Some(own))
            }
        }
    }
}

/// `kitchn souschef compact [--confirm]`: each sous-chef the caller may act
/// on in turn, one's failure not stopping the others.
///
/// # Errors
/// When a worker runs it, the settings or the sous-chefs' folder cannot be
/// read, or one or more sous-chefs failed.
pub fn run(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let kr_task = std::env::var("KR_TASK").ok();
    run_as(&home, &RexCli::from_env(), kr_task.as_deref(), confirm)
}

/// [`run`] for the caller named by `kr_task`.
fn run_as(home: &Home, rex: &RexCli, kr_task: Option<&str>, confirm: bool) -> Result<()> {
    let scope = Scope::of(home, kr_task)?;
    let threshold = Config::load(home)?.compact_at_percent;
    if threshold == 0 {
        if !confirm {
            println!("off: compactAtPercent is 0 in the settings");
        }
        return Ok(());
    }
    let mut failed = Vec::new();
    for name in crate::keepalive::recorded(home)? {
        if !scope.holds(&name) {
            continue;
        }
        let sous = Sous::new(home, &name);
        let waits = if confirm {
            compact(home, rex, &sous, threshold)
        } else {
            examine(home, rex, &sous, threshold).map(std::result::Result::err)
        };
        match waits {
            Ok(None) if confirm => println!("{name}: asked to compact"),
            Ok(None) => println!("{name}: would be compacted now"),
            Ok(Some(_)) if confirm => {}
            Ok(Some(wait)) => println!("{name}: not now: {wait}"),
            Err(e) => {
                if confirm {
                    // The watcher keeps no output of its timers.
                    say(
                        home,
                        &name,
                        EventLevel::Warn,
                        &format!("compacting it: {e:#}"),
                    );
                }
                failed.push(format!("{name}: {e:#}"));
            }
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    bail!("{}", failed.join("; "))
}

#[cfg(test)]
mod tests;
