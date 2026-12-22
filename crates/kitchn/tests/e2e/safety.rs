//! What must never be closed or doubled: a tab whose task still runs
//! something or was heard from a minute ago, a second cook of one brief,
//! and a pane Rex refused to close.

use std::fs;
use std::process::Command;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::harness::{Kitchen, output_within, wait_for};

/// A cook that commits, reports, leaves `sleep` running in its worktree when
/// asked to, and goes idle.
fn cook_that(leaves_a_child: bool) -> Value {
    let mut steps = vec![json!({"commit": "a.txt"}), json!({"report": "done"})];
    if leaves_a_child {
        steps.push(json!({"child": 300}));
    }
    json!([{"when": "Count the shop's visitors", "do": steps}])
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

/// Waits until the cook's report is written and its agent idle: done.
fn reported(k: &Kitchen, id: &str) {
    wait_for("the cook to finish", || {
        let run = k.kitchn(&["status", "--json"]).ok("kitchn status");
        let rows: Value = serde_json::from_str(&run.stdout).ok()?;
        rows.as_array()?
            .iter()
            .any(|r| r["id"] == id && r["state"] == "done")
            .then_some(())
    });
}

#[test]
fn tidy_keeps_a_tab_whose_task_still_runs_something() {
    let k = Kitchen::new();
    k.start();
    k.agents(&cook_that(true));
    let (id, block, wt) = k.cook("Count the shop's visitors");
    reported(&k, &id);
    let sleeper = wait_for("the cook's child process", || {
        let ps = Command::new("pgrep")
            .args(["-f", "^sleep 300$"])
            .output()
            .ok()?;
        let pids = String::from_utf8_lossy(&ps.stdout).trim().to_owned();
        pids.lines()
            .find(|p| {
                Command::new("lsof")
                    .args(["-a", "-p", p, "-d", "cwd", "-Fn"])
                    .output()
                    .is_ok_and(|o| {
                        String::from_utf8_lossy(&o.stdout).contains(&*wt.to_string_lossy())
                    })
            })
            .map(str::to_owned)
    });
    k.kitchn(&["done", &id, "settled"]).ok("kitchn done");

    let line = tidy_line(&k, &id);
    assert!(
        line.starts_with("keep") && line.contains(&format!("still runs sleep (pid {sleeper})")),
        "{line}"
    );
    assert!(
        k.pane(&block).is_some(),
        "tidy closed a pane with work in it"
    );

    // Once it ends, the same tidy closes the tab.
    let _ = Command::new("kill").arg(&sleeper).status();
    wait_for("the child to end", || {
        (!Command::new("kill")
            .args(["-0", &sleeper])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success()))
        .then_some(())
    });
    let line = tidy_line(&k, &id);
    assert!(line.starts_with("close"), "{line}");
    assert!(k.pane(&block).is_none());
}

/// Seconds since 1970 on the real clock, which the kitchn binary reads.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Moves the cook's report and feed back in time: its report and start
/// `quiet_for` ago, its latest ping `pinged` ago. Returns the second it
/// counted back from.
fn backdate(k: &Kitchen, id: &str, wt: &std::path::Path, quiet_for: u64, pinged: u64) -> u64 {
    let base = unix_now();
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(base);
    fs::File::options()
        .write(true)
        .open(wt.join(".kr-report.md"))
        .and_then(|f| f.set_modified(now - Duration::from_secs(quiet_for)))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let secs = |ago: u64| base.saturating_sub(ago);
    let feed = k.kr_home().join("tasks").join(id).join("activity.jsonl");
    let lines: Vec<String> = fs::read_to_string(&feed)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|mut a| {
            let ago = if a["kind"] == "ping" {
                pinged
            } else {
                quiet_for
            };
            a["at"] = utc(secs(ago)).into();
            a.to_string()
        })
        .collect();
    fs::write(&feed, lines.join("\n") + "\n").unwrap_or_else(|e| unreachable!("{e}"));
    base
}

/// `secs` since 1970 as kitchn writes times (`date -u` does the calendar).
fn utc(secs: u64) -> String {
    let flag = if cfg!(target_os = "macos") {
        "-r"
    } else {
        "-d"
    };
    let at = if cfg!(target_os = "macos") {
        secs.to_string()
    } else {
        format!("@{secs}")
    };
    let out = Command::new("date")
        .args(["-u", flag, &at, "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .unwrap_or_else(|e| unreachable!("date: {e}"));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn tidy_keeps_a_cook_that_pinged_a_minute_ago() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "Count the shop's visitors", "do": [
        {"commit": "a.txt"},
        {"kitchn": ["ping", "still checking one thing"]},
        {"report": "done"}
    ]}]));
    let (id, block, wt) = k.cook("Count the shop's visitors");
    reported(&k, &id);

    // Reported an hour ago, but pinged a minute ago: kept.
    let base = backdate(&k, &id, &wt, 3_600, 60);
    let line = tidy_line(&k, &id);
    // tidy read the clock after `base` and before now: the ping's age is
    // 60 s plus however long that took, on a slow machine too.
    let waited = unix_now().saturating_sub(base);
    let ago: u64 = line
        .split("active ")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| unreachable!("not kept as active: {line}"));
    assert!(
        line.starts_with("keep") && (60..=60 + waited).contains(&ago),
        "{line}"
    );
    assert!(k.pane(&block).is_some());

    // Quiet for eleven minutes: finished, so it closes.
    backdate(&k, &id, &wt, 3_600, 660);
    let line = tidy_line(&k, &id);
    assert!(line.starts_with("close"), "{line}");
    assert!(k.pane(&block).is_none());
}

#[test]
fn two_cooks_of_one_brief_at_once_make_one_cook() {
    let k = Kitchen::new();
    k.start();
    let task = "Count the shop's visitors";
    let outs: Vec<_> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| output_within(k.cmd().args(["cook", task]))))
            .collect();
        runs.into_iter()
            .map(|r| {
                r.join()
                    .unwrap_or_else(|_| unreachable!("a cook run panicked"))
            })
            .collect()
    });
    k.settle();
    let ok: Vec<_> = outs.iter().filter(|o| o.status.success()).collect();
    assert_eq!(ok.len(), 1, "both or neither started");
    let refused = outs
        .iter()
        .find(|o| !o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
        .unwrap_or_default();
    assert!(
        refused.contains("shop-count-the-shop-s-visitors is already open"),
        "{refused}"
    );
    let tasks = fs::read_dir(k.kr_home().join("tasks")).map_or(0, |d| {
        d.filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("shop-count"))
            .count()
    });
    assert_eq!(tasks, 1);
    assert_eq!(k.panes_labelled("cook: Count the shop's").len(), 1);
    // The agent starts in its pane after kitchn returns.
    k.brief_of("shop-count-the-shop-s-visitors");
    let cooks = k
        .agent_runs()
        .iter()
        .filter(|r| r["task"] == "shop-count-the-shop-s-visitors")
        .count();
    assert_eq!(cooks, 1);
}

#[test]
fn a_refused_rex_call_is_an_error_not_a_closed_pane() {
    let k = Kitchen::new();
    k.start();
    k.agents(&cook_that(false));
    let (id, block, _) = k.cook("Count the shop's visitors");
    reported(&k, &id);
    k.kitchn(&["done", &id, "settled"]).ok("kitchn done");

    // Rex refuses to close it: the pane stays, and so does the record.
    k.refuse("block close");
    let run = k.kitchn(&["tidy", "--confirm"]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    assert!(run.stderr.contains("block close"), "{}", run.stderr);
    assert!(k.pane(&block).is_some());
    assert_eq!(k.task(&id)["block"], block.as_str());
    assert!(k.task(&id)["closed_at"].is_null(), "{}", k.task(&id));

    // Rex refuses to say how the pane is: the state is an error, not gone.
    k.refuse("block call");
    let run = k.kitchn(&["status", &id]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    assert!(run.stderr.contains("program_status"), "{}", run.stderr);
}

#[test]
fn the_fake_rex_reports_a_panes_process_and_refuses_a_missing_block() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "Count the shop's visitors", "do": [{"report": "done"}]}]));
    let (_, block, _) = k.cook("Count the shop's visitors");
    let process = |block: &str| k.shell(&format!("rex block call -b {block} process"));
    let pid = k.pane_pid(&block);
    let out = process(&block).ok("rex block call process");
    let shown: Value =
        serde_json::from_str(&out.stdout).unwrap_or_else(|e| unreachable!("{e}: {}", out.stdout));
    assert_eq!(shown["pid"], json!(pid), "{shown}");
    assert_eq!(shown["running"], json!(true), "{shown}");
    let missing = process("block:nowhere");
    assert_eq!(missing.code, Some(3), "{}", missing.stderr);
    assert!(
        missing.stderr.contains("block target not found"),
        "{}",
        missing.stderr
    );
}
