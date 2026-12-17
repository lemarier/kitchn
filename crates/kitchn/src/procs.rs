//! What each task launched: processes started in its worktree, and their
//! children. `kitchn procs` lists them; `kitchn watchdog` alerts a task's
//! sous-chef once about each that runs long; `kitchn stop` stops one, and only
//! one of that task's own.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use kitchn_core::{ActivityKind, Config, Home, Role, TaskId, TaskMeta};
use serde::Serialize;

use crate::activity::note;
use crate::repo::run;
use crate::util::now_utc;

/// One process.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Running for, in seconds.
    pub secs: u64,
    /// CPU, in percent of one core.
    pub cpu: f32,
    /// Resident memory, in MiB.
    pub mem_mib: u64,
    /// The command line.
    pub command: String,
}

impl Proc {
    /// The program's file name.
    #[must_use]
    pub fn program(&self) -> &str {
        let first = self.command.split_whitespace().next().unwrap_or_default();
        first.rsplit('/').next().unwrap_or(first)
    }

    /// One of the agents kitchn launches: `kitchn stop` refuses it (close
    /// the tab instead).
    #[must_use]
    pub fn is_agent(&self) -> bool {
        matches!(self.program(), "claude" | "codex")
    }

    /// "1h 05m", "12m", "40s".
    #[must_use]
    pub fn running_for(&self) -> String {
        let (h, m) = (self.secs / 3600, self.secs / 60 % 60);
        match (h, m) {
            (0, 0) => format!("{}s", self.secs),
            (0, m) => format!("{m}m"),
            (h, m) => format!("{h}h {m:02}m"),
        }
    }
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

/// `ps -axo pid=,ppid=,etime=,pcpu=,rss=,command=` output.
fn parse_ps(ps: &str) -> Vec<Proc> {
    ps.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let pid = w.next()?.parse().ok()?;
            let parent = w.next()?.parse().ok()?;
            let secs = etime_secs(w.next()?)?;
            let cpu = w.next()?.parse().ok()?;
            let rss_kib: u64 = w.next()?.parse().ok()?;
            let command = w.collect::<Vec<_>>().join(" ");
            Some(Proc {
                pid,
                ppid: parent,
                secs,
                cpu,
                mem_mib: rss_kib / 1024,
                command,
            })
        })
        .collect()
}

/// `lsof -d cwd -Fpn` output: each pid's working directory.
fn parse_cwds(lsof: &str) -> BTreeMap<u32, PathBuf> {
    let mut out = BTreeMap::new();
    let mut pid = None;
    for l in lsof.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid = p.trim().parse().ok();
        } else if let (Some(n), Some(p)) = (l.strip_prefix('n'), pid) {
            out.insert(p, PathBuf::from(n));
        }
    }
    out
}

/// The processes of a worktree: started in it, and all their descendants.
fn owned(procs: &[Proc], cwds: &BTreeMap<u32, PathBuf>, worktree: &Path) -> Vec<Proc> {
    let mut mine: BTreeSet<u32> = cwds
        .iter()
        .filter(|(_, c)| c.starts_with(worktree))
        .map(|(p, _)| *p)
        .collect();
    // Children of owned processes are owned, whatever their directory.
    loop {
        let more: Vec<u32> = procs
            .iter()
            .filter(|p| mine.contains(&p.ppid) && !mine.contains(&p.pid))
            .map(|p| p.pid)
            .collect();
        if more.is_empty() {
            break;
        }
        mine.extend(more);
    }
    procs
        .iter()
        .filter(|p| mine.contains(&p.pid))
        .cloned()
        .collect()
}

/// Every process on the machine and every working directory, now.
fn read_machine() -> Result<(Vec<Proc>, BTreeMap<u32, PathBuf>)> {
    let ps = run(
        "ps",
        &["-axo", "pid=,ppid=,etime=,pcpu=,rss=,command="],
        None,
    )?;
    // lsof exits 1 when some processes cannot be read: its output still counts.
    let lsof = std::process::Command::new("lsof")
        .args(["-d", "cwd", "-Fpn"])
        .output()?;
    Ok((
        parse_ps(&ps),
        parse_cwds(&String::from_utf8_lossy(&lsof.stdout)),
    ))
}

/// What `meta` launched, now.
pub fn of_task(meta: &TaskMeta) -> Result<Vec<Proc>> {
    let Some(wt) = meta.worktree.as_deref() else {
        return Ok(Vec::new());
    };
    let (procs, cwds) = read_machine()?;
    Ok(owned(&procs, &cwds, wt))
}

/// The tasks that own a worktree's processes: one per worktree, a cook ahead
/// of the inspections that run in its worktree.
fn owners(open: &[TaskMeta]) -> Vec<&TaskMeta> {
    let mut by_tree: BTreeMap<&Path, &TaskMeta> = BTreeMap::new();
    for m in open {
        let Some(wt) = m.worktree.as_deref() else {
            continue;
        };
        let better = by_tree
            .get(wt)
            .is_none_or(|cur| cur.role != Role::Cook && m.role == Role::Cook);
        if better {
            by_tree.insert(wt, m);
        }
    }
    by_tree.into_values().collect()
}

fn label(m: &TaskMeta) -> String {
    m.issue
        .map_or_else(|| m.id.to_string(), |i| format!("cook #{i}"))
}

/// `kitchn procs [ID] [--json]`.
pub fn run_procs(id: Option<&str>, json: bool) -> Result<()> {
    let home = Home::from_env()?;
    let (open, _) = home.open_tasks()?;
    let (procs, cwds) = read_machine()?;
    let mut all = BTreeMap::new();
    for m in owners(&open)
        .into_iter()
        .filter(|m| id.is_none_or(|i| m.id.as_str() == i))
    {
        if let Some(wt) = m.worktree.as_deref() {
            let mine = owned(&procs, &cwds, wt);
            if !mine.is_empty() {
                all.insert(m.id.to_string(), (label(m), mine));
            }
        }
    }
    if json {
        let v: BTreeMap<_, _> = all.iter().map(|(k, (_, p))| (k, p)).collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    if all.is_empty() {
        println!("no task has anything running");
    }
    for (task, (what, mine)) in &all {
        println!("{what} ({task})");
        for p in mine {
            let tag = if p.is_agent() { "◆" } else { " " };
            let cmd: String = p.command.chars().take(110).collect();
            println!(
                "  {tag} {:>6} {:>8} {:>6.0}% {:>6}M  {cmd}",
                p.pid,
                p.running_for(),
                p.cpu,
                p.mem_mib
            );
        }
    }
    Ok(())
}

/// `kitchn watchdog [--confirm]`: one alert per long-running process to its
/// task's sous-chef, with the choices; nothing is stopped.
pub fn run_watchdog(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let limit = u64::from(Config::load(&home)?.process_alert_minutes) * 60;
    if limit == 0 {
        return Ok(());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let cutoff = crate::util::utc_from_unix(now.saturating_sub(limit));
    let (open, _) = home.open_tasks()?;
    for m in owners(&open) {
        let mut alerted: Vec<String> = m
            .extra
            .get("alerted_runs")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let mut fresh = Vec::new();
        // Foreground commands the agent launched (hook log) still running.
        for r in crate::hook::task_runs(&home, &m.id)
            .into_iter()
            .filter(|r| !r.background && r.started_at < cutoff && !alerted.contains(&r.id))
        {
            let cmd: String = r
                .command
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(160)
                .collect();
            let id = &m.id;
            let text = format!(
                "kitchn watchdog: {} ({id}) launched `{cmd}` at {} and it is still running. Choose: kitchn procs {id} (find its pid) then kitchn stop {id} <pid>; or kitchn tell {id} \"<order>\"; or leave it. kitchn peek {id} shows the cook's screen.",
                label(m),
                r.started_at
            );
            if !confirm {
                println!("would alert: {text}");
                continue;
            }
            note(
                &home,
                m,
                ActivityKind::Guard,
                &format!(
                    "long run since {}: `{cmd}`; sous-chef alerted",
                    r.started_at
                ),
            );
            let _ = crate::sous::tell(&m.root, &text);
            fresh.push(r.id);
        }
        if !fresh.is_empty() {
            alerted.extend(fresh);
            let mut updated = m.clone();
            updated
                .extra
                .insert("alerted_runs".into(), serde_json::json!(alerted));
            home.save(&updated)?;
        }
    }
    Ok(())
}

/// `kitchn stop TASK PID`: stops one process `TASK` launched, never another.
pub fn run_stop(task: &str, pid: u32) -> Result<()> {
    let home = Home::from_env()?;
    let meta = home.load(&TaskId::new(task)?)?;
    let Some(p) = of_task(&meta)?.into_iter().find(|p| p.pid == pid) else {
        bail!("pid {pid} is not running for {task}: kitchn procs {task} lists what is");
    };
    if p.is_agent() {
        bail!(
            "pid {pid} is the agent ({}); close its tab instead",
            p.program()
        );
    }
    run("kill", &["-TERM", &pid.to_string()], None)?;
    note(
        &home,
        &meta,
        ActivityKind::Guard,
        &format!(
            "stopped {} (pid {pid}) after {}",
            p.program(),
            p.running_for()
        ),
    );
    if let Ok(mut log) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.root().join("stops.log"))
    {
        let _ = writeln!(
            log,
            "{}\t{task}\t{pid}\t{}\t{}",
            now_utc(),
            p.running_for(),
            p.command
        );
    }
    println!("stopped {} (pid {pid}) of {task}", p.program());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PS: &str = "  100     1 17:49:39   0.0  20480 /bin/zsh
  200   100 17:49:30   1.2 102400 claude --resume
  300   200    45:00 339.3 512000 /w/i103/target/debug/deps/fstp_api_testkit-e16 --quiet
  301   300    44:59  10.0   1024 /usr/bin/some-child
  400     1    01:00   0.0   1024 /elsewhere/prog";

    fn cwds() -> BTreeMap<u32, PathBuf> {
        parse_cwds("p100\nn/w/i103\np200\nn/w/i103/sub\np300\nn/tmp\np301\nn/tmp\np400\nn/w/i89\n")
    }

    #[test]
    fn a_worktree_owns_what_started_in_it_and_their_children() {
        let procs = parse_ps(PS);
        let mine: Vec<u32> = owned(&procs, &cwds(), Path::new("/w/i103"))
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(mine, [100, 200, 300, 301]);
        assert!(owned(&procs, &cwds(), Path::new("/w/none")).is_empty());
    }

    #[test]
    fn agents_are_told_apart() {
        let procs = parse_ps(PS);
        let agents: Vec<bool> = procs.iter().map(Proc::is_agent).collect();
        assert_eq!(agents, [false, true, false, false, false]);
        let test = procs.get(2).cloned().unwrap_or_else(|| unreachable!());
        assert_eq!(
            (test.running_for(), test.mem_mib, test.program()),
            ("45m".to_owned(), 500, "fstp_api_testkit-e16")
        );
    }

    #[test]
    fn a_cook_owns_its_worktree_ahead_of_its_inspections() {
        let task = |id: &str, role: &str, wt: &str| -> TaskMeta {
            serde_json::from_value(serde_json::json!({
                "id": id, "role": role, "repo": "o/r", "root": "/r", "agent": "codex", "worktree": wt,
            }))
            .unwrap_or_else(|e| unreachable!("{e}"))
        };
        let open = [
            task("i9-inspect-1", "inspector", "/w/i9"),
            task("i9", "cook", "/w/i9"),
            task("i8", "cook", "/w/i8"),
        ];
        let ids: Vec<&str> = owners(&open).iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["i8", "i9"]);
        assert!(owners(&[]).is_empty());
    }

    #[test]
    fn odd_lines_and_times_are_skipped() {
        assert!(parse_ps("garbage\n  1 x 00:01 0 0 a").is_empty());
        assert_eq!(etime_secs("01-02:04:53"), Some(26 * 3600 + 4 * 60 + 53));
        assert_eq!(etime_secs("bad"), None);
        assert!(parse_cwds("").is_empty());
    }
}
