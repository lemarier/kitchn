//! `kitchn watch`: runs kitchn's Rex script (`rex do watch.lua --all`), which
//! reacts to Rex's events and keeps kitchn's timers: hand inspections back,
//! tell sous-chefs, close finished panes, watch the disk.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, RexCli};

use crate::launch::kitchn_exe;

/// The watcher script, built into the binary.
const WATCH_LUA: &str = include_str!("../../../skills/kitchn-rex/rex/watch.lua");

fn pidfile(home: &Home) -> PathBuf {
    home.root().join("watch.pid")
}

/// Whether a process with this id is running.
fn running(pid: &str) -> bool {
    !pid.is_empty()
        && pid.chars().all(|c| c.is_ascii_digit())
        && Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

/// The running watcher's process id, if any.
pub fn watcher_pid(home: &Home) -> Option<String> {
    let pid = fs::read_to_string(pidfile(home)).ok()?.trim().to_owned();
    running(&pid).then_some(pid)
}

/// Writes the script where `rex do` can read it, and returns its path.
fn install_script(home: &Home) -> Result<PathBuf> {
    let dir = home.root().join("rex");
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("watch.lua");
    if fs::read_to_string(&path).ok().as_deref() != Some(WATCH_LUA) {
        fs::write(&path, WATCH_LUA).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(path)
}

/// Starts the watcher in its own tab of `session` unless one is running: no
/// watch.pid, or one naming a dead process, starts it.
pub fn start_tab(home: &Home, rex: &RexCli, session: &str) -> Result<()> {
    if watcher_pid(home).is_some() {
        return Ok(());
    }
    rex.open(&kitchn_core::Launch {
        title: "kitchn watch".into(),
        cwd: home.root().to_path_buf(),
        env: vec![("KR_HOME".into(), home.root().display().to_string())],
        command: vec![kitchn_exe(), "watch".into()],
        place: kitchn_core::Place::Tab {
            session: session.to_owned(),
        },
    })?;
    Ok(())
}

/// Starts the watcher in a tab of the session holding this pane (or the
/// `KR_SESSION`), unless one is running.
pub fn ensure_running(home: &Home) -> Result<()> {
    if watcher_pid(home).is_some() {
        return Ok(());
    }
    let session = std::env::var("REX_BLOCK")
        .ok()
        .or_else(|| std::env::var("KR_SESSION").ok())
        .filter(|s| !s.is_empty())
        .context("run kitchn inside a Rex pane or set KR_SESSION to start the watcher")?;
    start_tab(home, &RexCli::from_env(), &session)
}

/// `kitchn watch [--tab]`.
pub fn run(tab: bool) -> Result<()> {
    let home = Home::from_env()?;
    if let Some(pid) = watcher_pid(&home) {
        eprintln!("kitchn: watcher already running (pid {pid})");
        return Ok(());
    }
    if tab {
        return ensure_running(&home);
    }
    let script = install_script(&home)?;
    fs::write(pidfile(&home), std::process::id().to_string()).context("writing watch.pid")?;
    // exec: the watcher keeps this process id, so watch.pid stays right.
    // KITCHN_BIN: the script calls this binary, not whatever is on PATH.
    let err = Command::new(RexCli::from_env().bin())
        .env("KITCHN_BIN", kitchn_exe())
        .arg("do")
        .arg(&script)
        .arg("--all")
        .exec();
    bail!("could not start rex do: {err}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_rejects_junk_and_dead_ids() {
        assert!(!running(""));
        assert!(!running("12a"));
        assert!(!running("999999999"));
        assert!(running(&std::process::id().to_string()));
    }

    #[test]
    fn script_is_written_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let path = install_script(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(fs::read_to_string(&path).ok().as_deref(), Some(WATCH_LUA));
        assert!(install_script(&home).is_ok());
    }

    #[test]
    fn no_pidfile_means_no_watcher() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(watcher_pid(&Home::new(tmp.path())).is_none());
    }
}
