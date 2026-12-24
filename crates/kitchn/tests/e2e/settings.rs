//! `kitchn config set`: who may change a setting is told by where the caller
//! runs, not by what its environment says.

use serde_json::json;

use crate::harness::{Kitchen, wait_for};

#[test]
fn a_worker_without_kr_task_sets_nothing_and_a_sous_chef_only_its_own() {
    let k = Kitchen::new();
    k.start();
    let set = ["config", "set", "shop.reviewGuide", "acme-review"];
    k.agents(&json!([{"when": "Show the cart total", "do": [
        {"await": "try-to-set"},
        {"kitchn": set, "cleared": true},
    ]}]));
    let (cook, pane, _) = k.cook("Show the cart total");
    let guide = || {
        k.kitchn(&["config", "get", "shop.reviewGuide"])
            .ok("kitchn config get")
            .stdout
    };

    // KR_TASK unset, then naming the sous-chef and the board.
    for task in ["", "shop-sous", "shop-board"] {
        let run = k.kitchn_from_pane(task, &pane, &set);
        assert_ne!(run.code, Some(0), "{task:?}: {}", run.stdout);
        assert!(run.stderr.contains(&cook), "{task:?}: {}", run.stderr);
    }
    // Its pane cleared too: only its parent processes tell.
    k.let_go("try-to-set");
    let hidden = wait_for("the hidden cook's try", || k.cleared().pop());
    assert_ne!(hidden["code"], 0, "{hidden}");
    let said = hidden["stderr"].as_str().unwrap_or_default();
    assert!(said.contains(&cook), "{hidden}");
    assert_eq!(guide(), "");

    // The sous-chef sets its project's, run by its own agent, and no other.
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let from_sous = |args: &[&str]| k.kitchn_under(&sous, &[], &["KR_TASK"], args);
    from_sous(&set).ok("kitchn config set from the sous-chef");
    assert_eq!(guide().trim(), "acme-review");
    let run = from_sous(&["config", "set", "minFreeGb", "20"]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);

    // Rex not saying what a pane runs, nobody is taken for the owner.
    k.refuse("block call");
    let run = k.kitchn(&["config", "set", "shop.reviewGuide", "other-review"]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    assert!(
        run.stderr.contains("cannot tell who is calling"),
        "{}",
        run.stderr
    );
    assert_eq!(guide().trim(), "acme-review");
}
