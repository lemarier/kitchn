//! `kitchn status`.

use std::io::Write;

use std::fs;

use anyhow::{Context, Result};

use crate::human::{self, Cell, Glyph, Look, Table, Tone};
use crate::lane::Lane;
use crate::planner::Stand;
use kitchn_core::{
    Cause, Home, Observation, RexCli, TaskId, TaskMeta, TaskState, output_path, state_of, state_why,
};
use serde::{Deserialize, Serialize};

/// The last state `status --record` recorded for a task, in its folder.
pub const OBSERVED: &str = "observed.json";

/// A recorded state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Observed {
    state: TaskState,
    /// What decided it.
    cause: String,
    /// When it was first seen.
    at: String,
    /// The task read failed once, and why: held in `state` until a second
    /// look agrees ([`doubted`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failing: Option<String>,
}

/// What a recorded look decided.
#[derive(Debug, PartialEq, Eq)]
struct Settled {
    /// The state to report.
    state: TaskState,
    /// The record to keep, when it changed.
    record: Option<Observed>,
    /// The feed's line for a change of state.
    event: Option<String>,
}

/// Whether a first read of `seen` after `prev` may be passing: a done task
/// that reads failed, or a pane that is only a shell, which Rex shows for a
/// moment before it brings a restored agent back.
fn doubted(prev: &Observed, seen: &Observation) -> bool {
    seen.state == TaskState::Failed
        && prev.state != TaskState::Failed
        && prev.failing.is_none()
        && (prev.state == TaskState::Done || seen.cause == Cause::ShellOnly)
}

/// The state to report after `seen`, given the last `prev` recorded: a
/// failure that may be passing ([`doubted`]) leaves the state as it was
/// until the next look reads failed too; every change of state says what
/// decided it.
fn settle(prev: Option<&Observed>, seen: &Observation, at: &str) -> Settled {
    let why = seen.to_string();
    if let Some(p) = prev
        && doubted(p, seen)
    {
        return Settled {
            state: p.state.clone(),
            record: Some(Observed {
                failing: Some(why),
                ..p.clone()
            }),
            event: None,
        };
    }
    let unchanged = prev.is_some_and(|p| p.state == seen.state && p.failing.is_none());
    Settled {
        state: seen.state.clone(),
        record: (!unchanged).then(|| Observed {
            state: seen.state.clone(),
            cause: why.clone(),
            at: at.to_owned(),
            failing: None,
        }),
        event: prev
            .filter(|p| p.state != seen.state)
            .map(|p| format!("state {} → {} ({why})", p.state, seen.state)),
    }
}

/// What the watcher last recorded for a task (`status --record`).
fn observed(home: &Home, id: &TaskId) -> Option<Observed> {
    fs::read_to_string(home.task_dir(id).join(OBSERVED))
        .ok()
        .and_then(|t| serde_json::from_str::<Observed>(&t).ok())
}

/// The state the watcher last settled for a task (`status --record`).
fn last_settled(home: &Home, id: &TaskId) -> Option<TaskState> {
    observed(home, id).map(|o| o.state)
}

/// The state the watcher last settled for a task and when it first saw it
/// (UTC, as [`crate::util::now_utc`]).
pub(crate) fn settled_at(home: &Home, id: &TaskId) -> Option<(TaskState, String)> {
    observed(home, id).map(|o| (o.state, o.at))
}

/// When the watcher first saw a task in `state` (UTC), if that is the
/// state it settled last: how long a failure or a held pane has lasted.
#[must_use]
pub fn settled_since(home: &Home, id: &TaskId, state: &TaskState) -> Option<String> {
    observed(home, id)
        .filter(|o| o.state == *state && o.failing.is_none())
        .map(|o| o.at)
}

/// A reader's state for a task that does not record it (the board, plain
/// `status`, `wait`): a task the watcher last settled done stays done on a
/// failed or unreadable read, which only the watcher's second look turns
/// failed. Any other read error is returned.
pub fn steady_state(
    home: &Home,
    meta: &TaskMeta,
    read: Result<TaskState, kitchn_core::Error>,
) -> Result<TaskState> {
    let done_before = || last_settled(home, &meta.id) == Some(TaskState::Done);
    match read {
        Ok(TaskState::Failed) | Err(_) if done_before() => Ok(TaskState::Done),
        Ok(state) => Ok(state),
        Err(e) => Err(e.into()),
    }
}

/// Whether `meta`'s agent counts as at work, and so holds a seat: its state
/// is live and it is no planner that waits ([`crate::planner`]), or its pane
/// is only a shell and the watcher has not settled that yet, since Rex may
/// still bring the agent back ([`doubted`]).
///
/// # Errors
/// When its state cannot be read: it may be at work.
pub fn at_work(home: &Home, meta: &TaskMeta, rex: &impl kitchn_core::Rex) -> Result<bool> {
    let read = kitchn_core::observe_why(home, meta, rex);
    if let Ok(seen) = &read
        && seen.state == TaskState::Failed
        && seen.cause == Cause::ShellOnly
    {
        return Ok(last_settled(home, &meta.id) != Some(TaskState::Failed));
    }
    let state = steady_state(home, meta, read.map(|seen| seen.state))?;
    Ok(crate::planner::holds_seat(home, rex, meta, &state))
}

/// How long a failed look waits for the house lock before it is left to
/// the next one.
const RECORD_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// What a recorded look saw.
struct Looked {
    /// The record it was read from.
    meta: TaskMeta,
    seen: Observation,
    /// The state to report.
    state: TaskState,
}

/// Looks at `meta`'s task and records its state and any change of it. A
/// failure is recorded under the house lock, which `kitchn done` saves its
/// mark under, on the record as it is then: a task marked done since `meta`
/// was read is looked at again with its mark. While the lock is busy (a
/// dishwash) a failure is reported and left to the next look to record.
fn look(home: &Home, rex: &RexCli, meta: &TaskMeta) -> Result<Looked> {
    let seen = state_why(home, meta, rex)?;
    let _house = if seen.state == TaskState::Failed {
        let house = home.try_lock(RECORD_PATIENCE)?;
        if meta.done.is_none() {
            let now = home.load(&meta.id)?;
            if now.done.is_some() {
                drop(house);
                return look(home, rex, &now);
            }
        }
        if house.is_none() {
            let state = steady_state(home, meta, Ok(TaskState::Failed))?;
            return Ok(Looked {
                meta: meta.clone(),
                seen,
                state,
            });
        }
        house
    } else {
        None
    };
    let path = home.task_dir(&meta.id).join(OBSERVED);
    // An unreadable record is a first look: it is written again.
    let prev: Option<Observed> = fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let settled = settle(prev.as_ref(), &seen, &crate::util::now_utc());
    if let Some(record) = &settled.record {
        let tmp = path.with_extension("json.tmp");
        kitchn_core::private::write(&tmp, serde_json::to_string(record)?)
            .and_then(|()| fs::rename(&tmp, &path))
            .with_context(|| format!("writing {}", path.display()))?;
    }
    if let Some(event) = &settled.event {
        crate::activity::note(home, meta, kitchn_core::ActivityKind::Event, event);
    }
    Ok(Looked {
        meta: meta.clone(),
        seen,
        state: settled.state,
    })
}

/// The task's state as `status --record` reports it, recording the look.
fn recorded_state(home: &Home, rex: &RexCli, meta: &TaskMeta) -> Result<(TaskState, String)> {
    let Looked { meta, seen, state } = look(home, rex, meta)?;
    // A failure is never left silent: retried once, or asked about.
    crate::incident::follow(home, rex, &meta, &seen, &state);
    // A question in the worker's own dialog reaches its sous-chef, and is
    // withdrawn once the dialog is gone.
    crate::dialog::follow(home, rex, &meta, &seen, &state);
    if state == TaskState::Done {
        crate::tidy::close_finished_research(home, rex, &meta);
    }
    Ok((state, seen.to_string()))
}

/// The open tasks for the watcher's look at them all, once the released
/// ones, which it does not look at, have no dialog question left open.
fn tasks_to_watch(home: &Home) -> Result<Vec<TaskMeta>> {
    let (all, bad) = home.all_tasks()?;
    say_skipped(&bad);
    let (open, released): (Vec<_>, Vec<_>) = all.into_iter().partition(TaskMeta::is_open);
    crate::dialog::released(home, &released);
    Ok(open)
}

fn say_skipped(bad: &[kitchn_core::Error]) {
    for e in bad {
        eprintln!("kitchn: skipped a task: {e}");
    }
}

/// Loads the open tasks, or the named ones, with bad records reported on stderr.
pub fn load_tasks(home: &Home, ids: &[String]) -> Result<Vec<TaskMeta>> {
    if ids.is_empty() {
        let (open, bad) = home.open_tasks()?;
        say_skipped(&bad);
        return Ok(open);
    }
    ids.iter()
        .map(|s| {
            let id = TaskId::new(s)?;
            home.load(&id).with_context(|| format!("loading task {id}"))
        })
        .collect()
}

pub fn run(json: bool, record: bool, list: List, ids: &[String]) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let tasks = if record && ids.is_empty() {
        tasks_to_watch(&home)?
    } else {
        load_tasks(&home, ids)?
    };
    let mut out = std::io::stdout().lock();
    if json {
        let rows = tasks
            .iter()
            .map(|m| {
                let (state, cause) = if record {
                    recorded_state(&home, &rex, m)?
                } else {
                    match state_why(&home, m, &rex) {
                        Ok(seen) => {
                            let state = steady_state(&home, m, Ok(seen.state.clone()))?;
                            (state, seen.to_string())
                        }
                        Err(e) => {
                            let cause = format!("unreadable: {e}");
                            (steady_state(&home, m, Err(e))?, cause)
                        }
                    }
                };
                // A recorded look may have written an incident: the record
                // as it is after it.
                let now;
                let m = if record {
                    now = home.load(&m.id).unwrap_or_else(|_| m.clone());
                    &now
                } else {
                    m
                };
                let stand = crate::planner::stand(&home, &rex, m, &state);
                let mut v = serde_json::to_value(m)?;
                if let Some(obj) = v.as_object_mut() {
                    if let Some(on) = stand.as_ref().and_then(Stand::waits_for) {
                        obj.insert("waiting_for".into(), on.to_string().into());
                    }
                    obj.insert("state".into(), state.to_string().into());
                    obj.insert("cause".into(), cause.into());
                    obj.insert("short_name".into(), human::event_name(m).into());
                    obj.insert(
                        "output".into(),
                        output_path(&home, m).display().to_string().into(),
                    );
                }
                Ok(v)
            })
            .collect::<Result<Vec<_>>>()?;
        serde_json::to_writer(&mut out, &rows)?;
        writeln!(out)?;
        return Ok(());
    }
    // A cook's lane may rest on its inspections, which are open tasks
    // even when only the cook is named.
    let rows = if ids.is_empty() {
        read_rows(&home, &rex, &tasks, &tasks)?
    } else {
        read_rows(&home, &rex, &tasks, &home.open_tasks()?.0)?
    };
    let asks = if ids.is_empty() {
        owner_questions(&home)
    } else {
        Vec::new()
    };
    // Named tasks are all shown.
    let list = List {
        all: list.all || !ids.is_empty(),
        ..list
    };
    write!(out, "{}", render(&Look::stdout(), &rows, &asks, list))?;
    if ids.is_empty() {
        for line in load_lines(&home) {
            writeln!(out, "{line}")?;
        }
    }
    if ids.is_empty()
        && let Some(line) = crate::dishwash::trash_line(&home)
    {
        writeln!(out, "\n{line}")?;
    }
    Ok(())
}

/// The machine's load when it is high, and what waits for room, as
/// `kitchn status` ends with them; nothing when all is calm.
fn load_lines(home: &Home) -> Vec<String> {
    let threshold = kitchn_core::Config::load(home).map_or_default(|c| c.load_threshold_percent);
    let now = crate::util::now_secs();
    let history = crate::load::History::read(home);
    let entries = crate::queue::all(home);
    let queued = crate::queue::lines(&entries, now);
    let waiting = entries.iter().filter(|e| e.waits()).count();
    let Some(head) = crate::load::status_line(history.latest(now), threshold, waiting) else {
        return queued;
    };
    let mut lines = vec![String::new(), head];
    lines.extend(queued.into_iter().map(|l| format!("  {l}")));
    lines
}

/// The rows of `tasks`, each in its lane; `open` holds the inspections a
/// cook's lane may rest on.
fn read_rows(home: &Home, rex: &RexCli, tasks: &[TaskMeta], open: &[TaskMeta]) -> Result<Vec<Row>> {
    tasks
        .iter()
        .map(|meta| {
            let state = steady_state(home, meta, state_of(home, meta, rex))?;
            let stand = crate::planner::stand(home, rex, meta, &state);
            let lane = crate::lane::of_task(home, rex, open, meta, &state, stand.as_ref());
            let heard = kitchn_core::recent_activity(home, &meta.id, 1)
                .pop()
                .map(|a| a.at)
                .or_else(|| meta.created_at.clone());
            Ok(Row {
                blocked: lane == Lane::Waiting && crate::ready::blocked(home, meta),
                output: output_path(home, meta),
                meta: meta.clone(),
                ready: lane.still_ready(crate::ready::shown(home, meta, &state)),
                state,
                heard,
                lane,
                stand,
            })
        })
        .collect()
}

/// Each open task's id and lane, as plain `status` groups them.
#[cfg(test)]
pub(crate) fn lanes(home: &Home, rex: &RexCli) -> Result<Vec<(String, Lane)>> {
    let open = home.open_tasks()?.0;
    Ok(read_rows(home, rex, &open, &open)?
        .into_iter()
        .map(|r| (r.meta.id.to_string(), r.lane))
        .collect())
}

/// How many settled tasks plain `status` shows without `--all`, newest
/// first.
const SETTLED_SHOWN: usize = 10;

/// The widest a task id is shown, cut in its middle past it: the title
/// gets the rest of the line.
const ID_CELLS: usize = 32;

/// What plain `status` lists beyond its default.
#[derive(Debug, Clone, Copy, Default)]
pub struct List {
    /// Each task's output path.
    pub paths: bool,
    /// Every settled task, not only the newest [`SETTLED_SHOWN`].
    pub all: bool,
}

/// A sous-chef's open question to the owner.
#[derive(Debug)]
struct Asked {
    /// The sous-chef's project.
    project: String,
    n: u32,
    text: String,
    at: String,
}

/// Every sous-chef's open questions to the owner, oldest first.
fn owner_questions(home: &Home) -> Vec<Asked> {
    let Ok(dirs) = fs::read_dir(home.root().join("sous")) else {
        return Vec::new();
    };
    let mut asks: Vec<Asked> = dirs
        .filter_map(std::result::Result::ok)
        .filter_map(|d| d.file_name().to_str().map(str::to_owned))
        .filter_map(|project| Some((crate::sous::task_id(&project).ok()?, project)))
        .flat_map(|(id, project)| {
            kitchn_core::questions(home, &id)
                .into_iter()
                .filter(kitchn_core::Question::is_open)
                .map(move |q| Asked {
                    project: project.clone(),
                    n: q.n,
                    text: q.text,
                    at: q.asked_at,
                })
        })
        .collect();
    asks.sort_by(|a, b| a.at.cmp(&b.at));
    asks
}

/// A task as plain `status` shows it.
#[derive(Debug)]
struct Row {
    meta: TaskMeta,
    state: TaskState,
    /// When it was last heard from (its latest activity, else its start).
    heard: Option<String>,
    output: std::path::PathBuf,
    /// Its lane, by [`crate::lane::of_task`].
    lane: Lane,
    /// What a finished cook's branch was found ready for.
    ready: Option<crate::ready::ReadyFor>,
    /// Whether it waits, finished, on what its report says blocks it.
    blocked: bool,
    /// Where it stands by [`crate::planner::stand`], when that says.
    stand: Option<Stand>,
}

/// A group's heading and count in plain `status`. The group is the task's
/// [`Lane`], the board's rule; what needs the owner among tasks is stuck
/// (failed, held by a prompt, or sound work waiting on a push), apart
/// from the sous-chefs' questions.
const fn heading(lane: Lane) -> &'static str {
    match lane {
        Lane::NeedsYou => "STUCK",
        Lane::Working => "WORKING",
        Lane::Waiting => "WAITING",
        Lane::Settled => "SETTLED",
        Lane::Parked => "PARKED",
        Lane::Paused => "PAUSED",
    }
}

fn count(lane: Lane, n: usize) -> String {
    match lane {
        Lane::NeedsYou => format!("{n} stuck"),
        Lane::Working => format!("{n} working"),
        Lane::Waiting => format!("{n} waiting"),
        Lane::Settled => format!("{n} settled"),
        Lane::Parked => format!("{n} parked"),
        Lane::Paused => format!("{n} paused"),
    }
}

/// Where a task stands: what a planner waits for, why an unfinished cook's
/// answer is not typed yet, the job of its own it waits for, that its report
/// says it is blocked, what its finished branch is ready for, its pull
/// request in review, else its state.
fn stands(r: &Row) -> String {
    if let Some(stand) = &r.stand {
        return stand.to_string();
    }
    let in_review = r.lane == Lane::Settled
        && r.state == TaskState::Done
        && r.meta.role == kitchn_core::Role::Cook
        && r.meta.pr.is_some()
        && !crate::lane::record_settles(&r.meta);
    let waits = (r.lane == Lane::Working && r.state == TaskState::Done)
        .then(|| crate::ready::waits(&r.meta))
        .flatten();
    if let Some(pending) = waits {
        return pending.to_string();
    }
    if r.blocked {
        return "blocked".into();
    }
    match r.ready {
        Some(ready) => ready.to_string(),
        None if in_review => "in review".into(),
        None => r.state.to_string(),
    }
}

/// A task's row: glyph, id, title, agent, state in its group's colour,
/// when it was last heard from, and with `paths` its output path.
fn task_cells(look: &Look, r: &Row, paths: bool) -> Vec<Cell> {
    let tone = match r.lane {
        Lane::NeedsYou if r.state == TaskState::Failed => Tone::Failed,
        Lane::NeedsYou => Tone::Owner,
        Lane::Working => Tone::Work,
        Lane::Waiting => Tone::Warn,
        Lane::Settled => Tone::Done,
        Lane::Parked | Lane::Paused => Tone::Dim,
    };
    let mut cells = vec![
        look.glyph_cell(match &r.stand {
            Some(Stand::Waiting(_)) => Glyph::Asks,
            Some(Stand::Working) => Glyph::Working,
            None => Glyph::of_state(&r.state),
        }),
        Cell::new(r.meta.id.as_str()),
        Cell::new(human::named(&r.meta)),
        Cell::new(r.meta.agent.to_string()),
        Cell::new(stands(r)).tone(tone),
        Cell::new(r.heard.as_deref().map_or_default(|h| look.ago(h))).right(),
    ];
    if paths {
        cells.push(Cell::new(look.path(&r.output)));
    }
    cells
}

/// The next step: answer the first question to the owner, else look at
/// the first task that stopped.
fn next_step(rows: &[Row], asks: &[Asked]) -> Option<String> {
    let stuck = rows
        .iter()
        .find(|r| r.lane == Lane::NeedsYou && r.state != TaskState::Done);
    match (asks.first(), stuck) {
        (Some(q), _) => Some(format!(
            "kitchn board to answer Q{} ({}'s sous-chef)",
            q.n, q.project
        )),
        (None, Some(r)) => Some(format!("kitchn peek {} to see why it stopped", r.meta.id)),
        (None, None) => None,
    }
}

/// Plain `status`: a summary, the sous-chefs' questions to the owner, the
/// tasks grouped by what they need, and the next step.
fn render(look: &Look, rows: &[Row], asks: &[Asked], list: List) -> String {
    if rows.is_empty() && asks.is_empty() {
        return format!("Nothing open.\n{}\n", look.next("kitchn cook \"<task>\""));
    }
    let counts: Vec<(Lane, usize)> = Lane::ALL
        .iter()
        .map(|g| (*g, rows.iter().filter(|r| r.lane == *g).count()))
        .collect();
    let mut summary: Vec<String> = Vec::new();
    match asks.len() {
        0 => {}
        1 => summary.push("1 question needs you".into()),
        n => summary.push(format!("{n} questions need you")),
    }
    summary.extend(
        counts
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(g, n)| count(*g, *n)),
    );
    let mut text = format!("{}\n\n", summary.join(" · "));
    let mut table = Table::with_flex(2).capped(1, ID_CELLS);
    let mut hidden = 0;
    let mut headings = Vec::new();
    if !asks.is_empty() {
        headings.push((0, "NEEDS YOU"));
    }
    for q in asks {
        table.row(vec![
            look.glyph_cell(Glyph::Asks),
            Cell::new(format!("Q{}", q.n)).tone(Tone::Owner),
            Cell::new(format!("{}'s sous-chef: {}", q.project, q.text)),
            Cell::new(""),
            Cell::new(""),
            Cell::new(look.ago(&q.at)).right(),
        ]);
    }
    for (group, n) in &counts {
        // Parked tasks are kept out of the way: counted, listed with --all.
        if *n == 0 || (*group == Lane::Parked && !list.all) {
            continue;
        }
        headings.push((table.len(), heading(*group)));
        let mut shown: Vec<&Row> = rows.iter().filter(|r| r.lane == *group).collect();
        if *group == Lane::Settled && !list.all {
            // Newest first; RFC 3339 times sort as text.
            shown.sort_by(|a, b| b.heard.cmp(&a.heard));
            hidden = shown.len().saturating_sub(SETTLED_SHOWN);
            shown.truncate(SETTLED_SHOWN);
        }
        for r in shown {
            table.row(task_cells(look, r, list.paths));
        }
    }
    for (i, line) in table.lines(look, 2).iter().enumerate() {
        if let Some((_, heading)) = headings.iter().find(|(at, _)| *at == i) {
            text.push_str(&look.section(heading));
            text.push('\n');
        }
        text.push_str(line);
        text.push('\n');
    }
    // Why each stuck failure failed, as read from its agent's output.
    for r in rows
        .iter()
        .filter(|r| r.lane == Lane::NeedsYou && r.state == TaskState::Failed)
    {
        if let Some(cause) = crate::incident::shown_cause(&r.meta) {
            text.push_str("  ");
            text.push_str(&look.paint(Tone::Dim, &format!("{}: {cause}", r.meta.id)));
            text.push('\n');
        }
    }
    if hidden > 0 {
        let more = format!("and {hidden} more: kitchn status --all");
        text.push_str("  ");
        text.push_str(&look.paint(Tone::Dim, &more));
        text.push('\n');
    }
    if let Some(next) = next_step(rows, asks) {
        text.push('\n');
        text.push_str(&look.next(&next));
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::Mark;

    fn seen(state: TaskState, rex: &str, result: Mark) -> Observation {
        Observation {
            state,
            cause: Cause::RexStatus(rex.into()),
            result,
        }
    }

    fn done() -> Observed {
        Observed {
            state: TaskState::Done,
            cause: "rex status idle, final result".into(),
            at: "2026-12-18T02:00:00Z".into(),
            failing: None,
        }
    }

    #[test]
    fn readers_that_do_not_record_keep_a_settled_done_on_a_refused_read() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "r-c1", "role": "cook", "repo": "r", "root": "/r", "agent": "claude",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let refused = || {
            Err(kitchn_core::Error::Rex {
                command: "block call program_status".into(),
                message: "refused".into(),
            })
        };
        // Never settled: a refusal is an error, a failed read failed.
        assert!(steady_state(&home, &meta, refused()).is_err());
        assert_eq!(
            steady_state(&home, &meta, Ok(TaskState::Failed)).ok(),
            Some(TaskState::Failed)
        );
        let dir = home.task_dir(&meta.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(
            dir.join(OBSERVED),
            serde_json::to_string(&done()).unwrap_or_default(),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        for read in [refused(), Ok(TaskState::Failed)] {
            assert_eq!(steady_state(&home, &meta, read).ok(), Some(TaskState::Done));
        }
        // New work still shows.
        assert_eq!(
            steady_state(&home, &meta, Ok(TaskState::Working)).ok(),
            Some(TaskState::Working)
        );
    }

    /// An inspection whose runner ended with exit code 1 after a look
    /// recorded it working, as a caller loaded it before any mark.
    fn ended_inspection(home: &Home) -> TaskMeta {
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-i7-inspect-1", "role": "inspector", "repo": "acme/shop",
            "root": "/r", "agent": "codex", "block": "block:1",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let working = Observed {
            state: TaskState::Working,
            cause: "runner still running, no result".into(),
            ..done()
        };
        let dir = home.task_dir(&meta.id);
        fs::write(
            dir.join(OBSERVED),
            serde_json::to_string(&working).unwrap_or_default(),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("exit.code"), "1\n").unwrap_or_else(|e| unreachable!("{e}"));
        meta
    }

    fn events(home: &Home, id: &TaskId) -> Vec<String> {
        kitchn_core::recent_activity(home, id, 10)
            .into_iter()
            .map(|a| a.text)
            .collect()
    }

    #[test]
    fn a_look_that_loaded_its_task_before_the_done_mark_records_no_failure() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let rex = crate::test_rex::script(tmp.path(), "");
        let loaded = ended_inspection(&home);
        crate::done::mark(&home, &loaded.id, "stopped by hand")
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        let looked = look(&home, &rex, &loaded).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(looked.state, TaskState::Done);
        assert!(looked.meta.done.is_some());
        // The runner's end stays beside the mark.
        assert_eq!(looked.seen.to_string(), "exit code 1, marked done");
        assert_eq!(last_settled(&home, &loaded.id), Some(TaskState::Done));
        let events = events(&home, &loaded.id);
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(events.iter().all(|e| !e.contains("failed")), "{events:?}");
    }

    #[test]
    fn a_look_that_loaded_its_cook_before_its_pause_records_no_failure() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        // Rex: the pane is gone.
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 3 ;;");
        let mut loaded = ended_inspection(&home);
        loaded.role = kitchn_core::Role::Cook;
        home.save(&loaded).unwrap_or_else(|e| unreachable!("{e}"));
        home.update(&loaded.id, |m| {
            m.extra.insert(
                kitchn_core::PAUSED.into(),
                serde_json::json!({"at": "2026-12-25T13:08:27Z", "why": "load"}),
            );
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        let looked = look(&home, &rex, &loaded).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(looked.state, TaskState::Blocked("paused".into()));
        assert_eq!(
            events(&home, &loaded.id),
            ["state working → blocked:paused (paused, no result)"]
        );

        // Not paused: its pane gone is a failure.
        home.save(&loaded).unwrap_or_else(|e| unreachable!("{e}"));
        let looked = look(&home, &rex, &loaded).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(looked.state, TaskState::Failed);
        assert_eq!(looked.seen.to_string(), "pane gone, no result");
    }

    #[test]
    fn a_failed_look_at_an_unmarked_task_is_recorded_and_noted() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let rex = crate::test_rex::script(tmp.path(), "");
        let meta = ended_inspection(&home);
        let looked = look(&home, &rex, &meta).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(looked.state, TaskState::Failed);
        assert_eq!(last_settled(&home, &meta.id), Some(TaskState::Failed));
        assert_eq!(
            events(&home, &meta.id),
            ["state working → failed (exit code 1, no result)"]
        );
    }

    #[test]
    fn a_failed_look_while_the_house_is_busy_is_left_to_the_next_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let rex = crate::test_rex::script(tmp.path(), "");
        let meta = ended_inspection(&home);
        let (taken, is_taken) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let home = &home;
            scope.spawn(move || {
                let _house = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
                taken.send(()).unwrap_or_else(|e| unreachable!("{e}"));
                // Held until the look is over, however long it takes.
                let _ = released.recv();
            });
            is_taken.recv().unwrap_or_else(|e| unreachable!("{e}"));
            let looked = look(home, &rex, &meta).unwrap_or_else(|e| unreachable!("{e:#}"));
            assert_eq!(looked.state, TaskState::Failed);
            assert_eq!(last_settled(home, &meta.id), Some(TaskState::Working));
            assert_eq!(events(home, &meta.id), [] as [String; 0]);
            drop(release);
        });
    }

    #[test]
    fn a_done_task_does_not_flap_to_failed_on_one_read() {
        let error = seen(TaskState::Failed, "error", Mark::Final);
        let once = settle(Some(&done()), &error, "2026-12-18T03:00:00Z");
        assert_eq!(once.state, TaskState::Done);
        assert_eq!(once.event, None);
        let held = once.record.unwrap_or_else(|| unreachable!());
        assert_eq!(
            held.failing.as_deref(),
            Some("rex status error, final result")
        );
        assert_eq!(held.at, "2026-12-18T02:00:00Z", "still the done record");
        // The next look reads done again: no event, the doubt is dropped.
        let idle = seen(TaskState::Done, "idle", Mark::Final);
        let back = settle(Some(&held), &idle, "2026-12-18T03:00:30Z");
        assert_eq!((back.state, back.event), (TaskState::Done, None));
        assert!(back.record.is_some_and(|r| r.failing.is_none()));
    }

    #[test]
    fn a_second_failed_read_moves_it_and_says_why() {
        let gone = Observation {
            state: TaskState::Failed,
            cause: Cause::PaneGone,
            result: Mark::Missing,
        };
        let once = settle(Some(&done()), &gone, "t1").record;
        let twice = settle(once.as_ref(), &gone, "t2");
        assert_eq!(twice.state, TaskState::Failed);
        assert_eq!(
            twice.event.as_deref(),
            Some("state done → failed (pane gone, no result)")
        );
    }

    #[test]
    fn a_pane_that_is_only_a_shell_fails_its_task_on_the_second_look() {
        let working = Observed {
            state: TaskState::Working,
            ..done()
        };
        let shell = Observation {
            state: TaskState::Failed,
            cause: Cause::ShellOnly,
            result: Mark::Missing,
        };
        // Rex may be about to bring the agent back.
        let once = settle(Some(&working), &shell, "t1");
        assert_eq!((once.state, once.event), (TaskState::Working, None));
        let resumed = seen(TaskState::Working, "working", Mark::Missing);
        let back = settle(once.record.as_ref(), &resumed, "t2");
        assert_eq!((back.state, back.event), (TaskState::Working, None));
        // It did not.
        let twice = settle(once.record.as_ref(), &shell, "t2");
        assert_eq!(twice.state, TaskState::Failed);
        assert_eq!(
            twice.event.as_deref(),
            Some("state working → failed (only a shell is left in its pane, no result)")
        );
        // Any other failure of a working task stands at once.
        let gone = Observation {
            cause: Cause::PaneGone,
            ..shell
        };
        assert_eq!(settle(Some(&working), &gone, "t1").state, TaskState::Failed);
    }

    #[test]
    fn every_change_records_its_cause_and_a_first_look_or_no_change_says_nothing() {
        let working = Observed {
            state: TaskState::Working,
            ..done()
        };
        let finished = settle(
            Some(&working),
            &seen(TaskState::Done, "idle", Mark::Final),
            "t",
        );
        assert_eq!(
            finished.event.as_deref(),
            Some("state working → done (rex status idle, final result)")
        );
        let first = settle(None, &seen(TaskState::Working, "working", Mark::Draft), "t");
        assert_eq!((first.event, first.record.is_some()), (None, true));
        let same = settle(
            Some(&done()),
            &seen(TaskState::Done, "idle", Mark::Final),
            "t",
        );
        assert_eq!(
            same,
            Settled {
                state: TaskState::Done,
                record: None,
                event: None
            }
        );
        let exit = Observation {
            state: TaskState::Failed,
            cause: Cause::ExitCode("1".into()),
            result: Mark::Missing,
        };
        let failed = settle(Some(&working), &exit, "t");
        assert_eq!(
            failed.event.as_deref(),
            Some("state working → failed (exit code 1, no result)")
        );
    }

    fn row(id: &str, issue: Option<u64>, state: TaskState, heard: &str) -> Row {
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": id, "role": "cook", "repo": "acme/shop", "root": "/r", "agent": "claude",
            "issue": issue, "branch": format!("dana/{id}-work"),
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        Row {
            output: format!("/Users/dana/.kitchn-rex/tasks/{id}/report.md").into(),
            meta,
            lane: crate::lane::lane(&state, false, None, None),
            state,
            heard: Some(heard.into()),
            ready: None,
            blocked: false,
            stand: None,
        }
    }

    fn rows() -> Vec<Row> {
        vec![
            row("shop-i9", Some(9), TaskState::Done, "2026-12-18T11:00:00Z"),
            row(
                "shop-i4",
                Some(4),
                TaskState::Blocked("question".into()),
                "2026-12-18T14:48:00Z",
            ),
            row("shop-tax", None, TaskState::Working, "2026-12-18T14:58:00Z"),
            row(
                "shop-i7",
                Some(7),
                TaskState::Failed,
                "2026-12-16T15:00:00Z",
            ),
        ]
    }

    const NOW: &str = "2026-12-18T15:00:00Z";

    fn asked(project: &str, n: u32, text: &str) -> Asked {
        Asked {
            project: project.into(),
            n,
            text: text.into(),
            at: "2026-12-18T14:36:00Z".into(),
        }
    }

    #[test]
    fn plain_status_puts_the_owners_questions_first_and_a_cooks_under_working() {
        let look = Look::plain(NOW, "/Users/dana");
        let asks = [asked("shop", 3, "push #4 and open its PR?")];
        assert_eq!(
            render(&look, &rows(), &asks, List::default()),
            "1 question needs you · 1 stuck · 2 working · 1 settled\n\
             \n\
             NEEDS YOU\n\
             \x20 Q3        shop's sous-chef: push #4 and open its PR?                            24m\n\
             STUCK\n\
             \x20 shop-i7   #7 shop i7 work                             claude  failed             2d\n\
             WORKING\n\
             \x20 shop-i4   #4 shop i4 work                             claude  blocked:question  12m\n\
             \x20 shop-tax  shop tax work                               claude  working            2m\n\
             SETTLED\n\
             \x20 shop-i9   #9 shop i9 work                             claude  done               4h\n\
             \n\
             next: kitchn board to answer Q3 (shop's sous-chef)\n"
        );
    }

    #[test]
    fn a_stuck_failure_says_why_and_parked_tasks_wait_for_all() {
        let look = Look::plain(NOW, "/h");
        let mut failed = row("shop-i7", Some(7), TaskState::Failed, NOW);
        failed.meta.extra.insert(
            crate::incident::INCIDENT.into(),
            serde_json::json!({
                "n": 1, "at": NOW,
                "cause": {"kind": "model", "line": "ERROR: model_not_found"},
            }),
        );
        let mut parked = row("shop-i8", Some(8), TaskState::Failed, NOW);
        parked.lane = Lane::Parked;
        let rows = [failed, parked];
        let text = render(&look, &rows, &[], List::default());
        assert!(text.starts_with("1 stuck · 1 parked\n"), "{text}");
        assert!(
            text.contains("\n  shop-i7: model not found: ERROR: model_not_found\n"),
            "{text}"
        );
        assert!(
            !text.contains("PARKED") && !text.contains("shop-i8"),
            "{text}"
        );
        let all = List {
            all: true,
            ..List::default()
        };
        let text = render(&look, &rows, &[], all);
        assert!(text.contains("PARKED\n  shop-i8"), "{text}");
    }

    #[test]
    fn a_finished_cook_waiting_to_land_says_so_and_is_not_working() {
        let look = Look::plain(NOW, "/h");
        let mut land = row("shop-i4", Some(4), TaskState::Done, NOW);
        land.lane = Lane::Waiting;
        land.ready = Some(crate::ready::ReadyFor::Landing);
        let mut pull = row("shop-i5", Some(5), TaskState::Done, NOW);
        pull.lane = Lane::Waiting;
        pull.ready = Some(crate::ready::ReadyFor::PullRequest);
        let mut next = row("shop-i6", Some(6), TaskState::Done, NOW);
        next.lane = Lane::Waiting;
        let text = render(&look, &[land, pull, next], &[], List::default());
        assert!(text.starts_with("3 waiting\n\nWAITING\n"), "{text}");
        for (id, said) in [
            ("shop-i4", "ready to land"),
            ("shop-i5", "ready for its pull request"),
            ("shop-i6", "done"),
        ] {
            assert!(
                text.lines().any(|l| l.contains(id) && l.contains(said)),
                "{id}: {text}"
            );
        }
        assert!(!text.contains("working"), "{text}");
        let mut blocked = row("shop-i8", Some(8), TaskState::Done, NOW);
        blocked.lane = Lane::Waiting;
        blocked.blocked = true;
        let text = render(&look, &[blocked], &[], List::default());
        assert!(
            text.lines()
                .any(|l| l.contains("shop-i8") && l.contains("blocked")),
            "{text}"
        );
        // Its own job runs: it is at work, and says on what.
        let mut held = row("shop-i7", Some(7), TaskState::Done, NOW);
        held.lane = Lane::Working;
        held.meta.extra.insert(
            crate::ready::READY_WAITS.into(),
            serde_json::json!({"kind": "job", "id": 3, "name": "check"}),
        );
        let text = render(&look, &[held], &[], List::default());
        assert!(text.contains("waits for its job 3 (check)"), "{text}");
    }

    #[test]
    fn a_pull_request_in_review_says_so_until_its_record_settles() {
        let mut r = row("shop-i4", Some(4), TaskState::Done, NOW);
        assert_eq!(stands(&r), "done");
        r.meta.pr = Some(12);
        assert_eq!(stands(&r), "in review");
        r.meta.done = Some(kitchn_core::MarkedDone {
            at: NOW.into(),
            why: "merged".into(),
        });
        assert_eq!(stands(&r), "done");
    }

    #[test]
    fn a_cooks_question_alone_needs_nobody_but_its_sous_chef() {
        let look = Look::plain(NOW, "/h");
        let one = [row(
            "shop-i4",
            Some(4),
            TaskState::Blocked("question".into()),
            NOW,
        )];
        let text = render(&look, &one, &[], List::default());
        assert!(text.starts_with("1 working\n\nWORKING\n"), "{text}");
        assert!(!text.contains("next:"), "{text}");
        let failed = [row("shop-i7", Some(7), TaskState::Failed, NOW)];
        assert!(
            render(&look, &failed, &[], List::default())
                .ends_with("\nnext: kitchn peek shop-i7 to see why it stopped\n")
        );
    }

    #[test]
    fn a_sous_chefs_question_shows_with_no_task_open() {
        let look = Look::plain(NOW, "/h");
        let asks = [asked("shop", 1, "start the next cook?")];
        assert_eq!(
            render(&look, &[], &asks, List::default()),
            "1 question needs you\n\nNEEDS YOU\n  Q1  shop's sous-chef: start the next cook?  24m\n\
             \nnext: kitchn board to answer Q1 (shop's sous-chef)\n"
        );
    }

    #[test]
    fn paths_show_only_when_asked_and_from_the_home_folder() {
        let look = Look::plain(NOW, "/Users/dana");
        let one = [row("shop-tax", None, TaskState::Working, NOW)];
        assert_eq!(
            render(
                &look,
                &one,
                &[],
                List {
                    paths: true,
                    all: false
                }
            ),
            "1 working\n\nWORKING\n  shop-tax  shop tax work  claude  working  now  \
             ~/.kitchn-rex/tasks/shop-tax/report.md\n"
        );
        assert!(!render(&look, &one, &[], List::default()).contains("report.md"));
    }

    #[test]
    fn nothing_open_says_what_to_do() {
        let look = Look::plain(NOW, "/h");
        assert_eq!(
            render(&look, &[], &[], List::default()),
            "Nothing open.\nnext: kitchn cook \"<task>\"\n"
        );
    }

    #[test]
    fn on_a_terminal_rows_carry_glyphs_and_colour() {
        let look = Look {
            fancy: true,
            ..Look::plain(NOW, "/h")
        };
        let text = render(&look, &rows(), &[], List::default());
        assert!(text.contains("\x1b[31m✗\x1b[0m"), "{text}");
        assert!(text.contains("\x1b[31mfailed\x1b[0m"), "{text}");
        assert!(text.contains("\x1b[1mSTUCK\x1b[0m"), "{text}");
    }

    /// Twelve settled plans of a big house, a minute apart, the newest
    /// last, under ids as long as real ones get.
    fn big_house() -> Vec<Row> {
        (1..=12)
            .map(|n| {
                let id = format!("en-304-620-1-draft-answers-to-the-review-{n:02}-inspect-1");
                let mut r = row(
                    &id,
                    None,
                    TaskState::Done,
                    &format!("2026-12-18T14:{:02}:00Z", 40 + n),
                );
                r.meta.role = kitchn_core::Role::Gardener;
                r.meta.extra.insert(
                    "goal".into(),
                    format!("plan the answers to review round {n}").into(),
                );
                r
            })
            .collect()
    }

    #[test]
    fn settled_shows_the_newest_ten_and_says_how_to_see_the_rest() {
        let look = Look {
            width: Some(100),
            ..Look::plain(NOW, "/h")
        };
        assert_eq!(
            render(&look, &big_house(), &[], List::default()),
            "12 settled\n\
             \n\
             SETTLED\n\
             \x20 en-304-620-1-dra…ew-12-inspect-1  plan the answers to review round 12  claude  done   8m\n\
             \x20 en-304-620-1-dra…ew-11-inspect-1  plan the answers to review round 11  claude  done   9m\n\
             \x20 en-304-620-1-dra…ew-10-inspect-1  plan the answers to review round 10  claude  done  10m\n\
             \x20 en-304-620-1-dra…ew-09-inspect-1  plan the answers to review round 9   claude  done  11m\n\
             \x20 en-304-620-1-dra…ew-08-inspect-1  plan the answers to review round 8   claude  done  12m\n\
             \x20 en-304-620-1-dra…ew-07-inspect-1  plan the answers to review round 7   claude  done  13m\n\
             \x20 en-304-620-1-dra…ew-06-inspect-1  plan the answers to review round 6   claude  done  14m\n\
             \x20 en-304-620-1-dra…ew-05-inspect-1  plan the answers to review round 5   claude  done  15m\n\
             \x20 en-304-620-1-dra…ew-04-inspect-1  plan the answers to review round 4   claude  done  16m\n\
             \x20 en-304-620-1-dra…ew-03-inspect-1  plan the answers to review round 3   claude  done  17m\n\
             \x20 and 2 more: kitchn status --all\n"
        );
    }

    #[test]
    fn all_lists_every_settled_task_and_a_long_id_leaves_the_title_room() {
        let look = Look {
            width: Some(80),
            ..Look::plain(NOW, "/h")
        };
        let text = render(
            &look,
            &big_house(),
            &[],
            List {
                paths: false,
                all: true,
            },
        );
        assert_eq!(text.lines().filter(|l| l.contains("  done  ")).count(), 12);
        assert!(!text.contains("more: kitchn status --all"), "{text}");
        // In the order the records were read; the title takes what is left.
        let first = text.lines().nth(3).unwrap_or_default();
        assert_eq!(
            first,
            "  en-304-620-1-dra…ew-01-inspect-1  plan the answers to revi…  claude  done  19m"
        );
        assert!(crate::human::cells(first) <= 80);
    }
}
