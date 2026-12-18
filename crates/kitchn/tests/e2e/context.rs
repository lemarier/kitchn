//! The project context: a read-only commis drafts it from origin's default
//! branch (not the owner's checkout); only an accepted draft reaches briefs,
//! and a worker cannot accept it; the heartbeat tells the sous-chef once
//! when it is stale (not when refreshes are off), and a new `kitchn context`
//! drafts a diff.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::harness::{Kitchen, read_json, wait_for};

/// What the fake commis writes: over 1 KB, ending with how it builds.
fn overview(build: &str) -> String {
    let parts: Vec<String> = (1..=16)
        .map(|n| format!("- Module {n:02}: the cart keeps line items and their prices in cents."))
        .collect();
    format!(
        "# Shop\n\n{}\n\nA store. Build with {build}.",
        parts.join("\n")
    )
}

/// The context runs' briefs so far.
fn context_runs(k: &Kitchen) -> Vec<Value> {
    k.agent_runs()
        .into_iter()
        .filter(|r| {
            r["brief"]
                .as_str()
                .is_some_and(|b| b.starts_with("# Context brief"))
        })
        .collect()
}

/// The pending draft, once `kitchn context show` has collected it.
fn wait_for_draft(k: &Kitchen, text: &str) -> String {
    wait_for("the context draft", || {
        let run = k.kitchn(&["context", "show"]).ok("kitchn context show");
        run.stdout
            .contains("\ndraft ")
            .then_some(run.stdout)
            .filter(|s| s.contains(text))
    })
}

/// The pending draft's name in `kitchn context show`'s output.
fn draft_key(shown: &str) -> String {
    shown
        .lines()
        .find_map(|l| l.strip_prefix("draft "))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or_else(|| unreachable!("no draft in {shown}"))
        .to_owned()
}

/// Sets `key` in kitchn's settings.
fn setting(k: &Kitchen, key: &str, value: Value) {
    let path = k.kr_home().join("config.json");
    let mut cfg = if path.exists() {
        read_json(&path)
    } else {
        json!({})
    };
    cfg[key] = value;
    fs::write(&path, cfg.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
}

/// Pushes one commit to origin's main from another clone: the owner's
/// checkout does not move.
fn push_upstream(k: &Kitchen, file: &str) {
    let other = k.root().join("other");
    if !other.exists() {
        let bare = k.root().join("remote/shop.git").display().to_string();
        k.git(&k.root(), &["clone", "-q", &bare, "other"]);
    }
    fs::write(other.join(file), "x\n").unwrap_or_else(|e| unreachable!("{e}"));
    k.git(&other, &["add", file]);
    k.git(
        &other,
        &["commit", "-q", "-m", &format!("feat: add {file}")],
    );
    k.git(&other, &["push", "-q", "origin", "main"]);
}

/// With the context accepted and the sous-chef open: nothing said while
/// refresh is off; told once when stale; a `kitchn context` run from a
/// cook's worktree drafts from the main checkout at origin's new commit.
/// Returns what `kitchn context show` says of the new draft.
fn told_once_then_redrafted(k: &Kitchen, repo: &Path, cook_wt: &Path) -> String {
    // Off: a stale context is left alone.
    setting(k, "contextRefreshCommits", json!(1));
    setting(k, "contextRefresh", json!(false));
    push_upstream(k, "a.txt");
    k.git(repo, &["fetch", "-q", "origin"]);
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let told = || {
        k.pane(&sous)
            .map(|p| p.input())
            .unwrap_or_default()
            .matches("shop's context is 1 commits old: run kitchn context")
            .count()
    };
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    k.settle();
    assert_eq!(told(), 0, "nothing said while off");

    // On: the sous-chef is told once; the heartbeat launches nothing.
    setting(k, "contextRefresh", json!(true));
    for _ in 0..2 {
        k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
        k.settle();
    }
    assert_eq!(told(), 1, "told once per staleness");
    assert_eq!(context_runs(k).len(), 1, "the heartbeat starts no run");

    // Run from a cook's worktree, it drafts from the main checkout at
    // origin's new commit, as a diff that changes nothing by itself.
    k.agents(&json!([
        {"when": "# Context brief", "do": [{"result": overview("just")}]}
    ]));
    let new_main = k.git(repo, &["rev-parse", "origin/main"]);
    let wt = cook_wt.display().to_string();
    k.kitchn(&["context", "-C", &wt]).ok("kitchn context");
    let shown = wait_for_draft(k, "+ A store. Build with just.");
    assert!(shown.contains("- A store. Build with make."), "{shown}");
    assert!(
        shown.contains("A store. Build with make.\n\ndraft "),
        "{shown}"
    );
    let draft = read_json(&k.kr_home().join("projects/shop/memory/context-draft.json"));
    assert_eq!(draft["commit"], json!(new_main));
    assert_eq!(
        draft["root"].as_str().map(Path::new),
        Some(repo),
        "the main checkout"
    );
    // A draft waits: nothing more is said.
    push_upstream(k, "b.txt");
    k.git(repo, &["fetch", "-q", "origin"]);
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    k.settle();
    assert_eq!(told(), 1);
    assert_eq!(context_runs(k).len(), 2);
    shown
}

#[test]
fn a_draft_from_origin_reaches_briefs_only_once_accepted_and_refreshes_when_stale() {
    let k = Kitchen::new();
    k.start();
    let repo = k.root().join("src/shop");
    let origin_main = k.git(&repo, &["rev-parse", "origin/main"]);
    // The owner's checkout moves ahead with a commit origin does not have.
    fs::write(repo.join("local.txt"), "mine\n").unwrap_or_else(|e| unreachable!("{e}"));
    k.git(&repo, &["add", "local.txt"]);
    k.git(&repo, &["commit", "-q", "-m", "chore: local only"]);
    k.agents(&json!([
        {"when": "# Context brief", "do": [{"result": overview("make")}]}
    ]));

    let run = k.kitchn(&["context"]).ok("kitchn context");
    let first_task = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    assert!(first_task.starts_with("shop-context-"), "{}", run.stdout);
    let shown = wait_for_draft(&k, "+ A store. Build with make.");
    assert!(shown.starts_with("shop: no accepted context"), "{shown}");
    assert!(shown.contains(&format!("main at {origin_main}")), "{shown}");
    // The commis read origin's main in its own checkout.
    let runs = context_runs(&k);
    let cwd = runs
        .first()
        .and_then(|r| r["cwd"].as_str())
        .unwrap_or_default()
        .to_owned();
    assert_ne!(Path::new(&cwd), repo.as_path());
    assert_eq!(k.git(Path::new(&cwd), &["rev-parse", "HEAD"]), origin_main);
    assert!(!Path::new(&cwd).join("local.txt").exists());

    // Pending: a cook's brief has no context, and a worker cannot accept.
    let (cook, _, cook_wt) = k.cook("Show the cart total");
    let brief = |task: &str| {
        k.agent_runs()
            .into_iter()
            .find(|r| r["task"] == task)
            .and_then(|r| r["brief"].as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    assert!(!brief(&cook).contains("## Project context"));
    let key = draft_key(&shown);
    assert!(key.starts_with(&format!("{first_task}@")), "{key}");
    let refused = k.kitchn_as(&cook, &["context", "accept", &key]);
    assert_eq!(
        refused.code,
        Some(2),
        "a worker accepted: {}",
        refused.stdout
    );
    assert!(
        refused
            .stderr
            .contains("cannot start or decide the project context"),
        "{}",
        refused.stderr
    );

    // The owner accepts: the next brief carries it ahead of the memory.
    k.kitchn(&["context", "accept", &key])
        .ok("kitchn context accept");
    k.kitchn(&["remember", "Prices are in cents"])
        .ok("remember");
    let (second, _, _) = k.cook("Show the cart count");
    let text = brief(&second);
    let ctx = text.find("## Project context").unwrap_or(usize::MAX);
    let mem = text.find("## Project memory").unwrap_or(0);
    assert!(ctx < mem, "context ahead of memory:\n{text}");
    assert!(text.contains("A store. Build with make."), "{text}");

    let shown = told_once_then_redrafted(&k, &repo, &cook_wt);
    // Rejected with a reason: the accepted context stays in briefs.
    // A wrong name decides nothing.
    let wrong = k.kitchn(&["context", "reject", &key, "--why", "stale name"]);
    assert_eq!(wrong.code, Some(2), "{}", wrong.stdout);
    k.kitchn(&[
        "context",
        "reject",
        &draft_key(&shown),
        "--why",
        "too vague",
    ])
    .ok("kitchn context reject");
    let (third, _, _) = k.cook("Show the cart tax");
    assert!(brief(&third).contains("A store. Build with make."));
    assert!(!brief(&third).contains("Build with just"));
}

#[test]
fn a_checkout_without_origin_is_refused_before_anything_starts() {
    let k = Kitchen::new();
    k.start();
    let repo = k.root().join("src/shop");
    k.git(&repo, &["remote", "remove", "origin"]);
    let run = k.kitchn(&["context"]);
    assert_eq!(run.code, Some(2), "{}", run.stdout);
    assert!(
        run.stderr
            .contains("has no origin remote: kitchn context reads origin's default branch only"),
        "{}",
        run.stderr
    );
    assert!(context_runs(&k).is_empty());
    let made = fs::read_dir(k.kr_home().join("worktrees/shop")).is_ok_and(|d| {
        d.filter_map(std::result::Result::ok)
            .any(|e| e.file_name().to_string_lossy().starts_with("context-"))
    });
    assert!(!made, "no worktree for a refused start");
}
