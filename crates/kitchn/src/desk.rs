//! The review desk: reviews of other people's pull requests, end to end.
//!
//! `kitchn expedite` reviews a change at its exact head. The desk adds what
//! an owner needs around it: a stacked change is reviewed against its
//! parent's head ([`stack`]); a change re-cut with the same patch keeps its
//! review ([`carried_from`]); a new head after a review is read again
//! against the earlier one, or against a head reviewed elsewhere
//! ([`since`]); several changes queue with a deadline and
//! start one or two at a time within the usage limits ([`queue`], [`due`]);
//! each brief carries the change's live state, since the reviewer has no
//! access to the code host ([`live`]);
//! a settled review is posted as the owner's own only on their yes
//! ([`post`]), and so are the replies to a review of the owner's own pull
//! request ([`crate::review::reply`]); and the heartbeat watches reviewed
//! changes ([`watch`]).

pub mod draft;
pub mod due;
pub mod live;
pub mod post;
pub mod queue;
pub mod since;
pub mod stack;
pub mod watch;

use std::fs;

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, MarkedDone, RexCli, TaskMeta, TaskState, output_path, state_of};
use serde::{Deserialize, Serialize};

use crate::ask::AnswerBy;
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
/// The head a second read starts from, when its caller named it (`--since`).
pub const SINCE: &str = "since";
/// The review a re-cut change's record carries over.
pub const CARRIED_FROM: &str = "carried_from";
/// The review posted from this record.
pub const POSTED: &str = "posted_review";
/// The change was merged or closed: `merged` or `closed`.
pub const CHANGE_ENDED: &str = "change_ended";
/// The owner's edit of a review's draft, in its task folder.
pub const DRAFT: &str = "draft.md";

/// A review kitchn posted for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posted {
    /// Its id on the code host.
    pub id: u64,
    /// Its page.
    pub url: String,
    /// When (UTC).
    pub at: String,
    /// The head it was posted at.
    pub head: String,
    /// The owner's question that approved it.
    pub q: u32,
}

/// The review posted from `meta`, if one was.
#[must_use]
pub fn posted(meta: &TaskMeta) -> Option<Posted> {
    meta.extra
        .get(POSTED)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// The review's text as it would be posted: the owner's edit when there is
/// one, else the reviewer's output.
///
/// # Errors
/// When neither can be read or the text is empty.
pub fn review_text(home: &Home, meta: &TaskMeta) -> Result<String> {
    let edited = home.task_dir(&meta.id).join(DRAFT);
    let path = if edited.is_file() {
        edited
    } else {
        output_path(home, meta)
    };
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

/// The latest review of change `number`, whatever its state.
///
/// # Errors
/// When the tasks folder cannot be listed.
pub fn latest_review(home: &Home, slug: &str, number: u64) -> Result<Option<TaskMeta>> {
    Ok(reviews_of(home, slug, number)?.pop())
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

/// The latest settled review of change `number` at exactly `head`.
///
/// # Errors
/// When the tasks folder cannot be listed.
pub fn review_at(
    home: &Home,
    rex: &RexCli,
    slug: &str,
    number: u64,
    head: &crate::change_head::CommitSha,
) -> Result<Option<TaskMeta>> {
    Ok(reviews_of(home, slug, number)?
        .into_iter()
        .rev()
        .find(|m| crate::expedite::reviews(m, slug, number, head) && settled(home, rex, m)))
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
/// and any edit are copied, it is marked done, and a posted review stays
/// posted (posting it again is refused).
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
    let edited = home.task_dir(&from.id).join(DRAFT);
    if edited.is_file() {
        kitchn_core::private::copy(&edited, dir.join(DRAFT))
            .with_context(|| format!("copying {}", edited.display()))?;
    }
    meta.extra
        .insert(CARRIED_FROM.into(), from.id.as_str().into());
    if let Some(p) = from.extra.get(POSTED) {
        meta.extra.insert(POSTED.into(), p.clone());
    }
    meta.done = Some(MarkedDone {
        at: kitchn_core::now_utc_millis(),
        why: format!("re-cut, review carries over from {}", from.id),
    });
    let _lock = home.lock()?;
    Ok(home.save(meta)?)
}

/// What the board adds to a review's line: carried over, stacked, posted,
/// ended, and its deadline's countdown.
#[must_use]
pub fn note(meta: &TaskMeta, now: u64) -> Vec<String> {
    let mut out = Vec::new();
    if meta.extra.contains_key(CARRIED_FROM) {
        out.push("re-cut, review carries over".to_owned());
    }
    if let Some(p) = meta.extra.get(PARENT).and_then(serde_json::Value::as_u64) {
        out.push(format!("on #{p}"));
    }
    if meta.extra.contains_key(PREVIOUS) || meta.extra.contains_key(SINCE) {
        out.push("second read".to_owned());
    }
    if let Some(p) = posted(meta) {
        out.push(format!("posted {}", p.id));
    }
    if let Some(ended) = meta.extra_str(CHANGE_ENDED) {
        out.push(ended);
    } else if let Some(head) = watch::offered_head(meta) {
        out.push(format!(
            "new commits ({}): second read?",
            head.get(..7).unwrap_or(&head)
        ));
    } else if let Some(due) = meta.extra.get(DUE).and_then(serde_json::Value::as_u64)
        && posted(meta).is_none()
    {
        out.push(due::countdown(due, now));
    }
    out
}

/// Question `only` (or the one open question) of the sous-chef `name`,
/// while it is open.
pub(crate) fn open_question(
    home: &Home,
    name: &str,
    only: Option<u32>,
) -> Option<kitchn_core::Question> {
    let sous = crate::sous::task_id(name).ok()?;
    let mut open: Vec<kitchn_core::Question> = kitchn_core::questions(home, &sous)
        .into_iter()
        .filter(kitchn_core::Question::is_open)
        .collect();
    match only {
        Some(n) => open.into_iter().find(|q| q.n == n),
        None if open.len() == 1 => open.pop(),
        None => None,
    }
}

/// Refuses to post on the answer to question `n` unless the owner gave it
/// themselves: what goes out is their own words, so it is never relayed.
pub(crate) fn owner_only(home: &Home, n: u32, by: AnswerBy) -> Result<()> {
    match by {
        AnswerBy::Owner => Ok(()),
        AnswerBy::OwnerInChat | AnswerBy::SousChef => bail!(
            "a post is never relayed: {} answers Q{n} on the board or in their own terminal; nothing posted",
            crate::ask::owner(home)
        ),
    }
}

/// Whether question `only` (or the one open question) of the sous-chef
/// `name` is the desk's (a post, a second-read offer or replies), with the
/// task it is about.
#[must_use]
pub fn answered(home: &Home, name: &str, only: Option<u32>) -> Option<(u32, kitchn_core::TaskId)> {
    post::answered(home, name, only)
        .or_else(|| watch::answered(home, name, only))
        .or_else(|| crate::review::reply::answered(home, name, only))
}

/// The numbers of the sous-chef `name`'s open desk questions.
#[must_use]
pub fn open_questions(home: &Home, name: &str) -> Vec<u32> {
    let Ok(sous) = crate::sous::task_id(name) else {
        return Vec::new();
    };
    kitchn_core::questions(home, &sous)
        .iter()
        .filter(|q| q.is_open())
        .filter(|q| answered(home, name, Some(q.n)).is_some())
        .map(|q| q.n)
        .collect()
}

/// Acts on the owner's answer to the desk's question `n` of the sous-chef
/// `name`, and says what came of it.
///
/// # Errors
/// When the question is no longer the desk's or its action fails.
pub fn answer(
    home: &Home,
    rex: &RexCli,
    name: &str,
    n: u32,
    text: &str,
    by: AnswerBy,
) -> Result<String> {
    if post::answered(home, name, Some(n)).is_some() {
        post::answer(home, name, n, text, by)
    } else if watch::answered(home, name, Some(n)).is_some() {
        watch::answer(home, rex, name, n, text, by.recorded())
    } else if crate::review::reply::answered(home, name, Some(n)).is_some() {
        crate::review::reply::answer(home, name, n, text, by)
    } else {
        bail!("Q{n} is not a review desk question")
    }
}

/// The option `text` picks among `options`: by its words (any case, a
/// final period dropped) or its number from 1.
///
/// # Errors
/// When it is none of them.
pub(crate) fn pick<'a>(text: &str, options: &'a [String]) -> Result<&'a str> {
    let said = text.trim().trim_end_matches('.').to_lowercase();
    let found = match said.parse::<usize>() {
        Ok(k) => k.checked_sub(1).and_then(|i| options.get(i)),
        Err(_) => options.iter().find(|o| o.to_lowercase() == said),
    };
    found.map(String::as_str).with_context(|| {
        format!(
            "answer one of {}, by its words or its number, not \"{}\"",
            options
                .iter()
                .zip(1..)
                .map(|(o, k)| format!("{k}) {o}"))
                .collect::<Vec<_>>()
                .join(", "),
            text.trim()
        )
    })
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
    fn the_board_calls_a_read_since_a_given_head_a_second_read() {
        assert_eq!(
            note(&meta(serde_json::json!({"since": "c0ffee1"})), 0),
            ["second read"]
        );
        let both = meta(serde_json::json!({"since": "c0ffee1", "previous": "shop-pr7-c0ffee1"}));
        assert_eq!(note(&both, 0), ["second read"], "once");
    }

    #[test]
    fn the_board_counts_down_to_the_deadline_until_posted() {
        let m = meta(serde_json::json!({"due": 7_200}));
        assert_eq!(note(&m, 0), ["due in 2h 0m"]);
        let posted = meta(serde_json::json!({"due": 7_200, "posted_review": {
            "id": 9, "url": "", "at": "t", "head": "h", "q": 1}}));
        assert_eq!(note(&posted, 0), ["posted 9"]);
        assert_eq!(note(&meta(serde_json::json!({})), 0), [] as [String; 0]);
    }

    #[test]
    fn options_are_picked_by_words_or_number() {
        let options = [
            post::POST.to_owned(),
            post::EDIT.to_owned(),
            post::SKIP.to_owned(),
        ];
        assert_eq!(pick("Post.", &options).ok(), Some("post"));
        assert_eq!(pick("3", &options).ok(), Some("don't post"));
        assert!(pick("4", &options).is_err());
        assert!(pick("0", &options).is_err());
        assert!(pick("yes please", &options).is_err());
    }

    #[test]
    fn a_review_s_text_is_the_owner_s_edit_when_there_is_one() {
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
        fs::write(dir.join(DRAFT), "Event: comment\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            review_text(&home, &m).ok().as_deref(),
            Some("Event: comment\n")
        );
        fs::write(dir.join(DRAFT), " \n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(review_text(&home, &m).is_err(), "an emptied edit");
    }
}
