//! A cook's own subagents: a subagent's start, commands and stop land in
//! the task's run log under its id, and a subagent's question is never sent
//! back by the ask guard (it goes to its parent, not the owner).

use std::fs;

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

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
}
