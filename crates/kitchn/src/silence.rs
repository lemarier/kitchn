//! What a task last asked, ran and did, for what acts on its silence: tidy
//! closes its tab, a pause closes its agent, the heartbeat calls it idle.
//!
//! A record that cannot be read is not a silent one, so each reader here
//! gives `Err`, why the record cannot tell: the file cannot be read, or
//! something in it does not read, which may be news. Unreadable text is no
//! older than the file's last write, so once that is [`QUIET`] ago only
//! what does read counts.

use std::time::{Duration, SystemTime};

use kitchn_core::{Activity, ActivityKind, Home, Lines, Question, TaskId, read_lines};

use crate::hook::{RunEvent, Turn};

/// How long nothing may have happened before a task counts as quiet.
pub const QUIET: Duration = Duration::from_secs(600);

/// The entries of the task's `what`, unless it cannot tell.
fn sure<T>(
    read: kitchn_core::Result<Lines<T>>,
    what: &str,
    now: SystemTime,
) -> Result<Vec<T>, String> {
    let lines = read.map_err(|e| format!("its {what} could not be read: {e}"))?;
    if lines.in_doubt(now, QUIET) {
        return Err(format!(
            "its {what} has a line that cannot be read, and was written to less than 10 minutes ago"
        ));
    }
    Ok(lines.entries)
}

fn reads(at: &str) -> bool {
    kitchn_core::unix_nanos_from_utc(at).is_some()
}

/// What the task's feed heard from it or about it: pings, events,
/// questions, its latest message; the guards' own notes do not count.
///
/// # Errors
/// Why the feed cannot tell.
pub fn heard(home: &Home, id: &TaskId, now: SystemTime) -> Result<Vec<Activity>, String> {
    let mut entries = sure(kitchn_core::read_activity(home, id), "feed", now)?;
    entries.retain(|a| a.kind != ActivityKind::Guard);
    Ok(entries)
}

/// The task's questions, oldest first.
///
/// # Errors
/// Why its questions file cannot tell.
pub fn questions(home: &Home, id: &TaskId, now: SystemTime) -> Result<Vec<Question>, String> {
    sure(kitchn_core::read_questions(home, id), "questions file", now)
}

/// When the task's agent last started or finished a command, as
/// [`crate::hook::last_run_at`]; a time that does not read is passed over,
/// so it hides no earlier one.
///
/// # Errors
/// Why its run log cannot tell.
pub fn last_run_at(home: &Home, id: &TaskId, now: SystemTime) -> Result<Option<String>, String> {
    let path = home.task_dir(id).join("runs.jsonl");
    let log = read_lines(
        path,
        |l| l.into(),
        |e: &RunEvent| e.ran_at().is_none_or(reads),
    );
    Ok(sure(log, "run log", now)?
        .iter()
        .rev()
        .filter_map(RunEvent::ran_at)
        .find(|at| reads(at))
        .map(str::to_owned))
}

/// The task's latest turn end, if its agent has a stop hook. The hook
/// empties the file before it writes the turn, so an empty one is
/// unreadable, not a task without a turn.
///
/// # Errors
/// Why its turn file cannot tell.
pub fn last_turn(home: &Home, id: &TaskId, now: SystemTime) -> Result<Option<Turn>, String> {
    let path = home.task_dir(id).join("turn.json");
    let turn = read_lines(path, |l| l.into(), |t: &Turn| reads(&t.at)).map(|mut turn| {
        if turn.written.is_some() && turn.entries.is_empty() {
            turn.unreadable = turn.unreadable.max(1);
        }
        turn
    });
    Ok(sure(turn, "turn file", now)?.pop())
}
