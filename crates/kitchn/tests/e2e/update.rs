//! A new kitchn binary installed over a running one: the board and the
//! watcher that still ran the old one are restarted, once, and said so.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::harness::{Kitchen, PROJECT, Run, output_within, wait_for};

/// kitchn installed as `install.sh` leaves it: a copy in a folder of its
/// own, outside Cargo's.
fn install(k: &Kitchen) -> PathBuf {
    let exe = k.root().join("bin").join("kitchn");
    fs::create_dir_all(k.root().join("bin")).unwrap_or_else(|e| unreachable!("{e}"));
    copy_over(Path::new(env!("CARGO_BIN_EXE_kitchn")), &exe);
    exe
}

/// Puts a copy of `from` at `exe` as an install does: written beside it,
/// then renamed over it. `cp` writes it, so that no other test's child
/// holds it open (see `test_exe.rs`).
fn copy_over(from: &Path, exe: &Path) {
    let new = exe.with_extension("new");
    let out = output_within(Command::new("cp").arg(from).arg(&new));
    assert!(out.status.success(), "copying kitchn");
    fs::rename(&new, exe).unwrap_or_else(|e| unreachable!("{e}"));
}

/// Runs the installed kitchn as the owner.
fn run(k: &Kitchen, exe: &Path, args: &[&str]) -> Run {
    let mut cmd = Command::new(exe);
    let env = k.cmd();
    cmd.env_clear()
        .envs(env.get_envs().filter_map(|(k, v)| Some((k, v?))))
        .current_dir(&k.repo)
        .args(args);
    Run::from(&output_within(&mut cmd))
}

/// The board's pane, once `souschef list` shows its board running.
fn running_board(k: &Kitchen, exe: &Path) -> String {
    wait_for("the board to run", || {
        let out = run(k, exe, &["souschef", "list"]);
        let all: serde_json::Value = serde_json::from_str(&out.stdout).ok()?;
        all.as_array()?
            .iter()
            .any(|s| s["name"] == PROJECT && s["board"] == "running")
            .then_some(())
    });
    k.sous()["board_block"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The watcher's pid, once `rex do` runs its script and it is recorded.
fn running_watcher(k: &Kitchen, not: Option<i32>) -> i32 {
    wait_for("the watcher to run", || {
        let pid = k.watcher_pid().filter(|p| Some(*p) != not)?;
        let ps = output_within(Command::new("ps").args([
            "-ww",
            "-o",
            "command=",
            "-p",
            &pid.to_string(),
        ]));
        String::from_utf8_lossy(&ps.stdout)
            .trim_end()
            .ends_with("watch.lua --all")
            .then_some(pid)
    })
}

#[test]
fn any_install_over_the_binary_restarts_them_at_the_next_sweep() {
    let k = Kitchen::new();
    let exe = install(&k);
    run(&k, &exe, &["new"]).ok("kitchn new");
    let board = running_board(&k, &exe);
    let watcher = running_watcher(&k, None);
    let sweep = || run(&k, &exe, &["souschef", "ensure", "--all"]).ok("a sweep");

    let before = sweep();
    assert!(!before.stderr.contains("restarted"), "{}", before.stderr);
    assert_eq!(k.sous()["board_block"], board.as_str());
    assert_eq!(k.watcher_pid(), Some(watcher));

    copy_over(Path::new(env!("CARGO_BIN_EXE_kitchn")), &exe);
    let after = sweep();
    assert!(
        after
            .stderr
            .contains(&format!("restarted the {PROJECT} board"))
            && after.stderr.contains("restarted the watcher"),
        "{}",
        after.stderr
    );
    assert_ne!(running_board(&k, &exe), board);
    running_watcher(&k, Some(watcher));
    let log = fs::read_to_string(k.kr_home().join("watch.log")).unwrap_or_default();
    assert!(log.contains("restarted the watcher"), "{log}");
}
