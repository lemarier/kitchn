//! A gardener's outward steps wait on one board question: it asks with the
//! exact list of issues, and creates them through the fake gh only after the
//! owner's "do all of it", once; "none of it" leaves GitHub untouched, and
//! nobody but the owner answers the question.

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// The plan's issues, as the gardener writes them.
const ISSUES: &str = r#"[
  {"key": "1", "title": "Add the CSV export", "body": "Scope: the export (BODY-1).", "labels": ["export"]},
  {"key": "2", "title": "Link the export from the shop page", "body": "Scope: the link.", "depends_on": ["1"]}
]"#;

/// A GitHub kitchen whose gardener writes a plan and asks for approval;
/// its plan's id once the question is on the board.
fn asking_gardener(k: &Kitchen) -> String {
    k.start();
    k.agents(&json!([{"when": "# Gardener brief", "do": [
        {"write": ".kr-plan/plan.md", "text": "# Plan\n\nExport the shop's orders as CSV.\n"},
        {"write": ".kr-plan/issues.json", "text": ISSUES},
        {"kitchn": ["plan", "issues", "{task}", "--ask"], "hooked": true},
        {"status": "idle"}
    ]}]));
    let run = k
        .kitchn(&["plan", "--research", "none", "Export orders as CSV"])
        .ok("kitchn plan");
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    assert!(id.starts_with("shop-plan-"), "{}", run.stdout);
    // The question first, then the list kept beside it.
    let request = k.kr_home().join("tasks").join(&id).join("approval.json");
    wait_for("the gardener's approval request", || {
        (k.questions(&id).len() == 1 && request.is_file()).then_some(())
    });
    id
}

/// The gh writes, as argument lists.
fn writes(k: &Kitchen) -> Vec<Vec<String>> {
    k.gh_writes()
        .iter()
        .map(|w| {
            w["argv"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect()
}

/// The answer of the owner, from their terminal, to `id`'s Q1.
fn owner_answers(k: &Kitchen, id: &str, text: &str) {
    k.kitchn(&["answer", "--by", "owner", "--q", "1", id, text])
        .ok("the owner's answer");
}

#[test]
fn a_gardener_creates_exactly_the_approved_issues_once() {
    let k = Kitchen::on_github();
    let id = asking_gardener(&k);

    // One question about its own task, listing every change.
    let q: Value = k.questions(&id).remove(0);
    assert_eq!(q["options"], json!(["do all of it", "none of it"]));
    assert_eq!(q["action"], "decision");
    assert_eq!(q["about"], id.as_str());
    let text = q["text"].as_str().unwrap_or_default();
    for listed in [
        "(1) create issue 1 \"Add the CSV export\" with labels export, body: Scope: the export (BODY-1).",
        "(2) create issue 2 \"Link the export from the shop page\" after plan items 1, body: Scope: the link.",
        "(3) create the tracking issue \"Plan: Export orders as CSV\"",
        "(4) make each one a sub-issue of the tracking issue",
    ] {
        assert!(text.contains(listed), "{listed} missing from: {text}");
    }
    assert!(writes(&k).is_empty(), "nothing outward before the answer");

    // Before the answer, and by anyone but the owner: refused, no write.
    let early = k.kitchn_as(&id, &["plan", "issues", &id, "--create"]);
    assert_ne!(early.code, Some(0));
    assert!(
        early.stderr.contains("Q1 is not answered yet"),
        "{}",
        early.stderr
    );
    for (who, by) in [("shop-sous", "sous-chef"), (id.as_str(), "owner")] {
        let run = k.kitchn_as(
            who,
            &["answer", "--by", by, "--q", "1", &id, "do all of it"],
        );
        assert_ne!(run.code, Some(0), "{who} answered as {by}");
        assert!(
            run.stderr.contains("only the owner answers Q1"),
            "{}",
            run.stderr
        );
    }
    assert!(writes(&k).is_empty());

    // The owner's answer reaches the gardener's pane.
    owner_answers(&k, &id, "do all of it");
    let block = k.task(&id)["block"].as_str().unwrap_or_default().to_owned();
    let pane = k
        .pane(&block)
        .unwrap_or_else(|| unreachable!("no gardener pane"));
    wait_for("the answer in the gardener's pane", || {
        pane.input().contains("do all of it").then_some(())
    });

    // The gardener creates them: exactly the listed changes.
    k.gh_answer(&["--jq", ".id"], "77");
    let run = k
        .kitchn_as(&id, &["plan", "issues", &id, "--create"])
        .ok("the approved creation");
    assert!(run.stdout.contains("Add the CSV export"), "{}", run.stdout);
    let made = writes(&k);
    let creates: Vec<&Vec<String>> = made
        .iter()
        .filter(|w| w.get(..2) == Some(&["issue".to_owned(), "create".to_owned()][..]))
        .collect();
    assert_eq!(
        creates.len(),
        3,
        "two issues and the tracking issue: {made:?}"
    );
    let has = |w: &Vec<String>, word: &str| w.iter().any(|a| a == word);
    assert!(has(creates[0], "--title=Add the CSV export") && has(creates[0], "--label=export"));
    assert!(
        creates[0]
            .iter()
            .any(|a| a.starts_with("--body=") && a.contains("BODY-1")),
        "{:?}",
        creates[0]
    );
    assert!(has(
        creates[1],
        "--title=Link the export from the shop page"
    ));
    assert!(!creates[1].iter().any(|a| a.starts_with("--label")));
    assert!(has(creates[2], "--title=Plan: Export orders as CSV"));
    // The links: each a sub-issue of the tracking issue, and one blocked-by.
    let api: Vec<&Vec<String>> = made
        .iter()
        .filter(|w| w.first().is_some_and(|a| a == "api"))
        .collect();
    assert_eq!(api.len(), 3, "{made:?}");
    assert_eq!(
        api.iter()
            .filter(|w| w.iter().any(|a| a.ends_with("/sub_issues")))
            .count(),
        2
    );
    assert!(
        api.iter()
            .any(|w| w.iter().any(|a| a.ends_with("/dependencies/blocked_by")))
    );

    // The answer is read once: a second run makes no write.
    let before = made.len();
    let again = k.kitchn_as(&id, &["plan", "issues", &id, "--create"]);
    assert_ne!(again.code, Some(0));
    assert_eq!(writes(&k).len(), before);
}

#[test]
fn none_of_it_leaves_github_untouched() {
    let k = Kitchen::on_github();
    let id = asking_gardener(&k);
    owner_answers(&k, &id, "none of it");
    let run = k.kitchn_as(&id, &["plan", "issues", &id, "--create"]);
    assert_ne!(run.code, Some(0));
    assert!(
        run.stderr
            .contains("answered Q1 with \"none of it\": nothing was done"),
        "{}",
        run.stderr
    );
    assert!(writes(&k).is_empty(), "{:?}", writes(&k));
    assert!(
        !k.gh_calls()
            .iter()
            .any(|c| c.first().is_some_and(|a| a == "api")
                || c.get(1).is_some_and(|a| a == "create")),
        "{:?}",
        k.gh_calls()
    );
}
