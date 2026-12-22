//! A reopened cook's question about how to resume is answered before
//! anything is typed into its pane.

use serde_json::{Value, json};

use crate::harness::Kitchen;

/// The cook's task.
const TASK: &str = "Add a stock count to the shop page";

/// What was typed into the pane `block`.
fn typed(k: &Kitchen, block: &str) -> String {
    k.pane(block).map(|p| p.input()).unwrap_or_default()
}

#[test]
fn a_reopened_cook_resumes_its_full_session() {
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

    assert!(
        typed(&k, &block).trim().is_empty(),
        "only keys: {}",
        typed(&k, &block)
    );
}
