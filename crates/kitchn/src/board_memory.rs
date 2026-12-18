//! The board's Memory tab: one project's memory files with their entries,
//! and the facts workers proposed. Enter accepts a proposal, `d` deletes an
//! entry or rejects a proposal (after a `y`), `e` opens the file in `$EDITOR`.
//!
//! The files are small and local, so they are read on the UI thread.

use std::path::Path;

use kitchn_core::{Home, Memory, MemoryFile, MemoryFileState, Proposal};
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};

use crate::board_keys::{Confirming, MemorySel};

/// One line of the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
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
            Self::Proposals(_) => None,
        }
    }

    /// The file this row belongs to (a proposal's target).
    fn file(&self) -> Option<MemoryFile> {
        match self {
            Self::File { file, .. } | Self::Entry { file, .. } => Some(*file),
            Self::Proposal(p) => Some(p.role),
            Self::Proposals(_) => None,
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
}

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
    #[cfg(test)]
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
        match m.files().and_then(|f| Ok((f, m.proposals()?))) {
            Ok((files, proposals)) => {
                self.rows = rows(&files, &proposals, m.cap());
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

    /// Pending proposals, for the tab's label.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| matches!(r, Row::Proposal(_)))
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
            confirming: self.confirm.as_ref().map(|(c, _)| *c),
        }
    }

    /// A key on the tab.
    pub fn key(&mut self, code: KeyCode) -> Action {
        if let Some((confirm, row)) = self.confirm.take() {
            return match code {
                KeyCode::Char('y') => self.confirmed(confirm, row),
                _ => Action::Say("kept".into()),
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
                Some(Row::Proposal(p)) => {
                    let said =
                        match memory.accept(&p.id, None, self.approver, &crate::util::now_utc()) {
                            Ok(_) => format!("kept in {}: {}", p.role.file_name(), p.text.as_str()),
                            Err(e) => format!("not kept: {e}"),
                        };
                    self.reload();
                    Action::Say(said)
                }
                Some(Row::File { .. } | Row::Entry { .. } | Row::Proposals(_)) | None => {
                    Action::None
                }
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
                Some(Row::File { .. } | Row::Proposals(_)) | None => Action::None,
            },
            KeyCode::Char('e') => Action::Edit(
                self.current()
                    .and_then(Row::file)
                    .unwrap_or(MemoryFile::All),
            ),
            _ => Action::None,
        }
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
            (Confirming::Delete | Confirming::Reject, _) => {
                "the selection changed: nothing done".into()
            }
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
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" Project memory · notes from earlier work, put into every brief ");
        let Some(memory) = &self.memory else {
            let text = self.error.clone().unwrap_or_else(|| {
                "Memory belongs to a project: open its board (kitchn board <project>).".into()
            });
            frame.render_widget(
                Paragraph::new(text)
                    .dim()
                    .wrap(Wrap { trim: true })
                    .block(block),
                area,
            );
            return;
        };
        let mut lines: Vec<Line> = Vec::with_capacity(self.rows.len() + 2);
        if let Some(e) = &self.error {
            lines.push(Line::from(e.clone()).red());
        }
        for (i, row) in self.rows.iter().enumerate() {
            let on = i == self.selected;
            let mut line = match row {
                Row::File { file, bytes, over } => {
                    let mut spans = vec![
                        Span::from(file.file_name()).bold(),
                        Span::from(format!("  {bytes} / {} bytes", memory.cap())).dim(),
                    ];
                    if *over {
                        spans.push(Span::from("  over the cap: prune it").red().bold());
                    }
                    Line::from(spans)
                }
                Row::Entry { line, .. } => Line::from(format!("  {line}")),
                Row::Proposals(n) => Line::from(format!("Proposals ({n})")).bold().magenta(),
                Row::Proposal(p) => Line::from(vec![
                    Span::from(format!("  {} ", p.id)).dim(),
                    Span::from(format!("{} → {}: ", p.task, p.role.file_name())),
                    Span::from(p.text.as_str().to_owned()),
                ]),
            };
            if on && row.sel().is_some() {
                line = line.reversed();
            }
            lines.push(line);
        }
        // Keep the selection on screen.
        let room = usize::from(area.height.saturating_sub(2));
        let skip = self.selected.saturating_add(1).saturating_sub(room);
        frame.render_widget(
            Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()).block(block),
            area,
        );
    }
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
        match std::fs::OpenOptions::new()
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
