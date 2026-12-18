//! The library behind the `kitchn` CLI: task records in kitchn's home folder,
//! the state rules that say what a worker is doing, and the Rex client those
//! rules read.
//!
//! The on-disk format is the one the bash `kr` wrote, so both tools can work
//! on the same tasks while kitchn replaces it.

mod activity;
mod assets;
mod brief;
mod config;
mod error;
mod home;
mod memory;
mod question;
mod rex;
mod state;
mod task;

pub use activity::{
    Activity, Kind as ActivityKind, recent as recent_activity, record as record_activity,
};
pub use assets::{Card, Reader, install_standards, role_card, standards_for};
pub use brief::{
    Briefs, CookBrief, ExpediteBrief, Finding, FixBrief, InspectBrief, IssueDraftBrief, PlanBrief,
    ResearchBrief, SousBrief, StackInfo, demote_headings, without_memory,
};
pub use config::{Config, Post, ProjectConfig, Station, Stations, valid_login};
pub use error::{Error, Result};
pub use home::{Home, HouseLock};
pub use memory::{
    Fact, FileState as MemoryFileState, MAX_FACT_CHARS, Memory, MemoryFile, Proposal, ProposalId,
    entry_line,
};
pub use question::{
    AskAction, Asking, Question, answer, answer_open as answer_open_questions, ask, open_questions,
    questions, record as record_question,
};
pub use rex::{Launch, Pane, Place, ProgramStatus, Rex, RexCli, SplitDirection, StatusRecord};
pub use state::{
    COOK_REPORT, PLAN_DIR, Staged, TaskState, collect, observe, output_path, stage, state_of,
};
pub use task::{Agent, BlockId, LAUNCH_FAILED, MarkedDone, Role, TaskId, TaskMeta};
