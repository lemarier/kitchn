//! One writer at a time for a pane.
//!
//! Every kitchn that types into an agent's pane, whichever queue or command
//! it comes from, holds the pane's own lock from its look at the screen to
//! its Enter: two that saw the same empty prompt would mix their lines.
//!
//! What a task is given goes in one order, and its pane is not closed under
//! a line: whoever gives it one, or closes its pane, holds the task's
//! [`LineLock`]. It lasts while a line is typed, which the house lock never
//! does, so the other commands do not wait behind a pane.
//!
//! One lock order: the line lock, then the house lock, briefly, and never
//! while typing. Around it:
//!
//! - a job's own lock comes before the line lock of the task its end is told
//!   to;
//! - a sous-chef's lock comes before the line lock of the task its line is
//!   about;
//! - the pane's lock comes after the line lock, and before the house when
//!   both are needed;
//! - a holder of the house only tries for a line lock
//!   ([`LineLock::try_take`]), and takes the lock of a pane only when it
//!   just opened it.
//!
//! The lock's folder also keeps when a line was last entered, so a message
//! is not typed while the turn of the line before it is still to start: that
//! turn would read as the message's receipt.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use kitchn_core::{BlockId, Home, TaskId};

use crate::keepalive::SousLock;

/// The panes' folder under the house.
const PANES: &str = "panes";

/// When the last line was entered, in the pane's folder.
const ENTERED: &str = "entered";

/// How long another writer is waited for; it holds the pane a moment.
const PATIENCE: Duration = Duration::from_secs(5);

/// How often a held line lock is tried again ([`LineLock::take_within`]).
const LINES_LOOK: Duration = Duration::from_millis(50);

/// How long the turn of the line before is waited for.
const TAKEN_WAIT: Duration = Duration::from_secs(2);

/// How often it is looked for.
const TAKEN_LOOK: Duration = Duration::from_millis(50);

/// After this long, a line no turn started on starts none.
const GIVEN_UP: Duration = Duration::from_secs(30);

/// The tasks' line locks, under the house.
const LINES: &str = "lines";

/// The caller's hold on what a task is given, until dropped: its waiting
/// lines, an answer being delivered, and its pane staying open meanwhile.
/// One a task and a thread: a second waits for the first for ever.
#[must_use = "the lock is released when this is dropped"]
pub struct LineLock {
    file: fs::File,
}

impl Drop for LineLock {
    fn drop(&mut self) {
        // As the house lock: a child forked meanwhile shares this file.
        let _ = self.file.unlock();
    }
}

impl LineLock {
    /// Takes `task`'s lock, waiting for it: its holder types a few lines at
    /// most, and the system frees it when the holder ends. Never for a
    /// caller that holds the house lock, which the holder may wait for.
    ///
    /// # Errors
    /// When the lock's file cannot be made or locked.
    pub fn take(home: &Home, task: &TaskId) -> Result<Self> {
        debug_assert!(!home.held_here(), "a task's lines come before the house");
        let (file, path) = Self::open(home, task)?;
        file.lock()
            .with_context(|| format!("locking {}", path.display()))?;
        Ok(Self { file })
    }

    /// [`LineLock::take`] without waiting: `None` while another holds it.
    ///
    /// # Errors
    /// As [`LineLock::take`].
    pub fn try_take(home: &Home, task: &TaskId) -> Result<Option<Self>> {
        let (file, path) = Self::open(home, task)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("locking {}", path.display()))
            }
        }
    }

    /// [`LineLock::take`], waiting at most `patience`: `None` when another
    /// still holds it then.
    ///
    /// # Errors
    /// As [`LineLock::take`].
    pub fn take_within(home: &Home, task: &TaskId, patience: Duration) -> Result<Option<Self>> {
        debug_assert!(!home.held_here(), "a task's lines come before the house");
        let began = Instant::now();
        loop {
            if let Some(lines) = Self::try_take(home, task)? {
                return Ok(Some(lines));
            }
            let left = patience.saturating_sub(began.elapsed());
            if left.is_zero() {
                return Ok(None);
            }
            std::thread::sleep(left.min(LINES_LOOK));
        }
    }

    fn open(home: &Home, task: &TaskId) -> Result<(fs::File, PathBuf)> {
        let dir = home.root().join(LINES);
        let path = dir.join(format!("{task}.lock"));
        let file = kitchn_core::private::create_dir_all(&dir)
            .and_then(|()| -> io::Result<fs::File> {
                kitchn_core::private::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(&path)
            })
            .with_context(|| format!("opening {}", path.display()))?;
        Ok((file, path))
    }
}

/// The caller's hold on a pane, until dropped.
#[must_use]
pub struct PaneLock {
    _lock: SousLock,
    entered: PathBuf,
}

impl PaneLock {
    /// Takes `block`'s lock; `None` when another kitchn keeps typing there.
    ///
    /// # Errors
    /// When the lock's file cannot be made or locked.
    pub fn take(home: &Home, block: &BlockId) -> Result<Option<Self>> {
        let name: String = block
            .as_str()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = home.root().join(PANES).join(name);
        Ok(SousLock::take(&dir, PATIENCE)?.map(|lock| Self {
            _lock: lock,
            entered: dir.join(ENTERED),
        }))
    }

    /// Records that a line was entered at `at`. The line is typed by then,
    /// so a failure is said, not returned.
    pub fn entered(&self, at: &str) {
        if let Err(e) = kitchn_core::private::write(&self.entered, at) {
            eprintln!("kitchn: writing {}: {e}", self.entered.display());
        }
    }

    /// Whether `task`'s agent, in this pane, started a turn on the line
    /// entered last, waiting a moment for it. Also when there is no such
    /// line or it is too old to matter. An agent that recorded no turn yet
    /// has not taken it.
    ///
    /// # Errors
    /// When the record of the last line cannot be read.
    pub fn last_line_taken(&self, home: &Home, task: &TaskId) -> Result<bool> {
        let reading = || format!("reading {}", self.entered.display());
        let last = match fs::read_to_string(&self.entered) {
            Ok(at) => at,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(e) => return Err(e).with_context(reading),
        };
        let age = fs::metadata(&self.entered)
            .and_then(|m| m.modified())
            .with_context(reading)?
            .elapsed()
            .unwrap_or_default();
        if age > GIVEN_UP {
            return Ok(true);
        }
        let until = Instant::now() + TAKEN_WAIT;
        loop {
            match crate::hook::last_prompt_at(home, task) {
                Some(turn) if !crate::hook::later_than(&last, &turn) => return Ok(true),
                Some(_) | None if Instant::now() >= until => return Ok(false),
                Some(_) | None => std::thread::sleep(TAKEN_LOOK),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn id(id: &str) -> TaskId {
        ok(TaskId::new(id))
    }

    #[test]
    fn a_tasks_lines_have_one_giver_at_a_time_and_another_tasks_are_free() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let held = ok(LineLock::take(&home, &id("acme-c1")));
        assert!(ok(LineLock::try_take(&home, &id("acme-c1"))).is_none());
        assert!(ok(LineLock::try_take(&home, &id("acme-c2"))).is_some());
        // The house is not part of it.
        assert!(ok(home.try_lock(Duration::ZERO)).is_some());
        drop(held);
        assert!(ok(LineLock::try_take(&home, &id("acme-c1"))).is_some());
        // Asked about no task's folder.
        assert!(!home.task_dir(&id("acme-c1")).exists());
    }

    #[test]
    fn a_holder_of_the_house_may_only_try_for_a_tasks_lines() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let _house = ok(home.lock());
        assert!(home.held_here());
        assert!(ok(LineLock::try_take(&home, &id("acme-c1"))).is_some());
    }

    #[test]
    fn a_lock_that_cannot_be_made_is_an_error() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        ok(fs::write(tmp.path().join(LINES), "not a folder"));
        assert!(LineLock::take(&home, &id("acme-c1")).is_err());
        assert!(LineLock::try_take(&home, &id("acme-c1")).is_err());
    }
}
