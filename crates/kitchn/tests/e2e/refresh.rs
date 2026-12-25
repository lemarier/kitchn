//! A fresh conversation for the sous-chef: `kitchn souschef refresh` writes
//! the handoff and asks the owner, and nothing else happens until the
//! owner answers; "refresh it" closes its tab and starts it fresh, through
//! its usual launch, with the handoff as its first message; "keep it"
//! leaves it as it was; a worker can neither ask nor answer.

use std::fs;

use crate::harness::{ACCOUNT, Kitchen, PROJECT, wait_for};

/// Asks for the refresh as the sous-chef does; the question's number.
fn ask(k: &Kitchen) -> String {
    k.kitchn_as("shop-sous", &["souschef", "refresh"])
        .ok("kitchn souschef refresh");
    let asked = k.questions("shop-sous");
    let q = asked
        .iter()
        .rev()
        .find(|q| q["answered_at"].is_null())
        .unwrap_or_else(|| unreachable!("no refresh question: {asked:?}"));
    assert_eq!(q["options"], serde_json::json!(["refresh it", "keep it"]));
    assert_eq!(q["action"], "restart");
    q["n"].to_string()
}

/// The briefs once the sous-chef's agent started `n` times: its agent
/// logs its start a moment after kitchn opens its pane.
fn started(k: &Kitchen, n: usize) -> Vec<String> {
    wait_for("the sous-chef's agent to start", || {
        let all = sous_starts(k);
        (all.len() >= n).then_some(all)
    })
}

/// The briefs the sous-chef's agent was started with, in order.
fn sous_starts(k: &Kitchen) -> Vec<String> {
    k.agent_runs()
        .into_iter()
        .filter(|r| r["task"] == "shop-sous")
        .filter_map(|r| r["brief"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn a_refresh_asks_first_then_starts_fresh_with_the_handoff() {
    let k = Kitchen::new();
    k.start();
    let dir = k.kr_home().join("sous").join(PROJECT);
    fs::write(
        dir.join("journal.md"),
        "# Sous-chef journal: acme/shop\n\n- decided to ship the price label first\n",
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    let old = k.sous();
    let starts = started(&k, 1).len();

    let n = ask(&k);
    // Asked, not done: the same pane, session and agent.
    assert_eq!(k.sous()["block"], old["block"]);
    assert_eq!(k.sous()["uuid"], old["uuid"]);
    assert_eq!(sous_starts(&k).len(), starts);
    let handoff = fs::read_to_string(dir.join("refresh-handoff.md")).unwrap_or_default();
    assert!(
        handoff.contains("decided to ship the price label first"),
        "{handoff}"
    );
    // Asked once while open.
    k.kitchn_as("shop-sous", &["souschef", "refresh"])
        .ok("asked again");
    assert_eq!(
        k.questions("shop-sous")
            .iter()
            .filter(|q| q["answered_at"].is_null())
            .count(),
        1
    );
    // A worker answers nothing for the owner.
    let refused = k.kitchn_as("shop-c1", &["answer", "--q", &n, "shop-sous", "refresh it"]);
    assert_ne!(refused.code, Some(0), "{}", refused.stderr);
    assert_eq!(k.sous()["block"], old["block"]);

    k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        &n,
        "shop-sous",
        "refresh it",
    ])
    .ok("the owner's yes");
    let new = k.sous();
    assert_ne!(new["block"], old["block"], "a new pane");
    assert!(
        k.pane(old["block"].as_str().unwrap_or_default()).is_none(),
        "the old one closed"
    );
    assert_ne!(new["uuid"], old["uuid"], "a new session");
    let briefs = started(&k, starts + 1);
    assert_eq!(briefs.len(), starts + 1, "started once more");
    let first = briefs.last().cloned().unwrap_or_default();
    assert!(
        first.contains("kitchn started this conversation fresh at the owner's yes"),
        "{first}"
    );
    assert!(
        first.contains("decided to ship the price label first"),
        "{first}"
    );
    assert!(
        first.contains("## Open tasks") && first.contains("## Decisions"),
        "{first}"
    );
    assert!(
        k.questions("shop-sous")
            .iter()
            .any(|q| q["n"] == n.parse::<u64>().unwrap_or_default()
                && q["delivering"] != true
                && q["answer"] == "refresh it")
    );
    assert!(!dir.join("refresh.json").exists(), "the request is settled");
}

#[test]
fn keep_it_changes_nothing() {
    let k = Kitchen::new();
    k.start();
    let old = k.sous();
    let starts = started(&k, 1).len();
    let n = ask(&k);
    k.kitchn(&["answer", "--by", "owner", "--q", &n, "shop-sous", "keep it"])
        .ok("the owner's no");
    assert_eq!(k.sous()["block"], old["block"]);
    assert_eq!(k.sous()["uuid"], old["uuid"]);
    assert_eq!(sous_starts(&k).len(), starts);
    // A worker cannot ask for it either.
    let refused = k.kitchn_as("shop-c1", &["souschef", "refresh"]);
    assert_ne!(refused.code, Some(0));
}

#[test]
fn a_refresh_without_the_accounts_login_keeps_the_conversation() {
    let k = Kitchen::on_github();
    k.start();
    started(&k, 1);
    let n = ask(&k);
    let old = k.sous();
    k.sign_out(ACCOUNT);
    let run = k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        &n,
        "shop-sous",
        "refresh it",
    ]);
    let said = format!("{}{}", run.stdout, run.stderr);
    assert!(
        said.contains("kitchn account add github shop-bot"),
        "{said}"
    );
    assert_eq!(
        (&k.sous()["block"], &k.sous()["uuid"]),
        (&old["block"], &old["uuid"])
    );
    assert!(k.pane(old["block"].as_str().unwrap_or_default()).is_some());
    assert_eq!(sous_starts(&k).len(), 1);
}
