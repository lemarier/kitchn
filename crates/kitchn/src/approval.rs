//! The owner's approval of a gardener's or an issue drafter's outward
//! steps, through the board's questions: the one gate every creation goes
//! through.
//!
//! kitchn composes the question itself from the exact changes, with the
//! full text each would post, and asks it as `kitchn ask` would
//! (`--action decision`, about the task, the options [`DO_ALL`] and
//! [`NONE`], or free text). The request (question number, text, the task's
//! run and the changes) is kept in the task's folder before the question is
//! recorded or announced, so only the owner can ever answer it. The
//! outward command then reads the owner's answer once: it goes ahead only
//! on [`DO_ALL`] for that very list in that very run of the task, and never
//! twice. A free-text answer is never an approval: the worker revises and
//! asks again, which makes a new question for a new list.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Asking, Home, Question, TaskId, TaskMeta};

use crate::util::now_utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The answer that approves every listed change.
pub const DO_ALL: &str = "do all of it";

/// The answer that declines every listed change.
pub const NONE: &str = "none of it";

/// The request's file in the task's folder. A relaunch under the same task
/// id moves it away with the previous run's files.
pub const REQUEST: &str = "approval.json";

/// The task record's field naming its run: set at each launch, so an
/// approval from an earlier run of the same task id never counts.
pub const RUN: &str = "run";

/// A new run's name: the time to the nanosecond and the launching process.
#[must_use]
pub fn new_run() -> String {
    format!("{}-{}", kitchn_core::now_utc_precise(), std::process::id())
}

/// The run `meta` is in: its [`RUN`] field, else (records from before it)
/// its creation time.
fn run_of(meta: &TaskMeta) -> String {
    meta.extra_str(RUN)
        .or_else(|| meta.created_at.clone())
        .unwrap_or_default()
}

/// What was asked: the question and the changes it lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Request {
    /// The question's number within the task.
    question: u32,
    /// Its text, as asked.
    text: String,
    /// The run of the task it was asked in.
    run: String,
    /// The house it was asked in: kitchn's home folder.
    house: String,
    /// Where the changes go.
    destination: Destination,
    /// The changes, as the outward command will make them.
    changes: Value,
}

/// Where approved changes go: a project of the house, and the repository
/// on its code host (`owner/name`, …).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Destination {
    /// The project, as kitchn names it.
    pub project: String,
    /// The repository the changes are written to.
    pub repo: String,
}

/// The house `home` is, for a request.
fn house_of(home: &Home) -> String {
    home.root().display().to_string()
}

/// What an answer says about the listed changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Make every one of them.
    All,
    /// Make none of them.
    None,
    /// Anything else: the owner wants something changed first.
    Changes,
}

impl Verdict {
    /// The verdict of `answer`: one of the two offered answers, whatever
    /// its case, spacing or final period, else a request for changes.
    fn of(answer: &str) -> Self {
        let said = answer
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end_matches('.')
            .to_lowercase();
        if said == DO_ALL {
            Self::All
        } else if said == NONE {
            Self::None
        } else {
            Self::Changes
        }
    }
}

/// The question for `changes`: what they are for, the `legend` if any,
/// then each change numbered with the full text it posts, as it will be
/// posted (the board wraps and scrolls a long one).
#[must_use]
pub fn question_text(what: &str, legend: Option<&str>, changes: &[String]) -> String {
    let list = changes
        .iter()
        .zip(1..)
        .map(|(c, n)| format!("({n}) {}", c.trim_end()))
        .collect::<Vec<_>>()
        .join("\n\n");
    let legend = legend.map_or_else(String::new, |l| format!(" {}", l.trim()));
    format!(
        "Approve {what}?\n\nExactly these changes, as they will be posted.{legend}\n\n{list}\n\n\
         Answer \"{DO_ALL}\" or \"{NONE}\", or say what to change: the list is then revised \
         and asked again."
    )
}

fn request_path(home: &Home, task: &TaskId) -> PathBuf {
    home.task_dir(task).join(REQUEST)
}

/// The marker that the approval of question `n` was used.
fn used_path(home: &Home, task: &TaskId, n: u32) -> PathBuf {
    home.task_dir(task).join(format!("approval-q{n}.used"))
}

/// The task's latest request, if it made one.
fn load(home: &Home, task: &TaskId) -> Result<Option<Request>> {
    let path = request_path(home, task);
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Saves the request whole: written beside, then renamed into place.
fn save(home: &Home, task: &TaskId, request: &Request) -> Result<()> {
    let path = request_path(home, task);
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(request)?;
    kitchn_core::private::write(&tmp, format!("{json}\n"))
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// Question `n` of `task`.
///
/// # Errors
/// When the questions file cannot be read whole: never read as "no Q`n`".
fn question(home: &Home, task: &TaskId, n: u32) -> Result<Option<Question>> {
    Ok(kitchn_core::questions_checked(home, task)
        .with_context(|| format!("{task}'s questions cannot be read; nothing done"))?
        .into_iter()
        .find(|q| q.n == n))
}

/// The number of `task`'s approval question while it waits for its answer
/// (none recorded, or one not yet delivered): only the owner answers it.
///
/// # Errors
/// When the request cannot be read: whether a question is an approval is
/// then unknown, and no answer may be taken for it.
pub fn open_question(home: &Home, task: &TaskId) -> Result<Option<u32>> {
    let Some(request) = load(home, task)? else {
        return Ok(None);
    };
    Ok(question(home, task, request.question)?
        .filter(Question::is_open)
        .map(|q| q.n))
}

/// The changes `task`'s latest request asked about.
///
/// # Errors
/// When it made none, or its request cannot be read.
pub fn requested(home: &Home, task: &TaskId) -> Result<Value> {
    load(home, task)?.map(|r| r.changes).with_context(|| {
        format!(
            "nothing was asked for {task}: ask for the owner's approval first; nothing was done"
        )
    })
}

/// Asks the owner, through the board's questions, to approve `changes`
/// (one each, with the text it posts) for `meta`'s task, in its current
/// run; `legend` explains placeholders; `payload` is the same changes as
/// the outward command will make them, which [`consume`] compares. Refused
/// while an earlier request still waits for its answer.
///
/// # Errors
/// When there is nothing to approve, an earlier request is open, or the
/// question or the request cannot be recorded.
pub fn request(
    home: &Home,
    meta: &mut TaskMeta,
    (what, legend): (&str, Option<&str>),
    destination: &Destination,
    changes: &[String],
    payload: Value,
) -> Result<Question> {
    if changes.is_empty() {
        bail!("nothing to approve");
    }
    let owner = crate::ask::owner(home);
    let text = question_text(what, legend, changes);
    let id = meta.id.clone();
    let who = crate::ask::label(meta);
    let q = register(home, meta, &text, destination, payload)?;
    let count = changes.len();
    crate::ask::announce(
        home,
        meta,
        &q,
        &format!(
            "kitchn approval request from {who} ({id}), Q{n}: {what} in {repo}, {count} change(s), listed on the board's Questions tab. Only {owner} answers it there; if they answer you in your tab, relay their words with: kitchn answer {id} --q {n} --by owner --relayed \"<their words>\"",
            n = q.n,
            repo = destination.repo,
        ),
    )?;
    Ok(q)
}

/// Withdraws `task`'s waiting approval question, if any, as `why`: it is
/// closed with that note from kitchn (kept as history, never delivered as
/// an answer), so no answer can reach a later run of the task. Called when
/// the task is launched again, before its request is retired.
///
/// # Errors
/// When the request or the questions cannot be read or written.
pub fn withdraw(home: &Home, task: &TaskId, why: &str) -> Result<Option<u32>> {
    let held = home.lock()?;
    withdraw_held(home, &held, task, why)
}

/// [`withdraw`] while the caller holds the house lock (`held`).
///
/// # Errors
/// When the request or the questions cannot be read or written.
pub fn withdraw_held(
    home: &Home,
    held: &kitchn_core::HouseLock,
    task: &TaskId,
    why: &str,
) -> Result<Option<u32>> {
    let Some(n) = open_question(home, task)? else {
        return Ok(None);
    };
    let note = format!("withdrawn: {why}");
    let ns = kitchn_core::claim_answer(
        home,
        held,
        task,
        kitchn_core::Pick::One(n),
        &note,
        WITHDRAWN_BY,
        &now_utc(),
    )?;
    kitchn_core::answer_delivered(home, held, task, &ns)?;
    Ok(Some(n))
}

/// Who a withdrawn approval question is recorded as answered by.
pub const WITHDRAWN_BY: &str = "kitchn";

/// Registers a request and its question in one step under the house lock:
/// refuses a second request while one waits, takes the next number, keeps
/// the request, then records the question. An answer claims under the same
/// lock, so it never sees the question without its request. The caller
/// announces the question afterwards.
///
/// # Errors
/// When a request already waits, or a record cannot be written.
fn register(
    home: &Home,
    meta: &mut TaskMeta,
    text: &str,
    destination: &Destination,
    payload: Value,
) -> Result<Question> {
    let options = [DO_ALL.to_owned(), NONE.to_owned()];
    let id = meta.id.clone();
    let asking = Asking {
        text,
        options: &options,
        recommended: None,
        action: Some(AskAction::Decision),
        about: Some(id.as_str()),
        incident: None,
        why: None,
        notes: &[],
    };
    let held = home.lock()?;
    if let Some(n) = open_question(home, &id)? {
        bail!(
            "already waiting on Q{n} for {}'s answer: nothing asked",
            crate::ask::owner(home)
        );
    }
    let next = kitchn_core::questions_checked(home, &id)?
        .iter()
        .map(|q| q.n)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let mut request = Request {
        question: next,
        text: text.to_owned(),
        run: run_of(meta),
        house: house_of(home),
        destination: destination.clone(),
        changes: payload,
    };
    save(home, &id, &request)?;
    let q = kitchn_core::ask_held(home, &held, meta, asking, &now_utc())?;
    if q.n != request.question || q.text != request.text {
        request.question = q.n;
        request.text.clone_from(&q.text);
        save(home, &id, &request)?;
    }
    Ok(q)
}

/// Reads the owner's answer to the request of `meta`'s task for
/// `payload`, once: `Ok` with the question's number only when the owner
/// answered [`DO_ALL`] to a question that listed exactly `payload`, asked
/// in the task's current run, and only the first time. Every other case is
/// an error, and the caller makes no change. The caller checks that it is
/// that task.
///
/// # Errors
/// When nothing was asked, it was asked in an earlier run, the changes
/// differ from those asked about, the question is unanswered or was
/// answered by someone else than the owner, the answer is not [`DO_ALL`],
/// or the approval was used already.
pub fn consume(
    home: &Home,
    meta: &TaskMeta,
    destination: &Destination,
    payload: &Value,
) -> Result<u32> {
    let task = &meta.id;
    // Decided under the house lock, against the task as it is now: a task
    // released or marked done since its caller loaded it approves nothing.
    let _held = home.lock()?;
    let current = home.load(task)?;
    if !current.is_open() {
        bail!("{task} was released: its approval is void; nothing was done");
    }
    if let Some(done) = &current.done {
        bail!(
            "{task} was marked done ({}): its approval is void; nothing was done",
            done.why
        );
    }
    let meta = &current;
    let request = load(home, task)?.with_context(|| {
        format!(
            "nothing was asked for {task}: ask for the owner's approval first; nothing was done"
        )
    })?;
    let n = request.question;
    if request.run != run_of(meta) {
        bail!(
            "Q{n} was asked in an earlier run of {task}: ask again in this one; nothing was done"
        );
    }
    if request.house != house_of(home) || &request.destination != destination {
        bail!(
            "Q{n} approved changes to {} ({}) from {}, not to {} ({}) from {}; nothing was done",
            request.destination.repo,
            request.destination.project,
            request.house,
            destination.repo,
            destination.project,
            house_of(home)
        );
    }
    if &request.changes != payload {
        bail!(
            "these changes differ from those Q{n} asked about: ask again with the list as it is now; nothing was done"
        );
    }
    let q = question(home, task, n)?
        .with_context(|| format!("{task} has no Q{n}: ask again; nothing was done"))?;
    if q.text != request.text {
        bail!("Q{n} is not the question asked for this approval: ask again; nothing was done");
    }
    let Some(answer) = q.delivered() else {
        bail!("Q{n} is not answered yet: wait for the answer; nothing was done");
    };
    if q.answered_by.as_deref() != Some("owner") {
        bail!(
            "Q{n} was answered by {}, and only the owner approves it; nothing was done",
            q.answered_by.as_deref().unwrap_or("nobody known")
        );
    }
    match Verdict::of(answer) {
        Verdict::All => {}
        Verdict::None => bail!("the owner answered Q{n} with \"{NONE}\": nothing was done"),
        Verdict::Changes => bail!(
            "the owner asked for changes in Q{n} ({answer}): revise the list and ask again; nothing was done"
        ),
    }
    let used = used_path(home, task, n);
    match kitchn_core::private::options()
        .write(true)
        .create_new(true)
        .open(&used)
    {
        Ok(_) => Ok(n),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!("the approval in Q{n} was used already: ask again for new changes")
        }
        Err(e) => Err(e).with_context(|| format!("writing {}", used.display())),
    }
}

/// Test helpers other modules share.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// The destination the tests' requests name.
    pub(crate) fn dest() -> Destination {
        Destination {
            project: "shop".into(),
            repo: "acme/shop".into(),
        }
    }

    /// Registers the request as [`request`] does, without a sous-chef to tell.
    pub(crate) fn asked(
        home: &Home,
        meta: &mut TaskMeta,
        changes: &[String],
        payload: Value,
    ) -> u32 {
        let text = question_text("the plan's issues", None, changes);
        register(home, meta, &text, &dest(), payload)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .n
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{asked, dest};
    use super::*;
    use serde_json::json;

    /// A house with a gardener task, its question file empty.
    fn house() -> (tempfile::TempDir, Home, TaskMeta) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta: TaskMeta = serde_json::from_value(json!({
            "id": "shop-plan-x", "role": "gardener", "repo": "acme/shop", "root": "/r",
            "agent": "claude", "block": "block:1"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, home, meta)
    }

    fn answer(home: &Home, meta: &mut TaskMeta, n: u32, text: &str, by: &str) {
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        let done = kitchn_core::answer(
            home,
            &held,
            meta,
            kitchn_core::Pick::One(n),
            text,
            by,
            "2026-12-21T10:05:00Z",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::answer_delivered(home, &held, &meta.id, &done)
            .unwrap_or_else(|e| unreachable!("{e}"));
    }

    fn list() -> (Vec<String>, Value) {
        (
            vec!["create issue \"Export\"".to_owned()],
            json!({"issues": ["Export"]}),
        )
    }

    fn err(r: Result<u32>) -> String {
        r.err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn the_question_shows_each_change_with_its_whole_text() {
        let text = question_text(
            "the plan's issues for acme/shop",
            Some("#<issue K> stands for the number issue K gets."),
            &[
                "create \"A\", with this body:\n\n## Goal\n\n- one\n".into(),
                "create \"B\"".into(),
            ],
        );
        assert_eq!(
            text,
            "Approve the plan's issues for acme/shop?\n\nExactly these changes, as they will be posted. #<issue K> stands for the number issue K gets.\n\n(1) create \"A\", with this body:\n\n## Goal\n\n- one\n\n(2) create \"B\"\n\nAnswer \"do all of it\" or \"none of it\", or say what to change: the list is then revised and asked again."
        );
    }

    #[test]
    fn an_approval_from_an_earlier_run_of_the_task_is_refused() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        let n = asked(&home, &mut meta, &changes, payload.clone());
        answer(&home, &mut meta, n, "do all of it", "owner");
        // Launched again under the same id: a new run.
        let (relaunched, ()) = home
            .update(&meta.id, |m| {
                m.extra.insert(RUN.into(), "run-2".into());
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(err(consume(&home, &relaunched, &dest(), &payload)).contains("earlier run"));
        assert!(!used_path(&home, &meta.id, n).exists(), "not used up");
    }

    #[test]
    fn a_task_released_or_done_after_the_answer_approves_nothing() {
        for settle in ["released", "done"] {
            let (_tmp, home, mut meta) = house();
            let (changes, payload) = list();
            let n = asked(&home, &mut meta, &changes, payload.clone());
            answer(&home, &mut meta, n, "do all of it", "owner");
            // The caller still holds the record it loaded before.
            let stale = meta.clone();
            home.update(&meta.id, |m| match settle {
                "released" => m.released_at = Some("2026-12-21T10:06:00Z".into()),
                _ => {
                    m.done = Some(kitchn_core::MarkedDone {
                        at: "2026-12-21T10:06:00Z".into(),
                        why: "settled".into(),
                    });
                }
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
            let e = err(consume(&home, &stale, &dest(), &payload));
            assert!(e.contains("approval is void"), "{settle}: {e}");
            assert!(!used_path(&home, &meta.id, n).exists(), "not used up");
        }
    }

    #[test]
    fn a_damaged_question_history_refuses_and_stays_as_it_was() {
        for damage in [&b"not json\n"[..], &b"\xff\n"[..]] {
            let (_tmp, home, mut meta) = house();
            let (changes, payload) = list();
            let n = asked(&home, &mut meta, &changes, payload.clone());
            answer(&home, &mut meta, n, "do all of it", "owner");
            let qpath = home.task_dir(&meta.id).join("questions.jsonl");
            let mut bytes = std::fs::read(&qpath).unwrap_or_default();
            bytes.extend_from_slice(damage);
            std::fs::write(&qpath, &bytes).unwrap_or_else(|e| unreachable!("{e}"));
            let request = std::fs::read(request_path(&home, &meta.id)).unwrap_or_default();
            // Nothing decided, asked again, withdrawn or approved from it.
            assert!(open_question(&home, &meta.id).is_err());
            let text = question_text("again", None, &changes);
            assert!(register(&home, &mut meta, &text, &dest(), payload.clone()).is_err());
            assert!(withdraw(&home, &meta.id, "x").is_err());
            assert!(consume(&home, &meta, &dest(), &payload).is_err());
            assert_eq!(std::fs::read(&qpath).unwrap_or_default(), bytes);
            assert_eq!(
                std::fs::read(request_path(&home, &meta.id)).unwrap_or_default(),
                request
            );
            assert!(!used_path(&home, &meta.id, n).exists());
        }
    }

    #[test]
    fn a_relaunch_withdraws_the_waiting_approval() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        let n = asked(&home, &mut meta, &changes, payload.clone());
        assert_eq!(withdraw(&home, &meta.id, "relaunched").ok(), Some(Some(n)));
        let q = question(&home, &meta.id, n)
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!("asked"));
        assert!(!q.is_open(), "closed, so no answer reaches the new run");
        assert_eq!(q.answer.as_deref(), Some("withdrawn: relaunched"));
        assert_eq!(q.answered_by.as_deref(), Some(WITHDRAWN_BY));
        // Nothing to withdraw now, and the withdrawal approves nothing.
        assert_eq!(withdraw(&home, &meta.id, "again").ok(), Some(None));
        assert!(err(consume(&home, &meta, &dest(), &payload)).contains("only the owner approves"));
        // No request at all: nothing withdrawn.
        let (_t2, other_home, other) = house();
        assert_eq!(withdraw(&other_home, &other.id, "x").ok(), Some(None));
    }

    #[test]
    fn an_unreadable_request_refuses_rather_than_reads_as_none() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        asked(&home, &mut meta, &changes, payload);
        std::fs::write(request_path(&home, &meta.id), "{ not json")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(open_question(&home, &meta.id).is_err());
        assert!(withdraw(&home, &meta.id, "x").is_err());
    }

    #[test]
    fn a_second_request_waits_for_the_first_answer() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        let n = asked(&home, &mut meta, &changes, payload.clone());
        let text = question_text("again", None, &changes);
        let again = register(&home, &mut meta, &text, &dest(), payload)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            again.contains(&format!("already waiting on Q{n}")),
            "{again}"
        );
        assert_eq!(
            kitchn_core::questions(&home, &meta.id).len(),
            1,
            "nothing asked"
        );
        // Kept before the question: the request names it.
        assert_eq!(open_question(&home, &meta.id).ok(), Some(Some(n)));
    }

    #[test]
    fn an_approval_for_another_destination_or_house_is_refused() {
        let (tmp, home, mut meta) = house();
        let (changes, payload) = list();
        let n = asked(&home, &mut meta, &changes, payload.clone());
        answer(&home, &mut meta, n, "do all of it", "owner");
        let elsewhere = Destination {
            project: "shop".into(),
            repo: "acme/other".into(),
        };
        let e = err(consume(&home, &meta, &elsewhere, &payload));
        assert!(e.contains("not to acme/other"), "{e}");
        // The same files seen from another house.
        let moved = tmp.path().join("other-house");
        std::fs::create_dir_all(&moved).unwrap_or_else(|e| unreachable!("{e}"));
        let other = Home::new(&moved);
        other.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        let from = home.task_dir(&meta.id);
        for f in [REQUEST, "questions.jsonl"] {
            std::fs::copy(from.join(f), other.task_dir(&meta.id).join(f))
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let e = err(consume(&other, &meta, &dest(), &payload));
        assert!(e.contains("other-house"), "{e}");
        // Neither used it up.
        assert_eq!(consume(&home, &meta, &dest(), &payload).ok(), Some(n));
    }

    #[test]
    fn answers_are_read_as_all_none_or_changes() {
        assert_eq!(Verdict::of("do all of it"), Verdict::All);
        assert_eq!(Verdict::of(" Do  all of it. "), Verdict::All);
        assert_eq!(Verdict::of("none of it"), Verdict::None);
        assert_eq!(Verdict::of("do all of it but drop #2"), Verdict::Changes);
        assert_eq!(Verdict::of("yes"), Verdict::Changes);
        assert_eq!(Verdict::of(""), Verdict::Changes);
    }

    #[test]
    fn the_owners_do_all_of_it_approves_once() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        let n = asked(&home, &mut meta, &changes, payload.clone());
        assert_eq!(open_question(&home, &meta.id).ok(), Some(Some(n)));
        answer(&home, &mut meta, n, "do all of it", "owner");
        assert_eq!(open_question(&home, &meta.id).ok(), Some(None));
        assert_eq!(consume(&home, &meta, &dest(), &payload).ok(), Some(n));
        assert!(
            err(consume(&home, &meta, &dest(), &payload)).contains("was used already"),
            "read once"
        );
    }

    #[test]
    fn nothing_is_approved_before_the_answer_or_without_a_request() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        assert!(err(consume(&home, &meta, &dest(), &payload)).contains("nothing was asked"));
        let n = asked(&home, &mut meta, &changes, payload.clone());
        assert!(
            err(consume(&home, &meta, &dest(), &payload))
                .contains(&format!("Q{n} is not answered yet"))
        );
    }

    #[test]
    fn none_of_it_or_free_text_is_never_an_approval() {
        for (said, why) in [
            ("none of it", "with \"none of it\""),
            ("only the first one", "asked for changes"),
        ] {
            let (_tmp, home, mut meta) = house();
            let (changes, payload) = list();
            let n = asked(&home, &mut meta, &changes, payload.clone());
            answer(&home, &mut meta, n, said, "owner");
            let e = err(consume(&home, &meta, &dest(), &payload));
            assert!(e.contains(why) && e.contains("nothing was done"), "{e}");
            assert!(!used_path(&home, &meta.id, n).exists());
        }
    }

    #[test]
    fn a_sous_chefs_answer_is_no_approval() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        let n = asked(&home, &mut meta, &changes, payload.clone());
        answer(&home, &mut meta, n, "do all of it", "sous-chef");
        assert!(
            err(consume(&home, &meta, &dest(), &payload)).contains("only the owner approves it")
        );
    }

    #[test]
    fn changes_other_than_those_asked_about_are_refused() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        let n = asked(&home, &mut meta, &changes, payload);
        answer(&home, &mut meta, n, "do all of it", "owner");
        let other = json!({"issues": ["Export", "Import"]});
        assert!(
            err(consume(&home, &meta, &dest(), &other))
                .contains("differ from those Q1 asked about")
        );
    }

    #[test]
    fn a_question_edited_after_the_request_is_refused() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        let n = asked(&home, &mut meta, &changes, payload.clone());
        answer(&home, &mut meta, n, "do all of it", "owner");
        let mut request = load(&home, &meta.id)
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!("saved"));
        request.text = "Approve something else?".into();
        save(&home, &meta.id, &request).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(err(consume(&home, &meta, &dest(), &payload)).contains("not the question asked"));
    }
}
