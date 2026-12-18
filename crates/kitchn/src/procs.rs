//! What each task launched: processes started in its worktree, and their
//! children. `kitchn procs` lists them; `kitchn watchdog` alerts a task's
//! sous-chef once about each command that still runs long; `kitchn stop` stops
//! one, and only one of that task's own.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use kitchn_core::{ActivityKind, Config, Home, RexCli, Role, TaskId, TaskMeta, state_of};
use serde::Serialize;

use crate::activity::note;
use crate::hook::{OpenRun, open_runs, run_starts};
use crate::repo::run;
use crate::util::{now_utc, unix_from_utc};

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

/// Every process on the machine and every working directory, as read at one
/// time.
struct Machine {
    procs: Vec<Proc>,
    cwds: BTreeMap<u32, PathBuf>,
    /// When `ps` answered, in seconds since 1970: [`Proc::secs`] counts back
    /// from it.
    at: u64,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Every process on the machine and every working directory, now.
fn read_machine() -> Result<Machine> {
    let ps = run(
        "ps",
        &["-axo", "pid=,ppid=,etime=,pcpu=,rss=,command="],
        None,
    )?;
    let at = unix_now();
    // lsof exits 1 when some processes cannot be read: its output still counts.
    let lsof = std::process::Command::new("lsof")
        .args(["-d", "cwd", "-Fpn"])
        .output()?;
    Ok(Machine {
        procs: parse_ps(&ps),
        cwds: parse_cwds(&String::from_utf8_lossy(&lsof.stdout)),
        at,
    })
}

/// What `meta` launched, now.
pub fn of_task(meta: &TaskMeta) -> Result<Vec<Proc>> {
    let Some(wt) = meta.worktree.as_deref() else {
        return Ok(Vec::new());
    };
    let m = read_machine()?;
    Ok(owned(&m.procs, &m.cwds, wt))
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
    let Machine { procs, cwds, .. } = read_machine()?;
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

/// The tasks the watchdog watches: open, not settled (done or failed), one
/// per worktree as [`owners`] picks them.
fn watched(open: &[TaskMeta], settled: impl Fn(&TaskMeta) -> bool) -> Vec<&TaskMeta> {
    let live: Vec<TaskMeta> = open
        .iter()
        .filter(|m| m.is_open() && !settled(m))
        .cloned()
        .collect();
    let ids: BTreeSet<&TaskId> = owners(&live).into_iter().map(|m| &m.id).collect();
    open.iter().filter(|m| ids.contains(&m.id)).collect()
}

/// A run counts as having launched a process that started up to this many
/// seconds before it: `ps` times are whole seconds.
const START_SLACK_SECS: u64 = 2;

/// Words that never name a long-running program of their own.
const SHELL_WORDS: &[&str] = &[
    ".", ":", "[", "cd", "echo", "eval", "exit", "export", "false", "local", "printf", "pwd",
    "read", "set", "source", "test", "true", "unset", "wait",
];
/// Words that run the program after them.
const WRAPPERS: &[&str] = &["command", "env", "exec", "nice", "nohup", "sudo", "time"];

/// The programs a command line runs: the first word of each of its pieces
/// (`a && b | c`), without shell words, wrappers and `VAR=value`.
fn programs(command: &str) -> BTreeSet<&str> {
    command
        .split(['\n', ';', '&', '|', '(', ')', '`'])
        .filter_map(|piece| {
            let first = piece
                .split_whitespace()
                .find(|w| !w.contains('=') && !WRAPPERS.contains(w))?;
            let name = first.rsplit('/').next().unwrap_or(first);
            (!name.is_empty() && !SHELL_WORDS.contains(&name)).then_some(name)
        })
        .collect()
}

/// Whether `p`, or one of its ancestors below the agent, names a program
/// `command` runs. A command with no program to look for passes.
fn names_program(command: &str, p: &Proc, mine: &[Proc]) -> bool {
    let wanted = programs(command);
    if wanted.is_empty() {
        return true;
    }
    let mut seen = BTreeSet::new();
    let mut cur = Some(p);
    while let Some(q) = cur.filter(|q| !q.is_agent() && seen.insert(q.pid)) {
        let hit = q
            .command
            .split(|c: char| c.is_whitespace() || "'\"/;&|()`".contains(c))
            .any(|w| wanted.contains(w));
        if hit {
            return true;
        }
        cur = mine.iter().find(|a| a.pid == q.ppid);
    }
    false
}

/// Whether a live process of the task is `run`'s command: not an agent,
/// launched by `run` (the last run that started by the time it did), and
/// naming one of the run's programs. `starts` are every run's id and start,
/// in seconds; `now` is when `mine` was read.
fn runs_live(run: &OpenRun, starts: &[(String, u64)], mine: &[Proc], now: u64) -> bool {
    mine.iter().filter(|p| !p.is_agent()).any(|p| {
        let began = now.saturating_sub(p.secs);
        let launcher = starts
            .iter()
            .filter(|(_, at)| *at <= began.saturating_add(START_SLACK_SECS))
            .max_by_key(|(_, at)| *at);
        launcher.is_some_and(|(id, _)| *id == run.id) && names_program(&run.command, p, mine)
    })
}

/// What the watchdog does with a foreground run open past its limit.
#[derive(Debug, PartialEq)]
enum Due {
    /// A live process of the task still runs it: alert once.
    Alert(OpenRun),
    /// Nothing of the task runs it (its end was never logged): recorded as
    /// handled, and nothing is sent.
    Stale(String),
}

/// The foreground runs of a task's run `log` that started more than `limit`
/// seconds before `now` and are not in `alerted`, each judged against the
/// task's processes `mine` (read at `now`). A run whose start cannot be read
/// is left out.
fn due_runs(log: &str, alerted: &[String], mine: &[Proc], now: u64, limit: u64) -> Vec<Due> {
    let starts: Vec<(String, u64)> = run_starts(log)
        .into_iter()
        .filter_map(|(id, at)| Some((id, unix_from_utc(&at)?)))
        .collect();
    open_runs(log)
        .into_iter()
        .filter(|r| !r.background && !alerted.contains(&r.id))
        .filter_map(|r| {
            let at = unix_from_utc(&r.started_at)?;
            (at.saturating_add(limit) < now).then(|| {
                if runs_live(&r, &starts, mine, now) {
                    Due::Alert(r)
                } else {
                    Due::Stale(r.id)
                }
            })
        })
        .collect()
}

/// `kitchn watchdog [--confirm]`: one alert per command still running long to
/// its task's sous-chef, with the choices; nothing is stopped. A command whose
/// end was never logged and that no process of the task runs any more is
/// recorded as handled, without an alert.
pub fn run_watchdog(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let limit = u64::from(Config::load(&home)?.process_alert_minutes) * 60;
    if limit == 0 {
        return Ok(());
    }
    let rex = RexCli::from_env();
    let (open, _) = home.open_tasks()?;
    let settled = |m: &TaskMeta| state_of(&home, m, &rex).is_ok_and(|s| s.is_settled());
    let mut machine: Option<Machine> = None;
    for m in watched(&open, settled) {
        let Some(wt) = m.worktree.as_deref() else {
            continue;
        };
        let mut alerted: Vec<String> = m
            .extra
            .get("alerted_runs")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let log = crate::hook::task_log(&home, &m.id);
        if open_runs(&log).is_empty() {
            continue;
        }
        // Read once, and only when some task has a run to judge.
        if machine.is_none() {
            machine = Some(read_machine()?);
        }
        let Some(machine) = machine.as_ref() else {
            continue;
        };
        let mine = owned(&machine.procs, &machine.cwds, wt);
        let mut handled = Vec::new();
        for due in due_runs(&log, &alerted, &mine, machine.at, limit) {
            let r = match due {
                Due::Alert(r) => r,
                Due::Stale(id) => {
                    handled.push(id);
                    continue;
                }
            };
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
            handled.push(r.id);
        }
        if confirm && !handled.is_empty() {
            alerted.extend(handled);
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

    const NOW: u64 = 1_766_066_709;
    const LIMIT: u64 = 20 * 60;

    fn at(secs_ago: u64) -> String {
        crate::util::utc_from_unix(NOW - secs_ago)
    }

    fn start(id: &str, secs_ago: u64, command: &str) -> String {
        serde_json::json!({"event": "start", "id": id, "at": at(secs_ago), "command": command})
            .to_string()
    }

    fn end(id: &str, secs_ago: u64) -> String {
        serde_json::json!({"event": "end", "id": id, "at": at(secs_ago)}).to_string()
    }

    fn proc(pid: u32, parent: u32, secs: u64, command: &str) -> Proc {
        Proc {
            pid,
            ppid: parent,
            secs,
            cpu: 0.0,
            mem_mib: 1,
            command: command.into(),
        }
    }

    /// The agent and its long-lived shell, as `owned` gives them.
    fn agent() -> Vec<Proc> {
        vec![
            proc(100, 1, 7_200, "/bin/zsh"),
            proc(200, 100, 7_100, "claude --resume"),
        ]
    }

    fn ids(due: &[Due]) -> Vec<(&str, &str)> {
        due.iter()
            .map(|d| match d {
                Due::Alert(r) => ("alert", r.id.as_str()),
                Due::Stale(id) => ("stale", id.as_str()),
            })
            .collect()
    }

    #[test]
    fn a_run_whose_end_was_never_logged_is_stale_once() {
        // A sed and a heredoc from an hour ago never got their end; the cook
        // has run and finished other commands since; nothing of theirs runs.
        let log = [
            start("t1", 3_600, "sed -n 1,40p src/lib.rs"),
            start("t2", 3_500, "cat > notes.md <<'EOF'\nhello\nEOF"),
            start("t3", 3_000, "cargo build"),
            end("t3", 2_900),
        ]
        .join("\n");
        let mine = agent();
        let due = due_runs(&log, &[], &mine, NOW, LIMIT);
        assert_eq!(ids(&due), [("stale", "t1"), ("stale", "t2")]);

        // Recorded as handled, they are never reported again.
        let handled: Vec<String> = vec!["t1".into(), "t2".into()];
        assert!(due_runs(&log, &handled, &mine, NOW, LIMIT).is_empty());
    }

    #[test]
    fn a_later_command_is_not_taken_for_an_old_run() {
        // The old run never ended; a cargo test started by a later run (and
        // background server, also later) runs now: neither is the old run's.
        let log = [
            start("old", 3_600, "sed -n 1p f"),
            serde_json::json!({"event": "start", "id": "srv", "at": at(2_000), "command": "fstp-e2e-cell --port 8740", "background": true}).to_string(),
            start("new", 1_800, "cargo test -p kitchn"),
        ]
        .join("\n");
        let mut mine = agent();
        mine.extend([
            proc(300, 200, 2_000, "/bin/zsh -c fstp-e2e-cell --port 8740"),
            proc(301, 300, 2_000, "fstp-e2e-cell --port 8740"),
            proc(310, 200, 1_799, "/bin/zsh -c eval 'cargo test -p kitchn'"),
            proc(311, 310, 1_799, "cargo test -p kitchn"),
        ]);
        let due = due_runs(&log, &[], &mine, NOW, LIMIT);
        assert_eq!(ids(&due), [("stale", "old"), ("alert", "new")]);
    }

    #[test]
    fn a_live_long_run_is_alerted_exactly_once() {
        let log = [
            start("t1", 3_000, "ls"),
            end("t1", 3_000),
            start("t2", 2_400, "cd crates/kitchn && cargo test"),
        ]
        .join("\n");
        let mut mine = agent();
        // A shell launched for t2, a second after its hook line, and the
        // test binary it started minutes later.
        mine.extend([
            proc(
                300,
                200,
                2_399,
                "/bin/zsh -c cd crates/kitchn && cargo test",
            ),
            proc(301, 300, 2_398, "cargo test"),
            proc(302, 301, 1_200, "/w/target/debug/deps/kitchn-0a1b --quiet"),
        ]);
        let due = due_runs(&log, &[], &mine, NOW, LIMIT);
        assert_eq!(ids(&due), [("alert", "t2")]);
        assert!(due_runs(&log, &["t2".into()], &mine, NOW, LIMIT).is_empty());

        // Under the limit, nothing is due yet.
        assert!(due_runs(&log, &[], &mine, NOW, 3_600).is_empty());
    }

    #[test]
    fn a_process_that_names_another_program_does_not_count() {
        // Started right after the run, but not by it (an MCP server, say):
        // the run names cargo, the process does not.
        let log = start("t1", 2_400, "cargo build");
        let mut mine = agent();
        mine.push(proc(300, 200, 2_399, "node /opt/mcp/server.js"));
        let due = due_runs(&log, &[], &mine, NOW, LIMIT);
        assert_eq!(ids(&due), [("stale", "t1")]);
        // Nor does the agent itself, which outlives every run.
        assert_eq!(
            ids(&due_runs(&log, &[], &agent(), NOW, LIMIT)),
            [("stale", "t1")]
        );
    }

    #[test]
    fn background_runs_and_unreadable_starts_are_left_out() {
        let bg = serde_json::json!({"event": "start", "id": "b1", "at": at(3_600), "command": "serve", "background": true}).to_string();
        let odd = serde_json::json!({"event": "start", "id": "o1", "at": "10:00", "command": "ls"})
            .to_string();
        let log = [bg, odd].join("\n");
        assert!(due_runs(&log, &[], &agent(), NOW, LIMIT).is_empty());
        assert!(due_runs("", &[], &agent(), NOW, LIMIT).is_empty());
    }

    #[test]
    fn the_programs_of_a_command_line() {
        let p: Vec<&str> =
            programs("cd x && FOO=1 time cargo test | tee out; /usr/bin/sed -n 1p f")
                .into_iter()
                .collect();
        assert_eq!(p, ["cargo", "sed", "tee"]);
        assert!(programs("cd x && export A=1").is_empty());
        assert!(programs("").is_empty());
    }

    #[test]
    fn settled_and_released_tasks_are_not_watched() {
        let task = |id: &str, wt: &str, released: bool| -> TaskMeta {
            let mut v = serde_json::json!({
                "id": id, "role": "cook", "repo": "o/r", "root": "/r", "agent": "claude", "worktree": wt,
            });
            if released {
                v["released_at"] = serde_json::json!("2026-12-18T00:00:00Z");
            }
            serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"))
        };
        let open = [
            task("i7", "/w/i7", false),
            task("i8", "/w/i8", false),
            task("i9", "/w/i9", true),
        ];
        let ids =
            |w: Vec<&TaskMeta>| -> Vec<String> { w.iter().map(|m| m.id.to_string()).collect() };
        assert_eq!(ids(watched(&open, |m| m.id.as_str() == "i7")), ["i8"]);
        assert_eq!(ids(watched(&open, |_| false)), ["i7", "i8"]);
        assert!(watched(&open, |_| true).is_empty());
    }

    #[test]
    fn an_inspection_is_watched_once_its_cook_is_done() {
        let task = |id: &str, role: &str| -> TaskMeta {
            serde_json::from_value(serde_json::json!({
                "id": id, "role": role, "repo": "o/r", "root": "/r", "agent": "codex", "worktree": "/w/i9",
            }))
            .unwrap_or_else(|e| unreachable!("{e}"))
        };
        let open = [task("i9-inspect-1", "inspector"), task("i9", "cook")];
        let ids: Vec<&str> = watched(&open, |m| m.id.as_str() == "i9")
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, ["i9-inspect-1"]);
    }

    #[test]
    fn odd_lines_and_times_are_skipped() {
        assert!(parse_ps("garbage\n  1 x 00:01 0 0 a").is_empty());
        assert_eq!(etime_secs("01-02:04:53"), Some(26 * 3600 + 4 * 60 + 53));
        assert_eq!(etime_secs("bad"), None);
        assert!(parse_cwds("").is_empty());
    }
}
