//! Tests for [`super`]: the one retry, the one question, its answers,
//! parking and superseded inspections.

use super::*;
use crate::lane::Lane;

const T0: &str = "2026-12-21T10:00:00Z";
const T1: &str = "2026-12-21T10:01:00Z";
const LATE: &str = "2026-12-21T11:00:00Z";

/// A house in a temporary folder.
fn house() -> (tempfile::TempDir, Home) {
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let home = Home::new(tmp.path().join("home"));
    (tmp, home)
}

/// Saves a task of `role` in `home`, with `more` fields.
fn task(home: &Home, id: &str, role: &str, more: &serde_json::Value) -> TaskMeta {
    let mut v = serde_json::json!({
        "id": id, "role": role, "repo": "acme/shop", "root": "/work/acme",
        "agent": "codex", "block": "block:1", "created_at": T0,
    });
    if let (Some(v), Some(m)) = (v.as_object_mut(), more.as_object()) {
        v.extend(m.clone());
    }
    let m: TaskMeta = serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"));
    home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
    m
}

fn cook(home: &Home, id: &str) -> TaskMeta {
    task(home, id, "cook", &serde_json::json!({}))
}

fn failure(kind: CauseKind, on_start: bool) -> Failure {
    Failure {
        cause: Cause {
            kind,
            line: Some(format!("the {kind} line")),
        },
        on_start,
        fell_back: false,
        seen: Seen {
            run: String::new(),
            block: None,
        },
        since: None,
        on: Stuck::Failed,
    }
}

/// Settles `f`, seen in the task's run and pane as they are now.
fn settle(home: &Home, id: &TaskId, f: &Failure, now: &str) -> Act {
    let mut f = f.clone();
    f.seen = Seen::of(home, &load(home, id));
    settle_seen(home, id, &f, now)
}

/// Settles `f` as it was seen.
fn settle_seen(home: &Home, id: &TaskId, f: &Failure, now: &str) -> Act {
    let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
    settle_failure(home, &held, id, f, now).unwrap_or_else(|e| unreachable!("{e}"))
}

/// [`supersede`] under the house lock: the later round, if any.
fn superseded(home: &Home, id: &TaskId) -> Option<TaskId> {
    let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
    supersede(home, &held, id).unwrap_or_else(|e| unreachable!("{e}"))
}

fn load(home: &Home, id: &TaskId) -> TaskMeta {
    home.load(id).unwrap_or_else(|e| unreachable!("{e}"))
}

/// The `acme` sous-chef's questions.
fn asked(home: &Home) -> Vec<kitchn_core::Question> {
    kitchn_core::questions(
        home,
        &TaskId::new("acme-sous").unwrap_or_else(|e| unreachable!("{e}")),
    )
}

/// The task's pane is now `block`, as a restart leaves it.
fn moved(home: &Home, id: &TaskId, block: &str) {
    home.update(id, |m| {
        m.block = kitchn_core::BlockId::new(block).ok();
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
}

fn lane_of(home: &Home, id: &TaskId, state: &TaskState) -> Lane {
    let m = load(home, id);
    crate::lane::placed(
        crate::lane::aside(&m),
        state,
        crate::lane::record_settles(&m),
        None,
        None,
        None,
    )
}

#[test]
fn a_start_failure_is_retried_once_then_the_owner_is_asked_once() {
    let (_t, home) = house();
    let m = cook(&home, "acme-i1");
    let model = failure(CauseKind::Model, true);
    assert_eq!(
        settle(&home, &m.id, &model, T0),
        Act::Retry(Retry::DefaultModel {
            agent: Agent::Codex
        })
    );
    // Seen failed again before the retry opened its pane: it waits.
    assert_eq!(settle(&home, &m.id, &model, T1), Act::Nothing);
    assert!(asked(&home).is_empty());
    // The retry ran in a new pane and failed too: the owner is asked, once.
    moved(&home, &m.id, "block:2");
    let again = failure(CauseKind::Model, true);
    assert_eq!(settle(&home, &m.id, &again, T1), Act::Asked(1));
    for _ in 0..3 {
        assert_eq!(settle(&home, &m.id, &again, LATE), Act::Nothing);
    }
    let qs = asked(&home);
    assert_eq!(qs.len(), 1, "{qs:?}");
    let q = &qs[0];
    assert!(
        q.text.starts_with("acme-i1 is stuck: model not found: the model not found line (retried once with codex's default model (no --model), which failed too)."),
        "{}",
        q.text
    );
    assert_eq!(q.options, ["recover", "park", "close"]);
    assert_eq!(q.recommended, Some(1));
    assert_eq!(q.action, Some(AskAction::Restart));
    assert_eq!(q.about.as_deref(), Some("acme-i1"));
    let incident = open(&load(&home, &m.id)).unwrap_or_else(|| unreachable!());
    assert_eq!(incident.n, 1);
    assert_eq!(
        incident.asked,
        Some(Asked {
            project: "acme".into(),
            q: 1
        })
    );
}

/// When a failure from before kitchn followed failures was first seen.
const OLD: &str = "2026-12-18T17:12:11Z";

#[test]
fn an_old_failure_without_an_incident_is_asked_about_once_never_retried() {
    let (_t, home) = house();
    let m = task(
        &home,
        "acme-i1-inspect-1",
        "inspector",
        &serde_json::json!({}),
    );
    // A start failure kitchn first saw days ago: too late for a retry.
    let mut old = failure(CauseKind::Model, true);
    old.since = Some(OLD.into());
    assert_eq!(settle(&home, &m.id, &old, LATE), Act::Asked(1));
    for _ in 0..3 {
        assert_eq!(settle(&home, &m.id, &old, LATE), Act::Nothing);
    }
    let qs = asked(&home);
    assert_eq!(qs.len(), 1, "{qs:?}");
    assert_eq!(qs[0].options, ["recover", "park", "close"]);
    // The ledger does not know its run: keyed by the task and when its
    // failure was first seen.
    let key = qs[0].incident.clone().unwrap_or_else(|| unreachable!());
    assert_eq!(key.run, format!("acme-i1-inspect-1@{OLD}"));
    assert_eq!(key.n, 1);
    let incident = open(&load(&home, &m.id)).unwrap_or_else(|| unreachable!());
    assert_eq!(incident.retried, None);
    // Seen within the grace, the same failure is retried as before.
    let fresh = cook(&home, "acme-i2");
    let mut recent = failure(CauseKind::Model, true);
    recent.since = Some(T0.into());
    assert!(matches!(
        settle(&home, &fresh.id, &recent, T1),
        Act::Retry(_)
    ));
}

#[test]
fn a_task_whose_incident_was_answered_is_not_asked_again() {
    let (tmp, home) = house();
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let mut old = failure(CauseKind::Unknown, false);
    old.since = Some(OLD.into());
    let parked = cook(&home, "acme-i1");
    let closed = cook(&home, "acme-i2");
    let deciding = cook(&home, "acme-i3");
    for m in [&parked, &closed, &deciding] {
        assert!(matches!(settle(&home, &m.id, &old, LATE), Act::Asked(_)));
    }
    assert!(answer(&home, &rex, "acme", 1, "park", "owner").is_ok());
    assert!(answer(&home, &rex, "acme", 2, "close", "owner").is_ok());
    // An answer taken but not yet carried out.
    home.update(&deciding.id, |m| {
        if let Some(mut i) = open(m) {
            i.decided = Some(Decided {
                q: 3,
                choice: Choice::Recover,
                at: LATE.into(),
            });
            put(m, &i);
        }
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    for m in [&parked, &closed, &deciding] {
        assert_eq!(settle(&home, &m.id, &old, LATE), Act::Nothing, "{}", m.id);
    }
    assert_eq!(asked(&home).len(), 3);
}

#[test]
fn a_retry_that_never_opened_reaches_the_owner_after_its_grace() {
    let (_t, home) = house();
    let m = cook(&home, "acme-i1");
    let auth = failure(CauseKind::Auth, true);
    assert_eq!(
        settle(&home, &m.id, &auth, T0),
        Act::Retry(Retry::OtherAgent {
            agent: Agent::Claude
        })
    );
    assert_eq!(settle(&home, &m.id, &auth, T1), Act::Nothing);
    assert_eq!(settle(&home, &m.id, &auth, LATE), Act::Asked(1));
}

#[test]
fn other_failures_are_asked_about_at_once_and_never_twice() {
    let (_t, home) = house();
    // Not on start, or a cause no retry helps, or a role kitchn does not
    // restart.
    let cases = [
        ("acme-i1", "cook", failure(CauseKind::Model, false)),
        ("acme-i2", "cook", failure(CauseKind::Unknown, true)),
        ("acme-i3", "cook", failure(CauseKind::Network, true)),
        ("acme-pr4", "expediter", failure(CauseKind::Model, true)),
    ];
    for (n, (id, role, f)) in (1..).zip(&cases) {
        let m = task(&home, id, role, &serde_json::json!({}));
        assert_eq!(settle(&home, &m.id, f, T0), Act::Asked(n), "{id}");
        assert_eq!(settle(&home, &m.id, f, LATE), Act::Nothing, "{id}");
    }
    let qs = asked(&home);
    assert_eq!(qs.len(), cases.len());
    // A role kitchn cannot restart is not offered recover.
    let review = qs.last().unwrap_or_else(|| unreachable!());
    assert_eq!(review.options, ["park", "close"]);
    assert_eq!(review.recommended, None);
}

#[test]
fn a_retry_is_never_retried_and_both_agents_failing_is_not_retried() {
    let (_t, home) = house();
    let round = task(
        &home,
        "acme-i1-inspect-2",
        "inspector",
        &serde_json::json!({"subject": "acme-i1", "retry_of": "acme-i1-inspect-1"}),
    );
    assert_eq!(
        settle(&home, &round.id, &failure(CauseKind::Model, true), T0),
        Act::Asked(1)
    );
    let fell_back = task(
        &home,
        "acme-i3-inspect-1",
        "inspector",
        &serde_json::json!({"subject": "acme-i3", "agent": "claude", "fallback_from": "codex"}),
    );
    // Its runner ran the other agent already: that was its one retry,
    // whatever failed.
    for kind in [CauseKind::Quota, CauseKind::Model, CauseKind::Auth] {
        assert_eq!(retry_for(&fell_back, kind, false), None, "{kind}");
    }
    // Seen from the run's own files before its record says so.
    let fresh = task(
        &home,
        "acme-i4-inspect-1",
        "inspector",
        &serde_json::json!({"subject": "acme-i4"}),
    );
    assert_eq!(retry_for(&fresh, CauseKind::Quota, true), None);
    assert!(retry_for(&fresh, CauseKind::Quota, false).is_some());
    let mut f = failure(CauseKind::Model, true);
    f.fell_back = true;
    assert_eq!(settle(&home, &fresh.id, &f, T0), Act::Asked(2));
}

#[test]
fn a_failure_after_the_owner_recovered_it_is_a_new_incident() {
    let (_t, home) = house();
    let m = cook(&home, "acme-i1");
    let model = failure(CauseKind::Model, true);
    assert!(matches!(settle(&home, &m.id, &model, T0), Act::Retry(_)));
    moved(&home, &m.id, "block:2");
    assert_eq!(settle(&home, &m.id, &model, T1), Act::Asked(1));
    {
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        let ended = close_held(&home, &held, &m.id, Ending::Recovered, Some(1), T1)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(ended.map(|i| i.n), Some(1));
    }
    // The answer being applied stays the owner's: not withdrawn by kitchn.
    assert!(asked(&home).iter().all(|q| q.answered_by.is_none()));
    // It fails on start again: a new incident, with its own one retry.
    assert!(matches!(settle(&home, &m.id, &model, LATE), Act::Retry(_)));
    assert_eq!(latest(&load(&home, &m.id)).map(|i| i.n), Some(2));
}

#[test]
fn a_task_at_work_again_ends_an_asked_incident_but_not_a_running_retry() {
    let (_t, home) = house();
    let asked_one = cook(&home, "acme-i1");
    assert_eq!(
        settle(
            &home,
            &asked_one.id,
            &failure(CauseKind::Unknown, false),
            T0
        ),
        Act::Asked(1)
    );
    let incident = open(&load(&home, &asked_one.id)).unwrap_or_else(|| unreachable!());
    assert_eq!(
        ending_of(&incident, &TaskState::Working),
        Some(Ending::Resumed)
    );
    assert_eq!(ending_of(&incident, &TaskState::Failed), None);
    {
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        close_held(&home, &held, &asked_one.id, Ending::Resumed, None, T1)
            .unwrap_or_else(|e| unreachable!("{e}"));
    }
    // Its question is withdrawn, answered by kitchn.
    let q = asked(&home);
    assert_eq!(q[0].answered_by.as_deref(), Some("kitchn"));
    assert!(!q[0].is_open());

    let retried = cook(&home, "acme-i2");
    assert!(matches!(
        settle(&home, &retried.id, &failure(CauseKind::Quota, true), T0),
        Act::Retry(_)
    ));
    let incident = open(&load(&home, &retried.id)).unwrap_or_else(|| unreachable!());
    // A retry at work has not succeeded yet; finished, it has.
    assert_eq!(ending_of(&incident, &TaskState::Working), None);
    assert_eq!(
        ending_of(&incident, &TaskState::Done),
        Some(Ending::Resumed)
    );
}

#[test]
fn a_start_failure_is_a_quick_nonzero_exit_before_any_turn() {
    let run = RunEnd {
        started: Some(1_000),
        ended: 1_000 + START_WINDOW_SECS,
        result: Mark::Missing,
        commits: Some(0),
        exit: Some(1),
        turned: false,
    };
    assert!(start_failure(&run));
    let not = |change: &dyn Fn(&mut RunEnd)| {
        let mut r = run;
        change(&mut r);
        !start_failure(&r)
    };
    assert!(not(&|r| r.ended = 1_001 + START_WINDOW_SECS));
    assert!(not(&|r| r.result = Mark::Draft));
    assert!(not(&|r| r.commits = Some(1)));
    // An exit of 0, or one nobody saw: not a failed start.
    assert!(not(&|r| r.exit = Some(0)));
    assert!(not(&|r| r.exit = None));
    // A turn finished: the agent had started its work.
    assert!(not(&|r| r.turned = true));
    // Unknown start or unreadable branch: never taken for a start failure.
    assert!(not(&|r| r.started = None));
    assert!(not(&|r| r.commits = None));
}

#[test]
fn parking_moves_a_stuck_task_aside_and_unparking_brings_it_back() {
    let (_t, home) = house();
    let m = cook(&home, "acme-i1");
    assert_eq!(
        settle(&home, &m.id, &failure(CauseKind::Unknown, false), T0),
        Act::Asked(1)
    );
    assert_eq!(lane_of(&home, &m.id, &TaskState::Failed), Lane::NeedsYou);
    assert!(park_in(&home, &m.id, "  ", None).is_err());
    assert_eq!(
        park_in(&home, &m.id, "the issue is on hold", None).ok(),
        Some(true)
    );
    assert_eq!(park_in(&home, &m.id, "again", None).ok(), Some(false));
    assert_eq!(lane_of(&home, &m.id, &TaskState::Failed), Lane::Parked);
    // Whatever its state, until unparked.
    assert_eq!(lane_of(&home, &m.id, &TaskState::Working), Lane::Parked);
    let parked = load(&home, &m.id);
    assert!(parked.extra_str("protected_at").is_some());
    assert_eq!(
        latest(&parked).and_then(|i| i.closed).map(|c| c.by),
        Some(Ending::Parked)
    );
    // Its question went with it, and a later look asks nothing.
    assert!(!asked(&home)[0].is_open());
    assert_eq!(
        settle(&home, &m.id, &failure(CauseKind::Unknown, false), LATE),
        Act::Nothing
    );
    assert_eq!(unpark_in(&home, &m.id).ok(), Some(true));
    assert_eq!(unpark_in(&home, &m.id).ok(), Some(false));
    assert_eq!(lane_of(&home, &m.id, &TaskState::Failed), Lane::NeedsYou);
}

#[test]
fn a_later_round_settles_a_failed_inspection() {
    let (_t, home) = house();
    let insp = |n: u32| {
        task(
            &home,
            &format!("acme-i1-inspect-{n}"),
            "inspector",
            &serde_json::json!({"subject": "acme-i1"}),
        )
    };
    let first = insp(1);
    assert_eq!(
        settle(&home, &first.id, &failure(CauseKind::Unknown, false), T0),
        Act::Asked(1)
    );
    // Alone, it is not superseded; another task's rounds do not count,
    // nor a task that only has a round's name.
    task(
        &home,
        "acme-i12-inspect-5",
        "inspector",
        &serde_json::json!({"subject": "acme-i12"}),
    );
    task(&home, "acme-i1-inspect-7", "cook", &serde_json::json!({}));
    task(
        &home,
        "acme-i1-inspect-8",
        "inspector",
        &serde_json::json!({"subject": "acme-i9"}),
    );
    assert_eq!(superseded(&home, &first.id), None);
    assert_eq!(
        lane_of(&home, &first.id, &TaskState::Failed),
        Lane::NeedsYou
    );
    assert_eq!(superseded(&home, &first.id), None);
    insp(2);
    let third = insp(3);
    assert_eq!(superseded(&home, &first.id), Some(third.id.clone()));
    let settled = load(&home, &first.id);
    assert_eq!(
        settled.extra_str(SUPERSEDED_BY).as_deref(),
        Some("acme-i1-inspect-3")
    );
    assert_eq!(lane_of(&home, &first.id, &TaskState::Failed), Lane::Settled);
    assert!(!asked(&home)[0].is_open());
    // Once is enough; the latest round is not superseded by itself.
    assert_eq!(superseded(&home, &first.id), None);
    assert_eq!(superseded(&home, &third.id), None);
}

#[test]
fn the_owner_parks_or_closes_from_the_question_and_a_bad_answer_applies_nothing() {
    let (tmp, home) = house();
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let a = cook(&home, "acme-i1");
    let b = cook(&home, "acme-i2");
    let c = task(&home, "acme-pr3", "expediter", &serde_json::json!({}));
    for m in [&a, &b, &c] {
        assert!(matches!(
            settle(&home, &m.id, &failure(CauseKind::Unknown, false), T0),
            Act::Asked(_)
        ));
    }
    // Which question an answer is for: by number, or the only open one.
    assert_eq!(answered(&home, "acme", Some(2)), Some((2, b.id.clone())));
    assert_eq!(answered(&home, "acme", None), None);
    assert_eq!(answered(&home, "acme", Some(9)), None);
    assert_eq!(open_stuck_questions(&home, "acme"), [1, 2, 3]);

    // Not an option: refused, nothing claimed.
    assert!(answer(&home, &rex, "acme", 1, "maybe", "owner").is_err());
    assert!(asked(&home)[0].is_open());

    assert!(answer(&home, &rex, "acme", 1, "park", "owner").is_ok());
    assert_eq!(lane_of(&home, &a.id, &TaskState::Failed), Lane::Parked);

    assert!(answer(&home, &rex, "acme", 2, "close", "owner").is_ok());
    let closed = load(&home, &b.id);
    assert!(closed.done.is_some());
    assert!(closed_by_owner(&closed));
    assert_eq!(lane_of(&home, &b.id, &TaskState::Failed), Lane::Settled);

    // Recover is not offered for a role kitchn does not restart: refused
    // before anything is taken, the question open.
    let err = answer(&home, &rex, "acme", 3, "recover", "owner")
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
    assert!(err.contains("answer one of 1) park, 2) close"), "{err}");
    let qs = asked(&home);
    assert!(!qs[0].is_open() && !qs[1].is_open());
    assert_eq!(qs[0].answered_by.as_deref(), Some("owner"));
    assert!(qs[2].is_open());
    assert_eq!(open_stuck_questions(&home, "acme"), [3]);
    // An answered question is refused a second answer.
    assert!(answer(&home, &rex, "acme", 1, "close", "owner").is_err());
}

#[test]
fn choices_follow_the_options_offered() {
    let all = [RECOVER.to_owned(), PARK.to_owned(), CLOSE.to_owned()];
    let some = [PARK.to_owned(), CLOSE.to_owned()];
    assert_eq!(Choice::of("Recover", &all).ok(), Some(Choice::Recover));
    assert_eq!(Choice::of(" 2 ", &all).ok(), Some(Choice::Park));
    assert_eq!(Choice::of("3", &all).ok(), Some(Choice::Close));
    assert_eq!(Choice::of("close.", &all).ok(), Some(Choice::Close));
    // Numbers count among the options this question offers.
    assert_eq!(Choice::of("1", &some).ok(), Some(Choice::Park));
    assert_eq!(Choice::of("2", &some).ok(), Some(Choice::Close));
    assert!(Choice::of("3", &some).is_err());
    assert!(Choice::of("0", &some).is_err());
    // A word it does not offer is refused.
    assert!(Choice::of("recover", &some).is_err());
    assert!(Choice::of("restart it", &all).is_err());
    assert!(Choice::of("", &all).is_err());
}

/// Records an ordinary sous-chef question about `about`, as `kitchn ask`
/// would: no incident.
fn plain_question(home: &Home, text: &str, about: &str) -> u32 {
    let options = [RECOVER.to_owned(), PARK.to_owned(), CLOSE.to_owned()];
    kitchn_core::record_question(
        home,
        &TaskId::new("acme-sous").unwrap_or_else(|e| unreachable!("{e}")),
        Asking {
            text,
            options: &options,
            recommended: None,
            action: Some(AskAction::Restart),
            about: Some(about),
            incident: None,
            why: None,
            notes: &[],
        },
        T1,
    )
    .unwrap_or_else(|e| unreachable!("{e}"))
    .n
}

#[test]
fn a_stuck_question_names_its_incident_and_acts_only_on_it() {
    let (tmp, home) = house();
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let a = cook(&home, "acme-i1");
    let other = cook(&home, "acme-i2");
    assert_eq!(
        settle(&home, &a.id, &failure(CauseKind::Unknown, false), T0),
        Act::Asked(1)
    );
    let q = asked(&home).remove(0);
    assert_eq!(
        q.incident,
        Some(kitchn_core::IncidentRef {
            task: a.id.clone(),
            run: format!("acme-i1@{T0}"),
            n: 1
        })
    );
    // Words alike, but no incident recorded: not a stuck question, and
    // the answer path does not act on it.
    let n = plain_question(&home, "acme-i2 is stuck: unknown", other.id.as_str());
    assert_eq!(answered(&home, "acme", Some(n)), None);
    let err = answer(&home, &rex, "acme", n, "close", "owner")
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
    assert!(err.contains("is not about a stuck task"), "{err}");
    assert!(load(&home, &other.id).done.is_none());
    // The task's failure changed since it was asked (a later incident):
    // nothing applied.
    home.update(&a.id, |m| {
        if let Some(mut i) = open(m) {
            i.n = 2;
            put(m, &i);
        }
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    let err = answer(&home, &rex, "acme", 1, "close", "owner")
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
    assert!(err.contains("no longer matches"), "{err}");
    assert!(load(&home, &a.id).done.is_none());
    assert!(asked(&home)[0].is_open());
}

#[test]
fn a_task_of_another_project_is_never_acted_on() {
    let (tmp, home) = house();
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let theirs = task(
        &home,
        "zeta-i1",
        "cook",
        &serde_json::json!({"root": "/work/zeta", "repo": "zeta/app"}),
    );
    assert!(matches!(
        settle(&home, &theirs.id, &failure(CauseKind::Unknown, false), T0),
        Act::Asked(_)
    ));
    // Copied under acme's sous-chef, as if it were acme's to settle.
    let q = kitchn_core::questions(
        &home,
        &TaskId::new("zeta-sous").unwrap_or_else(|e| unreachable!("{e}")),
    )
    .remove(0);
    let options = q.options.clone();
    kitchn_core::record_question(
        &home,
        &TaskId::new("acme-sous").unwrap_or_else(|e| unreachable!("{e}")),
        Asking {
            text: &q.text,
            options: &options,
            recommended: None,
            action: Some(AskAction::Restart),
            about: q.about.as_deref(),
            incident: q.incident.as_ref(),
            why: None,
            notes: &[],
        },
        T1,
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    let err = answer(&home, &rex, "acme", 1, "close", "owner")
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
    assert!(err.contains("zeta's, not acme's"), "{err}");
    assert!(load(&home, &theirs.id).done.is_none());
}

#[test]
fn a_second_answer_is_refused_while_the_first_holds_the_task() {
    let (tmp, home) = house();
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let a = cook(&home, "acme-i1");
    assert_eq!(
        settle(&home, &a.id, &failure(CauseKind::Unknown, false), T0),
        Act::Asked(1)
    );
    {
        // Another answer or recover holds the task: refused, nothing taken.
        let _first = claim_task(&home, &a.id).unwrap_or_else(|e| unreachable!("{e}"));
        let err = answer(&home, &rex, "acme", 1, "park", "owner")
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(
            err.contains("is being recovered, parked or closed"),
            "{err}"
        );
        assert!(asked(&home)[0].answer.is_none());
    }
    // An answer cut short after it was taken: only that choice finishes it.
    home.update(&a.id, |m| {
        if let Some(mut i) = open(m) {
            i.decided = Some(Decided {
                q: 1,
                choice: Choice::Park,
                at: T1.into(),
            });
            put(m, &i);
        }
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    let err = answer(&home, &rex, "acme", 1, "close", "owner")
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
    assert!(err.contains("is being applied as \"park\""), "{err}");
    assert!(load(&home, &a.id).done.is_none());
    assert!(answer(&home, &rex, "acme", 1, "park", "owner").is_ok());
    assert_eq!(lane_of(&home, &a.id, &TaskState::Failed), Lane::Parked);
    let q = &asked(&home)[0];
    assert_eq!((q.answer.as_deref(), q.is_open()), (Some("park"), false));
}

#[test]
fn an_answer_whose_action_already_ran_is_only_delivered() {
    let (tmp, home) = house();
    // Rex refuses everything: any launch would fail.
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let first = task(
        &home,
        "acme-i1-inspect-1",
        "inspector",
        &serde_json::json!({"subject": "acme-i1"}),
    );
    assert_eq!(
        settle(&home, &first.id, &failure(CauseKind::Unknown, false), T0),
        Act::Asked(1)
    );
    // Its next round was started for it before the answer was cut short.
    task(
        &home,
        "acme-i1-inspect-2",
        "inspector",
        &serde_json::json!({"subject": "acme-i1", "retry_of": "acme-i1-inspect-1"}),
    );
    assert_eq!(
        later_round(&home, &load(&home, &first.id))
            .ok()
            .flatten()
            .map(|t| t.to_string()),
        Some("acme-i1-inspect-2".to_owned())
    );
    assert!(answer(&home, &rex, "acme", 1, "recover", "owner").is_ok());
    let m = load(&home, &first.id);
    assert_eq!(
        latest(&m).and_then(|i| i.closed).map(|c| c.by),
        Some(Ending::Recovered)
    );
    assert!(!asked(&home)[0].is_open());
}

#[test]
fn an_incident_reads_back_as_written() {
    let incident = Incident {
        n: 2,
        cause: Cause {
            kind: CauseKind::Quota,
            line: Some("429".into()),
        },
        at: T0.into(),
        run: T0.into(),
        start_failure: true,
        on: Stuck::Failed,
        retried: Some(Retried {
            at: T0.into(),
            how: Retry::OtherAgent {
                agent: Agent::Claude,
            },
            block: Some("block:1".into()),
            launched: None,
        }),
        asked: None,
        decided: Some(Decided {
            q: 3,
            choice: Choice::Recover,
            at: T1.into(),
        }),
        closed: None,
    };
    let v = serde_json::to_value(&incident).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        v["retried"]["how"],
        serde_json::json!({"kind": "other-agent", "agent": "claude"})
    );
    assert_eq!(v["cause"]["kind"], "quota");
    assert_eq!(v["decided"]["choice"], "recover");
    // A failure, the incidents written before holds, writes no kind.
    assert!(v.get("on").is_none(), "{v}");
    let back: Incident = serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back, incident);
    let held = Incident {
        on: Stuck::Held {
            prompt: "permission".into(),
        },
        ..incident
    };
    let v = serde_json::to_value(&held).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        v["on"],
        serde_json::json!({"kind": "held", "prompt": "permission"})
    );
    let back: Incident = serde_json::from_value(v).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back, held);
    // A record with junk in its place has no incident.
    let (_t, home) = house();
    let m = task(
        &home,
        "acme-i9",
        "cook",
        &serde_json::json!({"incident": "x"}),
    );
    assert_eq!(latest(&m), None);
}

#[test]
fn a_failure_seen_before_a_restart_is_dropped() {
    let (_t, home) = house();
    let m = cook(&home, "acme-i1");
    let mut f = failure(CauseKind::Model, true);
    f.seen = Seen::of(&home, &m);
    // Started again in another pane since it was seen failing.
    moved(&home, &m.id, "block:2");
    assert_eq!(settle_seen(&home, &m.id, &f, T1), Act::Nothing);
    // Or in the same pane, as a new run.
    moved(&home, &m.id, "block:1");
    home.update(&m.id, |m| {
        m.extra.insert(RUN_STARTED_AT.into(), T1.into());
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(settle_seen(&home, &m.id, &f, T1), Act::Nothing);
    assert_eq!(latest(&load(&home, &m.id)), None);
    assert!(asked(&home).is_empty());
    // Seen in the run and pane it is in: settled.
    f.seen = Seen::of(&home, &load(&home, &m.id));
    assert!(matches!(settle_seen(&home, &m.id, &f, T1), Act::Retry(_)));
}

#[test]
fn each_failure_stays_on_its_run_in_the_ledger() {
    let (_t, home) = house();
    let m = cook(&home, "acme-i1");
    let started = |nanos: u128| {
        let run = kitchn_core::RunId::new(m.id.clone(), nanos);
        kitchn_core::record_run(
            &home,
            &kitchn_core::RunEntry::Started(kitchn_core::RunStarted {
                at: T0.into(),
                run: run.clone(),
                role: kitchn_core::RunRole::Cook,
                agent: Agent::Codex,
                model: None,
                inspects: None,
            }),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        run
    };
    let first = started(1);
    assert_eq!(
        settle(&home, &m.id, &failure(CauseKind::Unknown, false), T0),
        Act::Asked(1)
    );
    {
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        close_held(&home, &held, &m.id, Ending::Recovered, None, T1)
            .unwrap_or_else(|e| unreachable!("{e}"));
    }
    let second = started(2);
    assert!(matches!(
        settle(&home, &m.id, &failure(CauseKind::Quota, true), LATE),
        Act::Retry(_)
    ));
    let failed: Vec<(String, u32, String)> = kitchn_core::read_runs(&home)
        .unwrap_or_else(|e| unreachable!("{e}"))
        .entries
        .into_iter()
        .filter_map(|e| match e {
            kitchn_core::RunEntry::Failed(f) => Some((f.run.to_string(), f.incident, f.kind)),
            kitchn_core::RunEntry::Started(_) | kitchn_core::RunEntry::Ended(_) => None,
        })
        .collect();
    assert_eq!(
        failed,
        [
            (first.to_string(), 1, "unknown".to_owned()),
            (second.to_string(), 2, "quota".to_owned())
        ]
    );
    // The question names the run it asks about.
    assert_eq!(
        asked(&home)[0].incident.as_ref().map(|i| i.run.clone()),
        Some(first.to_string())
    );
}

#[test]
fn a_cook_recovery_cut_short_after_its_new_pane_is_finished_by_the_same_answer() {
    let (tmp, home) = house();
    // Rex refuses everything: a second launch would fail.
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let m = cook(&home, "acme-i1");
    assert_eq!(
        settle(&home, &m.id, &failure(CauseKind::Unknown, false), T0),
        Act::Asked(1)
    );
    // The first answer took recover and opened the cook's new pane, then
    // stopped before closing the incident and delivering the answer.
    {
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        kitchn_core::claim_answer(
            &home,
            &held,
            &TaskId::new("acme-sous").unwrap_or_else(|e| unreachable!("{e}")),
            Pick::One(1),
            "recover",
            "owner",
            T1,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
    }
    home.update(&m.id, |m| {
        if let Some(mut i) = open(m) {
            i.decided = Some(Decided {
                q: 1,
                choice: Choice::Recover,
                at: T1.into(),
            });
            put(m, &i);
        }
        m.block = kitchn_core::BlockId::new("block:2").ok();
        m.extra.insert(kitchn_core::RESUMED_AT.into(), LATE.into());
    })
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(asked(&home)[0].is_open(), "still being delivered");
    // The same answer again: nothing launched, the answer completes.
    let again = answer(&home, &rex, "acme", 1, "recover", "owner").map_err(|e| format!("{e:#}"));
    assert!(again.is_ok(), "{again:?}");
    let after = load(&home, &m.id);
    assert_eq!(
        latest(&after).and_then(|i| i.closed).map(|c| c.by),
        Some(Ending::Recovered)
    );
    assert_eq!(
        after.block.as_ref().map(kitchn_core::BlockId::as_str),
        Some("block:2")
    );
    assert!(!asked(&home)[0].is_open());
    assert!(
        !crate::test_rex::calls(tmp.path()).contains("window new"),
        "{}",
        crate::test_rex::calls(tmp.path())
    );
}

/// The watcher recorded `state` for the task, first seen `at`.
fn observe(home: &Home, id: &TaskId, state: &TaskState, at: &str) {
    let v = serde_json::json!({"state": state, "cause": "rex status blocked", "at": at});
    std::fs::write(
        home.task_dir(id).join(crate::status::OBSERVED),
        v.to_string(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
}

/// A recorded look at the task held in `state`, at `now`.
fn look_held(home: &Home, id: &TaskId, state: &TaskState, now: &str) {
    let on = Stuck::held(state).unwrap_or_else(|| unreachable!("{state} holds nothing"));
    hold(home, &load(home, id), state, on, now).unwrap_or_else(|e| unreachable!("{e}"));
}

fn blocked(kind: &str) -> TaskState {
    TaskState::Blocked(kind.into())
}

#[test]
fn only_a_prompt_nobody_waits_on_holds_a_task() {
    for kind in ["permission", "trust", "stalled", "unknown", "input"] {
        assert_eq!(
            Stuck::held(&blocked(kind)),
            Some(Stuck::Held {
                prompt: kind.into()
            })
        );
    }
    // A question to the sous-chef, a plan before the owner: on a list.
    for state in [
        blocked("question"),
        blocked("owner"),
        TaskState::Working,
        TaskState::Starting,
        TaskState::Done,
        TaskState::Failed,
    ] {
        assert_eq!(Stuck::held(&state), None, "{state}");
    }
}

#[test]
fn a_pane_held_at_a_prompt_is_asked_about_once_past_its_patience() {
    let (tmp, home) = house();
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let m = cook(&home, "acme-i1");
    let permission = blocked("permission");
    observe(&home, &m.id, &permission, T0);
    // Within its patience: the owner may answer it in the tab.
    look_held(&home, &m.id, &permission, T1);
    assert!(asked(&home).is_empty());
    assert_eq!(latest(&load(&home, &m.id)), None);
    for _ in 0..3 {
        look_held(&home, &m.id, &permission, LATE);
    }
    let qs = asked(&home);
    assert_eq!(qs.len(), 1, "{qs:?}");
    let q = &qs[0];
    // Its agent runs: recover is not offered.
    assert_eq!(q.options, ["park", "close"]);
    assert_eq!(q.recommended, None);
    assert!(
        q.text.starts_with(
            "acme-i1 is stuck: held at a permission prompt in its tab. answer it in its tab"
        ),
        "{}",
        q.text
    );
    assert_eq!(
        q.incident.as_ref().map(|k| k.run.clone()),
        Some(format!("acme-i1@{T0}"))
    );
    let incident = open(&load(&home, &m.id)).unwrap_or_else(|| unreachable!());
    assert_eq!(
        shown_cause(&load(&home, &m.id)).as_deref(),
        Some("held at a permission prompt in its tab")
    );
    // Its run did not fail: nothing in the ledger.
    assert!(kitchn_core::read_runs(&home).map_or(true, |l| l.entries.is_empty()));
    // It lasts while the pane is held, and ends once it moves on.
    assert_eq!(ending_of(&incident, &permission), None);
    assert_eq!(ending_of(&incident, &blocked("trust")), None);
    // Its run failing ends it: the failure is an incident of its own.
    assert_eq!(
        ending_of(&incident, &TaskState::Failed),
        Some(Ending::Superseded)
    );
    for state in [
        TaskState::Working,
        TaskState::Done,
        TaskState::Starting,
        blocked("question"),
    ] {
        assert_eq!(
            ending_of(&incident, &state),
            Some(Ending::Resumed),
            "{state}"
        );
    }
    {
        let held = home.lock().unwrap_or_else(|e| unreachable!("{e}"));
        close_held(&home, &held, &m.id, Ending::Resumed, None, LATE)
            .unwrap_or_else(|e| unreachable!("{e}"));
    }
    assert!(!asked(&home)[0].is_open());
    // Held again later: a new incident, with its own question.
    observe(&home, &m.id, &permission, LATE);
    look_held(&home, &m.id, &permission, LATE);
    assert_eq!(asked(&home).len(), 1);
    look_held(&home, &m.id, &permission, "2026-12-21T12:00:00Z");
    let qs = asked(&home);
    assert_eq!(qs.len(), 2, "{qs:?}");
    assert_eq!(
        qs[1].incident.as_ref().map(|k| (k.run.clone(), k.n)),
        Some((format!("acme-i1@{LATE}"), 2))
    );
    // Closed by the owner: out of the stuck lane though its pane is held.
    assert_eq!(lane_of(&home, &m.id, &permission), Lane::NeedsYou);
    assert!(answer(&home, &rex, "acme", 2, "close", "owner").is_ok());
    assert_eq!(lane_of(&home, &m.id, &permission), Lane::Settled);
    look_held(&home, &m.id, &permission, "2026-12-21T13:00:00Z");
    assert_eq!(asked(&home).len(), 2);
}

#[test]
fn a_held_pane_already_followed_or_set_aside_asks_nothing() {
    let (_t, home) = house();
    let permission = blocked("permission");
    // A failure's retry at work in a pane now held: that incident stands.
    let retrying = cook(&home, "acme-i1");
    assert!(matches!(
        settle(&home, &retrying.id, &failure(CauseKind::Quota, true), T0),
        Act::Retry(_)
    ));
    let parked = cook(&home, "acme-i2");
    assert!(park_in(&home, &parked.id, "on hold", None).unwrap_or_else(|e| unreachable!("{e}")));
    // Never recorded held: how long it has been is unknown.
    let unseen = cook(&home, "acme-i3");
    for m in [&retrying, &parked] {
        observe(&home, &m.id, &permission, T0);
    }
    observe(&home, &unseen.id, &blocked("trust"), T0);
    for m in [&retrying, &parked, &unseen] {
        look_held(&home, &m.id, &permission, LATE);
    }
    assert!(asked(&home).is_empty());
    assert_eq!(latest(&load(&home, &parked.id)), None);
    assert_eq!(latest(&load(&home, &unseen.id)), None);
}

#[test]
fn a_held_pane_that_fails_trades_its_question_for_the_failures() {
    let (tmp, home) = house();
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let m = task(
        &home,
        "acme-i1-inspect-1",
        "inspector",
        &serde_json::json!({}),
    );
    let trust = blocked("trust");
    observe(&home, &m.id, &trust, T0);
    look_held(&home, &m.id, &trust, LATE);
    assert_eq!(asked(&home)[0].options, ["park", "close"]);
    // Its pane is gone, with no result: the run failed.
    let gone = Observation {
        state: TaskState::Failed,
        cause: kitchn_core::Cause::PaneGone,
        result: Mark::Missing,
    };
    for _ in 0..2 {
        follow_in(&home, &rex, &load(&home, &m.id), &gone, &TaskState::Failed)
            .unwrap_or_else(|e| unreachable!("{e:#}"));
    }
    let qs = asked(&home);
    assert_eq!(qs.len(), 2, "{qs:?}");
    // The hold's question withdrawn by kitchn; the failure's open, with
    // recover.
    assert_eq!(qs[0].answered_by.as_deref(), Some("kitchn"));
    assert!(qs[1].is_open());
    assert_eq!(qs[1].options, ["recover", "park", "close"]);
    assert!(
        qs[1]
            .text
            .starts_with("acme-i1-inspect-1 is stuck: unknown"),
        "{}",
        qs[1].text
    );
    let incident = open(&load(&home, &m.id)).unwrap_or_else(|| unreachable!());
    assert_eq!((incident.n, incident.on), (2, Stuck::Failed));
}

#[test]
fn a_turn_a_lost_connection_cut_gets_continue_once_then_the_owner() {
    let (tmp, home) = house();
    let m = task(
        &home,
        "acme-i9",
        "cook",
        &serde_json::json!({ "agent": "claude" }),
    );
    let rex = crate::test_rex::script(
        tmp.path(),
        "  'block inspect'*) exit 0 ;;\n  'send '*|'send-key '*) exit 0 ;;",
    );
    let calls = || std::fs::read_to_string(tmp.path().join("calls")).unwrap_or_default();
    let interrupted = TaskState::Blocked(kitchn_core::INTERRUPTED.into());
    assert_eq!(resume_interrupted(&home, &rex, &m).ok(), Some(true));
    assert!(
        calls().contains("send -s block:1 -b block:1 continue"),
        "{}",
        calls()
    );
    // Once per run: still cut, kitchn types nothing more and the owner is
    // asked once its patience runs out.
    let again = load(&home, &m.id);
    assert_eq!(resume_interrupted(&home, &rex, &again).ok(), Some(false));
    assert_eq!(calls().matches(" continue").count(), 1);
    assert!(Stuck::held(&interrupted).is_some());
    assert!(
        asked(&home).is_empty(),
        "nobody asked for a lost connection"
    );
    // A new run is owed its own continue.
    let mut later = again;
    later
        .extra
        .insert(RUN_STARTED_AT.into(), "2026-12-21T12:00:00Z".into());
    assert!(continue_due(&later, &run_of(&home, &later)));
}

#[test]
fn a_continue_left_unsent_is_never_typed_again_for_its_run() {
    let (tmp, home) = house();
    let m = task(
        &home,
        "acme-i9",
        "cook",
        &serde_json::json!({ "agent": "codex" }),
    );
    let d = tmp.path().display();
    let prompt = crate::test_rex::PROMPT;
    let draft = prompt.replace("❯\u{a0}\n", "❯\u{a0}continue\n");
    let write = |name: &str, text: &str| {
        std::fs::write(tmp.path().join(name), text).unwrap_or_else(|e| unreachable!("{e}"));
    };
    write("screen", prompt);
    write("prompt", prompt);
    write("draft", &draft);
    let rex = crate::test_rex::script(
        tmp.path(),
        &format!(
            "  'block inspect'*) exit 0 ;;\n  capture*) cat '{d}/screen'; exit 0 ;;\n  'send -s'*) cp '{d}/draft' '{d}/screen'; exit 0 ;;\n  *' enter') [ -e '{d}/takes' ] && cp '{d}/prompt' '{d}/screen'; exit 0 ;;"
        ),
    );
    let calls = || std::fs::read_to_string(tmp.path().join("calls")).unwrap_or_default();
    assert_eq!(resume_interrupted(&home, &rex, &m).ok(), Some(false));
    let unsent = load(&home, &m.id);
    assert!(!continue_due(&unsent, &run_of(&home, &unsent)), "not again");
    // Even once its prompt is empty: the owner is asked instead.
    write("screen", prompt);
    write("takes", "");
    assert_eq!(resume_interrupted(&home, &rex, &unsent).ok(), Some(false));
    assert_eq!(
        calls().matches("-b block:1 continue").count(),
        1,
        "{}",
        calls()
    );
}

#[test]
fn a_restart_closes_the_pane_only_after_the_order_being_given_to_it() {
    let (tmp, home) = house();
    let wt = tmp.path().join("wt");
    std::fs::create_dir_all(&wt).unwrap_or_else(|e| unreachable!("{e}"));
    let m = task(
        &home,
        "acme-i1",
        "cook",
        &serde_json::json!({"worktree": wt, "repo": "local/acme"}),
    );
    std::fs::write(home.task_dir(&m.id).join("brief.md"), "Count the stock")
        .unwrap_or_else(|e| unreachable!("{e}"));
    // Its agent has exited. The close is refused, which ends the restart
    // before it opens a tab.
    let cases = format!(
        "{}\n  'block call'*process) echo '{{\"last_exit\":{{\"exit_code\":1}},\"child\":null,\"foreground\":null}}'; exit 0 ;;\n  'block close'*) exit 1 ;;\n  *) exit 0 ;;",
        crate::test_rex::slow_look(tmp.path())
    );
    let rex = crate::test_rex::script(tmp.path(), &cases);
    std::thread::scope(|s| {
        let order = s.spawn(|| {
            let lines = LineLock::take(&home, &m.id)?;
            let line = crate::orders::Line::new(crate::orders::Weight::Order, "rebase");
            crate::orders::give(&home, &rex, &lines, &m, line)
        });
        crate::test_rex::typing(tmp.path());
        let restart = s.spawn(|| fresh_cook(&home, &rex, &m, Agent::Codex, None));
        std::thread::sleep(Duration::from_millis(300));
        crate::test_rex::let_go(tmp.path());
        assert!(matches!(
            order.join(),
            Ok(Ok(crate::orders::Given::Typed { .. }))
        ));
        assert!(matches!(restart.join(), Ok(Err(_))));
    });
    let calls = crate::test_rex::calls(tmp.path());
    let at = |call: &str| {
        calls
            .find(call)
            .unwrap_or_else(|| unreachable!("{call}: {calls}"))
    };
    assert!(at("rebase") < at("block close"), "{calls}");
}

#[test]
fn a_task_closed_while_its_run_failure_is_typed_waits_for_it() {
    let (tmp, home) = house();
    let rex = crate::test_rex::script(tmp.path(), "  *) exit 1 ;;");
    let m = cook(&home, "acme-i1");
    assert!(matches!(
        settle(&home, &m.id, &failure(CauseKind::Unknown, false), T0),
        Act::Asked(_)
    ));
    // Held by the outbox from its last look at the done mark until the
    // failure is typed.
    let lines = LineLock::take(&home, &m.id).unwrap_or_else(|e| unreachable!("{e:#}"));
    std::thread::scope(|s| {
        let closing = s.spawn(|| answer(&home, &rex, "acme", 1, "close", "owner").is_ok());
        std::thread::sleep(Duration::from_millis(300));
        assert!(load(&home, &m.id).done.is_none(), "closed under the line");
        drop(lines);
        assert!(closing.join().unwrap_or(false));
    });
    assert!(closed_by_owner(&load(&home, &m.id)));
}

/// A Rex whose block:1 is a restored shell on the first look and says
/// `second` from then on; each close is a line in `closed`.
fn shell_then(dir: &std::path::Path, second: &str) -> RexCli {
    let shell = r#"{"child":{"pid":7},"foreground":{"pid":8,"name":"zsh","argv0":"-zsh"}}"#;
    let d = dir.display();
    crate::test_rex::script(
        dir,
        &format!(
            "  'block inspect'*) exit 0 ;;\n  *block:1*process) if [ -e '{d}/looked' ]; then echo '{second}'; else : > '{d}/looked'; echo '{shell}'; fi; exit 0 ;;\n  'block close'*) echo closed >> '{d}/closed'; exit 0 ;;"
        ),
    )
}

#[test]
fn a_restored_shell_is_closed_only_when_a_second_look_still_finds_it() {
    let house = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let meta = cook(&Home::new(house.path()), "c");
    // Rex brought the agent back between the two looks.
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let claude = r#"{"child":{"pid":7},"foreground":{"pid":8,"name":"claude","argv0":"claude"}}"#;
    let refused = free_pane(&shell_then(tmp.path(), claude), &meta)
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(refused.contains("no longer only a shell"), "{refused}");
    assert!(!tmp.path().join("closed").exists(), "nothing closed");
    // It stayed a shell.
    let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
    let shell = r#"{"child":{"pid":7},"foreground":{"pid":8,"name":"zsh","argv0":"-zsh"}}"#;
    assert!(free_pane(&shell_then(tmp.path(), shell), &meta).is_ok());
    assert!(tmp.path().join("closed").exists(), "closed");
}
