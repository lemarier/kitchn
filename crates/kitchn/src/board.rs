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

use anyhow::Result;
use kitchn_core::{
    Home, Rex, RexCli, Role, TaskMeta, TaskState, open_questions, output_path, state_of,
};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};

const REFRESH: Duration = Duration::from_secs(5);
/// The board's title when it shows every project.
const ALL_PROJECTS: &str = "all projects";

/// The project a board shows: a checkout's folder name (`eu-fstp`), or all.
fn project_of(m: &TaskMeta) -> &str {
    m.root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
}

/// Whether a task belongs on a board for `project` (`None`: every project).
fn on_board(project: Option<&str>, m: &TaskMeta) -> bool {
    project.is_none_or(|p| project_of(m) == p)
}

/// The projects kitchn knows: open tasks' checkouts and sous-chefs.
fn known_projects(home: &Home) -> Vec<String> {
    let mut names: Vec<String> = home
        .open_tasks()
        .map(|(open, _)| open.iter().map(|m| project_of(m).to_owned()).collect())
        .unwrap_or_default();
    if let Ok(dirs) = fs::read_dir(home.root().join("sous")) {
        names.extend(
            dirs.filter_map(std::result::Result::ok)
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
}

/// A repository's sous-chef.
#[derive(Debug, Clone)]
struct SousRow {
    name: String,
    alive: bool,
}

/// An open question from a worker.
#[derive(Debug, Clone)]
struct QuestionRow {
    task: String,
    who: String,
    n: u32,
    asked_at: String,
    text: String,
}

/// Everything on screen, read in one pass.
#[derive(Debug, Clone, Default)]
struct Snapshot {
    tasks: Vec<TaskRow>,
    questions: Vec<QuestionRow>,
    sous: Vec<SousRow>,
    free: String,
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
            (!off && project.is_none_or(|p| p == name)).then_some(SousRow { name, alive })
        })
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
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
                    QuestionRow {
                        task: q.task.to_string(),
                        who,
                        n: q.n,
                        asked_at: q.asked_at,
                        text: q.text,
                    }
                })
                .collect();
            let cooks: Vec<_> = open
                .iter()
                .filter(|m| m.role == Role::Cook)
                .map(|m| m.id.clone())
                .collect();
            for m in open.iter().filter(|m| {
                // A cook's inspections show in its row.
                !(m.role == Role::Inspector
                    && m.subject.as_ref().is_some_and(|s| cooks.contains(s)))
            }) {
                let m = m.clone();
                let inspection = if m.role == Role::Cook {
                    inspections(home, &open, &m, rex)
                } else {
                    String::new()
                };
                let state = state_of(home, &m, rex).unwrap_or_else(|e| {
                    snap.errors.push(format!("{}: {e}", m.id));
                    TaskState::Failed
                });
                snap.tasks.push(TaskRow {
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
    // Needing attention first, then by repository and task.
    snap.tasks.sort_by_key(|r| {
        let rank = match r.state {
            TaskState::Blocked(_) => 0,
            TaskState::Failed => 1,
            TaskState::Done => 2,
            TaskState::Working => 3,
        };
        (!r.is_cook, rank, r.repo.clone(), r.what.clone())
    });
    snap
}

fn state_style(s: &TaskState) -> Style {
    match s {
        TaskState::Working => Style::new().fg(Color::Yellow),
        TaskState::Done => Style::new().fg(Color::Green),
        TaskState::Failed => Style::new().fg(Color::Red),
        TaskState::Blocked(_) => Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD),
    }
}

/// Which tab of the board is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Tasks,
    Questions,
}

struct App {
    snap: Option<Snapshot>,
    at: Option<Instant>,
    table: TableState,
    questions: TableState,
    view: View,
    /// The answer being typed, when the answer line is open.
    input: Option<String>,
    message: String,
    /// The project shown, or "all projects".
    title: String,
}

impl App {
    fn draw(&mut self, frame: &mut Frame) {
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let Some(snap) = &self.snap else {
            frame.render_widget(Paragraph::new("reading tasks…").dim(), body);
            return;
        };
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
        let sous: Vec<Span> = std::iter::once(Span::from("sous-chefs ").dim())
            .chain(snap.sous.iter().map(|s| {
                if s.alive {
                    Span::from(format!("● {}  ", s.name)).green()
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
        let tabs = Line::from(vec![
            tab("Tasks", snap.tasks.len(), self.view == View::Tasks),
            Span::from(" "),
            q_tab,
        ]);
        frame.render_widget(
            Paragraph::new(vec![Line::from(spans), Line::from(sous), tabs]),
            head,
        );

        match self.view {
            View::Tasks => self.draw_tasks(frame, body),
            View::Questions => self.draw_questions(frame, body),
        }

        if let Some(input) = &self.input {
            let line = Line::from(vec![
                Span::from("answer › ").bold(),
                Span::from(input.clone()),
                Span::from("▏").dim(),
            ]);
            frame.render_widget(Paragraph::new(line), foot);
            return;
        }
        let help = if !self.message.is_empty() {
            self.message.clone()
        } else if self.view == View::Questions {
            "⇥ tasks · ↑↓ select · ⏎/a answer · o open its tab · r refresh · q quit".to_owned()
        } else {
            "⇥ questions · ↑↓ select · ⏎ open its tab · r refresh · q quit".to_owned()
        };
        frame.render_widget(Paragraph::new(help).dim(), foot);
    }

    fn draw_tasks(&mut self, frame: &mut Frame, body: ratatui::layout::Rect) {
        let Some(snap) = &self.snap else { return };
        // A one-project board needs no REPO column.
        let repo_width = if self.title == ALL_PROJECTS { 9 } else { 0 };
        let rows = snap.tasks.iter().map(|r| {
            let verdict = match r.inspection.split_whitespace().next() {
                Some("sound") => Style::new().fg(Color::Green),
                Some("revise" | "blocked" | "failed") => Style::new().fg(Color::Yellow),
                _ => Style::new().dim(),
            };
            Row::new(vec![
                Span::from(r.repo.clone()).dim(),
                if r.is_cook {
                    Span::from(r.what.clone()).bold()
                } else {
                    Span::from(r.what.clone()).dim()
                },
                Span::from(r.agent.clone()).dim(),
                Span::styled(r.state.to_string(), state_style(&r.state)),
                Span::styled(r.inspection.clone(), verdict),
                Span::from(r.detail.clone()),
            ])
        });
        let table = Table::new(
            rows,
            [
                Constraint::Length(repo_width),
                Constraint::Length(13),
                Constraint::Length(6),
                Constraint::Length(16),
                Constraint::Length(11),
                Constraint::Fill(1),
            ],
        )
        .header(
            Row::new(["REPO", "TASK", "AGENT", "STATE", "INSPECTION", "DETAIL"])
                .bold()
                .underlined(),
        )
        .row_highlight_style(Style::new().reversed())
        .block(Block::bordered().title(" open tasks "));
        frame.render_stateful_widget(table, body, &mut self.table);
    }

    fn draw_questions(&mut self, frame: &mut Frame, body: ratatui::layout::Rect) {
        let Some(snap) = &self.snap else { return };
        if snap.questions.is_empty() {
            frame.render_widget(
                Paragraph::new("No open questions.")
                    .dim()
                    .block(Block::bordered().title(" questions ")),
                body,
            );
            return;
        }
        let [list, full] =
            Layout::vertical([Constraint::Min(3), Constraint::Length(7)]).areas(body);
        let rows = snap.questions.iter().map(|q| {
            Row::new(vec![
                Span::from(q.asked_at.get(11..16).unwrap_or_default().to_owned()).dim(),
                Span::from(q.who.clone()).bold(),
                Span::from(format!("Q{}", q.n)).dim(),
                Span::from(q.text.clone()),
            ])
        });
        let table = Table::new(
            rows,
            [
                Constraint::Length(6),
                Constraint::Length(13),
                Constraint::Length(4),
                Constraint::Fill(1),
            ],
        )
        .header(
            Row::new(["UTC", "FROM", "", "QUESTION"])
                .bold()
                .underlined(),
        )
        .row_highlight_style(Style::new().reversed())
        .block(
            Block::bordered()
                .title(" open questions (answers go to the worker and its sous-chef) "),
        );
        frame.render_stateful_widget(table, list, &mut self.questions);
        let text = self.selected_question().map_or_else(String::new, |q| {
            format!("{} ({}) asks:\n{}", q.who, q.task, q.text)
        });
        frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: true })
                .block(Block::bordered()),
            full,
        );
    }

    fn selected_question(&self) -> Option<&QuestionRow> {
        self.snap
            .as_ref()?
            .questions
            .get(self.questions.selected()?)
    }

    fn selected_block(&self) -> Option<String> {
        let snap = self.snap.as_ref()?;
        match self.view {
            View::Tasks => snap.tasks.get(self.table.selected()?)?.block.clone(),
            View::Questions => {
                let task = &self.selected_question()?.task;
                snap.tasks.iter().find(|r| r.id == *task)?.block.clone()
            }
        }
    }
}

fn focus(block: &str) -> String {
    let rex = std::env::var("REX_BIN").unwrap_or_else(|_| "rex".into());
    match Command::new(rex)
        .args(["focus", "-s", block, block])
        .status()
    {
        Ok(s) if s.success() => String::new(),
        _ => "its tab is gone".into(),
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
    let title = project.clone().unwrap_or_else(|| ALL_PROJECTS.into());
    spawn_reader(refresh_rx, tx, project)?;
    let mut app = App {
        snap: None,
        at: None,
        table: TableState::default(),
        questions: TableState::default(),
        view: View::Tasks,
        input: None,
        message: String::new(),
        title,
    };
    loop {
        while let Ok(snap) = rx.try_recv() {
            if app.table.selected().is_none() && !snap.tasks.is_empty() {
                app.table.select(Some(0));
            }
            if app
                .questions
                .selected()
                .is_none_or(|i| i >= snap.questions.len())
            {
                app.questions
                    .select((!snap.questions.is_empty()).then_some(0));
            }
            app.snap = Some(snap);
            app.at = Some(Instant::now());
        }
        terminal.draw(|f| app.draw(f))?;
        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        app.message.clear();
        if app.input.is_some() {
            app.answer_key(key.code, &refresh_tx);
            continue;
        }
        let list = match app.view {
            View::Tasks => &mut app.table,
            View::Questions => &mut app.questions,
        };
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Down | KeyCode::Char('j') => list.select_next(),
            KeyCode::Up | KeyCode::Char('k') => list.select_previous(),
            KeyCode::Tab | KeyCode::BackTab => {
                app.view = match app.view {
                    View::Tasks => View::Questions,
                    View::Questions => View::Tasks,
                };
            }
            KeyCode::Char('r') => {
                let _ = refresh_tx.send(());
                app.message = "refreshing…".into();
            }
            KeyCode::Enter | KeyCode::Char('a') if app.view == View::Questions => {
                if app.selected_question().is_some() {
                    app.input = Some(String::new());
                }
            }
            KeyCode::Enter | KeyCode::Char('o') => {
                app.message = app
                    .selected_block()
                    .map_or_else(|| "no pane for this task".into(), |b| focus(&b));
            }
            _ => {}
        }
    }
}

impl App {
    /// A key while the answer line is open.
    fn answer_key(&mut self, code: KeyCode, refresh: &mpsc::Sender<()>) {
        let Some(input) = self.input.as_mut() else {
            return;
        };
        match code {
            KeyCode::Esc => self.input = None,
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char(c) => input.push(c),
            KeyCode::Enter => {
                let text = input.trim().to_owned();
                self.input = None;
                let Some(q) = self.selected_question().cloned() else {
                    return;
                };
                if text.is_empty() {
                    self.message = "empty answer: not sent".into();
                    return;
                }
                self.message = send_answer(&q.task, &text);
                let _ = refresh.send(());
            }
            _ => {}
        }
    }
}

/// Runs `kitchn answer --by owner`, and says how it went.
fn send_answer(task: &str, text: &str) -> String {
    let exe = std::env::current_exe().map_or_else(|_| "kitchn".into(), |p| p.display().to_string());
    match Command::new(exe)
        .args(["answer", "--by", "owner", task, text])
        .output()
    {
        Ok(out) if out.status.success() => format!("answered {task}; its sous-chef was told"),
        Ok(out) => format!("not sent: {}", String::from_utf8_lossy(&out.stderr).trim()),
        Err(e) => format!("not sent: {e}"),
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
    let result = event_loop(&mut terminal, project);
    ratatui::restore();
    result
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
            extra: std::collections::BTreeMap::new(),
        }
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
    }
}
