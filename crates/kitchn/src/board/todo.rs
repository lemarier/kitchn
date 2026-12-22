//! The board's To-do tab: the open to-dos (`kitchn todo`), the owner's
//! before the sous-chef's, the soonest due first, each with its due time, number, text and the task
//! it is about; done ones fold into one line under them.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::look::{self, ASK, BAD, cut, quiet};
use crate::todo::{Side, TodoRow, due_text};

/// The width of the due column: "overdue 23h" and a space.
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

/// One to-do's rows at `room` columns: its due time (red once past), its
/// number, its project when the board shows them all, its text and the
/// task it is about, on one row; on a phone the text has a second row.
fn todo_lines(r: &TodoRow, all: bool, now: u64, room: usize, phone: bool) -> Vec<Line<'static>> {
    let t = &r.todo;
    let (due, style) = match &t.due {
        Some(d) if overdue(r, now) => (due_text(d, now), Style::new().fg(BAD).bold()),
        Some(d) => (due_text(d, now), Style::new().fg(ASK)),
        None => ("—".to_owned(), quiet()),
    };
    let whose = match t.side {
        Side::Owner => "",
        Side::SousChef => "sous-chef · ",
    };
    let project = if all {
        format!("{} · {whose}", r.project)
    } else {
        whose.to_owned()
    };
    let about = t
        .about
        .as_ref()
        .map(|a| format!("  about {a}"))
        .unwrap_or_default();
    if phone {
        let id = format!("  #{}", t.id);
        let rest = room.saturating_sub(look::width(&due) + look::width(&id));
        return vec![
            Line::from(vec![
                Span::styled(due, style),
                Span::from(id),
                Span::styled(cut(&about, rest), quiet()),
            ]),
            Line::from(Span::from(cut(&format!("  {project}{}", t.text), room))),
        ];
    }
    let text = format!("#{:<3} {project}{}", t.id, t.text);
    let due_room = DUE.min(room);
    let shown_due = cut(&due, due_room);
    let pad = due_room.saturating_sub(look::width(&shown_due));
    let rest = room.saturating_sub(due_room);
    let main = cut(&text, rest);
    let tail = cut(&about, rest.saturating_sub(look::width(&main)));
    vec![Line::from(vec![
        Span::styled(format!("{shown_due}{}", " ".repeat(pad)), style),
        Span::from(main),
        Span::styled(tail, quiet()),
    ])]
}

/// Every row of the view for `rows` at `room` columns, at most `height`
/// of them: a heading, a row per open to-do (two on a phone), a line
/// naming how many more `kitchn todo list` shows when they do not all
/// fit, and one for the done ones.
pub(super) fn lines(
    rows: &[TodoRow],
    all: bool,
    now: u64,
    room: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let phone = room < usize::from(look::PHONE);
    let each = if phone { 2 } else { 1 };
    let open: Vec<&TodoRow> = rows.iter().filter(|r| r.todo.open()).collect();
    let done = rows.len() - open.len();
    let mut out = vec![look::heading("TO DO", open.len(), ASK, room)];
    // Room for the heading, the done line and the one saying more follow.
    let foot = usize::from(done > 0);
    let room_left = height.saturating_sub(1 + foot);
    let shown = if open.len() * each > room_left {
        room_left.saturating_sub(1) / each
    } else {
        open.len()
    };
    out.extend(
        open.iter()
            .take(shown)
            .flat_map(|r| todo_lines(r, all, now, room, phone)),
    );
    if shown < open.len() {
        out.push(Line::from(Span::styled(
            cut(
                &format!("+{} more: kitchn todo list", open.len() - shown),
                room,
            ),
            quiet(),
        )));
    }
    if done > 0 {
        out.push(Line::from(Span::styled(
            cut(&format!("{done} done: kitchn todo list --all"), room),
            quiet(),
        )));
    }
    out
}

/// Draws the To-do view in `area`.
pub(super) fn draw(frame: &mut Frame, area: Rect, rows: &[TodoRow], all: bool, now: &str) {
    let room = usize::from(area.width);
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                cut(
                    "nothing for you to do: the sous-chef adds a to-do with kitchn todo add",
                    room,
                ),
                quiet(),
            ))),
            area,
        );
        return;
    }
    let now = crate::util::unix_from_utc(now).unwrap_or_default();
    let text = lines(rows, all, now, room, usize::from(area.height));
    frame.render_widget(Paragraph::new(text), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::todo::Todo;

    const NOW: u64 = 1_800_000_000;

    fn row(id: u32, text: &str, due: Option<u64>, done: bool) -> TodoRow {
        let todo: Todo = serde_json::from_value(serde_json::json!({
            "id": id,
            "text": text,
            "addedAt": "2026-12-21T10:00:00Z",
            "addedBy": "sous-chef",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        TodoRow {
            project: "acme".into(),
            todo: Todo {
                due: due.map(crate::util::utc_from_unix),
                done_at: done.then(|| "2026-12-21T11:00:00Z".to_owned()),
                added_by: Side::SousChef,
                ..todo
            },
        }
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.to_string())
                    .collect::<String>()
            })
            .map(|l| l.trim_end().to_owned())
            .collect()
    }

    #[test]
    fn open_to_dos_show_their_due_time_and_done_ones_fold() {
        let mut about = row(3, "renew the acme.dev domain", Some(NOW - 7_200), false);
        about.todo.about = kitchn_core::TaskId::new("acme-i37").ok();
        let rows = [
            about,
            row(1, "approve the invoice", Some(NOW + 3 * 3_600), false),
            row(4, "sign in to the registry", None, false),
            row(2, "rotate the key", None, true),
        ];
        let shown = text(&lines(&rows, false, NOW, 80, 20));
        assert_eq!(
            shown,
            [
                format!("TO DO{}3", " ".repeat(74)),
                "overdue 2h   #3   renew the acme.dev domain  about acme-i37".to_owned(),
                "due in 3h    #1   approve the invoice".to_owned(),
                "—            #4   sign in to the registry".to_owned(),
                "1 done: kitchn todo list --all".to_owned(),
            ]
        );
        let line = lines(&rows, false, NOW, 80, 20);
        let overdue_style = line.get(1).and_then(|l| l.spans.first()).map(|s| s.style);
        assert_eq!(overdue_style, Some(Style::new().fg(BAD).bold()));
    }

    #[test]
    fn on_a_phone_a_to_do_s_text_has_its_own_row() {
        let mut r = row(3, "renew the acme.dev domain", Some(NOW - 7_200), false);
        r.todo.about = kitchn_core::TaskId::new("acme-i37").ok();
        let shown = text(&lines(&[r], false, NOW, 44, 20));
        assert_eq!(
            shown.get(1..3),
            Some(
                &[
                    "overdue 2h  #3  about acme-i37".to_owned(),
                    "  renew the acme.dev domain".to_owned(),
                ][..]
            )
        );
    }

    #[test]
    fn the_all_projects_board_names_each_to_do_s_project() {
        let rows = [row(1, "approve the invoice", None, false)];
        let shown = text(&lines(&rows, true, NOW, 80, 20));
        assert_eq!(
            shown.get(1).map(String::as_str),
            Some("—            #1   acme · approve the invoice")
        );
    }

    #[test]
    fn a_to_do_of_the_sous_chef_says_so() {
        let mut own = row(1, "file the login issue", None, false);
        own.todo.side = Side::SousChef;
        let shown = text(&lines(&[own], false, NOW, 80, 20));
        assert_eq!(
            shown.get(1).map(String::as_str),
            Some("—            #1   sous-chef · file the login issue")
        );
    }

    #[test]
    fn to_dos_that_do_not_fit_are_counted_and_lines_stay_in_room() {
        let rows: Vec<TodoRow> = (1..=6)
            .map(|n| row(n, "a long thing the owner has to do today", None, false))
            .chain([row(9, "x", None, true)])
            .collect();
        let shown = text(&lines(&rows, false, NOW, 70, 5));
        assert_eq!(shown.len(), 5);
        assert_eq!(
            shown.get(3).map(String::as_str),
            Some("+4 more: kitchn todo list")
        );
        // Exactly enough room: no such line.
        assert_eq!(text(&lines(&rows, false, NOW, 70, 8)).len(), 8);
        // On a phone each takes two rows, and every row stays in room.
        let phone = text(&lines(&rows, false, NOW, 30, 7));
        assert_eq!(phone.len(), 7);
        assert_eq!(
            phone.get(5).map(String::as_str),
            Some("+4 more: kitchn todo list")
        );
        assert!(phone.iter().all(|l| look::width(l) <= 30), "{phone:?}");
        assert_eq!(text(&lines(&rows, false, NOW, 30, 14)).len(), 14);
    }

    #[test]
    fn only_an_open_to_do_past_its_time_is_overdue() {
        assert!(overdue(&row(1, "x", Some(NOW - 1), false), NOW));
        assert!(!overdue(&row(1, "x", Some(NOW - 1), true), NOW));
        assert!(!overdue(&row(1, "x", Some(NOW), false), NOW));
        assert!(!overdue(&row(1, "x", None, false), NOW));
    }
}
