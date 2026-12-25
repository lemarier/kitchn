//! The machine's load: a loaded machine queues new cooks, the owner's
//! `--now` starts one anyway, a worker can neither jump the queue nor pause
//! a cook, and the queued cook starts by itself once the load falls. A small
//! machine with all its agents at work queues the next cook.

use std::fs;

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
    let task = start_queued(&k, &qid);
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

/// Runs the watcher's minute until the queued cook `qid` has started (the
/// next minutes settle it once its command has ended), and returns its task.
fn start_queued(k: &Kitchen, qid: &str) -> String {
    let entry = k.kr_home().join("queue").join(format!("{qid}.json"));
    wait_for(&format!("{qid} to start its cook"), || {
        k.kitchn(&["load", "--confirm"]).ok("kitchn load --confirm");
        let e: Value = read_json(&entry);
        assert_ne!(e["state"], "failed", "{e}");
        (e["state"] == "started")
            .then(|| e["task"].as_str().map(str::to_owned))
            .flatten()
    })
}

#[test]
fn a_queued_cook_keeps_the_task_its_file_held() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "# Cook brief", "do": [{"status": "idle"}]}]));
    k.set_load("load 3");
    let queue = |name: &str, text: &str| {
        let file = k.root().join(name);
        fs::write(&file, text).unwrap_or_else(|e| unreachable!("{e}"));
        let run = k
            .kitchn(&["cook", "--from", &file.display().to_string()])
            .ok("kitchn cook --from, loaded");
        let qid = run.stdout.split('\t').next().unwrap_or_default().to_owned();
        assert!(qid.starts_with("queued-"), "{}", run.stdout);
        (file, qid)
    };
    let (gone, gone_id) = queue("gone.md", "Add a price label\n\nIn euros, as typed.\n");
    let (edited, edited_id) = queue("edited.md", "Add a footer\n\nWith the opening hours.\n");

    // While they wait, one file goes and the other changes.
    fs::remove_file(&gone).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(&edited, "Drop the footer\n").unwrap_or_else(|e| unreachable!("{e}"));

    k.set_load("idle");
    let brief = k.brief_of(&start_queued(&k, &gone_id));
    assert!(brief.contains("In euros, as typed."), "{brief}");
    let brief = k.brief_of(&start_queued(&k, &edited_id));
    assert!(brief.contains("With the opening hours."), "{brief}");
    assert!(!brief.contains("Drop the footer"), "{brief}");
    k.settle();

    // Started at once, it works from the file too.
    let file = k.root().join("now.md");
    fs::write(&file, "Add a banner\n\nIn blue.\n").unwrap_or_else(|e| unreachable!("{e}"));
    let run = k
        .kitchn(&["cook", "--now", "--from", &file.display().to_string()])
        .ok("kitchn cook --now --from");
    let task = run
        .stdout
        .lines()
        .find(|l| l.split('\t').count() == 3)
        .and_then(|l| l.split('\t').next())
        .unwrap_or_else(|| unreachable!("no task line in {}", run.stdout));
    let brief = k.brief_of(task);
    assert!(brief.contains("In blue."), "{brief}");
    k.settle();
}

#[test]
fn a_task_file_that_cannot_be_used_is_refused_when_it_is_queued() {
    let k = Kitchen::new();
    k.start();
    k.set_load("load 3");
    let file = k.root().join("task.md");
    let path = file.display().to_string();
    let refused = |why: &str| {
        let run = k.kitchn(&["cook", "--from", &path]);
        assert_ne!(run.code, Some(0), "{}", run.stdout);
        assert!(run.stderr.contains(why), "{}", run.stderr);
        let status = k.kitchn(&["status"]).ok("kitchn status");
        assert!(
            !status.stdout.contains("waiting for room"),
            "{}",
            status.stdout
        );
    };
    refused("cannot read the task from");
    fs::write(&file, " \n").unwrap_or_else(|e| unreachable!("{e}"));
    refused("say what to cook");
    fs::write(&file, [0xff, 0xfe]).unwrap_or_else(|e| unreachable!("{e}"));
    refused("cannot read the task from");
}

/// The house's recorded readings (`load.json`).
fn history(k: &Kitchen) -> Value {
    read_json(&k.kr_home().join("load.json"))
}

fn write_history(k: &Kitchen, history: &Value) {
    let path = k.kr_home().join("load.json");
    fs::write(&path, history.to_string())
        .unwrap_or_else(|e| unreachable!("writing {}: {e}", path.display()));
}

/// One of the watcher's minutes.
fn minute(k: &Kitchen) {
    k.kitchn(&["load", "--confirm"]).ok("kitchn load --confirm");
}

#[test]
fn a_cook_paused_for_load_resumes_before_queued_work_starts() {
    let k = Kitchen::new();
    k.start();
    // Its turn ended, with work still under way in its pane.
    k.agents(&json!([{"when": JUMPS, "do": [
        {"status": "working"},
        {"stop": "The footer builds."},
        {"await": "never"}
    ]}]));
    let (id, _, _) = k.cook(JUMPS);
    wait_for("the cook's turn to end", || {
        (!k.stops().is_empty()).then_some(())
    });
    let session = k.kr_home().join("tasks").join(&id).join("session.id");
    fs::write(&session, "6f0c2a52-3f0e-4c4b-9d0a-3f1d2c7b8a90")
        .unwrap_or_else(|e| unreachable!("writing {}: {e}", session.display()));

    // Loaded for longer than slowing builds may take: the cook is paused.
    k.set_load("load 3");
    minute(&k);
    let mut over = history(&k);
    let newest = over["samples"][0].clone();
    let at = newest["at"].as_u64().unwrap_or_default();
    let samples: Vec<Value> = (0..10)
        .rev()
        .map(|ago| {
            let mut s = newest.clone();
            s["at"] = json!(at - ago * 60);
            s
        })
        .collect();
    over["samples"] = json!(samples);
    wait_for("the cook to be paused", || {
        write_history(&k, &over);
        minute(&k);
        (!k.task(&id)["paused"].is_null()).then_some(())
    });

    // The load dips, not yet calm: there is room, but the paused cook is
    // first, for a new command and in the watcher's minute.
    k.set_load("load 1.4");
    minute(&k);
    let run = k.kitchn(&["cook", QUEUED]).ok("kitchn cook, one paused");
    assert!(
        run.stdout.starts_with("queued-")
            && run
                .stdout
                .contains("waiting for room: 1 paused cook resumes first"),
        "{}",
        run.stdout
    );
    let qid = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    let entry = k.kr_home().join("queue").join(format!("{qid}.json"));
    minute(&k);
    assert_eq!(read_json(&entry)["state"], "waiting");
    assert!(!k.task(&id)["paused"].is_null(), "not calm yet");

    // Calm: the paused cook resumes, and the queue still waits out the
    // minutes after the pause.
    k.set_load("idle");
    minute(&k);
    assert!(k.task(&id)["paused"].is_null(), "resumed");
    let waits = read_json(&entry);
    assert_eq!(waits["state"], "waiting");
    assert_eq!(waits["why"], "a cook was just paused for load");

    // Those minutes pass: the queued cook starts.
    let mut later = history(&k);
    let paused_at = later["pausedAt"].as_u64().unwrap_or_default();
    assert!(paused_at >= at, "{later}");
    later["pausedAt"] = json!(paused_at - 3600);
    write_history(&k, &later);
    wait_for(&format!("{qid} to start its cook"), || {
        minute(&k);
        (read_json(&entry)["state"] == "started").then_some(())
    });
    k.settle();
}

#[test]
fn a_pause_nobody_reads_waits_for_the_checkpoint_and_pauses() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": JUMPS, "do": [
        {"status": "working"},
        {"await": "checkpoint"},
        {"stop": "The footer is committed."},
        {"await": "never"}
    ]}]));
    let (id, block, _) = k.cook(JUMPS);
    let session = k.kr_home().join("tasks").join(&id).join("session.id");
    fs::write(&session, "6f0c2a52-3f0e-4c4b-9d0a-3f1d2c7b8a90")
        .unwrap_or_else(|e| unreachable!("writing {}: {e}", session.display()));

    let code = std::thread::scope(|s| {
        let pausing = s.spawn(|| k.kitchn_unread(&["pause", &id]));
        // Recorded once typed: the turn that ends after it is the boundary.
        wait_for("the checkpoint order", || {
            (!k.task(&id)["pause_asked"].is_null()).then_some(())
        });
        k.let_go("checkpoint");
        pausing.join().unwrap_or_else(|_| unreachable!("the pause"))
    });
    assert_eq!(code, Some(0));
    assert!(!k.task(&id)["paused"].is_null(), "{}", k.task(&id));
    assert!(k.pane(&block).is_none(), "its tab closed");
}
