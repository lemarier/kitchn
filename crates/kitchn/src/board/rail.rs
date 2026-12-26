//! The board drawn as the ticket rail: a header line, then the view (the
//! Tasks list beside the focused item's detail, or Issues, Questions,
//! Memory, Setup), a status line of its own and the key bar.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use super::look::{
    self, ACCENT, ASK, BAD, BUSY, GOOD, Lane, Show, age, cut, marker, place, quiet, reference,
    spread, title,
};
use super::{App, Hit, Item, Snapshot, TaskRow, View, Waiting};
use crate::palette::WARN;
use kitchn_core::TaskState;

use crate::board_detail::Detail;

/// The columns before a detail row's value: its label, then a space. The
/// longest label, `checkpoint`, fills them.
const LABEL: usize = 11;

/// Draws the board. On a phone every key shows, on as many rows as it
/// takes (the view above shrinks); elsewhere the least important go to keep one
/// row. Drawing the view can change the keys (whether the focused card
/// scrolls, which issue is selected): when it changes how many rows they
/// take, the board is drawn once more with that many.
pub(super) fn draw(app: &App, frame: &mut Frame) {
    let width = frame.area().width;
    let phone = width < look::PHONE;
    // The key bar's room: one column of margin on the left.
    let room = usize::from(width.saturating_sub(1));
    let most = if phone { usize::MAX } else { 1 };
    let planned = crate::board_keys::rows(&bar_keys(app, phone), room, most).len();
    let needed = draw_with(app, frame, planned);
    if needed != planned {
        frame.render_widget(ratatui::widgets::Clear, frame.area());
        draw_with(app, frame, needed);
    }
}

/// Draws the board with `key_height` rows for the key bar; returns how
/// many rows the keys need once the view is drawn.
fn draw_with(app: &App, frame: &mut Frame, key_height: usize) -> usize {
    app.hits.borrow_mut().clear();
    let width = frame.area().width;
    let phone = width < look::PHONE;
    let room = usize::from(width.saturating_sub(1));
    let most = if phone { usize::MAX } else { 1 };
    let plan = head_plan(app, width);
    let status_lines = status_lines(app, usize::from(width.saturating_sub(2)));
    let height = |n: usize| u16::try_from(n.max(1)).unwrap_or(1);
    let [head, body, status, bar] = Layout::vertical([
        Constraint::Length(plan.height()),
        Constraint::Min(3),
        Constraint::Length(height(status_lines.len())),
        Constraint::Length(height(key_height)),
    ])
    .areas(frame.area());
    draw_head(app, frame, head, &plan);
    let now = crate::util::now_utc();
    match app.overlay {
        super::Overlay::Shut => view(app, frame, body, &now),
        super::Overlay::More => super::system::draw_more(app, frame, body),
        super::Overlay::System => super::system::draw_system(app, frame, body),
    }
    draw_status(app, frame, status, status_lines);
    let keys = bar_keys(app, phone);
    let key_rows = crate::board_keys::rows(&keys, room, usize::from(bar.height));
    draw_keys(app, frame, bar, &keys, &key_rows, room);
    crate::board_keys::rows(&keys, room, most).len()
}

/// The current view in the body.
fn view(app: &App, frame: &mut Frame, body: Rect, now: &str) {
    match app.view {
        View::Tasks => tasks(app, frame, body, now),
        View::Issues => app.issues.draw(frame, body, app.project.is_some()),
        View::Questions => match &app.snap {
            Some(s) => {
                let shown = app.inbox.shown(&s.questions, &s.answered);
                let others = crate::board_questions::Others::of(if app.inbox.history {
                    &s.questions
                } else {
                    &s.answered
                });
                app.inbox.draw(frame, body, shown, others, now);
            }
            None => quiet_text(frame, body, "reading questions…"),
        },
        View::Todo => match &app.snap {
            Some(s) => app.todo.draw(
                frame,
                look::inset(body, 1),
                &s.todos,
                app.project.is_none(),
                now,
            ),
            None => quiet_text(frame, body, "reading to-dos…"),
        },
        View::Jobs => match &app.snap {
            Some(super::Snapshot {
                jobs: Some(jobs), ..
            }) => super::jobs::draw(frame, look::inset(body, 1), jobs, now),
            Some(_) | None => quiet_text(frame, body, "reading jobs…"),
        },
        View::Memory => app.memory.draw(frame, look::inset(body, 1)),
        View::Setup => match &app.setup {
            Some(form) => form.draw_board(frame, body),
            None => quiet_text(frame, body, "reading settings and GitHub accounts…"),
        },
    }
}

/// The key bar's entries in the order they show. On a phone the ones a
/// tap can press come first, so the first rows need no keyboard; the order
/// among each is kept.
pub(super) fn bar_keys(app: &App, phone: bool) -> Vec<crate::board_keys::Key> {
    let mut keys = crate::board_keys::keys(app.mode());
    if phone {
        keys.sort_by_key(|k| k.targets().is_empty());
    }
    keys
}

/// The key bar: its rows, each entry a tap target for the key it names
/// (one that sends or deletes is not: only its key does that).
fn draw_keys(
    app: &App,
    frame: &mut Frame,
    area: Rect,
    keys: &[crate::board_keys::Key],
    rows: &[Vec<crate::board_keys::Key>],
    room: usize,
) {
    if rows.is_empty() {
        // Not one key fits whole: the most important, cut.
        let mut bar = crate::board_keys::styled(keys, room);
        bar.spans.insert(0, Span::raw(" "));
        frame.render_widget(Paragraph::new(bar), area);
        return;
    }
    let mut lines = Vec::with_capacity(rows.len());
    let mut hits = app.hits.borrow_mut();
    for (r, row) in rows.iter().enumerate() {
        let y = area.y.saturating_add(u16::try_from(r).unwrap_or(u16::MAX));
        let mut x = area.x.saturating_add(1);
        for k in row {
            let w = u16::try_from(crate::board_keys::entry_width(k)).unwrap_or(u16::MAX);
            for (at, width, press) in k.targets() {
                let at = u16::try_from(at).unwrap_or(u16::MAX);
                let width = u16::try_from(width).unwrap_or(u16::MAX);
                hits.push((
                    Rect::new(x.saturating_add(at), y, width, 1),
                    Hit::Key(press),
                ));
            }
            let gap = u16::try_from(crate::board_keys::gap_width()).unwrap_or(u16::MAX);
            x = x.saturating_add(w).saturating_add(gap);
        }
        let mut line = crate::board_keys::line(row);
        line.spans.insert(0, Span::raw(" "));
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// One quiet line, in from the edge.
fn quiet_text(frame: &mut Frame, area: Rect, text: &str) {
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            cut(text, usize::from(area.width.saturating_sub(2))),
            quiet(),
        ))),
        look::inset(area, 1),
    );
}

/// A view's name and its count, unpadded (Tasks: the open ones, settled
/// aside; Issues: ready ones; Questions: open ones; To-do: the owner's
/// open ones, in red when one is overdue; Jobs: running ones; Memory: proposals and
/// drafts); a count shows only when nonzero. `on` marks the shown view in
/// the accent.
pub(super) fn view_label(app: &App, view: View) -> Vec<Span<'static>> {
    let snap = app.snap.as_ref();
    let mut label = vec![Span::from(view.name())];
    let count = |n: usize, color| (n > 0).then(|| Span::from(format!(" {n}")).fg(color).bold());
    match view {
        // The open tasks: settled ones wait behind `f`.
        View::Tasks => label.extend(count(
            snap.map_or(0, Snapshot::open_count),
            ratatui::style::Color::Reset,
        )),
        // Not read yet is not zero.
        View::Issues if app.issues.loading() => label.push(Span::from(" …").dim()),
        // A failed or partial read is never a count.
        View::Issues if app.issues.failed() => label.push(Span::from(" !").fg(BAD).bold()),
        View::Issues => label.extend(count(app.issues.ready().unwrap_or(0), GOOD)),
        View::Questions => label.extend(count(snap.map_or(0, |s| s.questions.len()), ASK)),
        View::Todo => {
            let todos = snap.map_or(&[][..], |s| s.todos.as_slice());
            let now = crate::util::now_secs();
            // What waits on the owner: the sous-chef's own show on the tab.
            let open = todos
                .iter()
                .filter(|t| t.todo.open() && t.todo.side == crate::todo::Side::Owner);
            let overdue = open.clone().any(|t| super::todo::overdue(t, now));
            label.extend(count(open.count(), if overdue { BAD } else { ASK }));
        }
        // The running jobs, in the asking colour when one has gone quiet.
        // Not read yet is not zero.
        View::Jobs if snap.is_none_or(|s| s.jobs.is_none()) => {
            label.push(Span::from(" …").dim());
        }
        View::Jobs => {
            let jobs = snap.and_then(|s| s.jobs.as_deref()).unwrap_or_default();
            let running = jobs
                .iter()
                .filter(|j| j.state == Some(crate::jobs::JobState::Running))
                .count();
            let color = if jobs.iter().any(|j| j.quiet) {
                ASK
            } else {
                BUSY
            };
            label.extend(count(running, color));
        }
        View::Memory if app.memory.over_cap() => {
            label.push(Span::from(" over cap").fg(BAD).bold());
        }
        View::Memory => label.extend(count(app.memory.pending(), ASK)),
        View::Setup => {}
    }
    label
}

/// Marks a tab's name as the one shown.
fn shown(mut label: Vec<Span<'static>>, on: bool) -> Vec<Span<'static>> {
    if on && let Some(name) = label.first_mut() {
        *name = name.clone().fg(ACCENT).bold().underlined();
    }
    label
}

/// Whether `view` is the one on screen: no page is open over it.
fn on_screen(app: &App, view: View) -> bool {
    app.view == view && app.overlay == super::Overlay::Shut
}

/// A view's tab in a wide header: its label with a space each side.
fn view_tab(app: &App, view: View) -> Vec<Span<'static>> {
    let mut tab = vec![Span::raw(" ")];
    tab.extend(shown(view_label(app, view), on_screen(app, view)));
    tab.push(Span::raw(" "));
    tab
}

/// The width of some spans.
fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// The board's name, only on the board of every project: ` kitchn all
/// projects`. A project's board has none, as Rex's pane title names it, and
/// a phone never shows one.
fn board_name(app: &App) -> Vec<Span<'static>> {
    if app.project.is_some() {
        return Vec::new();
    }
    vec![
        Span::from(" kitchn ").bold(),
        Span::from(app.title.clone()).fg(ACCENT).bold(),
    ]
}

/// The columns between the board's name and the tabs beside it: none
/// without a name.
fn name_gap(app: &App) -> usize {
    if board_name(app).is_empty() { 0 } else { 3 }
}

/// One entry of a tab row: what a tap on it does (none for a separator)
/// and how it shows.
type Tab = (Option<Hit>, Vec<Span<'static>>);

/// How the header lays out at a width.
pub(super) struct HeadPlan {
    /// The tab rows; one row on the board's own line when neither
    /// `stacked` nor `phone`.
    pub(super) rows: Vec<Vec<Tab>>,
    /// The views have rows of their own above the board's name: the line
    /// was too narrow for both.
    pub(super) stacked: bool,
    /// A phone: the tabs (the views that do not fit behind More), a blank
    /// row, then usage.
    pub(super) phone: Option<PhoneHead>,
    /// Usage has a row of its own: it did not fit beside the name, or this
    /// is a phone.
    pub(super) usage_row: bool,
}

/// What a phone's header holds beyond its tabs, blank row and usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PhoneHead {
    /// The sous-chef is not running (or tasks are unreadable): a row under
    /// usage, flush right, says so.
    pub(super) notice: bool,
}

impl HeadPlan {
    /// The header's rows, its rule under them included.
    fn height(&self) -> u16 {
        // The board's name, or a phone's blank row above usage.
        let rows = if self.stacked || self.phone.is_some() {
            self.rows.len().saturating_add(1)
        } else {
            1
        };
        let rows = rows
            .saturating_add(usize::from(self.usage_row))
            .saturating_add(usize::from(self.phone.is_some_and(|p| p.notice)));
        u16::try_from(rows.saturating_add(1)).unwrap_or(u16::MAX)
    }
}

/// The header at `width` columns. Wide: the board's name and every view
/// on one line when they fit, else the views on rows of their own above
/// the name; usage beside the name when it fits, else on a row of its own.
/// On a phone: Tasks, Issues, Questions and More (the other views and
/// System), More flush right; a blank row; usage spread from edge to
/// edge; then a sous-chef that is not running. Usage and every view are
/// always on screen, or one tap away behind More.
pub(super) fn head_plan(app: &App, width: u16) -> HeadPlan {
    if width < look::PHONE {
        return HeadPlan {
            rows: phone_rows(app, usize::from(width)),
            stacked: false,
            phone: Some(PhoneHead {
                notice: app.snap.as_ref().is_some_and(|s| {
                    !phone_tail(s, usize::from(width).saturating_sub(2)).is_empty()
                }),
            }),
            usage_row: true,
        };
    }
    let mut plan = tab_plan(app, width);
    let name = spans_width(&board_name(app));
    let left = if plan.stacked {
        name
    } else {
        let tabs: usize = plan
            .rows
            .iter()
            .flatten()
            .map(|(_, t)| spans_width(t))
            .sum();
        name + name_gap(app) + tabs
    };
    let room = usize::from(width).saturating_sub(left + 2);
    plan.usage_row = app
        .snap
        .as_ref()
        .is_some_and(|s| head_right(app, s, room, true).usage.is_none());
    plan
}

/// Entries on rows of at most `width` columns, each row after a space; a
/// separator never starts a row.
fn wrap(entries: Vec<Tab>, width: usize) -> Vec<Vec<Tab>> {
    let mut rows: Vec<Vec<Tab>> = Vec::new();
    let mut used = 0;
    for (hit, spans) in entries {
        let w = spans_width(&spans);
        match rows.last_mut() {
            Some(row) if used + w <= width => {
                row.push((hit, spans));
                used += w;
            }
            // A separator at a row's end is dropped with the break.
            Some(_) if hit.is_none() => used = usize::MAX / 2,
            Some(_) | None => {
                rows.push(vec![(None, vec![Span::raw(" ")]), (hit, spans)]);
                used = w + 1;
            }
        }
    }
    rows
}

/// The phone's tab row: Tasks, Issues and Questions, then More, which
/// names the view or page behind it that shows (`More › Jobs`, or `› Jobs`
/// when that does not fit); on more rows only when even that is too wide.
fn phone_rows(app: &App, width: usize) -> Vec<Vec<Tab>> {
    use super::Overlay;
    let behind = match app.overlay {
        Overlay::System => Some("System"),
        Overlay::More => None,
        Overlay::Shut => match app.view {
            View::Todo | View::Jobs | View::Memory | View::Setup => Some(app.view.name()),
            View::Tasks | View::Issues | View::Questions => None,
        },
    };
    let more_on = app.overlay != Overlay::Shut
        || matches!(
            app.view,
            View::Todo | View::Jobs | View::Memory | View::Setup
        );
    let entries = |more: String| {
        let mut list: Vec<Tab> = Vec::new();
        for view in [View::Tasks, View::Issues, View::Questions] {
            list.push((
                Some(Hit::View(view)),
                shown(view_label(app, view), on_screen(app, view)),
            ));
            list.push((None, vec![Span::styled(" · ", quiet())]));
        }
        list.push((Some(Hit::More), shown(vec![Span::from(more)], more_on)));
        list
    };
    let forms = match behind {
        Some(name) => vec![format!("More › {name}"), format!("› {name}")],
        None => vec!["More ›".to_owned()],
    };
    let mut tightest = Vec::new();
    for form in forms {
        let mut row = entries(form);
        let used = row.iter().map(|(_, s)| spans_width(s)).sum::<usize>();
        if used < width {
            // More flush right: the gap before it takes the spare columns.
            let spare = width.saturating_sub(used + 1);
            if let Some(gap) = row.iter_mut().rev().nth(1) {
                *gap = (None, vec![Span::raw(" ".repeat(3 + spare))]);
            }
            return wrap(row, width);
        }
        tightest = row;
    }
    wrap(tightest, width)
}

/// The views' rows at `width` columns, as [`head_plan`] lays them out.
fn tab_plan(app: &App, width: u16) -> HeadPlan {
    let width = usize::from(width);
    let tabs: Vec<Tab> = View::ALL
        .into_iter()
        .map(|v| (Some(Hit::View(v)), view_tab(app, v)))
        .collect();
    let tabs_w: usize = tabs.iter().map(|(_, t)| spans_width(t)).sum();
    // The sous-chef's dots, at least, must fit beside them.
    let sous = app
        .snap
        .as_ref()
        .map_or(0, |s| look::width(&super::system::sous_label(s, false)) + 3);
    if spans_width(&board_name(app)) + name_gap(app) + tabs_w + sous <= width {
        return HeadPlan {
            rows: vec![tabs],
            stacked: false,
            phone: None,
            usage_row: false,
        };
    }
    let mut rows: Vec<Vec<Tab>> = Vec::new();
    let mut used = 0;
    for (hit, tab) in tabs {
        let w = spans_width(&tab);
        match rows.last_mut() {
            Some(row) if used + w <= width => {
                row.push((hit, tab));
                used += w;
            }
            Some(_) | None => {
                rows.push(vec![(hit, tab)]);
                used = w;
            }
        }
    }
    HeadPlan {
        rows,
        stacked: true,
        phone: None,
        usage_row: false,
    }
}

/// The tab rows as lines from column `x` of row `y` on, each tab's place
/// kept for taps.
fn tab_lines(rows: &[Vec<Tab>], x: u16, y: u16, hits: &mut Vec<(Rect, Hit)>) -> Vec<Line<'static>> {
    let mut lines = Vec::with_capacity(rows.len());
    for (r, row) in rows.iter().enumerate() {
        let y = y.saturating_add(u16::try_from(r).unwrap_or(u16::MAX));
        let mut x = x;
        let mut spans = Vec::new();
        for (hit, tab) in row {
            let w = u16::try_from(spans_width(tab)).unwrap_or(u16::MAX);
            if let Some(hit) = hit {
                hits.push((Rect::new(x, y, w, 1), *hit));
            }
            x = x.saturating_add(w);
            spans.extend(tab.iter().cloned());
        }
        lines.push(Line::from(spans));
    }
    lines
}

/// The header: the board, the views with their counts, then the
/// sous-chefs, usage, disk and the read's age, against the right edge (on
/// a phone: the tabs, a blank row, usage, a sous-chef that is down). Each
/// tab's and the usage's
/// place is kept for taps.
fn draw_head(app: &App, frame: &mut Frame, area: Rect, plan: &HeadPlan) {
    let width = usize::from(area.width);
    let mut lines = Vec::new();
    let mut hits = Vec::new();
    let row = |n: usize| area.y.saturating_add(u16::try_from(n).unwrap_or(u16::MAX));
    let column = |n: usize| area.x.saturating_add(u16::try_from(n).unwrap_or(u16::MAX));
    let cells = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    if plan.phone.is_some() {
        lines.extend(tab_lines(&plan.rows, area.x, area.y, &mut hits));
        lines.push(Line::default());
    } else {
        let mut left = board_name(app);
        if plan.stacked {
            lines.extend(tab_lines(&plan.rows, area.x, area.y, &mut hits));
        } else {
            left.push(Span::raw(" ".repeat(name_gap(app))));
            let x = column(spans_width(&left));
            let tabs = tab_lines(&plan.rows, x, area.y, &mut hits);
            left.extend(tabs.into_iter().flat_map(|l| l.spans));
        }
        let right = app.snap.as_ref().map_or_default(|s| {
            head_right(
                app,
                s,
                width.saturating_sub(spans_width(&left) + 2),
                !plan.usage_row,
            )
        });
        if let Some((at, w)) = right.usage {
            // Against the right edge.
            let start = width.saturating_sub(spans_width(&right.spans)) + at;
            hits.push((
                Rect::new(column(start), row(lines.len()), cells(w), 1),
                Hit::System,
            ));
        }
        lines.push(spread(left, right.spans, width));
    }
    if plan.usage_row {
        let usage = app.snap.as_ref().and_then(|s| {
            if plan.phone.is_some() {
                phone_usage(app, s, width)
            } else {
                let paused = github_paused(s);
                let room = width.saturating_sub(2 + paused.len());
                let mut spans = vec![Span::raw(" ")];
                spans.extend(
                    crate::usage::line(&s.usage, room, app.zone)
                        .into_iter()
                        .flat_map(|u| u.spans),
                );
                spans.push(Span::from(paused).fg(WARN).bold());
                (spans_width(&spans) > 1).then(|| Line::from(spans))
            }
        });
        match usage {
            Some(usage) => {
                // A tap anywhere on it, its first column of margin aside.
                hits.push((
                    Rect::new(
                        column(1),
                        row(lines.len()),
                        cells(usage.width().saturating_sub(1)),
                        1,
                    ),
                    Hit::System,
                ));
                lines.push(usage);
            }
            None => lines.push(Line::raw(" ")),
        }
    }
    if plan.phone.is_some_and(|p| p.notice) {
        // A phone's sous-chef that is not running, flush right under usage.
        let end = app
            .snap
            .as_ref()
            .map_or_default(|s| phone_tail(s, width.saturating_sub(2)));
        lines.push(spread(Vec::new(), end, width));
    }
    app.hits.borrow_mut().extend(hits);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(quiet()),
        ),
        area,
    );
}

/// A sous-chef on the rail: ● its agent runs, ○ it is down, ? kitchn
/// cannot tell (nothing is done to it then).
pub(super) fn sous_dot(alive: Option<bool>) -> &'static str {
    match alive {
        Some(true) => "●",
        Some(false) => "○",
        None => "?",
    }
}

/// A sous-chef's state in a word: running, off, or unknown when kitchn
/// cannot tell.
const fn sous_word(alive: Option<bool>) -> &'static str {
    match alive {
        Some(true) => "running",
        Some(false) => "off",
        None => "unknown",
    }
}

/// A phone's usage row in `width` columns: the first provider at the
/// left edge, the others flush right; `None` when even the shortest form
/// does not fit.
fn phone_usage(app: &App, snap: &Snapshot, width: usize) -> Option<Line<'static>> {
    let mut parts = crate::usage::parts(&snap.usage, width.saturating_sub(1), app.zone)?;
    if parts.is_empty() {
        return None;
    }
    let first = parts.remove(0);
    let mut right: Vec<Span<'static>> = Vec::new();
    for (i, part) in parts.into_iter().enumerate() {
        if i > 0 {
            right.push(Span::styled(" · ", quiet()));
        }
        right.extend(part.spans);
    }
    let left = [vec![Span::raw(" ")], first.spans].concat();
    let pad = width.saturating_sub(spans_width(&left) + spans_width(&right));
    Some(Line::from(
        [left, vec![Span::raw(" ".repeat(pad))], right].concat(),
    ))
}

/// The phone's notice under usage in at most `room` columns: the
/// sous-chef when it is not running (none at all counts as off), by name
/// when there are several, and unreadable tasks; nothing when all is well.
fn phone_tail(snap: &Snapshot, room: usize) -> Vec<Span<'static>> {
    let mut tail = Vec::new();
    let down: Vec<&super::SousRow> = snap.sous.iter().filter(|s| s.alive != Some(true)).collect();
    // Most said first; the shortest last, so a narrow phone still shows it.
    let forms = match (snap.sous.as_slice(), down.as_slice()) {
        ([], _) => vec![
            format!("{} sous-chef off", sous_dot(Some(false))),
            format!("{} off", sous_dot(Some(false))),
        ],
        (_, []) => Vec::new(),
        ([_], [one]) => vec![
            format!("{} sous-chef {}", sous_dot(one.alive), sous_word(one.alive)),
            format!("{} {}", sous_dot(one.alive), sous_word(one.alive)),
        ],
        (_, many) => vec![
            many.iter()
                .map(|s| format!("{} {} {}", sous_dot(s.alive), s.name, sous_word(s.alive)))
                .collect::<Vec<_>>()
                .join("  "),
            format!(
                "{} sous-chefs not running",
                many.iter().map(|s| sous_dot(s.alive)).collect::<String>()
            ),
            format!(
                "{} down",
                many.iter().map(|s| sous_dot(s.alive)).collect::<String>()
            ),
        ],
    };
    let unreadable = if snap.errors.is_empty() {
        String::new()
    } else {
        format!("{} unreadable", snap.errors.len())
    };
    let gap = if unreadable.is_empty() { 0 } else { 2 };
    if let Some(sous) = forms
        .into_iter()
        .find(|f| look::width(f) + gap + unreadable.len() <= room)
    {
        tail.push(Span::from(sous).fg(WARN));
        if gap > 0 {
            tail.push(Span::raw("  "));
        }
    }
    if !unreadable.is_empty() && spans_width(&tail) + unreadable.len() <= room {
        tail.push(Span::from(unreadable).fg(BAD).bold());
    }
    if !snap.github.is_empty() {
        let gap = if tail.is_empty() { "" } else { "  " };
        let said = format!("{gap}{GITHUB_PAUSED}");
        if spans_width(&tail) + said.len() <= room {
            tail.push(Span::from(said).fg(WARN));
        }
    }
    tail
}

/// What the header says while a GitHub account is paused; the System view
/// says which, why and for how long.
const GITHUB_PAUSED: &str = "GitHub paused";

/// [`GITHUB_PAUSED`] after a gap when an account is; else nothing.
fn github_paused(snap: &Snapshot) -> String {
    if snap.github.is_empty() {
        String::new()
    } else {
        format!("  {GITHUB_PAUSED}")
    }
}

/// The header's right side, and where its usage is in it.
#[derive(Default)]
struct Right {
    spans: Vec<Span<'static>>,
    /// The usage line's first column in `spans` and its width, when shown.
    usage: Option<(usize, usize)>,
}

/// The header's right side in at most `room` columns: the sous-chefs by
/// name or as dots, then, with `usage`, what is left of each provider's
/// usage in the most detail that fits, then disk, the read's age and
/// unreadable tasks. Usage that does not fit is left out, which
/// [`head_plan`] gives a row of its own.
fn head_right(app: &App, snap: &Snapshot, room: usize, usage: bool) -> Right {
    let unreadable = if snap.errors.is_empty() {
        String::new()
    } else {
        format!("  {} unreadable", snap.errors.len())
    };
    // Beside usage, wherever that is: it goes on usage's own row with it.
    let paused = if usage {
        github_paused(snap)
    } else {
        String::new()
    };
    // The demo's read never ages.
    let ago = match (app.at, &app.demo) {
        (Some(t), None) => format!(" · read {}s ago", t.elapsed().as_secs()),
        (Some(_) | None, _) => String::new(),
    };
    let usage_w = if usage {
        crate::usage::shortest(&snap.usage)
    } else {
        0
    };
    let unknown = if snap.house_read {
        "—"
    } else {
        super::READING
    };
    let free = snap
        .disk
        .map_or_else(|| format!("disk {unknown}"), super::system::Disk::free_text);
    let named = super::system::sous_label(snap, true);
    let options = [
        (named.clone(), format!("   {free}{ago} ")),
        (named, format!("  {free} ")),
        (super::system::sous_label(snap, false), format!("  {free} ")),
    ];
    let (sous, tail) = options
        .iter()
        .find(|(s, t)| {
            look::width(s) + 3 + usage_w + look::width(t) + unreadable.len() + paused.len() <= room
        })
        .or(options.last())
        .cloned()
        .unwrap_or_default();
    let mut right = vec![Span::from(sous).fg(GOOD), Span::raw("   ")];
    let mut at = None;
    if usage {
        let usage_room = room.saturating_sub(
            spans_width(&right) + look::width(&tail) + unreadable.len() + paused.len(),
        );
        if let Some(line) = crate::usage::line(&snap.usage, usage_room, app.zone) {
            at = Some((spans_width(&right), line.width()));
            // Not read yet is not unknown: same width, so nothing moves.
            right.extend(line.spans.into_iter().map(|s| {
                if s.content == "—" {
                    Span::styled(unknown, s.style)
                } else {
                    s
                }
            }));
        }
    }
    if !unreadable.is_empty() {
        right.push(Span::from(unreadable).fg(BAD).bold());
    }
    if !paused.is_empty() {
        right.push(Span::from(paused).fg(WARN).bold());
    }
    right.push(if snap.disk.is_some_and(super::system::Disk::low) {
        Span::from(tail).fg(crate::palette::WARN).bold()
    } else {
        Span::styled(tail, quiet())
    });
    if spans_width(&right) > room {
        // Not even dots and disk fit: the views keep the line.
        return Right::default();
    }
    Right {
        spans: right,
        usage: at,
    }
}

/// Most rows a message takes on the status line; the rest is cut.
const STATUS_ROWS: usize = 3;

/// `text` wrapped at `room` columns, at most [`STATUS_ROWS`] rows of it.
fn status_rows(text: &str, room: usize) -> Vec<String> {
    let mut rows = look::wrapped(text, room);
    if rows.len() > STATUS_ROWS {
        rows.truncate(STATUS_ROWS);
        if let Some(last) = rows.last_mut() {
            *last = cut(&format!("{last} …"), room);
        }
    }
    rows
}

/// The status line's rows at `room` columns: the line being typed (a new
/// cook, a search), its end in sight and on two rows on a phone, else the
/// last action's outcome, wrapped at words.
fn status_lines(app: &App, room: usize) -> Vec<Line<'static>> {
    let rows = if room + 2 < usize::from(look::PHONE) {
        2
    } else {
        1
    };
    if let Some(draft) = &app.new_cook {
        let prompt = Span::from(" cook: ").fg(ACCENT).bold();
        if draft.is_empty() {
            let hint = if app.workspace {
                "<repo>: #issue or a short task"
            } else {
                "#issue or a short task"
            };
            return vec![Line::from(vec![prompt, Span::styled(hint, quiet())])];
        }
        return typed_rows(&prompt, draft, None, room, rows);
    }
    if let Some(draft) = app.todo.draft() {
        let prompt = Span::from(" to-do: ").fg(ACCENT).bold();
        if draft.is_empty() {
            let hint = Span::styled("what you have to do", quiet());
            return vec![Line::from(vec![prompt, hint])];
        }
        return typed_rows(&prompt, draft, None, room, rows);
    }
    if app.searching {
        let prompt = Span::from(" search › ").fg(ACCENT).bold();
        let cursor = Span::styled("▏", quiet());
        return typed_rows(&prompt, &app.query, Some(&cursor), room, rows);
    }
    let status = app.status_line();
    if status.is_empty() {
        return app
            .sending
            .line()
            .map_or_else(|| vec![Line::default()], |s| sending_rows(&s, room));
    }
    let failed = ["not ", "can't ", "no "]
        .iter()
        .any(|p| status.starts_with(p));
    status_rows(&status, room)
        .into_iter()
        .map(|row| {
            let text = Span::from(format!(" {row}"));
            Line::from(if failed { text.fg(BAD) } else { text })
        })
        // Another job's message never hides why an answer is slow.
        .chain(
            app.sending
                .waiting()
                .map_or_default(|s| sending_rows(&s, room)),
        )
        .collect()
}

/// The rows that say which answers are under way.
fn sending_rows(sending: &str, room: usize) -> Vec<Line<'static>> {
    status_rows(sending, room)
        .into_iter()
        .map(|row| Line::from(Span::styled(format!(" {row}"), quiet())))
        .collect()
}

/// A line being typed after `prompt`, in at most `rows` rows of `room`
/// columns, the rows after the first in under the prompt: its end always
/// shows, where the next key lands; what no longer fits goes from the
/// start, which shows `…`. `cursor` follows the text.
fn typed_rows(
    prompt: &Span<'static>,
    text: &str,
    cursor: Option<&Span<'static>>,
    room: usize,
    rows: usize,
) -> Vec<Line<'static>> {
    let indent = prompt.width();
    let each = room.saturating_sub(indent).max(1);
    let fits = (each * rows).saturating_sub(cursor.map_or(0, Span::width));
    let shown = look::tail(text, fits);
    let mut chunks: Vec<String> = Vec::new();
    for c in shown.chars() {
        match chunks.last_mut() {
            Some(last) if look::width(last) < each => last.push(c),
            Some(_) | None => chunks.push(c.to_string()),
        }
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    let last = chunks.len() - 1;
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let lead = if i == 0 {
                prompt.clone()
            } else {
                Span::raw(" ".repeat(indent))
            };
            let mut spans = vec![lead, Span::from(chunk)];
            if i == last {
                spans.extend(cursor.cloned());
            }
            Line::from(spans)
        })
        .collect()
}

/// Draws the status line's rows, the cursor after a new cook being typed.
fn draw_status(app: &App, frame: &mut Frame, area: Rect, lines: Vec<Line<'static>>) {
    if let (Some(draft), Some(line)) = (&app.new_cook, lines.last()) {
        let at = if draft.is_empty() {
            line.spans.first().map_or(0, Span::width)
        } else {
            line.width()
        };
        let col = u16::try_from(at).unwrap_or(u16::MAX);
        let row = u16::try_from(lines.len().saturating_sub(1)).unwrap_or(0);
        frame.set_cursor_position((
            area.x
                .saturating_add(col)
                .min(area.right().saturating_sub(1)),
            area.y
                .saturating_add(row)
                .min(area.bottom().saturating_sub(1)),
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// The Tasks view: the list beside the focused item's detail (under it on
/// a narrow pane; an opened task takes the whole body there).
fn tasks(app: &App, frame: &mut Frame, body: Rect, now: &str) {
    let Some(snap) = &app.snap else {
        quiet_text(frame, body, "reading tasks…");
        return;
    };
    if snap.tasks.is_empty() && snap.owner_questions().next().is_none() {
        empty(app, snap, frame, body);
        return;
    }
    let items = snap.items(app.show, &app.query);
    let current = items.get(app.selected).copied();
    // A brief reads best whole: on a phone or a narrow pane it takes the
    // body, the list hidden.
    if let Some(b) = &app.brief
        && body.width < look::NARROW
    {
        b.draw(frame, look::inset(body, 1), &mut app.hits.borrow_mut());
        return;
    }
    if app.opened && body.width < look::NARROW {
        detail(app, snap, current, frame, look::inset(body, 1), now);
        app.inbox.draw_box(frame, body);
        return;
    }
    // The list's height does not hang on its width: measure, then draw
    // at the width the panes give it.
    let wanted = list(app, snap, &items, now, usize::from(body.width))
        .0
        .len();
    let panes = look::panes(body, wanted);
    let (lines, at, selected_line) = list(app, snap, &items, now, usize::from(panes.list.width));
    let height = usize::from(panes.list.height);
    let skip = (selected_line + 2).saturating_sub(height);
    for (i, line) in at.iter().enumerate() {
        let Some(row) = line.checked_sub(skip).filter(|r| *r < height) else {
            continue;
        };
        let y = panes
            .list
            .y
            .saturating_add(u16::try_from(row).unwrap_or(u16::MAX));
        app.hits.borrow_mut().push((
            Rect::new(panes.list.x, y, panes.list.width, 1),
            Hit::Item(i),
        ));
    }
    frame.render_widget(
        Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()),
        panes.list,
    );
    panes.rule(frame);
    match &app.brief {
        Some(b) => b.draw(frame, panes.detail, &mut app.hits.borrow_mut()),
        None => detail(app, snap, current, frame, panes.detail, now),
    }
    app.inbox.draw_box(frame, body);
}

/// The list's lines at `room` columns, the line of each item, and the
/// focused item's line.
fn list(
    app: &App,
    snap: &Snapshot,
    items: &[Item<'_>],
    now: &str,
    room: usize,
) -> (Vec<Line<'static>>, Vec<usize>, usize) {
    let all = app.project.is_none();
    let mut lines = Vec::new();
    let mut at = Vec::with_capacity(items.len());
    if !app.query.is_empty() {
        lines.push(spread(
            vec![
                Span::styled("search ", quiet()),
                Span::from(app.query.clone()).fg(ACCENT).bold(),
            ],
            vec![Span::styled("esc clears", quiet())],
            room,
        ));
        lines.push(Line::default());
    }
    let mut index = 0;
    for (lane, lane_items) in snap.lanes(app.show, &app.query) {
        if lines.last().is_some_and(|l| l.width() != 0) {
            lines.push(Line::default());
        }
        lines.push(look::heading(
            lane.title(),
            lane_items.len(),
            lane.color(),
            room,
        ));
        if lane_items.is_empty() {
            let none = match lane {
                Lane::NeedsYou => "  nothing waits on you",
                Lane::Working => "  nothing cooking",
                Lane::Waiting => "  nothing waits",
                Lane::Settled => "  nothing settled",
                Lane::Parked => "  nothing parked",
                Lane::Paused => "  nothing paused",
            };
            lines.push(Line::from(Span::styled(none, quiet())));
        }
        for item in lane_items {
            at.push(lines.len());
            lines.push(list_line(&item, index == app.selected, all, now, room));
            index += 1;
        }
    }
    if app.show != Show::Everything {
        let n = snap.in_lane(Lane::Settled).count();
        lines.push(Line::default());
        lines.push(spread(
            vec![
                Span::styled("SETTLED", quiet().bold()),
                Span::from("  f").fg(ACCENT).bold(),
                Span::styled(" shows", quiet()),
            ],
            vec![Span::styled(n.to_string(), quiet())],
            room,
        ));
        // Parked tasks are hidden the same way, and only named when there are some.
        let parked = snap.in_lane(Lane::Parked).count();
        if parked > 0 {
            lines.push(spread(
                vec![
                    Span::styled("PARKED", quiet().bold()),
                    Span::from("  f").fg(ACCENT).bold(),
                    Span::styled(" shows", quiet()),
                ],
                vec![Span::styled(parked.to_string(), quiet())],
                room,
            ));
        }
    }
    let selected = at.get(app.selected).copied().unwrap_or(0);
    debug_assert_eq!(at.len(), items.len(), "every item has its line");
    (lines, at, selected)
}

/// One item of the list: glyph, reference, title, age.
fn list_line(item: &Item, on: bool, all: bool, now: &str, room: usize) -> Line<'static> {
    let (glyph, color, label, at) = match item {
        Item::Question(q) => {
            let project = q
                .task
                .strip_suffix("-sous")
                .filter(|_| all)
                .map_or_else(String::new, |p| format!("{p} "));
            (
                "?",
                ASK,
                format!(
                    "{project}Q{}  {}",
                    q.n,
                    q.text.lines().next().unwrap_or_default()
                ),
                q.asked_at.clone(),
            )
        }
        Item::Task(r) => {
            let p = place(r);
            (
                p.glyph,
                p.color,
                label(r, all),
                r.heard.clone().unwrap_or_default(),
            )
        }
    };
    let text = Span::from(label);
    spread(
        vec![
            marker(on),
            Span::from(format!("{glyph} ")).fg(color).bold(),
            if on { text.fg(ACCENT).bold() } else { text },
        ],
        vec![Span::styled(format!("{:>4}", age(&at, now)), quiet())],
        room,
    )
}

/// A task in the list: project, reference, title.
fn label(r: &TaskRow, all: bool) -> String {
    let project = if all {
        format!("{} ", r.repo)
    } else {
        String::new()
    };
    match reference(r) {
        Some(n) => format!("{project}{n:<5} {}", title(r)),
        None => format!("{project}{}", title(r)),
    }
}

/// The focused item's detail.
fn detail(
    app: &App,
    snap: &Snapshot,
    current: Option<Item<'_>>,
    frame: &mut Frame,
    area: Rect,
    now: &str,
) {
    match current {
        Some(Item::Question(q)) => app.inbox.draw_question(frame, area, q, now),
        Some(Item::Task(r)) => {
            let read = app.panel.of(&r.id);
            let lines = task_lines(r, read, snap, now, usize::from(area.width));
            // A tap on the brief's row opens it, as `b` does.
            if let Some(at) = lines.iter().position(is_brief_row)
                && let Ok(at) = u16::try_from(at)
                && at < area.height
            {
                app.hits.borrow_mut().push((
                    Rect::new(area.x, area.y.saturating_add(at), area.width, 1),
                    Hit::Brief(super::brief::Tap::Open),
                ));
            }
            frame.render_widget(Paragraph::new(lines), area);
        }
        None => {
            let hint = match app.show {
                Show::Everything if app.query.is_empty() => "Nothing here.",
                Show::Everything => "Nothing matches the search: esc clears it.",
                Show::Active | Show::NeedsYou => "Nothing here: f shows the rest.",
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(hint, quiet()))),
                area,
            );
        }
    }
}

/// The label of the detail's brief row.
const BRIEF_LABEL: &str = "brief";

/// Whether a detail line is its brief's row.
fn is_brief_row(line: &Line<'_>) -> bool {
    line.spans
        .first()
        .is_some_and(|s| s.content.trim_end() == BRIEF_LABEL)
}

/// A labelled row of the detail: the label quiet, the value cut to the
/// room left, `tail` against the edge.
fn row(
    label: &str,
    value: Vec<Span<'static>>,
    tail: Vec<Span<'static>>,
    room: usize,
) -> Line<'static> {
    // The space is apart from the padding: a label of any length keeps it.
    let mut left = vec![Span::styled(
        format!("{label:<width$} ", width = LABEL - 1),
        quiet(),
    )];
    left.extend(value);
    spread(left, tail, room)
}

/// Everything known about task `r`, most useful first: where it stands and
/// what the owner must do, its latest word and next step, what it runs,
/// its result (report, inspection, pull request, branch, commits), its
/// questions and its activity. `read` is its detail once read.
fn task_lines(
    r: &TaskRow,
    read: Option<&Detail>,
    snap: &Snapshot,
    now: &str,
    room: usize,
) -> Vec<Line<'static>> {
    let p = place(r);
    let heard = r
        .heard
        .as_deref()
        .map_or_default(|h| format!(" · heard {} ago", age(h, now)));
    let mut lines = vec![spread(
        vec![
            Span::from(format!("{} ", p.glyph)).fg(p.color).bold(),
            Span::from(reference(r).map_or_else(String::new, |n| format!("{n}  "))).bold(),
            Span::from(title(r)).bold(),
        ],
        vec![Span::styled(
            format!("{} · {}{heard}", r.repo, r.agent),
            quiet(),
        )],
        room,
    )];
    lines.push(match r.step {
        Some(step) => fit_line(look::pipeline(step, &r.stage), room),
        None => Line::from(Span::from(r.stage.clone()).fg(r.stage_color).bold()),
    });
    lines.push(Line::default());
    // What the owner must do; or, off the pipeline, where it stands.
    if p.lane == Lane::NeedsYou {
        lines.push(row(
            "you",
            vec![Span::from(p.why).fg(p.color).bold()],
            Vec::new(),
            room,
        ));
    } else if r.step.is_none() || matches!(r.state, TaskState::Blocked(_)) {
        lines.push(row(
            "now",
            vec![Span::from(p.why).fg(p.color)],
            Vec::new(),
            room,
        ));
    }
    if let Some(cause) = &r.cause {
        lines.push(row(
            "why",
            vec![Span::from(kitchn_core::redact(cause).into_owned()).fg(BAD)],
            Vec::new(),
            room,
        ));
    }
    lines.extend(asked_lines(r, snap, room));
    if let Some((at, text, next)) = &r.ping {
        lines.push(row(
            "said",
            vec![Span::from(
                crate::board_detail::without_tag(text).to_owned(),
            )],
            vec![Span::styled(age(at, now), quiet())],
            room,
        ));
        if let Some(next) = next {
            lines.push(row(
                "next",
                vec![Span::from(next.clone()).fg(ACCENT)],
                Vec::new(),
                room,
            ));
        }
    }
    if let Some(brief) = &r.brief {
        let said = match brief {
            crate::briefs::Summary::Title(t) => Span::from(t.clone()),
            crate::briefs::Summary::Unreadable(why) => {
                Span::from(kitchn_core::redact(why).into_owned()).fg(BAD)
            }
        };
        lines.push(row(
            BRIEF_LABEL,
            vec![said],
            vec![Span::styled("b", quiet())],
            room,
        ));
    }
    if let Some(d) = read {
        lines.extend(doing_lines(d, now, room));
    }
    lines.push(Line::default());
    lines.extend(result_lines(r, read, room));
    lines.extend(history_lines(r, read, snap, now, room));
    if read.is_none() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled("reading its detail…", quiet())));
    }
    lines
}

/// Task `r`'s open questions, a row each: to whom, and their first line.
fn asked_lines(r: &TaskRow, snap: &Snapshot, room: usize) -> Vec<Line<'static>> {
    snap.questions
        .iter()
        .filter(|q| q.task == r.id || q.about.as_deref() == Some(r.id.as_str()))
        .map(|q| {
            let to = if q.to_owner {
                "to you"
            } else {
                "to its sous-chef"
            };
            row(
                "asked",
                vec![
                    Span::from(format!("Q{} ", q.n)).fg(ASK).bold(),
                    Span::from(q.text.lines().next().unwrap_or_default().to_owned()),
                ],
                vec![Span::styled(to, quiet())],
                room,
            )
        })
        .collect()
}

/// `line` cut to `room` columns: its spans kept while they fit, the last
/// one cut with an ellipsis.
fn fit_line(line: Line<'static>, room: usize) -> Line<'static> {
    if line.width() <= room {
        return line;
    }
    let mut spans = Vec::new();
    let mut used = 0;
    for s in line.spans {
        let w = s.width();
        if used + w > room {
            spans.push(Span::styled(
                cut(&s.content, room.saturating_sub(used)),
                s.style,
            ));
            break;
        }
        used += w;
        spans.push(s);
    }
    Line::from(spans)
}

/// What it runs now: the commands its hooks logged, else whether its
/// agent works or idles; then its busy processes.
fn doing_lines(d: &Detail, now: &str, room: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (i, run) in d.runs.iter().rev().take(3).enumerate() {
        let what = if run.description.is_empty() {
            crate::board_detail::plain_command(&run.command)
        } else {
            run.description.clone()
        };
        // Records from before kitchn redacted them still show none.
        let what = kitchn_core::redact(&what)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(row(
            if i == 0 { "running" } else { "" },
            vec![Span::from(what)],
            vec![Span::styled(age(&run.started_at, now), quiet())],
            room,
        ));
    }
    // A dead agent's subagents never said they ended: shown only while it lives.
    if let Some((count, kinds)) =
        crate::board_detail::helpers_line(&d.helpers).filter(|_| d.state.is_live() && d.tab_open)
    {
        lines.push(row(
            "helpers",
            vec![Span::from(count)],
            vec![Span::styled(kinds, quiet())],
            room,
        ));
    }
    if d.runs.is_empty() && d.state.is_live() {
        let doing = if !d.tab_open {
            Span::styled("its tab is closed", quiet())
        } else if d.mid_turn {
            Span::from("working")
        } else {
            Span::from("idle at its prompt").fg(ASK)
        };
        lines.push(row("doing", vec![doing], Vec::new(), room));
    }
    let mut busy: Vec<&crate::procs::Proc> = d.busy.iter().collect();
    busy.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
    for (i, p) in busy.iter().take(3).enumerate() {
        lines.push(row(
            if i == 0 { "busy" } else { "" },
            vec![
                Span::from(format!("{:>3.0}% ", p.cpu)).fg(BUSY),
                Span::from(p.program().to_owned()),
            ],
            vec![Span::styled(
                format!("pid {} · {}", p.pid, p.running_for()),
                quiet(),
            )],
            room,
        ));
    }
    if let Some(time) = &d.time {
        lines.push(row(
            "time",
            vec![Span::from(time.clone())],
            Vec::new(),
            room,
        ));
    }
    lines
}

/// Report, inspection, pull request, branch and commits.
fn result_lines(r: &TaskRow, read: Option<&Detail>, room: usize) -> Vec<Line<'static>> {
    let mut lines = report_lines(r, read, room);
    if let Some(pr) = read.and_then(|d| d.pr.as_ref()) {
        lines.extend(pr_lines(pr, room));
    }
    lines.extend(branch_lines(r, read, room));
    lines
}

/// The report and the inspection's verdict.
fn report_lines(r: &TaskRow, read: Option<&Detail>, room: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    match read.and_then(|d| d.report.as_ref()) {
        Some(rep) => {
            let outcome = rep.outcome.clone().unwrap_or_else(|| "written".into());
            let tail = match &rep.head {
                Some(h) => format!("at {h} · {} lines", rep.lines),
                None => format!("{} lines", rep.lines),
            };
            lines.push(row(
                "report",
                vec![Span::from(outcome).fg(rep.color()).bold()],
                vec![Span::styled(tail, quiet())],
                room,
            ));
            for g in &rep.gist {
                lines.push(row("", vec![Span::from(g.clone())], Vec::new(), room));
            }
        }
        None if r.is_cook && read.is_some() => lines.push(row(
            "report",
            vec![Span::styled("not written yet", quiet())],
            Vec::new(),
            room,
        )),
        None => {
            if let Some(o) = &r.outcome {
                lines.push(row(
                    if r.is_cook { "report" } else { "result" },
                    vec![Span::from(o.clone())],
                    Vec::new(),
                    room,
                ));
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
            Vec::new(),
            room,
        ));
    }
    lines
}

/// What a cook is stacked on, and a rebase its stack still asks for.
fn stack_lines(meta: &kitchn_core::TaskMeta, room: usize) -> Vec<Line<'static>> {
    crate::stack::marks(meta)
        .into_iter()
        .map(|mark| row("", vec![Span::from(mark).fg(ACCENT)], Vec::new(), room))
        .collect()
}

/// The branch, its size, what it is stacked on, what it waits on, its
/// commits and checkpoint.
fn branch_lines(r: &TaskRow, read: Option<&Detail>, room: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(b) = &r.branch {
        let size = read
            .and_then(|d| d.diff)
            .map_or_default(|(add, del, files)| {
                vec![Span::styled(
                    format!("+{add} −{del} in {files} file{}", look::plural(files)),
                    quiet(),
                )]
            });
        lines.push(row("branch", vec![Span::from(b.clone())], size, room));
    }
    lines.extend(read.map_or_default(|d| stack_lines(&d.meta, room)));
    match r.waiting {
        Some(Waiting::Push(n)) => lines.push(row(
            "",
            vec![Span::from(format!("{n} commit{} not pushed yet", look::plural(n))).fg(ASK)],
            Vec::new(),
            room,
        )),
        Some(Waiting::Pr) => lines.push(row(
            "",
            vec![Span::from("no pull request yet").fg(ASK)],
            Vec::new(),
            room,
        )),
        Some(Waiting::Job) => {
            lines.push(row("", vec![Span::from(r.stage.clone())], Vec::new(), room));
        }
        Some(Waiting::Unreadable) => lines.push(row(
            "",
            vec![Span::from("branch unreadable").fg(BAD)],
            Vec::new(),
            room,
        )),
        // Its report's line says so.
        Some(Waiting::Blocked) | None => {}
    }
    let commits = read.map_or_default(|d| d.commits.as_slice());
    for (i, (hash, subject)) in commits.iter().enumerate().take(4) {
        lines.push(row(
            if i == 0 { "commits" } else { "" },
            vec![
                Span::styled(format!("{hash} "), quiet()),
                Span::from(subject.clone()),
            ],
            Vec::new(),
            room,
        ));
    }
    if commits.len() > 4 {
        lines.push(row(
            "",
            vec![Span::styled(
                format!("… {} more", commits.len() - 4),
                quiet(),
            )],
            Vec::new(),
            room,
        ));
    }
    if let Some(a) = read.and_then(|d| d.feed.iter().rev().find(|a| a.head.is_some())) {
        let dirty = if a.dirty {
            " + uncommitted changes"
        } else {
            ""
        };
        lines.push(row(
            "checkpoint",
            vec![Span::from(format!(
                "{}{dirty}",
                a.head.clone().unwrap_or_default()
            ))],
            Vec::new(),
            room,
        ));
    }
    lines
}

/// The pull request: state and review, checks, failing checks, conflicts.
fn pr_lines(pr: &crate::ci::PrInfo, room: usize) -> Vec<Line<'static>> {
    let review = pr.review.to_lowercase().replace('_', " ");
    let mut value = vec![
        Span::from(format!("#{} ", pr.number)).bold(),
        Span::from(pr.state.to_lowercase()),
    ];
    if !review.is_empty() {
        value.push(Span::from(format!(" · {review}")));
    }
    let mut checks = vec![Span::from(format!("{} ✓", pr.passed)).fg(GOOD)];
    if pr.running > 0 {
        checks.push(Span::from(format!(" {} running", pr.running)).fg(BUSY));
    }
    if !pr.failed.is_empty() {
        checks.push(Span::from(format!(" {} ✗", pr.failed.len())).fg(BAD));
    }
    let mut lines = vec![row("PR", value, checks, room)];
    for (name, _) in pr.failed.iter().take(3) {
        lines.push(row(
            "",
            vec![Span::from("✗ ").fg(BAD), Span::from(name.clone())],
            Vec::new(),
            room,
        ));
    }
    if pr.mergeable == "CONFLICTING" && pr.state != "MERGED" {
        lines.push(row(
            "",
            vec![Span::from("conflicts with its base").fg(BAD)],
            Vec::new(),
            room,
        ));
    }
    lines
}

/// Answered questions, then the activity, newest first.
fn history_lines(
    r: &TaskRow,
    read: Option<&Detail>,
    snap: &Snapshot,
    now: &str,
    room: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for q in snap
        .answered
        .iter()
        .filter(|q| q.task == r.id || q.about.as_deref() == Some(r.id.as_str()))
    {
        let answer = q.answer.as_ref().map_or_default(|a| a.text.clone());
        let answer_room = room.saturating_sub(LABEL) / 2;
        lines.push(row(
            "answered",
            vec![
                Span::styled(format!("Q{} ", q.n), quiet()),
                Span::styled(
                    q.text.lines().next().unwrap_or_default().to_owned(),
                    quiet(),
                ),
            ],
            vec![Span::from(format!("→ {}", cut(&answer, answer_room))).fg(GOOD)],
            room,
        ));
    }
    let feed = read.map_or_default(|d| d.feed.as_slice());
    if !feed.is_empty() {
        lines.push(Line::default());
    }
    for (i, a) in feed.iter().rev().enumerate().take(8) {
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
                Span::from(crate::board_detail::without_tag(&a.text).to_owned()),
            ],
            Vec::new(),
            room,
        ));
    }
    if read.is_some() && feed.is_empty() && r.ping.is_none() {
        lines.push(row(
            "activity",
            vec![Span::styled("nothing heard yet", quiet())],
            Vec::new(),
            room,
        ));
    }
    lines
}

/// The Tasks view with no task and no question: what to do next, with
/// the key for it; or why the tasks could not be read.
fn empty(app: &App, snap: &Snapshot, frame: &mut Frame, body: Rect) {
    let room = usize::from(body.width.saturating_sub(4));
    // Wrapped, never cut: a phone is narrow and the hint is the way on.
    let quiet_rows = |text: &str| {
        look::wrapped(text, room)
            .into_iter()
            .map(|row| Line::from(Span::styled(row, quiet())))
            .collect::<Vec<_>>()
    };
    let lines = if let Some(e) = snap.errors.first() {
        let mut lines = vec![Line::from("Tasks could not be read.").bold().fg(BAD)];
        lines.extend(quiet_rows(e));
        lines
    } else if app.project.is_none() {
        let mut lines = vec![
            Line::from("Nothing needs you and nothing is cooking.").bold(),
            Line::default(),
        ];
        lines.extend(quiet_rows(super::NEEDS_PROJECT));
        lines
    } else {
        let mut lines = vec![
            Line::from("Nothing needs you and nothing is cooking.").bold(),
            Line::default(),
            Line::from(vec![
                Span::from("n").fg(ACCENT).bold(),
                Span::styled("  cook an issue or a written task", quiet()),
            ]),
        ];
        if let Some(ready) = app.issues.ready() {
            lines.push(Line::from(vec![
                Span::from("]").fg(ACCENT).bold(),
                Span::styled(format!("  Issues: {ready} ready to cook"), quiet()),
            ]));
        }
        lines
    };
    frame.render_widget(Paragraph::new(lines), look::inset(body, 2));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wide pane's detail and a phone's.
    const ROOMS: [usize; 2] = [120, 44];

    /// The rows of each demo task's detail below its title and pipeline,
    /// blank ones left out, with its latest activity a checkpoint.
    fn detail_rows(room: usize) -> Vec<Line<'static>> {
        let house = super::super::demo::house();
        let mut rows = Vec::new();
        for r in &house.snap.tasks {
            let mut read = house
                .detail(&r.id)
                .unwrap_or_else(|| unreachable!("the demo has {}", r.id));
            if let Some(last) = read.feed.last_mut() {
                last.head = Some("2831b96".into());
            }
            let lines = task_lines(r, Some(&read), &house.snap, "2026-12-18T15:00:00Z", room);
            rows.extend(lines.into_iter().skip(3).filter(|l| l.width() > 0));
        }
        rows
    }

    #[test]
    fn a_space_parts_the_checkpoint_label_from_its_value() {
        for room in ROOMS {
            let rows = detail_rows(room);
            let shown: Vec<String> = rows
                .iter()
                .map(|l| l.to_string().trim_end().to_owned())
                .filter(|l| l.starts_with("checkpoint"))
                .collect();
            assert!(!shown.is_empty(), "no checkpoint row at {room}");
            for line in shown {
                assert_eq!(line, "checkpoint 2831b96", "at {room}");
            }
        }
    }

    #[test]
    fn every_value_of_a_detail_starts_in_one_column_after_a_space() {
        for room in ROOMS {
            let mut labels = std::collections::BTreeSet::new();
            for line in detail_rows(room) {
                let label = line.spans.first().map_or("", |s| s.content.as_ref());
                assert_eq!(label.chars().count(), 11, "{line} at {room}");
                assert!(label.ends_with(' '), "{line} at {room}");
                assert!(line.width() <= room, "{line} at {room}");
                labels.insert(label.trim_end().to_owned());
            }
            // The longest labels are among them, and a row with none.
            for label in ["", "answered", "checkpoint", "inspected"] {
                assert!(labels.contains(label), "no {label:?} row at {room}");
            }
        }
    }

    #[test]
    fn a_label_wider_than_its_column_still_keeps_a_space() {
        let line = row("a longer label", vec![Span::from("value")], Vec::new(), 44);
        assert_eq!(line.to_string().trim_end(), "a longer label value");
    }

    #[test]
    fn the_branch_rows_say_what_a_cook_is_stacked_on() {
        let mut meta = super::super::demo::house()
            .detail("acme-i37")
            .unwrap_or_else(|| unreachable!("the demo has acme-i37"))
            .meta;
        let shown = |m: &kitchn_core::TaskMeta| -> Vec<String> {
            stack_lines(m, 80)
                .iter()
                .map(|l| l.to_string().trim().to_owned())
                .collect()
        };
        assert_eq!(shown(&meta), [] as [String; 0]);
        meta.extra.extend([
            (
                crate::stack::STACK_ON.to_owned(),
                serde_json::json!({"pr": 7, "branch": "dana/lower"}),
            ),
            ("base".to_owned(), "origin/dana/lower".into()),
            (crate::stack::OWN_FROM.to_owned(), "abc".into()),
        ]);
        assert_eq!(
            shown(&meta),
            ["stacked on #7", "to rebase onto origin/dana/lower"]
        );
    }
}
