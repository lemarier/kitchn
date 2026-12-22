use super::*;
use crate::sous::SousMeta;
use kitchn_core::{Asking, TaskMeta};

const STARTED: &str = "2026-12-20T10:00:00.000Z";
const ENDED: &str = "2026-12-20T10:01:00.000Z";
const READ: &str = "2026-12-20T10:00:59.000Z";
/// Five minutes after [`ENDED`].
const LATER: &str = "2026-12-20T10:06:00.000Z";

fn ok<T, E: Into<anyhow::Error>>(r: std::result::Result<T, E>) -> T {
    r.unwrap_or_else(|e| unreachable!("{:#}", e.into()))
}

fn nanos(at: &str) -> u128 {
    unix_nanos_from_utc(at).unwrap_or_else(|| unreachable!("{at}"))
}

fn filled(percent: f64, at: &str) -> SousContext {
    SousContext {
        tokens: Some(250_000),
        size: Some(1_000_000),
        percent: Some(percent),
        at: Some(at.into()),
    }
}

/// A sous-chef past the threshold whose turn is long over.
fn due(context: &SousContext) -> Look<'_> {
    Look {
        threshold: 60,
        context: Some(context),
        prompt_at: Some(STARTED),
        turn_at: Some(ENDED),
        asked_at: None,
        now: nanos(LATER),
    }
}

#[test]
fn a_quiet_sous_chef_at_the_threshold_is_due_and_one_under_it_is_not() {
    assert_eq!(decide(&due(&filled(60.0, READ))), None);
    assert_eq!(
        decide(&due(&filled(59.9, READ))),
        Some(Wait::Small {
            share: 59.9,
            threshold: 60
        })
    );
}

#[test]
fn a_context_not_read_since_the_turn_started_is_unknown() {
    let old = filled(90.0, "2026-12-20T09:59:59.999Z");
    assert_eq!(decide(&due(&old)), Some(Wait::Unread));
    let undated = SousContext {
        at: None,
        ..filled(90.0, READ)
    };
    assert_eq!(decide(&due(&undated)), Some(Wait::Unread));
    let c = filled(90.0, READ);
    let none = Look {
        context: None,
        ..due(&c)
    };
    assert_eq!(decide(&none), Some(Wait::Unread));
}

#[test]
fn never_in_a_turn_nor_right_after_one() {
    let c = filled(90.0, READ);
    let running = Look {
        turn_at: Some("2026-12-20T09:00:00.000Z"),
        ..due(&c)
    };
    assert_eq!(decide(&running), Some(Wait::MidTurn));
    for (prompt_at, turn_at) in [
        (None, Some(ENDED)),
        (Some(STARTED), None),
        (Some(STARTED), Some("soon")),
    ] {
        let unknown = Look {
            prompt_at,
            turn_at,
            ..due(&c)
        };
        assert_eq!(decide(&unknown), Some(Wait::MidTurn));
    }
    let just = |now| Look {
        now: nanos(now),
        ..due(&c)
    };
    assert_eq!(
        decide(&just("2026-12-20T10:02:59.999Z")),
        Some(Wait::JustEnded)
    );
    assert_eq!(decide(&just("2026-12-20T10:03:00.000Z")), None);
}

#[test]
fn asked_once_until_another_turn_and_half_an_hour() {
    let c = filled(90.0, READ);
    let asked = |asked_at, now| {
        decide(&Look {
            asked_at: Some(asked_at),
            now: nanos(now),
            ..due(&c)
        })
    };
    // No turn since, however long ago.
    assert_eq!(asked(LATER, "2026-12-21T10:00:00.000Z"), Some(Wait::Asked));
    // A turn since, but too soon.
    let before = "2026-12-20T09:59:00.000Z";
    assert_eq!(asked(before, LATER), Some(Wait::Asked));
    assert_eq!(asked(before, "2026-12-20T10:29:00.000Z"), None);
    assert_eq!(asked("garbage", LATER), Some(Wait::Asked));
}

/// A `program_status` arm reporting `state`.
fn status(state: &str) -> String {
    format!("  *program_status) echo '{{\"records\":[{{\"state\":\"{state}\"}}]}}'; exit 0 ;;")
}

#[test]
fn only_a_pane_at_rest_with_an_empty_prompt_is_free() {
    let tmp = ok(tempfile::tempdir());
    let block = ok(BlockId::new("block:1"));
    let waits = |arms: &str| {
        ok(pane_waits(
            &crate::test_rex::script(tmp.path(), arms),
            &block,
        ))
    };
    assert_eq!(waits(&status("idle")), None);
    assert_eq!(waits(&status("done")), None);
    // Its prompt shows during a turn too.
    for state in ["working", "blocked", "error", "new-state"] {
        assert_eq!(waits(&status(state)), Some(Wait::Working(state.to_owned())));
    }
    let covered = |screen: &str| format!("{}\n{screen}", status("idle"));
    assert_eq!(
        waits(&covered(&crate::test_rex::unsent("wait, also"))),
        Some(Wait::Pane(Busy::Draft))
    );
    let card = include_str!("../../tests/fixtures/screens/claude-announcement.txt");
    let card = format!("  capture*) cat <<'CARD'\n{card}\nCARD\nexit 0 ;;");
    assert_eq!(waits(&covered(&card)), Some(Wait::Pane(Busy::Dialog)));
    assert_eq!(
        waits(&covered("  capture*) echo '$'; exit 0 ;;")),
        Some(Wait::Pane(Busy::NoPrompt))
    );
}

/// A house with a quiet `shop` sous-chef in block:1 whose context is 75%
/// full, and its open cook `shop-c1` with a pull request.
fn house(dir: &Path) -> Home {
    let home = Home::new(dir.join("home"));
    let sous = Sous::new(&home, "shop");
    ok(sous.save(&SousMeta {
        name: "shop".into(),
        root: "/r/shop".into(),
        block: BlockId::new("block:1").ok(),
        ..SousMeta::default()
    }));
    ok(fs::write(
        sous.journal(),
        "# Journal\n\n- ship the label first\n",
    ));
    ok(fs::write(
        sous.dir().join("context.json"),
        ok(serde_json::to_string(&filled(75.0, READ))),
    ));
    let own = home.task_dir(&id());
    ok(fs::create_dir_all(&own));
    ok(fs::write(own.join("prompt.at"), STARTED));
    let turn = serde_json::json!({ "at": ENDED, "message": "Done." });
    ok(fs::write(own.join("turn.json"), turn.to_string()));
    let cook: TaskMeta = ok(serde_json::from_value(serde_json::json!({
        "id": "shop-c1", "role": "cook", "repo": "acme/shop", "root": "/r/shop",
        "agent": "claude", "branch": "dana/price", "issue": 7, "pr": 12
    })));
    ok(home.save(&cook));
    let project = home.root().join("projects").join("shop");
    ok(fs::create_dir_all(&project));
    let todos = serde_json::json!({ "next": 2, "todos": [{
        "id": 1, "text": "renew the domain", "addedAt": STARTED, "addedBy": "owner"
    }]});
    ok(fs::write(project.join("todos.json"), todos.to_string()));
    crate::test_rex::agent_said(&home, "shop", "block:1");
    home
}

fn id() -> TaskId {
    ok(crate::sous::task_id("shop"))
}

/// A Rex with the sous-chef at rest in its pane; `first` arms win.
fn rex(dir: &Path, first: &str) -> RexCli {
    crate::test_rex::script(
        dir,
        &format!(
            "{first}\n{}\n{}\n  send*) exit 0 ;;",
            crate::test_rex::AGENT_RUNNING,
            status("idle")
        ),
    )
}

/// The lines typed into the pane.
fn typed(dir: &Path) -> Vec<String> {
    crate::test_rex::calls(dir)
        .lines()
        .filter(|c| c.starts_with("send -s"))
        .map(str::to_owned)
        .collect()
}

/// The events the board's System view shows.
fn feed(home: &Home) -> String {
    crate::watch::recent_events(home, 20).join("\n")
}

#[test]
fn a_due_sous_chef_is_asked_once_with_kitchns_facts() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let rex = rex(tmp.path(), "");
    let sous = Sous::new(&home, "shop");
    assert_eq!(ok(compact(&home, &rex, &sous, 60)), None);
    let lines = typed(tmp.path());
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = lines.first().cloned().unwrap_or_default();
    assert!(line.contains(" /compact Keep "), "{line}");
    assert!(
        line.contains("open task: shop-c1 (cook, #7, dana/price, PR #12)"),
        "{line}"
    );
    assert!(line.contains("journal: ship the label first"), "{line}");
    assert!(
        line.contains("to-do: #1 for the owner: renew the domain"),
        "{line}"
    );
    assert!(!line.contains("# Journal"), "no headings: {line}");
    let request = ok(Request::load(&sous)).unwrap_or_else(|| unreachable!());
    assert_eq!(request.context.percent, Some(75.0));
    assert_eq!(request.done_at, None);
    assert!(
        feed(&home).contains("quiet with its context 75% full, 250k tokens: asked claude"),
        "{}",
        feed(&home)
    );
    // The next minute: no turn since, nothing typed.
    assert_eq!(ok(compact(&home, &rex, &sous, 60)), Some(Wait::Asked));
    assert_eq!(typed(tmp.path()).len(), 1);
}

#[test]
fn nothing_is_typed_or_recorded_while_it_has_to_wait() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let sous = Sous::new(&home, "shop");
    let quiet = rex(tmp.path(), "");
    assert!(matches!(
        ok(compact(&home, &quiet, &sous, 80)),
        Some(Wait::Small { .. })
    ));
    // A line waiting to be delivered goes first.
    let from = crate::outbox::Sender::Kitchn(crate::outbox::Source::Heartbeat);
    let key = crate::outbox::Key::line();
    ok(crate::outbox::queue(&home, &sous, &key, &from, "news"));
    assert_eq!(ok(compact(&home, &quiet, &sous, 60)), Some(Wait::Lines(1)));
    ok(fs::remove_dir_all(sous.dir().join("outbox")));
    // Another kitchn at work on it.
    let lock = ok(SousLock::take(&sous.dir(), Duration::ZERO));
    assert_eq!(ok(compact(&home, &quiet, &sous, 60)), Some(Wait::Held));
    drop(lock);
    // Its agent working, then a pane kitchn cannot tell is its agent's.
    let working = rex(tmp.path(), &status("working"));
    assert_eq!(
        ok(compact(&home, &working, &sous, 60)),
        Some(Wait::Working("working".into()))
    );
    let other = rex(
        tmp.path(),
        "  'block call'*process) echo '{\"foreground\":{\"pid\":9,\"name\":\"vim\"}}'; exit 0 ;;",
    );
    assert_eq!(
        ok(compact(&home, &other, &sous, 60)),
        Some(Wait::Pane(Busy::Closed))
    );
    ok(fs::write(sous.dir().join("off"), ""));
    assert_eq!(ok(compact(&home, &quiet, &sous, 60)), Some(Wait::Off));
    assert_eq!(typed(tmp.path()), Vec::<String>::new());
    assert_eq!(ok(Request::load(&sous)), None);
}

#[test]
fn a_line_rex_refused_is_reported_and_not_typed_again() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let sous = Sous::new(&home, "shop");
    // The text goes in, its Enter does not.
    let refusing = rex(tmp.path(), "  send-key*enter) exit 1 ;;");
    let err = compact(&home, &refusing, &sous, 60)
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
    assert!(err.contains("it may stand unsent in the prompt"), "{err}");
    let again = rex(tmp.path(), "");
    assert_eq!(ok(compact(&home, &again, &sous, 60)), Some(Wait::Asked));
    assert_eq!(typed(tmp.path()).len(), 1);
}

#[test]
fn a_line_that_was_not_typed_leaves_the_request_before_it() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let sous = Sous::new(&home, "shop");
    // A line entered just before, whose turn has not started.
    let block = ok(BlockId::new("block:1"));
    let pane = ok(crate::pane_lock::PaneLock::take(&home, &block))
        .unwrap_or_else(|| unreachable!("the pane is free"));
    pane.entered(LATER);
    drop(pane);
    let quiet = rex(tmp.path(), "");
    let waits = || ok(compact(&home, &quiet, &sous, 60));
    assert_eq!(waits(), Some(Wait::Pane(Busy::Untaken)));
    assert_eq!(ok(Request::load(&sous)), None);
    let before = Request {
        asked_at: "2026-12-20T09:00:00.000Z".into(),
        context: filled(70.0, READ),
        done_at: Some("2026-12-20T09:01:00.000Z".into()),
    };
    ok(before.save(&sous));
    assert_eq!(waits(), Some(Wait::Pane(Busy::Untaken)));
    assert_eq!(ok(Request::load(&sous)), Some(before));
    assert_eq!(typed(tmp.path()), Vec::<String>::new());
}

#[test]
fn records_that_do_not_read_stop_it_before_anything_is_typed() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let sous = Sous::new(&home, "shop");
    let rex = rex(tmp.path(), "");
    ok(fs::write(Request::path(&sous), "{not json"));
    assert!(
        compact(&home, &rex, &sous, 60).is_err(),
        "a damaged request"
    );
    ok(fs::remove_file(Request::path(&sous)));
    let bad = home.root().join("tasks").join("shop-c2");
    ok(fs::create_dir_all(&bad));
    ok(fs::write(bad.join("meta.json"), "{not json"));
    assert!(compact(&home, &rex, &sous, 60).is_err(), "an unread task");
    assert_eq!(typed(tmp.path()), Vec::<String>::new());
    assert_eq!(ok(Request::load(&sous)), None);
}

/// Asks question `text` as the cook, unanswered.
fn asked(home: &Home, text: &str) {
    ok(kitchn_core::record_question(
        home,
        &ok(TaskId::new("shop-c1")),
        Asking::text(text),
        STARTED,
    ));
}

#[test]
fn the_instructions_are_one_short_line_that_a_terminal_takes_as_typed() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let sous = Sous::new(&home, "shop");
    asked(&home, "Round\u{1b}[2J or\nfloor?");
    for n in 0..30 {
        asked(&home, &format!("Question {n} {}", "é".repeat(200)));
    }
    let record = ok(Record::read(&home, &sous, "shop"));
    let line = command(Agent::Claude, &record, Path::new("/h/compact-handoff.md"));
    assert!(line.chars().count() <= COMMAND_CHARS, "{}", line.len());
    assert!(!line.contains(char::is_control), "{line:?}");
    assert!(line.contains("waits for an answer: shop-c1 Q1: Round [2J or floor?"));
    assert!(line.contains("PR #12"), "each section gets a turn: {line}");
    assert!(line.ends_with("also in /h/compact-handoff.md"), "{line}");
    // A path that would take the facts' room is left out.
    let long = PathBuf::from(format!("/{}", "d".repeat(600)));
    let line = command(Agent::Claude, &record, &long);
    assert!(line.chars().count() <= COMMAND_CHARS);
    assert!(line.contains("PR #12") && line.ends_with("follows the summary"));
    assert_eq!(command(Agent::Codex, &record, &long), "/compact");
}

#[test]
fn the_hook_hands_over_the_record_once_after_a_requested_compaction() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let sous = Sous::new(&home, "shop");
    // One kitchn did not ask for, and a worker's, are left alone.
    assert_eq!(compacted(&home, &id()), None);
    assert_eq!(compacted(&home, &ok(TaskId::new("shop-c1"))), None);
    let request = Request {
        asked_at: STARTED.into(),
        context: filled(75.0, READ),
        done_at: None,
    };
    ok(request.save(&sous));
    for n in 0..60 {
        asked(&home, &format!("Question {n} {}", "x".repeat(200)));
    }
    let many = "- a long note of the day, to fill the journal\n".repeat(400);
    ok(fs::write(sous.journal(), many));
    ok(fs::write(sous.dir().join("handoff.md"), "y".repeat(9000)));
    let text = compacted(&home, &id()).unwrap_or_default();
    assert!(text.chars().count() < 10_000, "{}", text.chars().count());
    assert!(text.contains("- shop-c1 (cook, #7, dana/price, PR #12)"));
    assert!(
        text.contains("- shop-c1 Q1: Question 0"),
        "the oldest first"
    );
    assert!(text.contains("(cut: the file has all of it)"));
    let whole = ok(fs::read_to_string(sous.dir().join(HANDOFF)));
    assert!(whole.contains("Q60: Question 59"), "the file is not cut");
    assert!(
        feed(&home).contains("was compacted (it was 75% full, 250k tokens), with kitchn's record"),
        "{}",
        feed(&home)
    );
    assert_eq!(compacted(&home, &id()), None, "once");
}

#[test]
fn a_record_the_hook_cannot_read_is_said_to_both() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let sous = Sous::new(&home, "shop");
    let request = Request {
        asked_at: STARTED.into(),
        context: filled(75.0, READ),
        done_at: None,
    };
    ok(request.save(&sous));
    ok(fs::write(sous.journal(), [0xff, 0xfe]));
    let text = compacted(&home, &id()).unwrap_or_default();
    assert!(text.contains("could not read its records"), "{text}");
    assert!(feed(&home).contains("without kitchn's record"));
}

#[test]
fn a_damaged_request_is_said_and_the_record_handed_over() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let sous = Sous::new(&home, "shop");
    ok(fs::write(Request::path(&sous), "{not json"));
    let text = compacted(&home, &id()).unwrap_or_default();
    assert!(text.contains("- shop-c1 (cook, #7, dana/price, PR #12)"));
    let feed = feed(&home);
    assert!(
        feed.contains("warn shop sous-chef: its request to compact cannot be read"),
        "{feed}"
    );
    assert!(
        feed.contains("was compacted (it was of unknown size)"),
        "{feed}"
    );
    // Its place is taken by one that reads: the next compaction is asked for.
    let request = ok(Request::load(&sous)).unwrap_or_else(|| unreachable!());
    assert!(request.done_at.is_some());
    assert_eq!(compacted(&home, &id()), None, "once");
}

#[test]
fn a_sous_chef_acts_on_its_own_project_only() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    // Another project whose sous-chef would fail loudly if it were touched.
    let mill = Sous::new(&home, "mill");
    ok(mill.save(&SousMeta {
        name: "mill".into(),
        root: "/r/mill".into(),
        ..SousMeta::default()
    }));
    let rex = rex(tmp.path(), "");
    // Asked by mill: shop is due, and is left alone.
    ok(run_as(&home, &rex, Some("mill-sous"), true));
    assert_eq!(typed(tmp.path()), Vec::<String>::new());
    assert_eq!(ok(Request::load(&Sous::new(&home, "shop"))), None);
    assert_eq!(feed(&home), "");
    // Asked by shop itself: done.
    ok(run_as(&home, &rex, Some("shop-sous"), true));
    assert_eq!(typed(tmp.path()).len(), 1);
}

#[test]
fn the_owner_and_the_watcher_act_on_every_project_and_a_worker_on_none() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path());
    let of = |task| Scope::of(&home, task);
    assert_eq!(ok(of(None)), Scope::House);
    assert!(Scope::House.holds("mill"));
    let own = ok(of(Some("shop-sous")));
    assert!(own.holds("shop") && !own.holds("mill"));
    assert!(of(Some("shop-c1")).is_err());
    assert!(of(Some("no-such-task")).is_err());
}
