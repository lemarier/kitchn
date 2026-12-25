//! A planner that ended its turn and waits holds no seat: a queued cook
//! starts, `kitchn status` says what it waits for, and an order still
//! reaches it in a full house, where it takes a seat again.

use serde_json::{Value, json};

use crate::harness::{Kitchen, read_json, wait_for};

/// What `kitchn load` says of the seats: "2 of 2 agents at work".
fn seats(k: &Kitchen) -> String {
    let run = k.kitchn(&["load"]).ok("kitchn load");
    let line = run.stdout.lines().last().unwrap_or_default();
    line.split(" · ").next().unwrap_or_default().to_owned()
}

/// The planner's row of `kitchn status`, under its heading.
fn listed(k: &Kitchen, id: &str) -> (String, String) {
    let row = &k.kitchn(&["status", "--json", id]).ok("status --json");
    let waits: Value = serde_json::from_str(&row.stdout).unwrap_or_default();
    let shown = k.kitchn(&["status", id]).ok("kitchn status");
    let heading = shown
        .stdout
        .lines()
        .find(|l| !l.is_empty() && l.chars().all(char::is_uppercase))
        .unwrap_or_default()
        .to_owned();
    let what = waits[0]["waiting_for"].as_str().unwrap_or_default();
    (heading, what.to_owned())
}

#[test]
fn a_planner_that_waits_gives_its_seat_to_a_queued_cook() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Gardener brief", "do": [
            {"await": "planned"},
            {"stop": "The plan waits on you."}
        ]},
        {"when": "# Cook brief", "do": [{"status": "idle"}]}
    ]));
    // Two seats: the planner's, in the middle of its turn, and a cook's.
    k.set_cores(4);
    let run = k
        .kitchn(&["plan", "--research", "none", "Export orders as CSV"])
        .ok("kitchn plan");
    let line = run.stdout.lines().next().unwrap_or_default().to_owned();
    let mut parts = line.split('\t');
    let id = parts.next().unwrap_or_default().to_owned();
    let block = parts.next().unwrap_or_default().to_owned();
    k.settle();
    k.cook("Add a price label to the shop page");
    assert_eq!(seats(&k), "2 of 2 agents at work");
    assert_eq!(listed(&k, &id), ("WORKING".into(), String::new()));
    let run = k
        .kitchn(&["cook", "Add a footer to the shop page"])
        .ok("kitchn cook, past the limit");
    let queued = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    assert!(queued.starts_with("queued-"), "{}", run.stdout);

    // Its turn ends, with nothing of its own running: the cook starts.
    k.let_go("planned");
    wait_for("the planner's turn to end", || {
        (!k.stops().is_empty()).then_some(())
    });
    wait_for("the planner to give its seat up", || {
        (seats(&k) == "1 of 2 agents at work").then_some(())
    });
    assert_eq!(listed(&k, &id), ("WAITING".into(), "its next order".into()));
    let entry = k.kr_home().join("queue").join(format!("{queued}.json"));
    wait_for("the queued cook to start", || {
        k.kitchn(&["load", "--confirm"]).ok("kitchn load --confirm");
        (read_json(&entry)["state"] == "started").then_some(())
    });
    k.settle();
    assert_eq!(seats(&k), "2 of 2 agents at work");

    // The house is full: an order still reaches it, and takes a seat.
    k.kitchn(&["tell", &id, "Split the export in two"])
        .ok("kitchn tell");
    let input = k.pane(&block).map(|p| p.input()).unwrap_or_default();
    assert!(input.contains("Split the export in two"), "{input}");
    assert_eq!(seats(&k), "3 of 2 agents at work");
    assert_eq!(listed(&k, &id), ("WORKING".into(), String::new()));
}

#[test]
fn a_planner_whose_job_runs_keeps_its_seat() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "# Gardener brief", "do": [{"stop": "Measuring."}]}]));
    let run = k
        .kitchn(&["plan", "--research", "none", "Export orders as CSV"])
        .ok("kitchn plan");
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    wait_for("the planner to give its seat up", || {
        seats(&k).starts_with("0 of ").then_some(())
    });
    let job = [
        "job", "start", "--name", "measure", "--log", "m.log", "--", "sleep", "600",
    ];
    k.kitchn_as(&id, &job).ok("kitchn job start");
    assert!(seats(&k).starts_with("1 of "), "{}", seats(&k));
    assert_eq!(listed(&k, &id), ("WORKING".into(), String::new()));
    k.kitchn_as(&id, &["job", "stop", "1", "--confirm"])
        .ok("kitchn job stop");
    wait_for("the planner to wait again", || {
        seats(&k).starts_with("0 of ").then_some(())
    });
}
