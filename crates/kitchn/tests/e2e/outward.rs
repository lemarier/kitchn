//! kitchn's own writes to GitHub: each waits for the owner's answer to
//! exactly that change, goes out once as the project's account, and is
//! looked up before any second try when its answer was lost.

use std::path::PathBuf;

use serde_json::json;

use crate::harness::{ACCOUNT, Kitchen, wait_for};
use crate::test_exe;

/// A git transport for `https://github.com/acme/shop.git` that reaches the
/// kitchen's bare repository instead: `remote.<name>.vcs` names it, for
/// origin and for the address itself, so git still says it is GitHub's. With a file `cut` beside it the
/// push goes through and its answer is lost.
const TRANSPORT: &str = r#"#!/bin/sh
while read -r line; do
  [ -e 'FAKES/down' ] && exit 1
  case "$line" in
    capabilities) printf '*connect\n\n' ;;
    "connect git-upload-pack") echo; exec git upload-pack 'BARE' ;;
    "connect git-receive-pack")
      echo
      echo "$1" >> 'FAKES/pushed-to'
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
        let address = "remote.https://github.com/acme/shop.git";
        k.git(
            &repo,
            &[
                "config",
                &format!("{address}.url"),
                "https://github.com/acme/shop.git",
            ],
        );
        k.git(&repo, &["config", &format!("{address}.vcs"), "bare"]);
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
    let tracked = format!("refs/remotes/origin/{}", s.branch);
    assert_eq!(s.k.git(&s.wt, &["rev-parse", &tracked]), head);
    // git was given the address that was checked, not origin's name.
    let to = std::fs::read_to_string(s.k.fakes().join("pushed-to"));
    assert_eq!(
        to.ok().as_deref(),
        Some("https://github.com/acme/shop.git\n")
    );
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

#[test]
fn one_approval_pushes_the_branch_and_opens_its_pull_request() {
    let s = Shop::new();
    let body = s.k.root().join("body.md");
    std::fs::write(&body, "Prices were in dollars.\n\nCloses #7\n")
        .unwrap_or_else(|e| unreachable!("{e}"));
    let body = body.display().to_string();
    let open = |more: &[&str]| {
        let mut args = vec!["pr", "open", &s.id, "--body-file", &body];
        args.extend(more);
        s.sous(&args)
    };
    let title = ["--title", "feat: show euros"];
    open(&["--title", "feat: show euros", "--ask"]).ok("the sous-chef asks");
    let q = s.k.questions("shop-sous").remove(0);
    assert_eq!((&q["action"], &q["about"]), (&json!("pr"), &json!(s.id)));
    let text = q["text"].as_str().unwrap_or_default();
    for want in [
        "Title: feat: show euros",
        "Prices were in dollars.\n\nCloses #7",
        "with the push of its branch",
    ] {
        has(text, want);
    }
    s.answer("1", "open it");
    // Another text or title is another pull request.
    has(
        &open(&["--title", "feat: show yen"]).stderr,
        "another title, text or draft state",
    );
    has(
        &open(&["--title", "feat: show euros", "--draft"]).stderr,
        "draft state",
    );
    // An approval to open is none to push alone.
    has(&s.refused(&["push", &s.id]), "with --ask first");
    assert_eq!((s.on_origin().as_str(), s.k.gh_writes().len()), ("", 0));

    let run = open(&title).ok("the approved pull request");
    has(&run.stdout, "https://github.com/acme/shop/pull/1001");
    assert_eq!(s.on_origin(), s.head());
    let writes = s.k.gh_writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(
        writes[0]["input"],
        json!({"title": "feat: show euros", "body": "Prices were in dollars.\n\nCloses #7",
               "head": s.branch, "base": "main", "draft": false})
    );
    let meta =
        crate::harness::read_json(&s.k.kr_home().join("tasks").join(&s.id).join("meta.json"));
    assert_eq!(meta["pr"], 1001);
    has(
        &open(&title).ok("the same again").stdout,
        "is there already",
    );
    // Another request is not taken for the one that is open.
    let other = open(&["--title", "feat: show yen", "--ask"]);
    assert_ne!(other.code, Some(0), "{}", other.stdout);
    has(
        &other.stderr,
        "pull/1001, with another title than asked for",
    );
    s.k.git(
        &s.wt,
        &["commit", "-q", "--allow-empty", "-m", "feat: more"],
    );
    let behind = open(&title);
    assert_ne!(behind.code, Some(0), "{}", behind.stdout);
    has(
        &behind.stderr,
        &format!(
            "with another head than asked for: kitchn push {} updates it",
            s.id
        ),
    );
    assert_eq!(s.k.gh_writes().len(), 1);
}

#[test]
fn a_pull_request_whose_answer_was_lost_is_looked_up_and_not_opened_twice() {
    let s = Shop::new();
    let args = ["pr", "open", s.id.as_str(), "--title", "feat: show euros"];
    let ask = [&args[..], &["--ask"]].concat();
    s.k.kitchn(&ask).ok("the owner asks");
    s.answer("1", "open it");
    s.k.hand("gh-lose", "");
    has(&s.refused(&args), "unknown whether");
    assert_eq!(s.k.gh_writes().len(), 1);
    std::fs::remove_file(s.k.fakes().join("gh-lose")).unwrap_or_else(|e| unreachable!("{e}"));
    has(
        &s.k.kitchn(&args).ok("the same command").stdout,
        "/pull/1001",
    );
    assert_eq!(s.k.gh_writes().len(), 1);
}

#[test]
fn a_lost_pull_request_with_another_in_its_place_ends_and_frees_the_branch() {
    let s = Shop::new();
    let args = ["pr", "open", s.id.as_str(), "--title", "feat: show euros"];
    let ask = [&args[..], &["--ask"]].concat();
    s.k.kitchn(&ask).ok("the owner asks");
    s.answer("1", "open it");
    s.k.hand("gh-refuse", "");
    has(&s.refused(&args), "unknown whether");
    std::fs::remove_file(s.k.fakes().join("gh-refuse")).unwrap_or_else(|e| unreachable!("{e}"));
    // Someone opened their own from the same branch meanwhile.
    s.k.gh_pulls(
        &json!([{"number": 8, "title": "Euros", "body": "", "state": "OPEN",
        "headRefOid": s.head(), "headRefName": s.branch, "baseRefName": "main"}]),
    );
    has(
        &s.refused(&args),
        "/pull/8, with another title than asked for",
    );
    let tasks = s.k.kr_home().join("tasks");
    let record = crate::harness::read_json(&tasks.join("shop-sous/writes/q1.json"));
    assert_eq!(record["stage"]["state"], "lost");
    let meta = crate::harness::read_json(&tasks.join(&s.id).join("meta.json"));
    assert!(meta["pr"].is_null(), "{meta}");
    // Theirs is closed: the branch is free for a new yes.
    s.k.gh_pulls(&json!([]));
    s.k.kitchn(&ask).ok("asked again");
    s.answer("2", "open it");
    s.k.kitchn(&args).ok("the new approval");
    assert_eq!(s.k.gh_writes().len(), 1);
}

/// Pushes a commit on top of the branch on GitHub, as someone else would.
fn on_top(s: &Shop) -> String {
    let bare = s.k.root().join("remote/shop.git");
    let branch = format!("refs/heads/{}", s.branch);
    let tree = format!("{branch}^{{tree}}");
    let args = ["commit-tree", "-p", &branch, "-m", "feat: theirs", &tree];
    let theirs = s.k.git(&bare, &args);
    s.k.git(&bare, &["update-ref", &branch, &theirs]);
    theirs
}

#[test]
fn no_pull_request_opens_on_a_branch_that_is_ahead_of_the_approved_head() {
    let s = Shop::new();
    let args = ["pr", "open", s.id.as_str(), "--title", "feat: show euros"];
    let ask = [&args[..], &["--ask"]].concat();
    s.k.kitchn(&ask).ok("the owner asks");
    s.answer("1", "open it");
    // Someone pushes on top the moment the branch is there.
    let hook = s.k.root().join("remote/shop.git/hooks/post-receive");
    std::fs::create_dir_all(hook.parent().unwrap_or(&hook)).unwrap_or_else(|e| unreachable!("{e}"));
    test_exe::write(
        &hook,
        "#!/bin/sh\nread -r _ new ref\ngit update-ref \"$ref\" \"$(git -c user.name=Lee -c user.email=lee@acme.test commit-tree -p \"$new\" -m theirs \"$new^{tree}\")\"\n",
    );
    let said = s.refused(&args);
    has(&said, &format!("{} on GitHub is at ", s.branch));
    has(&said, "(its branch was pushed)");
    assert_ne!(s.on_origin(), s.head());
    assert_eq!(s.k.gh_writes().len(), 0);
    // It is not even asked for.
    has(&s.refused(&ask), "take in what was pushed there first");
    assert_eq!(s.k.questions("shop-sous").len(), 1);
}

#[test]
fn a_pushed_branch_is_looked_at_again_before_its_pull_request_opens() {
    let s = Shop::new();
    s.k.kitchn(&["push", &s.id, "--ask"]).ok("the owner asks");
    s.answer("1", "push it");
    s.k.kitchn(&["push", &s.id]).ok("the approved push");
    let args = ["pr", "open", s.id.as_str(), "--title", "feat: show euros"];
    s.k.kitchn(&[&args[..], &["--ask"]].concat())
        .ok("the owner asks");
    s.answer("2", "open it");
    on_top(&s);
    has(&s.refused(&args), "take in what was pushed there first");
    assert_eq!(s.k.gh_writes().len(), 0);
}

#[test]
fn a_pull_request_that_never_arrived_needs_a_new_yes_that_says_so() {
    let s = Shop::new();
    let args = ["pr", "open", s.id.as_str(), "--title", "feat: show euros"];
    let ask = [&args[..], &["--ask"]].concat();
    s.k.kitchn(&ask).ok("the owner asks");
    s.answer("1", "open it");
    s.k.hand("gh-refuse", "");
    has(&s.refused(&args), "unknown whether");
    std::fs::remove_file(s.k.fakes().join("gh-refuse")).unwrap_or_else(|e| unreachable!("{e}"));
    // GitHub has none: the used approval does not send a second one.
    has(&s.refused(&args), "no trace of its write");
    assert_eq!(s.k.gh_writes().len(), 0);
    s.k.kitchn(&ask).ok("asked again");
    let text = s.k.questions("shop-sous").remove(1)["text"].to_string();
    has(&text, "An earlier try (Q1) got no answer");
    s.answer("2", "open it");
    s.k.kitchn(&args).ok("the new approval");
    assert_eq!(s.k.gh_writes().len(), 1);
}

/// A kitchen on GitHub with an issue #7, its sous-chef, and a text file.
fn desk() -> (Kitchen, String, String) {
    let k = Kitchen::on_github();
    k.gh_issues(&json!([{"number": 7, "title": "Euro \u{1b}[31mprices", "state": "OPEN"}]));
    std::fs::write(k.fakes().join("labels.json"), r#"["bug", "ui"]"#)
        .unwrap_or_else(|e| unreachable!("{e}"));
    k.start();
    let sous = k.sous()["block"].as_str().unwrap_or_default().to_owned();
    let text = k.root().join("text.md");
    std::fs::write(&text, "It ships on Monday.\n").unwrap_or_else(|e| unreachable!("{e}"));
    (k, sous, text.display().to_string())
}

#[test]
fn a_comment_goes_out_once_word_for_word_after_the_owners_own_yes() {
    let (k, sous, text) = desk();
    let dir = k.repo.display().to_string();
    let args = ["comment", "7", "-C", &dir, "--body-file", &text];
    let ask = [&args[..], &["--ask"]].concat();
    let sous = |args: &[&str]| k.kitchn_under(&sous, &[], &[], args);
    has(&sous(&args).stderr, "with --ask first");
    sous(&ask).ok("the sous-chef asks");
    let q = k.questions("shop-sous").remove(0);
    assert_eq!(q["options"], json!(["post it", "don't"]));
    let said = q["text"].as_str().unwrap_or_default();
    has(said, "Comment on issue #7 in acme/shop as shop-bot?");
    has(said, "The comment:\n\nIt ships on Monday.");
    has(said, "kitchn adds a hidden line with a random id");
    assert!(!said.contains('\u{1b}'), "{said}");
    let relayed = sous(&["answer", "--relayed", "--q", "1", "shop-sous", "post it"]);
    has(&relayed.stderr, "is never relayed");
    k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        "1",
        "shop-sous",
        "post it",
    ])
    .ok("the owner's answer");
    // Another text is another comment.
    std::fs::write(&text, "It ships on Friday.\n").unwrap_or_else(|e| unreachable!("{e}"));
    has(&sous(&args).stderr, "another text on #7");
    assert_eq!(k.gh_writes().len(), 0);
    std::fs::write(&text, "It ships on Monday.\n").unwrap_or_else(|e| unreachable!("{e}"));
    // Another account's login posts nothing, and uses nothing up.
    let hosts = k.account_dir(ACCOUNT).join("hosts.yml");
    std::fs::write(&hosts, "someone").unwrap_or_else(|e| unreachable!("{e}"));
    has(&sous(&args).stderr, "signed in as someone");
    assert_eq!(k.gh_writes().len(), 0);
    std::fs::write(&hosts, ACCOUNT).unwrap_or_else(|e| unreachable!("{e}"));
    sous(&args).ok("the approved comment");
    has(&sous(&args).stderr, "was used already");
    let record = k.kr_home().join("tasks/shop-sous/writes/q1.json");
    let record = crate::harness::read_json(&record);
    let mark = record["mark"].as_str().unwrap_or_default();
    assert!(!mark.is_empty() && !mark.contains("shop"), "{record}");
    let writes = k.gh_writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(
        writes[0]["input"]["body"],
        format!("It ships on Monday.\n\n<!-- kitchn-write {mark} -->")
    );
}

#[test]
fn a_comment_whose_answer_was_lost_is_found_by_its_marker() {
    let (k, _, text) = desk();
    let dir = k.repo.display().to_string();
    let args = ["comment", "7", "-C", &dir, "--body-file", &text];
    k.kitchn(&[&args[..], &["--ask"]].concat())
        .ok("the owner asks");
    k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        "1",
        "shop-sous",
        "post it",
    ])
    .ok("the owner's answer");
    k.hand("gh-lose", "");
    has(&k.kitchn(&args).stderr, "unknown whether");
    std::fs::remove_file(k.fakes().join("gh-lose")).unwrap_or_else(|e| unreachable!("{e}"));
    // Reviews in the fixtures are by "owner": give the comment its account.
    let said = k.fakes().join("reviews.json");
    let text = std::fs::read_to_string(&said).unwrap_or_else(|e| unreachable!("{e}"));
    std::fs::write(
        &said,
        text.replace(r#""login": "owner""#, r#""login": "shop-bot""#),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    has(
        &k.kitchn(&args).ok("the same command").stdout,
        "is there already",
    );
    assert_eq!(k.gh_writes().len(), 1);
}

#[test]
fn a_cook_that_names_a_drafters_task_gets_none_of_its_approval() {
    let s = Shop::new();
    let tasks = s.k.kr_home().join("tasks");
    let mut drafter = crate::harness::read_json(&tasks.join(&s.id).join("meta.json"));
    let block = drafter["block"].as_str().unwrap_or_default().to_owned();
    drafter["id"] = json!("shop-issue-yen");
    drafter["role"] = json!("drafter");
    drafter["block"] = json!(null);
    drafter["window"] = json!(null);
    let dir = tasks.join("shop-issue-yen");
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    std::fs::write(dir.join("meta.json"), drafter.to_string())
        .unwrap_or_else(|e| unreachable!("{e}"));
    let repo = s.k.repo.display().to_string();
    for more in [&["--ask"][..], &[]] {
        let args = [
            &["issue", "new", "-C", &repo, "--title", "Show yen"][..],
            more,
        ]
        .concat();
        let run = s.k.kitchn_from_pane("shop-issue-yen", &block, &args);
        assert_ne!(run.code, Some(0), "{}", run.stdout);
        has(&run.stderr, "only shop-issue-yen itself, from its own tab");
    }
    assert_eq!(s.k.gh_writes().len(), 0);
}

#[test]
fn a_sous_chefs_issue_waits_for_a_yes_and_the_owners_own_does_not() {
    let (k, sous, text) = desk();
    let dir = k.repo.display().to_string();
    let sous = |args: &[&str]| k.kitchn_under(&sous, &[], &[], args);
    let args = [
        "issue",
        "new",
        "-C",
        &dir,
        "--title",
        "Show yen",
        "--body-file",
        &text,
        "--label",
        "ui",
    ];
    let ask = [&args[..], &["--ask"]].concat();
    has(&sous(&args).stderr, "with --ask first");
    let unknown = [&ask[..], &["--label", "yen"]].concat();
    has(&sous(&unknown).stderr, "has no label \"yen\"");
    sous(&ask).ok("the sous-chef asks");
    has(
        &k.questions("shop-sous").remove(0)["text"].to_string(),
        "Title: Show yen\\nLabels: ui",
    );
    let text = k.questions("shop-sous").remove(0)["text"].to_string();
    has(&text, "adds a hidden line");
    k.kitchn(&[
        "answer",
        "--by",
        "owner",
        "--q",
        "1",
        "shop-sous",
        "create it",
    ])
    .ok("the owner's answer");
    let run = sous(&args).ok("the approved issue");
    assert_eq!(
        run.stdout,
        "1001\thttps://github.com/acme/shop/issues/1001\n"
    );
    has(&sous(&args).stderr, "was used already");
    assert_eq!(k.gh_writes().len(), 1);
    // The owner's own command is the approval.
    k.kitchn(&args).ok("the owner's issue");
    assert_eq!(k.gh_writes().len(), 2);
}

#[test]
fn an_agent_without_a_login_reads_an_issue_and_a_pull_requests_threads() {
    let (k, _, _) = desk();
    k.gh_pulls(
        &json!([{"number": 8, "title": "Euros", "body": "Shows euros.", "state": "OPEN",
        "headRefOid": "a".repeat(40), "headRefName": "dana/euro"}]),
    );
    let comments: Vec<_> = (1..=130)
        .map(|n| json!({"id": n.to_string(), "body": format!("comment {n}."), "author": {"login": "dana"}}))
        .collect();
    std::fs::write(
        k.fakes().join("reviews.json"),
        json!({"7": {"comments": comments}}).to_string(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    let threads = json!([{"isResolved": false, "path": "euro.txt", "line": 3,
        "comments": {"nodes": [{"author": {"login": "dana"}, "body": "Round it."}]}}]);
    k.gh_answer(&["graphql"], &threads.to_string());
    let dir = k.repo.display().to_string();
    // A worker, whose own gh is signed in as nobody.
    let nobody = k.root().join("nobody").display().to_string();
    let env = [
        ("KR_TASK", "shop-i7"),
        ("GH_CONFIG_DIR", nobody.as_str()),
        ("GH_TOKEN", ""),
    ];
    let read = |args: &[&str]| k.kitchn_env(&env, args);
    let issue = read(&["issue", "view", "7", "-C", &dir]).ok("the issue");
    has(&issue.stdout, "> Title: Euro [31mprices");
    has(&issue.stdout, "## Comments (100, 30 older not shown)");
    has(&issue.stdout, "> comment 130.");
    has(&issue.stdout, "> comment 31.");
    assert!(!issue.stdout.contains("> comment 30."), "{}", issue.stdout);
    let pull = read(&["pr", "view", "8", "-C", &dir]).ok("the pull request");
    has(&pull.stdout, "Pull request #8 in acme/shop: open");
    has(
        &pull.stdout,
        "### Thread 1\n\n> On: euro.txt:3\n\n#### Comment 1\n\n> By: dana\n>\n> Round it.",
    );
    has(
        &read(&["issue", "view", "9", "-C", &dir]).stderr,
        "Not Found",
    );
    assert_eq!(k.gh_writes().len(), 0);
}

#[test]
fn gitlab_and_azure_devops_refuse_every_command_by_name_before_any_call() {
    let (k, _, text) = desk();
    // A glab that is signed in, for kitchn to know a GitLab by.
    test_exe::write(&k.fakes().join("glab"), "#!/bin/sh\nexit 0\n");
    let dir = k.repo.display().to_string();
    let before = k.gh_calls().len();
    for (origin, host) in [
        ("git@gitlab.com:acme/shop.git", "GitLab"),
        ("https://dev.azure.com/acme/web/_git/shop", "Azure DevOps"),
    ] {
        k.git(&k.repo, &["remote", "set-url", "origin", origin]);
        for (args, name) in [
            (vec!["issue", "view", "7", "-C", &dir], "kitchn issue view"),
            (vec!["pr", "view", "8", "-C", &dir], "kitchn pr view"),
            (
                vec!["comment", "7", "-C", &dir, "--body-file", &text, "--ask"],
                "kitchn comment",
            ),
        ] {
            let run = k.kitchn(&args);
            assert_ne!(run.code, Some(0), "{name}");
            has(&run.stderr, &format!("{name} is not supported on"));
            has(&run.stderr, host);
        }
    }
    assert_eq!(k.gh_calls().len(), before);
}
