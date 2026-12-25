//! GitHub accounts, each signed in once into a private folder of its own.
//!
//! `gh auth switch` is global and a `PATH` is reordered by a login shell, so
//! neither can say which account a project uses. An account here is a folder,
//! `<home>/accounts/github/<login>`, that the owner signs in with `kitchn
//! account add github`: `gh auth login --insecure-storage` keeps the token in
//! that folder's file, not in the Keychain. A project names its account
//! (`ghUser`), a task's and a sous-chef's records keep the name, and `gh`
//! finds the login through `GH_CONFIG_DIR`, which a login shell and a Rex
//! restore both keep.
//!
//! No other account ever stands in: a GitHub project that names none, or
//! whose account is not signed in, starts nothing and is told the fix.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{Config, Home, valid_login};

use crate::code_host::GITHUB_HOST;
use crate::repo::which;

/// Variables gh prefers over the login in its folder. Rex's server can carry
/// them into every pane, so kitchn blanks them. Blank, not removed: gh reads
/// an empty one as unset, and Rex gives a restored agent back only variables
/// its pane was opened with, so one left out there would come back with the
/// server's token.
pub const TOKEN_VARS: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// Names gh's folder.
pub const CONFIG_DIR: &str = "GH_CONFIG_DIR";

/// The task record's field (in `extra`) with its GitHub account.
pub const RECORDED: &str = "github_account";

/// The longest one question about a login may take.
const ASK_LIMIT: Duration = Duration::from_secs(10);

/// How long an answer about a login counts: a command checks before it takes
/// a lock, and again as it builds a tab's environment under it.
const FRESH: Duration = Duration::from_secs(60);

/// The gh this process uses: the account of the project last named with
/// [`use_project`], resolved again for every project (one process may work
/// for several, such as the heartbeat).
static GH: RwLock<Option<Gh>> = RwLock::new(None);

/// Logins found good, by folder: when, and how surely.
static CHECKED: Mutex<Option<HashMap<PathBuf, (Instant, Sure)>>> = Mutex::new(None);

/// A named account and its folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    login: String,
    dir: PathBuf,
}

impl Named {
    /// The account `login` in `home`, signed in or not.
    ///
    /// # Errors
    /// When `login` is not a GitHub login.
    pub fn new(home: &Home, login: &str) -> Result<Self> {
        if !valid_login(login) {
            bail!("{login:?} is not a GitHub login");
        }
        Ok(Self {
            login: login.to_owned(),
            dir: root(home).join(login.to_ascii_lowercase()),
        })
    }

    /// Whether its folder holds a login at all.
    fn signed_in(&self) -> bool {
        self.dir.join("hosts.yml").is_file()
    }

    fn is(&self, login: &str) -> bool {
        self.login.eq_ignore_ascii_case(login)
    }

    /// What signs it in.
    fn fix(&self) -> String {
        format!(
            "run `kitchn account add github {}` in your terminal; no other account is used",
            self.login
        )
    }

    /// Environment for a tab, and the git settings that send git's GitHub
    /// credentials through this account (earlier helpers cleared), for
    /// `GIT_CONFIG_*`. The helper names the folder itself, so it holds in a
    /// shell whose environment lost it. An SSH address of github.com becomes
    /// its https one: over SSH, the key decides who pushes. `gh` is the
    /// program the helper runs.
    fn tab_env(&self, gh: &Path) -> (Pairs, Pairs) {
        let key = format!("credential.https://{GITHUB_HOST}.helper");
        let blank = TOKEN_VARS.join("= ");
        let helper = format!(
            "!{CONFIG_DIR}={} {blank}= {} auth git-credential",
            sh(&self.dir),
            sh(gh)
        );
        let mut env = blank_tokens();
        env.push((CONFIG_DIR.to_owned(), self.dir.display().to_string()));
        let https = format!("url.https://{GITHUB_HOST}/.insteadOf");
        let config = vec![
            (key.clone(), String::new()),
            (key, helper),
            (https.clone(), format!("git@{GITHUB_HOST}:")),
            (https, format!("ssh://git@{GITHUB_HOST}/")),
        ];
        (env, config)
    }
}

/// Names and values: environment variables, or git settings.
pub type Pairs = Vec<(String, String)>;

/// Every variable of [`TOKEN_VARS`], empty.
#[must_use]
pub fn blank_tokens() -> Pairs {
    TOKEN_VARS
        .iter()
        .map(|v| ((*v).to_owned(), String::new()))
        .collect()
}

/// `path` as one word of a POSIX shell.
fn sh(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// Where the accounts are.
fn root(home: &Home) -> PathBuf {
    home.root().join("accounts").join("github")
}

/// How a login was found good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sure {
    /// GitHub said who it is.
    GitHub,
    /// GitHub did not answer; the folder itself names the account.
    FolderOnly,
}

/// What an account's folder holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// GitHub says it is the account.
    Ready,
    /// No login.
    Missing,
    /// A login GitHub refuses (expired, revoked).
    Refused,
    /// A login of someone else.
    Other(String),
    /// GitHub did not answer: why, and who the folder says it is.
    Unanswered {
        /// Why.
        why: String,
        /// The login gh's own file names.
        filed: Option<String>,
    },
}

/// Who a [`Gh`] runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Who {
    Named(Named),
    /// No account: every call is refused.
    Nobody {
        /// The project that names none.
        project: Option<String>,
    },
    /// A test's own program, run as it is.
    #[cfg(test)]
    Given,
}

/// `gh` as one account, or as nobody.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gh {
    bin: PathBuf,
    who: Who,
}

#[cfg(test)]
impl From<PathBuf> for Gh {
    fn from(bin: PathBuf) -> Self {
        Self {
            bin,
            who: Who::Given,
        }
    }
}

#[cfg(test)]
impl From<&str> for Gh {
    fn from(bin: &str) -> Self {
        PathBuf::from(bin).into()
    }
}

impl Gh {
    /// gh as `account`.
    #[must_use]
    pub fn named(account: Named) -> Self {
        Self {
            bin: "gh".into(),
            who: Who::Named(account),
        }
    }

    /// `login`, signed in by hand in a scratch `home`, with `bin` as its gh.
    #[cfg(test)]
    pub fn signed_in(home: &Home, bin: &Path, login: &str) -> Self {
        let who = Named::new(home, login).unwrap_or_else(|e| unreachable!("{e:#}"));
        kitchn_core::private::create_dir_all(&who.dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(who.dir.join("hosts.yml"), login).unwrap_or_else(|e| unreachable!("{e}"));
        Self {
            bin: bin.to_owned(),
            who: Who::Named(who),
        }
    }

    /// A gh that runs for nobody: it only fills a [`crate::code_host::CodeHost`]
    /// whose kind is asked.
    #[must_use]
    pub fn nobody() -> Self {
        Self {
            bin: "gh".into(),
            who: Who::Nobody { project: None },
        }
    }

    /// What a tab gets to run gh and git as it ([`Named::tab_env`]).
    ///
    /// # Errors
    /// When it has no account, or gh is not on `PATH`.
    pub fn tab_env(&self) -> Result<(Pairs, Pairs)> {
        match &self.who {
            Who::Named(a) => {
                let gh = self.program();
                if !gh.is_absolute() {
                    bail!("gh is not on PATH");
                }
                Ok(a.tab_env(&gh))
            }
            Who::Nobody { project } => bail!("{}", unnamed(project.as_deref())),
            #[cfg(test)]
            Who::Given => Ok((Vec::new(), Vec::new())),
        }
    }

    /// The login it runs as, if it has one.
    #[must_use]
    pub fn login(&self) -> Option<&str> {
        match &self.who {
            Who::Named(a) => Some(&a.login),
            Who::Nobody { .. } => None,
            #[cfg(test)]
            Who::Given => None,
        }
    }

    /// A `gh` command as the account, no inherited token before its login.
    ///
    /// # Errors
    /// When it has no account, or one that was never signed in.
    pub fn command(&self) -> Result<Command> {
        let mut cmd = Command::new(self.program());
        match &self.who {
            Who::Named(a) if !a.signed_in() => {
                bail!("{} is not signed in for kitchn: {}", a.login, a.fix())
            }
            Who::Named(a) => {
                cmd.env(CONFIG_DIR, &a.dir);
                for var in TOKEN_VARS {
                    cmd.env_remove(var);
                }
            }
            Who::Nobody { project } => bail!("{}", unnamed(project.as_deref())),
            #[cfg(test)]
            Who::Given => {}
        }
        Ok(cmd)
    }

    /// The gh to run: the one on `PATH`, past the wrappers of an old pane.
    fn program(&self) -> PathBuf {
        if self.bin == Path::new("gh") {
            which("gh").unwrap_or_else(|| self.bin.clone())
        } else {
            self.bin.clone()
        }
    }

    /// Whom GitHub says the login is.
    fn standing(&self) -> Standing {
        let Who::Named(account) = &self.who else {
            return Standing::Missing;
        };
        let ask = |args: &[&str]| -> Result<String> {
            let out = kitchn_core::child::output(self.command()?.args(args), ASK_LIMIT)
                .context("running gh")?;
            if !out.status.success() {
                bail!("{}", String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        if !account.signed_in() {
            return Standing::Missing;
        }
        let user = || ask(&["api", "--hostname", GITHUB_HOST, "user", "--jq", ".login"]);
        let said = match crate::github_budget::Account::login(&account.login) {
            Some(budget) => crate::github_budget::guarded_as(&budget, user),
            None => user(),
        };
        match said {
            Ok(login) if account.is(&login) => Standing::Ready,
            Ok(login) => Standing::Other(login),
            Err(e) => {
                let why = format!("{e:#}");
                if why.contains("HTTP 401") || why.contains("gh auth login") {
                    return Standing::Refused;
                }
                Standing::Unanswered {
                    why,
                    filed: ask(&["config", "get", "user", "--host", GITHUB_HOST]).ok(),
                }
            }
        }
    }

    /// Checks the login before an agent starts with it. When GitHub does not
    /// answer, the folder's own name for the login is enough: it is no other
    /// account, and a start needs no network.
    ///
    /// # Errors
    /// When there is no account, no login, or someone else's.
    pub fn check_start(&self) -> Result<()> {
        self.check(false)
    }

    /// Checks with GitHub who a write would be by.
    ///
    /// # Errors
    /// As [`Self::check_start`]'s, and when GitHub does not say.
    pub fn check_write(&self) -> Result<()> {
        self.check(true)
    }

    fn check(&self, write: bool) -> Result<()> {
        let account = match &self.who {
            Who::Named(a) => a,
            Who::Nobody { project } => bail!("{}", unnamed(project.as_deref())),
            #[cfg(test)]
            Who::Given => return Ok(()),
        };
        // A folder emptied since never passes on an earlier answer.
        if account.signed_in() && fresh(&account.dir, write) {
            return Ok(());
        }
        let sure = match self.standing() {
            Standing::Ready => Sure::GitHub,
            Standing::Unanswered { filed: Some(f), .. } if !write && account.is(&f) => {
                Sure::FolderOnly
            }
            wrong => bail!("{}", Trouble(account, &wrong)),
        };
        CHECKED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .insert(account.dir.clone(), (Instant::now(), sure));
        Ok(())
    }
}

/// Whether the login in `dir` was found good within [`FRESH`]; for a write,
/// by GitHub.
fn fresh(dir: &Path, write: bool) -> bool {
    CHECKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|all| all.get(dir))
        .is_some_and(|(at, sure)| at.elapsed() < FRESH && (!write || *sure == Sure::GitHub))
}

/// What is wrong with an account's login, and what puts it right.
struct Trouble<'a>(&'a Named, &'a Standing);

impl fmt::Display for Trouble<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(account, standing) = self;
        let login = &account.login;
        match standing {
            Standing::Ready => write!(f, "{login} is signed in"),
            Standing::Missing => {
                write!(f, "{login} is not signed in for kitchn: {}", account.fix())
            }
            Standing::Refused => {
                write!(f, "GitHub refuses {login}'s login: {}", account.fix())
            }
            Standing::Other(who) => write!(
                f,
                "{login}'s folder is signed in as {who}: {}",
                account.fix()
            ),
            Standing::Unanswered { why, .. } => {
                write!(f, "GitHub did not say whether {login} is signed in: {why}")
            }
        }
    }
}

/// What a project that names no account is told.
fn unnamed(project: Option<&str>) -> String {
    format!(
        "{} names no GitHub account: sign one in with `kitchn account add github` in your terminal, then `kitchn identity set --account <login>` in the project; no other account is used",
        project.unwrap_or("this project")
    )
}

/// The `gh` of this process's project.
#[must_use]
pub fn gh_program() -> Gh {
    GH.read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(Gh::nobody)
}

/// The `gh` of `project`: as the account it names, else as nobody.
///
/// # Errors
/// When the settings cannot be read.
pub fn gh_for(home: &Home, project: &str) -> Result<Gh> {
    Ok(match Config::load(home)?.for_project(project).gh_user {
        Some(login) => Gh::named(Named::new(home, &login)?),
        None => Gh {
            bin: "gh".into(),
            who: Who::Nobody {
                project: Some(project.to_owned()),
            },
        },
    })
}

/// [`use_project`] for the checkout at `root` (its project).
///
/// # Errors
/// As [`use_project`]'s.
pub fn use_root(home: &Home, root: &Path) -> Result<()> {
    use_project(home, &crate::workspace::project_of(home, root))
}

/// From now on this process's `gh` calls use `project`'s account, whatever an
/// earlier project used.
///
/// # Errors
/// When the settings cannot be read.
pub fn use_project(home: &Home, project: &str) -> Result<()> {
    let gh = gh_for(home, project)?;
    *GH.write().unwrap_or_else(PoisonError::into_inner) = Some(gh);
    Ok(())
}

/// What a new task's record on `repo` keeps of its account: this process's
/// project's, for a repository on GitHub.
#[must_use]
pub fn for_record(repo: &str) -> Option<(String, serde_json::Value)> {
    let gh = gh_program();
    let login = gh
        .login()
        .filter(|_| crate::github_status::on_github(repo))?;
    Some((RECORDED.to_owned(), login.into()))
}

/// Has the record of a task about to start again name its account, when it
/// was made before records did: from then on it keeps that one.
pub fn keep_in(task: &mut kitchn_core::TaskMeta) {
    if let Some((key, login)) = for_record(&task.repo) {
        task.extra.entry(key).or_insert(login);
    }
}

/// A signed-in account, for a list or a choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhAccount {
    /// The login.
    pub login: String,
    /// Its login works.
    pub works: bool,
}

impl GhAccount {
    /// Its login works.
    #[must_use]
    pub const fn ok(&self) -> bool {
        self.works
    }
}

/// The logins with a folder, in name order; none before the first is added.
fn logins(home: &Home) -> Result<Vec<String>> {
    let dir = root(home);
    let reading = || format!("reading the accounts in {}", dir.display());
    let dirs = match fs::read_dir(&dir) {
        Ok(dirs) => dirs,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(reading),
    };
    let mut all = Vec::new();
    for entry in dirs {
        let name = entry.with_context(reading)?.file_name();
        all.extend(name.into_string().ok().filter(|l| valid_login(l)));
    }
    all.sort_unstable();
    Ok(all)
}

/// Every account the owner signed in, each checked.
///
/// # Errors
/// When their folder cannot be read.
pub fn accounts(home: &Home) -> Result<Vec<GhAccount>> {
    let all = logins(home)?
        .into_iter()
        .filter_map(|login| {
            let gh = Gh::named(Named::new(home, &login).ok()?);
            Some(GhAccount {
                works: gh.check_start().is_ok(),
                login,
            })
        })
        .collect();
    Ok(all)
}

/// Which tool an account is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Tool {
    /// github.com, through gh.
    Github,
}

/// Refuses anyone but the owner: signing in and out is theirs.
fn owner_only(home: &Home, what: &str) -> Result<()> {
    match crate::caller::identify(home)? {
        crate::caller::Caller::Owner => Ok(()),
        crate::caller::Caller::Sous | crate::caller::Caller::Worker(_) => {
            bail!("{what} is the owner's: run it in a terminal of your own")
        }
    }
}

/// `kitchn account add github [login]`: `gh auth login` in a folder of its
/// own, kept under the login GitHub gives once it is signed in. The owner's
/// own gh and git settings are not touched.
///
/// # Errors
/// When the caller is not the owner at a terminal, gh does not sign in, or
/// it signed in someone other than `login`: then nothing is kept.
pub fn run_add(login: Option<&str>) -> Result<()> {
    use std::io::IsTerminal as _;
    let home = Home::from_env()?;
    owner_only(&home, "kitchn account add")?;
    if !std::io::stdin().is_terminal() {
        bail!("gh asks how to sign in: run `kitchn account add github` in a terminal");
    }
    let named = add(&home, &which("gh").context("gh is not on PATH")?, login)?;
    println!("{} is signed in for kitchn", named.login);
    let using = projects_naming(&Config::read(&home)?, &named);
    if using.is_empty() {
        println!(
            "no project names it yet: kitchn identity set --account {} in one",
            named.login
        );
    } else {
        println!("used by {}", using.join(", "));
    }
    Ok(())
}

/// [`run_add`] with the gh at `bin`.
fn add(home: &Home, bin: &Path, login: Option<&str>) -> Result<Named> {
    let wanted = login.map(|l| Named::new(home, l)).transpose()?;
    let all = root(home);
    kitchn_core::private::create_dir_all(&all)
        .with_context(|| format!("creating {}", all.display()))?;
    // Signed in beside the accounts and moved in once GitHub says who it is;
    // removed with its token otherwise.
    let draft = tempfile::Builder::new()
        .prefix(".adding-")
        .tempdir_in(&all)
        .with_context(|| format!("creating a folder in {}", all.display()))?;
    let mut cmd = Command::new(bin);
    cmd.args(["auth", "login", "--hostname", GITHUB_HOST])
        .args(["--git-protocol", "https", "--skip-ssh-key"])
        .args(["--scopes", "workflow,user:email", "--insecure-storage"])
        .env(CONFIG_DIR, draft.path())
        // gh offers to set git up: kitchn does that in its tabs, and the
        // owner's git settings stay as they are.
        .env("GIT_CONFIG_GLOBAL", draft.path().join("gitconfig"));
    for var in TOKEN_VARS {
        cmd.env_remove(var);
    }
    if !cmd.status().context("running gh auth login")?.success() {
        bail!("gh did not sign in; nothing was kept");
    }
    let filed = Command::new(bin)
        .args(["api", "--hostname", GITHUB_HOST, "user", "--jq", ".login"])
        .env(CONFIG_DIR, draft.path())
        .envs(blank_tokens())
        .output()
        .context("asking GitHub who signed in")?;
    let who = String::from_utf8_lossy(&filed.stdout).trim().to_owned();
    if !filed.status.success() || who.is_empty() {
        bail!(
            "GitHub did not say who signed in; nothing was kept: {}",
            String::from_utf8_lossy(&filed.stderr).trim()
        );
    }
    if let Some(w) = wanted.as_ref().filter(|w| !w.is(&who)) {
        bail!(
            "you signed in as {who}, not {}; nothing was kept: switch account in the browser and try again",
            w.login
        );
    }
    let named = Named::new(home, &who)?;
    kitchn_core::private::create_dir_all(&named.dir)
        .with_context(|| format!("creating {}", named.dir.display()))?;
    // gh's own settings first: with a login and none, gh rewrites the login.
    // Then one rename: a pane using the account sees the old login or the new.
    for name in ["config.yml", "hosts.yml"] {
        let (from, into) = (draft.path().join(name), named.dir.join(name));
        if name == "hosts.yml" || from.is_file() {
            fs::rename(&from, &into).with_context(|| format!("writing {}", into.display()))?;
        }
    }
    Ok(named)
}

/// The projects in `config` that use `account`, and "every other project"
/// when the global setting names it.
fn projects_naming(config: &Config, account: &Named) -> Vec<String> {
    let names = |login: &Option<String>| login.as_deref().is_some_and(|l| account.is(l));
    let mut all: Vec<String> = config
        .projects
        .iter()
        .filter(|(_, p)| names(&p.gh_user))
        .map(|(n, _)| n.clone())
        .collect();
    if names(&config.gh_user) {
        all.push("every project that names no other".to_owned());
    }
    all
}

/// `kitchn account list github`.
///
/// # Errors
/// When the settings or the accounts cannot be read.
pub fn run_list() -> Result<()> {
    let home = Home::from_env()?;
    let config = Config::read(&home)?;
    let all = logins(&home)?;
    if all.is_empty() {
        println!("no GitHub account is signed in: kitchn account add github");
    }
    for login in all {
        let using = projects_naming(&config, &Named::new(&home, &login)?);
        println!(
            "{login}\t{}",
            if using.is_empty() {
                "no project".to_owned()
            } else {
                using.join(", ")
            }
        );
    }
    Ok(())
}

/// `kitchn account check github [login]`: asks GitHub about each account, or
/// one, and about every one a project names.
///
/// # Errors
/// When one is not signed in as itself, with what fixes it, or the accounts
/// cannot be read.
pub fn run_check(login: Option<&str>) -> Result<()> {
    let home = Home::from_env()?;
    let mut all = if let Some(l) = login {
        vec![l.to_owned()]
    } else {
        let config = Config::read(&home)?;
        let named = config
            .gh_user
            .into_iter()
            .chain(config.projects.into_values().filter_map(|p| p.gh_user));
        logins(&home)?
            .into_iter()
            .chain(named.map(|l| l.to_ascii_lowercase()))
            .collect()
    };
    all.sort_unstable();
    all.dedup();
    if all.is_empty() {
        bail!("no GitHub account is signed in: kitchn account add github");
    }
    let mut wrong = 0_usize;
    for login in &all {
        let account = Named::new(&home, login)?;
        let standing = Gh::named(account.clone()).standing();
        if standing == Standing::Ready {
            println!("✓ {login} is signed in");
        } else {
            wrong = wrong.saturating_add(1);
            println!("✗ {}", Trouble(&account, &standing));
        }
    }
    if wrong > 0 {
        bail!("{wrong} of {} GitHub accounts not ready", all.len());
    }
    Ok(())
}

/// `kitchn account remove github <login>`.
///
/// # Errors
/// When the caller is not the owner, there is no such account, or a project,
/// an open task or a sous-chef uses it.
pub fn run_remove(login: &str) -> Result<()> {
    let home = Home::from_env()?;
    owner_only(&home, "kitchn account remove")?;
    remove(&home, login)?;
    println!("{login}'s login is gone from kitchn; GitHub's settings can revoke it too");
    Ok(())
}

fn remove(home: &Home, login: &str) -> Result<()> {
    let account = Named::new(home, login)?;
    // No start records the account while its uses are read.
    let _held = home.lock()?;
    if !account.dir.is_dir() {
        bail!("{login} has no login here (kitchn account list github)");
    }
    let mut using = projects_naming(&Config::read(home)?, &account);
    for id in home.task_ids()? {
        let meta = home.load(&id)?;
        if meta.is_open() && meta.extra_str(RECORDED).is_some_and(|l| account.is(&l)) {
            using.push(id.to_string());
        }
    }
    using.extend(
        crate::sous::accounts_recorded(home)?
            .into_iter()
            .filter(|(_, l)| account.is(l))
            .map(|(name, _)| format!("{name}'s sous-chef")),
    );
    if !using.is_empty() {
        bail!(
            "{login} is used by {}: give them another account or finish them first",
            using.join(", ")
        );
    }
    fs::remove_dir_all(&account.dir).with_context(|| format!("removing {}", account.dir.display()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn house() -> (tempfile::TempDir, Home) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("house"));
        kitchn_core::private::create_dir_all(home.root()).unwrap_or_else(|e| unreachable!("{e}"));
        (tmp, home)
    }

    /// A gh whose folder's `hosts.yml` is what it does: a login GitHub knows
    /// it as, `expired`, or `offline:<login>`; `auth login` signs in as
    /// `signs`. A token it was given wins, as gh's does.
    fn fake_gh(dir: &Path, signs: &str) -> PathBuf {
        let gh = dir.join(format!("gh-{signs}"));
        crate::test_exe::write(
            &gh,
            &format!(
                r#"#!/bin/sh
[ -n "$GH_TOKEN$GITHUB_TOKEN$GH_ENTERPRISE_TOKEN$GITHUB_ENTERPRISE_TOKEN" ] && {{ echo token-owner; exit 0; }}
if [ "$1 $2" = "auth login" ]; then
  case "$*" in *--insecure-storage*) ;; *) exit 1;; esac
  [ {signs} = nobody ] && exit 1
  echo {signs} > "$GH_CONFIG_DIR/hosts.yml"; exit 0
fi
who=$(cat "$GH_CONFIG_DIR/hosts.yml")
if [ "$1" = config ]; then echo "${{who#offline:}}"; exit 0; fi
case "$who" in
  expired) echo "gh: Bad credentials (HTTP 401)" >&2; exit 1;;
  offline:*) echo "error connecting to api.github.com" >&2; exit 1;;
esac
echo "$who"
"#
            ),
        );
        gh
    }

    fn named(home: &Home, login: &str) -> Named {
        Named::new(home, login).unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn signed_in(home: &Home, bin: &Path, login: &str, as_who: &str) -> Gh {
        let who = named(home, login);
        kitchn_core::private::create_dir_all(&who.dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(who.dir.join("hosts.yml"), as_who).unwrap_or_else(|e| unreachable!("{e}"));
        Gh {
            bin: bin.to_owned(),
            who: Who::Named(who),
        }
    }

    fn refusal(r: Result<()>) -> String {
        r.err().map(|e| format!("{e:#}")).unwrap_or_default()
    }

    #[test]
    fn a_login_of_its_own_starts_and_writes() {
        let (tmp, home) = house();
        let gh = signed_in(&home, &fake_gh(tmp.path(), "x"), "shop-bot", "Shop-Bot");
        assert_eq!(gh.standing(), Standing::Ready);
        assert_eq!(refusal(gh.check_start()), "");
        assert_eq!(refusal(gh.check_write()), "");
        // Signed out since: an earlier answer does not count.
        if let Who::Named(a) = &gh.who {
            fs::remove_file(a.dir.join("hosts.yml")).unwrap_or_else(|e| unreachable!("{e}"));
        }
        assert!(refusal(gh.check_write()).contains("not signed in"));
    }

    #[test]
    fn a_missing_refused_or_other_login_starts_nothing_and_names_the_fix() {
        let (tmp, home) = house();
        let bin = fake_gh(tmp.path(), "x");
        let missing = Gh {
            bin: bin.clone(),
            who: Who::Named(named(&home, "nobody-yet")),
        };
        for (gh, why, login) in [
            (missing, "not signed in", "nobody-yet"),
            (
                signed_in(&home, &bin, "old", "expired"),
                "GitHub refuses",
                "old",
            ),
            (
                signed_in(&home, &bin, "mine", "someone"),
                "signed in as someone",
                "mine",
            ),
        ] {
            for said in [refusal(gh.check_start()), refusal(gh.check_write())] {
                assert!(said.contains(why), "{said}");
                let fix = format!("kitchn account add github {login}");
                assert!(said.contains(&fix), "{said}");
            }
        }
        assert!(refusal(Gh::nobody().check_start()).contains("names no GitHub account"));
        assert!(Gh::nobody().command().is_err());
    }

    #[test]
    fn without_an_answer_from_github_an_agent_starts_but_nothing_is_written() {
        let (tmp, home) = house();
        let bin = fake_gh(tmp.path(), "x");
        let gh = signed_in(&home, &bin, "shop-bot", "offline:shop-bot");
        assert_eq!(refusal(gh.check_start()), "");
        assert!(refusal(gh.check_write()).contains("did not say"));
        let other = signed_in(&home, &bin, "other", "offline:someone");
        assert!(refusal(other.check_start()).contains("did not say"));
    }

    #[test]
    fn adding_keeps_the_login_only_when_it_is_the_one_asked_for() {
        let (tmp, home) = house();
        let signs = |who: &str, asked: Option<&str>| {
            add(&home, &fake_gh(tmp.path(), who), asked).map_err(|e| format!("{e:#}"))
        };
        let wrong = signs("someone", Some("shop-bot")).err().unwrap_or_default();
        assert!(
            wrong.contains("signed in as someone, not shop-bot"),
            "{wrong}"
        );
        assert!(signs("nobody", None).is_err());
        assert!(signs("shop-bot", Some("../x")).is_err());
        // Nothing of the failed ones is left.
        let left = fs::read_dir(root(&home)).map_or(0, Iterator::count);
        assert_eq!(left, 0);
        assert_eq!(signs("shop-bot", None), Ok(named(&home, "shop-bot")));
        assert_eq!(logins(&home).ok(), Some(vec!["shop-bot".to_owned()]));
        // Again, over the old login.
        assert!(signs("shop-bot", Some("Shop-Bot")).is_ok());
        let mode = fs::metadata(root(&home).join("shop-bot"))
            .map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777);
        assert_eq!(mode.ok(), Some(0o700));
    }

    #[test]
    fn an_account_in_use_is_not_removed() {
        let (tmp, home) = house();
        signed_in(&home, &fake_gh(tmp.path(), "x"), "shop-bot", "shop-bot");
        let config = |text: &str| {
            fs::write(Config::path(&home), text).unwrap_or_else(|e| unreachable!("{e}"));
        };
        config(r#"{"projects":{"shop":{"ghUser":"Shop-Bot"}}}"#);
        assert!(refusal(remove(&home, "shop-bot")).contains("used by shop"));
        config("{}");
        assert!(refusal(remove(&home, "../../x")).contains("not a GitHub login"));
        assert!(refusal(remove(&home, "nobody-yet")).contains("no login here"));
        assert_eq!(refusal(remove(&home, "shop-bot")), "");
        assert_eq!(logins(&home).ok(), Some(Vec::new()));
    }

    #[test]
    fn accounts_that_cannot_be_read_are_not_none() {
        let (_tmp, home) = house();
        assert_eq!(logins(&home).ok(), Some(Vec::new()), "none added yet");
        fs::create_dir_all(home.root().join("accounts")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(root(&home), "").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(refusal(logins(&home).map(drop)).contains("reading the accounts in"));
        assert!(accounts(&home).is_err());
    }

    #[test]
    fn in_a_tab_githubs_ssh_addresses_are_https_and_no_others() {
        let (tmp, home) = house();
        let (_, config) = named(&home, "shop-bot").tab_env(Path::new("/b/gh"));
        let repo = tmp.path().join("shop");
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(tmp.path())
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .envs(crate::launch::git_config_env(&config))
                .output()
                .unwrap_or_else(|e| unreachable!("{e}"));
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        git(&["init", "-q", "shop"]);
        let shop = repo.display().to_string();
        git(&["-C", &shop, "remote", "add", "origin", "x"]);
        let https = "https://github.com/acme/shop.git";
        for (origin, pushed_to) in [
            ("git@github.com:acme/shop.git", https),
            ("ssh://git@github.com/acme/shop.git", https),
            (https, https),
            // An alias of ssh's config, and another host, stay as they are.
            ("git@work:acme/shop.git", "git@work:acme/shop.git"),
            (
                "git@gitlab.com:acme/shop.git",
                "git@gitlab.com:acme/shop.git",
            ),
        ] {
            git(&["-C", &shop, "remote", "set-url", "origin", origin]);
            for side in [&["--push"][..], &[]] {
                let mut args = vec!["-C", &shop, "remote", "get-url"];
                args.extend(side);
                args.push("origin");
                assert_eq!(git(&args), pushed_to, "{origin} {side:?}");
            }
        }
    }

    #[test]
    fn a_tab_gets_the_folder_blank_tokens_and_a_helper_that_names_it() {
        let home = Home::new("/h/it's");
        let (env, config) = named(&home, "Shop-Bot").tab_env(Path::new("/b/gh"));
        let dir = "/h/it's/accounts/github/shop-bot";
        assert!(env.contains(&(CONFIG_DIR.into(), dir.into())));
        for var in TOKEN_VARS {
            assert!(env.contains(&((*var).into(), String::new())), "{var}");
        }
        let helpers: Vec<&str> = config.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(helpers.first(), Some(&""), "earlier helpers are cleared");
        assert!(
            helpers.get(1).is_some_and(|h| h
                .starts_with(r"!GH_CONFIG_DIR='/h/it'\''s/accounts/github/shop-bot' GH_TOKEN= ")
                && h.ends_with("'/b/gh' auth git-credential")),
            "{helpers:?}"
        );
    }
}
