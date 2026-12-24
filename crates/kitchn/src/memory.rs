//! `kitchn remember` and `kitchn memory`: facts a project's stations learn,
//! kept in the house (never the repository) and put into every brief.
//!
//! The owner and the sous-chef write facts directly; any other worker's fact
//! becomes a proposal its sous-chef accepts or rejects.

use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Config, Fact, Home, Memory, MemoryFile, Notes, Proposal, ProposalId, RexCli, TaskId, TaskMeta,
    entry_line,
};

use sha2::{Digest as _, Sha256};

use crate::human::{Cell, Look, Table, Tone};
use crate::util::now_utc;

/// Who runs a memory command: where it runs ([`Caller::here`]), or the
/// `KR_TASK` a caller gives ([`Caller::of`]).
#[derive(Debug)]
pub enum Caller {
    /// The owner's own terminal (no `KR_TASK`), or the board.
    Owner,
    /// A project's sous-chef.
    SousChef {
        /// Its project.
        project: String,
    },
    /// Any other worker: its facts are proposals.
    Worker(Box<TaskMeta>),
}

impl Caller {
    /// This process's caller, from where it runs ([`crate::caller::my_seat`]):
    /// its parent processes, then its pane, and `KR_TASK` only last, so a
    /// worker that unsets or changes it is still that worker.
    ///
    /// # Errors
    /// When kitchn cannot tell who calls: nobody is taken for the owner.
    pub fn here(home: &Home) -> Result<Self> {
        Self::seated(home, &crate::caller::my_seat(home, &RexCli::from_env())?)
    }

    /// The caller with `seat`: the board is the owner's; a sous-chef is
    /// named by its recorded project, whatever task id that project gives.
    ///
    /// # Errors
    /// When a worker's seat names no task kitchn knows.
    pub fn seated(home: &Home, seat: &crate::caller::Seat) -> Result<Self> {
        use crate::caller::Seat;
        match seat {
            Seat::Owner | Seat::Board(_) => Ok(Self::Owner),
            Seat::Sous(project) => Ok(Self::SousChef {
                project: project.clone(),
            }),
            Seat::Worker(task) => Self::of(home, Some(task)),
        }
    }

    /// Who proposes or keeps a fact: [`Self::here`]; when kitchn cannot place
    /// the caller, the worker its `KR_TASK` names, whose fact is only a
    /// proposal. Nobody unplaced writes a fact as the owner or a sous-chef.
    ///
    /// # Errors
    /// When the caller cannot be placed and `KR_TASK` names no worker.
    pub fn proposing(home: &Home) -> Result<Self> {
        proposer(Self::here(home), || {
            Self::of(home, std::env::var("KR_TASK").ok().as_deref())
        })
    }

    /// The caller named by `kr_task` (the value of `KR_TASK`).
    ///
    /// # Errors
    /// When `KR_TASK` names nothing kitchn knows: no guess about authority.
    pub fn of(home: &Home, kr_task: Option<&str>) -> Result<Self> {
        let Some(task) = kr_task.filter(|t| !t.is_empty()) else {
            return Ok(Self::Owner);
        };
        let record = TaskId::new(task).ok().and_then(|id| home.load(&id).ok());
        let privileged = crate::sous::of_task(home, task).is_some()
            || task
                .strip_suffix("-board")
                .is_some_and(|p| crate::sous::Sous::new(home, p).meta().is_some());
        if privileged && record.is_some() {
            bail!(
                "KR_TASK {task:?} names both a task and a project's sous-chef or board: refusing to guess who is asking"
            );
        }
        if crate::sous::of_task(home, task).is_some() {
            let project = task.strip_suffix("-sous").unwrap_or(task).to_owned();
            return Ok(Self::SousChef { project });
        }
        if task
            .strip_suffix("-board")
            .is_some_and(|p| crate::sous::Sous::new(home, p).meta().is_some())
        {
            return Ok(Self::Owner);
        }
        let meta = record.with_context(|| {
                format!("KR_TASK {task:?} is no task kitchn knows: run this from the owner's terminal or a worker's tab")
            })?;
        Ok(Self::Worker(Box::new(meta)))
    }
}

/// [`Caller::proposing`] from where the caller runs (`here`) and, only when
/// that cannot be told, what its `KR_TASK` names.
fn proposer(here: Result<Caller>, named: impl FnOnce() -> Result<Caller>) -> Result<Caller> {
    let why = match here {
        Ok(caller) => return Ok(caller),
        Err(why) => why,
    };
    match named() {
        Ok(Caller::Worker(meta)) => Ok(Caller::Worker(meta)),
        Ok(Caller::Owner | Caller::SousChef { .. }) | Err(_) => Err(why),
    }
}

/// A project's memory, with the cap from the settings.
///
/// # Errors
/// When the settings cannot be read or the name cannot be a project.
pub fn open(home: &Home, project: &str) -> Result<Memory> {
    let cap = Config::load(home)?.memory_max_bytes;
    Ok(Memory::new(home, project, cap)?)
}

/// What a brief for a worker in `root` (a checkout) carries about its
/// project: the accepted context, then its `all.md` and `file`.
///
/// A part that cannot be read becomes a note saying so.
#[must_use]
pub fn for_brief(home: &Home, root: &Path, file: MemoryFile) -> Notes {
    for_project_brief(home, &crate::workspace::project_of(home, root), file)
}

/// [`for_brief`] for a project named directly (the sous-chef's).
#[must_use]
pub fn for_project_brief(home: &Home, project: &str, file: MemoryFile) -> Notes {
    // A memory that cannot be read must not stop a launch halfway (a cook's
    // branch and worktree already exist): the brief says so instead.
    let unread = |what: &str, e: &anyhow::Error| {
        crate::util::say(&format!(
            "kitchn: {project}'s {what} could not be read: {e:#}"
        ));
        format!(
            "(This project's {what} could not be read: {e:#}. Work without it and say so in your report.)"
        )
    };
    let opened = open(home, project);
    let memory = opened
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e:#}"))
        .and_then(|m| Ok(m.for_brief(file)?))
        .unwrap_or_else(|e| unread("memory", &e));
    let context = match &opened {
        Ok(m) => m
            .context_for_brief()
            .unwrap_or_else(|e| unread("context", &e.into())),
        // Said once, under the memory.
        Err(_) => String::new(),
    };
    Notes { context, memory }
}

/// The project a folder belongs to: a workspace folder's name, else its
/// checkout's project.
fn project_of_dir(home: &Home, dir: &Path) -> Result<String> {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !crate::workspace::members(&dir).is_empty() {
        return dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
            .context("the workspace has no folder name");
    }
    let root = crate::repo::run("git", &["rev-parse", "--show-toplevel"], Some(&dir))
        .with_context(|| format!("not a git checkout or a workspace: {}", dir.display()))?;
    Ok(crate::workspace::project_of(home, Path::new(root.trim())))
}

/// The project a caller works on: the sous-chef's or worker's own, else the
/// folder's.
pub fn project(home: &Home, caller: &Caller, dir: &Path) -> Result<String> {
    match caller {
        Caller::Owner => project_of_dir(home, dir),
        Caller::SousChef { project } => Ok(project.clone()),
        Caller::Worker(meta) => Ok(crate::workspace::project_of(home, &meta.root)),
    }
}

/// What `remember` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Remembered {
    /// Written to the file: the entry.
    Kept(String),
    /// Waiting for the sous-chef.
    Proposed(Proposal),
}

/// Remembers `text` in `project`'s `file` for `caller`, at `now`.
///
/// # Errors
/// When the fact is invalid, the file is full, or a write fails.
pub fn remember_in(
    memory: &Memory,
    caller: &Caller,
    text: &str,
    file: MemoryFile,
    now: &str,
) -> Result<Remembered> {
    let fact = Fact::new(text)?;
    let source = match caller {
        Caller::Worker(meta) => {
            return Ok(Remembered::Proposed(memory.propose(
                meta.id.as_str(),
                meta.role.as_str(),
                file,
                &fact,
                now,
            )?));
        }
        Caller::Owner => "owner",
        Caller::SousChef { .. } => "sous-chef",
    };
    let line = entry_line(&fact, source, now);
    memory.append(file, &line)?;
    Ok(Remembered::Kept(line))
}

/// The line the sous-chef gets for a proposal.
fn proposal_event(p: &Proposal) -> String {
    format!(
        "kitchn memory proposal {} from {}: {} | for {}.md; keep it with: kitchn memory accept {} (--edit \"<wording>\"), else: kitchn memory reject {} --why \"<reason>\"",
        p.id,
        p.task,
        p.text.as_str(),
        p.role,
        p.id,
        p.id
    )
}

/// `kitchn remember`: the caller is placed as [`Caller::proposing`] does.
pub fn run_remember(text: &str, file: MemoryFile, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::proposing(&home)?;
    let project = project(&home, &caller, dir)?;
    let memory = open(&home, &project)?;
    match remember_in(&memory, &caller, text, file, &now_utc())? {
        Remembered::Kept(line) => {
            println!("kept in {project}'s {}: {line}", file.file_name());
        }
        Remembered::Proposed(p) => {
            if let Caller::Worker(meta) = &caller {
                crate::activity::note(
                    &home,
                    meta,
                    kitchn_core::ActivityKind::Event,
                    &format!("proposed memory {}: {}", p.id, p.text.as_str()),
                );
            }
            if deliver(&home, &project, &p)? {
                println!(
                    "proposed to the sous-chef as {} (for {}); carry on, it decides.",
                    p.id,
                    file.file_name()
                );
            } else {
                println!(
                    "saved as proposal {} (for {}); {project}'s sous-chef cannot take it now, so it is told once it can, and it waits on the board's Memory tab until the sous-chef or the owner decides. Carry on.",
                    p.id,
                    file.file_name()
                );
            }
        }
    }
    Ok(())
}

/// Tells `project`'s sous-chef about the proposal through its outbox
/// ([`crate::outbox::tell_sous`]); false when it waits there (off, never
/// started, closed, busy, or its opening message not yet received). Never
/// opens a tab: a proposal is no reason to start a sous-chef.
fn deliver(home: &Home, project: &str, p: &Proposal) -> Result<bool> {
    let sous = crate::sous::Sous::new(home, project);
    let told = crate::outbox::tell_sous(
        home,
        &kitchn_core::RexCli::from_env(),
        &sous,
        &crate::outbox::Key::Proposal(p.id.clone()),
        &crate::outbox::Sender::Kitchn(crate::outbox::Source::Memory),
        &proposal_event(p),
    )?;
    Ok(told.reached())
}

/// The event lines of `project`'s pending proposals its sous-chef was not
/// told about, for its start or reopening. A memory that cannot be read
/// is said, not fatal: the proposals still wait on the board.
#[must_use]
pub fn untold_events(home: &Home, project: &str) -> Vec<(ProposalId, String)> {
    match open(home, project).and_then(|m| Ok(m.untold()?)) {
        Ok(pending) => pending
            .iter()
            .map(|p| (p.id.clone(), proposal_event(p)))
            .collect(),
        Err(e) => {
            crate::util::say(&format!(
                "kitchn: {project}'s memory proposals could not be read: {e:#}"
            ));
            Vec::new()
        }
    }
}

/// Records that `project`'s sous-chef was told about `ids`.
///
/// # Errors
/// When the ledger cannot be written.
pub fn mark_told_ids(home: &Home, project: &str, ids: &[ProposalId]) -> Result<()> {
    Ok(open(home, project)?.mark_told(ids)?)
}

/// Who may accept or reject: the sous-chef or the owner.
pub fn decider(caller: &Caller) -> Result<&'static str> {
    match caller {
        Caller::Owner => Ok("owner"),
        Caller::SousChef { .. } => Ok("sous-chef"),
        Caller::Worker(meta) => bail!(
            "{} cannot decide memory proposals: the sous-chef or the owner does",
            meta.id
        ),
    }
}

/// Notes the decision in the proposer's feed, when it is still a task.
fn note_proposer(home: &Home, p: &Proposal, text: &str) {
    if let Some(meta) = TaskId::new(&p.task).ok().and_then(|id| home.load(&id).ok()) {
        crate::activity::note(home, &meta, kitchn_core::ActivityKind::Event, text);
    }
}

/// The proposal `typed` names: its full id, or the end of one pending id
/// (`3fa2c1` for `20261218-143000-3fa2c1`). An end several pending ids
/// share is refused with them; one no pending id has is left for the
/// lookup to refuse.
///
/// # Errors
/// When `typed` is not an id, or names several proposals.
fn resolve(memory: &Memory, typed: &str) -> Result<ProposalId> {
    let ids: Vec<ProposalId> = memory.proposals()?.into_iter().map(|p| p.id).collect();
    pick(&ids, typed)
}

/// [`resolve`] among the pending `ids`.
fn pick(ids: &[ProposalId], typed: &str) -> Result<ProposalId> {
    let id = ProposalId::new(typed)?;
    if ids.contains(&id) {
        return Ok(id);
    }
    let matches: Vec<&ProposalId> = ids.iter().filter(|p| p.as_str().ends_with(typed)).collect();
    match matches.as_slice() {
        [] => Ok(id),
        [one] => Ok((*one).clone()),
        many => bail!(
            "{typed} ends several proposals' ids: {}; give more of the id",
            many.iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `kitchn memory accept`, for the caller [`Caller::here`] places.
pub fn run_accept(id: &str, edit: Option<&str>, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::here(&home)?;
    let by = decider(&caller)?;
    let memory = open(&home, &project(&home, &caller, dir)?)?;
    let id = resolve(&memory, id)?;
    let p = memory.proposal(&id)?;
    let edit = edit.map(Fact::new).transpose()?;
    let line = memory.accept(&id, edit, by, &now_utc())?;
    note_proposer(&home, &p, &format!("memory {id} accepted by {by}"));
    println!("kept in {}: {line}", p.role.file_name());
    Ok(())
}

/// `kitchn memory reject`, for the caller [`Caller::here`] places.
pub fn run_reject(id: &str, why: Option<&str>, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::here(&home)?;
    let by = decider(&caller)?;
    let memory = open(&home, &project(&home, &caller, dir)?)?;
    let p = memory.reject(&resolve(&memory, id)?)?;
    let why = why.map(str::trim).filter(|w| !w.is_empty());
    note_proposer(
        &home,
        &p,
        &format!(
            "memory {} rejected by {by}{}",
            p.id,
            why.map(|w| format!(": {w}")).unwrap_or_default()
        ),
    );
    println!("rejected {}: {}", p.id, p.text.as_str());
    Ok(())
}

/// A kept fact: the file it is in and its bullet there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    /// Its file.
    pub file: MemoryFile,
    /// Its bullet, as the file has it.
    pub line: String,
}

impl Kept {
    /// Its short id, as `kitchn memory list` shows it: six hex digits of a
    /// hash of its file and bullet, so it holds as long as they do.
    #[must_use]
    pub fn id(&self) -> String {
        let hash = Sha256::digest(format!("{}\0{}", self.file, self.line));
        let [a, b, c, ..] = hash.0;
        format!("{a:02x}{b:02x}{c:02x}")
    }

    /// `3fa2c1 in cook.md: <fact>`.
    fn shown(&self) -> String {
        let (_, _, fact) = entry_parts(&self.line);
        format!("{} in {}: {fact}", self.id(), self.file.file_name())
    }
}

/// The one kept fact `typed` names, in `only` or any file: by its id, else
/// by its whole text, else by a part of its text (letter case ignored).
///
/// # Errors
/// When the files cannot be read, `typed` is blank, or it names no fact or
/// several, which are then listed: kitchn never picks one.
pub fn find_kept(memory: &Memory, only: Option<MemoryFile>, typed: &str) -> Result<Kept> {
    let wanted = typed.split_whitespace().collect::<Vec<_>>().join(" ");
    if wanted.is_empty() {
        bail!("say which fact: its id (kitchn memory list) or some of its text");
    }
    let wanted = wanted.to_lowercase();
    let mut kept: Vec<Kept> = Vec::new();
    for f in memory.files()? {
        if only.is_some_and(|o| o != f.file) {
            continue;
        }
        for line in f.entries {
            let one = Kept { file: f.file, line };
            // The same bullet twice in a file is one fact.
            if !kept.contains(&one) {
                kept.push(one);
            }
        }
    }
    let text = |k: &Kept| entry_parts(&k.line).2.to_lowercase();
    let by_id = |k: &Kept| k.id() == wanted;
    let whole = |k: &Kept| text(k) == wanted;
    let part = |k: &Kept| text(k).contains(&wanted);
    let rules: [&dyn Fn(&Kept) -> bool; 3] = [&by_id, &whole, &part];
    let found: Vec<&Kept> = rules
        .iter()
        .map(|rule| kept.iter().filter(|k| rule(k)).collect::<Vec<_>>())
        .find(|found| !found.is_empty())
        .unwrap_or_default();
    match found.as_slice() {
        [] => bail!(
            "no kept fact has the id or text {typed:?} in {}: kitchn memory list shows them",
            only.map_or("any file", MemoryFile::file_name)
        ),
        [one] => Ok((*one).clone()),
        many => bail!(
            "{typed:?} names {} facts; give one's id:\n{}",
            many.len(),
            many.iter()
                .map(|k| format!("  {}", k.shown()))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

/// Removes the fact `typed` names for `caller`: what it removed.
///
/// # Errors
/// When `caller` is a worker, [`find_kept`] refuses, or the file cannot be
/// written or changed meanwhile.
pub fn forget_in(
    memory: &Memory,
    caller: &Caller,
    only: Option<MemoryFile>,
    typed: &str,
) -> Result<Kept> {
    match caller {
        Caller::Owner | Caller::SousChef { .. } => {}
        Caller::Worker(meta) => bail!(
            "{} cannot forget a fact: the sous-chef or the owner does (kitchn ask, to propose it)",
            meta.id
        ),
    }
    let kept = find_kept(memory, only, typed)?;
    memory.delete(kept.file, &kept.line)?;
    // A fact remembered twice in a day is the same bullet twice.
    while memory.read(kept.file)?.lines().any(|l| l == kept.line) {
        memory.delete(kept.file, &kept.line)?;
    }
    Ok(kept)
}

/// `kitchn memory forget`.
pub fn run_forget(typed: &str, only: Option<MemoryFile>, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::here(&home)?;
    let project = project(&home, &caller, dir)?;
    let memory = open(&home, &project)?;
    let gone = forget_in(&memory, &caller, only, typed)?;
    println!(
        "forgotten from {project}'s {}: {}",
        gone.file.file_name(),
        gone.line
    );
    Ok(())
}

/// One bullet of a memory file, `- 2026-12-02 (owner): <fact>`, as its
/// date, source and fact; a bullet in another form is all fact.
fn entry_parts(line: &str) -> (&str, &str, &str) {
    let body = line.strip_prefix("- ").unwrap_or(line);
    let parsed = body.split_once(' ').and_then(|(date, rest)| {
        let rest = rest.strip_prefix('(')?;
        let (source, fact) = rest.split_once("): ")?;
        (date.len() == 10).then_some((date, source, fact))
    });
    parsed.unwrap_or(("", "", body))
}

/// "1 fact", "3 facts".
fn counted(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// A row for each fact of `f`: its id, date, source and text.
fn fact_rows(table: &mut Table, f: &kitchn_core::MemoryFileState) {
    for line in &f.entries {
        let (date, source, fact) = entry_parts(line);
        let kept = Kept {
            file: f.file,
            line: line.clone(),
        };
        table.row(vec![
            Cell::new(kept.id()).tone(Tone::Dim),
            Cell::new(date).tone(Tone::Dim),
            Cell::new(source).tone(Tone::Dim),
            Cell::new(fact),
        ]);
    }
}

/// What `kitchn memory list` prints: a summary, the proposals waiting for a
/// decision, then each file's facts (id and source first, the fact last, cut to a
/// terminal's width), the empty files on one line, and the next step.
/// `folder` adds where the files are; `scope` (` -C <dir>`) goes into the
/// suggested command when the list was read from another project.
///
/// # Errors
/// When a file or the proposals cannot be read.
pub fn listing(
    look: &Look,
    project: &str,
    memory: &Memory,
    only: Option<MemoryFile>,
    proposals: bool,
    folder: bool,
    scope: &str,
) -> Result<String> {
    let files: Vec<_> = if proposals {
        Vec::new()
    } else {
        memory
            .files()?
            .into_iter()
            .filter(|f| only.is_none_or(|o| o == f.file))
            .collect()
    };
    let pending: Vec<Proposal> = memory
        .proposals()?
        .into_iter()
        .filter(|p| only.is_none_or(|o| o == p.role))
        .collect();
    let damaged = memory.damaged_proposals();
    let facts: usize = files.iter().map(|f| f.entries.len()).sum();
    let waiting = match pending.len() {
        0 => "no proposal waits".to_owned(),
        1 => "1 proposal waits for a decision".to_owned(),
        n => format!("{n} proposals wait for a decision"),
    };
    let mut out = vec![if proposals {
        format!("{project}: {waiting}")
    } else {
        format!(
            "{project} remembers {} · {waiting}",
            counted(facts, "fact", "facts")
        )
    }];
    if folder {
        out.push(format!("  in {}", look.path(memory.dir())));
    }
    // Facts are cut to a terminal's width; into a pipe they go whole.
    let facts_in = |column| {
        if look.width.is_some() {
            Table::with_flex(column)
        } else {
            Table::default()
        }
    };
    if !pending.is_empty() || !damaged.is_empty() {
        out.push(String::new());
        out.push(look.section("TO REVIEW"));
        let mut table = facts_in(4);
        for p in &pending {
            table.row(vec![
                Cell::new(p.id.as_str()).tone(Tone::Owner),
                Cell::new(p.role.file_name()),
                Cell::new(format!("from {} ({})", p.task, p.by_role)).tone(Tone::Dim),
                Cell::new(look.ago(&p.at)).tone(Tone::Dim).right(),
                Cell::new(p.text.as_str()),
            ]);
        }
        out.extend(table.lines(look, 2));
        out.extend(
            damaged
                .iter()
                .map(|d| format!("  damaged, not read: {}", look.path(d))),
        );
    }
    let mut empty = Vec::new();
    for f in &files {
        if f.entries.is_empty() && f.bytes == 0 {
            empty.push(f.file.file_name());
            continue;
        }
        let over = if f.bytes > memory.cap() {
            look.paint(Tone::Failed, "  over the cap: prune it")
        } else {
            String::new()
        };
        out.push(String::new());
        out.push(format!(
            "{}  {} / {} B{over}",
            look.section(&f.file.file_name().to_uppercase()),
            f.bytes,
            memory.cap()
        ));
        let mut table = facts_in(3);
        fact_rows(&mut table, f);
        out.extend(table.lines(look, 2));
    }
    if !empty.is_empty() {
        out.push(String::new());
        out.push(format!("empty: {}", empty.join(" · ")));
    }
    if let Some(p) = pending.first() {
        out.push(String::new());
        out.push(look.next(&format!(
            "kitchn memory accept {}{scope}   (or kitchn memory reject {}{scope} --why \"<reason>\")",
            p.id, p.id
        )));
    }
    Ok(out.join("\n"))
}

/// `kitchn memory list`.
pub fn run_list(only: Option<MemoryFile>, proposals: bool, folder: bool, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    let project = project(&home, &caller, dir)?;
    let memory = open(&home, &project)?;
    let look = Look::stdout();
    println!(
        "{}",
        listing(
            &look,
            &project,
            &memory,
            only,
            proposals,
            folder,
            &crate::human::in_dir(dir)
        )?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::{Agent, Role};

    const NOW: &str = "2026-12-18T10:15:00Z";

    fn task(home: &Home, id: &str, role: Role) -> TaskMeta {
        let meta = TaskMeta {
            id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            role,
            repo: "o/kitchen".into(),
            root: "/r/kitchen".into(),
            worktree: None,
            agent: Agent::Claude,
            window: None,
            block: None,
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: std::collections::BTreeMap::new(),
        };
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        meta
    }

    fn sous(home: &Home, name: &str) {
        let dir = home.root().join("sous").join(name);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(
            dir.join("meta.json"),
            format!(r#"{{"name":"{name}","root":"/r/{name}","repo":"o/{name}","uuid":"u"}}"#),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn setup() -> (tempfile::TempDir, Home, Memory) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let memory = Memory::new(&home, "kitchen", 4096).unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, home, memory)
    }

    #[test]
    fn the_caller_follows_kr_task() {
        let (_tmp, home, _) = setup();
        sous(&home, "kitchen");
        task(&home, "kitchen-i7", Role::Inspector);
        assert!(matches!(Caller::of(&home, None), Ok(Caller::Owner)));
        assert!(matches!(Caller::of(&home, Some("")), Ok(Caller::Owner)));
        assert!(matches!(
            Caller::of(&home, Some("kitchen-sous")),
            Ok(Caller::SousChef { project }) if project == "kitchen"
        ));
        assert!(matches!(
            Caller::of(&home, Some("kitchen-board")),
            Ok(Caller::Owner)
        ));
        assert!(matches!(
            Caller::of(&home, Some("kitchen-i7")),
            Ok(Caller::Worker(m)) if m.role == Role::Inspector
        ));
    }

    #[test]
    fn a_task_whose_id_looks_like_the_sous_chef_is_refused() {
        let (_tmp, home, _) = setup();
        sous(&home, "kitchen");
        // A written cook order keyed "sous" or "board".
        task(&home, "kitchen-sous", Role::Cook);
        task(&home, "kitchen-board", Role::Cook);
        for id in ["kitchen-sous", "kitchen-board"] {
            let err = Caller::of(&home, Some(id)).err().map(|e| e.to_string());
            assert!(
                err.as_deref()
                    .is_some_and(|e| e.contains("refusing to guess")),
                "{id}: {err:?}"
            );
        }
    }

    #[test]
    fn a_seat_decides_who_may_decide_whatever_kr_task_said() {
        use crate::caller::Seat;
        let (_tmp, home, _) = setup();
        sous(&home, "kitchen");
        task(&home, "kitchen-i7", Role::Cook);
        let decides = |seat: Seat| {
            Caller::seated(&home, &seat)
                .and_then(|c| decider(&c))
                .map_err(|e| e.to_string())
        };
        // The owner's own shell and the board decide as the owner.
        assert_eq!(decides(Seat::Owner), Ok("owner"));
        assert_eq!(decides(Seat::Board("kitchen".into())), Ok("owner"));
        assert_eq!(decides(Seat::Sous("kitchen".into())), Ok("sous-chef"));
        // A worker placed by its pane or parents, its KR_TASK cleared.
        let worker = decides(Seat::Worker("kitchen-i7".into()));
        assert!(
            worker
                .as_ref()
                .is_err_and(|e| e.contains("kitchen-i7 cannot decide memory proposals")),
            "{worker:?}"
        );
        // A seat naming no task kitchn knows decides nothing.
        assert!(decides(Seat::Worker("kitchen-i9".into())).is_err());
    }

    #[test]
    fn a_sous_chef_whose_project_name_needs_normalizing_still_decides() {
        use crate::caller::Seat;
        let (_tmp, home, _) = setup();
        // Its tab runs as demo-app-sous; its seat carries the recorded name.
        sous(&home, "Demo App");
        task(&home, "kitchen-i7", Role::Cook);
        let Ok(memory) = Memory::new(&home, "Demo App", 4096) else {
            unreachable!("Demo App's memory")
        };
        let cook = Caller::Worker(Box::new(task(&home, "demo-i1", Role::Cook)));
        let Ok(Remembered::Proposed(p)) =
            remember_in(&memory, &cook, "a fact", MemoryFile::Cook, NOW)
        else {
            unreachable!("a proposal")
        };
        let Ok(caller) = Caller::seated(&home, &Seat::Sous("Demo App".into())) else {
            unreachable!("the Demo App sous-chef")
        };
        assert!(matches!(&caller, Caller::SousChef { project } if project == "Demo App"));
        assert_eq!(decider(&caller).ok(), Some("sous-chef"));
        let accepted = memory.accept(&p.id, None, "sous-chef", NOW);
        assert!(accepted.is_ok_and(|l| l.contains("accepted by sous-chef")));
        assert!(matches!(
            project(&home, &caller, Path::new("/nowhere")).as_deref(),
            Ok("Demo App")
        ));
    }

    #[test]
    fn a_caller_kitchn_cannot_place_only_proposes() {
        let (_tmp, home, memory) = setup();
        let unplaced = || Err(anyhow::anyhow!("cannot tell who is calling"));
        let cook = || {
            Ok(Caller::Worker(Box::new(task(
                &home,
                "kitchen-i7",
                Role::Cook,
            ))))
        };
        // Its KR_TASK names a worker: the fact waits as that worker's proposal.
        let Ok(caller) = proposer(unplaced(), cook) else {
            unreachable!("the worker its KR_TASK names")
        };
        assert!(matches!(&caller, Caller::Worker(m) if m.id.as_str() == "kitchen-i7"));
        assert!(matches!(
            remember_in(&memory, &caller, "a fact", MemoryFile::Cook, NOW),
            Ok(Remembered::Proposed(_))
        ));
        assert!(decider(&caller).is_err());
        assert_eq!(memory.read(MemoryFile::Cook).unwrap_or_default(), "");
        // KR_TASK unset or naming a lead, or unknown: nothing is written.
        for named in [
            Ok(Caller::Owner),
            Ok(Caller::SousChef {
                project: "kitchen".into(),
            }),
            Err(anyhow::anyhow!("no task")),
        ] {
            let got = proposer(unplaced(), || named).map_err(|e| e.to_string());
            assert!(
                got.as_ref()
                    .is_err_and(|e| e.contains("cannot tell who is calling")),
                "{got:?}"
            );
        }
        // A placed caller is never second-guessed by KR_TASK.
        assert!(matches!(
            proposer(Ok(Caller::Owner), cook),
            Ok(Caller::Owner)
        ));
    }

    #[test]
    fn a_sous_chef_that_is_off_or_never_started_gets_nothing_typed() {
        let (_tmp, home, memory) = setup();
        let cook = Caller::Worker(Box::new(task(&home, "kitchen-i7", Role::Cook)));
        let Ok(Remembered::Proposed(p)) = remember_in(&memory, &cook, "x", MemoryFile::All, NOW)
        else {
            unreachable!("a proposal")
        };
        assert!(matches!(deliver(&home, "kitchen", &p), Ok(false)));
        sous(&home, "kitchen");
        // A record without a pane.
        assert!(matches!(deliver(&home, "kitchen", &p), Ok(false)));
        std::fs::write(home.root().join("sous/kitchen/off"), "")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(deliver(&home, "kitchen", &p), Ok(false)));
        // Undelivered: kept in its outbox, and still untold for the next start.
        assert!(
            home.root()
                .join(format!(
                    "sous/kitchen/outbox/proposal.{}.json",
                    p.id.as_str()
                ))
                .exists()
        );
        assert_eq!(
            untold_events(&home, "kitchen")
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![p.id.clone()]
        );
        mark_told_ids(&home, "kitchen", std::slice::from_ref(&p.id))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(untold_events(&home, "kitchen").is_empty());
    }

    #[test]
    fn a_linked_worktree_belongs_to_its_checkouts_project() {
        let (tmp, home, _) = setup();
        let main = tmp.path().join("kitchen");
        let wt = tmp.path().join("worktrees/add-thing");
        let git = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "tag.gpgsign=false",
                ])
                .args(args)
                .current_dir(dir)
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(ok, "git {args:?}");
        };
        std::fs::create_dir_all(&main).unwrap_or_else(|e| unreachable!("{e}"));
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "x",
                &wt.display().to_string(),
            ],
        );
        assert_eq!(
            project_of_dir(&home, &main).ok().as_deref(),
            Some("kitchen")
        );
        assert_eq!(project_of_dir(&home, &wt).ok().as_deref(), Some("kitchen"));
        // Briefs and the board resolve it the same way.
        assert_eq!(crate::workspace::project_of(&home, &wt), "kitchen");
        assert_eq!(
            crate::workspace::main_checkout(&wt),
            main.canonicalize().unwrap_or_default()
        );
        assert_eq!(crate::workspace::main_checkout(&main), main);
        assert!(project_of_dir(&home, &tmp.path().join("nowhere")).is_err());
    }

    #[test]
    fn an_unreadable_memory_is_said_in_the_brief_not_fatal() {
        let (_tmp, home, memory) = setup();
        std::fs::create_dir_all(memory.dir()).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(memory.path(MemoryFile::All), [0xff_u8, 0xfe])
            .unwrap_or_else(|e| unreachable!("{e}"));
        let text = for_project_brief(&home, "kitchen", MemoryFile::Cook).memory;
        assert!(
            text.starts_with("(This project's memory could not be read: "),
            "{text}"
        );
        let bad_name = for_project_brief(&home, ".hidden", MemoryFile::Cook).memory;
        assert!(bad_name.contains("is not a project name"), "{bad_name}");
        std::fs::remove_file(memory.path(MemoryFile::All)).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            for_project_brief(&home, "kitchen", MemoryFile::Cook),
            Notes::default()
        );
    }

    #[test]
    fn the_listing_names_a_damaged_proposal() {
        let (_tmp, _home, memory) = setup();
        let dir = memory.dir().join("proposals");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(dir.join("1.json"), "{half").unwrap_or_else(|e| unreachable!("{e}"));
        let text = list(&memory, None, true);
        assert_eq!(
            text,
            format!(
                "kitchen: no proposal waits\n\nTO REVIEW\n  damaged, not read: {}",
                dir.join("1.json").display()
            )
        );
    }

    /// The plain listing, as a pipe gets it, at [`NOW`].
    fn list(memory: &Memory, only: Option<MemoryFile>, proposals: bool) -> String {
        let look = Look::plain(NOW, "/nowhere");
        listing(&look, "kitchen", memory, only, proposals, false, "").unwrap_or_default()
    }

    #[test]
    fn an_unknown_kr_task_is_refused_not_trusted() {
        let (_tmp, home, _) = setup();
        for bad in ["ghost-sous", "ghost-board", "nobody", "issue-draft", "../x"] {
            assert!(Caller::of(&home, Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_owner_and_the_sous_chef_write_directly() {
        let (_tmp, _home, memory) = setup();
        let kept = remember_in(&memory, &Caller::Owner, "use just", MemoryFile::All, NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            kept,
            Remembered::Kept("- 2026-12-18 (owner): use just".into())
        );
        let sous = Caller::SousChef {
            project: "kitchen".into(),
        };
        remember_in(
            &memory,
            &sous,
            "ci mirrors just check",
            MemoryFile::Cook,
            NOW,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            memory.read(MemoryFile::Cook).unwrap_or_default(),
            "- 2026-12-18 (sous-chef): ci mirrors just check\n"
        );
        assert!(memory.proposals().unwrap_or_default().is_empty());
    }

    #[test]
    fn a_worker_only_proposes() {
        let (_tmp, home, memory) = setup();
        let cook = Caller::Worker(Box::new(task(&home, "kitchen-i7", Role::Cook)));
        let Ok(Remembered::Proposed(p)) =
            remember_in(&memory, &cook, "tests need KR_HOME", MemoryFile::Cook, NOW)
        else {
            unreachable!("a cook's fact must be a proposal")
        };
        assert_eq!(
            (
                p.task.as_str(),
                p.by_role.as_str(),
                p.role,
                p.text.as_str(),
                p.at.as_str()
            ),
            (
                "kitchen-i7",
                "cook",
                MemoryFile::Cook,
                "tests need KR_HOME",
                NOW
            )
        );
        assert_eq!(memory.read(MemoryFile::Cook).unwrap_or_default(), "");
        assert_eq!(
            proposal_event(&p),
            format!(
                "kitchn memory proposal {id} from kitchen-i7: tests need KR_HOME | for cook.md; keep it with: kitchn memory accept {id} (--edit \"<wording>\"), else: kitchn memory reject {id} --why \"<reason>\"",
                id = p.id
            )
        );
    }

    #[test]
    fn an_empty_fact_or_a_full_file_is_refused() {
        let (_tmp, home, _) = setup();
        assert!(
            remember_in(
                &Memory::new(&home, "kitchen", 4096).unwrap_or_else(|e| unreachable!("{e}")),
                &Caller::Owner,
                "  ",
                MemoryFile::All,
                NOW
            )
            .is_err()
        );
        let small = Memory::new(&home, "kitchen", 20).unwrap_or_else(|e| unreachable!("{e}"));
        let full = remember_in(&small, &Caller::Owner, "a long fact", MemoryFile::All, NOW);
        assert!(full.is_err_and(|e| e.to_string().contains("prune")));
    }

    #[test]
    fn only_the_sous_chef_or_the_owner_decides() {
        let (_tmp, home, _) = setup();
        assert_eq!(decider(&Caller::Owner).ok(), Some("owner"));
        assert_eq!(
            decider(&Caller::SousChef {
                project: "k".into()
            })
            .ok(),
            Some("sous-chef")
        );
        let cook = Caller::Worker(Box::new(task(&home, "kitchen-i7", Role::Cook)));
        assert!(decider(&cook).is_err());
    }

    #[test]
    fn the_listing_shows_files_and_proposals() {
        let (_tmp, home, memory) = setup();
        memory
            .append(MemoryFile::All, "- a")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let cook = Caller::Worker(Box::new(task(&home, "kitchen-i7", Role::Cook)));
        remember_in(&memory, &cook, "b", MemoryFile::Cook, NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let all = list(&memory, None, false);
        let id = memory
            .proposals()
            .unwrap_or_default()
            .first()
            .map(|p| p.id.to_string())
            .unwrap_or_default();
        let fact = find_kept(&memory, None, "a")
            .map(|k| k.id())
            .unwrap_or_default();
        assert_eq!(
            all,
            format!(
                "kitchen remembers 1 fact · 1 proposal waits for a decision\n\
                 \n\
                 TO REVIEW\n  {id}  cook.md  from kitchen-i7 (cook)  now  b\n\
                 \n\
                 ALL.MD  4 / 4096 B\n  {fact}  a\n\
                 \n\
                 empty: cook.md · inspector.md · expediter.md · commis.md · gardener.md · sous.md\n\
                 \n\
                 next: kitchn memory accept {id}   (or kitchn memory reject {id} --why \"<reason>\")"
            )
        );
        assert_eq!(
            list(&memory, Some(MemoryFile::Inspector), false),
            "kitchen remembers 0 facts · no proposal waits\n\nempty: inspector.md"
        );
        assert_eq!(
            list(&memory, Some(MemoryFile::Inspector), true),
            "kitchen: no proposal waits"
        );
    }

    /// A house with three facts, two of them about the build.
    fn remembering() -> (tempfile::TempDir, Home, Memory) {
        let (tmp, home, memory) = setup();
        for (file, line) in [
            (MemoryFile::All, "- 2026-12-02 (owner): Run just check"),
            (
                MemoryFile::Cook,
                "- 2026-12-03 (owner): run just check first",
            ),
            (MemoryFile::Cook, "- 2026-12-04 (owner): prices are cents"),
            // Remembered twice.
            (MemoryFile::Cook, "- 2026-12-04 (owner): prices are cents"),
        ] {
            memory
                .append(file, line)
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        (tmp, home, memory)
    }

    #[test]
    fn a_fact_is_forgotten_by_its_id_or_its_text() {
        let (_tmp, _home, memory) = remembering();
        let sous = Caller::SousChef {
            project: "kitchen".into(),
        };
        // Some of its text, in any case.
        let gone =
            forget_in(&memory, &sous, None, "PRICES  are").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(gone.file, MemoryFile::Cook);
        assert_eq!(gone.line, "- 2026-12-04 (owner): prices are cents");
        assert_eq!(
            memory.read(MemoryFile::Cook).unwrap_or_default(),
            "- 2026-12-03 (owner): run just check first\n"
        );
        // The id the list shows.
        let shown = list(&memory, Some(MemoryFile::Cook), false);
        let id = shown
            .lines()
            .find(|l| l.contains("just check first"))
            .and_then(|l| l.split_whitespace().next())
            .unwrap_or_default()
            .to_owned();
        assert_eq!(id.len(), 6, "{shown}");
        forget_in(&memory, &Caller::Owner, None, &id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(memory.read(MemoryFile::Cook).unwrap_or_default(), "");
        assert_eq!(
            memory.read(MemoryFile::All).unwrap_or_default(),
            "- 2026-12-02 (owner): Run just check\n"
        );
    }

    #[test]
    fn text_that_names_several_facts_is_refused_with_their_ids() {
        let (_tmp, _home, memory) = remembering();
        let err = |only, typed| {
            find_kept(&memory, only, typed)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
        };
        let both = err(None, "just");
        assert!(both.contains("names 2 facts"), "{both}");
        for file in [
            "in all.md: Run just check",
            "in cook.md: run just check first",
        ] {
            assert!(both.contains(file), "{both}");
        }
        // One file, or the whole of one fact, singles it out.
        assert!(find_kept(&memory, Some(MemoryFile::Cook), "just").is_ok());
        assert_eq!(
            find_kept(&memory, None, "run just check")
                .ok()
                .map(|k| k.file),
            Some(MemoryFile::All)
        );
        assert!(err(None, "no such").contains("no kept fact"));
        assert!(err(Some(MemoryFile::Sous), "just").contains("in sous.md"));
        assert!(err(None, "  ").contains("say which fact"));
        // A date or a source is no part of a fact.
        assert!(err(None, "2026-12-02").contains("no kept fact"));
    }

    #[test]
    fn a_worker_forgets_nothing() {
        let (_tmp, home, memory) = remembering();
        let cook = Caller::Worker(Box::new(task(&home, "kitchen-i7", Role::Cook)));
        let err = forget_in(&memory, &cook, None, "prices").err();
        assert!(err.is_some_and(|e| e.to_string().contains("kitchen-i7 cannot forget")),);
        assert!(
            memory
                .read(MemoryFile::Cook)
                .unwrap_or_default()
                .contains("prices are cents")
        );
    }

    #[test]
    fn a_bullet_reads_as_date_source_and_fact() {
        assert_eq!(
            entry_parts("- 2026-12-02 (owner): run just check (all of it): first"),
            ("2026-12-02", "owner", "run just check (all of it): first")
        );
        assert_eq!(entry_parts("- a"), ("", "", "a"));
        assert_eq!(entry_parts("- today (x) y"), ("", "", "today (x) y"));
    }

    #[test]
    fn a_terminal_cuts_long_facts_and_a_pipe_keeps_them_whole() {
        let (_tmp, _home, memory) = setup();
        let fact = "a fact long enough to need cutting on a narrow terminal";
        memory
            .append(MemoryFile::All, &format!("- 2026-12-02 (owner): {fact}"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(list(&memory, Some(MemoryFile::All), false).contains(fact));
        let narrow = Look {
            width: Some(48),
            ..Look::plain(NOW, "/nowhere")
        };
        let cut = listing(
            &narrow,
            "kitchen",
            &memory,
            Some(MemoryFile::All),
            false,
            false,
            "",
        )
        .unwrap_or_default();
        assert!(
            cut.contains("  2026-12-02  owner  a fact long enough…"),
            "{cut}"
        );
    }

    #[test]
    fn nothing_is_written_under_the_repository() {
        let (_tmp, home, _) = setup();
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let repo = tmp.path().join("kitchen");
        std::fs::create_dir_all(&repo).unwrap_or_else(|e| unreachable!("{e}"));
        let mut meta = task(&home, "kitchen-i7", Role::Cook);
        meta.root.clone_from(&repo);
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let memory = Memory::new(&home, &crate::workspace::project_of(&home, &repo), 4096)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let worker = Caller::Worker(Box::new(meta));
        let Ok(Remembered::Proposed(p)) = remember_in(&memory, &worker, "x", MemoryFile::All, NOW)
        else {
            unreachable!("a proposal")
        };
        memory
            .accept(&p.id, None, "owner", NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        remember_in(&memory, &Caller::Owner, "y", MemoryFile::Sous, NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(memory.dir().starts_with(home.root().join("projects")));
        let left: Vec<_> = std::fs::read_dir(&repo)
            .map(|d| d.filter_map(std::result::Result::ok).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "the repository is untouched: {left:?}");
    }

    #[test]
    fn a_proposal_is_named_by_its_id_or_a_unique_end_of_it() {
        let id = |s: &str| ProposalId::new(s).unwrap_or_else(|e| unreachable!("{e}"));
        let ids = [id("20261218-143000-3fa2c1"), id("20261218-143000-b07ec1")];
        let picked = |typed: &str| pick(&ids, typed).map(|i| i.to_string());
        assert_eq!(
            picked("20261218-143000-3fa2c1").ok().as_deref(),
            Some("20261218-143000-3fa2c1")
        );
        assert_eq!(
            picked("3fa2c1").ok().as_deref(),
            Some("20261218-143000-3fa2c1")
        );
        assert_eq!(
            picked("b07ec1").ok().as_deref(),
            Some("20261218-143000-b07ec1")
        );
        // An end both share is refused, naming both.
        assert_eq!(
            picked("c1").err().map(|e| e.to_string()).as_deref(),
            Some(
                "c1 ends several proposals' ids: 20261218-143000-3fa2c1, \
                 20261218-143000-b07ec1; give more of the id"
            )
        );
        // Not an id at all.
        assert!(picked("xyz").is_err());
        // An end no pending id has is passed on, for the lookup to refuse.
        assert_eq!(picked("abcdef").ok().as_deref(), Some("abcdef"));
    }

    #[test]
    fn accepting_by_a_short_id_keeps_the_fact() {
        let (_tmp, home, memory) = setup();
        let cook = Caller::Worker(Box::new(task(&home, "kitchen-i7", Role::Cook)));
        remember_in(&memory, &cook, "a fact", MemoryFile::Cook, NOW)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let full = memory
            .proposals()
            .unwrap_or_default()
            .first()
            .map(|p| p.id.to_string())
            .unwrap_or_default();
        let short = full.rsplit('-').next().unwrap_or_default();
        assert_eq!(
            resolve(&memory, short).ok().map(|i| i.to_string()),
            Some(full)
        );
    }
}
