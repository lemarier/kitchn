//! A failed run never sits silently: each failure is an incident on the
//! task's record (`incident`), with its cause read from what the agent
//! printed ([`crate::cause`]).
//!
//! A start failure (the run ended within [`START_WINDOW_SECS`] of its
//! start, with no commit and no result) whose cause is the model, the login
//! or the quota is retried once, by `kitchn recover --auto`: a model error
//! with the agent's default model, a login or quota error with the other
//! agent. The sous-chef hears of it in one line. Any other failure, or the
//! retry failing too, becomes one question to the owner from the project's
//! sous-chef: recover, park or close. The incident remembers its retry and
//! its question, so neither repeats; a failure after the owner recovered it
//! is a new incident.
//!
//! A pane held at a prompt no question covers (a permission or trust
//! dialog, Codex's command center, a state Rex cannot read) for
//! [`HELD_PATIENCE_SECS`] is an incident too: one question to the owner,
//! park or close, which ends by itself once the pane moves on.
//!
//! The watcher's `kitchn status --record` drives it ([`follow`]): every
//! decision is taken under the house lock on the record as it is then, so
//! two looks at once take one action.

use std::fmt::{self, Write as _};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, AskAction, Asking, Home, HouseLock, Mark, Observation, Pick, Rex, RexCli, Role, TaskId,
    TaskMeta, TaskState,
};
use serde::{Deserialize, Serialize};

use crate::cause::{Cause, CauseKind};
use crate::lane::{PARKED, SUPERSEDED_BY};
use crate::pane_lock::LineLock;
use crate::screen::{Look, NotSent, Typed};
use crate::util::now_utc;

/// The record's field holding the task's latest incident.
pub const INCIDENT: &str = "incident";

/// The record's mark for a task started as the automatic retry of another
/// (an inspection's next round): its own failures are not retried.
pub const RETRY_OF: &str = "retry_of";

/// The record's mark for when its current run started, set on a restart;
/// else the run started when the task was created.
pub const RUN_STARTED_AT: &str = "run_started_at";

/// A run that ends this soon after its start failed on start.
pub const START_WINDOW_SECS: u64 = 90;

/// How long the automatic retry has to open its pane: past it, the owner
/// is asked.
pub const RETRY_GRACE_SECS: u64 = 600;

/// How long a pane stays held at a prompt before the owner is asked: one
/// answered in its tab meanwhile asks nothing.
pub const HELD_PATIENCE_SECS: u64 = 600;

/// The record's mark that keeps a worktree from dishwash and clean (the
/// one `kitchn protect` and new cooks set).
const PROTECTED_AT: &str = "protected_at";

/// Who answers for kitchn when it withdraws a question.
const KITCHN: &str = "kitchn";

/// The options of the owner's question, in order.
pub const RECOVER: &str = "recover";
/// See [`RECOVER`].
pub const PARK: &str = "park";
/// See [`RECOVER`].
pub const CLOSE: &str = "close";

/// One failure of a task and what kitchn did about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Incident {
    /// 1, 2, … within the task.
    pub n: u32,
    /// Why it failed.
    pub cause: Cause,
    /// When it was first seen (UTC).
    pub at: String,
    /// The run it failed in: its id in the run ledger; for a task the
    /// ledger does not know (one from before it), the task and when its
    /// failure was first seen ([`keyed_run`]).
    #[serde(default)]
    pub run: String,
    /// Whether it failed on start.
    #[serde(default)]
    pub start_failure: bool,
    /// What holds the task: a failure, or a prompt in its pane.
    #[serde(default, skip_serializing_if = "Stuck::is_failed")]
    pub on: Stuck,
    /// The one automatic retry, once taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retried: Option<Retried>,
    /// The owner's question, once asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<Asked>,
    /// The owner's answer, once taken: kept until it is carried out, so a
    /// second answer cannot replace it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided: Option<Decided>,
    /// How it ended; an ended incident is history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Closed>,
}

/// What holds a stuck task.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Stuck {
    /// Its run failed.
    #[default]
    Failed,
    /// Its pane is held at a prompt no question covers.
    Held {
        /// The blocked state's kind, as the state reader names it
        /// (`permission`, `trust`, `stalled`, `unknown`, …).
        prompt: String,
    },
}

impl Stuck {
    /// Whether it is a failure.
    #[must_use]
    pub const fn is_failed(&self) -> bool {
        match self {
            Self::Failed => true,
            Self::Held { .. } => false,
        }
    }

    /// What holds a task in `state` that nobody else waits on: a prompt
    /// other than a question to the sous-chef (`question`) or a plan
    /// before the owner (`owner`), both on someone's list already.
    #[must_use]
    pub fn held(state: &TaskState) -> Option<Self> {
        match state {
            TaskState::Blocked(kind) if kind != "question" && kind != "owner" => Some(Self::Held {
                prompt: kind.clone(),
            }),
            TaskState::Blocked(_)
            | TaskState::Working
            | TaskState::Done
            | TaskState::Failed
            | TaskState::Starting => None,
        }
    }
}

/// The words for a held pane's `prompt`.
fn held_at(prompt: &str) -> String {
    match prompt {
        "permission" => "a permission prompt".into(),
        "trust" => "a folder-trust dialog".into(),
        "stalled" => "Codex's command center, with no task running".into(),
        "unknown" => "a state Rex cannot read".into(),
        "interrupted" => "a turn a lost API connection cut, `continue` already resent".into(),
        other => format!("a {other} prompt"),
    }
}

/// The automatic retry of an incident.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Retried {
    /// When it was decided.
    pub at: String,
    /// How it runs again.
    pub how: Retry,
    /// The pane the run failed in: a retry that opened another one ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    /// When its pane opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched: Option<String>,
}

/// How a retry runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Retry {
    /// The same agent with its own default model: no `--model`.
    DefaultModel {
        /// The agent.
        agent: Agent,
    },
    /// The other agent.
    OtherAgent {
        /// The agent it runs with.
        agent: Agent,
    },
}

impl Retry {
    /// The agent the retry runs.
    #[must_use]
    pub const fn agent(self) -> Agent {
        match self {
            Self::DefaultModel { agent } | Self::OtherAgent { agent } => agent,
        }
    }
}

impl fmt::Display for Retry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DefaultModel { agent } => write!(f, "with {agent}'s default model (no --model)"),
            Self::OtherAgent { agent } => write!(f, "with {agent} instead"),
        }
    }
}

/// The owner's question about an incident.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    /// The project whose sous-chef asked.
    pub project: String,
    /// The question's number under that sous-chef.
    pub q: u32,
}

/// The owner's answer to an incident's question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Decided {
    /// The question answered.
    pub q: u32,
    /// What the owner chose.
    pub choice: Choice,
    /// When (UTC).
    pub at: String,
}

/// How an incident ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Closed {
    /// When.
    pub at: String,
    /// What ended it.
    pub by: Ending,
}

/// What ended an incident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ending {
    /// Run again on the owner's word (`kitchn recover`, or the answer).
    Recovered,
    /// It works again or finished: someone restarted it another way.
    Resumed,
    /// Parked.
    Parked,
    /// Closed by the owner: done, kept as it is.
    Closed,
    /// A later inspection round replaced it, or a failure of the held
    /// pane's run: that failure is an incident of its own.
    Superseded,
}

impl fmt::Display for Ending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Recovered => "recovered",
            Self::Resumed => "working again",
            Self::Parked => "parked",
            Self::Closed => "closed",
            Self::Superseded => "superseded",
        })
    }
}

/// `meta`'s latest incident, ended or not.
#[must_use]
pub fn latest(meta: &TaskMeta) -> Option<Incident> {
    meta.extra
        .get(INCIDENT)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// `meta`'s incident still open.
#[must_use]
pub fn open(meta: &TaskMeta) -> Option<Incident> {
    latest(meta).filter(|i| i.closed.is_none())
}

/// Whether the owner closed `meta`'s latest failure from its question.
#[must_use]
pub fn closed_by_owner(meta: &TaskMeta) -> bool {
    latest(meta)
        .and_then(|i| i.closed)
        .is_some_and(|c| c.by == Ending::Closed)
}

/// Saves `incident` on `meta`.
fn put(meta: &mut TaskMeta, incident: &Incident) {
    if let Ok(v) = serde_json::to_value(incident) {
        meta.extra.insert(INCIDENT.into(), v);
    }
}

/// The cause and the failure's place in time, read before deciding.
#[derive(Debug, Clone)]
pub struct Failure {
    /// Why.
    pub cause: Cause,
    /// Whether it failed on start.
    pub on_start: bool,
    /// Whether its runner already ran the other agent in the same run.
    pub fell_back: bool,
    /// The run and pane it was seen in.
    pub seen: Seen,
    /// When it was first seen (UTC), when known: one first seen long ago
    /// (a failure from before kitchn followed failures) is asked about,
    /// never retried.
    pub since: Option<String>,
    /// What holds the task.
    pub on: Stuck,
}

/// The run and pane a failure was seen in: acted on only while the task
/// still runs in them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The run ([`run_of`]).
    pub run: String,
    /// The pane.
    pub block: Option<kitchn_core::BlockId>,
}

impl Seen {
    /// The run and pane of `meta` as it is now.
    #[must_use]
    pub fn of(home: &Home, meta: &TaskMeta) -> Self {
        Self {
            run: run_of(home, meta),
            block: meta.block.clone(),
        }
    }
}

/// What the owner's question says and offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// Its text.
    pub text: String,
    /// Its options.
    pub options: Vec<String>,
}

/// What kitchn does about a failure, decided under the house lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Nothing more: asked already, or its retry runs.
    Nothing,
    /// Run it again once (`kitchn recover --auto`).
    Retry(Retry),
    /// The owner was asked, as this question number.
    Asked(u32),
}

/// The record's mark that a headless run's Codex failure was taken over
/// by Claude in the same run: that was the run's one retry.
const FALLBACK_FROM: &str = "fallback_from";

/// The retry a start failure of `kind` gets, if any: only cooks and
/// inspections, and only once per task run: never for a task that is
/// itself a retry, nor one whose runner already ran the other agent
/// (`fell_back`, or its record says so).
#[must_use]
pub fn retry_for(meta: &TaskMeta, kind: CauseKind, fell_back: bool) -> Option<Retry> {
    let restartable = match meta.role {
        Role::Cook | Role::Inspector => true,
        Role::Expediter | Role::Commis | Role::Gardener | Role::Drafter => false,
    };
    let spent =
        fell_back || meta.extra_str(RETRY_OF).is_some() || meta.extra_str(FALLBACK_FROM).is_some();
    if !restartable || !kind.retried() || spent {
        return None;
    }
    match kind {
        CauseKind::Model => Some(Retry::DefaultModel { agent: meta.agent }),
        CauseKind::Auth | CauseKind::Quota => Some(Retry::OtherAgent {
            agent: meta.agent.other(),
        }),
        CauseKind::Network | CauseKind::Unknown => None,
    }
}

/// How a run ended, as read after it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunEnd {
    /// When it started and ended, seconds since 1970.
    pub started: Option<u64>,
    /// When it ended.
    pub ended: u64,
    /// Its result.
    pub result: Mark,
    /// Its commits on the branch, when known.
    pub commits: Option<usize>,
    /// The agent's exit code, when it is known to have exited.
    pub exit: Option<i32>,
    /// Whether the agent finished a turn in this run.
    pub turned: bool,
}

/// Whether a run failed on start: its agent exited with a nonzero code
/// within [`START_WINDOW_SECS`] of its start, before finishing a turn,
/// with no result and no commit. Anything less sure is not a start
/// failure, and is asked about rather than retried.
#[must_use]
pub fn start_failure(run: &RunEnd) -> bool {
    run.started
        .is_some_and(|s| run.ended.saturating_sub(s) <= START_WINDOW_SECS)
        && run.exit.is_some_and(|code| code != 0)
        && !run.turned
        && run.result == Mark::Missing
        && run.commits == Some(0)
}

/// The step an incident takes next, before the question is written.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Nothing,
    Retry(Retry),
    Ask,
}

/// The incident `meta` holds after a failure, and the step it takes: a new
/// incident retries once or asks; an open one asks once its retry failed
/// (a new pane failed, or none opened within [`RETRY_GRACE_SECS`]); one
/// asked already takes none.
fn plan(meta: &TaskMeta, failure: &Failure, now: &str) -> (Incident, Step) {
    let block = meta.block.as_ref().map(|b| b.as_str().to_owned());
    match open(meta) {
        None => {
            let n = latest(meta).map_or(1, |i| i.n.saturating_add(1));
            let mut incident = Incident {
                n,
                cause: failure.cause.clone(),
                at: now.to_owned(),
                run: keyed_run(&meta.id, failure),
                start_failure: failure.on_start,
                on: failure.on.clone(),
                retried: None,
                asked: None,
                decided: None,
                closed: None,
            };
            // A failure that sat unseen past the retry's grace is the
            // owner's: a run started now would not be the one that failed.
            let late = failure
                .since
                .as_deref()
                .and_then(|since| elapsed(since, now))
                .is_some_and(|secs| secs > RETRY_GRACE_SECS);
            let retry = (failure.on_start && !late)
                .then(|| retry_for(meta, failure.cause.kind, failure.fell_back))
                .flatten();
            match retry {
                Some(how) => {
                    incident.retried = Some(Retried {
                        at: now.to_owned(),
                        how,
                        block,
                        launched: None,
                    });
                    (incident, Step::Retry(how))
                }
                None => (incident, Step::Ask),
            }
        }
        Some(incident) if incident.asked.is_some() => (incident, Step::Nothing),
        Some(mut incident) => {
            let ran = incident
                .retried
                .as_ref()
                .is_none_or(|r| retry_ran(r, block.as_ref(), now));
            if !ran {
                return (incident, Step::Nothing);
            }
            // Its retry failed too: the owner sees why it failed last.
            incident.cause = failure.cause.clone();
            (incident, Step::Ask)
        }
    }
}

/// Seconds from `from` to `to` (UTC times), if both read.
fn elapsed(from: &str, to: &str) -> Option<u64> {
    Some(crate::util::unix_from_utc(to)?.saturating_sub(crate::util::unix_from_utc(from)?))
}

/// What the owner is asked about `meta` and its incident.
#[must_use]
pub fn question(meta: &TaskMeta, incident: &Incident) -> Question {
    let retried = incident
        .retried
        .as_ref()
        .map(|r| format!(" (retried once {}, which failed too)", r.how))
        .unwrap_or_default();
    let recover = match (&incident.on, meta.role) {
        (Stuck::Failed, Role::Cook) => "recover restarts the cook, ",
        (Stuck::Failed, Role::Inspector) => "recover runs the inspection again, ",
        // Its agent still runs: kitchn never restarts a running agent.
        (Stuck::Held { .. }, _) => "answer it in its tab and this question ends by itself; ",
        (Stuck::Failed, Role::Expediter | Role::Commis | Role::Gardener | Role::Drafter) => "",
    };
    Question {
        text: format!(
            "{} is stuck: {}{retried}. {recover}park keeps it aside with its worktree and branch, close marks it done (nothing is deleted).",
            meta.id,
            plight(&incident.on, &incident.cause)
        ),
        options: options(meta.role, &incident.on)
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }
}

/// The answers a stuck question about a task of `role` offers: recover
/// only for a failed cook or inspection.
fn options(role: Role, on: &Stuck) -> Vec<&'static str> {
    match (on, role) {
        (Stuck::Failed, Role::Cook | Role::Inspector) => vec![RECOVER, PARK, CLOSE],
        (Stuck::Held { .. }, _)
        | (Stuck::Failed, Role::Expediter | Role::Commis | Role::Gardener | Role::Drafter) => {
            vec![PARK, CLOSE]
        }
    }
}

/// What a task is stuck on, in words: its failure's cause, or the prompt
/// its pane is held at.
fn plight(on: &Stuck, cause: &Cause) -> String {
    match on {
        Stuck::Failed => cause.to_string(),
        Stuck::Held { prompt } => format!("held at {} in its tab", held_at(prompt)),
    }
}

/// When `meta`'s current run started.
fn started_at(meta: &TaskMeta) -> String {
    meta.extra_str(RUN_STARTED_AT)
        .or_else(|| meta.created_at.clone())
        .unwrap_or_default()
}

/// The run `meta` is in: its latest run in the house's run ledger, else
/// (a task the ledger does not know) when it last started.
fn run_of(home: &Home, meta: &TaskMeta) -> String {
    kitchn_core::read_runs(home)
        .ok()
        .and_then(|ledger| ledger.latest_run(&meta.id).map(ToString::to_string))
        .unwrap_or_else(|| started_at(meta))
}

/// The run an incident of task `id` is keyed by: the failed run's id in
/// the ledger, else (a task from before the ledger) the task and when its
/// failure was first seen, so an old failure is asked about once.
fn keyed_run(id: &TaskId, failure: &Failure) -> String {
    if failure.seen.run.parse::<kitchn_core::RunId>().is_ok() {
        return failure.seen.run.clone();
    }
    let at = failure.since.as_deref().unwrap_or(&failure.seen.run);
    format!("{id}@{at}")
}

/// The structured id of `meta`'s `incident`, as its question carries it.
fn key_of(meta: &TaskMeta, incident: &Incident) -> kitchn_core::IncidentRef {
    kitchn_core::IncidentRef {
        task: meta.id.clone(),
        run: incident.run.clone(),
        n: incident.n,
    }
}

/// Whether `q` is a stuck question about `task`: kitchn recorded the
/// incident it asks about, never read from its words.
#[must_use]
pub fn is_stuck_question(q: &kitchn_core::Question, task: &str) -> bool {
    q.action == Some(AskAction::Restart)
        && q.incident.as_ref().is_some_and(|i| i.task.as_str() == task)
}

/// The project's sous-chef id for `meta`.
fn sous_of(home: &Home, meta: &TaskMeta) -> Result<(String, TaskId)> {
    let project = crate::workspace::project_of(home, &meta.root);
    let id = crate::sous::task_id(&project)?;
    Ok((project, id))
}

/// Asks the owner about `incident`, unless an open stuck question about
/// the task is there already (a look that stopped after asking): that one
/// is linked instead. Under the house lock.
fn ask_held(
    home: &Home,
    held: &HouseLock,
    meta: &TaskMeta,
    incident: &mut Incident,
    now: &str,
) -> Result<u32> {
    let (project, sous) = sous_of(home, meta)?;
    let key = key_of(meta, incident);
    let open = kitchn_core::questions_checked(home, &sous)?
        .into_iter()
        .find(|q| q.is_open() && q.incident.as_ref() == Some(&key));
    let q = if let Some(q) = open {
        q.n
    } else {
        let ask = question(meta, incident);
        let recommended = (ask.options.first().map(String::as_str) == Some(RECOVER)).then_some(1);
        kitchn_core::record_question_held(
            home,
            held,
            &sous,
            Asking {
                text: &ask.text,
                options: &ask.options,
                recommended,
                action: Some(AskAction::Restart),
                about: Some(meta.id.as_str()),
                incident: Some(&key),
                why: None,
                notes: &[],
            },
            now,
        )?
        .n
    };
    incident.asked = Some(Asked { project, q });
    Ok(q)
}

/// Whether the record keeps `meta` out of the incidents: settled by hand,
/// parked, paused for load or superseded.
fn left_alone(meta: &TaskMeta) -> bool {
    crate::lane::record_settles(meta)
        || meta.extra.contains_key(PARKED)
        || meta.extra.contains_key(kitchn_core::PAUSED)
        || meta.extra_str(SUPERSEDED_BY).is_some()
}

/// Decides what a failure of `id` does, under the held house lock, on the
/// record as it is now; writes the incident, and the owner's question when
/// it asks.
///
/// # Errors
/// When the record or the questions cannot be read or written.
fn settle_failure(
    home: &Home,
    held: &HouseLock,
    id: &TaskId,
    failure: &Failure,
    now: &str,
) -> Result<Act> {
    let meta = home.load(id)?;
    // Restarted since it was seen failing: that failure is not this run's.
    if left_alone(&meta) || Seen::of(home, &meta) != failure.seen {
        return Ok(Act::Nothing);
    }
    let (mut incident, step) = plan(&meta, failure, now);
    let act = match step {
        Step::Nothing => return Ok(Act::Nothing),
        Step::Retry(how) => Act::Retry(how),
        Step::Ask => Act::Asked(ask_held(home, held, &meta, &mut incident, now)?),
    };
    home.update_held(held, id, |m| put(m, &incident))?;
    // A held pane's run has not failed.
    if failure.on.is_failed() {
        file_on_run(home, &failure.seen.run, incident.n, &failure.cause, now);
    }
    Ok(act)
}

/// Notes in the house's run ledger that `run` failed, with its `cause`,
/// under incident `n`: each failure stays on its own run. Best effort, as
/// every ledger line; a run the ledger does not name (a task from before
/// it) has none.
fn file_on_run(home: &Home, run: &str, n: u32, cause: &Cause, now: &str) {
    let Ok(run) = run.parse::<kitchn_core::RunId>() else {
        return;
    };
    let entry = kitchn_core::RunEntry::Failed(kitchn_core::RunFailed {
        at: now.to_owned(),
        run,
        incident: n,
        kind: cause.kind.as_str().to_owned(),
        line: cause.line.clone(),
    });
    if let Err(e) = kitchn_core::record_run(home, &entry) {
        eprintln!("kitchn: the run ledger did not take a failure: {e:#}");
    }
}

/// Ends `id`'s open incident `by` this, withdrawing its open question with
/// `why` unless it is `answered` (the answer being applied). Under the
/// house lock. Returns the incident it ended.
///
/// # Errors
/// When the record or the questions cannot be written.
pub fn close_held(
    home: &Home,
    held: &HouseLock,
    id: &TaskId,
    by: Ending,
    answered: Option<u32>,
    now: &str,
) -> Result<Option<Incident>> {
    let meta = home.load(id)?;
    let Some(mut incident) = open(&meta) else {
        return Ok(None);
    };
    if let Some(asked) = &incident.asked
        && answered != Some(asked.q)
    {
        withdraw(home, held, asked, &format!("kitchn: {} ({by})", meta.id))?;
    }
    incident.closed = Some(Closed {
        at: now.to_owned(),
        by,
    });
    home.update_held(held, id, |m| put(m, &incident))?;
    Ok(Some(incident))
}

/// Answers the stuck question `asked` for kitchn, when still open: what it
/// asked about is settled another way.
fn withdraw(home: &Home, held: &HouseLock, asked: &Asked, why: &str) -> Result<()> {
    let sous = crate::sous::task_id(&asked.project)?;
    let open = kitchn_core::questions(home, &sous)
        .iter()
        .any(|q| q.n == asked.q && q.is_open());
    if !open {
        return Ok(());
    }
    let n = kitchn_core::claim_answer(
        home,
        held,
        &sous,
        Pick::One(asked.q),
        why,
        KITCHN,
        &now_utc(),
    )?;
    kitchn_core::answer_delivered(home, held, &sous, &n)?;
    Ok(())
}

/// The ending a task's state gives its open incident, if any: finished, or
/// at work again after the owner was asked (a retry at work is not yet a
/// success: its own failure must still reach the owner).
fn ending_of(incident: &Incident, state: &TaskState) -> Option<Ending> {
    if let Stuck::Held { .. } = incident.on {
        // A held pane's incident lasts while it is held, and only then.
        return match state {
            // Its run failed: the failure's own incident replaces it.
            TaskState::Failed => Some(Ending::Superseded),
            TaskState::Blocked(_) if Stuck::held(state).is_some() => None,
            TaskState::Done | TaskState::Working | TaskState::Starting | TaskState::Blocked(_) => {
                Some(Ending::Resumed)
            }
        };
    }
    match state {
        TaskState::Done => Some(Ending::Resumed),
        TaskState::Working | TaskState::Starting | TaskState::Blocked(_)
            if incident.asked.is_some() =>
        {
            Some(Ending::Resumed)
        }
        TaskState::Working | TaskState::Starting | TaskState::Blocked(_) | TaskState::Failed => {
            None
        }
    }
}

/// The round number of an inspection of `subject`.
fn round(id: &str, subject: &str) -> Option<u32> {
    id.strip_prefix(subject)?
        .strip_prefix("-inspect-")?
        .parse()
        .ok()
}

/// The later round of the same task that replaces failed inspection
/// `meta`, if one was started.
fn superseder(home: &Home, meta: &TaskMeta) -> Result<Option<TaskId>> {
    let Some(subject) = meta
        .subject
        .as_ref()
        .filter(|_| meta.role == Role::Inspector)
    else {
        return Ok(None);
    };
    let Some(mine) = round(meta.id.as_str(), subject.as_str()) else {
        return Ok(None);
    };
    // A later round is an inspection of the same subject, by its record:
    // an id alone could be any task's.
    Ok(home
        .task_ids()?
        .into_iter()
        .filter_map(|t| Some((round(t.as_str(), subject.as_str())?, t)))
        .filter(|(n, _)| *n > mine)
        .filter(|(_, t)| {
            home.load(t)
                .is_ok_and(|m| m.role == Role::Inspector && m.subject.as_ref() == Some(subject))
        })
        .max_by_key(|(n, _)| *n)
        .map(|(_, t)| t))
}

/// Settles failed inspection `id` once a later round replaced it, ending
/// its incident, under the held house lock. Returns the later round.
///
/// # Errors
/// When the records cannot be read or written.
fn supersede(home: &Home, held: &HouseLock, id: &TaskId) -> Result<Option<TaskId>> {
    let meta = home.load(id)?;
    if meta.extra_str(SUPERSEDED_BY).is_some() {
        return Ok(None);
    }
    let Some(later) = superseder(home, &meta)? else {
        return Ok(None);
    };
    close_held(home, held, id, Ending::Superseded, None, &now_utc())?;
    home.update_held(held, id, |m| {
        m.extra.insert(SUPERSEDED_BY.into(), later.as_str().into());
    })?;
    Ok(Some(later))
}

/// How long the watcher's look waits for the house lock before leaving a
/// failure to its next look (a dishwash may hold it for its whole pass).
const FOLLOW_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a failure of `meta` still waits on kitchn: no open incident, or
/// one whose retry ran or never opened. One asked about waits on the owner.
fn waits_on_kitchn(meta: &TaskMeta, now: &str) -> bool {
    let block = meta.block.as_ref().map(|b| b.as_str().to_owned());
    match open(meta) {
        None => true,
        Some(i) if i.asked.is_some() => false,
        Some(i) => i
            .retried
            .as_ref()
            .is_none_or(|r| retry_ran(r, block.as_ref(), now)),
    }
}

/// Whether retry `r` is over: it opened a pane other than `block` (the
/// one it failed in), or none opened within [`RETRY_GRACE_SECS`].
fn retry_ran(r: &Retried, block: Option<&String>, now: &str) -> bool {
    r.block.as_ref() != block || elapsed(&r.at, now).is_none_or(|secs| secs > RETRY_GRACE_SECS)
}

/// What a recorded look at `meta` in `seen.state` does: a failed inspection
/// a later round replaced is settled; any other failure goes through
/// [`settle_failure`] and its act is carried out; a task at work again or
/// finished ends its open incident. Never fails the look: problems are
/// reported on stderr.
pub fn follow(home: &Home, rex: &RexCli, meta: &TaskMeta, seen: &Observation, state: &TaskState) {
    if let Err(e) = follow_in(home, rex, meta, seen, state) {
        eprintln!("kitchn: following {}'s failure: {e:#}", meta.id);
    }
}

fn follow_in(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    seen: &Observation,
    state: &TaskState,
) -> Result<()> {
    if *state != TaskState::Failed {
        if open(meta).and_then(|i| ending_of(&i, state)).is_none() {
            // A turn cut by a lost connection: kitchn says `continue` once
            // itself; the owner is asked only if it stays cut.
            if *state == TaskState::Blocked(kitchn_core::INTERRUPTED.into())
                && resume_interrupted(home, rex, meta)?
            {
                return Ok(());
            }
            return match Stuck::held(state) {
                Some(on) => hold(home, meta, state, on, &now_utc()),
                None => Ok(()),
            };
        }
        let Some(held) = home.try_lock(FOLLOW_PATIENCE)? else {
            return Ok(());
        };
        let now = home.load(&meta.id)?;
        if let Some(by) = open(&now).and_then(|i| ending_of(&i, state)) {
            close_held(home, &held, &meta.id, by, None, &now_utc())?;
        }
        return Ok(());
    }
    if left_alone(meta) {
        return Ok(());
    }
    // A held pane whose run failed: its question gives way to the
    // failure's, which says why and offers recover.
    if open(meta).and_then(|i| ending_of(&i, state)).is_some() {
        let Some(held) = home.try_lock(FOLLOW_PATIENCE)? else {
            return Ok(());
        };
        let current = home.load(&meta.id)?;
        if let Some(by) = open(&current).and_then(|i| ending_of(&i, state)) {
            close_held(home, &held, &meta.id, by, None, &now_utc())?;
        }
        drop(held);
        let after = home.load(&meta.id)?;
        if open(&after).is_some() {
            return Ok(());
        }
        return follow_in(home, rex, &after, seen, state);
    }
    let now = now_utc();
    let later = superseder(home, meta)?;
    if later.is_none() && !waits_on_kitchn(meta, &now) {
        return Ok(());
    }
    // Read before the lock: the log, the pane and git take time.
    let failure = later.is_none().then(|| read_failure(home, rex, meta, seen));
    // Busy (a dishwash): the next look takes it up.
    let Some(held) = home.try_lock(FOLLOW_PATIENCE)? else {
        return Ok(());
    };
    let Some(failure) = failure else {
        if let Some(later) = supersede(home, &held, &meta.id)? {
            drop(held);
            crate::activity::note(
                home,
                meta,
                kitchn_core::ActivityKind::Event,
                &format!("settled: superseded by {later}"),
            );
        }
        return Ok(());
    };
    let act = settle_failure(home, &held, &meta.id, &failure, &now)?;
    drop(held);
    carry_out(home, meta, &failure.cause, &failure.on, &act);
    Ok(())
}

/// What a recorded look at `meta`, its pane held `on` a prompt in
/// `state`, does: once held past [`HELD_PATIENCE_SECS`] with no incident
/// open, one question to the owner, keyed by the run and when the hold was
/// first seen.
fn hold(home: &Home, meta: &TaskMeta, state: &TaskState, on: Stuck, now: &str) -> Result<()> {
    // A prompt filed as the worker's question waits on its sous-chef.
    if left_alone(meta) || open(meta).is_some() || crate::dialog::relayed(home, meta) {
        return Ok(());
    }
    let Some(since) = crate::status::settled_since(home, &meta.id, state) else {
        return Ok(());
    };
    if elapsed(&since, now).is_none_or(|secs| secs < HELD_PATIENCE_SECS) {
        return Ok(());
    }
    let failure = Failure {
        cause: Cause {
            kind: CauseKind::Unknown,
            line: None,
        },
        on_start: false,
        fell_back: false,
        seen: Seen::of(home, meta),
        since: Some(since),
        on,
    };
    let Some(held) = home.try_lock(FOLLOW_PATIENCE)? else {
        return Ok(());
    };
    let act = settle_failure(home, &held, &meta.id, &failure, now)?;
    drop(held);
    carry_out(home, meta, &failure.cause, &failure.on, &act);
    Ok(())
}

/// The record key: the run in which kitchn resent `continue` to a turn a
/// lost connection cut.
const CONTINUED_RUN: &str = "continued_run";

/// The line that asks an agent to go on after a lost connection.
const CONTINUE: &str = "continue";

/// Whether kitchn still owes `meta`'s `run` its one `continue`.
fn continue_due(meta: &TaskMeta, run: &str) -> bool {
    meta.extra_str(CONTINUED_RUN).as_deref() != Some(run)
}

/// Types `continue` into `meta`'s pane, once per run, under its line lock;
/// `true` when it was typed now. Stamped as an order, so the state reads
/// working while it lands, and noted in its feed.
fn resume_interrupted(home: &Home, rex: &RexCli, meta: &TaskMeta) -> Result<bool> {
    let run = run_of(home, meta);
    if !continue_due(meta, &run) {
        return Ok(false);
    }
    // Another kitchn gives it a line: the next look tries again.
    let Some(lines) = LineLock::try_take(home, &meta.id)? else {
        return Ok(false);
    };
    let Some(held) = home.try_lock(FOLLOW_PATIENCE)? else {
        return Ok(false);
    };
    let fresh = home.load(&meta.id)?;
    let Some(block) = fresh.block.clone() else {
        return Ok(false);
    };
    if !continue_due(&fresh, &run) || !rex.pane_exists(&block)? {
        return Ok(false);
    }
    // Not at its prompt: still due, and the next look tries again.
    match crate::screen::free(rex, &block, Duration::ZERO)? {
        Look::Free => {}
        Look::Busy(_) => return Ok(false),
    }
    // Saved before it is typed: a crash between the two never types it twice.
    let (fresh, ()) = home.update_held(&held, &meta.id, |m| {
        m.extra.insert(CONTINUED_RUN.into(), run.clone().into());
        m.extra.insert(
            kitchn_core::ORDER_AT.into(),
            kitchn_core::now_utc_precise().into(),
        );
    })?;
    drop(held);
    match crate::screen::type_line(home, rex, &block, CONTINUE) {
        Ok(Typed::Entered { .. }) => {}
        // Taken over meanwhile, nothing typed: due again.
        Ok(Typed::Busy(_)) => {
            home.update(&meta.id, |m| m.extra.remove(CONTINUED_RUN))?;
            return Ok(false);
        }
        // Typed, not seen sent: never typed again for this run, so the
        // owner is asked once its patience runs out, as after a continue
        // that did not help.
        Err(e) if e.downcast_ref::<NotSent>().is_some() => {
            crate::activity::note(
                home,
                &fresh,
                kitchn_core::ActivityKind::Guard,
                &format!("API connection lost mid-turn: kitchn typed continue; {e:#}"),
            );
            return Ok(false);
        }
        Err(e) => return Err(e),
    }
    drop(lines);
    crate::activity::note(
        home,
        &fresh,
        kitchn_core::ActivityKind::Event,
        "API connection lost mid-turn: kitchn typed continue",
    );
    Ok(true)
}

/// Reads why `meta` failed and whether on start.
fn read_failure(home: &Home, rex: &RexCli, meta: &TaskMeta, seen: &Observation) -> Failure {
    let cause = crate::cause::of_task(home, meta, rex);
    let started = crate::util::unix_from_utc(&started_at(meta));
    let dir = home.task_dir(&meta.id);
    // A headless run's end is its exit file; an interactive one ended
    // about now, since the watcher looks within seconds.
    let ended = kitchn_core::modified_secs(&dir.join("exit.code"))
        .or_else(|| crate::util::unix_from_utc(&now_utc()))
        .unwrap_or(u64::MAX);
    let commits = match meta.role {
        Role::Cook => crate::push::branch_work(meta).map(|w| w.commits.len()),
        Role::Inspector | Role::Expediter | Role::Commis | Role::Gardener | Role::Drafter => {
            Some(0)
        }
    };
    let exit = match &seen.cause {
        kitchn_core::Cause::AgentExited(code) => Some(*code),
        kitchn_core::Cause::ExitCode(code) => code.trim().parse().ok(),
        kitchn_core::Cause::NoPane
        | kitchn_core::Cause::Runner { .. }
        | kitchn_core::Cause::PaneGone
        | kitchn_core::Cause::ShellOnly
        | kitchn_core::Cause::TrustDialog
        | kitchn_core::Cause::CommandCenter
        | kitchn_core::Cause::RexStatus(_)
        | kitchn_core::Cause::ProcessUnknown(_)
        | kitchn_core::Cause::WorkingScreen
        | kitchn_core::Cause::ConnectionLost
        | kitchn_core::Cause::Paused => None,
    };
    // A turn the agent finished in this run (its stop hook), if any.
    let turned = crate::hook::last_turn(home, &meta.id).is_some_and(|t| {
        match (crate::util::unix_from_utc(&t.at), started) {
            (Some(at), Some(s)) => at >= s,
            (_, None) | (None, _) => true,
        }
    });
    let end = RunEnd {
        started,
        ended,
        result: seen.result,
        commits,
        exit,
        turned,
    };
    Failure {
        on_start: start_failure(&end),
        fell_back: dir.join("agent.used").is_file(),
        seen: Seen::of(home, meta),
        since: failed_since(home, meta),
        on: Stuck::Failed,
        cause,
    }
}

/// When `meta`'s failure was first known, from its own record, never from
/// the look reading it: the earliest of the watcher's first record of it
/// failed, its exit file, its result file and its run's end in the ledger,
/// leaving out any time before its run started. A failure the watcher
/// first records today, from a run that ended days ago, is old.
fn failed_since(home: &Home, meta: &TaskMeta) -> Option<String> {
    let started = crate::util::unix_from_utc(&started_at(meta)).unwrap_or(0);
    let recorded = crate::status::settled_since(home, &meta.id, &TaskState::Failed)
        .and_then(|at| crate::util::unix_from_utc(&at));
    let exited = kitchn_core::modified_secs(&home.task_dir(&meta.id).join("exit.code"));
    let result = kitchn_core::modified_secs(&kitchn_core::output_path(home, meta));
    let ended = kitchn_core::read_runs(home).ok().and_then(|ledger| {
        let run = ledger.latest_run(&meta.id)?.clone();
        ledger.entries.iter().rev().find_map(|e| match e {
            kitchn_core::RunEntry::Ended(end) if end.run == run => {
                crate::util::unix_from_utc(&end.at)
            }
            kitchn_core::RunEntry::Ended(_)
            | kitchn_core::RunEntry::Started(_)
            | kitchn_core::RunEntry::Failed(_) => None,
        })
    });
    [recorded, exited, result, ended]
        .into_iter()
        .flatten()
        .filter(|at| *at >= started)
        .min()
        .map(crate::util::utc_from_unix)
}

/// Carries out `act`: a retry starts in the background and the sous-chef
/// hears of it; a question is told to the sous-chef too.
fn carry_out(home: &Home, meta: &TaskMeta, cause: &Cause, on: &Stuck, act: &Act) {
    let line = match act {
        Act::Nothing => return,
        Act::Retry(how) => {
            crate::launch::spawn_detached(
                std::path::Path::new(&crate::launch::kitchn_exe()),
                &["recover", "--auto", meta.id.as_str()],
            );
            format!(
                "kitchn: {} failed on start ({cause}); retrying it once {how}",
                meta.id
            )
        }
        Act::Asked(q) => format!(
            "kitchn: {} is stuck ({}); asked the owner as Q{q} ({})",
            meta.id,
            plight(on, cause),
            options(meta.role, on).join(", ")
        ),
    };
    crate::activity::note(home, meta, kitchn_core::ActivityKind::Guard, &line);
    if let Err(e) = crate::sous::queue(
        &meta.root,
        &crate::outbox::Key::line(),
        &crate::outbox::Sender::Kitchn(crate::outbox::Source::Incident),
        &line,
    ) {
        eprintln!("kitchn: telling the sous-chef about {}: {e:#}", meta.id);
    }
}

/// The claim on a task an answer or a recover holds from its first step to
/// its last, so a second one waits its turn or is refused rather than
/// acting twice. The operating system releases it when the process ends.
struct TaskClaim {
    file: std::fs::File,
}

impl Drop for TaskClaim {
    fn drop(&mut self) {
        // Unlocked here, not only by closing: a child forked meanwhile by
        // another thread shares this open file, and flock keeps the lock
        // until every copy is closed.
        let _ = self.file.unlock();
    }
}

/// Claims `id` for a recover or an answer, refusing when another holds it.
fn claim_task(home: &Home, id: &TaskId) -> Result<TaskClaim> {
    let dir = home.task_dir(id);
    kitchn_core::private::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("recover.lock");
    let file = kitchn_core::private::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(TaskClaim { file }),
        Err(std::fs::TryLockError::WouldBlock) => bail!(
            "{id} is being recovered, parked or closed by another command: wait for it, then look again"
        ),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(anyhow::Error::from(e).context(format!("locking {}", path.display())))
        }
    }
}

/// Whether `run` is a recover kitchn started on its own, or the owner's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    /// The one automatic retry of a start failure.
    Auto,
    /// The owner (`kitchn recover`, or the answer "recover" to question
    /// `answered`).
    Owner {
        /// The question being answered, if any.
        answered: Option<u32>,
    },
}

/// `kitchn recover <task>`: runs a failed cook or inspection again. A cook
/// whose agent ended starts afresh with its brief when it failed on start
/// (or as the automatic retry), else its conversation is resumed; an
/// inspection runs as its next round.
///
/// # Errors
/// When the task cannot be restarted.
pub fn recover(id: &str, auto: bool) -> Result<()> {
    // Its tab is made ready, and a retry marked, after it is printed.
    crate::pipe::outlive_reader();
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let by = if auto {
        By::Auto
    } else {
        By::Owner { answered: None }
    };
    let id = TaskId::new(id)?;
    let _claim = claim_task(&home, &id)?;
    recover_in(&home, &rex, &id, by)
}

/// [`recover`] in `home`, for a caller that holds the task's claim.
///
/// # Errors
/// As [`recover`].
pub fn recover_in(home: &Home, rex: &RexCli, id: &TaskId, by: By) -> Result<()> {
    let meta = home.load(id)?;
    // Its tabs and `gh` use the project's account, as at its first start.
    crate::account::use_root(home, &meta.root)?;
    let incident = open(&meta);
    let how = match by {
        By::Auto => {
            let Some(r) = incident.as_ref().and_then(|i| i.retried.clone()) else {
                bail!("{id} has no retry waiting");
            };
            if r.launched.is_some() {
                println!("{id} was retried already");
                return Ok(());
            }
            Some(r.how)
        }
        By::Owner { .. } => None,
    };
    // Started again already for this answer (a recover cut short after
    // its launch): that run stands, none other starts.
    let started = match restarted_for(home, &meta, incident.as_ref(), by)? {
        Some(how) => {
            println!("{id} runs again already: {how}");
            Ok(())
        }
        None => restart(home, rex, &meta, how, incident.as_ref()),
    };
    match (by, started) {
        (By::Auto, Ok(())) => {
            mark_launched(home, id, None)?;
            Ok(())
        }
        // Its pane may run: the retry keeps its claim, and nobody is asked
        // to start a second one.
        (By::Auto, Err(e)) if crate::launch::may_be_running(&e).is_some() => {
            mark_launched(home, id, Some("unconfirmed"))?;
            Err(e)
        }
        (By::Auto, Err(e)) => {
            // The retry did not start: the owner is asked now.
            let why = format!("{e:#}");
            let held = home.lock()?;
            let meta = home.load(id)?;
            if let Some(mut i) = open(&meta)
                && i.asked.is_none()
            {
                if let Some(line) = i.cause.line.as_mut() {
                    let _ = write!(line, " (its retry did not start: {why})");
                }
                let q = ask_held(home, &held, &meta, &mut i, &now_utc())?;
                home.update_held(&held, id, |m| put(m, &i))?;
                drop(held);
                carry_out(home, &meta, &i.cause, &i.on, &Act::Asked(q));
            }
            Err(e)
        }
        (By::Owner { answered }, Ok(())) => {
            let held = home.lock()?;
            close_held(home, &held, id, Ending::Recovered, answered, &now_utc())?;
            Ok(())
        }
        (By::Owner { .. }, Err(e)) => Err(e),
    }
}

/// Marks the open incident's retry launched (`how`, when not plainly).
fn mark_launched(home: &Home, id: &TaskId, how: Option<&str>) -> Result<()> {
    let at = match how {
        Some(how) => format!("{} ({how})", now_utc()),
        None => now_utc(),
    };
    let held = home.lock()?;
    home.update_held(&held, id, |m| {
        if let Some(mut i) = open(m)
            && let Some(r) = i.retried.as_mut()
        {
            r.launched = Some(at);
            put(m, &i);
        }
    })?;
    Ok(())
}

/// How `meta` was started again for the owner's recover answer already,
/// if it was: an inspection's next round names it as the run it retries;
/// a cook opened a new pane (afresh or resumed) after the answer was taken.
fn restarted_for(
    home: &Home,
    meta: &TaskMeta,
    incident: Option<&Incident>,
    by: By,
) -> Result<Option<String>> {
    if let Some(round) = later_round(home, meta)? {
        return Ok(Some(format!("as {round}")));
    }
    let By::Owner { answered: Some(q) } = by else {
        return Ok(None);
    };
    let Some(decided) = incident
        .and_then(|i| i.decided.as_ref())
        .filter(|d| d.q == q && d.choice == Choice::Recover)
    else {
        return Ok(None);
    };
    let since = crate::util::unix_from_utc(&decided.at);
    let opened = [RUN_STARTED_AT, kitchn_core::RESUMED_AT]
        .into_iter()
        .filter_map(|k| meta.extra_str(k))
        .filter_map(|at| crate::util::unix_from_utc(&at))
        .any(|at| since.is_some_and(|s| at >= s));
    Ok(
        (meta.role == Role::Cook && opened && meta.block.is_some()).then(|| {
            format!(
                "in its pane {}",
                meta.block.as_ref().map_or("", |b| b.as_str())
            )
        }),
    )
}

/// The inspection round started as the next run of failed inspection
/// `meta`, if any: its record names `meta` as the run it retries.
fn later_round(home: &Home, meta: &TaskMeta) -> Result<Option<TaskId>> {
    if meta.role != Role::Inspector {
        return Ok(None);
    }
    let Some(subject) = meta.subject.as_ref() else {
        return Ok(None);
    };
    let Some(mine) = round(meta.id.as_str(), subject.as_str()) else {
        return Ok(None);
    };
    Ok(home
        .task_ids()?
        .into_iter()
        .filter(|t| round(t.as_str(), subject.as_str()).is_some_and(|n| n > mine))
        .find(|t| {
            home.load(t).is_ok_and(|m| {
                m.role == Role::Inspector
                    && m.extra_str(RETRY_OF).as_deref() == Some(meta.id.as_str())
            })
        }))
}

/// Starts `meta` again: `how` for the automatic retry, else as it was.
fn restart(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    how: Option<Retry>,
    incident: Option<&Incident>,
) -> Result<()> {
    match meta.role {
        Role::Cook => {
            let fresh = how.is_some() || incident.is_some_and(|i| i.start_failure);
            if fresh {
                let agent = how.map_or(meta.agent, Retry::agent);
                // A refused model is left out: the agent's own default runs.
                // Otherwise the cook's station chooses, as at its first start.
                let model = match how {
                    Some(Retry::DefaultModel { .. }) => None,
                    Some(Retry::OtherAgent { .. }) | None => {
                        crate::launch::project_config(home, &meta.root)?
                            .worker(kitchn_core::Post::Cook, Some(agent), None, agent)
                            .1
                    }
                };
                fresh_cook(home, rex, meta, agent, model)
            } else {
                {
                    let _lines = LineLock::take(home, &meta.id)?;
                    crate::tidy::settle_shell(home, rex, meta);
                    free_pane(rex, meta)?;
                }
                crate::tidy::reopen_with(home, rex, meta.id.as_str(), None, None).map(drop)
            }
        }
        Role::Inspector => {
            let subject = meta
                .subject
                .as_ref()
                .context("an inspection names what it inspects")?;
            crate::inspect::run(&crate::inspect::InspectArgs {
                subject: subject.as_str(),
                agent: Some(how.map_or(meta.agent, Retry::agent)),
                model: None,
                retry_of: Some(&meta.id),
                checks: crate::pipeline::checks_job(meta),
            })
        }
        Role::Expediter | Role::Commis | Role::Gardener | Role::Drafter => bail!(
            "kitchn recover restarts cooks and inspections; start this {} again by hand",
            meta.role
        ),
    }
}

/// Closes a cook's pane once its agent ended, or only a shell Rex restored
/// is left there, so it can start again; a pane whose agent runs, or whose
/// agent Rex cannot report, is left alone and refused.
fn free_pane(rex: &RexCli, meta: &TaskMeta) -> Result<()> {
    let Some(block) = &meta.block else {
        return Ok(());
    };
    if !rex.pane_exists(block)? {
        return Ok(());
    }
    match rex.agent_process(block) {
        kitchn_core::AgentProcess::Exited(_) => {}
        kitchn_core::AgentProcess::Shell => {
            return crate::tidy::close_shell(rex, &meta.id, block);
        }
        kitchn_core::AgentProcess::Running => bail!(
            "{}'s agent still runs in its tab: look at it there before restarting it",
            meta.id
        ),
        kitchn_core::AgentProcess::Unknown(why) => bail!(
            "Rex cannot say whether {}'s agent still runs ({why}): look at its tab before restarting it",
            meta.id
        ),
    }
    rex.close_block(block)?;
    Ok(())
}

/// Starts a cook's agent afresh in its worktree with its brief. Under the
/// house lock from the check to the record of its new pane: the record
/// must still show the pane that failed, and reads starting while the new
/// one opens; when Rex cannot confirm the open, it stays starting, its pane
/// perhaps running, and no other start is made.
fn fresh_cook(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    agent: Agent,
    model: Option<String>,
) -> Result<()> {
    let wt = meta
        .worktree
        .clone()
        .filter(|w| w.is_dir())
        .with_context(|| format!("{} has no worktree", meta.id))?;
    let brief_path = home.task_dir(&meta.id).join("brief.md");
    let brief = std::fs::read_to_string(&brief_path)
        .with_context(|| format!("reading {}", brief_path.display()))?;
    let name = crate::workspace::project_of_root(&meta.root);
    let title = meta
        .issue
        .map_or_else(|| format!("cook {}", meta.id), |n| format!("cook #{n}"));
    let id = &meta.id;
    crate::launch::check_account(home, meta)?;
    // No line is on its way into the pane this closes.
    let lines = LineLock::take(home, id)?;
    crate::tidy::settle_shell(home, rex, meta);
    let held = home.lock()?;
    let now = home.load(id)?;
    if now.block != meta.block {
        bail!("{id} was started again meanwhile: look at it before recovering it");
    }
    if now.block.is_none() && !now.launch_failed() {
        bail!(
            "{id}'s last start was not confirmed and its pane may run: look in Rex; if none opened, settle it with kitchn done {id}"
        );
    }
    free_pane(rex, &now)?;
    let started = now_utc();
    home.update_held(&held, id, |m| {
        m.window = None;
        m.block = None;
        m.agent = agent;
        crate::account::keep_in(m);
        m.extra
            .insert(RUN_STARTED_AT.into(), started.clone().into());
        m.extra.remove(kitchn_core::LAUNCH_FAILED);
        // At work again: no longer settled by its record.
        m.done = None;
        m.extra.remove("closed_at");
    })?;
    let opened = crate::launch::Interactive {
        title,
        cwd: &wt,
        worker: crate::launch::Worker::new(id, kitchn_core::RunRole::Cook, agent, model),
        args: Vec::new(),
        prompt: brief,
        place: crate::launch::repo_place(rex, &name)?,
    }
    .open(rex, home);
    let pane = match opened {
        Ok(pane) => pane,
        Err(e) if crate::launch::open_unconfirmed(&e) => {
            return Err(crate::launch::left_starting(&e, id));
        }
        Err(e) => {
            home.update_held(&held, id, |m| {
                m.extra.insert(
                    kitchn_core::LAUNCH_FAILED.into(),
                    serde_json::Value::Bool(true),
                );
            })?;
            return Err(e);
        }
    };
    let (meta, ()) = home.update_held(&held, id, |m| {
        m.window = Some(pane.window);
        m.block = Some(pane.block.clone());
    })?;
    drop(held);
    drop(lines);
    crate::activity::note(
        home,
        &meta,
        kitchn_core::ActivityKind::Event,
        &format!("started again with {agent}"),
    );
    println!("{}\t{}", meta.id, pane.block);
    crate::jobs_pane::open(home, rex, &meta);
    crate::trust::accept_for_task(home, rex, &meta);
    Ok(())
}

/// The owner's choice on a stuck question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Choice {
    /// Run it again.
    Recover,
    /// Keep it aside.
    Park,
    /// Mark it done.
    Close,
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Recover => RECOVER,
            Self::Park => PARK,
            Self::Close => CLOSE,
        })
    }
}

impl Choice {
    /// The choice `text` makes among `options`, the question's in order:
    /// one of them by its word, or by its number from 1.
    ///
    /// # Errors
    /// When `text` is none of the options.
    pub fn of(text: &str, options: &[String]) -> Result<Self> {
        let said = text.trim().trim_end_matches('.').to_lowercase();
        let word = match said.parse::<usize>() {
            Ok(k) => k
                .checked_sub(1)
                .and_then(|i| options.get(i))
                .map(|o| o.to_lowercase()),
            Err(_) => options
                .iter()
                .map(|o| o.to_lowercase())
                .find(|o| *o == said),
        };
        match word.as_deref() {
            Some(RECOVER) => Ok(Self::Recover),
            Some(PARK) => Ok(Self::Park),
            Some(CLOSE) => Ok(Self::Close),
            Some(_) | None => bail!(
                "answer one of {}, by its word or its number, not \"{}\"",
                options
                    .iter()
                    .zip(1..)
                    .map(|(o, k)| format!("{k}) {o}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                text.trim()
            ),
        }
    }

    /// The ending that carrying it out gives the incident.
    const fn ending(self) -> Ending {
        match self {
            Self::Recover => Ending::Recovered,
            Self::Park => Ending::Parked,
            Self::Close => Ending::Closed,
        }
    }
}

/// The stuck question an answer to the sous-chef `name` is for: question
/// `only` when it is one, or with no number the only open question when
/// that is one. Returns its number and the task its incident names.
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
    let task = q.incident.as_ref()?.task.clone();
    is_stuck_question(q, task.as_str()).then_some((q.n, task))
}

/// The numbers of the sous-chef `name`'s open stuck questions.
#[must_use]
pub fn open_stuck_questions(home: &Home, name: &str) -> Vec<u32> {
    let Ok(sous) = crate::sous::task_id(name) else {
        return Vec::new();
    };
    kitchn_core::questions(home, &sous)
        .iter()
        .filter(|q| {
            q.is_open()
                && q.incident
                    .as_ref()
                    .is_some_and(|i| is_stuck_question(q, i.task.as_str()))
        })
        .map(|q| q.n)
        .collect()
}

/// The incident question `n` of the sous-chef `name` asks about, checked
/// under the house lock: an open stuck question whose task belongs to that
/// sous-chef's project and whose incident is the one recorded as asked
/// with this question. Returns the question and the task's record.
fn checked(
    home: &Home,
    name: &str,
    sous: &TaskId,
    n: u32,
) -> Result<(kitchn_core::Question, TaskMeta, Incident)> {
    let q = kitchn_core::questions_checked(home, sous)?
        .into_iter()
        .find(|q| q.n == n)
        .with_context(|| format!("{name}'s sous-chef has no question {n}"))?;
    let key = q
        .incident
        .clone()
        .filter(|k| is_stuck_question(&q, k.task.as_str()))
        .with_context(|| format!("Q{n} is not about a stuck task"))?;
    if !q.is_open() {
        bail!("Q{n} was answered already");
    }
    let meta = home.load(&key.task)?;
    let project = crate::workspace::project_of(home, &meta.root);
    if project != name {
        bail!(
            "Q{n} names {}, which is {project}'s, not {name}'s: nothing applied",
            key.task
        );
    }
    let asked = Some(Asked {
        project: name.to_owned(),
        q: n,
    });
    let incident = latest(&meta)
        .filter(|i| key_of(&meta, i) == key && i.asked == asked)
        .with_context(|| {
            format!(
                "Q{n} no longer matches {}'s failure: nothing applied",
                key.task
            )
        })?;
    Ok((q, meta, incident))
}

/// Acts on the owner's answer `text` to stuck question `n` of the
/// sous-chef `name`, on the task and incident the question records. The
/// task's claim is held from the check to the answer's delivery, so a
/// second answer meanwhile is refused; the choice is kept on the incident
/// before it is carried out, so an answer cut short is finished by the same
/// answer again and never replaced by another. Returns the task.
///
/// # Errors
/// When the answer is none of the options, the question no longer matches
/// its task, another answer holds the task, or its action fails.
pub fn answer(
    home: &Home,
    rex: &RexCli,
    name: &str,
    n: u32,
    text: &str,
    by: &str,
) -> Result<TaskId> {
    let sous = crate::sous::task_id(name)?;
    let task = {
        let (q, meta, _) = checked(home, name, &sous, n)?;
        Choice::of(text, &q.options)?;
        meta.id
    };
    let _claim = claim_task(home, &task)?;
    let (choice, ended) = {
        let held = home.lock()?;
        let (q, meta, mut incident) = checked(home, name, &sous, n)?;
        let choice = Choice::of(text, &q.options)?;
        if let Some(d) = &incident.decided
            && d.choice != choice
        {
            bail!(
                "Q{n} is being applied as \"{}\": answer \"{}\" to finish it",
                d.choice,
                d.choice
            );
        }
        kitchn_core::claim_answer(home, &held, &sous, Pick::One(n), text, by, &now_utc())?;
        // The same answer again keeps the first one's time: what it started
        // since then is its own.
        if incident.decided.is_none() {
            incident.decided = Some(Decided {
                q: n,
                choice,
                at: now_utc(),
            });
        }
        let ended = incident.closed.as_ref().map(|c| c.by);
        home.update_held(&held, &meta.id, |m| put(m, &incident))?;
        (choice, ended)
    };
    let why = format!("owner, from Q{n}");
    // Ended already as chosen (an answer cut short after its action): only
    // its delivery is left.
    if ended != Some(choice.ending())
        && !(choice == Choice::Recover && ended == Some(Ending::Superseded))
    {
        match choice {
            Choice::Recover => recover_in(home, rex, &task, By::Owner { answered: Some(n) }),
            Choice::Park => park_in(home, &task, &why, Some(n)).map(drop),
            Choice::Close => close_in(home, &task, &why, n),
        }
        .with_context(|| format!("Q{n} is not applied yet: answer \"{choice}\" again to finish"))?;
    }
    let held = home.lock()?;
    kitchn_core::answer_delivered(home, &held, &sous, &[n])?;
    println!("answered the sous-chef Q{n}: {task} {}", choice.ending());
    Ok(task)
}

/// Closes `task` on the owner's answer to question `n`: marked done (its
/// worktree and branch stay), its incident ended as closed. Under the task's
/// line lock, as [`crate::done::mark`]: a failure of its run is typed before
/// the mark, or never.
fn close_in(home: &Home, task: &TaskId, why: &str, n: u32) -> Result<()> {
    let _lines = LineLock::take(home, task)?;
    let held = home.lock()?;
    home.update_held(&held, task, |m| {
        if m.done.is_none() {
            m.done = Some(kitchn_core::MarkedDone {
                at: kitchn_core::now_utc_millis(),
                why: format!("closed while stuck ({why})"),
            });
        }
    })?;
    close_held(home, &held, task, Ending::Closed, Some(n), &now_utc())?;
    Ok(())
}

/// The park mark: when and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parked {
    /// When (UTC).
    pub at: String,
    /// Why, in the parker's words.
    pub why: String,
}

/// Parks `task`: it leaves the open lanes for the parked one, keeps its
/// worktree and branch (protected from dishwash and clean), and its open
/// incident ends, its question withdrawn unless it is `answered`. Returns
/// false when it was parked already.
///
/// # Errors
/// When the reason is empty or the record cannot be written.
pub fn park_in(home: &Home, task: &TaskId, why: &str, answered: Option<u32>) -> Result<bool> {
    let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
    if why.is_empty() {
        bail!("kitchn park needs a reason: kitchn park {task} \"<why>\"");
    }
    let held = home.lock()?;
    let now = now_utc();
    let (meta, fresh) = home.update_held(&held, task, |m| {
        if m.extra.contains_key(PARKED) {
            return false;
        }
        let mark = Parked {
            at: now.clone(),
            why: why.clone(),
        };
        if let Ok(v) = serde_json::to_value(&mark) {
            m.extra.insert(PARKED.into(), v);
        }
        if m.extra_str(PROTECTED_AT).is_none() {
            m.extra.insert(PROTECTED_AT.into(), now.clone().into());
        }
        true
    })?;
    if fresh {
        close_held(home, &held, task, Ending::Parked, answered, &now)?;
        drop(held);
        crate::activity::note(
            home,
            &meta,
            kitchn_core::ActivityKind::Event,
            &format!("parked: {why}"),
        );
    }
    Ok(fresh)
}

/// Unparks `task`: back in its lane. Returns false when it was not parked.
///
/// # Errors
/// When the record cannot be written.
pub fn unpark_in(home: &Home, task: &TaskId) -> Result<bool> {
    let (meta, was) = home.update(task, |m| m.extra.remove(PARKED).is_some())?;
    if was {
        crate::activity::note(home, &meta, kitchn_core::ActivityKind::Event, "unparked");
    }
    Ok(was)
}

/// `kitchn park <task> "<why>"`.
///
/// # Errors
/// As [`park_in`].
pub fn park(task: &str, why: &str) -> Result<()> {
    let home = Home::from_env()?;
    let id = TaskId::new(task)?;
    if park_in(&home, &id, why, None)? {
        println!("parked {id}: its worktree and branch stay; kitchn unpark {id} brings it back");
    } else {
        println!("{id} was parked already");
    }
    Ok(())
}

/// `kitchn unpark <task>`.
///
/// # Errors
/// As [`unpark_in`].
pub fn unpark(task: &str) -> Result<()> {
    let home = Home::from_env()?;
    let id = TaskId::new(task)?;
    if unpark_in(&home, &id)? {
        println!("unparked {id}");
    } else {
        println!("{id} was not parked");
    }
    Ok(())
}

/// The cause of `meta`'s latest incident, for the board and status, while
/// it is open.
#[must_use]
pub fn shown_cause(meta: &TaskMeta) -> Option<String> {
    open(meta).map(|i| plight(&i.on, &i.cause))
}

#[cfg(test)]
mod tests;
