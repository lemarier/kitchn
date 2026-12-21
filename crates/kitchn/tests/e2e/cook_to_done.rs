//! A written task from `kitchn cook` to the trash and back: the cook's
//! commit and report, an inspection, a fix round, done, tidy and dishwash,
//! then the trash trimmed and emptied.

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
            {"result": format!("Verdict: revise\nFindings:\n1. [medium] {FINDING}")}
        ]},
        {"when": TASK, "do": [
            {"commit": "price.txt"},
            {"kitchn": ["ping", "price label committed", "--next", "report"]},
            {"report": "done"},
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
    runs_in_the_ledger(&k, &cook, &inspection);
    done_and_tidy(&k, &cook, &block);
    dishwash_and_restore(&k, &cook);
    trim_then_empty(&k, &cook);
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
    assert_eq!(
        argv.get(..4),
        Some(&["exec", "-s", "read-only", "--json"][..])
    );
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

/// The arguments of the fake agent's run that `pick` finds.
fn argv_of(k: &Kitchen, pick: impl Fn(&Value) -> bool) -> Vec<String> {
    k.agent_runs()
        .into_iter()
        .find(|r| pick(r))
        .and_then(|r| r["argv"].as_array().cloned())
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str().map(str::to_owned))
        .collect()
}

/// Whether `argv` passes `--model model`.
fn passes_model(argv: &[String], model: &str) -> bool {
    argv.windows(2)
        .any(|w| w.first().is_some_and(|a| a == "--model") && w.get(1).is_some_and(|m| m == model))
}

/// With nothing set, each launch passed kitchn's default model, and
/// `kitchn stats models` reads the runs back from the ledger.
fn runs_in_the_ledger(k: &Kitchen, cook: &Cook, inspection: &str) {
    let cook_argv = argv_of(k, |r| r["task"] == cook.id.as_str() && r["rule"] == TASK);
    assert!(passes_model(&cook_argv, "opus"), "{cook_argv:?}");
    let fix_argv = argv_of(k, |r| r["rule"] == "# Fix round 1");
    assert!(passes_model(&fix_argv, "opus"), "{fix_argv:?}");
    let inspector_argv = argv_of(k, |r| r["task"] == inspection);
    assert!(
        passes_model(&inspector_argv, "gpt-6-sol"),
        "{inspector_argv:?}"
    );
    let run = k
        .kitchn(&["stats", "models", "--json"])
        .ok("kitchn stats models --json");
    let report: Value = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|e| unreachable!("stats --json: {e}: {}", run.stdout));
    assert_eq!(report["unreadableLines"], 0);
    let rows = &report["rows"];
    let row = |role: &str| {
        rows.as_array()
            .into_iter()
            .flatten()
            .find(|r| r["role"] == role)
            .cloned()
            .unwrap_or_else(|| unreachable!("no {role} in {rows:#}"))
    };
    let cook_row = row("cook");
    assert_eq!(
        (&cook_row["agent"], &cook_row["model"], &cook_row["runs"]),
        (&json!("claude"), &json!("opus"), &json!(2)),
        "the cook and its fix round: {rows:#}"
    );
    assert_eq!(
        (&cook_row["inspections"], &cook_row["passed"]),
        (&json!(1), &json!(0))
    );
    assert_eq!(cook_row["findings"]["medium"], 1);
    let inspector = row("inspector");
    assert_eq!(
        (&inspector["agent"], &inspector["model"], &inspector["runs"]),
        (&json!("codex"), &json!("gpt-6-sol"), &json!(1))
    );
    assert_eq!(
        inspector["usage"],
        json!({"inputTokens": 1000, "outputTokens": 90, "cacheReadTokens": 200, "cacheWriteTokens": 0}),
        "what the fake Codex reported with --json"
    );
    let plain = k.kitchn(&["stats", "models"]).ok("kitchn stats models");
    assert!(
        plain
            .stdout
            .lines()
            .any(|l| l.starts_with("inspector") && l.contains("1.2k in · 90 out")),
        "{}",
        plain.stdout
    );
    assert!(
        plain
            .stdout
            .lines()
            .any(|l| l.starts_with("cook") && l.trim_end().ends_with('—')),
        "an interactive cook reports no tokens: {}",
        plain.stdout
    );
}

/// The cook runs `id` has in the house's run ledger.
fn cook_runs(k: &Kitchen, id: &str) -> usize {
    fs::read_to_string(k.kr_home().join("runs.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| {
            e["event"] == "started"
                && e["role"] == "cook"
                && e["run"]
                    .as_str()
                    .is_some_and(|r| r.split_once('#').is_some_and(|(t, _)| t == id))
        })
        .count()
}

#[test]
fn a_reopened_cook_is_a_run_of_its_own_on_the_cook_model() {
    let k = Kitchen::new();
    k.start();
    k.agents(&brigade());
    let (id, block, _) = k.cook(TASK);
    wait_state(&k, &id, "done");
    assert_eq!(cook_runs(&k, &id), 1);
    // Still open: reopen brings it forward, and starts nothing.
    k.kitchn(&["reopen", &id]).ok("kitchn reopen (open)");
    assert_eq!(cook_runs(&k, &id), 1, "focusing a pane is no run");
    k.kitchn(&["done", &id, "closing", "it"]).ok("kitchn done");
    k.kitchn(&["tidy", "--confirm"]).ok("kitchn tidy --confirm");
    assert!(k.pane(&block).is_none(), "tidy left the pane");
    let reopened = k.kitchn(&["reopen", &id]).ok("kitchn reopen");
    assert!(
        reopened.stdout.starts_with(&format!("{id}\t")),
        "{}",
        reopened.stdout
    );
    assert_eq!(cook_runs(&k, &id), 2, "the reopened agent is a run");
    let resumed = wait_for("the reopened agent", || {
        k.agent_runs()
            .into_iter()
            .filter(|r| r["task"] == id.as_str())
            .nth(1)
    });
    let argv: Vec<String> = resumed["argv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str().map(str::to_owned))
        .collect();
    assert!(passes_model(&argv, "opus"), "{argv:?}");
}

/// Done by hand, then tidy closes its pane at once.
fn done_and_tidy(k: &Kitchen, cook: &Cook, block: &str) {
    let id = &cook.id;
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

#[test]
fn a_headless_agent_that_cannot_start_still_ends_its_run() {
    let k = Kitchen::new();
    let dir = k.kr_home().join("tasks").join("acme-pr9-abc1234");
    fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    let missing = k.root().join("no-such-agent");
    let run = k.kitchn(&[
        "headless",
        "--run",
        "acme-pr9-abc1234#42",
        "claude",
        &k.root().to_string_lossy(),
        &dir.join("review.md").to_string_lossy(),
        "brief",
        &dir.join("exit.code").to_string_lossy(),
        &missing.to_string_lossy(),
        "expedite #9",
        "--model",
        "sonnet",
    ]);
    assert_ne!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        fs::read_to_string(dir.join("exit.code")).unwrap_or_default(),
        "1\n"
    );
    let ended: Vec<Value> = fs::read_to_string(k.kr_home().join("runs.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert_eq!(ended.len(), 1, "{ended:#?}");
    let end = ended.first().cloned().unwrap_or_default();
    assert_eq!(
        (&end["event"], &end["run"], &end["exit"], &end["model"]),
        (
            &json!("ended"),
            &json!("acme-pr9-abc1234#42"),
            &json!(1),
            &json!("sonnet")
        ),
        "the failure is in the ledger under its run"
    );
}

/// The restored worktree goes back to the trash; `--trim` previews, then
/// deletes its build output only; then [`empty_and_recover`].
fn trim_then_empty(k: &Kitchen, cook: &Cook) {
    let (id, wt) = (&cook.id, &cook.wt);
    let head = k.git(wt, &["rev-parse", "HEAD"]);
    // Build output the way cargo leaves it, under an ignored target/.
    k.git(wt, &["config", "core.excludesFile", "/dev/null"]);
    fs::create_dir_all(wt.join("target/debug")).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(wt.join("target/debug/shop"), "built\n").unwrap_or_else(|e| unreachable!("{e}"));
    let exclude = PathBuf::from(k.git(
        wt,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ],
    ));
    let mut ignore = fs::read_to_string(&exclude).unwrap_or_default();
    ignore.push_str("/target/\n");
    fs::write(&exclude, ignore).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(wt.join("Cargo.toml"), "[package]\nname = \"shop\"\n")
        .unwrap_or_else(|e| unreachable!("{e}"));
    k.git(wt, &["add", "Cargo.toml"]);
    k.git(wt, &["commit", "-qm", "cargo manifest"]);
    let head_now = k.git(wt, &["rev-parse", "HEAD"]);
    assert_ne!(head_now, head);
    k.git(wt, &["push", "-q", "origin", &cook.branch]);
    let trash = wash_again(k, id);
    assert!(trash.join("target/debug/shop").is_file(), "{}", k.task(id));

    // cargo as kitchn finds it on PATH: it logs where it ran and cleans.
    let log = k.root().join("cargo.log");
    let cargo = k.fakes().join("cargo");
    fs::write(
        &cargo,
        format!(
            "#!/bin/sh\ncase \"$1\" in\nmetadata) printf '{{\"target_directory\":\"%s/target\"}}' \"$PWD\" ;;\nclean) echo \"$PWD $*\" >> '{}'; rm -rf \"$3\" ;;\nesac\n",
            log.display()
        ),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    fs::set_permissions(&cargo, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let preview = k
        .kitchn(&["dishwash", "--trim"])
        .ok("kitchn dishwash --trim");
    assert!(
        preview.stdout.contains("preview: nothing was deleted"),
        "{}",
        preview.stdout
    );
    assert!(
        preview.stdout.contains("cargo clean in ."),
        "{}",
        preview.stdout
    );
    assert!(
        trash.join("target").is_dir(),
        "a preview deleted build output"
    );
    let confirm = confirmation(&preview.stdout);
    let trimmed = k
        .kitchn(&["dishwash", "--trim", &confirm])
        .ok("kitchn dishwash --trim --confirm=<token>");
    assert!(!trash.join("target").exists(), "{}", trimmed.stdout);
    assert_eq!(
        fs::read_to_string(&log).unwrap_or_default(),
        format!("{t} clean --target-dir {t}/target\n", t = trash.display())
    );
    assert!(trash.join("price.txt").is_file(), "trim deleted source");
    // The trimmed checkout comes back whole but for its build output.
    k.kitchn(&["dishwash", "--restore", id])
        .ok("kitchn dishwash --restore after --trim");
    assert_eq!(k.git(wt, &["rev-parse", "HEAD"]), head_now);
    assert_eq!(k.git(wt, &["status", "--porcelain"]), "");
    assert!(!wt.join("target").exists());
    let trash = wash_again(k, id);
    empty_and_recover(k, cook, &trash, &head_now);
}

/// Lifts the protection a restore set, washes the task to the trash
/// again, and gives its new trash path.
fn wash_again(k: &Kitchen, id: &str) -> PathBuf {
    let tasks = fs::read_dir(k.kr_home().join("tasks"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|d| d.file_name().to_string_lossy().into_owned())
        .filter(|t| k.task(t)["protected_at"].is_string())
        .collect::<Vec<_>>();
    let mut off = vec!["protect", "--off"];
    off.extend(tasks.iter().map(String::as_str));
    k.kitchn(&off).ok("kitchn protect --off");
    k.kitchn(&["dishwash", "--confirm"])
        .ok("kitchn dishwash --confirm");
    PathBuf::from(k.task(id)["trash_path"].as_str().unwrap_or_default())
}

/// The `--confirm=<token>` a preview's next line names.
fn confirmation(preview: &str) -> String {
    let token = preview
        .split_whitespace()
        .find_map(|w| w.strip_prefix("--confirm="))
        .unwrap_or_else(|| unreachable!("no confirmation in: {preview}"));
    format!("--confirm={token}")
}

/// `--empty` previews, then git removes the trashed checkout; `--restore`
/// then checks the work out again from its branch at the old path.
fn empty_and_recover(k: &Kitchen, cook: &Cook, trash: &std::path::Path, head: &str) {
    let id = cook.id.as_str();
    let status = k.kitchn(&["status"]).ok("kitchn status");
    assert!(
        status.stdout.contains("trash: 1 entry"),
        "{}",
        status.stdout
    );
    let name = trash
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let preview = k
        .kitchn(&["dishwash", "--empty"])
        .ok("kitchn dishwash --empty");
    assert!(preview.stdout.contains(&name), "{}", preview.stdout);
    assert!(preview.stdout.contains("pushed"), "{}", preview.stdout);
    let confirm = confirmation(&preview.stdout);
    assert!(trash.is_dir(), "a preview deleted the entry");
    // A token from no preview deletes nothing.
    let refused = k.kitchn(&["dishwash", "--empty", "--confirm=000000000000"]);
    assert_ne!(refused.code, Some(0), "{}", refused.stdout);
    assert!(trash.is_dir(), "a wrong token deleted the entry");
    let emptied = k
        .kitchn(&["dishwash", "--empty", &confirm])
        .ok("kitchn dishwash --empty --confirm=<token>");
    assert!(emptied.stdout.contains("emptied 1"), "{}", emptied.stdout);
    assert!(!trash.exists(), "{}", emptied.stdout);
    assert!(k.task(id)["trash_emptied_at"].is_string(), "{}", k.task(id));
    let pin = format!("refs/kitchn/kept/{name}");
    assert_eq!(k.git(&k.repo, &["rev-parse", &pin]), head);

    k.kitchn(&["dishwash", "--restore", id])
        .ok("kitchn dishwash --restore after --empty");
    assert_eq!(k.git(&cook.wt, &["rev-parse", "HEAD"]), head);
    assert_eq!(k.git(&cook.wt, &["branch", "--show-current"]), cook.branch);
    assert!(k.task(id)["released_at"].is_null(), "{}", k.task(id));
}
