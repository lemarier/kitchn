//! Whether a cook's pull or merge request holds the cook's work, and
//! whether a branch takes work only through one.
//!
//! A pull request's head is often not the cook's own commit: the sous-chef
//! folds the fixups before the push, and a squash merge leaves neither on
//! the target. So heads are compared by their files (their git trees), not
//! by their commits. A head that was rebased, or that the target was merged
//! into, has the target's files too: it holds the work when it contains the
//! cook's commit, or when that work moved onto its base gives its files.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use kitchn_core::{Home, TaskMeta};
use serde::Deserialize;

use crate::change_head::{ChangeState, CommitSha};
use crate::code_host::CodeHost;
use crate::github_status::{self, Freshness, Status};

/// The longest one git command here may take, a fetch included.
const GIT_LIMIT: Duration = Duration::from_secs(60);

/// The longest reason a line gives, in characters.
const REASON_CHARS: usize = 200;

/// `why`, a program's own words, as one line safe to type into a tab: no
/// control characters, no secrets, cut to [`REASON_CHARS`].
#[must_use]
pub fn reason(why: &str) -> String {
    let words = why.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain: String = words.chars().filter(|c| !c.is_control()).collect();
    crate::board_detail::clip(&kitchn_core::redact(&plain), REASON_CHARS)
}

/// Whether a change request's head holds a commit's work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Files {
    /// All of it: the same files, the commit itself in its history, or the
    /// same change on another base.
    Same,
    /// Not all of it, as far as git can tell.
    Differ,
}

/// Origin's branch tips as it lists them now (full ref name, commit), their
/// objects fetched; empty when the caller did not ask it.
pub type Tips = [(String, String)];

/// Where a change request stands against a commit of its cook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    /// Its number.
    pub number: u64,
    /// Open, merged or closed.
    pub state: ChangeState,
    /// The commit it is at.
    pub head: String,
    /// Whether that commit holds the cook's work.
    pub files: Files,
}

/// Runs git in `wt`: its exit code and output.
fn git_code(wt: &Path, args: &[&str]) -> Result<(Option<i32>, String)> {
    let out = kitchn_core::child::output(
        Command::new("git")
            .arg("-C")
            .arg(wt)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0"),
        GIT_LIMIT,
    )
    .with_context(|| format!("running git {}", args.first().copied().unwrap_or_default()))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok((out.status.code(), text))
}

/// What git printed in `wt`; `None` when it failed.
fn git(wt: &Path, args: &[&str]) -> Result<Option<String>> {
    let (code, text) = git_code(wt, args)?;
    Ok((code == Some(0)).then_some(text))
}

/// The tree of commit `sha`, when `wt`'s repository has it.
fn tree_of(wt: &Path, sha: &str) -> Result<Option<String>> {
    git(
        wt,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{sha}^{{tree}}"),
        ],
    )
}

/// Whether commit `theirs` has commit `head` in its history.
fn contains(wt: &Path, theirs: &str, head: &str) -> Result<bool> {
    match git_code(wt, &["merge-base", "--is-ancestor", head, theirs])?.0 {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        code => bail!("git merge-base exited with {code:?}"),
    }
}

/// Whether `head`'s own change since it left origin's `base`, moved to where
/// `theirs` left it, gives exactly the files `tree` of `theirs`. A conflict
/// means it does not. `target` is `base`'s tip, a commit or a ref: an older
/// one can only make a rebased head differ.
fn same_change(
    wt: &Path,
    base: &str,
    target: &str,
    theirs: &str,
    tree: &str,
    head: &str,
) -> Result<Files> {
    let left = |commit: &str| {
        git(wt, &["merge-base", target, commit])?
            .with_context(|| format!("git finds no commit it shares with origin/{base}"))
    };
    let onto = left(theirs)?;
    if onto == theirs {
        // The target has the head itself, by a merge commit: what the change
        // was is no longer the difference between the two.
        return Ok(Files::Differ);
    }
    let from = format!("--merge-base={}", left(head)?);
    let (code, moved) = git_code(
        wt,
        &[
            "merge-tree",
            "--write-tree",
            "--no-messages",
            &from,
            &onto,
            head,
        ],
    )?;
    match code {
        Some(0) if moved == tree => Ok(Files::Same),
        Some(0 | 1) => Ok(Files::Differ),
        code => bail!("git merge-tree exited with {code:?}"),
    }
}

/// Whether a change request's head `theirs`, into origin's `base`, holds the
/// work of commit `head` in `wt`. A head the repository lacks is fetched as
/// `from`, with no ref written. `base` is where `tips` has it, else where it
/// was last fetched.
fn compare(
    theirs: &CommitSha,
    from: &str,
    base: &str,
    tips: &Tips,
    wt: &Path,
    head: &str,
) -> Result<Files> {
    let theirs = theirs.as_str();
    if theirs == head {
        return Ok(Files::Same);
    }
    let ours = tree_of(wt, head)?.with_context(|| format!("git has no commit {head}"))?;
    let mut tree = tree_of(wt, theirs)?;
    if tree.is_none() {
        // An empty refmap: a source branch moves no tracking ref either.
        git(
            wt,
            &[
                "fetch",
                "-q",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-recurse-submodules",
                "--refmap=",
                "origin",
                from,
            ],
        )?;
        tree = tree_of(wt, theirs)?;
    }
    let tree = tree.with_context(|| format!("origin did not give its head {theirs}"))?;
    if tree == ours || contains(wt, theirs, head)? {
        return Ok(Files::Same);
    }
    let name = format!("refs/heads/{base}");
    let target = tips.iter().find(|(tip, _)| *tip == name).map_or_else(
        || format!("refs/remotes/origin/{base}"),
        |(_, sha)| sha.clone(),
    );
    same_change(wt, base, &target, theirs, &tree, head)
}

/// The copy of `host`'s repository every reader shares, a minute old at
/// most; `None` when it is not on GitHub or GitHub gave no such copy.
#[must_use]
pub fn shared(home: &Home, host: &CodeHost) -> Option<Status> {
    let reading = github_status::read(home, host, Freshness::Asked, None).ok()?;
    reading.status.filter(|_| reading.trouble.is_none())
}

/// Where pull request `number` stands as `copy` has it; `None` when the copy
/// does not say.
fn in_copy(copy: &Status, number: u64, tips: &Tips, wt: &Path, head: &str) -> Option<Standing> {
    let pull = copy.pull(number)?;
    let change = &pull.change;
    let theirs = CommitSha::new(&change.head).ok()?;
    Some(Standing {
        number,
        state: ChangeState::of_github(&change.state).ok()?,
        files: compare(
            &theirs,
            &format!("refs/pull/{number}/head"),
            &pull.base,
            tips,
            wt,
            head,
        )
        .ok()?,
        head: theirs.as_str().to_owned(),
    })
}

/// [`standing`], taken from `copy` when what it says `settles` the matter.
/// A copy can be older than the last push or merge, so the code host is
/// asked about anything else.
///
/// # Errors
/// As [`standing`].
pub fn standing_from(
    copy: Option<&Status>,
    settles: impl FnOnce(&Standing) -> bool,
    host: &CodeHost,
    number: u64,
    tips: &Tips,
    wt: &Path,
    head: &str,
) -> Result<Standing> {
    match copy.and_then(|c| in_copy(c, number, tips, wt, head)) {
        Some(s) if settles(&s) => Ok(s),
        Some(_) | None => standing(host, number, tips, wt, head),
    }
}

/// Where change request `number` stands against commit `head` in `wt`.
///
/// # Errors
/// When the code host does not answer, its head cannot be had, or git cannot
/// compare the two.
pub fn standing(
    host: &CodeHost,
    number: u64,
    tips: &Tips,
    wt: &Path,
    head: &str,
) -> Result<Standing> {
    let change = host.change_head(number)?;
    let from = host.change_ref(&change)?;
    let files = compare(&change.head, &from, &change.base_branch, tips, wt, head)?;
    Ok(Standing {
        number,
        state: change.state,
        head: change.head.as_str().to_owned(),
        files,
    })
}

/// Where `cook`'s change request `number` stands against its branch, from
/// this tick's `copy` when it has it.
///
/// # Errors
/// As [`standing`], or when its branch cannot be read.
pub fn of_cook(
    home: &Home,
    cook: &TaskMeta,
    number: u64,
    copy: Option<&Status>,
) -> Result<Standing> {
    let wt = cook.worktree.as_deref().context("it has no worktree")?;
    let head = crate::pipeline::branch_head(wt, cook.branch.as_deref())
        .context("its branch names no commit")?;
    let host = crate::ci::host_for(home, cook);
    standing_from(copy, |_| true, &host, number, &[], wt, &head)
}

/// The change request of `cook`: the one its record names, else the latest
/// of its branch, from `copy` when that has one.
#[must_use]
pub fn number_of(copy: Option<&Status>, host: &CodeHost, cook: &TaskMeta) -> Option<u64> {
    cook.pr.or_else(|| {
        let branch = cook.branch.as_deref()?;
        copy.and_then(|c| c.by_branch.get(branch).copied().flatten())
            .or_else(|| host.change_for_branch(branch, true))
    })
}

/// A branch's protection and rules: a classic rule and a ruleset each can
/// ask for a pull request.
const RULES_QUERY: &str = "query($o:String!,$n:String!,$r:String!){repository(owner:$o,name:$n){ref(qualifiedName:$r){branchProtectionRule{requiresApprovingReviews} rules(first:100){nodes{type}}}}}";

#[derive(Deserialize)]
struct RulesAnswer {
    data: RulesData,
}

#[derive(Deserialize)]
struct RulesData {
    repository: RulesRepository,
}

#[derive(Deserialize)]
struct RulesRepository {
    #[serde(rename = "ref")]
    branch: Option<RulesRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulesRef {
    branch_protection_rule: Option<ClassicRule>,
    rules: Option<RuleNodes>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClassicRule {
    requires_approving_reviews: bool,
}

#[derive(Deserialize)]
struct RuleNodes {
    nodes: Vec<RuleNode>,
}

#[derive(Deserialize)]
struct RuleNode {
    #[serde(rename = "type")]
    kind: String,
}

/// Whether a [`RULES_QUERY`] answer asks for a pull request; `None` when
/// GitHub has no such branch.
fn asks_for_change(json: &str) -> serde_json::Result<Option<bool>> {
    let answer: RulesAnswer = serde_json::from_str(json)?;
    Ok(answer.data.repository.branch.map(|b| {
        b.branch_protection_rule
            .is_some_and(|r| r.requires_approving_reviews)
            || b.rules
                .is_some_and(|r| r.nodes.iter().any(|n| n.kind == "PULL_REQUEST"))
    }))
}

/// Whether `branch` takes work only through a change request, as its code
/// host's rules say. A repository with no code host has none.
///
/// # Errors
/// When the rules cannot be read: GitHub does not answer, or the host is
/// one whose rules kitchn does not read.
pub fn only_by_change(host: &CodeHost, branch: &str) -> Result<bool> {
    match host {
        CodeHost::Local { .. } => Ok(false),
        CodeHost::GitLab { .. } | CodeHost::Azure(_) => {
            bail!("kitchn does not read {}'s branch rules", host.kind())
        }
        CodeHost::GitHub { slug, .. } => {
            let (owner, name) = slug
                .split_once('/')
                .with_context(|| format!("{slug:?} is no owner/name"))?;
            let json = host.gh_api(&[
                "graphql",
                "-f",
                &format!("query={RULES_QUERY}"),
                "-f",
                &format!("o={owner}"),
                "-f",
                &format!("n={name}"),
                "-f",
                &format!("r=refs/heads/{branch}"),
            ])?;
            asks_for_change(&json)
                .context("reading GitHub's branch rules")?
                .with_context(|| format!("GitHub has no branch {branch}"))
        }
    }
}

/// A GitHub stand-in for tests that need a pull request.
#[cfg(test)]
pub mod fake {
    use super::{ChangeState, CodeHost, Path};

    /// `acme/app` on GitHub through a `gh` in `dir` whose `pr view` shows
    /// #12 in `state` at `head`, whose `pr list` finds #12, and whose
    /// GraphQL answer is `rules`. Any other call fails.
    pub fn github(dir: &Path, state: ChangeState, head: &str, rules: &str) -> CodeHost {
        let gh = dir.join("fake-gh");
        let state = state.to_string().to_uppercase();
        crate::test_exe::write(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n\
                 'pr view 12 '*) echo '{{\"number\":12,\"title\":\"t\",\"body\":\"\",\"url\":\"https://github.com/acme/app/pull/12\",\"state\":\"{state}\",\"headRefOid\":\"{head}\",\"headRefName\":\"cook\",\"baseRefName\":\"main\"}}' ;;\n\
                 'pr list '*) echo 12 ;;\n\
                 'api '*graphql*) echo '{rules}' ;;\n\
                 *) echo \"no answer: $*\" >&2; exit 1 ;;\nesac\n"
            ),
        );
        CodeHost::GitHub {
            slug: "acme/app".into(),
            gh: gh.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let mut all = vec![
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "commit.gpgsign=false",
        ];
        all.extend_from_slice(args);
        crate::repo::run("git", &all, Some(dir))
            .unwrap_or_else(|e| unreachable!("git {args:?}: {e:#}"))
            .trim()
            .to_owned()
    }

    fn commit(dir: &Path, file: &str, text: &str) -> String {
        std::fs::write(dir.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
        sh(dir, &["add", file]);
        sh(dir, &["commit", "-qm", file]);
        sh(dir, &["rev-parse", "HEAD"])
    }

    /// The cook's checkout with two commits, and the same files folded into
    /// one commit that only origin has, at `refs/pull/12/head`.
    fn folded(dir: &Path) -> (std::path::PathBuf, String, String) {
        let bare = dir.join("origin.git");
        let wt = dir.join("wt");
        sh(dir, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        sh(dir, &["init", "-q", "-b", "main", "wt"]);
        commit(&wt, "a.txt", "a");
        let url = bare.display().to_string();
        sh(&wt, &["remote", "add", "origin", &url]);
        sh(&wt, &["push", "-q", "origin", "main"]);
        sh(dir, &["clone", "-q", &url, "sous"]);
        commit(&wt, "b.txt", "draft");
        let head = commit(&wt, "b.txt", "final");
        let sous = dir.join("sous");
        let fold = commit(&sous, "b.txt", "final");
        sh(&sous, &["push", "-q", "origin", "HEAD:refs/pull/12/head"]);
        (wt, head, fold)
    }

    #[test]
    fn a_reason_is_one_short_line_without_control_characters() {
        assert_eq!(
            reason("HTTP 502:\n  \u{1b}[31mno\u{7} answer\r\n"),
            "HTTP 502: [31mno answer"
        );
        assert_eq!(reason(""), "");
        assert!(reason(&"x".repeat(500)).chars().count() <= REASON_CHARS + 1);
    }

    #[test]
    fn a_folded_head_only_origin_has_holds_the_work_and_moves_no_ref() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (wt, head, fold) = folded(tmp.path());
        let refs = sh(&wt, &["for-each-ref"]);
        let host = fake::github(tmp.path(), ChangeState::Merged, &fold, "");
        let seen = standing(&host, 12, &[], &wt, &head).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(
            seen,
            Standing {
                number: 12,
                state: ChangeState::Merged,
                head: fold,
                files: Files::Same
            }
        );
        assert_eq!(sh(&wt, &["for-each-ref"]), refs);
    }

    #[test]
    fn work_past_the_change_differs_and_an_unknown_head_is_an_error() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (wt, head, fold) = folded(tmp.path());
        let more = commit(&wt, "c.txt", "more");
        let host = fake::github(tmp.path(), ChangeState::Open, &fold, "");
        let files = |head: &str| standing(&host, 12, &[], &wt, head).ok().map(|s| s.files);
        assert_eq!(files(&more), Some(Files::Differ));
        assert_eq!(files(&head), Some(Files::Same));
        assert_eq!(files(&"0".repeat(40)), None);
        // A head origin does not have either.
        let host = fake::github(tmp.path(), ChangeState::Open, &"1".repeat(40), "");
        let why =
            standing(&host, 12, &[], &wt, &head).map_or_else(|e| e.to_string(), |_| String::new());
        assert!(
            why.starts_with("origin did not give its head 1111"),
            "{why}"
        );
        assert!(
            standing(&host, 13, &[], &wt, &head).is_err(),
            "no such change"
        );
    }

    /// [`folded`], then main moved on by `file` holding `text`, which the
    /// cook's checkout fetched, and #12's head is the fold rebased onto it,
    /// its `b.txt` holding `ours`. Returns the checkout, its head and #12's.
    fn rebased(
        dir: &Path,
        file: &str,
        text: &str,
        ours: &str,
    ) -> (std::path::PathBuf, String, String) {
        let (wt, head, _) = folded(dir);
        let sous = dir.join("sous");
        sh(&sous, &["reset", "-q", "--hard", "origin/main"]);
        commit(&sous, file, text);
        sh(&sous, &["push", "-q", "origin", "HEAD:main"]);
        let theirs = commit(&sous, "b.txt", ours);
        sh(&sous, &["push", "-qf", "origin", "HEAD:refs/pull/12/head"]);
        sh(&wt, &["fetch", "-q", "origin"]);
        (wt, head, theirs)
    }

    /// How #12, merged at `theirs`, compares with `head`.
    fn files_at(dir: &Path, wt: &Path, theirs: &str, head: &str) -> Result<Files> {
        let host = fake::github(dir, ChangeState::Merged, theirs, "");
        standing(&host, 12, &[], wt, head).map(|s| s.files)
    }

    #[test]
    fn a_rebased_head_holds_the_work_until_the_cook_goes_on() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (wt, head, theirs) = rebased(tmp.path(), "m.txt", "main's", "final");
        let files = |head: &str| files_at(tmp.path(), &wt, &theirs, head).ok();
        assert_eq!(files(&head), Some(Files::Same));
        let spaced = commit(&wt, "b.txt", "  final");
        assert_eq!(files(&spaced), Some(Files::Differ), "only an indent");
        sh(&wt, &["rm", "-q", "b.txt"]);
        sh(&wt, &["commit", "-qm", "undo"]);
        let undone = sh(&wt, &["rev-parse", "HEAD"]);
        assert_eq!(files(&undone), Some(Files::Differ), "its work undone");
    }

    #[test]
    fn a_rebase_that_changed_the_work_differs() {
        // Main took the same new file with other words: a conflict.
        for (file, text) in [("b.txt", "main's"), ("m.txt", "main's")] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let (wt, head, theirs) = rebased(tmp.path(), file, text, "resolved");
            assert_eq!(
                files_at(tmp.path(), &wt, &theirs, &head).ok(),
                Some(Files::Differ),
                "{file}"
            );
        }
    }

    #[test]
    fn a_rebased_head_is_not_compared_without_its_target() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (wt, head, theirs) = rebased(tmp.path(), "m.txt", "main's", "final");
        sh(&wt, &["update-ref", "-d", "refs/remotes/origin/main"]);
        let why = files_at(tmp.path(), &wt, &theirs, &head)
            .map_or_else(|e| e.to_string(), |f| format!("{f:?}"));
        assert!(why.contains("origin/main"), "{why}");
    }

    #[test]
    fn a_head_main_was_merged_into_holds_the_work_it_contains() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (wt, head, _) = rebased(tmp.path(), "m.txt", "main's", "final");
        let sous = tmp.path().join("sous");
        sh(&wt, &["push", "-q", "origin", "HEAD:refs/heads/cook"]);
        sh(&sous, &["fetch", "-q", "origin"]);
        sh(&sous, &["reset", "-q", "--hard", "origin/cook"]);
        sh(&sous, &["merge", "-q", "--no-edit", "origin/main"]);
        sh(&sous, &["push", "-qf", "origin", "HEAD:refs/pull/12/head"]);
        let theirs = sh(&sous, &["rev-parse", "HEAD"]);
        let files = |head: &str| files_at(tmp.path(), &wt, &theirs, head).ok();
        assert_eq!(files(&head), Some(Files::Same));
        let more = commit(&wt, "c.txt", "more");
        assert_eq!(files(&more), Some(Files::Differ));
    }

    #[test]
    fn work_undone_after_a_merge_commit_took_the_change_differs() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (wt, _, theirs) = rebased(tmp.path(), "m.txt", "main's", "final");
        // The target holds the head itself, so its fork from it is itself.
        sh(
            &tmp.path().join("sous"),
            &["push", "-q", "origin", "HEAD:main"],
        );
        sh(&wt, &["fetch", "-q", "origin"]);
        sh(&wt, &["rm", "-q", "b.txt"]);
        sh(&wt, &["commit", "-qm", "undo"]);
        let undone = sh(&wt, &["rev-parse", "HEAD"]);
        assert_eq!(
            files_at(tmp.path(), &wt, &theirs, &undone).ok(),
            Some(Files::Differ)
        );
    }

    /// A copy in which #12 is in `state` at `head`.
    fn copy_of(state: &str, head: &str) -> Status {
        let pull: github_status::Pull = serde_json::from_value(serde_json::json!({
            "change": {"number": 12, "title": "t", "url": "", "state": state, "review": "",
                "mergeable": "UNKNOWN", "size": [0, 0, 0], "passed": 0, "running": 0,
                "failed": [], "reviews": [], "head": head},
            "branch": "cook", "fork": false
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        Status {
            pulls: [(12, Some(pull))].into(),
            ..Status::default()
        }
    }

    #[test]
    fn the_shared_copy_answers_when_it_settles_it_else_the_host_is_asked() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (wt, head, fold) = folded(tmp.path());
        // Asked, GitHub says merged at the fold.
        let host = fake::github(tmp.path(), ChangeState::Merged, &fold, "");
        let base = sh(&wt, &["rev-parse", "main~1"]);
        let same = |s: &Standing| s.files == Files::Same;
        let at = |copy: Option<&Status>| {
            standing_from(copy, same, &host, 12, &[], &wt, &head)
                .map_or_else(|e| unreachable!("{e:#}"), |s| (s.state, s.files))
        };
        let asked = (ChangeState::Merged, Files::Same);
        // The copy holds the work, its head fetched: a draft counts as open.
        assert_eq!(
            at(Some(&copy_of("draft", &fold))),
            (ChangeState::Open, Files::Same)
        );
        assert_eq!(at(Some(&copy_of("OPEN", &base))), asked, "pushed since");
        assert_eq!(at(Some(&copy_of("OPEN", ""))), asked, "no head");
        assert_eq!(at(Some(&copy_of("NEW", &fold))), asked, "unknown state");
        assert_eq!(at(Some(&Status::default())), asked, "not in the copy");
        assert_eq!(at(None), asked);
    }

    #[test]
    fn the_cooks_change_is_the_recorded_one_else_its_branchs() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let host = fake::github(tmp.path(), ChangeState::Open, "", "");
        let mut cook: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-1", "role": "cook", "repo": "acme/app", "root": "/r",
            "agent": "claude", "branch": "cook", "pr": 7
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(number_of(None, &host, &cook), Some(7));
        cook.pr = None;
        let copy = Status {
            by_branch: [("cook".to_owned(), Some(9))].into(),
            ..Status::default()
        };
        assert_eq!(number_of(Some(&copy), &host, &cook), Some(9));
        let none = Status {
            by_branch: [("cook".to_owned(), None)].into(),
            ..Status::default()
        };
        assert_eq!(
            number_of(Some(&none), &host, &cook),
            Some(12),
            "opened since"
        );
        assert_eq!(number_of(None, &host, &cook), Some(12));
        cook.branch = None;
        assert_eq!(number_of(None, &host, &cook), None);
    }

    fn rules(classic: &str, kinds: &str) -> String {
        format!(
            "{{\"data\":{{\"repository\":{{\"ref\":{{\"branchProtectionRule\":{classic},\"rules\":{{\"nodes\":[{kinds}]}}}}}}}}}}"
        )
    }

    #[test]
    fn a_classic_rule_or_a_ruleset_asks_for_a_pull_request() {
        let read = |json: &str| asks_for_change(json).ok();
        let off = "{\"requiresApprovingReviews\":false}";
        let on = "{\"requiresApprovingReviews\":true}";
        assert_eq!(read(&rules(on, "")), Some(Some(true)));
        assert_eq!(
            read(&rules("null", "{\"type\":\"PULL_REQUEST\"}")),
            Some(Some(true))
        );
        assert_eq!(
            read(&rules(off, "{\"type\":\"DELETION\"}")),
            Some(Some(false))
        );
        assert_eq!(read(&rules("null", "")), Some(Some(false)));
        assert_eq!(
            read("{\"data\":{\"repository\":{\"ref\":null}}}"),
            Some(None)
        );
        assert_eq!(read("{\"errors\":[]}"), None);
    }

    #[test]
    fn rules_that_cannot_be_read_are_an_error_never_a_no() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let ask = |answer: &str| {
            only_by_change(
                &fake::github(tmp.path(), ChangeState::Open, "", answer),
                "main",
            )
        };
        assert_eq!(ask(&rules("null", "")).ok(), Some(false));
        assert!(ask("nonsense").is_err());
        assert!(ask("{\"data\":{\"repository\":{\"ref\":null}}}").is_err());
        let gitlab = CodeHost::GitLab {
            host: "gitlab.com".into(),
            path: "acme/app".into(),
        };
        assert!(only_by_change(&gitlab, "main").is_err());
        let local = CodeHost::Local { name: "app".into() };
        assert_eq!(only_by_change(&local, "main").ok(), Some(false));
    }
}
