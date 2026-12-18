//! The ask guard on a cook's real stop hook: a turn that ends by asking in
//! the terminal without `kitchn ask` is sent back once with the cook's line;
//! a turn that ran `kitchn ask` stops; with `askGuard` off nothing is sent
//! back.

use std::fs;

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// How the cook's turn ends.
const QUESTION: &str = "Tests pass.\nShould I push the branch?";

/// The line a cook is sent back with (`hook::WORKER_ASK_RULE`).
const COOK_LINE: &str = "Ask the sous-chef with kitchn ask instead of asking here, then carry on or wait for the answer.";

/// The `n` stops `task` logged, once they are all there.
fn stops_of(k: &Kitchen, task: &str, n: usize) -> Vec<Value> {
    wait_for(&format!("{n} stops from {task}"), || {
        let stops: Vec<Value> = k
            .stops()
            .into_iter()
            .filter(|s| s["task"] == task)
            .collect();
        (stops.len() >= n).then_some(stops)
    })
}

/// Whether `task` has a saved turn end.
fn turn_saved(k: &Kitchen, task: &str) -> bool {
    k.kr_home()
        .join("tasks")
        .join(task)
        .join("turn.json")
        .exists()
}

#[test]
fn a_cooks_question_in_its_terminal_is_sent_back_once() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "Show the shop's prices", "do": [
        {"stop": QUESTION},
        {"stop": QUESTION, "continuing": true},
    ]}]));
    let (id, _, _) = k.cook("Show the shop's prices on the page");

    let stops = stops_of(&k, &id, 2);
    let first: Value = serde_json::from_str(stops[0]["output"].as_str().unwrap_or_default())
        .unwrap_or_else(|e| unreachable!("the hook's answer is not JSON ({e}): {stops:?}"));
    assert_eq!(
        first,
        json!({"decision": "block", "reason": COOK_LINE}),
        "{stops:?}"
    );
    // The stop that follows is let through, and the turn is saved.
    assert_eq!(stops[1]["continuing"], true);
    assert_eq!(stops[1]["output"], "", "{stops:?}");
    assert!(turn_saved(&k, &id));
}

#[test]
fn a_turn_that_ran_kitchn_ask_is_not_sent_back() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "Show the shop's prices", "do": [
        {"kitchn": ["ask", "Push the branch?", "--option", "yes", "--option", "not yet",
                    "--recommend", "1", "--action", "decision"], "hooked": true},
        {"stop": QUESTION},
    ]}]));
    let (id, _, _) = k.cook("Show the shop's prices on the page");

    let stops = stops_of(&k, &id, 1);
    assert_eq!(stops[0]["output"], "", "{stops:?}");
    assert!(turn_saved(&k, &id));
    // The ask went through kitchn: on the board.
    assert_eq!(k.questions(&id).len(), 1);
}

#[test]
fn with_the_guard_off_a_question_is_not_sent_back() {
    let k = Kitchen::new();
    k.start();
    let config = k.kr_home().join("config.json");
    let mut settings: Value = fs::read_to_string(&config)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    settings["askGuard"] = json!(false);
    fs::write(&config, settings.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    k.agents(&json!([{"when": "Show the shop's prices", "do": [
        {"stop": QUESTION},
    ]}]));
    let (id, _, _) = k.cook("Show the shop's prices on the page");

    let stops = stops_of(&k, &id, 1);
    assert_eq!(stops[0]["output"], "", "{stops:?}");
    assert!(turn_saved(&k, &id));
}
