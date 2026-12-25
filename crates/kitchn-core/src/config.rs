//! kitchn's settings: `<home>/config.json`, written by `kitchn setup` and
//! edited with `kitchn config edit`. Environment variables override them.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::home::Home;
use crate::identity::CommitIdentity;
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
    /// Which agent and model work each post.
    #[serde(skip_serializing_if = "Stations::is_unset")]
    pub stations: Stations,
    /// Below this many GB free (or a tenth of the disk), idle build output
    /// is trimmed after 15 minutes, largest first. `KR_MIN_FREE_GB`
    /// overrides.
    pub min_free_gb: u64,
    /// Below this many GB free, the sous-chefs and the board are warned with
    /// the biggest consumers.
    pub disk_floor_gb: u64,
    /// Build output in a worktree no agent or process works in, and with no
    /// file changed for this many hours, is trimmed; 0: never.
    pub trim_idle_hours: u32,
    /// A finished cook whose branch is pushed and this many days old is
    /// offered to the owner for release; 0: only merged or closed ones.
    pub release_after_days: u32,
    /// Line tables instead of full debug info in cooks' Rust builds.
    /// `KR_LEAN_DEBUG` overrides.
    pub lean_debug: bool,
    /// Where each repository's kept warm build output lives, the seed a new
    /// worktree's `target/` is cloned from: `<dir>/<project>/<repo>/`. None:
    /// `<home>/warm` ([`Config::warm_dir`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warm_dir: Option<PathBuf>,
    /// The board's share of a sous-chef tab, in percent (the agent gets the
    /// rest, below it).
    pub board_share: u8,
    /// Parallel compile jobs per agent tab (`CARGO_BUILD_JOBS`); 0: the
    /// cores shared among [`Config::max_active_agents`] agents, at least 2.
    pub build_jobs: u16,
    /// Parallel tests per test binary (`RUST_TEST_THREADS`); 0: a quarter of the cores.
    pub test_threads: u16,
    /// At most this many agents work at once; more wait in kitchn's queue
    /// until one finishes. 0: half the cores, at least 2.
    pub max_active_agents: u16,
    /// The 1-minute load average per core, in percent, above which new
    /// agents wait in the queue and, once it lasts
    /// [`Config::slow_after_minutes`], cooks' builds are slowed. 0: never.
    pub load_threshold_percent: u16,
    /// How long the load stays above its threshold before kitchn slows a
    /// cook's builds, in minutes (at least 1).
    pub slow_after_minutes: u16,
    /// A process a task launched that runs longer than this is reported to
    /// its sous-chef (once); 0: never. Nothing is stopped automatically.
    pub process_alert_minutes: u32,
    /// A running background job (`kitchn job`) whose log has not changed
    /// for this long shows quiet on the board, and its sous-chef is told
    /// once; 0: never.
    pub job_quiet_minutes: u32,
    /// A working cook with no ping, screen change or question for this long
    /// is asked for a status; still quiet after as long again, its sous-chef
    /// is told. 0: never.
    pub quiet_minutes: u32,
    /// How many minutes of checks a cook runs on its own machine; checks
    /// that take longer are left to CI and named in its report. kitchn
    /// land still runs the repository's full checks before landing.
    pub local_check_minutes: u32,
    /// When an agent kitchn launched ends a turn by asking something in its
    /// terminal without `kitchn ask`, its stop hook sends it back once to
    /// ask through kitchn. Off: never sent back.
    pub ask_guard: bool,
    /// Each project memory file's size cap, in bytes: over it, accepting an
    /// entry is refused and briefs include only this much.
    pub memory_max_bytes: u64,
    /// Whether the heartbeat starts a commis to refresh a project's accepted
    /// context once it is stale. Off: only `kitchn context` makes one.
    pub context_refresh: bool,
    /// The accepted context is stale this many commits behind its branch.
    pub context_refresh_commits: u32,
    /// Or this many days old with any new commit on its branch.
    pub context_refresh_days: u32,
    /// kitchn compacts a sous-chef's conversation at a quiet moment once
    /// its context is this full, in percent of what its agent reports as
    /// the window (at most 100). 0: never.
    pub compact_at_percent: u8,
    /// The GitHub account (`kitchn account list`) kitchn and its agents use;
    /// none: a project on GitHub starts nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gh_user: Option<String>,
    /// The most a headless Claude run (expediter, commis, inspector) may
    /// spend, in US dollars, passed as `--max-budget-usd`; none: no cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headless_budget_usd: Option<UsdBudget>,
    /// Who commits are by, with `gh_user` the identity (`kitchn identity`);
    /// none: git's own settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitIdentity>,
    /// What gh is in workers' tabs (not the sous-chef's).
    pub workers_gh: WorkersGh,
    /// Skills the briefs tell agents to use (`drafting`, …); a project's list
    /// replaces this one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Names that must never leave the house (clients, customers): `kitchn
    /// land` refuses a commit whose message or added lines contain one, case
    /// ignored. Empty by default.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deny_names: Vec<String>,
    /// The command `kitchn land` runs, with `sh -c` in a clean checkout of
    /// the head, when the repository's justfile has no `check` recipe;
    /// none: such a repository does not land.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_command: Option<String>,
    /// The fast check `kitchn land` runs, with `sh -c` in a clean checkout,
    /// on every commit before the pass; none: format and build in a Rust
    /// repository, nothing elsewhere. Blank turns it off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_check_command: Option<String>,
    /// The most tasks one `kitchn land` lands together. At least 1.
    pub land_batch: u8,
    /// The longest one `kitchn land` runs, checks and pass included: past
    /// it, what still runs is stopped and nothing is pushed. At least 1.
    pub land_minutes: u32,
    /// Per-project overrides, by the checkout's folder name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, ProjectConfig>,
}

/// What gh is in workers' tabs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkersGh {
    /// gh as the project's account, like the sous-chef's.
    #[default]
    Account,
    /// A gh with no account: workers cannot reach GitHub through it.
    None,
}

/// Who works one post: an agent and, optionally, its model. Unset fields
/// fall back (project → global → kitchn's default).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct Station {
    /// claude or codex.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<Agent>,
    /// Passed to the agent as `--model`, as written; [`AGENT_DEFAULT`]
    /// passes none and [`KITCHN_DEFAULT`] kitchn's default, neither taking
    /// a model from the global station.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How many subagents the post's agent may run at once (Claude's
    /// `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS`, Codex's
    /// `agents.max_concurrent_threads_per_session`); unset:
    /// [`DEFAULT_SUBAGENT_CAP`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_cap: Option<u8>,
}

/// How many subagents an agent may run at once when no station sets it.
pub const DEFAULT_SUBAGENT_CAP: u8 = 3;

/// The most subagents a station may allow at once.
pub const MAX_SUBAGENT_CAP: u8 = 16;

/// The `model` stored for "the agent's own default": unlike an unset model
/// it takes neither the global station's nor kitchn's default, and no
/// `--model` is passed.
pub const AGENT_DEFAULT: &str = "default";

/// The `model` stored for "kitchn's default": like an unset model it passes
/// kitchn's default for the post and the agent that runs it, but it does
/// not take the global station's. A project stores it to set aside a global
/// model; it also stands where the agent is not known yet (the inspector).
pub const KITCHN_DEFAULT: &str = "kitchn";

/// The model kitchn passes to Codex at every post when no setting names one.
pub const CODEX_DEFAULT_MODEL: &str = "gpt-6-sol";

/// The model kitchn passes to Codex at the quick station when no setting
/// names one: Codex's fast model for easier tasks.
pub const CODEX_QUICK_MODEL: &str = "gpt-6-luna";

impl Station {
    /// `self`, with `over`'s fields where set.
    #[must_use]
    pub fn overridden_by(&self, over: &Self) -> Self {
        Self {
            agent: over.agent.or(self.agent),
            model: over.model.clone().or_else(|| self.model.clone()),
            subagent_cap: over.subagent_cap.or(self.subagent_cap),
        }
    }

    fn is_unset(&self) -> bool {
        self.agent.is_none() && self.model.is_none() && self.subagent_cap.is_none()
    }
}

/// A post in the brigade, each with its [`Station`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Post {
    /// The project's coordinator.
    SousChef,
    /// Writes code for an issue (and its fix rounds).
    Cook,
    /// Checks a finished result, read only.
    Inspector,
    /// Reviews pull requests.
    Expediter,
    /// Researches a question.
    Commis,
    /// Plans and keeps issues tidy.
    Gardener,
    /// Reads the commits about to be pushed and judges their history.
    Pass,
    /// Mechanical steps on a cook's branch (`kitchn fix --quick`,
    /// `kitchn tell --quick`), on a fast model with the cook's agent.
    Quick,
}

impl Post {
    /// Every post, in the brigade's order.
    pub const ALL: [Self; 8] = [
        Self::SousChef,
        Self::Cook,
        Self::Inspector,
        Self::Expediter,
        Self::Commis,
        Self::Gardener,
        Self::Pass,
        Self::Quick,
    ];

    /// Its name on screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SousChef => "Sous-chef",
            Self::Cook => "Cook",
            Self::Inspector => "Inspector",
            Self::Expediter => "Expediter",
            Self::Commis => "Commis",
            Self::Gardener => "Gardener",
            Self::Pass => "Pass",
            Self::Quick => "Quick",
        }
    }

    /// What it does, in one line.
    #[must_use]
    pub const fn what(self) -> &'static str {
        match self {
            Self::SousChef => "Coordinates the project in its tab, under the board.",
            Self::Cook => "Writes the code for a task, and its fix rounds.",
            Self::Inspector => "Checks a finished result, read only.",
            Self::Expediter => "Reviews pull requests.",
            Self::Commis => "Researches a question.",
            Self::Gardener => "Plans and keeps issues tidy.",
            Self::Pass => "Reads the commits about to land and judges their history.",
            Self::Quick => "Mechanical steps on a cook's branch, on a fast model.",
        }
    }

    /// The model kitchn passes to `agent` at this post when no setting
    /// names one. Haiku is never a default.
    #[must_use]
    pub const fn default_model(self, agent: Agent) -> &'static str {
        match (agent, self) {
            (Agent::Codex, Self::Quick) => CODEX_QUICK_MODEL,
            (
                Agent::Codex,
                Self::SousChef
                | Self::Cook
                | Self::Inspector
                | Self::Expediter
                | Self::Commis
                | Self::Gardener
                | Self::Pass,
            ) => CODEX_DEFAULT_MODEL,
            (Agent::Claude, Self::SousChef | Self::Cook | Self::Inspector) => "opus",
            (
                Agent::Claude,
                Self::Expediter | Self::Commis | Self::Gardener | Self::Pass | Self::Quick,
            ) => "sonnet",
        }
    }

    /// The arguments kitchn adds for `agent` at this post, after its model:
    /// Claude's low effort at the quick station. Claude Code has no fast
    /// mode flag; Codex is given its quick model alone.
    #[must_use]
    pub fn extra_args(self, agent: Agent) -> Vec<String> {
        match (agent, self) {
            (Agent::Claude, Self::Quick) => vec!["--effort".to_owned(), "low".to_owned()],
            (Agent::Codex, _)
            | (
                Agent::Claude,
                Self::SousChef
                | Self::Cook
                | Self::Inspector
                | Self::Expediter
                | Self::Commis
                | Self::Gardener
                | Self::Pass,
            ) => Vec::new(),
        }
    }

    /// Which agent it takes when neither a station nor kitchn names one
    /// ([`Self::default_agent`] is `None`), in a word or two.
    #[must_use]
    pub const fn unset_agent(self) -> &'static str {
        match self {
            Self::Quick => "cook's",
            Self::SousChef
            | Self::Cook
            | Self::Inspector
            | Self::Expediter
            | Self::Commis
            | Self::Gardener
            | Self::Pass => "other",
        }
    }

    /// kitchn's agent for it when no station sets one: `None` for the
    /// inspector, which takes the agent that did not write the result, and
    /// for the quick station, which takes the agent of the cook it serves.
    #[must_use]
    pub const fn default_agent(self) -> Option<Agent> {
        match self {
            Self::Inspector | Self::Quick => None,
            Self::Expediter => Some(Agent::Codex),
            Self::SousChef | Self::Cook | Self::Commis | Self::Gardener | Self::Pass => {
                Some(Agent::Claude)
            }
        }
    }
}

impl Post {
    /// The station a task's worker works at; `None` for the issue drafter,
    /// which has none.
    #[must_use]
    pub const fn of_role(role: crate::task::Role) -> Option<Self> {
        match role {
            crate::task::Role::Cook => Some(Self::Cook),
            crate::task::Role::Expediter => Some(Self::Expediter),
            crate::task::Role::Commis => Some(Self::Commis),
            crate::task::Role::Gardener => Some(Self::Gardener),
            crate::task::Role::Inspector => Some(Self::Inspector),
            crate::task::Role::Drafter => None,
        }
    }
}

/// Every post's station.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct Stations {
    /// The sous-chef. Claude resumes it by the session id kitchn gives it;
    /// Codex by the session kitchn finds in `~/.codex/sessions`.
    #[serde(skip_serializing_if = "Station::is_unset")]
    pub sous_chef: Station,
    /// Cooks and their fix rounds.
    #[serde(skip_serializing_if = "Station::is_unset")]
    pub cook: Station,
    /// Inspectors (default: the agent that did not write the result).
    #[serde(skip_serializing_if = "Station::is_unset")]
    pub inspector: Station,
    /// PR reviewers.
    #[serde(skip_serializing_if = "Station::is_unset")]
    pub expediter: Station,
    /// Researchers.
    #[serde(skip_serializing_if = "Station::is_unset")]
    pub commis: Station,
    /// Issue upkeep.
    #[serde(skip_serializing_if = "Station::is_unset")]
    pub gardener: Station,
    /// The pass: judges a history before it is pushed.
    #[serde(skip_serializing_if = "Station::is_unset")]
    pub pass: Station,
    /// Mechanical steps (default: the cook's agent, on its fast model).
    #[serde(skip_serializing_if = "Station::is_unset")]
    pub quick: Station,
}

impl Stations {
    /// The station of `post`.
    #[must_use]
    pub const fn get(&self, post: Post) -> &Station {
        match post {
            Post::SousChef => &self.sous_chef,
            Post::Cook => &self.cook,
            Post::Inspector => &self.inspector,
            Post::Expediter => &self.expediter,
            Post::Commis => &self.commis,
            Post::Gardener => &self.gardener,
            Post::Pass => &self.pass,
            Post::Quick => &self.quick,
        }
    }

    /// The station of `post`, to edit.
    pub const fn get_mut(&mut self, post: Post) -> &mut Station {
        match post {
            Post::SousChef => &mut self.sous_chef,
            Post::Cook => &mut self.cook,
            Post::Inspector => &mut self.inspector,
            Post::Expediter => &mut self.expediter,
            Post::Commis => &mut self.commis,
            Post::Gardener => &mut self.gardener,
            Post::Pass => &mut self.pass,
            Post::Quick => &mut self.quick,
        }
    }

    /// `self`, each station overridden by `over`'s where set.
    #[must_use]
    pub fn overridden_by(&self, over: &Self) -> Self {
        Self {
            sous_chef: self.sous_chef.overridden_by(&over.sous_chef),
            cook: self.cook.overridden_by(&over.cook),
            inspector: self.inspector.overridden_by(&over.inspector),
            expediter: self.expediter.overridden_by(&over.expediter),
            commis: self.commis.overridden_by(&over.commis),
            gardener: self.gardener.overridden_by(&over.gardener),
            pass: self.pass.overridden_by(&over.pass),
            quick: self.quick.overridden_by(&over.quick),
        }
    }

    /// What `self` sets that `base` does not already have: a project's
    /// overrides, from its effective stations and the global ones.
    #[must_use]
    pub fn beyond(&self, base: &Self) -> Self {
        let d = |a: &Station, b: &Station| Station {
            agent: a.agent.filter(|x| Some(*x) != b.agent),
            model: a.model.clone().filter(|x| Some(x) != b.model.as_ref()),
            subagent_cap: a.subagent_cap.filter(|x| Some(*x) != b.subagent_cap),
        };
        Self {
            sous_chef: d(&self.sous_chef, &base.sous_chef),
            cook: d(&self.cook, &base.cook),
            inspector: d(&self.inspector, &base.inspector),
            expediter: d(&self.expediter, &base.expediter),
            commis: d(&self.commis, &base.commis),
            gardener: d(&self.gardener, &base.gardener),
            pass: d(&self.pass, &base.pass),
            quick: d(&self.quick, &base.quick),
        }
    }

    /// Whether nothing is set.
    #[must_use]
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

/// One project's overrides of [`Config`]; unset fields keep the global value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct ProjectConfig {
    /// The GitHub account for this project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gh_user: Option<String>,
    /// Who this project's commits are by.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitIdentity>,
    /// What gh is in this project's workers' tabs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workers_gh: Option<WorkersGh>,
    /// Branch prefix for this project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_prefix: Option<String>,
    /// This project's stations, over the global ones.
    #[serde(skip_serializing_if = "Stations::is_unset")]
    pub stations: Stations,
    /// Skills for this project's agents, instead of the global list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    /// A worktree whose build output the disk pass never trims: the
    /// project's warm build, kept as a seed for new cooks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warm_target: Option<PathBuf>,
    /// This project's check command for `kitchn land`, over the global one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_command: Option<String>,
    /// This project's budget of local checks, in minutes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_check_minutes: Option<u32>,
    /// This project's per-commit check, over the global one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_check_command: Option<String>,
    /// The guide this project's reviews follow: a skill name or a file's
    /// absolute path. kitchn only names it in review briefs; it never
    /// copies it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_guide: Option<ReviewGuide>,
}

/// A project's review guide: how its reviews sound and what counts as a
/// finding there. Stored as one string: an absolute path is a file, any
/// other value a skill's name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ReviewGuide {
    /// A skill the reviewing agent has installed, by name.
    Skill(String),
    /// A file the reviewer reads where it is.
    File(PathBuf),
}

impl ReviewGuide {
    /// What a review brief tells `agent` to do with the guide before it
    /// reads the diff.
    #[must_use]
    pub fn instruction(&self, agent: Agent) -> String {
        match (self, agent) {
            (Self::Skill(name), Agent::Claude) => format!(
                "Load the skill `{name}` with your Skill tool, as it is installed in your own skills, before you read the diff."
            ),
            (Self::Skill(name), Agent::Codex) => format!(
                "Use the skill `{name}` from your own installed skills (read its `SKILL.md`) before you read the diff."
            ),
            (Self::File(path), Agent::Claude | Agent::Codex) => format!(
                "Read the file `{}` where it is, before you read the diff. Do not copy it.",
                path.display()
            ),
        }
    }
}

impl std::fmt::Display for ReviewGuide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Skill(name) => f.write_str(name),
            Self::File(path) => write!(f, "{}", path.display()),
        }
    }
}

impl std::str::FromStr for ReviewGuide {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let s = s.trim();
        if s.starts_with('/') {
            return Ok(Self::File(PathBuf::from(s)));
        }
        let skill_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.');
        if s.is_empty() || s.len() > 64 || s.starts_with(['-', '.']) || !s.chars().all(skill_char) {
            return Err(Error::Invalid(format!(
                "{s:?} is not a review guide: give a skill's name or a file's absolute path"
            )));
        }
        Ok(Self::Skill(s.to_owned()))
    }
}

impl TryFrom<String> for ReviewGuide {
    type Error = Error;

    fn try_from(s: String) -> Result<Self> {
        s.parse()
    }
}

impl From<ReviewGuide> for String {
    fn from(g: ReviewGuide) -> Self {
        g.to_string()
    }
}

/// A spending cap in US dollars, as written in the settings (`"2.50"`):
/// digits, then at most two decimals, above zero. Kept as text, the form
/// `--max-budget-usd` takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct UsdBudget(String);

impl UsdBudget {
    /// The amount as the agent's flag takes it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for UsdBudget {
    type Error = String;

    fn try_from(s: String) -> std::result::Result<Self, Self::Error> {
        let (whole, cents) = s.split_once('.').unwrap_or((&s, ""));
        let digits = |p: &str| p.chars().all(|c| c.is_ascii_digit());
        let shaped = !whole.is_empty()
            && whole.len() <= 6
            && digits(whole)
            && cents.len() <= 2
            && digits(cents)
            // A dot needs cents after it: "2." is no amount.
            && (!s.contains('.') || !cents.is_empty());
        let above_zero = s.chars().any(|c| c.is_ascii_digit() && c != '0');
        if shaped && above_zero {
            Ok(Self(s))
        } else {
            Err(format!(
                "{s:?} is not a dollar amount above zero, such as \"2.50\""
            ))
        }
    }
}

impl From<UsdBudget> for String {
    fn from(b: UsdBudget) -> Self {
        b.0
    }
}

/// Whether `s` looks like a model name (`claude-opus-5-5`, `gpt-5.5`,
/// `opus`): it is passed to the agent as one argument.
#[must_use]
pub fn valid_model(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':' | '[' | ']'))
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
            stations: Stations::default(),
            min_free_gb: 50,
            disk_floor_gb: 10,
            trim_idle_hours: 2,
            release_after_days: 3,
            lean_debug: false,
            warm_dir: None,
            board_share: 80,
            build_jobs: 0,
            test_threads: 0,
            max_active_agents: 0,
            load_threshold_percent: 150,
            slow_after_minutes: 3,
            process_alert_minutes: 30,
            job_quiet_minutes: 30,
            quiet_minutes: 30,
            local_check_minutes: 15,
            ask_guard: true,
            memory_max_bytes: 4096,
            context_refresh: true,
            context_refresh_commits: 50,
            context_refresh_days: 14,
            compact_at_percent: 60,
            gh_user: None,
            headless_budget_usd: None,
            commit: None,
            workers_gh: WorkersGh::Account,
            skills: Vec::new(),
            deny_names: Vec::new(),
            check_command: None,
            commit_check_command: None,
            land_batch: 8,
            land_minutes: 120,
            projects: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Defaults from git's identity: the first name, and `<name>/` branches.
    #[must_use]
    pub fn from_git() -> Self {
        Self::for_name(&git_user_name())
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
            if p.commit.is_some() {
                c.commit.clone_from(&p.commit);
            }
            if let Some(w) = p.workers_gh {
                c.workers_gh = w;
            }
            if let Some(b) = &p.branch_prefix {
                c.branch_prefix.clone_from(b);
            }
            c.stations = c.stations.overridden_by(&p.stations);
            if let Some(s) = &p.skills {
                c.skills.clone_from(s);
            }
            if p.check_command.is_some() {
                c.check_command.clone_from(&p.check_command);
            }
            if let Some(m) = p.local_check_minutes {
                c.local_check_minutes = m;
            }
            if p.commit_check_command.is_some() {
                c.commit_check_command.clone_from(&p.commit_check_command);
            }
        }
        c
    }

    /// The agent and model for `post`: the station's, else kitchn's default
    /// agent for that post (`None` for the inspector: the agent that did not
    /// write the result, so each checks the other).
    #[must_use]
    pub fn station(&self, post: Post) -> (Option<Agent>, Option<String>) {
        let s = self.stations.get(post);
        let model = s
            .model
            .clone()
            .filter(|m| m != AGENT_DEFAULT && m != KITCHN_DEFAULT);
        (s.agent.or(post.default_agent()), model)
    }

    /// The agent and model a worker at `post` runs: `agent` and `model`
    /// given on the command line, else the station's, else kitchn's
    /// defaults (`fallback` when the post has no default agent). The
    /// station's model is taken only when its agent is the one chosen; a
    /// model left unset, or one meant for the other agent, is kitchn's
    /// default for the chosen agent, as is [`KITCHN_DEFAULT`]. `None` only
    /// when a setting asks for the agent's own default ([`AGENT_DEFAULT`]).
    #[must_use]
    pub fn worker(
        &self,
        post: Post,
        agent: Option<Agent>,
        model: Option<String>,
        fallback: Agent,
    ) -> (Agent, Option<String>) {
        let s = self.stations.get(post);
        let station_agent = s.agent.or(post.default_agent());
        let chosen = agent.or(station_agent).unwrap_or(fallback);
        let fits = station_agent.is_none_or(|a| a == chosen);
        let model = model.or_else(|| match s.model.as_deref() {
            Some(AGENT_DEFAULT) if fits => None,
            Some(m) if fits && m != KITCHN_DEFAULT => Some(m.to_owned()),
            Some(_) | None => Some(post.default_model(chosen).to_owned()),
        });
        (chosen, model)
    }

    /// The cook's agent: its station's, else claude.
    #[must_use]
    pub fn cook_agent(&self) -> Agent {
        self.station(Post::Cook).0.unwrap_or(Agent::Claude)
    }

    /// How many subagents an agent at `post` may run at once: its
    /// station's cap, else [`DEFAULT_SUBAGENT_CAP`]. `None` (the issue
    /// drafter, which has no station) takes the default.
    #[must_use]
    pub fn subagent_cap(&self, post: Option<Post>) -> u8 {
        post.and_then(|p| self.stations.get(p).subagent_cap)
            .unwrap_or(DEFAULT_SUBAGENT_CAP)
    }

    /// How many agents may work at once on `cores` cores: the setting, else
    /// half of them (at least 2).
    #[must_use]
    pub fn max_agents(&self, cores: u16) -> u16 {
        if self.max_active_agents > 0 {
            self.max_active_agents
        } else {
            (cores / 2).max(2)
        }
    }

    /// Compile jobs per tab: the setting, else `cores` shared among
    /// [`Config::max_agents`] agents (at least 2).
    #[must_use]
    pub fn jobs(&self, cores: u16) -> u16 {
        if self.build_jobs > 0 {
            self.build_jobs
        } else {
            (cores / self.max_agents(cores).max(1)).max(2)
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
        let all =
            std::iter::once(&self.stations).chain(self.projects.values().map(|p| &p.stations));
        for st in all {
            if let Some(m) = Post::ALL
                .iter()
                .filter_map(|p| st.get(*p).model.as_deref())
                .find(|m| !valid_model(m))
            {
                return Err(Error::Invalid(format!("{m:?} is not a model name")));
            }
        }
        let all =
            std::iter::once(&self.stations).chain(self.projects.values().map(|p| &p.stations));
        for st in all {
            if let Some(cap) = Post::ALL
                .iter()
                .filter_map(|p| st.get(*p).subagent_cap)
                .find(|c| !(1..=MAX_SUBAGENT_CAP).contains(c))
            {
                return Err(Error::Invalid(format!(
                    "subagentCap {cap} is out of range: 1 to {MAX_SUBAGENT_CAP}"
                )));
            }
        }
        if self.slow_after_minutes == 0 {
            return Err(Error::Invalid(
                "slowAfterMinutes must be at least 1; set loadThresholdPercent to 0 to stop slowing builds".into(),
            ));
        }
        if self.memory_max_bytes == 0 {
            return Err(Error::Invalid(
                "memoryMaxBytes is 0: project memory needs room (default 4096)".into(),
            ));
        }
        if self.context_refresh_commits == 0 || self.context_refresh_days == 0 {
            return Err(Error::Invalid(
                "contextRefreshCommits and contextRefreshDays must be at least 1; set contextRefresh to false to stop refreshes".into(),
            ));
        }
        if self.compact_at_percent > 100 {
            return Err(Error::Invalid(
                "compactAtPercent is a percentage, at most 100 (default 60); 0 turns it off".into(),
            ));
        }
        if self.land_minutes == 0 || self.land_batch == 0 {
            return Err(Error::Invalid(
                "landMinutes (default 120) and landBatch (default 8) must be at least 1".into(),
            ));
        }
        if let Some(dir) = self.warm_dir.as_deref().filter(|d| !d.is_absolute()) {
            return Err(Error::Invalid(format!(
                "warmDir {} is not an absolute path",
                dir.display()
            )));
        }
        let users = self
            .gh_user
            .iter()
            .chain(self.projects.values().filter_map(|p| p.gh_user.as_ref()));
        for u in users {
            if !valid_login(u) {
                return Err(Error::Invalid(format!("{u:?} is not a GitHub login")));
            }
        }
        let commits = self
            .commit
            .iter()
            .chain(self.projects.values().filter_map(|p| p.commit.as_ref()));
        for c in commits {
            c.validate()?;
        }
        Ok(())
    }

    /// Where kept warm build output lives: `warmDir`, else `<home>/warm`.
    #[must_use]
    pub fn warm_dir(&self, home: &Home) -> PathBuf {
        self.warm_dir
            .clone()
            .unwrap_or_else(|| home.root().join("warm"))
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
    /// environment overrides: what an editor of the file starts from. An
    /// `owner` or `branchPrefix` the file leaves out comes from git, as it
    /// does when there is no file, so `{}` and no file agree.
    ///
    /// # Errors
    /// [`Error::Record`] when the file exists but is not valid JSON;
    /// [`Error::Invalid`] when a value is unusable.
    pub fn read(home: &Home) -> Result<Self> {
        Self::read_with(home, git_user_name)
    }

    /// [`Config::read`], with git's `user.name` from `git_name`, asked only
    /// when a default needs it.
    fn read_with(home: &Home, git_name: impl FnOnce() -> String) -> Result<Self> {
        let path = Self::path(home);
        let c = match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text, git_name).map_err(|source| Error::Record {
                path: path.clone(),
                source,
            })?,
            Err(_) => Self::for_name(&git_name()),
        };
        c.validate()?;
        Ok(c)
    }

    /// The settings in `text`, with an `owner` or `branchPrefix` it leaves
    /// out taken from `git_name`'s defaults.
    fn parse(text: &str, git_name: impl FnOnce() -> String) -> serde_json::Result<Self> {
        let value: serde_json::Value = serde_json::from_str(text)?;
        let has_owner = value.get("owner").is_some();
        let has_prefix = value.get("branchPrefix").is_some();
        let mut c: Self = serde_json::from_value(value)?;
        if !(has_owner && has_prefix) {
            let git = Self::for_name(&git_name());
            if !has_owner {
                c.owner = git.owner;
            }
            if !has_prefix {
                c.branch_prefix = git.branch_prefix;
            }
        }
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
        crate::private::create_dir_all(dir).map_err(|source| Error::Write {
            path: dir.to_path_buf(),
            source,
        })?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|source| Error::Record {
        path: path.to_path_buf(),
        source,
    })?;
    let tmp = path.with_extension("json.tmp");
    crate::private::write(&tmp, text + "\n").map_err(|source| Error::Write {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| Error::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// git's global `user.name`; empty when git has none or cannot run.
fn git_user_name() -> String {
    Command::new("git")
        .args(["config", "--global", "user.name"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A house in a temporary folder, with `text` as its settings file
    /// (none when `None`).
    fn house(text: Option<&str>) -> (tempfile::TempDir, Home) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        if let Some(text) = text {
            fs::write(Config::path(&home), text).unwrap_or_else(|e| unreachable!("{e}"));
        }
        (tmp, home)
    }

    #[test]
    fn subagent_cap_defaults_to_three_and_follows_the_station() {
        let (_t, home) = house(Some(
            r#"{"stations":{"cook":{"subagentCap":5}},"projects":{"acme":{"stations":{"cook":{"subagentCap":2}}}}}"#,
        ));
        let c = Config::read_with(&home, String::new).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c.subagent_cap(Some(Post::Cook)), 5);
        assert_eq!(c.subagent_cap(Some(Post::SousChef)), DEFAULT_SUBAGENT_CAP);
        assert_eq!(c.subagent_cap(None), DEFAULT_SUBAGENT_CAP);
        assert_eq!(c.for_project("acme").subagent_cap(Some(Post::Cook)), 2);
        assert_eq!(c.for_project("other").subagent_cap(Some(Post::Cook)), 5);
        // A project that repeats the global cap stores nothing of its own.
        let same = c.stations.beyond(&c.stations);
        assert!(same.is_unset());
    }

    #[test]
    fn a_subagent_cap_out_of_range_is_refused() {
        for bad in ["0", "17"] {
            let (_t, home) = house(Some(&format!(
                r#"{{"stations":{{"commis":{{"subagentCap":{bad}}}}}}}"#
            )));
            let err = Config::read_with(&home, String::new)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            assert!(err.contains("subagentCap"), "{bad}: {err}");
        }
        let (_t, home) = house(Some(r#"{"stations":{"commis":{"subagentCap":16}}}"#));
        assert!(Config::read_with(&home, String::new).is_ok());
    }

    #[test]
    fn a_headless_budget_is_unset_by_default_and_read_as_written() {
        assert_eq!(Config::default().headless_budget_usd, None);
        let (_t, home) = house(Some(r#"{"headlessBudgetUsd":"2.50"}"#));
        let c = Config::read_with(&home, String::new).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            c.headless_budget_usd.as_ref().map(UsdBudget::as_str),
            Some("2.50")
        );
        let saved = serde_json::to_value(&c).unwrap_or_default();
        assert_eq!(saved.get("headlessBudgetUsd"), Some(&"2.50".into()));
    }

    #[test]
    fn only_a_dollar_amount_above_zero_is_a_budget() {
        for good in ["1", "2.5", "2.50", "0.01", "100000"] {
            assert!(UsdBudget::try_from(good.to_owned()).is_ok(), "{good}");
        }
        for bad in [
            "", "0", "0.00", "2.", ".5", "2.505", "-1", "1e3", "2,50", "1000000", " 2",
        ] {
            assert!(UsdBudget::try_from(bad.to_owned()).is_err(), "{bad}");
        }
        let (_t, home) = house(Some(r#"{"headlessBudgetUsd":"lots"}"#));
        assert!(Config::read_with(&home, String::new).is_err());
    }

    #[test]
    fn an_empty_file_gives_the_same_defaults_as_no_file() {
        let (_a, none) = house(None);
        let (_b, empty) = house(Some("{}"));
        let missing = Config::read_with(&none, || "Dana Q. Smith".into());
        let blank = Config::read_with(&empty, || "Dana Q. Smith".into());
        let (missing, blank) = (
            missing.unwrap_or_else(|e| unreachable!("{e}")),
            blank.unwrap_or_else(|e| unreachable!("{e}")),
        );
        assert_eq!(blank, missing);
        assert_eq!(
            (blank.owner.as_str(), blank.branch_prefix.as_str()),
            ("Dana", "dana/")
        );
    }

    #[test]
    fn a_partial_file_takes_only_what_it_leaves_out_from_git() {
        let (_t, home) = house(Some(r#"{"owner":"Sam"}"#));
        let c = Config::read_with(&home, || "Dana".into()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (c.owner.as_str(), c.branch_prefix.as_str()),
            ("Sam", "dana/")
        );
        let (_u, home) = house(Some(r#"{"branchPrefix":"acme/"}"#));
        let c = Config::read_with(&home, || "Dana".into()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (c.owner.as_str(), c.branch_prefix.as_str()),
            ("Dana", "acme/")
        );
    }

    #[test]
    fn a_file_with_both_never_asks_git() {
        let (_t, home) = house(Some(r#"{"owner":"Sam","branchPrefix":"sam/"}"#));
        let c = Config::read_with(&home, || unreachable!("git asked"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (c.owner.as_str(), c.branch_prefix.as_str()),
            ("Sam", "sam/")
        );
    }

    #[test]
    fn without_a_git_name_an_empty_file_keeps_generic_defaults() {
        let (_t, home) = house(Some("{}"));
        let c = Config::read_with(&home, String::new).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c, Config::default());
    }

    #[test]
    fn a_broken_or_mistyped_file_is_still_refused() {
        for text in ["{", r#"{"owner": 3}"#, r#"{"branchPrefix": null}"#] {
            let (_t, home) = house(Some(text));
            assert!(
                matches!(
                    Config::read_with(&home, || "Dana".into()),
                    Err(Error::Record { .. })
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn the_warm_dir_is_the_setting_else_under_the_home() {
        let (_t, home) = house(Some("{}"));
        let c = Config::read_with(&home, || "Dana".into()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c.warm_dir(&home), home.root().join("warm"));
        let (_u, home) = house(Some(r#"{"warmDir":"/seeds"}"#));
        let c = Config::read_with(&home, || "Dana".into()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c.warm_dir(&home), Path::new("/seeds"));
    }

    #[test]
    fn a_relative_warm_dir_is_refused() {
        for dir in ["seeds", "./seeds", ""] {
            let (_t, home) = house(Some(&format!(r#"{{"warmDir":"{dir}"}}"#)));
            assert!(
                matches!(
                    Config::read_with(&home, || "Dana".into()),
                    Err(Error::Invalid(m)) if m.contains("warmDir")
                ),
                "{dir:?}"
            );
        }
    }

    #[test]
    fn a_project_skills_list_replaces_the_global_one() {
        let c: Config = serde_json::from_value(serde_json::json!({
            "skills": ["writing"],
            "projects": { "specs": { "skills": ["drafting"] }, "eu": {} }
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c.for_project("specs").skills, ["drafting"]);
        assert_eq!(c.for_project("eu").skills, ["writing"]);
        assert!(Config::default().for_project("x").skills.is_empty());
    }

    #[test]
    fn the_ask_guard_is_on_unless_turned_off() {
        let parse = |v: serde_json::Value| {
            serde_json::from_value::<Config>(v).unwrap_or_else(|e| unreachable!("{e}"))
        };
        assert!(Config::default().ask_guard);
        assert!(parse(serde_json::json!({ "owner": "Dana" })).ask_guard);
        assert!(!parse(serde_json::json!({ "askGuard": false })).ask_guard);
        assert!(serde_json::from_value::<Config>(serde_json::json!({ "askGuard": "no" })).is_err());
    }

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
        let (_t, home) = house(Some(r#"{"owner":"Dana","minFreeGb":50}"#));
        let c = Config::read_with(&home, String::new).unwrap_or_else(|e| unreachable!("{e}"));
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
    fn each_task_role_but_the_drafter_has_a_station() {
        use crate::task::Role;
        assert_eq!(Post::of_role(Role::Cook), Some(Post::Cook));
        assert_eq!(Post::of_role(Role::Inspector), Some(Post::Inspector));
        assert_eq!(Post::of_role(Role::Gardener), Some(Post::Gardener));
        assert_eq!(Post::of_role(Role::Drafter), None, "it has no station");
    }

    #[test]
    fn with_nothing_set_each_post_gets_kitchns_default_model() {
        let c = Config::for_name("Dana");
        let worker = |post| c.worker(post, None, None, Agent::Claude);
        let sonnet = |a| (a, Some("sonnet".to_owned()));
        let opus = (Agent::Claude, Some("opus".to_owned()));
        assert_eq!(worker(Post::SousChef), opus);
        assert_eq!(worker(Post::Cook), opus);
        assert_eq!(worker(Post::Inspector), opus, "fallback claude");
        assert_eq!(worker(Post::Commis), sonnet(Agent::Claude));
        assert_eq!(worker(Post::Gardener), sonnet(Agent::Claude));
        assert_eq!(
            worker(Post::Expediter),
            (Agent::Codex, Some(CODEX_DEFAULT_MODEL.to_owned())),
            "the expediter runs on codex"
        );
        assert_eq!(
            worker(Post::Quick),
            sonnet(Agent::Claude),
            "fallback claude"
        );
        // Every post but the quick one on Codex is gpt-6-sol, and haiku is
        // nobody's default.
        for post in Post::ALL.into_iter().filter(|p| *p != Post::Quick) {
            assert_eq!(post.default_model(Agent::Codex), "gpt-6-sol");
            assert!(!post.default_model(Agent::Claude).contains("haiku"));
            assert_eq!(
                c.worker(post, Some(Agent::Codex), None, Agent::Claude).1,
                Some("gpt-6-sol".to_owned())
            );
        }
    }

    #[test]
    fn a_global_model_wins_over_kitchns_default_and_a_project_over_both() {
        let mut c = Config::for_name("Dana");
        c.stations.commis.model = Some("opus".into());
        c.stations.cook = Station {
            agent: Some(Agent::Codex),
            model: None,
            subagent_cap: None,
        };
        assert_eq!(
            c.worker(Post::Commis, None, None, Agent::Claude),
            (Agent::Claude, Some("opus".into()))
        );
        assert_eq!(
            c.worker(Post::Cook, None, None, Agent::Claude),
            (Agent::Codex, Some("gpt-6-sol".into())),
            "an agent set with no model takes that agent's default"
        );
        let mut eu = ProjectConfig::default();
        eu.stations.commis.model = Some("fable".into());
        c.projects.insert("eu".into(), eu);
        assert_eq!(
            c.for_project("eu")
                .worker(Post::Commis, None, None, Agent::Claude)
                .1
                .as_deref(),
            Some("fable")
        );
        assert_eq!(
            c.for_project("other")
                .worker(Post::Commis, None, None, Agent::Claude)
                .1
                .as_deref(),
            Some("opus"),
            "another project keeps the global model"
        );
        // A flag wins over all of them.
        assert_eq!(
            c.for_project("eu")
                .worker(Post::Commis, None, Some("m".into()), Agent::Claude)
                .1
                .as_deref(),
            Some("m")
        );
    }

    #[test]
    fn a_model_for_another_agent_or_the_agent_default_is_not_passed_as_is() {
        let mut c = Config::for_name("Dana");
        c.stations.expediter = Station {
            agent: Some(Agent::Codex),
            model: Some("nova-3".into()),
            subagent_cap: None,
        };
        // Claude asked for on the command line: nova-3 is Codex's.
        assert_eq!(
            c.worker(Post::Expediter, Some(Agent::Claude), None, Agent::Codex),
            (Agent::Claude, Some("sonnet".into()))
        );
        c.stations.expediter.model = Some(AGENT_DEFAULT.into());
        assert_eq!(
            c.worker(Post::Expediter, None, None, Agent::Codex),
            (Agent::Codex, None),
            "the agent's own default passes no model"
        );
        // kitchn's default stored: the chosen agent's, whichever it is.
        c.stations.expediter.model = Some(KITCHN_DEFAULT.into());
        assert_eq!(
            c.worker(Post::Expediter, None, None, Agent::Codex)
                .1
                .as_deref(),
            Some("gpt-6-sol")
        );
        assert_eq!(c.station(Post::Expediter).1, None, "not a model to show");
        c.stations.inspector.model = Some(KITCHN_DEFAULT.into());
        for (agent, want) in [(Agent::Claude, "opus"), (Agent::Codex, "gpt-6-sol")] {
            assert_eq!(
                c.worker(Post::Inspector, None, None, agent).1.as_deref(),
                Some(want)
            );
        }
        // The inspector has no agent of its own: the fallback is the one run.
        c.stations.inspector.model = Some("vega-2".into());
        assert_eq!(
            c.worker(Post::Inspector, None, None, Agent::Codex),
            (Agent::Codex, Some("vega-2".into()))
        );
    }

    #[test]
    fn a_project_agent_default_takes_no_global_model() {
        let mut c = Config::for_name("Dana");
        c.stations.cook.model = Some("sonnet".into());
        let mut eu = ProjectConfig::default();
        eu.stations.cook = Station {
            agent: Some(Agent::Codex),
            model: Some(AGENT_DEFAULT.into()),
            subagent_cap: None,
        };
        c.projects.insert("eu".into(), eu);
        c.validate().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            c.for_project("eu").station(Post::Cook),
            (Some(Agent::Codex), None)
        );
        // Unset instead: the global model is still taken.
        if let Some(eu) = c.projects.get_mut("eu") {
            eu.stations.cook.model = None;
        }
        assert_eq!(
            c.for_project("eu").station(Post::Cook).1.as_deref(),
            Some("sonnet")
        );
        // Globally it is the same as unset.
        c.stations.cook.model = Some(AGENT_DEFAULT.into());
        assert_eq!(c.station(Post::Cook).1, None);
    }

    #[test]
    fn stations_fall_back_project_then_global_then_default() {
        let mut c = Config::for_name("Dana");
        c.stations.cook = Station {
            agent: Some(Agent::Claude),
            model: Some("claude-opus-5-5".into()),
            subagent_cap: None,
        };
        c.stations.inspector.agent = Some(Agent::Codex);
        c.projects.insert(
            "eu".into(),
            ProjectConfig {
                stations: Stations {
                    cook: Station {
                        agent: None,
                        model: Some("claude-fable-5-2".into()),
                        subagent_cap: None,
                    },
                    ..Stations::default()
                },
                ..ProjectConfig::default()
            },
        );
        let eu = c.for_project("eu");
        assert_eq!(
            eu.station(Post::Cook),
            (Some(Agent::Claude), Some("claude-fable-5-2".into()))
        );
        assert_eq!(eu.station(Post::Inspector), (Some(Agent::Codex), None));
        assert_eq!(
            c.for_project("x").station(Post::Cook).1.as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(
            Config::for_name("Dana").station(Post::Inspector),
            (None, None)
        );
        assert_eq!(
            Config::for_name("Dana").station(Post::Expediter).0,
            Some(Agent::Codex)
        );
    }

    #[test]
    fn every_post_has_its_station_and_default() {
        let mut s = Stations::default();
        for (i, p) in Post::ALL.iter().enumerate() {
            s.get_mut(*p).model = Some(format!("m{i}"));
        }
        assert_eq!(s.sous_chef.model.as_deref(), Some("m0"));
        assert_eq!(s.gardener.model.as_deref(), Some("m5"));
        assert_eq!(
            Post::ALL.map(|p| s.get(p).model.clone().unwrap_or_default()),
            ["m0", "m1", "m2", "m3", "m4", "m5", "m6", "m7"]
        );
        assert_eq!(s.pass.model.as_deref(), Some("m6"));
        assert_eq!(s.quick.model.as_deref(), Some("m7"));
        assert_eq!(
            Post::ALL.map(Post::default_agent),
            [
                Some(Agent::Claude),
                Some(Agent::Claude),
                None,
                Some(Agent::Codex),
                Some(Agent::Claude),
                Some(Agent::Claude),
                Some(Agent::Claude),
                None
            ]
        );
    }

    #[test]
    fn the_pass_runs_on_sonnet_or_codex_default_unless_a_station_says_otherwise() {
        let mut c = Config::default();
        assert_eq!(
            c.worker(Post::Pass, None, None, Agent::Claude),
            (Agent::Claude, Some("sonnet".to_owned()))
        );
        c.stations.pass.agent = Some(Agent::Codex);
        assert_eq!(
            c.worker(Post::Pass, None, None, Agent::Claude),
            (Agent::Codex, Some(CODEX_DEFAULT_MODEL.to_owned()))
        );
        c.stations.pass.model = Some(AGENT_DEFAULT.into());
        assert_eq!(
            c.worker(Post::Pass, None, None, Agent::Claude),
            (Agent::Codex, None)
        );
    }

    #[test]
    fn deny_names_are_empty_by_default_and_read_from_settings() {
        assert!(Config::default().deny_names.is_empty());
        let c: Config = serde_json::from_str(r#"{"denyNames":["Acme Corp"]}"#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c.deny_names, ["Acme Corp"]);
    }

    #[test]
    fn a_review_guide_is_a_skill_or_an_absolute_path() {
        let c: Config = serde_json::from_str(
            r#"{"projects":{"shop":{"reviewGuide":"team-review"},"blog":{"reviewGuide":"/home/dana/guides/review.md"},"wiki":{}}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let guide = |p: &str| c.projects.get(p).and_then(|p| p.review_guide.clone());
        assert_eq!(
            guide("shop"),
            Some(ReviewGuide::Skill("team-review".into()))
        );
        assert_eq!(
            guide("blog"),
            Some(ReviewGuide::File("/home/dana/guides/review.md".into()))
        );
        assert_eq!(guide("wiki"), None);
        let saved = serde_json::to_value(&c).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(saved["projects"]["shop"]["reviewGuide"], "team-review");
    }

    #[test]
    fn a_review_guide_that_is_neither_is_refused() {
        for bad in ["", "guides/review.md", "~/review.md", "two words", "-x"] {
            assert!(bad.parse::<ReviewGuide>().is_err(), "{bad:?}");
        }
        assert!(
            serde_json::from_str::<Config>(r#"{"projects":{"shop":{"reviewGuide":"a b"}}}"#)
                .is_err(),
            "refused when the settings are read"
        );
    }

    #[test]
    fn each_agent_is_told_how_to_load_the_guide() {
        let skill = ReviewGuide::Skill("team-review".into());
        assert!(
            skill
                .instruction(Agent::Claude)
                .starts_with("Load the skill `team-review` with your Skill tool")
        );
        assert!(
            skill
                .instruction(Agent::Codex)
                .contains("`team-review` from your own installed skills (read its `SKILL.md`)")
        );
        let file = ReviewGuide::File("/g/review.md".into());
        for agent in [Agent::Claude, Agent::Codex] {
            assert_eq!(
                file.instruction(agent),
                "Read the file `/g/review.md` where it is, before you read the diff. Do not copy it."
            );
        }
    }

    #[test]
    fn a_landing_has_a_deadline_and_a_size_of_at_least_one() {
        assert_eq!(Config::default().land_minutes, 120);
        let read = |text: &str| -> Config {
            serde_json::from_str(text).unwrap_or_else(|e| unreachable!("{e}"))
        };
        let one = read(r#"{"landMinutes":1}"#);
        assert_eq!(one.land_minutes, 1);
        assert!(one.validate().is_ok());
        assert!(read(r#"{"landMinutes":0}"#).validate().is_err());
        assert_eq!(Config::default().land_batch, 8);
        assert!(read(r#"{"landBatch":0}"#).validate().is_err());
    }

    #[test]
    fn a_project_commit_check_overrides_the_global_one_even_when_blank() {
        let c: Config = serde_json::from_str(
            r#"{"commitCheckCommand":"make fast","projects":{"shop":{"commitCheckCommand":""},"blog":{}}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let of = |p: &str| c.for_project(p).commit_check_command;
        assert_eq!(of("shop").as_deref(), Some(""), "turned off there");
        assert_eq!(of("blog").as_deref(), Some("make fast"));
        assert_eq!(Config::default().commit_check_command, None);
    }

    #[test]
    fn a_project_check_command_overrides_the_global_one() {
        let c: Config = serde_json::from_str(
            r#"{"checkCommand":"make test","projects":{"shop":{"checkCommand":"npm test"},"blog":{}}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            c.for_project("shop").check_command.as_deref(),
            Some("npm test")
        );
        assert_eq!(
            c.for_project("blog").check_command.as_deref(),
            Some("make test")
        );
        assert_eq!(Config::default().check_command, None);
    }

    #[test]
    fn the_quick_station_runs_a_fast_model_on_the_cooks_agent() {
        assert_eq!(Post::Quick.default_model(Agent::Claude), "sonnet");
        assert_eq!(Post::Quick.default_model(Agent::Codex), CODEX_QUICK_MODEL);
        // Strong-model defaults stay as they are.
        assert_eq!(Post::Cook.default_model(Agent::Codex), CODEX_DEFAULT_MODEL);
        assert_eq!(Post::Cook.default_model(Agent::Claude), "opus");
        assert_eq!(Post::Quick.extra_args(Agent::Claude), ["--effort", "low"]);
        assert!(Post::Quick.extra_args(Agent::Codex).is_empty());
        assert!(Post::Cook.extra_args(Agent::Claude).is_empty());
        let c = Config::default();
        // With no station agent, the agent given runs it.
        assert_eq!(
            c.worker(Post::Quick, Some(Agent::Codex), None, Agent::Codex),
            (Agent::Codex, Some(CODEX_QUICK_MODEL.to_owned()))
        );
        // Saved under "quick", read back the same.
        let mut s = Stations::default();
        s.quick.model = Some("haste".into());
        let json = serde_json::to_value(&s).unwrap_or_default();
        assert_eq!(json, serde_json::json!({"quick": {"model": "haste"}}));
        let back: Stations = serde_json::from_value(json).unwrap_or_default();
        assert_eq!(back, s);
    }

    #[test]
    fn beyond_keeps_only_what_differs() {
        let global = Stations {
            cook: Station {
                agent: Some(Agent::Claude),
                model: Some("a".into()),
                subagent_cap: None,
            },
            ..Stations::default()
        };
        let eff = Stations {
            cook: Station {
                agent: Some(Agent::Claude),
                model: Some("b".into()),
                subagent_cap: None,
            },
            ..Stations::default()
        };
        assert_eq!(
            eff.beyond(&global).cook,
            Station {
                agent: None,
                model: Some("b".into()),
                subagent_cap: None,
            }
        );
        assert!(global.beyond(&global).is_unset());
    }

    #[test]
    fn a_codex_sous_chef_is_accepted_and_odd_models_are_refused() {
        let mut c = Config::for_name("Dana");
        c.stations.sous_chef.agent = Some(Agent::Codex);
        assert!(c.validate().is_ok());
        c.projects.insert("eu".into(), ProjectConfig::default());
        if let Some(p) = c.projects.get_mut("eu") {
            p.stations.gardener.model = Some("luna sol".into());
        }
        assert!(
            c.validate()
                .is_err_and(|e| e.to_string().contains("luna sol")),
            "a project's model is checked too"
        );
        let mut c = Config::for_name("Dana");
        c.stations.cook.model = Some("opus; rm -rf".into());
        assert!(c.validate().is_err());
        c.stations.cook.model = Some("claude-opus-5-5[1m]".into());
        assert!(c.validate().is_ok());
    }

    #[test]
    fn project_overrides_only_what_they_set() {
        let mut c = Config::for_name("Dana");
        c.projects.insert(
            "eu".into(),
            ProjectConfig {
                gh_user: Some("dana-work".into()),
                stations: Stations {
                    cook: Station {
                        agent: Some(Agent::Codex),
                        model: None,
                        subagent_cap: None,
                    },
                    ..Stations::default()
                },
                ..ProjectConfig::default()
            },
        );
        let eu = c.for_project("eu");
        assert_eq!(
            (
                eu.gh_user.as_deref(),
                eu.cook_agent(),
                eu.branch_prefix.as_str()
            ),
            (Some("dana-work"), Agent::Codex, "dana/")
        );
        assert_eq!(c.for_project("other").gh_user, None);
        let text = serde_json::to_string(&c).unwrap_or_default();
        assert!(
            text.contains(
                r#""projects":{"eu":{"ghUser":"dana-work","stations":{"cook":{"agent":"codex"}}}}"#
            ),
            "{text}"
        );
    }

    #[test]
    fn a_projects_identity_and_gh_rule_override_the_global_ones() {
        let (_tmp, home) = house(Some(
            r#"{"owner":"Dana","branchPrefix":"dana/","projects":{"shop":{"ghUser":"acme-bot",
                "commit":{"name":"Acme Bot","email":"7+acme-bot@users.noreply.github.com"},
                "workersGh":"none"}}}"#,
        ));
        let c = Config::read(&home).unwrap_or_else(|e| unreachable!("{e}"));
        let shop = c.for_project("shop");
        assert_eq!(
            shop.commit.as_ref().map(CommitIdentity::display).as_deref(),
            Some("Acme Bot <7+acme-bot@users.noreply.github.com>")
        );
        assert_eq!(shop.workers_gh, WorkersGh::None);
        let other = c.for_project("other");
        assert_eq!((other.commit, other.workers_gh), (None, WorkersGh::Account));
    }

    #[test]
    fn a_bad_commit_identity_is_refused_when_read() {
        let (_tmp, home) = house(Some(
            r#"{"projects":{"shop":{"commit":{"name":"Acme","email":"not an address"}}}}"#,
        ));
        assert!(matches!(Config::read(&home), Err(Error::Invalid(_))));
    }

    #[test]
    fn job_limits_follow_the_cores_unless_set() {
        let mut c = Config::default();
        // 12 cores: 6 agents at once, 2 compile jobs each.
        assert_eq!((c.max_agents(12), c.jobs(12), c.threads(12)), (6, 2, 3));
        assert_eq!((c.max_agents(1), c.jobs(1), c.threads(1)), (2, 2, 2));
        // 32 cores: 16 agents, still 2 jobs each.
        assert_eq!((c.max_agents(32), c.jobs(32)), (16, 2));
        // Fewer agents at once: each gets more of the cores.
        c.max_active_agents = 3;
        assert_eq!((c.max_agents(12), c.jobs(12)), (3, 4));
        c.build_jobs = 3;
        c.test_threads = 1;
        assert_eq!((c.jobs(12), c.threads(12)), (3, 1));
    }

    #[test]
    fn load_settings_read_from_the_file_and_refuse_a_zero_wait() {
        let c: Config = serde_json::from_str(
            r#"{"maxActiveAgents":4,"loadThresholdPercent":200,"slowAfterMinutes":5}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (
                c.max_active_agents,
                c.load_threshold_percent,
                c.slow_after_minutes
            ),
            (4, 200, 5)
        );
        assert!(c.validate().is_ok());
        let d = Config::default();
        assert_eq!(
            (
                d.max_active_agents,
                d.load_threshold_percent,
                d.slow_after_minutes
            ),
            (0, 150, 3)
        );
        let zero: Config = serde_json::from_str(r#"{"slowAfterMinutes":0}"#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            matches!(zero.validate(), Err(Error::Invalid(m)) if m.contains("slowAfterMinutes"))
        );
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
    fn the_local_check_budget_defaults_to_15_and_a_project_overrides_it() {
        assert_eq!(Config::default().local_check_minutes, 15);
        let c: Config = serde_json::from_str(
            r#"{"localCheckMinutes":10,"projects":{"shop":{"localCheckMinutes":40}}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(c.for_project("shop").local_check_minutes, 40);
        assert_eq!(c.for_project("mill").local_check_minutes, 10);
        let unset: Config = serde_json::from_str(r#"{"projects":{"shop":{}}}"#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(unset.for_project("shop").local_check_minutes, 15);
        assert!(
            serde_json::from_str::<Config>(r#"{"localCheckMinutes":-1}"#).is_err(),
            "not a number of minutes"
        );
    }

    #[test]
    fn context_refresh_reads_its_settings_and_refuses_a_zero_bound() {
        let c: Config = serde_json::from_str(
            r#"{"contextRefresh":false,"contextRefreshCommits":10,"contextRefreshDays":3}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (
                c.context_refresh,
                c.context_refresh_commits,
                c.context_refresh_days
            ),
            (false, 10, 3)
        );
        let d = Config::default();
        assert_eq!(
            (
                d.context_refresh,
                d.context_refresh_commits,
                d.context_refresh_days
            ),
            (true, 50, 14)
        );
        for (commits, days) in [(0, 14), (50, 0)] {
            let c = Config {
                context_refresh_commits: commits,
                context_refresh_days: days,
                ..Config::default()
            };
            assert!(c.validate().is_err(), "{commits} {days}");
        }
    }

    #[test]
    fn compacting_is_a_percentage_that_zero_turns_off() {
        assert_eq!(Config::default().compact_at_percent, 60);
        for (json, valid) in [
            (r#"{"compactAtPercent":0}"#, true),
            (r#"{"compactAtPercent":100}"#, true),
            (r#"{"compactAtPercent":101}"#, false),
        ] {
            let c: Config = serde_json::from_str(json).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(c.validate().is_ok(), valid, "{json}");
        }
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
