//! Starting agents in Rex tabs and panes.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use kitchn_core::{Agent, Home, Launch, Pane, Place, RexCli};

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

/// The bash `kr`, for commands not ported yet: `KR_BIN`, else the installed skill's.
pub fn legacy_kr() -> PathBuf {
    if let Some(bin) = std::env::var_os("KR_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(bin);
    }
    std::env::var_os("HOME")
        .map_or_else(PathBuf::new, PathBuf::from)
        .join(".claude/skills/kitchn-rex/bin/kr")
}

/// Environment every worker tab gets.
/// PATH for tabs: this one, after the project's gh wrapper when it has one.
fn kr_path() -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    match crate::account::current_dir() {
        Some(dir) => format!("{}:{path}", dir.display()),
        None => path,
    }
}

pub fn tab_env(home: &Home, task_id: &str, cwd: &Path) -> Vec<(String, String)> {
    let mut env = vec![
        ("KR_TASK".to_owned(), task_id.to_owned()),
        ("KR_PATH".to_owned(), kr_path()),
        ("KR_HOME".to_owned(), home.root().display().to_string()),
    ];
    if let Some(dir) = crate::account::current_dir() {
        env.extend(crate::account::tab_env(&dir));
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
    env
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

/// macOS's tool to run a program at a lower priority.
const TASKPOLICY: &str = "/usr/sbin/taskpolicy";

/// The command a tab runs: the program, with the user's `PATH` restored, at
/// "utility" priority where macOS has it, so agents' builds and tests yield to
/// the apps you are using (children inherit it).
pub fn tab_command(program: &str, args: &[String]) -> Vec<String> {
    let mut cmd: Vec<String> = if Path::new(TASKPOLICY).is_file() {
        vec![TASKPOLICY.into(), "-c".into(), "utility".into()]
    } else {
        Vec::new()
    };
    cmd.extend([
        "/bin/bash".into(),
        "-c".into(),
        r#"PATH="$KR_PATH:$PATH"; exec "$@""#.into(),
        "kr-tab".into(),
    ]);
    cmd.push(program.to_owned());
    cmd.extend(args.iter().cloned());
    cmd
}

/// Opens an interactive agent with its brief as the first message.
pub struct Interactive<'a> {
    /// Tab or pane label.
    pub title: String,
    /// Working directory.
    pub cwd: &'a Path,
    /// The task id, for `KR_TASK`.
    pub task_id: &'a str,
    /// Which agent.
    pub agent: Agent,
    /// Extra agent arguments, such as `--model x`.
    pub args: Vec<String>,
    /// The brief.
    pub prompt: String,
    /// Where it opens.
    pub place: Place,
}

/// Claude Code settings for kitchn's tabs, as JSON:
/// - no end-of-turn "next:" suggestions and no recap after time away: nobody
///   reads them in an agent's tab (the board and feed say what is next), and
///   suggestions cost tokens;
/// - hooks that log every command the agent launches and when it ends
///   (`kitchn hook`), so kitchn knows what a task runs, and one at the end
///   of each turn, so kitchn knows it is idle and what it said last.
#[must_use]
pub fn claude_settings(kitchn: &str) -> String {
    let hook = |phase: &str| {
        serde_json::json!([{ "hooks": [{
            "type": "command",
            "command": hook_command(kitchn, phase),
            "timeout": 5
        }]}])
    };
    serde_json::json!({
        "promptSuggestionEnabled": false,
        "awaySummaryEnabled": false,
        // The next-steps plugin draws a "next:" list and asks the model for it
        // after every turn: tokens spent on a list nobody reads in a tab.
        "enabledPlugins": { "next-steps@claude-community": false },
        "hooks": {
            "PreToolUse": hook("pre"),
            "PostToolUse": hook("post"),
            "Stop": hook("stop")
        }
    })
    .to_string()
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
        "-c".to_owned(),
        format!("hooks.PreToolUse={}", toml("pre")),
        "-c".to_owned(),
        format!("hooks.PostToolUse={}", toml("post")),
        "-c".to_owned(),
        format!("hooks.Stop={}", toml("stop")),
    ]
}

/// `args` with kitchn's agent settings first: Claude's settings (quiet tab,
/// hooks), or Codex's hooks.
#[must_use]
pub fn agent_args(agent: Agent, args: Vec<String>) -> Vec<String> {
    match agent {
        Agent::Claude => ["--settings".to_owned(), claude_settings(&kitchn_exe())]
            .into_iter()
            .chain(args)
            .collect(),
        Agent::Codex => codex_hook_args(&kitchn_exe())
            .into_iter()
            .chain(args)
            .collect(),
    }
}

/// The agent and model of `post` for the project at `root`, from kitchn's
/// settings (project over global).
pub fn station(
    home: &Home,
    root: &Path,
    post: kitchn_core::Post,
) -> Result<(Option<Agent>, Option<String>)> {
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    Ok(kitchn_core::Config::load(home)?
        .for_project(name)
        .station(post))
}

/// `--model M` for an agent's command line, or nothing.
#[must_use]
pub fn model_args(model: Option<String>) -> Vec<String> {
    model
        .into_iter()
        .flat_map(|m| ["--model".to_owned(), m])
        .collect()
}

impl Interactive<'_> {
    /// Starts it.
    pub fn open(self, rex: &RexCli, home: &Home) -> Result<Pane> {
        let mut args = agent_args(self.agent, self.args);
        args.push("--".into());
        args.push(self.prompt);
        let spec = Launch {
            title: self.title,
            cwd: self.cwd.to_path_buf(),
            env: tab_env(home, self.task_id, self.cwd),
            command: tab_command(&agent_bin(self.agent)?, &args),
            place: self.place,
        };
        Ok(rex.open(&spec)?)
    }
}

/// The bash runner for read-only, non-interactive workers: it reports the
/// worker's state to Rex and writes its final message to the output file.
pub fn headless_runner() -> PathBuf {
    legacy_kr().with_file_name("kr-headless")
}

/// Opens a read-only worker that runs to completion and writes `out`.
pub struct Headless<'a> {
    /// Tab or pane label.
    pub title: String,
    /// The checkout it reads.
    pub cwd: &'a Path,
    /// The task id, for `KR_TASK`.
    pub task_id: &'a str,
    /// Its task folder (for `exit.code` and `agent.log`).
    pub task_dir: &'a Path,
    /// Which agent.
    pub agent: Agent,
    /// Extra agent arguments, such as `--model x`.
    pub args: Vec<String>,
    /// The brief.
    pub prompt: String,
    /// Where the final message goes.
    pub out: &'a Path,
    /// Where it opens.
    pub place: Place,
}

impl Headless<'_> {
    /// Starts it, after removing a previous run's result.
    pub fn open(self, rex: &RexCli, home: &Home) -> Result<Pane> {
        let exit_file = self.task_dir.join("exit.code");
        // A previous run's files would read as this run's result.
        let _ = std::fs::remove_file(&exit_file);
        let _ = std::fs::remove_file(self.out);
        let mut args = vec![
            self.agent.to_string(),
            self.cwd.display().to_string(),
            self.out.display().to_string(),
            self.prompt,
            exit_file.display().to_string(),
            agent_bin(self.agent)?,
            self.title.clone(),
        ];
        args.extend(self.args);
        let spec = Launch {
            env: tab_env(home, self.task_id, self.cwd),
            command: tab_command(&headless_runner().display().to_string(), &args),
            title: self.title,
            cwd: self.cwd.to_path_buf(),
            place: self.place,
        };
        Ok(rex.open(&spec)?)
    }
}

/// Starts a program in the background and forgets it (refreshes, follow-ups).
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

    #[test]
    fn tab_command_restores_path_and_keeps_arguments() {
        let cmd = tab_command("/bin/claude", &["--".into(), "brief with spaces".into()]);
        let bash = cmd
            .iter()
            .position(|a| a == "/bin/bash")
            .unwrap_or(usize::MAX);
        if Path::new(TASKPOLICY).is_file() {
            assert_eq!(
                cmd.get(..3),
                Some(&[TASKPOLICY.to_owned(), "-c".into(), "utility".into()][..])
            );
        }
        assert_eq!(cmd.get(bash + 4).map(String::as_str), Some("/bin/claude"));
        assert_eq!(cmd.last().map(String::as_str), Some("brief with spaces"));
    }

    #[test]
    fn claude_gets_quiet_settings_codex_is_untouched() {
        let a = agent_args(Agent::Claude, vec!["--continue".into()]);
        assert_eq!(a.first().map(String::as_str), Some("--settings"));
        assert_eq!(a.last().map(String::as_str), Some("--continue"));
        let v: serde_json::Value =
            serde_json::from_str(&claude_settings("/k it/kitchn")).unwrap_or_default();
        let pre = v
            .pointer("/hooks/PreToolUse/0/hooks/0/command")
            .and_then(|c| c.as_str());
        assert_eq!(pre, Some("'/k it/kitchn' hook pre"));
        assert_eq!(
            v.get("promptSuggestionEnabled"),
            Some(&serde_json::Value::Bool(false))
        );
        let codex = agent_args(Agent::Codex, vec!["resume".into()]);
        assert_eq!(
            codex.first().map(String::as_str),
            Some("--dangerously-bypass-hook-trust")
        );
        assert_eq!(codex.last().map(String::as_str), Some("resume"));
    }

    #[test]
    fn codex_hooks_are_valid_toml_with_the_quoted_path() {
        let a = codex_hook_args(r#"/k "it"/kitchn"#);
        let pre = a
            .get(2)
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
        assert_eq!(args.len(), 7);
        assert!(
            args.iter()
                .any(|a| a.starts_with("hooks.Stop=") && a.contains("hook stop"))
        );
    }

    #[test]
    fn tab_env_sets_the_task_and_home() {
        let home = Home::new("/h");
        let env = tab_env(&home, "r-i1", Path::new("/nowhere"));
        assert!(env.contains(&("KR_TASK".into(), "r-i1".into())));
        assert!(env.contains(&("KR_HOME".into(), "/h".into())));
        assert!(!env.iter().any(|(k, _)| k.starts_with("CARGO_PROFILE")));
        assert!(
            env.iter()
                .any(|(k, v)| k == "CARGO_BUILD_JOBS" && v.parse::<u16>().is_ok_and(|n| n >= 2))
        );
    }
}
