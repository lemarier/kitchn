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

/// The task whose cook watches an import it did not start.
const WATCH_TASK: &str = "Import the shop's catalogue";

#[test]
fn a_watched_job_says_how_far_it_got_and_that_it_ended() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": WATCH_TASK, "do": [
        {"report": "done"},
        {"status": "idle"}
    ]}]));
    let (id, _block, wt) = k.cook(WATCH_TASK);
    let log = wt.join("import.log");
    let go = wt.join("go");
    // An import that counts what it does, then ends with a DONE line
    // once the test lets it: its exit code is never captured.
    let script = format!(
        "echo 'imported 1/2'; while [ ! -e '{}' ]; do sleep 0.05; done; echo 'imported 2/2'; echo DONE",
        go.display()
    );
    let out = std::fs::File::create(&log).unwrap_or_else(|e| unreachable!("{e}"));
    // In a group of its own, so the reaper kills it and never the test.
    let mut child = std::os::unix::process::CommandExt::process_group(
        Command::new("sh")
            .args(["-c", &script])
            .current_dir(&wt)
            .stdout(out),
        0,
    )
    .spawn()
    .unwrap_or_else(|e| unreachable!("{e}"));
    let _reaper = Reaper(Some(i64::from(child.id())));
    let pid = child.id().to_string();
    let log_arg = log.display().to_string();
    let add = |pattern: &str| {
        k.kitchn(&[
            "job",
            "add",
            &pid,
            "--task",
            &id,
            "--log",
            &log_arg,
            "--done-pattern",
            "^DONE$",
            "--progress-pattern",
            pattern,
        ])
    };
    // A pattern that cannot say a count is refused when given.
    let refused = add("imported");
    assert_ne!(refused.code, Some(0), "{}", refused.stdout);
    assert!(refused.stderr.contains("has 0"), "{}", refused.stderr);
    add(r"imported (\d+)/(\d+)").ok("kitchn job add");
    let row = wait_for("the import's progress", || {
        jobs(&k).into_iter().find(|j| j["progress"]["done"] == 1)
    });
    assert_eq!(row["state"], "running");
    assert_eq!(row["progress"]["total"], 2);

    std::fs::write(&go, "").unwrap_or_else(|e| unreachable!("{e}"));
    let _ = child.wait();
    let row = wait_for("the import to end", || {
        jobs(&k).into_iter().find(|j| j["state"] != "running")
    });
    assert_eq!(row["state"], "ended", "{row}");
    assert_eq!(row["exit"], Value::Null);
    assert_eq!(row["progress"]["done"], 2);
    let list = k.kitchn(&["job", "list"]).ok("kitchn job list");
    assert!(list.stdout.contains("  ended  "), "{}", list.stdout);
}
