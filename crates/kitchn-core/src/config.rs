//! kitchn's settings: `<home>/config.json`, written by `kitchn setup` and
//! edited with `kitchn config edit`. Environment variables override them.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::home::Home;
use crate::task::Agent;

/// kitchn's settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct Config {
    /// The owner's name, as briefs and messages use it ("ask Dana").
    pub owner: String,
    /// New branches start with this (`dana/`). `KR_BRANCH_PREFIX` overrides.
    pub branch_prefix: String,
    /// The agent that cooks unless told otherwise.
    pub default_agent: Agent,
    /// Warn and clean below this many GB free. `KR_MIN_FREE_GB` overrides.
    pub min_free_gb: u64,
    /// Line tables instead of full debug info in cooks' Rust builds.
    /// `KR_LEAN_DEBUG` overrides.
    pub lean_debug: bool,
    /// The board's share of a sous-chef tab, in percent (the agent gets the
    /// rest, below it).
    pub board_share: u8,
    /// Parallel compile jobs per agent tab (`CARGO_BUILD_JOBS`); 0: half the cores.
    pub build_jobs: u16,
    /// Parallel tests per test binary (`RUST_TEST_THREADS`); 0: a quarter of the cores.
    pub test_threads: u16,
    /// A process a task launched that runs longer than this is reported to
    /// its sous-chef (once); 0: never. Nothing is stopped automatically.
    pub process_alert_minutes: u32,
    /// A working cook with no ping, screen change or question for this long
    /// is asked for a status; still quiet after as long again, its sous-chef
    /// is told. 0: never.
    pub quiet_minutes: u32,
    /// The GitHub account (`gh auth status`) kitchn and its agents use;
    /// none: gh's active account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gh_user: Option<String>,
    /// Per-project overrides, by the checkout's folder name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, ProjectConfig>,
}

/// One project's overrides of [`Config`]; unset fields keep the global value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct ProjectConfig {
    /// The GitHub account for this project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gh_user: Option<String>,
    /// Branch prefix for this project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_prefix: Option<String>,
    /// Default agent for this project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<Agent>,
}

/// Whether `login` can be a GitHub login: letters, digits and single inner
/// dashes, at most 39 characters. kitchn writes it into a script.
#[must_use]
pub fn valid_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 39
        && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !login.starts_with('-')
        && !login.ends_with('-')
        && !login.contains("--")
}

impl Default for Config {
    fn default() -> Self {
        Self {
            owner: "the owner".into(),
            branch_prefix: "kitchn/".into(),
            default_agent: Agent::Claude,
            min_free_gb: 30,
            lean_debug: false,
            board_share: 80,
            build_jobs: 0,
            test_threads: 0,
            process_alert_minutes: 30,
            quiet_minutes: 30,
            gh_user: None,
            projects: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Defaults from git's identity: the first name, and `<name>/` branches.
    #[must_use]
    pub fn from_git() -> Self {
        let name = Command::new("git")
            .args(["config", "--global", "user.name"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default();
        Self::for_name(&name)
    }

    /// Defaults for an owner called `name` (empty: generic ones).
    #[must_use]
    pub fn for_name(name: &str) -> Self {
        let first = name.split_whitespace().next().unwrap_or_default();
        if first.is_empty() {
            return Self::default();
        }
        let prefix: String = first
            .to_lowercase()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        Self {
            owner: first.to_owned(),
            branch_prefix: if prefix.is_empty() {
                "kitchn/".into()
            } else {
                format!("{prefix}/")
            },
            ..Self::default()
        }
    }

    /// The settings for `project` (a checkout's folder name): its overrides
    /// on top of the global ones.
    #[must_use]
    pub fn for_project(&self, project: &str) -> Self {
        let mut c = self.clone();
        if let Some(p) = self.projects.get(project) {
            if p.gh_user.is_some() {
                c.gh_user.clone_from(&p.gh_user);
            }
            if let Some(b) = &p.branch_prefix {
                c.branch_prefix.clone_from(b);
            }
            if let Some(a) = p.default_agent {
                c.default_agent = a;
            }
        }
        c
    }

    /// Compile jobs per tab: the setting, else half of `cores` (at least 2).
    #[must_use]
    pub fn jobs(&self, cores: u16) -> u16 {
        if self.build_jobs > 0 {
            self.build_jobs
        } else {
            (cores / 2).max(2)
        }
    }

    /// Test threads per test binary: the setting, else a quarter of `cores`
    /// (at least 2).
    #[must_use]
    pub fn threads(&self, cores: u16) -> u16 {
        if self.test_threads > 0 {
            self.test_threads
        } else {
            (cores / 4).max(2)
        }
    }

    /// Refuses settings kitchn cannot use safely.
    ///
    /// # Errors
    /// [`Error::Invalid`] naming the bad value.
    pub fn validate(&self) -> Result<()> {
        let users = self
            .gh_user
            .iter()
            .chain(self.projects.values().filter_map(|p| p.gh_user.as_ref()));
        for u in users {
            if !valid_login(u) {
                return Err(Error::Invalid(format!("{u:?} is not a GitHub login")));
            }
        }
        Ok(())
    }

    /// The settings file.
    #[must_use]
    pub fn path(home: &Home) -> PathBuf {
        home.root().join("config.json")
    }

    /// The settings: the file, else git's defaults; then the environment.
    ///
    /// # Errors
    /// [`Error::Record`] when the file exists but is not valid JSON.
    pub fn load(home: &Home) -> Result<Self> {
        let mut c = Self::read(home)?;
        c.apply_env(|k| std::env::var(k).ok());
        Ok(c)
    }

    /// The settings as stored (the file, else git's defaults), without
    /// environment overrides: what an editor of the file starts from.
    ///
    /// # Errors
    /// [`Error::Record`] when the file exists but is not valid JSON;
    /// [`Error::Invalid`] when a value is unusable.
    pub fn read(home: &Home) -> Result<Self> {
        let path = Self::path(home);
        let c = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|source| Error::Record {
                path: path.clone(),
                source,
            })?,
            Err(_) => Self::from_git(),
        };
        c.validate()?;
        Ok(c)
    }

    /// Environment overrides, read through `var`.
    pub fn apply_env(&mut self, var: impl Fn(&str) -> Option<String>) {
        if let Some(p) = var("KR_BRANCH_PREFIX").filter(|v| !v.is_empty()) {
            self.branch_prefix = p;
        }
        if let Some(gb) = var("KR_MIN_FREE_GB").and_then(|v| v.parse().ok()) {
            self.min_free_gb = gb;
        }
        if var("KR_LEAN_DEBUG").is_some_and(|v| !v.is_empty()) {
            self.lean_debug = true;
        }
    }

    /// Writes the settings, readable and stable for an editor.
    ///
    /// # Errors
    /// [`Error::Write`] when the file cannot be written.
    pub fn save(&self, home: &Home) -> Result<PathBuf> {
        let path = Self::path(home);
        write_json(&path, self)?;
        Ok(path)
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|source| Error::Write {
            path: dir.to_path_buf(),
            source,
        })?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|source| Error::Record {
        path: path.to_path_buf(),
        source,
    })?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text + "\n").map_err(|source| Error::Write {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| Error::Write {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_from_a_name() {
        let c = Config::for_name("Dana Q. Smith");
        assert_eq!(
            (c.owner.as_str(), c.branch_prefix.as_str()),
            ("Dana", "dana/")
        );
        assert_eq!(Config::for_name("  "), Config::default());
        assert_eq!(Config::for_name("Zoë").branch_prefix, "zo/");
    }

    #[test]
    fn file_round_trips_and_fills_missing_fields() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        fs::write(Config::path(&home), r#"{"owner":"Dana","minFreeGb":50}"#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let c = Config::read(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (c.owner.as_str(), c.min_free_gb, c.branch_prefix.as_str()),
            ("Dana", 50, "kitchn/")
        );
        c.save(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            fs::read_to_string(Config::path(&home))
                .unwrap_or_default()
                .contains("\"branchPrefix\": \"kitchn/\"")
        );
    }

    #[test]
    fn project_overrides_only_what_they_set() {
        let mut c = Config::for_name("Dana");
        c.projects.insert(
            "eu".into(),
            ProjectConfig {
                gh_user: Some("dana-work".into()),
                default_agent: Some(Agent::Codex),
                ..ProjectConfig::default()
            },
        );
        let eu = c.for_project("eu");
        assert_eq!(
            (
                eu.gh_user.as_deref(),
                eu.default_agent,
                eu.branch_prefix.as_str()
            ),
            (Some("dana-work"), Agent::Codex, "dana/")
        );
        assert_eq!(c.for_project("other").gh_user, None);
        let text = serde_json::to_string(&c).unwrap_or_default();
        assert!(
            text.contains(r#""projects":{"eu":{"ghUser":"dana-work","defaultAgent":"codex"}}"#),
            "{text}"
        );
    }

    #[test]
    fn job_limits_follow_the_cores_unless_set() {
        let mut c = Config::default();
        assert_eq!((c.jobs(12), c.threads(12)), (6, 3));
        assert_eq!((c.jobs(1), c.threads(1)), (2, 2));
        c.build_jobs = 3;
        c.test_threads = 1;
        assert_eq!((c.jobs(12), c.threads(12)), (3, 1));
    }

    #[test]
    fn logins_are_checked() {
        for ok in ["lemarier", "david-crabnebula", "a1"] {
            assert!(valid_login(ok), "{ok}");
        }
        for bad in [
            "",
            "-a",
            "a-",
            "a--b",
            "a b",
            "a;rm",
            "a\"b",
            &"x".repeat(40),
        ] {
            assert!(!valid_login(bad), "{bad}");
        }
        let mut c = Config::default();
        c.projects.insert(
            "p".into(),
            ProjectConfig {
                gh_user: Some("x$(id)".into()),
                ..ProjectConfig::default()
            },
        );
        assert!(c.validate().is_err());
    }

    #[test]
    fn bad_file_is_an_error_and_env_overrides() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        fs::write(Config::path(&home), "{not json").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(Config::load(&home).is_err() && Config::read(&home).is_err());
        let mut c = Config::default();
        c.apply_env(|k| match k {
            "KR_BRANCH_PREFIX" => Some("x/".into()),
            "KR_MIN_FREE_GB" => Some("12".into()),
            "KR_LEAN_DEBUG" => Some("1".into()),
            _ => None,
        });
        assert_eq!(
            (c.branch_prefix.as_str(), c.min_free_gb, c.lean_debug),
            ("x/", 12, true)
        );
    }
}
