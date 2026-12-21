//! A background job a cook starts: it shows in the board's data, keeps tidy
//! from closing the cook's tab while it runs, and stops with its group.

use std::process::Command;

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// The task the cook is given.
const TASK: &str = "Post the shop's catalogue";

/// Stops the job's process group whatever the test did, so no `sleep`
/// outlives it.
struct Reaper(Option<i64>);

impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .status();
        }
    }
}

/// `kitchn job list --json`.
fn jobs(k: &Kitchen) -> Vec<Value> {
    let run = k.kitchn(&["job", "list", "--json"]).ok("kitchn job list");
    serde_json::from_str::<Value>(&run.stdout)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_else(|| unreachable!("job list --json: {}", run.stdout))
}

/// The task's line in `kitchn tidy --confirm`'s output.
fn tidy_line(k: &Kitchen, id: &str) -> String {
    let run = k.kitchn(&["tidy", "--confirm"]).ok("kitchn tidy --confirm");
    run.stdout
        .lines()
        .find(|l| l.split_whitespace().nth(1) == Some(id))
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn a_job_a_cook_starts_is_on_the_board_and_keeps_its_tab_until_stopped() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": TASK, "do": [
        {"commit": "catalogue.txt"},
        {"kitchn": ["job", "start", "--name", "poster", "--log", "post.log", "--",
                    "sh", "-c", "echo posting 1/40; exec sleep 120"]},
        {"report": "done"},
        {"status": "idle"}
    ]}]));
    let (id, block, wt) = k.cook(TASK);
    let mut reaper = Reaper(None);
    let row = wait_for("the cook's job", || {
        jobs(&k)
            .into_iter()
            .find(|j| j["lastLine"] == "posting 1/40")
    });
    reaper.0 = std::fs::read_to_string(k.kr_home().join("jobs/1.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|j| j["pgid"].as_i64());
    assert_eq!(row["id"], 1);
    assert_eq!(row["owner"], id.as_str());
    assert_eq!(row["project"], "shop");
    assert_eq!(row["name"], "poster");
    assert_eq!(row["state"], "running");
    assert_eq!(row["quiet"], false);
    assert_eq!(row["log"], wt.join("post.log").display().to_string());

    // Done, and nothing else keeps it: its job does.
    k.kitchn(&["done", &id, "posted"]).ok("kitchn done");
    let line = tidy_line(&k, &id);
    assert_eq!(line, format!("keep   {id}  (its job 1 (poster) runs)"));
    assert!(k.pane(&block).is_some(), "tidy closed a tab whose job runs");

    // A preview stops nothing; --confirm ends the group.
    let preview = k.kitchn(&["job", "stop", "1"]).ok("kitchn job stop");
    assert!(
        preview.stdout.starts_with("would stop job 1 (poster)"),
        "{}",
        preview.stdout
    );
    assert_eq!(
        jobs(&k).first().map(|j| j["state"].clone()),
        Some(json!("running"))
    );
    let stop = k
        .kitchn(&["job", "stop", "1", "--confirm"])
        .ok("kitchn job stop --confirm");
    assert_eq!(stop.stdout.trim(), "stopped job 1 (poster)");
    assert_eq!(
        jobs(&k).first().map(|j| j["state"].clone()),
        Some(json!("gone"))
    );

    let line = tidy_line(&k, &id);
    assert!(line.starts_with("close"), "{line}");
    assert!(k.pane(&block).is_none());
    drop(reaper);
}
