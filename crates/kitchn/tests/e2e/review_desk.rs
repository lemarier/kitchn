//! The review desk on a GitHub repository, through the fake `gh`: a stacked
//! pull request read against its parent, and a re-cut one carrying its
//! review over.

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
