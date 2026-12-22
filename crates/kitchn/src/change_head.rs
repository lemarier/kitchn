//! A pull or merge request's text and exact head, whatever the code host:
//! what a review needs to check out the right commit and read its intent.

use std::fmt;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// A full commit id: 40 (SHA-1) or 64 (SHA-256) lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSha(String);

impl CommitSha {
    /// Checks the id.
    ///
    /// # Errors
    /// When it is not 40 or 64 hex digits.
    pub fn new(s: &str) -> Result<Self> {
        let s = s.trim().to_ascii_lowercase();
        if matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Self(s))
        } else {
            bail!("not a full commit id: {s:?}")
        }
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Its first seven digits, as task ids and messages show it.
    #[must_use]
    pub fn short(&self) -> &str {
        self.0.get(..7).unwrap_or(&self.0)
    }
}

impl fmt::Display for CommitSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A commit as a person gives it: 7 to 64 hex digits, never a branch, a tag
/// or an option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitPrefix(String);

impl CommitPrefix {
    /// The digits as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether these are a full commit id.
    #[must_use]
    pub fn is_full(&self) -> bool {
        CommitSha::new(&self.0).is_ok()
    }
}

impl std::str::FromStr for CommitPrefix {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let s = s.trim().to_ascii_lowercase();
        if (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Self(s))
        } else {
            bail!("not a commit id: {s:?} (give 7 or more of its hex digits)")
        }
    }
}

impl fmt::Display for CommitPrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// Whether a change request is still open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeState {
    /// Open (a draft counts).
    Open,
    /// Merged.
    Merged,
    /// Closed or abandoned without merging.
    Closed,
}

impl ChangeState {
    /// GitHub's word for it; "draft" is kitchn's own for an open draft
    /// ([`crate::code_host::Change::state`]).
    ///
    /// # Errors
    /// When it is none kitchn knows.
    pub fn of_github(word: &str) -> Result<Self> {
        match word {
            "OPEN" | "draft" => Ok(Self::Open),
            "MERGED" => Ok(Self::Merged),
            "CLOSED" => Ok(Self::Closed),
            other => bail!("unknown pull request state {other:?}"),
        }
    }
}

impl fmt::Display for ChangeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Open => "open",
            Self::Merged => "merged",
            Self::Closed => "closed",
        })
    }
}

/// A change request's text and exact head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeHead {
    /// Its number (GitLab: its iid; Azure DevOps: its id).
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Its description.
    pub body: String,
    /// Its page.
    pub url: String,
    /// Open, merged or closed.
    pub state: ChangeState,
    /// The commit it is at.
    pub head: CommitSha,
    /// The branch it comes from.
    pub head_branch: String,
    /// The branch it goes into.
    pub base_branch: String,
}

/// The fields `gh pr view --json` must be asked for.
pub const GITHUB_FIELDS: &str = "number,title,body,url,state,headRefOid,headRefName,baseRefName";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitHubView {
    number: u64,
    title: String,
    #[serde(default)]
    body: String,
    url: String,
    state: String,
    head_ref_oid: String,
    head_ref_name: String,
    base_ref_name: String,
}

/// A `gh pr view --json GITHUB_FIELDS` answer.
///
/// # Errors
/// When it is not that JSON, or names an unknown state or a bad commit.
pub fn from_github(json: &str) -> Result<ChangeHead> {
    let v: GitHubView = serde_json::from_str(json).context("reading the pull request")?;
    let state = ChangeState::of_github(&v.state)?;
    Ok(ChangeHead {
        number: v.number,
        title: v.title,
        body: v.body,
        url: v.url,
        state,
        head: CommitSha::new(&v.head_ref_oid)?,
        head_branch: v.head_ref_name,
        base_branch: v.base_ref_name,
    })
}

#[derive(Deserialize)]
struct GitLabView {
    iid: u64,
    title: String,
    #[serde(default)]
    description: Option<String>,
    web_url: String,
    state: String,
    sha: String,
    source_branch: String,
    target_branch: String,
}

/// A GitLab `merge_requests/<iid>` answer.
///
/// # Errors
/// When it is not that JSON, or names an unknown state or a bad commit.
pub fn from_gitlab(json: &serde_json::Value) -> Result<ChangeHead> {
    let v = GitLabView::deserialize(json).context("reading the merge request")?;
    let state = match v.state.as_str() {
        "opened" => ChangeState::Open,
        "merged" => ChangeState::Merged,
        "closed" | "locked" => ChangeState::Closed,
        other => bail!("unknown merge request state {other:?}"),
    };
    Ok(ChangeHead {
        number: v.iid,
        title: v.title,
        body: v.description.unwrap_or_default(),
        url: v.web_url,
        state,
        head: CommitSha::new(&v.sha)?,
        head_branch: v.source_branch,
        base_branch: v.target_branch,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AzureView {
    pull_request_id: u64,
    title: String,
    #[serde(default)]
    description: Option<String>,
    status: String,
    source_ref_name: String,
    target_ref_name: String,
    last_merge_source_commit: AzureCommit,
    repository: AzureRepository,
    #[serde(default)]
    fork_source: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AzureCommit {
    commit_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AzureRepository {
    name: String,
    project: AzureProject,
    #[serde(default)]
    web_url: Option<String>,
}

#[derive(Deserialize)]
struct AzureProject {
    name: String,
}

/// An `az repos pr show` answer, for a pull request into `repo` (`az` finds
/// pull requests by id across the whole organization).
///
/// # Errors
/// When it is not that JSON, belongs to another repository, or names an
/// unknown status or a bad commit.
pub fn from_azure(json: &serde_json::Value, repo: &crate::azure::AzureRepo) -> Result<ChangeHead> {
    let v = AzureView::deserialize(json).context("reading the pull request")?;
    if !v.repository.name.eq_ignore_ascii_case(&repo.repo)
        || !v
            .repository
            .project
            .name
            .eq_ignore_ascii_case(&repo.project)
    {
        bail!(
            "pull request {} belongs to {}/{}, not {}/{}",
            v.pull_request_id,
            v.repository.project.name,
            v.repository.name,
            repo.project,
            repo.repo
        );
    }
    // Its head lives in the fork, which origin's branch of the same name does
    // not prove: refuse rather than review a commit nobody can verify.
    if v.fork_source.as_ref().is_some_and(|f| !f.is_null()) {
        bail!(
            "pull request {} comes from a fork; kitchn reviews only pull requests from this repository's own branches",
            v.pull_request_id
        );
    }
    let state = match v.status.as_str() {
        "active" => ChangeState::Open,
        "completed" => ChangeState::Merged,
        "abandoned" => ChangeState::Closed,
        other => bail!("unknown pull request status {other:?}"),
    };
    let branch = |r: &str| r.strip_prefix("refs/heads/").unwrap_or(r).to_owned();
    let page = v.repository.web_url.unwrap_or_else(|| {
        format!(
            "{}/_git/{}",
            repo.project_url(),
            v.repository.name.replace(' ', "%20")
        )
    });
    let url = format!("{page}/pullrequest/{}", v.pull_request_id);
    Ok(ChangeHead {
        number: v.pull_request_id,
        title: v.title,
        body: v.description.unwrap_or_default(),
        url,
        state,
        head: CommitSha::new(&v.last_merge_source_commit.commit_id)?,
        head_branch: branch(&v.source_ref_name),
        base_branch: branch(&v.target_ref_name),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn commit_ids_are_checked() {
        let sha = CommitSha::new(&SHA.to_uppercase()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((sha.as_str(), sha.short()), (SHA, "0123456"));
        assert!(CommitSha::new(&"a".repeat(64)).is_ok());
        for bad in ["", "0123456", "z123456789abcdef0123456789abcdef01234567"] {
            assert!(CommitSha::new(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn a_given_commit_is_seven_or_more_hex_digits() {
        let read = |s: &str| s.parse::<CommitPrefix>();
        assert_eq!(
            read("ABCDEF0").ok().as_ref().map(CommitPrefix::as_str),
            Some("abcdef0")
        );
        assert!(read("abcdef0").is_ok_and(|p| !p.is_full()));
        assert!(read(SHA).is_ok_and(|p| p.is_full()));
        for bad in ["", "abcdef", "main", "--upload-pack=x", &"a".repeat(65)] {
            assert!(read(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn a_github_pull_request_reads() {
        let json = format!(
            r#"{{"number":12,"title":"fix: export page","body":"Closes #3","url":"https://github.com/acme/app/pull/12",
               "state":"OPEN","headRefOid":"{SHA}","headRefName":"ana/export","baseRefName":"main"}}"#
        );
        let c = from_github(&json).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (c.number, c.state, c.head.short(), c.head_branch.as_str()),
            (12, ChangeState::Open, "0123456", "ana/export")
        );
        assert_eq!(
            (c.base_branch.as_str(), c.body.as_str()),
            ("main", "Closes #3")
        );
    }

    #[test]
    fn a_github_pull_request_without_body_or_head_is_handled() {
        let json = format!(
            r#"{{"number":1,"title":"t","url":"u","state":"MERGED","headRefOid":"{SHA}","headRefName":"h","baseRefName":"b"}}"#
        );
        let c = from_github(&json).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((c.state, c.body.as_str()), (ChangeState::Merged, ""));
        let no_head = r#"{"number":1,"title":"t","url":"u","state":"OPEN","headRefOid":"","headRefName":"h","baseRefName":"b"}"#;
        assert!(from_github(no_head).is_err());
        let odd = json.replace("MERGED", "QUEUED");
        assert!(from_github(&odd).is_err());
        assert!(from_github("[]").is_err());
    }

    #[test]
    fn a_gitlab_merge_request_reads() {
        let mr = json!({
            "iid": 7, "title": "feat: drafts", "description": null, "state": "opened",
            "web_url": "https://git.example.org/team/app/-/merge_requests/7",
            "sha": SHA, "source_branch": "bo/drafts", "target_branch": "develop"
        });
        let c = from_gitlab(&mr).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (c.number, c.state, c.body.as_str(), c.base_branch.as_str()),
            (7, ChangeState::Open, "", "develop")
        );
        let mut locked = mr.clone();
        locked["state"] = json!("locked");
        assert_eq!(
            from_gitlab(&locked).map(|c| c.state).ok(),
            Some(ChangeState::Closed)
        );
        let mut bad = mr;
        bad["sha"] = json!(null);
        assert!(from_gitlab(&bad).is_err());
    }

    #[test]
    fn an_azure_pull_request_reads() {
        let pr = json!({
            "pullRequestId": 12, "title": "fix: totals", "description": "Why.", "status": "active",
            "sourceRefName": "refs/heads/ana/totals", "targetRefName": "refs/heads/main",
            "lastMergeSourceCommit": {"commitId": SHA},
            "repository": {"name": "shop-api", "project": {"name": "Shop"},
                           "webUrl": "https://dev.azure.com/acme/Shop/_git/shop-api"}
        });
        let c = from_azure(&pr, &shop_api()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (c.head_branch.as_str(), c.base_branch.as_str(), c.state),
            ("ana/totals", "main", ChangeState::Open)
        );
        assert_eq!(
            c.url,
            "https://dev.azure.com/acme/Shop/_git/shop-api/pullrequest/12"
        );
        let mut done = pr.clone();
        done["status"] = json!("abandoned");
        // The documented sample carries remoteUrl, not webUrl.
        done["repository"] = json!({"name": "shop-api", "project": {"name": "Shop"},
            "remoteUrl": "https://acme@dev.azure.com/acme/Shop/_git/shop-api"});
        let c = from_azure(&done, &shop_api()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            (c.state, c.url.as_str()),
            (
                ChangeState::Closed,
                "https://dev.azure.com/acme/Shop/_git/shop-api/pullrequest/12"
            )
        );
        let mut no_commit = pr;
        no_commit
            .as_object_mut()
            .map(|o| o.remove("lastMergeSourceCommit"));
        assert!(from_azure(&no_commit, &shop_api()).is_err());
    }

    fn shop_api() -> crate::azure::AzureRepo {
        crate::azure::AzureRepo::from_slug("dev.azure.com/acme/Shop/shop-api")
            .unwrap_or_else(|| unreachable!("a valid slug"))
    }

    #[test]
    fn an_azure_pull_request_from_a_fork_is_refused() {
        let mut pr = json!({
            "pullRequestId": 12, "title": "t", "status": "active",
            "sourceRefName": "refs/heads/main", "targetRefName": "refs/heads/main",
            "lastMergeSourceCommit": {"commitId": SHA},
            "repository": {"name": "shop-api", "project": {"name": "Shop"}},
            "forkSource": {"name": "refs/heads/main", "repository": {"name": "shop-api-fork"}}
        });
        let err = from_azure(&pr, &shop_api()).map_err(|e| e.to_string());
        assert!(err.is_err_and(|e| e.contains("comes from a fork")));
        pr["forkSource"] = json!(null);
        assert!(from_azure(&pr, &shop_api()).is_ok());
    }

    #[test]
    fn an_azure_pull_request_of_another_repository_is_refused() {
        let pr = json!({
            "pullRequestId": 12, "title": "t", "status": "active",
            "sourceRefName": "refs/heads/x", "targetRefName": "refs/heads/main",
            "lastMergeSourceCommit": {"commitId": SHA},
            "repository": {"name": "shop-web", "project": {"name": "Shop"}}
        });
        let err = from_azure(&pr, &shop_api()).map_err(|e| e.to_string());
        assert_eq!(
            err.err().as_deref(),
            Some("pull request 12 belongs to Shop/shop-web, not Shop/shop-api")
        );
        let mut other_project = pr;
        other_project["repository"] = json!({"name": "shop-api", "project": {"name": "Ops"}});
        assert!(from_azure(&other_project, &shop_api()).is_err());
    }
}
