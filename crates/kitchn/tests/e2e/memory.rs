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
    wait_for(&format!("{task}'s agent"), || {
        k.agent_runs()
            .into_iter()
            .find(|r| r["task"] == task)
            .and_then(|r| r["brief"].as_str().map(str::to_owned))
    })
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
}
