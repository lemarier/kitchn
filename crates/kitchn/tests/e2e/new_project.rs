//! `kitchn new` in a fresh repository: the sous-chef, its board and the
//! watcher, and nothing more the second time.

use crate::harness::{Kitchen, read_json, wait_for};

/// The calls that open a pane.
fn opens(k: &Kitchen) -> Vec<Vec<String>> {
    k.rex_calls()
        .into_iter()
        .filter(|c| {
            matches!(
                c.iter().map(String::as_str).take(2).collect::<Vec<_>>()[..],
                ["new" | "split", _] | ["window", "new"]
            )
        })
        .collect()
}

#[test]
fn new_opens_the_sous_chef_board_and_watcher_once() {
    let k = Kitchen::new();
    let run = k.start();
    assert!(
        run.stdout.starts_with("shop is ready")
            && run.stdout.contains("\n  repository  shop · git only"),
        "{}",
        run.stdout
    );

    // The sous-chef's record names its pane and its board's.
    let sous = read_json(&k.kr_home().join("sous/shop/meta.json"));
    let block = sous["block"].as_str().unwrap_or_default().to_owned();
    let board = sous["board_block"].as_str().unwrap_or_default().to_owned();
    let pane = k
        .pane(&block)
        .unwrap_or_else(|| unreachable!("no sous-chef pane {block}: {sous}"));
    assert_eq!(pane.label, "sous-chef · shop");
    assert_eq!(sous["root"], k.repo.display().to_string());
    let board_pane = k
        .pane(&board)
        .unwrap_or_else(|| unreachable!("no board pane {board}: {sous}"));
    assert_eq!(board_pane.label, "board · shop");
    assert_eq!(
        &board_pane.command()[board_pane.command().len() - 2..],
        ["board", "shop"]
    );

    // The sous-chef is the fake Claude, given its brief.
    let run = wait_for("the sous-chef's agent to start", || {
        k.agent_runs()
            .into_iter()
            .find(|r| r["task"] == "shop-sous")
    });
    assert_eq!(run["agent"], "claude");
    assert_eq!(run["mode"], "interactive");
    assert!(
        run["brief"]
            .as_str()
            .is_some_and(|b| b.contains("sous-chef")),
        "{run}"
    );

    // The watcher's tab was asked for, and its process holds watch.pid.
    let watch = k.panes_labelled("kitchn watch");
    assert_eq!(watch.len(), 1);
    assert_eq!(watch[0].command().last().map(String::as_str), Some("watch"));
    let pid = wait_for("the watcher to claim watch.pid", || {
        std::fs::read_to_string(k.kr_home().join("watch.pid")).ok()
    });
    assert_eq!(
        pid.trim(),
        k.pane_pid(&watch[0].block).to_string(),
        "watch.pid names the watcher pane's process"
    );

    // Again: everything is there, so nothing opens and the records stay.
    let opened = opens(&k);
    assert_eq!(opened.len(), 3, "{opened:?}");
    let again = k.start();
    assert!(
        again
            .stdout
            .starts_with("shop is ready: its sous-chef and board are open in Rex\n")
    );
    assert_eq!(opens(&k), opened, "a second kitchn new opened panes");
    let after = read_json(&k.kr_home().join("sous/shop/meta.json"));
    assert_eq!(after["block"], sous["block"]);
    assert_eq!(after["board_block"], sous["board_block"]);
    assert_eq!(k.panes().len(), 4, "owner, watcher, sous-chef, board");
}
