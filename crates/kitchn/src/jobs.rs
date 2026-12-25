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
//! failed by the exit code kitchn captured, else by its log's last lines
//! when it was given a done or fail pattern, else gone. A progress pattern
//! reads how far it is from the same lines.
//!
//! A sweep (`kitchn job sweep`) tells how each job ended once: typed into
//! the pane of the task that started it, and through the outbox to its
//! project's sous-chef when it started it, when it failed, or when it is a
//! check. A job kitchn started runs one itself the moment it ends, so its
//! end is told within seconds, even to an idle agent; the watcher's
//! minute sweep tells the rest (a job added, a pane that was closed). The
//! record keeps when each was told, so a line not delivered stays due
//! until it is.

use std::fmt;
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::{Config, Home, RexCli, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::job_log::{self, Count, LogEnd, Watch};
use crate::orders::{Given, Line, Weight};
use crate::pane_lock::LineLock;
use crate::procs::{START_SLACK_SECS, etime_secs};
use crate::util::{now_secs, utc_from_unix};

/// Runs the command (`$2…`) and writes its exit code to `$0` once it ends,
/// through a temporary file so a reader never sees half of it; then, when
/// `$1` names kitchn, runs the sweep of this job alone, so its end is told
/// now rather than at the watcher's next minute. The sweep's own output
/// stays out of the job's log, whose last line tells the end.
/// Hang-ups are ignored, by it and so by the command: closing a tab ends
/// neither.
const WRAPPER: &str = r#"trap '' HUP; k=$1; shift; "$@"; s=$?; (umask 077; printf '%s\n' "$s" > "$0.part") && mv -f "$0.part" "$0"; [ -z "$k" ] || "$k" job sweep --confirm --ended "$0" </dev/null >/dev/null 2>&1"#;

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
    /// When the task or sous-chef that started it was told how it ended.
    /// A record without it was made before kitchn told every end, and
    /// counts as told: an update never tells the house's old ends.
    #[serde(default = "told_before")]
    pub owner_told: Option<String>,
    /// When its project's sous-chef was told how it ended: a failure, or
    /// any end of a check. Read as `owner_told`.
    #[serde(default = "told_before")]
    pub sous_told: Option<String>,
    /// The log's change time (seconds since 1970) when its sous-chef was
    /// told it went quiet: told again only once the log changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_told: Option<u64>,
    /// The patterns its log is read with.
    #[serde(default, skip_serializing_if = "Watch::is_empty")]
    pub watch: Watch,
    /// The log's length in bytes when the job was recorded (0: it was
    /// empty or missing): only what is written after it says how this job
    /// ended, never an earlier run's end line. (Its progress reads the
    /// whole end of the log: a process added while it runs counted before
    /// it was recorded, and its newest count wins.)
    #[serde(default)]
    pub log_from: u64,
}

/// What a record made before kitchn told every end has for its marks.
const TOLD_BEFORE: Option<&str> = Some("before kitchn told job ends");

/// [`TOLD_BEFORE`], for serde.
fn told_before() -> Option<String> {
    TOLD_BEFORE.map(str::to_owned)
}

/// What a job is doing now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    /// Its process is alive, the one recorded.
    Running,
    /// It ended well.
    Ended(EndedBy),
    /// It ended badly.
    Failed(FailedBy),
    /// Not running, and how it ended is unknown: no exit code, and no line
    /// of its log's end matched a done or fail pattern.
    Gone,
}

/// What says a job ended well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndedBy {
    /// Its exit code, 0.
    Exit,
    /// A line of its log's end matched its done pattern.
    DoneLine,
}

/// What says a job failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedBy {
    /// This exit code, not 0.
    Exit(i32),
    /// A line of its log's end matched its fail pattern.
    FailLine,
}

impl JobState {
    /// The state an exit code says.
    const fn of_exit(code: i32) -> Self {
        if code == 0 {
            Self::Ended(EndedBy::Exit)
        } else {
            Self::Failed(FailedBy::Exit(code))
        }
    }

    /// Its one word: `running`, `ended`, `failed` or `gone`.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Ended(_) => "ended",
            Self::Failed(_) => "failed",
            Self::Gone => "gone",
        }
    }

    /// Its exit code, when kitchn captured one.
    #[must_use]
    pub const fn exit(self) -> Option<i32> {
        match self {
            Self::Ended(EndedBy::Exit) => Some(0),
            Self::Failed(FailedBy::Exit(code)) => Some(code),
            Self::Ended(EndedBy::DoneLine)
            | Self::Failed(FailedBy::FailLine)
            | Self::Running
            | Self::Gone => None,
        }
    }
}

impl fmt::Display for JobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(FailedBy::Exit(code)) => write!(f, "failed (exit {code})"),
            Self::Failed(FailedBy::FailLine) => f.write_str("failed (fail line)"),
            Self::Gone => f.write_str("gone (no end line)"),
            Self::Running | Self::Ended(_) => f.write_str(self.word()),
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
    if let Some(code) = exit_code(job) {
        return Ok(JobState::of_exit(code));
    }
    if seen(job.pid)?.is_some_and(|s| is_same(job, &s)) {
        return Ok(JobState::Running);
    }
    // It may have ended between the two reads.
    if let Some(code) = exit_code(job) {
        return Ok(JobState::of_exit(code));
    }
    if job.watch.done.is_none() && job.watch.fail.is_none() {
        return Ok(JobState::Gone);
    }
    // A log that cannot be read says nothing either way: unknown, not gone.
    let lines = tail(&job.log, job.log_from)
        .with_context(|| format!("reading its log {}", job.log.display()))?
        .lines;
    Ok(match job_log::end_of(&lines, &job.watch) {
        Some(LogEnd::Done) => JobState::Ended(EndedBy::DoneLine),
        Some(LogEnd::Fail) => JobState::Failed(FailedBy::FailLine),
        None => JobState::Gone,
    })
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

/// The highest job number ever given, `jobs/last-id`: a forgotten job's
/// number is never given again, so its lock and its record are never
/// another job's.
const LAST_ID: &str = "last-id";

/// Records `job` under the next free number, never over another's record
/// and never a number given before: two kitchns recording at once get two
/// numbers, under `jobs/id.lock`.
fn record_new(home: &Home, job: Job) -> Result<Job> {
    let dir = dir(home);
    kitchn_core::private::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let lock_path = dir.join("id.lock");
    let lock = kitchn_core::private::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    lock.lock()
        .with_context(|| format!("locking {}", lock_path.display()))?;
    let _held = SweepLock(lock);
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result = link_new(home, &dir, &tmp, job);
    let _ = fs::remove_file(&tmp);
    result
}

/// The highest number `jobs/last-id` keeps; 0 when there is none yet.
///
/// # Errors
/// When it cannot be read or holds no number.
fn last_id(dir: &Path) -> Result<u32> {
    let path = dir.join(LAST_ID);
    match fs::read_to_string(&path) {
        Ok(text) => text
            .trim()
            .parse::<JobId>()
            .map(JobId::get)
            .with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(anyhow!("reading {}: {e}", path.display())),
    }
}

/// [`record_new`]'s attempts: `job` written to `tmp`, then linked as the
/// record of the number after the highest in `dir` or ever given, which
/// fails rather than replace a record another kitchn linked first; the
/// number is then kept as the highest given.
fn link_new(home: &Home, dir: &Path, tmp: &Path, mut job: Job) -> Result<Job> {
    for _ in 0..100 {
        let highest = fs::read_dir(dir)
            .with_context(|| format!("listing {}", dir.display()))?
            .filter_map(|e| e.ok()?.path().file_stem()?.to_str()?.parse::<JobId>().ok())
            .max()
            .map_or(0, |id| id.0)
            .max(last_id(dir)?);
        job.id = JobId(highest.checked_add(1).context("no job number left")?);
        kitchn_core::private::write(tmp, serde_json::to_string_pretty(&job)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        match fs::hard_link(tmp, record_path(home, job.id)) {
            Ok(()) => {
                let mark = dir.join(format!(".{}.last", uuid::Uuid::new_v4()));
                kitchn_core::private::write(&mark, job.id.to_string())
                    .with_context(|| format!("writing {}", mark.display()))?;
                let path = dir.join(LAST_ID);
                fs::rename(&mark, &path).with_context(|| format!("writing {}", path.display()))?;
                return Ok(job);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => bail!("recording job {}: {e}", job.id),
        }
    }
    bail!("could not find a free job number")
}

/// The job's owner: `task`, else `KR_TASK`; a task or a sous-chef kitchn
/// knows.
pub(crate) fn owner(home: &Home, task: Option<&str>) -> Result<TaskId> {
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

/// What a job runs: `command` in `cwd`, its output appended to `log`
/// (relative to `cwd`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct JobRun<'a> {
    pub log: &'a Path,
    pub cwd: &'a Path,
    pub command: &'a [String],
}

/// Starts `command` detached in `cwd` for `owner` and records it. The
/// child is returned so a caller that stays can reap it.
///
/// `teller` is the kitchn the job runs its own sweep with once it ends
/// (none: only the watcher's sweep tells it).
pub(crate) fn start_in(
    home: &Home,
    owner: TaskId,
    name: Option<&str>,
    run: JobRun<'_>,
    watch: Watch,
    teller: Option<&Path>,
) -> Result<(Job, Child)> {
    let JobRun { log, cwd, command } = run;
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
    let log_from = out
        .metadata()
        .with_context(|| format!("reading the log {}", log.display()))?
        .len();
    let err = out.try_clone()?;
    let jobs = dir(home);
    kitchn_core::private::create_dir_all(&jobs)
        .with_context(|| format!("creating {}", jobs.display()))?;
    let exit = jobs.join(format!("{}.exit", uuid::Uuid::new_v4()));
    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg(WRAPPER)
        .arg(&exit)
        .arg(teller.map_or_else(Default::default, Path::as_os_str))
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
        owner_told: None,
        sous_told: None,
        quiet_told: None,
        watch,
        log_from,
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
    watch: Watch,
) -> Result<Job> {
    if pid <= 1 || pid == std::process::id() {
        bail!("pid {pid} cannot be a job");
    }
    // Measured before the process is checked: whatever it writes from
    // here on, a last DONE included, is after this offset.
    let log = absolute(here, log);
    let log_from = match fs::metadata(&log) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(anyhow!("reading the log {}: {e}", log.display())),
    };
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
        log,
        cwd,
        exit_file: None,
        stopped_at: None,
        owner_told: None,
        sous_told: None,
        quiet_told: None,
        watch,
        log_from,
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
    let _ = fs::remove_file(job_lock_path(home, id));
    Ok(format!("forgot job {id} ({})", job.name))
}

/// What the board shows for a last line longer than [`TAIL_BYTES`]: only
/// its end was read, and a secret cut at its start could not be told.
const LINE_TOO_LONG: &str = "(its last line is too long to show)";

/// A log's end: its whole lines (oldest first) without escapes and
/// control characters, not yet redacted, and whether the read started
/// inside a line, which is left out.
struct Tail {
    lines: Vec<String>,
    cut: bool,
}

/// The whole lines of `path`'s last [`TAIL_BYTES`], none that ended
/// before byte `from`: the line holding `from` is read from its start, so
/// a pattern never matches only its end (a log shorter than `from` was
/// replaced: all of it counts). A line the read starts inside is not whole
/// and left out: its cut could hide what marks a secret, or a pattern's
/// start. A missing log has no lines.
fn tail(path: &Path, from: u64) -> std::io::Result<Tail> {
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Tail {
                lines: Vec::new(),
                cut: false,
            });
        }
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    let floor = if len < from { 0 } else { from };
    let tail_start = len.saturating_sub(TAIL_BYTES);
    // Reading from `floor` itself: go back to the start of its line, at
    // most another TAIL_BYTES.
    let start = if tail_start > floor {
        tail_start
    } else {
        floor.saturating_sub(TAIL_BYTES)
    };
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(len.saturating_sub(start))
        .read_to_end(&mut bytes)?;
    let mut cut = start > 0;
    if tail_start <= floor {
        let before = usize::try_from(floor - start).unwrap_or(usize::MAX);
        if let Some(at) = bytes
            .get(..before)
            .and_then(|b| b.iter().rposition(|c| matches!(c, b'\n' | b'\r')))
        {
            // The line holding `floor` starts after this separator: whole.
            bytes.drain(..=at);
            cut = false;
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.split(['\n', '\r']).collect();
    let cut = cut && !lines.is_empty();
    if cut {
        lines.remove(0);
    }
    Ok(Tail {
        lines: lines.into_iter().map(plain).collect(),
        cut,
    })
}

/// The last line of `tail` with something in it: secrets out, then cut to
/// [`LINE_CHARS`] characters.
fn last_line(tail: &Tail) -> Option<String> {
    tail.lines
        .iter()
        .rfind(|l| !l.trim().is_empty())
        // Redacted whole, then cut: a cut could hide a token's prefix.
        .map(|l| {
            kitchn_core::redact(l.trim())
                .chars()
                .take(LINE_CHARS)
                .collect()
        })
        .or_else(|| tail.cut.then(|| LINE_TOO_LONG.to_owned()))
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
    /// How far it is, when it has a progress pattern its log matched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<Progress>,
}

/// How far a job is, and when it may end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    #[serde(flatten)]
    pub count: Count,
    /// Seconds left at the rate so far, while it runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u64>,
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
    let whole = tail(&job.log, 0).ok();
    let running = st == Some(JobState::Running);
    let progress = job.watch.progress.as_ref().and_then(|rule| {
        let count = job_log::progress_of(&whole.as_ref()?.lines, rule)?;
        Some(Progress {
            count,
            eta_secs: running
                .then(|| job_log::eta_secs(count, now.saturating_sub(job.started)))
                .flatten(),
        })
    });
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
        last_line: whole.as_ref().and_then(last_line),
        log_age,
        quiet: running && quiet_after.is_some_and(|q| log_age >= q),
        progress,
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
    keeps_by(home, meta, true)
}

/// Why `meta`'s pane must stay: a job it owns is running, or the jobs
/// cannot be read. Unlike [`keeps`], a job is not `meta`'s for running in
/// its worktree: a cook and its inspections share one, and each pane
/// closes on its own jobs.
#[must_use]
pub fn keeps_own(home: &Home, meta: &TaskMeta) -> Option<String> {
    keeps_by(home, meta, false)
}

fn keeps_by(home: &Home, meta: &TaskMeta, by_worktree: bool) -> Option<String> {
    let (jobs, bad) = match load_all(home) {
        Ok(found) => found,
        Err(e) => return Some(format!("its jobs could not be read: {e:#}")),
    };
    if let Some(why) = bad.first() {
        return Some(format!("a job record could not be read: {why}"));
    }
    let wt = meta.worktree.as_deref().filter(|_| by_worktree);
    jobs.iter()
        .filter(|j| j.owner == meta.id || wt.is_some_and(|w| j.cwd.starts_with(w)))
        .find_map(|j| match state(j) {
            Ok(JobState::Running) => Some(format!("its job {} ({}) runs", j.id, j.name)),
            Ok(JobState::Ended(_) | JobState::Failed(_) | JobState::Gone) => None,
            Err(e) => Some(format!("job {} could not be read: {e:#}", j.id)),
        })
}

/// What a task's own jobs still hold back: its work is not finished before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Pending {
    /// This job runs, or its end is still to be told to the task.
    Job {
        /// Its number.
        id: JobId,
        /// Its name.
        name: String,
    },
    /// Whether one runs could not be read.
    Unread {
        /// Why.
        why: String,
    },
}

impl fmt::Display for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Job { id, name } => write!(f, "waits for its job {id} ({name})"),
            Self::Unread { why } => write!(f, "waits: its jobs could not be read ({why})"),
        }
    }
}

/// What of the jobs `task` owns is pending. A job that ended, or is gone
/// without an end line, is pending only until the task hears it, and only
/// with its tab open (`tab_open`): a closed one cannot hear it.
#[must_use]
pub fn pending(home: &Home, task: &TaskId, tab_open: bool) -> Option<Pending> {
    let unread = |why: String| Some(Pending::Unread { why });
    let (jobs, bad) = match load_all(home) {
        Ok(found) => found,
        Err(e) => return unread(format!("{e:#}")),
    };
    if let Some(why) = bad.into_iter().next() {
        return unread(why);
    }
    jobs.into_iter()
        .filter(|j| j.owner == *task)
        .find_map(|j| match state(&j) {
            Ok(JobState::Ended(_) | JobState::Failed(_) | JobState::Gone)
                if !tab_open || j.owner_told.is_some() || j.stopped_at.is_some() =>
            {
                None
            }
            Ok(JobState::Running | JobState::Ended(_) | JobState::Failed(_) | JobState::Gone) => {
                Some(Pending::Job {
                    id: j.id,
                    name: j.name,
                })
            }
            Err(e) => unread(format!("job {}: {e:#}", j.id)),
        })
}

/// Who hears a line about a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hearer {
    /// The task, or the sous-chef, that started it.
    Owner,
    /// Its project's sous-chef.
    Sous,
}

/// Where the sweep types a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum To<'a> {
    /// The sous-chef of the project rooted here, through its outbox.
    Sous(&'a Path),
    /// This task's pane.
    Task(&'a TaskId),
}

/// What became of a line for a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Typed, or kept (the sous-chef's outbox, the task's waiting orders)
    /// until it can take it.
    Told,
    /// Its tab is closed: it stays due until the task is reopened.
    Later,
    /// The task is gone or closed: nobody is left to tell.
    Nobody,
}

/// A line due about a job, and its record once the line is told.
#[derive(Debug)]
struct Note {
    to: Hearer,
    text: String,
    told: Job,
}

/// How `st` ended, in a few words; `None` while it runs.
pub(crate) fn end_words(st: JobState) -> Option<String> {
    match st {
        JobState::Running => None,
        JobState::Ended(EndedBy::Exit) => Some("ended: exit 0".into()),
        JobState::Ended(EndedBy::DoneLine) => Some("ended: its done line".into()),
        JobState::Failed(FailedBy::Exit(code)) => Some(format!("failed: exit {code}")),
        JobState::Failed(FailedBy::FailLine) => Some("failed: its fail line".into()),
        JobState::Gone => Some("gone: no exit code or end line".into()),
    }
}

/// Whether `job` checks its project: its name or command says `check`, or
/// its command holds the project's `checkCommand`.
fn is_check(job: &Job, check_command: Option<&str>) -> bool {
    let command = job.command.join(" ");
    let says = |s: &str| s.to_lowercase().contains("check");
    says(&job.name)
        || says(&command)
        || check_command
            .map(str::trim)
            .is_some_and(|c| !c.is_empty() && command.contains(c))
}

/// The lines due now about `job`, shown as `r`: how it ended, once to the
/// task or sous-chef that started it (`owner_is_sous`: the sous-chef) and
/// once to its sous-chef when it failed or is a check (`check`); or that it
/// went quiet, to its sous-chef. A job `kitchn job stop` ended is told to
/// nobody: whoever stopped it knows.
fn notes(job: &Job, r: &JobRow, check: bool, owner_is_sous: bool) -> Vec<Note> {
    let last = r.last_line.as_deref().unwrap_or("(empty)");
    match r.state {
        Some(JobState::Running) if r.quiet => {
            let changed = modified_secs(&job.log).unwrap_or(job.started);
            if job.quiet_told == Some(changed) {
                return Vec::new();
            }
            let mut told = job.clone();
            told.quiet_told = Some(changed);
            vec![Note {
                to: Hearer::Sous,
                text: format!(
                    "kitchn job: job {} ({}) of {} has written nothing to its log for {}m; last line: {last}. kitchn job stop {} --confirm stops it.",
                    job.id,
                    job.name,
                    job.owner,
                    r.log_age / 60,
                    job.id
                ),
                told,
            }]
        }
        Some(st @ (JobState::Ended(_) | JobState::Failed(_) | JobState::Gone))
            if job.stopped_at.is_none() =>
        {
            let Some(how) = end_words(st) else {
                return Vec::new();
            };
            let log = job.log.display();
            let for_sous = format!(
                "kitchn job: job {} ({}) of {} {how}; last line: {last}; log: {log}. kitchn job list shows it.",
                job.id, job.name, job.owner
            );
            let owner_due = job.owner_told.is_none();
            let sous_due = job.sous_told.is_none() && (check || matches!(st, JobState::Failed(_)));
            let now = crate::util::now_utc();
            let mut notes = Vec::new();
            if owner_is_sous {
                // One line: the sous-chef started it.
                if owner_due || sous_due {
                    let mut told = job.clone();
                    told.owner_told = Some(now.clone());
                    told.sous_told = Some(now);
                    notes.push(Note {
                        to: Hearer::Owner,
                        text: for_sous,
                        told,
                    });
                }
                return notes;
            }
            if owner_due {
                let mut told = job.clone();
                told.owner_told = Some(now.clone());
                notes.push(Note {
                    to: Hearer::Owner,
                    text: format!(
                        "kitchn job: your job {} ({}) {how}; last line: {last}; log: {log}",
                        job.id, job.name
                    ),
                    told,
                });
            }
            if sous_due {
                let mut told = job.clone();
                told.sous_told = Some(now);
                notes.push(Note {
                    to: Hearer::Sous,
                    text: for_sous,
                    told,
                });
            }
            notes
        }
        Some(JobState::Running | JobState::Ended(_) | JobState::Failed(_) | JobState::Gone)
        | None => Vec::new(),
    }
}

/// The `checkCommand` of `project` (its own, else the global one), from
/// the settings.
fn check_command(config: Option<&Config>, project: &str) -> Option<String> {
    config?.for_project(project).check_command
}

/// How long a job's own sweep waits, at most.
#[derive(Debug, Clone, Copy)]
struct EndedWaits {
    /// For its record: `kitchn job start` saves it just after the job
    /// starts.
    record: Duration,
    /// For the watcher's sweep to finish with the same job: one line
    /// typed, at most Rex's timeout and the house lock. Past it, the
    /// watcher's next minute tells what is still due.
    tell: Duration,
    /// For the task's line lock, then the house lock, before its line is
    /// typed: past it, the line stays due and the job's lock is let go for the watcher's sweep.
    house: Duration,
}

/// The waits of a job's own sweep.
const ENDED_WAITS: EndedWaits = EndedWaits {
    record: Duration::from_secs(10),
    tell: Duration::from_secs(45),
    house: Duration::from_secs(5),
};

/// How often a wait for a record or a job's lock looks again.
const LOOK_EVERY: Duration = Duration::from_millis(50);

/// The lock held while a job's lines are told, `jobs/tell/<n>.lock`: a
/// job's own sweep and the watcher's never tell the same line, and neither
/// waits on another job's.
struct JobLock(fs::File);

impl Drop for JobLock {
    fn drop(&mut self) {
        // As for SweepLock: a forked child may share the open file.
        let _ = self.0.unlock();
    }
}

/// Where job `id`'s lock is.
fn job_lock_path(home: &Home, id: JobId) -> PathBuf {
    dir(home).join("tell").join(format!("{id}.lock"))
}

/// Job `id`'s lock, waiting at most `wait` for whoever holds it; `None`
/// past that. `busy` is called once, when it is found held.
fn lock_job(
    home: &Home,
    id: JobId,
    wait: Duration,
    busy: &mut impl FnMut(),
) -> Result<Option<JobLock>> {
    let path = job_lock_path(home, id);
    if let Some(parent) = path.parent() {
        kitchn_core::private::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let file = kitchn_core::private::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    let end = Instant::now() + wait;
    let mut told_busy = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(JobLock(file))),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(anyhow!("locking {}: {e}", path.display()));
            }
        }
        if !told_busy {
            told_busy = true;
            busy();
        }
        if Instant::now() >= end {
            return Ok(None);
        }
        std::thread::sleep(LOOK_EVERY);
    }
}

/// What every sweep reads once: the quiet bound, the settings, the time.
struct SweepCtx {
    quiet: Option<u64>,
    config: Option<Config>,
    now: u64,
}

impl SweepCtx {
    fn read(home: &Home) -> Self {
        Self {
            quiet: quiet_after(home),
            config: Config::load(home).ok(),
            now: now_secs(),
        }
    }
}

/// One sweep: how each job ended is told once to the task or sous-chef
/// that started it, and to its project's sous-chef when it failed or is a
/// check; a job gone quiet is told to its sous-chef. Each line goes through
/// `tell`; a record notes it only once told, so one not told stays due.
/// Without `confirm`, prints what it would tell. Holds `jobs/sweep.lock`
/// so two sweeps never run at once (another holding it skips this one),
/// and each job's lock while its lines are told: a job whose own sweep
/// holds it is left to that one.
fn sweep_in(
    home: &Home,
    confirm: bool,
    tell: &mut impl FnMut(To<'_>, &str) -> Result<Reach>,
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
    let ctx = SweepCtx::read(home);
    for job in jobs {
        let Some(_job_held) = lock_job(home, job.id, Duration::ZERO, &mut || {})? else {
            continue;
        };
        sweep_job(home, job.id, confirm, &ctx, tell)?;
    }
    Ok(())
}

/// A job's own sweep as it ends (`kitchn job sweep --ended <exit file>`):
/// tells only the job whose exit file is `exit_file`, waiting at most as
/// `waits` says for its record and its lock, never for the watcher's
/// sweep or another job's lines. Past either wait, the watcher's sweep
/// tells what is due.
fn sweep_ended(
    home: &Home,
    exit_file: &Path,
    waits: EndedWaits,
    confirm: bool,
    tell: &mut impl FnMut(To<'_>, &str) -> Result<Reach>,
) -> Result<()> {
    let end = Instant::now() + waits.record;
    let id = loop {
        let (jobs, _) = load_all(home)?;
        if let Some(job) = jobs
            .iter()
            .find(|j| j.exit_file.as_deref() == Some(exit_file))
        {
            break job.id;
        }
        if Instant::now() >= end {
            eprintln!(
                "kitchn job: no job records {}: the watcher tells it",
                exit_file.display()
            );
            return Ok(());
        }
        std::thread::sleep(LOOK_EVERY);
    };
    let Some(_held) = lock_job(home, id, waits.tell, &mut || {})? else {
        eprintln!("kitchn job: job {id} is still being told: the watcher tells what is left");
        return Ok(());
    };
    sweep_job(home, id, confirm, &SweepCtx::read(home), tell)
}

/// Tells what is due about job `id`, as recorded now; the caller holds
/// its lock.
fn sweep_job(
    home: &Home,
    id: JobId,
    confirm: bool,
    ctx: &SweepCtx,
    tell: &mut impl FnMut(To<'_>, &str) -> Result<Reach>,
) -> Result<()> {
    // As recorded now, under the lock.
    let Ok(job) = load(home, id) else {
        return Ok(());
    };
    let st = match state(&job) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("kitchn job: job {}: {e:#}", job.id);
            return Ok(());
        }
    };
    let r = row(home, &job, Some(st), ctx.now, ctx.quiet);
    let check = is_check(
        &job,
        check_command(ctx.config.as_ref(), &r.project).as_deref(),
    );
    let owner_is_sous = crate::sous::of_task(home, job.owner.as_str()).is_some();
    for note in notes(&job, &r, check, owner_is_sous) {
        let whom = match (note.to, owner_is_sous) {
            (Hearer::Owner, false) => job.owner.to_string(),
            (Hearer::Owner, true) | (Hearer::Sous, _) => "its sous-chef".into(),
        };
        if !confirm {
            println!("would tell {whom}: {}", note.text);
            continue;
        }
        let root = owner_root(home, &job.owner);
        let to = match (note.to, owner_is_sous, root.as_deref()) {
            (Hearer::Owner, false, _) => To::Task(&job.owner),
            (Hearer::Owner, true, Some(root)) | (Hearer::Sous, _, Some(root)) => To::Sous(root),
            (Hearer::Owner, true, None) | (Hearer::Sous, _, None) => {
                eprintln!(
                    "kitchn job: job {}: its owner {} is unknown",
                    job.id, job.owner
                );
                continue;
            }
        };
        match tell(to, &note.text) {
            Ok(Reach::Told) => note_told(home, &note.told)?,
            Ok(Reach::Nobody) => {
                eprintln!(
                    "kitchn job: job {}: {whom} is gone or closed: nobody was told how it ended",
                    job.id
                );
                note_told(home, &note.told)?;
            }
            Ok(Reach::Later) => {}
            Err(e) => eprintln!("kitchn job: job {}: {whom} not told: {e:#}", job.id),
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

/// Whether `a` and `b` record the same job: its process, start and exit
/// file, not only its number.
fn is_same_job(a: &Job, b: &Job) -> bool {
    a.pid == b.pid && a.started == b.started && a.exit_file == b.exit_file
}

/// Records what `told` says was told, on the record as it is now, under
/// the house lock: a mark it sets is kept, one it lacks is left as it is.
/// A record forgotten meanwhile stays forgotten.
fn note_told(home: &Home, told: &Job) -> Result<()> {
    let _lock = home.lock()?;
    let Ok(mut fresh) = load(home, told.id) else {
        return Ok(());
    };
    // Another job under the same number is not the one told about.
    if !is_same_job(&fresh, told) {
        return Ok(());
    }
    if told.owner_told.is_some() {
        fresh.owner_told.clone_from(&told.owner_told);
    }
    if told.sous_told.is_some() {
        fresh.sous_told.clone_from(&told.sous_told);
    }
    if told.quiet_told.is_some() {
        fresh.quiet_told = told.quiet_told;
    }
    save(home, &fresh)
}

/// How long a line waits for its task's line lock and the house lock, both
/// together, before it is typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HouseWait {
    /// As long as their holders keep them (the watcher's sweep).
    Block,
    /// At most this long; past it, the line stays due (a job's own sweep,
    /// which holds the job's lock meanwhile).
    Within(Duration),
}

/// Types `text` into `task`'s pane, under its line lock as `kitchn tell`
/// does, so tidy never closes the pane between this look and the line; the
/// task is stamped as ordered, so its state reads working while it lands.
/// The house lock is held only to look at the record. Locks not had within
/// `wait` leave the line due ([`Reach::Later`]).
fn type_into_task(
    home: &Home,
    rex: &RexCli,
    task: &TaskId,
    text: &str,
    wait: HouseWait,
) -> Result<Reach> {
    let busy = "the house is busy (another kitchn holds its lock)";
    let (lines, lock) = match wait {
        HouseWait::Block => {
            let lines = LineLock::take(home, task)?;
            (lines, home.lock().context(busy)?)
        }
        HouseWait::Within(patience) => {
            let began = Instant::now();
            let Some(lines) = LineLock::take_within(home, task, patience)? else {
                return Ok(Reach::Later);
            };
            let left = patience.saturating_sub(began.elapsed());
            let Some(lock) = home.try_lock(left).context(busy)? else {
                return Ok(Reach::Later);
            };
            (lines, lock)
        }
    };
    let meta = match home.load(task) {
        Ok(m) => m,
        Err(kitchn_core::Error::NoTask(_)) => return Ok(Reach::Nobody),
        Err(e) => return Err(e).with_context(|| format!("reading task {task}")),
    };
    drop(lock);
    if !meta.is_open() {
        return Ok(Reach::Nobody);
    }
    let Some(block) = &meta.block else {
        return Ok(Reach::Later);
    };
    if !rex.pane_exists(block)? {
        return Ok(Reach::Later);
    }
    // Typed, or kept until its prompt is empty: told either way.
    let line = Line::new(Weight::Nudge, text);
    match crate::orders::give(home, rex, &lines, &meta, line)
        .with_context(|| format!("the line for task {task} was refused"))?
    {
        Given::Typed { .. } | Given::Queued(_) => {}
    }
    crate::activity::note(home, &meta, kitchn_core::ActivityKind::Event, text);
    Ok(Reach::Told)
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
    watch: Watch,
) -> Result<()> {
    let home = Home::from_env()?;
    let owner = owner(&home, task)?;
    let cwd = std::env::current_dir().context("reading the current folder")?;
    let exe = std::env::current_exe().context("finding kitchn itself, to tell the job's end")?;
    let (job, _child) = start_in(
        &home,
        owner,
        name,
        JobRun {
            log,
            cwd: &cwd,
            command,
        },
        watch,
        Some(&exe),
    )?;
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
pub fn run_add(
    task: Option<&str>,
    name: Option<&str>,
    pid: u32,
    log: &Path,
    watch: Watch,
) -> Result<()> {
    let home = Home::from_env()?;
    let owner = owner(&home, task)?;
    let here = std::env::current_dir().context("reading the current folder")?;
    let job = add_in(&home, owner, pid, name, log, &here, watch)?;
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
            "{:>3}  {:<18} {:<24} {}{}{}  since {}",
            r.id,
            state,
            r.owner,
            r.name,
            if r.quiet { "  (quiet)" } else { "" },
            r.progress.map(progress_text).unwrap_or_default(),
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

/// `  9/17, ~13m left`: how far a job is, as `kitchn job list` says it.
fn progress_text(p: Progress) -> String {
    let left = p
        .eta_secs
        .map(|s| format!(", ~{} left", span(s)))
        .unwrap_or_default();
    format!("  {}/{}{left}", p.count.done, p.count.total)
}

/// "45s", "45m", "3h", "2d": a span of seconds, as the board's ages read.
#[must_use]
pub fn span(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3_600 => format!("{}m", s / 60),
        s if s < 2 * 86_400 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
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

/// `kitchn job sweep [--confirm] [--ended <exit file>]`: the watcher's
/// each minute, telling once how each job ended, to the task or sous-chef
/// that started it and, for a failure or a check, to its sous-chef, and a
/// sous-chef once about a job of its project gone quiet; with `ended`, a
/// job's own as it ends, for that job alone. Both then look again at the
/// cooks held back by a job ([`crate::ready::look_again`]). The watcher's
/// also closes a jobs pane its cook left behind ([`crate::jobs_pane`]).
///
/// # Errors
/// When the jobs cannot be listed or a record cannot be saved.
pub fn run_sweep(confirm: bool, ended: Option<&Path>) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let house = match ended {
        Some(_) => HouseWait::Within(ENDED_WAITS.house),
        None => HouseWait::Block,
    };
    let mut tell = |to: To<'_>, text: &str| match to {
        To::Sous(root) => crate::sous::tell(
            root,
            &crate::outbox::Sender::Kitchn(crate::outbox::Source::Job),
            text,
        )
        .map(|()| Reach::Told),
        To::Task(task) => type_into_task(&home, &rex, task, text, house),
    };
    if let Some(exit_file) = ended {
        let told = sweep_ended(&home, exit_file, ENDED_WAITS, confirm, &mut tell);
        if confirm {
            crate::ready::look_again(&home, &rex);
        }
        return told;
    }
    let told = sweep_in(&home, confirm, &mut tell);
    if !confirm {
        return told;
    }
    crate::ready::look_again(&home, &rex);
    // Whatever came of the ends: neither keeps the other from being done.
    let cleaned = crate::jobs_pane::sweep(&home, &rex);
    if let (Err(_), Err(e)) = (&told, &cleaned) {
        eprintln!("kitchn: jobs panes: {e:#}");
    }
    told.and(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The last line `path` shows.
    fn last_of(path: &Path) -> Option<String> {
        tail(path, 0).ok().as_ref().and_then(last_line)
    }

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
            JobRun {
                log: Path::new("job.log"),
                cwd,
                command: &words(command),
            },
            Watch::default(),
            None,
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
        while last_of(&job.log).is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(last_of(&job.log).as_deref(), Some("hello"));
    }

    #[test]
    fn a_job_that_exits_zero_ended_and_non_zero_failed() {
        let (tmp, home) = home();
        let (ok, mut c1) = start(&home, tmp.path(), &["true"]);
        let (bad, mut c2) = start(&home, tmp.path(), &["sh", "-c", "echo boom >&2; exit 3"]);
        reap(&mut c1);
        reap(&mut c2);
        assert_eq!(
            wait_state(&ok, JobState::Ended(EndedBy::Exit)),
            JobState::Ended(EndedBy::Exit)
        );
        assert_eq!(
            wait_state(&bad, JobState::Failed(FailedBy::Exit(3))),
            JobState::Failed(FailedBy::Exit(3))
        );
        assert_eq!(last_of(&bad.log).as_deref(), Some("boom"));
        assert_eq!(bad.id, JobId(2), "numbers follow each other");
        // A command that cannot run fails too.
        let (missing, mut c3) = start(&home, tmp.path(), &["/no/such/program"]);
        reap(&mut c3);
        assert_eq!(
            wait_state(&missing, JobState::Failed(FailedBy::Exit(127))),
            JobState::Failed(FailedBy::Exit(127))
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
            Watch::default(),
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!((job.pid, job.name.as_str()), (pid, "waiter"));
        assert_eq!(job.command, ["sleep 30"]);
        assert_eq!(job.exit_file, None);
        assert_eq!(job.cwd.canonicalize().ok(), tmp.path().canonicalize().ok());
        assert_eq!(state(&job).ok(), Some(JobState::Running));
        let twice = add_in(
            &home,
            id("t1"),
            pid,
            None,
            Path::new("w.log"),
            tmp.path(),
            Watch::default(),
        );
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
        let gone = add_in(
            &home,
            id("t1"),
            pid,
            None,
            Path::new("w.log"),
            tmp.path(),
            Watch::default(),
        );
        assert!(gone.is_err_and(|e| e.to_string().contains("is not running")));
        assert!(
            add_in(
                &home,
                id("t1"),
                1,
                None,
                Path::new("w.log"),
                tmp.path(),
                Watch::default()
            )
            .is_err()
        );
    }

    #[test]
    fn add_refuses_another_user_s_process() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let ps = Command::new("ps")
            .args(["-axo", "pid=,uid=,etime="])
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        // Root's processes past launchd (pid 1 is refused before ownership
        // is read), the longest running first: they are the least likely
        // to end during the test. One that ends before it is read anyway
        // is skipped; the first still running must be refused as root's.
        let mut roots: Vec<(u64, u32)> = String::from_utf8_lossy(&ps.stdout)
            .lines()
            .filter_map(|l| {
                let mut w = l.split_whitespace();
                let pid = w.next()?.parse::<u32>().ok()?;
                let uid = w.next()?.parse::<u32>().ok()?;
                let secs = crate::procs::etime_secs(w.next()?)?;
                (pid > 1 && uid == 0).then_some((secs, pid))
            })
            .collect();
        roots.sort_unstable_by(|a, b| b.cmp(a));
        assert!(!roots.is_empty(), "no process of root's");
        let refused = roots
            .iter()
            .map(|&(_, pid)| {
                add_in(
                    &home,
                    id("t1"),
                    pid,
                    None,
                    Path::new("l"),
                    tmp.path(),
                    Watch::default(),
                )
            })
            .find(|r| {
                !r.as_ref()
                    .is_err_and(|e| e.to_string().contains("is not running"))
            })
            .unwrap_or_else(|| unreachable!("every process of root's ended"));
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
        wait_state(&done, JobState::Ended(EndedBy::Exit));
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
        wait_state(&failed, JobState::Failed(FailedBy::Exit(1)));
        let mut forget_meanwhile =
            |_: To<'_>, _: &str| forget_in(&home, failed.id).map(|_| Reach::Told);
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
        let empty = start_in(
            &home,
            id("t2"),
            None,
            JobRun {
                log: Path::new("l"),
                cwd: tmp.path(),
                command: &[],
            },
            Watch::default(),
            None,
        );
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
        wait_state(&done, JobState::Ended(EndedBy::Exit));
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
        assert_eq!(last_of(&log), None);
        fs::write(&log, "").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_of(&log), None);
        let mut text = "x".repeat(20_000);
        text.push_str("\nposted 12/40\r\u{1b}[32mposted 13/40\u{1b}[0m\n\n  \n");
        fs::write(&log, text).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_of(&log).as_deref(), Some("posted 13/40"));
        fs::write(&log, "y".repeat(500)).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_of(&log).map(|l| l.chars().count()), Some(LINE_CHARS));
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
        assert_eq!(last_of(&log).as_deref(), Some(LINE_TOO_LONG));
        fs::write(&log, format!("{secret}\nposted 2/40\n")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_of(&log).as_deref(), Some("posted 2/40"));
        // Exactly the window: read from the start, so whole and redacted.
        let whole = format!("password={}", "p".repeat(TAIL_BYTES_USIZE - 10));
        fs::write(&log, format!("{whole}\n")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(last_of(&log).as_deref(), Some("password=[redacted]"));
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
            last_of(&log).as_deref(),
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
                owner_told: None,
                sous_told: None,
                quiet_told: None,
                watch: Watch::default(),
                log_from: 0,
            },
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// [`record`]'s job, read with `watch`.
    fn watched(home: &Home, log: &Path, started: u64, watch: Watch) -> Job {
        let mut job = record(home, "t1", log, started);
        job.watch = watch;
        save(home, &job).unwrap_or_else(|e| unreachable!("{e:#}"));
        job
    }

    fn patterns(done: Option<&str>, fail: Option<&str>, progress: Option<&str>) -> Watch {
        Watch::new(done, fail, progress, None).unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    #[test]
    fn a_gone_job_s_last_lines_say_how_it_ended() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let log = tmp.path().join("w.log");
        let job = watched(
            &home,
            &log,
            1,
            patterns(Some("^DONE"), Some("^ERROR"), None),
        );
        let ended = |text: &str| {
            fs::write(&log, text).unwrap_or_else(|e| unreachable!("{e}"));
            state(&job).unwrap_or_else(|e| unreachable!("{e:#}"))
        };
        assert_eq!(
            ended("posted 17/17\nDONE\n\n"),
            JobState::Ended(EndedBy::DoneLine)
        );
        assert_eq!(
            ended("DONE part 1\nERROR: disk full\n"),
            JobState::Failed(FailedBy::FailLine)
        );
        assert_eq!(ended("posted 3/17\n"), JobState::Gone);
        assert_eq!(JobState::Gone.to_string(), "gone (no end line)");
        // Without patterns, a DONE line decides nothing.
        let plain = record(&home, "t1", &log, 1);
        fs::write(&log, "DONE\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(state(&plain).ok(), Some(JobState::Gone));
        // No log at all: gone.
        fs::remove_file(&log).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(state(&job).ok(), Some(JobState::Gone));
        // The record keeps its patterns.
        assert_eq!(
            load(&home, job.id).ok().map(|j| j.watch),
            Some(job.watch.clone())
        );
    }

    #[test]
    fn only_an_end_line_written_after_the_job_was_recorded_counts() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let log = tmp.path().join("w.log");
        // An earlier run's end and count are in the log already.
        fs::write(&log, "imported 5/9\nDONE\n").unwrap_or_else(|e| unreachable!("{e}"));
        let mut job = watched(
            &home,
            &log,
            1_000,
            patterns(Some("^DONE$"), None, Some(r"imported (\d+)/(\d+)")),
        );
        job.log_from = fs::metadata(&log).map_or(0, |m| m.len());
        assert_eq!(state(&job).ok(), Some(JobState::Gone));
        let r = row(&home, &job, Some(JobState::Running), 1_600, None);
        assert_eq!(
            r.last_line.as_deref(),
            Some("DONE"),
            "the last line still shows"
        );
        // What the job writes decides, and its newest count wins.
        fs::write(&log, "imported 5/9\nDONE\nimported 1/3\nDONE\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(state(&job).ok(), Some(JobState::Ended(EndedBy::DoneLine)));
        assert_eq!(
            row(&home, &job, Some(JobState::Running), 1_600, None)
                .progress
                .map(|p| p.count),
            Some(Count { done: 1, total: 3 })
        );
        // A log shorter than at the start was replaced: all of it counts.
        fs::write(&log, "DONE\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(state(&job).ok(), Some(JobState::Ended(EndedBy::DoneLine)));
        // The line holding the offset is read whole: "prefix" then the
        // job's "DONE" is one line, "prefixDONE", no end line.
        fs::write(&log, "earlier\nprefix").unwrap_or_else(|e| unreachable!("{e}"));
        job.log_from = 14;
        fs::write(&log, "earlier\nprefixDONE\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(state(&job).ok(), Some(JobState::Gone));
        fs::write(&log, "earlier\nprefixDONE\nDONE\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(state(&job).ok(), Some(JobState::Ended(EndedBy::DoneLine)));
        // An offset at a line's start reads from it.
        job.log_from = 8;
        fs::write(&log, "earlier\nDONE\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(state(&job).ok(), Some(JobState::Ended(EndedBy::DoneLine)));
        // A line holding the offset that began before the window read is
        // not whole: left out.
        let filler = "x".repeat(usize::try_from(TAIL_BYTES).unwrap_or(0) + 10);
        fs::write(&log, format!("{filler}DONE\n")).unwrap_or_else(|e| unreachable!("{e}"));
        job.log_from = TAIL_BYTES + 10;
        assert_eq!(state(&job).ok(), Some(JobState::Gone));
    }

    #[test]
    fn a_log_that_cannot_be_read_leaves_the_end_unknown() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        // A folder where the log should be: it opens but cannot be read.
        let log = tmp.path().join("w.log");
        fs::create_dir(&log).unwrap_or_else(|e| unreachable!("{e}"));
        let job = watched(&home, &log, 1, patterns(Some("^DONE$"), None, None));
        assert!(
            state(&job)
                .err()
                .is_some_and(|e| format!("{e:#}").contains("reading its log")),
        );
        let (rows, errors) = rows(&home, None);
        assert_eq!(rows.first().map(|r| r.state), Some(None));
        assert!(
            errors.iter().any(|e| e.contains("reading its log")),
            "{errors:?}"
        );
        // Without end patterns the log is never read: gone.
        let plain = record(&home, "t1", &log, 1);
        assert_eq!(state(&plain).ok(), Some(JobState::Gone));
    }

    #[test]
    fn a_captured_exit_code_wins_over_the_log() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let (job, mut child) = start_in(
            &home,
            id("t1"),
            None,
            JobRun {
                log: Path::new("job.log"),
                cwd: tmp.path(),
                command: &words(&["sh", "-c", "echo ERROR but fine; exit 0"]),
            },
            patterns(None, Some("^ERROR"), None),
            None,
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        reap(&mut child);
        assert_eq!(
            wait_state(&job, JobState::Ended(EndedBy::Exit)),
            JobState::Ended(EndedBy::Exit)
        );
    }

    #[test]
    fn a_row_says_how_far_a_job_is_and_when_it_may_end() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let log = tmp.path().join("p.log");
        fs::write(&log, "posted 3/12\nwaiting 30s\n").unwrap_or_else(|e| unreachable!("{e}"));
        let job = watched(
            &home,
            &log,
            1_000,
            patterns(None, None, Some(r"posted (\d+)/(\d+)")),
        );
        let count = Count { done: 3, total: 12 };
        let running = row(&home, &job, Some(JobState::Running), 1_600, None);
        assert_eq!(
            running.progress,
            Some(Progress {
                count,
                eta_secs: Some(1_800)
            })
        );
        assert_eq!(running.last_line.as_deref(), Some("waiting 30s"));
        // Once it ended, no time is left to tell.
        let ended = row(
            &home,
            &job,
            Some(JobState::Ended(EndedBy::Exit)),
            1_600,
            None,
        );
        assert_eq!(
            ended.progress,
            Some(Progress {
                count,
                eta_secs: None
            })
        );
        let json = serde_json::to_value(&running).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            json["progress"],
            serde_json::json!({"done": 3, "total": 12, "etaSecs": 1_800})
        );
        // Nothing read yet, or no pattern: no progress.
        fs::write(&log, "starting\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            row(&home, &job, Some(JobState::Running), 1_600, None).progress,
            None
        );
        let plain = record(&home, "t1", &log, 1_000);
        fs::write(&log, "posted 3/12\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            row(&home, &plain, Some(JobState::Running), 1_600, None).progress,
            None
        );
        assert!(
            serde_json::to_value(row(&home, &plain, None, 1_600, None))
                .is_ok_and(|v| v.get("progress").is_none())
        );
    }

    #[test]
    fn a_fail_line_is_told_like_an_exit_code() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let log = tmp.path().join("w.log");
        fs::write(&log, "ERROR: quota\n").unwrap_or_else(|e| unreachable!("{e}"));
        let job = watched(&home, &log, 1, patterns(None, Some("^ERROR"), None));
        let st = state(&job).unwrap_or_else(|e| unreachable!("{e:#}"));
        let r = row(&home, &job, Some(st), 100, None);
        let due = notes(&job, &r, false, false);
        let texts: Vec<(Hearer, &str)> = due.iter().map(|n| (n.to, n.text.as_str())).collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert!(
            texts.iter().any(|(to, t)| *to == Hearer::Owner
                && t.starts_with(
                    "kitchn job: your job 1 (poster) failed: its fail line; last line: ERROR: quota;"
                )),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|(to, t)| *to == Hearer::Sous
                && t.starts_with(
                    "kitchn job: job 1 (poster) of t1 failed: its fail line; last line: ERROR: quota;"
                )),
            "{texts:?}"
        );
        let mut told = job.clone();
        for n in &due {
            told.owner_told = told.owner_told.or_else(|| n.told.owner_told.clone());
            told.sous_told = told.sous_told.or_else(|| n.told.sous_told.clone());
        }
        assert!(notes(&told, &r, false, false).is_empty(), "told twice");
    }

    /// Every sweep line, with where it went.
    type Heard = std::cell::RefCell<Vec<(String, String)>>;

    /// A teller that records each line in `heard` and answers `reach`.
    fn hears<'a>(
        heard: &'a Heard,
        reach: &'a std::cell::Cell<Reach>,
    ) -> impl FnMut(To<'_>, &str) -> Result<Reach> + 'a {
        |to, text| {
            let whom = match to {
                To::Sous(root) => format!("sous {}", root.display()),
                To::Task(task) => format!("task {task}"),
            };
            heard.borrow_mut().push((whom, text.to_owned()));
            Ok(reach.get())
        }
    }

    #[test]
    fn every_end_is_told_once_to_its_starter_and_a_check_s_to_its_sous_chef() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let mut config = Config::default();
        config.projects.insert(
            "shop".into(),
            serde_json::from_value(serde_json::json!({ "checkCommand": "cargo xtest" }))
                .unwrap_or_else(|e| unreachable!("{e}")),
        );
        config.save(&home).unwrap_or_else(|e| unreachable!("{e}"));
        let done = patterns(Some("^DONE"), Some("^ERROR"), None);
        let ended = |name: &str, command: &[&str], n: &str| {
            let log = tmp.path().join(format!("{n}.log"));
            fs::write(&log, "DONE all 12\n").unwrap_or_else(|e| unreachable!("{e}"));
            let mut job = watched(&home, &log, 1, done.clone());
            job.name = name.into();
            job.command = words(command);
            save(&home, &job).unwrap_or_else(|e| unreachable!("{e:#}"));
            job
        };
        let poster = ended("poster", &["python3", "post.py"], "a");
        let check = ended("just check", &["just", "check"], "b");
        let named = ended("tests", &["cargo", "xtest", "--all"], "c");
        let mut stopped = ended("lint", &["cargo", "check"], "d");
        stopped.stopped_at = Some(utc_from_unix(5));
        save(&home, &stopped).unwrap_or_else(|e| unreachable!("{e:#}"));
        let heard = Heard::default();
        let reach = std::cell::Cell::new(Reach::Told);
        sweep_in(&home, false, &mut hears(&heard, &reach))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(heard.borrow().is_empty(), "a preview tells nothing");
        for _ in 0..2 {
            sweep_in(&home, true, &mut hears(&heard, &reach))
                .unwrap_or_else(|e| unreachable!("{e:#}"));
        }
        let heard = heard.into_inner();
        let to_task: Vec<&str> = heard
            .iter()
            .filter(|(w, _)| w == "task t1")
            .map(|(_, t)| t.as_str())
            .collect();
        let to_sous: Vec<&str> = heard
            .iter()
            .filter(|(w, _)| w == "sous /src/shop")
            .map(|(_, t)| t.as_str())
            .collect();
        assert_eq!(heard.len(), 5, "{heard:?}");
        // Each end its starter hears once, a stopped one never.
        for job in [&poster, &check, &named] {
            let line = format!(
                "kitchn job: your job {} ({}) ended: its done line; last line: DONE all 12; log: {}",
                job.id,
                job.name,
                job.log.display()
            );
            assert!(to_task.contains(&line.as_str()), "{line}\n{to_task:?}");
        }
        // A check, by its words or the project's checkCommand, reaches the
        // sous-chef too; a plain job that ended well does not.
        assert_eq!(to_sous.len(), 2, "{to_sous:?}");
        assert!(to_sous.iter().any(|t| t.starts_with(&format!(
            "kitchn job: job {} (just check) of t1 ended: its done line;",
            check.id
        ))));
        assert!(to_sous.iter().any(|t| t.contains("(tests) of t1 ended")));
        assert!(load(&home, stopped.id).is_ok_and(|j| j.owner_told.is_none()));
    }

    #[test]
    fn an_end_waits_for_its_task_s_tab_and_a_gone_task_is_not_waited_for() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let log = tmp.path().join("w.log");
        fs::write(&log, "DONE\n").unwrap_or_else(|e| unreachable!("{e}"));
        let job = watched(&home, &log, 1, patterns(Some("^DONE"), None, None));
        let heard = Heard::default();
        let reach = std::cell::Cell::new(Reach::Later);
        sweep_in(&home, true, &mut hears(&heard, &reach)).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(
            load(&home, job.id).is_ok_and(|j| j.owner_told.is_none()),
            "still due"
        );
        reach.set(Reach::Nobody);
        sweep_in(&home, true, &mut hears(&heard, &reach)).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(load(&home, job.id).is_ok_and(|j| j.owner_told.is_some()));
        sweep_in(&home, true, &mut hears(&heard, &reach)).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(heard.borrow().len(), 2, "nobody left: not tried again");
    }

    /// Starts `command` for task `t1` in `dir`, ended by `teller`, and
    /// waits for its wrapper, the teller's run included.
    fn run_telling(home: &Home, dir: &Path, command: &[&str], teller: &Path) -> Job {
        task(home, "t1", &dir.join("wt"));
        let (job, mut child) = start_in(
            home,
            id("t1"),
            Some("prices"),
            JobRun {
                log: Path::new("job.log"),
                cwd: dir,
                command: &words(command),
            },
            Watch::default(),
            Some(teller),
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        reap(&mut child);
        job
    }

    #[test]
    fn a_job_s_end_runs_its_sweep_once_its_exit_code_is_written() {
        let (tmp, home) = home();
        let teller = tmp.path().join("kitchn");
        let told = tmp.path().join("told");
        // Says how it was run and the exit code it found, and writes
        // where the job's output goes.
        crate::test_exe::write(
            &teller,
            &format!(
                "#!/bin/sh\necho noise; echo noise >&2\nprintf '%s|' \"$*\" \"$(cat '{}'/*.exit)\" > '{}'\n",
                dir(&home).display(),
                told.display()
            ),
        );
        let job = run_telling(
            &home,
            tmp.path(),
            &["sh", "-c", "echo 3 prices wrong; exit 4"],
            &teller,
        );
        let exit = job.exit_file.clone().unwrap_or_default();
        let want = format!("job sweep --confirm --ended {}|4|", exit.display());
        assert_eq!(fs::read_to_string(&told).ok(), Some(want));
        assert_eq!(state(&job).ok(), Some(JobState::Failed(FailedBy::Exit(4))));
        // The sweep's output stays out of the log that tells the end.
        assert_eq!(last_of(&job.log).as_deref(), Some("3 prices wrong"));
    }

    #[test]
    fn a_job_without_a_teller_or_with_a_broken_one_still_records_its_end() {
        let (tmp, home) = home();
        let missing = tmp.path().join("no-kitchn-here");
        let job = run_telling(&home, tmp.path(), &["true"], &missing);
        assert_eq!(state(&job).ok(), Some(JobState::Ended(EndedBy::Exit)));
        assert_eq!(
            last_of(&job.log),
            None,
            "the teller's error reached the log"
        );

        let failing = tmp.path().join("kitchn");
        crate::test_exe::write(&failing, "#!/bin/sh\nexit 9\n");
        let job = run_telling(&home, tmp.path(), &["sh", "-c", "exit 2"], &failing);
        assert_eq!(state(&job).ok(), Some(JobState::Failed(FailedBy::Exit(2))));

        // An empty teller runs nothing: only the watcher's sweep tells.
        let (job, mut child) = start(&home, tmp.path(), &["sh", "-c", "echo plain"]);
        reap(&mut child);
        assert_eq!(state(&job).ok(), Some(JobState::Ended(EndedBy::Exit)));
        assert_eq!(last_of(&job.log).as_deref(), Some("plain"));
    }

    /// A job of task `t1` that ended with code `code`, by its exit file.
    fn ended_job(home: &Home, dir: &Path, name: &str, code: i32) -> Job {
        let log = dir.join(format!("{name}.log"));
        fs::write(&log, format!("{name} out\n")).unwrap_or_else(|e| unreachable!("{e}"));
        let mut job = record(home, "t1", &log, 1);
        let exit = dir.join(format!("{name}.exit"));
        fs::write(&exit, format!("{code}\n")).unwrap_or_else(|e| unreachable!("{e}"));
        job.name = name.to_owned();
        job.exit_file = Some(exit);
        job.owner_told = None;
        job.sous_told = None;
        save(home, &job).unwrap_or_else(|e| unreachable!("{e:#}"));
        job
    }

    #[test]
    fn a_job_s_own_sweep_tells_it_alone_and_the_watcher_s_leaves_it() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let older = ended_job(&home, tmp.path(), "older", 0);
        let ending = ended_job(&home, tmp.path(), "ending", 0);
        let heard = Heard::default();
        let reach = std::cell::Cell::new(Reach::Told);
        let exit = ending.exit_file.clone().unwrap_or_default();
        sweep_ended(&home, &exit, ENDED_WAITS, true, &mut hears(&heard, &reach))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        let lines = heard.take();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].1.starts_with(&format!(
            "kitchn job: your job {} (ending) ended",
            ending.id
        )));
        assert!(
            load(&home, older.id).is_ok_and(|j| j.owner_told.is_none()),
            "the older one was told"
        );

        // The watcher's sweep leaves a job whose lock another holds.
        let third = ended_job(&home, tmp.path(), "third", 2);
        let held = lock_job(&home, third.id, Duration::ZERO, &mut || {})
            .unwrap_or_else(|e| unreachable!("{e:#}"))
            .unwrap_or_else(|| unreachable!("free"));
        sweep_in(&home, true, &mut hears(&heard, &reach)).unwrap_or_else(|e| unreachable!("{e:#}"));
        let lines = heard.take();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].1.contains("(older) ended"), "{lines:?}");
        drop(held);
        sweep_in(&home, true, &mut hears(&heard, &reach)).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(
            heard
                .take()
                .iter()
                .any(|(_, t)| t.contains("(third) failed: exit 2"))
        );
    }

    #[test]
    fn a_job_s_own_sweep_without_its_record_or_its_lock_tells_nothing() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let job = ended_job(&home, tmp.path(), "ending", 0);
        let heard = Heard::default();
        let reach = std::cell::Cell::new(Reach::Told);
        let none = EndedWaits {
            record: Duration::ZERO,
            tell: Duration::ZERO,
            house: Duration::ZERO,
        };
        sweep_ended(
            &home,
            &tmp.path().join("other.exit"),
            none,
            true,
            &mut hears(&heard, &reach),
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        let held = lock_job(&home, job.id, Duration::ZERO, &mut || {})
            .unwrap_or_else(|e| unreachable!("{e:#}"))
            .unwrap_or_else(|| unreachable!("free"));
        let exit = job.exit_file.clone().unwrap_or_default();
        sweep_ended(&home, &exit, none, true, &mut hears(&heard, &reach))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(heard.borrow().is_empty(), "{heard:?}");
        drop(held);
        // Still due: the watcher's sweep tells it.
        assert!(load(&home, job.id).is_ok_and(|j| j.owner_told.is_none()));
    }

    #[test]
    fn a_job_s_lock_is_waited_for_until_released_and_not_past_its_bound() {
        let (_tmp, home) = home();
        let id = JobId(7);
        let held = lock_job(&home, id, Duration::ZERO, &mut || {})
            .unwrap_or_else(|e| unreachable!("{e:#}"))
            .unwrap_or_else(|| unreachable!("free"));
        let mut busy = 0;
        let skipped = lock_job(&home, id, Duration::ZERO, &mut || busy += 1)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(skipped.is_none());
        assert_eq!(busy, 1);

        let (blocked, seen) = std::sync::mpsc::channel();
        let waiter = {
            let home = home.clone();
            std::thread::spawn(move || {
                lock_job(&home, id, Duration::from_secs(5), &mut || {
                    let _ = blocked.send(());
                })
                .map(|l| l.is_some())
            })
        };
        // It found the lock held and waits; only then is it released.
        seen.recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|e| unreachable!("the waiter never found the lock held: {e}"));
        drop(held);
        let got = waiter
            .join()
            .unwrap_or_else(|_| unreachable!("the waiter panicked"))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(got, "the waiter gave up");
    }

    #[test]
    fn a_house_without_jobs_is_empty_and_a_broken_jobs_path_is_an_error() {
        let (tmp, home) = home();
        let heard = Heard::default();
        let reach = std::cell::Cell::new(Reach::Told);
        sweep_in(&home, true, &mut hears(&heard, &reach)).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(heard.borrow().is_empty());
        assert!(!dir(&home).exists(), "a sweep made the jobs folder");

        kitchn_core::private::create_dir_all(home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir(&home), "not a folder").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(sweep_in(&home, true, &mut hears(&heard, &reach)).is_err());
        let none = EndedWaits {
            record: Duration::ZERO,
            tell: Duration::ZERO,
            house: Duration::ZERO,
        };
        assert!(
            sweep_ended(
                &home,
                &tmp.path().join("x.exit"),
                none,
                true,
                &mut hears(&heard, &reach)
            )
            .is_err()
        );
    }

    #[test]
    fn a_forgotten_job_s_number_is_never_given_again() {
        let (tmp, home) = home();
        let log = tmp.path().join("w.log");
        let first = record(&home, "t1", &log, 1);
        let second = record(&home, "t1", &log, 2);
        assert_eq!((first.id, second.id), (JobId(1), JobId(2)));
        forget_in(&home, second.id).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(record(&home, "t1", &log, 3).id, JobId(3));
        // A mark that is not a number is an error, not a fresh start.
        fs::write(dir(&home).join(LAST_ID), "x").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(record_new(&home, first.clone()).is_err());
    }

    #[test]
    fn a_told_mark_never_lands_on_another_job_under_the_same_number() {
        let (tmp, home) = home();
        let log = tmp.path().join("w.log");
        let job = record(&home, "t1", &log, 1);
        let mut told = job.clone();
        told.owner_told = Some("2026-12-24T00:00:00Z".into());
        // Its record now holds another job.
        let mut other = job.clone();
        other.started = 2;
        save(&home, &other).unwrap_or_else(|e| unreachable!("{e:#}"));
        note_told(&home, &told).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(load(&home, job.id).is_ok_and(|j| j.owner_told.is_none()));
        // The same job is marked.
        save(&home, &job).unwrap_or_else(|e| unreachable!("{e:#}"));
        note_told(&home, &told).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(load(&home, job.id).is_ok_and(|j| j.owner_told == told.owner_told));
    }

    #[test]
    fn a_job_s_own_line_waits_for_a_busy_house_only_so_long() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "t1", "role": "cook", "repo": "acme/shop", "root": "/src/shop",
            "agent": "claude", "block": "block:1",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let rex_dir = tmp.path().join("rex");
        fs::create_dir_all(&rex_dir).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(&rex_dir, "  *) exit 0 ;;");
        // Another thread holds the house (the lock is per process, so
        // this thread's own hold would be refused instead).
        let (held, release) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
        let holder = {
            let home = home.clone();
            let (held_tx, release_rx) = (held.0, release.1);
            std::thread::spawn(move || {
                let lock = home.lock();
                let _ = held_tx.send(lock.is_ok());
                let _ = release_rx.recv_timeout(Duration::from_secs(30));
                drop(lock);
            })
        };
        assert_eq!(held.1.recv_timeout(Duration::from_secs(5)).ok(), Some(true));
        let line = "kitchn job: your job 1 (prices) ended: exit 0; last line: ok";
        let typed = type_into_task(
            &home,
            &rex,
            &id("t1"),
            line,
            HouseWait::Within(Duration::ZERO),
        );
        assert_eq!(typed.ok(), Some(Reach::Later));
        assert!(!crate::test_rex::calls(&rex_dir).contains("send "));
        let _ = release.0.send(());
        holder
            .join()
            .unwrap_or_else(|_| unreachable!("the holder panicked"));
        // So does another line on its way to the task, with the house free.
        let lines = LineLock::take(&home, &id("t1")).unwrap_or_else(|e| unreachable!("{e:#}"));
        let typed = type_into_task(
            &home,
            &rex,
            &id("t1"),
            line,
            HouseWait::Within(Duration::from_millis(100)),
        );
        assert_eq!(typed.ok(), Some(Reach::Later));
        assert!(!crate::test_rex::calls(&rex_dir).contains("send "));
        drop(lines);
        let typed = type_into_task(
            &home,
            &rex,
            &id("t1"),
            line,
            HouseWait::Within(Duration::from_secs(5)),
        );
        assert_eq!(typed.ok(), Some(Reach::Told));
    }

    #[test]
    fn a_job_the_sous_chef_started_is_told_to_it_once() {
        let (tmp, home) = home();
        let log = tmp.path().join("w.log");
        fs::write(&log, "ERROR: quota\n").unwrap_or_else(|e| unreachable!("{e}"));
        let mut job = watched(&home, &log, 1, patterns(None, Some("^ERROR"), None));
        job.owner = id("shop-sous");
        let r = row(&home, &job, state(&job).ok(), 100, None);
        for check in [false, true] {
            let due = notes(&job, &r, check, true);
            assert_eq!(due.len(), 1, "{due:?}");
            assert!(due.first().is_some_and(|n| n.to == Hearer::Owner
                && n.text.contains("of shop-sous failed: its fail line")
                && n.told.owner_told.is_some()
                && n.told.sous_told.is_some()));
        }
    }

    #[test]
    fn a_record_from_before_ends_were_told_tells_none() {
        let (tmp, home) = home();
        let log = tmp.path().join("w.log");
        let job = record(&home, "t1", &log, 1);
        let mut value = serde_json::to_value(&job).unwrap_or_else(|e| unreachable!("{e}"));
        if let Some(o) = value.as_object_mut() {
            o.remove("ownerTold");
            o.remove("sousTold");
        }
        let old: Job = serde_json::from_value(value).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(old.owner_told.is_some() && old.sous_told.is_some());
        let r = row(
            &home,
            &old,
            Some(JobState::Failed(FailedBy::Exit(1))),
            100,
            None,
        );
        assert!(notes(&old, &r, true, false).is_empty());
        // A new record keeps its marks unset, written out.
        let text = serde_json::to_string(&job).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(text.contains("\"ownerTold\":null") && text.contains("\"sousTold\":null"));
    }

    #[test]
    fn checks_are_told_by_name_command_or_check_command() {
        let (tmp, home) = home();
        let mut job = record(&home, "t1", &tmp.path().join("w.log"), 1);
        assert!(!is_check(&job, None));
        assert!(
            !is_check(&job, Some("  ")),
            "an empty checkCommand matches nothing"
        );
        assert!(is_check(&job, Some("post.py")));
        job.name = "Typecheck".into();
        assert!(is_check(&job, None));
        job.name = "poster".into();
        job.command = words(&["cargo", "clippy-check"]);
        assert!(is_check(&job, None));
        // A project's own checkCommand, else the global one.
        let config: Config = serde_json::from_str(
            r#"{"checkCommand":"make test","projects":{"shop":{"checkCommand":"npm test"}}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            check_command(Some(&config), "shop").as_deref(),
            Some("npm test")
        );
        assert_eq!(
            check_command(Some(&config), "blog").as_deref(),
            Some("make test")
        );
        assert_eq!(check_command(None, "shop"), None);
    }

    #[test]
    fn an_end_is_typed_into_its_task_s_open_tab() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "t1", "role": "cook", "repo": "acme/shop", "root": "/src/shop",
            "agent": "claude", "block": "block:1",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let open_dir = tmp.path().join("open");
        fs::create_dir_all(&open_dir).unwrap_or_else(|e| unreachable!("{e}"));
        let open = crate::test_rex::script(&open_dir, "  *) exit 0 ;;");
        let line = "kitchn job: your job 21 (just check) ended: exit 0; last line: ok";
        let typed = type_into_task(&home, &open, &id("t1"), line, HouseWait::Block);
        assert_eq!(typed.ok(), Some(Reach::Told));
        assert!(
            crate::test_rex::calls(&open_dir)
                .contains(&format!("send -s block:1 -b block:1 {line}"))
        );
        assert!(
            home.load(&id("t1"))
                .is_ok_and(|m| m.extra.contains_key(kitchn_core::ORDER_AT))
        );
        let closed_dir = tmp.path().join("closed");
        fs::create_dir_all(&closed_dir).unwrap_or_else(|e| unreachable!("{e}"));
        let closed = crate::test_rex::script(&closed_dir, "  'block inspect'*|*process) exit 3 ;;");
        assert_eq!(
            type_into_task(&home, &closed, &id("t1"), line, HouseWait::Block).ok(),
            Some(Reach::Later)
        );
        assert!(!crate::test_rex::calls(&closed_dir).contains("send "));
        assert_eq!(
            type_into_task(&home, &open, &id("t9"), line, HouseWait::Block).ok(),
            Some(Reach::Nobody)
        );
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
        wait_state(&done, JobState::Ended(EndedBy::Exit));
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
                (done.id, Some(JobState::Ended(EndedBy::Exit))),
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
            JobRun {
                log: Path::new("p.log"),
                cwd: tmp.path(),
                command: &words(&["sleep", "30"]),
            },
            Watch::default(),
            None,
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
        // A pane is kept only by the jobs its task owns.
        assert_eq!(keeps_own(&home, &elsewhere), None);
        assert_eq!(
            keeps_own(&home, &owner).as_deref(),
            Some("its job 1 (poster) runs")
        );
        drop(reaper);
        assert_eq!(wait_state(&job, JobState::Gone), JobState::Gone);
        assert_eq!(keeps(&home, &owner), None, "a job that ended keeps nothing");
        // A record that cannot be read may be a running job.
        fs::write(record_path(&home, JobId(9)), "{").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(keeps(&home, &owner).is_some_and(|w| w.contains("could not be read")));
    }

    #[test]
    fn a_job_is_pending_while_it_runs_and_until_its_task_hears_its_end() {
        let (tmp, home) = home();
        let of = |task: &str, tab_open| pending(&home, &id(task), tab_open);
        assert_eq!(of("t1", true), None, "no job at all");
        let log = tmp.path().join("p.log");
        // This test's own process: it runs.
        let started = seen(std::process::id())
            .ok()
            .flatten()
            .map_or_else(|| unreachable!("ps lists this process"), |s| s.start);
        let mut job = record(&home, "t1", &log, started);
        job.pid = std::process::id();
        save(&home, &job).unwrap_or_else(|e| unreachable!("{e:#}"));
        let held = Some(Pending::Job {
            id: job.id,
            name: job.name.clone(),
        });
        assert_eq!(of("t1", true), held);
        assert_eq!(of("t1", false), held, "it runs, its tab closed or not");
        assert_eq!(of("t2", true), None, "another task's");

        // Gone without an end line: until it is told, stopped, or the tab
        // is closed.
        job.started = 1;
        job.owner_told = None;
        save(&home, &job).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(state(&job).ok(), Some(JobState::Gone));
        assert_eq!(of("t1", true), held);
        assert_eq!(of("t1", false), None);
        let mut told = job.clone();
        told.owner_told = Some(utc_from_unix(5));
        save(&home, &told).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(of("t1", true), None);
        job.stopped_at = Some(utc_from_unix(5));
        save(&home, &job).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(of("t1", true), None);

        // A record that cannot be read may be a running job.
        fs::write(record_path(&home, JobId(9)), "{").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(of("t1", true), Some(Pending::Unread { .. })));
    }

    #[test]
    fn a_failed_or_quiet_job_is_told_once() {
        let (tmp, home) = home();
        task(&home, "t1", &tmp.path().join("wt"));
        let (failed, mut c1) = start(&home, tmp.path(), &["sh", "-c", "echo bad gateway; exit 2"]);
        reap(&mut c1);
        wait_state(&failed, JobState::Failed(FailedBy::Exit(2)));
        let (quiet, c2) = start(&home, tmp.path(), &["sleep", "30"]);
        let _reaper = Reaper(quiet.pid, c2);
        let (ended, mut c3) = start(&home, tmp.path(), &["true"]);
        reap(&mut c3);
        wait_state(&ended, JobState::Ended(EndedBy::Exit));
        set_age(&quiet.log, 3 * 3600);
        let heard = Heard::default();
        let reach = std::cell::Cell::new(Reach::Told);
        sweep_in(&home, false, &mut hears(&heard, &reach))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(heard.borrow().is_empty(), "a preview tells nothing");
        sweep_in(&home, true, &mut hears(&heard, &reach)).unwrap_or_else(|e| unreachable!("{e:#}"));
        sweep_in(&home, true, &mut hears(&heard, &reach)).unwrap_or_else(|e| unreachable!("{e:#}"));
        let sous: Vec<String> = heard
            .borrow()
            .iter()
            .filter(|(w, _)| w == "sous /src/shop")
            .map(|(_, t)| t.clone())
            .collect();
        assert_eq!(sous.len(), 2, "{sous:?}");
        assert!(
            sous.iter()
                .all(|t| t.contains("job") && t.contains("of t1"))
        );
        assert!(
            sous.iter()
                .any(|t| t.contains("failed: exit 2") && t.contains("bad gateway"))
        );
        assert!(
            sous.iter()
                .any(|t| t.contains("written nothing to its log for 180m"))
        );
        // Its task hears how each of its ended jobs ended.
        let task: Vec<String> = heard
            .borrow()
            .iter()
            .filter(|(w, _)| w == "task t1")
            .map(|(_, t)| t.clone())
            .collect();
        assert_eq!(task.len(), 2, "{task:?}");
        assert!(
            task.iter()
                .any(|t| t.contains(&format!("your job {} (sh) failed: exit 2", failed.id)))
        );
        assert!(
            task.iter()
                .any(|t| t.contains(&format!("your job {} (true) ended: exit 0", ended.id)))
        );
        // Its log changes, then goes quiet again: told again.
        fs::write(&quiet.log, "alive\n").unwrap_or_else(|e| unreachable!("{e}"));
        set_age(&quiet.log, 2 * 3600);
        sweep_in(&home, true, &mut hears(&heard, &reach)).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(heard.borrow().len(), 5);
    }

    #[test]
    fn a_line_not_told_stays_due() {
        let (tmp, home) = home();
        let (failed, mut c1) = start(&home, tmp.path(), &["false"]);
        reap(&mut c1);
        wait_state(&failed, JobState::Failed(FailedBy::Exit(1)));
        let mut fail = |_: To<'_>, _: &str| -> Result<Reach> { bail!("rex is down") };
        sweep_in(&home, true, &mut fail).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(
            load(&home, failed.id).is_ok_and(|j| j.owner_told.is_none() && j.sous_told.is_none())
        );
        let mut n = 0;
        let mut count = |_: To<'_>, _: &str| {
            n += 1;
            Ok(Reach::Told)
        };
        sweep_in(&home, true, &mut count).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(n, 2, "its task and its sous-chef");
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
