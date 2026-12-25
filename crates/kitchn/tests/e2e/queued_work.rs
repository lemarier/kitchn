//! Work a full house queues: `kitchn cancel` drops it before it starts, and
//! `kitchn fix` on a cook idle at its prompt gives it the round instead of
//! queueing a fresh agent.

use serde_json::{Value, json};

use crate::harness::{Kitchen, Run, read_json, wait_for};

/// The cook's task.
const TASK: &str = "Show the opening hours";

/// What the inspector finds.
const FINDING: &str = "hours.txt leaves out the holidays";

/// A kitchen whose cook reported and waits at its prompt, on a machine now
/// loaded: the cook's id and pane.
fn idle_cook_in_a_full_house() -> (Kitchen, String, String) {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Inspector brief", "do": [
            {"result": format!("Verdict: revise\nFindings:\n1. [medium] {FINDING}")}
        ]},
        {"when": TASK, "do": [
            {"commit": "hours.txt"}, {"report": "done"}, {"status": "idle"}
        ]}
    ]));
    let (id, block, _) = k.cook(TASK);
    reported(&k, &id);
    k.set_load("load 3");
    (k, id, block)
}

/// Waits until task `id` is done.
fn reported(k: &Kitchen, id: &str) {
    wait_for(&format!("{id} to report"), || {
        let run = k.kitchn(&["status", "--json"]);
        let rows: Value = serde_json::from_str(&run.stdout).ok()?;
        rows.as_array()?
            .iter()
            .any(|r| r["id"] == id && r["state"] == "done")
            .then_some(())
    });
}

/// The id a queued command printed.
fn queued_id(run: &Run) -> String {
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    assert!(id.starts_with("queued-"), "{}", run.stdout);
    id
}

/// What was typed into the pane `block`.
fn typed(k: &Kitchen, block: &str) -> String {
    k.pane(block).map(|p| p.input()).unwrap_or_default()
}

#[test]
fn a_fix_in_a_full_house_goes_to_the_idle_cook() {
    let (k, id, block) = idle_cook_in_a_full_house();
    let run = k
        .kitchn(&["fix", &id, "--note", "Say the days too."])
        .ok("kitchn fix, full house");
    assert!(!run.stdout.contains("queued-"), "{}", run.stdout);

    let brief = k.kr_home().join("tasks").join(&id).join("fix-round1.md");
    let line = typed(&k, &block);
    assert_eq!(line.lines().count(), 1, "one line: {line:?}");
    assert!(
        line.starts_with("Order from the sous-chef: fix round 1")
            && line.contains(&brief.display().to_string()),
        "{line}"
    );
    let text = std::fs::read_to_string(&brief).unwrap_or_default();
    assert!(text.contains("Say the days too."), "{text}");
    assert!(!text.contains("You are a fresh agent"), "{text}");

    // The same pane keeps the branch, on a round of its own.
    assert!(k.panes_labelled("fix #").is_empty(), "no fresh agent");
    let task = k.task(&id);
    assert_eq!(task["block"], block.as_str());
    assert_eq!(task["fix_round"], "1");
    assert!(task["fix_claim"].is_null(), "{task}");
    let status = k.kitchn(&["status"]).ok("kitchn status");
    assert!(
        !status.stdout.contains("waiting for room"),
        "{}",
        status.stdout
    );
    // At work on it: a second fix is not given on top.
    let again = k.kitchn(&["fix", &id, "--note", "And the holidays."]);
    assert_eq!(typed(&k, &block), line, "{}", again.stdout);
}

#[test]
fn an_inspections_findings_reach_the_idle_cook_in_a_full_house() {
    let (k, id, block) = idle_cook_in_a_full_house();
    k.set_load("idle");
    let run = k.kitchn(&["inspect", &id]).ok("kitchn inspect");
    let inspection = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    reported(&k, &inspection);
    k.settle();
    k.set_load("load 3");
    let agents = k.agent_runs().len();
    let before = typed(&k, &block);

    let run = k.kitchn(&["fix", &id]).ok("kitchn fix, full house");
    assert!(!run.stdout.contains("queued-"), "{}", run.stdout);
    let brief = k.kr_home().join("tasks").join(&id).join("fix-round1.md");
    let input = typed(&k, &block);
    let line = input.strip_prefix(&before).unwrap_or_default();
    assert!(
        line.starts_with("Order from the sous-chef: fix round 1")
            && line.contains(&brief.display().to_string()),
        "{input}"
    );
    let text = std::fs::read_to_string(&brief).unwrap_or_default();
    assert!(
        text.contains(&format!("### From {inspection}")) && text.contains(FINDING),
        "{text}"
    );
    assert_eq!(k.agent_runs().len(), agents, "no new agent");
    let waiting = std::fs::read_dir(k.kr_home().join("queue"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|f| f.path().extension().is_some_and(|e| e == "json"))
        .filter(|f| read_json(&f.path())["state"] == "waiting")
        .count();
    assert_eq!(waiting, 0, "nothing queued");
}

#[test]
fn a_fix_for_another_agent_waits_for_room() {
    let (k, id, block) = idle_cook_in_a_full_house();
    let run = k
        .kitchn(&["fix", &id, "--agent", "codex", "--note", "Say the days."])
        .ok("kitchn fix --agent codex");
    queued_id(&run);
    assert_eq!(typed(&k, &block), "");
    assert!(k.task(&id)["fix_round"].is_null());
}

#[test]
fn a_fix_rex_refuses_to_type_leaves_the_cook_as_it_was() {
    let (k, id, block) = idle_cook_in_a_full_house();
    k.refuse("send -s");
    let run = k.kitchn(&["fix", &id, "--note", "Say the days too."]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    let task = k.task(&id);
    assert!(
        task["fix_round"].is_null() && task["fix_claim"].is_null(),
        "{task}"
    );

    // Still done, so the same command works once Rex answers.
    k.refuse("no such call");
    k.kitchn(&["fix", &id, "--note", "Say the days too."])
        .ok("kitchn fix, once Rex types");
    assert!(typed(&k, &block).contains("fix round 1"));
}

#[test]
fn a_cancelled_command_never_starts() {
    let (k, id, _) = idle_cook_in_a_full_house();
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
