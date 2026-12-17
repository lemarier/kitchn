//! Watches the checks of each cook's pull request and tells the sous-chef when
//! they fail, so it can have the cook fix them.
//!
//! Sparing with GitHub: one `gh pr view` per pull request per heartbeat, and
//! only while its checks run or after the branch moved. Settled checks (green or
//! red) on a commit are not asked about again; merged and closed pull requests
//! never are. Logs are left to the cook (`gh run view --log-failed`).

use std::path::{Path, PathBuf};
use std::process::Command;

use kitchn_core::{ActivityKind, Home, Role, TaskMeta};
use serde::Deserialize;

use crate::activity::note;
use crate::util::now_utc;

/// The pull request's state and checks, as `gh pr view --json` gives them.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrView {
    state: String,
    head_ref_oid: String,
    #[serde(default)]
    status_check_rollup: Vec<Check>,
}

/// One check: a GitHub Actions job (`CheckRun`) or a commit status.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Check {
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

/// Reads `gh pr view --json state,headRefOid,statusCheckRollup` output: the
/// head it is about and its verdict.
///
/// # Errors
/// When the output is not that JSON.
pub fn verdict(json: &str) -> serde_json::Result<(String, Verdict)> {
    let pr: PrView = serde_json::from_str(json)?;
    if pr.state != "OPEN" {
        return Ok((pr.head_ref_oid, Verdict::Closed));
    }
    let failed: Vec<(String, String)> = pr
        .status_check_rollup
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
        .collect();
    let running = pr
        .status_check_rollup
        .iter()
        .any(|c| match (&c.status, &c.state) {
            (Some(status), _) => status != "COMPLETED",
            (None, Some(state)) => matches!(state.as_str(), "PENDING" | "EXPECTED"),
            (None, None) => false,
        });
    let v = if !failed.is_empty() {
        Verdict::Red(failed)
    } else if running {
        Verdict::Running
    } else {
        Verdict::Green
    };
    Ok((pr.head_ref_oid, v))
}

/// Whether to ask GitHub this round: not for closed pull requests, not for
/// settled checks on the commit the branch is still at.
#[must_use]
pub fn worth_asking(
    last_state: Option<&str>,
    last_head: Option<&str>,
    local_head: Option<&str>,
) -> bool {
    match last_state {
        Some("closed") => false,
        Some("green" | "red") => match (last_head, local_head) {
            // The branch moved since: there may be a new run.
            (Some(seen), Some(now)) => !now.starts_with(seen) && !seen.starts_with(now),
            _ => false,
        },
        _ => true,
    }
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
        "kitchn: CI failed on PR #{pr} ({}, {}) at {short}: {list} | Have the cook fix it: kitchn tell {} \"CI failed on PR #{pr} at {short}: {list}. Read the logs with gh run view --log-failed, fix it, run the matching checks locally, push, then ping.\" If its tab is closed, use kitchn reopen {} --say \"…\" instead. Pushing still needs David's approval unless the journal already gives it.",
        meta.id,
        meta.branch.as_deref().unwrap_or("?"),
        meta.id,
        meta.id
    )
}

fn local_head(worktree: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn gh_for(home: &Home, meta: &TaskMeta) -> PathBuf {
    let project = meta
        .root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    crate::account::wrapper_dir(home, project)
        .ok()
        .flatten()
        .map_or_else(|| PathBuf::from("gh"), |d| d.join("gh"))
}

/// One heartbeat's look at every cook's pull request.
pub fn watch(home: &Home, open: &[TaskMeta], confirm: bool) {
    for meta in open.iter().filter(|m| m.role == Role::Cook) {
        let Some(pr) = meta.pr else { continue };
        let local = meta.worktree.as_deref().and_then(local_head);
        if !worth_asking(
            meta.extra_str("ci_state").as_deref(),
            meta.extra_str("ci_head").as_deref(),
            local.as_deref(),
        ) {
            continue;
        }
        let out = Command::new(gh_for(home, meta))
            .args([
                "pr",
                "view",
                &pr.to_string(),
                "-R",
                &meta.repo,
                "--json",
                "state,headRefOid,statusCheckRollup",
            ])
            .output();
        let Some((head, v)) = out
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| verdict(&String::from_utf8_lossy(&o.stdout)).ok())
        else {
            continue;
        };
        let told = meta.extra_str("ci_told").is_some_and(|t| t == head);
        let was = meta.extra_str("ci_state");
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
        // Reread: the heartbeat may have saved the task since `open` was read.
        let Ok(mut fresh) = home.load(&meta.id) else {
            continue;
        };
        fresh.extra.insert("ci_state".into(), v.word().into());
        fresh.extra.insert("ci_head".into(), head.clone().into());
        fresh.extra.insert("ci_checked_at".into(), now_utc().into());
        match &v {
            Verdict::Red(failed) if !told => {
                let names: Vec<&str> = failed.iter().map(|(n, _)| n.as_str()).collect();
                note(
                    home,
                    meta,
                    ActivityKind::Guard,
                    &format!("CI failed on PR #{pr}: {}", names.join(", ")),
                );
                match crate::sous::tell(&meta.root, &failure_message(meta, pr, &head, failed)) {
                    Ok(()) => {
                        fresh.extra.insert("ci_told".into(), head.clone().into());
                    }
                    Err(e) => eprintln!(
                        "kitchn heartbeat: {}: the sous-chef did not get the CI failure: {e}",
                        meta.id
                    ),
                }
            }
            Verdict::Green if was.as_deref() == Some("red") => {
                note(
                    home,
                    meta,
                    ActivityKind::Event,
                    &format!("CI green again on PR #{pr}"),
                );
            }
            _ => {}
        }
        if let Err(e) = home.save(&fresh) {
            eprintln!("kitchn heartbeat: {}: {e}", meta.id);
        }
    }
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
        assert!(worth_asking(None, None, Some("abc")));
        assert!(worth_asking(Some("running"), Some("abc"), Some("abc")));
        assert!(!worth_asking(Some("green"), Some("abc123"), Some("abc123")));
        assert!(!worth_asking(Some("red"), Some("abc123"), Some("abc123")));
        assert!(worth_asking(Some("red"), Some("abc123"), Some("def456")));
        assert!(!worth_asking(Some("closed"), Some("abc"), Some("def")));
        assert!(!worth_asking(Some("green"), Some("abc"), None));
    }
}
