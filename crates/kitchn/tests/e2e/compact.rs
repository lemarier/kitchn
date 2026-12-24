//! A sous-chef whose context grew past the threshold is compacted while it
//! is quiet: not right after its turn, not while a dialog waits in its
//! pane, once, with kitchn's own facts; and after it the session-start hook
//! hands the agent kitchn's record and the board says so. A worker cannot
//! ask for it, nor another project's sous-chef, and the setting turns it off.

use std::fs;

use serde_json::json;

use crate::harness::{Kitchen, PROJECT, wait_for};

/// What was typed into the sous-chef's pane.
pub fn typed(k: &Kitchen) -> String {
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    k.pane(&block).map(|p| p.input()).unwrap_or_default()
}

/// `kitchn souschef compact`'s word on the sous-chef.
fn says(k: &Kitchen) -> String {
    k.kitchn(&["souschef", "compact"])
        .ok("kitchn souschef compact")
        .stdout
}

/// Waits until `kitchn souschef compact` says `what`.
fn wait_says(k: &Kitchen, what: &str) {
    wait_for(what, || says(k).contains(what).then_some(()));
}

/// The watcher's run.
fn watcher_runs(k: &Kitchen) {
    k.watcher_kitchn(None, &["souschef", "compact", "--confirm"])
        .ok("kitchn souschef compact --confirm");
}

/// Makes the sous-chef's last turn one of long ago.
pub fn age_its_turn(k: &Kitchen) {
    let dir = k.kr_home().join("tasks").join("shop-sous");
    let write = |file: &str, text: &str| {
        fs::write(dir.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
    };
    write("prompt.at", "2026-01-01T00:00:00.000Z");
    write(
        "turn.json",
        &json!({ "at": "2026-01-01T00:01:00.000Z", "message": "Done." }).to_string(),
    );
}

#[test]
fn a_full_context_is_compacted_at_a_quiet_moment_with_kitchns_record() {
    let k = Kitchen::new();
    k.agents(&json!([{ "when": "sous-chef", "do": [
        { "context": 75 },
        { "stop": "The price label is next." },
        { "status": "idle" },
        { "screen": "How do you want to go on?\n❯ 1. From a summary\n  2. As it is\nEnter to confirm · Esc to cancel" },
        { "await": "answered" },
        { "await": "compacting" },
        { "compacted": true },
    ]}]));
    k.start();
    // `/compact` starts no turn in a real agent.
    k.no_turns();
    let dir = k.kr_home().join("sous").join(PROJECT);
    fs::write(
        dir.join("journal.md"),
        "# Sous-chef journal: acme/shop\n\n- decided to ship the price label first\n",
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    k.kitchn(&["todo", "add", "renew the shop's domain"])
        .ok("kitchn todo add");

    // Its turn has only just ended.
    wait_says(&k, "shop: not now: its last turn ended a moment ago");
    age_its_turn(&k);
    // A dialog waits: Enter there would choose something.
    wait_says(&k, "shop: not now: the pane shows a dialog");
    watcher_runs(&k);
    assert!(!typed(&k).contains("/compact"), "{}", typed(&k));
    k.let_go("answered");
    wait_says(&k, "shop: would be compacted now");
    assert!(!typed(&k).contains("/compact"), "only said: {}", typed(&k));

    // A worker does not decide it.
    k.agents(&json!([]));
    let (cook, ..) = k.cook("Print a price label");
    let refused = k.kitchn_as(&cook, &["souschef", "compact", "--confirm"]);
    assert_ne!(refused.code, Some(0), "{}", refused.stdout);

    wait_says(&k, "shop: would be compacted now");
    watcher_runs(&k);
    let input = typed(&k);
    let line = input
        .lines()
        .find(|l| l.starts_with("/compact "))
        .unwrap_or_else(|| unreachable!("no /compact line: {input}"));
    assert!(line.contains(&format!("open task: {cook} (cook")), "{line}");
    assert!(line.contains("renew the shop's domain"), "{line}");
    assert!(
        line.contains("decided to ship the price label first"),
        "{line}"
    );
    assert!(line.chars().count() <= 700, "typed, not pasted: {line}");
    // Asked once, however often the watcher looks.
    watcher_runs(&k);
    assert_eq!(typed(&k).matches("/compact ").count(), 1);

    k.let_go("compacting");
    let log = k.fakes().join("compactions.jsonl");
    let carried = wait_for("the hook after the compaction", || {
        fs::read_to_string(&log).ok().filter(|t| t.ends_with('\n'))
    });
    for part in [
        "decided to ship the price label first",
        "renew the shop's domain",
        cook.as_str(),
        "## Pending questions",
    ] {
        assert!(carried.contains(part), "{part}: {carried}");
    }
    // The board, as the owner sees it: asked, then done.
    for text in [
        "shop sous-chef: quiet with its context 75% full, 250k tokens: asked claude to compact it",
        "shop sous-chef: its conversation was compacted (it was 75% full, 250k tokens)",
    ] {
        k.board_shows(PROJECT, text);
    }
}

#[test]
fn a_sous_chef_cannot_compact_another_projects() {
    let k = Kitchen::new();
    k.agents(&json!([{ "when": "sous-chef", "do": [
        { "context": 75 },
        { "stop": "Ready." },
    ]}]));
    k.start();
    k.no_turns();
    k.add_project("mill");
    wait_says(&k, "shop: not now: its last turn ended a moment ago");
    age_its_turn(&k);
    wait_says(&k, "shop: would be compacted now");
    // The other project's sous-chef neither compacts it nor is told of it.
    let other = k.kitchn_as("mill-sous", &["souschef", "compact", "--confirm"]);
    assert!(!other.stdout.contains("shop"), "{}", other.stdout);
    assert!(!typed(&k).contains("/compact"), "{}", typed(&k));
    k.kitchn_as("shop-sous", &["souschef", "compact", "--confirm"])
        .ok("its own");
    assert_eq!(typed(&k).matches("/compact ").count(), 1);
}

#[test]
fn zero_turns_it_off() {
    let k = Kitchen::new();
    k.start();
    let path = k.kr_home().join("config.json");
    let mut config = crate::harness::read_json(&path);
    config["compactAtPercent"] = 0.into();
    fs::write(&path, config.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(says(&k).starts_with("off: compactAtPercent is 0"));
    watcher_runs(&k);
    assert!(!typed(&k).contains("/compact"), "{}", typed(&k));
}
