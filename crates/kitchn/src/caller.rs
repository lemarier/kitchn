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

use std::fs;

use anyhow::{Result, bail};
use kitchn_core::{BlockId, Home, RexCli, TaskId, TaskMeta};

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

/// What the caller is, from where it runs: its parent processes, its pane
/// and tab, its `KR_TASK`, the open tasks' panes (by id) and the
/// sous-chefs' panes.
#[must_use]
pub fn decide(
    kr_task: Option<&str>,
    ancestors: &[u32],
    here: &Place,
    tasks: &[(String, Place)],
    sous: &[Place],
) -> Caller {
    let under = |p: &Place| p.pid.is_some_and(|pid| ancestors.contains(&pid));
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

/// The process a pane started, when Rex says.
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
/// marked done counts too: its agent may still run there.
fn task_places(rex: &RexCli, open: &[TaskMeta]) -> Vec<(String, Place)> {
    open.iter()
        .map(|m| {
            (
                m.id.to_string(),
                Place {
                    block: m.block.as_ref().map(|b| b.as_str().to_owned()),
                    window: m.window.clone(),
                    pid: pane_pid(rex, m.block.as_ref()),
                },
            )
        })
        .collect()
}

/// Who runs this process, from its parent processes, `REX_BLOCK` (its tab
/// asked of Rex) and `KR_TASK`.
///
/// # Errors
/// When the tasks or this process's parents cannot be read.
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
    let (open, _) = home.open_tasks()?;
    Ok(decide(
        var("KR_TASK").as_deref(),
        &crate::procs::my_ancestors()?,
        &here,
        &task_places(&rex, &open),
        &sous_places(home, &rex),
    ))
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
