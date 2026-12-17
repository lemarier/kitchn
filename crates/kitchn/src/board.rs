//! `kitchn board`: a live table of open tasks, sous-chefs and free disk.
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
use kitchn_core::{Home, Rex, RexCli, Role, TaskMeta, TaskState, output_path, state_of};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Row, Table, TableState};
use ratatui::{DefaultTerminal, Frame};

const REFRESH: Duration = Duration::from_secs(5);

/// One row of the board.
#[derive(Debug, Clone)]
struct TaskRow {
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

/// Everything on screen, read in one pass.
#[derive(Debug, Clone, Default)]
struct Snapshot {
    tasks: Vec<TaskRow>,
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

fn sous(home: &Home, rex: &impl Rex) -> Vec<SousRow> {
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
            (!off).then_some(SousRow { name, alive })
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

fn snapshot(home: &Home, rex: &RexCli) -> Snapshot {
    let mut snap = Snapshot {
        free: free_disk(home),
        sous: sous(home, rex),
        ..Snapshot::default()
    };
    match home.open_tasks() {
        Ok((open, bad)) => {
            snap.errors.extend(bad.iter().map(ToString::to_string));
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

struct App {
    snap: Option<Snapshot>,
    at: Option<Instant>,
    table: TableState,
    message: String,
}

impl App {
    fn draw(&mut self, frame: &mut Frame) {
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(2),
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
            Span::from("kitchn").bold(),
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
        frame.render_widget(
            Paragraph::new(vec![Line::from(spans), Line::from(sous)]),
            head,
        );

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
                Constraint::Length(9),
                Constraint::Length(13),
                Constraint::Length(6),
                Constraint::Length(9),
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

        let help = if self.message.is_empty() {
            "↑↓ select · ⏎ open its tab · r refresh · q quit".to_owned()
        } else {
            self.message.clone()
        };
        frame.render_widget(Paragraph::new(help).dim(), foot);
    }

    fn selected_block(&self) -> Option<String> {
        let snap = self.snap.as_ref()?;
        snap.tasks.get(self.table.selected()?)?.block.clone()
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

fn spawn_reader(refresh: mpsc::Receiver<()>, tx: mpsc::Sender<Snapshot>) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    thread::spawn(move || {
        loop {
            if tx.send(snapshot(&home, &rex)).is_err() {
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

fn event_loop(terminal: &mut DefaultTerminal) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let (refresh_tx, refresh_rx) = mpsc::channel();
    spawn_reader(refresh_rx, tx)?;
    let mut app = App {
        snap: None,
        at: None,
        table: TableState::default(),
        message: String::new(),
    };
    loop {
        while let Ok(snap) = rx.try_recv() {
            if app.table.selected().is_none() && !snap.tasks.is_empty() {
                app.table.select(Some(0));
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
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Down | KeyCode::Char('j') => app.table.select_next(),
            KeyCode::Up | KeyCode::Char('k') => app.table.select_previous(),
            KeyCode::Char('r') => {
                let _ = refresh_tx.send(());
                app.message = "refreshing…".into();
            }
            KeyCode::Enter => {
                app.message = app
                    .selected_block()
                    .map_or_else(|| "no pane for this task".into(), |b| focus(&b));
            }
            _ => {}
        }
    }
}

pub fn run() -> Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal);
    ratatui::restore();
    result
}
