//! The owner's "release all" for cooks whose pull requests were
//! squash-merged: the one whose work the pull request holds goes, the one
//! with work past it stays, and the board and the sous-chef say why.

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

const TASK: &str = "Add a basket";
const OTHER: &str = "Add a wish list";

/// The commit a sous-chef pushes for `wt`'s cook as pull request `n`: its
/// files folded into one commit, on no branch of origin.
fn fold(k: &Kitchen, wt: &std::path::Path, n: u64) -> String {
    let head = k.git(
        wt,
        &[
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            "origin/main",
            "-m",
            "feat: folded",
        ],
    );
    k.git(
        wt,
        &[
            "push",
            "-q",
            "origin",
            &format!("{head}:refs/pull/{n}/head"),
        ],
    );
    head
}

fn merged(n: u64, head: &str) -> Value {
    json!({
        "number": n, "title": "Shop", "body": "", "state": "MERGED",
        "url": format!("https://github.com/acme/shop/pull/{n}"),
        "headRefOid": head, "headRefName": "shop", "baseRefName": "main"
    })
}

/// A finished inspection of `cook`, in its worktree: its id.
fn inspect(k: &Kitchen, cook: &str) -> String {
    let run = k.kitchn_as(cook, &["inspect", cook]).ok("kitchn inspect");
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    wait_for("the inspection to finish", || {
        let run = k.kitchn(&["status", "--json", &id]).ok("kitchn status");
        run.stdout.contains("\"state\":\"done\"").then_some(())
    });
    id
}

#[test]
fn release_all_releases_squash_merged_work_and_says_what_it_kept() {
    let k = Kitchen::on_github();
    k.start();
    k.sous_ready("shop");
    let steps = |file: &str| json!([{"commit": file}, {"report": "done"}, {"status": "idle"}]);
    k.agents(&json!([
        {"when": "# Inspector brief", "do": [{"result": "Verdict: sound"}]},
        {"when": TASK, "do": steps("basket.txt")},
        {"when": OTHER, "do": steps("wishes.txt")},
    ]));
    let (a, _, a_wt) = k.cook(TASK);
    let (b, _, b_wt) = k.cook(OTHER);
    for wt in [&a_wt, &b_wt] {
        wait_for("the cook to report", || {
            wt.join(".kr-report.md").is_file().then_some(())
        });
    }
    let inspection = inspect(&k, &a);
    k.gh_pulls(&json!([
        merged(12, &fold(&k, &a_wt, 12)),
        merged(13, &fold(&k, &b_wt, 13)),
    ]));
    // The second cook went on after its pull request merged.
    std::fs::write(b_wt.join("late.txt"), "late\n").unwrap_or_else(|e| unreachable!("{e}"));
    k.git(&b_wt, &["add", "late.txt"]);
    k.git(&b_wt, &["commit", "-qm", "feat: late"]);
    for (id, n) in [(&a, "12"), (&b, "13")] {
        k.kitchn(&["attach", id, n]).ok("kitchn attach");
        wait_for("the cook to finish", || {
            let run = k.kitchn(&["status", "--json", id]).ok("kitchn status");
            run.stdout.contains("\"state\":\"done\"").then_some(())
        });
    }

    let asked = |start: &str| {
        k.questions("shop-sous")
            .into_iter()
            .find(|q| q["text"].as_str().is_some_and(|t| t.starts_with(start)))
    };
    let offer = wait_for("the release question", || {
        k.watcher_kitchn(None, &["disk", "--tend"]);
        asked("Release finished cooks in shop?")
    });
    let n = offer["n"].to_string();
    k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        &n,
        "shop-sous",
        "release all",
    ])
    .ok("the owner's answer");

    let kept = wait_for("the board to say what was kept", || {
        asked("Cleanup kept cooks you released in shop: ")
    });
    let reason = format!("{b} (2 commit(s) not on origin, and PR #13 is merged without this work)");
    let text = kept["text"].as_str().unwrap_or_default();
    assert!(text.contains(&reason) && !text.contains(&a), "{text}");
    assert!(b_wt.join("late.txt").is_file());
    assert!(!a_wt.exists(), "the squash-merged cook stays");
    assert!(k.task(&a)["released_at"].is_string());
    assert!(k.task(&inspection)["released_at"].is_string());
    let pins = k.git(
        &k.repo,
        &["for-each-ref", "--format=%(refname)", "refs/kitchn/kept"],
    );
    assert!(
        pins.starts_with(&format!("refs/kitchn/kept/{a}-")),
        "{pins}"
    );
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let told = |what: &str| {
        k.pane(&block)
            .is_some_and(|p| p.input().contains(what))
            .then_some(())
    };
    wait_for("the sous-chef to hear the reason", || told(&reason));

    // The owner's choice reaches the sous-chef as any answer does.
    let n = kept["n"].to_string();
    k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        &n,
        "shop-sous",
        "leave them",
    ])
    .ok("the owner's answer");
    wait_for("the answer in its tab", || told("leave them"));
}
