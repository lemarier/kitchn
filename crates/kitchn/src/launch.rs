//! Starting agents in Rex tabs and panes.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use kitchn_core::{Agent, Home, Launch, Pane, Place, RexCli, RunId, RunRole, TaskId, TaskMeta};

use crate::resume::{Plan, RuleWord};

/// The agent's program: `KR_CLAUDE_BIN` / `KR_CODEX_BIN`, else the first on
/// `PATH`. Tabs start from Rex's login environment, whose `PATH` can find
/// another install, so agents are launched by absolute path.
pub fn agent_bin(agent: Agent) -> Result<String> {
    let var = match agent {
        Agent::Claude => "KR_CLAUDE_BIN",
        Agent::Codex => "KR_CODEX_BIN",
    };
    if let Some(bin) = std::env::var(var).ok().filter(|v| !v.is_empty()) {
        return Ok(bin);
    }
    std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join(agent.as_str()))
                .find(|p| p.is_file())
        })
        .map(|p| p.display().to_string())
        .with_context(|| format!("{agent} not found on PATH (or set {var})"))
}

/// This program, by absolute path, for briefs and background calls.
pub fn kitchn_exe() -> String {
    std::env::current_exe().map_or_else(|_| "kitchn".into(), |p| p.display().to_string())
}

/// `script` with a first line setting `KITCHN_SELF` to `exe`. kitchn's Lua
/// scripts call `KITCHN_BIN` when set, else `KITCHN_SELF`, else `kitchn` on
/// `PATH`, so they run the binary that wrote them wherever it is installed.
pub fn with_kitchn_self(script: &str, exe: &str) -> String {
    format!("local KITCHN_SELF = {}\n{script}", lua_string(exe))
}

/// `s` as a double-quoted Lua string literal. Bytes outside printable ASCII
/// become decimal escapes, so any path survives byte for byte.
fn lua_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for b in s.bytes() {
        match b {
            b'"' | b'\\' => {
                out.push('\\');
                out.push(char::from(b));
            }
            0x20..=0x7e => out.push(char::from(b)),
            0..=0x1f | 0x7f..=0xff => {
                out.push('\\');
                for digit in [b / 100, b / 10 % 10, b % 10] {
                    out.push(char::from(b'0' + digit));
                }
            }
        }
    }
    out.push('"');
    out
}

/// git settings as `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>` and
/// `GIT_CONFIG_VALUE_<n>`; nothing for none.
pub fn git_config_env(settings: &[(String, String)]) -> Vec<(String, String)> {
    if settings.is_empty() {
        return Vec::new();
    }
    let mut env = vec![("GIT_CONFIG_COUNT".to_owned(), settings.len().to_string())];
    for (n, (k, v)) in settings.iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{n}"), k.clone()));
        env.push((format!("GIT_CONFIG_VALUE_{n}"), v.clone()));
    }
    env
}

/// Whose tab it is: gh rules differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    /// The project's sous-chef.
    SousChef,
    /// Its board, which is kitchn's own: it opens whatever the account's
    /// login is, as that is where the owner reads what is wrong.
    Board,
    /// Any worker (cook, inspector, commis, …).
    Worker,
}

/// Environment for a tab whose gh must have no account: an empty gh
/// settings folder, and no token from the environment.
fn no_gh_env(home: &Home) -> Vec<(String, String)> {
    let dir = home.root().join("gh").join("none");
    if let Err(e) = kitchn_core::private::create_dir_all(&dir) {
        eprintln!("kitchn: creating {}: {e}", dir.display());
    }
    let mut env = crate::account::blank_tokens();
    env.push((
        crate::account::CONFIG_DIR.to_owned(),
        dir.display().to_string(),
    ));
    env
}

/// Environment a worker's tab gets: its task, kitchn's home, gh as its
/// record's account when the project allows workers it (`workersGh`), git
/// committing as the project's identity, and build limits.
///
/// # Errors
/// When its account is not named, or not signed in ([`gh_of`]).
pub fn tab_env(home: &Home, task_id: &str, cwd: &Path) -> Result<Vec<(String, String)>> {
    env_for_tab(home, Tab::Worker, task_id, cwd)
}

/// [`tab_env`] for a board's tab, which opens even without a login.
///
/// # Errors
/// When the settings cannot be read.
pub fn board_tab_env(home: &Home, task_id: &str, cwd: &Path) -> Result<Vec<(String, String)>> {
    env_for_tab(home, Tab::Board, task_id, cwd)
}

/// Environment for a pane that only shows kitchn's records: no task of its
/// own, so it is never taken for the worker it stands beside, and no GitHub
/// account.
pub fn view_env(home: &Home) -> Vec<(String, String)> {
    let mut env = no_gh_env(home);
    env.push(("KR_HOME".to_owned(), home.root().display().to_string()));
    env
}

/// The environment for `w`'s tab: the sous-chef's when it runs as the
/// sous-chef, else a worker's.
fn worker_env(home: &Home, w: &Worker, cwd: &Path) -> Result<Vec<(String, String)>> {
    let tab = if w.role == RunRole::SousChef {
        Tab::SousChef
    } else {
        Tab::Worker
    };
    env_for_tab(home, tab, w.task_id(), cwd)
}

/// What a tab's record says of its account and where its work is hosted.
struct Hosted {
    /// The account it was started with; none in a record made before.
    account: Option<String>,
    /// What the record keeps as its `repo`.
    repo: Option<String>,
}

fn hosted(home: &Home, tab: Tab, project: &str, task_id: &str) -> Result<Hosted> {
    match tab {
        Tab::SousChef | Tab::Board => {
            let meta = crate::sous::Sous::new(home, project).meta();
            Ok(Hosted {
                account: meta.as_ref().and_then(|m| m.github_account.clone()),
                repo: meta.map(|m| m.repo).filter(|r| !r.is_empty()),
            })
        }
        Tab::Worker => {
            let id = TaskId::new(task_id)?;
            if !home.task_dir(&id).join("meta.json").is_file() {
                return Ok(Hosted {
                    account: None,
                    repo: None,
                });
            }
            let meta = home.load(&id)?;
            Ok(Hosted {
                account: meta.extra_str(crate::account::RECORDED),
                repo: Some(meta.repo),
            })
        }
    }
}

/// The gh of `tab`, checked before its agent starts: its record's account,
/// else (a record that names none yet) its project's. `None`: a gh with no
/// account, for workers a project gives none, and for work that is not on
/// GitHub, which no GitHub account stands in for.
///
/// # Errors
/// When the work is on GitHub and no account is named, or the account is
/// not signed in as itself.
fn gh_of(home: &Home, tab: Tab, task_id: &str, cwd: &Path) -> Result<Option<crate::account::Gh>> {
    let project = crate::workspace::project_of(home, cwd);
    let hosted = hosted(home, tab, &project, task_id)?;
    gh_as(home, tab, &project, cwd, hosted)
}

fn gh_as(
    home: &Home,
    tab: Tab,
    project: &str,
    cwd: &Path,
    Hosted { account, repo }: Hosted,
) -> Result<Option<crate::account::Gh>> {
    use crate::account::{Gh, Named};
    use crate::code_host::CodeHost;
    let config = kitchn_core::Config::load(home)?.for_project(project);
    if tab == Tab::Worker && config.workers_gh == kitchn_core::WorkersGh::None {
        return Ok(None);
    }
    let host = match repo.as_deref() {
        Some(r) if r.starts_with(crate::workspace::PREFIX) => workspace_host(cwd),
        Some(r) => CodeHost::from_repo(r, Gh::nobody()),
        None => CodeHost::detect(cwd, Gh::nobody()),
    };
    let named = account.or(config.gh_user);
    let gh = match (&host, named) {
        (CodeHost::GitLab { .. } | CodeHost::Azure(_), _) | (CodeHost::Local { .. }, None) => {
            return Ok(None);
        }
        (CodeHost::GitHub { .. } | CodeHost::Local { .. }, Some(login)) => {
            Gh::named(Named::new(home, &login)?)
        }
        (CodeHost::GitHub { .. }, None) => crate::account::gh_for(home, project)?,
    };
    // A board, or work with no code host, goes on without an account.
    let optional = tab == Tab::Board || matches!(host, CodeHost::Local { .. });
    match gh.check_start() {
        Ok(()) => Ok(Some(gh)),
        Err(_) if optional => Ok(None),
        Err(e) => Err(e),
    }
}

/// Where a workspace's repositories are: on GitHub when any is.
fn workspace_host(root: &Path) -> crate::code_host::CodeHost {
    use crate::code_host::CodeHost;
    let mut hosts: Vec<CodeHost> = crate::workspace::members(root)
        .iter()
        .map(|m| CodeHost::detect(m, crate::account::Gh::nobody()))
        .collect();
    let at = hosts
        .iter()
        .position(|h| matches!(h, CodeHost::GitHub { .. }))
        .unwrap_or(0);
    if hosts.is_empty() {
        return CodeHost::Local {
            name: String::new(),
        };
    }
    hosts.swap_remove(at)
}

/// Checks that `task`'s agent could start with its account, before anything
/// of it is made, closed or locked.
///
/// # Errors
/// As a tab's environment: no account named, or not signed in.
pub fn check_account(home: &Home, task: &TaskMeta) -> Result<()> {
    let cwd = task.worktree.as_deref().unwrap_or(&task.root);
    gh_of(home, Tab::Worker, task.id.as_str(), cwd).map(drop)
}

/// Has this process's gh calls use the account of `task`'s project, checked
/// for an agent that will read the task's work.
///
/// # Errors
/// As [`check_account`]'s.
pub fn use_checked(home: &Home, task: &TaskMeta) -> Result<()> {
    let project = crate::workspace::project_of(home, &task.root);
    crate::account::use_project(home, &project)?;
    check_new(home, &project, &task.repo)
}

/// [`check_account`] for the sous-chef of the project at `root`, hosted at
/// `repo`, whose record names `account`.
///
/// # Errors
/// As [`check_account`]'s.
pub fn check_sous(
    home: &Home,
    project: &str,
    root: &Path,
    repo: &str,
    account: Option<String>,
) -> Result<()> {
    let hosted = Hosted {
        account,
        repo: Some(repo.to_owned()),
    };
    gh_as(home, Tab::SousChef, project, root, hosted).map(drop)
}

/// [`check_account`] for a task of `project` on `repo` that has no record
/// yet.
///
/// # Errors
/// As [`check_account`]'s.
pub fn check_new(home: &Home, project: &str, repo: &str) -> Result<()> {
    let workers = kitchn_core::Config::load(home)?
        .for_project(project)
        .workers_gh;
    if workers == kitchn_core::WorkersGh::None || !crate::github_status::on_github(repo) {
        return Ok(());
    }
    crate::account::gh_for(home, project)?.check_start()
}

fn env_for_tab(home: &Home, tab: Tab, task_id: &str, cwd: &Path) -> Result<Vec<(String, String)>> {
    let mut env = vec![
        ("KR_TASK".to_owned(), task_id.to_owned()),
        ("KR_HOME".to_owned(), home.root().display().to_string()),
        (NO_CLAUDE_UPDATE.0.to_owned(), NO_CLAUDE_UPDATE.1.to_owned()),
    ];
    let mut config = Vec::new();
    if let Some(gh) = gh_of(home, tab, task_id, cwd)? {
        let (e, c) = gh.tab_env()?;
        env.extend(e);
        config.extend(c);
    } else {
        env.extend(no_gh_env(home));
    }
    let git = crate::identity::tab_env(home, cwd);
    env.extend(git.env);
    config.extend(git.config);
    env.extend(git_config_env(&config));
    match tab {
        Tab::Worker => {
            let (name, value) = crate::identity::UNSIGNED;
            env.push((name.to_owned(), value.to_owned()));
        }
        // They make no commits; what kitchn makes from their tabs is signed.
        Tab::SousChef | Tab::Board => {}
    }

    // lean debug (settings, or KR_LEAN_DEBUG=1): line tables instead of full debug info, the bulk of a dev
    // target/. Opt-in: a profile different from the main checkout's makes Cargo
    // rebuild every dependency, which undoes git-cow's warm start.
    let config = kitchn_core::Config::load(home).unwrap_or_default();
    // Several agents build and test at once: cap each one's share of the cores.
    let cores = std::thread::available_parallelism()
        .ok()
        .and_then(|n| u16::try_from(n.get()).ok())
        .unwrap_or(8);
    env.push(("CARGO_BUILD_JOBS".into(), config.jobs(cores).to_string()));
    env.push((
        "RUST_TEST_THREADS".into(),
        config.threads(cores).to_string(),
    ));
    let lean = config.lean_debug;
    if cwd.join("Cargo.toml").is_file() && lean {
        env.push(("CARGO_PROFILE_DEV_DEBUG".into(), "line-tables-only".into()));
        env.push(("CARGO_PROFILE_TEST_DEBUG".into(), "line-tables-only".into()));
    }
    Ok(env)
}

/// A new tab in the repository's session, or a new session named after it.
pub fn repo_place(rex: &RexCli, repo_name: &str) -> Result<Place> {
    Ok(match rex.session_by_label(repo_name)? {
        Some(session) => Place::Tab { session },
        None => Place::NewSession {
            name: repo_name.to_owned(),
        },
    })
}

/// A tab's label: what runs, then the first words of what it is about, as
/// `cook: apply the HAS` or `research: why do builds`. The agent is not in
/// it: Rex shows the agent's icon, and the pane names it.
#[must_use]
pub fn tab_label(what: &str, about: &str) -> String {
    let words: Vec<&str> = about.split_whitespace().take(4).collect();
    if words.is_empty() {
        return what.to_owned();
    }
    format!("{what}: {}", words.join(" "))
}

/// macOS's tool to run a program at a lower priority.
const TASKPOLICY: &str = "/usr/sbin/taskpolicy";

/// The command a tab runs: kitchn's launcher (`kitchn tab-exec`), which puts
/// the user's `PATH` back and becomes the program, at "utility" priority
/// where macOS has it, so agents' builds and tests yield to the apps you are
/// using (children inherit it).
pub fn tab_command(program: &str, args: &[String]) -> Vec<String> {
    launcher(program, args, None)
}

/// [`tab_command`] for an agent: with `plan`, the launcher also reports how
/// Rex can resume the agent after a Rex restart ([`crate::resume`]).
pub fn agent_command(program: &str, args: &[String], plan: Option<&Plan>) -> Vec<String> {
    launcher(program, args, plan)
}

fn launcher(program: &str, args: &[String], plan: Option<&Plan>) -> Vec<String> {
    let mut cmd: Vec<String> = if Path::new(TASKPOLICY).is_file() {
        vec![TASKPOLICY.into(), "-c".into(), "utility".into()]
    } else {
        Vec::new()
    };
    cmd.extend([kitchn_exe(), "tab-exec".into()]);
    // Rex starts tabs from its login environment, whose PATH can find other
    // installs: the launcher puts this one before it.
    if let Some(path) = crate::repo::tab_path() {
        cmd.extend(["--path".into(), path]);
    }
    if let Some(json) = plan.and_then(|p| serde_json::to_string(p).ok()) {
        cmd.extend(["--resume".into(), json]);
    }
    cmd.push("--".into());
    cmd.push(program.to_owned());
    cmd.extend(args.iter().cloned());
    cmd
}

/// `args` for a Claude Code that starts a session of its own: given a new
/// `--session-id` when they name none, so kitchn knows which session Rex
/// brings back. One that continues its last session (`--continue`) is left
/// as it is.
#[must_use]
pub fn with_session(agent: Agent, mut args: Vec<String>) -> Vec<String> {
    let named = args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| matches!(a.as_str(), "--resume" | "--session-id" | "--continue"));
    if agent == Agent::Claude && !named {
        args.splice(
            0..0,
            ["--session-id".to_owned(), uuid::Uuid::new_v4().to_string()],
        );
    }
    args
}

/// The resume plan of `agent` at `bin` started with `args` (kitchn's flags
/// first; the brief after `--`), saved for its hooks when it is Claude's.
/// `None` when kitchn cannot know its session. Saving is best effort: the
/// agent starts and is reported either way, only a resumed one's hooks
/// cannot report it again.
pub fn resume_plan(home: &Home, agent: Agent, bin: &str, args: &[String]) -> Option<Plan> {
    let brief = args
        .iter()
        .skip_while(|a| *a != "--")
        .nth(1)
        .map(String::as_str)
        .or_else(|| match agent {
            // Codex reads a brief without `--` as its prompt too.
            Agent::Codex => args.last().map(String::as_str),
            Agent::Claude => None,
        });
    let tag = brief.and_then(crate::resume::brief_tag);
    let plan = Plan::of(agent, bin, args, tag.as_deref(), crate::sous::unix_now())?;
    if let Err(e) = crate::resume::save_plan(home, &plan) {
        eprintln!("kitchn: the agent's resume plan is not saved: {e:#}");
    }
    Some(plan)
}

/// Opens an interactive agent with its brief as the first message.
pub struct Interactive<'a> {
    /// Tab or pane label.
    pub title: String,
    /// Working directory.
    pub cwd: &'a Path,
    /// The run: its task (`KR_TASK`), role, agent and model.
    pub worker: Worker,
    /// Extra agent arguments, such as a session to resume.
    pub args: Vec<String>,
    /// The brief.
    pub prompt: String,
    /// Where it opens.
    pub place: Place,
}

/// Plugins off in kitchn's Claude tabs, whatever the owner's settings: each
/// adds suggestions to every turn. `next-steps` draws a "next: 1 … 0:
/// dismiss" menu under each reply and asks the model for it, and a key
/// puts its line in the prompt as if typed.
pub const QUIET_PLUGINS: &[&str] = &["next-steps@claude-community"];

/// Claude Code settings for kitchn's tabs, as JSON:
/// - no prompt suggestions (ghost text a key or a click accepts), no spinner
///   tips, no recap after time away, and the plugins in [`QUIET_PLUGINS`]
///   off: nobody reads them in an agent's tab (the board and feed say what
///   is next), and an accepted suggestion sends text nobody wrote;
/// - hooks that log every command the agent launches and when it ends
///   (`kitchn hook`), so kitchn knows what a task runs, and one at the end
///   of each turn, so kitchn knows it is idle and what it said last, and
///   one at the start of each turn, so a message typed before it counts as
///   read, and two for each subagent's start and end, so kitchn counts the
///   helpers at work (their commands come through pre and post too);
/// - a status line (`kitchn statusline`) that saves Claude's rate limits for
///   the board and prints the user's own status line.
#[must_use]
pub fn claude_settings(kitchn: &str) -> String {
    let mut settings = quiet_settings();
    let hook = |phase: &str| {
        serde_json::json!([{ "hooks": [{
            "type": "command",
            "command": hook_command(kitchn, phase),
            "timeout": 5
        }]}])
    };
    settings.insert(
        "hooks".into(),
        serde_json::json!({
            // Says which pane is the agent's as soon as it starts.
            "SessionStart": hook("start"),
            "PreToolUse": hook("pre"),
            "PostToolUse": hook("post"),
            "Stop": hook("stop"),
            "UserPromptSubmit": hook("prompt"),
            "SubagentStart": hook("subagent-start"),
            "SubagentStop": hook("subagent-stop")
        }),
    );
    settings.insert(
        "statusLine".into(),
        serde_json::json!({
            "type": "command",
            "command": format!("'{}' statusline", kitchn.replace('\'', r"'\''")),
            "padding": 0
        }),
    );
    serde_json::Value::Object(settings).to_string()
}

/// The settings that keep any Claude run kitchn starts free of suggestions:
/// no prompt suggestions, spinner tips or recaps, and [`QUIET_PLUGINS`] off.
/// Headless runs (`claude -p`) take these alone: they have no tab for hooks
/// or a status line.
#[must_use]
pub fn quiet_settings() -> serde_json::Map<String, serde_json::Value> {
    let plugins: serde_json::Map<_, _> = QUIET_PLUGINS
        .iter()
        .map(|p| ((*p).to_owned(), serde_json::Value::Bool(false)))
        .collect();
    serde_json::Map::from_iter([
        ("promptSuggestionEnabled".to_owned(), false.into()),
        ("spinnerTipsEnabled".to_owned(), false.into()),
        ("awaySummaryEnabled".to_owned(), false.into()),
        ("enabledPlugins".to_owned(), plugins.into()),
    ])
}

/// The hook command for `phase`, quoted for a POSIX shell.
fn hook_command(kitchn: &str, phase: &str) -> String {
    format!("'{}' hook {phase}", kitchn.replace('\'', r"'\''"))
}

/// Codex flags that add kitchn's hooks for one run. Codex runs only hooks
/// the user trusted, so the run skips that check: the hooks are kitchn's own
/// and the user's own `~/.codex` hooks are trusted already.
#[must_use]
pub fn codex_hook_args(kitchn: &str) -> Vec<String> {
    let toml = |phase: &str| {
        let cmd = hook_command(kitchn, phase)
            .replace('\\', r"\\")
            .replace('"', "\\\"");
        format!(r#"[{{hooks=[{{type="command",command="{cmd}",timeout=5}}]}}]"#)
    };
    vec![
        "--dangerously-bypass-hook-trust".to_owned(),
        // Marks a new process in the run log: subagents of an earlier one
        // are gone, whether or not they said so.
        "-c".to_owned(),
        format!("hooks.SessionStart={}", toml("start")),
        "-c".to_owned(),
        format!("hooks.PreToolUse={}", toml("pre")),
        "-c".to_owned(),
        format!("hooks.PostToolUse={}", toml("post")),
        "-c".to_owned(),
        format!("hooks.Stop={}", toml("stop")),
        "-c".to_owned(),
        format!("hooks.UserPromptSubmit={}", toml("prompt")),
        "-c".to_owned(),
        format!("hooks.SubagentStart={}", toml("subagent-start")),
        "-c".to_owned(),
        format!("hooks.SubagentStop={}", toml("subagent-stop")),
    ]
}

/// The variable Claude Code reads for how many subagents may run at once.
pub const CLAUDE_SUBAGENT_CAP: &str = "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS";

/// The Codex setting for how many subagents may run at once.
const CODEX_SUBAGENT_CAP: &str = "agents.max_concurrent_threads_per_session";

/// The environment that caps an agent's subagents at `cap` at once. Set for
/// both agents: a Codex run that falls back to Claude keeps it.
#[must_use]
pub fn subagent_env(cap: u8) -> (String, String) {
    (CLAUDE_SUBAGENT_CAP.to_owned(), cap.to_string())
}

/// Codex's flags that cap its subagents at `cap` at once.
#[must_use]
pub fn codex_cap_args(cap: u8) -> Vec<String> {
    vec!["-c".to_owned(), codex_cap_setting(cap)]
}

/// Codex's setting that caps its subagents at `cap` at once.
fn codex_cap_setting(cap: u8) -> String {
    format!("{CODEX_SUBAGENT_CAP}={cap}")
}

/// The environment that keeps Claude Code from updating itself: its notice
/// would cover the prompt kitchn types at.
const NO_CLAUDE_UPDATE: (&str, &str) = ("DISABLE_AUTOUPDATER", "1");

/// Codex's flags that keep it from offering an update as it starts, a menu
/// over its prompt.
fn codex_no_update_args() -> [String; 2] {
    [
        "-c".to_owned(),
        "check_for_update_on_startup=false".to_owned(),
    ]
}

/// How many subagents a run as `role` in `cwd` may have at once: its
/// station's cap in the project's settings, else kitchn's default.
#[must_use]
pub fn subagent_cap(home: &Home, cwd: &Path, role: RunRole) -> u8 {
    project_config(home, cwd).map_or(kitchn_core::DEFAULT_SUBAGENT_CAP, |c| {
        c.subagent_cap(role.post())
    })
}

/// The arguments kitchn starts every `agent` with: Claude's settings (quiet
/// tab, hooks), or Codex's hooks. Rex's resume rules pin them word for word
/// ([`rule_args`]).
#[must_use]
fn fixed_args(agent: Agent) -> Vec<String> {
    match agent {
        Agent::Claude => vec!["--settings".to_owned(), claude_settings(&kitchn_exe())],
        Agent::Codex => codex_hook_args(&kitchn_exe()),
    }
}

/// The arguments Rex's resume rule for `agent` takes after the session: the
/// fixed ones and, for Codex, its subagent cap, as any cap a station may
/// have. The rule drops every other `-c` of a Codex, so a cap outside its
/// command would not come back.
#[must_use]
pub fn rule_args(agent: Agent) -> Vec<RuleWord> {
    let cap = match agent {
        Agent::Claude => Vec::new(),
        Agent::Codex => vec![
            RuleWord::Is("-c".to_owned()),
            RuleWord::OneOf(
                (1..=kitchn_core::MAX_SUBAGENT_CAP)
                    .map(codex_cap_setting)
                    .collect(),
            ),
        ],
    };
    fixed_args(agent)
        .into_iter()
        .map(RuleWord::Is)
        .chain(cap)
        .collect()
}

/// `args` with kitchn's agent settings first ([`fixed_args`]), then, for
/// Codex, its subagent cap (Claude's is in the environment,
/// [`subagent_env`]) and no update check. The cap comes right after the fixed
/// part, where the resume rule takes it ([`rule_args`]); the update flag
/// comes last, so the resume rules already in Rex still match.
#[must_use]
pub fn agent_args(agent: Agent, cap: u8, args: Vec<String>) -> Vec<String> {
    let own = match agent {
        Agent::Claude => Vec::new(),
        Agent::Codex => codex_cap_args(cap)
            .into_iter()
            .chain(codex_no_update_args())
            .collect(),
    };
    fixed_args(agent)
        .into_iter()
        .chain(own)
        .chain(args)
        .collect()
}

/// kitchn's settings for the project at `root` (project over global): ask
/// it [`kitchn_core::Config::worker`] for a post's agent and model.
pub fn project_config(home: &Home, root: &Path) -> Result<kitchn_core::Config> {
    let name = crate::workspace::project_of(home, root);
    Ok(kitchn_core::Config::load(home)?.for_project(&name))
}

/// One run kitchn starts, as every launch path builds it: its id in the
/// house's run ledger, who it works as, and the agent and model it runs
/// (see [`kitchn_core::Config::worker`] for a station's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worker {
    /// The run, and through it its task.
    pub run: RunId,
    /// Who it works as.
    pub role: RunRole,
    /// The agent.
    pub agent: Agent,
    /// The model passed as `--model`; `None`: the agent's own default.
    pub model: Option<String>,
    /// For an inspection: the run whose work it inspects.
    pub inspects: Option<RunId>,
}

impl Worker {
    /// A new run of `task`.
    #[must_use]
    pub fn new(task: &TaskId, role: RunRole, agent: Agent, model: Option<String>) -> Self {
        Self {
            run: RunId::fresh(task.clone()),
            role,
            agent,
            model,
            inspects: None,
        }
    }

    /// A new run of `task` at `post`, its agent and model resolved by the
    /// station in `config` (flags first, then the station, then kitchn's
    /// defaults, `fallback` for a post with no default agent).
    #[must_use]
    pub fn at_post(
        config: &kitchn_core::Config,
        post: kitchn_core::Post,
        task: &TaskId,
        flags: (Option<Agent>, Option<String>),
        fallback: Agent,
    ) -> Self {
        let (agent, model) = config.worker(post, flags.0, flags.1, fallback);
        Self::new(task, RunRole::from(post), agent, model)
    }

    /// Its task's id.
    #[must_use]
    pub fn task_id(&self) -> &str {
        self.run.task().as_str()
    }

    /// `--model M`, or nothing.
    #[must_use]
    pub fn model_args(&self) -> Vec<String> {
        model_args(self.model.clone())
    }

    /// How many subagents it may run at once (see [`subagent_cap`]).
    #[must_use]
    pub fn subagent_cap(&self, home: &Home, cwd: &Path) -> u8 {
        subagent_cap(home, cwd, self.role)
    }

    /// The environment of its tab: a worker's ([`tab_env`]), or the
    /// sous-chef's when it runs as one, and its subagent cap.
    ///
    /// # Errors
    /// When its GitHub account is not named or not signed in.
    pub fn env(&self, home: &Home, cwd: &Path) -> Result<Vec<(String, String)>> {
        let mut env = worker_env(home, self, cwd)?;
        env.push(subagent_env(self.subagent_cap(home, cwd)));
        Ok(env)
    }

    /// Notes in the house's run ledger that the run began. Best effort: the
    /// run has started whether or not the ledger takes the line, so a
    /// failure is only reported.
    pub fn note_started(&self, home: &Home) {
        crate::queue::note_started(home, self.run.task());
        let entry = kitchn_core::RunEntry::Started(kitchn_core::RunStarted {
            at: crate::util::now_utc(),
            run: self.run.clone(),
            role: self.role,
            agent: self.agent,
            model: self.model.clone(),
            inspects: self.inspects.clone(),
        });
        if let Err(e) = kitchn_core::record_run(home, &entry) {
            eprintln!("kitchn: run {} is not in the run ledger: {e:#}", self.run);
        }
    }
}

/// `--model M` for an agent's command line, or nothing.
#[must_use]
pub fn model_args(model: Option<String>) -> Vec<String> {
    model
        .into_iter()
        .flat_map(|m| ["--model".to_owned(), m])
        .collect()
}

/// The arguments an interactive agent's tab runs it with: a session of its
/// own (Claude), kitchn's agent settings with its subagent `cap`, `args`,
/// the worker's model, and the brief.
fn interactive_args(w: &Worker, cap: u8, args: Vec<String>, prompt: String) -> Vec<String> {
    let mut args = with_session(w.agent, args);
    args.extend(w.model_args());
    let mut args = agent_args(w.agent, cap, args);
    args.push("--".into());
    args.push(prompt);
    args
}

impl Interactive<'_> {
    /// Starts it.
    pub fn open(self, rex: &RexCli, home: &Home) -> Result<Pane> {
        let w = &self.worker;
        let args = interactive_args(w, w.subagent_cap(home, self.cwd), self.args, self.prompt);
        let bin = agent_bin(w.agent)?;
        let env = w.env(home, self.cwd)?;
        let plan = resume_plan(home, w.agent, &bin, &args);
        let spec = Launch {
            title: self.title,
            cwd: self.cwd.to_path_buf(),
            env,
            command: agent_command(&bin, &args, plan.as_ref()),
            place: self.place,
        };
        match rex.open(&spec) {
            Ok(pane) => {
                w.note_started(home);
                Ok(pane)
            }
            Err(e) => {
                let e = anyhow::Error::from(e);
                // Its pane may be running: so may the run.
                if open_unconfirmed(&e) {
                    w.note_started(home);
                }
                Err(e)
            }
        }
    }
}

/// Opens a read-only worker that runs to completion and writes `out`.
pub struct Headless<'a> {
    /// Tab or pane label.
    pub title: String,
    /// The checkout it reads.
    pub cwd: &'a Path,
    /// Its task folder (for `exit.code` and `agent.log`).
    pub task_dir: &'a Path,
    /// The run: its task (`KR_TASK`), role, agent and model.
    pub worker: Worker,
    /// Extra agent arguments.
    pub args: Vec<String>,
    /// The brief.
    pub prompt: String,
    /// Where the final message goes.
    pub out: &'a Path,
    /// Where it opens.
    pub place: Place,
}

/// A previous run's files, moved to `<file>.prev` while a new run starts:
/// put back when it does not start, removed when it does.
#[derive(Debug)]
struct SetAside(Vec<(PathBuf, PathBuf)>);

impl SetAside {
    /// Moves the files that exist; on a failure, puts back those moved.
    fn new(files: &[&Path]) -> Result<Self> {
        let mut moved = Self(Vec::with_capacity(files.len()));
        for file in files.iter().filter(|f| f.exists()) {
            let mut prev = file.as_os_str().to_owned();
            prev.push(".prev");
            let prev = PathBuf::from(prev);
            if let Err(e) = std::fs::rename(file, &prev) {
                moved.restore();
                return Err(e).with_context(|| format!("setting aside {}", file.display()));
            }
            moved.0.push((file.to_path_buf(), prev));
        }
        Ok(moved)
    }

    /// Puts the files back (best effort: each one that can be).
    fn restore(self) {
        for (file, prev) in self.0 {
            let _ = std::fs::rename(prev, file);
        }
    }

    /// Removes the set-aside copies (best effort: a leftover is overwritten next time).
    fn discard(self) {
        for (_, prev) in self.0 {
            let _ = std::fs::remove_file(prev);
        }
    }
}

impl Headless<'_> {
    /// Starts it. A previous run's result, exit code, `agent.used` and the
    /// watcher's settled state would read as this run's, so they go; but only
    /// once the pane has opened, so a run that does not start keeps the last
    /// result.
    pub fn open(self, rex: &RexCli, home: &Home) -> Result<Pane> {
        let w = &self.worker;
        let exit_file = self.task_dir.join("exit.code");
        let bin = agent_bin(w.agent)?;
        let used = self.task_dir.join("agent.used");
        let observed = self.task_dir.join(crate::status::OBSERVED);
        // Refused before anything of an earlier run is touched.
        let env = w.env(home, self.cwd)?;
        let previous = SetAside::new(&[&exit_file, self.out, &used, &observed])?;
        let run = crate::headless::Run {
            agent: w.agent,
            id: Some(w.run.clone()),
            worktree: self.cwd.to_path_buf(),
            out: self.out.to_path_buf(),
            prompt: self.prompt,
            exit_file,
            bin,
            label: self.title.clone(),
            subagent_cap: w.subagent_cap(home, self.cwd),
            budget: project_config(home, self.cwd)
                .ok()
                .and_then(|c| c.headless_budget_usd),
            extra: self.args.into_iter().chain(w.model_args()).collect(),
        };
        let spec = Launch {
            env,
            command: tab_command(&kitchn_exe(), &run.to_args()),
            title: self.title,
            cwd: self.cwd.to_path_buf(),
            place: self.place,
        };
        match rex.open(&spec) {
            Ok(pane) => {
                previous.discard();
                w.note_started(home);
                Ok(pane)
            }
            Err(e) => {
                let e = anyhow::Error::from(e);
                // A pane that may be running writes its own result.
                if open_unconfirmed(&e) {
                    previous.discard();
                    w.note_started(home);
                } else {
                    previous.restore();
                }
                Err(e)
            }
        }
    }
}

/// Whether an open failed without Rex saying whether the pane opened: it ran
/// the open, but named no pane and none was found. Such a pane may be running.
#[must_use]
pub fn open_unconfirmed(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(
            c.downcast_ref::<kitchn_core::Error>(),
            Some(kitchn_core::Error::RexUnconfirmed { .. })
        )
    })
}

/// A task whose open Rex did not confirm: its pane may be running, so its
/// record stays starting and cleanup must leave it open.
#[derive(Debug)]
pub struct MayBeRunning {
    /// The task.
    pub id: kitchn_core::TaskId,
}

impl std::fmt::Display for MayBeRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{id} stays starting: if no pane opened for it, settle it with `kitchn done {id}`",
            id = self.id
        )
    }
}

impl std::error::Error for MayBeRunning {}

/// The error for a task whose pane may be running though its open failed
/// (see [`open_unconfirmed`]): Rex's answer, then what to check.
#[must_use]
pub fn left_starting(e: &anyhow::Error, id: &kitchn_core::TaskId) -> anyhow::Error {
    anyhow::Error::new(MayBeRunning { id: id.clone() }).context(format!("{e:#}"))
}

/// The task a failure left starting with a pane that may run, if any.
#[must_use]
pub fn may_be_running(e: &anyhow::Error) -> Option<&MayBeRunning> {
    e.chain().find_map(|c| c.downcast_ref::<MayBeRunning>())
}

/// Starts a program in the background and forgets it (refreshes, follow-ups).
/// Saves a new task's record under the house lock ([`Home::lock`]), as every
/// launcher does.
pub fn save_locked(home: &Home, meta: &TaskMeta) -> Result<()> {
    let _lock = home.lock()?;
    Ok(home.save(meta)?)
}

/// Saves a launcher's first record of a task in a checkout under the house
/// lock, refusing when the checkout is gone: a dishwash may have moved it
/// between the launcher's checks and this save. A record it replaces (a
/// rerun) keeps its protection: the owner has not decided on it yet.
pub fn save_new_in_worktree(home: &Home, meta: &TaskMeta) -> Result<()> {
    let _lock = home.lock()?;
    if let Some(wt) = meta.worktree.as_deref()
        && !wt.is_dir()
    {
        bail!("its worktree is gone: {}", wt.display());
    }
    let kept = match home.load(&meta.id) {
        Ok(stored) => stored.extra.get(PROTECTED_AT).cloned(),
        Err(kitchn_core::Error::NoTask(_)) => None,
        Err(e) => return Err(e.into()),
    };
    let mut meta = meta.clone();
    if let Some(at) = kept {
        meta.extra.insert(PROTECTED_AT.into(), at);
    }
    Ok(home.save(&meta)?)
}

/// A record's protection from dishwash and clean.
const PROTECTED_AT: &str = "protected_at";

/// [`Home::save_launched`] under the house lock.
pub fn save_launched_locked(home: &Home, meta: &TaskMeta) -> Result<()> {
    let _lock = home.lock()?;
    Ok(home.save_launched(meta)?)
}

pub fn spawn_detached(program: &Path, args: &[&str]) {
    // Best effort: a refresh that does not start only makes a list older.
    let _ = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    #[test]
    fn worker_tabs_cap_build_jobs_by_the_agents_allowed_at_once() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        let jobs = |config: &str| {
            std::fs::write(tmp.path().join("config.json"), config)
                .unwrap_or_else(|e| unreachable!("{e}"));
            ok(tab_env(&home, "acme-i1", tmp.path()))
                .into_iter()
                .find(|(k, _)| k == "CARGO_BUILD_JOBS")
                .map(|(_, v)| v)
        };
        // As many agents as cores: each gets the floor of 2.
        assert_eq!(
            jobs(&format!(r#"{{"maxActiveAgents":{cores}}}"#)).as_deref(),
            Some("2")
        );
        // One agent at a time: it gets every core (at least 2).
        assert_eq!(
            jobs(r#"{"maxActiveAgents":1}"#),
            Some(cores.max(2).to_string())
        );
        // A set buildJobs wins.
        assert_eq!(
            jobs(r#"{"maxActiveAgents":1,"buildJobs":3}"#).as_deref(),
            Some("3")
        );
    }

    #[test]
    fn lua_string_keeps_a_plain_path() {
        assert_eq!(
            lua_string("/Users/dana/.local/bin/kitchn"),
            "\"/Users/dana/.local/bin/kitchn\""
        );
    }

    #[test]
    fn lua_string_escapes_quotes_backslashes_and_other_bytes() {
        assert_eq!(lua_string(r#"/a "b"\c"#), r#""/a \"b\"\\c""#);
        assert_eq!(lua_string("/tab\there\n"), r#""/tab\009here\010""#);
        assert_eq!(lua_string("/é"), r#""/\195\169""#);
        assert_eq!(lua_string(""), "\"\"");
    }

    #[test]
    fn kitchn_self_line_comes_first_and_the_script_is_unchanged() {
        let out = with_kitchn_self("local KITCHN = KITCHN_SELF\n", "/h/.local/bin/kitchn");
        assert_eq!(
            out,
            "local KITCHN_SELF = \"/h/.local/bin/kitchn\"\nlocal KITCHN = KITCHN_SELF\n"
        );
    }

    fn record(wt: Option<PathBuf>) -> TaskMeta {
        TaskMeta {
            id: kitchn_core::TaskId::new("app-research-x").unwrap_or_else(|e| unreachable!("{e}")),
            role: kitchn_core::Role::Commis,
            repo: "o/app".into(),
            root: "/r".into(),
            worktree: wt,
            agent: Agent::Claude,
            window: None,
            block: None,
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            done: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn only_an_open_rex_did_not_confirm_may_be_running() {
        let id = kitchn_core::TaskId::new("app-research-x").unwrap_or_else(|e| unreachable!("{e}"));
        let unconfirmed = anyhow::Error::from(kitchn_core::Error::RexUnconfirmed {
            command: "window new".into(),
            message: "no pane in {}".into(),
            session: "app".into(),
        })
        .context("opening research");
        assert!(open_unconfirmed(&unconfirmed));
        let refused = anyhow::Error::from(kitchn_core::Error::Rex {
            command: "window new".into(),
            message: "failed".into(),
        });
        assert!(!open_unconfirmed(&refused));
        assert!(!open_unconfirmed(&anyhow::anyhow!(
            "claude not found on PATH"
        )));

        let left = left_starting(&unconfirmed, &id);
        assert_eq!(may_be_running(&left).map(|m| &m.id), Some(&id));
        assert!(may_be_running(&refused).is_none());
        assert!(format!("{left:#}").contains("kitchn done app-research-x"));
    }

    #[test]
    fn a_first_record_is_saved_while_its_checkout_exists() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let m = record(Some(tmp.path().to_path_buf()));
        assert!(save_new_in_worktree(&home, &m).is_ok());
        assert!(home.load(&m.id).is_ok());
        // A rerun's record keeps the protection of the one it replaces,
        // made while the rerun prepared.
        home.update(&m.id, |s| {
            s.extra
                .insert("protected_at".into(), "2026-12-18T00:00:00Z".into());
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(save_new_in_worktree(&home, &m).is_ok());
        assert!(
            home.load(&m.id)
                .is_ok_and(|s| s.extra_str("protected_at").is_some())
        );
        // A record with no checkout has nothing to check.
        assert!(save_new_in_worktree(&home, &record(None)).is_ok());
    }

    #[test]
    fn a_first_record_whose_checkout_was_moved_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        let m = record(Some(tmp.path().join("moved")));
        let err = save_new_in_worktree(&home, &m)
            .map_err(|e| e.to_string())
            .err()
            .unwrap_or_default();
        assert!(err.contains("worktree is gone"));
        assert!(home.load(&m.id).is_err());
    }

    #[test]
    fn a_run_that_does_not_start_keeps_the_last_result() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (out, code, used) = (
            tmp.path().join("review.md"),
            tmp.path().join("exit.code"),
            tmp.path().join("agent.used"),
        );
        std::fs::write(&out, "Verdict: approve\n").unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(&code, "0\n").unwrap_or_else(|e| unreachable!("{e}"));
        let aside = SetAside::new(&[&code, &out, &used]).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!out.exists() && !code.exists(), "set aside while starting");
        aside.restore();
        assert_eq!(
            std::fs::read_to_string(&out).ok().as_deref(),
            Some("Verdict: approve\n")
        );
        assert!(code.exists() && !used.exists());
    }

    #[test]
    fn a_run_that_starts_drops_the_previous_files() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (out, used) = (tmp.path().join("review.md"), tmp.path().join("agent.used"));
        std::fs::write(&out, "old").unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(&used, "claude\n").unwrap_or_else(|e| unreachable!("{e}"));
        SetAside::new(&[&out, &used])
            .unwrap_or_else(|e| unreachable!("{e}"))
            .discard();
        let left: Vec<_> = std::fs::read_dir(tmp.path())
            .map_or_default(|d| d.filter_map(std::result::Result::ok).collect());
        assert!(
            left.is_empty(),
            "an earlier fallback must not label this run"
        );
    }

    #[test]
    fn a_failed_set_aside_puts_back_what_it_moved() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (code, out) = (tmp.path().join("exit.code"), tmp.path().join("review.md"));
        std::fs::write(&code, "0\n").unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(&out, "old").unwrap_or_else(|e| unreachable!("{e}"));
        // A non-empty folder in the way: the second move fails.
        let blocker = tmp.path().join("review.md.prev");
        std::fs::create_dir_all(blocker.join("x")).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(SetAside::new(&[&code, &out]).is_err());
        assert!(code.is_file() && out.is_file(), "both stay where they were");
    }

    #[test]
    fn nothing_to_set_aside_is_fine() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let missing = tmp.path().join("review.md");
        let aside = SetAside::new(&[&missing]).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(aside.0, [] as [(PathBuf, PathBuf); 0]);
        aside.restore();
        assert!(!missing.exists());
    }

    #[test]
    fn a_tab_label_names_the_work_and_its_first_words_not_the_agent() {
        assert_eq!(
            tab_label("research", "Why do  the builds\nfail on Intel?"),
            "research: Why do the builds"
        );
        assert_eq!(tab_label("inspect", "cook #12"), "inspect: cook #12");
        assert_eq!(tab_label("research", "  "), "research");
    }

    #[test]
    fn tab_command_runs_the_launcher_and_keeps_arguments() {
        let cmd = tab_command("/bin/claude", &["--".into(), "brief with spaces".into()]);
        let at = cmd
            .iter()
            .position(|a| a == "tab-exec")
            .unwrap_or(usize::MAX);
        if Path::new(TASKPOLICY).is_file() {
            assert_eq!(
                cmd.get(..3),
                Some(&[TASKPOLICY.to_owned(), "-c".into(), "utility".into()][..])
            );
        }
        assert_eq!(cmd.get(at - 1), Some(&kitchn_exe()));
        // kitchn's own PATH, then the program.
        assert_eq!(cmd.get(at + 1).map(String::as_str), Some("--path"));
        assert_eq!(cmd.get(at + 2).cloned(), crate::repo::tab_path());
        assert_eq!(cmd.get(at + 3).map(String::as_str), Some("--"));
        assert_eq!(cmd.get(at + 4).map(String::as_str), Some("/bin/claude"));
        assert_eq!(cmd.last().map(String::as_str), Some("brief with spaces"));
    }

    #[test]
    fn an_agent_command_hands_the_launcher_its_plan() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let args = with_session(Agent::Claude, vec!["--model".into(), "m".into()]);
        let args: Vec<String> = args
            .into_iter()
            .chain(["--".into(), "brief".into()])
            .collect();
        let plan = resume_plan(&home, Agent::Claude, "/bin/claude", &args)
            .unwrap_or_else(|| unreachable!("a plan"));
        let cmd = agent_command("/bin/claude", &args, Some(&plan));
        let at = cmd
            .iter()
            .position(|a| a == "--resume")
            .unwrap_or(usize::MAX);
        let json = cmd.get(at + 1).cloned().unwrap_or_default();
        let read: Plan = serde_json::from_str(&json).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read, plan);
        assert_eq!(cmd.get(at + 2).map(String::as_str), Some("--"));
        // Saved for its hooks, under its session.
        assert_eq!(fs_count(&tmp.path().join("resume")), 1);
    }

    fn fs_count(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, Iterator::count)
    }

    #[test]
    fn a_claude_without_a_session_gets_one_and_others_keep_theirs() {
        let fresh = with_session(Agent::Claude, vec!["--model".into(), "m".into()]);
        assert_eq!(fresh.first().map(String::as_str), Some("--session-id"));
        assert!(
            fresh
                .get(1)
                .is_some_and(|u| uuid::Uuid::parse_str(u).is_ok())
        );
        for named in [["--resume", "u"], ["--session-id", "u"]] {
            let args: Vec<String> = named.iter().map(|a| (*a).to_owned()).collect();
            assert_eq!(with_session(Agent::Claude, args.clone()), args);
        }
        let cont = vec!["--continue".to_owned()];
        assert_eq!(with_session(Agent::Claude, cont.clone()), cont);
        // Words after `--` are the brief, not flags.
        let brief: Vec<String> = vec!["--".into(), "--resume".into()];
        assert_eq!(
            with_session(Agent::Claude, brief)
                .first()
                .map(String::as_str),
            Some("--session-id")
        );
        let codex = vec!["resume".to_owned()];
        assert_eq!(with_session(Agent::Codex, codex.clone()), codex);
    }

    #[test]
    fn claude_gets_quiet_settings_codex_is_untouched() {
        let a = agent_args(Agent::Claude, 3, vec!["--continue".into()]);
        assert_eq!(a.first().map(String::as_str), Some("--settings"));
        assert_eq!(a.last().map(String::as_str), Some("--continue"));
        let v: serde_json::Value =
            serde_json::from_str(&claude_settings("/k it/kitchn")).unwrap_or_default();
        let pre = v
            .pointer("/hooks/PreToolUse/0/hooks/0/command")
            .and_then(|c| c.as_str());
        assert_eq!(pre, Some("'/k it/kitchn' hook pre"));
        assert_eq!(
            v.pointer("/hooks/UserPromptSubmit/0/hooks/0/command")
                .and_then(|c| c.as_str()),
            Some("'/k it/kitchn' hook prompt")
        );
        assert_eq!(
            v.pointer("/statusLine/command").and_then(|c| c.as_str()),
            Some("'/k it/kitchn' statusline")
        );
        for off in [
            "promptSuggestionEnabled",
            "spinnerTipsEnabled",
            "awaySummaryEnabled",
        ] {
            assert_eq!(v.get(off), Some(&serde_json::Value::Bool(false)), "{off}");
        }
        assert_eq!(
            v.get("enabledPlugins"),
            Some(&serde_json::json!({ "next-steps@claude-community": false }))
        );
        let codex = agent_args(Agent::Codex, 3, vec!["resume".into()]);
        assert_eq!(
            codex.first().map(String::as_str),
            Some("--dangerously-bypass-hook-trust")
        );
        assert_eq!(codex.last().map(String::as_str), Some("resume"));
    }

    #[test]
    fn sous_chef_and_cook_tabs_start_without_suggestions_or_next_steps() {
        let task = kitchn_core::TaskId::new("r-sous").unwrap_or_else(|e| unreachable!("{e}"));
        for role in [kitchn_core::RunRole::SousChef, kitchn_core::RunRole::Cook] {
            let w = Worker::new(&task, role, Agent::Claude, Some("opus".into()));
            let args = interactive_args(
                &w,
                kitchn_core::DEFAULT_SUBAGENT_CAP,
                vec!["--resume".into()],
                "go".into(),
            );
            let cmd = agent_command("/bin/claude", &args, None);
            let settings = cmd
                .iter()
                .position(|a| a == "--settings")
                .and_then(|i| cmd.get(i + 1))
                .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
                .unwrap_or_default();
            assert_eq!(
                settings.get("promptSuggestionEnabled"),
                Some(&false.into()),
                "{role:?}"
            );
            assert_eq!(
                settings.get("spinnerTipsEnabled"),
                Some(&false.into()),
                "{role:?}"
            );
            assert_eq!(
                settings.pointer("/enabledPlugins/next-steps@claude-community"),
                Some(&false.into()),
                "{role:?}"
            );
            assert_eq!(cmd.last().map(String::as_str), Some("go"));
        }
    }

    #[test]
    fn codex_hooks_are_valid_toml_with_the_quoted_path() {
        let a = codex_hook_args(r#"/k "it"/kitchn"#);
        let pre = a
            .get(4)
            .and_then(|s| s.strip_prefix("hooks.PreToolUse="))
            .unwrap_or_default();
        let v: toml::Value =
            toml::from_str(&format!("x = {pre}")).unwrap_or_else(|e| unreachable!("{e}"));
        let cmd = v
            .get("x")
            .and_then(|x| x.get(0))
            .and_then(|x| x.get("hooks"))
            .and_then(|x| x.get(0))
            .and_then(|x| x.get("command"))
            .and_then(toml::Value::as_str);
        assert_eq!(cmd, Some(r#"'/k "it"/kitchn' hook pre"#));
        let args = codex_hook_args("");
        assert_eq!(args.len(), 15);
        assert!(
            args.iter()
                .any(|a| a.starts_with("hooks.SessionStart=") && a.contains("hook start"))
        );
        assert!(
            args.iter()
                .any(|a| a.starts_with("hooks.Stop=") && a.contains("hook stop"))
        );
        assert!(
            args.iter()
                .any(|a| a.starts_with("hooks.UserPromptSubmit=") && a.contains("hook prompt"))
        );
    }

    #[test]
    fn both_agents_log_their_subagents_start_and_end() {
        let v: serde_json::Value =
            serde_json::from_str(&claude_settings("/k/kitchn")).unwrap_or_default();
        for (event, phase) in [
            ("SubagentStart", "subagent-start"),
            ("SubagentStop", "subagent-stop"),
        ] {
            assert_eq!(
                v.pointer(&format!("/hooks/{event}/0/hooks/0/command"))
                    .and_then(|c| c.as_str()),
                Some(format!("'/k/kitchn' hook {phase}").as_str())
            );
            assert!(
                codex_hook_args("/k/kitchn")
                    .iter()
                    .any(|a| a.starts_with(&format!("hooks.{event}="))
                        && a.contains(&format!("hook {phase}"))),
                "{event}"
            );
        }
    }

    #[test]
    fn no_agent_looks_for_an_update_in_its_pane() {
        let codex = agent_args(Agent::Codex, 3, vec!["resume".into()]);
        assert!(
            codex
                .windows(2)
                .any(|w| w == ["-c", "check_for_update_on_startup=false"]),
            "{codex:?}"
        );
        let claude = agent_args(Agent::Claude, 3, Vec::new());
        assert!(!claude.iter().any(|a| a.contains("check_for_update")));
        let home = Home::new("/h");
        for env in [
            ok(tab_env(&home, "r-i1", Path::new("/nowhere"))),
            ok(board_tab_env(&home, "r-sous", Path::new("/nowhere"))),
        ] {
            assert!(env.contains(&("DISABLE_AUTOUPDATER".into(), "1".into())));
        }
        // Kept when Rex brings the agent back.
        assert!(crate::resume::KEPT_ENV.contains(&NO_CLAUDE_UPDATE.0));
    }

    #[test]
    fn codex_gets_its_subagent_cap_and_claude_its_environment() {
        let codex = agent_args(Agent::Codex, 2, vec!["resume".into()]);
        let at = codex
            .iter()
            .position(|a| a == "agents.max_concurrent_threads_per_session=2");
        assert!(at.is_some_and(|i| codex.get(i - 1).map(String::as_str) == Some("-c")));
        assert_eq!(codex.last().map(String::as_str), Some("resume"));
        let claude = agent_args(Agent::Claude, 2, Vec::new());
        assert!(!claude.iter().any(|a| a.contains("max_concurrent")));
        assert_eq!(
            subagent_env(2),
            ("CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS".into(), "2".into())
        );
    }

    #[test]
    fn each_station_gets_its_own_subagent_cap() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("home"));
        std::fs::create_dir_all(home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(
            kitchn_core::Config::path(&home),
            r#"{"stations":{"cook":{"subagentCap":5},"inspector":{"subagentCap":1}}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let cwd = tmp.path().join("acme");
        let cap = |role| subagent_cap(&home, &cwd, role);
        assert_eq!(cap(RunRole::Cook), 5);
        assert_eq!(cap(RunRole::Inspector), 1);
        assert_eq!(cap(RunRole::SousChef), kitchn_core::DEFAULT_SUBAGENT_CAP);
        assert_eq!(
            cap(RunRole::IssueDrafter),
            kitchn_core::DEFAULT_SUBAGENT_CAP
        );
        let task = TaskId::new("acme-i1").unwrap_or_else(|e| unreachable!("{e}"));
        let cook = Worker::new(&task, RunRole::Cook, Agent::Claude, None);
        assert!(
            ok(cook.env(&home, &cwd))
                .contains(&("CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS".into(), "5".into()))
        );
        // Settings kitchn cannot read: kitchn's default, not a failed launch.
        std::fs::write(kitchn_core::Config::path(&home), "{not json")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(cap(RunRole::Cook), kitchn_core::DEFAULT_SUBAGENT_CAP);
    }

    #[test]
    fn workers_get_a_gh_without_an_account_when_the_project_says_so() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        std::fs::write(
            kitchn_core::Config::path(&home),
            r#"{"workersGh":"none","projects":{"shop":{"commit":{"name":"Acme Dev","email":"dev@acme.test",
                "signing":{"sign":"key","format":"ssh","key":"key::ssh-ed25519 AAAA"}}}}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let cwd = tmp.path().join("shop");
        std::fs::create_dir_all(&cwd).unwrap_or_else(|e| unreachable!("{e}"));
        // A worker whose id ends like the sous-chef's tab is still a worker.
        let worker = ok(tab_env(&home, "shop-board", &cwd));
        let none = tmp.path().join("gh").join("none").display().to_string();
        assert!(worker.contains(&("GH_CONFIG_DIR".into(), none)));
        assert!(worker.contains(&("GH_TOKEN".into(), String::new())));
        assert!(worker.contains(&("GIT_AUTHOR_EMAIL".into(), "dev@acme.test".into())));
        assert!(worker.contains(&("GIT_COMMITTER_NAME".into(), "Acme Dev".into())));
        let count = worker.iter().find(|(k, _)| k == "GIT_CONFIG_COUNT");
        assert_eq!(count, Some(&("GIT_CONFIG_COUNT".into(), "3".into())));
        assert!(worker.contains(&("GIT_CONFIG_KEY_2".into(), "user.signingkey".into())));
        assert!(worker.contains(&("GIT_CONFIG_VALUE_2".into(), "key::ssh-ed25519 AAAA".into())));
        // It commits as the project, unsigned; the sous-chef's tab signs.
        let off = |env: &[(String, String)]| env.iter().any(|(k, _)| k == "GIT_CONFIG_PARAMETERS");
        let sous = env_for_tab(&home, Tab::SousChef, "shop-sous", &cwd);
        assert!(off(&worker) && !off(&ok(sous)));
    }

    #[test]
    fn only_a_project_on_github_gets_an_account_and_none_stands_in() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let asked = |tab, config: &str, account: Option<&str>, repo: &str| {
            std::fs::write(kitchn_core::Config::path(&home), config)
                .unwrap_or_else(|e| unreachable!("{e}"));
            let hosted = Hosted {
                account: account.map(str::to_owned),
                repo: Some(repo.to_owned()),
            };
            gh_as(&home, tab, "shop", tmp.path(), hosted).map_err(|e| format!("{e:#}"))
        };
        let named = r#"{"ghUser":"shop-bot"}"#;
        // Not signed in, or not named: refused, with the fix.
        for tab in [Tab::Worker, Tab::SousChef] {
            let missing = asked(tab, named, None, "acme/shop")
                .err()
                .unwrap_or_default();
            assert!(
                missing.contains("kitchn account add github shop-bot"),
                "{missing}"
            );
            let unnamed = asked(tab, "{}", None, "acme/shop")
                .err()
                .unwrap_or_default();
            assert!(
                unnamed.contains("shop names no GitHub account"),
                "{unnamed}"
            );
        }
        // The record's account, whatever the project names by now.
        let recorded = asked(Tab::Worker, named, Some("old-bot"), "acme/shop")
            .err()
            .unwrap_or_default();
        assert!(recorded.contains("old-bot is not signed in"), "{recorded}");
        // The board opens all the same, with none.
        assert_eq!(asked(Tab::Board, named, None, "acme/shop"), Ok(None));
        // Hosted elsewhere, or nowhere: none, and no refusal.
        for repo in [
            "gitlab.com/acme/shop",
            "dev.azure.com/acme/Shop/shop-api",
            "local/shop",
        ] {
            assert_eq!(asked(Tab::Worker, named, None, repo), Ok(None), "{repo}");
        }
        let none = r#"{"ghUser":"shop-bot","workersGh":"none"}"#;
        assert_eq!(asked(Tab::Worker, none, None, "acme/shop"), Ok(None));
        assert!(asked(Tab::SousChef, none, None, "acme/shop").is_err());
    }

    #[test]
    fn a_tab_without_an_account_still_blanks_every_token() {
        let home = Home::new("/h");
        for env in [
            ok(tab_env(&home, "r-i1", Path::new("/nowhere"))),
            view_env(&home),
        ] {
            for var in crate::account::TOKEN_VARS {
                assert!(env.contains(&((*var).into(), String::new())), "{var}");
            }
            assert!(env.contains(&("GH_CONFIG_DIR".into(), "/h/gh/none".into())));
        }
    }

    #[test]
    fn tab_env_sets_the_task_and_home() {
        let home = Home::new("/h");
        let env = ok(tab_env(&home, "r-i1", Path::new("/nowhere")));
        assert!(env.contains(&("KR_TASK".into(), "r-i1".into())));
        assert!(env.contains(&("KR_HOME".into(), "/h".into())));
        assert!(!env.iter().any(|(k, _)| k.starts_with("CARGO_PROFILE")));
        assert!(
            env.iter()
                .any(|(k, v)| k == "CARGO_BUILD_JOBS" && v.parse::<u16>().is_ok_and(|n| n >= 2))
        );
    }
}
