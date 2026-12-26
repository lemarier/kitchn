//! Where a repository is hosted: GitHub (through `gh`), any GitLab host
//! `glab` is logged in to (gitlab.com or a self-hosted GitLab), Azure DevOps
//! (through `az`), or nowhere (plain git: cooks work from written tasks and
//! push only a branch).
//!
//! A task's `repo` names its code host without a network call: `owner/name` on
//! GitHub, `host/group/name` on GitLab, `dev.azure.com/org/project/name` on
//! Azure DevOps, `local/<folder>` for plain git.

use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::account::Gh;
use crate::azure::AzureRepo;
use crate::remote_host::{Detected, GitOnly, Glab, Lookup, over_ssh};

/// The host a [`CodeHost::GitHub`] repository is on: kitchn names it to `gh`
/// so `GH_HOST` cannot send a call to another host.
pub const GITHUB_HOST: &str = "github.com";

/// Where a repository is hosted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeHost {
    /// github.com, through `gh` as the project's account.
    GitHub {
        /// `owner/name`.
        slug: String,
        /// The `gh` to run, and as whom.
        gh: Gh,
    },
    /// A GitLab host `glab` is logged in to.
    GitLab {
        /// `gitlab.com`, `git.example.org`.
        host: String,
        /// `group/name` (groups may nest).
        path: String,
    },
    /// Azure DevOps, through `az` and its `azure-devops` extension.
    Azure(crate::azure::AzureRepo),
    /// No code host: git only.
    Local {
        /// The checkout's folder name.
        name: String,
    },
}

/// An issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// Its number (GitLab: its iid).
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Its text.
    pub body: String,
    /// Whether it is open.
    pub open: bool,
    /// Its page.
    pub url: String,
}

/// Which review threads to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Threads {
    /// The open ones: what a fix round addresses.
    Unresolved,
    /// Every one, resolved ones marked: what a second read checks.
    All,
}

/// A review kitchn posted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostedReview {
    /// Its id on the code host.
    pub id: u64,
    /// Its page, when the code host gave one.
    pub url: String,
}

/// A pull or merge request as kitchn keeps it (the board's panel, the CI
/// watch), whatever the code host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    /// Its number.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Its page.
    pub url: String,
    /// OPEN, MERGED, CLOSED; "draft" when an open draft.
    pub state: String,
    /// `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED`, or empty.
    pub review: String,
    /// MERGEABLE, CONFLICTING, UNKNOWN.
    pub mergeable: String,
    /// Lines added, removed (0 when the host does not say), files changed.
    pub size: (u64, u64, u64),
    /// Checks that passed.
    pub passed: usize,
    /// Checks still running.
    pub running: usize,
    /// Failed checks: (name, link).
    pub failed: Vec<(String, String)>,
    /// Each reviewer's latest review: (login, state).
    pub reviews: Vec<(String, String)>,
    /// The commit it is at.
    #[serde(default)]
    pub head: String,
    /// When the copy was taken (ISO UTC).
    #[serde(default)]
    pub checked_at: String,
}

/// A change request as one read gave it, with what did not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRead {
    /// What was read; a part in `unread` is empty here.
    pub change: Change,
    /// Each part the code host did not give, and why: an empty list of
    /// checks may be a failed read, not a change without checks.
    pub unread: Vec<String>,
}

impl Change {
    /// Whether it is still open (a draft counts).
    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self.state.as_str(), "OPEN" | "draft")
    }
}

/// `url` fit to show or log: its scheme, host and path, nothing else.
/// User information (a name, password or token before `@`), port, query
/// and fragment are taken out: `https://me:pw@host:8443/a?t=x#f` is
/// `https://host/a`, `me@host:a` is `host:a`. Everything up to the last
/// `@` goes, so a password holding `/` or `:` does not survive either.
#[must_use]
pub fn redact_url(url: &str) -> String {
    let url = without_query(url);
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
            let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
            format!("{scheme}://{}{path}", host_of(authority))
        }
        None => url.rsplit_once('@').map_or(url, |(_, r)| r).to_owned(),
    }
}

/// `url` trimmed, up to its query or fragment.
fn without_query(url: &str) -> &str {
    url.trim().split(['?', '#']).next().unwrap_or_default()
}

/// The host in `authority` (`host`, `host:port`, `[v6]:port`).
fn host_of(authority: &str) -> &str {
    if authority.starts_with('[') {
        return authority
            .find(']')
            .and_then(|end| authority.get(..=end))
            .unwrap_or(authority);
    }
    authority.split(':').next().unwrap_or_default()
}

/// The host and path in a git remote URL: `git@h:p.git`,
/// `ssh://git@h:29419/p.git`, `https://h/p`.
#[must_use]
pub fn parse_remote(url: &str) -> Option<(String, String)> {
    let url = without_query(url);
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
        let (host, path) = rest.split_once('/')?;
        (host_of(host).to_owned(), path.to_owned())
    } else {
        let rest = url.rsplit_once('@').map_or(url, |(_, r)| r);
        let (host, path) = rest.split_once(':')?;
        (host.to_owned(), path.to_owned())
    };
    let path = path
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_owned();
    (!host.is_empty() && path.contains('/')).then_some((host, path))
}

/// The code host a checkout named `name` with `remote` as its origin is on,
/// and where it was found. A host that is no known code host and reached
/// over SSH is looked up in ssh's config first: `git@acmegh:acme/shop.git`
/// with `Host acmegh` / `HostName github.com` is GitHub `acme/shop`.
pub fn classify(
    remote: Option<&str>,
    name: String,
    gh: Gh,
    look: &impl Lookup,
) -> (CodeHost, Option<Detected>) {
    let Some((named, path)) = remote.and_then(parse_remote) else {
        return (CodeHost::Local { name }, None);
    };
    let known = |host: &str| host == GITHUB_HOST || AzureRepo::from_remote(host, &path).is_some();
    let host = if !known(&named) && remote.is_some_and(over_ssh) {
        look.ssh_hostname(&named)
            .unwrap_or_else(|| named.clone())
            .to_ascii_lowercase()
    } else {
        named.clone()
    };
    let detected = |git_only| Detected {
        named: named.clone(),
        host: host.clone(),
        git_only,
    };
    if let Some(az) = AzureRepo::from_remote(&host, &path) {
        return (CodeHost::Azure(az), Some(detected(None)));
    }
    if host == GITHUB_HOST {
        let found = detected(None);
        return (CodeHost::GitHub { slug: path, gh }, Some(found));
    }
    // An alias ssh does not know names no host glab could be set up for.
    let glab = if host.contains('.') {
        look.glab(&host)
    } else {
        Glab::LoggedOut
    };
    match glab {
        Glab::Knows => {
            let found = detected(None);
            (CodeHost::GitLab { host, path }, Some(found))
        }
        Glab::LoggedOut => (
            CodeHost::Local { name },
            Some(detected(Some(GitOnly::GlabLoggedOut))),
        ),
        Glab::Missing => (
            CodeHost::Local { name },
            Some(detected(Some(GitOnly::NoGlab))),
        ),
    }
}

pub(crate) fn output(program: &Path, args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let mut cmd = Command::new(program);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    answered(&mut cmd, program, args)
}

/// `gh args`, as its account.
fn gh_output(gh: &Gh, args: &[&str]) -> Result<String> {
    let mut cmd = gh.command()?;
    let program = cmd.get_program().to_owned();
    answered(&mut cmd, Path::new(&program), args)
}

/// What `cmd`, `program`'s, prints when run with `args`.
fn answered(cmd: &mut Command, program: &Path, args: &[&str]) -> Result<String> {
    let out = cmd
        .args(args)
        .output()
        .with_context(|| format!("running {}", program.display()))?;
    printed(&out, program, args)
}

/// What `program`, run with `args`, printed as `out`; its complaint when it
/// failed.
fn printed(out: &std::process::Output, program: &Path, args: &[&str]) -> Result<String> {
    if !out.status.success() {
        bail!(
            "{} {}: {}",
            program.display(),
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `projects/<path>` with the path URL-encoded, as GitLab's API wants it.
fn project(path: &str) -> String {
    format!("projects/{}", path.replace('/', "%2F"))
}

impl CodeHost {
    /// The code host of the checkout at `root`, from its `origin`: github.com is
    /// GitHub, a host `glab` is set up for is GitLab, anything else is git
    /// only. An SSH alias is resolved first. `gh` is the program GitHub calls run.
    pub fn detect(root: &Path, gh: impl Into<Gh>) -> Self {
        Self::detection(root, gh).0
    }

    /// [`CodeHost::detect`], with where the host came from (none without a
    /// remote kitchn can read).
    pub fn detection(root: &Path, gh: impl Into<Gh>) -> (Self, Option<Detected>) {
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let remote = output(
            Path::new("git"),
            &["remote", "get-url", "origin"],
            Some(root),
        )
        .ok();
        classify(
            remote.as_deref(),
            name,
            gh.into(),
            &crate::remote_host::System::default(),
        )
    }

    /// The code host a task's `repo` names (see the module docs).
    #[must_use]
    pub fn from_repo(repo: &str, gh: impl Into<Gh>) -> Self {
        if let Some(name) = repo
            .strip_prefix("local/")
            .or_else(|| repo.strip_prefix(crate::workspace::PREFIX))
        {
            return Self::Local {
                name: name.to_owned(),
            };
        }
        if let Some(az) = crate::azure::AzureRepo::from_slug(repo) {
            return Self::Azure(az);
        }
        match repo.split_once('/') {
            Some((host, path)) if host.contains('.') => Self::GitLab {
                host: host.to_owned(),
                path: path.to_owned(),
            },
            _ => Self::GitHub {
                slug: repo.to_owned(),
                gh: gh.into(),
            },
        }
    }

    /// What a task's `repo` keeps (see the module docs).
    #[must_use]
    pub fn repo(&self) -> String {
        match self {
            Self::GitHub { slug, .. } => slug.clone(),
            Self::GitLab { host, path } => format!("{host}/{path}"),
            Self::Azure(az) => az.slug(),
            Self::Local { name } => format!("local/{name}"),
        }
    }

    /// Its kind as the briefs name it: github, gitlab, azure or local.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::GitHub { .. } => "github",
            Self::GitLab { .. } => "gitlab",
            Self::Azure(_) => "azure",
            Self::Local { .. } => "local",
        }
    }

    /// Its name for people: `GitHub crabnebula-dev/eu-fstp`.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::GitHub { slug, .. } => format!("GitHub {slug} · gh"),
            Self::GitLab { host, path } => format!("GitLab {host}/{path} · glab"),
            Self::Azure(az) => format!("Azure DevOps {}/{}/{} · az", az.org, az.project, az.repo),
            Self::Local { name } => format!("{name} · git only (no issues, pull requests or CI)"),
        }
    }

    fn gh(&self, args: &[&str]) -> Result<String> {
        match self {
            Self::GitHub { gh, .. } => crate::github_budget::guarded(gh, || gh_output(gh, args)),
            Self::GitLab { .. } | Self::Azure(_) | Self::Local { .. } => {
                bail!("not a GitHub repository")
            }
        }
    }

    /// Runs `gh` with `args` (GitHub only) for at most `limit` and gives all
    /// it said, whatever its exit code: a GraphQL answer can be partly an
    /// error. The caller keeps the account's budget
    /// ([`crate::github_budget`]).
    ///
    /// # Errors
    /// When this is not GitHub, or `gh` does not run or end in time.
    pub fn gh_output(
        &self,
        args: &[&str],
        limit: std::time::Duration,
    ) -> Result<std::process::Output> {
        let Self::GitHub { gh, .. } = self else {
            bail!("not a GitHub repository");
        };
        kitchn_core::child::output(gh.command()?.args(args), limit).context("running gh")
    }

    /// [`Self::gh`] for a call that writes: GitHub is asked first who it
    /// would be by.
    fn gh_write(&self, args: &[&str]) -> Result<String> {
        self.check_write()?;
        self.gh(args)
    }

    /// Checks, before a write on GitHub, that the account's login is its own;
    /// other hosts have no named accounts to check.
    ///
    /// # Errors
    /// When the account is not named, not signed in, or GitHub does not say.
    pub fn check_write(&self) -> Result<()> {
        match self {
            Self::GitHub { gh, .. } => gh.check_write(),
            Self::GitLab { .. } | Self::Azure(_) | Self::Local { .. } => Ok(()),
        }
    }

    fn gitlab(&self, endpoint: &str) -> Result<serde_json::Value> {
        let Self::GitLab { host, path } = self else {
            bail!("not a GitLab repository");
        };
        let url = format!("{}/{endpoint}", project(path));
        let text = output(Path::new("glab"), &["api", "--hostname", host, &url], None)?;
        serde_json::from_str(&text)
            .with_context(|| format!("reading GitLab's answer to {endpoint}"))
    }

    /// An issue.
    ///
    /// # Errors
    /// When there is no code host or it does not answer.
    pub fn issue(&self, number: u64) -> Result<Issue> {
        match self {
            Self::GitHub { slug, .. } => {
                let json = self.gh(&[
                    "issue",
                    "view",
                    &number.to_string(),
                    "-R",
                    slug,
                    "--json",
                    "number,title,body,state,url",
                ])?;
                let v: serde_json::Value =
                    serde_json::from_str(&json).context("reading the issue")?;
                Ok(Issue {
                    number,
                    title: text(&v, "title"),
                    body: text(&v, "body"),
                    open: text(&v, "state") == "OPEN",
                    url: text(&v, "url"),
                })
            }
            Self::GitLab { .. } => {
                let v = self.gitlab(&format!("issues/{number}"))?;
                Ok(Issue {
                    number,
                    title: text(&v, "title"),
                    body: text(&v, "description"),
                    open: text(&v, "state") == "opened",
                    url: text(&v, "web_url"),
                })
            }
            Self::Azure(az) => az.issue(number),
            Self::Local { .. } => {
                bail!("this repository has no issues: cook a written task instead")
            }
        }
    }

    /// Open issues `number` waits on, as the code host links them.
    #[must_use]
    pub fn blocked_by(&self, number: u64) -> Vec<u64> {
        match self {
            Self::GitHub { slug, .. } => self
                .gh(&[
                    "api",
                    &format!("repos/{slug}/issues/{number}/dependencies/blocked_by"),
                    "--jq",
                    ".[] | select(.state == \"open\") | .number",
                ])
                .map_or_default(|t| t.lines().filter_map(|l| l.trim().parse().ok()).collect()),
            Self::GitLab { .. } => self
                .gitlab(&format!("issues/{number}/links"))
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter(|l| text(l, "link_type") == "is_blocked_by" && text(l, "state") == "opened")
                .filter_map(|l| l.get("iid")?.as_u64())
                .collect(),
            Self::Azure(az) => az.blocked_by(number),
            Self::Local { .. } => Vec::new(),
        }
    }

    /// Whether issue `number` is open; None when unknown.
    #[must_use]
    pub fn issue_open(&self, number: u64) -> Option<bool> {
        self.issue(number).ok().map(|i| i.open)
    }

    /// The branch of an open change request that closes issue `number`.
    #[must_use]
    pub fn closing_branch(&self, number: u64) -> Option<String> {
        match self {
            Self::GitHub { slug, .. } => {
                let pr = self
                    .gh(&[
                        "issue",
                        "view",
                        &number.to_string(),
                        "-R",
                        slug,
                        "--json",
                        "closedByPullRequestsReferences",
                        "--jq",
                        "[.closedByPullRequestsReferences[] | .number][0] // empty",
                    ])
                    .ok()?;
                let pr = pr.trim();
                if pr.is_empty() {
                    return None;
                }
                self.gh(&[
                    "pr",
                    "view",
                    pr,
                    "-R",
                    slug,
                    "--json",
                    "state,headRefName",
                    "--jq",
                    "select(.state == \"OPEN\") | .headRefName",
                ])
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            }
            Self::GitLab { .. } => self
                .gitlab(&format!("issues/{number}/closed_by"))
                .ok()?
                .as_array()?
                .iter()
                .find(|m| text(m, "state") == "opened")
                .map(|m| text(m, "source_branch"))
                .filter(|b| !b.is_empty()),
            Self::Azure(az) => az.closing_branch(number),
            Self::Local { .. } => None,
        }
    }

    /// The change request whose source is `branch`: the open one, or with
    /// `any_state` the latest whatever its state.
    #[must_use]
    pub fn change_for_branch(&self, branch: &str, any_state: bool) -> Option<u64> {
        match self {
            Self::GitHub { slug, .. } => self
                .gh(&[
                    "pr",
                    "list",
                    "-R",
                    slug,
                    "--head",
                    branch,
                    "--state",
                    if any_state { "all" } else { "open" },
                    "--json",
                    "number",
                    "--jq",
                    ".[0].number // empty",
                ])
                .ok()?
                .trim()
                .parse()
                .ok(),
            Self::GitLab { .. } => {
                let branch = branch.replace('/', "%2F");
                let state = if any_state { "all" } else { "opened" };
                self.gitlab(&format!(
                    "merge_requests?source_branch={branch}&state={state}&per_page=1"
                ))
                .ok()?
                .as_array()?
                .first()?
                .get("iid")?
                .as_u64()
            }
            Self::Azure(az) => az.change_for_branch(branch, any_state),
            Self::Local { .. } => None,
        }
    }

    /// A change request now: its state, review and checks.
    ///
    /// # Errors
    /// When there is no code host or it does not answer.
    pub fn change(&self, number: u64, checked_at: &str) -> Result<Change> {
        self.change_read(number, checked_at).map(|r| r.change)
    }

    /// [`CodeHost::change`], with the parts that did not read.
    ///
    /// # Errors
    /// When there is no code host or it does not answer.
    pub fn change_read(&self, number: u64, checked_at: &str) -> Result<ChangeRead> {
        match self {
            Self::GitHub { slug, .. } => {
                let json = self.gh(&[
                    "pr",
                    "view",
                    &number.to_string(),
                    "-R",
                    slug,
                    "--json",
                    crate::ci::FIELDS,
                ])?;
                Ok(ChangeRead {
                    change: crate::ci::from_github(&json, checked_at)?,
                    unread: Vec::new(),
                })
            }
            Self::GitLab { .. } => self.gitlab_change(number, checked_at),
            Self::Azure(az) => az.change_read(number, checked_at),
            Self::Local { .. } => bail!("this repository has no pull requests"),
        }
    }

    fn gitlab_change(&self, number: u64, checked_at: &str) -> Result<ChangeRead> {
        let mut unread = Vec::new();
        let mr = self.gitlab(&format!("merge_requests/{number}"))?;
        let jobs = mr
            .pointer("/head_pipeline/id")
            .and_then(serde_json::Value::as_u64)
            .and_then(|id| {
                self.gitlab(&format!("pipelines/{id}/jobs?per_page=100"))
                    .map_err(|e| unread.push(format!("its checks: {e:#}")))
                    .ok()
            })
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let approvals = self
            .gitlab(&format!("merge_requests/{number}/approvals"))
            .map_err(|e| unread.push(format!("its approvals: {e:#}")))
            .ok();
        Ok(ChangeRead {
            change: gitlab_change(&mr, &jobs, approvals.as_ref(), checked_at),
            unread,
        })
    }

    /// A change request's unresolved review threads, as Markdown.
    ///
    /// # Errors
    /// When there is no code host or it does not answer.
    pub fn review_threads(&self, number: u64) -> Result<String> {
        self.review_threads_of(number, Threads::Unresolved)
    }

    /// A change request's review threads, as Markdown: `which` says
    /// whether resolved ones come too, marked resolved (a second read
    /// checks every earlier point). Azure DevOps gives its open ones only.
    ///
    /// # Errors
    /// When there is no code host or it does not answer.
    pub fn review_threads_of(&self, number: u64, which: Threads) -> Result<String> {
        match self {
            Self::GitHub { slug, .. } => crate::fix::github_threads(self, slug, number, which),
            Self::GitLab { .. } => {
                let all =
                    self.gitlab(&format!("merge_requests/{number}/discussions?per_page=100"))?;
                Ok(gitlab_threads(&all, which))
            }
            Self::Azure(az) => az.review_threads(number),
            Self::Local { .. } => bail!("this repository has no pull requests"),
        }
    }

    /// Creates an issue (Azure DevOps: a work item) and returns its number
    /// and page. Outward-facing: run it only once the owner approved it.
    ///
    /// # Errors
    /// When there is no code host, it refuses, or its answer does not name
    /// the new issue.
    pub fn create_issue(
        &self,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<(u64, String)> {
        match self {
            Self::GitHub { slug, .. } => {
                let mut args = vec![
                    "issue".to_owned(),
                    "create".to_owned(),
                    "-R".to_owned(),
                    // With the host named, GH_HOST cannot send it to another one.
                    format!("{GITHUB_HOST}/{slug}"),
                    format!("--title={title}"),
                    format!("--body={body}"),
                ];
                args.extend(labels.iter().map(|l| format!("--label={l}")));
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                github_created(&self.gh_write(&args)?)
            }
            Self::GitLab { host, path } => {
                let url = format!("{}/issues", project(path));
                let mut fields = vec![format!("title={title}"), format!("description={body}")];
                if !labels.is_empty() {
                    fields.push(format!("labels={}", labels.join(",")));
                }
                let mut args = vec!["api", "--hostname", host, "--method", "POST", &url];
                for f in &fields {
                    args.extend(["--raw-field", f.as_str()]);
                }
                let text = output(Path::new("glab"), &args, None)?;
                let v: serde_json::Value =
                    serde_json::from_str(&text).context("reading GitLab's answer")?;
                gitlab_created(&v)
            }
            Self::Azure(az) => az.create_issue(title, body, labels),
            Self::Local { .. } => {
                bail!("this repository has no code host: there is nowhere to create an issue")
            }
        }
    }

    /// A change request's text, state and exact head, for a review.
    ///
    /// # Errors
    /// When there is no code host, it does not answer, or its answer does not read.
    pub fn change_head(&self, number: u64) -> Result<crate::change_head::ChangeHead> {
        match self {
            Self::GitHub { slug, .. } => crate::change_head::from_github(&self.gh(&[
                "pr",
                "view",
                &number.to_string(),
                "-R",
                slug,
                "--json",
                crate::change_head::GITHUB_FIELDS,
            ])?),
            Self::GitLab { .. } => {
                crate::change_head::from_gitlab(&self.gitlab(&format!("merge_requests/{number}"))?)
            }
            Self::Azure(az) => crate::change_head::from_azure(&az.pr_json(number)?, az),
            Self::Local { .. } => bail!("this repository has no code host, so no pull requests"),
        }
    }

    /// What `git fetch origin <ref>` names to get a change request's head:
    /// GitHub's and GitLab's own refs (which forks reach too); on Azure DevOps,
    /// which keeps none, its source branch.
    ///
    /// # Errors
    /// When there is no code host.
    pub fn change_ref(&self, change: &crate::change_head::ChangeHead) -> Result<String> {
        match self {
            Self::GitHub { .. } => Ok(format!("refs/pull/{}/head", change.number)),
            Self::GitLab { .. } => Ok(format!("refs/merge-requests/{}/head", change.number)),
            Self::Azure(_) => Ok(format!("refs/heads/{}", change.head_branch)),
            Self::Local { .. } => bail!("this repository has no code host, so no pull requests"),
        }
    }

    /// Runs `gh` with `args` (GitHub only), for queries kept beside their parser.
    ///
    /// # Errors
    /// When this is not GitHub or `gh` fails.
    pub fn gh_run(&self, args: &[&str]) -> Result<String> {
        self.gh(args)
    }

    /// A GitLab API answer for `endpoint`, under the project's path.
    ///
    /// # Errors
    /// When this is not GitLab, `glab` fails or its answer is not JSON.
    pub fn gitlab_api(&self, endpoint: &str) -> Result<serde_json::Value> {
        self.gitlab(endpoint)
    }

    /// Posts `review` (GitHub's review JSON: commit, event, body and inline
    /// comments) on pull request `number` as one review, as the account
    /// `gh` runs as; returns the new review's id and page. Outward-facing:
    /// run it only on the owner's yes. GitHub only for now.
    ///
    /// # Errors
    /// When this is not GitHub, `gh` fails, or its answer names no review.
    pub fn post_review(&self, number: u64, review: &serde_json::Value) -> Result<PostedReview> {
        let Self::GitHub { slug, .. } = self else {
            bail!(
                "posting a review is supported on GitHub only; {} has no review posting in kitchn yet: nothing posted",
                self.describe()
            );
        };
        let mut file = tempfile::NamedTempFile::new().context("making the review's file")?;
        std::io::Write::write_all(&mut file, review.to_string().as_bytes())
            .context("writing the review's file")?;
        let input = file.path().display().to_string();
        let out = self.gh_api_write(&[
            "--method",
            "POST",
            &format!("repos/{slug}/pulls/{number}/reviews"),
            "--input",
            &input,
        ])?;
        let v: serde_json::Value =
            serde_json::from_str(&out).context("reading GitHub's answer to the review")?;
        let id = v
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .context("GitHub's answer names no review id")?;
        Ok(PostedReview {
            id,
            url: text(&v, "html_url"),
        })
    }

    /// The review on pull request `number` at commit `head` whose body
    /// carries `marker`, if GitHub has one: how kitchn learns whether a post
    /// whose answer it lost went out. GitHub only.
    ///
    /// # Errors
    /// When this is not GitHub, `gh` fails, or its answer does not read.
    pub fn find_review(
        &self,
        number: u64,
        head: &str,
        marker: &str,
    ) -> Result<Option<PostedReview>> {
        let Self::GitHub { slug, .. } = self else {
            bail!("{} has no review posting in kitchn", self.describe());
        };
        let out = self.gh_api(&[
            "--method",
            "GET",
            &format!("repos/{slug}/pulls/{number}/reviews?per_page=100"),
        ])?;
        let all: Vec<serde_json::Value> =
            serde_json::from_str(&out).context("reading the pull request's reviews")?;
        Ok(all
            .iter()
            .find(|r| text(r, "commit_id") == head && text(r, "body").contains(marker))
            .and_then(|r| {
                Some(PostedReview {
                    id: r.get("id")?.as_u64()?,
                    url: text(r, "html_url"),
                })
            }))
    }

    /// Runs `gh api --hostname github.com` with `args` (GitHub only): the
    /// same host issues are created on, whatever `GH_HOST` says.
    ///
    /// # Errors
    /// When this is not GitHub or `gh` fails.
    pub fn gh_api(&self, args: &[&str]) -> Result<String> {
        let mut all = Vec::with_capacity(args.len() + 3);
        all.extend(["api", "--hostname", GITHUB_HOST]);
        all.extend_from_slice(args);
        self.gh(&all)
    }

    /// [`Self::gh_api`], which has `limit` to answer.
    ///
    /// # Errors
    /// As [`Self::gh_api`]'s, and when `gh` does not end in time.
    pub(crate) fn gh_api_within(
        &self,
        args: &[&str],
        limit: std::time::Duration,
    ) -> Result<String> {
        let Self::GitHub { gh, .. } = self else {
            bail!("not a GitHub repository");
        };
        let mut all = vec!["api", "--hostname", GITHUB_HOST];
        all.extend_from_slice(args);
        crate::github_budget::guarded(gh, || {
            let mut cmd = gh.command()?;
            let program = cmd.get_program().to_owned();
            let program = Path::new(&program);
            let out = kitchn_core::child::output(cmd.args(&all), limit)
                .with_context(|| format!("running {}", program.display()))?;
            printed(&out, program, &all)
        })
    }

    /// [`Self::gh_api`] for a call that writes, its account checked first.
    ///
    /// # Errors
    /// As [`Self::gh_api`]'s, and when the account's login is not its own.
    pub fn gh_api_write(&self, args: &[&str]) -> Result<String> {
        self.check_write()?;
        self.gh_api(args)
    }
}

/// A fake `gh` for tests: it runs as if `GH_HOST` named another host
/// (ghe.example.com), picks its host as `gh` does (`--hostname` wins), logs
/// `<host> <args>` per call to the returned log, and prints `77`.
#[cfg(all(test, unix))]
pub fn fake_gh_elsewhere(dir: &Path) -> (PathBuf, PathBuf) {
    let log = dir.join("gh.log");
    let gh = dir.join("gh");
    crate::test_exe::write(
        &gh,
        &format!(
            "#!/bin/sh\nGH_HOST=ghe.example.com\nhost=$GH_HOST\nprev=\n\
             for a in \"$@\"; do [ \"$prev\" = --hostname ] && host=$a; prev=$a; done\n\
             echo \"$host $*\" >> '{}'\necho 77\n",
            log.display()
        ),
    );
    (gh, log)
}

/// Whether `glab` is logged in to `host`.
fn text(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// The number and page of the issue `gh issue create` printed (its URL is
/// the last line).
fn github_created(out: &str) -> Result<(u64, String)> {
    let url = out
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .context("gh issue create printed nothing")?;
    let number = url
        .rsplit_once("/issues/")
        .and_then(|(_, n)| n.parse().ok())
        .with_context(|| format!("gh issue create printed no issue URL: {url}"))?;
    Ok((number, url.to_owned()))
}

/// The iid and page of the issue GitLab created.
fn gitlab_created(v: &serde_json::Value) -> Result<(u64, String)> {
    let iid = v
        .get("iid")
        .and_then(serde_json::Value::as_u64)
        .context("GitLab's answer has no issue iid")?;
    let url = text(v, "web_url");
    if url.is_empty() {
        bail!("GitLab's answer has no issue URL");
    }
    Ok((iid, url))
}

/// A GitLab merge request, its pipeline's jobs and its approvals as a [`Change`].
fn gitlab_change(
    mr: &serde_json::Value,
    jobs: &[serde_json::Value],
    approvals: Option<&serde_json::Value>,
    checked_at: &str,
) -> Change {
    let state = match text(mr, "state").as_str() {
        "opened" if mr.get("draft").and_then(serde_json::Value::as_bool) == Some(true) => {
            "draft".to_owned()
        }
        "opened" => "OPEN".to_owned(),
        "merged" => "MERGED".to_owned(),
        _ => "CLOSED".to_owned(),
    };
    // A job retried keeps its old runs: the latest of each name counts.
    let mut latest: Vec<&serde_json::Value> = Vec::new();
    for job in jobs {
        let name = text(job, "name");
        if !latest.iter().any(|j| text(j, "name") == name) {
            latest.push(job);
        }
    }
    let status = |j: &&serde_json::Value| text(j, "status");
    let failed: Vec<(String, String)> = latest
        .iter()
        .filter(|j| {
            status(j) == "failed"
                && j.get("allow_failure").and_then(serde_json::Value::as_bool) != Some(true)
        })
        .map(|j| (text(j, "name"), text(j, "web_url")))
        .collect();
    let running = latest
        .iter()
        .filter(|j| {
            matches!(
                status(j).as_str(),
                "running" | "pending" | "created" | "preparing" | "waiting_for_resource"
            )
        })
        .count();
    let passed = latest.iter().filter(|j| status(j) == "success").count();
    let approved_by: Vec<(String, String)> = approvals
        .and_then(|a| a.get("approved_by"))
        .and_then(serde_json::Value::as_array)
        .map_or_default(|list| {
            list.iter()
                .filter_map(|u| u.pointer("/user/username")?.as_str())
                .map(|u| (u.to_owned(), "APPROVED".to_owned()))
                .collect()
        });
    // GitLab calls a merge request "approved" when none is required: only
    // someone's approval, with none left to give, counts.
    let left = approvals
        .and_then(|a| a.get("approvals_left"))
        .and_then(serde_json::Value::as_u64);
    let review = match left {
        Some(n) if n > 0 => "REVIEW_REQUIRED",
        Some(_) if !approved_by.is_empty() => "APPROVED",
        _ => "",
    };
    let conflicts = mr.get("has_conflicts").and_then(serde_json::Value::as_bool);
    Change {
        number: mr
            .get("iid")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default(),
        title: text(mr, "title"),
        url: text(mr, "web_url"),
        state,
        review: review.to_owned(),
        mergeable: match conflicts {
            Some(true) => "CONFLICTING",
            Some(false) => "MERGEABLE",
            None => "UNKNOWN",
        }
        .to_owned(),
        size: (
            0,
            0,
            text(mr, "changes_count")
                .trim_end_matches('+')
                .parse()
                .unwrap_or(0),
        ),
        passed,
        running,
        failed,
        reviews: approved_by,
        head: text(mr, "sha"),
        checked_at: checked_at.to_owned(),
    }
}

/// GitLab discussions with an unresolved note, as Markdown.
fn gitlab_threads(all: &serde_json::Value, which: Threads) -> String {
    let resolvable = |n: &serde_json::Value| {
        n.get("resolvable").and_then(serde_json::Value::as_bool) == Some(true)
    };
    let open = |n: &serde_json::Value| {
        resolvable(n) && n.get("resolved").and_then(serde_json::Value::as_bool) != Some(true)
    };
    all.as_array().map_or_default(|threads| {
        threads
            .iter()
            .filter_map(|d| d.get("notes")?.as_array())
            .filter(|notes| match which {
                Threads::Unresolved => notes.iter().any(open),
                Threads::All => notes.iter().any(resolvable),
            })
            .map(|notes| {
                let place = notes.first().and_then(|n| n.get("position")).map_or_else(
                    || "general".to_owned(),
                    |p| {
                        let line = p
                            .get("new_line")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or_default();
                        format!("{}:{line}", text(p, "new_path"))
                    },
                );
                let said = notes
                    .iter()
                    .map(|n| {
                        format!(
                            "- {}: {}",
                            n.pointer("/author/username")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("?"),
                            text(n, "body")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let state = if notes.iter().any(open) {
                    ""
                } else {
                    " (resolved)"
                };
                format!("### {place}{state}\n{said}")
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn urls_are_shown_without_their_credentials() {
        assert_eq!(
            redact_url("https://me:s3cret-pw@git.example.org/acme/shop.git"),
            "https://git.example.org/acme/shop.git"
        );
        assert_eq!(
            redact_url("https://tok3n@git.example.org"),
            "https://git.example.org"
        );
        assert_eq!(redact_url("me:s3cret-pw@host:acme/shop"), "host:acme/shop");
        assert_eq!(
            redact_url("git@github.com:acme/shop.git"),
            "github.com:acme/shop.git"
        );
        assert_eq!(redact_url("/srv/git/shop.git"), "/srv/git/shop.git");
        assert_eq!(redact_url(""), "");
    }

    #[test]
    fn a_query_or_fragment_never_survives_redaction() {
        for url in [
            "https://git.example.org/shop?token=s3cret-pw",
            "https://git.example.org/shop#s3cret-pw",
            "https://me:s3c/ret-pw@git.example.org/shop?x=s3cret-pw",
            "https://git.example.org?access=s3cret-pw",
            "me@host:shop?s3cret-pw",
        ] {
            let shown = redact_url(url);
            assert!(
                !shown.contains("s3cret") && !shown.contains("ret-pw"),
                "{url}: {shown}"
            );
            assert!(!shown.contains('?') && !shown.contains('#'), "{shown}");
        }
        assert_eq!(
            redact_url("https://git.example.org/shop?t=1"),
            "https://git.example.org/shop"
        );
    }

    #[test]
    fn a_url_is_shown_as_its_scheme_host_and_path_only() {
        assert_eq!(
            redact_url("https://me:pw@git.example.org:8443/acme/shop.git?t=1#top"),
            "https://git.example.org/acme/shop.git"
        );
        assert_eq!(
            redact_url("ssh://git@[::1]:29419/team/specs"),
            "ssh://[::1]/team/specs"
        );
        assert_eq!(redact_url("https://host:99"), "https://host");
        assert_eq!(redact_url("https://"), "https://");
    }

    #[test]
    fn a_remotes_query_never_reaches_its_host() {
        // Without its query cut first, `?` and what follows read as host.
        assert_eq!(
            parse_remote("https://git.example.org?access=s3cret/acme/shop"),
            None
        );
        assert_eq!(
            parse_remote("https://git.example.org/acme/shop.git?access=s3cret"),
            Some(("git.example.org".into(), "acme/shop".into()))
        );
        assert_eq!(
            parse_remote("https://git.example.org:8443/acme/shop#s3cret"),
            Some(("git.example.org".into(), "acme/shop".into()))
        );
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn remotes_of_every_form_are_read() {
        let r = |u: &str| parse_remote(u);
        assert_eq!(
            r("git@github.com:crabnebula-dev/eu-fstp.git"),
            Some(("github.com".into(), "crabnebula-dev/eu-fstp".into()))
        );
        assert_eq!(
            r("ssh://git@git.example.org:29419/team/specs.git"),
            Some(("git.example.org".into(), "team/specs".into()))
        );
        assert_eq!(
            r("https://gitlab.com/a/b/c"),
            Some(("gitlab.com".into(), "a/b/c".into()))
        );
        assert_eq!(
            r("https://user@github.com/o/n.git/"),
            Some(("github.com".into(), "o/n".into()))
        );
        assert_eq!(r("/srv/repo.git"), None);
        assert_eq!(r(""), None);
    }

    /// Lookups answered from tables: ssh aliases and the hosts glab knows.
    struct Fake {
        aliases: &'static [(&'static str, &'static str)],
        glab: Option<&'static [&'static str]>,
    }

    impl Lookup for Fake {
        fn ssh_hostname(&self, alias: &str) -> Option<String> {
            let found = self.aliases.iter().find(|(a, _)| *a == alias);
            Some(found.map_or(alias, |(_, h)| *h).to_owned())
        }

        fn glab(&self, host: &str) -> Glab {
            match self.glab {
                None => Glab::Missing,
                Some(hosts) if hosts.contains(&host) => Glab::Knows,
                Some(_) => Glab::LoggedOut,
            }
        }
    }

    const FAKE: Fake = Fake {
        aliases: &[("acmegh", "github.com"), ("acmelab", "git.example.org")],
        glab: Some(&["git.example.org"]),
    };

    fn classified(remote: &str, look: &Fake) -> (CodeHost, Option<Detected>) {
        classify(Some(remote), "shop".into(), "gh".into(), look)
    }

    #[test]
    fn an_ssh_alias_of_github_is_github() {
        let (host, found) = classified("git@acmegh:acme/shop.git", &FAKE);
        assert_eq!(host.repo(), "acme/shop");
        assert_eq!(host.kind(), "github");
        let found = found.unwrap_or_else(|| unreachable!("detected"));
        assert_eq!(found.alias(), Some("acmegh"));
        assert_eq!(found.host, "github.com");
        assert_eq!(found.reason(), None);
    }

    #[test]
    fn an_ssh_url_with_a_port_and_user_resolves_its_alias() {
        let (host, found) = classified("ssh://git@acmegh:2222/acme/shop.git", &FAKE);
        assert_eq!(host.repo(), "acme/shop");
        assert_eq!(
            found.and_then(|d| d.alias().map(str::to_owned)).as_deref(),
            Some("acmegh")
        );
        // A self-hosted GitLab on its own ssh port, through an alias.
        let (host, found) = classified("ssh://git@acmelab:29419/acme/specs.git", &FAKE);
        assert_eq!(host.repo(), "git.example.org/acme/specs");
        assert_eq!(
            found.map(|d| d.source()).as_deref(),
            Some("git.example.org, from the SSH alias acmelab")
        );
    }

    #[test]
    fn an_unknown_alias_stays_git_only_and_says_why() {
        let (host, found) = classified("git@acmeother:acme/shop.git", &FAKE);
        assert_eq!(
            host,
            CodeHost::Local {
                name: "shop".into()
            }
        );
        let reason = found.and_then(|d| d.reason()).unwrap_or_default();
        assert!(
            reason.contains("Host acmeother in ~/.ssh/config"),
            "{reason}"
        );
    }

    #[test]
    fn a_gitlab_host_glab_is_not_set_up_for_says_the_fix() {
        let (host, found) = classified("ssh://git@git.acme.test:29419/acme/specs.git", &FAKE);
        assert_eq!(host.kind(), "local");
        let reason = found.clone().and_then(|d| d.reason()).unwrap_or_default();
        assert!(
            reason.ends_with("glab auth login --hostname git.acme.test"),
            "{reason}"
        );
        let missing = Fake { glab: None, ..FAKE };
        let (_, found) = classified("ssh://git@git.acme.test:29419/acme/specs.git", &missing);
        let reason = found.and_then(|d| d.reason()).unwrap_or_default();
        assert!(reason.contains("glab is not installed"), "{reason}");
        assert!(reason.contains("brew install glab"), "{reason}");
    }

    #[test]
    fn known_hosts_and_https_never_ask_ssh() {
        // An alias table that would mislead: only an SSH remote may use it.
        let odd = Fake {
            aliases: &[("github.com", "elsewhere.test"), ("acmegh", "github.com")],
            ..FAKE
        };
        assert_eq!(
            classified("git@github.com:acme/shop.git", &odd).0.kind(),
            "github"
        );
        assert_eq!(
            classified("https://acmegh/acme/shop", &odd).0.kind(),
            "local"
        );
        assert_eq!(
            classify(None, "shop".into(), "gh".into(), &odd),
            (
                CodeHost::Local {
                    name: "shop".into()
                },
                None
            )
        );
        assert_eq!(classified("/srv/shop.git", &odd).1, None);
    }

    #[test]
    fn a_task_repo_names_its_code_host() {
        let gh = PathBuf::from("gh");
        let lab = CodeHost::from_repo("git.example.org/team/specs", gh.clone());
        assert_eq!(
            lab,
            CodeHost::GitLab {
                host: "git.example.org".into(),
                path: "team/specs".into()
            }
        );
        assert_eq!(lab.repo(), "git.example.org/team/specs");
        let hub = CodeHost::from_repo("crabnebula-dev/eu-fstp", gh.clone());
        assert!(matches!(&hub, CodeHost::GitHub { slug, .. } if slug == "crabnebula-dev/eu-fstp"));
        let local = CodeHost::from_repo("local/notes", gh);
        assert_eq!(local.repo(), "local/notes");
        assert!(local.issue(1).is_err());
    }

    #[test]
    fn a_created_github_issue_is_read_from_its_page() {
        let out = "Creating issue in acme/app\n\nhttps://github.com/acme/app/issues/42\n";
        let (n, url) = github_created(out).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (n, url.as_str()),
            (42, "https://github.com/acme/app/issues/42")
        );
        assert!(github_created("").is_err());
        assert!(github_created("https://github.com/acme/app/pull/3").is_err());
    }

    #[test]
    fn a_created_gitlab_issue_is_read_from_its_json() {
        let v =
            json!({"id": 9001, "iid": 7, "web_url": "https://git.example.org/team/app/-/issues/7"});
        let (n, url) = gitlab_created(&v).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (n, url.as_str()),
            (7, "https://git.example.org/team/app/-/issues/7")
        );
        assert!(gitlab_created(&json!({"message": "403 Forbidden"})).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn gh_api_names_github_com_over_gh_host() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (gh, log) = fake_gh_elsewhere(tmp.path());
        let hub = CodeHost::GitHub {
            slug: "acme/app".into(),
            gh: gh.into(),
        };
        assert_eq!(
            hub.gh_api(&["repos/acme/app"]).ok().as_deref(),
            Some("77\n")
        );
        // Without --hostname, the fake's GH_HOST decides: the case gh_api avoids.
        assert!(hub.gh_run(&["api", "repos/acme/app"]).is_ok());
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [
                "github.com api --hostname github.com repos/acme/app",
                "ghe.example.com api repos/acme/app",
            ]
        );
        let local = CodeHost::from_repo("local/notes", PathBuf::from("gh"));
        assert!(local.gh_api(&["user"]).is_err());
    }

    #[test]
    fn a_local_repository_refuses_to_create_issues() {
        let local = CodeHost::from_repo("local/notes", PathBuf::from("gh"));
        let err = local
            .create_issue("t", "b", &[])
            .err()
            .map_or_default(|e| e.to_string());
        assert!(err.contains("no code host"), "{err}");
    }

    #[test]
    fn a_gitlab_merge_request_reads_as_a_change() {
        let mr = json!({
            "iid": 12, "title": "fix: export page", "web_url": "u", "state": "opened", "draft": false,
            "sha": "abc", "has_conflicts": false, "changes_count": "3"
        });
        let jobs = [
            json!({"name": "lint", "status": "failed", "web_url": "j3"}),
            json!({"name": "lint", "status": "success", "web_url": "j1"}),
            json!({"name": "build", "status": "running"}),
            json!({"name": "docs", "status": "success"}),
            json!({"name": "spell", "status": "failed", "allow_failure": true}),
        ];
        let approvals = json!({"approved": true, "approvals_left": 0, "approved_by": [{"user": {"username": "ana"}}]});
        let c = gitlab_change(&mr, &jobs, Some(&approvals), "t");
        assert_eq!(
            (c.number, c.state.as_str(), c.head.as_str()),
            (12, "OPEN", "abc")
        );
        assert_eq!(c.failed, [("lint".to_owned(), "j3".to_owned())]);
        assert_eq!((c.running, c.passed, c.size.2), (1, 1, 3));
        assert_eq!(
            (c.review.as_str(), c.mergeable.as_str()),
            ("APPROVED", "MERGEABLE")
        );
        assert_eq!(c.reviews, [("ana".to_owned(), "APPROVED".to_owned())]);
        assert!(c.is_open());
    }

    #[test]
    fn gitlab_approval_counts_only_with_an_approver() {
        let mr = json!({"iid": 3, "state": "opened"});
        let none_needed = json!({"approved": true, "approvals_left": 0, "approved_by": []});
        assert_eq!(gitlab_change(&mr, &[], Some(&none_needed), "t").review, "");
        let waiting = json!({"approved": false, "approvals_left": 1, "approved_by": []});
        assert_eq!(
            gitlab_change(&mr, &[], Some(&waiting), "t").review,
            "REVIEW_REQUIRED"
        );
    }

    #[test]
    fn a_gitlab_change_without_pipeline_or_approvals_still_reads() {
        let c = gitlab_change(&json!({"iid": 1, "state": "merged"}), &[], None, "t");
        assert_eq!(
            (c.state.as_str(), c.review.as_str(), c.mergeable.as_str()),
            ("MERGED", "", "UNKNOWN")
        );
        assert!(!c.is_open());
        let draft = gitlab_change(&json!({"state": "opened", "draft": true}), &[], None, "t");
        assert_eq!(draft.state, "draft");
        assert!(draft.is_open());
    }

    #[test]
    fn a_created_github_issue_is_read_from_its_url() {
        let (n, url) =
            github_created("Creating issue in acme/app\n\nhttps://github.com/acme/app/issues/42\n")
                .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (n, url.as_str()),
            (42, "https://github.com/acme/app/issues/42")
        );
    }

    #[test]
    fn gh_output_without_an_issue_url_is_an_error() {
        assert!(github_created("").is_err());
        assert!(github_created("  \n").is_err());
        assert!(github_created("https://github.com/acme/app/pull/3").is_err());
        assert!(github_created("https://github.com/acme/app/issues/new").is_err());
    }

    #[test]
    fn a_created_gitlab_issue_gives_its_iid_not_its_id() {
        let v = json!({"id": 90210, "iid": 7, "title": "t",
                       "web_url": "https://git.example.org/team/app/-/issues/7"});
        assert_eq!(
            gitlab_created(&v).ok(),
            Some((7, "https://git.example.org/team/app/-/issues/7".to_owned()))
        );
    }

    #[test]
    fn a_gitlab_answer_without_iid_or_url_is_an_error() {
        assert!(gitlab_created(&json!({"message": "403 Forbidden"})).is_err());
        assert!(gitlab_created(&json!({"iid": 7})).is_err());
        assert!(gitlab_created(&json!({"iid": "7", "web_url": "u"})).is_err());
    }

    #[test]
    fn a_git_only_repository_refuses_to_create_an_issue() {
        let local = CodeHost::Local {
            name: "notes".into(),
        };
        let err = local
            .create_issue("t", "b", &[])
            .err()
            .map_or_default(|e| e.to_string());
        assert!(err.contains("no code host"), "{err}");
    }

    #[test]
    fn unresolved_gitlab_threads_become_markdown() {
        let all = json!([
            {"notes": [{"resolvable": true, "resolved": false, "body": "Say why.", "author": {"username": "ana"},
                        "position": {"new_path": "clauses/6.md", "new_line": 4}}]},
            {"notes": [{"resolvable": true, "resolved": true, "body": "done", "author": {"username": "bo"}}]},
            {"notes": [{"resolvable": false, "body": "merged", "author": {"username": "bot"}}]}
        ]);
        assert_eq!(
            gitlab_threads(&all, Threads::Unresolved),
            "### clauses/6.md:4\n- ana: Say why."
        );
        assert_eq!(
            gitlab_threads(&all, Threads::All),
            "### clauses/6.md:4\n- ana: Say why.\n\n### general (resolved)\n- bo: done"
        );
        assert_eq!(gitlab_threads(&json!([]), Threads::All), "");
    }
}
