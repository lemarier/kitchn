//! The one error type of `kitchn-core`.

use std::io;
use std::path::PathBuf;

/// Everything that can go wrong in `kitchn-core`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A task id with characters outside `[a-z0-9._-]`, or empty.
    #[error("invalid task id {0:?}: use lowercase letters, digits, '.', '_' and '-'")]
    InvalidTaskId(String),
    /// A Rex block id that does not start with `block:`.
    #[error("invalid Rex block id {0:?}")]
    InvalidBlockId(String),
    /// Text that names no Rex server.
    #[error("invalid Rex server {0:?}")]
    InvalidServer(String),
    /// A pane this Rex server does not have and kitchn has no record of: it
    /// may be on another server.
    #[error(
        "rex {command}: this Rex server has no {block}, and kitchn has no record of the server it is on{closed}"
    )]
    PaneUnrecorded {
        /// The subcommand, such as `block inspect`.
        command: String,
        /// The pane.
        block: String,
        /// How the owner says it is closed.
        closed: String,
    },
    /// A role name kitchn does not know.
    #[error("unknown role {0:?}")]
    UnknownRole(String),
    /// An agent name kitchn does not know.
    #[error("unknown agent {0:?}: use claude or codex")]
    UnknownAgent(String),
    /// A setting kitchn cannot use.
    #[error("invalid setting: {0}")]
    Invalid(String),
    /// Neither `KR_HOME` nor `HOME` is set.
    #[error("no home directory: set KR_HOME or HOME")]
    NoHome,
    /// No task record with this id.
    #[error("no task {0}")]
    NoTask(String),
    /// A task folder holding another task's record.
    #[error("task record {path} names task {found}, not its folder's")]
    WrongId {
        /// The record's path.
        path: PathBuf,
        /// The id written in it.
        found: String,
    },
    /// Reading a file or directory failed.
    #[error("reading {path}: {source}")]
    Read {
        /// What was read.
        path: PathBuf,
        /// Why it failed.
        #[source]
        source: io::Error,
    },
    /// Writing a file or directory failed.
    #[error("writing {path}: {source}")]
    Write {
        /// What was written.
        path: PathBuf,
        /// Why it failed.
        #[source]
        source: io::Error,
    },
    /// A task record that is not the JSON kitchn writes.
    #[error("task record {path} is not valid: {source}")]
    Record {
        /// The record's path.
        path: PathBuf,
        /// What the parser said.
        #[source]
        source: serde_json::Error,
    },
    /// A program could not be started.
    #[error("could not run {program}: {source}")]
    Spawn {
        /// The program.
        program: String,
        /// Why it did not start.
        #[source]
        source: io::Error,
    },
    /// A project memory file would pass its size cap.
    #[error(
        "{file} would be {size} bytes, over its {cap}-byte cap: prune it first (kitchn memory list, then edit or delete entries)"
    )]
    MemoryFull {
        /// The file, such as `cook.md`.
        file: &'static str,
        /// Its size with the new entry.
        size: u64,
        /// The cap (`memoryMaxBytes`).
        cap: u64,
    },
    /// A context draft is over the memory cap.
    #[error(
        "the context draft is {size} bytes, over the {cap}-byte cap: reject it with a reason and run kitchn context again"
    )]
    ContextFull {
        /// The draft's size.
        size: u64,
        /// The cap (`memoryMaxBytes`).
        cap: u64,
    },
    /// A brief template failed to parse or render.
    #[error("brief template: {0}")]
    Template(String),
    /// Rex ran an open but its answer named no pane, and no new pane with the
    /// launch's title could be found in its session: the pane may be running.
    #[error(
        "rex {command}: {message}; the pane may have opened: check session {session} before retrying"
    )]
    RexUnconfirmed {
        /// The subcommand, such as `split`.
        command: String,
        /// What its answer lacked.
        message: String,
        /// The session it opened in.
        session: String,
    },
    /// This thread holds the house lock already: a step under it must use
    /// the held guard, not take the lock again.
    #[error("the house lock at {path} is held by this step already")]
    LockHeld {
        /// The lock file.
        path: PathBuf,
    },
    /// The question has its answer already: it is never answered twice.
    #[error("Q{n} is already answered: {answer}")]
    AlreadyAnswered {
        /// The question's number.
        n: u32,
        /// The answer it has.
        answer: String,
    },
    /// kitchn withdrew the question: it takes no answer.
    #[error("Q{n} was withdrawn: {why}")]
    Withdrawn {
        /// The question's number.
        n: u32,
        /// Why it was withdrawn.
        why: String,
    },
    /// No question with this number.
    #[error("{task} has no Q{n}")]
    NoQuestion {
        /// Who would have asked it.
        task: String,
        /// The number asked for.
        n: u32,
    },
    /// An answer without a number, with no question open to take it.
    #[error("{task} has no open question")]
    NothingOpen {
        /// Who would have asked one.
        task: String,
    },
    /// An answer meant for one question, with several open: which one it
    /// settles is not for kitchn to guess.
    #[error("{task} has {count} open questions; pass --q <n> to answer one: {listed}")]
    SeveralOpen {
        /// Who asked them.
        task: String,
        /// How many are open.
        count: usize,
        /// "Q1 its first line · Q2 its first line".
        listed: String,
    },
    /// A `rex` command failed or answered something unexpected.
    #[error("rex {command}: {message}")]
    Rex {
        /// The subcommand, such as `block call program_status`.
        command: String,
        /// What went wrong.
        message: String,
    },
}

/// `Result` with [`Error`].
pub type Result<T> = std::result::Result<T, Error>;
