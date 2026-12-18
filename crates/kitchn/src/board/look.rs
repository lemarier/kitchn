//! What both redesign directions share: one accent and the state colours,
//! the lanes that sort tasks by what the owner must do, compact ages,
//! cut titles, the key bar, and the rich task detail.
//!
//! Colours are the terminal's own named ones, so they follow its dark or
//! light palette; nothing is drawn in fixed RGB.

use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};

use super::demo::Extra;
use super::{TaskRow, Waiting};
use crate::board_detail::Stage;
use crate::board_questions::QuestionRow;

/// The one accent: selection, the current section, keys.
pub(super) const ACCENT: Color = Color::Cyan;
/// Waiting on the owner.
pub(super) const ASK: Color = Color::Magenta;
/// Broke.
pub(super) const BAD: Color = Color::Red;
/// At work.
pub(super) const BUSY: Color = Color::Blue;
/// Finished well.
pub(super) const GOOD: Color = Color::Green;

/// Quiet text: dimmed in whatever colour the terminal uses for text.
pub(super) fn quiet() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

/// Where a task stands for the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Lane {
    /// Nothing moves until the owner acts.
    NeedsYou,
    /// An agent or kitchn's loop has it.
    Working,
    /// Ended, or with people outside kitchn (a pull request in review).
    Settled,
}

impl Lane {
    pub(super) const ALL: [Self; 3] = [Self::NeedsYou, Self::Working, Self::Settled];

    pub(super) const fn title(self) -> &'static str {
        match self {
            Self::NeedsYou => "NEEDS YOU",
            Self::Working => "WORKING",
            Self::Settled => "SETTLED",
        }
    }
}

/// Which lanes a filter shows (the `f` key cycles them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Show {
    /// What needs the owner and what works: the default.
    Active,
    /// Only what needs the owner.
    NeedsYou,
    /// Every lane, the settled one open.
    Everything,
}

impl Show {
    pub(super) fn keeps(self, lane: Lane) -> bool {
        match self {
            Self::Active => lane != Lane::Settled,
            Self::NeedsYou => lane == Lane::NeedsYou,
            Self::Everything => true,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::NeedsYou => "needs you",
            Self::Everything => "everything",
        }
    }

    pub(super) const fn next(self) -> Self {
        match self {
            Self::Active => Self::NeedsYou,
            Self::NeedsYou => Self::Everything,
            Self::Everything => Self::Active,
        }
    }
}

/// A task's lane, its glyph and colour, and what it waits on in a few words.
pub(super) struct Place {
    pub(super) lane: Lane,
    pub(super) glyph: &'static str,
    pub(super) color: Color,
    pub(super) why: String,
}

/// Where `r` stands. Needs you counts only what the owner must act on: a
/// failed task, one blocked on a permission or trust prompt, a sound cook
/// whose push or pull request waits on a yes. A cook's question goes to its
/// sous-chef first, and a finished cook not yet inspected is kitchn's to
/// move on: both stay in Working.
pub(super) fn place(r: &TaskRow) -> Place {
    let it = |lane, glyph, color, why: String| Place {
        lane,
        glyph,
        color,
        why,
    };
    match (&r.state, r.step) {
        (kitchn_core::TaskState::Failed, _) => it(
            Lane::NeedsYou,
            "✗",
            BAD,
            "failed: restart or close it".into(),
        ),
        (kitchn_core::TaskState::Blocked(k), _) if k != "question" => it(
            Lane::NeedsYou,
            "!",
            ASK,
            format!("blocked on {k}: answer in its tab"),
        ),
        (kitchn_core::TaskState::Blocked(_), _) => {
            it(Lane::Working, "?", ASK, "asked its sous-chef".into())
        }
        (_, Some(Stage::Ready)) => it(
            Lane::NeedsYou,
            "↑",
            GOOD,
            match r.waiting {
                Some(Waiting::Push(n)) => {
                    format!("sound: push {n} commit{}, open its PR", plural(n))
                }
                Some(Waiting::Pr) | None => "sound: open its PR".into(),
            },
        ),
        (_, Some(Stage::InReview)) => it(Lane::Settled, "◎", GOOD, r.stage.clone()),
        (kitchn_core::TaskState::Starting, _) => it(Lane::Working, "◌", BUSY, "starting".into()),
        (kitchn_core::TaskState::Done, Some(Stage::ToInspect)) => {
            it(Lane::Working, "●", BUSY, "done: inspection next".into())
        }
        (kitchn_core::TaskState::Done, Some(Stage::Revise)) => {
            it(Lane::Working, "●", BUSY, "revise: fix round next".into())
        }
        (kitchn_core::TaskState::Done, _) => it(Lane::Settled, "✓", GOOD, "done".into()),
        (kitchn_core::TaskState::Working, _) => it(Lane::Working, "●", BUSY, r.stage.clone()),
    }
}

pub(super) const fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// A task's short reference: `#41`, `PR #118`; none for a written task or
/// a plan.
pub(super) fn reference(r: &TaskRow) -> Option<String> {
    let n = r
        .what
        .rsplit('#')
        .next()
        .filter(|n| *n != "?" && r.what.contains('#'))?;
    Some(if r.is_cook {
        format!("#{n}")
    } else {
        r.what.clone()
    })
}

/// A task's title: its branch as words, else what it does. Never `cook #?`.
pub(super) fn title(r: &TaskRow) -> String {
    if !r.title.is_empty() {
        return r.title.clone();
    }
    match (r.is_cook, r.what.as_str()) {
        (false, w) if w.starts_with("PR #") => "review".into(),
        _ if !r.detail.is_empty() => r.detail.clone(),
        _ => r.id.clone(),
    }
}

/// How long ago `at` was, compact: `40s`, `4m`, `2h`, `3d`; empty when
/// unreadable.
pub(super) fn age(at: &str, now: &str) -> String {
    let (Some(a), Some(b)) = (
        crate::util::unix_from_utc(at),
        crate::util::unix_from_utc(now),
    ) else {
        return String::new();
    };
    match b.saturating_sub(a) {
        s if s < 60 => format!("{s}s"),
        s if s < 3_600 => format!("{}m", s / 60),
        s if s < 2 * 86_400 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

/// The width of `text` on screen.
pub(super) fn width(text: &str) -> usize {
    Span::raw(text).width()
}

/// `text` in at most `room` columns, cut with an ellipsis.
pub(super) fn cut(text: &str, room: usize) -> String {
    if width(text) <= room {
        return text.to_owned();
    }
    let mut out = String::new();
    for c in text.chars() {
        if width(&out) + width(c.encode_utf8(&mut [0; 4])) + 1 > room {
            break;
        }
        out.push(c);
    }
    if room > 0 {
        out.push('…');
    }
    out
}

/// `text` padded or cut to exactly `room` columns.
pub(super) fn fit(text: &str, room: usize) -> String {
    let t = cut(text, room);
    let pad = room.saturating_sub(width(&t));
    format!("{t}{}", " ".repeat(pad))
}

/// `left` and `right` on one line of `room` columns, `right` against the
/// edge; `left`'s last span is cut to make room.
pub(super) fn spread(
    mut left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    room: usize,
) -> Line<'static> {
    let right_w: usize = right.iter().map(Span::width).sum();
    let left_w: usize = left.iter().map(Span::width).sum();
    let gap = 2;
    if left_w + right_w + gap > room
        && let Some(last) = left.pop()
    {
        let others: usize = left.iter().map(Span::width).sum();
        let keep = room.saturating_sub(others + right_w + gap);
        left.push(Span::styled(cut(&last.content, keep), last.style));
    }
    let used: usize = left.iter().map(Span::width).sum();
    let pad = room.saturating_sub(used + right_w);
    left.push(Span::raw(" ".repeat(pad)));
    left.extend(right);
    Line::from(left)
}

/// One key and what it does, for the key bar.
pub(super) struct Key(pub &'static str, pub &'static str);

/// The key bar: only the keys that work on what is focused, each key in
/// the accent, dropped from the end when they do not fit.
pub(super) fn key_bar(keys: &[Key], room: usize) -> Line<'static> {
    let mut spans = Vec::new();
    let mut used = 0;
    for Key(k, what) in keys {
        let w = width(k) + width(what) + 3;
        if used + w > room {
            break;
        }
        spans.push(Span::from(*k).fg(ACCENT).bold());
        spans.push(Span::styled(format!(" {what}   "), quiet()));
        used += w;
    }
    Line::from(spans)
}

/// The status line: what the last action did, or nothing.
pub(super) fn status_line(message: Option<&str>) -> Line<'static> {
    message.map_or_else(Line::default, |m| {
        Line::from(vec![Span::from("✓ ").fg(GOOD), Span::from(m.to_owned())])
    })
}

/// A section heading: `NEEDS YOU  3`, in `color`.
pub(super) fn heading(text: &str, n: usize, color: Color) -> Line<'static> {
    Line::from(vec![
        Span::from(text.to_owned()).fg(color).bold(),
        Span::styled(format!("  {n}"), quiet()),
    ])
}

/// The pipeline of a cook: done steps solid, the current one named.
pub(super) fn pipeline(step: Stage, label: &str) -> Line<'static> {
    const STEPS: [(&str, &[Stage]); 5] = [
        ("cook", &[Stage::Cooking, Stage::Question, Stage::Failed]),
        ("inspect", &[Stage::ToInspect, Stage::Inspecting]),
        ("fix", &[Stage::Revise, Stage::Fixing]),
        ("ready", &[Stage::Ready]),
        ("PR", &[Stage::InReview]),
    ];
    let at = STEPS
        .iter()
        .position(|(_, s)| s.contains(&step))
        .unwrap_or(0);
    let mut spans = Vec::new();
    for (i, (name, _)) in STEPS.iter().enumerate() {
        if i > 0 {
            let line = if i <= at { " ━━ " } else { " ── " };
            spans.push(Span::styled(line, quiet()));
        }
        spans.push(match i.cmp(&at) {
            std::cmp::Ordering::Equal => Span::from(format!("◉ {label}")).fg(step.color()).bold(),
            std::cmp::Ordering::Less => Span::from(format!("✓ {name}")).fg(GOOD),
            std::cmp::Ordering::Greater => Span::styled(format!("○ {name}"), quiet()),
        });
    }
    Line::from(spans)
}

/// Progress through the pipeline as five dots, for compact cards.
pub(super) fn dots(step: Stage) -> Span<'static> {
    let at = match step {
        Stage::Cooking | Stage::Question | Stage::Failed => 0,
        Stage::ToInspect | Stage::Inspecting => 1,
        Stage::Revise | Stage::Fixing => 2,
        Stage::Ready => 3,
        Stage::InReview => 4,
    };
    let text: String = (0..5).map(|i| if i <= at { '●' } else { '○' }).collect();
    Span::from(text).fg(step.color())
}

/// The labelled rows of the rich detail.
fn row(label: &str, value: Vec<Span<'static>>) -> Line<'static> {
    let mut spans = vec![Span::styled(format!("{label:<10}"), quiet())];
    spans.extend(value);
    Line::from(spans)
}

/// Everything known about `r`, most useful first: where it stands, its
/// latest word and next step, what waits on the owner, its result, its
/// branch and commits, its questions, its activity.
pub(super) fn detail(
    r: &TaskRow,
    extra: Option<&Extra>,
    questions: &[&QuestionRow],
    now: &str,
    room: usize,
) -> Vec<Line<'static>> {
    let p = place(r);
    let mut lines = Vec::new();
    let head = vec![
        Span::from(format!("{} ", p.glyph)).fg(p.color).bold(),
        Span::from(reference(r).map_or_else(String::new, |n| format!("{n}  "))).bold(),
        Span::from(title(r)).bold(),
    ];
    let last = r.heard.as_deref().map(|h| age(h, now)).unwrap_or_default();
    let right = vec![Span::styled(
        format!("{} · {} · heard {last} ago", r.repo, r.agent),
        quiet(),
    )];
    lines.push(spread(head, right, room));
    match r.step {
        Some(step) => lines.push(pipeline(step, &r.stage)),
        None => lines.push(Line::from(
            Span::from(r.stage.clone()).fg(r.stage_color).bold(),
        )),
    }
    lines.push(Line::default());
    if p.lane == Lane::NeedsYou {
        lines.push(row(
            "you",
            vec![Span::from(p.why.clone()).fg(p.color).bold()],
        ));
    }
    for q in questions.iter().filter(|q| q.answer.is_none()) {
        lines.push(row(
            "asked",
            vec![
                Span::from(format!("Q{} ", q.n)).fg(ASK).bold(),
                Span::from(cut(&q.text, room.saturating_sub(14))),
            ],
        ));
    }
    if let Some((at, text, next)) = &r.ping {
        lines.push(row(
            "said",
            vec![
                Span::from(cut(text, room.saturating_sub(16))),
                Span::styled(format!("  {}", age(at, now)), quiet()),
            ],
        ));
        if let Some(next) = next {
            lines.push(row("next", vec![Span::from(next.clone()).fg(ACCENT)]));
        }
    }
    for (i, (minutes, what)) in extra
        .map(|e| e.running.as_slice())
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        lines.push(row(
            if i == 0 { "running" } else { "" },
            vec![
                Span::from(cut(what, room.saturating_sub(16))),
                Span::styled(format!("  {minutes}m"), quiet()),
            ],
        ));
    }
    lines.extend(result_lines(r, extra, room));
    lines.extend(history_lines(r, extra, questions, now, room));
    lines
}

/// Report, inspection, pull request, branch and commits.
fn result_lines(r: &TaskRow, extra: Option<&Extra>, room: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    match extra.and_then(|e| e.report.as_ref()) {
        Some(rep) => {
            let mut v = vec![
                Span::from(rep.outcome.clone().unwrap_or_default())
                    .fg(GOOD)
                    .bold(),
            ];
            if let Some(h) = &rep.head {
                v.push(Span::styled(format!(" at {h}"), quiet()));
            }
            v.push(Span::styled(format!(" · {} lines", rep.lines), quiet()));
            lines.push(row("report", v));
            for g in &rep.gist {
                lines.push(row("", vec![Span::from(cut(g, room.saturating_sub(10)))]));
            }
        }
        None if r.is_cook => lines.push(row(
            "report",
            vec![Span::styled("not written yet", quiet())],
        )),
        None => {
            if let Some(o) = &r.outcome {
                lines.push(row("result", vec![Span::from(o.clone())]));
            }
        }
    }
    if !r.inspection.is_empty() {
        let color = if r.inspection.starts_with("sound") {
            GOOD
        } else {
            ASK
        };
        lines.push(row(
            "inspected",
            vec![Span::from(r.inspection.clone()).fg(color)],
        ));
    }
    if let Some(pr) = extra.and_then(|e| e.pr.as_ref()) {
        let review = pr.review.to_lowercase().replace('_', " ");
        let mut v = vec![
            Span::from(format!("#{} ", pr.number)).bold(),
            Span::from(format!("{} · {review}", pr.state.to_lowercase())),
            Span::from(format!("  {} ✓", pr.passed)).fg(GOOD),
        ];
        if pr.running > 0 {
            v.push(Span::from(format!(" {} running", pr.running)).fg(BUSY));
        }
        if !pr.failed.is_empty() {
            v.push(Span::from(format!(" {} ✗", pr.failed.len())).fg(BAD));
        }
        lines.push(row("PR", v));
    }
    if let Some(b) = &r.branch {
        let mut v = vec![Span::from(cut(b, room.saturating_sub(34)))];
        if let Some((add, del, files)) = extra.and_then(|e| e.diff) {
            v.push(Span::styled(
                format!("  +{add} −{del} in {files} files"),
                quiet(),
            ));
        }
        lines.push(row("branch", v));
    }
    match r.waiting {
        Some(Waiting::Push(n)) => lines.push(row(
            "",
            vec![Span::from(format!("{n} commit{} not on GitHub yet", plural(n))).fg(ASK)],
        )),
        Some(Waiting::Pr) => lines.push(row("", vec![Span::from("no pull request yet").fg(ASK)])),
        None => {}
    }
    for (i, (hash, subject)) in extra
        .map(|e| e.commits.as_slice())
        .unwrap_or_default()
        .iter()
        .enumerate()
        .take(4)
    {
        lines.push(row(
            if i == 0 { "commits" } else { "" },
            vec![
                Span::styled(format!("{hash} "), quiet()),
                Span::from(cut(subject, room.saturating_sub(19))),
            ],
        ));
    }
    lines
}

/// Answered questions, then the activity feed, newest first.
fn history_lines(
    r: &TaskRow,
    extra: Option<&Extra>,
    questions: &[&QuestionRow],
    now: &str,
    room: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for q in questions.iter().filter(|q| q.answer.is_some()) {
        let answer = q
            .answer
            .as_ref()
            .map(|a| a.text.clone())
            .unwrap_or_default();
        lines.push(row(
            "answered",
            vec![
                Span::styled(format!("Q{} ", q.n), quiet()),
                Span::styled(
                    cut(&q.text, room.saturating_sub(16 + width(&answer))),
                    quiet(),
                ),
                Span::from(format!(" → {answer}")).fg(GOOD),
            ],
        ));
    }
    let feed = extra.map(|e| e.feed.as_slice()).unwrap_or_default();
    if !feed.is_empty() {
        lines.push(Line::default());
    }
    for (i, a) in feed.iter().rev().enumerate().take(6) {
        let (icon, color) = match a.kind {
            kitchn_core::ActivityKind::Ping => ("●", GOOD),
            kitchn_core::ActivityKind::Question => ("?", ASK),
            kitchn_core::ActivityKind::Guard => ("!", BAD),
            kitchn_core::ActivityKind::Screen => ("›", BUSY),
            // Events, and any kind added later.
            _ => ("◆", ACCENT),
        };
        lines.push(row(
            if i == 0 { "activity" } else { "" },
            vec![
                Span::styled(format!("{:>4} ", age(&a.at, now)), quiet()),
                Span::from(format!("{icon} ")).fg(color),
                Span::from(cut(
                    crate::board_detail::without_tag(&a.text),
                    room.saturating_sub(17),
                )),
            ],
        ));
    }
    if feed.is_empty() && r.ping.is_none() {
        lines.push(row(
            "activity",
            vec![Span::styled("nothing heard yet", quiet())],
        ));
    }
    lines
}

/// A question's text, wrapped to `room` columns.
pub(super) fn wrapped(text: &str, room: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && width(&line) + 1 + width(word) > room {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

/// A question in full: who asks and when, the text, what a yes sends, the
/// options with the recommended one marked.
pub(super) fn question(q: &QuestionRow, now: &str, room: usize) -> Vec<Line<'static>> {
    let mut lines = vec![spread(
        vec![
            Span::from(format!("Q{}  ", q.n)).fg(ASK).bold(),
            Span::from(q.who.clone()).bold(),
        ],
        vec![Span::styled(
            format!("asked {} ago", age(&q.asked_at, now)),
            quiet(),
        )],
        room,
    )];
    lines.push(Line::default());
    lines.extend(wrapped(&q.text, room).into_iter().map(Line::from));
    if let Some(a) = &q.answer {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::from("answered ").fg(GOOD).bold(),
            Span::from(a.text.clone()),
            Span::styled(format!("  {} · {} ago", a.by, age(&a.at, now)), quiet()),
        ]));
        return lines;
    }
    if let Some(p) = &q.push {
        lines.push(Line::default());
        lines.extend(push_lines(p, room));
    }
    lines.push(Line::default());
    for (i, o) in q.options.iter().enumerate() {
        let (text, star) = o
            .strip_prefix("★ ")
            .map_or((o.as_str(), false), |t| (t, true));
        let mut spans = vec![
            Span::from(format!("  {} ", i + 1)).fg(ACCENT).bold(),
            Span::from(text.to_owned()),
        ];
        if star {
            spans.push(Span::styled("  recommended", quiet()));
        }
        lines.push(Line::from(spans));
    }
    lines.push(Line::from(vec![
        Span::from(format!("  {} ", q.options.len() + 1))
            .fg(ACCENT)
            .bold(),
        Span::styled("type your own answer", quiet()),
    ]));
    lines
}

/// Where a branch stands with its remote, as a push decision needs it.
pub(super) fn upstream(p: &crate::push::PushPreview) -> String {
    let n = p.commits.len();
    match p.upstream {
        crate::push::Upstream::Pushed => format!("{n} commit{} ahead of its remote", plural(n)),
        crate::push::Upstream::NeverPushed => "never pushed".into(),
        crate::push::Upstream::NoRemote => "no remote to push to".into(),
    }
}

/// What a yes to a push sends: the branch and where it stands, the
/// commits (those not in feat: / fix: form marked), the files.
fn push_lines(p: &crate::push::PushPreview, room: usize) -> Vec<Line<'static>> {
    let (add, del): (u64, u64) = p.files.iter().fold((0, 0), |(a, d), f| (a + f.1, d + f.2));
    let target =
        p.pr.map_or_else(|| p.branch.clone(), |n| format!("{} → PR #{n}", p.branch));
    let mut lines = vec![
        Line::from(Span::from("a yes sends").fg(ACCENT).bold()),
        Line::from(Span::from(cut(&target, room))),
        Line::from(vec![
            Span::from(upstream(p)).fg(ASK),
            Span::styled(
                format!(
                    " · {} commit{} · {} files · +{add} −{del}",
                    p.commits.len(),
                    plural(p.commits.len()),
                    p.files.len()
                ),
                quiet(),
            ),
        ]),
    ];
    let bad = p
        .commits
        .iter()
        .filter(|(_, subject)| !crate::push::conventional(subject))
        .count();
    if bad > 0 {
        lines.push(Line::from(
            Span::from(format!(
                "✗ {bad} not in feat: / fix: form: have the cook reword before pushing"
            ))
            .fg(BAD),
        ));
    }
    for (hash, subject) in &p.commits {
        let mark = if crate::push::conventional(subject) {
            Span::raw("  ")
        } else {
            Span::from("✗ ").fg(BAD)
        };
        lines.push(Line::from(vec![
            mark,
            Span::styled(format!("{hash} "), quiet()),
            Span::from(cut(subject, room.saturating_sub(11))),
        ]));
    }
    for (path, add, del) in &p.files {
        lines.push(Line::from(vec![
            Span::from(format!("  {:>5}", format!("+{add}"))).fg(GOOD),
            Span::from(format!(" {:>4} ", format!("−{del}"))).fg(BAD),
            Span::from(cut(path, room.saturating_sub(14))),
        ]));
    }
    lines
}

/// The marker of a selected row, or its blank.
pub(super) fn marker(on: bool) -> Span<'static> {
    if on {
        Span::from("▌").fg(ACCENT)
    } else {
        Span::raw(" ")
    }
}

/// The Issues section: ready to cook first, then what waits and why.
pub(super) fn issue_lines(
    rows: &[crate::board_issues::IssueRow],
    errors: &[String],
    selected: usize,
    room: usize,
    why: bool,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for e in errors {
        lines.push(Line::from(Span::from(cut(e, room)).fg(BAD)));
    }
    for (ready, name, color) in [(true, "READY TO COOK", GOOD), (false, "WAITING", ASK)] {
        let group: Vec<(usize, &crate::board_issues::IssueRow)> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.ready == ready)
            .collect();
        if group.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.push(heading(name, group.len(), color));
        for (i, r) in group {
            let on = i == selected;
            let number = match &r.repo {
                Some(repo) => format!("{repo} #{}", r.number),
                None => format!("#{}", r.number),
            };
            let why = if !why || (r.ready && r.why == "ready") {
                String::new()
            } else {
                r.why.clone()
            };
            let title = Span::from(r.title.clone());
            lines.push(spread(
                vec![
                    marker(on),
                    Span::from(format!("{number:>5}  ")).fg(if on { ACCENT } else { Color::Reset }),
                    if on { title.bold() } else { title },
                ],
                vec![Span::styled(why, quiet())],
                room,
            ));
        }
    }
    if rows.is_empty() && errors.is_empty() {
        lines.push(Line::from("No open issues."));
        lines.push(Line::from(vec![
            Span::from("n").fg(ACCENT).bold(),
            Span::styled(" cooks a task written here instead", quiet()),
        ]));
    }
    lines
}

/// What the Memory section can select, in its order: the proposals, then
/// the files that hold facts. A file's facts show under it, not apart.
pub(super) fn memory_picks(rows: &[crate::board_memory::Row]) -> Vec<&crate::board_memory::Row> {
    use crate::board_memory::Row;
    let has_facts = |file: &kitchn_core::MemoryFile| {
        rows.iter()
            .any(|e| matches!(e, Row::Entry { file: f, .. } if f == file))
    };
    rows.iter()
        .filter(|r| matches!(r, Row::Proposal(_)))
        .chain(
            rows.iter()
                .filter(|r| matches!(r, Row::File { file, .. } if has_facts(file))),
        )
        .collect()
}

/// The Memory section: proposals to review first, then each file with its
/// facts, the empty files on one line; the `selected` pick marked and
/// returned.
pub(super) fn memory_lines<'r>(
    rows: &'r [crate::board_memory::Row],
    selected: usize,
    cap: u64,
    now: &str,
    room: usize,
) -> (Vec<Line<'static>>, Option<&'r crate::board_memory::Row>) {
    use crate::board_memory::Row;
    let picks = memory_picks(rows);
    let chosen = picks.get(selected).copied();
    let on = |r: &Row| chosen.is_some_and(|c| std::ptr::eq(c, r));
    let mut proposals = Vec::new();
    let mut facts = Vec::new();
    let mut empty = Vec::new();
    let mut count = 0;
    for r in rows {
        match r {
            Row::Proposal(p) => proposals.push(proposal_line(p, on(r), now, room)),
            Row::Proposals(_) => {}
            Row::File { file, bytes, over } => {
                let n = rows
                    .iter()
                    .filter(|e| matches!(e, Row::Entry { file: f, .. } if f == file))
                    .count();
                if n == 0 {
                    empty.push(file.file_name());
                    continue;
                }
                count += n;
                let size = Span::styled(
                    format!("{bytes:>5} / {cap} B"),
                    if *over {
                        Style::new().fg(BAD).bold()
                    } else {
                        quiet()
                    },
                );
                facts.push(spread(
                    vec![
                        marker(on(r)),
                        Span::from(format!("{:<12}", file.file_name())).bold(),
                        Span::styled(format!("{n} fact{}", plural(n)), quiet()),
                    ],
                    vec![size],
                    room,
                ));
            }
            Row::Entry { line, .. } => facts.push(fact_line(line, false, room)),
        }
    }
    let mut lines = Vec::new();
    if !proposals.is_empty() {
        lines.push(heading("TO REVIEW", proposals.len(), ASK));
        lines.extend(proposals);
        lines.push(Line::default());
    }
    lines.push(heading("FACTS", count, ACCENT));
    lines.extend(facts);
    if !empty.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("  empty: {}", empty.join(" · ")),
            quiet(),
        )));
    }
    (lines, chosen)
}

/// A proposed fact: the file it would go in, the fact, who and when.
fn proposal_line(p: &kitchn_core::Proposal, on: bool, now: &str, room: usize) -> Line<'static> {
    spread(
        vec![
            marker(on),
            Span::from(format!("{:<12}", p.role.file_name())).fg(ACCENT),
            Span::from(p.text.as_str().to_owned()),
        ],
        vec![Span::styled(
            format!("{}  {:>3}", p.task, age(&p.at, now)),
            quiet(),
        )],
        room,
    )
}

/// A memory entry, `- 2026-12-02 (owner): text`: the text first, its
/// date and source quiet against the edge.
pub(super) fn fact_line(line: &str, on: bool, room: usize) -> Line<'static> {
    let body = line.trim_start_matches("- ");
    let (source, text) = body.split_once("): ").unwrap_or(("", body));
    spread(
        vec![marker(on), Span::raw("  "), Span::from(text.to_owned())],
        vec![Span::styled(source.replace(" (", " · "), quiet())],
        room,
    )
}

/// The Setup section: who, the stations as a table that says where each
/// value comes from, the tools and accounts.
pub(super) fn setup_lines(
    demo: &super::demo::Demo,
    project: Option<&str>,
    room: usize,
) -> Vec<Line<'static>> {
    let global = &demo.config;
    let shown = project.map_or_else(|| global.clone(), |p| global.for_project(p));
    let field = |label: &str, value: String, from: &str| {
        spread(
            vec![
                Span::styled(format!("  {label:<16}"), quiet()),
                Span::from(value),
            ],
            vec![Span::styled(from.to_owned(), quiet())],
            room,
        )
    };
    let mut lines = vec![Line::from(Span::from("YOU").fg(ACCENT).bold())];
    lines.push(field(
        "GitHub account",
        shown
            .gh_user
            .clone()
            .unwrap_or_else(|| "gh's active account".into()),
        "global",
    ));
    lines.push(field(
        "Branch prefix",
        shown.branch_prefix.clone(),
        "global",
    ));
    lines.push(Line::default());
    lines.extend(station_lines(global, project, room));
    lines.push(Line::default());
    let missing = demo.tools.iter().filter(|t| !t.found && t.needed).count();
    lines.push(Line::from(vec![
        Span::from("TOOLS").fg(ACCENT).bold(),
        if missing == 0 {
            Span::from("  all found").fg(GOOD)
        } else {
            Span::from(format!("  {missing} missing")).fg(BAD)
        },
    ]));
    lines.push(Line::from(
        demo.tools
            .iter()
            .flat_map(|t| {
                [
                    Span::from(if t.found { "  ✓ " } else { "  ✗ " }).fg(if t.found {
                        GOOD
                    } else {
                        BAD
                    }),
                    Span::from(t.name),
                ]
            })
            .collect::<Vec<_>>(),
    ));
    lines.push(Line::default());
    lines.push(heading("GITHUB ACCOUNTS", demo.accounts.len(), ACCENT));
    for a in &demo.accounts {
        let chosen = shown.gh_user.as_deref() == Some(a.login.as_str());
        lines.push(Line::from(vec![
            Span::from(if chosen { "  ● " } else { "  ○ " }).fg(ACCENT),
            Span::from(a.login.clone()),
            Span::styled(
                if a.active {
                    "  gh's active account"
                } else {
                    ""
                },
                quiet(),
            ),
        ]));
    }
    lines
}

/// The stations as a table: post, agent, model, and where each comes from.
fn station_lines(
    global: &kitchn_core::Config,
    project: Option<&str>,
    room: usize,
) -> Vec<Line<'static>> {
    use kitchn_core::Post;
    let shown = project.map_or_else(|| global.clone(), |p| global.for_project(p));
    let own = project
        .and_then(|p| global.projects.get(p))
        .map(|p| p.stations.clone())
        .unwrap_or_default();
    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::from("STATIONS").fg(ACCENT).bold(),
        Span::styled(format!("{:>12}{:<10}{}", "", "agent", "model"), quiet()),
    ]));
    for post in Post::ALL {
        let (agent, model) = shown.station(post);
        let from = if own.get(post).agent.is_some() || own.get(post).model.is_some() {
            format!(
                "{} (global: {})",
                project.unwrap_or("project"),
                station_text(global.station(post), post)
            )
        } else if global.stations.get(post).agent.is_some()
            || global.stations.get(post).model.is_some()
        {
            "global".into()
        } else {
            "kitchn default".into()
        };
        let agent = agent
            .or(post.default_agent())
            .map_or_else(|| "the other one".to_owned(), |a| a.to_string());
        lines.push(spread(
            vec![
                Span::styled(format!("  {:<18}", post.label()), quiet()),
                Span::from(format!("{agent:<10}")),
                Span::from(model.unwrap_or_else(|| "—".into())),
            ],
            vec![Span::styled(from, quiet())],
            room,
        ));
    }
    lines.push(Line::from(Span::styled(
        "  — the agent's own default model; the inspector takes the agent that did not write it",
        quiet(),
    )));
    lines
}

/// A station as words: `claude sonnet`, `codex`, `claude (default)`.
fn station_text(
    (agent, model): (Option<kitchn_core::Agent>, Option<String>),
    post: kitchn_core::Post,
) -> String {
    let agent = agent
        .or(post.default_agent())
        .map_or_else(|| "the other one".into(), |a| a.to_string());
    match model {
        Some(m) => format!("{agent} {m}"),
        None => agent,
    }
}

/// The empty board: what to do next, with the key for it.
pub(super) fn empty_lines(ready: usize) -> Vec<Line<'static>> {
    vec![
        Line::from("Nothing needs you and nothing is cooking.").bold(),
        Line::default(),
        Line::from(vec![
            Span::from("n").fg(ACCENT).bold(),
            Span::styled("  cook an issue or a written task", quiet()),
        ]),
        Line::from(vec![
            Span::from("2").fg(ACCENT).bold(),
            Span::styled(format!("  Issues: {ready} ready to cook"), quiet()),
        ]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::TaskState;

    fn row(state: TaskState, step: Option<Stage>, waiting: Option<Waiting>) -> TaskRow {
        TaskRow {
            id: "acme-i1".into(),
            repo: "acme".into(),
            what: "cook #1".into(),
            agent: "claude".into(),
            state,
            inspection: String::new(),
            detail: String::new(),
            block: None,
            is_cook: true,
            stage: String::new(),
            stage_color: Color::Gray,
            step,
            title: "add a thing".into(),
            ping: None,
            heard: None,
            outcome: None,
            branch: None,
            waiting,
        }
    }

    #[test]
    fn needs_you_holds_only_what_the_owner_must_act_on() {
        let lane = |s, st, w| place(&row(s, st, w)).lane;
        assert_eq!(
            lane(TaskState::Failed, Some(Stage::Failed), None),
            Lane::NeedsYou
        );
        assert_eq!(
            lane(TaskState::Done, Some(Stage::Ready), Some(Waiting::Push(3))),
            Lane::NeedsYou
        );
        assert_eq!(
            lane(
                TaskState::Blocked("permission".into()),
                Some(Stage::Cooking),
                None
            ),
            Lane::NeedsYou
        );
        // Today's Needs you counts these; the owner has nothing to do yet.
        assert_eq!(
            lane(
                TaskState::Blocked("question".into()),
                Some(Stage::Question),
                None
            ),
            Lane::Working
        );
        assert_eq!(
            lane(TaskState::Done, Some(Stage::ToInspect), Some(Waiting::Pr)),
            Lane::Working
        );
        assert_eq!(
            lane(TaskState::Done, Some(Stage::InReview), None),
            Lane::Settled
        );
    }

    #[test]
    fn a_written_task_is_named_by_its_title_never_cook_hash_question_mark() {
        let mut r = row(TaskState::Working, Some(Stage::Cooking), None);
        r.what = "cook #?".into();
        assert_eq!(reference(&r), None);
        assert_eq!(title(&r), "add a thing");
        r.title = String::new();
        r.detail = String::new();
        assert_eq!(title(&r), "acme-i1");
        r.what = "cook #12".into();
        assert_eq!(reference(&r).as_deref(), Some("#12"));
    }

    #[test]
    fn ages_are_compact_and_blank_when_unreadable() {
        let now = "2026-12-18T15:00:00Z";
        assert_eq!(age("2026-12-18T14:59:20Z", now), "40s");
        assert_eq!(age("2026-12-18T14:56:00Z", now), "4m");
        assert_eq!(age("2026-12-18T12:00:00Z", now), "3h");
        assert_eq!(age("2026-12-14T15:00:00Z", now), "4d");
        assert_eq!(age("later", now), "");
    }

    #[test]
    fn titles_are_cut_with_an_ellipsis_and_padded_to_fit() {
        assert_eq!(cut("export invoices as csv", 10), "export in…");
        assert_eq!(cut("short", 10), "short");
        assert_eq!(cut("anything", 0), "");
        assert_eq!(fit("ab", 4), "ab  ");
        let line = spread(
            vec![Span::raw("left side that is long")],
            vec![Span::raw("4m")],
            12,
        );
        assert_eq!(line.to_string(), "left si…  4m");
    }

    #[test]
    fn the_key_bar_drops_keys_that_do_not_fit() {
        let keys = [Key("⏎", "open"), Key("o", "its terminal")];
        assert_eq!(
            key_bar(&keys, 80).to_string().trim_end(),
            "⏎ open   o its terminal"
        );
        assert_eq!(key_bar(&keys, 10).to_string().trim_end(), "⏎ open");
        assert_eq!(key_bar(&keys, 2).to_string(), "");
    }
}
