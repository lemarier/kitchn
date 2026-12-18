//! A cook's question reaches the sous-chef, shows on the status, and the
//! answer is typed into the cook's pane and recorded; the keeps-closing
//! notice is the owner's alone to answer; an answer is delivered once, to
//! the question it names, and one with nothing open is refused.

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
            .find(|l| l.trim_start().starts_with(&id) && l.contains("blocked:question"))
            .map(str::to_owned)
    });
    // With its agent and state.
    assert!(status.contains("  claude  blocked:question"), "{status}");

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

#[test]
fn an_answer_is_delivered_once_and_only_to_the_question_it_names() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": "List the shop's opening hours", "do": [
        {"kitchn": ["ask", "Weekdays only?"]},
        {"kitchn": ["ask", "Show holidays?"]},
        {"status": "idle"}
    ]}]));
    let (id, block, _) = k.cook("List the shop's opening hours on the page");
    let asked = wait_for("both questions", || {
        let qs = k.questions(&id);
        (qs.len() == 2).then_some(qs)
    });
    let second = asked[1]["n"].to_string();
    let cook = k
        .pane(&block)
        .unwrap_or_else(|| unreachable!("no cook pane"));
    let sous_block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let sous = k
        .pane(&sous_block)
        .unwrap_or_else(|| unreachable!("no sous-chef pane"));
    // Both questions typed into the sous-chef's pane, each with its Enter,
    // before anything is compared.
    wait_for("both questions in the sous-chef's pane", || {
        let shown = sous.input();
        (shown
            .lines()
            .filter(|l| l.contains("kitchn question from"))
            .count()
            == 2
            && shown.ends_with('\n'))
        .then_some(())
    });

    // A numbered answer answers that question alone.
    k.kitchn_as("shop-sous", &["answer", "--q", &second, &id, "no holidays"])
        .ok("the numbered answer");
    let after = k.questions(&id);
    assert!(after[0]["answered_at"].is_null(), "{after:?}");
    assert_eq!(after[1]["answer"], "no holidays");
    let typed = format!("(Q{second}): no holidays\n");
    assert_eq!(
        cook.input().matches(&typed).count(),
        1,
        "{:?}",
        cook.input()
    );

    // Answering it again is refused with its answer, and nothing is typed
    // into either pane.
    let typed = || (cook.input(), sous.input());
    let before = typed();
    let again = k.kitchn_as(
        "shop-sous",
        &["answer", "--q", &second, &id, "holidays too"],
    );
    assert_eq!(again.code, Some(2), "answered twice: {}", again.stdout);
    assert!(
        again
            .stderr
            .contains(&format!("Q{second} is already answered: no holidays")),
        "{}",
        again.stderr
    );
    assert_eq!(typed(), before, "a refused answer was typed");
    assert_eq!(k.questions(&id)[1]["answer"], "no holidays");

    // An unnumbered answer takes the one still open; then none is left.
    k.kitchn_as("shop-sous", &["answer", &id, "weekdays only"])
        .ok("the open question's answer");
    assert_eq!(k.questions(&id)[0]["answer"], "weekdays only");
    let before = typed();
    let none = k.kitchn_as("shop-sous", &["answer", &id, "and Sundays"]);
    assert_eq!(none.code, Some(2), "answered nothing: {}", none.stdout);
    assert!(
        none.stderr.contains(&format!("{id} has no open question")),
        "{}",
        none.stderr
    );
    assert_eq!(typed(), before, "an answer to nothing was typed");
}
