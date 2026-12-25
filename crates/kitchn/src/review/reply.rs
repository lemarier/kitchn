//! The replies to a review, posted as the owner's own, only on their yes.
//!
//! `kitchn review reply` puts every reply on the board as one question of
//! the project's sous-chef, once each point is decided and every commit a
//! reply names is on the pull request. It is one of the review desk's
//! questions ([`crate::desk`]): only the owner's own answer posts, never a
//! relayed one. Just before posting the review is read again; when somebody
//! spoke in a thread, a new point came, a decision changed or a fix left the pull request since
//! the question was asked, nothing goes out.
//!
//! A reply whose outcome is unknown stays [`Reply::Sending`]: every read of
//! the pull request looks for its marker, and only one that is not there is
//! asked about again.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Asking, Home, Pick, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use super::{Decision, Ledger, NodeId, Place, Point, Record, Reply, github, supported};
use crate::ask::AnswerBy;
use crate::change_head::{ChangeHead, ChangeState};
use crate::code_host::CodeHost;
use crate::desk::post::{POST, SKIP};
use crate::util::now_utc;

/// The question kitchn asked to post a review's replies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The project whose sous-chef keeps the question.
    project: String,
    /// The question's number there.
    q: u32,
    /// The replies as they would be posted.
    replies: Vec<Planned>,
}

/// One reply as the owner was shown it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Planned {
    /// The point's number.
    n: u32,
    /// The comment it answers.
    latest: NodeId,
    /// Its text.
    text: String,
    /// Whether it is on the pull request already: only its thread is left to
    /// resolve.
    posted: bool,
}

impl Planned {
    fn of(p: &Point) -> Option<Self> {
        if !p.unsent() {
            return None;
        }
        Some(Self {
            n: p.n,
            latest: p.latest.clone(),
            text: p.reply_text()?,
            posted: matches!(p.reply, Some(Reply::Posted { .. })),
        })
    }
}

/// Every reply left to post, as the points are now.
fn planned(record: &Record) -> Vec<Planned> {
    record.points.iter().filter_map(Planned::of).collect()
}

/// The question's text: each reply whole, after the start of what it
/// answers.
fn question_text(slug: &str, record: &Record, replies: &[Planned]) -> String {
    let what = if replies.len() == 1 {
        "this reply".to_owned()
    } else {
        format!("these {} replies", replies.len())
    };
    let mut text = format!(
        "Post {what} to the review of {slug} #{} as your own?\n",
        record.pr
    );
    for r in replies {
        let Some(p) = record.points.iter().find(|p| p.n == r.n) else {
            continue;
        };
        let then = match (&p.place, r.posted) {
            (Place::Thread { .. }, true) => " (posted already: only resolves the thread)",
            (Place::Thread { .. }, false) => " (then resolves the thread)",
            (Place::Review | Place::Comment, _) => " (as a comment on the page)",
        };
        let unsure = if p.reply == Some(Reply::Sending) {
            " (an earlier try got no answer, and GitHub shows no such reply)"
        } else {
            ""
        };
        // Writing to a String does not fail.
        let _ = write!(
            text,
            "\n{}. {}, {}{then}{unsure}\nThey wrote: \"{}\"\nReply: {}\n",
            p.n,
            p.at(),
            p.author(),
            p.last_words(),
            r.text
        );
    }
    let _ = write!(
        text,
        "\nNothing goes out if anyone writes in these threads first. To change a reply, answer {SKIP} and say what to change."
    );
    text
}

/// The first fix a reply would name that is not on the pull request, if any,
/// in words. It is looked for in `root`, where the pull request's head is
/// fetched first when it is not known there.
fn missing_fix(
    host: &CodeHost,
    root: &Path,
    change: &ChangeHead,
    record: &Record,
) -> Result<Option<String>> {
    let git = |args: &[&str]| crate::repo::run("git", args, Some(root));
    let head = change.head.as_str();
    let head_commit = format!("{head}^{{commit}}");
    if git(&["cat-file", "-e", &head_commit]).is_err() {
        let from = host.change_ref(change)?;
        git(&["fetch", "-q", "origin", &from]).with_context(|| format!("fetching {from}"))?;
    }
    Ok(record.points.iter().filter(|p| p.unsent()).find_map(|p| {
        let Some(Decision::Fixed { commit, .. }) = &p.decision else {
            return None;
        };
        git(&["merge-base", "--is-ancestor", commit, head])
            .is_err()
            .then(|| {
                let short = commit.get(..10).unwrap_or(commit);
                format!("point {}'s fix {short} is not on #{}", p.n, record.pr)
            })
    }))
}

/// Puts the replies to `meta`'s review on the board, and says so.
///
/// # Errors
/// When a point has no decision yet, a fix is not on the pull request, there
/// is nothing to post, or the question is open already.
pub fn ask(home: &Home, meta: &TaskMeta) -> Result<String> {
    let host = crate::ci::host_for(home, meta);
    if !supported(&host) {
        bail!(
            "kitchn replies to reviews on GitHub only for now; {} is not: nothing asked",
            host.describe()
        );
    }
    let mut ledger = Ledger::hold(home, meta)?;
    let pr = ledger.record.pr;
    if let Some(r) = &ledger.record.request
        && answered(home, &r.project, Some(r.q)).is_some()
    {
        bail!("already waiting on Q{} to post these replies", r.q);
    }
    let change = host.change_head(pr)?;
    crate::expedite::require_open(&change)?;
    ledger.refresh(&host, &meta.id)?;
    let waiting: Vec<String> = ledger.record.open().map(|p| p.n.to_string()).collect();
    if !waiting.is_empty() {
        bail!(
            "not every point of #{pr}'s review is decided (left: {}): the replies go out together; nothing asked",
            waiting.join(", ")
        );
    }
    let replies = planned(&ledger.record);
    if replies.is_empty() {
        bail!("#{pr}'s review has no reply to post");
    }
    if let Some(why) = missing_fix(&host, &meta.root, &change, &ledger.record)? {
        bail!(
            "{why} yet: push it first, or name the commit it became with kitchn review fixed <n> --commit <sha>; nothing asked"
        );
    }
    let text = question_text(&meta.repo, &ledger.record, &replies);
    let project = crate::workspace::project_of(home, &meta.root);
    let sous = crate::sous::task_id(&project)?;
    let q = {
        let lock = home.lock()?;
        kitchn_core::record_question_held(
            home,
            &lock,
            &sous,
            Asking {
                why: None,
                notes: &[],
                text: &text,
                options: &[POST.to_owned(), SKIP.to_owned()],
                recommended: None,
                action: Some(AskAction::Post),
                about: Some(meta.id.as_str()),
                incident: None,
            },
            &now_utc(),
        )?
    };
    let count = replies.len();
    ledger.record.request = Some(Request {
        project,
        q: q.n,
        replies,
    });
    ledger.save()?;
    Ok(format!(
        "asked {} as Q{} on the board: post or don't post {count} {} to #{pr}'s review",
        crate::ask::owner(home),
        q.n,
        if count == 1 { "reply" } else { "replies" },
    ))
}

/// The reply question `only` (or the one open question) of the sous-chef
/// `name`, with the cook it is about: an open question kitchn asked with the
/// post action, which the cook's points name.
#[must_use]
pub fn answered(home: &Home, name: &str, only: Option<u32>) -> Option<(u32, TaskId)> {
    let q = crate::desk::open_question(home, name, only)?;
    if q.action != Some(AskAction::Post) {
        return None;
    }
    let task = TaskId::new(q.about.as_deref()?).ok()?;
    let meta = home.load(&task).ok()?;
    let r = super::load(home, &meta).ok()??.request?;
    (r.q == q.n && r.project == name).then_some((q.n, task))
}

/// Closes the question of `ledger`'s request with `note`, from `by`.
fn close(home: &Home, ledger: &mut Ledger, note: &str, by: &str) -> Result<()> {
    let Some(r) = ledger.record.request.take() else {
        return Ok(());
    };
    {
        let sous = crate::sous::task_id(&r.project)?;
        let held = home.lock()?;
        let ns =
            kitchn_core::claim_answer(home, &held, &sous, Pick::One(r.q), note, by, &now_utc())?;
        kitchn_core::answer_delivered(home, &held, &sous, &ns)?;
    }
    ledger.save()
}

/// Withdraws `meta`'s open reply question, if any, as `why` (from kitchn).
///
/// # Errors
/// When the points or the question cannot be read or written.
pub fn withdraw(home: &Home, meta: &TaskMeta, why: &str) -> Result<()> {
    if super::load(home, meta)?.is_none_or(|r| r.request.is_none()) {
        return Ok(());
    }
    let mut ledger = Ledger::hold(home, meta)?;
    let Some(r) = &ledger.record.request else {
        return Ok(());
    };
    if answered(home, &r.project, Some(r.q)).is_none() {
        return Ok(());
    }
    close(home, &mut ledger, &format!("withdrawn: {why}"), "kitchn")
}

/// Acts on the answer `text` to the reply question `n` of the sous-chef
/// `name`, and says what came of it. Only the owner's own answer posts.
///
/// # Errors
/// When the answer is none of the options, posts without being the owner's
/// own, the review moved since the question, or a reply did not go out.
pub fn answer(home: &Home, name: &str, n: u32, text: &str, by: AnswerBy) -> Result<String> {
    let gone = || format!("Q{n} is not an open question to post replies");
    let (_, task) = answered(home, name, Some(n)).with_context(gone)?;
    let meta = home.load(&task)?;
    if crate::workspace::project_of(home, &meta.root) != name {
        bail!("Q{n} names {task}, which is not {name}'s: nothing done");
    }
    let options = [POST.to_owned(), SKIP.to_owned()];
    let picked = crate::desk::pick(text, &options)?;
    if picked == POST {
        crate::desk::owner_only(home, n, by)?;
    }
    // Two answers at once: the second finds the question closed.
    let mut ledger = Ledger::hold(home, &meta)?;
    let asked = ledger
        .record
        .request
        .clone()
        .filter(|r| r.q == n && answered(home, name, Some(n)).is_some())
        .with_context(gone)?;
    let pr = ledger.record.pr;
    if picked == SKIP {
        close(home, &mut ledger, text, by.recorded())?;
        return Ok(format!("not posted: the replies to #{pr} stay here"));
    }
    let host = crate::ci::host_for(home, &meta);
    let change = host.change_head(pr)?;
    let stale = match change.state {
        ChangeState::Merged | ChangeState::Closed => Some(format!("#{pr} is {}", change.state)),
        ChangeState::Open => {
            let held = ledger.refresh(&host, &task)?;
            match moved(&asked.replies, &ledger.record, &held) {
                Some(why) => Some(why),
                None => missing_fix(&host, &meta.root, &change, &ledger.record)?,
            }
        }
    };
    if let Some(why) = stale {
        let note = format!("{text} (not posted: {why})");
        close(home, &mut ledger, &note, by.recorded())?;
        bail!(
            "{why}: nothing posted; once every point is settled, kitchn review reply --task {task} asks again"
        );
    }
    // Refused before any reply is marked as being sent.
    host.check_write()?;
    let sent = send_all(&host, &task, &mut ledger, &asked.replies);
    close(home, &mut ledger, text, by.recorded())?;
    let (done, all) = (sent.done, asked.replies.len());
    let left = if done == all {
        String::new()
    } else {
        format!(", {} settled there already", all.saturating_sub(done))
    };
    crate::activity::note(
        home,
        &meta,
        kitchn_core::ActivityKind::Event,
        &format!("{done} of {all} replies to #{pr}'s review posted"),
    );
    match sent.failed {
        None => Ok(format!("posted: {done} of {all} replies to #{pr}'s review{left}")),
        Some(e) => Err(e.context(format!(
            "{done} of {all} replies to #{pr}'s review posted, then one failed: kitchn review reply --task {task} looks again and asks for the rest"
        ))),
    }
}

/// Why `asked` may not go out as the points are now, if so: a new word in a
/// thread, a decision changed, a point the last read (`held`) lacks or the
/// question did. One
/// already there, or whose thread somebody
/// resolved meanwhile, is only left out.
fn moved(asked: &[Planned], record: &Record, held: &BTreeSet<NodeId>) -> Option<String> {
    let changed = asked.iter().find_map(|a| {
        let Some(p) = record.points.iter().find(|p| p.n == a.n) else {
            return Some(format!("point {} is gone since you were asked", a.n));
        };
        if !held.contains(&p.id) {
            return Some(format!("point {} could not be read again", a.n));
        }
        if p.latest != a.latest || p.undecided() {
            return Some(format!(
                "someone wrote on point {} since you were asked",
                a.n
            ));
        }
        (p.reply_text().as_deref() != Some(a.text.as_str()))
            .then(|| format!("the reply to point {} changed since you were asked", a.n))
    });
    // One nobody decided yet, or whose reply the owner was not shown.
    let unasked = |p: &&Point| asked.iter().all(|a| a.n != p.n);
    changed.or_else(|| {
        let p = record
            .open()
            .chain(record.points.iter().filter(|p| p.unsent()))
            .find(unasked)?;
        Some(format!("point {} was not in the question", p.n))
    })
}

/// What became of the replies.
struct Sent {
    /// How many went out, their threads resolved.
    done: usize,
    /// What stopped the rest.
    failed: Option<anyhow::Error>,
}

/// Posts `replies` in order, each once, and stops at the first that fails.
fn send_all(host: &CodeHost, task: &TaskId, ledger: &mut Ledger, replies: &[Planned]) -> Sent {
    let mut done = 0_usize;
    for r in replies {
        match send(host, task, ledger, r) {
            Ok(true) => done = done.saturating_add(1),
            Ok(false) => {}
            Err(e) => {
                return Sent {
                    done,
                    failed: Some(e.context(format!("point {}", r.n))),
                };
            }
        }
    }
    Sent { done, failed: None }
}

/// Posts one reply and resolves its thread, saving each step before and
/// after it is taken. An answer that did not come is looked for on the pull
/// request before it counts as failed. False when there was nothing left to
/// do: the reply is there, or somebody resolved the thread.
fn send(host: &CodeHost, task: &TaskId, ledger: &mut Ledger, r: &Planned) -> Result<bool> {
    let pr = ledger.record.pr;
    let p = ledger.record.point_mut(r.n)?;
    if !p.unsent() {
        return Ok(false);
    }
    if !matches!(p.reply, Some(Reply::Posted { .. })) {
        p.reply = Some(Reply::Sending);
        let mark = github::marker(task, &p.latest);
        let (id, place, page) = (p.id.clone(), p.place.clone(), p.url.clone());
        ledger.save()?;
        let sent = match place {
            Place::Thread { .. } => github::reply(host, &id, &format!("{}\n\n{mark}", r.text)),
            Place::Review | Place::Comment => {
                github::comment(host, pr, &format!("About {page}: {}\n\n{mark}", r.text))
            }
        };
        match sent {
            Ok(url) => {
                ledger.record.point_mut(r.n)?.reply = Some(Reply::Posted {
                    url,
                    resolved: false,
                });
                ledger.save()?;
            }
            Err(e) => {
                ledger
                    .refresh(host, task)
                    .with_context(|| format!("{e:#}, and the review could not be read again"))?;
                let found = matches!(
                    ledger.record.point_mut(r.n)?.reply,
                    Some(Reply::Posted { .. })
                );
                if !found {
                    return Err(e);
                }
            }
        }
    }
    let p = ledger.record.point_mut(r.n)?;
    match p.place {
        Place::Review | Place::Comment => return Ok(true),
        Place::Thread { .. } => {}
    }
    let id = p.id.clone();
    if !p.resolved
        && let Err(e) = github::resolve(host, &id)
    {
        ledger
            .refresh(host, task)
            .with_context(|| format!("{e:#}, and the review could not be read again"))?;
        if !ledger.record.point_mut(r.n)?.resolved {
            return Err(e.context("its reply is posted, its thread is not resolved"));
        }
    }
    let p = ledger.record.point_mut(r.n)?;
    p.resolved = true;
    if let Some(Reply::Posted { resolved, .. }) = &mut p.reply {
        *resolved = true;
    }
    ledger.save()?;
    Ok(true)
}
