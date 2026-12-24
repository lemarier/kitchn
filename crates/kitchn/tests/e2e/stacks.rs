//! A cook that names a file another cook's open pull request changes starts on
//! top of it; one that overlaps it later is told, and moves only when asked.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::harness::Kitchen;
use crate::review_desk::{commit, pr, publish, serve, workbench};

const LINES: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";

/// A kitchen whose `main` has `prices.txt`, with pull request 7 (branch
/// `ana/price`, a cook's) changing its first line. Returns it, the other clone and the
/// pull request as GitHub shows it.
fn with_open_pull() -> (Kitchen, PathBuf, Value) {
    let k = Kitchen::on_github();
    k.start();
    let work = workbench(&k);
    let main = commit(&k, &work, "main", "origin/main", "prices.txt", LINES);
    k.git(&work, &["push", "-q", "origin", "main"]);
    let text = LINES.replace("one", "ONE");
    let head = commit(&k, &work, "ana/price", &main, "prices.txt", &text);
    publish(&k, &work, 7, "ana/price", &head);
    let mut pull = pr(7, &head, "ana/price", "main", "");
    pull["files"] = json!(["prices.txt"]);
    pull["changedFiles"] = json!(1);
    serve(&k, std::slice::from_ref(&pull));
    cooked_before(&k, 7);
    (k, work, pull)
}

/// Records a cook, released since, whose pull request is `number`.
pub fn cooked_before(k: &Kitchen, number: u64) {
    let id = format!("shop-cook{number}");
    let dir = k.kr_home().join("tasks").join(&id);
    let meta = json!({
        "id": id, "role": "cook", "repo": "acme/shop", "root": k.repo, "agent": "claude",
        "pr": number, "created_at": "2026-12-01T09:00:00Z",
        "released_at": "2026-12-02T09:00:00Z"
    });
    fs::create_dir_all(&dir)
        .and_then(|()| fs::write(dir.join("meta.json"), meta.to_string()))
        .unwrap_or_else(|e| unreachable!("{e}"));
}

/// Commits `text` as `file` in the cook's worktree `wt`.
fn cooked(k: &Kitchen, wt: &Path, file: &str, text: &str) {
    fs::write(wt.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
    k.git(wt, &["add", file]);
    k.git(wt, &["commit", "-q", "-m", "feat: cooked"]);
}

/// The subjects on `wt`'s branch past `base`.
fn subjects(k: &Kitchen, wt: &Path, base: &str) -> Vec<String> {
    k.git(wt, &["log", "--format=%s", &format!("{base}..HEAD")])
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_cook_naming_a_file_an_open_pull_request_changes_starts_on_its_branch() {
    let (k, _, pull) = with_open_pull();
    let (id, _, wt) = k.cook("Round what prices.txt lists");
    let task = k.task(&id);
    assert_eq!(task["base"], "origin/ana/price");
    assert_eq!(
        task["stack_on"],
        json!({"pr": 7, "branch": "ana/price", "files": ["prices.txt"]})
    );
    assert_eq!(k.git(&wt, &["rev-parse", "HEAD"]), pull["headRefOid"]);
    let brief = k.brief_of(&id);
    assert!(
        brief.contains("This cook is stacked on #7, which is not merged yet."),
        "{brief}"
    );
    assert!(brief.contains("both change `prices.txt`."), "{brief}");
    // Its commits never land on the other's branch.
    let run = k.kitchn(&["land", &id]);
    assert_ne!(run.code, Some(0), "{}", run.stdout);
    assert!(run.stderr.contains("is stacked on #7"), "{}", run.stderr);
}

#[test]
fn no_overlap_or_the_owners_base_starts_from_the_default_branch() {
    let (k, _, _) = with_open_pull();
    let main = k.git(&k.repo, &["ls-remote", "origin", "refs/heads/main"]);
    let main = main
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    // It names another file: README.md is not in the pull request.
    let (id, _, wt) = k.cook("Say more in README.md");
    assert_eq!(k.task(&id)["base"], "origin/main");
    assert!(k.task(&id)["stack_on"].is_null());
    assert_eq!(k.git(&wt, &["rev-parse", "HEAD"]), main);
    let run = k.kitchn_in(&wt, Some(&id), &["rebase"]).ok("kitchn rebase");
    assert!(!run.stderr.contains("stacked"), "{}", run.stderr);

    let run = k
        .kitchn(&["cook", "--base", "origin/main", "Sort prices.txt"])
        .ok("kitchn cook --base");
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    k.settle();
    let task = k.task(&id);
    let wt = PathBuf::from(task["worktree"].as_str().unwrap_or_default());
    cooked(&k, &wt, "prices.txt", &LINES.replace("eight", "EIGHT"));
    k.kitchn_in(&wt, Some(&id), &["rebase"]).ok("kitchn rebase");
    let task = k.task(&id);
    assert_eq!(task["base"], "origin/main", "the owner's choice stays");
    assert!(task["stack_on"].is_null());
    let run = k.kitchn_in(&wt, Some(&id), &["rebase", "--stack"]);
    assert_ne!(run.code, Some(0));
    assert!(
        run.stderr.contains("was not given with --base"),
        "{}",
        run.stderr
    );
    assert_eq!(k.task(&id)["base"], "origin/main");
}

/// Cooks a task that names and changes `file` while `pull` is open: it is
/// neither stacked nor told of an overlap, even with `--stack`.
fn assert_ignored(k: &Kitchen, pull: &Value, file: &str) {
    serve(k, std::slice::from_ref(pull));
    let (id, _, wt) = k.cook(&format!("Look again at {file}"));
    assert_eq!(k.task(&id)["base"], "origin/main");
    cooked(k, &wt, file, "mine\n");
    let run = k
        .kitchn_in(&wt, Some(&id), &["rebase", "--stack"])
        .ok("kitchn rebase --stack");
    assert!(!run.stderr.contains("overlaps #7"), "{}", run.stderr);
    let none = "no cook's open pull request overlaps it";
    assert!(run.stderr.contains(none), "{}", run.stderr);
    assert!(k.task(&id)["stack_on"].is_null());
}

#[test]
fn a_shared_lockfile_is_no_overlap() {
    let (k, _, mut pull) = with_open_pull();
    pull["files"] = json!(["Cargo.lock"]);
    assert_ignored(&k, &pull, "Cargo.lock");
}

#[test]
fn a_stale_pull_request_is_ignored() {
    let (k, _, mut pull) = with_open_pull();
    pull["updatedAt"] = json!("2020-01-01T00:00:00Z");
    assert_ignored(&k, &pull, "prices.txt");
}

#[test]
fn a_pull_request_no_cook_made_is_ignored() {
    let (k, _, pull) = with_open_pull();
    fs::remove_dir_all(k.kr_home().join("tasks/shop-cook7"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_ignored(&k, &pull, "prices.txt");
}

#[test]
fn a_pushed_cook_is_told_of_an_overlap_and_never_moved() {
    let (k, _, _) = with_open_pull();
    let (id, _, wt) = k.cook("Round the amounts");
    cooked(&k, &wt, "prices.txt", &LINES.replace("eight", "EIGHT"));
    k.git(&wt, &["push", "-q", "origin", "HEAD"]);
    let head = k.git(&wt, &["rev-parse", "HEAD"]);
    let run = k.kitchn_in(&wt, Some(&id), &["rebase"]).ok("kitchn rebase");
    let want = "your branch overlaps #7 (prices.txt); consider stacking. Nothing waits";
    assert!(run.stderr.contains(want), "{}", run.stderr);
    let run = k.kitchn_in(&wt, Some(&id), &["rebase", "--stack"]);
    assert_ne!(run.code, Some(0));
    assert!(
        run.stderr.contains("its branch is pushed"),
        "{}",
        run.stderr
    );
    assert_eq!(k.git(&wt, &["rev-parse", "HEAD"]), head);
    assert_eq!(k.task(&id)["base"], "origin/main");
}

#[test]
fn a_cook_that_changed_the_same_file_is_told_and_stacked_only_when_asked() {
    let (k, work, _) = with_open_pull();
    // Main moved past where the pull request started: that commit is not
    // the cook's.
    let main = commit(&k, &work, "main", "main", "other.txt", "x\n");
    k.git(&work, &["push", "-q", "origin", "main"]);
    let (id, _, wt) = k.cook("Round the amounts");
    assert_eq!(k.task(&id)["base"], "origin/main");
    assert_eq!(k.git(&wt, &["rev-parse", "HEAD"]), main);
    cooked(&k, &wt, "prices.txt", &LINES.replace("eight", "EIGHT"));

    let run = k.kitchn_in(&wt, Some(&id), &["rebase"]).ok("kitchn rebase");
    let want = format!(
        "your branch overlaps #7 (prices.txt); consider stacking (kitchn rebase {id} --stack)"
    );
    assert!(run.stderr.contains(&want), "{}", run.stderr);
    let task = k.task(&id);
    assert_eq!(task["base"], "origin/main");
    assert!(task["stack_on"].is_null() && task["own_from"].is_null());
    assert_eq!(subjects(&k, &wt, "origin/main"), ["feat: cooked"]);

    let run = k
        .kitchn_in(&wt, Some(&id), &["rebase", "--stack"])
        .ok("kitchn rebase --stack");
    assert!(
        run.stderr
            .contains("stacked on #7 now: both change prices.txt"),
        "{}",
        run.stderr
    );
    let task = k.task(&id);
    assert_eq!(
        (&task["base"], &task["stack_on"]["pr"], &task["own_from"]),
        (&json!("origin/ana/price"), &json!(7), &Value::Null)
    );
    assert_eq!(subjects(&k, &wt, "origin/ana/price"), ["feat: cooked"]);
    let both = LINES.replace("one", "ONE").replace("eight", "EIGHT");
    assert_eq!(
        fs::read_to_string(wt.join("prices.txt")).unwrap_or_default(),
        both
    );
}

#[test]
fn a_conflict_with_the_lower_branch_is_the_cooks_to_resolve_once() {
    let (k, _, _) = with_open_pull();
    let (id, _, wt) = k.cook("Round the amounts");
    let from = k.git(&wt, &["rev-parse", "HEAD"]);
    cooked(&k, &wt, "prices.txt", &LINES.replace("one", "Uno"));
    let before = k.git(&wt, &["rev-parse", "HEAD"]);
    let run = k.kitchn_in(&wt, Some(&id), &["rebase", "--stack"]);
    assert_ne!(run.code, Some(0));
    let order = format!("git rebase --onto origin/ana/price {from}");
    assert!(run.stderr.contains(&order), "{}", run.stderr);
    assert_eq!(k.git(&wt, &["rev-parse", "HEAD"]), before);
    assert_eq!(k.task(&id)["own_from"], json!(from));

    // Resolved by hand: the next rebase finds it there.
    k.git(&wt, &["reset", "-q", "--hard", "origin/ana/price"]);
    cooked(&k, &wt, "prices.txt", &LINES.replace("one", "UNO"));
    k.kitchn_in(&wt, Some(&id), &["rebase"]).ok("kitchn rebase");
    let task = k.task(&id);
    assert!(task["own_from"].is_null());
    assert_eq!(task["stack_on"]["pr"], 7);
}

/// Merges pull request 7 on origin as a squash, its branch deleted, and has
/// GitHub say so beside `others`.
fn squash_merged(k: &Kitchen, work: &Path, pull: &Value, others: &[Value]) {
    let text = LINES.replace("one", "ONE");
    commit(k, work, "main", "origin/main", "prices.txt", &text);
    k.git(work, &["push", "-q", "origin", "main", ":ana/price"]);
    let mut pull = pull.clone();
    pull["state"] = json!("MERGED");
    let mut pulls = vec![pull];
    pulls.extend(others.iter().cloned());
    serve(k, &pulls);
    // The copy every command shares is read again.
    let _gone = fs::remove_dir_all(k.kr_home().join("github/status"));
}

/// The lines typed to the sous-chef that say `text`.
fn told(k: &Kitchen, text: &str) -> Vec<String> {
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    k.pane(&block)
        .map(|p| p.input())
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(text))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_merged_lower_pull_request_asks_once_for_a_restack_and_nothing_is_pushed() {
    let (k, work, pull) = with_open_pull();
    k.sous_ready("shop");
    let (id, _, wt) = k.cook("Round what prices.txt lists");
    let both = LINES.replace("one", "ONE").replace("eight", "EIGHT");
    cooked(&k, &wt, "prices.txt", &both);
    k.git(&wt, &["push", "-q", "origin", "HEAD"]);
    let head = k.git(&wt, &["rev-parse", "HEAD"]);
    let branch = k.git(&wt, &["branch", "--show-current"]);
    let mut own = pr(9, &head, &branch, "ana/price", "");
    own["latestReviews"] = json!([{"author": {"login": "dana"}, "state": "APPROVED"}]);
    serve(&k, &[pull.clone(), own.clone()]);
    k.kitchn(&["attach", &id, "9"]).ok("kitchn attach");
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    assert_eq!(told(&k, "is stacked on"), Vec::<String>::new());

    squash_merged(&k, &work, &pull, &[own]);
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    let lines = told(&k, "is stacked on");
    let [line] = lines.as_slice() else {
        unreachable!("told once: {lines:?}")
    };
    for want in [
        format!("#7, which {id} is stacked on, merged."),
        "gh stack checkout 9, then gh stack rebase.".into(),
        "(dana reviewed it): ask ".into(),
        "push only on a yes.".into(),
    ] {
        assert!(line.contains(&want), "{want:?} in {line}");
    }
    let task = k.task(&id);
    assert_eq!(task["base"], "origin/main");
    assert!(task["stack_on"].is_null());
    assert_eq!(task["own_from"], pull["headRefOid"]);
    // Neither the branch here nor the one on origin moved.
    k.kitchn_in(&wt, Some(&id), &["rebase"]).ok("kitchn rebase");
    assert_eq!(k.git(&wt, &["rev-parse", "HEAD"]), head);
    let remote = k.git(&wt, &["ls-remote", "origin", &branch]);
    assert!(remote.starts_with(&head), "{remote}");

    // Restacked by hand: the move is made.
    let from = task["own_from"].as_str().unwrap_or_default().to_owned();
    k.git(&wt, &["fetch", "-q", "origin", "main"]);
    k.git(&wt, &["rebase", "-q", "--onto", "origin/main", &from]);
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    assert!(k.task(&id)["own_from"].is_null());
}

#[test]
fn an_unpushed_cook_leaves_the_merged_commits_behind_when_it_rebases() {
    let (k, work, pull) = with_open_pull();
    let (id, _, wt) = k.cook("Round what prices.txt lists");
    let both = LINES.replace("one", "ONE").replace("eight", "EIGHT");
    cooked(&k, &wt, "prices.txt", &both);
    squash_merged(&k, &work, &pull, &[]);
    let run = k.kitchn_in(&wt, Some(&id), &["rebase"]).ok("kitchn rebase");
    assert!(
        run.stderr
            .contains("#7 merged: your branch goes onto origin/main"),
        "{}",
        run.stderr
    );
    let task = k.task(&id);
    assert_eq!(task["base"], "origin/main");
    assert!(task["stack_on"].is_null() && task["own_from"].is_null());
    assert_eq!(subjects(&k, &wt, "origin/main"), ["feat: cooked"]);
}

#[test]
fn a_lower_pull_request_closed_unmerged_is_the_owners_to_decide_on() {
    let (k, _, mut pull) = with_open_pull();
    k.sous_ready("shop");
    let (id, _, _) = k.cook("Round what prices.txt lists");
    pull["state"] = json!("CLOSED");
    serve(&k, &[pull]);
    let _gone = fs::remove_dir_all(k.kr_home().join("github/status"));
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    assert_eq!(told(&k, "was closed without merging").len(), 1);
    let task = k.task(&id);
    assert_eq!(
        (&task["base"], &task["stack_on"]["pr"]),
        (&json!("origin/ana/price"), &json!(7))
    );
}

#[test]
fn a_rewritten_lower_branch_leaves_its_old_commits_behind() {
    let (k, work, mut pull) = with_open_pull();
    let (id, _, wt) = k.cook("Round what prices.txt lists");
    assert_eq!(k.task(&id)["stack_tip"], pull["headRefOid"]);
    let both = LINES.replace("one", "ONE").replace("eight", "EIGHT");
    cooked(&k, &wt, "prices.txt", &both);
    // Its only commit is made again, saying something else.
    let text = LINES.replace("one", "First");
    let head = commit(&k, &work, "ana/price", "main", "prices.txt", &text);
    publish(&k, &work, 7, "ana/price", &head);
    pull["headRefOid"] = json!(head);
    serve(&k, &[pull]);

    k.kitchn_in(&wt, Some(&id), &["rebase"]).ok("kitchn rebase");
    assert_eq!(subjects(&k, &wt, "origin/ana/price"), ["feat: cooked"]);
    assert_eq!(k.git(&wt, &["rev-parse", "HEAD~1"]), head);
    assert_eq!(
        fs::read_to_string(wt.join("prices.txt")).unwrap_or_default(),
        LINES.replace("one", "First").replace("eight", "EIGHT")
    );
    assert_eq!(k.task(&id)["stack_tip"], json!(head));
}

#[test]
fn a_stacked_cook_that_overlaps_another_pull_request_is_told_and_stays() {
    let (k, work, pull) = with_open_pull();
    k.sous_ready("shop");
    let (id, _, wt) = k.cook("Round what prices.txt lists");
    let head = commit(&k, &work, "ana/tax", "main", "tax.txt", "tax\n");
    publish(&k, &work, 8, "ana/tax", &head);
    cooked_before(&k, 8);
    let mut other = pr(8, &head, "ana/tax", "main", "");
    other["files"] = json!(["tax.txt"]);
    other["changedFiles"] = json!(1);
    serve(&k, &[pull, other]);
    let _gone = fs::remove_dir_all(k.kr_home().join("github/status"));
    cooked(&k, &wt, "tax.txt", "mine\n");
    let run = k.kitchn_in(&wt, Some(&id), &["rebase"]).ok("kitchn rebase");
    let want = "your branch overlaps #8 (tax.txt); consider stacking. Nothing waits on that";
    assert!(run.stderr.contains(want), "{}", run.stderr);
    assert_eq!(told(&k, "overlaps #8"), Vec::<String>::new());
    assert_eq!(k.task(&id)["stack_on"]["pr"], 7);
}

#[test]
fn a_lower_pull_request_merged_before_its_number_was_known_still_asks() {
    let (k, work, pull) = with_open_pull();
    k.sous_ready("shop");
    let (id, _, wt) = k.cook("Round what prices.txt lists");
    let both = LINES.replace("one", "ONE").replace("eight", "EIGHT");
    cooked(&k, &wt, "prices.txt", &both);
    // As for a cook stacked on another's branch before it had one.
    let file = k.kr_home().join("tasks").join(&id).join("meta.json");
    let mut task = k.task(&id);
    task["stack_on"] = json!({"issue": 3, "branch": "ana/price"});
    fs::write(&file, task.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    squash_merged(&k, &work, &pull, &[]);
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    let want = format!("#7, which {id} is stacked on, merged.");
    assert_eq!(told(&k, &want).len(), 1);
    assert_eq!(k.task(&id)["base"], "origin/main");
}
