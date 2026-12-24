//! The head a second read starts from when its caller names it
//! (`kitchn expedite <n> --since <sha>`): a change reviewed elsewhere has no
//! record here to take it from.

use anyhow::{Context, Result, bail};

use serde::Deserialize;

use crate::change_head::{ChangeHead, CommitPrefix, CommitSha};
use crate::code_host::CodeHost;
use crate::fix::Nodes;
use crate::repo::Repo;

/// An earlier head of a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Since {
    /// The commit.
    pub head: CommitSha,
    /// Its merge base with what the change is reviewed against now: where
    /// its own commits began, for a branch rewritten since.
    pub base: String,
}

/// The commit `given` names in the checkout, if it has one. A branch or tag
/// whose name is hex digits is not it: git would take that first.
fn find(repo: &Repo, given: &CommitPrefix) -> Option<CommitSha> {
    let spec = format!("{given}^{{commit}}");
    let found = repo
        .git(&["rev-parse", "--verify", "--quiet", &spec])
        .ok()?;
    CommitSha::new(&found)
        .ok()
        .filter(|sha| sha.as_str().starts_with(given.as_str()))
}

/// The earlier head `given` names, fetched from `origin` when the checkout
/// lacks it: a branch rewritten since leaves it on no branch. `base` is what
/// `change` is reviewed against.
///
/// # Errors
/// When there is no such commit, it is the head under review, it is in the
/// base already, or it shares no history with the change. Whether the change
/// ever had it is [`prove`]'s to say.
pub fn resolve(
    repo: &Repo,
    change: &ChangeHead,
    base: &str,
    given: &CommitPrefix,
) -> Result<Since> {
    let number = change.number;
    let head = match find(repo, given) {
        Some(head) => head,
        None if given.is_full() => {
            repo.git(&["fetch", "-q", "origin", given.as_str()])
                .with_context(|| format!("--since {given}: neither here nor on origin"))?;
            find(repo, given).with_context(|| format!("--since {given} is not a commit"))?
        }
        None => bail!(
            "--since {given} names no single commit here: give its full id, so kitchn can fetch it"
        ),
    };
    if head == change.head {
        bail!("#{number} is still at {given}: nothing changed since");
    }
    let shared = repo
        .git(&["merge-base", head.as_str(), base])
        .with_context(|| format!("--since {given} shares no history with #{number}"))?
        .trim()
        .to_owned();
    if shared == head.as_str() {
        bail!(
            "--since {given} is in #{number}'s base already, so it is no earlier head of it: leave --since out to review it whole"
        );
    }
    Ok(Since { head, base: shared })
}

/// The most of a change's past heads fetched to look for a commit under them.
const LOOKED_UNDER: usize = 20;

/// Proves that `change` has had the commit `head`: it is on the branch now,
/// or was, by the past heads the code host keeps (one of them, or under one).
///
/// # Errors
/// When there is no proof, or the code host cannot be asked.
pub fn prove(repo: &Repo, change: &ChangeHead, head: &CommitSha) -> Result<()> {
    if under(repo, head, &change.head) {
        return Ok(());
    }
    let number = change.number;
    let past = past_heads(&repo.host, number).with_context(|| {
        format!(
            "--since {}: not on #{number}'s branch now, and its past heads did not read, so kitchn cannot prove it was one; nothing started",
            head.short()
        )
    })?;
    if past.contains(head)
        || past.iter().take(LOOKED_UNDER).any(|p| {
            // One the code host dropped proves nothing: the next may.
            let here = repo.git_ok(&["cat-file", "-e", &format!("{p}^{{commit}}")])
                || repo.git_ok(&["fetch", "-q", "origin", p.as_str()]);
            here && under(repo, head, p)
        })
    {
        return Ok(());
    }
    bail!(
        "--since {}: kitchn finds no proof that #{number} ever had this commit (not on its branch, nor under a past head its code host lists); nothing started",
        head.short()
    )
}

/// Whether `commit` is `tip` or under it.
fn under(repo: &Repo, commit: &CommitSha, tip: &CommitSha) -> bool {
    repo.git_ok(&["merge-base", "--is-ancestor", commit.as_str(), tip.as_str()])
}

/// The commits a change's code host says it was at, newest first: on GitHub
/// those a force push replaced and those reviews were made at, on GitLab
/// each version's head.
fn past_heads(host: &CodeHost, number: u64) -> Result<Vec<CommitSha>> {
    match host {
        CodeHost::GitHub { slug, .. } => {
            let (o, n) = slug.split_once('/').context("odd repository name")?;
            from_github(&host.gh_api(&[
                "graphql",
                "-f",
                &format!("o={o}"),
                "-f",
                &format!("n={n}"),
                "-F",
                &format!("p={number}"),
                "-f",
                &format!("query={GITHUB_HISTORY}"),
            ])?)
        }
        CodeHost::GitLab { .. } => {
            from_gitlab(host.gitlab_api(&format!("merge_requests/{number}/versions?per_page=100"))?)
        }
        CodeHost::Azure(_) => bail!("kitchn does not read past heads on Azure DevOps"),
        CodeHost::Local { .. } => bail!("this repository has no code host"),
    }
}

const GITHUB_HISTORY: &str = "query($o:String!,$n:String!,$p:Int!){repository(owner:$o,name:$n){pullRequest(number:$p){
        timelineItems(last:100,itemTypes:[HEAD_REF_FORCE_PUSHED_EVENT]){nodes{... on HeadRefForcePushedEvent{beforeCommit{oid}}}}
        reviews(last:100){nodes{commit{oid}}}}}}";

#[derive(Deserialize)]
struct Answer {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    repository: Repository,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    pull_request: History,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct History {
    timeline_items: Nodes<ForcePush>,
    reviews: Nodes<Reviewed>,
}

/// A commit GitHub dropped is null.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForcePush {
    before_commit: Option<Oid>,
}

#[derive(Deserialize)]
struct Reviewed {
    commit: Option<Oid>,
}

#[derive(Deserialize)]
struct Oid {
    oid: String,
}

fn from_github(json: &str) -> Result<Vec<CommitSha>> {
    let answer: Answer =
        serde_json::from_str(json).context("reading the pull request's history")?;
    let h = answer.data.repository.pull_request;
    let pushed = h.timeline_items.nodes.into_iter().rev();
    let reviewed = h.reviews.nodes.into_iter().rev();
    pushed
        .filter_map(|p| p.before_commit)
        .chain(reviewed.filter_map(|r| r.commit))
        .map(|c| CommitSha::new(&c.oid))
        .collect()
}

#[derive(Deserialize)]
struct Version {
    head_commit_sha: String,
}

fn from_gitlab(json: serde_json::Value) -> Result<Vec<CommitSha>> {
    let versions: Vec<Version> =
        serde_json::from_value(json).context("reading the merge request's versions")?;
    versions
        .iter()
        .map(|v| CommitSha::new(&v.head_commit_sha))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_head::ChangeState;
    use std::path::Path;

    fn git(dir: &Path, args: &[&str]) -> String {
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
            .unwrap_or_else(|e| unreachable!("{e}"))
            .trim()
            .to_owned()
    }

    /// An empty commit named `name` on what is checked out.
    fn commit(dir: &Path, name: &str) -> String {
        git(dir, &["commit", "-q", "--allow-empty", "-m", name]);
        git(dir, &["rev-parse", "HEAD"])
    }

    fn prefix(s: &str) -> CommitPrefix {
        s.parse().unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn repo(root: &Path) -> Repo {
        Repo {
            root: root.to_path_buf(),
            name: "app".into(),
            project: "app".into(),
            slug: "acme/app".into(),
            host: CodeHost::from_repo("acme/app", "gh".into()),
        }
    }

    fn at(head: &str) -> ChangeHead {
        ChangeHead {
            number: 12,
            title: String::new(),
            body: String::new(),
            url: String::new(),
            state: ChangeState::Open,
            head: CommitSha::new(head).unwrap_or_else(|e| unreachable!("{e}")),
            head_branch: "b".into(),
            base_branch: "main".into(),
        }
    }

    fn why(r: Result<Since>) -> String {
        r.err().map(|e| format!("{e:#}")).unwrap_or_default()
    }

    #[test]
    fn an_earlier_head_is_found_by_its_digits_with_where_it_began() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        let base = commit(d, "base");
        let first = commit(d, "first");
        let second = commit(d, "second");
        let got = resolve(
            &repo(d),
            &at(&second),
            &base,
            &prefix(first.get(..9).unwrap_or_default()),
        )
        .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!((got.head.as_str(), got.base), (first.as_str(), base));
    }

    #[test]
    fn a_commit_that_is_no_earlier_head_is_refused() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        let old = commit(d, "old");
        let base = commit(d, "base");
        let head = commit(d, "head");
        let r = repo(d);
        let refused = |s: &str| why(resolve(&r, &at(&head), &base, &prefix(s)));
        assert!(refused(&head).contains("nothing changed since"));
        assert!(refused(&base).contains("in #12's base already"));
        assert!(refused(&old).contains("in #12's base already"));
        assert!(refused("0123456").contains("give its full id"));
        // Not here, and there is no origin to ask.
        assert!(refused(&"0".repeat(40)).contains("neither here nor on origin"));
        // A branch named like a commit is not one.
        git(d, &["branch", "abcdef0", &base]);
        assert!(refused("abcdef0").contains("names no single commit"));
        git(d, &["checkout", "-q", "--orphan", "other"]);
        let other = commit(d, "other");
        assert!(refused(&other).contains("shares no history"));
    }

    #[test]
    fn a_change_s_history_names_its_past_heads_newest_first() {
        let sha = |c: &str| c.repeat(40);
        let json = serde_json::json!({"data": {"repository": {"pullRequest": {
            "timelineItems": {"nodes": [
                {"beforeCommit": {"oid": sha("a")}}, {"beforeCommit": null},
                {"beforeCommit": {"oid": sha("b")}}]},
            "reviews": {"nodes": [{"commit": {"oid": sha("c")}}, {"commit": null}]}}}}});
        let text = |r: Result<Vec<CommitSha>>| -> Vec<String> {
            r.unwrap_or_else(|e| unreachable!("{e:#}"))
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        assert_eq!(
            text(from_github(&json.to_string())),
            [sha("b"), sha("a"), sha("c")]
        );
        assert!(from_github(r#"{"data":{"repository":null}}"#).is_err());
        let versions = serde_json::json!([{"head_commit_sha": sha("d")}]);
        assert_eq!(text(from_gitlab(versions)), [sha("d")]);
        assert!(from_gitlab(serde_json::json!({"message": "404"})).is_err());
    }

    #[test]
    fn a_head_only_origin_has_is_fetched_by_its_full_id() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let origin = tmp.path().join("origin");
        std::fs::create_dir(&origin).unwrap_or_else(|e| unreachable!("{e}"));
        git(&origin, &["init", "-q", "-b", "main"]);
        let base = commit(&origin, "base");
        let here = tmp.path().join("here");
        git(
            tmp.path(),
            &["clone", "-q", &origin.display().to_string(), "here"],
        );
        // Pushed, then rewritten: on no branch of origin's.
        let gone = commit(&origin, "gone");
        git(&origin, &["reset", "-q", "--hard", &base]);
        let head = commit(&here, "head");
        let r = repo(&here);
        let short = prefix(gone.get(..8).unwrap_or_default());
        assert!(why(resolve(&r, &at(&head), &base, &short)).contains("full id"));
        let got = resolve(&r, &at(&head), &base, &prefix(&gone))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!((got.head.as_str(), got.base), (gone.as_str(), base));
    }
}
