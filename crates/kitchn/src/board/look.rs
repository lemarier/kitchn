//! The board's look: one accent and the state colours, the lanes that sort
//! tasks by what the owner must do, compact ages, titles cut with an
//! ellipsis, and the two panes (a list beside a detail, or above it on a
//! narrow terminal).
//!
//! Colours are the terminal's own named ones, so they follow its dark or
//! light palette; nothing is drawn in fixed RGB, and quiet text is dimmed
//! rather than grey.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders};

use super::{TaskRow, Waiting};
use crate::board_detail::Stage;

pub(crate) use crate::palette::{ACCENT, ASK, BAD, BUSY, GOOD, WARN};

/// Below this many columns the detail goes under the list.
pub(crate) const NARROW: u16 = 100;

/// Below this many columns the board is on a phone: every key shows on
/// the key bar, on as many rows as it takes.
pub(crate) const PHONE: u16 = 60;

pub(crate) use crate::palette::quiet;

pub(crate) use crate::lane::Lane;

// How the board draws a lane.
impl Lane {
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::NeedsYou => "NEEDS YOU",
            Self::Working => "WORKING",
            Self::Waiting => "WAITING",
            Self::Settled => "SETTLED",
            Self::Parked => "PARKED",
            Self::Paused => "PAUSED",
        }
    }

    pub(crate) const fn color(self) -> Color {
        match self {
            Self::NeedsYou => ASK,
            Self::Working => BUSY,
            Self::Settled => GOOD,
            Self::Waiting | Self::Parked | Self::Paused => WARN,
        }
    }
}

/// Which lanes the list shows (the `f` key cycles them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Show {
    /// What needs the owner and what works: the default.
    Active,
    /// Only what needs the owner.
    NeedsYou,
    /// Every lane, the settled one open.
    Everything,
}

impl Show {
    pub(crate) const fn keeps(self, lane: Lane) -> bool {
        match self {
            Self::Active => !lane.hidden(),
            Self::NeedsYou => matches!(lane, Lane::NeedsYou),
            Self::Everything => true,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Active => "needs you and working",
            Self::NeedsYou => "needs you",
            Self::Everything => "everything",
        }
    }

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Active => Self::NeedsYou,
            Self::NeedsYou => Self::Everything,
            Self::Everything => Self::Active,
        }
    }
}

/// A task's lane, its glyph and colour, and what it waits on in a few words.
pub(crate) struct Place {
    pub(crate) lane: Lane,
    pub(crate) glyph: &'static str,
    pub(crate) color: Color,
    pub(crate) why: String,
}

/// A task set aside or not read yet: placed before its state is.
fn aside_or_unread(r: &TaskRow) -> Option<(&'static str, ratatui::style::Color, String)> {
    use kitchn_core::TaskState;
    match r.aside {
        Some(crate::lane::Aside::Parked) => {
            return Some(("‖", WARN, "parked: kitchn unpark brings it back".into()));
        }
        Some(crate::lane::Aside::Paused) => {
            return Some((
                "‖",
                WARN,
                r.paused
                    .clone()
                    .unwrap_or_else(|| "paused: kitchn resume brings it back".into()),
            ));
        }
        Some(crate::lane::Aside::Superseded) if r.state == TaskState::Failed => {
            return Some(("✓", GOOD, "failed; a later round replaced it".into()));
        }
        Some(crate::lane::Aside::Closed) if r.state == TaskState::Failed => {
            return Some(("✓", GOOD, "failed; closed by you".into()));
        }
        Some(crate::lane::Aside::Superseded | crate::lane::Aside::Closed) | None => {}
    }
    // Placed by the state last settled until Rex answers.
    match r.read {
        super::StateRead::Read => None,
        super::StateRead::Reading => Some(("…", crate::palette::TEXT, "reading its state…".into())),
        super::StateRead::NoAnswer => Some((
            "…",
            WARN,
            "Rex has not answered: shown as last settled".into(),
        )),
    }
}

/// A finished task whose branch was found ready to go on, whatever its last
/// inspection said; the owner's part, if any, comes with a sound one.
fn ready_place(r: &TaskRow, lane: Lane) -> Option<(&'static str, Color, String)> {
    let ready = r.ready?;
    match lane {
        Lane::Waiting => Some(("↑", GOOD, ready.to_string())),
        // Sound, and it lands: no pull request is asked for.
        Lane::NeedsYou
            if ready == crate::ready::ReadyFor::Landing
                && r.step == Some(Stage::Ready)
                && r.waiting != Some(Waiting::Unreadable) =>
        {
            Some(("↑", GOOD, format!("sound: {ready}")))
        }
        Lane::NeedsYou | Lane::Working | Lane::Settled | Lane::Parked | Lane::Paused => None,
    }
}

/// The glyph and colour of a planner whose turn ended.
pub(super) const fn stand_mark(stand: &crate::planner::Stand) -> (&'static str, Color) {
    match stand {
        crate::planner::Stand::Working => ("●", BUSY),
        crate::planner::Stand::Waiting(_) => ("○", WARN),
    }
}

/// Where `r` stands: its lane from [`crate::lane::lane`], the one rule
/// `status` groups by too, then its glyph and what it waits on.
pub(crate) fn place(r: &TaskRow) -> Place {
    use kitchn_core::TaskState;
    let lane = crate::lane::placed(
        r.aside,
        &r.state,
        r.settled,
        r.step,
        r.waiting,
        r.stand.as_ref(),
    );
    let it = |glyph, color, why: String| Place {
        lane,
        glyph,
        color,
        why,
    };
    if let Some((glyph, color, why)) = aside_or_unread(r) {
        return it(glyph, color, why);
    }
    if let Some((glyph, color, why)) = ready_place(r, lane) {
        return it(glyph, color, why);
    }
    if let Some(stand) = &r.stand {
        let (glyph, color) = stand_mark(stand);
        return it(glyph, color, stand.to_string());
    }
    match (&r.state, r.step, r.waiting) {
        (TaskState::Failed, _, _) if r.cause.is_some() => it(
            "✗",
            BAD,
            "failed: answer its question, or recover, park or close it".into(),
        ),
        (TaskState::Failed, _, _) => it(
            "✗",
            BAD,
            "failed: look at its terminal, then cook it again or close it".into(),
        ),
        (TaskState::Blocked(k), _, _) if k == kitchn_core::START => it(
            "◇",
            ASK,
            format!(
                "adopted, not started: kitchn adopt {} --start",
                r.pr.map_or_else(|| "?".into(), |n| n.to_string())
            ),
        ),
        (TaskState::Blocked(k), _, _) if k != "question" => {
            it("!", ASK, format!("blocked on {k}: answer in its terminal"))
        }
        (TaskState::Blocked(_), _, _) => it("?", ASK, "asked its sous-chef".into()),
        (TaskState::Starting, _, _) => it("◌", BUSY, "starting".into()),
        (TaskState::Done, _, _) if r.settled => it("✓", GOOD, "done".into()),
        (TaskState::Done, Some(Stage::Inspecting), _) => {
            it("●", BUSY, "done: being inspected".into())
        }
        (TaskState::Done, _, Some(Waiting::Blocked)) => {
            it("○", WARN, "blocked: read its report".into())
        }
        (TaskState::Working, _, _) | (TaskState::Done, _, Some(Waiting::Job)) => {
            it("●", BUSY, r.stage.clone())
        }
        // Unknown is never settled: the owner looks at the branch.
        (TaskState::Done, Some(Stage::Ready | Stage::InReview), Some(Waiting::Unreadable)) => {
            it("!", BAD, "branch unreadable: look at its worktree".into())
        }
        (TaskState::Done, Some(Stage::Ready), Some(Waiting::Push(n))) => it(
            "↑",
            GOOD,
            format!("sound: push {n} commit{} and open its PR", plural(n)),
        ),
        (TaskState::Done, Some(Stage::Ready), Some(Waiting::Pr)) => {
            it("↑", GOOD, "sound: open its PR".into())
        }
        (TaskState::Done, Some(Stage::Ready), None) => it("✓", GOOD, "sound".into()),
        (
            TaskState::Done,
            Some(Stage::Cooking | Stage::Fixing | Stage::Question | Stage::Failed | Stage::Done)
            | None,
            Some(Waiting::Unreadable),
        ) => it(
            "!",
            BAD,
            "done; branch unreadable: look at its worktree".into(),
        ),
        // Commits made after its pull request opened wait on a push.
        (TaskState::Done, Some(Stage::InReview), Some(Waiting::Push(n))) => it(
            "↑",
            GOOD,
            format!("push {n} new commit{} to its PR", plural(n)),
        ),
        (TaskState::Done, Some(Stage::InReview), Some(Waiting::Pr) | None) => {
            it("◎", GOOD, r.stage.clone())
        }
        (TaskState::Done, Some(Stage::ToInspect), _) => {
            it("○", WARN, "done: inspection next".into())
        }
        (TaskState::Done, Some(Stage::Revise), _) => it("○", WARN, "revise: fix round next".into()),
        (
            TaskState::Done,
            Some(Stage::Cooking | Stage::Fixing | Stage::Question | Stage::Failed | Stage::Done)
            | None,
            Some(Waiting::Push(_) | Waiting::Pr) | None,
        ) => it("✓", GOOD, "done".into()),
    }
}

pub(crate) const fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// A task's short reference: `#41`, `PR #118`; none for a written task or
/// a plan.
pub(crate) fn reference(r: &TaskRow) -> Option<String> {
    let n = r
        .what
        .rsplit('#')
        .next()
        .filter(|n| *n != "?" && r.what.contains('#'))?;
    Some(if r.is_cook && !r.what.starts_with("cook PR #") {
        format!("#{n}")
    } else if r.is_cook {
        format!("PR #{n}")
    } else {
        r.what.clone()
    })
}

/// A task's title: its branch as words, else what it does. Never `cook #?`.
pub(crate) fn title(r: &TaskRow) -> String {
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
pub(crate) fn age(at: &str, now: &str) -> String {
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
pub(crate) fn width(text: &str) -> usize {
    Span::raw(text).width()
}

/// `text` in at most `room` columns, cut with an ellipsis.
pub(crate) fn cut(text: &str, room: usize) -> String {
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

/// The end of `text` in at most `room` columns, its start cut to `…`:
/// what is being typed, where the next key lands.
pub(crate) fn tail(text: &str, room: usize) -> String {
    if width(text) <= room {
        return text.to_owned();
    }
    let mut kept: Vec<char> = Vec::new();
    for c in text.chars().rev() {
        if width(&kept.iter().rev().collect::<String>()) + width(c.encode_utf8(&mut [0; 4])) + 1
            > room
        {
            break;
        }
        kept.push(c);
    }
    let mut out = String::new();
    if room > 0 {
        out.push('…');
    }
    out.extend(kept.iter().rev());
    out
}

/// `left` and `right` on one line of `room` columns, `right` against the
/// edge; `left`'s last span is cut to make room.
pub(crate) fn spread(
    mut left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    room: usize,
) -> Line<'static> {
    let right_w: usize = right.iter().map(Span::width).sum();
    let left_w: usize = left.iter().map(Span::width).sum();
    // Nothing on the right: no gap is kept for it.
    let gap = if right_w == 0 { 0 } else { 2 };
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

/// The pipeline of a cook: done steps solid, the current one named.
pub(crate) fn pipeline(step: Stage, label: &str) -> Line<'static> {
    // A settled cook's five steps are behind it: only it shows `done`.
    const STEPS: [(&str, &[Stage]); 6] = [
        ("cook", &[Stage::Cooking, Stage::Question, Stage::Failed]),
        ("inspect", &[Stage::ToInspect, Stage::Inspecting]),
        ("fix", &[Stage::Revise, Stage::Fixing]),
        ("ready", &[Stage::Ready]),
        ("PR", &[Stage::InReview]),
        ("done", &[Stage::Done]),
    ];
    let at = STEPS
        .iter()
        .position(|(_, s)| s.contains(&step))
        .unwrap_or(0);
    let shown = if step == Stage::Done { 6 } else { 5 };
    let mut spans = Vec::new();
    for (i, (name, _)) in STEPS.iter().enumerate().take(shown) {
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

/// `text` wrapped at words to `room` columns; a word wider than a row is
/// cut with an ellipsis.
pub(crate) fn wrapped(text: &str, room: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && width(&line) + 1 + width(word) > room {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&cut(word, room));
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

/// The marker of a selected row, or its blank.
pub(crate) fn marker(on: bool) -> Span<'static> {
    if on {
        Span::from("▌").fg(ACCENT)
    } else {
        Span::raw(" ")
    }
}

/// A list and the detail of its focused item: side by side, a thin rule
/// between them; on a narrow pane, the list above the detail.
pub(crate) struct Panes {
    pub(crate) list: Rect,
    pub(crate) detail: Rect,
    /// Where the rule between them goes.
    rule: Rect,
}

impl Panes {
    /// Draws the rule between the list and the detail.
    pub(crate) fn rule(&self, frame: &mut Frame) {
        let borders = if self.rule.width == 1 {
            Borders::LEFT
        } else {
            Borders::TOP
        };
        frame.render_widget(
            Block::default().borders(borders).border_style(quiet()),
            self.rule,
        );
    }
}

/// `area` split into a list and a detail. `wanted` is how many rows the
/// list would like on a narrow pane, where it takes at most half.
pub(crate) fn panes(area: Rect, wanted: usize) -> Panes {
    if area.width >= NARROW {
        let list_w = (area.width * 2 / 5).clamp(40, 64);
        let list = Rect {
            x: area.x.saturating_add(1),
            width: list_w.saturating_sub(2),
            ..area
        };
        let rule = Rect {
            x: area.x.saturating_add(list_w),
            width: 1,
            ..area
        };
        let detail = Rect {
            x: rule.x.saturating_add(2),
            width: area.width.saturating_sub(list_w + 3),
            ..area
        };
        return Panes { list, detail, rule };
    }
    let most = (area.height / 2).max(3);
    let list_h = u16::try_from(wanted).unwrap_or(u16::MAX).clamp(1, most);
    let list = Rect {
        x: area.x.saturating_add(1),
        width: area.width.saturating_sub(2),
        height: list_h.min(area.height),
        ..area
    };
    let rule = Rect {
        y: list.bottom(),
        height: 1.min(area.height.saturating_sub(list.height)),
        ..area
    };
    let detail = Rect {
        x: area.x.saturating_add(1),
        y: rule.bottom(),
        width: area.width.saturating_sub(2),
        height: area.height.saturating_sub(list.height + rule.height),
    };
    Panes { list, detail, rule }
}

/// `area` with `n` columns of margin on each side.
pub(crate) fn inset(area: Rect, n: u16) -> Rect {
    Rect {
        x: area.x.saturating_add(n),
        width: area.width.saturating_sub(n.saturating_mul(2)),
        ..area
    }
}

/// A section heading: `NEEDS YOU` in `color`, its count against `room`.
pub(crate) fn heading(text: &str, n: usize, color: Color, room: usize) -> Line<'static> {
    spread(
        vec![Span::from(text.to_owned()).fg(color).bold()],
        vec![Span::from(n.to_string()).fg(color)],
        room,
    )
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
            brief: None,
            ping: None,
            heard: None,
            outcome: None,
            branch: None,
            pr: None,
            waiting,
            ready: None,
            stand: None,
            settled: false,
            aside: None,
            cause: None,
            read: super::super::StateRead::Read,
            paused: None,
        }
    }

    #[test]
    fn a_settled_cooks_pipeline_ends_at_done() {
        let text = |l: Line<'_>| {
            l.spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        assert_eq!(
            text(pipeline(Stage::Done, "done")),
            "✓ cook ━━ ✓ inspect ━━ ✓ fix ━━ ✓ ready ━━ ✓ PR ━━ ◉ done"
        );
        assert_eq!(
            text(pipeline(Stage::Revise, "revise")),
            "✓ cook ━━ ✓ inspect ━━ ◉ revise ── ○ ready ── ○ PR"
        );
    }

    #[test]
    fn an_unreadable_branch_shows_where_the_owner_looks() {
        let mut lost = row(
            TaskState::Done,
            Some(Stage::InReview),
            Some(Waiting::Unreadable),
        );
        lost.stage = "PR #7".into();
        let at = place(&lost);
        assert_eq!(
            (at.lane, at.glyph, at.why.as_str()),
            (
                Lane::NeedsYou,
                "!",
                "branch unreadable: look at its worktree"
            )
        );
    }

    #[test]
    fn a_settled_record_shows_done_whatever_its_last_verdict() {
        let mut merged = row(TaskState::Done, Some(Stage::Revise), None);
        merged.settled = true;
        let at = place(&merged);
        assert_eq!(
            (at.lane, at.glyph, at.why.as_str()),
            (Lane::Settled, "✓", "done")
        );
        // Not settled, the same cook waits on its fix round.
        merged.settled = false;
        assert_eq!(place(&merged).lane, Lane::Waiting);
    }

    #[test]
    fn a_finished_cook_says_what_it_is_ready_for() {
        use crate::ready::ReadyFor;
        let said = |step, waiting, ready| {
            let mut r = row(TaskState::Done, Some(step), waiting);
            r.ready = ready;
            let at = place(&r);
            (at.lane, at.why)
        };
        let push = Some(Waiting::Push(2));
        let land = Some(ReadyFor::Landing);
        // Its findings fixed since the inspection, or never inspected.
        for step in [Stage::Revise, Stage::ToInspect] {
            assert_eq!(
                said(step, push, land),
                (Lane::Waiting, "ready to land".into())
            );
            assert_eq!(
                said(step, push, Some(ReadyFor::PullRequest)),
                (Lane::Waiting, "ready for its pull request".into())
            );
        }
        assert_eq!(
            said(Stage::Revise, push, None),
            (Lane::Waiting, "revise: fix round next".into())
        );
        assert_eq!(
            said(Stage::Ready, push, land),
            (Lane::NeedsYou, "sound: ready to land".into())
        );
        // Its own job runs: nobody is asked to push or inspect yet.
        for step in [
            Stage::Ready,
            Stage::Revise,
            Stage::ToInspect,
            Stage::InReview,
        ] {
            let mut r = row(TaskState::Done, Some(step), Some(Waiting::Job));
            r.stage = "waits for its job 3 (check)".into();
            let at = place(&r);
            assert_eq!(
                (at.lane, at.why.as_str()),
                (Lane::Working, "waits for its job 3 (check)")
            );
        }
        // Its report says it is blocked: sound or not, nothing is ready.
        for step in [Stage::Ready, Stage::ToInspect, Stage::InReview] {
            assert_eq!(
                said(step, Some(Waiting::Blocked), None),
                (Lane::Waiting, "blocked: read its report".into())
            );
        }
        // Being inspected, or unreadable: that comes first.
        assert_eq!(
            said(Stage::Inspecting, push, land),
            (Lane::Working, "done: being inspected".into())
        );
        assert_eq!(
            said(Stage::Ready, Some(Waiting::Unreadable), land).1,
            "branch unreadable: look at its worktree"
        );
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
            Lane::Waiting
        );
        assert_eq!(
            lane(TaskState::Done, Some(Stage::InReview), None),
            Lane::Settled
        );
        // A commit made after its pull request opened waits on a push.
        let pushed_later = place(&row(
            TaskState::Done,
            Some(Stage::InReview),
            Some(Waiting::Push(1)),
        ));
        assert_eq!(pushed_later.lane, Lane::NeedsYou);
        assert_eq!(pushed_later.why, "push 1 new commit to its PR");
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
    }

    #[test]
    fn a_line_being_typed_keeps_its_end() {
        assert_eq!(tail("fix the footer on mobile", 10), "…on mobile");
        assert_eq!(tail("short", 10), "short");
        assert_eq!(tail("anything", 0), "");
        assert_eq!(width(&tail("ééééééééééé", 6)), 6);
    }

    #[test]
    fn wrapping_breaks_at_words_and_cuts_a_long_one() {
        assert_eq!(
            wrapped("fix the login page", 9),
            ["fix the", "login", "page"]
        );
        assert_eq!(
            wrapped("a-repository-name-longer-than-the-row #12", 10),
            ["a-reposit…", "#12"]
        );
        assert_eq!(wrapped("", 10), [] as [String; 0]);
        let line = spread(
            vec![Span::raw("left side that is long")],
            vec![Span::raw("4m")],
            12,
        );
        assert_eq!(line.to_string(), "left si…  4m");
    }
}
