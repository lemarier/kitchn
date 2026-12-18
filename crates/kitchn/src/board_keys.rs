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

/// Where the owner is, as far as the keys go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Typing a new cook.
    NewCook,
    /// Typing a search.
    Search,
    /// The Tasks list.
    Tasks {
        /// The board shows one project (a cook can start here).
        project: bool,
        /// The list shows at least one task.
        rows: bool,
        /// A search narrows the list.
        query: bool,
    },
    /// One task's details.
    Detail,
    /// The Issues list.
    Issues {
        /// The board shows one project.
        project: bool,
        /// More than one issue: ↑↓ moves the selection.
        many: bool,
        /// The selected issue: ready to cook, or waiting. None when empty.
        selected: Option<bool>,
        /// The list is being read.
        loading: bool,
    },
    /// The Questions tab.
    Questions {
        /// Showing the answered questions.
        history: bool,
        /// At least one question is shown.
        any: bool,
    },
    /// The Setup tab, once its form is read.
    Setup {
        /// The form is read and takes keys.
        ready: bool,
    },
}

/// The keys that work in `mode`, in the order they show.
#[must_use]
pub fn keys(mode: Mode) -> Vec<Key> {
    let views = key("⇥", "views", 1);
    match mode {
        Mode::NewCook => vec![key("⏎", "start", 0), key("esc", "cancel", 0)],
        Mode::Search => vec![key("⏎", "done", 0), key("esc", "clear", 0)],
        Mode::Tasks {
            project,
            rows,
            query,
        } => {
            let mut k = vec![if project {
                key("n", "new cook", 0)
            } else {
                key("n", "needs a project", 3)
            }];
            k.extend([key("/", "search", 2), key("f", "filter", 2)]);
            if rows {
                k.extend([key("⏎", "open", 1), key("o", "terminal", 4)]);
            }
            if query {
                k.push(key("esc", "clear search", 1));
            }
            k.extend([views, key("r", "refresh", 4), key("q", "quit", 3)]);
            k
        }
        Mode::Detail => vec![
            key("o", "terminal", 1),
            key("g", "refresh PR", 2),
            key("r", "refresh", 3),
            key("esc", "back", 0),
            views,
            key("q", "quit", 3),
        ],
        Mode::Issues {
            project,
            many,
            selected,
            loading,
        } => {
            let mut k = Vec::with_capacity(6);
            match selected {
                Some(true) if project && !loading => k.push(key("⏎", "cook", 0)),
                Some(false) if !loading => k.push(key("⏎", "why it waits", 0)),
                Some(_) | None => {}
            }
            if many {
                k.push(key("↑↓", "select", 2));
            }
            if project && !loading {
                k.push(key("r", "refresh", 2));
            }
            k.extend([views, key("q", "quit", 3)]);
            k
        }
        Mode::Questions {
            history: true,
            any: false,
        } => vec![key("⌃a", "open questions", 0), views, key("⌃c", "quit", 2)],
        Mode::Questions {
            history: true,
            any: true,
        } => vec![
            key("↑↓", "question", 0),
            key("⌃a", "open questions", 1),
            key("⌃o", "its tab", 2),
            views,
            key("⌃c", "quit", 3),
        ],
        Mode::Questions { any: true, .. } => vec![
            key("⏎", "send", 0),
            key("↑↓", "choose", 1),
            key("type", "your own", 2),
            key("←→", "question", 1),
            key("⌃a", "answered", 3),
            key("⌃o", "its tab", 3),
            views,
            key("⌃c", "quit", 4),
        ],
        Mode::Questions { any: false, .. } => {
            vec![key("⌃a", "answered", 0), views, key("esc", "quit", 2)]
        }
        Mode::Setup { ready: true } => vec![
            key("↑↓", "move", 1),
            key("type", "to edit", 2),
            key("←→", "choose", 2),
            key("⌃s", "save", 0),
            key("esc", "discard", 1),
            views,
        ],
        Mode::Setup { ready: false } => vec![views],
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

    fn tasks(project: bool, rows: bool, query: bool) -> Mode {
        Mode::Tasks {
            project,
            rows,
            query,
        }
    }

    #[test]
    fn the_tasks_list_shows_its_keys() {
        assert_eq!(
            bar(&keys(tasks(true, true, false)), WIDE),
            "n new cook · / search · f filter · ⏎ open · o terminal · ⇥ views · r refresh · q quit"
        );
    }

    #[test]
    fn keys_that_need_a_row_or_a_search_show_only_then() {
        assert_eq!(
            bar(&keys(tasks(true, false, false)), WIDE),
            "n new cook · / search · f filter · ⇥ views · r refresh · q quit"
        );
        assert_eq!(
            bar(&keys(tasks(true, true, true)), WIDE),
            "n new cook · / search · f filter · ⏎ open · o terminal · esc clear search · ⇥ views · r refresh · q quit"
        );
    }

    #[test]
    fn without_a_project_n_says_it_needs_one() {
        let text = bar(&keys(tasks(false, false, false)), WIDE);
        assert!(text.starts_with("n needs a project · "), "{text}");
        assert!(!text.contains("new cook"), "{text}");
    }

    #[test]
    fn typing_shows_only_that_modes_keys() {
        assert_eq!(bar(&keys(Mode::NewCook), WIDE), "⏎ start · esc cancel");
        assert_eq!(bar(&keys(Mode::Search), WIDE), "⏎ done · esc clear");
    }

    #[test]
    fn the_detail_view_shows_its_keys() {
        assert_eq!(
            bar(&keys(Mode::Detail), WIDE),
            "o terminal · g refresh PR · r refresh · esc back · ⇥ views · q quit"
        );
    }

    #[test]
    fn issues_enter_says_what_it_does_for_the_selected_issue() {
        let issues = |selected, loading| Mode::Issues {
            project: true,
            many: false,
            selected,
            loading,
        };
        assert_eq!(
            bar(&keys(issues(Some(true), false)), WIDE),
            "⏎ cook · r refresh · ⇥ views · q quit"
        );
        assert_eq!(
            bar(&keys(issues(Some(false), false)), WIDE),
            "⏎ why it waits · r refresh · ⇥ views · q quit"
        );
        assert_eq!(
            bar(&keys(issues(None, false)), WIDE),
            "r refresh · ⇥ views · q quit"
        );
        // While it reads, Enter and refresh do nothing.
        assert_eq!(
            bar(&keys(issues(Some(true), true)), WIDE),
            "⇥ views · q quit"
        );
        let none = Mode::Issues {
            project: false,
            many: false,
            selected: None,
            loading: false,
        };
        assert_eq!(bar(&keys(none), WIDE), "⇥ views · q quit");
        let many = Mode::Issues {
            project: true,
            many: true,
            selected: Some(true),
            loading: false,
        };
        assert_eq!(
            bar(&keys(many), WIDE),
            "⏎ cook · ↑↓ select · r refresh · ⇥ views · q quit"
        );
    }

    #[test]
    fn questions_and_setup_show_their_keys() {
        assert_eq!(
            bar(
                &keys(Mode::Questions {
                    history: false,
                    any: true
                }),
                WIDE
            ),
            "⏎ send · ↑↓ choose · type your own · ←→ question · ⌃a answered · ⌃o its tab · ⇥ views · ⌃c quit"
        );
        assert_eq!(
            bar(
                &keys(Mode::Questions {
                    history: false,
                    any: false
                }),
                WIDE
            ),
            "⌃a answered · ⇥ views · esc quit"
        );
        assert_eq!(
            bar(
                &keys(Mode::Questions {
                    history: true,
                    any: true
                }),
                WIDE
            ),
            "↑↓ question · ⌃a open questions · ⌃o its tab · ⇥ views · ⌃c quit"
        );
        // No answered question: nothing to move to or open.
        assert_eq!(
            bar(
                &keys(Mode::Questions {
                    history: true,
                    any: false
                }),
                WIDE
            ),
            "⌃a open questions · ⇥ views · ⌃c quit"
        );
        assert_eq!(
            bar(&keys(Mode::Setup { ready: true }), WIDE),
            "↑↓ move · type to edit · ←→ choose · ⌃s save · esc discard · ⇥ views"
        );
        assert_eq!(bar(&keys(Mode::Setup { ready: false }), WIDE), "⇥ views");
    }

    #[test]
    fn a_narrow_pane_drops_the_least_important_keys_first() {
        let k = keys(tasks(true, true, false));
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
            tasks(true, true, true),
            tasks(false, true, false),
            Mode::Detail,
            Mode::Questions {
                history: false,
                any: true,
            },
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
