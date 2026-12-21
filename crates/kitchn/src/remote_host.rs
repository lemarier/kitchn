//! Which host a remote really names, without connecting to it: an SSH alias
//! (a `Host` in `~/.ssh/config`) is resolved by reading ssh's config files
//! (see [`crate::ssh_config`]; ssh is never run, so nothing in them is
//! executed).
//!
//! What was found is kept as a [`Detected`] in the project's record, so the
//! board can say where the code host came from, or why there is none.

use std::io::ErrorKind;
use std::process::Command;

use serde::{Deserialize, Serialize};

/// What `glab` says about a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glab {
    /// It is logged in to it.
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
        match Command::new("glab")
            .args(["auth", "status", "--hostname", host])
            .output()
        {
            Err(e) if e.kind() == ErrorKind::NotFound => Glab::Missing,
            Ok(out) if out.status.success() => Glab::Knows,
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
}
