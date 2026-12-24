//! Warm builds: a new or reopened cook's worktree starts with a clone of
//! the build output a settled cook left, and its feed says where it came
//! from.

use std::fs;
use std::path::Path;

use serde_json::json;

use crate::harness::Kitchen;

fn feed(k: &Kitchen, id: &str) -> String {
    fs::read_to_string(k.kr_home().join("tasks").join(id).join("activity.jsonl"))
        .unwrap_or_default()
}

/// Build output as Cargo leaves it, saying where it was built.
fn build(wt: &Path) {
    let debug = wt.join("target/debug");
    fs::create_dir_all(debug.join("deps")).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(debug.join(".cargo-lock"), "").unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(debug.join("deps/libshop.rlib"), "built by the first cook")
        .unwrap_or_else(|e| unreachable!("{e}"));
}

#[test]
fn a_new_cook_starts_from_a_settled_cooks_build_output() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "# Cook brief", "do": [{"status": "idle"}]}]));

    // Nothing warm yet: the first cook builds cold, and its feed is quiet.
    let (first, _, first_wt) = k.cook("Add a price label");
    assert!(!first_wt.join("target").exists());
    assert!(
        !feed(&k, &first).contains("build output"),
        "{}",
        feed(&k, &first)
    );

    // Built, but still working: never a source.
    build(&first_wt);
    let (second, _, second_wt) = k.cook("Add a cart page");
    assert!(!second_wt.join("target").exists());

    k.kitchn(&["done", &first, "merged"]).ok("kitchn done");
    let (third, _, third_wt) = k.cook("Add a checkout page");
    let note = feed(&k, &third);
    if !cfg!(target_os = "macos") {
        // Linux clones files, not folders: it builds cold, from no copy.
        assert!(note.contains("cannot clone build output"), "{note}");
        assert!(!third_wt.join("target").exists());
        return;
    }
    let rlib = third_wt.join("target/debug/deps/libshop.rlib");
    assert_eq!(
        fs::read_to_string(&rlib).unwrap_or_default(),
        "built by the first cook"
    );
    assert!(note.contains("build output cloned from"), "{note}");
    assert!(note.contains(&first_wt.display().to_string()), "{note}");
    // A clone, not a link into the first cook's files.
    fs::write(&rlib, "rebuilt").unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        fs::read_to_string(first_wt.join("target/debug/deps/libshop.rlib")).unwrap_or_default(),
        "built by the first cook"
    );
    assert!(!feed(&k, &second).contains("build output"));

    // Reopened after its tab closed, a cook with no build output starts warm
    // too, from the settled one (the third cook still works).
    k.kitchn(&["done", &second, "parked"]).ok("kitchn done");
    k.kitchn(&["tidy", "--confirm"]).ok("kitchn tidy --confirm");
    k.kitchn(&["reopen", &second]).ok("kitchn reopen");
    assert_eq!(
        fs::read_to_string(second_wt.join("target/debug/deps/libshop.rlib")).unwrap_or_default(),
        "built by the first cook"
    );
    assert!(feed(&k, &second).contains("build output cloned from"));
}
