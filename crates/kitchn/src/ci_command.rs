//! `kitchn ci [<pr>] [--wait]`: the checks of the default branch or of one
//! pull request, from the copy every reader shares
//! ([`crate::github_status`]). It asks GitHub only when that copy is a tick
//! old, so any number of agents may look, or wait, for the price of the
//! heartbeat's one query.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use kitchn_core::Home;

use crate::ci::Checks;
use crate::code_host::CodeHost;
use crate::github_status::{self, Freshness, Pull, Reading, Status, TICK_SECS};
use crate::repo::Repo;
use crate::util::{Exit, now_secs};

/// How often a wait looks at the house's copy; GitHub is asked once a tick.
const POLL: Duration = Duration::from_secs(5);

/// The exit code of a wait whose checks failed, or whose pull request was
/// closed unmerged.
const FAILED: u8 = 1;

/// The exit code when the timeout runs out first.
const TIMED_OUT: u8 = 124;

/// `kitchn ci`'s arguments.
#[derive(Debug, Clone, Copy)]
pub struct Args<'a> {
    /// A folder of the repository.
    pub dir: &'a Path,
    /// The pull request; the default branch when none.
    pub pr: Option<u64>,
    /// Wait until its checks end.
    pub wait: bool,
    /// Give up waiting after this many minutes.
    pub timeout_minutes: u64,
}

/// Prints the checks asked for, waiting for their end when told to.
///
/// # Errors
/// When the repository is not on GitHub, nothing was read yet, or the
/// house cannot be read; with `--wait`, [`Exit`] carries how it ended.
pub fn run(args: &Args<'_>) -> Result<()> {
    let repo = Repo::resolve(args.dir)?;
    match &repo.host {
        CodeHost::GitHub { .. } => {}
        CodeHost::GitLab { .. } => bail!("kitchn ci reads GitHub only: use glab ci status here"),
        CodeHost::Azure { .. } => {
            bail!("kitchn ci reads GitHub only: use az pipelines runs list here")
        }
        CodeHost::Local { .. } => bail!("{} has no code host, so no checks", repo.name),
    }
    let home = Home::from_env()?;
    let read = || github_status::read(&home, &repo.host, Freshness::Follower, args.pr);
    match (args.pr, args.wait) {
        (Some(number), true) => wait(&repo, number, args.timeout_minutes, read),
        (pr, _) => show(&repo.slug, pr, &read()?, now_secs()),
    }
}

/// Prints what `reading` holds of `pr`, or of the default branch.
fn show(slug: &str, pr: Option<u64>, reading: &Reading, now: u64) -> Result<()> {
    let text = match (&reading.status, pr) {
        (Some(status), Some(n)) => match status.pulls.get(&n) {
            Some(Some(p)) => Some(pull_text(slug, p, status, now)),
            Some(None) => bail!("{slug} has no pull request #{n}"),
            None => None,
        },
        (Some(status), None) => Some(branch_text(slug, status, now)),
        (None, _) => None,
    };
    if let Some(text) = &text {
        println!("{text}");
    }
    match (&reading.trouble, text) {
        (Some(why), Some(_)) => println!("  {why}"),
        (Some(why), None) => bail!("{}: {why}", subject(slug, pr)),
        (None, Some(_)) => {}
        (None, None) => bail!(
            "{} is not in the last read; the next one, within {} min, asks for it (kitchn ci --wait waits for it)",
            subject(slug, pr),
            TICK_SECS / 60
        ),
    }
    Ok(())
}

fn subject(slug: &str, pr: Option<u64>) -> String {
    pr.map_or_else(|| slug.to_owned(), |n| format!("{slug} #{n}"))
}

/// Checks in words, and one line for each that failed.
fn checks_text(checks: &Checks) -> (String, String) {
    let Checks {
        passed,
        running,
        failed,
    } = checks;
    let counts = if *passed == 0 && *running == 0 && failed.is_empty() {
        "no checks".to_owned()
    } else {
        format!(
            "{passed} passed, {running} running, {} failed",
            failed.len()
        )
    };
    let mut lines = String::new();
    for (name, link) in failed {
        for part in ["\n  failed: ", name, " ", link] {
            lines.push_str(part);
        }
    }
    (counts, lines)
}

/// How long ago `status` was read.
fn age(status: &Status, now: u64) -> String {
    match status.age(now) {
        Some(secs) if secs < 60 => format!("read {secs} s ago"),
        Some(secs) => format!("read {} min ago", secs / 60),
        None => "read at a time still to come: the clock was set back".to_owned(),
    }
}

/// The start of a commit's id.
fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn branch_text(slug: &str, status: &Status, now: u64) -> String {
    let Some(b) = &status.default_branch else {
        return format!("{slug} has no commits yet ({})", age(status, now));
    };
    let (counts, failed) = checks_text(&b.checks);
    format!(
        "{slug} {} at {}: {counts} ({}){failed}",
        b.name,
        short(&b.head),
        age(status, now)
    )
}

fn pull_text(slug: &str, p: &Pull, status: &Status, now: u64) -> String {
    let c = &p.change;
    let (counts, failed) = checks_text(&checks_of(p));
    let word = |w: &str| w.to_lowercase().replace('_', " ");
    let mut about = vec![word(&c.state)];
    if !c.review.is_empty() {
        about.push(word(&c.review));
    }
    if c.is_open() {
        about.push(match c.mergeable.as_str() {
            "MERGEABLE" => "no conflicts".to_owned(),
            "CONFLICTING" => "conflicts with its base".to_owned(),
            _ => "conflicts not known yet".to_owned(),
        });
    }
    format!(
        "{slug} #{} at {}: {counts} ({})\n  {}: {}{failed}",
        c.number,
        short(&c.head),
        age(status, now),
        c.title,
        about.join(", ")
    )
}

fn checks_of(p: &Pull) -> Checks {
    Checks {
        passed: p.change.passed,
        running: p.change.running,
        failed: p.change.failed.clone(),
    }
}

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// Every check passed, the pull request was merged, or it has none.
    Passed,
    /// A check failed, or it was closed unmerged.
    Failed,
}

/// The commit a read without checks was at, and when it was read.
type Unchecked = Option<(String, u64)>;

/// Whether the copy settles the wait for `number` at `now`; `None` while
/// it does not. An old copy, one GitHub was asked to renew and did not, or
/// one of another head than the one pushed (`superseded`), settles nothing. A commit without checks does only
/// when a later read finds none either: GitHub lists them some seconds
/// after the push. `unchecked` remembers the first.
fn settled(
    reading: &Reading,
    number: u64,
    now: u64,
    superseded: impl Fn(&Pull) -> bool,
    unchecked: &mut Unchecked,
) -> Result<Option<End>> {
    let (Some(status), None) = (&reading.status, &reading.trouble) else {
        return Ok(None);
    };
    let fresh = status
        .age(now)
        .is_some_and(|age| age < Freshness::Follower.max_age());
    let p = match status.pulls.get(&number) {
        _ if !fresh => return Ok(None),
        Some(Some(p)) => p,
        Some(None) => bail!("there is no pull request #{number}"),
        None => return Ok(None),
    };
    match p.change.state.as_str() {
        "MERGED" => return Ok(Some(End::Passed)),
        "CLOSED" => return Ok(Some(End::Failed)),
        _ => {}
    }
    if superseded(p) {
        return Ok(None);
    }
    let checks = checks_of(p);
    if !checks.failed.is_empty() {
        return Ok(Some(End::Failed));
    }
    if checks.running > 0 {
        return Ok(None);
    }
    if checks.passed > 0 {
        return Ok(Some(End::Passed));
    }
    match unchecked {
        Some((head, at)) if *head == p.change.head => {
            Ok((*at != status.read_at).then_some(End::Passed))
        }
        Some(_) | None => {
            *unchecked = Some((p.change.head.clone(), status.read_at));
            Ok(None)
        }
    }
}

/// The head this clone knows `origin` to have on `p`'s branch, when it is
/// not the one GitHub's answer has: after a push, forced or not, until a
/// read has it.
fn other_head(repo: &Repo, p: &Pull) -> Option<String> {
    if p.fork {
        return None;
    }
    crate::heartbeat::pushed_head(&repo.root, &p.branch).filter(|pushed| *pushed != p.change.head)
}

/// Looks at the shared copy until `number`'s checks end or `minutes` pass.
fn wait(repo: &Repo, number: u64, minutes: u64, read: impl Fn() -> Result<Reading>) -> Result<()> {
    let limit = Duration::from_secs(minutes.saturating_mul(60));
    let began = Instant::now();
    let mut unchecked = None;
    let mut said = None;
    let mut told = false;
    loop {
        let reading = read()?;
        let now = now_secs();
        let end = settled(
            &reading,
            number,
            now,
            |p| other_head(repo, p).is_some(),
            &mut unchecked,
        )?;
        if let Some(end) = end {
            show(&repo.slug, Some(number), &reading, now)?;
            return match end {
                End::Passed => Ok(()),
                End::Failed => Err(Exit(FAILED).into()),
            };
        }
        let behind = reading
            .status
            .as_ref()
            .and_then(|s| s.pull(number))
            .and_then(|p| Some((p, other_head(repo, p)?)));
        if let Some((p, pushed)) = behind.filter(|_| !told) {
            told = true;
            crate::human::warn(&format!(
                "origin/{} is at {} here and at {} in the last read: waiting for a read that agrees (git fetch if someone else pushed)",
                p.branch,
                short(&pushed),
                short(&p.change.head)
            ));
        }
        // Once each time it starts, not at every look.
        let trouble = reading.trouble.is_some();
        if let Some(why) = reading.trouble.as_ref().filter(|_| said != Some(true)) {
            crate::human::warn(&format!("{why}; still waiting"));
        }
        said = Some(trouble);
        let spent = began.elapsed();
        if spent >= limit {
            // What is known then, which may be nothing.
            if let Err(e) = show(&repo.slug, Some(number), &reading, now) {
                println!("{e:#}");
            }
            println!("  not settled after {minutes} min");
            return Err(Exit(TIMED_OUT).into());
        }
        std::thread::sleep(POLL.min(limit.saturating_sub(spent)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use crate::github_status::Branch;

    const NOW: u64 = 1_797_948_000;

    fn ok<T>(r: Result<T>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn pull(state: &str, passed: usize, running: usize, failed: &[&str]) -> Pull {
        Pull {
            activity: crate::github_status::Activity::default(),
            change: crate::code_host::Change {
                number: 11,
                title: "Prices in euros".into(),
                url: "https://x/pull/11".into(),
                state: state.into(),
                review: "CHANGES_REQUESTED".into(),
                mergeable: "MERGEABLE".into(),
                size: (1, 1, 1),
                passed,
                running,
                failed: failed
                    .iter()
                    .map(|n| ((*n).to_owned(), format!("https://x/{n}")))
                    .collect(),
                reviews: Vec::new(),
                head: "abcdef0123".into(),
                checked_at: String::new(),
            },
            branch: "ana/price".into(),
            fork: false,
            base: "main".into(),
            files: Vec::new(),
            updated_at: None,
        }
    }

    fn reading(read_at: u64, p: Option<Pull>) -> Reading {
        Reading {
            status: Some(Status {
                read_at,
                pulls: BTreeMap::from([(11, p)]),
                ..Status::default()
            }),
            trouble: None,
        }
    }

    fn end(r: &Reading) -> Option<End> {
        ok(settled(r, 11, NOW, |_| false, &mut None))
    }

    #[test]
    fn a_wait_ends_with_the_checks() {
        let at = |p| end(&reading(NOW - 10, Some(p)));
        assert_eq!(at(pull("OPEN", 3, 0, &[])), Some(End::Passed));
        assert_eq!(at(pull("OPEN", 3, 1, &[])), None);
        // One red check is an answer, whatever still runs.
        assert_eq!(at(pull("draft", 3, 1, &["test"])), Some(End::Failed));
        assert_eq!(at(pull("MERGED", 0, 1, &[])), Some(End::Passed));
        assert_eq!(at(pull("CLOSED", 3, 0, &[])), Some(End::Failed));
    }

    #[test]
    fn an_old_copy_or_one_from_before_the_push_settles_nothing() {
        let green = || Some(pull("OPEN", 3, 0, &[]));
        assert_eq!(end(&reading(NOW - TICK_SECS, green())), None);
        assert_eq!(end(&reading(NOW + 1, green())), None, "the clock went back");
        let fresh = reading(NOW - 10, green());
        assert_eq!(ok(settled(&fresh, 11, NOW, |_| true, &mut None)), None);
        let troubled = Reading {
            trouble: Some("no network".into()),
            ..fresh.clone()
        };
        assert_eq!(end(&troubled), None, "GitHub did not renew it");
        assert_eq!(end(&Reading::default()), None);
        assert_eq!(ok(settled(&fresh, 12, NOW, |_| false, &mut None)), None);
        let none = settled(&reading(NOW, None), 11, NOW, |_| false, &mut None);
        assert!(none.is_err(), "no such pull request");
    }

    #[test]
    fn no_checks_is_believed_the_second_time_it_is_read() {
        let mut seen = None;
        let mut at = |read_at, head: &str| {
            let mut p = pull("OPEN", 0, 0, &[]);
            p.change.head = head.into();
            let r = reading(read_at, Some(p));
            ok(settled(&r, 11, NOW, |_| false, &mut seen))
        };
        assert_eq!(at(NOW - 200, "one"), None);
        assert_eq!(at(NOW - 200, "one"), None, "the same read again");
        assert_eq!(at(NOW - 100, "two"), None, "another commit");
        assert_eq!(at(NOW - 5, "two"), Some(End::Passed));
    }

    #[test]
    fn any_other_pushed_head_makes_the_copy_stale_forced_or_not() {
        let tmp = ok(tempfile::tempdir().map_err(Into::into));
        let git = |args: &[&str]| {
            let id = [
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ];
            let all = [&id[..], args].concat();
            ok(crate::repo::run("git", &all, Some(tmp.path())))
                .trim()
                .to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        let commit = |what: &str| {
            git(&["commit", "-q", "--allow-empty", "-m", what]);
            git(&["rev-parse", "HEAD"])
        };
        let base = commit("base");
        let old = commit("old");
        git(&["reset", "-q", "--hard", &base]);
        let forced = commit("forced");
        let origin = "refs/remotes/origin/ana/price";
        git(&["update-ref", origin, &forced]);
        let repo = Repo {
            root: tmp.path().to_path_buf(),
            name: "shop".into(),
            project: "shop".into(),
            slug: "acme/shop".into(),
            host: CodeHost::Local {
                name: "shop".into(),
            },
        };
        let stale = |head: &str, fork| {
            let mut p = pull("OPEN", 3, 0, &[]);
            p.change.head = head.into();
            p.fork = fork;
            other_head(&repo, &p)
        };
        assert_eq!(stale(&old, false), Some(forced.clone()), "a forced push");
        assert_eq!(stale(&base, false), Some(forced.clone()), "a plain push");
        assert_eq!(stale(&forced, false), None, "read since");
        assert_eq!(stale(&old, true), None, "a fork's branch is not origin's");
        git(&["update-ref", "-d", origin]);
        assert_eq!(stale(&old, false), None, "never pushed from here");
    }

    #[test]
    fn a_pull_request_reads_in_a_few_lines() {
        let r = reading(NOW - 130, Some(pull("OPEN", 3, 1, &["test"])));
        let status = r.status.unwrap_or_default();
        let p = status.pull(11).unwrap_or_else(|| unreachable!("#11"));
        assert_eq!(
            pull_text("acme/shop", p, &status, NOW),
            "acme/shop #11 at abcdef0: 3 passed, 1 running, 1 failed (read 2 min ago)\n  \
             Prices in euros: open, changes requested, no conflicts\n  failed: test https://x/test"
        );
    }

    #[test]
    fn the_default_branch_reads_in_one() {
        let mut status = Status {
            read_at: NOW - 5,
            ..Status::default()
        };
        assert_eq!(
            branch_text("acme/shop", &status, NOW),
            "acme/shop has no commits yet (read 5 s ago)"
        );
        status.default_branch = Some(Branch {
            name: "main".into(),
            head: "d00d".into(),
            checks: Checks::default(),
        });
        assert_eq!(
            branch_text("acme/shop", &status, NOW),
            "acme/shop main at d00d: no checks (read 5 s ago)"
        );
    }

    #[test]
    fn what_was_not_read_is_said_not_guessed() {
        let e = |r: &Reading, pr| {
            show("acme/shop", pr, r, NOW).map_or_else(|e| e.to_string(), |()| String::new())
        };
        let r = reading(NOW, None);
        assert_eq!(e(&r, Some(11)), "acme/shop has no pull request #11");
        assert!(e(&r, Some(12)).contains("acme/shop #12 is not in the last read"));
        let paused = Reading {
            status: None,
            trouble: Some("paused".into()),
        };
        assert_eq!(e(&paused, None), "acme/shop: paused");
    }
}
