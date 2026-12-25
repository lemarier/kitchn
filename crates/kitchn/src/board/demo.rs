//! A demo house for `kitchn board --demo`, the board's snapshot frames and
//! the docs: two projects (`acme`, `demo`), cooks in every state, open
//! questions, issues with blockers, memory facts and proposals, usage near
//! a limit.
//!
//! Nothing here reads or writes kitchn's home: every value is made up and
//! fixed, and the clock is frozen at [`NOW_SECS`], so each frame draws the same.

use std::collections::BTreeMap;

use kitchn_core::{
    Activity, ActivityKind, Agent, AskAction, Fact, MemoryFile, MemoryFileState, Proposal,
    ProposalId, Question, Role, TaskId, TaskMeta, TaskState,
};

use super::{Snapshot, SousRow, TaskRow, Waiting, state_style};
use crate::board_detail::ReportSummary;
use crate::board_questions::QuestionRow;

/// The demo's "now", 2026-12-18 15:00 UTC, in seconds since 1970.
pub(super) const NOW_SECS: u64 = 1_797_606_000;
/// The project the demo board opens on.
pub(super) const PROJECT: &str = "acme";
/// The memory files' cap, in bytes.
pub(super) const CAP: u64 = 4096;

/// `minutes` before [`NOW`], as ISO UTC.
fn ago(minutes: u64) -> String {
    crate::util::utc_from_unix(NOW_SECS.saturating_sub(minutes.saturating_mul(60)))
}

fn id(s: &str) -> Option<TaskId> {
    TaskId::new(s).ok()
}

/// What the detail pane shows of a task beyond its row: the live board
/// reads these from the task's report, git and its activity feed.
#[derive(Debug, Default)]
pub(super) struct Extra {
    /// Its report, summed up.
    pub(super) report: Option<ReportSummary>,
    /// Its branch's commits, newest first: (short hash, subject).
    pub(super) commits: Vec<(String, String)>,
    /// Its activity, oldest first.
    pub(super) feed: Vec<Activity>,
    /// Its pull request, as the heartbeat last saved it.
    pub(super) pr: Option<crate::ci::PrInfo>,
    /// Lines added, removed and files changed on its branch.
    pub(super) diff: Option<(u64, u64, usize)>,
    /// Commands it runs now: (started minutes ago, what).
    pub(super) running: Vec<(u64, String)>,
}

/// Everything the demo board shows.
pub(super) struct Demo {
    /// The project board's tasks, questions, sous-chefs and usage.
    pub(super) snap: Snapshot,
    /// The all-projects board's.
    pub(super) all: Snapshot,
    /// Each task's detail beyond its row, by task id.
    pub(super) extra: BTreeMap<String, Extra>,
    /// The Issues tab's list.
    pub(super) issues: crate::board_issues::Loaded,
    /// The memory files of the project.
    pub(super) memory: Vec<MemoryFileState>,
    /// The facts workers proposed.
    pub(super) proposals: Vec<Proposal>,
    /// The settings the Setup tab shows.
    pub(super) config: kitchn_core::Config,
    /// The tools Setup checks.
    pub(super) tools: Vec<crate::setup::Tool>,
    /// The GitHub accounts Setup offers.
    pub(super) accounts: Vec<crate::account::GhAccount>,
    /// A kitchn home of the demo's own, holding the memory files today's
    /// Memory tab reads; removed when the demo is dropped.
    home: tempfile::TempDir,
}

/// A task row as the board's reader builds it, for `project`.
struct Spec {
    id: &'static str,
    project: &'static str,
    role: Role,
    number: Option<u64>,
    agent: Agent,
    state: TaskState,
    inspection: &'static str,
    fix_round: u32,
    pr: Option<u64>,
    branch: Option<&'static str>,
    ping: Option<(u64, &'static str, Option<&'static str>)>,
    heard: Option<u64>,
    outcome: Option<&'static str>,
    waiting: Option<Waiting>,
    /// Why the sous-chef marked it done (`kitchn done`), if it did.
    marked: Option<&'static str>,
    detail: &'static str,
}

impl Spec {
    fn meta(&self) -> Option<TaskMeta> {
        Some(TaskMeta {
            id: id(self.id)?,
            role: self.role,
            repo: format!("acme-co/{}", self.project),
            root: format!("/work/{}", self.project).into(),
            worktree: None,
            agent: self.agent,
            window: None,
            block: None,
            issue: (self.role == Role::Cook).then_some(self.number).flatten(),
            pr: self.pr.or(match self.role {
                Role::Expediter => self.number,
                Role::Cook | Role::Inspector | Role::Gardener | Role::Commis | Role::Drafter => {
                    None
                }
            }),
            branch: self.branch.map(str::to_owned),
            subject: None,
            created_at: Some(ago(180)),
            released_at: None,
            done: self.marked.map(|why| kitchn_core::MarkedDone {
                // Marked ten minutes after it was last heard from.
                at: ago(self.heard.unwrap_or(0).saturating_sub(10)),
                why: why.to_owned(),
            }),
            extra: BTreeMap::new(),
        })
    }

    fn row(&self) -> Option<TaskRow> {
        let m = self.meta()?;
        let cook = self.role == Role::Cook;
        let settled = crate::lane::record_settles(&m);
        let step = cook.then(|| {
            crate::lane::step_of(
                settled,
                &self.state,
                self.inspection,
                self.fix_round,
                self.pr,
            )
        });
        let (stage, stage_color) = match step {
            Some(st) => (st.label(self.fix_round, self.pr), st.color()),
            None => (
                self.state.to_string(),
                state_style(&self.state).fg.unwrap_or(crate::palette::TEXT),
            ),
        };
        let detail = match (self.branch, self.detail.is_empty()) {
            (Some(b), true) => b.to_owned(),
            (Some(b), false) => format!("{} · {b}", self.detail),
            (None, _) => self.detail.to_owned(),
        };
        Some(TaskRow {
            id: self.id.to_owned(),
            repo: self.project.to_owned(),
            what: super::what(&m),
            agent: self.agent.to_string(),
            state: self.state.clone(),
            inspection: self.inspection.to_owned(),
            detail,
            // Live and blocked tasks have a terminal; the demo's only says
            // what bringing it up would do.
            block: (self.state.is_live() || matches!(self.state, TaskState::Blocked(_)))
                .then(|| format!("block:demo-{}", self.id)),
            is_cook: cook,
            stage,
            stage_color,
            step,
            title: titled(self.id)
                .map(str::to_owned)
                .or_else(|| self.branch.map(super::branch_title))
                .unwrap_or_default(),
            brief: titled(self.id).map(|t| crate::briefs::Summary::Title(t.to_owned())),
            ping: self
                .ping
                .map(|(m, t, n)| (ago(m), t.to_owned(), n.map(str::to_owned))),
            heard: self.heard.map(ago),
            outcome: self.outcome.map(str::to_owned),
            branch: self.branch.map(str::to_owned),
            pr: m.pr,
            waiting: self.waiting,
            ready: None,
            stand: None,
            settled,
            aside: crate::lane::aside(&m),
            cause: crate::incident::shown_cause(&m),
            read: super::StateRead::Read,
            paused: None,
        })
    }
}

/// The demo tasks with a saved brief, and each brief's title as written;
/// the others show their branch's words.
const BRIEFS: [(&str, &str); 4] = [
    (
        "acme-i41",
        "Add a rate limiter to the API gateway (100 req/min per key)",
    ),
    (
        "acme-i37",
        "Fix the flaky login-redirect test: it races the session cookie",
    ),
    (
        "acme-rename-the-export-settings-page",
        "Rename the export settings page to \"Exports\"; keep the old URL working",
    ),
    ("acme-i35", "Paginate the audit log endpoint, cursor-based"),
];

/// The title of demo task `id`'s brief, if it has one.
fn titled(id: &str) -> Option<&'static str> {
    BRIEFS.iter().find(|(i, _)| *i == id).map(|(_, t)| *t)
}

/// Demo task `id`'s briefs as `kitchn brief` prints them: headings, lists,
/// a long link and a code block, under its path.
pub(super) fn brief(id: &str) -> Option<String> {
    let title = titled(id)?;
    let task = match id.rsplit_once("-i").map(|(_, n)| n) {
        Some(n) if n.bytes().all(|b| b.is_ascii_digit()) => {
            format!("## Issue\n\n{title}\nhttps://github.com/acme-co/acme/issues/{n}\n")
        }
        Some(_) | None => format!("## Task (written by Dana; no issue)\n\n{title}\n"),
    };
    Some(format!(
        "── ~/.kitchn-rex/tasks/{id}/brief.md ──\n\n\
         # Cook brief: acme-co/acme\n\n\
         - Worktree: ~/.kitchn-rex/worktrees/acme/{id}\n\
         - Branch: dana/{id} (from origin/main at 4f2a9c1)\n\n\
         ## Your role\n\n\
         Implement one owned task within its paths and authority. Read the \
         repository's instructions before editing.\n\n\
         ## Tests\n\n\
         Run format, lint and the tests your change can affect:\n\n\
         ```\n\
         cargo test -p gateway --test limiter -- --nocapture\n\
         ```\n\n\
         1. Write the failing test first.\n\
         2. Make it pass, then run the whole package's tests once more before committing.\n\n\
         {task}\n\
         The owner wants it done this week; ask with kitchn ask if anything is unclear.\n\n"
    ))
}

/// A cook of issue `n` in `project`, the rest blank.
fn cook(id: &'static str, project: &'static str, n: u64, agent: Agent, state: TaskState) -> Spec {
    Spec {
        id,
        project,
        role: Role::Cook,
        number: Some(n),
        agent,
        state,
        inspection: "",
        fix_round: 0,
        pr: None,
        branch: None,
        ping: None,
        heard: None,
        outcome: None,
        waiting: None,
        marked: None,
        detail: "",
    }
}

fn specs() -> Vec<Spec> {
    let mut all = working();
    all.extend(settled());
    all
}

/// The demo's tasks still at work.
fn working() -> Vec<Spec> {
    vec![
        Spec {
            branch: Some("dana/add-rate-limiter-to-the-api-gateway"),
            ping: Some((
                4,
                "limiter middleware wired into the router; writing the burst tests",
                Some("run cargo test -p gateway"),
            )),
            heard: Some(1),
            ..cook("acme-i41", "acme", 41, Agent::Claude, TaskState::Working)
        },
        Spec {
            branch: Some("dana/move-billing-webhooks-onto-the-job-queue"),
            inspection: "working",
            ping: Some((
                18,
                "done: webhooks enqueue, worker retries with backoff",
                Some("wait for the inspection"),
            )),
            heard: Some(6),
            outcome: Some("done"),
            ..cook("acme-i42", "acme", 42, Agent::Codex, TaskState::Working)
        },
        Spec {
            branch: Some("dana/fix-the-flaky-login-redirect-test"),
            inspection: "revise (2)",
            fix_round: 2,
            ping: Some((
                9,
                "fixing finding 2: the redirect waits on the session cookie now",
                Some("rerun the e2e suite three times"),
            )),
            heard: Some(2),
            outcome: Some("done"),
            ..cook("acme-i37", "acme", 37, Agent::Claude, TaskState::Working)
        },
        Spec {
            branch: Some("dana/export-invoices-as-csv"),
            ping: Some((
                12,
                "export endpoint drafted; asked which format the finance team needs",
                Some("wait for the answer"),
            )),
            heard: Some(12),
            ..cook(
                "acme-i44",
                "acme",
                44,
                Agent::Claude,
                TaskState::Blocked("question".into()),
            )
        },
        Spec {
            id: "acme-pr118",
            role: Role::Expediter,
            number: Some(118),
            agent: Agent::Codex,
            heard: Some(3),
            ping: Some((3, "reading the diff: 9 files, migrations first", None)),
            ..cook("acme-pr118", "acme", 0, Agent::Codex, TaskState::Working)
        },
        Spec {
            branch: Some("dana/onboarding-checklist-copy"),
            ..cook("demo-i7", "demo", 7, Agent::Claude, TaskState::Starting)
        },
    ]
}

/// The demo's tasks that ended: failed, done, in review.
fn settled() -> Vec<Spec> {
    vec![
        Spec {
            branch: Some("dana/dark-mode-for-the-settings-page"),
            ping: Some((
                131,
                "visual tests time out on the CI runner; retrying locally",
                None,
            )),
            heard: Some(124),
            ..cook("acme-i39", "acme", 39, Agent::Codex, TaskState::Failed)
        },
        Spec {
            branch: Some("dana/paginate-the-audit-log-endpoint"),
            inspection: "sound",
            ping: Some((25, "done: cursor pagination, 14 new tests", None)),
            heard: Some(25),
            outcome: Some("done"),
            waiting: Some(Waiting::Push(3)),
            detail: "done",
            ..cook("acme-i35", "acme", 35, Agent::Claude, TaskState::Done)
        },
        Spec {
            branch: Some("dana/upgrade-tokio-to-1-48"),
            inspection: "sound (2)",
            pr: Some(120),
            ping: Some((260, "done: tokio 1.48, two deprecations fixed", None)),
            heard: Some(250),
            outcome: Some("done"),
            detail: "done",
            ..cook("acme-i33", "acme", 33, Agent::Codex, TaskState::Done)
        },
        // Merged by hand after an inspection asked for changes: the mark
        // settles it, whatever the old verdict says.
        Spec {
            branch: Some("dana/retry-failed-webhook-deliveries"),
            inspection: "revise (2)",
            ping: Some((330, "done: retries with backoff, 6 new tests", None)),
            heard: Some(320),
            outcome: Some("done"),
            marked: Some("Reviewed; merged by merge 3"),
            detail: "done",
            ..cook("acme-i31", "acme", 31, Agent::Claude, TaskState::Done)
        },
        // A written task: no issue number, its title from its branch.
        Spec {
            id: "acme-rename-the-export-settings-page",
            number: None,
            branch: Some("dana/rename-the-export-settings-page"),
            ping: Some((40, "done: page renamed, old URL redirects", None)),
            heard: Some(38),
            outcome: Some("done"),
            waiting: Some(Waiting::Pr),
            detail: "done",
            ..cook(
                "acme-rename-the-export-settings-page",
                "acme",
                0,
                Agent::Claude,
                TaskState::Done,
            )
        },
        Spec {
            id: "demo-plan",
            role: Role::Gardener,
            number: None,
            agent: Agent::Claude,
            heard: Some(95),
            outcome: Some("done"),
            detail: "split the onboarding epic into issues",
            ..cook("demo-plan", "demo", 0, Agent::Claude, TaskState::Done)
        },
    ]
}

fn question(task: &str, n: u32, minutes: u64, text: &str) -> Option<Question> {
    Some(Question {
        n,
        task: id(task)?,
        asked_at: ago(minutes),
        text: text.to_owned(),
        answered_at: None,
        delivering: false,
        answer: None,
        answered_by: None,
        options: Vec::new(),
        notes: std::collections::BTreeMap::new(),
        why: None,
        recommended: None,
        action: None,
        about: None,
        incident: None,
    })
}

fn answered(mut q: Question, minutes: u64, by: &str, answer: &str) -> Question {
    q.answered_at = Some(ago(minutes));
    q.answered_by = Some(by.to_owned());
    q.answer = Some(answer.to_owned());
    q
}

/// The acme project's open questions: a cook's to the sous-chef, and the
/// sous-chef's to the owner about a push.
fn acme_open() -> Option<Vec<QuestionRow>> {
    let mut csv = question(
        "acme-i44",
        1,
        12,
        "Which format does the invoice export need? Finance opens it in a spreadsheet; \
         CSV is simpler, XLSX keeps the currency formatting.",
    )?;
    csv.options = vec!["CSV".into(), "XLSX".into(), "both, CSV first".into()];
    csv.recommended = Some(1);
    csv.action = Some(AskAction::Decision);
    let mut push = question(
        "acme-sous",
        3,
        24,
        "cook #35 is sound. Push dana/paginate-the-audit-log-endpoint (3 commits) \
         and open its pull request?",
    )?;
    push.options = vec!["push and open the PR".into(), "not yet".into()];
    push.recommended = Some(1);
    push.action = Some(AskAction::Pr);
    push.about = Some("acme-i35".into());
    let mut row = QuestionRow::new(&push, "sous-chef · acme".into());
    row.push = Some(crate::push::PushPreview {
        who: "cook #35".into(),
        branch: "dana/paginate-the-audit-log-endpoint".into(),
        against: "origin/main".into(),
        upstream: crate::push::Upstream::NeverPushed,
        pr: None,
        commits: commits(&[
            ("9c1e2a4", "test(audit): cover cursor edges"),
            ("51ab0f3", "feat(audit): paginate with a cursor"),
            ("e07d6c2", "refactor(audit): split the query"),
        ]),
        files: vec![
            ("src/audit/query.rs".into(), 84, 31),
            ("src/audit/routes.rs".into(), 22, 6),
            ("tests/audit_pages.rs".into(), 140, 0),
        ],
    });
    Some(vec![QuestionRow::new(&csv, "cook #44".into()), row])
}

fn acme_answered() -> Option<Vec<QuestionRow>> {
    Some(vec![
        QuestionRow::new(
            &answered(
                question(
                    "acme-i37",
                    1,
                    70,
                    "Keep the old redirect helper for the admin app?",
                )?,
                66,
                "owner",
                "no, remove it",
            ),
            "cook #37".into(),
        ),
        QuestionRow::new(
            &answered(
                question(
                    "acme-sous",
                    2,
                    140,
                    "Restart cook #39 after its CI timeout?",
                )?,
                130,
                "owner",
                "not yet: the runner is being replaced",
            ),
            "sous-chef · acme".into(),
        ),
    ])
}

/// Open questions and answered ones (newest answer first), on the board
/// for `project`; a sous-chef's are to the owner.
fn questions(project: Option<&str>) -> (Vec<QuestionRow>, Vec<QuestionRow>) {
    let on = |p: &str| project.is_none_or(|x| x == p);
    let mut open = Vec::new();
    let mut done = Vec::new();
    if on("acme") {
        open.extend(acme_open().unwrap_or_default());
        done.extend(acme_answered().unwrap_or_default());
    }
    if on("demo") {
        open.extend(
            question(
                "demo-sous",
                1,
                48,
                "The onboarding plan has 6 issues. Start cooks on the 2 that are ready now?",
            )
            .map(|q| QuestionRow::new(&q, "sous-chef · demo".into())),
        );
    }
    for q in open.iter_mut().chain(done.iter_mut()) {
        q.to_owner = q.task.ends_with("-sous");
    }
    open.sort_by(|a, b| a.asked_at.cmp(&b.asked_at));
    done.sort_by(|a, b| {
        b.answer
            .as_ref()
            .map(|x| &x.at)
            .cmp(&a.answer.as_ref().map(|x| &x.at))
    });
    (open, done)
}

fn usage() -> Vec<crate::usage::Reading> {
    use crate::usage::{Provider, Reading, Window};
    let window = |minutes, used, reset_in: u64| Window {
        minutes,
        used_percent: used,
        resets_at: Some(NOW_SECS + reset_in * 60),
        at: NOW_SECS - 60,
        overage: false,
    };
    vec![
        Reading {
            provider: Provider::Claude,
            windows: vec![window(300, 87.0, 95), window(10_080, 62.0, 3 * 1_440)],
        },
        Reading {
            provider: Provider::Codex,
            windows: vec![window(300, 41.0, 200), window(10_080, 96.0, 1_440 + 300)],
        },
    ]
}

fn snapshot(project: Option<&str>) -> Snapshot {
    let mut tasks: Vec<TaskRow> = specs()
        .iter()
        .filter(|s| project.is_none_or(|p| p == s.project))
        .filter_map(Spec::row)
        .collect();
    super::sort_tasks(&mut tasks);
    let (questions, answered) = questions(project);
    // The demo's sous-chef started fresh: its session could not be resumed.
    let sous = [("acme", false), ("demo", true)]
        .into_iter()
        .filter(|(n, _)| project.is_none_or(|p| p == *n))
        .map(|(name, fresh)| SousRow {
            name: name.into(),
            alive: Some(true),
            read: true,
            block: None,
            fresh,
            context: None,
        })
        .collect();
    Snapshot {
        tasks,
        questions,
        answered,
        sous,
        folded_working: false,
        disk: Some(super::system::Disk {
            free: 182_000_000_000,
            total: 494_000_000_000,
        }),
        github: Vec::new(),
        watcher: Some(crate::watch::Watcher::Running {
            pid: "4242".into(),
            since: Some("Fri Dec 18 09:12:03 2026".into()),
        }),
        events: [
            (2, "info kitchn: cook #37 done"),
            (13, "warn kitchn status failed: timed out"),
            (
                24,
                "warn tab not marked unread: kitchn: cannot mark tabs unread in any Rex app (turn on Remote Control in Rex.app)",
            ),
            (46, "info kitchn: review #118 blocked"),
        ]
        .into_iter()
        .map(|(m, e)| format!("{} {e}", ago(m)))
        .collect(),
        usage: usage(),
        house_read: true,
        jobs: Some(jobs(project)),
        desk: Vec::new(),
        todos: todos(project),
        load: Some(crate::load::Sample {
            at: NOW_SECS,
            load_milli: 21_600,
            cores: 12,
            memory: crate::load::Pressure::Normal,
            free_disk: Some(182_000_000_000),
        }),
        load_threshold: 150,
        queue: vec![
            "cook 52 · waiting 4m · load 1.80 per core, over 1.50 (queued-3f2a9c1d)".into(),
        ],
        errors: Vec::new(),
        round: 0,
    }
}

/// The to-dos: the owner's (one overdue, one due later today, one undated,
/// one done), then two follow-ups of the sous-chef's, the first handed to it.
fn todos(project: Option<&str>) -> Vec<crate::todo::TodoRow> {
    use crate::todo::{Side, Todo, TodoRow};
    let todo =
        |id: u32, side: Side, text: &str, about: Option<&str>, due: Option<i64>, done: bool| {
            let at = |minutes: i64| {
                crate::util::utc_from_unix(
                    NOW_SECS.saturating_add_signed(minutes.saturating_mul(60)),
                )
            };
            let parsed: Option<Todo> = serde_json::from_value(serde_json::json!({
                "id": id,
                "for": side,
                "text": text,
                "about": about,
                "due": due.map(at),
                "addedAt": ago(600),
                "addedBy": Side::SousChef,
                "handedAt": (id == 6).then(|| ago(5)),
                "doneAt": done.then(|| ago(30)),
            }))
            .ok();
            parsed.map(|todo| TodoRow {
                project: "acme".into(),
                last_handed: todo.handed_at.is_some(),
                todo,
            })
        };
    [
        todo(
            3,
            Side::Owner,
            "renew the acme.dev domain (expires tonight)",
            None,
            Some(-120),
            false,
        ),
        todo(
            1,
            Side::Owner,
            "approve the staging database invoice",
            Some("acme-i41"),
            Some(180),
            false,
        ),
        todo(
            4,
            Side::Owner,
            "sign in to the package registry",
            Some("acme-i37"),
            None,
            false,
        ),
        todo(
            6,
            Side::SousChef,
            "file an issue for the flaky checkout test, with the log of its last three runs",
            Some("acme-i41"),
            Some(60),
            false,
        ),
        todo(
            5,
            Side::SousChef,
            "run the link check again",
            None,
            None,
            false,
        ),
        todo(2, Side::Owner, "rotate the deploy key", None, None, true),
    ]
    .into_iter()
    .flatten()
    .filter(|r| project.is_none_or(|p| p == r.project))
    .collect()
}

/// Background jobs: a posting run gone quiet, a keep-alive loop, and a
/// backfill that failed.
fn jobs(project: Option<&str>) -> Vec<crate::jobs::JobRow> {
    use crate::job_log::Count;
    use crate::jobs::{EndedBy, FailedBy, JobId, JobRow, JobState, Progress};
    let job = |id: u32,
               owner: &str,
               name: &str,
               command: &str,
               state: JobState,
               started: u64,
               (last, log_age): (&str, u64),
               quiet: bool| JobRow {
        id: JobId::of(id),
        owner: owner.to_owned(),
        project: "acme".into(),
        name: name.to_owned(),
        command: command.to_owned(),
        state: Some(state),
        exit: state.exit(),
        started_at: ago(started),
        log: format!("/tmp/acme/{name}.log").into(),
        last_line: Some(last.to_owned()),
        log_age: log_age * 60,
        quiet,
        progress: None,
    };
    // The poster says how far it is: 13 of 40 in 190 minutes.
    let count = Count {
        done: 13,
        total: 40,
    };
    let poster = JobRow {
        progress: Some(Progress {
            count,
            eta_secs: crate::job_log::eta_secs(count, 190 * 60),
        }),
        ..job(
            4,
            "acme-sous",
            "poster",
            "python3 scripts/post.py --all",
            JobState::Running,
            190,
            ("posted 13/40: retrying in 30s", 42),
            true,
        )
    };
    let rows = vec![
        poster,
        job(
            3,
            "acme-i37",
            "keep-alive",
            "sh scripts/keepalive.sh",
            JobState::Running,
            75,
            ("ping ok 200 (12ms)", 1),
            false,
        ),
        job(
            2,
            "acme-i41",
            "backfill",
            "cargo run --bin backfill",
            JobState::Failed(FailedBy::Exit(1)),
            300,
            ("error: connection refused (db:5432)", 280),
            false,
        ),
        job(
            1,
            "acme-sous",
            "import watch",
            "python3 scripts/import.py",
            JobState::Ended(EndedBy::DoneLine),
            420,
            ("DONE: 1204 rows imported", 400),
            false,
        ),
    ];
    rows.into_iter()
        .filter(|r| project.is_none_or(|p| p == r.project))
        .collect()
}

fn activity(minutes: u64, kind: ActivityKind, text: &str, next: Option<&str>) -> Activity {
    Activity {
        at: ago(minutes),
        kind,
        text: text.to_owned(),
        head: None,
        dirty: false,
        next: next.map(str::to_owned),
    }
}

fn report(outcome: &str, head: &str, gist: &[&str], lines: usize) -> ReportSummary {
    ReportSummary {
        outcome: Some(outcome.to_owned()),
        head: Some(head.to_owned()),
        gist: gist.iter().map(|g| (*g).to_owned()).collect(),
        lines,
    }
}

fn commits(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(h, s)| ((*h).to_owned(), (*s).to_owned()))
        .collect()
}

fn extras() -> BTreeMap<String, Extra> {
    let mut out = working_extras();
    out.extend(settled_extras());
    out
}

/// What the working tasks' details show.
fn working_extras() -> BTreeMap<String, Extra> {
    use ActivityKind::{Event, Ping, Screen};
    let mut out = BTreeMap::new();
    out.insert(
        "acme-i41".into(),
        Extra {
            commits: commits(&[("3f9a0c1", "feat(gateway): add a token bucket limiter")]),
            feed: vec![
                activity(52, Event, "started: cook #41 with claude", None),
                activity(30, Ping, "plan made: token bucket per api key", None),
                activity(
                    4,
                    Ping,
                    "limiter middleware wired into the router; writing the burst tests",
                    Some("run cargo test -p gateway"),
                ),
                activity(
                    1,
                    Screen,
                    "Running cargo test -p gateway --test burst",
                    None,
                ),
            ],
            diff: Some((212, 18, 6)),
            running: vec![(1, "cargo test -p gateway --test burst".into())],
            ..Extra::default()
        },
    );
    out.insert(
        "acme-i42".into(),
        Extra {
            report: Some(report(
                "done",
                "a41c9e07",
                &["Webhooks enqueue a job; the worker retries with exponential backoff."],
                38,
            )),
            commits: commits(&[
                ("a41c9e0", "feat(billing): retry webhook jobs with backoff"),
                ("77d2b19", "feat(billing): enqueue webhooks"),
            ]),
            feed: vec![
                activity(95, Event, "started: cook #42 with codex", None),
                activity(
                    18,
                    Ping,
                    "done: webhooks enqueue, worker retries with backoff",
                    None,
                ),
                activity(16, Event, "inspection started: claude", None),
            ],
            diff: Some((340, 120, 11)),
            ..Extra::default()
        },
    );
    out.extend(waiting_extras());
    out
}

/// What the details of the tasks in a fix round or waiting on an answer show.
fn waiting_extras() -> BTreeMap<String, Extra> {
    use ActivityKind::{Event, Ping, Question as Asked, Screen};
    let mut out = BTreeMap::new();
    out.insert(
        "acme-i37".into(),
        Extra {
            report: Some(report(
                "done",
                "c0ffee12",
                &["The redirect test waited on a fixed sleep; it now waits on the cookie."],
                41,
            )),
            commits: commits(&[
                ("c0ffee1", "fix(auth): wait for the session cookie"),
                ("b4d2e91", "test(auth): drop the fixed sleep"),
            ]),
            feed: vec![
                activity(
                    70,
                    Asked,
                    "Q1: Keep the old redirect helper for the admin app?",
                    None,
                ),
                activity(66, Asked, "Q1 answered by owner: no, remove it", None),
                activity(40, Event, "inspection: revise · 2 findings", None),
                activity(38, Event, "fix round 2 started", None),
                activity(
                    9,
                    Ping,
                    "fixing finding 2: the redirect waits on the session cookie now",
                    Some("rerun the e2e suite three times"),
                ),
                activity(2, Screen, "Running pnpm e2e --repeat 3", None),
            ],
            diff: Some((64, 41, 4)),
            running: vec![(2, "Rerun the e2e suite three times".into())],
            ..Extra::default()
        },
    );
    out.insert(
        "acme-i44".into(),
        Extra {
            commits: commits(&[("5e6f7a8", "feat(invoices): draft the export endpoint")]),
            feed: vec![
                activity(60, Event, "started: cook #44 with claude", None),
                activity(
                    12,
                    Ping,
                    "export endpoint drafted; asked which format the finance team needs",
                    Some("wait for the answer"),
                ),
                activity(
                    12,
                    Asked,
                    "Q1: Which format does the invoice export need?",
                    None,
                ),
            ],
            diff: Some((96, 4, 3)),
            ..Extra::default()
        },
    );
    out
}

/// What the ended tasks' details show.
fn settled_extras() -> BTreeMap<String, Extra> {
    use ActivityKind::{Event, Guard, Ping};
    let mut out = BTreeMap::new();
    out.insert(
        "acme-i39".into(),
        Extra {
            feed: vec![
                activity(200, Event, "started: cook #39 with codex", None),
                activity(
                    131,
                    Ping,
                    "visual tests time out on the CI runner; retrying locally",
                    None,
                ),
                activity(124, Guard, "the tab closed without a report", None),
            ],
            commits: commits(&[("0a1b2c3", "feat(settings): dark palette tokens")]),
            diff: Some((150, 12, 9)),
            ..Extra::default()
        },
    );
    out.insert(
        "acme-i35".into(),
        Extra {
            report: Some(report(
                "done",
                "9c1e2a4b",
                &["Cursor pagination on /audit with a stable sort; 14 new tests."],
                52,
            )),
            commits: commits(&[
                ("9c1e2a4", "test(audit): cover cursor edges"),
                ("51ab0f3", "feat(audit): paginate with a cursor"),
                ("e07d6c2", "refactor(audit): split the query"),
            ]),
            feed: vec![
                activity(120, Event, "started: cook #35 with claude", None),
                activity(25, Ping, "done: cursor pagination, 14 new tests", None),
                activity(22, Event, "inspection: sound", None),
            ],
            diff: Some((246, 37, 3)),
            ..Extra::default()
        },
    );
    out.insert(
        "acme-i33".into(),
        Extra {
            report: Some(report(
                "done",
                "e1f2a3b4",
                &["tokio 1.48; two deprecated calls replaced."],
                29,
            )),
            commits: commits(&[("e1f2a3b", "build(deps): upgrade tokio to 1.48")]),
            pr: Some(crate::ci::PrInfo {
                number: 120,
                title: "build(deps): upgrade tokio to 1.48".into(),
                url: "https://github.com/acme-co/acme/pull/120".into(),
                state: "OPEN".into(),
                review: "REVIEW_REQUIRED".into(),
                mergeable: "MERGEABLE".into(),
                size: (48, 30, 5),
                passed: 7,
                running: 1,
                failed: Vec::new(),
                reviews: Vec::new(),
                head: "e1f2a3b".into(),
                checked_at: ago(5),
            }),
            feed: vec![
                activity(260, Ping, "done: tokio 1.48, two deprecations fixed", None),
                activity(240, Event, "inspection: sound (2)", None),
                activity(200, Event, "pull request #120 opened", None),
            ],
            diff: Some((48, 30, 5)),
            running: Vec::new(),
        },
    );
    out
}

fn issues() -> crate::board_issues::Loaded {
    use crate::next::{Issue, PullRequest, classify};
    let issues: Vec<Issue> = serde_json::from_value(serde_json::json!([
        {"number": 40, "title": "Billing reliability", "subIssues": {"nodes": [
            {"number": 42, "state": "OPEN"}, {"number": 45, "state": "OPEN"},
            {"number": 46, "state": "OPEN"}]}},
        {"number": 45, "title": "Retry failed webhook deliveries from the dashboard",
         "parent": {"number": 40}},
        {"number": 46, "title": "Alert when the webhook queue backs up", "parent": {"number": 40},
         "blockedBy": {"nodes": [{"number": 45, "state": "OPEN"}]}},
        {"number": 48, "title": "Show the API key's rate limit in the response headers"},
        {"number": 49, "title": "Audit log: filter by actor",
         "blockedBy": {"nodes": [{"number": 35, "state": "OPEN"}]}},
        {"number": 43, "title": "Remove the legacy session store"},
        {"number": 50, "title": "Document the export formats for finance"},
    ]))
    .unwrap_or_default();
    let prs: Vec<PullRequest> = serde_json::from_value(serde_json::json!([
        {"number": 121, "isDraft": false,
         "closingIssuesReferences": {"nodes": [{"number": 43}]}}
    ]))
    .unwrap_or_default();
    vec![(None, Ok(classify(&issues, &prs, &[], &BTreeMap::new())))]
}

/// The facts of the project's memory: all.md's, then cook.md's.
fn facts() -> (Vec<String>, Vec<String>) {
    let entry = |date: &str, who: &str, text: &str| format!("- {date} ({who}): {text}");
    let all = vec![
        entry(
            "2026-12-02",
            "owner",
            "Run just check before anything is pushed.",
        ),
        entry(
            "2026-12-02",
            "owner",
            "Conventional Commits; no AI attribution.",
        ),
        entry(
            "2026-12-03",
            "sous-chef",
            "The gateway crate owns rate limits; never the routes.",
        ),
        entry(
            "2026-12-04",
            "sous-chef",
            "Billing tests need STRIPE_MOCK=1.",
        ),
        entry(
            "2026-12-06",
            "owner",
            "Use acme and demo in fixtures, never real customers.",
        ),
        entry(
            "2026-12-08",
            "sous-chef",
            "Migrations go in their own commit.",
        ),
        entry(
            "2026-12-10",
            "sous-chef",
            "The e2e suite is flaky under load: run it alone.",
        ),
        entry(
            "2026-12-12",
            "owner",
            "Ask before touching the payments schema.",
        ),
        entry(
            "2026-12-15",
            "sous-chef",
            "Release notes live in CHANGELOG.md, newest first.",
        ),
    ];
    let cook = vec![
        entry(
            "2026-12-05",
            "sous-chef",
            "Ping at each milestone with --next.",
        ),
        entry(
            "2026-12-09",
            "sous-chef",
            "Write the report before asking for an inspection.",
        ),
        entry(
            "2026-12-14",
            "sous-chef",
            "pnpm, never npm, in the web app.",
        ),
    ];
    (all, cook)
}

fn memory() -> (Vec<MemoryFileState>, Vec<Proposal>) {
    let (all, cook) = facts();
    let bytes = |lines: &[String]| -> u64 {
        lines
            .iter()
            .map(|l| u64::try_from(l.len()).unwrap_or(0).saturating_add(1))
            .sum()
    };
    // Every file, as the live tab lists them; only two hold facts.
    let mut held = vec![(MemoryFile::All, all), (MemoryFile::Cook, cook)];
    let files = MemoryFile::ALL
        .into_iter()
        .map(|file| {
            let entries = held
                .iter()
                .position(|(f, _)| *f == file)
                .map(|i| held.swap_remove(i).1)
                .unwrap_or_default();
            MemoryFileState {
                file,
                bytes: bytes(&entries),
                entries,
            }
        })
        .collect();
    let proposal = |pid: &str, task: &str, role, text: &str, minutes| {
        Some(Proposal {
            id: ProposalId::new(pid).ok()?,
            task: task.to_owned(),
            by_role: "cook".into(),
            role,
            text: Fact::new(text).ok()?,
            at: ago(minutes),
        })
    };
    let proposals = [
        proposal(
            "20261218-143000-3fa2c1",
            "acme-i37",
            MemoryFile::Cook,
            "pnpm e2e --repeat 3 catches the redirect flake before CI does.",
            30,
        ),
        proposal(
            "20261218-144500-b07e9d",
            "acme-i41",
            MemoryFile::All,
            "The gateway's burst tests need GATEWAY_FAKE_CLOCK=1.",
            15,
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    (files, proposals)
}

/// The demo's models: Codex's from a cache of invented models, Claude's
/// aliases resolved as Claude Code's settings would say.
fn catalog() -> crate::models::Catalog {
    crate::models::Catalog {
        codex: crate::models::parse_codex_cache(crate::models::FIXTURE),
        claude: crate::models::claude_aliases(|k| {
            let id = match k {
                "ANTHROPIC_DEFAULT_FABLE_MODEL" => "claude-fable-5-2",
                "ANTHROPIC_DEFAULT_OPUS_MODEL" => "claude-opus-5-5",
                "ANTHROPIC_DEFAULT_SONNET_MODEL" => "claude-sonnet-5-5",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL" => "claude-haiku-5-5",
                _ => return None,
            };
            Some(id.to_owned())
        }),
        codex_default: Some("nova-3".into()),
        claude_default: None,
    }
}

fn config() -> kitchn_core::Config {
    let mut c = kitchn_core::Config::default();
    c.owner = "Dana".into();
    c.branch_prefix = "dana/".into();
    c.gh_user = Some("dana-acme".into());
    c.stations.cook.agent = Some(Agent::Claude);
    c.stations.cook.model = Some("sonnet".into());
    c.stations.inspector.agent = Some(Agent::Codex);
    let mut acme = kitchn_core::ProjectConfig::default();
    acme.stations.cook.agent = Some(Agent::Codex);
    acme.stations.cook.model = Some("gpt-6-sol".into());
    c.projects.insert(PROJECT.into(), acme);
    c
}

fn tools() -> Vec<crate::setup::Tool> {
    use crate::setup::Tool;
    let tool = |name, found, needed, what| Tool {
        name,
        found,
        needed,
        what,
    };
    vec![
        tool("rex", true, true, "runs every agent in its own tab"),
        tool("git", true, true, "worktrees and branches"),
        tool("gh", true, true, "issues and pull requests"),
        tool("claude", true, false, "Claude Code agents"),
        tool("codex", true, false, "Codex agents"),
    ]
}

fn accounts() -> Vec<crate::account::GhAccount> {
    use crate::account::GhAccount;
    vec![
        GhAccount {
            login: "dana-acme".into(),
            active: true,
            state: "success".into(),
        },
        GhAccount {
            login: "dana-personal".into(),
            active: false,
            state: "success".into(),
        },
    ]
}

impl Demo {
    /// The demo house, its memory files written to a temporary folder it
    /// owns.
    ///
    /// # Errors
    /// When the temporary folder or the memory files cannot be written.
    pub(super) fn new() -> anyhow::Result<Self> {
        let (memory, proposals) = memory();
        let demo = Self {
            snap: snapshot(Some(PROJECT)),
            all: snapshot(None),
            extra: extras(),
            issues: issues(),
            memory,
            proposals,
            config: config(),
            tools: tools(),
            accounts: accounts(),
            home: tempfile::Builder::new().prefix("kitchn-demo-").tempdir()?,
        };
        demo.write_memory(&demo.opened()?)?;
        Ok(demo)
    }

    /// The project's memory in the demo's home.
    fn opened(&self) -> anyhow::Result<kitchn_core::Memory> {
        Ok(kitchn_core::Memory::new(
            &kitchn_core::Home::new(self.home.path()),
            PROJECT,
            CAP,
        )?)
    }

    /// Today's Memory tab over the demo's facts and proposals, read from
    /// the demo's home.
    #[must_use]
    pub(super) fn memory_tab(&self) -> crate::board_memory::MemoryTab {
        self.opened()
            .map(crate::board_memory::MemoryTab::over)
            .unwrap_or_default()
    }

    fn write_memory(&self, m: &kitchn_core::Memory) -> anyhow::Result<()> {
        m.prepare()?;
        for f in &self.memory {
            for line in &f.entries {
                m.append(f.file, line)?;
            }
        }
        for p in &self.proposals {
            std::fs::write(
                m.dir().join("proposals").join(format!("{}.json", p.id)),
                serde_json::to_string(p)?,
            )?;
        }
        Ok(())
    }

    /// Today's Setup tab for `project`, or the global settings.
    #[must_use]
    pub(super) fn setup_form(&self, project: Option<&str>) -> crate::setup_tui::Form {
        let shown = project.map_or_else(|| self.config.clone(), |p| self.config.for_project(p));
        crate::setup_tui::Form::new(
            &shown,
            &self.tools,
            std::path::Path::new("~/.kitchn-rex"),
            true,
            &self.accounts,
            project,
        )
        .under(&self.config.stations)
        .against(&self.config)
        .models(catalog())
        .embedded()
    }

    /// The detail view of `task` as the live board reads it.
    #[must_use]
    pub(super) fn detail(&self, task: &str) -> Option<crate::board_detail::Detail> {
        let spec = specs().into_iter().find(|s| s.id == task)?;
        let row = spec.row()?;
        let extra = self.extra.get(task);
        Some(crate::board_detail::Detail {
            meta: spec.meta()?,
            state: row.state.clone(),
            report: extra.and_then(|e| {
                e.report.as_ref().map(|r| ReportSummary {
                    outcome: r.outcome.clone(),
                    head: r.head.clone(),
                    gist: r.gist.clone(),
                    lines: r.lines,
                })
            }),
            feed: extra.map(|e| e.feed.clone()).unwrap_or_default(),
            tab_open: row.state.is_live(),
            mid_turn: row.state == TaskState::Working,
            runs: extra
                .map(|e| e.running.as_slice())
                .unwrap_or_default()
                .iter()
                .zip(1..)
                .map(|((minutes, what), n)| crate::hook::OpenRun {
                    id: format!("r{n}"),
                    started_at: ago(*minutes),
                    command: what.clone(),
                    description: what.clone(),
                    background: false,
                })
                .collect(),
            helpers: Vec::new(),
            busy: Vec::new(),
            pr: extra.and_then(|e| e.pr.clone()),
            commits: extra.map(|e| e.commits.clone()).unwrap_or_default(),
            diff: extra.and_then(|e| e.diff),
            time: None,
        })
    }
}

/// The demo house, for tests.
#[cfg(test)]
pub(super) fn house() -> Demo {
    Demo::new().unwrap_or_else(|e| unreachable!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board_detail::Stage;

    #[test]
    fn the_demo_covers_every_state_and_stage() {
        let demo = house();
        let states: Vec<&TaskState> = demo.all.tasks.iter().map(|r| &r.state).collect();
        for want in [
            TaskState::Working,
            TaskState::Done,
            TaskState::Failed,
            TaskState::Blocked("question".into()),
            TaskState::Starting,
        ] {
            assert!(states.contains(&&want), "no {want:?} in the demo");
        }
        let seen: Vec<Stage> = demo.all.tasks.iter().filter_map(|r| r.step).collect();
        for want in [
            Stage::Cooking,
            Stage::Inspecting,
            Stage::Fixing,
            Stage::Question,
            Stage::Failed,
            Stage::ToInspect,
            Stage::Ready,
            Stage::InReview,
        ] {
            assert!(seen.contains(&want), "no {want:?} in the demo");
        }
    }

    #[test]
    fn the_project_board_holds_only_its_project() {
        let demo = house();
        assert_eq!(demo.snap.tasks.len(), 10);
        assert!(demo.snap.tasks.iter().all(|r| r.repo == PROJECT));
        assert_eq!(demo.all.tasks.len(), 12);
        assert_eq!(demo.snap.questions.len(), 2);
        assert_eq!(demo.all.questions.len(), 3);
    }

    #[test]
    fn memory_and_issues_are_filled() {
        let demo = house();
        let facts: usize = demo.memory.iter().map(|f| f.entries.len()).sum();
        assert_eq!(facts, 12);
        assert_eq!(demo.proposals.len(), 2);
        let crate::board_issues::Read {
            rows,
            errors,
            notes,
        } = crate::board_issues::rows(demo.issues);
        assert!(errors.is_empty() && notes.is_empty());
        assert!(rows.len() >= 6, "{rows:?}");
    }

    #[test]
    fn the_demos_home_is_its_own_and_goes_with_it() {
        let demo = house();
        let home = demo.home.path().to_path_buf();
        assert!(home.join("projects").join(PROJECT).join("memory").is_dir());
        let memory = demo.opened().unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(memory.proposals().map(|p| p.len()).ok(), Some(2));
        drop(demo);
        assert!(!home.exists());
    }

    #[test]
    fn an_unknown_task_has_no_detail() {
        let demo = house();
        assert!(demo.detail("acme-i37").is_some());
        assert!(demo.detail("nobody").is_none());
    }
}
