//! Commands a landing waits for: each ends by the landing's deadline, and
//! its output goes to a log, whose end a refusal shows.

use std::fs;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

/// How often a running command is looked at.
const POLL: Duration = Duration::from_millis(50);

/// The most of a log's end [`tail`] reads, in bytes.
const TAIL_BYTES: u64 = 16 * 1024;
/// The most lines of it [`tail`] keeps.
const TAIL_LINES: usize = 30;
/// The most characters of it [`tail`] keeps.
const TAIL_CHARS: usize = 2000;

/// How a command run by [`logged`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// By itself.
    Exited(ExitStatus),
    /// Killed at the deadline, with everything it had started.
    OutOfTime,
}

/// Waits for `child` until the deadline `until`; past it, kills it and
/// everything it started.
///
/// # Errors
/// When it cannot be waited for.
pub fn wait(child: &mut Child, until: Instant) -> io::Result<Ended> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Ended::Exited(status));
        }
        if Instant::now() >= until {
            stop(child);
            return Ok(Ended::OutOfTime);
        }
        std::thread::sleep(POLL);
    }
}

/// Kills `child` and everything it started, and reaps it. The child stays
/// in kitchn's process group, so Ctrl-C still reaches it; its descendants
/// are found by parent instead.
pub fn stop(child: &mut Child) {
    crate::procs::kill_tree(child.id());
    // Already gone when the line above did its work.
    let _ = child.kill();
    let _ = child.wait();
}

/// Runs `cmd` with no input, its output and errors in `log` (made anew),
/// until the deadline `until`.
///
/// # Errors
/// When the log cannot be made or `cmd` does not start.
pub fn logged(cmd: &mut Command, log: &Path, until: Instant) -> Result<Ended> {
    if let Some(dir) = log.parent() {
        kitchn_core::private::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let out =
        kitchn_core::private::create(log).with_context(|| format!("creating {}", log.display()))?;
    let err = out
        .try_clone()
        .with_context(|| format!("opening {}", log.display()))?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .context("it did not start")?;
    wait(&mut child, until).context("waiting for it")
}

/// The end of `log`: whole lines, without terminal escapes, control
/// characters or secrets; empty when it says nothing or does not read.
#[must_use]
pub fn tail(log: &Path) -> String {
    let read = || -> io::Result<(bool, Vec<u8>)> {
        let mut file = fs::File::open(log)?;
        let start = file.metadata()?.len().saturating_sub(TAIL_BYTES);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
        Ok((start > 0, bytes))
    };
    let Ok((cut, bytes)) = read() else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    // A line the read starts inside could hide what marks a secret.
    let lines: Vec<String> = text
        .lines()
        .skip(usize::from(cut))
        .map(crate::jobs::plain)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let redacted = kitchn_core::redact(&lines.join("\n")).into_owned();
    let mut kept = Vec::new();
    let mut chars = 0usize;
    for line in redacted.lines().rev().take(TAIL_LINES) {
        chars = chars.saturating_add(line.chars().count()).saturating_add(1);
        if chars > TAIL_CHARS {
            // One line longer than everything: its end still says something.
            if kept.is_empty() {
                let skip = line.chars().count().saturating_sub(TAIL_CHARS);
                kept.push(line.chars().skip(skip).collect());
            }
            break;
        }
        kept.push(line.to_owned());
    }
    kept.reverse();
    kept.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn sh(script: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    }

    /// Far enough that no machine reaches it.
    fn later() -> Instant {
        Instant::now() + Duration::from_secs(600)
    }

    #[test]
    fn a_command_ends_with_its_status_and_both_outputs_in_the_log() {
        let d = dir();
        let log = d.path().join("new/run.log");
        let ended = logged(&mut sh("echo out; echo err >&2; exit 3"), &log, later())
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(
            matches!(ended, Ended::Exited(s) if s.code() == Some(3)),
            "{ended:?}"
        );
        assert_eq!(tail(&log), "out\nerr");
        assert!(logged(&mut Command::new("/no/such/program"), &log, later()).is_err());
    }

    #[test]
    fn past_the_deadline_the_command_and_its_children_are_gone() {
        let d = dir();
        // The deadline is over before it starts: no race to win.
        let ended = logged(
            &mut sh("sleep 600 & wait"),
            &d.path().join("log"),
            Instant::now(),
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(ended, Ended::OutOfTime);

        // Once its child runs, stopping the parent takes the child too.
        let pid = d.path().join("pid");
        let mut child = sh(&format!(
            "sleep 600 & echo $! > '{p}.tmp'; mv '{p}.tmp' '{p}'; wait",
            p = pid.display()
        ))
        .spawn()
        .unwrap_or_else(|e| unreachable!("{e}"));
        let started = later();
        let kid = loop {
            if let Ok(t) = fs::read_to_string(&pid) {
                break t.trim().to_owned();
            }
            assert!(Instant::now() < started, "the child never started");
            std::thread::sleep(POLL);
        };
        stop(&mut child);
        loop {
            let ps = Command::new("ps")
                .args(["-o", "stat=", "-p", &kid])
                .output()
                .unwrap_or_else(|e| unreachable!("{e}"));
            let stat = String::from_utf8_lossy(&ps.stdout).trim().to_owned();
            if stat.is_empty() || stat.starts_with('Z') {
                break;
            }
            assert!(Instant::now() < started, "{kid} still runs: {stat}");
            std::thread::sleep(POLL);
        }
    }

    #[test]
    fn a_tail_is_the_end_in_whole_plain_lines_without_secrets() {
        let d = dir();
        let log = d.path().join("log");
        assert_eq!(tail(&log), "", "no log");
        let many: String = (0..100).fold(String::new(), |t, n| t + &format!("line {n}\n"));
        fs::write(&log, &many).unwrap_or_else(|e| unreachable!("{e}"));
        let shown = tail(&log);
        assert_eq!(shown.lines().count(), TAIL_LINES);
        assert_eq!(shown.lines().last(), Some("line 99"));
        fs::write(
            &log,
            "\u{1b}[31mred\u{1b}[0m\u{7}\n\npassword=hunter2hunter2\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let shown = tail(&log);
        assert!(shown.starts_with("red\n"), "{shown:?}");
        assert!(!shown.contains("hunter2"), "{shown:?}");
        // One endless line keeps its end.
        fs::write(&log, format!("{}end", "é ".repeat(5000)))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let shown = tail(&log);
        assert!(shown.chars().count() <= TAIL_CHARS, "{}", shown.len());
        assert!(shown.is_empty() || shown.ends_with("end"), "{shown:?}");
    }
}
