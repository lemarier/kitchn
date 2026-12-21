//! The review desk on a GitHub repository, through the fake `gh`: a review
//! read again point by point at a new head, a stacked pull request read
//! against its parent, a re-cut one carrying its review over, and a queue
//! that starts bottom of stack first, two at a time, and waits for usage.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// A clone of the bare origin to make pull requests in.
fn workbench(k: &Kitchen) -> PathBuf {
    let work = k.root().join("work");
    let bare = k.root().join("remote").join("shop.git");
    k.git(
        &k.root(),
        &["clone", "-q", &bare.display().to_string(), "work"],
    );
    work
}

/// Commits `file` with `text` on `branch` (made from `from`); its head.
fn commit(k: &Kitchen, work: &Path, branch: &str, from: &str, file: &str, text: &str) -> String {
    k.git(work, &["checkout", "-q", "-B", branch, from]);
    fs::write(work.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
    k.git(work, &["add", file]);
    k.git(work, &["commit", "-q", "-m", &format!("feat: {file}")]);
    k.git(work, &["rev-parse", "HEAD"])
}

/// Pushes `head` as `branch` and as pull request `number`'s head ref.
fn publish(k: &Kitchen, work: &Path, number: u64, branch: &str, head: &str) {
    k.git(
        work,
        &[
            "push",
            "-q",
            "-f",
            "origin",
            &format!("{head}:refs/heads/{branch}"),
            &format!("{head}:refs/pull/{number}/head"),
        ],
    );
}

fn pr(number: u64, head: &str, branch: &str, base: &str, body: &str) -> Value {
    json!({
        "number": number, "title": format!("Change {number}"), "body": body,
        "url": format!("https://github.com/acme/shop/pull/{number}"), "state": "OPEN",
        "headRefOid": head, "headRefName": branch, "baseRefName": base,
    })
}

fn serve(k: &Kitchen, pulls: &[Value]) {
    fs::write(
        k.fakes().join("pulls.json"),
        Value::from(pulls.to_vec()).to_string(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
}

/// Waits until `kitchn verdict <number>` finds a settled review at the
/// live head.
fn settled(k: &Kitchen, number: u64) -> String {
    wait_for(&format!("the review of #{number}"), || {
        let run = k.kitchn(&["verdict", &number.to_string()]);
        (run.code == Some(0)).then_some(run.stdout)
    })
}

/// The briefs the reviewers of pull request `number` were given, in order.
fn briefs(k: &Kitchen, number: u64) -> Vec<String> {
    let task = format!("shop-pr{number}-");
    k.agent_runs()
        .iter()
        .filter(|r| r["task"].as_str().is_some_and(|t| t.starts_with(&task)))
        .filter_map(|r| r["brief"].as_str().map(str::to_owned))
        .collect()
}

const REVIEW: &str = "Verdict: changes-requested\nSummary: The price is wrong.\nFindings:\n1. [high] price.txt:1: the price is in cents. Trigger: any order.\n2. [low] the changelog says nothing.\nGaps: none";

#[test]
fn a_stacked_pull_request_is_read_against_its_parent_and_a_re_cut_carries_over() {
    let k = Kitchen::on_github();
    k.start();
    let work = workbench(&k);
    let bottom = commit(&k, &work, "ana/base", "main", "base.txt", "base\n");
    let top = commit(&k, &work, "ana/top", "ana/base", "top.txt", "top\n");
    publish(&k, &work, 604, "ana/base", &bottom);
    publish(&k, &work, 610, "ana/top", &top);
    serve(
        &k,
        &[
            pr(604, &bottom, "ana/base", "main", ""),
            pr(610, &top, "ana/top", "ana/base", ""),
        ],
    );
    k.kitchn(&["expedite", "610"]).ok("kitchn expedite 610");
    settled(&k, 610);
    let brief = briefs(&k, 610).pop().unwrap_or_default();
    assert!(
        brief.contains(&format!(
            "- Base: {bottom} (the head of PR #604, which this one is stacked on)"
        )),
        "{brief}"
    );
    assert!(
        brief.contains(&format!("git diff {bottom}...{top}")),
        "{brief}"
    );
    let id = format!("shop-pr610-{}", top.get(..7).unwrap_or_default());
    assert_eq!(k.task(&id)["parent"], 604);

    // Re-cut onto main with the same patch.
    let recut = commit(&k, &work, "ana/top", "main", "top.txt", "top\n");
    publish(&k, &work, 610, "ana/top", &recut);
    serve(
        &k,
        &[
            pr(604, &bottom, "ana/base", "main", ""),
            pr(610, &recut, "ana/top", "main", ""),
        ],
    );
    let run = k
        .kitchn(&["expedite", "610"])
        .ok("kitchn expedite 610 again");
    assert!(run.stdout.contains("\tcarried\t"), "{}", run.stdout);
    assert_eq!(briefs(&k, 610).len(), 1, "no reviewer ran for the re-cut");
    let carried = k.task(&format!(
        "shop-pr610-{}",
        recut.get(..7).unwrap_or_default()
    ));
    assert_eq!(carried["carried_from"], id.as_str());
    assert!(
        carried["done"]["why"]
            .as_str()
            .is_some_and(|w| w.starts_with("re-cut, review carries over")),
        "{carried}"
    );
    assert!(carried["parent"].is_null(), "re-cut onto main: no parent");
    settled(&k, 610);

    // The same patch in another pull request is read on its own.
    let twin = commit(&k, &work, "bo/top", "main", "top.txt", "top\n");
    assert_ne!(twin, recut, "another commit");
    publish(&k, &work, 620, "bo/top", &twin);
    serve(
        &k,
        &[
            pr(610, &recut, "ana/top", "main", ""),
            pr(620, &twin, "bo/top", "main", ""),
        ],
    );
    let run = k.kitchn(&["expedite", "620"]).ok("kitchn expedite 620");
    assert!(!run.stdout.contains("\tcarried\t"), "{}", run.stdout);
    settled(&k, 620);
    assert_eq!(briefs(&k, 620).len(), 1, "a reviewer read #620");
    let own = k.task(&format!("shop-pr620-{}", twin.get(..7).unwrap_or_default()));
    assert!(own["carried_from"].is_null(), "{own}");
}

#[test]
fn a_new_head_after_a_settled_review_is_read_again_with_its_threads() {
    let k = Kitchen::on_github();
    k.start();
    let work = workbench(&k);
    let first = commit(&k, &work, "ana/price", "main", "price.txt", "1200\n");
    publish(&k, &work, 604, "ana/price", &first);
    serve(&k, &[pr(604, &first, "ana/price", "main", "")]);
    k.agents(&json!([{"when": "PR #604", "do": [{"result": REVIEW}]}]));
    k.kitchn(&["expedite", "604"]).ok("kitchn expedite 604");
    settled(&k, 604);

    // The author pushes a fix and answers in a thread they resolved.
    let second = commit(
        &k,
        &work,
        "ana/price",
        "ana/price",
        "price.txt",
        "12.00 EUR\n",
    );
    publish(&k, &work, 604, "ana/price", &second);
    serve(&k, &[pr(604, &second, "ana/price", "main", "")]);
    k.gh_answer(
        &["graphql"],
        &json!([{"isResolved": true, "path": "price.txt", "line": 1, "comments": {"nodes": [
            {"author": {"login": "ana"}, "body": "Fixed: the price has its currency now."}]}}])
        .to_string(),
    );
    k.kitchn(&["expedite", "604"])
        .ok("kitchn expedite 604 at the new head");
    settled(&k, 604);
    let runs = briefs(&k, 604);
    assert_eq!(runs.len(), 2, "a reviewer ran for each head");
    let brief = runs.last().cloned().unwrap_or_default();
    for want in [
        "## Second read".to_owned(),
        format!("This PR #604 was reviewed before at {first}."),
        format!("git diff {first}..{second}"),
        "> Verdict: changes-requested\n> Summary: The price is wrong.".to_owned(),
        "> ### price.txt:1 (resolved)\n> - ana: Fixed: the price has its currency now.".to_owned(),
        "Earlier points:\n1. fixed | still open | disputed".to_owned(),
    ] {
        assert!(brief.contains(&want), "missing {want:?} in {brief}");
    }
    let id = format!("shop-pr604-{}", second.get(..7).unwrap_or_default());
    assert_eq!(
        k.task(&id)["previous"],
        format!("shop-pr604-{}", first.get(..7).unwrap_or_default())
    );
}

/// Claude's usage as kitchn saved it: one five-hour window, `used` percent
/// used, resetting in a day.
fn claude_usage(k: &Kitchen, used: f64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dir = k.kr_home().join("usage");
    fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(
        dir.join("claude.json"),
        json!({"windows": [{"minutes": 300, "usedPercent": used,
                            "resetsAt": now + 86_400, "at": now}]})
        .to_string(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
}

/// The pull requests whose reviews ran, in the order their agents started.
fn reviewed(k: &Kitchen) -> Vec<u64> {
    k.agent_runs()
        .iter()
        .filter_map(|r| r["task"].as_str())
        .filter_map(|t| t.strip_prefix("shop-pr"))
        .filter_map(|t| t.split('-').next().and_then(|n| n.parse().ok()))
        .collect()
}

#[test]
fn a_queue_starts_bottom_first_two_at_a_time_once_usage_allows() {
    let k = Kitchen::on_github();
    k.start();
    let work = workbench(&k);
    // 610 on 604 on 585; 700 alone.
    let stack = [
        (585, "ana/a", "main"),
        (604, "ana/b", "ana/a"),
        (610, "ana/c", "ana/b"),
        (700, "ana/d", "main"),
    ];
    let mut pulls = Vec::new();
    for (number, branch, base) in stack {
        let file = format!("{number}.txt");
        let head = commit(&k, &work, branch, base, &file, "change\n");
        publish(&k, &work, number, branch, &head);
        pulls.push(pr(number, &head, branch, base, ""));
    }
    serve(&k, &pulls);
    claude_usage(&k, 95.0);
    let run = k
        .kitchn(&[
            "expedite",
            "610",
            "700",
            "604",
            "585",
            "--agent",
            "claude",
            "--by",
            "2026-12-23 16:30 CET",
        ])
        .ok("kitchn expedite with a queue");
    assert!(
        run.stdout.contains("queued #585 #604 #610 #700"),
        "{}",
        run.stdout
    );
    assert!(
        reviewed(&k).is_empty(),
        "nothing starts under a tenth of usage left"
    );
    let shown = k.kitchn(&["expedite"]).ok("the queue");
    assert!(
        shown.stdout.contains("claude has 5% left"),
        "{}",
        shown.stdout
    );
    assert!(
        shown.stdout.contains("acme/shop #585 queued · "),
        "{}",
        shown.stdout
    );

    claude_usage(&k, 50.0);
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    let shown = k.kitchn(&["expedite"]).ok("the queue");
    assert_eq!(
        shown
            .stdout
            .lines()
            .map(|l| l.split(" · ").next().unwrap_or_default())
            .collect::<Vec<_>>(),
        ["acme/shop #610 queued", "acme/shop #700 queued"],
        "two at a time, bottom first"
    );
    let mut first = wait_for("the first two reviewers", || {
        let runs = reviewed(&k);
        (runs.len() >= 2).then_some(runs)
    });
    first.sort_unstable();
    assert_eq!(first, [585, 604]);
    let brief = briefs(&k, 585).pop().unwrap_or_default();
    assert!(brief.contains("- Due: 2026-12-23 15:30 UTC ("), "{brief}");
    settled(&k, 585);
    settled(&k, 604);

    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    let mut all = wait_for("the other two reviewers", || {
        let runs = reviewed(&k);
        (runs.len() >= 4).then_some(runs)
    });
    all.sort_unstable();
    assert_eq!(all, [585, 604, 610, 700]);
    let shown = k.kitchn(&["expedite"]).ok("the queue");
    assert_eq!(shown.stdout.trim(), "no reviews queued");
}
