//! The board's To-do tab: the to-dos (`kitchn todo`), the owner's before
//! the sous-chef's, each side's soonest due first. Each row has whose it
//! is, when it is due and what to do; the selected one shows its whole
//! text, its number, the task it is about and who added it. `x` ticks it,
//! `s` asks the sous-chef to do it, `a` adds one, `h` shows the done ones.

use std::cell::{Cell, RefCell};
use std::sync::mpsc;

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::look::{self, ACCENT, ASK, BAD, cut, quiet};
use crate::board_keys::{Mode, TodoSel};
use crate::todo::{Act, Side, TodoId, TodoRow, due_text};

/// The width of the column saying whose a to-do is: "sous-chef" and a gap.
const WHOSE: usize = 11;

/// The width of the due column: "overdue 23h" and a gap.
const DUE: usize = 13;

/// Whether `row` is open and past its due time at `now`.
pub(super) fn overdue(row: &TodoRow, now: u64) -> bool {
    row.todo.open()
        && row
            .todo
            .due
            .as_deref()
            .and_then(crate::util::unix_from_utc)
            .is_some_and(|at| at < now)
}

/// What a key on the tab asks of the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Asked {
    /// Nothing more.
    None,
    /// Leave the board.
    Quit,
    /// Read everything again.
    Refresh,
    /// Say this on the status line.
    Say(String),
    /// Do this to the to-dos of this project.
    Act { project: String, act: Act },
}

/// The tab: which to-do is selected, whether the done ones show, and the
/// to-do being typed.
#[derive(Default)]
pub(super) struct TodoTab {
    /// The selected to-do, so a list read again keeps it selected.
    selected: Option<(String, TodoId)>,
    /// Its place on the list: what is selected once it is gone.
    at: usize,
    /// How many of the selected one's rows are scrolled past, when it is
    /// taller than the pane.
    scroll: usize,
    /// How many of its rows the last frame could not show at once.
    over: Cell<usize>,
    /// The done ones show too (`h`).
    done: bool,
    /// The to-do being typed (`a`), when the line is open.
    draft: Option<String>,
    /// What was asked last, until its outcome comes.
    running: Option<mpsc::Receiver<String>>,
    /// Where the last frame put each row, for taps.
    hits: RefCell<Vec<(Rect, usize)>>,
}

impl TodoTab {
    /// The rows the tab lists.
    fn shown<'a>(&self, rows: &'a [TodoRow]) -> Vec<&'a TodoRow> {
        rows.iter().filter(|r| self.done || r.todo.open()).collect()
    }

    /// After the list changed: the same to-do stays selected where it still
    /// shows, else the one now in its place.
    pub(super) fn settle(&mut self, rows: &[TodoRow]) {
        let shown = self.shown(rows);
        let at = self
            .selected
            .as_ref()
            .and_then(|(project, id)| {
                shown
                    .iter()
                    .position(|r| r.todo.id == *id && r.project == *project)
            })
            .unwrap_or(self.at)
            .min(shown.len().saturating_sub(1));
        self.at = at;
        let selected = shown.get(at).map(|r| (r.project.clone(), r.todo.id));
        if selected != self.selected {
            self.scroll = 0;
        }
        self.selected = selected;
    }

    /// Selects the row at `at`, kept on the list.
    fn select(&mut self, at: usize, rows: &[TodoRow]) {
        self.selected = None;
        self.at = at;
        self.settle(rows);
    }

    /// ↓ (or ↑): through the selected one while it is taller than the pane,
    /// then to the next.
    fn step(&mut self, down: bool, rows: &[TodoRow]) {
        // A pane grown since may leave less to scroll.
        let scroll = self.scroll.min(self.over.get());
        if down && scroll < self.over.get() {
            self.scroll = scroll + 1;
        } else if !down && scroll > 0 {
            self.scroll = scroll - 1;
        } else {
            let at = if down {
                self.at.saturating_add(1)
            } else {
                self.at.saturating_sub(1)
            };
            let before = (self.at, scroll);
            self.select(at, rows);
            if self.at == before.0 {
                self.scroll = before.1;
            } else {
                // Known once the new one is drawn.
                self.over.set(0);
            }
        }
    }

    /// The to-do being typed, if the line is open.
    pub(super) fn draft(&self) -> Option<&str> {
        self.draft.as_deref()
    }

    /// Closes the line being typed.
    pub(super) fn cancel(&mut self) {
        self.draft = None;
    }

    /// Whether an outcome is still to come, to poll faster.
    pub(super) const fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// Waits for the outcome of what was asked.
    pub(super) fn wait_for(&mut self, outcome: mpsc::Receiver<String>) {
        self.running = Some(outcome);
    }

    /// The outcome of what was asked, once it comes.
    pub(super) fn receive(&mut self) -> Option<String> {
        let got = self.running.as_ref()?.try_recv();
        match got {
            Ok(said) => {
                self.running = None;
                Some(said)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.running = None;
                Some("not known: the to-do command stopped without an answer".into())
            }
        }
    }

    /// What the tab's keys act on. `project`: the board shows one.
    pub(super) fn mode(&self, rows: &[TodoRow], project: bool) -> Mode {
        if self.draft.is_some() {
            return Mode::NewTodo;
        }
        let shown = self.shown(rows);
        Mode::Todo {
            project,
            moves: shown.len() > 1 || self.over.get() > 0,
            selected: shown.get(self.at).map(|r| {
                if r.todo.open() {
                    TodoSel::Open
                } else {
                    TodoSel::Done
                }
            }),
            done: if self.done {
                Some(true)
            } else {
                rows.iter().any(|r| !r.todo.open()).then_some(false)
            },
        }
    }

    /// A key on the tab, over `rows`; `project` is the board's, when it
    /// shows one.
    pub(super) fn key(&mut self, code: KeyCode, rows: &[TodoRow], project: Option<&str>) -> Asked {
        if self.draft.is_some() {
            return self.draft_key(code, project);
        }
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return Asked::Quit,
            KeyCode::Char('r') => return Asked::Refresh,
            KeyCode::Down | KeyCode::Char('j') => self.step(true, rows),
            KeyCode::Up | KeyCode::Char('k') => self.step(false, rows),
            KeyCode::Char('h') => {
                self.done = !self.done;
                self.settle(rows);
            }
            KeyCode::Char('a') if project.is_some() => self.draft = Some(String::new()),
            KeyCode::Char('a') => {
                return Asked::Say(
                    "open a project's board to add a to-do: kitchn board <project>".into(),
                );
            }
            KeyCode::Char('x') => return self.act(rows, Act::Done),
            KeyCode::Char('s') => return self.act(rows, Act::Ask),
            _ => {}
        }
        Asked::None
    }

    /// Asks for `act` on the selected to-do, one at a time.
    fn act(&self, rows: &[TodoRow], act: impl FnOnce(TodoId) -> Act) -> Asked {
        let shown = self.shown(rows);
        let Some(row) = shown.get(self.at) else {
            return Asked::None;
        };
        if self.busy() {
            return Asked::Say(BUSY.into());
        }
        if !row.todo.open() {
            return Asked::Say(format!("to-do {} is done already", row.todo.id));
        }
        Asked::Act {
            project: row.project.clone(),
            act: act(row.todo.id),
        }
    }

    /// A key while a to-do is typed: Enter adds it, Esc cancels. A text
    /// that is refused stays, to be put right.
    fn draft_key(&mut self, code: KeyCode, project: Option<&str>) -> Asked {
        let (Some(draft), Some(project)) = (self.draft.as_mut(), project) else {
            return Asked::None;
        };
        match code {
            KeyCode::Esc => self.draft = None,
            KeyCode::Backspace => {
                draft.pop();
            }
            KeyCode::Char(c) => draft.push(c),
            KeyCode::Enter if draft.trim().is_empty() => {}
            KeyCode::Enter if self.running.is_some() => return Asked::Say(BUSY.into()),
            KeyCode::Enter => match crate::todo::clean_text(draft) {
                Ok(text) => {
                    self.draft = None;
                    return Asked::Act {
                        project: project.to_owned(),
                        act: Act::Add(text),
                    };
                }
                Err(e) => return Asked::Say(format!("not added: {e:#}")),
            },
            _ => {}
        }
        Asked::None
    }

    /// A tap at a cell: selects the to-do drawn there and does nothing
    /// more.
    pub(super) fn tap(&mut self, column: u16, row: u16, rows: &[TodoRow]) {
        let at = Position::new(column, row);
        let hit = self
            .hits
            .borrow()
            .iter()
            .find(|(r, _)| r.contains(at))
            .map(|(_, i)| *i);
        if let Some(i) = hit {
            self.select(i, rows);
        }
    }

    /// The tab's lines for `rows` in `room` columns and `height` rows, each
    /// with the place of the to-do it belongs to: a heading, the to-dos
    /// around the selected one, and a line on what does not show.
    fn lines(
        &self,
        rows: &[TodoRow],
        all: bool,
        now: u64,
        room: usize,
        height: usize,
    ) -> Vec<(Option<usize>, Line<'static>)> {
        let shown = self.shown(rows);
        let mut blocks: Vec<Vec<Line<'static>>> = shown
            .iter()
            .enumerate()
            .map(|(i, r)| block(r, i == self.at, all, now, room))
            .collect();
        let mut out = vec![(None, heading(rows, room))];
        if blocks.is_empty() {
            let text = if all {
                "nothing to do"
            } else {
                "nothing to do: a adds a to-do"
            };
            out.push((None, Line::from(Span::styled(cut(text, room), quiet()))));
        }
        let hidden = rows.len() - shown.len();
        let space = height.saturating_sub(1);
        let total: usize = blocks.iter().map(Vec::len).sum();
        // One line under the list says what does not show.
        let foot = usize::from(hidden > 0 || total > space);
        let room_left = space.saturating_sub(foot);
        let mut rest = 0;
        if let Some(on) = blocks.get_mut(self.at) {
            let over = on.len().saturating_sub(room_left);
            let past = self.scroll.min(over);
            self.over.set(over);
            on.drain(..past);
            rest = over - past;
        }
        let (first, count) = window(&blocks, self.at, room_left);
        let below = blocks.len().saturating_sub(first + count);
        for (i, lines) in blocks.into_iter().enumerate().skip(first).take(count) {
            out.extend(lines.into_iter().map(|l| (Some(i), l)));
        }
        // A selected one taller than the pane scrolls with ↑↓.
        out.truncate(height.saturating_sub(foot).max(1));
        let said: Vec<String> = [
            (rest > 0).then(|| format!("↓ {rest} more row{}", look::plural(rest))),
            (first > 0).then(|| format!("{first} above")),
            (below > 0).then(|| format!("{below} below")),
            (hidden > 0).then(|| format!("{hidden} done: h shows")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !said.is_empty() {
            out.push((
                None,
                Line::from(Span::styled(cut(&said.join(" · "), room), quiet())),
            ));
        }
        out
    }

    /// Draws the tab in `area`. `all`: the board shows every project.
    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        rows: &[TodoRow],
        all: bool,
        now: &str,
    ) {
        let now = crate::util::unix_from_utc(now).unwrap_or_default();
        let lines = self.lines(
            rows,
            all,
            now,
            usize::from(area.width),
            usize::from(area.height),
        );
        *self.hits.borrow_mut() = (area.y..area.bottom())
            .zip(&lines)
            .filter_map(|(y, (i, _))| Some((Rect::new(area.x, y, area.width, 1), (*i)?)))
            .collect();
        let text: Vec<Line<'static>> = lines.into_iter().map(|(_, l)| l).collect();
        frame.render_widget(Paragraph::new(text), area);
    }
}

/// What a second action says while the first runs.
const BUSY: &str = "the last to-do command is still running: wait for its answer";

/// Which of `blocks` show in `space` rows so that the one at `at` does: the
/// first and how many. The list moves no further than it must.
fn window(blocks: &[Vec<Line<'_>>], at: usize, space: usize) -> (usize, usize) {
    let mut first = at.min(blocks.len());
    let mut used = blocks.get(at).map_or(0, Vec::len);
    while let Some(above) = first.checked_sub(1).and_then(|i| blocks.get(i)) {
        if used + above.len() > space {
            break;
        }
        used += above.len();
        first -= 1;
    }
    let mut count = blocks.len().min(at + 1).saturating_sub(first);
    while let Some(below) = blocks.get(first + count) {
        if used + below.len() > space {
            break;
        }
        used += below.len();
        count += 1;
    }
    (first, count)
}

/// The heading: how many are open on each side.
fn heading(rows: &[TodoRow], room: usize) -> Line<'static> {
    let open = |side| {
        rows.iter()
            .filter(|r| r.todo.open() && r.todo.side == side)
            .count()
    };
    let mut right = vec![Span::from(format!("{} for you", open(Side::Owner))).fg(ASK)];
    let sous = open(Side::SousChef);
    if sous > 0 {
        right.push(Span::styled(format!(" · {sous} sous-chef"), quiet()));
    }
    look::spread(vec![Span::from("TO DO").fg(ASK).bold()], right, room)
}

/// `text` whole, on rows of at most `room` columns: wrapped at words, a
/// word wider than a row (a link) broken over several.
fn whole(text: &str, room: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    for word in text.split_whitespace() {
        let mut piece = String::new();
        for c in word.chars() {
            if !piece.is_empty()
                && look::width(&piece) + look::width(c.encode_utf8(&mut [0; 4])) > room
            {
                pieces.push(std::mem::take(&mut piece));
            }
            piece.push(c);
        }
        pieces.push(piece);
    }
    look::wrapped(&pieces.join(" "), room)
}

/// When `r` is due, or how long ago it was done; blank without a due time.
fn when(r: &TodoRow, now: u64) -> Span<'static> {
    if let Some(done) = &r.todo.done_at {
        let ago = look::age(done, &crate::util::utc_from_unix(now));
        return Span::styled(format!("done {ago}"), quiet());
    }
    match &r.todo.due {
        Some(d) if overdue(r, now) => Span::from(due_text(d, now)).fg(BAD).bold(),
        Some(d) => Span::from(due_text(d, now)).fg(ASK),
        None => Span::raw(""),
    }
}

/// `span` cut and padded to `width` columns.
fn column(span: &Span<'static>, width: usize) -> Span<'static> {
    let text = cut(&span.content, width);
    let pad = width.saturating_sub(look::width(&text));
    Span::styled(format!("{text}{}", " ".repeat(pad)), span.style)
}

/// One to-do's rows at `room` columns: whose it is, when it is due and its
/// text on one row; on a phone the text goes under the rest. The selected
/// one (`on`) shows its whole text, then its number, the task it is about
/// and who added it. `all`: its project comes before its text. "last
/// handed" leads the open one the sous-chef was handed last.
fn block(r: &TodoRow, on: bool, all: bool, now: u64, room: usize) -> Vec<Line<'static>> {
    let t = &r.todo;
    let phone = room < usize::from(look::PHONE);
    let whose = Span::styled(
        match t.side {
            Side::Owner => "you",
            Side::SousChef => "sous-chef",
        },
        match t.side {
            Side::Owner if t.open() => Style::new(),
            Side::Owner | Side::SousChef => quiet(),
        },
    );
    let handed = if r.last_handed { "last handed · " } else { "" };
    let text = if all {
        format!("{handed}{} · {}", r.project, t.text)
    } else {
        format!("{handed}{}", t.text)
    };
    let style = if on {
        Style::new().fg(ACCENT).bold()
    } else if t.open() {
        Style::new()
    } else {
        quiet()
    };
    let indent = if phone { 1 } else { WHOSE + DUE };
    // Past the marker and the columns.
    let rest = room.saturating_sub(1 + indent).max(1);
    let mut texts = if on {
        whole(&text, rest)
    } else {
        vec![cut(&text, rest)]
    }
    .into_iter()
    .map(|l| Span::styled(l, style));
    let head = [column(&whose, WHOSE), column(&when(r, now), DUE)];
    let mut out = Vec::new();
    let mut first = vec![look::marker(on)];
    first.extend(head);
    if !phone {
        first.extend(texts.next());
    }
    out.push(Line::from(first));
    let under = |span| Line::from(vec![look::marker(on), Span::raw(" ".repeat(indent)), span]);
    out.extend(texts.map(under));
    if on {
        let mut said = vec![format!("#{}", t.id)];
        said.extend(t.about.as_ref().map(|a| format!("about {a}")));
        let ago = look::age(&t.added_at, &crate::util::utc_from_unix(now));
        said.push(format!(
            "added by {} {ago} ago",
            match t.added_by {
                Side::Owner => "you",
                Side::SousChef => "the sous-chef",
            }
        ));
        out.extend(
            whole(&said.join(" · "), rest)
                .into_iter()
                .map(|l| under(Span::styled(l, quiet()))),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::todo::Todo;

    const NOW: u64 = 1_800_000_000;

    fn row(id: u32, side: Side, text: &str, due: Option<u64>, done: bool) -> TodoRow {
        let todo: Todo = serde_json::from_value(serde_json::json!({
            "id": id,
            "for": side,
            "text": text,
            "due": due.map(crate::util::utc_from_unix),
            "addedAt": crate::util::utc_from_unix(NOW - 7_200),
            "addedBy": Side::SousChef,
            "doneAt": done.then(|| crate::util::utc_from_unix(NOW - 1_800)),
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        TodoRow {
            project: "acme".into(),
            todo,
            last_handed: false,
        }
    }

    /// Two of the owner's, one of the sous-chef's and one done.
    fn list() -> Vec<TodoRow> {
        let mut first = row(3, Side::Owner, "renew acme.dev", Some(NOW - 7_200), false);
        first.todo.about = kitchn_core::TaskId::new("acme-i37").ok();
        vec![
            first,
            row(4, Side::Owner, "sign in to the registry", None, false),
            row(
                5,
                Side::SousChef,
                "file the login issue",
                Some(NOW + 10_800),
                false,
            ),
            row(2, Side::Owner, "rotate the key", None, true),
        ]
    }

    fn tab(rows: &[TodoRow]) -> TodoTab {
        let mut tab = TodoTab::default();
        tab.settle(rows);
        tab
    }

    fn text(tab: &TodoTab, rows: &[TodoRow], all: bool, room: usize, height: usize) -> Vec<String> {
        tab.lines(rows, all, NOW, room, height)
            .iter()
            .map(|(_, l)| l.to_string().trim_end().to_owned())
            .collect()
    }

    fn id(n: u32) -> TodoId {
        n.to_string()
            .parse()
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn act(act: Act) -> Asked {
        Asked::Act {
            project: "acme".into(),
            act,
        }
    }

    #[test]
    fn each_to_do_says_whose_it_is_and_the_selected_one_everything() {
        let rows = list();
        let mut tab = tab(&rows);
        assert_eq!(
            text(&tab, &rows, false, 80, 20),
            [
                format!("TO DO{}2 for you · 1 sous-chef", " ".repeat(52)),
                "▌you        overdue 2h   renew acme.dev".to_owned(),
                "▌                        #3 · about acme-i37 · added by the sous-chef 2h ago"
                    .to_owned(),
                " you                     sign in to the registry".to_owned(),
                " sous-chef  due in 3h    file the login issue".to_owned(),
                "1 done: h shows".to_owned(),
            ]
        );
        let lines = tab.lines(&rows, false, NOW, 80, 20);
        let due = lines
            .get(1)
            .and_then(|(_, l)| l.spans.get(2))
            .map(|s| s.style);
        assert_eq!(due, Some(Style::new().fg(BAD).bold()));
        // The done ones show with `h`, and go with it.
        assert_eq!(tab.key(KeyCode::Char('h'), &rows, None), Asked::None);
        let shown = text(&tab, &rows, false, 80, 20);
        assert_eq!(
            shown.last().map(String::as_str),
            Some(" you        done 30m     rotate the key")
        );
        tab.key(KeyCode::Char('h'), &rows, None);
        assert_eq!(text(&tab, &rows, false, 80, 20).len(), 6);
    }

    #[test]
    fn the_one_handed_last_says_so() {
        let mut rows = list();
        rows.retain(|r| r.todo.id != id(2));
        if let Some(r) = rows.last_mut() {
            r.last_handed = true;
        }
        let shown = |all, room| text(&tab(&rows), &rows, all, room, 20);
        assert_eq!(
            shown(false, 80).last().map(String::as_str),
            Some(" sous-chef  due in 3h    last handed · file the login issue")
        );
        // On a phone, over every project, it still leads the text.
        assert_eq!(
            shown(true, 44).last().map(String::as_str),
            Some("  last handed · acme · file the login issue")
        );
    }

    #[test]
    fn the_selected_text_is_never_cut_not_even_a_long_link() {
        let link = format!("https://acme.dev/{}", "a".repeat(100));
        let rows = [row(1, Side::Owner, &format!("open {link}"), None, false)];
        for room in [30, 44, 80] {
            let shown = text(&tab(&rows), &rows, false, room, 40);
            assert!(shown.iter().all(|l| look::width(l) <= room), "{shown:?}");
            let joined: String = shown
                .iter()
                .skip(1)
                .flat_map(|l| l.trim_start_matches('▌').split_whitespace())
                .collect();
            assert!(joined.contains(&link), "{room}: {shown:?}");
        }
    }

    #[test]
    fn on_a_phone_the_text_goes_under_whose_and_when() {
        let rows = list();
        assert_eq!(
            text(&tab(&rows), &rows, true, 44, 20),
            [
                "TO DO                2 for you · 1 sous-chef",
                "▌you        overdue 2h",
                "▌ acme · renew acme.dev",
                "▌ #3 · about acme-i37 · added by the",
                "▌ sous-chef 2h ago",
                " you",
                "  acme · sign in to the registry",
                " sous-chef  due in 3h",
                "  acme · file the login issue",
                "1 done: h shows",
            ]
        );
    }

    #[test]
    fn a_long_list_follows_the_selected_one() {
        let rows: Vec<TodoRow> = (1..=9)
            .map(|n| row(n, Side::Owner, &format!("thing {n}"), None, false))
            .collect();
        let mut tab = tab(&rows);
        let first = text(&tab, &rows, false, 70, 6);
        assert_eq!(first.len(), 6);
        assert_eq!(first.last().map(String::as_str), Some("6 below"));
        for _ in 0..20 {
            tab.key(KeyCode::Down, &rows, None);
        }
        let last = text(&tab, &rows, false, 70, 6);
        assert_eq!(last.len(), 6);
        assert!(last.iter().any(|l| l.ends_with("thing 9")), "{last:?}");
        assert_eq!(last.last().map(String::as_str), Some("6 above"));
        // Any height, however small, stays within itself.
        for height in 1..12 {
            assert!(text(&tab, &rows, false, 70, height).len() <= height.max(2));
        }
        // Exactly enough room: nothing is said to be hidden.
        assert_eq!(text(&tab, &rows, false, 70, 11).len(), 11);
    }

    #[test]
    fn a_to_do_taller_than_the_pane_scrolls_to_its_end_then_moves_on() {
        let words: Vec<String> = (0..40).map(|n| format!("word{n}")).collect();
        let rows = [
            row(1, Side::Owner, &words.join(" "), None, false),
            row(2, Side::Owner, "the next one", None, false),
        ];
        let mut tab = tab(&rows);
        let mut seen = String::new();
        let mut presses = 0;
        while tab.at == 0 {
            let shown = text(&tab, &rows, false, 44, 6);
            assert!(shown.len() <= 6, "{shown:?}");
            seen.push_str(&shown.join(" "));
            tab.key(KeyCode::Down, &rows, None);
            presses += 1;
            assert!(presses < 50, "never moved on");
        }
        assert!(words.iter().all(|w| seen.contains(w.as_str())), "{seen}");
        assert!(seen.contains("#1 · added by"), "{seen}");
        // Back up on it, it starts at its top; ↑ there stays there.
        text(&tab, &rows, false, 44, 6);
        tab.key(KeyCode::Up, &rows, None);
        assert_eq!((tab.at, tab.scroll), (0, 0));
        text(&tab, &rows, false, 44, 6);
        tab.key(KeyCode::Down, &rows, None);
        assert_eq!((tab.at, tab.scroll), (0, 1));
        // Read again, it stays where it was scrolled to.
        tab.settle(&rows);
        assert_eq!(tab.scroll, 1);
        // A pane with room for all of it needs no scrolling.
        text(&tab, &rows, false, 44, 40);
        tab.key(KeyCode::Down, &rows, None);
        assert_eq!(tab.at, 1);
        // The last one taller than the pane keeps its end in view.
        let only = rows.get(..1).unwrap_or_default();
        let mut tab = TodoTab::default();
        tab.settle(only);
        for _ in 0..50 {
            text(&tab, only, false, 44, 6);
            tab.key(KeyCode::Down, only, None);
        }
        let end = text(&tab, only, false, 44, 6).join(" ");
        assert!(end.contains("#1 · added by"), "{end}");
    }

    #[test]
    fn keys_act_on_the_selected_open_to_do() {
        let rows = list();
        let mut tab = tab(&rows);
        let key = |tab: &mut TodoTab, c| tab.key(KeyCode::Char(c), &rows, Some("acme"));
        assert_eq!(key(&mut tab, 'x'), act(Act::Done(id(3))));
        key(&mut tab, 'j');
        assert_eq!(key(&mut tab, 's'), act(Act::Ask(id(4))));
        // A done one is neither ticked nor asked again.
        key(&mut tab, 'h');
        for _ in 0..5 {
            key(&mut tab, 'j');
        }
        assert_eq!(
            key(&mut tab, 'x'),
            Asked::Say("to-do 2 is done already".into())
        );
        // An empty list has nothing to act on.
        assert_eq!(
            TodoTab::default().key(KeyCode::Char('x'), &[], None),
            Asked::None
        );
    }

    #[test]
    fn one_action_runs_at_a_time_and_its_outcome_is_said_once() {
        let rows = list();
        let mut tab = tab(&rows);
        let (tx, rx) = mpsc::channel();
        tab.wait_for(rx);
        assert_eq!(tab.receive(), None);
        assert_eq!(
            tab.key(KeyCode::Char('x'), &rows, None),
            Asked::Say(BUSY.into())
        );
        assert!(tx.send("done".into()).is_ok());
        assert_eq!(tab.receive().as_deref(), Some("done"));
        assert_eq!(tab.receive(), None);
        // One that died is not taken for done.
        let (tx, rx) = mpsc::channel();
        tab.wait_for(rx);
        drop(tx);
        assert!(tab.receive().is_some_and(|s| s.starts_with("not known")));
        assert!(!tab.busy());
    }

    #[test]
    fn a_list_read_again_keeps_the_selection_or_takes_the_next() {
        let mut rows = list();
        let mut tab = tab(&rows);
        tab.key(KeyCode::Down, &rows, None);
        // Another came before it: the same one stays selected.
        rows.insert(0, row(9, Side::Owner, "new", Some(NOW), false));
        tab.settle(&rows);
        assert_eq!(tab.selected, Some(("acme".into(), id(4))));
        // Ticked: the one now in its place.
        rows.remove(2);
        tab.settle(&rows);
        assert_eq!(tab.selected, Some(("acme".into(), id(5))));
        tab.settle(&[]);
        assert_eq!(tab.selected, None);
    }

    #[test]
    fn a_typed_to_do_is_added_on_enter_and_a_refused_one_stays() {
        let mut tab = TodoTab::default();
        assert!(matches!(
            tab.key(KeyCode::Char('a'), &[], None),
            Asked::Say(_)
        ));
        assert_eq!(tab.draft(), None, "every project's board adds none");
        let key = |tab: &mut TodoTab, code| tab.key(code, &[], Some("acme"));
        key(&mut tab, KeyCode::Char('a'));
        assert_eq!(key(&mut tab, KeyCode::Enter), Asked::None);
        assert_eq!(tab.draft(), Some(""), "nothing typed adds nothing");
        // Letters that are keys elsewhere are text here.
        for c in "ax q".chars() {
            key(&mut tab, KeyCode::Char(c));
        }
        key(&mut tab, KeyCode::Backspace);
        assert_eq!(key(&mut tab, KeyCode::Enter), act(Act::Add("ax".into())));
        assert_eq!(tab.draft(), None);
        key(&mut tab, KeyCode::Char('a'));
        for _ in 0..=crate::todo::TEXT_CHARS {
            key(&mut tab, KeyCode::Char('b'));
        }
        assert!(
            matches!(key(&mut tab, KeyCode::Enter), Asked::Say(s) if s.starts_with("not added"))
        );
        assert!(tab.draft().is_some(), "the text is kept to be shortened");
        key(&mut tab, KeyCode::Esc);
        assert_eq!(tab.draft(), None);
    }

    #[test]
    fn only_an_open_to_do_past_its_time_is_overdue() {
        let due = |at, done| overdue(&row(1, Side::Owner, "x", at, done), NOW);
        assert!(due(Some(NOW - 1), false));
        assert!(!due(Some(NOW - 1), true));
        assert!(!due(Some(NOW), false));
        assert!(!due(None, false));
    }
}
