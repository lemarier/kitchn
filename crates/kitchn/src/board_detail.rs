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
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};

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

/// An agent's screen without its input box and footer: the conversation,
/// trailing blank lines dropped. A screen with no input box is kept whole.
fn conversation(screen: &str) -> Vec<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let prompt = lines.iter().rposition(|l| l.trim_start().starts_with('❯'));
    let end = prompt
        .and_then(|p| {
            lines
                .get(..p)?
                .iter()
                .rposition(|l| l.trim_start().starts_with('─'))
        })
        .unwrap_or(lines.len());
    let mut kept: Vec<String> = lines.iter().take(end).map(|l| (*l).to_owned()).collect();
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    kept
}

/// Rows `lines` take at `width` columns, wrapped.
fn rows(lines: &[Line<'_>], width: u16) -> u16 {
    let w = usize::from(width.max(1));
    let total: usize = lines.iter().map(|l| l.width().div_ceil(w).max(1)).sum();
    u16::try_from(total).unwrap_or(u16::MAX)
}

/// Below this many columns the view is one column (phones, narrow panes).
const NARROW: u16 = 110;

/// A report's gist: what the board shows instead of the whole file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReportSummary {
    /// `Outcome:` (done, blocked, failed…).
    pub outcome: Option<String>,
    /// `Head:`, short.
    pub head: Option<String>,
    /// The first lines of prose, at most two.
    pub gist: Vec<String>,
    /// How many lines the report has.
    pub lines: usize,
}

impl ReportSummary {
    /// Reads the fields a report starts with and its first prose.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut s = Self {
            lines: text.lines().filter(|l| !l.trim().is_empty()).count(),
            ..Self::default()
        };
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let field = |name: &str| {
                line.strip_prefix(name)
                    .and_then(|r| r.strip_prefix(':'))
                    .map(|v| v.trim().trim_matches('*').trim().to_owned())
            };
            if let Some(v) = field("Outcome").or_else(|| field("**Outcome")) {
                s.outcome = Some(v.to_lowercase());
            } else if let Some(v) = field("Head").or_else(|| field("**Head")) {
                s.head = Some(v.chars().take(8).collect());
            } else if s.gist.len() < 2 && !line.starts_with('#') && !line.starts_with("---") {
                let prose = line.trim_start_matches(['-', '*', ' ']);
                s.gist.push(prose.chars().take(220).collect());
            }
        }
        s
    }

    /// The outcome's colour.
    fn color(&self) -> Color {
        match self
            .outcome
            .as_deref()
            .map(|o| o.split_whitespace().next().unwrap_or_default())
        {
            Some("done" | "ready") => Color::Green,
            Some("blocked" | "partial") => Color::Yellow,
            Some("failed") => Color::Red,
            _ => Color::Gray,
        }
    }
}

/// Everything the detail view shows, read when it opens.
pub struct Detail {
    pub meta: TaskMeta,
    pub state: TaskState,
    pub stage: Option<Stage>,
    pub stage_label: String,
    pub inspection: String,
    pub report: Option<ReportSummary>,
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
            .ok()
            .filter(|t| !t.trim().is_empty())
            .map(|t| ReportSummary::parse(&t));
        let screen = meta
            .block
            .as_ref()
            .and_then(|b| rex.screen_tail(b, 40).ok().flatten())
            .map(|t| conversation(&t))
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

    /// Who and where, on one line.
    fn identity(&self) -> Line<'static> {
        let m = &self.meta;
        let mut spans = vec![
            Span::from(format!("{} ", m.id)).bold(),
            Span::from(format!("· {} · {}", m.agent, self.state)).dim(),
        ];
        if let Some(b) = &m.branch {
            spans.push(Span::from(format!(" · {b}")).dim());
        }
        if let Some(last) = self
            .feed
            .iter()
            .rev()
            .find(|a| a.kind != ActivityKind::Guard)
        {
            spans.push(
                Span::from(format!(
                    " · heard from {} ago",
                    since(&last.at, &crate::util::now_utc())
                ))
                .dim(),
            );
        }
        Line::from(spans)
    }

    /// Whether its agent is in the middle of a turn (from its screen).
    fn mid_turn(&self) -> bool {
        self.screen.iter().any(|l| l.contains("esc to interrupt"))
    }

    /// The latest ping, its next step, what it is doing, what it waits on.
    fn now_lines(&self) -> Vec<Line<'static>> {
        let now = crate::util::now_utc();
        let key = |k: &str| Span::from(format!("{k:<8}")).dim();
        let mut lines = Vec::new();
        let ping = self
            .feed
            .iter()
            .rev()
            .find(|a| a.kind == ActivityKind::Ping);
        match ping {
            Some(p) => lines.push(Line::from(vec![
                key("ping"),
                Span::from(p.text.clone()).fg(Color::Green),
                Span::from(format!("  {} ago", since(&p.at, &now))).dim(),
            ])),
            None => lines.push(Line::from(vec![key("ping"), Span::from("none yet").dim()])),
        }
        if let Some(next) = ping.and_then(|p| p.next.clone()) {
            lines.push(Line::from(vec![key("next"), Span::from(next).bold()]));
        }
        let doing = self.runs.last().map_or_else(
            || {
                if self.screen.is_empty() {
                    Span::from("its tab is closed").dim()
                } else if self.mid_turn() {
                    Span::from("working")
                } else {
                    Span::from("idle at its prompt").fg(Color::Yellow)
                }
            },
            |r| {
                let what = if r.description.is_empty() {
                    &r.command
                } else {
                    &r.description
                };
                let what: String = what
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(100)
                    .collect();
                Span::from(format!("{what}  ({} ago)", since(&r.started_at, &now)))
            },
        );
        lines.push(Line::from(vec![key("doing"), doing]));
        for q in self.questions.iter().filter(|q| q.is_open()) {
            lines.push(Line::from(vec![
                key("waits"),
                Span::from(format!("Q{} ", q.n)).fg(Color::Magenta).bold(),
                Span::from(q.text.clone()),
                Span::from("  (answer on the Questions tab)").dim(),
            ]));
        }
        lines
    }

    /// Its result so far: report summary, inspection, checkpoint.
    fn result_lines(&self) -> Vec<Line<'static>> {
        let key = |k: &str| Span::from(format!("{k:<11}")).dim();
        let mut lines = Vec::new();
        match &self.report {
            Some(r) => {
                let outcome = r.outcome.clone().unwrap_or_else(|| "written".into());
                let mut first = vec![key("report"), Span::from(outcome).fg(r.color()).bold()];
                if let Some(h) = &r.head {
                    first.push(Span::from(format!(" at {h}")).dim());
                }
                first.push(Span::from(format!(" · {} lines", r.lines)).dim());
                lines.push(Line::from(first));
                lines.extend(
                    r.gist.iter().map(|g| {
                        Line::from(vec![Span::from(" ".repeat(11)), Span::from(g.clone())])
                    }),
                );
            }
            None => lines.push(Line::from(vec![
                key("report"),
                Span::from("not written yet").dim(),
            ])),
        }
        if !self.inspection.is_empty() {
            let color = if self.inspection.starts_with("revise") {
                Color::Yellow
            } else {
                Color::Green
            };
            lines.push(Line::from(vec![
                key("inspection"),
                Span::from(self.inspection.clone()).fg(color),
            ]));
        }
        if let Some(a) = self.feed.iter().rev().find(|a| a.head.is_some()) {
            let head = a.head.clone().unwrap_or_default();
            let dirty = if a.dirty {
                " + uncommitted changes"
            } else {
                ""
            };
            lines.push(Line::from(vec![
                key("checkpoint"),
                Span::from(format!("{head}{dirty}")),
            ]));
        }
        for q in self.questions.iter().filter(|q| !q.is_open()) {
            lines.push(Line::from(vec![
                key(&format!("Q{} done", q.n)),
                Span::from(q.text.clone()).dim(),
            ]));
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
                    // The agent's own words (pings) in full; screen reads cut short.
                    if a.kind == ActivityKind::Screen {
                        let short: String = a.text.chars().take(180).collect();
                        let cut = if a.text.chars().count() > 180 {
                            "…"
                        } else {
                            ""
                        };
                        Span::from(format!("{short}{cut}")).dim()
                    } else {
                        Span::from(a.text.clone())
                    },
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

    /// Draws the view in `area`: two columns when wide, one when narrow.
    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        let boxed = |title: &str| {
            Block::bordered()
                .border_type(BorderType::Rounded)
                .title(format!(" {title} "))
        };
        let now = self.now_lines();
        let now_h = rows(&now, area.width.saturating_sub(2)).saturating_add(2);
        let result = self.result_lines();
        let narrow = area.width < NARROW;
        let head_lines = vec![self.strip(), self.identity()];
        let head_h = rows(&head_lines, area.width);
        let [head, now_area, rest] = Layout::vertical([
            Constraint::Length(head_h),
            Constraint::Length(now_h),
            Constraint::Min(4),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(head_lines).wrap(Wrap { trim: true }), head);
        frame.render_widget(
            Paragraph::new(now)
                .wrap(Wrap { trim: true })
                .block(boxed("now").border_style(Style::new().fg(Color::Cyan))),
            now_area,
        );
        let feed = Paragraph::new(self.feed_lines())
            .wrap(Wrap { trim: true })
            .block(boxed("activity (newest first)"));
        let run_lines = self.run_lines();
        if narrow {
            // One column: what it did, then what runs; its screen is one key away.
            let result_h = rows(&result, rest.width.saturating_sub(2)).saturating_add(2);
            let run_h = u16::try_from(run_lines.len())
                .unwrap_or(1)
                .saturating_add(2)
                .min(8);
            let [result_area, feed_area, run_area] = Layout::vertical([
                Constraint::Length(result_h.min(rest.height / 3)),
                Constraint::Min(4),
                Constraint::Length(run_h),
            ])
            .areas(rest);
            frame.render_widget(
                Paragraph::new(result)
                    .wrap(Wrap { trim: true })
                    .block(boxed("result")),
                result_area,
            );
            frame.render_widget(feed, feed_area);
            frame.render_widget(Paragraph::new(run_lines).block(boxed("running")), run_area);
            return;
        }
        let [middle, bottom] =
            Layout::vertical([Constraint::Percentage(35), Constraint::Percentage(65)]).areas(rest);
        let [result_area, feed_area] =
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
                .areas(middle);
        frame.render_widget(
            Paragraph::new(result)
                .wrap(Wrap { trim: true })
                .block(boxed("result")),
            result_area,
        );
        frame.render_widget(feed, feed_area);
        let [run_area, screen_area] =
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
                .areas(bottom);
        frame.render_widget(Paragraph::new(run_lines).block(boxed("running")), run_area);
        let screen: Vec<Line> = if self.screen.is_empty() {
            vec![Line::from("its tab is closed").dim()]
        } else {
            // The end of the conversation: where the agent is now.
            let h = usize::from(screen_area.height.saturating_sub(2));
            let skip = self.screen.len().saturating_sub(h);
            self.screen
                .iter()
                .skip(skip)
                .map(|l| Line::from(l.clone()))
                .collect()
        };
        frame.render_widget(
            Paragraph::new(screen).block(boxed("screen · o opens its terminal")),
            screen_area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_keeps_the_conversation_only() {
        let screen = "⏺ Tests pass.\n\n✻ Done\n\n────\n❯ \n────\n  Est. usage: $8\n";
        assert_eq!(conversation(screen), ["⏺ Tests pass.", "", "✻ Done"]);
        assert_eq!(conversation("plain shell\n$ ls\n"), ["plain shell", "$ ls"]);
        assert!(conversation("").is_empty());
    }

    #[test]
    fn rows_count_wrapping() {
        let lines = [Line::from("x".repeat(25)), Line::from("")];
        assert_eq!(rows(&lines, 10), 4);
        assert_eq!(rows(&[], 10), 0);
        assert_eq!(rows(&lines, 0), 26);
    }

    #[test]
    fn a_report_is_summed_up() {
        let r = ReportSummary::parse(
            "# Report\n\nOutcome: done\nHead: d86db9afb29fb6f0\n\nDecision (David): remove the committee step.\n- Acceptance is the finance approver's.\n- third\n",
        );
        assert_eq!(r.outcome.as_deref(), Some("done"));
        assert_eq!(r.head.as_deref(), Some("d86db9af"));
        assert_eq!(
            r.gist,
            [
                "Decision (David): remove the committee step.",
                "Acceptance is the finance approver's."
            ]
        );
        assert_eq!(r.lines, 6);
        assert_eq!(r.color(), Color::Green);
    }

    #[test]
    fn bold_fields_and_odd_reports_still_parse() {
        let r = ReportSummary::parse("**Outcome:** Blocked\n");
        assert_eq!(r.outcome.as_deref(), Some("blocked"));
        assert_eq!(r.color(), Color::Yellow);
        assert_eq!(ReportSummary::parse(""), ReportSummary::default());
        assert_eq!(ReportSummary::parse("just prose").gist, ["just prose"]);
    }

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
