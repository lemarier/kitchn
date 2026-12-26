//! No process outlives the kitchen it was started for, however its test ends.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::json;

use crate::harness::{Kitchen, kill_processes_of, output_within, poll, processes_of, wait_for};

#[test]
fn a_dropped_kitchen_leaves_no_process_and_no_folder() {
    let k = Kitchen::new();
    let root = k.root();
    k.start();
    let watcher = wait_for("the watcher", || k.watcher_pid());
    assert!(
        processes_of(&root)
            .iter()
            .any(|p| p.pid == i64::from(watcher)),
        "the watcher is not among the kitchen's processes"
    );
    drop(k);
    let left = processes_of(&root);
    assert!(left.is_empty(), "{left:#?}");
    assert!(!root.exists(), "{} is left behind", root.display());
}

#[test]
fn a_test_that_panics_as_its_watcher_starts_leaves_no_process() {
    let mut root = PathBuf::new();
    let ended = catch_unwind(AssertUnwindSafe(|| {
        let k = Kitchen::new();
        root = k.root();
        // The watcher starts by itself, and may not be in watch.pid yet.
        let started = k.cmd().args(["watch", "--background"]).status();
        assert!(started.is_ok_and(|s| s.success()));
        assert!(!root.exists(), "the panic this test is about");
    }));
    assert!(ended.is_err(), "the scenario did not panic");
    let left = processes_of(&root);
    assert!(left.is_empty(), "{left:#?}");
    assert!(!root.exists(), "{} is left behind", root.display());
}

/// The id of a process that has ended.
fn ended_process() -> String {
    let mut child = Command::new("true")
        .spawn()
        .unwrap_or_else(|e| unreachable!("{e}"));
    let pid = child.id().to_string();
    child.wait().unwrap_or_else(|e| unreachable!("{e}"));
    pid
}

#[test]
fn the_fake_watcher_ends_once_its_test_process_is_gone() {
    let k = Kitchen::new();
    // Bounded: a fake that keeps running fails here.
    let out = output_within(
        k.rex()
            .args(["do", "watch.lua", "--all"])
            .env("E2E_HARNESS_PID", ended_process()),
    );
    assert!(out.status.success());
}

#[test]
fn a_boards_stand_in_ends_once_its_test_process_is_gone() {
    let k = Kitchen::new();
    let env = format!("E2E_HARNESS_PID={}", ended_process());
    let out = output_within(k.rex().args([
        "window",
        "new",
        "-s",
        "session:owner",
        "board",
        "--env",
        &env,
        "--",
        env!("CARGO_BIN_EXE_kitchn"),
        "board",
        "shop",
    ]));
    assert!(out.status.success());
    let board = k.panes_labelled("board");
    let pid = board.first().map_or(0, |p| k.pane_pid(&p.block));
    assert!(pid > 0, "no stand-in was started");
    wait_for("the stand-in to end", || {
        processes_of(&k.root())
            .iter()
            .all(|p| p.pid != pid)
            .then_some(())
    });
}

/// Names the file the test run to be killed writes its kitchen's folder to.
const KILLED_RUN: &str = "E2E_KILLED_RUN";

/// The run that is killed: a kitchen with an agent at rest, one in the
/// middle of its work and a job.
fn run_to_be_killed(ready: &str) {
    let k = Kitchen::new();
    k.agents(&json!([{"when": "Count the lamps", "do": [{"await": "never"}]}]));
    k.start();
    k.cook("Count the lamps");
    let (cook, _, _) = k.cook("Count the rugs");
    let log = k.root().join("job.log").display().to_string();
    k.kitchn_as(
        &cook,
        &["job", "start", "--log", &log, "--", "sleep", "607"],
    )
    .ok("kitchn job start");
    wait_for("an agent at rest", || {
        let at_rest = format!("{} 86400", k.fakes().join("claude").display());
        processes_of(&k.root())
            .iter()
            .any(|p| p.command.starts_with(&at_rest))
            .then_some(())
    });
    std::fs::write(ready, k.root().display().to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    wait_for("the kill", || None::<()>);
}

#[test]
fn a_killed_test_run_leaves_no_process() {
    use std::os::unix::process::CommandExt as _;
    // This test starts itself again as the run to kill.
    if let Ok(ready) = std::env::var(KILLED_RUN) {
        return run_to_be_killed(&ready);
    }
    let k = Kitchen::new();
    let ready = k.root().join("ready");
    let tests = std::env::current_exe().unwrap_or_else(|e| unreachable!("{e}"));
    let mut run = Command::new(tests)
        .args(["--exact", "leftovers::a_killed_test_run_leaves_no_process"])
        .env(KILLED_RUN, &ready)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap_or_else(|e| unreachable!("{e}"));
    let root = poll(|| {
        let root = std::fs::read_to_string(&ready).ok()?;
        (!root.is_empty()).then(|| PathBuf::from(root))
    });
    // Two of the owner's own that only name the folder: a shell, and the
    // shell of a job of another kitchn, whose command reads this one's.
    let named = root.clone().unwrap_or_default().join("kr/jobs/0b-1.exit");
    let elsewhere = Path::new("/elsewhere/kr/jobs/0a-1.exit");
    let mut owners = [
        ("sleep 606; : \"$@\"", Path::new("sh")),
        ("trap '' HUP; sleep 606; : \"$@\"", elsewhere),
    ]
    .map(|(script, name)| {
        Command::new("/bin/sh")
            .args(["-c", script])
            .args([name, &named])
            .process_group(0)
            .spawn()
            .unwrap_or_else(|e| unreachable!("{e}"))
    });
    let bystanders = owners.each_ref().map(|o| i64::from(o.id()));
    let left_of = |root: &Path| {
        let mut all = processes_of(root);
        all.retain(|p| !bystanders.contains(&p.pid));
        all
    };
    let before = root.as_deref().map_or(0, |r| left_of(r).len());
    // Its whole group, as a terminal or `kitchn job stop` ends one.
    let killed = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", run.id())])
        .status();
    // Not collected until the end: a parent may be slow to, or stopped.
    let clear = root
        .as_deref()
        .and_then(|r| poll(|| left_of(r).is_empty().then_some(())));
    let spared = owners.each_mut().map(|o| matches!(o.try_wait(), Ok(None)));
    for owner in &mut owners {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", owner.id())])
            .status();
        let _ = owner.wait();
    }
    run.wait().unwrap_or_else(|e| unreachable!("{e}"));
    let root = root.unwrap_or_else(|| unreachable!("the run to kill was never ready"));
    let left = left_of(&root);
    kill_processes_of(&root);
    let _ = std::fs::remove_dir_all(&root);
    assert!(killed.is_ok_and(|s| s.success()), "the run was not killed");
    assert_eq!(spared, [true; 2], "what only names the folder was killed");
    assert!(before > 2, "only {before} processes ran for it");
    assert!(clear.is_some(), "{left:#?}");
}
