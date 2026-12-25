//! Work a full house queues: `kitchn cancel` drops it before it starts.

use serde_json::{Value, json};

use crate::harness::{Kitchen, Run, read_json, wait_for};

/// The cook's task.
const TASK: &str = "Show the opening hours";

/// A kitchen whose cook reported and waits at its prompt, on a machine now
/// loaded: the cook's id.
fn idle_cook_in_a_full_house() -> (Kitchen, String) {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": TASK, "do": [
            {"commit": "hours.txt"}, {"report": "done"}, {"status": "idle"}
        ]}
    ]));
    let (id, _, _) = k.cook(TASK);
    wait_for("the cook to report", || {
        let run = k.kitchn(&["status", "--json"]);
        let rows: Value = serde_json::from_str(&run.stdout).ok()?;
        rows.as_array()?
            .iter()
            .any(|r| r["id"] == id.as_str() && r["state"] == "done")
            .then_some(())
    });
    k.set_load("load 3");
    (k, id)
}

/// The id a queued command printed.
fn queued_id(run: &Run) -> String {
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    assert!(id.starts_with("queued-"), "{}", run.stdout);
    id
}

#[test]
fn a_cancelled_command_never_starts() {
    let (k, id) = idle_cook_in_a_full_house();
    let run = k
        .kitchn(&["cook", "Add a price label"])
        .ok("kitchn cook, full house");
    let qid = queued_id(&run);

    let refused = k.kitchn_as(&id, &["cancel", &qid]);
    assert_ne!(refused.code, Some(0), "{}", refused.stdout);
    assert!(
        refused
            .stderr
            .contains("kitchn cancel is for the owner and the sous-chef"),
        "{}",
        refused.stderr
    );

    let run = k.kitchn(&["cancel", &qid]).ok("kitchn cancel");
    assert!(
        run.stdout.contains(&qid) && run.stdout.contains("cook Add a price label"),
        "says what it dropped: {}",
        run.stdout
    );
    let status = k.kitchn(&["status"]).ok("kitchn status");
    assert!(
        !status.stdout.contains("waiting for room"),
        "{}",
        status.stdout
    );

    // Room again: the watcher's minute has nothing to start.
    k.set_load("idle");
    k.kitchn(&["load", "--confirm"]).ok("kitchn load --confirm");
    k.settle();
    let entry = read_json(&k.kr_home().join("queue").join(format!("{qid}.json")));
    assert_eq!(entry["state"], "cancelled");
    let runs = k.agent_runs();
    let tasks: Vec<&str> = runs.iter().filter_map(|r| r["task"].as_str()).collect();
    assert!(
        tasks.contains(&id.as_str()),
        "the first cook ran: {tasks:?}"
    );
    assert!(
        !runs
            .iter()
            .any(|r| r.to_string().contains("Add a price label")),
        "the cancelled cook ran: {tasks:?}"
    );
    let waited = k.kitchn(&["wait", &qid]);
    assert!(waited.stderr.contains("was cancelled"), "{}", waited.stderr);
    let twice = k.kitchn(&["cancel", &qid]);
    assert_ne!(twice.code, Some(0), "{}", twice.stdout);
}
