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
//! turn would read as the message's receipt. It keeps a line typed and not
//! sent too ([`Held`]), so the line is sent or counted, never typed twice.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use kitchn_core::{BlockId, Home, TaskId};
use serde::{Deserialize, Serialize};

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

/// The line typed and not sent, in the pane's folder.
const HELD: &str = "held";

/// After this long, a line left unsent is no longer looked for: the same
/// text then is a new line.
const HELD_FOR: Duration = Duration::from_secs(600);

/// A line kitchn typed into a pane's prompt that its agent did not take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    /// The line.
    pub text: String,
    /// When it stood in the prompt, as [`PaneLock::entered`] has it.
    pub at: String,
}

/// The caller's hold on a pane, until dropped.
#[must_use]
pub struct PaneLock {
    _lock: SousLock,
    entered: PathBuf,
    held: PathBuf,
}

impl PaneLock {
    /// Takes `block`'s lock; `None` when another kitchn keeps typing there.
    ///
    /// # Errors
    /// When the lock's file cannot be made or locked.
    pub fn take(home: &Home, block: &BlockId) -> Result<Option<Self>> {
        let dir = folder(home, block);
        Ok(SousLock::take(&dir, PATIENCE)?.map(|lock| Self {
            _lock: lock,
            entered: dir.join(ENTERED),
            held: dir.join(HELD),
        }))
    }

    /// The line this pane's prompt was left holding, if any.
    ///
    /// # Errors
    /// As [`held`].
    pub fn held(&self) -> Result<Option<Held>> {
        read_held(&self.held)
    }

    /// Records `line` as typed and not sent.
    ///
    /// # Errors
    /// When the record cannot be written.
    pub fn hold(&self, line: &Held) -> Result<()> {
        let json = serde_json::to_string(line).context("encoding a held line")?;
        kitchn_core::private::write(&self.held, json)
            .with_context(|| format!("writing {}", self.held.display()))
    }

    /// Forgets the line left unsent: it was sent, or its draft is gone.
    ///
    /// # Errors
    /// When the record is there and cannot be removed.
    pub fn release(&self) -> Result<()> {
        match fs::remove_file(&self.held) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", self.held.display()))
            }
            Ok(()) | Err(_) => Ok(()),
        }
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

/// `block`'s folder under the house.
fn folder(home: &Home, block: &BlockId) -> PathBuf {
    let name: String = block
        .as_str()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    home.root().join(PANES).join(name)
}

/// The line `block`'s prompt was left holding, read without its lock: a
/// look before it is taken.
///
/// # Errors
/// As [`PaneLock::held`].
pub fn held(home: &Home, block: &BlockId) -> Result<Option<Held>> {
    read_held(&folder(home, block).join(HELD))
}

/// The held line at `path`; `None` when there is none, or it is older than
/// [`HELD_FOR`].
fn read_held(path: &std::path::Path) -> Result<Option<Held>> {
    let reading = || format!("reading {}", path.display());
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(reading),
    };
    let age = fs::metadata(path)
        .and_then(|m| m.modified())
        .with_context(reading)?
        .elapsed()
        .unwrap_or_default();
    if age > HELD_FOR {
        return Ok(None);
    }
    serde_json::from_str(&text).map(Some).with_context(reading)
}
