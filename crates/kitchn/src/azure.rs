//! Azure DevOps, read through `az` and its `azure-devops` extension: work
//! items stand for issues, pull requests for change requests, and a pull
//! request's build policies for its checks.

use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::code_host::{Change, ChangeRead, Issue};

/// Where a repository lives in Azure DevOps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureRepo {
    /// The organization (`dev.azure.com/<org>`).
    pub org: String,
    /// The project inside it.
    pub project: String,
    /// The repository's name.
    pub repo: String,
}

/// Work item states that mean it is finished (the default processes' words).
const CLOSED_STATES: [&str; 3] = ["Closed", "Done", "Removed"];

impl AzureRepo {
    /// From a remote's host and path (see [`crate::code_host::parse_remote`]):
    /// `dev.azure.com` + `org/project/_git/repo`, `ssh.dev.azure.com` +
    /// `v3/org/project/repo`, `org.visualstudio.com` + `project/_git/repo`,
    /// `vs-ssh.visualstudio.com` + `v3/org/project/repo`.
    #[must_use]
    pub fn from_remote(host: &str, path: &str) -> Option<Self> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let (org, project, repo) = match (host, parts.as_slice()) {
            ("dev.azure.com", [org, project, "_git", repo]) => (*org, *project, *repo),
            ("ssh.dev.azure.com" | "vs-ssh.visualstudio.com", ["v3", org, project, repo]) => {
                (*org, *project, *repo)
            }
            (h, [project, "_git", repo]) => (h.strip_suffix(".visualstudio.com")?, *project, *repo),
            _ => return None,
        };
        Some(Self {
            org: org.to_owned(),
            project: project.replace("%20", " "),
            repo: repo.to_owned(),
        })
    }

    /// From a task's `repo`: `dev.azure.com/<org>/<project>/<repo>`.
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        let rest = slug.strip_prefix("dev.azure.com/")?;
        let mut parts = rest.splitn(3, '/');
        let (org, project, repo) = (parts.next()?, parts.next()?, parts.next()?);
        (!org.is_empty() && !project.is_empty() && !repo.is_empty() && !repo.contains('/')).then(
            || Self {
                org: org.to_owned(),
                project: project.to_owned(),
                repo: repo.to_owned(),
            },
        )
    }

    /// What a task's `repo` keeps.
    #[must_use]
    pub fn slug(&self) -> String {
        format!("dev.azure.com/{}/{}/{}", self.org, self.project, self.repo)
    }

    fn org_url(&self) -> String {
        format!("https://dev.azure.com/{}", self.org)
    }

    /// The project's page, `https://dev.azure.com/<org>/<project>`.
    pub(crate) fn project_url(&self) -> String {
        format!("{}/{}", self.org_url(), self.project.replace(' ', "%20"))
    }

    /// Runs `az <args>` against this organization and reads its JSON. Its
    /// errors name the operation and project, never the arguments: they can
    /// hold an issue's title and body.
    fn az(&self, args: &[&str]) -> Result<serde_json::Value> {
        let org = self.org_url();
        let mut all: Vec<&str> = args.to_vec();
        all.extend([
            "--org",
            &org,
            "--detect",
            "false",
            "-o",
            "json",
            "--only-show-errors",
        ]);
        let op = operation(args);
        let out = Command::new("az")
            .args(&all)
            .output()
            .with_context(|| format!("running az {op}"))?;
        if !out.status.success() {
            bail!(
                "az {op} failed in project {}: {}",
                self.project,
                redact(String::from_utf8_lossy(&out.stderr).trim(), args)
            );
        }
        answer(&String::from_utf8_lossy(&out.stdout), &op, &self.project)
    }

    /// A work item, as an issue.
    ///
    /// # Errors
    /// When `az` fails or the work item does not exist.
    pub fn issue(&self, number: u64) -> Result<Issue> {
        let v = self.az(&["boards", "work-item", "show", "--id", &number.to_string()])?;
        Ok(work_item(&v, &self.project_url()))
    }

    /// Open work items `number` waits on: its predecessors.
    #[must_use]
    pub fn blocked_by(&self, number: u64) -> Vec<u64> {
        self.az(&[
            "boards",
            "work-item",
            "show",
            "--id",
            &number.to_string(),
            "--expand",
            "relations",
        ])
        .map(|v| related(&v, "System.LinkTypes.Dependency-Reverse"))
        .unwrap_or_default()
        .into_iter()
        .filter(|n| self.issue(*n).is_ok_and(|i| i.open))
        .collect()
    }

    /// The branch of an active pull request linked to work item `number`.
    #[must_use]
    pub fn closing_branch(&self, number: u64) -> Option<String> {
        let v = self
            .az(&[
                "boards",
                "work-item",
                "show",
                "--id",
                &number.to_string(),
                "--expand",
                "relations",
            ])
            .ok()?;
        linked_prs(&v).into_iter().find_map(|pr| {
            let p = self
                .az(&["repos", "pr", "show", "--id", &pr.to_string()])
                .ok()?;
            (text(&p, "status") == "active").then(|| {
                text(&p, "sourceRefName")
                    .trim_start_matches("refs/heads/")
                    .to_owned()
            })
        })
    }

    /// The pull request from `branch`: the active one, or with `any_state`
    /// the latest.
    #[must_use]
    pub fn change_for_branch(&self, branch: &str, any_state: bool) -> Option<u64> {
        let source = format!("refs/heads/{branch}");
        self.az(&[
            "repos",
            "pr",
            "list",
            "--project",
            &self.project,
            "--repository",
            &self.repo,
            "--source-branch",
            &source,
            "--status",
            if any_state { "all" } else { "active" },
            "--top",
            "1",
        ])
        .ok()?
        .as_array()?
        .first()?
        .get("pullRequestId")?
        .as_u64()
    }

    /// A pull request now, with its policies, and what did not read.
    ///
    /// # Errors
    /// When `az` fails.
    pub fn change_read(&self, number: u64, checked_at: &str) -> Result<ChangeRead> {
        let id = number.to_string();
        let pr = self.az(&["repos", "pr", "show", "--id", &id])?;
        let mut unread = Vec::new();
        let policies = self
            .az(&["repos", "pr", "policy", "list", "--id", &id])
            .map_err(|e| unread.push(format!("its checks: {e:#}")))
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        Ok(ChangeRead {
            change: azure_change(&pr, &policies, &self.project_url(), checked_at),
            unread,
        })
    }

    /// A pull request as `az repos pr show` gives it.
    ///
    /// # Errors
    /// When `az` fails.
    pub fn pr_json(&self, number: u64) -> Result<serde_json::Value> {
        self.az(&["repos", "pr", "show", "--id", &number.to_string()])
    }

    /// A pull request's active review threads, as Markdown.
    ///
    /// # Errors
    /// When `az` fails.
    pub fn review_threads(&self, number: u64) -> Result<String> {
        let project = format!("project={}", self.project);
        let repo = format!("repositoryId={}", self.repo);
        let pr = format!("pullRequestId={number}");
        let v = self.az(&[
            "devops",
            "invoke",
            "--area",
            "git",
            "--resource",
            "pullRequestThreads",
            "--route-parameters",
            &project,
            &repo,
            &pr,
        ])?;
        Ok(azure_threads(&v))
    }
}

impl AzureRepo {
    /// Creates a work item of type Issue, or of the project's default
    /// requirement type when its process has no Issue (Scrum), and returns its
    /// number and page. Labels become tags.
    ///
    /// # Errors
    /// When `az` fails or its answer names no work item.
    pub fn create_issue(
        &self,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<(u64, String)> {
        let kind = self.issue_type()?;
        let project = format!("--project={}", self.project);
        let mut args = vec![
            "boards".to_owned(),
            "work-item".to_owned(),
            "create".to_owned(),
            project,
            format!("--type={kind}"),
            format!("--title={title}"),
            format!("--description={}", description_html(body)),
        ];
        if !labels.is_empty() {
            args.push("--fields".to_owned());
            args.push(format!("System.Tags={}", labels.join("; ")));
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        create_outcome(self.az(&args), &self.project_url())
    }

    /// The work item type an issue is created as: Issue when the project has
    /// it, else its default requirement type.
    fn issue_type(&self) -> Result<String> {
        let project = format!("project={}", self.project);
        let types = self.az(&[
            "devops",
            "invoke",
            "--area",
            "wit",
            "--resource",
            "workitemtypes",
            "--route-parameters",
            &project,
            "--api-version",
            "7.1",
        ])?;
        let usable = |name: &str| {
            has_type(&types, name).with_context(|| {
                format!(
                    "{}'s work item types could not be read: nothing created",
                    self.project
                )
            })
        };
        if usable(ISSUE_TYPE)? {
            return Ok(ISSUE_TYPE.to_owned());
        }
        let category = self.az(&[
            "devops",
            "invoke",
            "--area",
            "wit",
            "--resource",
            "workitemtypecategories",
            "--route-parameters",
            &project,
            "category=Microsoft.RequirementCategory",
            "--api-version",
            "7.1",
        ])?;
        let fallback = default_type(&category).with_context(|| {
            format!(
                "{} has no Issue work item type and no default requirement type",
                self.project
            )
        })?;
        if !usable(&fallback)? {
            bail!(
                "{} has no usable Issue work item type, and its default {fallback} is disabled",
                self.project
            );
        }
        Ok(fallback)
    }
}

/// The work item type kitchn creates issues as, when the process has it.
const ISSUE_TYPE: &str = "Issue";

/// Whether a `workitemtypes` answer lists `name` as an enabled type. None
/// when the answer is inconclusive (no list, an empty one, an entry without
/// a name, or a disabled flag that is not a boolean), so a malformed answer
/// never leads to the fallback type.
fn has_type(types: &serde_json::Value, name: &str) -> Option<bool> {
    let all = types.get("value")?.as_array()?;
    if all.is_empty() {
        return None;
    }
    let mut found = false;
    for t in all {
        let entry = t.get("name")?.as_str().filter(|n| !n.is_empty())?;
        let disabled = match t.get("isDisabled") {
            None | Some(serde_json::Value::Null) => false,
            Some(flag) => flag.as_bool()?,
        };
        found |= entry == name && !disabled;
    }
    Some(found)
}

/// A work item type category's default type.
fn default_type(category: &serde_json::Value) -> Option<String> {
    category
        .pointer("/defaultWorkItemType/name")
        .and_then(serde_json::Value::as_str)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
}

/// The number and page of the work item `az boards work-item create` made.
fn created(v: &serde_json::Value, project_url: &str) -> Result<(u64, String)> {
    let id = v
        .get("id")
        .and_then(serde_json::Value::as_u64)
        .filter(|id| *id > 0)
        .context("az's answer names no work item")?;
    Ok((id, format!("{project_url}/_workitems/edit/{id}")))
}

/// What a work item create's answer means. Any failure may come after Azure
/// made the work item, so it says to check before retrying.
fn create_outcome(answer: Result<serde_json::Value>, project_url: &str) -> Result<(u64, String)> {
    answer.and_then(|v| created(&v, project_url)).context(
        "creating the work item: it may exist already, so check Azure DevOps before retrying",
    )
}

/// The operation `args` run: their leading words (`boards work-item create`).
fn operation(args: &[&str]) -> String {
    args.iter()
        .take_while(|a| !a.starts_with('-'))
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `text` with every argument longer than 3 characters, and the value of
/// each `--flag=value`, replaced: `az` echoes arguments it refuses.
fn redact(text: &str, args: &[&str]) -> String {
    let mut out = text.to_owned();
    let mut secrets: Vec<&str> = args
        .iter()
        .flat_map(|a| [Some(*a), a.split_once('=').map(|(_, v)| v)])
        .flatten()
        .filter(|a| a.chars().count() > 3)
        .collect();
    // Longest first, so a value inside a longer argument goes with it.
    secrets.sort_by_key(|a| std::cmp::Reverse(a.len()));
    for secret in secrets {
        out = out.replace(secret, "<argument>");
    }
    out
}

/// `az`'s standard output as JSON.
fn answer(text: &str, op: &str, project: &str) -> Result<serde_json::Value> {
    serde_json::from_str(text)
        .with_context(|| format!("reading the answer of az {op} in project {project}"))
}

/// Markdown as a work item description, which Azure DevOps reads as HTML:
/// the text escaped, its line breaks kept (as `<br>` for the page, and as
/// line breaks for readers of the raw text, such as "Depends on" lines).
fn description_html(body: &str) -> String {
    let mut html = String::with_capacity(body.len());
    for c in body.chars() {
        match c {
            '&' => html.push_str("&amp;"),
            '<' => html.push_str("&lt;"),
            '>' => html.push_str("&gt;"),
            '"' => html.push_str("&quot;"),
            '\n' => html.push_str("<br>\n"),
            '\r' => {}
            other => html.push(other),
        }
    }
    html
}

fn text(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// A work item's JSON as an [`Issue`].
fn work_item(v: &serde_json::Value, project_url: &str) -> Issue {
    let number = v
        .get("id")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_default();
    let field = |k: &str| {
        v.pointer(&format!("/fields/{k}"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let mut body = field("System.Description");
    let criteria = field("Microsoft.VSTS.Common.AcceptanceCriteria");
    if !criteria.is_empty() {
        body = format!("{body}\n\nAcceptance criteria:\n{criteria}");
    }
    Issue {
        number,
        title: field("System.Title"),
        body,
        open: !CLOSED_STATES.contains(&field("System.State").as_str()),
        url: format!("{project_url}/_workitems/edit/{number}"),
    }
}

/// Ids of work items related to this one by `rel`.
fn related(v: &serde_json::Value, rel: &str) -> Vec<u64> {
    relations(v)
        .filter(|r| text(r, "rel") == rel)
        .filter_map(|r| text(r, "url").rsplit('/').next()?.parse().ok())
        .collect()
}

/// Pull requests linked to a work item (`vstfs:///Git/PullRequestId/<project>%2F<repo>%2F<id>`).
fn linked_prs(v: &serde_json::Value) -> Vec<u64> {
    relations(v)
        .filter(|r| text(r, "rel") == "ArtifactLink")
        .map(|r| text(r, "url"))
        .filter(|u| u.starts_with("vstfs:///Git/PullRequestId/"))
        .filter_map(|u| u.rsplit("%2F").next()?.parse().ok())
        .collect()
}

fn relations(v: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    v.get("relations")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
}

/// A reviewer's vote as the board's review words.
fn vote_word(vote: i64) -> &'static str {
    match vote {
        v if v >= 5 => "APPROVED",
        v if v <= -10 => "CHANGES_REQUESTED",
        v if v < 0 => "COMMENTED",
        _ => "PENDING",
    }
}

/// A pull request and its policies as a [`Change`]. Build and status
/// policies are its checks; the others (reviewers, linked work items) are
/// the review's business.
fn azure_change(
    pr: &serde_json::Value,
    policies: &[serde_json::Value],
    project_url: &str,
    checked_at: &str,
) -> Change {
    let number = pr
        .get("pullRequestId")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_default();
    let draft = pr.get("isDraft").and_then(serde_json::Value::as_bool) == Some(true);
    let state = match text(pr, "status").as_str() {
        "active" if draft => "draft",
        "active" => "OPEN",
        "completed" => "MERGED",
        _ => "CLOSED",
    };
    let reviewers: Vec<&serde_json::Value> = pr
        .get("reviewers")
        .and_then(serde_json::Value::as_array)
        .map(|r| r.iter().collect())
        .unwrap_or_default();
    let vote = |r: &serde_json::Value| {
        r.get("vote")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
    };
    let required = |r: &serde_json::Value| {
        r.get("isRequired").and_then(serde_json::Value::as_bool) == Some(true)
    };
    let review = if reviewers.iter().any(|r| vote(r) <= -10) {
        "CHANGES_REQUESTED"
    } else if reviewers.iter().any(|r| required(r) && vote(r) < 5) {
        "REVIEW_REQUIRED"
    } else if reviewers.iter().any(|r| vote(r) >= 5) {
        "APPROVED"
    } else {
        ""
    };
    let checks: Vec<&serde_json::Value> = policies
        .iter()
        .filter(|p| {
            matches!(
                p.pointer("/configuration/type/displayName")
                    .and_then(serde_json::Value::as_str),
                Some("Build" | "Status")
            )
        })
        .collect();
    let status = |p: &&serde_json::Value| text(p, "status");
    let failed = checks
        .iter()
        .filter(|p| matches!(status(p).as_str(), "rejected" | "broken"))
        .map(|p| {
            let name = p
                .pointer("/configuration/settings/displayName")
                .and_then(serde_json::Value::as_str)
                .filter(|n| !n.is_empty())
                .unwrap_or("build")
                .to_owned();
            let link = p
                .pointer("/context/buildId")
                .and_then(serde_json::Value::as_u64)
                .map(|b| format!("{project_url}/_build/results?buildId={b}"))
                .unwrap_or_default();
            (name, link)
        })
        .collect();
    Change {
        number,
        title: text(pr, "title"),
        url: pr
            .pointer("/repository/webUrl")
            .and_then(serde_json::Value::as_str)
            .map(|u| format!("{u}/pullrequest/{number}"))
            .unwrap_or_default(),
        state: state.to_owned(),
        review: review.to_owned(),
        mergeable: match text(pr, "mergeStatus").as_str() {
            "succeeded" => "MERGEABLE",
            "conflicts" => "CONFLICTING",
            _ => "UNKNOWN",
        }
        .to_owned(),
        size: (0, 0, 0),
        passed: checks.iter().filter(|p| status(p) == "approved").count(),
        running: checks
            .iter()
            .filter(|p| matches!(status(p).as_str(), "queued" | "running"))
            .count(),
        failed,
        reviews: reviewers
            .iter()
            .filter(|r| vote(r) != 0)
            .map(|r| (text(r, "uniqueName"), vote_word(vote(r)).to_owned()))
            .collect(),
        head: pr
            .pointer("/lastMergeSourceCommit/commitId")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        checked_at: checked_at.to_owned(),
    }
}

/// Active threads with people's comments, as Markdown.
fn azure_threads(v: &serde_json::Value) -> String {
    v.get("value")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|t| text(t, "status") == "active")
        .filter_map(|t| {
            let said: Vec<String> = t
                .get("comments")?
                .as_array()?
                .iter()
                .filter(|c| text(c, "commentType") == "text")
                .map(|c| {
                    let who = c
                        .pointer("/author/uniqueName")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("?");
                    format!("- {who}: {}", text(c, "content"))
                })
                .collect();
            if said.is_empty() {
                return None;
            }
            let place = t.get("threadContext").filter(|c| !c.is_null()).map_or_else(
                || "general".to_owned(),
                |c| {
                    let line = c
                        .pointer("/rightFileStart/line")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or_default();
                    format!("{}:{line}", text(c, "filePath").trim_start_matches('/'))
                },
            );
            Some(format!("### {place}\n{}", said.join("\n")))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sx() -> AzureRepo {
        AzureRepo {
            org: "acme".into(),
            project: "Shop".into(),
            repo: "shop-api".into(),
        }
    }

    #[test]
    fn every_azure_remote_form_reads() {
        for (host, path) in [
            ("dev.azure.com", "acme/Shop/_git/shop-api"),
            ("ssh.dev.azure.com", "v3/acme/Shop/shop-api"),
            ("acme.visualstudio.com", "Shop/_git/shop-api"),
            ("vs-ssh.visualstudio.com", "v3/acme/Shop/shop-api"),
        ] {
            assert_eq!(
                AzureRepo::from_remote(host, path),
                Some(sx()),
                "{host} {path}"
            );
        }
        let spaced = AzureRepo::from_remote("dev.azure.com", "acme/My%20Shop/_git/api");
        assert_eq!(spaced.map(|r| r.project), Some("My Shop".into()));
    }

    #[test]
    fn non_azure_remotes_are_refused() {
        assert_eq!(AzureRepo::from_remote("github.com", "o/r"), None);
        assert_eq!(AzureRepo::from_remote("dev.azure.com", "acme/Shop"), None);
        assert_eq!(AzureRepo::from_remote("gitlab.com", "g/_git/r"), None);
    }

    #[test]
    fn issue_text_becomes_escaped_work_item_html() {
        assert_eq!(
            description_html("Scope:\n- a <b> & c\n"),
            "Scope:<br>\n- a &lt;b&gt; &amp; c<br>\n"
        );
        // What a cook reads back still names the dependency.
        let stored = description_html("Scope: page.\n\nDepends on: #41, #40\n");
        assert_eq!(crate::repo::deps_in_body(&stored), [41, 40]);
        assert_eq!(description_html(""), "");
    }

    #[test]
    fn a_created_work_item_reads_its_id_and_page() {
        let created =
            json!({"id": 314, "fields": {"System.Title": "Export page", "System.State": "New"}});
        let i = work_item(&created, "https://dev.azure.com/acme/Shop");
        assert_eq!(
            (i.number, i.url.as_str()),
            (314, "https://dev.azure.com/acme/Shop/_workitems/edit/314")
        );
        assert_eq!(work_item(&json!({"message": "denied"}), "u").number, 0);
    }

    #[test]
    fn the_slug_round_trips() {
        assert_eq!(sx().slug(), "dev.azure.com/acme/Shop/shop-api");
        assert_eq!(AzureRepo::from_slug(&sx().slug()), Some(sx()));
        assert_eq!(AzureRepo::from_slug("dev.azure.com/acme/Shop"), None);
        assert_eq!(AzureRepo::from_slug("gitlab.com/a/b/c"), None);
    }

    #[test]
    fn issue_type_is_issue_when_the_process_has_it() {
        let agile = json!({"count": 3, "value": [{"name": "Bug"}, {"name": "Issue"}, {"name": "User Story"}]});
        assert_eq!(has_type(&agile, ISSUE_TYPE), Some(true));
        let scrum =
            json!({"count": 2, "value": [{"name": "Bug"}, {"name": "Product Backlog Item"}]});
        assert_eq!(has_type(&scrum, ISSUE_TYPE), Some(false));
    }

    #[test]
    fn a_malformed_type_list_gives_no_answer() {
        assert_eq!(has_type(&json!({}), ISSUE_TYPE), None);
        assert_eq!(has_type(&json!({"value": []}), ISSUE_TYPE), None);
        assert_eq!(has_type(&json!({"value": "Issue"}), ISSUE_TYPE), None);
        assert_eq!(has_type(&json!({"value": [{}]}), ISSUE_TYPE), None);
        assert_eq!(
            has_type(
                &json!({"value": [{"name": "Issue"}, {"name": ""}]}),
                ISSUE_TYPE
            ),
            None
        );
        assert_eq!(
            has_type(
                &json!({"value": [{"name": "Issue", "isDisabled": "no"}]}),
                ISSUE_TYPE
            ),
            None
        );
    }

    #[test]
    fn a_disabled_type_is_not_usable() {
        let types = json!({"value": [
            {"name": "Issue", "isDisabled": true},
            {"name": "Product Backlog Item", "isDisabled": false},
            {"name": "Bug", "isDisabled": null}
        ]});
        assert_eq!(has_type(&types, ISSUE_TYPE), Some(false));
        assert_eq!(has_type(&types, "Product Backlog Item"), Some(true));
        assert_eq!(has_type(&types, "Bug"), Some(true));
    }

    #[test]
    fn az_errors_name_the_operation_and_never_the_body() {
        let args = [
            "boards",
            "work-item",
            "create",
            "--project=Shop",
            "--title=Export the private ledger",
            "--description=Customer list: ana, bo",
        ];
        assert_eq!(operation(&args), "boards work-item create");
        assert_eq!(operation(&[]), "");
        let stderr = redact(
            "unrecognized arguments: --description=Customer list: ana, bo (title Export the private ledger)",
            &args,
        );
        assert!(
            !stderr.contains("Customer list") && !stderr.contains("private ledger"),
            "{stderr}"
        );
        assert!(
            stderr.starts_with("unrecognized arguments: <argument>"),
            "{stderr}"
        );
        let err = answer("<html>gateway</html>", &operation(&args), "Shop")
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(
            err.contains("az boards work-item create in project Shop"),
            "{err}"
        );
        assert!(
            !err.contains("Customer list") && !err.contains("private ledger"),
            "{err}"
        );
    }

    #[test]
    fn a_failed_create_says_to_check_azure_before_retrying() {
        let failed = create_outcome(
            Err(anyhow::anyhow!("az boards work-item create failed")),
            "u",
        )
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
        assert!(
            failed.contains("check Azure DevOps before retrying"),
            "{failed}"
        );
        let unnamed = create_outcome(Ok(json!({"message": "x"})), "u")
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(unnamed.contains("it may exist already"), "{unnamed}");
        assert_eq!(
            create_outcome(Ok(json!({"id": 3})), "https://dev.azure.com/acme/Shop").ok(),
            Some((
                3,
                "https://dev.azure.com/acme/Shop/_workitems/edit/3".to_owned()
            ))
        );
    }

    #[test]
    fn the_default_requirement_type_is_the_fallback() {
        let category = json!({"name": "Requirement Category", "referenceName": "Microsoft.RequirementCategory",
            "defaultWorkItemType": {"name": "Product Backlog Item", "url": "u"}});
        assert_eq!(
            default_type(&category).as_deref(),
            Some("Product Backlog Item")
        );
        assert_eq!(
            default_type(&json!({"defaultWorkItemType": {"name": ""}})),
            None
        );
        assert_eq!(default_type(&json!({})), None);
    }

    #[test]
    fn a_created_work_item_gives_its_page() {
        let v = json!({"id": 2071, "rev": 1, "url": "https://dev.azure.com/acme/_apis/wit/workItems/2071"});
        assert_eq!(
            created(&v, "https://dev.azure.com/acme/My%20Shop").ok(),
            Some((
                2071,
                "https://dev.azure.com/acme/My%20Shop/_workitems/edit/2071".to_owned()
            ))
        );
        assert!(created(&json!({"message": "denied"}), "u").is_err());
    }

    #[test]
    fn a_work_item_id_of_zero_is_not_a_created_item() {
        assert!(created(&json!({"id": 0}), "u").is_err());
        let err = create_outcome(Ok(json!({"id": 0})), "u")
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(err.contains("check Azure DevOps before retrying"), "{err}");
        assert_eq!(
            create_outcome(Ok(json!({"id": 3})), "u").ok(),
            Some((3, "u/_workitems/edit/3".to_owned()))
        );
    }

    #[test]
    fn a_description_is_escaped_with_its_line_breaks() {
        assert_eq!(
            description_html("Fix <b> & \"x\"\r\n- one\n"),
            "Fix &lt;b&gt; &amp; &quot;x&quot;<br>\n- one<br>\n"
        );
        assert_eq!(description_html(""), "");
        let body = description_html("Implement export\nDepends on: #42");
        assert_eq!(crate::repo::deps_in_body(&body), [42]);
    }

    #[test]
    fn a_work_item_reads_as_an_issue() {
        let v = json!({"id": 2052, "fields": {
            "System.Title": "Findings", "System.State": "Active",
            "System.Description": "<p>Do it</p>",
            "Microsoft.VSTS.Common.AcceptanceCriteria": "All sources"}});
        let i = work_item(&v, "https://dev.azure.com/acme/Shop");
        assert_eq!(
            (i.number, i.title.as_str(), i.open),
            (2052, "Findings", true)
        );
        assert!(i.body.contains("Acceptance criteria:\nAll sources"));
        assert_eq!(
            i.url,
            "https://dev.azure.com/acme/Shop/_workitems/edit/2052"
        );
        let done = json!({"id": 1, "fields": {"System.State": "Closed"}});
        assert!(!work_item(&done, "u").open);
    }

    #[test]
    fn relations_give_predecessors_and_linked_prs() {
        let v = json!({"relations": [
            {"rel": "System.LinkTypes.Dependency-Reverse", "url": "https://x/_apis/wit/workItems/40"},
            {"rel": "System.LinkTypes.Hierarchy-Reverse", "url": "https://x/_apis/wit/workItems/7"},
            {"rel": "ArtifactLink", "url": "vstfs:///Git/PullRequestId/p%2Fr%2F1573"},
            {"rel": "ArtifactLink", "url": "vstfs:///Git/Commit/p%2Fr%2Fabc"}]});
        assert_eq!(related(&v, "System.LinkTypes.Dependency-Reverse"), [40]);
        assert_eq!(linked_prs(&v), [1573]);
        assert!(linked_prs(&json!({})).is_empty());
    }

    #[test]
    fn a_pull_request_with_policies_reads_as_a_change() {
        let pr = json!({"pullRequestId": 12, "title": "fix: export", "status": "active",
            "isDraft": false, "mergeStatus": "conflicts",
            "repository": {"webUrl": "https://dev.azure.com/acme/Shop/_git/shop-api"},
            "lastMergeSourceCommit": {"commitId": "abc"},
            "reviewers": [{"uniqueName": "ana@x", "vote": 10},
                          {"uniqueName": "bo@x", "vote": 0, "isRequired": true}]});
        let build = |status: &str, id: u64| {
            json!({"status": status, "context": {"buildId": id},
            "configuration": {"type": {"displayName": "Build"}, "settings": {"displayName": "ci"}}})
        };
        let policies = [
            build("rejected", 9),
            build("running", 10),
            json!({"status": "rejected", "configuration": {"type": {"displayName": "Work item linking"}}}),
        ];
        let c = azure_change(&pr, &policies, "https://dev.azure.com/acme/Shop", "t");
        assert_eq!(
            c.url,
            "https://dev.azure.com/acme/Shop/_git/shop-api/pullrequest/12"
        );
        assert_eq!(
            (c.state.as_str(), c.mergeable.as_str()),
            ("OPEN", "CONFLICTING")
        );
        assert_eq!(c.review, "REVIEW_REQUIRED");
        assert_eq!((c.passed, c.running), (0, 1));
        assert_eq!(
            c.failed,
            [(
                "ci".to_owned(),
                "https://dev.azure.com/acme/Shop/_build/results?buildId=9".to_owned()
            )]
        );
        assert_eq!(c.reviews, [("ana@x".to_owned(), "APPROVED".to_owned())]);
        assert_eq!(c.head, "abc");
    }

    #[test]
    fn finished_and_draft_pull_requests_read() {
        let state = |pr: serde_json::Value| azure_change(&pr, &[], "u", "t").state;
        assert_eq!(state(json!({"status": "completed"})), "MERGED");
        assert_eq!(state(json!({"status": "abandoned"})), "CLOSED");
        assert_eq!(state(json!({"status": "active", "isDraft": true})), "draft");
        let rejected = json!({"status": "active", "reviewers": [{"vote": -10}]});
        assert_eq!(
            azure_change(&rejected, &[], "u", "t").review,
            "CHANGES_REQUESTED"
        );
    }

    #[test]
    fn only_active_threads_with_people_s_comments_count() {
        let v = json!({"value": [
            {"status": "active", "threadContext": {"filePath": "/api/x.go", "rightFileStart": {"line": 4}},
             "comments": [{"commentType": "text", "author": {"uniqueName": "ana@x"}, "content": "check nil"}]},
            {"status": "fixed", "comments": [{"commentType": "text", "author": {"uniqueName": "bo@x"}, "content": "done"}]},
            {"status": null, "comments": [{"commentType": "system", "content": "Policy status updated"}]}]});
        assert_eq!(azure_threads(&v), "### api/x.go:4\n- ana@x: check nil");
        assert_eq!(azure_threads(&json!({})), "");
    }
}
