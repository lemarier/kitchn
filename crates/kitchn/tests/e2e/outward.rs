//! kitchn's own writes to GitHub: each waits for the owner's answer to
//! exactly that change, goes out once as the project's account, and is
//! looked up before any second try when its answer was lost.

use std::path::PathBuf;

use serde_json::json;

use crate::harness::{ACCOUNT, Kitchen, wait_for};
use crate::test_exe;

/// A git transport for `https://github.com/acme/shop.git` that reaches the
/// kitchen's bare repository instead: `remote.origin.vcs` names it, so git
/// still says the address is GitHub's. With a file `cut` beside it the
/// push goes through and its answer is lost.
const TRANSPORT: &str = r#"#!/bin/sh
while read -r line; do
  [ -e 'FAKES/down' ] && exit 1
  case "$line" in
    capabilities) printf '*connect\n\n' ;;
    "connect git-upload-pack") echo; exec git upload-pack 'BARE' ;;
    "connect git-receive-pack")
      echo
      if [ -e 'FAKES/cut' ]; then git receive-pack 'BARE'; touch 'FAKES/down'; exit 1; fi
      exec git receive-pack 'BARE' ;;
  esac
done
"#;

/// A kitchen on GitHub with a finished cook.
struct Shop {
    k: Kitchen,
    id: String,
    wt: PathBuf,
    branch: String,
    /// The sous-chef's pane.
    sous: String,
}

impl Shop {
    fn new() -> Self {
        let k = Kitchen::on_github();
        let fakes = k.fakes();
        let bare = k.root().join("remote/shop.git");
        test_exe::write(
            &fakes.join("git-remote-bare"),
            &TRANSPORT
                .replace("BARE", &bare.display().to_string())
                .replace("FAKES", &fakes.display().to_string()),
        );
        let repo = k.root().join("src/shop");
        k.git(
            &repo,
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/acme/shop.git",
            ],
        );
        k.git(&repo, &["config", "remote.origin.vcs", "bare"]);
        let config = json!({"projects": {"shop": {
            "ghUser": ACCOUNT,
            "commit": {"name": "E2E Cook", "email": "cook@example.com", "signing": {"sign": "off"}}
        }}});
        std::fs::write(k.kr_home().join("config.json"), config.to_string())
            .unwrap_or_else(|e| unreachable!("{e}"));
        k.start();
        k.agents(&json!([
            {"when": "", "do": [{"commit": "euro.txt"}, {"report": "done"}]}
        ]));
        let (id, _, wt) = k.cook("Show prices in euros");
        wait_for("the cook's report", || {
            wt.join(".kr-report.md").is_file().then_some(())
        });
        k.settle();
        let branch = k.git(&wt, &["branch", "--show-current"]);
        let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
        Self {
            k,
            id,
            wt,
            branch,
            sous,
        }
    }

    /// `kitchn args` as the sous-chef's agent runs it.
    fn sous(&self, args: &[&str]) -> crate::harness::Run {
        self.k.kitchn_under(&self.sous, &[], &[], args)
    }

    fn answer(&self, n: &str, text: &str) {
        self.k
            .kitchn(&["answer", "--by", "owner", "--q", n, "shop-sous", text])
            .ok("the owner's answer");
    }

    fn head(&self) -> String {
        self.k.git(&self.wt, &["rev-parse", "HEAD"])
    }

    /// The commit GitHub has the cook's branch at.
    fn on_origin(&self) -> String {
        let bare = self.k.root().join("remote/shop.git");
        let branch = format!("refs/heads/{}", self.branch);
        self.k
            .git(&bare, &["for-each-ref", "--format=%(objectname)", &branch])
    }

    /// A refused `kitchn args`: what it says.
    fn refused(&self, args: &[&str]) -> String {
        let run = self.k.kitchn(args);
        assert_ne!(run.code, Some(0), "{args:?}: {}", run.stdout);
        run.stderr
    }
}

fn has(said: &str, want: &str) {
    assert!(said.contains(want), "{want:?} missing from: {said}");
}

#[test]
fn a_push_waits_for_the_owner_and_sends_exactly_the_approved_head_once() {
    let s = Shop::new();
    has(&s.refused(&["push", &s.id]), "with --ask first");
    // A worker neither asks nor pushes.
    let worker = s.k.kitchn_as(&s.id, &["push", &s.id, "--ask"]);
    has(&worker.stderr, "is a worker");
    s.sous(&["push", &s.id, "--ask"]).ok("the sous-chef asks");
    let q = s.k.questions("shop-sous").remove(0);
    assert_eq!((&q["action"], &q["about"]), (&json!("push"), &json!(s.id)));
    assert_eq!(q["options"], json!(["push it", "don't"]));
    let text = q["text"].as_str().unwrap_or_default();
    let head = s.head();
    for want in [
        format!("Push {} to acme/shop as {ACCOUNT}?", s.branch),
        "1 commit, a new branch:".into(),
        head.get(..12).unwrap_or_default().to_owned(),
    ] {
        has(text, &want);
    }
    has(&s.refused(&["push", &s.id]), "Q1 is not answered yet");
    // Not even as the owner may the sous-chef give this answer itself.
    for by in ["owner", "sous-chef"] {
        let run = s.sous(&["answer", "--by", by, "--q", "1", "shop-sous", "push it"]);
        has(&run.stderr, "only the owner answers Q1");
    }
    s.answer("1", "push it");
    assert_eq!(s.on_origin(), "");

    s.sous(&["push", &s.id]).ok("the approved push");
    assert_eq!(s.on_origin(), head);
    let again = s.sous(&["push", &s.id]).ok("the same push");
    has(&again.stdout, "is there already");

    // New work needs a new yes.
    s.k.git(
        &s.wt,
        &["commit", "-q", "--allow-empty", "-m", "feat: more"],
    );
    has(
        &s.refused(&["push", &s.id]),
        "now has the same files under other commits",
    );
    std::fs::write(s.wt.join("euro.txt"), "changed\n").unwrap_or_else(|e| unreachable!("{e}"));
    s.k.git(&s.wt, &["commit", "-qam", "feat: change it"]);
    has(&s.refused(&["push", &s.id]), "with other files");
    assert_eq!(s.on_origin(), head);
}

#[test]
fn a_push_whose_answer_was_lost_is_unknown_until_github_is_asked() {
    let s = Shop::new();
    s.k.kitchn(&["push", &s.id, "--ask"]).ok("the owner asks");
    s.answer("1", "push it");
    s.k.hand("cut", "");
    let said = s.refused(&["push", &s.id]);
    has(&said, "unknown whether");
    assert_eq!(s.on_origin(), s.head());
    // GitHub does not answer: nothing is sent, and the record stays.
    s.refused(&["push", &s.id]);
    for file in ["cut", "down"] {
        std::fs::remove_file(s.k.fakes().join(file)).unwrap_or_else(|e| unreachable!("{e}"));
    }
    let run = s.k.kitchn(&["push", &s.id]).ok("the same push");
    has(&run.stdout, "is there already");
    let record = s.k.kr_home().join("tasks/shop-sous/writes/q1.json");
    let record = crate::harness::read_json(&record);
    assert_eq!(record["stage"]["state"], "done");
    assert_eq!(record["approved"]["by"], "owner");
}

#[test]
fn another_accounts_login_or_another_origin_sends_nothing() {
    let s = Shop::new();
    s.k.kitchn(&["push", &s.id, "--ask"]).ok("the owner asks");
    s.answer("1", "push it");
    let hosts = s.k.account_dir(ACCOUNT).join("hosts.yml");
    std::fs::write(&hosts, "someone").unwrap_or_else(|e| unreachable!("{e}"));
    has(&s.refused(&["push", &s.id]), "signed in as someone");
    std::fs::write(&hosts, ACCOUNT).unwrap_or_else(|e| unreachable!("{e}"));
    s.k.git(
        &s.wt,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/acme/other.git",
        ],
    );
    has(
        &s.refused(&["push", &s.id]),
        "origin leads to https://github.com/acme/other",
    );
    s.k.git(
        &s.wt,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/acme/shop.git",
        ],
    );
    assert_eq!(s.on_origin(), "");
    // The approval is still good for what it was given for, and a token in
    // the caller's environment changes nothing.
    let run = s.k.kitchn_under(
        &s.sous,
        &[("GH_TOKEN", "for-someone")],
        &[],
        &["push", &s.id],
    );
    run.ok("the approved push");
    assert_eq!(s.on_origin(), s.head());
}

#[test]
fn what_was_pushed_is_never_rewritten_and_the_landing_branch_not_pushed() {
    let s = Shop::new();
    let bare = s.k.root().join("remote/shop.git").display().to_string();
    let to = format!("HEAD:refs/heads/{}", s.branch);
    s.k.git(&s.wt, &["push", "-q", &bare, &to]);
    let pushed = s.on_origin();
    s.k.git(&s.wt, &["commit", "-q", "--amend", "-m", "feat: reworded"]);
    has(
        &s.refused(&["push", &s.id, "--ask"]),
        "never rewrites what was pushed",
    );
    assert_eq!(s.on_origin(), pushed);
    s.k.git(&s.wt, &["branch", "-m", "trunk"]);
    let record = s.k.kr_home().join("tasks").join(&s.id).join("meta.json");
    let mut meta = crate::harness::read_json(&record);
    meta["branch"] = json!("trunk");
    meta["base"] = json!("origin/trunk");
    std::fs::write(&record, meta.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    has(&s.refused(&["push", &s.id, "--ask"]), "kitchn land");
}
