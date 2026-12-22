//! How many `gh` calls kitchn's timers make a tick, traced through the
//! fake `gh`: the watcher's five-minute commands run three times over a
//! house with one cook on a pull request whose checks run, two on pull
//! requests whose checks passed (one of them with a commit not pushed), one
//! pushed branch whose pull request nobody attached and one reviewed pull request.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::harness::Kitchen;
use crate::review_desk::{commit, pr, publish, serve, settled, workbench};

/// How many of the watcher's five-minute ticks are traced.
const TICKS: usize = 3;

/// `at` (ISO UTC) five minutes earlier, through `date`-free arithmetic: the
/// tests only need an older time, and minutes roll over the hour here.
fn earlier(at: &str) -> String {
    let field = |r: std::ops::Range<usize>| -> u32 {
        at.get(r)
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| unreachable!("a time: {at}"))
    };
    let minutes = field(11..13) * 60 + field(14..16);
    let date = at.get(..10).unwrap_or_default();
    let rest = at.get(16..).unwrap_or_default();
    match minutes.checked_sub(5) {
        Some(m) => format!("{date}T{:02}:{:02}{rest}", m / 60, m % 60),
        // Past midnight: the day before, whichever it was, is old enough.
        None => format!("2026-01-01T{:02}:{:02}{rest}", 23, 55 + minutes),
    }
}

/// Moves what kitchn noted about its last reads five minutes back: the
/// next tick comes when the watcher's timer would bring it.
fn five_minutes_pass(kr: &Path) {
    for task in fs::read_dir(kr.join("tasks")).unwrap_or_else(|e| unreachable!("{e}")) {
        let path = task
            .unwrap_or_else(|e| unreachable!("{e}"))
            .path()
            .join("meta.json");
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut meta: Value = serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"));
        for key in ["ci_checked_at", "pr_looked_at"] {
            if let Some(at) = meta[key].as_str().map(earlier) {
                meta[key] = json!(at);
            }
        }
        fs::write(&path, meta.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    }
    let path = kr.join("github/status/acme/shop.json");
    if let Ok(text) = fs::read_to_string(&path) {
        let mut stored: Value = serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"));
        let at = stored["status"]["readAt"].as_u64().unwrap_or_default();
        stored["status"]["readAt"] = json!(at.saturating_sub(300));
        // Whole at once: a `kitchn ci --wait` may be reading it.
        let tmp = path.with_extension("test");
        fs::write(&tmp, stored.to_string())
            .and_then(|()| fs::rename(&tmp, &path))
            .unwrap_or_else(|e| unreachable!("{e}"));
    }
}

/// What a call reads, as the tally names it.
fn kind(call: &[String]) -> String {
    let has = |w: &str| call.iter().any(|a| a.contains(w));
    let word = |n: usize| call.get(n).map_or("", String::as_str);
    match (word(0), word(1)) {
        ("pr", "view") => format!("pr view {}", word(2)),
        ("pr", "list") => "pr list --head".into(),
        ("api", _) if has("issues(states:OPEN") => "graphql issues (next)".into(),
        ("api", _) if has("query KitchnStatus(") => "graphql status".into(),
        // gh's own settings: GitHub is not asked.
        ("config", "get") => "gh config".into(),
        (a, b) => format!("{a} {b}"),
    }
}

/// The calls of each kind since the first `skip`.
fn tally(k: &Kitchen, skip: usize) -> BTreeMap<String, usize> {
    let mut by = BTreeMap::new();
    for call in k.gh_calls().iter().skip(skip) {
        *by.entry(kind(call)).or_default() += 1;
    }
    by.remove("gh config");
    by
}

#[test]
fn a_tick_asks_github_once_for_every_pull_request() {
    let k = Kitchen::on_github();
    k.start();
    let work = workbench(&k);
    let head = commit(&k, &work, "ana/price", "main", "price.txt", "1200\n");
    publish(&k, &work, 604, "ana/price", &head);
    let review = pr(604, &head, "ana/price", "main", "");
    serve(&k, std::slice::from_ref(&review));
    k.kitchn(&["expedite", "604"]).ok("kitchn expedite 604");
    settled(&k, 604);
    let passed = json!([{"name": "test", "status": "COMPLETED", "conclusion": "SUCCESS"}]);
    let cooks = [
        (
            "Show prices in euros",
            11,
            json!([{"name": "test", "status": "IN_PROGRESS"}]),
        ),
        ("Show totals", 12, passed.clone()),
        ("Show taxes", 13, passed),
    ];
    let mut pulls = vec![review];
    let mut ids = Vec::new();
    for (task, number, checks) in cooks {
        let (id, _, wt) = k.cook(task);
        let mut p = pr(
            number,
            &k.git(&wt, &["rev-parse", "HEAD"]),
            &k.git(&wt, &["branch", "--show-current"]),
            "main",
            "",
        );
        p["statusCheckRollup"] = checks;
        pulls.push(p);
        k.kitchn(&["attach", &id, &number.to_string()])
            .ok("kitchn attach");
        ids.push(id);
        if number == 13 {
            // Its cook went on: a commit it has not pushed.
            k.git(&wt, &["commit", "-q", "--allow-empty", "-m", "feat: more"]);
        }
    }
    // Pushed, its pull request opened by hand and attached to no task.
    let (id, _, wt) = k.cook("Sort the basket");
    k.git(&wt, &["push", "-q", "origin", "HEAD"]);
    pulls.push(pr(
        14,
        &k.git(&wt, &["rev-parse", "HEAD"]),
        &k.git(&wt, &["branch", "--show-current"]),
        "main",
        "",
    ));
    ids.push(id);
    serve(&k, &pulls);
    k.settle();

    let before = k.gh_calls().len();
    for _ in 0..TICKS {
        // `next` reads the issue graph, which this fake has none of.
        k.kitchn(&["next", "--json"]);
        k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
        five_minutes_pass(&k.kr_home());
    }
    // The watcher's others ask GitHub nothing here.
    k.kitchn(&["disk", "--tend"]).ok("disk --tend");
    k.kitchn(&["deliver", "--pending"]).ok("deliver");
    k.kitchn(&["tidy", "--confirm"]).ok("tidy");
    k.settle();
    let made = tally(&k, before);
    println!("gh calls in {TICKS} ticks: {made:#?}");
    let expected: BTreeMap<String, usize> = [
        // One a tick for the project's issues.
        ("graphql issues (next)", TICKS),
        // One a tick for the default branch, every pull request and the
        // branch without one.
        ("graphql status", TICKS),
    ]
    .into_iter()
    .map(|(what, n)| (what.to_owned(), n))
    .collect();
    assert_eq!(made, expected);

    // Each cook has its own pull request's checks, from that one answer.
    for (id, pr, state) in [
        (&ids[0], 11, json!("running")),
        (&ids[1], 12, json!("green")),
        (&ids[2], 13, json!("green")),
        // Found by its branch, open with no checks.
        (&ids[3], 14, json!("green")),
    ] {
        let task = k.task(id);
        assert_eq!(
            (&task["pr"], &task["ci_state"]),
            (&json!(pr), &state),
            "{id}"
        );
    }
}

#[test]
fn kitchn_ci_answers_from_the_heartbeats_read_and_waits_on_the_next() {
    let k = Kitchen::on_github();
    k.start();
    let with = |ends: &[Option<&str>]| {
        let mut p = pr(11, &"a".repeat(40), "ana/price", "main", "");
        let checks = ends.iter().enumerate().map(|(i, end)| {
            json!({"name": format!("check-{i}"), "status": if end.is_some() { "COMPLETED" } else { "IN_PROGRESS" },
                "conclusion": end, "detailsUrl": format!("https://github.com/acme/shop/runs/{i}")})
        });
        p["statusCheckRollup"] = checks.collect();
        serve(&k, &[p]);
    };
    let main = json!({"name": "main", "oid": "d".repeat(40), "checks": [
        {"name": "test", "status": "COMPLETED", "conclusion": "FAILURE",
         "detailsUrl": "https://github.com/acme/shop/runs/9"}]});
    fs::write(k.fakes().join("default-branch.json"), main.to_string())
        .unwrap_or_else(|e| unreachable!("{e}"));
    with(&[Some("SUCCESS"), None]);
    let (id, _, wt) = k.cook("Show prices in euros");
    k.kitchn(&["attach", &id, "11"]).ok("kitchn attach");
    k.settle();

    // The heartbeat's read answers everyone after it.
    let before = k.gh_calls().len();
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    let run = k.kitchn(&["ci"]).ok("kitchn ci");
    assert!(
        run.stdout
            .contains("acme/shop main at ddddddd: 0 passed, 0 running, 1 failed (read "),
        "{}",
        run.stdout
    );
    assert!(
        run.stdout
            .contains("failed: test https://github.com/acme/shop/runs/9"),
        "{}",
        run.stdout
    );
    let run = k
        .kitchn_in(&wt, Some(&id), &["ci", "11"])
        .ok("kitchn ci 11");
    assert!(
        run.stdout
            .contains("acme/shop #11 at aaaaaaa: 1 passed, 1 running, 0 failed"),
        "{}",
        run.stdout
    );
    let run = k.kitchn(&["ci", "99"]);
    assert_ne!(run.code, Some(0));
    assert!(
        run.stderr.contains("#99 is not in the last read"),
        "{}",
        run.stderr
    );
    // Out of time at once: what is known, and the timeout's code.
    let run = k.kitchn(&["ci", "11", "--wait", "--timeout", "0"]);
    assert_eq!(run.code, Some(124), "{}", run.stderr);
    let one = |n| BTreeMap::from([("graphql status".to_owned(), n)]);
    assert_eq!(tally(&k, before), one(1));

    // Two waits, still waiting when the checks end; the next read, by
    // whichever comes first, lets both go. Their timeout only bounds a bug.
    let waits: Vec<_> = (0..2)
        .map(|_| {
            k.cmd()
                .args(["ci", "--wait", "11", "--timeout", "5"])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap_or_else(|e| unreachable!("{e}"))
        })
        .collect();
    with(&[Some("SUCCESS"), Some("SUCCESS")]);
    five_minutes_pass(&k.kr_home());
    for wait in waits {
        let out = wait
            .wait_with_output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("2 passed, 0 running, 0 failed"), "{text}");
    }
    assert_eq!(tally(&k, before), one(2));
    // That read asked for #99 too: there is none.
    let run = k.kitchn(&["ci", "99"]);
    assert!(
        run.stderr.contains("has no pull request #99"),
        "{}",
        run.stderr
    );

    with(&[Some("SUCCESS"), Some("FAILURE")]);
    five_minutes_pass(&k.kr_home());
    let run = k.kitchn(&["ci", "--wait", "11"]);
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    assert!(
        run.stdout.contains("failed: check-1 https://"),
        "{}",
        run.stdout
    );
}

/// Changes the budget of gh's active account (the fake names none).
fn budget(k: &Kitchen, change: impl FnOnce(&mut Value)) {
    let path = k.kr_home().join("github/budget/_active.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| unreachable!("{e}"));
    let mut budget: Value = serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"));
    change(&mut budget);
    fs::write(&path, budget.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
}

#[test]
fn a_refusal_stops_every_process_until_github_takes_calls_again() {
    let k = Kitchen::on_github();
    k.start();
    let (id, _, _) = k.cook("Show prices in euros");
    k.kitchn(&["attach", &id, "11"]).ok("kitchn attach");
    let head = "a".repeat(40);
    serve(&k, &[pr(11, &head, "ana/price", "main", "")]);
    k.settle();
    let limit = k.fakes().join("gh-limit.json");
    let refuse = json!({"status": 403, "headers": {"Retry-After": "600"},
        "message": "API rate limit exceeded for user ID 1."});
    fs::write(&limit, refuse.to_string()).unwrap_or_else(|e| unreachable!("{e}"));

    let before = k.gh_calls().len();
    let run = k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    let said =
        "GitHub calls as gh's active account are paused for 10 min: GitHub asked for fewer calls";
    assert!(run.stderr.contains(said), "{}", run.stderr);
    // Neither the next tick nor another command asks again.
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    let run = k.kitchn(&["ci"]);
    assert_ne!(run.code, Some(0));
    assert!(run.stderr.contains(said), "{}", run.stderr);
    let run = k.kitchn(&["next"]);
    assert_eq!(run.code, Some(2));
    assert!(
        run.stderr.contains("are paused for 10 min"),
        "{}",
        run.stderr
    );
    assert_eq!(
        tally(&k, before),
        BTreeMap::from([("graphql status".to_owned(), 1)])
    );
    assert!(k.task(&id)["ci_state"].is_null(), "nothing was read");

    // The time comes: the next tick reads what this one could not.
    fs::remove_file(&limit).unwrap_or_else(|e| unreachable!("{e}"));
    budget(&k, |b| b["pause"]["until"] = json!(1));
    k.kitchn(&["heartbeat", "--confirm"]).ok("heartbeat");
    assert_eq!(k.task(&id)["ci_state"], "green");
    budget(&k, |b| assert!(b["pause"].is_null(), "{b}"));
}

#[test]
fn five_minutes_earlier_rolls_over_the_hour() {
    assert_eq!(earlier("2026-12-22T14:03:09Z"), "2026-12-22T13:58:09Z");
    assert_eq!(earlier("2026-12-22T14:30:09Z"), "2026-12-22T14:25:09Z");
    assert_eq!(earlier("2026-12-22T00:02:09Z"), "2026-01-01T23:57:09Z");
}
