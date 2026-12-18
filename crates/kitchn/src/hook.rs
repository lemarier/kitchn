//! `kitchn hook pre|post|stop`: the agent's hooks in kitchn's tabs (Claude
//! Code and Codex). pre and post log every command the agent launches and
//! when it ends, in `tasks/<id>/runs.jsonl`, so kitchn knows what a task is
//! running without guessing from process names: a run with a start and no end
//! is running. stop saves the end of each turn and its last message in
//! `tasks/<id>/turn.json`, so kitchn knows a worker is idle and what it said
//! last without reading its screen.
//!
//! A hook must never get in the agent's way: it reads its input, appends one
//! line, prints nothing and always succeeds.

use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};

use kitchn_core::{Home, TaskId};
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
    /// done mark within its second), with `message` cut to 4000 characters.
    fn ended(message: &str) -> Self {
        Self {
            at: kitchn_core::now_utc_millis(),
            message: message.chars().take(4000).collect(),
        }
    }

    /// Whether the message ends by asking something: one of its last lines
    /// ends with `?`.
    #[must_use]
    pub fn asks(&self) -> bool {
        self.message
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .rev()
            .take(3)
            .any(|l| l.ends_with('?'))
    }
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
        let turn = Turn::ended(&message);
        if let Ok(json) = serde_json::to_string(&turn) {
            let _ = fs::write(home.task_dir(&id).join("turn.json"), json);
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
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_ends_to_the_millisecond_with_its_message_cut() {
        let turn = Turn::ended(&"x".repeat(5000));
        let frac = turn
            .at
            .strip_suffix('Z')
            .and_then(|t| t.split_once('.'))
            .map(|(_, f)| f.len());
        assert_eq!(frac, Some(3), "{}", turn.at);
        assert!(kitchn_core::unix_nanos_from_utc(&turn.at).is_some());
        assert_eq!(turn.message.chars().count(), 4000);
        assert_eq!(Turn::ended("").message, "");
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
