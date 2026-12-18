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
            Self::Fixing if fix_round > 0 => format!("fixing (round {fix_round})"),
            Self::Fixing => "fixing".into(),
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

/// `text` on one line (whitespace folded), cut to `max` characters with "…".
#[must_use]
pub fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// A ping without the "i100: " or "#111: " its cook put in front.
#[must_use]
pub fn without_tag(text: &str) -> &str {
    match text.split_once(": ") {
        Some((tag, rest))
            if !tag.is_empty()
                && !tag.contains(' ')
                && tag
                    .trim_start_matches(['i', '#'])
                    .chars()
                    .all(|c| c.is_ascii_digit())
                && tag.chars().any(|c| c.is_ascii_digit()) =>
        {
            rest
        }
        _ => text,
    }
}

/// A shell command without its set-up: `cd …`, `S=…` assignments and
/// `source …` steps dropped, so what it runs shows.
#[must_use]
pub fn plain_command(command: &str) -> String {
    let steps: Vec<&str> = command
        .split([';', '\n'])
        .flat_map(|s| s.split("&&"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let is_setup = |s: &str| {
        s.starts_with("cd ")
            || s.starts_with("source ")
            || s.starts_with("export ")
            || (s.split_once('=').is_some_and(|(k, v)| {
                !k.is_empty()
                    && k.chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                    && !v.contains(' ')
            }))
    };
    let kept: Vec<&str> = steps.iter().copied().filter(|s| !is_setup(s)).collect();
    if kept.is_empty() {
        steps.join("; ")
    } else {
        kept.join("; ")
    }
}

/// The pipeline on one line, the current step highlighted with `label`.
#[must_use]
pub fn pipeline(current: Stage, label: &str) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (name, stages)) in PIPELINE.iter().enumerate() {
        if i > 0 {
            spans.push(Span::from(" → ").dim());
        }
        if stages.contains(&current) {
            spans.push(Span::styled(
                format!(" {label} "),
                Style::new().fg(Color::Black).bg(current.color()).bold(),
            ));
        } else {
            spans.push(Span::from((*name).to_owned()).dim());
        }
    }
    Line::from(spans)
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
        // Working again after an inspection: on its findings, in its own tab.
        TaskState::Working if verdict == "working" => Stage::Inspecting,
        TaskState::Working if !verdict.is_empty() => Stage::Fixing,
        TaskState::Working | TaskState::Blocked(_) | TaskState::Starting => Stage::Cooking,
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
pub fn since(start: &str, now: &str) -> String {
    let secs = |t: &str| -> Option<i64> {
        let (date, time) = t.trim_end_matches('Z').split_once('T')?;
        let d: Vec<i64> = date
            .split('-')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        // A fraction of a second (a ping's milliseconds) is dropped.
        let whole = time.split_once('.').map_or(time, |(whole, _)| whole);
        let h: Vec<i64> = whole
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

/// Rows `lines` take at `width` columns, wrapped.
fn rows(lines: &[Line<'_>], width: u16) -> u16 {
    lines
        .iter()
        .map(|l| line_rows(l, width))
        .fold(0, u16::saturating_add)
}

/// Rows one line takes when wrapped at word boundaries, as `Wrap` does.
pub fn line_rows(line: &Line<'_>, width: u16) -> u16 {
    let width = usize::from(width.max(1));
    let text = line.to_string();
    let (mut rows, mut used) = (1usize, 0usize);
    for word in text.split(' ') {
        let w = word.chars().count();
        let need = if used == 0 { w } else { used + 1 + w };
        if need <= width {
            used = need;
        } else if w > width {
            // A word longer than the line is cut across rows.
            rows += usize::from(used > 0) + (w - 1) / width;
            used = (w - 1) % width + 1;
        } else {
            rows += 1;
            used = w;
        }
    }
    u16::try_from(rows).unwrap_or(u16::MAX)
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
    /// Whether its tab is open.
    pub tab_open: bool,
    /// Whether its agent is in the middle of a turn (from its tab's footer).
    pub mid_turn: bool,
    /// Commands the agent launched that have not ended (from its hooks).
    pub runs: Vec<crate::hook::OpenRun>,
    /// Whether its tab logs commands (tabs opened before the hooks do not).
    pub hooked: bool,
    /// Its processes using CPU now (the agent itself left out).
    pub busy: Vec<crate::procs::Proc>,
    /// Its pull request, as the heartbeat last saved it.
    pub pr: Option<crate::ci::PrInfo>,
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
        // Only the tab's footer is read: Rex shows the screen itself.
        let tail = meta
            .block
            .as_ref()
            .and_then(|b| rex.screen_tail(b, 6).ok().flatten());
        let tab_open = tail.is_some();
        let mid_turn = tail.is_some_and(|t| t.contains("esc to interrupt"));
        let busy = crate::procs::of_task(&meta)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !p.is_agent() && p.cpu >= 5.0)
            .collect();
        Self {
            pr: crate::ci::saved(home, &meta),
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
            tab_open,
            mid_turn,
        }
    }

    /// The pipeline, the current step highlighted.
    fn strip(&self) -> Line<'static> {
        self.stage.map_or_else(
            || Line::from(self.stage_label.clone()).bold(),
            |current| pipeline(current, &self.stage_label),
        )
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
                if !self.tab_open {
                    Span::from("its tab is closed").dim()
                } else if self.mid_turn {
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
    fn result_lines(&self, width: usize) -> Vec<Line<'static>> {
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
                lines.extend(r.gist.iter().map(|g| {
                    Line::from(vec![
                        Span::from(" ".repeat(11)),
                        Span::from(clip(g, width.saturating_sub(11).saturating_mul(2))),
                    ])
                }));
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
        let answered: Vec<_> = self.questions.iter().filter(|q| !q.is_open()).collect();
        if !answered.is_empty() {
            lines.push(Line::raw(""));
        }
        let room = width.saturating_sub(11);
        for q in answered {
            let ask = q.text.split_inclusive("? ").next().unwrap_or(&q.text);
            lines.push(Line::from(vec![
                key(&format!("Q{} ✓", q.n)),
                Span::from(clip(without_tag(ask), room)).dim(),
            ]));
            if let Some(answer) = &q.answer {
                lines.push(Line::from(vec![
                    Span::from(" ".repeat(11)),
                    Span::from("→ ").fg(Color::Green),
                    Span::from(clip(answer, room.saturating_sub(2))).fg(Color::Green),
                ]));
            }
        }
        lines
    }

    fn feed_lines(&self, width: usize) -> Vec<Line<'static>> {
        if self.feed.is_empty() {
            return vec![
                Line::from("nothing recorded yet").dim(),
                Line::from("cooks ping at milestones; the heartbeat adds their latest message")
                    .dim(),
            ];
        }
        // One line an entry; a ping (the cook's own words) may take two.
        let room = width.saturating_sub(8);
        self.feed
            .iter()
            .rev()
            .map(|a| {
                let (icon, color, max) = match a.kind {
                    ActivityKind::Ping => ("●", Color::Green, room.saturating_mul(2)),
                    ActivityKind::Question => ("?", Color::Magenta, room),
                    ActivityKind::Guard => ("!", Color::Red, room),
                    ActivityKind::Screen => ("›", Color::DarkGray, room),
                    _ => ("◆", Color::Cyan, room),
                };
                let time = a.at.get(11..16).unwrap_or_default().to_owned();
                let text = clip(without_tag(&a.text), max);
                let body = match a.kind {
                    ActivityKind::Ping => Span::from(text),
                    ActivityKind::Guard | ActivityKind::Screen => Span::from(text).dim(),
                    _ => Span::from(text).fg(Color::Gray),
                };
                Line::from(vec![
                    Span::from(format!("{time} ")).dim(),
                    Span::from(format!("{icon} ")).fg(color),
                    body,
                ])
            })
            .collect()
    }

    /// The pull request: state, review, checks, size, reviewers.
    fn pr_lines(&self, width: usize) -> Vec<Line<'static>> {
        let Some(pr) = &self.pr else {
            return Vec::new();
        };
        let key = |k: &str| Span::from(format!("{k:<9}")).dim();
        let word = |w: &str, c: Color| Span::from(w.to_lowercase().replace('_', " ")).fg(c);
        let state = match pr.state.as_str() {
            "MERGED" => word("merged", Color::Magenta),
            "CLOSED" => word("closed", Color::Red),
            "draft" => word("draft", Color::Gray),
            _ => word("open", Color::Green),
        };
        let mut lines = vec![
            Line::from(vec![
                Span::from(format!("#{} ", pr.number)).bold(),
                Span::from(clip(&pr.title, width.saturating_sub(8))).bold(),
            ]),
            Line::from(vec![
                key("state"),
                state,
                Span::from("  ·  ").dim(),
                Span::from(format!("+{} −{}", pr.size.0, pr.size.1)),
                Span::from(format!(" in {} files", pr.size.2)).dim(),
            ]),
        ];
        let review = match pr.review.as_str() {
            "APPROVED" => word("approved", Color::Green),
            "CHANGES_REQUESTED" => word("changes requested", Color::Yellow),
            "REVIEW_REQUIRED" => word("review required", Color::Cyan),
            "" => Span::from("none yet").dim(),
            other => word(other, Color::Gray),
        };
        let mut review_line = vec![key("review"), review];
        for (who, st) in &pr.reviews {
            review_line.push(Span::from(format!("  {who} ")).dim());
            review_line.push(Span::from(st.to_lowercase().replace('_', " ")).dim());
        }
        lines.push(Line::from(review_line));
        let mut checks = vec![
            key("checks"),
            Span::from(format!("{} ✓", pr.passed)).fg(Color::Green),
        ];
        if pr.running > 0 {
            checks.push(Span::from(format!("  {} running", pr.running)).fg(Color::Yellow));
        }
        if !pr.failed.is_empty() {
            checks.push(Span::from(format!("  {} ✗", pr.failed.len())).fg(Color::Red));
        }
        lines.push(Line::from(checks));
        for (name, _) in pr.failed.iter().take(4) {
            lines.push(Line::from(vec![
                Span::from(" ".repeat(9)),
                Span::from("✗ ").fg(Color::Red),
                Span::from(clip(name, width.saturating_sub(11))),
            ]));
        }
        if !pr.mergeable.is_empty() && pr.mergeable != "MERGEABLE" && pr.state != "MERGED" {
            let (text, color) = match pr.mergeable.as_str() {
                "CONFLICTING" => ("conflicts with its base", Color::Red),
                _ => ("mergeability not known yet", Color::Gray),
            };
            lines.push(Line::from(vec![key("merge"), Span::from(text).fg(color)]));
        }
        let ago = if pr.checked_at.is_empty() {
            String::new()
        } else {
            format!(
                "checked {} ago · ",
                since(&pr.checked_at, &crate::util::now_utc())
            )
        };
        lines.push(Line::from(format!("{ago}g refreshes · {}", pr.url)).dim());
        lines
    }

    /// What it is running: the commands its hooks logged, then the
    /// processes busy now.
    fn run_lines(&self) -> Vec<Line<'static>> {
        let now = crate::util::now_utc();
        let mut lines: Vec<Line<'static>> = self
            .runs
            .iter()
            .rev()
            .take(6)
            .map(|r| {
                let what = if r.description.is_empty() {
                    plain_command(&r.command)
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
                // A foreground command this old was most likely killed
                // before its end was logged.
                let stale = !r.background
                    && crate::board_questions::minutes_between(&r.started_at, &now)
                        .is_some_and(|m| m > 20);
                if stale {
                    Line::from(vec![
                        since,
                        tag,
                        Span::from(what).dim(),
                        Span::from("  no end seen").dim(),
                    ])
                } else {
                    Line::from(vec![since, tag, Span::from(what)])
                }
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
                .padding(ratatui::widgets::Padding::horizontal(1))
                .title(format!(" {title} "))
        };
        let now = self.now_lines();
        let now_h = rows(&now, area.width.saturating_sub(2)).saturating_add(2);
        let narrow = area.width < NARROW;
        let (result_w, feed_w) = if narrow {
            (
                usize::from(area.width.saturating_sub(4)),
                usize::from(area.width.saturating_sub(4)),
            )
        } else {
            (
                usize::from(area.width * 2 / 5).saturating_sub(4),
                usize::from(area.width * 3 / 5).saturating_sub(4),
            )
        };
        let result = self.result_lines(result_w);
        let pr = self.pr_lines(result_w);
        let pr_h = if pr.is_empty() {
            0
        } else {
            rows(&pr, u16::try_from(result_w).unwrap_or(u16::MAX)).saturating_add(2)
        };
        let pr_block = Paragraph::new(pr)
            .wrap(Wrap { trim: false })
            .block(boxed("pull request").border_style(Style::new().fg(Color::Magenta)));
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
        let feed = Paragraph::new(self.feed_lines(feed_w))
            .wrap(Wrap { trim: true })
            .block(boxed("activity · newest first"));
        let run_lines = self.run_lines();
        let run_h = u16::try_from(run_lines.len())
            .unwrap_or(1)
            .saturating_add(2)
            .min(10);
        let result_block = Paragraph::new(result.clone())
            .wrap(Wrap { trim: false })
            .block(boxed("result"));
        let running = Paragraph::new(run_lines).block(boxed("running · o opens its terminal"));
        if narrow {
            // One column: what it did, the feed, what runs.
            let result_h = rows(&result, rest.width.saturating_sub(4)).saturating_add(2);
            let [pr_area, result_area, feed_area, run_area] = Layout::vertical([
                Constraint::Length(pr_h),
                Constraint::Length(result_h.min(rest.height / 3)),
                Constraint::Min(4),
                Constraint::Length(run_h),
            ])
            .areas(rest);
            if pr_h > 0 {
                frame.render_widget(pr_block, pr_area);
            }
            frame.render_widget(result_block, result_area);
            frame.render_widget(feed, feed_area);
            frame.render_widget(running, run_area);
            return;
        }
        let [main, run_area] =
            Layout::vertical([Constraint::Min(6), Constraint::Length(run_h)]).areas(rest);
        let [left, feed_area] =
            Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)])
                .areas(main);
        let [pr_area, result_area] =
            Layout::vertical([Constraint::Length(pr_h), Constraint::Min(3)]).areas(left);
        if pr_h > 0 {
            frame.render_widget(pr_block, pr_area);
        }
        frame.render_widget(result_block, result_area);
        frame.render_widget(feed, feed_area);
        frame.render_widget(running, run_area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_lose_their_set_up() {
        assert_eq!(
            plain_command("cd /w/i89; S=/tmp/s; FSTP_OPS=pay timeout 1600 cargo test -p x"),
            "FSTP_OPS=pay timeout 1600 cargo test -p x"
        );
        assert_eq!(
            plain_command("cd /w && source env.sh && make test"),
            "make test"
        );
        assert_eq!(plain_command("cd /w"), "cd /w");
        assert_eq!(plain_command(""), "");
    }

    #[test]
    fn lines_wrap_at_words() {
        assert_eq!(line_rows(&Line::from("aaa bbb ccc"), 7), 2);
        assert_eq!(line_rows(&Line::from(""), 7), 1);
        assert_eq!(line_rows(&Line::from("abcdefghij"), 4), 3);
        assert_eq!(line_rows(&Line::from("aaa bbb"), 0), 6);
    }

    #[test]
    fn clip_folds_and_cuts() {
        assert_eq!(clip("a  b\n c", 10), "a b c");
        assert_eq!(clip("abcdef ghij", 8), "abcdef…");
        assert_eq!(clip("", 5), "");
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
        // A ping's milliseconds.
        assert_eq!(
            since("2026-12-17T10:00:00.900Z", "2026-12-17T10:00:40Z"),
            "40s"
        );
        assert_eq!(since("garbage", "2026-12-17T10:00:00Z"), "?");
        assert_eq!(since("2026-12-17T11:00:00Z", "2026-12-17T10:00:00Z"), "?");
    }

    #[test]
    fn stages_follow_the_cooks_life() {
        let done = TaskState::Done;
        assert_eq!(stage(&TaskState::Working, "", 0, None), Stage::Cooking);
        assert_eq!(stage(&TaskState::Working, "revise", 2, None), Stage::Fixing);
        assert_eq!(
            stage(&TaskState::Working, "revise (2)", 0, None),
            Stage::Fixing
        );
        assert_eq!(
            stage(&TaskState::Working, "working", 0, None),
            Stage::Inspecting
        );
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
        assert_eq!(Stage::Fixing.label(0, None), "fixing");
        assert_eq!(Stage::InReview.label(0, Some(113)), "PR #113");
        assert_eq!(Stage::InReview.label(0, None), "in review");
    }
}
