//! A cook's own subagents: each station's cap reaches the agent (Claude's
//! environment, Codex's flag), a subagent's start, commands and stop land
//! in the task's run log under its id, and a subagent's question is never
//! sent back by the ask guard (it goes to its parent, not the owner).

use std::fs;

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// Merges `extra` into the kitchen's settings.
fn set(k: &Kitchen, extra: &Value) {
    let config = k.kr_home().join("config.json");
    let mut settings: Value = fs::read_to_string(&config)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    for (key, value) in extra.as_object().into_iter().flatten() {
        settings[key] = value.clone();
    }
    fs::write(&config, settings.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
}

/// The cook's run of its agent, once it is logged: the agent starts in its
/// pane after `kitchn` returns.
fn cook_run(k: &Kitchen, id: &str) -> Value {
    wait_for(&format!("{id}'s agent"), || {
        k.agent_runs()
            .into_iter()
            .find(|r| r["task"] == id && r["mode"] == "interactive")
    })
}

#[test]
fn a_cooks_subagent_is_logged_under_its_id_and_its_question_not_sent_back() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "Show the shop's prices", "do": [
        {"subagent": "a4d2323b5bcbeaf6b", "kind": "Explore",
         "command": "grep -rn price src", "last": "Found it. Should I push?"},
        {"stop": "Prices shown."},
    ]}]));
    let (id, _, _) = k.cook("Show the shop's prices on the page");

    let subs = wait_for("the subagent's hooks", || {
        let s = k.subagents();
        (!s.is_empty()).then_some(s)
    });
    // No hook answered: the subagent-stop is not guarded.
    assert_eq!(subs[0]["outputs"], json!(["", "", "", ""]), "{subs:?}");
    wait_for("the cook's turn end", || {
        (!k.stops().is_empty()).then_some(())
    });

    let log: Vec<Value> =
        fs::read_to_string(k.kr_home().join("tasks").join(&id).join("runs.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
    let events: Vec<(&str, &str)> = log
        .iter()
        .map(|e| {
            (
                e["event"].as_str().unwrap_or_default(),
                e["subagent"]
                    .as_str()
                    .or(e["id"].as_str())
                    .unwrap_or_default(),
            )
        })
        .filter(|(event, _)| event.starts_with("subagent") || *event == "start")
        .collect();
    assert_eq!(
        events,
        [
            ("subagent-start", "a4d2323b5bcbeaf6b"),
            ("start", "a4d2323b5bcbeaf6b"),
            ("subagent-stop", "a4d2323b5bcbeaf6b"),
        ],
        "{log:?}"
    );
    // The main agent's turn ended with its own message, not the subagent's.
    let turn: Value = fs::read_to_string(k.kr_home().join("tasks").join(&id).join("turn.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    assert_eq!(turn["message"], "Prices shown.");
    // kitchn's default cap reached the agent, and the brief says when to fan out.
    let run = cook_run(&k, &id);
    assert_eq!(run["subagent_cap"], "3");
    assert!(
        run["brief"]
            .as_str()
            .is_some_and(|b| b.contains("At most 3 subagents at once")),
        "{run}"
    );
}

#[test]
fn each_stations_cap_reaches_its_agent_claude_by_environment_codex_by_flag() {
    let k = Kitchen::new();
    k.start();
    set(
        &k,
        &json!({"stations": {"cook": {"agent": "codex", "subagentCap": 2}}}),
    );
    let (id, _, _) = k.cook("Show the shop's prices on the page");
    let run = cook_run(&k, &id);
    assert_eq!(run["agent"], "codex", "{run}");
    let argv: Vec<&str> = run["argv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let at = argv
        .iter()
        .position(|a| *a == "agents.max_concurrent_threads_per_session=2");
    assert!(
        at.is_some_and(|i| argv.get(i - 1) == Some(&"-c")),
        "{argv:?}"
    );
    // Codex's hooks include the subagent pair.
    assert!(
        argv.iter().any(|a| a.starts_with("hooks.SubagentStop=")),
        "{argv:?}"
    );
    assert_eq!(run["subagent_cap"], "2");

    let k = Kitchen::new();
    k.start();
    set(&k, &json!({"stations": {"cook": {"subagentCap": 5}}}));
    let (id, _, _) = k.cook("Show the shop's prices on the page");
    let run = cook_run(&k, &id);
    assert_eq!(run["agent"], "claude", "{run}");
    assert_eq!(run["subagent_cap"], "5");
    let settings = run["argv"][1].as_str().unwrap_or_default();
    assert!(settings.contains("subagent-stop"), "{settings}");
}
