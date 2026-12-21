//! The review desk: reviews of other people's pull requests, end to end.
//!
//! `kitchn expedite` reviews a change at its exact head. The desk adds what
//! an owner needs around it: a stacked change is reviewed against its
//! parent's head ([`stack`]); a change re-cut with the same patch keeps its
//! review ([`carried_from`]); a new head after a review is read again
//! against the earlier one; and several changes queue with a deadline and
//! start one or two at a time within the usage limits ([`queue`], [`due`]).

pub mod due;
pub mod queue;
pub mod stack;

use std::fs;

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, MarkedDone, RexCli, TaskMeta, TaskState, output_path, state_of};

use crate::change_head::ChangeHead;
use crate::expedite::Prepared;
use crate::repo::Repo;

/// The record's field naming the change a review's change is stacked on.
pub const PARENT: &str = "parent";
/// The parent's head the review was against.
pub const PARENT_HEAD: &str = "parent_head";
/// `git patch-id --stable` of the reviewed diff.
pub const PATCH_ID: &str = "patch_id";
/// When the owner needs the review, in seconds since 1970.
pub const DUE: &str = "due";
/// The review a second read reads again.
pub const PREVIOUS: &str = "previous";
/// The review a re-cut change's record carries over.
pub const CARRIED_FROM: &str = "carried_from";

/// The review's text: the reviewer's output.
///
/// # Errors
/// When it cannot be read or is empty.
pub fn review_text(home: &Home, meta: &TaskMeta) -> Result<String> {
    let path = output_path(home, meta);
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    if text.trim().is_empty() {
        bail!("{} is empty: {} has no review", path.display(), meta.id);
    }
    Ok(text)
}

/// Whether `meta`'s review is settled with a result.
fn settled(home: &Home, rex: &RexCli, meta: &TaskMeta) -> bool {
    matches!(state_of(home, meta, rex), Ok(TaskState::Done))
        && fs::read_to_string(output_path(home, meta)).is_ok_and(|t| !t.trim().is_empty())
}

/// Every review record of change `number` in `slug`, oldest first; records
/// that cannot be read are skipped.
///
/// # Errors
/// When the tasks folder cannot be listed.
pub fn reviews_of(home: &Home, slug: &str, number: u64) -> Result<Vec<TaskMeta>> {
    let mut all: Vec<TaskMeta> = home
        .task_ids()?
        .iter()
        .filter_map(|id| home.load(id).ok())
        .filter(|m| crate::expedite::reviews_change(m, slug, number))
        .collect();
    all.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(all)
}

/// The latest settled review of change `number` at another head than
/// `head`: what a second read reads again.
///
/// # Errors
/// When the tasks folder cannot be listed.
pub fn previous_review(
    home: &Home,
    rex: &RexCli,
    slug: &str,
    number: u64,
    head: &crate::change_head::CommitSha,
) -> Result<Option<TaskMeta>> {
    Ok(reviews_of(home, slug, number)?
        .into_iter()
        .rev()
        .find(|m| m.extra_str("head").as_deref() != Some(head.as_str()) && settled(home, rex, m)))
}

/// A settled review of the same patch at an earlier head of the same
/// change: `change` was re-cut (rebased, or moved off its parent onto the
/// default branch) without changing what it does. Never another change's
/// review: the same patch in another pull request has its own context and
/// is read again.
///
/// # Errors
/// When the tasks folder cannot be listed.
pub fn carried_from(
    home: &Home,
    rex: &RexCli,
    repo: &Repo,
    change: &ChangeHead,
    prepared: &Prepared,
) -> Result<Option<TaskMeta>> {
    let Some(patch) = &prepared.patch_id else {
        return Ok(None);
    };
    let mut same: Vec<TaskMeta> = home
        .task_ids()?
        .iter()
        .filter_map(|id| home.load(id).ok())
        .filter(|m| {
            crate::expedite::reviews_change(m, &repo.slug, change.number)
                && m.extra_str(PATCH_ID).as_deref() == Some(patch.as_str())
                && m.extra_str("head").as_deref() != Some(change.head.as_str())
        })
        .filter(|m| settled(home, rex, m))
        .collect();
    same.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(same.pop())
}

/// Saves `meta`, the review record of a re-cut change's new head, as
/// carrying `from` (an earlier head of the same change) over: its result
/// is copied and it is marked done.
///
/// # Errors
/// When `from` reviews another change (nothing is written then), a file
/// cannot be copied or the record cannot be saved.
pub fn carry(home: &Home, from: &TaskMeta, meta: &mut TaskMeta) -> Result<()> {
    if from.pr != meta.pr || from.repo != meta.repo {
        bail!(
            "{} reviews another change: its review does not carry over",
            from.id
        );
    }
    let dir = home.task_dir(&meta.id);
    kitchn_core::private::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let out = output_path(home, meta);
    kitchn_core::private::copy(output_path(home, from), &out)
        .with_context(|| format!("copying {}'s review", from.id))?;
    meta.extra
        .insert(CARRIED_FROM.into(), from.id.as_str().into());
    meta.done = Some(MarkedDone {
        at: kitchn_core::now_utc_millis(),
        why: format!("re-cut, review carries over from {}", from.id),
    });
    let _lock = home.lock()?;
    Ok(home.save(meta)?)
}

/// What the board adds to a review's line: carried over, stacked, a second
/// read, and its deadline's countdown.
#[must_use]
pub fn note(meta: &TaskMeta, now: u64) -> Vec<String> {
    let mut out = Vec::new();
    if meta.extra.contains_key(CARRIED_FROM) {
        out.push("re-cut, review carries over".to_owned());
    }
    if let Some(p) = meta.extra.get(PARENT).and_then(serde_json::Value::as_u64) {
        out.push(format!("on #{p}"));
    }
    if meta.extra.contains_key(PREVIOUS) {
        out.push("second read".to_owned());
    }
    if let Some(due) = meta.extra.get(DUE).and_then(serde_json::Value::as_u64) {
        out.push(due::countdown(due, now));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(extra: serde_json::Value) -> TaskMeta {
        let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-pr7-abcdef0", "role": "expediter", "repo": "acme/shop",
            "root": "/r", "agent": "codex", "pr": 7,
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        if let serde_json::Value::Object(map) = extra {
            m.extra.extend(map);
        }
        m
    }

    #[test]
    fn a_refused_carry_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut from = meta(serde_json::json!({}));
        from.id =
            kitchn_core::TaskId::new("shop-pr8-1234567").unwrap_or_else(|e| unreachable!("{e}"));
        from.pr = Some(8);
        let dir = home.task_dir(&from.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(output_path(&home, &from), "Verdict: approve\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut m = meta(serde_json::json!({}));
        let before = m.clone();
        assert!(carry(&home, &from, &mut m).is_err(), "another change");
        assert_eq!(m.extra, before.extra, "the record is untouched");
        assert!(m.done.is_none());
        assert!(!home.task_dir(&m.id).exists(), "nothing written");
    }

    #[test]
    fn the_board_says_a_re_cut_review_carries_over() {
        let m = meta(serde_json::json!({"carried_from": "shop-pr7-1234567", "parent": 6}));
        assert_eq!(note(&m, 0), ["re-cut, review carries over", "on #6"]);
    }

    #[test]
    fn the_board_counts_down_to_the_deadline() {
        let m = meta(serde_json::json!({"due": 7_200}));
        assert_eq!(note(&m, 0), ["due in 2h 0m"]);
        assert!(note(&meta(serde_json::json!({})), 0).is_empty());
    }

    #[test]
    fn a_review_s_text_is_the_reviewer_s_output() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = meta(serde_json::json!({}));
        assert!(review_text(&home, &m).is_err(), "no review yet");
        let dir = home.task_dir(&m.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(output_path(&home, &m), "Verdict: approve\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            review_text(&home, &m).ok().as_deref(),
            Some("Verdict: approve\n")
        );
        fs::write(output_path(&home, &m), " \n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(review_text(&home, &m).is_err(), "an empty review");
    }
}
