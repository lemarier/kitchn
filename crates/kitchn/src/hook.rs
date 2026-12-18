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

use crate::util::now_utc;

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

/// A message's prose lines, trimmed, without fenced code blocks, quoted
/// lines or inline code spans; empty lines dropped.
fn prose_lines(message: &str) -> Vec<String> {
    let mut fenced = false;
    message
        .lines()
        .map(str::trim)
        .filter(|l| {
            if l.starts_with("```") || l.starts_with("~~~") {
                fenced = !fenced;
                return false;
            }
            !fenced && !l.starts_with('>')
        })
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
    /// The issue-drafting tab (`kitchn issue draft`), not a tracked task.
    IssueDrafter,
}

/// What the ask guard tells a sous-chef that asked in its terminal.
pub const SOUS_ASK_RULE: &str = "Put that question on the board with kitchn ask (options, a recommendation, --action), then end with what is on the board.";

/// What the ask guard tells any other covered tab that asked in its terminal.
pub const WORKER_ASK_RULE: &str = "Ask the sous-chef with kitchn ask instead of asking here, then carry on or wait for the answer.";

impl Asker {
    /// The ask guard's line for this tab; `None` when the guard does not
    /// cover it. Not covered, each for its reason:
    /// - the gardener and the issue drafter get the owner's approval in their
    ///   own terminal by design;
    /// - the expediter, commis and inspector run one-shot (`kitchn headless`)
    ///   without kitchn's hooks, and nobody can answer them during the run:
    ///   their briefs say to put open decisions in their output instead.
    #[must_use]
    pub const fn ask_rule(self) -> Option<&'static str> {
        match self {
            Self::SousChef => Some(SOUS_ASK_RULE),
            Self::Worker(Role::Cook) => Some(WORKER_ASK_RULE),
            Self::Worker(Role::Gardener | Role::Expediter | Role::Commis | Role::Inspector)
            | Self::IssueDrafter => None,
        }
    }

    /// The tab running as task `task`, if kitchn knows it.
    fn of(home: &Home, task: &TaskId) -> Option<Self> {
        if task.as_str() == crate::issue::DRAFT_TASK {
            return Some(Self::IssueDrafter);
        }
        if crate::sous::of_task(home, task.as_str()).is_some() {
            return Some(Self::SousChef);
        }
        home.load(task).ok().map(|m| Self::Worker(m.role))
    }
}

/// Whether a logged command line runs `kitchn ask` (bare, by path, quoted,
/// or inside a shell's `-c` words).
fn runs_kitchn_ask(command: &str) -> bool {
    let words: Vec<&str> = command
        .split_whitespace()
        .map(|w| w.trim_matches(|c| matches!(c, '\'' | '"' | '(' | ';' | '&' | '|')))
        .collect();
    words
        .windows(2)
        .any(|w| matches!(w, [exe, "ask"] if *exe == "kitchn" || exe.ends_with("/kitchn")))
}

/// Why a stop is sent back, or `None` to let it stop. A turn is sent back
/// when the guard is on and covers `asker`, the turn ends by asking, no
/// `kitchn ask` started since the previous turn ended (`since`; none: the
/// whole log), and the agent is not already continuing because of this hook
/// (`continuing`), so a turn is sent back at most once.
fn ask_guard(
    turn: &Turn,
    continuing: bool,
    since: Option<&str>,
    log: &str,
    asker: Asker,
    enabled: bool,
) -> Option<&'static str> {
    if !enabled || continuing || !turn.asks() {
        return None;
    }
    let used_kitchn_ask = run_starts(log)
        .iter()
        .filter(|r| since.is_none_or(|s| r.at.as_str() >= s))
        .any(|r| runs_kitchn_ask(&r.command));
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
                ..
            } => Some(RunStart {
                at,
                command,
                background,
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
        let turn = Turn {
            at: now_utc(),
            message: message.chars().take(4000).collect(),
        };
        let since = last_turn(&home, &id).map(|t| t.at);
        let reason = Asker::of(&home, &id).and_then(|asker| {
            ask_guard(
                &turn,
                input.stop_hook_active,
                since.as_deref(),
                &task_log(&home, &id),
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
        if let Ok(json) = serde_json::to_string(&turn) {
            let _ = fs::write(home.task_dir(&id).join("turn.json"), json);
        }
        return;
    }
    let Some(ev) = event(phase, &input, &now_utc()) else {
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

    fn started(at: &str, command: &str) -> String {
        log(&[RunEvent::Start {
            id: format!("t-{at}"),
            at: at.into(),
            command: command.into(),
            description: String::new(),
            background: false,
        }])
    }

    #[test]
    fn a_question_without_kitchn_ask_is_sent_back_with_its_roles_line() {
        let since = Some("2026-12-18T10:00:00Z");
        let log = started("2026-12-18T10:01:00Z", "cargo test -p kitchn");
        let guard = |asker| ask_guard(&asking(), false, since, &log, asker, true);
        assert_eq!(guard(Asker::SousChef), Some(SOUS_ASK_RULE));
        assert_eq!(guard(Asker::Worker(Role::Cook)), Some(WORKER_ASK_RULE));
        // With no earlier turn and an empty log, the whole log is this turn.
        assert_eq!(
            ask_guard(&asking(), false, None, "", Asker::Worker(Role::Cook), true),
            Some(WORKER_ASK_RULE)
        );
        assert!(SOUS_ASK_RULE.contains("on the board with kitchn ask"));
        assert!(WORKER_ASK_RULE.starts_with("Ask the sous-chef with kitchn ask"));
    }

    #[test]
    fn tabs_the_guard_does_not_cover_are_never_sent_back() {
        for asker in [
            Asker::Worker(Role::Gardener),
            Asker::IssueDrafter,
            Asker::Worker(Role::Expediter),
            Asker::Worker(Role::Commis),
            Asker::Worker(Role::Inspector),
        ] {
            assert_eq!(asker.ask_rule(), None);
            assert_eq!(ask_guard(&asking(), false, None, "", asker, true), None);
        }
    }

    #[test]
    fn a_turn_that_ran_kitchn_ask_is_not_sent_back() {
        let since = Some("2026-12-18T10:00:00Z");
        let cook = Asker::Worker(Role::Cook);
        for command in [
            "kitchn ask \"Push?\" --option yes",
            "/Users/dana/.cargo/bin/kitchn ask \"Push?\"",
            "'/k it/kitchn' ask Push?",
            "bash -lc kitchn ask Push?",
        ] {
            let log = started("2026-12-18T10:02:00Z", command);
            assert_eq!(
                ask_guard(&asking(), false, since, &log, cook, true),
                None,
                "{command}"
            );
        }
        // An ask from an earlier turn does not cover this one.
        let earlier = started("2026-12-18T09:59:59Z", "kitchn ask \"Push?\"");
        assert_eq!(
            ask_guard(&asking(), false, since, &earlier, cook, true),
            Some(WORKER_ASK_RULE)
        );
        // Other kitchn commands, or the word ask elsewhere, are no ask.
        let other = started("2026-12-18T10:02:00Z", "kitchn ping ask later && git ask");
        assert_eq!(
            ask_guard(&asking(), false, since, &other, cook, true),
            Some(WORKER_ASK_RULE)
        );
    }

    #[test]
    fn a_turn_is_sent_back_at_most_once() {
        let cook = Asker::Worker(Role::Cook);
        assert_eq!(
            ask_guard(&asking(), false, None, "", cook, true),
            Some(WORKER_ASK_RULE)
        );
        // The stop after the hook sent it back: let it stop.
        assert_eq!(ask_guard(&asking(), true, None, "", cook, true), None);
    }

    #[test]
    fn the_guard_off_or_a_statement_never_sends_back() {
        let cook = Asker::Worker(Role::Cook);
        assert_eq!(ask_guard(&asking(), false, None, "", cook, false), None);
        assert_eq!(
            ask_guard(&asking(), false, None, "", Asker::SousChef, false),
            None
        );
        let statement = Turn {
            at: "t".into(),
            message: "Committed a1b2c3; `x?` now returns early.".into(),
        };
        assert_eq!(ask_guard(&statement, false, None, "", cook, true), None);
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
            matches!(ev, Some(RunEvent::Start { command, .. }) if command == "bash -lc cargo test")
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
