//! What each task launched: processes started in its worktree, and their
//! children. `kitchn procs` lists them; `kitchn watchdog` alerts a task's
//! sous-chef once about each command that still runs long; `kitchn stop` stops
//! one, and only one of that task's own.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use kitchn_core::{
    ActivityKind, Config, Home, Rex, RexCli, Role, TaskId, TaskMeta, TaskState, observe,
};
use serde::Serialize;

use crate::activity::note;
use crate::hook::{RunStart, run_starts};
use crate::own_waits::OwnWait;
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
pub(crate) fn etime_secs(etime: &str) -> Option<u64> {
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

/// `ps -axo pid=,ppid=,etime=,pcpu=,rss=,stat=,command=` output, without
/// zombies (state `Z`): they have exited and only wait for their parent.
fn parse_ps(ps: &str) -> Vec<Proc> {
    ps.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let pid = w.next()?.parse().ok()?;
            let parent = w.next()?.parse().ok()?;
            let secs = etime_secs(w.next()?)?;
            let cpu = w.next()?.parse().ok()?;
            let rss_kib: u64 = w.next()?.parse().ok()?;
            if w.next()?.starts_with('Z') {
                return None;
            }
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

/// `ps` output on every process, as [`parse_ps`] reads it.
fn ps_all() -> Result<String> {
    run(
        "ps",
        &["-axo", "pid=,ppid=,etime=,pcpu=,rss=,stat=,command="],
        None,
    )
}

/// The ancestors of `pid` in `ps -axo pid=,ppid=` output, nearest first,
/// without `pid` itself; a cycle or a missing parent ends the walk.
fn ancestors_in(ps: &str, pid: u32) -> Vec<u32> {
    let parents: BTreeMap<u32, u32> = ps
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
        })
        .collect();
    let mut out = Vec::new();
    let mut at = pid;
    while let Some(&parent) = parents.get(&at) {
        if parent == 0 || parent == pid || out.contains(&parent) {
            break;
        }
        out.push(parent);
        at = parent;
    }
    out
}

/// `pid`, then its ancestors in `ps -axo pid=,ppid=` output, nearest first.
fn lineage_in(ps: &str, pid: u32) -> Vec<u32> {
    std::iter::once(pid).chain(ancestors_in(ps, pid)).collect()
}

/// This process, then its ancestors, nearest first: the processes that can
/// place it in a pane. The process itself counts, since a pane's program
/// (a board, exec'd into its pane) is the process its pane started.
///
/// # Errors
/// When `ps` cannot be run.
pub(crate) fn my_lineage() -> Result<Vec<u32>> {
    let ps = run("ps", &["-axo", "pid=,ppid="], None)?;
    Ok(lineage_in(&ps, std::process::id()))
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
    let mine: BTreeSet<u32> = cwds
        .iter()
        .filter(|(_, c)| c.starts_with(worktree))
        .map(|(p, _)| *p)
        .collect();
    descendants(procs, mine)
}

/// `roots` and all their descendants, among `procs`.
fn descendants(procs: &[Proc], mut mine: BTreeSet<u32>) -> Vec<Proc> {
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

/// Kills process `pid` and everything it started, found by parent as `ps`
/// lists them now. Best effort: a list that does not read leaves the
/// caller its own child to kill.
pub fn kill_tree(pid: u32) {
    let Ok(ps) = ps_all() else {
        return;
    };
    let mut kill = std::process::Command::new("kill");
    kill.arg("-KILL")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let tree = descendants(&parse_ps(&ps), BTreeSet::from([pid]));
    if tree.is_empty() {
        return;
    }
    // One that ended meanwhile fails the command and changes nothing.
    let _ = kill.args(tree.iter().map(|p| p.pid.to_string())).status();
}

/// The work of a task whose pane runs `root` (`None`: its program ended):
/// that process tree, and with `orphans_in`, every process started in that
/// worktree whose parent is gone (adopted by launchd, pid 1), such as a
/// command its agent left running in the background, with their
/// descendants; never its agents and their helpers ([`work`]).
pub(crate) fn task_work(
    procs: &[Proc],
    cwds: &BTreeMap<u32, PathBuf>,
    root: Option<u32>,
    orphans_in: Option<&Path>,
) -> Vec<Proc> {
    let mut roots: BTreeSet<u32> = root.into_iter().collect();
    if let Some(wt) = orphans_in {
        roots.extend(
            procs
                .iter()
                .filter(|p| p.ppid == 1 && cwds.get(&p.pid).is_some_and(|c| c.starts_with(wt)))
                .map(|p| p.pid),
        );
    }
    if roots.is_empty() {
        return Vec::new();
    }
    let mine = descendants(procs, roots);
    work(&mine).into_iter().cloned().collect()
}

/// Every process on the machine and every working directory, as read at one
/// time.
pub(crate) struct Machine {
    procs: Vec<Proc>,
    cwds: BTreeMap<u32, PathBuf>,
    /// When `ps` answered, in seconds since 1970: [`Proc::secs`] counts back
    /// from it.
    pub(crate) at: u64,
    /// `lsof` exited 0: every working directory was read.
    pub(crate) complete: bool,
}

impl Machine {
    /// The processes of `worktree`: started in it, and their descendants.
    pub(crate) fn of_worktree(&self, worktree: &Path) -> Vec<Proc> {
        owned(&self.procs, &self.cwds, worktree)
    }
}

/// Programs that build and test: what kitchn slows under load.
const BUILDERS: &[&str] = &[
    "cargo",
    "rustc",
    "rustdoc",
    "clippy-driver",
    "cargo-clippy",
    "cc",
    "c++",
    "clang",
    "clang++",
    "ld",
    "ld64",
    "node",
    "npm",
    "npx",
    "pnpm",
    "yarn",
    "bun",
    "deno",
    "tsc",
    "esbuild",
    "go",
    "make",
    "ninja",
    "swiftc",
    "xcodebuild",
];

/// The build processes among `mine`, the processes of one task: its work
/// that its agent launched (a command of the agent's, never the agent or its
/// helpers, nor a process someone started in the worktree by hand) and that
/// runs a build program, and everything under one, such as the test
/// binaries `cargo test` runs.
pub(crate) fn builds(mine: &[Proc]) -> Vec<Proc> {
    let work = work(mine);
    let roots: BTreeSet<u32> = work
        .iter()
        .filter(|p| BUILDERS.contains(&p.program()))
        .filter(|p| matches!(origin(p, mine), Origin::Command(_)))
        .map(|p| p.pid)
        .collect();
    work.into_iter()
        .filter(|p| lineage(p, mine).iter().any(|q| roots.contains(&q.pid)))
        .cloned()
        .collect()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `ps` and `lsof` output read at `at`, `lsof_ok` when lsof exited 0;
/// `None` when either lists nothing, which no working machine gives: a
/// failed read is not an empty machine.
fn inventory(ps: &str, lsof: &[u8], lsof_ok: bool, at: u64) -> Option<Machine> {
    let procs = parse_ps(ps);
    let cwds = parse_cwds(&String::from_utf8_lossy(lsof));
    (!procs.is_empty() && !cwds.is_empty()).then_some(Machine {
        procs,
        cwds,
        at,
        complete: lsof_ok,
    })
}

/// A machine read from `ps` and `lsof` text, for tests.
#[cfg(test)]
pub(crate) fn fake_machine(ps: &str, lsof: &str, at: u64) -> Option<Machine> {
    inventory(ps, lsof.as_bytes(), true, at)
}

/// Every process on the machine and every working directory, now.
pub(crate) fn read_machine() -> Result<Machine> {
    let ps = ps_all()?;
    let at = unix_now();
    // lsof exits 1 when some processes cannot be read: for listing, its
    // output still counts; the watchdog wants it complete.
    let lsof = std::process::Command::new("lsof")
        .args(["-d", "cwd", "-Fpn"])
        .output()?;
    inventory(&ps, &lsof.stdout, lsof.status.success(), at)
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

/// The pid of the program a pane runs, from Rex's process report: what
/// runs in the pane is that process and its descendants. `None` once it
/// ended or the pane is gone.
pub(crate) fn program_pid(pane: Option<kitchn_core::PaneProcess>) -> Option<u32> {
    pane.and_then(|p| p.child).map(|c| c.pid)
}

/// The work `meta` runs now ([`task_work`]): what its pane runs, by the
/// process tree of the program Rex says the pane runs, and for a cook what
/// its agent left running in its worktree with no parent left. Never what
/// merely runs in the worktree: a cook and its inspections share one, a
/// cook's check is no inspection's, and a shell the owner opened there is
/// no task's. An error when Rex or the process list cannot say.
pub fn pane_work_of(rex: &impl Rex, meta: &TaskMeta) -> Result<Vec<Proc>> {
    let root = match meta.block.as_ref() {
        Some(block) => program_pid(rex.pane_process(block)?),
        None => None,
    };
    let orphans_in = match meta.role {
        Role::Cook => meta.worktree.as_deref(),
        Role::Inspector | Role::Expediter | Role::Commis | Role::Gardener | Role::Drafter => None,
    };
    if root.is_none() && orphans_in.is_none() {
        return Ok(Vec::new());
    }
    let m = read_machine()?;
    if orphans_in.is_some() && !m.complete {
        bail!("lsof could not read every process");
    }
    Ok(task_work(&m.procs, &m.cwds, root, orphans_in))
}

/// The work `meta`'s pane runs now, but kitchn's own waits (`kitchn wait`):
/// what they wait on is judged by itself. An error when Rex or `ps` does
/// not show the pane's program, whose work is then unknown.
pub fn own_work_of(home: &Home, rex: &impl Rex, meta: &TaskMeta) -> Result<Vec<Proc>> {
    let pane = match meta.block.as_ref() {
        Some(block) => rex.pane_process(block)?,
        None => None,
    };
    let root = program_pid(pane).ok_or_else(|| anyhow!("its pane runs no program"))?;
    let waits: Vec<OwnWait> = crate::own_waits::all(home)?
        .into_iter()
        .map(|(_, wait)| wait)
        .collect();
    let procs = parse_ps(&ps_all()?);
    let at = unix_now();
    if !procs.iter().any(|p| p.pid == root) {
        bail!("ps does not list its pane's program (pid {root})");
    }
    let work = task_work(&procs, &BTreeMap::new(), Some(root), None);
    Ok(without_waits(&work, &waits, at))
}

/// `work` without the `waits` in it (read at `at`), what they run
/// themselves, and the shells that only run them.
fn without_waits(work: &[Proc], waits: &[OwnWait], at: u64) -> Vec<Proc> {
    let is_wait = |p: &Proc| waits.iter().any(|w| w.is(p, at));
    let of_waits: Vec<Vec<&Proc>> = work
        .iter()
        .filter(|p| is_wait(p))
        .map(|p| lineage(p, work))
        .collect();
    let runs_a_wait = |p: &Proc| of_waits.iter().flatten().any(|q| q.pid == p.pid);
    work.iter()
        .filter(|p| !lineage(p, work).into_iter().any(is_wait))
        .filter(|p| !(is_shell(p) && runs_a_wait(p)))
        .cloned()
        .collect()
}

/// What runs for a worktree: its tasks' live agents, and the work that
/// holds it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Holders {
    /// Agents alive in its panes or in it, idle or not.
    pub agents: Vec<Proc>,
    /// Work: every other process but the agents' helpers and shells (what
    /// a shell runs counts).
    pub work: Vec<Proc>,
}

/// What among `procs` runs for `worktree`: every process in the trees of
/// the panes `panes` (the processes Rex started for them) and every one
/// working in the worktree, with their descendants.
fn holding(
    procs: &[Proc],
    cwds: &BTreeMap<u32, PathBuf>,
    worktree: &Path,
    panes: &[u32],
) -> Holders {
    let roots: BTreeSet<u32> = cwds
        .iter()
        .filter(|(_, c)| c.starts_with(worktree))
        .map(|(p, _)| *p)
        .chain(panes.iter().copied())
        .collect();
    let mine = descendants(procs, roots);
    Holders {
        agents: mine.iter().filter(|p| p.is_agent()).cloned().collect(),
        work: work(&mine)
            .into_iter()
            .filter(|p| !is_shell(p) && p.program() != "login")
            .cloned()
            .collect(),
    }
}

/// What runs for `worktree` now or in the trees of the panes `panes`
/// ([`holding`]). An error when the processes cannot all be read: a
/// partial read could miss the one that matters.
pub fn work_in(worktree: &Path, panes: &[u32]) -> Result<Holders> {
    let m = read_machine()?;
    if !m.complete {
        bail!("lsof could not read every process");
    }
    Ok(holding(&m.procs, &m.cwds, worktree, panes))
}

/// The first file under `dir` a process has open in `lsof -Fpfn` output,
/// with that process's id. Working folders (`cwd`) are left out: whose they
/// are is judged by [`holding`].
fn open_in(lsof: &str, dir: &Path) -> Option<(u32, PathBuf)> {
    let (mut pid, mut fd) = (None, "");
    for l in lsof.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid = p.trim().parse().ok();
        } else if let Some(f) = l.strip_prefix('f') {
            fd = f;
        } else if let (Some(n), Some(p)) = (l.strip_prefix('n'), pid)
            && fd != "cwd"
            && Path::new(n).starts_with(dir)
        {
            return Some((p, PathBuf::from(n)));
        }
    }
    None
}

/// A process with a file open under `dir` now (its working folder aside),
/// with the file. An error when `lsof` could not read every process: a
/// partial read could miss the one that matters.
pub fn open_under(dir: &Path) -> Result<Option<(u32, PathBuf)>> {
    let out = std::process::Command::new("lsof").arg("-Fpfn").output()?;
    if !out.status.success() {
        bail!("lsof could not read every open file");
    }
    Ok(open_in(&String::from_utf8_lossy(&out.stdout), dir))
}

/// What a task waits on, from its work ([`pane_work_of`]): the longest
/// running command that is not a shell (a shell only waits on what it
/// runs), else the longest running process, as `just check (4m)`.
#[must_use]
pub fn waiting_on(work: &[Proc]) -> Option<String> {
    let p = work
        .iter()
        .filter(|p| !is_shell(p))
        .max_by_key(|p| p.secs)
        .or_else(|| work.iter().max_by_key(|p| p.secs))?;
    Some(format!(
        "{} ({})",
        one_line(&p.command, 60),
        p.running_for()
    ))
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

/// A process as `kitchn procs --json` lists it.
#[derive(Serialize)]
struct Listed<'a> {
    #[serde(flatten)]
    proc: &'a Proc,
    kind: ProcKind,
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
        let v: BTreeMap<_, Vec<Listed<'_>>> = all
            .iter()
            .map(|(k, (_, mine))| {
                let listed = mine
                    .iter()
                    .map(|p| Listed {
                        proc: p,
                        kind: kind_of(p, mine),
                    })
                    .collect();
                (k, listed)
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    if all.is_empty() {
        println!("no task has anything running");
    }
    for (task, (what, mine)) in &all {
        println!("{what} ({task})");
        for p in mine {
            let tag = match kind_of(p, mine) {
                ProcKind::Agent => "◆",
                ProcKind::Helper => "·",
                ProcKind::Work => " ",
            };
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
                    Some(TaskState::Starting | TaskState::Working | TaskState::Blocked(_)) => true,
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

pub(crate) fn is_shell(p: &Proc) -> bool {
    SHELLS.contains(&p.program().trim_start_matches('-'))
}

/// `p` and its ancestors among `mine`, nearest first.
pub(crate) fn lineage<'a>(p: &'a Proc, mine: &'a [Proc]) -> Vec<&'a Proc> {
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

/// Programs the agents run for themselves, not as a command.
const AGENT_TOOLS: &[&str] = &["caffeinate", "rg"];

/// The settings that mark the agent harness's own git watcher: a long-lived
/// `git -c protocol.ext.allow=never -c core.alternateRefsCommand=…` it keeps
/// on the checkout, and the `sh -c 'exec 3<&0; "$@" & …' sh git …` shells
/// that run and stop it. An agent's commands set neither.
const HARNESS_GIT_SAFE: &str = "protocol.ext.allow=never";
const HARNESS_GIT_REFS: &str = "core.alternateRefsCommand=";

/// Whether `p` is the agent harness's git watcher or one of its shells, by
/// their arguments: they run git with both settings.
fn is_harness_git(p: &Proc) -> bool {
    let words = || p.command.split_whitespace();
    words().any(|w| w == "git" || w.ends_with("/git"))
        && words().any(|w| w == HARNESS_GIT_SAFE)
        && words().any(|w| w.starts_with(HARNESS_GIT_REFS))
}

/// Runtimes and launchers whose program is the script or package they run
/// (`node …/mcp-server.js`, `npx @modelcontextprotocol/server-git`).
const RUNNERS: &[&str] = &[
    "node", "npx", "npm", "pnpm", "yarn", "bun", "bunx", "deno", "python", "python3", "uv", "uvx",
    "pipx",
];

/// The program a process runs, by name: its executable's, or for a runtime
/// the script or package it runs (its first word that is not a flag or a
/// launcher's `exec`/`dlx`/`run`/`x`). Never any other word of its arguments.
fn program_names(p: &Proc) -> Vec<&str> {
    let mut words = p.command.split_whitespace();
    let exe = words.next().unwrap_or_default();
    let exe = exe.rsplit('/').next().unwrap_or(exe);
    let mut names = vec![exe];
    if RUNNERS.contains(&exe)
        && let Some(script) =
            words.find(|w| !w.starts_with('-') && !matches!(*w, "exec" | "dlx" | "run" | "x"))
    {
        names.push(script.rsplit('/').next().unwrap_or(script));
        // A scoped package names its scope before the slash.
        if let Some(scope) = script.strip_prefix('@') {
            names.push(scope.split('/').next().unwrap_or(scope));
        }
    }
    names
}

/// Whether a program's name is a tool server's (MCP), such as
/// `github-mcp-server`, `mcp-proxy` or `@modelcontextprotocol/…`.
fn names_mcp(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "modelcontextprotocol" || name.split(['-', '_', '.']).any(|part| part == "mcp")
}

/// One of an agent's own helpers, decided by the program itself (its name,
/// or the harness git watcher's settings), never by words in its
/// arguments: `python train.py /data/mcp` is work. Only the agent's direct
/// children are read this way ([`kind_of`]), except the git watcher, and a
/// launcher the agent started that runs a tool server ([`launches_mcp`]);
/// what runs under a helper is a helper too, and what runs under a shell the
/// agent started (`mcp-sync.py` from its Bash tool) is work.
fn is_agent_helper(p: &Proc) -> bool {
    AGENT_TOOLS.contains(&p.program())
        || is_harness_git(p)
        || program_names(p).into_iter().any(names_mcp)
}

/// How many launchers deep a tool server is looked for under the agent.
const LAUNCHER_DEPTH: u8 = 4;

/// Whether `p` is a runtime launcher (`node launcher.js`, `uvx …`) that runs
/// a tool server: a child whose program names MCP, directly or through more
/// launchers, never through a shell.
fn launches_mcp(p: &Proc, mine: &[Proc], depth: u8) -> bool {
    depth > 0
        && RUNNERS.contains(&p.program())
        && mine
            .iter()
            .filter(|q| q.ppid == p.pid && q.pid != p.pid)
            .any(|q| {
                program_names(q).into_iter().any(names_mcp)
                    || launches_mcp(q, mine, depth.saturating_sub(1))
            })
}

/// What one of a task's processes is. `kitchn procs`, the watchdog and
/// tidy all go by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcKind {
    /// An agent kitchn launched, or what runs it (the pane's shell).
    Agent,
    /// An agent's own helper or what runs under one: a tool server, a tool,
    /// the harness's git watcher.
    Helper,
    /// Work the task started: a command, or what it left running.
    Work,
}

/// What `p` is among `mine`, the processes of its task.
pub fn kind_of(p: &Proc, mine: &[Proc]) -> ProcKind {
    let runs_an_agent = mine
        .iter()
        .filter(|a| a.is_agent())
        .any(|a| lineage(a, mine).iter().any(|q| q.pid == p.pid));
    if runs_an_agent {
        return ProcKind::Agent;
    }
    // The harness's git watcher can outlive its shell; other helpers are
    // known by being the agent's own children (below).
    if is_harness_git(p) {
        return ProcKind::Helper;
    }
    match origin(p, mine) {
        Origin::AgentHelper => ProcKind::Helper,
        Origin::Command(_) | Origin::NoAgent => ProcKind::Work,
    }
}

/// The task's work among `mine`: every process but its agents and their
/// helpers.
pub fn work(mine: &[Proc]) -> Vec<&Proc> {
    mine.iter()
        .filter(|p| kind_of(p, mine) == ProcKind::Work)
        .collect()
}

/// How a process came to run, as its lineage shows.
enum Origin<'a> {
    /// An agent ran a command in this process, its child: a shell, or the
    /// command itself when it replaced its shell (`exec`).
    Command(&'a Proc),
    /// Under an agent's own helper, or the agent itself.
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
        Some(child) if !is_agent_helper(child) && !launches_mcp(child, mine, LAUNCHER_DEPTH) => {
            Origin::Command(child)
        }
        Some(_) | None => Origin::AgentHelper,
    }
}

/// The processes the watchdog may alert about, running longer than `limit`
/// seconds: neither an agent nor its ancestor (the pane's shell), nor a
/// shell, nor an agent's helper; and only the top one of each such tree (a
/// hung `cargo test`, not also its test binary).
fn long_running(mine: &[Proc], limit: u64) -> Vec<&Proc> {
    let long: BTreeSet<u32> = work(mine)
        .into_iter()
        .filter(|p| p.secs > limit && !is_shell(p))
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
pub(crate) fn proc_key(p: &Proc, now: u64) -> String {
    format!("{}@{}", p.pid, now.saturating_sub(p.secs))
}

/// `ps` gives whole seconds, so a start read twice can differ by one.
pub(crate) const START_SLACK_SECS: u64 = 2;

/// Whether `key` (from [`proc_key`]) is `p`, read at `now`.
pub(crate) fn same_proc(key: &str, p: &Proc, now: u64) -> bool {
    let Some((pid, start)) = key.split_once('@') else {
        return false;
    };
    let began = now.saturating_sub(p.secs);
    pid.parse() == Ok(p.pid)
        && start
            .parse::<u64>()
            .is_ok_and(|s| s.abs_diff(began) <= START_SLACK_SECS)
}

/// Words that run the program after them.
const WRAPPERS: &[&str] = &[
    "command", "env", "eval", "exec", "nice", "nohup", "sudo", "time",
];

/// Whether `command` runs `program`: the first word of one of its pieces
/// (`a && b | c`), past wrappers and `VAR=value`.
fn runs_program(command: &str, program: &str) -> bool {
    command
        .split(['\n', ';', '&', '|', '(', ')', '`'])
        .filter_map(|piece| {
            piece
                .split_whitespace()
                .find(|w| !w.contains('=') && !WRAPPERS.contains(w))
        })
        .any(|first| {
            let first = first.trim_matches(['\'', '"']);
            first.rsplit('/').next().unwrap_or(first) == program
        })
}

/// The agent's command that launched `p`, from the task's run `log`: the one
/// command that started when `p`'s launching process did and runs `p`'s
/// program. `None` when no agent command launched it or the log does not
/// single one out.
fn launched_by(p: &Proc, mine: &[Proc], log: &str, now: u64) -> Option<RunStart> {
    let launcher = match origin(p, mine) {
        Origin::Command(launcher) => launcher,
        Origin::AgentHelper | Origin::NoAgent => return None,
    };
    let began = now.saturating_sub(launcher.secs);
    let mut at_launch = run_starts(log).into_iter().filter(|r| {
        runs_program(&r.command, p.program())
            && unix_from_utc(&r.at).is_some_and(|at| {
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
    /// The process it is about.
    of: Proc,
    key: String,
    /// For the sous-chef.
    text: String,
    /// For the task's activity feed.
    note: String,
}

/// Whitespace runs as one space, secrets out, at most `max` characters:
/// the alert goes to the sous-chef and the feed.
fn one_line(text: &str, max: usize) -> String {
    kitchn_core::redact(text)
        .split_whitespace()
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
                of: p.clone(),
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

/// A confirmed sweep's hold on the house (`watchdog.lock`), so two sweeps
/// never send the same alert: an exclusive lock the operating system holds
/// on the open file and frees when the sweep ends, however it ends, so a
/// live sweep keeps it however long it runs. The file stays; it names the
/// holder's pid and start for whoever looks.
struct SweepLock {
    file: std::fs::File,
}

impl Drop for SweepLock {
    fn drop(&mut self) {
        // Unlocked here, not only by closing: a child forked meanwhile by
        // another thread shares this open file, and flock keeps the lock
        // until every copy is closed.
        let _ = self.file.unlock();
    }
}

impl SweepLock {
    /// Takes the lock for this process; `None` when a live sweep holds it.
    fn take(home: &Home) -> Result<Option<Self>> {
        let path = home.root().join("watchdog.lock");
        let mut file = kitchn_core::private::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| anyhow!("opening {}: {e}", path.display()))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(anyhow!("locking {}: {e}", path.display()));
            }
        }
        file.set_len(0)
            .and_then(|()| writeln!(file, "{} {}", std::process::id(), unix_now()))
            .map_err(|e| anyhow!("writing {}: {e}", path.display()))?;
        Ok(Some(Self { file }))
    }
}

/// One watchdog sweep over the `watched` tasks against `machine`. With
/// `confirm`, holds the house's sweep lock (skipping the sweep when another
/// holds it), sends each alert through `tell` and records the ones sent;
/// without, prints them and writes nothing. An incomplete `machine` skips
/// the sweep.
fn sweep(
    home: &Home,
    watched: &[&TaskMeta],
    machine: &Machine,
    limit: u64,
    confirm: bool,
    tell: &mut impl FnMut(&TaskMeta, &str) -> Result<()>,
) -> Result<()> {
    if !machine.complete {
        eprintln!("kitchn watchdog: sweep skipped: lsof could not read every process");
        return Ok(());
    }
    let _lock = if confirm {
        let Some(lock) = SweepLock::take(home)? else {
            eprintln!(
                "kitchn watchdog: sweep skipped: another holds {}",
                home.root().join("watchdog.lock").display()
            );
            return Ok(());
        };
        Some(lock)
    } else {
        None
    };
    // kitchn's own waits last as long as what they wait on, which is
    // watched itself.
    let waits = crate::own_waits::all(home)?;
    if confirm {
        crate::own_waits::prune(&waits, &machine.procs, machine.at);
    }
    for m in watched {
        let Some(wt) = m.worktree.as_deref() else {
            continue;
        };
        // As recorded now, under the lock: an earlier sweep may have saved.
        let m = &home.load(&m.id)?;
        let alerted: Vec<String> = m
            .extra
            .get("alerted_procs")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let mine = owned(&machine.procs, &machine.cwds, wt);
        let log = crate::hook::task_log(home, &m.id);
        let mut due = alerts(m, &alerted, &mine, &log, machine.at, limit);
        due.retain(|a| !waits.iter().any(|(_, w)| w.is(&a.of, machine.at)));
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
            // Recorded only once sent: an alert that failed stays due.
            match tell(m, &a.text) {
                Ok(()) => {
                    note(home, m, ActivityKind::Guard, &a.note);
                    keep.push(a.key);
                }
                Err(e) => eprintln!("kitchn watchdog: {}: alert not sent: {e}", m.id),
            }
        }
        if keep != alerted {
            // Only the alert keys, over the record as it is now.
            home.update(&m.id, |current| {
                current
                    .extra
                    .insert("alerted_procs".into(), serde_json::json!(keep));
            })?;
        }
    }
    Ok(())
}

/// `kitchn watchdog [--confirm]`: one alert to its task's sous-chef per
/// process of the task's worktree that runs long, with the choices; nothing
/// is stopped. Skips done, failed and released tasks and those whose state
/// cannot be read; when the processes cannot all be read, or another sweep
/// is under way, skips the sweep.
pub fn run_watchdog(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let limit = u64::from(Config::load(&home)?.process_alert_minutes) * 60;
    if limit == 0 {
        return Ok(());
    }
    let rex = RexCli::from_env();
    let (open, _) = home.open_tasks()?;
    let tasks = watched(&open, |m| match observe(&home, m, &rex) {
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
        crate::sous::tell(
            &m.root,
            &crate::outbox::Sender::Kitchn(crate::outbox::Source::Heartbeat),
            text,
        )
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
    // The program only: a command line can carry a brief or a secret.
    let _ = kitchn_core::private::append_line(
        home.root().join("stops.log"),
        &format!(
            "{}\t{task}\t{pid}\t{}\t{}",
            now_utc(),
            p.running_for(),
            p.program()
        ),
    );
    println!("stopped {} (pid {pid}) of {task}", p.program());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestors_walk_up_and_stop_at_a_cycle_or_the_top() {
        let ps = "  1     0\n 50     1\n 60    50\n 70    60\n 80    81\n 81    80\n";
        assert_eq!(ancestors_in(ps, 70), [60, 50, 1]);
        assert_eq!(ancestors_in(ps, 1), Vec::<u32>::new());
        assert_eq!(ancestors_in(ps, 80), [81]);
        assert_eq!(ancestors_in(ps, 999), Vec::<u32>::new());
        assert_eq!(ancestors_in("", 70), Vec::<u32>::new());
    }

    #[test]
    fn a_lineage_starts_with_the_process_itself() {
        let ps = "  1     0\n 50     1\n 60    50\n 70    60\n 80    81\n 81    80\n";
        assert_eq!(lineage_in(ps, 70), [70, 60, 50, 1]);
        assert_eq!(lineage_in(ps, 80), [80, 81]);
        // Unlisted, or no `ps` lines: only itself.
        assert_eq!(lineage_in(ps, 999), [999]);
        assert_eq!(lineage_in("", 70), [70]);
    }

    const PS: &str = "  100     1 17:49:39   0.0  20480 Ss   /bin/zsh
  200   100 17:49:30   1.2 102400 S+   claude --resume
  300   200    45:00 339.3 512000 R+   /w/i103/target/debug/deps/fstp_api_testkit-e16 --quiet
  301   300    44:59  10.0   1024 S    /usr/bin/some-child
  302   300    44:00   0.0      0 Z+   <defunct>
  400     1    01:00   0.0   1024 S    /elsewhere/prog";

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
        assert_eq!(
            owned(&procs, &cwds(), Path::new("/w/none")),
            [] as [Proc; 0]
        );
    }

    /// A cook and its inspections in one worktree, under Rex (pid 90): the
    /// cook's pane (shell, claude, the shell its Bash tool opened, `just
    /// check` and cargo), another inspection's pane, whose runner still runs codex; a `sleep`
    /// the cook's agent left behind, adopted by launchd; and a shell the
    /// owner opened in the worktree from a terminal of their own.
    const SHARED: &str = "  100    90 01:00:00   0.0  1024 Ss   -zsh
  200   100    59:00   1.0  1024 S+   claude --settings {}
  210   200    02:00   0.0  1024 S    /bin/zsh -c just check
  220   210    01:59  90.0  1024 R    cargo clippy --workspace
  500    90    30:00   0.0  1024 Ss   kitchn headless --agent codex
  510   500    30:00   5.0  1024 S    codex exec -s read-only --json
  600     1    40:00   0.0  1024 S    sleep 300
  700   650    10:00   0.0  1024 Ss   -fish";

    #[test]
    fn a_pane_owns_its_own_tree_not_its_worktree() {
        let procs = parse_ps(SHARED);
        let cwds = parse_cwds(
            "p100\nn/w/i7\np200\nn/w/i7\np210\nn/w/i7\np220\nn/w/i7\np600\nn/w/i7\np700\nn/w/i7\n",
        );
        let wt = Some(Path::new("/w/i7"));
        let pids = |v: Vec<Proc>| v.iter().map(|p| p.pid).collect::<Vec<_>>();
        // By worktree alone, the cook's check is the inspection's too.
        assert_eq!(owned(&procs, &cwds, Path::new("/w/i7")).len(), 6);
        // By pane: the inspection's program ended, so nothing of it runs.
        assert_eq!(task_work(&procs, &cwds, None, None), [] as [Proc; 0]);
        // The cook's: its check, and the server its agent left behind; not
        // the shell the owner opened in the worktree.
        assert_eq!(
            pids(task_work(&procs, &cwds, Some(100), wt)),
            [210, 220, 600]
        );
        assert_eq!(pids(task_work(&procs, &cwds, None, wt)), [600]);
        // A runner still in front: its agent and itself are no work.
        assert_eq!(task_work(&procs, &cwds, Some(500), None), [] as [Proc; 0]);
        // A pid that no longer runs has no tree.
        assert_eq!(task_work(&procs, &cwds, Some(999), None), [] as [Proc; 0]);
    }

    #[test]
    fn what_a_task_waits_on_is_its_oldest_command_past_the_shells() {
        let work = [
            proc(210, 200, 250, "/bin/zsh -c eval 'just check'"),
            proc(211, 210, 245, "just check"),
            proc(212, 211, 30, "cargo clippy --workspace"),
        ];
        assert_eq!(waiting_on(&work).as_deref(), Some("just check (4m)"));
        let shell = [proc(300, 1, 40, "/bin/sh ./backfill.sh")];
        assert_eq!(
            waiting_on(&shell).as_deref(),
            Some("/bin/sh ./backfill.sh (40s)")
        );
        assert_eq!(waiting_on(&[]), None);
    }

    #[test]
    fn builds_are_build_programs_and_what_runs_under_them_never_agents() {
        let ps = "  100     1 10:00   0.0  2048 Ss   /bin/zsh
  200   100 10:00   1.0  2048 S+   claude --resume
  210   200 09:00   0.0  2048 S    node /x/github-mcp-server.js
  300   200 01:00  90.0  2048 S    /bin/zsh -c cargo test
  310   300 01:00  90.0  2048 R    /h/.cargo/bin/cargo test
  320   310 00:50 300.0  2048 R    /w/t/target/debug/deps/app-1a2b
  330   310 00:40  99.0  2048 R    rustc --crate-name app
  400   200 00:30   1.0  2048 S    /bin/zsh -c python3 serve.py
  410   400 00:30   1.0  2048 S    python3 serve.py
  500     1 00:30  50.0  2048 R    /h/.cargo/bin/cargo build
  510   500 00:30  50.0  2048 R    rustc --crate-name by_hand";
        let procs = parse_ps(ps);
        // 500 was started in the worktree by hand, not by the agent.
        let cwds = parse_cwds("p100\nn/w/t\np500\nn/w/t\n");
        let mine = owned(&procs, &cwds, Path::new("/w/t"));
        let pids: Vec<u32> = builds(&mine).iter().map(|p| p.pid).collect();
        assert_eq!(pids, [310, 320, 330]);
        // Another worktree's processes are never its builds.
        assert_eq!(
            builds(&owned(&procs, &cwds, Path::new("/w/other"))),
            [] as [Proc; 0]
        );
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

    #[test]
    fn an_alerted_command_line_is_one_line_without_secrets() {
        assert_eq!(
            one_line("curl  https://u:p@api.acme.test/x?k=v\n --token abc", 160),
            "curl https://[redacted]@api.acme.test/x?[redacted] --token [redacted]"
        );
        assert_eq!(one_line("cargo   test", 5), "cargo");
        assert_eq!(one_line("", 160), "");
    }

    #[test]
    fn a_worktree_is_held_by_its_live_agents_and_work_in_its_panes_or_in_it_not_by_shells() {
        let procs = vec![
            // Pane 10: login, zsh, an idle claude and its tool server.
            proc(10, 1, 9, "login -pf me"),
            proc(11, 10, 9, "-zsh"),
            proc(12, 11, 9, "claude --resume"),
            proc(13, 12, 9, "node mcp-server.js"),
            // Pane 20: a restored shell running nothing.
            proc(20, 1, 9, "login -pf me"),
            proc(21, 20, 9, "-zsh"),
            // Pane 30: a shell running a build somewhere else.
            proc(30, 1, 9, "login -pf me"),
            proc(31, 30, 9, "-zsh"),
            proc(32, 31, 9, "cargo build"),
            // The owner's shell in the worktree, and an editor there.
            proc(40, 1, 9, "-zsh"),
            proc(41, 1, 9, "vim src/main.rs"),
        ];
        let cwds = parse_cwds(
            "p11\nn/w/i89\np12\nn/w/i89\np32\nn/elsewhere\np40\nn/w/i89\np41\nn/w/i89/src\n",
        );
        let pids = |found: &[Proc]| found.iter().map(|p| p.pid).collect::<Vec<_>>();
        let work = |h: Holders| pids(&h.work);
        let agents = |h: Holders| pids(&h.agents);
        let wt = Path::new("/w/i89");
        let in_it: Vec<_> = procs.iter().filter(|p| p.pid != 41).cloned().collect();
        assert_eq!(
            work(holding(&in_it, &cwds, wt, &[10, 20])),
            Vec::<u32>::new()
        );
        assert_eq!(agents(holding(&in_it, &cwds, wt, &[10, 20])), [12]);
        assert_eq!(
            agents(holding(&in_it, &cwds, wt, &[20])),
            [12],
            "its agent works in it"
        );
        assert_eq!(work(holding(&in_it, &cwds, wt, &[10, 30])), [32]);
        assert_eq!(work(holding(&procs, &cwds, wt, &[])), [41]);
        let other = holding(&procs, &cwds, Path::new("/w/other"), &[20]);
        assert_eq!(
            (work(other.clone()), agents(other)),
            (Vec::new(), Vec::new())
        );
    }

    #[test]
    fn a_file_open_under_the_worktree_is_found_but_a_working_folder_is_not() {
        let lsof = "p10\nfcwd\nn/w/i89\nftxt\nn/usr/bin/zsh\np20\nf3\nn/w/i890/x\nftxt\nn/w/i89/target/debug/app\n";
        assert_eq!(
            open_in(lsof, Path::new("/w/i89")),
            Some((20, PathBuf::from("/w/i89/target/debug/app")))
        );
        assert_eq!(open_in("p10\nfcwd\nn/w/i89\n", Path::new("/w/i89")), None);
        assert_eq!(open_in("", Path::new("/w/i89")), None);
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
            proc(250, 200, 7_100, "node /opt/tools/mcp-server.js"),
        ];
        procs.extend_from_slice(more);
        Machine {
            procs,
            cwds: parse_cwds(&format!("p100\nn{WT}\np999\nn/elsewhere\n")),
            at: NOW,
            complete: true,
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
            Ok(())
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
    fn kitchn_s_own_waits_are_no_work_but_what_runs_beside_them_is() {
        let wait = [OwnWait {
            pid: 301,
            start: NOW - 60,
        }];
        let waiting = vec![
            proc(300, 200, 60, "/bin/zsh -c eval 'kitchn wait acme-i7'"),
            proc(301, 300, 60, "kitchn wait acme-i7"),
            proc(302, 301, 0, "rex block call"),
        ];
        assert_eq!(without_waits(&waiting, &wait, NOW), []);
        assert_eq!(without_waits(&[], &wait, NOW), []);
        // Not recorded as a wait, or another process with its pid.
        assert_eq!(without_waits(&waiting, &[], NOW).len(), 3);
        assert_eq!(without_waits(&waiting, &wait, NOW + 60).len(), 3);
        let mut busy = waiting;
        busy.push(proc(303, 300, 60, "just bench"));
        let left: Vec<u32> = without_waits(&busy, &wait, NOW)
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(left, [303]);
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
            complete: true,
        };
        assert_eq!(sweep_once(&home, "t1", &later, true), [] as [String; 0]);
    }

    #[test]
    fn kitchns_own_wait_is_left_alone_and_what_only_looks_like_it_is_not() {
        let (_t, home, _) = setup(&[]);
        let m = machine(&[
            proc(300, 200, 2_401, "/bin/zsh -c kitchn wait-proc 42"),
            proc(301, 300, 2_400, "/u/bin/kitchn wait-proc 42"),
            proc(310, 200, 2_401, "/bin/zsh -c ./kitchn wait-proc 42"),
            proc(311, 310, 2_400, "./kitchn wait-proc 42"),
            proc(320, 200, 2_401, "/bin/zsh -c cargo test"),
            proc(321, 320, 2_400, "cargo test"),
        ]);
        let wait = |start| crate::own_waits::OwnWait { pid: 301, start };
        let _own = crate::own_waits::register(&home, wait(NOW - 2_400))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let pids = |sent: Vec<String>| {
            [301, 311, 321].map(|pid| sent.iter().any(|t| t.contains(&format!("(pid {pid})"))))
        };
        assert_eq!(pids(sweep_once(&home, "t1", &m, true)), [false, true, true]);
        // The pid now another process's: that one is reported.
        let _old = crate::own_waits::register(&home, wait(NOW - 9_000))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            pids(sweep_once(&home, "t1", &m, true)),
            [true, false, false],
            "the others were reported before"
        );
    }

    #[test]
    fn the_watchdogs_alert_save_keeps_a_protection_made_meanwhile() {
        let (_t, home, m) = setup(&[start(2_401, "cargo test")]);
        let mut sent = 0;
        sweep(
            &home,
            &[&m],
            &machine(&hung_test()),
            LIMIT,
            true,
            &mut |t, _| {
                // Protected while the alert went out.
                home.update(&t.id, |r| {
                    r.extra
                        .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
                })?;
                sent += 1;
                Ok(())
            },
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let back = home.load(&m.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(sent, 1);
        assert!(back.extra_str("protected_at").is_some());
        assert!(
            back.extra
                .get("alerted_procs")
                .is_some_and(|v| v.as_array().is_some_and(|a| a.len() == 1))
        );
    }

    #[test]
    fn an_old_command_with_no_live_process_is_never_alerted() {
        // The symptom: a sed and a heredoc whose end hooks never fired.
        let (_t, home, _) = setup(&[
            start(3_600, "sed -n 1p f"),
            start(3_500, "cat > f <<'EOF'\nx\nEOF"),
        ]);
        assert_eq!(
            sweep_once(&home, "t1", &machine(&[]), true),
            [] as [String; 0]
        );
        // The agent, its pane shell and its tool server run long, but are not
        // commands.
        assert_eq!(long_running(&machine(&[]).procs, LIMIT), [] as [&Proc; 0]);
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
        // A cargo build started at the same time does not name it.
        let (_t, home, _) = setup(&[start(1_500, "cargo build")]);
        let run = machine(&[
            proc(300, 200, 1_500, "/bin/zsh -c node /opt/cargo/server.js"),
            proc(301, 300, 1_500, "node /opt/cargo/server.js"),
        ]);
        let sent = sweep_once(&home, "t1", &run, true);
        assert_eq!(sent.len(), 1, "{sent:?}");
        let text = sent.first().map_or("", String::as_str);
        assert!(
            text.contains("has `node /opt/cargo/server.js` (pid 301)"),
            "{text}"
        );
        assert!(!text.contains("launched by"), "{text}");
    }

    #[test]
    fn only_one_matching_command_names_the_launcher() {
        // An ls started alongside does not run cargo: cargo test is named.
        let (_t, home, _) = setup(&[start(2_401, "cargo test"), start(2_400, "ls")]);
        let sent = sweep_once(&home, "t1", &machine(&hung_test()), true);
        assert!(
            sent.first()
                .is_some_and(|t| t.contains("launched by the agent's command `cargo test`")),
            "{sent:?}"
        );
        // Two cargo commands started together: neither is named.
        let (_t, home, _) = setup(&[start(2_401, "cargo test"), start(2_400, "cargo build")]);
        let sent = sweep_once(&home, "t1", &machine(&hung_test()), true);
        assert!(
            sent.first().is_some_and(|t| !t.contains("launched by")),
            "{sent:?}"
        );
    }

    #[test]
    fn a_command_runs_the_programs_of_its_pieces() {
        assert!(runs_program(
            "cd x && FOO=1 time cargo test | tee out",
            "cargo"
        ));
        assert!(runs_program(
            "cd x && FOO=1 time cargo test | tee out",
            "tee"
        ));
        assert!(runs_program("eval 'cargo test'", "cargo"));
        assert!(runs_program("/usr/bin/sed -n 1p f", "sed"));
        assert!(!runs_program("node /opt/cargo/server.js", "cargo"));
        assert!(!runs_program("", "cargo"));
    }

    #[test]
    fn a_preview_leaves_the_task_files_byte_identical() {
        let (_t, home, _) = setup(&[start(2_401, "cargo test")]);
        let before = files(home.root());
        assert_eq!(
            sweep_once(&home, "t1", &machine(&hung_test()), false),
            [] as [String; 0]
        );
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
        let ps = "  100     1 02:00:00   0.0  1024 Ss -zsh";
        assert!(inventory(ps, lsof.as_bytes(), true, NOW).is_some_and(|m| m.complete));
        assert!(inventory(ps, lsof.as_bytes(), false, NOW).is_some_and(|m| !m.complete));
        assert!(inventory(ps, b"", true, NOW).is_none());
        assert!(inventory("", lsof.as_bytes(), true, NOW).is_none());
    }

    #[test]
    fn an_incomplete_lsof_read_changes_nothing() {
        let (_t, home, _) = setup(&[start(2_401, "cargo test")]);
        let before = files(home.root());
        let partial = Machine {
            complete: false,
            ..machine(&hung_test())
        };
        assert_eq!(sweep_once(&home, "t1", &partial, true), [] as [String; 0]);
        assert_eq!(files(home.root()), before);
    }

    #[test]
    fn an_exited_unreaped_child_is_not_running() {
        let ps = "  300   200    45:00   0.0      0 Z+   <defunct>\n  301   200    45:00   0.0   1024 S+   cargo test";
        let pids: Vec<u32> = parse_ps(ps).iter().map(|p| p.pid).collect();
        assert_eq!(pids, [301]);
    }

    #[test]
    fn a_command_that_replaced_its_shell_is_watched() {
        // zsh -c 'exec cargo test': cargo is the agent's direct child.
        // The hook logs the agent's command; zsh runs it as `zsh -c '…'`.
        let (_t, home, _) = setup(&[start(2_401, "exec cargo test")]);
        let m = machine(&[
            proc(300, 200, 2_401, "cargo test"),
            proc(
                301,
                300,
                1_300,
                "/w/t1/target/debug/deps/kitchn-0a1b --quiet",
            ),
        ]);
        let sent = sweep_once(&home, "t1", &m, true);
        assert_eq!(sent.len(), 1, "{sent:?}");
        let text = sent.first().map_or("", String::as_str);
        assert!(text.contains("has `cargo test` (pid 300)"), "{text}");
        assert!(
            text.contains("launched by the agent's command `exec cargo test`"),
            "{text}"
        );
        assert_eq!(sweep_once(&home, "t1", &m, true), [] as [String; 0]);
    }

    /// The harness's git watcher and the shell that runs it, as `ps` shows
    /// them.
    const HARNESS_GIT: &str = "/Applications/Xcode.app/Contents/Developer/usr/bin/git -c protocol.ext.allow=never -c core.alternateRefsCommand=f() { git --git-dir=\"$1\" for-each-ref --format='%(objectname)'; }; f -c submodule.recurse=false -c gc.auto=0";
    const HARNESS_SH: &str = "/bin/sh -c exec 3<&0; \"$@\" & watcher=$!; (read -r _ <&3; kill 0) & stopper=$!; wait $watcher; kill $stopper sh /usr/bin/git -c protocol.ext.allow=never -c core.alternateRefsCommand=f() { git --git-dir=\"$1\" for-each-ref; }; f -c gc.auto=0";

    #[test]
    fn the_harness_git_watcher_is_an_agent_helper_wherever_it_runs() {
        let (_t, home, _) = setup(&[]);
        // Under the agent, and left over without one: never task work.
        let m = machine(&[
            proc(259, 200, 7_000, HARNESS_SH),
            proc(260, 259, 7_000, HARNESS_GIT),
            proc(262, 259, 7_000, HARNESS_SH),
            proc(261, 1, 7_000, HARNESS_GIT),
        ]);
        let mut cwds = m.cwds.clone();
        cwds.insert(261, PathBuf::from(WT));
        let mine = owned(&m.procs, &cwds, Path::new(WT));
        let kinds: Vec<(u32, ProcKind)> = mine.iter().map(|p| (p.pid, kind_of(p, &mine))).collect();
        assert_eq!(
            kinds,
            [
                (100, ProcKind::Agent),
                (200, ProcKind::Agent),
                (250, ProcKind::Helper),
                (259, ProcKind::Helper),
                (260, ProcKind::Helper),
                (262, ProcKind::Helper),
                (261, ProcKind::Helper),
            ]
        );
        assert_eq!(work(&mine), [] as [&Proc; 0]);
        let m = Machine { cwds, ..m };
        assert_eq!(sweep_once(&home, "t1", &m, true), [] as [String; 0]);
    }

    #[test]
    fn a_command_that_only_mentions_mcp_is_work() {
        let m = machine(&[
            proc(300, 200, 9_000, "python train.py /data/mcp"),
            proc(301, 200, 9_000, "/w/t1/post.py --to mcp"),
            // A tool server left without its agent is not the agent's.
            proc(302, 1, 9_000, "node /opt/tools/mcp-server.js"),
            // Its own: by the package the launcher runs.
            proc(303, 200, 9_000, "npx -y @modelcontextprotocol/server-git"),
        ]);
        let mut cwds = m.cwds.clone();
        cwds.insert(302, PathBuf::from(WT));
        let mine = owned(&m.procs, &cwds, Path::new(WT));
        let pids: Vec<u32> = work(&mine).iter().map(|p| p.pid).collect();
        assert_eq!(pids, [300, 301, 302]);
        assert!(names_mcp("github-mcp-server") && names_mcp("mcp"));
        assert!(!names_mcp("train.py") && !names_mcp("mcpx"));
    }

    #[test]
    fn a_user_script_named_like_a_tool_server_from_a_shell_is_work() {
        let m = machine(&[
            proc(300, 200, 9_000, "/bin/zsh -c python3 mcp-sync.py"),
            proc(301, 300, 9_000, "python3 mcp-sync.py"),
            proc(302, 200, 9_000, "/bin/bash -c ./mcp-sync.py --all"),
            proc(303, 302, 9_000, "/w/t1/mcp-sync.py --all"),
        ]);
        let mine = owned(&m.procs, &m.cwds, Path::new(WT));
        let kinds: Vec<(u32, ProcKind)> = mine.iter().map(|p| (p.pid, kind_of(p, &mine))).collect();
        assert_eq!(
            kinds,
            [
                (100, ProcKind::Agent),
                (200, ProcKind::Agent),
                (250, ProcKind::Helper),
                (300, ProcKind::Work),
                (301, ProcKind::Work),
                (302, ProcKind::Work),
                (303, ProcKind::Work),
            ]
        );
    }

    #[test]
    fn a_tool_server_behind_a_generic_launcher_is_a_helper() {
        let m = machine(&[
            // claude → node launcher.js → mcp-server, and what it runs.
            proc(300, 200, 9_000, "node /opt/tools/launcher.js"),
            proc(301, 300, 9_000, "/opt/tools/bin/mcp-server --stdio"),
            proc(302, 301, 9_000, "git status"),
            // Through two launchers.
            proc(310, 200, 9_000, "uvx --from tools run"),
            proc(311, 310, 9_000, "python3 -m serve"),
            proc(312, 311, 9_000, "python3 /opt/tools/mcp_fetch.py"),
            // A launcher whose child names no tool server: work.
            proc(320, 200, 9_000, "node build.js"),
            proc(321, 320, 9_000, "esbuild --watch"),
            // A shell between agent and script: work.
            proc(330, 200, 9_000, "/bin/zsh -c node run.js"),
            proc(331, 330, 9_000, "node run.js"),
            proc(332, 331, 9_000, "mcp-server --stdio"),
        ]);
        let mine = owned(&m.procs, &m.cwds, Path::new(WT));
        let kinds: Vec<(u32, ProcKind)> = mine
            .iter()
            .filter(|p| p.pid >= 300)
            .map(|p| (p.pid, kind_of(p, &mine)))
            .collect();
        assert_eq!(
            kinds,
            [
                (300, ProcKind::Helper),
                (301, ProcKind::Helper),
                (302, ProcKind::Helper),
                (310, ProcKind::Helper),
                (311, ProcKind::Helper),
                (312, ProcKind::Helper),
                (320, ProcKind::Work),
                (321, ProcKind::Work),
                (330, ProcKind::Work),
                (331, ProcKind::Work),
                (332, ProcKind::Work),
            ]
        );
    }

    #[test]
    fn a_git_the_agent_runs_and_a_long_background_child_are_work() {
        let fetch = proc(300, 200, 9_000, "git fetch origin");
        let alias = proc(
            301,
            200,
            9_000,
            "git -c core.alternateRefsCommand=true fetch",
        );
        let script = proc(302, 200, 25_200, "/bin/bash ./long-backfill.sh");
        let m = machine(&[fetch, alias, script]);
        let mine = owned(&m.procs, &m.cwds, Path::new(WT));
        let pids: Vec<u32> = work(&mine).iter().map(|p| p.pid).collect();
        assert_eq!(pids, [300, 301, 302]);
        let named = proc(
            1,
            0,
            1,
            "/usr/bin/gitx -c protocol.ext.allow=never -c core.alternateRefsCommand=x",
        );
        assert!(!is_harness_git(&named), "it runs git");
    }

    #[test]
    fn an_agents_tool_server_and_tools_are_not_watched() {
        let (_t, home, _) = setup(&[]);
        let m = machine(&[
            proc(
                260,
                200,
                7_000,
                "npm exec @modelcontextprotocol/server-github",
            ),
            proc(261, 260, 7_000, "node /n/server-github/dist/index.js"),
            proc(270, 200, 7_000, "caffeinate -i -w 200"),
        ]);
        assert_eq!(sweep_once(&home, "t1", &m, true), [] as [String; 0]);
    }

    #[test]
    fn a_failed_alert_stays_due_until_one_is_sent() {
        let (_t, home, _) = setup(&[start(2_401, "cargo test")]);
        let m = machine(&hung_test());
        let task = home
            .load(&TaskId::new("t1").unwrap_or_else(|e| unreachable!("{e}")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        // The sweep's lock file names its holder; records are the rest.
        let records = |home: &Home| {
            let mut all = files(home.root());
            all.remove(&home.root().join("watchdog.lock"));
            all
        };
        let before = records(&home);
        let mut tries = 0;
        sweep(&home, &[&task], &m, LIMIT, true, &mut |_, _| {
            tries += 1;
            Err(anyhow!("rex is down"))
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(tries, 1);
        assert_eq!(records(&home), before, "nothing recorded");
        assert_eq!(sweep_once(&home, "t1", &m, true).len(), 1);
        assert_eq!(sweep_once(&home, "t1", &m, true), [] as [String; 0]);
    }

    #[test]
    fn a_live_sweep_keeps_its_lock_however_old_its_record() {
        let (_t, home, _) = setup(&[]);
        let path = home.root().join("watchdog.lock");
        let held = SweepLock::take(&home)
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!("the lock is free"));
        assert_eq!(
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|c| c.split_whitespace().next().map(str::to_owned)),
            Some(std::process::id().to_string())
        );
        // Its record says it started long ago: a live holder keeps it anyway.
        std::fs::write(&path, "4242 0\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(SweepLock::take(&home).ok().flatten().is_none());
        // Its sweep ends: the operating system frees it for the next.
        drop(held);
        assert!(SweepLock::take(&home).ok().flatten().is_some());
    }

    #[test]
    fn a_lock_file_left_by_a_sweep_that_died_is_taken() {
        let (_t, home, _) = setup(&[]);
        let path = home.root().join("watchdog.lock");
        std::fs::write(&path, "garbage").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(SweepLock::take(&home).ok().flatten().is_some());
        assert!(
            std::fs::read_to_string(&path)
                .is_ok_and(|c| c.starts_with(&std::process::id().to_string()))
        );
    }

    #[test]
    fn a_held_lock_skips_the_confirmed_sweep() {
        let (_t, home, _) = setup(&[start(2_401, "cargo test")]);
        let held = SweepLock::take(&home).ok().flatten();
        assert!(held.is_some());
        assert_eq!(
            sweep_once(&home, "t1", &machine(&hung_test()), true),
            [] as [String; 0]
        );
        drop(held);
        assert_eq!(
            sweep_once(&home, "t1", &machine(&hung_test()), true).len(),
            1
        );
        assert!(
            SweepLock::take(&home).ok().flatten().is_some(),
            "the sweep frees its lock"
        );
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
        assert_eq!(parse_ps("garbage\n  1 x 00:01 0 0 a"), [] as [Proc; 0]);
        assert_eq!(etime_secs("01-02:04:53"), Some(26 * 3600 + 4 * 60 + 53));
        assert_eq!(etime_secs("bad"), None);
        assert!(parse_cwds("").is_empty());
    }
}
