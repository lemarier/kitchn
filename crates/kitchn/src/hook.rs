//! `kitchn hook <phase>`: the agent's hooks in kitchn's tabs (Claude Code
//! and Codex). pre and post log every command the agent launches and when it
//! ends, in `tasks/<id>/runs.jsonl`, so kitchn knows what a task is running
//! without guessing from process names: a run with a start and no end is
//! running. A command one of the agent's own subagents runs carries the
//! subagent's id, and subagent-start and subagent-stop log each subagent's
//! life, so kitchn knows how many helpers a task has at work. stop saves the
//! end of each turn and its last message in `tasks/<id>/turn.json`, so
//! kitchn knows a worker is idle and what it said last without reading its
//! screen. A cook's recorded turn end also starts `kitchn ready`
//! ([`crate::ready::start`]), which tells its sous-chef when the branch
//! is ready to land.
//!
//! stop is also the ask guard: when a turn ends by asking something in the
//! terminal and no `kitchn ask` put a question on the board during it, the
//! hook sends the agent back once
//! with the line its role needs (see [`Asker::ask_rule`]), unless the
//! settings' `askGuard` is off. Claude Code and Codex both take a Stop hook's
//! `{"decision":"block","reason":…}` and pass `stop_hook_active` on the
//! stop that follows, which is let through. A subagent's end (subagent-stop)
//! is not guarded: its last message goes back to the agent that spawned it,
//! as that agent's tool result, and never reaches the owner.
//!
//! pre is the ask guard too, for a question asked in the agent's own
//! dialog (Claude Code's `AskUserQuestion`): that dialog opens in the middle
//! of a turn and waits there, so no stop ever comes for the guard above to
//! read, and nobody sees the dialog. A covered worker's call is denied with
//! the `kitchn ask` line instead ([`dialog_guard`]); the owner's and the
//! sous-chefs' own sessions keep their dialogs.
//!
//! start with source `compact` hands a sous-chef whose conversation kitchn
//! compacted what kitchn's records say it has to know ([`crate::compact`]):
//! Claude Code and Codex both add what this hook prints to the context.
//!
//! A hook must never get in the agent's way: it reads its input, appends one
//! line, prints nothing but the ask guard's answer and that record, and
//! always succeeds.

use std::fs;
use std::io::Read as _;

use kitchn_core::{Home, Role, TaskId};
use serde::{Deserialize, Serialize};

/// The hook an agent runs `kitchn hook` for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Phase {
    /// The session starts (Claude Code).
    Start,
    /// A tool call starts.
    Pre,
    /// A tool call ended.
    Post,
    /// A turn ends.
    Stop,
    /// A turn starts.
    Prompt,
    /// One of the agent's subagents starts.
    SubagentStart,
    /// One of the agent's subagents ends.
    SubagentStop,
}

/// What Claude Code and Codex pass a hook (the parts kitchn reads).
#[derive(Debug, Default, Deserialize)]
struct HookInput {
    #[serde(default)]
    tool_use_id: String,
    /// The tool a pre or post hook is about.
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: ToolInput,
    /// Stop: the turn's last message, when the agent passes it.
    #[serde(default)]
    last_assistant_message: Option<String>,
    /// Stop: Claude Code's transcript, to read the last message from.
    #[serde(default)]
    transcript_path: Option<String>,
    /// Stop: the agent already continues because a stop hook sent it back.
    #[serde(default)]
    stop_hook_active: bool,
    /// The turn the hook runs in (Codex; Claude Code passes none).
    #[serde(default)]
    turn_id: Option<String>,
    /// The subagent the hook runs in or for; none in the main agent.
    #[serde(default)]
    agent_id: Option<String>,
    /// The subagent's kind (`general-purpose`, `Explore`, Codex's `default`).
    #[serde(default)]
    agent_type: Option<String>,
    /// subagent-stop: the subagent's own transcript.
    #[serde(default)]
    agent_transcript_path: Option<String>,
    /// start: why the session starts (`startup`, `resume`, `clear`,
    /// `compact`).
    #[serde(default)]
    source: Option<String>,
}

impl HookInput {
    /// The subagent's id, when the hook runs in or for one.
    fn subagent(&self) -> Option<String> {
        self.agent_id
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(|a| a.chars().take(MAX_ID).collect())
    }
}

/// The `source` of a session start that follows a compaction.
const COMPACTED: &str = "compact";

/// The longest id kept from an agent's input.
const MAX_ID: usize = 80;

/// The longest transcript path kept.
const MAX_PATH: usize = 500;

/// The end of an agent's latest turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    /// When it ended.
    pub at: String,
    /// Its last message, at most its last 4000 characters (where a
    /// question is); empty when unknown.
    #[serde(default)]
    pub message: String,
}

impl Turn {
    /// A turn ending now, to the millisecond (tidy orders it against a
    /// done mark, the ask guard against the questions asked in it), with
    /// `message` without secrets, cut to its last [`Self::KEPT`] characters:
    /// the text the ask guard reads is the one `turn.json` keeps and tidy
    /// reads later.
    #[must_use]
    pub fn ended(message: &str) -> Self {
        let message = kitchn_core::redact(message);
        let skip = message.chars().count().saturating_sub(Self::KEPT);
        Self {
            at: kitchn_core::now_utc_millis(),
            message: message.chars().skip(skip).collect(),
        }
    }

    /// How many characters of a turn's last message are kept.
    const KEPT: usize = 4000;

    /// Whether the message ends by asking something: one of its last three
    /// prose lines ends with `?`, or its last one asks with a phrase such as
    /// "should I" or "want me to". Code (fenced blocks and inline spans) and
    /// quoted lines (`>`) are not prose: a `?` there asks nothing.
    #[must_use]
    pub fn asks(&self) -> bool {
        let prose = prose_lines(&self.message);
        prose
            .iter()
            .rev()
            .take(3)
            .any(|l| l.trim_end_matches(['*', '_']).ends_with('?'))
            || prose.last().is_some_and(|l| opens_a_question(l))
    }
}

/// Phrases that ask someone something when they open a sentence.
const ASKING_PHRASES: [&str; 5] = [
    "shall i",
    "should i",
    "want me to",
    "do you want",
    "which would you",
];

/// A message's prose lines, trimmed, without fenced or indented code blocks,
/// quoted lines or inline code spans; empty lines dropped.
fn prose_lines(message: &str) -> Vec<String> {
    let mut fenced = false;
    message
        .lines()
        .filter(|raw| {
            let l = raw.trim();
            if l.starts_with("```") || l.starts_with("~~~") {
                fenced = !fenced;
                return false;
            }
            let indented_code = raw.starts_with("    ") || raw.starts_with('\t');
            !fenced && !indented_code && !l.starts_with('>')
        })
        .map(str::trim)
        .map(|l| {
            l.split('`')
                .step_by(2)
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .filter(|l| !l.is_empty())
        .collect()
}

/// Whether `line` has a sentence (or a clause after a comma) that opens with
/// one of [`ASKING_PHRASES`].
fn opens_a_question(line: &str) -> bool {
    let lower = line.to_lowercase();
    ASKING_PHRASES.iter().any(|phrase| {
        lower.match_indices(phrase).any(|(at, _)| {
            let before = lower.get(..at).unwrap_or_default().trim_end();
            let after = lower.get(at + phrase.len()..).unwrap_or_default();
            let opens = before.is_empty()
                || before.ends_with(['.', '!', '?', ':', ';', ',', '(', '-', '—']);
            let whole = !after.starts_with(|c: char| c.is_alphanumeric());
            opens && whole
        })
    })
}

/// Who ends a turn, for the ask guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asker {
    /// A project's sous-chef: its questions go to the owner on the board.
    SousChef,
    /// A worker kitchn tracks as a task.
    Worker(Role),
}

/// What the ask guard tells a sous-chef that asked in its terminal.
pub const SOUS_ASK_RULE: &str = "Put that question on the board with kitchn ask (options, a recommendation, --action), then end with what is on the board.";

/// What the ask guard tells any other covered tab that asked in its terminal.
pub const WORKER_ASK_RULE: &str = "Ask the sous-chef with kitchn ask instead of asking here, then carry on or wait for the answer.";

impl Asker {
    /// The ask guard's line for this tab; `None` when the guard does not
    /// cover it. The cook, the gardener and the issue drafter are: they ask
    /// with `kitchn ask`, and their outward steps wait on its answer. Not
    /// covered:
    /// - the expediter, commis and inspector run one-shot (`kitchn headless`)
    ///   without kitchn's hooks, and nobody can answer them during the run:
    ///   their briefs say to put open decisions in their output instead.
    #[must_use]
    pub const fn ask_rule(self) -> Option<&'static str> {
        match self {
            Self::SousChef => Some(SOUS_ASK_RULE),
            Self::Worker(Role::Cook | Role::Gardener | Role::Drafter) => Some(WORKER_ASK_RULE),
            Self::Worker(Role::Expediter | Role::Commis | Role::Inspector) => None,
        }
    }

    /// The tab running as task `task`, from its record: a worker's task
    /// record, else a sous-chef's. A tab with neither is not covered.
    fn of(home: &Home, task: &TaskId) -> Option<Self> {
        if let Ok(meta) = home.load(task) {
            return Some(Self::Worker(meta.role));
        }
        crate::sous::of_task(home, task.as_str()).map(|_| Self::SousChef)
    }
}

/// The tool through which Claude Code asks its user a question in a dialog.
pub const DIALOG_TOOL: &str = "AskUserQuestion";

/// What the ask guard tells a worker whose question went to its agent's own
/// dialog.
pub const DIALOG_RULE: &str = "Nobody sees this dialog. Ask with kitchn ask \"<question>\" --option \"<choice>\" --option \"<choice>\" (see your brief), then wait for the answer.";

/// Why a pre-tool call to `tool` is denied, or `None` to let it run: a
/// question dialog from a worker the ask guard covers, while the guard is
/// on. A sous-chef keeps its dialog: the owner may be in its tab.
fn dialog_guard(tool: &str, asker: Asker, enabled: bool) -> Option<&'static str> {
    if !enabled || tool != DIALOG_TOOL {
        return None;
    }
    match asker {
        Asker::Worker(_) => asker.ask_rule().map(|_| DIALOG_RULE),
        Asker::SousChef => None,
    }
}

/// Whether `at` is strictly after `than`. Both to the millisecond (or
/// finer): compared at that precision. Either to the second only (a
/// question's time, records from before kitchn kept milliseconds): compared
/// in whole seconds. Unreadable: compared as text.
pub(crate) fn later_than(at: &str, than: &str) -> bool {
    const NANOS: u128 = 1_000_000_000;
    match (
        kitchn_core::unix_nanos_from_utc(at),
        kitchn_core::unix_nanos_from_utc(than),
    ) {
        (Some(a), Some(t)) if at.contains('.') && than.contains('.') => a > t,
        (Some(a), Some(t)) => a / NANOS > t / NANOS,
        _ => at > than,
    }
}

/// Whether `kitchn ask` recorded a question for this task during the turn
/// now ending: after the previous turn ended (`previous`; none: any
/// question). The record is the evidence that an ask ran and succeeded; a
/// command line that only names `kitchn ask`, or an ask that was skipped,
/// failed or refused, records nothing.
fn asked_this_turn(questions: &[kitchn_core::Question], previous: Option<&Turn>) -> bool {
    questions
        .iter()
        .any(|q| previous.is_none_or(|p| later_than(&q.asked_at, &p.at)))
}

/// Why a stop is sent back, or `None` to let it stop. A turn is sent back
/// when the guard is on and covers `asker`, the turn ends by asking, no
/// question went on the board during it (`on_board`, from
/// [`asked_this_turn`]),
/// and the agent is not already continuing because of this hook
/// (`continuing`), so a turn is sent back at most once.
fn ask_guard(
    turn: &Turn,
    continuing: bool,
    on_board: bool,
    asker: Asker,
    enabled: bool,
) -> Option<&'static str> {
    if !enabled || continuing || on_board || !turn.asks() {
        return None;
    }
    asker.ask_rule()
}

/// The text of the last assistant message in a Claude Code transcript (JSON
/// lines), read from its end.
fn last_message_in(transcript: &str) -> Option<String> {
    transcript.lines().rev().find_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        if v.get("type")?.as_str()? != "assistant" {
            return None;
        }
        let text: Vec<&str> = v
            .pointer("/message/content")?
            .as_array()?
            .iter()
            .filter(|c| c.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|c| c.get("text")?.as_str())
            .collect();
        (!text.is_empty()).then(|| text.join("\n"))
    })
}

/// The last 256 KiB of a file, where a transcript's last turn is.
pub(crate) fn tail_of(path: &str) -> String {
    use std::io::{Seek as _, SeekFrom};
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(256 * 1024)));
    let mut bytes = Vec::new();
    let _ = f.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// When a task's agent last started or finished a command. What acts on
/// its silence uses [`crate::silence::last_run_at`] instead.
#[must_use]
pub fn last_run_at(home: &Home, id: &TaskId) -> Option<String> {
    let path = home.task_dir(id).join("runs.jsonl");
    tail_of(&path.to_string_lossy())
        .lines()
        .rev()
        .find_map(|l| {
            let event = serde_json::from_str::<RunEvent>(l).ok()?;
            event.ran_at().map(str::to_owned)
        })
}

/// When a task's agent itself last went on: it started or finished a
/// command, or started a subagent. What a subagent does, its end included,
/// can come after the agent's turn and says nothing of the agent.
#[must_use]
pub fn last_own_run_at(home: &Home, id: &TaskId) -> Option<String> {
    let path = home.task_dir(id).join("runs.jsonl");
    tail_of(&path.to_string_lossy())
        .lines()
        .rev()
        .find_map(|l| match serde_json::from_str::<RunEvent>(l).ok()? {
            RunEvent::Start {
                at, subagent: None, ..
            }
            | RunEvent::End {
                at, subagent: None, ..
            }
            | RunEvent::SubagentStart { at, .. } => Some(at),
            RunEvent::Start {
                subagent: Some(_), ..
            }
            | RunEvent::End {
                subagent: Some(_), ..
            }
            | RunEvent::SubagentStop { .. }
            | RunEvent::Session { .. } => None,
        })
}

/// The file holding when the agent's latest turn started (its prompt hook).
const PROMPT_AT: &str = "prompt.at";

/// The file holding the conversation the task's agent runs, as its latest
/// prompt hook gave it.
const SESSION_ID: &str = "session.id";

/// The conversation a hook's payload names, when it is a UUID (it becomes
/// an argument of `claude --resume` or `codex resume`).
fn uuid_session(raw: &str) -> Option<String> {
    let id = session_of(raw)?;
    let id = id.trim();
    uuid::Uuid::parse_str(id).is_ok().then(|| id.to_owned())
}

/// The conversation a task's agent runs, recorded by its prompt hook from
/// its first turn on: what a pause resumes.
#[must_use]
pub fn recorded_session(home: &Home, id: &TaskId) -> Option<String> {
    let text = fs::read_to_string(home.task_dir(id).join(SESSION_ID)).ok()?;
    let text = text.trim();
    uuid::Uuid::parse_str(text).is_ok().then(|| text.to_owned())
}

/// When a task's agent last started a turn, if its prompt hook ran.
#[must_use]
pub fn last_prompt_at(home: &Home, id: &TaskId) -> Option<String> {
    let at = fs::read_to_string(home.task_dir(id).join(PROMPT_AT)).ok()?;
    let at = at.trim();
    (!at.is_empty()).then(|| at.to_owned())
}

/// Records that `id`'s agent started a turn at `at`. Renamed into place:
/// kitchns poll this file for the turn of a line they typed, and one that
/// found it empty would take the agent for one without a prompt hook.
fn record_prompt(home: &Home, id: &TaskId, at: &str) -> std::io::Result<()> {
    let path = home.task_dir(id).join(PROMPT_AT);
    let tmp = path.with_extension(format!("at.{}.tmp", std::process::id()));
    kitchn_core::private::write(&tmp, at)?;
    fs::rename(&tmp, &path)
}

/// A task's latest turn end, if its agent has a stop hook. What acts on its
/// silence uses [`crate::silence::last_turn`] instead.
#[must_use]
pub fn last_turn(home: &Home, id: &TaskId) -> Option<Turn> {
    serde_json::from_str(&fs::read_to_string(home.task_dir(id).join("turn.json")).ok()?).ok()
}

#[derive(Debug, Default, Deserialize)]
struct ToolInput {
    /// A string (Claude Code) or a list of words (Codex).
    #[serde(default)]
    command: serde_json::Value,
    #[serde(default)]
    description: String,
    #[serde(default)]
    run_in_background: bool,
}

/// One line of `runs.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum RunEvent {
    /// The agent launched a command.
    Start {
        id: String,
        at: String,
        command: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        description: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        background: bool,
        /// The program and its arguments, when the agent passed them as a
        /// list (Codex); `command` joins them for display.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        argv: Vec<String>,
        /// The agent's turn, when it says (Codex).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        /// The subagent that launched it; none: the main agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<String>,
    },
    /// Claude Code got its result (for a background command: it was started).
    End {
        id: String,
        at: String,
        /// The subagent whose command it was; none: the main agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<String>,
    },
    /// One of the agent's subagents started.
    #[serde(rename = "subagent-start")]
    SubagentStart {
        /// The subagent's id.
        id: String,
        at: String,
        /// Its kind, when the agent says.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        kind: String,
    },
    /// One of the agent's subagents ended.
    #[serde(rename = "subagent-stop")]
    SubagentStop {
        /// The subagent's id.
        id: String,
        at: String,
        /// Its own transcript, when the agent says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transcript: Option<String>,
    },
    /// The agent's process started (or was resumed): every subagent of an
    /// earlier one is gone, whether or not it said it ended.
    Session { at: String },
}

impl RunEvent {
    /// When a command or a subagent started or ended; `None` for the
    /// agent's own start, which ran nothing.
    pub fn ran_at(&self) -> Option<&str> {
        match self {
            Self::Start { at, .. }
            | Self::End { at, .. }
            | Self::SubagentStart { at, .. }
            | Self::SubagentStop { at, .. } => Some(at),
            Self::Session { .. } => None,
        }
    }
}

/// A command the agent launched that has not ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRun {
    pub id: String,
    pub started_at: String,
    pub command: String,
    pub description: String,
    pub background: bool,
}

impl ToolInput {
    /// The program and its arguments when they came as a list (Codex);
    /// empty for a command line (Claude Code).
    fn argv(&self) -> Vec<String> {
        match &self.command {
            serde_json::Value::Array(words) => words
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The command line, whichever form it came in.
    fn command_line(&self) -> String {
        match &self.command {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Array(words) => words
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
            _ => String::new(),
        }
    }
}

/// The event for a hook `phase` and its input, or `None` to log nothing.
/// Any tool call that carries a command counts, whatever the tool is named.
fn event(phase: Phase, input: &HookInput, at: &str) -> Option<RunEvent> {
    match phase {
        Phase::SubagentStart => {
            return Some(RunEvent::SubagentStart {
                id: input.subagent()?,
                at: at.to_owned(),
                kind: input
                    .agent_type
                    .as_deref()
                    .unwrap_or_default()
                    .chars()
                    .take(MAX_ID)
                    .collect(),
            });
        }
        Phase::SubagentStop => {
            return Some(RunEvent::SubagentStop {
                id: input.subagent()?,
                at: at.to_owned(),
                transcript: input
                    .agent_transcript_path
                    .as_deref()
                    .map(|p| kitchn_core::redact(p).chars().take(MAX_PATH).collect()),
            });
        }
        // A new process, not a cleared or compacted conversation, whose
        // background subagents may still run.
        Phase::Start => {
            return matches!(input.source.as_deref(), Some("startup" | "resume"))
                .then(|| RunEvent::Session { at: at.to_owned() });
        }
        Phase::Pre | Phase::Post => {}
        Phase::Stop | Phase::Prompt => return None,
    }
    let command = input.tool_input.command_line();
    if input.tool_use_id.is_empty() || (phase == Phase::Pre && command.trim().is_empty()) {
        return None;
    }
    match phase {
        Phase::Pre => Some(RunEvent::Start {
            id: input.tool_use_id.clone(),
            at: at.to_owned(),
            // Secrets out before the cut, which could hide a token's prefix.
            command: kitchn_core::redact(&command).chars().take(2000).collect(),
            description: kitchn_core::redact(&input.tool_input.description)
                .chars()
                .take(200)
                .collect(),
            background: input.tool_input.run_in_background,
            argv: input
                .tool_input
                .argv()
                .iter()
                .map(|word| kitchn_core::redact(word).into_owned())
                .collect(),
            turn_id: input.turn_id.clone(),
            subagent: input.subagent(),
        }),
        Phase::Post => Some(RunEvent::End {
            id: input.tool_use_id.clone(),
            at: at.to_owned(),
            subagent: input.subagent(),
        }),
        Phase::Start | Phase::Stop | Phase::Prompt | Phase::SubagentStart | Phase::SubagentStop => {
            None
        }
    }
}

/// Runs that started and did not end. A background command's End only marks
/// its launch, so background runs stay listed (as background).
#[must_use]
pub fn open_runs(text: &str) -> Vec<OpenRun> {
    let events: Vec<RunEvent> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let ended: std::collections::BTreeSet<&str> = events
        .iter()
        .filter_map(|e| match e {
            RunEvent::End { id, .. } => Some(id.as_str()),
            RunEvent::Start { .. }
            | RunEvent::SubagentStart { .. }
            | RunEvent::SubagentStop { .. }
            | RunEvent::Session { .. } => None,
        })
        .collect();
    events
        .iter()
        .filter_map(|e| match e {
            RunEvent::Start {
                id,
                at,
                command,
                description,
                background,
                ..
            } if *background || !ended.contains(id.as_str()) => Some(OpenRun {
                id: id.clone(),
                started_at: at.clone(),
                command: command.clone(),
                description: description.clone(),
                background: *background,
            }),
            RunEvent::Start { .. }
            | RunEvent::End { .. }
            | RunEvent::SubagentStart { .. }
            | RunEvent::SubagentStop { .. }
            | RunEvent::Session { .. } => None,
        })
        .collect()
}

/// A command the agent launched, ended or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStart {
    /// When (UTC, RFC 3339).
    pub at: String,
    pub command: String,
    pub background: bool,
    /// The program and its arguments, when the agent passed them as a list.
    pub argv: Vec<String>,
    /// The agent's turn, when it says.
    pub turn_id: Option<String>,
}

/// Every command the agent launched, ended or not, in the log's order.
#[must_use]
pub fn run_starts(text: &str) -> Vec<RunStart> {
    text.lines()
        .filter_map(|l| match serde_json::from_str(l).ok()? {
            RunEvent::Start {
                at,
                command,
                background,
                argv,
                turn_id,
                ..
            } => Some(RunStart {
                at,
                command,
                background,
                argv,
                turn_id,
            }),
            RunEvent::End { .. }
            | RunEvent::SubagentStart { .. }
            | RunEvent::SubagentStop { .. }
            | RunEvent::Session { .. } => None,
        })
        .collect()
}

/// A subagent the agent started that has not ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Helper {
    /// Its id, as the agent gave it.
    pub id: String,
    /// Its kind, when the agent said.
    pub kind: String,
    /// When it started.
    pub started_at: String,
}

/// The subagents that started since the agent's process last started and
/// did not end, in the log's order. A subagent whose agent died before it
/// ended has no end either: until the agent starts again, read this beside
/// whether the task's agent is alive.
#[must_use]
pub fn live_helpers(text: &str) -> Vec<Helper> {
    let mut live: Vec<Helper> = Vec::new();
    for event in text.lines().filter_map(|l| serde_json::from_str(l).ok()) {
        match event {
            RunEvent::SubagentStart { id, at, kind } => {
                live.retain(|h| h.id != id);
                live.push(Helper {
                    id,
                    kind,
                    started_at: at,
                });
            }
            RunEvent::SubagentStop { id, .. } => live.retain(|h| h.id != id),
            RunEvent::Session { .. } => live.clear(),
            RunEvent::Start { .. } | RunEvent::End { .. } => {}
        }
    }
    live
}

/// A task's subagents at work now (see [`live_helpers`]).
#[must_use]
pub fn task_helpers(home: &Home, id: &TaskId) -> Vec<Helper> {
    live_helpers(&task_log(home, id))
}

/// A task's run log (`runs.jsonl`); empty when it has none.
#[must_use]
pub fn task_log(home: &Home, id: &TaskId) -> String {
    task_log_checked(home, id).unwrap_or_default()
}

/// [`task_log`], for a caller that must not take a log it cannot read for
/// an empty one.
///
/// # Errors
/// When the log is there and cannot be read.
pub fn task_log_checked(home: &Home, id: &TaskId) -> std::io::Result<String> {
    match fs::read_to_string(home.task_dir(id).join("runs.jsonl")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        read => read,
    }
}

/// A task's open runs.
#[must_use]
pub fn task_runs(home: &Home, id: &TaskId) -> Vec<OpenRun> {
    open_runs(&task_log(home, id))
}

/// The session a hook's payload names (`session_id`), if any.
fn session_of(raw: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Session {
        session_id: Option<String>,
    }
    serde_json::from_str::<Session>(raw).ok()?.session_id
}

/// A turn of task `id`'s agent starts (its prompt hook, with its payload
/// `raw`): when, and the conversation it runs, are recorded.
fn turn_started(home: &Home, id: &TaskId, raw: &str) {
    // One time for every record: a line typed once `prompt.at` is there must
    // not find its message read by this turn.
    let now = kitchn_core::now_utc_millis();
    crate::time_use::log_turn(
        home,
        id,
        &crate::time_use::TurnMark::Prompt { at: now.clone() },
    );
    let _ = record_prompt(home, id, &now);
    if let Some(session) = uuid_session(raw) {
        let _ = kitchn_core::private::write(home.task_dir(id).join(SESSION_ID), session);
    }
    crate::message::turn_started(home, id, &now);
}

/// `kitchn hook <phase>`, from Claude Code or Codex. Always succeeds.
pub fn run_hook(phase: Phase) {
    let mut raw = String::new();
    let _ = std::io::stdin().take(1 << 20).read_to_string(&mut raw);
    // A sous-chef's hooks say which pane is its own (`crate::board_keep`).
    crate::board_keep::beat_from_agent();
    // A Claude Code Rex resumed: its record is kitchn's again.
    if matches!(phase, Phase::Start | Phase::Prompt | Phase::Stop) {
        crate::resume::report_from_hook(phase, session_of(&raw).as_deref());
    }
    let (Ok(task), Ok(home)) = (std::env::var("KR_TASK"), Home::from_env()) else {
        return;
    };
    let Ok(id) = TaskId::new(&task) else { return };
    // A turn starts: what was typed into the pane before is read.
    if phase == Phase::Prompt {
        turn_started(&home, &id, &raw);
        return;
    }
    let input: HookInput = serde_json::from_str(&raw).unwrap_or_default();
    if phase == Phase::Pre && input.tool_name == DIALOG_TOOL {
        let reason = Asker::of(&home, &id).and_then(|asker| {
            dialog_guard(
                &input.tool_name,
                asker,
                kitchn_core::Config::load(&home).is_ok_and(|c| c.ask_guard),
            )
        });
        if let Some(reason) = reason {
            // Claude Code's PreToolUse answer: the call does not run, and
            // the agent reads `reason`.
            println!(
                "{}",
                serde_json::json!({ "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason
                }})
            );
        }
        return;
    }
    // A subagent's end is logged, not guarded and not a turn's end: its last
    // message is its parent's tool result, never the owner's to read, and
    // the main agent's turn goes on.
    if phase == Phase::Stop {
        let message = input
            .last_assistant_message
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| last_message_in(&tail_of(input.transcript_path.as_deref()?)))
            .unwrap_or_default();
        let turn = Turn::ended(&message);
        let asker = Asker::of(&home, &id);
        let reason = asker.and_then(|asker| {
            ask_guard(
                &turn,
                input.stop_hook_active,
                asked_this_turn(
                    &kitchn_core::questions(&home, &id),
                    last_turn(&home, &id).as_ref(),
                ),
                asker,
                kitchn_core::Config::load(&home).is_ok_and(|c| c.ask_guard),
            )
        });
        if let Some(reason) = reason {
            // Claude Code and Codex both read this from a Stop hook: the turn
            // goes on with `reason` as the agent's next instruction.
            println!(
                "{}",
                serde_json::json!({ "decision": "block", "reason": reason })
            );
            return;
        }
        crate::time_use::log_turn(
            &home,
            &id,
            &crate::time_use::TurnMark::Stop {
                at: turn.at.clone(),
            },
        );
        if let Ok(json) = serde_json::to_string(&turn) {
            let _ = kitchn_core::private::write(home.task_dir(&id).join("turn.json"), json);
        }
        if asker == Some(Asker::Worker(Role::Cook)) {
            crate::ready::start(&home, &id);
        }
        // What came during the turn goes in now, not at the next sweep.
        crate::flush::soon(&home, &id);
        return;
    }
    if phase == Phase::Start && input.source.as_deref() == Some(COMPACTED) {
        if let Some(record) = crate::compact::compacted(&home, &id) {
            println!("{record}");
        }
        return;
    }
    // To the millisecond: tidy orders a command against a done mark.
    let Some(ev) = event(phase, &input, &kitchn_core::now_utc_millis()) else {
        return;
    };
    let Ok(line) = serde_json::to_string(&ev) else {
        return;
    };
    let path = home.task_dir(&id).join("runs.jsonl");
    let _ = kitchn_core::private::append_line(path, &line);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reader_never_finds_a_turn_s_start_half_written() {
        use std::io::Read as _;
        let ok = |e: std::io::Error| -> std::fs::File { unreachable!("{e}") };
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let id = TaskId::new("shop-sous").unwrap_or_else(|e| unreachable!("{e}"));
        let dir = home.task_dir(&id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let (first, second) = ("2026-12-22T17:00:00.000Z", "2026-12-22T17:01:00.000Z");
        record_prompt(&home, &id, first).unwrap_or_else(|e| unreachable!("{e}"));
        // Opened before the next turn starts, read after: still whole.
        let mut open = fs::File::open(dir.join(PROMPT_AT)).unwrap_or_else(ok);
        record_prompt(&home, &id, second).unwrap_or_else(|e| unreachable!("{e}"));
        let mut read = String::new();
        open.read_to_string(&mut read)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read, first);
        assert_eq!(last_prompt_at(&home, &id).as_deref(), Some(second));
        let left = fs::read_dir(&dir).map_or(0, Iterator::count);
        assert_eq!(left, 1, "no temporary file stays");
        // No folder to write in: an error, and no turn recorded.
        let gone = TaskId::new("gone-sous").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(record_prompt(&home, &gone, first).is_err());
        assert_eq!(last_prompt_at(&home, &gone), None);
    }

    #[test]
    fn the_dialog_guard_denies_covered_workers_only() {
        let cook = Asker::Worker(Role::Cook);
        assert_eq!(dialog_guard(DIALOG_TOOL, cook, true), Some(DIALOG_RULE));
        assert_eq!(
            dialog_guard(DIALOG_TOOL, Asker::Worker(Role::Drafter), true),
            Some(DIALOG_RULE)
        );
        // The sous-chef's own dialog may reach the owner in its tab.
        assert_eq!(dialog_guard(DIALOG_TOOL, Asker::SousChef, true), None);
        // One-shot roles run without kitchn's hooks; never covered.
        assert_eq!(
            dialog_guard(DIALOG_TOOL, Asker::Worker(Role::Inspector), true),
            None
        );
        assert_eq!(dialog_guard(DIALOG_TOOL, cook, false), None, "guard off");
        assert_eq!(dialog_guard("Bash", cook, true), None);
        assert_eq!(dialog_guard("", cook, true), None);
    }

    #[test]
    fn the_session_comes_from_the_hook_and_must_be_a_uuid() {
        let id = "01a288c0-9a5f-7230-a261-ac4276efc766";
        // Codex's UserPromptSubmit input, cut to what matters.
        assert_eq!(
            uuid_session(&format!(
                r#"{{"session_id":"{id}","turn_id":"t1","hook_event_name":"UserPromptSubmit","prompt":"go"}}"#
            )),
            Some(id.to_owned())
        );
        assert_eq!(uuid_session(r#"{"prompt":"go"}"#), None);
        assert_eq!(uuid_session(r#"{"session_id":"--last"}"#), None);
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let task = TaskId::new("acme-i1").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(recorded_session(&home, &task), None);
        fs::create_dir_all(home.task_dir(&task)).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(home.task_dir(&task).join(SESSION_ID), format!("{id}\n"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(recorded_session(&home, &task).as_deref(), Some(id));
        fs::write(home.task_dir(&task).join(SESSION_ID), "x; rm -rf /")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(recorded_session(&home, &task), None);
    }

    #[test]
    fn a_turn_ends_to_the_millisecond_with_its_message_cut() {
        let turn = Turn::ended(&format!("{}\nShould I push?", "x".repeat(5000)));
        let frac = turn
            .at
            .strip_suffix('Z')
            .and_then(|t| t.split_once('.'))
            .map(|(_, f)| f.len());
        assert_eq!(frac, Some(3), "{}", turn.at);
        assert!(kitchn_core::unix_nanos_from_utc(&turn.at).is_some());
        assert_eq!(turn.message.chars().count(), 4000);
        // Its end is kept, where a question is.
        assert!(turn.message.ends_with("\nShould I push?"));
        assert!(turn.asks());
        assert_eq!(Turn::ended("é?").message, "é?");
        assert_eq!(Turn::ended("").message, "");
    }

    #[test]
    fn records_from_before_one_time_format_still_read() {
        // Whole-second `at` with a separate `ms`, as the ask guard first
        // wrote them: read, `ms` ignored, compared in whole seconds.
        let start = r#"{"event":"start","id":"t1","at":"2026-12-18T10:00:01Z","command":"kitchn ask x","ms":1766052001501}"#;
        let starts = run_starts(start);
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].at, "2026-12-18T10:00:01Z");
        let turn: Turn = serde_json::from_str(
            r#"{"at":"2026-12-18T10:00:01Z","message":"Done.","ms":1766052001500}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(turn.at, "2026-12-18T10:00:01Z");
        assert!(!later_than(&starts[0].at, &turn.at));
        assert!(later_than("2026-12-18T10:00:02.000Z", &turn.at));
        // New records write `at` alone, to the millisecond.
        let written =
            serde_json::to_value(Turn::ended("Done.")).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(written.get("ms").is_none());
        assert_eq!(
            written["at"]
                .as_str()
                .and_then(|a| a.strip_suffix('Z'))
                .and_then(|a| a.split_once('.'))
                .map(|(_, f)| f.len()),
            Some(3)
        );
    }

    #[test]
    fn a_transcript_gives_its_last_assistant_text() {
        let t = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"first"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Should I push?"},{"type":"tool_use"}]}}"#,
            "\n",
            r#"{"type":"user","message":{"content":"ok"}}"#,
            "\n",
            "not json\n",
        );
        assert_eq!(last_message_in(t).as_deref(), Some("Should I push?"));
        assert_eq!(last_message_in(""), None);
        assert_eq!(
            last_message_in(r#"{"type":"assistant","message":{"content":[{"type":"tool_use"}]}}"#),
            None
        );
    }

    #[test]
    fn a_turn_asks_when_it_ends_on_a_question() {
        let turn = |m: &str| Turn {
            at: "t".into(),
            message: m.into(),
        };
        assert!(turn("Done.\nShould I push the fix?\n").asks());
        assert!(!turn("Why? Because.\nAll pushed.\nDone.\nNext.").asks());
        assert!(!turn("").asks());
    }

    #[test]
    fn asking_phrases_in_the_last_line_ask() {
        let turn = |m: &str| Turn {
            at: "t".into(),
            message: m.into(),
        };
        assert!(turn("Tests pass.\nShall I push the branch.").asks());
        assert!(turn("Done. Want me to open the PR").asks());
        assert!(turn("Two ways: a or b. Which would you prefer").asks());
        assert!(turn("If that suits you, do you want the long form").asks());
        // Not at the start of a sentence or clause, or not the whole phrase.
        assert!(!turn("I did what you want me to do.").asks());
        assert!(!turn("Fixed: should it fail, it retries once.").asks());
        // Only the last prose line counts for phrases.
        assert!(!turn("Should I push.\nNo: pushing is not mine.\nDone.\nCommitted.").asks());
    }

    #[test]
    fn a_question_mark_in_code_or_a_quote_asks_nothing() {
        let turn = |m: &str| Turn {
            at: "t".into(),
            message: m.into(),
        };
        assert!(!turn("Fixed the parser:\n```rust\nlet x = y?\n```").asks());
        assert!(!turn("It now returns early with `parse(s)?`").asks());
        assert!(!turn("The issue says:\n> Why does it fail?\nFixed in a1b2c3.").asks());
        assert!(!turn("> Should I push?").asks());
        // An indented block is code.
        assert!(!turn("It now returns early:\n\n    parse(input)?").asks());
        assert!(!turn("Done.\n\tlet x = y?").asks());
        // An unclosed fence hides the rest.
        assert!(!turn("Done.\n```\nwhat?").asks());
        // A question after code still asks.
        assert!(turn("```\nx?\n```\nShould I keep `x?` as is?").asks());
    }

    fn asking() -> Turn {
        Turn {
            at: "2026-12-18T10:05:00Z".into(),
            message: "Tests pass.\nShould I push the branch?".into(),
        }
    }

    /// A question `kitchn ask` recorded at `at`.
    fn question(at: &str) -> kitchn_core::Question {
        serde_json::from_value(serde_json::json!({
            "n": 1, "task": "acme-1", "asked_at": at, "text": "Push?"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_question_without_kitchn_ask_is_sent_back_with_its_roles_line() {
        let guard = |asker| ask_guard(&asking(), false, false, asker, true);
        assert_eq!(guard(Asker::SousChef), Some(SOUS_ASK_RULE));
        for role in [Role::Cook, Role::Gardener, Role::Drafter] {
            assert_eq!(guard(Asker::Worker(role)), Some(WORKER_ASK_RULE), "{role}");
        }
        assert_eq!(
            ask_guard(&asking(), false, false, Asker::Worker(Role::Cook), true),
            Some(WORKER_ASK_RULE)
        );
        assert!(SOUS_ASK_RULE.contains("on the board with kitchn ask"));
        assert!(WORKER_ASK_RULE.starts_with("Ask the sous-chef with kitchn ask"));
    }

    #[test]
    fn tabs_the_guard_does_not_cover_are_never_sent_back() {
        for asker in [
            Asker::Worker(Role::Expediter),
            Asker::Worker(Role::Commis),
            Asker::Worker(Role::Inspector),
        ] {
            assert_eq!(asker.ask_rule(), None);
            assert_eq!(ask_guard(&asking(), false, false, asker, true), None);
        }
    }

    #[test]
    fn a_turn_that_ran_kitchn_ask_is_not_sent_back() {
        let cook = Asker::Worker(Role::Cook);
        assert_eq!(ask_guard(&asking(), false, true, cook, true), None);
        assert_eq!(
            ask_guard(&asking(), false, true, Asker::SousChef, true),
            None
        );
    }

    #[test]
    fn only_a_question_recorded_since_the_previous_turn_counts_as_asked() {
        let ended = |at: &str| Turn {
            at: at.into(),
            message: String::new(),
        };
        let previous = ended("2026-12-18T10:00:01.500Z");
        // Recorded after the previous turn: asked in this one.
        assert!(asked_this_turn(
            &[question("2026-12-18T10:00:02Z")],
            Some(&previous)
        ));
        // Before it, or in its own second (a question's time is whole
        // seconds): not this turn's.
        assert!(!asked_this_turn(
            &[question("2026-12-18T09:59:00Z")],
            Some(&previous)
        ));
        assert!(!asked_this_turn(
            &[question("2026-12-18T10:00:01Z")],
            Some(&previous)
        ));
        // No question recorded (an ask skipped, failed or refused records
        // none): not asked, whatever the turn's commands said.
        assert!(!asked_this_turn(&[], Some(&previous)));
        assert!(!asked_this_turn(&[], None));
        // No previous turn: any question is this turn's.
        assert!(asked_this_turn(&[question("2026-12-18T09:00:00Z")], None));
    }

    #[test]
    fn a_later_time_compares_at_the_coarser_precision() {
        assert!(later_than(
            "2026-12-18T10:00:01.501Z",
            "2026-12-18T10:00:01.500Z"
        ));
        assert!(!later_than(
            "2026-12-18T10:00:01.500Z",
            "2026-12-18T10:00:01.500Z"
        ));
        assert!(!later_than(
            "2026-12-18T10:00:01Z",
            "2026-12-18T10:00:01.500Z"
        ));
        assert!(!later_than(
            "2026-12-18T10:00:01.900Z",
            "2026-12-18T10:00:01Z"
        ));
        assert!(later_than(
            "2026-12-18T10:00:02Z",
            "2026-12-18T10:00:01.999Z"
        ));
        // Unreadable times fall back to text order.
        assert!(later_than("b", "a"));
        assert!(!later_than("a", "a"));
    }

    #[test]
    fn a_turn_is_sent_back_at_most_once() {
        let cook = Asker::Worker(Role::Cook);
        assert_eq!(
            ask_guard(&asking(), false, false, cook, true),
            Some(WORKER_ASK_RULE)
        );
        // The stop after the hook sent it back: let it stop.
        assert_eq!(ask_guard(&asking(), true, false, cook, true), None);
    }

    #[test]
    fn the_guard_off_or_a_statement_never_sends_back() {
        let cook = Asker::Worker(Role::Cook);
        assert_eq!(ask_guard(&asking(), false, false, cook, false), None);
        assert_eq!(
            ask_guard(&asking(), false, false, Asker::SousChef, false),
            None
        );
        let statement = Turn {
            at: "t".into(),
            message: "Committed a1b2c3; `x?` now returns early.".into(),
        };
        assert_eq!(ask_guard(&statement, false, false, cook, true), None);
    }

    #[test]
    fn stop_input_reads_stop_hook_active() {
        let raw = r#"{"hook_event_name":"Stop","stop_hook_active":true,"last_assistant_message":"Push?"}"#;
        let parsed: HookInput = serde_json::from_str(raw).unwrap_or_default();
        assert!(parsed.stop_hook_active);
        assert!(!HookInput::default().stop_hook_active);
    }

    fn input(_tool: &str, id: &str, command: &str, background: bool) -> HookInput {
        HookInput {
            tool_use_id: id.into(),
            tool_input: ToolInput {
                command: serde_json::Value::String(command.into()),
                description: String::new(),
                run_in_background: background,
            },
            ..HookInput::default()
        }
    }

    fn log(events: &[RunEvent]) -> String {
        events
            .iter()
            .filter_map(|e| serde_json::to_string(e).ok())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_started_command_is_open_until_it_ends() {
        let start = event(
            Phase::Pre,
            &input("Bash", "t1", "cargo test --workspace", false),
            "10:00",
        );
        let other = event(Phase::Pre, &input("Bash", "t2", "ls", false), "10:01");
        let end = event(Phase::Post, &input("Bash", "t2", "", false), "10:01");
        let all: Vec<RunEvent> = [start, other, end].into_iter().flatten().collect();
        let open = open_runs(&log(&all));
        assert_eq!(
            open.iter().map(|r| r.command.as_str()).collect::<Vec<_>>(),
            ["cargo test --workspace"]
        );
    }

    #[test]
    fn every_start_is_listed_ended_or_not() {
        let all: Vec<RunEvent> = [
            event(Phase::Pre, &input("Bash", "t1", "ls", false), "10:00"),
            event(Phase::Post, &input("Bash", "t1", "", false), "10:01"),
            event(Phase::Pre, &input("Bash", "b1", "serve", true), "10:02"),
            event(
                Phase::Pre,
                &input("Bash", "t2", "sed -n 1p f", false),
                "10:03",
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        let starts = run_starts(&log(&all));
        assert_eq!(
            starts
                .iter()
                .map(|r| (r.at.as_str(), r.command.as_str(), r.background))
                .collect::<Vec<_>>(),
            [
                ("10:00", "ls", false),
                ("10:02", "serve", true),
                ("10:03", "sed -n 1p f", false)
            ]
        );
        assert_eq!(run_starts(""), [] as [RunStart; 0]);
        assert_eq!(
            run_starts("garbage\n{\"event\":\"end\",\"id\":\"t1\",\"at\":\"x\"}\n"),
            [] as [RunStart; 0]
        );
    }

    #[test]
    fn background_commands_stay_listed_after_their_launch() {
        let all: Vec<RunEvent> = [
            event(
                Phase::Pre,
                &input("Bash", "b1", "fstp-e2e-cell --port 8740", true),
                "10:00",
            ),
            event(Phase::Post, &input("Bash", "b1", "", true), "10:00"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let open = open_runs(&log(&all));
        assert!(open.first().is_some_and(|r| r.background));
    }

    #[test]
    fn codex_commands_come_as_words() {
        let raw = r#"{"tool_name":"shell","tool_use_id":"c1","tool_input":{"command":["bash","-lc","cargo test"]}}"#;
        let parsed: HookInput = serde_json::from_str(raw).unwrap_or_default();
        let ev = event(Phase::Pre, &parsed, "t");
        assert!(
            matches!(ev, Some(RunEvent::Start { command, argv, .. }) if command == "bash -lc cargo test" && argv == ["bash", "-lc", "cargo test"])
        );
    }

    #[test]
    fn commands_and_last_messages_are_logged_without_secrets() {
        let raw = r#"{"tool_name":"shell","tool_use_id":"c1","tool_input":{"command":["curl","-H","Authorization: Bearer abc.def","https://u:p@api.acme.test/x?sig=1"]}}"#;
        let parsed: HookInput = serde_json::from_str(raw).unwrap_or_default();
        let ev = event(Phase::Pre, &parsed, "t");
        assert!(
            matches!(&ev, Some(RunEvent::Start { command, argv, .. })
                // A header's value runs to the end of its line.
                if command == "curl -H Authorization: [redacted]"
                && argv.get(2).map(String::as_str) == Some("Authorization: [redacted]")
                && argv.get(3).map(String::as_str)
                    == Some("https://[redacted]@api.acme.test/x?[redacted]")),
            "{ev:?}"
        );
        // A token at the 2000-character cut is still recognised.
        let long = format!(
            "{} ghp_0123456789abcdefABCDEF0123456789abcd",
            "x".repeat(1990)
        );
        let ev = event(Phase::Pre, &input("Bash", "t1", &long, false), "t");
        assert!(
            matches!(&ev, Some(RunEvent::Start { command, .. }) if !command.contains("ghp_")),
            "{ev:?}"
        );
        let turn = Turn::ended("Done. GITHUB_TOKEN=abc123 is set; should I push?");
        assert_eq!(
            turn.message,
            "Done. GITHUB_TOKEN=[redacted] is set; should I push?"
        );
        assert!(turn.asks());
    }

    #[test]
    fn other_tools_and_odd_input_log_nothing() {
        // A tool call without a command (Read, Edit…) logs nothing.
        assert_eq!(
            event(Phase::Pre, &input("Read", "t1", "", false), "t"),
            None
        );
        assert_eq!(
            event(Phase::Pre, &input("Bash", "", "ls", false), "t"),
            None
        );
        assert_eq!(
            event(Phase::Stop, &input("Bash", "t1", "ls", false), "t"),
            None
        );
        assert_eq!(open_runs("garbage\n"), [] as [OpenRun; 0]);
    }

    /// What the live probe saw: Claude Code's and Codex's hook input inside
    /// a subagent (2.1.353 and 0.177.4), cut to the fields kitchn reads.
    const CLAUDE_SUB_PRE: &str = r#"{"session_id":"s1","agent_id":"a4d2323b5bcbeaf6b","agent_type":"general-purpose","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"echo probe-ok","description":"Print probe-ok string"},"tool_use_id":"toolu_01"}"#;
    const CODEX_SUB_PRE: &str = r#"{"session_id":"s2","turn_id":"t9","agent_id":"01a29942-1da5-7ea3-862d-8afc10f21ae3","agent_type":"default","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"echo probe-ok"},"tool_use_id":"exec-28f9"}"#;
    const CLAUDE_SUB_START: &str = r#"{"session_id":"s1","agent_id":"a4d2323b5bcbeaf6b","agent_type":"general-purpose","hook_event_name":"SubagentStart"}"#;
    const CLAUDE_SUB_STOP: &str = r#"{"session_id":"s1","agent_id":"a4d2323b5bcbeaf6b","agent_type":"general-purpose","hook_event_name":"SubagentStop","stop_hook_active":false,"agent_transcript_path":"/h/.claude/projects/p/s1/subagents/agent-a4d2323b5bcbeaf6b.jsonl","last_assistant_message":"Should I push?"}"#;
    const CODEX_SUB_STOP: &str = r#"{"session_id":"s2","turn_id":"t9","hook_event_name":"SubagentStop","agent_transcript_path":"/h/.codex/sessions/rollout-x.jsonl","agent_id":"01a29942-1da5-7ea3-862d-8afc10f21ae3","agent_type":"default","last_assistant_message":"probe-ok"}"#;

    fn parse(raw: &str) -> HookInput {
        serde_json::from_str(raw).unwrap_or_default()
    }

    #[test]
    fn a_subagents_command_carries_its_id_and_the_main_agents_none() {
        for (raw, id) in [
            (CLAUDE_SUB_PRE, "a4d2323b5bcbeaf6b"),
            (CODEX_SUB_PRE, "01a29942-1da5-7ea3-862d-8afc10f21ae3"),
        ] {
            let ev = event(Phase::Pre, &parse(raw), "t");
            assert!(
                matches!(&ev, Some(RunEvent::Start { subagent: Some(s), command, .. }) if s == id && command == "echo probe-ok"),
                "{ev:?}"
            );
            let end = event(Phase::Post, &parse(raw), "t");
            assert!(
                matches!(&end, Some(RunEvent::End { subagent: Some(s), .. }) if s == id),
                "{end:?}"
            );
        }
        let main = event(Phase::Pre, &input("Bash", "t1", "ls", false), "t");
        assert!(matches!(main, Some(RunEvent::Start { subagent: None, .. })));
        // An empty id is no subagent.
        let blank = parse(r#"{"agent_id":"  ","tool_use_id":"t1","tool_input":{"command":"ls"}}"#);
        assert!(matches!(
            event(Phase::Pre, &blank, "t"),
            Some(RunEvent::Start { subagent: None, .. })
        ));
    }

    #[test]
    fn a_main_agent_line_reads_as_before_and_a_subagent_line_keeps_its_id() {
        let old = r#"{"event":"start","id":"t1","at":"10:00","command":"ls"}"#;
        assert!(matches!(
            serde_json::from_str::<RunEvent>(old),
            Ok(RunEvent::Start { subagent: None, .. })
        ));
        let ev = event(Phase::Pre, &parse(CLAUDE_SUB_PRE), "10:00");
        let line = ev
            .as_ref()
            .and_then(|e| serde_json::to_string(e).ok())
            .unwrap_or_default();
        assert!(line.contains(r#""subagent":"a4d2323b5bcbeaf6b""#), "{line}");
        let main = serde_json::to_string(&RunEvent::End {
            id: "t1".into(),
            at: "x".into(),
            subagent: None,
        })
        .unwrap_or_default();
        assert!(!main.contains("subagent"), "{main}");
    }

    #[test]
    fn subagents_are_live_from_their_start_to_their_stop() {
        let codex_start = parse(
            r#"{"agent_id":"01a29942-1da5-7ea3-862d-8afc10f21ae3","agent_type":"default","hook_event_name":"SubagentStart"}"#,
        );
        let all: Vec<RunEvent> = [
            event(Phase::SubagentStart, &parse(CLAUDE_SUB_START), "10:00"),
            event(Phase::SubagentStart, &codex_start, "10:01"),
            event(Phase::Pre, &parse(CLAUDE_SUB_PRE), "10:02"),
            event(Phase::SubagentStop, &parse(CLAUDE_SUB_STOP), "10:03"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let text = log(&all);
        let live = live_helpers(&text);
        assert_eq!(
            live.iter()
                .map(|h| (h.id.as_str(), h.kind.as_str(), h.started_at.as_str()))
                .collect::<Vec<_>>(),
            [("01a29942-1da5-7ea3-862d-8afc10f21ae3", "default", "10:01")]
        );
        let stop = event(Phase::SubagentStop, &parse(CODEX_SUB_STOP), "10:04");
        assert!(
            matches!(&stop, Some(RunEvent::SubagentStop { transcript: Some(t), .. }) if t.ends_with("rollout-x.jsonl"))
        );
        let ended = format!("{text}\n{}", log(&stop.into_iter().collect::<Vec<_>>()));
        assert_eq!(live_helpers(&ended), [] as [Helper; 0]);
        // Subagent lines are no commands, and a command's lines no helpers.
        assert_eq!(open_runs(&text).len(), 1);
        assert_eq!(run_starts(&text).len(), 1);
        assert_eq!(live_helpers(""), [] as [Helper; 0]);
        assert_eq!(live_helpers("garbage\n"), [] as [Helper; 0]);
    }

    #[test]
    fn a_subagent_event_without_an_id_logs_nothing() {
        assert_eq!(
            event(Phase::SubagentStart, &HookInput::default(), "t"),
            None
        );
        assert_eq!(event(Phase::SubagentStop, &HookInput::default(), "t"), None);
        // Neither phase logs a command, whatever the input carries.
        assert!(matches!(
            event(Phase::SubagentStart, &parse(CLAUDE_SUB_PRE), "t"),
            Some(RunEvent::SubagentStart { .. })
        ));
    }

    #[test]
    fn a_new_agent_process_forgets_subagents_an_earlier_one_never_ended() {
        let start = |source: &str| {
            event(
                Phase::Start,
                &parse(&format!(
                    r#"{{"hook_event_name":"SessionStart","source":"{source}"}}"#
                )),
                "10:05",
            )
        };
        for source in ["startup", "resume"] {
            let all: Vec<RunEvent> = [
                event(Phase::SubagentStart, &parse(CLAUDE_SUB_START), "10:00"),
                start(source),
            ]
            .into_iter()
            .flatten()
            .collect();
            assert!(live_helpers(&log(&all)).is_empty(), "{source}");
        }
        // A cleared or compacted conversation is the same process: its
        // background subagents may still run.
        for source in ["clear", "compact"] {
            assert_eq!(start(source), None, "{source}");
        }
        assert_eq!(event(Phase::Start, &HookInput::default(), "t"), None);
        // A subagent started after the new process counts.
        let all: Vec<RunEvent> = [
            start("startup"),
            event(Phase::SubagentStart, &parse(CLAUDE_SUB_START), "10:06"),
        ]
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(live_helpers(&log(&all)).len(), 1);
        // The session line is no command and no activity.
        assert!(run_starts(&log(&all)).is_empty() && open_runs(&log(&all)).is_empty());
    }

    #[test]
    fn a_subagents_transcript_path_is_logged_without_secrets() {
        let token = format!("ghp_{}", "a1".repeat(18));
        let raw =
            format!(r#"{{"agent_id":"a1","agent_transcript_path":"/h/{token}/agent-a1.jsonl"}}"#);
        let ev = event(Phase::SubagentStop, &parse(&raw), "t");
        assert!(
            matches!(&ev, Some(RunEvent::SubagentStop { transcript: Some(t), .. })
                if !t.contains("ghp_") && t.ends_with("agent-a1.jsonl")),
            "{ev:?}"
        );
        let long = format!(
            r#"{{"agent_id":"a1","agent_transcript_path":"/{}"}}"#,
            "x".repeat(900)
        );
        assert!(matches!(
            event(Phase::SubagentStop, &parse(&long), "t"),
            Some(RunEvent::SubagentStop { transcript: Some(t), .. }) if t.chars().count() == 500
        ));
    }

    #[test]
    fn a_subagent_started_twice_counts_once() {
        let start = event(Phase::SubagentStart, &parse(CLAUDE_SUB_START), "10:00");
        let again = event(Phase::SubagentStart, &parse(CLAUDE_SUB_START), "10:05");
        let all: Vec<RunEvent> = [start, again].into_iter().flatten().collect();
        let live = live_helpers(&log(&all));
        assert_eq!(live.len(), 1);
        assert_eq!(live.first().map(|h| h.started_at.as_str()), Some("10:05"));
    }
}
