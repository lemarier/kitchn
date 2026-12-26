//! `kitchn push`: a cook's branch, to GitHub, as the project's account.
//!
//! It moves the branch forward to the exact head the owner approved, never
//! with force, and never the branch the work lands on: `kitchn land` does
//! that. It goes to the address of `origin`, once git says that this is the
//! task's repository on GitHub over HTTPS, where the account's login decides
//! who pushes ([`Way`]).

use std::path::{Path, PathBuf};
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

/// The way to the task's repository on GitHub, checked: git is given the
/// address itself, so what a name leads to later changes nothing.
#[derive(Debug)]
pub(super) struct Way {
    wt: PathBuf,
    env: Vec<(String, String)>,
    address: String,
}

impl Way {
    /// The way from `wt` with git's settings `env`, to `slug`.
    ///
    /// # Errors
    /// When `origin` leads elsewhere, or another login would be used.
    pub(super) fn new(wt: PathBuf, env: Vec<(String, String)>, slug: &str) -> Result<Self> {
        let address = goes_to(&wt, &env, slug)?;
        let env = pinned(env, &address);
        Ok(Self { wt, env, address })
    }

    /// The commit `branch` is at on GitHub.
    pub(super) fn head(&self, until: Instant, branch: &str) -> Result<Option<String>> {
        Ok(
            land::remote_heads(&self.wt, &self.env, until, &self.address, &[branch])?
                .into_iter()
                .next()
                .flatten(),
        )
    }

    /// Fetches `branch`, as origin's.
    fn fetch(&self, until: Instant, branch: &str) -> Result<()> {
        let one = std::iter::once(branch);
        land::fetch(&self.wt, &self.env, until, &self.address, one)
    }
}

/// `env` with git's rewrites of `address` turned off: it is what they made
/// of origin's already, and git would apply them to it again. The longest
/// match wins, and none is longer than the whole address.
fn pinned(mut env: Vec<(String, String)>, address: &str) -> Vec<(String, String)> {
    const COUNT: &str = "GIT_CONFIG_COUNT";
    let n: usize = env
        .iter()
        .find(|(k, _)| k == COUNT)
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    env.retain(|(k, _)| k != COUNT);
    for (i, key) in ["insteadOf", "pushInsteadOf"].into_iter().enumerate() {
        let i = n.saturating_add(i);
        env.push((
            format!("GIT_CONFIG_KEY_{i}"),
            format!("url.{address}.{key}"),
        ));
        env.push((format!("GIT_CONFIG_VALUE_{i}"), address.to_owned()));
    }
    env.push((COUNT.to_owned(), n.saturating_add(2).to_string()));
    env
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
    /// Whether GitHub has the head already, with other commits on top.
    ahead: bool,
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
        let way = Way::new(wt.clone(), out.git_env()?, &out.slug)?;
        let until = Instant::now() + LIMIT;
        let from = way.head(until, &branch)?;
        let mut ahead = false;
        if let Some(from) = from.as_deref().filter(|f| *f != head) {
            way.fetch(until, &branch)?;
            // One that holds the head has the push already ([`served`]).
            ahead = land::is_ancestor(&wt, &head, from)?;
            if !ahead && !land::is_ancestor(&wt, from, &head)? {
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
            ahead,
        })
    }

    /// Refuses a branch that is ahead on GitHub: a pull request would open
    /// with commits nobody approved.
    pub(super) fn not_ahead(&self) -> Result<()> {
        if self.ahead {
            exactly(self.to.from.as_deref(), &self.to)
                .map_err(|why| anyhow::anyhow!("{why}: nothing was sent"))?;
        }
        Ok(())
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

/// Refuses unless GitHub has the branch, `at` now, at the very head `to`
/// names; why not.
pub(super) fn exactly(at: Option<&str>, to: &BranchMove) -> std::result::Result<(), String> {
    match at {
        Some(at) if at == to.head => Ok(()),
        Some(at) => Err(format!(
            "{} on GitHub is at {}, not at {}: take in what was pushed there first",
            to.branch,
            short(at),
            short(&to.head)
        )),
        None => Err(format!("{} is not on GitHub", to.branch)),
    }
}

/// The address `origin` leads to, with git's rewrites of addresses: refused
/// unless what is read and every address a push goes to is `slug` on
/// GitHub over HTTPS. Over SSH the key would decide who pushes, not the
/// account, and so would a login in the address or a header git is set to
/// send.
fn goes_to(wt: &Path, env: &land::Env, slug: &str) -> Result<String> {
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
    if let Some(url) = read.lines().chain(push.lines()).find(|u| !theirs(u)) {
        bail!(
            "origin leads to {}, not to https://{GITHUB_HOST}/{slug}: nothing was sent",
            crate::code_host::redact_url(url)
        );
    }
    for url in read.lines().chain(push.lines()) {
        if sends_header(wt, env, url)? {
            bail!(
                "git's setting http.extraHeader for {url} may carry another login: remove it; nothing was sent"
            );
        }
    }
    let to = push.lines().next().context("origin has no address")?;
    Ok(to.to_owned())
}

/// Whether git is set to send a header of its own to `url`. Git itself
/// matches the setting's address, which may hold wildcards.
fn sends_header(wt: &Path, env: &land::Env, url: &str) -> Result<bool> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C")
        .arg(wt)
        .args(["config", "--get-urlmatch", "http.extraheader", url])
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let out = kitchn_core::child::output(&mut cmd, crate::repo::RUN_LIMIT)
        .context("reading git's extra headers")?;
    match out.status.code() {
        // An empty one takes back those before it.
        Some(0) => Ok(!out.stdout.trim_ascii().is_empty()),
        Some(1) => Ok(false),
        _ => bail!(
            "reading git's extra headers: {}",
            String::from_utf8_lossy(&out.stderr).trim()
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
    let way = out.way(change)?;
    let until = Instant::now() + LIMIT;
    let there = match way.head(until, &to.branch)? {
        None => false,
        Some(at) if at == to.head => true,
        Some(at) => {
            way.fetch(until, &to.branch)?;
            land::is_ancestor(&way.wt, &to.head, &at)?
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
    let way = match out.way(change) {
        Ok(way) => way,
        Err(e) => return Sent::Refused(format!("{e:#}")),
    };
    let until = Instant::now() + LIMIT;
    let what = (to.head.as_str(), to.branch.as_str());
    match land::push(&way.wt, &way.env, until, &way.address, what) {
        Pushed::Served => {
            // A push to an address leaves origin's branch here as it was.
            if let Err(e) = way.fetch(Instant::now() + LIMIT, &to.branch) {
                crate::human::warn(&format!(
                    "{} was pushed, but origin/{} here is not up to date: {e:#}",
                    to.branch, to.branch
                ));
            }
            Sent::Done(page(out, to))
        }
        Pushed::Not(why) => Sent::Refused(why),
        Pushed::Unknown(why) => Sent::Unknown(why),
    }
}

/// Whether GitHub has the branch at the very head `to` names, now.
pub(super) fn at_head(out: &Outward<'_>, change: &Change, to: &BranchMove) -> Result<()> {
    let at = out.way(change)?.head(Instant::now() + LIMIT, &to.branch)?;
    exactly(at.as_deref(), to).map_err(|why| anyhow::anyhow!(why))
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
        for key in [
            "http.extraHeader",
            "http.https://github.com/.extraheader",
            "http.https://*.com/.extraheader",
            "http.https://github.com/acme/.extraheader",
        ] {
            git(wt, &["config", key, "Authorization: basic t0ken"]);
            let err = said().err().unwrap_or_default();
            assert!(
                err.contains("may carry another login") && !err.contains("t0ken"),
                "{key}: {err}"
            );
            git(wt, &["config", "--unset", key]);
        }
        git(
            wt,
            &["config", "http.https://example.com/.extraheader", "X: y"],
        );
        assert_eq!(said(), Ok(clean.to_owned()));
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
            ahead: false,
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

    #[test]
    fn git_is_given_the_checked_address_and_rewrites_it_no_more() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let wt = tmp.path();
        git(wt, &["init", "-q"]);
        git(
            wt,
            &["remote", "add", "origin", "git@github.com:acme/shop.git"],
        );
        // As kitchn's own settings do, and as many people have it.
        git(
            wt,
            &[
                "config",
                "url.https://github.com/.insteadOf",
                "git@github.com:",
            ],
        );
        git(
            wt,
            &[
                "config",
                "url.git@github.com:.pushInsteadOf",
                "https://github.com/",
            ],
        );
        let way =
            Way::new(wt.to_owned(), alone(), "acme/shop").unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(way.address, "https://github.com/acme/shop.git");
        // origin led elsewhere since: the address stays.
        git(wt, &["remote", "set-url", "origin", &way.address]);
        let to = |env: &land::Env| {
            land::git(wt, env, &["remote", "get-url", "--push", "origin"]).unwrap_or_default()
        };
        assert_eq!(to(&alone()).trim(), "git@github.com:acme/shop.git");
        assert_eq!(to(&way.env).trim(), way.address);
    }

    #[test]
    fn only_the_very_head_will_do_for_a_pull_request() {
        let to = BranchMove {
            branch: "dana/euro".into(),
            from: None,
            head: "a".repeat(40),
            tree: "b".repeat(40),
        };
        assert_eq!(exactly(Some(&to.head), &to), Ok(()));
        assert!(exactly(None, &to).is_err_and(|e| e == "dana/euro is not on GitHub"));
        assert!(
            exactly(Some(&"c".repeat(40)), &to)
                .is_err_and(|e| e.contains("is at cccccccccccc, not at aaaaaaaaaaaa"))
        );
    }
}
