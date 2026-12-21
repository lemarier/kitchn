//! `kitchn land`: a cook's reviewed branch reaches origin only through the
//! pass, a read-only agent that judges the history; a send back blocks the
//! push and tells the sous-chef.

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

const TASK: &str = "Add a basket to the shop";

/// The cook commits and reports; the inspector and the pass answer as
/// told.
fn brigade(pass: &str) -> Value {
    json!([
        {"when": "# Pass brief", "do": [{"result": pass}]},
        {"when": "# Inspector brief", "do": [{"result": "Verdict: sound"}]},
        {"when": TASK, "do": [
            {"commit": "basket.txt"},
            {"report": "done"},
            {"status": "idle"}
        ]}
    ])
}

/// A cook that finished, and its head; the house's check command looks for
/// the cook's file in a clean checkout of the head.
fn cooked(k: &Kitchen) -> (String, String) {
    let path = k.kr_home().join("config.json");
    let mut config: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    config["checkCommand"] = json!("test -f basket.txt");
    std::fs::write(&path, config.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    let (id, _, wt) = k.cook(TASK);
    wait_for("the cook's report", || {
        std::fs::read_to_string(wt.join(".kr-report.md")).ok()
    });
    (id, k.git(&wt, &["rev-parse", "HEAD"]))
}

/// Records `head` as reviewed, as the sous-chef does from its own pane.
fn review(k: &Kitchen, id: &str, head: &str) {
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    assert!(block.starts_with("block:"), "the sous-chef has a pane");
    k.kitchn_from_pane("shop-sous", &block, &["land", id, "--reviewed", head])
        .ok("kitchn land --reviewed from the sous-chef's pane");
}

fn origin_main(k: &Kitchen) -> String {
    k.git(&k.root().join("remote/shop.git"), &["rev-parse", "main"])
}

fn pass_runs(k: &Kitchen) -> Vec<Value> {
    k.agent_runs()
        .into_iter()
        .filter(|r| r["rule"] == "# Pass brief")
        .collect()
}

#[test]
fn an_inspected_branch_lands_through_the_pass() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade("Verdict: pass"));
    let (id, head) = cooked(&k);
    let before = origin_main(&k);

    // Nothing reviewed yet: refused before any agent runs.
    let run = k.kitchn(&["land", &id]);
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    assert!(
        run.stderr.contains("has no reviewed head"),
        "{}",
        run.stderr
    );
    let dry = k.kitchn(&["land", &id, "--dry-run"]);
    assert_eq!(dry.code, Some(1), "a refused dry run fails: {}", dry.stderr);
    assert!(pass_runs(&k).is_empty());

    // An inspection records nothing: only the sous-chef says it was reviewed.
    let insp = k.kitchn_as(&id, &["inspect", &id]).ok("kitchn inspect");
    assert!(insp.stdout.starts_with(&format!("{id}-inspect-1")));
    wait_for("the inspection", || {
        let t = k.task(&format!("{id}-inspect-1"));
        k.agent_runs()
            .iter()
            .any(|r| r["rule"] == "# Inspector brief")
            .then_some(t)
    });
    assert!(k.task(&id)["reviewed_head"].is_null());
    let run = k.kitchn(&["land", &id]);
    assert!(
        run.stderr.contains("has no reviewed head"),
        "{}",
        run.stderr
    );
    // Neither the owner's terminal, the cook, nor the sous-chef's id from
    // another pane records a review.
    for run in [
        k.kitchn(&["land", &id, "--reviewed", &head]),
        k.kitchn_as(&id, &["land", &id, "--reviewed", &head]),
        k.kitchn_as("shop-sous", &["land", &id, "--reviewed", &head]),
    ] {
        assert_ne!(run.code, Some(0), "{}", run.stdout);
        assert!(
            run.stderr.contains("sous-chef records a review"),
            "{}",
            run.stderr
        );
    }
    assert!(k.task(&id)["reviewed_head"].is_null());
    review(&k, &id, &head);
    assert_eq!(k.task(&id)["reviewed_head"], head.as_str());
    assert_eq!(k.task(&id)["reviewed_onto"], "main");

    let dry = k
        .kitchn(&["land", &id, "--dry-run"])
        .ok("kitchn land --dry-run");
    assert!(
        dry.stdout.contains("would land: 1 commit onto main"),
        "{}",
        dry.stdout
    );
    assert_eq!(origin_main(&k), before, "a dry run pushes nothing");
    let runs = pass_runs(&k);
    assert_eq!(runs.len(), 1);
    let pass = runs.first().cloned().unwrap_or_default();
    assert_eq!(pass["mode"], "headless");
    let argv: Vec<&str> = pass["argv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        argv.windows(2).any(|w| w == ["--model", "sonnet"]),
        "the pass runs on its station's default model: {argv:?}"
    );
    assert!(
        pass["brief"]
            .as_str()
            .is_some_and(|b| b.contains("feat: add basket.txt")),
        "the pass reads the outgoing commits"
    );

    let landed = k.kitchn(&["land", &id]).ok("kitchn land");
    assert!(
        landed
            .stdout
            .contains(&format!("landed: 1 commit onto main at {head}")),
        "{}",
        landed.stdout
    );
    assert_eq!(origin_main(&k), head);
    assert_eq!(pass_runs(&k).len(), 2, "each landing runs the pass afresh");
    assert_eq!(k.task(&id)["landed"]["head"], head.as_str());
}

#[test]
fn a_send_back_blocks_the_push_and_tells_the_sous_chef() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade(
        "Verdict: send back\nReasons:\n- basket: the body does not say why (PASS-REASON)",
    ));
    let (id, head) = cooked(&k);
    let before = origin_main(&k);
    review(&k, &id, &head);

    let run = k.kitchn(&["land", &id]);
    assert_eq!(run.code, Some(1), "{}", run.stdout);
    assert!(run.stderr.contains("PASS-REASON"), "{}", run.stderr);
    assert_eq!(origin_main(&k), before, "nothing was pushed");
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    wait_for("the send back in the sous-chef's pane", || {
        k.pane(&block)
            .map(|p| p.input())
            .filter(|i| i.contains("the pass sent back") && i.contains("PASS-REASON"))
    });
}

#[test]
fn a_commit_that_is_not_formatted_is_named_before_the_pass() {
    let k = Kitchen::new();
    k.start();
    // A Rust project needs no setting: kitchn's own check runs `cargo`.
    k.fake_program(
        "cargo",
        "case \"$1\" in\n  fmt) test ! -f ugly.rs || { echo 'Diff in ugly.rs'; exit 1; } ;;\n  check) ;;\n  *) exit 9 ;;\nesac",
    );
    k.agents(&json!([
        {"when": "# Pass brief", "do": [{"result": "Verdict: pass"}]},
        {"when": TASK, "do": [
            {"commit": "Cargo.toml"},
            {"commit": "basket.txt"},
            {"commit": "ugly.rs"},
            {"commit": "lamp.txt"},
            {"report": "done"},
            {"status": "idle"}
        ]}
    ]));
    let (id, head) = cooked(&k);
    let before = origin_main(&k);
    review(&k, &id, &head);
    let ugly = k.git(
        &k.root().join("src/shop"),
        &["rev-parse", "--short=12", &format!("{head}~1")],
    );

    // The cook's own run of the check says the same as the landing's.
    for run in [
        k.kitchn_as(&id, &["land", &id, "--commits"]),
        k.kitchn(&["land", &id]),
    ] {
        assert_eq!(run.code, Some(1), "{}", run.stdout);
        assert!(
            run.stderr.contains(&format!("{ugly} feat: add ugly.rs: ")),
            "{}",
            run.stderr
        );
        assert!(run.stderr.contains("Diff in ugly.rs"), "{}", run.stderr);
    }
    assert!(pass_runs(&k).is_empty(), "no agent ran");
    assert_eq!(origin_main(&k), before);
}
