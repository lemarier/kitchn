//! `kitchn watchdog`: stops test runs in cooks' worktrees that run longer
//! than the settings allow (`maxTestMinutes`), and tells the project's
//! sous-chef. Only test binaries (`target/<profile>/deps/…`) inside kitchn's
//! own worktrees are considered; nothing else on the machine.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Result;
use kitchn_core::{Config, Home, TaskMeta};

use crate::repo::run;
use crate::util::now_utc;

/// A test process found running in a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Run {
    pid: u32,
    secs: u64,
    exe: PathBuf,
}

/// `ps` elapsed time (`[[dd-]hh:]mm:ss`) in seconds.
fn etime_secs(etime: &str) -> Option<u64> {
    let (days, rest) = match etime.trim().split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, etime.trim()),
    };
    let parts: Vec<u64> = rest
        .split(':')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let (h, m, s) = match parts.as_slice() {
        [m, s] => (0, *m, *s),
        [h, m, s] => (*h, *m, *s),
        _ => return None,
    };
    Some(((days * 24 + h) * 60 + m) * 60 + s)
}

/// Test binaries under `worktrees` in `ps -axo pid=,etime=,command=` output.
fn test_runs(ps: &str, worktrees: &Path) -> Vec<Run> {
    ps.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let secs = etime_secs(words.next()?)?;
            let exe = PathBuf::from(words.next()?);
            let rel = exe.strip_prefix(worktrees).ok()?;
            let parts: Vec<_> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect();
            // <project>/<task>/target/<profile>/deps/<binary>
            let is_test = parts.len() == 6
                && parts.get(2).is_some_and(|p| p == "target")
                && parts.get(4).is_some_and(|p| p == "deps");
            is_test.then_some(Run { pid, secs, exe })
        })
        .collect()
}

/// The open task whose worktree holds `exe`.
fn owner<'a>(open: &'a [TaskMeta], exe: &Path) -> Option<&'a TaskMeta> {
    open.iter()
        .find(|m| m.worktree.as_ref().is_some_and(|w| exe.starts_with(w)))
}

fn label(meta: Option<&TaskMeta>) -> String {
    meta.map_or_else(
        || "an unknown task".into(),
        |m| {
            m.issue
                .map_or_else(|| m.id.to_string(), |i| format!("cook #{i} ({})", m.id))
        },
    )
}

/// `kitchn watchdog [--confirm]`.
pub fn run_watchdog(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let max_secs = u64::from(Config::load(&home)?.max_test_minutes) * 60;
    if max_secs == 0 {
        return Ok(());
    }
    let ps = run("ps", &["-axo", "pid=,etime=,command="], None)?;
    let runs = test_runs(&ps, &home.root().join("worktrees"));
    let (open, _) = home.open_tasks()?;
    for r in runs.iter().filter(|r| r.secs > max_secs) {
        let meta = owner(&open, &r.exe);
        let name = r
            .exe
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let mins = r.secs / 60;
        if !confirm {
            println!(
                "would stop {name} (pid {}) of {}: {mins} min",
                r.pid,
                label(meta)
            );
            continue;
        }
        if run("kill", &["-TERM", &r.pid.to_string()], None).is_err() {
            continue; // it ended meanwhile
        }
        let note = format!(
            "kitchn watchdog: stopped {name} in {} after {mins} min (limit {} min). The cook should run narrower tests (skip the long matrix runs, or one test target at a time) and report what it could not check.",
            label(meta),
            max_secs / 60
        );
        if let Ok(mut log) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(home.root().join("watchdog.log"))
        {
            let _ = writeln!(
                log,
                "{}\t{}\t{}\t{mins}m\t{}",
                now_utc(),
                r.pid,
                label(meta),
                r.exe.display()
            );
        }
        println!("{note}");
        if let Some(m) = meta {
            crate::activity::note(
                &home,
                m,
                kitchn_core::ActivityKind::Guard,
                &format!("watchdog stopped {name} after {mins} min"),
            );
            let _ = crate::sous::tell(&m.root, &note);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etime_formats() {
        assert_eq!(etime_secs("00:05"), Some(5));
        assert_eq!(etime_secs("17:49:39"), Some(17 * 3600 + 49 * 60 + 39));
        assert_eq!(etime_secs("01-02:04:53"), Some(26 * 3600 + 4 * 60 + 53));
        assert_eq!(etime_secs("x"), None);
        assert_eq!(etime_secs(""), None);
    }

    #[test]
    fn only_test_binaries_in_worktrees_count() {
        let ps = " 71370 17:49:39 /h/worktrees/eu/i103/target/debug/deps/fstp_api_testkit-e1685f84ef97a0b0 --quiet
  8953    14:01 /h/worktrees/eu/i89/target/debug/fstp-e2e-cell
   415 10-01:36:48 /System/WindowServer
 57104 04:46:14 /elsewhere/target/debug/deps/x-1";
        let runs = test_runs(ps, Path::new("/h/worktrees"));
        assert_eq!(runs.len(), 1);
        assert_eq!(
            runs.first().map(|r| (r.pid, r.secs)),
            Some((71370, 17 * 3600 + 49 * 60 + 39))
        );
    }

    #[test]
    fn nothing_running_is_nothing_found() {
        assert!(test_runs("", Path::new("/h/worktrees")).is_empty());
        assert!(test_runs("garbage line\n", Path::new("/h/worktrees")).is_empty());
    }
}
