//! `kitchn setup` as a one-screen form: settings on the left, the tools
//! kitchn found on the right, Enter to save.

use std::path::Path;

use anyhow::Result;
use kitchn_core::{Agent, Config, Post, Stations};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use crate::account::GhAccount;
use crate::setup::Tool;

const ACCENT: Color = Color::Rgb(255, 176, 102);
const DIM: Color = Color::Rgb(120, 120, 135);

/// A field of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Owner,
    Prefix,
    GhUser,
    MinFree,
    Palette,
    /// A post's agent (←/→) and model (typed).
    Station(Post),
}

/// The Stations section's rows, one per post.
const STATIONS: [Field; 6] = [
    Field::Station(Post::SousChef),
    Field::Station(Post::Cook),
    Field::Station(Post::Inspector),
    Field::Station(Post::Expediter),
    Field::Station(Post::Commis),
    Field::Station(Post::Gardener),
];

/// `head` followed by the Stations section.
const fn with_stations<const N: usize, const M: usize>(head: [Field; N]) -> [Field; M] {
    let mut out = [Field::Prefix; M];
    let mut i = 0;
    while i < M {
        out[i] = if i < N { head[i] } else { STATIONS[i - N] };
        i += 1;
    }
    out
}

impl Field {
    /// The global settings.
    const GLOBAL: [Self; 11] = with_stations([
        Self::Owner,
        Self::GhUser,
        Self::Prefix,
        Self::MinFree,
        Self::Palette,
    ]);
    /// The global settings, inside the board.
    const GLOBAL_NO_PALETTE: [Self; 10] =
        with_stations([Self::Owner, Self::GhUser, Self::Prefix, Self::MinFree]);
    /// One project's overrides.
    const PROJECT: [Self; 8] = with_stations([Self::GhUser, Self::Prefix]);
    /// One project's overrides when it is not on GitHub: no gh account.
    const PROJECT_NOT_GITHUB: [Self; 7] = with_stations([Self::Prefix]);

    const fn label(self) -> &'static str {
        match self {
            Self::Owner => "Your name",
            Self::Prefix => "Branch prefix",
            Self::GhUser => "GitHub account",
            Self::MinFree => "Warn below (GB free)",
            Self::Palette => "kitchn palette in Rex",
            Self::Station(p) => p.label(),
        }
    }

    const fn help(self) -> &'static str {
        match self {
            Self::Owner => "How briefs and the sous-chef address you: \"ask Dana\".",
            Self::Prefix => "New branches start with this, e.g. dana/fix-login.",
            Self::GhUser => {
                "The gh login kitchn and its agents use (gh auth login adds one). ←/→ to pick."
            }
            Self::MinFree => "Below this, kitchn warns you and cleans idle worktrees.",
            Self::Palette => {
                "Adds a marked block to ~/.config/rex/init.lua (backed up). Space to toggle."
            }
            Self::Station(p) => p.what(),
        }
    }

    const fn is_text(self) -> bool {
        matches!(self, Self::Owner | Self::Prefix | Self::MinFree)
    }
}

/// kitchn's palette in Rex's init.lua.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Palette {
    /// Add it on save.
    Load,
    /// Leave init.lua alone.
    Skip,
    /// It is there already.
    Loaded,
}

/// What happened after a key.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Keep going.
    Continue,
    /// Save these.
    Save,
    /// Leave without saving.
    Cancel,
}

/// The values a form opened with: saving applies only what differs from
/// them, over a fresh read of the settings, so a change made elsewhere
/// meanwhile survives.
struct Opened {
    owner: String,
    prefix: String,
    min_free: String,
    gh: usize,
    own: Stations,
}

/// `fresh`, with each station field that `now` changed from `opened`.
fn apply_changes(fresh: &Stations, opened: &Stations, now: &Stations) -> Stations {
    let mut out = fresh.clone();
    for post in Post::ALL {
        let (was, is) = (opened.get(post), now.get(post));
        let s = out.get_mut(post);
        if was.agent != is.agent {
            s.agent = is.agent;
        }
        if was.model != is.model {
            s.model.clone_from(&is.model);
        }
    }
    out
}

/// The form's state.
pub struct Form {
    /// What it opened with.
    opened: Opened,
    owner: String,
    prefix: String,
    /// The prefix was typed by hand: stop deriving it from the name.
    prefix_edited: bool,
    /// The stations this form sets: the global ones, or a project's overrides.
    own: Stations,
    /// What an unset station falls back to: nothing (kitchn's defaults) for
    /// the global form, the global stations for a project's.
    base: Stations,
    min_free: String,
    palette: Palette,
    focus: usize,
    error: Option<String>,
    tools: Vec<Tool>,
    home: String,
    fields: &'static [Field],
    /// Logged-in accounts; `gh` 0 is "gh's active account".
    accounts: Vec<GhAccount>,
    gh: usize,
    project: Option<String>,
    /// Where a project not on GitHub is hosted, for its side panel.
    host_note: Option<String>,
    /// Inside the board: no palette field, Esc discards.
    embedded: bool,
}

impl Form {
    /// A form showing `current`.
    #[must_use]
    pub fn new(
        current: &Config,
        tools: &[Tool],
        home: &Path,
        palette_already: bool,
        accounts: &[GhAccount],
        project: Option<&str>,
    ) -> Self {
        let gh = current
            .gh_user
            .as_ref()
            .and_then(|u| accounts.iter().position(|a| &a.login == u))
            .map_or(0, |i| i + 1);
        // A project's form sets what the project stores, even where it
        // equals the global value; the global form, the global stations.
        let own = project.map_or_else(
            || current.stations.clone(),
            |p| {
                current
                    .projects
                    .get(p)
                    .map(|c| c.stations.clone())
                    .unwrap_or_default()
            },
        );
        Self {
            opened: Opened {
                owner: current.owner.clone(),
                prefix: current.branch_prefix.clone(),
                min_free: current.min_free_gb.to_string(),
                gh,
                own: own.clone(),
            },
            fields: if project.is_some() {
                &Field::PROJECT
            } else {
                &Field::GLOBAL
            },
            accounts: accounts.to_vec(),
            gh,
            project: project.map(str::to_owned),
            host_note: None,
            embedded: false,
            owner: current.owner.clone(),
            prefix: current.branch_prefix.clone(),
            prefix_edited: Config::for_name(&current.owner).branch_prefix != current.branch_prefix,
            own,
            base: Stations::default(),
            min_free: current.min_free_gb.to_string(),
            palette: if palette_already {
                Palette::Loaded
            } else {
                Palette::Load
            },
            focus: 0,
            error: None,
            tools: tools.to_vec(),
            home: home.display().to_string(),
        }
    }

    /// For a project not on GitHub: no gh account field; `note` (where it is
    /// hosted) in the side panel instead.
    #[must_use]
    pub fn hosted_on(mut self, note: Option<String>) -> Self {
        if note.is_some() && self.project.is_some() {
            self.fields = &Field::PROJECT_NOT_GITHUB;
            self.focus = 0;
        }
        self.host_note = note;
        self
    }

    /// For a project's form: `global` are the global stations, which its
    /// unset stations show as their fallback.
    #[must_use]
    pub fn under(mut self, global: &Stations) -> Self {
        if self.project.is_some() {
            self.base = global.clone();
        }
        self
    }

    /// For the board's Setup tab: no palette field; Esc discards edits.
    #[must_use]
    pub fn embedded(mut self) -> Self {
        self.embedded = true;
        if self.project.is_none() {
            self.fields = &Field::GLOBAL_NO_PALETTE;
        }
        self
    }

    /// Shows a message under the form (e.g. why saving failed).
    pub fn set_error(&mut self, message: String) {
        self.error = Some(message);
    }

    fn field(&self) -> Field {
        self.fields
            .get(self.focus)
            .copied()
            .unwrap_or(Field::Prefix)
    }

    fn text_mut(&mut self) -> Option<&mut String> {
        match self.field() {
            Field::Owner => Some(&mut self.owner),
            Field::Prefix => Some(&mut self.prefix),
            Field::MinFree => Some(&mut self.min_free),
            Field::Station(p) => Some(self.own.get_mut(p).model.get_or_insert_with(String::new)),
            Field::Palette | Field::GhUser => None,
        }
    }

    fn toggle(&mut self, forward: bool) {
        match self.field() {
            Field::Station(p) => {
                let agent = &mut self.own.get_mut(p).agent;
                // Unset (inherit), claude, codex, around.
                *agent = match (*agent, forward) {
                    (None, true) | (Some(Agent::Codex), false) => Some(Agent::Claude),
                    (Some(Agent::Claude), true) | (None, false) => Some(Agent::Codex),
                    (Some(Agent::Codex), true) | (Some(Agent::Claude), false) => None,
                };
            }
            Field::Palette => {
                self.palette = match self.palette {
                    Palette::Load => Palette::Skip,
                    Palette::Skip => Palette::Load,
                    Palette::Loaded => Palette::Loaded,
                };
            }
            Field::GhUser => {
                let n = self.accounts.len() + 1;
                self.gh = if forward {
                    (self.gh + 1) % n
                } else {
                    (self.gh + n - 1) % n
                };
            }
            Field::Owner | Field::Prefix | Field::MinFree => {}
        }
    }

    fn after_edit(&mut self) {
        match self.field() {
            Field::Owner if !self.prefix_edited => {
                self.prefix = Config::for_name(&self.owner).branch_prefix;
            }
            Field::Prefix => self.prefix_edited = true,
            Field::Station(p) => {
                let model = &mut self.own.get_mut(p).model;
                if model.as_deref() == Some("") {
                    *model = None;
                }
            }
            Field::Owner | Field::MinFree | Field::Palette | Field::GhUser => {}
        }
    }

    /// `base`, a fresh read of the settings, with the fields changed in the
    /// form since it opened; or what is wrong with them. For a project's
    /// form, `base` is the project's settings (`for_project`), and its
    /// stations as set are under `projects`.
    ///
    /// # Errors
    /// A message for the first invalid field.
    pub fn result(&self, base: &Config) -> std::result::Result<(Config, bool), String> {
        let owner = self.owner.trim();
        if owner.is_empty() {
            return Err("Your name can't be empty.".into());
        }
        let prefix = self.prefix.trim();
        if prefix.contains(char::is_whitespace) || prefix.contains("..") {
            return Err("The branch prefix can't hold spaces or \"..\".".into());
        }
        let min_free_gb = self
            .min_free
            .trim()
            .parse()
            .map_err(|_| "GB free must be a whole number.".to_owned())?;
        if let Some(a) = self.gh.checked_sub(1).and_then(|i| self.accounts.get(i))
            && !a.ok()
        {
            return Err(format!(
                "{}'s gh login doesn't work: gh auth login -u {}",
                a.login, a.login
            ));
        }
        let was = &self.opened;
        let mut c = base.clone();
        if self.owner != was.owner {
            owner.clone_into(&mut c.owner);
        }
        if self.prefix != was.prefix {
            prefix.clone_into(&mut c.branch_prefix);
        }
        if let Some(p) = &self.project {
            // What the project stores: saved as it is (save_choice).
            let fresh = base
                .projects
                .get(p)
                .map(|x| x.stations.clone())
                .unwrap_or_default();
            let own = apply_changes(&fresh, &was.own, &self.own);
            c.stations = self.base.overridden_by(&own);
            c.projects.entry(p.clone()).or_default().stations = own;
        } else {
            c.stations = apply_changes(&base.stations, &was.own, &self.own);
        }
        if self.gh != was.gh {
            c.gh_user = self
                .gh
                .checked_sub(1)
                .and_then(|i| self.accounts.get(i))
                .map(|a| a.login.clone());
        }
        if self.min_free != was.min_free {
            c.min_free_gb = min_free_gb;
        }
        c.validate().map_err(|e| e.to_string())?;
        Ok((c, self.palette == Palette::Load))
    }

    /// Applies a key.
    pub fn key(&mut self, k: KeyEvent) -> Outcome {
        self.error = None;
        let last = self.fields.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                return Outcome::Cancel;
            }
            KeyCode::Char('s') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                return Outcome::Save;
            }
            KeyCode::Enter if self.focus == last => return Outcome::Save,
            KeyCode::Enter | KeyCode::Down | KeyCode::Tab => {
                self.focus = (self.focus + 1).min(last);
            }
            KeyCode::Up | KeyCode::BackTab => self.focus = self.focus.saturating_sub(1),
            KeyCode::Left if !self.field().is_text() => self.toggle(false),
            KeyCode::Right | KeyCode::Char(' ') if !self.field().is_text() => self.toggle(true),
            KeyCode::Backspace => {
                if let Some(t) = self.text_mut() {
                    t.pop();
                    self.after_edit();
                }
            }
            KeyCode::Char(ch) => {
                let numeric = self.field() == Field::MinFree;
                if let Some(t) = self.text_mut()
                    && (!numeric || ch.is_ascii_digit())
                {
                    t.push(ch);
                    self.after_edit();
                }
            }
            _ => {}
        }
        Outcome::Continue
    }

    fn value(&self, f: Field) -> Line<'_> {
        let chip = |on: bool, text: &str| {
            if on {
                Span::styled(
                    format!(" {text} "),
                    Style::new().fg(Color::Black).bg(ACCENT).bold(),
                )
            } else {
                Span::styled(format!(" {text} "), Style::new().fg(DIM))
            }
        };
        match f {
            Field::Owner => Line::from(self.owner.as_str()),
            Field::Prefix => Line::from(vec![
                Span::raw(self.prefix.as_str()),
                Span::styled("fix-login", Style::new().fg(DIM)),
            ]),
            Field::MinFree => Line::from(self.min_free.as_str()),
            Field::GhUser if self.accounts.is_empty() => Line::from(Span::styled(
                "gh is not logged in: gh auth login",
                Style::new().fg(Color::Red),
            )),
            Field::GhUser => {
                // One chip with arrows; the full list is in the right panel.
                let label = match self.gh.checked_sub(1).and_then(|i| self.accounts.get(i)) {
                    Some(a) if a.ok() => a.login.clone(),
                    Some(a) => format!("{} ✗", a.login),
                    None => {
                        let active = self
                            .accounts
                            .iter()
                            .find(|a| a.active)
                            .map_or("?", |a| a.login.as_str());
                        format!("gh's active ({active})")
                    }
                };
                Line::from(vec![
                    Span::styled("‹", Style::new().fg(DIM)),
                    chip(true, &label),
                    Span::styled("›", Style::new().fg(DIM)),
                ])
            }
            Field::Station(p) => self.station_value(p),
            Field::Palette if self.palette == Palette::Loaded => Line::from(Span::styled(
                "✓ already loaded",
                Style::new().fg(Color::Green),
            )),
            Field::Palette => Line::from(vec![
                chip(self.palette == Palette::Load, "load it"),
                chip(self.palette == Palette::Skip, "skip"),
            ]),
        }
    }

    /// A station's row: its agent as a chip, then its model; dim where it
    /// falls back (to the global stations, or to kitchn's default).
    fn station_value(&self, post: Post) -> Line<'_> {
        let own = self.own.get(post);
        let base = self.base.get(post);
        let dim = Style::new().fg(DIM);
        let agent = match own.agent {
            Some(a) => Span::styled(
                format!(" {a} "),
                Style::new().fg(Color::Black).bg(ACCENT).bold(),
            ),
            None => Span::styled(
                format!(
                    " {} ",
                    base.agent
                        .or(post.default_agent())
                        .map_or("other", Agent::as_str)
                ),
                dim,
            ),
        };
        let model = match &own.model {
            Some(m) => Span::raw(m.as_str()),
            None => Span::styled(base.model.as_deref().unwrap_or("default model"), dim),
        };
        let mut spans = vec![
            Span::styled("‹", dim),
            agent,
            Span::styled("› ", dim),
            model,
        ];
        if self.project.is_some() && (own.agent.is_some() || own.model.is_some()) {
            spans.push(Span::styled("  overrides global", Style::new().fg(ACCENT)));
        }
        Line::from(spans)
    }

    /// The help line for the focused field.
    fn help(&self) -> String {
        let f = self.field();
        let Field::Station(p) = f else {
            return f.help().to_owned();
        };
        let unset = match (&self.project, p == Post::Inspector) {
            (Some(_), _) => "Dim: the global setting.",
            (None, true) => "Unset: the agent that did not write it.",
            (None, false) => "Dim: kitchn's default.",
        };
        format!("{} ←/→ agent, type a model (--model). {unset}", f.help())
    }

    /// The form as a whole screen.
    fn draw(&self, frame: &mut Frame) {
        self.draw_in(frame, frame.area());
    }

    /// The form as a card centered in `full` (the board's Setup tab).
    pub fn draw_in(&self, frame: &mut Frame, full: Rect) {
        // A card, not the whole terminal: centered, at most 104 x 29.
        let w = full.width.min(104);
        let h = full.height.min(29);
        let area = Rect::new(
            full.x + (full.width - w) / 2,
            full.y + (full.height - h) / 2,
            w,
            h,
        );
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(vec![
                    Span::styled("kitchn", Style::new().fg(ACCENT).bold()),
                    Span::raw(" setup"),
                    Span::styled(
                        self.project
                            .as_ref()
                            .map_or_else(String::new, |p| format!(" · {p}")),
                        Style::new().fg(ACCENT),
                    ),
                ]),
                Line::from(Span::styled(
                    match &self.project {
                        Some(p) => format!(
                            "overrides for {p} in {}/config.json; the rest stays global",
                            self.home
                        ),
                        None => format!("settings live in {}/config.json", self.home),
                    },
                    Style::new().fg(DIM),
                )),
            ]),
            head.inner(ratatui::layout::Margin::new(2, 0)),
        );
        let [form, tools] =
            Layout::horizontal([Constraint::Percentage(62), Constraint::Percentage(38)])
                .areas(body);
        self.draw_form(frame, form);
        self.draw_tools(frame, tools);
        let keys = if self.embedded {
            "↑↓ move · type to edit · ←→/space choose · ctrl-s save · esc discard · ⇥ other tabs"
        } else {
            "↑↓ move · type to edit · ←→/space choose · ⏎ next · ctrl-s save · esc cancel"
        };
        let line = self.error.as_ref().map_or_else(
            || Line::from(Span::styled(keys, Style::new().fg(DIM))),
            |e| Line::from(Span::styled(e.as_str(), Style::new().fg(Color::Red).bold())),
        );
        frame.render_widget(
            Paragraph::new(line),
            foot.inner(ratatui::layout::Margin::new(2, 0)),
        );
    }

    fn draw_form(&self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" You ")
            .border_style(Style::new().fg(DIM));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let mut lines = Vec::with_capacity(self.fields.len() * 2 + 1);
        let mut focus_line = 0;
        for (i, f) in self.fields.iter().copied().enumerate() {
            let on = i == self.focus;
            let marker = if on {
                Span::styled("▌ ", Style::new().fg(ACCENT))
            } else {
                Span::raw("  ")
            };
            let label = if on {
                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            let mut value = self.value(f);
            let cursor = match f {
                _ if !on => None,
                Field::Station(p) => Some(if self.own.get(p).model.is_some() {
                    5
                } else {
                    4
                }),
                _ if f.is_text() => Some(1),
                _ => None,
            };
            if let Some(at) = cursor {
                value.spans.insert(
                    at.min(value.spans.len()),
                    Span::styled("▏", Style::new().fg(ACCENT)),
                );
            }
            let station = matches!(f, Field::Station(_));
            if station
                && i.checked_sub(1)
                    .and_then(|j| self.fields.get(j))
                    .is_none_or(|g| !matches!(g, Field::Station(_)))
            {
                lines.push(Line::from(vec![
                    Span::styled("  Stations", Style::new().fg(DIM).bold()),
                    Span::styled("  agent · model", Style::new().fg(DIM)),
                ]));
            }
            if on {
                focus_line = lines.len();
            }
            let width = if station { 12 } else { 22 };
            let mut row = vec![
                marker,
                Span::styled(format!("{:<width$}", f.label()), label),
            ];
            row.extend(value.spans);
            lines.push(Line::from(row));
            if !station {
                lines.push(Line::raw(""));
            }
        }
        let [fields, help] = Layout::vertical([Constraint::Min(1), Constraint::Length(2)])
            .areas(inner.inner(ratatui::layout::Margin::new(1, 1)));
        // Too short for every row: scroll so the focused one shows.
        let scroll =
            u16::try_from(focus_line.saturating_sub(usize::from(fields.height).saturating_sub(1)))
                .unwrap_or(u16::MAX);
        frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), fields);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                self.help(),
                Style::new().fg(DIM).italic(),
            )))
            .wrap(ratatui::widgets::Wrap { trim: true }),
            help,
        );
    }

    /// The logged-in accounts, the chosen one marked.
    fn draw_accounts(&self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" GitHub accounts (gh) ")
            .border_style(Style::new().fg(DIM));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let mut lines: Vec<Line> = self
            .accounts
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let chosen = self.gh == i + 1 || (self.gh == 0 && a.active);
                let (mark, color) = if a.ok() {
                    ("✓", Color::Green)
                } else {
                    ("✗", Color::Red)
                };
                Line::from(vec![
                    Span::styled(if chosen { "▸ " } else { "  " }, Style::new().fg(ACCENT)),
                    Span::styled(format!("{mark} "), Style::new().fg(color)),
                    Span::styled(
                        a.login.as_str(),
                        if chosen {
                            Style::new().bold()
                        } else {
                            Style::new()
                        },
                    ),
                    Span::styled(if a.active { "  active" } else { "" }, Style::new().fg(DIM)),
                ])
            })
            .collect();
        if lines.is_empty() {
            lines.push(Line::from(Span::styled(
                "none: gh auth login",
                Style::new().fg(Color::Red),
            )));
        }
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "add one: gh auth login",
            Style::new().fg(DIM),
        )));
        frame.render_widget(
            Paragraph::new(lines),
            inner.inner(ratatui::layout::Margin::new(1, 1)),
        );
    }

    /// Where a project not on GitHub is hosted, instead of gh's accounts.
    fn draw_host(frame: &mut Frame, area: Rect, note: &str) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" Code host ")
            .border_style(Style::new().fg(DIM));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let lines = vec![
            Line::from(note.to_owned()),
            Line::raw(""),
            Line::from(Span::styled(
                "found from the checkout's origin; no GitHub account is used",
                Style::new().fg(DIM),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: true }),
            inner.inner(ratatui::layout::Margin::new(1, 1)),
        );
    }

    fn draw_tools(&self, frame: &mut Frame, area: Rect) {
        if let (Some(_), Some(note)) = (&self.project, &self.host_note) {
            Self::draw_host(frame, area, note);
            return;
        }
        if self.project.is_some() || self.field() == Field::GhUser {
            self.draw_accounts(frame, area);
            return;
        }
        let ok = self.tools.iter().all(|t| t.found || !t.needed);
        let title = if ok {
            " Tools ✓ "
        } else {
            " Tools: something's missing "
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(title)
            .border_style(Style::new().fg(if ok { DIM } else { Color::Red }));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let lines: Vec<Line> = self
            .tools
            .iter()
            .flat_map(|t| {
                let color = match (t.found, t.needed) {
                    (true, _) => Color::Green,
                    (false, true) => Color::Red,
                    (false, false) => DIM,
                };
                let optional = if t.needed { "" } else { " · optional" };
                [
                    Line::from(vec![
                        Span::styled(format!("{} ", t.mark()), Style::new().fg(color).bold()),
                        Span::styled(t.name, Style::new().bold()),
                    ]),
                    Line::from(Span::styled(
                        format!("  {}{optional}", t.what),
                        Style::new().fg(DIM),
                    )),
                ]
            })
            .collect();
        frame.render_widget(
            Paragraph::new(lines),
            inner.inner(ratatui::layout::Margin::new(1, 1)),
        );
    }
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    form: &mut Form,
    base: &Config,
) -> Result<Option<(Config, bool)>> {
    loop {
        terminal.draw(|f| form.draw(f))?;
        if let Event::Key(k) = event::read()?
            && k.kind == KeyEventKind::Press
        {
            match form.key(k) {
                Outcome::Continue => {}
                Outcome::Cancel => return Ok(None),
                Outcome::Save => match form.result(base) {
                    Ok(done) => return Ok(Some(done)),
                    Err(e) => form.error = Some(e),
                },
            }
        }
    }
}

/// Shows the form; `None` when cancelled. Settings it has no field for
/// (other projects, leanDebug, boardShare…) are kept from `base`.
pub fn run(mut form: Form, base: &Config) -> Result<Option<(Config, bool)>> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut form, base);
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_not_on_github_has_no_gh_account_field() {
        let f = Form::new(
            &Config::default(),
            &[],
            Path::new("/h"),
            false,
            &[],
            Some("specs"),
        )
        .hosted_on(Some("GitLab git.example.org/team/specs · glab".into()));
        assert_eq!(f.fields, &Field::PROJECT_NOT_GITHUB);
        assert!(!f.fields.contains(&Field::GhUser));
    }

    #[test]
    fn a_github_project_keeps_its_gh_account_field() {
        let f = Form::new(
            &Config::default(),
            &[],
            Path::new("/h"),
            false,
            &[],
            Some("eu"),
        )
        .hosted_on(None);
        assert!(f.fields.contains(&Field::GhUser));
        let global = Form::new(&Config::default(), &[], Path::new("/h"), false, &[], None)
            .hosted_on(Some("x".into()));
        assert!(
            global.fields.contains(&Field::GhUser),
            "the global form is not a project's"
        );
    }

    fn press(form: &mut Form, code: KeyCode) -> Outcome {
        form.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn typed(form: &mut Form, text: &str) {
        for ch in text.chars() {
            press(form, KeyCode::Char(ch));
        }
    }

    fn accounts() -> Vec<GhAccount> {
        ["work", "home"]
            .iter()
            .map(|l| GhAccount {
                login: (*l).into(),
                active: *l == "work",
                state: "success".into(),
            })
            .collect()
    }

    #[test]
    fn account_picker_cycles_through_logins_and_active() {
        let mut f = form();
        press(&mut f, KeyCode::Down);
        let pick = |f: &Form| {
            f.result(&Config::default())
                .map_or_else(|e| unreachable!("{e}"), |(c, _)| c.gh_user)
        };
        assert_eq!(pick(&f), None);
        press(&mut f, KeyCode::Right);
        press(&mut f, KeyCode::Right);
        assert_eq!(pick(&f).as_deref(), Some("home"));
        press(&mut f, KeyCode::Right);
        assert_eq!(pick(&f), None, "wraps back to gh's active account");
    }

    #[test]
    fn project_form_shows_only_overrides_and_refuses_a_broken_login() {
        let mut broken = accounts();
        if let Some(a) = broken.get_mut(1) {
            a.state = "failure".into();
        }
        let mut f = Form::new(
            &Config::for_name("Dana"),
            &[],
            Path::new("/h"),
            false,
            &broken,
            Some("eu"),
        );
        assert_eq!(f.fields, &Field::PROJECT);
        press(&mut f, KeyCode::Left);
        assert!(
            f.result(&Config::default())
                .is_err_and(|e| e.contains("gh auth login -u home"))
        );
    }

    fn form() -> Form {
        Form::new(
            &Config::for_name("Dana"),
            &[],
            Path::new("/h"),
            false,
            &accounts(),
            None,
        )
    }

    #[test]
    fn typing_a_name_follows_with_the_prefix_until_it_is_edited() {
        let mut f = form();
        for _ in 0..4 {
            press(&mut f, KeyCode::Backspace);
        }
        typed(&mut f, "Lee");
        assert_eq!(f.prefix, "lee/");
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Down);
        typed(&mut f, "x");
        press(&mut f, KeyCode::Up);
        press(&mut f, KeyCode::Up);
        typed(&mut f, "n");
        assert_eq!((f.owner.as_str(), f.prefix.as_str()), ("Leen", "lee/x"));
    }

    #[test]
    fn toggles_and_save_on_the_last_field() {
        let mut f = form();
        for _ in 0..3 {
            press(&mut f, KeyCode::Down);
        }
        typed(&mut f, "x5");
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Char(' '));
        // Sous-chef: codex (←: unset, then codex going back).
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Left);
        // Cook: claude, then a model.
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Right);
        typed(&mut f, "claude-fable-5-2");
        for _ in 0..4 {
            assert_eq!(press(&mut f, KeyCode::Enter), Outcome::Continue);
        }
        assert_eq!(f.field(), Field::Station(Post::Gardener));
        assert_eq!(press(&mut f, KeyCode::Enter), Outcome::Save);
        let (c, palette) = f
            .result(&Config::default())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((c.min_free_gb, palette), (305, false));
        assert_eq!(c.stations.sous_chef.agent, Some(Agent::Codex));
        assert_eq!(
            (c.stations.cook.agent, c.stations.cook.model.as_deref()),
            (Some(Agent::Claude), Some("claude-fable-5-2"))
        );
        assert!(
            c.stations.inspector.agent.is_none() && c.stations.gardener.model.is_none(),
            "untouched stations stay unset"
        );
    }

    /// The global form, focused on `post`'s row.
    fn at_station(post: Post) -> Form {
        let mut f = form();
        while f.field() != Field::Station(post) {
            press(&mut f, KeyCode::Down);
        }
        f
    }

    #[test]
    fn a_station_agent_cycles_through_unset() {
        let mut f = at_station(Post::Inspector);
        let agent = |f: &Form| f.own.inspector.agent;
        assert_eq!(agent(&f), None);
        press(&mut f, KeyCode::Right);
        assert_eq!(agent(&f), Some(Agent::Claude));
        press(&mut f, KeyCode::Char(' '));
        assert_eq!(agent(&f), Some(Agent::Codex));
        press(&mut f, KeyCode::Right);
        assert_eq!(agent(&f), None, "wraps back to unset");
        press(&mut f, KeyCode::Left);
        assert_eq!(agent(&f), Some(Agent::Codex));
    }

    #[test]
    fn an_erased_model_is_unset_and_a_bad_one_refused() {
        let mut f = at_station(Post::Commis);
        typed(&mut f, "luna");
        for _ in 0..4 {
            press(&mut f, KeyCode::Backspace);
        }
        assert_eq!(f.own.commis.model, None, "empty means the agent's default");
        press(&mut f, KeyCode::Backspace);
        assert_eq!(f.own.commis.model, None);
        typed(&mut f, "a;b");
        assert!(
            f.result(&Config::default())
                .is_err_and(|e| e.contains("not a model name")),
        );
    }

    /// A project form for `eu` over `global`, as `kitchn setup eu` builds it.
    fn project_form(global: &Config) -> Form {
        Form::new(
            &global.for_project("eu"),
            &[],
            Path::new("/h"),
            true,
            &accounts(),
            Some("eu"),
        )
        .under(&global.stations)
    }

    fn global_with_eu() -> Config {
        let mut global = Config::for_name("Dana");
        global.stations.cook.model = Some("claude-opus-5-5".into());
        global.stations.expediter.agent = Some(Agent::Claude);
        let mut eu = kitchn_core::ProjectConfig::default();
        eu.stations.cook.model = Some("luna".into());
        eu.stations.cook.agent = Some(Agent::Codex);
        global.projects.insert("eu".into(), eu);
        global
    }

    #[test]
    fn a_project_form_edits_only_its_overrides() {
        let global = global_with_eu();
        let mut f = project_form(&global);
        assert_eq!(
            (f.own.cook.agent, f.own.cook.model.as_deref()),
            (Some(Agent::Codex), Some("luna"))
        );
        assert!(
            f.own.expediter.agent.is_none(),
            "the global value is not copied"
        );
        // Clear the cook's model: it falls back to the global one.
        while f.field() != Field::Station(Post::Cook) {
            press(&mut f, KeyCode::Down);
        }
        for _ in 0..4 {
            press(&mut f, KeyCode::Backspace);
        }
        let (chosen, _) = f
            .result(&global.for_project("eu"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            chosen.station(Post::Cook),
            (Some(Agent::Codex), Some("claude-opus-5-5".into()))
        );
        assert_eq!(chosen.station(Post::Expediter).0, Some(Agent::Claude));
        let home = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let mut saved = global.clone();
        crate::setup::save_choice(
            &kitchn_core::Home::new(home.path()),
            &mut saved,
            Some("eu"),
            chosen,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let eu = saved.projects.get("eu").map(|p| p.stations.clone());
        assert_eq!(
            eu.map(|s| (s.cook.agent, s.cook.model, s.expediter.agent)),
            Some((Some(Agent::Codex), None, None))
        );
    }

    /// Saves `form` as `kitchn setup eu` does, over `global` as it is now.
    fn save_eu(form: &Form, global: &mut Config) {
        let chosen = form
            .result(&global.for_project("eu"))
            .map_or_else(|e| unreachable!("{e}"), |(c, _)| c);
        let home = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        crate::setup::save_choice(
            &kitchn_core::Home::new(home.path()),
            global,
            Some("eu"),
            chosen,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_project_value_equal_to_the_global_one_stays_its_own() {
        let mut global = Config::for_name("Dana");
        global.stations.cook.model = Some("luna".into());
        let mut eu = kitchn_core::ProjectConfig::default();
        eu.stations.cook.model = Some("luna".into());
        eu.skills = Some(vec!["drafting".into()]);
        global.projects.insert("eu".into(), eu);
        let mut f = project_form(&global);
        assert_eq!(f.own.cook.model.as_deref(), Some("luna"));
        while f.field() != Field::Station(Post::Inspector) {
            press(&mut f, KeyCode::Down);
        }
        typed(&mut f, "sol");
        save_eu(&f, &mut global);
        global.stations.cook.model = Some("other".into());
        let eu = global.for_project("eu");
        assert_eq!(
            (
                eu.station(Post::Cook).1.as_deref(),
                eu.station(Post::Inspector).1.as_deref()
            ),
            (Some("luna"), Some("sol"))
        );
        assert_eq!(eu.skills, ["drafting"], "skills survive a station edit");
    }

    #[test]
    fn a_stale_form_does_not_pin_an_inherited_value() {
        let mut global = Config::for_name("Dana");
        global.stations.cook.model = Some("luna".into());
        let mut f = project_form(&global);
        // Elsewhere, the global cook model changes while the form is open.
        global.stations.cook.model = Some("sol".into());
        while f.field() != Field::Station(Post::Inspector) {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Right);
        save_eu(&f, &mut global);
        let eu = global.projects.get("eu").map(|p| p.stations.clone());
        assert_eq!(
            eu.map(|s| (s.cook.model, s.inspector.agent)),
            Some((None, Some(Agent::Claude)))
        );
        assert_eq!(
            global.for_project("eu").station(Post::Cook).1.as_deref(),
            Some("sol")
        );
    }

    #[test]
    fn a_change_made_elsewhere_survives_an_unrelated_save() {
        let mut global = Config::for_name("Dana");
        global
            .projects
            .insert("eu".into(), kitchn_core::ProjectConfig::default());
        let mut f = project_form(&global);
        // Elsewhere, the project's cook model changes.
        if let Some(eu) = global.projects.get_mut("eu") {
            eu.stations.cook.model = Some("luna".into());
        }
        while f.field() != Field::Station(Post::Inspector) {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Right);
        save_eu(&f, &mut global);
        let eu = global.for_project("eu");
        assert_eq!(
            (
                eu.station(Post::Cook).1.as_deref(),
                eu.station(Post::Inspector).0
            ),
            (Some("luna"), Some(Agent::Claude))
        );
        // The global form: only the edited station field is applied.
        let mut g = at_station(Post::Gardener);
        typed(&mut g, "sol");
        let mut fresh = Config::for_name("Dana");
        fresh.stations.cook.model = Some("luna".into());
        fresh.min_free_gb = 99;
        let (c, _) = g.result(&fresh).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (
                c.stations.cook.model.as_deref(),
                c.stations.gardener.model.as_deref(),
                c.min_free_gb
            ),
            (Some("luna"), Some("sol"), 99)
        );
    }

    /// The form drawn on a `w` x `h` screen, as text.
    fn screen(f: &Form, w: u16, h: u16) -> String {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h))
            .unwrap_or_else(|e| unreachable!("{e}"));
        t.draw(|frame| f.draw(frame))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let buf = t.backend().buffer();
        buf.content()
            .chunks(usize::from(w))
            .map(|row| {
                row.iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_screen_shows_stations_and_marks_project_overrides() {
        let global = global_with_eu();
        let text = screen(&project_form(&global), 104, 28);
        assert!(text.contains("Stations"), "{text}");
        let row = |name: &str| {
            text.lines()
                .find(|l| l.contains(name))
                .unwrap_or_default()
                .to_owned()
        };
        assert!(
            row("Cook").contains("codex") && row("Cook").contains("luna"),
            "{text}"
        );
        assert!(row("Cook").contains("overrides global"), "{text}");
        assert!(
            row("Expediter").contains("claude") && !row("Expediter").contains("overrides"),
            "inherited from global, not an override: {text}"
        );
        let global_form = screen(&form(), 104, 28);
        assert!(!global_form.contains("overrides global"), "{global_form}");
        assert!(
            global_form
                .lines()
                .any(|l| l.contains("Inspector") && l.contains("other")),
            "{global_form}"
        );
    }

    #[test]
    fn a_short_screen_scrolls_to_the_focused_station() {
        let mut f = at_station(Post::Gardener);
        typed(&mut f, "zz-model");
        let text = screen(&f, 104, 14);
        assert!(text.contains("zz-model"), "{text}");
        assert!(!text.contains("Your name"), "scrolled past the top: {text}");
        let top = screen(&form(), 104, 14);
        assert!(top.contains("Your name"), "{top}");
    }

    #[test]
    fn saving_keeps_settings_the_form_does_not_show() {
        let mut base = Config::for_name("Dana");
        base.board_share = 70;
        base.projects
            .insert("eu".into(), kitchn_core::ProjectConfig::default());
        let f = Form::new(&base, &[], Path::new("/h"), false, &accounts(), None);
        let (c, _) = f.result(&base).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((c.board_share, c.projects.len()), (70, 1));
    }

    #[test]
    fn bad_values_are_refused_and_esc_cancels() {
        let mut f = form();
        for _ in 0..4 {
            press(&mut f, KeyCode::Backspace);
        }
        assert!(f.result(&Config::default()).is_err());
        typed(&mut f, "Lee");
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Down);
        typed(&mut f, " a");
        assert!(
            f.result(&Config::default())
                .is_err_and(|e| e.contains("spaces"))
        );
        assert_eq!(press(&mut f, KeyCode::Esc), Outcome::Cancel);
    }
}
