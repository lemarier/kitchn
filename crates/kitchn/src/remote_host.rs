//! Which host a remote really names, without connecting to it: an SSH alias
//! (a `Host` in `~/.ssh/config`) is resolved by reading ssh's config files
//! (see [`crate::ssh_config`]; ssh is never run, so nothing in them is
//! executed); the GitLab hosts `glab` is set up for are read from its
//! config file.
//!
//! What was found is kept as a [`Detected`] in the project's record, so the
//! board can say where the code host came from, or why there is none.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How long `glab auth status` may take: it asks the host.
const GLAB_TIMEOUT: Duration = Duration::from_secs(10);

/// What `glab` says about a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glab {
    /// It is set up for it (its config lists it, or it is logged in).
    Knows,
    /// It is installed but not logged in to it.
    LoggedOut,
    /// It is not installed.
    Missing,
}

/// The lookups host detection makes, apart so tests can answer them.
pub trait Lookup {
    /// The `HostName` ssh's config gives `alias`; None when ssh cannot say.
    fn ssh_hostname(&self, alias: &str) -> Option<String>;
    /// What `glab` knows of `host`.
    fn glab(&self, host: &str) -> Glab;
}

/// The lookups on this machine: ssh's config files, and `glab` from `PATH`.
#[derive(Debug, Default)]
pub struct System {
    /// ssh's config to read instead of the user's (tests).
    ssh: Option<crate::ssh_config::SshConfig>,
}

impl Lookup for System {
    fn ssh_hostname(&self, alias: &str) -> Option<String> {
        if !is_host_name(alias) {
            return None;
        }
        let config = self
            .ssh
            .clone()
            .or_else(crate::ssh_config::SshConfig::from_env)?;
        Some(config.hostname(alias)).filter(|h| is_host_name(h))
    }

    fn glab(&self, host: &str) -> Glab {
        // A host its config lists is no use without glab to reach it.
        if !on_path("glab") {
            return Glab::Missing;
        }
        if glab_hosts().iter().any(|h| h.eq_ignore_ascii_case(host)) {
            return Glab::Knows;
        }
        let mut cmd = Command::new("glab");
        cmd.args(["auth", "status", "--hostname", host]);
        match bounded(cmd, GLAB_TIMEOUT) {
            Err(e) if e.kind() == ErrorKind::NotFound => Glab::Missing,
            Ok(Some(out)) if out.status.success() => Glab::Knows,
            Ok(_) | Err(_) => Glab::LoggedOut,
        }
    }
}

/// Why a repository with a remote has no code host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GitOnly {
    /// The host is not github.com nor Azure DevOps, and `glab` is not
    /// installed to tell whether it is a GitLab.
    NoGlab,
    /// The host is not github.com nor Azure DevOps, nor a GitLab `glab` is
    /// logged in to.
    GlabLoggedOut,
}

/// Where a repository's code host was found: the host its remote names,
/// the host that is (another when the first is an SSH alias), and why there
/// is no code host when there is none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Detected {
    /// The host the remote names: `acmegh`, `github.com`.
    pub named: String,
    /// The host it is: `github.com`.
    pub host: String,
    /// Why it is git only; none when it has a code host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_only: Option<GitOnly>,
}

impl Detected {
    /// The SSH alias the remote names, when it is one.
    #[must_use]
    pub fn alias(&self) -> Option<&str> {
        (!self.named.eq_ignore_ascii_case(&self.host)).then_some(self.named.as_str())
    }

    /// Where the host came from, for people: `github.com, from the SSH
    /// alias acmegh`.
    #[must_use]
    pub fn source(&self) -> String {
        match self.alias() {
            Some(alias) => format!("{}, from the SSH alias {alias}", self.host),
            None => self.host.clone(),
        }
    }

    /// Why there are no issues, with the command that fixes it; none when
    /// there is a code host.
    #[must_use]
    pub fn reason(&self) -> Option<String> {
        let host = &self.host;
        let why = self.git_only?;
        // A name ssh resolved to nothing else, with no dot, is an alias
        // ssh's config does not know: no code host can be told from it.
        if self.alias().is_none() && !host.contains('.') {
            return Some(format!(
                "{host} is no host kitchn knows, and ssh's config gives it no HostName: add one under Host {host} in ~/.ssh/config, then kitchn new"
            ));
        }
        let head = match self.alias() {
            Some(a) => format!("{host} (from the SSH alias {a}) is not github.com"),
            None => format!("{host} is not github.com"),
        };
        Some(match why {
            GitOnly::NoGlab => format!(
                "{head}, and glab is not installed to look for a GitLab there: if it is one, brew install glab, then glab auth login --hostname {host}"
            ),
            GitOnly::GlabLoggedOut => format!(
                "{head}, nor a GitLab glab is logged in to: if it is one, glab auth login --hostname {host}"
            ),
        })
    }
}

/// Whether `url` reaches its host over SSH (`git@h:p`, `ssh://`), where a
/// host may be an alias of ssh's config.
#[must_use]
pub fn over_ssh(url: &str) -> bool {
    let url = url.trim();
    match url.split_once("://") {
        Some((scheme, _)) => matches!(scheme, "ssh" | "git+ssh" | "ssh+git"),
        // scp-like: `[user@]host:path`, not a local path.
        None => url
            .split_once(':')
            .is_some_and(|(host, _)| !host.is_empty() && !host.contains('/')),
    }
}

/// Whether `name` can be handed to ssh as a host: no option, no spaces.
fn is_host_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Whether `program` is a file in one of `PATH`'s folders.
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(program).is_file()))
}

/// The hosts listed under `hosts:` in glab's config file.
fn glab_hosts() -> Vec<String> {
    glab_config()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map_or_default(|t| hosts_in(&t))
}

/// glab's config file: `$GLAB_CONFIG_DIR`, else `$XDG_CONFIG_HOME/glab-cli`,
/// else `~/.config/glab-cli`.
fn glab_config() -> Option<PathBuf> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let dir = env("GLAB_CONFIG_DIR")
        .or_else(|| env("XDG_CONFIG_HOME").map(|d| d.join("glab-cli")))
        .or_else(|| env("HOME").map(|h| h.join(".config/glab-cli")))?;
    Some(dir.join("config.yml"))
}

/// The keys of the top-level `hosts:` map of a glab config.
#[must_use]
pub fn hosts_in(config: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut inside = false;
    let mut indent = None;
    for line in config.lines() {
        let body = line.trim_start();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        let depth = line.len() - body.len();
        if depth == 0 {
            inside = body.trim_end() == "hosts:";
            indent = None;
            continue;
        }
        if !inside {
            continue;
        }
        let level = *indent.get_or_insert(depth);
        if depth == level
            && let Some(key) = body.trim_end().strip_suffix(':')
        {
            let key = key.trim_matches(|c| c == '"' || c == '\'');
            if is_host_name(key) {
                hosts.push(key.to_owned());
            }
        }
    }
    hosts
}

/// Runs `cmd` with its output read, for at most `limit`: `Ok(None)` when
/// it ran over and was stopped.
fn bounded(mut cmd: Command, limit: Duration) -> std::io::Result<Option<Output>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let end = Instant::now() + limit;
    loop {
        if child.try_wait()?.is_some() {
            return child.wait_with_output().map(Some);
        }
        if Instant::now() >= end {
            // Already ended is fine: the wait below reaps it either way.
            let _ = child.kill();
            child.wait()?;
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_alias_resolves_from_ssh_config_files() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let file = dir.path().join("config");
        std::fs::write(
            &file,
            "Host acmegh\n  HostName github.com\nHost bad\n  HostName -oProxyCommand=x\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let system = System {
            ssh: Some(crate::ssh_config::SshConfig::only(dir.path(), &file)),
        };
        assert_eq!(system.ssh_hostname("acmegh"), Some("github.com".into()));
        // An unknown alias is itself.
        assert_eq!(system.ssh_hostname("acmeother"), Some("acmeother".into()));
        // Neither an option nor an odd HostName is taken.
        assert_eq!(system.ssh_hostname("-oProxyCommand=x"), None);
        assert_eq!(system.ssh_hostname("bad"), None);
    }

    #[test]
    fn glab_config_hosts_are_read() {
        let config = "git_protocol: ssh\nhosts:\n    gitlab.com:\n        token: x\n        api_host: gitlab.com\n    git.example.org:\n        token: y\nno_prompt: false\n";
        assert_eq!(hosts_in(config), ["gitlab.com", "git.example.org"]);
        assert_eq!(hosts_in("hosts:\n"), [] as [String; 0]);
        assert_eq!(hosts_in(""), [] as [String; 0]);
        assert_eq!(hosts_in("other:\n    gitlab.com:\n"), [] as [String; 0]);
    }

    #[test]
    fn ssh_remotes_are_told_from_others() {
        assert!(over_ssh("git@acmegh:acme/shop.git"));
        assert!(over_ssh("ssh://git@acmegh:2222/acme/shop.git"));
        assert!(over_ssh("acmegh:acme/shop.git"));
        assert!(!over_ssh("https://acmegh/acme/shop"));
        assert!(!over_ssh("/srv/shop.git"));
        assert!(!over_ssh("./a:b/shop.git"));
    }

    #[test]
    fn a_detection_says_its_alias_and_reason() {
        let via = Detected {
            named: "acmegh".into(),
            host: "github.com".into(),
            git_only: None,
        };
        assert_eq!(via.alias(), Some("acmegh"));
        assert_eq!(via.source(), "github.com, from the SSH alias acmegh");
        assert_eq!(via.reason(), None);
        let unknown = Detected {
            named: "acmex".into(),
            host: "acmex".into(),
            git_only: Some(GitOnly::GlabLoggedOut),
        };
        assert_eq!(unknown.alias(), None);
        let lab = Detected {
            named: "acmelab".into(),
            host: "git.example.org".into(),
            git_only: Some(GitOnly::NoGlab),
        };
        assert_eq!(
            lab.reason().as_deref(),
            Some(
                "git.example.org (from the SSH alias acmelab) is not github.com, and glab is not installed to look for a GitLab there: if it is one, brew install glab, then glab auth login --hostname git.example.org"
            )
        );
        assert_eq!(
            unknown.reason().as_deref(),
            Some(
                "acmex is no host kitchn knows, and ssh's config gives it no HostName: add one under Host acmex in ~/.ssh/config, then kitchn new"
            )
        );
    }

    #[test]
    fn programs_are_found_on_path() {
        assert!(on_path("sh"));
        assert!(!on_path("kitchn-no-such-program"));
    }

    #[test]
    fn a_slow_program_is_stopped() {
        let mut cmd = Command::new("sleep");
        cmd.arg("5");
        let started = Instant::now();
        assert!(matches!(bounded(cmd, Duration::from_millis(50)), Ok(None)));
        assert!(started.elapsed() < Duration::from_secs(4));
        let missing = bounded(
            Command::new("kitchn-no-such-program"),
            Duration::from_secs(1),
        );
        assert!(missing.is_err_and(|e| e.kind() == ErrorKind::NotFound));
    }
}
