//! `kitchn board`: a live table of open tasks, sous-chefs and free disk, and a
//! Questions tab where the owner answers workers' open questions.
//!
//! A background thread reads the tasks every few seconds (state rules ask Rex
//! about each pane), so the screen never waits on Rex.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use kitchn_core::{
    Home, Rex, RexCli, Role, TaskMeta, TaskState, open_questions, output_path, state_of,
};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, TableState, Wrap};

use crate::board_questions::{Action as InboxAction, Click, Inbox, QuestionRow};
use crate::board_status::BoardStatus;
use ratatui::{DefaultTerminal, Frame};

mod demo;
mod look;
mod pass;
pub(crate) mod preview;
mod rail;
#[cfg(test)]
mod snapshots;

const REFRESH: Duration = Duration::from_secs(5);
/// The board's title when it shows every project.
const ALL_PROJECTS: &str = "all projects";

/// The project a board shows: a checkout's folder name (`eu-fstp`), its
/// workspace's (see [`crate::workspace`]), or all.
fn project_of(m: &TaskMeta) -> String {
    crate::workspace::project_of_root(&m.root)
}

/// Whether a task belongs on a board for `project` (`None`: every project).
fn on_board(project: Option<&str>, m: &TaskMeta) -> bool {
    project.is_none_or(|p| project_of(m) == p)
}

/// The projects kitchn knows: open tasks' checkouts, sous-chefs, and
/// projects that so far have only memory.
fn known_projects(home: &Home) -> Vec<String> {
    let mut names: Vec<String> = home
        .open_tasks()
        .map(|(open, _)| open.iter().map(project_of).collect())
        .unwrap_or_default();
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
struct TaskRow {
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
    /// What the work is, from its branch: "coordinator board a proposal".
    title: String,
    /// Its latest ping: (when, what, next).
    ping: Option<(String, String, Option<String>)>,
    /// When it was last heard from (ISO UTC).
    heard: Option<String>,
    /// Its report's outcome line, if any.
    outcome: Option<String>,
    /// A cook's branch.
    branch: Option<String>,
    /// A finished cook's work left for the owner: commits GitHub does not
    /// have (count), or no pull request yet. None when nothing waits.
    waiting: Option<Waiting>,
}

/// What a finished cook's work waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    /// Commits GitHub does not have.
    Push(usize),
    /// Pushed or never pushed, with no pull request.
    Pr,
}

/// What waits on a finished, not hand-closed cook: read from git locally.
fn waiting_of(m: &TaskMeta, state: &TaskState) -> Option<Waiting> {
    if m.role != Role::Cook || *state != TaskState::Done || m.done.is_some() {
        return None;
    }
    match crate::push::preview(m, String::new()).map(|p| p.commits.len()) {
        Some(n) if n > 0 => Some(Waiting::Push(n)),
        _ if m.pr.is_none() => Some(Waiting::Pr),
        _ => None,
    }
}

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

/// An inspection verdict as plain text: no markdown marks.
fn plain(text: &str) -> String {
    text.replace(['*', '`'], "")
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
    alive: bool,
    /// It last started fresh: its session could not be resumed.
    fresh: bool,
}

/// Everything on screen, read in one pass.
#[derive(Debug, Clone, Default)]
struct Snapshot {
    tasks: Vec<TaskRow>,
    questions: Vec<QuestionRow>,
    /// Answered questions, newest answer first.
    answered: Vec<QuestionRow>,
    sous: Vec<SousRow>,
    /// Open questions from a sous-chef to the owner.
    owner_questions: usize,
    /// Whether a task with no row of its own works: a cook's inspection.
    folded_working: bool,
    free: String,
    /// Claude's and Codex's remaining usage.
    usage: Vec<crate::usage::Reading>,
    errors: Vec<String>,
}

/// The first line of `path` that starts with `key` (case ignored), without it.
fn field(path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    text.lines().find_map(|l| {
        let head = l.get(..key.len())?;
        head.eq_ignore_ascii_case(key)
            .then(|| l.get(key.len()..).unwrap_or_default().trim().to_owned())
    })
}

fn what(m: &TaskMeta) -> String {
    match m.role {
        Role::Cook => format!(
            "cook #{}",
            m.issue.map_or_else(|| "?".into(), |n| n.to_string())
        ),
        Role::Expediter => format!("PR #{}", m.pr.map_or_else(|| "?".into(), |n| n.to_string())),
        Role::Inspector => "inspection".into(),
        Role::Gardener => "plan".into(),
        Role::Commis => "research".into(),
    }
}

fn detail(home: &Home, m: &TaskMeta) -> String {
    let out = output_path(home, m);
    let d = match m.role {
        Role::Cook => field(&out, "Outcome:"),
        Role::Inspector => field(&out, "Verdict:").map(|v| {
            format!(
                "{v} · of {}",
                m.subject.as_ref().map_or("?", |s| s.as_str())
            )
        }),
        Role::Expediter => field(&out, "Verdict:"),
        Role::Gardener => m.extra_str("goal"),
        Role::Commis => m.extra_str("question"),
    };
    let base = d.unwrap_or_default();
    match (&m.branch, m.role) {
        (Some(b), Role::Cook) if base.is_empty() => b.clone(),
        (Some(b), Role::Cook) => format!("{base} · {b}"),
        _ => base,
    }
}

fn free_disk(home: &Home) -> String {
    let out = Command::new("df").arg("-h").arg(home.root()).output();
    out.ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|t| {
            t.lines()
                .nth(1)
                .and_then(|l| l.split_whitespace().nth(3))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "?".into())
}

fn sous(home: &Home, rex: &impl Rex, project: Option<&str>) -> Vec<SousRow> {
    let Ok(dirs) = fs::read_dir(home.root().join("sous")) else {
        return Vec::new();
    };
    let mut rows: Vec<SousRow> = dirs
        .filter_map(std::result::Result::ok)
        .filter_map(|d| {
            let text = fs::read_to_string(d.path().join("meta.json")).ok()?;
            let v: serde_json::Value = serde_json::from_str(&text).ok()?;
            let name = v.get("name")?.as_str()?.to_owned();
            let alive = v
                .get("block")
                .and_then(|b| b.as_str())
                .and_then(|b| kitchn_core::BlockId::new(b).ok())
                .is_some_and(|b| rex.program_status(&b).ok().flatten().is_some());
            let off = d.path().join("off").exists();
            let fresh = v.get("fresh_start").is_some_and(|f| !f.is_null());
            (!off && project.is_none_or(|p| p == name)).then_some(SousRow { name, alive, fresh })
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
                .map(|q| QuestionRow::new(&q, format!("sous-chef · {}", s.name)))
        })
        .collect()
}

/// For a question about a push or a pull request: what it would send, read
/// from git. Older questions without an action count when they say "push".
fn push_preview(q: &QuestionRow, open: &[TaskMeta]) -> Option<crate::push::PushPreview> {
    use kitchn_core::AskAction;
    let pushes = match q.action {
        Some(AskAction::Push | AskAction::Pr) => true,
        None => q.text.to_lowercase().contains("push"),
        Some(_) => false,
    };
    if !pushes {
        return None;
    }
    let cook = crate::push::subject(&q.task, q.about.as_deref(), &q.text, open)?;
    crate::push::preview(cook, what(cook))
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
    answered
}

/// A cook's inspections, folded into its row: the latest verdict and how many.
fn inspections(home: &Home, open: &[TaskMeta], cook: &TaskMeta, rex: &RexCli) -> String {
    let mine: Vec<&TaskMeta> = open
        .iter()
        .filter(|m| m.role == Role::Inspector && m.subject.as_ref() == Some(&cook.id))
        .collect();
    let Some(last) = mine.last() else {
        return String::new();
    };
    let verdict = match state_of(home, last, rex) {
        Ok(TaskState::Done) => {
            field(&output_path(home, last), "Verdict:").unwrap_or_else(|| "?".into())
        }
        Ok(s) => s.to_string(),
        Err(_) => "?".into(),
    };
    if mine.len() > 1 {
        format!("{verdict} ({})", mine.len())
    } else {
        verdict
    }
}

fn snapshot(home: &Home, rex: &RexCli, project: Option<&str>) -> Snapshot {
    let mut snap = Snapshot {
        free: free_disk(home),
        usage: crate::usage::read(home),
        sous: sous(home, rex, project),
        ..Snapshot::default()
    };
    match home.open_tasks() {
        Ok((open, bad)) => {
            snap.errors.extend(bad.iter().map(ToString::to_string));
            let open: Vec<TaskMeta> = open.into_iter().filter(|m| on_board(project, m)).collect();
            snap.questions = open_questions(home, &open)
                .into_iter()
                .map(|q| {
                    let who = open
                        .iter()
                        .find(|m| m.id == q.task)
                        .map_or_else(|| q.task.to_string(), what);
                    QuestionRow::new(&q, who)
                })
                .collect();
            let to_owner = sous_questions(home, &snap.sous);
            snap.owner_questions = to_owner.len();
            snap.questions.extend(to_owner);
            for q in &mut snap.questions {
                q.push = push_preview(q, &open);
            }
            snap.answered = answered_questions(home, &open, &snap.sous);
            snap.questions.sort_by(|a, b| a.asked_at.cmp(&b.asked_at));
            let cooks: Vec<_> = open
                .iter()
                .filter(|m| m.role == Role::Cook)
                .map(|m| m.id.clone())
                .collect();
            let folded = |m: &TaskMeta| {
                m.role == Role::Inspector && m.subject.as_ref().is_some_and(|s| cooks.contains(s))
            };
            snap.folded_working = open.iter().filter(|m| folded(m)).any(|m| {
                let read = state_of(home, m, rex);
                crate::status::steady_state(home, m, read).is_ok_and(|s| s.is_live())
            });
            // A cook's inspections show in its row.
            for m in open.iter().filter(|m| !folded(m)) {
                let m = m.clone();
                let inspection = if m.role == Role::Cook {
                    plain(&inspections(home, &open, &m, rex))
                } else {
                    String::new()
                };
                let read = state_of(home, &m, rex);
                if let Err(e) = &read {
                    snap.errors.push(format!("{}: {e}", m.id));
                }
                // A read error shows in the errors; the state shown is the
                // one the watcher settled, failed when it settled none.
                let state =
                    crate::status::steady_state(home, &m, read).unwrap_or(TaskState::Failed);
                let mut step = None;
                let (stage_label, stage_color) = if m.role == Role::Cook {
                    let round = m
                        .extra_str("fix_round")
                        .and_then(|r| r.parse().ok())
                        .unwrap_or(0);
                    let st = crate::board_detail::stage(&state, &inspection, round, m.pr);
                    step = Some(st);
                    (st.label(round, m.pr), st.color())
                } else {
                    (
                        state.to_string(),
                        state_style(&state).fg.unwrap_or(Color::Gray),
                    )
                };
                let (ping, heard) = heard_from(home, &m.id);
                snap.tasks.push(TaskRow {
                    waiting: waiting_of(&m, &state),
                    branch: m.branch.clone(),
                    step,
                    title: m.branch.as_deref().map(branch_title).unwrap_or_default(),
                    ping,
                    heard,
                    outcome: (m.role == Role::Cook)
                        .then(|| field(&output_path(home, &m), "Outcome:"))
                        .flatten(),
                    stage: stage_label,
                    stage_color,
                    id: m.id.to_string(),
                    repo: m.repo.rsplit('/').next().unwrap_or(&m.repo).to_owned(),
                    what: what(&m),
                    agent: m.agent.to_string(),
                    inspection,
                    detail: detail(home, &m),
                    block: m.block.as_ref().map(|b| b.as_str().to_owned()),
                    is_cook: m.role == Role::Cook,
                    state,
                });
            }
        }
        Err(e) => snap.errors.push(e.to_string()),
    }
    sort_tasks(&mut snap.tasks);
    snap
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

impl Snapshot {
    /// What the board reports to Rex for its pane's badge.
    fn status(&self) -> BoardStatus {
        let needs_you = self
            .tasks
            .iter()
            .filter(|r| Filter::NeedsYou.keeps(r))
            .count();
        let working = self.folded_working || self.tasks.iter().any(|r| r.state.is_live());
        BoardStatus::of(needs_you, self.owner_questions, working)
    }
}

fn state_style(s: &TaskState) -> Style {
    match s {
        TaskState::Working | TaskState::Starting => Style::new().fg(Color::Yellow),
        TaskState::Done => Style::new().fg(Color::Green),
        TaskState::Failed => Style::new().fg(Color::Red),
        TaskState::Blocked(_) => Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD),
    }
}

/// Which tab of the board is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Tasks,
    Issues,
    Questions,
    Memory,
    Setup,
}

impl View {
    const fn next(self) -> Self {
        match self {
            Self::Tasks => Self::Issues,
            Self::Issues => Self::Questions,
            Self::Questions => Self::Memory,
            Self::Memory => Self::Setup,
            Self::Setup => Self::Tasks,
        }
    }

    const fn previous(self) -> Self {
        match self {
            Self::Tasks => Self::Setup,
            Self::Issues => Self::Tasks,
            Self::Questions => Self::Issues,
            Self::Memory => Self::Questions,
            Self::Setup => Self::Memory,
        }
    }
}

/// What an empty Tasks tab says: how to start a cook on this board.
const fn no_tasks(project: bool) -> &'static str {
    if project {
        "No tasks yet. Press n to cook an issue or a task."
    } else {
        "No tasks yet. To start a cook, open a project's board: kitchn board <project>"
    }
}

/// What the foot says until the asked-for snapshot comes.
const REFRESHING: &str = "refreshing…";

/// What `n` says on the all-projects board.
const NEEDS_PROJECT: &str = "open a project's board to start a cook: kitchn board <project>";

/// Which tasks the Tasks tab lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    /// Running, or waiting on a question.
    Cooking,
    /// Cooks that finished or failed (decide: PR, fix, close) or wait on you.
    NeedsYou,
    /// Everything open.
    All,
}

impl Filter {
    const ALL: [Self; 3] = [Self::Cooking, Self::NeedsYou, Self::All];

    const fn label(self) -> &'static str {
        match self {
            Self::Cooking => "Cooking",
            Self::NeedsYou => "Needs you",
            Self::All => "All",
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::Cooking => Self::NeedsYou,
            Self::NeedsYou => Self::All,
            Self::All => Self::Cooking,
        }
    }

    fn keeps(self, r: &TaskRow) -> bool {
        match self {
            Self::Cooking => matches!(r.state, TaskState::Working | TaskState::Blocked(_)),
            Self::NeedsYou => {
                matches!(r.state, TaskState::Blocked(_))
                    || (r.is_cook && r.state == TaskState::Failed)
                    || r.waiting.is_some()
            }
            Self::All => true,
        }
    }
}

/// Rows of `tasks` that `filter` keeps and `query` matches (any word, any case).
fn visible<'a>(tasks: &'a [TaskRow], filter: Filter, query: &str) -> Vec<&'a TaskRow> {
    let q = query.trim().to_lowercase();
    tasks
        .iter()
        .filter(|r| filter.keeps(r))
        .filter(|r| {
            q.is_empty()
                || [&r.id, &r.what, &r.detail, &r.agent, &r.inspection]
                    .iter()
                    .any(|f| f.to_lowercase().contains(&q))
                || r.state.to_string().contains(&q)
        })
        .collect()
}

struct App {
    snap: Option<Snapshot>,
    at: Option<Instant>,
    table: TableState,
    inbox: Inbox,
    view: View,
    message: String,
    /// The project shown, or "all projects".
    title: String,
    project: Option<String>,
    filter: Filter,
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
    /// The Memory tab: this project's memory files and proposals.
    memory: crate::board_memory::MemoryTab,

    /// The Setup tab's form, and the one being made (it asks gh for the
    /// accounts, which takes a moment, so it is made off the UI thread).
    setup: Option<crate::setup_tui::Form>,
    setup_rx: Option<mpsc::Receiver<crate::setup_tui::Form>>,
    /// The task opened with Enter on the Tasks tab.
    detail: Option<DetailPane>,
    /// Where the last frame put the tabs and the task cards, for clicks.
    hits: std::cell::RefCell<Vec<(ratatui::layout::Rect, Hit)>>,
    /// The status last reported to Rex.
    reported: Option<BoardStatus>,
    /// The time zone usage resets show in.
    zone: crate::usage::Zone,
}

/// A clickable thing on the board (the Questions tab keeps its own).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    /// A tab in the header.
    View(View),
    /// A task card, by position in the shown list.
    Task(usize),
}

/// The detail view: being read (off the UI thread), or read.
enum DetailPane {
    Loading {
        label: String,
        rx: mpsc::Receiver<std::result::Result<crate::board_detail::Detail, String>>,
    },
    Ready(Box<crate::board_detail::Detail>),
}

/// Makes the Setup tab's form off the UI thread.
fn load_setup(project: Option<String>) -> mpsc::Receiver<crate::setup_tui::Form> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(setup_form(project.as_deref()));
    });
    rx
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
            table: TableState::default(),
            inbox: Inbox::default(),
            view: View::Tasks,
            message: String::new(),
            title: project.unwrap_or(ALL_PROJECTS).to_owned(),
            project: project.map(str::to_owned),
            filter: Filter::Cooking,
            query: String::new(),
            searching: false,
            workspace: false,
            new_cook: None,
            cook_rx: None,
            issues: crate::board_issues::Issues::default(),
            memory: crate::board_memory::MemoryTab::default(),
            setup: None,
            setup_rx: None,
            detail: None,
            hits: std::cell::RefCell::default(),
            reported: None,
            zone: crate::usage::Zone::local(),
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        self.hits.borrow_mut().clear();
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let Some(snap) = &self.snap else {
            // The Issues list needs no snapshot: draw it as soon as it is read.
            if self.view == View::Issues {
                self.issues.draw(frame, body, self.project.is_some());
            } else {
                frame.render_widget(Paragraph::new("reading tasks…").dim(), body);
            }
            self.draw_foot(frame, foot);
            return;
        };
        self.draw_head(frame, head, snap);

        match self.view {
            View::Tasks if self.detail.is_some() => match &self.detail {
                Some(DetailPane::Ready(d)) => d.draw(frame, body),
                Some(DetailPane::Loading { label, .. }) => frame.render_widget(
                    Paragraph::new(format!("reading {label}…"))
                        .dim()
                        .block(Block::bordered().title(format!(" {label} "))),
                    body,
                ),
                None => {}
            },
            View::Tasks => self.draw_tasks(frame, body),
            View::Issues => self.issues.draw(frame, body, self.project.is_some()),
            View::Questions => {
                if let Some(snap) = &self.snap {
                    self.inbox.draw(
                        frame,
                        body,
                        self.inbox.shown(&snap.questions, &snap.answered),
                        &crate::util::now_utc(),
                    );
                }
            }
            View::Memory => self.memory.draw(frame, body),
            View::Setup => {
                if let Some(form) = &self.setup {
                    form.draw_in(frame, body);
                } else {
                    frame.render_widget(
                        Paragraph::new("reading settings and GitHub accounts…").dim(),
                        body,
                    );
                }
            }
        }
        self.draw_foot(frame, foot);
    }

    /// The top: counts and sous-chefs on one line, the agents' usage, then
    /// the tabs.
    fn draw_head(&self, frame: &mut Frame, head: ratatui::layout::Rect, snap: &Snapshot) {
        let count = |f: fn(&TaskState) -> bool| snap.tasks.iter().filter(|r| f(&r.state)).count();
        let ago = self.at.map_or(0, |t| t.elapsed().as_secs());
        let mut spans = vec![
            Span::from(format!("kitchn · {}", self.title)).bold(),
            Span::from(format!("  {} working", count(|s| *s == TaskState::Working))).yellow(),
            Span::from(format!("  {} done", count(|s| *s == TaskState::Done))).green(),
            Span::from(format!("  {} failed", count(|s| *s == TaskState::Failed))).red(),
            Span::from(format!(
                "  {} blocked",
                count(|s| matches!(s, TaskState::Blocked(_)))
            ))
            .magenta(),
            Span::from(format!("   disk {} free   {ago}s ago", snap.free)).dim(),
        ];
        if !snap.errors.is_empty() {
            spans.push(Span::from(format!("   {} unreadable", snap.errors.len())).red());
        }
        let sous: Vec<Span> = std::iter::once(Span::from("   sous-chef ").dim())
            .chain(snap.sous.iter().map(|s| {
                // A fresh start after a session that could not be resumed.
                let fresh = if s.fresh { " (started fresh)" } else { "" };
                if s.alive {
                    Span::from(format!("● {}{fresh}  ", s.name)).green()
                } else {
                    Span::from(format!("○ {}  ", s.name)).dim()
                }
            }))
            .collect();
        let tab = |name: &str, n: usize, on: bool| {
            let label = format!(" {name} ({n}) ");
            if on {
                Span::from(label).reversed().bold()
            } else {
                Span::from(label).dim()
            }
        };
        let open_q = snap.questions.len();
        let mut q_tab = tab("Questions", open_q, self.view == View::Questions);
        if open_q > 0 && self.view != View::Questions {
            q_tab = q_tab.magenta().bold();
        }
        let setup_tab = if self.view == View::Setup {
            Span::from(" Setup ").reversed().bold()
        } else {
            Span::from(" Setup ").dim()
        };
        let tasks_tab = tab("Tasks", snap.tasks.len(), self.view == View::Tasks);
        let mut memory_tab = tab("Memory", self.memory.pending(), self.view == View::Memory);
        if self.view != View::Memory {
            if self.memory.over_cap() {
                memory_tab = memory_tab.red().bold();
            } else if self.memory.pending() > 0 {
                memory_tab = memory_tab.magenta().bold();
            }
        }
        // Ready issues, once read.
        let issues_tab = match self.issues.ready() {
            Some(n) => tab("Issues", n, self.view == View::Issues),
            None if self.view == View::Issues => Span::from(" Issues ").reversed().bold(),
            None => Span::from(" Issues ").dim(),
        };
        // Where each tab sits, for clicks.
        let row = head.y.saturating_add(2);
        let mut x = head.x;
        for (span, view) in [
            (&tasks_tab, View::Tasks),
            (&issues_tab, View::Issues),
            (&q_tab, View::Questions),
            (&memory_tab, View::Memory),
            (&setup_tab, View::Setup),
        ] {
            let w = u16::try_from(span.width()).unwrap_or(0);
            self.hits
                .borrow_mut()
                .push((ratatui::layout::Rect::new(x, row, w, 1), Hit::View(view)));
            x = x.saturating_add(w).saturating_add(1);
        }
        let tabs = Line::from(vec![
            tasks_tab,
            Span::from(" "),
            issues_tab,
            Span::from(" "),
            q_tab,
            Span::from(" "),
            memory_tab,
            Span::from(" "),
            setup_tab,
        ]);
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(spans.into_iter().chain(sous).collect::<Vec<_>>()),
                crate::usage::line(&snap.usage, head.width, self.zone),
                tabs,
            ]),
            head,
        );
    }

    /// The bottom line: the new cook or search being typed with that
    /// mode's keys, a message, or the keys that work here.
    fn draw_foot(&self, frame: &mut Frame, foot: ratatui::layout::Rect) {
        use crate::board_keys::{Mode, bar, fitted, keys};
        let width = usize::from(foot.width);
        // What is typed comes first; the keys show where they fit whole.
        let typing = |frame: &mut Frame, mut spans: Vec<Span<'static>>, mode: Mode| {
            let used: usize = spans.iter().map(Span::width).sum();
            if let Some(k) = fitted(&keys(mode), width.saturating_sub(used + 3)) {
                spans.push(Span::from(format!("   {k}")).dim());
            }
            frame.render_widget(Paragraph::new(Line::from(spans)), foot);
        };
        if let Some(draft) = &self.new_cook {
            let prompt = Span::from("cook: ").bold().fg(Color::Cyan);
            let at = prompt.width() + draft.chars().count();
            let typed = if draft.is_empty() {
                Span::from(if self.workspace {
                    "<repo>: #issue or a short task"
                } else {
                    "#issue or a short task"
                })
                .dim()
            } else {
                Span::from(draft.clone())
            };
            typing(frame, vec![prompt, typed], Mode::NewCook);
            let col = u16::try_from(at).unwrap_or(u16::MAX);
            frame.set_cursor_position((
                foot.x
                    .saturating_add(col)
                    .min(foot.right().saturating_sub(1)),
                foot.y,
            ));
            return;
        }
        if self.searching {
            let spans = vec![
                Span::from("search › ").bold(),
                Span::from(self.query.clone()),
                Span::from("▏").dim(),
            ];
            typing(frame, spans, Mode::Search);
            return;
        }
        if self.message.is_empty() {
            frame.render_widget(Paragraph::new(bar(&keys(self.mode()), width)).dim(), foot);
        } else {
            // A message first; the keys stay where they fit whole.
            typing(frame, vec![Span::from(self.message.clone())], self.mode());
        }
    }

    /// Where the owner is, for the key bar (not typing).
    fn mode(&self) -> crate::board_keys::Mode {
        use crate::board_keys::Mode;
        let terminal = self.selected_block().is_some();
        match self.view {
            View::Tasks if self.detail.is_some() => Mode::Detail { terminal },
            View::Tasks => Mode::Tasks {
                project: self.project.is_some(),
                rows: self
                    .snap
                    .as_ref()
                    .map_or(0, |s| visible(&s.tasks, self.filter, &self.query).len()),
                terminal,
                query: !self.query.is_empty(),
            },
            View::Issues => Mode::Issues {
                project: self.project.is_some(),
                rows: self.issues.len(),
                selected: self.issues.selected_ready(),
                loading: self.issues.loading(),
            },
            View::Questions if self.inbox.confirming().is_some() => Mode::ConfirmAnswer,
            View::Questions => {
                let q = self.selected_question();
                Mode::Questions {
                    history: self.inbox.history,
                    shown: self
                        .snap
                        .as_ref()
                        .map_or(0, |s| self.inbox.shown(&s.questions, &s.answered).len()),
                    send: q.is_some_and(|q| self.inbox.can_send(q)),
                    options: q.is_some_and(|q| !q.options.is_empty()),
                    terminal,
                }
            }
            View::Memory => self.memory.mode(),
            View::Setup => Mode::Setup {
                ready: self.setup.is_some(),
            },
        }
    }

    fn draw_tasks(&mut self, frame: &mut Frame, body: ratatui::layout::Rect) {
        let Some(snap) = &self.snap else { return };
        let shown = visible(&snap.tasks, self.filter, &self.query);
        if shown.is_empty() {
            self.draw_no_tasks(frame, body, snap);
            return;
        }
        let selected = self.table.selected().unwrap_or(0).min(shown.len() - 1);
        self.table.select(Some(selected));
        let now = crate::util::now_utc();
        let all_projects = self.title == ALL_PROJECTS;
        // Wide: the cards and the selected task side by side, as gh-dash or
        // lazygit do. Narrow: the cards alone.
        let (list, preview) = if body.width >= 120 {
            let [l, p] =
                Layout::horizontal([Constraint::Percentage(52), Constraint::Percentage(48)])
                    .areas(body);
            (l, Some(p))
        } else {
            (body, None)
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .padding(ratatui::widgets::Padding::new(1, 1, 1, 0))
            .title(self.filter_title(&snap.tasks));
        let inner = block.inner(list);
        frame.render_widget(block, list);
        let width = usize::from(inner.width);
        let cards: Vec<Vec<Line>> = shown
            .iter()
            .enumerate()
            .map(|(i, r)| card(r, i == selected, width, &now, all_projects))
            .collect();
        // Scroll so the selected card is on screen.
        let heights: Vec<usize> = cards.iter().map(|c| c.len() + 1).collect();
        let room = usize::from(inner.height);
        let mut first = 0;
        while first < selected
            && heights
                .get(first..=selected)
                .map_or(0, |h| h.iter().sum::<usize>())
                > room
        {
            first += 1;
        }
        let mut y = inner.y;
        for (i, h) in heights.iter().enumerate().skip(first) {
            let h = u16::try_from(*h).unwrap_or(1).saturating_sub(1);
            if y >= inner.bottom() {
                break;
            }
            let h = h.min(inner.bottom() - y);
            self.hits.borrow_mut().push((
                ratatui::layout::Rect::new(inner.x, y, inner.width, h),
                Hit::Task(i),
            ));
            y = y.saturating_add(h).saturating_add(1);
        }
        let lines: Vec<Line> = cards
            .into_iter()
            .skip(first)
            .flat_map(|c| c.into_iter().chain(std::iter::once(Line::raw(""))))
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
        if let (Some(area), Some(r)) = (preview, shown.get(selected)) {
            draw_preview(frame, area, r, &now);
        }
    }

    /// The Tasks tab with nothing to show: how to start a cook when there are
    /// no tasks, else what the other filters hold.
    fn draw_no_tasks(&self, frame: &mut Frame, body: ratatui::layout::Rect, snap: &Snapshot) {
        let tasks = &snap.tasks;
        let lines = if let (true, Some(e)) = (tasks.is_empty(), snap.errors.first()) {
            // Not "no tasks": they could not be read.
            vec![
                Line::raw(""),
                Line::from("Tasks could not be read.").bold().red(),
                Line::from(e.clone()).dim(),
            ]
        } else if tasks.is_empty() {
            vec![
                Line::raw(""),
                Line::from(no_tasks(self.project.is_some())).bold(),
            ]
        } else {
            let others: Vec<String> = Filter::ALL
                .iter()
                .filter(|f| **f != self.filter)
                .map(|f| format!("{} {}", f.label(), visible(tasks, *f, &self.query).len()))
                .collect();
            let what = if self.query.is_empty() {
                format!("nothing in {}", self.filter.label())
            } else {
                format!(
                    "nothing matches \"{}\" in {}",
                    self.query,
                    self.filter.label()
                )
            };
            vec![
                Line::raw(""),
                Line::from(what).bold(),
                Line::from(format!("f to switch: {}", others.join(" · "))).dim(),
            ]
        };
        frame.render_widget(
            Paragraph::new(lines)
                .centered()
                .wrap(Wrap { trim: true })
                .block(
                    Block::bordered()
                        .border_type(BorderType::Rounded)
                        .title(self.filter_title(tasks)),
                ),
            body,
        );
    }

    /// " Cooking 5 · Needs you 4 · All 13 ", the current one highlighted.
    fn filter_title(&self, tasks: &[TaskRow]) -> Line<'static> {
        let mut spans = vec![Span::from(" ")];
        for (i, f) in Filter::ALL.iter().enumerate() {
            if i > 0 {
                spans.push(Span::from(" · ").dim());
            }
            let text = format!("{} {}", f.label(), visible(tasks, *f, &self.query).len());
            spans.push(if *f == self.filter {
                Span::from(text).bold().reversed()
            } else {
                Span::from(text).dim()
            });
        }
        if !self.query.is_empty() {
            spans.push(Span::from(format!("  / {}", self.query)).yellow());
        }
        spans.push(Span::from(" "));
        Line::from(spans)
    }

    fn selected_question(&self) -> Option<&QuestionRow> {
        let snap = self.snap.as_ref()?;
        self.inbox
            .current(self.inbox.shown(&snap.questions, &snap.answered))
    }

    fn selected_block(&self) -> Option<String> {
        let snap = self.snap.as_ref()?;
        match self.view {
            View::Tasks => visible(&snap.tasks, self.filter, &self.query)
                .get(self.table.selected()?)?
                .block
                .clone(),
            View::Issues | View::Memory | View::Setup => None,
            View::Questions => {
                let task = &self.selected_question()?.task;
                snap.tasks.iter().find(|r| r.id == *task)?.block.clone()
            }
        }
    }
}

fn focus(block: &str) -> String {
    // The full path: a board pane's PATH may not hold `rex`.
    let cli = RexCli::from_env();
    let rex = cli.bin();
    let json = |args: &[&str]| -> Option<serde_json::Value> {
        let out = Command::new(rex).args(args).output().ok()?;
        out.status
            .success()
            .then(|| serde_json::from_slice(&out.stdout).ok())
            .flatten()
    };
    let Some(info) = json(&["block", "inspect", "-s", block, block, "--json"]) else {
        return "its tab is gone".into();
    };
    // Focus the pane within its tab, then bring that tab up in the app.
    let _ = Command::new(rex)
        .args(["focus", "-s", block, block])
        .output();
    let session = info
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let window = info
        .pointer("/block/window_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let apps: Vec<String> = json(&["client", "ls", "--json"])
        .and_then(|c| c.get("clients").and_then(|c| c.as_array()).cloned())
        .unwrap_or_default()
        .iter()
        .filter(|c| c.pointer("/info/kind").and_then(|k| k.as_str()) == Some("app"))
        .filter_map(|c| c.get("client_id")?.as_str().map(str::to_owned))
        .collect();
    let shown = apps.iter().any(|app| {
        Command::new(rex)
            .args([
                "-C",
                app,
                "do",
                "session.select",
                &format!("session_id={session}"),
                &format!("window_id={window}"),
            ])
            .output()
            .is_ok_and(|o| o.status.success())
    });
    if shown {
        String::new()
    } else {
        "focused in Rex, but the app did not switch: turn on Remote Control in Rex Settings › General".into()
    }
}

fn spawn_reader(
    refresh: mpsc::Receiver<()>,
    tx: mpsc::Sender<Snapshot>,
    project: Option<String>,
) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    thread::spawn(move || {
        loop {
            if tx.send(snapshot(&home, &rex, project.as_deref())).is_err() {
                return;
            }
            match refresh.recv_timeout(REFRESH) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    Ok(())
}

fn event_loop(terminal: &mut DefaultTerminal, project: Option<String>) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let mut app = App::new(project.clone());
    spawn_reader(refresh_rx, tx, project)?;
    loop {
        while let Ok(snap) = rx.try_recv() {
            app.take(snap);
        }
        app.receive();
        app.report_status(terminal.backend_mut())?;
        terminal.draw(|f| app.draw(f))?;
        // Poll faster while something loads, so it shows the moment it is read.
        let tick = if app.setup_rx.is_some()
            || app.issues.loading()
            || matches!(app.detail, Some(DetailPane::Loading { .. }))
        {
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
            _ => continue,
        };
        app.message.clear();
        if app.tab_key(key.code) {
            continue;
        }
        if app.view == View::Setup {
            app.setup_key(key);
            continue;
        }
        let quit = match app.view {
            View::Issues => Some(app.issues_key(key.code)),
            View::Questions => Some(app.questions_key(key, &refresh_tx)),
            View::Memory => Some(app.memory_key(key.code, terminal)),
            View::Tasks | View::Setup => None,
        };
        match quit {
            Some(true) => return Ok(()),
            Some(false) => continue,
            None => {}
        }
        if app.searching {
            app.search_key(key.code);
            continue;
        }
        if app.new_cook.is_some() {
            app.new_cook_key(key.code);
            continue;
        }
        if app.view == View::Tasks && app.detail.is_some() {
            if app.detail_key(key.code) {
                return Ok(());
            }
            continue;
        }
        let list = &mut app.table;
        match key.code {
            KeyCode::Esc if !app.query.is_empty() => app.query.clear(),
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Down | KeyCode::Char('j') => list.select_next(),
            KeyCode::Up | KeyCode::Char('k') => list.select_previous(),
            KeyCode::Char('f') if app.view == View::Tasks => {
                app.filter = app.filter.next();
                app.table.select(Some(0));
            }
            KeyCode::Char('/') if app.view == View::Tasks => app.searching = true,
            KeyCode::Char('n') if app.view == View::Tasks => {
                if app.project.is_some() {
                    app.new_cook = Some(String::new());
                } else {
                    app.message = NEEDS_PROJECT.into();
                }
            }
            KeyCode::Char('r') => {
                let _ = refresh_tx.send(());
                app.message = REFRESHING.into();
            }
            KeyCode::Enter if app.view == View::Tasks => app.open_detail(false),
            KeyCode::Enter | KeyCode::Char('o') => {
                app.message = app
                    .selected_block()
                    .map_or_else(|| "no pane for this task".into(), |b| focus(&b));
            }
            _ => {}
        }
    }
}

/// The Setup tab's form: this project's overrides, or the global settings.
/// Where a project is hosted, when it is not GitHub (from its sous-chef's record).
fn not_github(home: &Home, project: &str) -> Option<String> {
    let meta = crate::sous::Sous::new(home, project).meta()?;
    if meta.repo.starts_with(crate::workspace::PREFIX) {
        return Some(format!(
            "a workspace of {} repositories, each with its own code host",
            crate::workspace::members(&meta.root).len()
        ));
    }
    let repo = meta.repo;
    match crate::code_host::CodeHost::from_repo(&repo, "gh".into()) {
        crate::code_host::CodeHost::GitHub { .. } => None,
        other => Some(other.describe()),
    }
}

fn setup_form(project: Option<&str>) -> crate::setup_tui::Form {
    let home = Home::from_env().unwrap_or_else(|_| Home::new("/"));
    let global = kitchn_core::Config::read(&home).unwrap_or_default();
    let shown = project.map_or_else(|| global.clone(), |p| global.for_project(p));
    crate::setup_tui::Form::new(
        &shown,
        &crate::setup::tool_checks(),
        home.root(),
        true,
        &crate::account::accounts(),
        project,
    )
    .hosted_on(project.and_then(|p| not_github(&home, p)))
    .under(&global.stations)
    .embedded()
}

/// What the board's audit and previews draw: the same tabs and states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    /// The Tasks tab, Cooking filter.
    Cooking,
    /// The Tasks tab, Needs you filter.
    NeedsYou,
    /// The Tasks tab, All filter.
    All,
    /// A project with no tasks.
    Empty,
    /// One task's detail.
    Detail,
    Issues,
    Questions,
    Memory,
    Setup,
    /// The board of every project.
    AllProjects,
}

impl Screen {
    const EVERY: [Self; 10] = [
        Self::Cooking,
        Self::NeedsYou,
        Self::All,
        Self::Empty,
        Self::Detail,
        Self::Issues,
        Self::Questions,
        Self::Memory,
        Self::Setup,
        Self::AllProjects,
    ];

    /// Its snapshot's name.
    #[cfg(test)]
    const fn name(self) -> &'static str {
        match self {
            Self::Cooking => "tasks-cooking",
            Self::NeedsYou => "tasks-needs-you",
            Self::All => "tasks-all",
            Self::Empty => "tasks-empty",
            Self::Detail => "task-detail",
            Self::Issues => "issues",
            Self::Questions => "questions",
            Self::Memory => "memory",
            Self::Setup => "setup",
            Self::AllProjects => "all-projects",
        }
    }
}

/// The task the demo's detail screens open.
const DEMO_DETAIL: &str = "acme-i37";

impl App {
    /// Today's board over the demo house, showing `screen`: nothing is read
    /// from kitchn's home and nothing is started.
    fn demo(demo: &demo::Demo, screen: Screen) -> Self {
        let all = screen == Screen::AllProjects;
        let mut app = Self::blank((!all).then_some(demo::PROJECT));
        app.zone = crate::usage::Zone::utc();
        let mut snap = if all {
            demo.all.clone()
        } else {
            demo.snap.clone()
        };
        if screen == Screen::Empty {
            snap.tasks.clear();
        }
        app.take(snap);
        // As the live board: issues and memory belong to one project; the
        // all-projects board reads neither, and its Setup is the global one.
        if !all {
            app.issues.take(demo.issues.clone());
            app.memory = demo.memory_tab();
        }
        app.setup = Some(demo.setup_form((!all).then_some(demo::PROJECT)));
        app.view = match screen {
            Screen::Issues => View::Issues,
            Screen::Questions => View::Questions,
            Screen::Memory => View::Memory,
            Screen::Setup => View::Setup,
            Screen::Cooking
            | Screen::NeedsYou
            | Screen::All
            | Screen::Empty
            | Screen::Detail
            | Screen::AllProjects => View::Tasks,
        };
        app.filter = match screen {
            Screen::NeedsYou => Filter::NeedsYou,
            Screen::All | Screen::AllProjects => Filter::All,
            Screen::Cooking
            | Screen::Empty
            | Screen::Detail
            | Screen::Issues
            | Screen::Questions
            | Screen::Memory
            | Screen::Setup => Filter::Cooking,
        };
        if screen == Screen::Detail {
            app.detail = demo
                .detail(DEMO_DETAIL)
                .map(|d| DetailPane::Ready(Box::new(d)));
        }
        if screen == Screen::Questions {
            // As seen live: the outcome of an answer shares the key bar.
            app.message = "answered the sous-chef".into();
        }
        app
    }
}

impl App {
    /// A key in the detail view; true to quit the board.
    fn detail_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left => self.detail = None,
            KeyCode::Char('o') => {
                self.message = self
                    .selected_block()
                    .map_or_else(|| "no terminal for this task".into(), |b| focus(&b));
            }
            KeyCode::Char('r') => self.open_detail(false),
            KeyCode::Char('g') => {
                self.message = "asking GitHub about its pull request…".into();
                self.open_detail(true);
            }
            KeyCode::Char('q') => return true,
            _ => {}
        }
        false
    }

    /// Takes what finished loading.
    fn receive(&mut self) {
        self.issues.receive();
        if let Some(outcome) = self.cook_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.message = outcome;
            self.cook_rx = None;
        }
        if let Some(form) = self.setup_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.setup = Some(form);
            self.setup_rx = None;
        }
        if let Some(DetailPane::Loading { rx, .. }) = &self.detail {
            match rx.try_recv() {
                Ok(Ok(d)) => self.detail = Some(DetailPane::Ready(Box::new(d))),
                Ok(Err(e)) => {
                    self.detail = None;
                    self.message = e;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.detail = None,
            }
        }
    }

    /// Shows the selected task's details: at once as "reading…", filled in
    /// when read.
    fn open_detail(&mut self, refresh_pr: bool) {
        let Some(snap) = &self.snap else { return };
        let Some(row) = self.table.selected().and_then(|i| {
            visible(&snap.tasks, self.filter, &self.query)
                .get(i)
                .copied()
                .cloned()
        }) else {
            return;
        };
        let label = row.what.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let loaded = Home::from_env()
                .map_err(anyhow::Error::from)
                .and_then(|home| {
                    let id = row.id.parse()?;
                    if refresh_pr {
                        // One GitHub call; the view then reads the fresh copy.
                        crate::ci::refresh(&home, &id)?;
                    }
                    let meta = home.load(&id)?;
                    Ok(crate::board_detail::Detail::read(
                        &home,
                        &RexCli::from_env(),
                        meta,
                        row.state.clone(),
                        row.inspection.clone(),
                    ))
                });
            let _ = tx.send(loaded.map_err(|e| format!("can't read {}: {e}", row.id)));
        });
        self.detail = Some(DetailPane::Loading { label, rx });
    }

    /// Reports the board's status to Rex, between frames, only when it changed
    /// (nothing before the first snapshot).
    fn report_status(&mut self, out: &mut impl std::io::Write) -> Result<()> {
        let Some(status) = self.snap.as_ref().map(Snapshot::status) else {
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

    /// A fresh snapshot, keeping the selections in range.
    fn take(&mut self, mut snap: Snapshot) {
        self.inbox.settle(&snap.answered);
        self.inbox.hide_sent(&mut snap.questions);
        if self.table.selected().is_none() && !snap.tasks.is_empty() {
            self.table.select(Some(0));
        }
        self.inbox
            .clamp(self.inbox.shown(&snap.questions, &snap.answered).len());
        self.snap = Some(snap);
        self.memory.reload();
        self.at = Some(Instant::now());
        if self.message == REFRESHING {
            self.message.clear();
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

    /// This board's project's checkout (a workspace's folder), from its
    /// sous-chef's record.
    fn project_root(&self) -> Option<std::path::PathBuf> {
        let p = self.project.as_deref()?;
        let home = Home::from_env().ok()?;
        crate::sous::Sous::new(&home, p).meta().map(|m| m.root)
    }

    /// Starts reading the Issues tab's list, unless it is being read.
    fn load_issues(&mut self) {
        if self.issues.loading() || self.project.is_none() {
            return;
        }
        match self.project_root() {
            Some(root) => self.issues.load(root, self.workspace),
            None => {
                self.message = "this project's checkout is unknown: run kitchn new in it".into();
            }
        }
    }

    /// A key on the Issues tab; true to quit the board.
    fn issues_key(&mut self, code: KeyCode) -> bool {
        use crate::board_issues::Enter;
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Down | KeyCode::Char('j') => self.issues.down(),
            KeyCode::Up | KeyCode::Char('k') => self.issues.up(),
            KeyCode::Char('r') => self.load_issues(),
            KeyCode::Enter if self.project.is_none() => self.message = NEEDS_PROJECT.into(),
            KeyCode::Enter if self.issues.loading() => {}
            KeyCode::Enter => match self.issues.enter() {
                Some(Enter::Cook { repo, what }) => {
                    self.start_cook(what, repo);
                }
                Some(Enter::Waits(why)) => self.message = why,
                None => {}
            },
            _ => {}
        }
        false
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
        self.table.select(Some(0));
    }

    /// A key on the Setup tab.
    fn setup_key(&mut self, key: event::KeyEvent) {
        use crate::setup_tui::Outcome;
        let Some(form) = self.setup.as_mut() else {
            return;
        };
        match form.key(key) {
            Outcome::Continue => {}
            Outcome::Cancel => {
                self.setup = None;
                self.setup_rx = Some(load_setup(self.project.clone()));
                self.message = "changes discarded".into();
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
                        crate::setup::save_choice(
                            &home,
                            &mut global,
                            self.project.as_deref(),
                            chosen.0,
                        )
                    });
                match saved {
                    Ok(said) => self.message = said,
                    Err(e) => form.set_error(e.to_string()),
                }
            }
        }
    }

    /// Shows `view`, starting to read the settings if it is Setup.
    /// Tab and Shift-Tab change views, except while the confirm box is
    /// open: it takes every key. True when the key changed the view.
    fn tab_key(&mut self, code: KeyCode) -> bool {
        let view = match code {
            _ if self.view == View::Questions && self.inbox.confirming().is_some() => return false,
            KeyCode::Tab => self.view.next(),
            KeyCode::BackTab => self.view.previous(),
            _ => return false,
        };
        self.switch(view);
        true
    }

    fn switch(&mut self, view: View) {
        // A line being typed belongs to the Tasks tab: leaving closes it,
        // so Enter elsewhere never acts on it unseen.
        self.searching = false;
        self.new_cook = None;
        self.inbox.cancel();
        self.memory.cancel();
        self.view = view;
        if view == View::Setup && self.setup.is_none() && self.setup_rx.is_none() {
            self.setup_rx = Some(load_setup(self.project.clone()));
        }
        if view == View::Issues && !self.issues.started() {
            self.load_issues();
        }
    }

    /// A mouse event: the wheel moves like ↑↓, a right click goes back, a
    /// click picks what it lands on (a second click on a task opens it; a
    /// click on an answer opens its confirm box).
    /// Returns the key it stands for, if any.
    fn mouse(&mut self, m: event::MouseEvent) -> Option<event::KeyEvent> {
        use event::{KeyModifiers, MouseButton, MouseEventKind};
        let key = |code| Some(event::KeyEvent::new(code, KeyModifiers::NONE));
        // The confirm box answers keys only: no click, wheel or tab click
        // does anything while it is open.
        if self.view == View::Questions && self.inbox.confirming().is_some() {
            return None;
        }
        match m.kind {
            MouseEventKind::ScrollDown => key(KeyCode::Down),
            MouseEventKind::ScrollUp => key(KeyCode::Up),
            MouseEventKind::Down(MouseButton::Right) => key(KeyCode::Esc),
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = self
                    .hits
                    .borrow()
                    .iter()
                    .find(|(r, _)| r.contains(ratatui::layout::Position::new(m.column, m.row)))
                    .map(|(_, h)| *h);
                match hit {
                    Some(Hit::View(v)) => {
                        self.detail = None;
                        self.switch(v);
                        None
                    }
                    Some(Hit::Task(i)) if self.table.selected() == Some(i) => key(KeyCode::Enter),
                    Some(Hit::Task(i)) => {
                        self.table.select(Some(i));
                        None
                    }
                    None if self.view == View::Questions => {
                        let questions = self
                            .snap
                            .as_ref()
                            .map(|s| self.inbox.shown(&s.questions, &s.answered).to_vec())
                            .unwrap_or_default();
                        match self.inbox.hit(m.column, m.row) {
                            Some(Click::Question(i)) => {
                                self.inbox.select(i, &questions);
                                None
                            }
                            // A click selects its option and opens the
                            // confirm box; only Enter there sends.
                            Some(Click::Pick(i)) => {
                                self.inbox.choose(i);
                                key(KeyCode::Enter)
                            }
                            None => None,
                        }
                    }
                    None => None,
                }
            }
            _ => None,
        }
    }

    /// A key on the Memory tab; true to quit the board.
    fn memory_key(&mut self, code: KeyCode, terminal: &mut DefaultTerminal) -> bool {
        use crate::board_memory::Action;
        match self.memory.key(code) {
            Action::None => {}
            Action::Quit => return true,
            Action::Say(said) => self.message = said,
            Action::Edit(file) => {
                self.message = self.memory.edit(file, |path| edit_file(terminal, path));
            }
        }
        false
    }

    /// A key on the Questions tab; true to quit the board.
    fn questions_key(&mut self, key: event::KeyEvent, refresh: &mpsc::Sender<()>) -> bool {
        let questions = self
            .snap
            .as_ref()
            .map(|s| self.inbox.shown(&s.questions, &s.answered).to_vec())
            .unwrap_or_default();
        match self.inbox.key(key, &questions) {
            InboxAction::None => {}
            InboxAction::Quit => return true,
            InboxAction::Focus => {
                self.message = self
                    .selected_block()
                    .map_or_else(|| "no tab for this question".into(), |b| focus(&b));
            }
            InboxAction::Send { task, n, text } => {
                // Off the list now; back only if the answer was not taken.
                if let Some(snap) = self.snap.as_mut() {
                    self.inbox.hide_sent(&mut snap.questions);
                    let shown = self.inbox.shown(&snap.questions, &snap.answered);
                    let (len, at) = (shown.len(), self.inbox.selected);
                    self.inbox.select(at.min(len.saturating_sub(1)), shown);
                }
                self.message = match send_answer(&task, n, &text) {
                    Ok(said) => said,
                    Err(said) => {
                        self.inbox.unsent(&task, n);
                        said
                    }
                };
                let _ = refresh.send(());
            }
        }
        false
    }
}

/// What the board says once `kitchn cook` ends: the tab it opened, or why not.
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
/// `Err` when it did not, and the question is then not delivered.
fn send_answer(task: &str, n: u32, text: &str) -> std::result::Result<String, String> {
    let exe = std::env::current_exe().map_or_else(|_| "kitchn".into(), |p| p.display().to_string());
    match Command::new(exe).args(answer_args(task, n, text)).output() {
        Ok(out) => answer_outcome(
            out.status.success(),
            &String::from_utf8_lossy(&out.stdout),
            &String::from_utf8_lossy(&out.stderr),
        ),
        Err(e) => Err(format!("not sent: {e}")),
    }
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
    match (ok, said) {
        (true, Some(line)) => {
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
    let mut terminal = ratatui::init();
    // Clicks and the wheel. Terminals still select text with Shift (or
    // Option) held while dragging.
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::event::EnableMouseCapture
    );
    let result = event_loop(&mut terminal, project);
    // Nothing shows on a closed board: Rex's badge goes back to idle.
    let idle = BoardStatus::Idle
        .report(terminal.backend_mut())
        .context("reporting the board idle to Rex");
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::event::DisableMouseCapture
    );
    ratatui::restore();
    result.and(idle)
}

/// One task as a card: who and where it stands, what it is, its latest word.
fn card(r: &TaskRow, on: bool, width: usize, now: &str, all_projects: bool) -> Vec<Line<'static>> {
    let bar = || {
        if on {
            Span::from("▌ ").fg(Color::Cyan)
        } else {
            Span::from("  ")
        }
    };
    let name = if on {
        Span::from(r.what.clone()).bold().fg(Color::Cyan)
    } else if r.is_cook {
        Span::from(r.what.clone()).bold()
    } else {
        Span::from(r.what.clone())
    };
    let mut head = vec![bar(), name];
    if all_projects {
        head.push(Span::from(format!(" · {}", r.repo)).dim());
    }
    head.push(Span::from("  "));
    head.push(Span::styled(
        format!("● {}", r.stage),
        Style::new().fg(r.stage_color),
    ));
    if !r.inspection.is_empty() {
        let verdict = match r.inspection.split_whitespace().next() {
            Some("sound") => Color::Green,
            Some("revise" | "blocked" | "failed") => Color::Yellow,
            _ => Color::Gray,
        };
        head.push(Span::from("  inspection ").dim());
        head.push(Span::from(r.inspection.clone()).fg(verdict));
    }
    if let Some(at) = &r.heard {
        let ago = crate::board_detail::since(at, now);
        if ago != "?" {
            let used: usize = head.iter().map(Span::width).sum();
            let tail = format!("{ago} ago");
            let pad = width.saturating_sub(used + tail.chars().count());
            head.push(Span::from(" ".repeat(pad)));
            head.push(Span::from(tail).dim());
        }
    }
    let cut = |text: &str, room: usize| -> String {
        if text.chars().count() <= room {
            text.to_owned()
        } else {
            let mut s: String = text.chars().take(room.saturating_sub(1)).collect();
            s.push('…');
            s
        }
    };
    let room = width.saturating_sub(4);
    let mut lines = vec![Line::from(head)];
    let subtitle = if r.title.is_empty() {
        r.detail.clone()
    } else {
        r.title.clone()
    };
    if !subtitle.is_empty() {
        lines.push(Line::from(vec![bar(), Span::from(cut(&subtitle, room))]));
    }
    let word = r
        .ping
        .as_ref()
        .map(|(_, text, _)| crate::board_detail::without_tag(text).to_owned())
        .or_else(|| r.outcome.clone());
    if let Some(word) = word {
        lines.push(Line::from(vec![
            bar(),
            Span::from("↳ ").dim(),
            Span::from(cut(&word, room.saturating_sub(2))).dim(),
        ]));
    }
    lines
}

/// The selected task, beside the cards: its pipeline, its latest word and
/// next step, its report's outcome, where it lives.
fn draw_preview(frame: &mut Frame, area: ratatui::layout::Rect, r: &TaskRow, now: &str) {
    let label = |l: &str| Span::from(format!("{l:<12}")).dim();
    let mut lines = vec![Line::raw("")];
    match r.step {
        Some(step) => lines.push(crate::board_detail::pipeline(step, &r.stage)),
        None => lines.push(Line::from(Span::styled(
            r.stage.clone(),
            Style::new().fg(r.stage_color).bold(),
        ))),
    }
    lines.push(Line::raw(""));
    if !r.title.is_empty() {
        lines.push(Line::from(r.title.clone()).bold());
        lines.push(Line::raw(""));
    }
    if let Some((at, text, next)) = &r.ping {
        let ago = crate::board_detail::since(at, now);
        lines.push(Line::from(vec![label("said"), Span::from(text.clone())]));
        if ago != "?" {
            lines.push(Line::from(vec![
                label(""),
                Span::from(format!("{ago} ago")).dim(),
            ]));
        }
        if let Some(next) = next {
            lines.push(Line::from(vec![
                label("next"),
                Span::from(next.clone()).fg(Color::Cyan),
            ]));
        }
        lines.push(Line::raw(""));
    }
    if !r.inspection.is_empty() {
        lines.push(Line::from(vec![
            label("inspection"),
            Span::from(r.inspection.clone()).fg(Color::Yellow),
        ]));
    }
    if let Some(outcome) = &r.outcome {
        lines.push(Line::from(vec![
            label("report"),
            Span::from(outcome.clone()),
        ]));
    }
    match r.waiting {
        Some(Waiting::Push(n)) => lines.push(Line::from(vec![
            label("waiting"),
            Span::from(format!(
                "{n} commit{} not on GitHub: a push needs your yes",
                if n == 1 { "" } else { "s" }
            ))
            .fg(Color::Magenta),
        ])),
        Some(Waiting::Pr) => lines.push(Line::from(vec![
            label("waiting"),
            Span::from("no pull request yet").fg(Color::Magenta),
        ])),
        None => {}
    }
    if let Some(branch) = &r.branch {
        lines.push(Line::from(vec![
            label("branch"),
            Span::from(branch.clone()).dim(),
        ]));
    }
    lines.push(Line::from(vec![
        label("agent"),
        Span::from(r.agent.clone()).dim(),
    ]));
    lines.push(Line::raw(""));
    lines.push(Line::from("⏎ full detail · o its terminal").dim());
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: true }).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .padding(ratatui::widgets::Padding::horizontal(2))
                .title(Line::from(format!(" {} ", r.what)).bold()),
        ),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::{Agent, TaskId};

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
            ping: None,
            heard: None,
            outcome: None,
            branch: None,
            waiting: None,
        }
    }

    #[test]
    fn a_started_cook_names_its_task() {
        assert_eq!(
            cook_outcome(true, "en-i3\tblock:1\t/w\n", ""),
            "cook started: en-i3; it shows here in a moment"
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
    fn a_card_shows_its_stage_title_and_latest_word() {
        let mut r = row("i100", TaskState::Working, true);
        r.stage = "fixing".into();
        r.title = "coordinator board".into();
        r.ping = Some(("2026-12-17T10:00:00Z".into(), "suites green".into(), None));
        r.heard = Some("2026-12-17T10:00:00Z".into());
        let text: Vec<String> = card(&r, true, 80, "2026-12-17T10:08:00Z", false)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(
            text[0].contains("cook i100")
                && text[0].contains("● fixing")
                && text[0].ends_with("8m ago"),
            "{text:?}"
        );
        assert_eq!(text[1].trim_start_matches(['▌', ' ']), "coordinator board");
        assert!(text[2].contains("↳ suites green"));
        let bare = row("x", TaskState::Done, false);
        assert_eq!(card(&bare, false, 80, "", false).len(), 2);
    }

    fn ids(rows: &[&TaskRow]) -> Vec<String> {
        rows.iter().map(|r| r.id.clone()).collect()
    }

    #[test]
    fn cooking_shows_running_and_waiting_needs_you_shows_finished_cooks() {
        let waiting = |mut r: TaskRow| {
            r.waiting = Some(Waiting::Push(1));
            r
        };
        let tasks = [
            row("a", TaskState::Working, true),
            waiting(row("b", TaskState::Done, true)),
            row("c", TaskState::Blocked("question".into()), true),
            row("d", TaskState::Done, false),
            row("e", TaskState::Failed, true),
            row("f", TaskState::Done, true),
        ];
        assert_eq!(ids(&visible(&tasks, Filter::Cooking, "")), ["a", "c"]);
        assert_eq!(ids(&visible(&tasks, Filter::NeedsYou, "")), ["b", "c", "e"]);
        assert_eq!(visible(&tasks, Filter::All, "").len(), 6);
        assert_eq!(plain("**revise** (`4`)"), "revise (4)");
    }

    #[test]
    fn search_matches_any_column_in_any_case() {
        let tasks = [
            row("a", TaskState::Working, true),
            row("b", TaskState::Working, true),
        ];
        assert_eq!(ids(&visible(&tasks, Filter::All, "B-BRANCH")), ["b"]);
        assert_eq!(visible(&tasks, Filter::All, "working").len(), 2);
        assert!(visible(&tasks, Filter::All, "nothing like it").is_empty());
        assert!(visible(&[], Filter::Cooking, "").is_empty());
    }

    #[test]
    fn tabs_cycle_both_ways() {
        assert_eq!(View::Tasks.next(), View::Issues);
        assert_eq!(View::Issues.next(), View::Questions);
        assert_eq!(View::Questions.next(), View::Memory);
        assert_eq!(View::Memory.next(), View::Setup);
        assert_eq!(View::Tasks.next().next().next().next().next(), View::Tasks);
        assert_eq!(View::Tasks.previous(), View::Setup);
        assert_eq!(View::Setup.previous(), View::Memory);
        assert_eq!(View::Memory.previous(), View::Questions);
        assert_eq!(View::Questions.previous(), View::Issues);
        assert_eq!(Filter::All.next(), Filter::Cooking);
    }

    /// The board drawn at `width` x 20, as text, one line per row.
    fn screen(app: &mut App, width: u16) -> Vec<String> {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 20))
            .unwrap_or_else(|e| unreachable!("{e}"));
        term.draw(|f| app.draw(f))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn snap_of(tasks: Vec<TaskRow>, owner_questions: usize) -> Snapshot {
        Snapshot {
            tasks,
            owner_questions,
            ..Snapshot::default()
        }
    }

    #[test]
    fn the_status_follows_what_needs_the_owner_then_work() {
        let working = || row("a", TaskState::Working, true);
        assert_eq!(snap_of(vec![], 0).status(), BoardStatus::Idle);
        assert_eq!(
            snap_of(vec![row("d", TaskState::Done, true)], 0).status(),
            BoardStatus::Idle
        );
        assert_eq!(snap_of(vec![working()], 0).status(), BoardStatus::Working);
        assert_eq!(
            snap_of(vec![row("s", TaskState::Starting, true)], 0).status(),
            BoardStatus::Working
        );
        // A failed cook is under Needs you.
        assert_eq!(
            snap_of(vec![working(), row("e", TaskState::Failed, true)], 0).status(),
            BoardStatus::NeedsOwner
        );
        // An open sous-chef question, with nothing else waiting.
        assert_eq!(
            snap_of(vec![working()], 1).status(),
            BoardStatus::NeedsOwner
        );
        assert_eq!(
            snap_of(
                vec![row("c", TaskState::Blocked("question".into()), true)],
                0
            )
            .status(),
            BoardStatus::NeedsOwner
        );
    }

    #[test]
    fn a_working_inspection_of_a_finished_cook_is_work() {
        let snap = Snapshot {
            folded_working: true,
            ..snap_of(vec![row("d", TaskState::Done, true)], 0)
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

    fn board(project: Option<&str>) -> App {
        let mut app = App::blank(project);
        app.take(Snapshot::default());
        app
    }

    #[test]
    fn the_memory_tab_shows_files_and_proposals_with_its_keys() {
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
        let mut app = board(Some("eu"));
        app.memory = crate::board_memory::MemoryTab::over(memory);
        let tasks = screen(&mut app, 120).join("\n");
        assert!(tasks.contains(" Memory (1) "), "{tasks}");
        app.switch(View::Memory);
        let text = screen(&mut app, 120);
        let all = text.join("\n");
        for want in [
            "all.md  31 / 4096 bytes",
            "  - 2026-12-18 (owner): use just",
            "Proposals (1)",
            "eu-i3 → cook.md: ci is slow",
            "  20261218-100000-",
        ] {
            assert!(all.contains(want), "missing {want:?}:\n{all}");
        }
        assert_eq!(
            text.last().map(String::as_str),
            Some("e edit file · ↑↓ select · r refresh · ⇥ views · q quit")
        );
    }

    #[test]
    fn an_empty_board_says_how_to_start_a_cook() {
        let text = screen(&mut board(Some("eu")), 100).join("\n");
        assert!(
            text.contains("No tasks yet. Press n to cook an issue or a task."),
            "{text}"
        );
        assert_eq!(
            screen(&mut board(Some("eu")), 100)
                .last()
                .map(String::as_str),
            Some("n new cook · / search · f filter · ⇥ views · r refresh · q quit")
        );
    }

    #[test]
    fn the_all_projects_board_says_n_needs_a_project() {
        let mut app = board(None);
        let text = screen(&mut app, 100).join("\n");
        assert!(!text.contains("Press n"), "{text}");
        assert!(text.contains("kitchn board <project>"), "{text}");
        assert!(
            screen(&mut app, 100)
                .last()
                .is_some_and(|l| l.starts_with("n needs a project · ")),
            "{text}"
        );
        assert_eq!(
            NEEDS_PROJECT,
            "open a project's board to start a cook: kitchn board <project>"
        );
    }

    #[test]
    fn tasks_hide_the_empty_state() {
        let mut app = board(Some("eu"));
        app.take(Snapshot {
            tasks: vec![row("a", TaskState::Done, true)],
            ..Snapshot::default()
        });
        let text = screen(&mut app, 100).join("\n");
        assert!(!text.contains("No tasks yet"), "{text}");
        assert!(text.contains("nothing in Cooking"), "{text}");
    }

    #[test]
    fn the_new_cook_line_names_what_to_type() {
        let mut app = board(Some("eu"));
        app.new_cook = Some(String::new());
        assert_eq!(
            screen(&mut app, 100).last().map(String::as_str),
            Some("cook: #issue or a short task   ⏎ start · esc cancel")
        );
        app.new_cook = Some("#12".into());
        assert_eq!(
            screen(&mut app, 100).last().map(String::as_str),
            Some("cook: #12   ⏎ start · esc cancel")
        );
        app.workspace = true;
        app.new_cook = Some(String::new());
        // Narrow: the keys give way to the prompt, which never wraps.
        assert_eq!(
            screen(&mut app, 40).last().map(String::as_str),
            Some("cook: <repo>: #issue or a short task")
        );
    }

    #[test]
    fn the_issues_tab_lists_ready_issues_first() {
        let mut app = board(Some("eu"));
        app.issues
            .take(vec![(None, Ok(crate::board_issues::tests::fixture()))]);
        app.switch(View::Issues);
        let lines = screen(&mut app, 100);
        let at = |needle: &str| {
            lines
                .iter()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| unreachable!("{needle} not in {lines:#?}"))
        };
        assert!(at("ready to cook") < at("#3") && at("#3") < at("#5"));
        assert!(at("#5") < at("waiting") && at("waiting") < at("#4"));
        assert!(lines[at("#4")].contains("blocked by #9"));
        assert!(lines[2].contains(" Issues (2) "), "{lines:#?}");
        assert_eq!(
            lines.last().map(String::as_str),
            Some("⏎ cook · ↑↓ select · r refresh · ⇥ views · q quit")
        );
    }

    #[test]
    fn enter_on_a_waiting_issue_starts_nothing() {
        let mut app = board(Some("eu"));
        app.issues
            .take(vec![(None, Ok(crate::board_issues::tests::fixture()))]);
        app.view = View::Issues;
        screen(&mut app, 100);
        app.issues_key(KeyCode::Down);
        app.issues_key(KeyCode::Down);
        assert!(!app.issues_key(KeyCode::Enter));
        assert!(app.cook_rx.is_none());
        assert_eq!(app.message, "#4 waits: blocked by #9");
    }

    #[test]
    fn enter_on_the_all_projects_issues_tab_explains() {
        let mut app = board(None);
        app.view = View::Issues;
        assert!(!app.issues_key(KeyCode::Enter));
        assert!(app.cook_rx.is_none());
        assert_eq!(app.message, NEEDS_PROJECT);
        // Loading is refused too: there is no project to read.
        app.issues_key(KeyCode::Char('r'));
        assert!(!app.issues.loading());
        assert!(app.issues_key(KeyCode::Char('q')));
    }

    #[test]
    fn switching_tabs_closes_a_line_being_typed() {
        let mut app = board(Some("eu"));
        app.new_cook = Some("#12".into());
        app.switch(View::Issues);
        assert!(app.new_cook.is_none());
        app.view = View::Tasks;
        app.searching = true;
        app.query = "log".into();
        app.switch(View::Questions);
        assert!(!app.searching);
        // The search still narrows the list; only typing stopped.
        assert_eq!(app.query, "log");
    }

    #[test]
    fn a_second_cook_waits_for_the_first_answer_and_keeps_its_draft() {
        let mut app = board(Some("eu"));
        let (_tx, rx) = mpsc::channel();
        app.cook_rx = Some(rx);
        app.new_cook = Some("fix the export page".into());
        app.new_cook_key(KeyCode::Enter);
        assert_eq!(app.message, "a cook is still starting: wait for its answer");
        assert_eq!(app.new_cook.as_deref(), Some("fix the export page"));
    }

    #[test]
    fn issues_read_before_the_first_snapshot_show_before_enter_acts() {
        let mut app = App::blank(Some("eu"));
        app.issues
            .take(vec![(None, Ok(crate::board_issues::tests::fixture()))]);
        app.view = View::Issues;
        // Not drawn yet: Enter does nothing and the bar does not offer it.
        app.issues_key(KeyCode::Down);
        app.issues_key(KeyCode::Up);
        assert!(app.issues.enter().is_none());
        let lines = screen(&mut app, 100);
        assert!(
            lines.iter().any(|l| l.contains("▌ #3")),
            "the rows show without a snapshot: {lines:#?}"
        );
        assert!(app.issues.enter().is_some());
    }

    #[test]
    fn the_key_bar_offers_only_what_the_state_can_do() {
        let mut app = board(Some("eu"));
        app.take(Snapshot {
            tasks: vec![
                row("a", TaskState::Working, true),
                row("b", TaskState::Working, true),
            ],
            ..Snapshot::default()
        });
        // Two tasks: ↑↓ moves; neither has a terminal to open.
        assert_eq!(
            screen(&mut app, 120).last().map(String::as_str),
            Some(
                "n new cook · / search · f filter · ⏎ open · ↑↓ select · ⇥ views · r refresh · q quit"
            )
        );
        // One free-text question with nothing typed: Enter and ↑↓ do nothing.
        let asked: kitchn_core::Question = serde_json::from_value(serde_json::json!({
            "n": 1, "task": "eu-i3", "asked_at": "2026-12-17T10:00:00Z",
            "text": "What should the export be called?"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let q = QuestionRow::new(&asked, "cook #3".into());
        assert!(q.options.is_empty());
        app.take(Snapshot {
            questions: vec![q],
            ..Snapshot::default()
        });
        app.view = View::Questions;
        assert_eq!(
            screen(&mut app, 120).last().map(String::as_str),
            Some("type your own · ⌃a answered · ⇥ views · ⌃c quit")
        );
    }

    /// A left click at a cell.
    fn click(column: u16, row: u16) -> event::MouseEvent {
        event::MouseEvent {
            kind: event::MouseEventKind::Down(event::MouseButton::Left),
            column,
            row,
            modifiers: event::KeyModifiers::NONE,
        }
    }

    /// The board on its Questions tab with Q33 open, three options.
    fn board_with_q33() -> App {
        let asked: kitchn_core::Question = serde_json::from_value(serde_json::json!({
            "n": 33, "task": "eu-sous", "asked_at": "2026-12-18T17:12:50Z",
            "text": "Make the announcements part of kitchn, for every user?",
            "options": ["yes, after the switch-over", "fold it into the switch-over cook", "not now"],
            "recommended": 1
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let mut app = board(Some("eu"));
        app.take(Snapshot {
            questions: vec![QuestionRow::new(&asked, "sous-chef · eu".into())],
            ..Snapshot::default()
        });
        app.view = View::Questions;
        app
    }

    /// Where the drawn picker shows option `i`.
    fn option_at(app: &App, i: usize) -> Option<(u16, u16)> {
        (0..20u16).find_map(|y| {
            (app.inbox.hit(30, y) == Some(crate::board_questions::Click::Pick(i)))
                .then_some((30, y))
        })
    }

    #[test]
    fn a_click_on_an_option_opens_the_confirm_box_and_never_sends() {
        let mut app = board_with_q33();
        let (refresh, _) = mpsc::channel();
        screen(&mut app, 60);
        let (x, y) = option_at(&app, 1).unwrap_or_else(|| unreachable!("option 2 drawn"));
        let key = app.mouse(click(x, y));
        assert_eq!(key.map(|k| k.code), Some(KeyCode::Enter));
        // Fed to the tab as the event loop does: it opens the box only.
        let quit = app.questions_key(key.unwrap_or_else(|| unreachable!()), &refresh);
        assert!(!quit);
        let pending = app.inbox.confirming().cloned();
        assert_eq!(
            pending.as_ref().map(|p| (p.n, p.text.as_str())),
            Some((33, "fold it into the switch-over cook"))
        );
        let text = screen(&mut app, 60).join("\n");
        assert!(
            text.contains("Answer Q33 with: fold it into the switch-over cook"),
            "{text}"
        );
        assert_eq!(
            text.lines().last(),
            Some("⏎ send · esc back · ⌃c quit"),
            "{text}"
        );
        // Another option, the box itself, outside it: no click confirms.
        for (cx, cy) in [(x, y), (x, y.saturating_sub(1)), (30, 10), (0, 19), (59, 2)] {
            assert_eq!(app.mouse(click(cx, cy)), None, "click at {cx},{cy}");
        }
        assert_eq!(app.inbox.confirming().cloned(), pending);
    }

    #[test]
    fn a_question_answered_here_cannot_be_clicked_again() {
        // Q33: the row stayed listed until the next refresh, with the cursor
        // back on option 1, so a second click on it sent the answer again.
        let mut app = board_with_q33();
        screen(&mut app, 60);
        let (x, y) = option_at(&app, 0).unwrap_or_else(|| unreachable!("option 1 drawn"));
        let enter = event::KeyEvent::new(KeyCode::Enter, event::KeyModifiers::NONE);
        let shown = app
            .snap
            .as_ref()
            .map(|s| s.questions.clone())
            .unwrap_or_default();
        assert!(app.mouse(click(x, y)).is_some());
        assert_eq!(
            app.inbox.key(enter, &shown),
            crate::board_questions::Action::None
        );
        screen(&mut app, 60);
        assert!(matches!(
            app.inbox.key(enter, &shown),
            crate::board_questions::Action::Send { n: 33, .. }
        ));
        // A refresh read before the answer was recorded still lists Q33.
        let stale = app.snap.clone().unwrap_or_default();
        app.take(stale);
        let text = screen(&mut app, 60).join("\n");
        assert!(text.contains("No open questions"), "{text}");
        assert_eq!(app.mouse(click(x, y)), None);
        assert!(app.inbox.confirming().is_none());
    }

    #[test]
    fn while_the_box_is_open_tabs_clicks_and_right_clicks_do_nothing() {
        let mut app = board_with_q33();
        let (refresh, _) = mpsc::channel();
        screen(&mut app, 60);
        let (x, y) = option_at(&app, 0).unwrap_or_else(|| unreachable!("option 1 drawn"));
        let enter = app
            .mouse(click(x, y))
            .unwrap_or_else(|| unreachable!("a click"));
        app.questions_key(enter, &refresh);
        assert!(app.inbox.confirming().is_some());
        screen(&mut app, 60);
        // The Tasks tab's label, on the tab row.
        let tasks_tab = (2..12).find_map(|cx| {
            app.hits
                .borrow()
                .iter()
                .any(|(r, h)| *h == Hit::View(View::Tasks) && r.contains((cx, 2).into()))
                .then_some((cx, 2))
        });
        let right = event::MouseEvent {
            kind: event::MouseEventKind::Down(event::MouseButton::Right),
            ..click(x, y)
        };
        let wheel = event::MouseEvent {
            kind: event::MouseEventKind::ScrollDown,
            ..click(x, y)
        };
        for m in [right, wheel]
            .into_iter()
            .chain(tasks_tab.map(|(cx, cy)| click(cx, cy)))
        {
            assert_eq!(app.mouse(m), None, "{m:?}");
        }
        assert_eq!(app.view, View::Questions);
        // Tab reaches the box, which ignores it.
        assert!(!app.tab_key(KeyCode::Tab));
        assert!(!app.tab_key(KeyCode::BackTab));
        let tab = event::KeyEvent::new(KeyCode::Tab, event::KeyModifiers::NONE);
        assert!(!app.questions_key(tab, &refresh));
        assert!(app.inbox.confirming().is_some());
        // Switching views by any other way closes it.
        app.switch(View::Tasks);
        app.switch(View::Questions);
        assert!(app.inbox.confirming().is_none());
    }

    #[test]
    fn the_board_passes_an_answer_after_a_double_dash() {
        use clap::Parser as _;
        let args = answer_args("eu-sous", 33, "--help");
        let parsed = crate::Cli::try_parse_from(std::iter::once("kitchn".to_owned()).chain(args));
        let Ok(crate::Cli {
            command: crate::Command::Answer {
                question, id, text, ..
            },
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
            answer_outcome(true, "Usage: kitchn answer [OPTIONS] <ID> <TEXT>\n", ""),
            Err("not sent: kitchn answer did not say it answered".to_owned())
        );
        assert_eq!(
            answer_outcome(false, "", "kitchn: Q33 is already answered: yes\n"),
            Err("not sent: Q33 is already answered: yes".to_owned())
        );
    }

    #[test]
    fn a_message_keeps_the_keys_that_fit_and_refreshing_clears() {
        let mut app = board(Some("eu"));
        app.message = "#4 waits: blocked by #9".into();
        app.issues
            .take(vec![(None, Ok(crate::board_issues::tests::fixture()))]);
        app.view = View::Issues;
        assert_eq!(
            screen(&mut app, 100).last().map(String::as_str),
            Some("#4 waits: blocked by #9   ⏎ cook · ↑↓ select · r refresh · ⇥ views · q quit")
        );
        assert_eq!(
            screen(&mut app, 30).last().map(String::as_str),
            Some("#4 waits: blocked by #9")
        );
        app.message = REFRESHING.into();
        app.take(Snapshot::default());
        assert!(app.message.is_empty());
        app.message = "kept".into();
        app.take(Snapshot::default());
        assert_eq!(app.message, "kept");
    }

    #[test]
    fn an_unreadable_task_store_is_not_an_empty_one() {
        let mut app = board(Some("eu"));
        app.take(Snapshot {
            errors: vec!["reading tasks: permission denied".into()],
            ..Snapshot::default()
        });
        let text = screen(&mut app, 100).join("\n");
        assert!(!text.contains("No tasks yet"), "{text}");
        assert!(text.contains("Tasks could not be read."), "{text}");
        assert!(text.contains("reading tasks: permission denied"), "{text}");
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
    fn known_projects_lists_sous_chefs_and_rejects_nothing_known() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert!(known_projects(&home).is_empty());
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
}
