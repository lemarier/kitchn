//! `kitchn hook pre|post|stop`: the agent's hooks in kitchn's tabs (Claude
//! Code and Codex). pre and post log every command the agent launches and
//! when it ends, in `tasks/<id>/runs.jsonl`, so kitchn knows what a task is
//! running without guessing from process names: a run with a start and no end
//! is running. stop saves the end of each turn and its last message in
//! `tasks/<id>/turn.json`, so kitchn knows a worker is idle and what it said
//! last without reading its screen.
//!
//! stop is also the ask guard: when a turn ends by asking something in the
//! terminal and no `kitchn ask` ran in it, the hook sends the agent back once
//! with the line its role needs (see [`Asker::ask_rule`]), unless the
//! settings' `askGuard` is off. Claude Code and Codex both take a Stop hook's
//! `{"decision":"block","reason":…}` and pass `stop_hook_active` on the
//! stop that follows, which is let through.
//!
//! A hook must never get in the agent's way: it reads its input, appends one
//! line, prints nothing but the ask guard's answer and always succeeds.

use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};

use kitchn_core::{Home, Role, TaskId};
use serde::{Deserialize, Serialize};

/// What Claude Code passes a hook (the parts kitchn reads).
#[derive(Debug, Default, Deserialize)]
struct HookInput {
    #[serde(default)]
    tool_use_id: String,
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
}

/// The end of an agent's latest turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    /// When it ended.
    pub at: String,
    /// Its last message, cut to 4000 characters; empty when unknown.
    #[serde(default)]
    pub message: String,
}

impl Turn {
    /// A turn ending now, to the millisecond (tidy orders it against a
    /// done mark, the ask guard against the commands it launched), with
    /// `message` whole: the ask guard reads all of it.
    fn ending_now(message: String) -> Self {
        Self {
            at: kitchn_core::now_utc_millis(),
            message,
        }
    }

    /// The turn as `turn.json` keeps it: its message cut to 4000 characters.
    fn saved(mut self) -> Self {
        self.message = self.message.chars().take(4000).collect();
        self
    }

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
    /// cover it. Not covered, each for its reason:
    /// - the gardener gets the owner's approval in its own terminal by design;
    /// - the expediter, commis and inspector run one-shot (`kitchn headless`)
    ///   without kitchn's hooks, and nobody can answer them during the run:
    ///   their briefs say to put open decisions in their output instead.
    #[must_use]
    pub const fn ask_rule(self) -> Option<&'static str> {
        match self {
            Self::SousChef => Some(SOUS_ASK_RULE),
            Self::Worker(Role::Cook) => Some(WORKER_ASK_RULE),
            Self::Worker(Role::Gardener | Role::Expediter | Role::Commis | Role::Inspector) => None,
        }
    }

    /// The tab running as task `task`, from its record: a worker's task
    /// record, else a sous-chef's. A tab with neither, such as the issue
    /// drafter (`kitchn issue draft`, which talks to the owner by design),
    /// is not covered.
    fn of(home: &Home, task: &TaskId) -> Option<Self> {
        if let Ok(meta) = home.load(task) {
            return Some(Self::Worker(meta.role));
        }
        crate::sous::of_task(home, task.as_str()).map(|_| Self::SousChef)
    }
}

/// A shell command line split into simple commands, each as its argv:
/// quotes (`'…'`, `"…"`) and backslashes are resolved, and `;`, `&`, `|`,
/// parentheses, backticks and new lines end a command. `#` at the start of a
/// word starts a comment. Enough of the POSIX shell to find a program and
/// its first argument; expansions are left as written.
fn shell_commands(line: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    let mut argv: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                word.extend(chars.by_ref().take_while(|&q| q != '\''));
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => word.extend(chars.next()),
                        other => word.push(other),
                    }
                }
            }
            '\\' => {
                in_word = true;
                word.extend(chars.next());
            }
            '#' if !in_word => {
                chars.by_ref().find(|&n| n == '\n');
                if !argv.is_empty() {
                    commands.push(std::mem::take(&mut argv));
                }
            }
            ';' | '&' | '|' | '(' | ')' | '`' | '\n' => {
                if in_word {
                    argv.push(std::mem::take(&mut word));
                    in_word = false;
                }
                if !argv.is_empty() {
                    commands.push(std::mem::take(&mut argv));
                }
            }
            w if w.is_whitespace() => {
                if in_word {
                    argv.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            other => {
                in_word = true;
                word.push(other);
            }
        }
    }
    if in_word {
        argv.push(word);
    }
    if !argv.is_empty() {
        commands.push(argv);
    }
    commands
}

/// Whether `argv` runs `kitchn ask`: its program is `kitchn` (bare or by
/// path) and its first argument `ask`. Leading `NAME=value` assignments and
/// the wrappers `env`, `exec`, `command` and `nohup` (with their flags) are
/// skipped; a shell (`bash`, `sh`, `zsh`) run with `-c` is followed into its
/// script.
fn argv_runs_kitchn_ask(argv: &[String]) -> bool {
    let name = |w: &str| w.rsplit('/').next().unwrap_or_default().to_owned();
    let assignment = |w: &str| {
        w.split_once('=').is_some_and(|(k, _)| {
            k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    let mut rest = argv;
    loop {
        let Some((program, program_args)) = rest.split_first() else {
            return false;
        };
        let program_name = name(program);
        match program_name.as_str() {
            _ if assignment(program) => rest = program_args,
            "env" | "exec" | "command" | "nohup" => {
                let skip = program_args
                    .iter()
                    .take_while(|a| a.starts_with('-') || assignment(a))
                    .count();
                rest = program_args.get(skip..).unwrap_or_default();
            }
            "bash" | "sh" | "zsh" => {
                let script = program_args
                    .iter()
                    .position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))
                    .and_then(|i| program_args.get(i + 1));
                return script.is_some_and(|s| runs_kitchn_ask(s));
            }
            "kitchn" => return program_args.first().is_some_and(|a| a == "ask"),
            _ => return false,
        }
    }
}

/// Whether a logged command line runs `kitchn ask` in any of its simple
/// commands ([`shell_commands`], [`argv_runs_kitchn_ask`]). `rg 'kitchn ask'`
/// runs `rg`.
fn runs_kitchn_ask(line: &str) -> bool {
    shell_commands(line)
        .iter()
        .any(|argv| argv_runs_kitchn_ask(argv))
}

/// Whether a logged run ran `kitchn ask`, from its argv when the agent gave
/// one, else from its command line.
fn run_asks(run: &RunStart) -> bool {
    if run.argv.is_empty() {
        runs_kitchn_ask(&run.command)
    } else {
        argv_runs_kitchn_ask(&run.argv)
    }
}

/// The commands this turn launched. With the hook's turn id (`turn_id`,
/// Codex), the runs logged with that id. Otherwise the runs started after
/// the previous turn ended (`previous`; none: the whole log), always
/// strictly after.
fn turn_runs(log: &str, previous: Option<&Turn>, turn_id: Option<&str>) -> Vec<RunStart> {
    run_starts(log)
        .into_iter()
        .filter(|r| match (turn_id, r.turn_id.as_deref()) {
            (Some(now), Some(then)) => now == then,
            _ => previous.is_none_or(|p| started_after(&r.at, &p.at)),
        })
        .collect()
}

/// Whether a run that started at `started` began strictly after a turn that
/// ended at `ended`. Both to the millisecond (or finer): compared at that
/// precision. Either to the second only (records from before kitchn kept
/// milliseconds): compared in whole seconds. Unreadable: compared as text.
fn started_after(started: &str, ended: &str) -> bool {
    const NANOS: u128 = 1_000_000_000;
    match (
        kitchn_core::unix_nanos_from_utc(started),
        kitchn_core::unix_nanos_from_utc(ended),
    ) {
        (Some(s), Some(e)) if started.contains('.') && ended.contains('.') => s > e,
        (Some(s), Some(e)) => s / NANOS > e / NANOS,
        _ => started > ended,
    }
}

/// Why a stop is sent back, or `None` to let it stop. A turn is sent back
/// when the guard is on and covers `asker`, the turn ends by asking, none
/// of the turn's commands (`runs`, from [`turn_runs`]) ran `kitchn ask`, and
/// the agent is not already continuing because of this hook (`continuing`),
/// so a turn is sent back at most once.
fn ask_guard(
    turn: &Turn,
    continuing: bool,
    runs: &[RunStart],
    asker: Asker,
    enabled: bool,
) -> Option<&'static str> {
    if !enabled || continuing || !turn.asks() {
        return None;
    }
    let used_kitchn_ask = runs.iter().any(run_asks);
    if used_kitchn_ask {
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
fn tail_of(path: &str) -> String {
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

/// When a task's agent last started or finished a command.
#[must_use]
pub fn last_run_at(home: &Home, id: &TaskId) -> Option<String> {
    let path = home.task_dir(id).join("runs.jsonl");
    tail_of(&path.to_string_lossy())
        .lines()
        .rev()
        .find_map(|l| match serde_json::from_str::<RunEvent>(l).ok()? {
            RunEvent::Start { at, .. } | RunEvent::End { at, .. } => Some(at),
        })
}

/// A task's latest turn end, if its agent has a stop hook.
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
    },
    /// Claude Code got its result (for a background command: it was started).
    End { id: String, at: String },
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
fn event(phase: &str, input: &HookInput, at: &str) -> Option<RunEvent> {
    let command = input.tool_input.command_line();
    if input.tool_use_id.is_empty() || (phase == "pre" && command.trim().is_empty()) {
        return None;
    }
    match phase {
        "pre" => Some(RunEvent::Start {
            id: input.tool_use_id.clone(),
            at: at.to_owned(),
            command: command.chars().take(2000).collect(),
            description: input.tool_input.description.chars().take(200).collect(),
            background: input.tool_input.run_in_background,
            argv: input.tool_input.argv(),
            turn_id: input.turn_id.clone(),
        }),
        "post" => Some(RunEvent::End {
            id: input.tool_use_id.clone(),
            at: at.to_owned(),
        }),
        _ => None,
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
            RunEvent::Start { .. } => None,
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
            RunEvent::Start { .. } | RunEvent::End { .. } => None,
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
            RunEvent::End { .. } => None,
        })
        .collect()
}

/// A task's run log (`runs.jsonl`); empty when it has none.
#[must_use]
pub fn task_log(home: &Home, id: &TaskId) -> String {
    fs::read_to_string(home.task_dir(id).join("runs.jsonl")).unwrap_or_default()
}

/// A task's open runs.
#[must_use]
pub fn task_runs(home: &Home, id: &TaskId) -> Vec<OpenRun> {
    open_runs(&task_log(home, id))
}

/// `kitchn hook pre|post`, from Claude Code. Always succeeds.
pub fn run_hook(phase: &str) {
    let mut raw = String::new();
    let _ = std::io::stdin().take(1 << 20).read_to_string(&mut raw);
    let (Ok(task), Ok(home)) = (std::env::var("KR_TASK"), Home::from_env()) else {
        return;
    };
    let Ok(id) = TaskId::new(&task) else { return };
    let input: HookInput = serde_json::from_str(&raw).unwrap_or_default();
    if phase == "stop" {
        let message = input
            .last_assistant_message
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| last_message_in(&tail_of(input.transcript_path.as_deref()?)))
            .unwrap_or_default();
        let log = task_log(&home, &id);
        let turn = Turn::ending_now(message);
        let reason = Asker::of(&home, &id).and_then(|asker| {
            ask_guard(
                &turn,
                input.stop_hook_active,
                &turn_runs(
                    &log,
                    last_turn(&home, &id).as_ref(),
                    input.turn_id.as_deref(),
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
        // Read whole for the guard, saved cut.
        if let Ok(json) = serde_json::to_string(&turn.saved()) {
            let _ = fs::write(home.task_dir(&id).join("turn.json"), json);
        }
        return;
    }
    // To the millisecond: tidy orders a command against a done mark, the
    // ask guard against the turn's end.
    let Some(ev) = event(phase, &input, &kitchn_core::now_utc_millis()) else {
        return;
    };
    let Ok(line) = serde_json::to_string(&ev) else {
        return;
    };
    let path = home.task_dir(&id).join("runs.jsonl");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_ends_to_the_millisecond_with_its_message_cut() {
        let turn = Turn::ending_now("x".repeat(5000)).saved();
        let frac = turn
            .at
            .strip_suffix('Z')
            .and_then(|t| t.split_once('.'))
            .map(|(_, f)| f.len());
        assert_eq!(frac, Some(3), "{}", turn.at);
        assert!(kitchn_core::unix_nanos_from_utc(&turn.at).is_some());
        assert_eq!(turn.message.chars().count(), 4000);
        assert_eq!(Turn::ending_now(String::new()).saved().message, "");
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

    fn run(command: &str) -> RunStart {
        RunStart {
            at: "2026-12-18T10:01:00Z".into(),
            command: command.into(),
            background: false,
            argv: Vec::new(),
            turn_id: None,
        }
    }

    #[test]
    fn a_question_without_kitchn_ask_is_sent_back_with_its_roles_line() {
        let runs = [run("cargo test -p kitchn")];
        let guard = |asker| ask_guard(&asking(), false, &runs, asker, true);
        assert_eq!(guard(Asker::SousChef), Some(SOUS_ASK_RULE));
        assert_eq!(guard(Asker::Worker(Role::Cook)), Some(WORKER_ASK_RULE));
        assert_eq!(
            ask_guard(&asking(), false, &[], Asker::Worker(Role::Cook), true),
            Some(WORKER_ASK_RULE)
        );
        assert!(SOUS_ASK_RULE.contains("on the board with kitchn ask"));
        assert!(WORKER_ASK_RULE.starts_with("Ask the sous-chef with kitchn ask"));
    }

    #[test]
    fn tabs_the_guard_does_not_cover_are_never_sent_back() {
        for asker in [
            Asker::Worker(Role::Gardener),
            Asker::Worker(Role::Expediter),
            Asker::Worker(Role::Commis),
            Asker::Worker(Role::Inspector),
        ] {
            assert_eq!(asker.ask_rule(), None);
            assert_eq!(ask_guard(&asking(), false, &[], asker, true), None);
        }
    }

    #[test]
    fn a_turn_that_ran_kitchn_ask_is_not_sent_back() {
        let cook = Asker::Worker(Role::Cook);
        for command in [
            "kitchn ask \"Push?\" --option yes",
            "/Users/dana/.cargo/bin/kitchn ask \"Push?\"",
            "'/k it/kitchn' ask Push?",
            "cd /w && KR_TASK=acme-1 /opt/kitchn ask 'Push? (a; b)'",
            "bash -lc 'kitchn ask \"Push?\"'",
            "env -i HOME=/h kitchn ask x",
        ] {
            assert_eq!(
                ask_guard(&asking(), false, &[run(command)], cook, true),
                None,
                "{command}"
            );
        }
        // Codex's argv, kept as a list.
        let mut codex = run("bash -lc kitchn ask \"Push? a b\"");
        codex.argv = vec![
            "bash".into(),
            "-lc".into(),
            "kitchn ask \"Push? a b\"".into(),
        ];
        assert_eq!(ask_guard(&asking(), false, &[codex], cook, true), None);
    }

    #[test]
    fn mentioning_kitchn_ask_is_not_running_it() {
        for command in [
            "rg 'kitchn ask' README.md",
            "rg kitchn ask",
            "echo kitchn ask",
            "kitchn ping ask later && git ask",
            "kitchn tell acme-1 'kitchn ask is how'",
            "bash -lc 'grep \"kitchn ask\" f'",
            "# kitchn ask",
        ] {
            assert!(!runs_kitchn_ask(command), "{command}");
        }
        let mut codex = run("rg kitchn ask");
        codex.argv = vec!["rg".into(), "kitchn ask".into()];
        assert!(!run_asks(&codex));
        assert!(!argv_runs_kitchn_ask(&[]));
        assert!(!argv_runs_kitchn_ask(&["bash".into(), "-lc".into()]));
    }

    #[test]
    fn a_shell_line_splits_into_argvs() {
        assert_eq!(
            shell_commands("A=1 'a b' \"c\\\"d\" e\\ f; g|h && (i) # j\nk"),
            [
                vec!["A=1", "a b", "c\"d", "e f"],
                vec!["g"],
                vec!["h"],
                vec!["i"],
                vec!["k"]
            ]
        );
        assert!(shell_commands("").is_empty());
        assert_eq!(shell_commands("'unclosed"), [vec!["unclosed"]]);
        assert_eq!(shell_commands("''"), [vec![""]]);
    }

    #[test]
    fn a_runs_turn_comes_from_its_id_else_its_time() {
        let log = |runs: &[(&str, Option<&str>)]| {
            runs.iter()
                .map(|(at, turn)| {
                    serde_json::json!({"event": "start", "id": at, "at": at, "command": "kitchn ask x", "turn_id": turn}).to_string()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let ended = |at: &str| Turn {
            at: at.into(),
            message: String::new(),
        };
        let ats = |runs: Vec<RunStart>| runs.into_iter().map(|r| r.at).collect::<Vec<_>>();
        // Same second as the previous turn's end: milliseconds decide, strictly after.
        let same_second = log(&[
            ("2026-12-18T10:00:01.000Z", None),
            ("2026-12-18T10:00:01.500Z", None),
            ("2026-12-18T10:00:01.501Z", None),
        ]);
        assert_eq!(
            ats(turn_runs(
                &same_second,
                Some(&ended("2026-12-18T10:00:01.500Z")),
                None
            )),
            ["2026-12-18T10:00:01.501Z"]
        );
        // Either side to the second only: whole seconds, strictly after.
        let seconds = log(&[
            ("2026-12-18T10:00:01Z", None),
            ("2026-12-18T10:00:02Z", None),
        ]);
        assert_eq!(
            ats(turn_runs(
                &seconds,
                Some(&ended("2026-12-18T10:00:01.500Z")),
                None
            )),
            ["2026-12-18T10:00:02Z"]
        );
        assert_eq!(
            ats(turn_runs(
                &same_second,
                Some(&ended("2026-12-18T10:00:00Z")),
                None
            ))
            .len(),
            3
        );
        assert_eq!(ats(turn_runs(&seconds, None, None)).len(), 2);
        // The hook's turn id wins over time.
        let codex = log(&[
            ("2026-12-18T10:00:09.000Z", Some("t1")),
            ("2026-12-18T09:00:00.001Z", Some("t2")),
        ]);
        assert_eq!(
            ats(turn_runs(
                &codex,
                Some(&ended("2026-12-18T10:00:05.000Z")),
                Some("t2")
            )),
            ["2026-12-18T09:00:00.001Z"]
        );
        assert!(turn_runs("", None, Some("t2")).is_empty());
    }

    #[test]
    fn a_runs_start_compares_at_the_coarser_precision() {
        assert!(started_after(
            "2026-12-18T10:00:01.501Z",
            "2026-12-18T10:00:01.500Z"
        ));
        assert!(!started_after(
            "2026-12-18T10:00:01.500Z",
            "2026-12-18T10:00:01.500Z"
        ));
        assert!(!started_after(
            "2026-12-18T10:00:01Z",
            "2026-12-18T10:00:01.500Z"
        ));
        assert!(!started_after(
            "2026-12-18T10:00:01.900Z",
            "2026-12-18T10:00:01Z"
        ));
        assert!(started_after(
            "2026-12-18T10:00:02Z",
            "2026-12-18T10:00:01.999Z"
        ));
        // Unreadable times fall back to text order.
        assert!(started_after("b", "a"));
        assert!(!started_after("a", "a"));
    }

    #[test]
    fn a_turn_is_sent_back_at_most_once() {
        let cook = Asker::Worker(Role::Cook);
        assert_eq!(
            ask_guard(&asking(), false, &[], cook, true),
            Some(WORKER_ASK_RULE)
        );
        // The stop after the hook sent it back: let it stop.
        assert_eq!(ask_guard(&asking(), true, &[], cook, true), None);
    }

    #[test]
    fn the_guard_off_or_a_statement_never_sends_back() {
        let cook = Asker::Worker(Role::Cook);
        assert_eq!(ask_guard(&asking(), false, &[], cook, false), None);
        assert_eq!(
            ask_guard(&asking(), false, &[], Asker::SousChef, false),
            None
        );
        let statement = Turn {
            at: "t".into(),
            message: "Committed a1b2c3; `x?` now returns early.".into(),
        };
        assert_eq!(ask_guard(&statement, false, &[], cook, true), None);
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
            "pre",
            &input("Bash", "t1", "cargo test --workspace", false),
            "10:00",
        );
        let other = event("pre", &input("Bash", "t2", "ls", false), "10:01");
        let end = event("post", &input("Bash", "t2", "", false), "10:01");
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
            event("pre", &input("Bash", "t1", "ls", false), "10:00"),
            event("post", &input("Bash", "t1", "", false), "10:01"),
            event("pre", &input("Bash", "b1", "serve", true), "10:02"),
            event("pre", &input("Bash", "t2", "sed -n 1p f", false), "10:03"),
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
        assert!(run_starts("").is_empty());
        assert!(run_starts("garbage\n{\"event\":\"end\",\"id\":\"t1\",\"at\":\"x\"}\n").is_empty());
    }

    #[test]
    fn background_commands_stay_listed_after_their_launch() {
        let all: Vec<RunEvent> = [
            event(
                "pre",
                &input("Bash", "b1", "fstp-e2e-cell --port 8740", true),
                "10:00",
            ),
            event("post", &input("Bash", "b1", "", true), "10:00"),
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
        let ev = event("pre", &parsed, "t");
        assert!(
            matches!(ev, Some(RunEvent::Start { command, argv, .. }) if command == "bash -lc cargo test" && argv == ["bash", "-lc", "cargo test"])
        );
    }

    #[test]
    fn other_tools_and_odd_input_log_nothing() {
        // A tool call without a command (Read, Edit…) logs nothing.
        assert_eq!(event("pre", &input("Read", "t1", "", false), "t"), None);
        assert_eq!(event("pre", &input("Bash", "", "ls", false), "t"), None);
        assert_eq!(
            event("sideways", &input("Bash", "t1", "ls", false), "t"),
            None
        );
        assert!(open_runs("garbage\n").is_empty());
    }
}
