//! What kitchn types reaches an agent's empty prompt or waits: an order
//! told while a dialog covers the prompt is kept and typed once it closes,
//! "told" is said only when the agent started a turn, and a reopened cook's
//! question about how to resume is answered before anything is typed.

use std::time::Duration;

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// The cook's task.
const TASK: &str = "Add a stock count to the shop page";

/// An announcement card over the prompt.
const CARD: &str = include_str!("../fixtures/screens/claude-announcement.txt");

/// What was typed into the pane `block`.
fn typed(k: &Kitchen, block: &str) -> String {
    k.pane(block).map_or_default(|p| p.input())
}

/// Waits until `block`'s screen shows `text`.
fn shows(k: &Kitchen, block: &str, text: &str) {
    wait_for(&format!("{text:?} on the screen"), || {
        let pane = k.pane(block)?;
        std::fs::read_to_string(pane.dir.join("screen"))
            .ok()?
            .contains(text)
            .then_some(())
    });
}

/// The watcher's minute sweep.
fn sweep(k: &Kitchen) {
    k.watcher_kitchn(None, &["deliver", "--pending"])
        .ok("kitchn deliver --pending");
}

#[test]
fn an_order_at_an_empty_prompt_is_told_once_a_turn_started() {
    let k = Kitchen::new();
    k.start();
    let (id, block, _) = k.cook(TASK);
    let told = k.kitchn(&["tell", &id, "rebase it"]).ok("kitchn tell");
    assert_eq!(told.stdout, format!("told {id}\n"));
    assert_eq!(typed(&k, &block), "Order from the sous-chef: rebase it\n");
}

#[test]
fn an_order_no_turn_starts_on_is_not_said_told() {
    let k = Kitchen::new();
    k.start();
    let (id, block, _) = k.cook(TASK);
    k.no_turns();
    let told = k.kitchn(&["tell", &id, "rebase it"]).ok("kitchn tell");
    assert!(
        told.stdout.contains("typed into") && told.stdout.contains("no turn started"),
        "{}",
        told.stdout
    );
    assert!(!told.stdout.contains("told "), "{}", told.stdout);
    assert_eq!(typed(&k, &block).matches("rebase it").count(), 1);
}

#[test]
fn an_order_and_an_answer_told_into_a_dialog_wait_until_it_closes() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": TASK, "do": [
        {"kitchn": ["ask", "Count per size?", "--option", "yes", "--option", "no",
                    "--recommend", "1", "--action", "decision"]},
        {"screen": CARD},
        {"await": "card-closed"}
    ]}]));
    let (id, block, _) = k.cook(TASK);
    shows(&k, &block, "What's new in Claude Code");

    let told = k.kitchn(&["tell", &id, "rebase it"]).ok("kitchn tell");
    assert!(
        told.stdout.starts_with("queued: the pane shows a dialog"),
        "{}",
        told.stdout
    );
    let answered = k
        .kitchn_as("shop-sous", &["answer", &id, "yes"])
        .ok("kitchn answer");
    assert!(
        answered
            .stdout
            .contains("waiting to deliver: the pane shows a dialog"),
        "{}",
        answered.stdout
    );
    sweep(&k);
    assert_eq!(typed(&k, &block), "", "typed into the card");
    // Reopening it says the same, as a failure.
    let reopened = k.kitchn(&["reopen", &id]);
    assert_eq!(reopened.code, Some(2), "{}", reopened.stdout);
    assert!(
        reopened.stderr.contains("the pane shows a dialog"),
        "{}",
        reopened.stderr
    );

    k.let_go("card-closed");
    wait_for("the orders typed once the card closed", || {
        sweep(&k);
        let input = typed(&k, &block);
        input.contains("(Q1): yes\n").then_some(())
    });
    sweep(&k);
    let input = typed(&k, &block);
    let lines: Vec<&str> = input.lines().collect();
    assert_eq!(
        lines,
        [
            "Order from the sous-chef: rebase it",
            "Answer from the sous-chef (Q1): yes"
        ]
    );
}

/// A cook's step that asks its sous-chef how many cents.
fn asks_cents() -> Value {
    json!({"kitchn": ["ask", "How many cents?", "--option", "5000", "--option", "7500",
                      "--recommend", "1", "--action", "decision"]})
}

#[test]
fn an_answer_and_an_order_reach_a_cook_whose_prompt_is_shaded() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": TASK, "shaded": true, "do": [asks_cents()]}]));
    let (id, block, _) = k.cook_with(&["--agent", "codex"], TASK);
    // Idle is reported last, once Q1 was asked and the prompt drawn again
    // under it: before that, an answer would come too early.
    wait_for("the cook to wait for its answer at its prompt", || {
        let asked = k.questions(&id).len() == 1;
        let status = k.kitchn(&["status", &id]).ok("kitchn status").stdout;
        (asked && status.contains("blocked:question")).then_some(())
    });
    shows(&k, &block, "48;2;65;69;76");

    let answered = k
        .kitchn_as("shop-sous", &["answer", &id, "5000"])
        .ok("kitchn answer");
    assert!(
        !answered.stdout.contains("waiting to deliver"),
        "{}",
        answered.stdout
    );
    assert_eq!(typed(&k, &block), "Answer from the sous-chef (Q1): 5000\n");
    let told = k.kitchn(&["tell", &id, "rebase it"]).ok("kitchn tell");
    assert_eq!(told.stdout, format!("told {id}\n"));
}

#[test]
fn a_cook_whose_answer_is_not_typed_yet_is_not_said_working() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": TASK, "do": [
        asks_cents(),
        {"status": "idle"},
        {"screen": CARD},
        {"await": "card-closed"}
    ]}]));
    let (id, block, _) = k.cook(TASK);
    shows(&k, &block, "What's new in Claude Code");
    k.kitchn_as("shop-sous", &["answer", &id, "5000"])
        .ok("kitchn answer");

    let status = || k.kitchn(&["status"]).ok("kitchn status").stdout;
    let waits = status();
    assert!(
        waits.contains("WAITING\n") && !waits.contains("WORKING\n"),
        "{waits}"
    );
    assert!(
        waits.contains("waiting to deliver: the pane shows a dialog"),
        "{waits}"
    );

    k.let_go("card-closed");
    wait_for("the answer typed once the card closed", || {
        sweep(&k);
        typed(&k, &block).contains("(Q1): 5000\n").then_some(())
    });
    let works = status();
    assert!(
        works.contains("WORKING\n") && !works.contains("waiting to deliver"),
        "{works}"
    );
}

#[test]
fn settling_waits_for_a_flush_that_names_the_kitchen_in_its_environment_only() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": TASK, "do": [{"screen": CARD}, {"await": "card-closed"}]}]));
    let (id, block, _) = k.cook(TASK);
    shows(&k, &block, "What's new in Claude Code");
    k.kitchn(&["tell", &id, "rebase it"]).ok("kitchn tell");
    // As a hook starts it: it waits for the card to close.
    let mut flush = k
        .cmd()
        .args(["flush", &id])
        .current_dir(k.kr_home())
        .spawn()
        .unwrap_or_else(|e| unreachable!("{e}"));
    let ended = std::thread::scope(|s| {
        // The card holds the flush: a settle that misses it returns before
        // this lets go.
        s.spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            k.let_go("card-closed");
        });
        k.settle();
        flush.try_wait().unwrap_or_else(|e| unreachable!("{e}"))
    });
    assert!(ended.is_some_and(|s| s.success()), "{ended:?}");
    assert_eq!(typed(&k, &block).matches("rebase it").count(), 1);
}

#[test]
fn a_reopened_cook_resumes_its_full_session_and_takes_the_next_order() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "", "args": "--continue", "do": [{"resume_question": true}]},
        {"when": TASK, "do": [{"commit": "stock.txt"}, {"report": "done"}]}
    ]));
    let (id, block, _) = k.cook(TASK);
    k.kitchn(&["done", &id, "closing it"]).ok("kitchn done");
    k.kitchn(&["tidy", "--confirm"]).ok("kitchn tidy --confirm");
    assert!(k.pane(&block).is_none(), "tidy left the pane");

    let reopened = k.kitchn(&["reopen", &id]).ok("kitchn reopen");
    let block = reopened
        .stdout
        .trim()
        .split('\t')
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    // Answered on purpose, before reopen returned.
    let chosen: Vec<Value> = k
        .resume_choices()
        .iter()
        .map(|c| c["chose"].clone())
        .collect();
    assert_eq!(chosen, ["Resume full session as-is"]);

    let told = k.kitchn(&["tell", &id, "rebase it"]).ok("kitchn tell");
    assert_eq!(told.stdout, format!("told {id}\n"));
    assert!(
        typed(&k, &block).ends_with("Order from the sous-chef: rebase it\n"),
        "{}",
        typed(&k, &block)
    );
}

#[test]
fn an_order_sent_to_the_sous_chef_waits_out_its_dialog() {
    let k = Kitchen::new();
    k.agents(&json!([{"when": "", "args": "shop-sous", "do": []}]));
    k.start();
    k.sous_ready("shop");
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let pane = k
        .pane(&block)
        .unwrap_or_else(|| unreachable!("no sous-chef pane"));
    let screen = pane.dir.join("screen");
    let draw = |text: &str| {
        use std::io::Write as _;
        std::fs::File::options()
            .append(true)
            .open(&screen)
            .and_then(|mut f| writeln!(f, "\n{text}"))
            .unwrap_or_else(|e| unreachable!("{e}"));
    };
    draw(CARD);
    let before = pane.input();
    let shop = k.repo.display().to_string();
    let sent = k
        .kitchn(&["souschef", "-C", &shop, "tell", "Is #9 merged?"])
        .ok("kitchn souschef tell");
    assert!(
        sent.stdout.contains("queued for") && sent.stdout.contains("the pane shows a dialog"),
        "{}",
        sent.stdout
    );
    assert_eq!(pane.input(), before, "typed into the card");

    // The card closes: the next line takes the waiting one along.
    draw(include_str!("../fixtures/screens/claude-prompt.txt"));
    k.kitchn(&["souschef", "-C", &shop, "tell", "And #10?"])
        .ok("kitchn souschef tell");
    wait_for("both messages in the pane", || {
        k.kitchn(&["souschef", "-C", &shop, "ensure"]);
        let input = pane.input();
        (input.contains("Is #9 merged?") && input.contains("And #10?")).then_some(())
    });
}

#[test]
fn an_order_told_while_a_cook_reopens_waits_for_its_resume_question() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "", "args": "--continue", "do": [
            {"screen": CARD}, {"await": "loaded"}, {"resume_question": true}
        ]},
        {"when": TASK, "do": [{"commit": "stock.txt"}, {"report": "done"}]}
    ]));
    let (id, old, _) = k.cook(TASK);
    k.kitchn(&["done", &id, "closing it"]).ok("kitchn done");
    k.kitchn(&["tidy", "--confirm"]).ok("kitchn tidy --confirm");
    std::thread::scope(|s| {
        let reopening = s.spawn(|| k.kitchn(&["reopen", &id]));
        let block = wait_for("the new tab in the record", || {
            let block = k.task(&id)["block"].as_str()?.to_owned();
            (block != old).then_some(block)
        });
        // Not even looked at: the pane is the reopen's until it settles.
        let told = k.kitchn(&["tell", &id, "rebase it"]).ok("kitchn tell");
        assert!(
            told.stdout
                .starts_with("queued: another kitchn is using the pane"),
            "{}",
            told.stdout
        );
        k.let_go("loaded");
        reopening
            .join()
            .unwrap_or_else(|_| unreachable!("reopen panicked"))
            .ok("kitchn reopen");
        assert_eq!(
            k.resume_choices()
                .iter()
                .map(|c| c["chose"].clone())
                .collect::<Vec<Value>>(),
            ["Resume full session as-is"]
        );
        sweep(&k);
        assert_eq!(typed(&k, &block).matches("rebase it").count(), 1);
    });
}

/// Claude at work: no prompt box on the screen.
const AT_WORK: &str = "⏺ Reading the plan\n  1. the page\n  2. the count\n  3. the sizes\n  \
     4. the tests\n  5. the docs\n  6. the notes\n  7. the review\n\n✻ Brewing… (12s · esc to interrupt)";

#[test]
fn an_answer_given_during_a_turn_is_typed_as_the_turn_ends() {
    let k = Kitchen::new();
    k.agents(&json!([{"when": "", "do": [
        {"screen": AT_WORK},
        {"await": "turn-over"},
        {"stop": "The question is on the board."}
    ]}]));
    k.start();
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    shows(&k, &block, "Brewing");
    k.kitchn_as(
        "shop-sous",
        &[
            "ask",
            "Post the review?",
            "--option",
            "post",
            "--option",
            "edit",
        ],
    )
    .ok("kitchn ask");
    k.kitchn(&["answer", "--by", "owner", "--q", "1", "shop-sous", "post"])
        .ok("kitchn answer");
    assert_eq!(typed(&k, &block), "", "typed into a turn with no prompt");

    // No sweep runs here: the turn's end alone delivers it.
    k.let_go("turn-over");
    wait_for("the answer typed once the turn ended", || {
        typed(&k, &block).contains("(Q1): post\n").then_some(())
    });
    k.settle();
    assert_eq!(typed(&k, &block).matches("(Q1): post").count(), 1);
}
