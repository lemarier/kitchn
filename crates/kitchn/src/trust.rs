//! Whether each agent trusts a repository's main checkout, read from the
//! agents' own settings: `kitchn boot` says which do not yet. Trusting the
//! main checkout covers its linked worktrees, where cooks work. Reading
//! only: a missing or unreadable file means not trusted, never an error.

use std::fs;
use std::path::{Path, PathBuf};

use kitchn_core::{Agent, Config, Post};

/// Where the agents keep their per-folder trust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustFiles {
    /// Claude Code's `~/.claude.json`.
    pub claude: PathBuf,
    /// Codex's `config.toml`: `$CODEX_HOME/config.toml`, else
    /// `~/.codex/config.toml`.
    pub codex: PathBuf,
}

impl TrustFiles {
    /// The files of the user running kitchn; `None` without a home.
    pub fn from_env() -> Option<Self> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let codex_home =
            std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
        Some(Self {
            claude: home.join(".claude.json"),
            codex: codex_home.join("config.toml"),
        })
    }

    /// Whether `agent` trusts the folder `root`.
    #[must_use]
    pub fn trusts(&self, agent: Agent, root: &Path) -> bool {
        let Some(key) = root.to_str() else {
            return false;
        };
        match agent {
            Agent::Claude => fs::read_to_string(&self.claude)
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| {
                    v.get("projects")?
                        .get(key)?
                        .get("hasTrustDialogAccepted")?
                        .as_bool()
                })
                .unwrap_or(false),
            Agent::Codex => fs::read_to_string(&self.codex)
                .ok()
                .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
                .is_some_and(|t| {
                    t.get("projects")
                        .and_then(|p| p.get(key))
                        .and_then(|p| p.get("trust_level"))
                        .and_then(toml::Value::as_str)
                        == Some("trusted")
                }),
        }
    }
}

/// The main checkout in `git worktree list --porcelain`'s output: the
/// first worktree it lists.
#[must_use]
pub fn main_checkout(porcelain: &str) -> Option<PathBuf> {
    porcelain
        .lines()
        .next()?
        .strip_prefix("worktree ")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// The agents a project's stations use: each post's, and for an inspector
/// left unset the agent other than the cook's (it checks the cook's work).
#[must_use]
pub fn station_agents(config: &Config) -> Vec<Agent> {
    let inspector = || config.cook_agent().other();
    let used: Vec<Agent> = Post::ALL
        .iter()
        .map(|post| config.station(*post).0.unwrap_or_else(inspector))
        .collect();
    [Agent::Claude, Agent::Codex]
        .into_iter()
        .filter(|a| used.contains(a))
        .collect()
}

/// One line for each of `agents` that does not trust `root` yet.
#[must_use]
pub fn untrusted_lines(files: &TrustFiles, agents: &[Agent], root: &Path) -> Vec<String> {
    agents
        .iter()
        .filter(|a| !files.trusts(**a, root))
        .map(|a| {
            let root = root.display();
            format!(
                "{a} does not trust {root} yet: open {a} there once and accept the trust prompt; that covers every kitchn worktree of this repository."
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path) -> TrustFiles {
        TrustFiles {
            claude: dir.join(".claude.json"),
            codex: dir.join("config.toml"),
        }
    }

    fn write(path: &Path, text: &str) {
        fs::write(path, text).unwrap_or_else(|e| unreachable!("{e}"));
    }

    const ROOT: &str = "/src/shop";

    #[test]
    fn claude_trust_is_read_from_its_projects() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let f = files(tmp.path());
        let root = Path::new(ROOT);
        // Missing file.
        assert!(!f.trusts(Agent::Claude, root));
        write(
            &f.claude,
            r#"{"projects":{"/src/shop":{"hasTrustDialogAccepted":true},"/src/other":{"hasTrustDialogAccepted":false}}}"#,
        );
        assert!(f.trusts(Agent::Claude, root));
        assert!(!f.trusts(Agent::Claude, Path::new("/src/other")));
        // Another folder's trust, even a parent's, does not count.
        assert!(!f.trusts(Agent::Claude, Path::new("/src")));
        write(
            &f.claude,
            r#"{"projects":{"/src/shop":{"hasTrustDialogAccepted":"#,
        );
        assert!(!f.trusts(Agent::Claude, root));
    }

    #[test]
    fn codex_trust_is_read_from_its_projects() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let f = files(tmp.path());
        let root = Path::new(ROOT);
        assert!(!f.trusts(Agent::Codex, root));
        write(
            &f.codex,
            "[tui]\nx = 1\n\n[projects.\"/src/shop\"]\ntrust_level = \"trusted\"\n\n[projects.\"/src/other\"]\ntrust_level = \"untrusted\"\n",
        );
        assert!(f.trusts(Agent::Codex, root));
        assert!(!f.trusts(Agent::Codex, Path::new("/src/other")));
        assert!(!f.trusts(Agent::Codex, Path::new("/src/none")));
        write(&f.codex, "[projects.\"/src/shop\"\ntrust_level = ");
        assert!(!f.trusts(Agent::Codex, root));
    }

    #[test]
    fn only_untrusting_agents_get_a_line() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let f = files(tmp.path());
        let root = Path::new(ROOT);
        write(
            &f.claude,
            r#"{"projects":{"/src/shop":{"hasTrustDialogAccepted":true}}}"#,
        );
        assert_eq!(
            untrusted_lines(&f, &[Agent::Claude, Agent::Codex], root),
            [
                "codex does not trust /src/shop yet: open codex there once and accept the trust prompt; that covers every kitchn worktree of this repository."
            ]
        );
        assert!(untrusted_lines(&f, &[Agent::Claude], root).is_empty());
        assert!(untrusted_lines(&f, &[], root).is_empty());
    }

    #[test]
    fn the_main_checkout_is_the_first_worktree_listed() {
        let list = "worktree /src/shop\nHEAD 1a2b\nbranch refs/heads/main\n\nworktree /h/worktrees/shop/i3\nHEAD 3c4d\nbranch refs/heads/d/fix\n";
        assert_eq!(main_checkout(list), Some(PathBuf::from("/src/shop")));
        assert_eq!(main_checkout(""), None);
        assert_eq!(main_checkout("worktree \n"), None);
        assert_eq!(main_checkout("fatal: not a git repository\n"), None);
    }

    #[test]
    fn station_agents_cover_every_post_and_the_inspector() {
        // Defaults: claude everywhere but the expediter (codex).
        assert_eq!(
            station_agents(&Config::default()),
            [Agent::Claude, Agent::Codex]
        );
        // Every post on claude, inspector included: codex is not used.
        let mut c = Config::default();
        for post in Post::ALL {
            c.stations.get_mut(post).agent = Some(Agent::Claude);
        }
        assert_eq!(station_agents(&c), [Agent::Claude]);
        // An unset inspector takes the agent other than the cook's.
        c.stations.inspector.agent = None;
        assert_eq!(station_agents(&c), [Agent::Claude, Agent::Codex]);
    }
}
