//! The machine's load: a loaded machine queues new cooks, the owner's
//! `--now` starts one anyway, a worker can neither jump the queue nor pause
//! a cook, and the queued cook starts by itself once the load falls. A small
//! machine with all its agents at work queues the next cook.

use serde_json::{Value, json};

use crate::harness::{Kitchen, read_json, wait_for};

/// Queued while the machine is loaded.
const QUEUED: &str = "Add a price label to the shop page";
/// Started with --now while it is.
const JUMPS: &str = "Add a footer to the shop page";

#[test]
fn a_loaded_machine_queues_cooks_and_starts_them_once_it_calms() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "# Cook brief", "do": [{"status": "idle"}]}]));
    k.set_load("load 3");

    // Over the threshold: the cook waits, and says why.
    let run = k.kitchn(&["cook", QUEUED]).ok("kitchn cook, loaded");
    let line = run.stdout.lines().next().unwrap_or_default().to_owned();
    let qid = line.split('\t').next().unwrap_or_default().to_owned();
    assert!(qid.starts_with("queued-"), "{}", run.stdout);
    assert!(
        line.contains("waiting for room: load 3.00 per core, over 1.50"),
        "{line}"
    );
    let status = k.kitchn(&["status"]).ok("kitchn status");
    assert!(
        status.stdout.contains("1 waiting for room"),
        "{}",
        status.stdout
    );

    // The owner's --now starts one anyway.
    let run = k.kitchn(&["cook", "--now", JUMPS]).ok("kitchn cook --now");
    let started = run
        .stdout
        .lines()
        .find(|l| l.split('\t').count() == 3)
        .unwrap_or_else(|| unreachable!("no task line in {}", run.stdout));
    let id = started.split('\t').next().unwrap_or_default().to_owned();
    k.settle();

    // A worker can neither jump the queue nor pause a cook.
    let refused = k.kitchn_as(&id, &["cook", "--now", "Add a banner"]);
    assert_ne!(refused.code, Some(0), "{}", refused.stdout);
    assert!(
        refused
            .stderr
            .contains("--now is for the owner and the sous-chef"),
        "{}",
        refused.stderr
    );
    let refused = k.kitchn_as(&id, &["pause", &id]);
    assert_ne!(refused.code, Some(0), "{}", refused.stdout);
    assert!(
        refused
            .stderr
            .contains("kitchn pause is for the owner and the sous-chef"),
        "{}",
        refused.stderr
    );

    // The load falls: the watcher's minute starts the queued cook.
    k.set_load("idle");
    k.kitchn(&["load", "--confirm"]).ok("kitchn load --confirm");
    let entry = k.kr_home().join("queue").join(format!("{qid}.json"));
    let task = wait_for(&format!("{qid} to start its cook"), || {
        // The next minutes settle it once its command has ended.
        k.kitchn(&["load", "--confirm"]).ok("kitchn load --confirm");
        let e: Value = read_json(&entry);
        (e["state"] == "started")
            .then(|| e["task"].as_str().map(str::to_owned))
            .flatten()
    });
    k.settle();
    assert_eq!(k.task(&task)["role"], "cook");
    let status = k.kitchn(&["status"]).ok("kitchn status");
    assert!(
        !status.stdout.contains("waiting for room"),
        "{}",
        status.stdout
    );
}

#[test]
fn a_small_machine_queues_the_cook_past_its_limit() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "# Cook brief", "do": [{"status": "idle"}]}]));
    k.set_cores(4);
    k.cook("Add a price label to the shop page");
    k.cook("Add a footer to the shop page");

    let run = k
        .kitchn(&["cook", "Add a banner to the shop page"])
        .ok("kitchn cook, past the limit");
    assert!(run.stdout.starts_with("queued-"), "{}", run.stdout);
    assert!(
        run.stdout
            .contains("waiting for room: 2 of 2 agents at work"),
        "{}",
        run.stdout
    );
}
