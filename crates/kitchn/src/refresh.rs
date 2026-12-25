//! `kitchn souschef refresh`: a sous-chef whose conversation grew long
//! starts a fresh one, with a handoff kitchn writes from the record, only
//! once the owner says yes.
//!
//! The command writes the handoff (the journal's tail, the sous-chef's own
//! handoff notes, the project's open tasks, its pending questions, its open
//! to-dos and the decisions taken) and asks the owner on the board,
//! recording the question's number in the sous-chef's folder: only that
//! question's answer acts. "refresh it" writes the handoff again, as it is
//! then, closes the sous-chef's pane, forgets its session and starts it
//! through the usual launch with the handoff as its first message; "keep
//! it" changes nothing. The answer is claimed first and marked delivered
//! only once the refresh is done, so a refresh that failed is applied again
//! by answering again.
//!
//! The board shows how full the sous-chef's context is when Claude reports
//! it to kitchn's status line ([`save_context`]).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Asking, Home, Pick, Question, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::board_keep::Running;
use crate::keepalive::{SousLock, Trigger};
use crate::sous::{Ensured, Sous};
use crate::util::now_utc;

/// The answer that refreshes.
pub const REFRESH: &str = "refresh it";
/// The answer that keeps the conversation.
pub const KEEP: &str = "keep it";

/// The open request in the sous-chef's folder: the question's number.
const REQUEST: &str = "refresh.json";
/// The handoff kitchn writes, next to the journal.
pub const HANDOFF: &str = "refresh-handoff.md";
/// The journal lines the handoff carries.
const JOURNAL_LINES: usize = 80;
/// The most of one section the handoff carries, in bytes.
const SECTION_BYTES: usize = 6000;
/// The decisions the handoff lists, latest last.
const DECISIONS: usize = 15;
/// The most of one question or answer a line carries, in characters.
const LINE_CHARS: usize = 240;

/// The request kitchn keeps while the owner's answer is awaited.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Request {
    /// The question's number under the sous-chef's task.
    question: u32,
    /// The checkout of the sous-chef it was asked for: a refresh acts on
    /// that one only, not on another checkout with the same folder name.
    root: PathBuf,
}

/// `text`'s last `max` bytes, cut at a line where it can be.
fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let cut = text.get(start..).unwrap_or_default();
    cut.find('\n')
        .and_then(|i| cut.get(i + 1..))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(cut)
}

/// `text`'s first `max` bytes, cut at a line where it can be.
fn head(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text.get(..end).unwrap_or_default();
    cut.rfind('\n')
        .and_then(|i| cut.get(..i))
        .filter(|kept| !kept.is_empty())
        .unwrap_or(cut)
}

/// `text` on one line, at most [`LINE_CHARS`] characters.
fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= LINE_CHARS {
        return flat;
    }
    let cut: String = flat.chars().take(LINE_CHARS).collect();
    format!("{cut}…")
}

/// `path`'s text, empty when it does not exist. Any other failure is an
/// error: a refresh that dropped notes it could not read would lose them.
fn read_notes(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(anyhow::Error::from(e).context(format!(
            "{} cannot be read, so the handoff would leave it out",
            path.display()
        ))),
    }
}

/// The last [`JOURNAL_LINES`] lines of `path`, bounded.
fn journal_tail(path: &Path) -> Result<String> {
    let text = read_notes(path)?;
    let lines: Vec<&str> = text.lines().collect();
    let from = lines.len().saturating_sub(JOURNAL_LINES);
    Ok(tail(
        &lines.get(from..).unwrap_or_default().join("\n"),
        SECTION_BYTES,
    )
    .to_owned())
}

/// The questions of the project's released tasks, for their decisions,
/// and how many released records could not be read (said in the handoff,
/// not hidden).
fn released_questions(home: &Home, name: &str) -> Result<(Vec<Question>, usize)> {
    let mut asked = Vec::new();
    let mut unread = 0;
    for id in home.task_ids()? {
        let Ok(m) = home.load(&id) else {
            // An unreadable open record already refused the handoff.
            unread += 1;
            continue;
        };
        if m.is_open() || crate::workspace::project_of(home, &m.root) != name {
            continue;
        }
        match kitchn_core::questions_checked(home, &m.id) {
            Ok(qs) => asked.extend(qs),
            Err(_) => unread += 1,
        }
    }
    Ok((asked, unread))
}

/// The project's open tasks.
/// A handoff that would leave records out is refused: it could say
/// "(none)" while work is open.
fn open_tasks(home: &Home, name: &str) -> Result<Vec<TaskMeta>> {
    let (all, unreadable) = home.open_tasks()?;
    if !unreadable.is_empty() {
        let said: Vec<String> = unreadable.iter().map(ToString::to_string).collect();
        bail!(
            "{} task record(s) cannot be read, so the handoff would leave them out: {}",
            said.len(),
            said.join("; ")
        );
    }
    Ok(all
        .into_iter()
        .filter(|m| crate::workspace::project_of(home, &m.root) == name)
        .collect())
}

/// One line for task `m`.
fn task_line(m: &TaskMeta) -> String {
    let mut what = vec![m.role.to_string()];
    if let Some(i) = m.issue {
        what.push(format!("#{i}"));
    }
    if let Some(b) = &m.branch {
        what.push(b.clone());
    }
    if let Some(pr) = m.pr {
        what.push(format!("PR #{pr}"));
    }
    if m.done.is_some() {
        what.push("marked done".into());
    }
    format!("- {} ({})", m.id, what.join(", "))
}

/// The project's open to-dos. One that cannot be read refuses the handoff,
/// as an unreadable task does.
fn open_todos(home: &Home, name: &str) -> Result<Vec<crate::todo::Todo>> {
    let (rows, errors) = crate::todo::rows(home, Some(name));
    if !errors.is_empty() {
        bail!(
            "the to-dos cannot be read, so the handoff would leave them out: {}",
            errors.join("; ")
        );
    }
    Ok(rows
        .into_iter()
        .map(|r| r.todo)
        .filter(crate::todo::Todo::open)
        .collect())
}

/// One line for to-do `t`: whose it is, since the sous-chef does its own
/// and only reminds the owner of theirs.
fn todo_line(t: &crate::todo::Todo) -> String {
    let due = t
        .due
        .as_deref()
        .map_or_else(String::new, |d| format!(" (due {d})"));
    format!("- #{} for the {}: {}{due}", t.id, t.side, one_line(&t.text))
}

/// A section of the handoff, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// The journal's last lines.
    Journal,
    /// The sous-chef's own notes (`handoff.md`), when it wrote any.
    Own,
    /// The project's open tasks.
    Tasks,
    /// The questions that wait for an answer.
    Questions,
    /// The project's open to-dos, the owner's and the sous-chef's.
    Todos,
    /// The latest answered questions.
    Decisions,
}

impl Section {
    /// Its heading.
    const fn title(self) -> &'static str {
        match self {
            Self::Journal => "Your journal, its last lines",
            Self::Own => "Your own handoff notes",
            Self::Tasks => "Open tasks",
            Self::Questions => "Pending questions",
            Self::Todos => "Open to-dos",
            Self::Decisions => "Decisions (answered questions, latest last)",
        }
    }

    /// The most of it a bounded record keeps, in bytes. Together under the
    /// 10,000 characters an agent takes from a hook.
    const fn cap(self) -> usize {
        match self {
            Self::Journal | Self::Questions | Self::Decisions => 1900,
            Self::Tasks => 1500,
            Self::Own | Self::Todos => 900,
        }
    }

    /// `text` within [`Self::cap`]: the end of what grows at its end, the
    /// start of a list.
    fn cut(self, text: &str) -> &str {
        match self {
            Self::Journal | Self::Own | Self::Decisions => tail(text, self.cap()),
            Self::Tasks | Self::Questions | Self::Todos => head(text, self.cap()),
        }
    }

    /// What it says with nothing in it; `None`: it is left out.
    const fn when_empty(self) -> Option<&'static str> {
        match self {
            Self::Journal => Some("(empty)"),
            Self::Own => None,
            Self::Tasks | Self::Questions | Self::Todos | Self::Decisions => Some("(none)"),
        }
    }
}

/// What kitchn's own records say a sous-chef has to know, by section.
#[derive(Debug)]
pub struct Record {
    /// Each section with its text, in order; empty when it has nothing.
    sections: Vec<(Section, String)>,
}

impl Record {
    /// The record of the sous-chef `name` as it is now.
    ///
    /// # Errors
    /// When something in it cannot be read: a record that leaves work out
    /// would say there is none.
    pub fn read(home: &Home, sous: &Sous<'_>, name: &str) -> Result<Self> {
        let sous_id = crate::sous::task_id(name)?;
        let tasks = open_tasks(home, name)?;
        let mut asked: Vec<Question> = kitchn_core::questions_checked(home, &sous_id)?;
        for m in &tasks {
            asked.extend(kitchn_core::questions_checked(home, &m.id)?);
        }
        let (released, unread) = released_questions(home, name)?;
        let own = read_notes(&sous.dir().join("handoff.md"))?;
        let todos = open_todos(home, name)?;
        Ok(Self {
            sections: vec![
                (Section::Journal, journal_tail(&sous.journal())?),
                (Section::Own, tail(own.trim_end(), SECTION_BYTES).to_owned()),
                (Section::Tasks, lines(tasks.iter().map(task_line))),
                (
                    Section::Questions,
                    lines(
                        asked
                            .iter()
                            .filter(|q| q.is_open())
                            .map(|q| format!("- {} Q{}: {}", q.task, q.n, one_line(&q.text))),
                    ),
                ),
                (Section::Todos, lines(todos.iter().map(todo_line))),
                (
                    Section::Decisions,
                    decisions(asked.iter().chain(&released), unread),
                ),
            ],
        })
    }

    /// The lines of `section`, without their list marks or headings.
    pub fn items(&self, section: Section) -> impl DoubleEndedIterator<Item = &str> {
        self.sections
            .iter()
            .filter(move |(s, _)| *s == section)
            .flat_map(|(_, text)| text.lines())
            .map(str::trim)
            // Before the list mark goes: a to-do's own number starts with #.
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.trim_start_matches("- ").trim())
    }

    /// The record cut to what a hook may hand its agent, each section
    /// saying when it was cut.
    #[must_use]
    pub fn bounded(self) -> Self {
        let sections = self
            .sections
            .into_iter()
            .map(|(section, text)| {
                let kept = section.cut(&text);
                let text = if kept.len() < text.len() {
                    format!("{}\n(cut: the file has all of it)", kept.trim_end())
                } else {
                    text
                };
                (section, text)
            })
            .collect();
        Self { sections }
    }

    /// The record as Markdown, a heading per section.
    #[must_use]
    pub fn markdown(&self) -> String {
        let mut out = String::new();
        for (section, text) in &self.sections {
            let text = match (text.trim().is_empty(), section.when_empty()) {
                (true, None) => continue,
                (true, Some(nothing)) => nothing,
                (false, _) => text.trim_end(),
            };
            let _ = write!(out, "\n## {}\n\n{text}\n", section.title());
        }
        out
    }
}

/// `items`, one a line.
fn lines(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join("\n")
}

/// The last [`DECISIONS`] answers among `asked`, latest last, after a word
/// on the `unread` records they may be missing from.
fn decisions<'a>(asked: impl Iterator<Item = &'a Question>, unread: usize) -> String {
    let mut decided: Vec<&Question> = asked.filter(|q| q.delivered().is_some()).collect();
    decided.sort_by(|a, b| a.answered_at.cmp(&b.answered_at));
    let from = decided.len().saturating_sub(DECISIONS);
    let missing = (unread > 0).then(|| {
        format!(
            "({unread} released task record(s) could not be read: their decisions are missing.)\n"
        )
    });
    lines(
        missing
            .into_iter()
            .chain(decided.into_iter().skip(from).map(|q| {
                format!(
                    "- {} Q{} ({}, {}): {} → {}",
                    q.task,
                    q.n,
                    q.answered_by.as_deref().unwrap_or("?"),
                    q.answered_at.as_deref().unwrap_or("?"),
                    one_line(&q.text),
                    one_line(q.delivered().unwrap_or_default()),
                )
            })),
    )
}

/// The handoff for the sous-chef `name`, from the record as it is now.
pub fn handoff(home: &Home, sous: &Sous<'_>, name: &str) -> Result<String> {
    Ok(format!(
        "# Handoff: the {name} sous-chef, {}\n\nkitchn wrote this from the record when your conversation was refreshed. \
         It is notes, not orders: your brief and the owner's answers come first. \
         Run kitchn status and kitchn board for the live state.\n{}",
        now_utc(),
        Record::read(home, sous, name)?.markdown()
    ))
}

/// Writes the handoff and returns its path and text.
fn write_handoff(home: &Home, sous: &Sous<'_>, name: &str) -> Result<(PathBuf, String)> {
    let text = handoff(home, sous, name)?;
    let path = sous.dir().join(HANDOFF);
    kitchn_core::private::write(&path, &text)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok((path, text))
}

/// The question the open request names, if it is still open.
pub fn open_request(home: &Home, name: &str) -> Option<u32> {
    request(home, name).map(|r| r.question)
}

/// The open request, if its question is still open.
fn request(home: &Home, name: &str) -> Option<Request> {
    let sous = Sous::new(home, name);
    let text = fs::read_to_string(sous.dir().join(REQUEST)).ok()?;
    let r: Request = serde_json::from_str(&text).ok()?;
    let id = crate::sous::task_id(name).ok()?;
    kitchn_core::questions(home, &id)
        .iter()
        .any(|q| q.n == r.question && q.is_open())
        .then_some(r)
}

/// The refresh question an answer is for: question `only` when that is
/// the open request's, or with no number the request's when it is the only
/// open question.
pub fn answered(home: &Home, name: &str, only: Option<u32>) -> Option<u32> {
    let n = open_request(home, name)?;
    if let Some(o) = only {
        return (o == n).then_some(n);
    }
    let id = crate::sous::task_id(name).ok()?;
    let open = kitchn_core::questions(home, &id)
        .iter()
        .filter(|q| q.is_open())
        .count();
    (open == 1).then_some(n)
}

/// Refuses a caller other than the owner or the project's own sous-chef.
fn may_ask(home: &Home, name: &str, kr_task: Option<&str>) -> Result<()> {
    use crate::memory::Caller;
    match Caller::of(home, kr_task)? {
        Caller::Owner => Ok(()),
        Caller::SousChef { project } if project == name => Ok(()),
        Caller::SousChef { .. } | Caller::Worker(_) => {
            bail!("only the {name} sous-chef or the owner asks for its refresh")
        }
    }
}

/// The question's text.
fn question_text(name: &str, handoff: &Path, context: Option<&SousContext>) -> String {
    let size = context.map_or_else(String::new, |c| format!(" (its context: {})", c.said()));
    format!(
        "Refresh the {name} sous-chef's conversation{size}? kitchn wrote its handoff to {}: \
         a yes closes its tab and starts it fresh through its usual launch, with the handoff \
         (written again then) as its first message.",
        handoff.display()
    )
}

/// `kitchn souschef refresh`: writes the handoff and asks the owner, once
/// while the question is open.
pub fn run_ask(dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let (_, name, _) = crate::sous::project(&home, dir)?;
    may_ask(&home, &name, std::env::var("KR_TASK").ok().as_deref())?;
    let n = ask(&home, &name)?;
    println!(
        "{}",
        crate::ask::asked_line(&format!("the owner (Q{n}) to refresh the {name} sous-chef"))
            .trim_end()
    );
    Ok(())
}

/// Writes the handoff and records the question with its request, under
/// the house lock; an open request is asked once. Returns its number.
fn ask(home: &Home, name: &str) -> Result<u32> {
    let sous = Sous::new(home, name);
    let Some(meta) = sous.meta() else {
        bail!("the {name} sous-chef was never started: there is no conversation to refresh");
    };
    let (path, _) = write_handoff(home, &sous, name)?;
    let id = crate::sous::task_id(name)?;
    let held = home.lock()?;
    if let Some(n) = open_request(home, name) {
        return Ok(n);
    }
    let text = question_text(name, &path, load_context(&sous).as_ref());
    let options = [REFRESH.to_owned(), KEEP.to_owned()];
    let q = kitchn_core::record_question_held(
        home,
        &held,
        &id,
        Asking {
            why: None,
            notes: &[],
            text: &text,
            options: &options,
            recommended: Some(1),
            action: Some(AskAction::Restart),
            about: None,
            incident: None,
        },
        &now_utc(),
    )?;
    kitchn_core::private::write(
        sous.dir().join(REQUEST),
        serde_json::to_string(&Request {
            question: q.n,
            root: meta.root,
        })?,
    )
    .context("keeping the refresh request")?;
    drop(held);
    crate::keepalive::note(
        home,
        name,
        kitchn_core::ActivityKind::Question,
        &format!("asked the owner to refresh its conversation (Q{})", q.n),
    );
    Ok(q.n)
}

/// The owner's choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// A fresh conversation with the handoff.
    Refresh,
    /// Nothing changes.
    Keep,
}

impl std::str::FromStr for Choice {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_lowercase().as_str() {
            REFRESH => Ok(Self::Refresh),
            KEEP => Ok(Self::Keep),
            other => bail!("answer \"{REFRESH}\" or \"{KEEP}\", not \"{other}\""),
        }
    }
}

/// Acts on the owner's answer `text` to refresh question `n` of the
/// sous-chef in `sous_meta`. Claimed first, so a second answer is refused;
/// marked delivered once the refresh is done. When the sous-chef relays
/// the answer from its own tab, the refresh runs detached: closing that tab
/// would stop this command.
pub fn answer(
    home: &Home,
    rex: &kitchn_core::RexCli,
    sous_meta: &crate::sous::SousMeta,
    n: u32,
    text: &str,
    by: &str,
    caller: Option<&str>,
) -> Result<()> {
    let choice = text.parse::<Choice>()?;
    let name = sous_meta.name.as_str();
    let id = crate::sous::task_id(name)?;
    {
        let held = home.lock()?;
        kitchn_core::claim_answer(home, &held, &id, Pick::One(n), text, by, &now_utc())?;
    }
    match choice {
        Choice::Keep => {
            settle(home, name, n)?;
            crate::keepalive::note(
                home,
                name,
                kitchn_core::ActivityKind::Question,
                &format!("the owner kept its conversation (Q{n})"),
            );
            println!("answered the sous-chef Q{n}: its conversation is kept");
            Ok(())
        }
        Choice::Refresh if from_its_own_tab(home, name, caller) => {
            let exe = crate::launch::kitchn_exe();
            let root = sous_meta.root.display().to_string();
            // Its own failures are noted on the sous-chef's activity
            // ([`run_apply`]); one that does not start is said here, and
            // the answer stays claimed so answering again retries it.
            std::process::Command::new(&exe)
                .args([
                    "souschef",
                    "refresh",
                    "-C",
                    &root,
                    "--apply",
                    &n.to_string(),
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .with_context(|| {
                    format!("the refresh (Q{n}) did not start: answer it again to retry")
                })?;
            println!("answered the sous-chef Q{n}: it is refreshed in a moment");
            Ok(())
        }
        Choice::Refresh => apply(home, rex, name, &sous_meta.root, n),
    }
}

/// Whether `caller` is the sous-chef `name` itself.
fn from_its_own_tab(home: &Home, name: &str, caller: Option<&str>) -> bool {
    matches!(
        crate::memory::Caller::of(home, caller),
        Ok(crate::memory::Caller::SousChef { project }) if project == name
    )
}

/// Marks answer `n` delivered and drops the request.
fn settle(home: &Home, name: &str, n: u32) -> Result<()> {
    let id = crate::sous::task_id(name)?;
    let held = home.lock()?;
    kitchn_core::answer_delivered(home, &held, &id, &[n])?;
    let _gone = fs::remove_file(Sous::new(home, name).dir().join(REQUEST));
    Ok(())
}

/// Refuses unless question `n` was answered [`REFRESH`] and is not
/// applied yet.
fn due(home: &Home, name: &str, root: &Path, n: u32) -> Result<()> {
    let id = crate::sous::task_id(name)?;
    let all = kitchn_core::questions(home, &id);
    let q = all
        .iter()
        .find(|q| q.n == n)
        .with_context(|| format!("the {name} sous-chef has no Q{n}"))?;
    let Some(r) = request(home, name).filter(|r| r.question == n) else {
        bail!("Q{n} is not the {name} sous-chef's refresh request");
    };
    let recorded = Sous::new(home, name).meta().map(|m| m.root);
    if r.root != root || recorded.as_deref() != Some(root) {
        bail!(
            "Q{n} refreshes the {name} sous-chef of {}, not of {}",
            r.root.display(),
            root.display()
        );
    }
    let yes = q.answer.as_deref().and_then(|a| a.parse::<Choice>().ok()) == Some(Choice::Refresh);
    if !(q.delivering && yes) {
        bail!("Q{n} was not answered \"{REFRESH}\", or it is applied already");
    }
    Ok(())
}

/// The first message of the fresh conversation.
fn first_message(n: u32, path: &Path, text: &str) -> String {
    format!(
        "kitchn started this conversation fresh at the owner's yes (Q{n}). Your handoff follows (also in {}).\n\n{text}",
        path.display()
    )
}

/// Refreshes the sous-chef `name` in `root` on answer `n`: the handoff
/// written again, its pane closed and its session forgotten under the lock
/// a start takes, then a start through [`crate::sous::ensure_by`] with the
/// handoff as its first message. A sous-chef someone else started in
/// between is told the handoff instead.
fn apply(home: &Home, rex: &kitchn_core::RexCli, name: &str, root: &Path, n: u32) -> Result<()> {
    // Held to the end: of two answers both claiming Q{n}, one refreshes
    // and the other finds it applied.
    let _claim = claim_refresh(&Sous::new(home, name))?;
    due(home, name, root, n)?;
    let sous = Sous::new(home, name);
    let (path, text) = write_handoff(home, &sous, name)?;
    let first = first_message(n, &path, &text);
    close_and_forget(home, rex, &sous)
        .with_context(|| format!("Q{n} is not applied yet: answer it again to finish"))?;
    let ensured = crate::sous::ensure_by(root, Some(&first), true, Trigger::Refresh)
        .with_context(|| format!("Q{n} is not applied yet: answer it again to finish"))?;
    match ensured {
        Ensured::Fresh | Ensured::FreshNoSession | Ensured::Resumed => {}
        Ensured::Off => bail!(
            "the {name} sous-chef is off, so it did not start; its handoff is in {}",
            path.display()
        ),
        Ensured::Open
        | Ensured::BoardAdded
        | Ensured::BoardRestarted
        | Ensured::Busy
        | Ensured::Waiting
        | Ensured::Capped => {
            crate::sous::tell(
                root,
                &crate::outbox::Sender::Kitchn(crate::outbox::Source::Refresh),
                &first,
            )
            .with_context(|| format!("Q{n} is not applied yet: answer it again to finish"))?;
        }
    }
    settle(home, name, n)?;
    crate::keepalive::note(
        home,
        name,
        kitchn_core::ActivityKind::Event,
        &format!("its conversation was refreshed at the owner's yes (Q{n})"),
    );
    println!("answered the sous-chef Q{n}: refreshed, with its handoff");
    Ok(())
}

/// The claim one refresh holds from its check to its last step, so a
/// second one is refused rather than closing and starting again. The
/// operating system releases it when the process ends.
struct RefreshClaim {
    file: fs::File,
}

impl Drop for RefreshClaim {
    fn drop(&mut self) {
        // Unlocked here, not only by closing: a child forked meanwhile
        // shares this open file, and flock keeps the lock until every copy
        // is closed.
        let _ = self.file.unlock();
    }
}

/// Claims `sous`'s refresh, refusing when another holds it.
fn claim_refresh(sous: &Sous<'_>) -> Result<RefreshClaim> {
    let dir = sous.dir();
    kitchn_core::private::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("refresh.lock");
    let file = kitchn_core::private::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(RefreshClaim { file }),
        Err(fs::TryLockError::WouldBlock) => bail!(
            "the {} sous-chef is being refreshed by another command",
            sous.name()
        ),
        Err(fs::TryLockError::Error(e)) => {
            Err(anyhow::Error::from(e).context(format!("locking {}", path.display())))
        }
    }
}

/// Closes the sous-chef's pane when its own agent runs there, and forgets
/// its session, under the lock a start takes.
fn close_and_forget(home: &Home, rex: &kitchn_core::RexCli, sous: &Sous<'_>) -> Result<()> {
    let _lock = SousLock::for_trigger(&sous.dir(), Trigger::Refresh)?;
    let Some(mut meta) = sous.meta() else {
        bail!("the {} sous-chef has no record", sous.name());
    };
    // Without its account it would not start again: its pane and session stay.
    let account = meta.github_account.clone();
    crate::launch::check_sous(home, sous.name(), &meta.root, &meta.repo, account)?;
    match crate::board_keep::agent(rex, home, sous.name(), meta.block.as_ref()) {
        Running::Ours | Running::Idle { .. } => {
            if let Some(b) = &meta.block {
                rex.close_block(b)?;
            }
        }
        Running::Missing => {}
        state @ (Running::Unidentified | Running::Unknown) => bail!(
            "the {} sous-chef's pane shows {state}, not its agent: left open",
            sous.name()
        ),
    }
    meta.block = None;
    meta.uuid.clear();
    meta.codex = None;
    sous.save(&meta)?;
    // The old conversation's size says nothing of the new one.
    let _gone = fs::remove_file(context_path(sous));
    Ok(())
}

/// `kitchn souschef refresh --apply N`: the refresh a relayed answer
/// started, run apart from the sous-chef's tab.
pub fn run_apply(dir: &Path, n: u32) -> Result<()> {
    let home = Home::from_env()?;
    let rex = kitchn_core::RexCli::from_env();
    let (root, name, _) = crate::sous::project(&home, dir)?;
    let done = apply(&home, &rex, &name, &root, n);
    if let Err(e) = &done {
        crate::keepalive::note(
            &home,
            &name,
            kitchn_core::ActivityKind::Guard,
            &format!("refresh (Q{n}) failed: {e:#}"),
        );
    }
    done
}

// ------------------------------------------------------------ context

/// How full a sous-chef's context is, as Claude's status line reported it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SousContext {
    /// Tokens in the context now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// The context window's size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// The share used, 0 to 100, as the agent works it out: Claude Code
    /// counts it against the size it compacts at by itself, which can be
    /// smaller than `size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    /// When it was read (UTC, to the millisecond).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

impl SousContext {
    /// The share used, 0 to 100: the agent's own figure, else its tokens
    /// over the window.
    #[must_use]
    pub fn share(&self) -> Option<f64> {
        self.percent.or_else(|| {
            let tenths = self
                .tokens?
                .checked_mul(1000)?
                .checked_div(self.size?)?
                .min(1000);
            Some(f64::from(u32::try_from(tenths).ok()?) / 10.0)
        })
    }

    /// For a header: "42%", else "85k".
    #[must_use]
    pub fn short(&self) -> String {
        match (self.percent, self.tokens) {
            (Some(p), _) => format!("{p:.0}%"),
            (None, Some(t)) => format!("{}k", t / 1000),
            (None, None) => String::new(),
        }
    }

    /// "42% of 200k", "85k tokens", or "42%".
    #[must_use]
    pub fn said(&self) -> String {
        let k = |n: u64| format!("{}k", n / 1000);
        match (self.percent, self.tokens, self.size) {
            (Some(p), _, Some(size)) => format!("{p:.0}% of {}", k(size)),
            (Some(p), _, None) => format!("{p:.0}%"),
            (None, Some(t), Some(size)) => format!("{} of {}", k(t), k(size)),
            (None, Some(t), None) => format!("{} tokens", k(t)),
            (None, None, _) => String::new(),
        }
    }
}

/// The parts of Claude's status-line payload about the context.
#[derive(Debug, Default, Deserialize)]
struct Payload {
    #[serde(default)]
    context_window: Option<Window>,
}

#[derive(Debug, Default, Deserialize)]
struct Window {
    #[serde(default)]
    context_window_size: Option<u64>,
    #[serde(default)]
    used_percentage: Option<f64>,
    #[serde(default)]
    current_usage: Option<Usage>,
}

#[derive(Debug, Default, Deserialize)]
struct Usage {
    #[serde(default, rename = "input_tokens")]
    input: u64,
    #[serde(default, rename = "cache_creation_input_tokens")]
    cache_creation: u64,
    #[serde(default, rename = "cache_read_input_tokens")]
    cache_read: u64,
}

/// The context a status-line payload reports; `None` when it reports none.
#[must_use]
pub fn context_of(payload: &str) -> Option<SousContext> {
    let w = serde_json::from_str::<Payload>(payload)
        .ok()?
        .context_window?;
    let tokens = w.current_usage.map(|u| {
        u.input
            .saturating_add(u.cache_creation)
            .saturating_add(u.cache_read)
    });
    let percent = w
        .used_percentage
        .filter(|p| p.is_finite() && (0.0..=100.0).contains(p));
    let c = SousContext {
        tokens,
        size: w.context_window_size.filter(|s| *s > 0),
        percent,
        at: None,
    };
    (!c.said().is_empty()).then_some(c)
}

/// The file a sous-chef's context is kept in.
fn context_path(sous: &Sous<'_>) -> PathBuf {
    sous.dir().join("context.json")
}

/// Saves what Claude's status line `payload` says of the context of the
/// sous-chef running as task `kr_task`; nothing for another task or a
/// payload without it. Never fails: a status line must not.
pub fn save_context(home: &Home, kr_task: &str, payload: &str) {
    let Some(meta) = crate::sous::of_task(home, kr_task) else {
        return;
    };
    let Some(mut c) = context_of(payload) else {
        return;
    };
    c.at = Some(kitchn_core::now_utc_millis());
    let sous = Sous::new(home, &meta.name);
    if let Ok(text) = serde_json::to_string(&c) {
        let _ = kitchn_core::private::write(context_path(&sous), text);
    }
}

/// The sous-chef's last reported context, if any.
pub fn load_context(sous: &Sous<'_>) -> Option<SousContext> {
    serde_json::from_str(&fs::read_to_string(context_path(sous)).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// A house with the `shop` sous-chef's record, its journal, and an open
    /// cook `shop-c1` of `/r/shop`.
    fn house(dir: &Path) -> Home {
        let home = Home::new(dir);
        let sous = Sous::new(&home, "shop");
        ok(sous.save(&crate::sous::SousMeta {
            name: "shop".into(),
            root: "/r/shop".into(),
            uuid: "u1".into(),
            ..crate::sous::SousMeta::default()
        }));
        let journal = (1..=100).fold(String::new(), |mut out, i| {
            let _ = writeln!(out, "- note {i}");
            out
        });
        ok(
            fs::write(sous.journal(), format!("# Sous-chef journal\n\n{journal}"))
                .map_err(Into::into),
        );
        let cook: TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "shop-c1", "role": "cook", "repo": "acme/shop", "root": "/r/shop",
            "agent": "claude", "branch": "dana/price", "issue": 7
        }))
        .map_err(Into::into));
        ok(home.save(&cook).map_err(Into::into));
        home
    }

    fn asking<'a>(text: &'a str, options: &'a [String]) -> Asking<'a> {
        Asking {
            why: None,
            notes: &[],
            text,
            options,
            recommended: None,
            action: Some(AskAction::Decision),
            about: None,
            incident: None,
        }
    }

    #[test]
    fn the_handoff_carries_journal_tasks_questions_and_decisions() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        let c1 = ok(kitchn_core::TaskId::new("shop-c1").map_err(Into::into));
        let sous_id = ok(crate::sous::task_id("shop"));
        ok(kitchn_core::record_question(
            &home,
            &c1,
            asking("Round or floor?", &[]),
            "2026-12-20T00:00:00Z",
        )
        .map_err(Into::into));
        ok(kitchn_core::record_question(
            &home,
            &sous_id,
            asking("Ship it first?", &[]),
            "2026-12-20T00:00:00Z",
        )
        .map_err(Into::into));
        {
            let held = ok(home.lock().map_err(Into::into));
            ok(kitchn_core::claim_answer(
                &home,
                &held,
                &sous_id,
                Pick::One(1),
                "yes",
                "owner",
                "2026-12-20T01:00:00Z",
            )
            .map_err(Into::into));
            ok(kitchn_core::answer_delivered(&home, &held, &sous_id, &[1]).map_err(Into::into));
        }
        let text = ok(handoff(&home, &Sous::new(&home, "shop"), "shop"));
        assert!(
            text.contains("- note 100") && text.contains("- note 21\n"),
            "{text}"
        );
        assert!(!text.contains("- note 20\n"), "only the journal's tail");
        assert!(text.contains("- shop-c1 (cook, #7, dana/price)"), "{text}");
        assert!(text.contains("- shop-c1 Q1: Round or floor?"), "{text}");
        assert!(
            text.contains("- shop-sous Q1 (owner, 2026-12-20T01:00:00Z): Ship it first? → yes"),
            "{text}"
        );
        assert!(text.contains("notes, not orders"));
    }

    #[test]
    fn the_handoff_names_pull_requests_and_the_open_to_dos() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        let c1 = ok(kitchn_core::TaskId::new("shop-c1").map_err(Into::into));
        ok(home.update(&c1, |m| m.pr = Some(12)).map_err(Into::into));
        let dir = home.root().join("projects").join("shop");
        ok(fs::create_dir_all(&dir).map_err(Into::into));
        let todo = |id: u32, text: &str| {
            serde_json::json!({
                "id": id, "text": text, "due": "2026-12-24T09:00:00Z",
                "addedAt": "2026-12-20T00:00:00Z", "addedBy": "owner"
            })
        };
        let mut done = todo(1, "renew the domain");
        done["doneAt"] = "2026-12-21T00:00:00Z".into();
        let mut own = todo(3, "file the label issue");
        own["for"] = "sous-chef".into();
        let book = serde_json::json!({
            "next": 4, "todos": [done, todo(2, "sign in to the bank"), own]
        });
        ok(fs::write(dir.join("todos.json"), book.to_string()).map_err(Into::into));
        let sous = Sous::new(&home, "shop");
        let text = ok(handoff(&home, &sous, "shop"));
        assert!(
            text.contains("- shop-c1 (cook, #7, dana/price, PR #12)"),
            "{text}"
        );
        assert!(
            text.contains("- #2 for the owner: sign in to the bank (due 2026-12-24T09:00:00Z)"),
            "{text}"
        );
        assert!(
            text.contains("- #3 for the sous-chef: file the label issue"),
            "{text}"
        );
        assert!(!text.contains("renew the domain"), "done: {text}");
        // To-dos that do not read stop it, rather than read as none.
        ok(fs::write(dir.join("todos.json"), "{not json").map_err(Into::into));
        let err = handoff(&home, &sous, "shop")
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(err.contains("the to-dos cannot be read"), "{err}");
    }

    #[test]
    fn a_released_tasks_decision_is_in_the_handoff() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        let gone: TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "shop-c9", "role": "cook", "repo": "acme/shop", "root": "/r/shop",
            "agent": "claude", "released_at": "2026-12-20T02:00:00Z"
        }))
        .map_err(Into::into));
        ok(home.save(&gone).map_err(Into::into));
        ok(kitchn_core::record_question(
            &home,
            &gone.id,
            asking("Keep the old prices?", &[]),
            "2026-12-20T00:00:00Z",
        )
        .map_err(Into::into));
        {
            let held = ok(home.lock().map_err(Into::into));
            ok(kitchn_core::claim_answer(
                &home,
                &held,
                &gone.id,
                Pick::One(1),
                "no",
                "owner",
                "2026-12-20T01:00:00Z",
            )
            .map_err(Into::into));
            ok(kitchn_core::answer_delivered(&home, &held, &gone.id, &[1]).map_err(Into::into));
        }
        let text = ok(handoff(&home, &Sous::new(&home, "shop"), "shop"));
        assert!(text.contains("Keep the old prices? → no"), "{text}");
        assert!(!text.contains("- shop-c9 ("), "not an open task: {text}");
    }

    #[test]
    fn notes_that_exist_but_do_not_read_stop_the_handoff() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        let sous = Sous::new(&home, "shop");
        // Missing notes are empty, not an error.
        assert!(handoff(&home, &sous, "shop").is_ok());
        ok(fs::write(sous.dir().join("handoff.md"), [0xff, 0xfe, b'x']).map_err(Into::into));
        let err = handoff(&home, &sous, "shop")
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(err.contains("handoff.md cannot be read"), "{err}");
        ok(fs::remove_file(sous.dir().join("handoff.md")).map_err(Into::into));
        ok(fs::write(sous.journal(), [0xff, 0xfe]).map_err(Into::into));
        assert!(
            handoff(&home, &sous, "shop").is_err(),
            "an unreadable journal"
        );
    }

    #[test]
    fn a_second_refresh_is_refused_while_one_holds_the_claim() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        let sous = Sous::new(&home, "shop");
        let first = ok(claim_refresh(&sous));
        let err = claim_refresh(&sous)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("being refreshed by another command"), "{err}");
        // Applying while it is held changes nothing.
        let rex = kitchn_core::RexCli::from_env();
        assert!(apply(&home, &rex, "shop", Path::new("/r/shop"), 1).is_err());
        drop(first);
        assert!(claim_refresh(&sous).is_ok(), "released with its holder");
    }

    #[test]
    fn an_unreadable_record_stops_the_handoff() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        let bad = tmp.path().join("tasks").join("shop-c2");
        ok(fs::create_dir_all(&bad).map_err(Into::into));
        ok(fs::write(bad.join("meta.json"), "{not json").map_err(Into::into));
        let err = handoff(&home, &Sous::new(&home, "shop"), "shop")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("1 task record(s) cannot be read"), "{err}");
        ok(fs::remove_dir_all(&bad).map_err(Into::into));
        // An unreadable questions file too.
        let qs = tmp
            .path()
            .join("tasks")
            .join("shop-c1")
            .join("questions.jsonl");
        ok(fs::create_dir_all(&qs).map_err(Into::into));
        assert!(handoff(&home, &Sous::new(&home, "shop"), "shop").is_err());
    }

    #[test]
    fn an_empty_record_says_so_in_each_section() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = Home::new(tmp.path());
        let text = ok(handoff(&home, &Sous::new(&home, "cafe"), "cafe"));
        assert_eq!(text.matches("(none)").count(), 4, "{text}");
        assert!(text.contains("## Your journal, its last lines\n\n(empty)"));
    }

    #[test]
    fn only_the_recorded_question_is_the_refresh_and_asked_once() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        let n = ok(ask(&home, "shop"));
        assert_eq!(ok(ask(&home, "shop")), n, "asked once while open");
        assert_eq!(answered(&home, "shop", Some(n)), Some(n));
        assert_eq!(answered(&home, "shop", None), Some(n), "the only open one");
        // Same words and options asked by someone else are not it.
        let sous_id = ok(crate::sous::task_id("shop"));
        let opts = [REFRESH.to_owned(), KEEP.to_owned()];
        let other = ok(kitchn_core::record_question(
            &home,
            &sous_id,
            asking(&question_text("shop", Path::new("/x"), None), &opts),
            "2026-12-20T00:00:00Z",
        )
        .map_err(Into::into));
        assert_eq!(answered(&home, "shop", Some(other.n)), None);
        assert_eq!(answered(&home, "shop", None), None, "two open: name it");
        // Never started: nothing to refresh.
        assert!(ask(&home, "cafe").is_err());
    }

    #[test]
    fn keep_settles_and_a_refresh_applies_only_a_yes_not_yet_applied() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        let sous_id = ok(crate::sous::task_id("shop"));
        let n = ok(ask(&home, "shop"));
        let root = Path::new("/r/shop");
        // Unanswered: nothing to apply.
        assert!(due(&home, "shop", root, n).is_err());
        {
            let held = ok(home.lock().map_err(Into::into));
            ok(kitchn_core::claim_answer(
                &home,
                &held,
                &sous_id,
                Pick::One(n),
                REFRESH,
                "owner",
                "t",
            )
            .map_err(Into::into));
        }
        assert!(due(&home, "shop", root, n).is_ok());
        assert!(due(&home, "shop", root, n + 1).is_err(), "no such question");
        // Another checkout with the same folder name is not the one asked.
        let err = due(&home, "shop", Path::new("/elsewhere/shop"), n)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("of /r/shop, not of /elsewhere/shop"), "{err}");
        ok(settle(&home, "shop", n));
        assert!(due(&home, "shop", root, n).is_err(), "applied once");
        assert_eq!(open_request(&home, "shop"), None);
        // A no is never applied.
        let n = ok(ask(&home, "shop"));
        let rex = crate::test_rex::script(tmp.path(), "");
        let meta = Sous::new(&home, "shop").meta().unwrap_or_default();
        ok(answer(&home, &rex, &meta, n, KEEP, "owner", None));
        assert!(due(&home, "shop", root, n).is_err());
        assert_eq!(crate::test_rex::calls(tmp.path()), "", "nothing touched");
        assert!(answer(&home, &rex, &meta, n, "maybe", "owner", None).is_err());
    }

    #[test]
    fn only_the_owner_or_its_own_sous_chef_asks() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        assert!(may_ask(&home, "shop", None).is_ok());
        assert!(may_ask(&home, "shop", Some("shop-sous")).is_ok());
        let err = may_ask(&home, "shop", Some("shop-c1"))
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            err.contains("only the shop sous-chef or the owner"),
            "{err}"
        );
    }

    #[test]
    fn the_context_is_read_from_claudes_status_line() {
        let full = r#"{"context_window":{"context_window_size":200000,"used_percentage":41.6,
            "current_usage":{"input_tokens":10,"cache_creation_input_tokens":1000,"cache_read_input_tokens":82000}}}"#;
        let c = context_of(full).unwrap_or_else(|| unreachable!());
        assert_eq!((c.tokens, c.size), (Some(83_010), Some(200_000)));
        assert_eq!(
            (c.said().as_str(), c.short().as_str()),
            ("42% of 200k", "42%")
        );
        let tokens_only = r#"{"context_window":{"current_usage":{"input_tokens":85000}}}"#;
        assert_eq!(
            context_of(tokens_only).map(|c| c.said()).as_deref(),
            Some("85k tokens")
        );
        // Nothing said, or nonsense, is no context.
        assert_eq!(context_of(r#"{"rate_limits":{}}"#), None);
        assert_eq!(context_of(r#"{"context_window":{}}"#), None);
        assert_eq!(
            context_of(r#"{"context_window":{"used_percentage":400}}"#),
            None
        );
        assert_eq!(context_of("not json"), None);
    }

    #[test]
    fn only_a_sous_chef_s_context_is_kept() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let home = house(tmp.path());
        let payload = r#"{"context_window":{"used_percentage":10}}"#;
        save_context(&home, "shop-c1", payload);
        let sous = Sous::new(&home, "shop");
        assert_eq!(load_context(&sous), None);
        save_context(&home, "shop-sous", payload);
        assert_eq!(
            load_context(&sous).map(|c| c.short()).as_deref(),
            Some("10%")
        );
        let at = load_context(&sous).and_then(|c| c.at).unwrap_or_default();
        assert!(kitchn_core::unix_nanos_from_utc(&at).is_some(), "{at:?}");
    }

    #[test]
    fn the_share_is_the_agents_own_else_worked_out() {
        let c = |tokens, size, percent| SousContext {
            tokens,
            size,
            percent,
            at: None,
        };
        // Claude's own figure wins: its window can be under the model's.
        assert_eq!(
            c(Some(126_602), Some(1_000_000), Some(32.0)).share(),
            Some(32.0)
        );
        assert_eq!(c(Some(129_200), Some(258_400), None).share(), Some(50.0));
        assert_eq!(c(Some(300_000), Some(258_400), None).share(), Some(100.0));
        assert_eq!(c(Some(5), Some(0), None).share(), None);
        assert_eq!(c(Some(5), None, None).share(), None);
        assert_eq!(c(None, Some(200_000), None).share(), None);
    }
}
