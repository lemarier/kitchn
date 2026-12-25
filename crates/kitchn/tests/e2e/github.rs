//! A repository on GitHub, through the fake `gh`: an issue is cooked from
//! its fixture, a closed one is refused, and an approved issue is created.

use serde_json::json;

use crate::harness::{Kitchen, wait_for};

#[test]
fn issues_come_from_and_go_to_the_code_host() {
    let k = Kitchen::on_github();
    k.gh_issues(&json!([
        {"number": 7, "title": "Show prices in euros", "state": "OPEN",
         "body": "The shop page shows prices in cents (BODY-7).",
         "url": "https://github.com/acme/shop/issues/7"},
        {"number": 8, "title": "Old idea", "state": "CLOSED", "body": "",
         "url": "https://github.com/acme/shop/issues/8"}
    ]));
    let run = k.start();
    assert!(
        run.stdout.starts_with("shop is ready")
            && run
                .stdout
                .contains("\n  repository  GitHub acme/shop · gh\n"),
        "{}",
        run.stdout
    );

    // An open issue: its title names the branch, its body is in the brief.
    let (id, block, wt) = k.cook("7");
    assert_eq!(id, "shop-i7");
    assert_eq!(k.task(&id)["issue"], 7);
    assert_eq!(k.task(&id)["repo"], "acme/shop");
    assert!(
        k.git(&wt, &["branch", "--show-current"])
            .ends_with("show-prices-in-euros"),
        "{}",
        k.git(&wt, &["branch", "--show-current"])
    );
    assert_eq!(k.pane(&block).map(|p| p.label), Some("cook #7".into()));
    let brief = wait_for("the cook's agent", || {
        k.agent_runs()
            .into_iter()
            .find(|r| r["task"] == id.as_str())
            .and_then(|r| r["brief"].as_str().map(str::to_owned))
    });
    assert!(brief.contains("BODY-7"), "the issue's body is missing");
    assert!(brief.contains("https://github.com/acme/shop/issues/7"));
    assert!(
        k.gh_calls()
            .iter()
            .any(|c| c.get(..3) == Some(&["issue".into(), "view".into(), "7".into()])),
        "{:?}",
        k.gh_calls()
    );

    // A closed issue is refused, and nothing is started for it.
    let run = k.kitchn(&["cook", "8"]);
    assert_eq!(run.code, Some(2));
    assert!(
        run.stderr.contains("issue #8 is not open"),
        "{}",
        run.stderr
    );
    assert!(k.task("shop-i8").is_null());

    // An approved issue is created on the host: one write, its number printed.
    let body = k.root().join("body.md");
    std::fs::write(&body, "Euros everywhere.\n").unwrap_or_else(|e| unreachable!("{e}"));
    let run = k
        .kitchn(&[
            "issue",
            "new",
            "--title",
            "Show totals in euros",
            "--body-file",
            &body.display().to_string(),
            "--repo",
            "acme/shop",
        ])
        .ok("kitchn issue new");
    let writes = k.gh_writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0]["repo"], "acme/shop", "{writes:?}");
    let argv = writes[0]["argv"].to_string();
    assert!(
        argv.contains("--title=Show totals in euros") && argv.contains("--body=Euros everywhere."),
        "{argv}"
    );
    assert!(
        run.stdout
            .starts_with("1001\thttps://github.com/acme/shop/issues/1001"),
        "{}",
        run.stdout
    );
}

#[test]
fn the_fake_gh_refuses_a_write_to_another_repository() {
    // Guards the scenario above: a write to the wrong repository fails
    // there instead of passing unseen.
    let k = Kitchen::on_github();
    let out = k.shell("gh issue create --repo acme/other --title t --body b");
    assert_eq!(out.code, Some(1), "{}", out.stderr);
    assert!(
        out.stderr.contains("a write to acme/other, not acme/shop"),
        "{}",
        out.stderr
    );
    assert_eq!(k.gh_writes(), [] as [serde_json::Value; 0]);
    k.shell("gh issue create -R github.com/acme/shop --title t --body b")
        .ok("a write to the fixture's repository");
    assert_eq!(k.gh_writes().len(), 1);
}

#[test]
fn the_fake_gh_refuses_an_api_write_to_another_repository() {
    // As kitchn calls it: `gh api --hostname github.com ...`, the endpoint
    // after the options' values.
    let k = Kitchen::on_github();
    for (call, to) in [
        (
            "gh api --hostname github.com -X POST repos/acme/other/issues",
            "acme/other",
        ),
        (
            "gh api --hostname=github.com --method=PATCH /repos/acme/other/issues/7",
            "acme/other",
        ),
        // Fields make it a POST, as gh does.
        (
            "gh api --hostname github.com repos/acme/other/issues -f title=t",
            "acme/other",
        ),
        (
            "gh api graphql -f o=acme -f n=other -f 'query=mutation{x}'",
            "acme/other",
        ),
        // A mutation that names no repository goes nowhere known.
        ("gh api graphql -f 'query=mutation{x}'", "no repository"),
        ("gh pr comment 7 --repo acme/other --body b", "acme/other"),
    ] {
        let out = k.shell(call);
        assert_eq!(out.code, Some(1), "{call}: {}", out.stderr);
        assert!(
            out.stderr
                .contains(&format!("a write to {to}, not acme/shop")),
            "{call}: {}",
            out.stderr
        );
    }
    assert!(k.gh_writes().is_empty(), "{:?}", k.gh_writes());

    for call in [
        "gh api --hostname github.com -X POST repos/acme/shop/issues -f title=t",
        "gh api --hostname github.com -X POST 'repos/{owner}/{repo}/issues' -f title=t",
        "gh api graphql -f o=acme -f n=shop -f 'query=mutation{x}'",
    ] {
        k.shell(call).ok(call);
    }
    let writes = k.gh_writes();
    assert_eq!(writes.len(), 3, "{writes:?}");
    assert!(
        writes.iter().all(|w| w["repo"] == "acme/shop"),
        "{writes:?}"
    );
}
