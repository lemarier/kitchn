//! `kitchn remember` and `kitchn memory`: facts a project's stations learn,
//! kept in the house (never the repository) and put into every brief.
//!
//! The owner and the sous-chef write facts directly; any other worker's fact
//! becomes a proposal its sous-chef accepts or rejects.

use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Config, Fact, Home, Memory, MemoryFile, Notes, Proposal, ProposalId, TaskId, TaskMeta,
    entry_line,
};

use crate::util::now_utc;

/// Who runs a memory command, from `KR_TASK`.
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

/// `kitchn remember`.
pub fn run_remember(text: &str, file: MemoryFile, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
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
            if deliver(&home, &project, &memory, &p)? {
                println!(
                    "proposed to the sous-chef as {} (for {}); carry on, it decides.",
                    p.id,
                    file.file_name()
                );
            } else {
                println!(
                    "saved as proposal {} (for {}), but {project}'s sous-chef is not running: it waits on the board's Memory tab until the sous-chef or the owner decides. Carry on.",
                    p.id,
                    file.file_name()
                );
            }
        }
    }
    Ok(())
}

/// Types `line` into `project`'s sous-chef when this house's record names
/// a live pane for it; false (the proposal stays pending) when it is off,
/// never started, or closed. Never opens a tab: a proposal is no reason to
/// start a sous-chef, and the pane comes from this house's own record.
fn deliver(home: &Home, project: &str, memory: &Memory, p: &Proposal) -> Result<bool> {
    if !tell_if_open(home, project, &proposal_event(p))? {
        return Ok(false);
    }
    memory.mark_told(std::slice::from_ref(&p.id))?;
    Ok(true)
}

/// Types `line` into `project`'s sous-chef through the same guard as the
/// update notes ([`crate::changes::ready_pane`]); false when it is off,
/// never started, closed, held by another kitchn, or its opening message
/// is not yet seen received. Never opens a tab.
///
/// # Errors
/// When the lock or Rex fails, or Rex refuses the line.
pub fn tell_if_open(home: &Home, project: &str, line: &str) -> Result<bool> {
    let sous = crate::sous::Sous::new(home, project);
    let rex = kitchn_core::RexCli::from_env();
    let Some(pane) = crate::changes::ready_pane(home, &rex, &sous)? else {
        return Ok(false);
    };
    rex.send_line(&pane.block, line)?;
    Ok(true)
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

/// Records that `project`'s sous-chef was told about `untold`.
///
/// # Errors
/// When the ledger cannot be written.
pub fn mark_told(home: &Home, project: &str, untold: &[(ProposalId, String)]) -> Result<()> {
    let ids: Vec<ProposalId> = untold.iter().map(|(id, _)| id.clone()).collect();
    Ok(open(home, project)?.mark_told(&ids)?)
}

/// A starting sous-chef's first message: `first`, then the untold
/// proposals' lines.
#[must_use]
pub fn first_with(first: Option<&str>, untold: &[(ProposalId, String)]) -> Option<String> {
    let lines: Vec<&str> = first
        .into_iter()
        .chain(untold.iter().map(|(_, l)| l.as_str()))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Types the untold proposals into a running sous-chef's pane, then marks
/// them told.
///
/// # Errors
/// When Rex refuses a line or the ledger cannot be written.
pub fn send_untold(
    home: &Home,
    project: &str,
    rex: &kitchn_core::RexCli,
    block: Option<&kitchn_core::BlockId>,
    untold: &[(ProposalId, String)],
) -> Result<()> {
    let Some(block) = block.filter(|_| !untold.is_empty()) else {
        return Ok(());
    };
    for (_, line) in untold {
        rex.send_line(block, line)?;
    }
    mark_told(home, project, untold)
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

/// `kitchn memory accept`.
pub fn run_accept(id: &str, edit: Option<&str>, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    let by = decider(&caller)?;
    let memory = open(&home, &project(&home, &caller, dir)?)?;
    let id = ProposalId::new(id)?;
    let p = memory.proposal(&id)?;
    let edit = edit.map(Fact::new).transpose()?;
    let line = memory.accept(&id, edit, by, &now_utc())?;
    note_proposer(&home, &p, &format!("memory {id} accepted by {by}"));
    println!("kept in {}: {line}", p.role.file_name());
    Ok(())
}

/// `kitchn memory reject`.
pub fn run_reject(id: &str, why: Option<&str>, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    let by = decider(&caller)?;
    let memory = open(&home, &project(&home, &caller, dir)?)?;
    let p = memory.reject(&ProposalId::new(id)?)?;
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

/// What `kitchn memory list` prints.
///
/// # Errors
/// When a file or the proposals cannot be read.
pub fn listing(memory: &Memory, only: Option<MemoryFile>, proposals: bool) -> Result<String> {
    let mut out = Vec::new();
    if !proposals {
        for f in memory.files()? {
            if only.is_some_and(|o| o != f.file) {
                continue;
            }
            let over = if f.bytes > memory.cap() {
                "  OVER THE CAP: prune it"
            } else {
                ""
            };
            out.push(format!(
                "{} ({} of {} bytes){over}",
                f.file.file_name(),
                f.bytes,
                memory.cap()
            ));
            out.extend(f.entries.iter().map(|e| format!("  {e}")));
        }
    }
    let pending: Vec<Proposal> = memory
        .proposals()?
        .into_iter()
        .filter(|p| only.is_none_or(|o| o == p.role))
        .collect();
    let damaged = memory.damaged_proposals();
    if proposals || !pending.is_empty() || !damaged.is_empty() {
        out.push(format!("proposals ({})", pending.len()));
        out.extend(pending.iter().map(|p| {
            format!(
                "  {} from {} ({}) for {}: {}",
                p.id,
                p.task,
                p.by_role,
                p.role.file_name(),
                p.text.as_str()
            )
        }));
        out.extend(
            damaged
                .iter()
                .map(|d| format!("  damaged, not read: {}", d.display())),
        );
    }
    Ok(out.join("\n"))
}

/// `kitchn memory list`.
pub fn run_list(only: Option<MemoryFile>, proposals: bool, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let caller = Caller::of(&home, std::env::var("KR_TASK").ok().as_deref())?;
    let project = project(&home, &caller, dir)?;
    let memory = open(&home, &project)?;
    println!("{project}: {}", memory.dir().display());
    println!("{}", listing(&memory, only, proposals)?);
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
    fn a_sous_chef_that_is_off_or_never_started_gets_nothing_typed() {
        let (_tmp, home, memory) = setup();
        let cook = Caller::Worker(Box::new(task(&home, "kitchen-i7", Role::Cook)));
        let Ok(Remembered::Proposed(p)) = remember_in(&memory, &cook, "x", MemoryFile::All, NOW)
        else {
            unreachable!("a proposal")
        };
        assert!(matches!(deliver(&home, "kitchen", &memory, &p), Ok(false)));
        sous(&home, "kitchen");
        // A record without a pane.
        assert!(matches!(deliver(&home, "kitchen", &memory, &p), Ok(false)));
        std::fs::write(home.root().join("sous/kitchen/off"), "")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(deliver(&home, "kitchen", &memory, &p), Ok(false)));
        // Undelivered, so the next start replays it.
        assert_eq!(
            untold_events(&home, "kitchen")
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![p.id.clone()]
        );
        let untold = untold_events(&home, "kitchen");
        assert_eq!(
            first_with(Some("events"), &untold),
            Some(format!("events\n{}", proposal_event(&p)))
        );
        assert_eq!(first_with(None, &[]), None);
        mark_told(&home, "kitchen", &untold).unwrap_or_else(|e| unreachable!("{e}"));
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
        let text = listing(&memory, None, true).unwrap_or_default();
        assert!(
            text.ends_with(&format!(
                "proposals (0)\n  damaged, not read: {}",
                dir.join("1.json").display()
            )),
            "{text}"
        );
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
        let all = listing(&memory, None, false).unwrap_or_default();
        assert!(
            all.starts_with("all.md (4 of 4096 bytes)\n  - a\ncook.md (0 of 4096 bytes)\n"),
            "{all}"
        );
        let id = memory
            .proposals()
            .unwrap_or_default()
            .first()
            .map(|p| p.id.to_string())
            .unwrap_or_default();
        assert!(
            all.ends_with(&format!(
                "proposals (1)\n  {id} from kitchen-i7 (cook) for cook.md: b"
            )),
            "{all}"
        );
        assert_eq!(
            listing(&memory, Some(MemoryFile::Inspector), false).unwrap_or_default(),
            "inspector.md (0 of 4096 bytes)"
        );
        assert_eq!(
            listing(&memory, Some(MemoryFile::Inspector), true).unwrap_or_default(),
            "proposals (0)"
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
}
