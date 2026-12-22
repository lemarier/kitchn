//! What's new after an update: the watcher, started on a build newer than the
//! sous-chef last received, tells it once; the same build never tells it
//! again; a sous-chef that was off is told when it next starts, and that
//! note counts as received once its agent ran a turn.

use std::fs;

use serde_json::json;

use crate::harness::{Kitchen, PROJECT, wait_for};

/// This build: the end-to-end tests run the kitchn built with them.
const BUILD: &str = env!("CARGO_PKG_VERSION");

/// The start of the note for this build.
fn note() -> String {
    format!("kitchn {BUILD} is installed: New in {BUILD}:")
}

/// The last version the sous-chef received.
fn announced(k: &Kitchen) -> String {
    fs::read_to_string(k.kr_home().join("sous").join(PROJECT).join("announced"))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Makes the sous-chef look as if it last received kitchn `from`: its
/// record says so, and it holds no delivered note for this build.
fn last_heard(k: &Kitchen, from: &str) {
    let dir = k.kr_home().join("sous").join(PROJECT);
    fs::write(dir.join("announced"), format!("{from}\n")).unwrap_or_else(|e| unreachable!("{e}"));
    match fs::remove_file(dir.join("delivered").join(format!("news.{BUILD}"))) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => unreachable!("{e}"),
    }
}

/// How many watchers have run (`rex do watch.lua`).
fn watchers(k: &Kitchen) -> usize {
    k.rex_calls()
        .iter()
        .filter(|c| c.first().is_some_and(|a| a == "do"))
        .count()
}

/// Stops the running watcher, starts another and waits until it runs,
/// which is after it announced.
fn restart_watcher(k: &Kitchen) {
    k.stop_watcher();
    let before = watchers(k);
    k.kitchn(&["watch", "--background"])
        .ok("kitchn watch --background");
    wait_for("the new watcher", || (watchers(k) > before).then_some(()));
}

/// What was typed into the sous-chef's pane.
fn sous_input(k: &Kitchen) -> String {
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    k.pane(&block).map(|p| p.input()).unwrap_or_default()
}

#[test]
fn a_newer_build_tells_the_sous_chef_once_and_an_off_one_on_its_start() {
    let k = Kitchen::new();
    k.start();
    wait_for("the first watcher", || (watchers(&k) > 0).then_some(()));
    // A new sous-chef is told nothing: its brief is current.
    assert_eq!(announced(&k), BUILD);
    let brief = k
        .agent_runs()
        .iter()
        .find_map(|r| r["brief"].as_str().map(str::to_owned))
        .unwrap_or_default();
    assert!(!brief.contains(&note()), "{brief}");
    assert!(!sous_input(&k).contains(&note()), "{}", sous_input(&k));

    // Updated from an older kitchn: the open sous-chef is told once, once
    // kitchn sees its agent running (the fake one starts through a shell
    // and an interpreter first; until then a note waits queued).
    wait_for("the sous-chef's agent to run", || {
        let list = k.kitchn(&["souschef", "list"]).ok("kitchn souschef list");
        list.stdout.contains("\"pane\": \"running\"").then_some(())
    });
    last_heard(&k, "0.0.0");
    restart_watcher(&k);
    let told = wait_for("the note in the sous-chef's pane", || {
        let input = sous_input(&k);
        input.contains(&note()).then_some(input)
    });
    assert!(
        told.contains(
            "Tell each active cook what applies to it, in a line or two, with kitchn tell."
        ),
        "{told}"
    );
    assert_eq!(announced(&k), BUILD);

    // The same build starting again tells nothing.
    restart_watcher(&k);
    assert_eq!(
        sous_input(&k).matches(&note()).count(),
        1,
        "{}",
        sous_input(&k)
    );

    // Off while the update lands, from a build numbered higher: nothing
    // typed; its next start carries it.
    k.kitchn(&["souschef", "off"]).ok("kitchn souschef off");
    last_heard(&k, "999.0.0");
    restart_watcher(&k);
    k.agents(&json!([{"when": note(), "do": [{"stop": "Told the cooks."}]}]));
    let starts = k.agent_runs().len();
    k.kitchn(&["souschef", "on"]).ok("kitchn souschef on");
    let first = wait_for("the sous-chef's start", || {
        k.agent_runs()
            .get(starts..)
            .and_then(|runs| runs.iter().find(|r| r["task"] == format!("{PROJECT}-sous")))
            .and_then(|r| r["brief"].as_str().map(str::to_owned))
    });
    assert!(first.contains(&note()), "{first}");
    // Received once its agent ended that turn: the watcher records it and
    // types nothing.
    wait_for("the sous-chef's turn end", || {
        k.stops()
            .iter()
            .any(|s| s["task"] == format!("{PROJECT}-sous"))
            .then_some(())
    });
    restart_watcher(&k);
    assert_eq!(announced(&k), BUILD);
    assert!(!sous_input(&k).contains(&note()), "{}", sous_input(&k));
}
