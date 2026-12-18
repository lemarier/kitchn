//! The board's key bar: one line at the bottom with the keys that work in
//! the view and mode shown, cut to the pane's width by dropping the least
//! important keys first.

use ratatui::text::Line;

/// A key and what it does, with how much it matters: 0 stays longest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    glyph: &'static str,
    does: &'static str,
    rank: u8,
}

const fn key(glyph: &'static str, does: &'static str, rank: u8) -> Key {
    Key { glyph, does, rank }
}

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
    /// The Tasks list.
    Tasks {
        /// The board shows one project (a cook can start here).
        project: bool,
        /// How many tasks the list shows.
        rows: usize,
        /// The selected task has a terminal to open.
        terminal: bool,
        /// A search narrows the list.
        query: bool,
    },
    /// One task's details.
    Detail {
        /// The task has a terminal to open.
        terminal: bool,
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
    },
    /// The Questions tab.
    Questions {
        /// Showing the answered questions.
        history: bool,
        /// How many questions are shown.
        shown: usize,
        /// Enter would send: an option is highlighted or an answer typed.
        send: bool,
        /// The question offers options to choose from.
        options: bool,
        /// Its asker has a terminal to open.
        terminal: bool,
    },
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
    /// The Setup tab.
    Setup {
        /// The form is read and takes keys.
        ready: bool,
    },
}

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

/// What the Memory tab asks `y` to confirm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirming {
    /// Deleting an entry.
    Delete,
    /// Rejecting a proposal.
    Reject,
    /// Typing the reason to reject the context draft.
    Reason,
}

/// The keys that work in `mode`, in the order they show.
#[must_use]
pub fn keys(mode: Mode) -> Vec<Key> {
    let views = key("⇥", "views", 1);
    let list: Vec<Option<Key>> = match mode {
        Mode::NewCook => vec![Some(key("⏎", "start", 0)), Some(key("esc", "cancel", 0))],
        Mode::Search => vec![Some(key("⏎", "done", 0)), Some(key("esc", "clear", 0))],
        Mode::ConfirmAnswer => vec![
            Some(key("⏎", "send", 0)),
            Some(key("esc", "back", 0)),
            Some(key("⌃c", "quit", 1)),
        ],
        Mode::Tasks {
            project,
            rows,
            terminal,
            query,
        } => vec![
            Some(if project {
                key("n", "new cook", 0)
            } else {
                key("n", "needs a project", 3)
            }),
            Some(key("/", "search", 2)),
            Some(key("f", "filter", 2)),
            only(rows > 0, key("⏎", "open", 1)),
            only(rows > 1, key("↑↓", "select", 4)),
            only(rows > 0 && terminal, key("o", "terminal", 4)),
            only(query, key("esc", "clear search", 1)),
            Some(views),
            Some(key("r", "refresh", 4)),
            Some(key("q", "quit", 3)),
        ],
        Mode::Detail { terminal } => vec![
            only(terminal, key("o", "terminal", 1)),
            Some(key("g", "refresh PR", 2)),
            Some(key("r", "refresh", 3)),
            Some(key("esc", "back", 0)),
            Some(views),
            Some(key("q", "quit", 3)),
        ],
        Mode::Issues {
            project,
            rows,
            selected,
            loading,
        } => vec![
            match selected {
                Some(true) if project && !loading => Some(key("⏎", "cook", 0)),
                Some(false) if !loading => Some(key("⏎", "why it waits", 0)),
                Some(_) | None => None,
            },
            only(selected.is_some() && rows > 1, key("↑↓", "select", 2)),
            only(project && !loading, key("r", "refresh", 2)),
            Some(views),
            Some(key("q", "quit", 3)),
        ],
        Mode::Questions { .. } => question_keys(mode, views),
        Mode::Memory { .. } => memory_keys(mode, views),
        Mode::Setup { ready: true } => vec![
            Some(key("↑↓", "move", 1)),
            Some(key("type", "to edit", 2)),
            Some(key("←→", "choose", 2)),
            Some(key("⌃s", "save", 0)),
            Some(key("esc", "discard", 1)),
            Some(views),
        ],
        Mode::Setup { ready: false } => vec![Some(views)],
    };
    list.into_iter().flatten().collect()
}

/// `k` when `on`.
fn only(on: bool, k: Key) -> Option<Key> {
    on.then_some(k)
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
            Some(key("⌃a", "open questions", 1)),
            only(shown > 0 && terminal, key("⌃o", "its tab", 2)),
            Some(views),
            Some(key("⌃c", "quit", 3)),
        ],
        Mode::Questions {
            history: false,
            shown: 0,
            ..
        } => vec![
            Some(key("⌃a", "answered", 0)),
            Some(views),
            Some(key("esc", "quit", 2)),
        ],
        Mode::Questions {
            history: false,
            shown,
            send,
            options,
            terminal,
        } => vec![
            only(send, key("⏎", "answer", 0)),
            only(options, key("↑↓", "choose", 1)),
            Some(key("type", "your own", 2)),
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
        | Mode::Issues { .. }
        | Mode::Memory { .. }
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
                Confirming::Delete => key("y", "delete", 0),
                Confirming::Reject => key("y", "reject", 0),
                Confirming::Reason => key("⏎", "reject with this reason", 0),
            }),
            Some(match c {
                Confirming::Reason => key("esc", "keep", 0),
                Confirming::Delete | Confirming::Reject => key("any key", "keep", 0),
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

/// `keys` as one line at most `width` columns wide: the least important
/// keys go first (the last listed among equals); a single key that still
/// does not fit is cut with "…".
#[must_use]
pub fn bar(keys: &[Key], width: usize) -> String {
    fitted(keys, width).unwrap_or_else(|| {
        keys.iter()
            .min_by_key(|k| k.rank)
            .map_or_else(String::new, |k| cut(&k.to_string(), width))
    })
}

/// As [`bar`], but None when not even one key fits whole.
#[must_use]
pub fn fitted(keys: &[Key], width: usize) -> Option<String> {
    let mut kept: Vec<&Key> = keys.iter().collect();
    while !kept.is_empty() {
        let text = kept
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" · ");
        if Line::raw(text.as_str()).width() <= width {
            return Some(text);
        }
        let least = kept
            .iter()
            .enumerate()
            .max_by_key(|(i, k)| (k.rank, *i))
            .map_or(0, |(i, _)| i);
        kept.remove(least);
    }
    None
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
            terminal: true,
            query,
        }
    }

    fn questions(history: bool, shown: usize, send: bool, options: bool) -> Mode {
        Mode::Questions {
            history,
            shown,
            send,
            options,
            terminal: true,
        }
    }

    fn issues(rows: usize, selected: Option<bool>, loading: bool) -> Mode {
        Mode::Issues {
            project: true,
            rows,
            selected,
            loading,
        }
    }

    fn line(mode: Mode) -> String {
        bar(&keys(mode), WIDE)
    }

    #[test]
    fn the_tasks_list_shows_its_keys() {
        assert_eq!(
            line(tasks(true, 2, false)),
            "n new cook · / search · f filter · ⏎ open · ↑↓ select · o terminal · ⇥ views · r refresh · q quit"
        );
    }

    #[test]
    fn task_keys_follow_the_rows_the_terminal_and_the_search() {
        assert_eq!(
            line(tasks(true, 0, false)),
            "n new cook · / search · f filter · ⇥ views · r refresh · q quit"
        );
        // One task: nothing to move to.
        assert_eq!(
            line(tasks(true, 1, true)),
            "n new cook · / search · f filter · ⏎ open · o terminal · esc clear search · ⇥ views · r refresh · q quit"
        );
        let no_pane = Mode::Tasks {
            project: true,
            rows: 1,
            terminal: false,
            query: false,
        };
        assert!(!line(no_pane).contains("terminal"));
    }

    #[test]
    fn without_a_project_n_says_it_needs_one() {
        let text = line(tasks(false, 0, false));
        assert!(text.starts_with("n needs a project · "), "{text}");
        assert!(!text.contains("new cook"), "{text}");
    }

    #[test]
    fn typing_shows_only_that_modes_keys() {
        assert_eq!(line(Mode::NewCook), "⏎ start · esc cancel");
        assert_eq!(line(Mode::Search), "⏎ done · esc clear");
    }

    #[test]
    fn the_detail_view_offers_a_terminal_only_when_there_is_one() {
        assert_eq!(
            line(Mode::Detail { terminal: true }),
            "o terminal · g refresh PR · r refresh · esc back · ⇥ views · q quit"
        );
        assert_eq!(
            line(Mode::Detail { terminal: false }),
            "g refresh PR · r refresh · esc back · ⇥ views · q quit"
        );
    }

    #[test]
    fn issues_enter_says_what_it_does_for_the_selected_issue() {
        assert_eq!(
            line(issues(5, Some(true), false)),
            "⏎ cook · ↑↓ select · r refresh · ⇥ views · q quit"
        );
        assert_eq!(
            line(issues(1, Some(false), false)),
            "⏎ why it waits · r refresh · ⇥ views · q quit"
        );
        assert_eq!(line(issues(0, None, false)), "r refresh · ⇥ views · q quit");
        // Read but not drawn yet: no Enter, nothing to move.
        assert_eq!(line(issues(5, None, false)), "r refresh · ⇥ views · q quit");
        // While it reads, Enter and refresh do nothing.
        assert_eq!(
            line(issues(5, Some(true), true)),
            "↑↓ select · ⇥ views · q quit"
        );
        let none = Mode::Issues {
            project: false,
            rows: 0,
            selected: None,
            loading: false,
        };
        assert_eq!(line(none), "⇥ views · q quit");
    }

    #[test]
    fn question_keys_follow_the_selected_question() {
        assert_eq!(
            line(questions(false, 2, true, true)),
            "⏎ answer · ↑↓ choose · type your own · ←→ question · ⌃a answered · ⌃o its tab · ⇥ views · ⌃c quit"
        );
        // The confirm box: Enter sends, Esc goes back, nothing else.
        assert_eq!(line(Mode::ConfirmAnswer), "⏎ send · esc back · ⌃c quit");
        // One free-text question, nothing typed: Enter and ↑↓ do nothing.
        assert_eq!(
            line(questions(false, 1, false, false)),
            "type your own · ⌃a answered · ⌃o its tab · ⇥ views · ⌃c quit"
        );
        assert_eq!(
            line(questions(false, 0, false, false)),
            "⌃a answered · ⇥ views · esc quit"
        );
    }

    #[test]
    fn answered_history_keys_need_answered_questions() {
        assert_eq!(
            line(questions(true, 3, false, false)),
            "↑↓ question · ⌃a open questions · ⌃o its tab · ⇥ views · ⌃c quit"
        );
        assert_eq!(
            line(questions(true, 1, false, false)),
            "⌃a open questions · ⌃o its tab · ⇥ views · ⌃c quit"
        );
        assert_eq!(
            line(questions(true, 0, false, false)),
            "⌃a open questions · ⇥ views · ⌃c quit"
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
            "⏎ accept · d reject · e edit file · ↑↓ select · r refresh · ⇥ views · q quit"
        );
        assert_eq!(
            line(memory(Some(MemorySel::Entry), None)),
            "d delete · e edit file · ↑↓ select · r refresh · ⇥ views · q quit"
        );
        assert_eq!(
            line(memory(Some(MemorySel::File), None)),
            "e edit file · ↑↓ select · r refresh · ⇥ views · q quit"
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
            "y delete · any key keep"
        );
        assert_eq!(
            line(memory(Some(MemorySel::Proposal), Some(Confirming::Reject))),
            "y reject · any key keep"
        );
        assert_eq!(
            line(memory(
                Some(MemorySel::ContextDraft),
                Some(Confirming::Reason)
            )),
            "⏎ reject with this reason · esc keep"
        );
        let none = Mode::Memory {
            project: false,
            rows: 0,
            selected: None,
            confirming: None,
        };
        assert_eq!(line(none), "⇥ views · q quit");
    }

    #[test]
    fn setup_shows_its_keys_once_read() {
        assert_eq!(
            line(Mode::Setup { ready: true }),
            "↑↓ move · type to edit · ←→ choose · ⌃s save · esc discard · ⇥ views"
        );
        assert_eq!(line(Mode::Setup { ready: false }), "⇥ views");
    }

    #[test]
    fn a_narrow_pane_drops_the_least_important_keys_first() {
        let k = keys(tasks(true, 2, false));
        assert_eq!(
            bar(&k, 60),
            "n new cook · / search · f filter · ⏎ open · ⇥ views · q quit"
        );
        assert_eq!(bar(&k, 30), "n new cook · ⏎ open · ⇥ views");
        assert_eq!(bar(&k, 12), "n new cook");
    }

    #[test]
    fn the_bar_never_outgrows_its_width() {
        let all = [
            tasks(true, 3, true),
            tasks(false, 3, false),
            Mode::Detail { terminal: true },
            issues(4, Some(true), false),
            questions(false, 3, true, true),
            Mode::ConfirmAnswer,
            memory(Some(MemorySel::Proposal), None),
            memory(Some(MemorySel::Entry), Some(Confirming::Delete)),
            Mode::Setup { ready: true },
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
    fn a_key_wider_than_the_pane_is_cut() {
        assert_eq!(bar(&keys(Mode::NewCook), 5), "⏎ st…");
        assert_eq!(bar(&keys(Mode::NewCook), 0), "");
        assert_eq!(bar(&[], 10), "");
    }

    #[test]
    fn fitted_refuses_a_cut_key() {
        assert_eq!(fitted(&keys(Mode::NewCook), 7).as_deref(), Some("⏎ start"));
        assert_eq!(fitted(&keys(Mode::NewCook), 6), None);
        assert_eq!(fitted(&[], 10), None);
    }
}
