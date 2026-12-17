//! The board's Questions tab: the open questions as cards, the selected one in
//! full with its quick answers, and an answer box that is always live.
//!
//! Typing goes straight into the selected question's answer (each question
//! keeps its own draft). Enter once shows what will be sent; Enter again sends
//! it. A digit in an empty box picks a quick answer.

use std::collections::HashMap;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};

/// One open question, as the board lists it.
#[derive(Debug, Clone)]
pub struct QuestionRow {
    /// The task (or `<project>-sous`) that asked.
    pub task: String,
    /// Who asked, for people: `cook #89`, `sous-chef · eu-fstp`.
    pub who: String,
    /// Its number within the task.
    pub n: u32,
    /// When (ISO UTC).
    pub asked_at: String,
    /// The question.
    pub text: String,
}

/// What a key asks the board to do.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Nothing beyond redrawing.
    None,
    /// Send `text` as the answer to question `n` of `task`.
    Send { task: String, n: u32, text: String },
    /// Bring the asker's tab to the front.
    Focus,
    /// Leave the board.
    Quit,
}

/// Lettered options: "(a) yes, push it (recommended); (b) not yet; (c) no".
/// A recommended one is marked with ★ and its note dropped.
fn lettered(text: &str) -> Vec<String> {
    let markers: Vec<(usize, usize)> = ('a'..='i')
        .map_while(|c| {
            let m = format!("({c})");
            text.find(&m).map(|at| (at, at + m.len()))
        })
        .collect();
    if markers.len() < 2 {
        return Vec::new();
    }
    markers
        .iter()
        .enumerate()
        .filter_map(|(i, &(_, start))| {
            let end = markers.get(i + 1).map_or(text.len(), |m| m.0);
            let raw = text.get(start..end)?.trim();
            let recommended = raw.contains("(recommended)");
            let option = raw
                .replace("(recommended)", "")
                .trim()
                .trim_end_matches([';', ',', '.', ' '])
                .trim_end_matches(" or")
                .trim()
                .to_owned();
            (!option.is_empty()).then(|| {
                if recommended {
                    format!("★ {option}")
                } else {
                    option
                }
            })
        })
        .collect()
}

/// The quick answers a question offers: its lettered options ("(a) …;
/// (b) …"), else the options in its last parentheses ("(yes / not yet)",
/// "(a, b or c)"), else yes / not yet for a question that reads as yes or no.
#[must_use]
pub fn picks(text: &str) -> Vec<String> {
    let lettered = lettered(text);
    if !lettered.is_empty() {
        return lettered;
    }
    let listed = text
        .rfind('(')
        .and_then(|open| Some((open, text.get(open..)?.find(')')? + open)))
        .and_then(|(open, close)| text.get(open + 1..close))
        .map(|inside| {
            inside
                .split(['/', ',', '|'])
                .flat_map(|part| part.split(" or "))
                .map(|o| o.trim().trim_end_matches('?').trim().to_owned())
                .filter(|o| !o.is_empty() && o.chars().count() <= 40)
                .collect::<Vec<_>>()
        })
        .filter(|o| o.len() >= 2);
    if let Some(options) = listed {
        return options.into_iter().take(9).collect();
    }
    let first = text
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let yes_no = [
        "push", "open", "restart", "start", "merge", "should", "can", "do", "is", "are", "shall",
        "may", "want", "close", "delete", "run", "rebase", "stop",
    ];
    if text.contains('?') && yes_no.contains(&first.as_str()) {
        vec!["yes".to_owned(), "not yet".to_owned()]
    } else {
        Vec::new()
    }
}

/// How long ago `at` was, from `now` (both ISO UTC): "12m", "3h", "2d".
fn ago(at: &str, now: &str) -> String {
    let minutes = |t: &str| -> Option<i64> {
        let (date, time) = t.trim_end_matches('Z').split_once('T')?;
        let d: Vec<i64> = date
            .split('-')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        let h: Vec<i64> = time
            .split(':')
            .take(2)
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        let (&[y, mo, da], &[hh, mm]) = (d.as_slice(), h.as_slice()) else {
            return None;
        };
        let (y, mo) = if mo <= 2 { (y - 1, mo + 12) } else { (y, mo) };
        let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * (mo - 3) + 2) / 5 + da;
        Some((days * 24 + hh) * 60 + mm)
    };
    match (minutes(at), minutes(now)) {
        (Some(a), Some(b)) if b >= a => match b - a {
            m if m < 1 => "now".into(),
            m if m < 60 => format!("{m}m"),
            m if m < 60 * 48 => format!("{}h", m / 60),
            m => format!("{}d", m / (60 * 24)),
        },
        _ => String::new(),
    }
}

/// Inline markdown on one line: `code`, **bold**, and #123 references.
fn inline(text: &str, base: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let next = [rest.find('`'), rest.find("**"), rest.find('#')]
            .into_iter()
            .flatten()
            .min();
        let Some(at) = next else {
            spans.push(Span::styled(rest.to_owned(), base));
            break;
        };
        let (before, from) = rest.split_at(at);
        if !before.is_empty() {
            spans.push(Span::styled(before.to_owned(), base));
        }
        let (styled, len) =
            if let Some(code) = from.strip_prefix('`').and_then(|r| r.split_once('`')) {
                (
                    Span::styled(code.0.to_owned(), base.fg(Color::Yellow)),
                    code.0.len() + 2,
                )
            } else if let Some(bold) = from.strip_prefix("**").and_then(|r| r.split_once("**")) {
                (
                    Span::styled(bold.0.to_owned(), base.bold()),
                    bold.0.len() + 4,
                )
            } else {
                let digits = from
                    .get(1..)
                    .unwrap_or_default()
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .count();
                let len = 1 + digits;
                let style = if digits > 0 {
                    base.fg(Color::Cyan).bold()
                } else {
                    base
                };
                (
                    Span::styled(from.get(..len).unwrap_or(from).to_owned(), style),
                    len,
                )
            };
        spans.push(styled);
        rest = from.get(len..).unwrap_or_default();
    }
    spans
}

/// A question laid out for reading: the ask itself in bold, then the
/// context one sentence per line, bullets kept, the options left to the
/// quick answers below (when there are any).
fn render(text: &str, has_picks: bool) -> Vec<Line<'static>> {
    let body = if has_picks {
        let cut = text
            .find("Options:")
            .or_else(|| text.find("(a)"))
            .unwrap_or(text.len());
        text.get(..cut).unwrap_or(text)
    } else {
        text
    };
    let (ask, context) = match body.find("? ") {
        Some(at) => (
            body.get(..=at).unwrap_or(body),
            body.get(at + 1..).unwrap_or_default(),
        ),
        None => (body, ""),
    };
    let mut lines = vec![Line::from(inline(ask.trim(), Style::new().bold()))];
    let mut first = true;
    for raw in context.lines() {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        if first {
            lines.push(Line::raw(""));
            first = false;
        }
        if let Some(item) = raw.strip_prefix("- ").or_else(|| raw.strip_prefix("* ")) {
            let mut spans = vec![Span::from("  • ").fg(Color::Cyan)];
            spans.extend(inline(item, Style::new()));
            lines.push(Line::from(spans));
            continue;
        }
        // One sentence per line, with "Label:" leads picked out.
        for sentence in raw
            .split_inclusive(". ")
            .map(str::trim)
            .filter(|x| !x.is_empty())
        {
            let lead = sentence
                .split_once(": ")
                .filter(|(l, _)| l.split_whitespace().count() <= 3);
            let mut spans = Vec::new();
            match lead {
                Some((label, rest)) => {
                    spans.push(Span::from(format!("{label}: ")).fg(Color::Magenta));
                    spans.extend(inline(rest, Style::new()));
                }
                None => spans.extend(inline(sentence, Style::new())),
            }
            lines.push(Line::from(spans));
        }
    }
    lines
}

/// The Questions tab's state.
#[derive(Debug, Default)]
pub struct Inbox {
    /// The selected question, by position.
    pub selected: usize,
    /// Drafts, by question (task, number).
    drafts: HashMap<(String, u32), String>,
    /// Whether the draft is shown for a last look before sending.
    confirm: bool,
}

impl Inbox {
    /// The selected question.
    #[must_use]
    pub fn current<'a>(&self, questions: &'a [QuestionRow]) -> Option<&'a QuestionRow> {
        questions.get(self.selected).or_else(|| questions.last())
    }

    /// Keeps the selection on the list after it changed.
    pub fn clamp(&mut self, len: usize) {
        self.selected = self.selected.min(len.saturating_sub(1));
    }

    fn draft_mut(&mut self, q: &QuestionRow) -> &mut String {
        self.drafts.entry((q.task.clone(), q.n)).or_default()
    }

    fn draft(&self, q: &QuestionRow) -> &str {
        self.drafts
            .get(&(q.task.clone(), q.n))
            .map_or("", String::as_str)
    }

    /// A key on the tab.
    pub fn key(&mut self, key: KeyEvent, questions: &[QuestionRow]) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => return Action::Quit,
            KeyCode::Char('o') if ctrl => return Action::Focus,
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                self.confirm = false;
                return Action::None;
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(questions.len().saturating_sub(1));
                self.confirm = false;
                return Action::None;
            }
            _ => {}
        }
        let Some(q) = self.current(questions).cloned() else {
            return if matches!(key.code, KeyCode::Esc) {
                Action::Quit
            } else {
                Action::None
            };
        };
        match key.code {
            KeyCode::Enter if self.confirm => {
                let text = self.draft(&q).trim().to_owned();
                self.drafts.remove(&(q.task.clone(), q.n));
                self.confirm = false;
                return Action::Send {
                    task: q.task,
                    n: q.n,
                    text,
                };
            }
            KeyCode::Enter => self.confirm = !self.draft(&q).trim().is_empty(),
            KeyCode::Esc if self.confirm => self.confirm = false,
            KeyCode::Esc => self.draft_mut(&q).clear(),
            KeyCode::Char('u') if ctrl => self.draft_mut(&q).clear(),
            KeyCode::Backspace => {
                self.confirm = false;
                self.draft_mut(&q).pop();
            }
            KeyCode::Char(c) if c.is_ascii_digit() && self.draft(&q).is_empty() => {
                let pick = c
                    .to_digit(10)
                    .and_then(|d| usize::try_from(d).ok())
                    .and_then(|d| picks(&q.text).into_iter().nth(d.checked_sub(1)?));
                match pick {
                    Some(p) => {
                        p.trim_start_matches("★ ").clone_into(self.draft_mut(&q));
                        self.confirm = true;
                    }
                    None => self.draft_mut(&q).push(c),
                }
            }
            KeyCode::Char(c) if !ctrl => {
                self.confirm = false;
                self.draft_mut(&q).push(c);
            }
            _ => {}
        }
        Action::None
    }

    /// The keys, for the board's bottom line.
    #[must_use]
    pub const fn help(&self) -> &'static str {
        if self.confirm {
            "⏎ send · esc keep editing · ↑↓ another question"
        } else {
            "type to answer · 1–9 quick answer · ⏎ review · ↑↓ question · ⌃o its tab · ⇥ tabs · ⌃c quit"
        }
    }

    /// Draws the tab.
    pub fn draw(&self, frame: &mut Frame, area: Rect, questions: &[QuestionRow], now: &str) {
        if questions.is_empty() {
            frame.render_widget(
                Paragraph::new(vec![
                    Line::raw(""),
                    Line::from("No open questions").bold(),
                    Line::from("cooks and sous-chefs ask here; you answer here").dim(),
                ])
                .centered()
                .block(Block::bordered().border_type(BorderType::Rounded)),
                area,
            );
            return;
        }
        let narrow = area.width < 100;
        let (list_area, detail_area) = if narrow {
            let list_h = u16::try_from(questions.len())
                .unwrap_or(u16::MAX)
                .saturating_add(2)
                .min(area.height / 3);
            let [l, d] =
                Layout::vertical([Constraint::Length(list_h), Constraint::Min(8)]).areas(area);
            (l, d)
        } else {
            let [l, d] =
                Layout::horizontal([Constraint::Percentage(36), Constraint::Percentage(64)])
                    .areas(area);
            (l, d)
        };
        self.draw_list(frame, list_area, questions, now);
        if let Some(q) = self.current(questions) {
            self.draw_detail(frame, detail_area, q, now);
        }
    }

    fn draw_list(&self, frame: &mut Frame, area: Rect, questions: &[QuestionRow], now: &str) {
        let width = usize::from(area.width.saturating_sub(4));
        let mut lines = Vec::new();
        let compact = area.height
            < u16::try_from(questions.len().saturating_mul(3))
                .unwrap_or(u16::MAX)
                .saturating_add(2);
        for (i, q) in questions.iter().enumerate().filter(|_| compact) {
            let on = i == self.selected;
            let head = format!("Q{} {} · ", q.n, q.who);
            let room = width.saturating_sub(head.chars().count() + 2);
            let gist: String = q.text.chars().take(room).collect();
            let style = if on {
                Style::new().fg(Color::Cyan).bold()
            } else {
                Style::new()
            };
            lines.push(Line::from(vec![
                Span::styled(if on { "▌ " } else { "  " }, style),
                Span::styled(head, style),
                if on {
                    Span::from(gist)
                } else {
                    Span::from(gist).dim()
                },
            ]));
        }
        for (i, q) in questions.iter().enumerate().filter(|_| !compact) {
            let on = i == self.selected;
            let bar = if on {
                Span::from("▌ ").fg(Color::Cyan)
            } else {
                Span::from("  ")
            };
            let who = if on {
                Span::from(q.who.clone()).bold().fg(Color::Cyan)
            } else {
                Span::from(q.who.clone()).bold()
            };
            let drafted = if self.draft(q).is_empty() {
                Span::from("")
            } else {
                Span::from("  ✎").fg(Color::Yellow)
            };
            lines.push(Line::from(vec![
                bar.clone(),
                who,
                Span::from(format!("  Q{} · {}", q.n, ago(&q.asked_at, now))).dim(),
                drafted,
            ]));
            let gist: String = q.text.chars().take(width.saturating_sub(2)).collect();
            let gist = if q.text.chars().count() > width.saturating_sub(2) {
                format!("{}…", gist.trim_end())
            } else {
                gist
            };
            lines.push(Line::from(vec![
                bar,
                if on {
                    Span::from(gist)
                } else {
                    Span::from(gist).dim()
                },
            ]));
            lines.push(Line::raw(""));
        }
        frame.render_widget(
            Paragraph::new(lines).block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .title(format!(" {} waiting ", questions.len())),
            ),
            area,
        );
    }

    fn draw_detail(&self, frame: &mut Frame, area: Rect, q: &QuestionRow, now: &str) {
        let options = picks(&q.text);
        let chip = |i: usize, p: &str| {
            vec![
                Span::from(format!(" {} ", i + 1))
                    .fg(Color::Black)
                    .bg(Color::Cyan),
                Span::from(format!(" {p} ")).fg(Color::Cyan),
            ]
        };
        let inline: usize = options.iter().map(|p| p.chars().count() + 7).sum();
        // One row when they fit, else one per line.
        let chips: Vec<Line> = if inline <= usize::from(area.width) {
            vec![Line::from(
                options
                    .iter()
                    .enumerate()
                    .flat_map(|(i, p)| {
                        let mut c = chip(i, p);
                        c.push(Span::from("  "));
                        c
                    })
                    .collect::<Vec<_>>(),
            )]
        } else {
            options
                .iter()
                .enumerate()
                .map(|(i, p)| Line::from(chip(i, p)))
                .collect()
        };
        let chips_h = if options.is_empty() {
            0
        } else {
            u16::try_from(
                chips
                    .iter()
                    .map(|l| l.width().div_ceil(usize::from(area.width.max(1))).max(1))
                    .sum::<usize>(),
            )
            .unwrap_or(1)
            .saturating_add(1)
        };
        let inner = usize::from(area.width.saturating_sub(4).max(1));
        let rendered = render(&q.text, !options.is_empty());
        let text_rows = rendered
            .iter()
            .map(|l| l.width().div_ceil(inner).max(1))
            .sum::<usize>();
        let question_h = u16::try_from(text_rows)
            .unwrap_or(u16::MAX)
            .saturating_add(3)
            .min(area.height.saturating_mul(3) / 5);
        let draft_rows = self
            .draft(q)
            .chars()
            .count()
            .div_ceil(inner.saturating_sub(2).max(1));
        let answer_h = u16::try_from(draft_rows)
            .unwrap_or(u16::MAX)
            .saturating_add(4)
            .max(if area.height < 30 { 5 } else { 8 });
        let [question_area, chips_area, answer_area, _] = Layout::vertical([
            Constraint::Length(question_h),
            Constraint::Length(chips_h),
            Constraint::Length(answer_h),
            Constraint::Min(0),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(
                std::iter::once(Line::raw(""))
                    .chain(rendered)
                    .collect::<Vec<_>>(),
            )
            .wrap(Wrap { trim: true })
            .block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .title(Line::from(vec![
                        Span::from(format!(" {} ", q.who)).bold(),
                        Span::from(format!("· Q{} · asked {} ago ", q.n, ago(&q.asked_at, now)))
                            .dim(),
                    ])),
            ),
            question_area,
        );
        if !options.is_empty() {
            frame.render_widget(Paragraph::new(chips).wrap(Wrap { trim: false }), chips_area);
        }
        self.draw_answer(frame, answer_area, q, !options.is_empty());
    }

    /// The answer box: big, bright, the one place keys go.
    fn draw_answer(&self, frame: &mut Frame, answer_area: Rect, q: &QuestionRow, has_picks: bool) {
        let draft = self.draft(q);
        let (title, color, body) = if self.confirm {
            (
                format!(" send to {}? ⏎ yes · esc edit ", q.who),
                Color::Green,
                Line::from(draft.to_owned()).bold(),
            )
        } else if draft.is_empty() {
            (
                " ✎ your answer ".to_owned(),
                Color::Cyan,
                Line::from(vec![
                    Span::from("▏").fg(Color::Cyan),
                    Span::from(if has_picks {
                        "type an answer, or press a number"
                    } else {
                        "type an answer"
                    })
                    .dim(),
                ]),
            )
        } else {
            (
                " ✎ your answer · ⏎ review ".to_owned(),
                Color::Cyan,
                Line::from(vec![
                    Span::from(draft.to_owned()),
                    Span::from("▏").fg(Color::Cyan),
                ]),
            )
        };
        frame.render_widget(
            Paragraph::new(vec![Line::raw(""), body])
                .wrap(Wrap { trim: false })
                .block(
                    Block::bordered()
                        .border_type(BorderType::Thick)
                        .border_style(Style::new().fg(color))
                        .padding(ratatui::widgets::Padding::horizontal(2))
                        .title(Line::from(title).bold().fg(color)),
                ),
            answer_area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyEventKind;

    fn q(n: u32, text: &str) -> QuestionRow {
        QuestionRow {
            task: "eu-sous".into(),
            who: "sous-chef · eu".into(),
            n,
            asked_at: "2026-12-17T10:00:00Z".into(),
            text: text.into(),
        }
    }

    fn press(inbox: &mut Inbox, qs: &[QuestionRow], code: KeyCode) -> Action {
        inbox.key(
            KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Press,
                state: ratatui::crossterm::event::KeyEventState::NONE,
            },
            qs,
        )
    }

    #[test]
    fn options_in_parentheses_become_picks() {
        assert_eq!(
            picks("Push #107 and open its PR? (yes / not yet)"),
            ["yes", "not yet"]
        );
        assert_eq!(
            picks("Which base? (main, the #89 branch or wait)"),
            ["main", "the #89 branch", "wait"]
        );
        assert_eq!(picks("Restart the cook for #75?"), ["yes", "not yet"]);
    }

    #[test]
    fn lettered_options_become_picks_with_the_recommended_one_starred() {
        let text = "Push #107? Options: (a) yes, push and open the PR (recommended); (b) not yet, run one more inspection first; (c) no, hold it.";
        assert_eq!(
            picks(text),
            [
                "★ yes, push and open the PR",
                "not yet, run one more inspection first",
                "no, hold it"
            ]
        );
        let qs = [q(1, text)];
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Char('1'));
        assert_eq!(
            press(&mut inbox, &qs, KeyCode::Enter),
            Action::Send {
                task: "eu-sous".into(),
                n: 1,
                text: "yes, push and open the PR".into()
            }
        );
        assert!(lettered("Only (a) one option").is_empty());
    }

    #[test]
    fn open_questions_and_single_items_offer_no_picks() {
        assert!(picks("What should the guide call the reviewer?").is_empty());
        assert!(picks("Rename it (it is long)?").is_empty());
        assert!(picks("").is_empty());
    }

    #[test]
    fn typing_then_two_enters_sends_and_drafts_stay_per_question() {
        let qs = [q(1, "Push? (yes / not yet)"), q(2, "Which name?")];
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Down);
        for c in "Reviewer".chars() {
            press(&mut inbox, &qs, KeyCode::Char(c));
        }
        press(&mut inbox, &qs, KeyCode::Up);
        assert_eq!(press(&mut inbox, &qs, KeyCode::Char('2')), Action::None);
        assert_eq!(
            press(&mut inbox, &qs, KeyCode::Enter),
            Action::Send {
                task: "eu-sous".into(),
                n: 1,
                text: "not yet".into()
            }
        );
        press(&mut inbox, &qs, KeyCode::Down);
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), Action::None);
        assert_eq!(
            press(&mut inbox, &qs, KeyCode::Enter),
            Action::Send {
                task: "eu-sous".into(),
                n: 2,
                text: "Reviewer".into()
            }
        );
    }

    #[test]
    fn an_empty_answer_is_never_sent_and_esc_backs_out() {
        let qs = [q(1, "Which name?")];
        let mut inbox = Inbox::default();
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), Action::None);
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), Action::None);
        press(&mut inbox, &qs, KeyCode::Char('x'));
        press(&mut inbox, &qs, KeyCode::Enter);
        press(&mut inbox, &qs, KeyCode::Esc);
        assert_eq!(press(&mut inbox, &qs, KeyCode::Char('y')), Action::None);
        assert_eq!(inbox.draft(&qs[0]), "xy");
        assert_eq!(
            press(&mut Inbox::default(), &[], KeyCode::Esc),
            Action::Quit
        );
    }

    #[test]
    fn a_question_reads_as_ask_then_one_line_per_fact() {
        let text = "Push #107 to GitHub? It is committed (`58ad5f11`). Not done: the **full** tests. Options: (a) yes; (b) no";
        let lines: Vec<String> = render(text, true).iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "Push #107 to GitHub?",
                "",
                "It is committed (58ad5f11).",
                "Not done: the full tests."
            ]
        );
        let plain: Vec<String> = render("Which name?", false)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(plain, ["Which name?"]);
        let bullets: Vec<String> = render("Go? Why:\n- one\n- two", false)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(bullets, ["Go?", "", "Why:", "  • one", "  • two"]);
    }

    #[test]
    fn inline_marks_survive_unclosed_and_lone_hashes() {
        let text: String = inline("a `b c and **d # 4", Style::new())
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert_eq!(text, "a `b c and **d # 4");
        assert!(inline("", Style::new()).is_empty());
    }

    #[test]
    fn ago_reads_minutes_hours_and_days() {
        assert_eq!(ago("2026-12-17T10:00:00Z", "2026-12-17T10:12:00Z"), "12m");
        assert_eq!(ago("2026-12-17T10:00:00Z", "2026-12-17T13:30:00Z"), "3h");
        assert_eq!(ago("2026-12-14T10:00:00Z", "2026-12-17T10:00:00Z"), "3d");
        assert_eq!(ago("bad", "2026-12-17T10:00:00Z"), "");
    }
}
