//! The heartbeat's watch on reviewed changes: new commits after a settled
//! review offer a second read on the board (unless the change was only
//! re-cut, whose review then carries over); a merge or a close settles the
//! change's reviews.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Asking, Home, MarkedDone, Pick, RexCli, Role, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use super::CHANGE_ENDED;
use crate::change_head::{ChangeHead, ChangeState};
use crate::expedite::{StartOpts, Started};
use crate::github_status::{Tick, on_github};
use crate::repo::Repo;
use crate::util::now_utc;

/// The answer that starts a second read.
pub const SECOND_READ: &str = "second read";
/// The answer that leaves it.
pub const NOT_NOW: &str = "not now";

/// The record's field naming the open second-read offer.
const OFFER: &str = "second_read_offer";

/// A second read kitchn offered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Offer {
    /// The project whose sous-chef keeps the question.
    project: String,
    /// The question's number there.
    q: u32,
    /// The new head it offers to read.
    head: String,
}

fn offer_of(meta: &TaskMeta) -> Option<Offer> {
    meta.extra
        .get(OFFER)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// The new head a second read was offered for, if one was.
#[must_use]
pub fn offered_head(meta: &TaskMeta) -> Option<String> {
    offer_of(meta).map(|o| o.head)
}

/// Offers the owner a second read of `meta`'s change at `head`, once per
/// head: an offer already made for that head is kept. Returns the
/// question's number.
///
/// # Errors
/// When the question or the record cannot be written.
pub fn offer(home: &Home, meta: &TaskMeta, head: &str) -> Result<u32> {
    let project = crate::workspace::project_of(home, &meta.root);
    let sous = crate::sous::task_id(&project)?;
    let number = meta.pr.context("the review names no change")?;
    let old = meta.extra_str("head").unwrap_or_default();
    let short = |h: &str| h.get(..7).unwrap_or(h).to_owned();
    let text = format!(
        "#{number} of {} has new commits since its review at {} (now at {}). Read it again? A second read checks each earlier point (fixed, still open or disputed) and what is new.",
        meta.repo,
        short(&old),
        short(head)
    );
    let options = [SECOND_READ.to_owned(), NOT_NOW.to_owned()];
    let lock = home.lock()?;
    let current = home.load(&meta.id)?;
    if let Some(o) = offer_of(&current)
        && o.head == head
    {
        return Ok(o.q);
    }
    let q = kitchn_core::record_question_held(
        home,
        &lock,
        &sous,
        Asking {
            why: None,
            notes: &[],
            text: &text,
            options: &options,
            recommended: Some(1),
            action: Some(AskAction::Decision),
            about: Some(meta.id.as_str()),
            incident: None,
        },
        &now_utc(),
    )?;
    let offer = serde_json::to_value(Offer {
        project,
        q: q.n,
        head: head.to_owned(),
    })?;
    home.update_held(&lock, &meta.id, |m| {
        m.extra.insert(OFFER.into(), offer);
    })?;
    Ok(q.n)
}

/// The second-read question `only` (or the one open question) of the
/// sous-chef `name`, with the review it is about.
#[must_use]
pub fn answered(home: &Home, name: &str, only: Option<u32>) -> Option<(u32, TaskId)> {
    let sous = crate::sous::task_id(name).ok()?;
    let open: Vec<kitchn_core::Question> = kitchn_core::questions(home, &sous)
        .into_iter()
        .filter(kitchn_core::Question::is_open)
        .collect();
    let q = match only {
        Some(n) => open.iter().find(|q| q.n == n)?,
        None if open.len() == 1 => open.first()?,
        None => return None,
    };
    if q.action != Some(AskAction::Decision) {
        return None;
    }
    let task = TaskId::new(q.about.as_deref()?).ok()?;
    let meta = home.load(&task).ok()?;
    let o = offer_of(&meta)?;
    (o.q == q.n && o.project == name).then_some((q.n, task))
}

/// Closes offer `n` with `note` from `by`.
fn close(home: &Home, name: &str, n: u32, note: &str, by: &str) -> Result<()> {
    let sous = crate::sous::task_id(name)?;
    let held = home.lock()?;
    let ns = kitchn_core::claim_answer(home, &held, &sous, Pick::One(n), note, by, &now_utc())?;
    kitchn_core::answer_delivered(home, &held, &sous, &ns)?;
    Ok(())
}

/// Acts on the owner's answer to second-read offer `n`: "second read"
/// starts it; "not now" closes the offer. Says what came of it.
///
/// # Errors
/// When the answer is neither, or the review does not start (answering
/// again retries it).
pub fn answer(
    home: &Home,
    rex: &RexCli,
    name: &str,
    n: u32,
    text: &str,
    by: &str,
) -> Result<String> {
    let (_, task) = answered(home, name, Some(n))
        .with_context(|| format!("Q{n} is not an open offer of a second read"))?;
    let sous = crate::sous::task_id(name)?;
    let q = kitchn_core::questions_checked(home, &sous)?
        .into_iter()
        .find(|q| q.n == n)
        .with_context(|| format!("{name}'s sous-chef has no question {n}"))?;
    let meta = home.load(&task)?;
    match super::pick(text, &q.options)? {
        SECOND_READ => {
            {
                let held = home.lock()?;
                kitchn_core::claim_answer(home, &held, &sous, Pick::One(n), text, by, &now_utc())?;
            }
            let repo = Repo::resolve(&meta.root)?;
            let number = meta.pr.context("the review names no change")?;
            let opts = StartOpts {
                due: meta
                    .extra
                    .get(super::DUE)
                    .and_then(serde_json::Value::as_u64),
                ..StartOpts::default()
            };
            let started =
                crate::expedite::start(home, rex, &repo, number, &opts).with_context(|| {
                    format!("Q{n}: not started; answer {SECOND_READ} again to retry")
                })?;
            let held = home.lock()?;
            kitchn_core::answer_delivered(home, &held, &sous, &[n])?;
            Ok(match started {
                Started::Launched(id) => format!("second read of #{number} started: {id}"),
                Started::Carried { id, from } => {
                    format!("#{number} was re-cut: {from}'s review carries over as {id}")
                }
            })
        }
        NOT_NOW => {
            close(home, name, n, text, by)?;
            Ok("no second read".to_owned())
        }
        other => bail!("Q{n} has no option {other:?}"),
    }
}

/// Withdraws `meta`'s open second-read offer, if any, as `why`.
fn withdraw(home: &Home, meta: &TaskMeta, why: &str) -> Result<()> {
    let Some(o) = offer_of(meta) else {
        return Ok(());
    };
    if answered(home, &o.project, Some(o.q)).is_none() {
        return Ok(());
    }
    close(
        home,
        &o.project,
        o.q,
        &format!("withdrawn: {why}"),
        "kitchn",
    )
}

/// What the watch does about one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing changed that matters.
    Nothing,
    /// It was merged or closed: settle its reviews.
    Ended(ChangeState),
    /// Its head moved past the latest settled review.
    Moved(String),
}

/// What the watch does about a change whose latest review is `latest`
/// (settled or not), now that the code host reports it `state` at `head`.
#[must_use]
pub fn step(latest: &TaskMeta, settled: bool, state: ChangeState, head: &str) -> Step {
    match state {
        ChangeState::Merged | ChangeState::Closed => Step::Ended(state),
        ChangeState::Open => {
            if !settled
                || latest.extra_str("head").as_deref() == Some(head)
                || offered_head(latest).as_deref() == Some(head)
            {
                Step::Nothing
            } else {
                Step::Moved(head.to_owned())
            }
        }
    }
}

/// The open review records, grouped by change: (repository, number) to
/// its records, oldest first. Changes already ended are left out.
fn watched(open: &[TaskMeta]) -> BTreeMap<(String, u64), Vec<TaskMeta>> {
    let mut by: BTreeMap<(String, u64), Vec<TaskMeta>> = BTreeMap::new();
    for m in open.iter().filter(|m| m.role == Role::Expediter) {
        if let Some(n) = m.pr {
            by.entry((m.repo.clone(), n)).or_default().push(m.clone());
        }
    }
    by.retain(|_, all| {
        all.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        !all.iter().any(|m| m.extra.contains_key(CHANGE_ENDED))
    });
    by
}

/// Settles every review of an ended change.
fn settle(home: &Home, all: &[TaskMeta], state: ChangeState) -> Result<()> {
    for m in all {
        super::post::withdraw(
            home,
            m,
            &format!("#{} is {state}", m.pr.unwrap_or_default()),
        )?;
        withdraw(
            home,
            m,
            &format!("#{} is {state}", m.pr.unwrap_or_default()),
        )?;
        let (saved, ()) = home.update(&m.id, |r| {
            r.extra
                .insert(CHANGE_ENDED.into(), state.to_string().into());
            if r.done.is_none() {
                r.done = Some(MarkedDone {
                    at: kitchn_core::now_utc_millis(),
                    why: format!("#{} is {state}", r.pr.unwrap_or_default()),
                });
            }
        })?;
        crate::activity::note(
            home,
            &saved,
            kitchn_core::ActivityKind::Event,
            &format!(
                "#{} is {state}: review settled",
                saved.pr.unwrap_or_default()
            ),
        );
    }
    Ok(())
}

/// A new head on a reviewed change: carried over when only re-cut, else a
/// second read is offered.
fn moved(
    home: &Home,
    rex: &RexCli,
    repo: &Repo,
    latest: &TaskMeta,
    change: &ChangeHead,
) -> Result<String> {
    let prepared = crate::expedite::prepare(repo, change)?;
    let id = crate::expedite::task_id(&repo.name, change.number, &change.head)?;
    if crate::expedite::load_review(home, &id)?.is_none() {
        let due = latest
            .extra
            .get(super::DUE)
            .and_then(serde_json::Value::as_u64);
        let carried =
            crate::expedite::carry_over(home, rex, repo, change, &prepared, latest.agent, due)?;
        if let Some(Started::Carried { id, .. }) = carried {
            return Ok(format!(
                "#{} re-cut with the same patch: review carries over as {id}",
                change.number
            ));
        }
    }
    let q = offer(home, latest, change.head.as_str())?;
    Ok(format!(
        "#{} has new commits: second read offered as Q{q}",
        change.number
    ))
}

/// The heartbeat's pass: each reviewed change still watched is looked at
/// once, GitHub's in `tick`; a failure on one is reported and the rest go
/// on. With `confirm` false it only says what it would do.
pub fn heartbeat(home: &Home, rex: &RexCli, confirm: bool, tick: &Tick) {
    let open = match home.open_tasks() {
        Ok((open, _)) => open,
        Err(e) => {
            eprintln!("kitchn heartbeat: review desk: {e}");
            return;
        }
    };
    let mut repos: BTreeMap<PathBuf, Option<Repo>> = BTreeMap::new();
    for ((slug, number), all) in watched(&open) {
        let Some(latest) = all.last() else {
            continue;
        };
        let repo = repos
            .entry(latest.root.clone())
            .or_insert_with(|| Repo::resolve(&latest.root).ok());
        let Some(repo) = repo.as_ref().filter(|r| r.slug == slug) else {
            continue;
        };
        if let Err(e) = watch_one(home, rex, repo, number, &all, confirm, tick) {
            eprintln!("kitchn heartbeat: review of {slug} #{number}: {e}");
        }
    }
}

fn watch_one(
    home: &Home,
    rex: &RexCli,
    repo: &Repo,
    number: u64,
    all: &[TaskMeta],
    confirm: bool,
    tick: &Tick,
) -> Result<()> {
    let latest = all.last().context("no review")?;
    let settled = super::settled(home, rex, latest);
    let step = if on_github(&repo.slug) {
        // Not in the copy: opened since, or GitHub did not answer (said once
        // for the repository). The next tick looks again.
        let Some(pull) = tick.status(&repo.slug).and_then(|s| s.pull(number)) else {
            return Ok(());
        };
        step(
            latest,
            settled,
            ChangeState::of_github(&pull.change.state)?,
            &pull.change.head,
        )
    } else {
        let change = repo.host.change_head(number)?;
        step(latest, settled, change.state, change.head.as_str())
    };
    match step {
        Step::Nothing => Ok(()),
        Step::Ended(state) if !confirm => {
            println!("would settle the reviews of #{number}: it is {state}");
            Ok(())
        }
        Step::Ended(state) => settle(home, all, state),
        Step::Moved(head) if !confirm => {
            println!("would offer a second read of #{number} at {head}");
            Ok(())
        }
        Step::Moved(_) => {
            // Its text and exact head, for the review: once per move.
            let change = repo.host.change_head(number)?;
            let said = moved(home, rex, repo, latest, &change)?;
            crate::activity::note(home, latest, kitchn_core::ActivityKind::Event, &said);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(head: &str, extra: serde_json::Value) -> TaskMeta {
        let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "shop-pr7-abcdef0", "role": "expediter", "repo": "acme/shop",
            "root": "/r", "agent": "codex", "pr": 7, "created_at": "2026-12-21T10:00:00Z",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        m.extra.insert("head".into(), head.into());
        if let serde_json::Value::Object(map) = extra {
            m.extra.extend(map);
        }
        m
    }

    #[test]
    fn new_commits_after_a_settled_review_are_offered_once() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let m = review(&a, serde_json::json!({}));
        assert_eq!(step(&m, true, ChangeState::Open, &a), Step::Nothing);
        assert_eq!(
            step(&m, true, ChangeState::Open, &b),
            Step::Moved(b.clone())
        );
        assert_eq!(
            step(&m, false, ChangeState::Open, &b),
            Step::Nothing,
            "a review still running is not read again"
        );
        let offered = review(
            &a,
            serde_json::json!({"second_read_offer": {"project": "shop", "q": 3, "head": b}}),
        );
        assert_eq!(step(&offered, true, ChangeState::Open, &b), Step::Nothing);
        assert_eq!(offered_head(&offered), Some(b));
    }

    #[test]
    fn a_merge_or_close_ends_the_watch_whatever_the_review_s_state() {
        let a = "a".repeat(40);
        let m = review(&a, serde_json::json!({}));
        assert_eq!(
            step(&m, false, ChangeState::Merged, &a),
            Step::Ended(ChangeState::Merged)
        );
        assert_eq!(
            step(&m, true, ChangeState::Closed, &a),
            Step::Ended(ChangeState::Closed)
        );
    }

    #[test]
    fn ended_changes_and_other_roles_are_not_watched() {
        let a = "a".repeat(40);
        let mut cook = review(&a, serde_json::json!({}));
        cook.role = Role::Cook;
        let ended = review(&a, serde_json::json!({"change_ended": "merged"}));
        let mut other = review(&a, serde_json::json!({}));
        other.pr = Some(8);
        let w = watched(&[cook, ended, other]);
        assert_eq!(
            w.keys().cloned().collect::<Vec<_>>(),
            [("acme/shop".to_owned(), 8)]
        );
    }
}
