//! `kitchn push`: a cook's branch, to GitHub, as the project's account.
//!
//! It moves the branch forward to the exact head the owner approved, never
//! with force, and never the branch the work lands on: `kitchn land` does
//! that. It goes to `origin`, once git says that `origin` is the task's
//! repository on GitHub over HTTPS, where the account's login decides who
//! pushes.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use kitchn_core::{AskAction, Home, Role, TaskId, TaskMeta};

use super::{Operation, Outward, Sent};
use crate::adopt::{Adopted, PushTarget, one_line, printable};
use crate::approval::exact::{BranchMove, Change, Effect};
use crate::code_host::{GITHUB_HOST, parse_remote};
use crate::land::{self, Pushed, short};

/// How long git may talk to GitHub for one push.
const LIMIT: Duration = Duration::from_secs(300);

/// The most commits a question lists.
const LISTED: usize = 30;

/// `kitchn push`.
///
/// # Errors
/// When the caller may not, the branch cannot be pushed as it is, the owner
/// did not approve exactly this, or the push failed or was not confirmed.
pub fn run(task: &str, ask: bool) -> Result<()> {
    let home = Home::from_env()?;
    let cook = cook(&home, task)?;
    let project = crate::workspace::project_of(&home, &cook.root);
    let out = Outward::open(&home, &project, &cook.repo, Operation::Push)?;
    let going = Going::read(&out, &cook, AskAction::Push)?;
    let text = format!(
        "Push {} to {} as {}?\n\n{}\n\nExactly this head goes out, once and never forced.",
        going.to.branch,
        out.slug,
        out.account,
        going.shown()
    );
    let effect = Effect::Push {
        to: going.to.clone(),
    };
    let change = Change::of_cook(&home, &cook, (&project, &out.account), effect);
    println!("{}", out.run(change, &text, ask)?.said());
    Ok(())
}

/// The open cook `task`.
pub(super) fn cook(home: &Home, task: &str) -> Result<TaskMeta> {
    let cook = home.load(&TaskId::new(task)?)?;
    if cook.role != Role::Cook {
        bail!("{task} is no cook: it has no branch to push");
    }
    if !cook.is_open() {
        bail!("{task} was released: nothing was sent");
    }
    Ok(cook)
}

/// What a push would send, as the branch and GitHub are now.
#[derive(Debug)]
pub(super) struct Going {
    /// The branch and where it goes.
    pub to: BranchMove,
    /// The commits it sends, newest first, as `<hash> <subject>`.
    commits: Vec<String>,
    /// Git's one line on the files they change.
    files: String,
}

impl Going {
    /// What pushing `cook`'s branch would send, for `action`.
    ///
    /// # Errors
    /// When it may not be pushed: another's commits, a fork's branch, the
    /// branch the work lands on, or one GitHub has other commits on.
    pub(super) fn read(out: &Outward<'_>, cook: &TaskMeta, action: AskAction) -> Result<Self> {
        crate::adopt::push_gate(cook, action)?;
        let (wt, local) = land::checkout_of(cook)?;
        let branch = match Adopted::of(cook)?.map(|a| a.push) {
            None => local.clone(),
            Some(PushTarget::Origin { branch }) => branch,
            Some(fork @ PushTarget::Fork { .. }) => bail!(
                "kitchn push does not push to {} yet: nothing was sent",
                fork.describe(&cook.repo)
            ),
        };
        let base = land::default_onto(cook);
        if base.as_deref() == Some(branch.as_str()) || default_branch(&wt) == Some(branch.clone()) {
            bail!(
                "{branch} is where the work lands: kitchn land {} does that; nothing was sent",
                cook.id
            );
        }
        crate::identity::guard_push(out.home, cook)
            .with_context(|| format!("{} is not pushed", cook.id))?;
        let head = land::commit_of(&wt, &format!("refs/heads/{local}"))?;
        let tree = land::tree_of(&wt, &head)?;
        let env = out.git_env()?;
        goes_to(&wt, &env, &out.slug)?;
        let until = Instant::now() + LIMIT;
        let from = remote_head(&wt, &env, until, &branch)?;
        if let Some(from) = from.as_deref().filter(|f| *f != head) {
            land::fetch(&wt, &env, until, std::iter::once(branch.as_str()))?;
            // One that holds the head has the push already ([`served`]).
            if !land::is_ancestor(&wt, from, &head)? && !land::is_ancestor(&wt, &head, from)? {
                bail!(
                    "{branch} on GitHub is at {}, which {} does not hold: kitchn push never rewrites what was pushed; nothing was sent",
                    short(from),
                    short(&head)
                );
            }
        }
        let base = cook.extra_str("base");
        // A branch that is there already sends nothing: its pull request
        // still shows what it holds.
        let sent = from.as_deref().filter(|f| *f != head);
        let seen: Vec<&str> = [sent, base.as_deref()].into_iter().flatten().collect();
        let mut log = vec!["log", "--format=%h %s", head.as_str(), "--not"];
        log.extend(&seen);
        let commits = land::git(&wt, &[], &log)?
            .lines()
            .map(|l| one_line(&printable(l)))
            .collect();
        let files = match seen.first() {
            Some(since) => land::git(
                &wt,
                &[],
                &["diff", "--shortstat", &format!("{since}...{head}")],
            )?
            .trim()
            .to_owned(),
            None => String::new(),
        };
        Ok(Self {
            to: BranchMove {
                branch,
                from,
                head,
                tree,
            },
            commits,
            files,
        })
    }

    /// Whether the branch has yet to be pushed.
    pub(super) fn pushes(&self) -> bool {
        self.to.from.as_deref() != Some(self.to.head.as_str())
    }

    /// What it sends, for the owner.
    pub(super) fn shown(&self) -> String {
        let n = self.commits.len();
        let from = self.to.from.as_deref().map_or_else(
            || "a new branch".to_owned(),
            |f| {
                if self.pushes() {
                    format!("on top of {}", short(f))
                } else {
                    "pushed already".to_owned()
                }
            },
        );
        let mut lines = vec![format!(
            "{n} commit{}, {from}:",
            if n == 1 { "" } else { "s" }
        )];
        lines.extend(self.commits.iter().take(LISTED).map(|c| format!("- {c}")));
        if n > LISTED {
            lines.push(format!("- and {} older", n - LISTED));
        }
        if !self.files.is_empty() {
            lines.push(self.files.clone());
        }
        lines.push(format!(
            "Head {}, files {}.",
            short(&self.to.head),
            short(&self.to.tree)
        ));
        lines.join("\n")
    }
}

/// The repository's default branch, when git knows it.
fn default_branch(wt: &Path) -> Option<String> {
    let head = land::git(
        wt,
        &[],
        &["rev-parse", "--abbrev-ref", "--verify", "-q", "origin/HEAD"],
    )
    .ok()?;
    head.trim().strip_prefix("origin/").map(str::to_owned)
}

/// The commit `branch` is at on GitHub.
pub(super) fn remote_head(
    wt: &Path,
    env: &land::Env,
    until: Instant,
    branch: &str,
) -> Result<Option<String>> {
    Ok(land::remote_heads(wt, env, until, &[branch])?
        .into_iter()
        .next()
        .flatten())
}

/// Refuses unless `origin`, with git's rewrites of addresses, is `slug` on
/// GitHub over HTTPS for what is read and for every address a push goes to.
/// Over SSH the key would decide who pushes, not the account, and so would a
/// login in the address or a header git is set to send.
fn goes_to(wt: &Path, env: &land::Env, slug: &str) -> Result<()> {
    let read = land::git(wt, env, &["remote", "get-url", "--all", "origin"])?;
    let push = land::git(wt, env, &["remote", "get-url", "--all", "--push", "origin"])?;
    let theirs = |url: &str| {
        url.starts_with("https://")
            && parse_remote(url).is_some_and(|(host, path)| {
                host.eq_ignore_ascii_case(GITHUB_HOST) && path.eq_ignore_ascii_case(slug)
            })
    };
    if read
        .lines()
        .chain(push.lines())
        .any(|u| u.starts_with("https://") && u.contains('@'))
    {
        bail!(
            "origin's address holds a login of its own, which git would use instead of the project's account: take it out; nothing was sent"
        );
    }
    let names = land::git(wt, env, &["config", "--list", "--name-only"])?;
    let header = names.lines().map(str::to_lowercase).find(|n| {
        n == "http.extraheader"
            || (n.starts_with("http.") && n.ends_with(".extraheader") && n.contains(GITHUB_HOST))
    });
    if let Some(name) = header {
        bail!(
            "git's setting {name} may carry another login to GitHub: remove it; nothing was sent"
        );
    }
    match read.lines().chain(push.lines()).find(|u| !theirs(u)) {
        None => Ok(()),
        Some(url) => bail!(
            "origin leads to {}, not to https://{GITHUB_HOST}/{slug}: nothing was sent",
            crate::code_host::redact_url(url)
        ),
    }
}

/// Where the branch is, when it holds the head `to` names on GitHub:
/// someone may have pushed on top of it since.
pub(super) fn served(
    out: &Outward<'_>,
    change: &Change,
    to: &BranchMove,
) -> Result<Option<String>> {
    let (wt, env) = out.checkout(change)?;
    let until = Instant::now() + LIMIT;
    let there = match remote_head(&wt, &env, until, &to.branch)? {
        None => false,
        Some(at) if at == to.head => true,
        Some(at) => {
            land::fetch(&wt, &env, until, std::iter::once(to.branch.as_str()))?;
            land::is_ancestor(&wt, &to.head, &at)?
        }
    };
    Ok(there.then(|| page(out, to)))
}

/// The branch's page.
fn page(out: &Outward<'_>, to: &BranchMove) -> String {
    format!("https://{GITHUB_HOST}/{}/tree/{}", out.slug, to.branch)
}

/// Pushes the approved head.
pub(super) fn send(out: &Outward<'_>, change: &Change, to: &BranchMove) -> Sent {
    let (wt, env) = match out.checkout(change) {
        Ok(checkout) => checkout,
        Err(e) => return Sent::Refused(format!("{e:#}")),
    };
    match land::push(&wt, &env, Instant::now() + LIMIT, &to.head, &to.branch) {
        Pushed::Served => Sent::Done(page(out, to)),
        Pushed::Not(why) => Sent::Refused(why),
        Pushed::Unknown(why) => Sent::Unknown(why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        land::git(dir, &[], args).unwrap_or_else(|e| unreachable!("{e:#}"));
    }

    /// git without this machine's own settings.
    fn alone() -> Vec<(String, String)> {
        [
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_COUNT", "0"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into()
    }

    #[test]
    fn only_the_tasks_repository_over_https_is_pushed_to() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let wt = tmp.path();
        git(wt, &["init", "-q"]);
        git(
            wt,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/Acme/shop.git",
            ],
        );
        assert!(goes_to(wt, &alone(), "acme/shop").is_ok());
        for elsewhere in [
            "https://github.com/acme/other.git",
            "https://example.com/acme/shop.git",
            "git@github.com:acme/shop.git",
            "http://github.com/acme/shop.git",
            "/srv/acme/shop.git",
        ] {
            git(wt, &["remote", "set-url", "origin", elsewhere]);
            assert!(goes_to(wt, &alone(), "acme/shop").is_err(), "{elsewhere}");
        }
        // Read from the right one, pushed to another.
        git(
            wt,
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/acme/shop.git",
            ],
        );
        git(
            wt,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "https://github.com/acme/other",
            ],
        );
        let err = goes_to(wt, &alone(), "acme/shop").map_err(|e| format!("{e:#}"));
        assert_eq!(
            err.err().as_deref(),
            Some(
                "origin leads to https://github.com/acme/other, not to https://github.com/acme/shop: nothing was sent"
            )
        );
    }

    #[test]
    fn a_login_git_would_use_instead_of_the_account_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let wt = tmp.path();
        git(wt, &["init", "-q"]);
        let clean = "https://github.com/acme/shop.git";
        git(wt, &["remote", "add", "origin", clean]);
        let said = || goes_to(wt, &alone(), "acme/shop").map_err(|e| format!("{e:#}"));
        for with in [
            "https://t0ken@github.com/acme/shop.git",
            "https://dana:t0ken@github.com/acme/shop",
        ] {
            git(wt, &["remote", "set-url", "origin", with]);
            let err = said().err().unwrap_or_default();
            assert!(
                err.contains("a login of its own") && !err.contains("t0ken"),
                "{err}"
            );
        }
        git(wt, &["remote", "set-url", "origin", clean]);
        for key in ["http.extraHeader", "http.https://github.com/.extraheader"] {
            git(wt, &["config", key, "Authorization: basic t0ken"]);
            let err = said().err().unwrap_or_default();
            assert!(
                err.contains("another login") && !err.contains("t0ken"),
                "{key}: {err}"
            );
            git(wt, &["config", "--unset", key]);
        }
        git(
            wt,
            &["config", "http.https://example.com/.extraheader", "X: y"],
        );
        assert_eq!(said(), Ok(()));
    }

    #[test]
    fn an_owner_reads_every_commit_up_to_thirty_and_where_it_starts() {
        let going = |n: usize, from: Option<&str>| Going {
            to: BranchMove {
                branch: "dana/euro".into(),
                from: from.map(str::to_owned),
                head: "a".repeat(40),
                tree: "b".repeat(40),
            },
            commits: (0..n).map(|i| format!("c{i} feat: part {i}")).collect(),
            files: "1 file changed".into(),
        };
        assert_eq!(
            going(1, None).shown(),
            "1 commit, a new branch:\n- c0 feat: part 0\n1 file changed\nHead aaaaaaaaaaaa, files bbbbbbbbbbbb."
        );
        let long = going(31, Some(&"c".repeat(40))).shown();
        assert!(
            long.starts_with("31 commits, on top of cccccccccccc:\n"),
            "{long}"
        );
        assert!(
            long.contains("- c29 feat: part 29\n- and 1 older\n"),
            "{long}"
        );
        assert!(!long.contains("c30 "), "{long}");
    }
}
