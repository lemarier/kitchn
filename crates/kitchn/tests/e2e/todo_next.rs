//! An idle sous-chef is handed the next of its own to-dos, the one the
//! owner asked for included: not right after its turn, not while the
//! machine is busy, once, and the list and the board say which it was.

use serde_json::json;

use crate::compact::{age_its_turn, typed};
use crate::harness::{Kitchen, PROJECT, wait_for};

/// The lines that hand the sous-chef a to-do.
fn handed(k: &Kitchen) -> Vec<String> {
    typed(k)
        .lines()
        .filter(|l| l.starts_with("kitchn todo: next on your list"))
        .map(str::to_owned)
        .collect()
}

/// The watcher's run.
fn watcher_runs(k: &Kitchen) {
    k.watcher_kitchn(None, &["todo", "next", "--confirm"])
        .ok("kitchn todo next --confirm");
}

/// Waits until `kitchn todo next` says `what`.
fn wait_says(k: &Kitchen, what: &str) {
    wait_for(what, || {
        let said = k.kitchn(&["todo", "next"]).ok("kitchn todo next").stdout;
        said.contains(what).then_some(())
    });
}

#[test]
fn an_idle_sous_chef_is_handed_its_next_to_do_once() {
    let k = Kitchen::new();
    k.agents(&json!([{ "when": "sous-chef", "do": [
        { "stop": "Ready." },
        { "status": "idle" },
    ]}]));
    k.start();
    wait_says(&k, "shop: not now: no to-do left to hand over");
    k.kitchn(&["todo", "add", "approve the invoice"])
        .ok("the owner's own");
    k.kitchn_as("shop-sous", &["todo", "add", "rerun the check"])
        .ok("the sous-chef's");
    k.kitchn(&[
        "todo",
        "add",
        "file the login issue",
        "--for",
        "sous-chef",
        "--due",
        "2h",
    ])
    .ok("one the owner gives it");

    // Its turn has only just ended.
    wait_says(&k, "shop: not now: its last turn ended a moment ago");
    watcher_runs(&k);
    age_its_turn(&k);
    // A busy machine: no room for what it would start.
    k.set_load("load 9");
    wait_says(&k, "shop: not now: load 9.00 per core");
    watcher_runs(&k);
    assert_eq!(handed(&k), Vec::<String>::new());
    k.set_load("idle");
    wait_says(&k, "shop: would be handed to-do 3: file the login issue");
    assert_eq!(handed(&k), Vec::<String>::new(), "only said");

    // Neither a worker nor another project's sous-chef hands it anything.
    k.add_project("mill");
    k.kitchn_as("mill-sous", &["todo", "next", "--confirm"]);
    assert_eq!(handed(&k), Vec::<String>::new());

    watcher_runs(&k);
    watcher_runs(&k);
    let lines = handed(&k);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("to-do 3: file the login issue."),
        "{lines:?}"
    );
    let list = k.kitchn(&["todo", "list"]).ok("kitchn todo list").stdout;
    assert!(
        list.contains("3  sous-chef  file the login issue  (last handed, due in "),
        "{list}"
    );
    k.board_shows(
        PROJECT,
        "shop sous-chef: idle: handed its to-do 3: file the login issue",
    );
}

#[test]
fn a_worker_hands_out_no_to_do() {
    let k = Kitchen::new();
    k.start();
    let (cook, ..) = k.cook("Print a price label");
    let block = k.task(&cook)["block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let args = ["todo", "next", "--confirm"];
    // Its KR_TASK unset, its pane still says who it is.
    for refused in [
        k.kitchn_as(&cook, &args),
        k.kitchn_from_block(&block, &args),
    ] {
        assert_ne!(refused.code, Some(0), "{}", refused.stdout);
        assert!(
            refused
                .stderr
                .contains("is a worker: it hands out no to-do"),
            "{}",
            refused.stderr
        );
    }
}
