use std::fs;
use std::path::Path;

use kitchn_core::BlockId;

use super::*;
use crate::sous::SousMeta;
use crate::todo::TodoId;

const STARTED: &str = "2026-12-20T10:00:00.000Z";
const ENDED: &str = "2026-12-20T10:01:00.000Z";

fn ok<T, E: Into<anyhow::Error>>(r: std::result::Result<T, E>) -> T {
    r.unwrap_or_else(|e| unreachable!("{:#}", e.into()))
}

/// A house whose `shop` sous-chef in block:1 is at rest, with these to-dos:
/// number, whose, due.
fn house(dir: &Path, todos: &[(u32, &str, Option<&str>)]) -> Home {
    let home = Home::new(dir.join("home"));
    ok(Sous::new(&home, "shop").save(&SousMeta {
        name: "shop".into(),
        root: "/r/shop".into(),
        block: BlockId::new("block:1").ok(),
        ..SousMeta::default()
    }));
    turn(&home, STARTED, ENDED);
    let project = home.root().join("projects").join("shop");
    ok(fs::create_dir_all(&project));
    let todos: Vec<_> = todos
        .iter()
        .map(|(id, side, due)| {
            serde_json::json!({
                "id": id, "for": side, "text": format!("thing {id}"), "due": due,
                "addedAt": STARTED, "addedBy": side,
            })
        })
        .collect();
    let book = serde_json::json!({ "next": 9, "todos": todos });
    ok(fs::write(project.join("todos.json"), book.to_string()));
    crate::test_rex::agent_said(&home, "shop", "block:1");
    home
}

/// The sous-chef's latest turn.
fn turn(home: &Home, started: &str, ended: &str) {
    let own = home.task_dir(&ok(crate::sous::task_id("shop")));
    ok(fs::create_dir_all(&own));
    ok(fs::write(own.join("prompt.at"), started));
    let turn = serde_json::json!({ "at": ended, "message": "Done." });
    ok(fs::write(own.join("turn.json"), turn.to_string()));
}

/// A Rex with the sous-chef's agent `state` in its pane.
fn rex(dir: &Path, state: &str) -> RexCli {
    crate::test_rex::script(
        dir,
        &format!(
            "{}\n  *program_status) echo '{{\"records\":[{{\"state\":\"{state}\"}}]}}'; exit 0 ;;\n  send*) exit 0 ;;",
            crate::test_rex::AGENT_RUNNING,
        ),
    )
}

/// What the sous-chef is handed now, with room in the house.
fn next(home: &Home, rex: &RexCli) -> std::result::Result<String, Hold> {
    ok(due(home, rex, &Sous::new(home, "shop"), || Ok(Ok(())))).map(|t| t.id.to_string())
}

/// Hands over what is due, with room in the house.
fn hand_next(home: &Home, rex: &RexCli) -> Result<std::result::Result<String, Hold>> {
    let handed = hand(home, rex, &Sous::new(home, "shop"), || Ok(Ok(())))?;
    Ok(handed.map(|t| t.id.to_string()))
}

/// When to-do `n` was handed, as the list says.
fn handed_at(home: &Home, n: u32) -> Option<String> {
    let (rows, _) = crate::todo::rows(home, Some("shop"));
    rows.into_iter()
        .find(|r| r.todo.id == id(n))
        .and_then(|r| r.todo.handed_at)
}

fn typed(dir: &Path, line: &str) -> usize {
    crate::test_rex::calls(dir).matches(line).count()
}

fn id(n: u32) -> TodoId {
    ok(n.to_string().parse())
}

#[test]
fn its_own_go_one_a_turn_soonest_due_first_each_once() {
    let tmp = ok(tempfile::tempdir());
    let home = house(
        tmp.path(),
        &[
            (1, "owner", Some("2026-12-20T09:00:00Z")),
            (2, "sous-chef", None),
            (3, "sous-chef", Some("2027-01-02T09:00:00Z")),
            (4, "sous-chef", Some("2027-01-01T09:00:00Z")),
        ],
    );
    let rex = rex(tmp.path(), "idle");
    for n in ["4", "3", "2"] {
        assert_eq!(next(&home, &rex), Ok(n.to_owned()));
        assert_eq!(ok(hand_next(&home, &rex)), Ok(n.to_owned()));
        let line = format!("kitchn todo: next on your list, to-do {n}: thing {n}. ");
        assert_eq!(typed(tmp.path(), &line), 1, "{line}");
        let (rows, _) = crate::todo::rows(&home, Some("shop"));
        let on: Vec<String> = rows
            .iter()
            .filter(|r| r.last_handed)
            .map(|r| r.todo.id.to_string())
            .collect();
        assert_eq!(on, [n], "the board shows it");
        if n != "2" {
            // Its turn on that one has not started: nothing more yet.
            assert_eq!(next(&home, &rex), Err(Hold::Untaken));
        }
        // It has, and is long over. Not ticked, it does not come back.
        let at = handed_at(&home, ok(n.parse())).unwrap_or_default();
        backdate(&home, &at);
    }
    assert_eq!(next(&home, &rex), Err(Hold::Nothing));
}

/// Moves the time a to-do was handed at to before the sous-chef's turn.
fn backdate(home: &Home, at: &str) {
    let path = home.root().join("projects/shop/todos.json");
    let book = ok(fs::read_to_string(&path));
    assert!(book.contains(at), "handed at {at}: {book}");
    // Later ones stay later, so the last one handed stays the last.
    let n = book.matches("2026-12-20T09:59:").count();
    let before = format!("2026-12-20T09:59:0{n}.000Z");
    ok(fs::write(&path, book.replace(at, &before)));
    // The line was typed into its pane then too.
    let block = ok(BlockId::new("block:1"));
    let pane = ok(crate::pane_lock::PaneLock::take(home, &block))
        .unwrap_or_else(|| unreachable!("the pane is free"));
    pane.entered(&before);
}

#[test]
fn nothing_goes_while_it_is_busy_or_the_house_is_full() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "sous-chef", None)]);
    let sous = Sous::new(&home, "shop");
    let idle = rex(tmp.path(), "idle");
    let full = Full::Agents { active: 4, max: 4 };
    assert_eq!(
        ok(due(&home, &idle, &sous, || Ok(Err(full)))),
        Err(Hold::Full(full))
    );
    // Load that cannot be read is an error, not room.
    assert!(due(&home, &idle, &sous, || bail!("no reading")).is_err());
    let held = |rex: &RexCli| next(&home, rex);
    turn(&home, ENDED, STARTED);
    assert_eq!(held(&idle), Err(Hold::Busy(Wait::MidTurn)));
    turn(&home, STARTED, &kitchn_core::now_utc_millis());
    assert_eq!(held(&idle), Err(Hold::Busy(Wait::JustEnded)));
    turn(&home, STARTED, ENDED);
    // A line on its way to it goes first.
    let key = crate::outbox::Key::line();
    let from = crate::outbox::Sender::Kitchn(crate::outbox::Source::Heartbeat);
    ok(crate::outbox::queue(&home, &sous, &key, &from, "news"));
    assert_eq!(held(&idle), Err(Hold::Busy(Wait::Lines(1))));
    ok(fs::remove_dir_all(sous.dir().join("outbox")));
    let working = rex(tmp.path(), "working");
    assert_eq!(
        held(&working),
        Err(Hold::Busy(Wait::Working("working".into())))
    );
    ok(fs::write(sous.dir().join("off"), ""));
    let idle = rex(tmp.path(), "idle");
    assert_eq!(held(&idle), Err(Hold::Busy(Wait::Off)));
    assert_eq!(typed(tmp.path(), "kitchn todo"), 0);
}

#[test]
fn an_empty_list_has_nothing_and_a_broken_one_is_an_error() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "owner", None)]);
    let rex = rex(tmp.path(), "idle");
    assert_eq!(next(&home, &rex), Err(Hold::Nothing), "the owner's stay");
    let list = home.root().join("projects/shop/todos.json");
    ok(fs::write(&list, "{not json"));
    assert!(due(&home, &rex, &Sous::new(&home, "shop"), || Ok(Ok(()))).is_err());
    ok(fs::remove_file(&list));
    assert_eq!(next(&home, &rex), Err(Hold::Nothing));
}

#[test]
fn what_changed_since_it_was_picked_stops_it() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "sous-chef", None)]);
    let sous = Sous::new(&home, "shop");
    let rex = rex(tmp.path(), "idle");
    let due_now = || assert_eq!(next(&home, &rex), Ok("1".to_owned()));
    due_now();
    // The house filled.
    let full = Full::Agents { active: 4, max: 4 };
    assert_eq!(
        ok(hand(&home, &rex, &sous, || Ok(Err(full)))),
        Err(Hold::Full(full))
    );
    // A turn started, while its prompt still shows.
    due_now();
    turn(&home, "2026-12-20T10:05:00.000Z", ENDED);
    assert_eq!(ok(hand_next(&home, &rex)), Err(Hold::Busy(Wait::MidTurn)));
    turn(&home, STARTED, ENDED);
    // Another kitchn types there.
    due_now();
    let lock = ok(SousLock::take(&sous.dir(), Duration::ZERO));
    assert_eq!(ok(hand_next(&home, &rex)), Err(Hold::Busy(Wait::Held)));
    drop(lock);
    assert_eq!(handed_at(&home, 1), None);
    // The owner ticked it.
    due_now();
    let tick = crate::todo::Act::Done(id(1));
    ok(crate::todo::act(
        &home,
        &Caller::Owner,
        "shop",
        &tick,
        1_800_000_000,
    ));
    assert_eq!(ok(hand_next(&home, &rex)), Err(Hold::Nothing));
    assert_eq!(handed_at(&home, 1), None);
    assert_eq!(typed(tmp.path(), "kitchn todo"), 0);
}

#[test]
fn one_that_was_not_typed_is_handed_the_next_time() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "sous-chef", None)]);
    // A line entered just before, whose turn has not started.
    let block = ok(BlockId::new("block:1"));
    let pane = ok(crate::pane_lock::PaneLock::take(&home, &block))
        .unwrap_or_else(|| unreachable!("the pane is free"));
    pane.entered("2026-12-20T10:06:00.000Z");
    drop(pane);
    let rex = rex(tmp.path(), "idle");
    assert_eq!(
        ok(hand_next(&home, &rex)),
        Err(Hold::Busy(Wait::Pane(crate::screen::Busy::Untaken)))
    );
    assert_eq!(handed_at(&home, 1), None);
    assert_eq!(typed(tmp.path(), "kitchn todo"), 0);
    // Its turn came and is over.
    turn(
        &home,
        "2026-12-20T10:06:01.000Z",
        "2026-12-20T10:07:00.000Z",
    );
    assert_eq!(ok(hand_next(&home, &rex)), Ok("1".to_owned()));
    assert_eq!(typed(tmp.path(), "to-do 1: thing 1"), 1);
}

#[test]
fn one_that_may_have_been_sent_stays_handed_and_is_not_typed_again() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "sous-chef", None)]);
    // The text goes in; what became of its Enter is not known.
    let refusing = crate::test_rex::script(
        tmp.path(),
        &format!(
            "  send-key*enter) exit 1 ;;\n{}\n  *program_status) echo '{{\"records\":[{{\"state\":\"idle\"}}]}}'; exit 0 ;;\n  send*) exit 0 ;;",
            crate::test_rex::AGENT_RUNNING,
        ),
    );
    let err = hand_next(&home, &refusing).err().map(|e| format!("{e:#}"));
    assert!(
        err.as_deref()
            .is_some_and(|e| e.contains("to-do 1 may not have reached it")),
        "{err:?}"
    );
    assert!(handed_at(&home, 1).is_some());
    let (rows, _) = crate::todo::rows(&home, Some("shop"));
    assert!(rows.iter().all(|r| r.todo.open() && r.last_handed));
    let idle = rex(tmp.path(), "idle");
    assert_eq!(ok(hand_next(&home, &idle)), Err(Hold::Nothing));
    assert_eq!(typed(tmp.path(), "to-do 1: thing 1"), 1);
}

#[test]
fn a_worker_that_cannot_be_read_leaves_no_room() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "sous-chef", None)]);
    let rex = rex(tmp.path(), "idle");
    let config = Config::default();
    assert!(room(&home, &rex, &config).is_ok());
    let cook = home.root().join("tasks/shop-c1");
    ok(fs::create_dir_all(&cook));
    ok(fs::write(cook.join("meta.json"), "{not json"));
    let err = room(&home, &rex, &config).err().map(|e| format!("{e:#}"));
    assert!(
        err.as_deref()
            .is_some_and(|e| e.contains("may be at work cannot be read")),
        "{err:?}"
    );
}

#[test]
fn a_sous_chef_is_matched_by_its_project_s_own_name() {
    let own = |project: &str| Caller::SousChef {
        project: project.into(),
    };
    assert_eq!(allowed(&own("Shop"), "Shop").ok(), Some(true));
    // The same task id, another project.
    assert_eq!(allowed(&own("Shop"), "shop").ok(), Some(false));
    assert_eq!(allowed(&Caller::Owner, "shop").ok(), Some(true));
}

#[test]
fn counting_the_house_copies_no_worker_s_report() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "sous-chef", None)]);
    let tree = tmp.path().join("tree");
    ok(fs::create_dir_all(&tree));
    ok(fs::write(tree.join(".kr-report.md"), "Outcome: done\n"));
    let cook: kitchn_core::TaskMeta = ok(serde_json::from_value(serde_json::json!({
        "id": "shop-c1", "role": "cook", "repo": "acme/shop", "root": "/r/shop",
        "agent": "claude", "block": "block:1", "worktree": tree,
    })));
    ok(home.save(&cook));
    let files = || {
        let mut names: Vec<_> = ok(fs::read_dir(home.task_dir(&cook.id)))
            .map(|e| ok(e).file_name())
            .collect();
        names.sort();
        names
    };
    let before = files();
    let rex = rex(tmp.path(), "working");
    assert_eq!(ok(crate::queue::active_seen(&home, &rex)), 1);
    assert_eq!(files(), before);
}

#[test]
fn the_house_is_free_while_a_to_do_is_typed() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "sous-chef", None)]);
    let slow = crate::test_rex::script(
        tmp.path(),
        &format!(
            "{}\n{}\n  *program_status) echo '{{\"records\":[{{\"state\":\"idle\"}}]}}'; exit 0 ;;\n  send*) exit 0 ;;",
            crate::test_rex::slow_enter(tmp.path()),
            crate::test_rex::AGENT_RUNNING,
        ),
    );
    std::thread::scope(|s| {
        let handing = s.spawn(|| ok(hand_next(&home, &slow)));
        crate::test_rex::typing(tmp.path());
        // Saved before its Enter, and other commands go on meanwhile.
        let free = home.try_lock(Duration::ZERO).is_ok_and(|l| l.is_some());
        let saved = handed_at(&home, 1).is_some();
        crate::test_rex::let_go(tmp.path());
        assert!(free, "the house lock is held while typing");
        assert!(saved);
        assert_eq!(handing.join().ok(), Some(Ok("1".to_owned())));
    });
}

#[test]
fn a_project_folder_that_leads_to_another_house_is_refused_untouched() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[]);
    let there = tmp.path().join("other/projects/shop");
    ok(fs::create_dir_all(&there));
    let own = home.root().join("projects/shop");
    // The other house's list, with one to hand over.
    let list = ok(fs::read_to_string(own.join("todos.json"))).replace(
        "[]",
        &format!(
            r#"[{{"id":1,"for":"sous-chef","text":"theirs","addedAt":"{STARTED}","addedBy":"owner"}}]"#
        ),
    );
    ok(fs::write(there.join("todos.json"), &list));
    let rex = rex(tmp.path(), "idle");
    let refused = |link: &Path, to: &Path| {
        ok(fs::remove_dir_all(link));
        ok(std::os::unix::fs::symlink(to, link));
        for err in [
            hand_next(&home, &rex).err(),
            crate::todo::mark_handed(&home, "shop", id(1), STARTED).err(),
        ] {
            let err = err.map(|e| format!("{e:#}")).unwrap_or_default();
            assert!(err.contains("is a link"), "{err}");
        }
        assert_eq!(ok(fs::read_to_string(there.join("todos.json"))), list);
        assert_eq!(typed(tmp.path(), "kitchn todo"), 0);
    };
    refused(&own, &there);
    // The folder over it, too.
    refused(
        &home.root().join("projects"),
        &tmp.path().join("other/projects"),
    );
}

/// What the hand-over waits for with the house's own answer on room, nothing
/// typed or marked.
fn held_by_the_house(home: &Home, dir: &Path) -> Option<Hold> {
    let rex = rex(dir, "idle");
    let sous = Sous::new(home, "shop");
    let config = Config::default();
    let held = ok(hand(home, &rex, &sous, || room(home, &rex, &config))).err();
    assert_eq!(typed(dir, "kitchn todo"), 0);
    assert!(handed_at(home, 1).is_none());
    held
}

#[test]
fn nothing_is_handed_over_while_a_paused_cook_waits_to_resume() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "sous-chef", None)]);
    let cook: kitchn_core::TaskMeta = ok(serde_json::from_value(serde_json::json!({
        "id": "shop-c1", "role": "cook", "repo": "acme/shop", "root": "/r/shop",
        "agent": "claude", "paused": {"at": STARTED, "why": "load"},
    })));
    ok(home.save(&cook));
    assert_eq!(
        held_by_the_house(&home, tmp.path()),
        Some(Hold::Full(Full::Paused { cooks: 1 }))
    );
}

#[test]
fn nothing_is_handed_over_just_after_a_cook_was_paused() {
    let tmp = ok(tempfile::tempdir());
    let home = house(tmp.path(), &[(1, "sous-chef", None)]);
    let history = crate::load::History {
        paused_at: Some(crate::util::now_secs()),
        ..Default::default()
    };
    ok(history.save(&home));
    assert_eq!(
        held_by_the_house(&home, tmp.path()),
        Some(Hold::Full(Full::JustPaused))
    );
}
