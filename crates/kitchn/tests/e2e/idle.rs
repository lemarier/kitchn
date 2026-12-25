//! The heartbeat tells the sous-chef about an idle cook, but not about one
//! that has started a turn since its last ended, nor for the minutes one
//! spent in `kitchn wait-proc`, nor one whose questions or run log cannot be
//! read.

use std::fs;
use std::path::PathBuf;

use serde_json::json;

use crate::harness::{Kitchen, read_json};

/// The task the cook is given.
const TASK: &str = "Count the shop's stock";

/// What the heartbeat would say of an idle cook.
const TOLD: &str = "would tell the sous-chef: kitchn heartbeat:";

/// A kitchen whose cook ended its last turn long ago, with its id and its
/// record's folder.
fn long_idle() -> (Kitchen, String, PathBuf) {
    let k = Kitchen::new();
    k.start();
    // Only the test starts turns.
    k.no_turns();
    k.agents(&json!([{"when": TASK, "do": [{"status": "idle"}]}]));
    let (id, ..) = k.cook(TASK);
    let dir = k.kr_home().join("tasks").join(&id);
    write(&dir, "prompt.at", "2026-01-01T00:00:00.000Z");
    write(
        &dir,
        "turn.json",
        &json!({"at": "2026-01-01T00:01:00.000Z", "message": "Counted."}).to_string(),
    );
    (k, id, dir)
}

fn write(dir: &std::path::Path, file: &str, text: &str) {
    fs::write(dir.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
}

/// Whether the heartbeat would tell the sous-chef the cook is idle.
fn told(k: &Kitchen) -> bool {
    let run = k.kitchn(&["heartbeat"]).ok("kitchn heartbeat");
    run.stdout.contains(TOLD)
}

#[test]
fn a_cook_that_started_a_turn_since_its_last_is_not_idle() {
    let (k, _id, dir) = long_idle();
    assert!(told(&k), "idle since its last turn");
    write(&dir, "prompt.at", "2026-01-01T00:01:00.001Z");
    assert!(!told(&k), "a turn runs");
}

#[test]
fn a_cook_is_idle_from_the_end_of_its_wait_not_from_its_last_turn() {
    let (k, id, dir) = long_idle();
    assert!(told(&k), "idle since its last turn");
    k.kitchn_as(
        &id,
        &[
            "job",
            "start",
            "--name",
            "stock",
            "--log",
            "stock.log",
            "--",
            "true",
        ],
    )
    .ok("kitchn job start");
    let pid = read_json(&k.kr_home().join("jobs/1.json"))["pid"].to_string();
    k.kitchn_as(&id, &["wait-proc", &pid])
        .ok("kitchn wait-proc");
    assert!(!told(&k), "its wait has only just ended");
    // The wait ended long ago too: idle again.
    write(&dir, "waited.at", "2026-01-01T00:30:00.000Z");
    assert!(told(&k), "idle since its wait");
}

#[test]
fn a_cook_whose_questions_or_run_log_cannot_be_read_is_not_called_idle() {
    let (k, _id, dir) = long_idle();
    for file in ["questions.jsonl", "runs.jsonl"] {
        let path = dir.join(file);
        let before = fs::read(&path).ok();
        fs::write(&path, "{torn\n").unwrap_or_else(|e| unreachable!("{e}"));
        let run = k.kitchn(&["heartbeat"]).ok("kitchn heartbeat");
        assert!(!run.stdout.contains(TOLD), "{file}: {}", run.stdout);
        assert!(
            run.stderr.contains("not called idle: its "),
            "{file}: {}",
            run.stderr
        );
        // Written long ago, the broken line holds nothing back.
        fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(std::time::SystemTime::UNIX_EPOCH))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(told(&k), "{file}");
        match before {
            Some(bytes) => fs::write(&path, bytes),
            None => fs::remove_file(&path),
        }
        .unwrap_or_else(|e| unreachable!("{e}"));
    }
}
