//! The library behind the `kitchn` CLI: task records in kitchn's home folder,
//! the state rules that say what a worker is doing, and the Rex client those
//! rules read.
//!
//! Records written by kitchn's earlier shell version still read.

mod activity;
mod assets;
mod brief;
pub mod child;
mod config;
mod error;
mod file_lock;
mod home;
mod identity;
mod lines;
mod memory;
mod pane_server;
pub mod private;
mod question;
mod redact;
mod report;
mod rex;
mod runs;
mod self_check;
mod state;
mod task;
#[cfg(test)]
mod test_exe;
#[cfg(test)]
mod test_exe_tests;
mod time;

pub use activity::{
    Activity, Feed, Kind as ActivityKind, read as read_activity, recent as recent_activity,
    record as record_activity,
};
pub use assets::{Card, Reader, install_standards, role_card, standards_for};
pub use brief::{
    AdoptedBrief, Briefs, ContextBrief, CookBrief, EarlierRead, ExpediteBrief, Fetched, Finding,
    FixBrief, FixTaker, InspectBrief, IssueDraftBrief, LiveFacts, Notes, PassBrief, PassCommit,
    PlanBrief, PreviousReview, ResearchBrief, SousBrief, StackInfo, demote_headings, quoted,
    without_memory,
};
pub use config::{
    AGENT_DEFAULT, CODEX_DEFAULT_MODEL, CODEX_QUICK_MODEL, Config, DEFAULT_SUBAGENT_CAP,
    KITCHN_DEFAULT, MAX_SUBAGENT_CAP, Post, ProjectConfig, ReviewGuide, Station, Stations,
    UsdBudget, WorkersGh, valid_login, valid_model,
};
pub use error::{Error, Result};
pub use file_lock::FileLock;
pub use home::{Home, HouseLock};
pub use identity::{CommitIdentity, SignFormat, Signing};
pub use lines::{Lines, read as read_lines};
pub use memory::{
    AcceptedContext, Busy as ContextBusy, ContextDraft, ContextRun, DiffLine,
    DraftKey as ContextDraftKey, Fact, FileState as MemoryFileState, MAX_FACT_CHARS, Memory,
    MemoryFile, Proposal, ProposalId, RunStart as ContextRunStart, RunState as ContextRunState,
    entry_line, line_diff, valid_project,
};
pub use pane_server::RexServer;
pub use question::{
    AskAction, Asking, IncidentRef, Pick, Question, WITHDRAWN_BY, answer,
    answer_open as answer_open_questions, ask, ask_held, claim as claim_answer,
    delivered as answer_delivered, not_answered, open_questions, questions, questions_checked,
    read as read_questions, record as record_question, record_held as record_question_held,
    withdraw as withdraw_question,
};
pub use redact::{REDACTED, redact};
pub use report::{Report, ReportOutcome, outcome_line, outcome_said};
pub use rex::{
    AgentProcess, Launch, Pane, PaneExit, PaneProcess, PaneProcessInfo, Place, Placed,
    ProgramStatus, Recorded, Rex, RexCli, SplitDirection, Standing, StatusRecord,
};
pub use runs::{
    Ended as RunEnded, Failed as RunFailed, Findings, Ledger as RunLedger, RunEntry, RunId,
    RunRole, Started as RunStarted, Usage, Verdict, parse as parse_runs, read as read_runs,
    record as record_run,
};
pub use self_check::{SELF_CHECK_FIELD, self_check_labels, self_check_missing};
pub use state::{
    COOK_REPORT, Cause, INTERRUPTED, Mark, ORDER_AT, Observation, PAUSED, PLAN_DIR,
    RESUME_GRACE_SECS, RESUMED_AT, Staged, TaskState, collect, cook_report, modified_nanos,
    modified_secs, new_work_at, observe, observe_why, output_path, stage, state_of, state_why,
};
pub use task::{
    AWAITING_START, Agent, BlockId, LAUNCH_FAILED, MarkedDone, Role, START, TaskId, TaskMeta,
};
pub use time::{
    now_utc, now_utc_millis, now_utc_precise, unix_from_utc, unix_nanos_from_utc, utc_from_unix,
};
