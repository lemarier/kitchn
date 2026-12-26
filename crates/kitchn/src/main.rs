//! `kitchn`: run kitchn's brigade of coding agents in Rex.

// First: its print macros stand in for std's in every module after it.
#[macro_use]
mod pipe;

mod account;
mod activity;
mod adopt;
mod advisory;
mod approval;
mod ask;
mod azure;
mod board;
mod board_detail;
mod board_issues;
mod board_keep;
mod board_keys;
mod board_memory;
mod board_questions;
mod board_status;
mod bounded;
mod briefs;
mod build;
mod caller;
mod cause;
mod change_head;
mod change_work;
mod changes;
mod check_runs;
mod ci;
mod ci_command;
mod code_host;
mod codex_session;
mod compact;
mod config_key;
mod context;
mod cook;
mod desk;
mod dialog;
mod dishwash;
mod disk;
mod done;
mod expedite;
mod fix;
mod flush;
mod github_budget;
mod github_status;
mod headless;
mod heartbeat;
mod hook;
mod human;
mod identity;
mod incident;
mod inspect;
mod issue;
mod job_log;
mod job_output;
mod jobs;
mod jobs_pane;
mod keepalive;
mod land;
mod land_checks;
mod lane;
mod launch;
mod load;
mod memory;
mod message;
mod model_picker;
mod models;
mod new;
mod next;
mod notify;
mod ops;
mod orders;
mod outbox;
mod outward;
mod own_commands;
mod own_waits;
mod palette;
mod pane_lock;
mod pause;
mod peek;
mod pipeline;
mod plan;
mod plan_issues;
mod planner;
mod proc_env;
mod procs;
mod push;
mod queue;
mod ready;
mod rebase;
mod refresh;
mod release_kept;
mod remote_host;
mod repo;
mod research;
mod resume;
mod review;
mod run_notice;
mod sandbox;
mod screen;
mod setup;
mod setup_tui;
mod signing;
mod silence;
mod skill;
mod slow;
mod sous;
mod ssh_config;
mod stack;
mod stats;
mod status;
mod steps;
mod sync;
#[cfg(test)]
#[path = "../../kitchn-core/src/test_exe.rs"]
mod test_exe;
#[cfg(all(test, target_os = "macos"))]
mod test_fd;
#[cfg(test)]
mod test_git;
#[cfg(test)]
mod test_rex;
mod tidy;
mod time_use;
mod todo;
mod todo_next;
mod trust;
mod update;
mod usage;
mod util;
mod verdict;
mod wait_proc;
mod warm;
mod watch;
mod workspace;

use std::collections::BTreeSet;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

/// Run kitchn's brigade of coding agents in Rex.
#[derive(Debug, Parser)]
#[command(name = "kitchn", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// On an error, print each cause it went through, not only the first
    /// and the last.
    #[arg(long, global = true)]
    verbose: bool,
}

// A command with several options takes a struct of its own: clap builds every
// option written here in one stack frame, over a megabyte in a debug build.
#[derive(Debug, Subcommand)]
enum Command {
    /// Start kitchn on this repository: where it is hosted, the watcher, and
    /// its sous-chef with the board in Rex (again: reopens them).
    New {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
    },
    /// Start a cook for an issue or a written task: a worktree on a new branch, and the agent
    /// in a tab with its brief.
    Cook(CookFlags),
    /// A read-only commis answers a question about the repository in a
    /// detached worktree and writes research.md.
    Research(ResearchFlags),
    /// Plan a goal: Claude and Codex research it, then a gardener writes the
    /// plan, has it inspected and creates issues only after you approve.
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Plan(PlanFlags),
    /// Have the other agent check a finished result, read only, in a pane
    /// under the subject's tab.
    Inspect(InspectFlags),
    /// Push cooks' reviewed branches onto their target, together, through
    /// the pass: fixed checks and a build of every commit, a read-only agent
    /// on each history, then the repository's checks once on the result.
    Land(land::LandArgs),
    /// Fold a finished cook's fixup commits and sign its commits as the
    /// project does, outside the cook's tab: agents commit unsigned. Its
    /// files stay as they are; when they are the reviewed ones, on the same
    /// base, the signed head counts as reviewed. Commits already on origin
    /// are left alone. For the project's sous-chef and the owner.
    Fold {
        /// The cook.
        task: String,
        /// The branch of origin its work is for (default: the reviewed one,
        /// else its base).
        #[arg(long, value_name = "BRANCH")]
        onto: Option<String>,
    },
    /// Create an issue on the repository's code host, or draft one with an
    /// agent first.
    Issue {
        #[command(subcommand)]
        action: IssueAction,
    },
    /// Review pull or merge requests at their exact heads, read only, in
    /// detached worktrees (once per head without --again). One starts now;
    /// several (or --by) are queued bottom of stack first; none shows the
    /// queue; --post asks the owner to post a settled review.
    Expedite(ExpediteFlags),
    /// Print the settled review at a pull or merge request's live head; exits
    /// 1 when there is none. Reviews at older heads are noted as stale.
    Verdict {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
        /// The pull or merge request's number.
        number: u64,
    },
    /// Close finished panes: inspections, reviews and researches with a saved
    /// result, and cooks that finished, went quiet and asked nothing.
    Tidy {
        /// Close them; without this, only show what would close.
        #[arg(long)]
        confirm: bool,
    },
    /// Hold a cook's finished inspections for the sous-chef instead of
    /// typing them into its tab; --off delivers the ones waiting.
    Hold {
        /// Lift the hold and deliver what waits.
        #[arg(long)]
        off: bool,
        /// The cook.
        task: String,
    },
    /// Keep tasks' worktrees from dishwash and clean until you decide on them
    /// (new cooks start protected).
    Protect {
        /// Lift the protection.
        #[arg(long)]
        off: bool,
        /// The tasks.
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Release finished tasks and move their worktrees to the trash, only
    /// with proof nothing in them would be lost (the work is pushed, or on
    /// another branch without origin). HEAD is pinned at
    /// refs/kitchn/kept/<task>-<time> first. `--restore <task>` brings a
    /// trashed worktree back. `--empty` deletes trash entries and `--trim`
    /// their build output, each only past every check; no pin is deleted.
    Dishwash(DishwashFlags),
    /// Bring a closed cook's whole conversation back in a new tab, and wait
    /// for its empty prompt.
    Reopen {
        /// The cook's task id.
        id: String,
        /// The first message the reopened cook gets.
        #[arg(long)]
        say: Option<String>,
    },
    /// Ask a question, then stop: from a worker's tab it goes to the
    /// sous-chef; from the sous-chef's tab, to the owner on the board's
    /// Questions tab. The answer is typed into the asking tab.
    Ask {
        /// The asking task (default: `KR_TASK`).
        #[arg(long)]
        task: Option<String>,
        /// The question: one short line.
        text: String,
        #[command(flatten)]
        offer: ask::Offer,
    },
    /// Remember a fact about this project for later briefs. From the owner's
    /// terminal or the sous-chef it is kept at once; from another worker it
    /// is proposed to the sous-chef.
    Remember {
        /// The fact, one short line.
        text: String,
        /// Only for this role: cook, inspector, expediter, commis, gardener
        /// or sous (default: all).
        #[arg(long, default_value = "all")]
        role: kitchn_core::MemoryFile,
        /// A folder inside the project (the owner's terminal only; workers
        /// use their own project).
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
    },
    /// What the owner has to do and the sous-chef's own follow-ups, on the
    /// board's To-do tab. The owner and the sous-chef add and tick them; a
    /// worker's add is proposed to its sous-chef.
    Todo {
        #[command(subcommand)]
        action: TodoAction,
        /// A folder inside the project (the owner's terminal only; workers
        /// and the sous-chef use their own project).
        #[arg(short = 'C', default_value = ".", global = true)]
        dir: std::path::PathBuf,
    },
    /// The project's memory: list it, forget a fact, or accept or reject a
    /// proposed one.
    Memory {
        #[command(subcommand)]
        action: MemoryAction,
        /// A folder inside the project (the owner's terminal only).
        #[arg(short = 'C', default_value = ".", global = true)]
        dir: std::path::PathBuf,
    },
    /// The project overview every brief carries once accepted. Alone, it
    /// starts a read-only commis that drafts one from the default branch;
    /// show, accept or reject the draft (the owner or the sous-chef).
    Context {
        #[command(subcommand)]
        action: Option<ContextAction>,
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".", global = true)]
        dir: std::path::PathBuf,
        /// claude or codex (default: the commis station in kitchn's settings).
        #[arg(long)]
        agent: Option<kitchn_core::Agent>,
        /// The agent's model (default: the commis station's).
        #[arg(long)]
        model: Option<String>,
    },
    /// Take an open pull request on as a task: its head in a worktree, its
    /// text, review threads and CI in the brief, attached for the
    /// heartbeat. Starts nothing without --start; again returns the task.
    Adopt {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
        /// Start the cook (else it waits; the next step is printed).
        #[arg(long)]
        start: bool,
        /// With --start: start even when the house is full (the owner and
        /// sous-chef only; without it, a full house queues it).
        #[arg(long, requires = "start")]
        now: bool,
        /// Adopt the open pull requests it is stacked on too, bottom-up,
        /// one task each.
        #[arg(long)]
        stack: bool,
        /// claude or codex (default: the cook station's).
        #[arg(long)]
        agent: Option<kitchn_core::Agent>,
        /// The agent's model (default: the cook station's).
        #[arg(long)]
        model: Option<String>,
        /// List the open pull requests no task works on yet, instead of
        /// adopting one.
        #[arg(long, conflicts_with_all = ["pr", "start", "stack", "agent", "model"])]
        list: bool,
        /// With --list: print JSON (the palette's format).
        #[arg(long, requires = "list")]
        json: bool,
        /// The pull request: its number, or its page.
        #[arg(required_unless_present = "list")]
        pr: Option<String>,
    },
    /// Tie a pull request to a cook by hand; the heartbeat then watches it.
    Attach {
        /// The cook's task.
        id: String,
        /// The pull request number.
        pr: u64,
    },
    /// Answer a worker's open question: recorded, then typed into its tab.
    /// A question is answered once: an answered one is refused, nothing typed.
    Answer(AnswerFlags),
    /// The project's sous-chef: start or reopen it (default), say something to
    /// it, turn it on or off, or list every project's.
    #[command(name = "souschef", alias = "sous")]
    Sous {
        #[command(subcommand)]
        action: Option<SousAction>,
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".", global = true)]
        dir: std::path::PathBuf,
        /// Start it even after 3 starts in 10 minutes.
        #[arg(long, global = true)]
        force: bool,
    },
    /// What's new in kitchn, by version, newest first.
    Changes {
        /// Only what came after this version.
        #[arg(long)]
        since: Option<String>,
    },
    /// Replace this kitchn with the latest release, checked against its
    /// checksum, then restart the boards and the watcher on it.
    Update {
        /// Only say whether there is a newer release.
        #[arg(long)]
        check: bool,
    },
    /// Append one of the watcher's events, redacted, to watch.log. Run by
    /// the watcher, not by hand.
    #[command(hide = true)]
    WatchLog {
        /// How serious it is.
        level: watch::EventLevel,
        /// The event, in kitchn's own words.
        text: String,
    },
    /// Mark a pane's tab unread in every Rex app connected. Run by the
    /// watcher, not by hand.
    #[command(hide = true)]
    WatchUnread {
        /// The pane (block:…) whose tab is marked.
        block: String,
    },
    /// Run kitchn's Rex watcher (events, hand-backs, tidy, disk).
    Watch(WatchArgs),
    /// Which open issue to cook next, and why the others wait.
    Next {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
        /// Print JSON (the palette's format).
        #[arg(long)]
        json: bool,
    },
    /// A fresh agent fixes a cook's branch from inspections, a review, PR
    /// threads or your note (at most two rounds without --again). When the
    /// house is full, a cook idle at its prompt takes the round itself.
    Fix {
        #[command(flatten)]
        args: fix::FixArgs,
        /// Start now even when the house is full (the owner and sous-chef
        /// only; without it, a full house queues it, or gives it to the
        /// cook when that is idle at its prompt).
        #[arg(long)]
        now: bool,
    },
    /// Drop a command that waits for room (`queued-…` in kitchn status). One
    /// already started is refused.
    Cancel {
        /// The queued command's id.
        #[arg(value_name = "QUEUED-ID")]
        id: String,
    },
    /// Push a cook's branch to GitHub as the project's account, once the
    /// owner approved exactly that head. Never forced, never to the branch
    /// the work lands on (kitchn land does that). The owner and the
    /// sous-chef only.
    Push {
        /// The cook.
        task: String,
        /// Ask the owner, on the board, to approve it instead.
        #[arg(long)]
        ask: bool,
    },
    /// Comment on an issue or a pull request on GitHub as the project's
    /// account, once the owner approved exactly that text. The owner and the
    /// sous-chef only.
    Comment(outward::post::CommentArgs),
    /// Pull requests on GitHub.
    Pr {
        #[command(subcommand)]
        action: PrAction,
    },
    /// The points of the review on a cook's pull request, from people and
    /// bots: list them, record what became of each, ask to post the replies.
    /// GitHub only.
    Review {
        /// The cook (default: the caller's own task).
        #[arg(long, global = true)]
        task: Option<String>,
        #[command(subcommand)]
        action: review::command::ReviewAction,
    },
    /// Put a cook's branch on its target's current head when that rebases
    /// cleanly (run by the cook before it reports; kitchn inspect does it
    /// too). Prints the head, then what happened; a conflict is an order.
    Rebase {
        /// The cook (default: the caller's own task).
        task: Option<String>,
        /// Put it on top of another cook's open pull request that changes
        /// the same files first (GitHub only, a branch never pushed).
        #[arg(long)]
        stack: bool,
    },
    /// Set kitchn up: your settings, a check of the tools it needs, the
    /// standards, kitchn's skill, and (asked first) the agents' links to the
    /// skill and its palette in Rex.
    Setup(SetupFlags),
    /// Show the settings, open them in your editor, or get or set one.
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    /// Alert each task's sous-chef once about a process it launched that runs
    /// past the settings' processAlertMinutes; stops nothing (a preview
    /// without --confirm).
    Watchdog {
        /// Send the alerts; without it, only list them.
        #[arg(long)]
        confirm: bool,
    },
    /// Note how a task goes in its activity feed (from an agent's tab; the
    /// task defaults to `KR_TASK`). Also records the commit, as a checkpoint.
    Ping {
        /// The task (default: `KR_TASK`).
        #[arg(long)]
        task: Option<String>,
        /// One line on how it goes.
        text: String,
        /// What you do next.
        #[arg(long)]
        next: Option<String>,
    },
    /// Keep working cooks' activity current, ask quiet ones for a status,
    /// and tell the sous-chef about ones that stay quiet (a preview without
    /// --confirm).
    Heartbeat {
        /// Act; without it, only say what it would do.
        #[arg(long)]
        confirm: bool,
    },
    /// Mark a cook finished by hand: it counts as done and tidy closes its tab.
    #[command(override_usage = "kitchn done <TASK> <WHY>...")]
    Done {
        /// The task id.
        task: String,
        // Optional to clap, so that a missing reason gets kitchn's message
        // naming it rather than clap's generic one.
        /// Why it is done (required; several words need no quotes).
        #[arg(value_name = "WHY")]
        why: Vec<String>,
    },
    /// Keep a stuck task aside: it leaves the open lanes for the parked
    /// one, its worktree and branch stay (protected), and `kitchn unpark`
    /// brings it back.
    #[command(override_usage = "kitchn park <TASK> <WHY>...")]
    Park {
        /// The task id.
        task: String,
        /// Why it is parked (required; several words need no quotes).
        #[arg(value_name = "WHY")]
        why: Vec<String>,
    },
    /// Bring a parked task back to its lane.
    Unpark {
        /// The task id.
        task: String,
    },
    /// Run a failed cook or inspection again: a cook that failed on start
    /// starts afresh with its brief, else its conversation resumes; an
    /// inspection runs as its next round.
    Recover {
        /// kitchn's one automatic retry of a start failure (the watcher
        /// starts it; not by hand).
        #[arg(long, hide = true)]
        auto: bool,
        /// The task id.
        task: String,
        /// Start now even when the house is full (the owner and sous-chef
        /// only; without it, a full house queues it).
        #[arg(long)]
        now: bool,
    },
    /// The exact brief a task or a project's sous-chef was started with.
    Brief {
        /// A task id, or a project name for its sous-chef.
        target: String,
        /// Print only where the briefs are.
        #[arg(long)]
        path: bool,
    },
    /// A task's latest activity and screen, without opening its tab.
    Peek {
        /// The task id.
        id: String,
        /// Screen lines to show.
        #[arg(long, default_value_t = 40)]
        lines: usize,
    },
    /// What each task launched (processes started in its worktree and their
    /// children), with run time, CPU and memory.
    Procs {
        /// Only this task.
        id: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Stop one process a task launched (never anything else).
    Stop {
        /// The task.
        task: String,
        /// The process, from kitchn procs.
        pid: u32,
    },
    /// Give a worker an order: typed into its tab once its prompt is empty,
    /// recorded in its feed. Says "told" once a turn started, "queued" when
    /// a dialog or unsent text is in the way: do not tell it again then.
    Tell {
        /// The task.
        task: String,
        /// The order.
        text: String,
        /// A mechanical order for a cook that finished: its idle tab is
        /// replaced by a fresh agent at the quick station (a fast model)
        /// with its brief and this order (kitchn fix --quick --note).
        #[arg(long)]
        quick: bool,
    },
    /// Claude Code / Codex hook: logs a command an agent launches (pre) or
    /// that ended (post). Run by the agents, not by hand; always succeeds.
    #[command(hide = true)]
    Hook {
        /// The hook: start, pre, post, stop, prompt, subagent-start or
        /// subagent-stop.
        phase: hook::Phase,
    },
    /// Claude Code status line in kitchn's sessions: saves the rate limits
    /// and prints the user's own status line. Run by Claude, not by hand;
    /// always succeeds.
    #[command(hide = true)]
    Statusline,
    /// Copies stdin to stdout with secrets taken out, for scripts that log
    /// (the Rex palette's palette.log).
    #[command(hide = true)]
    Redact,
    /// Tells the owner, through Rex, what happened to a task or what a
    /// palette action did. Run by kitchn's Rex scripts.
    #[command(hide = true)]
    Notify(NotifyFlags),
    /// What an agent's tab runs: puts `--path` first in `PATH`, reports how Rex
    /// can resume the agent, and becomes it. Run by Rex, not by hand.
    #[command(hide = true)]
    TabExec {
        /// The `PATH` kitchn was started with.
        #[arg(long)]
        path: Option<String>,
        /// The resume plan (JSON) its reporter reports.
        #[arg(long)]
        resume: Option<String>,
        /// The program and its arguments.
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// Reports an agent's resume record to its terminal once it runs. Run by
    /// kitchn, not by hand.
    #[command(hide = true)]
    ResumeReport(ResumeReportFlags),
    /// Claude's and Codex's remaining usage: what is left of each window,
    /// as a bar and a percentage, and when it resets.
    Usage {
        /// The readings as JSON.
        #[arg(long)]
        json: bool,
    },
    /// What the run ledger says about the brigade's work.
    Stats {
        #[command(subcommand)]
        what: StatsWhat,
    },
    /// Runs one read-only worker in its pane (kitchn starts it; not by hand).
    #[command(hide = true)]
    Headless(HeadlessFlags),
    /// Open tasks and their state, as a table or JSON.
    Status {
        /// Print JSON: each record with its state and output path.
        #[arg(long)]
        json: bool,
        /// Keep each state and what decided it, and note its changes in the
        /// task's feed; a done task reads failed only on a second look (the
        /// watcher's mode). Only with --json.
        #[arg(long, requires = "json")]
        record: bool,
        /// Show each task's output path too.
        #[arg(long, conflicts_with = "json")]
        paths: bool,
        /// Show every settled task, not only the 10 newest (--json always
        /// has every task).
        #[arg(long)]
        all: bool,
        /// Only these tasks.
        ids: Vec<String>,
    },
    /// A live board: one project's tasks, questions and sous-chef, or every project's.
    Board {
        /// Only this project (its checkout's folder name, such as eu-fstp).
        project: Option<String>,
        /// Draw over a made-up demo house: nothing is read or started.
        #[arg(long, hide = true, conflicts_with = "project")]
        demo: bool,
    },
    /// Wait until the tasks stop working. Exits 10 when one is blocked, 11 when
    /// one failed, 124 when --for runs out.
    Wait {
        /// Give up after this many seconds.
        #[arg(long = "for")]
        limit: Option<u64>,
        /// Only these tasks (default: every open task).
        ids: Vec<String>,
    },
    /// The checks of the default branch, or of one pull request, from the copy
    /// kitchn reads from GitHub every five minutes and shares: failed ones with
    /// their link. Never asks GitHub more often than that. With --wait, exits 0
    /// once they pass (or it is merged), 1 when one fails (or it is closed), 124
    /// on timeout.
    Ci(CiFlags),
    /// The repositories a security advisory (npm packages) affects among all
    /// those of this repository's GitHub owner, with the version in use and
    /// whether it is a dev or runtime dependency. Read only: it starts
    /// nothing. Exits 1 when some repository could not be checked.
    Advisory {
        /// The advisory's id: GHSA-xxxx-xxxx-xxxx.
        id: advisory::GhsaId,
        /// A folder of one of the owner's repositories.
        #[arg(short = 'C', long = "dir", default_value = ".")]
        dir: std::path::PathBuf,
    },
    /// Wait until a process the task launched exits, instead of a sleep
    /// loop: prints its exit code (known for a kitchn job) and the last lines
    /// of its log. Exits with the process's failing code, 124 on timeout.
    WaitProc(WaitProcFlags),
    /// Whether a finished cook's branch is ready to land, read only; its
    /// sous-chef is told once per head (the cook's stop hook and the watcher
    /// run it). The result goes to watch.log.
    #[command(hide = true)]
    Ready {
        /// The cook's task id.
        task: String,
    },
    /// Type what waits for an agent at its first empty prompt (its stop
    /// hook and the commands that leave a line waiting run it).
    #[command(hide = true)]
    Flush {
        /// The task its agent runs as; a sous-chef's is <project>-sous.
        task: String,
    },
    /// Type a finished inspection into its cook's tab (the watcher does this).
    Deliver {
        /// The inspection's task id.
        #[arg(required_unless_present = "pending")]
        id: Option<String>,
        /// Every finished inspection that waited for its cook's checks
        /// (kitchn inspect --checks) and whose checks have ended, and every
        /// one its cook asked for and has not read.
        #[arg(long, conflicts_with = "id")]
        pending: bool,
    },
    /// Free space, and each worktree's build output with when it is
    /// trimmed or why it stays.
    Disk {
        /// Run the pass (the watcher does): trim idle build output, warn
        /// under the floor, ask about finished cooks.
        #[arg(long)]
        tend: bool,
    },
    /// Remove target/ from worktrees whose worker is not running.
    Clean {
        /// Remove it; without this, only show what would go.
        #[arg(long)]
        confirm: bool,
    },
    /// Long-running background commands, recorded so the board shows them
    /// and tidy and dishwash keep their task while they run.
    /// The machine's load and the house's room for agents; with --confirm
    /// (the watcher, each minute) record it, slow or restore cooks' builds
    /// and start queued work that has room.
    Load {
        /// Record and act; without it, only show.
        #[arg(long)]
        confirm: bool,
        /// Print JSON.
        #[arg(long, conflicts_with = "confirm")]
        json: bool,
    },
    /// Pause a cook for load: at its next turn boundary (told to reach a
    /// checkpoint first when mid-turn), its builds stopped and its tab
    /// closed; `kitchn resume` reopens the same conversation.
    #[command(override_usage = "kitchn pause <TASK> [WHY]...")]
    Pause {
        /// The cook.
        task: String,
        /// Why (default: load).
        #[arg(value_name = "WHY")]
        why: Vec<String>,
    },
    /// Resume a paused cook in its conversation, with a note on its pause.
    Resume {
        /// The cook.
        task: String,
    },
    /// Set a task's priority: high is never slowed or paused, low goes first.
    Priority {
        /// The task id.
        task: String,
        /// high, normal or low.
        level: load::Priority,
    },
    Job {
        #[command(subcommand)]
        action: JobAction,
    },
    /// GitHub accounts, each signed in once in a private folder of kitchn's:
    /// projects name them (kitchn identity set --account).
    Account {
        #[command(subcommand)]
        action: AccountAction,
    },
    /// The project's identity: the GitHub account kitchn uses for it and
    /// who its commits are by.
    Identity {
        #[command(subcommand)]
        action: IdentityAction,
    },
    /// Warm builds: new worktrees start from a clone of the nearest warm
    /// build output (target/) instead of building from cold.
    Warm {
        #[command(subcommand)]
        action: WarmAction,
    },
}

#[derive(Debug, Subcommand)]
enum AccountAction {
    /// Sign an account in, in your terminal: gh asks how, and its token
    /// stays in kitchn's folder. Your own gh login is not touched.
    Add {
        /// The tool it is for.
        tool: account::Tool,
        /// The login it must be (default: whoever signs in).
        login: Option<String>,
    },
    /// The accounts signed in and the projects that use them.
    List,
    /// Ask GitHub whether each account's login works and is its own.
    Check {
        /// The tool it is for.
        #[arg(default_value = "github")]
        tool: account::Tool,
        /// One account (default: all, and those projects name).
        login: Option<String>,
    },
    /// Remove an account no project, open task or sous-chef uses.
    Remove {
        /// The tool it is for.
        tool: account::Tool,
        /// Its login.
        login: String,
    },
}

#[derive(Debug, Subcommand)]
enum IdentityAction {
    /// The project's account, commit identity and worktree settings.
    Show {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
    },
    /// Infer what the project's identity lacks: the logged-in gh account
    /// that can push, then its name and email. Several: asks on the board.
    Infer {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
    },
    /// Set the project's identity. An account alone takes its name and
    /// email from GitHub.
    Set {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
        /// The GitHub account (as `kitchn account list` names it).
        #[arg(long)]
        account: Option<String>,
        /// The commit name.
        #[arg(long)]
        name: Option<String>,
        /// The commit email.
        #[arg(long)]
        email: Option<String>,
        /// How commits are signed: off, or <openpgp|ssh|x509>:<key>
        /// (ssh: a `.pub` file or `key::<public key>`).
        #[arg(long)]
        sign: Option<String>,
    },
    /// Check that every commit unique to a branch is by the project's
    /// identity, as author and committer.
    Check {
        /// A cook task (default: the branch checked out in -C, against the
        /// default base).
        task: Option<String>,
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
    },
    /// Let each kitchn worktree of the repository carry the identity in
    /// its own config.worktree (sets extensions.worktreeConfig).
    WorktreeConfig {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
        /// Do it; without this, only show what would change.
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Debug, Subcommand)]
enum WarmAction {
    /// Keep a clone of this worktree's build output as its repository's
    /// seed (under the warmDir setting), replacing the one kept before.
    Keep {
        /// A folder inside the worktree.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
    },
    /// Seed a new worktree's build output. Run by kitchn when it creates a
    /// worktree, not by hand.
    #[command(hide = true)]
    Seed {
        /// The task whose feed records what it did.
        #[arg(long)]
        task: Option<String>,
        /// No file's mtime is set after this time (milliseconds since the
        /// epoch).
        #[arg(long)]
        until_ms: Option<u64>,
        /// The worktree.
        worktree: std::path::PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum TodoAction {
    /// Add a to-do: yours, unless --for says whose (from a worker: propose
    /// one for the owner).
    Add {
        /// What to do, one line.
        text: String,
        /// Whose it is, when not yours.
        #[arg(long = "for", value_enum)]
        side: Option<todo::Side>,
        /// The task it is about.
        #[arg(long)]
        about: Option<String>,
        /// When it is due: a span (45m, 2h, 3d) or a UTC time
        /// (2026-12-22T09:00Z).
        #[arg(long)]
        due: Option<String>,
    },
    /// Tick a to-do.
    Done {
        /// The to-do, from kitchn todo list.
        id: todo::TodoId,
    },
    /// Say which of its to-dos each sous-chef is handed next, or what that
    /// waits for.
    Next {
        /// Hand it over where the sous-chef is idle (the watcher does this).
        #[arg(long)]
        confirm: bool,
    },
    /// The open to-dos and whose each is: the owner's first, then the
    /// soonest due.
    List {
        /// The done ones too.
        #[arg(long)]
        all: bool,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
}

fn run_todo(action: TodoAction, dir: &std::path::Path) -> Result<()> {
    match action {
        TodoAction::Add {
            text,
            side,
            about,
            due,
        } => todo::run_add(&text, side, about.as_deref(), due.as_deref(), dir),
        TodoAction::Done { id } => todo::run_done(id, dir),
        TodoAction::Next { confirm } => todo_next::run(confirm),
        TodoAction::List { all, json } => todo::run_list(all, json, dir),
    }
}

#[derive(Debug, Subcommand)]
enum JobAction {
    /// Start a command detached: its own process group, its output to the
    /// log, recorded for its task or sous-chef.
    #[command(override_usage = "kitchn job start [OPTIONS] --log <FILE> -- <COMMAND>...")]
    Start {
        /// The task or sous-chef it belongs to (default: `KR_TASK`).
        #[arg(long)]
        task: Option<String>,
        /// A short name for the board (default: the program's).
        #[arg(long)]
        name: Option<String>,
        /// Where its output and errors go (appended).
        #[arg(long)]
        log: std::path::PathBuf,
        #[command(flatten)]
        watch: JobLogArgs,
        /// The command and its arguments, after `--`.
        #[arg(required = true, last = true)]
        command: Vec<String>,
    },
    /// Record a process of yours already running, to watch only (its start
    /// time is kept, so a reused pid is never taken for it).
    Add {
        /// The process.
        pid: u32,
        /// The file it writes its output to.
        #[arg(long)]
        log: std::path::PathBuf,
        /// The task or sous-chef it belongs to (default: `KR_TASK`).
        #[arg(long)]
        task: Option<String>,
        /// A short name for the board (default: the program's).
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        watch: JobLogArgs,
    },
    /// Every job: its owner, state, start, progress and its log's last line.
    List {
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Follow what a task's running jobs write to their logs, until the
    /// task is over (the pane beside a cook runs it).
    Output {
        /// The task or sous-chef whose jobs to follow (default: `KR_TASK`).
        #[arg(long)]
        task: Option<String>,
        /// Also show the jobs started since, over or not (seconds since
        /// 1970): those a cook ran before its pane was up.
        #[arg(long, hide = true)]
        since: Option<u64>,
    },
    /// Stop a running job kitchn started: TERM to its group, KILL after 10
    /// seconds (a preview without --confirm).
    Stop {
        /// The job, from kitchn job list.
        id: jobs::JobId,
        /// Stop it; without this, only say what would be stopped.
        #[arg(long)]
        confirm: bool,
    },
    /// Forget a job that no longer runs.
    Forget {
        /// The job, from kitchn job list.
        id: jobs::JobId,
    },
    /// Tell once how each job ended, to the task that started it and, for a
    /// check or a failure, to its sous-chef; and a sous-chef about a job gone
    /// quiet (the watcher runs it; a preview without --confirm).
    #[command(hide = true)]
    Sweep {
        /// Tell; without this, only print.
        #[arg(long)]
        confirm: bool,
        /// Tell only the job with this exit file (a job's own sweep, as it
        /// ends), waiting a bounded time for its record and its lock.
        #[arg(long, value_name = "EXIT_FILE")]
        ended: Option<std::path::PathBuf>,
    },
}

/// `kitchn job` and `kitchn identity`.
fn run_jobs_or_identity(cmd: Command) -> Result<()> {
    match cmd {
        Command::Job { action } => run_job(action),
        Command::Identity { action } => run_identity(action),
        Command::Account { action } => run_account(action),
        _ => anyhow::bail!("not a job, identity or account command"),
    }
}

fn run_account(action: AccountAction) -> Result<()> {
    match action {
        AccountAction::Add {
            tool: account::Tool::Github,
            login,
        } => account::run_add(login.as_deref()),
        AccountAction::List => account::run_list(),
        AccountAction::Check {
            tool: account::Tool::Github,
            login,
        } => account::run_check(login.as_deref()),
        AccountAction::Remove {
            tool: account::Tool::Github,
            login,
        } => account::run_remove(&login),
    }
}

fn run_identity(action: IdentityAction) -> Result<()> {
    match action {
        IdentityAction::Show { dir } => identity::run_show(&dir),
        IdentityAction::Infer { dir } => identity::run_infer(&dir),
        IdentityAction::Set {
            dir,
            account,
            name,
            email,
            sign,
        } => identity::run_set(
            &dir,
            account.as_deref(),
            name.as_deref(),
            email.as_deref(),
            sign.as_deref(),
        ),
        IdentityAction::Check { task, dir } => identity::run_check(task.as_deref(), &dir),
        IdentityAction::WorktreeConfig { dir, confirm } => {
            identity::run_worktree_config(&dir, confirm)
        }
    }
}

fn run_warm(action: WarmAction) -> Result<()> {
    match action {
        WarmAction::Keep { dir } => warm::run_keep(&dir),
        WarmAction::Seed {
            task,
            until_ms,
            worktree,
        } => warm::run_seed(&worktree, task.as_deref(), until_ms),
    }
}

/// How a job's log is read: its end and its progress.
#[derive(Debug, clap::Args)]
struct JobLogArgs {
    /// A line of the log's end that says it finished well, once its
    /// process is gone (an exit code kitchn captured wins).
    #[arg(long, value_name = "RE")]
    done_pattern: Option<String>,
    /// A line of the log's end that says it failed, once its process is
    /// gone; it wins over the done pattern on the same line.
    #[arg(long, value_name = "RE")]
    fail_pattern: Option<String>,
    /// A line saying how far it is: one capture group, the count done
    /// (with --total), or two, done and total.
    #[arg(long, value_name = "RE")]
    progress_pattern: Option<String>,
    /// The count the progress pattern goes to.
    #[arg(long, value_name = "N")]
    total: Option<u64>,
}

impl JobLogArgs {
    /// The patterns, checked.
    fn watch(&self) -> Result<job_log::Watch> {
        job_log::Watch::new(
            self.done_pattern.as_deref(),
            self.fail_pattern.as_deref(),
            self.progress_pattern.as_deref(),
            self.total,
        )
    }
}

fn run_job(action: JobAction) -> Result<()> {
    match action {
        JobAction::Start {
            task,
            name,
            log,
            watch,
            command,
        } => jobs::run_start(
            task.as_deref(),
            name.as_deref(),
            &log,
            &command,
            watch.watch()?,
        ),
        JobAction::Add {
            pid,
            log,
            task,
            name,
            watch,
        } => jobs::run_add(task.as_deref(), name.as_deref(), pid, &log, watch.watch()?),
        JobAction::List { json } => jobs::run_list(json),
        JobAction::Output { task, since } => job_output::run(task.as_deref(), since),
        JobAction::Stop { id, confirm } => jobs::run_stop(id, confirm),
        JobAction::Forget { id } => jobs::run_forget(id),
        JobAction::Sweep { confirm, ended } => jobs::run_sweep(confirm, ended.as_deref()),
    }
}

#[derive(Debug, Subcommand)]
enum StatsWhat {
    /// Per role and model: runs, inspection rounds until the work passed,
    /// findings against it by severity, and the tokens agents reported.
    Models {
        /// The rows as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Where each task's time went: build, test, think, wait, other and
    /// idle, from its hooks, its questions and its inspections.
    Time {
        /// Only this task, with the programs that ran longest.
        task: Option<String>,
        /// The rows as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PrAction {
    /// Open a pull request for a cook's branch as the project's account,
    /// pushing the branch first where that is needed, once the owner approved
    /// exactly that. The owner and the sous-chef only.
    Open(outward::pr::OpenArgs),
    /// Print a pull request's text, review threads, reviews and newest
    /// comments, read through the project's account. For any agent.
    View {
        /// Its number.
        number: u64,
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
        /// The resolved review threads too.
        #[arg(long)]
        all: bool,
    },
}

#[derive(Debug, Subcommand)]
enum IssueAction {
    /// Create one issue (Azure DevOps: a work item) and print
    /// "<number>\t<url>". From the sous-chef's or an issue drafter's tab, only
    /// once the owner approved this very issue, asked with --ask.
    New {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
        /// The title.
        #[arg(long)]
        title: String,
        /// The body, from a file, or "-" for standard input.
        #[arg(long)]
        body_file: Option<std::path::PathBuf>,
        /// A label (repeat it).
        #[arg(long = "label")]
        labels: Vec<String>,
        /// The repository it was approved for (`owner/name`,
        /// `host/group/name`, `dev.azure.com/org/project/repo`): refused when
        /// origin no longer resolves to it.
        #[arg(long)]
        repo: Option<String>,
        /// Ask the owner, on the board's Questions tab, to approve it instead
        /// of creating it (the sous-chef or an issue drafter, from its tab).
        #[arg(long)]
        ask: bool,
    },
    /// Print an issue's text and newest comments, read through the project's
    /// account. For any agent.
    View {
        /// Its number.
        number: u64,
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
    },
    /// Open a Claude tab that drafts the issue with you, asks for your
    /// approval on the board, and creates it once you approve it.
    Draft {
        /// A folder inside the repository.
        #[arg(short = 'C', default_value = ".")]
        dir: std::path::PathBuf,
        /// The working title.
        #[arg(required = true)]
        title: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum PlanAction {
    /// A plan's issues: list them (default), extract them from plan.md, or
    /// create them with a tracking issue.
    Issues {
        /// The plan's task id.
        id: String,
        /// Print each issue's key and title.
        #[arg(long, group = "mode")]
        list: bool,
        /// Write issues.json from plan.md with a read-only Claude run, in a
        /// pane of the plan's tab.
        #[arg(long, group = "mode")]
        extract: bool,
        /// Ask the owner, on the board's Questions tab, to approve creating
        /// them: the plan's gardener from its tab, or the owner for a plan
        /// whose gardener runs.
        #[arg(long, group = "mode")]
        ask: bool,
        /// Create the issues in dependency order, then a tracking issue:
        /// the plan's gardener only, once the owner answered "do all of it"
        /// to its --ask. Creates exactly the issues that question listed.
        #[arg(long, group = "mode")]
        create: bool,
        /// With --ask: only these keys, comma separated (--create makes what
        /// the approved question listed).
        #[arg(long, conflicts_with_all = ["list", "extract", "create"])]
        only: Option<String>,
        /// With --extract: run in this terminal (the pane runs this).
        #[arg(long, requires = "extract", hide = true)]
        here: bool,
    },
    /// The plans waiting for their issues, as JSON: gardener running, no
    /// outcome yet.
    Waiting,
}

#[derive(Debug, Subcommand)]
enum ContextAction {
    /// The accepted context, and the draft as a diff against it.
    Show,
    /// Put the draft into every brief from now on.
    Accept {
        /// The draft as `kitchn context show` names it: `<task>@<hash>`.
        draft: String,
    },
    /// Drop the draft; the accepted context stays.
    Reject {
        /// The draft as `kitchn context show` names it: `<task>@<hash>`.
        draft: String,
        /// Why, kept with the decision.
        #[arg(long)]
        why: String,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Open them in $VISUAL, $EDITOR, VS Code or the system's editor.
    Edit,
    /// Print one setting's value: a project's own, else the global one.
    Get {
        /// The setting: minFreeGb, stations.cook.model, <project>.reviewGuide.
        key: String,
    },
    /// Set one setting, checked as setup checks it (the owner; a sous-chef
    /// sets its own project's).
    Set {
        /// The setting: minFreeGb, stations.cook.model, <project>.reviewGuide.
        key: String,
        /// Its value: text, a number, true or false, or JSON for a list,
        /// such as `["a","b"]`; null unsets an optional one.
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
}

#[derive(Debug, Subcommand)]
enum MemoryAction {
    /// Every file's entries and the pending proposals.
    List {
        /// Only this role's file: all, cook, inspector, expediter, commis,
        /// gardener or sous.
        #[arg(long)]
        role: Option<kitchn_core::MemoryFile>,
        /// Only the pending proposals.
        #[arg(long)]
        proposals: bool,
        /// Say which folder the files are in.
        #[arg(long)]
        path: bool,
    },
    /// Keep a proposed fact (the sous-chef or the owner).
    Accept {
        /// The proposal's id.
        id: String,
        /// Keep this wording instead.
        #[arg(long)]
        edit: Option<String>,
    },
    /// Drop a proposed fact (the sous-chef or the owner).
    Reject {
        /// The proposal's id.
        id: String,
        /// Why, noted in the proposer's feed.
        #[arg(long)]
        why: Option<String>,
    },
    /// Remove a kept fact that no longer holds, and show it (the sous-chef
    /// or the owner). Text that several facts have is refused, with
    /// their ids.
    Forget {
        /// Its id, as the list shows it, or some of its text.
        #[arg(value_name = "ID|TEXT")]
        fact: String,
        /// Only in this role's file: all, cook, inspector, expediter,
        /// commis, gardener or sous.
        #[arg(long)]
        role: Option<kitchn_core::MemoryFile>,
    },
}

#[derive(Debug, Subcommand)]
enum SousAction {
    /// Start or reopen it, with its board.
    Ensure {
        /// Every project's that is on and closed (keep-alive); touches no
        /// pane when all are open.
        #[arg(long, conflicts_with = "cause")]
        all: bool,
        /// With --all: only the sous-chef this closed pane belonged to.
        #[arg(long, requires = "all")]
        closed: Option<String>,
        /// Keep-alive's own reopen, for this cause (kitchn runs it).
        #[arg(long, value_enum, hide = true)]
        cause: Option<keepalive::Cause>,
    },
    /// Send it a message (a closed one is reopened with it); says whether
    /// it was delivered or queued, and its id.
    Tell {
        /// The message.
        text: String,
        /// Print {id, project, state} as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Type one of kitchn's own lines into it, as written (the Rex
    /// watcher's events). Run by kitchn, not by hand.
    #[command(hide = true)]
    Notice {
        /// The part of kitchn it comes from.
        #[arg(long = "from")]
        source: outbox::Source,
        /// The line.
        text: String,
    },
    /// Answer a message you received, back to its sender.
    Reply {
        /// The message's id.
        id: String,
        /// The answer.
        text: String,
        /// Print {id, to, state, replyTo} as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The messages it sent and received: queued, delivered or read, and
    /// their replies.
    Messages {
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Ask the owner (a board question) to restart it with a fresh
    /// conversation; kitchn writes its handoff (journal tail, open tasks,
    /// pending questions, to-dos, decisions) and, on a yes, starts it with
    /// that.
    Refresh {
        /// Apply the owner's yes to this question (kitchn runs it).
        #[arg(long, hide = true)]
        apply: Option<u32>,
    },
    /// Say how full each sous-chef's context is and whether kitchn would
    /// compact its conversation now, or what that waits for.
    Compact {
        /// Compact those that are due (the watcher does this).
        #[arg(long)]
        confirm: bool,
    },
    /// Turn it on again.
    On,
    /// Turn it off and close its tab.
    Off,
    /// Every project's sous-chef, as JSON.
    List,
}

/// `kitchn souschef`.
fn souschef(action: Option<SousAction>, dir: &std::path::Path, force: bool) -> Result<()> {
    let action = action.unwrap_or(SousAction::Ensure {
        all: false,
        closed: None,
        cause: None,
    });
    if let SousAction::Ensure { .. } = action {
        // `kitchn update` runs it with its own output, which may be closed.
        pipe::outlive_reader();
    }
    match action {
        SousAction::Ensure {
            all: true, closed, ..
        } => keepalive::ensure_all(closed.as_deref()),
        SousAction::Ensure {
            cause: Some(cause), ..
        } => sous::ensure_by(dir, None, force, keepalive::Trigger::Auto(cause)).map(drop),
        SousAction::Ensure { .. } => sous::ensure(dir, None, force).map(drop),
        SousAction::Tell { text, json } => message::run_tell(dir, &text, json),
        SousAction::Notice { source, text } => sous::run_notice(dir, source, &text),
        SousAction::Reply { id, text, json } => message::run_reply(&id, &text, json),
        SousAction::Messages { json } => message::run_messages(dir, json),
        SousAction::Refresh { apply: None } => refresh::run_ask(dir),
        SousAction::Refresh { apply: Some(n) } => refresh::run_apply(dir, n),
        SousAction::Compact { confirm } => compact::run(confirm),
        SousAction::On => sous::switch(dir, true),
        SousAction::Off => sous::switch(dir, false),
        SousAction::List => sous::list(),
    }
}

/// The admission check of a command that starts an agent: its kind,
/// `--now`, and an inspection's subject.
fn admission(cmd: &Command) -> Option<(queue::Kind, bool, Option<&str>)> {
    match cmd {
        Command::Cook(CookFlags { now, .. }) => Some((queue::Kind::Cook, *now, None)),
        Command::Inspect(InspectFlags { now, subject, .. }) => {
            Some((queue::Kind::Inspect, *now, Some(subject.as_str())))
        }
        // One review started now; several, or one with a deadline, go to
        // the review desk's queue, and --post starts no agent.
        Command::Expedite(ExpediteFlags {
            numbers,
            by: None,
            post: false,
            now,
            ..
        }) if numbers.len() == 1 => Some((queue::Kind::Expedite, *now, None)),
        Command::Fix { now, .. } => Some((queue::Kind::Fix, *now, None)),
        Command::Recover { now, .. } => Some((queue::Kind::Recover, *now, None)),
        Command::Adopt {
            start: true, now, ..
        } => Some((queue::Kind::Adopt, *now, None)),
        _ => None,
    }
}

/// `kitchn load` and `kitchn priority`.
fn run_load(cmd: Command) -> Result<()> {
    match cmd {
        Command::Load { confirm, json } => load::run_load(confirm, json),
        Command::Priority { task, level } => load::run_priority(&task, level),
        Command::Pause { task, why } => pause::run_pause(&task, &why.join(" ")),
        Command::Resume { task } => pause::run_resume(&task),
        _ => anyhow::bail!("not a load command"),
    }
}

/// `kitchn expedite`'s arguments.
#[derive(Debug, Args)]
struct ExpediteFlags {
    /// A folder inside the repository.
    #[arg(short = 'C', default_value = ".")]
    dir: std::path::PathBuf,
    /// claude or codex (default: the expediter station's, else codex).
    #[arg(long)]
    agent: Option<kitchn_core::Agent>,
    /// The agent's model (default: the expediter station's).
    #[arg(long)]
    model: Option<String>,
    /// Review again at a head already reviewed.
    #[arg(long)]
    again: bool,
    /// The repository the request was picked from (`owner/name`, as the
    /// code host names it): refused when origin resolves to another.
    #[arg(long)]
    repo: Option<String>,
    /// Ask the owner, on the board, to post the settled review as their
    /// own (post, edit or don't post).
    #[arg(long, conflicts_with_all = ["again", "by", "agent", "model"])]
    post: bool,
    /// When the owner needs the reviews, with its zone:
    /// "2026-12-23 16:30 CET". Shown on the board and in each brief.
    #[arg(long)]
    by: Option<String>,
    /// Read again from this commit, the head an earlier review was at,
    /// also when that review was not made here: what changed since comes
    /// first. One pull request at a time.
    #[arg(long, value_name = "SHA", conflicts_with_all = ["by", "post"])]
    since: Option<change_head::CommitPrefix>,
    /// What this read is asked: an earlier ask to check, or an order for
    /// the reviewer (from the owner or the sous-chef only).
    #[arg(long, value_name = "TEXT", conflicts_with_all = ["by", "post"])]
    note: Option<String>,
    /// The pull or merge requests' numbers.
    numbers: Vec<u64>,
    /// Start now even when the house is full (the owner and sous-chef
    /// only; without it, a full house queues it).
    #[arg(long)]
    now: bool,
}

/// `kitchn cook`'s arguments.
#[derive(Debug, Args)]
struct CookFlags {
    /// A folder inside the repository, or a workspace folder.
    #[arg(short = 'C', default_value = ".")]
    dir: std::path::PathBuf,
    /// In a workspace: the repository to work in (else "<repo>: <task>").
    #[arg(long)]
    repo: Option<String>,
    /// claude or codex (default: the cook station in kitchn's settings).
    #[arg(long)]
    agent: Option<kitchn_core::Agent>,
    /// The agent's model (default: the cook station's).
    #[arg(long)]
    model: Option<String>,
    /// Start the branch from this instead of the default branch or a stack.
    #[arg(long)]
    base: Option<String>,
    /// The task, written out instead of on the command line.
    #[arg(long, conflicts_with = "what")]
    from: Option<std::path::PathBuf>,
    /// An issue number, or the task in words: "rename the export settings page".
    #[arg(required_unless_present = "from")]
    what: Option<String>,
    /// Start now even when the house is full (the owner and sous-chef
    /// only; without it, a full house queues it).
    #[arg(long)]
    now: bool,
}

/// `kitchn plan`'s arguments.
#[derive(Debug, Args)]
struct PlanFlags {
    #[command(subcommand)]
    action: Option<PlanAction>,
    /// A folder inside the repository.
    #[arg(short = 'C', default_value = ".")]
    dir: std::path::PathBuf,
    /// The gardener's agent: claude or codex (default: the gardener station's).
    #[arg(long)]
    agent: Option<kitchn_core::Agent>,
    /// The gardener's model (default: the gardener station's).
    #[arg(long)]
    model: Option<String>,
    /// Who researches first: claude,codex, one of them, or none.
    #[arg(long, default_value = "claude,codex")]
    research: plan::ResearchSet,
    /// Read this commit instead of the default branch.
    #[arg(long)]
    base: Option<String>,
    /// The goal, with its context.
    #[arg(required = true)]
    goal: Vec<String>,
}

/// `kitchn resume-report`'s arguments.
#[derive(Debug, Args)]
struct ResumeReportFlags {
    /// The agent's pid.
    #[arg(long)]
    pid: u32,
    /// Its working directory.
    #[arg(long)]
    cwd: std::path::PathBuf,
    /// Its plan (JSON).
    #[arg(long)]
    plan: String,
    /// Milliseconds to wait before reporting.
    #[arg(long, default_value_t = 0)]
    wait_ms: u64,
    /// Start in the background and return.
    #[arg(long)]
    detach: bool,
}

/// `kitchn research`'s arguments.
#[derive(Debug, Args)]
struct ResearchFlags {
    /// A folder inside the repository.
    #[arg(short = 'C', default_value = ".")]
    dir: std::path::PathBuf,
    /// claude or codex (default: the commis station in kitchn's settings).
    #[arg(long)]
    agent: Option<kitchn_core::Agent>,
    /// The agent's model (default: the commis station's).
    #[arg(long)]
    model: Option<String>,
    /// Read this commit instead of the default branch.
    #[arg(long)]
    base: Option<String>,
    /// The question.
    #[arg(required = true)]
    question: Vec<String>,
}

/// `kitchn notify`'s arguments.
#[derive(Debug, Args)]
struct NotifyFlags {
    /// The task that reached --state.
    #[arg(long, conflicts_with_all = ["title", "body"])]
    task: Option<String>,
    /// What the task reached, as `kitchn status` says it.
    #[arg(long, requires = "task")]
    state: Option<String>,
    /// The title, without a task.
    #[arg(long, requires = "body")]
    title: Option<String>,
    /// The line under it.
    #[arg(long, requires = "title")]
    body: Option<String>,
    /// The pane to post it from; by default the task's.
    #[arg(long)]
    block: Option<String>,
}

/// `kitchn wait-proc`'s arguments.
#[derive(Debug, Args)]
struct WaitProcFlags {
    /// The process, from kitchn procs or kitchn job list.
    pid: u32,
    /// Give up after this many minutes.
    #[arg(long, default_value_t = 60)]
    timeout: u64,
    /// The log whose last lines are printed (default: a job's own).
    #[arg(long)]
    log: Option<std::path::PathBuf>,
    /// How many of its last lines (at most 200).
    #[arg(long, default_value_t = 20)]
    lines: usize,
    /// The task (default: this tab's, `KR_TASK`).
    #[arg(long)]
    task: Option<String>,
}

/// `kitchn inspect`'s arguments.
#[derive(Debug, Args)]
struct InspectFlags {
    /// claude or codex (default: the one that did not write it).
    #[arg(long)]
    agent: Option<kitchn_core::Agent>,
    /// The agent's model.
    #[arg(long)]
    model: Option<String>,
    /// The task to inspect.
    subject: String,
    /// A job still running the cook's checks (kitchn job list): the
    /// inspection starts now, and its findings reach the cook with the
    /// checks' result once both have finished.
    #[arg(long)]
    checks: Option<jobs::JobId>,
    /// Start now even when the house is full (the owner and sous-chef
    /// only; without it, a full house queues it).
    #[arg(long)]
    now: bool,
}

impl InspectFlags {
    /// What they ask for.
    fn args(&self) -> inspect::InspectArgs<'_> {
        inspect::InspectArgs {
            subject: &self.subject,
            agent: self.agent,
            model: self.model.clone(),
            retry_of: None,
            checks: self.checks,
        }
    }
}

/// `kitchn headless`'s arguments.
#[derive(Debug, Args)]
struct HeadlessFlags {
    /// Its run in the house's run ledger.
    #[arg(long)]
    run: Option<kitchn_core::RunId>,
    /// How many subagents the agent may run at once.
    #[arg(long, default_value_t = kitchn_core::DEFAULT_SUBAGENT_CAP,
          value_parser = clap::value_parser!(u8).range(1..=i64::from(kitchn_core::MAX_SUBAGENT_CAP)))]
    subagent_cap: u8,
    /// What a Claude run may spend, in US dollars.
    #[arg(long, value_parser = |s: &str| kitchn_core::UsdBudget::try_from(s.to_owned()))]
    max_budget_usd: Option<kitchn_core::UsdBudget>,
    /// claude or codex.
    agent: kitchn_core::Agent,
    /// The checkout it reads.
    worktree: std::path::PathBuf,
    /// Where its final message goes.
    out: std::path::PathBuf,
    /// The brief.
    prompt: String,
    /// Where the exit code goes.
    exit_file: std::path::PathBuf,
    /// The agent's program.
    bin: String,
    /// The pane's label.
    label: String,
    /// Extra agent arguments, such as `--model x`.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    extra: Vec<String>,
}

/// `kitchn dishwash`'s arguments.
#[derive(Debug, Args)]
struct DishwashFlags {
    /// Do it; without this, only show what would be kept or released.
    /// With `--empty` or `--trim`, `--confirm=<token>` gives the token
    /// their preview printed, and acts only if nothing changed since.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "")]
    confirm: Option<String>,
    /// Move this task's latest trashed worktree back and open the task
    /// again (protected), so `kitchn reopen` works.
    #[arg(long, value_name = "TASK", conflicts_with_all = ["ids", "confirm", "empty", "trim"])]
    restore: Option<String>,
    /// Empty the trash with `git worktree remove` (no `--force`): the
    /// entries (the ids are entry names, default: all) whose task is
    /// released and unprotected and whose pin names their commit, even
    /// when the commits are only in that pin ("pin only"), and whose
    /// ignored files are only build output (`target/`, `node_modules/`)
    /// or kitchn's archived report and plan: any other ignored file (a
    /// `.env`, a local database) keeps the entry. Git refuses changes,
    /// untracked files and locks. Pins and branches stay. A preview
    /// without `--confirm=<token>`.
    #[arg(long, conflicts_with = "trim")]
    empty: bool,
    /// Run `cargo clean` next to each tracked `Cargo.toml` with a
    /// `target/`, and remove `node_modules/` next to a tracked lockfile,
    /// in trash entries and released, unprotected tasks' leftover
    /// worktrees, keeping the checkouts (the ids are entry names or task
    /// ids, default: all). A preview without `--confirm=<token>`.
    #[arg(long)]
    trim: bool,
    /// The tasks, each with its finished inspections (default: every open
    /// one).
    ids: Vec<String>,
}

/// `kitchn setup`'s arguments.
#[derive(Debug, Args)]
struct SetupFlags {
    /// A project (its checkout's folder name, as on the board): set its
    /// GitHub account, branch prefix and agent.
    project: Option<String>,
    /// Keep current settings and answer yes (for scripts).
    #[arg(long)]
    yes: bool,
    /// Only report: the tools, and the installed skill next to this
    /// kitchn's, its links and the palette. Changes nothing.
    #[arg(long, conflicts_with_all = ["project", "yes"])]
    check: bool,
    /// Show the trust rules that let Rex bring kitchn's agents back after
    /// it restarts, and add them to Rex's init.lua if you say yes.
    #[arg(long, conflicts_with_all = ["project", "yes", "check"])]
    rex_resume: bool,
}

/// `kitchn ci`'s arguments.
#[derive(Debug, Args)]
struct CiFlags {
    /// The pull request (default: the default branch).
    pr: Option<u64>,
    /// Wait until its checks end.
    #[arg(long, requires = "pr")]
    wait: bool,
    /// Give up waiting after this many minutes.
    #[arg(long, default_value_t = 60)]
    timeout: u64,
    /// A folder of the repository.
    #[arg(short = 'C', long = "dir", default_value = ".")]
    dir: std::path::PathBuf,
}

/// `kitchn answer`'s arguments.
#[derive(Debug, Args)]
struct AnswerFlags {
    /// Who answers: sous-chef (default) or owner (owner also tells the
    /// sous-chef); owner with --relayed.
    #[arg(long, value_enum)]
    by: Option<ask::Answerer>,
    /// The question to answer (default: the task's one open question;
    /// refused, with the open ones listed, when several are open).
    #[arg(long = "q")]
    question: Option<u32>,
    /// The owner said it in the sous-chef's tab and the sous-chef records
    /// it: kept as the owner's answer, and not sent back to the sous-chef.
    #[arg(long)]
    relayed: bool,
    /// The task that asked.
    id: String,
    /// The answer.
    text: String,
}

/// `kitchn watch`'s flags.
#[derive(Debug, Args)]
struct WatchArgs {
    /// Start it in the background instead of this terminal. kitchn never
    /// opens a tab or pane for it.
    #[arg(long)]
    background: bool,
    /// Older flag, kept so older palettes still work: it runs the watcher
    /// in this terminal, as without it, and opens no tab.
    #[arg(long, hide = true)]
    tab: bool,
    #[command(flatten)]
    own: WatchOwnArgs,
}

/// The flags kitchn itself passes to `kitchn watch`.
#[derive(Debug, Args)]
struct WatchOwnArgs {
    /// The detached watcher's own run: relays its output, redacted, into
    /// watch.log (kitchn starts it so; not for people).
    #[arg(long, hide = true)]
    relay: bool,
    /// With --background, wait for the Rex server that is starting to
    /// answer first (kitchn.lua starts it so; not for people).
    #[arg(long, hide = true, requires = "background")]
    server_started: bool,
}

impl WatchArgs {
    /// How it runs.
    const fn mode(&self) -> watch::Mode {
        match (self.background, self.own.server_started, self.own.relay) {
            (true, true, _) => watch::Mode::WithServer,
            (true, false, _) => watch::Mode::Background,
            (false, _, true) => watch::Mode::Relay,
            (false, _, false) => watch::Mode::Here,
        }
    }
}

/// `kitchn notify`.
fn run_notify(cmd: Command) -> Result<()> {
    let Command::Notify(NotifyFlags {
        task,
        state,
        title,
        body,
        block,
    }) = cmd
    else {
        anyhow::bail!("not a notify command");
    };
    notify::run_notify(
        task.as_deref(),
        state.as_deref(),
        title.as_deref().zip(body.as_deref()),
        block.as_deref(),
    )
}

/// What kitchn runs of itself: its launcher in an agent's tab
/// (`tab-exec`), the resume reporter it starts (`resume-report`), and the
/// notifications its Rex scripts post (`notify`).
fn run_launcher(cmd: Command) -> Result<()> {
    if let Command::TabExec { path, resume, argv } = cmd {
        return resume::tab_exec(path.as_deref(), resume.as_deref(), &argv);
    }
    if matches!(cmd, Command::Notify(_)) {
        return run_notify(cmd);
    }
    let Command::ResumeReport(ResumeReportFlags {
        pid,
        cwd,
        plan,
        wait_ms,
        detach,
    }) = cmd
    else {
        anyhow::bail!("not a launcher command");
    };
    resume::run_report(&resume::ReportArgs {
        pid,
        cwd,
        plan,
        wait_ms,
        detach,
    })
}

fn run(mut cli: Cli) -> Result<()> {
    if let Command::Expedite(ExpediteFlags {
        numbers,
        since,
        note,
        ..
    }) = &cli.command
    {
        expedite::check_ask(numbers, since.as_ref(), note.as_deref())?;
    }
    let Some((kind, now, subject)) = admission(&cli.command) else {
        return dispatch(cli);
    };
    // Before it waits for room: the inspection that runs answers it.
    if let Command::Inspect(flags) = &cli.command
        && !queue::admitted()
        && inspect::join_running(&flags.args())?
    {
        return Ok(());
    }
    let from = match &cli.command {
        Command::Cook(flags) => flags.from.as_deref(),
        _ => None,
    };
    let idle_cook = |home: &kitchn_core::Home| match &cli.command {
        Command::Fix { args, .. } => fix::idle_cook(home, args),
        _ => Ok(false),
    };
    match queue::admit(kind, now, subject, from, &idle_cook)? {
        queue::Admit::Queued => Ok(()),
        queue::Admit::Hand => match &cli.command {
            Command::Fix { args, .. } => fix::run_fix(args, kitchn_core::FixTaker::IdleCook),
            _ => anyhow::bail!("only kitchn fix gives its work to an idle agent"),
        },
        queue::Admit::Go(task_text) => {
            if let (Command::Cook(flags), Some(text)) = (&mut cli.command, task_text) {
                flags.what = Some(text);
            }
            let done = dispatch(cli);
            queue::finish(done.is_ok());
            done
        }
    }
}

fn dispatch(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Cancel { id } => queue::run_cancel(&id),
        cmd @ (Command::Load { .. }
        | Command::Priority { .. }
        | Command::Pause { .. }
        | Command::Resume { .. }) => run_load(cmd),
        cmd @ Command::Status { .. } => run_status(cmd),
        Command::Board { demo: true, .. } => board::run_demo(),
        Command::Board { project, .. } => board::run(project),
        // The agents' hook and status line: main runs them, outside the error path.
        Command::Hook { .. } | Command::Statusline => Ok(()),
        Command::Redact => util::run_redact(),
        cmd @ (Command::TabExec { .. } | Command::ResumeReport(_) | Command::Notify(_)) => {
            run_launcher(cmd)
        }
        cmd @ (Command::Usage { .. } | Command::Stats { .. }) => run_numbers(&cmd),
        Command::Peek { id, lines } => peek::run_peek(&id, lines),
        Command::Brief { target, path } => briefs::run_brief(&target, path),
        Command::Done { task, why } => done::run_done(&task, &why.join(" ")),
        Command::Park { task, why } => incident::park(&task, &why.join(" ")),
        Command::Unpark { task } => incident::unpark(&task),
        Command::Recover { auto, task, .. } => incident::recover(&task, auto),
        Command::Heartbeat { confirm } => heartbeat::run_heartbeat(confirm),
        Command::Ping { task, text, next } => {
            activity::run_ping(task.as_deref(), &text, next.as_deref())
        }
        Command::Watchdog { confirm } => procs::run_watchdog(confirm),
        Command::Procs { id, json } => procs::run_procs(id.as_deref(), json),
        Command::Stop { task, pid } => procs::run_stop(&task, pid),
        Command::Tell { task, text, quick } => fix::run_tell(&task, &text, quick),
        cmd @ Command::Setup(_) => run_setup(cmd),
        Command::Config { action } => match action {
            None => setup::run_config(false),
            Some(ConfigAction::Edit) => setup::run_config(true),
            Some(ConfigAction::Get { key }) => config_key::run_get(&key),
            Some(ConfigAction::Set { key, value }) => config_key::run_set(&key, &value),
        },
        Command::Fix { args, .. } => fix::run_fix(&args, kitchn_core::FixTaker::Fresh),
        Command::Push { task, ask } => outward::push::run(&task, ask),
        Command::Comment(args) => outward::post::comment(args),
        Command::Pr { action } => run_pr(action),
        Command::Review { task, action } => review::command::run(task.as_deref(), action),
        Command::Rebase { task, stack } => {
            let stacking = if stack {
                stack::Stacking::Asked
            } else {
                stack::Stacking::Advised
            };
            rebase::run_rebase(task.as_deref(), stacking)
        }
        Command::Advisory { id, dir } => advisory::run(&id, &dir),
        Command::Next { dir, json } => next::run_next(&dir, json),
        Command::Changes { since } => changes::run(since.as_deref()),
        Command::Update { check } => update::run(check),
        Command::Watch(w) => watch::run(w.mode()),
        Command::WatchLog { level, text } => watch::run_log(level, &text),
        Command::WatchUnread { block } => watch::run_unread(&block),
        Command::Sous { action, dir, force } => souschef(action, &dir, force),
        Command::Ask { task, text, offer } => ask::run_ask(task.as_deref(), &text, &offer),
        Command::Attach { id, pr } => ci::attach(&id, pr),
        cmd @ Command::Adopt { .. } => run_adopt(cmd),
        cmd @ (Command::Remember { .. } | Command::Memory { .. }) => run_memory(cmd),
        Command::Todo { action, dir } => run_todo(action, &dir),
        cmd @ Command::Context { .. } => run_context(cmd),
        Command::Answer(AnswerFlags {
            by,
            question,
            relayed,
            id,
            text,
        }) => ask::run_answer(&id, question, &text, ask::AnswerBy::from_cli(by, relayed)?),
        Command::Protect { off, ids } => ops::protect(off, &ids),
        Command::Hold { off, task } => ops::hold(off, &task),
        Command::Tidy { confirm } => tidy::run(confirm),
        Command::Reopen { id, say } => tidy::reopen(&id, say.as_deref()),
        Command::Land(args) => land::run(&args),
        Command::Fold { task, onto } => land::run_fold(&task, onto.as_deref()),
        cmd @ Command::Inspect(_) => run_inspect(cmd),
        Command::New { dir } => new::run_new(&dir),
        cmd @ Command::Cook(_) => run_cook(cmd),
        Command::Issue { action } => run_issue(action),
        cmd @ Command::Expedite(_) => run_expedite(cmd),
        Command::Verdict { dir, number } => verdict::run(&dir, number),
        cmd @ Command::Research(_) => run_research(cmd),
        cmd @ Command::Plan(_) => run_plan(cmd),
        cmd @ (Command::Wait { .. } | Command::WaitProc(_) | Command::Ci(_)) => run_waits(cmd),
        Command::Deliver { id, pending } => match id {
            Some(id) if !pending => ops::deliver(&id),
            Some(_) | None => ops::deliver_pending(),
        },
        Command::Disk { tend } => disk::run(tend),
        Command::Ready { task } => ready::run(&task),
        Command::Flush { task } => flush::run(&task),
        Command::Clean { confirm } => ops::clean(confirm),
        cmd @ (Command::Job { .. } | Command::Identity { .. } | Command::Account { .. }) => {
            run_jobs_or_identity(cmd)
        }
        Command::Warm { action } => run_warm(action),
        cmd @ Command::Dishwash(_) => run_dishwash(cmd),
        cmd @ Command::Headless(_) => run_headless(cmd),
    }
}

/// `kitchn setup [<project>] [--yes | --check]`.
fn run_setup(cmd: Command) -> Result<()> {
    let Command::Setup(SetupFlags {
        project,
        yes,
        check,
        rex_resume,
    }) = cmd
    else {
        anyhow::bail!("not a setup command");
    };
    if check {
        return setup::run_check();
    }
    if rex_resume {
        return setup::run_rex_resume();
    }
    setup::run_setup(yes, project.as_deref())
}

/// `kitchn dishwash`: release, `--restore`, `--empty` or `--trim`.
fn run_dishwash(cmd: Command) -> Result<()> {
    let Command::Dishwash(DishwashFlags {
        confirm,
        restore,
        empty,
        trim,
        ids,
    }) = cmd
    else {
        anyhow::bail!("not a dishwash command");
    };
    match (restore, empty, trim) {
        (Some(task), _, _) => dishwash::restore(&task),
        (None, true, _) => dishwash::empty(confirm.as_deref(), &ids),
        (None, false, true) => dishwash::trim(confirm.as_deref(), &ids),
        (None, false, false) => match confirm.as_deref() {
            None => dishwash::run(false, &ids),
            Some("") => dishwash::run(true, &ids),
            Some(token) => {
                anyhow::bail!("--confirm takes a token only with --empty or --trim, not {token:?}")
            }
        },
    }
}

/// `kitchn context`.
/// `kitchn inspect`.
fn run_inspect(cmd: Command) -> Result<()> {
    let Command::Inspect(flags) = cmd else {
        anyhow::bail!("not an inspect command");
    };
    inspect::run(&flags.args())
}

/// `kitchn wait`, `kitchn wait-proc` and `kitchn ci`.
fn run_waits(cmd: Command) -> Result<()> {
    let waits = match &cmd {
        Command::Ci(flags) => flags.wait,
        _ => true,
    };
    // Held until the wait ends: the watchdog leaves it alone.
    let _own = waits.then(own_waits::register_self).flatten();
    match cmd {
        Command::Wait { limit, ids } => ops::wait(limit, &ids),
        Command::Ci(CiFlags {
            pr,
            wait,
            timeout,
            dir,
        }) => ci_command::run(&ci_command::Args {
            dir: &dir,
            pr,
            wait,
            timeout_minutes: timeout,
        }),
        Command::WaitProc(WaitProcFlags {
            pid,
            timeout,
            log,
            lines,
            task,
        }) => wait_proc::run(&wait_proc::WaitArgs {
            pid,
            timeout_minutes: timeout,
            log: log.as_deref(),
            lines,
            task: task.as_deref(),
        }),
        // As the other runners' let-else: `run` passes only these.
        _ => anyhow::bail!("not a wait command"),
    }
}

/// `kitchn usage` and `kitchn stats`: what the agents used and did.
fn run_numbers(cmd: &Command) -> Result<()> {
    match cmd {
        Command::Usage { json } => usage::run(*json),
        Command::Stats {
            what: StatsWhat::Models { json },
        } => stats::run_models(*json),
        Command::Stats {
            what: StatsWhat::Time { task, json },
        } => time_use::run(task.as_deref(), *json),
        // As the other runners' let-else: `run` passes only these.
        _ => anyhow::bail!("not a usage or stats command"),
    }
}

fn run_status(cmd: Command) -> Result<()> {
    let Command::Status {
        json,
        record,
        paths,
        all,
        ids,
    } = cmd
    else {
        anyhow::bail!("not a status command");
    };
    status::run(json, record, status::List { paths, all }, &ids)
}

fn run_context(cmd: Command) -> Result<()> {
    let Command::Context {
        action,
        dir,
        agent,
        model,
    } = cmd
    else {
        anyhow::bail!("not a context command");
    };
    match action {
        None => context::run_start(&dir, agent, model),
        Some(_) if agent.is_some() || model.is_some() => {
            anyhow::bail!("--agent and --model are for starting a draft: kitchn context")
        }
        Some(ContextAction::Show) => context::run_show(&dir),
        Some(ContextAction::Accept { draft }) => context::run_accept(&dir, &draft),
        Some(ContextAction::Reject { draft, why }) => context::run_reject(&dir, &draft, &why),
    }
}

/// `kitchn remember` and `kitchn memory`.
fn run_memory(cmd: Command) -> Result<()> {
    match cmd {
        Command::Remember { text, role, dir } => memory::run_remember(&text, role, &dir),
        Command::Memory { action, dir } => match action {
            MemoryAction::List {
                role,
                proposals,
                path,
            } => memory::run_list(role, proposals, path, &dir),
            MemoryAction::Accept { id, edit } => memory::run_accept(&id, edit.as_deref(), &dir),
            MemoryAction::Reject { id, why } => memory::run_reject(&id, why.as_deref(), &dir),
            MemoryAction::Forget { fact, role } => memory::run_forget(&fact, role, &dir),
        },
        _ => anyhow::bail!("not a memory command"),
    }
}

/// `kitchn headless`.
fn run_headless(cmd: Command) -> Result<()> {
    let Command::Headless(HeadlessFlags {
        run,
        subagent_cap,
        max_budget_usd,
        agent,
        worktree,
        out,
        prompt,
        exit_file,
        bin,
        label,
        extra,
    }) = cmd
    else {
        anyhow::bail!("not a headless command");
    };
    headless::main(&headless::Run {
        agent,
        id: run,
        worktree,
        out,
        prompt,
        exit_file,
        bin,
        label,
        subagent_cap,
        budget: max_budget_usd,
        extra,
    })
}

fn run_pr(action: PrAction) -> Result<()> {
    match action {
        PrAction::Open(args) => outward::pr::open(args),
        PrAction::View { number, dir, all } => outward::read::pull(&dir, number, all),
    }
}

/// `kitchn issue new` and `kitchn issue draft`.
fn run_issue(action: IssueAction) -> Result<()> {
    match action {
        IssueAction::New {
            dir,
            title,
            body_file,
            labels,
            repo,
            ask,
        } => issue::run_new(&issue::NewArgs {
            dir: &dir,
            title: &title,
            body: issue::BodySource::from_cli(body_file),
            labels: &labels,
            repo: repo.as_deref(),
            ask,
        }),
        IssueAction::View { number, dir } => outward::read::issue(&dir, number),
        IssueAction::Draft { dir, title } => issue::run_draft(&dir, &title),
    }
}

/// `kitchn expedite`.
fn run_expedite(cmd: Command) -> Result<()> {
    let Command::Expedite(ExpediteFlags {
        dir,
        agent,
        model,
        again,
        repo,
        post,
        by,
        since,
        note,
        numbers,
        ..
    }) = cmd
    else {
        anyhow::bail!("not an expedite command");
    };
    expedite::run(&expedite::ExpediteArgs {
        dir: &dir,
        repo: repo.as_deref(),
        numbers,
        agent,
        model,
        again,
        post,
        by,
        since,
        note,
    })
}

/// `kitchn adopt`.
fn run_adopt(cmd: Command) -> Result<()> {
    let Command::Adopt {
        dir,
        start,
        stack,
        agent,
        model,
        list,
        json,
        pr,
        ..
    } = cmd
    else {
        anyhow::bail!("not an adopt command");
    };
    let Some(pr) = pr.filter(|_| !list) else {
        return adopt::list(&dir, json);
    };
    adopt::run(&adopt::AdoptArgs {
        dir: &dir,
        target: &pr,
        stack,
        start,
        agent,
        model,
    })
}

/// `kitchn research`.
fn run_research(cmd: Command) -> Result<()> {
    let Command::Research(ResearchFlags {
        dir,
        agent,
        model,
        base,
        question,
    }) = cmd
    else {
        anyhow::bail!("not a research command");
    };
    research::run(research::ResearchArgs {
        dir: &dir,
        agent,
        model,
        base,
        question: question.join(" "),
    })
}

/// `kitchn plan` and `kitchn plan issues`.
fn run_plan(cmd: Command) -> Result<()> {
    let Command::Plan(PlanFlags {
        action,
        dir,
        agent,
        model,
        research,
        base,
        goal,
    }) = cmd
    else {
        anyhow::bail!("not a plan command");
    };
    if let Some(PlanAction::Issues {
        id,
        list: _,
        extract,
        ask,
        create,
        only,
        here,
    }) = action
    {
        let mode = match (extract, ask, create) {
            (true, _, _) => plan_issues::Mode::Extract { here },
            (false, true, _) => plan_issues::Mode::Ask,
            (false, false, true) => plan_issues::Mode::Create,
            (false, false, false) => plan_issues::Mode::List,
        };
        if only.is_some() && !ask {
            anyhow::bail!("--only goes with --ask");
        }
        return plan_issues::run(&id, mode, only.as_deref());
    }
    if let Some(PlanAction::Waiting) = action {
        return plan_issues::run_waiting();
    }
    plan::run(plan::PlanArgs {
        dir: &dir,
        agent,
        model,
        research,
        base,
        goal: goal.join(" "),
    })
}

/// `kitchn cook`, in a repository or a workspace.
fn run_cook(cmd: Command) -> Result<()> {
    let Command::Cook(CookFlags {
        dir,
        repo,
        agent,
        model,
        base,
        what,
        ..
    }) = cmd
    else {
        anyhow::bail!("not a cook command");
    };
    let (dir, order) = cook::Order::in_dir(&dir, repo.as_deref(), &what.unwrap_or_default())?;
    cook::run_cook(&cook::CookArgs {
        dir: &dir,
        order,
        agent,
        model,
        base,
    })
}

fn main() -> ExitCode {
    pipe::quiet_when_closed(|| {
        let cli = Cli::parse();
        // An agent's hook and status line always succeed: an error would only
        // get in the agent's way.
        if let Command::Hook { phase } = &cli.command {
            hook::run_hook(*phase);
            return ExitCode::SUCCESS;
        }
        if matches!(cli.command, Command::Statusline) {
            usage::run_status_line();
            return ExitCode::SUCCESS;
        }
        secure_home(&cli.command);
        if let Ok(home) = kitchn_core::Home::from_env() {
            steps::init(&home);
            // What only passes text on, or becomes an agent, asks about no
            // pane and waits for none.
            if !matches!(cli.command, Command::Redact | Command::TabExec { .. }) {
                record_older_panes(&home);
            }
            github_budget::keep_in(home);
        }
        let verbose = cli.verbose;
        match run(cli) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                if let Some(util::Exit(code)) = e.downcast_ref::<util::Exit>() {
                    return ExitCode::from(*code);
                }
                // Its reader went away (`kitchn status --json | head -1`).
                if pipe::is_broken_pipe(&e) {
                    return ExitCode::from(pipe::CLOSED);
                }
                eprintln!("{}", human::error_line(&e, verbose));
                ExitCode::from(2)
            }
        }
    })
}

/// Makes kitchn's home private: the whole of it when the board or the watcher
/// starts, else only its top folder, which is one look and keeps the rest out
/// of other users' reach.
fn secure_home(command: &Command) {
    let Ok(home) = kitchn_core::Home::from_env() else {
        return;
    };
    let starts = matches!(
        command,
        Command::Board { demo: false, .. }
            | Command::Watch(WatchArgs {
                background: false,
                ..
            })
    );
    let done = if starts {
        kitchn_core::private::secure_home(home.root())
    } else {
        kitchn_core::private::secure_root(home.root())
    };
    if done.failed > 0 {
        eprintln!(
            "kitchn: could not make {} file(s) under {} private (0600, folders 0700)",
            done.failed,
            home.root().display()
        );
    }
}

/// The longest Rex's answers about older panes may hold up a command.
const OLDER_PANES_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

/// Records the panes this house had before kitchn kept their servers, and
/// logs what it did. Not done now, those panes read as unknown until it is,
/// so the command goes on.
fn record_older_panes(home: &kitchn_core::Home) {
    if !home.root().is_dir() {
        return;
    }
    let running = |older: &BTreeSet<String>, listed: &BTreeSet<String>| {
        let scan = proc_env::started_in(older, listed).filter(|scan| scan.complete)?;
        Some(scan.started.into_iter().map(|(block, _)| block).collect())
    };
    let rex = kitchn_core::RexCli::from_env();
    let (level, text) = match rex.record_older_panes(home, OLDER_PANES_BUDGET, running) {
        Ok(Some(done)) if done.open + done.closed > 0 => (
            watch::EventLevel::Info,
            format!(
                "recorded the Rex server of older panes: {} open, {} closed, {} not known",
                done.open, done.closed, done.unknown
            ),
        ),
        Ok(_) => return,
        Err(e) => (
            watch::EventLevel::Warn,
            format!("the Rex server of older panes is not recorded yet: {e}"),
        ),
    };
    // The log is where a later look finds it; without one, the calls about
    // those panes say why themselves.
    let _ = watch::append_event(home, level, &text);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The headless run `args` start, as `kitchn headless` reads them.
    fn headless_of(args: Vec<String>) -> Option<(u8, Option<String>, Vec<String>)> {
        match Cli::try_parse_from(std::iter::once("kitchn".to_owned()).chain(args))
            .map(|c| c.command)
        {
            Ok(Command::Headless(HeadlessFlags {
                subagent_cap,
                max_budget_usd,
                extra,
                ..
            })) => Some((
                subagent_cap,
                max_budget_usd.map(|b| b.as_str().to_owned()),
                extra,
            )),
            _ => None,
        }
    }

    fn headless_run(cap: u8, budget: Option<&str>) -> headless::Run {
        headless::Run {
            agent: kitchn_core::Agent::Claude,
            id: None,
            worktree: "/w".into(),
            out: "/t/research.md".into(),
            prompt: "brief".into(),
            exit_file: "/t/exit.code".into(),
            bin: "/bin/claude".into(),
            label: "research".into(),
            subagent_cap: cap,
            budget: budget.and_then(|b| kitchn_core::UsdBudget::try_from(b.to_owned()).ok()),
            extra: vec!["--model".into(), "sonnet".into()],
        }
    }

    /// A test's thread has 2 MB of stack, and a debug build keeps all that
    /// clap builds for one enum in one frame. This has a little less, to
    /// fail first: then give a command's options a struct of their own
    /// ([`Command`]).
    #[test]
    fn the_command_line_parses_with_stack_to_spare() {
        let parsed = std::thread::Builder::new()
            .stack_size(1792 * 1024)
            .spawn(|| Cli::try_parse_from(["kitchn", "status"]).is_ok())
            .and_then(|t| t.join().map_err(|_| std::io::Error::other("panicked")));
        assert!(parsed.is_ok_and(|ok| ok));
    }

    #[test]
    fn a_headless_runs_cap_and_budget_survive_its_command_line() {
        assert_eq!(
            headless_of(headless_run(5, Some("2.50")).to_args()),
            Some((
                5,
                Some("2.50".into()),
                vec!["--model".into(), "sonnet".into()]
            ))
        );
        // No budget set: no flag, and the agent gets none.
        let args = headless_run(3, None).to_args();
        assert!(!args.iter().any(|a| a == "--max-budget-usd"));
        assert_eq!(headless_of(args).map(|h| (h.0, h.1)), Some((3, None)));
    }

    #[test]
    fn a_headless_cap_or_budget_out_of_range_is_refused() {
        // `headless --subagent-cap 3 …` with the flag's value replaced, or
        // with a budget flag added.
        let with = |flag: &str, value: &str| {
            let mut args = headless_run(3, None).to_args();
            if flag == "--subagent-cap" {
                if let Some(v) = args.get_mut(2) {
                    *v = value.to_owned();
                }
            } else {
                args.insert(1, flag.to_owned());
                args.insert(2, value.to_owned());
            }
            headless_of(args)
        };
        assert!(with("--subagent-cap", "0").is_none());
        assert!(with("--subagent-cap", "17").is_none());
        assert!(with("--max-budget-usd", "0").is_none());
        assert!(with("--max-budget-usd", "lots").is_none());
        assert!(with("--subagent-cap", "16").is_some());
        assert!(with("--max-budget-usd", "0.50").is_some());
    }

    #[test]
    fn only_picks_the_keys_of_an_ask_and_never_of_a_create() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(["kitchn", "plan", "issues", "p"].iter().chain(args)).is_ok()
        };
        assert!(parse(&["--ask", "--only", "1,2"]));
        assert!(parse(&["--create"]));
        assert!(!parse(&["--create", "--only", "1"]));
        assert!(Cli::try_parse_from(["kitchn", "plan", "waiting"]).is_ok());
    }

    #[test]
    fn the_older_watch_tab_flag_runs_in_this_terminal_not_in_the_background() {
        let background =
            |args: &[&str]| match Cli::try_parse_from(["kitchn", "watch"].iter().chain(args))
                .map(|c| c.command)
            {
                Ok(Command::Watch(w)) => Some(w.background),
                _ => None,
            };
        assert_eq!(background(&[]), Some(false));
        assert_eq!(background(&["--tab"]), Some(false));
        assert_eq!(background(&["--background"]), Some(true));
        assert_eq!(background(&["--pane"]), None);
    }

    #[test]
    fn status_records_only_with_json() {
        assert!(Cli::try_parse_from(["kitchn", "status", "--record"]).is_err());
        assert!(Cli::try_parse_from(["kitchn", "status", "--json", "--record"]).is_ok());
        assert!(Cli::try_parse_from(["kitchn", "status"]).is_ok());
    }

    /// Who `kitchn answer` with `args` answers as.
    fn answer_by(args: &[&str]) -> std::result::Result<ask::AnswerBy, String> {
        let cli = Cli::try_parse_from(["kitchn", "answer"].iter().chain(args))
            .map_err(|e| e.to_string())?;
        let Command::Answer(AnswerFlags { by, relayed, .. }) = cli.command else {
            return Err("not answer".into());
        };
        ask::AnswerBy::from_cli(by, relayed).map_err(|e| e.to_string())
    }

    #[test]
    fn relayed_needs_no_by_and_refuses_the_sous_chef() {
        use ask::AnswerBy;
        assert_eq!(
            answer_by(&["--relayed", "eu-sous", "yes"]),
            Ok(AnswerBy::OwnerInChat)
        );
        assert_eq!(
            answer_by(&["--by", "owner", "--relayed", "--q", "3", "eu-sous", "yes"]),
            Ok(AnswerBy::OwnerInChat)
        );
        assert_eq!(answer_by(&["r-c1", "yes"]), Ok(AnswerBy::SousChef));
        assert_eq!(
            answer_by(&["--by", "owner", "r-c1", "yes"]),
            Ok(AnswerBy::Owner)
        );
        let refused = answer_by(&["--by", "sous-chef", "--relayed", "eu-sous", "yes"]);
        assert!(
            refused.as_ref().is_err_and(
                |e| e.starts_with("--relayed records the owner's words") && !e.contains('\n')
            ),
            "{refused:?}"
        );
        assert!(answer_by(&["--by", "chef", "r-c1", "yes"]).is_err());
    }

    fn done(args: &[&str]) -> std::result::Result<String, String> {
        let cli = Cli::try_parse_from(["kitchn", "done"].iter().chain(args))
            .map_err(|e| e.to_string())?;
        let Command::Done { task, why } = cli.command else {
            return Err("not done".into());
        };
        Ok(format!("{task}: {}", why.join(" ")))
    }

    #[test]
    fn done_without_a_reason_names_it() {
        let cli = Cli::try_parse_from(["kitchn", "done", "shop-i3"])
            .unwrap_or_else(|e| unreachable!("{e}"));
        let err = run(cli).err().map(|e| e.to_string());
        assert_eq!(
            err.as_deref(),
            Some("kitchn done needs a reason: kitchn done shop-i3 \"<why>\"")
        );
    }

    #[test]
    fn done_takes_its_reason_quoted_or_in_words() {
        assert_eq!(
            done(&["shop-i3", "merged, checks green"]).as_deref(),
            Ok("shop-i3: merged, checks green")
        );
        assert_eq!(
            done(&["shop-i3", "merged,", "checks", "green"]).as_deref(),
            Ok("shop-i3: merged, checks green")
        );
        // The usage says the reason is required, as kitchn enforces.
        let usage = Cli::try_parse_from(["kitchn", "done", "--help"])
            .err()
            .map_or_default(|e| e.to_string());
        assert!(
            usage.contains("Usage: kitchn done <TASK> <WHY>..."),
            "{usage}"
        );
        // The task itself is still required by clap.
        assert!(done(&[]).is_err_and(|e| e.contains("<TASK>")));
    }

    /// `--confirm` alone, `--confirm=<token>`, and a task after a bare
    /// `--confirm` that stays a task.
    #[test]
    fn dishwash_confirm_takes_a_token_only_after_an_equals_sign() {
        let parsed =
            |args: &[&str]| match Cli::try_parse_from(["kitchn", "dishwash"].iter().chain(args)) {
                Ok(Cli {
                    command: Command::Dishwash(DishwashFlags { confirm, ids, .. }),
                    ..
                }) => Ok((confirm, ids)),
                Ok(_) => Err("not dishwash".to_owned()),
                Err(e) => Err(e.to_string()),
            };
        assert_eq!(parsed(&[]), Ok((None, vec![])));
        assert_eq!(
            parsed(&["--confirm", "shop-i3"]),
            Ok((Some(String::new()), vec!["shop-i3".to_owned()]))
        );
        assert_eq!(
            parsed(&["--empty", "--confirm=0a1b2c", "e1"]),
            Ok((Some("0a1b2c".to_owned()), vec!["e1".to_owned()]))
        );
        assert!(parsed(&["--empty", "--trim"]).is_err());
        assert!(parsed(&["--restore", "shop-i3", "--empty"]).is_err());
    }
}
