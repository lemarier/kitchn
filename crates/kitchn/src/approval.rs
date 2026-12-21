//! The owner's approval of a gardener's or an issue drafter's outward
//! steps, through the board's questions.
//!
//! kitchn composes the question itself from the exact list of changes and
//! asks it as `kitchn ask` would (`--action decision`, about the asking
//! task, the options [`DO_ALL`] and [`NONE`], or free text). The changes
//! are kept beside the question number in the task's folder. The outward
//! command then reads the owner's answer once: it goes ahead only on
//! [`DO_ALL`] for that very list, given by the owner, and never twice. A
//! free-text answer is never an approval: the worker revises and asks again,
//! which makes a new question for a new list.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Asking, Home, Question, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The answer that approves every listed change.
pub const DO_ALL: &str = "do all of it";

/// The answer that declines every listed change.
pub const NONE: &str = "none of it";

/// The request's file in the task's folder.
const REQUEST: &str = "approval.json";

/// What was asked: the question and the changes it lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Request {
    /// The question's number within the task.
    question: u32,
    /// Its text, as asked.
    text: String,
    /// The changes, as the outward command will make them.
    changes: Value,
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

/// The question for `changes`, on one line: what they are for, then each
/// change numbered.
#[must_use]
pub fn question_text(what: &str, changes: &[String]) -> String {
    let list = changes
        .iter()
        .zip(1..)
        .map(|(c, n)| format!("({n}) {c}"))
        .collect::<Vec<_>>()
        .join(" ");
    let text = format!(
        "Approve {what}? Exactly these changes: {list} Answer \"{DO_ALL}\" or \"{NONE}\", \
         or say what to change: the list is then revised and asked again."
    );
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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
    fs::write(&tmp, format!("{json}\n")).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// Question `n` of `task`.
fn question(home: &Home, task: &TaskId, n: u32) -> Option<Question> {
    kitchn_core::questions(home, task)
        .into_iter()
        .find(|q| q.n == n)
}

/// The number of `task`'s approval question while it waits for its answer
/// (none recorded, or one not yet delivered): only the owner answers it.
#[must_use]
pub fn open_question(home: &Home, task: &TaskId) -> Option<u32> {
    let request = load(home, task).ok().flatten()?;
    question(home, task, request.question)
        .filter(Question::is_open)
        .map(|q| q.n)
}

/// Asks the owner, through the board's questions, to approve `changes`
/// (one line each) for `meta`'s task; `payload` is the same changes as the
/// outward command will make them, which [`consume`] compares. Refused
/// while an earlier request still waits for its answer.
///
/// # Errors
/// When there is nothing to approve, an earlier request is open, or the
/// question or the request cannot be recorded.
pub fn request(
    home: &Home,
    meta: &mut TaskMeta,
    what: &str,
    changes: &[String],
    payload: Value,
) -> Result<Question> {
    if changes.is_empty() {
        bail!("nothing to approve");
    }
    let owner = crate::ask::owner(home);
    if let Some(n) = open_question(home, &meta.id) {
        bail!("Q{n} still waits for {owner}'s answer: wait for it before asking again");
    }
    let text = question_text(what, changes);
    let options = [DO_ALL.to_owned(), NONE.to_owned()];
    let id = meta.id.clone();
    let who = crate::ask::label(meta);
    let asking = Asking {
        text: &text,
        options: &options,
        recommended: None,
        action: Some(AskAction::Decision),
        about: Some(id.as_str()),
    };
    let count = changes.len();
    // Kept before the question is recorded, under the number it will get
    // (only this task asks its own questions), so the question is never
    // open without its request: only the owner may answer it from the
    // start, and a retry after a failed notice is refused as still open.
    let next = kitchn_core::questions(home, &id)
        .iter()
        .map(|q| q.n)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let mut request = Request {
        question: next,
        text: text.clone(),
        changes: payload,
    };
    save(home, &id, &request)?;
    let q = crate::ask::ask_worker(home, meta, asking, |q| {
        format!(
            "kitchn approval request from {who} ({id}), Q{n}: {what}, {count} change(s), listed on the board's Questions tab. Only {owner} answers it there; if they answer you in your tab, relay their words with: kitchn answer {id} --q {n} --by owner --relayed \"<their words>\"",
            n = q.n
        )
    })?;
    if q.n != request.question || q.text != request.text {
        request.question = q.n;
        request.text.clone_from(&q.text);
        save(home, &id, &request)?;
    }
    Ok(q)
}

/// Reads the owner's answer to `task`'s request for `payload`, once: `Ok`
/// with the question's number only when the owner answered [`DO_ALL`] to a
/// question that listed exactly `payload`, and only the first time. Every
/// other case is an error, and the caller makes no change.
///
/// # Errors
/// When nothing was asked, the changes differ from those asked about, the
/// question is unanswered or was answered by someone else than the owner,
/// the answer is not [`DO_ALL`], or the approval was used already.
pub fn consume(home: &Home, task: &TaskId, payload: &Value) -> Result<u32> {
    let request = load(home, task)?.with_context(|| {
        format!(
            "nothing was asked for {task}: ask for the owner's approval first; nothing was done"
        )
    })?;
    let n = request.question;
    if &request.changes != payload {
        bail!(
            "these changes differ from those Q{n} asked about: ask again with the list as it is now; nothing was done"
        );
    }
    let q = question(home, task, n)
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
    match fs::OpenOptions::new()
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

    /// Records the request as [`request`] does, without a sous-chef to tell.
    pub(crate) fn asked(
        home: &Home,
        meta: &mut TaskMeta,
        changes: &[String],
        payload: Value,
    ) -> u32 {
        let text = question_text("the plan's issues", changes);
        let options = [DO_ALL.to_owned(), NONE.to_owned()];
        let id = meta.id.clone();
        let asking = Asking {
            text: &text,
            options: &options,
            recommended: None,
            action: Some(AskAction::Decision),
            about: Some(id.as_str()),
        };
        let q = kitchn_core::ask(home, meta, asking, "2026-12-21T10:00:00Z")
            .unwrap_or_else(|e| unreachable!("{e}"));
        save(
            home,
            &meta.id,
            &Request {
                question: q.n,
                text: q.text.clone(),
                changes: payload,
            },
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        q.n
    }
}

#[cfg(test)]
mod tests {
    use super::testing::asked;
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
    fn the_question_lists_each_change_on_one_line() {
        let text = question_text(
            "the plan's issues for acme/shop",
            &["create \"A\"\nwith a body".into(), "create \"B\"".into()],
        );
        assert_eq!(
            text,
            "Approve the plan's issues for acme/shop? Exactly these changes: (1) create \"A\" with a body (2) create \"B\" Answer \"do all of it\" or \"none of it\", or say what to change: the list is then revised and asked again."
        );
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
        assert_eq!(open_question(&home, &meta.id), Some(n));
        answer(&home, &mut meta, n, "do all of it", "owner");
        assert_eq!(open_question(&home, &meta.id), None);
        assert_eq!(consume(&home, &meta.id, &payload).ok(), Some(n));
        assert!(
            err(consume(&home, &meta.id, &payload)).contains("was used already"),
            "read once"
        );
    }

    #[test]
    fn nothing_is_approved_before_the_answer_or_without_a_request() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        assert!(err(consume(&home, &meta.id, &payload)).contains("nothing was asked"));
        let n = asked(&home, &mut meta, &changes, payload.clone());
        assert!(
            err(consume(&home, &meta.id, &payload)).contains(&format!("Q{n} is not answered yet"))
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
            let e = err(consume(&home, &meta.id, &payload));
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
        assert!(err(consume(&home, &meta.id, &payload)).contains("only the owner approves it"));
    }

    #[test]
    fn changes_other_than_those_asked_about_are_refused() {
        let (_tmp, home, mut meta) = house();
        let (changes, payload) = list();
        let n = asked(&home, &mut meta, &changes, payload);
        answer(&home, &mut meta, n, "do all of it", "owner");
        let other = json!({"issues": ["Export", "Import"]});
        assert!(err(consume(&home, &meta.id, &other)).contains("differ from those Q1 asked about"));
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
        assert!(err(consume(&home, &meta.id, &payload)).contains("not the question asked"));
    }
}
