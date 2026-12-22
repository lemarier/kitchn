//! `kitchn hook stop` as an agent runs it: a turn that asks in the terminal
//! without `kitchn ask` is sent back once, through the hook's JSON answer.

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

const QUESTION: &str = "Tests pass.\nShould I push the branch?";

/// A scratch home with one task of `role`, named `acme-<role>`.
fn home_with(role: &str) -> (tempfile::TempDir, String) {
    home_with_task(role, &format!("acme-{role}"))
}

/// A scratch home with one task of `role` named `id`.
fn home_with_task(role: &str, id: &str) -> (tempfile::TempDir, String) {
    let home = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let id = id.to_owned();
    let dir = home.path().join("tasks").join(&id);
    fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    let meta = serde_json::json!({
        "id": id,
        "role": role,
        "repo": "acme/widgets",
        "root": "/nowhere/widgets",
        "agent": "claude",
        "created_at": "2026-12-18T10:00:00Z"
    });
    fs::write(dir.join("meta.json"), meta.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    (home, id)
}

/// Runs the stop hook for `task` in `home` with `input` on stdin; its stdout.
fn stop(home: &Path, task: &str, input: &serde_json::Value) -> String {
    hook("stop", home, Some(task), input)
}

/// Runs the `phase` hook in `home`, as `task` when given (`KR_TASK`), with
/// `input` on stdin; its stdout.
fn hook(phase: &str, home: &Path, task: Option<&str>, input: &serde_json::Value) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kitchn"));
    cmd.args(["hook", phase])
        .env("KR_HOME", home)
        .env_remove("KR_TASK");
    if let Some(task) = task {
        cmd.env("KR_TASK", task);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| unreachable!("{e}"));
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input.to_string().as_bytes())
            .unwrap_or_else(|e| unreachable!("{e}"));
    }
    let out = child
        .wait_with_output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(out.status.code(), Some(0));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn input(message: &str, continuing: bool) -> serde_json::Value {
    serde_json::json!({
        "hook_event_name": "Stop",
        "stop_hook_active": continuing,
        "last_assistant_message": message
    })
}

fn turn_saved(home: &Path, task: &str) -> bool {
    home.join("tasks").join(task).join("turn.json").exists()
}

#[test]
fn a_cooks_question_is_sent_back_once_then_let_through() {
    let (home, id) = home_with("cook");
    let out = stop(home.path(), &id, &input(QUESTION, false));
    let answer: serde_json::Value =
        serde_json::from_str(out.trim()).unwrap_or_else(|e| unreachable!("{e}: {out}"));
    assert_eq!(
        answer,
        serde_json::json!({
            "decision": "block",
            "reason": "Ask the sous-chef with kitchn ask instead of asking here, then carry on or wait for the answer."
        })
    );
    // The turn goes on, so it is not saved as ended.
    assert!(!turn_saved(home.path(), &id));
    // The stop that follows the send-back ends the turn.
    assert_eq!(stop(home.path(), &id, &input(QUESTION, true)), "");
    assert!(turn_saved(home.path(), &id));
}

/// Writes `line` as the task's only `file` record.
fn record(home: &Path, task: &str, file: &str, line: &serde_json::Value) {
    fs::write(
        home.join("tasks").join(task).join(file),
        format!("{line}\n"),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
}

#[test]
fn a_turn_that_ran_kitchn_ask_stops() {
    // What `kitchn ask` leaves: the question on the board.
    let (home, id) = home_with("cook");
    let asked = serde_json::json!({
        "n": 1, "task": id, "asked_at": "2026-12-18T10:01:00Z", "text": "Push?"
    });
    record(home.path(), &id, "questions.jsonl", &asked);
    assert_eq!(stop(home.path(), &id, &input(QUESTION, false)), "");
    assert!(turn_saved(home.path(), &id));
}

#[test]
fn a_skipped_or_failed_ask_is_still_sent_back() {
    // The hook saw a command naming kitchn ask, but nothing went on the
    // board: the ask was skipped (`false && …`) or failed.
    let (home, id) = home_with("cook");
    let run = serde_json::json!({
        "event": "start",
        "id": "t1",
        "at": "2026-12-18T10:01:00.000Z",
        "command": "false && kitchn ask 'Proceed?'"
    });
    record(home.path(), &id, "runs.jsonl", &run);
    assert!(stop(home.path(), &id, &input(QUESTION, false)).contains("\"decision\":\"block\""));
}

#[test]
fn a_question_from_an_earlier_turn_does_not_count() {
    let (home, id) = home_with("cook");
    let asked = serde_json::json!({
        "n": 1, "task": id, "asked_at": "2026-12-18T10:01:00Z", "text": "Push?"
    });
    record(home.path(), &id, "questions.jsonl", &asked);
    let ended = serde_json::json!({"at": "2026-12-18T10:02:00.250Z", "message": "Done."});
    record(home.path(), &id, "turn.json", &ended);
    assert!(stop(home.path(), &id, &input(QUESTION, false)).contains("\"decision\":\"block\""));
}

#[test]
fn the_guard_off_an_inspector_or_an_unknown_task_never_sends_back() {
    let (home, id) = home_with("cook");
    fs::write(home.path().join("config.json"), r#"{"askGuard":false}"#)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(stop(home.path(), &id, &input(QUESTION, false)), "");

    let (home, id) = home_with("inspector");
    assert_eq!(stop(home.path(), &id, &input(QUESTION, false)), "");
    assert!(turn_saved(home.path(), &id));

    let (home, _) = home_with("cook");
    assert_eq!(
        stop(home.path(), "acme-unknown", &input(QUESTION, false)),
        ""
    );
}

#[test]
fn a_statement_stops() {
    let (home, id) = home_with("cook");
    let said = "Committed a1b2c3.\n```rust\nlet x = parse(s)?;\n```";
    assert_eq!(stop(home.path(), &id, &input(said, false)), "");
    assert!(turn_saved(home.path(), &id));
}

#[test]
fn a_question_past_the_saved_length_is_still_seen() {
    let (home, id) = home_with("cook");
    let long = format!("{}\nShould I proceed?", "All checks pass. ".repeat(300));
    assert!(long.chars().count() > 4000);
    assert!(stop(home.path(), &id, &input(&long, false)).contains("\"decision\":\"block\""));
    // Saved cut, once it ends.
    assert_eq!(stop(home.path(), &id, &input(&long, true)), "");
    let saved = fs::read_to_string(home.path().join("tasks").join(&id).join("turn.json"))
        .unwrap_or_default();
    let turn: serde_json::Value =
        serde_json::from_str(&saved).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        turn["message"].as_str().map(|m| m.chars().count()),
        Some(4000)
    );
    // Its end, where the question is: tidy reads the same text.
    assert!(
        turn["message"]
            .as_str()
            .is_some_and(|m| m.ends_with("\nShould I proceed?"))
    );
}

#[test]
fn a_gardener_or_an_issue_drafter_asking_in_its_terminal_is_sent_back() {
    // Their approvals go through kitchn ask, like a cook's questions.
    for role in ["gardener", "drafter"] {
        let (home, id) = home_with(role);
        let said = stop(home.path(), &id, &input(QUESTION, false));
        assert!(said.contains("\"decision\":\"block\""), "{role}: {said}");
        assert!(said.contains("kitchn ask"), "{role}: {said}");
    }
}

#[test]
fn a_tab_with_no_task_record_is_never_sent_back() {
    let empty = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        stop(empty.path(), "issue-draft", &input(QUESTION, false)),
        ""
    );
}

/// Claude Code's `PreToolUse` input for a question in its own dialog.
fn dialog_call() -> serde_json::Value {
    serde_json::json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "AskUserQuestion",
        "tool_use_id": "toolu_1",
        "tool_input": {"questions": [{
            "question": "Which base should the branch use?",
            "header": "Base",
            "options": [{"label": "main"}, {"label": "acme-release"}],
            "multiSelect": false
        }]}
    })
}

/// The decision in a `PreToolUse` answer, and its reason.
fn decision(out: &str) -> (String, String) {
    let v: serde_json::Value =
        serde_json::from_str(out.trim()).unwrap_or_else(|e| unreachable!("{e}: {out}"));
    let field = |k: &str| {
        v.pointer(&format!("/hookSpecificOutput/{k}"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(field("hookEventName"), "PreToolUse");
    (
        field("permissionDecision"),
        field("permissionDecisionReason"),
    )
}

#[test]
fn a_workers_question_dialog_is_denied_with_the_kitchn_ask_line() {
    // The dialog opens mid-turn: no stop comes, so the guard reads the call.
    for role in ["cook", "gardener", "drafter"] {
        let (home, id) = home_with(role);
        let (verdict, reason) = decision(&hook("pre", home.path(), Some(&id), &dialog_call()));
        assert_eq!(verdict, "deny", "{role}");
        assert!(
            reason.starts_with("Nobody sees this dialog. Ask with kitchn ask \""),
            "{reason}"
        );
        // Nothing is logged as a command the task runs.
        assert!(
            !home
                .path()
                .join("tasks")
                .join(&id)
                .join("runs.jsonl")
                .exists()
        );
    }
}

#[test]
fn the_owners_and_sous_chefs_dialogs_and_other_tools_run() {
    let (home, id) = home_with("cook");
    // The owner's own session: no KR_TASK.
    assert_eq!(hook("pre", home.path(), None, &dialog_call()), "");
    // A project's sous-chef.
    let sous = home.path().join("sous").join("widgets");
    fs::create_dir_all(&sous).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(
        sous.join("meta.json"),
        r#"{"name":"widgets","root":"/nowhere/widgets"}"#,
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        hook("pre", home.path(), Some("widgets-sous"), &dialog_call()),
        ""
    );
    // Another tool of a worker's.
    let bash = serde_json::json!({
        "tool_name": "Bash", "tool_use_id": "toolu_2",
        "tool_input": {"command": "cargo test"}
    });
    assert_eq!(hook("pre", home.path(), Some(&id), &bash), "");
    // A one-shot inspector, which the guard does not cover, and the guard off.
    let (inspector, iid) = home_with("inspector");
    assert_eq!(
        hook("pre", inspector.path(), Some(&iid), &dialog_call()),
        ""
    );
    fs::write(home.path().join("config.json"), r#"{"askGuard":false}"#)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(hook("pre", home.path(), Some(&id), &dialog_call()), "");
}

#[test]
fn a_subagents_question_is_logged_never_sent_back_and_ends_no_turn() {
    // Its last message is its parent's tool result: the owner never reads it.
    let (home, id) = home_with("cook");
    let start = serde_json::json!({
        "hook_event_name": "SubagentStart",
        "agent_id": "a4d2323b5bcbeaf6b",
        "agent_type": "Explore"
    });
    assert_eq!(hook("subagent-start", home.path(), Some(&id), &start), "");
    let end = serde_json::json!({
        "hook_event_name": "SubagentStop",
        "agent_id": "a4d2323b5bcbeaf6b",
        "agent_type": "Explore",
        "stop_hook_active": false,
        "agent_transcript_path": "/h/subagents/agent-a4d2323b5bcbeaf6b.jsonl",
        "last_assistant_message": QUESTION
    });
    assert_eq!(hook("subagent-stop", home.path(), Some(&id), &end), "");
    assert!(!turn_saved(home.path(), &id));
    let log = fs::read_to_string(home.path().join("tasks").join(&id).join("runs.jsonl"))
        .unwrap_or_default();
    let events: Vec<&str> = log
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| v.get("event")?.as_str().map(str::to_owned))
        .map(|e| {
            if e == "subagent-start" {
                "start"
            } else {
                "stop"
            }
        })
        .collect();
    assert_eq!(events, ["start", "stop"], "{log}");
}

#[test]
fn an_unknown_hook_phase_is_refused() {
    let home = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let out = Command::new(env!("CARGO_BIN_EXE_kitchn"))
        .args(["hook", "sideways"])
        .env("KR_HOME", home.path())
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_ne!(out.status.code(), Some(0));
}
