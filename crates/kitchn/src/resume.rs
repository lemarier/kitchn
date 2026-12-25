//! Bringing kitchn's agents back after a Rex restart (Rex's Program Resume
//! Protocol, OSC 7577).
//!
//! A Rex server that restarts restores each pane; a pane's program comes
//! back only when it reported how to start it again (a *record*) and a trust
//! rule in the owner's `init.lua` accepts that command. kitchn reports for
//! the agents it starts:
//!
//! - its launcher ([`tab_exec`]) takes `OSC7577_TOKEN` out of the agent's
//!   environment and `exec`s the agent, so the agent's pid is the pane's
//!   first process. Without the token nothing inside the agent can report,
//!   so Claude Code's own Rex hook, which reports a bare `claude --resume`
//!   without kitchn's settings and environment, stays silent;
//! - a reporter ([`run_report`]) that holds the token sends kitchn's record
//!   once the `exec` happened (Rex judges a record by the process that owns
//!   its pid when it reads it, so a report sent before the `exec` would name
//!   kitchn's launcher, not the agent). For Codex, which picks its own
//!   session id, it first finds the session in Codex's rollouts;
//! - a Claude Code that Rex resumed runs without kitchn's launcher, with the
//!   token, so Rex's hook reports the bare form again: kitchn's hooks then
//!   report kitchn's record after it ([`report_from_hook`]), so kitchn's is
//!   the last one written.
//!
//! The record is the agent's own program and its resume command, with the
//! flags kitchn started it with: Claude Code `--resume <session>` with
//! `--settings` (kitchn's hooks) and `--model`; Codex `resume <session>`
//! with its hook flags and `--model`. Rex runs it without kitchn's tab
//! environment, so the trust rules ([`trust_rules`]) keep the variables the
//! agent needs (its task, kitchn's home and its `PATH`).

use std::fmt;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use kitchn_core::{Agent, Home};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The variable Rex gives a pane's first process: the secret a report's
/// `mac` proves.
pub const TOKEN_VAR: &str = "OSC7577_TOKEN";

/// The longest report Rex takes, escape sequence included.
const REPORT_LIMIT: usize = 2048;
/// The most `argv` elements Rex takes.
const ARGV_LIMIT: usize = 64;
/// How long the reporter looks for a Codex session before it gives up.
const CODEX_PATIENCE: Duration = Duration::from_mins(5);

/// The variables a resumed agent keeps (Rex runs it in a new terminal's
/// environment): its task, kitchn's home and its `PATH`, its GitHub account's
/// folder with every token variable blank ([`crate::account::TOKEN_VARS`]:
/// one left out would come back with the server's value), git's settings for
/// that account and the project's commit identity, that a worker commits
/// unsigned ([`crate::identity::UNSIGNED`]), and kitchn's build limits and
/// Claude's subagent cap
/// ([`crate::launch::CLAUDE_SUBAGENT_CAP`]). Rex keeps a listed variable
/// only when the agent had it.
pub const KEPT_ENV: &[&str] = &[
    "KR_TASK",
    "KR_HOME",
    "PATH",
    "GH_CONFIG_DIR",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_KEY_0",
    "GIT_CONFIG_VALUE_0",
    "GIT_CONFIG_KEY_1",
    "GIT_CONFIG_VALUE_1",
    "GIT_CONFIG_KEY_2",
    "GIT_CONFIG_VALUE_2",
    "GIT_CONFIG_KEY_3",
    "GIT_CONFIG_VALUE_3",
    "GIT_CONFIG_KEY_4",
    "GIT_CONFIG_VALUE_4",
    "GIT_CONFIG_KEY_5",
    "GIT_CONFIG_VALUE_5",
    "GIT_CONFIG_KEY_6",
    "GIT_CONFIG_VALUE_6",
    crate::identity::UNSIGNED.0,
    "CARGO_BUILD_JOBS",
    "RUST_TEST_THREADS",
    "CARGO_PROFILE_DEV_DEBUG",
    "CARGO_PROFILE_TEST_DEBUG",
    "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS",
    "DISABLE_AUTOUPDATER",
];

/// What a flag of an agent's command line does on a resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flag {
    /// Comes back with its one value.
    KeepValue,
    /// Comes back; takes no value.
    KeepBare,
    /// Left out (its value with it): it picks or names a session, which the
    /// resume command does itself.
    DropValue,
}

/// Every flag kitchn starts Claude Code with ([`crate::launch`]): the trust
/// rule lists exactly these, so a Claude started with any other is not
/// resumed by it.
const CLAUDE_FLAGS: &[(&str, Flag)] = &[
    ("--settings", Flag::KeepValue),
    ("--model", Flag::KeepValue),
    ("--session-id", Flag::DropValue),
    ("--name", Flag::DropValue),
    ("--resume", Flag::DropValue),
];

/// Every flag kitchn starts Codex with.
const CODEX_FLAGS: &[(&str, Flag)] = &[
    ("--dangerously-bypass-hook-trust", Flag::KeepBare),
    ("-c", Flag::KeepValue),
    ("--model", Flag::KeepValue),
];

fn flags_of(agent: Agent) -> &'static [(&'static str, Flag)] {
    match agent {
        Agent::Claude => CLAUDE_FLAGS,
        Agent::Codex => CODEX_FLAGS,
    }
}

/// The trust rule's name for `agent`'s rule.
fn rule_name(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "kitchn-claude",
        Agent::Codex => "kitchn-codex",
    }
}

/// The words after the program that start `agent`'s resume command.
fn resume_words(agent: Agent) -> &'static [&'static str] {
    match agent {
        Agent::Claude => &["--resume"],
        Agent::Codex => &["resume"],
    }
}

/// The token Rex gave the pane. Never printed: its `Debug` hides it.
pub struct Token(String);

impl Token {
    /// `value` when it is a token as Rex makes them: 22 to 64 characters of
    /// `[A-Za-z0-9_-]`.
    ///
    /// # Errors
    /// When it is not.
    pub fn new(value: String) -> Result<Self> {
        let ok = (22..=64).contains(&value.len())
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        ensure!(ok, "{TOKEN_VAR} is not a token Rex makes");
        Ok(Self(value))
    }

    /// The token in this process's environment, when it holds one.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        std::env::var(TOKEN_VAR)
            .ok()
            .and_then(|v| Self::new(v).ok())
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(hidden)")
    }
}

/// One resume report: who owns it, when, and the command and directory
/// that bring it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pid: u32,
    time: u64,
    argv: Vec<String>,
    cwd: Option<PathBuf>,
}

/// Whether `s` holds a character a report cannot carry (C0, DEL or C1).
fn has_control(s: &str) -> bool {
    s.chars()
        .any(|c| c.is_control() || ('\u{80}'..='\u{9f}').contains(&c))
}

impl Report {
    /// A report for `pid` at `time` (seconds since 1970) of `argv`, run in
    /// `cwd`.
    ///
    /// # Errors
    /// When the protocol cannot carry it: no command, a program that is a
    /// relative path or starts with `-`, an empty program, too many
    /// elements, a control character, a relative or non-UTF-8 `cwd`, or a
    /// zero pid or time.
    pub fn new(pid: u32, time: u64, argv: Vec<String>, cwd: Option<PathBuf>) -> Result<Self> {
        ensure!(pid > 0 && time > 0, "a report needs a pid and a time");
        let Some(program) = argv.first() else {
            bail!("a report needs a command");
        };
        ensure!(
            !program.is_empty() && !program.starts_with('-'),
            "{program:?} cannot start a resume command"
        );
        ensure!(
            Path::new(program).is_absolute() || !program.contains('/'),
            "{program:?} is a relative path: report a name or an absolute path"
        );
        ensure!(
            argv.len() <= ARGV_LIMIT,
            "{} arguments: Rex takes {ARGV_LIMIT}",
            argv.len()
        );
        ensure!(
            !argv.iter().any(|a| has_control(a)),
            "an argument holds a control character"
        );
        if let Some(dir) = &cwd {
            let text = dir.to_str().context("the directory is not UTF-8")?;
            ensure!(dir.is_absolute(), "{text} is not an absolute path");
            ensure!(
                !has_control(text),
                "the directory holds a control character"
            );
        }
        Ok(Self {
            pid,
            time,
            argv,
            cwd,
        })
    }

    /// The body before `:mac=`.
    fn body(&self) -> String {
        let argv: Vec<String> = self
            .argv
            .iter()
            .map(|a| crate::headless::base64(a.as_bytes()))
            .collect();
        let mut body = format!(
            "pid={}:time={}:argv={}",
            self.pid,
            self.time,
            argv.join(",")
        );
        if let Some(dir) = self.cwd.as_deref().and_then(Path::to_str) {
            let _ = write!(body, ":cwd={}", crate::headless::base64(dir.as_bytes()));
        }
        body
    }

    /// The escape sequence that reports it, signed with `token`.
    ///
    /// # Errors
    /// When it is longer than Rex takes.
    pub fn sequence(&self, token: &Token) -> Result<String> {
        let body = self.body();
        let seq = format!("\x1b]7577;{body}:mac={}\x1b\\", mac(&body, token));
        ensure!(
            seq.len() <= REPORT_LIMIT,
            "the report is {} bytes: Rex takes {REPORT_LIMIT}",
            seq.len()
        );
        Ok(seq)
    }
}

/// SHA-256 of `body`, `:` and the token, as 64 lowercase hex digits.
fn mac(body: &str, token: &Token) -> String {
    let mut hash = Sha256::new();
    hash.update(body.as_bytes());
    hash.update(b":");
    hash.update(token.0.as_bytes());
    hash.finalize()
        .iter()
        .fold(String::with_capacity(64), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
}

/// How the reporter learns the session it reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum SessionOf {
    /// kitchn chose it, or resumes it.
    Known {
        /// The session's UUID.
        id: String,
    },
    /// Codex picks it: the one started in the agent's directory since
    /// `since` whose first message holds `tag`
    /// ([`crate::codex_session::find`]).
    CodexTagged {
        /// Text of the first message.
        tag: String,
        /// When the launch began, in seconds since 1970.
        since: u64,
    },
}

/// What kitchn's launcher hands its reporter: the agent and everything of
/// its resume command but the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// The agent.
    pub agent: Agent,
    /// Its program, as kitchn starts it (an absolute path).
    pub bin: String,
    /// Its session.
    pub session: SessionOf,
    /// The flags (and values) that come back, as on its command line.
    pub kept: Vec<String>,
}

impl Plan {
    /// The plan for `agent` at `bin` started with `args` (kitchn's arguments,
    /// its brief after `--` left out), or `None` when kitchn cannot know its
    /// session: a Claude continuing its last session, a Codex resuming its
    /// last one. `fresh_since` is the launch time; `tag` the start of the
    /// brief, which finds a new Codex session.
    #[must_use]
    pub fn of(
        agent: Agent,
        bin: &str,
        args: &[String],
        tag: Option<&str>,
        fresh_since: u64,
    ) -> Option<Self> {
        let session = match agent {
            Agent::Claude => SessionOf::Known {
                id: value_of(args, &["--resume", "--session-id"])?,
            },
            Agent::Codex => match codex_start(args) {
                CodexStart::Resumes(id) => SessionOf::Known { id },
                CodexStart::ResumesUnnamed => return None,
                CodexStart::Fresh => SessionOf::CodexTagged {
                    tag: tag.filter(|t| !t.is_empty())?.to_owned(),
                    since: fresh_since,
                },
            },
        };
        if let SessionOf::Known { id } = &session {
            uuid::Uuid::parse_str(id).ok()?;
        }
        Some(Self {
            agent,
            bin: bin.to_owned(),
            session,
            kept: kept_flags(agent, args),
        })
    }

    /// The resume command for session `id`.
    #[must_use]
    pub fn command(&self, id: &str) -> Vec<String> {
        std::iter::once(self.bin.clone())
            .chain(resume_words(self.agent).iter().map(|w| (*w).to_owned()))
            .chain([id.to_owned()])
            .chain(self.kept.iter().cloned())
            .collect()
    }
}

/// The value of the first of `flags` in `args`, before `--`.
fn value_of(args: &[String], flags: &[&str]) -> Option<String> {
    let opts = args.iter().take_while(|a| *a != "--");
    let mut it = opts.skip_while(|a| !flags.contains(&a.as_str()));
    it.next()?;
    it.next().cloned()
}

/// How kitchn starts a Codex.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CodexStart {
    /// A new session.
    Fresh,
    /// `resume <id>`.
    Resumes(String),
    /// `resume` without a session (`resume --last`).
    ResumesUnnamed,
}

/// How a Codex started with `args` starts.
fn codex_start(args: &[String]) -> CodexStart {
    let mut words = plain_words(Agent::Codex, args).into_iter();
    if words.next().as_deref() != Some("resume") {
        return CodexStart::Fresh;
    }
    words
        .next()
        .map_or(CodexStart::ResumesUnnamed, CodexStart::Resumes)
}

/// The arguments before `--` that are neither one of `agent`'s flags nor a
/// flag's value.
fn plain_words(agent: Agent, args: &[String]) -> Vec<String> {
    let flags = flags_of(agent);
    let mut out = Vec::new();
    let mut it = args.iter().take_while(|a| *a != "--");
    while let Some(a) = it.next() {
        match flags.iter().find(|(f, _)| f == a).map(|(_, k)| *k) {
            Some(Flag::KeepValue | Flag::DropValue) => {
                it.next();
            }
            Some(Flag::KeepBare) => {}
            None => out.push(a.clone()),
        }
    }
    out
}

/// The flags of `args` (before `--`) that come back on a resume, in order.
fn kept_flags(agent: Agent, args: &[String]) -> Vec<String> {
    let flags = flags_of(agent);
    let mut out = Vec::new();
    let mut it = args.iter().take_while(|a| *a != "--");
    while let Some(a) = it.next() {
        match flags.iter().find(|(f, _)| f == a).map(|(_, k)| *k) {
            Some(Flag::KeepValue) => {
                if let Some(v) = it.next() {
                    out.extend([a.clone(), v.clone()]);
                }
            }
            Some(Flag::DropValue) => {
                it.next();
            }
            Some(Flag::KeepBare) => out.push(a.clone()),
            None => {}
        }
    }
    out
}

/// The first non-empty line of a brief, as the tag that finds a new Codex
/// session: at most 200 bytes.
#[must_use]
pub fn brief_tag(brief: &str) -> Option<String> {
    let line = brief.lines().map(str::trim).find(|l| !l.is_empty())?;
    let end = (0..=line.len().min(200))
        .rev()
        .find(|i| line.is_char_boundary(*i))
        .unwrap_or(0);
    line.get(..end).map(str::to_owned)
}

/// Where kitchn keeps a Claude session's plan, so its hooks can report it
/// again after Rex resumed it: `<home>/resume/<session>.json`.
fn plan_path(home: &Home, session: &str) -> Option<PathBuf> {
    uuid::Uuid::parse_str(session)
        .ok()
        .map(|u| home.root().join("resume").join(format!("{u}.json")))
}

/// Saves a Claude session's plan for its hooks ([`report_from_hook`]).
///
/// # Errors
/// When it cannot be written.
pub fn save_plan(home: &Home, plan: &Plan) -> Result<()> {
    let SessionOf::Known { id } = &plan.session else {
        return Ok(());
    };
    let path = plan_path(home, id).context("a session that is not a UUID")?;
    if let Some(dir) = path.parent() {
        kitchn_core::private::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let text = serde_json::to_string(plan)?;
    kitchn_core::private::write(&path, text.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

/// `kitchn tab-exec [--path PATH] [--resume PLAN] -- PROGRAM ARGS…`: what a
/// tab runs. It puts `path` before `PATH`, blanks every GitHub token a login
/// shell's startup files or Rex's server put in the environment, starts the
/// reporter when it has a plan and Rex gave the pane a token, takes the token
/// out of the environment and becomes the program. Returns only when the program cannot start.
///
/// # Errors
/// When the plan does not read, the reporter cannot start, or the program
/// cannot be run.
pub fn tab_exec(path: Option<&str>, plan: Option<&str>, argv: &[String]) -> Result<()> {
    let (program, rest) = argv.split_first().context("tab-exec: no program")?;
    let mut cmd = Command::new(program);
    cmd.args(rest)
        .env_remove(TOKEN_VAR)
        .envs(crate::account::blank_tokens());
    if let Some(path) = path.filter(|p| !p.is_empty()) {
        let rest = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{path}:{rest}"));
    }
    // Kept open until the exec closes it: that is the reporter's signal.
    let _exec_signal = match (plan, Token::from_env()) {
        (Some(plan), Some(_)) => {
            let plan: Plan = serde_json::from_str(plan).context("tab-exec: --resume")?;
            Some(start_reporter(&plan, std::process::id(), None)?)
        }
        (Some(_) | None, None) | (None, Some(_)) => None,
    };
    let err = cmd.exec();
    Err(err).with_context(|| format!("starting {program}"))
}

/// Starts a reporter for `plan` owned by `pid` in the background: it holds
/// the token, waits until the pipe it reads closes (the `exec` of `pid`,
/// or this process's end), plus `wait`, and reports. It runs detached, so
/// the agent never has to reap it. Returns the pipe's write end.
fn start_reporter(plan: &Plan, pid: u32, wait: Option<Duration>) -> Result<std::io::PipeWriter> {
    let (reader, writer) = std::io::pipe().context("creating the reporter's pipe")?;
    let cwd = std::env::current_dir().context("reading the working directory")?;
    let mut cmd = Command::new(crate::launch::kitchn_exe());
    cmd.args(["resume-report", "--detach", "--pid", &pid.to_string()])
        .arg("--cwd")
        .arg(&cwd)
        .args(["--plan", &serde_json::to_string(plan)?]);
    if let Some(wait) = wait {
        cmd.args(["--wait-ms", &wait.as_millis().to_string()]);
    }
    let status = cmd
        .stdin(reader)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("starting the resume reporter")?;
    ensure!(status.success(), "the resume reporter did not start");
    Ok(writer)
}

/// What `kitchn resume-report` was asked.
#[derive(Debug)]
pub struct ReportArgs {
    /// The agent's pid.
    pub pid: u32,
    /// Its working directory.
    pub cwd: PathBuf,
    /// Its plan, as JSON.
    pub plan: String,
    /// How long to wait once its signal came.
    pub wait_ms: u64,
    /// Start the reporter detached and return.
    pub detach: bool,
}

/// `kitchn resume-report`: with `--detach`, starts itself again in the
/// background (reading the same pipe) and returns; otherwise waits for the
/// pipe to close, checks that the agent runs, finds a Codex session, and
/// writes the report to the terminal. Never prints the token.
///
/// # Errors
/// When the plan does not read, the token is missing, the agent is gone or
/// not the plan's program, no session is found, or the terminal cannot be
/// written.
pub fn run_report(args: &ReportArgs) -> Result<()> {
    let plan: Plan = serde_json::from_str(&args.plan).context("--plan")?;
    if args.detach {
        Command::new(crate::launch::kitchn_exe())
            .args(["resume-report", "--pid", &args.pid.to_string()])
            .arg("--cwd")
            .arg(&args.cwd)
            .args(["--plan", &args.plan])
            .args(["--wait-ms", &args.wait_ms.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("starting the resume reporter")?;
        return Ok(());
    }
    // Rex would bring it back without its account: left to its record, which
    // kitchn reopens it from.
    if std::fs::read_to_string(crate::setup::rex_config())
        .is_ok_and(|init| outdated(&init, plan.agent))
    {
        return Ok(());
    }
    let token = Token::from_env().with_context(|| format!("no {TOKEN_VAR}"))?;
    // The launcher's pipe closes when it execs the agent (or ends).
    let mut sink = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut sink);
    if args.wait_ms > 0 {
        std::thread::sleep(Duration::from_millis(args.wait_ms));
    }
    let program = Path::new(&plan.bin)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    ensure!(
        process_name(args.pid).as_deref() == Some(program),
        "process {} is not {program}",
        args.pid
    );
    let id = match &plan.session {
        SessionOf::Known { id } => id.clone(),
        SessionOf::CodexTagged { tag, since } => codex_session(args.pid, &args.cwd, tag, *since)?,
    };
    let report = Report::new(
        args.pid,
        unix_now(),
        plan.command(&id),
        Some(args.cwd.clone()),
    )?;
    let seq = report.sequence(&token)?;
    let mut tty = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/tty")
        .context("opening the terminal")?;
    tty.write_all(seq.as_bytes())
        .context("writing the report")?;
    Ok(())
}

/// Codex's session for the agent at `pid` started in `cwd`: looked for
/// every second while the agent runs, for at most [`CODEX_PATIENCE`].
fn codex_session(pid: u32, cwd: &Path, tag: &str, since: u64) -> Result<String> {
    let sessions = crate::codex_session::sessions_dir().context("no Codex sessions folder")?;
    let since = UNIX_EPOCH
        .checked_add(Duration::from_secs(since))
        .context("a launch time out of range")?;
    let start = std::time::Instant::now();
    loop {
        if let Some(id) = crate::codex_session::find(&sessions, cwd, tag, since) {
            return Ok(id);
        }
        ensure!(process_name(pid).is_some(), "Codex ended");
        ensure!(
            start.elapsed() < CODEX_PATIENCE,
            "no Codex session found for it"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// The executable name of process `pid`, as `ps` shows it; `None` when it
/// is gone.
fn process_name(pid: u32) -> Option<String> {
    let out = Command::new("/bin/ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let comm = text.trim();
    Path::new(comm)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
}

/// The parent of process `pid`.
fn parent_of(pid: u32) -> Option<u32> {
    let out = Command::new("/bin/ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// The nearest of this process's three closest ancestors named `program`:
/// the agent running a hook, through the shell it runs hooks with.
fn ancestor_named(program: &str) -> Option<u32> {
    let mut pid = std::os::unix::process::parent_id();
    for _ in 0..3 {
        if process_name(pid).as_deref() == Some(program) {
            return Some(pid);
        }
        pid = parent_of(pid)?;
    }
    None
}

/// From one of a Claude Code's hooks (start, prompt, stop): when Rex resumed
/// it (it has a token: kitchn's launcher takes the token away), reports
/// kitchn's record for its session again, after Rex's own hook reported the
/// bare one. The start hook waits a little, since Rex's hook runs beside it.
/// Never fails: a hook must not.
pub fn report_from_hook(phase: crate::hook::Phase, session: Option<&str>) {
    if Token::from_env().is_none() {
        return;
    }
    let (Ok(home), Some(session)) = (Home::from_env(), session) else {
        return;
    };
    let Some(plan) = plan_path(&home, session)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<Plan>(&t).ok())
    else {
        return;
    };
    let program = Path::new(&plan.bin)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let Some(pid) = ancestor_named(&program) else {
        return;
    };
    let wait = (phase == crate::hook::Phase::Start).then_some(Duration::from_secs(2));
    // The reporter reads its pipe to the end: closed at once here.
    let _ = start_reporter(&plan, pid, wait);
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `s` as a double-quoted Lua string.
fn lua(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The first line of kitchn's block in `init.lua`.
pub const BEGIN: &str = "-- kitchn: resume rules (begin)";
/// The last line of kitchn's block in `init.lua`.
pub const END: &str = "-- kitchn: resume rules (end)";

/// One argument a trust rule's command takes after the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleWord {
    /// This exact text.
    Is(String),
    /// Any one of these texts.
    OneOf(Vec<String>),
}

impl RuleWord {
    /// It as an element of a rule's `command`, in Lua.
    fn lua(&self) -> String {
        match self {
            Self::Is(word) => lua(word),
            Self::OneOf(words) => {
                let words: Vec<String> = words.iter().map(|w| lua(w)).collect();
                format!("{{ {} }}", words.join(", "))
            }
        }
    }
}

/// One agent a trust rule is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleFor {
    /// The agent.
    pub agent: Agent,
    /// Its program, the absolute path kitchn launches.
    pub bin: String,
    /// The arguments kitchn always starts it with, right after the session
    /// in its resume command ([`crate::launch::rule_args`]): Claude's
    /// `--settings`, and Codex's hook overrides and subagent cap. The rule
    /// takes only these, so no other settings or hooks can be resumed
    /// through it.
    pub fixed: Vec<RuleWord>,
}

/// The trust rules, as `init.lua` lines between [`BEGIN`] and [`END`], that
/// let Rex resume exactly the agents kitchn starts: each of `agents` at its
/// program, with its fixed arguments as listed and otherwise only
/// kitchn's flags, in `dirs` (kitchn's worktrees and the projects' roots),
/// keeping [`KEPT_ENV`]. A fixed flag appearing again is dropped. A last
/// line makes Rex's own Claude rule refuse a Claude started with
/// `--settings` (kitchn's are; the owner's rarely), so the bare record
/// Claude's hook sends for one of kitchn's never brings it back without
/// kitchn's settings and environment.
#[must_use]
pub fn trust_rules(agents: &[RuleFor], dirs: &[PathBuf]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{BEGIN}");
    let _ = writeln!(
        out,
        "-- Written by `kitchn setup --rex-resume`. Lets Rex start kitchn's agents"
    );
    let _ = writeln!(
        out,
        "-- again after it restarts. Remove this block to stop that."
    );
    let dir_list = dirs
        .iter()
        .map(|d| lua(&d.display().to_string()))
        .collect::<Vec<_>>()
        .join(", ");
    for RuleFor { agent, bin, fixed } in agents {
        let agent = *agent;
        let name = rule_name(agent);
        let words = resume_words(agent)
            .iter()
            .fold(String::new(), |mut acc, w| {
                let _ = write!(acc, "{}, ", lua(w));
                acc
            });
        let _ = writeln!(out, "rex.set(\"resume.trust.{name}\", {{");
        let pinned = fixed.iter().fold(String::new(), |mut acc, w| {
            let _ = write!(acc, ", {}", w.lua());
            acc
        });
        let _ = writeln!(
            out,
            "  command = {{ {}, {words}rex.match.uuid{pinned} }},",
            lua(bin)
        );
        let _ = writeln!(out, "  flags = {{");
        for (flag, kind) in flags_of(agent) {
            let is_fixed = fixed
                .iter()
                .any(|w| matches!(w, RuleWord::Is(w) if w == flag));
            let rule = match (kind, is_fixed) {
                (Flag::KeepValue, false) => "{ \"keep\", values = 1 }",
                (Flag::KeepBare, false) => "\"keep\"",
                (Flag::KeepBare, true) => "\"drop\"",
                (Flag::DropValue, _) | (Flag::KeepValue, true) => "{ \"drop\", values = 1 }",
            };
            let _ = writeln!(out, "    [{}] = {rule},", lua(flag));
        }
        let _ = writeln!(out, "  }},");
        let _ = writeln!(out, "  dir = {{ {dir_list} }},");
        let _ = writeln!(out, "}})");
        for var in KEPT_ENV {
            let _ = writeln!(out, "rex.set(\"resume.trust.{name}.env.{var}\", \"keep\")");
        }
    }
    let _ = writeln!(
        out,
        "rex.set(\"resume.trust.claude.flags.--settings\", \"refuse\")"
    );
    let _ = writeln!(out, "{END}");
    out
}

/// Whether kitchn's block in `init`, written by an earlier kitchn, keeps less
/// than [`KEPT_ENV`] for `agent`: one brought back by it would lack its
/// GitHub account. `kitchn setup --rex-resume` writes it again. False without
/// a block: Rex then brings back none.
#[must_use]
pub fn outdated(init: &str, agent: Agent) -> bool {
    let rule = format!("rex.set(\"resume.trust.{}", rule_name(agent));
    let block = init
        .split_once(BEGIN)
        .and_then(|(_, rest)| rest.split_once(END))
        .map_or("", |(block, _)| block);
    block.contains(&rule)
        && KEPT_ENV
            .iter()
            .any(|var| !block.contains(&format!("{rule}.env.{var}\", \"keep\")")))
}

/// `init` with kitchn's block set to `rules`: replaced where `init` has one,
/// else appended after a blank line.
#[must_use]
pub fn with_rules(init: &str, rules: &str) -> String {
    if let (Some(start), Some(end)) = (init.find(BEGIN), init.find(END))
        && start < end
    {
        let after = end + END.len();
        let tail = init.get(after..).unwrap_or_default();
        let tail = tail.strip_prefix('\n').unwrap_or(tail);
        return format!("{}{rules}{tail}", init.get(..start).unwrap_or_default());
    }
    if init.is_empty() {
        return rules.to_owned();
    }
    let sep = if init.ends_with('\n') { "\n" } else { "\n\n" };
    format!("{init}{sep}{rules}")
}

/// The lines that differ between `old` and `new`, as a diff: kitchn only
/// appends a block or replaces its own, so the common start and end are
/// left out.
#[must_use]
pub fn diff(path: &Path, old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
        .min(a.len().saturating_sub(head))
        .min(b.len().saturating_sub(head));
    let mut out = format!("--- {0}\n+++ {0} (with kitchn's rules)\n", path.display());
    let _ = writeln!(
        out,
        "@@ -{},{} +{},{} @@",
        head + 1,
        a.len().saturating_sub(head + tail),
        head + 1,
        b.len().saturating_sub(head + tail)
    );
    for line in a
        .iter()
        .skip(head)
        .take(a.len().saturating_sub(head + tail))
    {
        let _ = writeln!(out, "-{line}");
    }
    for line in b
        .iter()
        .skip(head)
        .take(b.len().saturating_sub(head + tail))
    {
        let _ = writeln!(out, "+{line}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A token of `len` copies of `c`: as Rex makes them, and plainly not
    /// a real one.
    fn token(c: char, len: usize) -> Token {
        Token::new(c.to_string().repeat(len)).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn the_mac_signs_the_body_and_the_token() {
        // Rex's wrapper example: `resume-wrap ssh devbox` as pid 90412 at
        // 1795543200.
        let r = Report::new(
            90412,
            1_795_543_200,
            strings(&["resume-wrap", "ssh", "devbox"]),
            None,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let seq = r
            .sequence(&token('t', 32))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let body = "pid=90412:time=1795543200:argv=cmVzdW1lLXdyYXA=,c3No,ZGV2Ym94";
        let signed = Sha256::digest(format!("{body}:{}", "t".repeat(32)));
        let hex = signed.iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
        assert_eq!(seq, format!("\x1b]7577;{body}:mac={hex}\x1b\\"));
    }

    #[test]
    fn a_report_carries_its_directory_and_never_the_token() {
        let t = token('t', 32);
        let r = Report::new(
            7,
            9,
            strings(&["/bin/claude", "--resume", "x"]),
            Some("/w/a b".into()),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let seq = r.sequence(&t).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(seq.contains(":cwd=L3cvYSBi:mac="), "{seq}");
        assert!(!seq.contains(&"t".repeat(32)), "the token leaked");
        assert_eq!(format!("{t:?}"), "Token(hidden)");
        // A different token signs differently.
        let other = r
            .sequence(&token('u', 30))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_ne!(seq, other);
    }

    #[test]
    fn reports_the_protocol_cannot_carry_are_refused() {
        let ok = |argv: &[&str]| Report::new(1, 1, strings(argv), None).is_ok();
        assert!(ok(&["claude"]));
        assert!(ok(&["/abs/claude", ""]), "an empty argument is fine");
        assert!(!ok(&[]), "no command");
        assert!(!ok(&[""]), "an empty program");
        assert!(!ok(&["-x"]), "a program that looks like a flag");
        assert!(!ok(&["./claude"]), "a relative path");
        assert!(!ok(&["claude", "a\nb"]), "a newline");
        assert!(!ok(&["claude", "a\u{85}b"]), "a C1 control");
        let many: Vec<String> = (0..65).map(|i| i.to_string()).collect();
        assert!(Report::new(1, 1, many, None).is_err(), "65 elements");
        assert!(Report::new(0, 1, strings(&["c"]), None).is_err(), "pid 0");
        assert!(Report::new(1, 1, strings(&["c"]), Some("rel".into())).is_err());
        let long = Report::new(1, 1, strings(&["c", &"x".repeat(1600)]), None)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(long.sequence(&token('t', 32)).is_err(), "over 2048 bytes");
    }

    #[test]
    fn tokens_are_checked_like_rex_makes_them() {
        assert!(Token::new("a".repeat(22)).is_ok());
        assert!(Token::new("a".repeat(64)).is_ok());
        assert!(Token::new("a".repeat(21)).is_err());
        assert!(Token::new("a".repeat(65)).is_err());
        assert!(Token::new(format!("{}!", "a".repeat(22))).is_err());
        assert!(Token::new(String::new()).is_err());
    }

    const U: &str = "00000000-0000-4000-8000-000000000001";

    #[test]
    fn a_claude_plan_resumes_its_session_with_kitchns_flags_only() {
        let args = strings(&[
            "--settings",
            "{\"hooks\":{}}",
            "--session-id",
            U,
            "--name",
            "eu sous",
            "--model",
            "sonnet",
            "--",
            "the brief --model x",
        ]);
        let plan = Plan::of(Agent::Claude, "/b/claude", &args, None, 5)
            .unwrap_or_else(|| unreachable!("a plan"));
        assert_eq!(
            plan.command(U),
            strings(&[
                "/b/claude",
                "--resume",
                U,
                "--settings",
                "{\"hooks\":{}}",
                "--model",
                "sonnet"
            ])
        );
        // kitchn resuming it names the same session.
        let again = strings(&["--settings", "{}", "--resume", U]);
        let plan = Plan::of(Agent::Claude, "/b/claude", &again, None, 5);
        assert_eq!(
            plan.map(|p| p.session),
            Some(SessionOf::Known { id: U.into() })
        );
    }

    #[test]
    fn a_plan_without_a_known_session_is_none() {
        let cont = strings(&["--settings", "{}", "--continue"]);
        assert_eq!(Plan::of(Agent::Claude, "/b/claude", &cont, None, 5), None);
        let odd = strings(&["--session-id", "not-a-uuid"]);
        assert_eq!(Plan::of(Agent::Claude, "/b/claude", &odd, None, 5), None);
        let last = strings(&["-c", "k=v", "resume", "--last"]);
        assert_eq!(
            Plan::of(Agent::Codex, "/b/codex", &last, Some("t"), 5),
            None
        );
        let untagged = strings(&["-c", "k=v"]);
        assert_eq!(Plan::of(Agent::Codex, "/b/codex", &untagged, None, 5), None);
    }

    #[test]
    fn a_codex_plan_finds_or_names_its_session() {
        let fresh = strings(&[
            "--dangerously-bypass-hook-trust",
            "-c",
            "hooks.Stop=[x]",
            "--model",
            "gpt",
            "--",
            "# Cook brief",
        ]);
        let plan = Plan::of(Agent::Codex, "/b/codex", &fresh, Some("# Cook brief"), 42)
            .unwrap_or_else(|| unreachable!("a plan"));
        assert_eq!(
            plan.session,
            SessionOf::CodexTagged {
                tag: "# Cook brief".into(),
                since: 42
            }
        );
        assert_eq!(
            plan.command(U),
            strings(&[
                "/b/codex",
                "resume",
                U,
                "--dangerously-bypass-hook-trust",
                "-c",
                "hooks.Stop=[x]",
                "--model",
                "gpt"
            ])
        );
        let resumed = strings(&[
            "--dangerously-bypass-hook-trust",
            "resume",
            U,
            "--model",
            "m",
        ]);
        let plan = Plan::of(Agent::Codex, "/b/codex", &resumed, Some("t"), 1);
        assert_eq!(
            plan.map(|p| p.session),
            Some(SessionOf::Known { id: U.into() })
        );
    }

    #[test]
    fn the_tag_is_the_briefs_first_line_cut_on_a_character() {
        assert_eq!(
            brief_tag("\n  # Cook brief: acme/shop\nmore").as_deref(),
            Some("# Cook brief: acme/shop")
        );
        assert_eq!(brief_tag("   \n\n"), None);
        let long = "é".repeat(150);
        let tag = brief_tag(&long).unwrap_or_default();
        assert_eq!(tag.len(), 200);
        assert!(long.starts_with(&tag));
    }

    #[test]
    fn the_rules_name_the_programs_flags_dirs_and_kept_variables() {
        let rules = trust_rules(
            &[
                rule_for(
                    Agent::Claude,
                    "/u/.local/bin/claude",
                    &["--settings", "{\"a\":1}"],
                ),
                rule_for(
                    Agent::Codex,
                    "/u/.local/bin/codex",
                    &["--dangerously-bypass-hook-trust", "-c", "hooks.Stop=[]"],
                ),
            ],
            &["/u/.kitchn-rex/worktrees".into(), "/u/dev/shop".into()],
        );
        let expected = format!(
            "{BEGIN}
-- Written by `kitchn setup --rex-resume`. Lets Rex start kitchn's agents
-- again after it restarts. Remove this block to stop that.
rex.set(\"resume.trust.kitchn-claude\", {{
  command = {{ \"/u/.local/bin/claude\", \"--resume\", rex.match.uuid, \"--settings\", \"{{\\\"a\\\":1}}\" }},
  flags = {{
    [\"--settings\"] = {{ \"drop\", values = 1 }},
    [\"--model\"] = {{ \"keep\", values = 1 }},
    [\"--session-id\"] = {{ \"drop\", values = 1 }},
    [\"--name\"] = {{ \"drop\", values = 1 }},
    [\"--resume\"] = {{ \"drop\", values = 1 }},
  }},
  dir = {{ \"/u/.kitchn-rex/worktrees\", \"/u/dev/shop\" }},
}})
{claude_env}rex.set(\"resume.trust.kitchn-codex\", {{
  command = {{ \"/u/.local/bin/codex\", \"resume\", rex.match.uuid, \"--dangerously-bypass-hook-trust\", \"-c\", \"hooks.Stop=[]\" }},
  flags = {{
    [\"--dangerously-bypass-hook-trust\"] = \"drop\",
    [\"-c\"] = {{ \"drop\", values = 1 }},
    [\"--model\"] = {{ \"keep\", values = 1 }},
  }},
  dir = {{ \"/u/.kitchn-rex/worktrees\", \"/u/dev/shop\" }},
}})
{codex_env}rex.set(\"resume.trust.claude.flags.--settings\", \"refuse\")
{END}
",
            claude_env = env_lines("kitchn-claude"),
            codex_env = env_lines("kitchn-codex"),
        );
        assert_eq!(rules, expected);
    }

    fn rule_for(agent: Agent, bin: &str, fixed: &[&str]) -> RuleFor {
        RuleFor {
            agent,
            bin: bin.into(),
            fixed: strings(fixed).into_iter().map(RuleWord::Is).collect(),
        }
    }

    #[test]
    fn kitchns_record_starts_with_its_rules_command() {
        // What Rex matches: the record's command must start with the rule's
        // command, the fixed arguments included, for each way kitchn starts
        // an agent (a new Claude, a reopened one, a new and a resumed Codex).
        for (agent, args) in [
            (
                Agent::Claude,
                strings(&["--session-id", U, "--name", "n", "--model", "m"]),
            ),
            (Agent::Claude, strings(&["--resume", U, "--model", "m"])),
            (Agent::Codex, strings(&["--model", "m"])),
            (Agent::Codex, strings(&["resume", U])),
        ] {
            for cap in [1, 3, kitchn_core::MAX_SUBAGENT_CAP] {
                let rest = after_rule(agent, cap, args.clone())
                    .unwrap_or_else(|| unreachable!("{agent}: cap {cap} is not in the rule"));
                // What follows is only flags the rule knows: Codex's no
                // update check (a `-c`, which a resume drops) and the model.
                let rest = match agent {
                    Agent::Claude => &rest[..],
                    Agent::Codex => rest
                        .strip_prefix(&strings(&["-c", "check_for_update_on_startup=false"])[..])
                        .unwrap_or_else(|| unreachable!("no update flag: {rest:?}")),
                };
                assert!(
                    rest.is_empty() || rest == ["--model", "m"],
                    "{agent}: {rest:?}"
                );
            }
        }
    }

    #[test]
    fn a_codex_with_a_cap_kitchn_never_sets_is_not_in_its_rule() {
        for cap in [0, kitchn_core::MAX_SUBAGENT_CAP + 1] {
            assert_eq!(
                after_rule(Agent::Codex, cap, strings(&["resume", U])),
                None,
                "{cap}"
            );
        }
    }

    /// The arguments kitchn's record of an `agent` started with `cap` and
    /// `args` has after its rule's command; `None` when the record does not
    /// start with that command, so Rex does not trust it.
    fn after_rule(agent: Agent, cap: u8, args: Vec<String>) -> Option<Vec<String>> {
        let args = crate::launch::agent_args(agent, cap, args);
        let plan = Plan::of(agent, "/b/agent", &args, Some("tag"), 0)
            .unwrap_or_else(|| unreachable!("{agent}: no plan"));
        let mut command = plan.command(U).into_iter();
        let start = std::iter::once("/b/agent")
            .chain(resume_words(agent).iter().copied())
            .chain([U])
            .map(|w| RuleWord::Is(w.to_owned()));
        for word in start.chain(crate::launch::rule_args(agent)) {
            let arg = command.next()?;
            let taken = match word {
                RuleWord::Is(w) => w == arg,
                RuleWord::OneOf(words) => words.contains(&arg),
            };
            if !taken {
                return None;
            }
        }
        Some(command.collect())
    }

    #[test]
    fn an_older_block_brings_no_agent_back_without_its_account() {
        let rules = trust_rules(&[rule_for(Agent::Claude, "/b/claude", &[])], &["/w".into()]);
        assert!(!outdated(&rules, Agent::Claude));
        // No rule for it: Rex brings none back.
        assert!(!outdated(&rules, Agent::Codex));
        assert!(!outdated("", Agent::Claude));
        let line = "rex.set(\"resume.trust.kitchn-claude.env.GH_CONFIG_DIR\", \"keep\")\n";
        let older = rules.replace(line, "");
        assert_ne!(older, rules);
        assert!(outdated(&older, Agent::Claude));
        // The owner's own line outside kitchn's block does not count.
        assert!(outdated(&format!("{older}{line}"), Agent::Claude));
    }

    #[test]
    fn a_restored_agent_keeps_its_account_and_identity_and_commits_unsigned() {
        let account = [crate::account::CONFIG_DIR];
        // Without it, a restored worker would sign.
        let unsigned = [crate::identity::UNSIGNED.0];
        let who = [
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
        ];
        for var in crate::account::TOKEN_VARS
            .iter()
            .chain(&account)
            .chain(&unsigned)
            .chain(&who)
        {
            assert!(KEPT_ENV.contains(var), "{var}");
        }
        // The account's four settings and all that signing sets.
        let signing: kitchn_core::Signing = "ssh:key::ssh-ed25519 AAAA"
            .parse()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let most = crate::signing::git_settings(&signing).len() + 4;
        for n in 0..most {
            for part in ["KEY", "VALUE"] {
                let var = format!("GIT_CONFIG_{part}_{n}");
                assert!(KEPT_ENV.contains(&var.as_str()), "{var}");
            }
        }
    }

    fn env_lines(rule: &str) -> String {
        KEPT_ENV.iter().fold(String::new(), |mut acc, v| {
            let _ = writeln!(acc, "rex.set(\"resume.trust.{rule}.env.{v}\", \"keep\")");
            acc
        })
    }

    #[test]
    fn a_path_with_quotes_is_quoted_for_lua() {
        let rules = trust_rules(
            &[rule_for(Agent::Claude, "/a \"b\"\\c", &[])],
            &["/w".into()],
        );
        assert!(
            rules.contains(r#"command = { "/a \"b\"\\c", "--resume", rex.match.uuid },"#),
            "{rules}"
        );
        assert!(
            !rules.contains("kitchn-codex"),
            "only the agents asked: {rules}"
        );
    }

    #[test]
    fn every_flag_kitchn_starts_an_agent_with_is_in_its_rule() {
        let claude = crate::launch::agent_args(
            Agent::Claude,
            3,
            strings(&["--session-id", U, "--name", "n", "--model", "m"]),
        );
        let codex =
            crate::launch::agent_args(Agent::Codex, 3, strings(&["resume", U, "--model", "m"]));
        for (agent, args) in [(Agent::Claude, claude), (Agent::Codex, codex)] {
            for a in args.iter().filter(|a| a.starts_with('-')) {
                assert!(
                    flags_of(agent).iter().any(|(f, _)| f == a),
                    "{agent}: {a} is not in its rule"
                );
            }
            // Only the resume words are left as plain words.
            assert!(
                plain_words(agent, &args)
                    .iter()
                    .all(|w| w == "resume" || w == U)
            );
        }
    }

    #[test]
    fn the_block_is_appended_once_then_replaced_in_place() {
        let rules = format!("{BEGIN}\nnew\n{END}\n");
        assert_eq!(with_rules("", &rules), rules);
        let mine = "rex.set(\"x\", 1)\n";
        let added = with_rules(mine, &rules);
        assert_eq!(added, format!("{mine}\n{rules}"));
        assert_eq!(with_rules("a", &rules), format!("a\n\n{rules}"));
        let old = format!("{mine}{BEGIN}\nold\n{END}\n-- after\n");
        assert_eq!(
            with_rules(&old, &rules),
            format!("{mine}{BEGIN}\nnew\n{END}\n-- after\n")
        );
        // The same rules again change nothing.
        assert_eq!(with_rules(&added, &rules), added);
    }

    #[test]
    fn the_diff_shows_only_the_changed_lines() {
        let d = diff(Path::new("/c/init.lua"), "a\nb\n", "a\nb\n\nx\ny\n");
        assert_eq!(
            d,
            "--- /c/init.lua\n+++ /c/init.lua (with kitchn's rules)\n@@ -3,0 +3,3 @@\n+\n+x\n+y\n"
        );
        let d = diff(Path::new("/i"), "a\nold\nz\n", "a\nnew\nz\n");
        assert!(d.ends_with("@@ -2,1 +2,1 @@\n-old\n+new\n"), "{d}");
        let same = diff(Path::new("/i"), "a\n", "a\n");
        assert!(same.ends_with("@@ -2,0 +2,0 @@\n"), "{same}");
    }

    #[test]
    fn a_saved_plan_is_found_by_its_session_only() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let plan = Plan::of(
            Agent::Claude,
            "/b/claude",
            &strings(&["--session-id", U]),
            None,
            1,
        )
        .unwrap_or_else(|| unreachable!("a plan"));
        save_plan(&home, &plan).unwrap_or_else(|e| unreachable!("{e}"));
        let path = plan_path(&home, U).unwrap_or_else(|| unreachable!("a path"));
        let read: Plan = serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_default())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read, plan);
        assert_eq!(
            plan_path(&home, "../../etc/x"),
            None,
            "only a UUID names a file"
        );
    }
}
