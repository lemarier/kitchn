//! A failed run never sits silently: an inspection whose model Codex does
//! not serve is retried once without `--model`; a cook whose agent is not
//! logged in is retried once with the other agent; any other failure is
//! one question to the owner, whose answer "recover" runs it again.

use std::fs;

use serde_json::{Value, json};

use crate::harness::{Kitchen, wait_for};

/// The cook's task.
const TASK: &str = "Add a price label to the shop page";

/// What Codex prints for a model its account cannot use.
const MODEL_ERROR: &str = "ERROR: unexpected status 400 Bad Request: {\"detail\":\"The 'gpt-bad' model is not supported when using Codex with a ChatGPT account.\",\"code\":\"model_not_found\"}";

/// A cook that commits and reports.
fn cooking() -> Value {
    json!({"when": TASK, "do": [
        {"commit": "price.txt"}, {"report": "done"}, {"status": "idle"}
    ]})
}

/// Every task's row in `kitchn status --json`, the watcher's way when
/// `record`: each failure followed.
fn rows(k: &Kitchen, record: bool) -> Vec<Value> {
    let mut args = vec!["status", "--json"];
    if record {
        args.push("--record");
    }
    let run = k.kitchn(&args).ok("kitchn status --json");
    serde_json::from_str::<Value>(&run.stdout)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

/// Looks as the watcher does until task `id` reads `state`.
fn watch_until(k: &Kitchen, id: &str, state: &str) -> Value {
    wait_for(&format!("{id} to be {state}"), || {
        rows(k, true)
            .into_iter()
            .find(|r| r["id"] == id && r["state"] == state)
    })
}

/// The command lines the fake agents ran for task `id`.
fn argvs(k: &Kitchen, id: &str) -> Vec<Vec<String>> {
    k.agent_runs()
        .into_iter()
        .filter(|r| r["task"] == id)
        .map(|r| {
            r["argv"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str().map(str::to_owned))
                .collect()
        })
        .collect()
}

/// What waits in the sous-chef's outbox or reached its pane.
fn told_sous(k: &Kitchen) -> String {
    let sous = k.kr_home().join("sous/shop");
    let mut text = fs::read_dir(sous.join("outbox"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| fs::read_to_string(e.path()).unwrap_or_default())
        .collect::<String>();
    if let Some(block) = k.sous()["block"].as_str()
        && let Some(pane) = k.pane(block)
    {
        text.push_str(&pane.input());
    }
    text
}

/// The cook, started and finished with its report.
fn cooked(k: &Kitchen) -> String {
    let (id, _, _) = k.cook(TASK);
    // Its agent starts in its pane after kitchn returns: each wait has
    // its own bound, so a loaded machine's slow start is not counted
    // against the run.
    k.brief_of(&id);
    watch_until(k, &id, "done");
    id
}

#[test]
fn a_model_the_inspector_cannot_use_is_retried_once_without_it() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Inspector brief", "args": "--model", "do": [
            {"print": MODEL_ERROR}, {"exit": 1}
        ]},
        {"when": "# Inspector brief", "do": [{"result": "Verdict: sound\nNo findings."}]},
        cooking()
    ]));
    let cook = cooked(&k);
    k.kitchn(&["inspect", "--agent", "codex", "--model", "gpt-bad", &cook])
        .ok("kitchn inspect");
    let first = format!("{cook}-inspect-1");
    let second = format!("{cook}-inspect-2");

    // The watcher finds it failed: the cause is read and kept, and the
    // one retry starts on its own.
    let failed = watch_until(&k, &first, "failed");
    assert_eq!(failed["incident"]["cause"]["kind"], "model", "{failed}");
    let line = failed["incident"]["cause"]["line"]
        .as_str()
        .unwrap_or_default();
    assert!(line.contains("model_not_found"), "{line}");
    let done = watch_until(&k, &second, "done");
    assert_eq!(done["retry_of"], first.as_str());
    k.settle();

    // Codex ran it again, without --model, and Claude never took over.
    let ran = |id: &str| argvs(&k, id);
    assert!(
        ran(&first)
            .iter()
            .any(|a| a.contains(&"gpt-bad".to_owned()))
    );
    let retry = ran(&second);
    assert_eq!(retry.len(), 1, "{retry:?}");
    assert!(!retry[0].contains(&"--model".to_owned()), "{retry:?}");
    let headless: Vec<Value> = k
        .agent_runs()
        .into_iter()
        .filter(|r| r["mode"] == "headless")
        .map(|r| r["agent"].clone())
        .collect();
    assert_eq!(headless, [json!("codex"), json!("codex")]);

    // The failed round is settled by the one that replaced it; nobody was
    // asked, and the sous-chef heard it in one line.
    let rows = rows(&k, true);
    let first_row = rows.iter().find(|r| r["id"] == first.as_str());
    assert_eq!(
        first_row.map(|r| r["superseded_by"].clone()),
        Some(json!(second))
    );
    assert_eq!(k.questions("shop-sous"), [] as [Value; 0]);
    let told = told_sous(&k);
    assert!(
        told.contains(&format!("{first} failed on start (model not found:"))
            && told.contains("retrying it once with codex's default model (no --model)"),
        "{told}"
    );
    // The run ledger keeps the failure on the failed round's run, and the
    // retry as a run of its own, launched without a model.
    let ledger: Vec<Value> = fs::read_to_string(k.kr_home().join("runs.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let of = |event: &str, id: &str| {
        ledger
            .iter()
            .filter(|e| {
                e["event"] == event
                    && e["run"]
                        .as_str()
                        .is_some_and(|r| r.starts_with(&format!("{id}#")))
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    let failed = of("failed", &first);
    assert_eq!(failed.len(), 1, "{ledger:?}");
    assert_eq!(failed[0]["kind"], "model");
    let started = of("started", &second);
    assert_eq!(started.len(), 1, "{ledger:?}");
    assert!(started[0]["model"].is_null(), "{}", started[0]);
    // The retry never repeats: more looks start nothing.
    let runs = k.agent_runs().len();
    rows_twice(&k);
    assert_eq!(k.agent_runs().len(), runs);
}

/// Two more looks, as the watcher's sweeps.
fn rows_twice(k: &Kitchen) {
    rows(k, true);
    rows(k, true);
    k.settle();
}

#[test]
fn a_cook_not_logged_in_is_retried_once_with_the_other_agent() {
    let k = Kitchen::new();
    k.start();
    // Claude (started with its settings) is not logged in; Codex cooks.
    k.agents(&json!([
        {"when": TASK, "args": "--settings", "do": [
            {"print": "Invalid API key · Please run /login"}, {"exit": 1}
        ]},
        cooking()
    ]));
    // The project has its own GitHub account: every pane of its cooks uses it.
    fs::write(
        k.kr_home().join("config.json"),
        json!({"projects": {"shop": {"ghUser": "shop-bot"}}}).to_string(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    k.sign_in("shop-bot");
    let (id, block, _) = k.cook(TASK);
    let failed = watch_until(&k, &id, "failed");
    assert_eq!(failed["incident"]["cause"]["kind"], "auth", "{failed}");
    let done = watch_until(&k, &id, "done");
    k.settle();
    assert_eq!(done["agent"], "codex");
    assert_ne!(done["block"], block.as_str(), "started in a new pane");
    let account = |b: &str| {
        k.pane(b)
            .map(|p| crate::harness::read_json(&p.dir.join("command.json")))
            .and_then(|c| c["env"]["GH_CONFIG_DIR"].as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    let retried = account(done["block"].as_str().unwrap_or_default());
    assert!(retried.ends_with("accounts/github/shop-bot"), "{retried:?}");
    // The failed pane, its agent ended, was closed.
    assert!(k.pane(&block).is_none());
    let agents: Vec<String> = k
        .agent_runs()
        .into_iter()
        .filter(|r| r["task"] == id.as_str())
        .filter_map(|r| r["agent"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(agents, ["claude", "codex"]);
    assert_eq!(k.questions("shop-sous"), [] as [Value; 0]);
    assert!(told_sous(&k).contains("retrying it once with codex instead"));
}

#[test]
fn a_model_refused_twice_runs_two_agents_and_asks_once() {
    let k = Kitchen::new();
    k.start();
    // Codex serves neither the model asked for nor its own default.
    k.agents(&json!([
        {"when": "# Inspector brief", "do": [{"print": MODEL_ERROR}, {"exit": 1}]},
        cooking()
    ]));
    let cook = cooked(&k);
    k.kitchn(&["inspect", "--agent", "codex", "--model", "gpt-bad", &cook])
        .ok("kitchn inspect");
    let second = format!("{cook}-inspect-2");
    watch_until(&k, &second, "failed");
    wait_for("the owner's question", || {
        let qs = k.questions("shop-sous");
        (!qs.is_empty()).then_some(qs)
    });
    rows_twice(&k);
    // The first round and its one retry, both Codex: Claude never ran
    // after them, and no third round started.
    let headless: Vec<Value> = k
        .agent_runs()
        .into_iter()
        .filter(|r| r["mode"] == "headless")
        .map(|r| r["agent"].clone())
        .collect();
    assert_eq!(headless, [json!("codex"), json!("codex")]);
    assert!(k.task(&format!("{cook}-inspect-3")).is_null());
    let qs = k.questions("shop-sous");
    assert_eq!(qs.len(), 1, "{qs:?}");
    assert_eq!(qs[0]["about"], second.as_str());
    assert_eq!(qs[0]["incident"]["task"], second.as_str());
}

#[test]
fn a_retry_whose_pane_rex_cannot_confirm_keeps_its_claim() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": TASK, "args": "--settings", "do": [
            {"print": "Invalid API key · Please run /login"}, {"exit": 1}
        ]},
        cooking()
    ]));
    let (id, block, _) = k.cook(TASK);
    k.settle();
    let opens = |k: &Kitchen| {
        k.rex_calls()
            .into_iter()
            .filter(|c| c.get(..2) == Some(&["window".to_owned(), "new".to_owned()][..]))
            .count()
    };
    let before = opens(&k);
    // From now on Rex runs a new tab's open but its answer is lost.
    k.unanswer("window new");
    let failed = watch_until(&k, &id, "failed");
    assert_eq!(failed["incident"]["cause"]["kind"], "auth", "{failed}");
    // The retry tried to open its pane once and could not tell: the task
    // waits as starting, with nobody asked and no second pane.
    wait_for("the retry to record its open", || {
        rows(&k, true)
            .into_iter()
            .find(|r| r["id"] == id.as_str() && !r["incident"]["retried"]["launched"].is_null())
    });
    rows_twice(&k);
    let starting = watch_until(&k, &id, "starting");
    assert!(starting["block"].is_null(), "{starting}");
    assert!(
        starting["incident"]["retried"]["launched"]
            .as_str()
            .is_some_and(|l| l.ends_with("(unconfirmed)")),
        "{starting}"
    );
    assert_eq!(k.questions("shop-sous"), [] as [Value; 0]);
    assert!(k.pane(&block).is_none(), "its ended pane was closed");
    assert_eq!(opens(&k) - before, 1, "one open, for the retry");
    // The owner cannot start a second one over it either.
    let refused = k.kitchn(&["recover", &id]);
    assert_ne!(refused.code, Some(0));
    assert!(
        refused.stderr.contains("not confirmed"),
        "{}",
        refused.stderr
    );
}

#[test]
fn any_other_failure_is_one_question_and_recover_runs_it_again() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Inspector brief", "do": [
            {"print": "thread 'main' panicked at src/review.rs:12"}, {"exit": 101}
        ]},
        cooking()
    ]));
    let cook = cooked(&k);
    k.kitchn(&["inspect", "--agent", "codex", &cook])
        .ok("kitchn inspect");
    let first = format!("{cook}-inspect-1");
    watch_until(&k, &first, "failed");
    let asked = wait_for("the owner's question", || {
        let qs = k.questions("shop-sous");
        (!qs.is_empty()).then_some(qs)
    });
    rows_twice(&k);
    let qs = k.questions("shop-sous");
    assert_eq!(qs.len(), 1, "one question per incident: {qs:?}");
    let q = &asked[0];
    assert_eq!(q["about"], first.as_str());
    assert_eq!(q["action"], "restart");
    assert_eq!(q["options"], json!(["recover", "park", "close"]));
    let text = q["text"].as_str().unwrap_or_default();
    assert!(
        text.starts_with(&format!(
            "{first} is stuck: unknown: thread 'main' panicked at src/review.rs:12."
        )),
        "{text}"
    );
    // Shown on the plain status, with why.
    let status = k.kitchn(&["status"]).ok("kitchn status").stdout;
    assert!(
        status.contains(&format!("{first}: unknown: thread 'main' panicked")),
        "{status}"
    );

    // The owner answers recover: the inspection runs again, and passes.
    k.agents(&json!([
        {"when": "# Inspector brief", "do": [{"result": "Verdict: sound\nNo findings."}]},
        cooking()
    ]));
    let n = q["n"].as_u64().unwrap_or_default().to_string();
    k.kitchn(&["answer", "--by", "owner", "--q", &n, "shop-sous", "recover"])
        .ok("kitchn answer recover");
    let second = format!("{cook}-inspect-2");
    watch_until(&k, &second, "done");
    k.settle();
    let qs = k.questions("shop-sous");
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0]["answer"], "recover");
    assert_eq!(qs[0]["answered_by"], "owner");
    assert!(qs[0]["delivering"].is_null());
    let rows = rows(&k, true);
    let settled = rows.iter().find(|r| r["id"] == first.as_str());
    assert_eq!(
        settled.map(|r| r["superseded_by"].clone()),
        Some(json!(second))
    );
    assert_eq!(
        settled.map(|r| r["incident"]["closed"]["by"].clone()),
        Some(json!("recovered"))
    );
}

#[test]
fn a_recover_nobody_reads_is_finished_and_the_sous_chef_told() {
    let k = Kitchen::new();
    k.start();
    k.sous_ready("shop");
    k.agents(&json!([
        {"when": "# Inspector brief", "do": [
            {"print": "thread 'main' panicked at src/review.rs:12"}, {"exit": 101}
        ]},
        cooking()
    ]));
    let cook = cooked(&k);
    k.kitchn(&["inspect", "--agent", "codex", &cook])
        .ok("kitchn inspect");
    watch_until(&k, &format!("{cook}-inspect-1"), "failed");
    let n = wait_for("the owner's question", || {
        k.questions("shop-sous").first()?["n"].as_u64()
    })
    .to_string();
    k.agents(&json!([
        {"when": "# Inspector brief", "do": [{"result": "Verdict: sound\nNo findings."}]},
        cooking()
    ]));

    // The board that sent it quit: the start prints, then the answer is
    // marked delivered and the sous-chef told.
    let answer = ["answer", "--by", "owner", "--q", &n, "shop-sous", "recover"];
    assert_eq!(k.kitchn_unread(&answer), Some(0));
    watch_until(&k, &format!("{cook}-inspect-2"), "done");
    let q = k
        .questions("shop-sous")
        .first()
        .cloned()
        .unwrap_or_default();
    assert_eq!(q["answer"], "recover", "{q}");
    assert!(q["delivering"].is_null(), "{q}");
    wait_for("the sous-chef told of the recover", || {
        told_sous(&k)
            .contains(&format!("(Q{n}): recover | kitchn acted on it"))
            .then_some(())
    });
}

#[test]
fn a_parked_task_leaves_the_stuck_ones_and_comes_back() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": TASK, "do": [{"print": "segmentation fault"}, {"exit": 139}]}
    ]));
    let (id, _, wt) = k.cook(TASK);
    watch_until(&k, &id, "failed");
    let stuck = |k: &Kitchen| {
        let out = k.kitchn(&["status"]).ok("kitchn status").stdout;
        out.lines()
            .skip_while(|l| !l.starts_with("STUCK"))
            .take_while(|l| l.starts_with("STUCK") || l.starts_with("  "))
            .any(|l| l.contains(&id))
    };
    assert!(stuck(&k));
    k.kitchn(&["park", &id, "the issue is on hold"])
        .ok("kitchn park");
    assert!(!stuck(&k));
    let status = k.kitchn(&["status"]).ok("kitchn status").stdout;
    assert!(status.contains("1 parked"), "{status}");
    // Kept: its worktree, and its question withdrawn.
    assert!(wt.is_dir());
    let qs = k.questions("shop-sous");
    assert!(qs.iter().all(|q| !q["answered_at"].is_null()), "{qs:?}");
    rows_twice(&k);
    assert_eq!(
        k.questions("shop-sous").len(),
        qs.len(),
        "parked: not asked again"
    );
    k.kitchn(&["unpark", &id]).ok("kitchn unpark");
    assert!(stuck(&k));
}

/// When the aged inspection below started, ended (its exit file), and
/// was first seen failed by the watcher of the time.
const STARTED_LONG_AGO: &str = "2026-12-16T20:46:57Z";
const ENDED_LONG_AGO: &str = "2026-12-16T20:47:57Z";
const FAILED_LONG_AGO: &str = "2026-12-18T17:12:11Z";

/// Makes failed task `id` look as one from before kitchn followed
/// failures: started days ago and ended within a minute (a start failure),
/// with no incident and no run in the ledger; first seen failed long ago
/// when `seen_before`, else never looked at by a watcher.
fn age(k: &Kitchen, id: &str, seen_before: bool) {
    let dir = k.kr_home().join("tasks").join(id);
    let meta_path = dir.join("meta.json");
    let mut meta = crate::harness::read_json(&meta_path);
    if let Some(m) = meta.as_object_mut() {
        m.insert("created_at".into(), json!(STARTED_LONG_AGO));
        m.remove("incident");
    }
    fs::write(&meta_path, meta.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    // A minute after it started.
    let ended = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_797_454_077);
    fs::File::options()
        .write(true)
        .open(dir.join("exit.code"))
        .and_then(|f| f.set_modified(ended))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let observed = dir.join("observed.json");
    if seen_before {
        fs::write(
            &observed,
            json!({"state": "failed", "cause": "exit code 1, no result", "at": FAILED_LONG_AGO})
                .to_string(),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
    } else if observed.exists() {
        fs::remove_file(&observed).unwrap_or_else(|e| unreachable!("{e}"));
    }
    let ledger = k.kr_home().join("runs.jsonl");
    let kept: String = fs::read_to_string(&ledger)
        .unwrap_or_default()
        .split_inclusive('\n')
        .filter(|l| !l.contains(&format!("\"{id}#")))
        .collect();
    fs::write(&ledger, kept).unwrap_or_else(|e| unreachable!("{e}"));
}

#[test]
fn a_failure_from_before_incidents_is_one_question_after_a_sweep() {
    old_failure_is_one_question(true);
}

#[test]
fn a_failure_no_watcher_recorded_is_aged_by_its_own_record() {
    old_failure_is_one_question(false);
}

/// An inspection that failed on start days ago, recorded by a watcher
/// then or not (`seen_before`): the sweeps ask the owner once and never
/// retry it.
fn old_failure_is_one_question(seen_before: bool) {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([
        {"when": "# Inspector brief", "do": [{"print": MODEL_ERROR}, {"exit": 1}]},
        cooking()
    ]));
    let cook = cooked(&k);
    k.kitchn(&["inspect", "--agent", "codex", "--model", "gpt-bad", &cook])
        .ok("kitchn inspect");
    let first = format!("{cook}-inspect-1");
    // It failed while nobody recorded looks, as before incidents shipped.
    wait_for(&format!("{first} to fail"), || {
        rows(&k, false)
            .into_iter()
            .find(|r| r["id"] == first.as_str() && r["state"] == "failed")
    });
    k.settle();
    age(&k, &first, seen_before);
    let runs = k.agent_runs().len();

    // The watcher's sweeps: one question, and no retry days late.
    let row = watch_until(&k, &first, "failed");
    rows_twice(&k);
    let qs = k.questions("shop-sous");
    assert_eq!(qs.len(), 1, "{qs:?}");
    assert_eq!(qs[0]["about"], first.as_str());
    assert_eq!(qs[0]["options"], json!(["recover", "park", "close"]));
    assert_eq!(
        qs[0]["incident"]["run"],
        format!("{first}@{ENDED_LONG_AGO}").as_str()
    );
    let text = qs[0]["text"].as_str().unwrap_or_default();
    assert!(
        text.starts_with(&format!("{first} is stuck: model not found:")),
        "{text}"
    );
    assert_eq!(row["incident"]["cause"]["kind"], "model", "{row}");
    assert!(row["incident"]["retried"].is_null(), "{row}");
    assert_eq!(k.agent_runs().len(), runs);
    assert!(k.task(&format!("{cook}-inspect-2")).is_null());
}
