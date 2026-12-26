//! Lines for a worker's pane: typed when its prompt is empty, else kept in
//! `tasks/<id>/orders.json` and typed, oldest first, once it is.
//!
//! Everything kitchn says to a worker goes through [`give`]: an order, an
//! answer, a finished inspection, a job's end. The watcher's minute sweep
//! (`kitchn deliver --pending`) and `kitchn reopen` type what waits
//! ([`sweep`], [`drain`]). The queue is read and written, and the pane typed
//! into, under the task's [`LineLock`], so lines keep their order and two
//! kitchns never type at once; the house lock is held only to stamp the
//! record.
//!
//! A waiting line is marked before it is typed: a kitchn that stops between
//! the two leaves it uncertain, and it is never typed twice.
//!
//! Typed is not yet received: [`turn_after`] says whether the agent started
//! a turn, by its prompt hook.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use kitchn_core::{ActivityKind, BlockId, Home, RexCli, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::message::{MessageId, Waits};
use crate::pane_lock::LineLock;
use crate::screen::{Busy, Look, Typed};

/// The queue's file in the task's folder.
const ORDERS: &str = "orders.json";

/// How long an agent is given to start a turn on a line.
const TURN_WAIT: Duration = Duration::from_secs(8);

/// How often its prompt hook's record is read meanwhile.
const TURN_LOOK: Duration = Duration::from_millis(100);

/// How long the next waiting line waits for the prompt the last one left.
const NEXT_WAIT: Duration = Duration::from_secs(2);

/// What a line means for the task's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Weight {
    /// New work: an earlier `kitchn done` no longer stands, and the task
    /// reads working while it lands.
    Order,
    /// Something to act on: the task reads working while it lands.
    Nudge,
    /// To read: the state is left as it is.
    News,
}

/// A line for a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    /// The text, as typed.
    pub text: String,
    /// What it means for the task's state.
    pub weight: Weight,
    /// The ledger's message it is, if one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageId>,
    /// The number of the worker's question it answers, if one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<u32>,
    /// The inspection it tells of, if one: dropped, not typed, once its cook
    /// has finished with it ([`crate::ops::finished_with`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspection: Option<TaskId>,
}

impl Line {
    /// The line `text`, no message of the ledger.
    pub fn new(weight: Weight, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            weight,
            message: None,
            answers: None,
            inspection: None,
        }
    }
}

/// A line that waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Waiting {
    #[serde(flatten)]
    line: Line,
    /// Set just before it is typed.
    #[serde(default)]
    typing: bool,
    /// Why the last try did not type it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    busy: Option<Busy>,
}

/// What became of a line.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum Given {
    /// Typed and entered; `since` is just before its Enter, for
    /// [`turn_after`].
    Typed {
        /// UTC, to the millisecond.
        since: String,
    },
    /// Kept, and why it could not be typed.
    Queued(Busy),
}

/// A line that was typed or kept, though its task's record could not be
/// marked with it: giving it again would give it twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotStamped;

impl std::fmt::Display for NotStamped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the line was given, but its task's record was not updated")
    }
}

/// Whether an agent took what was typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Turn {
    /// It started a turn.
    Started,
    /// It started none within [`TURN_WAIT`].
    NotStarted,
    /// Its prompt hook never recorded a turn, so none can be seen.
    Unrecorded,
}

fn path(home: &Home, id: &TaskId) -> PathBuf {
    home.task_dir(id).join(ORDERS)
}

/// The lines waiting for `id`, oldest first.
fn waiting(home: &Home, id: &TaskId) -> Result<Vec<Waiting>> {
    let path = path(home, id);
    match fs::read_to_string(&path) {
        Ok(text) => {
            serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Whether any line waits for `id`.
///
/// # Errors
/// When the queue cannot be read.
pub fn any_waits(home: &Home, id: &TaskId) -> Result<bool> {
    Ok(!waiting(home, id)?.is_empty())
}

/// Why the answer to `id`'s question `n` still waits; `None` when it
/// does not.
///
/// # Errors
/// When the queue cannot be read.
pub fn answer_waits(home: &Home, id: &TaskId, n: u32) -> Result<Option<Waits>> {
    waits_where(home, id, |answers| answers == Some(n))
}

/// Why an answer to any of `id`'s questions still waits; `None` when none
/// does.
///
/// # Errors
/// When the queue cannot be read.
pub fn any_answer_waits(home: &Home, id: &TaskId) -> Result<Option<Waits>> {
    waits_where(home, id, |answers| answers.is_some())
}

/// Why a line for `id` whose answered question is as `wanted` still waits.
fn waits_where(
    home: &Home,
    id: &TaskId,
    wanted: impl Fn(Option<u32>) -> bool,
) -> Result<Option<Waits>> {
    let lines = waiting(home, id)?;
    // The first line's reason holds back every line behind it.
    let busy = lines.first().and_then(|first| first.busy);
    Ok(lines
        .iter()
        .any(|w| wanted(w.line.answers))
        .then_some(busy.into()))
}

fn save(home: &Home, id: &TaskId, lines: &[Waiting]) -> Result<()> {
    let path = path(home, id);
    if lines.is_empty() {
        return match fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", path.display()))
            }
            Ok(()) | Err(_) => Ok(()),
        };
    }
    kitchn_core::private::create_dir_all(home.task_dir(id))
        .with_context(|| format!("creating {}", home.task_dir(id).display()))?;
    let tmp = path.with_extension("json.tmp");
    kitchn_core::private::write(&tmp, serde_json::to_string(lines)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// Waits a moment for `block`'s prompt, for a caller about to [`give`]: a
/// dialog that closes or a screen being redrawn is not worth a queue. Call
/// it without a lock; [`give`] looks again.
///
/// # Errors
/// When Rex cannot read the pane.
pub fn await_prompt(rex: &RexCli, block: &BlockId) -> Result<()> {
    match crate::screen::free(rex, block, crate::screen::PROMPT_WAIT)? {
        Look::Free | Look::Busy(_) => Ok(()),
    }
}

/// Gives `meta`'s agent `line`: typed now when its pane shows an empty
/// prompt and nothing waits before it, else queued. The record is stamped
/// as the line's weight says, so tidy leaves the pane to it. `meta` is read
/// under the held [`LineLock`]; the caller holds no house lock.
///
/// # Errors
/// When the queue cannot be read or written, or Rex refuses the line: it is
/// then neither typed nor kept. [`NotStamped`] when it was given and the
/// record could not be written; [`crate::screen::NotSent`] when it was typed
/// and not seen sent.
pub fn give(
    home: &Home,
    rex: &RexCli,
    lines: &LineLock,
    meta: &TaskMeta,
    line: Line,
) -> Result<Given> {
    // Behind what waits, so orders keep their order.
    let before = if waiting(home, &meta.id)?.is_empty() {
        Drained::default()
    } else {
        drain(home, rex, lines, meta)?
    };
    let given = match (before.busy, &meta.block) {
        (Some(busy), _) => Given::Queued(busy),
        (None, None) => Given::Queued(Busy::Closed),
        (None, Some(block)) => {
            let patience = if before.typed == 0 {
                Duration::ZERO
            } else {
                NEXT_WAIT
            };
            // Only waits: what is there is read again as it is typed.
            let _ = crate::screen::free(rex, block, patience)?;
            type_now(home, rex, block, &meta.id, &line)?
        }
    };
    let weight = line.weight;
    let at = match &given {
        Given::Typed { since } => since.clone(),
        Given::Queued(_) => kitchn_core::now_utc_precise(),
    };
    if let Given::Queued(busy) = given {
        let mut lines = waiting(home, &meta.id)?;
        lines.push(Waiting {
            line: Line {
                // Kept on disk: never with a secret.
                text: kitchn_core::redact(&line.text).into_owned(),
                ..line
            },
            typing: false,
            busy: Some(busy),
        });
        save(home, &meta.id, &lines)?;
    }
    stamp(home, &meta.id, weight, &at).context(NotStamped)?;
    Ok(given)
}

/// Types `line` into `block`, the pane of `id`'s agent, if its prompt is
/// empty.
fn type_now(home: &Home, rex: &RexCli, block: &BlockId, id: &TaskId, line: &Line) -> Result<Given> {
    let typed = if let Some(message) = &line.message {
        crate::message::typing(home, message)?;
        let typed = crate::screen::type_message(home, rex, block, &line.text, id);
        if !matches!(typed, Ok(Typed::Entered { .. })) {
            crate::message::not_typed(home, message)?;
        }
        typed
    } else {
        crate::screen::type_line(home, rex, block, &line.text)
    };
    Ok(match typed? {
        Typed::Entered { at } => Given::Typed { since: at },
        Typed::Busy(busy) => Given::Queued(busy),
    })
}

/// Marks the task as the weight of its new line, given at `at`, says. A
/// `kitchn done` after `at` stands: the agent may have finished what the
/// line asked before the house lock was free for this.
fn stamp(home: &Home, id: &TaskId, weight: Weight, at: &str) -> Result<()> {
    let done = match weight {
        Weight::Order => true,
        Weight::Nudge => false,
        Weight::News => return Ok(()),
    };
    home.update(id, |m| {
        if done {
            m.done = m.done.take_if(|d| crate::hook::later_than(&d.at, at));
        }
        m.extra.insert(kitchn_core::ORDER_AT.into(), at.into());
    })?;
    Ok(())
}

/// What one [`drain`] did.
#[derive(Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct Drained {
    /// How many lines were typed.
    pub typed: usize,
    /// Just before the last one's Enter.
    pub since: Option<String>,
    /// Why the rest waits, when some does.
    pub busy: Option<Busy>,
}

/// Types what waits for `meta`, oldest first, while its prompt is empty. A
/// line about an inspection its cook has finished with by then is dropped,
/// and its feed says so.
///
/// # Errors
/// When the queue cannot be read or written, or Rex refuses a line: it
/// stays queued.
pub fn drain(home: &Home, rex: &RexCli, _lines: &LineLock, meta: &TaskMeta) -> Result<Drained> {
    let mut done = Drained::default();
    let mut lines = waiting(home, &meta.id)?;
    while let Some(next) = lines.first().cloned() {
        if next.typing {
            crate::activity::note(
                home,
                meta,
                ActivityKind::Guard,
                &format!(
                    "maybe typed, kitchn stopped meanwhile, so not typed again: {}",
                    next.line.text
                ),
            );
            if let Some(id) = &next.line.message {
                crate::message::uncertain(home, id)?;
            }
            lines.remove(0);
            save(home, &meta.id, &lines)?;
            continue;
        }
        if let Some(inspection) = &next.line.inspection
            && crate::ops::finished_with(home, &meta.id, inspection)
        {
            // Saved first: a drop that is tried again is said once.
            lines.remove(0);
            save(home, &meta.id, &lines)?;
            crate::ops::note_not_typed(home, meta, inspection);
            continue;
        }
        let Some(block) = &meta.block else {
            done.busy = Some(Busy::Closed);
            left_waiting(home, &meta.id, &mut lines, Busy::Closed)?;
            break;
        };
        // The line before it may not have left the prompt yet.
        let patience = if done.typed == 0 {
            Duration::ZERO
        } else {
            NEXT_WAIT
        };
        if let Look::Busy(busy) = crate::screen::free(rex, block, patience)? {
            done.busy = Some(busy);
            left_waiting(home, &meta.id, &mut lines, busy)?;
            break;
        }
        mark(home, &meta.id, &mut lines, true)?;
        match type_now(home, rex, block, &meta.id, &next.line) {
            Ok(Given::Typed { since }) => {
                lines.remove(0);
                save(home, &meta.id, &lines)?;
                done.typed += 1;
                stamp(home, &meta.id, next.line.weight, &since)?;
                if let Some(id) = &next.line.message {
                    crate::message::record_delivered(home, id, &since);
                }
                done.since = Some(since);
                crate::activity::note(
                    home,
                    meta,
                    ActivityKind::Event,
                    &format!("typed what waited: {}", next.line.text),
                );
            }
            Ok(Given::Queued(busy)) => {
                mark(home, &meta.id, &mut lines, false)?;
                left_waiting(home, &meta.id, &mut lines, busy)?;
                done.busy = Some(busy);
                break;
            }
            // Typed, not seen sent: never typed again, and not delivered.
            Err(e) if e.downcast_ref::<crate::screen::NotSent>().is_some() => {
                if let Some(id) = &next.line.message {
                    crate::message::uncertain(home, id)?;
                }
                lines.remove(0);
                save(home, &meta.id, &lines)?;
                crate::activity::note(
                    home,
                    meta,
                    ActivityKind::Guard,
                    &format!("{e:#}, so not typed again: {}", next.line.text),
                );
                return Err(e);
            }
            Err(e) => {
                mark(home, &meta.id, &mut lines, false)?;
                return Err(e);
            }
        }
    }
    Ok(done)
}

/// Keeps why the first line was not typed, for the board.
fn left_waiting(home: &Home, id: &TaskId, lines: &mut [Waiting], busy: Busy) -> Result<()> {
    match lines.first_mut() {
        Some(first) if first.busy != Some(busy) => first.busy = Some(busy),
        Some(_) | None => return Ok(()),
    }
    save(home, id, lines)
}

/// Sets or clears the first line's typing mark.
fn mark(home: &Home, id: &TaskId, lines: &mut [Waiting], typing: bool) -> Result<()> {
    if let Some(first) = lines.first_mut() {
        first.typing = typing;
    }
    save(home, id, lines)
}

/// Types what waits for every open task whose pane is free, and notes in
/// its feed when the agent then started no turn. One task's failure is said
/// and does not stop the others.
///
/// # Errors
/// When the tasks cannot be listed.
pub fn sweep(home: &Home, rex: &RexCli) -> Result<()> {
    let (open, _) = home.open_tasks()?;
    for meta in open.iter().filter(|m| path(home, &m.id).exists()) {
        if let Err(e) = sweep_one(home, rex, &meta.id) {
            eprintln!("kitchn: {}'s waiting orders: {e:#}", meta.id);
        }
    }
    Ok(())
}

/// Types what waits for `id`, then sees whether its agent took it.
///
/// # Errors
/// As [`drain`].
pub fn sweep_one(home: &Home, rex: &RexCli, id: &TaskId) -> Result<()> {
    let lines = LineLock::take(home, id)?;
    let meta = home.load(id)?;
    let done = drain(home, rex, &lines, &meta)?;
    drop(lines);
    if let Some(since) = done.since
        && turn_after(home, id, &since) == Turn::NotStarted
    {
        crate::activity::note(
            home,
            &meta,
            ActivityKind::Guard,
            "a waiting order was typed, but no turn started",
        );
    }
    Ok(())
}

/// Waits, at most [`TURN_WAIT`], for `id`'s agent to start a turn at or
/// after `since`. Call it without a lock.
pub fn turn_after(home: &Home, id: &TaskId, since: &str) -> Turn {
    let until = Instant::now() + TURN_WAIT;
    loop {
        match crate::hook::last_prompt_at(home, id) {
            None => return Turn::Unrecorded,
            Some(at) if !crate::hook::later_than(since, &at) => return Turn::Started,
            Some(_) if Instant::now() >= until => return Turn::NotStarted,
            Some(_) => std::thread::sleep(TURN_LOOK),
        }
    }
}

#[cfg(test)]
mod tests;
