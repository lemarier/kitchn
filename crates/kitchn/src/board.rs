//! `kitchn board`: the ticket rail. One header line (the project, its views
//! with their counts, the sous-chefs, usage, disk), then a list grouped into
//! what needs the owner, what works and what settled, beside the focused
//! item's detail: a question to answer in place, or a task's report,
//! inspection, branch, commits and activity. Issues, Questions, Memory and
//! Setup are views in the same frame. A status line holds the last message;
//! the key bar lists only the keys that act on what is focused.
//!
//! A background thread reads the tasks every few seconds ([`reader`]): the
//! task records first, shown at once, then each task's state from Rex and a
//! cook's facts from git, a few at a time, filled in as they come. A focused
//! task's detail is read off the UI thread too, so the screen never waits
//! on Rex or git.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use kitchn_core::{Home, RexCli, Role, TaskId, TaskMeta, TaskState, open_questions, output_path};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};

use crate::board_detail::Detail;
use crate::board_questions::{Action as InboxAction, Click, Inbox, QuestionRow};
use crate::board_status::BoardStatus;
use look::{Lane, Show};

mod brief;
mod demo;
mod jobs;
pub(crate) mod look;
mod rail;
mod reader;
mod sending;
#[cfg(test)]
mod snapshots;
mod system;
mod todo;

/// The board's title when it shows every project.
const ALL_PROJECTS: &str = "all projects";

/// The project a board shows: a checkout's folder name (`eu-fstp`), its
/// workspace's (see [`crate::workspace`]), or all. Read from the task's
/// record and what git already confirmed, never by asking git: the
/// reader confirms roots in the background ([`reader`]).
fn project_of(m: &TaskMeta) -> String {
    match Home::from_env() {
        Ok(home) => crate::workspace::project_on_record(&home, &m.root),
        Err(_) => m
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned(),
    }
}

/// Whether a task belongs on a board for `project` (`None`: every project).
fn on_board(project: Option<&str>, m: &TaskMeta) -> bool {
    project.is_none_or(|p| project_of(m) == p)
}

/// The projects kitchn knows: open tasks' checkouts, sous-chefs, and
/// projects that so far have only memory.
pub(crate) fn known_projects(home: &Home) -> Vec<String> {
    let mut names: Vec<String> = home
        .open_tasks()
        .map_or_default(|(open, _)| open.iter().map(project_of).collect());
    if let Ok(dirs) = fs::read_dir(home.root().join("sous")) {
        names.extend(
            dirs.filter_map(std::result::Result::ok)
                .filter_map(|d| d.file_name().to_str().map(str::to_owned)),
        );
    }
    if let Ok(dirs) = fs::read_dir(home.root().join("projects")) {
        names.extend(
            dirs.filter_map(std::result::Result::ok)
                .filter(|d| d.path().join("memory").is_dir())
                .filter_map(|d| d.file_name().to_str().map(str::to_owned)),
        );
    }
    names.sort();
    names.dedup();
    names
}

/// One row of the board.
#[derive(Debug, Clone)]
pub(crate) struct TaskRow {
    id: String,
    repo: String,
    what: String,
    agent: String,
    state: TaskState,
    /// A cook's latest inspection: `revise (2)`, or empty.
    inspection: String,
    detail: String,
    block: Option<String>,
    is_cook: bool,
    /// A cook's stage (cooking → … → PR), else its state.
    stage: String,
    stage_color: Color,
    /// A cook's stage, for the pipeline.
    step: Option<crate::board_detail::Stage>,
    /// What the work is: a cook's brief's title as written, else its
    /// branch's words ("coordinator board a proposal").
    title: String,
    /// What its brief says, when it has one.
    brief: Option<crate::briefs::Summary>,
    /// Its latest ping: (when, what, next).
    ping: Option<(String, String, Option<String>)>,
    /// When it was last heard from (ISO UTC).
    heard: Option<String>,
    /// Its report's outcome line, if any.
    outcome: Option<String>,
    /// A cook's branch.
    branch: Option<String>,
    /// Its pull request: a cook's, or the one an expediter reviews.
    pr: Option<u64>,
    /// A finished cook's work left for the owner: commits GitHub does not
    /// have (count), or no pull request yet. None when nothing waits.
    waiting: Option<Waiting>,
    /// What a finished cook's branch was found ready for.
    ready: Option<crate::ready::ReadyFor>,
    /// Where it stands by [`crate::planner::stand`], when that says.
    stand: Option<crate::planner::Stand>,
    /// Its record settles it: marked done, its pane closed, or released.
    settled: bool,
    /// What its record sets aside: parked, superseded, closed.
    aside: Option<crate::lane::Aside>,
    /// Why its open failure happened, as read from its agent's output.
    cause: Option<String>,
    /// Whether its state is Rex's answer or the one last settled.
    read: StateRead,
    /// Paused for load: when, and its place in the resume queue.
    paused: Option<String>,
}

/// Where a row's state comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateRead {
    /// Rex answered.
    Read,
    /// The state last settled, while Rex is asked.
    Reading,
    /// The state last settled: Rex has not answered within its limit.
    NoAnswer,
}

pub(crate) use crate::lane::Waiting;

/// A task's latest ping (when, what, next) and when it was last heard from.
type Ping = (String, String, Option<String>);
fn heard_from(home: &Home, id: &kitchn_core::TaskId) -> (Option<Ping>, Option<String>) {
    let recent = kitchn_core::recent_activity(home, id, 40);
    let ping = recent
        .iter()
        .rev()
        .find(|a| a.kind == kitchn_core::ActivityKind::Ping)
        .map(|a| (a.at.clone(), a.text.clone(), a.next.clone()));
    (ping, recent.last().map(|a| a.at.clone()))
}

/// A branch read as words: `david/coordinator-board-a-proposal` → `coordinator board a proposal`.
fn branch_title(branch: &str) -> String {
    branch
        .rsplit('/')
        .next()
        .unwrap_or(branch)
        .replace(['-', '_'], " ")
}

/// A repository's sous-chef.
#[derive(Debug, Clone)]
struct SousRow {
    name: String,
    /// Its agent identified running, down, or `None`: not known.
    alive: Option<bool>,
    /// Whether Rex was asked yet: until then `alive` says nothing.
    read: bool,
    /// Its pane, from its record.
    block: Option<kitchn_core::BlockId>,
    /// It last started fresh: its session could not be resumed.
    fresh: bool,
    /// How full its context is, when Claude reported it.
    context: Option<crate::refresh::SousContext>,
}

/// Everything on screen, read in one pass.
#[derive(Debug, Clone, Default)]
struct Snapshot {
    tasks: Vec<TaskRow>,
    questions: Vec<QuestionRow>,
    /// Answered questions, newest answer first.
    answered: Vec<QuestionRow>,
    sous: Vec<SousRow>,
    /// Whether a task with no row of its own works: a cook's inspection.
    folded_working: bool,
    /// The disk kitchn's home is on; `None` when it cannot be read.
    disk: Option<system::Disk>,
    /// The GitHub accounts kitchn makes no calls as for now, and why.
    github: Vec<String>,
    /// The watcher, when it runs.
    watcher: Option<crate::watch::Watcher>,
    /// The watcher's last events, newest first.
    events: Vec<String>,
    /// Claude's and Codex's remaining usage.
    usage: Vec<crate::usage::Reading>,
    /// Whether usage, disk and watcher were read yet.
    house_read: bool,
    /// Background jobs (`kitchn job`), running ones first; `None` until read.
    jobs: Option<Vec<crate::jobs::JobRow>>,
    /// The review queue's waiting entries, and why they wait.
    desk: Vec<String>,
    /// The to-dos (`kitchn todo`), open ones first.
    todos: Vec<crate::todo::TodoRow>,
    /// The watcher's newest reading of the machine, when fresh.
    load: Option<crate::load::Sample>,
    /// The load threshold, in percent per core (0: none).
    load_threshold: u16,
    /// What waits for room, as lines, oldest first.
    queue: Vec<String>,
    errors: Vec<String>,
    /// Which round of reads it comes from: the records were read again
    /// when it changes.
    round: u64,
}

/// The first line of `path` that starts with `key` (case ignored), without it.
pub(crate) fn field(path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    text.lines().find_map(|l| {
        let head = l.get(..key.len())?;
        head.eq_ignore_ascii_case(key)
            .then(|| l.get(key.len()..).unwrap_or_default().trim().to_owned())
    })
}

/// What the cook's report at `path` says its work came to.
fn outcome(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    kitchn_core::outcome_said(&text).map(str::to_owned)
}

/// What a task is, as people say it: `cook #41`, `PR #118`; a cook
/// written as text (no issue) by its title, never `cook #?`.
fn what(m: &TaskMeta) -> String {
    match m.role {
        Role::Cook if m.extra.contains_key(crate::adopt::ADOPTED) => format!(
            "cook PR #{}",
            m.pr.map_or_else(|| "?".into(), |n| n.to_string())
        ),
        Role::Cook => m.issue.map_or_else(
            || {
                format!(
                    "cook · {}",
                    m.branch
                        .as_deref()
                        .map_or_else(|| m.id.to_string(), branch_title)
                )
            },
            |n| format!("cook #{n}"),
        ),
        Role::Expediter => format!("PR #{}", m.pr.map_or_else(|| "?".into(), |n| n.to_string())),
        Role::Inspector => "inspection".into(),
        Role::Gardener => "plan".into(),
        Role::Commis => "research".into(),
        Role::Drafter => "issue draft".into(),
    }
}

fn detail(home: &Home, m: &TaskMeta) -> String {
    let out = output_path(home, m);
    let d = match m.role {
        Role::Cook => outcome(&out),
        Role::Inspector => field(&out, "Verdict:").map(|v| {
            format!(
                "{v} · of {}",
                m.subject.as_ref().map_or("?", |s| s.as_str())
            )
        }),
        Role::Expediter => {
            let notes = crate::desk::note(m, crate::util::now_secs());
            let verdict = field(&out, "Verdict:");
            if notes.is_empty() {
                verdict
            } else {
                Some(
                    verdict
                        .into_iter()
                        .chain(notes)
                        .collect::<Vec<_>>()
                        .join(" · "),
                )
            }
        }
        Role::Gardener => m.extra_str("goal"),
        Role::Commis => m.extra_str("question"),
        Role::Drafter => m.extra_str("title"),
    };
    let base = d.unwrap_or_default();
    let base = match m.role {
        Role::Cook => [Some(base), crate::review::note(home, m)]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
        Role::Expediter | Role::Inspector | Role::Gardener | Role::Commis | Role::Drafter => base,
    };
    match (&m.branch, m.role) {
        (Some(b), Role::Cook) if base.is_empty() => b.clone(),
        (Some(b), Role::Cook) => format!("{base} · {b}"),
        _ => base,
    }
}

/// `detail` with the task's priority and slowdown marks before it.
fn with_marks(detail: String, m: &TaskMeta) -> String {
    let marks = crate::load::marks(m);
    if marks.is_empty() {
        return detail;
    }
    let marks = marks.join(" · ");
    if detail.is_empty() {
        marks
    } else {
        format!("{marks} · {detail}")
    }
}

/// The sous-chefs shown, from their records: whether each pane answers
/// is a slow read ([`reader`]).
fn sous(home: &Home, project: Option<&str>) -> Vec<SousRow> {
    let Ok(dirs) = fs::read_dir(home.root().join("sous")) else {
        return Vec::new();
    };
    let mut rows: Vec<SousRow> = dirs
        .filter_map(std::result::Result::ok)
        .filter_map(|d| {
            let text = fs::read_to_string(d.path().join("meta.json")).ok()?;
            let v: serde_json::Value = serde_json::from_str(&text).ok()?;
            let name = v.get("name")?.as_str()?.to_owned();
            let block = v
                .get("block")
                .and_then(|b| b.as_str())
                .and_then(|b| kitchn_core::BlockId::new(b).ok());
            let off = d.path().join("off").exists();
            let fresh = v.get("fresh_start").is_some_and(|f| !f.is_null());
            let context = crate::refresh::load_context(&crate::sous::Sous::new(home, &name));
            (!off && project.is_none_or(|p| p == name)).then_some(SousRow {
                name,
                alive: None,
                read: false,
                block,
                fresh,
                context,
            })
        })
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
}

/// The sous-chefs' own open questions to the owner.
fn sous_questions(home: &Home, sous: &[SousRow]) -> Vec<QuestionRow> {
    sous.iter()
        .filter_map(|s| Some((s, crate::sous::task_id(&s.name).ok()?)))
        .flat_map(|(s, id)| {
            kitchn_core::questions(home, &id)
                .into_iter()
                .filter(kitchn_core::Question::is_open)
                .map(|q| QuestionRow {
                    to_owner: true,
                    ..QuestionRow::new(&q, format!("sous-chef · {}", s.name))
                })
        })
        .collect()
}

/// The open stuck-task questions ([`crate::incident`]) of sous-chefs not
/// shown (turned off): the owner still answers them, whether the
/// sous-chef runs or not.
fn stuck_questions_of_off_sous(
    home: &Home,
    project: Option<&str>,
    shown: &[SousRow],
) -> Vec<QuestionRow> {
    let Ok(dirs) = fs::read_dir(home.root().join("sous")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = dirs
        .filter_map(std::result::Result::ok)
        .filter_map(|d| d.file_name().to_str().map(str::to_owned))
        .filter(|n| project.is_none_or(|p| p == n) && !shown.iter().any(|s| s.name == *n))
        .collect();
    names.sort();
    names
        .into_iter()
        .filter_map(|n| Some((crate::sous::task_id(&n).ok()?, n)))
        .flat_map(|(id, name)| {
            kitchn_core::questions(home, &id)
                .into_iter()
                .filter(|q| q.is_open() && q.incident.is_some())
                .map(move |q| QuestionRow {
                    to_owner: true,
                    ..QuestionRow::new(&q, format!("sous-chef · {name} (off)"))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Whether `q` is about a push or a pull request. Older questions without
/// an action count when they say "push".
fn asks_to_push(q: &QuestionRow) -> bool {
    use kitchn_core::AskAction;
    match q.action {
        Some(AskAction::Push | AskAction::Pr) => true,
        None => q.text.to_lowercase().contains("push"),
        Some(_) => false,
    }
}

/// For a question about a push or a pull request: what it would send, read
/// from git.
fn push_preview(q: &QuestionRow, open: &[TaskMeta]) -> Option<crate::push::PushPreview> {
    if !asks_to_push(q) {
        return None;
    }
    let mine = asked_in(q, open);
    let cook = crate::push::subject(q.about.as_deref(), &mine)?;
    crate::push::preview(cook, what(cook))
}

/// The tasks of the project whose sous-chef or cook asked `q`: a question
/// names only its own project's tasks.
fn asked_in(q: &QuestionRow, open: &[TaskMeta]) -> Vec<TaskMeta> {
    let asker = open
        .iter()
        .find(|m| m.id.as_str() == q.task)
        .map(project_of);
    let mine = |m: &TaskMeta| match &asker {
        Some(p) => project_of(m) == *p,
        // A sous-chef: its id comes from its project's name.
        None => crate::sous::task_id(&project_of(m)).is_ok_and(|id| id.as_str() == q.task),
    };
    open.iter().filter(|m| mine(m)).cloned().collect()
}

/// The answered questions of the tasks on the board and of the sous-chefs,
/// newest answer first; the last 200.
fn answered_questions(home: &Home, open: &[TaskMeta], sous: &[SousRow]) -> Vec<QuestionRow> {
    let askers = open
        .iter()
        .map(|m| (m.id.clone(), what(m)))
        .chain(sous.iter().filter_map(|s| {
            Some((
                crate::sous::task_id(&s.name).ok()?,
                format!("sous-chef · {}", s.name),
            ))
        }));
    let mut answered: Vec<QuestionRow> = askers
        .flat_map(|(id, who)| {
            kitchn_core::questions(home, &id)
                .into_iter()
                .filter(|q| !q.is_open())
                .map(move |q| QuestionRow::new(&q, who.clone()))
        })
        .collect();
    answered.sort_by(|a, b| {
        b.answer
            .as_ref()
            .map(|x| &x.at)
            .cmp(&a.answer.as_ref().map(|x| &x.at))
    });
    answered.truncate(200);
    for row in &mut answered {
        if let Some(answer) = &mut row.answer {
            answer.waits = answer_waits(home, &row.task, row.n, sous);
        }
    }
    answered
}

/// Why the answer to `task`'s question `n` is not typed yet, as the board
/// says it; a queue that cannot be read says that instead.
fn answer_waits(home: &Home, task: &str, n: u32, sous: &[SousRow]) -> Option<String> {
    let id = TaskId::new(task).ok()?;
    let chef = sous
        .iter()
        .find(|s| crate::sous::task_id(&s.name).is_ok_and(|t| t == id));
    let waits = match chef {
        Some(s) => crate::outbox::Key::answer(&id, &[n])
            .and_then(|key| crate::outbox::waits_for(&crate::sous::Sous::new(home, &s.name), &key)),
        None => crate::orders::answer_waits(home, &id, n),
    };
    match waits {
        Ok(waits) => waits.map(crate::ask::waiting_line),
        Err(e) => Some(format!(
            "{}: {}",
            crate::ask::WAITING,
            crate::human::short(&e)
        )),
    }
}

/// A worker's open question as the board shows it: an approval request
/// (see [`crate::approval`]) waits on the owner, any other on the
/// sous-chef.
fn worker_row(home: &Home, q: &kitchn_core::Question, who: String) -> QuestionRow {
    let mut row = QuestionRow::new(q, who);
    // Unreadable, it may be an approval: shown as the owner's.
    row.to_owner = crate::approval::open_question(home, &q.task).map_or(true, |n| n == Some(q.n));
    row
}

/// The open questions on the board, oldest first: the workers', the
/// sous-chefs', and stuck tasks' whose sous-chef is off. What a push
/// question would send is a slow read ([`reader`]).
fn board_questions(
    home: &Home,
    project: Option<&str>,
    open: &[TaskMeta],
    sous: &[SousRow],
) -> Vec<QuestionRow> {
    let mut questions: Vec<QuestionRow> = open_questions(home, open)
        .into_iter()
        .map(|q| {
            let who = open
                .iter()
                .find(|m| m.id == q.task)
                .map_or_else(|| q.task.to_string(), what);
            worker_row(home, &q, who)
        })
        .collect();
    questions.extend(sous_questions(home, sous));
    questions.extend(stuck_questions_of_off_sous(home, project, sous));
    questions.sort_by(|a, b| a.asked_at.cmp(&b.asked_at));
    questions
}

/// What the board reads from files alone, at once: the open tasks on the
/// board with their rows as their records give them, the questions and the
/// sous-chefs.
#[derive(Debug, Default)]
struct Records {
    /// Each open task on the board, with its row before Rex and git answer.
    tasks: Vec<(TaskMeta, TaskRow)>,
    /// When the watcher first saw each task's settled state, by task id: a
    /// look read before that is out of date.
    settled_at: std::collections::HashMap<String, String>,
    /// The open tasks' roots (every project's) whose main checkout git has
    /// not confirmed yet: a task is placed by its record until it does.
    unconfirmed: Vec<PathBuf>,
    questions: Vec<QuestionRow>,
    answered: Vec<QuestionRow>,
    sous: Vec<SousRow>,
    /// The owner's to-dos, read from their file.
    todos: Vec<crate::todo::TodoRow>,
    events: Vec<String>,
    /// The review queue's waiting entries, and why they wait.
    desk: Vec<String>,
    errors: Vec<String>,
    /// The watcher's newest reading of the machine, when fresh.
    load: Option<crate::load::Sample>,
    /// The load threshold, in percent per core (0: none).
    load_threshold: u16,
    /// What waits for room, as lines, oldest first.
    queue: Vec<String>,
    /// Counts the reads of the records.
    round: u64,
}

/// Reads the records of the board for `project` (`None`: every project).
fn read_records(home: &Home, project: Option<&str>) -> Records {
    let mut records = Records {
        sous: sous(home, project),
        events: crate::watch::recent_events(home, system::EVENTS),
        load: crate::load::History::read(home)
            .latest(crate::util::now_secs())
            .copied(),
        load_threshold: kitchn_core::Config::load(home)
            .map_or_default(|c| c.load_threshold_percent),
        queue: crate::queue::lines(&crate::queue::all(home), crate::util::now_secs()),
        ..Records::default()
    };
    match crate::desk::queue::load(home) {
        Ok(q) => records.desk = crate::desk::queue::lines(&q, crate::util::now_secs()),
        Err(e) => records.errors.push(format!("{e:#}")),
    }
    let (todos, todo_errors) = crate::todo::rows(home, project);
    records.todos = todos;
    records.errors.extend(todo_errors);
    match home.open_tasks() {
        Ok((open, bad)) => {
            records.errors.extend(bad.iter().map(ToString::to_string));
            let mut roots: Vec<PathBuf> = open
                .iter()
                .filter(|m| !crate::workspace::checkout_confirmed(&m.root))
                .map(|m| m.root.clone())
                .collect();
            roots.sort();
            roots.dedup();
            records.unconfirmed = roots;
            // The resume order is the house's, every project's.
            let paused: std::collections::HashMap<String, String> = open
                .iter()
                .filter_map(|m| Some((m.id.to_string(), crate::pause::mark(&open, m)?)))
                .collect();
            let open: Vec<TaskMeta> = open.into_iter().filter(|m| on_board(project, m)).collect();
            records.questions = board_questions(home, project, &open, &records.sous);
            records.answered = answered_questions(home, &open, &records.sous);
            records.tasks = open
                .into_iter()
                .map(|m| {
                    let settled = crate::status::settled_at(home, &m.id);
                    let row = TaskRow {
                        paused: paused.get(m.id.as_str()).cloned(),
                        ..base_row(home, &m, settled.as_ref().map(|(s, _)| s.clone()))
                    };
                    if let Some((_, at)) = settled {
                        records.settled_at.insert(m.id.to_string(), at);
                    }
                    (m, row)
                })
                .collect();
        }
        Err(e) => records.errors.push(e.to_string()),
    }
    records
}

/// Task `m`'s row as its records give it: its state the one the watcher
/// last `settled` (starting when none), marked as being read.
fn base_row(home: &Home, m: &TaskMeta, settled: Option<TaskState>) -> TaskRow {
    let state = settled.unwrap_or(TaskState::Starting);
    let (ping, heard) = heard_from(home, &m.id);
    let brief = crate::briefs::task_summary(home, &m.id);
    TaskRow {
        aside: crate::lane::aside(m),
        cause: crate::incident::shown_cause(m),
        waiting: None,
        ready: None,
        stand: None,
        settled: crate::lane::record_settles(m),
        branch: m.branch.clone(),
        pr: m.pr,
        step: None,
        // An adopted pull request keeps its own title; a cook is titled by
        // its brief; other briefs are kitchn's own words about the task.
        title: crate::adopt::board_title(m)
            .or_else(|| {
                brief
                    .as_ref()
                    .and_then(crate::briefs::Summary::title)
                    .filter(|_| m.role == Role::Cook)
                    .map(str::to_owned)
            })
            .or_else(|| m.branch.as_deref().map(branch_title))
            .unwrap_or_default(),
        brief,
        ping,
        heard,
        outcome: (m.role == Role::Cook)
            .then(|| outcome(&output_path(home, m)))
            .flatten(),
        stage: READING.into(),
        stage_color: crate::palette::TEXT,
        id: m.id.to_string(),
        repo: m.repo.rsplit('/').next().unwrap_or(&m.repo).to_owned(),
        what: what(m),
        agent: m.agent.to_string(),
        inspection: String::new(),
        detail: with_marks(detail(home, m), m),
        block: m.block.as_ref().map(|b| b.as_str().to_owned()),
        is_cook: m.role == Role::Cook,
        state,
        read: StateRead::Reading,
        paused: None,
    }
}

/// What a row shows in place of what is still being read.
const READING: &str = "…";

/// `row` with what Rex and git said of task `m`.
fn with_look(m: &TaskMeta, mut row: TaskRow, look: &reader::Look) -> TaskRow {
    row.state = look.state.clone();
    if let Some(f) = &look.facts {
        row.inspection.clone_from(&f.inspection);
        row.step = Some(f.step);
        row.waiting = f.waiting;
    }
    // The record may settle it, or set it aside, since the look.
    row.stand = look
        .stand
        .clone()
        .filter(|_| row.aside.is_none() && !row.settled);
    row.ready = look::place(&row).lane.still_ready(look.ready);
    let (stage, stage_color) = match (&look.facts, &row.stand) {
        (_, Some(stand)) => (stand.to_string(), look::stand_mark(stand).1),
        (Some(f), None) => {
            let round = m
                .extra_str("fix_round")
                .and_then(|r| r.parse().ok())
                .unwrap_or(0);
            let waits = (f.waiting == Some(Waiting::Job))
                .then(|| crate::ready::waits(m))
                .flatten();
            let blocked = f.waiting == Some(Waiting::Blocked)
                && f.step != crate::board_detail::Stage::Inspecting;
            match (waits, row.ready) {
                (Some(pending), _) => (pending.to_string(), crate::palette::BUSY),
                (None, _) if blocked => ("blocked".into(), crate::palette::WARN),
                (None, Some(ready)) => (ready.to_string(), crate::palette::GOOD),
                (None, None) => (f.step.label(round, m.pr), f.step.color()),
            }
        }
        (None, None) => (
            look.state.to_string(),
            state_style(&look.state).fg.unwrap_or(crate::palette::TEXT),
        ),
    };
    row.stage = stage;
    row.stage_color = stage_color;
    row.read = StateRead::Read;
    row
}

/// The board from its records and what the slow reads found so far.
fn assemble(records: &Records, found: &reader::Found) -> Snapshot {
    let cooks: Vec<&kitchn_core::TaskId> = records
        .tasks
        .iter()
        .filter(|(m, _)| m.role == Role::Cook)
        .map(|(m, _)| &m.id)
        .collect();
    // A cook's inspections show in its row.
    let folded = |m: &TaskMeta| {
        m.role == Role::Inspector && m.subject.as_ref().is_some_and(|s| cooks.contains(&s))
    };
    // A look older than the state the watcher settled since is not shown.
    let look = |m: &TaskMeta| {
        let id = m.id.as_str();
        found
            .looks
            .get(id)
            .filter(|l| records.settled_at.get(id).is_none_or(|at| *at <= l.read_at))
    };
    let mut snap = Snapshot {
        load: records.load,
        load_threshold: records.load_threshold,
        queue: records.queue.clone(),
        events: records.events.clone(),
        desk: records.desk.clone(),
        errors: records.errors.clone(),
        round: records.round,
        answered: records.answered.clone(),
        todos: records.todos.clone(),
        questions: records
            .questions
            .iter()
            .map(|q| QuestionRow {
                push: found.pushes.get(&(q.task.clone(), q.n)).cloned().flatten(),
                ..q.clone()
            })
            .collect(),
        sous: records
            .sous
            .iter()
            .map(|s| SousRow {
                alive: found.alive.get(&s.name).copied().flatten(),
                read: found.alive.contains_key(&s.name),
                ..s.clone()
            })
            .collect(),
        folded_working: records
            .tasks
            .iter()
            .filter(|(m, _)| folded(m))
            .any(|(m, _)| look(m).is_some_and(|l| l.state.is_live())),
        ..Snapshot::default()
    };
    for (m, row) in records.tasks.iter().filter(|(m, _)| !folded(m)) {
        let row = match look(m) {
            Some(l) => {
                snap.errors.extend(l.error.clone());
                with_look(m, row.clone(), l)
            }
            None if found.overdue.contains(m.id.as_str())
                || found.unanswered.contains(m.id.as_str()) =>
            {
                TaskRow {
                    read: StateRead::NoAnswer,
                    ..row.clone()
                }
            }
            None => row.clone(),
        };
        snap.tasks.push(row);
    }
    if let Some((jobs, errors)) = &found.jobs {
        snap.jobs = Some(jobs.clone());
        snap.errors.extend(errors.iter().cloned());
    }
    if let Some(house) = &found.house {
        snap.usage.clone_from(&house.usage);
        snap.disk = house.disk;
        snap.github.clone_from(&house.github);
        snap.watcher.clone_from(&house.watcher);
        snap.house_read = true;
    }
    sort_tasks(&mut snap.tasks);
    snap
}

/// The whole board read at once, every slow read waited for.
#[cfg(test)]
fn snapshot(home: &Home, rex: &RexCli, project: Option<&str>) -> Snapshot {
    let records = read_records(home, project);
    let open: Vec<TaskMeta> = records.tasks.iter().map(|(m, _)| m.clone()).collect();
    let found = reader::Found {
        looks: open
            .iter()
            .filter_map(|m| Some((m.id.to_string(), reader::Look::read(home, rex, &open, m)?)))
            .collect(),
        pushes: records
            .questions
            .iter()
            .map(|q| ((q.task.clone(), q.n), push_preview(q, &open)))
            .collect(),
        alive: records
            .sous
            .iter()
            .map(|s| {
                let alive = crate::board_keep::agent(rex, home, &s.name, s.block.as_ref()).alive();
                (s.name.clone(), alive)
            })
            .collect(),
        jobs: Some(crate::jobs::rows(home, project)),
        house: Some(reader::House::read(home)),
        overdue: std::collections::HashSet::new(),
        unanswered: std::collections::HashSet::new(),
    };
    assemble(&records, &found)
}

/// The board of every project read from `home`: each listed task's id and
/// lane, and the Tasks view's count.
#[cfg(test)]
pub(crate) fn lanes(home: &Home, rex: &RexCli) -> (Vec<(String, Lane)>, usize) {
    let snap = snapshot(home, rex, None);
    let lanes = snap
        .tasks
        .iter()
        .map(|r| (r.id.clone(), look::place(r).lane))
        .collect();
    (lanes, snap.open_count())
}

/// Cooks first, needing attention first, then by repository and task.
fn sort_tasks(tasks: &mut [TaskRow]) {
    tasks.sort_by_key(|r| {
        let rank = match r.state {
            TaskState::Blocked(_) => 0,
            TaskState::Failed => 1,
            TaskState::Done => 2,
            TaskState::Working | TaskState::Starting => 3,
        };
        (!r.is_cook, rank, r.repo.clone(), r.what.clone())
    });
}

/// One thing on the list: a task, or a sous-chef's question to the owner.
#[derive(Debug, Clone, Copy)]
enum Item<'a> {
    Task(&'a TaskRow),
    Question(&'a QuestionRow),
}

/// What names an item whatever the list shows: a task by its id, a
/// question by its asker and number.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ItemId {
    Task(String),
    Question { task: String, n: u32 },
}

impl Item<'_> {
    fn id(&self) -> ItemId {
        match self {
            Self::Task(r) => ItemId::Task(r.id.clone()),
            Self::Question(q) => ItemId::Question {
                task: q.task.clone(),
                n: q.n,
            },
        }
    }

    /// Whether the search `q` (lowercase, trimmed) finds it: any word of
    /// a task's fields or a question's asker and text, any case.
    fn matches(&self, q: &str) -> bool {
        if q.is_empty() {
            return true;
        }
        let has = |f: &str| f.to_lowercase().contains(q);
        match self {
            Self::Task(r) => {
                [&r.id, &r.what, &r.detail, &r.agent, &r.inspection, &r.title]
                    .iter()
                    .any(|f| has(f))
                    || r.state.to_string().contains(q)
            }
            Self::Question(x) => has(&x.who) || has(&x.text) || has(&x.task),
        }
    }
}

impl Snapshot {
    /// The sous-chefs' open questions to the owner.
    fn owner_questions(&self) -> impl Iterator<Item = &QuestionRow> {
        self.questions.iter().filter(|q| q.to_owner)
    }

    /// Takes the questions `inbox` answered off the open ones.
    fn hide_sent(&mut self, inbox: &Inbox) {
        inbox.hide_sent(&mut self.questions);
    }

    /// The tasks in `lane`: each task's own state decides; no question,
    /// open or answered, moves or hides a task.
    fn in_lane(&self, lane: Lane) -> impl Iterator<Item = &TaskRow> {
        self.tasks
            .iter()
            .filter(move |r| look::place(r).lane == lane)
    }

    /// How many tasks are open: every task but the settled ones.
    fn open_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|r| !look::place(r).lane.hidden())
            .count()
    }

    /// How many items wait on the owner, whatever the list shows: each
    /// question to the owner and each task needing the owner.
    #[cfg(test)]
    fn needs_you(&self) -> usize {
        self.owner_questions().count() + self.in_lane(Lane::NeedsYou).count()
    }

    /// Each lane `show` keeps with its items that `query` finds, needs-you
    /// first; questions to the owner open the needs-you lane.
    fn lanes(&self, show: Show, query: &str) -> Vec<(Lane, Vec<Item<'_>>)> {
        let q = query.trim().to_lowercase();
        Lane::ALL
            .into_iter()
            .filter(|l| show.keeps(*l))
            .map(|lane| {
                let questions = self
                    .owner_questions()
                    .filter(|_| lane == Lane::NeedsYou)
                    .map(Item::Question);
                let tasks = self.in_lane(lane).map(Item::Task);
                (
                    lane,
                    questions.chain(tasks).filter(|i| i.matches(&q)).collect(),
                )
            })
            // These lanes show only when they hold something.
            .filter(|(lane, items): &(Lane, Vec<Item<'_>>)| {
                !matches!(*lane, Lane::Waiting | Lane::Parked | Lane::Paused) || !items.is_empty()
            })
            .collect()
    }

    /// The items the list shows, in order.
    fn items(&self, show: Show, query: &str) -> Vec<Item<'_>> {
        self.lanes(show, query)
            .into_iter()
            .flat_map(|(_, items)| items)
            .collect()
    }

    /// What the board reports to Rex for its pane's badge.
    fn status(&self) -> BoardStatus {
        let working = self.folded_working || self.in_lane(Lane::Working).next().is_some();
        BoardStatus::of(
            self.in_lane(Lane::NeedsYou).count(),
            self.owner_questions().count(),
            working,
        )
    }
}

fn state_style(s: &TaskState) -> Style {
    match s {
        TaskState::Working | TaskState::Starting => Style::new().fg(look::BUSY),
        TaskState::Done => Style::new().fg(look::GOOD),
        TaskState::Failed => Style::new().fg(look::BAD),
        TaskState::Blocked(_) => Style::new().fg(look::ASK).add_modifier(Modifier::BOLD),
    }
}

/// Which tab of the board is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Tasks,
    Issues,
    Questions,
    Todo,
    Jobs,
    Memory,
    Setup,
}

impl View {
    /// The views in the header's order.
    const ALL: [Self; 7] = [
        Self::Tasks,
        Self::Issues,
        Self::Questions,
        Self::Todo,
        Self::Jobs,
        Self::Memory,
        Self::Setup,
    ];

    /// Its name in the header.
    const fn name(self) -> &'static str {
        match self {
            Self::Tasks => "Tasks",
            Self::Issues => "Issues",
            Self::Questions => "Questions",
            Self::Todo => "To-do",
            Self::Jobs => "Jobs",
            Self::Memory => "Memory",
            Self::Setup => "Setup",
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::Tasks => Self::Issues,
            Self::Issues => Self::Questions,
            Self::Questions => Self::Todo,
            Self::Todo => Self::Jobs,
            Self::Jobs => Self::Memory,
            Self::Memory => Self::Setup,
            Self::Setup => Self::Tasks,
        }
    }

    const fn previous(self) -> Self {
        match self {
            Self::Tasks => Self::Setup,
            Self::Issues => Self::Tasks,
            Self::Questions => Self::Issues,
            Self::Todo => Self::Questions,
            Self::Jobs => Self::Todo,
            Self::Memory => Self::Jobs,
            Self::Setup => Self::Memory,
        }
    }
}

/// What the foot says until the asked-for snapshot comes.
const REFRESHING: &str = "refreshing…";

/// What `n` says on the all-projects board.
const NEEDS_PROJECT: &str = "open a project's board to start a cook: kitchn board <project>";

/// How long the focus rests on a task before its detail is read: moving
/// through the list reads only where it stops.
const DEBOUNCE: Duration = Duration::from_millis(150);

struct App {
    snap: Option<Snapshot>,
    at: Option<Instant>,
    /// The focused item of the Tasks list, by position.
    selected: usize,
    /// What the focused item is, so a refresh that reorders the list keeps
    /// the focus on it.
    focus: Option<ItemId>,
    inbox: Inbox,
    view: View,
    /// The last action's outcome, on the status line until the next key.
    message: String,
    /// The project shown, or "all projects".
    title: String,
    project: Option<String>,
    /// The lanes the Tasks list shows (`f`).
    show: Show,
    /// The search, and whether it is being typed.
    query: String,
    searching: bool,
    /// This board's project is a workspace: a new cook names its repository.
    workspace: bool,
    /// The new cook being typed (`n`), when the line is open.
    new_cook: Option<String>,
    /// A cook being started: its outcome, when it comes.
    cook_rx: Option<mpsc::Receiver<String>>,
    /// The Issues tab: `kitchn next`'s list for this project.
    issues: crate::board_issues::Issues,
    /// The To-do tab: what is selected, and a to-do being typed.
    todo: todo::TodoTab,
    /// The Memory tab: this project's context, memory files and proposals.
    memory: crate::board_memory::MemoryTab,
    /// The Setup tab's form, and the one being made (it asks gh for the
    /// accounts, which takes a moment, so it is made off the UI thread).
    setup: Option<crate::setup_tui::Form>,
    setup_rx: Option<mpsc::Receiver<crate::setup_tui::Form>>,
    /// Enter opened the focused task: its keys act, and on a narrow pane
    /// its detail takes the whole body.
    opened: bool,
    /// The focused task's detail, as read off the UI thread.
    panel: Panel,
    /// Where the last frame put the views and the list's items, for clicks.
    hits: std::cell::RefCell<Vec<(ratatui::layout::Rect, Hit)>>,
    /// The status last reported to Rex.
    reported: Option<BoardStatus>,
    /// The time zone usage resets show in.
    zone: crate::usage::Zone,
    /// A page shown over the current view: More or System.
    overlay: Overlay,
    /// The brief open on the Tasks view (`b`).
    brief: Option<brief::Brief>,
    /// The demo house this board draws, if it is the demo: then nothing is
    /// read from kitchn's home, nothing is written outside the demo's own
    /// folder, and actions only say what they would do.
    demo: Option<Rc<demo::Demo>>,
    /// Bounds the Rex and git children of the board's reads; closed, with
    /// them killed, when the board closes.
    scope: kitchn_core::child::Scope,
    /// The answers under way, sent off the UI thread.
    sending: sending::Sending,
    /// How an answer is sent: `kitchn answer` ([`send_answer`]).
    answerer: sending::Answerer,
    /// The outcomes of answers sent since the last key, all on the status
    /// line before the message ([`App::status_line`]): an outcome that comes
    /// later joins them, a key clears them.
    outcomes: Vec<std::result::Result<String, String>>,
}

/// A page over whichever view was showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overlay {
    /// None: the view shows.
    Shut,
    /// The phone's More page: the views its tab row leaves out, and System.
    More,
    /// The System view (`u`, or a tap on the header's usage).
    System,
}

/// A clickable thing on the board (the Questions view keeps its own).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    /// A view in the header.
    View(View),
    /// An item of the Tasks list, by position.
    Item(usize),
    /// An entry of the key bar: the key a tap presses.
    Key(KeyEvent),
    /// The header's usage or the More page's entry: opens the System view.
    System,
    /// The phone's More tab: opens the More page.
    More,
    /// The More page's way back.
    Back,
    /// The brief's taps: its row in the detail, its way back, a page.
    Brief(brief::Tap),
}

/// The focused task's detail: the one read last, the read under way, and
/// the read asked for (which starts once the focus rests).
#[derive(Default)]
struct Panel {
    shown: Option<Box<Detail>>,
    reading: Option<(String, mpsc::Receiver<std::result::Result<Detail, String>>)>,
    wanted: Option<Want>,
}

/// A detail read asked for.
struct Want {
    id: String,
    since: Instant,
    /// Ask the code host about its pull request first.
    pr: bool,
}

impl Panel {
    /// The detail of task `id`, if it is the one read.
    fn of(&self, id: &str) -> Option<&Detail> {
        self.shown.as_deref().filter(|d| d.meta.id.as_str() == id)
    }

    /// Whether task `id`'s detail is being read or waits to be.
    fn pending(&self, id: &str) -> bool {
        self.reading.as_ref().is_some_and(|(r, _)| r == id)
            || self.wanted.as_ref().is_some_and(|w| w.id == id)
    }

    /// Asks for task `id`'s detail: at once when `now`, else once the
    /// focus has rested.
    fn want(&mut self, id: &str, now: bool, pr: bool) {
        let since = if now {
            Instant::now()
                .checked_sub(DEBOUNCE)
                .unwrap_or_else(Instant::now)
        } else {
            Instant::now()
        };
        self.wanted = Some(Want {
            id: id.to_owned(),
            since,
            pr,
        });
    }

    /// Whether something is loading, to poll faster.
    const fn busy(&self) -> bool {
        self.reading.is_some() || self.wanted.is_some()
    }
}

/// Makes the Setup tab's form off the UI thread.
fn load_setup(project: Option<String>) -> mpsc::Receiver<crate::setup_tui::Form> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(setup_form(project.as_deref()));
    });
    rx
}

/// What a key asks of the event loop.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Continue,
    Quit,
    /// Open this memory file in `$EDITOR`, handing it the terminal.
    Edit(kitchn_core::MemoryFile),
}

impl App {
    fn new(project: Option<String>) -> Self {
        let workspace = project.as_deref().is_some_and(|p| {
            Home::from_env()
                .ok()
                .and_then(|h| crate::sous::Sous::new(&h, p).meta())
                .is_some_and(|m| m.repo.starts_with(crate::workspace::PREFIX))
        });
        let blank = Self::blank(project.as_deref());
        Self {
            workspace,
            memory: crate::board_memory::MemoryTab::new(project.as_deref()),
            // Ready before the Setup tab is first shown.
            setup_rx: Some(load_setup(project)),
            ..blank
        }
    }

    /// A board for `project` that has read nothing and started nothing.
    fn blank(project: Option<&str>) -> Self {
        Self {
            snap: None,
            at: None,
            selected: 0,
            focus: None,
            inbox: Inbox::default(),
            view: View::Tasks,
            message: String::new(),
            title: project.unwrap_or(ALL_PROJECTS).to_owned(),
            project: project.map(str::to_owned),
            show: Show::Active,
            query: String::new(),
            searching: false,
            workspace: false,
            new_cook: None,
            cook_rx: None,
            issues: crate::board_issues::Issues::default(),
            todo: todo::TodoTab::default(),
            memory: crate::board_memory::MemoryTab::default(),
            setup: None,
            setup_rx: None,
            opened: false,
            panel: Panel::default(),
            hits: std::cell::RefCell::default(),
            reported: None,
            zone: crate::usage::Zone::local(),
            overlay: Overlay::Shut,
            brief: None,
            demo: None,
            scope: kitchn_core::child::Scope::new(reader::CHILD_LIMIT),
            sending: sending::Sending::default(),
            answerer: std::sync::Arc::new(send_answer),
            outcomes: Vec::new(),
        }
    }

    /// The items the Tasks list shows.
    fn items(&self) -> Vec<Item<'_>> {
        self.snap
            .as_ref()
            .map_or_default(|s| s.items(self.show, &self.query))
    }

    /// The focused item.
    fn current(&self) -> Option<Item<'_>> {
        self.items().get(self.selected).copied()
    }

    /// The focused task, if a task is focused.
    fn current_task(&self) -> Option<&TaskRow> {
        match self.current()? {
            Item::Task(r) => Some(r),
            Item::Question(_) => None,
        }
    }

    /// The focused question, if a question is focused.
    fn current_question(&self) -> Option<&QuestionRow> {
        match self.current()? {
            Item::Question(q) => Some(q),
            Item::Task(_) => None,
        }
    }

    /// Focuses the item at `at` (kept on the list).
    fn select(&mut self, at: usize) {
        let items = self.items();
        let at = at.min(items.len().saturating_sub(1));
        let focus = items.get(at).map(Item::id);
        self.selected = at;
        self.focus = focus;
        self.settle_focus();
    }

    /// After the list changed: the focus stays on the same item where it
    /// still shows, else on the same row; a focused question is the one
    /// the answer picker works on, and a focused task's detail is asked for.
    fn settle_focus(&mut self) {
        let items = self.items();
        let at = self
            .focus
            .as_ref()
            .and_then(|f| items.iter().position(|i| i.id() == *f))
            .unwrap_or(self.selected)
            .min(items.len().saturating_sub(1));
        let focus = items.get(at).map(Item::id);
        drop(items);
        self.selected = at;
        self.focus.clone_from(&focus);
        match focus {
            // The answer picker follows the list only on the Tasks view:
            // the Questions view moves it itself.
            Some(ItemId::Question { task, n }) if self.view == View::Tasks => {
                self.point_inbox_at(&task, n);
            }
            Some(ItemId::Question { .. }) | None => {}
            Some(ItemId::Task(id)) => {
                if self.panel.of(&id).is_none() && !self.panel.pending(&id) {
                    self.panel.want(&id, false, false);
                }
            }
        }
        if self.current_task().is_none() {
            self.opened = false;
        }
    }

    /// Makes question `n` of `task` the one the answer picker works on,
    /// unless it already is (so its cursor stays where it was).
    fn point_inbox_at(&mut self, task: &str, n: u32) {
        let Some(snap) = &self.snap else { return };
        let open = &snap.questions;
        let on = !self.inbox.history
            && self
                .inbox
                .current(open)
                .is_some_and(|q| q.task == task && q.n == n);
        if on {
            return;
        }
        if let Some(i) = open.iter().position(|q| q.task == task && q.n == n) {
            self.inbox.history = false;
            self.inbox.select(i, open);
        }
    }

    /// Where the owner is, for the key bar: what the one table of keys
    /// offers here.
    fn mode(&self) -> crate::board_keys::Mode {
        use crate::board_keys::{Focus, Mode};
        if self.new_cook.is_some() {
            return Mode::NewCook;
        }
        if self.searching {
            return Mode::Search;
        }
        match self.overlay {
            Overlay::More => return Mode::More,
            Overlay::System => return Mode::System,
            Overlay::Shut => {}
        }
        let confirming = self.inbox.confirming().is_some();
        match self.view {
            View::Tasks if self.brief.is_some() => Mode::Brief {
                scrolls: self.brief.as_ref().is_some_and(brief::Brief::scrolls),
            },
            View::Tasks | View::Questions if confirming => Mode::ConfirmAnswer,
            View::Tasks if self.opened => {
                let r = self.current_task();
                Mode::Detail {
                    terminal: r.is_some_and(|r| r.block.is_some()),
                    pr: r.is_some_and(has_pr),
                    post: r.is_some_and(postable),
                    brief: r.is_some_and(|r| r.brief.is_some()),
                }
            }
            View::Tasks => Mode::Tasks {
                project: self.project.is_some(),
                rows: self.items().len(),
                query: !self.query.is_empty(),
                focus: match self.current() {
                    Some(Item::Task(r)) => Some(Focus::Task {
                        terminal: r.block.is_some(),
                        pr: has_pr(r),
                        brief: r.brief.is_some(),
                    }),
                    Some(Item::Question(q)) => Some(Focus::Question {
                        send: self.inbox.can_send(q),
                        scrolls: self.inbox.scrolls(),
                        options: q.options.len(),
                        terminal: self.block_of(&q.task).is_some(),
                    }),
                    None => None,
                },
            },
            View::Issues => Mode::Issues {
                project: self.project.is_some(),
                rows: self.issues.len(),
                selected: self.issues.selected_ready(),
                loading: self.issues.loading(),
                adoptable: matches!(self.issues.adopt(), Some(Ok(_))),
            },
            View::Questions => {
                let q = self.selected_question();
                Mode::Questions {
                    history: self.inbox.history,
                    shown: self
                        .snap
                        .as_ref()
                        .map_or(0, |s| self.inbox.shown(&s.questions, &s.answered).len()),
                    send: q.is_some_and(|q| self.inbox.can_send(q)),
                    options: q.map_or(0, |q| q.options.len()),
                    typing: self.snap.as_ref().is_some_and(|s| {
                        self.inbox
                            .typing(self.inbox.shown(&s.questions, &s.answered))
                    }),
                    begun: q.is_some_and(|q| self.inbox.begun(q)),
                    terminal: q.is_some_and(|q| self.block_of(&q.task).is_some()),
                    scrolls: q.is_some() && self.inbox.scrolls(),
                }
            }
            View::Jobs => Mode::Jobs,
            View::Todo => self.todo.mode(self.todos(), self.project.is_some()),
            View::Memory => self.memory.mode(),
            View::Setup => {
                let (text, choose) = self
                    .setup
                    .as_ref()
                    .map_or((false, false), crate::setup_tui::Form::takes);
                Mode::Setup {
                    ready: self.setup.is_some(),
                    text,
                    editing: self
                        .setup
                        .as_ref()
                        .is_some_and(crate::setup_tui::Form::editing),
                    choose,
                    pick: self.setup.as_ref().map_or(
                        crate::model_picker::PickState::None,
                        crate::setup_tui::Form::pick_state,
                    ),
                }
            }
        }
    }

    /// The to-dos last read.
    fn todos(&self) -> &[crate::todo::TodoRow] {
        self.snap.as_ref().map_or(&[], |s| s.todos.as_slice())
    }

    /// The Questions view's selected question.
    fn selected_question(&self) -> Option<&QuestionRow> {
        let snap = self.snap.as_ref()?;
        self.inbox
            .current(self.inbox.shown(&snap.questions, &snap.answered))
    }

    /// The terminal of task `task`, if it has one on the board.
    fn block_of(&self, task: &str) -> Option<String> {
        self.snap
            .as_ref()?
            .tasks
            .iter()
            .find(|r| r.id == task)?
            .block
            .clone()
    }

    /// The terminal `o` brings up: the focused task's, or the asker's.
    fn selected_block(&self) -> Option<String> {
        match self.view {
            View::Tasks => match self.current()? {
                Item::Task(r) => r.block.clone(),
                Item::Question(q) => self.block_of(&q.task),
            },
            View::Questions => self.block_of(&self.selected_question()?.task),
            View::Issues | View::Todo | View::Jobs | View::Memory | View::Setup => None,
        }
    }

    /// Brings up the focused terminal in Rex, or says why not.
    fn bring_up(&mut self, none: &str) {
        self.message = match (self.selected_block(), &self.demo) {
            (None, _) => none.into(),
            (Some(_), Some(_)) => "demo: would bring up its terminal in Rex".into(),
            (Some(b), None) => focus(&b),
        };
    }
}

/// Does `act` on `project`'s to-dos as whoever runs this board.
fn act_on_todos(project: &str, act: &crate::todo::Act) -> Result<String> {
    let home = Home::from_env()?;
    let caller = crate::memory::Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    let now = crate::util::now_secs();
    crate::todo::act(&home, &caller, project, act, now)
}

/// Whether a task has a pull request to ask the code host about.
const fn has_pr(r: &TaskRow) -> bool {
    r.pr.is_some()
}

/// Whether a row is a settled review the owner may ask to post.
fn postable(r: &TaskRow) -> bool {
    !r.is_cook && r.what.starts_with("PR #") && r.pr.is_some() && r.state == TaskState::Done
}

impl App {
    /// A key; what the event loop does next. The confirm box takes every
    /// key while it is open.
    fn key(&mut self, key: KeyEvent, refresh: &mpsc::Sender<()>) -> Step {
        let key = as_enter(key);
        self.message.clear();
        // The status line shows the open input, not the outcomes: keys
        // typed into it keep them for the first key once it is closed.
        if !self.typing() {
            self.outcomes.clear();
        }
        let confirming = self.inbox.confirming().is_some();
        if !confirming && self.tab_key(key.code) {
            return Step::Continue;
        }
        match self.overlay {
            Overlay::More => return self.more_key(key),
            Overlay::System => return self.system_key(key, refresh),
            Overlay::Shut => {}
        }
        if self.view == View::Tasks
            && let Some(b) = self.brief.as_mut()
        {
            let quit = key.code == KeyCode::Char('q')
                || (key.code == KeyCode::Char('c')
                    && key.modifiers.contains(KeyModifiers::CONTROL));
            if quit {
                return Step::Quit;
            }
            if !b.key(key) {
                self.brief = None;
            }
            return Step::Continue;
        }
        if !confirming
            && key.code == KeyCode::Char('u')
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && self.mode().opens_system()
        {
            self.overlay = Overlay::System;
            return Step::Continue;
        }
        let step = match self.view {
            View::Setup => {
                self.setup_key(key);
                Step::Continue
            }
            View::Issues => self.issues_key(key.code),
            View::Questions => self.questions_key(key, refresh),
            View::Jobs => self.jobs_key(key, refresh),
            View::Todo => self.todo_key(key, refresh),
            View::Memory => self.memory_key(key.code),
            View::Tasks if confirming => self.questions_key(key, refresh),
            View::Tasks if self.searching => {
                self.search_key(key.code);
                Step::Continue
            }
            View::Tasks if self.new_cook.is_some() => {
                self.new_cook_key(key.code);
                Step::Continue
            }
            View::Tasks if self.opened => self.detail_key(key.code),
            View::Tasks => self.tasks_key(key, refresh),
        };
        self.settle_focus();
        step
    }

    /// A key on the Tasks list.
    fn tasks_key(&mut self, key: KeyEvent, refresh: &mpsc::Sender<()>) -> Step {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => Step::Quit,
                _ => Step::Continue,
            };
        }
        match key.code {
            KeyCode::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.select(0);
            }
            KeyCode::Char('q') | KeyCode::Esc => return Step::Quit,
            // A focused question's card scrolls when it is longer than its
            // pane; ↑↓ keep moving the list.
            KeyCode::PageDown | KeyCode::PageUp | KeyCode::Down | KeyCode::Up
                if self.card_scrolls(key) =>
            {
                if let Some(q) = self.current_question().cloned() {
                    let down = matches!(key.code, KeyCode::PageDown | KeyCode::Down);
                    self.inbox.scroll(&q, down);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => self.select(self.selected.saturating_add(1)),
            KeyCode::Up | KeyCode::Char('k') => self.select(self.selected.saturating_sub(1)),
            KeyCode::Char('f') => {
                self.show = self.show.next();
                self.message = format!("showing {}", self.show.label());
                self.select(0);
            }
            KeyCode::Char('/') => self.searching = true,
            KeyCode::Char('n') if self.project.is_some() => self.new_cook = Some(String::new()),
            KeyCode::Char('n') => self.message = NEEDS_PROJECT.into(),
            KeyCode::Char('r') => self.refresh(refresh),
            KeyCode::Char('o') => self.bring_up("no terminal for this item"),
            KeyCode::Char('g') => self.refresh_pr(),
            KeyCode::Char('b') => self.open_brief(),
            KeyCode::Enter => match self.current() {
                Some(Item::Task(r)) => {
                    let id = r.id.clone();
                    self.opened = true;
                    self.panel.want(&id, true, false);
                }
                Some(Item::Question(_)) => return self.questions_key(key, refresh),
                None => {}
            },
            KeyCode::Char(c) if c.is_ascii_digit() => self.pick(c),
            _ => {}
        }
        Step::Continue
    }

    /// Whether `key` scrolls the focused question's card: PgDn/PgUp, or
    /// ⇧↓/⇧↑.
    fn card_scrolls(&self, key: KeyEvent) -> bool {
        let paged = matches!(key.code, KeyCode::PageDown | KeyCode::PageUp);
        self.current_question().is_some() && (paged || key.modifiers.contains(KeyModifiers::SHIFT))
    }

    /// A digit on a focused question: picks that option, or, one past
    /// them, opens the Questions tab to type an answer of one's own.
    fn pick(&mut self, digit: char) {
        let Some(q) = self.current_question().cloned() else {
            return;
        };
        let options = q.options.len();
        match digit.to_digit(10).and_then(|d| usize::try_from(d).ok()) {
            Some(d) if (1..=options).contains(&d) => self.inbox.choose(&q, d - 1),
            Some(d) if d == options + 1 => {
                self.switch(View::Questions);
                self.inbox.choose(&q, options);
            }
            Some(_) | None => {}
        }
    }

    /// Opens the focused task's brief, as `kitchn brief` prints it; says
    /// so when it has none or it cannot be read.
    fn open_brief(&mut self) {
        let Some(id) = self.current_task().map(|r| r.id.clone()) else {
            return;
        };
        let read = match &self.demo {
            Some(_) => Ok(demo::brief(&id)),
            None => Home::from_env()
                .map_err(anyhow::Error::from)
                .and_then(|home| crate::briefs::text(&home, &id)),
        };
        match read {
            Ok(Some(text)) => self.brief = Some(brief::Brief::new(&id, &text)),
            Ok(None) => self.message = format!("no brief saved for {id}"),
            Err(e) => self.message = format!("{e:#}"),
        }
    }

    /// Asks the code host about the focused task's pull request, then
    /// reads its detail again.
    fn refresh_pr(&mut self) {
        let Some(id) = self
            .current_task()
            .filter(|r| has_pr(r))
            .map(|r| r.id.clone())
        else {
            return;
        };
        self.message = if self.demo.is_some() {
            "demo: would ask the code host about its pull request".into()
        } else {
            "asking the code host about its pull request…".into()
        };
        self.panel.want(&id, true, true);
    }

    /// Reads everything again now.
    fn refresh(&mut self, refresh: &mpsc::Sender<()>) {
        if self.demo.is_some() {
            self.message = "demo: nothing to read again".into();
            return;
        }
        let _ = refresh.send(());
        self.message = REFRESHING.into();
    }

    /// A key on the More page: a digit opens its entry; Esc goes back.
    fn more_key(&mut self, key: KeyEvent) -> Step {
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Step::Quit,
            KeyCode::Char('q') => Step::Quit,
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left => {
                self.overlay = Overlay::Shut;
                Step::Continue
            }
            KeyCode::Char(c) => {
                let entry = c
                    .to_digit(10)
                    .and_then(|d| usize::try_from(d).ok())
                    .and_then(|d| d.checked_sub(1))
                    .and_then(|i| system::MORE.get(i))
                    .copied();
                if let Some(hit) = entry {
                    self.go(hit);
                }
                Step::Continue
            }
            _ => Step::Continue,
        }
    }

    /// Goes where a page entry or a header tap leads.
    fn go(&mut self, hit: Hit) {
        match hit {
            Hit::View(v) => self.switch(v),
            Hit::Item(i) => self.select(i),
            Hit::System => self.overlay = Overlay::System,
            Hit::More => self.overlay = Overlay::More,
            Hit::Back => self.overlay = Overlay::Shut,
            Hit::Brief(brief::Tap::Open) => self.open_brief(),
            Hit::Brief(brief::Tap::Back) => self.brief = None,
            Hit::Brief(tap @ (brief::Tap::PageUp | brief::Tap::PageDown)) => {
                if let Some(b) = self.brief.as_mut() {
                    let code = if tap == brief::Tap::PageUp {
                        KeyCode::PageUp
                    } else {
                        KeyCode::PageDown
                    };
                    b.key(KeyEvent::new(code, KeyModifiers::NONE));
                }
            }
            // A key bar entry is pressed, not gone to.
            Hit::Key(_) => {}
        }
    }

    /// A key on the System view: it closes back to the view under it.
    fn system_key(&mut self, key: KeyEvent, refresh: &mpsc::Sender<()>) -> Step {
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Step::Quit,
            KeyCode::Char('q') => Step::Quit,
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left | KeyCode::Char('u') => {
                self.overlay = Overlay::Shut;
                Step::Continue
            }
            KeyCode::Char('r') => {
                self.refresh(refresh);
                Step::Continue
            }
            _ => Step::Continue,
        }
    }

    /// A key on an opened task.
    fn detail_key(&mut self, code: KeyCode) -> Step {
        match code {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left => self.opened = false,
            KeyCode::Char('o') => self.bring_up("no terminal for this task"),
            KeyCode::Char('r') => {
                if let Some(id) = self.current_task().map(|r| r.id.clone()) {
                    self.panel.want(&id, true, false);
                    self.message = REFRESHING.into();
                }
            }
            KeyCode::Char('g') => self.refresh_pr(),
            KeyCode::Char('p') => self.ask_to_post(),
            KeyCode::Char('b') => self.open_brief(),
            KeyCode::Char('q') => return Step::Quit,
            _ => {}
        }
        Step::Continue
    }

    /// Asks the owner, as a question on this board, to post the opened
    /// settled review: `kitchn expedite --post`, in the background; its
    /// answer shows below.
    fn ask_to_post(&mut self) {
        let Some((id, number)) = self
            .current_task()
            .filter(|r| postable(r))
            .and_then(|r| r.pr.map(|n| (r.id.clone(), n)))
        else {
            self.message = "only a settled review is posted".into();
            return;
        };
        if self.demo.is_some() {
            self.message = format!("demo: would ask to post the review of #{number}");
            return;
        }
        if self.cook_rx.is_some() {
            self.message = "a command is still running: wait for its answer".into();
            return;
        }
        let root = Home::from_env()
            .ok()
            .and_then(|h| {
                kitchn_core::TaskId::new(&id)
                    .ok()
                    .and_then(|t| h.load(&t).ok())
            })
            .map(|m| m.root);
        let Some(root) = root else {
            self.message = format!("{id} cannot be read");
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.cook_rx = Some(rx);
        self.message = format!("asking to post the review of #{number}…");
        std::thread::spawn(move || {
            let exe = std::env::current_exe()
                .map_or_else(|_| "kitchn".into(), |p| p.display().to_string());
            let out = Command::new(exe)
                .arg("expedite")
                .arg("-C")
                .arg(&root)
                .arg("--post")
                .arg(number.to_string())
                .output();
            let text = match out {
                Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
                Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_owned(),
                Err(e) => format!("not asked: {e}"),
            };
            let _ = tx.send(text);
        });
    }

    /// Takes what finished loading, and starts the detail read the focus
    /// asked for once it rested.
    fn receive(&mut self) {
        self.issues.receive();
        if let Some(said) = self.todo.receive() {
            self.message = said;
        }
        if let Some(outcome) = self.cook_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.message = outcome;
            self.cook_rx = None;
        }
        if let Some(form) = self.setup_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.setup = Some(form);
            self.setup_rx = None;
        }
        if let Some((_, rx)) = &self.panel.reading {
            match rx.try_recv() {
                Ok(Ok(d)) => {
                    self.panel.shown = Some(Box::new(d));
                    self.panel.reading = None;
                    if self.message == REFRESHING {
                        self.message.clear();
                    }
                }
                Ok(Err(e)) => {
                    self.panel.reading = None;
                    self.message = e;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.panel.reading = None,
            }
        }
        let rested = self
            .panel
            .wanted
            .as_ref()
            .is_some_and(|w| w.since.elapsed() >= DEBOUNCE);
        if rested
            && self.panel.reading.is_none()
            && let Some(w) = self.panel.wanted.take()
        {
            self.read_detail(w);
        }
    }

    /// Reads the detail `w` asks for: off the UI thread, or from the demo.
    fn read_detail(&mut self, w: Want) {
        // The row as it is now: the read is of this task's state.
        let Some(row) = self
            .snap
            .as_ref()
            .and_then(|s| s.tasks.iter().find(|r| r.id == w.id))
            .cloned()
        else {
            return;
        };
        if let Some(demo) = &self.demo {
            self.panel.shown = demo.detail(&row.id).map(Box::new);
            return;
        }
        let (tx, rx) = mpsc::channel();
        let pr = w.pr;
        let scope = self.scope.clone();
        std::thread::spawn(move || {
            let loaded = scope.enter(|| {
                Home::from_env()
                    .map_err(anyhow::Error::from)
                    .and_then(|home| {
                        let id = row.id.parse()?;
                        if pr {
                            // One code host call; the detail then reads the fresh copy.
                            crate::ci::refresh(&home, &id)?;
                        }
                        let meta = home.load(&id)?;
                        Ok(Detail::read(
                            &home,
                            &RexCli::from_env(),
                            meta,
                            row.state.clone(),
                        ))
                    })
            });
            let _ = tx.send(loaded.map_err(|e| format!("can't read {}: {e}", row.id)));
        });
        self.panel.reading = Some((w.id, rx));
    }

    /// Reports the board's status to Rex, between frames, only when it changed
    /// (nothing before every task's state is read).
    fn report_status(&mut self, out: &mut impl std::io::Write) -> Result<()> {
        // A state still being read is not reported: Rex's badge would flicker.
        let Some(status) = self
            .snap
            .as_ref()
            .filter(|s| !s.tasks.iter().any(|r| r.read == StateRead::Reading))
            .map(Snapshot::status)
        else {
            return Ok(());
        };
        if self.reported != Some(status) {
            status
                .report(out)
                .context("reporting the board's status to Rex")?;
            self.reported = Some(status);
        }
        Ok(())
    }

    /// A fresh snapshot: the focus stays on its item, a focused task's
    /// detail is read again, a question answered here stays off the list.
    fn take(&mut self, mut snap: Snapshot) {
        self.inbox.settle(&snap.answered);
        snap.hide_sent(&self.inbox);
        self.inbox
            .clamp(self.inbox.shown(&snap.questions, &snap.answered).len());
        // Memory and the focused detail are read again with the records, or
        // when the focused task's state changed: not with each slow read.
        let records_again = self.snap.as_ref().is_none_or(|s| s.round != snap.round);
        let focused = |app: &Self| {
            app.current_task()
                .map(|r| (r.id.clone(), r.state.clone(), r.read))
        };
        let before = focused(self);
        self.snap = Some(snap);
        if records_again {
            self.memory.reload();
        }
        if let Some(s) = &self.snap {
            self.todo.settle(&s.todos);
        }
        self.at = Some(Instant::now());
        if self.message == REFRESHING {
            self.message.clear();
        }
        self.settle_focus();
        let moved = records_again || focused(self) != before;
        if let Some(id) = self.current_task().map(|r| r.id.clone())
            && moved
            && !self.panel.pending(&id)
        {
            self.panel.want(&id, true, false);
        }
    }

    /// A key while the new-cook line is open: Enter starts it, Esc cancels.
    fn new_cook_key(&mut self, code: KeyCode) {
        let Some(draft) = self.new_cook.as_mut() else {
            return;
        };
        match code {
            KeyCode::Esc => self.new_cook = None,
            KeyCode::Backspace => {
                draft.pop();
            }
            KeyCode::Char(c) => draft.push(c),
            KeyCode::Enter if !draft.trim().is_empty() => {
                let what = draft.trim().to_owned();
                // The draft stays until the launch is accepted.
                if self.start_cook(what, None) {
                    self.new_cook = None;
                }
            }
            _ => {}
        }
    }

    /// Starts `kitchn cook` for this board's project off the UI thread; in
    /// a workspace `repo` names the repository. One at a time, so no
    /// outcome goes unseen. Returns whether it started.
    fn start_cook(&mut self, what: String, repo: Option<String>) -> bool {
        if self.cook_rx.is_some() {
            self.message = "a cook is still starting: wait for its answer".into();
            return false;
        }
        if self.demo.is_some() {
            self.message = format!("demo: would start a cook on {what}");
            return true;
        }
        let Some(root) = self.project_root() else {
            self.message = "this project's checkout is unknown: run kitchn new in it".into();
            return false;
        };
        let (tx, rx) = mpsc::channel();
        self.cook_rx = Some(rx);
        self.message = match &repo {
            Some(r) => format!("starting a cook: {r}: {what}…"),
            None => format!("starting a cook: {what}…"),
        };
        std::thread::spawn(move || {
            let exe = std::env::current_exe()
                .map_or_else(|_| "kitchn".into(), |p| p.display().to_string());
            let mut cmd = Command::new(exe);
            cmd.arg("cook").arg("-C").arg(&root);
            if let Some(r) = &repo {
                cmd.arg("--repo").arg(r);
            }
            let out = cmd.arg(&what).output();
            let text = match out {
                Ok(o) => cook_outcome(
                    o.status.success(),
                    &String::from_utf8_lossy(&o.stdout),
                    &String::from_utf8_lossy(&o.stderr),
                ),
                Err(e) => format!("not started: {e}"),
            };
            let _ = tx.send(text);
        });
        true
    }

    /// Adopts pull request `pr` (`kitchn adopt`, of `repo` in a workspace)
    /// in the background, as a cook starts: one at a time, its answer on
    /// the message line.
    fn start_adopt(&mut self, pr: u64, repo: Option<&str>) -> bool {
        if self.cook_rx.is_some() {
            self.message = "a cook is still starting: wait for its answer".into();
            return false;
        }
        if self.demo.is_some() {
            self.message = format!("demo: would adopt PR #{pr}");
            return true;
        }
        let Some(root) = self.project_root() else {
            self.message = "this project's checkout is unknown: run kitchn new in it".into();
            return false;
        };
        let dir = repo.map_or_else(|| root.clone(), |r| root.join(r));
        let (tx, rx) = mpsc::channel();
        self.cook_rx = Some(rx);
        self.message = format!("adopting PR #{pr}…");
        std::thread::spawn(move || {
            let exe = std::env::current_exe()
                .map_or_else(|_| "kitchn".into(), |p| p.display().to_string());
            let out = Command::new(exe)
                .arg("adopt")
                .arg("-C")
                .arg(&dir)
                .arg(pr.to_string())
                .output();
            let text = match out {
                Ok(o) => adopt_outcome(
                    pr,
                    o.status.success(),
                    &String::from_utf8_lossy(&o.stdout),
                    &String::from_utf8_lossy(&o.stderr),
                ),
                Err(e) => format!("not adopted: {e}"),
            };
            let _ = tx.send(text);
        });
        true
    }

    /// This board's project's checkout (a workspace's folder), from its
    /// sous-chef's record.
    fn project_root(&self) -> Option<PathBuf> {
        let p = self.project.as_deref()?;
        let home = Home::from_env().ok()?;
        crate::sous::Sous::new(&home, p).meta().map(|m| m.root)
    }

    /// Starts reading the Issues tab's list, unless it is being read.
    fn load_issues(&mut self) {
        if self.issues.loading() || self.project.is_none() {
            return;
        }
        if let Some(demo) = &self.demo {
            self.issues.take(demo.issues.clone());
            return;
        }
        let root = self.project_root();
        self.read_issues(root);
    }

    /// Starts reading the issues of the checkout at `root`, once, in the
    /// background: the header counts what is ready before the owner opens
    /// Issues.
    fn read_issues(&mut self, root: Option<PathBuf>) {
        match root {
            Some(root) => self.issues.load(root, self.workspace),
            None => {
                self.message = "this project's checkout is unknown: run kitchn new in it".into();
            }
        }
    }

    /// A key on the Issues tab.
    fn issues_key(&mut self, code: KeyCode) -> Step {
        use crate::board_issues::Enter;
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return Step::Quit,
            KeyCode::Down | KeyCode::Char('j') => self.issues.down(),
            KeyCode::Up | KeyCode::Char('k') => self.issues.up(),
            KeyCode::Char('r') => self.load_issues(),
            KeyCode::Enter | KeyCode::Char('a') if self.project.is_none() => {
                self.message = NEEDS_PROJECT.into();
            }
            KeyCode::Enter | KeyCode::Char('a') if self.issues.loading() => {}
            KeyCode::Enter => match self.issues.enter() {
                Some(Enter::Cook { repo, what }) => {
                    self.start_cook(what, repo);
                }
                Some(Enter::Waits(why)) => self.message = why,
                None => {}
            },
            KeyCode::Char('a') => match self.issues.adopt() {
                Some(Ok((repo, pr))) => {
                    self.start_adopt(pr, repo.as_deref());
                }
                Some(Err(why)) => self.message = why,
                None => {}
            },
            _ => {}
        }
        Step::Continue
    }

    /// A key while the search line is open.
    fn search_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.searching = false;
                self.query.clear();
            }
            KeyCode::Enter => self.searching = false,
            KeyCode::Backspace => {
                self.query.pop();
            }
            KeyCode::Char(c) => self.query.push(c),
            _ => {}
        }
        self.select(0);
    }

    /// A key on the Setup tab.
    fn setup_key(&mut self, key: KeyEvent) {
        use crate::setup_tui::Outcome;
        let Some(form) = self.setup.as_mut() else {
            return;
        };
        let outcome = form.key(key);
        if let Some(notice) = form.take_notice() {
            self.message = notice;
        }
        match outcome {
            Outcome::Continue => {}
            Outcome::Cancel => {
                if let Some(demo) = &self.demo {
                    self.setup = Some(demo.setup_form(self.project.as_deref()));
                } else {
                    self.setup = None;
                    self.setup_rx = Some(load_setup(self.project.clone()));
                }
                self.message = "changes discarded".into();
            }
            Outcome::Save if self.demo.is_some() => {
                self.message = "demo: would save the settings".into();
            }
            Outcome::Save => {
                let saved = Home::from_env()
                    .map_err(anyhow::Error::from)
                    .and_then(|home| {
                        let mut global = kitchn_core::Config::read(&home)?;
                        let shown = self
                            .project
                            .as_deref()
                            .map_or_else(|| global.clone(), |p| global.for_project(p));
                        let chosen = form.result(&shown).map_err(anyhow::Error::msg)?;
                        let said = crate::setup::save_choice(
                            &home,
                            &mut global,
                            self.project.as_deref(),
                            chosen.0,
                        )?;
                        Ok((said, global))
                    });
                match saved {
                    Ok((said, global)) => {
                        // The next save compares against what is saved now.
                        form.saved(&global);
                        self.message = said;
                    }
                    Err(e) => form.set_error(e.to_string()),
                }
            }
        }
    }

    /// Tab and Shift-Tab change views, and `]` and `[` wherever nothing is
    /// typed. True when the key changed the view.
    fn tab_key(&mut self, code: KeyCode) -> bool {
        let letters = self.mode().views_by_letter();
        let view = match code {
            KeyCode::Tab => self.view.next(),
            KeyCode::BackTab => self.view.previous(),
            KeyCode::Char(']') if letters => self.view.next(),
            KeyCode::Char('[') if letters => self.view.previous(),
            _ => return false,
        };
        self.switch(view);
        true
    }

    /// Shows `view`, starting to read the settings or the issues the first
    /// time they show.
    fn switch(&mut self, view: View) {
        // A line being typed belongs to the Tasks tab: leaving closes it,
        // so Enter elsewhere never acts on it unseen.
        self.searching = false;
        self.new_cook = None;
        self.opened = false;
        self.overlay = Overlay::Shut;
        self.brief = None;
        self.inbox.cancel();
        self.memory.cancel();
        self.todo.cancel();
        if self.view != view
            && let Some(form) = self.setup.as_mut()
        {
            form.leave();
        }
        self.view = view;
        if view == View::Setup && self.setup.is_none() && self.setup_rx.is_none() {
            self.setup_rx = Some(load_setup(self.project.clone()));
        }
        if view == View::Issues && !self.issues.started() {
            self.load_issues();
        }
        // Back on Tasks, Enter and the digits answer the focused question,
        // whatever the Questions view selected meanwhile.
        self.settle_focus();
    }

    /// A mouse event (a tap on a phone): the wheel moves like ↑↓, a right
    /// click goes back, a click on the key bar presses the key it names,
    /// and anywhere else a click only selects what it lands on (a view, an
    /// item, a question, an answer). No click ever sends, deletes or
    /// confirms: the key bar offers no tap for those, so Enter (or `y`)
    /// does. While the confirm box is open only the key bar is clicked;
    /// while a line is being typed (a new cook, a to-do, a search) the key bar and
    /// an answer can be, and an answer closes the line first. Returns the
    /// key it stands for, if any.
    fn mouse(&mut self, m: event::MouseEvent) -> Option<KeyEvent> {
        use event::{MouseButton, MouseEventKind};
        let key = |code| Some(KeyEvent::new(code, KeyModifiers::NONE));
        let hit = self
            .hits
            .borrow()
            .iter()
            .find(|(r, _)| r.contains(ratatui::layout::Position::new(m.column, m.row)))
            .map(|(_, h)| *h);
        let left = m.kind == MouseEventKind::Down(MouseButton::Left);
        if let (true, Some(Hit::Key(press))) = (left, hit) {
            return Some(press);
        }
        if self.inbox.confirming().is_some() {
            return None;
        }
        let typing = self.new_cook.is_some() || self.searching || self.todo.draft().is_some();
        // The wheel over a question's card that is longer than its pane
        // scrolls the card, as ⇧↓ ⇧↑ do; elsewhere it moves like ↑↓.
        let card = !typing && self.scrolls_card(m.column, m.row);
        let shift = |code| Some(KeyEvent::new(code, KeyModifiers::SHIFT));
        match m.kind {
            MouseEventKind::ScrollDown if card => shift(KeyCode::Down),
            MouseEventKind::ScrollUp if card => shift(KeyCode::Up),
            MouseEventKind::ScrollDown if !typing => key(KeyCode::Down),
            MouseEventKind::ScrollUp if !typing => key(KeyCode::Up),
            MouseEventKind::Down(MouseButton::Right) if !typing => key(KeyCode::Esc),
            MouseEventKind::Down(MouseButton::Left) => {
                match hit {
                    Some(_) if typing => {}
                    Some(hit) => self.go(hit),
                    // The view under a page is not drawn.
                    None if self.overlay != Overlay::Shut => {}
                    None => match self.view {
                        View::Issues => {
                            self.issues.tap(m.column, m.row);
                        }
                        View::Memory => {
                            self.memory.tap(m.column, m.row);
                        }
                        View::Jobs => {}
                        View::Todo => {
                            if let Some(s) = &self.snap {
                                self.todo.tap(m.column, m.row, &s.todos);
                            }
                        }
                        // The open picker's entry, else the field's row.
                        View::Setup => {
                            if let Some(form) = self.setup.as_mut()
                                && !form.click(m.column, m.row)
                            {
                                form.tap(m.column, m.row);
                            }
                        }
                        View::Tasks | View::Questions => {
                            self.answer_click(m.column, m.row);
                        }
                    },
                }
                None
            }
            _ => None,
        }
    }

    /// Whether the wheel at a cell scrolls a question's card: the card is
    /// drawn there and is longer than its pane.
    fn scrolls_card(&self, column: u16, row: u16) -> bool {
        let answering = self.view == View::Questions
            || (self.view == View::Tasks && self.current_question().is_some());
        answering && self.inbox.scrolls() && self.inbox.on_card(column, row)
    }

    /// A click on a question's list or answer picker: the list selects a
    /// question; an answer is chosen, and only Enter takes it further.
    fn answer_click(&mut self, column: u16, row: u16) {
        let answering = self.view == View::Questions
            || (self.view == View::Tasks && self.current_question().is_some());
        if !answering {
            return;
        }
        match self.inbox.hit(column, row) {
            Some(Click::Question(i)) if self.view == View::Questions => {
                let questions = self
                    .snap
                    .as_ref()
                    .map_or_default(|s| self.inbox.shown(&s.questions, &s.answered).to_vec());
                self.inbox.select(i, &questions);
            }
            Some(Click::Pick(i)) => {
                // The line being typed belongs to the list: it closes.
                self.new_cook = None;
                self.searching = false;
                let on_tasks = self.view == View::Tasks;
                let shown = if on_tasks {
                    self.current_question()
                } else {
                    self.selected_question()
                };
                let Some(q) = shown.cloned() else {
                    return;
                };
                if on_tasks && i == q.options.len() {
                    // Your own answer is typed on the Questions view, as
                    // its digit does: every key goes to it there.
                    self.switch(View::Questions);
                }
                self.inbox.choose(&q, i);
            }
            Some(Click::More) => {
                let shown = if self.view == View::Questions {
                    self.snap.as_ref().and_then(|s| {
                        self.inbox
                            .current(self.inbox.shown(&s.questions, &s.answered))
                            .cloned()
                    })
                } else {
                    self.current_question().cloned()
                };
                if let Some(q) = shown {
                    self.inbox.show_why(&q);
                }
            }
            Some(Click::Question(_)) | None => {}
        }
    }

    /// A key on the To-do tab. What it asks for runs off the UI thread, as
    /// it may wait for the house's lock or for Rex; the list is read again
    /// once it is done.
    fn todo_key(&mut self, key: KeyEvent, refresh: &mpsc::Sender<()>) -> Step {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => Step::Quit,
                _ => Step::Continue,
            };
        }
        let rows = self.snap.as_ref().map_or(&[][..], |s| s.todos.as_slice());
        match self.todo.key(key.code, rows, self.project.as_deref()) {
            todo::Asked::None => {}
            todo::Asked::Quit => return Step::Quit,
            todo::Asked::Refresh => self.refresh(refresh),
            todo::Asked::Say(said) => self.message = said,
            todo::Asked::Act { act, .. } if self.demo.is_some() => {
                use crate::todo::Act;
                self.message = match act {
                    Act::Add(text) => format!("demo: would add a to-do: {text}"),
                    Act::Done(id) => format!("demo: would tick to-do {id}"),
                    Act::Ask(id) => format!("demo: would ask the sous-chef to do to-do {id}"),
                };
            }
            todo::Asked::Act { project, act } => {
                let (tx, rx) = mpsc::channel();
                self.todo.wait_for(rx);
                let refresh = refresh.clone();
                std::thread::spawn(move || {
                    let said = act_on_todos(&project, &act);
                    // A board closed meanwhile reads neither.
                    let _ = tx.send(said.unwrap_or_else(|e| format!("{e:#}")));
                    let _ = refresh.send(());
                });
            }
        }
        Step::Continue
    }

    /// A key on the Jobs tab: it only shows, so `r` reads it again and `q`
    /// quits.
    fn jobs_key(&mut self, key: KeyEvent, refresh: &mpsc::Sender<()>) -> Step {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => Step::Quit,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Step::Quit,
            KeyCode::Char('r') => {
                self.refresh(refresh);
                Step::Continue
            }
            _ => Step::Continue,
        }
    }

    /// A key on the Memory tab.
    fn memory_key(&mut self, code: KeyCode) -> Step {
        use crate::board_memory::Action;
        match self.memory.key(code) {
            Action::None => Step::Continue,
            Action::Quit => Step::Quit,
            Action::Say(said) => {
                self.message = said;
                Step::Continue
            }
            Action::Edit(_) if self.demo.is_some() => {
                self.message = "demo: would open the file in $EDITOR".into();
                Step::Continue
            }
            Action::Edit(file) => Step::Edit(file),
        }
    }

    /// A key on the Questions tab, or on a question focused on the Tasks
    /// list.
    fn questions_key(&mut self, key: KeyEvent, refresh: &mpsc::Sender<()>) -> Step {
        let questions = self
            .snap
            .as_ref()
            .map_or_default(|s| self.inbox.shown(&s.questions, &s.answered).to_vec());
        match self.inbox.key(key, &questions) {
            InboxAction::None => {}
            InboxAction::Quit => return Step::Quit,
            InboxAction::Focus => self.bring_up("no terminal for this question"),
            InboxAction::PickFirst(hint) => self.message = hint,
            InboxAction::Send { task, n, text } => {
                // Off the list now; back only if the answer was not taken.
                if let Some(snap) = self.snap.as_mut() {
                    snap.hide_sent(&self.inbox);
                    let shown = self.inbox.shown(&snap.questions, &snap.answered);
                    let (len, at) = (shown.len(), self.inbox.selected);
                    self.inbox.select(at.min(len.saturating_sub(1)), shown);
                }
                if self.demo.is_some() {
                    self.message = format!("demo: would answer Q{n} with: {text}");
                    return Step::Continue;
                }
                // Off the UI thread: the board keeps answering keys, and
                // the outcome replaces "sending Qn…" when it comes.
                if !self.sending.start(&self.answerer, &task, n, &text) {
                    self.message = format!("Q{n} is already being sent");
                }
                let _ = refresh.send(());
            }
        }
        Step::Continue
    }

    /// Takes the outcomes of answers sent: with those still shown since
    /// the last key, all on the status line in one line, failures first.
    /// A question whose answer was not sent goes back on the list.
    fn receive_answers(&mut self, refresh: &mpsc::Sender<()>) {
        let ended = self.sending.receive();
        if ended.is_empty() {
            return;
        }
        for answer in ended {
            match &answer.outcome {
                Ok(_) => self.inbox.answered(&answer.task, answer.n),
                Err(_) => self.inbox.unsent(&answer.task, answer.n),
            }
            self.outcomes.push(answer.outcome);
        }
        let _ = refresh.send(());
    }

    /// Whether a line is being typed on the status line (a new cook, a
    /// to-do, a search), which it shows instead of the outcomes.
    fn typing(&self) -> bool {
        self.new_cook.is_some() || self.todo.draft().is_some() || self.searching
    }

    /// The status line: the outcomes of answers sent since the last key,
    /// failures first, then the message. The outcomes are kept apart from
    /// the message, so another job that ends and says something meanwhile
    /// never hides them.
    fn status_line(&self) -> String {
        let failed = self.outcomes.iter().filter_map(|o| o.as_ref().err());
        let sent = self.outcomes.iter().filter_map(|o| o.as_ref().ok());
        failed
            .chain(sent)
            .chain(std::iter::once(&self.message).filter(|m| !m.is_empty()))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// The forms a terminal's Return can take, read as Enter: CR and LF as
/// characters (a keyboard that types them), and Ctrl-M and Ctrl-J (CR and
/// LF as crossterm reports them in raw mode). A phone's keyboard may send
/// any of them.
fn as_enter(key: KeyEvent) -> KeyEvent {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let enter = match key.code {
        KeyCode::Char('\r' | '\n') => true,
        KeyCode::Char('m' | 'j') => ctrl,
        _ => false,
    };
    if enter {
        KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::NONE,
            ..key
        }
    } else {
        key
    }
}

fn event_loop(terminal: &mut DefaultTerminal, mut app: App) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let (refresh_tx, refresh_rx) = mpsc::channel();
    if app.demo.is_none() {
        reader::spawn(
            refresh_rx,
            tx,
            Home::from_env()?,
            RexCli::from_env(),
            app.project.clone(),
            reader::Pace::LIVE,
            reader::Bounds {
                scope: app.scope.clone(),
                alive: mpsc::channel().0,
            },
        );
        app.load_issues();
    }
    loop {
        // Another board took this one's place while it hung: it leaves.
        if crate::board_keep::superseded() {
            return Ok(());
        }
        // Only the newest: each one holds all that was read before it.
        if let Some(snap) = rx.try_iter().last() {
            app.take(snap);
        }
        app.receive();
        app.receive_answers(&refresh_tx);
        if app.demo.is_none() {
            app.report_status(terminal.backend_mut())?;
        }
        terminal.draw(|f| rail::draw(&app, f))?;
        // Poll faster while something loads, so it shows the moment it is read.
        let waited = app.setup_rx.is_some() || (app.view == View::Issues && app.issues.loading());
        let tick = if waited || app.panel.busy() || app.todo.busy() || app.sending.busy() {
            50
        } else {
            250
        };
        if !event::poll(Duration::from_millis(tick))? {
            continue;
        }
        let key = match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => key,
            Event::Mouse(m) => match app.mouse(m) {
                Some(key) => key,
                None => continue,
            },
            // A resize redraws from what was read: nothing is read again,
            // and no decision waiting on the owner is reloaded.
            _ => continue,
        };
        match app.key(key, &refresh_tx) {
            Step::Continue => {}
            Step::Quit => return Ok(()),
            Step::Edit(file) => {
                app.message = app.memory.edit(file, |path| edit_file(terminal, path));
            }
        }
    }
}

impl App {
    /// The board over the demo house: `demo`'s project, or every project
    /// when `all`. Nothing is read from kitchn's home and nothing is
    /// started; actions say what they would do.
    fn demo(demo: &Rc<demo::Demo>, all: bool) -> Self {
        let mut app = Self::blank((!all).then_some(demo::PROJECT));
        app.demo = Some(Rc::clone(demo));
        app.zone = crate::usage::Zone::utc();
        // As the live board: issues and memory belong to one project; the
        // all-projects board reads neither, and its Setup is the global one.
        if !all {
            app.issues.take(demo.issues.clone());
            app.memory = demo.memory_tab();
        }
        app.setup = Some(demo.setup_form((!all).then_some(demo::PROJECT)));
        app.take(if all {
            demo.all.clone()
        } else {
            demo.snap.clone()
        });
        app.receive_now();
        app
    }

    /// Reads at once the detail the focus asked for: the demo's, which
    /// reads nothing.
    fn receive_now(&mut self) {
        if self.demo.is_some()
            && let Some(w) = self.panel.wanted.take()
        {
            self.read_detail(w);
        }
    }
}

/// `kitchn board --demo`: the board over a made-up house of two projects,
/// to look at and try. Keys move and switch views as on the live board;
/// an action only says what it would do. Nothing is read from kitchn's
/// home and nothing is started.
///
/// # Errors
/// When the demo's own folder cannot be written, or the terminal drawn on.
pub fn run_demo() -> Result<()> {
    crate::util::freeze_clock(Some(demo::NOW_SECS));
    let demo = Rc::new(demo::Demo::new()?);
    let app = App::demo(&demo, false);
    in_terminal(app)
}

/// `kitchn board [PROJECT]`: one project's board, or every project's.
pub fn run(project: Option<String>) -> Result<()> {
    if let Some(p) = &project {
        let known = known_projects(&Home::from_env()?);
        if !known.contains(p) {
            anyhow::bail!(
                "no project {p}; known: {}",
                if known.is_empty() {
                    "none".into()
                } else {
                    known.join(", ")
                }
            );
        }
    }
    if let Some(p) = &project {
        // kitchn's own board pane says so ([`crate::board_keep`]).
        crate::board_keep::spawn_board_beat(Home::from_env()?, p.clone());
    }
    in_terminal(App::new(project))
}

/// Runs `app` in the terminal, with mouse clicks and the wheel, and puts
/// the terminal back after.
fn in_terminal(app: App) -> Result<()> {
    let demo = app.demo.is_some();
    let scope = app.scope.clone();
    let mut terminal = ratatui::init();
    // Clicks and the wheel. Terminals still select text with Shift (or
    // Option) held while dragging.
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::event::EnableMouseCapture
    );
    let result = event_loop(&mut terminal, app);
    // No read of a closed board runs on.
    scope.close();
    // Nothing shows on a closed board: Rex's badge goes back to idle.
    let idle = if demo {
        Ok(())
    } else {
        BoardStatus::Idle
            .report(terminal.backend_mut())
            .context("reporting the board idle to Rex")
    };
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::event::DisableMouseCapture
    );
    ratatui::restore();
    result.and(idle)
}

fn focus(block: &str) -> String {
    // The full path: a board pane's PATH may not hold `rex`.
    let cli = RexCli::from_env();
    let Ok(pane) = kitchn_core::BlockId::new(block) else {
        return "it has no tab".into();
    };
    let json = |args: &[&str]| -> Option<serde_json::Value> {
        let out = cli.command_for(block).ok()?.args(args).output().ok()?;
        out.status
            .success()
            .then(|| serde_json::from_slice(&out.stdout).ok())
            .flatten()
    };
    let Some(info) = json(&["block", "inspect", "-s", block, block, "--json"]) else {
        return "its tab is gone".into();
    };
    // Focus the pane within its tab, then bring that tab up in the app.
    let _ = cli
        .command_for(block)
        .map(|mut rex| rex.args(["focus", "-s", block, block]).output());
    let session = info
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let window = info
        .pointer("/block/window_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    // Every app connected (a Mac and a phone) shows the tab: kitchn cannot
    // tell which one the owner is looking at, and stopping at the first
    // left the other where it was.
    let apps = cli.app_clients(&pane).unwrap_or_default();
    let shown = apps
        .iter()
        .filter(|app| {
            cli.command_for(block).is_ok_and(|mut rex| {
                rex.args([
                    "-C",
                    app,
                    "do",
                    "session.select",
                    &format!("session_id={session}"),
                    &format!("window_id={window}"),
                ])
                .output()
                .is_ok_and(|o| o.status.success())
            })
        })
        .count();
    if shown > 0 {
        String::new()
    } else {
        "focused in Rex, but the app did not switch: turn on Remote Control in Rex Settings › General".into()
    }
}

/// Where a project is hosted, from its sous-chef's record: found again and
/// saved when the record is git only or has none recorded yet, so a
/// project once seen as git only gets its code host without a step.
fn hosting(home: &Home, project: &str) -> Hosting {
    let Some(meta) = crate::sous::refresh_host(home, project).ok().flatten() else {
        return Hosting::default();
    };
    if meta.repo.starts_with(crate::workspace::PREFIX) {
        return Hosting {
            note: Some(format!(
                "a workspace of {} repositories, each with its own code host",
                crate::workspace::members(&meta.root).len()
            )),
            source: None,
        };
    }
    let host = crate::code_host::CodeHost::from_repo(&meta.repo, crate::account::gh_program());
    Hosting::of(&host, meta.detected.as_ref())
}

/// What the Setup tab says of a project's code host.
#[derive(Debug, Default, PartialEq, Eq)]
struct Hosting {
    /// Where it is hosted, when not on GitHub, with why it has no code
    /// host and the fix: shown instead of gh's accounts.
    note: Option<String>,
    /// Where a GitHub host was found, when an SSH alias names it.
    source: Option<String>,
}

impl Hosting {
    fn of(host: &crate::code_host::CodeHost, found: Option<&crate::remote_host::Detected>) -> Self {
        use crate::code_host::CodeHost;
        let alias = found.and_then(crate::remote_host::Detected::alias);
        match host {
            CodeHost::GitHub { .. } => Self {
                note: None,
                source: alias.and(found).map(crate::remote_host::Detected::source),
            },
            CodeHost::GitLab { .. } | CodeHost::Azure(_) | CodeHost::Local { .. } => {
                let from = alias.map_or_default(|a| format!(", from the SSH alias {a}"));
                let why = found
                    .and_then(crate::remote_host::Detected::reason)
                    .map_or_default(|w| format!(". {w}"));
                Self {
                    note: Some(format!("{}{from}{why}", host.describe())),
                    source: None,
                }
            }
        }
    }
}

/// How far the project's checkout is behind origin, as last fetched (the
/// board fetches nothing): what `kitchn new` would offer, or why not.
fn checkout_note(home: &Home, project: &str) -> Option<String> {
    let root = crate::sous::Sous::new(home, project).meta()?.root;
    let s = crate::sync::standing(&root, false).ok()??;
    let line = s.line()?;
    Some(match s.refusal() {
        None => format!("{line}: kitchn new offers a fast-forward on the board"),
        Some(why) => format!("{line}; no fast-forward: {why}"),
    })
}

/// The Setup tab's form: this project's overrides, or the global settings.
fn setup_form(project: Option<&str>) -> crate::setup_tui::Form {
    let home = Home::from_env().unwrap_or_else(|_| Home::new("/"));
    let global = kitchn_core::Config::read(&home).unwrap_or_default();
    let shown = project.map_or_else(|| global.clone(), |p| global.for_project(p));
    let hosting = project.map_or_default(|p| hosting(&home, p));
    let (accounts, unread) = match crate::account::accounts(&home) {
        Ok(all) => (all, None),
        Err(e) => (Vec::new(), Some(format!("{e:#}"))),
    };
    let mut form = crate::setup_tui::Form::new(
        &shown,
        &crate::setup::tool_checks(),
        home.root(),
        true,
        &accounts,
        project,
    )
    .hosted_on(hosting.note)
    .found_at(hosting.source)
    .checkout(project.and_then(|p| checkout_note(&home, p)))
    .under(&global.stations)
    .against(&global)
    .models(crate::models::Catalog::read())
    .embedded();
    if let Some(why) = unread {
        form.set_error(why);
    }
    form
}

/// What the board says once `kitchn cook` ends: the tab it opened, or why not.
/// The message line after `kitchn adopt`: the task and its next step, or
/// why it failed.
fn adopt_outcome(pr: u64, ok: bool, stdout: &str, stderr: &str) -> String {
    if !ok {
        return format!(
            "PR #{pr} not adopted: {}",
            failure(stderr, "kitchn adopt failed")
        );
    }
    match stdout.lines().find_map(|l| l.split_once('\t')) {
        Some((id, _)) => {
            format!("PR #{pr} is task {id}: kitchn adopt {pr} --start starts its cook")
        }
        None => format!("PR #{pr} adopted"),
    }
}

fn cook_outcome(ok: bool, stdout: &str, stderr: &str) -> String {
    if ok {
        let id = stdout.split('\t').next().unwrap_or_default().trim();
        return format!("cook started: {id}; it shows here in a moment");
    }
    format!("not started: {}", failure(stderr, "kitchn cook failed"))
}

/// Why a kitchn command failed: the last line it wrote, without its prefix.
fn failure<'a>(stderr: &'a str, otherwise: &'a str) -> &'a str {
    stderr
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(otherwise)
        .trim()
        .trim_start_matches("kitchn: ")
        .trim_start_matches("Error: ")
}

/// Runs `kitchn answer --by owner --q N`, and says how it went: `Ok` only
/// when it printed its success line (a warning it gave is said too);
/// `Err` when it did not, and the question is then not delivered. What it
/// waits for meanwhile, as it says on its stderr, goes to `waits`.
fn send_answer(
    task: &str,
    n: u32,
    text: &str,
    waits: &sending::Waits<'_>,
) -> std::result::Result<String, String> {
    use crate::steps::{self, Step};
    use std::os::unix::process::CommandExt as _;
    let question = steps::question(task, Some(n));
    steps::note(Step::BoardKey, 0, &question);
    let began = std::time::Instant::now();
    let exe = std::env::current_exe().map_or_else(|_| "kitchn".into(), |p| p.display().to_string());
    let mut answer = Command::new(exe);
    answer
        .args(answer_args(task, n, text))
        .env(crate::ask::ON_BOARD, "1")
        // The board is its pane's own program: when it quits, the terminal
        // hangs up on its process group, and the answer must still arrive.
        // It does once `kitchn answer` has traced the board as its parent:
        // when the board quits before that, the answer is refused unseen and
        // its question stays open.
        .process_group(0);
    let ran = run_heard(&mut answer, waits);
    steps::note(Step::BoardSent, steps::millis(began), &question);
    match ran {
        Ok((ok, stdout, stderr)) => answer_outcome(ok, &stdout, &stderr),
        Err(e) => Err(format!("not sent: {e}")),
    }
}

/// Runs `answer` to its end: whether it succeeded, its stdout and its
/// stderr. A line there that says what it waits for ([`crate::steps`]) goes
/// to `waits` as it comes, and is left out of what is returned.
fn run_heard(
    answer: &mut Command,
    waits: &sending::Waits<'_>,
) -> std::io::Result<(bool, String, String)> {
    use crate::steps::{WAIT_OVER, WAITING_FOR};
    use std::io::{BufRead as _, Read as _};
    use std::process::Stdio;
    let mut child = answer
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let (stdout, stderr) = std::thread::scope(|s| {
        // Both read at once: neither pipe fills while the other is read.
        let stdout = s.spawn(move || {
            let mut all = Vec::new();
            out.map_or(Ok(0), |mut out| out.read_to_end(&mut all))
                .map(|_| all)
        });
        let mut rest = String::new();
        let mut line = Vec::new();
        if let Some(err) = err {
            let mut err = std::io::BufReader::new(err);
            while err.read_until(b'\n', &mut line)? > 0 {
                let said = String::from_utf8_lossy(&line);
                if let Some(why) = said.trim_end().strip_prefix(WAITING_FOR) {
                    waits(Some(why));
                } else if said.trim_end() == WAIT_OVER {
                    waits(None);
                } else {
                    rest.push_str(&said);
                }
                line.clear();
            }
        }
        let stdout = stdout
            .join()
            .map_err(|_| std::io::Error::other("reading its output failed"))??;
        std::io::Result::Ok((String::from_utf8_lossy(&stdout).into_owned(), rest))
    })?;
    Ok((child.wait()?.success(), stdout, stderr))
}

/// `kitchn answer`'s arguments: the task and the answer after `--`, so an
/// answer such as `--help` is an answer, not an option.
fn answer_args(task: &str, n: u32, text: &str) -> Vec<String> {
    let n = n.to_string();
    ["answer", "--by", "owner", "--q", &n, "--", task, text]
        .map(str::to_owned)
        .to_vec()
}

/// What the board says once `kitchn answer` ends; see [`send_answer`].
fn answer_outcome(ok: bool, stdout: &str, stderr: &str) -> std::result::Result<String, String> {
    let said = stdout.lines().find(|l| l.starts_with("answered "));
    let waits = stdout
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with(crate::ask::WAITING));
    match (ok, said) {
        (true, Some(line)) => {
            if let Some(waits) = waits {
                return Ok(format!("{waits} ({line})"));
            }
            let warning = stderr
                .lines()
                .rev()
                .find_map(|l| l.trim().strip_prefix("warning: "));
            Ok(warning.map_or_else(
                || format!("sent: {line}"),
                |w| format!("sent: {line} (but {w})"),
            ))
        }
        (true, None) => Err("not sent: kitchn answer did not say it answered".to_owned()),
        (false, _) => Err(format!(
            "not sent: {}",
            failure(stderr, "kitchn answer failed")
        )),
    }
}

/// Opens `path` in `$EDITOR` (else vi), handing it the terminal; an error
/// says why the editor did not finish.
fn edit_file(terminal: &mut DefaultTerminal, path: &Path) -> std::result::Result<(), String> {
    use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
    let editor = std::env::var("EDITOR")
        .ok()
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| "vi".into());
    let mut words = editor.split_whitespace();
    let program = words.next().unwrap_or("vi");
    let _ = ratatui::crossterm::execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    let status = Command::new(program).args(words).arg(path).status();
    *terminal = ratatui::init();
    let _ = ratatui::crossterm::execute!(std::io::stdout(), EnableMouseCapture);
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{program} ended with {s}")),
        Err(e) => Err(format!("could not run {program}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::{Agent, TaskId};

    #[test]
    fn the_rail_shows_each_sous_chef_as_souschef_list_does_unknown_included() {
        // block:1 runs eu's agent (its own record says pid 5); block:2 a
        // program with no record; block:3 a restored shell where shop's
        // agent last recorded itself; block:4 nothing Rex can describe.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let rex = crate::test_rex::script(
            tmp.path(),
            concat!(
                "  *block:1*process) echo '{\"foreground\":{\"pid\":5,\"name\":\"claude\"}}'; exit 0 ;;\n",
                "  *block:2*process) echo '{\"foreground\":{\"pid\":9,\"name\":\"vim\"}}'; exit 0 ;;\n",
                "  *block:3*process) echo '{\"child\":{\"pid\":7,\"name\":\"login\"},\"foreground\":{\"pid\":8,\"name\":\"zsh\",\"argv0\":\"-zsh\"}}'; exit 0 ;;\n",
                "  *) exit 4 ;;",
            ),
        );
        crate::test_rex::agent_said(&home, "eu", "block:1");
        crate::test_rex::agent_said(&home, "cafe", "block:3");
        for (name, block) in [
            ("eu", "block:1"),
            ("shop", "block:2"),
            ("cafe", "block:3"),
            ("deli", "block:4"),
        ] {
            let s = crate::sous::Sous::new(&home, name);
            s.save(&crate::sous::SousMeta {
                name: name.into(),
                block: kitchn_core::BlockId::new(block).ok(),
                ..crate::sous::SousMeta::default()
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let rail: Vec<(String, Option<bool>)> = snapshot(&home, &rex, None)
            .sous
            .into_iter()
            .map(|r| (r.name, r.alive))
            .collect();
        for (name, alive) in &rail {
            let block = crate::sous::Sous::new(&home, name)
                .meta()
                .and_then(|m| m.block);
            let listed = crate::board_keep::agent(&rex, &home, name, block.as_ref()).alive();
            assert_eq!(*alive, listed, "{name}");
        }
        assert_eq!(
            rail,
            [
                ("cafe".to_owned(), Some(false)),
                ("deli".to_owned(), None),
                ("eu".to_owned(), Some(true)),
                ("shop".to_owned(), None),
            ]
        );
        // The rail draws each as it is: unknown is no ●.
        let dots: Vec<&str> = rail.iter().map(|(_, a)| rail::sous_dot(*a)).collect();
        assert_eq!(dots, ["○", "?", "●", "?"]);
    }

    use super::snapshots;

    #[test]
    fn a_gardeners_or_drafters_approval_request_waits_on_the_owner() {
        for role in ["gardener", "drafter"] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = Home::new(tmp.path());
            let mut meta: TaskMeta = serde_json::from_value(serde_json::json!({
                "id": "shop-w", "role": role, "repo": "acme/shop", "root": "/r/shop",
                "agent": "claude", "block": "block:1"
            }))
            .unwrap_or_else(|e| unreachable!("{e}"));
            home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
            kitchn_core::ask(
                &home,
                &mut meta,
                kitchn_core::Asking::text("Which base?"),
                "t1",
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
            crate::approval::testing::asked(
                &home,
                &mut meta,
                &["create issue \"Export\"".into()],
                serde_json::json!({"issues": ["Export"]}),
            );
            let rows: Vec<QuestionRow> = kitchn_core::questions(&home, &meta.id)
                .iter()
                .map(|q| worker_row(&home, q, role.to_owned()))
                .collect();
            let to_owner: Vec<(u32, bool)> = rows.iter().map(|r| (r.n, r.to_owner)).collect();
            assert_eq!(to_owner, [(1, false), (2, true)], "{role}");
        }
    }

    fn task(root: &str) -> TaskMeta {
        TaskMeta {
            id: TaskId::new("p-i1").unwrap_or_else(|e| unreachable!("{e}")),
            role: Role::Cook,
            repo: "o/p".into(),
            root: root.into(),
            worktree: None,
            agent: Agent::Claude,
            window: None,
            block: None,
            issue: Some(1),
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    fn row(id: &str, state: TaskState, is_cook: bool) -> TaskRow {
        TaskRow {
            id: id.into(),
            repo: "eu".into(),
            what: format!("cook {id}"),
            agent: "claude".into(),
            state,
            inspection: String::new(),
            detail: format!("david/{id}-branch"),
            block: None,
            is_cook,
            stage: String::new(),
            stage_color: Color::Gray,
            step: None,
            title: String::new(),
            brief: None,
            ping: None,
            heard: None,
            outcome: None,
            branch: None,
            pr: None,
            waiting: None,
            ready: None,
            stand: None,
            settled: false,
            aside: None,
            cause: None,
            read: StateRead::Read,
            paused: None,
        }
    }

    #[test]
    fn a_cooks_detail_counts_its_review_and_stays_as_it_was_without_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-i7", "role": "cook", "repo": "acme/shop", "root": "/r",
            "agent": "claude", "pr": 12}))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let before = detail(&home, &meta);
        assert!(!before.contains("review:"), "{before}");
        let dir = home.task_dir(&meta.id);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let point = serde_json::json!({"n": 1, "id": "T1", "latest": "C1", "url": "",
            "place": {"kind": "review"}, "said": [], "resolved": false,
            "decision": {"kind": "asks"}});
        let record = serde_json::json!({"pr": 12, "points": [point]});
        std::fs::write(dir.join("review.json"), record.to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
        let after = detail(&home, &meta);
        assert!(after.contains("review: 1 point, 1 asks you"), "{after}");
    }

    #[test]
    fn an_unreadable_branch_says_so_in_the_detail() {
        let (_house, mut app) = demo_board(false);
        // #33 is in review; its branch now cannot be read.
        if let Some(r) = app
            .snap
            .as_mut()
            .and_then(|s| s.tasks.iter_mut().find(|r| r.id == "acme-i33"))
        {
            r.waiting = Some(Waiting::Unreadable);
        }
        // In Needs you now, so the default list shows it.
        focus_task(&mut app, "acme-i33");
        let lines = screen(&app, 120, 36);
        crate::util::freeze_clock(None);
        assert!(
            lines.iter().any(|l| l.contains("▌! #33   upgrade tokio")),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("branch unreadable")),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_started_cook_names_its_task() {
        assert_eq!(
            cook_outcome(true, "en-i3\tblock:1\t/w\n", ""),
            "cook started: en-i3; it shows here in a moment"
        );
    }

    #[test]
    fn an_adoption_names_its_task_or_why_it_was_refused() {
        assert_eq!(
            adopt_outcome(77, true, "shop-pr77\t-\t/w\nnext: …\n", ""),
            "PR #77 is task shop-pr77: kitchn adopt 77 --start starts its cook"
        );
        assert_eq!(
            adopt_outcome(
                60,
                false,
                "",
                "Error: PR #60 is closed: only an open pull request can be adopted\n"
            ),
            "PR #60 not adopted: PR #60 is closed: only an open pull request can be adopted"
        );
        assert_eq!(
            adopt_outcome(60, false, "", ""),
            "PR #60 not adopted: kitchn adopt failed"
        );
    }

    #[test]
    fn a_refused_cook_says_why() {
        assert_eq!(
            cook_outcome(false, "", "warning\nError: issue #9 is not open\n"),
            "not started: issue #9 is not open"
        );
        assert_eq!(
            cook_outcome(false, "", ""),
            "not started: kitchn cook failed"
        );
    }

    #[test]
    fn a_ping_loses_its_task_tag() {
        assert_eq!(
            crate::board_detail::without_tag("i100: suites green"),
            "suites green"
        );
        assert_eq!(
            crate::board_detail::without_tag("#111: committed"),
            "committed"
        );
        assert_eq!(
            crate::board_detail::without_tag("Note: keep this"),
            "Note: keep this"
        );
        assert_eq!(crate::board_detail::without_tag(""), "");
    }

    #[test]
    fn branches_read_as_titles() {
        assert_eq!(
            branch_title("david/coordinator-board-a-proposal"),
            "coordinator board a proposal"
        );
        assert_eq!(branch_title("plain_name"), "plain name");
        assert_eq!(branch_title(""), "");
    }

    #[test]
    fn the_board_passes_an_answer_after_a_double_dash() {
        use clap::Parser as _;
        let args = answer_args("eu-sous", 33, "--help");
        let parsed = crate::Cli::try_parse_from(std::iter::once("kitchn".to_owned()).chain(args));
        let Ok(crate::Cli {
            command:
                crate::Command::Answer(crate::AnswerFlags {
                    question, id, text, ..
                }),
            ..
        }) = parsed
        else {
            unreachable!("not an answer: {parsed:?}")
        };
        assert_eq!(
            (question, id.as_str(), text.as_str()),
            (Some(33), "eu-sous", "--help")
        );
    }

    #[test]
    fn only_the_success_line_counts_as_sent() {
        assert_eq!(
            answer_outcome(true, "answered the sous-chef Q33\n", ""),
            Ok("sent: answered the sous-chef Q33".to_owned())
        );
        assert_eq!(
            answer_outcome(
                true,
                "answered eu-i3 Q1\n",
                "warning: the sous-chef did not get it: its tab is closed\n"
            ),
            Ok(
                "sent: answered eu-i3 Q1 (but the sous-chef did not get it: its tab is closed)"
                    .to_owned()
            )
        );
        assert_eq!(
            answer_outcome(
                true,
                "answered Q33 of the sous-chef: yes\n  waiting to deliver: the pane shows a dialog\n",
                ""
            ),
            Ok(
                "waiting to deliver: the pane shows a dialog (answered Q33 of the sous-chef: yes)"
                    .to_owned()
            ),
            "recorded, not typed: the board does not ask for a command"
        );
        assert_eq!(
            answer_outcome(true, "Usage: kitchn answer [OPTIONS] <ID> <TEXT>\n", ""),
            Err("not sent: kitchn answer did not say it answered".to_owned())
        );
        assert_eq!(
            answer_outcome(false, "", "kitchn: Q33 is already answered: yes\n"),
            Err("not sent: Q33 is already answered: yes".to_owned())
        );
    }

    #[test]
    fn board_filters_by_checkout_folder() {
        let m = task("/Users/x/dev/crabnebula/eu-fstp");
        assert!(on_board(Some("eu-fstp"), &m));
        assert!(!on_board(Some("solar-mesa"), &m));
        assert!(on_board(None, &m));
    }

    #[test]
    fn task_without_folder_name_matches_no_project() {
        assert!(!on_board(Some("eu-fstp"), &task("/")));
    }

    #[test]
    fn a_written_cook_shows_its_title_never_a_question_mark() {
        let mut m = task("/w/p");
        assert_eq!(what(&m), "cook #1");
        m.issue = None;
        assert_eq!(what(&m), "cook · p-i1");
        m.branch = Some("david/fix-the-login-page".into());
        assert_eq!(what(&m), "cook · fix the login page");
    }

    /// A question from the sous-chef to the owner, about `about`.
    fn to_owner(n: u32, about: Option<&str>) -> QuestionRow {
        QuestionRow {
            task: "eu-sous".into(),
            who: "sous-chef · eu".into(),
            n,
            asked_at: "2026-12-17T10:00:00Z".into(),
            text: format!("question {n}? (yes / no)"),
            answer: None,
            options: vec!["yes".into(), "no".into()],
            notes: Vec::new(),
            why: None,
            parsed: true,
            action: None,
            about: about.map(str::to_owned),
            push: None,
            to_owner: true,
        }
    }

    fn snap_of(tasks: Vec<TaskRow>, questions: usize) -> Snapshot {
        Snapshot {
            tasks,
            questions: (1..=questions)
                .map(|n| to_owner(u32::try_from(n).unwrap_or(u32::MAX), None))
                .collect(),
            ..Snapshot::default()
        }
    }

    fn ids(items: &[Item<'_>]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i.id() {
                ItemId::Task(id) => id,
                ItemId::Question { n, .. } => format!("Q{n}"),
            })
            .collect()
    }

    #[test]
    fn needs_you_lists_each_question_and_each_task_waiting_on_the_owner() {
        let house = demo::house();
        let acme = &house.snap;
        // Q3 asks about acme-i35's push; the push itself waits too.
        assert_eq!(
            ids(&acme.items(Show::NeedsYou, "")),
            ["Q3", "acme-i39", "acme-i35"]
        );
        assert_eq!(acme.needs_you(), 3);
        // A cook's question to its sous-chef is not the owner's to answer.
        assert!(!ids(&acme.items(Show::NeedsYou, "")).contains(&"Q1".to_owned()));
        assert_eq!(acme.status(), BoardStatus::NeedsOwner);
        // Nothing open: nothing needs the owner.
        assert_eq!(Snapshot::default().needs_you(), 0);
    }

    #[test]
    fn a_task_keeps_its_own_lane_whatever_a_question_says() {
        let mut waiting = row("eu-i5", TaskState::Done, true);
        waiting.waiting = Some(Waiting::Push(2));
        waiting.step = Some(crate::board_detail::Stage::Ready);
        let mut push = to_owner(4, Some("eu-i5"));
        push.action = Some(kitchn_core::AskAction::Push);
        let asked = Snapshot {
            tasks: vec![waiting.clone()],
            questions: vec![push],
            ..Snapshot::default()
        };
        // The pending push stays under Needs you beside the question.
        assert_eq!(ids(&asked.items(Show::NeedsYou, "")), ["Q4", "eu-i5"]);
        // So it does whatever other question names the cook.
        let mut notes = to_owner(6, Some("eu-i5"));
        notes.action = Some(kitchn_core::AskAction::Decision);
        let other = Snapshot {
            questions: vec![notes],
            ..asked.clone()
        };
        assert_eq!(ids(&other.items(Show::NeedsYou, "")), ["Q6", "eu-i5"]);
        // A failure shows under Needs you whatever was asked about it.
        let mut failed = waiting.clone();
        failed.state = TaskState::Failed;
        failed.step = Some(crate::board_detail::Stage::Failed);
        let snap = Snapshot {
            tasks: vec![failed],
            ..asked.clone()
        };
        assert_eq!(ids(&snap.items(Show::NeedsYou, "")), ["Q4", "eu-i5"]);
        assert_eq!(snap.status(), BoardStatus::NeedsOwner);
        // An answered question never hides its task.
        let mut answered = to_owner(4, Some("eu-i5"));
        answered.to_owner = false;
        let read = Snapshot {
            answered: vec![answered],
            ..snap_of(vec![waiting], 0)
        };
        assert_eq!(ids(&read.items(Show::NeedsYou, "")), ["eu-i5"]);
        // Answered on the (demo) board: the question goes, the cook stays
        // until its sous-chef acts on the answer.
        let (_house, mut app) = demo_board(false);
        app.take(asked.clone());
        press(&mut app, KeyCode::Enter);
        screen(&app, 120, 36);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message, "demo: would answer Q4 with: yes");
        assert_eq!(ids(&app.items()), ["eu-i5"]);
        // A read from before the answer lists Q4 again: it stays answered.
        app.take(asked);
        assert_eq!(ids(&app.items()), ["eu-i5"]);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn the_lanes_follow_the_filter_and_the_search() {
        let tasks = vec![
            row("a", TaskState::Working, true),
            row("c", TaskState::Blocked("question".into()), false),
            row("d", TaskState::Done, false),
            row("e", TaskState::Failed, true),
        ];
        let snap = snap_of(tasks, 1);
        // c asks its sous-chef: it works, the owner is not asked.
        assert_eq!(ids(&snap.items(Show::Active, "")), ["Q1", "e", "a", "c"]);
        assert_eq!(ids(&snap.items(Show::NeedsYou, "")), ["Q1", "e"]);
        assert_eq!(snap.items(Show::Everything, "").len(), 5);
        assert_eq!(ids(&snap.items(Show::Everything, "D-BRANCH")), ["d"]);
        assert_eq!(ids(&snap.items(Show::Everything, "question 1")), ["Q1"]);
        assert!(snap.items(Show::Everything, "nothing like it").is_empty());
        assert!(Snapshot::default().items(Show::Active, "").is_empty());
        assert_eq!(Show::Active.next(), Show::NeedsYou);
        assert_eq!(Show::Everything.next(), Show::Active);
    }

    #[test]
    fn tabs_cycle_both_ways() {
        assert_eq!(View::Tasks.next(), View::Issues);
        assert_eq!(View::Issues.next(), View::Questions);
        assert_eq!(View::Questions.next(), View::Todo);
        assert_eq!(View::Todo.next(), View::Jobs);
        assert_eq!(View::Jobs.next(), View::Memory);
        assert_eq!(View::Memory.next(), View::Setup);
        assert_eq!(
            View::Tasks.next().next().next().next().next().next().next(),
            View::Tasks
        );
        assert_eq!(View::Tasks.previous(), View::Setup);
        assert_eq!(View::Setup.previous(), View::Memory);
        assert_eq!(View::Memory.previous(), View::Jobs);
        assert_eq!(View::Jobs.previous(), View::Todo);
        assert_eq!(View::Todo.previous(), View::Questions);
        assert_eq!(View::Questions.previous(), View::Issues);
    }

    #[test]
    fn the_status_follows_what_needs_the_owner_then_work() {
        let working = || row("a", TaskState::Working, true);
        assert_eq!(snap_of(vec![], 0).status(), BoardStatus::Idle);
        assert_eq!(
            snap_of(vec![row("d", TaskState::Done, false)], 0).status(),
            BoardStatus::Idle
        );
        assert_eq!(snap_of(vec![working()], 0).status(), BoardStatus::Working);
        assert_eq!(
            snap_of(vec![row("s", TaskState::Starting, true)], 0).status(),
            BoardStatus::Working
        );
        assert_eq!(
            snap_of(vec![working(), row("e", TaskState::Failed, true)], 0).status(),
            BoardStatus::NeedsOwner
        );
        assert_eq!(
            snap_of(vec![working()], 1).status(),
            BoardStatus::NeedsOwner
        );
        // A cook asking its sous-chef works; the owner is not asked.
        assert_eq!(
            snap_of(
                vec![row("c", TaskState::Blocked("question".into()), true)],
                0
            )
            .status(),
            BoardStatus::Working
        );
    }

    #[test]
    fn a_working_inspection_of_a_finished_cook_is_work() {
        let snap = Snapshot {
            folded_working: true,
            ..snap_of(vec![row("d", TaskState::Done, false)], 0)
        };
        assert_eq!(snap.status(), BoardStatus::Working);
    }

    #[test]
    fn the_status_is_reported_once_per_change_and_not_before_a_snapshot() {
        let mut app = App::blank(Some("eu"));
        let mut out = Vec::new();
        assert!(app.report_status(&mut out).is_ok());
        assert!(out.is_empty(), "nothing is known before the first snapshot");

        app.take(snap_of(vec![row("a", TaskState::Working, true)], 0));
        assert!(app.report_status(&mut out).is_ok());
        assert!(app.report_status(&mut out).is_ok());
        assert_eq!(out, BoardStatus::Working.sequence().into_bytes());

        app.take(snap_of(vec![row("a", TaskState::Working, true)], 1));
        out.clear();
        assert!(app.report_status(&mut out).is_ok());
        assert_eq!(out, BoardStatus::NeedsOwner.sequence().into_bytes());

        app.take(snap_of(vec![], 0));
        out.clear();
        assert!(app.report_status(&mut out).is_ok());
        assert_eq!(out, BoardStatus::Idle.sequence().into_bytes());
    }

    /// The demo board of `acme` (or of every project), its clock frozen.
    fn demo_board(all: bool) -> (Rc<demo::Demo>, App) {
        crate::util::freeze_clock(Some(demo::NOW_SECS));
        let house = Rc::new(demo::house());
        let app = App::demo(&house, all);
        (house, app)
    }

    /// The board drawn at `width` x `height`, one line per row.
    fn screen(app: &App, width: u16, height: u16) -> Vec<String> {
        snapshots::frame_text(width, height, |f| rail::draw(app, f))
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn press(app: &mut App, code: KeyCode) -> Step {
        snapshots::press(app, code)
    }

    /// Focuses task `id` on the list.
    fn focus_task(app: &mut App, id: &str) {
        app.focus = Some(ItemId::Task(id.into()));
        app.settle_focus();
        app.receive_now();
    }

    /// The keys a bar entry stands for: a range of digits by its last.
    fn codes(glyph: &str) -> Vec<KeyEvent> {
        let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
        match glyph {
            "⏎" => vec![plain(KeyCode::Enter)],
            "esc" => vec![plain(KeyCode::Esc)],
            "⇥" => vec![plain(KeyCode::Tab)],
            "pgdn" => vec![plain(KeyCode::PageDown)],
            "pgup" => vec![plain(KeyCode::PageUp)],
            "↑↓" => vec![plain(KeyCode::Down), plain(KeyCode::Up)],
            g if g.starts_with('⌃') => g
                .chars()
                .last()
                .map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
                .into_iter()
                .collect(),
            g if g.starts_with("1-") => g
                .chars()
                .last()
                .map(|c| plain(KeyCode::Char(c)))
                .into_iter()
                .collect(),
            g => g
                .chars()
                .next()
                .map(|c| plain(KeyCode::Char(c)))
                .into_iter()
                .collect(),
        }
    }

    #[test]
    fn every_key_on_the_bar_acts_on_what_is_focused() {
        // Each state the Tasks view can be in, made afresh for each key.
        type Make = fn(&mut App);
        let states: [(&str, Make); 12] = [
            ("a to-do", |app| app.switch(View::Todo)),
            ("the done to-dos too", |app| {
                app.switch(View::Todo);
                press(app, KeyCode::Char('h'));
            }),
            ("a new to-do", |app| {
                app.switch(View::Todo);
                press(app, KeyCode::Char('a'));
                press(app, KeyCode::Char('x'));
            }),
            ("a question", |_| {}),
            ("a task with a brief", |app| focus_task(app, "acme-i41")),
            // Drawn once so it knows its page, then a row down.
            ("an open brief", |app| {
                focus_task(app, "acme-i41");
                press(app, KeyCode::Char('b'));
                screen(app, 120, 36);
                press(app, KeyCode::Down);
            }),
            ("a task", |app| focus_task(app, "acme-i37")),
            ("a task with a PR", |app| focus_task(app, "acme-pr118")),
            ("an opened task", |app| {
                focus_task(app, "acme-i37");
                press(app, KeyCode::Enter);
            }),
            ("the confirm box", |app| {
                press(app, KeyCode::Enter);
            }),
            ("a search", |app| {
                press(app, KeyCode::Char('/'));
                press(app, KeyCode::Char('x'));
            }),
            ("a new cook", |app| {
                press(app, KeyCode::Char('n'));
                press(app, KeyCode::Char('x'));
            }),
        ];
        for (name, make) in states {
            let (_house, mut app) = demo_board(false);
            make(&mut app);
            let listed = crate::board_keys::keys(app.mode());
            assert!(!listed.is_empty(), "{name}: no keys");
            for k in listed {
                let (_house, mut app) = demo_board(false);
                make(&mut app);
                let before = screen(&app, 120, 36);
                let mut acted = false;
                for key in codes(k.glyph()) {
                    let (refresh, _) = mpsc::channel();
                    let quit = matches!(app.key(key, &refresh), Step::Quit);
                    app.receive_now();
                    acted |= quit || screen(&app, 120, 36) != before;
                }
                assert!(acted, "{name}: {k} did nothing");
            }
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_focused_question_is_answered_in_place_once() {
        let (_house, mut app) = demo_board(false);
        assert_eq!(app.current_question().map(|q| q.n), Some(3));
        // A digit picks; Enter only opens the confirm box.
        press(&mut app, KeyCode::Char('2'));
        assert!(app.inbox.confirming().is_none());
        press(&mut app, KeyCode::Enter);
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains("Answer Q3 with: not yet"), "{text}");
        assert!(text.contains("⏎ send   esc back"), "{text}");
        // Keys that would move or switch do nothing while it is open.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.view, View::Tasks);
        assert!(app.inbox.confirming().is_some());
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message, "demo: would answer Q3 with: not yet");
        // Off the list; its cook waits under Needs you for the sous-chef.
        let snap = app.snap.as_ref().unwrap_or_else(|| unreachable!());
        assert_eq!(snap.needs_you(), 2);
        assert_eq!(
            ids(&app.items()).first().map(String::as_str),
            Some("acme-i39")
        );
        // A refresh read before the answer was recorded still lists Q3.
        let stale = demo::house().snap;
        app.take(stale);
        assert!(
            app.items()
                .iter()
                .all(|i| !matches!(i, Item::Question(q) if q.n == 3))
        );
        crate::util::freeze_clock(None);
    }

    /// The forms a phone's Return may take; each one is Enter.
    fn returns() -> [KeyEvent; 4] {
        [
            KeyEvent::new(KeyCode::Char('\r'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('\n'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        ]
    }

    #[test]
    fn every_form_of_return_opens_and_sends_like_enter() {
        for form in returns() {
            let (_house, mut app) = demo_board(false);
            let (refresh, _) = mpsc::channel();
            app.key(form, &refresh);
            assert!(app.inbox.confirming().is_some(), "{form:?} opened no box");
            screen(&app, 120, 36);
            app.key(form, &refresh);
            assert!(
                app.message.starts_with("demo: would answer Q3 with: "),
                "{form:?}: {}",
                app.message
            );
        }
        // Ctrl-J is Enter, not the j that moves down a list.
        let (_house, mut app) = demo_board(false);
        press(&mut app, KeyCode::Tab);
        let (refresh, _) = mpsc::channel();
        let before = app.selected;
        app.key(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
            &refresh,
        );
        assert_eq!(app.selected, before);
        // A plain m or j is still the letter.
        assert_eq!(
            as_enter(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)).code,
            KeyCode::Char('j')
        );
        assert_eq!(
            as_enter(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::SHIFT)).code,
            KeyCode::Char('m')
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn enter_on_a_post_question_with_nothing_picked_says_what_to_pick() {
        let (_house, mut app) = demo_board(false);
        let mut post = to_owner(14, None);
        post.options = vec!["post".into(), "edit".into(), "don't post".into()];
        post.action = Some(kitchn_core::AskAction::Post);
        app.take(Snapshot {
            questions: vec![post],
            ..Snapshot::default()
        });
        app.view = View::Questions;
        app.demo = None;
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&calls);
        app.answerer = std::sync::Arc::new(move |_, _, _, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("sent".into())
        });
        for form in returns() {
            let (refresh, _) = mpsc::channel();
            app.key(form, &refresh);
            assert_eq!(app.message, "pick post, edit or don't post first");
            assert!(app.inbox.confirming().is_none());
            assert!(!app.sending.busy());
        }
        let text = screen(&app, 120, 36).join("\n");
        assert!(
            text.contains("pick post, edit or don't post first"),
            "{text}"
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn another_message_does_not_hide_what_a_slow_answer_waits_for() {
        let (_house, mut app) = demo_board(false);
        app.demo = None;
        let (go, wait) = mpsc::channel::<()>();
        let (said, heard) = mpsc::channel::<()>();
        let ends = std::sync::Mutex::new((wait, said));
        app.answerer = std::sync::Arc::new(move |_, _, _, waits| {
            let ends = ends.lock().unwrap_or_else(|e| unreachable!("{e}"));
            waits(Some("another kitchn command to finish"));
            let _ = ends.1.send(());
            let _ = ends.0.recv();
            Ok("sent: answered Q3".into())
        });
        press(&mut app, KeyCode::Enter);
        screen(&app, 120, 36);
        press(&mut app, KeyCode::Enter);
        assert_eq!(heard.recv(), Ok(()));
        let (refresh, _) = mpsc::channel();
        app.receive_answers(&refresh);
        app.message = "cook started: acme-c9".into();
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains("cook started: acme-c9"), "{text}");
        assert!(
            text.contains("Q3 waits for another kitchn command to finish"),
            "{text}"
        );
        let _ = go.send(());
        answered(&mut app);
        let text = screen(&app, 120, 36).join("\n");
        assert!(!text.contains("waits for"), "{text}");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn what_a_slow_answer_waits_for_is_heard_as_it_comes_and_kept_out_of_its_errors() {
        let heard = std::cell::RefCell::new(Vec::new());
        let waits = |why: Option<&str>| heard.borrow_mut().push(why.map(str::to_owned));
        let mut answer = Command::new("sh");
        let script = format!(
            "echo '{}a cleanup' >&2; echo '{}' >&2; echo 'warning: odd' >&2; echo 'answered Q3'",
            crate::steps::WAITING_FOR,
            crate::steps::WAIT_OVER
        );
        let (ok, stdout, stderr) =
            run_heard(answer.args(["-c", &script]), &waits).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(*heard.borrow(), [Some("a cleanup".to_owned()), None]);
        assert_eq!(
            answer_outcome(ok, &stdout, &stderr),
            Ok("sent: answered Q3 (but odd)".into())
        );
        // One that fails after its wait still says why.
        let script = format!(
            "echo '{}a cleanup' >&2; echo 'kitchn: no' >&2; exit 1",
            crate::steps::WAITING_FOR
        );
        let mut answer = Command::new("sh");
        let (ok, stdout, stderr) =
            run_heard(answer.args(["-c", &script]), &waits).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            answer_outcome(ok, &stdout, &stderr),
            Err("not sent: no".into())
        );
        assert!(run_heard(&mut Command::new("/no/such/program"), &waits).is_err());
    }

    /// A live board, what releases its answer, and what it answered.
    type SlowBoard = (
        Rc<demo::Demo>,
        App,
        mpsc::Sender<()>,
        std::sync::Arc<std::sync::Mutex<Vec<u32>>>,
    );

    /// A live (not demo) board whose answers wait for `go` before they say
    /// `said`; the questions each call answered.
    fn slow_board(said: std::result::Result<String, String>) -> SlowBoard {
        let (house, mut app) = demo_board(false);
        app.demo = None;
        let (go, wait) = mpsc::channel::<()>();
        let wait = std::sync::Mutex::new(wait);
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&calls);
        app.answerer = std::sync::Arc::new(move |_, n, _, _| {
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(n);
            let _ = wait
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv();
            said.clone()
        });
        (house, app, go, calls)
    }

    /// Takes the answers' outcomes until one comes, for at most ten seconds:
    /// the bound is never what the test waits for.
    fn answered(app: &mut App) {
        let (refresh, _) = mpsc::channel();
        for _ in 0..1000 {
            app.receive_answers(&refresh);
            if !app.sending.busy() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_slow_answer_leaves_the_board_responsive_and_is_sent_once() {
        let (_house, mut app, go, calls) = slow_board(Ok("sent: answered Q3".into()));
        press(&mut app, KeyCode::Enter);
        screen(&app, 120, 36);
        let started = Instant::now();
        press(&mut app, KeyCode::Enter);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the key waited on the answer"
        );
        assert!(app.sending.busy());
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains("sending Q3…"), "{text}");
        // Keys still act while it is under way, and the line stays.
        press(&mut app, KeyCode::Tab);
        assert_ne!(app.view, View::Tasks);
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains("sending Q3…"), "{text}");
        // A read from before the answer lists Q3 again: it stays off, and
        // nothing sends it a second time.
        app.take(demo::house().snap);
        assert!(
            app.snap
                .as_ref()
                .is_some_and(|s| s.questions.iter().all(|q| q.n != 3))
        );
        let _ = go.send(());
        answered(&mut app);
        assert_eq!(app.status_line(), "sent: answered Q3");
        assert_eq!(
            *calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            [3]
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn answers_that_end_in_one_poll_are_all_said_failures_first() {
        let (_house, mut app) = demo_board(false);
        app.demo = None;
        // Both ended before the board read either outcome.
        app.sending
            .ended("acme-sous", 3, Ok("sent: answered Q3".into()));
        app.sending
            .ended("acme-sous", 4, Err("not sent: Q4 is closed".into()));
        let (refresh, _) = mpsc::channel();
        app.receive_answers(&refresh);
        assert!(!app.sending.busy());
        assert_eq!(
            app.status_line(),
            "not sent: Q4 is closed · sent: answered Q3"
        );
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains("not sent: Q4 is closed"), "{text}");
        assert!(text.contains("sent: answered Q3"), "{text}");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn outcomes_in_separate_polls_stay_together_until_a_key() {
        let (_house, mut app) = demo_board(false);
        app.demo = None;
        let (refresh, _) = mpsc::channel();
        app.sending
            .ended("acme-sous", 3, Ok("sent: answered Q3".into()));
        app.receive_answers(&refresh);
        assert_eq!(app.status_line(), "sent: answered Q3");
        // No key between: Q4's failure joins, first.
        app.sending
            .ended("acme-sous", 4, Err("not sent: Q4 is closed".into()));
        app.receive_answers(&refresh);
        assert_eq!(
            app.status_line(),
            "not sent: Q4 is closed · sent: answered Q3"
        );
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains("not sent: Q4 is closed"), "{text}");
        assert!(text.contains("sent: answered Q3"), "{text}");
        // A key clears them; the next outcome stands alone.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.status_line(), "");
        app.sending
            .ended("acme-sous", 5, Ok("sent: answered Q5".into()));
        app.receive_answers(&refresh);
        assert_eq!(app.status_line(), "sent: answered Q5");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn another_job_ending_keeps_the_answers_outcome_on_show() {
        let (_house, mut app) = demo_board(false);
        app.demo = None;
        let (refresh, _) = mpsc::channel();
        app.sending
            .ended("acme-sous", 3, Err("not sent: Q3 is closed".into()));
        app.receive_answers(&refresh);
        // A job started before ends with no key between: it joins the line.
        let (tx, rx) = mpsc::channel();
        app.cook_rx = Some(rx);
        let _ = tx.send("started a cook on #48".to_owned());
        app.receive();
        assert_eq!(app.message, "started a cook on #48");
        assert_eq!(
            app.status_line(),
            "not sent: Q3 is closed · started a cook on #48"
        );
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains("not sent: Q3 is closed"), "{text}");
        assert!(text.contains("started a cook on #48"), "{text}");
        press(&mut app, KeyCode::Down);
        assert_eq!(app.status_line(), "");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn keys_typed_into_a_search_keep_the_answers_outcome() {
        let (_house, mut app) = demo_board(false);
        app.demo = None;
        let (refresh, _) = mpsc::channel();
        press(&mut app, KeyCode::Char('/'));
        assert!(app.searching);
        app.sending
            .ended("acme-sous", 3, Err("not sent: Q3 is closed".into()));
        app.receive_answers(&refresh);
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Esc);
        assert!(!app.searching);
        assert_eq!(app.status_line(), "not sent: Q3 is closed");
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains("not sent: Q3 is closed"), "{text}");
        // The first key outside an input clears it.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.status_line(), "");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn an_answer_not_sent_puts_its_question_back() {
        let (_house, mut app, go, _calls) = slow_board(Err("not sent: Q3 is closed".into()));
        press(&mut app, KeyCode::Enter);
        screen(&app, 120, 36);
        press(&mut app, KeyCode::Enter);
        let _ = go.send(());
        answered(&mut app);
        assert_eq!(app.status_line(), "not sent: Q3 is closed");
        app.take(demo::house().snap);
        assert!(
            app.snap
                .as_ref()
                .is_some_and(|s| s.questions.iter().any(|q| q.n == 3))
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn back_on_tasks_enter_answers_the_focused_question_not_the_one_viewed() {
        let (_house, mut app) = demo_board(false);
        assert_eq!(app.current_question().map(|q| q.n), Some(3));
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab);
        // On the Questions view, the other question (Q1 of cook #44).
        press(&mut app, KeyCode::Right);
        assert_eq!(app.selected_question().map(|q| q.n), Some(1));
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.view, View::Tasks);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.inbox.confirming().map(|p| p.n), Some(3));
        crate::util::freeze_clock(None);
    }

    #[test]
    fn the_header_counts_open_tasks_and_the_answers_follow_the_question() {
        let (_house, app) = demo_board(false);
        let lines = screen(&app, 120, 36);
        // Ten tasks, two of them settled (#33 in review, #31 merged).
        assert!(lines[0].contains(" Tasks 8 "), "{}", lines[0]);
        let at = |needle: &str| {
            lines
                .iter()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| unreachable!("{needle} not in {lines:#?}"))
        };
        // Right after what a yes sends: a blank, then the answers.
        assert_eq!(at("── your answer"), at("tests/audit_pages.rs") + 2);
        assert!(lines[at("1. push and open the PR")].ends_with("recommended"));
        assert!(lines[at("3. type your own answer")].contains('3'));
        // The counts stand in their own right-aligned columns.
        // Within the detail pane (the list's row differs in its bytes).
        let detail = |l: &str| {
            l.split_once('│')
                .map_or(String::new(), |(_, d)| d.to_owned())
        };
        let (a, b) = (
            detail(&lines[at("src/audit/query.rs")]),
            detail(&lines[at("tests/audit_pages.rs")]),
        );
        assert_eq!(a.find("−31"), b.find("  −0").map(|i| i + 1), "{a}\n{b}");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_narrow_question_keeps_its_push_counts_and_scrolls_to_the_rest() {
        let (_house, mut app) = demo_board(false);
        let lines = screen(&app, 90, 30);
        let text = lines.join("\n");
        let answers = lines
            .iter()
            .position(|l| l.contains("── your answer"))
            .unwrap_or_else(|| unreachable!("{text}"));
        let counts = lines
            .iter()
            .position(|l| l.contains("3 commits on a branch never pushed"))
            .unwrap_or_else(|| unreachable!("{text}"));
        assert!(counts < answers, "{text}");
        assert!(text.contains("more below: ⇧↓ scrolls"), "{text}");
        assert!(!text.contains("e07d6c2"), "{text}");
        assert!(text.contains("⇧↓↑ scroll"), "{text}");
        // ⇧↓ scrolls the card; the list keeps its focus.
        let shift_down = KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT);
        let (refresh, _) = mpsc::channel();
        for _ in 0..12 {
            app.key(shift_down, &refresh);
            screen(&app, 90, 30);
        }
        let text = screen(&app, 90, 30).join("\n");
        assert_eq!(app.selected, 0);
        assert!(text.contains("tests/audit_pages.rs"), "{text}");
        assert!(text.contains("more above: ⇧↑ scrolls back"), "{text}");
        assert!(
            text.contains("3 commits on a branch never pushed"),
            "{text}"
        );
        // A plain ↓ still moves the list.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.selected, 1);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_digit_past_the_options_types_an_answer_on_the_questions_view() {
        let (_house, mut app) = demo_board(false);
        press(&mut app, KeyCode::Char('3'));
        assert_eq!(app.view, View::Questions);
        assert_eq!(app.selected_question().map(|q| q.n), Some(3));
        // A digit beyond that does nothing.
        let (_house, mut app) = demo_board(false);
        press(&mut app, KeyCode::Char('9'));
        assert_eq!(app.view, View::Tasks);
        assert!(app.inbox.confirming().is_none());
        crate::util::freeze_clock(None);
    }

    /// A left click at a cell.
    fn click(column: u16, row: u16) -> event::MouseEvent {
        event::MouseEvent {
            kind: event::MouseEventKind::Down(event::MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Where the drawn picker shows option `i`.
    fn option_at(app: &App, i: usize) -> Option<(u16, u16)> {
        (0..36u16).find_map(|y| (app.inbox.hit(80, y) == Some(Click::Pick(i))).then_some((80, y)))
    }

    #[test]
    fn setup_picks_a_model_by_click_and_enter_and_reports_an_agent_reset() {
        let (_house, mut app) = demo_board(false);
        press(&mut app, KeyCode::BackTab);
        // GitHub account, branch prefix, review guide, sous-chef, cook,
        // inspector, expediter.
        for _ in 0..6 {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.mode(),
            crate::board_keys::Mode::Setup {
                ready: true,
                text: false,
                editing: true,
                choose: true,
                pick: crate::model_picker::PickState::List,
            }
        );
        let lines = screen(&app, 120, 36);
        let y = lines
            .iter()
            .position(|l| l.contains("orion-1"))
            .and_then(|y| u16::try_from(y).ok())
            .unwrap_or_else(|| unreachable!("{lines:#?}"));
        assert_eq!(app.mouse(click(40, y)), None);
        // A click only selected it: Enter takes it.
        press(&mut app, KeyCode::Enter);
        let lines = screen(&app, 120, 36);
        let row = |lines: &[String]| {
            lines
                .iter()
                .find(|l| l.contains("Expediter"))
                .cloned()
                .unwrap_or_default()
        };
        assert!(row(&lines).contains("orion-1"), "{lines:#?}");
        assert!(row(&lines).trim_end().ends_with("acme"), "{lines:#?}");
        // Codex set by hand is the agent it already ran: the model stays.
        press(&mut app, KeyCode::Left);
        assert!(app.message.is_empty(), "{}", app.message);
        assert!(row(&screen(&app, 120, 36)).contains("orion-1"));
        // Another agent: the model goes back to the default, and the
        // status line says so.
        press(&mut app, KeyCode::Left);
        assert_eq!(
            app.message,
            "Expediter: claude, model reset to kitchn's default (sonnet)"
        );
        let lines = screen(&app, 120, 36);
        assert!(
            lines.iter().any(|l| l.contains("model reset")),
            "{lines:#?}"
        );
        assert!(!row(&lines).contains("orion-1"), "{lines:#?}");
    }

    #[test]
    fn a_click_only_selects_and_an_answer_click_only_chooses() {
        let (_house, mut app) = demo_board(false);
        screen(&app, 120, 36);
        // The row of acme-i37 on the list: a click focuses it, nothing more.
        let at = app
            .items()
            .iter()
            .position(|i| i.id() == ItemId::Task("acme-i37".into()))
            .unwrap_or_else(|| unreachable!());
        let rect = app
            .hits
            .borrow()
            .iter()
            .find(|(_, h)| *h == Hit::Item(at))
            .map_or_else(|| unreachable!("the row is drawn"), |(r, _)| *r);
        assert_eq!(app.mouse(click(rect.x + 4, rect.y)), None);
        assert_eq!(app.current_task().map(|r| r.id.as_str()), Some("acme-i37"));
        assert!(!app.opened);
        // Back on Q3: a click on an option chooses it; only Enter goes on.
        app.select(0);
        screen(&app, 120, 36);
        let (x, y) = option_at(&app, 1).unwrap_or_else(|| unreachable!("option 2 drawn"));
        assert_eq!(app.mouse(click(x, y)), None);
        assert!(app.inbox.confirming().is_none());
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.inbox.confirming().map(|p| p.text.as_str()),
            Some("not yet")
        );
        assert!(app.message.is_empty(), "nothing sent: {}", app.message);
        screen(&app, 120, 36);
        // With the box open, no click, wheel or right click does anything.
        let right = event::MouseEvent {
            kind: event::MouseEventKind::Down(event::MouseButton::Right),
            ..click(x, y)
        };
        let wheel = event::MouseEvent {
            kind: event::MouseEventKind::ScrollDown,
            ..click(x, y)
        };
        for m in [
            click(x, y),
            click(3, 0),
            click(rect.x + 4, rect.y),
            right,
            wheel,
        ] {
            assert_eq!(app.mouse(m), None, "{m:?}");
        }
        assert_eq!(app.view, View::Tasks);
        assert!(app.inbox.confirming().is_some());
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_click_while_typing_never_starts_a_cook_or_reaches_the_list() {
        let (_house, mut app) = demo_board(false);
        screen(&app, 120, 36);
        let (x, y) = option_at(&app, 1).unwrap_or_else(|| unreachable!("option 2 drawn"));
        let row = app
            .hits
            .borrow()
            .iter()
            .find(|(_, h)| *h == Hit::Item(3))
            .map_or_else(|| unreachable!("a row"), |(r, _)| *r);
        press(&mut app, KeyCode::Char('n'));
        for c in "fix the footer".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        // The list, the wheel and a right click do nothing while typing.
        let wheel = event::MouseEvent {
            kind: event::MouseEventKind::ScrollDown,
            ..click(x, y)
        };
        let right = event::MouseEvent {
            kind: event::MouseEventKind::Down(event::MouseButton::Right),
            ..click(x, y)
        };
        for m in [click(row.x + 4, row.y), wheel, right] {
            assert_eq!(app.mouse(m), None, "{m:?}");
        }
        assert_eq!(app.selected, 0);
        assert_eq!(app.new_cook.as_deref(), Some("fix the footer"));
        // An answer click closes the line, chooses, and sends nothing.
        assert_eq!(app.mouse(click(x, y)), None);
        assert!(app.new_cook.is_none());
        assert!(app.cook_rx.is_none());
        assert!(app.message.is_empty(), "{}", app.message);
        assert!(app.inbox.confirming().is_none());
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.inbox.confirming().map(|p| p.text.as_str()),
            Some("not yet")
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn setup_says_where_the_code_host_was_found() {
        use crate::code_host::CodeHost;
        use crate::remote_host::{Detected, GitOnly};
        let via = |named: &str, host: &str, git_only| Detected {
            named: named.into(),
            host: host.into(),
            git_only,
        };
        let gh = CodeHost::GitHub {
            slug: "acme/shop".into(),
            gh: "gh".into(),
        };
        assert_eq!(
            Hosting::of(&gh, Some(&via("acmegh", "github.com", None))),
            Hosting {
                note: None,
                source: Some("github.com, from the SSH alias acmegh".into()),
            }
        );
        assert_eq!(
            Hosting::of(&gh, Some(&via("github.com", "github.com", None))),
            Hosting::default()
        );
        let local = CodeHost::Local {
            name: "specs".into(),
        };
        let found = via("acmelab", "git.example.org", Some(GitOnly::GlabLoggedOut));
        let note = Hosting::of(&local, Some(&found)).note.unwrap_or_default();
        assert!(note.starts_with("specs · git only"), "{note}");
        assert!(note.contains("from the SSH alias acmelab"), "{note}");
        assert!(
            note.ends_with("glab auth login --hostname git.example.org"),
            "{note}"
        );
        assert_eq!(
            Hosting::of(&local, None).note.as_deref(),
            Some("specs · git only (no issues, pull requests or CI)")
        );
    }

    #[test]
    fn the_live_board_reads_its_issues_from_the_start() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let mut app = App::new(Some("acme".into()));
        assert!(!app.issues.started());
        // Opening reads them in the background; the header says unread.
        app.read_issues(Some(dir.path().to_path_buf()));
        assert!(app.issues.loading());
        assert_eq!(app.view, View::Tasks);
        let head = screen(&app, 120, 36).swap_remove(0);
        assert!(head.contains("Issues … "), "{head}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while app.issues.loading() && std::time::Instant::now() < deadline {
            app.receive();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Read (here: not a repository), it fails, and says so.
        assert!(!app.issues.loading());
        assert!(app.issues.failed());
        let head = screen(&app, 120, 36).swap_remove(0);
        assert!(head.contains("Issues ! "), "{head}");
        // It is never asked again by a visit.
        app.switch(View::Issues);
        assert!(!app.issues.loading());
        // A board with no checkout says so rather than showing nothing.
        let mut lost = App::new(Some("acme".into()));
        lost.read_issues(None);
        assert!(
            lost.message.contains("checkout is unknown"),
            "{}",
            lost.message
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_click_on_a_view_switches_to_it() {
        let (_house, mut app) = demo_board(false);
        screen(&app, 120, 36);
        let issues = app
            .hits
            .borrow()
            .iter()
            .find(|(_, h)| *h == Hit::View(View::Issues))
            .map_or_else(|| unreachable!(), |(r, _)| *r);
        assert_eq!(app.mouse(click(issues.x + 1, issues.y)), None);
        assert_eq!(app.view, View::Issues);
        // A click nowhere does nothing; the wheel moves like ↓.
        assert_eq!(app.mouse(click(119, 30)), None);
        let wheel = event::MouseEvent {
            kind: event::MouseEventKind::ScrollDown,
            ..click(0, 0)
        };
        assert_eq!(app.mouse(wheel).map(|k| k.code), Some(KeyCode::Down));
        crate::util::freeze_clock(None);
    }

    /// A phone held upright, as Rex on iOS draws the board.
    const PHONE: (u16, u16) = (44, 50);

    /// Where the last frame drew `hit`.
    fn drawn(app: &App, hit: Hit) -> Option<ratatui::layout::Rect> {
        app.hits
            .borrow()
            .iter()
            .find(|(_, h)| *h == hit)
            .map(|(r, _)| *r)
    }

    /// Where the last frame drew the key bar's entry that presses `key`.
    fn key_entry(
        app: &App,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<ratatui::layout::Rect> {
        drawn(app, Hit::Key(KeyEvent::new(code, modifiers)))
    }

    #[test]
    fn on_a_phone_every_view_is_one_or_two_taps_away() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        for view in View::ALL {
            app.switch(View::Tasks);
            let mut lines = screen(&app, w, h);
            // To-do, Jobs, Memory and Setup wait behind More.
            if drawn(&app, Hit::View(view)).is_none() {
                let more = drawn(&app, Hit::More)
                    .unwrap_or_else(|| unreachable!("More drawn: {lines:#?}"));
                assert_eq!(app.mouse(click(more.x, more.y)), None);
                assert_eq!(app.overlay, Overlay::More);
                lines = screen(&app, w, h);
            }
            let at = drawn(&app, Hit::View(view))
                .unwrap_or_else(|| unreachable!("{view:?} drawn: {lines:#?}"));
            assert!(at.right() <= w, "{view:?} off-screen at {at:?}");
            // The tab shows the view's whole name where it is tapped.
            let row = lines.get(usize::from(at.y)).cloned().unwrap_or_default();
            let tab: String = row
                .chars()
                .skip(usize::from(at.x))
                .take(usize::from(at.width))
                .collect();
            assert!(tab.contains(view.name()), "{view:?}: {tab:?} in {row:?}");
            assert_eq!(app.mouse(click(at.x + 1, at.y)), None);
            assert_eq!((app.view, app.overlay), (view, Overlay::Shut));
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn usage_sits_beside_the_tabs_when_it_fits_else_on_a_row_of_its_own() {
        let (_house, app) = demo_board(false);
        for (width, own_row) in [
            (200, false),
            (140, false),
            (129, false),
            (128, true),
            (90, true),
            (44, true),
        ] {
            let plan = rail::head_plan(&app, width);
            assert_eq!(plan.usage_row, own_row, "at {width}");
            let lines = screen(&app, width, 40);
            let usage = drawn(&app, Hit::System).unwrap_or_else(|| unreachable!("at {width}"));
            assert!(usage.right() <= width, "at {width}: {usage:?}");
            // The tap target covers the usage text, and only it.
            let row: String = lines.get(usize::from(usage.y)).map_or_default(|l| {
                l.chars()
                    .skip(usize::from(usage.x))
                    .take(usize::from(usage.width))
                    .collect()
            });
            assert!(row.starts_with("claude ▕"), "at {width}: {row:?}");
            assert!(row.contains("codex ▕"), "at {width}: {row:?}");
            assert!(!row.ends_with(' '), "at {width}: {row:?}");
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_tap_on_the_usage_or_u_opens_the_usage_view_and_esc_closes_it() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        screen(&app, w, h);
        let at = drawn(&app, Hit::System).unwrap_or_else(|| unreachable!());
        assert_eq!(app.mouse(click(at.x + 1, at.y)), None);
        assert_eq!(app.overlay, Overlay::System);
        let lines = screen(&app, w, h);
        assert!(lines.iter().any(|l| l == " Usage"), "{lines:#?}");
        assert!(
            lines.iter().any(|l| l.contains("4% left · 96% used")),
            "{lines:#?}"
        );
        // Keys meant for the view under it do nothing here.
        assert_eq!(press(&mut app, KeyCode::Char('n')), Step::Continue);
        assert!(app.new_cook.is_none());
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.overlay, Overlay::Shut);
        assert_eq!(app.view, View::Tasks);
        press(&mut app, KeyCode::Char('u'));
        assert_eq!(app.overlay, Overlay::System);
        press(&mut app, KeyCode::Char('u'));
        assert_eq!(app.overlay, Overlay::Shut);
        // From every view where no text is being typed, and back to it.
        let mut opened = Vec::new();
        for view in View::ALL {
            app.switch(view);
            app.receive_now();
            if !app.mode().opens_system() {
                continue;
            }
            screen(&app, w, h);
            assert!(
                key_entry(&app, KeyCode::Char('u'), KeyModifiers::NONE).is_some(),
                "{view:?}: the key bar offers u"
            );
            press(&mut app, KeyCode::Char('u'));
            assert_eq!(app.overlay, Overlay::System, "{view:?}");
            press(&mut app, KeyCode::Esc);
            assert_eq!((app.view, app.overlay), (view, Overlay::Shut));
            opened.push(view);
        }
        assert_eq!(opened, View::ALL);
        // Typing a search takes u as a letter.
        app.switch(View::Tasks);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('u'));
        assert_eq!((app.overlay, app.query.as_str()), (Overlay::Shut, "u"));
        press(&mut app, KeyCode::Enter);
        // Changing views closes it.
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Tab);
        assert_eq!((app.view, app.overlay), (View::Issues, Overlay::Shut));
        crate::util::freeze_clock(None);
    }

    #[test]
    fn the_more_page_opens_each_entry_by_key_or_tap_and_esc_returns() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        for (digit, want) in [
            ('1', (View::Todo, Overlay::Shut)),
            ('2', (View::Jobs, Overlay::Shut)),
            ('3', (View::Memory, Overlay::Shut)),
            ('4', (View::Setup, Overlay::Shut)),
            ('5', (View::Tasks, Overlay::System)),
        ] {
            app.switch(View::Tasks);
            screen(&app, w, h);
            let more = drawn(&app, Hit::More).unwrap_or_else(|| unreachable!());
            app.mouse(click(more.x, more.y));
            assert_eq!(app.overlay, Overlay::More);
            press(&mut app, KeyCode::Char(digit));
            assert_eq!((app.view, app.overlay), want, "{digit}");
        }
        // The current view shows behind More in the header.
        app.switch(View::Memory);
        let head = screen(&app, w, h);
        assert_eq!(
            head.first().map(String::as_str),
            Some(" Tasks 8 · Issues 3 · Questions 2   › Memory")
        );
        // Esc and the back row leave the page; a digit past the list does nothing.
        app.overlay = Overlay::More;
        press(&mut app, KeyCode::Char('9'));
        assert_eq!(app.overlay, Overlay::More);
        press(&mut app, KeyCode::Esc);
        assert_eq!((app.view, app.overlay), (View::Memory, Overlay::Shut));
        app.overlay = Overlay::More;
        screen(&app, w, h);
        let back = drawn(&app, Hit::Back).unwrap_or_else(|| unreachable!());
        app.mouse(click(back.x, back.y));
        assert_eq!(app.overlay, Overlay::Shut);
        // [ ] still cycle through every view.
        app.switch(View::Tasks);
        let mut seen = vec![app.view];
        for _ in 1..View::ALL.len() {
            press(&mut app, KeyCode::Char(']'));
            seen.push(app.view);
        }
        assert_eq!(seen, View::ALL);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_phone_shows_a_sous_chef_that_is_not_running_under_usage() {
        let (_house, mut app) = demo_board(false);
        let rows = |app: &App| screen(app, 44, 50);
        // Running: nothing, the System view has it; the rule follows usage.
        let running = rows(&app);
        let head = running.get(..3).unwrap_or_default();
        assert!(!head.iter().any(|l| l.contains("sous-chef")), "{head:?}");
        assert!(running.get(3).is_some_and(|l| l.starts_with('─')));
        let set = |app: &mut App, state| {
            if let Some(snap) = app.snap.as_mut() {
                for s in &mut snap.sous {
                    s.alive = state;
                }
            }
        };
        let flush_right =
            |line: &str, notice: &str| line.ends_with(notice) && line.chars().count() == 44;
        set(&mut app, Some(false));
        // Wide layouts keep the sous-chef beside the tabs, no notice row.
        let wide = screen(&app, 120, 36);
        assert!(wide.first().is_some_and(|l| l.contains("○ sous-chef")));
        assert!(!wide.iter().any(|l| l.contains("sous-chef off")));
        let off = rows(&app);
        assert!(
            off.get(2).is_some_and(|l| l.starts_with(" claude ")),
            "{off:?}"
        );
        assert!(
            off.get(3)
                .is_some_and(|l| flush_right(l, "○ sous-chef off")),
            "{off:?}"
        );
        assert!(off.get(4).is_some_and(|l| l.starts_with('─')));
        set(&mut app, None);
        // Too narrow for the words: the short form, never nothing.
        let tiny = screen(&app, 20, 30);
        assert!(tiny.iter().any(|l| l.trim() == "? unknown"), "{tiny:?}");
        let unknown = rows(&app);
        assert!(
            unknown
                .get(3)
                .is_some_and(|l| flush_right(l, "? sous-chef unknown")),
            "{unknown:?}"
        );
        // No sous-chef at all is off too.
        if let Some(snap) = app.snap.as_mut() {
            snap.sous.clear();
        }
        assert!(
            rows(&app)
                .get(3)
                .is_some_and(|l| flush_right(l, "○ sous-chef off"))
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn only_the_board_of_every_project_names_itself_in_a_wide_header() {
        // Rex's pane title names a project's board: its header starts with
        // the tabs.
        let (_house, app) = demo_board(false);
        for (w, h) in [(200, 50), (120, 36), (90, 30), (60, 40)] {
            let lines = screen(&app, w, h);
            assert!(
                !lines.iter().take(3).any(|l| l.contains("kitchn")),
                "{w}: {lines:?}"
            );
        }
        let first = screen(&app, 120, 36).first().cloned().unwrap_or_default();
        assert!(first.starts_with(" Tasks 8  Issues 3"), "{first}");
        assert!(drawn(&app, Hit::View(View::Tasks)).is_some_and(|r| r.x == 0));
        crate::util::freeze_clock(None);
        let (_house, all) = demo_board(true);
        let first = screen(&all, 120, 36).first().cloned().unwrap_or_default();
        assert!(
            first.starts_with(" kitchn all projects    Tasks 9"),
            "{first}"
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_phone_names_each_sous_chef_down_on_the_all_projects_board() {
        let (_house, mut app) = demo_board(true);
        if let Some(s) = app.snap.as_mut().and_then(|s| s.sous.first_mut()) {
            s.alive = None;
        }
        let lines = screen(&app, 44, 50);
        let row = lines.get(3).cloned().unwrap_or_default();
        assert!(row.ends_with("? acme unknown"), "{lines:?}");
        assert!(!row.contains("demo"), "a running one is left out: {row}");
        // Narrower still: never cut.
        let tiny = screen(&app, 20, 30);
        assert!(
            tiny.iter().any(|l| l.trim() == "? acme unknown"),
            "{tiny:?}"
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn the_header_keeps_one_line_while_it_fits_stacks_then_goes_phone() {
        let (_house, app) = demo_board(false);
        let wide = rail::head_plan(&app, 120);
        assert!(!wide.stacked && wide.phone.is_none());
        let narrow = rail::head_plan(&app, 60);
        assert!(narrow.stacked && narrow.phone.is_none());
        let phone = rail::head_plan(&app, 44);
        assert_eq!(phone.phone, Some(rail::PhoneHead { notice: false }));
        assert_eq!(
            phone.rows.len(),
            1,
            "Tasks, Issues, Questions and More share a row"
        );
        let head = screen(&app, 44, 50);
        assert_eq!(
            head.get(..3).map(<[String]>::to_vec),
            Some(vec![
                " Tasks 8 · Issues 3 · Questions 2     More ›".to_owned(),
                String::new(),
                " claude ▕▌░░░▏13%             codex ▕▏░░░▏4%".to_owned(),
            ])
        );
        // No abbreviation and no bare "sous" anywhere in a header.
        for width in [20, 44, 59, 60, 90, 120, 200] {
            let lines = screen(&app, width, 40);
            let rule = lines.iter().position(|l| l.starts_with('─')).unwrap_or(0);
            for line in lines.iter().take(rule) {
                for word in line.split_whitespace() {
                    assert!(
                        !["Q", "J", "Mem", "sous"].contains(&word),
                        "at {width}: {line}"
                    );
                }
            }
        }
        // Narrower still, the tabs take more rows and none is cut.
        let tiny = rail::head_plan(&app, 20);
        assert!(tiny.rows.len() > 1);
        let lines = screen(&app, 20, 30);
        for hit in [
            Hit::View(View::Tasks),
            Hit::View(View::Issues),
            Hit::View(View::Questions),
            Hit::More,
        ] {
            let at = drawn(&app, hit).unwrap_or_else(|| unreachable!("{hit:?}"));
            assert!(at.right() <= 20, "{hit:?} at {at:?}: {lines:#?}");
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_a_tap_on_an_item_selects_it_and_never_opens_it() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        screen(&app, w, h);
        let at = app
            .items()
            .iter()
            .position(|i| i.id() == ItemId::Task("acme-i37".into()))
            .unwrap_or_else(|| unreachable!());
        let rect = drawn(&app, Hit::Item(at)).unwrap_or_else(|| unreachable!("the row is drawn"));
        assert!(rect.right() <= w);
        assert_eq!(app.mouse(click(rect.x + 2, rect.y)), None);
        assert_eq!(app.current_task().map(|r| r.id.as_str()), Some("acme-i37"));
        assert!(!app.opened);
        assert!(app.inbox.confirming().is_none());
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_a_tap_on_the_key_bar_presses_its_key() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        focus_task(&mut app, "acme-i37");
        let lines = screen(&app, w, h);
        // Every key shows on a phone, the bar on rows of its own.
        let bar = lines.get(usize::from(h) - 3..).map(|rows| rows.join("\n"));
        for entry in [
            "⏎ open",
            "o its terminal",
            "n new cook",
            "f filter",
            "[ ] views",
            "q quit",
        ] {
            assert!(
                bar.as_ref().is_some_and(|b| b.contains(entry)),
                "{entry}: {lines:#?}"
            );
        }
        // `⏎ open` opens the task, as Enter does.
        let open = key_entry(&app, KeyCode::Enter, KeyModifiers::NONE)
            .unwrap_or_else(|| unreachable!("⏎ open drawn"));
        assert!(open.right() <= w);
        let pressed = app.mouse(click(open.x, open.y));
        assert_eq!(pressed.map(|k| k.code), Some(KeyCode::Enter));
        if let Some(k) = pressed {
            let (refresh, _) = mpsc::channel();
            app.key(k, &refresh);
        }
        assert!(app.opened);
        // `[ ] views` goes to the next view.
        screen(&app, w, h);
        let views = key_entry(&app, KeyCode::Char(']'), KeyModifiers::NONE)
            .unwrap_or_else(|| unreachable!("[ ] views drawn"));
        let pressed = app.mouse(click(views.x + 2, views.y));
        assert_eq!(pressed.map(|k| k.code), Some(KeyCode::Char(']')));
        if let Some(k) = pressed {
            let (refresh, _) = mpsc::channel();
            app.key(k, &refresh);
        }
        assert_eq!(app.view, View::Issues);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_a_tap_opens_the_confirm_box_and_never_sends() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        let (refresh, _) = mpsc::channel();
        // Q3 is focused; its second answer is chosen with a tap.
        screen(&app, w, h);
        let pick = (0..h)
            .find(|y| app.inbox.hit(10, *y) == Some(Click::Pick(1)))
            .unwrap_or_else(|| unreachable!("option 2 drawn"));
        assert_eq!(app.mouse(click(10, pick)), None);
        // `⏎ answer` on the bar opens the confirm box, as Enter does.
        screen(&app, w, h);
        let answer = key_entry(&app, KeyCode::Enter, KeyModifiers::NONE)
            .unwrap_or_else(|| unreachable!("⏎ answer drawn"));
        if let Some(k) = app.mouse(click(answer.x, answer.y)) {
            app.key(k, &refresh);
        }
        assert_eq!(
            app.inbox.confirming().map(|p| p.text.as_str()),
            Some("not yet")
        );
        // In the box, `⏎ send` takes no tap: only the key sends.
        let lines = screen(&app, w, h);
        let last = lines.last().cloned().unwrap_or_default();
        // On a phone the entries a tap presses come first.
        assert_eq!(last, " esc back   ⌃c quit   ⏎ send");
        assert_eq!(key_entry(&app, KeyCode::Enter, KeyModifiers::NONE), None);
        let send = last
            .find("⏎ send")
            .map(|at| last.get(..at).map_or(0, |s| s.chars().count()))
            .and_then(|x| u16::try_from(x).ok())
            .unwrap_or_else(|| unreachable!("⏎ send drawn"));
        assert_eq!(app.mouse(click(send, h - 1)), None);
        assert_eq!(app.mouse(click(send + 3, h - 1)), None);
        assert!(app.inbox.confirming().is_some());
        assert!(app.message.is_empty(), "nothing sent: {}", app.message);
        // Nothing under the box takes a tap either.
        let tasks = drawn(&app, Hit::View(View::Issues)).unwrap_or_else(|| unreachable!());
        assert_eq!(app.mouse(click(tasks.x + 1, tasks.y)), None);
        assert_eq!(app.view, View::Tasks);
        // `esc back` closes it: a phone has no Esc key.
        let back = key_entry(&app, KeyCode::Esc, KeyModifiers::NONE)
            .unwrap_or_else(|| unreachable!("esc back drawn"));
        if let Some(k) = app.mouse(click(back.x, back.y)) {
            app.key(k, &refresh);
        }
        assert!(app.inbox.confirming().is_none());
        assert!(app.message.is_empty(), "nothing sent: {}", app.message);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_to_do_is_selected_by_tap_and_acted_on_by_key_only() {
        let (_house, mut app) = demo_board(false);
        app.switch(View::Todo);
        let (w, h) = PHONE;
        let lines = screen(&app, w, h);
        let row = lines
            .iter()
            .position(|l| l.contains("approve the staging"))
            .and_then(|y| u16::try_from(y).ok())
            .unwrap_or_else(|| unreachable!("{lines:#?}"));
        assert_eq!(app.mouse(click(3, row)), None);
        assert!(app.message.is_empty(), "a tap only selects");
        let after = screen(&app, w, h).join("\n");
        assert!(after.contains("#1 · about acme-i41"), "{after}");
        assert_eq!(
            key_entry(&app, KeyCode::Char('x'), KeyModifiers::NONE),
            None
        );
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.message, "demo: would tick to-do 1");
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.message, "demo: would ask the sous-chef to do to-do 1");
        // While one is typed, its letters are text and a tap selects
        // nothing; leaving the tab closes the line.
        press(&mut app, KeyCode::Char('a'));
        for c in "x]u".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!(app.todo.draft(), Some("x]u"));
        assert!(screen(&app, w, h).join("\n").contains("to-do: x]u"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message, "demo: would add a to-do: x]u");
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Tab);
        assert_eq!((app.view, app.todo.draft()), (View::Jobs, None));
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_short_phone_pane_the_longest_to_do_is_read_whole() {
        let (house, mut app) = demo_board(false);
        // 40 words of 5 characters and their spaces, then one of 60.
        let mut words: Vec<String> = (10..50).map(|n| format!("wor{n}")).collect();
        words.push("z".repeat(crate::todo::TEXT_CHARS - 6 * words.len()));
        let long = words.join(" ");
        assert_eq!(long.chars().count(), crate::todo::TEXT_CHARS);
        let mut snap = house.snap.clone();
        snap.todos.truncate(1);
        for r in &mut snap.todos {
            r.todo.text.clone_from(&long);
        }
        app.take(snap);
        app.switch(View::Todo);
        let mut seen = String::new();
        for _ in 0..30 {
            let lines = screen(&app, 44, 14);
            assert_eq!(lines.len(), 14);
            assert!(!lines.join("").contains('…'), "{lines:#?}");
            seen.push_str(&lines.join("\n"));
            press(&mut app, KeyCode::Down);
        }
        // The last word is wider than a row: it is broken, never cut.
        let end = screen(&app, 44, 14).join("\n");
        assert_eq!(end.matches('z').count(), 60, "{end}");
        for word in words.iter().take(40) {
            assert!(seen.contains(word.as_str()), "{word} never shown: {seen}");
        }
        assert!(seen.contains("#3 · added by"), "{seen}");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_questions_take_letters_on_an_option_and_taps_while_typing() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        let (refresh, _) = mpsc::channel();
        app.switch(View::Questions);
        // On an option, `a` shows the answered ones and back.
        press(&mut app, KeyCode::Char('a'));
        assert!(app.inbox.history);
        press(&mut app, KeyCode::Char('a'));
        assert!(!app.inbox.history);
        // `3 type your own answer` on the bar opens it for typing.
        screen(&app, w, h);
        let own = key_entry(&app, KeyCode::Char('3'), KeyModifiers::NONE)
            .unwrap_or_else(|| unreachable!("3 type your own answer drawn"));
        if let Some(k) = app.mouse(click(own.x + 4, own.y)) {
            app.key(k, &refresh);
        }
        // Now `a` types, and ⌃a answered is a tap.
        press(&mut app, KeyCode::Char('a'));
        assert!(!app.inbox.history);
        let text = screen(&app, w, h).join("\n");
        assert!(text.contains("❯ 3. a"), "{text}");
        let answered = key_entry(&app, KeyCode::Char('a'), KeyModifiers::CONTROL)
            .unwrap_or_else(|| unreachable!("⌃a answered drawn: {text}"));
        if let Some(k) = app.mouse(click(answered.x + 1, answered.y)) {
            app.key(k, &refresh);
        }
        assert!(app.inbox.history);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn brackets_change_views_and_any_text_input_takes_them_as_text() {
        let (_house, mut app) = demo_board(false);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Setup);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Memory);
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.view, View::Tasks);
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.view, View::Issues);
        // On Questions an option is selected: the brackets move on, and
        // the digit after the options opens your own answer, which then
        // takes every printable key.
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.view, View::Questions);
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.view, View::Todo);
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.view, View::Jobs);
        press(&mut app, KeyCode::Char('['));
        press(&mut app, KeyCode::Char('['));
        press(&mut app, KeyCode::Char('3'));
        for c in "use [draft] q".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!(app.view, View::Questions);
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains("❯ 3. use [draft] q"), "{text}");
        // With nothing to answer, the brackets move on.
        app.inbox.history = true;
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.view, View::Todo);
        // A search and a new cook take them as text.
        app.switch(View::Tasks);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char(']'));
        assert_eq!((app.view, app.query.as_str()), (View::Tasks, "]"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Char('['));
        assert_eq!(
            (app.view, app.new_cook.as_deref()),
            (View::Tasks, Some("["))
        );
        crate::util::freeze_clock(None);
    }

    /// The board on Questions, with no question offering options. With
    /// `loaded` false, the questions are still being read.
    fn board_on_free_questions(loaded: bool) -> App {
        let (_house, mut app) = demo_board(false);
        let mut snap = app
            .snap
            .take()
            .unwrap_or_else(|| unreachable!("a demo board has its snapshot"));
        for q in &mut snap.questions {
            q.options.clear();
        }
        if loaded {
            app.take(snap);
        }
        app.switch(View::Questions);
        app
    }

    /// The own-answer row of a question without options, from its caret.
    fn own_answer(app: &App) -> String {
        screen(app, 120, 36)
            .iter()
            .find_map(|l| {
                l.split_once("❯ 1. ")
                    .map(|(_, row)| row.trim_end().to_owned())
            })
            .unwrap_or_else(|| unreachable!("the own-answer row is drawn"))
    }

    #[test]
    fn brackets_on_questions_do_the_same_before_and_after_they_are_read() {
        // Keys that do nothing on an answer not begun leave it so.
        for idle in [None, Some(KeyCode::Down), Some(KeyCode::Backspace)] {
            for (code, view) in [
                (KeyCode::Char('['), View::Issues),
                (KeyCode::Char(']'), View::Todo),
            ] {
                for loaded in [false, true] {
                    let mut app = board_on_free_questions(loaded);
                    if let Some(idle) = idle {
                        press(&mut app, idle);
                    }
                    press(&mut app, code);
                    assert_eq!(app.view, view, "{idle:?} {code:?}, loaded: {loaded}");
                }
            }
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn any_letter_begins_an_answer_and_is_typed_in_full() {
        for answer in ["approve", "quarterly", "ok", "use it"] {
            let mut app = board_on_free_questions(true);
            for c in answer.chars() {
                assert_eq!(press(&mut app, KeyCode::Char(c)), Step::Continue);
                assert!(app.message.is_empty(), "{answer}: {}", app.message);
            }
            assert_eq!(
                (app.view, app.overlay, app.inbox.history),
                (View::Questions, Overlay::Shut, false),
                "{answer}"
            );
            assert_eq!(own_answer(&app), answer);
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn passing_through_questions_changes_no_draft() {
        let mut app = board_on_free_questions(true);
        let before = own_answer(&app);
        for code in [KeyCode::Char('['), KeyCode::Char(']')] {
            for _ in 0..14 {
                press(&mut app, code);
            }
        }
        assert_eq!(app.view, View::Questions);
        assert_eq!(own_answer(&app), before);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn an_answer_begun_takes_the_brackets() {
        let mut app = board_on_free_questions(true);
        for c in "x [y]".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!(
            (app.view, own_answer(&app)),
            (View::Questions, "x [y]".into())
        );
        // A draft already there is an answer begun, on the next visit too.
        app.switch(View::Tasks);
        app.switch(View::Questions);
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(own_answer(&app), "x [y]]");
        // So does a tap on its row.
        let mut app = board_on_free_questions(true);
        screen(&app, 120, 36);
        let (x, y) = option_at(&app, 0).unwrap_or_else(|| unreachable!("the row is drawn"));
        assert_eq!(app.mouse(click(x, y)), None);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Questions);
        assert_eq!(own_answer(&app), "[");
        crate::util::freeze_clock(None);
    }

    /// The board of every project, on Setup: its first field, "Your name",
    /// takes typing. With `loaded` false, its settings are still being read;
    /// the sender hands them over.
    fn board_on_setup(loaded: bool) -> (App, Option<mpsc::Sender<crate::setup_tui::Form>>) {
        let (_house, mut app) = demo_board(true);
        let reading = (!loaded).then(|| {
            let (tx, rx) = mpsc::channel();
            app.setup = None;
            app.setup_rx = Some(rx);
            tx
        });
        app.switch(View::Setup);
        (app, reading)
    }

    /// The row of Setup's "Your name".
    fn name_row(app: &App) -> String {
        screen(app, 120, 36)
            .into_iter()
            .find(|l| l.contains("Your name"))
            .unwrap_or_default()
    }

    #[test]
    fn a_letter_key_on_setup_does_the_same_before_and_after_it_has_loaded() {
        for (code, view, overlay) in [
            (KeyCode::Char('['), View::Memory, Overlay::Shut),
            (KeyCode::Char(']'), View::Tasks, Overlay::Shut),
            (KeyCode::Char('u'), View::Setup, Overlay::System),
        ] {
            for loaded in [false, true] {
                let (mut app, _reading) = board_on_setup(loaded);
                press(&mut app, code);
                assert_eq!(
                    (app.view, app.overlay),
                    (view, overlay),
                    "{code:?}, loaded: {loaded}"
                );
            }
        }
        // The settings arrive while Setup shows: the key still moves on.
        let (mut app, reading) = board_on_setup(false);
        let form = app
            .demo
            .as_ref()
            .map_or_else(|| unreachable!("a demo board"), |d| d.setup_form(None));
        assert!(reading.is_some_and(|tx| tx.send(form).is_ok()));
        app.receive();
        assert!(app.setup.is_some());
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Memory);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_key_that_does_nothing_on_setup_does_not_begin_an_edit() {
        for idle in [KeyCode::Left, KeyCode::Up, KeyCode::Home] {
            for loaded in [false, true] {
                let (mut app, _reading) = board_on_setup(loaded);
                press(&mut app, idle);
                press(&mut app, KeyCode::Char('['));
                assert_eq!(app.view, View::Memory, "{idle:?}, loaded: {loaded}");
            }
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_tap_on_setup_s_own_tab_keeps_the_edit() {
        let (mut app, _) = board_on_setup(true);
        press(&mut app, KeyCode::Char('x'));
        screen(&app, 120, 36);
        let tab = app
            .hits
            .borrow()
            .iter()
            .find(|(_, h)| *h == Hit::View(View::Setup))
            .map_or_else(|| unreachable!("the tab is drawn"), |(r, _)| *r);
        assert_eq!(app.mouse(click(tab.x + 1, tab.y)), None);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Setup);
        assert!(name_row(&app).contains("x[▏"), "{:?}", name_row(&app));
        // An open model picker stays open too.
        for _ in 0..4 {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Enter);
        let open = app.mode();
        assert!(!open.views_by_letter());
        app.go(Hit::View(View::Setup));
        assert_eq!(app.mode(), open);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn passing_through_setup_changes_no_setting() {
        let (mut app, _) = board_on_setup(true);
        let before = name_row(&app);
        assert!(before.contains("Your name"), "{before:?}");
        for code in [KeyCode::Char('['), KeyCode::Char(']')] {
            for _ in 0..14 {
                press(&mut app, code);
            }
        }
        app.switch(View::Setup);
        assert_eq!(name_row(&app), before);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_setup_field_being_edited_takes_the_brackets_until_the_tab_is_left() {
        // Typing begins the edit.
        let (mut app, _) = board_on_setup(true);
        for c in "x[u]".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert_eq!((app.view, app.overlay), (View::Setup, Overlay::Shut));
        let typed = name_row(&app);
        assert!(typed.contains("x[u]▏"), "{typed:?}");
        // So does moving to a field.
        for code in [KeyCode::Down, KeyCode::Up, KeyCode::Char('[')] {
            press(&mut app, code);
        }
        let typed = name_row(&app);
        assert!(typed.contains("x[u][▏"), "{typed:?}");
        // Left and shown again, the brackets change views, and what was
        // typed is kept.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Setup);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Memory);
        app.switch(View::Setup);
        assert_eq!(name_row(&app), typed);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_tap_on_a_setup_field_begins_editing_it() {
        let (mut app, _) = board_on_setup(true);
        let y = screen(&app, 120, 36)
            .iter()
            .position(|l| l.contains("Your name"))
            .and_then(|y| u16::try_from(y).ok())
            .unwrap_or_else(|| unreachable!("Your name drawn"));
        assert_eq!(app.mouse(click(6, y)), None);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Setup);
        assert!(name_row(&app).contains("[▏"), "{:?}", name_row(&app));
        crate::util::freeze_clock(None);
    }

    #[test]
    fn leaving_setup_shuts_its_model_picker() {
        let (_house, mut app) = demo_board(false);
        app.switch(View::Setup);
        // Down to the sous-chef's station.
        for _ in 0..3 {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Enter);
        assert!(!app.mode().views_by_letter());
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Setup);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Memory);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_a_tap_on_type_your_own_answer_opens_it_for_typing() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        screen(&app, w, h);
        let own = (0..h)
            .find(|y| app.inbox.hit(10, *y) == Some(Click::Pick(2)))
            .unwrap_or_else(|| unreachable!("type your own answer drawn"));
        assert_eq!(app.mouse(click(10, own)), None);
        assert_eq!(app.view, View::Questions);
        // q types, it does not quit.
        assert!(matches!(
            press(&mut app, KeyCode::Char('q')),
            Step::Continue
        ));
        let text = screen(&app, w, h).join("\n");
        assert!(text.contains("❯ 3. q"), "{text}");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_a_long_card_scrolls_by_tap_and_by_the_wheel_over_it() {
        let (_house, mut app) = demo_board(false);
        // A short phone screen: Q3's card is longer than its pane.
        let (w, h) = (44, 34);
        let (refresh, _) = mpsc::channel();
        let before = screen(&app, w, h);
        assert!(app.inbox.scrolls(), "{before:#?}");
        let shift = KeyModifiers::SHIFT;
        let down = key_entry(&app, KeyCode::Down, shift)
            .unwrap_or_else(|| unreachable!("⇧↓ drawn: {before:#?}"));
        let up =
            key_entry(&app, KeyCode::Up, shift).unwrap_or_else(|| unreachable!("↑ scroll drawn"));
        assert_ne!(down, up, "two taps, one each way");
        if let Some(k) = app.mouse(click(down.x, down.y)) {
            app.key(k, &refresh);
        }
        let scrolled = screen(&app, w, h);
        assert_ne!(scrolled, before, "the card moved");
        assert_eq!(app.current_question().map(|q| q.n), Some(3));
        let up = key_entry(&app, KeyCode::Up, shift).unwrap_or_else(|| unreachable!());
        if let Some(k) = app.mouse(click(up.x + 2, up.y)) {
            app.key(k, &refresh);
        }
        assert_eq!(screen(&app, w, h), before, "and back");
        // The wheel over the card scrolls it, and keeps the question.
        let card = (0..h)
            .find(|y| app.inbox.on_card(5, *y))
            .unwrap_or_else(|| unreachable!("the card is drawn: {before:#?}"));
        assert!(!app.inbox.on_card(5, 6), "the list is not the card");
        let wheel = event::MouseEvent {
            kind: event::MouseEventKind::ScrollDown,
            ..click(5, card)
        };
        let k = app.mouse(wheel);
        assert_eq!(k, Some(KeyEvent::new(KeyCode::Down, shift)));
        if let Some(k) = k {
            app.key(k, &refresh);
        }
        assert_ne!(screen(&app, w, h), before);
        assert_eq!(app.current_question().map(|q| q.n), Some(3));
        // Over the list, the wheel moves through it.
        let list = event::MouseEvent {
            kind: event::MouseEventKind::ScrollDown,
            ..click(5, 6)
        };
        assert_eq!(
            app.mouse(list).map(|k| (k.code, k.modifiers)),
            Some((KeyCode::Down, KeyModifiers::NONE))
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_the_empty_all_projects_board_shows_its_whole_hint() {
        let (house, mut app) = demo_board(true);
        let mut snap = house.all.clone();
        snap.tasks.clear();
        snap.questions.clear();
        app.take(snap);
        let text = screen(&app, 44, 50).join(" ");
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words.contains(NEEDS_PROJECT), "{text}");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_a_tap_on_a_setup_row_focuses_it_and_changes_nothing() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        app.switch(View::Setup);
        app.receive_now();
        let before = screen(&app, w, h);
        let y = before
            .iter()
            .position(|l| l.contains("Branch prefix"))
            .and_then(|y| u16::try_from(y).ok())
            .unwrap_or_else(|| unreachable!("{before:#?}"));
        assert_eq!(app.mouse(click(6, y)), None);
        let after = screen(&app, w, h);
        let row = |lines: &[String], label: &str| {
            lines
                .iter()
                .find(|l| l.contains(label))
                .cloned()
                .unwrap_or_default()
        };
        assert!(row(&after, "Branch prefix").contains('▌'), "{after:#?}");
        assert!(!row(&after, "GitHub account").contains('▌'), "{after:#?}");
        // Only the focus moved: every value reads as before.
        let values = |lines: &[String]| {
            lines
                .iter()
                .map(|l| l.replace(['▌', '▏', '‹', '›'], " "))
                .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
                .take(12)
                .collect::<Vec<_>>()
        };
        assert_eq!(values(&before), values(&after));
        assert!(app.message.is_empty(), "{}", app.message);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_a_line_being_typed_keeps_its_end_in_sight_on_two_rows() {
        let (_house, mut app) = demo_board(false);
        press(&mut app, KeyCode::Char('n'));
        let draft =
            "fix the footer that overlaps the cookie banner and the chat bubble on small screens";
        for c in draft.chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let lines = screen(&app, 44, 50);
        let at = lines
            .iter()
            .position(|l| l.starts_with(" cook: "))
            .unwrap_or_else(|| unreachable!("{lines:#?}"));
        let two = lines.get(at..at + 2).map(<[String]>::concat);
        // The start goes; the end, where the next key lands, shows.
        assert!(
            two.as_ref()
                .is_some_and(|t| t.contains('…') && t.ends_with("on small screens")),
            "{lines:#?}"
        );
        // Wide, one row, its end in sight too.
        let wide = screen(&app, 120, 36);
        assert!(
            wide.iter()
                .any(|l| l.starts_with(" cook: ") && l.ends_with("on small screens")),
            "{wide:#?}"
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_a_tap_on_an_issue_selects_it_and_cook_names_that_one() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        app.switch(View::Issues);
        let lines = screen(&app, w, h);
        let y = lines
            .iter()
            .position(|l| l.contains("#48"))
            .and_then(|y| u16::try_from(y).ok())
            .unwrap_or_else(|| unreachable!("{lines:#?}"));
        assert_eq!(app.mouse(click(4, y)), None);
        assert!(app.message.is_empty(), "nothing started: {}", app.message);
        let lines = screen(&app, w, h);
        assert!(
            lines.iter().any(|l| l.contains("▌#48")),
            "the marker moved: {lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("⏎ starts a cook on #48")),
            "{lines:#?}"
        );
        let cook = key_entry(&app, KeyCode::Enter, KeyModifiers::NONE)
            .unwrap_or_else(|| unreachable!("⏎ cook drawn"));
        if let Some(k) = app.mouse(click(cook.x, cook.y)) {
            let (refresh, _) = mpsc::channel();
            app.key(k, &refresh);
        }
        assert_eq!(app.message, "demo: would start a cook on #48");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_a_tap_on_a_memory_row_selects_it() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        app.switch(View::Memory);
        let lines = screen(&app, w, h);
        let y = lines
            .iter()
            .position(|l| l.contains("cook.md"))
            .and_then(|y| u16::try_from(y).ok())
            .unwrap_or_else(|| unreachable!("{lines:#?}"));
        assert_eq!(app.mouse(click(4, y)), None);
        let lines = screen(&app, w, h);
        assert!(lines.iter().any(|l| l.contains("▌cook.md")), "{lines:#?}");
        assert!(app.message.is_empty(), "{}", app.message);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_each_half_of_a_pair_is_its_own_tap() {
        let (_house, mut app) = demo_board(false);
        let (w, h) = PHONE;
        let (refresh, _) = mpsc::channel();
        let tap = |app: &mut App, code: KeyCode| {
            screen(app, w, h);
            let at = key_entry(app, code, KeyModifiers::NONE)
                .unwrap_or_else(|| unreachable!("{code:?} drawn"));
            if let Some(k) = app.mouse(click(at.x, at.y)) {
                assert_eq!(k.code, code);
                app.key(k, &refresh);
            }
        };
        tap(&mut app, KeyCode::Char('['));
        assert_eq!(app.view, View::Setup);
        tap(&mut app, KeyCode::Char(']'));
        assert_eq!(app.view, View::Tasks);
        tap(&mut app, KeyCode::Down);
        assert_eq!(app.selected, 1);
        tap(&mut app, KeyCode::Up);
        assert_eq!(app.selected, 0);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_the_key_bar_never_drops_an_entry() {
        let (_house, mut app) = demo_board(false);
        // A task with a terminal and a PR, a search matching several rows:
        // the most keys the Tasks list offers.
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Enter);
        focus_task(&mut app, "acme-pr118");
        let keys = rail::bar_keys(&app, true);
        assert!(keys.len() >= 9, "{keys:?}");
        let text = screen(&app, 44, 50).join("\n");
        for k in keys {
            assert!(text.contains(&k.to_string()), "{k} dropped:\n{text}");
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn the_header_keeps_every_view_whole_at_an_exact_fit() {
        let (_house, app) = demo_board(false);
        let line = screen(&app, 73, 30).swap_remove(0);
        assert!(line.ends_with(" Setup"), "{line:?}");
        assert!(!line.contains('…'), "{line:?}");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_long_message_wraps_on_a_phone_instead_of_being_cut() {
        let (_house, mut app) = demo_board(false);
        app.message =
            "#4 waits: blocked by #9, which waits on the billing migration and its review".into();
        let lines = screen(&app, 44, 50);
        let words = ["#4 waits", "billing migration", "its review"];
        for word in words {
            assert!(lines.iter().any(|l| l.contains(word)), "{word}: {lines:#?}");
        }
        assert!(!lines.iter().any(|l| l.contains("review…")));
        // Past three rows the rest is cut, and says so.
        app.message = "word ".repeat(60);
        let lines = screen(&app, 44, 50);
        let rows = lines.iter().filter(|l| l.starts_with(" word")).count();
        assert_eq!(rows, 3, "{lines:#?}");
        assert!(lines.iter().any(|l| l.ends_with('…')), "{lines:#?}");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_task_is_titled_by_its_brief_and_b_opens_the_brief_beside_the_list() {
        let (_house, mut app) = demo_board(false);
        // Its brief's words, punctuation kept; no brief, its branch's.
        let list = screen(&app, 200, 50).join("\n");
        assert!(
            list.contains("#41   Add a rate limiter to the API"),
            "{list}"
        );
        assert!(
            list.contains("#42   move billing webhooks onto the job queue"),
            "{list}"
        );
        // The detail's brief row, and `b` on the bar.
        focus_task(&mut app, "acme-i41");
        let detail = screen(&app, 200, 50).join("\n");
        assert!(detail.contains("brief      Add a rate limiter"), "{detail}");
        assert!(detail.contains("b brief"), "{detail}");
        // A task without one offers neither.
        focus_task(&mut app, "acme-i42");
        let none = screen(&app, 200, 50).join("\n");
        assert!(
            !none.contains("brief     ") && !none.contains("b brief"),
            "{none}"
        );
        // A tap on the row opens it; the list stays beside it.
        focus_task(&mut app, "acme-i41");
        screen(&app, 200, 50);
        let row = drawn(&app, Hit::Brief(brief::Tap::Open)).unwrap_or_else(|| unreachable!());
        app.mouse(click(row.x, row.y));
        assert!(app.brief.is_some());
        let open = screen(&app, 200, 50).join("\n");
        assert!(
            open.contains("‹ back") && open.contains("brief · acme-i41"),
            "{open}"
        );
        assert!(open.contains("NEEDS YOU"), "the list stays: {open}");
        assert!(open.contains("esc back"), "{open}");
        press(&mut app, KeyCode::Esc);
        assert!(app.brief.is_none());
        // Switching views closes it.
        press(&mut app, KeyCode::Char('b'));
        press(&mut app, KeyCode::Char(']'));
        assert!(app.brief.is_none());
        crate::util::freeze_clock(None);
    }

    #[test]
    fn on_a_phone_the_brief_takes_the_body_wraps_and_pages_by_tap() {
        let (_house, mut app) = demo_board(false);
        focus_task(&mut app, "acme-i37");
        press(&mut app, KeyCode::Char('b'));
        let lines = screen(&app, 44, 30);
        // The list is hidden; the way back is the body's first row.
        assert!(!lines.iter().any(|l| l.contains("NEEDS YOU")), "{lines:#?}");
        assert!(
            lines.get(4).is_some_and(|l| l.starts_with(" ‹ back")),
            "{lines:#?}"
        );
        // Nothing cut off the side.
        for l in &lines {
            assert!(l.chars().count() <= 44, "{l}");
        }
        let body = lines.join("\n");
        assert!(
            !body.contains("brief.md …") && body.contains("Cook brief"),
            "{body}"
        );
        // A tap on the lower half pages down, on the upper half back up.
        let first = lines.get(6).cloned();
        let down = drawn(&app, Hit::Brief(brief::Tap::PageDown)).unwrap_or_else(|| unreachable!());
        app.mouse(click(down.x, down.y));
        let paged = screen(&app, 44, 30);
        assert_ne!(paged.get(6).cloned(), first, "{paged:#?}");
        let up = drawn(&app, Hit::Brief(brief::Tap::PageUp)).unwrap_or_else(|| unreachable!());
        app.mouse(click(up.x, up.y));
        assert_eq!(screen(&app, 44, 30).get(6).cloned(), first);
        // ‹ back closes it.
        let back = drawn(&app, Hit::Brief(brief::Tap::Back)).unwrap_or_else(|| unreachable!());
        app.mouse(click(back.x, back.y));
        assert!(app.brief.is_none());
        crate::util::freeze_clock(None);
    }

    #[test]
    fn an_unreadable_brief_shows_why_and_keeps_b() {
        let (_house, mut app) = demo_board(false);
        if let Some(r) = app
            .snap
            .as_mut()
            .and_then(|s| s.tasks.iter_mut().find(|r| r.id == "acme-i42"))
        {
            r.brief = Some(crate::briefs::Summary::Unreadable(
                "cannot read brief.md: permission denied".into(),
            ));
        }
        focus_task(&mut app, "acme-i42");
        let detail = screen(&app, 200, 50).join("\n");
        assert!(
            detail.contains("brief      cannot read brief.md: permission denied"),
            "{detail}"
        );
        assert!(detail.contains("b brief"), "{detail}");
        // Its title stays the branch's words: there is no sentence to show.
        assert!(
            detail.contains("move billing webhooks onto the job queue"),
            "{detail}"
        );
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_missing_brief_says_so() {
        let (_house, mut app) = demo_board(false);
        focus_task(&mut app, "acme-i42");
        press(&mut app, KeyCode::Char('b'));
        assert!(app.brief.is_none());
        assert_eq!(app.message, "no brief saved for acme-i42");
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_narrow_pane_puts_the_detail_under_the_list_and_enter_opens_it() {
        let (_house, mut app) = demo_board(false);
        focus_task(&mut app, "acme-i37");
        let lines = screen(&app, 80, 30);
        let list = lines
            .iter()
            .position(|l| l.contains("#37   Fix the flaky login-redirect test"))
            .unwrap_or_else(|| unreachable!("{lines:#?}"));
        let detail = lines
            .iter()
            .position(|l| l.contains("✓ cook ━━ ✓ inspect"))
            .unwrap_or_else(|| unreachable!("{lines:#?}"));
        assert!(list < detail, "{lines:#?}");
        press(&mut app, KeyCode::Enter);
        let opened = screen(&app, 80, 30);
        // Under the header's two rows (usage has its own) and its rule.
        assert!(
            opened
                .get(3)
                .is_some_and(|l| l.contains("● #37  Fix the flaky")),
            "the detail takes the body: {opened:#?}"
        );
        press(&mut app, KeyCode::Esc);
        assert!(!app.opened);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn nothing_is_cut_mid_word_without_an_ellipsis() {
        let (_house, app) = demo_board(false);
        for width in [60, 80, 99, 100, 120] {
            let lines = screen(&app, width, 30);
            for l in &lines {
                assert!(l.chars().count() <= usize::from(width), "{width}: {l}");
            }
            // The Q3 text is longer than any list row: it ends in "…".
            assert!(
                lines
                    .iter()
                    .any(|l| l.contains("? Q3  cook #35") && l.contains('…')),
                "{width}: {lines:#?}"
            );
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn a_resize_keeps_the_answer_being_given() {
        let (_house, mut app) = demo_board(false);
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Enter);
        for width in [120, 70, 200] {
            screen(&app, width, 36);
            assert_eq!(
                app.inbox.confirming().map(|p| p.text.as_str()),
                Some("not yet"),
                "{width}"
            );
        }
        crate::util::freeze_clock(None);
    }

    #[test]
    fn an_empty_board_says_what_to_do_next() {
        let mut app = App::blank(Some("eu"));
        app.take(Snapshot::default());
        let text = screen(&app, 100, 20);
        let all = text.join("\n");
        assert!(
            all.contains("Nothing needs you and nothing is cooking."),
            "{all}"
        );
        assert!(all.contains("n  cook an issue or a written task"), "{all}");
        assert_eq!(
            text.last().map(String::as_str),
            Some(" n new cook   / search   f filter   [ ] views   u system   r refresh   q quit")
        );
        let mut all_projects = App::blank(None);
        all_projects.take(Snapshot::default());
        let text = screen(&all_projects, 100, 20).join("\n");
        assert!(text.contains(NEEDS_PROJECT), "{text}");
        assert_eq!(press(&mut all_projects, KeyCode::Char('n')), Step::Continue);
        assert_eq!(all_projects.message, NEEDS_PROJECT);
        assert!(all_projects.new_cook.is_none());
    }

    #[test]
    fn an_unreadable_task_store_is_not_an_empty_one() {
        let mut app = App::blank(Some("eu"));
        app.take(Snapshot {
            errors: vec!["reading tasks: permission denied".into()],
            ..Snapshot::default()
        });
        let text = screen(&app, 100, 20).join("\n");
        assert!(!text.contains("Nothing needs you"), "{text}");
        assert!(text.contains("Tasks could not be read."), "{text}");
        assert!(text.contains("reading tasks: permission denied"), "{text}");
    }

    #[test]
    fn a_paused_github_account_is_in_the_header_and_said_in_full_under_system() {
        let said = "GitHub calls as dana are paused for 12 min: its rate limit is used up";
        let mut app = App::blank(Some("eu"));
        app.take(Snapshot {
            github: vec![said.into()],
            ..Snapshot::default()
        });
        for width in [160, 120, 100, 80, 60, 50, 40] {
            let text = screen(&app, width, 24).join("\n");
            assert!(text.contains("GitHub paused"), "{width}: {text}");
        }
        press(&mut app, KeyCode::Char('u'));
        let text = screen(&app, 120, 36).join("\n");
        assert!(text.contains(&format!("github    {said}")), "{text}");
        app.take(Snapshot::default());
        let text = screen(&app, 120, 36).join("\n");
        assert!(!text.contains("GitHub"), "{text}");
    }

    #[test]
    fn a_watcher_that_cannot_be_read_is_unknown_under_system() {
        let mut app = App::blank(Some("eu"));
        app.take(Snapshot {
            watcher: Some(crate::watch::Watcher::Unknown { pid: "4242".into() }),
            ..Snapshot::default()
        });
        press(&mut app, KeyCode::Char('u'));
        let text = screen(&app, 120, 36).join("\n");
        assert!(
            text.contains("? unknown · pid 4242 cannot be read"),
            "{text}"
        );
        assert!(!text.contains("running"), "{text}");
    }

    #[test]
    fn the_new_cook_line_names_what_to_type_on_the_status_line() {
        let mut app = App::blank(Some("eu"));
        app.take(Snapshot::default());
        press(&mut app, KeyCode::Char('n'));
        let text = screen(&app, 100, 20);
        assert_eq!(
            text.get(18).map(String::as_str),
            Some(" cook: #issue or a short task")
        );
        assert_eq!(
            text.last().map(String::as_str),
            Some(" ⏎ start   esc cancel")
        );
        press(&mut app, KeyCode::Char('#'));
        press(&mut app, KeyCode::Char('1'));
        assert_eq!(
            screen(&app, 100, 20).get(18).map(String::as_str),
            Some(" cook: #1")
        );
        app.workspace = true;
        app.new_cook = Some(String::new());
        assert_eq!(
            screen(&app, 40, 20).get(18).map(String::as_str),
            Some(" cook: <repo>: #issue or a short task")
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.new_cook.is_none());
    }

    #[test]
    fn a_second_cook_waits_for_the_first_answer_and_keeps_its_draft() {
        let mut app = App::blank(Some("eu"));
        let (_tx, rx) = mpsc::channel();
        app.cook_rx = Some(rx);
        app.new_cook = Some("fix the export page".into());
        app.new_cook_key(KeyCode::Enter);
        assert_eq!(app.message, "a cook is still starting: wait for its answer");
        assert_eq!(app.new_cook.as_deref(), Some("fix the export page"));
    }

    #[test]
    fn switching_views_closes_a_line_being_typed_and_an_opened_task() {
        let (_house, mut app) = demo_board(false);
        press(&mut app, KeyCode::Char('n'));
        app.switch(View::Issues);
        assert!(app.new_cook.is_none());
        app.switch(View::Tasks);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('x'));
        app.switch(View::Questions);
        assert!(!app.searching);
        // The search still narrows the list; only typing stopped.
        assert_eq!(app.query, "x");
        app.switch(View::Tasks);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.query, "");
        focus_task(&mut app, "acme-i37");
        press(&mut app, KeyCode::Enter);
        assert!(app.opened);
        press(&mut app, KeyCode::Tab);
        assert!(!app.opened);
        crate::util::freeze_clock(None);
    }

    #[test]
    fn the_issues_view_lists_ready_issues_first() {
        let mut app = App::blank(Some("eu"));
        app.take(Snapshot::default());
        app.issues
            .take(vec![(None, Ok(crate::board_issues::tests::fixture()))]);
        app.switch(View::Issues);
        let lines = screen(&app, 100, 20);
        // The list, left of the rule.
        let list: Vec<String> = lines
            .iter()
            .map(|l| l.split('│').next().unwrap_or_default().to_owned())
            .collect();
        let at = |needle: &str| {
            list.iter()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| unreachable!("{needle} not in {lines:#?}"))
        };
        assert!(at("READY TO COOK") < at("#3 ") && at("#3 ") < at("#5 "));
        assert!(at("#5 ") < at("WAITING") && at("WAITING") < at("#4 "));
        assert!(lines[0].contains(" Issues 2 "), "{lines:#?}");
        assert!(
            lines.iter().any(|l| l.contains("⏎ starts a cook on #3")),
            "{lines:#?}"
        );
        assert_eq!(
            lines.last().map(String::as_str),
            Some(" ⏎ cook   ↑↓ select   r refresh   [ ] views   u system   q quit")
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Step::Continue);
        assert!(app.cook_rx.is_none());
        assert_eq!(app.message, "#4 waits: blocked by #9");
    }

    #[test]
    fn enter_on_the_all_projects_issues_view_explains() {
        let mut app = App::blank(None);
        app.view = View::Issues;
        assert_eq!(press(&mut app, KeyCode::Enter), Step::Continue);
        assert!(app.cook_rx.is_none());
        assert_eq!(app.message, NEEDS_PROJECT);
        // Loading is refused too: there is no project to read.
        press(&mut app, KeyCode::Char('r'));
        assert!(!app.issues.loading());
        assert_eq!(press(&mut app, KeyCode::Char('q')), Step::Quit);
    }

    #[test]
    fn issues_read_before_the_first_snapshot_show_before_enter_acts() {
        let mut app = App::blank(Some("eu"));
        app.issues
            .take(vec![(None, Ok(crate::board_issues::tests::fixture()))]);
        app.view = View::Issues;
        // Not drawn yet: Enter does nothing.
        assert!(app.issues.enter().is_none());
        let lines = screen(&app, 100, 20);
        assert!(
            lines.iter().any(|l| l.contains("▌#3")),
            "the rows show without a snapshot: {lines:#?}"
        );
        assert!(app.issues.enter().is_some());
    }

    #[test]
    fn the_memory_view_shows_files_and_proposals_with_its_keys() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let memory = kitchn_core::Memory::new(&Home::new(tmp.path()), "eu", 4096)
            .unwrap_or_else(|e| unreachable!("{e}"));
        memory
            .append(
                kitchn_core::MemoryFile::All,
                "- 2026-12-18 (owner): use just",
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        memory
            .propose(
                "eu-i3",
                "cook",
                kitchn_core::MemoryFile::Cook,
                &kitchn_core::Fact::new("ci is slow").unwrap_or_else(|e| unreachable!("{e}")),
                "2026-12-18T10:00:00Z",
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut app = App::blank(Some("eu"));
        app.take(Snapshot::default());
        app.memory = crate::board_memory::MemoryTab::over(memory);
        let tasks = screen(&app, 120, 30).join("\n");
        assert!(tasks.contains(" Memory 1 "), "{tasks}");
        app.switch(View::Memory);
        let text = screen(&app, 120, 30);
        let all = text.join("\n");
        for want in [
            "all.md  31 / 4096 bytes",
            "    - 2026-12-18 (owner): use just",
            "TO REVIEW",
            "eu-i3 → cook.md: ci is slow",
            "  20261218-100000-",
        ] {
            assert!(all.contains(want), "missing {want:?}:\n{all}");
        }
        assert_eq!(
            text.last().map(String::as_str),
            Some(" e edit file   ↑↓ select   r refresh   [ ] views   u system   q quit")
        );
    }

    #[test]
    fn a_message_takes_the_status_line_and_refreshing_clears() {
        let mut app = App::blank(Some("eu"));
        app.message = "#4 waits: blocked by #9".into();
        app.take(Snapshot::default());
        let text = screen(&app, 30, 10);
        assert!(
            text.iter().any(|l| l == " #4 waits: blocked by #9"),
            "{text:#?}"
        );
        app.message = REFRESHING.into();
        app.take(Snapshot::default());
        assert_eq!(app.message, "");
        app.message = "kept".into();
        app.take(Snapshot::default());
        assert_eq!(app.message, "kept");
    }

    #[test]
    fn the_demo_only_says_what_an_action_would_do() {
        let (_house, mut app) = demo_board(false);
        focus_task(&mut app, "acme-i37");
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(app.message, "demo: would bring up its terminal in Rex");
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.message, "demo: nothing to read again");
        press(&mut app, KeyCode::Char('n'));
        for c in "#45".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.message, "demo: would start a cook on #45");
        assert!(app.cook_rx.is_none());
        crate::util::freeze_clock(None);
    }
    #[test]
    fn known_projects_lists_sous_chefs_and_rejects_nothing_known() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(known_projects(&home), [] as [String; 0]);
        fs::create_dir_all(tmp.path().join("sous/eu-fstp")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(known_projects(&home), ["eu-fstp"]);
        // A project the owner only remembered facts for so far.
        fs::create_dir_all(tmp.path().join("projects/kitchen/memory"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        // A project folder without memory is not one.
        fs::create_dir_all(tmp.path().join("projects/stray"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(known_projects(&home), ["eu-fstp", "kitchen"]);
    }

    #[test]
    fn a_stuck_question_shows_though_its_sous_chef_is_off() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert!(stuck_questions_of_off_sous(&home, None, &[]).is_empty());
        fs::create_dir_all(tmp.path().join("sous/acme")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(tmp.path().join("sous/acme/off"), "").unwrap_or_else(|e| unreachable!("{e}"));
        let sous = crate::sous::task_id("acme").unwrap_or_else(|e| unreachable!("{e}"));
        let key = kitchn_core::IncidentRef {
            task: TaskId::new("acme-i1").unwrap_or_else(|e| unreachable!("{e}")),
            run: "2026-12-21T10:00:00Z".into(),
            n: 1,
        };
        let options = ["recover".to_owned(), "park".to_owned(), "close".to_owned()];
        for incident in [None, Some(&key)] {
            kitchn_core::record_question(
                &home,
                &sous,
                kitchn_core::Asking {
                    text: "acme-i1 is stuck: unknown",
                    options: &options,
                    recommended: Some(1),
                    action: Some(kitchn_core::AskAction::Restart),
                    about: Some("acme-i1"),
                    incident,
                    why: None,
                    notes: &[],
                },
                "2026-12-21T10:01:00Z",
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        }
        // Only the one kitchn asked about a failure, its sous-chef named.
        let rows = stuck_questions_of_off_sous(&home, None, &[]);
        assert_eq!(rows.len(), 1);
        assert!(rows.iter().all(|r| r.to_owner && r.n == 2), "{rows:?}");
        // Another project's board leaves it out; a sous-chef shown already
        // lists its own questions.
        assert!(stuck_questions_of_off_sous(&home, Some("other"), &[]).is_empty());
        let shown = SousRow {
            name: "acme".into(),
            alive: Some(false),
            read: true,
            block: None,
            fresh: false,
            context: None,
        };
        assert!(stuck_questions_of_off_sous(&home, None, &[shown]).is_empty());
    }

    /// A house of three cooks on project `shop` and one question from the
    /// first, with a `rex` that answers only once `release` exists (giving up
    /// after 30 s), logging each call to `calls`.
    fn slow_house() -> (tempfile::TempDir, Home, RexCli) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        for n in 1..=3 {
            let mut meta: TaskMeta = serde_json::from_value(serde_json::json!({
                "id": format!("shop-i{n}"), "role": "cook", "repo": "acme/shop",
                "root": "/r/shop", "agent": "claude", "block": format!("block:{n}"),
                "issue": n
            }))
            .unwrap_or_else(|e| unreachable!("{e}"));
            home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
            if n == 1 {
                kitchn_core::ask(
                    &home,
                    &mut meta,
                    kitchn_core::Asking::text("Which base?"),
                    "t1",
                )
                .unwrap_or_else(|e| unreachable!("{e}"));
            }
        }
        let dir = tmp.path().display().to_string();
        let script = tmp.path().join("rex");
        crate::test_exe::write(
            &script,
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{dir}/calls'\necho $$ >> '{dir}/pids'\ni=0\n\
                 while [ ! -e '{dir}/release' ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done\n\
                 case \"$*\" in *program_status*) echo '{{\"records\":[{{\"state\":\"working\"}}]}}';; \
                 *) echo '{{}}';; esac\n"
            ),
        );
        (tmp, home, RexCli::with_bin(script))
    }

    /// How many times the fake `rex` of [`slow_house`] was run.
    fn rex_calls(tmp: &tempfile::TempDir) -> usize {
        fs::read_to_string(tmp.path().join("calls")).map_or(0, |t| t.lines().count())
    }

    #[test]
    fn the_board_shows_its_tasks_and_takes_keys_before_rex_answers() {
        let (tmp, home, rex) = slow_house();
        let scope = kitchn_core::child::Scope::new(Duration::from_secs(60));
        let (refresh_tx, refresh_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let pace = reader::Pace {
            refresh: Duration::from_millis(100),
            read_limit: Duration::from_secs(60),
        };
        reader::spawn(
            refresh_rx,
            tx,
            home,
            rex,
            Some("shop".into()),
            pace,
            reader::Bounds {
                scope: scope.clone(),
                alive: mpsc::channel().0,
            },
        );
        let first = rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|e| unreachable!("no first snapshot: {e}"));
        // Every task and the question, each task's state still being read.
        let ids: Vec<&str> = first.tasks.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["shop-i1", "shop-i2", "shop-i3"]);
        assert!(
            first
                .tasks
                .iter()
                .all(|r| r.read == StateRead::Reading && r.stage == READING)
        );
        assert_eq!(first.questions.len(), 1);
        let mut app = App::blank(Some("shop"));
        // Its issues are read: the Issues view starts no `kitchn next`.
        app.issues.take(Vec::new());
        app.take(first);
        let text = screen(&app, 120, 20).join("\n");
        assert!(text.contains("shop-i2"), "{text}");
        assert!(text.contains("Which base?"), "{text}");
        // Keys act while Rex has not answered.
        assert_eq!(press(&mut app, KeyCode::Tab), Step::Continue);
        assert_eq!(press(&mut app, KeyCode::Tab), Step::Continue);
        assert_eq!(app.view, View::Questions);
        refresh_tx.send(()).unwrap_or_else(|e| unreachable!("{e}"));
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.view, View::Tasks);
        assert_eq!(press(&mut app, KeyCode::Char('q')), Step::Quit);
        // Nothing read twice while it is under way, however many rounds ask.
        let deadline = Instant::now() + Duration::from_secs(10);
        while rex_calls(&tmp) < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(rex_calls(&tmp), 3);
        // Once Rex answers, the states fill in.
        fs::write(tmp.path().join("release"), "").unwrap_or_else(|e| unreachable!("{e}"));
        let deadline = Instant::now() + Duration::from_secs(20);
        let read = loop {
            let snap = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| unreachable!("the states never came: {e}"));
            if snap.tasks.iter().all(|r| r.read == StateRead::Read) {
                break snap;
            }
        };
        assert!(
            read.tasks
                .iter()
                .all(|r| r.state == TaskState::Working && r.stage != READING),
            "{:?}",
            read.tasks
        );
        scope.close();
    }

    #[test]
    fn a_new_question_shows_within_a_second_while_rex_hangs() {
        let (tmp, home, rex) = slow_house();
        let scope = kitchn_core::child::Scope::new(Duration::from_secs(60));
        let (_refresh_tx, refresh_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        // Rounds as the live board's: only the questions come sooner.
        reader::spawn(
            refresh_rx,
            tx,
            home.clone(),
            rex,
            Some("shop".into()),
            reader::Pace::LIVE,
            reader::Bounds {
                scope: scope.clone(),
                alive: mpsc::channel().0,
            },
        );
        let first = rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|e| unreachable!("no first snapshot: {e}"));
        assert_eq!(first.questions.len(), 1);
        let id = TaskId::new("shop-i2").unwrap_or_else(|e| unreachable!("{e}"));
        let mut meta = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::ask(
            &home,
            &mut meta,
            kitchn_core::Asking::text("Ship it?"),
            "t2",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let asked = Instant::now();
        let seen = loop {
            let snap = rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|e| unreachable!("the question never came: {e}"));
            if snap.questions.len() == 2 {
                break (asked.elapsed(), snap);
            }
        };
        assert!(seen.0 < Duration::from_secs(1), "took {:?}", seen.0);
        assert!(seen.1.questions.iter().any(|q| q.text == "Ship it?"));
        // Rex has still not answered.
        assert!(seen.1.tasks.iter().all(|r| r.read == StateRead::Reading));
        fs::write(tmp.path().join("release"), "").unwrap_or_else(|e| unreachable!("{e}"));
        scope.close();
    }

    #[test]
    fn a_read_past_its_limit_frees_its_slot_and_the_board_goes_on() {
        let (tmp, home, rex) = slow_house();
        let scope = kitchn_core::child::Scope::new(Duration::from_secs(60));
        let (_refresh_tx, refresh_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let pace = reader::Pace {
            refresh: Duration::from_millis(100),
            read_limit: Duration::from_millis(200),
        };
        reader::spawn(
            refresh_rx,
            tx,
            home,
            rex,
            Some("shop".into()),
            pace,
            reader::Bounds {
                scope: scope.clone(),
                alive: mpsc::channel().0,
            },
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while rex_calls(&tmp) < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Rounds go on past the stuck reads: the records are read again.
        let mut rounds = std::collections::BTreeSet::new();
        let mut last = Snapshot::default();
        while rounds.len() < 4 {
            last = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| unreachable!("the rounds stopped: {e}"));
            assert!(last.tasks.iter().all(|r| r.read != StateRead::Read));
            rounds.insert(last.round);
        }
        // Past its limit a read says Rex has not answered, and the board
        // reports its status to Rex all the same.
        assert!(
            last.tasks.iter().all(|r| r.read == StateRead::NoAnswer),
            "{:?}",
            last.tasks
        );
        let mut app = App::blank(Some("shop"));
        app.take(last);
        let mut out = Vec::new();
        app.report_status(&mut out)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!out.is_empty(), "no status reported");
        let text = screen(&app, 120, 20).join("\n");
        assert!(text.contains("Rex has not answered"), "{text}");
        // A stuck read is never started again while it is under way.
        assert_eq!(rex_calls(&tmp), 3);
        fs::write(tmp.path().join("release"), "").unwrap_or_else(|e| unreachable!("{e}"));
        scope.close();
    }

    #[test]
    fn the_reader_stops_once_the_board_is_gone() {
        let (tmp, home, rex) = slow_house();
        let scope = kitchn_core::child::Scope::new(Duration::from_secs(60));
        fs::write(tmp.path().join("release"), "").unwrap_or_else(|e| unreachable!("{e}"));
        let (refresh_tx, refresh_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let (alive, stopped) = mpsc::channel::<()>();
        let pace = reader::Pace {
            refresh: Duration::from_millis(50),
            read_limit: Duration::from_secs(5),
        };
        reader::spawn(
            refresh_rx,
            tx,
            home,
            rex,
            Some("shop".into()),
            pace,
            reader::Bounds {
                scope: scope.clone(),
                alive,
            },
        );
        rx.recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|e| unreachable!("{e}"));
        drop(rx);
        drop(refresh_tx);
        // Its next send fails and it ends; the reads it started end within
        // their limit. Every one of its threads holds `alive`: the channel
        // disconnects only once none runs, so no rex call can come after.
        assert_eq!(
            stopped.recv_timeout(Duration::from_secs(30)),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "the reader kept running"
        );
        let calls = rex_calls(&tmp);
        scope.close();
        assert_eq!(rex_calls(&tmp), calls, "a rex call after the reader ended");
    }

    /// A look at task `id` in `state`, read at `read_at`.
    fn look_of(state: TaskState, read_at: &str) -> reader::Look {
        reader::Look {
            state,
            facts: None,
            ready: None,
            stand: None,
            error: None,
            read_at: read_at.into(),
        }
    }

    #[test]
    fn a_waiting_planner_says_what_for_until_its_record_settles_it() {
        use crate::planner::{On, Stand};
        let planner: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-plan-export", "role": "gardener", "repo": "acme/shop",
            "root": "/work/acme", "agent": "claude", "block": "block:1",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let shown = |m: &TaskMeta, stand| {
            let mut look = look_of(TaskState::Working, "2026-12-25T10:00:00Z");
            look.stand = stand;
            let row = with_look(m, base_row(&home, m, None), &look);
            let place = look::place(&row);
            (place.lane, place.why, row.stage)
        };
        let waits = "waiting for the answer to its Q2";
        let stand = Some(Stand::Waiting(On::Answer(2)));
        assert_eq!(
            shown(&planner, stand.clone()),
            (Lane::Waiting, waits.into(), waits.into())
        );
        assert_eq!(
            shown(&planner, Some(Stand::Working)),
            (Lane::Working, "working".into(), "working".into())
        );
        assert_eq!(shown(&planner, None).0, Lane::Working);
        let mut done = planner;
        done.done = Some(kitchn_core::MarkedDone {
            at: "2026-12-25T10:01:00Z".into(),
            why: "merged".into(),
        });
        assert_eq!(shown(&done, stand).0, Lane::Settled);
    }

    #[test]
    fn a_cook_whose_answer_is_not_typed_yet_is_not_shown_cooking() {
        use crate::planner::{On, Stand};
        let mut look = look_of(TaskState::Working, "2026-12-25T10:00:00Z");
        look.facts = Some(crate::lane::CookFacts {
            inspection: String::new(),
            step: crate::board_detail::Stage::Cooking,
            waiting: None,
        });
        let shown = |look: &reader::Look| {
            let r = with_look(&task("/r/p"), row("p-i1", TaskState::Working, true), look);
            let place = look::place(&r);
            (place.lane, place.why, r.stage)
        };
        assert_eq!(
            shown(&look),
            (Lane::Working, "cooking".into(), "cooking".into())
        );
        let busy = crate::message::Waits::Busy(crate::screen::Busy::NoPrompt);
        look.stand = Some(Stand::Waiting(On::Delivery(busy)));
        let waits = "waiting to deliver: the pane shows no empty prompt";
        assert_eq!(shown(&look), (Lane::Waiting, waits.into(), waits.into()));
    }

    #[test]
    fn a_ready_cook_waits_until_its_pull_request_is_in_review() {
        use crate::board_detail::Stage;
        use crate::lane::CookFacts;
        use crate::ready::ReadyFor;
        let shown = |step, waiting, pr| {
            let mut meta = task("/r/p");
            meta.pr = pr;
            let mut look = look_of(TaskState::Done, "2026-12-21T10:00:05Z");
            look.ready = Some(ReadyFor::PullRequest);
            look.facts = Some(CookFacts {
                inspection: String::new(),
                step,
                waiting,
            });
            let r = with_look(&meta, row("p-i1", TaskState::Working, true), &look);
            (look::place(&r).lane, r.stage)
        };
        assert_eq!(
            shown(Stage::ToInspect, Some(Waiting::Push(1)), None),
            (Lane::Waiting, "ready for its pull request".into())
        );
        assert_eq!(
            shown(Stage::Inspecting, Some(Waiting::Push(1)), None).0,
            Lane::Working
        );
        // Opened from that head, the mark still on the record.
        assert_eq!(
            shown(Stage::InReview, None, Some(12)),
            (Lane::Settled, "PR #12".into())
        );
    }

    #[test]
    fn a_finished_cook_names_the_job_it_waits_for() {
        use crate::board_detail::Stage;
        let mut meta = task("/r/p");
        meta.extra.insert(
            crate::ready::READY_WAITS.into(),
            serde_json::json!({"kind": "job", "id": 3, "name": "check"}),
        );
        let mut look = look_of(TaskState::Done, "2026-12-21T10:00:05Z");
        look.facts = Some(crate::lane::CookFacts {
            inspection: String::new(),
            step: Stage::Ready,
            waiting: Some(Waiting::Job),
        });
        let shown = with_look(&meta, row("p-i1", TaskState::Working, true), &look);
        let at = look::place(&shown);
        assert_eq!(
            (at.lane, at.why.as_str(), shown.stage.as_str()),
            (
                Lane::Working,
                "waits for its job 3 (check)",
                "waits for its job 3 (check)"
            )
        );
    }

    #[test]
    fn a_look_older_than_the_watchers_settled_state_gives_way_to_it() {
        let meta = task("/r/p");
        let records = |settled_at: Option<&str>| Records {
            tasks: vec![(meta.clone(), {
                let mut r = row("p-i1", TaskState::Failed, true);
                r.read = StateRead::Reading;
                r
            })],
            settled_at: settled_at
                .map(|at| ("p-i1".to_owned(), at.to_owned()))
                .into_iter()
                .collect(),
            ..Records::default()
        };
        let found = reader::Found {
            looks: [(
                "p-i1".to_owned(),
                look_of(TaskState::Working, "2026-12-21T10:00:05Z"),
            )]
            .into(),
            ..reader::Found::default()
        };
        let shown = |r: &Records| {
            let snap = assemble(r, &found);
            snap.tasks
                .first()
                .map_or_else(|| unreachable!("no row"), |t| (t.state.clone(), t.read))
        };
        // The watcher settled it failed after the look: that shows, pending.
        assert_eq!(
            shown(&records(Some("2026-12-21T10:00:09Z"))),
            (TaskState::Failed, StateRead::Reading)
        );
        // Settled before the look, or never: the look shows.
        for at in [
            Some("2026-12-21T10:00:01Z"),
            Some("2026-12-21T10:00:05Z"),
            None,
        ] {
            assert_eq!(
                shown(&records(at)),
                (TaskState::Working, StateRead::Read),
                "{at:?}"
            );
        }
        // An overdue read without a look says Rex has not answered.
        let overdue = reader::Found {
            overdue: ["p-i1".to_owned()].into(),
            ..reader::Found::default()
        };
        let snap = assemble(&records(None), &overdue);
        assert_eq!(
            snap.tasks.first().map(|t| t.read),
            Some(StateRead::NoAnswer)
        );
    }

    #[test]
    fn the_focused_detail_is_read_again_per_round_or_when_its_state_changes() {
        let (demo, _) = demo_board(false);
        let mut app = App::blank(Some("acme"));
        let snap = |round: u64, state: TaskState| Snapshot {
            round,
            ..snap_of(vec![row("acme-i37", state, true)], 0)
        };
        app.take(snap(1, TaskState::Working));
        assert!(app.panel.wanted.take().is_some(), "first snapshot reads it");
        // As if read: the demo's detail of that task.
        app.panel.shown = demo.detail("acme-i37").map(Box::new);
        assert!(app.panel.shown.is_some());
        // Another task's answer in the same round: not read again.
        app.take(snap(1, TaskState::Working));
        assert!(app.panel.wanted.is_none());
        // Its own state changed: read again.
        app.take(snap(1, TaskState::Blocked("permission".into())));
        assert!(app.panel.wanted.take().is_some());
        // A new round: read again.
        app.take(snap(2, TaskState::Blocked("permission".into())));
        assert!(app.panel.wanted.take().is_some());
        crate::util::freeze_clock(None);
    }

    /// Whether process `pid` runs (a zombie counts as gone).
    fn runs(pid: &str) -> bool {
        Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .is_ok_and(|o| {
                let stat = String::from_utf8_lossy(&o.stdout);
                o.status.success() && !stat.trim().is_empty() && !stat.contains('Z')
            })
    }

    #[test]
    fn closing_the_board_kills_its_hung_reads_and_starts_none() {
        let (tmp, home, rex) = slow_house();
        let scope = kitchn_core::child::Scope::new(Duration::from_secs(60));
        let (_refresh_tx, refresh_rx) = mpsc::channel();
        let (tx, _rx) = mpsc::channel();
        let pace = reader::Pace {
            refresh: Duration::from_millis(50),
            read_limit: Duration::from_millis(100),
        };
        reader::spawn(
            refresh_rx,
            tx,
            home,
            rex,
            Some("shop".into()),
            pace,
            reader::Bounds {
                scope: scope.clone(),
                alive: mpsc::channel().0,
            },
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while rex_calls(&tmp) < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(200));
        let pids = fs::read_to_string(tmp.path().join("pids")).unwrap_or_default();
        let pids: Vec<&str> = pids.lines().collect();
        assert_eq!(pids.len(), 3, "{pids:?}");
        assert!(pids.iter().all(|p| runs(p)), "Rex hangs before the close");
        scope.close();
        std::thread::sleep(Duration::from_millis(300));
        assert!(pids.iter().all(|p| !runs(p)), "a Rex outlived the board");
        // Rounds go on until the reader notices, but start no Rex.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(rex_calls(&tmp), 3);
    }

    #[test]
    fn a_rex_past_its_deadline_is_no_answer_not_a_failure() {
        let (tmp, home, rex) = slow_house();
        // Rex's children get 300 ms, the read 60 s: the deadline ends it.
        let scope = kitchn_core::child::Scope::new(Duration::from_millis(300));
        let (_refresh_tx, refresh_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let pace = reader::Pace {
            refresh: Duration::from_secs(60),
            read_limit: Duration::from_secs(60),
        };
        reader::spawn(
            refresh_rx,
            tx,
            home,
            rex,
            Some("shop".into()),
            pace,
            reader::Bounds {
                scope: scope.clone(),
                alive: mpsc::channel().0,
            },
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let snap = loop {
            let snap = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| unreachable!("no answer came: {e}"));
            if snap.tasks.iter().all(|r| r.read == StateRead::NoAnswer) {
                break snap;
            }
        };
        // Shown as last known (none settled: starting), never failed.
        assert!(
            snap.tasks.iter().all(|r| r.state == TaskState::Starting),
            "{:?}",
            snap.tasks
        );
        assert!(snap.errors.is_empty(), "{:?}", snap.errors);
        scope.close();
        let _ = tmp;
    }

    #[test]
    fn a_task_started_from_a_worktree_joins_its_projects_board_once_git_confirms() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let base = tmp
            .path()
            .canonicalize()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let git = |dir: &Path, args: &[&str]| {
            let ok = Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(dir)
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(ok, "git {args:?}");
        };
        let main = base.join("shop");
        fs::create_dir_all(&main).unwrap_or_else(|e| unreachable!("{e}"));
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "i"]);
        let wt = base.join("shop-wt");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "fix",
                &wt.display().to_string(),
            ],
        );
        let home = Home::new(base.join("kr"));
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-i9", "role": "cook", "repo": "acme/shop",
            "root": wt, "agent": "claude"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        // Placed by its record first: the worktree's folder, not shop.
        let first = read_records(&home, Some("shop"));
        assert!(first.tasks.is_empty());
        assert_eq!(first.unconfirmed, std::slice::from_ref(&wt));
        let scope = kitchn_core::child::Scope::new(Duration::from_secs(30));
        let (_refresh_tx, refresh_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let pace = reader::Pace {
            refresh: Duration::from_secs(60),
            read_limit: Duration::from_secs(60),
        };
        reader::spawn(
            refresh_rx,
            tx,
            home,
            RexCli::with_bin("/usr/bin/false"),
            Some("shop".into()),
            pace,
            reader::Bounds {
                scope: scope.clone(),
                alive: mpsc::channel().0,
            },
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let snap = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| unreachable!("it never joined: {e}"));
            if snap.tasks.iter().any(|r| r.id == "shop-i9") {
                break;
            }
        }
        scope.close();
    }
}
