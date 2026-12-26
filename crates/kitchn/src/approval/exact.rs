//! One outward write, approved exactly as it will be made: `kitchn push` and
//! the other commands that write to a code host.
//!
//! The command asks on the board, as the project's sous-chef's question, and
//! keeps an [`Approval`] beside that sous-chef's questions, in a file named by
//! the question's number, before the question is recorded. The record says
//! which project, account, repository, task and run the write is of, and its
//! [`Effect`]. Only the owner answers it ([`Approvals::guarded`]). The command
//! then claims the approval once ([`Approvals::claim`]), for that very change:
//! anything else is refused, naming what differs.
//!
//! What a write came to is kept in the same record ([`Stage`]). One whose
//! outcome is unknown stays so until the code host was asked again.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Asking, FileLock, Home, HouseLock, Pick, Question, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use super::{WITHDRAWN_BY, house_of, run_of};
use crate::util::now_utc;

/// The answer that declines a write.
pub const NO: &str = "don't";

/// A branch of the code host and the commit it is to be at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchMove {
    /// The branch on the code host.
    pub branch: String,
    /// The commit it was at when asked; `None` when it was not there.
    pub from: Option<String>,
    /// The commit it goes to.
    pub head: String,
    /// That commit's files.
    pub tree: String,
}

/// What a write does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Effect {
    /// Moves a branch forward.
    Push {
        /// Which, and to what.
        to: BranchMove,
    },
    /// Opens a pull request, after pushing its branch where that is needed.
    OpenPr {
        /// The branch it is of.
        to: BranchMove,
        /// The branch it goes into.
        base: String,
        /// Its title.
        title: String,
        /// Its text.
        body: String,
        /// Whether it opens as a draft.
        draft: bool,
    },
    /// Comments on an issue or a pull request.
    Comment {
        /// Which.
        number: u64,
        /// The comment.
        body: String,
    },
    /// Creates an issue.
    CreateIssue {
        /// Its title.
        title: String,
        /// Its text.
        body: String,
        /// Its labels.
        labels: Vec<String>,
    },
}

impl Effect {
    /// The answer that approves it.
    #[must_use]
    pub const fn yes(&self) -> &'static str {
        match self {
            Self::Push { .. } => "push it",
            Self::OpenPr { .. } => "open it",
            Self::Comment { .. } => "post it",
            Self::CreateIssue { .. } => "create it",
        }
    }

    /// What the board says a yes does.
    const fn action(&self) -> AskAction {
        match self {
            Self::Push { .. } => AskAction::Push,
            Self::OpenPr { .. } => AskAction::Pr,
            Self::Comment { .. } | Self::CreateIssue { .. } => AskAction::Post,
        }
    }

    /// Whether the sous-chef may hand on the owner's words for it: never
    /// for a comment, as for every reply kitchn posts.
    #[must_use]
    pub const fn relayed(&self) -> bool {
        match self {
            Self::Push { .. } | Self::OpenPr { .. } | Self::CreateIssue { .. } => true,
            Self::Comment { .. } => false,
        }
    }

    /// What it is, for people.
    #[must_use]
    pub fn named(&self) -> String {
        match self {
            Self::Push { to } => format!("a push of {} to {}", short(&to.head), to.branch),
            Self::OpenPr { to, base, .. } => {
                format!("a pull request of {} into {base}", to.branch)
            }
            Self::Comment { number, .. } => format!("a comment on #{number}"),
            Self::CreateIssue { title, .. } => format!("the issue {title:?}"),
        }
    }

    /// Whether a question about `other` is out of date once this one is
    /// asked for the same task.
    const fn replaces(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Push { .. }, Self::Push { .. }) | (Self::OpenPr { .. }, Self::OpenPr { .. }) => {
                true
            }
            (
                Self::Push { .. }
                | Self::OpenPr { .. }
                | Self::Comment { .. }
                | Self::CreateIssue { .. },
                _,
            ) => false,
        }
    }

    /// Whether it is the write `other` is, wherever the branch stood: a push
    /// that went through has moved it.
    #[must_use]
    pub fn same_write(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Push { to: a }, Self::Push { to: b }) => a.same_end(b),
            (
                Self::OpenPr {
                    to: a,
                    base,
                    title,
                    body,
                    draft,
                },
                Self::OpenPr {
                    to: b,
                    base: into,
                    title: named,
                    body: text,
                    draft: drafted,
                },
            ) => a.same_end(b) && (base, title, body, draft) == (into, named, text, drafted),
            (Self::Comment { .. }, Self::Comment { .. })
            | (Self::CreateIssue { .. }, Self::CreateIssue { .. }) => self == other,
            (
                Self::Push { .. }
                | Self::OpenPr { .. }
                | Self::Comment { .. }
                | Self::CreateIssue { .. },
                _,
            ) => false,
        }
    }

    /// How `now` differs from this, the approved one.
    fn differs(&self, now: &Self) -> String {
        match (self, now) {
            (Self::Push { to }, Self::Push { to: now }) => to.differs(now),
            (
                Self::OpenPr { to, base, .. },
                Self::OpenPr {
                    to: now,
                    base: into,
                    ..
                },
            ) => {
                if to != now {
                    to.differs(now)
                } else if base != into {
                    format!("a pull request into {base}, not {into}")
                } else {
                    "another title, text or draft state".to_owned()
                }
            }
            (Self::Comment { number, .. }, Self::Comment { number: now, .. }) if number == now => {
                format!("another text on #{number}")
            }
            (Self::CreateIssue { title, .. }, Self::CreateIssue { title: now, .. })
                if title == now =>
            {
                "another text or other labels".to_owned()
            }
            (
                Self::Push { .. }
                | Self::OpenPr { .. }
                | Self::Comment { .. }
                | Self::CreateIssue { .. },
                _,
            ) => self.named(),
        }
    }
}

impl BranchMove {
    fn same_end(&self, other: &Self) -> bool {
        self.branch == other.branch && self.head == other.head && self.tree == other.tree
    }

    /// How `now` differs from this, the approved one.
    fn differs(&self, now: &Self) -> String {
        let at = |c: &Option<String>| {
            c.as_deref()
                .map_or_else(|| "absent".to_owned(), |c| short(c).to_owned())
        };
        if self.branch != now.branch {
            format!("the branch {}, not {}", self.branch, now.branch)
        } else if self.tree != now.tree {
            format!(
                "{} (files {}), and the branch is now at {} with other files ({})",
                short(&self.head),
                short(&self.tree),
                short(&now.head),
                short(&now.tree)
            )
        } else if self.head != now.head {
            format!(
                "{}, and the branch now has the same files under other commits, at {}",
                short(&self.head),
                short(&now.head)
            )
        } else {
            format!(
                "it while {} was {} on the code host; it is now {}",
                self.branch,
                at(&self.from),
                at(&now.from)
            )
        }
    }
}

fn short(sha: &str) -> &str {
    crate::land::short(sha)
}

/// An outward write, exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    /// The house: kitchn's home folder.
    pub house: String,
    /// The project whose settings name the account.
    pub project: String,
    /// The account it is made as.
    pub account: String,
    /// The repository it is made in, `owner/name`.
    pub repo: String,
    /// The task it is of: a cook, or the project's sous-chef.
    pub task: TaskId,
    /// That task's run; empty for a sous-chef.
    pub run: String,
    /// What it does.
    pub effect: Effect,
}

impl Change {
    /// The change `effect` of `cook`'s, in `repo` as `account`.
    #[must_use]
    pub fn of_cook(
        home: &Home,
        cook: &TaskMeta,
        (project, account): (&str, &str),
        effect: Effect,
    ) -> Self {
        Self {
            house: house_of(home),
            project: project.to_owned(),
            account: account.to_owned(),
            repo: cook.repo.clone(),
            task: cook.id.clone(),
            run: run_of(cook),
            effect,
        }
    }

    /// Whether it is made in the repository and as the account `other` is.
    fn same_place(&self, other: &Self) -> bool {
        self.repo == other.repo && self.account == other.account
    }

    /// How `now` differs from this, the approved one.
    fn differs(&self, now: &Self) -> String {
        if self.repo != now.repo {
            format!("a write to {}, not {}", self.repo, now.repo)
        } else if self.account != now.account {
            format!("a write as {}, not {}", self.account, now.account)
        } else if (&self.house, &self.project) != (&now.house, &now.project) {
            format!("a write of the project {} in {}", self.project, self.house)
        } else if self.run != now.run {
            format!("a write of an earlier run of {}", self.task)
        } else {
            self.effect.differs(&now.effect)
        }
    }
}

/// How far an approved write is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Stage {
    /// On the board, or answered and not used.
    Asked,
    /// Claimed: the write was started and its outcome is not recorded.
    Sending {
        /// Since when.
        at: String,
    },
    /// Made.
    Done {
        /// When that was known.
        at: String,
        /// Where it is.
        page: String,
    },
    /// Not made.
    Refused {
        /// When that was known.
        at: String,
        /// Why.
        why: String,
    },
    /// Its answer was lost, and the code host showed no trace of it later.
    Lost {
        /// When it was looked for.
        at: String,
    },
    /// The code host did not say.
    Unknown {
        /// When it was asked.
        at: String,
        /// What went wrong.
        why: String,
    },
}

/// Who approved a write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approver {
    /// Who answered.
    pub by: String,
    /// When.
    pub at: String,
}

/// A write, the question that asks for it, and what became of both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    /// The question's number, the sous-chef's.
    pub question: u32,
    /// Its text, as asked.
    pub text: String,
    /// When it was asked.
    pub asked_at: String,
    /// The write.
    pub change: Change,
    /// A random id, the only thing a post says of its approval: it is found
    /// again by it.
    pub mark: String,
    /// Who approved it, once used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<Approver>,
    /// How far it is.
    pub stage: Stage,
}

impl Approval {
    /// Whether its write was started and its outcome is not known.
    #[must_use]
    pub const fn unsettled(&self) -> bool {
        match self.stage {
            Stage::Sending { .. } | Stage::Unknown { .. } => true,
            Stage::Asked | Stage::Done { .. } | Stage::Refused { .. } | Stage::Lost { .. } => false,
        }
    }
}

/// A project's approvals, kept with its sous-chef's questions.
#[derive(Debug)]
pub struct Approvals<'a> {
    home: &'a Home,
    project: String,
    sous: TaskId,
}

impl<'a> Approvals<'a> {
    /// Those of `project`.
    ///
    /// # Errors
    /// When the project's name gives its sous-chef no task id.
    pub fn of(home: &'a Home, project: &str) -> Result<Self> {
        Ok(Self {
            home,
            project: project.to_owned(),
            sous: crate::sous::task_id(project)?,
        })
    }

    fn dir(&self) -> PathBuf {
        self.home.task_dir(&self.sous).join("writes")
    }

    fn path(&self, n: u32) -> PathBuf {
        self.dir().join(format!("q{n}.json"))
    }

    /// Holds the project's outward writes: one at a time, from the look at
    /// the code host to the record of what came of it.
    ///
    /// # Errors
    /// When another kitchn holds them, or the lock cannot be made.
    pub fn hold(&self) -> Result<FileLock> {
        let dir = self.dir();
        kitchn_core::private::create_dir_all(&dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("lock");
        let file = kitchn_core::private::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(FileLock::of(file)),
            Err(fs::TryLockError::WouldBlock) => bail!(
                "another kitchn writes to the code host for {}: try again once it is over; nothing was sent",
                self.project
            ),
            Err(fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("locking {}", path.display()))
            }
        }
    }

    /// The approval question `n` asks for, if it asks for one.
    fn load(&self, n: u32) -> Result<Option<Approval>> {
        let path = self.path(n);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Every approval, oldest question first.
    fn all(&self) -> Result<Vec<Approval>> {
        let mut all = Vec::new();
        for q in kitchn_core::questions_checked(self.home, &self.sous)? {
            all.extend(self.load(q.n)?);
        }
        Ok(all)
    }

    /// Saves it whole: written beside, then renamed into place.
    fn save(&self, _held: &HouseLock, a: &Approval) -> Result<()> {
        let dir = self.dir();
        kitchn_core::private::create_dir_all(&dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        let path = self.path(a.question);
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(a)?;
        kitchn_core::private::write(&tmp, format!("{json}\n"))
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
    }

    fn question(&self, n: u32) -> Result<Option<Question>> {
        Ok(kitchn_core::questions_checked(self.home, &self.sous)?
            .into_iter()
            .find(|q| q.n == n))
    }

    /// Those of `change`'s task whose write is of its kind and has no known
    /// outcome. One made in another repository or as another account is left
    /// out: this one's code host cannot tell of it, so it stays unknown.
    ///
    /// # Errors
    /// When the approvals cannot be read.
    pub fn unsettled(&self, change: &Change) -> Result<Vec<Approval>> {
        let kind = std::mem::discriminant(&change.effect);
        Ok(self
            .all()?
            .into_iter()
            .filter(|a| a.unsettled() && a.change.task == change.task)
            .filter(|a| a.change.same_place(change))
            .filter(|a| std::mem::discriminant(&a.change.effect) == kind)
            .collect())
    }

    /// The question whose approval of this very write was last used without
    /// an answer or a trace, if that is what became of it last.
    ///
    /// # Errors
    /// When the approvals cannot be read.
    pub fn lost(&self, change: &Change) -> Result<Option<u32>> {
        let last = self.all()?.into_iter().rfind(|a| {
            a.change.task == change.task
                && a.change.same_place(change)
                && a.change.effect.same_write(&change.effect)
                && a.stage != Stage::Asked
        });
        Ok(last
            .filter(|a| matches!(a.stage, Stage::Lost { .. }))
            .map(|a| a.question))
    }

    /// Asks the owner for `change` in the words of `text`; the question's
    /// number. An open question it makes out of date is withdrawn.
    ///
    /// # Errors
    /// When this very change waits for its answer already, or a record
    /// cannot be read or written.
    pub fn ask(&self, change: Change, text: &str) -> Result<u32> {
        let held = self.home.lock()?;
        let questions = kitchn_core::questions_checked(self.home, &self.sous)?;
        for q in questions.iter().filter(|q| q.is_open()) {
            let Some(old) = self.load(q.n)? else { continue };
            if old.change == change {
                bail!(
                    "Q{} on the board asks for this already: wait for {}'s answer; nothing was asked",
                    q.n,
                    crate::ask::owner(self.home)
                );
            }
            if old.change.task == change.task && change.effect.replaces(&old.change.effect) {
                self.withdraw(&held, q.n, "asked again for the change as it is now")?;
            }
        }
        let now = now_utc();
        let options = [change.effect.yes().to_owned(), NO.to_owned()];
        let (action, about) = (change.effect.action(), change.task.clone());
        let next = questions
            .iter()
            .map(|q| q.n)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let mut approval = Approval {
            question: next,
            text: text.to_owned(),
            asked_at: now.clone(),
            change,
            mark: uuid::Uuid::new_v4().to_string(),
            approved: None,
            stage: Stage::Asked,
        };
        // Before its question, which only the owner may then ever answer.
        self.save(&held, &approval)?;
        let q = kitchn_core::record_question_held(
            self.home,
            &held,
            &self.sous,
            Asking {
                text,
                options: &options,
                recommended: None,
                action: Some(action),
                about: (about != self.sous).then_some(about.as_str()),
                incident: None,
                why: None,
                notes: &[],
            },
            &now,
        )?;
        if (q.n, &q.text) != (approval.question, &approval.text) {
            approval.question = q.n;
            approval.text.clone_from(&q.text);
            self.save(&held, &approval)?;
        }
        Ok(q.n)
    }

    /// Closes the open question `n` as `why`, from kitchn.
    fn withdraw(&self, held: &HouseLock, n: u32, why: &str) -> Result<()> {
        let ns = kitchn_core::claim_answer(
            self.home,
            held,
            &self.sous,
            Pick::One(n),
            &format!("withdrawn: {why}"),
            WITHDRAWN_BY,
            &now_utc(),
        )?;
        Ok(kitchn_core::answer_delivered(
            self.home, held, &self.sous, &ns,
        )?)
    }

    /// The approval an answer to question `only`, or with none to an open
    /// one, would answer: read under the house lock (`_held`) that takes the
    /// answer.
    ///
    /// # Errors
    /// When a record cannot be read: whether the question asks for an
    /// approval is then unknown, and no answer may be taken for it.
    pub fn guarded(&self, _held: &HouseLock, only: Option<u32>) -> Result<Option<Approval>> {
        if let Some(n) = only {
            return self.load(n);
        }
        for q in kitchn_core::questions_checked(self.home, &self.sous)? {
            if q.is_open()
                && let Some(a) = self.load(q.n)?
            {
                return Ok(Some(a));
            }
        }
        Ok(None)
    }

    /// Takes the owner's approval of `change`, once: from here its write is
    /// under way until [`Self::end`] says otherwise.
    ///
    /// # Errors
    /// When nothing was asked for the task, what was approved differs, it is
    /// not answered, declined, not by the owner, used already, or the task
    /// was released. Nothing may be written then.
    pub fn claim(&self, change: &Change) -> Result<Approval> {
        let held = self.home.lock()?;
        let task = &change.task;
        if *task != self.sous && !self.home.load(task)?.is_open() {
            bail!("{task} was released: its approval is void; nothing was sent");
        }
        let kind = std::mem::discriminant(&change.effect);
        let mine: Vec<Approval> = self
            .all()?
            .into_iter()
            .filter(|a| a.change.task == *task)
            .filter(|a| std::mem::discriminant(&a.change.effect) == kind)
            .collect();
        let Some(mut a) = mine
            .iter()
            .rfind(|a| a.change == *change)
            .or(mine.last())
            .cloned()
        else {
            bail!(
                "{} was not asked for {task}: run the same command with --ask first; nothing was sent",
                change.effect.named()
            );
        };
        let n = a.question;
        // A lost write moved nothing it could tell of: that is what to say.
        if a.change != *change && !matches!(a.stage, Stage::Lost { .. }) {
            bail!(
                "Q{n} approves {}: ask again with --ask; nothing was sent",
                a.change.differs(change)
            );
        }
        match &a.stage {
            Stage::Asked => {}
            Stage::Done { page, .. } => {
                bail!("the approval in Q{n} was used already ({page}): nothing was sent")
            }
            Stage::Refused { why, .. } => bail!(
                "the approval in Q{n} was used and nothing went out ({why}): ask again with --ask"
            ),
            Stage::Lost { .. } => bail!(
                "the approval in Q{n} was used, and the code host shows no trace of its write: ask again with --ask"
            ),
            Stage::Sending { .. } | Stage::Unknown { .. } => {
                bail!("the write Q{n} approved may have been made: nothing was sent again")
            }
        }
        let q = self
            .question(n)?
            .filter(|q| q.text == a.text)
            .with_context(|| {
                format!("Q{n} is not the question asked for this: ask again; nothing was sent")
            })?;
        let Some(answer) = q.delivered() else {
            bail!("Q{n} is not answered yet: wait for the answer; nothing was sent");
        };
        let by = q.answered_by.clone().unwrap_or_default();
        if by != "owner" {
            bail!("Q{n} was answered by {by:?}, and only the owner approves it; nothing was sent");
        }
        if answer.trim().trim_end_matches('.') != change.effect.yes() {
            bail!("the owner answered Q{n} with {answer:?}, which approves nothing");
        }
        a.approved = Some(Approver {
            by,
            at: q.answered_at.unwrap_or_default(),
        });
        a.stage = Stage::Sending { at: now_utc() };
        self.save(&held, &a)?;
        Ok(a)
    }

    /// Records what the write of `a` came to.
    ///
    /// # Errors
    /// When it cannot be written: the write then still counts as under way.
    pub fn end(&self, mut a: Approval, stage: Stage) -> Result<()> {
        let held = self.home.lock()?;
        a.stage = stage;
        self.save(&held, &a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn cook(home: &Home, id: &str) -> TaskMeta {
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": id, "role": "cook", "repo": "acme/shop", "root": "/r/shop", "agent": "claude",
            "created_at": "2026-12-01T10:00:00Z"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        meta
    }

    fn push() -> BranchMove {
        BranchMove {
            branch: "dana/euro".into(),
            from: None,
            head: "a".repeat(40),
            tree: "b".repeat(40),
        }
    }

    struct Kit {
        _tmp: tempfile::TempDir,
        home: Home,
    }

    impl Kit {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = Home::new(tmp.path());
            cook(&home, "shop-i7");
            Self { _tmp: tmp, home }
        }

        fn writes(&self) -> Approvals<'_> {
            ok(Approvals::of(&self.home, "shop"))
        }

        fn change(&self, task: &str) -> Change {
            let id = TaskId::new(task).unwrap_or_else(|e| unreachable!("{e}"));
            let cook = self.home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
            Change::of_cook(
                &self.home,
                &cook,
                ("shop", "shop-bot"),
                Effect::Push { to: push() },
            )
        }

        fn answer(&self, n: u32, text: &str, by: &str) {
            let writes = self.writes();
            let answered = kitchn_core::answer_open_questions(
                &self.home,
                &writes.sous,
                Pick::One(n),
                text,
                by,
                &now_utc(),
            );
            assert_eq!(answered.ok(), Some(vec![n]));
        }

        /// The approval of `change`, given by the owner.
        fn approved(&self, change: &Change) -> u32 {
            let n = ok(self.writes().ask(change.clone(), "Push?"));
            self.answer(n, "push it", "owner");
            n
        }

        fn refusal(&self, change: &Change) -> String {
            match self.writes().claim(change) {
                Ok(a) => unreachable!("claimed: {a:?}"),
                Err(e) => format!("{e:#}"),
            }
        }
    }

    #[test]
    fn an_approval_is_used_once_and_says_who_gave_it() {
        let k = Kit::new();
        let change = k.change("shop-i7");
        let n = k.approved(&change);
        let a = ok(k.writes().claim(&change));
        assert_eq!(a.question, n);
        assert_eq!(a.approved.as_ref().map(|by| by.by.as_str()), Some("owner"));
        assert!(matches!(a.stage, Stage::Sending { .. }));
        // Cut short here, it is neither made nor failed.
        assert!(k.refusal(&change).contains("may have been made"));
        assert_eq!(ok(k.writes().unsettled(&change)), std::slice::from_ref(&a));
        let done = Stage::Done {
            at: "now".into(),
            page: "https://github.com/acme/shop/tree/dana/euro".into(),
        };
        ok(k.writes().end(a, done));
        assert!(
            k.refusal(&change)
                .contains("was used already (https://github.com/")
        );
        assert_eq!(ok(k.writes().unsettled(&change)), []);
    }

    #[test]
    fn a_write_that_did_not_go_out_or_is_unknown_is_not_approved_again() {
        let k = Kit::new();
        let change = k.change("shop-i7");
        k.approved(&change);
        let a = ok(k.writes().claim(&change));
        let (at, why) = ("now".to_owned(), "the connection closed".to_owned());
        ok(k.writes().end(
            a.clone(),
            Stage::Unknown {
                at: at.clone(),
                why: why.clone(),
            },
        ));
        assert!(k.refusal(&change).contains("may have been made"));
        assert_eq!(ok(k.writes().unsettled(&change)).len(), 1);
        ok(k.writes().end(a, Stage::Refused { at, why }));
        assert!(
            k.refusal(&change)
                .contains("nothing went out (the connection closed)")
        );
        // Asked and approved again, it counts again.
        k.approved(&change);
        ok(k.writes().claim(&change));
    }

    #[test]
    fn an_unknown_write_is_looked_up_only_where_it_was_made() {
        let k = Kit::new();
        let change = k.change("shop-i7");
        let moved = Change {
            repo: "acme/moved".into(),
            ..change.clone()
        };
        let other = Change {
            account: "dana".into(),
            ..change.clone()
        };
        k.approved(&change);
        let a = ok(k.writes().claim(&change));
        for now in [&moved, &other] {
            assert_eq!(ok(k.writes().unsettled(now)), []);
        }
        assert_eq!(ok(k.writes().unsettled(&change)), std::slice::from_ref(&a));
        ok(k.writes().end(a.clone(), Stage::Lost { at: "now".into() }));
        for now in [&moved, &other] {
            assert_eq!(ok(k.writes().lost(now)), None);
        }
        assert_eq!(ok(k.writes().lost(&change)), Some(a.question));
    }

    #[test]
    fn an_approval_covers_no_other_change() {
        let k = Kit::new();
        let change = k.change("shop-i7");
        k.approved(&change);
        let to = |edit: &dyn Fn(&mut BranchMove)| {
            let mut to = push();
            edit(&mut to);
            Change {
                effect: Effect::Push { to },
                ..change.clone()
            }
        };
        let other = "c".repeat(40);
        for (changed, why) in [
            (
                Change {
                    repo: "acme/other".into(),
                    ..change.clone()
                },
                "a write to acme/shop, not acme/other",
            ),
            (
                Change {
                    account: "dana".into(),
                    ..change.clone()
                },
                "a write as shop-bot, not dana",
            ),
            (
                Change {
                    run: "later".into(),
                    ..change.clone()
                },
                "an earlier run of shop-i7",
            ),
            (
                Change {
                    house: "/elsewhere".into(),
                    ..change.clone()
                },
                "a write of the project shop",
            ),
            (
                to(&|t| t.branch = "main".into()),
                "the branch dana/euro, not main",
            ),
            (
                to(&|t| (t.head, t.tree) = (other.clone(), other.clone())),
                "with other files",
            ),
            (
                to(&|t| t.head.clone_from(&other)),
                "the same files under other commits",
            ),
            (
                to(&|t| t.from = Some(other.clone())),
                "while dana/euro was absent on the code host; it is now cccccccccccc",
            ),
        ] {
            let said = k.refusal(&changed);
            assert!(said.contains(why) && said.contains("Q1"), "{why}: {said}");
        }
        // None of these used it.
        ok(k.writes().claim(&change));
    }

    #[test]
    fn another_tasks_approval_and_a_released_task_are_refused() {
        let k = Kit::new();
        cook(&k.home, "shop-i8");
        k.approved(&k.change("shop-i7"));
        let said = k.refusal(&k.change("shop-i8"));
        assert!(said.contains("was not asked for shop-i8"), "{said}");
        let change = k.change("shop-i7");
        k.home
            .update(&change.task, |m| m.released_at = Some("now".into()))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(k.refusal(&change).contains("was released"));
    }

    #[test]
    fn only_the_owners_own_yes_approves() {
        for (answer, by, why) in [
            ("push it", "sous-chef", "only the owner approves it"),
            (NO, "owner", "approves nothing"),
            ("push it later", "owner", "approves nothing"),
        ] {
            let k = Kit::new();
            let change = k.change("shop-i7");
            let n = ok(k.writes().ask(change.clone(), "Push?"));
            assert!(k.refusal(&change).contains("Q1 is not answered yet"));
            k.answer(n, answer, by);
            let said = k.refusal(&change);
            assert!(said.contains(why), "{answer} by {by}: {said}");
        }
    }

    #[test]
    fn a_moved_branch_replaces_its_open_question_and_the_same_one_waits() {
        let k = Kit::new();
        let change = k.change("shop-i7");
        assert_eq!(ok(k.writes().ask(change.clone(), "Push?")), 1);
        let again = k.writes().ask(change.clone(), "Push?");
        assert!(again.is_err_and(|e| {
            e.to_string()
                .contains("Q1 on the board asks for this already")
        }));
        let mut to = push();
        to.head = "c".repeat(40);
        let moved = Change {
            effect: Effect::Push { to },
            ..change.clone()
        };
        assert_eq!(ok(k.writes().ask(moved.clone(), "Push?")), 2);
        let first = ok(k.writes().question(1));
        assert_eq!(
            first.and_then(|q| q.answer).as_deref(),
            Some("withdrawn: asked again for the change as it is now")
        );
        k.answer(2, "push it", "owner");
        assert!(
            k.refusal(&change).contains("Q1"),
            "the withdrawn one approves nothing"
        );
        ok(k.writes().claim(&moved));
    }

    #[test]
    fn an_unreadable_record_takes_no_answer_and_approves_nothing() {
        let k = Kit::new();
        let change = k.change("shop-i7");
        k.approved(&change);
        fs::write(k.writes().path(1), "{").unwrap_or_else(|e| unreachable!("{e}"));
        let held = k.home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(k.writes().guarded(&held, Some(1)).is_err());
        assert!(
            k.writes()
                .guarded(&held, Some(2))
                .is_ok_and(|a| a.is_none())
        );
        drop(held);
        assert!(k.refusal(&change).contains("reading"));
    }

    #[test]
    fn writes_go_one_at_a_time() {
        let k = Kit::new();
        let first = k.writes().hold();
        assert!(first.is_ok());
        assert!(k.writes().hold().is_err());
        drop(first);
        assert!(k.writes().hold().is_ok());
    }
}
