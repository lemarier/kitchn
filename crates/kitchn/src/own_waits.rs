//! kitchn's own waits (`kitchn wait`, `wait-proc`, `ci --wait`): each says
//! in `<home>/waits/<pid>.json` which process it is while it runs, so the
//! watchdog leaves it alone. A process is one of them by its pid and its
//! start, as recorded by kitchn itself, never by its command line: a program
//! that only looks like `kitchn wait-proc` is still reported.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use kitchn_core::Home;
use serde::{Deserialize, Serialize};

use crate::procs::{Proc, START_SLACK_SECS};

/// The folder of the records, in the house.
const DIR: &str = "waits";

/// One of kitchn's waits: the process it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnWait {
    /// Its pid.
    pub pid: u32,
    /// When it started, in seconds since 1970: a reused pid is another
    /// process.
    pub start: u64,
}

impl OwnWait {
    /// Whether it is `p`, read at `now`.
    #[must_use]
    pub fn is(&self, p: &Proc, now: u64) -> bool {
        self.pid == p.pid && self.start.abs_diff(now.saturating_sub(p.secs)) <= START_SLACK_SECS
    }
}

/// Removes the record when the wait ends. One that is killed leaves it, for
/// [`prune`].
#[derive(Debug)]
#[must_use]
pub struct Registered(PathBuf);

impl Drop for Registered {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Records `wait` until the guard is dropped.
///
/// # Errors
/// When the record cannot be written.
pub fn register(home: &Home, wait: OwnWait) -> Result<Registered> {
    let dir = home.root().join(DIR);
    kitchn_core::private::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(format!("{}.json", wait.pid));
    // Renamed into place: a sweep never reads half a record.
    let tmp = path.with_extension("tmp");
    kitchn_core::private::write(&tmp, serde_json::to_string(&wait)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))?;
    Ok(Registered(path))
}

/// Records this process as a wait. A wait that cannot be recorded still
/// waits: it says so, and the watchdog may report it.
#[must_use]
pub fn register_self() -> Option<Registered> {
    let pid = std::process::id();
    let registered = crate::jobs::seen(pid)
        .and_then(|s| s.context("ps does not list this process"))
        .and_then(|s| {
            let wait = OwnWait {
                pid,
                start: s.start,
            };
            register(&Home::from_env()?, wait)
        });
    registered
        .inspect_err(|e| {
            eprintln!("kitchn: this wait is not recorded, so the watchdog may report it: {e:#}");
        })
        .ok()
}

/// A record's wait; an error when it does not read.
fn read(path: &Path) -> Result<OwnWait> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
}

/// Every recorded wait, with its record. One that does not read is said and
/// left out: its process is then reported as any other. None when no wait
/// was ever recorded.
///
/// # Errors
/// When the folder cannot be listed.
pub fn all(home: &Home) -> Result<Vec<(PathBuf, OwnWait)>> {
    let dir = home.root().join(DIR);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("listing {}", dir.display())),
    };
    let mut waits = Vec::new();
    for entry in entries {
        let path = entry
            .with_context(|| format!("listing {}", dir.display()))?
            .path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        match read(&path) {
            Ok(wait) => waits.push((path, wait)),
            // Its wait ended meanwhile.
            Err(_) if !path.exists() => {}
            Err(e) => eprintln!("kitchn watchdog: {e:#}"),
        }
    }
    Ok(waits)
}

/// Removes the records among `waits` whose process is not in `procs`, every
/// process at `now`: its wait was killed. One started since is kept.
pub fn prune(waits: &[(PathBuf, OwnWait)], procs: &[Proc], now: u64) {
    for (path, wait) in waits {
        let listed = wait.start.saturating_add(START_SLACK_SECS) < now;
        // Read again: a new wait may have the pid, and the record, by now.
        if listed && !procs.iter().any(|p| wait.is(p, now)) && read(path).is_ok_and(|w| w == *wait)
        {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn proc(pid: u32, secs: u64) -> Proc {
        Proc {
            pid,
            ppid: 1,
            secs,
            cpu: 0.0,
            mem_mib: 1,
            command: "kitchn wait-proc 42".into(),
        }
    }

    fn house() -> (tempfile::TempDir, Home) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        (tmp, home)
    }

    fn recorded(home: &Home) -> Vec<OwnWait> {
        all(home)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .into_iter()
            .map(|(_, w)| w)
            .collect()
    }

    #[test]
    fn a_wait_is_recorded_only_while_its_guard_lives() {
        let (_t, home) = house();
        assert_eq!(recorded(&home), [], "no folder yet");
        let wait = OwnWait {
            pid: 7,
            start: NOW - 60,
        };
        let guard = register(&home, wait).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(recorded(&home), [wait]);
        drop(guard);
        assert_eq!(recorded(&home), []);
    }

    #[test]
    fn a_wait_is_its_pid_and_its_start_not_a_reused_pid() {
        let wait = OwnWait {
            pid: 7,
            start: NOW - 60,
        };
        assert!(wait.is(&proc(7, 60), NOW));
        assert!(wait.is(&proc(7, 60 + START_SLACK_SECS), NOW), "ps rounds");
        assert!(!wait.is(&proc(7, 61 + START_SLACK_SECS), NOW), "reused");
        assert!(!wait.is(&proc(8, 60), NOW));
    }

    #[test]
    fn a_record_that_does_not_read_exempts_nothing() {
        let (tmp, home) = house();
        let dir = tmp.path().join(DIR);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("7.json"), "{\"pid\":7").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(recorded(&home), []);
        // A folder that cannot be listed is an error, not "no waits".
        fs::remove_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&dir, "").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(all(&home).is_err());
    }

    #[test]
    fn pruning_drops_a_killed_wait_and_keeps_live_and_new_ones() {
        let (_t, home) = house();
        let [live, killed, new] =
            [(7, NOW - 60), (8, NOW - 60), (9, NOW)].map(|(pid, start)| OwnWait { pid, start });
        let _guards =
            [live, killed, new].map(|w| register(&home, w).unwrap_or_else(|e| unreachable!("{e}")));
        let waits = all(&home).unwrap_or_else(|e| unreachable!("{e}"));
        prune(&waits, &[proc(7, 60)], NOW);
        let mut left = recorded(&home);
        left.sort_by_key(|w| w.pid);
        assert_eq!(left, [live, new]);
    }
}
