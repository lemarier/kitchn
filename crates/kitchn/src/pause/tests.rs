use std::cell::{Cell, RefCell};

use super::*;
use crate::load::Sample;

/// A pane that records what it is told.
struct FakePane {
    open: bool,
    said: RefCell<Vec<String>>,
    closed: Cell<bool>,
    /// Its prompt is covered.
    covered: Cell<bool>,
}

impl FakePane {
    fn new(open: bool) -> Self {
        Self {
            open,
            said: RefCell::new(Vec::new()),
            closed: Cell::new(false),
            covered: Cell::new(false),
        }
    }
}

impl Pane for FakePane {
    fn open(&self) -> Result<bool> {
        Ok(self.open && !self.closed.get())
    }
    fn say(&self, text: &str) -> Result<Typed> {
        if self.covered.get() {
            return Ok(Typed::Busy(Busy::Dialog));
        }
        self.said.borrow_mut().push(text.to_owned());
        Ok(Typed::Entered {
            at: kitchn_core::now_utc_millis(),
        })
    }
    fn close(&self, _: &HouseLock, _: &TaskMeta) -> Result<()> {
        self.closed.set(true);
        Ok(())
    }
}

fn cook(home: &Home, id: &str, created: &str) -> TaskMeta {
    let meta: TaskMeta = serde_json::from_value(serde_json::json!({
        "id": id, "role": "cook", "repo": "acme/app", "root": "/r", "agent": "claude",
        "worktree": "/w/app", "block": "block:1", "created_at": created
    }))
    .unwrap_or_else(|e| unreachable!("{e}"));
    home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    meta
}

fn idle() -> Facts {
    Facts {
        turn_at: Some("2026-12-21T10:00:05.000Z".into()),
        prompt_at: Some("2026-12-21T09:58:00.000Z".into()),
        last_run: Some("2026-12-21T10:00:01.000Z".into()),
        session: Some("sess-1234".into()),
        ..Facts::default()
    }
}

fn mid_turn() -> Facts {
    Facts {
        prompt_at: Some("2026-12-21T10:01:00.000Z".into()),
        ..idle()
    }
}

#[test]
fn a_cook_idle_at_its_prompt_pauses_at_once() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let meta = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    let pane = FakePane::new(true);
    let mut stopped = Vec::new();
    let got = step(&home, &meta, &idle(), &pane, "load", false, &mut |m| {
        stopped.push(m.id.to_string());
        Ok(3)
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(got, Step::Paused);
    assert!(pane.closed.get());
    assert!(
        pane.said.borrow().is_empty(),
        "nothing typed into an idle cook"
    );
    assert_eq!(stopped, ["acme-i1"]);
    let after = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
    let p = Paused::of(&after).unwrap_or_else(|| unreachable!("paused"));
    assert_eq!(
        (p.why.as_str(), p.session.as_deref(), p.auto),
        ("load", Some("sess-1234"), false)
    );
    // Its state reads paused, not failed, now its pane is gone.
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 4 ;;");
    assert_eq!(
        kitchn_core::observe(&home, &after, &rex).ok(),
        Some(kitchn_core::TaskState::Blocked("paused".into()))
    );
}

#[test]
fn a_cook_being_given_a_line_is_paused_only_once_it_is_typed() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let meta = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    let pane = FakePane::new(true);
    let stopped = Cell::new(0);
    let pause = || {
        step(&home, &meta, &idle(), &pane, "load", false, &mut |_| {
            stopped.set(stopped.get() + 1);
            Ok(0)
        })
        .ok()
    };
    let lines = LineLock::take(&home, &meta.id).unwrap_or_else(|e| unreachable!("{e:#}"));
    assert_eq!(pause(), Some(Step::Waiting));
    assert!(!pane.closed.get(), "closed under the line");
    assert_eq!(stopped.get(), 0, "its builds go on");
    drop(lines);
    assert_eq!(pause(), Some(Step::Paused));
    assert!(pane.closed.get());
}

#[test]
fn a_cook_being_told_to_checkpoint_is_closed_only_once_it_is_told() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path().join("kr"));
    let meta = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    let cases = format!(
        "{}\n  *) exit 0 ;;",
        crate::test_rex::slow_enter(tmp.path())
    );
    let rex = crate::test_rex::script(tmp.path(), &cases);
    let pause = |facts: &Facts| {
        let block = BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
        let pane = RexPane {
            home: &home,
            rex: &rex,
            block,
        };
        step(&home, &meta, facts, &pane, "load", false, &mut |_| Ok(0)).ok()
    };
    let closed = || crate::test_rex::calls(tmp.path()).contains("block close");
    std::thread::scope(|s| {
        let told = s.spawn(|| pause(&mid_turn()));
        // At the checkpoint's Enter, another pause finds the turn over.
        crate::test_rex::typing(tmp.path());
        assert_eq!(pause(&idle()), Some(Step::Waiting));
        assert!(!closed(), "closed under the checkpoint");
        crate::test_rex::let_go(tmp.path());
        assert_eq!(told.join().ok().flatten(), Some(Step::Asked));
    });
    assert_eq!(pause(&idle()), Some(Step::Paused));
    assert!(closed());
}

#[test]
fn a_checkpoint_waits_for_the_line_before_it() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let meta = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    let pane = FakePane::new(true);
    let pause = || {
        step(&home, &meta, &mid_turn(), &pane, "load", false, &mut |_| {
            Ok(0)
        })
        .ok()
    };
    let lines = LineLock::take(&home, &meta.id).unwrap_or_else(|e| unreachable!("{e:#}"));
    assert_eq!(pause(), Some(Step::Waiting));
    assert!(pane.said.borrow().is_empty());
    drop(lines);
    assert_eq!(pause(), Some(Step::Asked));
    assert_eq!(*pane.said.borrow(), [CHECKPOINT]);
}

/// Pauses a cook read before its record changed to `now`, with a Rex whose
/// close of the cook's pane exits `cook_exit`: what came of it, the panes
/// it asked to close, and the record after.
fn paused_from_a_stale_read(
    now: &serde_json::Value,
    cook_exit: u8,
) -> (Result<Step>, Vec<String>, TaskMeta) {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path().join("kr"));
    let rex = crate::test_rex::script(
        tmp.path(),
        &format!(
            "  'block inspect'*) exit 0 ;;\n  'block close'*block:1) exit {cook_exit} ;;\n  'block close'*) exit 0 ;;"
        ),
    );
    let stale = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    home.update(&stale.id, |m| {
        if let Some(block) = now["block"].as_str() {
            m.block = BlockId::new(block).ok();
        }
        m.extra
            .insert("jobs_block".into(), now["jobs_block"].clone());
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    let block = BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}"));
    let pane = RexPane {
        home: &home,
        rex: &rex,
        block,
    };
    let got = step(&home, &stale, &idle(), &pane, "load", false, &mut |_| Ok(0));
    let closes = crate::test_rex::calls(tmp.path())
        .lines()
        .filter_map(|l| l.strip_prefix("block close -s "))
        .filter_map(|l| l.split(' ').next().map(str::to_owned))
        .collect();
    let after = home.load(&stale.id).unwrap_or_else(|e| unreachable!("{e}"));
    (got, closes, after)
}

#[test]
fn a_pause_closes_the_jobs_pane_recorded_since_it_looked() {
    let now = serde_json::json!({"jobs_block": "block:2"});
    let (got, closes, after) = paused_from_a_stale_read(&now, 0);
    assert_eq!(got.ok(), Some(Step::Paused));
    assert_eq!(closes, ["block:1", "block:2"], "the cook's first");
    assert!(Paused::of(&after).is_some());
    assert_eq!(after.extra_str("jobs_block"), None);

    // A close Rex refuses pauses nothing and keeps the view.
    let (got, closes, after) = paused_from_a_stale_read(&now, 1);
    assert!(got.is_err());
    assert_eq!(closes, ["block:1"]);
    assert!(Paused::of(&after).is_none());
    assert_eq!(after.extra_str("jobs_block").as_deref(), Some("block:2"));
}

#[test]
fn a_cook_moved_to_another_pane_meanwhile_is_not_paused() {
    let now = serde_json::json!({"block": "block:9", "jobs_block": "block:2"});
    let (got, closes, after) = paused_from_a_stale_read(&now, 0);
    assert!(matches!(got, Ok(Step::Refused(_))));
    assert!(closes.is_empty(), "{closes:?}");
    assert!(Paused::of(&after).is_none());
}

/// A pane that closes as told, then runs a state check before the pause
/// goes on.
struct CheckedPane<'a> {
    home: &'a Home,
    rex: RexCli,
    /// The record as a check that began before the pause loaded it.
    loaded: TaskMeta,
    /// The close fails.
    refuses: bool,
    /// The pane is gone.
    gone: Cell<bool>,
    /// What the checks saw: on the record then, and on `loaded`.
    saw: RefCell<Vec<String>>,
}

impl Pane for CheckedPane<'_> {
    fn open(&self) -> Result<bool> {
        Ok(!self.gone.get())
    }
    fn say(&self, _: &str) -> Result<Typed> {
        bail!("nothing is typed into an idle cook")
    }
    fn close(&self, _: &HouseLock, meta: &TaskMeta) -> Result<()> {
        if self.refuses {
            bail!("rex refuses");
        }
        let now = self.home.load(&meta.id)?;
        for m in [&now, &self.loaded] {
            let seen = kitchn_core::observe_why(self.home, m, &self.rex)?;
            self.saw
                .borrow_mut()
                .push(format!("{} ({})", seen.state, seen.cause));
        }
        Ok(())
    }
}

#[test]
fn a_state_check_right_after_the_tab_closes_reads_paused() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path().join("kr"));
    let meta = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    let pane = CheckedPane {
        home: &home,
        // Rex: that pane is gone.
        rex: crate::test_rex::script(tmp.path(), "  *) exit 3 ;;"),
        loaded: meta.clone(),
        refuses: false,
        gone: Cell::new(false),
        saw: RefCell::default(),
    };
    let got = step(&home, &meta, &idle(), &pane, "load", true, &mut |_| Ok(0))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(got, Step::Paused);
    assert_eq!(
        pane.saw.borrow().as_slice(),
        ["blocked:paused (paused)", "blocked:paused (paused)"]
    );
}

#[test]
fn a_close_rex_refuses_takes_the_pause_back() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path().join("kr"));
    let mut meta = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    // Told to reach its checkpoint, and at it since.
    meta.extra.insert(
        PAUSE_ASKED.into(),
        serde_json::json!(Asked {
            at: "2026-12-21T09:59:00.000Z".into(),
            why: "load".into(),
            auto: true,
            covered: false
        }),
    );
    home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    let pane = CheckedPane {
        home: &home,
        rex: crate::test_rex::script(tmp.path(), ""),
        loaded: meta.clone(),
        refuses: true,
        gone: Cell::new(false),
        saw: RefCell::default(),
    };
    let got = step(&home, &meta, &idle(), &pane, "load", true, &mut |_| Ok(0));
    assert!(got.is_err_and(|e| e.to_string().contains("rex refuses")));
    // As it was: the watcher's next minute tries the same pause again.
    let after = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(after.extra, meta.extra);
    assert_eq!(
        kitchn_core::recent_activity(&home, &meta.id, 10),
        [] as [kitchn_core::Activity; 0]
    );
}

#[test]
fn a_failed_close_that_left_the_pane_gone_is_a_pause() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let meta = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    let pane = CheckedPane {
        home: &home,
        rex: crate::test_rex::script(tmp.path(), ""),
        loaded: meta.clone(),
        refuses: true,
        gone: Cell::new(false),
        saw: RefCell::default(),
    };
    let got = step(&home, &meta, &idle(), &pane, "load", true, &mut |_| {
        // Open until now; the close then fails with the pane gone.
        pane.gone.set(true);
        Ok(0)
    });
    assert_eq!(got.ok(), Some(Step::Paused));
    let after = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(Paused::of(&after).is_some());
}

#[test]
fn a_cook_another_pause_took_meanwhile_keeps_that_pause() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let stale = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    let mark = serde_json::json!({"at": "2026-12-21T10:00:06Z", "why": "by hand"});
    home.update(&stale.id, |m| {
        m.extra.insert(PAUSED.into(), mark.clone());
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    let pane = FakePane::new(true);
    let got = step(&home, &stale, &idle(), &pane, "load", true, &mut |_| Ok(0));
    assert!(matches!(got, Ok(Step::Refused(w)) if w.contains("paused already")));
    assert!(!pane.closed.get());
    let after = home.load(&stale.id).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(after.extra.get(PAUSED), Some(&mark));
}

#[test]
fn a_cook_mid_turn_is_told_to_checkpoint_and_paused_once_that_turn_ends() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let meta = cook(&home, "acme-i2", "2026-12-21T09:00:00Z");
    let pane = FakePane::new(true);
    let mut builds = |_: &TaskMeta| -> Result<usize> { Ok(0) };
    let first = step(&home, &meta, &mid_turn(), &pane, "load", true, &mut builds)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(first, Step::Asked);
    assert_eq!(pane.said.borrow().as_slice(), [CHECKPOINT]);
    let meta = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
    let asked = Asked::of(&meta).unwrap_or_else(|| unreachable!("asked"));
    assert!(asked.auto);
    // Still mid-turn: it waits, and the order is typed only once.
    let again = step(&home, &meta, &mid_turn(), &pane, "load", true, &mut builds)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(again, Step::Waiting);
    assert_eq!(pane.said.borrow().len(), 1);
    // A turn that ended before the order does not count, even idle.
    let stale = step(&home, &meta, &idle(), &pane, "load", true, &mut builds)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(stale, Step::Waiting);
    assert!(!pane.closed.get());
    // The turn that took the order ends: paused, as the watcher's.
    let done = Facts {
        turn_at: Some("2099-01-01T00:00:00.000Z".into()),
        prompt_at: Some("2099-01-01T00:00:00.000Z".into()),
        ..idle()
    };
    let paused = step(&home, &meta, &done, &pane, "ignored", false, &mut builds)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(paused, Step::Paused);
    let after = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(!after.extra.contains_key(PAUSE_ASKED));
    assert_eq!(
        Paused::of(&after).map(|p| (p.why, p.auto)),
        Some(("load".into(), true))
    );
}

#[test]
fn a_covered_prompt_keeps_the_pause_pending_until_it_can_be_told() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let id = cook(&home, "acme-i7", "2026-12-21T09:00:00Z").id;
    let pane = FakePane::new(true);
    pane.covered.set(true);
    let turn = |facts: &Facts| {
        let meta = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        step(&home, &meta, facts, &pane, "load", true, &mut |_| Ok(0))
            .unwrap_or_else(|e| unreachable!("{e}"))
    };
    let asked = || {
        let meta = home.load(&id).unwrap_or_else(|e| unreachable!("{e}"));
        Asked::of(&meta).unwrap_or_else(|| unreachable!("pending"))
    };
    assert_eq!(turn(&mid_turn()), Step::Covered(Busy::Dialog));
    let first = asked();
    assert!(first.covered);
    assert_eq!(turn(&mid_turn()), Step::Waiting);
    assert_eq!(asked(), first, "bounded from the first try");
    assert!(pane.said.borrow().is_empty());
    // The card closes: told, once.
    pane.covered.set(false);
    assert_eq!(turn(&mid_turn()), Step::Asked);
    assert!(!asked().covered);
    assert_eq!(turn(&mid_turn()), Step::Waiting);
    assert_eq!(pane.said.borrow().as_slice(), [CHECKPOINT]);
}

#[test]
fn a_checkpoint_never_reached_gives_the_pause_up() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let mut meta = cook(&home, "acme-i3", "2026-12-21T09:00:00Z");
    meta.extra.insert(
        PAUSE_ASKED.into(),
        serde_json::json!(Asked {
            at: "2020-01-01T00:00:00.000Z".into(),
            why: "load".into(),
            auto: true,
            covered: false
        }),
    );
    home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    let pane = FakePane::new(true);
    let got = step(&home, &meta, &mid_turn(), &pane, "load", true, &mut |_| {
        Ok(0)
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(got, Step::GaveUp);
    assert!(!pane.closed.get());
    let after = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(!after.extra.contains_key(PAUSE_ASKED) && !after.extra.contains_key(PAUSED));
}

#[test]
fn questions_pushes_high_priority_and_closed_tabs_are_never_paused() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let meta = cook(&home, "acme-i4", "2026-12-21T09:00:00Z");
    let refused = |facts: &Facts, meta: &TaskMeta, auto: bool, open: bool| {
        let pane = FakePane::new(open);
        let got = step(&home, meta, facts, &pane, "load", auto, &mut |_| {
            unreachable!("nothing is stopped")
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!pane.closed.get() && pane.said.borrow().is_empty());
        got
    };
    let question = Facts {
        open_question: true,
        ..idle()
    };
    assert!(
        matches!(refused(&question, &meta, false, true), Step::Refused(w) if w.contains("open question"))
    );
    let push = Facts {
        push_waiting: true,
        ..idle()
    };
    assert!(matches!(refused(&push, &meta, true, true), Step::Refused(w) if w.contains("push")));
    assert!(
        matches!(refused(&idle(), &meta, false, false), Step::Refused(w) if w.contains("closed"))
    );
    let mut high = meta.clone();
    high.extra
        .insert(crate::load::PRIORITY.into(), "high".into());
    assert!(matches!(refused(&idle(), &high, true, true), Step::Refused(w) if w.contains("high")));
    // By hand, the owner may pause a high one.
    assert_eq!(refusal(&high, &idle(), false), None);
    let mut inspector = meta.clone();
    inspector.role = Role::Inspector;
    assert!(refusal(&inspector, &idle(), false).is_some());
    // A cook whose conversation is not recorded is not paused, Codex or not.
    let mut codex = meta;
    codex.agent = kitchn_core::Agent::Codex;
    assert_eq!(refusal(&codex, &idle(), true), None);
    let unknown = Facts {
        session: None,
        ..idle()
    };
    assert!(matches!(refusal(&codex, &unknown, true), Some(w) if w.contains("not recorded")));
    assert!(refusal(&meta_claude(), &unknown, false).is_some());
}

#[test]
fn a_cook_whose_questions_or_run_log_cannot_be_read_is_not_paused() {
    for (file, what) in [
        ("questions.jsonl", "questions file"),
        ("runs.jsonl", "run log"),
    ] {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let meta = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
        let dir = home.task_dir(&meta.id);
        std::fs::write(
            dir.join("session.id"),
            "01a288c0-9a5f-7230-a261-ac4276efc766",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(tmp.path(), "  *) exit 4 ;;");
        let refused = || refusal(&meta, &facts(&home, &rex, &[], &meta), true);
        assert_eq!(refused(), None, "neither file yet");
        // A line cut short, just now, then long ago.
        let path = dir.join(file);
        std::fs::write(&path, "{torn\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            refused().is_some_and(|w| w.contains(&format!("its {what} has a line"))),
            "{file}"
        );
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(std::time::SystemTime::UNIX_EPOCH))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(refused(), None, "{file}");
        std::fs::remove_file(&path).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::create_dir(&path).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            refused().is_some_and(|w| w.contains(&format!("its {what} could not be read"))),
            "{file}"
        );
    }
}

fn meta_claude() -> TaskMeta {
    serde_json::from_value(serde_json::json!({
        "id": "acme-i9", "role": "cook", "repo": "acme/app", "root": "/r", "agent": "claude",
        "worktree": "/w/app", "block": "block:1"
    }))
    .unwrap_or_else(|e| unreachable!("{e}"))
}

#[test]
fn a_codex_cook_resumes_only_by_its_recorded_session() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let mut meta = cook(&home, "acme-i6", "2026-12-21T09:00:00Z");
    meta.agent = kitchn_core::Agent::Codex;
    let paused = |session: Option<&str>| {
        serde_json::json!(Paused {
            at: "2026-12-21T10:00:00Z".into(),
            why: "load".into(),
            session: session.map(str::to_owned),
            auto: true
        })
    };
    meta.extra.insert(PAUSED.into(), paused(None));
    home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(resume_with(&home, &meta, |_, _| unreachable!("never --last")).is_err());
    let id = "01a288c0-9a5f-7230-a261-ac4276efc766";
    meta.extra.insert(PAUSED.into(), paused(Some(id)));
    home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    let mut seen = None;
    resume_with(&home, &meta, |session, _| {
        seen = session.map(str::to_owned);
        Ok(())
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(seen.as_deref(), Some(id));
}

#[test]
fn resume_reopens_the_recorded_conversation_with_its_note() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let mut meta = cook(&home, "acme-i5", "2026-12-21T09:00:00Z");
    assert!(resume_with(&home, &meta, |_, _| unreachable!("not paused")).is_err());
    meta.extra.insert(
        PAUSED.into(),
        serde_json::json!(Paused {
            at: "2026-12-21T10:00:00Z".into(),
            why: "load".into(),
            session: Some("sess-1234".into()),
            auto: true
        }),
    );
    home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    // A reopen that fails leaves it paused.
    assert!(resume_with(&home, &meta, |_, _| bail!("rex is down")).is_err());
    assert!(Paused::of(&home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"))).is_some());
    let mut seen = None;
    resume_with(&home, &meta, |session, note| {
        seen = Some((session.map(str::to_owned), note.to_owned()));
        Ok(())
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        seen,
        Some((
            Some("sess-1234".into()),
            "You were paused for load at 2026-12-21T10:00:00Z; continue where you left off.".into()
        ))
    );
    let after = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(Paused::of(&after).is_none());
}

fn paused_at(id: &str, at: &str) -> TaskMeta {
    let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
        "id": id, "role": "cook", "repo": "acme/app", "root": "/r", "agent": "claude"
    }))
    .unwrap_or_else(|e| unreachable!("{e}"));
    m.extra.insert(
        PAUSED.into(),
        serde_json::json!(Paused {
            at: at.into(),
            why: "load".into(),
            session: None,
            auto: true
        }),
    );
    m
}

#[test]
fn pauses_take_low_then_newest_and_resumes_take_the_oldest_pause() {
    let c = |id: &str, p: Priority, at: &str| Candidate {
        id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
        priority: p,
        created_at: at.into(),
    };
    let cooks = [
        c("a", Priority::Normal, "2026-12-01T00:00:00Z"),
        c("b", Priority::Normal, "2026-12-05T00:00:00Z"),
        c("h", Priority::High, "2026-12-09T00:00:00Z"),
    ];
    assert_eq!(next_to_pause(&cooks).map(TaskId::as_str), Some("b"));
    let with_low = [
        cooks[0].clone(),
        c("l", Priority::Low, "2026-11-01T00:00:00Z"),
    ];
    assert_eq!(next_to_pause(&with_low).map(TaskId::as_str), Some("l"));
    assert_eq!(next_to_pause(&[cooks[2].clone()]), None, "never high");
    let open = [
        paused_at("acme-i8", "2026-12-21T10:05:00Z"),
        paused_at("acme-i7", "2026-12-21T10:01:00Z"),
        {
            let mut m = paused_at("acme-i9", "x");
            m.extra.remove(PAUSED);
            m
        },
    ];
    let order: Vec<&str> = resume_queue(&open)
        .iter()
        .map(|(m, _)| m.id.as_str())
        .collect();
    assert_eq!(order, ["acme-i7", "acme-i8"]);
    assert_eq!(
        mark(&open, &open[0]).as_deref(),
        Some("paused: load since 10:05 · #2 to resume")
    );
    assert_eq!(mark(&open, &open[2]), None);
}

fn history(loads: &[(u64, u32)]) -> History {
    let mut h = History::default();
    for (at, milli) in loads {
        h.push(Sample {
            at: *at,
            load_milli: *milli,
            cores: 10,
            memory: crate::load::Pressure::Normal,
            free_disk: None,
        });
    }
    h
}

#[test]
fn the_minute_pauses_under_long_load_and_resumes_when_calm_with_room() {
    let config = Config::default(); // threshold 150, slowdown after 3m: pause after 6m
    let now = 100_000;
    let over: Vec<(u64, u32)> = (0..6).map(|i| (now - 300 + i * 60, 20_000)).collect();
    let h = history(&over);
    assert_eq!(plan(&h, &config, now, false, false, 0), Plan::Pause);
    assert_eq!(
        plan(&h, &config, now, false, true, 0),
        Plan::Nothing,
        "one in flight"
    );
    let short = history(&over[3..]);
    assert_eq!(
        plan(&short, &config, now, false, false, 0),
        Plan::Nothing,
        "slowing first"
    );
    let calm = history(&[(now, 5_000)]);
    assert_eq!(plan(&calm, &config, now, true, false, 2), Plan::Resume);
    assert_eq!(
        plan(&calm, &config, now, false, false, 2),
        Plan::Nothing,
        "no slot"
    );
    assert_eq!(
        plan(&calm, &config, now, true, false, 0),
        Plan::Nothing,
        "none paused"
    );
    let middling = history(&[(now, 13_000)]);
    assert_eq!(
        plan(&middling, &config, now, true, false, 2),
        Plan::Nothing,
        "not calm yet"
    );
    assert_eq!(
        plan(&History::default(), &config, now, true, false, 2),
        Plan::Nothing
    );
}

#[test]
fn nothing_starts_while_a_cook_is_paused_nor_minutes_after_a_pause_for_load() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let held = |now| hold(&home, now).unwrap_or_else(|e| unreachable!("{e:#}"));
    assert_eq!(held(1_000), None, "no pause, no record");
    let mut h = history(&[(1_000, 5_000)]);
    h.save(&home).unwrap_or_else(|e| unreachable!("{e:#}"));
    assert_eq!(held(1_000), None, "readings, but no pause");
    h.paused_at = Some(1_000);
    h.save(&home).unwrap_or_else(|e| unreachable!("{e:#}"));
    assert_eq!(held(1_000 + QUIET_SECS - 1), Some(Full::JustPaused));
    assert_eq!(held(1_000 + QUIET_SECS), None);
    assert_eq!(held(999), None, "a clock set back holds nothing");
    // A paused cook holds however long ago; one resumed since does not.
    let mut meta = paused_at("acme-i8", "2026-12-21T10:05:00Z");
    home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(held(1_000_000), Some(Full::Paused { cooks: 1 }));
    meta.extra.remove(PAUSED);
    home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(held(1_000_000), None);
}

#[test]
fn a_checkpoint_the_watcher_waits_on_holds_every_start() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let mut meta = cook(&home, "acme-i1", "2026-12-21T09:00:00Z");
    let mut held = |auto: bool| {
        let asked = Asked {
            at: "2026-12-21T10:00:00.000Z".into(),
            why: "load".into(),
            auto,
            covered: false,
        };
        meta.extra
            .insert(PAUSE_ASKED.into(), serde_json::json!(asked));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        hold(&home, 1_000).unwrap_or_else(|e| unreachable!("{e:#}"))
    };
    assert_eq!(held(true), Some(Full::Pausing));
    assert_eq!(held(false), None, "a pause asked by hand is not for load");
}

#[test]
fn a_paused_cook_done_released_or_parked_since_neither_holds_nor_resumes() {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path());
    let paused = paused_at("acme-i1", "2026-12-21T10:00:00Z");
    assert!(comes_back(&paused).is_some());
    let mut done = paused.clone();
    done.done = Some(kitchn_core::MarkedDone {
        at: "2026-12-21T11:00:00Z".into(),
        why: "landed".into(),
    });
    let mut released = paused.clone();
    released.released_at = Some("2026-12-21T11:00:00Z".into());
    let mut parked = paused.clone();
    parked.extra.insert(
        crate::lane::PARKED.into(),
        serde_json::json!({"at": "2026-12-21T11:00:00Z", "why": "later"}),
    );
    for meta in [done, released, parked] {
        assert_eq!(comes_back(&meta), None);
        assert!(resume_queue(std::slice::from_ref(&meta)).is_empty());
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            hold(&home, 1_000).unwrap_or_else(|e| unreachable!("{e:#}")),
            None
        );
    }
    home.save(&paused).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        hold(&home, 1_000).unwrap_or_else(|e| unreachable!("{e:#}")),
        Some(Full::Paused { cooks: 1 })
    );
}
