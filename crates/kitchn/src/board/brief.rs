//! A task's brief, read on the board (`b`): the text `kitchn brief` prints,
//! redacted, wrapped at the pane's width with nothing cut off the side,
//! scrolled by line or by page. On a phone or a narrow pane it takes the
//! whole body; beside the list it takes the detail's place.

use std::cell::Cell;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::Hit;
use super::look::{self, ACCENT, quiet};

/// A tap on the brief, or on its row in a task's detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tap {
    /// The detail's brief row: opens it, as `b` does.
    Open,
    /// Its `‹ back` row: closes it, as Esc does.
    Back,
    /// The text's top half.
    PageUp,
    /// The text's bottom half.
    PageDown,
}

/// A brief open on the board.
pub(super) struct Brief {
    /// The task it is the brief of.
    pub(super) id: String,
    /// Its text, redacted.
    text: String,
    /// The first row shown.
    scroll: usize,
    /// The rows of text and of the page, as last drawn.
    drawn: Cell<(usize, usize)>,
}

impl Brief {
    /// Task `id`'s brief, `text` as `kitchn brief` prints it.
    pub(super) fn new(id: &str, text: &str) -> Self {
        Self {
            id: id.to_owned(),
            text: kitchn_core::redact(text).into_owned(),
            scroll: 0,
            drawn: Cell::new((0, 0)),
        }
    }

    /// Whether the text is longer than its page.
    pub(super) fn scrolls(&self) -> bool {
        let (rows, page) = self.drawn.get();
        rows > page
    }

    /// The last first row that still fills the page.
    fn last(&self) -> usize {
        let (rows, page) = self.drawn.get();
        rows.saturating_sub(page)
    }

    /// Acts on a key; false when it closes the brief.
    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        let page = self.drawn.get().1.saturating_sub(1).max(1);
        let paged_up = key.code == KeyCode::PageUp
            || (key.code == KeyCode::Char(' ') && key.modifiers.contains(KeyModifiers::SHIFT));
        match key.code {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Left | KeyCode::Char('b') => return false,
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            _ if paged_up => self.scroll = self.scroll.saturating_sub(page),
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.scroll = self.scroll.saturating_add(page);
            }
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.scroll = self.last(),
            _ => {}
        }
        self.scroll = self.scroll.min(self.last());
        true
    }

    /// Draws it in `area`: a `‹ back` row naming the task, then the text.
    /// A tap on `‹ back` closes it; one on the text's top half pages up,
    /// on its bottom half down.
    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, hits: &mut Vec<(Rect, Hit)>) {
        let room = usize::from(area.width);
        let back = vec![Span::from("‹ back").fg(ACCENT)];
        let name = vec![Span::styled(format!("brief · {}", self.id), quiet())];
        hits.push((
            Rect::new(area.x, area.y, 6.min(area.width), 1),
            Hit::Brief(Tap::Back),
        ));
        let body = Rect::new(
            area.x,
            area.y.saturating_add(2),
            area.width,
            area.height.saturating_sub(2),
        );
        let rows = lines(&self.text, room);
        let page = usize::from(body.height);
        self.drawn.set((rows.len(), page));
        let scroll = self.scroll.min(rows.len().saturating_sub(page));
        let mut shown = vec![look::spread(back, name, room), Line::default()];
        shown.extend(rows.into_iter().skip(scroll).take(page));
        frame.render_widget(Paragraph::new(shown), area);
        let half = body.height / 2;
        hits.push((
            Rect::new(body.x, body.y, body.width, half),
            Hit::Brief(Tap::PageUp),
        ));
        hits.push((
            Rect::new(
                body.x,
                body.y.saturating_add(half),
                body.width,
                body.height.saturating_sub(half),
            ),
            Hit::Brief(Tap::PageDown),
        ));
    }
}

/// A brief's text as rows of at most `room` columns. Headings show bold
/// in the accent without their marks, a list item's later rows hang under
/// its text, code and kitchn's `── path ──` lines show quiet; a word wider
/// than a row is broken across rows, never cut.
pub(super) fn lines(text: &str, room: usize) -> Vec<Line<'static>> {
    let room = room.max(1);
    let mut out = Vec::new();
    let mut code = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.trim_start().starts_with("```") {
            code = !code;
            out.extend(
                rows(line, "", room)
                    .into_iter()
                    .map(|r| Line::styled(r, quiet())),
            );
            continue;
        }
        if code {
            out.extend(
                rows(line, "", room)
                    .into_iter()
                    .map(|r| Line::styled(r, quiet())),
            );
            continue;
        }
        if line.starts_with("── ") {
            out.extend(
                words(line, "", room)
                    .into_iter()
                    .map(|r| Line::styled(r, quiet())),
            );
            continue;
        }
        if line.starts_with('#') {
            let heading = line.trim_start_matches('#').trim();
            out.extend(
                words(heading, "", room)
                    .into_iter()
                    .map(|r| Line::from(Span::from(r).fg(ACCENT).bold())),
            );
            continue;
        }
        let hang = " ".repeat(look::width(marker(line)).min(room / 2));
        out.extend(words(line, &hang, room).into_iter().map(Line::from));
    }
    out
}

/// A list item's lead (its indent and `- `, `* ` or `12. `), else the
/// line's indent.
fn marker(line: &str) -> &str {
    let indent = line.len() - line.trim_start().len();
    let rest = line.get(indent..).unwrap_or_default();
    let bullet = ["- ", "* ", "+ "]
        .into_iter()
        .find(|b| rest.starts_with(b))
        .map(str::len)
        .or_else(|| {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            (digits > 0 && rest.get(digits..)?.starts_with(". ")).then_some(digits + 2)
        })
        .unwrap_or(0);
    line.get(..indent + bullet).unwrap_or_default()
}

/// `line` wrapped at words to `room` columns, its later rows after `hang`,
/// its own indent kept; a word wider than a row is broken across rows.
pub(super) fn words(line: &str, hang: &str, room: usize) -> Vec<String> {
    if line.trim().is_empty() {
        return vec![String::new()];
    }
    let indent = &line[..line.len() - line.trim_start().len()];
    let mut out: Vec<String> = Vec::new();
    let mut row = indent.to_owned();
    let lead = |out: &[String]| if out.is_empty() { indent } else { hang };
    for word in line.split_whitespace() {
        let start = look::width(lead(&out));
        let empty = look::width(&row) == start;
        if !empty && look::width(&row) + 1 + look::width(word) > room {
            out.push(std::mem::replace(&mut row, hang.to_owned()));
        }
        let empty = look::width(&row) == look::width(lead(&out));
        if !empty {
            row.push(' ');
        }
        for ch in word.chars() {
            if look::width(&row) + look::width(ch.encode_utf8(&mut [0; 4])) > room {
                out.push(std::mem::replace(&mut row, hang.to_owned()));
            }
            row.push(ch);
        }
    }
    out.push(row);
    out
}

/// `line` broken every `room` columns as it is, spaces kept; its later
/// rows after `hang`.
fn rows(line: &str, hang: &str, room: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut row = String::new();
    for ch in line.chars() {
        if look::width(&row) + look::width(ch.encode_utf8(&mut [0; 4])) > room {
            out.push(std::mem::replace(&mut row, hang.to_owned()));
        }
        row.push(ch);
    }
    out.push(row);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn prose_wraps_at_words_and_a_long_word_breaks_without_a_cut() {
        let got = text(&lines("fix the login page", 9));
        assert_eq!(got, ["fix the", "login", "page"]);
        let url = "see https://example.com/acme/issues/12345";
        let got = text(&lines(url, 10));
        assert!(got.iter().all(|r| look::width(r) <= 10), "{got:?}");
        assert_eq!(got.concat().replace(' ', ""), url.replace(' ', ""));
        assert!(!got.concat().contains('…'));
    }

    #[test]
    fn headings_lose_their_marks_and_lists_hang_under_their_text() {
        let got = text(&lines("## Your role\n\n- one two three four", 12));
        assert_eq!(got, ["Your role", "", "- one two", "  three four"]);
        let got = text(&lines("12. alpha beta gamma", 10));
        assert_eq!(got, ["12. alpha", "    beta", "    gamma"]);
        // A heading is bold in the accent.
        let heading = lines("# Cook", 20);
        let style = heading
            .first()
            .and_then(|l| l.spans.first())
            .map(|s| s.style);
        assert_eq!(style.and_then(|s| s.fg), Some(ACCENT));
    }

    #[test]
    fn code_and_paths_keep_their_spacing_and_break_at_the_edge() {
        let got = text(&lines("```\n  a  b\n```", 20));
        assert_eq!(got, ["```", "  a  b", "```"]);
        let got = text(&lines("── /a/very/long/path/brief.md ──", 12));
        assert!(
            got.len() > 1 && got.iter().all(|r| look::width(r) <= 12),
            "{got:?}"
        );
        assert_eq!(
            got.concat().replace(' ', ""),
            "──/a/very/long/path/brief.md──"
        );
    }

    #[test]
    fn an_empty_brief_and_a_zero_width_still_draw() {
        assert_eq!(lines("", 10), [] as [Line<'_>; 0]);
        assert_eq!(text(&lines("\n", 10)), [""]);
        // No room at all: one column, every character on a row.
        assert_eq!(text(&lines("ab", 0)), ["a", "b"]);
    }

    #[test]
    fn keys_scroll_within_the_text_and_esc_closes() {
        let body = "a line\n".repeat(40);
        let mut b = Brief::new("acme-i1", &body);
        b.drawn.set((40, 10));
        let press = |b: &mut Brief, code| b.key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(b.scrolls());
        assert!(press(&mut b, KeyCode::Down));
        assert_eq!(b.scroll, 1);
        press(&mut b, KeyCode::PageDown);
        assert_eq!(b.scroll, 10);
        press(&mut b, KeyCode::End);
        assert_eq!(b.scroll, 30);
        press(&mut b, KeyCode::PageDown);
        assert_eq!(b.scroll, 30, "never past the end");
        press(&mut b, KeyCode::PageUp);
        assert_eq!(b.scroll, 21);
        press(&mut b, KeyCode::Home);
        press(&mut b, KeyCode::Up);
        assert_eq!(b.scroll, 0, "never before the start");
        assert!(!press(&mut b, KeyCode::Esc));
    }

    #[test]
    fn the_text_is_redacted() {
        let b = Brief::new("acme-i1", &format!("token ghp_{}", "a1".repeat(18)));
        assert!(!b.text.contains("ghp_a1"), "{}", b.text);
    }
}
