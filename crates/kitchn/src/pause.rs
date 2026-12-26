//! Pausing cooks for load, without freezing a process: a paused cook's
//! agent is closed at a turn boundary and its conversation reopened later.
//!
//! `kitchn pause` (and the watcher, under sustained load: low priority
//! first, then the newest, never a high one) waits until the cook is idle
//! at its prompt. A cook mid-turn is told to reach a safe checkpoint
//! (commit its work in progress, then stop), and the pause waits for that
//! turn's end, at most [`CHECKPOINT_SECS`]. Then kitchn stops the build
//! processes the cook launched, records the conversation and why, and
//! closes its pane. Its state reads `blocked:paused`, never failed.
//!
//! `kitchn resume` (and the watcher once there is room, oldest pause first)
//! reopens the same conversation with a note saying when and why it was
//! paused. Until then it keeps its agent slot and no queued work starts
//! ([`hold`]). A cook with an open question or a push waiting on the owner is
//! never paused, nor one whose questions or run log cannot be read
//! ([`crate::silence`]).

use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    ActivityKind, BlockId, Config, Home, HouseLock, PAUSED, RexCli, Role, TaskId, TaskMeta,
};
use serde::{Deserialize, Serialize};

use crate::hook::later_than;
use crate::load::{Full, History, Priority};
use crate::pane_lock::LineLock;
use crate::screen::{Busy, Typed};
use crate::util::{now_secs, now_utc};

/// The record's field (in [`TaskMeta::extra`]) for a pause waiting on the
/// cook's checkpoint.
pub const PAUSE_ASKED: &str = "pause_asked";

/// How long a pause waits for a cook mid-turn to reach its checkpoint.
pub const CHECKPOINT_SECS: u64 = 15 * 60;

/// How long after the watcher paused a cook for load nothing new starts:
/// the 1-minute load dips as soon as the paused cook's builds stop.
pub const QUIET_SECS: u64 = 5 * 60;

/// What a cook mid-turn is told.
pub const CHECKPOINT: &str = "Order from kitchn: the machine is overloaded and this cook is being paused. Reach a safe checkpoint: commit your work in progress to your branch, then stop and wait at the prompt. This tab then closes, and you resume later in this same conversation.";

/// A paused cook, as its record keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    /// When (UTC).
    pub at: String,
    /// Why, in a word or a line: "load".
    pub why: String,
    /// The agent's conversation, to resume; `None`: its latest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Paused by the watcher rather than by hand.
    #[serde(default)]
    pub auto: bool,
}

impl Paused {
    /// `meta`'s pause, if it is paused.
    #[must_use]
    pub fn of(meta: &TaskMeta) -> Option<Self> {
        serde_json::from_value(meta.extra.get(PAUSED)?.clone()).ok()
    }
}

/// A pause waiting on the cook's checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    /// When the cook was told (UTC, to the millisecond).
    pub at: String,
    /// Why it is paused.
    pub why: String,
    /// Asked by the watcher.
    #[serde(default)]
    pub auto: bool,
    /// Its prompt was covered, so it is still to be told; `at` is then when
    /// that was first tried.
    #[serde(default)]
    pub covered: bool,
}

impl Asked {
    /// `meta`'s pause waiting on its checkpoint, if any.
    #[must_use]
    pub fn of(meta: &TaskMeta) -> Option<Self> {
        serde_json::from_value(meta.extra.get(PAUSE_ASKED)?.clone()).ok()
    }
}

/// What the pause rules read about a cook.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// When its latest turn ended (stop hook).
    pub turn_at: Option<String>,
    /// When its latest turn started (prompt hook).
    pub prompt_at: Option<String>,
    /// When it last started or finished a command.
    pub last_run: Option<String>,
    /// It has a question nobody answered.
    pub open_question: bool,
    /// Why its records cannot tell whether it asked or ran something
    /// ([`crate::silence`]), if they cannot.
    pub unclear: Option<String>,
    /// Its finished work waits on the owner's push or pull request.
    pub push_waiting: bool,
    /// Its conversation, to resume.
    pub session: Option<String>,
}

/// Why `meta` cannot be paused now, if it cannot.
#[must_use]
pub fn refusal(meta: &TaskMeta, facts: &Facts, auto: bool) -> Option<String> {
    if meta.role != Role::Cook {
        return Some(format!("{} is a {}; only cooks pause", meta.id, meta.role));
    }
    if !meta.is_open() || meta.done.is_some() {
        return Some(format!("{} is finished", meta.id));
    }
    if meta.extra.contains_key(PAUSED) {
        return Some(format!("{} is paused already", meta.id));
    }
    if auto && Priority::of(meta) == Priority::High {
        return Some(format!("{} is high priority", meta.id));
    }
    if facts.open_question {
        return Some(format!("{} has an open question", meta.id));
    }
    if let Some(why) = &facts.unclear {
        return Some(format!("{}: {why}", meta.id));
    }
    if facts.push_waiting {
        return Some(format!("{}'s push waits on the owner", meta.id));
    }
    if facts.session.is_none() {
        return Some(format!(
            "{}'s conversation is not recorded yet: it could not resume its own",
            meta.id
        ));
    }
    None
}

/// Whether the cook is idle at its prompt: its latest turn ended after the
/// latest started, it ran nothing after, and (with `since`) the turn ended
/// after the checkpoint order was typed.
#[must_use]
pub fn at_boundary(facts: &Facts, since: Option<&str>) -> bool {
    let Some(turn) = facts.turn_at.as_deref() else {
        return false;
    };
    facts
        .prompt_at
        .as_deref()
        .is_none_or(|p| !later_than(p, turn))
        && facts
            .last_run
            .as_deref()
            .is_none_or(|r| !later_than(r, turn))
        && since.is_none_or(|s| later_than(turn, s))
}

/// The cook's pane.
pub trait Pane {
    /// Whether it is open.
    ///
    /// # Errors
    /// When Rex cannot say.
    fn open(&self) -> Result<bool>;
    /// Types a line into it, when its prompt is empty.
    ///
    /// # Errors
    /// When Rex refuses.
    fn say(&self, text: &str) -> Result<Typed>;
    /// Closes it, then the jobs pane of its cook `meta`, as its record is
    /// under the house `lock`.
    ///
    /// # Errors
    /// When Rex refuses to close the cook's.
    fn close(&self, lock: &HouseLock, meta: &TaskMeta) -> Result<()>;
}

/// A pane through Rex.
pub struct RexPane<'a> {
    /// The house.
    pub home: &'a Home,
    /// Rex.
    pub rex: &'a RexCli,
    /// The pane.
    pub block: BlockId,
}

impl Pane for RexPane<'_> {
    fn open(&self) -> Result<bool> {
        Ok(self.rex.pane_exists(&self.block)?)
    }
    fn say(&self, text: &str) -> Result<Typed> {
        // Not through the task's waiting orders: a checkpoint typed after
        // the pause was given up would stop a cook for nothing.
        crate::screen::type_line(self.home, self.rex, &self.block, text)
    }
    fn close(&self, lock: &HouseLock, meta: &TaskMeta) -> Result<()> {
        self.rex.close_block(&self.block)?;
        crate::jobs_pane::close_after(self.home, self.rex, lock, meta);
        Ok(())
    }
}

/// Where one step of a pause left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Paused: its pane is closed.
    Paused,
    /// Told to reach a checkpoint; waits for its turn to end.
    Asked,
    /// Its prompt is covered: told once it is empty.
    Covered(Busy),
    /// Still mid-turn after the order, still to be told, or being given a
    /// line.
    Waiting,
    /// Mid-turn past [`CHECKPOINT_SECS`]: the pause is given up.
    GaveUp,
    /// Not paused, and why.
    Refused(String),
}

/// One step of pausing `meta`, as its record is now: refused, completed at
/// a turn boundary, the checkpoint order typed, still waiting, or given up.
/// `stop_builds` stops what the cook launched and says how many.
///
/// # Errors
/// When the record cannot be written or Rex refuses.
pub fn step(
    home: &Home,
    meta: &TaskMeta,
    facts: &Facts,
    pane: &impl Pane,
    why: &str,
    auto: bool,
    stop_builds: &mut impl FnMut(&TaskMeta) -> Result<usize>,
) -> Result<Step> {
    let asked = Asked::of(meta);
    let refused = refusal(meta, facts, auto).or_else(|| {
        (!pane.open().unwrap_or(false)).then(|| format!("{}'s tab is closed", meta.id))
    });
    if let Some(r) = refused {
        if asked.is_some() {
            home.update(&meta.id, |m| m.extra.remove(PAUSE_ASKED))?;
        }
        return Ok(Step::Refused(r));
    }
    let (why, auto) = asked
        .as_ref()
        .map_or((why, auto), |a| (a.why.as_str(), a.auto));
    let told_at = asked.as_ref().filter(|a| !a.covered).map(|a| a.at.as_str());
    if at_boundary(facts, told_at) {
        // A line on its way into it starts a new turn: looked at again next
        // time, and none starts until the pane is closed.
        let Some(_lines) = LineLock::try_take(home, &meta.id)? else {
            return Ok(Step::Waiting);
        };
        let stopped = stop_builds(meta)?;
        // As recorded now, and nothing opened beside it until it is paused.
        let lock = home.lock()?;
        let now = home.load(&meta.id)?;
        let changed = if now.block == meta.block {
            refusal(&now, facts, auto)
        } else {
            Some(format!("{}'s tab was replaced meanwhile", meta.id))
        };
        if let Some(r) = changed {
            home.update_held(&lock, &meta.id, |m| m.extra.remove(PAUSE_ASKED))?;
            return Ok(Step::Refused(r));
        }
        let mark = Paused {
            at: now_utc(),
            why: why.to_owned(),
            session: facts.session.clone(),
            auto,
        };
        let meta = close_paused(home, &lock, &now, pane, &mark)?;
        drop(lock);
        crate::activity::note(
            home,
            &meta,
            ActivityKind::Guard,
            &format!(
                "paused: {why}; {stopped} build process(es) stopped, tab closed (kitchn resume {})",
                meta.id
            ),
        );
        return Ok(Step::Paused);
    }
    let Some(asked) = &asked else {
        return checkpoint(home, meta, pane, why, auto, false);
    };
    let asked_secs = kitchn_core::unix_from_utc(&asked.at).unwrap_or(0);
    if now_secs().saturating_sub(asked_secs) > CHECKPOINT_SECS {
        let (meta, _) = home.update(&meta.id, |m| m.extra.remove(PAUSE_ASKED))?;
        crate::activity::note(
            home,
            &meta,
            ActivityKind::Guard,
            &format!(
                "pause given up: still mid-turn {}m after the checkpoint order",
                CHECKPOINT_SECS / 60
            ),
        );
        return Ok(Step::GaveUp);
    }
    if asked.covered {
        return Ok(match checkpoint(home, meta, pane, why, auto, true)? {
            Step::Covered(_) => Step::Waiting,
            step @ (Step::Paused
            | Step::Asked
            | Step::Waiting
            | Step::GaveUp
            | Step::Refused(_)) => step,
        });
    }
    Ok(Step::Waiting)
}

/// Records `meta` paused as `mark`, then closes its pane, so that no state
/// check finds the pane gone and no pause. A close that fails takes the mark
/// back, unless the pane is gone all the same.
fn close_paused(
    home: &Home,
    lock: &HouseLock,
    meta: &TaskMeta,
    pane: &impl Pane,
    mark: &Paused,
) -> Result<TaskMeta> {
    let (paused, asked) = home.update_held(lock, &meta.id, |m| {
        m.extra.insert(PAUSED.into(), serde_json::json!(mark));
        m.extra.remove(PAUSE_ASKED)
    })?;
    let Err(e) = pane.close(lock, &paused) else {
        return Ok(paused);
    };
    if matches!(pane.open(), Ok(false)) {
        return Ok(paused);
    }
    home.update_held(lock, &meta.id, |m| {
        m.extra.remove(PAUSED);
        if let Some(asked) = asked {
            m.extra.insert(PAUSE_ASKED.into(), asked);
        }
    })
    .with_context(|| format!("{} still reads paused, its tab not closed: {e:#}", meta.id))?;
    Err(e)
}

/// Tells `meta`'s cook to reach a checkpoint, or records that it is still to
/// be told (`again`: it was recorded before, and keeps its time).
fn checkpoint(
    home: &Home,
    meta: &TaskMeta,
    pane: &impl Pane,
    why: &str,
    auto: bool,
    again: bool,
) -> Result<Step> {
    // Under the task's line lock until it is recorded: nothing closes the
    // pane under it. Another line on its way: told the next time.
    let Some(_lines) = LineLock::try_take(home, &meta.id)? else {
        return Ok(Step::Waiting);
    };
    let (at, covered) = match pane.say(CHECKPOINT)? {
        Typed::Entered { at } => (at, None),
        Typed::Busy(busy) if again => return Ok(Step::Covered(busy)),
        Typed::Busy(busy) => (kitchn_core::now_utc_millis(), Some(busy)),
    };
    let mark = Asked {
        at,
        why: why.to_owned(),
        auto,
        covered: covered.is_some(),
    };
    let (meta, ()) = home.update(&meta.id, |m| {
        m.extra.insert(PAUSE_ASKED.into(), serde_json::json!(mark));
    })?;
    let said = match covered {
        None => format!("pausing ({why}): told to reach a checkpoint first"),
        Some(busy) => format!("pausing ({why}): to be told to reach a checkpoint, but {busy}"),
    };
    crate::activity::note(home, &meta, ActivityKind::Guard, &said);
    Ok(covered.map_or(Step::Asked, Step::Covered))
}

/// Whether the task has a question nobody answered, and when it last ran
/// something; `Err`, why its records cannot tell. A turn file that cannot
/// be read needs no word here: without a turn's end it is at no boundary.
fn asked_and_ran(
    home: &Home,
    id: &TaskId,
    now: std::time::SystemTime,
) -> Result<(bool, Option<String>), String> {
    let asked = crate::silence::questions(home, id, now)?
        .iter()
        .any(|q| q.answered_at.is_none());
    Ok((asked, crate::silence::last_run_at(home, id, now)?))
}

/// What the pause rules read about `meta` now.
fn facts(home: &Home, rex: &RexCli, open: &[TaskMeta], meta: &TaskMeta) -> Facts {
    let state = crate::status::steady_state(home, meta, kitchn_core::state_of(home, meta, rex))
        .unwrap_or(kitchn_core::TaskState::Failed);
    let waiting = crate::lane::cook_facts(home, rex, open, meta, &state).waiting;
    let now = std::time::SystemTime::now();
    let (last_run, open_question, unclear) = match asked_and_ran(home, &meta.id, now) {
        Ok((asked, ran)) => (ran, asked, None),
        Err(why) => (None, false, Some(why)),
    };
    Facts {
        turn_at: crate::hook::last_turn(home, &meta.id).map(|t| t.at),
        prompt_at: crate::hook::last_prompt_at(home, &meta.id),
        last_run,
        open_question,
        unclear,
        push_waiting: matches!(
            waiting,
            Some(
                crate::lane::Waiting::Push(_)
                    | crate::lane::Waiting::Pr
                    // Its push comes after the job.
                    | crate::lane::Waiting::Job
                    // And after what blocks it.
                    | crate::lane::Waiting::Blocked
            )
        ),
        session: crate::hook::recorded_session(home, &meta.id),
    }
}

/// Stops (SIGTERM) the build processes `meta` launched: only those its
/// worktree owns that are its work and build programs or under one.
///
/// # Errors
/// When the processes cannot all be read.
pub fn stop_builds(meta: &TaskMeta) -> Result<usize> {
    let Some(wt) = meta.worktree.as_deref() else {
        return Ok(0);
    };
    let machine = crate::procs::read_machine()?;
    if !machine.complete {
        bail!("lsof could not read every process; nothing stopped");
    }
    let mut stopped = 0;
    for p in crate::procs::builds(&machine.of_worktree(wt)) {
        let ok = Command::new("kill")
            .args(["-TERM", &p.pid.to_string()])
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            stopped += 1;
        }
    }
    Ok(stopped)
}

/// One pause step for `meta` against the live machine.
fn step_live(
    home: &Home,
    rex: &RexCli,
    open: &[TaskMeta],
    meta: &TaskMeta,
    why: &str,
    auto: bool,
) -> Result<Step> {
    let Some(block) = meta.block.clone() else {
        return Ok(Step::Refused(format!("{} has no tab", meta.id)));
    };
    let facts = facts(home, rex, open, meta);
    step(
        home,
        meta,
        &facts,
        &RexPane { home, rex, block },
        why,
        auto,
        &mut stop_builds,
    )
}

/// `kitchn pause TASK [WHY]`: pauses it at its next turn boundary, waiting
/// for the checkpoint at most [`CHECKPOINT_SECS`].
///
/// # Errors
/// When it is refused or given up, or Rex or the record fail.
pub fn run_pause(task: &str, why: &str) -> Result<()> {
    let home = Home::from_env()?;
    crate::caller::require_lead(&home, "kitchn pause")?;
    // Once told to reach a checkpoint, the cook is paused at it.
    crate::pipe::outlive_reader();
    let rex = RexCli::from_env();
    let id = TaskId::new(task)?;
    let why = if why.trim().is_empty() {
        "load"
    } else {
        why.trim()
    };
    loop {
        let (open, _) = home.open_tasks()?;
        let meta = home.load(&id)?;
        match step_live(&home, &rex, &open, &meta, why, false)? {
            Step::Paused => {
                println!("paused {id}: kitchn resume {id} brings it back");
                return Ok(());
            }
            Step::Asked => println!("{id} is mid-turn: told to reach a checkpoint; waiting"),
            Step::Covered(busy) => {
                println!("{id} is mid-turn, but {busy}: told to reach a checkpoint once it can be");
            }
            Step::Waiting => {}
            Step::GaveUp => bail!(
                "{id} stayed mid-turn {}m after the checkpoint order; not paused",
                CHECKPOINT_SECS / 60
            ),
            Step::Refused(why) => bail!("not paused: {why}"),
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// The note a resumed cook gets as its first message.
#[must_use]
pub fn resume_note(p: &Paused) -> String {
    format!(
        "You were paused for {} at {}; continue where you left off.",
        p.why, p.at
    )
}

/// Resumes paused `meta` through `reopen` (its recorded conversation and the
/// note), then clears its mark. Kept paused when the reopen fails.
///
/// # Errors
/// When it is not paused, the reopen fails or the record cannot be written.
pub fn resume_with(
    home: &Home,
    meta: &TaskMeta,
    reopen: impl FnOnce(Option<&str>, &str) -> Result<()>,
) -> Result<()> {
    let Some(p) = Paused::of(meta) else {
        bail!("{} is not paused", meta.id);
    };
    if p.session.is_none() {
        bail!(
            "{} has no conversation recorded: reopen it by hand (kitchn reopen) rather than resume another",
            meta.id
        );
    }
    reopen(p.session.as_deref(), &resume_note(&p))?;
    let (meta, _) = home.update(&meta.id, |m| m.extra.remove(PAUSED))?;
    crate::activity::note(
        home,
        &meta,
        ActivityKind::Event,
        &format!("resumed (paused for {} at {})", p.why, p.at),
    );
    Ok(())
}

/// Resumes `meta` in a new tab on its recorded conversation.
fn resume_live(home: &Home, rex: &RexCli, meta: &TaskMeta) -> Result<()> {
    crate::account::use_root(home, &meta.root)?;
    resume_with(home, meta, |session, note| {
        crate::tidy::reopen_with(home, rex, meta.id.as_str(), Some(note), session).map(drop)
    })
}

/// `kitchn resume TASK`.
///
/// # Errors
/// When it is not paused or its tab does not open.
pub fn run_resume(task: &str) -> Result<()> {
    let home = Home::from_env()?;
    crate::caller::require_lead(&home, "kitchn resume")?;
    // As `kitchn reopen`: the tab is made ready after it is printed.
    crate::pipe::outlive_reader();
    let meta = home.load(&TaskId::new(task)?)?;
    resume_live(&home, &RexCli::from_env(), &meta)
}

/// A cook the watcher may pause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The task.
    pub id: TaskId,
    /// Its priority.
    pub priority: Priority,
    /// When it started (UTC; sorts as time).
    pub created_at: String,
}

/// The next cook to pause: never a high one; low first, then the newest.
#[must_use]
pub fn next_to_pause(cooks: &[Candidate]) -> Option<&TaskId> {
    cooks
        .iter()
        .filter(|c| c.priority != Priority::High)
        .min_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| b.created_at.cmp(&a.created_at))
        })
        .map(|c| &c.id)
}

/// `meta`'s pause when it is a paused cook that comes back by itself: not
/// one released, marked done or parked since. Only such a cook keeps its
/// slot, holds the queue and is resumed by the watcher.
#[must_use]
pub fn comes_back(meta: &TaskMeta) -> Option<Paused> {
    let settled =
        !meta.is_open() || meta.done.is_some() || meta.extra.contains_key(crate::lane::PARKED);
    if settled { None } else { Paused::of(meta) }
}

/// The paused cooks among `open` that come back ([`comes_back`]) in the
/// order they resume: oldest pause first.
#[must_use]
pub fn resume_queue(open: &[TaskMeta]) -> Vec<(&TaskMeta, Paused)> {
    let mut q: Vec<(&TaskMeta, Paused)> = open
        .iter()
        .filter_map(|m| Some((m, comes_back(m)?)))
        .collect();
    q.sort_by(|a, b| a.1.at.cmp(&b.1.at).then_with(|| a.0.id.cmp(&b.0.id)));
    q
}

/// Why nothing new may start at `now` on account of pauses, whatever the
/// load: a paused cook resumes first, and nothing starts while the watcher
/// waits on a cook's checkpoint to pause it, nor within [`QUIET_SECS`] of
/// its latest pause.
///
/// # Errors
/// When the tasks cannot be read.
pub fn hold(home: &Home, now: u64) -> Result<Option<Full>> {
    let (open, _) = home.open_tasks()?;
    let cooks = resume_queue(&open).len();
    if cooks > 0 {
        return Ok(Some(Full::Paused { cooks }));
    }
    if open
        .iter()
        .any(|m| m.is_open() && m.done.is_none() && Asked::of(m).is_some_and(|a| a.auto))
    {
        return Ok(Some(Full::Pausing));
    }
    let just = History::read(home)
        .paused_at
        .and_then(|at| now.checked_sub(at))
        .is_some_and(|ago| ago < QUIET_SECS);
    Ok(just.then_some(Full::JustPaused))
}

/// What the board says of a paused cook: "paused: load since <at> · 2nd
/// to resume".
#[must_use]
pub fn mark(open: &[TaskMeta], meta: &TaskMeta) -> Option<String> {
    let q = resume_queue(open);
    let (n, (_, p)) = q.iter().enumerate().find(|(_, (m, _))| m.id == meta.id)?;
    let at = p.at.get(11..16).unwrap_or(&p.at);
    Some(format!(
        "paused: {} since {at} · #{} to resume",
        p.why,
        n + 1
    ))
}

/// What one minute of the watcher does about pauses, decided from the
/// load: resume the oldest paused cook, pause one more, or nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Leave things be.
    Nothing,
    /// Pause the next cook ([`next_to_pause`]).
    Pause,
    /// Resume the oldest paused cook.
    Resume,
}

/// The minute's plan: pause while the load has stayed over its threshold
/// twice the slowdown's wait (slowing builds did not do), resume once the
/// load is calm and an agent slot is free. One pause in flight at a time.
#[must_use]
pub fn plan(
    history: &History,
    config: &Config,
    now: u64,
    room: bool,
    pausing: bool,
    paused: usize,
) -> Plan {
    let threshold = config.load_threshold_percent;
    let long = config.slow_after_minutes.saturating_mul(2);
    if history.sustained(threshold, long, now) {
        return if pausing { Plan::Nothing } else { Plan::Pause };
    }
    let calm = history.latest(now).is_some_and(|s| s.calm(threshold));
    if paused > 0 && !pausing && calm && room {
        Plan::Resume
    } else {
        Plan::Nothing
    }
}

/// The watcher's minute: carries on pauses waiting on a checkpoint, then
/// pauses one more cook or resumes the oldest paused one, as [`plan`] says.
/// A pause made for load is noted in `history`.
///
/// # Errors
/// When the tasks cannot be read.
pub fn tick(home: &Home, config: &Config, history: &mut History) -> Result<()> {
    let now = now_secs();
    let rex = RexCli::from_env();
    let (open, _) = home.open_tasks()?;
    let mut pausing = false;
    for m in open.iter().filter(|m| m.extra.contains_key(PAUSE_ASKED)) {
        let auto = Asked::of(m).is_some_and(|a| a.auto);
        match step_live(home, &rex, &open, m, "load", true) {
            Ok(Step::Asked | Step::Covered(_) | Step::Waiting) => pausing = true,
            Ok(Step::Paused) if auto => history.paused_at = Some(now),
            Ok(Step::Paused | Step::GaveUp | Step::Refused(_)) => {}
            Err(e) => eprintln!("kitchn load: {}: {e:#}", m.id),
        }
    }
    let paused = resume_queue(&open).len();
    // Each paused cook's slot is its own to resume in.
    let taken = crate::queue::active(home, &rex)?;
    let room = crate::load::room(
        taken.saturating_sub(u16::try_from(paused).unwrap_or(u16::MAX)),
        crate::load::max_agents(config),
        history.latest(now),
        config.load_threshold_percent,
    )
    .is_ok();
    match plan(history, config, now, room, pausing, paused) {
        Plan::Nothing => Ok(()),
        Plan::Resume => {
            let queue = resume_queue(&open);
            let Some((m, _)) = queue.first() else {
                return Ok(());
            };
            resume_live(home, &rex, m).with_context(|| format!("resuming {}", m.id))
        }
        Plan::Pause => {
            let cooks: Vec<Candidate> = open
                .iter()
                .filter(|m| m.role == Role::Cook && m.block.is_some())
                .filter(|m| !m.extra.contains_key(PAUSED) && m.done.is_none())
                // Paused, a parked one would not come back.
                .filter(|m| !m.extra.contains_key(crate::lane::PARKED))
                .filter(|m| {
                    crate::status::steady_state(home, m, kitchn_core::state_of(home, m, &rex))
                        .is_ok_and(|s| s.is_live())
                })
                .map(|m| Candidate {
                    id: m.id.clone(),
                    priority: Priority::of(m),
                    created_at: m.created_at.clone().unwrap_or_default(),
                })
                .collect();
            let Some(id) = next_to_pause(&cooks) else {
                return Ok(());
            };
            let Some(m) = open.iter().find(|m| &m.id == id) else {
                return Ok(());
            };
            match step_live(home, &rex, &open, m, "load", true)? {
                Step::Refused(why) => eprintln!("kitchn load: not pausing {id}: {why}"),
                Step::Paused => history.paused_at = Some(now),
                Step::Asked | Step::Covered(_) | Step::Waiting | Step::GaveUp => {}
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
