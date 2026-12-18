//! What each task launched: processes started in its worktree, and their
//! children. `kitchn procs` lists them; `kitchn watchdog` alerts a task's
//! sous-chef once about each command that still runs long; `kitchn stop` stops
//! one, and only one of that task's own.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use kitchn_core::{
    ActivityKind, Config, Home, RexCli, Role, TaskId, TaskMeta, TaskState, read_state,
};
use serde::Serialize;

use crate::activity::note;
use crate::hook::{RunStart, run_starts};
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

/// `ps` and `lsof` output read at `at`; `None` when either lists nothing,
/// which no working machine gives: a failed read is not an empty machine.
fn inventory(ps: &str, lsof: &[u8], at: u64) -> Option<Machine> {
    let procs = parse_ps(ps);
    let cwds = parse_cwds(&String::from_utf8_lossy(lsof));
    (!procs.is_empty() && !cwds.is_empty()).then_some(Machine { procs, cwds, at })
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
    inventory(&ps, &lsof.stdout, at)
        .ok_or_else(|| anyhow!("ps or lsof listed nothing; the processes are unknown"))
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

/// The tasks the watchdog watches: open, in a known state that is neither
/// done nor failed, one per worktree as [`owners`] picks them. `state` is
/// `None` when the state cannot be read.
fn watched(open: &[TaskMeta], state: impl Fn(&TaskMeta) -> Option<TaskState>) -> Vec<&TaskMeta> {
    let live: Vec<TaskMeta> = open
        .iter()
        .filter(|m| {
            m.is_open()
                && match state(m) {
                    Some(TaskState::Working | TaskState::Blocked(_)) => true,
                    Some(TaskState::Done | TaskState::Failed) | None => false,
                }
        })
        .cloned()
        .collect();
    let ids: BTreeSet<&TaskId> = owners(&live).into_iter().map(|m| &m.id).collect();
    open.iter().filter(|m| ids.contains(&m.id)).collect()
}

/// Shells wait on what they run: the watchdog names what they run instead.
const SHELLS: &[&str] = &["bash", "dash", "fish", "ksh", "sh", "zsh"];

fn is_shell(p: &Proc) -> bool {
    SHELLS.contains(&p.program().trim_start_matches('-'))
}

/// `p` and its ancestors among `mine`, nearest first.
fn lineage<'a>(p: &'a Proc, mine: &'a [Proc]) -> Vec<&'a Proc> {
    let mut chain = vec![p];
    let mut seen = BTreeSet::from([p.pid]);
    let mut cur = p;
    while let Some(up) = mine.iter().find(|q| q.pid == cur.ppid) {
        if !seen.insert(up.pid) {
            break;
        }
        chain.push(up);
        cur = up;
    }
    chain
}

/// How a process came to run, as its lineage shows.
enum Origin<'a> {
    /// An agent ran a command in this shell, its child.
    Command(&'a Proc),
    /// An agent started it outside a shell (a tool server), or it is the agent.
    AgentHelper,
    /// No agent is above it.
    NoAgent,
}

fn origin<'a>(p: &'a Proc, mine: &'a [Proc]) -> Origin<'a> {
    let chain = lineage(p, mine);
    let Some(at) = chain.iter().position(|q| q.is_agent()) else {
        return Origin::NoAgent;
    };
    match at.checked_sub(1).and_then(|i| chain.get(i)) {
        Some(child) if is_shell(child) => Origin::Command(child),
        Some(_) | None => Origin::AgentHelper,
    }
}

/// The processes the watchdog may alert about, running longer than `limit`
/// seconds: neither an agent nor its ancestor (the pane's shell), nor a
/// shell, nor an agent's helper; and only the top one of each such tree (a
/// hung `cargo test`, not also its test binary).
fn long_running(mine: &[Proc], limit: u64) -> Vec<&Proc> {
    let above_agents: BTreeSet<u32> = mine
        .iter()
        .filter(|p| p.is_agent())
        .flat_map(|a| lineage(a, mine).into_iter().map(|q| q.pid))
        .collect();
    let long: BTreeSet<u32> = mine
        .iter()
        .filter(|p| {
            p.secs > limit
                && !above_agents.contains(&p.pid)
                && !is_shell(p)
                && match origin(p, mine) {
                    Origin::Command(_) | Origin::NoAgent => true,
                    Origin::AgentHelper => false,
                }
        })
        .map(|p| p.pid)
        .collect();
    mine.iter()
        .filter(|p| long.contains(&p.pid))
        .filter(|p| {
            !lineage(p, mine)
                .iter()
                .skip(1)
                .any(|q| long.contains(&q.pid))
        })
        .collect()
}

/// A process's key in `alerted_procs`: its pid and when it started, in
/// seconds since 1970 (a reused pid is another process).
fn proc_key(p: &Proc, now: u64) -> String {
    format!("{}@{}", p.pid, now.saturating_sub(p.secs))
}

/// `ps` gives whole seconds, so a start read twice can differ by one.
const START_SLACK_SECS: u64 = 2;

/// Whether `key` (from [`proc_key`]) is `p`, read at `now`.
fn same_proc(key: &str, p: &Proc, now: u64) -> bool {
    let Some((pid, start)) = key.split_once('@') else {
        return false;
    };
    let began = now.saturating_sub(p.secs);
    pid.parse() == Ok(p.pid)
        && start
            .parse::<u64>()
            .is_ok_and(|s| s.abs_diff(began) <= START_SLACK_SECS)
}

/// The agent's command that launched `p`, from the task's run `log`: the one
/// command that started when `p`'s launching shell did. `None` when no shell
/// launched it or the log does not single one out.
fn launched_by(p: &Proc, mine: &[Proc], log: &str, now: u64) -> Option<RunStart> {
    let shell = match origin(p, mine) {
        Origin::Command(shell) => shell,
        Origin::AgentHelper | Origin::NoAgent => return None,
    };
    let began = now.saturating_sub(shell.secs);
    let mut at_launch = run_starts(log).into_iter().filter(|r| {
        unix_from_utc(&r.at).is_some_and(|at| {
            at <= began.saturating_add(START_SLACK_SECS)
                && began <= at.saturating_add(START_SLACK_SECS)
        })
    });
    match (at_launch.next(), at_launch.next()) {
        (Some(run), None) => Some(run),
        (Some(_), Some(_)) | (None, _) => None,
    }
}

/// One alert to send.
#[derive(Debug)]
struct Alert {
    key: String,
    /// For the sous-chef.
    text: String,
    /// For the task's activity feed.
    note: String,
}

/// Whitespace runs as one space, at most `max` characters.
fn one_line(text: &str, max: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

/// The alerts due for task `m`: one per long-running process not in
/// `alerted`, among `mine` (read at `now`).
fn alerts(
    m: &TaskMeta,
    alerted: &[String],
    mine: &[Proc],
    log: &str,
    now: u64,
    limit: u64,
) -> Vec<Alert> {
    let id = &m.id;
    long_running(mine, limit)
        .into_iter()
        .filter(|p| !alerted.iter().any(|k| same_proc(k, p, now)))
        .map(|p| {
            let cmd = one_line(&p.command, 160);
            let pid = p.pid;
            let launch = launched_by(p, mine, log, now).map_or_else(String::new, |r| {
                format!(
                    ", launched by the agent's {}command `{}` at {}",
                    if r.background { "background " } else { "" },
                    one_line(&r.command, 160),
                    r.at
                )
            });
            Alert {
                key: proc_key(p, now),
                text: format!(
                    "kitchn watchdog: {} ({id}) has `{cmd}` (pid {pid}) running for {}{launch}. Choose: kitchn stop {id} {pid}; or kitchn tell {id} \"<order>\"; or leave it. kitchn peek {id} shows the cook's screen.",
                    label(m),
                    p.running_for()
                ),
                note: format!(
                    "long run for {}: `{cmd}` (pid {pid}); sous-chef alerted",
                    p.running_for()
                ),
            }
        })
        .collect()
}

/// One watchdog sweep over the `watched` tasks against `machine`. With
/// `confirm`, sends each alert through `tell` and records it on the task;
/// without, prints them and writes nothing.
fn sweep(
    home: &Home,
    watched: &[&TaskMeta],
    machine: &Machine,
    limit: u64,
    confirm: bool,
    tell: &mut impl FnMut(&TaskMeta, &str),
) -> Result<()> {
    for m in watched {
        let Some(wt) = m.worktree.as_deref() else {
            continue;
        };
        let alerted: Vec<String> = m
            .extra
            .get("alerted_procs")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let mine = owned(&machine.procs, &machine.cwds, wt);
        let log = crate::hook::task_log(home, &m.id);
        let due = alerts(m, &alerted, &mine, &log, machine.at, limit);
        if !confirm {
            for a in &due {
                println!("would alert: {}", a.text);
            }
            continue;
        }
        // Keep the keys of processes still running, so the list stays short.
        let mut keep: Vec<String> = alerted
            .iter()
            .filter(|k| mine.iter().any(|p| same_proc(k, p, machine.at)))
            .cloned()
            .collect();
        for a in due {
            note(home, m, ActivityKind::Guard, &a.note);
            tell(m, &a.text);
            keep.push(a.key);
        }
        if keep != alerted {
            // Saved over the record as it is now, not as it was read.
            let mut current = home.load(&m.id)?;
            current
                .extra
                .insert("alerted_procs".into(), serde_json::json!(keep));
            home.save(&current)?;
        }
    }
    Ok(())
}

/// `kitchn watchdog [--confirm]`: one alert to its task's sous-chef per
/// process of the task's worktree that runs long, with the choices; nothing
/// is stopped. Skips done, failed and released tasks and those whose state
/// cannot be read; when the processes cannot be read, skips the sweep.
pub fn run_watchdog(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let limit = u64::from(Config::load(&home)?.process_alert_minutes) * 60;
    if limit == 0 {
        return Ok(());
    }
    let rex = RexCli::from_env();
    let (open, _) = home.open_tasks()?;
    let tasks = watched(&open, |m| match read_state(&home, m, &rex) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("kitchn watchdog: {}: state unknown, skipped: {e}", m.id);
            None
        }
    });
    if tasks.is_empty() {
        return Ok(());
    }
    let machine = match read_machine() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("kitchn watchdog: sweep skipped: {e}");
            return Ok(());
        }
    };
    sweep(&home, &tasks, &machine, limit, confirm, &mut |m, text| {
        if let Err(e) = crate::sous::tell(&m.root, text) {
            eprintln!("kitchn watchdog: {}: alert not sent: {e}", m.id);
        }
    })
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
    const WT: &str = "/w/t1";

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

    fn start(secs_ago: u64, command: &str) -> String {
        serde_json::json!({
            "event": "start", "id": format!("t{secs_ago}"),
            "at": crate::util::utc_from_unix(NOW - secs_ago), "command": command,
        })
        .to_string()
    }

    /// The pane's shell, the agent and its tool server, started two hours
    /// ago in the worktree, plus `more`.
    fn machine(more: &[Proc]) -> Machine {
        let mut procs = vec![
            proc(100, 1, 7_200, "-zsh"),
            proc(200, 100, 7_100, "claude --resume"),
            proc(250, 200, 7_100, "node /opt/mcp/server.js"),
        ];
        procs.extend_from_slice(more);
        Machine {
            procs,
            cwds: parse_cwds(&format!("p100\nn{WT}\np999\nn/elsewhere\n")),
            at: NOW,
        }
    }

    /// A hung `cargo test`: the agent's shell, cargo, and the test binary
    /// cargo started later.
    fn hung_test() -> Vec<Proc> {
        vec![
            proc(
                300,
                200,
                2_401,
                "/bin/zsh -c -l source snap.sh && eval 'cargo test'",
            ),
            proc(301, 300, 2_400, "cargo test"),
            proc(
                302,
                301,
                1_300,
                "/w/t1/target/debug/deps/kitchn-0a1b --quiet",
            ),
        ]
    }

    fn setup(log: &[String]) -> (tempfile::TempDir, Home, TaskMeta) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "t1", "role": "cook", "repo": "o/r", "root": "/r", "agent": "claude",
            "worktree": WT, "issue": 7,
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(home.task_dir(&m.id).join("runs.jsonl"), log.join("\n"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, home, m)
    }

    /// Sweeps once over the task's current record; the alerts sent.
    fn sweep_once(home: &Home, id: &str, machine: &Machine, confirm: bool) -> Vec<String> {
        let m = home
            .load(&TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut sent = Vec::new();
        sweep(home, &[&m], machine, LIMIT, confirm, &mut |_, t| {
            sent.push(t.to_owned());
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        sent
    }

    /// Every file under `dir`, with its bytes.
    fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            if path.is_dir() {
                out.extend(files(&path));
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.insert(path, bytes);
            }
        }
        out
    }

    #[test]
    fn a_hung_child_is_alerted_once() {
        let (_t, home, _) = setup(&[start(2_401, "cargo test")]);
        let m = machine(&hung_test());
        let sent = sweep_once(&home, "t1", &m, true);
        assert_eq!(sent.len(), 1, "{sent:?}");
        let text = sent.first().map_or("", String::as_str);
        assert!(
            text.contains("has `cargo test` (pid 301) running for 40m"),
            "{text}"
        );
        assert!(
            text.contains("launched by the agent's command `cargo test`"),
            "{text}"
        );
        assert!(text.contains("kitchn stop t1 301"), "{text}");
        // Read a second later, it is the same process: no second alert.
        let later = Machine {
            at: NOW + 1,
            procs: m
                .procs
                .iter()
                .map(|p| Proc {
                    secs: p.secs + 1,
                    ..p.clone()
                })
                .collect(),
            cwds: m.cwds.clone(),
        };
        assert!(sweep_once(&home, "t1", &later, true).is_empty());
    }

    #[test]
    fn an_old_command_with_no_live_process_is_never_alerted() {
        // The symptom: a sed and a heredoc whose end hooks never fired.
        let (_t, home, _) = setup(&[
            start(3_600, "sed -n 1p f"),
            start(3_500, "cat > f <<'EOF'\nx\nEOF"),
        ]);
        assert!(sweep_once(&home, "t1", &machine(&[]), true).is_empty());
        // The agent, its pane shell and its tool server run long, but are not
        // commands.
        assert!(long_running(&machine(&[]).procs, LIMIT).is_empty());
    }

    #[test]
    fn a_later_unrelated_process_is_not_attributed_to_an_old_command() {
        let (_t, home, _) = setup(&[start(3_600, "cargo build")]);
        let m = machine(&[
            proc(300, 200, 1_500, "/bin/zsh -c ./serve"),
            proc(301, 300, 1_500, "serve --port 8740"),
        ]);
        let sent = sweep_once(&home, "t1", &m, true);
        assert_eq!(sent.len(), 1, "{sent:?}");
        let text = sent.first().map_or("", String::as_str);
        assert!(text.contains("`serve --port 8740` (pid 301)"), "{text}");
        assert!(!text.contains("launched by"), "{text}");
    }

    #[test]
    fn an_argument_path_naming_cargo_does_not_matter() {
        let (_t, home, _) = setup(&[start(1_500, "cargo build")]);
        // An agent helper with cargo in its path is not a command.
        let helper = machine(&[proc(260, 200, 1_500, "node /opt/cargo/server.js")]);
        assert!(sweep_once(&home, "t1", &helper, true).is_empty());
        // Run through a shell, it is alerted with its own command line.
        let run = machine(&[
            proc(300, 200, 1_500, "/bin/zsh -c node /opt/cargo/server.js"),
            proc(301, 300, 1_500, "node /opt/cargo/server.js"),
        ]);
        let sent = sweep_once(&home, "t1", &run, true);
        assert!(
            sent.first()
                .is_some_and(|t| t.contains("has `node /opt/cargo/server.js` (pid 301)")),
            "{sent:?}"
        );
    }

    #[test]
    fn two_commands_started_together_name_no_launcher() {
        let (_t, home, _) = setup(&[start(2_401, "cargo test"), start(2_400, "ls")]);
        let sent = sweep_once(&home, "t1", &machine(&hung_test()), true);
        assert!(
            sent.first().is_some_and(|t| !t.contains("launched by")),
            "{sent:?}"
        );
    }

    #[test]
    fn a_preview_leaves_the_task_files_byte_identical() {
        let (_t, home, _) = setup(&[start(2_401, "cargo test")]);
        let before = files(home.root());
        assert!(sweep_once(&home, "t1", &machine(&hung_test()), false).is_empty());
        assert_eq!(files(home.root()), before);
        // The preview recorded nothing: the confirmed sweep still alerts.
        assert_eq!(
            sweep_once(&home, "t1", &machine(&hung_test()), true).len(),
            1
        );
    }

    #[test]
    fn a_failed_process_read_is_no_inventory() {
        let lsof = format!("p100\nn{WT}\n");
        let ps = "  100     1 02:00:00   0.0  1024 -zsh";
        assert!(inventory(ps, lsof.as_bytes(), NOW).is_some());
        assert!(inventory(ps, b"", NOW).is_none());
        assert!(inventory("", lsof.as_bytes(), NOW).is_none());
    }

    #[test]
    fn done_failed_unknown_and_released_tasks_are_not_watched() {
        let task = |id: &str, released: bool| -> TaskMeta {
            let mut v = serde_json::json!({
                "id": id, "role": "cook", "repo": "o/r", "root": "/r", "agent": "claude",
                "worktree": format!("/w/{id}"),
            });
            if released {
                v["released_at"] = serde_json::json!("2026-12-18T00:00:00Z");
            }
            serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"))
        };
        let open = [
            task("done", false),
            task("failed", false),
            task("unknown", false),
            task("blocked", false),
            task("working", false),
            task("released", true),
        ];
        let state = |m: &TaskMeta| match m.id.as_str() {
            "done" => Some(TaskState::Done),
            "failed" => Some(TaskState::Failed),
            "blocked" => Some(TaskState::Blocked("permission".into())),
            "unknown" => None,
            _ => Some(TaskState::Working),
        };
        let ids: Vec<&str> = watched(&open, state)
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, ["blocked", "working"]);
        assert!(watched(&[], state).is_empty());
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
        let state = |m: &TaskMeta| {
            Some(if m.id.as_str() == "i9" {
                TaskState::Done
            } else {
                TaskState::Working
            })
        };
        let ids: Vec<&str> = watched(&open, state)
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, ["i9-inspect-1"]);
    }

    #[test]
    fn a_reused_pid_is_another_process() {
        let p = proc(301, 300, 100, "cargo test");
        assert!(same_proc(&proc_key(&p, NOW), &p, NOW + 1));
        assert!(!same_proc(&proc_key(&p, NOW - 600), &p, NOW));
        assert!(!same_proc("301", &p, NOW));
        assert!(!same_proc("x@1", &p, NOW));
    }

    #[test]
    fn odd_lines_and_times_are_skipped() {
        assert!(parse_ps("garbage\n  1 x 00:01 0 0 a").is_empty());
        assert_eq!(etime_secs("01-02:04:53"), Some(26 * 3600 + 4 * 60 + 53));
        assert_eq!(etime_secs("bad"), None);
        assert!(parse_cwds("").is_empty());
    }
}
