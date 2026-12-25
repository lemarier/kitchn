//! `kitchn status --json | head -c1` in a kitchen with a cook: kitchn ends
//! quietly when its reader goes away, before or while it writes. An answer
//! is delivered whoever reads what `kitchn answer` prints.

use serde_json::json;

use crate::harness::{Kitchen, run_within, wait_for};

#[test]
fn status_into_head_exits_quietly() {
    let k = Kitchen::new();
    k.start();
    k.cook("Show the shop's opening hours");
    let exe = env!("CARGO_BIN_EXE_kitchn");
    let err = k.root().join("status.err");
    // kitchn's own exit status, after the pipe: 0 when it wrote everything
    // before head left, 141 (SIGPIPE) when head left first.
    let script = format!(
        "'{exe}' status --json 2>'{}' | head -c1; echo \" ${{PIPESTATUS[0]}}\"",
        err.display()
    );
    for _ in 0..5 {
        let run = k.shell(&script).ok("the pipeline");
        let (head, code) = run.stdout.split_once(' ').unwrap_or_default();
        assert_eq!(head, "[");
        assert!(matches!(code.trim(), "0" | "141"), "kitchn exited {code}");
        assert_eq!(std::fs::read_to_string(&err).unwrap_or_default(), "");
    }
}

#[test]
fn status_into_a_pipe_already_closed_ends_with_sigpipe_and_no_message() {
    let k = Kitchen::new();
    k.start();
    k.cook("Show the shop's opening hours");
    // The reader is gone before kitchn writes: every run meets the broken
    // pipe, so this fails if kitchn stops handling it.
    let (reader, writer) = std::io::pipe().unwrap_or_else(|e| unreachable!("{e}"));
    drop(reader);
    let out = run_within(
        k.cmd().args(["status", "--json"]),
        Some(writer.into()),
        None,
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(out.status.code(), Some(141));
}

/// A cook that asked whether to show tax: its id and its pane.
fn asking(k: &Kitchen) -> (String, String) {
    k.agents(&json!([{"when": "Show the shop's prices", "do": [
        {"kitchn": ["ask", "With tax?", "--option", "with tax", "--option", "without"]},
        {"status": "idle"}
    ]}]));
    let (id, block, _) = k.cook("Show the shop's prices on the page");
    wait_for("the cook's question", || {
        (k.questions(&id).len() == 1).then_some(())
    });
    k.settle();
    (id, block)
}

/// What was typed into `block`.
fn typed(k: &Kitchen, block: &str) -> String {
    k.pane(block).map(|p| p.input()).unwrap_or_default()
}

/// The sous-chef's pane.
fn sous(k: &Kitchen) -> String {
    k.sous()["block"].as_str().unwrap_or_default().to_owned()
}

/// Fails unless Q1 of `id` was answered "with tax", typed once into its
/// pane `block`, and the sous-chef told.
fn delivered(k: &Kitchen, id: &str, block: &str) {
    let q = k.questions(id).first().cloned().unwrap_or_default();
    assert_eq!(q["answer"], "with tax", "{q}");
    assert!(q["answered_at"].is_string(), "{q}");
    assert!(q["delivering"].is_null(), "{q}");
    let input = typed(k, block);
    assert_eq!(input.matches("(Q1): with tax\n").count(), 1, "{input}");
    let sous = sous(k);
    wait_for("the sous-chef told of the answer", || {
        typed(k, &sous).contains("Q1: with tax").then_some(())
    });
}

#[test]
fn an_answer_nobody_reads_is_delivered() {
    let k = Kitchen::new();
    k.start();
    k.sous_ready("shop");
    let (id, block) = asking(&k);

    // `kitchn answer` prints nothing before it claims the answer: a reader
    // gone from the start is one that went right after the claim.
    let answer = ["answer", "--by", "owner", "--q", "1", &id, "with tax"];
    assert_eq!(k.kitchn_unread(&answer), Some(0));
    delivered(&k, &id, &block);
}

#[test]
fn an_answer_refused_with_nobody_reading_still_fails_and_records_nothing() {
    let k = Kitchen::new();
    k.start();
    let (id, block) = asking(&k);
    let before = typed(&k, &block);

    let answer = ["answer", "--by", "owner", "--q", "7", &id, "with tax"];
    assert_eq!(k.kitchn_unread(&answer), Some(2));
    let q = k.questions(&id).first().cloned().unwrap_or_default();
    assert!(q["answered_at"].is_null(), "{q}");
    assert_eq!(typed(&k, &block), before);
}
