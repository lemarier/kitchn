//! `kitchn tidy`: close inspection, review and research panes that have
//! exited with a saved result.
//!
//! The cook that asked for an inspection reads its saved file, not the pane,
//! and a delivery types the file into the cook's tab. So a finished pane can
//! close once its result is on disk, except an inspection started by hand
//! (its reader is the owner) before it is delivered. The result stays.
//! A research's pane closes the same way once its runner exited with its
//! result saved: the board shows the result from the task folder. So does a
//! review's (`kitchn expedite`), unless it was told something, reopened, ran
//! a command or took a turn after its result was written.
//!
//! A finished cook's tab closes too, more carefully: a final report whose
//! head is the worktree's head, quiet for ten minutes, and a screen that does
//! not end on a question still open: an unanswered `kitchn ask`, or a question
//! in its last message while it has commits GitHub does not. Its last screen is saved first, the
//! worktree stays, and `kitchn reopen` brings the conversation back.
//!
//! Live work always keeps a cook's tab, even marked done: a reopen or an
//! order less than ten minutes old, a command or turn since its last report,
//! an inspection still running or finished but not delivered, any process
//! its pane still runs apart from its agent and the agent's helpers, and a
//! background job (`kitchn job`) of its own that runs. What runs is read
//! per pane (the process tree of the program Rex says the pane runs), never
//! by worktree: a cook and its inspections share one, and a cook's check
//! must not keep its finished inspection's pane open.
//!
//! A feed, a questions file, a run log or a turn file that cannot be read is
//! not a quiet one: it keeps the tab, and so does a line in it that does not
//! parse, until the file was last written to ten minutes ago
//! ([`crate::silence`]).
//!
//! A record that settles a task (marked done) settles it whatever state was
//! last read, as the board's lanes read it ([`crate::lane::record_settles`]).
//!
//! Two closes need no `kitchn tidy`: a landed cook's tab and its
//! inspections' panes close as `kitchn land` ends ([`close_landed`]), and a
//! research's tab closes once the watcher reads its result saved
//! ([`close_finished_research`]). Whoever closes, a tab with an open
//! question, a running job or uncommitted changes in its own worktree stays.
//!
//! A command of kitchn's own that is just ending in the pane (a hook, a
//! run's last steps) keeps it too, as closing would cut it off. A landing
//! closes once, so it waits a moment for that command; `kitchn tidy` and
//! the watcher look again anyway.

use std::fs;
use std::path::{Path, PathBuf};

use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use kitchn_core::{
    Agent, AgentProcess, Home, Launch, Rex, RexCli, Role, TaskMeta, TaskState, output_path,
    state_of,
};

use crate::launch::{agent_bin, repo_place};
use crate::pane_lock::{LineLock, PaneLock};
use crate::repo;
use crate::screen::{Busy, Look};
use crate::silence::{self, QUIET};
use crate::util::{now_utc, say};

/// Why a pane may close, or why it stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It may close.
    Close(&'static str),
    /// It stays.
    Keep(String),
}

/// Why a close keeps a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// Only a command of kitchn's own that ends soon runs in it
    /// ([`crate::own_commands::only_ending`]).
    Ending {
        /// Its process.
        pid: u32,
        /// What it is called, `kitchn hook stop`.
        name: String,
    },
    /// Anything else, in words.
    For(String),
}

impl std::fmt::Display for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ending { pid, name } => write!(f, "it still runs {name} (pid {pid})"),
            Self::For(why) => f.write_str(why),
        }
    }
}

/// The `Head:` commit a report names, if any.
pub fn report_head(report: &str) -> Option<&str> {
    report
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("Head:"))
        .and_then(|h| h.split_whitespace().next())
}

/// The agent's last message on a Claude Code screen: from the last `⏺` line
/// that is not a tool call to the `✻` summary or the input box.
pub fn last_message(tail: &str) -> Option<Vec<&str>> {
    let lines: Vec<&str> = tail.lines().collect();
    let start = lines.iter().rposition(|l| {
        l.strip_prefix("⏺ ").is_some_and(|rest| {
            let word: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            !rest[word.len()..].starts_with('(')
        })
    })?;
    let rest = lines.get(start..)?;
    // It ends where the screen moves on: the next tool call or message, a
    // tool's output, a status line, the input box.
    let end = rest
        .iter()
        .skip(1)
        .position(|l| {
            let t = l.trim_start();
            t.starts_with('✻')
                || t.starts_with('─')
                || t.starts_with("next:")
                || t.starts_with('❯')
                || t.starts_with('⏺')
                || t.starts_with('⎿')
        })
        .map_or(rest.len(), |p| p + 1);
    rest.get(..end).map(<[&str]>::to_vec)
}

/// Whether the screen ends on a question: the agent's last message (or, on a
/// screen without Claude Code's markers, its last lines) ends a line with `?`.
pub fn asks_question(tail: &str) -> bool {
    let ends_in_question = |l: &&str| l.trim().ends_with('?');
    match last_message(tail) {
        Some(message) => message.iter().any(ends_in_question),
        None => tail
            .lines()
            .filter(|l| !l.trim().is_empty())
            .rev()
            .take(12)
            .any(|l| ends_in_question(&l)),
    }
}

/// What a task's pane runs now, apart from its agents and their helpers
/// ([`crate::procs::pane_work_of`]); an error when it cannot be read.
pub type WorkProbe<'a> = &'a dyn Fn(&TaskMeta) -> Result<Vec<crate::procs::Proc>>;

/// The cook's inspections (`<id>-inspect-<n>`), in order, as recorded now,
/// whatever the gaps between their numbers. An error when one of them
/// cannot be read: who it inspects is then unknown.
pub(crate) fn inspections_of(home: &Home, id: &kitchn_core::TaskId) -> Result<Vec<TaskMeta>> {
    let prefix = format!("{id}-inspect-");
    let mut found: Vec<(u32, kitchn_core::TaskId)> = home
        .task_ids()?
        .into_iter()
        .filter_map(|t| {
            let n = t.as_str().strip_prefix(&prefix)?.parse::<u32>().ok()?;
            Some((n, t))
        })
        .collect();
    found.sort_by_key(|(n, _)| *n);
    found
        .into_iter()
        .map(|(_, t)| home.load(&t).map_err(anyhow::Error::from))
        .collect()
}

/// Why a cook's inspections keep its tab: one still runs, or one finished
/// whose result has not reached the cook (delivery types it into this tab).
fn inspection_keeps(home: &Home, rex: &impl Rex, cook: &TaskMeta) -> Option<String> {
    let all = match inspections_of(home, &cook.id) {
        Ok(all) => all,
        Err(e) => return Some(format!("an inspection record could not be read: {e:#}")),
    };
    for insp in all
        .iter()
        .filter(|i| i.is_open() && i.subject.as_ref() == Some(&cook.id))
    {
        let state = match kitchn_core::observe(home, insp, rex) {
            Ok(s) => s,
            Err(e) => return Some(format!("{}'s state could not be read: {e}", insp.id)),
        };
        match state {
            TaskState::Starting | TaskState::Working | TaskState::Blocked(_) => {
                return Some(format!("its inspection {} is {state}", insp.id));
            }
            TaskState::Done => {
                let own = insp.extra_str("requested_by").as_deref() == Some(cook.id.as_str());
                if !own && insp.extra_str("delivered_at").is_none() {
                    return Some(format!("inspection {} is not delivered yet", insp.id));
                }
            }
            TaskState::Failed => {}
        }
    }
    None
}

/// When a cook's feed last had news and when its pane last ran a command or
/// ended a turn, in seconds; `Err`, why its records cannot tell.
fn last_signs(
    home: &Home,
    id: &kitchn_core::TaskId,
    now: SystemTime,
) -> Result<(Option<u64>, Option<u64>), String> {
    let secs = |at: &str| crate::util::unix_from_utc(at);
    let heard = silence::heard(home, id, now)?;
    let run = silence::last_run_at(home, id, now)?;
    let turn = silence::last_turn(home, id, now)?;
    Ok((
        heard.iter().filter_map(|a| secs(&a.at)).max(),
        run.as_deref()
            .and_then(secs)
            .max(turn.and_then(|t| secs(&t.at))),
    ))
}

/// Why a question of the task's keeps its tab: one still open, or a
/// questions file that cannot tell.
fn question_keeps(home: &Home, id: &kitchn_core::TaskId, now: SystemTime) -> Option<String> {
    match silence::questions(home, id, now) {
        Ok(all) => all
            .iter()
            .any(kitchn_core::Question::is_open)
            .then(|| "it asked you something".into()),
        Err(why) => Some(why),
    }
}

/// What the task's pane did at a time `after` accepts: ran a command, or
/// took a turn. `Err`, why its records cannot tell.
fn pane_did(
    home: &Home,
    id: &kitchn_core::TaskId,
    now: SystemTime,
    after: impl Fn(&str) -> bool,
) -> Result<Option<&'static str>, String> {
    let run = silence::last_run_at(home, id, now)?;
    let turn = silence::last_turn(home, id, now)?;
    Ok(if run.is_some_and(|at| after(&at)) {
        Some("its pane ran a command")
    } else if turn.is_some_and(|t| after(&t.at)) {
        Some("its agent took a turn")
    } else {
        None
    })
}

/// Why new work keeps a cook's tab: it was reopened or told something less
/// than ten minutes ago; its report, its feed or its pane's commands and
/// turns were active less than ten minutes ago; or its pane ran a command
/// or a turn since it last wrote its report.
fn new_work_keeps(
    home: &Home,
    meta: &TaskMeta,
    report_written: Option<u64>,
    clock: SystemTime,
) -> Option<String> {
    let now = clock
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Some(at) = kitchn_core::new_work_at(meta)
        && now.saturating_sub(at) < kitchn_core::RESUME_GRACE_SECS
    {
        return Some("reopened or told something less than 10 minutes ago".into());
    }
    let (last_heard, active) = match last_signs(home, &meta.id, clock) {
        Ok(signs) => signs,
        Err(why) => return Some(why),
    };
    let latest = [report_written, last_heard, active]
        .into_iter()
        .flatten()
        .max();
    if let Some(latest) = latest
        && now.saturating_sub(latest) < QUIET.as_secs()
    {
        return Some(format!(
            "active {} s ago (report, feed or pane); quiet means 10 minutes",
            now.saturating_sub(latest)
        ));
    }
    match (active, report_written) {
        (Some(active), Some(written)) if active > written => {
            Some("its pane was active after its last report".into())
        }
        _ => None,
    }
}

/// The cook's report where it writes it, in its worktree, so its time is
/// when the cook wrote it, not when it was collected; the collected copy
/// when the worktree has none.
fn report_file(home: &Home, meta: &TaskMeta) -> PathBuf {
    meta.worktree
        .as_ref()
        .map(|w| w.join(kitchn_core::COOK_REPORT))
        .filter(|p| fs::metadata(p).is_ok_and(|m| m.len() > 0))
        .unwrap_or_else(|| output_path(home, meta))
}

fn cook_verdict(
    home: &Home,
    rex: &impl Rex,
    meta: &TaskMeta,
    work: WorkProbe<'_>,
    now: SystemTime,
) -> Result<Verdict> {
    let report_path = report_file(home, meta);
    if let Some(done) = &meta.done {
        return Ok(done_verdict(home, rex, meta, done, &report_path, work, now));
    }
    if let Some(why) = new_work_keeps(home, meta, kitchn_core::modified_secs(&report_path), now)
        .or_else(|| inspection_keeps(home, rex, meta))
    {
        return Ok(Verdict::Keep(why));
    }
    let verdict = finished_verdict(home, rex, meta, &report_path, now)?;
    Ok(unless_working(verdict, meta, work))
}

/// Why what the task runs keeps its pane: closing would end what the agent
/// left running. An unreadable process list keeps it too.
fn work_keeps(meta: &TaskMeta, work: WorkProbe<'_>) -> Option<Kept> {
    let running = match work(meta) {
        Ok(running) => running,
        Err(e) => return Some(Kept::For(format!("its processes could not be read: {e:#}"))),
    };
    if let Some(p) = crate::own_commands::only_ending(&running) {
        return Some(Kept::Ending {
            pid: p.pid,
            name: crate::own_commands::name(p),
        });
    }
    crate::own_commands::main_of(&running).map(|p| {
        Kept::For(format!(
            "it still runs {} (pid {}{})",
            crate::own_commands::name(p),
            p.pid,
            if running.len() > 1 { " and more" } else { "" }
        ))
    })
}

/// `verdict`, unless it closes a pane whose task still runs something.
fn unless_working(verdict: Verdict, meta: &TaskMeta, work: WorkProbe<'_>) -> Verdict {
    if !matches!(verdict, Verdict::Close(_)) {
        return verdict;
    }
    work_keeps(meta, work).map_or(verdict, |why| Verdict::Keep(why.to_string()))
}

/// A cook marked done (`kitchn done`): the owner settled what came before
/// the mark. Kept, in this order, while (a) it runs work other than its
/// agents and their helpers, (b) an inspection of it runs or is not
/// delivered, (c) it has an unanswered question, whenever it asked, (d) its
/// records cannot tell ([`crate::silence`]), or (e) anything of it happened
/// strictly after the mark; else closed.
fn done_verdict(
    home: &Home,
    rex: &impl Rex,
    meta: &TaskMeta,
    done: &kitchn_core::MarkedDone,
    report_path: &Path,
    work: WorkProbe<'_>,
    now: SystemTime,
) -> Verdict {
    if let Some(why) = work_keeps(meta, work)
        .map(|why| why.to_string())
        .or_else(|| inspection_keeps(home, rex, meta))
    {
        return Verdict::Keep(why);
    }
    if let Some(why) = question_keeps(home, &meta.id, now) {
        return Verdict::Keep(why);
    }
    match after_done(home, meta, done, report_path, now) {
        Ok(Some(what)) => Verdict::Keep(format!("{what} after it was marked done")),
        Ok(None) => Verdict::Close("marked done"),
        Err(why) => Verdict::Keep(why),
    }
}

/// What of the cook happened strictly after its done mark, compared to the
/// nanosecond; a record in whole seconds reads as its second's end, so one
/// in the mark's own second counts as after (it may be). Its
/// report, a feed entry (not the guards' nor done's own), an order or
/// reopen, a command its pane ran, or a turn. A mark whose time cannot be
/// read counts as everything after it. `Err`, why its records cannot tell.
fn after_done(
    home: &Home,
    meta: &TaskMeta,
    done: &kitchn_core::MarkedDone,
    report_path: &Path,
    now: SystemTime,
) -> Result<Option<&'static str>, String> {
    let Some(mark) = kitchn_core::unix_nanos_from_utc(&done.at) else {
        return Ok(Some("its done mark has no readable time, so anything"));
    };
    let after = |at: &str| after_mark(at, mark);
    let report = fs::metadata(report_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .is_some_and(|d| d.as_nanos() > mark);
    if report {
        return Ok(Some("its report was written"));
    }
    let feed = silence::heard(home, &meta.id, now)?
        .iter()
        .filter(|a| {
            !(a.kind == kitchn_core::ActivityKind::Event && a.text.starts_with(crate::done::NOTE))
        })
        .any(|a| after(&a.at));
    if feed {
        return Ok(Some("its feed has news"));
    }
    if [kitchn_core::ORDER_AT, kitchn_core::RESUMED_AT]
        .iter()
        .filter_map(|k| meta.extra_str(k))
        .any(|at| after(&at))
    {
        return Ok(Some("it was told something or reopened"));
    }
    pane_did(home, &meta.id, now, after)
}

/// Whether `at` is after `mark` (nanoseconds): to the nanosecond when `at`
/// has a fraction, else from its second on, the mark's own included.
fn after_mark(at: &str, mark: u128) -> bool {
    const SECOND: u128 = 1_000_000_000;
    let Some(t) = kitchn_core::unix_nanos_from_utc(at) else {
        return false;
    };
    if at.contains('.') {
        t > mark
    } else {
        t >= mark - mark % SECOND
    }
}

/// The finished-and-quiet rules: marked done, or a final report naming the
/// head, quiet, with no question left open.
fn finished_verdict(
    home: &Home,
    rex: &impl Rex,
    meta: &TaskMeta,
    report_path: &Path,
    now: SystemTime,
) -> Result<Verdict> {
    let report = fs::read_to_string(report_path).unwrap_or_default();
    let Some(head) = report_head(&report) else {
        return Ok(Verdict::Keep("its report names no head".into()));
    };
    let Some(wt) = meta.worktree.as_ref().filter(|w| w.is_dir()) else {
        return Ok(Verdict::Keep("no worktree".into()));
    };
    let actual = repo::run(
        "git",
        &["-C", &wt.display().to_string(), "rev-parse", "HEAD"],
        None,
    )
    .unwrap_or_default();
    // The report names the head its branch was folded, signed or landed
    // from: still the cook's own work.
    let actual = actual.trim();
    let named = actual.starts_with(head) || crate::land::made_from(meta, wt, head, actual);
    if head.len() < 7 || !named {
        return Ok(Verdict::Keep("commits after its report".into()));
    }
    let quiet = fs::metadata(report_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| now.duration_since(t).ok())
        .is_some_and(|age| age >= QUIET);
    if !quiet {
        return Ok(Verdict::Keep("reported less than 10 minutes ago".into()));
    }
    let Some(block) = meta.block.as_ref() else {
        return Ok(Verdict::Keep("no pane".into()));
    };
    if let Some(why) = question_keeps(home, &meta.id, now) {
        return Ok(Verdict::Keep(why));
    }
    // A question left in its terminal (the stop hook's last message, else
    // the screen) matters only while it has work GitHub does not: once its
    // commits are pushed, whatever it asked was settled elsewhere.
    let asked = match silence::last_turn(home, &meta.id, now) {
        Ok(Some(turn)) => turn.asks(),
        Ok(None) => rex
            .screen_tail(block, 40)?
            .is_some_and(|t| asks_question(&t)),
        Err(why) => return Ok(Verdict::Keep(why)),
    };
    let unpushed = crate::push::preview(meta, String::new()).is_none_or(|p| !p.commits.is_empty());
    if asked && unpushed {
        return Ok(Verdict::Keep(
            "it asked in its terminal and has commits GitHub does not".into(),
        ));
    }
    Ok(Verdict::Close("finished and quiet"))
}

/// Whether a pane may close; `work` reads what a cook still runs and
/// `clock` the time, read right before each record's age is judged.
pub fn judge(
    home: &Home,
    rex: &impl Rex,
    meta: &TaskMeta,
    work: WorkProbe<'_>,
    clock: &dyn Fn() -> SystemTime,
) -> Result<Verdict> {
    if !tidied(meta.role) {
        return Ok(Verdict::Keep(NOT_TIDIED.into()));
    }
    if meta.block.is_none() || meta.extra_str("closed_at").is_some() {
        return Ok(Verdict::Keep("no pane".into()));
    }
    // A background job of the task, a question of its own still open or
    // uncommitted changes in its own worktree: whatever the agent's state,
    // closing would lose them.
    if let Some(why) = closing_loses(home, meta, clock()) {
        return Ok(Verdict::Keep(why));
    }
    // A record that settles the task (marked done, say) settles it whatever
    // state was last read, a failed run included; but a run still starting
    // or working keeps its pane: closing it would end that run.
    let state = state_of(home, meta, rex)?;
    let settled = crate::lane::record_settles(meta);
    let closable = match state {
        TaskState::Done => true,
        TaskState::Starting | TaskState::Working => false,
        TaskState::Failed | TaskState::Blocked(_) => settled,
    };
    if !closable {
        return Ok(Verdict::Keep(format!("it is {state}")));
    }
    match meta.role {
        Role::Cook => cook_verdict(home, rex, meta, work, clock()),
        // What runs in the pane keeps it; what its cook runs in the
        // worktree they share does not.
        Role::Inspector => Ok(unless_working(inspection_verdict(home, meta), meta, work)),
        Role::Commis => Ok(unless_working(research_verdict(home, meta), meta, work)),
        Role::Expediter => Ok(unless_working(
            review_verdict(home, meta, clock()),
            meta,
            work,
        )),
        Role::Gardener | Role::Drafter => Ok(Verdict::Keep(NOT_TIDIED.into())),
    }
}

/// Why tidy leaves a role's panes alone.
const NOT_TIDIED: &str = "not an inspection, a review, a research or a cook";

/// Whether tidy judges a role's panes: inspections, reviews, researches and
/// cooks. A planner's or a drafter's pane is the owner's to close.
const fn tidied(role: Role) -> bool {
    match role {
        Role::Inspector | Role::Expediter | Role::Cook | Role::Commis => true,
        Role::Gardener | Role::Drafter => false,
    }
}

/// What closing `meta`'s tab would lose, whoever closes it: a background job
/// of its own that runs (a job is the task's by its record, never by the
/// worktree it runs in: a cook and its inspections share one), a question
/// of its own still open, or uncommitted changes in a worktree of its own
/// (a cook's, a review's or a research's; an inspection reads its cook's).
fn closing_loses(home: &Home, meta: &TaskMeta, now: SystemTime) -> Option<String> {
    if let Some(why) = crate::jobs::keeps_own(home, meta) {
        return Some(why);
    }
    if let Some(why) = question_keeps(home, &meta.id, now) {
        return Some(why);
    }
    match meta.role {
        Role::Cook | Role::Commis | Role::Expediter => uncommitted(meta),
        Role::Inspector | Role::Gardener | Role::Drafter => None,
    }
}

/// Why `meta`'s worktree keeps its tab: changes to its tracked files that
/// Git has not committed, or a status that cannot be read. Untracked files
/// do not count: a job's log or a build's output would keep the tab for
/// ever, and closing a tab removes no file. A worktree that is gone keeps
/// nothing.
fn uncommitted(meta: &TaskMeta) -> Option<String> {
    let wt = meta.worktree.as_ref().filter(|w| w.is_dir())?;
    let wt = wt.display().to_string();
    match repo::run(
        "git",
        &[
            "-C",
            &wt,
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=no",
        ],
        None,
    ) {
        Ok(changes) if changes.trim().is_empty() => None,
        Ok(_) => Some("its worktree has uncommitted changes".into()),
        Err(e) => Some(format!("its worktree's status could not be read: {e:#}")),
    }
}

/// Whether a finished research's pane may close, its processes aside: its
/// result is saved in its task folder, where the board shows it.
fn research_verdict(home: &Home, meta: &TaskMeta) -> Verdict {
    if meta.done.is_some() {
        return Verdict::Close("marked done");
    }
    let saved = fs::read_to_string(output_path(home, meta)).is_ok_and(|t| !t.trim().is_empty());
    if saved {
        Verdict::Close("its result is saved")
    } else {
        Verdict::Keep("no saved result".into())
    }
}

/// Whether a finished review's pane may close, its processes aside: its
/// result is saved in its task folder, where the review desk and the board
/// read it, and its end was told to the sous-chef through the outbox, which
/// does not need the pane. A line waiting to be typed into it, or a message
/// sent after the result was written and not read yet, keeps it even marked
/// done, and so does a queue or a message record that cannot be read. An
/// order, a reopen, a command or a turn after the result (that work answers
/// something newer), and a run log or a turn file that cannot be read, keep
/// only one not marked done.
fn review_verdict(home: &Home, meta: &TaskMeta, now: SystemTime) -> Verdict {
    match crate::orders::any_waits(home, &meta.id) {
        Ok(false) => {}
        Ok(true) => return Verdict::Keep("a line waits to be typed into it".into()),
        Err(e) => return Verdict::Keep(format!("its waiting lines could not be read: {e:#}")),
    }
    let out = output_path(home, meta);
    let written = fs::metadata(&out)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    // To the millisecond, a message's own precision: one in the result's
    // millisecond may be after it. With no result time, every message is.
    let since_ms = written.map_or(0, |w| w / 1_000_000);
    match crate::message::unread_to(home, &meta.id, since_ms) {
        Ok(false) => {}
        Ok(true) => {
            return Verdict::Keep("a message sent after its result is not read yet".into());
        }
        Err(e) => return Verdict::Keep(format!("its messages could not be read: {e:#}")),
    }
    if meta.done.is_some() {
        return Verdict::Close("marked done");
    }
    if !fs::read_to_string(&out).is_ok_and(|t| !t.trim().is_empty()) {
        return Verdict::Keep("no saved result".into());
    }
    let Some(written) = written else {
        return Verdict::Keep("its result's time could not be read".into());
    };
    let after = |at: &str| after_mark(at, written);
    let did = if [kitchn_core::ORDER_AT, kitchn_core::RESUMED_AT]
        .iter()
        .filter_map(|k| meta.extra_str(k))
        .any(|at| after(&at))
    {
        Ok(Some("it was told something or reopened"))
    } else {
        pane_did(home, &meta.id, now, after)
    };
    match did {
        Ok(Some(what)) => Verdict::Keep(format!("{what} after its result was saved")),
        Ok(None) => Verdict::Close("its result is saved"),
        Err(why) => Verdict::Keep(why),
    }
}

/// Whether a finished inspection's pane may close, its processes aside.
fn inspection_verdict(home: &Home, meta: &TaskMeta) -> Verdict {
    if meta.done.is_some() {
        return Verdict::Close("marked done");
    }
    let saved = fs::read_to_string(output_path(home, meta)).is_ok_and(|t| !t.trim().is_empty());
    if !saved {
        return Verdict::Keep("no saved result".into());
    }
    if meta.extra_str("delivered_at").is_some() {
        return Verdict::Close("delivered to its cook");
    }
    if meta
        .extra_str("requested_by")
        .is_some_and(|b| !b.is_empty())
    {
        return Verdict::Close("its cook reads the saved result");
    }
    Verdict::Keep("started by hand and not delivered: yours to read".into())
}

/// What one close came to.
#[derive(Debug)]
pub enum Closing {
    /// Its pane closed (`true`), or Rex said it was gone already.
    Closed(Box<TaskMeta>, bool),
    /// It stays: why.
    Kept(Kept),
}

/// The tidy judgement as a close's last check: `None` when it may close.
fn tidy_check(home: &Home, rex: &RexCli, fresh: &TaskMeta) -> Result<Option<Kept>> {
    let work = |m: &TaskMeta| crate::procs::pane_work_of(rex, m);
    Ok(match judge(home, rex, fresh, &work, &SystemTime::now)? {
        Verdict::Close(_) => None,
        Verdict::Keep(why) => Some(Kept::For(why)),
    })
}

/// Closes a task's pane in one step under the house lock: the record is
/// reloaded and `check`ed again (`Some` reason keeps it), the pane named
/// there closed, and `closed_at` saved, all before the lock is let go.
/// `kitchn reopen` stamps the record under the same lock, and what gives
/// the task a line holds its line lock, so an order either came first and
/// keeps the pane or finds it closed.
fn close_locked(
    home: &Home,
    rex: &RexCli,
    id: &kitchn_core::TaskId,
    check: &dyn Fn(&TaskMeta) -> Result<Option<Kept>>,
) -> Result<Closing> {
    let lock = home.lock()?;
    let Some(_lines) = LineLock::try_take(home, id)? else {
        let why = "another kitchn is giving it a line".into();
        return Ok(Closing::Kept(Kept::For(why)));
    };
    let fresh = home.load(id)?;
    let Some(block) = fresh.block.clone() else {
        return Ok(Closing::Kept(Kept::For("no pane".into())));
    };
    if fresh.extra_str("closed_at").is_some() {
        return Ok(Closing::Kept(Kept::For("closed already".into())));
    }
    if let Some(why) = check(&fresh)? {
        return Ok(Closing::Kept(why));
    }
    if fresh.role == Role::Cook
        && let Some(tail) = rex.screen_tail(&block, 200)?
    {
        let path = home.task_dir(&fresh.id).join("last-screen.txt");
        kitchn_core::private::write(&path, kitchn_core::redact(&tail).as_bytes())
            .with_context(|| format!("saving {}", path.display()))?;
    }
    let was_open = rex.close_block(&block)?;
    let (fresh, ()) = home.update_held(&lock, id, |m| {
        m.extra.insert("closed_at".into(), now_utc().into());
    })?;
    crate::jobs_pane::close_after(home, rex, &lock, &fresh);
    Ok(Closing::Closed(Box::new(fresh), was_open))
}

/// Closes a research's tab once its result is saved and recorded (its
/// runner writes the run ledger's line, then its exit code, then the
/// watcher reads it done), as tidy would, rechecked under the house lock.
/// Best effort: a failure is said on stderr and the next look tries again.
pub fn close_finished_research(home: &Home, rex: &RexCli, meta: &TaskMeta) {
    if meta.role != Role::Commis || meta.extra_str("closed_at").is_some() || meta.block.is_none() {
        return;
    }
    match close_locked(home, rex, &meta.id, &|m| tidy_check(home, rex, m)) {
        Ok(Closing::Closed(fresh, true)) => crate::activity::note(
            home,
            &fresh,
            kitchn_core::ActivityKind::Event,
            "tab closed: its result is saved",
        ),
        // Gone already, or kept for now (`kitchn tidy` says why; the next
        // look tries again).
        Ok(Closing::Closed(_, false) | Closing::Kept(_)) => {}
        Err(e) => eprintln!("kitchn: {}'s tab could not be closed: {e:#}", meta.id),
    }
}

/// About how long a landing waits, in all, for kitchn's own commands to end in the
/// tabs it closes. Most take well under a second; a hook waits a few at
/// most for a lock.
const ENDING_PATIENCE: Duration = Duration::from_secs(10);

/// Returns once process `pid` ended, or at `until`. A process list that
/// cannot be read ends the wait too: the next close reads it again and says
/// so.
fn wait_for_end(pid: u32, until: Instant) {
    const LOOK: Duration = Duration::from_millis(100);
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(LOOK.min(left));
        if !matches!(crate::jobs::seen(pid), Ok(Some(_))) {
            return;
        }
    }
}

/// `close`, tried again each time all that kept the tab was a command of
/// kitchn's own that `wait` saw out, until `over`: closing under it would
/// cut off what it records or delivers. `close` takes the house lock and
/// lets it go, so nothing is held while waiting, and judges the whole tab
/// anew each time.
fn close_after_ending(
    close: &dyn Fn() -> Result<Closing>,
    wait: &dyn Fn(u32, &str),
    over: &dyn Fn() -> bool,
) -> Result<Closing> {
    loop {
        match close()? {
            Closing::Kept(Kept::Ending { pid, name }) if !over() => wait(pid, &name),
            done @ (Closing::Closed(..) | Closing::Kept(_)) => return Ok(done),
        }
    }
}

/// What closing a landed cook's panes did, one line each, for its feed.
///
/// The cook's tab closes when its worktree's head is still the landed
/// `head` (the commits on origin are what the tab held); each inspection's
/// pane once its run no longer runs. Each is rechecked under the house lock
/// right before it closes, and kept for an open question, a running job,
/// uncommitted changes or work its pane runs. A command of kitchn's own that
/// is just ending there is waited for, [`ENDING_PATIENCE`] in all. The
/// worktree stays for dishwash.
///
/// # Errors
/// When its inspections cannot be listed; a pane that cannot close is a
/// line, not an error.
pub fn close_landed(
    home: &Home,
    rex: &RexCli,
    cook: &kitchn_core::TaskId,
    head: &str,
) -> Result<Vec<String>> {
    let work = |m: &TaskMeta| crate::procs::pane_work_of(rex, m);
    let landed_check = |fresh: &TaskMeta| -> Result<Option<Kept>> {
        if let Some(why) = closing_loses(home, fresh, SystemTime::now()) {
            return Ok(Some(Kept::For(why)));
        }
        match fresh.role {
            Role::Cook => {
                let at = fresh
                    .worktree
                    .as_ref()
                    .filter(|w| w.is_dir())
                    .and_then(|w| crate::repo::probe("git", &["rev-parse", "HEAD"], Some(w)));
                if at.as_deref().map(str::trim) != Some(head) {
                    return Ok(Some(Kept::For("its head moved since it landed".into())));
                }
            }
            Role::Inspector => {
                let state = state_of(home, fresh, rex)?;
                if state.is_live() {
                    return Ok(Some(Kept::For(format!("it is {state}"))));
                }
            }
            Role::Expediter | Role::Commis | Role::Gardener | Role::Drafter => {
                let why = "not the cook nor one of its inspections".into();
                return Ok(Some(Kept::For(why)));
            }
        }
        Ok(work_keeps(fresh, &work))
    };
    let mut ids = vec![cook.clone()];
    ids.extend(
        inspections_of(home, cook)?
            .into_iter()
            .filter(|i| i.subject.as_ref() == Some(cook) && i.is_open() && i.block.is_some())
            .map(|i| i.id),
    );
    let until = Instant::now() + ENDING_PATIENCE;
    let close = |id: &kitchn_core::TaskId| {
        close_after_ending(
            &|| close_locked(home, rex, id, &landed_check),
            &|pid, name| {
                eprintln!("{id}: waiting for {name} (pid {pid}) to end before its tab closes");
                wait_for_end(pid, until);
            },
            &|| Instant::now() >= until,
        )
    };
    Ok(ids
        .iter()
        .map(|id| match close(id) {
            Ok(Closing::Closed(_, true)) => format!("{id}: tab closed after landing"),
            Ok(Closing::Closed(_, false)) => format!("{id}: its tab was gone already"),
            Ok(Closing::Kept(why)) => format!("{id}: tab kept after landing: {why}"),
            Err(e) => format!("{id}: tab not closed after landing: {e:#}"),
        })
        .collect())
}

/// `kitchn tidy`: shows what would close; `--confirm` closes it, all of it
/// whoever reads what this prints.
pub fn run(confirm: bool) -> Result<()> {
    if confirm {
        crate::pipe::outlive_reader();
    }
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let (tasks, _) = home.open_tasks()?;
    let mut closed = 0_u32;
    let live = tasks
        .iter()
        .filter(|m| tidied(m.role) && m.extra_str("closed_at").is_none());
    for meta in live {
        let work = |m: &TaskMeta| crate::procs::pane_work_of(&rex, m);
        let verdict = judge(&home, &rex, meta, &work, &SystemTime::now)?;
        let Verdict::Close(why) = verdict else {
            if let Verdict::Keep(why) = verdict {
                println!("keep   {}  ({why})", meta.id);
            }
            continue;
        };
        if !confirm {
            println!("close  {}  ({why})", meta.id);
            continue;
        }
        let Closing::Closed(fresh, was_open) =
            close_locked(&home, &rex, &meta.id, &|m| tidy_check(&home, &rex, m))?
        else {
            continue;
        };
        if was_open {
            crate::activity::note(
                &home,
                &fresh,
                kitchn_core::ActivityKind::Event,
                &format!("tab closed by tidy ({why})"),
            );
            closed += 1;
            println!("closed {}  ({why})", meta.id);
        }
    }
    if confirm && closed > 0 {
        say(&format!(
            "Closed {closed} finished pane(s); kitchn reopen <id> brings a cook back"
        ));
    } else if !confirm {
        println!("rerun with --confirm to close");
    }
    Ok(())
}

/// `kitchn reopen`: a closed cook's conversation in a new tab, resumed in
/// its worktree (`claude --continue`, `codex resume --last`).
/// Claude Code's folder of conversations started in `dir`.
fn claude_sessions_dir(dir: &Path) -> Option<PathBuf> {
    let key: String = dir
        .to_str()?
        .chars()
        .map(|c| if c == '/' || c == '.' { '-' } else { c })
        .collect();
    Some(
        std::env::var_os("HOME")
            .map(PathBuf::from)?
            .join(".claude/projects")
            .join(key),
    )
}

/// Whether a conversation file was a cook's: its first prompt is a cook
/// brief or a fix-round brief (an inspector's starts otherwise).
fn is_cook_conversation(text: &str) -> bool {
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v.get("type").and_then(|t| t.as_str()) == Some("user"))
        .and_then(|v| {
            let c = v.pointer("/message/content")?;
            c.as_str().map(str::to_owned).or_else(|| {
                c.as_array()?
                    .iter()
                    .find_map(|x| x.get("text").and_then(|t| t.as_str()).map(str::to_owned))
            })
        })
        .is_some_and(|first| first.starts_with("# Cook brief") || first.starts_with("# Fix round"))
}

/// The id of the newest cook conversation in `wt` (inspectors can have run
/// Claude in the same folder, so "the latest" is not enough).
pub(crate) fn cook_session(wt: &Path) -> Option<String> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> =
        std::fs::read_dir(claude_sessions_dir(wt)?)
            .ok()?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
            .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files
        .into_iter()
        .find(|(_, p)| std::fs::read_to_string(p).is_ok_and(|t| is_cook_conversation(&t)))
        .and_then(|(_, p)| p.file_stem()?.to_str().map(str::to_owned))
}

/// The id of the Codex session cook `id` started in `wt` (Codex's
/// `sessions` folder): the one whose
/// first message holds its brief's tag, as kitchn found it at launch. Named
/// by id, the reopened Codex can be resumed by Rex too (`resume --last`
/// cannot).
fn codex_cook_session(
    home: &Home,
    id: &kitchn_core::TaskId,
    wt: &Path,
    sessions: &Path,
) -> Option<String> {
    let brief = std::fs::read_to_string(home.task_dir(id).join("brief.md")).ok()?;
    let tag = crate::resume::brief_tag(&brief)?;
    crate::codex_session::find(sessions, wt, &tag, std::time::UNIX_EPOCH)
}

/// The record of a cook reopened in a new pane: a running worker again, so
/// an earlier `kitchn done` no longer stands (as for a fix round).
fn reopened(meta: &mut TaskMeta, window: String, block: kitchn_core::BlockId) {
    meta.window = Some(window);
    meta.block = Some(block);
    meta.extra.remove("closed_at");
    // A release-only proof: an open task's checkout moves on.
    meta.extra.remove(crate::dishwash::CHECKOUT);
    meta.done = None;
    meta.extra.insert(
        kitchn_core::RESUMED_AT.into(),
        kitchn_core::now_utc_precise().into(),
    );
}

/// What reopening starts from, read under the house lock.
#[derive(Debug)]
pub(crate) enum Reopen {
    /// Its pane is open again (another reopen won): bring it forward.
    Focus(kitchn_core::BlockId),
    /// The record to reopen from; a pane it names is gone or only a shell.
    From(Box<TaskMeta>),
}

/// The pane `meta`'s agent has: open, and not only the shell Rex restores
/// after a restart that did not bring the agent back.
fn agent_pane(rex: &RexCli, meta: &TaskMeta) -> Result<Option<kitchn_core::BlockId>> {
    let Some(block) = &meta.block else {
        return Ok(None);
    };
    let there = rex.pane_exists(block)? && rex.agent_process(block) != AgentProcess::Shell;
    Ok(there.then(|| block.clone()))
}

/// How long a pane must stay only a shell before it is closed: Rex shows
/// one for a moment before it brings a restored agent back.
const SHELL_SETTLE: Duration = Duration::from_secs(1);

/// Gives Rex [`SHELL_SETTLE`] to bring `meta`'s agent back when its pane is
/// only a shell. Before the house lock, which must not wait on a pane;
/// [`close_shell`] then looks again.
pub(crate) fn settle_shell(home: &Home, rex: &RexCli, meta: &TaskMeta) {
    debug_assert!(!home.held_here(), "a pane is not waited for in the house");
    if let Some(block) = &meta.block
        && rex.agent_process(block) == AgentProcess::Shell
    {
        std::thread::sleep(SHELL_SETTLE);
    }
}

/// Closes `id`'s pane if it is still only a shell, [`settle_shell`] having
/// waited. Rex has no close that depends on what runs in the pane, so it is
/// looked at right before. The caller holds the task's [`LineLock`].
///
/// # Errors
/// When it is no longer only a shell, or Rex does not close it.
pub(crate) fn close_shell(
    rex: &RexCli,
    id: &kitchn_core::TaskId,
    block: &kitchn_core::BlockId,
) -> Result<()> {
    if rex.agent_process(block) != AgentProcess::Shell {
        anyhow::bail!(
            "{id}'s tab is no longer only a shell: its agent may be coming back; look at it there"
        );
    }
    rex.close_block(block)?;
    Ok(())
}

/// The task's record now, or the pane its agent already has; an error when
/// it was released.
pub(crate) fn base(home: &Home, rex: &RexCli, id: &kitchn_core::TaskId) -> Result<Reopen> {
    let fresh = home.load(id)?;
    if !fresh.is_open() {
        anyhow::bail!("{id} was released");
    }
    if let Some(block) = agent_pane(rex, &fresh)? {
        return Ok(Reopen::Focus(block));
    }
    Ok(Reopen::From(Box::new(fresh)))
}

/// Reopens a closed cook's tab on its conversation; `say` is its first
/// message.
pub fn reopen(id: &str, say: Option<&str>) -> Result<()> {
    // Its conversation loads, and its lines are typed, after it is printed.
    crate::pipe::outlive_reader();
    let opened = reopen_with(&Home::from_env()?, &RexCli::from_env(), id, say, None)?;
    match opened {
        Reopened::Forward | Reopened::Ready => Ok(()),
        Reopened::Covered(busy) => anyhow::bail!(
            "{id}'s tab is open, but {busy}: look at it (kitchn peek {id}); what you tell it waits until its prompt is empty"
        ),
    }
}

/// How long a reopened agent is given to load its conversation and show its
/// prompt.
const REOPEN_WAIT: Duration = Duration::from_secs(45);

/// How long the prompt of a tab that was still open is waited for.
const OPEN_WAIT: Duration = Duration::from_secs(3);

/// What reopening a cook came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reopened {
    /// Its tab was still open, at an empty prompt: brought to the front.
    Forward,
    /// In a new tab, at an empty prompt.
    Ready,
    /// Its tab, new or still open, shows no empty prompt.
    Covered(Busy),
}

/// Brings a cook's tab, open in `block`, forward, answering a trust prompt
/// or a resume question left in it.
fn bring_forward(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    block: &kitchn_core::BlockId,
) -> Result<Reopened> {
    rex.focus(block)?;
    println!("{} is still open; brought its tab to the front", meta.id);
    let Some(pane) = PaneLock::take(home, block)? else {
        return Ok(Reopened::Covered(Busy::Writer));
    };
    let found = TaskMeta {
        block: Some(block.clone()),
        ..meta.clone()
    };
    crate::trust::accept_in(home, rex, &found, Some(&pane), std::time::Duration::ZERO);
    Ok(match crate::screen::settle(&pane, rex, block, OPEN_WAIT)? {
        Look::Free => Reopened::Forward,
        Look::Busy(busy) => Reopened::Covered(busy),
    })
}

/// The arguments that resume `meta`'s conversation in `wt`: `session` when
/// given, else the cook's own, else the agent's last.
fn conversation(home: &Home, meta: &TaskMeta, wt: &Path, session: Option<&str>) -> Vec<String> {
    match meta.agent {
        Agent::Claude => session
            .map(str::to_owned)
            .or_else(|| cook_session(wt))
            .map_or_else(|| vec!["--continue".into()], |s| vec!["--resume".into(), s]),
        Agent::Codex => session
            .map(str::to_owned)
            .or_else(|| {
                crate::codex_session::sessions_dir()
                    .and_then(|sessions| codex_cook_session(home, &meta.id, wt, &sessions))
            })
            .map_or_else(
                || vec!["resume".into(), "--last".into()],
                |s| vec!["resume".into(), s],
            ),
    }
}

/// [`reopen`] in `home`, on `session` when given (a paused cook's
/// recorded conversation), else the cook's latest. Returns once its agent
/// shows an empty prompt, with Claude's question about how to resume
/// answered on the way, or says what the tab shows instead; orders that
/// waited are typed then.
///
/// # Errors
/// When the task is not a cook, was released, has no worktree, or its tab
/// does not open.
pub fn reopen_with(
    home: &Home,
    rex: &RexCli,
    id: &str,
    say: Option<&str>,
    session: Option<&str>,
) -> Result<Reopened> {
    let meta = home.load(&id.parse()?)?;
    crate::account::use_root(home, &meta.root)?;
    if meta.role != Role::Cook {
        anyhow::bail!(
            "{id} is a {}; only a cook's conversation can be reopened",
            meta.role
        );
    }
    if let Some(block) = agent_pane(rex, &meta)? {
        return bring_forward(home, rex, &meta, &block);
    }
    // Before its shell is closed or a lock is held.
    crate::launch::check_account(home, &meta)?;
    // No line is on its way into the shell this may close.
    let lines = LineLock::take(home, &meta.id)?;
    settle_shell(home, rex, &meta);
    // The house lock until the new tab is saved, so a dishwash cannot remove
    // the worktree under the reopened agent; the save starts from the record
    // read under it, so a protection made meanwhile stays.
    let lock = home.lock()?;
    let meta = match base(home, rex, &meta.id)? {
        Reopen::Focus(block) => {
            drop(lock);
            drop(lines);
            return bring_forward(home, rex, &meta, &block);
        }
        Reopen::From(meta) => *meta,
    };
    let wt = meta
        .worktree
        .clone()
        .filter(|w| w.is_dir())
        .with_context(|| format!("{id} has no worktree"))?;
    // A run of its own, on the cook station's model for the cook's agent.
    let worker = crate::launch::Worker::at_post(
        &crate::launch::project_config(home, &meta.root)?,
        kitchn_core::Post::Cook,
        &meta.id,
        (Some(meta.agent), None),
        meta.agent,
    );
    let env = worker.env(home, &wt)?;
    // The shell Rex restored in its agent's place: the new tab replaces it.
    if let Some(shell) = &meta.block
        && rex.pane_exists(shell)?
    {
        close_shell(rex, &meta.id, shell)?;
    }
    // Its agent is not running: a target cleaned since is seeded before
    // it starts again.
    crate::warm::start(&meta.id, &wt);
    let mut resume = conversation(home, &meta, &wt, session);
    resume.extend(worker.model_args());
    if let Some(text) = say.filter(|t| !t.trim().is_empty()) {
        if meta.agent == Agent::Claude {
            resume.push("--".into());
        }
        resume.push(text.to_owned());
    }
    let resume = crate::launch::agent_args(meta.agent, worker.subagent_cap(home, &wt), resume);
    let bin = agent_bin(meta.agent)?;
    let plan = crate::launch::resume_plan(home, meta.agent, &bin, &resume);
    let name = crate::workspace::project_of_root(&meta.root);
    let title = meta
        .issue
        .map_or_else(|| format!("cook {id}"), |n| format!("cook #{n}"));
    let pane = rex.open(&Launch {
        title,
        cwd: wt.clone(),
        env,
        command: crate::launch::agent_command(&bin, &resume, plan.as_ref()),
        place: repo_place(rex, &name)?,
    })?;
    worker.note_started(home);
    // Held before anyone can find the pane, until it is settled: an order
    // told meanwhile waits, and never answers how to resume.
    let hold = PaneLock::take(home, &pane.block);
    let (meta, ()) = home.update_held(&lock, &meta.id, |m| {
        reopened(m, pane.window, pane.block.clone());
        crate::account::keep_in(m);
    })?;
    crate::activity::note(
        home,
        &meta,
        kitchn_core::ActivityKind::Event,
        "tab reopened",
    );
    println!("{id}\t{}", pane.block);
    // Its hooks may need the house while it loads, and its waiting lines
    // are typed below.
    drop(lock);
    drop(lines);
    let Some(hold) = hold? else {
        return Ok(Reopened::Covered(Busy::Writer));
    };
    crate::jobs_pane::open(home, rex, &meta);
    crate::trust::accept_in(home, rex, &meta, Some(&hold), crate::trust::START_WAIT);
    match crate::screen::settle(&hold, rex, &pane.block, REOPEN_WAIT)? {
        Look::Free => {
            drop(hold);
            crate::orders::sweep_one(home, rex, &meta.id)?;
            Ok(Reopened::Ready)
        }
        Look::Busy(busy) => Ok(Reopened::Covered(busy)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_still_open_is_forward_only_at_an_empty_prompt() {
        let prompt = include_str!("../tests/fixtures/screens/claude-prompt.txt");
        let card = include_str!("../tests/fixtures/screens/claude-announcement.txt");
        for (screen, came_to) in [
            (prompt, Reopened::Forward),
            (card, Reopened::Covered(Busy::Dialog)),
            ("$ ", Reopened::Covered(Busy::NoPrompt)),
        ] {
            let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let shown = dir.path().join("screen");
            std::fs::write(&shown, screen).unwrap_or_else(|e| unreachable!("{e}"));
            let rex = crate::test_rex::script(
                dir.path(),
                &format!(
                    "  capture*) cat '{}'; exit 0 ;;\n  *) exit 0 ;;",
                    shown.display()
                ),
            );
            let block =
                kitchn_core::BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
            let got = bring_forward(
                &Home::new(dir.path().join("home")),
                &rex,
                &meta("acme-c1", Role::Cook),
                &block,
            )
            .unwrap_or_else(|e| unreachable!("{e:#}"));
            assert_eq!(got, came_to);
        }
    }

    #[test]
    fn the_last_message_stops_at_the_next_tool_call() {
        let tail = "⏺ The batch had real failures.\n  I'll look at the dates.\n\n⏺ Bash(grep -c FAILED ws2.log)\n  ⎿  130\n";
        assert_eq!(
            last_message(tail),
            Some(vec![
                "⏺ The batch had real failures.",
                "  I'll look at the dates.",
                ""
            ])
        );
        assert_eq!(last_message("⏺ Bash(ls)\n  ⎿  a\n"), None);
        assert_eq!(last_message("⏺ Done.\n"), Some(vec!["⏺ Done."]));
    }
    use kitchn_core::{ProgramStatus, TaskId};
    use std::path::PathBuf;

    struct Gone;
    impl Rex for Gone {
        fn program_status(
            &self,
            _: &kitchn_core::BlockId,
        ) -> kitchn_core::Result<Option<ProgramStatus>> {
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

    fn meta(id: &str, role: Role) -> TaskMeta {
        TaskMeta {
            id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            role,
            repo: "o/r".into(),
            root: PathBuf::from("/r"),
            worktree: None,
            agent: Agent::Codex,
            window: Some("window:1".into()),
            block: Some(
                kitchn_core::BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")),
            ),
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    fn finished(home: &Home, m: &TaskMeta, text: &str) {
        let dir = home.task_dir(&m.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("exit.code"), "0").unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(output_path(home, m), text).unwrap_or_else(|e| unreachable!("{e}"));
        home.save(m).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_cook_conversation_is_told_from_an_inspectors() {
        let line = |text: &str| {
            serde_json::json!({"type": "user", "message": {"content": text}}).to_string()
        };
        let first = r#"{"type":"summary"}"#;
        assert!(is_cook_conversation(&format!(
            "{first}\n{}",
            line("# Cook brief: o/r #9")
        )));
        assert!(is_cook_conversation(&line("# Fix round 1: x #9")));
        assert!(!is_cook_conversation(&line("# Inspector brief: r-i9")));
        assert!(!is_cook_conversation(""));
        let dir = claude_sessions_dir(Path::new("/Users/x/.kitchn-rex/worktrees/r/i9"));
        assert!(dir.is_some_and(|d| d.ends_with("-Users-x--kitchn-rex-worktrees-r-i9")));
    }

    #[test]
    fn delivered_inspection_closes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = meta("r-i1-inspect-1", Role::Inspector);
        m.extra
            .insert("delivered_at".into(), "2026-12-17T00:00:00Z".into());
        finished(&home, &m, "Verdict: sound\n");
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close(_))
        ));
    }

    #[test]
    fn a_delivered_inspection_with_work_left_running_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = meta("r-i1-inspect-1", Role::Inspector);
        m.extra
            .insert("delivered_at".into(), "2026-12-17T00:00:00Z".into());
        finished(&home, &m, "Verdict: sound\n");
        let child: WorkProbe<'_> = &|_| {
            Ok(vec![crate::procs::Proc {
                pid: 77,
                ppid: 1,
                secs: 60,
                cpu: 0.0,
                mem_mib: 1,
                command: "cargo test".into(),
            }])
        };
        assert!(kept(judge(&home, &Gone, &m, child, &fixed_now)).contains("pid 77"));
        let unreadable: WorkProbe<'_> = &|_| anyhow::bail!("ps failed");
        assert!(
            kept(judge(&home, &Gone, &m, unreadable, &fixed_now)).contains("could not be read")
        );
    }

    /// Panes by block: `block:cook` runs pid 100, `block:1` (the
    /// inspection's) ran a program that ended.
    struct Panes;
    impl Rex for Panes {
        fn program_status(
            &self,
            _: &kitchn_core::BlockId,
        ) -> kitchn_core::Result<Option<ProgramStatus>> {
            Ok(Some(ProgramStatus::default()))
        }
        fn screen_tail(
            &self,
            _: &kitchn_core::BlockId,
            _: usize,
        ) -> kitchn_core::Result<Option<String>> {
            Ok(None)
        }
        fn pane_process(
            &self,
            block: &kitchn_core::BlockId,
        ) -> kitchn_core::Result<Option<kitchn_core::PaneProcess>> {
            // A pane whose program ended reports its exit and no child.
            let child = (block.as_str() == "block:cook").then(|| kitchn_core::PaneProcessInfo {
                pid: 100,
                user_id: None,
                name: "login".into(),
                path: None,
                argv0: None,
            });
            Ok(Some(kitchn_core::PaneProcess {
                last_exit: child
                    .is_none()
                    .then_some(kitchn_core::PaneExit { exit_code: 0 }),
                child,
                foreground: None,
                ancestors: Vec::new(),
            }))
        }
    }

    #[test]
    fn an_inspection_closes_while_its_cook_runs_a_check_in_their_worktree() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let wt = tmp.path().join("wt");
        fs::create_dir_all(&wt).unwrap_or_else(|e| unreachable!("{e}"));
        let mut cook = meta("r-i1", Role::Cook);
        cook.worktree = Some(wt.clone());
        cook.block =
            Some(kitchn_core::BlockId::new("block:cook").unwrap_or_else(|e| unreachable!("{e}")));
        let mut insp = meta("r-i1-inspect-1", Role::Inspector);
        insp.worktree = Some(wt);
        insp.subject = Some(cook.id.clone());
        insp.extra.insert("requested_by".into(), "r-i1".into());
        finished(&home, &insp, "Verdict: sound\n");
        // Everything below runs in the shared worktree: the cook's pane
        // shell, its agent, and the check its Bash tool started.
        let procs = [
            (100, 1, "-zsh"),
            (200, 100, "claude --settings {}"),
            (210, 200, "/bin/sh -c just check"),
            (220, 210, "cargo clippy --workspace"),
        ]
        .map(|(pid, ppid, command)| crate::procs::Proc {
            pid,
            ppid,
            secs: 60,
            cpu: 0.0,
            mem_mib: 1,
            command: command.into(),
        });
        let work: WorkProbe<'_> = &|m| {
            let root = match m.block.as_ref() {
                Some(b) => crate::procs::program_pid(Panes.pane_process(b)?),
                None => None,
            };
            Ok(crate::procs::task_work(
                &procs,
                &std::collections::BTreeMap::new(),
                root,
                None,
            ))
        };
        assert!(matches!(
            judge(&home, &Panes, &insp, work, &fixed_now),
            Ok(Verdict::Close("its cook reads the saved result"))
        ));
        // The cook's own pane runs the check: it would keep the cook.
        assert!(work_keeps(&cook, work).is_some_and(|w| w.to_string().contains("pid 220")));
    }

    #[test]
    fn a_task_whose_background_job_runs_stays_until_it_ends() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = meta("r-i1-inspect-1", Role::Inspector);
        m.extra
            .insert("delivered_at".into(), "2026-12-17T00:00:00Z".into());
        finished(&home, &m, "Verdict: sound\n");
        // Its process runs outside any worktree: only the job keeps it.
        let (job, mut child) = crate::jobs::start_in(
            &home,
            m.id.clone(),
            Some("poster"),
            crate::jobs::JobRun {
                log: Path::new("post.log"),
                cwd: tmp.path(),
                command: &["sleep".to_owned(), "30".to_owned()],
            },
            crate::job_log::Watch::default(),
            None,
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        let kept_for = kept(judge(&home, &Gone, &m, no_work(), &fixed_now));
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", job.pgid)])
            .status();
        let _ = child.wait();
        assert_eq!(kept_for, "its job 1 (poster) runs");
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close("delivered to its cook"))
        ));
    }

    #[test]
    fn hand_started_inspection_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = meta("r-i1-inspect-1", Role::Inspector);
        finished(&home, &m, "Verdict: sound\n");
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Keep(_))
        ));
    }

    /// A review that finished with `text` as its result, written an hour
    /// before [`fixed_now`], in a worktree of its own when `wt` is given.
    fn finished_review(home: &Home, wt: Option<PathBuf>, text: &str) -> TaskMeta {
        let mut m = meta("r-pr7-abc1234", Role::Expediter);
        m.pr = Some(7);
        m.worktree = wt;
        finished(home, &m, text);
        let hour_ago = fixed_now() - Duration::from_secs(3_600);
        fs::File::options()
            .write(true)
            .open(output_path(home, &m))
            .and_then(|f| f.set_modified(hour_ago))
            .unwrap_or_else(|e| unreachable!("{e}"));
        m
    }

    #[test]
    fn a_finished_review_closes_once_its_result_is_saved() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = finished_review(&home, None, "Verdict: approve\n");
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close("its result is saved"))
        ));
        let mut settled = m;
        settled.done = Some(kitchn_core::MarkedDone {
            at: at_now(),
            why: "#7 is merged".into(),
        });
        assert!(matches!(
            judge(&home, &Gone, &settled, no_work(), &fixed_now),
            Ok(Verdict::Close("marked done"))
        ));
    }

    #[test]
    fn a_review_without_a_result_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = finished_review(&home, None, " \n");
        assert_eq!(
            kept(judge(&home, &Gone, &m, no_work(), &fixed_now)),
            "no saved result"
        );
        fs::remove_file(output_path(&home, &m)).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            review_verdict(&home, &m, fixed_now()),
            Verdict::Keep("no saved result".into())
        );
    }

    #[test]
    fn a_review_told_something_after_its_result_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = finished_review(&home, None, "Verdict: revise\n");
        // Told before its result was written: the result answers it.
        let before = kitchn_core::utc_from_unix(NOW_SECS - 7_200);
        m.extra.insert(kitchn_core::ORDER_AT.into(), before.into());
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close("its result is saved"))
        ));
        let after = kitchn_core::utc_from_unix(NOW_SECS - 1_800);
        m.extra.insert(kitchn_core::ORDER_AT.into(), after.into());
        assert_eq!(
            kept(judge(&home, &Gone, &m, no_work(), &fixed_now)),
            "it was told something or reopened after its result was saved"
        );
    }

    /// A message `id` from the owner to `to`, sent `secs_ago` before
    /// [`fixed_now`]: queued with no `read`, else typed, and read when `true`.
    fn message_to(home: &Home, to: &TaskMeta, id: &str, secs_ago: u64, read: Option<bool>) {
        let at = kitchn_core::utc_from_unix(NOW_SECS - secs_ago);
        message_at(home, to, id, &at, read);
    }

    /// [`message_to`], sent at `at` as kitchn writes it.
    fn message_at(home: &Home, to: &TaskMeta, id: &str, at: &str, read: Option<bool>) {
        let at = at.to_owned();
        let mut m = serde_json::json!({
            "id": id, "from": {"kind": "owner"},
            "to": {"kind": "task", "task": to.id.as_str()},
            "text": "one more thing", "sentAt": at,
        });
        if let (Some(read), Some(o)) = (read, m.as_object_mut()) {
            o.insert("deliveredAt".into(), at.clone().into());
            if read {
                o.insert("readAt".into(), at.into());
            }
        }
        let dir = home.root().join("messages");
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join(format!("{id}.json")), m.to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_review_with_a_message_unread_since_its_result_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = finished_review(&home, None, "Verdict: approve\n");
        // Read, or sent before its result: the result answers it.
        message_to(&home, &m, "aaaaa1", 1_800, Some(true));
        message_to(&home, &m, "aaaaa2", 7_200, Some(false));
        let mut other = meta("r-c9", Role::Cook);
        other.block = None;
        message_to(&home, &other, "aaaaa3", 1_800, None);
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close("its result is saved"))
        ));
        // Typed after its result, never read.
        message_to(&home, &m, "aaaaa4", 1_800, Some(false));
        let why = "a message sent after its result is not read yet";
        assert_eq!(kept(judge(&home, &Gone, &m, no_work(), &fixed_now)), why);
        // Queued after its result.
        fs::remove_file(home.root().join("messages/aaaaa4.json"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        message_to(&home, &m, "aaaaa5", 1_800, None);
        assert_eq!(kept(judge(&home, &Gone, &m, no_work(), &fixed_now)), why);
    }

    #[test]
    fn a_marked_done_review_with_a_message_unread_since_its_result_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = finished_review(&home, None, "Verdict: approve\n");
        m.done = Some(kitchn_core::MarkedDone {
            at: at_now(),
            why: "#7 is merged".into(),
        });
        message_to(&home, &m, "bbbbb1", 1_800, Some(true));
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close("marked done"))
        ));
        message_to(&home, &m, "bbbbb2", 1_800, Some(false));
        assert_eq!(
            kept(judge(&home, &Gone, &m, no_work(), &fixed_now)),
            "a message sent after its result is not read yet"
        );
    }

    #[test]
    fn a_message_in_its_results_millisecond_counts_as_after() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = finished_review(&home, None, "Verdict: approve\n");
        // The result is written 0.4 ms into a millisecond.
        let written = fixed_now() - Duration::from_secs(3_600) + Duration::from_micros(400);
        fs::File::options()
            .write(true)
            .open(output_path(&home, &m))
            .and_then(|f| f.set_modified(written))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let second = |ago: u64| kitchn_core::utc_from_unix(NOW_SECS - ago);
        let before = second(3_601).replace('Z', ".999Z");
        message_at(&home, &m, "ccccc1", &before, Some(false));
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close("its result is saved"))
        ));
        let same = second(3_600).replace('Z', ".000Z");
        message_at(&home, &m, "ccccc2", &same, Some(false));
        assert_eq!(
            kept(judge(&home, &Gone, &m, no_work(), &fixed_now)),
            "a message sent after its result is not read yet"
        );
    }

    #[test]
    fn a_review_whose_message_record_cannot_be_read_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = finished_review(&home, None, "Verdict: approve\n");
        m.done = Some(kitchn_core::MarkedDone {
            at: at_now(),
            why: "#7 is merged".into(),
        });
        let dir = home.root().join("messages");
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        // Being written: not a record yet.
        fs::write(dir.join("ddddd1.json.tmp"), "{").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close("marked done"))
        ));
        fs::write(dir.join("ddddd1.json"), "").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            kept(judge(&home, &Gone, &m, no_work(), &fixed_now))
                .starts_with("its messages could not be read")
        );
    }

    #[test]
    fn a_review_with_a_line_waiting_stays_even_marked_done() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = finished_review(&home, None, "Verdict: approve\n");
        m.done = Some(kitchn_core::MarkedDone {
            at: at_now(),
            why: "#7 is merged".into(),
        });
        let orders = home.task_dir(&m.id).join("orders.json");
        fs::write(
            &orders,
            r#"[{"text": "kitchn message aaaaa6: hi", "weight": "news"}]"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            kept(judge(&home, &Gone, &m, no_work(), &fixed_now)),
            "a line waits to be typed into it"
        );
        fs::write(&orders, "not json").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            kept(judge(&home, &Gone, &m, no_work(), &fixed_now))
                .starts_with("its waiting lines could not be read")
        );
        fs::write(&orders, "[]").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close("marked done"))
        ));
    }

    #[test]
    fn a_review_with_work_or_changes_left_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let wt = tmp.path().join("wt");
        fs::create_dir_all(&wt).unwrap_or_else(|e| unreachable!("{e}"));
        let git = |args: &[&str]| {
            repo::run("git", args, Some(&wt)).unwrap_or_else(|e| unreachable!("{e}"))
        };
        git(&["init", "-q"]);
        fs::write(wt.join("a.txt"), "one\n").unwrap_or_else(|e| unreachable!("{e}"));
        git(&["add", "a.txt"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "x",
        ]);
        let m = finished_review(&home, Some(wt.clone()), "Verdict: approve\n");
        let child: WorkProbe<'_> = &|_| {
            Ok(vec![crate::procs::Proc {
                pid: 88,
                ppid: 1,
                secs: 60,
                cpu: 0.0,
                mem_mib: 1,
                command: "cargo test".into(),
            }])
        };
        assert!(kept(judge(&home, &Gone, &m, child, &fixed_now)).contains("pid 88"));
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Close(_))
        ));
        fs::write(wt.join("a.txt"), "two\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            kept(judge(&home, &Gone, &m, no_work(), &fixed_now)),
            "its worktree has uncommitted changes"
        );
    }

    #[test]
    fn self_requested_closes_once_saved() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut insp = meta("r-i1-inspect-1", Role::Inspector);
        insp.extra.insert("requested_by".into(), "r-i1".into());
        finished(&home, &insp, "Verdict: revise\n");
        assert!(matches!(
            judge(&home, &Gone, &insp, no_work(), &fixed_now),
            Ok(Verdict::Close(_))
        ));
    }

    #[test]
    fn exited_without_a_result_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut insp = meta("r-i1-inspect-1", Role::Inspector);
        insp.extra.insert("requested_by".into(), "r-i1".into());
        finished(&home, &insp, "  \n");
        assert!(matches!(
            judge(&home, &Gone, &insp, no_work(), &fixed_now),
            Ok(Verdict::Keep(_))
        ));
    }

    /// A cook with a jobs pane, closed by a Rex whose close of the cook's
    /// pane, then of the jobs pane, exits so: the closes asked for, and the
    /// record after.
    fn closed_with_jobs_pane(cook_exit: u8, jobs_exit: u8) -> (Vec<String>, TaskMeta) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let rex = crate::test_rex::script(
            tmp.path(),
            &format!(
                "  'block close'*block:1) exit {cook_exit} ;;\n  'block close'*block:2) exit {jobs_exit} ;;"
            ),
        );
        let mut cook = meta("shop-i7", Role::Cook);
        cook.block = kitchn_core::BlockId::new("block:1").ok();
        cook.extra.insert("jobs_block".into(), "block:2".into());
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let result = close_locked(&home, &rex, &cook.id, &|_| Ok(None));
        assert_eq!(result.is_ok(), cook_exit == 0);
        let closes = crate::test_rex::calls(tmp.path())
            .lines()
            .filter_map(|l| l.strip_prefix("block close -s "))
            .filter_map(|l| l.split(' ').next().map(str::to_owned))
            .collect();
        let after = home.load(&cook.id).unwrap_or_else(|e| unreachable!("{e}"));
        (closes, after)
    }

    #[test]
    fn a_cook_closes_before_its_jobs_pane_and_keeps_it_when_refused() {
        let (closes, after) = closed_with_jobs_pane(0, 0);
        assert_eq!(closes, ["block:1", "block:2"]);
        assert!(after.extra_str("closed_at").is_some());
        assert_eq!(after.extra_str("jobs_block"), None);

        let (closes, after) = closed_with_jobs_pane(1, 0);
        assert_eq!(closes, ["block:1"], "its view stays with it");
        assert_eq!(after.extra_str("closed_at"), None);
        assert_eq!(after.extra_str("jobs_block").as_deref(), Some("block:2"));

        // The jobs pane alone refused: closed, and still named for the sweep.
        let (_, after) = closed_with_jobs_pane(0, 1);
        assert!(after.extra_str("closed_at").is_some());
        assert_eq!(after.extra_str("jobs_block").as_deref(), Some("block:2"));
    }

    #[test]
    fn non_inspection_and_closed_panes_stay() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let cook = meta("r-i1", Role::Cook);
        assert!(matches!(
            judge(&home, &Gone, &cook, no_work(), &fixed_now),
            Ok(Verdict::Keep(_))
        ));
        let mut m = meta("r-i1-inspect-1", Role::Inspector);
        m.extra.insert("closed_at".into(), "x".into());
        assert!(matches!(
            judge(&home, &Gone, &m, no_work(), &fixed_now),
            Ok(Verdict::Keep(_))
        ));
    }

    #[test]
    fn report_head_reads_the_first_word() {
        assert_eq!(
            report_head("Outcome: done\nHead: f3571a6d (see git log)\n"),
            Some("f3571a6d")
        );
        assert_eq!(report_head("Outcome: done\n"), None);
        assert_eq!(report_head("Head:\n"), None);
    }

    #[test]
    fn asks_question_reads_claudes_last_message() {
        let screen = "⏺ Bash(cat > .kr-report.md <<'EOF'\n  ⎿  (No output)\n\n⏺ I fixed it.\n\n  Should I push the fix to PR #113?\n\n✻ Crunched for 1m 48s\nnext:\n  1: Push\n  0: dismiss\n─────\n❯ yes push\n─────\n  Est. usage: $1.88\n  auto mode on\n  a\n  b\n  c\n  d\n  e\n  f\n  g\n";
        assert!(asks_question(screen));
        let earlier = "⏺ Should I start?\n\n❯ yes\n\n⏺ Read(src/main.rs)\n\n⏺ Done: all checks pass.\n\n✻ Baked for 2m\n";
        assert!(!asks_question(earlier), "only the last message counts");
    }

    #[test]
    fn asks_question_looks_at_the_last_lines() {
        assert!(asks_question(
            "Done.\nShould I push the fix to PR #113?\n\n> \n"
        ));
        assert!(!asks_question("All checks pass.\n"));
        assert!(!asks_question(""));
        let old = format!("Why?\n{}", "line\n".repeat(20));
        assert!(
            !asks_question(&old),
            "a question far up the screen is history"
        );
    }

    /// A task with nothing running but its agent.
    const fn no_work() -> WorkProbe<'static> {
        &|_| Ok(Vec::new())
    }

    /// A finished cook tidy would close: a final report naming its
    /// worktree's head, written an hour ago, its pane gone quiet.
    fn closable_cook(tmp: &Path) -> (Home, TaskMeta) {
        let home = Home::new(tmp.join("home"));
        let wt = tmp.join("wt");
        fs::create_dir_all(&wt).unwrap_or_else(|e| unreachable!("{e}"));
        let git = |args: &[&str]| {
            repo::run("git", args, Some(&wt)).unwrap_or_else(|e| unreachable!("{e}"))
        };
        git(&["init", "-q"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ]);
        let head = git(&["rev-parse", "HEAD"]);
        let mut m = meta("r-c1", Role::Cook);
        m.worktree = Some(wt);
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let report = output_path(&home, &m);
        fs::write(&report, format!("Outcome: done\nHead: {}\n", head.trim()))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let hour_ago = fixed_now() - Duration::from_secs(3_600);
        fs::File::options()
            .write(true)
            .open(&report)
            .and_then(|f| f.set_modified(hour_ago))
            .unwrap_or_else(|e| unreachable!("{e}"));
        (home, m)
    }

    fn kept(v: Result<Verdict>) -> String {
        match v {
            Ok(Verdict::Keep(why)) => why,
            other => unreachable!("expected to keep, got {other:?}"),
        }
    }

    #[test]
    fn a_finished_quiet_cook_closes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        assert!(matches!(
            judge(&home, &Gone, &cook, no_work(), &fixed_now),
            Ok(Verdict::Close("finished and quiet"))
        ));
    }

    #[test]
    fn a_question_past_four_thousand_characters_keeps_the_cook_open() {
        // The stop hook keeps a long message's end, where the question is.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        let turn_said = |message: &str| {
            // Ended an hour ago, with the text the stop hook keeps.
            let turn = crate::hook::Turn {
                at: kitchn_core::utc_from_unix(now_secs().saturating_sub(3_600)),
                message: crate::hook::Turn::ended(message).message,
            };
            fs::write(
                home.task_dir(&cook.id).join("turn.json"),
                serde_json::to_string(&turn).unwrap_or_else(|e| unreachable!("{e}")),
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        };
        let checks = "All checks pass. ".repeat(300);
        assert!(checks.chars().count() > 4000);
        turn_said(&format!("{checks}\nShould I push the branch?"));
        assert_eq!(
            kept(judge(&home, &Gone, &cook, no_work(), &fixed_now)),
            "it asked in its terminal and has commits GitHub does not"
        );
        // A statement of the same length closes.
        turn_said(&checks);
        assert!(matches!(
            judge(&home, &Gone, &cook, no_work(), &fixed_now),
            Ok(Verdict::Close("finished and quiet"))
        ));
    }

    #[test]
    fn a_cook_reopened_and_told_within_seconds_survives_a_tidy_pass() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut cook) = closable_cook(tmp.path());
        // kitchn reopen, then kitchn tell, seconds apart.
        reopened(
            &mut cook,
            "window:2".into(),
            kitchn_core::BlockId::new("block:2").unwrap_or_else(|e| unreachable!("{e}")),
        );
        // reopened stamps the real clock; the judgment reads the fixed one,
        // so the stamp, once checked, moves to seconds before it.
        assert!(
            cook.extra_str(kitchn_core::RESUMED_AT)
                .is_some_and(|at| kitchn_core::unix_nanos_from_utc(&at).is_some()),
            "reopen stamps a readable time"
        );
        cook.extra.insert(
            kitchn_core::RESUMED_AT.into(),
            crate::util::utc_from_unix(NOW_SECS - 5).into(),
        );
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("reopened or told"), "{why}");
        cook.extra.remove(kitchn_core::RESUMED_AT);
        cook.extra
            .insert(kitchn_core::ORDER_AT.into(), at_now().into());
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("reopened or told"), "{why}");
        // A stamp past ten minutes keeps nothing.
        cook.extra.insert(
            kitchn_core::ORDER_AT.into(),
            crate::util::utc_from_unix(NOW_SECS - 601).into(),
        );
        assert!(matches!(
            cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()),
            Ok(Verdict::Close(_))
        ));
    }

    #[test]
    fn a_cook_that_pinged_a_minute_ago_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        let minute_ago = crate::util::utc_from_unix(NOW_SECS - 63);
        let ping = kitchn_core::Activity::new(
            &minute_ago,
            kitchn_core::ActivityKind::Ping,
            "running post.py",
        );
        kitchn_core::record_activity(&home, &cook.id, &ping)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("active 63 s ago"), "{why}");
        // A guard's own note is not the cook being active.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        let guard = kitchn_core::Activity::new(
            &minute_ago,
            kitchn_core::ActivityKind::Guard,
            "idle: sous-chef told",
        );
        kitchn_core::record_activity(&home, &cook.id, &guard)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()),
            Ok(Verdict::Close(_))
        ));
    }

    #[test]
    fn a_cook_whose_pane_ran_something_after_its_report_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        let runs = home.task_dir(&cook.id).join("runs.jsonl");
        // 20 minutes ago: quiet since, but after its report (an hour ago).
        let at = crate::util::utc_from_unix(NOW_SECS - 1_200);
        let start = serde_json::json!({
            "event": "start", "id": "t1", "at": at, "command": "cargo test",
        });
        fs::write(&runs, format!("{start}\n")).unwrap_or_else(|e| unreachable!("{e}"));
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("active after its last report"), "{why}");
        // A command just now: not quiet.
        let start = serde_json::json!({
            "event": "start", "id": "t2", "at": at_now(), "command": "python post.py",
        });
        fs::write(&runs, format!("{start}\n")).unwrap_or_else(|e| unreachable!("{e}"));
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("active 0 s ago"), "{why}");
        // Activity older than the report keeps nothing.
        let old = serde_json::json!({
            "event": "start", "id": "t1", "at": "2026-01-01T00:00:00Z", "command": "ls",
        });
        fs::write(&runs, format!("{old}\n")).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()),
            Ok(Verdict::Close(_))
        ));
    }

    /// An inspection of `cook`, saved.
    fn inspection(home: &Home, cook: &TaskMeta, block: Option<&str>) -> TaskMeta {
        let mut insp = meta(&format!("{}-inspect-1", cook.id), Role::Inspector);
        insp.subject = Some(cook.id.clone());
        insp.block =
            block.map(|b| kitchn_core::BlockId::new(b).unwrap_or_else(|e| unreachable!("{e}")));
        home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        insp
    }

    #[test]
    fn an_unreadable_inspection_record_keeps_the_cook_and_hides_no_later_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        let mut second = inspection(&home, &cook, Some("block:5"));
        second.id =
            kitchn_core::TaskId::new("r-c1-inspect-2").unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&second).unwrap_or_else(|e| unreachable!("{e}"));
        let first = home.task_dir(
            &kitchn_core::TaskId::new("r-c1-inspect-1").unwrap_or_else(|e| unreachable!("{e}")),
        );
        fs::write(first.join("meta.json"), "{broken").unwrap_or_else(|e| unreachable!("{e}"));
        let why = kept(cook_verdict(&home, &Working, &cook, no_work(), fixed_now()));
        assert!(why.contains("could not be read"), "{why}");
        // With the broken one gone, the running second one still counts.
        fs::remove_dir_all(&first).unwrap_or_else(|e| unreachable!("{e}"));
        let ids: Vec<String> = inspections_of(&home, &cook.id)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .iter()
            .map(|m| m.id.to_string())
            .collect();
        assert_eq!(ids, ["r-c1-inspect-2"]);
        let why = kept(cook_verdict(&home, &Working, &cook, no_work(), fixed_now()));
        assert!(why.contains("r-c1-inspect-2 is working"), "{why}");
    }

    #[test]
    fn a_cook_with_a_running_inspection_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        // Saved, its pane not open yet: starting.
        inspection(&home, &cook, None);
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("r-c1-inspect-1 is starting"), "{why}");
        // Its pane runs: working.
        inspection(&home, &cook, Some("block:5"));
        let why = kept(cook_verdict(&home, &Working, &cook, no_work(), fixed_now()));
        assert!(why.contains("is working"), "{why}");
    }

    #[test]
    fn a_cook_with_an_undelivered_inspection_result_stays_until_delivered() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        let mut insp = inspection(&home, &cook, Some("block:5"));
        finished(&home, &insp, "Verdict: revise\n");
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("not delivered yet"), "{why}");
        insp.extra.insert("delivered_at".into(), at_now().into());
        home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()),
            Ok(Verdict::Close(_))
        ));
        // One the cook asked for itself is its own to read, and a failed
        // or released one waits on nothing.
        insp.extra.remove("delivered_at");
        insp.extra
            .insert("requested_by".into(), cook.id.as_str().into());
        home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()),
            Ok(Verdict::Close(_))
        ));
    }

    /// `secs` and `millis` as kitchn writes a done mark or a ping.
    fn at_millis(secs: u64, millis: u32) -> String {
        let whole = kitchn_core::utc_from_unix(secs);
        format!("{}.{millis:03}Z", whole.trim_end_matches('Z'))
    }

    /// A closable cook (reported an hour ago) marked done at `secs.500`,
    /// with done's own note in its feed, as `kitchn done` leaves it.
    fn done_cook(tmp: &Path, secs: u64) -> (Home, TaskMeta) {
        let (home, mut cook) = closable_cook(tmp);
        cook.done = Some(kitchn_core::MarkedDone {
            at: at_millis(secs, 500),
            why: "settled".into(),
        });
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::record_activity(
            &home,
            &cook.id,
            &kitchn_core::Activity::new(
                &at_millis(secs, 500),
                kitchn_core::ActivityKind::Event,
                &format!("{}settled", crate::done::NOTE),
            ),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        (home, cook)
    }

    /// The instant every test here judges at: fixed, so no record a test
    /// writes and no age tidy computes depends on when the test runs.
    const NOW_SECS: u64 = 1_790_000_000;

    fn now_secs() -> u64 {
        NOW_SECS
    }

    fn fixed_now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS)
    }

    /// [`NOW_SECS`] as kitchn writes a time.
    fn at_now() -> String {
        kitchn_core::utc_from_unix(NOW_SECS)
    }

    fn ping_at(home: &Home, cook: &TaskMeta, at: &str) {
        kitchn_core::record_activity(
            home,
            &cook.id,
            &kitchn_core::Activity::new(at, kitchn_core::ActivityKind::Ping, "a ping"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn closes(v: Result<Verdict>) -> bool {
        matches!(v.ok(), Some(Verdict::Close("marked done")))
    }

    #[test]
    fn a_done_cook_closes_when_nothing_keeps_it() {
        // Scenario cook_to_done: kitchn done, then kitchn tidy --confirm, at
        // once, though the report and done's own note are recent.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = done_cook(tmp.path(), now_secs());
        assert!(closes(cook_verdict(
            &home,
            &Gone,
            &cook,
            no_work(),
            fixed_now()
        )));
    }

    #[test]
    fn a_failed_inspection_its_record_settles_closes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut insp = meta("r-i1-inspect-1", Role::Inspector);
        let dir = home.task_dir(&insp.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("exit.code"), "1").unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            kept(judge(&home, &Gone, &insp, no_work(), &fixed_now)).starts_with("it is failed")
        );
        insp.done = Some(kitchn_core::MarkedDone {
            at: at_now(),
            why: "settled".into(),
        });
        assert!(closes(judge(&home, &Gone, &insp, no_work(), &fixed_now)));
    }

    #[test]
    fn an_inspection_marked_done_while_it_runs_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut insp = meta("r-i1-inspect-1", Role::Inspector);
        insp.done = Some(kitchn_core::MarkedDone {
            at: at_now(),
            why: "settled".into(),
        });
        // Its runner works: no exit code yet, its pane open.
        fs::create_dir_all(home.task_dir(&insp.id)).unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            kept(judge(&home, &Working, &insp, no_work(), &fixed_now)),
            "it is working"
        );
    }

    #[test]
    fn a_research_closes_once_its_result_is_saved() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let r = meta("r-research-why", Role::Commis);
        let dir = home.task_dir(&r.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&r).unwrap_or_else(|e| unreachable!("{e}"));
        // Still running: kept.
        assert!(kept(judge(&home, &Working, &r, no_work(), &fixed_now)).starts_with("it is"));
        // Its runner exited 0 with research.md written: closed.
        finished(&home, &r, "# Findings\n");
        assert!(output_path(&home, &r).ends_with("research.md"));
        assert!(matches!(
            judge(&home, &Gone, &r, no_work(), &fixed_now),
            Ok(Verdict::Close("its result is saved"))
        ));
        // Something still runs in its pane: kept.
        let child: WorkProbe<'_> = &|_| {
            Ok(vec![crate::procs::Proc {
                pid: 77,
                ppid: 1,
                secs: 60,
                cpu: 0.0,
                mem_mib: 1,
                command: "cargo build".into(),
            }])
        };
        assert!(kept(judge(&home, &Gone, &r, child, &fixed_now)).contains("pid 77"));
    }

    #[test]
    fn a_done_cook_is_kept_first_for_work_it_runs() {
        // (a), ahead of an open question.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut cook) = done_cook(tmp.path(), now_secs());
        kitchn_core::ask(
            &home,
            &mut cook,
            kitchn_core::Asking::text("Which one?"),
            &at_now(),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let script = |_: &TaskMeta| -> Result<Vec<crate::procs::Proc>> {
            Ok(vec![crate::procs::Proc {
                pid: 77,
                ppid: 1,
                secs: 5,
                cpu: 0.0,
                mem_mib: 1,
                command: "sleep 300".into(),
            }])
        };
        let why = kept(cook_verdict(&home, &Gone, &cook, &script, fixed_now()));
        assert_eq!(why, "it still runs sleep (pid 77)");
    }

    #[test]
    fn a_tab_is_kept_for_the_kitchn_command_it_runs_by_name() {
        let cook = meta("acme-1", Role::Cook);
        let keeps = |command: &str| {
            let one = crate::procs::Proc {
                pid: 77,
                ppid: 1,
                secs: 5,
                cpu: 0.0,
                mem_mib: 1,
                command: command.into(),
            };
            work_keeps(&cook, &|_| Ok(vec![one.clone()]))
        };
        assert_eq!(
            keeps("/k/kitchn hook stop"),
            Some(Kept::Ending {
                pid: 77,
                name: "kitchn hook stop".into()
            })
        );
        assert_eq!(
            keeps("/k/kitchn land acme-1"),
            Some(Kept::For("it still runs kitchn land (pid 77)".into()))
        );
        assert_eq!(work_keeps(&cook, no_work()), None);
    }

    #[test]
    fn a_close_waits_for_what_is_ending_and_for_nothing_else() {
        use std::cell::{Cell, RefCell};
        let ending = |pid| Kept::Ending {
            pid,
            name: "kitchn hook stop".into(),
        };
        let work = Kept::For("it still runs sleep (pid 9)".into());
        // What each close finds in turn, how many waits the time allows,
        // which were waited for, and what keeps the tab at the end.
        for (finds, waits, waited_for, kept) in [
            (vec![None], 9, vec![], None),
            (vec![Some(ending(7)), None], 9, vec![7], None),
            (
                vec![Some(ending(7)), Some(ending(8)), None],
                9,
                vec![7, 8],
                None,
            ),
            (vec![Some(ending(7)); 3], 2, vec![7, 7], Some(ending(7))),
            (
                vec![Some(ending(7)), Some(work.clone())],
                9,
                vec![7],
                Some(work.clone()),
            ),
            (vec![Some(work.clone())], 9, vec![], Some(work.clone())),
        ] {
            let left = RefCell::new(finds.into_iter());
            let waited = RefCell::new(Vec::new());
            let time = Cell::new(waits);
            let done = close_after_ending(
                &|| {
                    let found = left.borrow_mut().next().unwrap_or_else(|| unreachable!());
                    Ok(found.map_or_else(
                        || Closing::Closed(Box::new(meta("acme-1", Role::Cook)), true),
                        Closing::Kept,
                    ))
                },
                &|pid, _| {
                    waited.borrow_mut().push(pid);
                    time.set(time.get() - 1);
                },
                &|| time.get() == 0,
            )
            .unwrap_or_else(|e| unreachable!("{e:#}"));
            let stays = match done {
                Closing::Closed(..) => None,
                Closing::Kept(why) => Some(why),
            };
            assert_eq!(stays, kept);
            assert_eq!(waited.into_inner(), waited_for);
            assert_eq!(left.into_inner().count(), 0, "every close was tried");
        }
        // A close that fails is an error, not a reason to wait.
        let failed = close_after_ending(
            &|| anyhow::bail!("rex failed"),
            &|_, _| unreachable!("nothing to wait for"),
            &|| false,
        );
        assert!(failed.is_err());
    }

    #[test]
    fn a_wait_ends_with_its_process_or_its_time() {
        let mut child = std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .unwrap_or_else(|e| unreachable!("{e}"));
        // Its time is over: back at once, though it runs.
        wait_for_end(child.id(), Instant::now());
        assert!(matches!(child.try_wait(), Ok(None)));
        // Ended, though nobody has read its exit yet.
        child.kill().unwrap_or_else(|e| unreachable!("{e}"));
        let until = Instant::now() + Duration::from_secs(600);
        wait_for_end(child.id(), until);
        assert!(Instant::now() < until);
        let _ = child.wait();
    }

    #[test]
    fn a_done_cook_is_kept_for_an_inspection_not_delivered() {
        // (b)
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = done_cook(tmp.path(), now_secs());
        let mut insp = inspection(&home, &cook, Some("block:5"));
        finished(&home, &insp, "Verdict: revise\n");
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("not delivered yet"), "{why}");
        insp.extra.insert("delivered_at".into(), at_now().into());
        home.save(&insp).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(closes(cook_verdict(
            &home,
            &Gone,
            &cook,
            no_work(),
            fixed_now()
        )));
    }

    #[test]
    fn a_done_cook_is_kept_for_a_question_asked_long_before_until_answered() {
        // (c): never filtered by time.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let now = now_secs();
        let (home, mut cook) = done_cook(tmp.path(), now);
        let two_hours_ago = kitchn_core::utc_from_unix(now.saturating_sub(7_200));
        kitchn_core::ask(
            &home,
            &mut cook,
            kitchn_core::Asking::text("Which one?"),
            &two_hours_ago,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert_eq!(why, "it asked you something");
        // Answered but not yet typed into its pane: still open, so the
        // pane a retry types into stays.
        let ns = claim_answer(&home, &mut cook);
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert_eq!(why, "it asked you something");
        deliver(&home, &cook, &ns);
        assert!(closes(cook_verdict(
            &home,
            &Gone,
            &cook,
            no_work(),
            fixed_now()
        )));
    }

    #[test]
    fn a_reported_cook_is_kept_while_an_answer_is_being_delivered() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut cook) = closable_cook(tmp.path());
        let hour_ago = kitchn_core::utc_from_unix(now_secs().saturating_sub(3_600));
        kitchn_core::ask(
            &home,
            &mut cook,
            kitchn_core::Asking::text("Which one?"),
            &hour_ago,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let ns = claim_answer(&home, &mut cook);
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert_eq!(why, "it asked you something");
        deliver(&home, &cook, &ns);
        assert!(matches!(
            cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()),
            Ok(Verdict::Close(_))
        ));
    }

    #[test]
    fn a_tab_is_not_closed_while_its_task_is_given_a_line() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let mut cook = meta("acme-c1", Role::Cook);
        cook.block =
            Some(kitchn_core::BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")));
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 0 ;;");
        let close = || {
            close_locked(&home, &rex, &cook.id, &|_| Ok(None))
                .unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        let lines = LineLock::take(&home, &cook.id).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(
            matches!(close(), Closing::Kept(why) if why.to_string().contains("giving it a line"))
        );
        assert!(!crate::test_rex::calls(tmp.path()).contains("block close"));
        drop(lines);
        assert!(matches!(close(), Closing::Closed(_, true)));
    }

    #[test]
    fn a_reopen_closes_a_restored_shell_only_after_the_order_being_given_to_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let mut cook = meta("acme-c1", Role::Cook);
        cook.block =
            Some(kitchn_core::BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")));
        cook.worktree = Some(tmp.path().to_path_buf());
        cook.repo = "local/acme".into();
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        // The close is refused, which ends the reopen before it opens a tab.
        let cases = format!(
            "{}\n  'block call'*process) echo '{{\"child\":{{\"pid\":7}},\"foreground\":{{\"pid\":8,\"argv0\":\"-zsh\"}}}}'; exit 0 ;;\n  'block close'*) exit 1 ;;\n  *) exit 0 ;;",
            crate::test_rex::slow_look(tmp.path())
        );
        let rex = crate::test_rex::script(tmp.path(), &cases);
        std::thread::scope(|s| {
            let order = s.spawn(|| {
                let lines = LineLock::take(&home, &cook.id)?;
                let line = crate::orders::Line::new(crate::orders::Weight::Order, "rebase");
                crate::orders::give(&home, &rex, &lines, &cook, line)
            });
            crate::test_rex::typing(tmp.path());
            let reopen = s.spawn(|| reopen_with(&home, &rex, cook.id.as_str(), None, None));
            std::thread::sleep(Duration::from_millis(300));
            crate::test_rex::let_go(tmp.path());
            assert!(matches!(
                order.join(),
                Ok(Ok(crate::orders::Given::Typed { .. }))
            ));
            assert!(matches!(reopen.join(), Ok(Err(_))));
        });
        let calls = crate::test_rex::calls(tmp.path());
        let at = |call: &str| {
            calls
                .find(call)
                .unwrap_or_else(|| unreachable!("{call}: {calls}"))
        };
        assert!(at("rebase") < at("block close"), "{calls}");
    }

    /// Claims an answer to `cook`'s open questions, as `kitchn answer` does
    /// before typing it.
    fn claim_answer(home: &Home, cook: &mut TaskMeta) -> Vec<u32> {
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::answer(
            home,
            &held,
            cook,
            kitchn_core::Pick::Sole { except: None },
            "this one",
            "owner",
            &at_now(),
        )
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// Marks the answer to `ns` typed into `cook`'s pane.
    fn deliver(home: &Home, cook: &TaskMeta, ns: &[u32]) {
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::answer_delivered(home, &held, &cook.id, ns)
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_done_cook_is_kept_for_a_ping_a_millisecond_after_the_mark() {
        // (d), within the mark's own second.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let now = now_secs();
        let (home, cook) = done_cook(tmp.path(), now);
        ping_at(&home, &cook, &at_millis(now, 501));
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert_eq!(why, "its feed has news after it was marked done");
    }

    #[test]
    fn a_ping_a_millisecond_before_the_mark_or_a_whole_second_earlier_does_not_keep() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let now = now_secs();
        let (home, cook) = done_cook(tmp.path(), now);
        ping_at(&home, &cook, &at_millis(now, 499));
        ping_at(&home, &cook, &kitchn_core::utc_from_unix(now - 1));
        assert!(closes(cook_verdict(
            &home,
            &Gone,
            &cook,
            no_work(),
            fixed_now()
        )));
    }

    /// Adds `text` to `task`'s record `file` as it is, last written
    /// `secs_ago`.
    fn record_text(home: &Home, task: &TaskMeta, file: &str, text: &str, secs_ago: u64) {
        let path = home.task_dir(&task.id).join(file);
        kitchn_core::private::append_line(&path, text).unwrap_or_else(|e| unreachable!("{e}"));
        fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(fixed_now() - Duration::from_secs(secs_ago)))
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    /// The records tidy reads a cook's silence from, and what it calls them.
    const RECORDS: [(&str, &str); 4] = [
        ("activity.jsonl", "feed"),
        ("questions.jsonl", "questions file"),
        ("runs.jsonl", "run log"),
        ("turn.json", "turn file"),
    ];

    fn unreadable_line(what: &str) -> String {
        format!(
            "its {what} has a line that cannot be read, and was written to less than 10 minutes ago"
        )
    }

    /// A cook tidy closes: marked done, or finished and quiet.
    fn quiet_cook(tmp: &Path, done: bool) -> (Home, TaskMeta) {
        if done {
            done_cook(tmp, now_secs() - 1_200)
        } else {
            closable_cook(tmp)
        }
    }

    #[test]
    fn a_line_that_does_not_parse_keeps_a_cook_until_its_record_is_quiet() {
        let torn = r#"{"at":"2026-09-21T1"#;
        for (file, what) in RECORDS {
            for done in [false, true] {
                let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
                let (home, cook) = quiet_cook(tmp.path(), done);
                let judged = || judge(&home, &Gone, &cook, no_work(), &fixed_now);
                record_text(&home, &cook, file, torn, 599);
                assert_eq!(kept(judged()), unreadable_line(what), "done: {done}");
                // The old line stays in the file; ten quiet minutes settle it.
                record_text(&home, &cook, file, "", 600);
                assert!(
                    matches!(judged(), Ok(Verdict::Close(_))),
                    "{file}, done: {done}"
                );
            }
        }
    }

    #[test]
    fn a_record_that_cannot_be_read_keeps_a_cook_and_says_why() {
        for (file, what) in RECORDS {
            for done in [false, true] {
                let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
                let (home, cook) = quiet_cook(tmp.path(), done);
                let path = home.task_dir(&cook.id).join(file);
                let _ = fs::remove_file(&path);
                fs::create_dir(&path).unwrap_or_else(|e| unreachable!("{e}"));
                let why = kept(judge(&home, &Gone, &cook, no_work(), &fixed_now));
                assert!(
                    why.starts_with(&format!("its {what} could not be read: ")),
                    "{why}"
                );
            }
        }
    }

    #[test]
    fn a_turn_file_caught_empty_keeps_a_cook() {
        // The stop hook empties the file before it writes the turn.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        record_text(&home, &cook, "turn.json", "", 1);
        assert_eq!(
            kept(judge(&home, &Gone, &cook, no_work(), &fixed_now)),
            unreadable_line("turn file")
        );
    }

    #[test]
    fn an_old_broken_line_hides_no_open_question() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut cook) = done_cook(tmp.path(), now_secs() - 1_200);
        kitchn_core::ask(
            &home,
            &mut cook,
            kitchn_core::Asking::text("Which shop?"),
            &at_now(),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        record_text(&home, &cook, "questions.jsonl", "{torn", 3_600);
        assert_eq!(
            kept(judge(&home, &Gone, &cook, no_work(), &fixed_now)),
            "it asked you something"
        );
    }

    #[test]
    fn an_old_run_without_a_readable_time_hides_no_work_before_it() {
        for (done, why) in [
            (false, "its pane was active after its last report"),
            (true, "its pane ran a command after it was marked done"),
        ] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (home, cook) = quiet_cook(tmp.path(), done);
            let ran =
                |at: &str| serde_json::json!({"event": "end", "id": "t1", "at": at}).to_string();
            // After its report, an hour ago, and its done mark, 20 minutes ago.
            let work = ran(&kitchn_core::utc_from_unix(now_secs() - 900));
            record_text(&home, &cook, "runs.jsonl", &work, 900);
            record_text(&home, &cook, "runs.jsonl", &ran("noon"), 600);
            assert_eq!(kept(judge(&home, &Gone, &cook, no_work(), &fixed_now)), why);
        }
    }

    #[test]
    fn a_review_whose_run_log_or_turn_cannot_be_read_stays() {
        for (file, what) in [("runs.jsonl", "run log"), ("turn.json", "turn file")] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = Home::new(tmp.path());
            let review = finished_review(&home, None, "VERDICT: approve");
            let judged = || judge(&home, &Gone, &review, no_work(), &fixed_now);
            record_text(&home, &review, file, "{torn", 599);
            assert_eq!(kept(judged()), unreadable_line(what));
            record_text(&home, &review, file, "", 600);
            assert!(matches!(judged(), Ok(Verdict::Close(_))), "{file}");
        }
    }

    #[test]
    fn a_ping_merged_with_another_entry_still_counts() {
        let entry = |at: &str| {
            serde_json::to_string(&kitchn_core::Activity::new(
                at,
                kitchn_core::ActivityKind::Ping,
                "a ping",
            ))
            .unwrap_or_else(|e| unreachable!("{e}"))
        };
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        let ping = entry(&kitchn_core::utc_from_unix(now_secs() - 60));
        record_text(
            &home,
            &cook,
            "activity.jsonl",
            &format!("{ping}{ping}\n"),
            60,
        );
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("active 60 s ago"), "{why}");
        // An old merged line holds nothing back.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        let ping = entry(&kitchn_core::utc_from_unix(now_secs() - 3_000));
        record_text(
            &home,
            &cook,
            "activity.jsonl",
            &format!("{ping}{ping}\n"),
            0,
        );
        assert!(matches!(
            cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()),
            Ok(Verdict::Close("finished and quiet"))
        ));
    }

    /// `n` guard notes in `cook`'s feed, at `at`.
    fn guards(home: &Home, cook: &TaskMeta, at: &str, n: usize) {
        for _ in 0..n {
            kitchn_core::record_activity(
                home,
                &cook.id,
                &kitchn_core::Activity::new(at, kitchn_core::ActivityKind::Guard, "idle"),
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        }
    }

    #[test]
    fn fifty_guard_notes_do_not_hide_a_ping_after_the_mark() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let now = now_secs();
        let (home, cook) = done_cook(tmp.path(), now);
        ping_at(&home, &cook, &at_millis(now, 600));
        guards(&home, &cook, &at_millis(now, 700), 60);
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert_eq!(why, "its feed has news after it was marked done");
    }

    #[test]
    fn fifty_guard_notes_do_not_hide_a_recent_ping() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, cook) = closable_cook(tmp.path());
        let minute_ago = kitchn_core::utc_from_unix(now_secs().saturating_sub(60));
        ping_at(&home, &cook, &minute_ago);
        guards(&home, &cook, &at_now(), 60);
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert!(why.contains("active 60 s ago"), "{why}");
    }

    #[test]
    fn a_whole_second_record_in_the_marks_own_second_keeps() {
        // It may have come after the mark: it reads as its second's end.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let now = now_secs();
        let (home, cook) = done_cook(tmp.path(), now);
        ping_at(&home, &cook, &kitchn_core::utc_from_unix(now));
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert_eq!(why, "its feed has news after it was marked done");
    }

    #[test]
    fn a_turn_is_after_the_mark_to_the_millisecond_or_from_its_whole_second() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let now = now_secs();
        let (home, cook) = done_cook(tmp.path(), now);
        let turn_at = |at: &str| {
            let turn = serde_json::json!({"at": at, "message": "done"});
            fs::write(home.task_dir(&cook.id).join("turn.json"), turn.to_string())
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        let took_a_turn = "its agent took a turn after it was marked done";
        turn_at(&at_millis(now, 499));
        assert!(closes(cook_verdict(
            &home,
            &Gone,
            &cook,
            no_work(),
            fixed_now()
        )));
        turn_at(&at_millis(now, 800));
        assert_eq!(
            kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now())),
            took_a_turn
        );
        turn_at(&kitchn_core::utc_from_unix(now - 1));
        assert!(closes(cook_verdict(
            &home,
            &Gone,
            &cook,
            no_work(),
            fixed_now()
        )));
        turn_at(&kitchn_core::utc_from_unix(now));
        assert_eq!(
            kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now())),
            took_a_turn
        );
    }

    #[test]
    fn after_mark_reads_a_whole_second_as_its_end_and_refuses_a_bad_time() {
        let mark = 10_500_000_000;
        assert!(after_mark("1970-01-01T00:00:10Z", mark));
        assert!(after_mark("1970-01-01T00:00:10.501Z", mark));
        assert!(!after_mark("1970-01-01T00:00:10.500Z", mark));
        assert!(!after_mark("1970-01-01T00:00:09Z", mark));
        assert!(!after_mark("yesterday", mark));
    }

    #[test]
    fn a_done_cook_is_kept_for_a_report_or_an_order_after_the_mark() {
        // (d): the report's time to the nanosecond, and an order.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let now = now_secs();
        let (home, mut cook) = done_cook(tmp.path(), now);
        let report = output_path(&home, &cook);
        let set_written = |millis: u32| {
            let at = SystemTime::UNIX_EPOCH + Duration::new(now, millis * 1_000_000);
            fs::File::options()
                .write(true)
                .open(&report)
                .and_then(|f| f.set_modified(at))
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        set_written(499);
        assert!(closes(cook_verdict(
            &home,
            &Gone,
            &cook,
            no_work(),
            fixed_now()
        )));
        set_written(501);
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert_eq!(why, "its report was written after it was marked done");
        set_written(499);
        cook.extra
            .insert(kitchn_core::ORDER_AT.into(), at_millis(now, 600).into());
        let why = kept(cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()));
        assert_eq!(
            why,
            "it was told something or reopened after it was marked done"
        );
    }

    #[test]
    fn a_long_background_child_keeps_the_tab_even_when_marked_done() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (home, mut cook) = closable_cook(tmp.path());
        let script = |_: &TaskMeta| -> Result<Vec<crate::procs::Proc>> {
            Ok(vec![crate::procs::Proc {
                pid: 4242,
                ppid: 1,
                secs: 25_200,
                cpu: 0.0,
                mem_mib: 3,
                command: "/bin/bash ./backfill.sh".into(),
            }])
        };
        let why = kept(cook_verdict(&home, &Gone, &cook, &script, fixed_now()));
        assert!(why.contains("still runs bash (pid 4242)"), "{why}");
        cook.done = Some(kitchn_core::MarkedDone {
            at: at_now(),
            why: "finished".into(),
        });
        assert!(kept(cook_verdict(&home, &Gone, &cook, &script, fixed_now())).contains("pid 4242"));
        let unreadable =
            |_: &TaskMeta| -> Result<Vec<crate::procs::Proc>> { anyhow::bail!("ps failed") };
        let why = kept(cook_verdict(&home, &Gone, &cook, &unreadable, fixed_now()));
        assert!(why.contains("could not be read"), "{why}");
    }

    #[test]
    fn cook_without_report_head_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let cook = meta("r-i1", Role::Cook);
        finished(&home, &cook, "Outcome: done\n");
        assert!(matches!(
            cook_verdict(&home, &Gone, &cook, no_work(), fixed_now()),
            Ok(Verdict::Keep(_))
        ));
    }

    /// A Codex rollout of an interactive session `sid` in `cwd` whose first
    /// message is `message`, under `sessions`.
    fn codex_rollout(sessions: &Path, sid: &str, cwd: &Path, message: &str) {
        let day = sessions.join("2026/12/21");
        fs::create_dir_all(&day).unwrap_or_else(|e| unreachable!("{e}"));
        let meta = serde_json::json!({"type": "session_meta",
            "payload": {"id": sid, "cwd": cwd, "source": "cli"}});
        let item = serde_json::json!({"type": "event_msg",
            "payload": {"type": "item_completed", "item": {"type": "UserMessage",
                "content": [{"type": "text", "text": message}]}}});
        fs::write(
            day.join(format!("rollout-2026-12-21T00-00-00-{sid}.jsonl")),
            format!("{meta}\n{item}\n"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_reopened_codex_resumes_its_own_session_by_id() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let (wt, sessions) = (tmp.path().join("wt"), tmp.path().join("sessions"));
        let id = kitchn_core::TaskId::new("r-c1").unwrap_or_else(|e| unreachable!("{e}"));
        let ours = "01a288c0-9a5f-7230-a261-ac4276efc766";
        let other = "01a288c0-9e0e-7512-a4ab-b4dc368cb8f7";
        // No brief yet: kitchn cannot name it.
        assert_eq!(codex_cook_session(&home, &id, &wt, &sessions), None);
        fs::create_dir_all(home.task_dir(&id)).unwrap_or_else(|e| unreachable!("{e}"));
        let brief = "# Cook brief: r-c1 #4\n\nbody\n";
        fs::write(home.task_dir(&id).join("brief.md"), brief)
            .unwrap_or_else(|e| unreachable!("{e}"));
        codex_rollout(&sessions, ours, &wt, brief);
        codex_rollout(&sessions, other, &wt, "# Inspection of r-c1");
        assert_eq!(
            codex_cook_session(&home, &id, &wt, &sessions).as_deref(),
            Some(ours)
        );
        // Elsewhere, or with two sessions holding the brief, it is not known.
        assert_eq!(codex_cook_session(&home, &id, tmp.path(), &sessions), None);
        codex_rollout(
            &sessions,
            "01a288c0-0000-7000-8000-000000000003",
            &wt,
            brief,
        );
        assert_eq!(codex_cook_session(&home, &id, &wt, &sessions), None);
        // A session it names gives the reopened Codex a resume plan.
        let args = vec!["resume".to_owned(), ours.to_owned()];
        let plan = crate::resume::Plan::of(Agent::Codex, "/b/codex", &args, None, 0);
        assert!(plan.is_some());
    }

    #[test]
    fn a_reopened_cook_is_no_longer_marked_done() {
        let mut m = meta("r-c1", Role::Cook);
        m.done = Some(kitchn_core::MarkedDone {
            at: "2026-12-18T00:00:00Z".into(),
            why: "finished".into(),
        });
        m.extra
            .insert("closed_at".into(), "2026-12-18T00:00:01Z".into());
        m.extra.insert(
            crate::dishwash::CHECKOUT.into(),
            serde_json::json!({"gitDir": "/x", "branch": null, "head": "0"}),
        );
        let block = kitchn_core::BlockId::new("block:7").unwrap_or_else(|e| unreachable!("{e}"));
        reopened(&mut m, "window:7".into(), block.clone());
        let back = m;
        assert!(back.done.is_none());
        assert!(back.extra_str("closed_at").is_none());
        assert!(
            !back.extra.contains_key(crate::dishwash::CHECKOUT),
            "the release-only checkout proof goes"
        );
        assert_eq!(back.block, Some(block));
        assert_eq!(back.window.as_deref(), Some("window:7"));
        // A worker in that pane reporting `working` is working, not done.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let working = Working;
        assert_eq!(
            kitchn_core::observe(&home, &back, &working).ok(),
            Some(TaskState::Working)
        );
    }

    struct Working;
    impl Rex for Working {
        fn program_status(
            &self,
            _: &kitchn_core::BlockId,
        ) -> kitchn_core::Result<Option<ProgramStatus>> {
            Ok(Some(ProgramStatus {
                records: vec![kitchn_core::StatusRecord {
                    id: None,
                    state: "working".into(),
                    kind: None,
                    msg: None,
                }],
            }))
        }
        fn screen_tail(
            &self,
            _: &kitchn_core::BlockId,
            _: usize,
        ) -> kitchn_core::Result<Option<String>> {
            Ok(None)
        }
    }

    #[test]
    fn reopening_starts_from_the_record_read_under_the_lock() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let rex = crate::test_rex::script(
            tmp.path(),
            "  'block inspect -s block:live'*) exit 0 ;;\n  'block inspect'*) exit 3 ;;",
        );
        let before = meta("r-c1", Role::Cook);
        home.save(&before).unwrap_or_else(|e| unreachable!("{e}"));
        // Protected after reopen read the record, before it took the lock.
        let mut now = before.clone();
        now.extra
            .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        home.save(&now).unwrap_or_else(|e| unreachable!("{e}"));
        let Ok(Reopen::From(base_meta)) = base(&home, &rex, &before.id) else {
            unreachable!("the closed pane is reopened from the fresh record")
        };
        let mut saved = *base_meta;
        reopened(
            &mut saved,
            "window:2".into(),
            kitchn_core::BlockId::new("block:2").unwrap_or_else(|e| unreachable!("{e}")),
        );
        assert!(saved.extra_str("protected_at").is_some());
        // Another reopen won meanwhile: its live pane is brought forward.
        now.block =
            Some(kitchn_core::BlockId::new("block:live").unwrap_or_else(|e| unreachable!("{e}")));
        home.save(&now).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            matches!(base(&home, &rex, &before.id), Ok(Reopen::Focus(b)) if b.as_str() == "block:live")
        );
        // Released meanwhile: refused.
        now.released_at = Some("2026-12-18T00:00:01Z".into());
        home.save(&now).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(base(&home, &rex, &before.id).is_err());
    }
}
