//! Questions a worker asks the sous-chef, and their answers.
//!
//! Each task keeps `questions.jsonl`: one record per question, rewritten when
//! it is answered. A task's `question_at` field marks one still open.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::home::Home;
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
    /// Who answered: `sous-chef` or `owner`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
    /// The answers the asker offers, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Which option the asker recommends, from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<u32>,
    /// What answering yes would do, so the board can show what it touches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<AskAction>,
    /// The task it is about, when not the asker (a sous-chef asking about a cook).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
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
            other => Err(Error::Invalid(format!(
                "unknown action {other:?}: use push, pr, restart, cleanup or decision"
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
    /// Which option is recommended, from 1.
    pub recommended: Option<u32>,
    /// What answering yes would do.
    pub action: Option<AskAction>,
    /// The task it is about, when not the asker.
    pub about: Option<&'a str>,
}

impl<'a> Asking<'a> {
    /// A question with no offered answers.
    #[must_use]
    pub const fn text(text: &'a str) -> Self {
        Self {
            text,
            options: &[],
            recommended: None,
            action: None,
            about: None,
        }
    }
}

impl Question {
    /// Whether it still waits for an answer.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.answered_at.is_none()
    }
}

fn path(home: &Home, id: &TaskId) -> PathBuf {
    home.task_dir(id).join("questions.jsonl")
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

fn write_all(home: &Home, id: &TaskId, all: &[Question]) -> Result<()> {
    let p = path(home, id);
    if let Some(dir) = p.parent() {
        fs::create_dir_all(dir).map_err(|source| Error::Write {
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
        text.push_str(&line);
        text.push('\n');
    }
    let tmp = p.with_extension("jsonl.tmp");
    fs::write(&tmp, text).map_err(|source| Error::Write {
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

/// Records a new question under `id`, which need not be a task (a
/// sous-chef's questions to the owner are kept under `<project>-sous`).
///
/// # Errors
/// When the questions cannot be written.
pub fn record(home: &Home, id: &TaskId, asking: Asking<'_>, now: &str) -> Result<Question> {
    let mut all = questions(home, id);
    let n = all.iter().map(|q| q.n).max().unwrap_or(0).saturating_add(1);
    let q = Question {
        n,
        task: id.clone(),
        asked_at: now.to_owned(),
        text: asking.text.trim().to_owned(),
        answered_at: None,
        answer: None,
        answered_by: None,
        options: asking
            .options
            .iter()
            .map(|o| o.trim().to_owned())
            .filter(|o| !o.is_empty())
            .collect(),
        recommended: asking.recommended,
        action: asking.action,
        about: asking.about.map(str::to_owned),
    };
    all.push(q.clone());
    write_all(home, id, &all)?;
    Ok(q)
}

/// Answers the task's open questions (all of them: one answer covers what it
/// asked) and clears `question_at`. `None` when nothing was open.
///
/// # Errors
/// When the task or its questions cannot be written.
pub fn answer(
    home: &Home,
    meta: &mut TaskMeta,
    text: &str,
    by: &str,
    now: &str,
) -> Result<Option<Vec<u32>>> {
    let Some(open) = answer_open(home, &meta.id, None, text, by, now)? else {
        return Ok(None);
    };
    *meta = home
        .update(&meta.id, |m| {
            m.extra.remove("question_at");
        })?
        .0;
    Ok(Some(open))
}

/// Answers the open questions under `id` (see [`record`]): question `only`,
/// or all of them. `None` when nothing matching was open.
///
/// # Errors
/// When the questions cannot be written.
pub fn answer_open(
    home: &Home,
    id: &TaskId,
    only: Option<u32>,
    text: &str,
    by: &str,
    now: &str,
) -> Result<Option<Vec<u32>>> {
    let mut all = questions(home, id);
    let picked = |q: &Question| q.is_open() && only.is_none_or(|n| q.n == n);
    let open: Vec<u32> = all.iter().filter(|q| picked(q)).map(|q| q.n).collect();
    if open.is_empty() {
        return Ok(None);
    }
    for q in all.iter_mut().filter(|q| picked(q)) {
        q.answered_at = Some(now.to_owned());
        q.answer = Some(text.trim().to_owned());
        q.answered_by = Some(by.to_owned());
    }
    write_all(home, id, &all)?;
    Ok(Some(open))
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
        let done = answer(&home, &mut m, "No: the sous-chef pushes", "owner", "t2")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(done, Some(vec![1]));
        assert!(open_questions(&home, std::slice::from_ref(&m)).is_empty());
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
    fn answer_with_nothing_open_is_none() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = task(&home);
        assert_eq!(answer(&home, &mut m, "x", "owner", "t").ok(), Some(None));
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
            answer_open(&home, &id, Some(1), "yes", "owner", "t2").unwrap_or_default(),
            Some(vec![1])
        );
        assert_eq!(
            answer_open(&home, &id, Some(1), "again", "owner", "t3").unwrap_or_default(),
            None
        );
        assert!(
            questions(&home, &id)
                .iter()
                .any(|q| q.n == q2.n && q.is_open())
        );
        assert_eq!(
            answer_open(&home, &id, None, "no", "owner", "t4").unwrap_or_default(),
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
    fn questions_number_up_and_skip_bad_lines() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = task(&home);
        ask(&home, &mut m, Asking::text("one"), "t1").unwrap_or_else(|e| unreachable!("{e}"));
        let p = path(&home, &m.id);
        let mut text = fs::read_to_string(&p).unwrap_or_default();
        text.push_str("not json\n");
        fs::write(&p, text).unwrap_or_else(|e| unreachable!("{e}"));
        let q =
            ask(&home, &mut m, Asking::text("two"), "t2").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(q.n, 2);
        assert_eq!(questions(&home, &m.id).len(), 2);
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
}
