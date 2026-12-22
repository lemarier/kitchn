//! The board's Memory tab: one project's context (and its draft, as a diff
//! against the accepted one), its memory files with their entries, and the
//! facts workers proposed. Enter accepts a proposal or the context draft,
//! `d` deletes an entry or rejects a proposal or the draft (after a `y`), `e`
//! opens a file in `$EDITOR`.
//!
//! The files are small and local, so they are read on the UI thread.

use std::path::Path;

use kitchn_core::{
    AcceptedContext, Config, ContextDraft, ContextDraftKey, ContextRun, DiffLine, Home, Memory,
    MemoryFile, MemoryFileState, Proposal, line_diff, unix_from_utc,
};
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::board::look;
use crate::board_keys::{Confirming, MemorySel};

/// One line of the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// The project context's heading: where the accepted one was made from
    /// (none yet: `None`), and how many commits old it is when stale.
    Context {
        from: Option<String>,
        stale: Option<u64>,
    },
    /// The draft waiting for a decision.
    ContextDraft(Box<ContextDraft>),
    /// One screen line of the draft's diff against the accepted context:
    /// the diff line it belongs to (for its colour) and its text, wrapped to
    /// the tab's width. Review only: ↑↓ scroll through them.
    Diff { line: DiffLine, text: String },
    /// A memory file: its size, and whether it is over the cap.
    File {
        file: MemoryFile,
        bytes: u64,
        over: bool,
    },
    /// One bullet of a file.
    Entry { file: MemoryFile, line: String },
    /// The proposals' heading, with how many there are.
    Proposals(usize),
    /// A proposed fact.
    Proposal(Box<Proposal>),
}

impl Row {
    /// What the selection on this row is, if it can be selected.
    const fn sel(&self) -> Option<MemorySel> {
        match self {
            Self::File { .. } => Some(MemorySel::File),
            Self::Entry { .. } => Some(MemorySel::Entry),
            Self::Proposal(_) => Some(MemorySel::Proposal),
            Self::ContextDraft(_) => Some(MemorySel::ContextDraft),
            // Each diff line is a stop, so ↑↓ scrolls the diff by line.
            Self::Diff { .. } => Some(MemorySel::Diff),
            Self::Proposals(_) | Self::Context { .. } => None,
        }
    }

    /// The file this row belongs to (a proposal's target).
    fn file(&self) -> Option<MemoryFile> {
        match self {
            Self::File { file, .. } | Self::Entry { file, .. } => Some(*file),
            Self::Proposal(p) => Some(p.role),
            Self::Proposals(_)
            | Self::Context { .. }
            | Self::ContextDraft(_)
            | Self::Diff { .. } => None,
        }
    }
}

/// The tab's rows: each file then its entries, then the proposals.
#[must_use]
pub fn rows(files: &[MemoryFileState], proposals: &[Proposal], cap: u64) -> Vec<Row> {
    let mut out = Vec::new();
    for f in files {
        out.push(Row::File {
            file: f.file,
            bytes: f.bytes,
            over: f.bytes > cap,
        });
        out.extend(f.entries.iter().map(|line| Row::Entry {
            file: f.file,
            line: line.clone(),
        }));
    }
    out.push(Row::Proposals(proposals.len()));
    out.extend(
        proposals
            .iter()
            .cloned()
            .map(|p| Row::Proposal(Box::new(p))),
    );
    out
}

/// The context's rows: its heading, then a draft and its diff, one row per
/// screen line at `width`. None when there is neither an accepted context
/// nor a draft. `now` in seconds.
#[must_use]
pub fn context_rows(
    accepted: Option<&AcceptedContext>,
    draft: Option<&ContextDraft>,
    run: &ContextRun,
    cfg: &Config,
    (now, width): (u64, usize),
) -> Vec<Row> {
    if accepted.is_none() && draft.is_none() {
        return Vec::new();
    }
    let from = accepted.map(|c| {
        format!(
            "{} at {}, accepted by {}",
            c.draft.branch,
            c.draft.commit.get(..12).unwrap_or(&c.draft.commit),
            c.accepted_by
        )
    });
    let stale = accepted.and_then(|c| {
        run.behind.filter(|b| {
            crate::context::stale(
                *b,
                &c.draft.made_at,
                now,
                cfg.context_refresh_commits,
                cfg.context_refresh_days,
            )
        })
    });
    let mut out = vec![Row::Context { from, stale }];
    if let Some(d) = draft {
        out.push(Row::ContextDraft(Box::new(d.clone())));
        let old = accepted.map(|c| c.draft.text.as_str()).unwrap_or_default();
        for line in line_diff(old, &d.text) {
            out.extend(
                wrap(&format!("    {line}"), width, "      ")
                    .into_iter()
                    .map(|text| Row::Diff {
                        line: line.clone(),
                        text,
                    }),
            );
        }
    }
    out
}

/// What a key on the tab asks of the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Nothing more.
    None,
    /// Leave the board.
    Quit,
    /// Open this file in `$EDITOR` (through [`MemoryTab::edit`]), then come back.
    Edit(MemoryFile),
    /// Say this in the foot.
    Say(String),
}

/// The Memory tab of one project's board.
#[derive(Debug, Default)]
pub struct MemoryTab {
    memory: Option<Memory>,
    rows: Vec<Row>,
    /// The selected row's index in `rows`.
    selected: usize,
    /// A delete or reject waiting for `y`, with the row it was asked on.
    confirm: Option<(Confirming, Row)>,
    /// Why the memory could not be read.
    error: Option<String>,
    /// Why this board may only look: it runs in a worker's tab, another
    /// project's sous-chef's, or its caller is unknown.
    read_only: Option<String>,
    /// Who its decisions are recorded as: `owner` or `sous-chef`.
    approver: &'static str,
    /// The project, to reread its settings (the cap) on refresh.
    project: Option<String>,
    /// The width the tab was last drawn at, for the diff's screen lines.
    drawn_width: std::cell::Cell<usize>,
    /// The width the rows were split at.
    rows_width: usize,
    /// A reason being typed to reject the context draft shown.
    reason: Option<(String, Box<ContextDraft>)>,
    /// What the context rows were built from, to split them again at a
    /// new width without reading anything new.
    shown: Option<ShownContext>,
    /// How many of `rows` are the context's.
    context_len: usize,
    /// The draft the last draw showed, by its key: Enter and d act on a
    /// draft row only when it is this one.
    drawn_draft: std::cell::RefCell<Option<ContextDraftKey>>,
    /// Where the last draw put each selectable row, for taps.
    hits: std::cell::RefCell<Vec<(Rect, usize)>>,
}

/// The context as last read.
#[derive(Debug)]
struct ShownContext {
    accepted: Option<AcceptedContext>,
    draft: Option<ContextDraft>,
    run: ContextRun,
    cfg: Config,
    now: u64,
}

/// Said when a key lands on a draft the screen has not shown yet.
const NOT_DRAWN: &str =
    "this draft is not the one on screen yet: look at it, then press the key again";

impl ShownContext {
    fn rows(&self, width: usize) -> Vec<Row> {
        context_rows(
            self.accepted.as_ref(),
            self.draft.as_ref(),
            &self.run,
            &self.cfg,
            (self.now, width),
        )
    }
}

/// The width the diff is split at before the tab is first drawn.
const DEFAULT_WIDTH: usize = 100;

/// Who may decide on `project`'s board for `caller`, and as whom: the owner
/// anywhere; a sous-chef only for its own project; nobody else.
fn authority(
    caller: anyhow::Result<crate::memory::Caller>,
    project: Option<&str>,
) -> Result<&'static str, String> {
    use crate::memory::Caller;
    match caller {
        Ok(Caller::Owner) => Ok("owner"),
        Ok(Caller::SousChef { project: own }) if Some(own.as_str()) == project => Ok("sous-chef"),
        Ok(Caller::SousChef { project: own }) => Err(format!(
            "read only: the {own} sous-chef decides only for {own}"
        )),
        Ok(Caller::Worker(m)) => Err(format!(
            "read only: {} is a worker; the sous-chef or the owner decides",
            m.id
        )),
        Err(e) => Err(format!("read only: {e:#}")),
    }
}

impl MemoryTab {
    /// The tab for `project` (none on the all-projects board).
    #[must_use]
    pub fn new(project: Option<&str>) -> Self {
        let mut tab = Self {
            project: project.map(str::to_owned),
            ..Self::default()
        };
        let home = Home::from_env();
        let caller = match &home {
            Ok(h) => crate::memory::Caller::of(h, std::env::var("KR_TASK").ok().as_deref()),
            Err(e) => Err(anyhow::anyhow!("{e}")),
        };
        match authority(caller, project) {
            Ok(who) => tab.approver = who,
            Err(why) => tab.read_only = Some(why),
        }
        let opened = project.map(|p| {
            home.map_err(anyhow::Error::from)
                .and_then(|home| crate::memory::open(&home, p))
        });
        match opened {
            Some(Ok(m)) => tab.memory = Some(m),
            Some(Err(e)) => tab.error = Some(format!("{e:#}")),
            None => {}
        }
        tab.reload();
        tab
    }

    /// A tab over `memory`, read now.
    pub fn over(memory: Memory) -> Self {
        let mut tab = Self {
            memory: Some(memory),
            approver: "owner",
            ..Self::default()
        };
        tab.reload();
        tab
    }

    /// Reads the settings (the cap may have changed), the files and the
    /// proposals again, keeping the selection in range.
    pub fn reload(&mut self) {
        if let Some(p) = &self.project {
            match Home::from_env()
                .map_err(anyhow::Error::from)
                .and_then(|h| crate::memory::open(&h, p))
            {
                Ok(m) => self.memory = Some(m),
                Err(e) => self.error = Some(format!("{e:#}")),
            }
        }
        let Some(m) = &self.memory else { return };
        let cfg = Home::from_env()
            .ok()
            .and_then(|h| Config::load(&h).ok())
            .unwrap_or_default();
        let now = unix_from_utc(&crate::util::now_utc()).unwrap_or(0);
        let width = match self.drawn_width.get() {
            0 => DEFAULT_WIDTH,
            w => w,
        };
        self.rows_width = width;
        let read = m.files().and_then(|f| {
            let shown = ShownContext {
                accepted: m.context()?,
                draft: m.context_draft()?,
                run: m.context_run()?,
                cfg,
                now,
            };
            Ok((shown, f, m.proposals()?))
        });
        match read {
            Ok((shown, files, proposals)) => {
                self.rows = shown.rows(width);
                self.context_len = self.rows.len();
                self.rows.extend(rows(&files, &proposals, m.cap()));
                self.shown = Some(shown);
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        self.clamp();
    }

    fn clamp(&mut self) {
        let last = self.rows.len().saturating_sub(1);
        self.selected = self.selected.min(last);
        if self.current().is_none() {
            self.step(false);
        }
    }

    /// Pending proposals and context draft, for the tab's label.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| matches!(r, Row::Proposal(_) | Row::ContextDraft(_)))
            .count()
    }

    /// Whether a file is over its cap, for the tab's label.
    #[must_use]
    pub fn over_cap(&self) -> bool {
        self.rows
            .iter()
            .any(|r| matches!(r, Row::File { over: true, .. }))
    }

    fn current(&self) -> Option<&Row> {
        self.rows.get(self.selected).filter(|r| r.sel().is_some())
    }

    /// Moves to the next (or previous) selectable row, if there is one.
    fn step(&mut self, up: bool) {
        let found = if up {
            (0..self.selected)
                .rev()
                .find(|i| self.rows.get(*i).is_some_and(|r| r.sel().is_some()))
        } else {
            (self.selected.saturating_add(1)..self.rows.len())
                .find(|i| self.rows.get(*i).is_some_and(|r| r.sel().is_some()))
        };
        if let Some(i) = found {
            self.selected = i;
        }
    }

    /// Where the owner is, for the key bar.
    #[must_use]
    pub fn mode(&self) -> crate::board_keys::Mode {
        crate::board_keys::Mode::Memory {
            project: self.memory.is_some() && self.read_only.is_none(),
            rows: self.rows.iter().filter(|r| r.sel().is_some()).count(),
            selected: self.current().and_then(Row::sel),
            confirming: if self.reason.is_some() {
                Some(Confirming::Reason)
            } else {
                self.confirm.as_ref().map(|(c, _)| *c)
            },
        }
    }

    /// A key on the tab.
    pub fn key(&mut self, code: KeyCode) -> Action {
        if self.reason.is_some() {
            return self.reason_key(code);
        }
        self.rewrap();
        if let Some((confirm, row)) = self.confirm.take() {
            return match (confirm, code) {
                (Confirming::Accept, KeyCode::Enter)
                | (Confirming::Delete | Confirming::Reject, KeyCode::Char('y')) => {
                    self.confirmed(confirm, row)
                }
                (Confirming::Accept, _) => Action::Say("not kept yet".into()),
                (Confirming::Delete | Confirming::Reject | Confirming::Reason, _) => {
                    Action::Say("kept".into())
                }
            };
        }
        let Some(memory) = self.memory.clone() else {
            return match code {
                KeyCode::Char('q') | KeyCode::Esc => Action::Quit,
                _ => Action::Say(
                    "open a project's board for its memory: kitchn board <project>".into(),
                ),
            };
        };
        if let (Some(why), KeyCode::Enter | KeyCode::Char('d' | 'e')) = (&self.read_only, code) {
            return Action::Say(why.clone());
        }
        match code {
            KeyCode::Char('q') | KeyCode::Esc => Action::Quit,
            KeyCode::Down | KeyCode::Char('j') => {
                self.step(false);
                Action::None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.step(true);
                Action::None
            }
            KeyCode::Char('r') => {
                self.reload();
                Action::None
            }
            KeyCode::Enter => match self.current() {
                // Cut on screen: shown whole first; Enter there keeps it.
                Some(row @ Row::Proposal(p)) if proposal_clipped(p, self.drawn_width.get()) => {
                    self.confirm = Some((Confirming::Accept, row.clone()));
                    Action::Say("the whole proposal: ⏎ keeps it, any other key goes back".into())
                }
                Some(Row::Proposal(p)) => {
                    let p = p.clone();
                    self.accept(&memory, &p)
                }
                Some(Row::ContextDraft(d)) if !self.was_drawn(d.as_ref()) => {
                    Action::Say(NOT_DRAWN.into())
                }
                Some(Row::ContextDraft(d)) => {
                    let d = d.clone();
                    self.accept_draft(&memory, &d)
                }
                Some(
                    Row::File { .. }
                    | Row::Entry { .. }
                    | Row::Proposals(_)
                    | Row::Context { .. }
                    | Row::Diff { .. },
                )
                | None => Action::None,
            },
            KeyCode::Char('d') => match self.current().cloned() {
                Some(row @ Row::Entry { .. }) => {
                    self.confirm = Some((Confirming::Delete, row));
                    Action::Say("delete this entry? y deletes, any other key keeps it".into())
                }
                Some(row @ Row::Proposal(_)) => {
                    self.confirm = Some((Confirming::Reject, row));
                    Action::Say("reject this proposal? y rejects, any other key keeps it".into())
                }
                Some(Row::ContextDraft(d)) if !self.was_drawn(d.as_ref()) => {
                    Action::Say(NOT_DRAWN.into())
                }
                Some(Row::ContextDraft(d)) => {
                    let d = d.clone();
                    self.reason = Some((String::new(), d));
                    Action::Say(
                        "why reject this draft? type the reason; ⏎ rejects, esc keeps it".into(),
                    )
                }
                Some(
                    Row::File { .. } | Row::Proposals(_) | Row::Context { .. } | Row::Diff { .. },
                )
                | None => Action::None,
            },
            KeyCode::Char('e') => Action::Edit(
                self.current()
                    .and_then(Row::file)
                    .unwrap_or(MemoryFile::All),
            ),
            _ => Action::None,
        }
    }

    /// Keeps proposal `p`, by its id, and reads the tab again.
    fn accept(&mut self, memory: &Memory, p: &Proposal) -> Action {
        let said = match memory.accept(&p.id, None, self.approver, &crate::util::now_utc()) {
            Ok(_) => format!("kept in {}: {}", p.role.file_name(), p.text.as_str()),
            Err(e) => format!("not kept: {e}"),
        };
        self.reload();
        Action::Say(said)
    }

    /// Splits the diff again when the tab was drawn at another width
    /// since, from what was read: only `r` or a refresh reads anew.
    fn rewrap(&mut self) {
        let drawn = self.drawn_width.get();
        if drawn == 0 || drawn == self.rows_width {
            return;
        }
        self.rows_width = drawn;
        let Some(shown) = &self.shown else { return };
        // The selection follows what it is, not where it was: the rows
        // above it may now take more or fewer lines.
        let was = self.current().cloned();
        let context = shown.rows(drawn);
        let rest = self.rows.split_off(self.context_len.min(self.rows.len()));
        self.context_len = context.len();
        self.rows = context;
        self.rows.extend(rest);
        if let Some(at) = was.and_then(|w| self.rows.iter().position(|r| *r == w)) {
            self.selected = at;
        }
        self.clamp();
    }

    /// Accepts the draft on screen, by its key: a changed one is refused.
    fn accept_draft(&mut self, memory: &Memory, d: &ContextDraft) -> Action {
        let said = match memory.accept_context(&d.key(), self.approver, &crate::util::now_utc()) {
            Ok(c) => format!(
                "context from {} at {} accepted: every brief carries it now",
                c.draft.branch,
                c.draft.commit.get(..12).unwrap_or(&c.draft.commit)
            ),
            Err(e) => format!("not accepted: {e}"),
        };
        self.reload();
        Action::Say(said)
    }

    /// Notes the draft this draw shows.
    fn note_drawn(&self) {
        self.drawn_draft
            .replace(self.rows.iter().find_map(|r| match r {
                Row::ContextDraft(d) => Some(d.key()),
                Row::File { .. }
                | Row::Entry { .. }
                | Row::Proposals(_)
                | Row::Proposal(_)
                | Row::Context { .. }
                | Row::Diff { .. } => None,
            }));
    }

    /// Whether `draft` is the one the last draw showed.
    fn was_drawn(&self, draft: &ContextDraft) -> bool {
        self.drawn_draft.borrow().as_ref() == Some(&draft.key())
    }

    /// A key while a rejection reason is typed: characters add to it,
    /// ⏎ rejects the draft that was shown (by its key) with it, esc keeps
    /// the draft.
    fn reason_key(&mut self, code: KeyCode) -> Action {
        let Some((mut text, draft)) = self.reason.take() else {
            return Action::None;
        };
        match code {
            KeyCode::Esc => Action::Say("kept".into()),
            KeyCode::Enter if text.trim().is_empty() => {
                self.reason = Some((text, draft));
                Action::Say("a reason is needed: the next draft learns from it".into())
            }
            KeyCode::Enter => {
                let said = match &self.memory {
                    Some(m) => match m.reject_context(&draft.key(), self.approver, &text) {
                        Ok(_) => format!("rejected the context draft from {}", draft.task),
                        Err(e) => format!("not rejected: {e}"),
                    },
                    None => "no project memory here".into(),
                };
                self.reload();
                Action::Say(said)
            }
            KeyCode::Backspace => {
                text.pop();
                self.reason = Some((text, draft));
                Action::None
            }
            KeyCode::Char(c) => {
                text.push(c);
                self.reason = Some((text, draft));
                Action::None
            }
            _ => {
                self.reason = Some((text, draft));
                Action::None
            }
        }
    }

    /// Drops a reason being typed (the board left the tab).
    pub fn cancel(&mut self) {
        self.reason = None;
        self.confirm = None;
    }

    /// Does the delete or reject `confirm` was asked for, on the row it was
    /// asked on (not whatever a refresh has put under the cursor since).
    fn confirmed(&mut self, confirm: Confirming, row: Row) -> Action {
        let Some(memory) = self.memory.clone() else {
            return Action::None;
        };
        let said = match (confirm, row) {
            (Confirming::Delete, Row::Entry { file, line }) => match memory.delete(file, &line) {
                Ok(()) => format!("deleted from {}", file.file_name()),
                Err(e) => format!("not deleted: {e}"),
            },
            (Confirming::Reject, Row::Proposal(p)) => match memory.reject(&p.id) {
                Ok(_) => format!("rejected {}", p.id),
                Err(e) => format!("not rejected: {e}"),
            },
            (Confirming::Accept, Row::Proposal(p)) => return self.accept(&memory, &p),
            // Only the draft that was on screen, by its key: a newer one is
            // not rejected unseen.
            (
                Confirming::Delete | Confirming::Reject | Confirming::Reason | Confirming::Accept,
                _,
            ) => "the selection changed: nothing done".into(),
        };
        self.reload();
        Action::Say(said)
    }

    /// Edits `file` through a copy: `run` opens the copy in an editor; the
    /// file is replaced only if nobody changed it meanwhile (an accepted
    /// proposal is never lost to an older buffer). Says how it went.
    pub fn edit(
        &mut self,
        file: MemoryFile,
        run: impl FnOnce(&Path) -> Result<(), String>,
    ) -> String {
        let Some(memory) = self.memory.clone() else {
            return "no project memory here".into();
        };
        let said = edit_copy(&memory, file, run);
        self.reload();
        said
    }

    /// Draws the tab in `area`.
    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        let title = Line::from(vec![
            Span::from("PROJECT MEMORY").bold(),
            Span::styled(
                look::cut(
                    "  notes from earlier work, put into every brief",
                    usize::from(area.width).saturating_sub(14),
                ),
                look::quiet(),
            ),
        ]);
        let Some(memory) = &self.memory else {
            let text = self.error.clone().unwrap_or_else(|| {
                "Memory belongs to a project: open its board (kitchn board <project>).".into()
            });
            frame.render_widget(
                Paragraph::new(vec![title, Line::default(), Line::from(text).dim()])
                    .wrap(Wrap { trim: true }),
                area,
            );
            return;
        };
        let mut lines: Vec<Line> = Vec::with_capacity(self.rows.len() + 4);
        lines.push(title);
        lines.push(Line::default());
        if let Some(e) = &self.error {
            lines.push(Line::from(e.clone()).fg(look::BAD));
        }
        self.note_drawn();
        // Past the marker: the diff is split into screen lines this wide.
        let width = usize::from(area.width.saturating_sub(2)).max(8);
        self.drawn_width.set(width);
        let mut selected_end = 0;
        let mut row_lines = Vec::with_capacity(self.rows.len());
        for (i, row) in self.rows.iter().enumerate() {
            if row.sel().is_some() {
                row_lines.push((lines.len(), i));
            }
            let on = i == self.selected;
            let mut line = row_line(row, memory.cap(), width);
            let selected = on && row.sel().is_some();
            if selected && !matches!(row, Row::Diff { .. }) {
                line = line.fg(look::ACCENT).bold();
            }
            line.spans.insert(0, look::marker(selected));
            lines.push(line);
            if let (true, Some((Confirming::Accept, Row::Proposal(p)))) = (on, &self.confirm) {
                let (_, rest) = proposal_text(p);
                for piece in wrap(&rest, width.saturating_sub(4), "") {
                    lines.push(Line::from(format!("    {piece}")).fg(look::ASK));
                }
                lines.push(Line::from("    ⏎ keeps it · any other key goes back").dim());
            }
            if on {
                selected_end = lines.len();
            }
        }
        if let Some((text, _)) = &self.reason {
            lines.push(
                Line::from(format!("  reason: {text}▏"))
                    .fg(look::ASK)
                    .bold(),
            );
            selected_end = lines.len();
        }
        // Keep the selection (or the reason being typed) on screen.
        let room = usize::from(area.height);
        let skip = selected_end.saturating_sub(room);
        *self.hits.borrow_mut() = row_lines
            .into_iter()
            .filter_map(|(line, i)| {
                let y = u16::try_from(line.checked_sub(skip)?).ok()?;
                (y < area.height).then(|| (Rect::new(area.x, area.y + y, area.width, 1), i))
            })
            .collect();
        frame.render_widget(
            Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()),
            area,
        );
    }

    /// A tap at a cell: selects the row drawn there, and does nothing
    /// more. Nothing is selected while a delete, a reject or its reason
    /// waits. True when a row was selected.
    pub fn tap(&mut self, column: u16, row: u16) -> bool {
        if self.confirm.is_some() || self.reason.is_some() {
            return false;
        }
        let at = ratatui::layout::Position::new(column, row);
        let hit = self
            .hits
            .borrow()
            .iter()
            .find(|(r, _)| r.contains(at))
            .map(|(_, i)| *i);
        hit.is_some_and(|i| {
            self.selected = i;
            true
        })
    }
}

/// A proposal's row: its id, then where it goes and what it says.
fn proposal_text(p: &Proposal) -> (String, String) {
    (
        format!("  {} ", p.id),
        format!("{} → {}: {}", p.task, p.role.file_name(), p.text.as_str()),
    )
}

/// Whether a proposal's row at `width` columns cuts its text.
fn proposal_clipped(p: &Proposal, width: usize) -> bool {
    let (id, rest) = proposal_text(p);
    look::width(&id) + look::width(&rest) > width
}

/// One row of the tab as a line at most `width` columns wide; `cap` is a
/// memory file's size limit.
fn row_line(row: &Row, cap: u64, width: usize) -> Line<'static> {
    match row {
        Row::File { file, bytes, over } => {
            let mut spans = vec![
                Span::from(file.file_name()).bold(),
                Span::from(format!("  {bytes} / {cap} bytes")).dim(),
            ];
            if *over {
                spans.push(Span::from("  over the cap: prune it").fg(look::BAD).bold());
            }
            Line::from(spans)
        }
        Row::Entry { line, .. } => Line::from(look::cut(&format!("  {line}"), width)),
        Row::Proposals(n) => look::heading("TO REVIEW", *n, look::ASK, width),
        Row::Context { from, stale } => {
            let mut spans = vec![Span::from("Context").bold()];
            spans.push(
                Span::from(match from {
                    Some(f) => format!("  {f}"),
                    None => "  none accepted yet".to_owned(),
                })
                .dim(),
            );
            if let Some(n) = stale {
                spans.push(Span::from(format!("  context: {n} commits old")).fg(look::ASK));
            }
            Line::from(spans)
        }
        Row::ContextDraft(d) => Line::from(vec![
            Span::from("  draft ").fg(look::ASK).bold(),
            Span::from(format!(
                "from {} ({} at {}, {} / {} bytes)",
                d.task,
                d.branch,
                d.commit.get(..12).unwrap_or(&d.commit),
                d.text.len(),
                cap
            )),
        ]),
        Row::Diff { line, text } => match line {
            DiffLine::Same(_) => Line::from(text.clone()).dim(),
            DiffLine::Removed(_) => Line::from(text.clone()).fg(crate::palette::BAD),
            DiffLine::Added(_) => Line::from(text.clone()).fg(crate::palette::GOOD),
        },
        Row::Proposal(p) => {
            let (id, rest) = proposal_text(p);
            let room = width.saturating_sub(look::width(&id));
            Line::from(vec![
                Span::from(id).dim(),
                Span::from(look::cut(&rest, room)),
            ])
        }
    }
}

/// `text` cut into pieces of at most `width` terminal cells, the pieces
/// after the first starting with `indent`. A wide character never
/// straddles a cut.
fn wrap(text: &str, width: usize, indent: &str) -> Vec<String> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let width = width.max(1);
    let room = width.saturating_sub(indent.width()).max(1);
    let mut out = vec![String::new()];
    let mut used = 0;
    let mut limit = width;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > limit && used > 0 {
            out.push(indent.to_owned());
            used = 0;
            limit = room;
        }
        if let Some(last) = out.last_mut() {
            last.push(c);
        }
        used += w;
    }
    out
}

/// A fresh copy of `file` holding `text`, for one edit: created exclusively
/// (`.edit-<n>-all.md`), private, so no other edit, board or retry ever
/// writes over a copy kept after a conflict.
fn recovery_copy(
    memory: &Memory,
    file: MemoryFile,
    text: &str,
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    // The folder exists and is private once read through a lock.
    memory.prepare().map_err(std::io::Error::other)?;
    for n in 1..=999_u32 {
        let path = memory.dir().join(format!(".edit-{n}-{}", file.file_name()));
        match kitchn_core::private::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut f) => {
                f.write_all(text.as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(
        "999 kept edit copies: clear some from the memory folder",
    ))
}

/// [`MemoryTab::edit`]'s work.
fn edit_copy(
    memory: &Memory,
    file: MemoryFile,
    run: impl FnOnce(&Path) -> Result<(), String>,
) -> String {
    let original = match memory.read(file) {
        Ok(t) => t,
        Err(e) => return format!("not opened: {e}"),
    };
    let copy = match recovery_copy(memory, file, &original) {
        Ok(c) => c,
        Err(e) => return format!("not opened: {e}"),
    };
    if let Err(e) = run(&copy) {
        return format!("{e}; your copy is at {}", copy.display());
    }
    let edited = match std::fs::read_to_string(&copy) {
        Ok(t) => t,
        Err(e) => return format!("could not read your copy {}: {e}", copy.display()),
    };
    let outcome = if edited == original {
        Ok(None)
    } else {
        memory
            .replace_if_unchanged(file, &original, &edited)
            .map(Some)
    };
    match outcome {
        Ok(None) => {
            let _ = std::fs::remove_file(&copy);
            format!("{} unchanged", file.file_name())
        }
        Ok(Some(true)) => {
            let _ = std::fs::remove_file(&copy);
            format!(
                "saved {} (edited through {})",
                file.file_name(),
                copy.display()
            )
        }
        Ok(Some(false)) => format!(
            "{} changed while you edited; nothing replaced. Your version is at {}",
            file.file_name(),
            copy.display()
        ),
        Err(e) => format!("not saved: {e}; your version is at {}", copy.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board_keys::Mode;

    const NOW: &str = "2026-12-18T10:15:00Z";

    fn tab(cap: u64) -> (tempfile::TempDir, MemoryTab) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let m = Memory::new(&Home::new(tmp.path()), "kitchen", cap)
            .unwrap_or_else(|e| unreachable!("{e}"));
        m.append(MemoryFile::All, "- 2026-12-18 (owner): run just check")
            .unwrap_or_else(|e| unreachable!("{e}"));
        m.propose(
            "kitchen-i7",
            "cook",
            MemoryFile::Cook,
            &kitchn_core::Fact::new("tests need KR_HOME").unwrap_or_else(|e| unreachable!("{e}")),
            NOW,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, MemoryTab::over(m))
    }

    fn select(t: &mut MemoryTab, sel: MemorySel) {
        t.selected = 0;
        while t.current().and_then(Row::sel) != Some(sel) {
            let before = t.selected;
            t.step(false);
            assert_ne!(before, t.selected, "no {sel:?} row");
        }
    }

    fn mem(t: &MemoryTab) -> Memory {
        t.memory.clone().unwrap_or_else(|| unreachable!("open"))
    }

    #[test]
    fn rows_list_every_file_its_entries_then_the_proposals() {
        let (_tmp, t) = tab(4096);
        let kinds: Vec<String> = t
            .rows
            .iter()
            .map(|r| match r {
                Row::File { file, over, .. } => format!("{file}{}", if *over { "!" } else { "" }),
                Row::Entry { line, .. } => line.clone(),
                Row::Proposals(n) => format!("proposals {n}"),
                Row::Proposal(p) => p.text.as_str().to_owned(),
                Row::Context { .. } | Row::ContextDraft(_) | Row::Diff { .. } => "context".into(),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "all",
                "- 2026-12-18 (owner): run just check",
                "cook",
                "inspector",
                "expediter",
                "commis",
                "gardener",
                "sous",
                "proposals 1",
                "tests need KR_HOME"
            ]
        );
        assert_eq!((t.pending(), t.over_cap()), (1, false));
    }

    /// The pending context draft's name.
    fn pending_key(m: &Memory) -> kitchn_core::ContextDraftKey {
        m.context_draft()
            .ok()
            .flatten()
            .map_or_else(|| unreachable!("a draft"), |d| d.key())
    }

    /// `text`, then enough filler lines to be kept as a draft.
    fn padded(text: &str) -> String {
        let filler: Vec<String> = (0..24)
            .map(|n| format!("filler line {n:02} {}", "z".repeat(30)))
            .collect();
        format!("{text}\n{}", filler.join("\n"))
    }

    /// A context draft from `task` with `text` (padded), made from `commit`.
    fn draft_context(m: &Memory, task: &str, commit: &str, text: &str) {
        m.start_context_run(&kitchn_core::ContextRunStart {
            task,
            commit,
            branch: "main",
            root: "/src/kitchen".into(),
            now: NOW,
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        m.draft_context(task, &padded(text), NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    /// The text of the selected diff row.
    fn diff_text(t: &MemoryTab) -> Option<String> {
        match t.current() {
            Some(Row::Diff { text, .. }) => Some(text.clone()),
            _ => None,
        }
    }

    #[test]
    fn the_context_draft_shows_as_a_diff_and_enter_accepts_it() {
        let (_tmp, t) = tab(4096);
        let m = mem(&t);
        draft_context(&m, "kitchen-context-1", "c1", "# Kitchen\nold");
        let first = pending_key(&m);
        m.accept_context(&first, "owner", NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        draft_context(&m, "kitchen-context-2", "c2", "# Kitchen\nnew");
        let mut t = MemoryTab::over(m);
        assert_eq!(t.pending(), 2, "the proposal and the draft");
        let head: Vec<&Row> = t.rows.iter().take(5).collect();
        assert!(
            matches!(head.first(), Some(Row::Context { from: Some(f), stale: None }) if f == "main at c1, accepted by owner"),
            "{head:?}"
        );
        assert!(matches!(head.get(1), Some(Row::ContextDraft(d)) if d.commit == "c2"));
        let diff = |line: DiffLine, text: &str| Row::Diff {
            line,
            text: text.into(),
        };
        assert_eq!(
            head.get(2..),
            Some(
                &[
                    &diff(DiffLine::Same("# Kitchen".into()), "      # Kitchen"),
                    &diff(DiffLine::Removed("old".into()), "    - old"),
                    &diff(DiffLine::Added("new".into()), "    + new"),
                ][..]
            )
        );
        let _ = screen(&t, 100, 40);
        select(&mut t, MemorySel::ContextDraft);
        let Action::Say(said) = t.key(KeyCode::Enter) else {
            unreachable!("it says")
        };
        assert!(
            said.starts_with("context from main at c2 accepted"),
            "{said}"
        );
        let m = mem(&t);
        assert_eq!(
            m.context()
                .ok()
                .flatten()
                .map(|c| (c.draft.text, c.accepted_by)),
            Some((padded("# Kitchen\nnew"), "owner".to_owned()))
        );
        assert_eq!(t.pending(), 1);
    }

    #[test]
    fn a_draft_replaced_after_it_was_shown_is_neither_accepted_nor_rejected() {
        let (_tmp, t) = tab(4096);
        let m = mem(&t);
        draft_context(&m, "kitchen-context-1", "c1", "shown");
        let mut t = MemoryTab::over(m.clone());
        let _ = screen(&t, 100, 40);
        // Another decider replaces it before Enter is handled.
        let shown = pending_key(&m);
        m.reject_context(&shown, "sous-chef", "redo")
            .unwrap_or_else(|e| unreachable!("{e}"));
        draft_context(&m, "kitchen-context-2", "c2", "unseen");
        select(&mut t, MemorySel::ContextDraft);
        let Action::Say(said) = t.key(KeyCode::Enter) else {
            unreachable!("it says")
        };
        assert!(
            said.starts_with("not accepted: ")
                && said.contains("the pending context draft is kitchen-context-2@"),
            "{said}"
        );
        assert_eq!(m.context().ok().flatten(), None);
        // The reloaded tab shows the new one; rejecting the old row does nothing.
        let mut stale = MemoryTab::over(m.clone());
        let _ = screen(&stale, 100, 40);
        m.reject_context(&pending_key(&m), "owner", "again")
            .unwrap_or_else(|e| unreachable!("{e}"));
        draft_context(&m, "kitchen-context-3", "c3", "newest");
        select(&mut stale, MemorySel::ContextDraft);
        stale.key(KeyCode::Char('d'));
        stale.key(KeyCode::Char('x'));
        let Action::Say(said) = stale.key(KeyCode::Enter) else {
            unreachable!("it says")
        };
        assert!(said.starts_with("not rejected: "), "{said}");
        assert!(
            m.context_draft()
                .ok()
                .flatten()
                .is_some_and(|d| d.text == padded("newest"))
        );
    }

    #[test]
    fn a_resize_never_puts_an_unseen_draft_under_enter() {
        let (_tmp, t) = tab(4096);
        let m = mem(&t);
        draft_context(&m, "kitchen-context-1", "c1", "shown");
        let mut t = MemoryTab::over(m.clone());
        // Drawn at a new width, then replaced by another decider.
        let _ = screen(&t, 30, 8);
        m.reject_context(&pending_key(&m), "sous-chef", "redo")
            .unwrap_or_else(|e| unreachable!("{e}"));
        draft_context(&m, "kitchen-context-2", "c2", "unseen");
        select(&mut t, MemorySel::ContextDraft);
        // The next key rewraps what was shown; Enter names the shown draft.
        let Action::Say(said) = t.key(KeyCode::Enter) else {
            unreachable!("it says")
        };
        assert!(said.starts_with("not accepted: "), "{said}");
        assert_eq!(m.context().ok().flatten(), None);

        // An explicit refresh reads the new draft; it is not acted on
        // until it was drawn.
        t.key(KeyCode::Char('r'));
        select(&mut t, MemorySel::ContextDraft);
        assert_eq!(t.key(KeyCode::Enter), Action::Say(NOT_DRAWN.into()));
        assert_eq!(m.context().ok().flatten(), None);
        let _ = screen(&t, 30, 8);
        let Action::Say(said) = t.key(KeyCode::Enter) else {
            unreachable!("it says")
        };
        assert!(
            said.starts_with("context from main at c2 accepted"),
            "{said}"
        );
    }

    /// Proposes `text` for the cook's file, as task `task`.
    fn propose(m: &Memory, task: &str, text: &str) {
        m.propose(
            task,
            "cook",
            MemoryFile::Cook,
            &kitchn_core::Fact::new(text).unwrap_or_else(|e| unreachable!("{e}")),
            NOW,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
    }

    /// The texts of the proposals still listed.
    fn pending_texts(t: &MemoryTab) -> Vec<String> {
        t.rows
            .iter()
            .filter_map(|r| match r {
                Row::Proposal(p) => Some(p.text.as_str().to_owned()),
                Row::File { .. }
                | Row::Entry { .. }
                | Row::Proposals(_)
                | Row::Context { .. }
                | Row::ContextDraft(_)
                | Row::Diff { .. } => None,
            })
            .collect()
    }

    #[test]
    fn a_resize_keeps_the_selected_proposal_by_what_it_is() {
        let (_tmp, t) = tab(4096);
        let m = mem(&t);
        propose(&m, "kitchen-i8", "ci runs on main");
        draft_context(&m, "kitchen-context-1", "c1", "shown");
        let mut t = MemoryTab::over(m.clone());
        let _ = screen(&t, 120, 80);
        select(&mut t, MemorySel::Proposal);
        t.step(false);
        let chosen = match t.current() {
            Some(Row::Proposal(p)) => p.text.as_str().to_owned(),
            other => unreachable!("{other:?}"),
        };
        let other = if chosen == "ci runs on main" {
            "tests need KR_HOME"
        } else {
            "ci runs on main"
        };
        // Narrower: the diff above takes more rows; the index moves.
        let before = t.selected;
        let _ = screen(&t, 40, 80);
        // Cut at this width: Enter shows it whole (the same proposal), then
        // keeps it.
        let _ = t.key(KeyCode::Enter);
        assert_ne!(t.selected, before, "the rows above did grow");
        let shown = screen(&t, 40, 80).replace(['\n', ' '], "");
        assert!(shown.contains(&chosen.replace(' ', "")), "{shown}");
        let Action::Say(said) = t.key(KeyCode::Enter) else {
            unreachable!("it says")
        };
        assert!(said.contains(&chosen), "{said}");
        assert_eq!(pending_texts(&t), [other]);
    }

    #[test]
    fn a_proposal_cut_on_screen_is_shown_whole_before_it_is_kept() {
        let (_tmp, t) = tab(4096);
        let m = mem(&t);
        let long = "the api tests need GATEWAY_FAKE_CLOCK=1 set before they start";
        propose(&m, "kitchen-i8", long);
        let mut t = MemoryTab::over(m);
        let _ = screen(&t, 60, 40);
        select(&mut t, MemorySel::Proposal);
        if !matches!(t.current(), Some(Row::Proposal(p)) if p.text.as_str() == long) {
            t.step(false);
        }
        let narrow = screen(&t, 60, 40);
        assert!(
            !narrow.contains("CLOCK=1 set before they start"),
            "{narrow}"
        );
        // Enter shows it whole and keeps nothing yet.
        let Action::Say(said) = t.key(KeyCode::Enter) else {
            unreachable!("it says")
        };
        assert!(said.starts_with("the whole proposal"), "{said}");
        assert_eq!(pending_texts(&t).len(), 2);
        let whole = screen(&t, 60, 40);
        assert!(
            whole
                .replace(['\n', ' '], "")
                .contains("GATEWAY_FAKE_CLOCK=1setbeforetheystart"),
            "{whole}"
        );
        assert!(matches!(
            t.mode(),
            Mode::Memory {
                confirming: Some(Confirming::Accept),
                ..
            }
        ));
        // Another key goes back; Enter on the whole one keeps it.
        assert_eq!(
            t.key(KeyCode::Char('x')),
            Action::Say("not kept yet".into())
        );
        assert_eq!(pending_texts(&t).len(), 2);
        let _ = t.key(KeyCode::Enter);
        let Action::Say(said) = t.key(KeyCode::Enter) else {
            unreachable!("it says")
        };
        assert!(said.contains("CLOCK=1 set before they start"), "{said}");
        assert_eq!(pending_texts(&t), ["tests need KR_HOME"]);
        // A row that fits is kept at once.
        select(&mut t, MemorySel::Proposal);
        let _ = screen(&t, 160, 40);
        let Action::Say(said) = t.key(KeyCode::Enter) else {
            unreachable!("it says")
        };
        assert!(said.starts_with("kept in"), "{said}");
    }

    /// What `t` draws on a `w` by `h` screen.
    fn screen(t: &MemoryTab, w: u16, h: u16) -> String {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h))
            .unwrap_or_else(|e| unreachable!("{e}"));
        term.draw(|f| t.draw(f, f.area()))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    #[test]
    fn a_long_diff_scrolls_by_screen_line_at_the_drawn_width() {
        let (_tmp, t) = tab(4096);
        let m = mem(&t);
        let long = format!("{}END", "x".repeat(60));
        draft_context(
            &m,
            "kitchen-context-1",
            "c1",
            &format!("line 1\n{long}\nline 3"),
        );
        let mut t = MemoryTab::over(m);
        // Drawn 30 wide: the next key splits the diff into 28-column lines.
        let _ = screen(&t, 30, 8);
        select(&mut t, MemorySel::ContextDraft);
        let mut seen = Vec::new();
        for _ in 0..5 {
            t.key(KeyCode::Down);
            seen.extend(diff_text(&t));
        }
        assert_eq!(
            seen,
            [
                "    + line 1".to_owned(),
                format!("    + {}", "x".repeat(22)),
                format!("      {}", "x".repeat(22)),
                format!("      {}xEND", "x".repeat(15)),
                "    + line 3".to_owned(),
            ]
        );
        assert!(matches!(
            t.mode(),
            Mode::Memory {
                selected: Some(MemorySel::Diff),
                ..
            }
        ));
        // Every screen line is a stop, and the selected one shows.
        t.selected -= 1;
        assert!(screen(&t, 30, 8).contains("xEND"));
        // Review only: Enter and d on a diff line decide nothing.
        assert_eq!(t.key(KeyCode::Enter), Action::None);
        assert!(mem(&t).context_draft().ok().flatten().is_some());
    }

    #[test]
    fn wrap_cuts_long_text_with_an_indent() {
        assert_eq!(wrap("abcdefgh", 4, "  "), ["abcd", "  ef", "  gh"]);
        assert_eq!(wrap("abc", 4, "  "), ["abc"]);
        assert_eq!(wrap("", 4, "  "), [""]);
    }

    #[test]
    fn d_asks_for_a_reason_then_rejects_the_context_draft_with_it() {
        let (_tmp, t) = tab(4096);
        let m = mem(&t);
        draft_context(&m, "kitchen-context-1", "c1", "first");
        let mut t = MemoryTab::over(m);
        assert!(matches!(
            t.rows.first(),
            Some(Row::Context { from: None, .. })
        ));
        let _ = screen(&t, 100, 40);
        select(&mut t, MemorySel::ContextDraft);
        assert!(matches!(t.key(KeyCode::Char('d')), Action::Say(_)));
        assert!(matches!(
            t.mode(),
            Mode::Memory {
                confirming: Some(Confirming::Reason),
                ..
            }
        ));
        // Esc keeps it.
        assert_eq!(t.key(KeyCode::Esc), Action::Say("kept".into()));
        assert!(mem(&t).context_draft().ok().flatten().is_some());
        // An empty reason is refused; typed keys (even y, q, j) are text.
        select(&mut t, MemorySel::ContextDraft);
        t.key(KeyCode::Char('d'));
        assert!(matches!(t.key(KeyCode::Enter), Action::Say(w) if w.contains("reason is needed")));
        for c in "too vague!".chars().chain(['x']) {
            assert_eq!(t.key(KeyCode::Char(c)), Action::None);
        }
        t.key(KeyCode::Backspace);
        assert!(screen(&t, 60, 40).contains("reason: too vague!"));
        assert_eq!(
            t.key(KeyCode::Enter),
            Action::Say("rejected the context draft from kitchen-context-1".into())
        );
        let m = mem(&t);
        assert_eq!(m.context_draft().ok().flatten(), None);
        assert_eq!(m.context().ok().flatten(), None);
        let log = std::fs::read_to_string(m.dir().join("decided.log")).unwrap_or_default();
        assert!(log.contains("rejected by owner: too vague!"), "{log}");
        assert!(!t.rows.iter().any(|r| matches!(r, Row::Context { .. })));
    }

    #[test]
    fn a_stale_context_says_how_many_commits_old() {
        let accepted = AcceptedContext {
            draft: ContextDraft {
                text: "x".into(),
                branch: "main".into(),
                commit: "c1".into(),
                root: "/r".into(),
                task: "t".into(),
                made_at: "2026-12-01T00:00:00Z".into(),
            },
            accepted_by: "owner".into(),
            accepted_at: NOW.into(),
        };
        let run = |behind| ContextRun {
            behind: Some(behind),
            ..ContextRun::default()
        };
        let now = unix_from_utc("2026-12-02T00:00:00Z").unwrap_or(0);
        let head = |behind| {
            context_rows(
                Some(&accepted),
                None,
                &run(behind),
                &Config::default(),
                (now, 80),
            )
            .into_iter()
            .next()
        };
        assert!(matches!(
            head(50),
            Some(Row::Context {
                stale: Some(50),
                ..
            })
        ));
        assert!(matches!(head(49), Some(Row::Context { stale: None, .. })));
        assert!(context_rows(None, None, &run(80), &Config::default(), (now, 80)).is_empty());
    }

    #[test]
    fn a_file_over_the_cap_is_flagged() {
        let (_tmp, t) = tab(4096);
        let m = mem(&t);
        let small = Memory::new(&Home::new(m.dir().join("../../..")), "kitchen", 10)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let t = MemoryTab::over(small);
        assert!(t.over_cap());
        assert!(t.rows.contains(&Row::File {
            file: MemoryFile::All,
            bytes: 37,
            over: true
        }));
    }

    #[test]
    fn enter_accepts_the_selected_proposal() {
        let (_tmp, mut t) = tab(4096);
        select(&mut t, MemorySel::Proposal);
        let _ = screen(&t, 120, 40);
        assert!(matches!(
            t.mode(),
            Mode::Memory {
                selected: Some(MemorySel::Proposal),
                confirming: None,
                ..
            }
        ));
        assert_eq!(
            t.key(KeyCode::Enter),
            Action::Say("kept in cook.md: tests need KR_HOME".into())
        );
        assert_eq!(t.pending(), 0);
        assert!(
            mem(&t)
                .read(MemoryFile::Cook)
                .unwrap_or_default()
                .contains("(kitchen-i7; accepted by owner): tests need KR_HOME")
        );
    }

    #[test]
    fn enter_on_an_entry_does_nothing() {
        let (_tmp, mut t) = tab(4096);
        select(&mut t, MemorySel::Entry);
        assert_eq!(t.key(KeyCode::Enter), Action::None);
        assert_eq!(t.pending(), 1);
    }

    #[test]
    fn accepting_into_a_full_file_says_why_and_keeps_the_proposal() {
        let (_tmp, t) = tab(4096);
        let m = mem(&t);
        let small = Memory::new(&Home::new(m.dir().join("../../..")), "kitchen", 40)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut t = MemoryTab::over(small);
        select(&mut t, MemorySel::Proposal);
        let _ = screen(&t, 120, 40);
        let Action::Say(said) = t.key(KeyCode::Enter) else {
            unreachable!("it says why")
        };
        assert!(said.starts_with("not kept: cook.md would be"), "{said}");
        assert_eq!(t.pending(), 1);
    }

    #[test]
    fn d_deletes_an_entry_only_after_y() {
        let (_tmp, mut t) = tab(4096);
        select(&mut t, MemorySel::Entry);
        assert!(matches!(t.key(KeyCode::Char('d')), Action::Say(_)));
        assert!(matches!(
            t.mode(),
            Mode::Memory {
                confirming: Some(Confirming::Delete),
                ..
            }
        ));
        // Any other key keeps it.
        assert_eq!(t.key(KeyCode::Char('n')), Action::Say("kept".into()));
        assert!(!mem(&t).read(MemoryFile::All).unwrap_or_default().is_empty());
        t.key(KeyCode::Char('d'));
        assert_eq!(
            t.key(KeyCode::Char('y')),
            Action::Say("deleted from all.md".into())
        );
        assert_eq!(mem(&t).read(MemoryFile::All).unwrap_or_default(), "");
    }

    #[test]
    fn d_on_a_proposal_rejects_it_after_y() {
        let (_tmp, mut t) = tab(4096);
        select(&mut t, MemorySel::Proposal);
        let id = mem(&t)
            .proposals()
            .unwrap_or_default()
            .first()
            .map(|p| p.id.clone());
        t.key(KeyCode::Char('d'));
        assert_eq!(
            t.key(KeyCode::Char('y')),
            Action::Say(format!(
                "rejected {}",
                id.map(|i| i.to_string()).unwrap_or_default()
            ))
        );
        assert_eq!(t.pending(), 0);
        assert_eq!(mem(&t).read(MemoryFile::Cook).unwrap_or_default(), "");
    }

    #[test]
    fn y_rejects_the_proposal_d_was_pressed_on_even_after_a_refresh() {
        let (_tmp, mut t) = tab(4096);
        let m = mem(&t);
        m.propose(
            "kitchen-i8",
            "cook",
            MemoryFile::All,
            &kitchn_core::Fact::new("second").unwrap_or_else(|e| unreachable!("{e}")),
            "2026-12-18T11:00:00Z",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        t.reload();
        select(&mut t, MemorySel::Proposal);
        t.key(KeyCode::Char('d'));
        // The sous-chef accepts that first proposal meanwhile; a refresh
        // moves the second one under the cursor.
        let first = m
            .proposals()
            .unwrap_or_default()
            .first()
            .map_or_else(|| unreachable!("pending"), |p| p.id.clone());
        m.accept(&first, None, "sous-chef", NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        t.reload();
        let Action::Say(said) = t.key(KeyCode::Char('y')) else {
            unreachable!("it says what happened")
        };
        assert!(said.starts_with("not rejected: "), "{said}");
        assert_eq!(t.pending(), 1, "the second proposal is untouched");
    }

    #[test]
    fn editing_replaces_the_file_only_if_nobody_changed_it() {
        let (_tmp, mut t) = tab(4096);
        let m = mem(&t);
        let said = t.edit(MemoryFile::All, |copy| {
            std::fs::write(copy, "- mine\n").map_err(|e| e.to_string())
        });
        let copy1 = m.dir().join(".edit-1-all.md");
        assert_eq!(
            said,
            format!("saved all.md (edited through {})", copy1.display())
        );
        assert_eq!(m.read(MemoryFile::All).unwrap_or_default(), "- mine\n");
        assert!(!copy1.exists());
        // The sous-chef writes while the editor is open.
        let said = t.edit(MemoryFile::All, |copy| {
            m.append(MemoryFile::All, "- accepted meanwhile")
                .map_err(|e| e.to_string())?;
            std::fs::write(copy, "- older buffer\n").map_err(|e| e.to_string())
        });
        assert!(
            said.starts_with("all.md changed while you edited; nothing replaced."),
            "{said}"
        );
        assert_eq!(
            m.read(MemoryFile::All).unwrap_or_default(),
            "- mine\n- accepted meanwhile\n"
        );
        assert!(
            said.ends_with(&format!("Your version is at {}", copy1.display())),
            "{said}"
        );
        assert_eq!(
            std::fs::read_to_string(&copy1).unwrap_or_default(),
            "- older buffer\n"
        );
        // The next edit gets its own copy; the kept one is untouched.
        let said = t.edit(MemoryFile::All, |copy| {
            assert_eq!(copy, m.dir().join(".edit-2-all.md"));
            Ok(())
        });
        assert_eq!(said, "all.md unchanged");
        assert_eq!(
            std::fs::read_to_string(&copy1).unwrap_or_default(),
            "- older buffer\n"
        );
        let said = t.edit(MemoryFile::Cook, |_| {
            Err("vi ended with exit status: 1".into())
        });
        assert!(
            said.starts_with("vi ended with exit status: 1; your copy is at"),
            "{said}"
        );
        assert_eq!(m.read(MemoryFile::Cook).unwrap_or_default(), "");
    }

    #[test]
    fn a_sous_chef_decides_only_for_its_own_project_and_as_itself() {
        use crate::memory::Caller;
        let sous = |p: &str| Ok(Caller::SousChef { project: p.into() });
        assert_eq!(authority(sous("eu"), Some("eu")), Ok("sous-chef"));
        let other = authority(sous("eu"), Some("kitchen"));
        assert_eq!(
            other,
            Err("read only: the eu sous-chef decides only for eu".into())
        );
        assert_eq!(authority(Ok(Caller::Owner), Some("kitchen")), Ok("owner"));
        assert!(authority(Err(anyhow::anyhow!("no such task")), Some("eu")).is_err());
    }

    #[test]
    fn a_sous_chef_board_records_its_acceptance_as_the_sous_chef() {
        let (_tmp, mut t) = tab(4096);
        t.approver = "sous-chef";
        select(&mut t, MemorySel::Proposal);
        let _ = screen(&t, 120, 40);
        t.key(KeyCode::Enter);
        assert!(
            mem(&t)
                .read(MemoryFile::Cook)
                .unwrap_or_default()
                .contains("(kitchen-i7; accepted by sous-chef)")
        );
    }

    #[test]
    fn a_read_only_tab_decides_nothing() {
        let (_tmp, mut t) = tab(4096);
        t.read_only = Some("read only: kitchen-i7 is a worker".into());
        select(&mut t, MemorySel::Proposal);
        for k in [KeyCode::Enter, KeyCode::Char('d'), KeyCode::Char('e')] {
            assert_eq!(
                t.key(k),
                Action::Say("read only: kitchen-i7 is a worker".into())
            );
        }
        assert_eq!(t.pending(), 1);
        assert!(matches!(t.mode(), Mode::Memory { project: false, .. }));
    }

    #[test]
    fn d_on_a_file_heading_asks_nothing() {
        let (_tmp, mut t) = tab(4096);
        select(&mut t, MemorySel::File);
        assert_eq!(t.key(KeyCode::Char('d')), Action::None);
        assert!(matches!(
            t.mode(),
            Mode::Memory {
                confirming: None,
                ..
            }
        ));
    }

    #[test]
    fn e_opens_the_selected_rows_file() {
        let (_tmp, mut t) = tab(4096);
        select(&mut t, MemorySel::Proposal);
        assert_eq!(t.key(KeyCode::Char('e')), Action::Edit(MemoryFile::Cook));
        select(&mut t, MemorySel::Entry);
        assert_eq!(t.key(KeyCode::Char('e')), Action::Edit(MemoryFile::All));
    }

    #[test]
    fn selection_skips_the_proposals_heading() {
        let (_tmp, mut t) = tab(4096);
        select(&mut t, MemorySel::Proposal);
        let at = t.selected;
        t.key(KeyCode::Up);
        assert!(matches!(
            t.current(),
            Some(Row::File {
                file: MemoryFile::Sous,
                ..
            })
        ));
        t.key(KeyCode::Down);
        assert_eq!(t.selected, at);
        t.key(KeyCode::Down);
        assert_eq!(t.selected, at, "stays on the last row");
    }

    #[test]
    fn without_a_project_the_tab_explains_and_quits() {
        let mut t = MemoryTab::new(None);
        assert!(matches!(
            t.mode(),
            Mode::Memory {
                project: false,
                rows: 0,
                ..
            }
        ));
        assert!(matches!(t.key(KeyCode::Enter), Action::Say(_)));
        assert_eq!(t.key(KeyCode::Char('q')), Action::Quit);
    }
}
