//! `kitchn setup` as a one-screen form: settings on the left, the tools
//! kitchn found on the right, Enter to save.

use std::cell::RefCell;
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
use crate::board::look;
use crate::model_picker::{Choice, PickState, Picked, Picker};
use crate::models::Catalog;
use crate::setup::Tool;

use crate::palette::ACCENT;

/// A field of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Owner,
    Prefix,
    GhUser,
    MinFree,
    Palette,
    /// A project's review guide: a skill's name or a file's path.
    ReviewGuide,
    /// A post's agent (←/→) and model (typed, or picked on the board).
    Station(Post),
}

/// Where the board's Setup view puts a station's model: after the margin,
/// the marker, the 18-column label and the 10-column agent.
const MODEL_COLUMN: usize = 2 + 1 + 1 + 18 + 10;

/// The Stations section's rows, one per post.
const STATIONS: [Field; 8] = [
    Field::Station(Post::SousChef),
    Field::Station(Post::Cook),
    Field::Station(Post::Inspector),
    Field::Station(Post::Expediter),
    Field::Station(Post::Commis),
    Field::Station(Post::Gardener),
    Field::Station(Post::Pass),
    Field::Station(Post::Quick),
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
    const GLOBAL: [Self; 13] = with_stations([
        Self::Owner,
        Self::GhUser,
        Self::Prefix,
        Self::MinFree,
        Self::Palette,
    ]);
    /// The global settings, inside the board.
    const GLOBAL_NO_PALETTE: [Self; 12] =
        with_stations([Self::Owner, Self::GhUser, Self::Prefix, Self::MinFree]);
    /// One project's overrides.
    const PROJECT: [Self; 11] = with_stations([Self::GhUser, Self::Prefix, Self::ReviewGuide]);
    /// One project's overrides when it is not on GitHub: no gh account.
    const PROJECT_NOT_GITHUB: [Self; 10] = with_stations([Self::Prefix, Self::ReviewGuide]);

    const fn label(self) -> &'static str {
        match self {
            Self::Owner => "Your name",
            Self::Prefix => "Branch prefix",
            Self::GhUser => "GitHub account",
            Self::MinFree => "Warn below (GB free)",
            Self::Palette => "Skill and palette",
            Self::ReviewGuide => "Review guide",
            Self::Station(p) => p.label(),
        }
    }

    const fn help(self) -> &'static str {
        match self {
            Self::Owner => "How briefs and the sous-chef address you: \"ask Dana\".",
            Self::Prefix => "New branches start with this, e.g. dana/fix-login.",
            Self::GhUser => "The gh login kitchn and its agents use (gh auth login adds one).",
            Self::MinFree => "Below this, kitchn warns you and cleans idle worktrees.",
            Self::Palette => {
                "Links kitchn's skill for Claude and Codex, and loads its palette from ~/.config/rex/init.lua (backed up; an older kitchn line is commented out)."
            }
            Self::ReviewGuide => {
                "A skill's name or a file's absolute path that this project's reviews follow. Empty: none."
            }
            Self::Station(p) => p.what(),
        }
    }

    const fn is_text(self) -> bool {
        matches!(
            self,
            Self::Owner | Self::Prefix | Self::MinFree | Self::ReviewGuide
        )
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
    review_guide: String,
}

impl Opened {
    /// What a form for `project` (or the global one) shows of `current`.
    fn of(current: &Config, accounts: &[GhAccount], project: Option<&str>) -> Self {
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
        let review_guide = project
            .and_then(|p| current.projects.get(p))
            .and_then(|p| p.review_guide.as_ref())
            .map(ToString::to_string)
            .unwrap_or_default();
        Self {
            owner: current.owner.clone(),
            prefix: current.branch_prefix.clone(),
            min_free: current.min_free_gb.to_string(),
            gh,
            own,
            review_guide,
        }
    }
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
    /// The project's review guide as typed; empty for none.
    review_guide: String,
    palette: Palette,
    /// What loading the palette changes in init.lua (`-`/`+` lines), shown
    /// under its row while it is set to load.
    palette_change: Vec<String>,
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
    /// How far the project's checkout is behind origin: `main is 78 behind
    /// origin`, and whether a fast-forward can run.
    checkout_note: Option<String>,
    /// Where a GitHub project's host was found, when its origin names an
    /// SSH alias: `github.com, from the SSH alias acmegh`.
    host_source: Option<String>,
    /// Inside the board: no palette field, Esc discards.
    embedded: bool,
    /// For a project's form, which of its settings it sets itself rather
    /// than takes from the global ones.
    sets: ProjectSets,
    /// Where the board's last draw put each field's row, for taps.
    rows: RefCell<Vec<(Rect, usize)>>,
    /// The models a station's picker offers; without it, models are typed.
    catalog: Option<Catalog>,
    /// The open model picker.
    picker: Option<Picker>,
    /// What the last key did that the status line should say.
    notice: Option<String>,
    /// Where the open picker's entries were last drawn, for clicks.
    pick_hits: RefCell<Vec<(Rect, usize)>>,
}

/// Which of a project's account and branch prefix the project sets itself.
#[derive(Debug, Clone, Copy, Default)]
struct ProjectSets {
    gh: bool,
    prefix: bool,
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
        let opened = Opened::of(current, accounts, project);
        let (gh, own, review_guide) = (opened.gh, opened.own.clone(), opened.review_guide.clone());
        Self {
            opened,
            fields: if project.is_some() {
                &Field::PROJECT
            } else {
                &Field::GLOBAL
            },
            accounts: accounts.to_vec(),
            gh,
            project: project.map(str::to_owned),
            host_note: None,
            checkout_note: None,
            host_source: None,
            embedded: false,
            sets: ProjectSets::default(),
            rows: RefCell::default(),
            catalog: None,
            picker: None,
            notice: None,
            pick_hits: RefCell::new(Vec::new()),
            owner: current.owner.clone(),
            prefix: current.branch_prefix.clone(),
            prefix_edited: Config::for_name(&current.owner).branch_prefix != current.branch_prefix,
            own,
            base: Stations::default(),
            min_free: current.min_free_gb.to_string(),
            review_guide,
            palette: if palette_already {
                Palette::Loaded
            } else {
                Palette::Load
            },
            palette_change: Vec::new(),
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

    /// For a project's form: how far its checkout is behind origin.
    #[must_use]
    pub fn checkout(mut self, note: Option<String>) -> Self {
        self.checkout_note = note;
        self
    }

    /// For a GitHub project's form: where its host was found (an SSH
    /// alias), said above its accounts.
    #[must_use]
    pub fn found_at(mut self, source: Option<String>) -> Self {
        self.host_source = source;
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

    /// For a project's form: which of its settings `global` holds for it,
    /// so each row says where its value comes from.
    #[must_use]
    pub fn against(mut self, global: &Config) -> Self {
        self.follow(global);
        self
    }

    /// Which of the project's settings `global` holds for it.
    fn follow(&mut self, global: &Config) {
        self.sets = self
            .project
            .as_ref()
            .and_then(|p| global.projects.get(p))
            .map_or_else(ProjectSets::default, |p| ProjectSets {
                gh: p.gh_user.is_some(),
                prefix: p.branch_prefix.is_some(),
            });
    }

    /// After a save: `global` is what is on disk now. Later saves compare
    /// against it, and each row's origin follows it.
    pub fn saved(&mut self, global: &Config) {
        let current = self
            .project
            .as_deref()
            .map_or_else(|| global.clone(), |p| global.for_project(p));
        self.opened = Opened::of(&current, &self.accounts, self.project.as_deref());
        self.follow(global);
    }

    /// The init.lua lines loading the palette would change, shown before
    /// the owner chooses.
    #[must_use]
    pub fn palette_change(mut self, lines: Vec<String>) -> Self {
        self.palette_change = lines;
        self
    }

    /// Stations pick their model from `catalog` (Enter opens the list)
    /// instead of typing it on the row.
    #[must_use]
    pub fn models(mut self, catalog: Catalog) -> Self {
        self.catalog = Some(catalog);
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
            Field::ReviewGuide => Some(&mut self.review_guide),
            Field::Station(_) if self.catalog.is_some() => None,
            Field::Station(p) => Some(self.own.get_mut(p).model.get_or_insert_with(String::new)),
            Field::Palette | Field::GhUser => None,
        }
    }

    fn toggle(&mut self, forward: bool) {
        match self.field() {
            Field::Station(p) => {
                let before = self.agent_of(p);
                let station = self.own.get_mut(p);
                // Unset (inherit), claude, codex, around.
                station.agent = match (station.agent, forward) {
                    (None, true) | (Some(Agent::Codex), false) => Some(Agent::Claude),
                    (Some(Agent::Claude), true) | (None, false) => Some(Agent::Codex),
                    (Some(Agent::Codex), true) | (Some(Agent::Claude), false) => None,
                };
                // A model is one agent's: a new agent starts on its default.
                if self.agent_of(p) != before {
                    self.reset_to_default(p);
                    self.notice = Some(self.reset_notice(p));
                }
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
            Field::Owner | Field::Prefix | Field::MinFree | Field::ReviewGuide => {}
        }
    }

    /// The agent `post` runs: its own, else the fallback, else kitchn's.
    fn agent_of(&self, post: Post) -> Option<Agent> {
        self.own
            .get(post)
            .agent
            .or(self.base.get(post).agent)
            .or(post.default_agent())
    }

    /// What the status line says once `post`'s agent changed.
    fn reset_notice(&self, post: Post) -> String {
        let agent = self.agent_of(post);
        format!(
            "{}: {}, model reset to kitchn's default ({})",
            post.label(),
            agent.map_or("its agent", Agent::as_str),
            crate::model_picker::kitchn_default_shown(post, agent)
        )
    }

    /// Sets `post` to kitchn's default model for its agent. A project that
    /// sets the station, or whose global station names a model, stores
    /// [`kitchn_core::KITCHN_DEFAULT`]: unset, it would take the global model.
    fn reset_to_default(&mut self, post: Post) {
        let explicit = self.project.is_some()
            && (self.own.get(post).agent.is_some() || self.base.get(post).model.is_some());
        self.own.get_mut(post).model = explicit.then(|| kitchn_core::KITCHN_DEFAULT.to_owned());
    }

    /// The model setting `post` has, as stored: its own, else the global
    /// one; `None` when neither is set (kitchn's default).
    fn setting_of(&self, post: Post) -> Option<&str> {
        self.own
            .get(post)
            .model
            .as_deref()
            .or(self.base.get(post).model.as_deref())
    }

    /// Opens the model picker on the focused station.
    fn open_picker(&mut self, post: Post) {
        if let Some(catalog) = &self.catalog {
            let current = self.setting_of(post);
            self.picker = Some(Picker::open(post, self.agent_of(post), catalog, current));
        }
    }

    /// A key while the picker is open.
    fn picker_key(&mut self, k: KeyEvent) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let post = picker.post();
        match picker.key(k) {
            Picked::Open => {}
            Picked::Closed => self.picker = None,
            Picked::Refused(e) => self.error = Some(e),
            Picked::Chose(Choice::Model(model)) => {
                self.picker = None;
                self.own.get_mut(post).model = Some(model);
            }
            Picked::Chose(Choice::AgentDefault) => {
                self.picker = None;
                self.own.get_mut(post).model = Some(kitchn_core::AGENT_DEFAULT.to_owned());
            }
            Picked::Chose(Choice::Kitchn) => {
                self.picker = None;
                self.reset_to_default(post);
            }
        }
    }

    /// The model picker's state, for the board's key bar.
    #[must_use]
    pub fn pick_state(&self) -> PickState {
        match (&self.picker, self.field(), &self.catalog) {
            (Some(p), _, _) => p.state(),
            (None, Field::Station(_), Some(_)) => PickState::Shut,
            (None, _, _) => PickState::None,
        }
    }

    /// What the status line should say after the last key, once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// A click at (`column`, `row`): selects the picker entry there, if
    /// any. True when it landed on one.
    pub fn click(&mut self, column: u16, row: u16) -> bool {
        let at = ratatui::layout::Position::new(column, row);
        let hit = self
            .pick_hits
            .borrow()
            .iter()
            .find(|(r, _)| r.contains(at))
            .map(|(_, i)| *i);
        match (hit, self.picker.as_mut()) {
            (Some(i), Some(p)) => {
                p.select(i);
                true
            }
            (Some(_) | None, _) => false,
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
            Field::Owner | Field::MinFree | Field::Palette | Field::GhUser | Field::ReviewGuide => {
            }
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
        let review_guide = match self.review_guide.trim() {
            "" => None,
            g => Some(g.parse::<kitchn_core::ReviewGuide>().map_err(|_| {
                "The review guide is a skill's name or a file's absolute path.".to_owned()
            })?),
        };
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
            let stored = c.projects.entry(p.clone()).or_default();
            stored.stations = own;
            if self.review_guide != was.review_guide {
                stored.review_guide = review_guide;
            }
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
        self.notice = None;
        if self.picker.is_some() {
            if !k.modifiers.contains(KeyModifiers::CONTROL) {
                self.picker_key(k);
                return Outcome::Continue;
            }
            // ⌃s saves and ⌃c leaves, with the picker shut.
            self.picker = None;
        }
        let last = self.fields.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                return Outcome::Cancel;
            }
            KeyCode::Char('s') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                return Outcome::Save;
            }
            KeyCode::Enter if self.pick_state() == PickState::Shut => {
                if let Field::Station(p) = self.field() {
                    self.open_picker(p);
                }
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
                Span::styled(format!(" {text} "), crate::palette::chosen())
            } else {
                Span::styled(format!(" {text} "), crate::palette::quiet())
            }
        };
        match f {
            Field::Owner => Line::from(self.owner.as_str()),
            Field::Prefix => Line::from(vec![
                Span::raw(self.prefix.as_str()),
                Span::styled("fix-login", crate::palette::quiet()),
            ]),
            Field::MinFree => Line::from(self.min_free.as_str()),
            Field::ReviewGuide if self.review_guide.is_empty() => {
                Line::from(Span::styled("none", crate::palette::quiet()))
            }
            Field::ReviewGuide => Line::from(self.review_guide.as_str()),
            Field::GhUser if self.accounts.is_empty() => Line::from(Span::styled(
                "gh is not logged in: gh auth login",
                Style::new().fg(crate::palette::BAD),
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
                    Span::styled("‹", crate::palette::quiet()),
                    chip(true, &label),
                    Span::styled("›", crate::palette::quiet()),
                ])
            }
            Field::Station(p) => self.station_value(p),
            Field::Palette if self.palette == Palette::Loaded => Line::from(Span::styled(
                "✓ already loaded",
                Style::new().fg(crate::palette::GOOD),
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
        let dim = crate::palette::quiet();
        let agent = match own.agent {
            Some(a) => Span::styled(format!(" {a} "), crate::palette::chosen()),
            None => Span::styled(
                format!(
                    " {} ",
                    base.agent
                        .or(post.default_agent())
                        .map_or(post.unset_agent(), Agent::as_str)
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

    /// The help line for the focused field, with its keys: `kitchn setup`
    /// has no key bar of its own.
    fn help(&self) -> String {
        let f = self.field();
        match f {
            Field::GhUser => format!("{} ←/→ to pick.", f.help()),
            Field::Palette => format!("{} Space to toggle.", f.help()),
            Field::Station(_) => format!(
                "{} ←/→ agent, type a model (--model). {}",
                f.help(),
                self.unset()
            ),
            Field::Owner | Field::Prefix | Field::MinFree | Field::ReviewGuide => {
                f.help().to_owned()
            }
        }
    }

    /// What a station left unset takes.
    fn unset(&self) -> &'static str {
        match (
            &self.project,
            self.field() == Field::Station(Post::Inspector),
        ) {
            (Some(_), _) => "Dim: the global setting.",
            (None, true) => "Unset: the agent that did not write it.",
            (None, false) => "Dim: kitchn's default.",
        }
    }

    /// What the focused field means, without its keys: the board's key bar
    /// lists those.
    fn meaning(&self) -> String {
        let f = self.field();
        if let Some(p) = &self.picker {
            return format!(
                "{}'s model. kitchn default: kitchn's pick; agent default: no --model.",
                p.post().label()
            );
        }
        match f {
            Field::Station(_) => format!("{} {}", f.help(), self.unset()),
            Field::Owner
            | Field::Prefix
            | Field::MinFree
            | Field::GhUser
            | Field::Palette
            | Field::ReviewGuide => f.help().to_owned(),
        }
    }

    /// What the focused field takes: typing, and ←/→ to choose.
    #[must_use]
    pub fn takes(&self) -> (bool, bool) {
        let f = self.field();
        let typed_model = matches!(f, Field::Station(_)) && self.catalog.is_none();
        (f.is_text() || typed_model, !f.is_text())
    }

    /// A tap at a cell of the board's Setup tab: focuses the field drawn
    /// there and changes nothing. True when a field was focused.
    pub fn tap(&mut self, column: u16, row: u16) -> bool {
        if self.picker.is_some() {
            return false;
        }
        let at = ratatui::layout::Position::new(column, row);
        let hit = self
            .rows
            .borrow()
            .iter()
            .find(|(r, _)| r.contains(at))
            .map(|(_, i)| *i);
        hit.is_some_and(|i| {
            self.focus = i;
            true
        })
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
                    crate::palette::quiet(),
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
            || {
                Line::from(Span::styled(
                    self.notice.as_deref().unwrap_or(keys),
                    crate::palette::quiet(),
                ))
            },
            |e| {
                Line::from(Span::styled(
                    e.as_str(),
                    Style::new().fg(crate::palette::BAD).bold(),
                ))
            },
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
            .border_style(crate::palette::quiet());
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
                    Span::styled("  Stations", crate::palette::quiet().bold()),
                    Span::styled("  agent · model", crate::palette::quiet()),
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
            if f == Field::Palette && self.palette == Palette::Load {
                lines.extend(self.palette_change.iter().map(|l| {
                    Line::from(Span::styled(format!("      {l}"), crate::palette::quiet()))
                }));
            }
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
                crate::palette::quiet().italic(),
            )))
            .wrap(ratatui::widgets::Wrap { trim: true }),
            help,
        );
    }

    /// Where the value of `f` comes from, for the right edge of its row.
    fn origin(&self, f: Field) -> String {
        let scope = self.project.clone().unwrap_or_else(|| "global".into());
        match f {
            Field::GhUser if self.project.is_some() && !self.sets.gh => "global".into(),
            Field::Prefix if self.project.is_some() && !self.sets.prefix => "global".into(),
            Field::Owner | Field::MinFree | Field::Palette => "global".into(),
            Field::GhUser | Field::Prefix | Field::ReviewGuide => scope,
            Field::Station(p) => {
                let (own, base) = (self.own.get(p), self.base.get(p));
                let based = base.agent.is_some() || base.model.is_some();
                if own.agent.is_some() || own.model.is_some() {
                    if self.project.is_some() && based {
                        let global = [base.agent.map(|a| a.to_string()), base.model.clone()]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" ");
                        format!("{scope} (global: {global})")
                    } else {
                        scope
                    }
                } else if based {
                    "global".into()
                } else {
                    format!(
                        "kitchn default ({})",
                        crate::model_picker::kitchn_default_shown(p, self.agent_of(p))
                    )
                }
            }
        }
    }

    /// The value of a field of the You section as the board shows it.
    fn plain_value(&self, f: Field, on: bool) -> Vec<Span<'static>> {
        let text = |t: &str| Span::raw(t.to_owned());
        let caret = || Span::styled("▏", Style::new().fg(look::ACCENT));
        match f {
            Field::Owner | Field::Prefix | Field::MinFree | Field::ReviewGuide => {
                let v = match f {
                    Field::Owner => &self.owner,
                    Field::Prefix => &self.prefix,
                    Field::ReviewGuide => &self.review_guide,
                    Field::GhUser | Field::MinFree | Field::Palette | Field::Station(_) => {
                        &self.min_free
                    }
                };
                if f == Field::ReviewGuide && v.is_empty() && !on {
                    return vec![Span::styled("none", crate::palette::quiet())];
                }
                let mut spans = vec![text(v)];
                if on {
                    spans.push(caret());
                }
                spans
            }
            Field::GhUser if self.accounts.is_empty() => vec![Span::styled(
                "gh is not logged in: gh auth login",
                Style::new().fg(look::BAD),
            )],
            Field::GhUser => {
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
                if on {
                    vec![
                        Span::styled("‹ ", look::quiet()),
                        Span::styled(label, Style::new().fg(look::ACCENT).bold()),
                        Span::styled(" ›", look::quiet()),
                    ]
                } else {
                    vec![Span::raw(label)]
                }
            }
            Field::Palette => vec![text(match self.palette {
                Palette::Load => "load it",
                Palette::Skip => "skip",
                Palette::Loaded => "already loaded",
            })],
            Field::Station(p) => {
                let (own, base) = (self.own.get(p), self.base.get(p));
                let agent = own
                    .agent
                    .or(base.agent)
                    .or(p.default_agent())
                    .map_or(p.unset_agent(), Agent::as_str);
                let agent = format!("{agent:<10}");
                let model = match self.setting_of(p) {
                    Some(kitchn_core::AGENT_DEFAULT) => match self
                        .agent_of(p)
                        .and_then(|a| self.catalog.as_ref()?.default_shown(a))
                    {
                        Some(d) => format!("— {d} (agent default)"),
                        None => "— agent default".into(),
                    },
                    Some(m) if m != kitchn_core::KITCHN_DEFAULT => m.to_owned(),
                    Some(_) | None => format!(
                        "— {}",
                        crate::model_picker::kitchn_default_shown(p, self.agent_of(p))
                    ),
                };
                let mut spans = vec![
                    if on {
                        Span::styled(agent, Style::new().fg(look::ACCENT).bold())
                    } else {
                        Span::raw(agent)
                    },
                    if own.model.is_some() {
                        Span::raw(model)
                    } else {
                        Span::styled(model, look::quiet())
                    },
                ];
                if on && self.catalog.is_none() {
                    spans.push(caret());
                }
                spans
            }
        }
    }

    /// The form as the board's Setup view: You and Stations as aligned
    /// rows with where each value comes from, the tools on one line, then
    /// gh's accounts (or the project's code host), the focused field's help
    /// and any error at the foot.
    pub fn draw_board(&self, frame: &mut Frame, area: Rect) {
        let room = usize::from(area.width.saturating_sub(2));
        let heading = |t: &str, tail: Vec<Span<'static>>| {
            let mut spans = vec![Span::styled(format!("  {t}"), Style::new().bold())];
            spans.extend(tail);
            Line::from(spans)
        };
        let width = self
            .fields
            .iter()
            .filter(|f| !matches!(f, Field::Station(_)))
            .map(|f| look::width(f.label()))
            .max()
            .unwrap_or(0)
            + 2;
        let mut lines = vec![heading("YOU", Vec::new())];
        let mut focus_line = 0;
        let mut field_lines = Vec::with_capacity(self.fields.len());
        let mut stations = false;
        // The picker's entries: the line each is on.
        let mut picks: Vec<(usize, usize)> = Vec::new();
        for (i, f) in self.fields.iter().copied().enumerate() {
            let on = i == self.focus;
            let station = matches!(f, Field::Station(_));
            if station && !stations {
                stations = true;
                lines.push(Line::default());
                lines.push(heading(
                    "STATIONS",
                    vec![Span::styled(
                        format!("{:>12}{:<10}model", "", "agent"),
                        look::quiet(),
                    )],
                ));
            }
            if on {
                focus_line = lines.len();
            }
            field_lines.push((lines.len(), i));
            let label = if station {
                format!("{:<18}", f.label())
            } else {
                format!("{:<width$}", f.label())
            };
            let mut left = vec![
                Span::raw("  "),
                look::marker(on),
                Span::raw(" "),
                if on {
                    Span::styled(label, Style::new().fg(look::ACCENT).bold())
                } else {
                    Span::raw(label)
                },
            ];
            left.extend(self.plain_value(f, on));
            let origin = Span::styled(self.origin(f), look::quiet());
            lines.push(look::spread(left, vec![origin], room));
            if let (true, Some(picker)) = (on, &self.picker) {
                // Under the row, lined up with the model column.
                for (line, item) in picker.lines(MODEL_COLUMN, room) {
                    if let Some(i) = item {
                        picks.push((lines.len(), i));
                    }
                    lines.push(line);
                }
                // Scroll to the selected entry, not the list's end.
                if let Some(&(line, _)) = picks.iter().find(|(_, i)| *i == picker.selected()) {
                    focus_line = line;
                }
            }
        }
        if self.fields.iter().any(|f| matches!(f, Field::Station(_))) {
            lines.push(Line::from(Span::styled(
                look::cut(
                    "    — a default, not set here; the inspector takes the agent that did not write it",
                    room,
                ),
                look::quiet(),
            )));
        }
        self.tool_lines(&mut lines, room);
        let [body, foot] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(area);
        // Too short for every row: scroll so the focused one shows.
        let skip = focus_line.saturating_sub(usize::from(body.height).saturating_sub(1));
        let drawn = |at: Vec<(usize, usize)>| {
            at.into_iter()
                .filter_map(|(line, i)| {
                    let y = u16::try_from(line.checked_sub(skip)?).ok()?;
                    (y < body.height).then(|| (Rect::new(body.x, body.y + y, body.width, 1), i))
                })
                .collect::<Vec<_>>()
        };
        *self.rows.borrow_mut() = drawn(field_lines);
        *self.pick_hits.borrow_mut() = drawn(picks);
        frame.render_widget(
            Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()),
            body,
        );
        self.draw_foot(frame, foot);
    }

    /// The board's Setup foot: the error, else what the focused field
    /// means, wrapped to its two rows (a phone is narrow) and cut only
    /// past them.
    fn draw_foot(&self, frame: &mut Frame, foot: Rect) {
        let (text, style) = self.error.as_ref().map_or_else(
            || (self.meaning(), look::quiet()),
            |e| (e.clone(), Style::new().fg(look::BAD).bold()),
        );
        let foot = foot.inner(ratatui::layout::Margin::new(2, 0));
        let room = usize::from(foot.width);
        let mut rows = look::wrapped(&text, room);
        if rows.len() > usize::from(foot.height)
            && let Some(last) = rows.get_mut(usize::from(foot.height).saturating_sub(1))
        {
            *last = look::cut(&format!("{last} …"), room);
        }
        frame.render_widget(
            Paragraph::new(
                rows.into_iter()
                    .map(|r| Line::from(Span::styled(r, style)))
                    .collect::<Vec<_>>(),
            ),
            foot,
        );
    }

    /// The board's Setup rows under the fields: the tools kitchn found, and
    /// the code host's accounts.
    fn tool_lines(&self, lines: &mut Vec<Line<'static>>, room: usize) {
        let heading = |t: &str, tail: Vec<Span<'static>>| {
            let mut spans = vec![Span::styled(format!("  {t}"), Style::new().bold())];
            spans.extend(tail);
            Line::from(spans)
        };
        lines.push(Line::default());
        let missing: Vec<&str> = self
            .tools
            .iter()
            .filter(|t| !t.found && t.needed)
            .map(|t| t.name)
            .collect();
        lines.push(heading(
            "TOOLS",
            vec![if missing.is_empty() {
                Span::styled("  all found", look::quiet())
            } else {
                Span::styled(
                    format!("  missing: {}", missing.join(", ")),
                    Style::new().fg(look::BAD).bold(),
                )
            }],
        ));
        let mut tools = vec![Span::raw("    ")];
        for (i, t) in self.tools.iter().enumerate() {
            if i > 0 {
                tools.push(Span::raw("  "));
            }
            let color = match (t.found, t.needed) {
                (true, _) => look::GOOD,
                (false, true) => look::BAD,
                (false, false) => Color::Reset,
            };
            tools.push(Span::styled(
                format!("{} ", t.mark()),
                Style::new().fg(color),
            ));
            tools.push(Span::raw(t.name));
        }
        lines.push(Line::from(tools));
        lines.push(Line::default());
        if let (Some(_), Some(note)) = (&self.project, &self.checkout_note) {
            lines.push(heading("CHECKOUT", Vec::new()));
            lines.push(Line::from(Span::styled(
                format!("    {}", look::cut(note, room.saturating_sub(4))),
                Style::new().fg(look::ASK),
            )));
            lines.push(Line::default());
        }
        if let (Some(_), Some(note)) = (&self.project, &self.host_note) {
            lines.push(heading("CODE HOST", Vec::new()));
            for row in look::wrapped(note, room.saturating_sub(4)) {
                lines.push(Line::from(format!("    {row}")));
            }
        } else {
            if let (Some(_), Some(source)) = (&self.project, &self.host_source) {
                lines.push(heading("CODE HOST", Vec::new()));
                lines.push(Line::from(format!(
                    "    {}",
                    look::cut(&format!("GitHub on {source}"), room.saturating_sub(4))
                )));
                lines.push(Line::default());
            }
            {
                lines.push(heading(
                    "GITHUB ACCOUNTS",
                    vec![Span::styled(
                        format!("  {}", self.accounts.len()),
                        look::quiet(),
                    )],
                ));
                if self.accounts.is_empty() {
                    lines.push(Line::from(Span::styled(
                        "    none: gh auth login",
                        Style::new().fg(look::BAD),
                    )));
                }
                for (i, a) in self.accounts.iter().enumerate() {
                    let chosen = self.gh == i + 1 || (self.gh == 0 && a.active);
                    let mut row = vec![
                        Span::styled(
                            if chosen { "    ● " } else { "    ○ " },
                            Style::new().fg(if a.ok() { look::GOOD } else { look::BAD }),
                        ),
                        Span::raw(a.login.clone()),
                    ];
                    if a.active {
                        row.push(Span::styled("  gh's active account", look::quiet()));
                    }
                    if !a.ok() {
                        row.push(Span::styled("  login broken", Style::new().fg(look::BAD)));
                    }
                    lines.push(Line::from(row));
                }
            }
        }
    }

    /// The logged-in accounts, the chosen one marked.
    fn draw_accounts(&self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" GitHub accounts (gh) ")
            .border_style(crate::palette::quiet());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let mut lines: Vec<Line> = self
            .accounts
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let chosen = self.gh == i + 1 || (self.gh == 0 && a.active);
                let (mark, color) = if a.ok() {
                    ("✓", crate::palette::GOOD)
                } else {
                    ("✗", crate::palette::BAD)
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
                    Span::styled(
                        if a.active { "  active" } else { "" },
                        crate::palette::quiet(),
                    ),
                ])
            })
            .collect();
        if lines.is_empty() {
            lines.push(Line::from(Span::styled(
                "none: gh auth login",
                Style::new().fg(crate::palette::BAD),
            )));
        }
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "add one: gh auth login",
            crate::palette::quiet(),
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
            .border_style(crate::palette::quiet());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let lines = vec![
            Line::from(note.to_owned()),
            Line::raw(""),
            Line::from(Span::styled(
                "found from the checkout's origin; no GitHub account is used",
                crate::palette::quiet(),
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
            .border_style(if ok {
                crate::palette::quiet()
            } else {
                Style::new().fg(crate::palette::BAD)
            });
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let lines: Vec<Line> = self
            .tools
            .iter()
            .flat_map(|t| {
                let color = match (t.found, t.needed) {
                    (true, _) => crate::palette::GOOD,
                    (false, true) => crate::palette::BAD,
                    (false, false) => crate::palette::TEXT,
                };
                let optional = if t.needed { "" } else { " · optional" };
                [
                    Line::from(vec![
                        Span::styled(format!("{} ", t.mark()), Style::new().fg(color).bold()),
                        Span::styled(t.name, Style::new().bold()),
                    ]),
                    Line::from(Span::styled(
                        format!("  {}{optional}", t.what),
                        crate::palette::quiet(),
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
        for _ in 0..5 {
            assert_eq!(press(&mut f, KeyCode::Enter), Outcome::Continue);
        }
        assert_eq!(f.field(), Field::Station(Post::Pass));
        assert_eq!(press(&mut f, KeyCode::Enter), Outcome::Continue);
        assert_eq!(f.field(), Field::Station(Post::Quick));
        assert_eq!(press(&mut f, KeyCode::Enter), Outcome::Save);
        let (c, palette) = f
            .result(&Config::default())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((c.min_free_gb, palette), (505, false));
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

    #[test]
    fn a_project_s_review_guide_is_typed_saved_and_cleared() {
        let mut global = global_with_eu();
        let mut f = project_form(&global);
        assert_eq!(f.origin(Field::ReviewGuide), "eu");
        while f.field() != Field::ReviewGuide {
            press(&mut f, KeyCode::Down);
        }
        typed(&mut f, "team-review");
        save_eu(&f, &mut global);
        let guide = |g: &Config| g.projects.get("eu").and_then(|p| p.review_guide.clone());
        assert_eq!(
            guide(&global),
            Some(kitchn_core::ReviewGuide::Skill("team-review".into()))
        );

        // Reopened, it shows; emptied, the project has none.
        let mut f = project_form(&global);
        assert_eq!(f.review_guide, "team-review");
        while f.field() != Field::ReviewGuide {
            press(&mut f, KeyCode::Down);
        }
        for _ in 0.."team-review".len() {
            press(&mut f, KeyCode::Backspace);
        }
        save_eu(&f, &mut global);
        assert_eq!(guide(&global), None);
    }

    #[test]
    fn a_review_guide_neither_a_skill_nor_a_path_is_refused() {
        let global = global_with_eu();
        let mut f = project_form(&global);
        while f.field() != Field::ReviewGuide {
            press(&mut f, KeyCode::Down);
        }
        typed(&mut f, "guides/review.md");
        let err = f
            .result(&global.for_project("eu"))
            .err()
            .unwrap_or_default();
        assert_eq!(
            err,
            "The review guide is a skill's name or a file's absolute path."
        );
    }

    #[test]
    fn the_global_form_has_no_review_guide() {
        let global = global_with_eu();
        let f = Form::new(&global, &[], Path::new("/h"), true, &[], None);
        assert!(!f.fields.contains(&Field::ReviewGuide));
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

    #[test]
    fn the_init_lua_change_shows_under_its_row_until_skipped() {
        let mut f = form().palette_change(vec![
            "- dofile(\"old.lua\")".into(),
            "+ dofile(\"new.lua\")".into(),
        ]);
        let shown = screen(&f, 104, 40);
        assert!(shown.contains("- dofile(\"old.lua\")"), "{shown}");
        assert!(shown.contains("+ dofile(\"new.lua\")"), "{shown}");
        while f.field() != Field::Palette {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Char(' '));
        assert!(
            !screen(&f, 104, 40).contains("old.lua"),
            "skipped: no preview"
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

    /// The form as the board's Setup view, `w` x `h`, as text.
    fn board_screen(f: &Form, w: u16, h: u16) -> Vec<String> {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h))
            .unwrap_or_else(|e| unreachable!("{e}"));
        t.draw(|frame| f.draw_board(frame, frame.area()))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    #[test]
    fn the_board_view_says_how_far_the_checkout_is_behind() {
        let global = global_with_eu();
        let note = "main is 78 behind origin: kitchn new offers a fast-forward on the board";
        let form = project_form(&global)
            .against(&global)
            .embedded()
            .checkout(Some(note.into()));
        let lines = board_screen(&form, 100, 60);
        let at = lines.iter().position(|l| l.contains("CHECKOUT"));
        assert!(at.is_some(), "{lines:#?}");
        assert!(lines.iter().any(|l| l.contains(note)), "{lines:#?}");
        // Without a note, no heading; nor on the global form.
        let plain = board_screen(&project_form(&global).against(&global).embedded(), 100, 60);
        assert!(!plain.iter().any(|l| l.contains("CHECKOUT")));
        let global_form = Form::new(&global, &[], Path::new("/h"), true, &accounts(), None)
            .embedded()
            .checkout(Some(note.into()));
        assert!(
            !board_screen(&global_form, 100, 60)
                .iter()
                .any(|l| l.contains("CHECKOUT"))
        );
    }

    #[test]
    fn the_board_view_says_where_each_value_comes_from() {
        let mut global = global_with_eu();
        if let Some(eu) = global.projects.get_mut("eu") {
            eu.branch_prefix = Some("eu/".into());
        }
        let form = project_form(&global).against(&global).embedded();
        let lines = board_screen(&form, 100, 30);
        let row = |name: &str| {
            lines.iter().find(|l| l.contains(name)).map_or_else(
                || unreachable!("{name} not in {lines:#?}"),
                |l| l.trim_end().to_owned(),
            )
        };
        assert!(row("GitHub account").ends_with("global"), "{lines:#?}");
        assert!(row("Branch prefix").contains("eu/"), "{lines:#?}");
        assert!(row("Branch prefix").ends_with(" eu"), "{lines:#?}");
        let cook = row("Cook ");
        assert!(cook.contains("codex") && cook.contains("luna"), "{cook}");
        assert!(cook.ends_with("eu (global: claude-opus-5-5)"), "{cook}");
        assert!(row("Expediter").ends_with("global"), "{lines:#?}");
        assert!(
            row("Gardener").ends_with("kitchn default (sonnet)"),
            "{lines:#?}"
        );
        assert!(
            row("Pass").ends_with("kitchn default (sonnet)"),
            "{lines:#?}"
        );
        assert!(row("TOOLS").contains("all found"), "{lines:#?}");
        assert!(row("GITHUB ACCOUNTS").contains('2'), "{lines:#?}");
        // A project not on GitHub names its host instead of gh's accounts.
        let hosted = project_form(&global)
            .hosted_on(Some("gitlab.com/o/eu".into()))
            .embedded();
        let lines = board_screen(&hosted, 100, 30);
        assert!(lines.iter().any(|l| l.contains("CODE HOST")), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("GITHUB ACCOUNTS")));
        // A GitHub project reached through an SSH alias says so, above its
        // accounts.
        let aliased = project_form(&global)
            .found_at(Some("github.com, from the SSH alias acmegh".into()))
            .embedded();
        let lines = board_screen(&aliased, 100, 40);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("GitHub on github.com, from the SSH alias acmegh")),
            "{lines:#?}"
        );
        assert!(lines.iter().any(|l| l.contains("GITHUB ACCOUNTS")));
        // A long reason wraps rather than being cut.
        let why = "specs · git only. git.example.org is not github.com, nor a GitLab glab is logged in to: if it is one, glab auth login --hostname git.example.org";
        let lost = project_form(&global).hosted_on(Some(why.into())).embedded();
        let text = board_screen(&lost, 100, 40).join(" ");
        assert!(text.contains("--hostname git.example.org"), "{text}");
    }

    #[test]
    fn the_board_view_marks_and_edits_the_focused_field() {
        let mut f = at_station(Post::Gardener);
        typed(&mut f, "zz-model");
        let lines = board_screen(&f, 100, 12);
        let gardener = lines
            .iter()
            .find(|l| l.contains("Gardener"))
            .unwrap_or_else(|| unreachable!("scrolled to the focus: {lines:#?}"));
        assert!(gardener.contains("▌ Gardener"), "{gardener}");
        assert!(gardener.contains("zz-model▏"), "{gardener}");
        f.set_error("The branch prefix can't hold spaces.".into());
        let lines = board_screen(&f, 100, 12);
        assert!(
            lines.iter().any(|l| l.contains("can't hold spaces")),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_second_save_compares_against_the_first() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = kitchn_core::Home::new(tmp.path());
        let mut global = global_with_eu();
        let inherited = global.branch_prefix.clone();
        let mut form = project_form(&global).against(&global).embedded();
        let save = |form: &Form, global: &mut Config| {
            let (chosen, _) = form
                .result(&global.for_project("eu"))
                .unwrap_or_else(|e| unreachable!("{e}"));
            crate::setup::save_choice(&home, global, Some("eu"), chosen)
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        // GitHub account, then the prefix.
        press(&mut form, KeyCode::Down);
        typed(&mut form, "x");
        save(&form, &mut global);
        form.saved(&global);
        let eu = |g: &Config| g.projects.get("eu").and_then(|p| p.branch_prefix.clone());
        assert_eq!(eu(&global), Some(format!("{inherited}x")));
        assert_eq!(form.origin(Field::Prefix), "eu");
        // Back to the global value: the override goes.
        press(&mut form, KeyCode::Backspace);
        save(&form, &mut global);
        form.saved(&global);
        let read = Config::read(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(eu(&read), None);
        assert_eq!(read.for_project("eu").branch_prefix, inherited);
        assert_eq!(form.origin(Field::Prefix), "global");
        // Nothing changed since: a third save keeps it so.
        save(&form, &mut global);
        assert_eq!(eu(&global), None);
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

    /// A catalog over the fixture cache: Codex's default known, Claude's not.
    fn catalog() -> Catalog {
        Catalog {
            codex: crate::models::parse_codex_cache(crate::models::FIXTURE),
            claude: crate::models::claude_aliases(|_| None),
            codex_default: Some("nova-3".into()),
            claude_default: None,
        }
    }

    /// The board's global form, focused on `post`'s row.
    fn board_at(post: Post) -> Form {
        let mut f = form().models(catalog()).embedded();
        while f.field() != Field::Station(post) {
            press(&mut f, KeyCode::Down);
        }
        f
    }

    #[test]
    fn enter_opens_the_picker_and_a_pick_is_saved_globally() {
        let mut f = board_at(Post::Expediter);
        typed(&mut f, "zz");
        assert_eq!(f.own.expediter.model, None, "the row takes no typing");
        assert_eq!(f.pick_state(), PickState::Shut);
        assert_eq!(press(&mut f, KeyCode::Enter), Outcome::Continue);
        assert_eq!(f.pick_state(), PickState::List);
        for _ in 0..3 {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Enter);
        assert_eq!(f.pick_state(), PickState::Shut, "Enter confirms and closes");
        let (c, _) = f
            .result(&Config::for_name("Dana"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c.stations.expediter.model.as_deref(), Some("nova-3-mini"));
        assert_eq!(f.origin(Field::Station(Post::Expediter)), "global");
        // The agent default is stored as such.
        press(&mut f, KeyCode::Enter);
        press(&mut f, KeyCode::Up);
        press(&mut f, KeyCode::Up);
        press(&mut f, KeyCode::Enter);
        let (c, _) = f
            .result(&Config::for_name("Dana"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            c.stations.expediter.model.as_deref(),
            Some(kitchn_core::AGENT_DEFAULT)
        );
        // Back to kitchn's default: unset again.
        press(&mut f, KeyCode::Enter);
        press(&mut f, KeyCode::Up);
        press(&mut f, KeyCode::Enter);
        let (c, _) = f
            .result(&Config::for_name("Dana"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c.stations.expediter.model, None);
        assert_eq!(
            f.origin(Field::Station(Post::Expediter)),
            "kitchn default (gpt-6-sol)"
        );
    }

    #[test]
    fn esc_closes_the_picker_without_discarding_the_form() {
        let mut f = board_at(Post::Cook);
        press(&mut f, KeyCode::Right);
        press(&mut f, KeyCode::Enter);
        assert_eq!(press(&mut f, KeyCode::Esc), Outcome::Continue);
        assert_eq!(f.pick_state(), PickState::Shut);
        assert_eq!(f.own.cook.agent, Some(Agent::Claude), "the edit stays");
        assert_eq!(press(&mut f, KeyCode::Esc), Outcome::Cancel);
    }

    #[test]
    fn a_refused_typed_model_keeps_the_picker_open_with_why() {
        let mut f = board_at(Post::Gardener);
        press(&mut f, KeyCode::Enter);
        for _ in 0..9 {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Enter);
        typed(&mut f, "a b");
        press(&mut f, KeyCode::Enter);
        assert_eq!(f.pick_state(), PickState::Typing);
        assert!(f.error.as_deref().is_some_and(|e| e.contains("no spaces")));
        for _ in 0..2 {
            press(&mut f, KeyCode::Backspace);
        }
        typed(&mut f, "-x");
        press(&mut f, KeyCode::Enter);
        assert_eq!(f.own.gardener.model.as_deref(), Some("a-x"));
    }

    #[test]
    fn switching_the_agent_resets_the_model_and_says_so() {
        let mut f = board_at(Post::Cook);
        press(&mut f, KeyCode::Enter);
        for _ in 0..3 {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Enter);
        assert_eq!(f.own.cook.model.as_deref(), Some("opus"));
        // Unset is claude already: setting claude keeps the model.
        press(&mut f, KeyCode::Right);
        assert_eq!(f.take_notice(), None);
        assert_eq!(
            (f.own.cook.agent, f.own.cook.model.as_deref()),
            (Some(Agent::Claude), Some("opus"))
        );
        press(&mut f, KeyCode::Right);
        assert_eq!(f.own.cook.model, None);
        assert_eq!(
            f.take_notice().as_deref(),
            Some("Cook: codex, model reset to kitchn's default (gpt-6-sol)")
        );
        assert_eq!(f.take_notice(), None, "said once");
        let lines = board_screen(&f, 120, 36);
        let cook = lines
            .iter()
            .find(|l| l.contains("Cook "))
            .cloned()
            .unwrap_or_default();
        assert!(cook.contains("— gpt-6-sol"), "{cook}");
    }

    #[test]
    fn a_project_agent_switch_stores_the_default_explicitly() {
        let mut global = global_with_eu();
        let mut f = project_form(&global).models(catalog()).embedded();
        while f.field() != Field::Station(Post::Cook) {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Left);
        assert_eq!(
            f.own.cook.model.as_deref(),
            Some(kitchn_core::KITCHN_DEFAULT)
        );
        assert_eq!(
            f.take_notice().as_deref(),
            Some("Cook: claude, model reset to kitchn's default (opus)")
        );
        let cook = board_screen(&f, 120, 36)
            .into_iter()
            .find(|l| l.contains("Cook "))
            .unwrap_or_default();
        assert!(
            cook.contains("claude    — opus"),
            "not the global model: {cook}"
        );
        assert!(
            cook.trim_end().ends_with("eu (global: claude-opus-5-5)"),
            "{cook}"
        );
        save_eu(&f, &mut global);
        let eu = global.for_project("eu");
        assert_eq!(
            eu.worker(Post::Cook, None, None, Agent::Claude),
            (Agent::Claude, Some("opus".into())),
            "the global claude-opus-5-5 is not taken"
        );
    }

    #[test]
    fn kitchn_default_and_agent_default_are_stored_apart_for_an_unknown_agent() {
        // A global inspector model, the inspector's agent left to the
        // subject: a project picks each default in turn.
        let mut global = Config::for_name("Dana");
        global.stations.inspector.model = Some("vega-2".into());
        let mut f = project_form(&global).models(catalog()).embedded();
        while f.field() != Field::Station(Post::Inspector) {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Enter);
        for _ in 0..9 {
            press(&mut f, KeyCode::Up);
        }
        press(&mut f, KeyCode::Enter);
        assert_eq!(
            f.own.inspector.model.as_deref(),
            Some(kitchn_core::KITCHN_DEFAULT),
            "kitchn default, not the agent's"
        );
        save_eu(&f, &mut global);
        let eu = global.for_project("eu");
        for (agent, want) in [(Agent::Claude, "opus"), (Agent::Codex, "gpt-6-sol")] {
            assert_eq!(
                eu.worker(Post::Inspector, None, None, agent).1.as_deref(),
                Some(want),
                "the inspector's kitchn default once its agent is known"
            );
        }
        let mut f = project_form(&global).models(catalog()).embedded();
        while f.field() != Field::Station(Post::Inspector) {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Enter);
        for _ in 0..9 {
            press(&mut f, KeyCode::Up);
        }
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Enter);
        assert_eq!(
            f.own.inspector.model.as_deref(),
            Some(kitchn_core::AGENT_DEFAULT)
        );
        save_eu(&f, &mut global);
        assert_eq!(
            global
                .for_project("eu")
                .worker(Post::Inspector, None, None, Agent::Codex)
                .1,
            None,
            "the agent default passes no model"
        );
    }

    #[test]
    fn a_project_picks_agent_default_over_a_global_model() {
        // The demo's reproducer: global cook claude sonnet, the project's codex.
        let mut global = Config::for_name("Dana");
        global.stations.cook.agent = Some(Agent::Claude);
        global.stations.cook.model = Some("sonnet".into());
        let mut eu = kitchn_core::ProjectConfig::default();
        eu.stations.cook.agent = Some(Agent::Codex);
        eu.stations.cook.model = Some("gpt-6-sol".into());
        global.projects.insert("eu".into(), eu);
        let mut f = project_form(&global).models(catalog()).embedded();
        while f.field() != Field::Station(Post::Cook) {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Enter);
        for _ in 0..9 {
            press(&mut f, KeyCode::Up);
        }
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Enter);
        save_eu(&f, &mut global);
        assert_eq!(
            global
                .projects
                .get("eu")
                .and_then(|p| p.stations.cook.model.clone()),
            Some(kitchn_core::AGENT_DEFAULT.to_owned())
        );
        assert_eq!(
            global.for_project("eu").station(Post::Cook),
            (Some(Agent::Codex), None)
        );
        // A project station that sets nothing and has no global model to
        // shadow stays unset.
        let mut f = project_form(&global).models(catalog()).embedded();
        while f.field() != Field::Station(Post::Gardener) {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Enter);
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Enter);
        press(&mut f, KeyCode::Enter);
        press(&mut f, KeyCode::Up);
        press(&mut f, KeyCode::Up);
        press(&mut f, KeyCode::Enter);
        assert_eq!(f.own.gardener.model, None);
    }

    #[test]
    fn a_long_list_keeps_the_selection_in_view() {
        let models: Vec<crate::models::Model> = (0..30)
            .map(|i| crate::models::Model {
                id: format!("m-{i:02}"),
                detail: None,
            })
            .collect();
        let mut c = catalog();
        c.codex = Ok(models);
        let mut f = form().models(c).embedded();
        while f.field() != Field::Station(Post::Expediter) {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Enter);
        let selected = |f: &Form| {
            board_screen(f, 90, 30)
                .into_iter()
                .find(|l| l.contains('▸'))
                .unwrap_or_default()
        };
        assert!(
            selected(&f).contains("kitchn default"),
            "{:#?}",
            board_screen(&f, 90, 30)
        );
        press(&mut f, KeyCode::Down);
        for i in 0..31 {
            press(&mut f, KeyCode::Down);
            let want = if i < 30 {
                format!("m-{i:02}")
            } else {
                "type a model".into()
            };
            assert!(
                selected(&f).contains(&want),
                "{want}: {:#?}",
                board_screen(&f, 90, 30)
            );
        }
        for _ in 0..32 {
            press(&mut f, KeyCode::Up);
        }
        assert!(
            selected(&f).contains("kitchn default"),
            "{:#?}",
            board_screen(&f, 90, 30)
        );
    }

    #[test]
    fn the_default_shows_the_full_claude_id_when_known() {
        let mut c = catalog();
        c.claude = crate::models::claude_aliases(|k| {
            (k == "ANTHROPIC_DEFAULT_OPUS_MODEL").then(|| "claude-opus-5-5".to_owned())
        });
        c.claude_default = Some("opus".into());
        let mut f = form().models(c).embedded();
        while f.field() != Field::Station(Post::Gardener) {
            press(&mut f, KeyCode::Down);
        }
        f.own.gardener.model = Some(kitchn_core::AGENT_DEFAULT.into());
        let lines = board_screen(&f, 120, 36);
        let row = lines
            .iter()
            .find(|l| l.contains("Gardener"))
            .cloned()
            .unwrap_or_default();
        assert!(row.contains("— claude-opus-5-5 (agent default)"), "{row}");
        press(&mut f, KeyCode::Enter);
        let lines = board_screen(&f, 120, 36);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("▸ agent default  claude-opus-5-5")),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_project_pick_is_saved_as_its_override() {
        let mut global = global_with_eu();
        let mut f = project_form(&global)
            .against(&global)
            .models(catalog())
            .embedded();
        while f.field() != Field::Station(Post::Commis) {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Right);
        press(&mut f, KeyCode::Right);
        press(&mut f, KeyCode::Enter);
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Enter);
        save_eu(&f, &mut global);
        let eu = global.projects.get("eu").map(|p| p.stations.commis.clone());
        assert_eq!(
            eu.map(|s| (s.agent, s.model)),
            Some((Some(Agent::Codex), Some("nova-3".into())))
        );
        assert_eq!(
            global.stations.commis.model, None,
            "the global one stays unset"
        );
        f.saved(&global);
        assert_eq!(f.origin(Field::Station(Post::Commis)), "eu");
    }

    #[test]
    fn a_click_on_the_open_picker_selects_and_enter_confirms() {
        let mut f = board_at(Post::Expediter);
        press(&mut f, KeyCode::Enter);
        let lines = board_screen(&f, 120, 36);
        let row = lines
            .iter()
            .position(|l| l.contains("vega-2"))
            .unwrap_or_else(|| unreachable!("{lines:#?}"));
        let row = u16::try_from(row).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!f.click(0, 0), "outside the list");
        assert!(f.click(40, row));
        assert_eq!(f.pick_state(), PickState::List, "a click only selects");
        press(&mut f, KeyCode::Enter);
        assert_eq!(f.own.expediter.model.as_deref(), Some("vega-2"));
        assert!(!f.click(40, row), "closed: nothing to click");
    }

    #[test]
    fn without_a_catalog_the_model_is_typed_on_the_row() {
        let mut f = at_station(Post::Gardener);
        assert_eq!(f.pick_state(), PickState::None);
        typed(&mut f, "zz");
        assert_eq!(f.own.gardener.model.as_deref(), Some("zz"));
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
