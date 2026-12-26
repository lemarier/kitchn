//! "Ready to land": a cook's own stop hook and the watcher both ask, in
//! either order, and its sous-chef hears once per head; watch.log says what
//! each asking came to.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};
use crate::stacks::cooked_before;

const TASK: &str = "Add a basket to the shop";

/// A kitchen whose commits are signed by its identity, its sous-chef open.
fn signing_kitchen() -> Kitchen {
    signing(Kitchen::new())
}

/// `k`, its commits signed by its identity and its sous-chef open.
pub fn signing(k: Kitchen) -> Kitchen {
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
        .map_or_default(|p| p.input())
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
    let input = k.pane(&block).map_or_default(|p| p.input());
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
fn a_blocked_cook_is_told_once_as_blocked_and_ready_only_once_done() {
    let k = signing_kitchen();
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"commit": "basket.txt"},
        {"report": "blocked"},
        {"stop": "I cannot go on."},
        {"status": "idle"},
        {"await": "unblocked"},
        {"report": "done"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    let said = "blocked, its report says: sous-chef told";
    assert_eq!(results(&k, &id, 1), [said]);
    let head = k.git(&wt, &["rev-parse", "HEAD"]);
    wait_for("the cook to show idle", || {
        (state(&k, &id) == "done").then_some(())
    });
    // The watcher asks too: not said again.
    k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
    assert_eq!(results(&k, &id, 2)[1], format!("{said} before"));
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let input = k.pane(&block).map_or_default(|p| p.input());
    let lines: Vec<&str> = input
        .lines()
        .filter(|l| l.contains(&format!("{id} is blocked, its report says:")))
        .collect();
    assert_eq!(lines.len(), 1, "{input}");
    let report = wt.join(".kr-report.md");
    assert!(lines[0].contains(&report.display().to_string()), "{input}");
    assert!(!input.contains(&format!("{id} is ready ")), "{input}");
    assert!(k.task(&id)["ready_head"].is_null());
    let status = k.kitchn(&["status"]).ok("kitchn status").stdout;
    let row = status.lines().find(|l| l.contains(&id)).unwrap_or_default();
    assert!(
        row.contains("blocked") && !status.contains("ready to land"),
        "{status}"
    );

    // Unblocked, at the same head: ready as usual.
    signal(&k, "unblocked");
    let short: String = head.chars().take(8).collect();
    assert_eq!(
        results(&k, &id, 3)[2],
        format!("ready to land at {short}: sous-chef told")
    );
    assert_eq!(told(&k, &id, &head), 1);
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
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"stop": "Reading the shop first."},
        {"await": "looked-at"},
        {"commit": "basket.txt"},
        {"report": "done"},
        {"await": "renamed"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    // The first turn's look ends before there is work to find ready.
    results(&k, &id, 1);
    signal(&k, "looked-at");
    let head = reported(&k, &wt);
    // The project's identity is another than the commit's.
    let repo = k.repo.clone();
    k.git(
        &repo,
        &["config", "--global", "user.email", "shop@acme.test"],
    );
    signal(&k, "renamed");
    let short: String = head.chars().take(8).collect();
    let mut all = results(&k, &id, 2);
    // The two run detached: either may end first.
    all.sort();
    assert_eq!(
        all[0],
        format!(
            "not ready to land: commit {short} is not committed by the project's identity, or its signature is another's"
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
fn unsigned_work_is_ready_and_lands_once_the_sous_chef_folds_it() {
    let k = signing_kitchen();
    // The key is out of the agent's reach while it works.
    let (key, away) = (k.root().join("key"), k.root().join("away"));
    let mv = |from: &Path, to: &Path| {
        fs::rename(from, to).unwrap_or_else(|e| unreachable!("{e}"));
    };
    mv(&key, &away);
    k.agents(&json!([
        {"when": "# Pass brief", "do": [{"result": "Verdict: pass"}]},
        {"when": TASK, "do": [
            {"status": "working"},
            {"commit": "basket.txt"},
            {"report": "done"},
            {"status": "idle"},
            {"stop": "Done."},
        ]}
    ]));
    let config = k.kr_home().join("config.json");
    let mut set = fs::read_to_string(&config)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or_else(|| json!({}));
    set["checkCommand"] = json!("test -f basket.txt");
    fs::write(&config, set.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    let (id, _, wt) = k.cook(TASK);
    let head = reported(&k, &wt);
    let signed = |head: &str| {
        k.git(&wt, &["cat-file", "commit", head])
            .contains("\ngpgsig ")
    };
    assert!(!signed(&head));
    let who = k.git(&wt, &["log", "-1", "--format=%cn <%ce>"]);
    assert!(who.ends_with("<cook@example.com>"), "{who}");
    results(&k, &id, 1);
    wait_for("the cook to show idle", || {
        (state(&k, &id) == "done").then_some(())
    });
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let input = k.pane(&block).map_or_default(|p| p.input());
    assert!(
        input.contains(&format!("once reviewed, kitchn fold {id} signs it")),
        "{input}"
    );
    mv(&away, &key);

    let sous = |args: &[&str]| k.kitchn_under(&block, &[], &[], args);
    sous(&["land", &id, "--reviewed", &head]).ok("kitchn land --reviewed");
    let early = sous(&["land", &id]);
    assert_eq!(early.code, Some(1), "{}", early.stdout);
    assert!(early.stderr.contains("is not signed"), "{}", early.stderr);
    // The cook may not have its own work signed, whatever it says it is.
    let own = k.task(&id)["block"].as_str().unwrap_or_default().to_owned();
    for run in [
        k.kitchn_as(&id, &["fold", &id]),
        k.kitchn_from_block(&own, &["fold", &id]),
    ] {
        assert_eq!(run.code, Some(2), "{}", run.stdout);
        assert!(
            run.stderr.contains("sous-chef or the owner"),
            "{}",
            run.stderr
        );
    }
    assert_eq!(k.git(&wt, &["rev-parse", "HEAD"]), head);

    let run = sous(&["fold", &id]).ok("kitchn fold");
    let to = k.git(&wt, &["rev-parse", "HEAD"]);
    assert!(run.stdout.contains(&to), "{}", run.stdout);
    assert!(signed(&to) && to != head);
    assert_eq!(k.git(&wt, &["diff", &head, &to]), "");
    assert_eq!(k.task(&id)["reviewed_head"], to.as_str());
    assert_eq!(k.task(&id)["ready_head"], to.as_str());
    sous(&["land", &id]).ok("kitchn land");
    let main = k.git(&k.root().join("remote/shop.git"), &["rev-parse", "main"]);
    assert_eq!(main, to);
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
    let input = k.pane(&block).map_or_default(|p| p.input());
    let want = format!(
        "It overlaps #7 (basket.txt); consider stacking (kitchn rebase {id} --stack). Nothing waits on that."
    );
    assert!(input.contains(&want), "{input}");
    assert!(input.contains(&format!("{id} is ready ")), "{input}");
    assert!(!input.contains("rebase first"), "{input}");
    assert_eq!(k.task(&id)["ready_head"], json!(head));
}

#[test]
fn a_pull_request_whose_files_are_not_all_read_is_said_beside_the_notice() {
    let k = signing(Kitchen::on_github());
    let main = k.git(&k.repo, &["rev-parse", "HEAD"]);
    // The fake gh has no answer for the full list.
    let first: Vec<String> = (0..100).map(|n| format!("trolley/{n}.txt")).collect();
    k.gh_pulls(&json!([{
        "number": 7, "title": "Trolley", "body": "", "state": "OPEN",
        "url": "https://github.com/acme/shop/pull/7", "headRefOid": main,
        "headRefName": "trolley", "baseRefName": "main",
        "files": first, "changedFiles": 101
    }]));
    cooked_before(&k, 7);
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
    let input = k.pane(&block).map_or_default(|p| p.input());
    let want = "Its comparison with the open pull requests is incomplete: only 100 of #7's 101 files are compared: ";
    assert!(input.contains(want), "{input}");
    assert!(input.contains("Nothing waits on that."), "{input}");
    assert!(!input.contains("overlaps #7"), "{input}");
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
        let input = k.pane(&block).map_or_default(|p| p.input());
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

#[test]
fn a_cook_whose_lower_pull_request_closes_is_told_again_once() {
    let k = signing(Kitchen::on_github());
    let main = k.git(&k.repo, &["rev-parse", "HEAD"]);
    let lower = |state: &str| {
        k.gh_pulls(&json!([{
            "number": 7, "title": "Trolley", "body": "", "state": state,
            "url": "https://github.com/acme/shop/pull/7", "headRefOid": main,
            "headRefName": "trolley", "baseRefName": "main",
            "files": ["trolley.txt"], "changedFiles": 1
        }]));
        // The copy every command shares is read again.
        let _gone = fs::remove_dir_all(k.kr_home().join("github/status"));
    };
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"await": "stacked"},
        {"commit": "basket.txt"},
        {"report": "done"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    let mut task = k.task(&id);
    task["stack_on"] = json!({"pr": 7, "branch": "trolley"});
    let file = k.kr_home().join("tasks").join(&id).join("meta.json");
    fs::write(&file, task.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    lower("OPEN");
    signal(&k, "stacked");
    reported(&k, &wt);
    results(&k, &id, 1);
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let lines = |text: &str| {
        let input = k.pane(&block).map_or_default(|p| p.input());
        input.lines().filter(|l| l.contains(text)).count()
    };
    let ready = format!("{id} is ready ");
    let closed = "#7, which it is stacked on, was closed without merging";
    let on_top = "with kitchn pr open --base trolley";
    assert_eq!((lines(&ready), lines(on_top), lines(closed)), (1, 1, 0));

    // The same head, twice: the new line once, nothing on top of #7.
    lower("CLOSED");
    for _ in 0..2 {
        k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
        assert_eq!((lines(&ready), lines(on_top), lines(closed)), (2, 1, 1));
    }
}

/// Kills the job's process group whatever the test did.
struct Reaper(i64);

impl Reaper {
    /// The cook's job 1, once it is recorded.
    fn of_job(k: &Kitchen) -> Self {
        Self(wait_for("the cook's job", || {
            crate::harness::read_json(&k.kr_home().join("jobs/1.json"))["pgid"].as_i64()
        }))
    }

    fn kill(&self) {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", self.0)])
            .stderr(std::process::Stdio::null())
            .status();
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Starts job 1 (check), which runs until the file `go` is in the worktree.
fn check_job() -> Value {
    json!({"kitchn": ["job", "start", "--name", "check", "--log", "check.log", "--",
                      "sh", "-c", "while [ ! -e go ]; do sleep 0.05; done; echo passed"]})
}

const HELD: &str = "not ready to land: it waits for its job 1 (check)";

#[test]
fn a_cook_whose_job_runs_is_told_ready_once_when_the_job_has_ended() {
    let k = signing_kitchen();
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"commit": "basket.txt"},
        check_job(),
        {"report": "done"},
        {"status": "idle"},
        {"stop": "Done but for the check."},
        {"await": "checked"},
        {"commit": "size.txt"},
        {"report": "done"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    let _reaper = Reaper::of_job(&k);
    let early = reported(&k, &wt);
    assert_eq!(results(&k, &id, 1), [HELD]);
    assert_eq!(told(&k, &id, &early), 0);
    assert!(k.task(&id)["ready_head"].is_null());
    let status = k.kitchn(&["status"]).ok("kitchn status");
    assert!(
        status
            .stdout
            .lines()
            .any(|l| l.contains(&id) && l.contains("waits for its job 1 (check)")),
        "{}",
        status.stdout
    );
    // Every other look while it runs says the same, and so does the sweep.
    k.watcher_kitchn(None, &["job", "sweep", "--confirm"])
        .ok("kitchn job sweep");
    k.settle();
    k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
    assert_eq!(results(&k, &id, 2), [HELD, HELD]);

    // The end goes to the cook, which has yet to act on it.
    fs::write(wt.join("go"), "").unwrap_or_else(|e| unreachable!("{e}"));
    wait_for("the cook told of its job's end", || {
        crate::harness::read_json(&k.kr_home().join("jobs/1.json"))["ownerTold"]
            .is_string()
            .then_some(())
    });
    k.settle();
    assert_eq!(told(&k, &id, &early), 0, "its report is not final yet");

    signal(&k, "checked");
    let last = wait_for("the ready line", || {
        let head = k.git(&wt, &["rev-parse", "HEAD"]);
        (told(&k, &id, &head) == 1).then_some(head)
    });
    assert_ne!(last, early, "the head it has now");
    k.watcher_kitchn(None, &["ready", &id]).ok("kitchn ready");
    assert_eq!(told(&k, &id, &last), 1);
    assert_eq!(told(&k, &id, &early), 0);
}

#[test]
fn a_job_gone_without_an_end_line_holds_a_closed_cook_no_longer() {
    let k = signing_kitchen();
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"commit": "basket.txt"},
        check_job(),
        {"report": "done"},
        {"status": "idle"},
        {"stop": "Done but for the check."},
    ]}]));
    let (id, block, wt) = k.cook(TASK);
    let reaper = Reaper::of_job(&k);
    let head = reported(&k, &wt);
    assert_eq!(results(&k, &id, 1), [HELD]);
    k.close_pane(&block);
    // Killed with its wrapper: no exit code, and nothing tells its end but
    // the watcher's sweep, which finds no tab to type it into.
    reaper.kill();
    wait_for("the job gone without an end line", || {
        let list = k.kitchn(&["job", "list", "--json"]).ok("kitchn job list");
        let jobs: Value = serde_json::from_str(&list.stdout).ok()?;
        (jobs[0]["state"] == "gone" && jobs[0]["exit"].is_null()).then_some(())
    });
    for _ in 0..2 {
        k.watcher_kitchn(None, &["job", "sweep", "--confirm"])
            .ok("kitchn job sweep");
        k.settle();
    }
    let all = results(&k, &id, 2);
    assert_eq!(all.len(), 2, "looked at again once: {all:?}");
    assert!(all[1].ends_with(": sous-chef told"), "{all:?}");
    assert_eq!(told(&k, &id, &head), 1);
}

/// A cook that reported `first` while its sous-chef was closed: its notice
/// waits in the outbox. The kitchen, the cook, its worktree and its head.
fn noticed_while_closed(first: &str) -> (Kitchen, String, PathBuf, String) {
    let k = signing_kitchen();
    k.agents(&json!([{"when": TASK, "do": [
        {"status": "working"},
        {"commit": "basket.txt"},
        {"report": first},
        {"status": "idle"},
        {"await": "stop-now"},
        {"stop": "Done."},
    ]}]));
    let (id, _, wt) = k.cook(TASK);
    wait_for("the cook to show idle", || {
        (state(&k, &id) == "done").then_some(())
    });
    k.close_pane(k.sous()["block"].as_str().unwrap_or_default());
    signal(&k, "stop-now");
    let kept = results(&k, &id, 1);
    assert!(
        kept[0].ends_with(": notice waits in the sous-chef's outbox"),
        "{kept:?}"
    );
    let head = k.git(&wt, &["rev-parse", "HEAD"]);
    (k, id, wt, head)
}

/// What the reopened sous-chef was told about `id`, once a line holding
/// `last` is there: the lines typed, its opening message apart.
fn heard(k: &Kitchen, id: &str, last: &str) -> Vec<String> {
    k.watcher_kitchn(None, &["ready", id]).ok("kitchn ready");
    let lines = wait_for("the newer notice in the reopened tab", || {
        k.watcher_kitchn(None, &["souschef", "ensure", "--all"]);
        let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
        let lines: Vec<String> = k
            .pane(&block)
            .map_or_default(|p| p.input())
            .lines()
            .filter(|l| l.contains(&format!("kitchn: {id} is ")))
            .map(str::to_owned)
            .collect();
        lines.iter().any(|l| l.contains(last)).then_some(lines)
    });
    let opening = k.brief_of("shop-sous");
    assert!(!opening.contains(&format!("kitchn: {id} is ")), "{opening}");
    lines
}

/// Whether watch.log says a line about `id` was dropped for `why`.
fn dropped(k: &Kitchen, id: &str, why: &str) -> bool {
    fs::read_to_string(k.kr_home().join("watch.log"))
        .unwrap_or_default()
        .lines()
        .any(|l| l.contains(&format!("about {id} is dropped, not typed: {why}")))
}

#[test]
fn a_ready_notice_that_waited_is_dropped_once_its_cook_is_blocked() {
    let (k, id, wt, _) = noticed_while_closed("done");
    fs::write(wt.join(".kr-report.md"), "Outcome: blocked\n")
        .unwrap_or_else(|e| unreachable!("{e}"));
    let lines = heard(&k, &id, "is blocked, its report says:");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(dropped(&k, &id, "its report says it is blocked"));
}

#[test]
fn a_blocked_notice_that_waited_is_dropped_once_its_cook_is_done() {
    let (k, id, wt, head) = noticed_while_closed("blocked");
    fs::write(wt.join(".kr-report.md"), "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
    let lines = heard(&k, &id, "is ready to land:");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(told(&k, &id, &head), 1);
    assert!(dropped(&k, &id, "its report no longer says it is blocked"));
}

#[test]
fn a_ready_notice_that_waited_is_dropped_once_its_branch_moved() {
    let (k, id, wt, head) = noticed_while_closed("done");
    k.git(&wt, &["commit", "-q", "--allow-empty", "-m", "fix: size"]);
    let next = k.git(&wt, &["rev-parse", "HEAD"]);
    let short: String = next.chars().take(8).collect();
    let lines = heard(&k, &id, &short);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!((told(&k, &id, &head), told(&k, &id, &next)), (0, 1));
    assert!(dropped(&k, &id, "its branch is at"));
}

#[test]
fn a_ready_notice_dropped_for_a_draft_is_told_once_the_same_head_is_done() {
    let (k, id, wt, head) = noticed_while_closed("done");
    let report = wt.join(".kr-report.md");
    fs::write(&report, "Outcome: draft\n").unwrap_or_else(|e| unreachable!("{e}"));
    wait_for("the notice to be dropped", || {
        k.watcher_kitchn(None, &["souschef", "ensure", "--all"]);
        dropped(&k, &id, "its report is a draft again").then_some(())
    });
    assert_eq!(told(&k, &id, &head), 0);

    fs::write(&report, "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
    let lines = heard(&k, &id, "is ready to land:");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(told(&k, &id, &head), 1);
}
