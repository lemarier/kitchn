//! A headless run's end reaches its project's sous-chef: one line, through
//! the outbox, when a research finishes or fails.

use serde_json::json;

use crate::harness::{Kitchen, wait_for};

/// What was typed into shop's sous-chef pane.
fn typed_into_sous(k: &Kitchen) -> String {
    let block = k.sous_of("shop")["block"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    k.pane(&block).map(|p| p.input()).unwrap_or_default()
}

/// `kitchn research` from shop's checkout: the task's id and result path.
fn research(k: &Kitchen, question: &str) -> (String, String) {
    let run = k
        .kitchn_in(&k.repo, None, &["research", question])
        .ok("kitchn research");
    let mut words = run.stdout.trim().split('\t');
    let id = words.next().unwrap_or_default().to_owned();
    let out = words.nth(1).unwrap_or_default().to_owned();
    assert!(!id.is_empty() && !out.is_empty(), "{}", run.stdout);
    (id, out)
}

#[test]
fn a_finished_research_tells_the_sous_chef_once() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Research brief", "do": [{"result": "The cache is cleared on deploy."}]},
    ]));
    let (id, out) = research(&k, "Where is the cache invalidated?");
    let line = format!("kitchn: research done: Where is the cache invalidated? ({id}) — {out}");
    wait_for("the research's end in the sous-chef's pane", || {
        typed_into_sous(&k).contains(&line).then_some(())
    });
    k.settle();
    assert_eq!(
        typed_into_sous(&k).matches(&line).count(),
        1,
        "told once: {}",
        typed_into_sous(&k)
    );
}

#[test]
fn a_failed_research_tells_the_sous_chef_why() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Research brief", "do": [{"print": "error: the checkout is unreadable"}, {"exit": 2}]},
    ]));
    let (id, _) = research(&k, "Why does the build fail?");
    let line = format!("kitchn: research failed: Why does the build fail? ({id}): exit 2");
    wait_for("the research's failure in the sous-chef's pane", || {
        typed_into_sous(&k).contains(&line).then_some(())
    });
}
