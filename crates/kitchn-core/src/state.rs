//! What state a worker is in, from its files and its Rex pane.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::home::Home;
use crate::rex::Rex;
use crate::task::{Agent, Role, TaskMeta};

/// A cook's report inside its worktree, which Git ignores.
pub const COOK_REPORT: &str = ".kr-report.md";
/// A planner's folder inside its worktree.
pub const PLAN_DIR: &str = ".kr-plan";

/// A worker's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskState {
    /// Still running, or idle without a final result.
    Working,
    /// Finished with a result.
    Done,
    /// Ended without a result, or its pane is gone.
    Failed,
    /// Waiting on someone: `permission`, `trust`, `owner`, …
    Blocked(String),
}

impl TaskState {
    /// Settled: done or failed.
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        matches!(self, Self::Done | Self::Failed)
    }
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Working => f.pad("working"),
            Self::Done => f.pad("done"),
            Self::Failed => f.pad("failed"),
            Self::Blocked(kind) => f.pad(&format!("blocked:{kind}")),
        }
    }
}

/// The task's result file.
#[must_use]
pub fn output_path(home: &Home, meta: &TaskMeta) -> PathBuf {
    home.task_dir(&meta.id).join(meta.role.output_file())
}

fn non_empty(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// A cook's report marked `Outcome: draft` is written for its own inspection,
/// not as the end of its work.
fn is_draft(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|t| {
        t.lines().any(|l| {
            l.get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("outcome:"))
                && l.get(8..)
                    .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("draft"))
        })
    })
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
    fs::create_dir_all(to).map_err(|source| Error::Write {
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
            fs::copy(&src, &dst).map_err(|source| Error::Write { path: dst, source })?;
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
    let dir = home.task_dir(&meta.id);
    let mut meta = meta.clone();
    if let Ok(used) = fs::read_to_string(dir.join("agent.used"))
        && let Ok(agent) = used.parse::<Agent>()
        && agent != meta.agent
    {
        meta.extra
            .insert("fallback_from".into(), meta.agent.as_str().into());
        meta.agent = agent;
        home.save(&meta)?;
    }
    if let Some(wt) = &meta.worktree {
        match meta.role {
            Role::Cook => {
                let report = wt.join(COOK_REPORT);
                if non_empty(&report) {
                    let dst = dir.join("report.md");
                    fs::copy(&report, &dst).map_err(|source| Error::Write { path: dst, source })?;
                }
            }
            Role::Gardener => {
                let plan = wt.join(PLAN_DIR);
                if plan.is_dir() {
                    copy_dir(&plan, &dir.join("plan"))?;
                }
            }
            Role::Expediter | Role::Commis | Role::Inspector => {}
        }
    }
    Ok(meta)
}

/// The worker's state, by the same rules as bash `kr status`.
///
/// # Errors
/// When its files cannot be collected or Rex answers something unexpected.
pub fn state_of(home: &Home, meta: &TaskMeta, rex: &impl Rex) -> Result<TaskState> {
    read_state(home, &collect(home, meta)?, rex)
}

/// A result as it stands: `in_worktree` (relative to the worktree) when the
/// worker wrote it there, else its `collected` copy.
fn current(meta: &TaskMeta, in_worktree: &str, collected: PathBuf) -> PathBuf {
    meta.worktree
        .as_deref()
        .map(|wt| wt.join(in_worktree))
        .filter(|p| non_empty(p))
        .unwrap_or(collected)
}

/// The worker's state by the rules of [`state_of`], without collecting its
/// files first: it writes nothing. A cook's report and a planner's plan and
/// outcome are read in the worktree, or as last collected; other results as
/// last collected.
///
/// # Errors
/// When Rex answers something unexpected.
pub fn read_state(home: &Home, meta: &TaskMeta, rex: &impl Rex) -> Result<TaskState> {
    let dir = home.task_dir(&meta.id);
    let out = output_path(home, meta);
    let Some(block) = &meta.block else {
        return Ok(TaskState::Failed);
    };

    if meta.role.is_headless() {
        // Its runner (kr-headless) writes exit.code when the agent ends.
        if let Ok(code) = fs::read_to_string(dir.join("exit.code")) {
            return Ok(if code.trim() == "0" && non_empty(&out) {
                TaskState::Done
            } else {
                TaskState::Failed
            });
        }
        return Ok(if rex.program_status(block)?.is_some() {
            TaskState::Working
        } else {
            TaskState::Failed
        });
    }

    // Marked done by hand (`kitchn done`): the sous-chef judged it finished.
    if meta.done.is_some() {
        return Ok(TaskState::Done);
    }
    // Interactive: settled when its final file exists and it stopped working.
    let (final_file, out) = match meta.role {
        Role::Cook => (current(meta, COOK_REPORT, out.clone()), out),
        Role::Gardener => (
            current(
                meta,
                &format!("{PLAN_DIR}/outcome.md"),
                dir.join("plan/outcome.md"),
            ),
            current(meta, &format!("{PLAN_DIR}/plan.md"), out),
        ),
        Role::Expediter | Role::Commis | Role::Inspector => (out.clone(), out),
    };
    let finished = non_empty(&final_file) && !(meta.role == Role::Cook && is_draft(&final_file));
    let Some(status) = rex.program_status(block)? else {
        return Ok(if finished {
            TaskState::Done
        } else {
            TaskState::Failed
        });
    };
    // A folder-trust dialog reports no status: read the screen for it.
    if status.records.is_empty() {
        let screen = rex
            .screen_tail(block, 15)?
            .unwrap_or_default()
            .to_ascii_lowercase();
        if screen.contains("do you trust") || screen.contains("one you trust") {
            return Ok(TaskState::Blocked("trust".into()));
        }
    }
    let (state, kind) = status
        .agent_record()
        .map_or(("none", None), |r| (r.state.as_str(), r.kind.clone()));
    Ok(match state {
        "blocked" => TaskState::Blocked(kind.unwrap_or_else(|| "unknown".into())),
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        fn screen_tail(&self, _: &BlockId, _: usize) -> Result<Option<String>> {
            Ok(Some(self.screen.into()))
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

    #[test]
    fn reading_the_state_writes_nothing() {
        let (_t, home, wt) = setup();
        let m = cook(&home, &wt);
        let dir = home.task_dir(&m.id);
        fs::write(dir.join("agent.used"), "codex").unwrap_or_else(|e| unreachable!("{e}"));
        let record = fs::read(dir.join("meta.json")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            read_state(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        fs::write(wt.join(COOK_REPORT), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            read_state(&home, &m, &agent("idle")).ok(),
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
            read_state(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        fs::write(plan.join("plan.md"), "plan").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            read_state(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Blocked("owner".into()))
        );
        fs::write(plan.join("outcome.md"), "declined").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            read_state(&home, &m, &agent("idle")).ok(),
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
            read_state(&home, &m, &agent("idle")).ok(),
            Some(TaskState::Working)
        );
        // Without a pane, a task with no final result has failed.
        let mut gone = m.clone();
        gone.block = None;
        assert_eq!(
            read_state(&home, &gone, &agent("idle")).ok(),
            Some(TaskState::Failed)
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
}
