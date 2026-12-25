//! A gardener's outward steps wait on one board question: it lists the
//! exact text to post, only the owner answers it, and only the plan's own
//! gardener creates the issues, after "do all of it", once, through the
//! fake gh. "None of it" leaves GitHub untouched, and the owner's palette
//! pick goes through the same question.

use serde_json::{Value, json};

use crate::harness::{ACCOUNT, Kitchen, read_json, unread, wait_for};

/// The plan's issues, as the gardener writes them.
const ISSUES: &str = r#"[
  {"key": "1", "title": "Add the CSV export", "body": "Scope: the export (BODY-1).", "labels": ["export"]},
  {"key": "2", "title": "Link the export from the shop page", "body": "Scope: the link.", "depends_on": ["1"]}
]"#;

/// Where the fake gh's issues land: `issues/<number>`.
const REPO: &str = "repos/acme/shop/issues";

/// A GitHub kitchen whose gardener writes a plan, then asks for approval
/// when `asks`; its plan's id once the plan is collected (and, when it
/// asks, its question is on the board).
fn gardener(k: &Kitchen, asks: bool) -> String {
    k.start();
    let last = if asks {
        json!({"kitchn": ["plan", "issues", "{task}", "--ask"], "hooked": true})
    } else {
        json!({"kitchn": ["plan", "issues", "{task}", "--list"]})
    };
    k.agents(&json!([{"when": "# Gardener brief", "do": [
        {"write": ".kr-plan/plan.md", "text": "# Plan\n\nExport the shop's orders as CSV.\n"},
        {"write": ".kr-plan/issues.json", "text": ISSUES},
        last,
        {"status": "idle"}
    ]}]));
    let run = k
        .kitchn(&["plan", "--research", "none", "Export orders as CSV"])
        .ok("kitchn plan");
    let id = run.stdout.split('\t').next().unwrap_or_default().to_owned();
    assert!(id.starts_with("shop-plan-"), "{}", run.stdout);
    let collected = k.kr_home().join("tasks").join(&id).join("plan/issues.json");
    wait_for("the gardener's plan", || {
        (collected.is_file() && (!asks || k.questions(&id).len() == 1)).then_some(())
    });
    if asks {
        let request = k.kr_home().join("tasks").join(&id).join("approval.json");
        assert!(request.is_file(), "kept before the question went up");
    }
    // Each issue the fake gh creates gets its own REST id.
    std::fs::write(
        k.fakes().join("answers.json"),
        json!([
            {"args": [format!("{REPO}/1001"), "--jq"], "out": "501"},
            {"args": [format!("{REPO}/1002"), "--jq"], "out": "502"},
            {"args": [format!("{REPO}/1003"), "--jq"], "out": "503"}
        ])
        .to_string(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    id
}

/// The gh writes, as argument lists.
fn writes(k: &Kitchen) -> Vec<Vec<String>> {
    k.gh_writes()
        .iter()
        .map(|w| {
            w["argv"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect()
}

/// The owner's answer, from their terminal, to `id`'s question `n`.
fn owner_answers(k: &Kitchen, id: &str, n: &str, text: &str) {
    k.kitchn(&["answer", "--by", "owner", "--q", n, id, text])
        .ok("the owner's answer");
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|w| (*w).to_owned()).collect()
}

/// `gh issue create` as kitchn runs it on acme/shop.
fn create(title: &str, body: &str, labels: &[&str]) -> Vec<String> {
    let mut argv = words(&["issue", "create", "-R", "github.com/acme/shop"]);
    argv.push(format!("--title={title}"));
    argv.push(format!("--body={body}"));
    argv.extend(labels.iter().map(|l| format!("--label={l}")));
    argv
}

/// A `gh api` POST to `endpoint` with one field.
fn post(endpoint: &str, field: &str) -> Vec<String> {
    words(&[
        "api",
        "--hostname",
        "github.com",
        "-X",
        "POST",
        endpoint,
        "-F",
        field,
    ])
}

#[test]
fn a_gardener_creates_exactly_the_approved_issues_once() {
    let k = Kitchen::on_github();
    let id = gardener(&k, true);

    // One question about its own task, with the whole text to post.
    let q: Value = k.questions(&id).remove(0);
    assert_eq!(q["options"], json!(["do all of it", "none of it"]));
    assert_eq!(q["action"], "decision");
    assert_eq!(q["about"], id.as_str());
    let text = q["text"].as_str().unwrap_or_default();
    for listed in [
        "(1) create issue #<issue 1> \"Add the CSV export\" with labels export, with this body:\n\nScope: the export (BODY-1).\n\n",
        "(2) create issue #<issue 2> \"Link the export from the shop page\", with this body:\n\nScope: the link.\n\nDepends on: #<issue 1>\n\n",
        "(3) create the tracking issue \"Plan: Export orders as CSV\", with this body:\n\nExport orders as CSV\n\n## Issues\n\n- [ ] #<issue 1> Add the CSV export\n- [ ] #<issue 2> Link the export from the shop page (after #<issue 1>)\n\n",
        "(4) make #<issue 1> a sub-issue of the tracking issue\n\n",
        "(5) make #<issue 2> a sub-issue of the tracking issue\n\n",
        "(6) mark #<issue 2> as blocked by #<issue 1>\n\n",
    ] {
        assert!(text.contains(listed), "{listed:?} missing from: {text}");
    }
    assert!(writes(&k).is_empty(), "nothing outward before the answer");

    // Before the answer: refused, no write.
    let early = k.kitchn_as(&id, &["plan", "issues", &id, "--create"]);
    assert_ne!(early.code, Some(0));
    assert!(
        early.stderr.contains("Q1 is not answered yet"),
        "{}",
        early.stderr
    );
    // Nobody but the owner answers it.
    for (who, by, why) in [
        ("shop-sous", "sous-chef", "only the owner answers Q1"),
        (id.as_str(), "owner", "is a worker: only the owner answers"),
    ] {
        let run = k.kitchn_as(
            who,
            &["answer", "--by", by, "--q", "1", &id, "do all of it"],
        );
        assert_ne!(run.code, Some(0), "{who} answered as {by}");
        assert!(run.stderr.contains(why), "{}", run.stderr);
    }

    // The owner's answer reaches the gardener's pane.
    owner_answers(&k, &id, "1", "do all of it");
    let block = k.task(&id)["block"].as_str().unwrap_or_default().to_owned();
    let pane = k
        .pane(&block)
        .unwrap_or_else(|| unreachable!("no gardener pane"));
    wait_for("the answer in the gardener's pane", || {
        pane.input().contains("do all of it").then_some(())
    });

    // Only the plan's own gardener uses it: not the owner's terminal, not
    // the sous-chef.
    let owner = k.kitchn(&["plan", "issues", &id, "--create"]);
    assert!(
        owner.stderr.contains("gardener creates its issues"),
        "{}",
        owner.stderr
    );
    let sous = k.kitchn_as("shop-sous", &["plan", "issues", &id, "--create"]);
    assert_ne!(sous.code, Some(0));
    assert!(writes(&k).is_empty(), "{:?}", writes(&k));

    // The gardener creates them: exactly the listed changes, in order.
    k.kitchn_as(&id, &["plan", "issues", &id, "--create"])
        .ok("the approved creation");
    assert_eq!(
        writes(&k),
        [
            create(
                "Add the CSV export",
                "Scope: the export (BODY-1).",
                &["export"]
            ),
            create(
                "Link the export from the shop page",
                "Scope: the link.\n\nDepends on: #1001\n",
                &[]
            ),
            create(
                "Plan: Export orders as CSV",
                "Export orders as CSV\n\n## Issues\n\n- [ ] #1001 Add the CSV export\n- [ ] #1002 Link the export from the shop page (after #1001)\n",
                &[]
            ),
            post(&format!("{REPO}/1003/sub_issues"), "sub_issue_id=501"),
            post(&format!("{REPO}/1003/sub_issues"), "sub_issue_id=502"),
            post(
                &format!("{REPO}/1002/dependencies/blocked_by"),
                "issue_id=501"
            ),
        ]
    );
    for w in k.gh_writes() {
        assert_eq!(w["repo"], "acme/shop");
    }

    // The answer is read once: a second run makes no write.
    let again = k.kitchn_as(&id, &["plan", "issues", &id, "--create"]);
    assert_ne!(again.code, Some(0));
    assert_eq!(writes(&k).len(), 6);
}

#[test]
fn none_of_it_leaves_github_untouched() {
    let k = Kitchen::on_github();
    let id = gardener(&k, true);
    owner_answers(&k, &id, "1", "none of it");
    let run = k.kitchn_as(&id, &["plan", "issues", &id, "--create"]);
    assert_ne!(run.code, Some(0));
    assert!(
        run.stderr
            .contains("answered Q1 with \"none of it\": nothing was done"),
        "{}",
        run.stderr
    );
    assert!(writes(&k).is_empty(), "{:?}", writes(&k));
    assert!(
        // Who the account is may be asked; about issues, nothing.
        !k.gh_calls().iter().any(|c| {
            c.iter().any(|word| word.contains("/issues")) || c.get(1).is_some_and(|a| a == "create")
        }),
        "{:?}",
        k.gh_calls()
    );
}

#[test]
fn the_owners_palette_pick_asks_on_the_board_like_the_gardener() {
    let k = Kitchen::on_github();
    let id = gardener(&k, false);
    // Rex cannot tell whether the gardener runs: an error, never an empty
    // list that reads as "no plan waits".
    k.refuse("block inspect");
    let outage = k.kitchn(&["plan", "waiting"]);
    assert_ne!(outage.code, Some(0), "{}", outage.stdout);
    assert!(
        outage.stderr.contains("cannot tell whether"),
        "{}",
        outage.stderr
    );
    k.refuse("never-a-rex-command");
    // The palette offers the plan: its gardener runs, no outcome yet.
    let waiting = k.kitchn(&["plan", "waiting"]).ok("plans waiting");
    assert!(
        waiting.stdout.contains(&format!("\"id\":\"{id}\"")),
        "{}",
        waiting.stdout
    );
    // Another plan's Rex does not answer: this one is still offered, and that
    // one named.
    let far = k.kr_home().join("tasks/shop-plan-far");
    let meta = json!({
        "id": "shop-plan-far", "role": "gardener", "repo": "acme/shop", "root": k.repo,
        "agent": "claude", "worktree": k.repo, "block": "block:far"
    });
    std::fs::create_dir_all(&far)
        .and_then(|()| std::fs::write(far.join("meta.json"), meta.to_string()))
        .unwrap_or_else(|e| unreachable!("{e}"));
    k.refuse("block inspect -s block:far");
    let beside = k.kitchn(&["plan", "waiting"]).ok("plans waiting");
    let (offered, unknown) = beside
        .stdout
        .split_once("\"unknown\"")
        .unwrap_or((&beside.stdout, ""));
    assert!(offered.contains(&format!("\"id\":\"{id}\"")), "{offered}");
    assert!(unknown.contains("shop-plan-far"), "{unknown}");
    k.refuse("never-a-rex-command");
    std::fs::remove_dir_all(&far).unwrap_or_else(|e| unreachable!("{e}"));
    // What the palette runs: no creation, a question to the owner.
    k.kitchn(&["plan", "issues", &id, "--ask", "--only", "1"])
        .ok("the palette's ask");
    // A second ask, the gardener's or the palette's, waits on the first.
    for again in [
        k.kitchn(&["plan", "issues", &id, "--ask"]),
        k.kitchn_as(&id, &["plan", "issues", &id, "--ask"]),
    ] {
        assert_ne!(again.code, Some(0));
        assert!(
            again.stderr.contains("already waiting on Q1"),
            "{}",
            again.stderr
        );
    }
    let asked = k.questions(&id);
    assert_eq!(asked.len(), 1, "{asked:?}");
    let text = asked[0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("\"Add the CSV export\""), "{text}");
    assert!(!text.contains("Link the export"), "{text}");
    assert!(writes(&k).is_empty());

    owner_answers(&k, &id, "1", "do all of it");
    k.kitchn_as(&id, &["plan", "issues", &id, "--create"])
        .ok("the gardener's creation");
    assert_eq!(
        writes(&k),
        [
            create(
                "Add the CSV export",
                "Scope: the export (BODY-1).",
                &["export"]
            ),
            create(
                "Plan: Export orders as CSV",
                "Export orders as CSV\n\n## Issues\n\n- [ ] #1001 Add the CSV export\n",
                &[]
            ),
            post(&format!("{REPO}/1002/sub_issues"), "sub_issue_id=501"),
        ]
    );
    // Settled: no longer offered, and no new ask.
    let waiting = k.kitchn(&["plan", "waiting"]).ok("plans waiting");
    assert_eq!(waiting.stdout.trim(), r#"{"plans":[],"unknown":[]}"#);
    let late = k.kitchn(&["plan", "issues", &id, "--ask"]);
    assert!(
        late.stderr.contains("already has an outcome"),
        "{}",
        late.stderr
    );
}

/// The record `kitchn plan issues --create` keeps of what it created.
fn created(k: &Kitchen, id: &str) -> Value {
    read_json(
        &k.kr_home()
            .join("tasks")
            .join(id)
            .join("issues-created.json"),
    )
}

#[test]
fn every_approved_issue_is_created_and_recorded_when_nobody_reads() {
    let k = Kitchen::on_github();
    let id = gardener(&k, true);
    owner_answers(&k, &id, "1", "do all of it");

    let create = ["plan", "issues", &id, "--create"];
    assert_eq!(unread(k.cmd().env("KR_TASK", &id).args(create)), Some(0));
    let record = created(&k, &id);
    let numbers: Vec<&Value> = record["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| &i["number"])
        .collect();
    assert_eq!(numbers, [&json!(1001), &json!(1002)], "{record}");
    assert_eq!(
        record["tracking"], "https://github.com/acme/shop/issues/1003",
        "{record}"
    );
    assert_eq!(writes(&k).len(), 6, "the links too: {:?}", writes(&k));
}

#[test]
fn an_issue_that_cannot_be_recorded_is_named_and_not_printed_as_created() {
    let k = Kitchen::on_github();
    let id = gardener(&k, true);
    owner_answers(&k, &id, "1", "do all of it");
    // As the host creates the issue, a folder takes the record's place: an
    // issue printed before it is recorded would be on stdout.
    let record = k
        .kr_home()
        .join("tasks")
        .join(&id)
        .join("issues-created.json");
    let url = "https://github.com/acme/shop/issues/1001";
    let at = record.display();
    k.fake_program(
        "gh",
        // Whose login it is, asked before the write, is answered.
        &format!("case \"$*\" in *' user '*) echo {ACCOUNT}; exit;; esac; [ \"$1 $2\" = 'issue create' ] && rm '{at}' && mkdir '{at}' && echo '{url}'"),
    );

    let run = k.kitchn_as(&id, &["plan", "issues", &id, "--create"]);
    assert_eq!(run.code, Some(2), "{}", run.stdout);
    assert!(record.is_dir(), "the host was asked");
    assert_eq!(run.stdout, "");
    let named = format!("created #1001 ({url}), but it is not recorded");
    assert!(run.stderr.contains(&named), "{}", run.stderr);
}
