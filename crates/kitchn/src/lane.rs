//! A task's lane: where it stands for the owner. The board's lists and
//! plain `status`'s groups both come from [`lane`], so they cannot
//! disagree about what is still open.

use kitchn_core::{Home, Rex, Role, TaskMeta, TaskState, output_path, state_of};

use crate::board_detail::Stage;
use crate::planner::Stand;
use crate::ready::ReadyFor;

/// Where a task stands for the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lane {
    /// Nothing moves until the owner acts: failed, held by a prompt, or a
    /// sound cook whose push or pull request waits on a yes.
    NeedsYou,
    /// An agent has it.
    Working,
    /// Finished, and nobody works on it: its next step (landing, its pull
    /// request, an inspection, a fix round) is its sous-chef's to start. Or
    /// a planner that waits, or a cook whose answer is not typed yet
    /// ([`crate::planner`]).
    Waiting,
    /// Ended, or with people outside kitchn (a pull request in review).
    Settled,
    /// Kept aside by the owner (`kitchn park`): worktree and branch kept,
    /// out of the way until `kitchn unpark`.
    Parked,
    /// Paused for load (`kitchn pause`): its tab closed, waiting to resume
    /// in its conversation.
    Paused,
}

impl Lane {
    /// `ready` where it is still to come: a branch found ready says nothing
    /// once it is being inspected, or its pull request is in review.
    #[must_use]
    pub const fn still_ready(self, ready: Option<ReadyFor>) -> Option<ReadyFor> {
        match self {
            Self::NeedsYou | Self::Waiting => ready,
            Self::Working | Self::Settled | Self::Parked | Self::Paused => None,
        }
    }

    /// Every lane, in the order lists show them.
    pub const ALL: [Self; 6] = [
        Self::NeedsYou,
        Self::Working,
        Self::Waiting,
        Self::Paused,
        Self::Settled,
        Self::Parked,
    ];

    /// Whether lists hide it unless asked for everything.
    #[must_use]
    pub const fn hidden(self) -> bool {
        match self {
            Self::Settled | Self::Parked => true,
            Self::NeedsYou | Self::Working | Self::Waiting | Self::Paused => false,
        }
    }
}

/// The record's mark for a parked task (`kitchn park`): when and why.
pub const PARKED: &str = "parked";

/// The record's mark for a failed inspection round a later round of the
/// same task replaced: that round's id.
pub const SUPERSEDED_BY: &str = "superseded_by";

/// What the record set aside, whatever the task's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aside {
    /// Parked by the owner.
    Parked,
    /// Paused for load.
    Paused,
    /// A failed inspection round a later round replaced.
    Superseded,
    /// A failure the owner closed from its question.
    Closed,
}

/// What `meta`'s record sets aside, if anything: parked first.
#[must_use]
pub fn aside(meta: &TaskMeta) -> Option<Aside> {
    if meta
        .extra
        .get(PARKED)
        .is_some_and(serde_json::Value::is_object)
    {
        Some(Aside::Parked)
    } else if meta.is_open() && meta.extra.contains_key(kitchn_core::PAUSED) {
        Some(Aside::Paused)
    } else if meta.extra_str(SUPERSEDED_BY).is_some() {
        Some(Aside::Superseded)
    } else if crate::incident::closed_by_owner(meta) {
        Some(Aside::Closed)
    } else {
        None
    }
}

/// The lane of a task the record may set aside: parked whatever its
/// state; a failure superseded or closed, or a held pane closed, settled;
/// a planner whose turn ended, or a cook whose answer is not typed yet,
/// where it `stand`s; else [`lane`].
#[must_use]
pub fn placed(
    aside: Option<Aside>,
    state: &TaskState,
    settled: bool,
    step: Option<Stage>,
    waiting: Option<Waiting>,
    stand: Option<&Stand>,
) -> Lane {
    // Read only for a task nothing sets aside or settles.
    if let Some(stand) = stand {
        return stand.lane();
    }
    match (aside, state) {
        (Some(Aside::Parked), _) => Lane::Parked,
        (Some(Aside::Paused), _) => Lane::Paused,
        (Some(Aside::Superseded | Aside::Closed), TaskState::Failed)
        | (Some(Aside::Closed), TaskState::Blocked(_)) => Lane::Settled,
        (Some(Aside::Superseded) | None, TaskState::Blocked(_))
        | (
            Some(Aside::Superseded | Aside::Closed) | None,
            TaskState::Failed | TaskState::Done | TaskState::Working | TaskState::Starting,
        ) => lane(state, settled, step, waiting),
    }
}

/// What a finished cook's work waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// Commits GitHub does not have.
    Push(usize),
    /// Pushed or never pushed, with no pull request.
    Pr,
    /// A job of its own ([`crate::ready::waits`]): it has not finished.
    Job,
    /// What its report says blocks it ([`crate::ready::blocked`]).
    Blocked,
    /// Git could not read its branch or its base: what waits is unknown,
    /// so it is never taken for nothing.
    Unreadable,
}

/// Whether the record itself settles a finished task: marked done
/// (`kitchn done`), its pane closed by tidy, or released by dishwash.
/// Nothing that happened before then (an old inspection's verdict, a
/// branch never pushed) reopens it.
#[must_use]
pub fn record_settles(meta: &TaskMeta) -> bool {
    meta.done.is_some() || meta.extra_str("closed_at").is_some() || !meta.is_open()
}

/// The lane of a task in `state`. `settled` is [`record_settles`]: a
/// record that settles the task puts it in Settled whatever state was last
/// read (a failed run marked done is not stuck; new work clears the mark).
/// `step` and `waiting` are a cook's stage and what its work waits on,
/// read only for a finished cook the record does not settle. A cook's
/// question goes to its sous-chef, so its work goes on: Working. A finished
/// cook works only while it is being inspected or its own job runs; one not
/// inspected, or asked to revise, is Waiting for its sous-chef.
#[must_use]
pub fn lane(
    state: &TaskState,
    settled: bool,
    step: Option<Stage>,
    waiting: Option<Waiting>,
) -> Lane {
    if settled {
        return Lane::Settled;
    }
    match state {
        TaskState::Failed => Lane::NeedsYou,
        TaskState::Blocked(kind) if kind != "question" => Lane::NeedsYou,
        TaskState::Blocked(_) | TaskState::Working | TaskState::Starting => Lane::Working,
        TaskState::Done => match (step, waiting) {
            (Some(Stage::Inspecting), _) | (_, Some(Waiting::Job)) => Lane::Working,
            (Some(Stage::ToInspect | Stage::Revise), _) | (_, Some(Waiting::Blocked)) => {
                Lane::Waiting
            }
            (Some(Stage::Ready), Some(Waiting::Push(_) | Waiting::Pr))
            | (Some(Stage::InReview), Some(Waiting::Push(_)))
            | (_, Some(Waiting::Unreadable)) => Lane::NeedsYou,
            (Some(Stage::Done), _)
            | (Some(Stage::InReview), Some(Waiting::Pr) | None)
            | (Some(Stage::Ready), None)
            | (
                Some(Stage::Cooking | Stage::Fixing | Stage::Question | Stage::Failed) | None,
                Some(Waiting::Push(_) | Waiting::Pr) | None,
            ) => Lane::Settled,
        },
    }
}

/// What a cook's lane and its row rest on beyond its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookFacts {
    /// Its latest inspection: `revise (2)`, or empty.
    pub inspection: String,
    /// Its stage.
    pub step: Stage,
    /// What its work waits on.
    pub waiting: Option<Waiting>,
}

/// A cook's facts, read from its inspections among `open` and from git.
pub fn cook_facts(
    home: &Home,
    rex: &impl Rex,
    open: &[TaskMeta],
    cook: &TaskMeta,
    state: &TaskState,
) -> CookFacts {
    let inspection = plain(&inspections(home, open, cook, rex));
    let round = cook
        .extra_str("fix_round")
        .and_then(|r| r.parse().ok())
        .unwrap_or(0);
    CookFacts {
        step: step_of(record_settles(cook), state, &inspection, round, cook.pr),
        waiting: waiting_of(home, cook, state),
        inspection,
    }
}

/// A cook's stage: [`Stage::Done`] once finished and settled by its
/// record, else what its state, last inspection, fix round and pull
/// request say ([`crate::board_detail::stage`]).
#[must_use]
pub fn step_of(
    settled: bool,
    state: &TaskState,
    inspection: &str,
    fix_round: u32,
    pr: Option<u64>,
) -> Stage {
    if settled && *state == TaskState::Done {
        return Stage::Done;
    }
    crate::board_detail::stage(state, inspection, fix_round, pr)
}

/// The lane of `meta` in `state`, reading a cook's inspections and branch
/// only when its lane depends on them; `stand` is [`crate::planner::stand`]'s.
pub fn of_task(
    home: &Home,
    rex: &impl Rex,
    open: &[TaskMeta],
    meta: &TaskMeta,
    state: &TaskState,
    stand: Option<&Stand>,
) -> Lane {
    let settled = record_settles(meta);
    let aside = aside(meta);
    if meta.role != Role::Cook || settled || *state != TaskState::Done || aside.is_some() {
        return placed(aside, state, settled, None, None, stand);
    }
    let facts = cook_facts(home, rex, open, meta, state);
    placed(None, state, settled, Some(facts.step), facts.waiting, None)
}

/// What waits on a finished cook the record does not settle: read from git
/// locally. A cook with no worktree or branch has nothing to read; one whose
/// branch git cannot read is [`Waiting::Unreadable`], unless its repository
/// only lacks a remote to count against.
fn waiting_of(home: &Home, m: &TaskMeta, state: &TaskState) -> Option<Waiting> {
    if m.role != Role::Cook || *state != TaskState::Done || record_settles(m) {
        return None;
    }
    if crate::ready::waits(m).is_some() {
        return Some(Waiting::Job);
    }
    if crate::ready::blocked(home, m) {
        return Some(Waiting::Blocked);
    }
    let nothing_to_read = m.worktree.is_none() || m.branch.is_none();
    let unpushed = match crate::push::preview(m, String::new()) {
        Some(p) => p.commits.len(),
        None if nothing_to_read || crate::push::remote_absent(m) => 0,
        None => return Some(Waiting::Unreadable),
    };
    match unpushed {
        0 if m.pr.is_none() => Some(Waiting::Pr),
        0 => None,
        n => Some(Waiting::Push(n)),
    }
}

/// An inspection verdict as plain text: no markdown marks.
fn plain(text: &str) -> String {
    text.replace(['*', '`'], "")
}

/// A cook's inspections among `open`: the latest by its round number
/// (`<cook>-inspect-<n>`; folder order puts 10 before 9), and how many.
fn latest_inspection<'a>(open: &'a [TaskMeta], cook: &TaskMeta) -> (Option<&'a TaskMeta>, usize) {
    let prefix = format!("{}-inspect-", cook.id);
    let mine: Vec<&TaskMeta> = open
        .iter()
        .filter(|m| m.role == Role::Inspector && m.subject.as_ref() == Some(&cook.id))
        .collect();
    let round = |m: &TaskMeta| {
        m.id.as_str()
            .strip_prefix(&prefix)
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0)
    };
    (mine.iter().copied().max_by_key(|m| round(m)), mine.len())
}

/// A cook's inspections among `open`: the latest verdict and how many.
fn inspections(home: &Home, open: &[TaskMeta], cook: &TaskMeta, rex: &impl Rex) -> String {
    let (Some(last), count) = latest_inspection(open, cook) else {
        return String::new();
    };
    let verdict = match state_of(home, last, rex) {
        Ok(TaskState::Done) => {
            crate::board::field(&output_path(home, last), "Verdict:").unwrap_or_else(|| "?".into())
        }
        Ok(s) => s.to_string(),
        Err(_) => "?".into(),
    };
    if count > 1 {
        format!("{verdict} ({count})")
    } else {
        verdict
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done_lane(settled: bool, step: Stage, waiting: Option<Waiting>) -> Lane {
        lane(&TaskState::Done, settled, Some(step), waiting)
    }

    #[test]
    fn a_record_that_settles_wins_over_any_state() {
        // Marked done, its pane closed or released: settled, failed or not.
        for state in [
            TaskState::Failed,
            TaskState::Blocked("permission".into()),
            TaskState::Blocked("question".into()),
            TaskState::Working,
            TaskState::Starting,
            TaskState::Done,
        ] {
            assert_eq!(lane(&state, true, None, None), Lane::Settled, "{state}");
        }
        // Not settled: at work or stuck.
        assert_eq!(lane(&TaskState::Starting, false, None, None), Lane::Working);
        assert_eq!(
            lane(&TaskState::Blocked("question".into()), false, None, None),
            Lane::Working
        );
        assert_eq!(lane(&TaskState::Failed, false, None, None), Lane::NeedsYou);
        assert_eq!(
            lane(&TaskState::Blocked("permission".into()), false, None, None),
            Lane::NeedsYou
        );
    }

    #[test]
    fn a_failed_task_marked_done_is_settled_not_stuck() {
        // A failed inspection round marked done after later rounds replaced
        // it, its state still read failed.
        let m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-i1-inspect-1", "role": "inspector", "repo": "acme/shop",
            "root": "/work/acme", "agent": "codex", "block": "block:1",
            "subject": "acme-i1",
            "done": {"at": "2026-12-21T11:12:05.260Z", "why": "superseded, merged"}
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(record_settles(&m));
        assert_eq!(
            placed(
                aside(&m),
                &TaskState::Failed,
                record_settles(&m),
                None,
                None,
                None
            ),
            Lane::Settled
        );
        assert!(Lane::Settled.hidden());
    }

    #[test]
    fn a_finished_cook_waits_on_its_sous_chef_or_the_owner_until_settled() {
        for waiting in [None, Some(Waiting::Push(2)), Some(Waiting::Unreadable)] {
            assert_eq!(done_lane(false, Stage::ToInspect, waiting), Lane::Waiting);
            assert_eq!(done_lane(false, Stage::Revise, waiting), Lane::Waiting);
            assert_eq!(done_lane(false, Stage::Inspecting, waiting), Lane::Working);
        }
        assert!(!Lane::Waiting.hidden());
        assert_eq!(
            done_lane(false, Stage::Ready, Some(Waiting::Push(2))),
            Lane::NeedsYou
        );
        assert_eq!(
            done_lane(false, Stage::Ready, Some(Waiting::Pr)),
            Lane::NeedsYou
        );
        assert_eq!(
            done_lane(false, Stage::InReview, Some(Waiting::Push(1))),
            Lane::NeedsYou
        );
        assert_eq!(done_lane(false, Stage::InReview, None), Lane::Settled);
        assert_eq!(done_lane(false, Stage::Ready, None), Lane::Settled);
        assert_eq!(lane(&TaskState::Done, false, None, None), Lane::Settled);
    }

    #[test]
    fn a_finished_cook_whose_job_runs_works_until_settled() {
        for step in [Stage::ToInspect, Stage::Ready, Stage::InReview] {
            assert_eq!(
                done_lane(false, step, Some(Waiting::Job)),
                Lane::Working,
                "{step:?}"
            );
            assert_eq!(done_lane(true, step, Some(Waiting::Job)), Lane::Settled);
        }
    }

    #[test]
    fn a_finished_cook_that_is_blocked_waits_for_its_sous_chef_until_settled() {
        for step in [Stage::ToInspect, Stage::Ready, Stage::InReview] {
            let blocked = Some(Waiting::Blocked);
            assert_eq!(done_lane(false, step, blocked), Lane::Waiting, "{step:?}");
            assert_eq!(done_lane(true, step, blocked), Lane::Settled);
        }
        assert_eq!(
            done_lane(false, Stage::Inspecting, Some(Waiting::Blocked)),
            Lane::Working
        );
    }

    #[test]
    fn a_settled_record_wins_over_an_old_verdict_or_unpushed_work() {
        for step in [Stage::ToInspect, Stage::Inspecting, Stage::Revise] {
            assert_eq!(done_lane(true, step, None), Lane::Settled, "{step:?}");
        }
        assert_eq!(
            done_lane(true, Stage::Ready, Some(Waiting::Push(3))),
            Lane::Settled
        );
    }

    #[test]
    fn a_ready_mark_counts_only_until_its_next_step_is_taken() {
        let pull = Some(ReadyFor::PullRequest);
        for lane in Lane::ALL {
            let counts = matches!(lane, Lane::Waiting | Lane::NeedsYou);
            assert_eq!(lane.still_ready(pull), pull.filter(|_| counts), "{lane:?}");
            assert_eq!(lane.still_ready(None), None);
        }
    }

    #[test]
    fn an_unreadable_branch_is_never_settled() {
        for step in [Stage::Ready, Stage::InReview, Stage::Cooking] {
            assert_eq!(
                done_lane(false, step, Some(Waiting::Unreadable)),
                Lane::NeedsYou,
                "{step:?}"
            );
        }
        assert_eq!(
            lane(&TaskState::Done, false, None, Some(Waiting::Unreadable)),
            Lane::NeedsYou
        );
        // Still inspected or fixed first; a settled record still wins.
        assert_eq!(
            done_lane(false, Stage::Revise, Some(Waiting::Unreadable)),
            Lane::Waiting
        );
        assert_eq!(
            done_lane(true, Stage::InReview, Some(Waiting::Unreadable)),
            Lane::Settled
        );
    }

    #[test]
    fn a_settled_finished_cook_is_at_its_done_step() {
        let done = TaskState::Done;
        assert_eq!(step_of(true, &done, "revise (2)", 1, None), Stage::Done);
        assert_eq!(step_of(false, &done, "revise (2)", 1, None), Stage::Revise);
        // A marked cook told something new works again.
        assert_eq!(
            step_of(true, &TaskState::Working, "revise", 1, None),
            Stage::Fixing
        );
        assert_eq!(done_lane(true, Stage::Done, None), Lane::Settled);
    }

    fn inspector(id: &str, of: &str) -> TaskMeta {
        serde_json::from_value(serde_json::json!({
            "id": id, "role": "inspector", "subject": of, "repo": "acme/shop",
            "root": "/r", "agent": "codex",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn the_latest_inspection_is_the_highest_round_not_the_last_folder() {
        let cook = inspector("acme-i1", "acme-i0");
        let latest = |open: &[TaskMeta]| {
            let (m, n) = latest_inspection(open, &cook);
            (m.map(|m| m.id.to_string()), n)
        };
        // Folder order: `inspect-10/` sorts before `inspect-9/`.
        let open = [
            inspector("acme-i1-inspect-10", "acme-i1"),
            inspector("acme-i1-inspect-9", "acme-i1"),
            inspector("acme-i2-inspect-11", "acme-i2"),
        ];
        assert_eq!(latest(&open), (Some("acme-i1-inspect-10".into()), 2));
        assert_eq!(latest(&open[1..]), (Some("acme-i1-inspect-9".into()), 1));
        assert_eq!(latest(&[]), (None, 0));
        assert_eq!(latest(&open[2..]), (None, 0));
    }

    #[test]
    fn a_verdict_loses_its_markdown_marks() {
        assert_eq!(plain("**revise** (`4`)"), "revise (4)");
        assert_eq!(plain(""), "");
    }

    #[test]
    fn the_record_settles_on_a_mark_a_closed_pane_or_a_release() {
        let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-i1", "role": "cook", "repo": "acme/shop", "root": "/r", "agent": "claude",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!record_settles(&m));
        m.done = Some(kitchn_core::MarkedDone {
            at: "2026-12-18T00:00:00Z".into(),
            why: "merged".into(),
        });
        assert!(record_settles(&m));
        m.done = None;
        m.extra
            .insert("closed_at".into(), "2026-12-18T00:00:00Z".into());
        assert!(record_settles(&m));
        m.extra.remove("closed_at");
        m.released_at = Some("2026-12-18T00:00:00Z".into());
        assert!(record_settles(&m));
    }

    /// `record` over a cook's common fields, saved in `home`, with its
    /// result file written when `result` is given.
    fn save(home: &Home, record: &serde_json::Value, result: Option<&str>) -> TaskMeta {
        let mut base = serde_json::json!({
            "repo": "acme-co/acme", "root": "/work/acme", "agent": "claude",
            "created_at": "2026-12-18T10:00:00Z",
        });
        if let (Some(b), Some(r)) = (base.as_object_mut(), record.as_object()) {
            b.extend(r.clone());
        }
        let m: TaskMeta = serde_json::from_value(base).unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        if let Some(text) = result {
            std::fs::write(output_path(home, &m), text).unwrap_or_else(|e| unreachable!("{e}"));
        }
        m
    }

    fn mark() -> serde_json::Value {
        serde_json::json!({"at": "2026-12-18T12:00:00Z", "why": "Reviewed; merged by merge 5"})
    }

    /// The record shapes real houses hold, one cook of each.
    fn real_house(home: &Home) {
        let report = Some("Outcome: done\nHead: 1234567\n");
        let cook = |id: &str, block: &str, more: serde_json::Value| {
            let mut v = serde_json::json!({"id": id, "role": "cook", "block": block});
            if let (Some(v), Some(m)) = (v.as_object_mut(), more.as_object()) {
                v.extend(m.clone());
            }
            v
        };
        let inspector = |id: &str, of: &str, block: &str| serde_json::json!({"id": id, "role": "inspector", "subject": of, "block": block});
        // Marked done after an inspection that asked for changes.
        save(
            home,
            &cook(
                "acme-merged",
                "block:gone-1",
                serde_json::json!({"done": mark()}),
            ),
            report,
        );
        let finished = |id: &str, verdict: &str| {
            let m = save(
                home,
                &inspector(id, id.trim_end_matches("-inspect-1"), "block:gone-2"),
                Some(verdict),
            );
            std::fs::write(home.task_dir(&m.id).join("exit.code"), "0")
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        finished("acme-merged-inspect-1", "Verdict: revise\n");
        // Marked done while an inspection of it still runs.
        save(
            home,
            &cook(
                "acme-marked",
                "block:gone-3",
                serde_json::json!({"done": mark()}),
            ),
            report,
        );
        save(
            home,
            &inspector("acme-marked-inspect-1", "acme-marked", "block:live-4"),
            None,
        );
        // Failed: its pane is gone and it left no report.
        save(
            home,
            &cook("acme-failed", "block:gone-5", serde_json::json!({})),
            None,
        );
        // Failed, then parked by the owner: aside, not stuck.
        save(
            home,
            &cook(
                "acme-parked",
                "block:gone-11",
                serde_json::json!({"parked": {"at": "2026-12-18T12:00:00Z", "why": "issue on hold"}}),
            ),
            None,
        );
        // Released by dishwash: on purpose out of the board and status.
        save(
            home,
            &cook(
                "acme-released",
                "block:gone-6",
                serde_json::json!({"done": mark(), "released_at": "2026-12-18T13:00:00Z"}),
            ),
            report,
        );
        // Its pane closed by tidy after it finished, never marked.
        save(
            home,
            &cook(
                "acme-closed",
                "block:gone-7",
                serde_json::json!({"closed_at": "2026-12-18T12:30:00Z"}),
            ),
            report,
        );
        finished("acme-closed-inspect-1", "Verdict: revise\n");
        // Finished and open: inspection next, then sound with no PR.
        save(
            home,
            &cook("acme-fresh", "block:live-8", serde_json::json!({})),
            report,
        );
        save(
            home,
            &cook("acme-sound", "block:live-9", serde_json::json!({})),
            report,
        );
        finished("acme-sound-inspect-1", "Verdict: sound\n");
        // Sound with a pull request, its worktree no git repository: what
        // waits is unknown, so it is not settled.
        let lost = home.root().join("lost-worktree");
        std::fs::create_dir_all(&lost).unwrap_or_else(|e| unreachable!("{e}"));
        save(
            home,
            &cook(
                "acme-lost",
                "block:live-10",
                serde_json::json!({"worktree": lost, "branch": "dana/lost", "pr": 7}),
            ),
            report,
        );
        finished("acme-lost-inspect-1", "Verdict: sound\n");
    }

    #[test]
    fn the_board_and_status_put_real_records_in_the_same_lanes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        // Panes named `live` answer idle; every other pane is gone.
        let rex = crate::test_rex::script(
            tmp.path(),
            "  *live*program_status*) printf '{\"records\":[{\"state\":\"idle\"}]}'; exit 0 ;;\n  \
             *program_status*) exit 3 ;;",
        );
        real_house(&home);

        let (board, open) = crate::board::lanes(&home, &rex);
        let status = crate::status::lanes(&home, &rex).unwrap_or_else(|e| unreachable!("{e}"));
        let sorted = |mut v: Vec<(String, Lane)>| {
            v.sort();
            v
        };
        let expected = [
            ("acme-closed", Lane::Settled),
            ("acme-failed", Lane::NeedsYou),
            ("acme-fresh", Lane::Waiting),
            ("acme-lost", Lane::NeedsYou),
            ("acme-marked", Lane::Settled),
            ("acme-merged", Lane::Settled),
            ("acme-parked", Lane::Parked),
            ("acme-sound", Lane::NeedsYou),
        ]
        .map(|(id, lane)| (id.to_owned(), lane));
        assert_eq!(sorted(board), expected.to_vec());
        // Status lists the inspections the board folds into their cooks.
        let mut inspections = expected.to_vec();
        inspections.extend(
            [
                ("acme-closed-inspect-1", Lane::Settled),
                ("acme-marked-inspect-1", Lane::Working),
                ("acme-merged-inspect-1", Lane::Settled),
                ("acme-lost-inspect-1", Lane::Settled),
                ("acme-sound-inspect-1", Lane::Settled),
            ]
            .map(|(id, lane)| (id.to_owned(), lane)),
        );
        assert_eq!(sorted(status), sorted(inspections));
        // The Tasks count is the open ones: failed, fresh, sound and lost.
        assert_eq!(open, 4);
    }
}
