//! `kitchn job`: long-running background commands an agent starts (a
//! posting script, a keep-alive loop), recorded in the house so the owner
//! sees them on the board, and tidy and dishwash never end the task that
//! owns one while it runs.
//!
//! `kitchn job start` runs the command detached: in a process group of its
//! own, its input from `/dev/null`, its output and errors appended to its
//! log, hang-ups ignored, under a small `sh` that writes the command's exit
//! code when it ends. `kitchn job add` records a process already running.
//! Each record is `<home>/jobs/<n>.json`.
//!
//! A job's state is read, never stored: running while its pid is alive with
//! the start time recorded (a reused pid is another process), ended or
//! failed by the exit code kitchn captured, else gone.

use std::fmt;
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::{Config, Home, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::procs::{START_SLACK_SECS, etime_secs};
use crate::util::{now_secs, utc_from_unix};

/// Runs the command (`$1…`) and writes its exit code to `$0` once it ends,
/// through a temporary file so a reader never sees half of it. Hang-ups are
/// ignored, by it and so by the command: closing a tab ends neither.
const WRAPPER: &str = r#"trap '' HUP; "$@"; s=$?; (umask 077; printf '%s\n' "$s" > "$0.part") && mv -f "$0.part" "$0""#;

/// How long `kitchn job stop` waits after TERM before it sends KILL.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// How much of a log's end is read for its last line.
const TAIL_BYTES: u64 = 8 * 1024;

/// The longest last line kept for the board, in characters.
const LINE_CHARS: usize = 200;

/// The longest name, in characters.
const NAME_CHARS: usize = 60;

/// A job's number, as `kitchn job list` shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(u32);

impl JobId {
    /// Job number `n` (the board's demo names its own).
    #[must_use]
    pub const fn of(n: u32) -> Self {
        Self(n)
    }

    /// Its number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // As the number, padding and all.
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for JobId {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        s.parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .map(Self)
            .ok_or_else(|| anyhow!("{s:?} is not a job: a number from kitchn job list"))
    }
}

/// One background job, as recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    /// Its number.
    pub id: JobId,
    /// The task, or the sous-chef (`<project>-sous`), it belongs to.
    pub owner: TaskId,
    /// A short name for the board.
    pub name: String,
    /// The command, word by word (a process added: its command line).
    pub command: Vec<String>,
    /// The process kitchn watches.
    pub pid: u32,
    /// Its process group.
    pub pgid: u32,
    /// When the process started, in seconds since 1970: a pid alive with
    /// another start is another process.
    pub started: u64,
    /// The same, in UTC.
    pub started_at: String,
    /// Where its output goes.
    pub log: PathBuf,
    /// The folder it runs in.
    pub cwd: PathBuf,
    /// Where its exit code is written: only for a job kitchn started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_file: Option<PathBuf>,
    /// When `kitchn job stop` stopped it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<String>,
    /// When its sous-chef was told it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_told: Option<String>,
    /// The log's change time (seconds since 1970) when its sous-chef was
    /// told it went quiet: told again only once the log changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_told: Option<u64>,
}

/// What a job is doing now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    /// Its process is alive, the one recorded.
    Running,
    /// It ended with exit code 0.
    Ended,
    /// It ended with this exit code.
    Failed(i32),
    /// Not running, and how it ended is unknown.
    Gone,
}

impl JobState {
    /// Its one word: `running`, `ended`, `failed` or `gone`.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Ended => "ended",
            Self::Failed(_) => "failed",
            Self::Gone => "gone",
        }
    }

    /// Its exit code, when kitchn captured one.
    #[must_use]
    pub const fn exit(self) -> Option<i32> {
        match self {
            Self::Ended => Some(0),
            Self::Failed(code) => Some(code),
            Self::Running | Self::Gone => None,
        }
    }
}

impl fmt::Display for JobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(code) => write!(f, "failed (exit {code})"),
            Self::Running | Self::Ended | Self::Gone => f.write_str(self.word()),
        }
    }
}

impl Serialize for JobState {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.word())
    }
}

/// A process as `ps` reads it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    /// When it started, in seconds since 1970.
    pub(crate) start: u64,
    pgid: u32,
    /// Its owner's user id.
    uid: u32,
    command: String,
}

/// A `ps -o stat=,etime=,pgid=,uid=,command=` line read at `now`; `None`
/// for a zombie, which has ended and only waits for its parent.
fn parse_seen(line: &str, now: u64) -> Result<Option<Seen>> {
    let mut words = line.split_whitespace();
    let (Some(stat), Some(etime), Some(pgid), Some(uid)) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        bail!("ps gave {line:?}");
    };
    if stat.starts_with('Z') {
        return Ok(None);
    }
    let secs = etime_secs(etime).ok_or_else(|| anyhow!("ps gave {line:?}"))?;
    Ok(Some(Seen {
        start: now.saturating_sub(secs),
        pgid: pgid.parse().with_context(|| format!("ps gave {line:?}"))?,
        uid: uid.parse().with_context(|| format!("ps gave {line:?}"))?,
        command: words.collect::<Vec<_>>().join(" "),
    }))
}

/// Process `pid` now, if it runs. An error when `ps` cannot be run.
pub(crate) fn seen(pid: u32) -> Result<Option<Seen>> {
    let out = kitchn_core::child::output(
        Command::new("ps").args([
            "-o",
            "stat=,etime=,pgid=,uid=,command=",
            "-p",
            &pid.to_string(),
        ]),
        std::time::Duration::from_secs(30),
    )
    .context("running ps")?;
    let now = now_secs();
    let text = String::from_utf8_lossy(&out.stdout);
    // ps exits 1 and prints nothing for a pid that does not run.
    match text.lines().find(|l| !l.trim().is_empty()) {
        Some(line) => parse_seen(line, now),
        None if out.status.success() || out.status.code() == Some(1) => Ok(None),
        None => bail!(
            "ps -p {pid} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

/// Whether `s` is the process `job` recorded: started when it did.
fn is_same(job: &Job, s: &Seen) -> bool {
    s.start.abs_diff(job.started) <= START_SLACK_SECS
}

/// The exit code kitchn's `sh` wrote for `job`, if it has.
fn exit_code(job: &Job) -> Option<i32> {
    let path = job.exit_file.as_deref()?;
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// What `job` is doing now. An error when `ps` cannot be run.
///
/// # Errors
/// When the process list cannot be read.
pub fn state(job: &Job) -> Result<JobState> {
    let ended = |code: i32| {
        if code == 0 {
            JobState::Ended
        } else {
            JobState::Failed(code)
        }
    };
    if let Some(code) = exit_code(job) {
        return Ok(ended(code));
    }
    if seen(job.pid)?.is_some_and(|s| is_same(job, &s)) {
        return Ok(JobState::Running);
    }
    // It may have ended between the two reads.
    Ok(exit_code(job).map_or(JobState::Gone, ended))
}

/// The house's folder of jobs.
fn dir(home: &Home) -> PathBuf {
    home.root().join("jobs")
}

/// A job's record.
fn record_path(home: &Home, id: JobId) -> PathBuf {
    dir(home).join(format!("{id}.json"))
}

/// Every job recorded, by number, and why some records could not be read.
///
/// # Errors
/// When the folder exists and cannot be listed.
pub fn load_all(home: &Home) -> Result<(Vec<Job>, Vec<String>)> {
    let dir = dir(home);
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), Vec::new())),
        Err(e) => return Err(anyhow!("listing {}: {e}", dir.display())),
    };
    let mut jobs = Vec::new();
    let mut bad = Vec::new();
    for entry in entries {
        let path = entry
            .with_context(|| format!("listing {}", dir.display()))?
            .path();
        let numbered = path.extension().is_some_and(|e| e == "json")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.parse::<JobId>().is_ok());
        if !numbered {
            continue;
        }
        match fs::read_to_string(&path)
            .map_err(anyhow::Error::from)
            .and_then(|t| serde_json::from_str::<Job>(&t).map_err(anyhow::Error::from))
        {
            Ok(job) => jobs.push(job),
            Err(e) => bad.push(format!("{}: {e}", path.display())),
        }
    }
    jobs.sort_by_key(|j| j.id);
    Ok((jobs, bad))
}

/// Job `id`.
///
/// # Errors
/// When it is not recorded or its record cannot be read.
pub fn load(home: &Home, id: JobId) -> Result<Job> {
    let path = record_path(home, id);
    let text = fs::read_to_string(&path)
        .with_context(|| format!("no job {id} (kitchn job list shows them)"))?;
    serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
}

/// Writes `job` over its record, all at once.
fn save(home: &Home, job: &Job) -> Result<()> {
    let tmp = dir(home).join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    kitchn_core::private::write(&tmp, serde_json::to_string_pretty(job)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    let path = record_path(home, job.id);
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// Records `job` under the next free number, never over another's record:
/// two kitchns recording at once get two numbers.
fn record_new(home: &Home, job: Job) -> Result<Job> {
    let dir = dir(home);
    kitchn_core::private::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result = link_new(home, &dir, &tmp, job);
    let _ = fs::remove_file(&tmp);
    result
}

/// [`record_new`]'s attempts: `job` written to `tmp`, then linked as the
/// record of the number after the highest in `dir`, which fails rather
/// than replace a record another kitchn linked first.
fn link_new(home: &Home, dir: &Path, tmp: &Path, mut job: Job) -> Result<Job> {
    for _ in 0..100 {
        let highest = fs::read_dir(dir)
            .with_context(|| format!("listing {}", dir.display()))?
            .filter_map(|e| e.ok()?.path().file_stem()?.to_str()?.parse::<JobId>().ok())
            .max()
            .map_or(0, |id| id.0);
        job.id = JobId(highest.checked_add(1).context("no job number left")?);
        kitchn_core::private::write(tmp, serde_json::to_string_pretty(&job)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        match fs::hard_link(tmp, record_path(home, job.id)) {
            Ok(()) => return Ok(job),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => bail!("recording job {}: {e}", job.id),
        }
    }
    bail!("could not find a free job number")
}

/// The job's owner: `task`, else `KR_TASK`; a task or a sous-chef kitchn
/// knows.
fn owner(home: &Home, task: Option<&str>) -> Result<TaskId> {
    let raw = match task {
        Some(t) => t.to_owned(),
        None => std::env::var("KR_TASK")
            .ok()
            .filter(|v| !v.is_empty())
            .context("no owner: pass --task <id>, or run it from a kitchn tab (KR_TASK)")?,
    };
    let id = TaskId::new(&raw)?;
    if home.load(&id).is_ok() || crate::sous::of_task(home, id.as_str()).is_some() {
        Ok(id)
    } else {
        bail!("{id} is neither a task nor a sous-chef of this house")
    }
}

/// `path`, from `cwd` when relative.
fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

/// A name for the board: `name` when given (one line, at most
/// [`NAME_CHARS`]), else the program's file name.
fn job_name(name: Option<&str>, program: &str) -> Result<String> {
    match name {
        Some(n) if n.trim().is_empty() || n.chars().any(char::is_control) => {
            bail!("a job's name is one line of text")
        }
        Some(n) if n.chars().count() > NAME_CHARS => {
            bail!("a job's name has at most {NAME_CHARS} characters")
        }
        Some(n) => Ok(n.trim().to_owned()),
        None => Ok(program.rsplit('/').next().unwrap_or(program).to_owned()),
    }
}

/// Starts `command` detached in `cwd` for `owner` and records it. The
/// child is returned so a caller that stays can reap it.
pub(crate) fn start_in(
    home: &Home,
    owner: TaskId,
    name: Option<&str>,
    log: &Path,
    cwd: &Path,
    command: &[String],
) -> Result<(Job, Child)> {
    let Some(program) = command.first() else {
        bail!("no command: kitchn job start --log <file> -- <command…>");
    };
    let name = job_name(name, program)?;
    let log = absolute(cwd, log);
    if let Some(parent) = log.parent() {
        kitchn_core::private::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let out = kitchn_core::private::options()
        .create(true)
        .append(true)
        .open(&log)
        .with_context(|| format!("opening the log {}", log.display()))?;
    let err = out.try_clone()?;
    let jobs = dir(home);
    kitchn_core::private::create_dir_all(&jobs)
        .with_context(|| format!("creating {}", jobs.display()))?;
    let exit = jobs.join(format!("{}.exit", uuid::Uuid::new_v4()));
    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg(WRAPPER)
        .arg(&exit)
        .args(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0)
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    let pid = child.id();
    let started = seen(pid).ok().flatten().map_or_else(now_secs, |s| s.start);
    let job = Job {
        id: JobId(0),
        owner,
        name,
        // Shown on the board and in job list: an argument can hold a secret.
        command: command
            .iter()
            .map(|word| kitchn_core::redact(word).into_owned())
            .collect(),
        pid,
        pgid: pid,
        started,
        started_at: utc_from_unix(started),
        log,
        cwd: cwd.to_path_buf(),
        exit_file: Some(exit),
        stopped_at: None,
        failure_told: None,
        quiet_told: None,
    };
    match record_new(home, job) {
        Ok(job) => Ok((job, child)),
        Err(e) => {
            // Unrecorded, nobody would see it: it does not stay.
            let _ = signal(pid, "KILL");
            Err(e)
        }
    }
}

/// The working folder of process `pid`, as lsof reads it.
fn cwd_of(pid: u32) -> Result<PathBuf> {
    let out = Command::new("lsof")
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .output()
        .context("running lsof")?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix('n'))
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("cannot read the working folder of pid {pid}"))
}

/// Records process `pid`, already running, for `owner`.
fn add_in(
    home: &Home,
    owner: TaskId,
    pid: u32,
    name: Option<&str>,
    log: &Path,
    here: &Path,
) -> Result<Job> {
    if pid <= 1 || pid == std::process::id() {
        bail!("pid {pid} cannot be a job");
    }
    let Some(s) = seen(pid)? else {
        bail!("pid {pid} is not running");
    };
    let me = seen(std::process::id())?
        .map(|m| m.uid)
        .context("ps does not list kitchn itself")?;
    if s.uid != me {
        bail!(
            "pid {pid} belongs to another user (uid {}): not recorded",
            s.uid
        );
    }
    let (jobs, _) = load_all(home)?;
    if let Some(j) = jobs
        .iter()
        .find(|j| j.pid == pid && is_same(j, &s) && j.stopped_at.is_none())
    {
        bail!("pid {pid} is job {} already", j.id);
    }
    let cwd = cwd_of(pid)?;
    // Read again: the process the record names is the one checked.
    if seen(pid)?.is_none_or(|again| again.start.abs_diff(s.start) > START_SLACK_SECS) {
        bail!("pid {pid} ended while it was being recorded");
    }
    let program = s.command.split_whitespace().next().unwrap_or_default();
    let job = Job {
        id: JobId(0),
        owner,
        name: job_name(name, program)?,
        command: vec![kitchn_core::redact(&s.command).into_owned()],
        pid,
        pgid: s.pgid,
        started: s.start,
        started_at: utc_from_unix(s.start),
        log: absolute(here, log),
        cwd,
        exit_file: None,
        stopped_at: None,
        failure_told: None,
        quiet_told: None,
    };
    record_new(home, job)
}

/// Sends `sig` (`TERM`, `KILL`) to every process of group `pgid`.
fn signal(pgid: u32, sig: &str) -> Result<()> {
    let who = format!("-{pgid}");
    let out = Command::new("kill")
        .args([&format!("-{sig}"), "--", &who])
        .output()
        .context("running kill")?;
    if out.status.success() {
        Ok(())
    } else {
        bail!(
            "kill -{sig} {who}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
}

/// The live processes of group `group`.
fn group_members(group: u32) -> Result<Vec<u32>> {
    let out = Command::new("ps")
        .args(["-axo", "pid=,pgid=,stat="])
        .output()
        .context("running ps")?;
    if !out.status.success() {
        bail!("ps -ax failed");
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let pid: u32 = w.next()?.parse().ok()?;
            let of: u32 = w.next()?.parse().ok()?;
            let stat = w.next()?;
            (of == group && !stat.starts_with('Z')).then_some(pid)
        })
        .collect())
}

/// Stops job `id`: TERM to its process group, then KILL after `grace`.
/// Without `confirm`, says what it would do. Only a job kitchn started,
/// whose group it made, is stopped: a registered one is the owner's to
/// stop. Refuses a job that is not running, or whose pid now names
/// another process or leads no longer the group recorded.
fn stop_in(home: &Home, id: JobId, confirm: bool, grace: Duration) -> Result<String> {
    let job = load(home, id)?;
    if job.exit_file.is_none() {
        bail!(
            "job {id} ({}) is registered, not started by kitchn: stop it yourself (pid {})",
            job.name,
            job.pid
        );
    }
    let st = state(&job)?;
    if st != JobState::Running {
        bail!("job {id} ({}) is {st}: nothing to stop", job.name);
    }
    let leads = seen(job.pid)?.is_some_and(|s| is_same(&job, &s) && s.pgid == job.pgid);
    if !leads || job.pgid != job.pid {
        bail!("job {id} ({}) no longer leads its process group", job.name);
    }
    let group = job.pgid;
    if !confirm {
        return Ok(format!(
            "would stop job {id} ({}): TERM to its process group {group}, KILL after {}s; rerun with --confirm",
            job.name,
            grace.as_secs()
        ));
    }
    signal(group, "TERM").or_else(|e| {
        if group_members(group)?.is_empty() {
            Ok(())
        } else {
            Err(e)
        }
    })?;
    let deadline = Instant::now() + grace;
    let mut killed = false;
    while !group_members(group)?.is_empty() {
        if Instant::now() >= deadline {
            signal(group, "KILL")?;
            killed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // Under the house lock, and only while it is still recorded: a forget
    // meanwhile wins.
    let _lock = home.lock()?;
    if let Ok(mut fresh) = load(home, id) {
        fresh.stopped_at = Some(crate::util::now_utc());
        save(home, &fresh)?;
    }
    Ok(format!(
        "stopped job {id} ({}){}",
        job.name,
        if killed {
            " with KILL after the grace"
        } else {
            ""
        }
    ))
}

/// Forgets job `id`: its record and exit code. Refuses a running one: it
/// would stop counting as its task's activity.
fn forget_in(home: &Home, id: JobId) -> Result<String> {
    let _lock = home.lock()?;
    let job = load(home, id)?;
    if state(&job)? == JobState::Running {
        bail!(
            "job {id} ({}) is running: stop it first (kitchn job stop {id} --confirm)",
            job.name
        );
    }
    if let Some(exit) = &job.exit_file {
        let _ = fs::remove_file(exit);
    }
    let path = record_path(home, id);
    fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
    Ok(format!("forgot job {id} ({})", job.name))
}

/// What the board shows for a last line longer than [`TAIL_BYTES`]: only
/// its end was read, and a secret cut at its start could not be told.
const LINE_TOO_LONG: &str = "(its last line is too long to show)";

/// The last whole line of a log with something in it, read from its last
/// [`TAIL_BYTES`] only: escapes, control characters and secrets out, then
/// cut to [`LINE_CHARS`] characters. A line the read starts inside is not
/// whole and never shown: its cut could hide what marks a secret.
fn last_line(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.split(['\n', '\r']).collect();
    let cut = start > 0 && !lines.is_empty();
    if cut {
        lines.remove(0);
    }
    lines
        .into_iter()
        .map(plain)
        .rfind(|l| !l.trim().is_empty())
        // Redacted whole, then cut: a cut could hide a token's prefix.
        .map(|l| {
            kitchn_core::redact(l.trim())
                .chars()
                .take(LINE_CHARS)
                .collect()
        })
        .or_else(|| cut.then(|| LINE_TOO_LONG.to_owned()))
}

/// `line` without terminal escapes (`ESC [ … letter`) and control
/// characters.
pub(crate) fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for e in chars.by_ref() {
                    if e.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if c == '\t' {
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Seconds since 1970 of a file's last change.
fn modified_secs(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// A job as the board and `kitchn job list` show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRow {
    pub id: JobId,
    /// The task or sous-chef it belongs to.
    pub owner: String,
    /// Its owner's project, as the board names it; empty when unknown.
    pub project: String,
    pub name: String,
    /// Its command, as one line.
    pub command: String,
    /// What it does now; `None` when the processes could not be read.
    pub state: Option<JobState>,
    /// Its exit code, when kitchn captured one.
    pub exit: Option<i32>,
    pub started_at: String,
    pub log: PathBuf,
    /// The log's last line with something in it.
    pub last_line: Option<String>,
    /// Seconds since its log last changed (since it started, without one).
    pub log_age: u64,
    /// Running, and its log has not changed for the quiet threshold.
    pub quiet: bool,
}

/// The root of `owner`'s project: its task's checkout, or its sous-chef's.
fn owner_root(home: &Home, owner: &TaskId) -> Option<PathBuf> {
    home.load(owner)
        .ok()
        .map(|m| m.root)
        .or_else(|| crate::sous::of_task(home, owner.as_str()).map(|s| s.root))
}

/// `job` as a row at `now` (seconds since 1970), quiet past `quiet_after`
/// seconds of an unchanged log (`None`: never).
fn row(home: &Home, job: &Job, st: Option<JobState>, now: u64, quiet_after: Option<u64>) -> JobRow {
    let changed = modified_secs(&job.log).unwrap_or(job.started);
    let log_age = now.saturating_sub(changed);
    JobRow {
        id: job.id,
        owner: job.owner.to_string(),
        project: owner_root(home, &job.owner)
            .map(|r| crate::workspace::project_of(home, &r))
            .unwrap_or_default(),
        name: job.name.clone(),
        // Records from before kitchn redacted them show none either.
        command: kitchn_core::redact(&job.command.join(" ")).into_owned(),
        state: st,
        exit: st.and_then(JobState::exit),
        started_at: job.started_at.clone(),
        log: job.log.clone(),
        last_line: last_line(&job.log),
        log_age,
        quiet: st == Some(JobState::Running) && quiet_after.is_some_and(|q| log_age >= q),
    }
}

/// The quiet threshold in seconds from the settings' `jobQuietMinutes`
/// (`None`: 0, never quiet).
fn quiet_after(home: &Home) -> Option<u64> {
    let minutes = Config::load(home).map_or(30, |c| c.job_quiet_minutes);
    (minutes > 0).then(|| u64::from(minutes) * 60)
}

/// Every job of `project` (`None`: every project), running ones first,
/// newest first; and the records or processes that could not be read.
#[must_use]
pub fn rows(home: &Home, project: Option<&str>) -> (Vec<JobRow>, Vec<String>) {
    let (jobs, mut errors) = match load_all(home) {
        Ok(found) => found,
        Err(e) => return (Vec::new(), vec![format!("{e:#}")]),
    };
    let quiet = quiet_after(home);
    let now = now_secs();
    let mut rows: Vec<JobRow> = jobs
        .iter()
        .map(|j| {
            let st = match state(j) {
                Ok(s) => Some(s),
                Err(e) => {
                    errors.push(format!("job {}: {e:#}", j.id));
                    None
                }
            };
            row(home, j, st, now, quiet)
        })
        .filter(|r| project.is_none_or(|p| r.project == p))
        .collect();
    rows.sort_by_key(|r| (r.state != Some(JobState::Running), std::cmp::Reverse(r.id)));
    (rows, errors)
}

/// Why `meta` must stay: a job of its own, or one running in its worktree,
/// is running; or the jobs cannot be read, so one may be.
#[must_use]
pub fn keeps(home: &Home, meta: &TaskMeta) -> Option<String> {
    let (jobs, bad) = match load_all(home) {
        Ok(found) => found,
        Err(e) => return Some(format!("its jobs could not be read: {e:#}")),
    };
    if let Some(why) = bad.first() {
        return Some(format!("a job record could not be read: {why}"));
    }
    let wt = meta.worktree.as_deref();
    jobs.iter()
        .filter(|j| j.owner == meta.id || wt.is_some_and(|w| j.cwd.starts_with(w)))
        .find_map(|j| match state(j) {
            Ok(JobState::Running) => Some(format!("its job {} ({}) runs", j.id, j.name)),
            Ok(JobState::Ended | JobState::Failed(_) | JobState::Gone) => None,
            Err(e) => Some(format!("job {} could not be read: {e:#}", j.id)),
        })
}

/// The line to tell `job`'s sous-chef now, if one is due, and the record
/// to save once it is told.
fn alert(job: &Job, r: &JobRow) -> Option<(String, Job)> {
    let mut told = job.clone();
    match r.state {
        Some(JobState::Failed(code)) if job.failure_told.is_none() && job.stopped_at.is_none() => {
            told.failure_told = Some(crate::util::now_utc());
            Some((
                format!(
                    "kitchn job: job {} ({}) of {} failed (exit {code}); last line: {}; log: {}. kitchn job list shows it.",
                    job.id,
                    job.name,
                    job.owner,
                    r.last_line.as_deref().unwrap_or("(empty)"),
                    job.log.display()
                ),
                told,
            ))
        }
        Some(JobState::Running) if r.quiet => {
            let changed = modified_secs(&job.log).unwrap_or(job.started);
            if job.quiet_told == Some(changed) {
                return None;
            }
            told.quiet_told = Some(changed);
            Some((
                format!(
                    "kitchn job: job {} ({}) of {} has written nothing to its log for {}m; last line: {}. kitchn job stop {} --confirm stops it.",
                    job.id,
                    job.name,
                    job.owner,
                    r.log_age / 60,
                    r.last_line.as_deref().unwrap_or("(empty)"),
                    job.id
                ),
                told,
            ))
        }
        Some(JobState::Running | JobState::Ended | JobState::Failed(_) | JobState::Gone) | None => {
            None
        }
    }
}

/// One sweep: each job that failed or went quiet is told to its owner's
/// sous-chef once, through `tell` (its project's root, the line). Without
/// `confirm`, prints what it would tell. Holds `jobs/sweep.lock` so two
/// sweeps never tell the same line; another holding it skips this one.
fn sweep_in(
    home: &Home,
    confirm: bool,
    tell: &mut impl FnMut(&Path, &str) -> Result<()>,
) -> Result<()> {
    let (jobs, bad) = load_all(home)?;
    for why in bad {
        eprintln!("kitchn job: {why}");
    }
    if jobs.is_empty() {
        return Ok(());
    }
    let lock_path = dir(home).join("sweep.lock");
    let lock = kitchn_core::private::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    let _held = match lock.try_lock() {
        Ok(()) => SweepLock(lock),
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(anyhow!("locking {}: {e}", lock_path.display()));
        }
    };
    let quiet = quiet_after(home);
    let now = now_secs();
    for job in jobs {
        // As recorded now, under the lock.
        let Ok(job) = load(home, job.id) else {
            continue;
        };
        let st = match state(&job) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("kitchn job: job {}: {e:#}", job.id);
                continue;
            }
        };
        let r = row(home, &job, Some(st), now, quiet);
        let Some((text, told)) = alert(&job, &r) else {
            continue;
        };
        if !confirm {
            println!("would tell: {text}");
            continue;
        }
        let Some(root) = owner_root(home, &job.owner) else {
            eprintln!(
                "kitchn job: job {}: its owner {} is unknown",
                job.id, job.owner
            );
            continue;
        };
        // Recorded only once told: a line that failed stays due.
        match tell(&root, &text) {
            Ok(()) => note_told(home, &told)?,
            Err(e) => eprintln!("kitchn job: job {}: not told: {e:#}", job.id),
        }
    }
    Ok(())
}

/// The held sweep lock, unlocked when dropped.
struct SweepLock(fs::File);

impl Drop for SweepLock {
    fn drop(&mut self) {
        // Unlocked here, not only by closing: a child forked meanwhile by
        // another thread shares this open file, and flock keeps the lock
        // until every copy is closed.
        let _ = self.0.unlock();
    }
}

/// Records what `told` says was told, on the record as it is now, under
/// the house lock; a record forgotten meanwhile stays forgotten.
fn note_told(home: &Home, told: &Job) -> Result<()> {
    let _lock = home.lock()?;
    let Ok(mut fresh) = load(home, told.id) else {
        return Ok(());
    };
    fresh.failure_told.clone_from(&told.failure_told);
    fresh.quiet_told = told.quiet_told;
    save(home, &fresh)
}

/// `kitchn job start`.
///
/// # Errors
/// When the owner is unknown, the log cannot be opened or the command
/// cannot start.
pub fn run_start(
    task: Option<&str>,
    name: Option<&str>,
    log: &Path,
    command: &[String],
) -> Result<()> {
    let home = Home::from_env()?;
    let owner = owner(&home, task)?;
    let cwd = std::env::current_dir().context("reading the current folder")?;
    let (job, _child) = start_in(&home, owner, name, log, &cwd, command)?;
    println!(
        "job {}\t{} (pid {}) for {}; log: {}",
        job.id,
        job.name,
        job.pid,
        job.owner,
        job.log.display()
    );
    Ok(())
}

/// `kitchn job add`.
///
/// # Errors
/// When the owner is unknown or the process does not run.
pub fn run_add(task: Option<&str>, name: Option<&str>, pid: u32, log: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let owner = owner(&home, task)?;
    let here = std::env::current_dir().context("reading the current folder")?;
    let job = add_in(&home, owner, pid, name, log, &here)?;
    println!(
        "job {}\t{} (pid {}) for {}",
        job.id, job.name, job.pid, job.owner
    );
    Ok(())
}

/// `kitchn job list [--json]`.
///
/// # Errors
/// When the output cannot be written.
pub fn run_list(json: bool) -> Result<()> {
    let home = Home::from_env()?;
    print!("{}", listing(&home, json)?);
    Ok(())
}

/// What `kitchn job list` prints. An error naming what could not be read
/// when anything could not: a partial list is no list. As text, the jobs
/// that could be read are printed first.
fn listing(home: &Home, json: bool) -> Result<String> {
    use std::fmt::Write as _;
    let (rows, errors) = rows(home, None);
    let unreadable = || anyhow!("could not read every job:\n{}", errors.join("\n"));
    if json {
        if !errors.is_empty() {
            return Err(unreadable());
        }
        return Ok(format!("{}\n", serde_json::to_string_pretty(&rows)?));
    }
    let mut out = String::new();
    if rows.is_empty() && errors.is_empty() {
        out.push_str("no jobs\n");
    }
    for r in &rows {
        let state = r
            .state
            .map_or_else(|| "unknown".to_owned(), |s| s.to_string());
        let _ = writeln!(
            out,
            "{:>3}  {:<16} {:<24} {}{}  since {}",
            r.id,
            state,
            r.owner,
            r.name,
            if r.quiet { "  (quiet)" } else { "" },
            r.started_at
        );
        if let Some(line) = &r.last_line {
            let _ = writeln!(out, "     {line}");
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        print!("{out}");
        Err(unreadable())
    }
}

/// `kitchn job stop <id> [--confirm]`.
///
/// # Errors
/// When the job is not running or cannot be signalled.
pub fn run_stop(id: JobId, confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    println!("{}", stop_in(&home, id, confirm, STOP_GRACE)?);
    Ok(())
}

/// `kitchn job forget <id>`.
///
/// # Errors
/// When the job runs or its record cannot be removed.
pub fn run_forget(id: JobId) -> Result<()> {
    let home = Home::from_env()?;
    println!("{}", forget_in(&home, id)?);
    Ok(())
}

/// `kitchn job sweep [--confirm]` (the watcher's): tells each sous-chef once
/// about a job of its project that failed or went quiet.
///
/// # Errors
/// When the jobs cannot be listed or a record cannot be saved.
pub fn run_sweep(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    sweep_in(&home, confirm, &mut |root, text| {
        crate::sous::tell(
            root,
            &crate::outbox::Sender::Kitchn(crate::outbox::Source::Job),
            text,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        (tmp, home)
    }

    fn task(home: &Home, id: &str, wt: &Path) -> TaskMeta {
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": id, "role": "cook", "repo": "acme/shop", "root": "/src/shop",
            "agent": "claude", "worktree": wt,
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        meta
    }

    fn id(s: &str) -> TaskId {
        TaskId::new(s).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn words(ws: &[&str]) -> Vec<String> {
        ws.iter().map(|w| (*w).to_owned()).collect()
    }

    /// Starts `command` for task `t1`, in `cwd`.
    fn start(home: &Home, cwd: &Path, command: &[&str]) -> (Job, Child) {
        task(home, "t1", &cwd.join("wt"));
        start_in(
            home,
            id("t1"),
            None,
            Path::new("job.log"),
            cwd,
            &words(command),
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// Waits for `child`, at most ten seconds.
    fn reap(child: &mut Child) {
        let end = Instant::now() + Duration::from_secs(10);
        while child.try_wait().ok().flatten().is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until `job` reads `want`, at most ten seconds.
    fn wait_state(job: &Job, want: JobState) -> JobState {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let st = state(job).unwrap_or_else(|e| unreachable!("{e:#}"));
            if st == want || Instant::now() >= end {
                return st;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Kills the job's group whatever a test did, so nothing outlives it.
    struct Reaper(u32, Child);

    impl Drop for Reaper {
        fn drop(&mut self) {
            let _ = signal(self.0, "KILL");
            reap(&mut self.1);
        }
    }

    #[test]
    fn a_started_job_runs_detached_in_its_own_group_and_is_recorded() {
        let (tmp, home) = home();
        let (job, child) = start(&home, tmp.path(), &["sh", "-c", "echo hello; sleep 30"]);
        let _reaper = Reaper(job.pid, child);
        assert_eq!(job.id, JobId(1));
        assert_eq!(job.owner, id("t1"));
        assert_eq!(job.name, "sh");
        assert_eq!(job.pgid, job.pid);
        assert_eq!(job.log, tmp.path().join("job.log"));
        assert_eq!(job.cwd, tmp.path());
        assert_eq!(state(&job).ok(), Some(JobState::Running));
        let seen = seen(job.pid).ok().flatten();
        assert_eq!(seen.map(|s| s.pgid), Some(job.pid), "not its own group");
        assert_eq!(load(&home, job.id).ok(), Some(job.clone()));
        let end = Instant::now() + Duration::from_secs(10);
        while last_line(&job.log).is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(last_line(&job.log).as_deref(), Some("hello"));
    }

    #[test]
    fn a_job_that_exits_zero_ended_and_non_zero_failed() {
        let (tmp, home) = home();
        let (ok, mut c1) = start(&home, tmp.path(), &["true"]);
        let (bad, mut c2) = start(&home, tmp.path(), &["sh", "-c", "echo boom >&2; exit 3"]);
        reap(&mut c1);
        reap(&mut c2);
        assert_eq!(wait_state(&ok, JobState::Ended), JobState::Ended);
        assert_eq!(wait_state(&bad, JobState::Failed(3)), JobState::Failed(3));
        assert_eq!(last_line(&bad.log).as_deref(), Some("boom"));
        assert_eq!(bad.id, JobId(2), "numbers follow each other");
        // A command that cannot run fails too.
        let (missing, mut c3) = start(&home, tmp.path(), &["/no/such/program"]);
        reap(&mut c3);
        assert_eq!(
            wait_state(&missing, JobState::Failed(127)),
            JobState::Failed(127)
        );
    }

    #[test]
    fn a_job_killed_from_outside_is_gone() {
        let (tmp, home) = home();
        let (job, mut child) = start(&home, tmp.path(), &["sleep", "30"]);
        signal(job.pgid, "KILL").unwrap_or_else(|e| unreachable!("{e:#}"));
        reap(&mut child);
        assert_eq!(wait_state(&job, JobState::Gone), JobState::Gone);
    }

    #[test]
    fn a_reused_pid_is_not_the_job() {
        let (tmp, home) = home();
        let (job, child) = start(&home, tmp.path(), &["sleep", "30"]);
        let _reaper = Reaper(job.pid, child);
        // The same pid, recorded as started an hour earlier: another process.
        let mut old = job.clone();
        old.started = job.started.saturating_sub(3600);
        assert_eq!(state(&old).ok(), Some(JobState::Gone));
        save(&home, &old).unwrap_or_else(|e| unreachable!("{e:#}"));
        let refused = stop_in(&home, old.id, true, Duration::from_secs(1));
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.to_string().contains("is gone")),
            "{refused:?}"
        );
        assert_eq!(
            state(&job).ok(),
            Some(JobState::Running),
            "it was signalled"
        );
    }

    #[test]
    fn stop_previews_then_ends_the_whole_group() {
        let (tmp, home) = home();
        // The command's own child is in the group too.
        let (job, child) = start(&home, tmp.path(), &["sh", "-c", "sleep 30 & wait"]);
        let _reaper = Reaper(job.pid, child);
        let end = Instant::now() + Duration::from_secs(10);
        while group_members(job.pgid).map_or(0, |m| m.len()) < 3 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(group_members(job.pgid).map(|m| m.len()).ok(), Some(3));
        let said = stop_in(&home, job.id, false, Duration::from_secs(5))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(said.starts_with("would stop job 1"), "{said}");
        assert_eq!(
            state(&job).ok(),
            Some(JobState::Running),
            "a preview stops nothing"
        );
        let said = stop_in(&home, job.id, true, Duration::from_secs(5))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(said, "stopped job 1 (sh)");
        assert_eq!(group_members(job.pgid).ok(), Some(Vec::new()));
        assert!(load(&home, job.id).is_ok_and(|j| j.stopped_at.is_some()));
        let again = stop_in(&home, job.id, true, Duration::from_secs(1));
        assert!(again.is_err(), "a stopped job is not stopped twice");
    }

    #[test]
    fn a_job_that_ignores_term_is_killed_after_the_grace() {
        let (tmp, home) = home();
        let (job, child) = start(
            &home,
            tmp.path(),
            &["sh", "-c", "trap '' TERM; sleep 30 & wait; sleep 30"],
        );
        let _reaper = Reaper(job.pid, child);
        let end = Instant::now() + Duration::from_secs(10);
        while group_members(job.pgid).map_or(0, |m| m.len()) < 3 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        let said = stop_in(&home, job.id, true, Duration::from_millis(300))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(said, "stopped job 1 (sh) with KILL after the grace");
        assert_eq!(group_members(job.pgid).ok(), Some(Vec::new()));
    }

    #[test]
    fn add_records_a_running_process_and_refuses_others() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let mut sleeper = Command::new("sleep")
            .arg("30")
            .current_dir(tmp.path())
            .spawn()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let pid = sleeper.id();
        let job = add_in(
            &home,
            id("t1"),
            pid,
            Some("waiter"),
            Path::new("w.log"),
            tmp.path(),
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!((job.pid, job.name.as_str()), (pid, "waiter"));
        assert_eq!(job.command, ["sleep 30"]);
        assert_eq!(job.exit_file, None);
        assert_eq!(job.cwd.canonicalize().ok(), tmp.path().canonicalize().ok());
        assert_eq!(state(&job).ok(), Some(JobState::Running));
        let twice = add_in(&home, id("t1"), pid, None, Path::new("w.log"), tmp.path());
        assert!(twice.is_err_and(|e| e.to_string().contains("is job 1 already")));
        // kitchn did not start it: it is only watched, never stopped.
        let refused = stop_in(&home, job.id, true, Duration::from_secs(1));
        assert_eq!(
            refused.err().map(|e| e.to_string()),
            Some(format!(
                "job 1 (waiter) is registered, not started by kitchn: stop it yourself (pid {pid})"
            ))
        );
        assert_eq!(
            state(&job).ok(),
            Some(JobState::Running),
            "it was signalled"
        );
        let _ = sleeper.kill();
        let _ = sleeper.wait();
        // Not captured: an added job that ended is gone.
        assert_eq!(state(&job).ok(), Some(JobState::Gone));
        let gone = add_in(&home, id("t1"), pid, None, Path::new("w.log"), tmp.path());
        assert!(gone.is_err_and(|e| e.to_string().contains("is not running")));
        assert!(add_in(&home, id("t1"), 1, None, Path::new("w.log"), tmp.path()).is_err());
    }

    #[test]
    fn add_refuses_another_user_s_process() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let ps = Command::new("ps")
            .args(["-axo", "pid=,uid="])
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        // A process of root's, past launchd: there always is one.
        let root_pid = String::from_utf8_lossy(&ps.stdout)
            .lines()
            .filter_map(|l| {
                let mut w = l.split_whitespace();
                Some((
                    w.next()?.parse::<u32>().ok()?,
                    w.next()?.parse::<u32>().ok()?,
                ))
            })
            .find(|&(pid, uid)| pid > 1 && uid == 0)
            .map_or_else(|| unreachable!("no process of root's"), |(pid, _)| pid);
        let refused = add_in(&home, id("t1"), root_pid, None, Path::new("l"), tmp.path());
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.to_string().contains("belongs to another user")),
            "{refused:?}"
        );
        assert_eq!(load_all(&home).ok().map(|(j, _)| j.len()), Some(0));
    }

    #[test]
    fn a_list_with_an_unreadable_record_fails_and_names_it() {
        let (tmp, home) = home();
        let (done, mut c1) = start(&home, tmp.path(), &["true"]);
        reap(&mut c1);
        wait_state(&done, JobState::Ended);
        let listed = listing(&home, true).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(listed.contains("\"state\": \"ended\""), "{listed}");
        let text = listing(&home, false).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(text.starts_with("  1  ended"), "{text:?}");
        fs::write(record_path(&home, JobId(2)), "{").unwrap_or_else(|e| unreachable!("{e}"));
        for json in [true, false] {
            let err = listing(&home, json).err().map(|e| e.to_string());
            assert!(
                err.as_deref().is_some_and(
                    |e| e.starts_with("could not read every job:") && e.contains("2.json")
                ),
                "{err:?}"
            );
        }
        // An empty house lists no jobs, and that is a full list.
        let (_t, empty) = super::tests::home();
        assert_eq!(listing(&empty, false).ok().as_deref(), Some("no jobs\n"));
    }

    #[test]
    fn a_job_forgotten_while_its_sous_chef_is_told_stays_forgotten() {
        let (tmp, home) = home();
        let (failed, mut c1) = start(&home, tmp.path(), &["false"]);
        reap(&mut c1);
        wait_state(&failed, JobState::Failed(1));
        let mut forget_meanwhile = |_: &Path, _: &str| forget_in(&home, failed.id).map(drop);
        sweep_in(&home, true, &mut forget_meanwhile).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(load(&home, failed.id).is_err(), "the sweep brought it back");
        assert!(!record_path(&home, failed.id).exists());
    }

    #[test]
    fn an_unknown_owner_or_no_command_is_refused() {
        let (tmp, home) = home();
        assert!(owner(&home, Some("nobody")).is_err());
        assert!(owner(&home, Some("../x")).is_err());
        task(&home, "t2", tmp.path());
        assert_eq!(owner(&home, Some("t2")).ok(), Some(id("t2")));
        let empty = start_in(&home, id("t2"), None, Path::new("l"), tmp.path(), &[]);
        assert!(empty.is_err_and(|e| e.to_string().starts_with("no command")));
        assert!(job_name(Some("two\nlines"), "x").is_err());
        assert!(job_name(Some(&"x".repeat(61)), "x").is_err());
        assert_eq!(
            job_name(None, "/usr/bin/python3").ok().as_deref(),
            Some("python3")
        );
    }

    #[test]
    fn forget_removes_a_finished_job_and_refuses_a_running_one() {
        let (tmp, home) = home();
        let (done, mut c1) = start(&home, tmp.path(), &["true"]);
        reap(&mut c1);
        wait_state(&done, JobState::Ended);
        let (running, c2) = start(&home, tmp.path(), &["sleep", "30"]);
        let _reaper = Reaper(running.pid, c2);
        assert!(forget_in(&home, running.id).is_err());
        assert!(load(&home, running.id).is_ok());
        assert_eq!(
            forget_in(&home, done.id).ok().as_deref(),
            Some("forgot job 1 (true)")
        );
        assert!(load(&home, done.id).is_err());
        assert!(done.exit_file.as_deref().is_some_and(|p| !p.exists()));
        assert!(forget_in(&home, done.id).is_err());
    }

    #[test]
    fn the_last_line_is_the_tail_s_without_escapes() {
        let (tmp, _) = home();
        let log = tmp.path().join("l.log");
        assert_eq!(last_line(&log), None);
        fs::write(&log, "").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_line(&log), None);
        let mut text = "x".repeat(20_000);
        text.push_str("\nposted 12/40\r\u{1b}[32mposted 13/40\u{1b}[0m\n\n  \n");
        fs::write(&log, text).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_line(&log).as_deref(), Some("posted 13/40"));
        fs::write(&log, "y".repeat(500)).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_line(&log).map(|l| l.chars().count()), Some(LINE_CHARS));
    }

    const TAIL_BYTES_USIZE: usize = 8 * 1024;

    #[test]
    fn a_line_the_tail_starts_inside_is_never_shown() {
        let (tmp, _) = home();
        let log = tmp.path().join("l.log");
        // The window starts inside the secret: what is left of it names
        // nothing, so it must not be shown at all.
        let secret = format!("GITHUB_TOKEN={}", "s3cr3t".repeat(2000));
        fs::write(&log, format!("start\n{secret}\n")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_line(&log).as_deref(), Some(LINE_TOO_LONG));
        fs::write(&log, format!("{secret}\nposted 2/40\n")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_line(&log).as_deref(), Some("posted 2/40"));
        // Exactly the window: read from the start, so whole and redacted.
        let whole = format!("password={}", "p".repeat(TAIL_BYTES_USIZE - 10));
        fs::write(&log, format!("{whole}\n")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_line(&log).as_deref(), Some("password=[redacted]"));
    }

    #[test]
    fn the_board_s_last_line_never_shows_a_secret() {
        let (tmp, home) = home();
        let log = tmp.path().join("post.log");
        // The token straddles the cut: cut first, its prefix would show.
        let tail = format!(
            "{} ghp_0123456789abcdefABCDEF0123456789abcd\n",
            "x".repeat(LINE_CHARS - 12)
        );
        fs::write(
            &log,
            format!("ok\nretrying https://bot:pw@api.acme.test/v1?sig=9\n{tail}"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let job = record(&home, "acme-i1", &log, now_secs());
        let shown = row(&home, &job, None, now_secs(), None);
        let last = shown.last_line.unwrap_or_default();
        assert!(
            !last.contains("ghp_") && last.ends_with("[redacted]"),
            "{last}"
        );
        fs::write(&log, "retrying https://bot:pw@api.acme.test/v1?sig=9\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            last_line(&log).as_deref(),
            Some("retrying https://[redacted]@api.acme.test/v1?[redacted]")
        );
    }

    /// A job record for rows and alerts, never started.
    fn record(home: &Home, owner: &str, log: &Path, started: u64) -> Job {
        record_new(
            home,
            Job {
                id: JobId(0),
                owner: id(owner),
                name: "poster".into(),
                command: words(&["python3", "post.py"]),
                // No process has it: ps refuses it.
                pid: 99_999_999,
                pgid: 0,
                started,
                started_at: utc_from_unix(started),
                log: log.to_path_buf(),
                cwd: PathBuf::from("/elsewhere"),
                exit_file: None,
                stopped_at: None,
                failure_told: None,
                quiet_told: None,
            },
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn set_age(path: &Path, secs: u64) {
        fs::File::options()
            .write(true)
            .open(path)
            .and_then(|f| f.set_modified(SystemTime::now() - Duration::from_secs(secs)))
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_running_job_whose_log_stays_unchanged_is_quiet() {
        let (tmp, home) = home();
        let log = tmp.path().join("p.log");
        fs::write(&log, "posted 3\n").unwrap_or_else(|e| unreachable!("{e}"));
        let job = record(&home, "t1", &log, now_secs());
        let now = now_secs();
        set_age(&log, 29 * 60);
        let r = row(&home, &job, Some(JobState::Running), now, Some(30 * 60));
        assert!(!r.quiet, "under the threshold");
        assert_eq!(r.last_line.as_deref(), Some("posted 3"));
        set_age(&log, 31 * 60);
        let r = row(&home, &job, Some(JobState::Running), now, Some(30 * 60));
        assert!(r.quiet);
        assert!(r.log_age >= 31 * 60);
        assert!(
            !row(&home, &job, Some(JobState::Running), now, None).quiet,
            "0: never"
        );
        assert!(!row(&home, &job, Some(JobState::Gone), now, Some(60)).quiet);
        // No log yet: quiet counts from its start.
        let none = record(&home, "t1", &tmp.path().join("none.log"), now - 3600);
        assert!(row(&home, &none, Some(JobState::Running), now, Some(30 * 60)).quiet);
    }

    #[test]
    fn rows_list_running_jobs_first_with_their_project() {
        let (tmp, home) = home();
        let log = tmp.path().join("p.log");
        let (done, mut c1) = start(&home, tmp.path(), &["true"]);
        reap(&mut c1);
        wait_state(&done, JobState::Ended);
        let (running, c2) = start(&home, tmp.path(), &["sleep", "30"]);
        let _reaper = Reaper(running.pid, c2);
        let gone = record(&home, "t1", &log, now_secs() - 7200);
        let (rows, errors) = rows(&home, None);
        assert!(errors.is_empty(), "{errors:?}");
        let listed: Vec<(JobId, Option<JobState>)> = rows.iter().map(|r| (r.id, r.state)).collect();
        assert_eq!(
            listed,
            [
                (running.id, Some(JobState::Running)),
                (gone.id, Some(JobState::Gone)),
                (done.id, Some(JobState::Ended)),
            ]
        );
        assert!(rows.iter().all(|r| r.project == "shop"), "{rows:?}");
        assert_eq!(rows.get(2).and_then(|r| r.exit), Some(0));
        assert_eq!(super::rows(&home, Some("shop")).0.len(), 3);
        assert!(super::rows(&home, Some("other")).0.is_empty());
    }

    #[test]
    fn a_running_job_keeps_its_task_and_one_in_its_worktree() {
        let (tmp, home) = home();
        let wt = tmp.path().join("wt");
        let owner = task(&home, "t1", &wt);
        let other = task(&home, "t2", &tmp.path().join("wt2"));
        let elsewhere = task(&home, "t3", &tmp.path().join("wt3"));
        assert_eq!(keeps(&home, &owner), None, "no jobs");
        let (job, child) = start_in(
            &home,
            id("t1"),
            Some("poster"),
            Path::new("p.log"),
            tmp.path(),
            &words(&["sleep", "30"]),
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        let reaper = Reaper(job.pid, child);
        assert_eq!(
            keeps(&home, &owner).as_deref(),
            Some("its job 1 (poster) runs")
        );
        assert_eq!(keeps(&home, &other), None);
        // A sous-chef's job running in t3's worktree keeps t3.
        fs::create_dir_all(tmp.path().join("wt3")).unwrap_or_else(|e| unreachable!("{e}"));
        let mut in_wt = job.clone();
        in_wt.owner = id("shop-sous");
        in_wt.cwd = tmp.path().join("wt3/sub");
        in_wt.id = JobId(2);
        save(&home, &in_wt).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(
            keeps(&home, &elsewhere).as_deref(),
            Some("its job 2 (poster) runs")
        );
        drop(reaper);
        assert_eq!(wait_state(&job, JobState::Gone), JobState::Gone);
        assert_eq!(keeps(&home, &owner), None, "a job that ended keeps nothing");
        // A record that cannot be read may be a running job.
        fs::write(record_path(&home, JobId(9)), "{").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(keeps(&home, &owner).is_some_and(|w| w.contains("could not be read")));
    }

    #[test]
    fn a_failed_or_quiet_job_is_told_once() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let (failed, mut c1) = start(&home, tmp.path(), &["sh", "-c", "echo bad gateway; exit 2"]);
        reap(&mut c1);
        wait_state(&failed, JobState::Failed(2));
        let (quiet, c2) = start(&home, tmp.path(), &["sleep", "30"]);
        let _reaper = Reaper(quiet.pid, c2);
        let (ended, mut c3) = start(&home, tmp.path(), &["true"]);
        reap(&mut c3);
        wait_state(&ended, JobState::Ended);
        set_age(&quiet.log, 3 * 3600);
        let told: std::cell::RefCell<Vec<(PathBuf, String)>> = std::cell::RefCell::default();
        let mut tell = |root: &Path, text: &str| {
            told.borrow_mut()
                .push((root.to_path_buf(), text.to_owned()));
            Ok(())
        };
        sweep_in(&home, false, &mut tell).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(told.borrow().is_empty(), "a preview tells nothing");
        sweep_in(&home, true, &mut tell).unwrap_or_else(|e| unreachable!("{e:#}"));
        sweep_in(&home, true, &mut tell).unwrap_or_else(|e| unreachable!("{e:#}"));
        let texts: Vec<String> = told.borrow().iter().map(|(_, t)| t.clone()).collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert!(
            texts
                .iter()
                .all(|t| t.contains("job") && t.contains("of t1"))
        );
        assert!(
            texts
                .iter()
                .any(|t| t.contains("failed (exit 2)") && t.contains("bad gateway"))
        );
        assert!(
            texts
                .iter()
                .any(|t| t.contains("written nothing to its log for 180m"))
        );
        assert!(
            told.borrow()
                .iter()
                .all(|(r, _)| r == Path::new("/src/shop"))
        );
        // Its log changes, then goes quiet again: told again.
        fs::write(&quiet.log, "alive\n").unwrap_or_else(|e| unreachable!("{e}"));
        set_age(&quiet.log, 2 * 3600);
        sweep_in(&home, true, &mut tell).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(told.borrow().len(), 3);
    }

    #[test]
    fn a_line_not_told_stays_due() {
        let (tmp, home) = home();
        let (failed, mut c1) = start(&home, tmp.path(), &["false"]);
        reap(&mut c1);
        wait_state(&failed, JobState::Failed(1));
        let mut fail = |_: &Path, _: &str| -> Result<()> { bail!("rex is down") };
        sweep_in(&home, true, &mut fail).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(load(&home, failed.id).is_ok_and(|j| j.failure_told.is_none()));
        let mut n = 0;
        let mut count = |_: &Path, _: &str| {
            n += 1;
            Ok(())
        };
        sweep_in(&home, true, &mut count).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(n, 1);
    }

    #[test]
    fn job_ids_are_positive_numbers() {
        assert_eq!("7".parse::<JobId>().ok(), Some(JobId(7)));
        assert!("0".parse::<JobId>().is_err());
        assert!("j7".parse::<JobId>().is_err());
        assert!("".parse::<JobId>().is_err());
    }

    #[test]
    fn ps_lines_are_read_and_zombies_are_not_running() {
        let s = parse_seen("Ss   01:05  4242   501 python3 post.py --all", 1000)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(
            s,
            Some(Seen {
                start: 935,
                pgid: 4242,
                uid: 501,
                command: "python3 post.py --all".into()
            })
        );
        assert_eq!(
            parse_seen("Z+ 00:01 1 501 <defunct>", 1000).ok(),
            Some(None)
        );
        assert!(parse_seen("S nonsense", 1000).is_err());
    }
}
