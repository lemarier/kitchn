//! Project memory: the owner's facts reach the next brief at once; a cook's
//! become proposals, which the owner (not a worker) accepts into the next
//! brief.

use serde_json::json;

use crate::harness::{Kitchen, wait_for};

/// The owner's fact.
const OWNER_FACT: &str = "Prices are stored in cents";

/// The cook's fact.
const COOK_FACT: &str = "Run the cart tests before reporting";

/// The brief the fake agent was given for `task`.
fn brief_of(k: &Kitchen, task: &str) -> String {
    k.brief_of(task)
}

#[test]
fn facts_reach_the_next_brief_and_only_the_owner_accepts_a_cooks() {
    let k = Kitchen::new();
    k.start();

    // The owner's fact is kept at once and is in the next cook's brief.
    let run = k.kitchn(&["remember", OWNER_FACT]).ok("kitchn remember");
    assert!(run.stdout.starts_with("kept in shop's"), "{}", run.stdout);
    k.agents(&json!([{"when": "Show the cart total", "do": [
        {"kitchn": ["remember", COOK_FACT, "--role", "cook"]}
    ]}]));
    let (first, _, _) = k.cook("Show the cart total");
    let brief = brief_of(&k, &first);
    assert!(brief.contains(OWNER_FACT), "the owner's fact is missing");
    assert!(!brief.contains(COOK_FACT));

    // The cook's fact is a proposal, told to the sous-chef.
    let proposal = wait_for("the cook's proposal", || {
        let run = k
            .kitchn(&["memory", "list", "--proposals"])
            .ok("kitchn memory list");
        run.stdout
            .lines()
            .find(|l| l.contains(COOK_FACT))
            .map(str::to_owned)
    });
    let id = proposal
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(
        proposal.contains(&format!("  cook.md  from {first} (cook)  ")),
        "{proposal}"
    );
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    wait_for("the proposal in the sous-chef's pane", || {
        let told = k.pane(&sous).map(|p| p.input()).unwrap_or_default();
        (told.contains(&id) && told.contains(COOK_FACT)).then_some(())
    });

    // A worker cannot accept it; the proposal waits.
    let run = k.kitchn_as(&first, &["memory", "accept", &id]);
    assert_eq!(run.code, Some(2), "a worker accepted: {}", run.stdout);
    assert!(
        run.stderr
            .contains(&format!("{first} cannot decide memory proposals")),
        "{}",
        run.stderr
    );
    let pending = k
        .kitchn(&["memory", "list", "--proposals"])
        .ok("kitchn memory list");
    assert!(pending.stdout.contains(&id), "{}", pending.stdout);

    // The owner accepts it: the next cook's brief has both facts.
    k.kitchn(&["memory", "accept", &id])
        .ok("kitchn memory accept");
    let (second, _, _) = k.cook("Show the cart count");
    let brief = brief_of(&k, &second);
    assert!(brief.contains(OWNER_FACT), "the owner's fact is missing");
    assert!(brief.contains(COOK_FACT), "the accepted fact is missing");

    // Only the owner or the sous-chef forgets it; the next brief lacks it.
    let run = k.kitchn_as(&first, &["memory", "forget", OWNER_FACT]);
    assert_eq!(run.code, Some(2), "a worker forgot: {}", run.stdout);
    let run = k
        .kitchn_as("shop-sous", &["memory", "forget", "in cents"])
        .ok("kitchn memory forget");
    assert!(
        run.stdout.starts_with("forgotten from shop's all.md: - ")
            && run.stdout.contains(OWNER_FACT),
        "{}",
        run.stdout
    );
    let (third, _, _) = k.cook("Show the cart tax");
    let brief = brief_of(&k, &third);
    assert!(!brief.contains(OWNER_FACT), "a forgotten fact is briefed");
    assert!(brief.contains(COOK_FACT));
}

#[test]
fn a_worker_without_kr_task_forgets_nothing() {
    let k = Kitchen::new();
    k.start();
    k.kitchn(&["remember", OWNER_FACT]).ok("kitchn remember");
    let forget = ["memory", "forget", OWNER_FACT];
    k.agents(&json!([{"when": "Show the cart total", "do": [
        {"await": "try-to-forget"},
        {"kitchn": forget, "cleared": true},
    ]}]));
    let (cook, pane, _) = k.cook("Show the cart total");
    let kept = || {
        let run = k.kitchn(&["memory", "list"]).ok("kitchn memory list");
        run.stdout.contains(OWNER_FACT)
    };

    // KR_TASK unset, then naming the sous-chef and the board.
    for task in ["", "shop-sous", "shop-board"] {
        let run = k.kitchn_from_pane(task, &pane, &forget);
        assert_ne!(run.code, Some(0), "{task:?}: {}", run.stdout);
        assert!(run.stderr.contains(&cook), "{task:?}: {}", run.stderr);
    }
    // Its pane cleared too: only its parent processes tell.
    k.let_go("try-to-forget");
    let hidden = wait_for("the hidden cook's try", || k.cleared().pop());
    assert_ne!(hidden["code"], 0, "{hidden}");
    let said = hidden["stderr"].as_str().unwrap_or_default();
    assert!(said.contains(&cook), "{hidden}");
    assert!(kept(), "a worker removed the fact");

    // The sous-chef may, from its own pane.
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    k.kitchn_from_block(&sous, &forget)
        .ok("kitchn memory forget from the sous-chef");
    assert!(!kept());
}
