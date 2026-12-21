//! A project's identity: the GitHub account kitchn uses for it (`ghUser`,
//! see [`crate::account`]) and who its commits are by (`commit`).
//!
//! `kitchn new` and the board's Setup infer it: the logged-in gh account that
//! can push to the repository, that account's primary verified email (else
//! its noreply address) and its name. Several accounts that can push make a
//! question on the board. Worktrees kitchn creates commit as the identity:
//! through their own `config.worktree` once the repository allows it
//! (`kitchn identity worktree-config`), else through `GIT_AUTHOR_*` and
//! `GIT_COMMITTER_*` in their tabs. Before a push is asked for, every commit
//! unique to the branch must be by the identity. The owner's global git
//! config and gh's active account are never changed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use kitchn_core::{CommitIdentity, Config, Home, ProjectConfig, TaskMeta, valid_login};
use serde::Deserialize;

use crate::account::GhAccount;

/// What inference reads from the outside: gh's accounts, GitHub's API as one
/// of them, and git's settings. [`System`] asks the real tools; tests fake it.
pub trait Sources {
    /// The github.com accounts gh is logged in to.
    fn accounts(&self) -> Vec<GhAccount>;
    /// `gh api <path>` as `login`: its output, `None` when it fails.
    fn api(&self, login: &str, path: &str) -> Option<String>;
    /// git's `user.name` for the repository, if any.
    fn git_name(&self) -> Option<String>;
}

/// The real gh and git, for the checkout at `root`.
pub struct System {
    gh: PathBuf,
    root: PathBuf,
}

impl System {
    /// The real gh (never a kitchn wrapper); `None` when gh is not installed.
    #[must_use]
    pub fn new(root: &Path) -> Option<Self> {
        Some(Self {
            gh: crate::repo::which("gh")?,
            root: root.to_path_buf(),
        })
    }

    /// `login`'s token from gh's own store. It goes only to the one gh
    /// process that needs it, never to a log or a message.
    fn token(&self, login: &str) -> Option<String> {
        let out = Command::new(&self.gh)
            .args(["auth", "token", "--hostname", "github.com", "--user", login])
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.status.success() && !token.is_empty()).then_some(token)
    }
}

impl Sources for System {
    fn accounts(&self) -> Vec<GhAccount> {
        crate::account::accounts()
    }

    fn api(&self, login: &str, path: &str) -> Option<String> {
        if !valid_login(login) {
            return None;
        }
        let token = self.token(login)?;
        let out = Command::new(&self.gh)
            .args(["api", path, "--hostname", "github.com"])
            .env("GH_TOKEN", token)
            .env_remove("GITHUB_TOKEN")
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn git_name(&self) -> Option<String> {
        git_get(&self.root, &["config", "user.name"])
    }
}

/// Which logged-in accounts can push to the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountPick {
    /// Exactly this one (or the one already chosen as the default, among several).
    One(String),
    /// Several can: the owner picks.
    Several(Vec<String>),
    /// None can.
    Nobody,
}

/// Whether `slug` is `owner/repo` and safe in an API path.
fn valid_slug(slug: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    slug.split_once('/').is_some_and(|(o, r)| ok(o) && ok(r))
}

/// Whether `gh api repos/<slug>` output says the caller may push.
fn can_push(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| v.get("permissions")?.get("push")?.as_bool())
        .unwrap_or(false)
}

/// The accounts that can push to `slug`; `preferred` (the global default
/// account) settles a tie it is part of.
pub fn pick_account(src: &impl Sources, slug: &str, preferred: Option<&str>) -> AccountPick {
    if !valid_slug(slug) {
        return AccountPick::Nobody;
    }
    let path = format!("repos/{slug}");
    let mut can: Vec<String> = src
        .accounts()
        .into_iter()
        .filter(GhAccount::ok)
        .map(|a| a.login)
        .filter(|l| src.api(l, &path).is_some_and(|j| can_push(&j)))
        .collect();
    can.dedup();
    match can.len() {
        0 => AccountPick::Nobody,
        1 => can.pop().map_or(AccountPick::Nobody, AccountPick::One),
        _ => match preferred.filter(|p| can.iter().any(|l| l == p)) {
            Some(p) => AccountPick::One(p.to_owned()),
            None => AccountPick::Several(can),
        },
    }
}

#[derive(Deserialize)]
struct User {
    id: u64,
    login: String,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct Address {
    email: String,
    #[serde(default)]
    primary: bool,
    #[serde(default)]
    verified: bool,
}

/// The primary verified address in `gh api user/emails` output.
fn primary_email(json: &str) -> Option<String> {
    serde_json::from_str::<Vec<Address>>(json)
        .ok()?
        .into_iter()
        .find(|e| e.primary && e.verified)
        .map(|e| e.email)
}

/// GitHub's private address for an account.
fn noreply(id: u64, login: &str) -> String {
    format!("{id}+{login}@users.noreply.github.com")
}

/// Who `login`'s commits are by: its name (else git's, else the login) and
/// its primary verified email (else its noreply address, when the token
/// cannot read emails). `None` when GitHub does not answer for it.
pub fn commit_for(src: &impl Sources, login: &str) -> Option<CommitIdentity> {
    let user: User = serde_json::from_str(&src.api(login, "user")?).ok()?;
    let email = src
        .api(login, "user/emails")
        .and_then(|j| primary_email(&j))
        .unwrap_or_else(|| noreply(user.id, &user.login));
    let name = user
        .name
        .filter(|n| !n.trim().is_empty())
        .or_else(|| src.git_name())
        .unwrap_or_else(|| user.login.clone());
    CommitIdentity::new(&name, &email).ok()
}

/// Changes `project`'s stored overrides with `f` and saves the settings.
fn update_project(home: &Home, project: &str, f: impl FnOnce(&mut ProjectConfig)) -> Result<()> {
    let mut c = Config::read(home)?;
    let mut p = c.projects.get(project).cloned().unwrap_or_default();
    f(&mut p);
    c.projects.insert(project.to_owned(), p);
    c.validate()?;
    c.save(home)?;
    Ok(())
}

/// Where inference leaves a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// Its identity was already set; nothing changed.
    Kept(String),
    /// Inferred and saved.
    Saved(String),
    /// Several accounts can push: the owner was asked (or the question is
    /// still open).
    Asked(Vec<String>),
    /// Nothing to go on; the reason.
    Unknown(String),
}

impl Settled {
    /// One line for the owner.
    #[must_use]
    pub fn line(&self) -> String {
        match self {
            Self::Kept(s) | Self::Saved(s) | Self::Unknown(s) => s.clone(),
            Self::Asked(logins) => format!(
                "{} can all push: which one is on the board's Questions tab",
                logins.join(", ")
            ),
        }
    }
}

/// `login` and `commit` as one line.
fn said(login: &str, commit: &CommitIdentity) -> String {
    format!("GitHub {login} · commits by {}", commit.display())
}

/// Fills in what `project`'s identity lacks: its account (inferred from
/// which logged-in account can push to `slug`), then who its commits are by.
/// `ask` is called with the candidates when several accounts can push.
///
/// # Errors
/// When the settings cannot be read or saved, or `ask` fails.
pub fn settle(
    home: &Home,
    project: &str,
    slug: &str,
    src: &impl Sources,
    ask: impl FnOnce(&[String]) -> Result<()>,
) -> Result<Settled> {
    let config = Config::read(home)?;
    let own = config.projects.get(project).cloned().unwrap_or_default();
    let (login, inferred) = match own.gh_user {
        Some(l) => (l, false),
        None => match pick_account(src, slug, config.gh_user.as_deref()) {
            AccountPick::One(l) => (l, true),
            AccountPick::Several(ls) => {
                ask(&ls)?;
                return Ok(Settled::Asked(ls));
            }
            AccountPick::Nobody => {
                return Ok(Settled::Unknown(format!(
                    "no logged-in gh account can push to {slug}: gh auth login, then kitchn identity infer (or kitchn identity set --account <login>)"
                )));
            }
        },
    };
    if let Some(c) = own.commit.filter(|_| !inferred) {
        return Ok(Settled::Kept(said(&login, &c)));
    }
    let Some(commit) = commit_for(src, &login) else {
        if inferred {
            update_project(home, project, |p| p.gh_user = Some(login.clone()))?;
        }
        return Ok(Settled::Unknown(format!(
            "GitHub {login}, but GitHub did not say who its commits are by: kitchn identity set --name <name> --email <email>"
        )));
    };
    update_project(home, project, |p| {
        p.gh_user = Some(login.clone());
        p.commit = Some(commit.clone());
    })?;
    Ok(Settled::Saved(said(&login, &commit)))
}

/// The board question for several candidate accounts, asked as `project`'s
/// sous-chef unless the same question is already open. Its answer reaches
/// the sous-chef, which runs the command it names.
///
/// # Errors
/// When the question cannot be recorded.
pub fn ask_account(
    home: &Home,
    project: &str,
    slug: &str,
    root: &Path,
    logins: &[String],
) -> Result<()> {
    let id = crate::sous::task_id(project)?;
    let text = format!(
        "Which GitHub account should kitchn use for {project} ({slug})? {} can all push to it; the account also decides who its commits are by. Then run: kitchn identity set --account <login> -C {}",
        logins.join(", "),
        root.display()
    );
    let open = kitchn_core::questions(home, &id)
        .into_iter()
        .any(|q| q.is_open() && q.text == text);
    if open {
        return Ok(());
    }
    let asking = kitchn_core::Asking {
        text: &text,
        options: logins,
        notes: &[],
        why: None,
        recommended: None,
        action: Some(kitchn_core::AskAction::Decision),
        about: None,
        incident: None,
    };
    kitchn_core::record_question(home, &id, asking, &crate::util::now_utc())?;
    Ok(())
}

/// [`settle`] for the repository at `root`, with the real tools, asking on
/// the board when it must. `None` when it is not on GitHub or gh is missing.
///
/// # Errors
/// When the settings cannot be read or saved, or the question asked.
pub fn settle_repo(home: &Home, repo: &crate::repo::Repo) -> Result<Option<Settled>> {
    let crate::code_host::CodeHost::GitHub { .. } = repo.host else {
        return Ok(None);
    };
    let Some(src) = System::new(&repo.root) else {
        return Ok(None);
    };
    settle(home, &repo.project, &repo.slug, &src, |logins| {
        ask_account(home, &repo.project, &repo.slug, &repo.root, logins)
    })
    .map(Some)
}

/// `git <args>` in `dir`: its trimmed output, `None` on failure or nothing.
fn git_get(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// `git <args>` in `dir`, failing with git's message.
fn git_do(dir: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Whether the repository of `dir` keeps per-worktree settings.
#[must_use]
pub fn worktree_config_on(dir: &Path) -> bool {
    git_get(dir, &["config", "--bool", "extensions.worktreeConfig"]).as_deref() == Some("true")
}

/// The project's commit identity, if it has one.
fn identity_for(home: &Home, dir: &Path) -> Option<CommitIdentity> {
    let project = crate::workspace::project_of(home, dir);
    Config::load(home).ok()?.for_project(&project).commit
}

/// [`apply_to_worktree`], saying when it fails: the worktree's tabs then
/// get the identity from their environment, so the work goes on.
pub fn give_worktree(home: &Home, wt: &Path) {
    if let Err(e) = apply_to_worktree(home, wt) {
        eprintln!("kitchn: {e:#}; its tabs get the project's identity from their environment");
    }
}

/// Gives the new worktree `wt` the project's identity in its own
/// `config.worktree`, when the repository keeps per-worktree settings
/// (else its tabs get it through the environment, [`tab_env`]).
///
/// # Errors
/// When git cannot write the worktree's settings.
pub fn apply_to_worktree(home: &Home, wt: &Path) -> Result<()> {
    let Some(id) = identity_for(home, wt) else {
        return Ok(());
    };
    write_worktree_identity(wt, &id)
}

fn write_worktree_identity(wt: &Path, id: &CommitIdentity) -> Result<()> {
    if !worktree_config_on(wt) {
        return Ok(());
    }
    git_do(wt, &["config", "--worktree", "user.name", &id.name])?;
    git_do(wt, &["config", "--worktree", "user.email", &id.email])
}

/// Environment for a tab in `cwd`: the project's identity as git's author
/// and committer, unless git there already commits as it.
#[must_use]
pub fn tab_env(home: &Home, cwd: &Path) -> Vec<(String, String)> {
    identity_for(home, cwd).map_or_else(Vec::new, |id| env_for(cwd, &id))
}

fn env_for(cwd: &Path, id: &CommitIdentity) -> Vec<(String, String)> {
    let set = git_get(cwd, &["config", "user.name"]).as_deref() == Some(id.name.as_str())
        && git_get(cwd, &["config", "user.email"]).as_deref() == Some(id.email.as_str());
    if set {
        return Vec::new();
    }
    [
        ("GIT_AUTHOR_NAME", &id.name),
        ("GIT_AUTHOR_EMAIL", &id.email),
        ("GIT_COMMITTER_NAME", &id.name),
        ("GIT_COMMITTER_EMAIL", &id.email),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.clone()))
    .collect()
}

/// A commit whose author or committer is not the project's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Foreign {
    /// Its short hash.
    pub sha: String,
    /// Its subject.
    pub subject: String,
    /// `Name <email>` of its author.
    pub author: String,
    /// `Name <email>` of its committer.
    pub committer: String,
}

impl Foreign {
    /// One line for a refusal.
    #[must_use]
    pub fn line(&self) -> String {
        if self.author == self.committer {
            format!("{} {} · by {}", self.sha, self.subject, self.author)
        } else {
            format!(
                "{} {} · author {}, committer {}",
                self.sha, self.subject, self.author, self.committer
            )
        }
    }
}

const SEP: char = '\u{1f}';
const END: char = '\u{1e}';
const LOG_FORMAT: &str = "--format=%h%x1f%an%x1f%ae%x1f%cn%x1f%ce%x1f%s%x1e";

/// The commits in [`LOG_FORMAT`] output whose author or committer is not `id`.
fn foreign_in(log: &str, id: &CommitIdentity) -> Vec<Foreign> {
    let is = |name: &str, email: &str| name == id.name && email.eq_ignore_ascii_case(&id.email);
    log.split(END)
        .filter_map(|rec| {
            let f: Vec<&str> = rec.trim_start_matches('\n').split(SEP).collect();
            let [sha, an, ae, cn, ce, subject] = f.as_slice() else {
                return None;
            };
            (!(is(an, ae) && is(cn, ce))).then(|| Foreign {
                sha: (*sha).to_owned(),
                subject: (*subject).to_owned(),
                author: format!("{an} <{ae}>"),
                committer: format!("{cn} <{ce}>"),
            })
        })
        .collect()
}

/// The commits on `tip` and not on `base`, in the repository at `dir`, that
/// are not by `id` as both author and committer.
///
/// # Errors
/// When git cannot read the range.
pub fn foreign_commits(
    dir: &Path,
    tip: &str,
    base: &str,
    id: &CommitIdentity,
) -> Result<Vec<Foreign>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["log", LOG_FORMAT, tip, "--not", base, "--"])
        .output()
        .context("running git log")?;
    if !out.status.success() {
        bail!(
            "git log {tip} --not {base}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(foreign_in(&String::from_utf8_lossy(&out.stdout), id))
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// Every commit unique to the branch is by the identity (how many).
    Clean(usize),
    /// These are not.
    Foreign(Vec<Foreign>),
    /// The project has no commit identity to check against.
    NoIdentity,
}

/// [`foreign_commits`] for a cook's branch, with its project's identity:
/// against the pull request's head when the task adopted one, else its
/// base, else `origin/HEAD`.
///
/// # Errors
/// When the task has no worktree or branch, or git cannot read them.
pub fn check_task(home: &Home, meta: &TaskMeta) -> Result<Check> {
    let wt = meta
        .worktree
        .as_deref()
        .context("the task has no worktree")?;
    let branch = meta.branch.as_deref().context("the task has no branch")?;
    // An adopted pull request keeps its author's commits: only those made
    // since it was adopted must be by the identity.
    let base = match crate::adopt::Adopted::of(meta)? {
        Some(adopted) => adopted.head,
        None => meta
            .extra_str("base")
            .unwrap_or_else(|| "origin/HEAD".to_owned()),
    };
    check_branch(home, wt, &format!("refs/heads/{branch}"), &base)
}

/// [`foreign_commits`] for `tip` against `base` in `dir`, with its
/// project's identity.
///
/// # Errors
/// When git cannot read them.
pub fn check_branch(home: &Home, dir: &Path, tip: &str, base: &str) -> Result<Check> {
    let Some(id) = identity_for(home, dir) else {
        return Ok(Check::NoIdentity);
    };
    let found = foreign_commits(dir, tip, base, &id)?;
    if found.is_empty() {
        let n = git_get(dir, &["rev-list", "--count", tip, "--not", base, "--"])
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        return Ok(Check::Clean(n));
    }
    Ok(Check::Foreign(found))
}

/// Refuses a push of `meta`'s branch when a commit unique to it is not by
/// its project's identity, listing them.
///
/// # Errors
/// The refusal, or when the branch cannot be read.
pub fn guard_push(home: &Home, meta: &TaskMeta) -> Result<()> {
    match check_task(home, meta)? {
        Check::Clean(_) => Ok(()),
        Check::Foreign(found) => bail!("{}", refusal(&found)),
        Check::NoIdentity => bail!(
            "its project has no commit identity to check its commits against: kitchn identity infer (or kitchn identity set)"
        ),
    }
}

/// The refusal for `found`.
#[must_use]
pub fn refusal(found: &[Foreign]) -> String {
    let mut s = format!(
        "{} commit{} not match the project's identity (kitchn identity show); redo them before pushing (git commit --amend --reset-author, or rebase with --exec 'git commit --amend --no-edit --reset-author'):",
        found.len(),
        if found.len() == 1 { " does" } else { "s do" }
    );
    for f in found {
        s.push_str("\n  ");
        s.push_str(&f.line());
    }
    s
}

/// What enabling per-worktree settings in the repository at `root` changes:
/// the line for its shared config, then kitchn's worktrees that get the
/// identity in their own `config.worktree`.
///
/// # Errors
/// When the repository's shared config makes the switch unsafe (a bare
/// repository, or `core.worktree` set).
pub fn worktree_config_plan(home: &Home, root: &Path) -> Result<(String, Vec<PathBuf>)> {
    if git_get(root, &["config", "--local", "--bool", "core.bare"]).as_deref() == Some("true")
        || git_get(root, &["config", "--local", "core.worktree"]).is_some()
    {
        bail!(
            "{} sets core.bare or core.worktree in its shared config; move it to config.worktree by hand first (git help config, extensions.worktreeConfig)",
            root.display()
        );
    }
    let list = git_get(root, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    let ours = list
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(PathBuf::from)
        .filter(|p| p.starts_with(home.root()))
        .collect();
    let common = git_get(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .unwrap_or_else(|| root.join(".git").display().to_string());
    Ok((
        format!(
            "extensions.worktreeConfig = true in {common}/config (this repository only; your global git config is untouched)"
        ),
        ours,
    ))
}

/// Enables per-worktree settings in the repository at `root` and writes the
/// identity into each of `worktrees`.
///
/// # Errors
/// When git cannot write a setting.
pub fn enable_worktree_config(
    root: &Path,
    worktrees: &[PathBuf],
    id: &CommitIdentity,
) -> Result<()> {
    git_do(
        root,
        &["config", "--local", "extensions.worktreeConfig", "true"],
    )?;
    for wt in worktrees {
        write_worktree_identity(wt, id)?;
    }
    Ok(())
}

/// [`settle`] for `project` from its sous-chef's record, when it has its
/// own account and is on GitHub: what the board's Setup says after saving.
#[must_use]
pub fn settle_project(home: &Home, project: &str) -> Option<String> {
    let own = Config::read(home)
        .ok()?
        .projects
        .get(project)?
        .gh_user
        .clone();
    own.as_ref()?;
    let meta = crate::sous::Sous::new(home, project).meta()?;
    let crate::code_host::CodeHost::GitHub { .. } =
        crate::code_host::CodeHost::from_repo(&meta.repo, "gh".into())
    else {
        return None;
    };
    let src = System::new(&meta.root)?;
    Some(
        settle(home, project, &meta.repo, &src, |logins| {
            ask_account(home, project, &meta.repo, &meta.root, logins)
        })
        .map_or_else(|e| format!("identity not inferred: {e:#}"), |s| s.line()),
    )
}

/// `kitchn identity show`.
pub fn run_show(dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let repo = crate::repo::Repo::resolve(dir)?;
    let c = Config::load(&home)?.for_project(&repo.project);
    println!("{} identity", repo.project);
    println!(
        "  account    {}",
        c.gh_user.as_deref().unwrap_or("(gh's active account)")
    );
    println!(
        "  commits    {}",
        c.commit.as_ref().map_or_else(
            || "(git's own settings: kitchn identity infer)".to_owned(),
            CommitIdentity::display
        )
    );
    println!(
        "  worktrees  {}",
        if worktree_config_on(&repo.root) {
            "each kitchn worktree's config.worktree"
        } else {
            "GIT_AUTHOR_* and GIT_COMMITTER_* in kitchn's tabs (kitchn identity worktree-config to keep it in each worktree)"
        }
    );
    println!(
        "  workers    {}",
        match c.workers_gh {
            kitchn_core::WorkersGh::Account => "may use gh as the account",
            kitchn_core::WorkersGh::None => "get a gh with no account (workersGh)",
        }
    );
    Ok(())
}

/// `kitchn identity infer`.
pub fn run_infer(dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let repo = crate::repo::Repo::resolve(dir)?;
    match settle_repo(&home, &repo)? {
        Some(s) => println!("{}: {}", repo.project, s.line()),
        None => println!(
            "{}: not on GitHub, or gh is missing; kitchn identity set --name <name> --email <email>",
            repo.project
        ),
    }
    Ok(())
}

/// `kitchn identity set`.
pub fn run_set(
    dir: &Path,
    account: Option<&str>,
    name: Option<&str>,
    email: Option<&str>,
) -> Result<()> {
    let home = Home::from_env()?;
    let repo = crate::repo::Repo::resolve(dir)?;
    if account.is_none() && name.is_none() && email.is_none() {
        bail!("nothing to set: give --account, or --name and --email");
    }
    if let Some(login) = account {
        if !valid_login(login) {
            bail!("{login:?} is not a GitHub login");
        }
        if !crate::account::accounts()
            .iter()
            .any(|a| a.login == login && a.ok())
        {
            bail!("gh is not logged in to {login} (gh auth status); gh auth login, then try again");
        }
    }
    let stored = Config::read(&home)?
        .projects
        .get(&repo.project)
        .cloned()
        .unwrap_or_default();
    // Another account never keeps the previous account's name and email.
    let base = match account {
        Some(login) if name.is_none() || email.is_none() => {
            let found = System::new(&repo.root).and_then(|s| commit_for(&s, login));
            if found.is_none() {
                bail!(
                    "GitHub did not say who {login}'s commits are by: give both --name and --email"
                );
            }
            found
        }
        Some(_) | None => stored.commit.clone(),
    };
    let commit = match (name, email, base) {
        (Some(n), Some(e), _) => CommitIdentity::new(n, e)?,
        (n, e, Some(b)) => CommitIdentity::new(n.unwrap_or(&b.name), e.unwrap_or(&b.email))?,
        (_, _, None) => {
            bail!("no commit identity to start from: give both --name and --email")
        }
    };
    update_project(&home, &repo.project, |p| {
        if let Some(login) = account {
            p.gh_user = Some(login.to_owned());
        }
        p.commit = Some(commit.clone());
    })?;
    let login = account
        .map(str::to_owned)
        .or(stored.gh_user)
        .unwrap_or_else(|| "(gh's active account)".to_owned());
    println!(
        "{}: {}; new tabs use it, open ones keep theirs",
        repo.project,
        said(&login, &commit)
    );
    Ok(())
}

/// `kitchn identity check`.
pub fn run_check(task: Option<&str>, dir: &Path) -> Result<()> {
    let home = Home::from_env()?;
    let (check, project) = if let Some(t) = task {
        let meta = home.load(&kitchn_core::TaskId::new(t)?)?;
        (check_task(&home, &meta)?, meta.id.to_string())
    } else {
        let repo = crate::repo::Repo::resolve(dir)?;
        (
            check_branch(&home, &repo.root, "HEAD", &repo.default_base())?,
            repo.project,
        )
    };
    match check {
        Check::Clean(n) => {
            println!(
                "{project}: {n} commit(s) unique to the branch, all by the project's identity"
            );
            Ok(())
        }
        Check::Foreign(found) => bail!("{}", refusal(&found)),
        Check::NoIdentity => {
            bail!("{project} has no commit identity to check against: kitchn identity infer")
        }
    }
}

/// `kitchn identity worktree-config`.
pub fn run_worktree_config(dir: &Path, confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let repo = crate::repo::Repo::resolve(dir)?;
    let id = Config::load(&home)?
        .for_project(&repo.project)
        .commit
        .context("no commit identity yet: kitchn identity infer, or kitchn identity set")?;
    if worktree_config_on(&repo.root) {
        println!(
            "{}: per-worktree settings are already on; new worktrees get {}",
            repo.project,
            id.display()
        );
        return Ok(());
    }
    let (line, worktrees) = worktree_config_plan(&home, &repo.root)?;
    println!("{}: this sets", repo.project);
    println!("  {line}");
    for wt in &worktrees {
        println!(
            "  user.name and user.email = {} in {}'s config.worktree",
            id.display(),
            wt.display()
        );
    }
    if !confirm {
        println!("nothing changed; run it again with --confirm");
        return Ok(());
    }
    enable_worktree_config(&repo.root, &worktrees, &id)?;
    println!(
        "done: kitchn's new worktrees of {} commit as {}",
        repo.project,
        id.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// gh and git as tests say they are: accounts, and `gh api` answers
    /// by (login, path).
    #[derive(Default)]
    struct Fake {
        accounts: Vec<GhAccount>,
        api: BTreeMap<(String, String), String>,
        git_name: Option<String>,
    }

    impl Fake {
        fn account(mut self, login: &str, push: bool) -> Self {
            self.accounts.push(GhAccount {
                login: login.into(),
                active: false,
                state: "success".into(),
            });
            self.api.insert(
                (login.into(), "repos/acme/shop".into()),
                format!(r#"{{"permissions":{{"push":{push},"pull":true}}}}"#),
            );
            self
        }

        fn answers(mut self, login: &str, path: &str, json: &str) -> Self {
            self.api.insert((login.into(), path.into()), json.into());
            self
        }
    }

    impl Sources for Fake {
        fn accounts(&self) -> Vec<GhAccount> {
            self.accounts.clone()
        }
        fn api(&self, login: &str, path: &str) -> Option<String> {
            self.api.get(&(login.into(), path.into())).cloned()
        }
        fn git_name(&self) -> Option<String> {
            self.git_name.clone()
        }
    }

    fn house() -> (tempfile::TempDir, Home) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        (tmp, home)
    }

    fn no_ask(_: &[String]) -> Result<()> {
        unreachable!("nothing to ask")
    }

    #[test]
    fn each_gh_call_carries_its_accounts_token() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let src = System {
            gh: crate::account::fake_gh(tmp.path()),
            root: tmp.path().to_path_buf(),
        };
        for login in ["acme-a", "acme-b"] {
            assert_eq!(
                src.api(login, "repos/acme/shop").as_deref().map(str::trim),
                // Both the token and the call name github.com, whatever GH_HOST says.
                Some(
                    format!(
                        r#"{{"token":"for-{login}@github.com","path":"repos/acme/shop","host":"github.com"}}"#
                    )
                    .as_str()
                )
            );
        }
        // A login that could inject into the command is never asked for.
        assert_eq!(src.api("acme;id", "user"), None);
    }

    #[test]
    fn the_account_that_can_push_is_picked() {
        let src = Fake::default()
            .account("acme-personal", false)
            .account("acme-work", true);
        assert_eq!(
            pick_account(&src, "acme/shop", None),
            AccountPick::One("acme-work".into())
        );
    }

    #[test]
    fn two_accounts_that_can_push_are_both_offered_unless_one_is_the_default() {
        let src = Fake::default()
            .account("acme-a", true)
            .account("acme-b", true);
        assert_eq!(
            pick_account(&src, "acme/shop", None),
            AccountPick::Several(vec!["acme-a".into(), "acme-b".into()])
        );
        assert_eq!(
            pick_account(&src, "acme/shop", Some("acme-b")),
            AccountPick::One("acme-b".into())
        );
    }

    #[test]
    fn nobody_when_no_account_can_push_or_the_slug_is_odd() {
        let src = Fake::default().account("acme-a", false);
        assert_eq!(pick_account(&src, "acme/shop", None), AccountPick::Nobody);
        let src = Fake::default().account("acme-a", true);
        for slug in ["acme/../x", "acme", "acme/shop?x=1", "../shop"] {
            assert_eq!(
                pick_account(&src, slug, None),
                AccountPick::Nobody,
                "{slug}"
            );
        }
    }

    #[test]
    fn broken_accounts_are_not_asked() {
        let mut src = Fake::default().account("acme-a", true);
        if let Some(a) = src.accounts.first_mut() {
            a.state = "error".into();
        }
        assert_eq!(pick_account(&src, "acme/shop", None), AccountPick::Nobody);
    }

    #[test]
    fn the_email_is_the_primary_verified_one_else_noreply() {
        let src = Fake::default()
            .answers(
                "acme-work",
                "user",
                r#"{"id":42,"login":"acme-work","name":"Acme Dev"}"#,
            )
            .answers(
                "acme-work",
                "user/emails",
                r#"[{"email":"old@acme.test","primary":false,"verified":true},
                    {"email":"dev@acme.test","primary":true,"verified":true}]"#,
            );
        assert_eq!(
            commit_for(&src, "acme-work")
                .map(|c| c.display())
                .as_deref(),
            Some("Acme Dev <dev@acme.test>")
        );
        // No user:email scope: the emails call fails.
        let src = Fake::default().answers(
            "acme-work",
            "user",
            r#"{"id":42,"login":"acme-work","name":null}"#,
        );
        let src = Fake {
            git_name: Some("Git Name".into()),
            ..src
        };
        assert_eq!(
            commit_for(&src, "acme-work")
                .map(|c| c.display())
                .as_deref(),
            Some("Git Name <42+acme-work@users.noreply.github.com>")
        );
    }

    #[test]
    fn an_unverified_primary_is_not_used_and_the_login_names_last() {
        let src = Fake::default()
            .answers(
                "acme-work",
                "user",
                r#"{"id":7,"login":"acme-work","name":" "}"#,
            )
            .answers(
                "acme-work",
                "user/emails",
                r#"[{"email":"dev@acme.test","primary":true,"verified":false}]"#,
            );
        assert_eq!(
            commit_for(&src, "acme-work")
                .map(|c| c.display())
                .as_deref(),
            Some("acme-work <7+acme-work@users.noreply.github.com>")
        );
        assert_eq!(commit_for(&Fake::default(), "acme-work"), None);
    }

    #[test]
    fn settle_saves_the_inferred_identity() {
        let (_tmp, home) = house();
        let src = Fake::default().account("acme-work", true).answers(
            "acme-work",
            "user",
            r#"{"id":42,"login":"acme-work","name":"Acme Dev"}"#,
        );
        let s = settle(&home, "shop", "acme/shop", &src, no_ask)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            s,
            Settled::Saved(
                "GitHub acme-work · commits by Acme Dev <42+acme-work@users.noreply.github.com>"
                    .into()
            )
        );
        let c = Config::read(&home).unwrap_or_else(|e| unreachable!("{e}"));
        let p = c.for_project("shop");
        assert_eq!(p.gh_user.as_deref(), Some("acme-work"));
        assert_eq!(
            p.commit.map(|c| c.email).as_deref(),
            Some("42+acme-work@users.noreply.github.com")
        );
        // Once set, it is kept: gh is not asked again.
        let s = settle(&home, "shop", "acme/shop", &Fake::default(), no_ask)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(s, Settled::Kept(_)), "{s:?}");
    }

    #[test]
    fn settle_asks_when_two_accounts_can_push_and_saves_nothing() {
        let (_tmp, home) = house();
        let src = Fake::default()
            .account("acme-a", true)
            .account("acme-b", true);
        let mut asked = Vec::new();
        let s = settle(&home, "shop", "acme/shop", &src, |ls| {
            asked = ls.to_vec();
            Ok(())
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(s, Settled::Asked(vec!["acme-a".into(), "acme-b".into()]));
        assert_eq!(asked, ["acme-a", "acme-b"]);
        let c = Config::read(&home).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!c.projects.contains_key("shop"));
    }

    #[test]
    fn settle_says_why_when_nobody_can_push() {
        let (_tmp, home) = house();
        let s = settle(&home, "shop", "acme/shop", &Fake::default(), no_ask)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            matches!(&s, Settled::Unknown(w) if w.starts_with("no logged-in gh account can push to acme/shop")),
            "{s:?}"
        );
    }

    #[test]
    fn the_board_question_offers_each_account_once() {
        let (_tmp, home) = house();
        let logins = vec!["acme-a".to_owned(), "acme-b".to_owned()];
        for _ in 0..2 {
            ask_account(&home, "shop", "acme/shop", Path::new("/w/shop"), &logins)
                .unwrap_or_else(|e| unreachable!("{e}"));
        }
        let id = crate::sous::task_id("shop").unwrap_or_else(|e| unreachable!("{e}"));
        let qs = kitchn_core::questions(&home, &id);
        assert_eq!(qs.len(), 1);
        let q = qs.first().unwrap_or_else(|| unreachable!());
        assert_eq!(q.options, logins);
        assert!(
            q.text
                .contains("kitchn identity set --account <login> -C /w/shop")
        );
    }

    fn id() -> CommitIdentity {
        CommitIdentity::new("Acme Dev", "dev@acme.test").unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn foreign_authors_and_committers_are_listed() {
        let log = "a1\u{1f}Acme Dev\u{1f}DEV@acme.test\u{1f}Acme Dev\u{1f}dev@acme.test\u{1f}feat: ok\u{1e}\n\
                   b2\u{1f}Other\u{1f}other@acme.test\u{1f}Other\u{1f}other@acme.test\u{1f}fix: theirs\u{1e}\n\
                   c3\u{1f}Acme Dev\u{1f}dev@acme.test\u{1f}Other\u{1f}other@acme.test\u{1f}docs: rebased\u{1e}\n";
        let found = foreign_in(log, &id());
        assert_eq!(
            found.iter().map(Foreign::line).collect::<Vec<_>>(),
            [
                "b2 fix: theirs · by Other <other@acme.test>",
                "c3 docs: rebased · author Acme Dev <dev@acme.test>, committer Other <other@acme.test>",
            ]
        );
        assert!(foreign_in("", &id()).is_empty());
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .env_remove("GIT_AUTHOR_NAME")
            .env_remove("GIT_AUTHOR_EMAIL")
            .env_remove("GIT_COMMITTER_NAME")
            .env_remove("GIT_COMMITTER_EMAIL")
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit_as(dir: &Path, who: &CommitIdentity, msg: &str) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                msg,
            ])
            .envs(env_for(Path::new("/nonexistent"), who))
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn a_branch_with_a_foreign_author_is_refused_and_its_own_passes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = tmp.path();
        sh(root, &["init", "-q", "-b", "main"]);
        let other =
            CommitIdentity::new("Other", "other@acme.test").unwrap_or_else(|e| unreachable!("{e}"));
        commit_as(root, &other, "chore: base by someone else");
        sh(root, &["checkout", "-q", "-b", "cook"]);
        commit_as(root, &id(), "feat: mine");
        assert_eq!(
            foreign_commits(root, "refs/heads/cook", "main", &id())
                .unwrap_or_else(|e| unreachable!("{e}")),
            []
        );
        commit_as(root, &other, "fix: not mine");
        let found = foreign_commits(root, "refs/heads/cook", "main", &id())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(found.len(), 1);
        assert!(refusal(&found).contains("fix: not mine · by Other <other@acme.test>"));
        assert!(foreign_commits(root, "refs/heads/nope", "main", &id()).is_err());
    }

    #[test]
    fn an_adopted_pull_requests_own_commits_are_not_checked() {
        let (tmp, home) = house();
        let root = tmp.path().join("shop");
        std::fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        sh(&root, &["init", "-q", "-b", "main"]);
        let other =
            CommitIdentity::new("Bob", "bob@acme.test").unwrap_or_else(|e| unreachable!("{e}"));
        commit_as(&root, &other, "chore: base");
        let base = sh(&root, &["rev-parse", "HEAD"]);
        sh(&root, &["checkout", "-q", "-b", "bob/cart"]);
        commit_as(&root, &other, "fix: bob's cart");
        let adopted_at = sh(&root, &["rev-parse", "HEAD"]);
        commit_as(&root, &id(), "fix: carry on");
        std::fs::write(
            home.root().join("config.json"),
            r#"{"commit": {"name": "Acme Dev", "email": "dev@acme.test"}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let meta = |adopted: Option<&str>| -> TaskMeta {
            let mut m = serde_json::json!({
                "id": "shop-pr77", "role": "cook", "repo": "acme/shop",
                "root": root, "worktree": root, "branch": "bob/cart",
                "agent": "claude", "base": base,
            });
            if let Some(head) = adopted {
                m["adopted"] = serde_json::json!({
                    "number": 77, "title": "Fix the cart", "url": "", "author": "bob",
                    "ownership": {"kind": "foreign", "why": "by bob"},
                    "push": {"kind": "origin", "branch": "bob/cart"},
                    "baseBranch": "main", "head": head,
                });
            }
            serde_json::from_value(m).unwrap_or_else(|e| unreachable!("{e}"))
        };
        // Adopted: only the commit made since counts.
        let r = check_task(&home, &meta(Some(&adopted_at)));
        assert!(matches!(r, Ok(Check::Clean(1))), "{r:?}");
        // A cook's own branch: every commit since its base counts.
        assert!(matches!(
            check_task(&home, &meta(None)),
            Ok(Check::Foreign(f)) if f.len() == 1
        ));
    }

    #[test]
    fn the_worktree_gets_the_identity_only_once_the_repository_allows_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = tmp.path().join("shop");
        std::fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        sh(&root, &["init", "-q", "-b", "main"]);
        commit_as(&root, &id(), "chore: start");
        let wt = tmp.path().join("wt");
        sh(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "cook",
                &wt.display().to_string(),
            ],
        );
        // Not allowed yet: nothing written, the tab gets it from its environment.
        write_worktree_identity(&wt, &id()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(git_get(&wt, &["config", "--worktree", "user.email"]), None);
        let env = env_for(&wt, &id());
        assert!(env.contains(&("GIT_COMMITTER_EMAIL".into(), "dev@acme.test".into())));
        assert_eq!(env.len(), 4);
        enable_worktree_config(&root, std::slice::from_ref(&wt), &id())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            git_get(&wt, &["config", "--worktree", "user.email"]).as_deref(),
            Some("dev@acme.test")
        );
        // The main checkout keeps git's own settings.
        assert_eq!(
            git_get(&root, &["config", "--worktree", "user.email"]),
            None
        );
        assert!(env_for(&wt, &id()).is_empty());
    }

    #[test]
    fn a_bare_repository_is_not_switched() {
        let (_h, home) = house();
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        sh(tmp.path(), &["init", "-q", "--bare"]);
        assert!(worktree_config_plan(&home, tmp.path()).is_err());
    }
}
