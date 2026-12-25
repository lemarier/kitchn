//! Pipelined inspection: a cook that committed while its long checks still
//! run in a `kitchn job` starts its inspection at once with
//! `kitchn inspect <task> --checks <job>`. The inspection reviews the
//! committed head; its findings are typed into the cook's tab only once
//! both the inspection and the checks have finished, with the checks'
//! result. A branch whose files changed past the inspected head by then makes
//! the inspection stale, and the message says so; one only folded or signed
//! since holds the work inspected.

use std::path::Path;

use anyhow::{Result, bail};
use kitchn_core::{Home, TaskMeta};

use crate::jobs::{EndedBy, FailedBy, Job, JobId, JobState};

/// The inspection's record: the job whose checks it waits for.
pub const CHECKS_JOB: &str = "checks_job";

/// The inspection's record: the commit it inspected (full SHA).
pub const INSPECTED_HEAD: &str = "inspected_head";

/// The longest last line of a check's log in a message, in characters.
const LINE_CHARS: usize = 200;

/// Where a pipelined inspection is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The inspection has not finished.
    Inspecting,
    /// It finished; the checks still run.
    Checking,
    /// Both finished: its findings go to the cook.
    Deliver,
}

/// The step for an inspection `done` or not, and its checks in `checks`.
#[must_use]
pub const fn step(done: bool, checks: JobState) -> Step {
    match (done, checks) {
        (false, _) => Step::Inspecting,
        (true, JobState::Running) => Step::Checking,
        (true, JobState::Ended(_) | JobState::Failed(_) | JobState::Gone) => Step::Deliver,
    }
}

/// What a pipelined inspection's record keeps: the checks' job and the
/// head it inspects; nothing for one that waits for no checks.
#[must_use]
pub fn record(checks: Option<JobId>, head: String) -> Vec<(String, serde_json::Value)> {
    checks.map_or_else(Vec::new, |job| {
        vec![
            (CHECKS_JOB.to_owned(), job.get().into()),
            (INSPECTED_HEAD.to_owned(), head.into()),
        ]
    })
}

/// The job an inspection waits for, if it was pipelined.
#[must_use]
pub fn checks_job(meta: &TaskMeta) -> Option<JobId> {
    let n = meta.extra.get(CHECKS_JOB)?.as_u64()?;
    Some(JobId::of(u32::try_from(n).ok()?))
}

/// The job `job` named for a pipelined inspection of `subject`: one of the
/// subject's own.
///
/// # Errors
/// When the job is not recorded or belongs to another task.
pub fn job_for(home: &Home, subject: &TaskMeta, job: JobId) -> Result<Job> {
    let j = crate::jobs::load(home, job)?;
    if j.owner != subject.id {
        bail!(
            "job {job} belongs to {}, not {}: --checks names the subject's own checks",
            j.owner,
            subject.id
        );
    }
    Ok(j)
}

/// What the checks did, for the cook: how they ended, the last line of
/// their log, and the log.
#[must_use]
pub fn checks_line(job: &Job, state: JobState, last: Option<&str>) -> String {
    let what = format!("Your checks (job {}, {})", job.id, job.name);
    let last = last
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            format!(
                "; last line: {}",
                crate::board_detail::clip(&kitchn_core::redact(l), LINE_CHARS)
            )
        })
        .unwrap_or_default();
    let log = job.log.display();
    match state {
        JobState::Ended(EndedBy::Exit) => format!("{what} passed (exit 0). Log: {log}."),
        JobState::Ended(EndedBy::DoneLine) => {
            format!("{what} passed (their done line){last}. Log: {log}.")
        }
        JobState::Failed(FailedBy::Exit(code)) => {
            format!("{what} failed (exit {code}){last}. Log: {log}.")
        }
        JobState::Failed(FailedBy::FailLine) => {
            format!("{what} failed (their fail line){last}. Log: {log}.")
        }
        JobState::Gone => {
            format!("{what} ended; their exit code is unknown{last}. Log: {log}.")
        }
        JobState::Running => format!("{what} still run. Log: {log}."),
    }
}

/// What the cook is told when its branch moved past the inspected head;
/// `None` when it did not, or when `same_files` says its new head holds the
/// inspected files. A head that cannot be read is said to be.
#[must_use]
pub fn stale_line(
    inspected: &str,
    current: Option<&str>,
    same_files: impl FnOnce(&str, &str) -> bool,
) -> Option<String> {
    let short = |h: &str| h.chars().take(8).collect::<String>();
    match current {
        Some(now) if now == inspected || same_files(inspected, now) => None,
        Some(now) => Some(format!(
            "Stale: it inspected {}, your branch is now at {}; its findings may not hold, run kitchn inspect again on the new head.",
            short(inspected),
            short(now)
        )),
        None => Some(format!(
            "Your branch's head could not be read: check that it is still {} before acting on the findings.",
            short(inspected)
        )),
    }
}

/// The head of `branch` (else `HEAD`) in `wt`, full SHA.
#[must_use]
pub fn branch_head(wt: &Path, branch: Option<&str>) -> Option<String> {
    let rev = branch.map_or_else(|| "HEAD".to_owned(), |b| format!("refs/heads/{b}"));
    crate::repo::run(
        "git",
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
        Some(wt),
    )
    .ok()
    .map(|h| h.trim().to_owned())
    .filter(|h| h.len() == 40)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Job {
        serde_json::from_value(serde_json::json!({
            "id": 4, "owner": "acme-1", "name": "checks", "command": ["just", "check"],
            "pid": 1, "pgid": 1, "started": 0, "startedAt": "2026-12-21T10:00:00Z",
            "log": "/w/checks.log", "cwd": "/w",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn findings_wait_for_both_the_inspection_and_the_checks() {
        // The checks end first: the inspection is still awaited.
        assert_eq!(
            step(false, JobState::Ended(EndedBy::Exit)),
            Step::Inspecting
        );
        assert_eq!(step(false, JobState::Running), Step::Inspecting);
        // The inspection ends first: the checks are awaited.
        assert_eq!(step(true, JobState::Running), Step::Checking);
        // Both ended, however the checks did.
        for checks in [
            JobState::Ended(EndedBy::Exit),
            JobState::Failed(FailedBy::Exit(101)),
            JobState::Gone,
        ] {
            assert_eq!(step(true, checks), Step::Deliver);
        }
    }

    #[test]
    fn the_checks_result_is_said_with_its_last_line() {
        let j = job();
        assert_eq!(
            checks_line(&j, JobState::Ended(EndedBy::Exit), Some("ok")),
            "Your checks (job 4, checks) passed (exit 0). Log: /w/checks.log."
        );
        assert_eq!(
            checks_line(
                &j,
                JobState::Failed(FailedBy::Exit(101)),
                Some("  test result: FAILED. 3 passed; 1 failed ")
            ),
            "Your checks (job 4, checks) failed (exit 101); last line: test result: FAILED. 3 passed; 1 failed. Log: /w/checks.log."
        );
        assert_eq!(
            checks_line(&j, JobState::Gone, None),
            "Your checks (job 4, checks) ended; their exit code is unknown. Log: /w/checks.log."
        );
        // A job read by its log's patterns says which line decided.
        assert_eq!(
            checks_line(&j, JobState::Ended(EndedBy::DoneLine), Some("DONE")),
            "Your checks (job 4, checks) passed (their done line); last line: DONE. Log: /w/checks.log."
        );
        assert_eq!(
            checks_line(&j, JobState::Failed(FailedBy::FailLine), Some("ERROR: db")),
            "Your checks (job 4, checks) failed (their fail line); last line: ERROR: db. Log: /w/checks.log."
        );
        let token = crate::util::fake_github_token();
        let secret = checks_line(
            &j,
            JobState::Failed(FailedBy::Exit(1)),
            Some(&format!("token {token}")),
        );
        assert!(!secret.contains(&token), "{secret}");
    }

    #[test]
    fn a_moved_head_makes_the_inspection_stale() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let other = |_: &str, _: &str| false;
        assert_eq!(stale_line(&a, Some(&a), other), None);
        // Folded and signed since: the same files.
        assert_eq!(stale_line(&a, Some(&b), |_, _| true), None);
        assert!(stale_line(&a, Some(&b), other).is_some_and(|l| {
            l.starts_with("Stale: it inspected aaaaaaaa, your branch is now at bbbbbbbb")
        }));
        assert!(stale_line(&a, None, other).is_some_and(|l| l.contains("could not be read")));
    }

    #[test]
    fn only_a_recorded_job_number_counts() {
        let mut meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-1-inspect-1", "role": "inspector", "repo": "o/r", "root": "/r",
            "agent": "codex",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(checks_job(&meta), None);
        meta.extra.insert(CHECKS_JOB.into(), 4.into());
        assert_eq!(checks_job(&meta), Some(JobId::of(4)));
        meta.extra.insert(CHECKS_JOB.into(), "4".into());
        assert_eq!(checks_job(&meta), None, "not a number");
        meta.extra.insert(CHECKS_JOB.into(), u64::MAX.into());
        assert_eq!(checks_job(&meta), None, "out of range");
    }

    #[test]
    fn a_job_of_another_task_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let (theirs, mut child) = crate::jobs::start_in(
            &home,
            kitchn_core::TaskId::new("acme-2").unwrap_or_else(|e| unreachable!("{e}")),
            Some("checks"),
            crate::jobs::JobRun {
                log: &tmp.path().join("log"),
                cwd: tmp.path(),
                command: &["true".to_owned()],
            },
            crate::job_log::Watch::default(),
            None,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let _ = child.wait();
        let subject: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-1", "role": "cook", "repo": "o/r", "root": "/r", "agent": "claude",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let refused = job_for(&home, &subject, theirs.id);
        assert!(
            refused
                .err()
                .is_some_and(|e| e.to_string().contains("belongs to acme-2"))
        );
        assert!(
            job_for(&home, &subject, JobId::of(99)).is_err(),
            "no such job"
        );
    }
}
