//! A project's GitHub account holds in every pane, whatever Rex's server and
//! a login shell put in its way, and on every way back in; without its login
//! nothing starts.

use serde_json::json;

use crate::harness::{ACCOUNT, Kitchen, read_json, wait_for};

const TASK: &str = "Show prices in euros";

/// Who gh and git's GitHub credentials are, where an SSH address of GitHub
/// leads, and who a commit is by.
const WHO: &str = "gh api user --jq .login; \
    git config --get-all credential.https://github.com.helper | \
    grep -o 'accounts/github/[^ ]*'; \
    git ls-remote --get-url git@github.com:acme/other.git; \
    git var GIT_AUTHOR_IDENT | sed 's/>.*/>/'";

const AS_ACCOUNT: &str = "shop-bot\naccounts/github/shop-bot'\nhttps://github.com/acme/other.git\nAcme Dev <dev@acme.test>";

/// A kitchen on GitHub whose Rex server carries someone else's tokens, and
/// whose login shells put another `gh` first; each agent says who it is.
fn kitchen() -> Kitchen {
    let k = Kitchen::on_github();
    k.server_env(&[
        ("GH_TOKEN", "for-someone"),
        ("GITHUB_TOKEN", "for-someone"),
        ("GH_ENTERPRISE_TOKEN", "for-someone"),
        ("GITHUB_ENTERPRISE_TOKEN", "for-someone"),
    ]);
    let home = k.root().join("home");
    let gh = k.fakes().join("gh");
    k.shell(&format!(
        "mkdir -p '{home}/bin' && ln -s '{gh}' '{gh}.text' '{home}/bin/' && \
         echo 'export PATH=\"$HOME/bin:$PATH\"' | tee '{home}/.zprofile' > '{home}/.bash_profile'",
        home = home.display(),
        gh = gh.display(),
    ))
    .ok("the login shell's files");
    config(&k, ACCOUNT);
    k.agents(&json!([{"when": "", "do": [{"login_shell": WHO}, {"status": "idle"}]}]));
    k
}

/// Settings where `shop` uses `login`, edited by hand: no record follows.
fn config(k: &Kitchen, login: &str) {
    let text = json!({"projects": {"shop": {
        "ghUser": login,
        "commit": {"name": "Acme Dev", "email": "dev@acme.test", "signing": {"sign": "off"}}
    }}});
    std::fs::write(k.kr_home().join("config.json"), text.to_string())
        .unwrap_or_else(|e| unreachable!("{e}"));
}

fn said(k: &Kitchen, task: &str, times: usize) -> String {
    wait_for(&format!("{task} to say who it is, {times} times"), || {
        let all = k.shells_of(task);
        (all.len() == times).then(|| all.last().cloned()).flatten()
    })
}

#[test]
fn every_pane_and_every_way_back_uses_the_records_account() {
    let k = kitchen();
    k.start();
    assert_eq!(said(&k, "shop-sous", 1), AS_ACCOUNT);
    let (id, block, _) = k.cook(TASK);
    assert_eq!(said(&k, &id, 1), AS_ACCOUNT);
    assert_eq!(k.task(&id)["github_account"], ACCOUNT);
    assert_eq!(k.sous()["github_account"], ACCOUNT);

    // Another account in the settings since: what is under way keeps its own.
    k.sign_in("other-bot");
    config(&k, "other-bot");
    k.settle();
    k.close_pane(&block);
    k.kitchn(&["reopen", &id]).ok("kitchn reopen");
    assert_eq!(said(&k, &id, 2), AS_ACCOUNT);
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    k.close_pane(&sous);
    k.start();
    assert_eq!(said(&k, "shop-sous", 2), AS_ACCOUNT);

    // The owner's choice, made with kitchn, is what its next start uses.
    k.kitchn(&["config", "set", "projects.shop.ghUser", "other-bot"])
        .ok("the same account again");
    assert_eq!(k.sous()["github_account"], ACCOUNT, "nothing changed");
    config(&k, ACCOUNT);
    k.kitchn(&["config", "set", "projects.shop.ghUser", "other-bot"])
        .ok("kitchn config set");
    assert_eq!(k.sous()["github_account"], "other-bot");
    let used = k.kitchn(&["account", "remove", "github", ACCOUNT]);
    assert!(used.stderr.contains(&id), "{}", used.stderr);
}

#[test]
fn without_its_login_nothing_starts_or_is_closed_and_the_fix_is_said() {
    let k = kitchen();
    k.start();
    let (id, block, _) = k.cook(TASK);
    said(&k, &id, 1);
    k.settle();
    k.restore_as_shell(&block);
    let before = (k.panes().len(), k.agent_runs().len());
    let fix = "kitchn account add github shop-bot";
    let refuses = |args: &[&str], why: &str| {
        let run = k.kitchn(args);
        assert_ne!(run.code, Some(0), "{args:?}: {}", run.stdout);
        for want in [why, fix] {
            let said = format!("{}{}", run.stdout, run.stderr);
            assert!(said.contains(want), "{args:?}: {said}");
        }
    };
    // Signed in as someone else, then not at all.
    std::fs::write(k.account_dir(ACCOUNT).join("hosts.yml"), "someone")
        .unwrap_or_else(|e| unreachable!("{e}"));
    refuses(&["reopen", &id], "signed in as someone");
    refuses(&["account", "check"], "signed in as someone");
    k.sign_out(ACCOUNT);
    refuses(&["reopen", &id], "not signed in");
    refuses(&["cook", "Show prices in pounds"], "not signed in");
    assert_eq!((k.panes().len(), k.agent_runs().len()), before);
    assert!(k.pane(&block).is_some(), "its shell is left");

    // Signed in again: it comes back.
    k.sign_in(ACCOUNT);
    k.kitchn(&["reopen", &id]).ok("kitchn reopen");
    assert_eq!(said(&k, &id, 2), AS_ACCOUNT);
}

#[test]
fn a_sous_chef_without_its_login_keeps_its_pane_and_record() {
    let k = kitchen();
    k.start();
    said(&k, "shop-sous", 1);
    k.sign_out(ACCOUNT);
    k.start(); // Open already: brought forward, no login needed.
    let before = k.sous();
    let block = before["block"].as_str().unwrap_or_default().to_owned();
    k.restore_as_shell(&block);
    let refused = k.kitchn(&["new", "-C", &k.repo.display().to_string()]);
    assert_ne!(refused.code, Some(0), "{}", refused.stdout);
    let fix = "kitchn account add github shop-bot";
    assert!(refused.stderr.contains(fix), "{}", refused.stderr);
    assert!(k.pane(&block).is_some(), "its shell is left");
    assert_eq!(k.sous(), before);

    k.sign_in(ACCOUNT);
    k.start();
    assert_eq!(said(&k, "shop-sous", 2), AS_ACCOUNT);
    assert!(k.pane(&block).is_none(), "the shell is closed now");
}

#[test]
fn a_project_not_on_github_gets_no_account() {
    let k = Kitchen::new();
    k.sign_in(ACCOUNT);
    k.git(
        &k.repo,
        &[
            "remote",
            "set-url",
            "origin",
            "git@gitlab.com:acme/shop.git",
        ],
    );
    let refused = k.kitchn(&["identity", "set", "--account", ACCOUNT]);
    assert_ne!(refused.code, Some(0));
    assert!(
        refused
            .stderr
            .contains("named accounts are for GitHub projects only"),
        "{}",
        refused.stderr
    );
    let config = k.kr_home().join("config.json");
    assert!(!config.exists() || read_json(&config)["projects"]["shop"].is_null());
}
