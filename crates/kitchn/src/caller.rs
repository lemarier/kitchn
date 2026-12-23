//! Who runs a kitchn command: the owner, a sous-chef, or a worker. Where
//! the caller runs decides, whatever `KR_TASK` says, so a worker cannot
//! pass for the owner by unsetting it: first its parent processes (a
//! descendant of a task's pane program is that task's, even with its
//! environment cleared), then its pane (`REX_BLOCK`: a task's pane, or any
//! pane of a task's tab). Only a caller in no task's pane counts as the
//! owner, or as a sous-chef in a sous-chef's pane.
//!
//! Pausing, resuming, priorities and `--now` are the owner's and the
//! sous-chef's alone ([`require_lead`]).

use std::collections::BTreeSet;
use std::fs;

use anyhow::{Context, Result, bail};
use kitchn_core::{BlockId, Home, RexCli, Standing, TaskId, TaskMeta};

/// Who runs a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// No task's pane: the owner's shell, the palette, the watcher.
    Owner,
    /// A sous-chef's pane, or its board's.
    Sous,
    /// A worker: the task whose pane or tab it runs in, or its `KR_TASK`.
    Worker(String),
}

/// A pane and tab a task or a sous-chef holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    /// The pane.
    pub block: Option<String>,
    /// Its tab.
    pub window: Option<String>,
    /// The process the pane started.
    pub pid: Option<u32>,
}

/// What the caller is, from where it runs: its `lineage` (itself, then its
/// parent processes), its pane and tab, its `KR_TASK`, the open tasks'
/// panes (by id) and the sous-chefs' panes.
#[must_use]
pub fn decide(
    kr_task: Option<&str>,
    lineage: &[u32],
    here: &Place,
    tasks: &[(String, Place)],
    sous: &[Place],
) -> Caller {
    let under = |p: &Place| p.pid.is_some_and(|pid| lineage.contains(&pid));
    if let Some((id, _)) = tasks.iter().find(|(_, p)| under(p)) {
        return Caller::Worker(id.clone());
    }
    let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
    if let Some((id, _)) = tasks.iter().find(|(_, p)| same(&p.block, &here.block)) {
        return Caller::Worker(id.clone());
    }
    let in_sous = sous
        .iter()
        .any(|s| under(s) || same(&s.block, &here.block) || same(&s.window, &here.window));
    if !in_sous && let Some((id, _)) = tasks.iter().find(|(_, p)| same(&p.window, &here.window)) {
        return Caller::Worker(id.clone());
    }
    match kr_task.filter(|t| !t.is_empty()) {
        Some(t) if !(t.ends_with("-sous") || t.ends_with("-board")) => Caller::Worker(t.to_owned()),
        Some(_) => Caller::Sous,
        None if in_sous => Caller::Sous,
        None => Caller::Owner,
    }
}

/// The process a pane started, when Rex says; see [`identify`] for a
/// task's pane of which it knows nothing.
fn pane_pid(rex: &RexCli, block: Option<&BlockId>) -> Option<u32> {
    let p = rex.pane_process(block?).ok()??;
    p.child.map(|c| c.pid)
}

/// Every sous-chef's pane, board and tab.
fn sous_places(home: &Home, rex: &RexCli) -> Vec<Place> {
    let Ok(dirs) = fs::read_dir(home.root().join("sous")) else {
        return Vec::new();
    };
    dirs.filter_map(std::result::Result::ok)
        .filter_map(|d| d.file_name().to_str().map(str::to_owned))
        .filter_map(|n| crate::sous::Sous::new(home, &n).meta())
        .flat_map(|m| {
            let window = m.window.clone();
            [m.block, m.board_block]
                .into_iter()
                .flatten()
                .map(move |b| Place {
                    block: Some(b.as_str().to_owned()),
                    window: window.clone(),
                    pid: pane_pid(rex, Some(&b)),
                })
        })
        .collect()
}

/// The panes, tabs and pane programs of the tasks not released, by id. One
/// marked done counts too: its agent may still run there. Then the panes
/// this server does not have and kitchn has no record of.
fn task_places(rex: &RexCli, open: &[TaskMeta]) -> (Vec<(String, Place)>, BTreeSet<String>) {
    let mut unrecorded = BTreeSet::new();
    let places = open
        .iter()
        .map(|m| {
            let block = m.block.as_ref().map(|b| b.as_str().to_owned());
            let runs = m.block.as_ref().map(|b| rex.pane_process(b));
            if let Some(Err(kitchn_core::Error::PaneUnrecorded { .. })) = &runs {
                unrecorded.extend(block.clone());
            }
            let pid = runs
                .and_then(|r| r.ok().flatten())
                .and_then(|p| p.child.map(|c| c.pid));
            let window = m.window.clone();
            (m.id.to_string(), Place { block, window, pid })
        })
        .collect();
    (places, unrecorded)
}

/// `tasks` with every process `started` in their panes, given as pairs of
/// pane and process.
fn with_started(tasks: &mut Vec<(String, Place)>, started: &[(String, u32)]) {
    let more: Vec<(String, Place)> = started
        .iter()
        .flat_map(|(block, pid)| {
            tasks
                .iter()
                .filter(move |(_, p)| p.block.as_ref() == Some(block))
                .map(|(id, p)| {
                    let place = Place {
                        pid: Some(*pid),
                        ..p.clone()
                    };
                    (id.clone(), place)
                })
        })
        .collect();
    tasks.extend(more);
}

/// Who runs this process, from its parent processes, `REX_BLOCK` (its tab
/// asked of Rex) and `KR_TASK`.
///
/// # Errors
/// When the tasks or this process's parents cannot be read, or the caller
/// looks like no worker while a task's record is unreadable, or the system
/// does not show what runs in a task's pane on a server kitchn does not know
/// of: it may be that task's.
pub fn identify(home: &Home) -> Result<Caller> {
    let rex = RexCli::from_env();
    let var = |k| std::env::var(k).ok().filter(|v: &String| !v.is_empty());
    let block = var("REX_BLOCK").and_then(|b| BlockId::new(&b).ok());
    let window = block.as_ref().and_then(|b| rex.window_of(b).ok().flatten());
    let here = Place {
        block: block.map(|b| b.as_str().to_owned()),
        window,
        pid: None,
    };
    let (open, unreadable) = home.open_tasks()?;
    let (mut tasks, unrecorded) = task_places(&rex, &open);
    let started = if unrecorded.is_empty() {
        Some(Vec::new())
    } else {
        started_in(&unrecorded)
    };
    with_started(&mut tasks, started.as_deref().unwrap_or_default());
    let caller = decide(
        var("KR_TASK").as_deref(),
        &crate::procs::my_lineage()?,
        &here,
        &tasks,
        &sous_places(home, &rex),
    );
    match caller {
        Caller::Worker(_) => {}
        Caller::Owner | Caller::Sous => {
            all_read(&unreadable)?;
            if started.is_none() {
                return Err(unseen(&unrecorded));
            }
        }
    }
    Ok(caller)
}

/// Refuses when a task's record is unreadable: its worker may be the caller,
/// and nothing else would tell.
fn all_read(unreadable: &[kitchn_core::Error]) -> Result<()> {
    unreadable.first().map_or(Ok(()), |e| Err(unknown(e)))
}

/// Why kitchn takes nobody for the owner while the record `e` names cannot
/// be read. One message, since only a chain's ends are printed.
fn unknown(e: &dyn std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!(
        "cannot tell who is calling: a record that may be the caller's \
         cannot be read: {e:#}"
    )
}

/// Who gives an answer as the owner's. Finer than [`Caller`]: a board and
/// the sous-chef beside it share a tab, and only the board is the owner's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seat {
    /// The owner's own terminal: under or in no pane kitchn started.
    Owner,
    /// The board of this project.
    Board(String),
    /// The sous-chef of this project, or a pane split beside it.
    Sous(String),
    /// A worker: the task whose pane or tab it runs in, or its `KR_TASK`.
    Worker(String),
}

impl Seat {
    /// The `KR_TASK` kitchn gave this seat; `None` for the owner's terminal.
    #[must_use]
    pub fn task(&self) -> Option<String> {
        match self {
            Self::Owner => None,
            Self::Board(p) => Some(format!("{p}-board")),
            Self::Sous(p) => Some(format!("{p}-sous")),
            Self::Worker(t) => Some(t.clone()),
        }
    }
}

/// A sous-chef's or a board's seat that only the caller's environment
/// claims: its `KR_TASK`, its `REX_BLOCK` or the tab that pane is in. Any
/// process can set those, so only a process started in that pane gives the
/// seat: the caller itself (a board is its pane's program) or a parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unconfirmed(pub Seat);

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let whose = match &self.0 {
            Seat::Board(p) => format!("{p}'s board"),
            Seat::Sous(p) => format!("{p}'s sous-chef"),
            Seat::Worker(t) => t.clone(),
            Seat::Owner => "the owner".to_owned(),
        };
        write!(
            f,
            "cannot tell who is calling: only its environment (KR_TASK or REX_BLOCK) \
             says this process is {whose}'s, and neither it nor a parent of it was \
             started in their panes; nothing changed"
        )
    }
}

impl std::error::Error for Unconfirmed {}

/// Which seat a caller has. A process started in a pane kitchn started gives
/// that pane's seat when it is in `lineage` (the caller, then its parents,
/// nearest first). Without one, its pane and tab, then its
/// `KR_TASK`, can name a worker's seat, which grants nothing, but never a
/// sous-chef's or a board's. `seats` are the panes kitchn started, each
/// with the seat it gives.
///
/// # Errors
/// When the pane, tab or `KR_TASK` alone names a sous-chef's or a board's
/// seat ([`Unconfirmed`]): a worker's process detached from its pane would
/// otherwise pass for one by setting them.
pub fn seat(
    kr_task: Option<&str>,
    lineage: &[u32],
    here: &Place,
    seats: &[(Seat, Place)],
) -> std::result::Result<Seat, Unconfirmed> {
    let find = |on: &dyn Fn(&Place) -> bool| seats.iter().find(|(_, p)| on(p));
    // Process 1 is everyone's ancestor.
    let under = |p: &Place| p.pid.is_some_and(|pid| pid > 1 && lineage.contains(&pid));
    if let Some((seat, _)) = find(&under) {
        return Ok(seat.clone());
    }
    let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
    // A pane split in a tab kitchn opened is an agent's, never the owner's.
    let claimed = find(&|p| same(&p.block, &here.block))
        .or_else(|| find(&|p| same(&p.window, &here.window)))
        .map(|(seat, _)| seat.clone())
        .or_else(|| {
            kr_task.filter(|t| !t.is_empty()).map(|t| {
                match (t.strip_suffix("-sous"), t.strip_suffix("-board")) {
                    (Some(p), _) => Seat::Sous(p.to_owned()),
                    (None, Some(p)) => Seat::Board(p.to_owned()),
                    (None, None) => Seat::Worker(t.to_owned()),
                }
            })
        });
    match claimed {
        None => Ok(Seat::Owner),
        Some(worker @ Seat::Worker(_)) => Ok(worker),
        Some(lead @ (Seat::Board(_) | Seat::Sous(_) | Seat::Owner)) => Err(Unconfirmed(lead)),
    }
}

/// The panes kitchn started that are still there, with the seat each gives.
///
/// # Errors
/// When a task's or a sous-chef's record cannot be read, or Rex does not say
/// what a pane runs: a caller with its environment cleared is known by that
/// alone. A pane from before kitchn kept their servers, which may be on one
/// it does not know of, is no error while the system says what was started
/// in it.
fn seats(home: &Home, rex: &RexCli) -> Result<Vec<(Seat, Place)>> {
    let (open, unreadable) = home.open_tasks()?;
    all_read(&unreadable)?;
    // A task marked done keeps its agent until its pane closes.
    let mut panes: Vec<(Seat, BlockId, Option<String>)> = open
        .into_iter()
        .filter_map(|m| Some((Seat::Worker(m.id.to_string()), m.block?, m.window)))
        .collect();
    let dir = home.root().join("sous");
    let names = match fs::read_dir(&dir) {
        Ok(names) => names.collect::<std::io::Result<Vec<_>>>(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
    .with_context(|| format!("reading {}", dir.display()))?;
    for name in names {
        let Some(m) = name
            .file_name()
            .to_str()
            .map(|n| crate::sous::Sous::new(home, n).meta_checked())
            .transpose()
            .map_err(|e| unknown(&e))?
            .flatten()
        else {
            continue;
        };
        if let Some(b) = m.block {
            panes.push((Seat::Sous(m.name.clone()), b, m.window.clone()));
        }
        if let Some(b) = m.board_block {
            panes.push((Seat::Board(m.name), b, m.window));
        }
    }
    // Only a pane that is still there can hold the caller: Rex is asked
    // what runs in those alone, not in every pane a task ever recorded. Its
    // list is one server's: a pane on another is asked about there.
    let live = if panes.is_empty() {
        BTreeSet::new()
    } else {
        rex.live_blocks()
            .context("cannot tell who is calling: Rex does not list its panes; nothing changed")?
    };
    let mut seats = Vec::with_capacity(panes.len());
    let mut unrecorded = Vec::new();
    for (seat, block, window) in panes {
        match rex.standing(&block, &live).map_err(|e| unknown(&e))? {
            Standing::Ask => {}
            Standing::Gone => continue,
            Standing::Unrecorded => {
                unrecorded.push((seat, block.as_str().to_owned(), window));
                continue;
            }
        }
        let runs = match rex.pane_process(&block) {
            // Closed since it was listed, with no record to say so.
            Err(kitchn_core::Error::PaneUnrecorded { .. }) => {
                unrecorded.push((seat, block.as_str().to_owned(), window));
                continue;
            }
            runs => runs.with_context(|| {
                format!(
                    "cannot tell who is calling: Rex does not say what runs in {}; nothing changed",
                    block.as_str()
                )
            })?,
        };
        // Gone: nothing runs in it.
        if let Some(p) = runs {
            seats.push((
                seat,
                Place {
                    block: Some(block.as_str().to_owned()),
                    window,
                    pid: p.child.map(|c| c.pid),
                },
            ));
        }
    }
    if !unrecorded.is_empty() {
        let blocks = unrecorded.iter().map(|(_, b, _)| b.clone()).collect();
        let started = started_in(&blocks).ok_or_else(|| unseen(&blocks))?;
        seats.extend(unrecorded_seats(unrecorded, &started));
    }
    Ok(seats)
}

/// The processes started in `blocks`, when the system shows any. The
/// programs whose environment it hides are no agents: an owner's own shell
/// is one on macOS, so they keep nobody from being the owner.
fn started_in(blocks: &BTreeSet<String>) -> Option<Vec<(String, u32)>> {
    crate::proc_env::started_in(blocks, &BTreeSet::new()).map(|scan| scan.started)
}

/// Why nobody is taken for the owner while the processes started in
/// `blocks` cannot be told: the caller may be one.
fn unseen(blocks: &BTreeSet<String>) -> anyhow::Error {
    let some = blocks.first().map_or("a pane", String::as_str);
    anyhow::anyhow!(
        "cannot tell who is calling: kitchn has no record of the Rex server {some} is on, \
         and the system does not show which processes were started in it; nothing changed"
    )
}

/// The seats of panes no Rex server kitchn knows of has: each by its pane
/// and tab, and by every process `started` in it, given as pairs of pane and
/// process.
fn unrecorded_seats(
    panes: Vec<(Seat, String, Option<String>)>,
    started: &[(String, u32)],
) -> Vec<(Seat, Place)> {
    panes
        .into_iter()
        .flat_map(|(seat, block, window)| {
            let pids = started
                .iter()
                .filter(|(b, _)| *b == block)
                .map(|(_, pid)| Some(*pid));
            std::iter::once(None)
                .chain(pids)
                .map(|pid| {
                    let place = Place {
                        block: Some(block.clone()),
                        window: window.clone(),
                        pid,
                    };
                    (seat.clone(), place)
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Which seat this process has ([`seat`]).
///
/// # Errors
/// When kitchn cannot tell: the tasks, this process's parents or a pane's
/// process cannot be read.
pub fn my_seat(home: &Home, rex: &RexCli) -> Result<Seat> {
    let block = crate::board_keep::own_block();
    let window = match &block {
        Some(b) => rex
            .window_of(b)
            .context("cannot tell who is calling: Rex does not say which tab this is")?,
        None => None,
    };
    let here = Place {
        block: block.map(|b| b.as_str().to_owned()),
        window,
        pid: None,
    };
    Ok(seat(
        std::env::var("KR_TASK").ok().as_deref(),
        &crate::procs::my_lineage()?,
        &here,
        &seats(home, rex)?,
    )?)
}

/// Refuses a worker: `what` is the owner's and the sous-chef's.
///
/// # Errors
/// When `caller` is a worker.
pub fn lead_only(caller: &Caller, what: &str) -> Result<()> {
    match caller {
        Caller::Owner | Caller::Sous => Ok(()),
        Caller::Worker(t) => bail!("{what} is for the owner and the sous-chef; {t} cannot"),
    }
}

/// [`lead_only`] for this process's caller.
///
/// # Errors
/// When the caller is a worker or cannot be told.
pub fn require_lead(home: &Home, what: &str) -> Result<()> {
    lead_only(&identify(home)?, what)
}

/// A task id for a worker caller.
#[must_use]
pub fn task_of(caller: &Caller) -> Option<TaskId> {
    match caller {
        Caller::Worker(t) => TaskId::new(t).ok(),
        Caller::Owner | Caller::Sous => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(block: &str, window: &str) -> Place {
        Place {
            block: Some(block.into()),
            window: Some(window.into()),
            pid: None,
        }
    }

    fn with_pid(p: Place, pid: u32) -> Place {
        Place {
            pid: Some(pid),
            ..p
        }
    }

    fn tasks() -> Vec<(String, Place)> {
        vec![
            (
                "acme-i7".into(),
                with_pid(place("block:c7", "window:t7"), 700),
            ),
            (
                "acme-i8".into(),
                with_pid(place("block:c8", "window:t8"), 800),
            ),
        ]
    }

    fn sous() -> Vec<Place> {
        vec![
            with_pid(place("block:s1", "window:s"), 100),
            place("block:b1", "window:s"),
        ]
    }

    #[test]
    fn a_pane_on_no_known_server_still_gives_its_seat_and_never_the_owner_s() {
        let seats = unrecorded_seats(
            vec![
                (Seat::Worker("a".into()), "block:1".into(), None),
                (Seat::Worker("b".into()), "block:2".into(), None),
            ],
            &[("block:1".into(), 70), ("block:1".into(), 71)],
        );
        let who = |ancestors: &[u32], block: Option<&str>| {
            let here = Place {
                block: block.map(Into::into),
                ..Place::default()
            };
            seat(None, ancestors, &here, &seats).ok()
        };
        // Its environment cleared, a worker is known by its parents.
        assert_eq!(who(&[90, 71, 1], None), Some(Seat::Worker("a".into())));
        assert_eq!(
            who(&[90, 1], Some("block:2")),
            Some(Seat::Worker("b".into()))
        );
        assert_eq!(who(&[90, 1], Some("block:mine")), Some(Seat::Owner));
        assert_eq!(who(&[90, 1], None), Some(Seat::Owner));
    }

    #[test]
    fn a_worker_of_a_pane_on_no_known_server_is_known_by_what_started_there() {
        let mut tasks = vec![("a".to_owned(), place("block:1", "window:1"))];
        with_started(
            &mut tasks,
            &[("block:1".into(), 70), ("block:2".into(), 71)],
        );
        let who = |ancestors: &[u32]| decide(None, ancestors, &Place::default(), &tasks, &[]);
        assert_eq!(who(&[90, 70, 1]), Caller::Worker("a".into()));
        assert_eq!(who(&[90, 71, 1]), Caller::Owner);
    }

    /// No parent process of a pane's.
    const LOOSE: &[u32] = &[1];

    #[test]
    fn a_worker_without_kr_task_is_still_its_task() {
        // Its own pane.
        assert_eq!(
            decide(
                None,
                LOOSE,
                &place("block:c7", "window:t7"),
                &tasks(),
                &sous()
            ),
            Caller::Worker("acme-i7".into())
        );
        // A pane it split in its tab.
        assert_eq!(
            decide(
                None,
                LOOSE,
                &place("block:new", "window:t8"),
                &tasks(),
                &sous()
            ),
            Caller::Worker("acme-i8".into())
        );
        // Claiming to be the sous-chef from a worker's pane changes nothing.
        assert_eq!(
            decide(
                Some("acme-sous"),
                LOOSE,
                &place("block:c7", "window:t7"),
                &tasks(),
                &sous()
            ),
            Caller::Worker("acme-i7".into())
        );
    }

    #[test]
    fn only_a_caller_in_no_task_pane_is_the_owner() {
        assert_eq!(
            decide(None, LOOSE, &Place::default(), &tasks(), &sous()),
            Caller::Owner
        );
        assert_eq!(
            decide(
                None,
                LOOSE,
                &place("block:mine", "window:mine"),
                &tasks(),
                &sous()
            ),
            Caller::Owner
        );
        assert_eq!(
            decide(
                None,
                LOOSE,
                &place("block:s1", "window:s"),
                &tasks(),
                &sous()
            ),
            Caller::Sous
        );
        assert_eq!(
            decide(
                Some("acme-board"),
                LOOSE,
                &place("block:b1", "window:s"),
                &tasks(),
                &sous()
            ),
            Caller::Sous
        );
        // A worker's KR_TASK outside any pane still names a worker.
        assert_eq!(
            decide(Some("acme-i9"), LOOSE, &Place::default(), &tasks(), &sous()),
            Caller::Worker("acme-i9".into())
        );
        // A task with no pane recorded matches nothing.
        let bare = vec![("acme-i1".into(), Place::default())];
        assert_eq!(
            decide(None, LOOSE, &Place::default(), &bare, &[]),
            Caller::Owner
        );
    }

    #[test]
    fn a_worker_with_its_environment_cleared_is_known_by_its_parents() {
        // env -u KR_TASK -u REX_BLOCK kitchn pause …, run by acme-i7's agent.
        assert_eq!(
            decide(None, &[650, 700, 1], &Place::default(), &tasks(), &sous()),
            Caller::Worker("acme-i7".into())
        );
        // Its parents win over a sous-chef's KR_TASK and pane.
        assert_eq!(
            decide(
                Some("acme-sous"),
                &[700, 1],
                &place("block:s1", "window:s"),
                &tasks(),
                &sous()
            ),
            Caller::Worker("acme-i7".into())
        );
        // Under the sous-chef's pane program: the sous-chef.
        assert_eq!(
            decide(None, &[120, 100, 1], &Place::default(), &tasks(), &sous()),
            Caller::Sous
        );
    }

    fn seated() -> Vec<(Seat, Place)> {
        vec![
            (
                Seat::Worker("acme-i7".into()),
                with_pid(place("block:c7", "window:t7"), 700),
            ),
            (
                Seat::Sous("acme".into()),
                with_pid(place("block:s1", "window:s"), 100),
            ),
            (
                Seat::Board("acme".into()),
                with_pid(place("block:b1", "window:s"), 200),
            ),
            // A pane at a shell Rex names as process 1.
            (
                Seat::Worker("acme-i9".into()),
                with_pid(place("block:c9", "window:t9"), 1),
            ),
        ]
    }

    #[test]
    fn a_seat_is_known_by_parents_then_pane_then_kr_task() {
        let at = |task, parents: &[u32], here: &Place| seat(task, parents, here, &seated());
        let nowhere = Place::default();
        let worker = Ok(Seat::Worker("acme-i7".into()));
        // The environment cleared, or forged as the board's: parents decide.
        assert_eq!(at(None, &[650, 700, 1], &nowhere), worker);
        let forged = place("block:b1", "window:s");
        assert_eq!(at(Some("acme-board"), &[700, 1], &forged), worker);
        assert_eq!(
            at(Some("acme-board"), &[120, 100, 1], &forged),
            Ok(Seat::Sous("acme".into()))
        );
        assert_eq!(
            at(None, &[210, 200, 1], &nowhere),
            Ok(Seat::Board("acme".into()))
        );
        // No parent known: a worker's pane or tab, whatever KR_TASK says.
        assert_eq!(at(None, LOOSE, &place("block:c7", "window:t7")), worker);
        assert_eq!(
            at(Some("acme-board"), LOOSE, &place("block:c7", "x")),
            worker
        );
        assert_eq!(at(None, LOOSE, &place("block:n", "window:t7")), worker);
        // Neither: KR_TASK, and without one the owner's terminal.
        assert_eq!(
            at(Some("acme-i8"), LOOSE, &nowhere),
            Ok(Seat::Worker("acme-i8".into()))
        );
        assert_eq!(at(None, LOOSE, &nowhere), Ok(Seat::Owner));
        assert_eq!(at(Some(""), LOOSE, &nowhere), Ok(Seat::Owner));
        assert_eq!(
            at(None, LOOSE, &place("block:mine", "window:mine")),
            Ok(Seat::Owner)
        );
    }

    #[test]
    fn only_a_parent_process_gives_a_sous_chef_s_or_board_s_seat() {
        let board = Seat::Board("acme".into());
        let sous = Seat::Sous("acme".into());
        let nowhere = Place::default();
        // A worker's process detached from its pane, REX_BLOCK forged as a
        // live board's or sous-chef's pane, or as a pane in their tab.
        for (task, here, claimed) in [
            (None, place("block:b1", "window:s"), &board),
            (Some("acme-board"), place("block:b1", "window:s"), &board),
            (Some("acme-sous"), place("block:b1", "window:s"), &board),
            (None, place("block:s1", "window:s"), &sous),
            (None, place("block:n", "window:s"), &sous),
            // REX_BLOCK cleared, KR_TASK forged.
            (Some("acme-board"), nowhere.clone(), &board),
            (Some("acme-sous"), nowhere.clone(), &sous),
            (
                Some("other-board"),
                nowhere.clone(),
                &Seat::Board("other".into()),
            ),
        ] {
            let said = seat(task, LOOSE, &here, &seated());
            assert_eq!(said, Err(Unconfirmed(claimed.clone())), "{task:?} {here:?}");
            let text = said.map_err(|e| e.to_string());
            assert!(
                text.as_ref()
                    .is_err_and(|e| e.starts_with("cannot tell who is calling")),
                "{text:?}"
            );
        }
        // A parent process started in the board's pane gives its seat, and
        // so does the board itself, the program its pane started.
        assert_eq!(
            seat(Some("acme-board"), &[210, 200, 1], &nowhere, &seated()),
            Ok(board.clone())
        );
        let forged = place("block:b1", "window:s");
        assert_eq!(seat(None, &[200, 90, 1], &forged, &seated()), Ok(board));
        // A pane whose process Rex names as process 1 proves nothing.
        assert_eq!(
            seat(None, &[5, 1], &place("block:c9", "window:t9"), &seated()),
            Ok(Seat::Worker("acme-i9".into()))
        );
    }

    #[test]
    fn an_unreadable_record_leaves_no_seat_to_take() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let rex = crate::test_rex::script(tmp.path(), "");
        let said = || {
            seats(&home, &rex)
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default()
        };
        assert_eq!(said(), "", "nothing kept yet: no pane but the owner's");
        for dir in ["tasks/acme-i7", "sous/acme"] {
            let dir = tmp.path().join(dir);
            fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
            fs::write(dir.join("meta.json"), "{ cut sho").unwrap_or_else(|e| unreachable!("{e}"));
            let said = said();
            assert!(said.contains("cannot tell who is calling"), "{said}");
            assert!(said.contains(&dir.display().to_string()), "{said}");
            fs::remove_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        }
        // A project folder with no record is no sous-chef's.
        fs::create_dir_all(tmp.path().join("sous/acme")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(said(), "");
    }

    /// A house of `n` finished cooks, `acme-i0` to `acme-i<n-1>`, each in
    /// pane `block:<i>`.
    fn cooks(home: &Home, n: usize) {
        for i in 0..n {
            let meta: TaskMeta = serde_json::from_value(serde_json::json!({
                "id": format!("acme-i{i}"), "role": "cook", "repo": "acme/app",
                "root": "/r", "agent": "claude", "block": format!("block:{i}"),
                "done": {"at": "2026-12-18T00:00:00Z", "why": "finished"}
            }))
            .unwrap_or_else(|e| unreachable!("{e}"));
            home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        }
    }

    /// A `rex` with one session holding `block:3` and the owner's pane,
    /// where `block:3` runs pid 300.
    const ONE_LIVE: &str = concat!(
        r#"  'session ls --json') echo '{"sessions":[{"session_id":"session:1"}]}'; exit 0 ;;"#,
        "\n",
        r#"  'block ls -s session:1 --json --short=false') echo '{"blocks":[{"block_id":"block:3"},{"block_id":"block:mine"}]}'; exit 0 ;;"#,
        "\n",
        r#"  'block call -s block:3 -b block:3 process') echo '{"child":{"pid":300,"name":"zsh"}}'; exit 0 ;;"#,
    );

    #[test]
    fn only_the_panes_still_there_are_asked_what_they_run() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        cooks(&home, 200);
        let rex = crate::test_rex::script(tmp.path(), ONE_LIVE);
        let found = seats(&home, &rex).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(
            found,
            vec![(
                Seat::Worker("acme-i3".into()),
                Place {
                    block: Some("block:3".into()),
                    window: None,
                    pid: Some(300),
                }
            )]
        );
        // Two listings and one question, however many panes were recorded.
        let calls = crate::test_rex::calls(tmp.path());
        assert_eq!(calls.lines().count(), 3, "{calls}");
        assert_eq!(calls.matches("process").count(), 1, "{calls}");
        // The worker in block:3 is known by its parents, whatever it forges.
        let forged = Place {
            block: Some("block:mine".into()),
            ..Place::default()
        };
        assert_eq!(
            seat(Some("acme-board"), &[310, 300, 1], &forged, &found),
            Ok(Seat::Worker("acme-i3".into()))
        );
    }

    #[test]
    fn a_worker_on_another_server_keeps_its_seat_though_this_one_does_not_list_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        cooks(&home, 5);
        let records = tmp.path().join("pane-servers");
        std::fs::create_dir_all(&records).unwrap_or_else(|e| unreachable!("{e}"));
        // block:0 has no record.
        for (id, record) in [
            ("1", "unix:///other"),
            ("2", "unix:///mine"),
            ("3", "unix:///mine"),
            ("4", "absent\nunix:///mine"),
        ] {
            std::fs::write(records.join(id), record).unwrap_or_else(|e| unreachable!("{e}"));
        }
        let other = r#"  '-S unix:///other block call -s block:1 -b block:1 process') echo '{"child":{"pid":100,"name":"claude"}}'; exit 0 ;;"#;
        let rex = crate::test_rex::script(tmp.path(), &format!("{ONE_LIVE}\n{other}"))
            .in_house(&home, Some("unix:///mine"));
        let found = seats(&home, &rex).unwrap_or_else(|e| unreachable!("{e:#}"));
        let mut held: Vec<(Option<String>, Option<u32>)> =
            found.iter().map(|(s, p)| (s.task(), p.pid)).collect();
        held.sort();
        assert_eq!(
            held,
            [
                (Some("acme-i0".into()), None),
                (Some("acme-i1".into()), Some(100)),
                (Some("acme-i3".into()), Some(300)),
            ]
        );
        // The worker on the other server, its environment cleared.
        assert_eq!(
            seat(None, &[110, 100, 1], &Place::default(), &found),
            Ok(Seat::Worker("acme-i1".into()))
        );
        // Two listings, and one question for each pane that may be open.
        let calls = crate::test_rex::calls(tmp.path());
        assert_eq!(calls.lines().count(), 4, "{calls}");
    }

    #[test]
    fn panes_rex_cannot_list_leave_no_seat_to_take() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        cooks(&home, 2);
        // Sessions listed, but one session's panes are not.
        let rex = crate::test_rex::script(
            tmp.path(),
            r#"  'session ls --json') echo '{"sessions":[{"session_id":"session:1"}]}'; exit 0 ;;"#,
        );
        let said = seats(&home, &rex)
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(
            said.contains("cannot tell who is calling: Rex does not list its panes"),
            "{said}"
        );
        assert!(!crate::test_rex::calls(tmp.path()).contains("process"));
    }

    #[test]
    fn a_seat_gives_back_the_kr_task_it_was_started_with() {
        for (seat, task) in [
            (Seat::Owner, None),
            (Seat::Board("acme".into()), Some("acme-board")),
            (Seat::Sous("acme".into()), Some("acme-sous")),
            (Seat::Worker("acme-i7".into()), Some("acme-i7")),
        ] {
            assert_eq!(seat.task().as_deref(), task);
        }
    }

    #[test]
    fn leads_pass_and_workers_are_refused() {
        assert!(lead_only(&Caller::Owner, "kitchn pause").is_ok());
        assert!(lead_only(&Caller::Sous, "kitchn pause").is_ok());
        let err = lead_only(&Caller::Worker("acme-i7".into()), "kitchn pause")
            .err()
            .map(|e| e.to_string());
        assert_eq!(
            err.as_deref(),
            Some("kitchn pause is for the owner and the sous-chef; acme-i7 cannot")
        );
        assert_eq!(
            task_of(&Caller::Worker("acme-i7".into())).map(|t| t.to_string()),
            Some("acme-i7".into())
        );
        assert_eq!(task_of(&Caller::Owner), None);
    }
}
