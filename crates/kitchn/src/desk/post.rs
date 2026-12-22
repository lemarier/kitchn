//! Posting a settled review as the owner's own, only on their yes.
//!
//! `kitchn expedite --post <n>` puts the draft on the board as a question
//! of the project's sous-chef: its event, body and inline comments, with
//! the options post, edit and don't post. kitchn records which question it
//! asked on the review's record ([`REQUEST`]); only an answer to that very
//! question, from the owner, acts. "post" posts the draft once, as one
//! review with inline comments, through the code host's CLI, and only while
//! the change's head is still the reviewed one; "edit" writes the draft
//! where the owner can change it; "don't post" closes the question. A
//! posted review's id is kept, and posting twice is refused.
//!
//! A post is an external effect whose outcome can be unknown: `gh` fails
//! after GitHub took it, or kitchn stops mid-call. The record then keeps
//! [`POSTING`], and nothing posts again blindly: kitchn first looks for the
//! review on the pull request by the marker its body carries. Found, it is
//! recorded as posted; not found, the post is marked uncertain and the
//! owner is asked again with what kitchn saw.

use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Asking, Home, Pick, TaskId, TaskMeta, TaskState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::draft::{self, Draft};
use super::{DRAFT, POSTED, Posted, posted, review_text};
use crate::ask::AnswerBy;
use crate::change_head::ChangeState;
use crate::code_host::CodeHost;
use crate::repo::Repo;
use crate::util::now_utc;

/// The answer that posts the draft.
pub const POST: &str = "post";
/// The answer that writes the draft out for the owner to change.
pub const EDIT: &str = "edit";
/// The answer that posts nothing.
pub const SKIP: &str = "don't post";

/// The record's field naming the open post question.
const REQUEST: &str = "post_request";
/// Set while a post is under way: a post cut short leaves it, and its
/// outcome is then unknown.
const POSTING: &str = "posting_at";
/// When the owner answered don't post.
const DECLINED: &str = "post_declined_at";
/// A post whose outcome kitchn could not establish: when and why.
const UNCERTAIN: &str = "post_uncertain";

/// The HTML comment a review's body ends with, naming its record, so
/// kitchn can find the review on the pull request again.
fn marker(task: &TaskId) -> String {
    format!("<!-- kitchn-review {task} -->")
}

/// The question kitchn asked to post a review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Request {
    /// The project whose sous-chef keeps the question.
    project: String,
    /// The question's number there.
    q: u32,
    /// The head the review is of.
    head: String,
    /// The review as it would be posted.
    payload: Value,
    /// What kitchn saw of an earlier post whose outcome is unknown; the
    /// question then asks to post again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uncertain: Option<String>,
}

fn request_of(meta: &TaskMeta) -> Option<Request> {
    meta.extra
        .get(REQUEST)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// The question's text: what is posted where, the draft itself, and what
/// kitchn saw of an earlier post whose outcome is unknown.
fn question_text(
    slug: &str,
    number: u64,
    head: &str,
    draft: &Draft,
    uncertain: Option<&str>,
) -> String {
    let short = head.get(..7).unwrap_or(head);
    let ask = match uncertain {
        Some(why) => format!(
            "An earlier post of this review may not have gone out: {why}. GitHub shows no review of #{number} at {short} carrying its marker. Post it again as your own?"
        ),
        None => format!("Post your review of {slug} #{number} at {short} as your own?"),
    };
    format!(
        "{ask}\n\n{}\nIt goes out as one review with these inline comments, and only while #{number} is still at {short}. Answer {POST}, {EDIT} (kitchn writes the draft for you to change, then asks again) or {SKIP}.",
        draft.shown()
    )
}

/// `kitchn expedite --post <n>`: asks the owner, on the board, to post the
/// settled review of change `number` at its live head.
///
/// # Errors
/// When a worker asks, the change has no settled review at its live head,
/// it was posted already, its code host cannot post reviews, or a question
/// is already open.
pub fn run_post(dir: &Path, picked: Option<&str>, number: u64) -> Result<()> {
    let home = Home::from_env()?;
    let rex = kitchn_core::RexCli::from_env();
    let caller = std::env::var("KR_TASK").ok();
    if let crate::memory::Caller::Worker(m) = crate::memory::Caller::of(&home, caller.as_deref())? {
        bail!(
            "{} is a worker: only the owner or the sous-chef asks to post a review",
            m.id
        );
    }
    let repo = Repo::resolve(dir)?;
    crate::expedite::same_repo(&repo.host.repo(), picked)?;
    if !matches!(repo.host, CodeHost::GitHub { .. }) {
        bail!(
            "posting a review is supported on GitHub only; {} is not: nothing asked",
            repo.host.describe()
        );
    }
    let change = repo.host.change_head(number)?;
    crate::expedite::require_open(&change)?;
    let meta = super::latest_review(&home, &repo.slug, number)?
        .with_context(|| format!("#{number} has no review yet: kitchn expedite {number} first"))?;
    let state = kitchn_core::state_of(&home, &meta, &rex)?;
    if state != TaskState::Done {
        bail!("the review {} is {state}: wait for it to settle", meta.id);
    }
    let reviewed = meta.extra_str("head").unwrap_or_default();
    if reviewed != change.head.as_str() {
        bail!(
            "#{number} moved from {} to {} since its review: nothing asked; kitchn expedite {number} reads it again",
            reviewed.get(..7).unwrap_or(&reviewed),
            change.head.short()
        );
    }
    if meta.extra_str(POSTING).is_some() {
        let request =
            request_of(&meta).context("an earlier post left no record of what it posted")?;
        let said = reconcile(
            &home,
            &repo,
            &meta,
            &request,
            "an earlier post did not finish",
        )?;
        println!("{said}");
        return Ok(());
    }
    let q = ask(
        &home,
        &repo.slug,
        &meta,
        meta.extra_str(UNCERTAIN).as_deref(),
    )?;
    println!(
        "asked {} as Q{q} on the board: post, edit or don't post the review of #{number}",
        crate::ask::owner(&home)
    );
    Ok(())
}

/// Records the post question for the settled review `meta` at its head;
/// `uncertain` says what kitchn saw of an earlier post whose outcome is
/// unknown.
fn ask(home: &Home, slug: &str, meta: &TaskMeta, uncertain: Option<&str>) -> Result<u32> {
    if let Some(p) = posted(meta) {
        bail!(
            "the review of #{} was posted already as review {} ({}): posting twice is refused",
            meta.pr.unwrap_or_default(),
            p.id,
            p.url
        );
    }
    let head = meta.extra_str("head").unwrap_or_default();
    let number = meta.pr.context("the review names no change")?;
    let draft = draft::parse(&review_text(home, meta)?)?;
    let payload = draft.github_payload(&head, &marker(&meta.id));
    let project = crate::workspace::project_of(home, &meta.root);
    let sous = crate::sous::task_id(&project)?;
    let text = question_text(slug, number, &head, &draft, uncertain);
    let options = [POST.to_owned(), EDIT.to_owned(), SKIP.to_owned()];
    let lock = home.lock()?;
    let current = home.load(&meta.id)?;
    if let Some(r) = request_of(&current)
        && kitchn_core::questions_checked(home, &sous)?
            .iter()
            .any(|q| q.n == r.q && q.is_open())
    {
        bail!("already waiting on Q{} to post this review", r.q);
    }
    if posted(&current).is_some() || current.extra_str(POSTING).is_some() {
        bail!("the review of #{number} is being posted or was posted: nothing asked");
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
            recommended: None,
            action: Some(AskAction::Post),
            about: Some(meta.id.as_str()),
            incident: None,
        },
        &now_utc(),
    )?;
    let request = Request {
        project,
        q: q.n,
        head,
        payload,
        uncertain: uncertain.map(str::to_owned),
    };
    let request = serde_json::to_value(&request)?;
    home.update_held(&lock, &meta.id, |m| {
        m.extra.insert(REQUEST.into(), request);
        m.extra.remove(DECLINED);
    })?;
    Ok(q.n)
}

/// The post question `only` (or the one open question) of the sous-chef
/// `name`, with the review it is about: an open question kitchn asked with
/// the post action, about a review whose record names it.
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
    if q.action != Some(AskAction::Post) {
        return None;
    }
    let task = TaskId::new(q.about.as_deref()?).ok()?;
    let meta = home.load(&task).ok()?;
    let r = request_of(&meta)?;
    (r.q == q.n && r.project == name).then_some((q.n, task))
}

/// Question `n` of the sous-chef `name`, checked as the post question of a
/// review: its question, record and request.
fn checked(home: &Home, name: &str, n: u32) -> Result<(kitchn_core::Question, TaskMeta, Request)> {
    let (_, task) = answered(home, name, Some(n))
        .with_context(|| format!("Q{n} is not an open question to post a review"))?;
    let sous = crate::sous::task_id(name)?;
    let q = kitchn_core::questions_checked(home, &sous)?
        .into_iter()
        .find(|q| q.n == n)
        .with_context(|| format!("{name}'s sous-chef has no question {n}"))?;
    let meta = home.load(&task)?;
    if crate::workspace::project_of(home, &meta.root) != name {
        bail!("Q{n} names {task}, which is not {name}'s: nothing done");
    }
    let request = request_of(&meta).with_context(|| format!("{task} asks nothing to post"))?;
    Ok((q, meta, request))
}

/// Closes question `n` with `note` as its answer, from `by`, and drops the
/// review's request; `then` changes its record too. Under the house lock.
fn close(
    home: &Home,
    name: &str,
    n: u32,
    note: &str,
    by: &str,
    then: impl FnOnce(&mut TaskMeta),
) -> Result<()> {
    let sous = crate::sous::task_id(name)?;
    let held = home.lock()?;
    let (_, meta, _) = checked(home, name, n)?;
    let ns = kitchn_core::claim_answer(home, &held, &sous, Pick::One(n), note, by, &now_utc())?;
    home.update_held(&held, &meta.id, |m| {
        m.extra.remove(REQUEST);
        then(m);
    })?;
    kitchn_core::answer_delivered(home, &held, &sous, &ns)?;
    Ok(())
}

/// Withdraws `meta`'s open post question, if any, as `why` (from kitchn).
///
/// # Errors
/// When the questions or the record cannot be written.
pub fn withdraw(home: &Home, meta: &TaskMeta, why: &str) -> Result<()> {
    let Some(r) = request_of(meta) else {
        return Ok(());
    };
    if answered(home, &r.project, Some(r.q)).is_none() {
        return Ok(());
    }
    close(
        home,
        &r.project,
        r.q,
        &format!("withdrawn: {why}"),
        "kitchn",
        |_| {},
    )
}

/// Acts on the answer `text` to the post question `n` of the sous-chef
/// `name`, and says what came of it. A review goes out as the owner's own,
/// so only an answer the owner gives themselves posts it: the sous-chef may
/// relay their edit or don't post, never their post.
///
/// # Errors
/// When the answer is none of the options, posts without being the owner's
/// own, the question no longer matches its review, the head moved, or the
/// post fails.
pub fn answer(home: &Home, name: &str, n: u32, text: &str, by: AnswerBy) -> Result<String> {
    let (q, meta, request) = checked(home, name, n)?;
    let picked = super::pick(text, &q.options)?;
    if picked == POST {
        match by {
            AnswerBy::Owner => {}
            AnswerBy::OwnerInChat | AnswerBy::SousChef => bail!(
                "a post is never relayed: {} answers Q{n} on the board or in their own terminal; nothing posted",
                crate::ask::owner(home)
            ),
        }
    }
    let by = by.recorded();
    match picked {
        POST => post(home, name, n, text, by, &meta, &request),
        EDIT => {
            let path = home.task_dir(&meta.id).join(DRAFT);
            if !path.is_file() {
                let draft = draft::parse(&review_text(home, &meta)?)?;
                kitchn_core::private::write(&path, draft.render())
                    .with_context(|| format!("writing {}", path.display()))?;
            }
            close(home, name, n, text, by, |_| {})?;
            Ok(format!(
                "edit {}, then kitchn expedite --post {} asks again",
                path.display(),
                meta.pr.unwrap_or_default()
            ))
        }
        SKIP => {
            close(home, name, n, text, by, |m| {
                m.extra.insert(DECLINED.into(), now_utc().into());
            })?;
            Ok(format!(
                "not posted: the review of #{} stays here",
                meta.pr.unwrap_or_default()
            ))
        }
        other => bail!("Q{n} has no option {other:?}"),
    }
}

/// Posts the review `meta` asked about in `request`, once, while its
/// change is still at the reviewed head and its code spans show whole. After an earlier post whose
/// outcome is unknown, the pull request's reviews are read first.
fn post(
    home: &Home,
    name: &str,
    n: u32,
    text: &str,
    by: &str,
    meta: &TaskMeta,
    request: &Request,
) -> Result<String> {
    let number = meta.pr.context("the review names no change")?;
    let draft = draft::parse(&review_text(home, meta)?)?;
    if draft.github_payload(&request.head, &marker(&meta.id)) != request.payload {
        bail!(
            "the review changed since Q{n} was asked: answer {SKIP}, then kitchn expedite --post {number} asks again; nothing posted"
        );
    }
    // GitHub ends a code span at its closing run, backslash or not: such a
    // comment shows broken. Refused before the answer is taken, so Q{n}
    // stays open for an edit.
    if let Some(at) = draft.escaped_backtick() {
        bail!(
            "{at}\nescapes a backtick inside a code span with a backslash, which GitHub does not support: {}. Answer {EDIT} to fix the draft; nothing posted",
            draft::BACKTICK_FIX
        );
    }
    let repo = Repo::resolve(&meta.root)?;
    if meta.extra_str(POSTING).is_some() {
        return reconcile(home, &repo, meta, request, "an earlier post did not finish");
    }
    let change = repo.host.change_head(number)?;
    let short = request.head.get(..7).unwrap_or(&request.head);
    match change.state {
        ChangeState::Open => {}
        ChangeState::Merged | ChangeState::Closed => {
            let note = format!("{text} (not posted: #{number} is {})", change.state);
            close(home, name, n, &note, by, |_| {})?;
            bail!("#{number} is {}: nothing posted", change.state);
        }
    }
    if change.head.as_str() != request.head {
        let note = format!(
            "{text} (not posted: #{number} moved to {})",
            change.head.short()
        );
        close(home, name, n, &note, by, |_| {})?;
        let offered = super::watch::offer(home, meta, change.head.as_str());
        let then = match offered {
            Ok(q) => format!("a second read is offered as Q{q}"),
            Err(e) => format!("kitchn expedite {number} reads it again ({e})"),
        };
        bail!(
            "#{number} moved from {short} to {} since its review: nothing posted; {then}",
            change.head.short()
        );
    }
    let answer = Answer { name, n, text, by };
    if request.uncertain.is_some()
        && let Some(found) = repo
            .host
            .find_review(number, &request.head, &marker(&meta.id))?
    {
        claim(&answer, home, request, false)?;
        return record_posted(
            home,
            name,
            meta,
            request,
            &found,
            "found on the pull request",
        );
    }
    claim(&answer, home, request, true)?;
    match repo.host.post_review(number, &request.payload) {
        Ok(review) => record_posted(home, name, meta, request, &review, "posted"),
        Err(e) => reconcile(home, &repo, meta, request, &format!("{e:#}")),
    }
}

/// The owner's answer being acted on: question `n` of the sous-chef
/// `name`, its words and who gave them.
struct Answer<'a> {
    name: &'a str,
    n: u32,
    text: &'a str,
    by: &'a str,
}

/// Claims the answer under the house lock, after checking once more that
/// its question still asks to post this very review; `posting` marks a
/// post as under way in the same step.
fn claim(a: &Answer<'_>, home: &Home, request: &Request, posting: bool) -> Result<()> {
    let Answer { name, n, text, by } = *a;
    let sous = crate::sous::task_id(name)?;
    let lock = home.lock()?;
    let (_, current, now_asked) = checked(home, name, n)?;
    if now_asked != *request {
        bail!("Q{n} changed while it was answered: answer again; nothing posted");
    }
    if let Some(p) = posted(&current) {
        bail!(
            "posted already as review {}: posting twice is refused",
            p.id
        );
    }
    if current.extra_str(POSTING).is_some() {
        bail!("another answer is posting this review: nothing posted again");
    }
    if posting {
        home.update_held(&lock, &current.id, |m| {
            m.extra.insert(POSTING.into(), now_utc().into());
        })?;
    }
    kitchn_core::claim_answer(home, &lock, &sous, Pick::One(n), text, by, &now_utc())?;
    Ok(())
}

/// Records `review` as the post of `meta`, closes its question and says so; `how` says how kitchn knows.
fn record_posted(
    home: &Home,
    name: &str,
    meta: &TaskMeta,
    request: &Request,
    review: &crate::code_host::PostedReview,
    how: &str,
) -> Result<String> {
    let number = meta.pr.unwrap_or_default();
    let record = serde_json::to_value(Posted {
        id: review.id,
        url: review.url.clone(),
        at: now_utc(),
        head: request.head.clone(),
        q: request.q,
    })?;
    let sous = crate::sous::task_id(name)?;
    let lock = home.lock()?;
    let (saved, ()) = home.update_held(&lock, &meta.id, |m| {
        m.extra.insert(POSTED.into(), record);
        m.extra.remove(POSTING);
        m.extra.remove(UNCERTAIN);
        m.extra.remove(REQUEST);
    })?;
    let open = kitchn_core::questions_checked(home, &sous)?
        .iter()
        .any(|q| q.n == request.q && q.is_open() && q.answered_at.is_some());
    if open {
        kitchn_core::answer_delivered(home, &lock, &sous, &[request.q])?;
    }
    drop(lock);
    crate::activity::note(
        home,
        &saved,
        kitchn_core::ActivityKind::Event,
        &format!("review of #{number} {how} as review {}", review.id),
    );
    Ok(format!(
        "{how}: the review of #{number} is review {} {}",
        review.id, review.url
    ))
}

/// A post whose outcome is unknown (`why`): the pull request's reviews are
/// read for the review's marker. Found, it is recorded as posted. Not
/// found, the post is marked uncertain and the owner is asked again with
/// what kitchn saw. Unreadable, the post stays marked under way and
/// nothing is posted again.
fn reconcile(
    home: &Home,
    repo: &Repo,
    meta: &TaskMeta,
    request: &Request,
    why: &str,
) -> Result<String> {
    let number = meta.pr.context("the review names no change")?;
    let found = repo
        .host
        .find_review(number, &request.head, &marker(&meta.id))
        .with_context(|| {
            format!(
                "{why}, and #{number}'s reviews could not be read: nothing posted again; kitchn expedite --post {number} looks again"
            )
        })?;
    if let Some(review) = found {
        return record_posted(
            home,
            &request.project,
            meta,
            request,
            &review,
            "found on the pull request",
        );
    }
    let evidence = format!("{why} ({})", now_utc());
    {
        let sous = crate::sous::task_id(&request.project)?;
        let lock = home.lock()?;
        let note = format!("post uncertain: {why}; no review on #{number} carries its marker");
        let open = kitchn_core::questions_checked(home, &sous)?
            .iter()
            .any(|q| q.n == request.q && q.is_open());
        if open {
            let ns = kitchn_core::claim_answer(
                home,
                &lock,
                &sous,
                Pick::One(request.q),
                &note,
                "kitchn",
                &now_utc(),
            )?;
            kitchn_core::answer_delivered(home, &lock, &sous, &ns)?;
        }
        home.update_held(&lock, &meta.id, |m| {
            m.extra.remove(POSTING);
            m.extra.remove(REQUEST);
            m.extra.insert(UNCERTAIN.into(), evidence.clone().into());
        })?;
    }
    let current = home.load(&meta.id)?;
    let q = ask(home, &repo.slug, &current, Some(why))?;
    bail!(
        "the review of #{number} is not known to be posted: {why}; GitHub shows no review carrying its marker; asked again as Q{q}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_shows_the_draft_and_its_conditions() {
        let d = draft::parse("Verdict: changes-requested\nSummary: Two defects.\nFindings:\n1. [high] src/a.rs:4: drops a row\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let text = question_text("acme/shop", 604, &"a".repeat(40), &d, None);
        assert!(text.starts_with("Post your review of acme/shop #604 at aaaaaaa as your own?"));
        assert!(text.contains("Event: request changes"), "{text}");
        assert!(text.contains("- src/a.rs:4: drops a row"), "{text}");
        assert!(
            text.contains("only while #604 is still at aaaaaaa"),
            "{text}"
        );
        assert!(text.contains("post, edit (kitchn writes"), "{text}");
    }

    #[test]
    fn an_uncertain_post_says_what_kitchn_saw() {
        let d = draft::parse("Verdict: approve\n").unwrap_or_else(|e| unreachable!("{e}"));
        let text = question_text("acme/shop", 604, &"a".repeat(40), &d, Some("gh: timeout"));
        assert!(
            text.starts_with("An earlier post of this review may not have gone out: gh: timeout."),
            "{text}"
        );
        assert!(
            text.contains("no review of #604 at aaaaaaa carrying its marker"),
            "{text}"
        );
    }

    #[test]
    fn the_marker_names_the_review() {
        let id = TaskId::new("shop-pr7-abcdef0").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(marker(&id), "<!-- kitchn-review shop-pr7-abcdef0 -->");
    }
}
