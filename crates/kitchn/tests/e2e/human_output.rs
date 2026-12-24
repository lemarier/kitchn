//! What a person reads: each command's plain output (stdout into a pipe,
//! as scripts and agents get it) against its snapshot in `snapshots/`,
//! and colour only on a terminal without `NO_COLOR`.
//!
//! Snapshots name the kitchen's folder `<root>`, a proposal's id
//! `<proposal>`, a pane `block:<id>`, a commit `<sha>`, a date `<date>` and
//! an age `<age>`, and runs of
//! spaces become two: the ages kitchn prints depend on how long the run took,
//! and so does the padding of their columns (the unit tests pin that).
//! `KITCHN_UPDATE_SNAPSHOTS=1` rewrites them.

use std::fs;
use std::path::PathBuf;

use serde_json::json;

use crate::harness::{Kitchen, Run, wait_for};

/// The written task the scenario cooks.
const TASK: &str = "Show the cart total";

/// `text` with what changes from run to run named.
fn stable(k: &Kitchen, text: &str, proposal: Option<&str>) -> String {
    let mut text = text.replace(&k.root().display().to_string(), "<root>");
    if let Some(p) = proposal {
        text = text.replace(p, "<proposal>");
    }
    text.lines().map(|l| stable_line(l) + "\n").collect()
}

/// A line with each word made stable and runs of spaces after its indent
/// squeezed to two.
fn stable_line(line: &str) -> String {
    let indent = line.len() - line.trim_start().len();
    let words: Vec<String> = line
        .trim_start()
        .split(' ')
        .map(|w| w.split('\t').map(word).collect::<Vec<_>>().join("\t"))
        .collect();
    let body = words.join(" ");
    let parts: Vec<&str> = body
        .split("  ")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    format!("{}{}", " ".repeat(indent), parts.join("  "))
}

/// One word made stable.
fn word(w: &str) -> String {
    // First: `123456d` is a commit, though it reads as an age in days.
    if is_sha(w) {
        "<sha>".to_owned()
    } else if is_age(w) {
        "<age>".to_owned()
    } else if is_date(w) {
        "<date>".to_owned()
    } else if w.starts_with("block:") {
        "block:<id>".to_owned()
    } else {
        w.to_owned()
    }
}

/// `now`, `12m`, `3h`, `2d`.
fn is_age(word: &str) -> bool {
    word == "now"
        || word
            .strip_suffix(['m', 'h', 'd'])
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A commit id: seven or more hex digits, with `+` when its checkout had
/// changes.
fn is_sha(word: &str) -> bool {
    let id = word.strip_suffix('+').unwrap_or(word);
    id.len() >= 7
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A date: `2026-12-18`.
fn is_date(word: &str) -> bool {
    word.len() == 10
        && word.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// Checks `text` against `snapshots/<name>.txt`, or rewrites it.
#[track_caller]
fn snapshot(name: &str, text: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/e2e/snapshots")
        .join(format!("{name}.txt"));
    if std::env::var("KITCHN_UPDATE_SNAPSHOTS").as_deref() == Ok("1") {
        fs::create_dir_all(path.parent().unwrap_or(&path)).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(&path, text).unwrap_or_else(|e| unreachable!("{e}"));
        return;
    }
    let want = fs::read_to_string(&path).unwrap_or_else(|e| {
        unreachable!(
            "{}: {e}; KITCHN_UPDATE_SNAPSHOTS=1 writes it",
            path.display()
        )
    });
    assert_eq!(text, want, "{name}'s output changed (snapshots/{name}.txt)");
}

/// A run's stdout, made stable, after checking it succeeded.
#[track_caller]
fn out(k: &Kitchen, run: Run, what: &str) -> String {
    stable(k, &run.ok(what).stdout, None)
}

/// The issue graph `kitchn next` reads: one ready, one blocked by it, one
/// tracking both.
fn graph() -> String {
    json!({
        "issues": {"nodes": [
            {"number": 3, "title": "Show the cart total in the header", "body": "",
             "labels": {"nodes": []}, "blockedBy": {"nodes": []}, "parent": {"number": 5},
             "subIssues": {"nodes": []}},
            {"number": 4, "title": "Email the receipt", "body": "",
             "labels": {"nodes": []}, "blockedBy": {"nodes": [{"number": 3, "state": "OPEN"}]},
             "parent": {"number": 5}, "subIssues": {"nodes": []}},
            {"number": 5, "title": "Checkout", "body": "",
             "labels": {"nodes": []}, "blockedBy": {"nodes": []}, "parent": null,
             "subIssues": {"nodes": [{"number": 3, "state": "OPEN"}, {"number": 4, "state": "OPEN"}]}}
        ]},
        "pullRequests": {"nodes": []}
    })
    .to_string()
}

#[test]
fn a_commit_id_that_reads_as_days_is_not_an_age() {
    assert_eq!(word("123456d"), "<sha>");
    assert_eq!(word("123456d+"), "<sha>");
    for age in ["now", "12m", "3h", "2d", "99999d"] {
        assert_eq!(word(age), "<age>", "{age}");
    }
}

#[test]
fn each_commands_plain_output_reads_as_its_snapshot() {
    let k = Kitchen::on_github();
    k.gh_issues(&json!([]));
    snapshot("new", &out(&k, k.start(), "kitchn new"));

    k.gh_answer(&["graphql"], &graph());
    snapshot("next", &out(&k, k.kitchn(&["next"]), "kitchn next"));

    k.agents(&json!([{"when": TASK, "do": [{"commit": "cart.txt"}, {"status": "idle"}]}]));
    let cook = k.kitchn(&["cook", TASK]).ok("kitchn cook");
    k.settle();
    let id = cook
        .stdout
        .split('\t')
        .next()
        .unwrap_or_default()
        .to_owned();
    snapshot("cook", &stable(&k, &cook.stdout, None));

    let ask = k.kitchn_as(
        &id,
        &["ask", "Weekdays only?", "--option", "yes", "--option", "no"],
    );
    snapshot("ask", &out(&k, ask, "kitchn ask"));
    // The sous-chef's question is the owner's: it needs you; the cook's
    // question waits on its sous-chef.
    let ask = k.kitchn_as("shop-sous", &["ask", "Push the cart branch?"]);
    snapshot("ask-owner", &out(&k, ask, "kitchn ask (sous-chef)"));
    let status = wait_for("status to show the question", || {
        let run = k.kitchn(&["status"]).ok("kitchn status");
        run.stdout.contains("blocked:question").then_some(run)
    });
    snapshot("status", &stable(&k, &status.stdout, None));

    let answer = k.kitchn_as("shop-sous", &["answer", &id, "weekdays only"]);
    k.kitchn(&["answer", "--by", "owner", "shop-sous", "yes"])
        .ok("kitchn answer (owner)");
    snapshot("answer", &out(&k, answer, "kitchn answer"));

    // The activity and the screen's header; the screen is the fake agent's.
    let peek = out(&k, k.kitchn(&["peek", &id]), "kitchn peek");
    let head = peek
        .split_once("\nSCREEN")
        .map_or(peek.as_str(), |(h, _)| h);
    snapshot("peek", head);

    k.kitchn(&["remember", "Run the cart tests before pushing."])
        .ok("kitchn remember");
    k.kitchn_as(
        &id,
        &["remember", "Carts need a session cookie.", "--role", "cook"],
    )
    .ok("kitchn remember (cook)");
    let list = k.kitchn(&["memory", "list"]).ok("kitchn memory list");
    let id_of = |text: &str| {
        list.stdout
            .lines()
            .find(|l| l.contains(text))
            .and_then(|l| l.split_whitespace().next())
            .unwrap_or_default()
            .to_owned()
    };
    let proposal = id_of("Carts need a session cookie.");
    // A fact's id hashes its date too.
    let fact = id_of("Run the cart tests before pushing.");
    assert_eq!(fact.len(), 6, "{}", list.stdout);
    let shown = list.stdout.replace(&fact, "<fact>");
    snapshot("memory", &stable(&k, &shown, Some(&proposal)));

    snapshot(
        "done",
        &out(
            &k,
            k.kitchn(&["done", &id, "settled by hand"]),
            "kitchn done",
        ),
    );
    snapshot(
        "dishwash",
        &out(&k, k.kitchn(&["dishwash"]), "kitchn dishwash"),
    );
    snapshot("usage", &out(&k, k.kitchn(&["usage"]), "kitchn usage"));
    snapshot(
        "status-empty",
        &out(&k, Kitchen::new().kitchn(&["status"]), "kitchn status"),
    );
}

#[test]
fn commit_ids_of_any_hex_are_made_stable() {
    assert!(is_sha("6512751"));
    assert!(is_sha("c0ffee1+"));
    assert!(is_sha("0929e55f682bde14d050304c7c0b7242b098f729"));
    assert!(!is_sha("abc12"));
    assert!(!is_sha("cooking"));
}

#[test]
fn colour_shows_only_on_a_terminal_without_no_color() {
    let k = Kitchen::new();
    let piped = k.kitchn(&["status"]).ok("kitchn status").stdout;
    let terminal = k.kitchn_on_terminal(&["status"], &[]);
    let no_color = k.kitchn_on_terminal(&["status"], &[("NO_COLOR", "1")]);
    assert!(
        terminal.contains('\x1b'),
        "no colour on a terminal: {terminal:?}"
    );
    assert!(!piped.contains('\x1b'), "colour in a pipe: {piped:?}");
    assert!(
        !no_color.contains('\x1b'),
        "colour with NO_COLOR: {no_color:?}"
    );
    // The words are the same everywhere.
    assert_eq!(no_color, piped);
    assert_eq!(piped, "Nothing open.\nnext: kitchn cook \"<task>\"\n");
}

#[test]
fn an_error_is_one_line_with_its_exit_code() {
    let k = Kitchen::new();
    for args in [
        &["status", "shop-none"][..],
        &["status", "shop-none", "--verbose"],
    ] {
        let run = k.kitchn(args);
        assert_eq!(run.code, Some(2), "{args:?}: {}", run.stderr);
        assert_eq!(
            run.stderr, "kitchn: loading task shop-none: no task shop-none\n",
            "{args:?}"
        );
    }
}
