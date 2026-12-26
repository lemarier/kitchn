//! The board's Questions tab: the open questions as cards, the selected one in
//! full with its quick answers, and an answer box that is always live.
//!
//! Typing goes straight into the selected question's answer (each question
//! keeps its own draft). Enter, or a click on an option, opens a confirm box
//! that names the question and the exact answer; Enter there sends it, Esc
//! goes back. A digit in an empty box picks a quick answer. A sent question
//! leaves the list at once.

use std::collections::{HashMap, HashSet};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

use crate::board::look;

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
    /// Its answer, once given.
    pub answer: Option<Answer>,
    /// The quick answers: the asker's own (`--option`), else read from the
    /// text. A recommended one starts with ★.
    pub options: Vec<String>,
    /// What each option does, in the options' order, when the asker said.
    pub notes: Vec<Option<String>>,
    /// The background the asker gave apart from the question.
    pub why: Option<String>,
    /// Whether the options were read from the text (so the text lists them).
    pub parsed: bool,
    /// What a yes would do, as the asker said.
    pub action: Option<kitchn_core::AskAction>,
    /// The task it is about, when not the asker.
    pub about: Option<String>,
    /// For a push or a pull request: what it would send.
    pub push: Option<crate::push::PushPreview>,
    /// Asked of the owner by a sous-chef (not a worker asking its
    /// sous-chef): it waits on the owner.
    pub to_owner: bool,
}

/// How a question was answered.
#[derive(Debug, Clone)]
pub struct Answer {
    /// The answer.
    pub text: String,
    /// Who answered: `owner`, `sous-chef`.
    pub by: String,
    /// When (ISO UTC).
    pub at: String,
    /// Why it is not typed into the asker's tab yet
    /// ([`crate::ask::waiting_line`]); none once it is.
    pub waits: Option<String>,
}

/// The list not shown, as the one shown counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Others {
    /// Its questions.
    pub count: usize,
    /// Its answers not typed yet.
    pub waiting: usize,
}

impl Others {
    /// Counts `questions`.
    #[must_use]
    pub fn of(questions: &[QuestionRow]) -> Self {
        Self {
            count: questions.len(),
            waiting: questions.iter().filter(|q| q.waits().is_some()).count(),
        }
    }
}

impl QuestionRow {
    /// Why its answer is not typed yet, when it waits.
    #[must_use]
    pub fn waits(&self) -> Option<&str> {
        self.answer.as_ref()?.waits.as_deref()
    }

    /// The board's row for a stored question, asked by `who`.
    #[must_use]
    pub fn new(q: &kitchn_core::Question, who: String) -> Self {
        Self {
            task: q.task.to_string(),
            who,
            n: q.n,
            asked_at: q.asked_at.clone(),
            text: q.text.clone(),
            options: if q.options.is_empty() {
                picks(&q.text)
            } else {
                q.options
                    .iter()
                    .zip(1..)
                    .map(|(o, n)| {
                        if q.recommended == Some(n) {
                            format!("★ {o}")
                        } else {
                            o.clone()
                        }
                    })
                    .collect()
            },
            notes: (1..)
                .zip(&q.options)
                .map(|(n, _)| q.notes.get(&n).cloned())
                .collect(),
            why: q.why.clone(),
            parsed: q.options.is_empty(),
            action: q.action,
            about: q.about.clone(),
            push: None,
            to_owner: false,
            answer: q.answer.clone().map(|text| Answer {
                text,
                by: q.answered_by.clone().unwrap_or_default(),
                at: q.answered_at.clone().unwrap_or_default(),
                waits: None,
            }),
        }
    }
}

/// What a click landed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    /// A question in the list, by position.
    Question(usize),
    /// A row of the answer picker: an option, or the typed answer.
    Pick(usize),
    /// The "more" under a background cut short: shows it whole.
    More,
}

/// An answer waiting for its confirmation, fixed when the box opened: a
/// refresh that reorders the list cannot change what Enter sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// The task (or `<project>-sous`) that asked.
    pub task: String,
    /// The question's number.
    pub n: u32,
    /// What it asks, its first line.
    pub ask: String,
    /// The answer Enter sends.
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
    /// Enter on a question to post with nothing picked: say to pick
    /// first. Nothing is sent.
    PickFirst(String),
    /// Leave the board.
    Quit,
}

/// An option's first sentence, cut to 70 characters.
fn short(option: &str) -> String {
    let first = option
        .split_inclusive(". ")
        .next()
        .unwrap_or(option)
        .trim()
        .trim_end_matches(['.', ';', ',', ' ']);
    if first.chars().count() > 70 {
        let mut c: String = first.chars().take(69).collect();
        c.push('…');
        c
    } else {
        first.to_owned()
    }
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
            let lead = raw
                .strip_prefix("recommended:")
                .or_else(|| raw.strip_prefix("recommended,"));
            let recommended = raw.contains("(recommended)") || lead.is_some();
            let option = short(
                lead.unwrap_or(raw)
                    .replace("(recommended)", "")
                    .trim()
                    .trim_end_matches([';', ',', '.', ' '])
                    .trim_end_matches(" or")
                    .trim(),
            );
            let letter = char::from(b'a'.saturating_add(u8::try_from(i).unwrap_or(0)));
            (!option.is_empty()).then(|| {
                if recommended {
                    format!("★ {letter} · {option}")
                } else {
                    format!("{letter} · {option}")
                }
            })
        })
        .collect()
}

/// Options labelled with capitals: "A (recommended): amend the ADR. More.
/// B: a full store. C: keep it in the web page." Each becomes "A · amend the
/// ADR", its first sentence, cut to fit; the recommended one starred.
fn labelled(text: &str) -> Vec<String> {
    let mut found: Vec<(char, usize, usize, bool)> = Vec::new();
    let mut from = 0;
    for letter in 'A'..='I' {
        let at_start = |at: usize| {
            at == 0
                || text.get(..at).is_some_and(|before| {
                    before.ends_with('\n')
                        || before.ends_with(". ")
                        || before.ends_with("? ")
                        || before.ends_with(": ")
                        || before.ends_with("; ")
                })
        };
        let candidates = [
            (format!("{letter} (recommended): "), true),
            (format!("{letter}: "), false),
        ];
        let hit = candidates
            .iter()
            .filter_map(|(m, rec)| {
                let rest = text.get(from..)?;
                rest.match_indices(m.as_str())
                    .map(|(i, _)| from + i)
                    .find(|&at| at_start(at))
                    .map(|at| (at, at + m.len(), *rec))
            })
            .min_by_key(|h| h.0);
        let Some((start, end, rec)) = hit else { break };
        found.push((letter, start, end, rec));
        from = end;
    }
    if found.len() < 2 {
        return Vec::new();
    }
    found
        .iter()
        .enumerate()
        .filter_map(|(i, &(letter, _, end, rec))| {
            let stop = found.get(i + 1).map_or(text.len(), |n| n.1);
            let body = text.get(end..stop)?.trim();
            let short = short(body);
            let star = if rec { "★ " } else { "" };
            Some(format!("{star}{letter} · {short}"))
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
    let labelled = labelled(text);
    if !labelled.is_empty() {
        return labelled;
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

/// Whole minutes from `at` to `now` (both ISO UTC), if both read and `at`
/// is not later.
#[must_use]
pub fn minutes_between(at: &str, now: &str) -> Option<i64> {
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
    let (a, b) = (minutes(at)?, minutes(now)?);
    (b >= a).then_some(b - a)
}

/// How long ago `at` was, from `now` (both ISO UTC): "12m", "3h", "2d".
fn ago(at: &str, now: &str) -> String {
    match minutes_between(at, now) {
        Some(m) if m < 1 => "now".into(),
        Some(m) if m < 60 => format!("{m}m"),
        Some(m) if m < 60 * 48 => format!("{}h", m / 60),
        Some(m) => format!("{}d", m / (60 * 24)),
        None => String::new(),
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
                    Span::styled(code.0.to_owned(), base.fg(crate::palette::BUSY)),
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
                    base.fg(crate::palette::ACCENT).bold()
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
    // Laid out by its writer, the ask alone on its first line, then a blank
    // one (as an approval lists its changes): shown as written, the ask in
    // bold, every break and blank line kept.
    if let Some((ask, rest)) = body
        .trim_end()
        .split_once("?\n\n")
        .filter(|(ask, _)| !ask.contains('\n'))
    {
        let mut lines = vec![
            Line::from(inline(&format!("{}?", ask.trim()), Style::new().bold())),
            Line::raw(""),
        ];
        lines.extend(rest.lines().map(|l| Line::raw(l.trim_end().to_owned())));
        return lines;
    }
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
            let mut spans = vec![Span::from("  • ").fg(crate::palette::ACCENT)];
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
            // "Why:" before a list reads as a heading, not a fact.
            if sentence.ends_with(':') {
                lines.push(Line::from(inline(sentence, Style::new().bold())));
                continue;
            }
            let mut spans = vec![Span::from("· ").dim()];
            match lead {
                Some((label, rest)) => {
                    spans.push(Span::from(format!("{label}: ")).fg(crate::palette::ASK));
                    spans.extend(inline(rest, Style::new()));
                }
                None => spans.extend(inline(sentence, Style::new())),
            }
            lines.push(Line::from(spans));
        }
    }
    lines
}

/// "12m ago", "just now", or nothing when the time cannot be read.
fn ago_phrase(at: &str, now: &str) -> String {
    match ago(at, now).as_str() {
        "" => String::new(),
        "now" => "just now".into(),
        a => format!("{a} ago"),
    }
}

/// The Questions tab's state.
#[derive(Debug, Default)]
pub struct Inbox {
    /// The selected question, by position.
    pub selected: usize,
    /// Drafts, by question (task, number).
    drafts: HashMap<(String, u32), String>,
    /// The row picked and the question it was picked on: an option, or past
    /// the last one, the typed answer. A list that changes under the owner
    /// never moves a pick to another question.
    picked: Option<((String, u32), usize)>,
    /// Showing the answered questions instead of the open ones.
    pub history: bool,
    /// Where the last frame put each clickable thing.
    hits: std::cell::RefCell<Vec<(Rect, Click)>>,
    /// The answer the confirm box shows, while it is open.
    confirm: Option<Pending>,
    /// Questions answered from here that a refresh may still list as open:
    /// they stay off the list until the records say they are answered.
    sent: HashSet<(String, u32)>,
    /// Whether the last frame showed the confirm box's answer whole; Enter
    /// sends only then.
    fits: std::cell::Cell<bool>,
    /// How far a question's card is scrolled, when it is too long for its
    /// pane: the question and the rows scrolled past.
    scrolled: Option<((String, u32), u16)>,
    /// The last frame's card: how far it can scroll, and whether rows wait
    /// below.
    room: std::cell::Cell<(u16, bool)>,
    /// Where the last frame drew the question's card, for the wheel.
    card: std::cell::Cell<Rect>,
    /// The question whose background shows whole on a phone (`more`).
    why_open: Option<(String, u32)>,
}

impl Inbox {
    /// The selected question.
    #[must_use]
    pub fn current<'a>(&self, questions: &'a [QuestionRow]) -> Option<&'a QuestionRow> {
        questions.get(self.selected).or_else(|| questions.last())
    }

    /// The list on show: the open questions, or the answered ones.
    #[must_use]
    pub fn shown<'a>(
        &self,
        open: &'a [QuestionRow],
        answered: &'a [QuestionRow],
    ) -> &'a [QuestionRow] {
        if self.history { answered } else { open }
    }

    /// The answer waiting for confirmation, if the box is open.
    #[must_use]
    pub const fn confirming(&self) -> Option<&Pending> {
        self.confirm.as_ref()
    }

    /// Forgets the questions answered from here that a fresh read lists as
    /// answered: from then on the records keep them off the open list.
    pub fn settle(&mut self, answered: &[QuestionRow]) {
        self.sent
            .retain(|(task, n)| !answered.iter().any(|q| q.task == *task && q.n == *n));
    }

    /// Takes the questions answered from here off `open`, however old the
    /// read that listed them.
    pub fn hide_sent(&self, open: &mut Vec<QuestionRow>) {
        open.retain(|q| !self.sent.contains(&(q.task.clone(), q.n)));
    }

    /// Closes the confirm box without sending.
    pub fn cancel(&mut self) {
        self.confirm = None;
    }

    /// Lists question `n` of `task` again, after its answer was not sent,
    /// its draft as it was.
    pub fn unsent(&mut self, task: &str, n: u32) {
        self.sent.remove(&(task.to_owned(), n));
    }

    /// Forgets the draft of question `n` of `task`, once its answer is sent.
    pub fn answered(&mut self, task: &str, n: u32) {
        self.drafts.remove(&(task.to_owned(), n));
    }

    /// Keeps the selection on the list after it changed.
    pub fn clamp(&mut self, len: usize) {
        self.selected = self.selected.min(len.saturating_sub(1));
    }

    fn draft_mut(&mut self, q: &QuestionRow) -> &mut String {
        self.drafts.entry((q.task.clone(), q.n)).or_default()
    }

    /// Whether Enter sends something now: the highlighted option, or a
    /// typed answer that is not blank.
    #[must_use]
    pub fn can_send(&self, q: &QuestionRow) -> bool {
        self.at(q)
            .is_some_and(|at| at < q.options.len() || !self.draft(q).trim().is_empty())
    }

    fn draft(&self, q: &QuestionRow) -> &str {
        self.drafts
            .get(&(q.task.clone(), q.n))
            .map_or("", String::as_str)
    }

    /// Whether a cell is on the card the last frame drew.
    #[must_use]
    pub fn on_card(&self, column: u16, row: u16) -> bool {
        self.card
            .get()
            .contains(ratatui::layout::Position::new(column, row))
    }

    /// What sits at a screen cell, from the last frame.
    #[must_use]
    pub fn hit(&self, column: u16, row: u16) -> Option<Click> {
        self.hits
            .borrow()
            .iter()
            .find(|(r, _)| r.contains(ratatui::layout::Position::new(column, row)))
            .map(|(_, c)| *c)
    }

    /// Shows question `q`'s background whole, or cut short again.
    pub fn show_why(&mut self, q: &QuestionRow) {
        let this = (q.task.clone(), q.n);
        self.why_open = if self.why_open.as_ref() == Some(&this) {
            None
        } else {
            Some(this)
        };
    }

    /// Scrolls question `q`'s card a row down or up, when it is longer
    /// than its pane.
    pub fn scroll(&mut self, q: &QuestionRow, down: bool) {
        let at = self.offset(q);
        let (most, _) = self.room.get();
        let to = if down {
            at.saturating_add(1).min(most)
        } else {
            at.saturating_sub(1)
        };
        self.scrolled = Some(((q.task.clone(), q.n), to));
    }

    /// Whether the last card drawn had rows below its pane, or scrolled.
    #[must_use]
    pub fn scrolls(&self) -> bool {
        self.room.get().0 > 0
    }

    /// How far question `q`'s card is scrolled.
    fn offset(&self, q: &QuestionRow) -> u16 {
        match &self.scrolled {
            Some(((task, n), at)) if *task == q.task && *n == q.n => *at,
            Some(_) | None => 0,
        }
    }

    /// Puts the picker's cursor on row `i` of question `q`.
    pub fn choose(&mut self, q: &QuestionRow, i: usize) {
        self.picked = Some(((q.task.clone(), q.n), i));
    }

    /// The row of `q`'s picker the cursor is on: the one picked on this
    /// very question, else its draft, else its recommended option (★),
    /// else its first. A question to post starts on none, so Enter alone
    /// never posts.
    fn at(&self, q: &QuestionRow) -> Option<usize> {
        match &self.picked {
            Some(((task, n), i)) if *task == q.task && *n == q.n => Some(*i),
            Some(_) | None if !self.draft(q).is_empty() => Some(q.options.len()),
            Some(_) | None if q.action == Some(kitchn_core::AskAction::Post) => None,
            Some(_) | None => Some(recommended(q)),
        }
    }

    /// Moves to another question; nothing picked before counts there.
    pub fn select(&mut self, index: usize, questions: &[QuestionRow]) {
        self.selected = index.min(questions.len().saturating_sub(1));
        self.picked = None;
    }

    /// Whether the selected question's own-answer row is selected: then
    /// every printable key types into it, and no letter is a key.
    #[must_use]
    pub fn typing(&self, questions: &[QuestionRow]) -> bool {
        !self.history
            && self
                .current(questions)
                .is_some_and(|q| self.at(q).is_some_and(|at| at >= q.options.len()))
    }

    /// Whether the owner picked a row of `q` or has a draft for it. A
    /// question without options shows its own-answer row selected before
    /// either: `[` and `]` still change views there.
    #[must_use]
    pub fn begun(&self, q: &QuestionRow) -> bool {
        !self.draft(q).is_empty()
            || self
                .picked
                .as_ref()
                .is_some_and(|((task, n), _)| *task == q.task && *n == q.n)
    }

    /// A key on the tab: ↑↓ pick a row, Enter opens the confirm box for
    /// the highlighted row, ←→ change question. On an option, letters are
    /// keys (`a` answered, `o` its tab, `q` quit) and the digit after the
    /// options opens your own answer; there, every key types. While the
    /// box is open only Enter (send) and Esc (back) count.
    pub fn key(&mut self, key: KeyEvent, questions: &[QuestionRow]) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.confirm.is_some() {
            return self.confirm_key(key, ctrl);
        }
        let letters = !ctrl && !self.typing(questions);
        match key.code {
            KeyCode::Char('c') if ctrl => return Action::Quit,
            KeyCode::Char('q') if letters => return Action::Quit,
            KeyCode::Char('o') if ctrl || letters => return Action::Focus,
            KeyCode::Char('a') if ctrl || letters => {
                self.history = !self.history;
                self.selected = 0;
                self.picked = None;
                return Action::None;
            }
            KeyCode::Up | KeyCode::Left if self.history => {
                self.selected = self.selected.saturating_sub(1);
                return Action::None;
            }
            KeyCode::Down | KeyCode::Right if self.history => {
                self.select(self.selected.saturating_add(1), questions);
                return Action::None;
            }
            KeyCode::Esc if self.history => {
                self.history = false;
                self.selected = 0;
                return Action::None;
            }
            _ if self.history => return Action::None,
            KeyCode::Left => {
                self.select(self.selected.saturating_sub(1), questions);
                return Action::None;
            }
            KeyCode::Right => {
                self.select(self.selected.saturating_add(1), questions);
                return Action::None;
            }
            _ => {}
        }
        let Some(q) = self.current(questions).cloned() else {
            return if key.code == KeyCode::Esc {
                Action::Quit
            } else {
                Action::None
            };
        };
        let options = q.options.clone();
        let typed = options.len();
        let at = self.at(&q);
        let on_option = at.is_none_or(|at| at < typed);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::PageDown => self.scroll(&q, true),
            KeyCode::PageUp => self.scroll(&q, false),
            KeyCode::Down if shift => self.scroll(&q, true),
            KeyCode::Up if shift => self.scroll(&q, false),
            // Nowhere to move and nothing to erase: the answer is not begun.
            KeyCode::Up | KeyCode::Down | KeyCode::Backspace
                if at == Some(typed) && !self.begun(&q) => {}
            KeyCode::Up => self.choose(&q, at.map_or(0, |at| at.saturating_sub(1))),
            KeyCode::Down => {
                self.choose(&q, at.map_or(0, |at| at.saturating_add(1).min(typed)));
            }
            KeyCode::Enter => {
                // Nothing picked yet: nothing to confirm, and the board
                // says what to do.
                let Some(at) = at else {
                    return Action::PickFirst(pick_first(&options));
                };
                let text = options.get(at).map_or_else(
                    || self.draft(&q).trim().to_owned(),
                    |o| o.trim_start_matches("★ ").to_owned(),
                );
                if !text.is_empty() {
                    self.fits.set(false);
                    self.confirm = Some(Pending {
                        ask: first_line(&q.text),
                        task: q.task,
                        n: q.n,
                        text,
                    });
                }
            }
            KeyCode::Esc => self.draft_mut(&q).clear(),
            KeyCode::Char('u') if ctrl => self.draft_mut(&q).clear(),
            KeyCode::Backspace => {
                self.choose(&q, typed);
                self.draft_mut(&q).pop();
            }
            // On an option: m shows a background cut short whole.
            KeyCode::Char('m') if on_option => self.show_why(&q),
            // On an option: a digit picks, the one after them opens your
            // own answer; other keys type nothing.
            KeyCode::Char(c) if on_option => {
                match c.to_digit(10).and_then(|d| usize::try_from(d).ok()) {
                    Some(d) if (1..=typed).contains(&d) => self.choose(&q, d - 1),
                    Some(d) if d == typed + 1 => self.choose(&q, typed),
                    Some(_) | None => {}
                }
            }
            KeyCode::Char(c) if !ctrl => self.draft_mut(&q).push(c),
            _ => {}
        }
        Action::None
    }

    /// A key while the confirm box is open: Enter sends its answer and takes
    /// the question off the list at once, Esc goes back to the picker; any
    /// other key does nothing.
    fn confirm_key(&mut self, key: KeyEvent, ctrl: bool) -> Action {
        match key.code {
            KeyCode::Char('c') if ctrl => Action::Quit,
            KeyCode::Esc => {
                self.confirm = None;
                Action::None
            }
            // Not shown whole, not sent: the box says the window is too small.
            KeyCode::Enter if !self.fits.get() => Action::None,
            KeyCode::Enter => {
                let Some(p) = self.confirm.take() else {
                    return Action::None;
                };
                // The draft stays until the answer is sent: one not sent
                // comes back with its text.
                self.sent.insert((p.task.clone(), p.n));
                self.picked = None;
                Action::Send {
                    task: p.task,
                    n: p.n,
                    text: p.text,
                }
            }
            _ => Action::None,
        }
    }

    /// Draws the tab: the list beside the selected question (the question
    /// under the list on a narrow pane), and over them the confirm box when
    /// open. `others` counts the list not shown (the answered ones, or the
    /// open ones while the answered show).
    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        questions: &[QuestionRow],
        others: Others,
        now: &str,
    ) {
        self.hits.borrow_mut().clear();
        self.card.set(Rect::default());
        self.draw_tab(frame, area, questions, others, now);
        self.draw_box(frame, area);
    }

    /// Draws one question in full in `area`, its answer picker live: the
    /// Tasks list's detail pane. The confirm box is drawn apart, over the
    /// whole board ([`Self::draw_box`]).
    pub fn draw_question(&self, frame: &mut Frame, area: Rect, q: &QuestionRow, now: &str) {
        self.hits.borrow_mut().clear();
        self.draw_card(frame, area, q, now);
    }

    /// The confirm box over `area`, if it is open.
    pub fn draw_box(&self, frame: &mut Frame, area: Rect) {
        if let Some(p) = &self.confirm {
            // Nothing under the box takes a click while it is open.
            self.hits.borrow_mut().clear();
            self.fits.set(draw_confirm(frame, area, p));
        }
    }

    fn draw_tab(
        &self,
        frame: &mut Frame,
        area: Rect,
        questions: &[QuestionRow],
        others: Others,
        now: &str,
    ) {
        if questions.is_empty() {
            let (title, hint) = if self.history {
                ("No answered questions yet.", " shows the open ones")
            } else {
                (
                    "No open questions.",
                    " shows the answered ones; cooks and sous-chefs ask here",
                )
            };
            // Wrapped under the key, never cut: a phone is narrow.
            let room = usize::from(area.width).saturating_sub(5);
            let mut lines = vec![Line::raw(""), Line::from(title).bold(), Line::raw("")];
            for (i, row) in look::wrapped(hint, room).into_iter().enumerate() {
                let key = if i == 0 {
                    Span::from("⌃a ").fg(crate::palette::ACCENT).bold()
                } else {
                    Span::raw("   ")
                };
                lines.push(Line::from(vec![key, Span::from(row).dim()]));
            }
            if others.waiting > 0 {
                let said = format!("{} {}", others.waiting, crate::ask::WAITING);
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::from(said).fg(crate::palette::ASK)));
            }
            frame.render_widget(Paragraph::new(lines), look::inset(area, 1));
            return;
        }
        let Some(q) = self.current(questions) else {
            return;
        };
        let p = look::panes(area, questions.len() * 2 + 4);
        self.draw_list(frame, p.list, questions, others, now);
        p.rule(frame);
        self.draw_card(frame, p.detail, q, now);
    }

    /// The card's rows above the answers in `height` rows: all of `head`
    /// when it fits; else a scrolled window of it, a line saying there is
    /// more, and the branch and its counts kept in sight. `asked` is how
    /// many of its rows are the ask.
    fn fit_card(
        &self,
        head: Vec<Line<'static>>,
        asked: usize,
        q: &QuestionRow,
        height: u16,
        room: usize,
    ) -> Vec<Line<'static>> {
        if u16::try_from(head.len()).is_ok_and(|n| n <= height) {
            self.room.set((0, false));
            return head;
        }
        let summary: Vec<Line<'static>> = q
            .push
            .as_ref()
            .map_or_else(Vec::new, |push| hang_all(push_lines(push, room, 0), room));
        let window = usize::from(height).saturating_sub(1 + summary.len()).max(1);
        let most = head.len().saturating_sub(window);
        let at = usize::from(self.offset(q)).min(most);
        self.room
            .set((u16::try_from(most).unwrap_or(u16::MAX), at < most));
        // The summary's rows: after the ask, a blank and the heading.
        let first = asked + 2;
        let summary_seen =
            summary.is_empty() || (at <= first && at + window >= first + summary.len());
        let hint = match (at < most, summary_seen) {
            (true, true) => "↓ more below: ⇧↓ scrolls",
            (true, false) => "↓ more below: ⇧↓ scrolls · what a yes sends:",
            (false, _) => "↑ more above: ⇧↑ scrolls back",
        };
        let mut shown: Vec<Line<'static>> = head.into_iter().skip(at).take(window).collect();
        shown.push(Line::from(look::cut(hint, room)).fg(crate::palette::ASK));
        if !summary_seen {
            shown.extend(summary);
        }
        shown
    }

    /// The card's top: the ask, its background (folded on a phone until
    /// `more`), then what a yes sends; with how many rows the ask and the
    /// background take.
    fn card_head(&self, q: &QuestionRow, room: usize) -> (Vec<Line<'static>>, usize) {
        let mut head = hang_all(render(&q.text, q.parsed && !q.options.is_empty()), room);
        if let Some(why) = &q.why {
            let whole = !phone(room) || self.why_open.as_ref() == Some(&(q.task.clone(), q.n));
            head.push(Line::raw(""));
            head.extend(why_lines(why, room, whole));
        }
        let asked = head.len();
        if let Some(push) = &q.push {
            head.extend([
                Line::raw(""),
                section("what a yes sends", crate::palette::ASK),
            ]);
            head.extend(hang_all(push_lines(push, room, usize::MAX), room));
        }
        (head, asked)
    }

    /// The selected question filling the pane: who asks and when, what it
    /// asks, its context and what a yes sends, then the answers right
    /// after them.
    fn draw_card(&self, frame: &mut Frame, area: Rect, q: &QuestionRow, now: &str) {
        self.card.set(area);
        let room = usize::from(area.width);
        let to = if q.to_owner {
            "to you"
        } else {
            "to its sous-chef"
        };
        let head = look::spread(
            vec![
                Span::from(format!("Q{}  ", q.n))
                    .fg(crate::palette::ASK)
                    .bold(),
                Span::from(q.who.clone()).bold(),
            ],
            vec![Span::from(format!("{to} · asked {}", ago_phrase(&q.asked_at, now))).dim()],
            room,
        );
        let [head_area, _, inner] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(head), head_area);
        let options = q.options.clone();
        // Each wrapped row keeps the option it belongs to: a click acts on
        // that option, never on digits read back from the text.
        let (answer, owners): (Vec<Line<'static>>, Vec<Option<usize>>) = self
            .answer_lines(q, &options, now)
            .into_iter()
            .enumerate()
            .flat_map(|(k, line)| {
                let owner = k.checked_sub(2);
                hang(line, room).into_iter().map(move |row| (row, owner))
            })
            .unzip();
        let answer_h = u16::try_from(answer.len())
            .unwrap_or(u16::MAX)
            .min(inner.height.saturating_sub(2));
        let [top, bottom] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(answer_h)]).areas(inner);
        // The ask, then what a yes sends, in full when they fit. When they
        // do not, the card scrolls (⇧↓ ⇧↑) above a line saying so, and the
        // branch and its counts stay in sight just before the answers.
        let (head, asked) = self.card_head(q, room);
        let head = self.fit_card(head, asked, q, top.height, room);
        // The answers follow what is asked, not the foot of the pane.
        let used = u16::try_from(head.len())
            .unwrap_or(u16::MAX)
            .min(top.height);
        let top = Rect {
            height: used,
            ..top
        };
        let bottom = Rect {
            y: top.y.saturating_add(used),
            ..bottom
        };
        // A tap on "more" shows the background whole.
        if let Some(at) = head.iter().position(|l| l.to_string() == MORE) {
            let y = top.y.saturating_add(u16::try_from(at).unwrap_or(u16::MAX));
            self.hits
                .borrow_mut()
                .push((Rect::new(top.x, y, top.width, 1), Click::More));
        }
        frame.render_widget(Paragraph::new(head), top);
        // Each answer line is one row (wrapped above), so clicks and the
        // cursor map directly. Picker rows start after the blank and heading.
        if q.answer.is_none() {
            let mut hits = self.hits.borrow_mut();
            for (i, owner) in owners.iter().enumerate() {
                let y = u16::try_from(i).unwrap_or(u16::MAX);
                if y >= bottom.height {
                    break;
                }
                if let Some(pick) = owner {
                    hits.push((
                        Rect::new(bottom.x, bottom.y + y, bottom.width, 1),
                        Click::Pick(*pick),
                    ));
                }
            }
        }
        frame.render_widget(Paragraph::new(answer.clone()), bottom);
        if q.answer.is_none() && self.at(q).is_some_and(|at| at >= options.len()) {
            // The real cursor after the typed text, so the terminal blinks it.
            let last = answer.len().saturating_sub(1);
            let col = if self.draft(q).is_empty() {
                // Before the "type your own answer" hint: `❯ 4. `.
                4 + options.len().saturating_add(1).to_string().len()
            } else {
                answer.last().map_or(0, Line::width)
            };
            let row = u16::try_from(last).unwrap_or(u16::MAX);
            if row < bottom.height {
                let col = u16::try_from(col)
                    .unwrap_or(0)
                    .min(bottom.width.saturating_sub(1));
                frame.set_cursor_position((bottom.x + col, bottom.y + row));
            }
        }
    }

    /// The list: a heading with the count, each question on two lines (who
    /// and whom it waits on, then its text), one line each when short of
    /// room, and the other list's count below.
    fn draw_list(
        &self,
        frame: &mut Frame,
        area: Rect,
        questions: &[QuestionRow],
        others: Others,
        now: &str,
    ) {
        let room = usize::from(area.width);
        let (title, color, other) = if self.history {
            ("ANSWERED", crate::palette::GOOD, "OPEN")
        } else {
            ("WAITING", crate::palette::ASK, "ANSWERED")
        };
        let mut lines = vec![look::spread(
            vec![Span::from(title).fg(color).bold()],
            vec![Span::from(questions.len().to_string()).fg(color)],
            room,
        )];
        // Two lines each where they fit, with the heading and the foot.
        let compact = usize::from(area.height) < questions.len() * 2 + 3;
        let each = if compact { 1 } else { 2 };
        let room_rows = usize::from(area.height).saturating_sub(3).max(1);
        let first = (self.selected * each + each).saturating_sub(room_rows) / each;
        let mut hits = self.hits.borrow_mut();
        for (i, q) in questions.iter().enumerate().skip(first) {
            let on = i == self.selected;
            let y = area
                .y
                .saturating_add(u16::try_from(lines.len()).unwrap_or(u16::MAX));
            if y >= area.bottom() {
                break;
            }
            let h = u16::try_from(each).unwrap_or(1).min(area.bottom() - y);
            hits.push((Rect::new(area.x, y, area.width, h), Click::Question(i)));
            let glyph = if q.waits().is_some() {
                Span::from("… ").fg(crate::palette::ASK).bold()
            } else if q.answer.is_some() {
                Span::from("✓ ").fg(crate::palette::GOOD).bold()
            } else {
                Span::from("? ").fg(crate::palette::ASK).bold()
            };
            let who = Span::from(format!("Q{} {}", q.n, q.who));
            let drafted = if self.draft(q).is_empty() { "" } else { "✎ " };
            let to = match (&q.answer, q.to_owner) {
                (Some(a), _) if a.waits.is_some() => format!("waiting {:>3}", ago(&a.at, now)),
                (Some(a), _) => format!("{} {:>3}", a.by, ago(&a.at, now)),
                (None, true) => format!("{drafted}→ you {:>3}", ago(&q.asked_at, now)),
                (None, false) => format!("{drafted}→ sous {:>3}", ago(&q.asked_at, now)),
            };
            if compact {
                lines.push(look::spread(
                    vec![
                        look::marker(on),
                        glyph,
                        Span::from(format!("Q{} ", q.n)).bold(),
                        if on {
                            Span::from(first_line(&q.text))
                                .fg(crate::palette::ACCENT)
                                .bold()
                        } else {
                            Span::from(first_line(&q.text))
                        },
                    ],
                    vec![Span::from(to).dim()],
                    room,
                ));
                continue;
            }
            lines.push(look::spread(
                vec![
                    look::marker(on),
                    glyph,
                    if on {
                        who.fg(crate::palette::ACCENT).bold()
                    } else {
                        who
                    },
                ],
                vec![Span::from(to).dim()],
                room,
            ));
            lines.push(Line::from(vec![
                Span::raw("    "),
                Span::from(look::cut(&first_line(&q.text), room.saturating_sub(4))).dim(),
            ]));
        }
        drop(hits);
        lines.push(Line::raw(""));
        lines.push(look::spread(
            vec![
                Span::from(other).dim().bold(),
                Span::from("  ⌃a").fg(crate::palette::ACCENT).bold(),
                Span::from(" shows").dim(),
            ],
            if others.waiting == 0 {
                vec![Span::from(others.count.to_string()).dim()]
            } else {
                vec![
                    Span::from(format!("{} waiting", others.waiting)).fg(crate::palette::ASK),
                    Span::from(format!(" · {}", others.count)).dim(),
                ]
            },
            room,
        ));
        frame.render_widget(Paragraph::new(lines), area);
    }

    /// The card's last part: the picker, or the answer already given.
    fn answer_lines(&self, q: &QuestionRow, options: &[String], now: &str) -> Vec<Line<'static>> {
        let mut answer = vec![Line::raw("")];
        if let Some(given) = &q.answer {
            let by = match given.by.as_str() {
                "owner" | "" => "you".to_owned(),
                other => other.to_owned(),
            };
            answer.push(section(
                &format!("✓ answered by {by} · {}", ago_phrase(&given.at, now)),
                crate::palette::GOOD,
            ));
            answer.extend(render(&given.text, false));
            if let Some(waits) = &given.waits {
                answer.push(Line::from(
                    Span::from(waits.clone()).fg(crate::palette::ASK),
                ));
            }
        } else {
            answer.push(section("your answer", crate::palette::ACCENT));
            answer.extend(self.picker_lines(q, options));
        }
        answer
    }

    /// The answer picker, as Claude Code asks: numbered options with a ❯
    /// cursor (none until a question to post has a pick), the last row for a
    /// typed answer.
    fn picker_lines(&self, q: &QuestionRow, options: &[String]) -> Vec<Line<'static>> {
        let typed = options.len();
        let at = self.at(q).map(|at| at.min(typed));
        let row = |i: usize, label: Vec<Span<'static>>| {
            let on = at == Some(i);
            let mut spans = vec![
                if on {
                    Span::from("❯ ").fg(crate::palette::ACCENT).bold()
                } else {
                    Span::from("  ")
                },
                Span::from(format!("{}. ", i + 1)).dim(),
            ];
            spans.extend(label.into_iter().enumerate().map(|(k, s)| {
                // The pick lights up; what follows it stays as it is.
                if on && k == 0 {
                    s.fg(crate::palette::ACCENT).bold()
                } else {
                    s
                }
            }));
            Line::from(spans)
        };
        let mut lines: Vec<Line<'static>> = options
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let mut label = match o.strip_prefix("★ ") {
                    Some(rec) => vec![
                        Span::from(rec.to_owned()),
                        Span::from("  recommended").dim(),
                    ],
                    None => vec![Span::from(o.clone())],
                };
                // What it does, dimmed after the pick, wrapping under it.
                if let Some(note) = q.notes.get(i).and_then(Option::as_ref) {
                    label.push(Span::from(format!(" · {note}")).dim());
                }
                row(i, label)
            })
            .collect();
        let draft = self.draft(q);
        lines.push(if draft.is_empty() {
            let hint = if options.is_empty() {
                "type your answer"
            } else {
                "type your own answer"
            };
            row(typed, vec![Span::from(hint).dim()])
        } else {
            row(typed, vec![Span::from(draft.to_owned())])
        });
        lines
    }
}

/// What stands under a background cut short on a phone.
const MORE: &str = "more ▾";

/// How many rows of a background a phone shows before "more".
const WHY_ROWS: usize = 2;

/// Whether a card `room` columns wide is on a phone.
/// Where a question's picker starts: its recommended option (★), else
/// its first.
fn recommended(q: &QuestionRow) -> usize {
    q.options
        .iter()
        .position(|o| o.starts_with("★ "))
        .unwrap_or(0)
}

/// What Enter with nothing picked says: "pick post, edit or don't post
/// first".
fn pick_first(options: &[String]) -> String {
    let names: Vec<&str> = options.iter().map(|o| o.trim_start_matches("★ ")).collect();
    match names.split_last() {
        None => "pick an answer first".to_owned(),
        Some((only, [])) => format!("pick {only} first"),
        Some((last, rest)) => format!("pick {} or {last} first", rest.join(", ")),
    }
}

fn phone(room: usize) -> bool {
    room < usize::from(look::PHONE)
}

/// A question's background, dimmed and wrapped to `room`, its line breaks
/// kept: whole, or its first [`WHY_ROWS`] rows then [`MORE`].
fn why_lines(why: &str, room: usize, whole: bool) -> Vec<Line<'static>> {
    let rows: Vec<Line<'static>> = why
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .flat_map(|l| wrap_chars(l, room))
        .map(|r| Line::from(r).dim())
        .collect();
    if whole || rows.len() <= WHY_ROWS {
        return rows;
    }
    let mut cut: Vec<Line<'static>> = rows.into_iter().take(WHY_ROWS).collect();
    cut.push(Line::from(MORE).fg(crate::palette::ASK));
    cut
}

/// What a question asks: its first line, up to its first question mark.
fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    line.find("? ")
        .and_then(|at| line.get(..=at))
        .unwrap_or(line)
        .to_owned()
}

/// `text` wrapped at words to `width` characters, a word longer than a row
/// cut by character, so all of it shows.
fn wrap_chars(text: &str, width: usize) -> Vec<String> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let width = width.max(1);
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    for word in text.split_whitespace() {
        let w = word.width();
        let used = row.width();
        if used > 0 && used + 1 + w <= width {
            row.push(' ');
            row.push_str(word);
            continue;
        }
        if used > 0 {
            rows.push(std::mem::take(&mut row));
        }
        // A word wider than a row is broken by terminal cells: a wide
        // character takes two, and never straddles the edge.
        for ch in word.chars() {
            let cw = ch.width().unwrap_or(0);
            if !row.is_empty() && row.width() + cw > width {
                rows.push(std::mem::take(&mut row));
            }
            row.push(ch);
        }
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

/// The confirm box over the tab: the question's number and first line, and
/// the whole answer Enter sends. True when the answer shows whole; when it
/// cannot, the box says the window is too small instead.
fn draw_confirm(frame: &mut Frame, area: Rect, p: &Pending) -> bool {
    let width = area.width.saturating_sub(4).min(90);
    let room = usize::from(width.saturating_sub(4));
    let prefix = format!("Answer Q{} with: ", p.n);
    let answer = wrap_chars(&format!("{prefix}{}", p.text), room);
    let keys = Line::from(vec![
        Span::from("Enter").bold(),
        Span::from(" send · ").dim(),
        Span::from("Esc").bold(),
        Span::from(" back").dim(),
    ]);
    // Borders, the blank before the keys, the keys.
    let fixed = answer.len().saturating_add(4);
    let height = usize::from(area.height);
    let fits = room >= 10 && fixed <= height;
    let lines = if fits {
        // The ask takes what is left, cut with … when short of room.
        let budget = height.saturating_sub(fixed + 1);
        let mut ask = wrap_chars(&p.ask, room);
        if ask.len() > budget {
            ask.truncate(budget);
            if let Some(last) = ask.last_mut() {
                *last = look::cut(&format!("{last}…"), room);
            }
        }
        let mut lines: Vec<Line<'static>> = ask.into_iter().map(|l| Line::from(l).dim()).collect();
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        let cut = prefix.chars().count();
        for (i, row) in answer.into_iter().enumerate() {
            let at = row.char_indices().nth(cut).map_or(row.len(), |(b, _)| b);
            lines.push(if i == 0 {
                let (head, rest) = row.split_at(at);
                Line::from(vec![
                    Span::from(head.to_owned()).bold(),
                    Span::from(rest.to_owned())
                        .fg(crate::palette::ACCENT)
                        .bold(),
                ])
            } else {
                Line::from(row).fg(crate::palette::ACCENT).bold()
            });
        }
        lines.push(Line::raw(""));
        lines.push(keys);
        lines
    } else {
        let mut lines: Vec<Line<'static>> = wrap_chars(
            "The window is too small to show this answer whole: make it larger, or Esc to go back.",
            room.max(1),
        )
        .into_iter()
        .map(Line::from)
        .collect();
        lines.insert(0, Line::from("Too small").bold().fg(crate::palette::WARN));
        lines
    };
    let rows = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    let [_, row, _] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(rows),
        Constraint::Fill(1),
    ])
    .areas(area);
    let [_, at, _] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(width.max(area.width.min(12))),
        Constraint::Fill(1),
    ])
    .areas(row);
    frame.render_widget(ratatui::widgets::Clear, at);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(crate::palette::ACCENT))
                .padding(ratatui::widgets::Padding::horizontal(1))
                .title(Line::from(format!(" Answer Q{}? ", p.n)).bold()),
        ),
        at,
    );
    fits
}

/// Wraps each line to `width`, see [`hang`].
fn hang_all(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    lines.into_iter().flat_map(|l| hang(l, width)).collect()
}

/// How far a line's wrapped rows are indented: past its leading spaces, a
/// `❯ ` cursor, and a bullet (`· `, `• `) or an option number (`2. `).
fn indent_of(text: &str) -> usize {
    let after = text.trim_start_matches(' ');
    let pad = text.chars().count() - after.chars().count();
    let (body, cursor) = after.strip_prefix("❯ ").map_or((after, 0), |b| (b, 2));
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    let marker = if ["· ", "• "].iter().any(|m| body.starts_with(m)) {
        2
    } else if digits > 0 && body.chars().nth(digits) == Some('.') {
        digits + 2
    } else {
        0
    };
    pad + cursor + marker
}

/// One line wrapped at words to `width`, its continuation rows indented under
/// its text (see [`indent_of`]), each word keeping its style and the spacing
/// between words kept.
fn hang(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthStr;
    if line.width() <= width || width < 8 {
        return vec![line];
    }
    let text = line.to_string();
    let indent = indent_of(&text).min(width / 2);
    let pad = text.len() - text.trim_start_matches(' ').len();
    // Words with their style; None is one space.
    let mut tokens: Vec<Option<(String, Style)>> = Vec::new();
    for span in &line.spans {
        for (i, piece) in span.content.split(' ').enumerate() {
            if i > 0 {
                tokens.push(None);
            }
            if !piece.is_empty() {
                tokens.push(Some((piece.to_owned(), span.style)));
            }
        }
    }
    let first = tokens
        .iter()
        .position(Option::is_some)
        .unwrap_or(tokens.len());
    let mut rows = Vec::new();
    let mut row = vec![Span::from(" ".repeat(pad))];
    let (mut used, mut spaces, mut has_word) = (pad, 0usize, false);
    for token in tokens.into_iter().skip(first) {
        let Some((word, style)) = token else {
            spaces += 1;
            continue;
        };
        let mut word = word;
        loop {
            let w = word.width();
            if has_word && used + spaces + w > width {
                rows.push(Line::from(std::mem::take(&mut row)));
                row.push(Span::from(" ".repeat(indent)));
                used = indent;
            } else if spaces > 0 {
                row.push(Span::from(" ".repeat(spaces)));
                used += spaces;
            }
            spaces = 0;
            // A word longer than the row is broken by cells, never clipped.
            let (head, rest) = split_cells(&word, width.saturating_sub(used));
            if rest.is_empty() || head.is_empty() {
                row.push(Span::styled(word, style));
                used += w;
                has_word = true;
                break;
            }
            used += head.width();
            row.push(Span::styled(head, style));
            has_word = true;
            word = rest;
        }
    }
    rows.push(Line::from(row));
    rows
}

/// `word` split after its first `cells` terminal cells: a wide character
/// never straddles the cut.
fn split_cells(word: &str, cells: usize) -> (String, String) {
    use unicode_width::UnicodeWidthChar;
    let mut used = 0;
    let at = word
        .char_indices()
        .find(|(_, c)| {
            used += c.width().unwrap_or(0);
            used > cells
        })
        .map_or(word.len(), |(i, _)| i);
    (word[..at].to_owned(), word[at..].to_owned())
}

/// A section heading inside the card: "── what a yes sends".
fn section(title: &str, color: Color) -> Line<'static> {
    Line::from(vec![
        Span::from("── ").fg(color),
        Span::from(title.to_owned()).fg(color).bold(),
    ])
}

/// The commits and files a push would send.
fn push_lines(p: &crate::push::PushPreview, width: usize, most: usize) -> Vec<Line<'static>> {
    let clip = crate::board_detail::clip;
    let target =
        p.pr.map_or_else(|| p.branch.clone(), |n| format!("{} → PR #{n}", p.branch));
    let mut lines = vec![Line::from(vec![
        Span::from(format!("{} · ", p.who)).dim(),
        Span::from(clip(&target, width.saturating_sub(p.who.len() + 3))).bold(),
    ])];
    if p.commits.is_empty() {
        lines.push(Line::from("nothing to send: GitHub already has every commit").dim());
        return lines;
    }
    let (add, del): (u64, u64) = p.files.iter().fold((0, 0), |(a, d), f| (a + f.1, d + f.2));
    lines.push(Line::from(vec![
        Span::from(format!(
            "{} commit{} {}",
            p.commits.len(),
            if p.commits.len() == 1 { "" } else { "s" },
            match p.upstream {
                crate::push::Upstream::Pushed => "GitHub does not have yet",
                crate::push::Upstream::NeverPushed => "on a branch never pushed",
                crate::push::Upstream::NoRemote => "with no remote to push to",
            }
        ))
        .dim(),
        Span::from(format!("  ·  {} files ", p.files.len())).dim(),
        Span::from(format!("+{add}")).fg(crate::palette::GOOD),
        Span::from(" "),
        Span::from(format!("−{del}")).fg(crate::palette::BAD),
    ]));
    let bad = p
        .commits
        .iter()
        .filter(|(_, subject)| !crate::push::conventional(subject))
        .count();
    if bad > 0 {
        lines.push(
            Line::from(format!(
                "✗ {bad} not in feat: / fix: form: have the cook reword before pushing"
            ))
            .fg(crate::palette::BAD),
        );
    }
    for (hash, subject) in p.commits.iter().take(most) {
        let mark = if crate::push::conventional(subject) {
            Span::from("  ")
        } else {
            Span::from("✗ ").fg(crate::palette::BAD)
        };
        lines.push(Line::from(vec![
            mark,
            Span::from(format!("{hash} ")).dim(),
            Span::from(clip(subject, width.saturating_sub(hash.len() + 3))),
        ]));
    }
    if p.commits.len() > most && most > 0 {
        lines.push(Line::from(format!("… {} more", p.commits.len() - most)).dim());
    }
    // Counts right-aligned in their own columns, as `git diff --stat` does.
    let shown: Vec<&(String, u64, u64)> = p.files.iter().take(most).collect();
    let column = |n: fn(&(String, u64, u64)) -> u64| {
        shown
            .iter()
            .map(|f| n(f).to_string().len() + 1)
            .max()
            .unwrap_or(0)
    };
    let (aw, dw) = (column(|f| f.1), column(|f| f.2));
    for (path, a, d) in shown {
        let lead = 4 + aw + 2 + dw + 1;
        lines.push(Line::from(vec![
            Span::from(format!("    {:>aw$}", format!("+{a}"))).fg(crate::palette::GOOD),
            Span::from(format!("  {:>dw$} ", format!("−{d}"))).fg(crate::palette::BAD),
            Span::from(clip(path, width.saturating_sub(lead))).dim(),
        ]));
    }
    if p.files.len() > most && most > 0 {
        lines.push(Line::from(format!("  … {} more files", p.files.len() - most)).dim());
    }
    lines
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
            answer: None,
            options: picks(text),
            notes: Vec::new(),
            why: None,
            parsed: true,
            action: None,
            about: None,
            push: None,
            to_owner: true,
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

    /// Enter on the picker opens the confirm box (sending nothing); once it
    /// is drawn, Enter in the box sends.
    fn confirm(inbox: &mut Inbox, qs: &[QuestionRow]) -> Action {
        assert_eq!(press(inbox, qs, KeyCode::Enter), Action::None);
        assert!(inbox.confirming().is_some(), "Enter opened the box");
        drawn(inbox, qs, 120, 30);
        press(inbox, qs, KeyCode::Enter)
    }

    /// The tab drawn at `width` × `height`, row by row.
    fn drawn(inbox: &Inbox, qs: &[QuestionRow], width: u16, height: u16) -> Vec<String> {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
            .unwrap_or_else(|e| unreachable!("{e}"));
        term.draw(|f| inbox.draw(f, f.area(), qs, Others::default(), "2026-12-17T10:05:00Z"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    /// The text inside the confirm box, its rows joined without their borders.
    fn box_text(rows: &[String]) -> String {
        rows.iter()
            .filter_map(|r| {
                let inner = r.split('│').nth(1)?;
                Some(inner.trim().to_owned())
            })
            .collect()
    }

    /// Q33 as the board showed it: three options, the first recommended.
    fn q33() -> QuestionRow {
        let mut row = q(
            33,
            "Make the announcements part of kitchn, for every user? (a) A short file ships in each build. (b) The brief asks once.",
        );
        row.options = vec![
            "★ yes, after the switch-over".into(),
            "fold it into the switch-over cook".into(),
            "not now".into(),
        ];
        row.parsed = false;
        row
    }

    #[test]
    fn enter_opens_a_box_naming_the_question_and_the_whole_answer() {
        let qs = [q33()];
        let mut inbox = Inbox::default();
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), Action::None);
        assert_eq!(
            inbox.confirming(),
            Some(&Pending {
                task: "eu-sous".into(),
                n: 33,
                ask: "Make the announcements part of kitchn, for every user?".into(),
                text: "yes, after the switch-over".into(),
            })
        );
        // On a small screen the box still says exactly what Enter sends.
        let text = drawn(&inbox, &qs, 60, 16).join("\n");
        for want in [
            "Answer Q33?",
            "Make the announcements part of kitchn, for every",
            "Answer Q33 with: yes, after the switch-over",
            "Enter send · Esc back",
        ] {
            assert!(text.contains(want), "{want} not in:\n{text}");
        }
        let anything = (0..16).any(|y| (0..60).any(|x| inbox.hit(x, y).is_some()));
        assert!(!anything, "nothing under the box is clickable");
    }

    #[test]
    fn while_the_box_is_open_only_enter_and_esc_count() {
        let qs = [q33(), q(34, "Other? (yes / no)")];
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Down);
        press(&mut inbox, &qs, KeyCode::Enter);
        let open = inbox.confirming().cloned();
        assert_eq!(
            open.as_ref().map(|p| p.text.as_str()),
            Some("fold it into the switch-over cook")
        );
        let ctrl_a = KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: ratatui::crossterm::event::KeyEventState::NONE,
        };
        assert_eq!(inbox.key(ctrl_a, &qs), Action::None);
        for code in [
            KeyCode::Char('1'),
            KeyCode::Char('3'),
            KeyCode::Char('y'),
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Right,
            KeyCode::Backspace,
        ] {
            assert_eq!(press(&mut inbox, &qs, code), Action::None, "{code:?}");
        }
        assert_eq!(inbox.confirming().cloned(), open, "the box is unchanged");
        assert!(!inbox.history);
        // Esc goes back to the picker, on the same choice, sending nothing.
        assert_eq!(press(&mut inbox, &qs, KeyCode::Esc), Action::None);
        assert!(inbox.confirming().is_none());
        assert_eq!(
            confirm(&mut inbox, &qs),
            Action::Send {
                task: "eu-sous".into(),
                n: 33,
                text: "fold it into the switch-over cook".into()
            }
        );
        assert!(inbox.confirming().is_none());
    }

    #[test]
    fn a_sent_question_stays_off_the_list_until_a_refresh_lists_it_answered() {
        let fresh = || vec![q33(), q(34, "Other? (yes / no)")];
        let mut open = fresh();
        let mut inbox = Inbox::default();
        assert!(matches!(
            confirm(&mut inbox, &open),
            Action::Send { n: 33, .. }
        ));
        inbox.hide_sent(&mut open);
        assert_eq!(open.iter().map(|q| q.n).collect::<Vec<_>>(), [34]);
        // Q34 too, before a refresh: hiding the shown list forgets nothing.
        assert!(matches!(
            confirm(&mut inbox, &open),
            Action::Send { n: 34, .. }
        ));
        inbox.hide_sent(&mut open);
        assert!(open.is_empty());
        // A slow refresh read before either answer was recorded.
        let mut stale = fresh();
        inbox.settle(&[]);
        inbox.hide_sent(&mut stale);
        assert!(stale.is_empty(), "neither comes back");
        // A refresh that lists Q33 answered lets the records keep it off.
        let mut done = q33();
        done.answer = Some(Answer {
            text: "yes, after the switch-over".into(),
            by: "owner".into(),
            at: "2026-12-17T10:06:00Z".into(),
            waits: None,
        });
        inbox.settle(&[done]);
        assert_eq!(
            inbox.sent.iter().map(|(_, n)| *n).collect::<Vec<_>>(),
            [34],
            "Q34 is kept until it is listed answered"
        );
        // An answer that was not taken lists its question again.
        inbox.unsent("eu-sous", 34);
        let mut back = vec![q(34, "Other? (yes / no)")];
        inbox.hide_sent(&mut back);
        assert_eq!(back.len(), 1);
    }

    #[test]
    fn a_word_longer_than_the_row_is_broken_never_clipped() {
        let long = format!("{}END", "x".repeat(117));
        let rows = hang(Line::from(format!("see {long} now")), 40);
        let text: Vec<String> = rows.iter().map(ToString::to_string).collect();
        assert!(rows.iter().all(|r| r.width() <= 40), "{text:#?}");
        assert_eq!(text.concat().matches('x').count(), 117);
        assert!(text.iter().any(|r| r.contains("END")), "{text:#?}");
        assert!(!text.concat().contains('…'), "nothing is cut: {text:#?}");
        // Wide characters count two cells and never straddle the edge.
        let wide = hang(Line::from("界".repeat(30)), 21);
        assert!(wide.iter().all(|r| r.width() <= 21));
        assert_eq!(
            wide.iter()
                .map(ToString::to_string)
                .collect::<String>()
                .matches('界')
                .count(),
            30
        );
        assert_eq!(split_cells("ab界c", 3), ("ab".into(), "界c".into()));
        assert_eq!(split_cells("abc", 5), ("abc".into(), String::new()));
        assert_eq!(split_cells("", 5), (String::new(), String::new()));
    }

    #[test]
    fn a_click_on_a_wrapped_option_picks_that_option() {
        let mut row = q33();
        // Option 1 wraps onto a row that starts with a number.
        row.options = vec![
            "wait for the release train, it leaves in 2 days and takes the fix".into(),
            "push now".into(),
        ];
        let qs = [row];
        let inbox = Inbox::default();
        drawn(&inbox, &qs, 50, 30);
        let mut picks: Vec<usize> = inbox
            .hits
            .borrow()
            .iter()
            .filter_map(|(_, c)| match c {
                Click::Pick(i) => Some(*i),
                Click::Question(_) | Click::More => None,
            })
            .collect();
        picks.dedup();
        assert_eq!(picks, [0, 1, 2]);
        let rows = inbox
            .hits
            .borrow()
            .iter()
            .filter(|(_, c)| *c == Click::Pick(0))
            .count();
        assert!(rows >= 2, "option 1 wraps: {rows} rows");
    }

    #[test]
    fn a_wide_answer_is_measured_in_cells_and_shown_whole_or_refused() {
        let wide = "界".repeat(60);
        let mut row = q33();
        row.options = vec![wide.clone(), "no".into()];
        let qs = [row];
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Enter);
        // Wide enough: every character shows, and Enter sends exactly it.
        let text = box_text(&drawn(&inbox, &qs, 90, 30)).replace(' ', "");
        assert_eq!(text.matches('界').count(), 60, "{text}");
        assert!(matches!(
            press(&mut inbox, &qs, KeyCode::Enter),
            Action::Send { text, .. } if text == wide
        ));
        // Too short to show it whole: the box says so and Enter sends nothing.
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Enter);
        let rows = drawn(&inbox, &qs, 90, 5).join("\n");
        assert!(rows.contains("Too small"), "{rows}");
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), Action::None);
        assert!(wrap_chars(&wide, 9).iter().all(|r| look::width(r) <= 9));
        assert_eq!(wrap_chars("界界界", 3), ["界", "界", "界"]);
    }

    #[test]
    fn a_long_answer_wraps_by_character_and_shows_whole() {
        let tail_a = "x".repeat(100) + "-first";
        let tail_b = "x".repeat(100) + "-other";
        let mut row = q33();
        row.options = vec![tail_a.clone(), tail_b.clone()];
        let qs = [row];
        for (down, want) in [(false, &tail_a), (true, &tail_b)] {
            let mut inbox = Inbox::default();
            if down {
                press(&mut inbox, &qs, KeyCode::Down);
            }
            press(&mut inbox, &qs, KeyCode::Enter);
            // Rows joined: the spaces where they wrap are not compared.
            let text = box_text(&drawn(&inbox, &qs, 60, 20)).replace(' ', "");
            assert!(
                text.contains(&format!("AnswerQ33with:{want}")),
                "{want} not whole in {text}"
            );
            assert!(matches!(
                press(&mut inbox, &qs, KeyCode::Enter),
                Action::Send { text, .. } if text == *want
            ));
        }
        assert_eq!(wrap_chars("abcdefgh ij", 3), ["abc", "def", "gh", "ij"]);
        assert_eq!(wrap_chars("", 5), [""]);
    }

    #[test]
    fn a_box_too_small_for_its_answer_says_so_and_sends_nothing() {
        let qs = [q33()];
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Enter);
        let text = drawn(&inbox, &qs, 30, 5).join("\n");
        assert!(text.contains("Too small"), "{text}");
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), Action::None);
        assert!(inbox.confirming().is_some(), "still open");
        // Larger again: it shows whole and Enter sends.
        drawn(&inbox, &qs, 60, 16);
        assert!(matches!(
            press(&mut inbox, &qs, KeyCode::Enter),
            Action::Send { n: 33, .. }
        ));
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
                "★ a · yes, push and open the PR",
                "b · not yet, run one more inspection first",
                "c · no, hold it"
            ]
        );
        let qs = [q(1, text)];
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Char('3'));
        press(&mut inbox, &qs, KeyCode::Char('1'));
        assert_eq!(
            confirm(&mut inbox, &qs),
            Action::Send {
                task: "eu-sous".into(),
                n: 1,
                text: "a · yes, push and open the PR".into()
            }
        );
        assert_eq!(lettered("Only (a) one option"), [] as [String; 0]);
    }

    #[test]
    fn capital_options_become_short_picks() {
        let text = "Where should the text live? Context here. A (recommended): amend ADR-036 with a table. It is small. B: full store now. C: keep it in the web catalogue, as the notices do. Which one: A, B or C?";
        assert_eq!(
            picks(text),
            [
                "★ A · amend ADR-036 with a table",
                "B · full store now",
                "C · keep it in the web catalogue, as the notices do"
            ]
        );
        assert_eq!(labelled("Plan A: only one."), [] as [String; 0]);
        assert_eq!(
            picks(
                "Where? Options: (a) recommended: a small table. More words; (b) the full version now; (c) wait."
            ),
            [
                "★ a · a small table",
                "b · the full version now",
                "c · wait"
            ]
        );
        assert_eq!(labelled(""), [] as [String; 0]);
    }

    #[test]
    fn open_questions_and_single_items_offer_no_picks() {
        assert_eq!(
            picks("What should the guide call the reviewer?"),
            [] as [String; 0]
        );
        assert_eq!(picks("Rename it (it is long)?"), [] as [String; 0]);
        assert_eq!(picks(""), [] as [String; 0]);
    }

    #[test]
    fn enter_sends_the_highlighted_option_and_typing_takes_the_last_row() {
        let qs = [q(1, "Push? (yes / not yet)"), q(2, "Which name?")];
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Down);
        assert_eq!(
            confirm(&mut inbox, &qs),
            Action::Send {
                task: "eu-sous".into(),
                n: 1,
                text: "not yet".into()
            }
        );
        press(&mut inbox, &qs, KeyCode::Right);
        for c in "Reviewer".chars() {
            press(&mut inbox, &qs, KeyCode::Char(c));
        }
        press(&mut inbox, &qs, KeyCode::Left);
        press(&mut inbox, &qs, KeyCode::Char('2'));
        press(&mut inbox, &qs, KeyCode::Up);
        assert_eq!(
            confirm(&mut inbox, &qs),
            Action::Send {
                task: "eu-sous".into(),
                n: 1,
                text: "yes".into()
            }
        );
        press(&mut inbox, &qs, KeyCode::Right);
        assert_eq!(
            confirm(&mut inbox, &qs),
            Action::Send {
                task: "eu-sous".into(),
                n: 2,
                text: "Reviewer".into()
            }
        );
    }

    #[test]
    fn an_answer_not_typed_yet_says_so_and_why() {
        let draw = |inbox: &Inbox, shown: &[QuestionRow], others: Others| {
            let backend = ratatui::backend::TestBackend::new(110, 24);
            let mut term = ratatui::Terminal::new(backend).unwrap_or_else(|e| unreachable!("{e}"));
            term.draw(|f| inbox.draw(f, f.area(), shown, others, "2026-12-17T10:07:00Z"))
                .unwrap_or_else(|e| unreachable!("{e}"));
            term.backend().to_string()
        };
        let answered = |waits: Option<&str>| {
            let mut done = q(2, "Which name?");
            done.answer = Some(Answer {
                text: "Reviewer".into(),
                by: "owner".into(),
                at: "2026-12-17T10:05:00Z".into(),
                waits: waits.map(str::to_owned),
            });
            done
        };
        let why = "waiting to deliver: the pane shows a dialog";
        let history = Inbox {
            history: true,
            ..Inbox::default()
        };
        let shown = draw(&history, &[answered(Some(why))], Others::default());
        assert!(shown.contains(why), "{shown}");
        assert!(shown.contains("waiting  2m"), "{shown}");
        let typed = draw(&history, &[answered(None)], Others::default());
        assert!(!typed.contains("waiting"), "{typed}");
        assert!(typed.contains("owner  2m"), "{typed}");
        // Seen from the open questions, and with none open.
        let others = Others::of(&[answered(Some(why)), answered(None)]);
        assert_eq!((others.count, others.waiting), (2, 1));
        let open = draw(&Inbox::default(), &[q(1, "Push? (yes / no)")], others);
        assert!(open.contains("1 waiting · 2"), "{open}");
        let none = draw(&Inbox::default(), &[], others);
        assert!(none.contains("1 waiting to deliver"), "{none}");
    }

    #[test]
    fn the_answered_list_is_read_only_and_toggles_back() {
        let open = [q(1, "Push? (yes / not yet)")];
        let mut done = q(2, "Which name?");
        done.answer = Some(Answer {
            text: "Reviewer".into(),
            by: "owner".into(),
            at: "2026-12-17T10:05:00Z".into(),
            waits: None,
        });
        let answered = [done];
        let mut inbox = Inbox::default();
        let ctrl_a = KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: ratatui::crossterm::event::KeyEventState::NONE,
        };
        inbox.key(ctrl_a, &open);
        assert!(inbox.history);
        assert_eq!(inbox.shown(&open, &answered)[0].n, 2);
        assert_eq!(
            press(&mut inbox, &answered, KeyCode::Char('x')),
            Action::None
        );
        assert_eq!(press(&mut inbox, &answered, KeyCode::Enter), Action::None);
        press(&mut inbox, &answered, KeyCode::Esc);
        assert!(!inbox.history);
        assert_eq!(inbox.shown(&open, &answered)[0].n, 1);
    }

    /// A review waiting for the owner's yes, as the desk asks it.
    fn post_question(n: u32) -> QuestionRow {
        QuestionRow {
            options: vec!["post".into(), "edit".into(), "don't post".into()],
            parsed: false,
            action: Some(kitchn_core::AskAction::Post),
            ..q(n, "Post your review of acme/shop #604 as your own?")
        }
    }

    #[test]
    fn enter_alone_never_posts() {
        let qs = [post_question(14)];
        let mut inbox = Inbox::default();
        for _ in 0..4 {
            assert_eq!(
                press(&mut inbox, &qs, KeyCode::Enter),
                Action::PickFirst("pick post, edit or don't post first".into())
            );
            let rows = drawn(&inbox, &qs, 120, 30);
            assert!(inbox.confirming().is_none(), "Enter opened the box");
            assert!(!rows.iter().any(|r| r.contains('❯')), "{rows:#?}");
        }
        assert!(!inbox.can_send(&qs[0]), "the key bar offers no answer");
        // Picked, then confirmed: sent.
        press(&mut inbox, &qs, KeyCode::Char('1'));
        assert!(inbox.can_send(&qs[0]));
        assert_eq!(
            confirm(&mut inbox, &qs),
            Action::Send {
                task: "eu-sous".into(),
                n: 14,
                text: "post".into()
            }
        );
    }

    #[test]
    fn a_pick_never_carries_over_to_a_post_question() {
        // Q13's pick, then Q14 takes its place on the list by a refresh.
        let mut inbox = Inbox::default();
        press(&mut inbox, &[q33()], KeyCode::Char('1'));
        let qs = [post_question(14)];
        let hint = Action::PickFirst("pick post, edit or don't post first".into());
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), hint);
        assert!(inbox.confirming().is_none());
        // Nor after the question before it was sent.
        let mut inbox = Inbox::default();
        assert!(matches!(confirm(&mut inbox, &[q33()]), Action::Send { .. }));
        for _ in 0..2 {
            assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), hint);
        }
        assert!(inbox.confirming().is_none());
    }

    #[test]
    fn an_ordinary_question_starts_on_its_recommended_option() {
        let mut first = q(7, "Ship it?");
        first.options = vec!["★ yes".into(), "no".into()];
        first.parsed = false;
        let mut second = q(8, "Which branch?");
        second.options = vec!["main".into(), "★ next".into(), "none".into()];
        second.parsed = false;
        for (question, text) in [(first, "yes"), (second, "next")] {
            let qs = [question];
            let mut inbox = Inbox::default();
            assert!(inbox.can_send(&qs[0]), "Enter has an answer at once");
            assert_eq!(
                confirm(&mut inbox, &qs),
                Action::Send {
                    task: "eu-sous".into(),
                    n: qs[0].n,
                    text: text.into()
                }
            );
        }
    }

    #[test]
    fn the_pick_first_hint_names_the_options() {
        assert_eq!(pick_first(&[]), "pick an answer first");
        assert_eq!(pick_first(&["★ post".into()]), "pick post first");
        assert_eq!(
            pick_first(&["post".into(), "don't post".into()]),
            "pick post or don't post first"
        );
    }

    #[test]
    fn the_arrows_step_onto_a_post_question_s_first_option() {
        let qs = [post_question(14)];
        for key in [KeyCode::Down, KeyCode::Up] {
            let mut inbox = Inbox::default();
            press(&mut inbox, &qs, key);
            press(&mut inbox, &qs, KeyCode::Enter);
            assert_eq!(inbox.confirming().map(|p| p.text.as_str()), Some("post"));
        }
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Char('4'));
        assert!(inbox.typing(&qs), "4 opens the typed answer");
    }

    #[test]
    fn a_click_only_moves_the_cursor() {
        let qs = [q33()];
        let mut inbox = Inbox::default();
        inbox.choose(&qs[0], 2);
        inbox.choose(&qs[0], 2);
        assert!(inbox.confirming().is_none());
        assert_eq!(inbox.hit(0, 0), None);
        press(&mut inbox, &qs, KeyCode::Enter);
        assert_eq!(inbox.confirming().map(|p| p.text.as_str()), Some("not now"));
    }

    #[test]
    fn a_drawn_picker_maps_clicks_to_its_rows() {
        let qs = [q(1, "Push? (yes / not yet)"), q(2, "Other?")];
        let inbox = Inbox::default();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut picks_at = Vec::new();
        term.draw(|f| inbox.draw(f, f.area(), &qs, Others::default(), "2026-12-17T10:05:00Z"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        // The picker is in the detail, right of the list.
        for row in 0..30 {
            if let Some(Click::Pick(i)) = inbox.hit(80, row) {
                picks_at.push(i);
            }
        }
        picks_at.dedup();
        assert_eq!(picks_at, [0, 1, 2]);
        assert!(matches!(inbox.hit(5, 1), Some(Click::Question(0))));
    }

    #[test]
    fn an_approval_is_drawn_with_its_line_breaks() {
        let changes = [
            "Create issue \"Export\"\nLabels: kitchn\nBody:\n## Goal\nExport rows.".to_owned(),
            "Link #<issue 1> as a sub-issue".to_owned(),
        ];
        let text = crate::approval::question_text("the plan's issues", None, &changes);
        let mut row = q(4, &text);
        row.options = vec!["do all of it".into(), "none of it".into()];
        row.action = Some(kitchn_core::AskAction::Decision);
        let rows = drawn(&Inbox::default(), &[row], 160, 60);
        let at = |needle: &str| {
            rows.iter()
                .position(|r| r.contains(needle))
                .unwrap_or_else(|| unreachable!("{needle} not drawn:\n{}", rows.join("\n")))
        };
        // Each line of the list on its own row, in order, blank lines kept.
        let order = [
            at("Approve the plan's issues?"),
            at("Exactly these changes, as they will be posted."),
            at("(1) Create issue \"Export\""),
            at("Labels: kitchn"),
            at("Body:"),
            at("## Goal"),
            at("Export rows."),
            at("(2) Link #<issue 1> as a sub-issue"),
        ];
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
        assert_eq!(order[3] - order[2], 1, "no line joined or split");
        assert_eq!(
            order[7] - order[6],
            2,
            "the blank line between changes kept"
        );
    }

    #[test]
    fn wrapped_rows_hang_under_their_text() {
        let text = |ls: Vec<Line<'static>>| ls.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            text(hang(Line::from("· one two three four"), 12)),
            ["· one two", "  three four"]
        );
        assert_eq!(
            text(hang(
                Line::from(vec![Span::from("  2. "), Span::from("push it and wait")]),
                14
            )),
            ["  2. push it", "     and wait"]
        );
        assert_eq!(text(hang(Line::from("short"), 12)), ["short"]);
        assert_eq!(
            text(hang(Line::from("+1 −1  a/b.html c"), 16)),
            ["+1 −1  a/b.html", "c"]
        );
    }

    #[test]
    fn a_push_preview_lists_commits_and_sizes() {
        let p = crate::push::PushPreview {
            who: "cook #100".into(),
            branch: "david/board".into(),
            against: "origin/david/board".into(),
            upstream: crate::push::Upstream::Pushed,
            pr: Some(115),
            commits: vec![("51e6a3b5".into(), "fix: the close heading".into())],
            files: vec![("design/a.html".into(), 3, 1), ("notes.md".into(), 1, 0)],
        };
        let text: Vec<String> = push_lines(&p, 80, 6)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(text[0], "cook #100 · david/board → PR #115");
        assert!(
            text[1].starts_with("1 commit GitHub does not have yet") && text[1].ends_with("+4 −1"),
            "{text:?}"
        );
        assert_eq!(text[2], "  51e6a3b5 fix: the close heading");
        let worded = crate::push::PushPreview {
            commits: vec![("abc".into(), "The Guide names every reader (#107)".into())],
            ..p.clone()
        };
        let text: Vec<String> = push_lines(&worded, 80, 6)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(
            text[2].starts_with("✗ 1 not in feat: / fix: form"),
            "{text:?}"
        );
        assert_eq!(text[3], "✗ abc The Guide names every reader (#107)");
        let empty = crate::push::PushPreview {
            commits: vec![],
            files: vec![],
            ..p
        };
        assert!(
            push_lines(&empty, 80, 6)[1]
                .to_string()
                .starts_with("nothing to send")
        );
    }

    #[test]
    fn an_empty_answer_is_never_sent_and_esc_clears_the_draft() {
        let qs = [q(1, "Which name?")];
        let mut inbox = Inbox::default();
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), Action::None);
        press(&mut inbox, &qs, KeyCode::Char('x'));
        press(&mut inbox, &qs, KeyCode::Esc);
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), Action::None);
        press(&mut inbox, &qs, KeyCode::Char('7'));
        assert_eq!(inbox.draft(&qs[0]), "7");
        assert_eq!(
            press(&mut Inbox::default(), &[], KeyCode::Esc),
            Action::Quit
        );
    }

    #[test]
    fn a_typed_answer_stays_until_it_is_sent() {
        let qs = [q(1, "Which name?")];
        let mut inbox = Inbox::default();
        for c in "acme".chars() {
            press(&mut inbox, &qs, KeyCode::Char(c));
        }
        assert_eq!(press(&mut inbox, &qs, KeyCode::Enter), Action::None);
        drawn(&inbox, &qs, 120, 36);
        assert_eq!(
            press(&mut inbox, &qs, KeyCode::Enter),
            Action::Send {
                task: qs[0].task.clone(),
                n: 1,
                text: "acme".into()
            }
        );
        // Not sent: the question comes back with its text.
        inbox.unsent(&qs[0].task, 1);
        assert_eq!(inbox.draft(&qs[0]), "acme");
        // Another question's answer leaves it; its own sent answer clears it.
        inbox.answered(&qs[0].task, 2);
        assert_eq!(inbox.draft(&qs[0]), "acme");
        inbox.answered(&qs[0].task, 1);
        assert_eq!(inbox.draft(&qs[0]), "");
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
                "· It is committed (58ad5f11).",
                "· Not done: the full tests."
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
        assert_eq!(inline("", Style::new()), [] as [Span<'_>; 0]);
    }

    #[test]
    fn ago_reads_minutes_hours_and_days() {
        assert_eq!(ago("2026-12-17T10:00:00Z", "2026-12-17T10:12:00Z"), "12m");
        assert_eq!(ago("2026-12-17T10:00:00Z", "2026-12-17T13:30:00Z"), "3h");
        assert_eq!(ago("2026-12-14T10:00:00Z", "2026-12-17T10:00:00Z"), "3d");
        assert_eq!(ago("bad", "2026-12-17T10:00:00Z"), "");
        assert_eq!(
            ago_phrase("2026-12-17T10:00:00Z", "2026-12-17T10:00:00Z"),
            "just now"
        );
        assert_eq!(
            ago_phrase("2026-12-17T10:00:00Z", "2026-12-17T10:12:00Z"),
            "12m ago"
        );
        assert_eq!(ago_phrase("bad", "2026-12-17T10:00:00Z"), "");
    }

    /// A structured question: one short line, its background apart, and
    /// options labelled in a few words with what each does.
    fn structured() -> QuestionRow {
        let mut row = q(7, "Which identity fix goes in first?");
        row.why = Some(
            "Commits on the acme repository show the wrong author: the global git identity is a client's. \
             The fix has two parts, a repository identity set today and a per-project identity kitchn sets for each cook."
                .into(),
        );
        row.options = vec!["★ A now and B".into(), "only A".into(), "neither".into()];
        row.notes = vec![
            Some(
                "set the repo identity today, and build per-project identity in a later cook"
                    .into(),
            ),
            Some("set the repo identity today".into()),
            None,
        ];
        row.parsed = false;
        row
    }

    /// The card's rows at `width` × `height`, right of the list or under
    /// it, from its header row on, trimmed; and the buffer to read styles.
    fn card_rows(
        inbox: &Inbox,
        qs: &[QuestionRow],
        width: u16,
        height: u16,
    ) -> (Vec<String>, ratatui::buffer::Buffer) {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
            .unwrap_or_else(|e| unreachable!("{e}"));
        term.draw(|f| inbox.draw(f, f.area(), qs, Others::default(), "2026-12-17T10:05:00Z"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let buf = term.backend().buffer().clone();
        let card = inbox.card.get();
        let rows = (card.y..card.y + card.height)
            .map(|y| {
                (card.x..card.x + card.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        (rows, buf)
    }

    /// Whether the text `needle` on the card's row `at` is drawn dim.
    fn dim_at(buf: &ratatui::buffer::Buffer, card: Rect, row: usize, needle: &str) -> bool {
        let y = card.y + u16::try_from(row).unwrap_or(0);
        let line: String = (card.x..card.x + card.width)
            .map(|x| buf[(x, y)].symbol())
            .collect();
        let Some(col) = line.find(needle).map(|b| line[..b].chars().count()) else {
            return false;
        };
        let x = card.x + u16::try_from(col).unwrap_or(0);
        buf[(x, y)].modifier.contains(ratatui::style::Modifier::DIM)
    }

    #[test]
    fn a_structured_question_reads_as_question_background_and_described_picks_wide() {
        let qs = [structured()];
        let inbox = Inbox::default();
        let (rows, buf) = card_rows(&inbox, &qs, 140, 30);
        let card = inbox.card.get();
        assert_eq!(
            rows.get(2..14).map_or_default(<[String]>::to_vec),
            [
                "Which identity fix goes in first?",
                "",
                "Commits on the acme repository show the wrong author: the global git identity is",
                "a client's. The fix has two parts, a repository identity set today and a",
                "per-project identity kitchn sets for each cook.",
                "",
                "── your answer",
                "❯ 1. A now and B  recommended · set the repo identity today, and build",
                "     per-project identity in a later cook",
                "  2. only A · set the repo identity today",
                "  3. neither",
                "  4. type your own answer",
            ]
        );
        // The question bold, the background and the descriptions dim, the
        // picks not.
        let y = card.y + 2;
        assert!(
            buf[(card.x, y)]
                .modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
        assert!(dim_at(&buf, card, 4, "Commits"));
        assert!(dim_at(&buf, card, 9, "· set the repo"));
        assert!(dim_at(&buf, card, 10, "per-project"));
        assert!(!dim_at(&buf, card, 11, "only A"));
        assert!(dim_at(&buf, card, 11, "· set the repo"));
        // A wide card shows the background whole: no "more".
        assert!(!rows.iter().any(|r| r == MORE));
    }

    #[test]
    fn on_a_phone_the_background_folds_to_two_rows_until_more() {
        let qs = [structured()];
        let mut inbox = Inbox::default();
        let (rows, buf) = card_rows(&inbox, &qs, 44, 40);
        let card = inbox.card.get();
        assert_eq!(
            rows.get(2..15).map_or_default(<[String]>::to_vec),
            [
                "Which identity fix goes in first?",
                "",
                "Commits on the acme repository show the",
                "wrong author: the global git identity is a",
                MORE,
                "",
                "── your answer",
                "❯ 1. A now and B  recommended · set the",
                "     repo identity today, and build",
                "     per-project identity in a later cook",
                "  2. only A · set the repo identity today",
                "  3. neither",
                "  4. type your own answer",
            ]
        );
        assert!(dim_at(&buf, card, 4, "Commits"));
        // A tap on "more" (or m on an option) shows it whole.
        let more_y = card.y + 6;
        assert_eq!(inbox.hit(card.x + 1, more_y), Some(Click::More));
        assert_eq!(press(&mut inbox, &qs, KeyCode::Char('m')), Action::None);
        let (rows, _) = card_rows(&inbox, &qs, 44, 40);
        assert_eq!(
            rows.get(4..10).map_or_default(<[String]>::to_vec),
            [
                "Commits on the acme repository show the",
                "wrong author: the global git identity is a",
                "client's. The fix has two parts, a",
                "repository identity set today and a",
                "per-project identity kitchn sets for each",
                "cook.",
            ]
        );
        assert!(!rows.iter().any(|r| r == MORE));
        // m again folds it; a short background never folds.
        press(&mut inbox, &qs, KeyCode::Char('m'));
        assert!(card_rows(&inbox, &qs, 44, 40).0.iter().any(|r| r == MORE));
        let mut short = structured();
        short.why = Some("The global identity is a client's.".into());
        let (rows, _) = card_rows(&Inbox::default(), &[short], 44, 40);
        assert_eq!(
            rows.get(4).map(String::as_str),
            Some("The global identity is a client's.")
        );
        assert!(!rows.iter().any(|r| r == MORE));
    }

    #[test]
    fn picking_a_described_option_sends_its_label_alone() {
        let qs = [structured()];
        let mut inbox = Inbox::default();
        press(&mut inbox, &qs, KeyCode::Char('2'));
        assert_eq!(
            confirm(&mut inbox, &qs),
            Action::Send {
                task: "eu-sous".into(),
                n: 7,
                text: "only A".into()
            }
        );
    }

    #[test]
    fn a_stored_questions_notes_and_why_reach_its_row() {
        let q: kitchn_core::Question = serde_json::from_value(serde_json::json!({
            "n": 3, "task": "acme-sous", "asked_at": "t", "text": "Which fix?",
            "options": ["A", "B", "C"], "notes": {"1": "does a", "3": "does c"},
            "why": "Two parts.", "recommended": 2
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let row = QuestionRow::new(&q, "sous-chef · acme".into());
        assert_eq!(row.options, ["A", "★ B", "C"]);
        assert_eq!(
            row.notes,
            [Some("does a".into()), None, Some("does c".into())]
        );
        assert_eq!(row.why.as_deref(), Some("Two parts."));
    }
}
