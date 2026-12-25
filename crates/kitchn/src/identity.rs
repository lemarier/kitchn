//! A project's identity: the GitHub account kitchn uses for it (`ghUser`,
//! see [`crate::account`]) and who its commits are by (`commit`).
//!
//! `kitchn new` and the board's Setup infer it: the logged-in gh account that
//! can push to the repository, that account's primary verified email (else
//! its noreply address), or the one of its addresses the key git signs with
//! is known by, its name and how its commits are signed
//! ([`crate::signing`]). Several accounts that can push make a question on
//! the board. Worktrees kitchn creates commit as the identity:
//! through their own `config.worktree` once the repository allows it
//! (`kitchn identity worktree-config`), else through `GIT_AUTHOR_*` and
//! `GIT_COMMITTER_*` (and `GIT_CONFIG_*` for signing) in their tabs. An
//! agent's tab turns signing off over all of that ([`UNSIGNED`]): `kitchn
//! fold` signs, outside it. Before a push is asked for, every commit unique
//! to the branch must be by the identity and signed as it says, or as git's
//! own settings do. The owner's global git
//! config and gh's active account are never changed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use kitchn_core::{CommitIdentity, Config, Home, ProjectConfig, Signing, TaskMeta, valid_login};
use serde::Deserialize;

use crate::account::GhAccount;
use crate::signing::KeyOwner;

/// What inference reads from the outside: gh's accounts, GitHub's API as one
/// of them, and git's settings. [`System`] asks the real tools; tests fake it.
pub trait Sources {
    /// The github.com accounts gh is logged in to.
    fn accounts(&self) -> Vec<GhAccount>;
    /// `gh api <path>` as `login`: its output, `None` when it fails.
    fn api(&self, login: &str, path: &str) -> Option<String>;
    /// A git setting for the repository (its own, else the owner's global
    /// one), if set.
    fn git_config(&self, key: &str) -> Option<String>;
    /// `gpg --list-keys --with-colons <query>`: public keys only.
    fn gpg_list(&self, query: &str) -> Option<String>;
    /// A public key file (`.pub` only, see [`crate::signing::read_pub`]).
    fn read_public_key(&self, path: &Path) -> Option<String>;
    /// The text of git's allowed-signers file (`gpg.ssh.allowedSignersFile`),
    /// if it names one.
    fn allowed_signers(&self) -> Option<String>;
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
        let account = crate::github_budget::Account::login(login)?;
        let token = self.token(login)?;
        crate::github_budget::guarded_as(&account, || {
            let out = Command::new(&self.gh)
                .args(["api", path, "--hostname", "github.com"])
                .env("GH_TOKEN", token)
                .env_remove("GITHUB_TOKEN")
                .output()?;
            if !out.status.success() {
                anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        })
        .ok()
    }

    fn git_config(&self, key: &str) -> Option<String> {
        git_get(&self.root, &["config", "--get", key])
    }

    fn gpg_list(&self, query: &str) -> Option<String> {
        let gpg = self
            .git_config("gpg.program")
            .unwrap_or_else(|| "gpg".to_owned());
        let out = Command::new(gpg)
            .args([
                "--batch",
                "--no-tty",
                "--no-auto-check-trustdb",
                "--with-colons",
                "--list-keys",
                "--",
                query,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn read_public_key(&self, path: &Path) -> Option<String> {
        crate::signing::read_pub(path)
    }

    fn allowed_signers(&self) -> Option<String> {
        let path = git_get(
            &self.root,
            &[
                "config",
                "--type=path",
                "--get",
                "gpg.ssh.allowedSignersFile",
            ],
        )?;
        std::fs::read_to_string(self.root.join(path)).ok()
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
pub(crate) fn valid_slug(slug: &str) -> bool {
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

/// The primary verified address in `gh api user/emails` output, if any, and
/// every verified one; `None` when it does not read.
fn primary_and_verified(json: &str) -> Option<(Option<String>, Vec<String>)> {
    let mut all: Vec<Address> = serde_json::from_str(json).ok()?;
    all.retain(|e| e.verified);
    let primary = all.iter().find(|e| e.primary).map(|e| e.email.clone());
    Some((primary, all.into_iter().map(|e| e.email).collect()))
}

/// GitHub's private address for an account.
fn noreply(id: u64, login: &str) -> String {
    format!("{id}+{login}@users.noreply.github.com")
}

/// An account as GitHub tells it: its name, and the addresses its commits
/// may carry.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Person {
    /// Its name, else git's, else the login.
    name: String,
    /// Its primary verified address, else its noreply one.
    usual: String,
    /// Every address it may use, the usual one first.
    emails: Vec<String>,
    /// Whether GitHub gave its verified addresses (gh's token may lack the
    /// scope).
    emails_read: bool,
}

/// `login`'s [`Person`]; `None` when GitHub does not answer for it.
fn person(src: &impl Sources, login: &str) -> Option<Person> {
    let user: User = serde_json::from_str(&src.api(login, "user")?).ok()?;
    let read = src
        .api(login, "user/emails")
        .and_then(|j| primary_and_verified(&j));
    let emails_read = read.is_some();
    let (primary, verified) = read.unwrap_or_default();
    let private = noreply(user.id, &user.login);
    let usual = primary.unwrap_or_else(|| private.clone());
    let mut emails = vec![usual.clone()];
    // The form GitHub gave accounts before their id was in it.
    let old_private = format!("{}@users.noreply.github.com", user.login);
    for email in verified.into_iter().chain([private, old_private]) {
        if !emails.contains(&email) {
            emails.push(email);
        }
    }
    let name = user
        .name
        .filter(|n| !n.trim().is_empty())
        .or_else(|| src.git_config("user.name"))
        .unwrap_or_else(|| user.login.clone());
    Some(Person {
        name,
        usual,
        emails,
        emails_read,
    })
}

/// Who `login`'s commits are by, whatever git signs with: its name and its
/// usual address. `None` when GitHub does not answer for it.
pub fn commit_for(src: &impl Sources, login: &str) -> Option<CommitIdentity> {
    let who = person(src, login)?;
    CommitIdentity::new(&who.name, &who.usual).ok()
}

/// Who an account's commits are by, given the key git signs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Author {
    /// This identity, and why its address is not the account's usual one,
    /// when it is not.
    Found(CommitIdentity, Option<String>),
    /// The signing key is known by none of the account's addresses, nor by
    /// git's own, or whose it is cannot be read: why, and what to do.
    KeyMismatch(String),
    /// GitHub did not answer for the account.
    Unanswered,
}

impl Author {
    /// `login`'s identity and what to say of its address, else where that
    /// leaves the project.
    fn settled(self, login: &str) -> Result<(CommitIdentity, Option<String>), Settled> {
        match self {
            Self::Found(commit, why) => Ok((commit, why)),
            Self::KeyMismatch(why) => Err(Settled::Refused(format!("GitHub {login}, but {why}"))),
            Self::Unanswered => Err(Settled::Unknown(format!(
                "GitHub {login}, but GitHub did not say who its commits are by: kitchn identity set --name <name> --email <email>"
            ))),
        }
    }
}

/// Who `login`'s commits are by: its name, and the first of its addresses
/// (its usual one, its other verified ones, its noreply ones, then git's
/// `user.email`) that the key git signs with is known by. An SSH key no
/// address is given for leaves the usual one; a key that cannot be read
/// leaves none.
pub fn author_for(src: &impl Sources, login: &str) -> Author {
    let Some(who) = person(src, login) else {
        return Author::Unanswered;
    };
    let identity = |email: &str, why| {
        CommitIdentity::new(&who.name, email)
            .map_or(Author::Unanswered, |id| Author::Found(id, why))
    };
    let set = format!(
        "kitchn identity set --account {login} --email <address>, or with another key --sign <openpgp:<key id>|ssh:<.pub file>|off>"
    );
    let key = match crate::signing::key_owner(src) {
        KeyOwner::Unsaid => return identity(&who.usual, None),
        KeyOwner::Known(key) if key.has(&who.usual) => return identity(&who.usual, None),
        KeyOwner::Known(key) => key,
        KeyOwner::Unreadable(why) => {
            return Author::KeyMismatch(format!(
                "{why}, so kitchn cannot tell which address its commits need. Make the key readable here (gpg --list-keys, or its .pub file) and run kitchn identity infer again, or set it: {set}"
            ));
        }
    };
    if let Some(email) = who.emails.iter().find(|e| key.has(e)) {
        return identity(
            email,
            Some(format!("not {}, which the {} lacks", who.usual, key.key)),
        );
    }
    let own = src.git_config("user.email").filter(|e| key.has(e));
    if let Some(email) = own {
        let unlisted = if who.emails_read {
            format!("{login} has not verified it on GitHub")
        } else {
            format!("kitchn could not read {login}'s addresses to check it is one")
        };
        return identity(
            &email,
            Some(format!(
                "git's user.email, not {}, which the {} lacks; {unlisted}",
                who.usual, key.key
            )),
        );
    }
    let hint = if who.emails_read {
        String::new()
    } else {
        format!(
            " kitchn could not read {login}'s addresses: gh auth refresh -s user:email, then kitchn identity infer, may find one."
        )
    };
    Author::KeyMismatch(format!(
        "the {} git signs with is for {}, which is not an address of GitHub {login} ({}): its commits would show Unverified.{hint} Else set it: {set}",
        key.key,
        key.emails.join(", "),
        who.emails.join(", "),
    ))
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
    /// No address fits the key git signs with, so no commit identity was
    /// saved: why, and what to do.
    Refused(String),
}

impl Settled {
    /// One line for the owner.
    #[must_use]
    pub fn line(&self) -> String {
        match self {
            Self::Kept(s) | Self::Saved(s) | Self::Unknown(s) | Self::Refused(s) => s.clone(),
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

/// What [`settle`] asks the owner on the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask<'a> {
    /// Which of these accounts, all able to push.
    Account(&'a [String]),
    /// How to sign as `email`: why git's own setup does not do, and the
    /// choices.
    Signing {
        /// The commit email.
        email: &'a str,
        /// Why the current setup does not do.
        why: &'a str,
        /// What the owner may pick.
        choices: &'a [crate::signing::Choice],
    },
}

/// One line for a signing decision.
fn signing_said(signing: &Signing, why: &str) -> String {
    match signing {
        Signing::Off => format!("unsigned ({why})"),
        Signing::Key { format, .. } => format!("signed with {} ({why})", format.as_git()),
    }
}

/// Fills in what `project`'s identity lacks: its account (inferred from
/// which logged-in account can push to `slug`), who its commits are by,
/// then how they are signed. `ask` is called when the owner must choose.
///
/// # Errors
/// When the settings cannot be read or saved, or `ask` fails.
pub fn settle(
    home: &Home,
    project: &str,
    slug: &str,
    src: &impl Sources,
    mut ask: impl FnMut(Ask<'_>) -> Result<()>,
) -> Result<Settled> {
    let config = Config::read(home)?;
    let own = config.projects.get(project).cloned().unwrap_or_default();
    let (login, inferred) = match own.gh_user {
        Some(l) => (l, false),
        None => match pick_account(src, slug, config.gh_user.as_deref()) {
            AccountPick::One(l) => (l, true),
            AccountPick::Several(ls) => {
                ask(Ask::Account(&ls))?;
                return Ok(Settled::Asked(ls));
            }
            AccountPick::Nobody => {
                return Ok(Settled::Unknown(format!(
                    "no logged-in gh account can push to {slug}: gh auth login, then kitchn identity infer (or kitchn identity set --account <login>)"
                )));
            }
        },
    };
    let kept = own.commit.filter(|_| !inferred);
    let fresh = kept.is_none();
    let author = kept.map_or_else(|| author_for(src, &login), |c| Author::Found(c, None));
    let found = author.settled(&login);
    let (commit, why) = match found {
        Ok(found) => found,
        Err(left) => {
            // Its account is known all the same.
            if inferred {
                update_project(home, project, |p| p.gh_user = Some(login.clone()))?;
            }
            return Ok(left);
        }
    };
    let mut line = said(&login, &commit);
    if let Some(why) = why {
        line = format!("{line} ({why})");
    }
    let (commit, signed) = if commit.signing.is_some() {
        (commit, false)
    } else {
        match crate::signing::infer(src, &login, &commit.email) {
            crate::signing::Plan::Decided(signing, why) => {
                line.push_str(" · ");
                line.push_str(&signing_said(&signing, &why));
                (commit.signed(Some(signing)), true)
            }
            crate::signing::Plan::Choose(why, choices) => {
                ask(Ask::Signing {
                    email: &commit.email,
                    why: &why,
                    choices: &choices,
                })?;
                line =
                    format!("{line} · signing: {why}; how to sign is on the board's Questions tab");
                (commit, false)
            }
        }
    };
    if !(fresh || signed) {
        return Ok(Settled::Kept(line));
    }
    update_project(home, project, |p| {
        p.gh_user = Some(login.clone());
        p.commit = Some(commit.clone());
    })?;
    Ok(Settled::Saved(line))
}

/// `question` on the board, asked as `project`'s sous-chef, with
/// `options`, unless the same question is already open. Its answer
/// reaches the sous-chef, which runs the command it names.
fn ask_once(home: &Home, project: &str, question: &str, options: &[String]) -> Result<()> {
    let id = crate::sous::task_id(project)?;
    let open = kitchn_core::questions(home, &id)
        .into_iter()
        .any(|q| q.is_open() && q.text == question);
    if open {
        return Ok(());
    }
    let asking = kitchn_core::Asking {
        text: question,
        options,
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

/// The board question for what [`settle`] could not decide.
///
/// # Errors
/// When the question cannot be recorded.
pub fn ask_board(home: &Home, project: &str, slug: &str, root: &Path, ask: Ask<'_>) -> Result<()> {
    match ask {
        Ask::Account(logins) => ask_once(
            home,
            project,
            &format!(
                "Which GitHub account should kitchn use for {project} ({slug})? {} can all push to it; the account also decides who its commits are by. Then run: kitchn identity set --account <login> -C {}",
                logins.join(", "),
                root.display()
            ),
            logins,
        ),
        Ask::Signing {
            email,
            why,
            choices,
        } => {
            let values: Vec<String> = choices
                .iter()
                .enumerate()
                .map(|(n, c)| format!("{}) {}", n.saturating_add(1), c.signing))
                .collect();
            ask_once(
                home,
                project,
                &format!(
                    "How should {project}'s commits as {email} be signed? {why}. Then run: kitchn identity set --sign <value> -C {}, the value for each option: {}",
                    root.display(),
                    values.join(" · ")
                ),
                &choices.iter().map(|c| c.label.clone()).collect::<Vec<_>>(),
            )
        }
    }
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
    settle(home, &repo.project, &repo.slug, &src, |ask| {
        ask_board(home, &repo.project, &repo.slug, &repo.root, ask)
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
pub(crate) fn identity_for(home: &Home, dir: &Path) -> Option<CommitIdentity> {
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
    for (key, value) in git_settings(id) {
        git_do(wt, &["config", "--worktree", key, &value])?;
    }
    Ok(())
}

/// The git settings that commit as `id`: name, email, then its signing.
fn git_settings(id: &CommitIdentity) -> Vec<(&'static str, String)> {
    let mut all = vec![
        ("user.name", id.name.clone()),
        ("user.email", id.email.clone()),
    ];
    all.extend(
        id.signing
            .as_ref()
            .map(crate::signing::git_settings)
            .unwrap_or_default(),
    );
    all
}

/// The variable that has git in a worker's tab, and whatever runs there,
/// commit unsigned: over every settings file and the `GIT_CONFIG_*` pairs,
/// but not a command's own `-c` or `-S`. It is git's own way to hand `-c`
/// settings down, not one more pair: Rex keeps only two of those when it
/// restores an agent, and git fails when one of the count is missing.
pub const UNSIGNED: (&str, &str) = ("GIT_CONFIG_PARAMETERS", "'commit.gpgsign=false'");

/// Whether git signs commits made in `dir`, as its settings say outside a
/// worker's tab ([`UNSIGNED`] does not count).
///
/// # Errors
/// When git cannot read the setting.
pub(crate) fn git_signs(dir: &Path) -> Result<bool> {
    let args = [
        "config",
        "--default",
        "false",
        "--type=bool",
        "commit.gpgsign",
    ];
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args).env_remove(UNSIGNED.0);
    let out = kitchn_core::child::output(&mut cmd, crate::repo::RUN_LIMIT)
        .context("running git config")?;
    if !out.status.success() {
        bail!(
            "reading commit.gpgsign: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim() == "true")
}

/// Whether the commits of the project of `dir` are signed: as its identity
/// says, else as git's own settings do ([`git_signs`]).
///
/// # Errors
/// When git's setting cannot be read.
pub(crate) fn signs(home: &Home, dir: &Path) -> Result<bool> {
    match identity_for(home, dir).and_then(|id| id.signing) {
        Some(Signing::Key { .. }) => Ok(true),
        Some(Signing::Off) => Ok(false),
        None => git_signs(dir),
    }
}

/// What a tab needs to commit as the project's identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabGit {
    /// Environment variables (author and committer).
    pub env: Vec<(String, String)>,
    /// git settings to pass through `GIT_CONFIG_*` (signing).
    pub config: Vec<(String, String)>,
}

/// What a tab in `cwd` needs to commit as the project's identity: nothing
/// when git there already does.
#[must_use]
pub fn tab_env(home: &Home, cwd: &Path) -> TabGit {
    identity_for(home, cwd).map_or_else(TabGit::default, |id| env_for(cwd, &id))
}

/// What a rebase in kitchn's own checkout `dir` needs to commit as the
/// project's identity, as [`tab_env`] gives a tab: such a checkout has none
/// of a cook's own settings. The authors stay the commits'.
#[must_use]
pub(crate) fn rewrite_env(home: &Home, dir: &Path) -> Vec<(String, String)> {
    let TabGit { mut env, config } = tab_env(home, dir);
    env.retain(|(name, _)| !name.starts_with("GIT_AUTHOR_"));
    env.extend(crate::launch::git_config_env(&config));
    env
}

/// Whether git in `cwd` has `key` set to `value` (booleans compared as such).
fn has_setting(cwd: &Path, key: &str, value: &str) -> bool {
    let got = if key == "commit.gpgsign" {
        git_get(cwd, &["config", "--type=bool", "--get", key]).unwrap_or_else(|| "false".to_owned())
    } else {
        git_get(cwd, &["config", "--get", key]).unwrap_or_default()
    };
    got == value
}

fn env_for(cwd: &Path, id: &CommitIdentity) -> TabGit {
    if git_settings(id).iter().all(|(k, v)| has_setting(cwd, k, v)) {
        return TabGit::default();
    }
    let env = [
        ("GIT_AUTHOR_NAME", &id.name),
        ("GIT_AUTHOR_EMAIL", &id.email),
        ("GIT_COMMITTER_NAME", &id.name),
        ("GIT_COMMITTER_EMAIL", &id.email),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.clone()))
    .collect();
    let config = id
        .signing
        .as_ref()
        .map(crate::signing::git_settings)
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    TabGit { env, config }
}

/// A commit that does not match the project's identity: its author or
/// committer is someone else, or its signature is not the project's.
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
    /// Whether they are the identity.
    pub by_identity: bool,
    /// What is wrong with its signature, if anything.
    pub signature: Option<String>,
}

impl Foreign {
    /// One line for a refusal.
    #[must_use]
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        if !self.by_identity {
            parts.push(if self.author == self.committer {
                format!("by {}", self.author)
            } else {
                format!("author {}, committer {}", self.author, self.committer)
            });
        }
        parts.extend(self.signature.clone());
        format!("{} {} · {}", self.sha, self.subject, parts.join("; "))
    }
}

const SEP: char = '\u{1f}';
const END: char = '\u{1e}';
const LOG_FORMAT: &str =
    "--format=%h%x1f%an%x1f%ae%x1f%cn%x1f%ce%x1f%G?%x1f%GS%x1f%GF%x1f%GP%x1f%s%x1e";

/// The commits in [`LOG_FORMAT`] output that do not match `id`; when it does
/// not say how they are signed, `unsigned` tells which lack a signature
/// they need.
fn foreign_in(log: &str, id: &CommitIdentity, unsigned: impl Fn(&str) -> bool) -> Vec<Foreign> {
    let is = |name: &str, email: &str| name == id.name && email.eq_ignore_ascii_case(&id.email);
    log.split(END)
        .filter_map(|rec| {
            let f: Vec<&str> = rec.trim_start_matches('\n').split(SEP).collect();
            let [sha, an, ae, cn, ce, status, signer, fpr, primary, subject] = f.as_slice() else {
                return None;
            };
            let by_identity = is(an, ae) && is(cn, ce);
            let signature = match &id.signing {
                Some(s) => crate::signing::problem(s, status, signer, &[fpr, primary], &id.email),
                None => unsigned(sha).then(|| "not signed, and commit.gpgsign is on".to_owned()),
            };
            (!by_identity || signature.is_some()).then(|| Foreign {
                sha: (*sha).to_owned(),
                subject: (*subject).to_owned(),
                author: format!("{an} <{ae}>"),
                committer: format!("{cn} <{ce}>"),
                by_identity,
                signature,
            })
        })
        .collect()
}

/// The commits on `tip` and not on `base`, in the repository at `dir`, that
/// do not match `id`: by it as both author and committer, and signed as it
/// says; when it does not say, signed at all where git signs ([`git_signs`]).
/// SSH signatures are checked against an allowed-signers file naming only
/// its key and email.
///
/// # Errors
/// When git cannot read the range, or the SSH key's public half cannot be
/// read to check against.
pub fn foreign_commits(
    dir: &Path,
    tip: &str,
    base: &str,
    id: &CommitIdentity,
) -> Result<Vec<Foreign>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir);
    // Held until git has read it.
    let mut allowed = None;
    if let Some(Signing::Key {
        format: kitchn_core::SignFormat::Ssh,
        key,
    }) = &id.signing
    {
        let line = crate::signing::allowed_signer(crate::signing::read_pub, key, &id.email)
            .with_context(|| format!("reading the public half of {key} to check signatures"))?;
        let file = tempfile::NamedTempFile::new().context("making an allowed-signers file")?;
        std::fs::write(file.path(), line).context("writing the allowed-signers file")?;
        cmd.arg("-c").arg(format!(
            "gpg.ssh.allowedSignersFile={}",
            file.path().display()
        ));
        allowed = Some(file);
    }
    let out = cmd
        .args(["log", LOG_FORMAT, tip, "--not", base, "--"])
        .output()
        .context("running git log")?;
    drop(allowed);
    if !out.status.success() {
        bail!(
            "git log {tip} --not {base}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let must_sign = id.signing.is_none() && git_signs(dir)?;
    // One that cannot be read is not known to be signed.
    let unsigned = |sha: &str| must_sign && !crate::rebase::signed(dir, sha).unwrap_or(false);
    Ok(foreign_in(
        &String::from_utf8_lossy(&out.stdout),
        id,
        unsigned,
    ))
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
        Check::Foreign(found) if found.iter().all(|f| f.by_identity) => bail!(
            "{}\nkitchn fold {} signs those not pushed yet",
            refusal(&found),
            meta.id
        ),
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
        settle(home, project, &meta.repo, &src, |ask| {
            ask_board(home, project, &meta.repo, &meta.root, ask)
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
        "  signing    {}",
        match c.commit.as_ref().and_then(|c| c.signing.as_ref()) {
            None => "as git's own settings say (kitchn identity infer)".to_owned(),
            Some(Signing::Off) => "off".to_owned(),
            Some(Signing::Key { format, key }) => format!("{} {key}", format.as_git()),
        }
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
        Some(Settled::Refused(why)) => bail!("{}: no commit identity saved: {why}", repo.project),
        Some(
            s @ (Settled::Kept(_) | Settled::Saved(_) | Settled::Asked(_) | Settled::Unknown(_)),
        ) => println!("{}: {}", repo.project, s.line()),
        None => println!(
            "{}: not on GitHub, or gh is missing; kitchn identity set --name <name> --email <email>",
            repo.project
        ),
    }
    Ok(())
}

/// Who `login`'s commits are by, for `kitchn identity set --account`: with
/// `chosen`, whatever git signs with ([`commit_for`]), else by an address
/// the signing key has ([`author_for`]).
fn account_author(
    src: Option<&impl Sources>,
    login: &str,
    chosen: bool,
) -> Result<(CommitIdentity, Option<String>)> {
    let author = match src {
        Some(src) if chosen => {
            commit_for(src, login).map_or(Author::Unanswered, |c| Author::Found(c, None))
        }
        Some(src) => author_for(src, login),
        None => Author::Unanswered,
    };
    match author {
        Author::Found(commit, why) => Ok((commit, why)),
        Author::KeyMismatch(why) => bail!("nothing set: {why}"),
        Author::Unanswered => {
            bail!("GitHub did not say who {login}'s commits are by: give both --name and --email")
        }
    }
}

/// `kitchn identity set`.
pub fn run_set(
    dir: &Path,
    account: Option<&str>,
    name: Option<&str>,
    email: Option<&str>,
    sign: Option<&str>,
) -> Result<()> {
    let home = Home::from_env()?;
    let repo = crate::repo::Repo::resolve(dir)?;
    if account.is_none() && name.is_none() && email.is_none() && sign.is_none() {
        bail!("nothing to set: give --account, --name and --email, or --sign");
    }
    let sign: Option<Signing> = sign.map(str::parse).transpose()?;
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
    let src = System::new(&repo.root);
    let mut email_note = None;
    // Another account never keeps the previous account's name and email.
    let base = match account {
        Some(login) if name.is_none() || email.is_none() => {
            // An address or a key given here is the owner's choice.
            let chosen = email.is_some() || sign.is_some();
            let (commit, why) = account_author(src.as_ref(), login, chosen)?;
            email_note = why;
            Some(commit)
        }
        Some(_) | None => stored.commit.clone(),
    };
    let commit = match (name, email, &base) {
        (Some(n), Some(e), _) => CommitIdentity::new(n, e)?,
        (n, e, Some(b)) => CommitIdentity::new(n.unwrap_or(&b.name), e.unwrap_or(&b.email))?,
        (_, _, None) => {
            bail!("no commit identity to start from: give both --name and --email")
        }
    };
    let login = account.map(str::to_owned).or(stored.gh_user);
    let same_email = stored
        .commit
        .as_ref()
        .is_some_and(|c| c.email == commit.email);
    let mut note = None;
    let signing = match sign {
        Some(s) => Some(s),
        None if same_email && account.is_none() => stored.commit.and_then(|c| c.signing),
        None => match (&src, &login) {
            (Some(src), Some(login)) => match crate::signing::infer(src, login, &commit.email) {
                crate::signing::Plan::Decided(s, why) => {
                    note = Some(signing_said(&s, &why));
                    Some(s)
                }
                crate::signing::Plan::Choose(why, choices) => {
                    let values: Vec<String> = choices
                        .iter()
                        .map(|c| format!("  {}: --sign '{}'", c.label, c.signing))
                        .collect();
                    note = Some(format!(
                        "signing left to git: {why}; choose with kitchn identity set --sign <value>:\n{}",
                        values.join("\n")
                    ));
                    None
                }
            },
            (None, _) | (_, None) => None,
        },
    };
    let commit = commit.signed(signing);
    update_project(&home, &repo.project, |p| {
        if let Some(login) = account {
            p.gh_user = Some(login.to_owned());
        }
        p.commit = Some(commit.clone());
    })?;
    let login = login.unwrap_or_else(|| "(gh's active account)".to_owned());
    println!(
        "{}: {}; new tabs use it, open ones keep theirs",
        repo.project,
        said(&login, &commit)
    );
    if let Some(note) = email_note {
        println!("  its address: {note}");
    }
    if let Some(note) = note {
        println!("  {note}");
    }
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

/// gh, git and gpg as tests say they are.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use crate::account::GhAccount;

    /// Accounts, `gh api` answers by (login, path), git settings, `gpg
    /// --list-keys` output by query and public key files by path.
    #[derive(Default)]
    pub struct Fake {
        pub accounts: Vec<GhAccount>,
        pub api: BTreeMap<(String, String), String>,
        pub git: BTreeMap<String, String>,
        pub gpg: BTreeMap<String, String>,
        pub pubkeys: BTreeMap<PathBuf, String>,
        pub allowed: Option<String>,
    }

    impl Fake {
        pub fn account(mut self, login: &str, push: bool) -> Self {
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

        pub fn answers(mut self, login: &str, path: &str, json: &str) -> Self {
            self.api.insert((login.into(), path.into()), json.into());
            self
        }

        pub fn git(mut self, key: &str, value: &str) -> Self {
            self.git.insert(key.into(), value.into());
            self
        }

        pub fn gpg(mut self, query: &str, colons: &str) -> Self {
            self.gpg.insert(query.into(), colons.into());
            self
        }

        pub fn pubkey(mut self, path: &str, key: &str) -> Self {
            self.pubkeys.insert(path.into(), key.into());
            self
        }
    }

    impl super::Sources for Fake {
        fn accounts(&self) -> Vec<GhAccount> {
            self.accounts.clone()
        }
        fn api(&self, login: &str, path: &str) -> Option<String> {
            self.api.get(&(login.into(), path.into())).cloned()
        }
        fn git_config(&self, key: &str) -> Option<String> {
            self.git.get(key).cloned()
        }
        fn gpg_list(&self, query: &str) -> Option<String> {
            self.gpg.get(query).cloned()
        }
        fn read_public_key(&self, path: &Path) -> Option<String> {
            self.pubkeys.get(path).cloned()
        }
        fn allowed_signers(&self) -> Option<String> {
            self.allowed.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::*;

    fn house() -> (tempfile::TempDir, Home) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        (tmp, home)
    }

    fn no_ask(_: Ask<'_>) -> Result<()> {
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
        let src = src.git("user.name", "Git Name");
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
                "GitHub acme-work · commits by Acme Dev <42+acme-work@users.noreply.github.com> · unsigned (git does not sign commits here)"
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

    /// `acme-work`, who can push, whose git signs with a gpg key that has
    /// the addresses `on_key`; GitHub lists `verified`, the first its
    /// primary (`None`: gh may not read them).
    fn signing_with(on_key: &[&str], verified: Option<&[&str]>) -> Fake {
        let uids: Vec<String> = on_key
            .iter()
            .map(|e| format!("uid:u::::1700000000::H::Acme Dev <{e}>::::\n"))
            .collect();
        let uids = uids.concat();
        let src = Fake::default()
            .account("acme-work", true)
            .answers(
                "acme-work",
                "user",
                r#"{"id":42,"login":"acme-work","name":"Acme Dev"}"#,
            )
            .git("commit.gpgsign", "true")
            .git("user.signingkey", "AAAABBBBCCCCDDDD")
            .gpg(
                "AAAABBBBCCCCDDDD",
                &format!("pub:u:255:22:AAAABBBBCCCCDDDD:1700000000:::u:::scESC:\nfpr:::::::::0123456789ABCDEF0123AAAABBBBCCCCDDDD:\n{uids}"),
            );
        let Some(verified) = verified else {
            return src;
        };
        let json: Vec<String> = verified
            .iter()
            .enumerate()
            .map(|(n, e)| format!(r#"{{"email":"{e}","primary":{},"verified":true}}"#, n == 0))
            .collect();
        src.answers("acme-work", "user/emails", &format!("[{}]", json.join(",")))
    }

    fn author(src: &Fake) -> (String, String) {
        match author_for(src, "acme-work") {
            Author::Found(id, why) => (id.email, why.unwrap_or_default()),
            Author::KeyMismatch(why) => ("refused".into(), why),
            Author::Unanswered => ("unanswered".into(), String::new()),
        }
    }

    #[test]
    fn the_address_is_one_the_signing_key_has() {
        // The usual one, when the key has it: nothing to say.
        let src = signing_with(&["dev@acme.test"], Some(&["dev@acme.test", "me@home.test"]));
        assert_eq!(author(&src), ("dev@acme.test".into(), String::new()));
        // Else another verified one.
        let src = signing_with(&["me@home.test"], Some(&["dev@acme.test", "Me@home.test"]));
        assert_eq!(
            author(&src),
            (
                "Me@home.test".into(),
                "not dev@acme.test, which the GPG key AAAABBBBCCCCDDDD lacks".into()
            )
        );
        // The private address, in the form GitHub first gave.
        let src = signing_with(
            &["acme-work@users.noreply.github.com"],
            Some(&["dev@acme.test"]),
        );
        assert_eq!(author(&src).0, "acme-work@users.noreply.github.com");
    }

    #[test]
    fn addresses_gh_may_not_read_leave_gits_own_which_the_key_has() {
        // The reported case: kitchn took the noreply address.
        let src = signing_with(&["dev@acme.test"], None).git("user.email", "dev@acme.test");
        let (email, why) = author(&src);
        assert_eq!(email, "dev@acme.test");
        assert!(
            why.contains("not 42+acme-work@users.noreply.github.com")
                && why.contains("could not read acme-work's addresses"),
            "{why}"
        );
        // git's own address is not on the key either.
        let src = signing_with(&["dev@acme.test"], None).git("user.email", "x@acme.test");
        let (refused, why) = author(&src);
        assert_eq!(refused, "refused");
        assert!(why.contains("gh auth refresh -s user:email"), "{why}");
    }

    #[test]
    fn a_signing_key_that_cannot_be_listed_saves_no_commit_identity() {
        let (_tmp, home) = house();
        let mut src = signing_with(&["dev@acme.test"], Some(&["dev@acme.test"]));
        src.gpg.clear();
        let s = settle(&home, "shop", "acme/shop", &src, no_ask)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            matches!(&s, Settled::Refused(why)
                if why.contains("gpg lists no usable key for AAAABBBBCCCCDDDD")
                    && why.contains("kitchn identity set --account acme-work")),
            "{s:?}"
        );
        let c = Config::read(&home).unwrap_or_else(|e| unreachable!("{e}"));
        let p = c.projects.get("shop").cloned().unwrap_or_default();
        assert_eq!(p.gh_user.as_deref(), Some("acme-work"));
        assert_eq!(p.commit, None);
    }

    #[test]
    fn a_key_with_none_of_the_accounts_addresses_saves_no_commit_identity() {
        let (_tmp, home) = house();
        let src = signing_with(&["me@home.test"], Some(&["dev@acme.test"]));
        let s = settle(&home, "shop", "acme/shop", &src, no_ask)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let Settled::Refused(why) = &s else {
            unreachable!("{s:?}")
        };
        assert!(
            why.contains("the GPG key AAAABBBBCCCCDDDD git signs with is for me@home.test")
                && why.contains("dev@acme.test")
                && why.contains("kitchn identity set --account acme-work"),
            "{why}"
        );
        let stored = |home: &Home| {
            let c = Config::read(home).unwrap_or_else(|e| unreachable!("{e}"));
            c.projects.get("shop").cloned().unwrap_or_default()
        };
        assert_eq!(stored(&home).gh_user.as_deref(), Some("acme-work"));
        assert_eq!(stored(&home).commit, None);
        // Once the key has the address, the same command settles it.
        let src = signing_with(&["me@home.test", "dev@acme.test"], Some(&["dev@acme.test"]));
        let s = settle(&home, "shop", "acme/shop", &src, no_ask)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(s, Settled::Saved(_)), "{s:?}");
        let commit = stored(&home).commit;
        assert_eq!(
            commit.as_ref().map(|c| c.email.as_str()),
            Some("dev@acme.test")
        );
        assert!(commit.is_some_and(|c| matches!(c.signing, Some(Signing::Key { .. }))));
    }

    #[test]
    fn an_address_or_key_the_owner_gives_is_not_second_guessed() {
        let src = signing_with(&["me@home.test"], Some(&["dev@acme.test"]));
        let set = |src: Option<&Fake>, chosen| {
            account_author(src, "acme-work", chosen)
                .map(|(c, _)| c.email)
                .map_err(|e| e.to_string())
        };
        assert_eq!(set(Some(&src), true), Ok("dev@acme.test".into()));
        assert!(set(Some(&src), false).is_err_and(|e| e.starts_with("nothing set: the GPG key")));
        for src in [None, Some(&Fake::default())] {
            assert!(set(src, false).is_err_and(|e| e.contains("give both --name and --email")));
        }
    }

    #[test]
    fn settle_asks_when_two_accounts_can_push_and_saves_nothing() {
        let (_tmp, home) = house();
        let src = Fake::default()
            .account("acme-a", true)
            .account("acme-b", true);
        let mut asked = Vec::new();
        let s = settle(&home, "shop", "acme/shop", &src, |a| {
            if let Ask::Account(ls) = a {
                asked = ls.to_vec();
            }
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
            ask_board(
                &home,
                "shop",
                "acme/shop",
                Path::new("/w/shop"),
                Ask::Account(&logins),
            )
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
        let log = "a1\u{1f}Acme Dev\u{1f}DEV@acme.test\u{1f}Acme Dev\u{1f}dev@acme.test\u{1f}N\u{1f}\u{1f}\u{1f}\u{1f}feat: ok\u{1e}\n\
                   b2\u{1f}Other\u{1f}other@acme.test\u{1f}Other\u{1f}other@acme.test\u{1f}N\u{1f}\u{1f}\u{1f}\u{1f}fix: theirs\u{1e}\n\
                   c3\u{1f}Acme Dev\u{1f}dev@acme.test\u{1f}Other\u{1f}other@acme.test\u{1f}N\u{1f}\u{1f}\u{1f}\u{1f}docs: rebased\u{1e}\n";
        let found = foreign_in(log, &id(), |_| false);
        assert_eq!(
            found.iter().map(Foreign::line).collect::<Vec<_>>(),
            [
                "b2 fix: theirs · by Other <other@acme.test>",
                "c3 docs: rebased · author Acme Dev <dev@acme.test>, committer Other <other@acme.test>",
            ]
        );
        assert!(foreign_in("", &id(), |_| true).is_empty());
        // Git signs here, and the first has no signature.
        let found = foreign_in(log, &id(), |sha| sha == "a1");
        assert_eq!(
            found.first().map(Foreign::line).as_deref(),
            Some("a1 feat: ok · not signed, and commit.gpgsign is on")
        );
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
            .envs(env_for(Path::new("/nonexistent"), who).env)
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
        // The machine's own git may sign.
        sh(root, &["config", "commit.gpgsign", "false"]);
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
        // Where git signs, an unsigned commit is not to be pushed; a
        // setting that does not read is an error.
        sh(root, &["config", "commit.gpgsign", "true"]);
        let found = foreign_commits(root, "refs/heads/cook", "main", &id())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            matches!(found.as_slice(), [f] if f.line().ends_with("not signed, and commit.gpgsign is on")),
            "{found:?}"
        );
        sh(root, &["config", "commit.gpgsign", "perhaps"]);
        assert!(foreign_commits(root, "refs/heads/cook", "main", &id()).is_err());
        sh(root, &["config", "commit.gpgsign", "false"]);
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
        sh(&root, &["config", "commit.gpgsign", "false"]);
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

    /// A throwaway SSH key for one test, in its temporary folder.
    fn keygen(dir: &Path, name: &str) -> String {
        let path = dir.join(name);
        let ok = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "ssh-keygen");
        format!("{}.pub", path.display())
    }

    /// A commit as `who`, signed as its signing says, through the
    /// environment a tab would get.
    fn commit_signed(dir: &Path, who: &CommitIdentity, msg: &str) {
        let git = env_for(Path::new("/nonexistent"), who);
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(dir)
            .args(["commit", "-q", "--allow-empty", "-m", msg])
            .envs(git.env)
            .env("GIT_CONFIG_COUNT", git.config.len().to_string());
        for (n, (k, v)) in git.config.iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{n}"), k)
                .env(format!("GIT_CONFIG_VALUE_{n}"), v);
        }
        let out = cmd.output().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn ssh_signatures_are_checked_against_the_projects_key_and_email() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = tmp.path().join("shop");
        std::fs::create_dir_all(&root).unwrap_or_else(|e| unreachable!("{e}"));
        sh(&root, &["init", "-q", "-b", "main"]);
        commit_as(&root, &id(), "chore: start");
        sh(&root, &["checkout", "-q", "-b", "cook"]);
        let ssh = |key: String| {
            Some(Signing::Key {
                format: kitchn_core::SignFormat::Ssh,
                key,
            })
        };
        let ours = id().signed(ssh(keygen(tmp.path(), "acme")));
        let theirs = id().signed(ssh(keygen(tmp.path(), "other")));
        commit_signed(&root, &ours, "feat: signed");
        let check = || {
            foreign_commits(&root, "refs/heads/cook", "main", &ours)
                .unwrap_or_else(|e| unreachable!("{e}"))
                .iter()
                .map(|f| {
                    f.line()
                        .split_once(' ')
                        .map(|(_, l)| l.to_owned())
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(check(), Vec::<String>::new());
        commit_signed(&root, &theirs, "fix: other key");
        commit_as(&root, &id(), "docs: unsigned");
        assert_eq!(
            check(),
            [
                "docs: unsigned · not signed",
                "fix: other key · signed with a key that doesn't match the email",
            ]
        );
        // The project's key, but another email: git finds the project's
        // email as the key's signer, so the author is what is wrong.
        let elsewhere = CommitIdentity::new("Acme Dev", "home@acme.test")
            .unwrap_or_else(|e| unreachable!("{e}"))
            .signed(ours.signing.clone());
        commit_signed(&root, &elsewhere, "chore: wrong email");
        assert_eq!(
            check().first().map(String::as_str),
            Some("chore: wrong email · by Acme Dev <home@acme.test>")
        );
    }

    #[test]
    fn settle_asks_how_to_sign_when_the_gpg_key_lacks_the_email() {
        let (_tmp, home) = house();
        // The owner set the name and email, but not how to sign.
        update_project(&home, "shop", |p| {
            p.gh_user = Some("acme-work".into());
            p.commit = Some(id());
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        let src = Fake::default()
            .account("acme-work", true)
            .git("commit.gpgsign", "true")
            .git("user.signingkey", "ABCD");
        let mut asked = None;
        let s = settle(&home, "shop", "acme/shop", &src, |a| {
            if let Ask::Signing { why, choices, .. } = a {
                asked = Some((why.to_owned(), choices.len()));
            }
            Ok(())
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        let (why, n) = asked.unwrap_or_else(|| unreachable!("not asked"));
        assert!(
            why.contains("(ABCD) has no user ID with dev@acme.test"),
            "{why}"
        );
        assert_eq!(
            n, 1,
            "only not signing: no SSH key on the account, no GPG key with the email"
        );
        assert!(
            s.line()
                .ends_with("how to sign is on the board's Questions tab"),
            "{s:?}"
        );
        // Name and email are kept; signing stays git's until the owner picks.
        let c = Config::read(&home).unwrap_or_else(|e| unreachable!("{e}"));
        let commit = c
            .for_project("shop")
            .commit
            .unwrap_or_else(|| unreachable!());
        assert_eq!(commit, id());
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
        assert!(
            env.env
                .contains(&("GIT_COMMITTER_EMAIL".into(), "dev@acme.test".into()))
        );
        assert_eq!((env.env.len(), env.config.len()), (4, 0));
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
        assert_eq!(env_for(&wt, &id()), TabGit::default());
    }

    #[test]
    fn a_bare_repository_is_not_switched() {
        let (_h, home) = house();
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        sh(tmp.path(), &["init", "-q", "--bare"]);
        assert!(worktree_config_plan(&home, tmp.path()).is_err());
    }
}
