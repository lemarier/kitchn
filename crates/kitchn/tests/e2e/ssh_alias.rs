//! A repository whose origin names an SSH alias of github.com: kitchn finds
//! GitHub through ssh's config, and a project recorded as git only before
//! is found again by `kitchn new`, with no manual step.

use serde_json::json;

use crate::harness::{Kitchen, read_json};

#[test]
fn an_ssh_alias_of_github_gets_its_issues() {
    let k = Kitchen::on_github();
    k.gh_issues(&json!([]));
    // The scratch home's ssh config: acmegh is a second account's alias
    // for github.com. kitchn reads it; it never runs ssh for it.
    k.shell(
        "mkdir -p \"$HOME/.ssh\" && printf 'Host acmegh\\n  HostName github.com\\n' > \"$HOME/.ssh/config\" \
         && git remote set-url origin git@acmegh:acme/shop.git",
    )
    .ok("pointing origin at the alias");
    // The record an earlier kitchn left: git only, with no detection.
    let meta = k.kr_home().join("sous/shop/meta.json");
    std::fs::create_dir_all(meta.parent().unwrap_or_else(|| unreachable!("a parent")))
        .unwrap_or_else(|e| unreachable!("{e}"));
    std::fs::write(
        &meta,
        json!({"name": "shop", "root": k.repo, "repo": "local/shop", "uuid": ""}).to_string(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));

    let run = k.start();
    assert!(
        run.stdout
            .contains("\n  repository  GitHub acme/shop · gh, from the SSH alias acmegh\n"),
        "{}",
        run.stdout
    );
    let sous = read_json(&meta);
    assert_eq!(sous["repo"], "acme/shop", "{sous}");
    assert_eq!(sous["detected"]["named"], "acmegh", "{sous}");
    assert_eq!(sous["detected"]["host"], "github.com", "{sous}");
    assert!(sous["detected"].get("gitOnly").is_none(), "{sous}");

    // kitchn next reads GitHub's issues instead of refusing.
    k.gh_answer(
        &["graphql"],
        &json!({"issues": {"nodes": [
            {"number": 3, "title": "Show the cart total", "body": "",
             "labels": {"nodes": []}, "blockedBy": {"nodes": []}, "parent": null,
             "subIssues": {"nodes": []}}
        ]}, "pullRequests": {"nodes": []}})
        .to_string(),
    );
    let next = k.kitchn(&["next", "--json"]).ok("kitchn next");
    assert!(
        next.stdout.contains("Show the cart total"),
        "{}",
        next.stdout
    );
}

#[test]
fn an_unknown_alias_stays_git_only_and_says_why() {
    let k = Kitchen::on_github();
    k.shell("git remote set-url origin git@acmeother:acme/shop.git")
        .ok("pointing origin at an unknown alias");
    let run = k.start();
    assert!(
        run.stdout.contains("\n  repository  shop · git only"),
        "{}",
        run.stdout
    );
    assert!(
        run.stdout
            .contains("ssh's config gives it no HostName: add one under Host acmeother"),
        "{}",
        run.stdout
    );
    let next = k.kitchn(&["next"]);
    assert!(
        next.stderr
            .contains("no code host, so no issues: acmeother is no host kitchn knows"),
        "{}",
        next.stderr
    );
}
