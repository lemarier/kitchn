//! A worker's question asked in its agent's own dialog (Claude Code's
//! `AskUserQuestion`, a Codex approval or choice prompt) reaches its
//! sous-chef as if it had run `kitchn ask`.
//!
//! The ask guard denies Claude's dialog to the workers it covers
//! ([`crate::hook`]); this catches what still gets through (the guard
//! off, a Codex prompt). When the watcher's look (`kitchn status
//! --record`) finds a covered worker blocked at such a prompt, kitchn reads
//! its screen, takes the question and its numbered options, bounded and
//! redacted, and files them as the worker's question, once per dialog: the
//! task's record keeps the dialog it filed (`dialog`).
//!
//! Filing and telling the sous-chef are one durable step: the record says
//! whether the question was announced, and every look retries until the
//! sous-chef's outbox has taken it, under a key per question, so it is
//! said once.
//!
//! A permission prompt (Claude's or Codex's) is the owner's to answer, as
//! an approval is: kitchn offers only its one-time options and never
//! chooses one that grants lasting permission ("don't ask again", auto
//! mode).
//!
//! `kitchn answer` to that question selects the option in the pane by its
//! number, then types any text after it as the answer's order, once the
//! dialog has closed; free text goes into the dialog's "Type something"
//! field. It reads the screen again first, and refuses, typing nothing,
//! when the dialog is gone or changed. When another question takes the
//! dialog's place, the order is not typed into it: that question is filed
//! in turn.
//!
//! A filed question ends with its dialog. While it is open, each look reads
//! the pane once more and withdraws it, as kitchn and saying why, on proof
//! that the dialog is gone: the screen was read and shows none or another,
//! or its task ended. A screen that cannot be read, is blank or shows a
//! dialog kitchn does not know proves nothing, whatever the agent's status
//! says: the next look reads it again. An answer holds
//! the task's [`LineLock`] from before it reads the dialog until its keys
//! are typed and recorded, and a withdrawal takes that lock without
//! waiting, then finds the question still open under the house lock: of the
//! two, one counts.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, AskAction, Asking, BlockId, Cause, Home, HouseLock, Observation, Question, Rex, RexCli,
    TaskId, TaskMeta, TaskState,
};
use serde::{Deserialize, Serialize};

use crate::hook::{Asker, later_than};
use crate::pane_lock::LineLock;
use crate::screen::{ENTERS, NotSent};
use crate::util::now_utc;

/// The record's field holding the dialog filed as a question.
pub const DIALOG: &str = "dialog";

/// How many of the screen's last lines are read for a dialog.
const SCREEN_LINES: usize = 60;

/// How far above its footer a dialog's options are looked for.
const SCAN_LINES: usize = 40;

/// The most lines of a dialog's question read above its options.
const QUESTION_LINES: usize = 12;

/// The longest question kept, in characters.
const MAX_QUESTION: usize = 600;

/// The longest option kept, in characters (`kitchn ask`'s own limit).
const MAX_OPTION: usize = 120;

/// The most options offered (one key each on the board).
const MAX_OPTIONS: usize = 9;

/// How long a pane is given to take a key before its screen is read.
const SETTLE: Duration = Duration::from_millis(250);

/// The most looks at a pane for its dialog to close after a selection
/// ([`SETTLE`] apart): about five seconds.
const CLOSE_LOOKS: u32 = 20;

/// What a dialog's footer says, one of these with "esc".
pub(crate) const FOOTERS: [&str; 6] = [
    "enter to select",
    "enter to submit",
    "enter to confirm",
    "press enter",
    "enter continue",
    "tab to amend",
];

/// Words of an option that grants lasting permission, not one-time.
const LASTING: [&str; 7] = [
    "don't ask again",
    "do not ask again",
    "always",
    "auto mode",
    "this session",
    "for the rest of",
    "remember",
];

/// The marks an agent draws before its selected option.
pub(crate) const SELECTED: [char; 3] = ['❯', '›', '>'];

/// What choosing an option does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoiceKind {
    /// Answers the question.
    Pick,
    /// Opens a field for free text ("Type something").
    Free,
    /// Grants lasting permission: never offered, never chosen.
    Lasting,
}

/// One option of a dialog, as its pane numbers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// Its number in the pane, from 1.
    pub n: u32,
    /// Its label, one line, redacted and bounded.
    pub label: String,
    /// What choosing it does.
    pub kind: ChoiceKind,
}

impl Choice {
    fn of(n: u32, label: &str) -> Self {
        let lower = label.to_lowercase().replace('’', "'");
        let kind = if lower.starts_with("type something") {
            ChoiceKind::Free
        } else if LASTING.iter().any(|w| lower.contains(w)) {
            ChoiceKind::Lasting
        } else {
            ChoiceKind::Pick
        };
        Self {
            n,
            label: bounded(label, MAX_OPTION),
            kind,
        }
    }
}

/// What a dialog asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Prompt {
    /// An answer to a question: the sous-chef may give it.
    Question,
    /// Permission to act: only the owner gives it.
    Permission,
}

/// A question dialog read from a pane's screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    /// The question, one line, redacted and bounded.
    pub question: String,
    /// Its options, in the pane's order.
    pub choices: Vec<Choice>,
    /// What it asks for: a permission prompt by its agent's status or by
    /// an option granting lasting permission.
    pub prompt: Prompt,
}

impl Dialog {
    /// What tells one dialog from another: its question and options.
    #[must_use]
    pub fn key(&self) -> String {
        std::iter::once(self.question.as_str())
            .chain(self.choices.iter().map(|c| c.label.as_str()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The options offered as answers: neither the free-text one nor one
    /// granting lasting permission.
    #[must_use]
    pub fn offered(&self) -> Vec<String> {
        self.choices
            .iter()
            .filter(|c| c.kind == ChoiceKind::Pick)
            .take(MAX_OPTIONS)
            .map(|c| c.label.clone())
            .collect()
    }

    fn free(&self) -> Option<&Choice> {
        self.choices.iter().find(|c| c.kind == ChoiceKind::Free)
    }

    fn picks(&self) -> impl Iterator<Item = &Choice> {
        self.choices.iter().filter(|c| c.kind == ChoiceKind::Pick)
    }

    /// The options an answer may name, numbered as in the pane.
    fn numbered(&self) -> String {
        self.choices
            .iter()
            .filter(|c| c.kind != ChoiceKind::Lasting)
            .map(|c| format!("{}) {}", c.n, c.label))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// The keys that give `answer` to this dialog: an option's label, or
    /// its number, either followed by text to type after it; else, when
    /// the dialog has one, its free-text option with `answer` as the text.
    ///
    /// # Errors
    /// When `answer` names no option and the dialog takes no free text, a
    /// number names no option or one granting lasting permission, or the
    /// free-text option comes without text.
    pub fn plan(&self, answer: &str) -> Result<Plan> {
        let answer = answer.trim();
        // Naming a lasting option is refused before a one-time option's
        // label ("Yes") could match its start.
        let plain = |t: &str| t.to_lowercase().replace('’', "'");
        if let Some(c) = self
            .choices
            .iter()
            .filter(|c| c.kind == ChoiceKind::Lasting)
            .find(|c| {
                let answer = plain(answer);
                answer.starts_with(&plain(&c.label)) || LASTING.iter().any(|w| answer.contains(w))
            })
        {
            bail!(
                "option {} grants lasting permission, which kitchn never chooses: answer with a one-time option ({})",
                c.n,
                self.numbered()
            );
        }
        if let Some(c) = self.picks().find(|c| c.label.eq_ignore_ascii_case(answer)) {
            return Ok(Plan::Select { n: c.n, then: None });
        }
        if let Some((n, rest)) = leading_number(answer) {
            let Some(c) = self.choices.iter().find(|c| c.n == n) else {
                bail!("the dialog has no option {n}: {}", self.numbered());
            };
            let then = (!rest.is_empty()).then(|| rest.to_owned());
            return match c.kind {
                ChoiceKind::Pick => Ok(Plan::Select { n, then }),
                ChoiceKind::Free => match then {
                    Some(text) => Ok(Plan::Write { n, text }),
                    None => bail!("option {n} takes text: answer \"{n} <text>\""),
                },
                ChoiceKind::Lasting => bail!(
                    "option {n} grants lasting permission, which kitchn never chooses: answer with a one-time option ({})",
                    self.numbered()
                ),
            };
        }
        let lower = answer.to_lowercase();
        let named = self
            .picks()
            .filter_map(|c| {
                let rest = lower.strip_prefix(&c.label.to_lowercase())?;
                rest.starts_with(is_separator).then_some((c, rest.len()))
            })
            .max_by_key(|(c, _)| c.label.len());
        if let Some((c, rest_len)) = named {
            let rest = answer
                .get(answer.len().saturating_sub(rest_len)..)
                .unwrap_or_default();
            let rest = trim_separators(rest);
            return Ok(Plan::Select {
                n: c.n,
                then: (!rest.is_empty()).then(|| rest.to_owned()),
            });
        }
        match self.free() {
            Some(c) => Ok(Plan::Write {
                n: c.n,
                text: answer.to_owned(),
            }),
            None => bail!(
                "\"{answer}\" names none of the dialog's options ({}): answer with an option's number or name, then any order text",
                self.numbered()
            ),
        }
    }
}

/// What answering a dialog types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Choose option `n`, then type `then` as the answer's order, if any.
    Select {
        /// The option's number.
        n: u32,
        /// Text typed once the dialog has closed.
        then: Option<String>,
    },
    /// Choose the free-text option `n` and type `text` into its field.
    Write {
        /// The free-text option's number.
        n: u32,
        /// The text.
        text: String,
    },
}

/// Whether `c` ends a number or a label at the start of an answer.
fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '.' | ':' | ')' | ',' | ';' | '-' | '—')
}

fn trim_separators(text: &str) -> &str {
    text.trim_start_matches(is_separator).trim()
}

/// An answer that starts with a number: the number and the text after it.
fn leading_number(answer: &str) -> Option<(u32, &str)> {
    let end = answer
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(answer.len());
    let n = answer.get(..end)?.parse().ok()?;
    let rest = answer.get(end..)?;
    (rest.is_empty() || rest.starts_with(is_separator)).then(|| (n, trim_separators(rest)))
}

/// A numbered option line: its number and label.
fn option_line(line: &str) -> Option<(u32, &str)> {
    let rest = line.trim_start().trim_start_matches(SELECTED).trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    let n = rest.get(..end)?.parse().ok()?;
    let label = rest.get(end..)?.strip_prefix(". ")?.trim();
    (!label.is_empty()).then_some((n, label))
}

/// Whether a line ends a dialog's question going up: a rule, a dialog
/// header (Claude's "Ask · …" tabs), or the conversation above (an
/// agent's message or prompt marks).
fn above_question(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('─')
        || t == "Ask"
        || t.starts_with("Ask ")
        || t.starts_with(['⏺', '•', '❯', '›', '>', '╰', '│'])
}

/// One line, secrets out ([`kitchn_core::redact`]), cut to `max`
/// characters.
fn bounded(text: &str, max: usize) -> String {
    let line = kitchn_core::redact(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if line.chars().count() <= max {
        return line;
    }
    let mut cut: String = line.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The question dialog at the bottom of `screen`, if one is there: its
/// footer is the screen's last line and offers enter and esc, numbered
/// options 1 to n stand above it, and the question above them. A
/// folder-trust prompt is not a question (see [`crate::trust`]).
#[must_use]
pub fn parse(screen: &str) -> Option<Dialog> {
    let lines: Vec<&str> = screen.lines().collect();
    let footer_at = lines.iter().rposition(|l| !l.trim().is_empty())?;
    let footer = lines.get(footer_at)?.to_lowercase();
    if !footer.contains("esc") || !FOOTERS.iter().any(|f| footer.contains(f)) {
        return None;
    }
    if lines
        .iter()
        .map(|l| l.to_lowercase())
        .any(|l| l.contains("trust this folder") || l.contains("trust this repository"))
    {
        return None;
    }
    // Going up from the footer: options n, n-1, …, 1, with their
    // descriptions between them.
    let mut found: Vec<(u32, &str)> = Vec::new();
    let mut first_at = None;
    for at in (footer_at.saturating_sub(SCAN_LINES)..footer_at).rev() {
        let Some((n, label)) = lines.get(at).and_then(|l| option_line(l)) else {
            continue;
        };
        let expected = found.last().map(|(m, _)| m.checked_sub(1));
        if expected.is_some_and(|e| e != Some(n)) {
            return None;
        }
        found.push((n, label));
        if n == 1 {
            first_at = Some(at);
            break;
        }
    }
    let first_at = first_at?;
    if found.len() > MAX_OPTIONS + 1 {
        return None;
    }
    let mut question: Vec<&str> = Vec::new();
    let mut blanks = 0;
    for line in lines.get(..first_at)?.iter().rev() {
        if line.trim().is_empty() {
            blanks += 1;
            if blanks >= 2 && !question.is_empty() {
                break;
            }
            continue;
        }
        // Claude's dashed rules frame a permission prompt's command.
        if line.trim().starts_with('╌') {
            continue;
        }
        if above_question(line) || question.len() >= QUESTION_LINES {
            break;
        }
        blanks = 0;
        question.push(line.trim());
    }
    question.reverse();
    let question = bounded(&question.join(" "), MAX_QUESTION);
    if question.is_empty() {
        return None;
    }
    let choices: Vec<Choice> = found
        .into_iter()
        .rev()
        .map(|(n, label)| Choice::of(n, label))
        .collect();
    let prompt = if choices.iter().any(|c| c.kind == ChoiceKind::Lasting) {
        Prompt::Permission
    } else {
        Prompt::Question
    };
    Some(Dialog {
        question,
        choices,
        prompt,
    })
}

/// The dialog a task's record says was filed, and as which question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filed {
    /// The question it was filed as.
    pub q: u32,
    /// The dialog's [`Dialog::key`].
    pub key: String,
    /// The agent's Rex status message when it was read: the same message
    /// again is the same dialog, and its screen is not read again.
    pub seen: String,
    /// What it asks for.
    pub prompt: Prompt,
    /// Whether the sous-chef's outbox took the question: until then, each
    /// look tells it again.
    pub announced: bool,
}

impl Filed {
    /// The dialog `meta`'s record says was filed.
    #[must_use]
    pub fn of(meta: &TaskMeta) -> Option<Self> {
        serde_json::from_value(meta.extra.get(DIALOG)?.clone()).ok()
    }

    /// [`Self::of`] while it keeps its dialog from being filed again: not
    /// once its question was withdrawn, when the same prompt on the screen
    /// is a new one, unless the task had ended.
    fn standing(home: &Home, meta: &TaskMeta) -> Option<Self> {
        let filed = Self::of(meta)?;
        let again = kitchn_core::questions(home, &meta.id)
            .iter()
            .any(|q| q.n == filed.q && q.withdrawn().is_some() && ended(meta, q).is_none());
        (!again).then_some(filed)
    }

    /// What `screen` shows of this dialog.
    fn on(&self, screen: &str) -> Shown {
        if screen.trim().is_empty() {
            return Shown::Unread;
        }
        match parse(screen) {
            Some(d) if d.key() == self.key => Shown::Same(d),
            Some(d) if self.typed_in(&d) => Shown::Unread,
            Some(_) => Shown::Other,
            None if crate::screen::ends_in_dialog(screen) => Shown::Unread,
            None => Shown::Nothing,
        }
    }

    /// Whether `now` is this dialog with text typed in its free-text option.
    fn typed_in(&self, now: &Dialog) -> bool {
        let now = now.key();
        let (mut was, mut is) = (self.key.lines(), now.lines());
        was.next() == is.next()
            && self.key.lines().count() == now.lines().count()
            && was
                .zip(is)
                .all(|(was, is)| was == is || Choice::of(0, was).kind == ChoiceKind::Free)
    }
}

/// What a pane's screen shows of a filed dialog.
enum Shown {
    /// The dialog, as filed.
    Same(Dialog),
    /// Another dialog.
    Other,
    /// No dialog.
    Nothing,
    /// Not known: a blank screen, text typed in the dialog's own field, or
    /// a dialog kitchn cannot read.
    Unread,
}

/// What proves that a filed dialog is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gone {
    /// Its pane was read and shows no dialog.
    NotShown,
    /// Its pane was read and shows another dialog.
    Replaced,
    /// The task is done.
    Done,
    /// The task's tab was closed.
    Closed,
    /// The task was released.
    Released,
}

impl Gone {
    /// Why the question of `id`'s dialog is withdrawn.
    fn why(self, id: &TaskId) -> String {
        match self {
            Self::NotShown => format!("its prompt is gone from {id}'s screen"),
            Self::Replaced => format!("another prompt took its place on {id}'s screen"),
            Self::Done => format!("{id} is done"),
            Self::Closed => format!("{id}'s tab was closed"),
            Self::Released => format!("{id} was released"),
        }
    }
}

/// How `meta`'s record says its task ended, if `q` was asked before: a task
/// marked done and given work by hand since can ask again.
fn ended(meta: &TaskMeta, q: &Question) -> Option<Gone> {
    if !meta.is_open() {
        Some(Gone::Released)
    } else if meta.extra_str("closed_at").is_some() {
        Some(Gone::Closed)
    } else {
        meta.done
            .as_ref()
            .filter(|done| !later_than(&q.asked_at, &done.at))
            .map(|_| Gone::Done)
    }
}

/// What `meta`'s pane holds that kitchn relays, if anything: a question
/// or a permission prompt in its agent's own dialog, from a worker the ask
/// guard covers, blocked as Rex reports it.
fn relays(meta: &TaskMeta, seen: &Observation, state: &TaskState) -> Option<Prompt> {
    let covered = Asker::Worker(meta.role).ask_rule().is_some();
    let blocked = matches!(&seen.cause, Cause::RexStatus(s) if s == "blocked");
    let TaskState::Blocked(kind) = state else {
        return None;
    };
    if !covered || !blocked {
        return None;
    }
    match (meta.agent, kind.as_str()) {
        (Agent::Claude | Agent::Codex, "question") => Some(Prompt::Question),
        (Agent::Claude | Agent::Codex, "permission") => Some(Prompt::Permission),
        (Agent::Claude, _) | (Agent::Codex, "owner" | "trust" | "stalled" | "unknown") => None,
        (Agent::Codex, _) => Some(Prompt::Question),
    }
}

/// Whether `meta` has a dialog question still waiting for its answer: the
/// held-pane incident leaves it to the sous-chef and the owner.
#[must_use]
pub fn relayed(home: &Home, meta: &TaskMeta) -> bool {
    Filed::of(meta).is_some_and(|f| open_question(home, &meta.id, f.q).is_some())
}

fn open_question(home: &Home, id: &TaskId, n: u32) -> Option<Question> {
    kitchn_core::questions(home, id)
        .into_iter()
        .find(|q| q.n == n && q.is_open())
}

/// Tells a worker's sous-chef its question `q` as `line`; whether its
/// outbox took it (typed, or queued for when it can take it).
type Announce<'a> = dyn Fn(&TaskMeta, &Question, &str) -> Result<bool> + 'a;

/// The sous-chef's outbox, under the question's own key: a line it took
/// already is not typed again.
fn announce_to_sous(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    q: &Question,
    line: &str,
) -> Result<bool> {
    let key = crate::outbox::Key::Question {
        task: meta.id.clone(),
        n: q.n,
    };
    let from = crate::outbox::Sender::Kitchn(crate::outbox::Source::Board);
    Ok(
        match crate::sous::tell_key(home, rex, &meta.root, &key, &from, line)? {
            crate::sous::Delivery::Told | crate::sous::Delivery::Queued => true,
            crate::sous::Delivery::Off => false,
        },
    )
}

/// What the watcher's look at a task says of its dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Says {
    /// Its agent is blocked at a prompt kitchn relays.
    Asks(Prompt),
    /// Its task is done.
    Done,
    /// None of these.
    Nothing,
}

impl Says {
    fn of(meta: &TaskMeta, seen: &Observation, state: &TaskState) -> Self {
        if let Some(prompt) = relays(meta, seen, state) {
            Self::Asks(prompt)
        } else if seen.state == TaskState::Done {
            Self::Done
        } else {
            Self::Nothing
        }
    }
}

/// What proves that the dialog `filed` as `q` is gone, if anything does:
/// its task ended, or its screen was read and does not show it.
fn gone(
    rex: &impl Rex,
    meta: &TaskMeta,
    (filed, q): (&Filed, &Question),
    says: Says,
) -> Result<Option<Gone>> {
    let ended = ended(meta, q).or((says == Says::Done).then_some(Gone::Done));
    let (None, Some(block)) = (ended, &meta.block) else {
        return Ok(ended);
    };
    let screen = rex.screen_tail(block, SCREEN_LINES)?;
    Ok(match screen.map_or(Shown::Unread, |s| filed.on(&s)) {
        Shown::Other => Some(Gone::Replaced),
        Shown::Nothing => Some(Gone::NotShown),
        Shown::Same(_) | Shown::Unread => None,
    })
}

/// Withdraws question `n`, filed from `meta`'s dialog, for `gone`, under
/// `_lines`: no answer is being typed. The feed's line on it; `None` when it
/// was closed meanwhile.
fn withdraw_held(
    home: &Home,
    held: &HouseLock,
    _lines: &LineLock,
    meta: &TaskMeta,
    n: u32,
    gone: Gone,
) -> Result<Option<String>> {
    let id = &meta.id;
    let all = kitchn_core::questions_checked(home, id)?;
    let Some(q) = all.iter().find(|q| q.n == n && q.is_open()) else {
        return Ok(None);
    };
    // Its answer's keys were sent and not seen taken: they may have been.
    let typed = if q.delivering {
        format!(
            "the {}'s answer was not confirmed and may have reached it",
            q.answered_by.as_deref().unwrap_or("sender")
        )
    } else {
        "nothing was typed".to_owned()
    };
    let why = format!("{}; {typed}", gone.why(id));
    // The mark first: left on a closed question, no look would clear it.
    if !all.iter().any(|q| q.n != n && q.answered_at.is_none()) {
        home.update_held(held, id, |m| {
            m.extra.remove("question_at");
        })?;
    }
    let withdrawn = kitchn_core::withdraw_question(home, held, id, n, &why, &now_utc())?;
    Ok(withdrawn.then(|| format!("withdrew Q{n}: {why}")))
}

/// [`withdraw_held`] for a look; whether it did. Not while a line is typed
/// into the task's pane, which may be the question's answer: the next look
/// finds out what became of it.
fn withdraw(home: &Home, meta: &TaskMeta, n: u32, gone: Gone) -> Result<bool> {
    let Some(lines) = LineLock::try_take(home, &meta.id)? else {
        return Ok(false);
    };
    let said = {
        let held = home.lock()?;
        withdraw_held(home, &held, &lines, meta, n, gone)?
    };
    drop(lines);
    note_withdrawn(home, meta, said.as_deref());
    Ok(said.is_some())
}

fn note_withdrawn(home: &Home, meta: &TaskMeta, said: Option<&str>) {
    if let Some(said) = said {
        crate::activity::note(home, meta, kitchn_core::ActivityKind::Question, said);
    }
}

/// `meta`'s open dialog question, once its record says the task ended.
fn left_open(home: &Home, meta: &TaskMeta) -> Option<(u32, Gone)> {
    let q = open_question(home, &meta.id, Filed::of(meta)?.q)?;
    Some((q.n, ended(meta, &q)?))
}

/// Withdraws the dialog questions still open on `tasks`, released ones no
/// look reads. A failure is reported and left to the next look.
pub fn released(home: &Home, tasks: &[TaskMeta]) {
    for meta in tasks {
        if let Some((n, gone)) = left_open(home, meta)
            && let Err(e) = withdraw(home, meta, n, gone)
        {
            not_withdrawn(meta, n, &e);
        }
    }
}

/// Withdraws the dialog question still open on `meta`, just marked done
/// under `lines`. The mark stands whatever happens here: a failure is
/// reported and left to the next look.
pub fn ended_under(home: &Home, lines: &LineLock, meta: &TaskMeta) {
    let Some((n, gone)) = left_open(home, meta) else {
        return;
    };
    let done = home
        .lock()
        .map_err(anyhow::Error::from)
        .and_then(|held| withdraw_held(home, &held, lines, meta, n, gone));
    match done {
        Ok(said) => note_withdrawn(home, meta, said.as_deref()),
        Err(e) => not_withdrawn(meta, n, &e),
    }
}

fn not_withdrawn(meta: &TaskMeta, n: u32, e: &anyhow::Error) {
    eprintln!("kitchn: {}'s Q{n} is not withdrawn yet: {e:#}", meta.id);
}

/// After the watcher's look at `meta`: withdraws its filed question once
/// that dialog is gone, files the question in its agent's dialog, once, and
/// tells its sous-chef until told. Failures are reported, never fatal to
/// the look.
pub fn follow(home: &Home, rex: &RexCli, meta: &TaskMeta, seen: &Observation, state: &TaskState) {
    let announce = |m: &TaskMeta, q: &Question, line: &str| announce_to_sous(home, rex, m, q, line);
    if let Err(e) = follow_in(home, rex, meta, Says::of(meta, seen, state), &announce) {
        eprintln!("kitchn: following {}'s question dialog: {e:#}", meta.id);
    }
}

fn follow_in(
    home: &Home,
    rex: &impl Rex,
    meta: &TaskMeta,
    says: Says,
    announce: &Announce<'_>,
) -> Result<()> {
    // Only a question still open costs a look at the pane here.
    if let Some(filed) = Filed::of(meta)
        && let Some(q) = open_question(home, &meta.id, filed.q)
    {
        match gone(rex, meta, (&filed, &q), says) {
            Ok(Some(gone)) => {
                if !withdraw(home, meta, q.n, gone)? {
                    return Ok(());
                }
            }
            unproven => {
                // Filed but not yet told: told again, read or not.
                if !filed.announced {
                    tell(home, meta, &q, filed.prompt, announce)?;
                }
                return unproven.map(drop);
            }
        }
    }
    let (Says::Asks(prompt), Some(block)) = (says, &meta.block) else {
        return Ok(());
    };
    let said = rex
        .program_status(block)?
        .as_ref()
        .and_then(|s| s.agent_record())
        .and_then(|r| r.msg.clone())
        .unwrap_or_default();
    if !said.is_empty() && Filed::standing(home, meta).is_some_and(|f| f.seen == said) {
        return Ok(());
    }
    let Some(screen) = rex.screen_tail(block, SCREEN_LINES)? else {
        return Ok(());
    };
    let Some(mut dialog) = parse(&screen) else {
        return Ok(());
    };
    if prompt == Prompt::Permission {
        dialog.prompt = Prompt::Permission;
    }
    file_and_tell(home, &meta.id, &dialog, &said, announce)
}

/// Files `dialog` (see [`file`]) and tells the sous-chef when it is new.
fn file_and_tell(
    home: &Home,
    id: &TaskId,
    dialog: &Dialog,
    said: &str,
    announce: &Announce<'_>,
) -> Result<()> {
    if let Some((meta, q)) = file(home, id, dialog, said)? {
        noted(home, &meta, &q);
        tell(home, &meta, &q, dialog.prompt, announce)?;
    }
    Ok(())
}

/// A filed question in the worker's feed.
fn noted(home: &Home, meta: &TaskMeta, q: &Question) {
    crate::activity::note(
        home,
        meta,
        kitchn_core::ActivityKind::Question,
        &format!("asked Q{} in its {} dialog: {}", q.n, meta.agent, q.text),
    );
}

/// Tells the sous-chef question `q`, then marks it told on the record.
fn tell(
    home: &Home,
    meta: &TaskMeta,
    q: &Question,
    prompt: Prompt,
    announce: &Announce<'_>,
) -> Result<()> {
    if !announce(meta, q, &sous_line(home, meta, q, prompt))? {
        return Ok(());
    }
    let held = home.lock()?;
    let now = home.load(&meta.id)?;
    if let Some(filed) = Filed::of(&now).filter(|f| f.q == q.n) {
        let mark = serde_json::to_value(Filed {
            announced: true,
            ..filed
        })?;
        home.update_held(&held, &meta.id, |m| {
            m.extra.insert(DIALOG.into(), mark);
        })?;
    }
    Ok(())
}

/// Files `dialog` as task `id`'s question unless its record says it was
/// filed ([`Filed::standing`]); `said` is the agent's status message it was
/// read under. Returns the task as recorded and the new question, not yet
/// announced.
///
/// # Errors
/// When the task's record or questions cannot be read or written.
pub fn file(
    home: &Home,
    id: &TaskId,
    dialog: &Dialog,
    said: &str,
) -> Result<Option<(TaskMeta, Question)>> {
    let held = home.lock()?;
    let mut meta = home.load(id)?;
    let key = dialog.key();
    if let Some(filed) = Filed::standing(home, &meta).filter(|f| f.key == key) {
        if filed.seen != said {
            let mark = serde_json::to_value(Filed {
                seen: said.to_owned(),
                ..filed
            })?;
            home.update_held(&held, id, |m| {
                m.extra.insert(DIALOG.into(), mark);
            })?;
        }
        return Ok(None);
    }
    let options = dialog.offered();
    let asking = Asking {
        options: &options,
        action: Some(AskAction::Decision),
        ..Asking::text(&dialog.question)
    };
    // The question and the mark that it waits to be told, in one hold.
    let q = kitchn_core::ask_held(home, &held, &mut meta, asking, &now_utc())?;
    let mark = serde_json::to_value(Filed {
        q: q.n,
        key,
        seen: said.to_owned(),
        prompt: dialog.prompt,
        announced: false,
    })?;
    let (meta, ()) = home.update_held(&held, id, |m| {
        m.extra.insert(DIALOG.into(), mark);
    })?;
    Ok(Some((meta, q)))
}

/// What the sous-chef reads of a dialog question.
fn sous_line(home: &Home, meta: &TaskMeta, q: &Question, prompt: Prompt) -> String {
    let base = crate::ask::sous_line(home, meta, q);
    match prompt {
        Prompt::Question => format!(
            "{base} | Asked in its {} dialog, which nobody else sees: the answer selects the option by its number in the pane, and text after the number is typed after it as your order",
            meta.agent
        ),
        Prompt::Permission => format!(
            "{base} | A permission prompt in its {} dialog: only {owner} answers it, with a one-time option. Ask them; relay their words with: kitchn answer {id} --q {n} --by owner --relayed \"<their words>\"",
            meta.agent,
            owner = crate::ask::owner(home),
            id = meta.id,
            n = q.n,
        ),
    }
}

/// The dialog question an answer to `meta` goes to, if any: the open
/// question its dialog was filed as, when `only` names it or names none;
/// with what that dialog asks for.
///
/// # Errors
/// When `only` names none and other questions are open too: one answer
/// cannot both choose in the dialog and be typed as text.
pub fn answering(home: &Home, meta: &TaskMeta, only: Option<u32>) -> Result<Option<(u32, Prompt)>> {
    let Some(filed) = Filed::of(meta) else {
        return Ok(None);
    };
    let open: Vec<u32> = kitchn_core::questions(home, &meta.id)
        .iter()
        .filter(|q| q.is_open())
        .map(|q| q.n)
        .collect();
    if !open.contains(&filed.q) {
        return Ok(None);
    }
    match only {
        Some(n) => Ok((n == filed.q).then_some((n, filed.prompt))),
        None if open.len() == 1 => Ok(Some((filed.q, filed.prompt))),
        None => bail!(
            "Q{q} is the question in {id}'s dialog and others are open: answer it alone with --q {q}",
            q = filed.q,
            id = meta.id
        ),
    }
}

/// How an answer is given to a dialog, as its screen is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Planned {
    /// These keys, into the dialog they were made for.
    Keys(Plan, Dialog),
    /// Not at all: the dialog is gone.
    Gone(Gone),
}

/// How `answer` is given to question `q`, filed from `meta`'s dialog:
/// read from its screen again, before anything is recorded or typed.
///
/// # Errors
/// When the screen cannot be read or does not say whether the dialog is
/// there, or the answer fits none of its options ([`Dialog::plan`]).
pub fn plan_answer(rex: &impl Rex, meta: &TaskMeta, q: u32, answer: &str) -> Result<Planned> {
    let id = &meta.id;
    let block = meta.block.as_ref().context("the task has no tab")?;
    let filed = Filed::of(meta).context("the task's record names no dialog")?;
    let screen = rex
        .screen_tail(block, SCREEN_LINES)?
        .with_context(|| format!("{id}'s tab is closed: nothing typed"))?;
    match filed.on(&screen) {
        Shown::Same(dialog) => Ok(Planned::Keys(dialog.plan(answer)?, dialog)),
        Shown::Other => Ok(Planned::Gone(Gone::Replaced)),
        Shown::Nothing => Ok(Planned::Gone(Gone::NotShown)),
        Shown::Unread => bail!(
            "kitchn cannot tell whether Q{q}'s dialog is still on {id}'s screen, or text is typed in it: nothing typed; look at it (kitchn peek {id})"
        ),
    }
}

/// [`plan_answer`] under the locks an answer is typed under. An answer that
/// finds the dialog gone withdraws the question.
///
/// # Errors
/// As [`plan_answer`]; when the question was closed meanwhile; and when the
/// dialog is gone, saying so and that nothing was typed.
pub fn keys_for(
    home: &Home,
    rex: &impl Rex,
    (lines, held): (&LineLock, &HouseLock),
    meta: &TaskMeta,
    q: u32,
    answer: &str,
) -> Result<(Plan, Dialog)> {
    let id = &meta.id;
    kitchn_core::not_answered(home, id, q)?;
    let gone = match plan_answer(rex, meta, q, answer)? {
        Planned::Keys(plan, dialog) => return Ok((plan, dialog)),
        Planned::Gone(gone) => gone,
    };
    let said = withdraw_held(home, held, lines, meta, q, gone)
        .with_context(|| format!("Q{q}'s prompt is gone from {id}'s screen: nothing typed"))?;
    note_withdrawn(home, meta, said.as_deref());
    let next = if gone == Gone::Replaced {
        "; the prompt there now comes as its own question"
    } else {
        ""
    };
    bail!(
        "Q{q}'s prompt is gone from {id}'s screen: nothing was typed, and the question is withdrawn{next}"
    )
}

/// Types `plan` into the pane: the option's number (Codex confirms it
/// with Enter), then for free text the text and Enter, pressed again while
/// `asked` still shows the text ([`written`]). Returns the order still to
/// type once the dialog has closed ([`closed`]).
///
/// # Errors
/// When Rex refuses a key, or cannot read the pane after free text;
/// [`NotSent`] when the dialog still holds the text after the last Enter,
/// or the pane closed first.
pub fn deliver(
    rex: &RexCli,
    agent: Agent,
    block: &BlockId,
    plan: &Plan,
    asked: &Dialog,
) -> Result<Option<String>> {
    let n = match plan {
        Plan::Select { n, .. } | Plan::Write { n, .. } => *n,
    };
    rex.send_text(block, &n.to_string())?;
    match agent {
        Agent::Codex => rex.press_enter(block)?,
        Agent::Claude => {}
    }
    match plan {
        Plan::Select { then, .. } => Ok(then.clone()),
        Plan::Write { text, .. } => {
            std::thread::sleep(SETTLE);
            rex.send_text(block, text)?;
            rex.press_enter(block).context(NotSent::Unseen)?;
            written(rex, block, asked, text)?;
            Ok(None)
        }
    }
}

/// Looks at `block` after `text` and its Enter were typed into `asked`'s
/// field, pressing Enter again while `asked` still shows the text, at most
/// [`ENTERS`] in all: Codex takes text typed in one burst as a paste, and
/// the Enter right after it as part of it. `asked` still shows when its
/// question and every option but the free-text one are unchanged; another
/// dialog gets no Enter. Taken once `asked` is gone, or no longer shows the
/// text.
///
/// # Errors
/// [`NotSent`] when `asked` still shows the text after the last Enter, the
/// pane closed first, or a key or a look failed: never typed again.
fn written(rex: &RexCli, block: &BlockId, asked: &Dialog, text: &str) -> Result<()> {
    let bare = |s: &str| s.split_whitespace().collect::<String>();
    let typed = bare(text);
    let mut enters = 1;
    loop {
        std::thread::sleep(SETTLE);
        let Some(screen) = rex
            .screen_tail(block, SCREEN_LINES)
            .context(NotSent::Unseen)?
        else {
            return Err(NotSent::Closed.into());
        };
        let still = parse(&screen).is_some_and(|d| same_but_field(asked, &d))
            && bare(&screen).contains(&typed);
        if !still {
            return Ok(());
        }
        if enters >= ENTERS {
            return Err(NotSent::Held { enters }.into());
        }
        rex.press_enter(block).context(NotSent::Unseen)?;
        enters = enters.saturating_add(1);
    }
}

/// Whether `now` is `asked` with only its free-text option changed: the
/// same question, and the same options in the same places but that one.
fn same_but_field(asked: &Dialog, now: &Dialog) -> bool {
    let fixed = |d: &Dialog| -> Vec<(u32, String)> {
        d.choices
            .iter()
            .filter(|c| {
                !asked
                    .choices
                    .iter()
                    .any(|a| a.n == c.n && a.kind == ChoiceKind::Free)
            })
            .map(|c| (c.n, c.label.clone()))
            .collect()
    };
    now.question == asked.question
        && now.choices.len() == asked.choices.len()
        && fixed(now) == fixed(asked)
}

/// What became of a dialog after its option was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closing {
    /// Gone: an order may follow it.
    Closed,
    /// Another dialog took its place.
    Replaced(Dialog),
    /// Still there, or the pane is gone, after [`CLOSE_LOOKS`] looks.
    Open,
}

/// Looks at the pane until `asked` has closed, at most [`CLOSE_LOOKS`]
/// times.
///
/// # Errors
/// When the screen cannot be read.
pub fn closed(rex: &impl Rex, block: &BlockId, asked: &Dialog) -> Result<Closing> {
    let key = asked.key();
    for _ in 0..CLOSE_LOOKS {
        std::thread::sleep(SETTLE);
        let Some(screen) = rex.screen_tail(block, SCREEN_LINES)? else {
            return Ok(Closing::Open);
        };
        match parse(&screen) {
            None => return Ok(Closing::Closed),
            Some(d) if d.key() == key => {}
            Some(d) => return Ok(Closing::Replaced(d)),
        }
    }
    Ok(Closing::Open)
}

/// Files the dialog that took an answered one's place as the worker's
/// next question, and tells the sous-chef; a failure to tell is reported,
/// and the watcher's next look tells it again. Returns the question's
/// number.
///
/// # Errors
/// As [`file`].
pub fn file_next(home: &Home, rex: &RexCli, id: &TaskId, next: &Dialog) -> Result<Option<u32>> {
    let Some((meta, q)) = file(home, id, next, "")? else {
        let meta = home.load(id)?;
        return Ok(Filed::of(&meta)
            .filter(|f| f.key == next.key())
            .map(|f| f.q));
    };
    noted(home, &meta, &q);
    let announce = |m: &TaskMeta, q: &Question, line: &str| announce_to_sous(home, rex, m, q, line);
    if let Err(e) = tell(home, &meta, &q, next.prompt, &announce) {
        eprintln!(
            "kitchn: Q{} is filed; its sous-chef is told at the watcher's next look ({e:#})",
            q.n
        );
    }
    Ok(Some(q.n))
}

#[cfg(test)]
mod tests;
