use std::path::Path;

use super::*;

const PROMPT: &str = crate::test_rex::PROMPT;
const CARD: &str = include_str!("../../tests/fixtures/screens/claude-announcement.txt");

fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
    r.unwrap_or_else(|e| unreachable!("{e:#}"))
}

/// A house with the open cook `acme-c1` in `block:1`, marked done, and a
/// fake `rex` showing `dir/screen`; `cases` come first.
fn house(dir: &Path, screen: &str, cases: &str) -> (Home, RexCli, TaskMeta) {
    let home = Home::new(dir.join("home"));
    let meta: TaskMeta = ok(serde_json::from_value(serde_json::json!({
        "id": "acme-c1", "role": "cook", "repo": "acme/app", "root": "/r/app",
        "agent": "claude", "block": "block:1",
        "done": {"at": "2026-12-01T00:00:00Z", "why": "finished"}
    })));
    ok(home.save(&meta));
    show(dir, screen);
    let rex = crate::test_rex::script(
        dir,
        &format!(
            "{cases}\n  capture*) cat '{}'; exit 0 ;;\n  *) exit 0 ;;",
            dir.join("screen").display()
        ),
    );
    (home, rex, meta)
}

fn show(dir: &Path, screen: &str) {
    ok(fs::write(dir.join("screen"), screen));
}

/// The lines typed.
fn typed(dir: &Path) -> Vec<String> {
    crate::test_rex::calls(dir)
        .lines()
        .filter_map(|l| l.strip_prefix("send -s block:1 -b block:1 "))
        .map(str::to_owned)
        .collect()
}

fn tell(home: &Home, rex: &RexCli, meta: &TaskMeta, weight: Weight, text: &str) -> Result<Given> {
    let held = ok(home.lock());
    give(home, rex, &held, meta, Line::new(weight, text))
}

fn texts(home: &Home, meta: &TaskMeta) -> Vec<String> {
    ok(waiting(home, &meta.id))
        .into_iter()
        .map(|w| w.line.text)
        .collect()
}

#[test]
fn an_order_at_an_empty_prompt_is_typed_and_not_kept() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, meta) = house(tmp.path(), PROMPT, "");
    let given = ok(tell(&home, &rex, &meta, Weight::Order, "rebase"));
    assert!(matches!(given, Given::Typed { .. }), "{given:?}");
    assert_eq!(typed(tmp.path()), ["rebase"]);
    assert!(!path(&home, &meta.id).exists());
    assert!(ok(home.load(&meta.id)).done.is_none());
}

#[test]
fn news_leaves_the_tasks_state_as_it_is() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, meta) = house(tmp.path(), PROMPT, "");
    let given = ok(tell(&home, &rex, &meta, Weight::News, "landed"));
    assert!(matches!(given, Given::Typed { .. }));
    let now = ok(home.load(&meta.id));
    assert!(now.done.is_some());
    assert_eq!(now.extra_str(kitchn_core::ORDER_AT), None);
}

#[test]
fn orders_into_a_dialog_wait_and_are_typed_in_order_once_it_closes() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, meta) = house(tmp.path(), CARD, "");
    for text in ["first", "second"] {
        assert_eq!(
            ok(tell(&home, &rex, &meta, Weight::Order, text)),
            Given::Queued(Busy::Dialog)
        );
    }
    assert!(typed(tmp.path()).is_empty());
    assert_eq!(texts(&home, &meta), ["first", "second"]);
    // The next order goes behind them.
    show(tmp.path(), PROMPT);
    let given = ok(tell(&home, &rex, &meta, Weight::Order, "third"));
    assert!(matches!(given, Given::Typed { .. }), "{given:?}");
    assert_eq!(typed(tmp.path()), ["first", "second", "third"]);
    assert!(texts(&home, &meta).is_empty());
}

#[test]
fn the_sweep_types_what_waits_once() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, meta) = house(tmp.path(), CARD, "");
    let _ = ok(tell(&home, &rex, &meta, Weight::Order, "rebase"));
    ok(sweep(&home, &rex));
    assert!(typed(tmp.path()).is_empty(), "the card is still there");
    show(tmp.path(), PROMPT);
    ok(sweep(&home, &rex));
    ok(sweep(&home, &rex));
    assert_eq!(typed(tmp.path()), ["rebase"]);
}

#[test]
fn a_refused_order_is_an_error_and_not_kept_a_waiting_one_stays() {
    let tmp = ok(tempfile::tempdir());
    let refuse = "  'send -s'*) exit 1 ;;";
    let (home, rex, meta) = house(tmp.path(), PROMPT, refuse);
    assert!(tell(&home, &rex, &meta, Weight::Order, "rebase").is_err());
    assert!(texts(&home, &meta).is_empty());
    assert!(ok(home.load(&meta.id)).done.is_some(), "nothing new to do");
    show(tmp.path(), CARD);
    let _ = ok(tell(&home, &rex, &meta, Weight::Order, "rebase"));
    show(tmp.path(), PROMPT);
    let held = ok(home.lock());
    assert!(drain(&home, &rex, &held, &meta).is_err());
    let left = ok(waiting(&home, &meta.id));
    assert_eq!(left.iter().map(|w| w.typing).collect::<Vec<_>>(), [false]);
}

#[test]
fn a_line_kitchn_stopped_on_while_typing_is_never_typed_again() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, meta) = house(tmp.path(), PROMPT, "");
    let line = |text: &str, typing| Waiting {
        line: Line::new(Weight::Order, text),
        typing,
        busy: None,
    };
    ok(save(
        &home,
        &meta.id,
        &[line("cut off", true), line("next", false)],
    ));
    let held = ok(home.lock());
    let done = ok(drain(&home, &rex, &held, &meta));
    assert_eq!((done.typed, done.busy), (1, None));
    assert_eq!(typed(tmp.path()), ["next"]);
}

#[test]
fn a_waiting_order_keeps_no_secret_on_disk() {
    let tmp = ok(tempfile::tempdir());
    let (home, rex, meta) = house(tmp.path(), CARD, "");
    let secret = ["ghp", &"a1".repeat(16)].join("_");
    let _ = ok(tell(
        &home,
        &rex,
        &meta,
        Weight::Order,
        &format!("use token={secret}"),
    ));
    assert_eq!(texts(&home, &meta), ["use token=[redacted]"]);
}

#[test]
fn a_turn_counts_only_at_or_after_the_line() {
    let tmp = ok(tempfile::tempdir());
    let (home, _, meta) = house(tmp.path(), PROMPT, "");
    let since = "2026-12-22T10:00:00.500Z";
    assert_eq!(turn_after(&home, &meta.id, since), Turn::Unrecorded);
    let prompted = |at: &str| {
        let dir = home.task_dir(&meta.id);
        ok(fs::create_dir_all(&dir));
        ok(fs::write(dir.join("prompt.at"), at));
        turn_after(&home, &meta.id, since)
    };
    assert_eq!(prompted("2026-12-22T10:00:00.700Z"), Turn::Started);
    assert_eq!(prompted("2026-12-22T10:00:00.400Z"), Turn::NotStarted);
}

#[test]
fn a_message_is_read_only_by_a_turn_that_starts_after_it_was_typed() {
    use crate::message::{Party, send};
    let tmp = ok(tempfile::tempdir());
    let (home, rex, meta) = house(tmp.path(), PROMPT, "");
    let turn = |at: &str| {
        let dir = home.task_dir(&meta.id);
        ok(fs::create_dir_all(&dir));
        ok(fs::write(dir.join("prompt.at"), at));
        crate::message::turn_started(&home, &meta.id, at);
    };
    let record = |id: &MessageId| -> serde_json::Value {
        let path = home.root().join("messages").join(format!("{id}.json"));
        ok(serde_json::from_str(&ok(fs::read_to_string(path))))
    };
    // An order went first, its agent's very first line, and its turn has not
    // started yet.
    let given = ok(tell(&home, &rex, &meta, Weight::Order, "first"));
    assert!(matches!(given, Given::Typed { .. }), "{given:?}");
    let to = Party::Task {
        task: meta.id.clone(),
    };
    let sent = ok(send(&home, &rex, Party::Owner, &to, "a note", None));
    assert_eq!(
        sent.reason,
        Some(crate::message::Waits::Busy(Busy::Untaken))
    );
    // That turn starts: the message still waits, so it is not read.
    turn(&kitchn_core::now_utc_millis());
    assert!(record(&sent.id)["readAt"].is_null());
    std::thread::sleep(Duration::from_millis(5));
    ok(sweep(&home, &rex));
    let message = record(&sent.id);
    assert!(message["deliveredAt"].is_string(), "{message}");
    assert!(message["readAt"].is_null(), "{message}");
    std::thread::sleep(Duration::from_millis(5));
    turn(&kitchn_core::now_utc_millis());
    assert!(record(&sent.id)["readAt"].is_string());
}

#[test]
fn a_message_kitchn_stopped_on_while_typing_is_uncertain() {
    use crate::message::{Party, State, listed_state, send};
    let tmp = ok(tempfile::tempdir());
    let d = tmp.path().display().to_string();
    // The ledger as a kitchn that stops at the Enter leaves it.
    let (home, rex, meta) = house(
        tmp.path(),
        PROMPT,
        &format!("  *' enter') cp -R '{d}/home/messages' '{d}/stopped'; exit 0 ;;"),
    );
    let to = Party::Task {
        task: meta.id.clone(),
    };
    let sent = ok(send(&home, &rex, Party::Owner, &to, "a note", None));
    assert_eq!(sent.state, State::Delivered);
    assert_eq!(ok(listed_state(&home, &sent.id)), Some(State::Delivered));
    let stopped = Home::new(tmp.path().join("after"));
    ok(fs::create_dir_all(stopped.root()));
    ok(fs::rename(
        tmp.path().join("stopped"),
        stopped.root().join("messages"),
    ));
    assert_eq!(ok(listed_state(&stopped, &sent.id)), Some(State::Uncertain));
    // Not typed at all: queued, nothing uncertain.
    show(tmp.path(), CARD);
    let kept = ok(send(&home, &rex, Party::Owner, &to, "another", None));
    assert_eq!(ok(listed_state(&home, &kept.id)), Some(State::Queued));
}

/// A fake agent whose prompt shows the line typed until an Enter takes it,
/// which it does only once `dir/takes` exists.
fn stubborn(dir: &Path, text: &str) -> String {
    let d = dir.display();
    let draft = PROMPT.replace("❯\u{a0}\n", &format!("❯\u{a0}{text}\n"));
    ok(fs::write(dir.join("draft"), draft));
    ok(fs::write(dir.join("prompt"), PROMPT));
    format!(
        "  'send -s'*) cp '{d}/draft' '{d}/screen'; exit 0 ;;\n  *' enter') [ -e '{d}/takes' ] && cp '{d}/prompt' '{d}/screen'; exit 0 ;;"
    )
}

#[test]
fn a_waiting_line_left_unsent_is_sent_or_counted_never_typed_twice() {
    for by_hand in [true, false] {
        let tmp = ok(tempfile::tempdir());
        let cases = stubborn(tmp.path(), "rebase");
        let (home, rex, meta) = house(tmp.path(), CARD, &cases);
        let _ = ok(tell(&home, &rex, &meta, Weight::Order, "rebase"));
        show(tmp.path(), PROMPT);
        let held = ok(home.lock());
        let Err(e) = drain(&home, &rex, &held, &meta) else {
            unreachable!("a line left in the prompt is not typed");
        };
        assert!(
            e.downcast_ref::<crate::screen::NotSent>().is_some(),
            "{e:#}"
        );
        assert_eq!(texts(&home, &meta), ["rebase"], "kept until settled");
        if by_hand {
            // Someone sends the draft: the next drain counts it.
            show(tmp.path(), PROMPT);
        } else {
            // Still in the prompt, and now the agent takes an Enter.
            ok(fs::write(tmp.path().join("takes"), ""));
        }
        let done = ok(drain(&home, &rex, &held, &meta));
        assert_eq!(done.typed, 1);
        assert_eq!(typed(tmp.path()), ["rebase"], "typed once");
        assert!(texts(&home, &meta).is_empty());
    }
}
