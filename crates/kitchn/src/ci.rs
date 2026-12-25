//! Watches the checks of each cook's pull request and tells the sous-chef when
//! they fail, so it can have the cook fix them.
//!
//! On GitHub every pull request is read from the repository's one query a
//! tick ([`crate::github_status`]). Other hosts are asked per request, and only
//! while its checks run or after the branch moved: settled checks (green or red)
//! on a commit wait half an hour. Merged and closed ones are never asked about.
//! Logs are left to the cook (`gh run view --log-failed`, or the code host's
//! own).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context as _;
use kitchn_core::{ActivityKind, Home, Role, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::activity::note;
use crate::outbox::Key;
use crate::util::now_utc;

/// What one `gh pr view` asks for: the checks, and what the board shows.
pub const FIELDS: &str = "number,title,url,state,isDraft,headRefOid,reviewDecision,mergeable,additions,deletions,changedFiles,statusCheckRollup,latestReviews";

/// The pull request, as `gh pr view --json` gives it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrView {
    state: String,
    head_ref_oid: String,
    #[serde(default)]
    status_check_rollup: Vec<Check>,
    #[serde(default)]
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    review_decision: Option<String>,
    #[serde(default)]
    mergeable: Option<String>,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(default)]
    changed_files: u64,
    #[serde(default)]
    latest_reviews: Vec<Review>,
}

/// A reviewer's latest review.
#[derive(Debug, Deserialize)]
pub struct Review {
    #[serde(default)]
    author: Option<Author>,
    #[serde(default)]
    state: String,
}

impl Review {
    /// Who reviewed, and what they said.
    #[must_use]
    pub fn said(self) -> (String, String) {
        (self.author.map_or_default(|a| a.login), self.state)
    }
}

#[derive(Debug, Deserialize)]
struct Author {
    #[serde(default)]
    login: String,
}

/// A pull or merge request as the board shows it, from the copy the
/// heartbeat saved.
pub type PrInfo = crate::code_host::Change;

/// Reads a `gh pr view --json FIELDS` answer as a [`PrInfo`].
///
/// # Errors
/// When it is not that JSON.
pub fn from_github(json: &str, checked_at: &str) -> serde_json::Result<PrInfo> {
    let pr: PrView = serde_json::from_str(json)?;
    let Checks {
        passed,
        running,
        failed,
    } = Checks::of(&pr.status_check_rollup);
    Ok(PrInfo {
        number: pr.number,
        title: pr.title,
        url: pr.url,
        state: if pr.is_draft && pr.state == "OPEN" {
            "draft".into()
        } else {
            pr.state
        },
        review: pr.review_decision.unwrap_or_default(),
        mergeable: pr.mergeable.unwrap_or_default(),
        size: (pr.additions, pr.deletions, pr.changed_files),
        passed,
        running,
        failed,
        reviews: pr.latest_reviews.into_iter().map(Review::said).collect(),
        head: pr.head_ref_oid,
        checked_at: checked_at.to_owned(),
    })
}

/// A commit's checks, counted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checks {
    /// Those that passed (skipped and neutral ones too).
    pub passed: usize,
    /// Those still running or waiting to.
    pub running: usize,
    /// Those that failed: (name, link).
    pub failed: Vec<(String, String)>,
}

impl Checks {
    /// Counts `checks`.
    #[must_use]
    pub fn of(checks: &[Check]) -> Self {
        let failed = failed_checks(checks);
        let running = checks.iter().filter(|c| is_running(c)).count();
        Self {
            passed: checks.len().saturating_sub(running + failed.len()),
            running,
            failed,
        }
    }
}

/// Where the heartbeat keeps a task's latest copy of its change request.
fn saved_path(home: &Home, id: &kitchn_core::TaskId) -> PathBuf {
    home.task_dir(id).join("change.json")
}

/// Where an older kitchn kept the raw `gh pr view` answer.
fn legacy_path(home: &Home, id: &kitchn_core::TaskId) -> PathBuf {
    home.task_dir(id).join("pr.json")
}

/// The task's pull or merge request as last fetched, if any.
#[must_use]
pub fn saved(home: &Home, meta: &TaskMeta) -> Option<PrInfo> {
    if let Some(c) = std::fs::read_to_string(saved_path(home, &meta.id))
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
    {
        return Some(c);
    }
    let json = std::fs::read_to_string(legacy_path(home, &meta.id)).ok()?;
    from_github(&json, &meta.extra_str("ci_checked_at").unwrap_or_default()).ok()
}

fn is_running(c: &Check) -> bool {
    match (&c.status, &c.state) {
        (Some(status), _) => status != "COMPLETED",
        (None, Some(state)) => matches!(state.as_str(), "PENDING" | "EXPECTED"),
        (None, None) => false,
    }
}

fn failed_checks(checks: &[Check]) -> Vec<(String, String)> {
    checks
        .iter()
        .filter(|c| {
            let outcome = c
                .conclusion
                .as_deref()
                .or(c.state.as_deref())
                .unwrap_or_default();
            matches!(
                outcome,
                "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED" | "ERROR"
            )
        })
        .map(|c| {
            (
                c.name
                    .clone()
                    .or_else(|| c.context.clone())
                    .unwrap_or_default(),
                c.details_url
                    .clone()
                    .or_else(|| c.target_url.clone())
                    .unwrap_or_default(),
            )
        })
        .collect()
}

/// One check: a GitHub Actions job (`CheckRun`) or a commit status.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    context: Option<String>,
    /// `CheckRun`: QUEUED, `IN_PROGRESS`, COMPLETED…
    #[serde(default)]
    status: Option<String>,
    /// `CheckRun`: SUCCESS, FAILURE, `TIMED_OUT`…
    #[serde(default)]
    conclusion: Option<String>,
    /// Commit status: SUCCESS, FAILURE, ERROR, PENDING.
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    details_url: Option<String>,
    #[serde(default)]
    target_url: Option<String>,
}

/// Where a pull request's checks stand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Merged or closed: nothing more to watch.
    Closed,
    /// Some still run.
    Running,
    /// All passed (or there are none).
    Green,
    /// These failed: (name, link).
    Red(Vec<(String, String)>),
}

impl Verdict {
    /// The word kept in the task's `ci_state`.
    const fn word(&self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Running => "running",
            Self::Green => "green",
            Self::Red(_) => "red",
        }
    }
}

/// Where a change request's checks stand.
#[must_use]
pub fn verdict_of(c: &PrInfo) -> Verdict {
    if !c.is_open() {
        Verdict::Closed
    } else if !c.failed.is_empty() {
        Verdict::Red(c.failed.clone())
    } else if c.running > 0 {
        Verdict::Running
    } else {
        Verdict::Green
    }
}

/// Reads a `gh pr view` answer: the head it is about and its verdict.
#[cfg(test)]
///
/// # Errors
/// When the output is not that JSON.
pub fn verdict(json: &str) -> serde_json::Result<(String, Verdict)> {
    let c = from_github(json, "")?;
    Ok((c.head.clone(), verdict_of(&c)))
}

/// Whether to ask the code host this round: not for closed pull requests, not for
/// settled checks on the commit the branch is still at.
#[must_use]
pub fn worth_asking(
    last_state: Option<&str>,
    last_head: Option<&str>,
    local_head: Option<&str>,
    minutes_since: Option<i64>,
) -> bool {
    match last_state {
        Some("closed") => false,
        Some("green" | "red") => {
            // The branch moved since: there may be a new run.
            let moved = matches!((last_head, local_head),
                (Some(seen), Some(now)) if !now.starts_with(seen) && !seen.starts_with(now));
            // Reviews and merges happen without commits: a look every half hour.
            moved || minutes_since.is_none_or(|m| m >= 30)
        }
        _ => true,
    }
}

/// Whether the heartbeat looks at the task's change request this round:
/// GitHub's answer is in the house already, so only an ended one is left.
fn worth_a_look(meta: &TaskMeta) -> bool {
    let state = meta.extra_str("ci_state");
    if crate::github_status::on_github(&meta.repo) {
        return state.as_deref() != Some("closed");
    }
    let age = meta
        .extra_str("ci_checked_at")
        .and_then(|at| crate::board_questions::minutes_between(&at, &now_utc()));
    worth_asking(
        state.as_deref(),
        meta.extra_str("ci_head").as_deref(),
        meta.worktree.as_deref().and_then(local_head).as_deref(),
        age,
    )
}

/// The task's change request now: GitHub's from the house's copy, read
/// again when it is over a minute old; the others' from their code host.
fn fetch(home: &Home, meta: &TaskMeta, pr: u64) -> anyhow::Result<PrInfo> {
    let host = host_for(home, meta);
    if !crate::github_status::on_github(&meta.repo) {
        return host.change(pr, &now_utc());
    }
    let read =
        crate::github_status::read(home, &host, crate::github_status::Freshness::Asked, None)?;
    if let Some(why) = read.trouble {
        anyhow::bail!(why);
    }
    read.status
        .as_ref()
        .and_then(|s| s.pull(pr))
        .map(|p| p.change.clone())
        .ok_or_else(|| {
            anyhow::anyhow!("#{pr} is not in what GitHub said within the last minute; ask again")
        })
}

/// Records the code host's answer about pull request `pr` on the task, its
/// CI fields and the board's copy, under the house lock, and `also` with
/// them; only while the task still names `pr`: one attached meanwhile does
/// not take another's checks. Whether it was recorded.
fn record_answer(
    home: &Home,
    id: &kitchn_core::TaskId,
    pr: u64,
    c: &PrInfo,
    at: &str,
    also: impl FnOnce(&mut TaskMeta),
) -> kitchn_core::Result<bool> {
    let held = home.lock()?;
    record_answer_held(home, &held, id, pr, c, at, also)
}

/// [`record_answer`] for a caller that holds the house lock.
fn record_answer_held(
    home: &Home,
    held: &kitchn_core::HouseLock,
    id: &kitchn_core::TaskId,
    pr: u64,
    c: &PrInfo,
    at: &str,
    also: impl FnOnce(&mut TaskMeta),
) -> kitchn_core::Result<bool> {
    let (_, recorded) = home.update_held(held, id, |m| {
        if m.pr != Some(pr) {
            return false;
        }
        record_ci(m, &verdict_of(c), &c.head, at);
        also(m);
        if let Ok(json) = serde_json::to_string(c) {
            let _ = kitchn_core::private::write(saved_path(home, id), json);
            let _ = std::fs::remove_file(legacy_path(home, id));
        }
        true
    })?;
    Ok(recorded)
}

/// Fetches the task's pull request now (the board's `g`), records its checks'
/// state, and returns it. Tells no one: the heartbeat does that.
///
/// # Errors
/// When the task has no pull request or GitHub does not answer.
pub fn refresh(home: &Home, id: &kitchn_core::TaskId) -> anyhow::Result<PrInfo> {
    refresh_with(home, id, |meta, pr| fetch(home, meta, pr))
}

/// [`refresh`], asking the code host through `fetch`.
fn refresh_with(
    home: &Home,
    id: &kitchn_core::TaskId,
    fetch: impl FnOnce(&TaskMeta, u64) -> anyhow::Result<PrInfo>,
) -> anyhow::Result<PrInfo> {
    let meta = home.load(id)?;
    let pr = meta
        .pr
        .ok_or_else(|| anyhow::anyhow!("{id} has no pull request"))?;
    let c = fetch(&meta, pr).with_context(|| format!("no answer about #{pr}"))?;
    // The fetch is slow: only the CI fields go over the record as it is now.
    if !record_answer(home, id, pr, &c, &c.checked_at, |_| ())? {
        anyhow::bail!("{id} names another pull request than #{pr} now: refresh again");
    }
    Ok(c)
}

/// `kitchn attach <task> <pr>`: ties a pull request to a cook by hand; the
/// next heartbeat reads it and watches its checks.
///
/// # Errors
/// When the task cannot be read or written.
pub fn attach(id: &str, pr: u64) -> anyhow::Result<()> {
    attach_in(&Home::from_env()?, &id.parse()?, pr)
}

/// [`attach`] in `home`, under the task's line lock: an alert about the pull
/// request it replaces is typed before, or never.
pub(crate) fn attach_in(home: &Home, id: &kitchn_core::TaskId, pr: u64) -> anyhow::Result<()> {
    // Only an existing task is given a lock.
    home.load(id)?;
    let lines = crate::pane_lock::LineLock::take(home, id)?;
    let (meta, ()) = home.update(id, |meta| {
        meta.pr = Some(pr);
        for key in ["ci_state", "ci_head", "ci_told", "ci_checked_at"] {
            meta.extra.remove(key);
        }
    })?;
    let _ = std::fs::remove_file(saved_path(home, &meta.id));
    let _ = std::fs::remove_file(legacy_path(home, &meta.id));
    drop(lines);
    note(
        home,
        &meta,
        ActivityKind::Event,
        &format!("PR #{pr} attached"),
    );
    println!("{id}: PR #{pr} attached; the next heartbeat reads it");
    Ok(())
}

/// The message for the sous-chef when checks fail.
#[must_use]
pub fn failure_message(
    meta: &TaskMeta,
    pr: u64,
    head: &str,
    failed: &[(String, String)],
) -> String {
    let short = head.get(..8).unwrap_or(head);
    let logs =
        match crate::code_host::CodeHost::from_repo(&meta.repo, crate::account::Gh::nobody()) {
            crate::code_host::CodeHost::GitLab { .. } => "glab ci trace <job>",
            crate::code_host::CodeHost::Azure(_) => {
                "az pipelines runs show --id <build id>, and the link's logs"
            }
            crate::code_host::CodeHost::GitHub { .. }
            | crate::code_host::CodeHost::Local { .. } => "gh run view --log-failed",
        };
    let list = failed
        .iter()
        .map(|(name, url)| {
            if url.is_empty() {
                name.clone()
            } else {
                format!("{name} ({url})")
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "kitchn: CI failed on PR #{pr} ({}, {}) at {short}: {list} | Have the cook fix it: kitchn tell {} \"CI failed on PR #{pr} at {short}: {list}. Read the failed logs ({logs}), fix it, run the matching checks locally, push, then ping.\" If its tab is closed, use kitchn reopen {} --say \"…\" instead. Pushing still needs David's approval unless the journal already gives it.",
        meta.id,
        meta.branch.as_deref().unwrap_or("?"),
        meta.id,
        meta.id
    )
}

pub(crate) fn local_head(worktree: &Path) -> Option<String> {
    let out = kitchn_core::child::output(
        Command::new("git")
            .arg("-C")
            .arg(worktree)
            .args(["rev-parse", "HEAD"]),
        std::time::Duration::from_secs(30),
    )
    .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The code host of a task, with its project's `gh` account.
#[must_use]
pub fn host_for(home: &Home, meta: &TaskMeta) -> crate::code_host::CodeHost {
    let project = crate::workspace::project_of(home, &meta.root);
    // Settings kitchn cannot read name nobody: its calls say so.
    let gh =
        crate::account::gh_for(home, &project).unwrap_or_else(|_| crate::account::Gh::nobody());
    crate::code_host::CodeHost::from_repo(&meta.repo, gh)
}

/// One heartbeat's look at every cook's pull request, GitHub's from `tick`.
pub fn watch(home: &Home, open: &[TaskMeta], confirm: bool, tick: &crate::github_status::Tick) {
    watch_with(
        home,
        open,
        confirm,
        |meta, pr| {
            if crate::github_status::on_github(&meta.repo) {
                return tick
                    .status(&meta.repo)
                    .and_then(|s| s.pull(pr))
                    .map(|p| p.change.clone());
            }
            host_for(home, meta).change(pr, &now_utc()).ok()
        },
        &mut LiveSous,
    );
}

/// How the CI watch reaches the sous-chef.
trait SousLine {
    /// Keeps a line in its outbox, under the house lock: false when it is
    /// off and nothing was kept.
    fn queue(&mut self, meta: &TaskMeta, key: &Key, text: &str) -> anyhow::Result<bool>;
    /// Types what waits in its outbox, after the lock.
    fn deliver(&mut self, meta: &TaskMeta) -> anyhow::Result<()>;
}

/// The task's project's sous-chef.
struct LiveSous;

impl SousLine for LiveSous {
    fn queue(&mut self, meta: &TaskMeta, key: &Key, text: &str) -> anyhow::Result<bool> {
        crate::sous::queue(
            &meta.root,
            key,
            &crate::outbox::Sender::Kitchn(crate::outbox::Source::Ci),
            text,
        )
    }

    fn deliver(&mut self, meta: &TaskMeta) -> anyhow::Result<()> {
        crate::sous::deliver_queued(&meta.root)
    }
}

/// A CI failure to tell, computed before the house lock.
struct Alert {
    key: Key,
    text: String,
    names: String,
}

/// What one heartbeat did with one answer, under the house lock.
#[derive(Debug, PartialEq, Eq)]
enum Settled {
    /// Recorded; true when a line waits in the outbox.
    Recorded { queued: bool },
    /// The task names another pull request, or another answer was saved
    /// since it was read: nothing written, no one told.
    Superseded,
}

/// Under the house lock: re-reads the task and, only while it still names
/// `pr` and the CI head it had when read (`read_head`), records the answer,
/// writes its feed entry and queues `alert` in the sous-chef's outbox.
fn settle(
    home: &Home,
    meta: &TaskMeta,
    pr: u64,
    c: &PrInfo,
    read_head: Option<&str>,
    alert: Option<&Alert>,
    sous: &mut impl SousLine,
) -> anyhow::Result<Settled> {
    let held = home.lock()?;
    let now = home.load(&meta.id)?;
    if !now.is_open() || now.pr != Some(pr) || now.extra_str("ci_head").as_deref() != read_head {
        return Ok(Settled::Superseded);
    }
    let was = now.extra_str("ci_state");
    // The CI fields first: a drain reading the task meanwhile finds the
    // head the alert names.
    if !record_answer_held(home, &held, &meta.id, pr, c, &c.checked_at, |_| ())? {
        return Ok(Settled::Superseded);
    }
    let mut queued = false;
    match (&verdict_of(c), alert) {
        (Verdict::Red(_), Some(alert)) => {
            note(
                home,
                &now,
                ActivityKind::Guard,
                &format!("CI failed on PR #{pr}: {}", alert.names),
            );
            match sous.queue(&now, &alert.key, &alert.text) {
                Ok(q) => {
                    queued = q;
                    home.update_held(&held, &meta.id, |m| {
                        m.extra.insert("ci_told".into(), c.head.clone().into());
                    })?;
                }
                Err(e) => eprintln!(
                    "kitchn heartbeat: {}: the sous-chef did not get the CI failure: {e}",
                    meta.id
                ),
            }
        }
        (Verdict::Green, _) if was.as_deref() == Some("red") => {
            note(
                home,
                &now,
                ActivityKind::Event,
                &format!("CI green again on PR #{pr}"),
            );
        }
        (Verdict::Red(_) | Verdict::Green | Verdict::Running | Verdict::Closed, _) => {}
    }
    Ok(Settled::Recorded { queued })
}

/// [`watch`], asking the code host through `fetch` and telling the
/// sous-chef through `sous`.
fn watch_with(
    home: &Home,
    open: &[TaskMeta],
    confirm: bool,
    mut fetch: impl FnMut(&TaskMeta, u64) -> Option<PrInfo>,
    sous: &mut impl SousLine,
) {
    for meta in open.iter().filter(|m| m.role == Role::Cook) {
        let Some(pr) = meta.pr else { continue };
        if !worth_a_look(meta) {
            continue;
        }
        let read_head = meta.extra_str("ci_head");
        let Some(c) = fetch(meta, pr) else {
            continue;
        };
        let (head, v) = (c.head.clone(), verdict_of(&c));
        let told = meta.extra_str("ci_told").is_some_and(|t| t == head);
        if !confirm {
            println!(
                "{}: PR #{pr} at {}: {}",
                meta.id,
                head.get(..8).unwrap_or(&head),
                v.word()
            );
            if let (Verdict::Red(failed), false) = (&v, told) {
                println!(
                    "  would tell the sous-chef: {}",
                    failure_message(meta, pr, &head, failed)
                );
            }
            continue;
        }
        // The alert is computed first; whether it still applies is decided
        // under the lock, from the record as it is then.
        let alert = match &v {
            Verdict::Red(failed) if !told => match Key::ci_failed(&meta.id, pr, &head) {
                Ok(key) => Some(Alert {
                    key,
                    text: failure_message(meta, pr, &head, failed),
                    names: failed
                        .iter()
                        .map(|(n, _)| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                }),
                Err(e) => {
                    eprintln!("kitchn heartbeat: {}: PR #{pr}: {e}", meta.id);
                    None
                }
            },
            Verdict::Red(_) | Verdict::Green | Verdict::Running | Verdict::Closed => None,
        };
        match settle(
            home,
            meta,
            pr,
            &c,
            read_head.as_deref(),
            alert.as_ref(),
            sous,
        ) {
            Ok(Settled::Recorded { queued: true }) => {
                if let Err(e) = sous.deliver(meta) {
                    eprintln!(
                        "kitchn heartbeat: {}: the CI failure waits in the outbox: {e}",
                        meta.id
                    );
                }
            }
            Ok(Settled::Recorded { queued: false }) => {}
            Ok(Settled::Superseded) => eprintln!(
                "kitchn heartbeat: {}: its pull request or checks changed while #{pr} was read",
                meta.id
            ),
            Err(e) => eprintln!("kitchn heartbeat: {}: {e}", meta.id),
        }
    }
}

/// Records a pull request's checks on a task: what they say, at which head,
/// and when they were read.
fn record_ci(meta: &mut TaskMeta, verdict: &Verdict, head: &str, at: &str) {
    meta.extra.insert("ci_state".into(), verdict.word().into());
    meta.extra.insert("ci_head".into(), head.into());
    meta.extra.insert("ci_checked_at".into(), at.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(state: &str, checks: &str) -> String {
        format!(r#"{{"state":"{state}","headRefOid":"d4349a69aa","statusCheckRollup":[{checks}]}}"#)
    }

    const PASS: &str =
        r#"{"__typename":"CheckRun","name":"fmt","status":"COMPLETED","conclusion":"SUCCESS"}"#;
    const FAIL: &str = r#"{"__typename":"CheckRun","name":"tests","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://x/1"}"#;
    const RUNNING: &str =
        r#"{"__typename":"CheckRun","name":"e2e","status":"IN_PROGRESS","conclusion":""}"#;
    const STATUS_ERR: &str = r#"{"__typename":"StatusContext","context":"deploy","state":"ERROR","targetUrl":"https://x/2"}"#;

    fn of(json: &str) -> Verdict {
        verdict(json).unwrap_or_else(|e| unreachable!("{e}")).1
    }

    fn cook(home: &Home) -> TaskMeta {
        let m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "r-i1", "role": "cook", "repo": "o/r", "root": "/r", "agent": "claude",
            "issue": 1, "pr": 5, "block": "block:1",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        m
    }

    fn green() -> PrInfo {
        from_github(&pr("OPEN", PASS), "2026-12-18T00:00:00Z")
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// Refreshes `r-i1` while `meanwhile` changes its record during the fetch.
    fn refresh_during(home: &Home, meanwhile: impl FnOnce(&mut TaskMeta)) -> TaskMeta {
        let id = kitchn_core::TaskId::new("r-i1").unwrap_or_else(|e| unreachable!("{e}"));
        refresh_with(home, &id, |_, _| {
            home.update(&id, meanwhile)
                .unwrap_or_else(|e| unreachable!("{e}"));
            Ok(green())
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.load(&id).unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_pr_attached_during_a_refresh_does_not_take_the_old_ones_checks() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        cook(&home);
        let id = kitchn_core::TaskId::new("r-i1").unwrap_or_else(|e| unreachable!("{e}"));
        let closed = from_github(&pr("CLOSED", PASS), "2026-12-18T00:00:00Z")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let refused = refresh_with(&home, &id, |_, _| {
            home.update(&id, |m| m.pr = Some(99))
                .unwrap_or_else(|e| unreachable!("{e}"));
            Ok(closed)
        });
        assert!(refused.is_err());
        let back = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back.pr, Some(99));
        assert_eq!(back.extra_str("ci_state"), None);
        assert!(!saved_path(&home, &id).exists());
    }

    #[test]
    fn a_protection_made_during_a_ci_refresh_survives_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        cook(&home);
        let back = refresh_during(&home, |m| {
            m.extra
                .insert("protected_at".into(), "2026-12-18T00:00:01Z".into());
        });
        assert_eq!(back.extra_str("ci_state").as_deref(), Some("green"));
        assert_eq!(back.extra_str("ci_head").as_deref(), Some("d4349a69aa"));
        assert_eq!(
            back.extra_str("protected_at").as_deref(),
            Some("2026-12-18T00:00:01Z")
        );
    }

    #[test]
    fn a_release_or_relaunch_during_a_ci_refresh_survives_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        cook(&home);
        let back = refresh_during(&home, |m| {
            m.released_at = Some("2026-12-18T00:00:02Z".into());
        });
        assert_eq!(back.released_at.as_deref(), Some("2026-12-18T00:00:02Z"));
        // A fix round's relaunch saved a new pane meanwhile.
        let back = refresh_during(&home, |m| {
            m.block =
                Some(kitchn_core::BlockId::new("block:2").unwrap_or_else(|e| unreachable!("{e}")));
        });
        assert_eq!(
            back.block.as_ref().map(kitchn_core::BlockId::as_str),
            Some("block:2")
        );
        assert_eq!(back.extra_str("ci_state").as_deref(), Some("green"));
    }

    /// A sous-chef that keeps what it is told, or refuses it with `refuse`.
    #[derive(Default)]
    struct Told {
        refuse: Option<&'static str>,
        queued: Vec<(String, String)>,
        delivered: usize,
    }

    impl SousLine for Told {
        fn queue(&mut self, _: &TaskMeta, key: &Key, text: &str) -> anyhow::Result<bool> {
            if let Some(why) = self.refuse {
                anyhow::bail!(why);
            }
            self.queued.push((key.to_string(), text.to_owned()));
            Ok(true)
        }

        fn deliver(&mut self, _: &TaskMeta) -> anyhow::Result<()> {
            self.delivered += 1;
            Ok(())
        }
    }

    fn red() -> PrInfo {
        from_github(&pr("OPEN", FAIL), "x").unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn feed(home: &Home, id: &kitchn_core::TaskId) -> Vec<String> {
        kitchn_core::recent_activity(home, id, 50)
            .into_iter()
            .map(|a| a.text)
            .collect()
    }

    #[test]
    fn the_heartbeats_ci_save_keeps_a_protection_and_records_a_told_failure() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let stale = cook(&home);
        let mut told = Told::default();
        watch_with(
            &home,
            std::slice::from_ref(&stale),
            true,
            |m, _| {
                home.update(&m.id, |m| {
                    m.extra
                        .insert("protected_at".into(), "2026-12-18T00:00:01Z".into());
                })
                .unwrap_or_else(|e| unreachable!("{e}"));
                Some(red())
            },
            &mut told,
        );
        let back = home.load(&stale.id).unwrap_or_else(|e| unreachable!("{e}"));
        let queued = &told.queued;
        assert_eq!(queued.len(), 1);
        assert_eq!(
            queued.first().map(|(k, _)| k.as_str()),
            Some("ci-failed.r-i1@5@d4349a69aa")
        );
        assert!(queued.iter().all(|(_, t)| t.contains("CI failed on PR #5")));
        assert_eq!(told.delivered, 1);
        assert_eq!(back.extra_str("ci_state").as_deref(), Some("red"));
        assert_eq!(back.extra_str("ci_told").as_deref(), Some("d4349a69aa"));
        assert!(back.extra_str("protected_at").is_some());
        assert_eq!(feed(&home, &stale.id), ["CI failed on PR #5: tests"]);
        // A failure the sous-chef did not get stays untold.
        let (fresh, ()) = home
            .update(&stale.id, |m| {
                m.extra.remove("ci_told");
                m.extra.remove("ci_state");
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut refused = Told {
            refuse: Some("no sous-chef"),
            ..Told::default()
        };
        watch_with(
            &home,
            std::slice::from_ref(&fresh),
            true,
            |_, _| Some(red()),
            &mut refused,
        );
        let back = home.load(&stale.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back.extra_str("ci_state").as_deref(), Some("red"));
        assert!(back.extra_str("ci_told").is_none());
        assert_eq!(refused.delivered, 0);
    }

    /// A sous-chef that reads the task as a drain would when a line is
    /// queued: the CI head the record names then.
    struct Drains<'a> {
        home: &'a Home,
        heads: Vec<Option<String>>,
    }

    impl SousLine for Drains<'_> {
        fn queue(&mut self, meta: &TaskMeta, _: &Key, _: &str) -> anyhow::Result<bool> {
            self.heads
                .push(self.home.load(&meta.id)?.extra_str("ci_head"));
            Ok(true)
        }

        fn deliver(&mut self, _: &TaskMeta) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_ci_alert_is_queued_after_its_head_is_saved() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let stale = cook(&home);
        assert_eq!(stale.extra_str("ci_head"), None);
        let mut drains = Drains {
            home: &home,
            heads: Vec::new(),
        };
        watch_with(
            &home,
            std::slice::from_ref(&stale),
            true,
            |_, _| Some(red()),
            &mut drains,
        );
        assert_eq!(drains.heads, [Some("d4349a69aa".to_owned())]);
    }

    #[test]
    fn a_red_pr_swapped_out_during_the_fetch_tells_no_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let stale = cook(&home);
        let mut told = Told::default();
        // PR #5 is read red while the task is re-attached to PR #9.
        watch_with(
            &home,
            std::slice::from_ref(&stale),
            true,
            |m, _| {
                home.update(&m.id, |m| m.pr = Some(9))
                    .unwrap_or_else(|e| unreachable!("{e}"));
                Some(red())
            },
            &mut told,
        );
        let back = home.load(&stale.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(told.queued, [] as [(String, String); 0]);
        assert_eq!(told.delivered, 0);
        assert_eq!(feed(&home, &stale.id), [] as [String; 0]);
        assert_eq!(back.pr, Some(9));
        assert_eq!(back.extra_str("ci_state"), None);
        assert_eq!(back.extra_str("ci_told"), None);
        assert!(!saved_path(&home, &stale.id).exists());
    }

    #[test]
    fn checks_saved_meanwhile_on_the_same_pr_win_over_the_older_read() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let stale = cook(&home);
        let mut told = Told::default();
        // Detached and attached again to #5 (ci fields cleared), then a
        // refresh saved a newer head before this read is settled.
        watch_with(
            &home,
            std::slice::from_ref(&stale),
            true,
            |m, _| {
                home.update(&m.id, |m| {
                    m.extra.insert("ci_head".into(), "newer".into());
                    m.extra.insert("ci_state".into(), "green".into());
                })
                .unwrap_or_else(|e| unreachable!("{e}"));
                Some(red())
            },
            &mut told,
        );
        let back = home.load(&stale.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(told.queued, [] as [(String, String); 0]);
        assert_eq!(feed(&home, &stale.id), [] as [String; 0]);
        assert_eq!(back.extra_str("ci_head").as_deref(), Some("newer"));
        assert_eq!(back.extra_str("ci_state").as_deref(), Some("green"));
    }

    #[test]
    fn a_released_task_gets_no_ci_alert() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let stale = cook(&home);
        let mut told = Told::default();
        watch_with(
            &home,
            std::slice::from_ref(&stale),
            true,
            |m, _| {
                home.update(&m.id, |m| {
                    m.released_at = Some("2026-12-18T00:00:02Z".into());
                })
                .unwrap_or_else(|e| unreachable!("{e}"));
                Some(red())
            },
            &mut told,
        );
        assert_eq!(told.queued, [] as [(String, String); 0]);
        assert_eq!(feed(&home, &stale.id), [] as [String; 0]);
    }

    #[test]
    fn a_refresh_without_a_pr_or_an_answer_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = cook(&home);
        assert!(refresh_with(&home, &m.id, |_, _| anyhow::bail!("no answer")).is_err());
        let back = home.load(&m.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(back.extra_str("ci_state").is_none());
        home.update(&m.id, |m| m.pr = None)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(refresh_with(&home, &m.id, |_, _| Ok(green())).is_err());
    }

    #[test]
    fn checks_read_as_green_running_or_red() {
        assert_eq!(of(&pr("OPEN", PASS)), Verdict::Green);
        assert_eq!(
            of(&pr("OPEN", &format!("{PASS},{RUNNING}"))),
            Verdict::Running
        );
        assert_eq!(
            of(&pr(
                "OPEN",
                &format!("{PASS},{FAIL},{RUNNING},{STATUS_ERR}")
            )),
            Verdict::Red(vec![
                ("tests".into(), "https://x/1".into()),
                ("deploy".into(), "https://x/2".into())
            ])
        );
    }

    #[test]
    fn closed_prs_and_no_checks_settle() {
        assert_eq!(of(&pr("MERGED", FAIL)), Verdict::Closed);
        assert_eq!(of(&pr("OPEN", "")), Verdict::Green);
        assert!(verdict("not json").is_err());
    }

    #[test]
    fn github_is_asked_only_while_running_or_after_a_new_commit() {
        assert!(worth_asking(None, None, Some("abc"), None));
        assert!(worth_asking(
            Some("running"),
            Some("abc"),
            Some("abc"),
            Some(5)
        ));
        assert!(!worth_asking(
            Some("green"),
            Some("abc123"),
            Some("abc123"),
            Some(5)
        ));
        assert!(!worth_asking(
            Some("red"),
            Some("abc123"),
            Some("abc123"),
            Some(29)
        ));
        assert!(worth_asking(
            Some("red"),
            Some("abc123"),
            Some("def456"),
            Some(1)
        ));
        assert!(!worth_asking(
            Some("closed"),
            Some("abc"),
            Some("def"),
            Some(999)
        ));
        assert!(!worth_asking(Some("green"), Some("abc"), None, Some(10)));
    }

    #[test]
    fn settled_checks_are_looked_at_again_after_half_an_hour() {
        assert!(worth_asking(
            Some("green"),
            Some("abc"),
            Some("abc"),
            Some(30)
        ));
        assert!(worth_asking(Some("green"), Some("abc"), Some("abc"), None));
    }

    #[test]
    fn a_saved_pr_reads_for_the_board() {
        let json = format!(
            r#"{{"number":115,"title":"Coordinator board","url":"https://x/115","state":"OPEN","isDraft":false,"headRefOid":"82602d8c","reviewDecision":"CHANGES_REQUESTED","mergeable":"MERGEABLE","additions":120,"deletions":7,"changedFiles":9,"statusCheckRollup":[{PASS},{FAIL},{RUNNING}],"latestReviews":[{{"author":{{"login":"dana"}},"state":"CHANGES_REQUESTED"}}]}}"#
        );
        let p = from_github(&json, "t").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (p.number, p.state.as_str(), p.size),
            (115, "OPEN", (120, 7, 9))
        );
        assert_eq!((p.passed, p.running, p.failed.len()), (1, 1, 1));
        assert_eq!(
            p.reviews,
            [("dana".to_owned(), "CHANGES_REQUESTED".to_owned())]
        );
        let draft = from_github(r#"{"state":"OPEN","isDraft":true,"headRefOid":"a"}"#, "t")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(draft.state, "draft");
        assert!(from_github("{}", "t").is_err());
    }
}
