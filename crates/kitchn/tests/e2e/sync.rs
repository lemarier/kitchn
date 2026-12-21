//! The owner's checkout behind origin: `kitchn new` says so and offers a
//! fast-forward on the board only for a clean checkout on main that origin
//! only adds to; the owner's yes runs it, checked again first.

use std::path::Path;

use serde_json::Value;

use crate::harness::Kitchen;

/// Puts `n` new commits on origin's main from a scratch clone.
fn origin_moves_on(k: &Kitchen, n: usize) -> String {
    let bare = k.root().join("remote").join("shop.git");
    k.git(
        &k.root(),
        &["clone", "-q", &bare.display().to_string(), "ahead"],
    );
    let work = k.root().join("ahead");
    for i in 0..n {
        std::fs::write(work.join(format!("n{i}.txt")), "x\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        k.git(&work, &["add", "."]);
        k.git(&work, &["commit", "-q", "-m", &format!("feat: step {i}")]);
    }
    k.git(&work, &["push", "-q", "origin", "main"]);
    k.git(&work, &["rev-parse", "HEAD"])
}

/// The sous-chef's open fast-forward questions.
fn offers(k: &Kitchen) -> Vec<Value> {
    k.questions("shop-sous")
        .into_iter()
        .filter(|q| {
            q["answer"].is_null()
                && q["text"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("shop's checkout:"))
        })
        .collect()
}

fn head(k: &Kitchen, dir: &Path) -> String {
    k.git(dir, &["rev-parse", "main"])
}

#[test]
fn behind_and_clean_offers_a_fast_forward_that_runs_on_yes() {
    let k = Kitchen::new();
    let before = head(&k, &k.repo);
    let tip = origin_moves_on(&k, 2);
    let run = k.start();
    assert!(
        run.stdout
            .contains("main is 2 behind origin: a question on the board offers a fast-forward"),
        "{}",
        run.stdout
    );
    let asked = offers(&k);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(
        asked[0]["options"],
        serde_json::json!(["fast-forward", "not now"])
    );
    // Asked once while open: a second kitchn new adds none.
    k.start();
    assert_eq!(offers(&k).len(), 1);
    assert_eq!(head(&k, &k.repo), before, "nothing moves before the yes");

    let n = asked[0]["n"].to_string();
    let run = k
        .kitchn(&[
            "answer",
            "--by",
            "owner",
            "--q",
            &n,
            "shop-sous",
            "fast-forward",
        ])
        .ok("the owner's yes");
    assert!(
        run.stdout.contains("fast-forwarded main by 2 commits"),
        "{}",
        run.stdout
    );
    assert_eq!(head(&k, &k.repo), tip);
    assert!(offers(&k).is_empty());
}

#[test]
fn a_tree_changed_after_the_offer_is_refused_and_left_alone() {
    let k = Kitchen::new();
    let before = head(&k, &k.repo);
    origin_moves_on(&k, 1);
    k.start();
    let n = offers(&k)
        .first()
        .map(|q| q["n"].to_string())
        .unwrap_or_default();
    std::fs::write(k.repo.join("README.md"), "# edited\n").unwrap_or_else(|e| unreachable!("{e}"));
    let run = k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        &n,
        "shop-sous",
        "fast-forward",
    ]);
    assert_eq!(run.code, Some(2), "{}", run.stdout);
    assert!(
        run.stderr
            .contains("not fast-forwarded: the checkout has uncommitted changes"),
        "{}",
        run.stderr
    );
    assert_eq!(head(&k, &k.repo), before);
    assert_eq!(
        std::fs::read_to_string(k.repo.join("README.md"))
            .ok()
            .as_deref(),
        Some("# edited\n")
    );
    // Still open; "not now" closes it and changes nothing.
    assert_eq!(offers(&k).len(), 1);
    k.kitchn(&["answer", "--by", "owner", "--q", &n, "shop-sous", "not now"])
        .ok("not now");
    assert!(offers(&k).is_empty());
    assert_eq!(head(&k, &k.repo), before);
}

#[test]
fn a_dirty_tree_or_a_diverged_main_is_not_offered() {
    // Dirty: said, not asked.
    let k = Kitchen::new();
    origin_moves_on(&k, 3);
    std::fs::write(k.repo.join("README.md"), "# edited\n").unwrap_or_else(|e| unreachable!("{e}"));
    let run = k.start();
    assert!(
        run.stdout.contains(
            "main is 3 behind origin; no fast-forward offered: the checkout has uncommitted changes"
        ),
        "{}",
        run.stdout
    );
    assert!(offers(&k).is_empty());

    // Diverged: a local commit origin lacks.
    let k = Kitchen::new();
    origin_moves_on(&k, 1);
    std::fs::write(k.repo.join("local.txt"), "mine\n").unwrap_or_else(|e| unreachable!("{e}"));
    k.git(&k.repo, &["add", "local.txt"]);
    k.git(&k.repo, &["commit", "-q", "-m", "feat: local"]);
    let mine = head(&k, &k.repo);
    let run = k.start();
    assert!(
        run.stdout.contains(
            "main is 1 behind origin; no fast-forward offered: it has 1 commit origin lacks"
        ),
        "{}",
        run.stdout
    );
    assert!(offers(&k).is_empty());
    assert_eq!(head(&k, &k.repo), mine);

    // On another branch: main is left as it is.
    let k = Kitchen::new();
    origin_moves_on(&k, 1);
    k.git(&k.repo, &["checkout", "-q", "-b", "feat"]);
    let run = k.start();
    assert!(
        run.stdout
            .contains("the checkout is on feat, not the default branch"),
        "{}",
        run.stdout
    );
    assert!(offers(&k).is_empty());
}

#[test]
fn a_yes_after_the_checkout_caught_up_closes_the_question_as_done() {
    let k = Kitchen::new();
    let tip = origin_moves_on(&k, 1);
    k.start();
    let n = offers(&k)
        .first()
        .map(|q| q["n"].to_string())
        .unwrap_or_default();
    // As if a fast-forward merged and then stopped before recording it.
    k.git(&k.repo, &["merge", "-q", "--ff-only", "origin/main"]);
    let run = k
        .kitchn(&[
            "answer",
            "--by",
            "owner",
            "--q",
            &n,
            "shop-sous",
            "fast-forward",
        ])
        .ok("a yes once caught up");
    assert!(
        run.stdout
            .contains("main already matches origin's, nothing to fast-forward"),
        "{}",
        run.stdout
    );
    assert!(offers(&k).is_empty());
    assert_eq!(head(&k, &k.repo), tip);
    let q = k
        .questions("shop-sous")
        .into_iter()
        .find(|q| q["n"].as_u64().is_some_and(|v| v.to_string() == n))
        .unwrap_or_default();
    assert_eq!(q["answer"], "fast-forward");
}
