//! One writer at a time for a pane.
//!
//! Every kitchn that types into an agent's pane, whichever queue or command
//! it comes from, holds the pane's own lock from its look at the screen to
//! its Enter: two that saw the same empty prompt would mix their lines. It
//! is taken last, under the house or the sous-chef's lock when those are
//! held, and never kept while waiting for another lock.
//!
//! The lock's folder also keeps when a line was last entered, so a message
//! is not typed while the turn of the line before it is still to start: that
//! turn would read as the message's receipt.

use std::fs;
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

/// How long the turn of the line before is waited for.
const TAKEN_WAIT: Duration = Duration::from_secs(2);

/// How often it is looked for.
const TAKEN_LOOK: Duration = Duration::from_millis(50);

/// After this long, a line no turn started on starts none.
const GIVEN_UP: Duration = Duration::from_secs(30);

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
