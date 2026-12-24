//! A background job a cook starts: it shows in the board's data, keeps tidy
//! from closing the cook's tab while it runs, and stops with its group. And
//! the to-dos: the owner's, which a cook proposes rather than adds, and the
//! sous-chef's own.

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

/// The block of cook `id`'s jobs pane, as its record names it.
fn jobs_block(k: &Kitchen, id: &str) -> Option<String> {
    k.task(id)["jobs_block"].as_str().map(str::to_owned)
}

#[test]
fn a_cook_s_jobs_show_in_a_pane_beside_it_that_closes_with_it() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": TASK, "do": [
        {"commit": "catalogue.txt"},
        {"kitchn": ["job", "start", "--name", "poster", "--log", "post.log", "--",
                    "sh", "-c", "echo posting 1/2; echo posting 2/2"]},
        {"report": "done"},
        {"status": "idle"}
    ]}]));
    let (id, block, wt) = k.cook(TASK);
    let beside = jobs_block(&k, &id).unwrap_or_else(|| unreachable!("no jobs pane"));
    let split = k
        .rex_calls()
        .into_iter()
        .find(|c| c.first().is_some_and(|w| w == "split") && c.contains(&format!("jobs: {id}")))
        .unwrap_or_else(|| unreachable!("no split for the jobs pane"));
    assert!(split.windows(2).any(|w| w == ["-b", block.as_str()]));
    assert!(split.windows(2).any(|w| w == ["--split", "right"]));

    // The job the cook ran at once shows, over or not when the pane first
    // looked; so does one started now.
    let pane = k
        .pane(&beside)
        .unwrap_or_else(|| unreachable!("no pane {beside}"));
    wait_for("the cook's first job in the pane", || {
        let shown = pane.drawn();
        (shown.contains("·poster──posting1/2posting2/2") && shown.contains("·posterended:exit0"))
            .then_some(())
    });
    let log = wt.join("second.log").display().to_string();
    let words = ["job", "start", "--name", "second", "--log", &log, "--"];
    k.kitchn_as(
        &id,
        &[&words[..], &["sh", "-c", "echo again; exit 3"]].concat(),
    )
    .ok("kitchn job start");
    wait_for("the second job's output in the pane", || {
        let shown = pane.drawn();
        (shown.contains("·second──again") && shown.contains("·secondfailed:exit3")).then_some(())
    });

    // Closed by hand, the cook's pane leaves it; the watcher's sweep does not.
    k.close_pane(&block);
    assert!(k.pane(&beside).is_some());
    k.kitchn(&["job", "sweep", "--confirm"])
        .ok("kitchn job sweep");
    assert!(k.pane(&beside).is_none());
    assert_eq!(jobs_block(&k, &id), None);

    // A reopened cook has one again, and tidy closes both.
    k.kitchn(&["reopen", &id]).ok("kitchn reopen");
    let again = jobs_block(&k, &id).unwrap_or_else(|| unreachable!("no jobs pane"));
    assert!(k.pane(&again).is_some());
    k.kitchn(&["done", &id, "posted"]).ok("kitchn done");
    let line = tidy_line(&k, &id);
    assert!(line.starts_with("close"), "{line}");
    assert!(k.pane(&again).is_none());
}

#[test]
fn a_jobs_pane_left_behind_closes_even_when_the_jobs_cannot_be_read() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": TASK, "do": [{"report": "done"}, {"status": "idle"}]}]));
    let (id, block, _wt) = k.cook(TASK);
    let beside = jobs_block(&k, &id).unwrap_or_else(|| unreachable!("no jobs pane"));
    k.close_pane(&block);
    // A file where the jobs folder belongs: it cannot be listed.
    std::fs::write(k.kr_home().join("jobs"), "").unwrap_or_else(|e| unreachable!("{e}"));
    let sweep = k.kitchn(&["job", "sweep", "--confirm"]);
    assert_ne!(sweep.code, Some(0), "the failure is still said");
    assert!(sweep.stderr.contains("listing"), "{}", sweep.stderr);
    assert!(k.pane(&beside).is_none());
    assert_eq!(jobs_block(&k, &id), None);
}

#[test]
fn a_cook_starts_without_its_jobs_pane_when_rex_refuses_it() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": TASK, "do": [{"report": "done"}, {"status": "idle"}]}]));
    k.refuse("split");
    let (id, block, _wt) = k.cook(TASK);
    assert!(k.pane(&block).is_some());
    assert_eq!(jobs_block(&k, &id), None);
    let peek = k.kitchn(&["peek", &id]).ok("kitchn peek");
    assert!(
        peek.stdout.contains("its jobs pane did not open"),
        "{}",
        peek.stdout
    );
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

#[test]
fn the_owner_s_to_dos_are_kept_and_a_cook_s_are_proposed() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": WATCH_TASK, "do": [
        {"report": "done"},
        {"status": "idle"}
    ]}]));
    let (id, _block, _wt) = k.cook(WATCH_TASK);

    let add = k
        .kitchn(&[
            "todo",
            "add",
            "renew the acme.dev domain",
            "--due",
            "2h",
            "--about",
            &id,
        ])
        .ok("kitchn todo add");
    assert_eq!(
        add.stdout.trim(),
        "to-do 1 for shop: renew the acme.dev domain (due in 2h)"
    );
    // A cook proposes; it may not tick.
    let proposed = k
        .kitchn_as(&id, &["todo", "add", "approve the invoice"])
        .ok("a cook's kitchn todo add");
    assert!(
        proposed.stdout.starts_with("proposed to shop's sous-chef"),
        "{}",
        proposed.stdout
    );
    let tick = k.kitchn_as(&id, &["todo", "done", "1"]);
    assert_ne!(tick.code, Some(0));
    assert!(tick.stderr.contains("cannot tick"), "{}", tick.stderr);

    let list = k.kitchn(&["todo", "list", "--json"]).ok("kitchn todo list");
    let todos: Value = serde_json::from_str(&list.stdout).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(todos.as_array().map(Vec::len), Some(1), "{todos}");
    assert_eq!(todos[0]["text"], "renew the acme.dev domain");
    assert_eq!(todos[0]["about"], id.as_str());
    assert_eq!(todos[0]["addedBy"], "owner");

    k.kitchn(&["todo", "done", "1"]).ok("kitchn todo done");
    let left = k.kitchn(&["todo", "list"]).ok("kitchn todo list");
    assert_eq!(
        left.stdout,
        "no to-dos for shop\n     (1 done: kitchn todo list --all)\n"
    );
    let file = k.kr_home().join("projects/shop/todos.json");
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(&file)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn the_sous_chef_keeps_its_own_follow_ups_across_a_restart() {
    let k = Kitchen::new();
    k.start();
    let first = k.sous();
    let todo = |args: &[&str]| k.kitchn_as("shop-sous", &[&["todo"], args].concat());

    let own = todo(&["add", "file the login issue"]).ok("the sous-chef's add");
    assert_eq!(
        own.stdout.trim(),
        "to-do 1 for shop's sous-chef: file the login issue"
    );
    todo(&["add", "approve the invoice", "--for", "owner"]).ok("an add for the owner");
    todo(&["add", "rerun the check"]).ok("a second follow-up");
    // Whose it is comes from a fixed list.
    let unknown = todo(&["add", "x", "--for", "cook"]);
    assert_ne!(unknown.code, Some(0));

    // It ticks its own; what is open outlasts its tab.
    todo(&["done", "3"]).ok("the sous-chef's tick");
    let block = first["block"].as_str().unwrap_or_default().to_owned();
    k.close_pane(&block);
    k.start();
    assert_ne!(k.sous()["block"], first["block"], "a new tab");
    let list = todo(&["list"]).ok("the sous-chef's list");
    assert_eq!(
        list.stdout,
        "   2  owner      approve the invoice\n   1  sous-chef  file the login issue\n     (1 done: kitchn todo list --all)\n"
    );
    // Its brief says to keep them there.
    let brief = std::fs::read_to_string(k.kr_home().join("sous/shop/brief.md"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(brief.contains("goes on your to-do list, not only in the journal"));
}

/// The task whose cook runs its checks in a job and waits idle.
const CHECK_TASK: &str = "Check the shop's prices";

/// How soon a job's end must reach its idle cook: well under the
/// watcher's minute, which does not run here anyway.
const TOLD_WITHIN: std::time::Duration = std::time::Duration::from_secs(20);

#[test]
fn a_job_s_end_is_typed_into_its_idle_cook_without_the_watcher() {
    let k = Kitchen::new();
    k.start();
    // The job ends only once the test lets it: after the cook is idle.
    k.agents(&json!([{"when": CHECK_TASK, "do": [
        {"kitchn": ["job", "start", "--name", "prices", "--log", "prices.log", "--",
                    "sh", "-c", "while [ ! -e go ]; do sleep 0.05; done; echo 3 prices wrong; exit 3"]},
        {"report": "done"},
        {"status": "idle"}
    ]}]));
    let (id, block, wt) = k.cook(CHECK_TASK);
    let mut reaper = Reaper(None);
    wait_for("the cook's job", || {
        let job = crate::harness::read_json(&k.kr_home().join("jobs/1.json"));
        reaper.0 = job["pgid"].as_i64();
        reaper.0.map(|_| ())
    });
    wait_for("the cook to be idle", || {
        let pane = k.pane(&block)?;
        std::fs::read_to_string(pane.dir.join("screen"))
            .ok()?
            .contains("\x1b]7501;state=idle")
            .then_some(())
    });
    let typed_before = k.pane(&block).map(|p| p.input()).unwrap_or_default();
    assert!(!typed_before.contains("kitchn job:"), "{typed_before}");

    // No watcher runs here, so no minute sweep: only the job's own end
    // can tell the cook.
    std::fs::write(wt.join("go"), "").unwrap_or_else(|e| unreachable!("{e}"));
    let ended = std::time::Instant::now();
    let line = wait_for("the job's end in the cook's pane", || {
        let input = k.pane(&block)?.input();
        input
            .lines()
            .find(|l| l.starts_with("kitchn job: your job 1 (prices)"))
            .map(str::to_owned)
    });
    let took = ended.elapsed();
    assert!(took < TOLD_WITHIN, "told {took:?} after the job ended");
    assert!(
        line.contains("failed: exit 3; last line: 3 prices wrong"),
        "{line}"
    );
    // Marked told just after the line is typed.
    let record = wait_for("the job marked told", || {
        let record = crate::harness::read_json(&k.kr_home().join("jobs/1.json"));
        record["ownerTold"].is_string().then_some(record)
    });
    assert_eq!(record["owner"], id.as_str());
    // Told once: a later sweep finds nothing due.
    let sweep = k
        .kitchn(&["job", "sweep", "--confirm"])
        .ok("kitchn job sweep");
    assert_eq!(sweep.stdout, "");
    let told = k.pane(&block).map(|p| p.input()).unwrap_or_default();
    assert_eq!(told.matches("kitchn job: your job 1").count(), 1, "{told}");
    drop(reaper);
}
