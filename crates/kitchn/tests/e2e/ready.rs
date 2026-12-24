//! "Ready to land": a cook's own stop hook and the watcher both ask, in
//! either order, and its sous-chef hears once per head; watch.log says what
//! each asking came to.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};
use crate::stacks::cooked_before;

const TASK: &str = "Add a basket to the shop";

/// A kitchen whose commits are signed by its identity, its sous-chef open.
fn signing_kitchen() -> Kitchen {
    signing(Kitchen::new())
}

/// `k`, its commits signed by its identity and its sous-chef open.
fn signing(k: Kitchen) -> Kitchen {
    let key = k.root().join("key");
    k.shell(&format!(
        "ssh-keygen -q -t ed25519 -N '' -C test -f '{}'",
        key.display()
    ))
    .ok("ssh-keygen");
    let public = fs::read_to_string(key.with_extension("pub"))
        .unwrap_or_else(|e| unreachable!("the public key: {e}"));
    let signers = k.root().join("allowed_signers");
    fs::write(&signers, format!("cook@example.com {public}"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let repo = k.repo.clone();
    for (name, value) in [
        ("gpg.format", "ssh".to_owned()),
        ("user.signingkey", key.display().to_string()),
        ("gpg.ssh.allowedSignersFile", signers.display().to_string()),
        ("commit.gpgsign", "true".to_owned()),
    ] {
        k.git(&repo, &["config", "--global", name, &value]);
    }
    k.start();
    k.sous_ready("shop");
    k
}

/// Lets the agents waiting for `name` go on.
fn signal(k: &Kitchen, name: &str) {
    fs::write(k.fakes().join(name), "").unwrap_or_else(|e| unreachable!("{e}"));
}

/// How many times the sous-chef was told `id` is ready at `head`.
fn told(k: &Kitchen, id: &str, head: &str) -> usize {
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let short: String = head.chars().take(8).collect();
    k.pane(&block)
        .map(|p| p.input())
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(&format!("{id} is ready to land:")) && l.contains(&short))
        .count()
}

/// What each `kitchn ready` for `id` came to, once `n` have ended.
fn results(k: &Kitchen, id: &str, n: usize) -> Vec<String> {
    wait_for(&format!("{n} ready result(s) in watch.log"), || {
        let log = fs::read_to_string(k.kr_home().join("watch.log")).unwrap_or_default();
        let found: Vec<String> = log
            .lines()
            .filter_map(|l| l.split_once(&format!("kitchn ready {id}: ")))
            .map(|(_, what)| what.to_owned())
            .collect();
        (found.len() >= n).then_some(found)
    })
}

/// The cook's report, once written, and its branch's head.
fn reported(k: &Kitchen, wt: &Path) -> String {
    wait_for("the cook's final report", || {
        fs::read_to_string(wt.join(".kr-report.md"))
            .ok()
            .filter(|r| r.starts_with("Outcome: done"))
    });
    k.git(wt, &["rev-parse", "HEAD"])
}

fn state(k: &Kitchen, id: &str) -> Value {
    let run = k.kitchn(&["status", "--json", id]).ok("kitchn status");
    serde_json::from_str::<Value>(&run.stdout)
        .unwrap_or_else(|e| unreachable!("{e}: {}", run.stdout))[0]["state"]
        .clone()
}

#[test]
fn a_turn_end_recorded_before_rex_shows_idle_tells_the_sous_chef_once() {
    let k = signing_kitchen();
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"commit": "basket.txt"},
        {"report": "done"},
        {"stop": "Done."},
        {"await": "idle-now"},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    let head = reported(&k, &wt);

    // No watcher asks here: the stop hook alone must be enough.
    let first = results(&k, &id, 1);
    let short: String = head.chars().take(8).collect();
    assert_eq!(first, [format!("ready to land at {short}: sous-chef told")]);
    assert_eq!(state(&k, &id), "working", "Rex has not seen the end yet");
    assert_eq!(told(&k, &id, &head), 1);
    assert_eq!(k.task(&id)["ready_head"], head.as_str());

    // Rex catches up and the watcher asks too: not said again.
    signal(&k, "idle-now");
    wait_for("the cook to show idle", || {
        (state(&k, &id) == "done").then_some(())
    });
    k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
    assert_eq!(
        results(&k, &id, 2)[1],
        format!("ready to land at {short}: sous-chef told before")
    );
    assert_eq!(told(&k, &id, &head), 1);
}

#[test]
fn rex_idle_before_the_turn_end_is_recorded_tells_the_sous_chef_once_per_head() {
    let k = signing_kitchen();
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"commit": "basket.txt"},
        {"report": "done"},
        {"status": "idle"},
        {"await": "stop-now"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    let head = reported(&k, &wt);
    wait_for("the cook to show idle", || {
        (state(&k, &id) == "done").then_some(())
    });
    let turn = k.kr_home().join("tasks").join(&id).join("turn.json");
    assert!(!turn.exists(), "the turn's end is not recorded yet");

    k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
    signal(&k, "stop-now");
    let both = results(&k, &id, 2);
    assert!(both[1].ends_with(": sous-chef told before"), "{both:?}");
    assert!(turn.exists());
    assert_eq!(told(&k, &id, &head), 1);

    // Another head is news again.
    k.git(&wt, &["commit", "-q", "--allow-empty", "-m", "fix: size"]);
    let next = k.git(&wt, &["rev-parse", "HEAD"]);
    k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
    assert_eq!(told(&k, &id, &next), 1);
    assert_eq!(told(&k, &id, &head), 1);
}

#[test]
fn work_that_goes_to_a_pull_request_is_never_sent_to_land() {
    let k = signing(Kitchen::on_github());
    let main = k.git(&k.repo, &["rev-parse", "main"]);
    let pull = |head: &str| {
        k.gh_pulls(&json!([{
            "number": 12, "title": "Basket", "body": "", "state": "OPEN",
            "url": "https://github.com/acme/shop/pull/12", "headRefOid": head,
            "headRefName": "basket", "baseRefName": "main"
        }]));
    };
    pull(&main);
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"await": "attached"},
        {"commit": "basket.txt"},
        {"report": "done"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    k.kitchn(&["attach", &id, "12"]).ok("kitchn attach");
    signal(&k, "attached");
    let head = reported(&k, &wt);
    let short: String = head.chars().take(8).collect();

    // The stop hook's own check, with #12 at an older head.
    assert_eq!(
        results(&k, &id, 1),
        [format!(
            "ready for its pull request at {short}: sous-chef told"
        )]
    );
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let input = k.pane(&block).map(|p| p.input()).unwrap_or_default();
    let line = input
        .lines()
        .find(|l| l.contains(&format!("{id} is ready for its pull request:")))
        .unwrap_or_else(|| unreachable!("not told: {input}"));
    assert!(
        line.contains("Open or update its pull request (#12 is open, without this work)")
            && !line.contains("kitchn land"),
        "{line}"
    );
    let marked = k.task(&id);
    assert_eq!(marked["ready_head"], json!(head));
    assert_eq!(marked["ready_for"], "pullRequest", "it does not land");
    let status = k.kitchn(&["status"]).ok("kitchn status");
    assert!(
        !status.stdout.contains("ready to land"),
        "{}",
        status.stdout
    );

    // Pushed: the watcher's check has nothing to tell.
    pull(&head);
    k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
    assert_eq!(
        results(&k, &id, 2)[1],
        format!("pull request #12 holds {short}: nobody told")
    );
    assert!(k.task(&id)["ready_head"].is_null(), "nothing left to do");
}

#[test]
fn a_closed_sous_chef_hears_once_when_it_is_back() {
    let k = signing_kitchen();
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"commit": "basket.txt"},
        {"report": "done"},
        {"await": "stop-now"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    let head = reported(&k, &wt);
    k.close_pane(k.sous()["block"].as_str().unwrap_or_default());
    signal(&k, "stop-now");
    // The hook alone keeps the notice: nothing else has asked yet.
    let kept = results(&k, &id, 1);
    assert!(
        kept[0].ends_with(": notice waits in the sous-chef's outbox"),
        "{kept:?}"
    );
    let outbox = k.kr_home().join("sous").join("shop").join("outbox");
    let waiting: Vec<String> = fs::read_dir(&outbox)
        .unwrap_or_else(|e| unreachable!("the outbox: {e}"))
        .filter_map(|e| fs::read_to_string(e.ok()?.path()).ok())
        .filter(|l| l.contains(&format!("{id} is ready to land:")))
        .collect();
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    // The notice reaches the reopened tab, whoever types it.
    wait_for("the notice in the reopened tab", || {
        k.watcher_kitchn(None, &["souschef", "ensure", "--all"]);
        (told(&k, &id, &head) > 0).then_some(())
    });
    k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
    assert_eq!(told(&k, &id, &head), 1);
    let opening = k.brief_of("shop-sous");
    assert!(!opening.contains("is ready to land:"), "{opening}");
}

#[test]
fn a_branch_that_is_not_ready_is_logged_with_the_reason() {
    let k = signing_kitchen();
    let repo = k.repo.clone();
    k.git(&repo, &["config", "--global", "commit.gpgsign", "false"]);
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"stop": "Reading the shop first."},
        {"commit": "basket.txt"},
        {"report": "done"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    let head = reported(&k, &wt);
    let short: String = head.chars().take(8).collect();
    let mut all = results(&k, &id, 2);
    // The two run detached: either may end first.
    all.sort();
    assert_eq!(
        all[0],
        format!(
            "not ready to land: commit {short} is not signed and committed by the project's identity"
        )
    );
    assert_eq!(told(&k, &id, &head), 0);

    // A task kitchn does not know fails, and says so in the log too.
    let unknown = k.watcher_kitchn(None, &["ready", "shop-none"]);
    assert_ne!(unknown.code, Some(0));
    let log = fs::read_to_string(k.kr_home().join("watch.log")).unwrap_or_default();
    assert!(
        log.contains("warn kitchn ready shop-none failed: "),
        "{log}"
    );
}

#[test]
fn an_overlap_is_advice_beside_the_ready_notice_and_holds_nothing_back() {
    let k = signing(Kitchen::on_github());
    let main = k.git(&k.repo, &["rev-parse", "HEAD"]);
    k.gh_pulls(&json!([{
        "number": 7, "title": "Trolley", "body": "", "state": "OPEN",
        "url": "https://github.com/acme/shop/pull/7", "headRefOid": main,
        "headRefName": "trolley", "baseRefName": "main",
        "files": ["basket.txt"], "changedFiles": 1
    }]));
    cooked_before(&k, 7);
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"commit": "basket.txt"},
        {"report": "done"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    let head = reported(&k, &wt);
    let short: String = head.chars().take(8).collect();
    let found = results(&k, &id, 1);
    assert!(
        found[0].contains(&format!(" at {short}")) && found[0].ends_with("sous-chef told"),
        "{found:?}"
    );
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let input = k.pane(&block).map(|p| p.input()).unwrap_or_default();
    let want = format!(
        "It overlaps #7 (basket.txt); consider stacking (kitchn rebase {id} --stack). Nothing waits on that."
    );
    assert!(input.contains(&want), "{input}");
    assert!(input.contains(&format!("{id} is ready ")), "{input}");
    assert!(!input.contains("rebase first"), "{input}");
    assert_eq!(k.task(&id)["ready_head"], json!(head));
}

#[test]
fn an_overlap_that_appears_after_the_notice_is_told_once() {
    let k = signing(Kitchen::on_github());
    let main = k.git(&k.repo, &["rev-parse", "HEAD"]);
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"commit": "basket.txt"},
        {"report": "done"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    reported(&k, &wt);
    let found = results(&k, &id, 1);
    assert!(found[0].ends_with("sous-chef told"), "{found:?}");
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let lines = |text: &str| {
        let input = k.pane(&block).map(|p| p.input()).unwrap_or_default();
        input.lines().filter(|l| l.contains(text)).count()
    };
    let ready = format!("{id} is ready ");
    assert_eq!((lines(&ready), lines("overlaps #7")), (1, 0));

    cooked_before(&k, 7);
    k.gh_pulls(&json!([{
        "number": 7, "title": "Trolley", "body": "", "state": "OPEN",
        "url": "https://github.com/acme/shop/pull/7", "headRefOid": main,
        "headRefName": "trolley", "baseRefName": "main",
        "files": ["basket.txt"], "changedFiles": 1
    }]));
    // The copy every command shares is read again.
    let _gone = fs::remove_dir_all(k.kr_home().join("github/status"));
    for _ in 0..2 {
        k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
    }
    assert_eq!((lines(&ready), lines("overlaps #7")), (2, 1));
}
