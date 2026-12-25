//! After Rex restarts: a board pane Rex restored as a bare shell, where
//! kitchn's board last said it ran, is closed and a new board opened; a
//! running board is left alone; a board that exits at once is retried with
//! a back-off; and starting a dead watcher opens no tab. After a reboot the
//! watcher starts with Rex's server, whatever program has its old pid. A cook or an
//! inspection whose pane is only a shell reads stopped, holds no seat and
//! can be started again. Nothing is ever typed into a restored pane.

use std::fs;

use serde_json::{Value, json};

use crate::harness::{Kitchen, PROJECT, read_json, wait_for};

/// The board's pane, from the sous-chef's record.
fn board(k: &Kitchen) -> String {
    k.sous()["board_block"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// `kitchn souschef list`, as JSON: this project's entry.
fn listed(k: &Kitchen) -> Value {
    let out = k.kitchn(&["souschef", "list"]).ok("kitchn souschef list");
    let all: Value =
        serde_json::from_str(&out.stdout).unwrap_or_else(|e| unreachable!("{e}: {}", out.stdout));
    all.as_array()
        .and_then(|a| a.iter().find(|s| s["name"] == PROJECT).cloned())
        .unwrap_or_else(|| unreachable!("{PROJECT} not listed: {all}"))
}

/// The calls that open a pane.
fn opens(k: &Kitchen) -> usize {
    k.rex_calls()
        .iter()
        .filter(|c| {
            matches!(
                c.iter().map(String::as_str).take(2).collect::<Vec<_>>()[..],
                ["new" | "split", _] | ["window", "new"]
            )
        })
        .count()
}

/// The splits that opened a board: each counts as one attempt, Rex's
/// corrective re-split of a pane it sized wrong included.
fn board_splits(k: &Kitchen) -> u64 {
    let label = format!("board · {PROJECT}");
    let n = k
        .rex_calls()
        .iter()
        .filter(|c| c.first().is_some_and(|w| w == "split") && c.contains(&label))
        .count();
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Waits until `souschef list` shows this project's board as `state`.
fn board_shows(k: &Kitchen, state: &str) {
    wait_for(&format!("the board to show {state}"), || {
        (listed(k)["board"] == state).then_some(())
    });
}

/// Waits until `souschef list` shows the sous-chef's agent as `alive`.
fn agent_shows(k: &Kitchen, alive: bool) {
    wait_for(&format!("the sous-chef to be alive: {alive}"), || {
        (listed(k)["alive"] == alive).then_some(())
    });
}

/// Nothing was typed into `block`.
fn untyped(k: &Kitchen, block: &str) -> bool {
    k.pane(block)
        .map(|p| p.input())
        .unwrap_or_default()
        .is_empty()
}

/// The board's relaunch record.
fn relaunches(k: &Kitchen) -> Value {
    let path = k
        .kr_home()
        .join("sous")
        .join(PROJECT)
        .join("board-relaunch.json");
    if path.is_file() {
        read_json(&path)
    } else {
        Value::Null
    }
}

/// Makes the last relaunch look long ago, as if the back-off had passed.
fn back_off_passes(k: &Kitchen) {
    let path = k
        .kr_home()
        .join("sous")
        .join(PROJECT)
        .join("board-relaunch.json");
    let mut r = read_json(&path);
    r["last"] = 0.into();
    fs::write(&path, r.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
}

/// Once the board says it runs, makes its first opening and its running
/// look ten minutes old and runs a pass: a board that has run steadily
/// that long has its count cleared.
fn steady(k: &Kitchen) {
    board_shows(k, "running");
    k.kitchn(&["souschef", "ensure", "--all"])
        .ok("kitchn souschef ensure --all");
    let path = k
        .kr_home()
        .join("sous")
        .join(PROJECT)
        .join("board-relaunch.json");
    let mut r = read_json(&path);
    assert_eq!(r["attempts"], 1, "the first opening counts: {r}");
    assert!(r["healthy_since"].is_u64(), "seen running: {r}");
    r["last"] = 0.into();
    r["since"] = 0.into();
    r["healthy_since"] = 0.into();
    fs::write(&path, r.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    k.kitchn(&["souschef", "ensure", "--all"])
        .ok("kitchn souschef ensure --all");
    assert_eq!(
        relaunches(k),
        Value::Null,
        "ten steady minutes clear the count"
    );
}

#[test]
fn a_board_restored_as_a_shell_is_closed_and_a_new_one_opened() {
    let k = Kitchen::new();
    k.start();
    steady(&k);
    agent_shows(&k, true);
    let block = board(&k);

    k.restore_as_shell(&block);
    let before = listed(&k);
    assert_eq!(before["board"], "shell only", "{before}");
    assert_eq!(before["alive"], true, "the sous-chef itself is fine");

    k.kitchn(&["souschef", "ensure", "--all"])
        .ok("kitchn souschef ensure --all");
    let new = board(&k);
    assert_ne!(new, block, "a new board");
    assert!(k.pane(&block).is_none(), "the restored shell was closed");
    assert!(untyped(&k, &block), "nothing typed into it");
    assert_eq!(k.panes_labelled(&format!("board · {PROJECT}")).len(), 1);
    board_shows(&k, "running");

    // Running again: a later pass leaves it alone.
    let opened = opens(&k);
    k.kitchn(&["souschef", "ensure", "--all"])
        .ok("kitchn souschef ensure --all");
    assert_eq!(board(&k), new);
    assert_eq!(opens(&k), opened);
}

#[test]
fn a_running_board_is_left_alone() {
    let k = Kitchen::new();
    k.start();
    steady(&k);
    let block = board(&k);
    let opened = opens(&k);
    for _ in 0..2 {
        k.kitchn(&["souschef", "ensure", "--all"])
            .ok("kitchn souschef ensure --all");
        k.kitchn(&["souschef"]).ok("kitchn souschef");
    }
    assert_eq!(board(&k), block);
    assert_eq!(opens(&k), opened, "nothing opened");
    assert!(untyped(&k, &block), "nothing typed");
    assert_eq!(relaunches(&k), Value::Null);
}

#[test]
fn a_board_that_exits_at_once_is_retried_with_a_back_off_not_in_a_loop() {
    let k = Kitchen::new();
    k.start();
    steady(&k);
    let block = board(&k);
    k.quits(&["board"]);
    k.restore_as_shell(&block);
    let cleared = board_splits(&k);

    k.kitchn(&["souschef", "ensure", "--all"]).ok("first pass");
    let first = board(&k);
    assert_ne!(first, block);
    board_shows(&k, "exited");
    // Passes right after: the back-off holds them.
    let opened = opens(&k);
    for _ in 0..3 {
        k.kitchn(&["souschef", "ensure", "--all"]).ok("a pass");
        k.kitchn(&["souschef"]).ok("kitchn souschef");
    }
    assert_eq!(opens(&k), opened, "not reopened in a loop");
    assert_eq!(board(&k), first);
    assert_eq!(relaunches(&k)["attempts"], board_splits(&k) - cleared);

    // Once the back-off passes, it is tried again; the third try tells
    // the sous-chef, once.
    let mut last = first;
    for _ in 2..=4 {
        back_off_passes(&k);
        k.kitchn(&["souschef", "ensure", "--all"])
            .ok("a later pass");
        let now = board(&k);
        assert_ne!(now, last, "replaced");
        assert!(k.pane(&last).is_none(), "the exited board's pane closed");
        last = now;
        board_shows(&k, "exited");
    }
    assert_eq!(relaunches(&k)["attempts"], board_splits(&k) - cleared);
    assert_eq!(relaunches(&k)["told"], true);
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let told = wait_for("the sous-chef to be told", || {
        let input = k.pane(&sous).map(|p| p.input()).unwrap_or_default();
        let queued = fs::read_dir(k.kr_home().join("sous").join(PROJECT).join("outbox"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| fs::read_to_string(e.path()).ok())
            .collect::<String>();
        let all = format!("{input}{queued}");
        all.contains("board keeps exiting").then_some(all)
    });
    assert_eq!(told.matches("board keeps exiting").count(), 1, "{told}");
    assert_eq!(k.panes_labelled(&format!("board · {PROJECT}")).len(), 1);
}

/// The `kitchn watch` processes started for this kitchen's home (their
/// folder) outside the process group of the watcher `watcher`.
fn stray_watcher_starts(k: &Kitchen, watcher: i32) -> Vec<String> {
    let ps = std::process::Command::new("ps")
        .args(["-axo", "pid=,pgid=,command="])
        .output()
        .unwrap_or_else(|e| unreachable!("ps: {e}"));
    let ps = String::from_utf8_lossy(&ps.stdout);
    let fields = |l: &str| {
        let mut w = l.split_whitespace();
        let pid = w.next().unwrap_or_default().to_owned();
        let group_id = w.next().unwrap_or_default().to_owned();
        (pid, group_id, w.collect::<Vec<_>>().join(" "))
    };
    let group = ps
        .lines()
        .map(fields)
        .find(|(pid, _, _)| *pid == watcher.to_string())
        .map(|(_, group_id, _)| group_id);
    let watch = format!("{} watch", env!("CARGO_BIN_EXE_kitchn"));
    let home = format!("n{}", k.kr_home().display());
    ps.lines()
        .map(fields)
        .filter(|(_, group_id, command)| {
            command.starts_with(&watch) && Some(group_id) != group.as_ref()
        })
        .filter(|(pid, _, _)| {
            std::process::Command::new("lsof")
                .args(["-a", "-p", pid, "-d", "cwd", "-Fn"])
                .output()
                .is_ok_and(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .any(|l| l == home)
                })
        })
        .map(|(pid, _, _)| pid)
        .collect()
}

#[test]
fn ensures_with_a_dead_watcher_start_one_and_open_no_tab() {
    let k = Kitchen::new();
    k.start();
    let first = wait_for("the first watcher", || k.watcher_pid());
    k.stop_watcher();
    assert_eq!(k.watcher_pid(), None);
    let scripts = |k: &Kitchen| {
        k.rex_calls()
            .iter()
            .filter(|c| c.first().is_some_and(|a| a == "do"))
            .count()
    };
    let before = scripts(&k);
    let opened = opens(&k);

    k.kitchn(&["souschef"]).ok("first ensure");
    k.kitchn(&["souschef"]).ok("second ensure");
    let second = wait_for("a new watcher", || k.watcher_pid());
    assert_ne!(second, first);
    // Started detached, the pid in watch.pid (what the board's System view
    // shows) is the process running the watcher script under Rex.
    let command = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &second.to_string()])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    assert!(
        command.contains(" do ") && command.contains("watch.lua") && command.contains("--all"),
        "{command}"
    );
    // A second watcher, were one started, was spawned before its ensure
    // returned: once every start outside the watcher's own group has ended,
    // the scripts run are all there will be.
    wait_for("other watcher starts to end", || {
        stray_watcher_starts(&k, second).is_empty().then_some(())
    });
    assert_eq!(scripts(&k), before + 1, "one watcher runs");
    assert_eq!(k.watcher_pid(), Some(second));
    assert_eq!(opens(&k), opened, "no tab opened");
    assert!(k.panes_labelled("kitchn watch").is_empty());
}

#[test]
fn a_sous_chef_pane_restored_as_a_shell_is_not_alive_and_is_reopened() {
    let k = Kitchen::new();
    k.start();
    let old = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    agent_shows(&k, true);
    k.restore_as_shell(&old);
    let shown = listed(&k);
    assert_eq!(shown["alive"], false, "{shown}");
    assert_eq!(shown["pane"], "shell only", "{shown}");

    k.kitchn(&["souschef", "ensure", "--all"])
        .ok("kitchn souschef ensure --all");
    let new = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    assert_ne!(new, old, "a new sous-chef pane");
    assert!(k.pane(&old).is_none(), "the restored shell was closed");
    agent_shows(&k, true);
    assert_eq!(k.panes_labelled(&format!("board · {PROJECT}")).len(), 1);
}

#[test]
fn a_board_pane_that_keeps_disappearing_is_replaced_with_the_back_off() {
    let k = Kitchen::new();
    k.start();
    steady(&k);
    let first = board(&k);
    let cleared = board_splits(&k);
    k.close_pane(&first);
    k.kitchn(&["souschef", "ensure", "--all"]).ok("first pass");
    let second = board(&k);
    assert_ne!(second, first, "replaced at once");
    let counted = relaunches(&k)["attempts"].as_u64().unwrap_or_default();
    assert!(counted >= 1);
    assert_eq!(counted, board_splits(&k) - cleared);

    // Gone again at once: the back-off holds the next replacement.
    k.close_pane(&second);
    let opened = opens(&k);
    for _ in 0..3 {
        k.kitchn(&["souschef", "ensure", "--all"]).ok("a pass");
        k.kitchn(&["souschef"]).ok("kitchn souschef");
    }
    assert_eq!(opens(&k), opened, "not reopened in a loop");
    assert_eq!(listed(&k)["board"], "missing");

    back_off_passes(&k);
    k.kitchn(&["souschef", "ensure", "--all"])
        .ok("after the back-off");
    // Replaced (a split Rex sizes wrong is made again once, so count the
    // board, not the opens).
    assert!(opens(&k) > opened);
    assert_ne!(board(&k), second);
    board_shows(&k, "running");
    let now = relaunches(&k)["attempts"].as_u64().unwrap_or_default();
    assert!(now > counted);
    assert_eq!(now, board_splits(&k) - cleared);
}

#[test]
fn concurrent_ensures_after_a_board_closes_leave_exactly_two_panes() {
    let k = Kitchen::new();
    k.start();
    steady(&k);
    agent_shows(&k, true);
    let window = k.sous()["window"].as_str().unwrap_or_default().to_owned();
    let in_window = |k: &Kitchen| {
        k.rex_state()["blocks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["window_id"] == window.as_str())
            .count()
    };
    assert_eq!(in_window(&k), 2, "the sous-chef and its board");
    let old = board(&k);
    k.close_pane(&old);
    // The owner's ensure, the watcher's sweep and its closed-pane event,
    // all at once.
    let runs = [
        vec!["souschef"],
        vec!["souschef", "ensure", "--all"],
        vec!["souschef", "ensure", "--all", "--closed", old.as_str()],
    ];
    std::thread::scope(|s| {
        for args in &runs {
            let k = &k;
            s.spawn(move || {
                k.kitchn(args).ok("an ensure");
            });
        }
    });
    board_shows(&k, "running");
    assert_ne!(board(&k), old);
    assert_eq!(in_window(&k), 2, "one new board, no stray pane");
    assert_eq!(k.panes_labelled(&format!("board · {PROJECT}")).len(), 1);
}

/// Task `id`'s row in `kitchn status --json`.
fn row(k: &Kitchen, id: &str) -> Value {
    let run = k.kitchn(&["status", "--json"]).ok("kitchn status --json");
    let rows: Value =
        serde_json::from_str(&run.stdout).unwrap_or_else(|e| unreachable!("{e}: {}", run.stdout));
    rows.as_array()
        .and_then(|a| a.iter().find(|r| r["id"] == id).cloned())
        .unwrap_or_else(|| unreachable!("{id} not listed: {rows}"))
}

/// A cook that never finishes its turn.
const STUCK_AT_WORK: &str = "Add a price label to the shop page";
/// A cook that finished; its inspection never does.
const INSPECTED: &str = "Add a stock count to the shop page";

/// Agents that are at work when the machine goes down.
fn busy_brigade() -> Value {
    json!([
        {"when": "# Inspector brief", "do": [{"await": "never"}]},
        {"when": INSPECTED, "do": [{"commit": "stock.txt"}, {"report": "done"}, {"status": "idle"}]},
        {"when": STUCK_AT_WORK, "do": [
            {"screen": "· Cogitating… (47s · esc to interrupt)"},
            {"status": "working"},
            {"await": "never"}
        ]}
    ])
}

/// The panes opened for cook `id`, by its runs.
fn agent_starts(k: &Kitchen, id: &str) -> usize {
    k.agent_runs().iter().filter(|r| r["task"] == id).count()
}

#[test]
fn agents_restored_as_shells_are_stopped_and_give_their_seats_back() {
    let k = Kitchen::new();
    k.start();
    k.agents(&busy_brigade());
    k.set_cores(4);
    let (finished, _, _) = k.cook(INSPECTED);
    wait_for("the first cook to finish", || {
        (row(&k, &finished)["state"] == "done").then_some(())
    });
    let (cook, cook_pane, _) = k.cook(STUCK_AT_WORK);
    k.kitchn(&["inspect", &finished]).ok("kitchn inspect");
    let inspection = format!("{finished}-inspect-1");
    let inspection_pane = row(&k, &inspection)["block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    for id in [&cook, &inspection] {
        wait_for("both to work", || {
            (row(&k, id)["state"] == "working").then_some(())
        });
    }
    let third = ["cook", "Add a banner to the shop page"];
    let full = k.kitchn(&third).ok("a cook past the limit");
    assert!(
        full.stdout.contains("2 of 2 agents at work"),
        "{}",
        full.stdout
    );

    // The watcher sees them at work, as it does twice a minute.
    let look = || {
        k.watcher_kitchn(None, &["status", "--json", "--record"])
            .ok("the watcher's look")
    };
    look();
    k.restore_as_shell(&cook_pane);
    k.restore_as_shell(&inspection_pane);
    for id in [&cook, &inspection] {
        let shown = row(&k, id);
        assert_eq!(shown["state"], "failed", "{shown}");
        assert!(
            shown["cause"]
                .as_str()
                .is_some_and(|c| c.contains("only a shell is left in its pane")),
            "{shown}"
        );
    }
    // Its first look at the shells: Rex may yet bring them back, so their
    // seats stay taken.
    look();
    k.kitchn(&["load", "--confirm"]).ok("kitchn load --confirm");
    let load = k.kitchn(&["load"]).ok("kitchn load").stdout;
    assert!(load.contains("2 of 2 agents at work"), "{load}");
    assert!(load.contains("1 waiting"), "not started: {load}");
    // Its second: no seat is held, and the cook that waited starts.
    look();
    wait_for("the queued cook to start", || {
        k.kitchn(&["load", "--confirm"]).ok("kitchn load --confirm");
        k.agent_runs()
            .iter()
            .any(|r| {
                r["brief"]
                    .as_str()
                    .is_some_and(|b| b.contains("Add a banner"))
            })
            .then_some(())
    });
    assert!(untyped(&k, &cook_pane), "nothing typed into the shell");
}

#[test]
fn recover_and_reopen_replace_a_restored_shell_with_the_conversation() {
    let k = Kitchen::new();
    k.start();
    k.agents(&busy_brigade());
    let (id, first, _) = k.cook(STUCK_AT_WORK);
    wait_for("the cook to work", || {
        (row(&k, &id)["state"] == "working").then_some(())
    });
    // Its agent runs: neither takes its pane.
    let refused = k.kitchn(&["recover", &id]);
    assert_ne!(refused.code, Some(0));
    assert!(
        refused.stderr.contains("still runs in its tab"),
        "{}",
        refused.stderr
    );
    assert!(k.pane(&first).is_some());

    k.agents(&json!([]));
    let mut pane = first;
    for (n, command) in ["recover", "reopen"].into_iter().enumerate() {
        k.restore_as_shell(&pane);
        k.kitchn(&[command, &id]).ok(command);
        let new = k.task(&id)["block"].as_str().unwrap_or_default().to_owned();
        assert_ne!(new, pane, "{command}: a new pane");
        assert!(k.pane(&pane).is_none(), "{command}: the shell was closed");
        assert_eq!(agent_starts(&k, &id), n + 2, "{command}: one more start");
        let resumed = k.pane(&new).is_some_and(|p| {
            p.command()
                .iter()
                .any(|w| w == "--continue" || w == "--resume")
        });
        assert!(resumed, "{command}: its conversation goes on");
        assert_ne!(row(&k, &id)["state"], "failed");
        pane = new;
    }
}

#[test]
fn after_a_reboot_the_watcher_starts_with_the_server_and_the_board_comes_back() {
    let k = Kitchen::new();
    k.start();
    steady(&k);
    wait_for("the first watcher", || k.watcher_pid());
    k.stop_watcher();
    let old = board(&k);
    k.restore_as_shell(&old);
    // The old watcher's pid is another program's now.
    let mut other = std::process::Command::new("sleep")
        .arg("600")
        .spawn()
        .unwrap_or_else(|e| unreachable!("sleep: {e}"));
    let reused = i32::try_from(other.id()).unwrap_or_default();
    fs::write(k.kr_home().join("watch.pid"), reused.to_string())
        .unwrap_or_else(|e| unreachable!("{e}"));

    // What kitchn.lua runs as Rex's server loads it, before it listens.
    k.stop_server("unix:///default/rex.sock");
    let asks = |k: &Kitchen| {
        k.rex_calls()
            .iter()
            .filter(|c| c.first().is_some_and(|w| w == "whoami"))
            .count()
    };
    let before = asks(&k);
    let watcher = std::thread::scope(|s| {
        let started = s.spawn(|| k.kitchn(&["watch", "--background", "--server-started"]));
        wait_for("kitchn to ask for the server", || {
            (asks(&k) > before).then_some(())
        });
        assert_eq!(k.watcher_pid(), Some(reused), "nothing started without it");
        k.start_servers();
        started
            .join()
            .unwrap_or_else(|_| unreachable!("kitchn watch panicked"))
            .ok("kitchn watch --background --server-started");
        k.watcher_pid()
    });
    assert!(watcher.is_some_and(|w| w != reused), "a new watcher");
    assert!(matches!(other.try_wait(), Ok(None)), "the other goes on");

    // Its first pass, as watch.lua runs it, brings the board back.
    k.watcher_kitchn(None, &["souschef", "ensure", "--all"])
        .ok("the watcher's first pass");
    assert_ne!(board(&k), old);
    assert!(k.pane(&old).is_none(), "the restored shell was closed");
    board_shows(&k, "running");
    assert_eq!(k.watcher_pid(), watcher, "the same watcher");
    let _ = other.kill();
    let _ = other.wait();
}
