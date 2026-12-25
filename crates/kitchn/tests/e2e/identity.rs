//! One identity per project: `kitchn new` picks the logged-in account that
//! can push, a cook commits as it, every gh call carries that account's
//! token, and a push is not asked for while a commit is by someone else.

use serde_json::{Value, json};

use crate::harness::{Kitchen, read_json, wait_for};

const TASK: &str = "Show prices in euros";

/// The `identity` row of `kitchn new`'s output.
fn identity_row(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("identity"))
        .map(str::trim)
}

fn two_accounts(second_can_push: bool) -> Value {
    json!({
        "acme-home": {"push": second_can_push, "id": 7, "name": "Acme Home"},
        "acme-work": {"push": true, "id": 42, "name": "Acme Work",
            "emails": [{"email": "old@acme.test", "primary": false, "verified": true},
                       {"email": "work@acme.test", "primary": true, "verified": true}]}
    })
}

#[test]
fn the_account_that_can_push_is_the_projects_identity_end_to_end() {
    let k = Kitchen::on_github();
    k.gh_accounts(&two_accounts(false));
    let run = k.start();
    assert_eq!(
        identity_row(&run.stdout),
        Some(
            "GitHub acme-work · commits by Acme Work <work@acme.test> · unsigned (git does not sign commits here)"
        ),
        "{}",
        run.stdout
    );
    let config = read_json(&k.kr_home().join("config.json"));
    assert_eq!(config["projects"]["shop"]["ghUser"], "acme-work");
    assert_eq!(
        config["projects"]["shop"]["commit"],
        json!({"name": "Acme Work", "email": "work@acme.test", "signing": {"sign": "off"}})
    );

    // The cook commits as the identity, not as git's global user.
    k.agents(&json!([{"when": TASK, "do": [{"commit": "price.txt"}, {"status": "idle"}]}]));
    let (id, _, wt) = k.cook(TASK);
    let who = wait_for("the cook's commit", || {
        let log = k.git(&wt, &["log", "-1", "--format=%an <%ae>|%cn <%ce>|%s"]);
        log.ends_with("feat: add price.txt").then_some(log)
    });
    assert_eq!(
        who,
        "Acme Work <work@acme.test>|Acme Work <work@acme.test>|feat: add price.txt"
    );

    // Its commits are all by the identity: the push question is asked.
    k.kitchn(&["identity", "check", &id]).ok("identity check");
    k.kitchn_as(
        "shop-sous",
        &[
            "ask",
            "--action",
            "push",
            "--about",
            &id,
            "Push the euro prices?",
        ],
    )
    .ok("asking to push");

    // A commit by someone else: the question is refused, with the list.
    k.git(
        &wt,
        &["commit", "-q", "--allow-empty", "-m", "fix: by hand"],
    );
    let refused = k.kitchn_as(
        "shop-sous",
        &["ask", "--action", "pr", "--about", &id, "Open the PR?"],
    );
    assert_ne!(refused.code, Some(0));
    assert!(
        refused
            .stderr
            .contains("1 commit does not match the project's identity")
            && refused
                .stderr
                .contains("fix: by hand · by E2E Cook <cook@example.com>"),
        "{}",
        refused.stderr
    );
    assert_ne!(k.kitchn(&["identity", "check", &id]).code, Some(0));

    // gh never switched accounts; each account call carried its own token.
    let calls = k.gh_calls_with_tokens();
    assert!(
        !calls
            .iter()
            .any(|(a, _)| a.starts_with(&["auth".into(), "switch".into()]))
    );
    for (argv, token) in &calls {
        if argv.first().map(String::as_str) == Some("api")
            && argv.get(1).map(String::as_str) == Some("user")
        {
            assert_eq!(token, "for-acme-work", "{argv:?}");
        }
    }
    assert!(
        calls.iter().any(
            |(a, t)| a.get(1).map(String::as_str) == Some("repos/acme/shop")
                && t == "for-acme-home"
        ),
        "the other account was asked whether it can push"
    );
}

#[test]
fn two_accounts_that_can_push_ask_the_owner() {
    let k = Kitchen::on_github();
    k.gh_accounts(&two_accounts(true));
    let run = k.start();
    assert_eq!(
        identity_row(&run.stdout),
        Some("acme-home, acme-work can all push: which one is on the board's Questions tab"),
        "{}",
        run.stdout
    );
    let config = read_json(&k.kr_home().join("config.json"));
    assert!(config["projects"]["shop"].is_null(), "{config}");
    let qs = k.questions("shop-sous");
    assert_eq!(qs.len(), 1, "{qs:?}");
    assert_eq!(qs[0]["options"], json!(["acme-home", "acme-work"]));
    // Again: the open question is not asked twice.
    k.start();
    assert_eq!(k.questions("shop-sous").len(), 1);

    // The owner's pick, as the sous-chef runs it.
    let set = k
        .kitchn(&["identity", "set", "--account", "acme-home"])
        .ok("identity set");
    assert!(
        set.stdout.contains(
            "GitHub acme-home · commits by Acme Home <7+acme-home@users.noreply.github.com>; new tabs use it"
        ),
        "{}",
        set.stdout
    );
    // An account GitHub says nothing about never takes the previous
    // account's name and email.
    let mut accounts = two_accounts(true);
    accounts["acme-ghost"] = json!({"push": true, "user": false});
    k.gh_accounts(&accounts);
    let ghost = k.kitchn(&["identity", "set", "--account", "acme-ghost"]);
    assert_ne!(ghost.code, Some(0));
    assert!(
        ghost
            .stderr
            .contains("GitHub did not say who acme-ghost's commits are by"),
        "{}",
        ghost.stderr
    );
    let config = read_json(&k.kr_home().join("config.json"));
    assert_eq!(config["projects"]["shop"]["ghUser"], "acme-home");

    let refused = k.kitchn(&["identity", "set", "--account", "acme-other"]);
    assert_ne!(refused.code, Some(0));
    assert!(
        refused.stderr.contains("gh is not logged in to acme-other"),
        "{}",
        refused.stderr
    );
}

#[test]
fn without_an_identity_a_push_is_not_asked_for() {
    let k = Kitchen::new();
    k.start();
    k.agents(&json!([{"when": TASK, "do": [{"commit": "price.txt"}, {"status": "idle"}]}]));
    let (id, _, wt) = k.cook(TASK);
    wait_for("the cook's commit", || {
        k.git(&wt, &["log", "-1", "--format=%s"])
            .eq("feat: add price.txt")
            .then_some(())
    });
    let refused = k.kitchn_as(
        "shop-sous",
        &["ask", "--action", "push", "--about", &id, "Push it?"],
    );
    assert_ne!(refused.code, Some(0));
    assert!(
        refused
            .stderr
            .contains("no commit identity to check its commits against"),
        "{}",
        refused.stderr
    );
    assert!(k.questions("shop-sous").is_empty());
}

#[test]
fn a_new_account_s_identity_is_settled_when_nobody_reads() {
    let k = Kitchen::on_github();
    k.gh_accounts(&two_accounts(true));
    k.start();
    let file = k.kr_home().join("config.json");
    k.kitchn(&["identity", "set", "--account", "acme-work"])
        .ok("identity set");
    assert_eq!(
        read_json(&file)["projects"]["shop"]["commit"]["name"],
        "Acme Work"
    );

    // All it does is done before it prints: it ends as a closed pipe ends it.
    let set = ["config", "set", "projects.shop.ghUser", "acme-home"];
    assert_eq!(k.kitchn_unread(&set), Some(141));
    let shop = read_json(&file)["projects"]["shop"].clone();
    assert_eq!(shop["ghUser"], "acme-home");
    assert_eq!(shop["commit"]["name"], "Acme Home", "{shop}");
}
