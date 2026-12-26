//! The board's key bar: one line at the bottom with the keys that work on
//! what is focused, cut to the pane's width by dropping the least important
//! keys first. This is the one table of keys: the board's key handler acts
//! on the same states, and a test presses every key listed here.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

pub use crate::model_picker::PickState;

/// A key and what it does, with how much it matters: 0 stays longest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    glyph: &'static str,
    does: &'static str,
    rank: u8,
    /// What a tap on its entry presses; None when the entry stands for
    /// several keys (`↑↓`, `1-3`, typing) or when it sends or deletes,
    /// which only the key itself does.
    tap: Option<KeyEvent>,
}

impl Key {
    /// How the bar shows the key: `⏎`, `⌃a`, `1-3`.
    #[cfg(test)]
    pub const fn glyph(&self) -> &'static str {
        self.glyph
    }

    /// What a tap on the key's entry presses, if anything.
    #[cfg(test)]
    #[must_use]
    pub const fn tap(&self) -> Option<KeyEvent> {
        self.tap
    }

    /// The entry's tap targets: where each starts in the entry, how wide
    /// it is, and the key it presses. A whole entry is one target; a pair
    /// is two, one action each: `↑` and `↓ move`, `←` and `→ choose`,
    /// `⇧↓` and `↑ scroll`, `[ ` and `] views`. None for an entry of several keys or typing, or
    /// one that sends or deletes.
    #[must_use]
    pub fn targets(&self) -> Vec<(usize, usize, KeyEvent)> {
        let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let whole = entry_width(self);
        if let Some(press) = self.tap {
            return vec![(0, whole, press)];
        }
        let shift = |code| KeyEvent::new(code, KeyModifiers::SHIFT);
        let (first, second, split) = match self.glyph {
            "↑↓" => (plain(KeyCode::Up), plain(KeyCode::Down), 1),
            "←→" => (plain(KeyCode::Left), plain(KeyCode::Right), 1),
            // The card's scroll: `⇧↓` down, `↑ scroll` up.
            "⇧↓↑" => (shift(KeyCode::Down), shift(KeyCode::Up), 2),
            VIEWS_BY_LETTER => (plain(KeyCode::Char('[')), plain(KeyCode::Char(']')), 2),
            _ => return Vec::new(),
        };
        vec![
            (0, split, first),
            (split, whole.saturating_sub(split), second),
        ]
    }
}

/// A key a tap on its entry presses too.
fn key(glyph: &'static str, does: &'static str, rank: u8) -> Key {
    Key {
        glyph,
        does,
        rank,
        tap: press(glyph),
    }
}

/// A key that sends or deletes at once: a tap on its entry does nothing,
/// so a stray touch never does what only a deliberate key should.
const fn by_key_only(glyph: &'static str, does: &'static str, rank: u8) -> Key {
    Key {
        glyph,
        does,
        rank,
        tap: None,
    }
}

/// The key a bar glyph names: `⏎`, `esc`, `⇥`, a control key `⌃a`, a
/// letter; `any key` is Esc. None for an entry that stands for several
/// keys (a pair splits in [`Key::targets`]) or for typing.
fn press(glyph: &str) -> Option<KeyEvent> {
    let plain = |code| Some(KeyEvent::new(code, KeyModifiers::NONE));
    match glyph {
        "⏎" => plain(KeyCode::Enter),
        "esc" | "any key" => plain(KeyCode::Esc),
        "⇥" => plain(KeyCode::Tab),
        "pgdn" => plain(KeyCode::PageDown),
        "pgup" => plain(KeyCode::PageUp),
        g => {
            let mut chars = g.chars();
            match (chars.next(), chars.next(), chars.next()) {
                (Some('⌃'), Some(c), None) => {
                    Some(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
                }
                (Some(c), None, None)
                    if c.is_ascii_punctuation() || c.is_ascii_lowercase() || c.is_ascii_digit() =>
                {
                    plain(KeyCode::Char(c))
                }
                _ => None,
            }
        }
    }
}

/// The bar's glyph for the letter keys that change views: `[` the
/// previous one, `]` the next.
const VIEWS_BY_LETTER: &str = "[ ]";

/// Where the owner is and what can be done there, as far as the keys go.
/// A key shows only when pressing it would do something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Typing a new cook.
    NewCook,
    /// Typing a search.
    Search,
    /// The confirm box of an answer.
    ConfirmAnswer,
    /// The Tasks list: what needs the owner, what works, what settled.
    Tasks {
        /// The board shows one project (a cook can start here).
        project: bool,
        /// How many items the list shows.
        rows: usize,
        /// A search narrows the list.
        query: bool,
        /// The focused item, if any.
        focus: Option<Focus>,
    },
    /// One task's detail, opened with Enter.
    Detail {
        /// The task has a terminal to open.
        terminal: bool,
        /// It has a pull request to ask the code host about.
        pr: bool,
        /// It is a settled review the owner may post.
        post: bool,
        /// It has a brief to read.
        brief: bool,
    },
    /// A task's brief, opened with `b`.
    Brief {
        /// It is longer than its page.
        scrolls: bool,
    },
    /// The Issues list.
    Issues {
        /// The board shows one project.
        project: bool,
        /// How many issues are on screen.
        rows: usize,
        /// The selected issue, once drawn: ready to cook, or waiting.
        selected: Option<bool>,
        /// The list is being read.
        loading: bool,
        /// The selected issue has an open pull request to adopt.
        adoptable: bool,
    },
    /// The Questions tab.
    Questions {
        /// Showing the answered questions.
        history: bool,
        /// How many questions are shown.
        shown: usize,
        /// Enter would send: an option is highlighted or an answer typed.
        send: bool,
        /// How many options the question offers.
        options: usize,
        /// The own-answer row is selected: every key types into it, `[` and
        /// `]` only once the answer is begun.
        typing: bool,
        /// A row was picked, or a draft is there.
        begun: bool,
        /// Its asker has a terminal to open.
        terminal: bool,
        /// Its card is longer than its pane and scrolls.
        scrolls: bool,
    },
    /// The Jobs tab: it only shows.
    Jobs,
    /// The To-do tab.
    Todo {
        /// The board shows one project (a to-do can be added here).
        project: bool,
        /// ↑↓ move: there is another to-do, or the selected one is taller
        /// than the pane.
        moves: bool,
        /// What the selected one is, if any.
        selected: Option<TodoSel>,
        /// Whether the done ones show; None when there are none.
        done: Option<bool>,
    },
    /// Typing a new to-do.
    NewTodo,
    /// The Memory tab.
    Memory {
        /// The board shows one project (memory belongs to one).
        project: bool,
        /// How many rows can be selected.
        rows: usize,
        /// What the selected row is.
        selected: Option<MemorySel>,
        /// A delete or reject waiting for `y`.
        confirming: Option<Confirming>,
    },
    /// The System view, over whichever view was showing.
    System,
    /// The phone's More page.
    More,
    /// The Setup tab.
    Setup {
        /// The form is read and takes keys.
        ready: bool,
        /// The focused field takes typing.
        text: bool,
        /// The owner has begun editing: moved, typed, or tapped a field.
        editing: bool,
        /// The focused field takes ←/→ to choose.
        choose: bool,
        /// The focused station's model picker.
        pick: PickState,
    },
}

/// What the Tasks list's focused item is, as far as its keys go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// A sous-chef's question to the owner, answered in place.
    Question {
        /// Enter would open the confirm box: an option is highlighted.
        send: bool,
        /// How many options it offers (a digit picks one; the one after
        /// them types an answer on the Questions tab).
        options: usize,
        /// Its asker has a terminal to open.
        terminal: bool,
        /// Its card is longer than its pane and scrolls.
        scrolls: bool,
    },
    /// A task.
    Task {
        /// It has a terminal to open.
        terminal: bool,
        /// It has a pull request to ask the code host about.
        pr: bool,
        /// It has a brief to read.
        brief: bool,
    },
}

/// A digit by its value less one: the key that opens your own answer
/// after a question's options.
const DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

/// The digits a question's picks take, by how many options it offers: one
/// more than the options, for an answer of one's own.
const PICKS: [&str; 9] = ["1", "1-2", "1-3", "1-4", "1-5", "1-6", "1-7", "1-8", "1-9"];

/// What the selected row of the Memory tab is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySel {
    /// A memory file's heading.
    File,
    /// One of its entries.
    Entry,
    /// A proposed fact.
    Proposal,
    /// The project context's draft.
    ContextDraft,
    /// A line of the draft's diff (a stop for scrolling only).
    Diff,
}

/// What the selected row of the To-do tab is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoSel {
    /// One that still waits.
    Open,
    /// One that is done: nothing acts on it.
    Done,
}

/// What the Memory tab asks `y` to confirm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirming {
    /// Deleting an entry.
    Delete,
    /// Rejecting a proposal.
    Reject,
    /// Typing the reason to reject the context draft.
    Reason,
    /// Keeping a proposal its row cut, shown whole first.
    Accept,
}

impl Mode {
    /// Whether `[` and `]` change views here: wherever no text input
    /// takes keys. While one does (a new cook, a search, a reason, an
    /// answer on the Questions view, a Setup text field) every printable
    /// key goes to it, and the tabs, which take taps, change views. Setup
    /// opens on a field that may be text, once its settings are read: that
    /// field takes `[`, `]` and `u` only once the owner has begun editing,
    /// so these keys never depend on how fast the settings were read. A
    /// question without options likewise takes `[` and `]` only once its
    /// answer is begun; any other key begins it.
    #[must_use]
    pub const fn views_by_letter(self) -> bool {
        match self {
            Self::Tasks { .. }
            | Self::Detail { .. }
            | Self::Brief { .. }
            | Self::Issues { .. }
            | Self::Jobs
            | Self::Todo { .. }
            | Self::System
            | Self::More => true,
            // Typing goes into the selected question's answer, once begun.
            Self::Questions {
                history,
                shown,
                typing,
                begun,
                ..
            } => history || shown == 0 || !(typing && begun),
            // The open picker takes typing too (a model's name).
            Self::Setup {
                ready,
                text,
                editing,
                pick,
                ..
            } => {
                !ready || (!(text && editing) && matches!(pick, PickState::None | PickState::Shut))
            }
            Self::Memory { confirming, .. } => confirming.is_none(),
            Self::NewCook | Self::NewTodo | Self::Search | Self::ConfirmAnswer => false,
        }
    }
}

impl Mode {
    /// Whether `u` opens the System view here: wherever no text input
    /// takes keys, and it is not already open. On a question's own-answer
    /// row it is a letter of the answer, begun or not.
    #[must_use]
    pub const fn opens_system(self) -> bool {
        !matches!(
            self,
            Self::System
                | Self::Brief { .. }
                | Self::Questions {
                    history: false,
                    shown: 1..,
                    typing: true,
                    ..
                }
        ) && self.views_by_letter()
    }
}

/// The keys that work in `mode`, in the order they show.
#[must_use]
pub fn keys(mode: Mode) -> Vec<Key> {
    let views = if mode.views_by_letter() {
        key(VIEWS_BY_LETTER, "views", 1)
    } else {
        key("⇥", "views", 1)
    };
    let list: Vec<Option<Key>> = match mode {
        Mode::NewCook => vec![Some(key("⏎", "start", 0)), Some(key("esc", "cancel", 0))],
        Mode::NewTodo => vec![Some(key("⏎", "add", 0)), Some(key("esc", "cancel", 0))],
        Mode::Search => vec![Some(key("⏎", "done", 0)), Some(key("esc", "clear", 0))],
        Mode::ConfirmAnswer => vec![
            Some(by_key_only("⏎", "send", 0)),
            Some(key("esc", "back", 0)),
            Some(key("⌃c", "quit", 1)),
        ],
        Mode::Tasks { .. } => task_keys(mode, views),
        Mode::More => vec![
            Some(key("1-4", "open", 0)),
            Some(key("esc", "back", 0)),
            Some(views),
            Some(key("q", "quit", 3)),
        ],
        Mode::Brief { scrolls } => brief_keys(scrolls, views),
        Mode::System => vec![
            Some(key("esc", "back", 0)),
            Some(key("r", "refresh", 2)),
            Some(views),
            Some(key("q", "quit", 3)),
        ],
        Mode::Detail { .. } => detail_keys(mode, views),
        Mode::Issues { .. } => issue_keys(mode, views),
        Mode::Questions { .. } => question_keys(mode, views),
        Mode::Jobs => jobs_keys(views),
        Mode::Todo { .. } => todo_keys(mode, views),
        Mode::Memory { .. } => memory_keys(mode, views),
        Mode::Setup {
            ready: true,
            pick: PickState::List,
            ..
        } => vec![
            Some(key("⏎", "pick", 0)),
            Some(key("↑↓", "choose", 1)),
            Some(key("esc", "close", 1)),
            Some(views),
        ],
        Mode::Setup {
            ready: true,
            pick: PickState::Typing,
            ..
        } => vec![
            Some(key("⏎", "set", 0)),
            Some(key("type", "a model", 1)),
            Some(key("↑↓", "choose", 2)),
            Some(key("esc", "close", 1)),
            Some(views),
        ],
        Mode::Setup {
            ready: true,
            text,
            choose,
            editing: _,
            pick: pick @ (PickState::None | PickState::Shut),
        } => vec![
            only(pick == PickState::Shut, key("⏎", "models", 0)),
            Some(key("↑↓", "move", 1)),
            only(text, key("type", "to edit", 2)),
            only(choose, key("←→", "choose", 2)),
            Some(key("⌃s", "save", 0)),
            Some(key("esc", "discard", 1)),
            Some(views),
        ],
        Mode::Setup { ready: false, .. } => vec![Some(views)],
    };
    let mut list: Vec<Key> = list.into_iter().flatten().collect();
    if mode.opens_system() {
        // Beside the views: another place to go.
        let at = list
            .iter()
            .position(|k| *k == views)
            .map_or(list.len(), |i| i + 1);
        list.insert(at, key("u", "system", 4));
    }
    list
}

/// The Issues list's keys: what Enter does for the selected issue, and
/// `a` when it has a pull request to adopt.
fn issue_keys(mode: Mode, views: Key) -> Vec<Option<Key>> {
    let Mode::Issues {
        project,
        rows,
        selected,
        loading,
        adoptable,
    } = mode
    else {
        return Vec::new();
    };
    vec![
        match selected {
            Some(true) if project && !loading => Some(key("⏎", "cook", 0)),
            Some(false) if !loading => Some(key("⏎", "why it waits", 0)),
            Some(_) | None => None,
        },
        only(
            adoptable && project && !loading && selected.is_some(),
            key("a", "adopt its PR", 1),
        ),
        only(selected.is_some() && rows > 1, key("↑↓", "select", 2)),
        only(project && !loading, key("r", "refresh", 2)),
        Some(views),
        Some(key("q", "quit", 3)),
    ]
}

/// The To-do tab's keys. Ticking and asking act at once, so no tap does.
fn todo_keys(mode: Mode, views: Key) -> Vec<Option<Key>> {
    let Mode::Todo {
        project,
        moves,
        selected,
        done,
    } = mode
    else {
        return Vec::new();
    };
    let open = selected == Some(TodoSel::Open);
    vec![
        only(open, by_key_only("x", "done", 0)),
        only(open, by_key_only("s", "ask the sous-chef", 1)),
        only(project, key("a", "add", 0)),
        done.map(|shown| key("h", if shown { "hide done" } else { "show done" }, 2)),
        only(moves, key("↑↓", "select", 1)),
        Some(views),
        Some(key("r", "refresh", 4)),
        Some(key("q", "quit", 3)),
    ]
}

/// The Jobs tab's keys: it only shows.
fn jobs_keys(views: Key) -> Vec<Option<Key>> {
    vec![
        Some(key("r", "refresh", 2)),
        Some(views),
        Some(key("q", "quit", 3)),
    ]
}

/// The Tasks list's keys.
fn task_keys(mode: Mode, views: Key) -> Vec<Option<Key>> {
    let Mode::Tasks {
        project,
        rows,
        query,
        focus,
    } = mode
    else {
        return Vec::new();
    };
    let mut list = focus_keys(focus);
    list.extend([
        only(project, key("n", "new cook", 0)),
        Some(key("/", "search", 2)),
        Some(key("f", "filter", 2)),
        only(rows > 1, key("↑↓", "move", 1)),
        only(query, key("esc", "clear search", 1)),
        Some(views),
        Some(key("r", "refresh", 4)),
        Some(key("q", "quit", 3)),
    ]);
    list
}

/// `k` when `on`.
fn only(on: bool, k: Key) -> Option<Key> {
    on.then_some(k)
}

/// An opened task's keys.
fn detail_keys(mode: Mode, views: Key) -> Vec<Option<Key>> {
    let Mode::Detail {
        terminal,
        pr,
        post,
        brief,
    } = mode
    else {
        return Vec::new();
    };
    vec![
        only(brief, key("b", "brief", 1)),
        only(terminal, key("o", "its terminal", 1)),
        only(pr, key("g", "refresh PR", 2)),
        only(post, key("p", "post review", 1)),
        Some(key("r", "refresh", 3)),
        Some(key("esc", "back", 0)),
        Some(views),
        Some(key("q", "quit", 3)),
    ]
}

/// An open brief's keys: back, and the scroll when it is longer than its
/// page.
fn brief_keys(scrolls: bool, views: Key) -> Vec<Option<Key>> {
    vec![
        Some(key("esc", "back", 0)),
        only(scrolls, key("↑↓", "scroll", 1)),
        only(scrolls, key("pgdn", "page", 1)),
        only(scrolls, key("pgup", "page up", 2)),
        Some(views),
        Some(key("q", "quit", 3)),
    ]
}

/// The focused item's own keys, first on the bar.
fn focus_keys(focus: Option<Focus>) -> Vec<Option<Key>> {
    match focus {
        Some(Focus::Question {
            send,
            options,
            terminal,
            scrolls,
        }) => vec![
            only(send, key("⏎", "answer", 0)),
            PICKS.get(options).map(|digits| key(digits, "choose", 1)),
            only(scrolls, key("⇧↓↑", "scroll", 1)),
            only(terminal, key("o", "its terminal", 3)),
        ],
        Some(Focus::Task {
            terminal,
            pr,
            brief,
        }) => vec![
            Some(key("⏎", "open", 0)),
            only(brief, key("b", "brief", 1)),
            only(terminal, key("o", "its terminal", 1)),
            only(pr, key("g", "refresh PR", 2)),
        ],
        None => Vec::new(),
    }
}

/// The Questions tab's keys.
fn question_keys(mode: Mode, views: Key) -> Vec<Option<Key>> {
    match mode {
        Mode::Questions {
            history: true,
            shown,
            terminal,
            ..
        } => vec![
            only(shown > 1, key("↑↓", "question", 0)),
            Some(key("a", "open questions", 1)),
            only(shown > 0 && terminal, key("o", "its tab", 2)),
            Some(views),
            Some(key("q", "quit", 3)),
        ],
        Mode::Questions {
            history: false,
            shown: 0,
            ..
        } => vec![
            Some(key("a", "answered", 0)),
            Some(views),
            Some(key("q", "quit", 2)),
        ],
        // An option is selected: letters are keys, and the digit after
        // the options opens your own answer for typing.
        Mode::Questions {
            history: false,
            shown,
            send,
            options,
            typing: false,
            begun: _,
            terminal,
            scrolls,
        } => vec![
            only(send, key("⏎", "answer", 0)),
            Some(key("↑↓", "choose", 1)),
            DIGITS
                .get(options)
                .map(|d| key(d, "type your own answer", 2)),
            only(scrolls, key("⇧↓↑", "scroll", 1)),
            only(shown > 1, key("←→", "question", 1)),
            Some(key("a", "answered", 3)),
            only(terminal, key("o", "its tab", 3)),
            Some(views),
            Some(key("q", "quit", 4)),
        ],
        // Your own answer takes every key: the rest are taps or Ctrl.
        Mode::Questions {
            history: false,
            shown,
            send,
            options,
            typing: true,
            begun: _,
            terminal,
            scrolls,
        } => vec![
            only(send, key("⏎", "answer", 0)),
            only(options > 0, key("↑↓", "choose", 1)),
            only(scrolls, key("⇧↓↑", "scroll", 1)),
            only(shown > 1, key("←→", "question", 1)),
            Some(key("⌃a", "answered", 3)),
            only(terminal, key("⌃o", "its tab", 3)),
            Some(views),
            Some(key("⌃c", "quit", 4)),
        ],
        Mode::NewCook
        | Mode::Search
        | Mode::ConfirmAnswer
        | Mode::Tasks { .. }
        | Mode::Detail { .. }
        | Mode::Brief { .. }
        | Mode::Issues { .. }
        | Mode::Jobs
        | Mode::Todo { .. }
        | Mode::NewTodo
        | Mode::Memory { .. }
        | Mode::System
        | Mode::More
        | Mode::Setup { .. } => Vec::new(),
    }
}

/// The Memory tab's keys.
fn memory_keys(mode: Mode, views: Key) -> Vec<Option<Key>> {
    let Mode::Memory {
        project,
        rows,
        selected,
        confirming,
    } = mode
    else {
        return Vec::new();
    };
    match (project, confirming) {
        (_, Some(c)) => vec![
            Some(match c {
                Confirming::Delete => by_key_only("y", "delete", 0),
                Confirming::Reject => by_key_only("y", "reject", 0),
                Confirming::Reason => by_key_only("⏎", "reject with this reason", 0),
                Confirming::Accept => key("⏎", "keep it", 0),
            }),
            Some(match c {
                Confirming::Reason => key("esc", "keep", 0),
                Confirming::Delete | Confirming::Reject => key("any key", "keep", 0),
                Confirming::Accept => key("any key", "back", 0),
            }),
        ],
        (false, None) => vec![Some(views), Some(key("q", "quit", 3))],
        (true, None) => vec![
            only(
                matches!(
                    selected,
                    Some(MemorySel::Proposal | MemorySel::ContextDraft)
                ),
                key("⏎", "accept", 0),
            ),
            match selected {
                Some(MemorySel::Entry) => Some(key("d", "delete", 0)),
                Some(MemorySel::Proposal | MemorySel::ContextDraft) => Some(key("d", "reject", 1)),
                Some(MemorySel::File | MemorySel::Diff) | None => None,
            },
            Some(key("e", "edit file", 1)),
            only(rows > 1, key("↑↓", "select", 2)),
            Some(key("r", "refresh", 4)),
            Some(views),
            Some(key("q", "quit", 3)),
        ],
    }
}

/// Between two keys on the bar.
const GAP: &str = "   ";

/// [`styled`] as plain text.
#[cfg(test)]
pub fn bar(keys: &[Key], width: usize) -> String {
    styled(keys, width).to_string()
}

/// `keys` as the key bar, at most `width` columns wide: the least
/// important keys go first (the last listed among equals); a single key
/// that still does not fit is cut with "…". Each key in the accent, what
/// it does quiet.
#[must_use]
pub fn styled(keys: &[Key], width: usize) -> Line<'static> {
    let mut rows = rows(keys, width, 1);
    match rows.pop() {
        Some(row) if !row.is_empty() => line(&row),
        Some(_) | None => keys
            .iter()
            .min_by_key(|k| k.rank)
            .map_or_else(Line::default, |k| {
                Line::from(Span::styled(
                    cut(&k.to_string(), width),
                    Style::new().add_modifier(Modifier::DIM),
                ))
            }),
    }
}

/// One row of the bar: each key in the accent, what it does quiet, the
/// keys [`GAP`] apart.
#[must_use]
pub fn line(row: &[Key]) -> Line<'static> {
    let accent = Style::new()
        .fg(crate::palette::ACCENT)
        .add_modifier(Modifier::BOLD);
    let quiet = Style::new().add_modifier(Modifier::DIM);
    let mut spans = Vec::with_capacity(row.len() * 3);
    for (i, k) in row.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(GAP));
        }
        spans.push(Span::styled(k.glyph, accent));
        spans.push(Span::styled(format!(" {}", k.does), quiet));
    }
    Line::from(spans)
}

/// How wide `k`'s entry is on the bar.
#[must_use]
pub fn entry_width(k: &Key) -> usize {
    Line::raw(k.to_string()).width()
}

/// How wide [`GAP`] is.
#[must_use]
pub fn gap_width() -> usize {
    Line::raw(GAP).width()
}

/// `keys` laid out in at most `most` rows of `width` columns, each key
/// whole and in the order listed; while they need more rows, the least
/// important key goes (the last listed among equals). Empty when not
/// even one key fits a row.
#[must_use]
pub fn rows(keys: &[Key], width: usize, most: usize) -> Vec<Vec<Key>> {
    let mut kept: Vec<Key> = keys.to_vec();
    while !kept.is_empty() {
        if let Some(rows) = wrap(&kept, width).filter(|r| r.len() <= most) {
            return rows;
        }
        let least = kept
            .iter()
            .enumerate()
            .max_by_key(|(i, k)| (k.rank, *i))
            .map_or(0, |(i, _)| i);
        kept.remove(least);
    }
    Vec::new()
}

/// `keys` in rows of `width` columns, a new row when the next key does
/// not fit; None when one key is wider than a row.
fn wrap(keys: &[Key], width: usize) -> Option<Vec<Vec<Key>>> {
    let mut rows: Vec<Vec<Key>> = Vec::new();
    let mut used = 0;
    for k in keys {
        let w = entry_width(k);
        if w > width {
            return None;
        }
        match rows.last_mut() {
            Some(row) if used + gap_width() + w <= width => {
                row.push(*k);
                used += gap_width() + w;
            }
            Some(_) | None => {
                rows.push(vec![*k]);
                used = w;
            }
        }
    }
    Some(rows)
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.glyph, self.does)
    }
}

/// `text` cut to `width` columns, ending in "…" when cut.
fn cut(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: usize = 200;

    fn tasks(project: bool, rows: usize, query: bool) -> Mode {
        Mode::Tasks {
            project,
            rows,
            query,
            focus: Some(Focus::Task {
                terminal: true,
                pr: false,
                brief: false,
            }),
        }
    }

    fn questions(history: bool, shown: usize, send: bool, options: bool) -> Mode {
        Mode::Questions {
            history,
            shown,
            send,
            options: if options { 2 } else { 0 },
            // A question without options opens on your own answer.
            typing: !options,
            begun: true,
            terminal: true,
            scrolls: false,
        }
    }

    fn issues(rows: usize, selected: Option<bool>, loading: bool) -> Mode {
        Mode::Issues {
            project: true,
            rows,
            selected,
            loading,
            adoptable: false,
        }
    }

    fn line(mode: Mode) -> String {
        bar(&keys(mode), WIDE)
    }

    #[test]
    fn the_tasks_list_shows_the_focused_tasks_keys_first() {
        assert_eq!(
            line(tasks(true, 2, false)),
            "⏎ open   o its terminal   n new cook   / search   f filter   ↑↓ move   [ ] views   u system   r refresh   q quit"
        );
        let pr = Mode::Tasks {
            project: true,
            rows: 1,
            query: true,
            focus: Some(Focus::Task {
                terminal: false,
                pr: true,
                brief: false,
            }),
        };
        assert_eq!(
            line(pr),
            "⏎ open   g refresh PR   n new cook   / search   f filter   esc clear search   [ ] views   u system   r refresh   q quit"
        );
    }

    #[test]
    fn a_focused_question_answers_in_place() {
        let scrolling = |send, options, scrolls| Mode::Tasks {
            project: true,
            rows: 3,
            query: false,
            focus: Some(Focus::Question {
                send,
                options,
                terminal: true,
                scrolls,
            }),
        };
        let q = |send, options| scrolling(send, options, false);
        assert!(line(q(true, 2)).starts_with("⏎ answer   1-3 choose   o its terminal   "));
        // A card longer than its pane scrolls, and says how.
        assert!(
            line(scrolling(true, 2, true))
                .starts_with("⏎ answer   1-3 choose   ⇧↓↑ scroll   o its terminal   ")
        );
        // A free-text question: only its own answer, typed on Questions.
        assert!(line(q(false, 0)).starts_with("1 choose   o its terminal   "));
        // More options than digits: no digit list.
        assert!(!line(q(true, 9)).contains("choose"));
    }

    #[test]
    fn an_empty_list_or_the_all_projects_board_lists_no_item_keys() {
        let empty = Mode::Tasks {
            project: true,
            rows: 0,
            query: false,
            focus: None,
        };
        assert_eq!(
            line(empty),
            "n new cook   / search   f filter   [ ] views   u system   r refresh   q quit"
        );
        // No project: n starts nothing, so it is not offered.
        let everywhere = Mode::Tasks {
            project: false,
            rows: 0,
            query: false,
            focus: None,
        };
        assert!(!line(everywhere).contains("n "));
    }

    #[test]
    fn typing_shows_only_that_modes_keys() {
        assert_eq!(line(Mode::NewCook), "⏎ start   esc cancel");
        assert_eq!(line(Mode::Search), "⏎ done   esc clear");
    }

    #[test]
    fn the_detail_offers_a_terminal_and_a_pr_only_when_there_are() {
        assert_eq!(
            line(Mode::Detail {
                terminal: true,
                pr: true,
                post: false,
                brief: true,
            }),
            "b brief   o its terminal   g refresh PR   r refresh   esc back   [ ] views   u system   q quit"
        );
        assert_eq!(
            line(Mode::Detail {
                terminal: false,
                pr: true,
                post: true,
                brief: false,
            }),
            "g refresh PR   p post review   r refresh   esc back   [ ] views   u system   q quit"
        );
        assert_eq!(
            line(Mode::Detail {
                terminal: false,
                pr: false,
                post: false,
                brief: false,
            }),
            "r refresh   esc back   [ ] views   u system   q quit"
        );
    }

    #[test]
    fn a_brief_offers_paging_only_when_it_scrolls() {
        assert_eq!(
            line(Mode::Brief { scrolls: true }),
            "esc back   ↑↓ scroll   pgdn page   pgup page up   [ ] views   q quit"
        );
        assert_eq!(
            line(Mode::Brief { scrolls: false }),
            "esc back   [ ] views   q quit"
        );
        // Its own keys take `u`: no System from here.
        assert!(!Mode::Brief { scrolls: true }.opens_system());
        let k = keys(Mode::Brief { scrolls: true });
        let pgdn = k.iter().find(|k| k.glyph() == "pgdn").and_then(Key::tap);
        assert_eq!(pgdn.map(|e| e.code), Some(KeyCode::PageDown));
        let pgup = k.iter().find(|k| k.glyph() == "pgup").and_then(Key::tap);
        assert_eq!(pgup.map(|e| e.code), Some(KeyCode::PageUp));
    }

    #[test]
    fn issues_enter_says_what_it_does_for_the_selected_issue() {
        assert_eq!(
            line(issues(5, Some(true), false)),
            "⏎ cook   ↑↓ select   r refresh   [ ] views   u system   q quit"
        );
        assert_eq!(
            line(issues(1, Some(false), false)),
            "⏎ why it waits   r refresh   [ ] views   u system   q quit"
        );
        assert_eq!(
            line(issues(0, None, false)),
            "r refresh   [ ] views   u system   q quit"
        );
        // Read but not drawn yet: no Enter, nothing to move.
        assert_eq!(
            line(issues(5, None, false)),
            "r refresh   [ ] views   u system   q quit"
        );
        // While it reads, Enter and refresh do nothing.
        assert_eq!(
            line(issues(5, Some(true), true)),
            "↑↓ select   [ ] views   u system   q quit"
        );
        // An issue with an open pull request: a adopts it.
        let pr = Mode::Issues {
            project: true,
            rows: 5,
            selected: Some(false),
            loading: false,
            adoptable: true,
        };
        assert_eq!(
            line(pr),
            "⏎ why it waits   a adopt its PR   ↑↓ select   r refresh   [ ] views   u system   q quit"
        );
        let none = Mode::Issues {
            project: false,
            rows: 0,
            selected: None,
            loading: false,
            adoptable: false,
        };
        assert_eq!(line(none), "[ ] views   u system   q quit");
    }

    #[test]
    fn question_keys_follow_the_selected_question() {
        // An option selected: letters are keys, and the digit after the
        // options opens your own answer.
        assert_eq!(
            line(questions(false, 2, true, true)),
            "⏎ answer   ↑↓ choose   3 type your own answer   ←→ question   a answered   o its tab   [ ] views   u system   q quit"
        );
        // Your own answer selected: every key types, the rest are taps.
        let typing = Mode::Questions {
            history: false,
            shown: 2,
            send: true,
            options: 2,
            typing: true,
            begun: true,
            terminal: true,
            scrolls: false,
        };
        assert_eq!(
            line(typing),
            "⏎ answer   ↑↓ choose   ←→ question   ⌃a answered   ⌃o its tab   ⇥ views   ⌃c quit"
        );
        // The confirm box: Enter sends, Esc goes back, nothing else.
        assert_eq!(line(Mode::ConfirmAnswer), "⏎ send   esc back   ⌃c quit");
        // One free-text question, its answer not begun: the brackets still
        // change views, and `u` is a letter of the answer.
        let shown = Mode::Questions {
            history: false,
            shown: 1,
            send: false,
            options: 0,
            typing: true,
            begun: false,
            terminal: true,
            scrolls: false,
        };
        assert_eq!(
            line(shown),
            "⌃a answered   ⌃o its tab   [ ] views   ⌃c quit"
        );
        // Begun but blank: Enter and ↑↓ do nothing.
        assert_eq!(
            line(questions(false, 1, false, false)),
            "⌃a answered   ⌃o its tab   ⇥ views   ⌃c quit"
        );
        assert_eq!(
            line(questions(false, 0, false, false)),
            "a answered   [ ] views   u system   q quit"
        );
    }

    #[test]
    fn answered_history_keys_need_answered_questions() {
        assert_eq!(
            line(questions(true, 3, false, false)),
            "↑↓ question   a open questions   o its tab   [ ] views   u system   q quit"
        );
        assert_eq!(
            line(questions(true, 1, false, false)),
            "a open questions   o its tab   [ ] views   u system   q quit"
        );
        assert_eq!(
            line(questions(true, 0, false, false)),
            "a open questions   [ ] views   u system   q quit"
        );
    }

    fn memory(selected: Option<MemorySel>, confirming: Option<Confirming>) -> Mode {
        Mode::Memory {
            project: true,
            rows: 9,
            selected,
            confirming,
        }
    }

    #[test]
    fn memory_keys_follow_the_selected_row() {
        assert_eq!(
            line(memory(Some(MemorySel::ContextDraft), None)),
            line(memory(Some(MemorySel::Proposal), None)),
            "the context draft takes the proposal's keys"
        );
        assert_eq!(
            line(memory(Some(MemorySel::Proposal), None)),
            "⏎ accept   d reject   e edit file   ↑↓ select   r refresh   [ ] views   u system   q quit"
        );
        assert_eq!(
            line(memory(Some(MemorySel::Entry), None)),
            "d delete   e edit file   ↑↓ select   r refresh   [ ] views   u system   q quit"
        );
        assert_eq!(
            line(memory(Some(MemorySel::File), None)),
            "e edit file   ↑↓ select   r refresh   [ ] views   u system   q quit"
        );
        let one = Mode::Memory {
            project: true,
            rows: 1,
            selected: Some(MemorySel::File),
            confirming: None,
        };
        assert!(!line(one).contains("select"));
    }

    #[test]
    fn memory_asks_before_deleting_and_needs_a_project() {
        assert_eq!(
            line(memory(Some(MemorySel::Entry), Some(Confirming::Delete))),
            "y delete   any key keep"
        );
        assert_eq!(
            line(memory(Some(MemorySel::Proposal), Some(Confirming::Reject))),
            "y reject   any key keep"
        );
        assert_eq!(
            line(memory(
                Some(MemorySel::ContextDraft),
                Some(Confirming::Reason)
            )),
            "⏎ reject with this reason   esc keep"
        );
        assert_eq!(
            line(memory(Some(MemorySel::Proposal), Some(Confirming::Accept))),
            "⏎ keep it   any key back"
        );
        let none = Mode::Memory {
            project: false,
            rows: 0,
            selected: None,
            confirming: None,
        };
        assert_eq!(line(none), "[ ] views   u system   q quit");
    }

    #[test]
    fn setup_shows_only_the_keys_its_focused_field_takes() {
        let setup = |ready, text, choose| Mode::Setup {
            ready,
            text,
            editing: true,
            choose,
            pick: PickState::None,
        };
        // A station: an agent to choose, a model to type.
        assert_eq!(
            line(setup(true, true, true)),
            "↑↓ move   type to edit   ←→ choose   ⌃s save   esc discard   ⇥ views"
        );
        assert_eq!(
            line(setup(true, true, false)),
            "↑↓ move   type to edit   ⌃s save   esc discard   ⇥ views"
        );
        assert_eq!(
            line(setup(true, false, true)),
            "↑↓ move   ←→ choose   ⌃s save   esc discard   [ ] views   u system"
        );
        assert_eq!(line(setup(false, true, true)), "[ ] views   u system");
        // Just shown: the text field is not being edited yet.
        let shown = Mode::Setup {
            ready: true,
            text: true,
            editing: false,
            choose: false,
            pick: PickState::None,
        };
        assert_eq!(
            line(shown),
            "↑↓ move   type to edit   ⌃s save   esc discard   [ ] views   u system"
        );
    }

    #[test]
    fn setup_names_the_model_pickers_keys() {
        let setup = |pick| Mode::Setup {
            ready: true,
            text: false,
            editing: true,
            choose: true,
            pick,
        };
        assert_eq!(
            line(setup(PickState::Shut)),
            "⏎ models   ↑↓ move   ←→ choose   ⌃s save   esc discard   [ ] views   u system"
        );
        assert_eq!(
            line(setup(PickState::List)),
            "⏎ pick   ↑↓ choose   esc close   ⇥ views"
        );
        assert_eq!(
            line(setup(PickState::Typing)),
            "⏎ set   type a model   ↑↓ choose   esc close   ⇥ views"
        );
    }

    #[test]
    fn a_narrow_pane_drops_the_least_important_keys_first() {
        let k = keys(tasks(true, 2, false));
        assert_eq!(
            bar(&k, 60),
            "⏎ open   o its terminal   n new cook   ↑↓ move   [ ] views"
        );
        assert_eq!(bar(&k, 30), "⏎ open   n new cook");
        assert_eq!(bar(&k, 12), "⏎ open");
    }

    #[test]
    fn the_bar_never_outgrows_its_width() {
        let all = [
            tasks(true, 3, true),
            tasks(false, 3, false),
            Mode::Detail {
                terminal: true,
                pr: true,
                post: true,
                brief: true,
            },
            Mode::Brief { scrolls: true },
            issues(4, Some(true), false),
            questions(false, 3, true, true),
            Mode::ConfirmAnswer,
            Mode::System,
            Mode::More,
            memory(Some(MemorySel::Proposal), None),
            memory(Some(MemorySel::Entry), Some(Confirming::Delete)),
            Mode::Setup {
                ready: true,
                text: true,
                editing: true,
                choose: true,
                pick: PickState::Shut,
            },
            Mode::Setup {
                ready: true,
                text: false,
                editing: true,
                choose: false,
                pick: PickState::Typing,
            },
        ];
        for mode in all {
            for width in 0..=120 {
                let text = bar(&keys(mode), width);
                assert!(
                    Line::raw(text.as_str()).width() <= width,
                    "{mode:?} at {width}: {text}"
                );
                assert!(!text.contains('\n'));
            }
        }
    }

    #[test]
    fn on_a_phone_every_key_shows_on_rows_and_none_is_cut() {
        let k = keys(tasks(true, 2, false));
        let rows = rows(&k, 43, 3);
        let texts: Vec<String> = rows.iter().map(|r| super::line(r).to_string()).collect();
        assert_eq!(
            texts,
            [
                "⏎ open   o its terminal   n new cook",
                "/ search   f filter   ↑↓ move   [ ] views",
                "u system   r refresh   q quit",
            ]
        );
        // Past the rows allowed, the least important key goes first.
        let two = super::rows(&k, 43, 2);
        let kept: Vec<&str> = two.iter().flatten().map(|k| k.does).collect();
        assert_eq!(
            kept,
            [
                "open",
                "its terminal",
                "new cook",
                "search",
                "filter",
                "move",
                "views"
            ]
        );
        // Not one key fits: no rows (the bar then cuts the first).
        assert_eq!(super::rows(&k, 3, 3), [] as [Vec<Key>; 0]);
        assert_eq!(super::rows(&[], 40, 3), [] as [Vec<Key>; 0]);
    }

    #[test]
    fn a_tap_presses_the_key_an_entry_names_and_never_sends_or_deletes() {
        let tap = |mode: Mode, does: &str| {
            keys(mode)
                .into_iter()
                .find(|k| k.does == does)
                .map(|k| k.tap())
        };
        let plain = |code| Some(Some(KeyEvent::new(code, KeyModifiers::NONE)));
        assert_eq!(tap(tasks(true, 2, false), "open"), plain(KeyCode::Enter));
        assert_eq!(
            tap(tasks(true, 2, false), "new cook"),
            plain(KeyCode::Char('n'))
        );
        assert_eq!(
            tap(tasks(true, 2, false), "search"),
            plain(KeyCode::Char('/'))
        );
        // A pair has no tap of its own: each half is one ([`Key::targets`]).
        assert_eq!(tap(tasks(true, 2, false), "views"), Some(None));
        let q = questions(false, 2, true, true);
        assert_eq!(tap(q, "answered"), plain(KeyCode::Char('a')));
        assert_eq!(tap(q, "type your own answer"), plain(KeyCode::Char('3')));
        // While your own answer is typed, Ctrl and Tab are the taps.
        let free = questions(false, 2, true, false);
        assert_eq!(
            tap(free, "answered"),
            Some(Some(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::CONTROL
            )))
        );
        assert_eq!(tap(free, "views"), plain(KeyCode::Tab));
        // An entry of several keys takes no tap of its own.
        assert_eq!(tap(q, "choose"), Some(None));
        // Sending and deleting are the key's alone; going back is a tap.
        assert_eq!(tap(Mode::ConfirmAnswer, "send"), Some(None));
        assert_eq!(tap(Mode::ConfirmAnswer, "back"), plain(KeyCode::Esc));
        let delete = memory(Some(MemorySel::Entry), Some(Confirming::Delete));
        assert_eq!(tap(delete, "delete"), Some(None));
        assert_eq!(tap(delete, "keep"), plain(KeyCode::Esc));
        let reason = memory(Some(MemorySel::ContextDraft), Some(Confirming::Reason));
        assert_eq!(tap(reason, "reject with this reason"), Some(None));
        // `d` only asks: a tap may press it.
        let entry = memory(Some(MemorySel::Entry), None);
        assert_eq!(tap(entry, "delete"), plain(KeyCode::Char('d')));
    }

    #[test]
    fn to_do_keys_follow_the_selected_to_do() {
        let todo = |project, moves, selected, done| Mode::Todo {
            project,
            moves,
            selected,
            done,
        };
        assert_eq!(
            line(todo(true, true, Some(TodoSel::Open), Some(false))),
            "x done   s ask the sous-chef   a add   h show done   ↑↓ select   [ ] views   u system   r refresh   q quit"
        );
        // A done one is only looked at; every project's board adds none.
        assert_eq!(
            line(todo(false, false, Some(TodoSel::Done), Some(true))),
            "h hide done   [ ] views   u system   r refresh   q quit"
        );
        assert_eq!(
            line(todo(true, false, None, None)),
            "a add   [ ] views   u system   r refresh   q quit"
        );
        // Ticking and asking are the key's alone.
        let tapped: Vec<&str> = keys(todo(true, false, Some(TodoSel::Open), None))
            .iter()
            .filter(|k| k.targets().is_empty())
            .map(|k| k.does)
            .collect();
        assert_eq!(tapped, ["done", "ask the sous-chef"]);
        assert_eq!(line(Mode::NewTodo), "⏎ add   esc cancel");
        assert!(!Mode::NewTodo.views_by_letter());
    }

    #[test]
    fn brackets_change_views_except_where_text_is_typed() {
        assert!(tasks(true, 1, false).views_by_letter());
        assert!(memory(None, None).views_by_letter());
        assert!(!questions(false, 1, false, false).views_by_letter());
        assert!(questions(false, 0, false, false).views_by_letter());
        assert!(questions(true, 3, false, false).views_by_letter());
        let setup = |text| Mode::Setup {
            ready: true,
            text,
            editing: true,
            choose: true,
            pick: PickState::None,
        };
        assert!(setup(false).views_by_letter());
        assert!(!setup(true).views_by_letter());
        assert!(!memory(None, Some(Confirming::Reason)).views_by_letter());
        assert!(!memory(None, Some(Confirming::Delete)).views_by_letter());
        assert!(!Mode::NewCook.views_by_letter());
        assert!(!Mode::Search.views_by_letter());
        assert!(!Mode::ConfirmAnswer.views_by_letter());
    }

    #[test]
    fn a_pair_is_two_taps_and_a_whole_entry_one() {
        let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let find = |mode: Mode, does: &str| {
            keys(mode)
                .into_iter()
                .find(|k| k.does == does)
                .map_or_default(|k| k.targets())
        };
        assert_eq!(
            find(tasks(true, 2, false), "views"),
            [
                (0, 2, plain(KeyCode::Char('['))),
                (2, 7, plain(KeyCode::Char(']')))
            ]
        );
        assert_eq!(
            find(tasks(true, 2, false), "move"),
            [(0, 1, plain(KeyCode::Up)), (1, 6, plain(KeyCode::Down))]
        );
        let setup = Mode::Setup {
            ready: true,
            text: false,
            editing: true,
            choose: true,
            pick: PickState::None,
        };
        assert_eq!(
            find(setup, "choose"),
            [(0, 1, plain(KeyCode::Left)), (1, 8, plain(KeyCode::Right))]
        );
        assert_eq!(
            find(tasks(true, 2, false), "open"),
            [(0, 6, plain(KeyCode::Enter))]
        );
        assert_eq!(
            find(Mode::ConfirmAnswer, "send"),
            [] as [(usize, usize, KeyEvent); 0]
        );
        assert_eq!(
            find(questions(false, 2, true, true), "your own"),
            [] as [(usize, usize, KeyEvent); 0]
        );
    }

    #[test]
    fn a_key_wider_than_the_pane_is_cut() {
        assert_eq!(bar(&keys(Mode::NewCook), 5), "⏎ st…");
        assert_eq!(bar(&keys(Mode::NewCook), 0), "");
        assert_eq!(bar(&[], 10), "");
    }
}
