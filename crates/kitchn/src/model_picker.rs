//! Setup's model picker: the small list that opens under a station's row.
//! "kitchn default" and "agent default" first, the agent's models, "type a
//! model…" last.

use kitchn_core::{Agent, Post};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::board::look;
use crate::models::{Catalog, Model};

/// One entry of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pick {
    /// kitchn's default model for the post.
    Kitchn,
    /// No `--model`: the agent's own default.
    Default,
    /// A model from the catalog.
    Model(Model),
    /// A model typed by hand.
    Type,
}

/// What a key did to the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked {
    /// Still open.
    Open,
    /// Closed, nothing chosen.
    Closed,
    /// Closed with this choice.
    Chose(Choice),
    /// Still open: the typed model is refused, for this reason.
    Refused(String),
}

/// What the owner chose for a station's model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// kitchn's default for the post and agent.
    Kitchn,
    /// No `--model`: the agent's own default.
    AgentDefault,
    /// This model.
    Model(String),
}

/// kitchn's default model for `post` as Setup shows it; for an agent not
/// known yet (the inspector), both agents' defaults.
#[must_use]
pub fn kitchn_default_shown(post: Post, agent: Option<Agent>) -> String {
    agent.map_or_else(
        || {
            format!(
                "{} or {}",
                post.default_model(Agent::Claude),
                post.default_model(Agent::Codex)
            )
        },
        |a| post.default_model(a).to_owned(),
    )
}

/// Whether the picker is open, and what it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickState {
    /// No picker for the focused field.
    None,
    /// Shut; Enter opens it.
    Shut,
    /// Open on its list.
    List,
    /// Open, typing a model.
    Typing,
}

/// The open picker of one station.
#[derive(Debug, Clone)]
pub struct Picker {
    post: Post,
    items: Vec<Pick>,
    at: usize,
    /// A model typed on "type a model…".
    typed: String,
    /// Keys go to `typed`.
    editing: bool,
    /// What the agent default resolves to, when known.
    default: Option<String>,
    /// kitchn's default for the post, as shown.
    kitchn: String,
    /// A one-line note above the list: why it has no models.
    note: Option<String>,
}

impl Picker {
    /// The picker for `post`, run by `agent` (`None`: not known until a
    /// task runs), whose model setting is now `current` (`None`: unset,
    /// kitchn's default; [`kitchn_core::AGENT_DEFAULT`]: the agent's).
    #[must_use]
    pub fn open(
        post: Post,
        agent: Option<Agent>,
        catalog: &Catalog,
        current: Option<&str>,
    ) -> Self {
        let (models, note) = match agent.map(|a| catalog.models(a)) {
            Some(Ok(models)) => (models.to_vec(), None),
            Some(Err(problem)) => (Vec::new(), Some(format!("{problem}: type a model"))),
            None => (
                Vec::new(),
                Some("its agent is the one that did not write the result: choose an agent to list models".to_owned()),
            ),
        };
        let mut items = Vec::with_capacity(models.len() + 3);
        items.push(Pick::Kitchn);
        items.push(Pick::Default);
        items.extend(models.into_iter().map(Pick::Model));
        items.push(Pick::Type);
        let last = items.len() - 1;
        // No list: free text. A model not in the list: free text, with it.
        let at = match current {
            _ if note.is_some() => last,
            None | Some(kitchn_core::KITCHN_DEFAULT) => 0,
            Some(kitchn_core::AGENT_DEFAULT) => 1,
            Some(m) => items
                .iter()
                .position(|p| matches!(p, Pick::Model(x) if x.id == m))
                .unwrap_or(last),
        };
        let typed_here = at == last;
        Self {
            post,
            items,
            at,
            typed: if at == last {
                current.unwrap_or_default().to_owned()
            } else {
                String::new()
            },
            editing: typed_here,
            default: agent.and_then(|a| catalog.default_shown(a)),
            kitchn: kitchn_default_shown(post, agent),
            note,
        }
    }

    /// The station it picks for.
    #[must_use]
    pub const fn post(&self) -> Post {
        self.post
    }

    /// The selected entry.
    #[must_use]
    pub const fn selected(&self) -> usize {
        self.at
    }

    /// What it takes now.
    #[must_use]
    pub const fn state(&self) -> PickState {
        if self.editing {
            PickState::Typing
        } else {
            PickState::List
        }
    }

    /// Selects entry `i` (a click): only Enter takes it.
    pub fn select(&mut self, i: usize) {
        if i < self.items.len() {
            self.at = i;
            self.editing = false;
        }
    }

    /// Applies a key.
    pub fn key(&mut self, k: KeyEvent) -> Picked {
        let last = self.items.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc => return Picked::Closed,
            KeyCode::Up => self.select(self.at.saturating_sub(1)),
            KeyCode::Down => self.select((self.at + 1).min(last)),
            KeyCode::Enter => return self.take(),
            KeyCode::Backspace if self.editing => {
                self.typed.pop();
            }
            KeyCode::Char(c) if self.editing => self.typed.push(c),
            _ => {}
        }
        Picked::Open
    }

    /// Enter on the selected entry.
    fn take(&mut self) -> Picked {
        match self.items.get(self.at) {
            Some(Pick::Kitchn) | None => Picked::Chose(Choice::Kitchn),
            Some(Pick::Default) => Picked::Chose(Choice::AgentDefault),
            Some(Pick::Model(m)) => Picked::Chose(Choice::Model(m.id.clone())),
            Some(Pick::Type) if !self.editing => {
                self.editing = true;
                Picked::Open
            }
            Some(Pick::Type) => match typed_model(&self.typed) {
                Ok(m) => Picked::Chose(Choice::Model(m)),
                Err(e) => Picked::Refused(e),
            },
        }
    }

    /// Its lines, `indent` columns in and at most `room` wide, each with the
    /// entry a click on it selects.
    #[must_use]
    pub fn lines(&self, indent: usize, room: usize) -> Vec<(Line<'static>, Option<usize>)> {
        let pad = " ".repeat(indent);
        let room = room.saturating_sub(indent + 2);
        let width = self
            .items
            .iter()
            .map(|p| match p {
                Pick::Model(m) => look::width(&m.id),
                Pick::Kitchn | Pick::Default | Pick::Type => 0,
            })
            .max()
            .unwrap_or(0)
            + 2;
        let mut out = Vec::with_capacity(self.items.len() + 1);
        if let Some(note) = &self.note {
            out.push((
                Line::from(vec![
                    Span::raw(format!("{pad}  ")),
                    Span::styled(look::cut(note, room), Style::new().fg(look::BAD)),
                ]),
                None,
            ));
        }
        for (i, pick) in self.items.iter().enumerate() {
            let on = i == self.at;
            let mark = if on {
                Span::styled(format!("{pad}▸ "), Style::new().fg(look::ACCENT).bold())
            } else {
                Span::raw(format!("{pad}  "))
            };
            let strong = |t: String| {
                if on {
                    Span::styled(t, Style::new().fg(look::ACCENT).bold())
                } else {
                    Span::raw(t)
                }
            };
            let mut row = vec![mark];
            match pick {
                Pick::Kitchn => {
                    row.push(strong("kitchn default".into()));
                    row.push(Span::styled(format!("  {}", self.kitchn), look::quiet()));
                }
                Pick::Default => {
                    row.push(strong("agent default".into()));
                    if let Some(d) = &self.default {
                        row.push(Span::styled(format!("  {d}"), look::quiet()));
                    }
                }
                Pick::Model(m) => {
                    row.push(strong(format!("{:<width$}", look::cut(&m.id, room))));
                    if let Some(d) = &m.detail {
                        row.push(Span::styled(
                            look::cut(d, room.saturating_sub(width)),
                            look::quiet(),
                        ));
                    }
                }
                Pick::Type if self.editing => {
                    row.push(strong("type a model: ".into()));
                    row.push(Span::raw(self.typed.clone()));
                    row.push(Span::styled("▏", Style::new().fg(look::ACCENT)));
                }
                Pick::Type => row.push(strong("type a model…".into())),
            }
            out.push((Line::from(row), Some(i)));
        }
        out
    }
}

/// A typed model, trimmed, or why it is refused.
///
/// # Errors
/// A message when it is empty, holds spaces, or is not a model name.
pub fn typed_model(text: &str) -> Result<String, String> {
    let m = text.trim();
    if m.is_empty() {
        return Err("Type a model name, or pick a default.".into());
    }
    if m.contains(char::is_whitespace) {
        return Err("A model name has no spaces.".into());
    }
    if !kitchn_core::valid_model(m) {
        return Err(format!("{m:?} is not a model name."));
    }
    Ok(m.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::CacheProblem;
    use ratatui::crossterm::event::KeyModifiers;

    fn catalog() -> Catalog {
        Catalog {
            codex: crate::models::parse_codex_cache(crate::models::FIXTURE),
            claude: crate::models::claude_aliases(|k| {
                (k == "ANTHROPIC_DEFAULT_OPUS_MODEL").then(|| "claude-opus-5-5".to_owned())
            }),
            codex_default: Some("nova-3".into()),
            claude_default: None,
        }
    }

    fn press(p: &mut Picker, code: KeyCode) -> Picked {
        p.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn text(p: &Picker) -> Vec<String> {
        p.lines(2, 80)
            .into_iter()
            .map(|(l, _)| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn codex_lists_the_cache_between_default_and_typing() {
        let p = Picker::open(Post::Cook, Some(Agent::Codex), &catalog(), None);
        let lines = text(&p);
        assert_eq!(lines.len(), 7, "{lines:#?}");
        assert_eq!(
            lines.first().map(|l| l.trim_end()),
            Some("  ▸ kitchn default  gpt-6-sol")
        );
        assert_eq!(
            lines.get(1).map(|l| l.trim()),
            Some("agent default  nova-3")
        );
        assert!(
            lines
                .get(2)
                .is_some_and(|l| l.contains("nova-3") && l.contains("Nova 3"))
        );
        assert_eq!(lines.last().map(|l| l.trim()), Some("type a model…"));
    }

    #[test]
    fn arrows_and_enter_choose_a_model_or_the_default() {
        let mut p = Picker::open(Post::Cook, Some(Agent::Codex), &catalog(), None);
        for _ in 0..3 {
            press(&mut p, KeyCode::Down);
        }
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            Picked::Chose(Choice::Model("nova-3-mini".into()))
        );
        let mut p = Picker::open(Post::Cook, Some(Agent::Codex), &catalog(), Some("vega-2"));
        assert_eq!(p.at, 4, "opens on the current model");
        for _ in 0..9 {
            press(&mut p, KeyCode::Up);
        }
        assert_eq!(press(&mut p, KeyCode::Enter), Picked::Chose(Choice::Kitchn));
        press(&mut p, KeyCode::Down);
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            Picked::Chose(Choice::AgentDefault)
        );
        let mut p = Picker::open(
            Post::Cook,
            Some(Agent::Codex),
            &catalog(),
            Some(kitchn_core::AGENT_DEFAULT),
        );
        assert_eq!(p.at, 1, "opens on the agent default when it is set");
        let stored = Picker::open(
            Post::Cook,
            Some(Agent::Codex),
            &catalog(),
            Some(kitchn_core::KITCHN_DEFAULT),
        );
        assert_eq!(stored.at, 0, "kitchn's default stored opens on it");
        assert_eq!(press(&mut p, KeyCode::Esc), Picked::Closed);
    }

    #[test]
    fn a_click_selects_and_only_enter_takes_it() {
        let mut p = Picker::open(Post::Cook, Some(Agent::Codex), &catalog(), None);
        p.select(5);
        assert_eq!(p.state(), PickState::List);
        p.select(99);
        assert_eq!(p.at, 5, "a click past the list changes nothing");
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            Picked::Chose(Choice::Model("orion-1".into()))
        );
    }

    #[test]
    fn typing_a_model_is_validated() {
        let mut p = Picker::open(Post::Cook, Some(Agent::Claude), &catalog(), None);
        for _ in 0..9 {
            press(&mut p, KeyCode::Down);
        }
        assert_eq!(press(&mut p, KeyCode::Enter), Picked::Open);
        assert_eq!(p.state(), PickState::Typing);
        assert!(
            matches!(press(&mut p, KeyCode::Enter), Picked::Refused(e) if e.contains("Type a model"))
        );
        for c in "my model".chars() {
            press(&mut p, KeyCode::Char(c));
        }
        assert!(
            matches!(press(&mut p, KeyCode::Enter), Picked::Refused(e) if e.contains("no spaces"))
        );
        for _ in 0..6 {
            press(&mut p, KeyCode::Backspace);
        }
        for c in "-x".chars() {
            press(&mut p, KeyCode::Char(c));
        }
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            Picked::Chose(Choice::Model("my-x".into()))
        );
        assert!(typed_model("a;b").is_err_and(|e| e.contains("not a model name")));
    }

    #[test]
    fn claude_shows_its_aliases_and_what_they_resolve_to() {
        let p = Picker::open(Post::Commis, Some(Agent::Claude), &catalog(), Some("opus"));
        let lines = text(&p);
        assert_eq!(lines.len(), 7, "{lines:#?}");
        let opus = lines.get(3).cloned().unwrap_or_default();
        assert!(
            opus.contains("▸ opus") && opus.contains("claude-opus-5-5"),
            "{opus}"
        );
        assert_eq!(lines.get(4).map(|l| l.trim()), Some("sonnet"));
        assert_eq!(
            lines.first().map(|l| l.trim()),
            Some("kitchn default  sonnet")
        );
        assert_eq!(
            lines.get(1).map(|l| l.trim()),
            Some("agent default"),
            "the agent's own default unknown"
        );
    }

    #[test]
    fn a_missing_cache_falls_back_to_typing_with_a_note() {
        let mut c = catalog();
        c.codex = Err(CacheProblem::Missing);
        let mut p = Picker::open(Post::Expediter, Some(Agent::Codex), &c, Some("old-1"));
        let lines = text(&p);
        assert_eq!(lines.len(), 4, "a note, the defaults, typing: {lines:#?}");
        assert!(
            lines
                .first()
                .is_some_and(|l| l.contains("no Codex model cache: type a model"))
        );
        assert_eq!(
            p.state(),
            PickState::Typing,
            "free text, the current model in it"
        );
        press(&mut p, KeyCode::Char('b'));
        assert_eq!(
            press(&mut p, KeyCode::Enter),
            Picked::Chose(Choice::Model("old-1b".into()))
        );
        c.codex = Err(CacheProblem::Malformed("expected a map".into()));
        let lines = text(&Picker::open(Post::Expediter, Some(Agent::Codex), &c, None));
        assert!(
            lines.first().is_some_and(|l| l.contains("not as expected")),
            "{lines:#?}"
        );
    }

    #[test]
    fn an_unknown_agent_offers_only_default_and_typing() {
        let p = Picker::open(Post::Inspector, None, &catalog(), None);
        let lines = text(&p);
        assert_eq!(lines.len(), 4, "{lines:#?}");
        assert!(lines.first().is_some_and(|l| l.contains("choose an agent")));
        assert_eq!(
            lines.get(1).map(|l| l.trim()),
            Some("kitchn default  opus or gpt-6-sol")
        );
    }
}
