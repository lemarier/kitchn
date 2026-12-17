//! `kitchn hook pre|post`: Claude Code's Bash hooks in kitchn's tabs. They
//! log every command the agent launches and when it ends, in
//! `tasks/<id>/runs.jsonl`, so kitchn knows what a task is running without
//! guessing from process names. A run with a start and no end is running.
//!
//! A hook must never get in the agent's way: it reads its input, appends one
//! line, prints nothing and always succeeds.

use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};

use kitchn_core::{Home, TaskId};
use serde::{Deserialize, Serialize};

use crate::util::now_utc;

/// What Claude Code passes a hook (the parts kitchn reads).
#[derive(Debug, Default, Deserialize)]
struct HookInput {
    #[serde(default)]
    tool_use_id: String,
    #[serde(default)]
    tool_input: ToolInput,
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

/// A task's open runs.
#[must_use]
pub fn task_runs(home: &Home, id: &TaskId) -> Vec<OpenRun> {
    open_runs(&fs::read_to_string(home.task_dir(id).join("runs.jsonl")).unwrap_or_default())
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

    fn input(_tool: &str, id: &str, command: &str, background: bool) -> HookInput {
        HookInput {
            tool_use_id: id.into(),
            tool_input: ToolInput {
                command: serde_json::Value::String(command.into()),
                description: String::new(),
                run_in_background: background,
            },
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
