//! What a push would send: a cook's commits that GitHub does not have yet,
//! read from git locally (no network), for the board's Questions tab.

use std::path::Path;
use std::process::Command;

use kitchn_core::{Role, TaskMeta};

/// A cook's unpushed work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushPreview {
    /// The cook, as people say it: `cook #100`.
    pub who: String,
    /// Its branch.
    pub branch: String,
    /// What the commits are counted from: `origin/<branch>`, or the base
    /// when the branch was never pushed.
    pub against: String,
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

/// What pushing `cook`'s branch would send now.
#[must_use]
pub fn preview(cook: &TaskMeta, who: String) -> Option<PushPreview> {
    let worktree = cook.worktree.as_deref()?;
    let branch = cook.branch.clone()?;
    let remote = format!("origin/{branch}");
    let against = if git(
        worktree,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/{remote}"),
        ],
    )
    .is_some()
    {
        remote
    } else {
        // Never pushed: everything since it left the default branch.
        "origin/HEAD".to_owned()
    };
    let range = format!("{against}..HEAD");
    let commits = parse_log(&git(worktree, &["log", "--format=%h%x09%s", &range])?);
    let files = parse_numstat(&git(worktree, &["diff", "--numstat", &range]).unwrap_or_default());
    Some(PushPreview {
        who,
        branch,
        against,
        pr: cook.pr,
        commits,
        files,
    })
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
