//! A cook's question reaches the sous-chef, shows on the status, and the
//! answer is typed into the cook's pane and recorded; the keeps-closing
//! notice is the owner's alone to answer.

use serde_json::json;

use crate::harness::{Kitchen, wait_for};

/// What the cook asks.
const QUESTION: &str = "Show prices with or without tax?";

#[test]
fn a_cooks_question_is_answered_into_its_pane() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "Show the shop's prices", "do": [
        {"kitchn": ["ask", QUESTION, "--option", "with tax", "--option", "without",
                    "--recommend", "1", "--action", "decision"]},
        {"status": "idle"}
    ]}]));
    let (id, block, _) = k.cook("Show the shop's prices on the page");

    // The question reaches the sous-chef's pane and the status.
    let sous_block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let sous = k
        .pane(&sous_block)
        .unwrap_or_else(|| unreachable!("no sous-chef pane"));
    wait_for("the question in the sous-chef's pane", || {
        sous.input().contains(QUESTION).then_some(())
    });
    let asked = k.questions(&id);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0]["text"], QUESTION);
    assert_eq!(asked[0]["options"], json!(["with tax", "without"]));
    assert!(asked[0]["answered_at"].is_null());
    let status = wait_for("status to show the question", || {
        let run = k.kitchn(&["status"]).ok("kitchn status");
        run.stdout
            .lines()
            .find(|l| l.starts_with(&id) && l.contains("blocked:question"))
            .map(str::to_owned)
    });
    assert!(status.contains("cook"), "{status}");

    // The sous-chef answers: typed into the cook's pane, and recorded.
    k.kitchn_as("shop-sous", &["answer", &id, "with tax"])
        .ok("kitchn answer");
    let cook = k
        .pane(&block)
        .unwrap_or_else(|| unreachable!("no cook pane"));
    assert!(
        cook.input().contains("with tax\n"),
        "not typed into the cook's pane: {:?}",
        cook.input()
    );
    let answered = k.questions(&id);
    assert_eq!(answered[0]["answer"], "with tax");
    assert!(answered[0]["answered_at"].is_string());
    let status = k.kitchn(&["status"]).ok("kitchn status");
    assert!(
        !status.stdout.contains("blocked:question"),
        "{}",
        status.stdout
    );
}

#[test]
fn only_the_owner_answers_the_keeps_closing_notice() {
    let k = Kitchen::new();
    k.start();
    let (cook, _, _) = k.cook("Tidy the shop's footer");
    // The sous-chef keeps closing: keep-alive reopens it until the cap,
    // then asks the owner instead.
    for _ in 0..3 {
        let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
        k.close_pane(&block);
        k.kitchn(&["souschef", "ensure", "--all"])
            .ok("kitchn souschef ensure --all");
    }
    let notice = wait_for("the keeps-closing notice", || {
        k.questions("shop-sous")
            .into_iter()
            .find(|q| q["answered_at"].is_null())
    });
    let n = notice["n"].to_string();

    // A worker cannot answer it, nor can the sous-chef as itself.
    for who in [cook.as_str(), "shop-sous"] {
        let run = k.kitchn_as(who, &["answer", "--q", &n, "shop-sous", "reopen it"]);
        assert_eq!(run.code, Some(2), "{who} answered: {}", run.stdout);
        assert!(
            run.stderr.contains(&format!("only the owner answers Q{n}")),
            "{who}: {}",
            run.stderr
        );
    }
    assert!(
        k.questions("shop-sous")
            .iter()
            .any(|q| q["n"] == notice["n"] && q["answered_at"].is_null())
    );

    // The owner can.
    k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        &n,
        "shop-sous",
        "reopen it",
    ])
    .ok("the owner's answer");
    assert!(
        k.questions("shop-sous")
            .iter()
            .any(|q| q["n"] == notice["n"] && q["answered_at"].is_string())
    );
}
