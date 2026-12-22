//! No process outlives the kitchen it was started for, however its test ends.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;

use crate::harness::{Kitchen, output_within, processes_of, wait_for};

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
        Command::new(k.fakes().join("rex"))
            .args(["do", "watch.lua", "--all"])
            .env("E2E_HARNESS_PID", ended_process()),
    );
    assert!(out.status.success());
}

#[test]
fn a_boards_stand_in_ends_once_its_test_process_is_gone() {
    let k = Kitchen::new();
    let env = format!("E2E_HARNESS_PID={}", ended_process());
    let out = output_within(Command::new(k.fakes().join("rex")).args([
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
