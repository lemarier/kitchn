//! What state a worker is in, from its files and its Rex pane.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::home::Home;
use crate::report::{Report, ReportOutcome};
use crate::rex::{AgentProcess, Rex};
use crate::task::{Agent, BlockId, Role, TaskMeta};

/// A cook's report inside its worktree, which Git ignores.
pub const COOK_REPORT: &str = ".kr-report.md";
/// A planner's folder inside its worktree.
pub const PLAN_DIR: &str = ".kr-plan";

/// A worker's state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    /// Still running, or idle without a final result.
    Working,
    /// Finished with a result.
    Done,
    /// Ended without a result, or its pane is gone.
    Failed,
    /// Waiting on someone: `permission`, `trust`, `owner`, …
    Blocked(String),
    /// Saved, but its pane is not open yet: a launch in progress, or one that
    /// stopped before the pane opened (`kitchn done` settles that).
    Starting,
}

impl TaskState {
    /// Settled: done or failed.
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        matches!(self, Self::Done | Self::Failed)
    }

    /// At work: working, or starting.
    #[must_use]
    pub const fn is_live(&self) -> bool {
        match self {
            Self::Working | Self::Starting => true,
            Self::Done | Self::Failed | Self::Blocked(_) => false,
        }
    }
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Working => f.pad("working"),
            Self::Done => f.pad("done"),
            Self::Failed => f.pad("failed"),
            Self::Blocked(kind) => f.pad(&format!("blocked:{kind}")),
            Self::Starting => f.pad("starting"),
        }
    }
}

/// The blocked kind of a worker whose program Rex cannot report: it is
/// neither known to work nor known to have ended, so someone looks.
pub const UNKNOWN: &str = "unknown";

/// The blocked kind of a Claude worker whose turn a lost API connection
/// cut, its prompt empty: one `continue` resumes it.
pub const INTERRUPTED: &str = "interrupted";

/// How long a worker given new work counts as working again, whatever its
/// pane says, unless it writes its final result after the new work came.
pub const RESUME_GRACE_SECS: u64 = 600;

/// The record's stamp for a closed worker reopened (`kitchn reopen`).
pub const RESUMED_AT: &str = "resumed_at";
/// The record's stamp for an order typed into a worker (`kitchn tell`).
pub const ORDER_AT: &str = "order_at";

/// When the worker last got new work, reopened or told, in seconds since
/// 1970.
#[must_use]
pub fn new_work_at(meta: &TaskMeta) -> Option<u64> {
    [RESUMED_AT, ORDER_AT]
        .iter()
        .filter_map(|k| meta.extra_str(k))
        .filter_map(|at| crate::time::unix_from_utc(&at))
        .max()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// When the worker last got new work, in nanoseconds since 1970.
fn new_work_at_nanos(meta: &TaskMeta) -> Option<u128> {
    [RESUMED_AT, ORDER_AT]
        .iter()
        .filter_map(|k| meta.extra_str(k))
        .filter_map(|at| crate::time::unix_nanos_from_utc(&at))
        .max()
}

/// When a file was last written, in nanoseconds since 1970.
#[must_use]
pub fn modified_nanos(path: &Path) -> Option<u128> {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

/// When a file was last written, in seconds since 1970.
#[must_use]
pub fn modified_secs(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// Whether the worker got new work less than [`RESUME_GRACE_SECS`] before
/// `now` and has not written `result` since: its result answers the old
/// work, not the new.
fn resumed(meta: &TaskMeta, result: &Path, now: u64) -> bool {
    // To the nanosecond: a report written in the second an order landed,
    // before it, answers the old work.
    new_work_at(meta).is_some_and(|at| now.saturating_sub(at) < RESUME_GRACE_SECS)
        && new_work_at_nanos(meta)
            .is_some_and(|at| modified_nanos(result).is_none_or(|written| written < at))
}

/// The task's result file.
#[must_use]
pub fn output_path(home: &Home, meta: &TaskMeta) -> PathBuf {
    home.task_dir(&meta.id).join(meta.role.output_file())
}

fn non_empty(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// Cook `meta`'s report where it is now: in its worktree, else collected in
/// its task folder.
///
/// # Errors
/// When it is there and cannot be read.
pub fn cook_report(home: &Home, meta: &TaskMeta) -> Result<Option<Report>> {
    Report::read(&in_place(meta, COOK_REPORT, output_path(home, meta)))
}

/// Whether the cook's report at `path` is a draft, written for its own
/// inspection, not as the end of its work.
fn is_draft(path: &Path) -> Result<bool> {
    Ok(Report::read(path)?.and_then(|r| r.outcome()) == Some(ReportOutcome::Draft))
}

/// A link in a worker's folder: refused, so collecting never copies files
/// from outside it.
fn link_refused(path: &Path) -> Error {
    Error::Read {
        path: path.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "is a link; a worker's files are never collected through links",
        ),
    }
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    if fs::symlink_metadata(from).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(link_refused(from));
    }
    crate::private::create_dir_all(to).map_err(|source| Error::Write {
        path: to.to_path_buf(),
        source,
    })?;
    let entries = fs::read_dir(from).map_err(|source| Error::Read {
        path: from.to_path_buf(),
        source,
    })?;
    for entry in entries.filter_map(std::result::Result::ok) {
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(|source| Error::Read {
            path: src.clone(),
            source,
        })?;
        if kind.is_symlink() {
            return Err(link_refused(&src));
        }
        // A link left in the copy (an older collector kept them) would send
        // this copy outside the task folder.
        if fs::symlink_metadata(&dst).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(link_refused(&dst));
        }
        if kind.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            crate::private::copy(&src, &dst)
                .map_err(|source| Error::Write { path: dst, source })?;
        }
    }
    Ok(())
}

/// Copies what an interactive worker wrote in its worktree into its task
/// folder, and records a Codex task that ran with Claude (`agent.used`).
/// Returns the record as it is now.
///
/// # Errors
/// When a file cannot be copied or the record cannot be saved.
pub fn collect(home: &Home, meta: &TaskMeta) -> Result<TaskMeta> {
    stage(home, meta)?.install(home, meta)
}

/// What [`collect`] would copy, already copied into a private folder of the
/// task's folder: [`Staged::install`] moves it into place with renames, so
/// the slow copy can happen before a final check. Dropped uninstalled, the
/// copy is removed.
#[derive(Debug)]
#[must_use = "a staged copy does nothing until installed"]
pub struct Staged {
    /// The private folder.
    dir: PathBuf,
}

/// Copies what [`collect`] would collect into a [`Staged`] folder.
///
/// # Errors
/// When a file cannot be copied.
pub fn stage(home: &Home, meta: &TaskMeta) -> Result<Staged> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let staged = Staged {
        dir: home
            .task_dir(&meta.id)
            .join(format!(".collect-{}-{nanos}", std::process::id())),
    };
    crate::private::create_dir_all(&staged.dir).map_err(|source| Error::Write {
        path: staged.dir.clone(),
        source,
    })?;
    if let Some(wt) = &meta.worktree {
        match meta.role {
            Role::Cook => {
                let report = wt.join(COOK_REPORT);
                if non_empty(&report) {
                    let dst = staged.dir.join(STAGED_REPORT);
                    crate::private::copy(&report, &dst)
                        .map_err(|source| Error::Write { path: dst, source })?;
                }
            }
            Role::Gardener => {
                let plan = wt.join(PLAN_DIR);
                if plan.is_dir() {
                    copy_dir(&plan, &staged.dir.join(STAGED_PLAN))?;
                }
            }
            Role::Expediter | Role::Commis | Role::Inspector | Role::Drafter => {}
        }
    }
    Ok(staged)
}

/// A cook's report in a [`Staged`] folder.
const STAGED_REPORT: &str = "report.md";

/// A plan in a [`Staged`] folder.
const STAGED_PLAN: &str = "plan";

/// Whether `a` and `b` hold the same files with the same bytes. What cannot
/// be read, and a link, is not the same.
fn same_files(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::symlink_metadata(a), fs::symlink_metadata(b)) else {
        return false;
    };
    if ma.is_file() && mb.is_file() {
        return ma.len() == mb.len()
            && matches!((fs::read(a), fs::read(b)), (Ok(x), Ok(y)) if x == y);
    }
    if !ma.is_dir() || !mb.is_dir() {
        return false;
    }
    let names = |dir: &Path| {
        fs::read_dir(dir)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<std::collections::BTreeSet<_>>>()
    };
    matches!((names(a), names(b)), (Ok(x), Ok(y))
        if x == y && x.iter().all(|n| same_files(&a.join(n), &b.join(n))))
}

impl Staged {
    /// Whether `meta`'s worker still has the files that were copied: false
    /// when it wrote, added or removed one since, or one cannot be read.
    #[must_use]
    pub fn is_current(&self, meta: &TaskMeta) -> bool {
        let Some(wt) = &meta.worktree else {
            return true;
        };
        let (now, there, copy) = match meta.role {
            Role::Cook => {
                let report = wt.join(COOK_REPORT);
                let there = non_empty(&report);
                (report, there, self.dir.join(STAGED_REPORT))
            }
            Role::Gardener => {
                let plan = wt.join(PLAN_DIR);
                let there = plan.is_dir();
                (plan, there, self.dir.join(STAGED_PLAN))
            }
            Role::Expediter | Role::Commis | Role::Inspector | Role::Drafter => return true,
        };
        if there {
            same_files(&now, &copy)
        } else {
            matches!(copy.try_exists(), Ok(false))
        }
    }

    /// Moves the staged files into the task's folder (replacing files of the
    /// same name, keeping others) and records a Codex task that ran with
    /// Claude. Returns the record as it is now.
    ///
    /// # Errors
    /// When a file cannot be moved or the record cannot be saved.
    pub fn install(self, home: &Home, meta: &TaskMeta) -> Result<TaskMeta> {
        let dir = home.task_dir(&meta.id);
        move_into(&self.dir, &dir)?;
        if let Ok(used) = fs::read_to_string(dir.join("agent.used"))
            && let Ok(agent) = used.parse::<Agent>()
            && agent != meta.agent
        {
            let fallback = |m: &mut TaskMeta| {
                if m.agent != agent {
                    m.extra
                        .insert("fallback_from".into(), m.agent.as_str().into());
                    m.agent = agent;
                }
            };
            // Only the agent fields, over the record as it is now. A step
            // that holds the house lock (dishwash, tidy's close) gets them
            // unsaved; the next collect outside it saves them.
            return match home.update(&meta.id, fallback) {
                Ok((saved, ())) => Ok(saved),
                Err(Error::LockHeld { .. }) => {
                    let mut seen = meta.clone();
                    fallback(&mut seen);
                    Ok(seen)
                }
                Err(e) => Err(e),
            };
        }
        Ok(meta.clone())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        // Empty once installed; a leftover copy is only a cache.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A link where collected files land: refused, so collecting never writes
/// outside the task folder.
fn link_in_the_way(path: &Path) -> Error {
    Error::Write {
        path: path.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "is a link; collected files are never written through links",
        ),
    }
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Renames every file under `from` to the same place under `to`, refusing
/// a link at `to` or anywhere a file would land.
fn move_into(from: &Path, to: &Path) -> Result<()> {
    if is_link(to) {
        return Err(link_in_the_way(to));
    }
    let entries = fs::read_dir(from).map_err(|source| Error::Read {
        path: from.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| Error::Read {
            path: from.to_path_buf(),
            source,
        })?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if is_link(&dst) {
            return Err(link_in_the_way(&dst));
        }
        if src.is_dir() {
            crate::private::create_dir_all(&dst).map_err(|source| Error::Write {
                path: dst.clone(),
                source,
            })?;
            move_into(&src, &dst)?;
        } else {
            fs::rename(&src, &dst).map_err(|source| Error::Write { path: dst, source })?;
        }
    }
    Ok(())
}

/// The worker's state, after collecting its files.
///
/// # Errors
/// When its files cannot be collected or Rex answers something unexpected.
pub fn state_of(home: &Home, meta: &TaskMeta, rex: &impl Rex) -> Result<TaskState> {
    observe(home, &collect(home, meta)?, rex)
}

/// The file [`collect`] would leave in the task folder, read where it is
/// now: a cook's report in its worktree when non-empty (collect copies only
/// then); a planner's file in its worktree's plan folder whenever it exists
/// there, even empty (collect copies the whole folder).
fn in_place(meta: &TaskMeta, file: &str, collected: PathBuf) -> PathBuf {
    let Some(wt) = meta.worktree.as_ref() else {
        return collected;
    };
    match meta.role {
        Role::Cook => Some(wt.join(COOK_REPORT)).filter(|p| non_empty(p)),
        Role::Gardener => Some(wt.join(PLAN_DIR))
            .filter(|d| d.is_dir())
            .map(|d| d.join(file))
            .filter(|p| p.exists()),
        Role::Expediter | Role::Commis | Role::Inspector | Role::Drafter => None,
    }
    .unwrap_or(collected)
}

/// The record's mark (in [`TaskMeta::extra`]) for a cook paused for load
/// (`kitchn pause`); its state reads `blocked:paused` until it resumes.
pub const PAUSED: &str = "paused";

/// An open task paused for load reads `blocked:paused`: its pane was
/// closed on purpose and it waits to resume, never failed.
fn paused(meta: &TaskMeta) -> Option<Observation> {
    (meta.is_open() && meta.done.is_none() && meta.extra.contains_key(PAUSED)).then(|| {
        Observation {
            state: TaskState::Blocked(PAUSED.into()),
            cause: Cause::Paused,
            result: Mark::Missing,
        }
    })
}

/// What a state was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause {
    /// No pane yet: its launch is under way or gave up, or it was marked.
    NoPane,
    /// The headless runner's exit code.
    ExitCode(String),
    /// The headless runner has not exited; `open` when its pane is there.
    Runner {
        /// Its pane answers.
        open: bool,
    },
    /// Rex says the pane is gone.
    PaneGone,
    /// A folder-trust dialog on its screen.
    TrustDialog,
    /// Codex's agent command center on its screen, where no task runs.
    CommandCenter,
    /// The agent's Rex status (`none` when it reports none).
    RexStatus(String),
    /// The agent's program ended, with this exit code, in a pane kept open.
    AgentExited(i32),
    /// Only a login shell is in the pane: Rex restarted and did not bring
    /// the agent back.
    ShellOnly,
    /// Rex could not say whether the agent's program runs: why.
    ProcessUnknown(String),
    /// Claude's screen shows it at work (a spinner, a command running, or
    /// "esc to interrupt") though its status says otherwise.
    WorkingScreen,
    /// Claude's screen shows its turn cut by a lost API connection, its
    /// prompt empty.
    ConnectionLost,
    /// Paused for load (`kitchn pause`): its pane is closed on purpose.
    Paused,
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPane => f.write_str("no pane"),
            Self::ExitCode(code) => write!(f, "exit code {code}"),
            Self::Runner { open: true } => f.write_str("runner still running"),
            Self::Runner { open: false } => f.write_str("runner gone without an exit code"),
            Self::PaneGone => f.write_str("pane gone"),
            Self::TrustDialog => f.write_str("folder-trust dialog"),
            Self::CommandCenter => f.write_str("codex command center"),
            Self::RexStatus(state) => write!(f, "rex status {state}"),
            Self::AgentExited(code) => write!(f, "agent exited with code {code}"),
            Self::ShellOnly => f.write_str("only a shell is left in its pane"),
            Self::ProcessUnknown(why) => write!(f, "agent process unknown: {why}"),
            Self::WorkingScreen => f.write_str("its screen shows it working"),
            Self::ConnectionLost => f.write_str("API connection lost mid-turn"),
            Self::Paused => f.write_str("paused"),
        }
    }
}

/// The worker's result, as the state rules read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// No result yet.
    Missing,
    /// A cook's draft report.
    Draft,
    /// A final result.
    Final,
    /// Marked done by hand (`kitchn done`).
    MarkedDone,
    /// A final result from before the work it was given since.
    BeforeNewWork,
}

impl fmt::Display for Mark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "no result",
            Self::Draft => "draft report",
            Self::Final => "final result",
            Self::MarkedDone => "marked done",
            Self::BeforeNewWork => "result older than its new work",
        })
    }
}

/// A state and what it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    /// The state.
    pub state: TaskState,
    /// What decided it.
    pub cause: Cause,
    /// The result the rules found.
    pub result: Mark,
}

impl fmt::Display for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}, {}", self.cause, self.result)
    }
}

/// The worker's state, like [`state_of`], reading its files where they are:
/// it writes nothing.
///
/// # Errors
/// When Rex refuses or answers something unexpected.
pub fn observe(home: &Home, meta: &TaskMeta, rex: &impl Rex) -> Result<TaskState> {
    observe_why(home, meta, rex).map(|o| o.state)
}

/// [`state_of`] with what decided the state.
///
/// # Errors
/// As [`state_of`].
pub fn state_why(home: &Home, meta: &TaskMeta, rex: &impl Rex) -> Result<Observation> {
    observe_why(home, &collect(home, meta)?, rex)
}

/// The state of a task with no pane yet: starting while its launch may
/// still open one; failed once the launch gave up (marked, or the record
/// released).
fn without_pane(meta: &TaskMeta) -> Observation {
    let (state, result) = if meta.done.is_some() {
        (TaskState::Done, Mark::MarkedDone)
    } else if !meta.is_open() || meta.launch_failed() {
        (TaskState::Failed, Mark::Missing)
    } else if meta.awaiting_start() {
        // Made without a pane on purpose: it waits for the owner.
        (TaskState::Blocked(crate::START.into()), Mark::Missing)
    } else {
        (TaskState::Starting, Mark::Missing)
    };
    Observation {
        state,
        cause: Cause::NoPane,
        result,
    }
}

/// [`observe`] with what decided the state. A pause is recorded before its
/// pane closes, so a failure is checked against the record as it is now:
/// `meta` may have been loaded before the pause.
///
/// # Errors
/// When Rex refuses or answers something unexpected.
pub fn observe_why(home: &Home, meta: &TaskMeta, rex: &impl Rex) -> Result<Observation> {
    let seen = observe_loaded(home, meta, rex)?;
    if seen.state != TaskState::Failed {
        return Ok(seen);
    }
    // A record that cannot be read now shows no pause: the failure stands.
    let now = home.load(&meta.id).ok();
    Ok(now.as_ref().and_then(paused).unwrap_or(seen))
}

/// [`observe_why`] on `meta` as it was loaded.
fn observe_loaded(home: &Home, meta: &TaskMeta, rex: &impl Rex) -> Result<Observation> {
    let seen = |state, cause, result| Observation {
        state,
        cause,
        result,
    };
    let dir = home.task_dir(&meta.id);
    let collected = output_path(home, meta);
    let out = match meta.role {
        Role::Cook => in_place(meta, COOK_REPORT, collected),
        Role::Gardener => in_place(meta, "plan.md", collected),
        Role::Expediter | Role::Commis | Role::Inspector | Role::Drafter => collected,
    };
    if let Some(paused) = paused(meta) {
        return Ok(paused);
    }
    let Some(block) = &meta.block else {
        return Ok(without_pane(meta));
    };

    if meta.role.is_headless() {
        return observe_headless(&dir, &out, block, rex, meta.done.is_some());
    }

    // Marked done by hand (`kitchn done`): the sous-chef judged it finished,
    // but only while its pane is idle or gone: a worker told something new
    // is working again.
    // Interactive: settled when its final file exists and it stopped working.
    let final_file = if meta.role == Role::Gardener {
        in_place(meta, "outcome.md", dir.join("plan/outcome.md"))
    } else {
        out.clone()
    };
    // Reopened or told just now, it works on that, not on its old result.
    let result = if meta.done.is_some() {
        Mark::MarkedDone
    } else if !non_empty(&final_file) {
        Mark::Missing
    } else if meta.role == Role::Cook && is_draft(&final_file)? {
        Mark::Draft
    } else if resumed(meta, &final_file, unix_now()) {
        Mark::BeforeNewWork
    } else {
        Mark::Final
    };
    let finished = matches!(result, Mark::MarkedDone | Mark::Final);
    let Some(status) = rex.program_status(block)? else {
        let state = if finished {
            TaskState::Done
        } else {
            TaskState::Failed
        };
        return Ok(seen(state, Cause::PaneGone, result));
    };
    let (state, kind) = status
        .agent_record()
        .map_or(("none", None), |r| (r.state.as_str(), r.kind.clone()));
    // Its agent reports nothing: it may have ended, its pane kept open, or
    // Rex may have restored the pane as a shell. Asked before the screen is
    // read: a restored pane still shows what the agent last drew.
    let process = (!finished && state == "none").then(|| rex.agent_process(block));
    if process == Some(AgentProcess::Shell) {
        return Ok(seen(TaskState::Failed, Cause::ShellOnly, result));
    }
    // A folder-trust dialog reports no status, and Codex keeps its last
    // status on its command center: read the screen for them, unless the
    // task is finished (its result stands, whatever the pane shows).
    let codex_unsettled = meta.agent == Agent::Codex && !matches!(state, "blocked" | "error");
    if !finished && (status.records.is_empty() || codex_unsettled) {
        let screen = rex
            .screen_tail(block, screen_lines(meta.agent))?
            .unwrap_or_default();
        if let Some(kind) = stalled_screen(meta.agent, &screen) {
            let cause = if kind == "trust" {
                Cause::TrustDialog
            } else {
                Cause::CommandCenter
            };
            return Ok(seen(TaskState::Blocked(kind.into()), cause, result));
        }
    }
    // Claude's status can lag its screen: read it when it may.
    if !finished
        && let Some((state, cause)) = claude_screen_state(meta, rex, block, state, kind.as_deref())?
    {
        return Ok(seen(state, cause, result));
    }
    // Ended unfinished, it failed, whatever the exit code. When Rex cannot
    // say, the state is unknown: neither working nor ended.
    match process {
        None | Some(AgentProcess::Running | AgentProcess::Shell) => {}
        Some(AgentProcess::Exited(code)) => {
            return Ok(seen(TaskState::Failed, Cause::AgentExited(code), result));
        }
        Some(AgentProcess::Unknown(why)) => {
            return Ok(seen(
                TaskState::Blocked(UNKNOWN.into()),
                Cause::ProcessUnknown(why),
                result,
            ));
        }
    }
    let decided = match state {
        "blocked" => TaskState::Blocked(kind.unwrap_or_else(|| "unknown".into())),
        // An error after the mark never undoes it; an order clears the mark.
        "error" if meta.done.is_some() => TaskState::Done,
        "error" => TaskState::Failed,
        "idle" | "done" | "none" if finished => TaskState::Done,
        // An idle planner with a plan waits for the owner's decision.
        "idle" if meta.role == Role::Gardener && non_empty(&out) => {
            TaskState::Blocked("owner".into())
        }
        // A cook that asked the sous-chef (kitchn ask) waits for the answer.
        "idle" | "done" | "none" if meta.extra_str("question_at").is_some() => {
            TaskState::Blocked("question".into())
        }
        _ => TaskState::Working,
    };
    Ok(seen(decided, Cause::RexStatus(state.to_owned()), result))
}

/// A headless worker's state: its runner (kitchn headless) writes
/// `exit.code` in `dir` when the agent ends, and its result to `out`. One
/// that ended without writing it, or whose pane Rex restored as a shell,
/// is gone.
/// Marked done (`marked`), it works while its runner runs, then is done
/// however the runner ends: that end is its cause, beside the mark, never
/// over it.
fn observe_headless(
    dir: &Path,
    out: &Path,
    block: &BlockId,
    rex: &impl Rex,
    marked: bool,
) -> Result<Observation> {
    let result = if marked {
        Mark::MarkedDone
    } else if non_empty(out) {
        Mark::Final
    } else {
        Mark::Missing
    };
    let seen = |state, cause| Observation {
        state,
        cause,
        result,
    };
    if let Ok(code) = fs::read_to_string(dir.join("exit.code")) {
        let code = code.trim().to_owned();
        let state = if marked || (code == "0" && result == Mark::Final) {
            TaskState::Done
        } else {
            TaskState::Failed
        };
        return Ok(seen(state, Cause::ExitCode(code)));
    }
    let cause = if rex.program_status(block)?.is_none() {
        Cause::Runner { open: false }
    } else {
        match rex.agent_process(block) {
            AgentProcess::Shell => Cause::ShellOnly,
            AgentProcess::Exited(code) => Cause::AgentExited(code),
            AgentProcess::Running | AgentProcess::Unknown(_) => {
                return Ok(seen(TaskState::Working, Cause::Runner { open: true }));
            }
        }
    };
    // The runner may have written its exit code and ended since it was
    // looked for above.
    if dir.join("exit.code").exists() {
        return observe_headless(dir, out, block, rex, marked);
    }
    let state = if marked {
        TaskState::Done
    } else {
        TaskState::Failed
    };
    Ok(seen(state, cause))
}

/// How much of Claude's screen [`claude_screen`] reads: the prompt box,
/// the status lines under it and the spinner and tool lines above it.
const CLAUDE_BOTTOM_LINES: usize = 20;

/// The state Claude's screen shows when its status cannot be trusted: its
/// whole bottom block is read, not only its last lines, which hold
/// Claude's own status line.
/// Read only for a Claude worker whose status may lag (an error kept after
/// it went on, no status, a blocked report with no kind).
fn claude_screen_state(
    meta: &TaskMeta,
    rex: &impl Rex,
    block: &BlockId,
    status: &str,
    kind: Option<&str>,
) -> Result<Option<(TaskState, Cause)>> {
    let unsettled = matches!(status, "error" | "none") || (status == "blocked" && kind.is_none());
    if meta.agent != Agent::Claude || !unsettled {
        return Ok(None);
    }
    let screen = rex
        .screen_tail(block, CLAUDE_BOTTOM_LINES)?
        .unwrap_or_default();
    Ok(claude_screen(&screen).map(|says| match says {
        ClaudeScreen::Working => (TaskState::Working, Cause::WorkingScreen),
        ClaudeScreen::ConnectionLost => (
            TaskState::Blocked(INTERRUPTED.into()),
            Cause::ConnectionLost,
        ),
    }))
}

/// What the bottom block of Claude's screen says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeScreen {
    /// At work: a spinner line (`· Cogitating… (47s · ↓ 4.7k tokens)`), a
    /// command running (`⎿ Running 1 shell command…`), or "esc to
    /// interrupt" in its status line.
    Working,
    /// "API Error: Connection lost" (or a connection error) above an empty
    /// prompt.
    ConnectionLost,
}

/// What Claude's `screen` (its bottom block) shows, if it shows either.
/// Working wins: a spinner means the turn goes on whatever is above it.
fn claude_screen(screen: &str) -> Option<ClaudeScreen> {
    let lines: Vec<&str> = screen.lines().collect();
    let working = lines.iter().any(|l| {
        spinner_line(l)
            || l.trim_start_matches(['⎿', ' ']).starts_with("Running ")
            || l.contains("esc to interrupt")
    });
    if working {
        return Some(ClaudeScreen::Working);
    }
    let lost = lines.iter().any(|l| {
        l.contains("API Error") && (l.contains("Connection lost") || l.contains("Connection error"))
    });
    let empty_prompt = lines
        .iter()
        .any(|l| matches!(l.trim().trim_matches(['│', '|']).trim(), ">" | "❯"));
    (lost && empty_prompt).then_some(ClaudeScreen::ConnectionLost)
}

/// Whether `line` is Claude's spinner: a glyph, a capitalized word ending
/// in `…`, then its timer in parentheses, as `· Cogitating… (47s`.
fn spinner_line(line: &str) -> bool {
    let mut chars = line.trim().chars();
    let Some(glyph) = chars.next() else {
        return false;
    };
    if glyph.is_alphanumeric() {
        return false;
    }
    let Some((word, after)) = chars.as_str().trim_start().split_once('…') else {
        return false;
    };
    word.chars().next().is_some_and(char::is_uppercase)
        && word.chars().all(char::is_alphabetic)
        && after.trim_start().starts_with('(')
}

/// How much of an agent's screen [`stalled_screen`] reads: Claude's trust
/// dialog sits at the bottom; Codex's command center names itself on its
/// first row, above a list that may be empty, so its whole screen.
const fn screen_lines(agent: Agent) -> usize {
    match agent {
        Agent::Claude => 15,
        Agent::Codex => 200,
    }
}

/// The block an agent's screen shows that no status reports: `trust` for
/// its folder-trust prompt, `stalled` for Codex's agent command center,
/// where no task runs. Codex's screens are matched on whole lines of its
/// own interface, not on words a conversation could quote.
fn stalled_screen(agent: Agent, screen: &str) -> Option<&'static str> {
    let screen = screen.to_lowercase();
    match agent {
        Agent::Claude => {
            let has = |text| screen.contains(text);
            (has("do you trust")
                || has("one you trust")
                || has("yes, i trust this folder")
                || has("yes, i trust this repository"))
            .then_some("trust")
        }
        Agent::Codex => {
            let lines = || {
                screen
                    .lines()
                    .map(|l| l.trim_start_matches(['›', '>', ' ']))
            };
            // Its trust prompt also offers "Back to Agent Command Center".
            if lines().any(|l| l.starts_with("trust this folder?"))
                && lines().any(|l| l.starts_with("1. trust and continue"))
            {
                Some("trust")
            } else if command_center(&screen) {
                Some("stalled")
            } else {
                None
            }
        }
    }
}

/// Whether a (lowercased) Codex screen is its agent command center: its
/// header on the screen's first row and its key help on the last, where
/// the command center draws them, not anywhere in a conversation.
fn command_center(screen: &str) -> bool {
    let rows: Vec<&str> = screen.trim_end().lines().map(str::trim).collect();
    let header = rows
        .first()
        .is_some_and(|r| r.starts_with("agent command center") && r.contains("group:"));
    let footer = rows
        .last()
        .is_some_and(|r| r.starts_with("? help ·") && r.contains("enter open"));
    rows.len() > 1 && header && footer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_and_starting_are_live_the_rest_is_not() {
        assert!(TaskState::Working.is_live() && TaskState::Starting.is_live());
        for s in [
            TaskState::Done,
            TaskState::Failed,
            TaskState::Blocked("owner".into()),
        ] {
            assert!(!s.is_live(), "{s}");
        }
    }

    #[test]
    fn copy_dir_copies_files_and_folders_but_refuses_links() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (from, to) = (tmp.path().join("plan"), tmp.path().join("copy"));
        fs::create_dir_all(from.join("notes")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(from.join("plan.md"), "p").unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(from.join("notes/a.md"), "a").unwrap_or_else(|e| unreachable!("{e}"));
        copy_dir(&from, &to).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            fs::read_to_string(to.join("notes/a.md")).ok().as_deref(),
            Some("a")
        );

        let secret = tmp.path().join("secret.txt");
        fs::write(&secret, "s").unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(&secret, from.join("issues.json"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let to2 = tmp.path().join("copy2");
        assert!(copy_dir(&from, &to2).is_err());
        assert!(!to2.join("issues.json").exists());

        let linked_dir = tmp.path().join("linked");
        std::os::unix::fs::symlink(&from, &linked_dir).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(copy_dir(&linked_dir, &tmp.path().join("copy3")).is_err());
        assert!(copy_dir(&tmp.path().join("missing"), &tmp.path().join("copy4")).is_err());

        // A link already in the copy is refused, not written through.
        let (from5, to5) = (tmp.path().join("plan5"), tmp.path().join("copy5"));
        fs::create_dir_all(&from5).unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(&to5).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(from5.join("plan.md"), "new").unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(&secret, to5.join("plan.md"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(copy_dir(&from5, &to5).is_err());
        assert_eq!(fs::read_to_string(&secret).ok().as_deref(), Some("s"));
    }
    use crate::rex::{ProgramStatus, StatusRecord};
    use crate::task::{BlockId, TaskId};
    use std::collections::BTreeMap;

    struct FakeRex {
        status: Option<ProgramStatus>,
        screen: &'static str,
    }

    impl Rex for FakeRex {
        fn program_status(&self, _: &BlockId) -> Result<Option<ProgramStatus>> {
            Ok(self.status.clone())
        }
        /// As Rex's: trailing blank lines trimmed, then the last `lines`.
        fn screen_tail(&self, _: &BlockId, lines: usize) -> Result<Option<String>> {
            let all: Vec<&str> = self.screen.trim_end().lines().collect();
            let skip = all.len().saturating_sub(lines);
            Ok(Some(all.get(skip..).unwrap_or_default().join("\n")))
        }
    }

    fn agent(state: &str) -> FakeRex {
        FakeRex {
            status: Some(ProgramStatus {
                records: vec![StatusRecord {
                    id: None,
                    state: state.into(),
                    kind: Some("permission".into()),
                    msg: None,
                }],
            }),
            screen: "",
        }
    }

    fn cook(home: &Home, wt: &Path) -> TaskMeta {
        let m = TaskMeta {
            id: TaskId::new("r-i1").unwrap_or_else(|e| unreachable!("{e}")),
            role: Role::Cook,
            repo: "o/r".into(),
            root: "/r".into(),
            worktree: Some(wt.to_path_buf()),
            agent: Agent::Claude,
            window: None,
            block: Some(BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"))),
            issue: Some(1),
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: BTreeMap::new(),
        };
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        m
    }

    fn setup() -> (tempfile::TempDir, Home, PathBuf) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let wt = tmp.path().join("wt");
        fs::create_dir_all(&wt).unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, home, wt)
    }

    /// A kept-open pane whose agent reports nothing, its program as given.
    struct Ended(AgentProcess);

    impl Rex for Ended {
        fn program_status(&self, _: &BlockId) -> Result<Option<ProgramStatus>> {
            Ok(Some(ProgramStatus::default()))
        }
        fn screen_tail(&self, _: &BlockId, _: usize) -> Result<Option<String>> {
            Ok(Some(String::new()))
        }
        fn agent_process(&self, _: &BlockId) -> AgentProcess {
            self.0.clone()
        }
    }

    /// The screen seen live: Claude at work above its prompt box, its own
    /// status line last.
    const WORKING_SCREEN: &str = "⏺ Bash(just check)
  ⎿  Running…

· Cogitating… (47s · ↓ 4.7k tokens)
  ⎿  Running 1 shell command…

╭──────────────────────────────────────────╮
│ >                                        │
╰──────────────────────────────────────────╯
  ⏵⏵ auto mode on (shift+tab to cycle)";

    /// A turn cut by a lost connection, its prompt empty.
    const LOST_SCREEN: &str = "⏺ I'll run the checks now.
  ⎿  API Error: Connection lost. Please try again.

╭──────────────────────────────────────────╮
│ >                                        │
╰──────────────────────────────────────────╯
  ⏵⏵ auto mode on (shift+tab to cycle)";

    fn claude_says(state: &str, screen: &'static str) -> FakeRex {
        FakeRex {
            status: Some(ProgramStatus {
                records: vec![StatusRecord {
                    id: None,
                    state: state.into(),
                    kind: None,
                    msg: None,
                }],
            }),
            screen,
        }
    }

    #[test]
    fn claude_working_above_its_status_line_is_working() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        for state in ["error", "blocked", "none"] {
            let seen = observe_why(&home, &m, &claude_says(state, WORKING_SCREEN)).ok();
            assert_eq!(
                seen.map(|o| (o.state, o.cause)),
                Some((TaskState::Working, Cause::WorkingScreen)),
                "{state}"
            );
        }
        // Only the spinner, or only the status line's hint, is enough.
        assert_eq!(
            claude_screen("✻ Thinking… (3s · esc to interrupt)"),
            Some(ClaudeScreen::Working)
        );
        assert_eq!(
            claude_screen("│ > │\n  esc to interrupt"),
            Some(ClaudeScreen::Working)
        );
        // Words that only look like one are not a spinner.
        assert!(!spinner_line("Thinking… (a note)"));
        assert!(!spinner_line("· thinking… (lowercase)"));
        assert!(!spinner_line("· Cogitating… done"));
    }

    #[test]
    fn claude_cut_by_a_lost_connection_is_interrupted() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        let seen = observe_why(&home, &m, &claude_says("error", LOST_SCREEN)).ok();
        assert_eq!(
            seen.map(|o| (o.state, o.cause)),
            Some((
                TaskState::Blocked(INTERRUPTED.into()),
                Cause::ConnectionLost
            ))
        );
        // Something typed in the prompt: someone is at it, not interrupted.
        let typed = LOST_SCREEN.replace(
            "│ >                                        │",
            "│ > continue │",
        );
        assert_eq!(claude_screen(&typed), None);
        // A finished cook's result stands.
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &claude_says("none", LOST_SCREEN)).ok(),
            Some(TaskState::Done)
        );
    }

    #[test]
    fn an_agent_that_ended_without_its_result_failed() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        let read = |p: AgentProcess| observe_why(&home, &m, &Ended(p)).ok();
        let failed = read(AgentProcess::Exited(1));
        assert_eq!(
            failed.as_ref().map(|o| (&o.state, &o.cause)),
            Some((&TaskState::Failed, &Cause::AgentExited(1)))
        );
        // Ended cleanly but with no report: failed all the same.
        assert_eq!(
            read(AgentProcess::Exited(0)).map(|o| o.state),
            Some(TaskState::Failed)
        );
        // Still running: working.
        assert_eq!(
            read(AgentProcess::Running).map(|o| o.state),
            Some(TaskState::Working)
        );
        // A draft report is not its result.
        fs::write(wt.join(COOK_REPORT), "Outcome: draft\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            read(AgentProcess::Exited(0)).map(|o| o.state),
            Some(TaskState::Failed)
        );
        // Its final report stands, however it ended.
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            read(AgentProcess::Exited(1)).map(|o| o.state),
            Some(TaskState::Done)
        );
    }

    /// A pane Rex restored as a shell, the agent's last screen still in it.
    struct Restored;

    impl Rex for Restored {
        fn program_status(&self, _: &BlockId) -> Result<Option<ProgramStatus>> {
            Ok(Some(ProgramStatus::default()))
        }
        fn screen_tail(&self, _: &BlockId, _: usize) -> Result<Option<String>> {
            Ok(Some(WORKING_SCREEN.into()))
        }
        fn agent_process(&self, _: &BlockId) -> AgentProcess {
            AgentProcess::Shell
        }
    }

    #[test]
    fn an_agent_whose_pane_is_only_a_shell_failed_whatever_its_screen_shows() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        let read = |m: &TaskMeta| {
            observe_why(&home, m, &Restored)
                .ok()
                .map(|o| (o.state, o.cause))
        };
        assert_eq!(read(&m), Some((TaskState::Failed, Cause::ShellOnly)));
        // Nor does it wait for an answer that cannot reach it.
        m.extra.insert("question_at".into(), "t".into());
        assert_eq!(read(&m), Some((TaskState::Failed, Cause::ShellOnly)));
        // Its final report stands.
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read(&m).map(|(s, _)| s), Some(TaskState::Done));
    }

    #[test]
    fn a_paused_cook_whose_pane_is_only_a_shell_or_gone_is_paused() {
        let (_t, home, wt) = setup();
        // Loaded before the pause, and after it.
        let before = cook(&home, &wt);
        let mut after = before.clone();
        after.extra.insert(
            PAUSED.into(),
            serde_json::json!({"at": "2026-12-25T13:08:27Z", "why": "load"}),
        );
        home.save(&after).unwrap_or_else(|e| unreachable!("{e}"));
        let paused = Some(TaskState::Blocked("paused".into()));
        let gone = FakeRex {
            status: None,
            screen: "",
        };
        for m in [&before, &after] {
            assert_eq!(state_of(&home, m, &Restored).ok(), paused);
            assert_eq!(state_of(&home, m, &gone).ok(), paused);
        }
    }

    #[test]
    fn a_headless_runner_that_ended_without_an_exit_code_failed() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.role = Role::Inspector;
        let read = |p: AgentProcess| {
            observe_why(&home, &m, &Ended(p))
                .ok()
                .map(|o| (o.state, o.cause))
        };
        assert_eq!(
            read(AgentProcess::Exited(137)),
            Some((TaskState::Failed, Cause::AgentExited(137)))
        );
        // One that runs, or that Rex cannot report, has not ended.
        let open = Some((TaskState::Working, Cause::Runner { open: true }));
        assert_eq!(read(AgentProcess::Running), open);
        assert_eq!(read(AgentProcess::Unknown("x".into())), open);
    }

    /// A runner that writes its exit code and ends while it is looked at.
    struct EndsMeanwhile(std::path::PathBuf);

    impl Rex for EndsMeanwhile {
        fn program_status(&self, _: &BlockId) -> Result<Option<ProgramStatus>> {
            Ok(Some(ProgramStatus::default()))
        }
        fn screen_tail(&self, _: &BlockId, _: usize) -> Result<Option<String>> {
            Ok(None)
        }
        fn agent_process(&self, _: &BlockId) -> AgentProcess {
            fs::write(self.0.join("exit.code"), "0\n").unwrap_or_else(|e| unreachable!("{e}"));
            AgentProcess::Exited(0)
        }
    }

    #[test]
    fn a_headless_runner_that_ends_during_the_look_keeps_its_exit_code() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.role = Role::Inspector;
        let dir = home.task_dir(&m.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let seen = observe_why(&home, &m, &EndsMeanwhile(dir)).ok();
        assert_eq!(
            seen.map(|o| o.cause),
            Some(Cause::ExitCode("0".into())),
            "not an end without one"
        );
    }

    #[test]
    fn a_headless_run_whose_pane_is_only_a_shell_ended() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.role = Role::Inspector;
        let read = |m: &TaskMeta| {
            observe_why(&home, m, &Restored)
                .ok()
                .map(|o| (o.state, o.cause))
        };
        assert_eq!(read(&m), Some((TaskState::Failed, Cause::ShellOnly)));
        m.done = Some(crate::task::MarkedDone {
            at: "t".into(),
            why: "w".into(),
        });
        assert_eq!(read(&m), Some((TaskState::Done, Cause::ShellOnly)));
        // One that ended before the restart keeps how it ended.
        m.done = None;
        let dir = home.task_dir(&m.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("exit.code"), "1\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            read(&m),
            Some((TaskState::Failed, Cause::ExitCode("1".into())))
        );
    }

    #[test]
    fn a_process_rex_cannot_report_is_unknown_not_working_or_ended() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        let seen = observe_why(
            &home,
            &m,
            &Ended(AgentProcess::Unknown("exit Some(2): refused".into())),
        )
        .ok();
        assert_eq!(
            seen.as_ref().map(|o| (&o.state, &o.cause)),
            Some((
                &TaskState::Blocked(UNKNOWN.into()),
                &Cause::ProcessUnknown("exit Some(2): refused".into())
            ))
        );
        // A finished cook's result stands whatever Rex says.
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        let done = observe_why(&home, &m, &Ended(AgentProcess::Unknown("x".into())))
            .ok()
            .map(|o| o.state);
        assert_eq!(done, Some(TaskState::Done));
    }

    #[test]
    fn reading_the_state_writes_nothing() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        let dir = home.task_dir(&m.id);
        fs::write(dir.join("agent.used"), "codex").unwrap_or_else(|e| unreachable!("{e}"));
        let record = fs::read(dir.join("meta.json")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
        assert!(!dir.join("report.md").exists());
        assert_eq!(fs::read(dir.join("meta.json")).ok(), Some(record));
    }

    #[test]
    fn a_planners_outcome_in_its_worktree_settles_it_without_collecting() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.role = Role::Gardener;
        let plan = wt.join(PLAN_DIR);
        fs::create_dir_all(&plan).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        fs::write(plan.join("plan.md"), "plan").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Blocked("owner".into()))
        );
        fs::write(plan.join("outcome.md"), "declined").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
        assert!(!home.task_dir(&m.id).join("plan").exists());
    }

    #[test]
    fn a_draft_report_in_the_worktree_still_reads_as_working() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        fs::write(wt.join(COOK_REPORT), "Outcome: draft\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        // Without a pane yet, a task with no final result is starting.
        let mut gone = m.clone();
        gone.block = None;
        assert_eq!(
            observe(&home, &gone, &agent("idle")).ok(),
            Some(TaskState::Starting)
        );
    }

    #[test]
    fn cook_without_report_is_working_and_with_report_is_done() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        assert_eq!(
            state_of(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            state_of(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
        assert!(home.task_dir(&m.id).join("report.md").is_file());
    }

    #[test]
    fn draft_report_is_not_done() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        fs::write(wt.join(COOK_REPORT), "Outcome: draft\nHead: x\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            state_of(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        let gone = FakeRex {
            status: None,
            screen: "",
        };
        assert_eq!(state_of(&home, &m, &gone).ok(), Some(TaskState::Failed));
    }

    #[test]
    fn a_cooks_last_outcome_says_whether_it_is_still_a_draft() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        for (text, want) in [
            (
                "Outcome: draft\n\n## Final\nOutcome: done\n",
                TaskState::Done,
            ),
            (
                "Outcome: done\n\n## Round 2\nOutcome: draft\n",
                TaskState::Working,
            ),
            // Finished, though not ready for anything: `kitchn ready` says so.
            ("Outcome: blocked\n", TaskState::Done),
            ("Outcome: superseded\n", TaskState::Done),
            ("All built.\n", TaskState::Done),
        ] {
            fs::write(wt.join(COOK_REPORT), text).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(
                state_of(&home, &m, &agent("idle")).ok(),
                Some(want),
                "{text}"
            );
        }
    }

    #[test]
    fn idle_cook_with_a_question_is_blocked_until_it_reports() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.extra
            .insert("question_at".into(), "2026-12-17T00:00:00Z".into());
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            state_of(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Blocked("question".into()))
        );
        assert_eq!(
            state_of(&home, &m, &agent("working")).ok(),
            Some(TaskState::Working)
        );
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            state_of(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
    }

    #[test]
    fn blocked_and_error_states() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        assert_eq!(
            state_of(&home, &m, &agent("blocked")).ok(),
            Some(TaskState::Blocked("permission".into()))
        );
        assert_eq!(
            state_of(&home, &m, &agent("error")).ok(),
            Some(TaskState::Failed)
        );
        let trust = FakeRex {
            status: Some(ProgramStatus::default()),
            screen: "Do you trust the files in this folder?",
        };
        assert_eq!(
            state_of(&home, &m, &trust).ok(),
            Some(TaskState::Blocked("trust".into()))
        );
    }

    const CODEX_TRUST: &str = include_str!("../tests/fixtures/screens/codex-trust.txt");
    const CODEX_COMMAND_CENTER: &str =
        include_str!("../tests/fixtures/screens/codex-command-center.txt");

    fn codex_cook(home: &Home, wt: &Path) -> TaskMeta {
        let mut m = cook(home, wt);
        m.agent = Agent::Codex;
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        m
    }

    #[test]
    fn codex_trust_and_command_center_screens_are_blocked() {
        let (_t, home, wt) = setup();
        let m = codex_cook(&home, &wt);
        // No status yet: the trust prompt, not "Back to Agent Command Center".
        let trust = FakeRex {
            status: Some(ProgramStatus::default()),
            screen: CODEX_TRUST,
        };
        assert_eq!(
            state_of(&home, &m, &trust).ok(),
            Some(TaskState::Blocked("trust".into()))
        );
        // A stale working status on the command center is still stalled.
        let mut center = agent("working");
        center.screen = CODEX_COMMAND_CENTER;
        assert_eq!(
            state_of(&home, &m, &center).ok(),
            Some(TaskState::Blocked("stalled".into()))
        );
    }

    #[test]
    fn claude_s_trust_prompts_block() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        for screen in [
            " Trust this folder?\n\n │ /src/shop\n\n ❯ No, exit\n   Yes, I trust this folder\n\n enter to confirm · esc to cancel",
            " Trust this repository?\n\n │ /src/shop\n │ Opened from /wt/shop-1\n\n ❯ No, exit\n   Yes, I trust this repository\n\n enter to confirm · esc to cancel",
        ] {
            let trust = FakeRex {
                status: Some(ProgramStatus::default()),
                screen,
            };
            assert_eq!(
                state_of(&home, &m, &trust).ok(),
                Some(TaskState::Blocked("trust".into())),
                "{screen}"
            );
        }
    }

    #[test]
    fn codex_screens_quoted_in_a_conversation_are_not_blocks() {
        let (_t, home, wt) = setup();
        let m = codex_cook(&home, &wt);
        let mut quoting = agent("working");
        quoting.screen = "• The cook stalled on Agent command center and on\n  \"Trust this folder?\", so do you trust it?";
        assert_eq!(state_of(&home, &m, &quoting).ok(), Some(TaskState::Working));
        // An agent's own block is kept, whatever its screen shows.
        let mut blocked = agent("blocked");
        blocked.screen = CODEX_COMMAND_CENTER;
        assert_eq!(
            state_of(&home, &m, &blocked).ok(),
            Some(TaskState::Blocked("permission".into()))
        );
    }

    #[test]
    fn codex_screens_on_a_claude_pane_and_a_finished_codex_cook() {
        let (_t, home, wt) = setup();
        // Claude's own pane never shows Codex's screens.
        let claude = cook(&home, &wt);
        let mut center = agent("working");
        center.screen = CODEX_COMMAND_CENTER;
        assert_eq!(
            state_of(&home, &claude, &center).ok(),
            Some(TaskState::Working)
        );
        // A Codex cook whose report is in stays done on its command center.
        let m = codex_cook(&home, &wt);
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        let mut idle = agent("idle");
        idle.screen = CODEX_COMMAND_CENTER;
        assert_eq!(state_of(&home, &m, &idle).ok(), Some(TaskState::Done));
        // Nor does a pane that reports no status turn it back to blocked.
        let silent = FakeRex {
            status: Some(ProgramStatus::default()),
            screen: CODEX_COMMAND_CENTER,
        };
        assert_eq!(state_of(&home, &m, &silent).ok(), Some(TaskState::Done));
    }

    #[test]
    fn the_command_center_is_matched_by_header_and_footer_in_place() {
        // The fixture's header line printed inside a working pane.
        let quoted =
            format!("• Here is the fixture:\n{CODEX_COMMAND_CENTER}\n• Next I run the tests.\n› ");
        assert_eq!(stalled_screen(Agent::Codex, &quoted), None);
        // Header on top without the footer, or the footer alone: not it.
        let header = CODEX_COMMAND_CENTER.lines().next().unwrap_or_default();
        assert_eq!(
            stalled_screen(Agent::Codex, &format!("{header}\nworking…\n")),
            None
        );
        let footer = CODEX_COMMAND_CENTER.lines().last().unwrap_or_default();
        assert_eq!(
            stalled_screen(Agent::Codex, &format!("output\n{footer}\n")),
            None
        );
        assert_eq!(stalled_screen(Agent::Codex, ""), None);
    }

    #[test]
    fn the_command_center_header_is_found_above_an_empty_list() {
        // The fixture keeps the pane's 24 rows: its header is on row 1, far
        // above the bottom 15 a trust dialog needs.
        assert_eq!(CODEX_COMMAND_CENTER.lines().count(), 24);
        assert!(screen_lines(Agent::Codex) >= 24);
        assert_eq!(
            stalled_screen(Agent::Codex, CODEX_COMMAND_CENTER),
            Some("stalled")
        );
        let bottom: Vec<&str> = CODEX_COMMAND_CENTER.lines().skip(9).collect();
        assert_eq!(stalled_screen(Agent::Codex, &bottom.join("\n")), None);
    }

    #[test]
    fn headless_reads_exit_code() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.role = Role::Inspector;
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&m.id);
        assert_eq!(
            state_of(&home, &m, &agent("working")).ok(),
            Some(TaskState::Working)
        );
        fs::write(dir.join("exit.code"), "0\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            state_of(&home, &m, &agent("working")).ok(),
            Some(TaskState::Failed),
            "no output yet"
        );
        fs::write(dir.join("inspection.md"), "Verdict: sound\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            state_of(&home, &m, &agent("working")).ok(),
            Some(TaskState::Done)
        );
    }

    #[test]
    fn a_headless_task_marked_done_ends_done_however_its_runner_ends() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.role = Role::Inspector;
        m.done = Some(crate::task::MarkedDone {
            at: "2026-12-24T13:22:20Z".into(),
            why: "stopped by hand".into(),
        });
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&m.id);
        let gone = FakeRex {
            status: None,
            screen: "",
        };
        // Its runner gone without an exit code: still done, the runner's
        // end recorded beside the mark.
        let seen = state_why(&home, &m, &gone).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(seen.state, TaskState::Done);
        assert_eq!(seen.result, Mark::MarkedDone);
        assert_eq!(seen.cause, Cause::Runner { open: false });
        // Its runner still running: working, as a marked pane at work is.
        let running =
            state_why(&home, &m, &agent("working")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(running.state, TaskState::Working);
        assert_eq!(running.cause, Cause::Runner { open: true });
        // A failing exit code with no result: done, the code beside it.
        fs::write(dir.join("exit.code"), "1\n").unwrap_or_else(|e| unreachable!("{e}"));
        let ended = state_why(&home, &m, &gone).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(ended.state, TaskState::Done);
        assert_eq!(ended.result, Mark::MarkedDone);
        assert_eq!(ended.cause, Cause::ExitCode("1".into()));
        // Unmarked, the same runner end is a failure.
        m.done = None;
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(state_of(&home, &m, &gone).ok(), Some(TaskState::Failed));
    }

    #[test]
    fn fallback_agent_is_recorded() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.agent = Agent::Codex;
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(home.task_dir(&m.id).join("agent.used"), "claude\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let after = collect(&home, &m).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(after.agent, Agent::Claude);
        assert_eq!(after.extra_str("fallback_from").as_deref(), Some("codex"));
    }

    #[test]
    fn display_matches_kr() {
        assert_eq!(
            TaskState::Blocked("owner".into()).to_string(),
            "blocked:owner"
        );
        assert!(TaskState::Failed.is_settled());
        assert!(!TaskState::Working.is_settled());
    }

    #[test]
    fn a_task_saved_before_its_pane_opens_is_starting_not_failed() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.block = None;
        assert_eq!(
            state_of(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Starting)
        );
        assert!(!TaskState::Starting.is_settled());
        assert_eq!(TaskState::Starting.to_string(), "starting");
        // A launch that never opened its pane is settled by `kitchn done`.
        m.done = Some(crate::task::MarkedDone {
            at: "2026-12-18T00:00:00Z".into(),
            why: "launch failed".into(),
        });
        assert_eq!(
            state_of(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
    }

    #[test]
    fn a_pane_less_task_whose_launch_gave_up_is_failed_not_starting() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.block = None;
        // Open, unmarked: its launch may still open the pane.
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Starting)
        );
        // Marked launch_failed (still open): the pane never opened.
        let mut marked = m.clone();
        marked.extra.insert(
            crate::task::LAUNCH_FAILED.into(),
            serde_json::Value::Bool(true),
        );
        assert_eq!(
            observe(&home, &marked, &agent("idle")).ok(),
            Some(TaskState::Failed)
        );
        // Released without a pane, as a failed launch leaves it.
        let mut released = m.clone();
        released.released_at = Some("2026-12-18T00:00:00Z".into());
        assert_eq!(
            state_of(&home, &released, &agent("idle")).ok(),
            Some(TaskState::Failed)
        );
        // A mark that is not `true` is no mark.
        let mut odd = m;
        odd.extra
            .insert(crate::task::LAUNCH_FAILED.into(), "yes".into());
        assert_eq!(
            observe(&home, &odd, &agent("idle")).ok(),
            Some(TaskState::Starting)
        );
    }

    #[test]
    fn a_task_awaiting_its_start_waits_on_the_owner_until_launched() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.block = None;
        m.extra
            .insert(crate::task::AWAITING_START.into(), true.into());
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Blocked("start".into()))
        );
        // A failed launch still reads failed, and done reads done.
        let mut failed = m.clone();
        failed
            .extra
            .insert(crate::task::LAUNCH_FAILED.into(), true.into());
        assert_eq!(
            observe(&home, &failed, &agent("idle")).ok(),
            Some(TaskState::Failed)
        );
        let mut done = m.clone();
        done.done = Some(crate::task::MarkedDone {
            at: "2026-12-21T00:00:00Z".into(),
            why: "merged".into(),
        });
        assert_eq!(
            observe(&home, &done, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
        // Once its pane opened, the mark no longer counts.
        m.block =
            Some(crate::task::BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")));
        assert_ne!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Blocked("start".into()))
        );
        // A mark that is not `true` is no mark.
        let mut odd = failed;
        odd.extra.remove(crate::task::LAUNCH_FAILED);
        odd.extra
            .insert(crate::task::AWAITING_START.into(), "yes".into());
        assert_eq!(
            observe(&home, &odd, &agent("idle")).ok(),
            Some(TaskState::Starting)
        );
    }

    #[test]
    fn a_done_marker_counts_only_while_the_pane_is_idle_or_gone() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.done = Some(crate::task::MarkedDone {
            at: "2026-12-18T00:00:00Z".into(),
            why: "finished".into(),
        });
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
        let gone = FakeRex {
            status: None,
            screen: "",
        };
        assert_eq!(observe(&home, &m, &gone).ok(), Some(TaskState::Done));
        // Its agent's later error never undoes the mark: it stays beside it.
        let seen = state_why(&home, &m, &agent("error")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(seen.state, TaskState::Done);
        assert_eq!(seen.to_string(), "rex status error, marked done");
        let mut unmarked = m.clone();
        unmarked.done = None;
        assert_eq!(
            observe(&home, &unmarked, &agent("error")).ok(),
            Some(TaskState::Failed)
        );
        // Told something new: working again, whatever the marker says.
        assert_eq!(
            observe(&home, &m, &agent("working")).ok(),
            Some(TaskState::Working)
        );
        assert_eq!(
            observe(&home, &m, &agent("blocked")).ok(),
            Some(TaskState::Blocked("permission".into()))
        );
    }

    #[test]
    fn a_staged_collection_lands_only_when_installed() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        let dir = home.task_dir(&m.id);
        fs::write(dir.join("report.md"), "old\n").unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        // Dropped: nothing changes and no copy is left.
        drop(stage(&home, &m).unwrap_or_else(|e| unreachable!("{e}")));
        assert_eq!(
            fs::read_to_string(dir.join("report.md")).ok().as_deref(),
            Some("old\n")
        );
        let staged = stage(&home, &m).unwrap_or_else(|e| unreachable!("{e}"));
        // The worktree changes after staging: the staged copy is what lands.
        fs::write(wt.join(COOK_REPORT), "Outcome: later\n").unwrap_or_else(|e| unreachable!("{e}"));
        staged
            .install(&home, &m)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            fs::read_to_string(dir.join("report.md")).ok().as_deref(),
            Some("Outcome: done\n")
        );
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .filter_map(std::result::Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(".collect-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn collecting_never_writes_through_a_link_in_the_task_folder() {
        let (t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.role = Role::Gardener;
        fs::create_dir_all(wt.join(PLAN_DIR)).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join(PLAN_DIR).join("plan.md"), "plan\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let outside = t.path().join("outside");
        fs::create_dir_all(&outside).unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&m.id);
        std::os::unix::fs::symlink(&outside, dir.join("plan"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(collect(&home, &m), Err(Error::Write { .. })));
        assert!(!outside.join("plan.md").exists(), "nothing written outside");
        // A linked file where a collected file lands is refused too.
        fs::remove_file(dir.join("plan")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(dir.join("plan")).unwrap_or_else(|e| unreachable!("{e}"));
        let secret = t.path().join("secret");
        fs::write(&secret, "s").unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(&secret, dir.join("plan/plan.md"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(collect(&home, &m).is_err());
        assert_eq!(fs::read_to_string(&secret).ok().as_deref(), Some("s"));
        // Without links it lands.
        fs::remove_file(dir.join("plan/plan.md")).unwrap_or_else(|e| unreachable!("{e}"));
        collect(&home, &m).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            fs::read_to_string(dir.join("plan/plan.md")).ok().as_deref(),
            Some("plan\n")
        );
    }

    #[test]
    fn a_staged_copy_is_current_until_the_worker_writes_again() {
        let ok = |r: std::io::Result<()>| r.unwrap_or_else(|e| unreachable!("{e}"));
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        let staged = |m: &TaskMeta| stage(&home, m).unwrap_or_else(|e| unreachable!("{e}"));
        // A report written, changed at the same length, then removed.
        let report = wt.join(COOK_REPORT);
        let none = staged(&m);
        assert!(none.is_current(&m));
        ok(fs::write(&report, "Outcome: done\n"));
        assert!(!none.is_current(&m));
        let one = staged(&m);
        assert!(one.is_current(&m));
        ok(fs::write(&report, "Outcome: gone\n"));
        assert!(!one.is_current(&m));
        ok(fs::remove_file(&report));
        assert!(!one.is_current(&m));
        // A plan's folder, with a file added below it, then a link.
        m.role = Role::Gardener;
        let plan = wt.join(PLAN_DIR);
        ok(fs::create_dir_all(plan.join("notes")));
        ok(fs::write(plan.join("notes/a.md"), "a"));
        let copy = staged(&m);
        assert!(copy.is_current(&m));
        ok(fs::write(plan.join("notes/b.md"), "b"));
        assert!(!copy.is_current(&m));
        ok(fs::remove_file(plan.join("notes/b.md")));
        ok(fs::remove_file(plan.join("notes/a.md")));
        ok(std::os::unix::fs::symlink(&report, plan.join("notes/a.md")));
        assert!(!copy.is_current(&m));
        // A role that leaves nothing in its worktree has nothing to change.
        m.role = Role::Inspector;
        assert!(staged(&m).is_current(&m));
    }

    #[test]
    fn staging_without_a_worktree_or_into_an_unwritable_folder() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.worktree = None;
        let back = stage(&home, &m)
            .and_then(|s| s.install(&home, &m))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back.id, m.id);
        let dir = home.task_dir(&m.id);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let refused = stage(&home, &m);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(refused, Err(Error::Write { .. })), "{refused:?}");
    }

    #[test]
    fn observe_reads_the_worktree_report_and_writes_nothing() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        let collected = home.task_dir(&m.id).join("report.md");
        fs::write(&collected, "Outcome: draft\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
        assert_eq!(
            fs::read_to_string(&collected).ok().as_deref(),
            Some("Outcome: draft\n"),
            "observe does not collect"
        );
    }

    #[test]
    fn observe_falls_back_to_the_collected_report() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        fs::write(home.task_dir(&m.id).join("report.md"), "Outcome: done\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
        fs::write(wt.join(COOK_REPORT), "Outcome: draft\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working),
            "the worktree's newer draft wins, as collect would copy it"
        );
    }

    #[test]
    fn observe_agrees_with_state_of_on_an_emptied_planner_outcome() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        m.role = Role::Gardener;
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        // An old collected outcome; the planner's current one is empty.
        let dir = home.task_dir(&m.id);
        fs::create_dir_all(dir.join("plan")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("plan/outcome.md"), "approved\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(wt.join(PLAN_DIR)).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join(PLAN_DIR).join("plan.md"), "the plan\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(wt.join(PLAN_DIR).join("outcome.md"), "").unwrap_or_else(|e| unreachable!("{e}"));
        let seen = observe(&home, &m, &agent("idle")).ok();
        assert_eq!(seen, Some(TaskState::Blocked("owner".into())));
        assert_eq!(state_of(&home, &m, &agent("idle")).ok(), seen);
    }

    /// Sets a file's last write `secs_ago`.
    fn written_ago(path: &Path, secs_ago: u64) {
        let at = std::time::SystemTime::now() - std::time::Duration::from_secs(secs_ago);
        fs::File::options()
            .write(true)
            .open(path)
            .and_then(|f| f.set_modified(at))
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn stamped(m: &mut TaskMeta, key: &str, secs_ago: u64) {
        let at = crate::time::utc_from_unix(unix_now() - secs_ago);
        m.extra.insert(key.into(), at.into());
    }

    #[test]
    fn a_reopened_or_told_worker_is_working_until_it_reports_again() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        let report = wt.join(COOK_REPORT);
        fs::write(&report, "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        written_ago(&report, 3_600);
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
        for key in [RESUMED_AT, ORDER_AT] {
            let mut told = m.clone();
            stamped(&mut told, key, 14);
            assert_eq!(
                observe(&home, &told, &agent("idle")).ok(),
                Some(TaskState::Working),
                "{key}: the new work is not done"
            );
        }
        // It reported after the order: done again.
        stamped(&mut m, ORDER_AT, 60);
        written_ago(&report, 5);
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
    }

    #[test]
    fn an_order_in_the_same_second_as_the_report_still_counts() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        let report = wt.join(COOK_REPORT);
        fs::write(&report, "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        // The report at .200, then the order at .300, of one second: this
        // one, so the order is still new work when observe reads the clock.
        let second = unix_now();
        let written_at = |millis: u64| {
            let at =
                std::time::UNIX_EPOCH + std::time::Duration::from_millis(second * 1_000 + millis);
            fs::File::options()
                .write(true)
                .open(&report)
                .and_then(|f| f.set_modified(at))
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        written_at(200);
        let whole = crate::time::utc_from_unix(second);
        let order = format!("{}.300000000Z", whole.trim_end_matches('Z'));
        m.extra.insert(ORDER_AT.into(), order.into());
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        // Rewritten after it, at .400: done.
        written_at(400);
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
    }

    #[test]
    fn new_work_counts_for_ten_minutes_and_odd_stamps_do_not_count() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        let report = wt.join(COOK_REPORT);
        fs::write(&report, "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        written_ago(&report, 7_200);
        stamped(&mut m, RESUMED_AT, RESUME_GRACE_SECS);
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done),
            "ten minutes on, the pane's word stands again"
        );
        // Halfway through: far from the edge whenever observe reads the
        // clock; the edge itself is pinned in the test below.
        stamped(&mut m, RESUMED_AT, RESUME_GRACE_SECS / 2);
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        m.extra.insert(RESUMED_AT.into(), "yesterday".into());
        assert_eq!(new_work_at(&m), None);
        assert_eq!(
            observe(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Done)
        );
    }

    #[test]
    fn new_work_counts_until_the_grace_ends_to_the_second() {
        let (_t, home, wt) = setup();
        let mut m = cook(&home, &wt);
        let report = wt.join(COOK_REPORT);
        fs::write(&report, "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        let order = 1_790_000_000;
        let written = |secs: u64| {
            fs::File::options()
                .write(true)
                .open(&report)
                .and_then(|f| {
                    f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
                })
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        // Written an hour before the order: it answers the old work.
        written(order - 3_600);
        m.extra
            .insert(ORDER_AT.into(), crate::time::utc_from_unix(order).into());
        assert!(resumed(&m, &report, order));
        // Ten minutes: the 599th second still counts, the 600th does not.
        assert!(resumed(&m, &report, order + 599));
        assert!(!resumed(&m, &report, order + 600));
        // Written a second after the order: the new work is answered.
        written(order + 1);
        assert!(!resumed(&m, &report, order + 1));
    }

    #[test]
    fn a_fallback_agent_is_recorded_without_undoing_a_protection_made_meanwhile() {
        let (_t, home, wt) = setup();
        let stale = cook(&home, &wt);
        home.update(&stale.id, |m| {
            m.extra
                .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(home.task_dir(&stale.id).join("agent.used"), "codex")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let seen = collect(&home, &stale).unwrap_or_else(|e| unreachable!("{e}"));
        let back = home.load(&stale.id).unwrap_or_else(|e| unreachable!("{e}"));
        for m in [&seen, &back] {
            assert_eq!(m.agent, Agent::Codex);
            assert_eq!(m.extra_str("fallback_from").as_deref(), Some("claude"));
            assert!(m.extra_str("protected_at").is_some());
        }
    }
}
