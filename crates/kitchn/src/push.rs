//! What a push would send: a cook's commits that GitHub does not have yet,
//! read from git locally (no network), for the board's Questions tab.

use std::path::Path;
use std::process::Command;

use kitchn_core::{Role, TaskMeta};

/// Where a cook's branch stands with its remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upstream {
    /// It has an upstream: its commits not there are unpushed.
    Pushed,
    /// The repository has a remote; the branch was never pushed.
    NeverPushed,
    /// The repository has no `origin` remote to push to.
    NoRemote,
}

/// A cook's unpushed work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushPreview {
    /// The cook, as people say it: `cook #100`.
    pub who: String,
    /// Its branch.
    pub branch: String,
    /// What its changes are shown against: its upstream, or its base when
    /// it has none.
    pub against: String,
    /// Where the branch stands with its remote.
    pub upstream: Upstream,
    /// Its pull request, if any.
    pub pr: Option<u64>,
    /// Unpushed commits, newest first: (short hash, subject).
    pub commits: Vec<(String, String)>,
    /// Files they change: (path, lines added, lines removed).
    pub files: Vec<(String, u64, u64)>,
}

fn git(worktree: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `git log --format=%h%x09%s` lines as (hash, subject).
fn parse_log(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(h, s)| (h.to_owned(), s.to_owned()))
        .collect()
}

/// `git diff --numstat` lines as (path, added, removed); binary files count 0.
fn parse_numstat(text: &str) -> Vec<(String, u64, u64)> {
    text.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            let add = parts.next()?.parse().unwrap_or(0);
            let del = parts.next()?.parse().unwrap_or(0);
            Some((parts.next()?.to_owned(), add, del))
        })
        .collect()
}

/// Commit types a subject may start with.
const TYPES: &[&str] = &[
    "feat", "fix", "docs", "test", "refactor", "perf", "build", "ci", "chore", "style", "revert",
];

/// Whether a commit subject is a Conventional Commit: `type(scope)!: subject`,
/// the subject lowercase-led, at most 72 characters in all, no final period.
#[must_use]
pub fn conventional(subject: &str) -> bool {
    let Some((head, rest)) = subject.split_once(": ") else {
        return false;
    };
    let head = head.strip_suffix('!').unwrap_or(head);
    let kind = match head.split_once('(') {
        Some((kind, scope)) => match scope.strip_suffix(')') {
            Some(s) if !s.is_empty() && !s.contains(['(', ')', ' ']) => kind,
            _ => return false,
        },
        None => head,
    };
    TYPES.contains(&kind)
        && subject.chars().count() <= 72
        && !rest.ends_with('.')
        && rest
            .chars()
            .next()
            .is_some_and(|c| !c.is_uppercase() && !c.is_whitespace())
}

/// The cook a question is about: its own (a cook asked), the one named with
/// `--about`, else the first `#N` in the text that is a cook's issue or pull
/// request.
#[must_use]
pub fn subject<'a>(
    asker: &str,
    about: Option<&str>,
    text: &str,
    open: &'a [TaskMeta],
) -> Option<&'a TaskMeta> {
    let cooks = || open.iter().filter(|m| m.role == Role::Cook);
    if let Some(m) = cooks().find(|m| m.id.as_str() == asker) {
        return Some(m);
    }
    if let Some(about) = about {
        return cooks().find(|m| m.id.as_str() == about);
    }
    text.split(|c: char| !(c == '#' || c.is_ascii_digit()))
        .filter_map(|w| w.strip_prefix('#')?.parse::<u64>().ok())
        .find_map(|n| cooks().find(|m| m.issue == Some(n) || m.pr == Some(n)))
}

/// What pushing `cook`'s branch would send now: the commits on the branch
/// it names (whatever its worktree has checked out) that are neither on its
/// upstream (when it has one) nor on its base. `None` when git cannot read
/// the branch, or it has neither to count against ([`remote_absent`] tells
/// the second apart).
#[must_use]
pub fn preview(cook: &TaskMeta, who: String) -> Option<PushPreview> {
    let worktree = cook.worktree.as_deref()?;
    let branch = cook.branch.clone()?;
    let resolves = |rev: &str| {
        git(
            worktree,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{rev}^{{commit}}"),
            ],
        )
        .is_some()
    };
    let has_origin = git(worktree, &["remote", "get-url", "origin"]).is_some();
    let tracked = git(
        worktree,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            &format!("{branch}@{{upstream}}"),
        ],
    )
    .map(|u| u.trim().to_owned())
    .filter(|u| !u.is_empty());
    let pushed = tracked.or_else(|| {
        let remote = format!("origin/{branch}");
        (has_origin && resolves(&format!("refs/remotes/{remote}"))).then_some(remote)
    });
    // The task's base; only an older record without one counts from the
    // remote's default branch. A recorded base that no longer resolves is
    // unreadable, not a reason to count against another.
    let base = match cook.extra_str("base") {
        Some(b) if resolves(&b) => Some(b),
        Some(_) => return None,
        None => (has_origin && resolves("origin/HEAD")).then(|| "origin/HEAD".to_owned()),
    };
    let upstream = match (&pushed, has_origin) {
        (Some(_), _) => Upstream::Pushed,
        (None, true) => Upstream::NeverPushed,
        (None, false) => Upstream::NoRemote,
    };
    let tip = format!("refs/heads/{branch}");
    if !resolves(&tip) {
        return None;
    }
    let against = pushed.clone().or_else(|| base.clone())?;
    let mut log = vec!["log", "--format=%h%x09%s", tip.as_str(), "--not"];
    log.extend(pushed.iter().chain(base.iter()).map(String::as_str));
    let commits = parse_log(&git(worktree, &log)?);
    let files = parse_numstat(
        &git(
            worktree,
            &["diff", "--numstat", &format!("{against}...{tip}")],
        )
        .unwrap_or_default(),
    );
    Some(PushPreview {
        who,
        branch,
        against,
        upstream,
        pr: cook.pr,
        commits,
        files,
    })
}

/// A cook's whole work on its branch, pushed or not.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BranchWork {
    /// Its commits past its base, newest first: (short hash, subject).
    pub commits: Vec<(String, String)>,
    /// The files they change: (path, lines added, lines removed).
    pub files: Vec<(String, u64, u64)>,
}

impl BranchWork {
    /// Lines added, lines removed and files changed, in all.
    #[must_use]
    pub fn size(&self) -> (u64, u64, usize) {
        self.files
            .iter()
            .fold((0, 0, self.files.len()), |(a, d, n), f| {
                (a.saturating_add(f.1), d.saturating_add(f.2), n)
            })
    }
}

/// `cook`'s [`BranchWork`]. `None` when git cannot read the branch or its
/// base (an older record without a base counts from the remote's default
/// branch).
#[must_use]
pub fn branch_work(cook: &TaskMeta) -> Option<BranchWork> {
    let worktree = cook.worktree.as_deref()?;
    let branch = cook.branch.as_deref()?;
    let base = cook
        .extra_str("base")
        .unwrap_or_else(|| "origin/HEAD".to_owned());
    let tip = format!("refs/heads/{branch}");
    let range = format!("{base}..{tip}");
    let commits = parse_log(&git(worktree, &["log", "--format=%h%x09%s", &range])?);
    let files = parse_numstat(&git(
        worktree,
        &["diff", "--numstat", &format!("{base}...{tip}")],
    )?);
    Some(BranchWork { commits, files })
}

/// Whether [`preview`] counted nothing only because there is nothing to
/// count against: `cook`'s branch reads, its repository has no remote at
/// all, and its record names no base.
#[must_use]
pub fn remote_absent(cook: &TaskMeta) -> bool {
    let (Some(worktree), Some(branch)) = (cook.worktree.as_deref(), cook.branch.as_deref()) else {
        return false;
    };
    cook.extra_str("base").is_none()
        && git(
            worktree,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_some()
        && git(worktree, &["remote"]).is_some_and(|r| r.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conventional_subjects_pass() {
        assert!(conventional("feat: name every reader"));
        assert!(conventional("fix(programme): refuse a shorter minimum"));
        assert!(conventional("refactor!: drop the old profile"));
    }

    #[test]
    fn other_subjects_fail() {
        assert!(!conventional(
            "The Guide names every reader of a proposal (R-GA-01, #107)"
        ));
        assert!(!conventional("feature: add it"));
        assert!(!conventional("fix: Capitalised"));
        assert!(!conventional("fix: ends with a period."));
        assert!(!conventional("fix(): empty scope"));
        assert!(!conventional(&format!("fix: {}", "a".repeat(70))));
        assert!(!conventional(""));
    }

    #[test]
    fn git_output_is_read() {
        assert_eq!(
            parse_log("51e6a3b5\tfix the close heading\nabc\tsecond: with tab\tinside\n"),
            [
                ("51e6a3b5".to_owned(), "fix the close heading".to_owned()),
                ("abc".to_owned(), "second: with tab\tinside".to_owned())
            ]
        );
        assert_eq!(
            parse_numstat("3\t1\tdesign/a.html\n-\t-\tlogo.png\n"),
            [
                ("design/a.html".to_owned(), 3, 1),
                ("logo.png".to_owned(), 0, 0)
            ]
        );
        assert!(parse_log("").is_empty() && parse_numstat("").is_empty());
    }

    fn cook(id: &str, issue: u64, pr: Option<u64>) -> TaskMeta {
        let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": id, "role": "cook", "repo": "x/eu", "root": "/r", "agent": "claude"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        m.issue = Some(issue);
        m.pr = pr;
        m
    }

    /// Runs git in `dir`, as a test author.
    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit(dir: &Path, n: usize) {
        for i in 0..n {
            sh(
                dir,
                &[
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    &format!("fix: step {i}"),
                ],
            );
        }
    }

    /// A repository with one commit on main, and a cook on `branch` in it
    /// whose base is `base`.
    fn repo_cook(dir: &Path, base: Option<&str>) -> TaskMeta {
        std::fs::create_dir_all(dir).unwrap_or_else(|e| unreachable!("{e}"));
        sh(dir, &["init", "-q"]);
        commit(dir, 1);
        let mut m = cook("r-i1", 1, None);
        m.worktree = Some(dir.to_path_buf());
        m.branch = Some("feat".into());
        if let Some(b) = base {
            m.extra.insert("base".into(), b.into());
        }
        m
    }

    fn counted(m: &TaskMeta) -> Option<(usize, Upstream)> {
        preview(m, String::new()).map(|p| (p.commits.len(), p.upstream))
    }

    #[test]
    fn without_origin_the_branch_counts_against_its_base_and_says_no_remote() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let m = repo_cook(tmp.path(), Some("main"));
        sh(tmp.path(), &["switch", "-q", "-c", "feat"]);
        commit(tmp.path(), 2);
        assert_eq!(counted(&m), Some((2, Upstream::NoRemote)));
        // With a base, a count is there: absent says nothing more.
        assert!(!remote_absent(&m));
        // A recorded base that no longer resolves is unreadable.
        let mut lost = m.clone();
        lost.extra.insert("base".into(), "gone".into());
        assert_eq!(counted(&lost), None);
        assert!(!remote_absent(&lost));
        // No remote and no base: nothing to count against, but readable.
        let mut bare = m.clone();
        bare.extra.remove("base");
        assert_eq!(counted(&bare), None);
        assert!(remote_absent(&bare));
        // Counted on the branch the task names, not what is checked out.
        sh(tmp.path(), &["switch", "-q", "main"]);
        assert_eq!(counted(&m), Some((2, Upstream::NoRemote)));
        let mut other = m.clone();
        other.branch = Some("no-such-branch".into());
        assert_eq!(counted(&other), None);
        other.extra.remove("base");
        assert!(!remote_absent(&other), "a missing branch is not no remote");
        let mut gone = m;
        gone.worktree = Some(tmp.path().join("missing"));
        assert_eq!(counted(&gone), None);
        assert!(!remote_absent(&gone));
    }

    #[test]
    fn branch_work_counts_every_commit_past_the_base_pushed_or_not() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let m = repo_cook(tmp.path(), Some("main"));
        sh(tmp.path(), &["switch", "-q", "-c", "feat"]);
        // No commit yet: nothing, and no files.
        assert_eq!(branch_work(&m), Some(BranchWork::default()));
        std::fs::write(tmp.path().join("a.txt"), "one\ntwo\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        sh(tmp.path(), &["add", "a.txt"]);
        sh(tmp.path(), &["commit", "-q", "-m", "feat: add a"]);
        commit(tmp.path(), 1);
        let work = branch_work(&m).unwrap_or_else(|| unreachable!("readable"));
        assert_eq!(work.size(), (2, 0, 1));
        let BranchWork { commits, files } = work;
        assert_eq!(
            commits.iter().map(|c| c.1.as_str()).collect::<Vec<_>>(),
            ["fix: step 0", "feat: add a"]
        );
        assert_eq!(files, [("a.txt".to_owned(), 2, 0)]);
        // An unreadable base or branch reads as nothing known.
        let mut lost = m.clone();
        lost.extra.insert("base".into(), "gone".into());
        assert_eq!(branch_work(&lost), None);
        let mut other = m;
        other.branch = None;
        assert_eq!(branch_work(&other), None);
    }

    #[test]
    fn a_never_pushed_branch_counts_only_its_own_commits_past_its_base() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (origin, work) = (tmp.path().join("origin.git"), tmp.path().join("w"));
        let m = repo_cook(&work, Some("origin/stack"));
        sh(
            tmp.path(),
            &["init", "-q", "--bare", &origin.display().to_string()],
        );
        sh(
            &work,
            &["remote", "add", "origin", &origin.display().to_string()],
        );
        sh(&work, &["push", "-q", "origin", "main"]);
        sh(&work, &["remote", "set-head", "origin", "main"]);
        // The base branch has commits main does not; the cook none.
        sh(&work, &["switch", "-q", "-c", "stack"]);
        commit(&work, 5);
        sh(&work, &["push", "-q", "origin", "stack"]);
        sh(&work, &["switch", "-q", "-c", "feat"]);
        assert_eq!(counted(&m), Some((0, Upstream::NeverPushed)));
        commit(&work, 2);
        assert_eq!(counted(&m), Some((2, Upstream::NeverPushed)));
        assert!(!remote_absent(&m));
    }

    #[test]
    fn a_pushed_branch_counts_what_its_upstream_lacks() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (origin, work) = (tmp.path().join("origin.git"), tmp.path().join("w"));
        let m = repo_cook(&work, Some("main"));
        sh(
            tmp.path(),
            &["init", "-q", "--bare", &origin.display().to_string()],
        );
        sh(
            &work,
            &["remote", "add", "origin", &origin.display().to_string()],
        );
        sh(&work, &["switch", "-q", "-c", "feat"]);
        commit(&work, 2);
        sh(&work, &["push", "-q", "-u", "origin", "feat"]);
        assert_eq!(counted(&m), Some((0, Upstream::Pushed)));
        commit(&work, 1);
        let p = preview(&m, String::new()).unwrap_or_else(|| unreachable!());
        assert_eq!((p.commits.len(), p.against.as_str()), (1, "origin/feat"));
    }

    #[test]
    fn a_question_finds_its_cook() {
        let open = [cook("eu-i100", 100, Some(115)), cook("eu-i102", 102, None)];
        let id = |m: Option<&TaskMeta>| m.map(|m| m.id.to_string());
        assert_eq!(
            id(subject("eu-i102", None, "Push it?", &open)).as_deref(),
            Some("eu-i102")
        );
        assert_eq!(
            id(subject("eu-sous", Some("eu-i100"), "Push it?", &open)).as_deref(),
            Some("eu-i100")
        );
        assert_eq!(
            id(subject(
                "eu-sous",
                None,
                "Push the fix for PR #115 (#100)?",
                &open
            ))
            .as_deref(),
            Some("eu-i100")
        );
        assert_eq!(id(subject("eu-sous", None, "Restart #75?", &open)), None);
    }
}
