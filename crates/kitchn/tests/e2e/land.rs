//! `kitchn land`: a cook's reviewed branch reaches origin only through the
//! pass, a read-only agent that judges the history; a send back blocks the
//! push and tells the sous-chef. A landing marks the cook done and closes
//! its tab and its inspections' panes, unless one would lose something;
//! closing never fails the landing.

use std::process::Command;

use serde_json::{Value, json};

use crate::harness::{Kitchen, Run, run_within, wait_for};

const TASK: &str = "Add a basket to the shop";

/// The cook commits and reports; the inspector and the pass answer as
/// told.
fn brigade(pass: &str) -> Value {
    json!([
        {"when": "# Pass brief", "do": [{"result": pass}]},
        {"when": "# Inspector brief", "do": [{"result": "Verdict: sound"}]},
        {"when": TASK, "do": [
            {"commit": "basket.txt"},
            {"report": "done"},
            {"status": "idle"}
        ]}
    ])
}

/// Sets the house's check command.
fn check_with(k: &Kitchen, command: &str) {
    let path = k.kr_home().join("config.json");
    let mut config: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    config["checkCommand"] = json!(command);
    std::fs::write(&path, config.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
}

/// A cook that finished, and its head; the house's check command looks for
/// the cook's file in a clean checkout of the head.
fn cooked(k: &Kitchen) -> (String, String) {
    check_with(k, "test -f basket.txt");
    let (id, _, wt) = k.cook(TASK);
    wait_for("the cook's report", || {
        std::fs::read_to_string(wt.join(".kr-report.md")).ok()
    });
    (id, k.git(&wt, &["rev-parse", "HEAD"]))
}

/// Records `head` as reviewed, as the sous-chef does from its own pane.
fn review(k: &Kitchen, id: &str, head: &str) {
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    assert!(block.starts_with("block:"), "the sous-chef has a pane");
    k.kitchn_from_pane("shop-sous", &block, &["land", id, "--reviewed", head])
        .ok("kitchn land --reviewed from the sous-chef's pane");
}

fn origin_main(k: &Kitchen) -> String {
    k.git(&k.root().join("remote/shop.git"), &["rev-parse", "main"])
}

fn pass_runs(k: &Kitchen) -> Vec<Value> {
    k.agent_runs()
        .into_iter()
        .filter(|r| r["rule"] == "# Pass brief")
        .collect()
}

#[test]
fn an_inspected_branch_lands_through_the_pass() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade("Verdict: pass"));
    let (id, head) = cooked(&k);
    let before = origin_main(&k);

    // Nothing reviewed yet: refused before any agent runs.
    let run = k.kitchn(&["land", &id]);
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    assert!(
        run.stderr.contains("has no reviewed head"),
        "{}",
        run.stderr
    );
    let dry = k.kitchn(&["land", &id, "--dry-run"]);
    assert_eq!(dry.code, Some(1), "a refused dry run fails: {}", dry.stderr);
    assert_eq!(pass_runs(&k), [] as [Value; 0]);

    // An inspection records nothing: only the sous-chef says it was reviewed.
    let insp = k.kitchn_as(&id, &["inspect", &id]).ok("kitchn inspect");
    assert!(insp.stdout.starts_with(&format!("{id}-inspect-1")));
    wait_for("the inspection", || {
        let t = k.task(&format!("{id}-inspect-1"));
        k.agent_runs()
            .iter()
            .any(|r| r["rule"] == "# Inspector brief")
            .then_some(t)
    });
    assert!(k.task(&id)["reviewed_head"].is_null());
    let run = k.kitchn(&["land", &id]);
    assert!(
        run.stderr.contains("has no reviewed head"),
        "{}",
        run.stderr
    );
    // Neither the owner's terminal, the cook, nor the sous-chef's id from
    // another pane records a review.
    for run in [
        k.kitchn(&["land", &id, "--reviewed", &head]),
        k.kitchn_as(&id, &["land", &id, "--reviewed", &head]),
        k.kitchn_as("shop-sous", &["land", &id, "--reviewed", &head]),
    ] {
        assert_ne!(run.code, Some(0), "{}", run.stdout);
        assert!(
            run.stderr.contains("sous-chef records a review"),
            "{}",
            run.stderr
        );
    }
    assert!(k.task(&id)["reviewed_head"].is_null());
    review(&k, &id, &head);
    assert_eq!(k.task(&id)["reviewed_head"], head.as_str());
    assert_eq!(k.task(&id)["reviewed_onto"], "main");

    let dry = k
        .kitchn(&["land", &id, "--dry-run"])
        .ok("kitchn land --dry-run");
    assert!(
        dry.stdout.contains("would land: 1 commit onto main"),
        "{}",
        dry.stdout
    );
    assert_eq!(origin_main(&k), before, "a dry run pushes nothing");
    let runs = pass_runs(&k);
    assert_eq!(runs.len(), 1);
    let pass = runs.first().cloned().unwrap_or_default();
    assert_eq!(pass["mode"], "headless");
    let argv: Vec<&str> = pass["argv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        argv.windows(2).any(|w| w == ["--model", "sonnet"]),
        "the pass runs on its station's default model: {argv:?}"
    );
    assert!(
        pass["brief"]
            .as_str()
            .is_some_and(|b| b.contains("feat: add basket.txt")),
        "the pass reads the outgoing commits"
    );

    let landed = k.kitchn(&["land", &id]).ok("kitchn land");
    assert!(
        landed
            .stdout
            .contains(&format!("landed: 1 commit onto main at {head}")),
        "{}",
        landed.stdout
    );
    assert_eq!(origin_main(&k), head);
    assert_eq!(pass_runs(&k).len(), 2, "each landing runs the pass afresh");
    assert_eq!(k.task(&id)["landed"]["head"], head.as_str());
}

#[test]
fn a_send_back_blocks_the_push_and_tells_the_sous_chef() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade(
        "Verdict: send back\nReasons:\n- basket: the body does not say why (PASS-REASON)",
    ));
    let (id, head) = cooked(&k);
    let before = origin_main(&k);
    review(&k, &id, &head);

    let run = k.kitchn(&["land", &id]);
    assert_eq!(run.code, Some(1), "{}", run.stdout);
    assert!(run.stderr.contains("PASS-REASON"), "{}", run.stderr);
    assert_eq!(origin_main(&k), before, "nothing was pushed");
    let block = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    wait_for("the send back in the sous-chef's pane", || {
        k.pane(&block)
            .map(|p| p.input())
            .filter(|i| i.contains("the pass sent back") && i.contains("PASS-REASON"))
    });
}

#[test]
fn a_commit_that_is_not_formatted_is_named_before_the_pass() {
    let k = Kitchen::new();
    k.start();
    // A Rust project needs no setting: kitchn's own check runs `cargo`.
    k.fake_program(
        "cargo",
        "case \"$1\" in\n  fmt) test ! -f ugly.rs || { echo 'Diff in ugly.rs'; exit 1; } ;;\n  check) ;;\n  *) exit 9 ;;\nesac",
    );
    k.agents(&json!([
        {"when": "# Pass brief", "do": [{"result": "Verdict: pass"}]},
        {"when": TASK, "do": [
            {"commit": "Cargo.toml"},
            {"commit": "basket.txt"},
            {"commit": "ugly.rs"},
            {"commit": "lamp.txt"},
            {"report": "done"},
            {"status": "idle"}
        ]}
    ]));
    let (id, head) = cooked(&k);
    let before = origin_main(&k);
    review(&k, &id, &head);
    let ugly = k.git(
        &k.root().join("src/shop"),
        &["rev-parse", "--short=12", &format!("{head}~1")],
    );

    // The cook's own run of the check says the same as the landing's.
    for run in [
        k.kitchn_as(&id, &["land", &id, "--commits"]),
        k.kitchn(&["land", &id]),
    ] {
        assert_eq!(run.code, Some(1), "{}", run.stdout);
        assert!(
            run.stderr.contains(&format!("{ugly} feat: add ugly.rs: ")),
            "{}",
            run.stderr
        );
        assert!(run.stderr.contains("Diff in ugly.rs"), "{}", run.stderr);
    }
    assert!(pass_runs(&k).is_empty(), "no agent ran");
    assert_eq!(origin_main(&k), before);
}

#[test]
fn a_fixup_commit_lands_folded_into_the_commit_it_repairs() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Pass brief", "do": [{"result": "Verdict: pass"}]},
        {"when": TASK, "do": [
            {"commit": "basket.txt"},
            {"commit": "lamp.txt"},
            {"commit": "basket.txt", "message": "fixup! feat: add basket.txt"},
            {"report": "done"},
            {"status": "idle"}
        ]}
    ]));
    let (id, head) = cooked(&k);
    review(&k, &id, &head);
    let checked = k
        .kitchn_as(&id, &["land", &id, "--commits"])
        .ok("the cook's own check");
    assert!(
        checked
            .stdout
            .contains("2 commits pass landing's fixed checks for origin/main"),
        "folded: {}",
        checked.stdout
    );
    assert!(pass_runs(&k).is_empty(), "no agent runs for it");
    let run = k.kitchn(&["land", &id]).ok("kitchn land");
    assert!(
        run.stdout.contains("landed: 2 commits onto main"),
        "{} {}",
        run.stdout,
        checked.stdout
    );
    let remote = k.root().join("remote/shop.git");
    assert_eq!(
        k.git(&remote, &["log", "-2", "--format=%s", "main"]),
        "feat: add lamp.txt\nfeat: add basket.txt"
    );
    assert_eq!(
        k.git(&remote, &["show", "main~1:basket.txt"])
            .lines()
            .count(),
        2,
        "the repair is in the commit it repairs"
    );
    let runs = pass_runs(&k);
    assert!(
        runs.iter()
            .all(|r| r["brief"].as_str().is_some_and(|b| !b.contains("fixup!"))),
        "the pass reads the folded history"
    );
    assert_eq!(runs.len(), 1);
    // The branch follows what landed.
    let landed = k.task(&id)["landed"].clone();
    assert_eq!(landed["from"], head.as_str());
    assert_eq!(landed["head"], origin_main(&k).as_str());
    assert_eq!(
        k.git(
            &k.root().join("src/shop"),
            &[
                "rev-parse",
                k.task(&id)["branch"].as_str().unwrap_or_default()
            ]
        ),
        origin_main(&k),
        "{}",
        run.stderr
    );
}

#[test]
fn a_first_read_of_a_long_range_is_whole() {
    use std::fmt::Write as _;
    let k = Kitchen::new();
    k.start();
    let mut long = String::new();
    for n in 0..12_000 {
        writeln!(long, "shelf number {n} of the shop").unwrap_or_else(|e| unreachable!("{e}"));
    }
    k.agents(&json!([
        {"when": "# Pass brief", "do": [{"result": "Verdict: pass"}]},
        {"when": TASK, "do": [
            {"commit": "basket.txt"},
            {"write": "shelves.txt", "text": long},
            {"commit": "shelves.txt"},
            {"commit": "lamp.txt"},
            {"report": "done"},
            {"status": "idle"}
        ]}
    ]));
    let (id, head) = cooked(&k);
    review(&k, &id, &head);
    k.kitchn(&["land", &id]).ok("kitchn land");
    let briefs: Vec<String> = pass_runs(&k)
        .iter()
        .filter_map(|r| r["brief"].as_str().map(str::to_owned))
        .collect();
    assert!(briefs.len() > 2, "{} runs", briefs.len());
    assert!(
        pass_runs(&k)
            .iter()
            .all(|r| !r["argv"].to_string().contains("shelf number")),
        "no brief is an argument"
    );
    let read: Vec<&str> = briefs
        .iter()
        .flat_map(|b| b.lines())
        .filter_map(|l| l.strip_prefix("+shelf number "))
        .collect();
    let want: Vec<String> = (0..12_000).map(|n| format!("{n} of the shop")).collect();
    assert!(read == want, "{} lines of 12000 read", read.len());
    for (n, b) in (1..).zip(&briefs) {
        assert!(b.contains(&format!("you have page {n}")), "page {n}");
        assert!(
            b.contains("feat: add lamp.txt"),
            "page {n} lists every commit"
        );
    }
    assert_eq!(origin_main(&k), head);
}

#[test]
fn a_second_run_adds_no_finding_on_an_unchanged_commit() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade("Verdict: pass"));
    let (id, head) = cooked(&k);
    review(&k, &id, &head);
    k.kitchn(&["land", &id, "--dry-run"]).ok("the full read");

    // The same commit, and now the pass finds something in it.
    k.agents(&brigade(&format!(
        "Verdict: send back\nReasons:\n- {} feat: add basket.txt: LATE-FINDING",
        &head[..12]
    )));
    let run = k.kitchn(&["land", &id]).ok("kitchn land");
    assert!(
        run.stderr.contains("does not count") && run.stderr.contains("LATE-FINDING"),
        "{}",
        run.stderr
    );
    assert_eq!(origin_main(&k), head);
    let runs = pass_runs(&k);
    let brief = runs
        .last()
        .and_then(|r| r["brief"].as_str())
        .unwrap_or_default();
    assert!(
        brief.contains("(patch unchanged since you read it)"),
        "{brief}"
    );
}

/// Three finished and reviewed cooks, each with one commit of its own file
/// and its own text; the pass passes them all.
struct Three {
    k: Kitchen,
    /// Each cook's id, pane, worktree and head.
    cooks: Vec<(String, String, std::path::PathBuf, String)>,
}

fn three(files: [&str; 3], check: &str) -> Three {
    let k = Kitchen::new();
    k.start();
    // The remote keeps a line for each push it takes.
    k.git(
        &k.root().join("remote/shop.git"),
        &["config", "core.logAllRefUpdates", "true"],
    );
    let tasks = ["Buy a lamp", "Buy a rug", "Buy a sofa"];
    let mut rules = vec![json!({"when": "# Pass brief", "do": [{"result": "Verdict: pass"}]})];
    rules.extend(tasks.iter().zip(files).map(|(task, file)| {
        json!({"when": task, "do": [
            {"write": file, "text": format!("{task}\n")},
            {"commit": file},
            {"report": "done"},
            {"status": "idle"}
        ]})
    }));
    k.agents(&json!(rules));
    check_with(&k, check);
    let cooks = tasks
        .iter()
        .map(|task| {
            let (id, block, wt) = k.cook(task);
            wait_for("the cook's report", || {
                std::fs::read_to_string(wt.join(".kr-report.md")).ok()
            });
            let head = k.git(&wt, &["rev-parse", "HEAD"]);
            review(&k, &id, &head);
            (id, block, wt, head)
        })
        .collect();
    Three { k, cooks }
}

impl Three {
    fn id(&self, n: usize) -> &str {
        &self.cooks[n].0
    }

    fn files_on_main(&self) -> String {
        let remote = self.k.root().join("remote/shop.git");
        self.k
            .git(&remote, &["ls-tree", "--name-only", "main"])
            .replace('\n', " ")
    }

    /// How many pushes moved origin's main since the start.
    fn pushes(&self) -> usize {
        let remote = self.k.root().join("remote/shop.git");
        std::fs::read_to_string(remote.join("logs/refs/heads/main"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn sous_hears(&self, what: &[&str]) {
        let block = self.k.sous()["block"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        wait_for("the line in the sous-chef's pane", || {
            self.k
                .pane(&block)
                .map(|p| p.input())
                .filter(|i| what.iter().all(|w| i.contains(w)))
        });
    }
}

#[test]
fn ready_branches_land_together_with_one_check_and_one_push() {
    let t = three(
        ["lamp.txt", "rug.txt", "sofa.txt"],
        "echo run >> \"$HOME/checks\"",
    );
    let k = &t.k;
    let run = k
        .kitchn(&["land", "--ready", "--onto", "main"])
        .ok("kitchn land --ready");
    assert_eq!(t.files_on_main(), "README.md lamp.txt rug.txt sofa.txt");
    assert_eq!(t.pushes(), 1, "one push for all three");
    let checks = std::fs::read_to_string(k.root().join("home/checks")).unwrap_or_default();
    assert_eq!(checks.lines().count(), 1, "one check for all three");
    assert_eq!(pass_runs(k).len(), 3, "each history is judged");
    for (n, (id, block, wt, head)) in t.cooks.iter().enumerate() {
        let landed = k.task(id)["landed"].clone();
        let at = landed["head"].as_str().unwrap_or_default().to_owned();
        assert!(
            run.stdout
                .contains(&format!("{id} landed: 1 commit onto main at {at}")),
            "{}",
            run.stdout
        );
        // Its branch follows what landed, and its cook hears so.
        assert_eq!(k.git(wt, &["rev-parse", "HEAD"]), at, "{}", run.stderr);
        assert_eq!(k.git(wt, &["status", "--porcelain", "-uno"]), "");
        // Landed, its tab closes; what it was told stays in its feed.
        assert!(
            run.stdout
                .contains(&format!("{id}: tab closed after landing")),
            "{}",
            run.stdout
        );
        assert!(k.pane(block).is_none(), "{id}'s tab closed");
        let told =
            std::fs::read_to_string(k.kr_home().join("tasks").join(id).join("activity.jsonl"))
                .unwrap_or_default();
        if n == 0 {
            assert_eq!(&at, head, "the first lands as it was");
            assert!(!told.contains("kitchn rebased"), "{told}");
        } else {
            assert_ne!(&at, head);
            assert_eq!(landed["from"], head.as_str());
            assert!(
                told.contains("kitchn rebased your branch") && told.contains(&at[..12]),
                "{told}"
            );
        }
    }
    let last = k.task(t.id(2))["landed"]["head"].clone();
    assert_eq!(last, origin_main(k).as_str());
    // Nothing is left to land, and nothing runs again.
    let again = k
        .kitchn(&["land", "--ready", "--onto", "main"])
        .ok("kitchn land --ready again");
    assert!(
        again.stdout.contains("Nothing is ready"),
        "{}",
        again.stdout
    );
    assert_eq!((t.pushes(), pass_runs(k).len()), (1, 3));
}

#[test]
fn branches_behind_their_target_are_rebased_and_land_together() {
    let t = three(["lamp.txt", "rug.txt", "sofa.txt"], "test -f news.txt");
    let k = &t.k;
    // Someone lands on main after the cooks started: one file is new, one
    // is the rug's.
    k.git(&k.root(), &["clone", "-q", "remote/shop.git", "other"]);
    let other = k.root().join("other");
    for (file, text) in [("news.txt", "news\n"), ("rug.txt", "their rug\n")] {
        std::fs::write(other.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
    }
    k.git(&other, &["add", "."]);
    k.git(&other, &["commit", "-q", "-m", "feat: add the news"]);
    k.git(&other, &["push", "-q", "origin", "HEAD:main"]);
    let theirs = origin_main(k);

    let run = k.kitchn(&["land", "--ready", "--onto", "main"]);
    assert_eq!(run.code, Some(1), "the rug does not land: {}", run.stdout);
    let rug = t.id(1);
    assert!(
        run.stderr.contains(&format!("{rug} does not land"))
            && run.stderr.contains("conflicts in rug.txt"),
        "{}",
        run.stderr
    );
    assert!(k.task(rug)["landed"].is_null());
    assert_eq!(
        t.files_on_main(),
        "README.md lamp.txt news.txt rug.txt sofa.txt",
        "{}",
        run.stderr
    );
    assert_eq!(t.pushes(), 2, "theirs, and one for the batch");
    let mut below = theirs;
    for n in [0, 2] {
        let (id, _, wt, head) = &t.cooks[n];
        let landed = k.task(id)["landed"].clone();
        assert_eq!(landed["from"], head.as_str(), "{id} was rebased");
        let at = landed["head"].as_str().unwrap_or_default().to_owned();
        assert_eq!(k.git(wt, &["rev-parse", "HEAD~1"]), below);
        assert_eq!(k.git(wt, &["rev-parse", "HEAD"]), at, "its branch follows");
        below = at;
    }
    assert_eq!(origin_main(k), below);
}

#[test]
fn a_task_that_conflicts_is_dropped_from_the_batch() {
    let t = three(["corner.txt", "corner.txt", "sofa.txt"], "true");
    let (lamp, rug, sofa) = (t.id(0), t.id(1), t.id(2));
    let run = t.k.kitchn(&["land", "--onto", "main", lamp, rug, sofa]);
    assert_eq!(run.code, Some(1), "one did not land: {}", run.stdout);
    assert!(
        run.stderr.contains(&format!("{rug} does not land"))
            && run.stderr.contains(&format!("after {lamp}"))
            && run.stderr.contains("conflicts in corner.txt"),
        "{}",
        run.stderr
    );
    assert_eq!(t.files_on_main(), "README.md corner.txt sofa.txt");
    assert_eq!(t.pushes(), 1);
    assert!(t.k.task(rug)["landed"].is_null());
    // Its branch is as its cook left it.
    let (_, _, wt, head) = &t.cooks[1];
    assert_eq!(&t.k.git(wt, &["rev-parse", "HEAD"]), head);
}

#[test]
fn the_task_that_breaks_the_combined_check_goes_back_and_two_land() {
    // Each passes by itself; the rug and the lamp do not go together.
    let t = three(
        ["lamp.txt", "rug.txt", "sofa.txt"],
        "! { test -f lamp.txt && test -f rug.txt; } || { echo LAMP-ON-RUG; exit 1; }",
    );
    let (lamp, rug, sofa) = (t.id(0), t.id(1), t.id(2));
    let run = t.k.kitchn(&["land", "--onto", "main", lamp, rug, sofa]);
    assert_eq!(run.code, Some(1), "{}", run.stdout);
    assert_eq!(t.files_on_main(), "README.md lamp.txt sofa.txt");
    assert_eq!(t.pushes(), 1);
    assert!(t.k.task(rug)["landed"].is_null());
    assert!(run.stderr.contains("LAMP-ON-RUG"), "{}", run.stderr);
    t.sous_hears(&[
        &format!("{rug} breaks the repository's checks"),
        &format!("with {lamp} before it"),
        "LAMP-ON-RUG",
    ]);
}

#[test]
fn a_head_changed_after_its_review_is_refused() {
    let t = three(["lamp.txt", "rug.txt", "sofa.txt"], "true");
    let k = &t.k;
    let (rug, _, wt, _) = &t.cooks[1];
    std::fs::write(wt.join("rug.txt"), "a bigger rug\n").unwrap_or_else(|e| unreachable!("{e}"));
    k.git(wt, &["commit", "-qam", "feat: grow the rug"]);
    let before = origin_main(k);
    let run = k.kitchn(&["land", "--onto", "main", rug]);
    assert_eq!(run.code, Some(1), "{}", run.stdout);
    assert!(
        run.stderr.contains("is not the reviewed one"),
        "{}",
        run.stderr
    );
    assert_eq!(origin_main(k), before);
    assert!(pass_runs(k).is_empty(), "no agent ran");
    // With the others it is left out, said, and they land.
    let run = k
        .kitchn(&["land", "--ready", "--onto", "main"])
        .ok("kitchn land --ready");
    assert!(
        run.stderr.contains(&format!(
            "left out: {rug}: its branch changed after the review"
        )),
        "{}",
        run.stderr
    );
    assert_eq!(t.files_on_main(), "README.md lamp.txt sofa.txt");
}

/// The pane a task's record names.
fn block_of(k: &Kitchen, id: &str) -> String {
    k.task(id)["block"].as_str().unwrap_or_default().to_owned()
}

/// Commits `file` in the cook's worktree and has the sous-chef review the
/// new head: the next landing has something to push.
fn next_head(k: &Kitchen, wt: &std::path::Path, id: &str, file: &str) -> String {
    std::fs::write(wt.join(file), file).unwrap_or_else(|e| unreachable!("{e}"));
    k.git(wt, &["add", file]);
    k.git(
        wt,
        &[
            "commit",
            "-q",
            "-m",
            &format!("feat: add {file}\n\nThe shop needs it."),
        ],
    );
    let head = k.git(wt, &["rev-parse", "HEAD"]);
    review(k, id, &head);
    head
}

/// Stops a job's process group whatever the test did.
struct Reaper(Option<i64>);

impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

#[test]
fn a_landing_marks_the_cook_done_and_closes_its_tabs() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade("Verdict: pass"));
    let (id, head) = cooked(&k);
    let insp = format!("{id}-inspect-1");
    k.kitchn_as(&id, &["inspect", &id]).ok("kitchn inspect");
    wait_for("the inspection's result", || {
        k.kr_home()
            .join("tasks")
            .join(&insp)
            .join("exit.code")
            .exists()
            .then_some(())
    });
    let (cook_tab, insp_pane) = (block_of(&k, &id), block_of(&k, &insp));
    assert!(k.pane(&cook_tab).is_some() && k.pane(&insp_pane).is_some());
    review(&k, &id, &head);

    let landed = k.kitchn(&["land", &id]).ok("kitchn land");
    for line in [
        format!("{id}: tab closed after landing"),
        format!("{insp}: tab closed after landing"),
    ] {
        assert!(landed.stdout.contains(&line), "{}", landed.stdout);
    }
    let cook = k.task(&id);
    assert_eq!(
        cook["done"]["why"],
        format!("landed {} on main", head.get(..12).unwrap_or_default())
    );
    assert!(cook["closed_at"].is_string() && k.task(&insp)["closed_at"].is_string());
    assert!(k.pane(&cook_tab).is_none(), "the cook's tab closed");
    assert!(k.pane(&insp_pane).is_none(), "its inspection's pane closed");
    let wt = cook["worktree"].as_str().unwrap_or_default();
    assert!(
        std::path::Path::new(wt).is_dir(),
        "the worktree stays for dishwash"
    );
}

#[test]
fn a_landing_keeps_a_tab_that_would_lose_something_and_lands_anyway() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade("Verdict: pass"));
    let (id, head) = cooked(&k);
    let wt = std::path::PathBuf::from(k.task(&id)["worktree"].as_str().unwrap_or_default());
    let tab = block_of(&k, &id);
    let land = |head: &str| {
        let run = k.kitchn(&["land", &id]);
        assert_eq!(
            run.code,
            Some(0),
            "closing never fails a landing: {}",
            run.stderr
        );
        assert_eq!(origin_main(&k), head, "it landed");
        assert!(k.pane(&tab).is_some(), "the cook's tab stays");
        assert!(k.task(&id)["closed_at"].is_null());
        run.stdout
    };

    // Rex refuses to close: said, and the landing stands.
    k.refuse("block close");
    review(&k, &id, &head);
    let out = land(&head);
    assert!(
        out.contains(&format!("{id}: tab not closed after landing")),
        "{out}"
    );
    assert!(k.task(&id)["done"].is_object(), "marked done all the same");
    k.refuse("nothing");

    // Uncommitted changes in its worktree.
    let head = next_head(&k, &wt, &id, "shelf.txt");
    std::fs::write(wt.join("README.md"), "# shop, half edited\n")
        .unwrap_or_else(|e| unreachable!("{e}"));
    let out = land(&head);
    assert!(
        out.contains(&format!(
            "{id}: tab kept after landing: its worktree has uncommitted changes"
        )),
        "{out}"
    );
    k.git(&wt, &["checkout", "--", "README.md"]);

    // A job of its own that runs.
    let log = k.root().join("job.log").display().to_string();
    k.kitchn_as(
        &id,
        &[
            "job", "start", "--name", "stock", "--log", &log, "--", "sleep", "120",
        ],
    )
    .ok("kitchn job start");
    let _reaper = Reaper(
        std::fs::read_to_string(k.kr_home().join("jobs/1.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|j| j["pgid"].as_i64()),
    );
    let head = next_head(&k, &wt, &id, "till.txt");
    let out = land(&head);
    assert!(
        out.contains(&format!(
            "{id}: tab kept after landing: its job 1 (stock) runs"
        )),
        "{out}"
    );
    k.kitchn(&["job", "stop", "1", "--confirm"])
        .ok("kitchn job stop --confirm");

    // A question of its own still open.
    k.kitchn_as(&id, &["ask", "Price the till too?"])
        .ok("kitchn ask");
    let head = next_head(&k, &wt, &id, "price.txt");
    let out = land(&head);
    assert!(
        out.contains(&format!(
            "{id}: tab kept after landing: it asked you something"
        )),
        "{out}"
    );
}

/// `kitchn land <id>`, `meanwhile` run once it says it waits for `command`
/// to end in a tab. Fails, with what it had said, when it ends without
/// saying so. The harness bounds it all: past its patience it kills the
/// landing's process group, which ends the wait here too.
fn land_while_waiting(k: &Kitchen, id: &str, command: &str, meanwhile: impl FnOnce()) -> Run {
    let path = k.root().join("land-errors");
    let errors = std::fs::File::create(&path).unwrap_or_else(|e| unreachable!("{e}"));
    let said = || std::fs::read_to_string(&path).unwrap_or_default();
    let waits = format!("{id}: waiting for {command} (pid ");
    let mut land = k.cmd();
    land.args(["land", id]);
    std::thread::scope(|s| {
        let landing = s.spawn(move || run_within(&mut land, None, Some(errors.into())));
        while !said().contains(&waits) && !landing.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(said().contains(&waits), "it did not wait: {}", said());
        meanwhile();
        let out = landing
            .join()
            .unwrap_or_else(|_| unreachable!("the landing did not end: {}", said()));
        let mut run = Run::from(&out);
        run.stderr = said();
        run
    })
}

#[test]
fn a_landing_waits_for_an_inspection_s_runner_that_is_ending() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade("Verdict: pass"));
    let (id, head) = cooked(&k);
    let insp = format!("{id}-inspect-1");
    // The inspection's pane alone gets a rex that answers once told to: its
    // runner, which has written its result and its exit code, stays in its
    // last step, telling the sous-chef.
    let fakes = k.fakes().display().to_string();
    k.fake_program(
        "held-rex",
        &format!(
            "while [ -d '{fakes}' ] && [ ! -e '{fakes}/go' ]; do sleep 0.05; done\nexec '{fakes}/rex' \"$@\""
        ),
    );
    k.server_env(&[("REX_BIN", &format!("{fakes}/held-rex"))]);
    k.kitchn_as(&id, &["inspect", &id]).ok("kitchn inspect");
    k.server_env(&[("REX_BIN", &format!("{fakes}/rex"))]);
    wait_for("the inspection's result", || {
        k.kr_home()
            .join("tasks")
            .join(&insp)
            .join("exit.code")
            .exists()
            .then_some(())
    });
    let (cook_tab, insp_pane) = (block_of(&k, &id), block_of(&k, &insp));
    review(&k, &id, &head);

    let landed = land_while_waiting(&k, &id, "kitchn headless", || {
        assert!(k.pane(&cook_tab).is_some() && k.pane(&insp_pane).is_some());
        k.let_go("go");
    })
    .ok("kitchn land");
    for line in [
        format!("{id}: tab closed after landing"),
        format!("{insp}: tab closed after landing"),
    ] {
        assert!(landed.stdout.contains(&line), "{}", landed.stdout);
    }
    assert!(k.pane(&cook_tab).is_none() && k.pane(&insp_pane).is_none());
}

/// Waits until the cook's agent is idle: the fake runs its steps as a script,
/// and is an agent by name only once they are done.
fn idle(k: &Kitchen, id: &str) {
    wait_for("the cook's agent to be idle", || {
        let procs = k.kitchn(&["procs", id]).ok("kitchn procs");
        procs.stdout.contains('◆').then_some(())
    });
}

/// A cook that goes on, once its report is written, with `then`.
fn brigade_then(then: &Value) -> Value {
    let mut rules = brigade("Verdict: pass");
    if let Some(steps) = rules[2]["do"].as_array_mut() {
        steps.push(then.clone());
    }
    rules
}

#[test]
fn a_landing_waits_for_a_hook_that_ends_and_keeps_the_tab_for_one_that_does_not() {
    let k = Kitchen::new();
    k.start();
    // The hook reads its input to the end, which comes when the test closes
    // it: until then it runs, left behind by the agent's shell.
    let input = k.root().join("hook-input");
    let made = Command::new("mkfifo").arg(&input).status();
    assert!(made.is_ok_and(|s| s.success()), "mkfifo");
    let hook = format!(
        "\"$E2E_KITCHN\" hook stop < '{}' > /dev/null 2>&1 &",
        input.display()
    );
    k.agents(&brigade_then(&json!({"login_shell": hook})));
    let (id, head) = cooked(&k);
    let wt = std::path::PathBuf::from(k.task(&id)["worktree"].as_str().unwrap_or_default());
    let tab = block_of(&k, &id);
    // Opens once the hook's shell has opened it to read.
    let writer = std::fs::File::options()
        .write(true)
        .open(&input)
        .unwrap_or_else(|e| unreachable!("{e}"));

    idle(&k, &id);

    // It does not end: the landing stands, and names what kept the tab.
    review(&k, &id, &head);
    let landed = k.kitchn(&["land", &id]).ok("kitchn land");
    assert_eq!(origin_main(&k), head, "it landed");
    assert!(
        landed.stdout.contains(&format!(
            "{id}: tab kept after landing: it still runs kitchn hook stop (pid "
        )),
        "{}",
        landed.stdout
    );
    assert!(k.pane(&tab).is_some() && k.task(&id)["closed_at"].is_null());

    // It ends while the next landing waits: the tab closes, and the hook
    // had recorded its turn.
    let head = next_head(&k, &wt, &id, "shelf.txt");
    let turn = k.kr_home().join("tasks").join(&id).join("turn.json");
    assert!(!turn.exists());
    let landed = land_while_waiting(&k, &id, "kitchn hook stop", || {
        assert!(k.pane(&tab).is_some(), "still open while it waits");
        drop(writer);
    })
    .ok("kitchn land");
    assert_eq!(origin_main(&k), head, "it landed");
    assert!(
        landed
            .stdout
            .contains(&format!("{id}: tab closed after landing")),
        "{}",
        landed.stdout
    );
    assert!(k.pane(&tab).is_none(), "the cook's tab closed");
    assert!(turn.exists(), "the hook was not cut off");
}

#[test]
fn a_landing_keeps_a_tab_with_work_in_it_without_waiting() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade_then(&json!({"child": 300})));
    let (id, head) = cooked(&k);
    let tab = block_of(&k, &id);
    idle(&k, &id);
    review(&k, &id, &head);
    let landed = k.kitchn(&["land", &id]).ok("kitchn land");
    assert_eq!(origin_main(&k), head, "it landed");
    assert!(
        landed.stdout.contains(&format!(
            "{id}: tab kept after landing: it still runs sleep (pid "
        )),
        "{}",
        landed.stdout
    );
    assert!(k.pane(&tab).is_some(), "the cook's tab stays");
}

/// The system's own sandbox, which the kitchen otherwise stands in for.
const SEATBELT: &str = "/usr/bin/sandbox-exec";

/// Whether it can be applied here: not off macOS, nor in a test that runs
/// inside one.
fn can_sandbox() -> bool {
    Command::new(SEATBELT)
        .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn checks_that_read_the_owners_files_do_not_land() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade("Verdict: pass"));
    let (id, head) = cooked(&k);
    let before = origin_main(&k);
    review(&k, &id, &head);
    std::fs::write(k.root().join("home/.netrc"), "synthetic\n")
        .unwrap_or_else(|e| unreachable!("{e}"));
    let land = || {
        let out = k
            .cmd()
            .env("KITCHN_SANDBOX_EXEC", SEATBELT)
            .args(["land", &id])
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        Run::from(&out)
    };

    check_with(&k, "cat \"$HOME/.netrc\"");
    let run = land();
    assert_eq!(run.code, Some(1), "{}", run.stdout);
    assert_eq!(origin_main(&k), before, "nothing was pushed");
    check_with(&k, "test -f basket.txt");
    if !can_sandbox() {
        // Nothing runs unprotected: a check that would pass is refused too.
        let run = land();
        assert_eq!(run.code, Some(1), "{}", run.stdout);
        assert!(
            run.stderr.contains("the sandbox could not be applied"),
            "{}",
            run.stderr
        );
        assert_eq!(origin_main(&k), before);
        return;
    }
    assert!(
        run.stderr.contains(".netrc: Operation not permitted"),
        "{}",
        run.stderr
    );
    land().ok("kitchn land, in the sandbox");
    assert_eq!(origin_main(&k), head);
}

#[test]
fn a_landing_nobody_reads_marks_the_cook_done_and_closes_its_tab() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade("Verdict: pass"));
    let (id, head) = cooked(&k);
    let tab = block_of(&k, &id);
    review(&k, &id, &head);

    assert_eq!(k.kitchn_unread(&["land", &id]), Some(0));
    assert_eq!(origin_main(&k), head);
    let cook = k.task(&id);
    assert_eq!(
        cook["done"]["why"],
        format!("landed {} on main", head.get(..12).unwrap_or_default())
    );
    assert!(k.pane(&tab).is_none(), "the cook's tab closed");
}
