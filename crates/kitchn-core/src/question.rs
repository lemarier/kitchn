//! Questions a worker asks the sous-chef, and their answers.
//!
//! Each task keeps `questions.jsonl`: one record per question, rewritten when
//! it is answered. A task's `question_at` field marks one still open.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::home::{Home, HouseLock};
use crate::lines::{self, Lines};
use crate::task::{TaskId, TaskMeta};

/// One question and, once given, its answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// 1, 2, … within the task.
    pub n: u32,
    /// The task that asked.
    pub task: TaskId,
    /// When it was asked (UTC).
    pub asked_at: String,
    /// The question.
    pub text: String,
    /// When it was answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<String>,
    /// The answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Who answered: `sous-chef` or `owner`; [`WITHDRAWN_BY`] when kitchn
    /// withdrew it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
    /// The answers the asker offers, in order: each the pick itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// What an option does, by its number from 1, for those the asker
    /// described.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<u32, String>,
    /// The background the asker gives, apart from the question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Which option the asker recommends, from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<u32>,
    /// What answering yes would do, so the board can show what it touches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<AskAction>,
    /// The task it is about, when not the asker (a sous-chef asking about a cook).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Its answer is recorded but not yet known to be delivered: a retry
    /// delivers it again. Records from before this mark were delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delivering: bool,
    /// The failure it asks about, when kitchn asks about a stuck task: an
    /// answer acts on that task and incident only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident: Option<IncidentRef>,
}

/// One failure of one task, as a question names it: the task, the run it
/// failed in and the incident's number within the task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentRef {
    /// The stuck task.
    pub task: TaskId,
    /// The run it failed in: when that run started (UTC).
    pub run: String,
    /// The incident's number within the task, from 1.
    pub n: u32,
}

/// What a question asks permission for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum AskAction {
    /// Push commits to an existing branch or pull request.
    Push,
    /// Push a branch and open its pull request.
    Pr,
    /// Restart a worker.
    Restart,
    /// Remove a worktree, branch or tab.
    Cleanup,
    /// A choice that changes no outside state.
    Decision,
    /// Post a review on a pull request as the owner's own: only kitchn
    /// asks it, about a settled review.
    Post,
}

impl AskAction {
    /// Its name on the command line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Pr => "pr",
            Self::Restart => "restart",
            Self::Cleanup => "cleanup",
            Self::Decision => "decision",
            Self::Post => "post",
        }
    }
}

impl std::fmt::Display for AskAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.as_str())
    }
}

impl std::str::FromStr for AskAction {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "push" => Ok(Self::Push),
            "pr" => Ok(Self::Pr),
            "restart" => Ok(Self::Restart),
            "cleanup" => Ok(Self::Cleanup),
            "decision" => Ok(Self::Decision),
            "post" => Ok(Self::Post),
            other => Err(Error::Invalid(format!(
                "unknown action {other:?}: use push, pr, restart, cleanup, decision or post"
            ))),
        }
    }
}

/// A question being asked: its text and the answers it offers.
#[derive(Debug, Clone, Copy)]
pub struct Asking<'a> {
    /// The question.
    pub text: &'a str,
    /// The answers offered, in order (may be empty: a free answer).
    pub options: &'a [String],
    /// What each option does, in the options' order: `None` for one the
    /// asker did not describe; may be shorter than the options.
    pub notes: &'a [Option<String>],
    /// The background, apart from the question.
    pub why: Option<&'a str>,
    /// Which option is recommended, from 1.
    pub recommended: Option<u32>,
    /// What answering yes would do.
    pub action: Option<AskAction>,
    /// The task it is about, when not the asker.
    pub about: Option<&'a str>,
    /// The failure it asks about, for a stuck task's question.
    pub incident: Option<&'a IncidentRef>,
}

impl<'a> Asking<'a> {
    /// A question with no offered answers.
    #[must_use]
    pub const fn text(text: &'a str) -> Self {
        Self {
            text,
            options: &[],
            notes: &[],
            why: None,
            recommended: None,
            action: None,
            about: None,
            incident: None,
        }
    }
}

impl Question {
    /// Its first line, cut to 80 characters: how a list names it.
    #[must_use]
    pub fn first_line(&self) -> String {
        first_line(&self.text)
    }

    /// Whether it still waits for an answer: none recorded, or one recorded
    /// whose delivery was not confirmed.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.answered_at.is_none() || self.delivering
    }

    /// Its answer, once delivered.
    #[must_use]
    pub fn delivered(&self) -> Option<&str> {
        self.answer.as_deref().filter(|_| !self.is_open())
    }

    /// Why kitchn withdrew it ([`withdraw`]), if it did.
    #[must_use]
    pub fn withdrawn(&self) -> Option<&str> {
        let by_kitchn = self.answered_by.as_deref() == Some(WITHDRAWN_BY);
        self.delivered()
            .filter(|_| by_kitchn)?
            .strip_prefix(WITHDRAWN)
    }

    /// Why it takes no answer, once it is closed.
    fn closed(&self) -> Option<Error> {
        let n = self.n;
        if let Some(why) = self.withdrawn() {
            return Some(Error::Withdrawn {
                n,
                why: why.to_owned(),
            });
        }
        let answer = self.delivered()?.to_owned();
        Some(Error::AlreadyAnswered { n, answer })
    }
}

fn path(home: &Home, id: &TaskId) -> PathBuf {
    home.task_dir(id).join("questions.jsonl")
}

/// A task's questions, and what of the file did not read: for what acts on
/// a task that asks nothing.
///
/// # Errors
/// [`Error::Read`] when the file exists but cannot be read.
pub fn read(home: &Home, id: &TaskId) -> Result<Lines<Question>> {
    lines::read(path(home, id), |l| l.into(), |_| true)
}

/// A task's questions, oldest first. Unreadable lines are skipped.
#[must_use]
pub fn questions(home: &Home, id: &TaskId) -> Vec<Question> {
    fs::read_to_string(path(home, id))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// A task's questions, oldest first, refusing a file that cannot be read
/// whole: unreadable bytes or a line that is not a question. What decides
/// an approval, or is rewritten, uses this, so nothing is lost or misread.
///
/// # Errors
/// When the file cannot be read, is not UTF-8, or has a malformed line.
pub fn questions_checked(home: &Home, id: &TaskId) -> Result<Vec<Question>> {
    let p = path(home, id);
    let text = match fs::read_to_string(&p) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(Error::Read { path: p, source }),
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            serde_json::from_str(l).map_err(|source| Error::Record {
                path: p.clone(),
                source,
            })
        })
        .collect()
}

fn write_all(home: &Home, id: &TaskId, all: &[Question]) -> Result<()> {
    let p = path(home, id);
    if let Some(dir) = p.parent() {
        crate::private::create_dir_all(dir).map_err(|source| Error::Write {
            path: dir.to_path_buf(),
            source,
        })?;
    }
    let mut text = String::new();
    for q in all {
        let line = serde_json::to_string(q).map_err(|source| Error::Record {
            path: p.clone(),
            source,
        })?;
        text.push_str(&crate::redact(&line));
        text.push('\n');
    }
    let tmp = p.with_extension("jsonl.tmp");
    crate::private::write(&tmp, text).map_err(|source| Error::Write {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, &p).map_err(|source| Error::Write { path: p, source })
}

/// Records a new question and marks the task as waiting (`question_at`).
///
/// # Errors
/// When the task or its questions cannot be written.
pub fn ask(home: &Home, meta: &mut TaskMeta, asking: Asking<'_>, now: &str) -> Result<Question> {
    let q = record(home, &meta.id, asking, now)?;
    // Only the mark, over the record as it is now.
    *meta = home
        .update(&meta.id, |m| {
            m.extra.insert("question_at".into(), now.into());
        })?
        .0;
    Ok(q)
}

/// [`ask`] while the caller holds the house lock, so it can keep other
/// records in step with the question in the same hold.
///
/// # Errors
/// When the task or its questions cannot be written.
pub fn ask_held(
    home: &Home,
    held: &HouseLock,
    meta: &mut TaskMeta,
    asking: Asking<'_>,
    now: &str,
) -> Result<Question> {
    let id = meta.id.clone();
    let q = edit(home, held, &id, |all| Ok(push(all, &id, asking, now)))?;
    *meta = home
        .update_held(held, &id, |m| {
            m.extra.insert("question_at".into(), now.into());
        })?
        .0;
    Ok(q)
}

/// Records a new question under `id`, which need not be a task (a
/// sous-chef's questions to the owner are kept under `<project>-sous`).
///
/// # Errors
/// When the questions cannot be written.
pub fn record(home: &Home, id: &TaskId, asking: Asking<'_>, now: &str) -> Result<Question> {
    let held = home.lock()?;
    edit(home, &held, id, |all| Ok(push(all, id, asking, now)))
}

/// [`record`] for a caller that already holds the house lock, so a
/// question and the record change that asks it are one step.
///
/// # Errors
/// When the questions cannot be written.
pub fn record_held(
    home: &Home,
    held: &HouseLock,
    id: &TaskId,
    asking: Asking<'_>,
    now: &str,
) -> Result<Question> {
    edit(home, held, id, |all| Ok(push(all, id, asking, now)))
}

/// The one way the questions file changes: read, change and write it
/// while the house lock is held, so no writer saves a copy it read before
/// another writer's change. Nothing is written when `change` fails, or when
/// the file cannot be read whole ([`questions_checked`]).
fn edit<T>(
    home: &Home,
    _held: &HouseLock,
    id: &TaskId,
    change: impl FnOnce(&mut Vec<Question>) -> Result<T>,
) -> Result<T> {
    // A file it cannot read whole is never rewritten from what it could.
    let mut all = questions_checked(home, id)?;
    let out = change(&mut all)?;
    write_all(home, id, &all)?;
    Ok(out)
}

/// Adds a new question to `all`, numbered after the last.
fn push(all: &mut Vec<Question>, id: &TaskId, asking: Asking<'_>, now: &str) -> Question {
    let n = all.iter().map(|q| q.n).max().unwrap_or(0).saturating_add(1);
    // Each option with its note, the empty ones dropped together.
    let offered: Vec<(&str, Option<&str>)> = asking
        .options
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let note = asking
                .notes
                .get(i)
                .and_then(Option::as_deref)
                .map(str::trim)
                .filter(|t| !t.is_empty());
            (o.trim(), note)
        })
        .filter(|(o, _)| !o.is_empty())
        .collect();
    let q = Question {
        n,
        task: id.clone(),
        asked_at: now.to_owned(),
        text: asking.text.trim().to_owned(),
        answered_at: None,
        answer: None,
        answered_by: None,
        options: offered.iter().map(|(o, _)| (*o).to_owned()).collect(),
        notes: (1..)
            .zip(&offered)
            .filter_map(|(n, (_, note))| Some((n, (*note)?.to_owned())))
            .collect(),
        why: asking
            .why
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(str::to_owned),
        recommended: asking.recommended,
        action: asking.action,
        about: asking.about.map(str::to_owned),
        delivering: false,
        incident: asking.incident.cloned(),
    };
    all.push(q.clone());
    q
}

/// The longest first line [`Error::SeveralOpen`] lists of a question.
const LISTED: usize = 80;

/// `text`'s first line, cut to [`LISTED`] characters.
fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= LISTED {
        return line.to_owned();
    }
    let cut: String = line.chars().take(LISTED - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Which question an answer is for: always one, so an answer never
/// settles a question it was not written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// Question `n` alone.
    One(u32),
    /// The one open question but `except`: refused when none or several
    /// are open (a record that does not read whole is refused by every
    /// pick).
    Sole {
        /// A question this answer leaves open and does not count.
        except: Option<u32>,
    },
}

/// Claims the task's questions for an answer (see [`claim`]) and, once
/// none is left waiting, clears `question_at`. The caller holds the house
/// lock, delivers the answer, then marks it [`delivered`].
///
/// # Errors
/// As [`claim`]; also when the task record cannot be written.
pub fn answer(
    home: &Home,
    held: &HouseLock,
    meta: &mut TaskMeta,
    pick: Pick,
    text: &str,
    by: &str,
    now: &str,
) -> Result<Vec<u32>> {
    let answered = claim(home, held, &meta.id, pick, text, by, now)?;
    let waiting = questions(home, &meta.id)
        .iter()
        .any(|q| q.answered_at.is_none());
    *meta = home
        .update_held(held, &meta.id, |m| {
            if !waiting {
                m.extra.remove("question_at");
            }
        })?
        .0;
    Ok(answered)
}

/// Records `text` as the answer to the questions `pick` names under `id`
/// (see [`record`]), marked as being delivered. A question whose answer
/// was delivered is refused; one still being delivered (a delivery that
/// failed or stopped) is claimed again, so a retry delivers it. Under the
/// held house lock: hold it until [`delivered`], and of two answers to one
/// question exactly one is delivered. Returns the numbers claimed.
///
/// # Errors
/// [`Error::AlreadyAnswered`] for a question whose answer was delivered,
/// [`Error::Withdrawn`] for one kitchn withdrew,
/// [`Error::NoQuestion`] for a number never asked, [`Error::NothingOpen`]
/// when no question is open for [`Pick::Sole`],
/// [`Error::SeveralOpen`] when several are for [`Pick::Sole`];
/// otherwise when the questions cannot be written.
pub fn claim(
    home: &Home,
    held: &HouseLock,
    id: &TaskId,
    pick: Pick,
    text: &str,
    by: &str,
    now: &str,
) -> Result<Vec<u32>> {
    edit(home, held, id, |all| {
        let picked: Vec<u32> = match pick {
            Pick::One(n) => {
                let q = all
                    .iter()
                    .find(|q| q.n == n)
                    .ok_or_else(|| Error::NoQuestion {
                        task: id.to_string(),
                        n,
                    })?;
                if let Some(closed) = q.closed() {
                    return Err(closed);
                }
                vec![n]
            }
            Pick::Sole { except } => {
                let open: Vec<&Question> = all
                    .iter()
                    .filter(|q| q.is_open() && except != Some(q.n))
                    .collect();
                if let [_, _, ..] = open.as_slice() {
                    return Err(Error::SeveralOpen {
                        task: id.to_string(),
                        count: open.len(),
                        listed: open
                            .iter()
                            .map(|q| format!("Q{} {}", q.n, q.first_line()))
                            .collect::<Vec<_>>()
                            .join(" · "),
                    });
                }
                open.iter().map(|q| q.n).collect()
            }
        };
        if picked.is_empty() {
            return Err(Error::NothingOpen {
                task: id.to_string(),
            });
        }
        for q in all.iter_mut().filter(|q| picked.contains(&q.n)) {
            q.answered_at = Some(now.to_owned());
            q.answer = Some(text.trim().to_owned());
            q.answered_by = Some(by.to_owned());
            q.delivering = true;
        }
        Ok(picked)
    })
}

/// Marks the answers to questions `ns` under `id` delivered (see [`claim`]).
///
/// # Errors
/// When the questions cannot be written.
pub fn delivered(home: &Home, held: &HouseLock, id: &TaskId, ns: &[u32]) -> Result<()> {
    edit(home, held, id, |all| {
        for q in all.iter_mut().filter(|q| ns.contains(&q.n)) {
            q.delivering = false;
        }
        Ok(())
    })
}

/// Records an answer that needs no delivery (the asker knows it already):
/// [`claim`] and [`delivered`] in one hold of the house lock.
///
/// # Errors
/// As [`claim`].
pub fn answer_open(
    home: &Home,
    id: &TaskId,
    pick: Pick,
    text: &str,
    by: &str,
    now: &str,
) -> Result<Vec<u32>> {
    let held = home.lock()?;
    let answered = claim(home, &held, id, pick, text, by, now)?;
    delivered(home, &held, id, &answered)?;
    Ok(answered)
}

/// Who a withdrawn question is recorded as closed by.
pub const WITHDRAWN_BY: &str = "kitchn";

/// How a withdrawn question's recorded text starts, before why.
const WITHDRAWN: &str = "withdrawn: ";

/// Closes question `n` under `id` as withdrawn by kitchn, saying `why`: kept
/// as history, never delivered, nobody's answer. Whether it was open: one
/// that is closed or was never asked is left as it is.
///
/// # Errors
/// When the questions cannot be read or written.
pub fn withdraw(
    home: &Home,
    held: &HouseLock,
    id: &TaskId,
    n: u32,
    why: &str,
    now: &str,
) -> Result<bool> {
    let open = |q: &Question| q.n == n && q.is_open();
    if !questions_checked(home, id)?.iter().any(open) {
        return Ok(false);
    }
    edit(home, held, id, |all| {
        for q in all.iter_mut().filter(|q| open(q)) {
            q.answered_at = Some(now.to_owned());
            q.answer = Some(format!("{WITHDRAWN}{}", why.trim()));
            q.answered_by = Some(WITHDRAWN_BY.to_owned());
            q.delivering = false;
        }
        Ok(true)
    })
}

/// Refuses an answer to question `n` under `id` when it has a delivered
/// answer: checked before anything else, so the refusal says so whatever
/// else stands in the way. [`claim`] checks again under the lock.
///
/// # Errors
/// [`Error::AlreadyAnswered`] with the answer it has, [`Error::Withdrawn`]
/// when kitchn withdrew it.
pub fn not_answered(home: &Home, id: &TaskId, n: u32) -> Result<()> {
    questions(home, id)
        .iter()
        .find(|q| q.n == n)
        .and_then(Question::closed)
        .map_or(Ok(()), Err)
}

/// Every open question of the open tasks, oldest first.
#[must_use]
pub fn open_questions(home: &Home, tasks: &[TaskMeta]) -> Vec<Question> {
    let mut all: Vec<Question> = tasks
        .iter()
        .flat_map(|m| questions(home, &m.id))
        .filter(Question::is_open)
        .collect();
    all.sort_by(|a, b| a.asked_at.cmp(&b.asked_at));
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::{Agent, Role};
    use std::collections::BTreeMap;

    fn task(home: &Home) -> TaskMeta {
        let m = TaskMeta {
            id: TaskId::new("r-i1").unwrap_or_else(|e| unreachable!("{e}")),
            role: Role::Cook,
            repo: "o/r".into(),
            root: "/r".into(),
            worktree: None,
            agent: Agent::Claude,
            window: None,
            block: None,
            issue: Some(1),
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: BTreeMap::new(),
        };
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        m
    }

    #[test]
    fn sole_takes_the_one_open_question_and_refuses_none_or_several() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("r-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let sole = |text: &str| {
            answer_open(&home, &id, Pick::Sole { except: None }, text, "owner", "t2")
                .map_err(|e| e.to_string())
        };
        assert_eq!(sole("yes"), Err("r-sous has no open question".to_owned()));
        for text in ["Ship it?", "Rename it?"] {
            record(&home, &id, Asking::text(text), "t1").unwrap_or_else(|e| unreachable!("{e}"));
        }
        assert_eq!(
            sole("yes"),
            Err(
                "r-sous has 2 open questions; pass --q <n> to answer one: Q1 Ship it? · Q2 Rename it?"
                    .to_owned()
            )
        );
        // A long question is listed by its first line, cut short.
        assert_eq!(first_line(&"word ".repeat(30)).chars().count(), LISTED);
        assert_eq!(first_line("Ship it?\nIt waits on CI."), "Ship it?");
        assert_eq!(first_line(""), "");
        assert!(questions(&home, &id).iter().all(Question::is_open));
        answer_open(&home, &id, Pick::One(1), "no", "owner", "t2")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(sole("keep it"), Ok(()).map(|()| vec![2]));
        let answers: Vec<Option<String>> = questions(&home, &id)
            .into_iter()
            .map(|q| q.answer)
            .collect();
        assert_eq!(answers, [Some("no".to_owned()), Some("keep it".to_owned())]);
    }

    #[test]
    fn questions_and_answers_are_kept_without_secrets() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("r-sous").unwrap_or_else(|e| unreachable!("{e}"));
        record(
            &home,
            &id,
            Asking::text("Use OPENAI_API_KEY=sk-proj-0123456789abcdefghijklmn here?"),
            "t1",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        answer_open(
            &home,
            &id,
            Pick::Sole { except: None },
            "yes, password: hunter2",
            "owner",
            "t2",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let p = path(&home, &id);
        let text = fs::read_to_string(&p).unwrap_or_default();
        assert!(
            !text.contains("sk-proj") && !text.contains("hunter2"),
            "{text}"
        );
        let q = questions(&home, &id);
        assert_eq!(
            q.first().map(|q| q.text.as_str()),
            Some("Use OPENAI_API_KEY=[redacted] here?")
        );
        let mode = fs::metadata(&p)
            .map(|m| m.permissions().mode() & 0o777)
            .ok();
        assert_eq!(mode, Some(0o600));
    }

    #[test]
    fn sole_refuses_a_record_with_a_line_that_does_not_read() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("r-sous").unwrap_or_else(|e| unreachable!("{e}"));
        record(&home, &id, Asking::text("Ship it?"), "t1").unwrap_or_else(|e| unreachable!("{e}"));
        let p = path(&home, &id);
        let mut text = fs::read_to_string(&p).unwrap_or_else(|e| unreachable!("{e}"));
        text.push_str("not json\n");
        fs::write(&p, &text).unwrap_or_else(|e| unreachable!("{e}"));
        let refused = answer_open(
            &home,
            &id,
            Pick::Sole { except: None },
            "yes",
            "owner",
            "t2",
        );
        assert!(matches!(refused, Err(Error::Record { .. })), "{refused:?}");
        assert_eq!(fs::read_to_string(&p).ok(), Some(text), "left as it was");
    }

    #[test]
    fn sole_leaves_out_the_question_it_excepts() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("r-sous").unwrap_or_else(|e| unreachable!("{e}"));
        for text in ["Ship it?", "Approve the issues?"] {
            record(&home, &id, Asking::text(text), "t1").unwrap_or_else(|e| unreachable!("{e}"));
        }
        let sole = |except| {
            answer_open(&home, &id, Pick::Sole { except }, "no", "owner", "t2")
                .map_err(|e| e.to_string())
        };
        assert_eq!(sole(Some(2)), Ok(vec![1]));
        let open: Vec<u32> = questions(&home, &id)
            .iter()
            .filter(|q| q.is_open())
            .map(|q| q.n)
            .collect();
        assert_eq!(open, [2], "the excepted one stays open");
        assert_eq!(sole(Some(2)), Err("r-sous has no open question".to_owned()));
    }

    #[test]
    fn ask_then_answer_round_trip() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = task(&home);
        let q = ask(&home, &mut m, Asking::text(" Push the O-23 fix? "), "t1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((q.n, q.text.as_str()), (1, "Push the O-23 fix?"));
        assert_eq!(
            home.load(&m.id)
                .ok()
                .and_then(|m| m.extra_str("question_at"))
                .as_deref(),
            Some("t1")
        );
        assert_eq!(open_questions(&home, std::slice::from_ref(&m)).len(), 1);
        let done = answer_now(
            &home,
            &mut m,
            Pick::Sole { except: None },
            "No: the sous-chef pushes",
            "owner",
            "t2",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(done, vec![1]);
        assert_eq!(
            open_questions(&home, std::slice::from_ref(&m)),
            [] as [Question; 0]
        );
        assert!(
            home.load(&m.id)
                .ok()
                .and_then(|m| m.extra_str("question_at"))
                .is_none()
        );
        assert_eq!(
            questions(&home, &m.id)
                .first()
                .and_then(|q| q.answered_by.clone())
                .as_deref(),
            Some("owner")
        );
    }

    #[test]
    fn answer_with_nothing_open_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = task(&home);
        let open = Pick::Sole { except: None };
        assert!(matches!(
            answer_now(&home, &mut m, open, "x", "owner", "t"),
            Err(Error::NothingOpen { task }) if task == "r-i1"
        ));
        assert!(matches!(
            answer_now(&home, &mut m, Pick::One(4), "x", "owner", "t"),
            Err(Error::NoQuestion { n: 4, .. })
        ));
        assert_eq!(questions(&home, &m.id), [] as [Question; 0]);
    }

    #[test]
    fn an_answered_question_is_refused_with_its_answer_and_keeps_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = task(&home);
        ask(&home, &mut m, Asking::text("Switch?"), "t1").unwrap_or_else(|e| unreachable!("{e}"));
        let first = answer_now(&home, &mut m, Pick::One(1), "yes, after", "owner", "t2");
        assert_eq!(first.ok(), Some(vec![1]));
        let again = answer_now(&home, &mut m, Pick::One(1), "yes, after", "owner", "t3");
        let Err(e) = again else {
            unreachable!("answered twice: {again:?}")
        };
        assert_eq!(e.to_string(), "Q1 is already answered: yes, after");
        // Without a number, nothing is open to take it either.
        assert!(matches!(
            answer_now(
                &home,
                &mut m,
                Pick::Sole { except: None },
                "yes",
                "owner",
                "t4"
            ),
            Err(Error::NothingOpen { .. })
        ));
        let q = questions(&home, &m.id);
        assert_eq!(
            q.first()
                .map(|q| (q.answer.as_deref(), q.answered_at.as_deref())),
            Some((Some("yes, after"), Some("t2")))
        );
    }

    /// [`answer`] and [`delivered`] in one hold of the lock, as a caller
    /// whose delivery worked.
    fn answer_now(
        home: &Home,
        m: &mut TaskMeta,
        pick: Pick,
        text: &str,
        by: &str,
        now: &str,
    ) -> Result<Vec<u32>> {
        let held = home.lock()?;
        let ns = answer(home, &held, m, pick, text, by, now)?;
        delivered(home, &held, &m.id, &ns)?;
        Ok(ns)
    }

    #[test]
    fn of_concurrent_answers_to_one_question_exactly_one_is_recorded() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let id = TaskId::new("eu-sous").unwrap_or_else(|e| unreachable!("{e}"));
        for pick in [Pick::One(1), Pick::Sole { except: None }] {
            let q = record(&Home::new(tmp.path()), &id, Asking::text("Q?"), "t1")
                .unwrap_or_else(|e| unreachable!("{e}"));
            let wins: Vec<String> = std::thread::scope(|s| {
                let runs: Vec<_> = (0..8)
                    .map(|i| {
                        let (home, id) = (Home::new(tmp.path()), id.clone());
                        s.spawn(move || {
                            answer_open(&home, &id, pick, &format!("a{i}"), "owner", "t2")
                                .map(|_| format!("a{i}"))
                        })
                    })
                    .collect();
                runs.into_iter()
                    .filter_map(|r| r.join().ok().and_then(Result::ok))
                    .collect()
            });
            assert_eq!(wins.len(), 1, "{pick:?}: {wins:?}");
            let stored = questions(&Home::new(tmp.path()), &id);
            assert_eq!(
                stored
                    .iter()
                    .find(|s| s.n == q.n)
                    .and_then(|q| q.answer.clone()),
                wins.first().cloned()
            );
        }
    }

    #[test]
    fn concurrent_asks_and_answers_lose_no_change() {
        // An ask that read the file before an answer was saved used to write
        // its old copy back, opening the answered question again.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let id = TaskId::new("eu-sous").unwrap_or_else(|e| unreachable!("{e}"));
        for _ in 0..10 {
            record(&Home::new(tmp.path()), &id, Asking::text("first"), "t1")
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        std::thread::scope(|s| {
            for n in 1..=10u32 {
                let (home, to) = (Home::new(tmp.path()), id.clone());
                s.spawn(move || answer_open(&home, &to, Pick::One(n), "yes", "owner", "t2"));
                let (home, to) = (Home::new(tmp.path()), id.clone());
                s.spawn(move || record(&home, &to, Asking::text("later"), "t3"));
            }
        });
        let all = questions(&Home::new(tmp.path()), &id);
        assert_eq!(all.len(), 20, "every ask kept");
        let answered: Vec<u32> = all.iter().filter(|q| !q.is_open()).map(|q| q.n).collect();
        assert_eq!(answered, (1..=10).collect::<Vec<_>>(), "every answer kept");
        let mut ns: Vec<u32> = all.iter().map(|q| q.n).collect();
        ns.dedup();
        assert_eq!(ns.len(), 20, "numbers unique");
    }

    #[test]
    fn an_answer_still_being_delivered_is_claimed_again_and_then_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = task(&home);
        ask(&home, &mut m, Asking::text("one?"), "t1").unwrap_or_else(|e| unreachable!("{e}"));
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        // Claimed, then the delivery failed: never marked delivered.
        let first = answer(&home, &held, &mut m, Pick::One(1), "yes", "owner", "t2");
        assert_eq!(first.ok(), Some(vec![1]));
        assert!(
            questions(&home, &m.id)
                .first()
                .is_some_and(Question::is_open)
        );
        assert!(not_answered(&home, &m.id, 1).is_ok());
        // A retry claims it again; once delivered, it is refused.
        let retry = answer(&home, &held, &mut m, Pick::One(1), "yes", "owner", "t3");
        assert_eq!(retry.ok(), Some(vec![1]));
        delivered(&home, &held, &m.id, &[1]).unwrap_or_else(|e| unreachable!("{e}"));
        let again = claim(&home, &held, &m.id, Pick::One(1), "yes", "owner", "t4");
        assert!(matches!(again, Err(Error::AlreadyAnswered { n: 1, .. })));
        assert!(matches!(
            not_answered(&home, &m.id, 1),
            Err(Error::AlreadyAnswered { n: 1, answer }) if answer == "yes"
        ));
        let q = questions(&home, &m.id);
        assert_eq!(
            q.first().map(|q| (q.answered_at.as_deref(), q.delivering)),
            Some((Some("t3"), false))
        );
    }

    #[test]
    fn a_question_is_withdrawn_only_while_open_and_as_nobodys_answer() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("eu-sous").unwrap_or_else(|e| unreachable!("{e}"));
        for text in ["one?", "two?"] {
            record(&home, &id, Asking::text(text), "t1").unwrap_or_else(|e| unreachable!("{e}"));
        }
        answer_open(&home, &id, Pick::One(1), "yes", "owner", "t2")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        // One answered, and one never asked: left as they are.
        for n in [1, 3] {
            let done = withdraw(&home, &held, &id, n, "settled", "t3");
            assert_eq!(done.ok(), Some(false), "Q{n}");
        }
        let done = withdraw(&home, &held, &id, 2, "settled elsewhere", "t3");
        assert_eq!(done.ok(), Some(true));
        let said: Vec<_> = questions(&home, &id)
            .into_iter()
            .map(|q| (q.is_open(), q.answer, q.answered_by))
            .collect();
        assert_eq!(
            said,
            [
                (false, Some("yes".into()), Some("owner".into())),
                (
                    false,
                    Some("withdrawn: settled elsewhere".into()),
                    Some(WITHDRAWN_BY.into())
                ),
            ]
        );
        // An answer after it is told why it takes none.
        let late = claim(&home, &held, &id, Pick::One(2), "yes", "owner", "t4");
        assert_eq!(
            late.map_err(|e| e.to_string()),
            Err("Q2 was withdrawn: settled elsewhere".to_owned())
        );
        assert!(matches!(
            not_answered(&home, &id, 2),
            Err(Error::Withdrawn { n: 2, .. })
        ));
        // A record that does not read whole is refused, not rewritten.
        fs::write(path(&home, &id), "not json\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(withdraw(&home, &held, &id, 2, "again", "t4").is_err());
    }

    #[test]
    fn a_question_recorded_under_a_held_lock_numbers_after_the_others() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("eu-sous").unwrap_or_else(|e| unreachable!("{e}"));
        record(&home, &id, Asking::text("Push #107?"), "t1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        // The lock is held: recording without it would refuse.
        assert!(matches!(
            record(&home, &id, Asking::text("x"), "t2"),
            Err(Error::LockHeld { .. })
        ));
        let q = record_held(&home, &held, &id, Asking::text("eu-i3 is stuck"), "t2")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(q.n, 2);
        assert_eq!(questions(&home, &id).len(), 2);
    }

    #[test]
    fn questions_outside_a_task_are_kept_and_answered() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("eu-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let q = record(&home, &id, Asking::text("Push #107?"), "t1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(q.n, 1);
        let q2 = record(&home, &id, Asking::text("Restart #75?"), "t1")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            answer_open(&home, &id, Pick::One(1), "yes", "owner", "t2").ok(),
            Some(vec![1])
        );
        assert!(matches!(
            answer_open(&home, &id, Pick::One(1), "again", "owner", "t3"),
            Err(Error::AlreadyAnswered { n: 1, .. })
        ));
        assert!(
            questions(&home, &id)
                .iter()
                .any(|q| q.n == q2.n && q.is_open())
        );
        assert_eq!(
            answer_open(&home, &id, Pick::Sole { except: None }, "no", "owner", "t4").ok(),
            Some(vec![2])
        );
        assert_eq!(
            questions(&home, &id)
                .first()
                .and_then(|q| q.answer.clone())
                .as_deref(),
            Some("yes")
        );
    }

    #[test]
    fn a_damaged_questions_file_is_read_around_but_never_rewritten() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = task(&home);
        ask(&home, &mut m, Asking::text("one"), "t1").unwrap_or_else(|e| unreachable!("{e}"));
        let q =
            ask(&home, &mut m, Asking::text("two"), "t2").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(q.n, 2, "numbers go up");
        let p = path(&home, &m.id);
        let good = fs::read(&p).unwrap_or_default();
        for damage in [&b"not json\n"[..], &b"\xff\xfe\n"[..]] {
            let mut bytes = good.clone();
            bytes.extend_from_slice(damage);
            fs::write(&p, &bytes).unwrap_or_else(|e| unreachable!("{e}"));
            // The lenient reader still shows what it can.
            assert!(questions(&home, &m.id).len() <= 2);
            // The strict one, and every write, refuse; the file is untouched.
            assert!(questions_checked(&home, &m.id).is_err());
            assert!(ask(&home, &mut m, Asking::text("three"), "t3").is_err());
            let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
            assert!(claim(&home, &held, &m.id, Pick::One(1), "a", "owner", "t4").is_err());
            drop(held);
            assert_eq!(fs::read(&p).unwrap_or_default(), bytes, "byte for byte");
        }
    }

    #[test]
    fn offered_answers_are_kept_trimmed_and_old_records_still_read() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("eu-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let options = [" push it ".to_owned(), String::new(), "not yet".to_owned()];
        let asking = Asking {
            text: "Push #107?",
            options: &options,
            recommended: Some(1),
            action: Some(AskAction::Push),
            about: Some("eu-i107"),
            incident: None,
            why: None,
            notes: &[],
        };
        let q = record(&home, &id, asking, "t1").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(q.options, ["push it", "not yet"]);
        assert_eq!(
            (q.action, q.about.as_deref()),
            (Some(AskAction::Push), Some("eu-i107"))
        );
        assert_eq!("pr".parse::<AskAction>().ok(), Some(AskAction::Pr));
        assert!("merge".parse::<AskAction>().is_err());
        assert_eq!(questions(&home, &id), [q]);
        let old: Question =
            serde_json::from_str(r#"{"n":1,"task":"eu-sous","asked_at":"t","text":"Go?"}"#)
                .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(old.options.is_empty() && old.recommended.is_none());
    }

    #[test]
    fn notes_keep_their_options_numbers_and_the_why_is_kept_apart() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("eu-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let options = [
            "A now and B".to_owned(),
            String::new(),
            "only A".to_owned(),
            "neither".to_owned(),
        ];
        // The empty option goes with its note; a blank note is no note.
        let notes = [
            Some("set the repo identity today".to_owned()),
            Some("dropped with its option".to_owned()),
            Some("  ".to_owned()),
        ];
        let asking = Asking {
            options: &options,
            notes: &notes,
            why: Some("  Commits show the wrong author.\nThe fix has two parts. "),
            ..Asking::text("Which identity fix?")
        };
        let q = record(&home, &id, asking, "t1").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(q.options, ["A now and B", "only A", "neither"]);
        assert_eq!(
            q.notes,
            BTreeMap::from([(1, "set the repo identity today".to_owned())])
        );
        assert_eq!(
            q.why.as_deref(),
            Some("Commits show the wrong author.\nThe fix has two parts.")
        );
        assert_eq!(questions(&home, &id), [q]);
        // Nothing given, nothing kept.
        let plain =
            record(&home, &id, Asking::text("Go?"), "t2").unwrap_or_else(|e| unreachable!("{e}"));
        let line = serde_json::to_string(&plain).unwrap_or_default();
        assert!(!line.contains("notes") && !line.contains("why"), "{line}");
    }
}
