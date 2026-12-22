//! Types what waits for an agent as soon as its pane takes it.
//!
//! A line kitchn cannot type at once is kept: a sous-chef's in its outbox
//! ([`crate::outbox`]), a worker's in its orders ([`crate::orders`]). The
//! watcher's minute sweeps type them in the end; an answer to a waiting
//! agent should not take that long. So whoever leaves a line waiting, and
//! the agent's own stop hook when a turn ends, start `kitchn flush <task>`
//! in the background ([`soon`]): it watches the pane for at most
//! [`PATIENCE`] and types the lines at the first empty prompt. What is still
//! covered then is the sweeps' again.
//!
//! It types only what was queued already, in the queues' own way: each line
//! once, under their locks.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use kitchn_core::{BlockId, Home, RexCli, TaskId};

use crate::keepalive::SousLock;
use crate::screen::{Busy, Look};
use crate::sous::Sous;
use crate::watch::{EventLevel, append_event};

/// How long one flush watches a pane: past a turn's last redraw or a dialog
/// being answered, not a dialog left open.
const PATIENCE: Duration = Duration::from_secs(15);

/// Between two tries when the prompt is empty but a line still waits (its
/// agent has not taken the line before it, or not identified itself).
const AGAIN: Duration = Duration::from_millis(500);

/// The flush's own lock, a folder beside the task's records: one watches a
/// pane at a time.
const FLUSH: &str = "flush";

/// Whose lines they are.
enum Waiter<'a> {
    /// A sous-chef that is on.
    Sous(Sous<'a>),
    /// A worker.
    Worker(&'a TaskId),
}

impl<'a> Waiter<'a> {
    /// The agent running as `task`; `None` for a sous-chef turned off,
    /// whose lines wait until it is on.
    fn of(home: &'a Home, task: &'a TaskId) -> Option<Self> {
        match crate::sous::of_task(home, task.as_str()) {
            Some(meta) => {
                let sous = Sous::new(home, &meta.name);
                (!sous.is_off()).then_some(Self::Sous(sous))
            }
            None => Some(Self::Worker(task)),
        }
    }

    /// Whether a line waits.
    fn waits(&self, home: &Home) -> Result<bool> {
        match self {
            Self::Sous(sous) => Ok(crate::outbox::lines_waiting(sous)? > 0),
            Self::Worker(id) => crate::orders::any_waits(home, id),
        }
    }

    /// Its pane, if it has one.
    fn block(&self, home: &Home) -> Result<Option<BlockId>> {
        match self {
            Self::Sous(sous) => Ok(sous.meta().and_then(|m| m.block)),
            Self::Worker(id) => Ok(home.load(id)?.block),
        }
    }

    /// Types what its pane takes now.
    fn drain(&self, home: &Home, rex: &RexCli) -> Result<()> {
        match self {
            Self::Sous(sous) => crate::outbox::drain(home, rex, sous).map(drop),
            Self::Worker(id) => crate::orders::sweep_one(home, rex, id),
        }
    }
}

/// Starts a flush for `task` in the background when a line waits for it.
/// Never fails its caller, a hook or a command that did its own work: what
/// went wrong is in watch.log, and the sweeps still type the line.
pub fn soon(home: &Home, task: &TaskId) {
    let started = Waiter::of(home, task)
        .map_or(Ok(false), |w| w.waits(home))
        .and_then(|waits| if waits { spawn(home, task) } else { Ok(()) });
    if let Err(e) = started {
        let _ = append_event(
            home,
            EventLevel::Warn,
            &format!("what waits for {task} is left to the next sweep: {e:#}"),
        );
    }
}

/// `kitchn flush <task>`, in a process group of its own: ending the agent
/// whose hook started it does not end it.
fn spawn(home: &Home, task: &TaskId) -> Result<()> {
    use std::os::unix::process::CommandExt as _;
    Command::new(crate::launch::kitchn_exe())
        .args(["flush", task.as_str()])
        .current_dir(home.root())
        .env("KR_HOME", home.root())
        // It speaks for kitchn, not for the pane it was started from.
        .env_remove("KR_TASK")
        .env_remove("KR_SESSION")
        .env_remove("REX_BLOCK")
        .env_remove("REX_SESSION")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
        .context("starting kitchn flush")
}

/// `kitchn flush <task>`; its failure is also in watch.log, as nobody reads
/// a background run's output.
///
/// # Errors
/// When a queue or the pane cannot be read, or Rex refuses a line.
pub fn run(task: &str) -> Result<()> {
    let home = Home::from_env()?;
    let id = TaskId::new(task)?;
    let done = flush(&home, &RexCli::from_env(), &id, PATIENCE);
    if let Err(e) = &done {
        let _ = append_event(
            &home,
            EventLevel::Warn,
            &format!("typing what waits for {id}: {e:#}"),
        );
    }
    done
}

/// Types what waits for `task` at its pane's first empty prompt within
/// `patience`. A second flush waits as long for the first, which may be
/// about to give up on a line older than the second's.
fn flush(home: &Home, rex: &RexCli, task: &TaskId, patience: Duration) -> Result<()> {
    let Some(waiter) = Waiter::of(home, task) else {
        return Ok(());
    };
    if !waiter.waits(home)? {
        return Ok(());
    }
    let Some(_one) = SousLock::take(&home.task_dir(task).join(FLUSH), patience)? else {
        return Ok(());
    };
    let until = Instant::now() + patience;
    while waiter.waits(home)? {
        let Some(block) = waiter.block(home)? else {
            return Ok(());
        };
        // Watched without the queue's lock: only the typing needs it.
        let left = until.saturating_duration_since(Instant::now());
        match crate::screen::free(rex, &block, left)? {
            Look::Busy(Busy::Closed) => return Ok(()),
            // Covered to the end: the drain records why for the board.
            Look::Free | Look::Busy(_) => waiter.drain(home, rex)?,
        }
        if Instant::now() >= until {
            return Ok(());
        }
        if waiter.waits(home)? {
            std::thread::sleep(AGAIN);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
