use std::path::Path;

use super::*;
use crate::message::Waits;
use crate::outbox::{Key, Sender, Source};
use crate::sous::SousMeta;

const PROMPT: &str = crate::test_rex::PROMPT;
const CARD: &str = include_str!("../../tests/fixtures/screens/claude-announcement.txt");

/// Longer than any test may take: what ends a flush here is its pane.
const LONG: Duration = Duration::from_mins(5);

fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
    r.unwrap_or_else(|e| unreachable!("{e:#}"))
}

/// A house with shop's sous-chef open in `block:1`, its answer to Q1
/// waiting, and a fake `rex` showing `dir/screen`. After `looks` looks at
/// the pane, its screen turns into an empty prompt.
fn house(dir: &Path, screen: &str, looks: Option<u32>) -> (Home, RexCli, TaskId, Key) {
    let home = Home::new(dir.join("home"));
    let sous = Sous::new(&home, "shop");
    ok(sous.save(&SousMeta {
        name: "shop".into(),
        block: BlockId::new("block:1").ok(),
        ..SousMeta::default()
    }));
    crate::test_rex::agent_said(&home, "shop", "block:1");
    let task = ok(crate::sous::task_id("shop"));
    let key = ok(Key::answer(&task, &[1]));
    let from = Sender::Kitchn(Source::Board);
    ok(crate::outbox::queue(
        &home,
        &sous,
        &key,
        &from,
        "Answer from Dana (Q1): yes",
    ));
    let at = |name: &str| dir.join(name).display().to_string();
    ok(std::fs::write(at("screen"), screen));
    ok(std::fs::write(at("prompt"), PROMPT));
    let clears = looks.map_or_else(String::new, |n| {
        format!(
            "[ $(grep -c '^capture' '{}') -gt {n} ] && cp '{}' '{}';",
            at("calls"),
            at("prompt"),
            at("screen")
        )
    });
    let rex = crate::test_rex::script(
        dir,
        &format!(
            "  capture*) {clears} cat '{}'; exit 0 ;;\n{}\n  *) exit 0 ;;",
            at("screen"),
            crate::test_rex::AGENT_RUNNING
        ),
    );
    (home, rex, task, key)
}

fn typed(dir: &Path) -> usize {
    crate::test_rex::calls(dir)
        .matches("Answer from Dana (Q1): yes")
        .count()
}

#[test]
fn what_waits_is_typed_once_the_dialog_over_the_prompt_closes() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, task, key) = house(tmp.path(), CARD, Some(3));
    ok(flush(&home, &rex, &task, LONG));
    assert_eq!(typed(tmp.path()), 1);
    let sous = Sous::new(&home, "shop");
    assert_eq!(ok(crate::outbox::waits_for(&sous, &key)), None);
    assert!(crate::outbox::was_delivered(&sous, &key));
    // Nothing waits any more: a second flush does not look at the pane.
    let calls = crate::test_rex::calls(tmp.path());
    ok(flush(&home, &rex, &task, LONG));
    assert_eq!(crate::test_rex::calls(tmp.path()), calls);
}

#[test]
fn a_dialog_left_open_keeps_the_line_and_says_why() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, task, key) = house(tmp.path(), CARD, None);
    let sous = Sous::new(&home, "shop");
    assert_eq!(
        ok(crate::outbox::waits_for(&sous, &key)),
        Some(Waits::Starting)
    );
    ok(flush(&home, &rex, &task, Duration::ZERO));
    assert_eq!(typed(tmp.path()), 0);
    assert_eq!(
        ok(crate::outbox::waits_for(&sous, &key)),
        Some(Waits::Busy(Busy::Dialog))
    );
}

#[test]
fn a_sous_chef_that_is_off_is_left_alone() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, task, key) = house(tmp.path(), PROMPT, None);
    let sous = Sous::new(&home, "shop");
    ok(std::fs::write(sous.dir().join("off"), ""));
    ok(flush(&home, &rex, &task, LONG));
    assert_eq!(crate::test_rex::calls(tmp.path()), "");
    assert_eq!(
        ok(crate::outbox::waits_for(&sous, &key)),
        Some(Waits::Starting)
    );
}

#[test]
fn a_closed_pane_ends_the_flush() {
    let tmp = ok(tempfile::tempdir());
    let (home, _, task, key) = house(tmp.path(), PROMPT, None);
    let gone = crate::test_rex::script(tmp.path(), "  capture*) exit 3 ;;\n  *) exit 3 ;;");
    ok(flush(&home, &gone, &task, LONG));
    let sous = Sous::new(&home, "shop");
    assert_eq!(
        ok(crate::outbox::waits_for(&sous, &key)),
        Some(Waits::Starting)
    );
}

#[test]
fn a_worker_s_answer_is_typed_too() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, ..) = house(tmp.path(), CARD, Some(3));
    let meta: kitchn_core::TaskMeta = ok(serde_json::from_value(serde_json::json!({
        "id": "shop-c1", "role": "cook", "repo": "acme/shop", "root": "/r/shop",
        "agent": "claude", "block": "block:1",
    })));
    ok(home.save(&meta));
    let line = crate::orders::Line {
        answers: Some(2),
        ..crate::orders::Line::new(crate::orders::Weight::News, "Answer from Dana (Q2): no")
    };
    {
        let held = ok(crate::pane_lock::LineLock::take(&home, &meta.id));
        let given = ok(crate::orders::give(&home, &rex, &held, &meta, line));
        assert_eq!(given, crate::orders::Given::Queued(Busy::Dialog));
    }
    let waits = |n| ok(crate::orders::answer_waits(&home, &meta.id, n));
    assert_eq!(waits(2), Some(Waits::Busy(Busy::Dialog)));
    assert_eq!(waits(1), None, "another question's");
    ok(flush(&home, &rex, &meta.id, LONG));
    assert_eq!(waits(2), None);
    let calls = crate::test_rex::calls(tmp.path());
    assert_eq!(calls.matches("Answer from Dana (Q2): no").count(), 1);
}
