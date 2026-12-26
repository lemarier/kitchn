//! Whether a planner works or waits. A planner stays in its tab for as long
//! as its plan is open, and ends its turn to wait for its inspection or an
//! answer: [`stand`] tells that from work, by its hooks' records and what it
//! runs. The lanes of `kitchn status` and the board, and the seats admission
//! counts, all come from it. A cook waits here for one thing only: the
//! answer to its question, given and not typed into its tab yet.

use std::fmt;

use anyhow::{Context, Result};
use kitchn_core::{Home, ORDER_AT, RESUMED_AT, Rex, Role, TaskId, TaskMeta, TaskState};

use crate::lane::Lane;
use crate::message::Waits;
use crate::procs::Proc;

/// Where a planner whose turn ended stands, or a cook that has not got the
/// answer it asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stand {
    /// Something of its own still runs.
    Working,
    /// Nothing of its own runs.
    Waiting(On),
}

/// What a planner, or a cook, waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum On {
    /// The inspection of its plan.
    Inspection(TaskId),
    /// The answer to its question of this number.
    Answer(u32),
    /// The answer to its question, given and not typed yet, and why not.
    Delivery(Waits),
    /// Nothing kitchn knows of: it goes on when it is told to.
    Order,
}

impl fmt::Display for On {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inspection(id) => write!(f, "its inspection {id}"),
            Self::Answer(n) => write!(f, "the answer to its Q{n}"),
            Self::Delivery(waits) => write!(f, "its answer, not typed yet: {waits}"),
            Self::Order => f.write_str("its next order"),
        }
    }
}

impl fmt::Display for Stand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Working => f.write_str("working"),
            Self::Waiting(On::Delivery(waits)) => f.write_str(&crate::ask::waiting_line(*waits)),
            Self::Waiting(on @ (On::Inspection(_) | On::Answer(_) | On::Order)) => {
                write!(f, "waiting for {on}")
            }
        }
    }
}

impl Stand {
    /// Its lane.
    #[must_use]
    pub const fn lane(&self) -> Lane {
        match self {
            Self::Working => Lane::Working,
            Self::Waiting(_) => Lane::Waiting,
        }
    }

    /// What it waits for, when it does.
    #[must_use]
    pub const fn waits_for(&self) -> Option<&On> {
        match self {
            Self::Working => None,
            Self::Waiting(on) => Some(on),
        }
    }
}

/// Where `meta`, read in `state`, stands when it is a planner whose turn
/// ended. `None` leaves it to its state: another role, a planner in the
/// middle of a turn, settled or set aside, or one whose turn or processes
/// cannot be read, which may be busy. A planner with a plan and nothing
/// kitchn knows of to wait for keeps `blocked:owner`: the owner looks at it.
///
/// A cook at its prompt whose answer still waits to be typed stands waiting
/// for it: with its question answered it would read as working. A cook whose
/// report says it is blocked has finished, and that stands first: the
/// sous-chef reads the report, whatever waits to be typed.
pub fn stand(home: &Home, rex: &impl Rex, meta: &TaskMeta, state: &TaskState) -> Option<Stand> {
    stand_with(home, rex, meta, state, &|| {
        crate::procs::own_work_of(home, rex, meta)
    })
}

/// [`stand`], with what its pane runs read by `work`.
fn stand_with(
    home: &Home,
    rex: &impl Rex,
    meta: &TaskMeta,
    state: &TaskState,
    work: &dyn Fn() -> Result<Vec<Proc>>,
) -> Option<Stand> {
    if meta.role == Role::Cook {
        return (*state == TaskState::Working
            && !crate::lane::record_settles(meta)
            && crate::lane::aside(meta).is_none())
        .then(|| undelivered(home, meta))
        .flatten()
        .filter(|_| at_its_prompt(rex, meta))
        .map(|waits| Stand::Waiting(On::Delivery(waits)));
    }
    let open_ended = match state {
        TaskState::Working => true,
        TaskState::Blocked(kind) => kind == "owner" || kind == "question",
        TaskState::Starting | TaskState::Done | TaskState::Failed => false,
    };
    if meta.role != Role::Gardener
        || !open_ended
        || crate::lane::record_settles(meta)
        || crate::lane::aside(meta).is_some()
        || !turn_over(home, meta)
        || !at_its_prompt(rex, meta)
    {
        return None;
    }
    if runs_something(home, rex, meta, work).ok()? {
        return Some(Stand::Working);
    }
    let on = waits_on(home, rex, meta);
    match (on, state) {
        (On::Order, TaskState::Blocked(_)) => None,
        (on, _) => Some(Stand::Waiting(on)),
    }
}

/// Whether `meta`, in `state`, holds one of the house's seats.
pub fn holds_seat(home: &Home, rex: &impl Rex, meta: &TaskMeta, state: &TaskState) -> bool {
    stand(home, rex, meta, state).map_or(state.is_live(), |s| s == Stand::Working)
}

/// Whether its hooks say its last turn ended, and nothing since says it
/// went on: no turn, command or subagent of its own started, no command of
/// its own ended, no order typed. A subagent that ends late is no new turn.
/// False when they recorded no start or no readable end.
fn turn_over(home: &Home, meta: &TaskMeta) -> bool {
    let Some(turn) = crate::hook::last_turn(home, &meta.id)
        .filter(|t| kitchn_core::unix_nanos_from_utc(&t.at).is_some())
    else {
        return false;
    };
    let Some(prompt) = crate::hook::last_prompt_at(home, &meta.id) else {
        return false;
    };
    ![
        Some(prompt),
        crate::hook::last_own_run_at(home, &meta.id),
        meta.extra_str(ORDER_AT),
        meta.extra_str(RESUMED_AT),
    ]
    .iter()
    .flatten()
    .any(|at| crate::hook::later_than(at, &turn.at))
}

/// Whether Rex says its agent is at its prompt. An agent can start a turn
/// that no prompt hook records, when a command it left running ends.
fn at_its_prompt(rex: &impl Rex, meta: &TaskMeta) -> bool {
    meta.block.as_ref().is_some_and(|block| {
        rex.program_status(block).is_ok_and(|status| {
            status
                .as_ref()
                .and_then(kitchn_core::ProgramStatus::agent_record)
                .is_some_and(|r| matches!(r.state.as_str(), "idle" | "done"))
        })
    })
}

/// Whether something of the planner's own runs: a subagent, a job, its
/// research, or a process of its pane. An error when that cannot be read.
fn runs_something(
    home: &Home,
    rex: &impl Rex,
    meta: &TaskMeta,
    work: &dyn Fn() -> Result<Vec<Proc>>,
) -> Result<bool> {
    Ok(helper_runs(home, &meta.id)
        || crate::jobs::keeps_own(home, meta).is_some()
        || crate::wait_proc::waiting(home, &meta.id)
        || research_runs(home, rex, meta)?
        || !work()?.is_empty())
}

/// Whether a subagent of its runs, by its run log. A log that cannot be
/// read may name one, so it counts as one.
fn helper_runs(home: &Home, id: &TaskId) -> bool {
    crate::hook::task_log_checked(home, id)
        .map_or(true, |log| !crate::hook::live_helpers(&log).is_empty())
}

/// Whether one of the research runs its record names still runs.
fn research_runs(home: &Home, rex: &impl Rex, meta: &TaskMeta) -> Result<bool> {
    let Some(named) = meta.extra.get("research") else {
        return Ok(false);
    };
    let ids: Vec<TaskId> =
        serde_json::from_value(named.clone()).context("reading its research runs")?;
    for id in &ids {
        let run = home.load(id)?;
        if !run.is_open() {
            continue;
        }
        match kitchn_core::observe(home, &run, rex)? {
            TaskState::Starting | TaskState::Working | TaskState::Blocked(_) => return Ok(true),
            TaskState::Done | TaskState::Failed => {}
        }
    }
    Ok(false)
}

/// Why an answer given to `meta` is not typed yet, when one is not. A queue
/// that cannot be read says nothing here: the sweep that types it does.
fn undelivered(home: &Home, meta: &TaskMeta) -> Option<Waits> {
    crate::orders::any_answer_waits(home, &meta.id).ok()?
}

/// What a planner with nothing running waits for.
fn waits_on(home: &Home, rex: &impl Rex, meta: &TaskMeta) -> On {
    if let Some(waits) = undelivered(home, meta) {
        return On::Delivery(waits);
    }
    if let Some(inspection) = crate::heartbeat::running_inspection(home, rex, meta) {
        return On::Inspection(inspection.id);
    }
    kitchn_core::questions(home, &meta.id)
        .iter()
        .find(|q| q.is_open())
        .map_or(On::Order, |q| On::Answer(q.n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::{BlockId, ProgramStatus};
    use std::fs;

    /// A Rex whose panes' agents all report this state.
    struct Says(&'static str);

    impl Rex for Says {
        fn program_status(&self, _: &BlockId) -> kitchn_core::Result<Option<ProgramStatus>> {
            let json = serde_json::json!({"records": [{"state": self.0}]});
            Ok(serde_json::from_value(json).ok())
        }
        fn screen_tail(&self, _: &BlockId, _: usize) -> kitchn_core::Result<Option<String>> {
            Ok(None)
        }
    }

    fn ok<T, E: fmt::Display>(r: std::result::Result<T, E>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn task(home: &Home, json: serde_json::Value) -> TaskMeta {
        let meta: TaskMeta = ok(serde_json::from_value(json));
        ok(home.save(&meta));
        meta
    }

    fn write(home: &Home, id: &TaskId, file: &str, text: &str) {
        ok(fs::write(home.task_dir(id).join(file), text));
    }

    /// A planner whose turn began at 10:00 and ended at 10:05.
    fn planner() -> (tempfile::TempDir, Home, TaskMeta) {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let meta = task(
            &home,
            serde_json::json!({
                "id": "acme-plan-export", "role": "gardener", "repo": "acme/shop", "root": "/r",
                "agent": "claude", "block": "block:1", "research": [],
            }),
        );
        write(&home, &meta.id, "prompt.at", "2026-12-25T10:00:00.000Z");
        write(
            &home,
            &meta.id,
            "turn.json",
            r#"{"at": "2026-12-25T10:05:00.000Z", "message": "Over to you."}"#,
        );
        (tmp, home, meta)
    }

    fn blocked(kind: &str) -> TaskState {
        TaskState::Blocked(kind.into())
    }

    /// Where `meta` stands with nothing running in its pane.
    fn quiet(home: &Home, meta: &TaskMeta, state: &TaskState) -> Option<Stand> {
        stand_with(home, &Says("done"), meta, state, &|| Ok(Vec::new()))
    }

    #[test]
    fn a_planner_with_its_turn_over_and_nothing_running_waits_and_says_what_for() {
        let (_t, home, meta) = planner();
        let working = TaskState::Working;
        assert_eq!(
            quiet(&home, &meta, &working),
            Some(Stand::Waiting(On::Order))
        );
        // Its plan is written and nothing else is known: the owner looks.
        assert_eq!(quiet(&home, &meta, &blocked("owner")), None);

        let asking = kitchn_core::Asking::text("CSV or JSON?");
        ok(kitchn_core::record_question(
            &home,
            &meta.id,
            asking,
            "2026-12-25T10:04:00Z",
        ));
        let meta = ok(home.load(&meta.id));
        for state in [working, blocked("question"), blocked("owner")] {
            let seen = quiet(&home, &meta, &state);
            assert_eq!(seen, Some(Stand::Waiting(On::Answer(1))), "{state}");
            assert_eq!(seen.map(|s| s.lane()), Some(Lane::Waiting));
        }

        // Its inspection comes before the question.
        let inspection = task(
            &home,
            serde_json::json!({
                "id": "acme-plan-export-inspect-1", "role": "inspector", "repo": "acme/shop",
                "root": "/r", "agent": "codex", "block": "block:2", "subject": meta.id,
            }),
        );
        let seen = quiet(&home, &meta, &blocked("owner"));
        assert_eq!(
            seen.map(|s| s.to_string()).as_deref(),
            Some("waiting for its inspection acme-plan-export-inspect-1")
        );
        write(&home, &inspection.id, "inspection.md", "Verdict: sound");
        write(&home, &inspection.id, "exit.code", "0");
        assert_eq!(
            quiet(&home, &meta, &blocked("owner")),
            Some(Stand::Waiting(On::Answer(1)))
        );
    }

    /// Queues for `meta` the answer to its Q1, behind an order no prompt was free for.
    fn queue_answer(home: &Home, meta: &TaskMeta) {
        write(
            home,
            &meta.id,
            "orders.json",
            r#"[{"text": "Order: rebase", "weight": "order", "busy": "no-prompt"},
                {"text": "Answer (Q1): 5000", "weight": "news", "answers": 1}]"#,
        );
    }

    #[test]
    fn a_cook_at_its_prompt_waits_for_an_answer_not_typed_yet() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let mut cook = task(
            &home,
            serde_json::json!({
                "id": "acme-i9", "role": "cook", "repo": "acme/shop", "root": "/r",
                "agent": "codex", "block": "block:1",
            }),
        );
        let working = TaskState::Working;
        assert_eq!(quiet(&home, &cook, &working), None, "nothing waits");
        // An order that waits is no answer it asked for.
        write(
            &home,
            &cook.id,
            "orders.json",
            r#"[{"text": "Order: rebase", "weight": "order", "busy": "dialog"}]"#,
        );
        assert_eq!(quiet(&home, &cook, &working), None);

        queue_answer(&home, &cook);
        let seen = quiet(&home, &cook, &working);
        assert_eq!(
            seen.as_ref().map(ToString::to_string).as_deref(),
            Some("waiting to deliver: the pane shows no empty prompt")
        );
        assert_eq!(seen.map(|s| s.lane()), Some(Lane::Waiting));
        // In a turn it works, whatever waits; any other state is its own.
        let none = || Ok(Vec::new());
        assert_eq!(
            stand_with(&home, &Says("working"), &cook, &working, &none),
            None
        );
        for state in [TaskState::Done, TaskState::Failed, blocked("question")] {
            assert_eq!(quiet(&home, &cook, &state), None, "{state}");
        }
        write(&home, &cook.id, "orders.json", "{");
        assert_eq!(quiet(&home, &cook, &working), None, "unreadable");
        queue_answer(&home, &cook);
        cook.done = Some(kitchn_core::MarkedDone {
            at: "2026-12-25T10:01:00Z".into(),
            why: "merged".into(),
        });
        assert_eq!(quiet(&home, &cook, &working), None);
    }

    #[test]
    fn a_blocked_report_stands_before_an_answer_not_typed_yet() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let wt = tmp.path().join("wt");
        ok(fs::create_dir(&wt));
        let cook = task(
            &home,
            serde_json::json!({
                "id": "acme-i9", "role": "cook", "repo": "acme/shop", "root": wt,
                "worktree": wt, "agent": "codex", "block": "block:1",
            }),
        );
        queue_answer(&home, &cook);
        let seen = || {
            let state = ok(kitchn_core::state_of(&home, &cook, &Says("idle")));
            let stand = quiet(&home, &cook, &state);
            let lane =
                crate::lane::of_task(&home, &Says("idle"), &[], &cook, &state, stand.as_ref());
            (state, stand.is_some(), lane)
        };
        assert_eq!(seen(), (TaskState::Working, true, Lane::Waiting));
        ok(fs::write(
            wt.join(kitchn_core::COOK_REPORT),
            "Outcome: blocked\n",
        ));
        assert!(crate::ready::blocked(&home, &cook));
        assert_eq!(seen(), (TaskState::Done, false, Lane::Waiting));
    }

    #[test]
    fn a_planner_waits_for_its_answer_to_be_typed_before_anything_else() {
        let (_t, home, meta) = planner();
        queue_answer(&home, &meta);
        assert!(matches!(
            quiet(&home, &meta, &TaskState::Working),
            Some(Stand::Waiting(On::Delivery(_)))
        ));
    }

    #[test]
    fn a_planner_in_a_turn_is_left_to_its_state() {
        let (_t, home, mut meta) = planner();
        let working = TaskState::Working;
        // Rex says it works, though its hooks recorded no new turn.
        assert_eq!(
            stand_with(&home, &Says("working"), &meta, &working, &|| Ok(Vec::new())),
            None
        );
        // An order typed since, its turn not yet recorded.
        meta.extra
            .insert(ORDER_AT.into(), "2026-12-25T10:06:00.000Z".into());
        assert_eq!(quiet(&home, &meta, &working), None);
        meta.extra.remove(ORDER_AT);
        assert!(quiet(&home, &meta, &working).is_some());
        // A new turn, by a millisecond.
        write(&home, &meta.id, "prompt.at", "2026-12-25T10:05:00.001Z");
        assert_eq!(quiet(&home, &meta, &working), None);
    }

    #[test]
    fn a_planner_with_something_running_works() {
        let (_t, home, mut meta) = planner();
        let states = [TaskState::Working, blocked("owner"), blocked("question")];
        let build = || {
            Ok(vec![Proc {
                pid: 7,
                ppid: 1,
                secs: 60,
                cpu: 0.0,
                mem_mib: 1,
                command: "just bench".into(),
            }])
        };
        for state in &states {
            assert_eq!(
                stand_with(&home, &Says("idle"), &meta, state, &build),
                Some(Stand::Working)
            );
        }
        // Its research.
        let research = task(
            &home,
            serde_json::json!({
                "id": "acme-plan-export-research-codex", "role": "commis", "repo": "acme/shop",
                "root": "/r", "agent": "codex", "block": "block:3",
            }),
        );
        meta.extra
            .insert("research".into(), serde_json::json!([research.id]));
        assert_eq!(quiet(&home, &meta, &states[0]), Some(Stand::Working));
        write(&home, &research.id, "exit.code", "1");
        assert_eq!(
            quiet(&home, &meta, &states[0]),
            Some(Stand::Waiting(On::Order))
        );
        // A subagent, started in the turn that ended.
        write(
            &home,
            &meta.id,
            "runs.jsonl",
            r#"{"event":"subagent-start","id":"a1","at":"2026-12-25T10:04:00.000Z"}"#,
        );
        assert_eq!(quiet(&home, &meta, &states[0]), Some(Stand::Working));
    }

    #[test]
    fn what_cannot_be_read_leaves_a_planner_to_its_state() {
        let (_t, home, mut meta) = planner();
        let working = TaskState::Working;
        let unread = || Err(anyhow::anyhow!("ps failed"));
        assert_eq!(
            stand_with(&home, &Says("idle"), &meta, &working, &unread),
            None
        );
        meta.extra
            .insert("research".into(), serde_json::json!(["acme-gone"]));
        assert_eq!(quiet(&home, &meta, &working), None);
        meta.extra.remove("research");
        assert!(quiet(&home, &meta, &working).is_some());
        for turn in ["{", r#"{"at": "yesterday"}"#] {
            write(&home, &meta.id, "turn.json", turn);
            assert_eq!(quiet(&home, &meta, &working), None, "{turn}");
        }
        assert!(holds_seat(&home, &Says("idle"), &meta, &working));
    }

    #[test]
    fn an_unreadable_run_log_counts_as_something_running_and_a_missing_one_does_not() {
        let (_t, home, meta) = planner();
        let working = TaskState::Working;
        assert!(!home.task_dir(&meta.id).join("runs.jsonl").exists());
        assert_eq!(
            quiet(&home, &meta, &working),
            Some(Stand::Waiting(On::Order))
        );
        // Not text: there, and not readable as a log.
        ok(fs::write(
            home.task_dir(&meta.id).join("runs.jsonl"),
            [0xff, 0xfe],
        ));
        for state in [working, blocked("owner")] {
            assert_eq!(quiet(&home, &meta, &state), Some(Stand::Working), "{state}");
        }
    }

    #[test]
    fn a_helper_that_ends_after_the_turn_frees_the_seat_and_one_started_after_keeps_it() {
        let (_t, home, meta) = planner();
        let working = TaskState::Working;
        let log = |lines: &[&str]| write(&home, &meta.id, "runs.jsonl", &lines.join("\n"));
        let seat = || quiet(&home, &meta, &working).is_none_or(|s| s == Stand::Working);
        let started = r#"{"event":"subagent-start","id":"a1","at":"2026-12-25T10:04:00.000Z"}"#;
        let its_command = r#"{"event":"start","id":"t1","at":"2026-12-25T10:06:00.000Z","command":"rg csv","subagent":"a1"}"#;
        let its_result =
            r#"{"event":"end","id":"t1","at":"2026-12-25T10:06:01.000Z","subagent":"a1"}"#;
        let stopped = r#"{"event":"subagent-stop","id":"a1","at":"2026-12-25T10:07:00.000Z"}"#;
        log(&[started, its_command, its_result]);
        assert!(seat(), "its helper still runs");
        log(&[started, its_command, its_result, stopped]);
        assert_eq!(
            quiet(&home, &meta, &working),
            Some(Stand::Waiting(On::Order))
        );
        assert!(!seat());
        let next = r#"{"event":"subagent-start","id":"a2","at":"2026-12-25T10:08:00.000Z"}"#;
        log(&[started, stopped, next]);
        assert!(seat(), "a helper started since");
        // A command of its own that ended since: it went on.
        let own = r#"{"event":"end","id":"t2","at":"2026-12-25T10:08:00.000Z"}"#;
        log(&[started, stopped, own]);
        assert!(seat(), "its own command ended since");
    }

    #[test]
    fn only_an_open_planner_is_judged() {
        let (_t, home, meta) = planner();
        for state in [TaskState::Starting, TaskState::Done, TaskState::Failed] {
            assert_eq!(quiet(&home, &meta, &state), None, "{state}");
        }
        assert_eq!(quiet(&home, &meta, &blocked("permission")), None);
        let cook = TaskMeta {
            role: Role::Cook,
            ..meta.clone()
        };
        assert_eq!(quiet(&home, &cook, &TaskState::Working), None);
        let mut parked = meta;
        parked
            .extra
            .insert(crate::lane::PARKED.into(), serde_json::json!({}));
        assert_eq!(quiet(&home, &parked, &TaskState::Working), None);
    }
}
