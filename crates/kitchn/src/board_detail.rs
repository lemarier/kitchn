//! A cook's stage (cooking → inspecting → revise/fixing → ready → PR), and
//! the board's detail view of one task: stage strip, facts, report, questions,
//! activity feed and latest screen.

use std::fs;

use kitchn_core::{
    Activity, ActivityKind, Home, Question, Rex, RexCli, Role, TaskMeta, TaskState, output_path,
    questions, recent_activity,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};

/// Where a cook is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Writing code.
    Cooking,
    /// A fix round is running.
    Fixing,
    /// Waiting on an answer.
    Question,
    /// Finished, not inspected yet.
    ToInspect,
    /// An inspection is running.
    Inspecting,
    /// The inspection asks for changes.
    Revise,
    /// The inspection found it sound: ready for a pull request.
    Ready,
    /// A pull request is open.
    InReview,
    /// It failed.
    Failed,
}

/// The pipeline the strip shows, in order.
const PIPELINE: [(&str, &[Stage]); 5] = [
    ("cook", &[Stage::Cooking, Stage::Question, Stage::Failed]),
    ("inspect", &[Stage::ToInspect, Stage::Inspecting]),
    ("fix", &[Stage::Revise, Stage::Fixing]),
    ("ready", &[Stage::Ready]),
    ("PR", &[Stage::InReview]),
];

impl Stage {
    /// Short label for the board's STAGE column.
    #[must_use]
    pub fn label(self, fix_round: u32, pr: Option<u64>) -> String {
        match self {
            Self::Cooking => "cooking".into(),
            Self::Fixing => format!("fixing (round {fix_round})"),
            Self::Question => "question".into(),
            Self::ToInspect => "to inspect".into(),
            Self::Inspecting => "inspecting".into(),
            Self::Revise => "revise".into(),
            Self::Ready => "ready for PR".into(),
            Self::InReview => pr.map_or_else(|| "in review".into(), |n| format!("PR #{n}")),
            Self::Failed => "failed".into(),
        }
    }

    /// Its color.
    #[must_use]
    pub const fn color(self) -> Color {
        match self {
            Self::Cooking | Self::Fixing | Self::Inspecting => Color::Yellow,
            Self::Question => Color::Magenta,
            Self::ToInspect | Self::Revise => Color::Cyan,
            Self::Ready | Self::InReview => Color::Green,
            Self::Failed => Color::Red,
        }
    }
}

/// A cook's stage from its state, its latest inspection's verdict (or
/// state), its fix round and its pull request.
#[must_use]
pub fn stage(state: &TaskState, inspection: &str, fix_round: u32, pr: Option<u64>) -> Stage {
    let verdict = inspection.split_whitespace().next().unwrap_or_default();
    match state {
        TaskState::Blocked(k) if k == "question" => Stage::Question,
        TaskState::Failed => Stage::Failed,
        TaskState::Working if fix_round > 0 => Stage::Fixing,
        TaskState::Working | TaskState::Blocked(_) => Stage::Cooking,
        TaskState::Done if pr.is_some() => Stage::InReview,
        TaskState::Done => match verdict {
            "" => Stage::ToInspect,
            "working" => Stage::Inspecting,
            "sound" => Stage::Ready,
            _ => Stage::Revise,
        },
    }
}

/// How long ago `start` was, both ISO UTC times ("12m", "1h 05m"); "?" if
/// either cannot be read.
fn since(start: &str, now: &str) -> String {
    let secs = |t: &str| -> Option<i64> {
        let (date, time) = t.trim_end_matches('Z').split_once('T')?;
        let d: Vec<i64> = date
            .split('-')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        let h: Vec<i64> = time
            .split(':')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        let (&[y, mo, da], &[hh, mm, ss]) = (d.as_slice(), h.as_slice()) else {
            return None;
        };
        // Days since the epoch (proleptic Gregorian), for differences only.
        let (y, mo) = if mo <= 2 { (y - 1, mo + 12) } else { (y, mo) };
        let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * (mo - 3) + 2) / 5 + da;
        Some(((days * 24 + hh) * 60 + mm) * 60 + ss)
    };
    match (secs(start), secs(now)) {
        (Some(a), Some(b)) if b >= a => {
            let m = (b - a) / 60;
            if m >= 60 {
                format!("{}h {:02}m", m / 60, m % 60)
            } else if m > 0 {
                format!("{m}m")
            } else {
                format!("{}s", b - a)
            }
        }
        _ => "?".into(),
    }
}

/// Everything the detail view shows, read when it opens.
pub struct Detail {
    pub meta: TaskMeta,
    pub state: TaskState,
    pub stage: Option<Stage>,
    pub stage_label: String,
    pub inspection: String,
    pub report: Vec<String>,
    pub questions: Vec<Question>,
    pub feed: Vec<Activity>,
    pub screen: Vec<String>,
    /// Commands the agent launched that have not ended (from its hooks).
    pub runs: Vec<crate::hook::OpenRun>,
    /// Whether its tab logs commands (tabs opened before the hooks do not).
    pub hooked: bool,
    /// Its processes using CPU now (the agent itself left out).
    pub busy: Vec<crate::procs::Proc>,
}

impl Detail {
    /// Reads `meta`'s details now.
    pub fn read(
        home: &Home,
        rex: &RexCli,
        meta: TaskMeta,
        state: TaskState,
        inspection: String,
    ) -> Self {
        let fix_round = meta
            .extra_str("fix_round")
            .and_then(|r| r.parse().ok())
            .unwrap_or(0);
        let cook_stage =
            (meta.role == Role::Cook).then(|| stage(&state, &inspection, fix_round, meta.pr));
        let stage_label =
            cook_stage.map_or_else(|| state.to_string(), |s| s.label(fix_round, meta.pr));
        let report = fs::read_to_string(output_path(home, &meta))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(10)
            .map(str::to_owned)
            .collect();
        let screen = meta
            .block
            .as_ref()
            .and_then(|b| rex.screen_tail(b, 14).ok().flatten())
            .map(|t| t.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        let busy = crate::procs::of_task(&meta)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !p.is_agent() && p.cpu >= 5.0)
            .collect();
        Self {
            runs: crate::hook::task_runs(home, &meta.id),
            hooked: home.task_dir(&meta.id).join("runs.jsonl").exists(),
            busy,
            questions: questions(home, &meta.id)
                .into_iter()
                .rev()
                .take(3)
                .collect(),
            feed: recent_activity(home, &meta.id, 40),
            meta,
            state,
            stage: cook_stage,
            stage_label,
            inspection,
            report,
            screen,
        }
    }

    /// The pipeline, the current step highlighted.
    fn strip(&self) -> Line<'static> {
        let Some(current) = self.stage else {
            return Line::from(self.stage_label.clone()).bold();
        };
        let mut spans = Vec::new();
        for (i, (name, stages)) in PIPELINE.iter().enumerate() {
            if i > 0 {
                spans.push(Span::from(" → ").dim());
            }
            if stages.contains(&current) {
                spans.push(Span::styled(
                    format!(" {} ", self.stage_label),
                    Style::new().fg(Color::Black).bg(current.color()).bold(),
                ));
            } else {
                spans.push(Span::from((*name).to_owned()).dim());
            }
        }
        Line::from(spans)
    }

    fn facts(&self) -> Vec<Line<'static>> {
        let m = &self.meta;
        let row = |k: &str, v: String| {
            Line::from(vec![Span::from(format!("{k:<11}")).dim(), Span::from(v)])
        };
        let mut lines = vec![self.strip(), Line::raw("")];
        lines.push(row(
            "task",
            format!("{} · {} · {}", m.id, m.agent, self.state),
        ));
        if let Some(b) = &m.branch {
            lines.push(row("branch", b.clone()));
        }
        if let Some(w) = &m.worktree {
            lines.push(row("worktree", w.display().to_string()));
        }
        if !self.inspection.is_empty() {
            lines.push(row("inspection", self.inspection.clone()));
        }
        if let Some(last) = self
            .feed
            .iter()
            .rev()
            .find(|a| a.kind != ActivityKind::Guard)
        {
            lines.push(row(
                "last heard",
                last.at.replace('T', " ").trim_end_matches('Z').to_owned(),
            ));
        }
        if let Some(head) = self.feed.iter().rev().find_map(|a| a.head.clone()) {
            lines.push(row("checkpoint", head));
        }
        for q in &self.questions {
            let state = if q.is_open() { "open" } else { "answered" };
            lines.push(row(&format!("Q{} {state}", q.n), q.text.clone()));
        }
        if !self.report.is_empty() {
            lines.push(Line::raw(""));
            lines.push(Line::from("report").bold());
            lines.extend(self.report.iter().map(|l| Line::from(l.clone())));
        }
        lines
    }

    fn feed_lines(&self) -> Vec<Line<'static>> {
        if self.feed.is_empty() {
            return vec![
                Line::from("nothing recorded yet").dim(),
                Line::from("cooks ping at milestones; the heartbeat adds their latest message")
                    .dim(),
            ];
        }
        self.feed
            .iter()
            .rev()
            .map(|a| {
                let color = match a.kind {
                    ActivityKind::Ping => Color::Green,
                    ActivityKind::Question => Color::Magenta,
                    ActivityKind::Guard => Color::Red,
                    ActivityKind::Screen => Color::Gray,
                    _ => Color::Cyan,
                };
                let time = a.at.get(11..16).unwrap_or_default().to_owned();
                let head = a
                    .head
                    .as_ref()
                    .map_or_else(String::new, |h| format!(" @{h}"));
                Line::from(vec![
                    Span::from(format!("{time} ")).dim(),
                    Span::styled(format!("{:<8}", a.kind.to_string()), Style::new().fg(color)),
                    Span::from(a.text.clone()),
                    Span::from(head).dim(),
                ])
            })
            .collect()
    }

    /// What it is running: the commands its hooks logged, then the
    /// processes busy now.
    fn run_lines(&self) -> Vec<Line<'static>> {
        let now = crate::util::now_utc();
        let mut lines: Vec<Line<'static>> = self
            .runs
            .iter()
            .rev()
            .map(|r| {
                let what = if r.description.is_empty() {
                    r.command.clone()
                } else {
                    r.description.clone()
                };
                let what: String = what
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(80)
                    .collect();
                let since = Span::styled(
                    format!("{:>8} ", since(&r.started_at, &now)),
                    Style::new().dim(),
                );
                let tag = if r.background {
                    Span::from("bg ").fg(Color::Blue)
                } else {
                    Span::from("   ")
                };
                Line::from(vec![since, tag, Span::from(what)])
            })
            .collect();
        if !self.hooked {
            lines.push(Line::from("its tab predates kitchn's hooks: busy processes only").dim());
        } else if lines.is_empty() {
            lines.push(Line::from("no command running").dim());
        }
        if !self.busy.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from("busy now").bold());
            let mut busy: Vec<&crate::procs::Proc> = self.busy.iter().collect();
            busy.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
            lines.extend(busy.iter().map(|p| {
                Line::from(vec![
                    Span::styled(format!("{:>8} ", p.running_for()), Style::new().dim()),
                    Span::styled(format!("{:>4.0}% ", p.cpu), Style::new().fg(Color::Yellow)),
                    Span::from(format!("{} ", p.program())),
                    Span::from(format!("pid {}", p.pid)).dim(),
                ])
            }));
        }
        lines
    }

    /// Draws the view in `area`.
    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        let [top, bottom] =
            Layout::vertical([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(area);
        let [facts, feed] =
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(top);
        let title = format!(
            " {} ",
            self.meta
                .issue
                .map_or_else(|| self.meta.id.to_string(), |i| format!("cook #{i}"))
        );
        frame.render_widget(
            Paragraph::new(self.facts())
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(title)),
            facts,
        );
        frame.render_widget(
            Paragraph::new(self.feed_lines())
                .wrap(Wrap { trim: true })
                .block(Block::bordered().title(" activity (newest first) ")),
            feed,
        );
        let screen: Vec<Line> = if self.screen.is_empty() {
            vec![Line::from("its tab is closed").dim()]
        } else {
            self.screen.iter().map(|l| Line::from(l.clone())).collect()
        };
        let [procs_area, screen_area] =
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
                .areas(bottom);
        frame.render_widget(
            Paragraph::new(self.run_lines()).block(Block::bordered().title(" running ")),
            procs_area,
        );
        frame.render_widget(
            Paragraph::new(screen).block(Block::bordered().title(" screen (live, r to refresh) ")),
            screen_area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_reads_iso_times() {
        assert_eq!(
            since("2026-12-17T10:00:00Z", "2026-12-17T11:05:30Z"),
            "1h 05m"
        );
        assert_eq!(since("2026-12-31T23:59:00Z", "2027-01-01T00:11:00Z"), "12m");
        assert_eq!(since("2026-12-17T10:00:00Z", "2026-12-17T10:00:40Z"), "40s");
        assert_eq!(since("garbage", "2026-12-17T10:00:00Z"), "?");
        assert_eq!(since("2026-12-17T11:00:00Z", "2026-12-17T10:00:00Z"), "?");
    }

    #[test]
    fn stages_follow_the_cooks_life() {
        let done = TaskState::Done;
        assert_eq!(stage(&TaskState::Working, "", 0, None), Stage::Cooking);
        assert_eq!(stage(&TaskState::Working, "revise", 2, None), Stage::Fixing);
        assert_eq!(stage(&done, "", 0, None), Stage::ToInspect);
        assert_eq!(stage(&done, "working", 0, None), Stage::Inspecting);
        assert_eq!(stage(&done, "revise (2)", 1, None), Stage::Revise);
        assert_eq!(stage(&done, "sound", 1, None), Stage::Ready);
        assert_eq!(stage(&done, "sound", 1, Some(113)), Stage::InReview);
    }

    #[test]
    fn blocked_and_failed_stand_out() {
        assert_eq!(
            stage(&TaskState::Blocked("question".into()), "", 0, None),
            Stage::Question
        );
        assert_eq!(
            stage(&TaskState::Blocked("other".into()), "", 0, None),
            Stage::Cooking
        );
        assert_eq!(stage(&TaskState::Failed, "sound", 0, None), Stage::Failed);
    }

    #[test]
    fn labels_name_the_round_and_pr() {
        assert_eq!(Stage::Fixing.label(2, None), "fixing (round 2)");
        assert_eq!(Stage::InReview.label(0, Some(113)), "PR #113");
        assert_eq!(Stage::InReview.label(0, None), "in review");
    }
}
