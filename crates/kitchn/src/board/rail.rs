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
use kitchn_core::TaskState;

use crate::board_detail::Detail;

/// The width of a detail row's label.
const LABEL: usize = 10;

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
    match app.view {
        View::Tasks => tasks(app, frame, body, &now),
        View::Issues => app.issues.draw(frame, body, app.project.is_some()),
        View::Questions => match &app.snap {
            Some(s) => {
                let shown = app.inbox.shown(&s.questions, &s.answered);
                let others = if app.inbox.history {
                    s.questions.len()
                } else {
                    s.answered.len()
                };
                app.inbox.draw(frame, body, shown, others, &now);
            }
            None => quiet_text(frame, body, "reading questions…"),
        },
        View::Jobs => match &app.snap {
            Some(s) => super::jobs::draw(frame, look::inset(body, 1), &s.jobs, &now),
            None => quiet_text(frame, body, "reading jobs…"),
        },
        View::Memory => app.memory.draw(frame, look::inset(body, 1)),
        View::Setup => match &app.setup {
            Some(form) => form.draw_board(frame, body),
            None => quiet_text(frame, body, "reading settings and GitHub accounts…"),
        },
    }
    draw_status(app, frame, status, status_lines);
    let keys = bar_keys(app, phone);
    let key_rows = crate::board_keys::rows(&keys, room, usize::from(bar.height));
    draw_keys(app, frame, bar, &keys, &key_rows, room);
    crate::board_keys::rows(&keys, room, most).len()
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

/// A view's tab: its name and its count (Tasks: the open ones, settled
/// aside; Issues: ready ones; Questions: open ones; Memory: proposals and
/// drafts), the shown one in the accent. `short` names it in a few
/// letters, for a phone.
fn view_tab(app: &App, view: View, short: bool) -> Vec<Span<'static>> {
    let snap = app.snap.as_ref();
    let on = app.view == view;
    let name = Span::from(format!(
        " {} ",
        if short { view.short() } else { view.name() }
    ));
    let mut label = vec![if on {
        name.fg(ACCENT).bold().underlined()
    } else {
        name
    }];
    let count = |n: usize, color| (n > 0).then(|| Span::from(format!("{n} ")).fg(color).bold());
    match view {
        // The open tasks: settled ones wait behind `f`.
        View::Tasks => label.extend(count(
            snap.map_or(0, Snapshot::open_count),
            ratatui::style::Color::Reset,
        )),
        // Not read yet is not zero.
        View::Issues if app.issues.loading() => label.push(Span::from("… ").dim()),
        // A failed or partial read is never a count.
        View::Issues if app.issues.failed() => label.push(Span::from("! ").fg(BAD).bold()),
        View::Issues => label.extend(count(app.issues.ready().unwrap_or(0), GOOD)),
        View::Questions => label.extend(count(snap.map_or(0, |s| s.questions.len()), ASK)),
        // The running jobs, in the asking colour when one has gone quiet.
        View::Jobs => {
            let jobs = snap.map_or(&[][..], |s| s.jobs.as_slice());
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
            label.push(
                Span::from(if short { "! " } else { "over cap " })
                    .fg(BAD)
                    .bold(),
            );
        }
        View::Memory => label.extend(count(app.memory.pending(), ASK)),
        View::Setup => {}
    }
    label
}

/// The width of some spans.
fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// The board's name: ` kitchn acme`.
fn board_name(app: &App) -> Vec<Span<'static>> {
    vec![
        Span::from(" kitchn ").bold(),
        Span::from(app.title.clone()).fg(ACCENT).bold(),
    ]
}

/// How the header lays out at a width.
pub(super) struct HeadPlan {
    /// The views' tabs, by row; one row on the board's own line when
    /// `stacked` is false.
    pub(super) rows: Vec<Vec<(View, Vec<Span<'static>>)>>,
    /// The views have rows of their own above the board's name: the line
    /// was too narrow for both.
    pub(super) stacked: bool,
}

impl HeadPlan {
    /// The header's rows, its rule under them included.
    fn height(&self) -> u16 {
        let rows = if self.stacked {
            self.rows.len().saturating_add(1)
        } else {
            1
        };
        u16::try_from(rows.saturating_add(1)).unwrap_or(u16::MAX)
    }
}

/// The header at `width` columns: the board's name and every view on one
/// line when they fit; else the views on rows of their own (short names
/// when the full ones do not fit one row), the name under them. A view is
/// never off-screen.
pub(super) fn head_plan(app: &App, width: u16) -> HeadPlan {
    let width = usize::from(width);
    let tabs = |short| {
        View::ALL
            .into_iter()
            .map(|v| (v, view_tab(app, v, short)))
            .collect::<Vec<_>>()
    };
    let full = tabs(false);
    let full_w: usize = full.iter().map(|(_, t)| spans_width(t)).sum();
    if spans_width(&board_name(app)) + 3 + full_w <= width {
        return HeadPlan {
            rows: vec![full],
            stacked: false,
        };
    }
    let tabs = if full_w <= width { full } else { tabs(true) };
    let mut rows: Vec<Vec<(View, Vec<Span<'static>>)>> = Vec::new();
    let mut used = 0;
    for (view, tab) in tabs {
        let w = spans_width(&tab);
        match rows.last_mut() {
            Some(row) if used + w <= width => {
                row.push((view, tab));
                used += w;
            }
            Some(_) | None => {
                rows.push(vec![(view, tab)]);
                used = w;
            }
        }
    }
    HeadPlan {
        rows,
        stacked: true,
    }
}

/// The header: the board, the views with their counts, then the
/// sous-chefs, usage at its tightest, disk and the read's age, against the
/// right edge. Each view's place is kept for clicks.
fn draw_head(app: &App, frame: &mut Frame, area: Rect, plan: &HeadPlan) {
    let width = usize::from(area.width);
    let mut lines = Vec::new();
    let mut hits = Vec::new();
    let mut name = board_name(app);
    let (first_x, first_y) = if plan.stacked {
        (area.x, area.y)
    } else {
        name.push(Span::raw("   "));
        let used = u16::try_from(spans_width(&name)).unwrap_or(u16::MAX);
        (area.x.saturating_add(used), area.y)
    };
    let mut tab_rows = Vec::new();
    for (r, row) in plan.rows.iter().enumerate() {
        let y = first_y.saturating_add(u16::try_from(r).unwrap_or(u16::MAX));
        let mut x = first_x;
        let mut spans = Vec::new();
        for (view, tab) in row {
            let w = u16::try_from(spans_width(tab)).unwrap_or(u16::MAX);
            hits.push((Rect::new(x, y, w, 1), Hit::View(*view)));
            x = x.saturating_add(w);
            spans.extend(tab.iter().cloned());
        }
        tab_rows.push(spans);
    }
    app.hits.borrow_mut().extend(hits);
    let mut left = name;
    if plan.stacked {
        lines.extend(tab_rows.into_iter().map(Line::from));
    } else {
        left.extend(tab_rows.into_iter().flatten());
    }
    let right = app
        .snap
        .as_ref()
        .map(|s| head_right(app, s, width.saturating_sub(spans_width(&left) + 2)))
        .unwrap_or_default();
    lines.push(spread(left, right, width));
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(quiet()),
        ),
        area,
    );
}

/// The header's right side in at most `room` columns: the sous-chefs by
/// name or as dots, usage in full or each agent's tightest window, disk,
/// the read's age, unreadable tasks.
fn head_right(app: &App, snap: &Snapshot, room: usize) -> Vec<Span<'static>> {
    let named = snap
        .sous
        .iter()
        .map(|s| {
            let fresh = if s.fresh { " fresh" } else { "" };
            format!("{} {}{fresh}", if s.alive { "●" } else { "○" }, s.name)
        })
        .collect::<Vec<_>>()
        .join(" ");
    let dots: String = snap
        .sous
        .iter()
        .map(|s| if s.alive { "●" } else { "○" })
        .collect();
    let unreadable = if snap.errors.is_empty() {
        String::new()
    } else {
        format!("  {} unreadable", snap.errors.len())
    };
    // The demo's read never ages.
    let ago = match (app.at, &app.demo) {
        (Some(t), None) => format!(" · read {}s ago", t.elapsed().as_secs()),
        (Some(_) | None, _) => String::new(),
    };
    let usage = tight_usage(snap);
    let usage_w: usize = usage.iter().map(Span::width).sum();
    let options = [
        (named.clone(), format!("   {} free{ago} ", snap.free)),
        (named, format!("  {} free ", snap.free)),
        (format!("sous {dots}"), format!("  {} ", snap.free)),
    ];
    let (sous, tail) = options
        .iter()
        .find(|(s, t)| look::width(s) + 3 + usage_w + look::width(t) + unreadable.len() <= room)
        .or(options.last())
        .cloned()
        .unwrap_or_default();
    let usage_room = room.saturating_sub(look::width(&sous) + look::width(&tail) + 3);
    let full = crate::usage::line(
        &snap.usage,
        u16::try_from(usage_room).unwrap_or(0),
        app.zone,
    );
    let mut right = vec![Span::from(sous).fg(GOOD), Span::raw("   ")];
    if full.width() <= usage_room && full.width() > usage_w {
        right.extend(full.spans);
    } else if usage_w <= usage_room {
        right.extend(usage);
    }
    if !unreadable.is_empty() {
        right.push(Span::from(unreadable).fg(BAD).bold());
    }
    right.push(Span::styled(tail, quiet()));
    let w: usize = right.iter().map(Span::width).sum();
    if w > room {
        // Not even dots and disk fit: the views keep the line.
        return Vec::new();
    }
    right
}

/// Each agent's tightest window, its percent alone: `claude 87%  codex 96%`.
fn tight_usage(snap: &Snapshot) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for r in &snap.usage {
        let used = r.windows.iter().map(|w| w.used_percent).fold(0.0, f64::max);
        let color = if used >= 95.0 {
            BAD
        } else if used >= 80.0 {
            ASK
        } else {
            ratatui::style::Color::Reset
        };
        spans.push(Span::styled(format!("{} ", r.provider), quiet()));
        spans.push(Span::from(format!("{used:.0}%  ")).fg(color).bold());
    }
    spans
}

/// Most rows a message takes on the status line; the rest is cut.
const STATUS_ROWS: usize = 3;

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
    if app.searching {
        let prompt = Span::from(" search › ").fg(ACCENT).bold();
        let cursor = Span::styled("▏", quiet());
        return typed_rows(&prompt, &app.query, Some(&cursor), room, rows);
    }
    if app.message.is_empty() {
        return vec![Line::default()];
    }
    let failed = ["not ", "can't ", "no "]
        .iter()
        .any(|p| app.message.starts_with(p));
    let mut rows = look::wrapped(&app.message, room);
    if rows.len() > STATUS_ROWS {
        rows.truncate(STATUS_ROWS);
        if let Some(last) = rows.last_mut() {
            *last = cut(&format!("{last} …"), room);
        }
    }
    rows.into_iter()
        .map(|row| {
            let text = Span::from(format!(" {row}"));
            Line::from(if failed { text.fg(BAD) } else { text })
        })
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
    detail(app, snap, current, frame, panes.detail, now);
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
                Lane::Settled => "  nothing settled",
                Lane::Parked => "  nothing parked",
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

/// A labelled row of the detail: the label quiet, the value cut to the
/// room left, `tail` against the edge.
fn row(
    label: &str,
    value: Vec<Span<'static>>,
    tail: Vec<Span<'static>>,
    room: usize,
) -> Line<'static> {
    let mut left = vec![Span::styled(format!("{label:<LABEL$}"), quiet())];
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
        .map(|h| format!(" · heard {} ago", age(h, now)))
        .unwrap_or_default();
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
            vec![Span::from(cause.clone()).fg(BAD)],
            Vec::new(),
            room,
        ));
    }
    for q in snap
        .questions
        .iter()
        .filter(|q| q.task == r.id || q.about.as_deref() == Some(r.id.as_str()))
    {
        let to = if q.to_owner {
            "to you"
        } else {
            "to its sous-chef"
        };
        lines.push(row(
            "asked",
            vec![
                Span::from(format!("Q{} ", q.n)).fg(ASK).bold(),
                Span::from(q.text.lines().next().unwrap_or_default().to_owned()),
            ],
            vec![Span::styled(to, quiet())],
            room,
        ));
    }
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
        let what = what.split_whitespace().collect::<Vec<_>>().join(" ");
        lines.push(row(
            if i == 0 { "running" } else { "" },
            vec![Span::from(what)],
            vec![Span::styled(age(&run.started_at, now), quiet())],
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

/// The branch, its size, what it waits on, its commits and checkpoint.
fn branch_lines(r: &TaskRow, read: Option<&Detail>, room: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(b) = &r.branch {
        let size = read
            .and_then(|d| d.diff)
            .map(|(add, del, files)| {
                vec![Span::styled(
                    format!("+{add} −{del} in {files} file{}", look::plural(files)),
                    quiet(),
                )]
            })
            .unwrap_or_default();
        lines.push(row("branch", vec![Span::from(b.clone())], size, room));
    }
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
        Some(Waiting::Unreadable) => lines.push(row(
            "",
            vec![Span::from("branch unreadable").fg(BAD)],
            Vec::new(),
            room,
        )),
        None => {}
    }
    let commits = read.map(|d| d.commits.as_slice()).unwrap_or_default();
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
        let answer = q
            .answer
            .as_ref()
            .map(|a| a.text.clone())
            .unwrap_or_default();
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
    let feed = read.map(|d| d.feed.as_slice()).unwrap_or_default();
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
