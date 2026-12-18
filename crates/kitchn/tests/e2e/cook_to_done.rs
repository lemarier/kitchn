//! A written task from `kitchn cook` to the trash and back: the cook's
//! commit and report, an inspection, a fix round, done, tidy and dishwash.

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// The task every step works on.
const TASK: &str = "Add a price label to the shop page";

/// What the inspector finds, so the fix round can be checked for it.
const FINDING: &str = "price.txt names no currency (FINDING-CURRENCY)";

/// The fake agents: the cook commits and reports; the inspector finds one
/// problem; the fix round commits again and reports. The fix brief quotes
/// the cook's, so its rule comes first.
fn brigade() -> Value {
    json!([
        {"when": "# Fix round 1", "do": [
            {"commit": "currency.txt"}, {"report": "done"}, {"status": "idle"}
        ]},
        {"when": "# Inspector brief", "do": [
            {"result": format!("Verdict: revise\n- {FINDING}")}
        ]},
        {"when": TASK, "do": [
            {"commit": "price.txt"},
            {"report": "done"},
            {"kitchn": ["ping", "price label committed", "--next", "wait for inspection"]},
            {"status": "idle"}
        ]}
    ])
}

/// The task's row in `kitchn status --json`.
fn row(k: &Kitchen, id: &str) -> Value {
    let run = k.kitchn(&["status", "--json"]).ok("kitchn status --json");
    let rows: Value = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|e| unreachable!("status --json: {e}: {}", run.stdout));
    rows.as_array()
        .into_iter()
        .flatten()
        .find(|r| r["id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

/// Waits until the task reads `state` in `kitchn status`.
fn wait_state(k: &Kitchen, id: &str, state: &str) -> Value {
    wait_for(&format!("{id} to be {state}"), || {
        Some(row(k, id)).filter(|r| r["state"] == state)
    })
}

/// The cook started for [`TASK`].
struct Cook {
    id: String,
    branch: String,
    wt: PathBuf,
}

#[test]
fn a_written_task_goes_from_cook_to_trash_and_back() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade());
    let cook = cook_and_report(&k);
    let inspection = inspect(&k, &cook);
    let block = fix_round(&k, &cook, &inspection);
    done_and_tidy(&k, &cook, &block);
    dishwash_and_restore(&k, &cook);
}

/// Cook: a worktree on a new branch and the agent in its own tab; the fake
/// cook commits, reports its head and pings, and status says done.
fn cook_and_report(k: &Kitchen) -> Cook {
    let (id, block, wt) = k.cook(TASK);
    assert_eq!(id, "shop-add-a-price-label-to-the");
    assert_eq!(
        wt,
        k.kr_home().join("worktrees/shop/add-a-price-label-to-the")
    );
    let branch = k.task(&id)["branch"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(k.git(&wt, &["branch", "--show-current"]), branch);
    let pane = k.pane(&block).unwrap_or_else(|| unreachable!("no pane"));
    assert_eq!(pane.label, "cook: Add a price label");

    let row = wait_state(k, &id, "done");
    let head = k.git(&wt, &["rev-parse", "HEAD"]);
    assert_eq!(
        k.git(&wt, &["log", "-1", "--format=%s"]),
        "feat: add price.txt"
    );
    assert_eq!(row["block"], block.as_str());
    let report = fs::read_to_string(wt.join(".kr-report.md")).unwrap_or_default();
    assert!(report.contains(&format!("Head: {head}")), "{report}");
    let feed = fs::read_to_string(k.kr_home().join("tasks").join(&id).join("activity.jsonl"))
        .unwrap_or_default();
    assert!(feed.contains("price label committed"), "{feed}");
    Cook { id, branch, wt }
}

/// Inspect, asked by the cook as its brief says: the other agent, read
/// only, in a pane under the cook's tab. Returns the inspection's id.
fn inspect(k: &Kitchen, cook: &Cook) -> String {
    let (id, wt) = (&cook.id, &cook.wt);
    let head = k.git(wt, &["rev-parse", "HEAD"]);
    let run = k.kitchn_as(id, &["inspect", id]).ok("kitchn inspect");
    let inspection = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    assert_eq!(inspection, format!("{id}-inspect-1"));
    wait_state(k, &inspection, "done");
    let inspector = k
        .agent_runs()
        .into_iter()
        .find(|r| r["task"] == inspection.as_str())
        .unwrap_or_else(|| unreachable!("the inspector never ran"));
    assert_eq!(
        inspector["agent"], "codex",
        "the agent that did not write it"
    );
    assert_eq!(inspector["mode"], "headless");
    let argv: Vec<&str> = inspector["argv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(argv.get(..3), Some(&["exec", "-s", "read-only"][..]));
    assert_eq!(k.git(wt, &["rev-parse", "HEAD"]), head, "it wrote nothing");
    assert_eq!(k.git(wt, &["status", "--porcelain"]), "");
    inspection
}

/// Fix: a fresh agent in the cook's pane, briefed with the findings, commits
/// and reports. Returns the cook's pane.
fn fix_round(k: &Kitchen, cook: &Cook, inspection: &str) -> String {
    let (id, wt) = (&cook.id, &cook.wt);
    let run = k
        .kitchn(&["fix", id, "--from", inspection])
        .ok("kitchn fix");
    assert!(run.stdout.starts_with(&format!("{id}\t")), "{}", run.stdout);
    let fix_run = wait_for("the fix round's agent", || {
        k.agent_runs()
            .into_iter()
            .find(|r| r["rule"] == "# Fix round 1")
    });
    assert!(
        fix_run["brief"]
            .as_str()
            .is_some_and(|b| b.contains(FINDING)),
        "the fix brief lacks the finding"
    );
    assert_eq!(fix_run["cwd"], wt.display().to_string());
    wait_for("the fix commit", || {
        (k.git(wt, &["log", "-1", "--format=%s"]) == "feat: add currency.txt").then_some(())
    });
    let row = wait_state(k, id, "done");
    row["block"].as_str().unwrap_or_default().to_owned()
}

/// Done by hand, then tidy closes its pane at once.
fn done_and_tidy(k: &Kitchen, cook: &Cook, block: &str) {
    let id = &cook.id;
    crate::harness::next_second();
    k.kitchn(&["done", id, "fixed", "and", "inspected"])
        .ok("kitchn done");
    assert_eq!(k.task(id)["done"]["why"], "fixed and inspected");
    let tidy = k.kitchn(&["tidy", "--confirm"]).ok("kitchn tidy --confirm");
    assert!(
        k.pane(block).is_none(),
        "tidy left the pane: {}",
        tidy.stdout
    );
    assert!(
        k.rex_calls()
            .iter()
            .any(|c| c.get(..2) == Some(&["block".into(), "close".into()])
                && c.iter().any(|w| w == block)),
        "no block close for {block}"
    );
}

/// The sous-chef pushes the branch; dishwash then moves the worktree to the
/// trash, pinning its head first; restore brings it back intact.
fn dishwash_and_restore(k: &Kitchen, cook: &Cook) {
    let (id, wt) = (&cook.id, &cook.wt);
    let head = k.git(wt, &["rev-parse", "HEAD"]);
    k.git(wt, &["push", "-q", "origin", &cook.branch]);
    k.kitchn(&["protect", "--off", id])
        .ok("kitchn protect --off");
    let wash = k
        .kitchn(&["dishwash", "--confirm"])
        .ok("kitchn dishwash --confirm");
    assert!(!wt.exists(), "the worktree is still there: {}", wash.stdout);
    let pins = k.git(
        &k.repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/kitchn/kept",
        ],
    );
    assert!(
        pins.lines()
            .any(|l| l.starts_with(&format!("refs/kitchn/kept/{id}-")) && l.ends_with(&head)),
        "no pin of {head}: {pins}"
    );
    let trash = PathBuf::from(k.task(id)["trash_path"].as_str().unwrap_or_default());
    assert!(
        trash.starts_with(k.kr_home().join("trash")) && trash.is_dir(),
        "not in the trash: {}",
        k.task(id)
    );

    k.kitchn(&["dishwash", "--restore", id])
        .ok("kitchn dishwash --restore");
    assert!(wt.is_dir(), "not restored");
    assert!(!trash.exists(), "still in the trash");
    assert_eq!(k.git(wt, &["rev-parse", "HEAD"]), head);
    assert_eq!(k.git(wt, &["branch", "--show-current"]), cook.branch);
    assert_eq!(k.git(wt, &["status", "--porcelain"]), "");
    assert_eq!(
        fs::read_to_string(wt.join("price.txt")).unwrap_or_default(),
        "claude was here\n"
    );
    assert!(k.task(id)["released_at"].is_null(), "{}", k.task(id));
}
