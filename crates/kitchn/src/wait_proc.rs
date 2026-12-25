//! `kitchn wait-proc <pid>`: blocks until a process the task launched
//! exits, then prints how it ended and the last lines of its log, so an
//! agent waits on its build or test without a sleep loop.
//!
//! Only a process of the task's own is waited on: one its worktree runs (as
//! `kitchn procs` lists them), or a `kitchn job` it owns. A job's exit code
//! is the one kitchn's wrapper wrote; any other process's is unknown (it is
//! not kitchn's child), and is said to be.
//!
//! While it waits, `tasks/<id>/waiting.json` says so: the heartbeat counts
//! the task as waiting, not idle, as long as the waiter is alive and its
//! timeout has not passed. The file is removed when the wait ends, and
//! `waited.at` keeps when that was: a task is idle from then, not from the
//! turn before.

use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, TaskId};
use serde::{Deserialize, Serialize};

use crate::jobs::{Job, JobState};
use crate::procs::{Proc, START_SLACK_SECS};
use crate::util::{Exit, now_secs};

/// How often the process is looked at.
const POLL: Duration = Duration::from_secs(1);

/// The exit code when the timeout runs out first.
const TIMED_OUT: u8 = 124;

/// The most log lines printed.
pub const MAX_LINES: usize = 200;

/// How much of a log's end is read for its last lines.
const LOG_TAIL_BYTES: u64 = 64 * 1024;

/// The marker's file in a task's folder.
const MARKER: &str = "waiting.json";

/// The file in a task's folder holding when its latest wait ended.
const WAITED_AT: &str = "waited.at";

/// What is waited on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// A job the task owns: its exit code is known.
    Job(Box<Job>),
    /// Another process of the task's, started at `start` (seconds since
    /// 1970): a pid alive with another start is another process.
    Process {
        /// Its pid.
        pid: u32,
        /// When it started.
        start: u64,
        /// Its program's file name.
        program: String,
    },
}

impl Target {
    fn pid(&self) -> u32 {
        match self {
            Self::Job(job) => job.pid,
            Self::Process { pid, .. } => *pid,
        }
    }

    fn program(&self) -> &str {
        match self {
            Self::Job(job) => job
                .command
                .first()
                .map_or(job.name.as_str(), |p| p.rsplit('/').next().unwrap_or(p)),
            Self::Process { program, .. } => program,
        }
    }

    /// Its log: `log` when given, else a job's own.
    fn log<'a>(&'a self, log: Option<&'a Path>) -> Option<&'a Path> {
        log.or(match self {
            Self::Job(job) => Some(job.log.as_path()),
            Self::Process { .. } => None,
        })
    }
}

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Waited {
    /// The process ended, with its exit code when kitchn knows it.
    Exited(Option<i32>),
    /// The timeout ran out first.
    TimedOut,
}

/// What `task` may wait on as `pid`: its own job with that pid (the one
/// the live `pid` is, by its start time; the latest, once `pid` has ended),
/// else one of its processes (`procs`), started at `start_of(pid)`.
/// Refused otherwise.
pub(crate) fn target_of(
    task: &TaskId,
    pid: u32,
    jobs: &[Job],
    procs: &[Proc],
    start_of: impl Fn(u32) -> Result<Option<u64>>,
) -> Result<Target> {
    let live = start_of(pid)?;
    let is_job =
        |j: &&Job| j.pid == pid && live.is_none_or(|s| s.abs_diff(j.started) <= START_SLACK_SECS);
    if let Some(job) = jobs.iter().rev().find(is_job) {
        if &job.owner != task {
            bail!(
                "pid {pid} is job {} of {}, not {task}'s: wait only on your own",
                job.id,
                job.owner
            );
        }
        return Ok(Target::Job(Box::new(job.clone())));
    }
    let Some(p) = procs.iter().find(|p| p.pid == pid) else {
        bail!("pid {pid} is not running for {task}: kitchn procs {task} lists what is");
    };
    if p.is_agent() {
        bail!("pid {pid} is the agent itself ({})", p.program());
    }
    let Some(start) = live else {
        bail!("pid {pid} ended before kitchn could look at it; its exit code is unknown");
    };
    Ok(Target::Process {
        pid,
        start,
        program: p.program().to_owned(),
    })
}

/// How `target` ended: `None` while it runs.
fn ended(
    target: &Target,
    start_of: &impl Fn(u32) -> Result<Option<u64>>,
) -> Result<Option<Waited>> {
    match target {
        Target::Job(job) => Ok(match crate::jobs::state(job)? {
            JobState::Running => None,
            // A code kitchn captured; an end read from the log has none.
            st @ (JobState::Ended(_) | JobState::Failed(_) | JobState::Gone) => {
                Some(Waited::Exited(st.exit()))
            }
        }),
        Target::Process { pid, start, .. } => {
            let same = start_of(*pid)?.is_some_and(|s| s.abs_diff(*start) <= START_SLACK_SECS);
            Ok((!same).then_some(Waited::Exited(None)))
        }
    }
}

/// Waits until `target` ends or `timeout` runs out, looking every `poll`.
pub(crate) fn wait_for(
    target: &Target,
    timeout: Duration,
    poll: Duration,
    start_of: impl Fn(u32) -> Result<Option<u64>>,
) -> Result<Waited> {
    let began = Instant::now();
    loop {
        if let Some(waited) = ended(target, &start_of)? {
            return Ok(waited);
        }
        let spent = began.elapsed();
        if spent >= timeout {
            return Ok(Waited::TimedOut);
        }
        std::thread::sleep(poll.min(timeout.saturating_sub(spent)));
    }
}

/// When `pid` started, if it runs, as `ps` reads it.
fn start_of(pid: u32) -> Result<Option<u64>> {
    Ok(crate::jobs::seen(pid)?.map(|s| s.start))
}

/// The last `n` lines of a log, secrets out; empty when it cannot be read.
pub(crate) fn last_lines(path: &Path, n: usize) -> Vec<String> {
    let Ok(mut f) = fs::File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let from = len.saturating_sub(LOG_TAIL_BYTES);
    if f.seek(SeekFrom::Start(from)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if f.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().skip(usize::from(from > 0)).collect();
    lines
        .iter()
        .skip(lines.len().saturating_sub(n))
        .map(|l| kitchn_core::redact(l).into_owned())
        .collect()
}

/// The line that says how the wait ended.
pub(crate) fn verdict_line(target: &Target, waited: Waited, timeout_minutes: u64) -> String {
    let (pid, program) = (target.pid(), target.program());
    match waited {
        Waited::Exited(Some(0)) => format!("pid {pid} ({program}) exited 0"),
        Waited::Exited(Some(code)) => format!("pid {pid} ({program}) failed: exit {code}"),
        Waited::Exited(None) => format!(
            "pid {pid} ({program}) ended; its exit code is unknown: only a command started with kitchn job start keeps one"
        ),
        Waited::TimedOut => {
            format!("pid {pid} ({program}) still runs after {timeout_minutes} min")
        }
    }
}

/// The exit code `kitchn wait-proc` ends with: the process's own when it
/// failed, [`TIMED_OUT`] when the timeout ran out, else 0.
pub(crate) fn exit_code(waited: Waited) -> Option<u8> {
    match waited {
        Waited::Exited(None | Some(0)) => None,
        Waited::Exited(Some(code)) => Some(u8::try_from(code).unwrap_or(1).max(1)),
        Waited::TimedOut => Some(TIMED_OUT),
    }
}

/// The marker a waiting task leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    /// The waiter's own pid.
    pub waiter: u32,
    /// The process it waits on.
    pub pid: u32,
    /// Until when it waits at most, in seconds since 1970.
    pub until: u64,
}

/// The marker's path for `task`.
fn marker_path(home: &Home, task: &TaskId) -> PathBuf {
    home.task_dir(task).join(MARKER)
}

/// Records when the wait ended and removes the marker, however it ends short
/// of the waiter being killed.
struct MarkerGuard {
    marker: PathBuf,
    waited_at: PathBuf,
}

impl Drop for MarkerGuard {
    fn drop(&mut self) {
        // The end first: a heartbeat that finds no marker finds the end.
        if let Err(e) = record_end(&self.waited_at, &kitchn_core::now_utc_millis()) {
            eprintln!("kitchn: when this wait ended is not recorded: {e}");
        }
        let _ = fs::remove_file(&self.marker);
    }
}

/// Writes `at` to `path`, renamed into place: a heartbeat never reads half
/// a time.
fn record_end(path: &Path, at: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("at.{}.tmp", std::process::id()));
    kitchn_core::private::write(&tmp, at)?;
    fs::rename(&tmp, path)
}

/// When `task`'s latest `kitchn wait-proc` ended, if one did.
#[must_use]
pub fn waited_at(home: &Home, task: &TaskId) -> Option<String> {
    let at = fs::read_to_string(home.task_dir(task).join(WAITED_AT)).ok()?;
    let at = at.trim();
    (!at.is_empty()).then(|| at.to_owned())
}

/// Writes `task`'s marker; it goes, and the end is recorded, when the guard
/// is dropped.
fn mark_waiting(home: &Home, task: &TaskId, marker: &Marker) -> Result<MarkerGuard> {
    let path = marker_path(home, task);
    kitchn_core::private::write(&path, serde_json::to_string(marker)?)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(MarkerGuard {
        marker: path,
        waited_at: home.task_dir(task).join(WAITED_AT),
    })
}

/// Whether `task` waits in `kitchn wait-proc` at `now` (seconds since
/// 1970): its marker is there, its timeout has not passed and its waiter
/// is alive (`alive`).
pub fn waiting_with(home: &Home, task: &TaskId, now: u64, alive: impl Fn(u32) -> bool) -> bool {
    fs::read_to_string(marker_path(home, task))
        .ok()
        .and_then(|t| serde_json::from_str::<Marker>(&t).ok())
        .is_some_and(|m| now < m.until && alive(m.waiter))
}

/// [`waiting_with`] now, the waiter looked up with `ps`.
#[must_use]
pub fn waiting(home: &Home, task: &TaskId) -> bool {
    waiting_with(home, task, now_secs(), |pid| {
        crate::jobs::seen(pid).is_ok_and(|s| s.is_some())
    })
}

/// The options of `kitchn wait-proc`.
pub struct WaitArgs<'a> {
    /// The process.
    pub pid: u32,
    /// Give up after this many minutes.
    pub timeout_minutes: u64,
    /// The log whose last lines are printed (a job's own by default).
    pub log: Option<&'a Path>,
    /// How many of them.
    pub lines: usize,
    /// The task it runs for; `KR_TASK` by default.
    pub task: Option<&'a str>,
}

/// `kitchn wait-proc <pid> [--timeout <min>] [--log <file>] [--lines <n>]`.
///
/// # Errors
/// When the task or its processes cannot be read, the process is not the
/// task's, or [`Exit`] with the process's failing exit code, or 124 when
/// the timeout ran out.
pub fn run(args: &WaitArgs<'_>) -> Result<()> {
    let home = Home::from_env()?;
    let raw = match args.task {
        Some(t) => t.to_owned(),
        None => std::env::var("KR_TASK")
            .ok()
            .filter(|v| !v.is_empty())
            .context("no task: pass --task <id>, or run it from a kitchn tab (KR_TASK)")?,
    };
    let task = TaskId::new(&raw)?;
    let meta = home.load(&task)?;
    let (jobs, _) = crate::jobs::load_all(&home)?;
    let procs = crate::procs::of_task(&meta)?;
    let target = target_of(&task, args.pid, &jobs, &procs, start_of)?;
    let timeout = Duration::from_secs(args.timeout_minutes.saturating_mul(60));
    let _guard = mark_waiting(
        &home,
        &task,
        &Marker {
            waiter: std::process::id(),
            pid: args.pid,
            until: now_secs().saturating_add(timeout.as_secs()),
        },
    )?;
    let waited = wait_for(&target, timeout, POLL, start_of)?;
    println!("{}", verdict_line(&target, waited, args.timeout_minutes));
    if let Some(log) = target.log(args.log) {
        let lines = last_lines(log, args.lines.min(MAX_LINES));
        if !lines.is_empty() {
            println!("--- last {} lines of {} ---", lines.len(), log.display());
            for line in lines {
                println!("{line}");
            }
        }
    }
    match exit_code(waited) {
        Some(code) => Err(Exit(code).into()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command};

    use super::*;

    fn task(id: &str) -> TaskId {
        TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn proc(pid: u32, command: &str) -> Proc {
        Proc {
            pid,
            ppid: 1,
            secs: 5,
            cpu: 0.0,
            mem_mib: 1,
            command: command.into(),
        }
    }

    fn job(home: &Home, dir: &Path, owner: &str, command: &[&str]) -> (Job, Child) {
        let words: Vec<String> = command.iter().map(|w| (*w).to_owned()).collect();
        crate::jobs::start_in(
            home,
            task(owner),
            None,
            crate::jobs::JobRun {
                log: &dir.join("log"),
                cwd: dir,
                command: &words,
            },
            crate::job_log::Watch::default(),
            None,
        )
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// A fake process: `sh -c <script>`, a child of the test.
    fn spawn(script: &str) -> Child {
        Command::new("/bin/sh")
            .args(["-c", script])
            .spawn()
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    const SHORT: Duration = Duration::from_millis(20);

    #[test]
    fn a_job_is_waited_on_until_it_exits_with_its_code_and_log() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let (j, mut child) = job(
            &home,
            tmp.path(),
            "acme-1",
            &[
                "sh",
                "-c",
                "sleep 0.3; echo compiled; echo 'error: 2 tests failed'; exit 3",
            ],
        );
        let target = target_of(
            &task("acme-1"),
            j.pid,
            std::slice::from_ref(&j),
            &[],
            start_of,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let waited = wait_for(&target, Duration::from_secs(20), SHORT, start_of)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = child.wait();
        assert_eq!(waited, Waited::Exited(Some(3)));
        assert_eq!(exit_code(waited), Some(3));
        assert_eq!(
            verdict_line(&target, waited, 60),
            format!("pid {} (sh) failed: exit 3", j.pid)
        );
        assert_eq!(
            last_lines(target.log(None).unwrap_or(Path::new("/none")), 1),
            ["error: 2 tests failed"]
        );
    }

    #[test]
    fn another_process_ends_with_an_unknown_code() {
        let mut child = spawn("sleep 0.3");
        let pid = child.id();
        let procs = [proc(pid, "/bin/sh -c sleep 0.3")];
        let target = target_of(&task("acme-1"), pid, &[], &procs, start_of)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let reaper = std::thread::spawn(move || child.wait());
        let waited = wait_for(&target, Duration::from_secs(20), SHORT, start_of)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = reaper.join();
        assert_eq!(waited, Waited::Exited(None));
        assert_eq!(exit_code(waited), None);
        assert!(verdict_line(&target, waited, 60).contains("exit code is unknown"));
    }

    #[test]
    fn the_timeout_ends_the_wait_with_124() {
        let mut child = spawn("sleep 30");
        let pid = child.id();
        let procs = [proc(pid, "sleep 30")];
        let target = target_of(&task("acme-1"), pid, &[], &procs, start_of)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let waited = wait_for(&target, Duration::from_millis(100), SHORT, start_of)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(waited, Waited::TimedOut);
        assert_eq!(exit_code(waited), Some(TIMED_OUT));
        assert_eq!(
            verdict_line(&target, waited, 5),
            format!("pid {pid} (sleep) still runs after 5 min")
        );
    }

    #[test]
    fn a_reused_pid_reads_as_ended() {
        let target = Target::Process {
            pid: 42,
            start: 1_000,
            program: "cargo".into(),
        };
        let reused = wait_for(&target, Duration::from_secs(5), SHORT, |_| Ok(Some(2_000)));
        assert_eq!(reused.ok(), Some(Waited::Exited(None)));
        let same = wait_for(&target, Duration::ZERO, SHORT, |_| Ok(Some(1_001)));
        assert_eq!(same.ok(), Some(Waited::TimedOut));
    }

    #[test]
    fn only_the_tasks_own_processes_and_jobs_are_waited_on() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let (theirs, mut child) = job(&home, tmp.path(), "acme-2", &["sleep", "5"]);
        let at = theirs.started;
        let started = move |_| Ok(Some(at));
        let refused = target_of(
            &task("acme-1"),
            theirs.pid,
            std::slice::from_ref(&theirs),
            &[],
            started,
        );
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            refused
                .err()
                .is_some_and(|e| e.to_string().contains("not acme-1's")),
            "another task's job"
        );
        let missing = target_of(&task("acme-1"), 77, &[], &[proc(78, "cargo")], started);
        assert!(
            missing
                .err()
                .is_some_and(|e| e.to_string().contains("kitchn procs acme-1"))
        );
        let agent = target_of(&task("acme-1"), 78, &[], &[proc(78, "claude")], started);
        assert!(agent.is_err(), "the agent is not waited on");
        let gone = target_of(&task("acme-1"), 78, &[], &[proc(78, "cargo")], |_| Ok(None));
        assert!(
            gone.err()
                .is_some_and(|e| e.to_string().contains("ended before"))
        );
    }

    #[test]
    fn a_job_whose_pid_now_belongs_to_another_process_is_not_waited_on() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let (mut old, mut child) = job(&home, tmp.path(), "acme-2", &["sleep", "5"]);
        let _ = child.kill();
        let _ = child.wait();
        old.started = 1_000;
        let jobs = [old.clone()];
        let procs = [proc(old.pid, "cargo test")];
        // acme-2's old job held this pid; acme-1's own process has it now.
        let mine = target_of(&task("acme-1"), old.pid, &jobs, &procs, |_| Ok(Some(5_000)))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(mine, Target::Process { start: 5_000, .. }));
        // The same pid, still the job's process: the job.
        let same = target_of(&task("acme-2"), old.pid, &jobs, &[], |_| Ok(Some(1_001)))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(same, Target::Job(_)));
        // Ended: the latest job it was, with its exit code.
        let ended = target_of(&task("acme-2"), old.pid, &jobs, &[], |_| Ok(None))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(ended, Target::Job(_)));
    }

    #[test]
    fn a_waiting_marker_counts_while_its_waiter_lives_and_its_timeout_holds() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = task("acme-1");
        fs::create_dir_all(home.task_dir(&id)).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!waiting_with(&home, &id, 100, |_| true), "no marker");
        let marker = Marker {
            waiter: 9,
            pid: 10,
            until: 200,
        };
        let before = kitchn_core::now_utc_millis();
        {
            let _guard = mark_waiting(&home, &id, &marker).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(waited_at(&home, &id), None, "it has not ended");
            assert!(waiting_with(&home, &id, 100, |pid| pid == 9));
            assert!(!waiting_with(&home, &id, 200, |_| true), "timed out");
            assert!(!waiting_with(&home, &id, 100, |_| false), "waiter gone");
        }
        assert!(
            !marker_path(&home, &id).exists(),
            "the marker goes with the wait"
        );
        let ended = waited_at(&home, &id).unwrap_or_default();
        assert!(ended >= before, "ended {ended}, began {before}");
        let left = fs::read_dir(home.task_dir(&id)).map_or(0, Iterator::count);
        assert_eq!(left, 1, "no temporary file stays");
    }

    #[test]
    fn last_lines_are_bounded_and_redacted() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = tmp.path().join("log");
        let token = crate::util::fake_github_token();
        let text = format!("{}\nend\ntoken {token}\n", "x".repeat(70_000));
        fs::write(&path, text).unwrap_or_else(|e| unreachable!("{e}"));
        let lines = last_lines(&path, 5);
        assert_eq!(lines.len(), 2, "the cut first line is dropped: {lines:?}");
        assert_eq!(lines.first().map(String::as_str), Some("end"));
        assert!(!lines.concat().contains(&token));
        assert_eq!(last_lines(&tmp.path().join("none"), 5), [] as [String; 0]);
        assert_eq!(last_lines(&path, 0), [] as [String; 0]);
    }
}
