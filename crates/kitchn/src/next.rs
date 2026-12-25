//! `kitchn next`: which open issue to cook next, and why the others wait.
//!
//! Reads the repository's open issues and pull requests (one GraphQL call,
//! in the background while local tasks are read), the running cooks, and the
//! files each touches. Saves the list per checkout for the palette, which has
//! no loading state.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use kitchn_core::{Home, RexCli, Role, TaskState, state_of};
use serde::{Deserialize, Serialize};

use crate::repo::{Repo, probe};

const QUERY: &str = "query($o:String!,$n:String!){repository(owner:$o,name:$n){
  issues(states:OPEN,first:100,orderBy:{field:CREATED_AT,direction:ASC}){nodes{number title body
    labels(first:10){nodes{name}} blockedBy(first:20){nodes{number state}} parent{number}
    subIssues(first:50){nodes{number state}}}}
  pullRequests(states:OPEN,first:100){nodes{number headRefName isDraft closingIssuesReferences(first:10){nodes{number}}}}}}";

#[derive(Debug, Clone, Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

impl<T> Default for Nodes<T> {
    fn default() -> Self {
        Self { nodes: Vec::new() }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Num {
    number: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct NumState {
    number: u64,
    state: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Label {
    name: String,
}

/// An open issue, as GitHub gives it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    number: u64,
    title: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    labels: Nodes<Label>,
    #[serde(default)]
    blocked_by: Nodes<NumState>,
    #[serde(default)]
    parent: Option<Num>,
    #[serde(default)]
    sub_issues: Nodes<NumState>,
}

/// An open pull request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    number: u64,
    is_draft: bool,
    #[serde(default)]
    closing_issues_references: Nodes<Num>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoData {
    issues: Nodes<Issue>,
    pull_requests: Nodes<PullRequest>,
}

/// An open cook of this repository.
#[derive(Debug, Clone)]
pub struct Cook {
    issue: u64,
    /// Which attempt at the issue it is: 1, then 2 for `-2` (a re-cook) …
    attempt: u32,
    id: String,
    agent: String,
    state: TaskState,
    /// Files it changed, plus the files its issue names.
    keys: BTreeSet<String>,
}

/// Where an issue stands, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NextState {
    /// Nothing in the way.
    Ready,
    /// Waits on one unmerged branch: cook it on top.
    Stack,
    /// Touches files a running cook changes.
    Overlap,
    /// Waits on open issues with no branch.
    Blocked,
    /// A cook finished it.
    Cooked,
    /// A cook works on it.
    Cooking,
    /// A pull request closes it.
    Pr,
    /// It tracks sub-issues.
    Tracking,
}

impl fmt::Display for NextState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Ready => "ready",
            Self::Stack => "stack",
            Self::Overlap => "overlap",
            Self::Blocked => "blocked",
            Self::Cooked => "cooked",
            Self::Cooking => "cooking",
            Self::Pr => "pr",
            Self::Tracking => "tracking",
        })
    }
}

/// Files a running cook shares with an issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Overlap {
    issue: u64,
    paths: Vec<String>,
}

/// One line of the list (the palette reads these fields).
#[derive(Debug, Clone, Serialize)]
pub struct Item {
    number: u64,
    title: String,
    labels: Vec<String>,
    parent: Option<u64>,
    plan_pos: Option<usize>,
    blockers: Vec<u64>,
    state: NextState,
    why: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stack_on: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    overlaps: Option<Vec<Overlap>>,
    /// The open pull request that closes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pr: Option<u64>,
}

impl Item {
    /// The issue's number.
    #[must_use]
    pub const fn number(&self) -> u64 {
        self.number
    }

    /// The open pull request that closes it, if any.
    #[must_use]
    pub const fn pr(&self) -> Option<u64> {
        self.pr
    }

    /// The issue's title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Where it stands.
    #[must_use]
    pub const fn state(&self) -> NextState {
        self.state
    }

    /// Why it stands there: "ready", "blocked by #4", "PR #70 open".
    #[must_use]
    pub fn why(&self) -> &str {
        &self.why
    }
}

/// Files an issue's body names: paths under a top-level entry of the
/// checkout, without URLs or `:line` suffixes, that end in a file name.
pub fn named_paths(body: &str, tops: &BTreeSet<String>) -> BTreeSet<String> {
    let path_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-');
    let text = body
        .split_whitespace()
        .filter(|w| !w.contains("://"))
        .collect::<Vec<_>>()
        .join(" ")
        + " ";
    let mut found = BTreeSet::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (i, &(at, c)) in chars.iter().enumerate() {
        let starts =
            path_char(c) && (i == 0 || chars.get(i - 1).is_some_and(|&(_, p)| !path_char(p)));
        if !starts {
            continue;
        }
        let word: String = text
            .get(at..)
            .unwrap_or_default()
            .chars()
            .take_while(|c| path_char(*c))
            .collect();
        let Some((top, _)) = word.split_once('/') else {
            continue;
        };
        if !tops.contains(top) {
            continue;
        }
        let trimmed = word.trim_end_matches(['.', ':', ',', ')']);
        let p = match trimmed.rsplit_once(':') {
            Some((head, line)) if !line.is_empty() && line.chars().all(|c| c.is_ascii_digit()) => {
                head
            }
            _ => trimmed,
        };
        if is_file_key(p) {
            found.insert(p.to_owned());
        }
    }
    found
}

/// Whether a path ends in a file name with an extension (`a/b.rs`).
fn is_file_key(p: &str) -> bool {
    p.rsplit_once('/').is_some_and(|(_, file)| {
        file.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty() && !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric())
        }) || file.starts_with('.')
            && file.len() > 1
            && file[1..].chars().all(|c| c.is_ascii_alphanumeric())
    })
}

/// Decides an issue's state and why, in priority order.
fn settle(
    item: &mut Item,
    i: &Issue,
    pr: Option<&PullRequest>,
    cook: Option<&Cook>,
    with_branch: usize,
    overlaps: Vec<Overlap>,
) {
    if !i.sub_issues.nodes.is_empty() {
        let closed = i
            .sub_issues
            .nodes
            .iter()
            .filter(|s| s.state == "CLOSED")
            .count();
        item.state = NextState::Tracking;
        item.why = format!("tracking issue: {closed}/{} done", i.sub_issues.nodes.len());
    } else if let Some(pr) = pr {
        item.state = NextState::Pr;
        item.pr = Some(pr.number);
        item.why = format!(
            "PR #{} open{}",
            pr.number,
            if pr.is_draft { " (draft)" } else { "" }
        );
    } else if let Some(c) = cook {
        item.task = Some(c.id.clone());
        if c.state == TaskState::Done {
            item.state = NextState::Cooked;
            item.why = format!("cooked by {}, ready to ship", c.agent);
        } else {
            item.state = NextState::Cooking;
            item.why = format!("{} cooking ({})", c.agent, c.state);
        }
    } else if let [only] = item.blockers.as_slice()
        && with_branch == 1
    {
        item.state = NextState::Stack;
        item.why = format!("stacks on #{only} (unmerged)");
        item.stack_on = Some(*only);
    } else if !item.blockers.is_empty() {
        item.state = NextState::Blocked;
        let list: Vec<String> = item.blockers.iter().map(|b| format!("#{b}")).collect();
        item.why = format!("blocked by {}", list.join(", "));
    } else if !overlaps.is_empty() {
        item.state = NextState::Overlap;
        let who: Vec<String> = overlaps.iter().map(|o| format!("#{}", o.issue)).collect();
        // Sorted by full path, then cut to file names.
        let paths: BTreeSet<&String> = overlaps.iter().flat_map(|o| o.paths.iter()).collect();
        let files: Vec<&str> = paths
            .into_iter()
            .map(|p| p.rsplit('/').next().unwrap_or(p))
            .take(3)
            .collect();
        item.why = format!("same files as {}: {}", who.join(", "), files.join(", "));
        item.overlaps = Some(overlaps);
    } else {
        item.why = item
            .parent
            .map_or_else(|| "ready".into(), |p| format!("ready · part of #{p}"));
    }
}

/// Classifies every open issue and sorts the list, best first.
pub fn classify(
    issues: &[Issue],
    prs: &[PullRequest],
    cooks: &[Cook],
    named: &BTreeMap<u64, BTreeSet<String>>,
) -> Vec<Item> {
    let pr_for: BTreeMap<u64, &PullRequest> = prs
        .iter()
        .flat_map(|pr| {
            pr.closing_issues_references
                .nodes
                .iter()
                .map(move |n| (n.number, pr))
        })
        .collect();
    // An issue's latest attempt: a working one, else the highest.
    let mut attempts: BTreeMap<u64, Vec<(u32, bool, &Cook)>> = BTreeMap::new();
    for c in cooks {
        attempts
            .entry(c.issue)
            .or_default()
            .push((c.attempt, !c.state.is_settled(), c));
    }
    let cook_for: BTreeMap<u64, &Cook> = attempts
        .into_iter()
        .filter_map(|(issue, a)| Some((issue, crate::repo::latest_attempt(a)?)))
        .collect();
    let order: BTreeMap<u64, (u64, usize)> = issues
        .iter()
        .flat_map(|i| {
            i.sub_issues
                .nodes
                .iter()
                .enumerate()
                .map(move |(pos, s)| (s.number, (i.number, pos)))
        })
        .collect();
    let empty = BTreeSet::new();
    let mut items: Vec<Item> = issues
        .iter()
        .map(|i| {
            let blockers: Vec<u64> = i
                .blocked_by
                .nodes
                .iter()
                .filter(|b| b.state == "OPEN")
                .map(|b| b.number)
                .collect();
            let with_branch = blockers
                .iter()
                .filter(|b| cook_for.contains_key(b) || pr_for.contains_key(b))
                .count();
            let mine = named.get(&i.number).unwrap_or(&empty);
            let overlaps: Vec<Overlap> = cooks
                .iter()
                .filter(|c| c.issue != i.number && c.state != TaskState::Done)
                .filter_map(|c| {
                    let paths: Vec<String> = c.keys.intersection(mine).cloned().collect();
                    (!paths.is_empty()).then_some(Overlap {
                        issue: c.issue,
                        paths,
                    })
                })
                .collect();
            let mut item = Item {
                number: i.number,
                title: i.title.clone(),
                labels: i.labels.nodes.iter().map(|l| l.name.clone()).collect(),
                parent: i.parent.as_ref().map(|p| p.number),
                plan_pos: order.get(&i.number).map(|(_, pos)| *pos),
                blockers: blockers.clone(),
                state: NextState::Ready,
                why: String::new(),
                task: None,
                stack_on: None,
                overlaps: None,
                pr: None,
            };
            settle(
                &mut item,
                i,
                pr_for.get(&i.number).copied(),
                cook_for.get(&i.number).copied(),
                with_branch,
                overlaps,
            );
            item
        })
        .collect();
    items.sort_by_key(|i| {
        (
            i.state,
            i.parent.is_none(),
            i.parent.unwrap_or(0),
            i.plan_pos.unwrap_or(0),
            i.number,
        )
    });
    items
}

/// Files a worktree changed since it left `base`, plus uncommitted ones.
fn changed_files(wt: &Path, base: &str) -> BTreeSet<String> {
    let w = wt.display().to_string();
    let mut out = BTreeSet::new();
    if let Some(mb) = probe("git", &["-C", &w, "merge-base", "HEAD", base], None)
        && let Some(diff) = probe("git", &["-C", &w, "diff", "--name-only", mb.trim()], None)
    {
        out.extend(diff.lines().map(str::to_owned));
    }
    if let Some(st) = probe(
        "git",
        &["--no-optional-locks", "-C", &w, "status", "--porcelain"],
        None,
    ) {
        out.extend(st.lines().filter_map(|l| l.get(3..)).map(str::to_owned));
    }
    out.retain(|p| is_file_key(p));
    out
}

fn cache_path(home: &Home, root: &Path) -> std::path::PathBuf {
    home.root().join("next").join(format!(
        "{}.json",
        root.display().to_string().replace('/', "_")
    ))
}

/// Why a checkout's issues are not listed: `kitchn next` reads GitHub's
/// issue graph only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotListed {
    /// Git reports no remote at all: git only, with no issues to list.
    NoRemote,
    /// Remotes, but none named `origin` (their names).
    NoOrigin(Vec<String>),
    /// `origin` is on a code host whose issues are not listed yet.
    Host(&'static str),
    /// `origin`'s host is none kitchn knows, and detection gave no reason.
    UnknownHost(String),
    /// `origin` names no code host kitchn could find (an SSH alias with no
    /// `HostName`, a GitLab glab is not installed for or not logged in to):
    /// the reason, with the command that fixes it.
    NoCodeHost(String),
    /// `origin`'s URL, credentials taken out, is not one kitchn can read.
    UnreadableOrigin(String),
}

impl fmt::Display for NotListed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRemote => f.write_str("no remote: git only, no issues to list"),
            Self::NoOrigin(names) => write!(
                f,
                "no remote named origin (only {}): kitchn reads issues from origin",
                names.join(", ")
            ),
            Self::Host(kind) => write!(
                f,
                "issues not supported for this host ({kind}): cook one by number"
            ),
            Self::NoCodeHost(why) => write!(f, "no code host, so no issues: {why}"),
            Self::UnknownHost(host) => write!(
                f,
                "origin's host {host} is not GitHub, GitLab or Azure DevOps to kitchn"
            ),
            Self::UnreadableOrigin(url) => {
                write!(f, "origin's URL {url} is not one kitchn can read")
            }
        }
    }
}

impl std::error::Error for NotListed {}

/// Why `host` lists no issues, if it does not; `remotes` are the names git
/// reported, `origin` origin's URL, if any, and `reason` why detection
/// found no code host for it (see [`crate::remote_host::Detected::reason`]).
fn not_listed(
    host: &crate::code_host::CodeHost,
    remotes: &[String],
    origin: Option<&str>,
    reason: Option<String>,
) -> Option<NotListed> {
    use crate::code_host::{CodeHost, parse_remote, redact_url};
    match host {
        CodeHost::GitHub { .. } => None,
        CodeHost::GitLab { .. } => Some(NotListed::Host("GitLab")),
        CodeHost::Azure(_) => Some(NotListed::Host("Azure DevOps")),
        CodeHost::Local { .. } => Some(match origin.map(str::trim).filter(|o| !o.is_empty()) {
            None if remotes.is_empty() => NotListed::NoRemote,
            None => NotListed::NoOrigin(remotes.to_vec()),
            Some(url) => parse_remote(url).map_or_else(
                || NotListed::UnreadableOrigin(redact_url(url)),
                |(h, _)| {
                    reason.map_or_else(
                        || NotListed::UnknownHost(redact_url(&h)),
                        NotListed::NoCodeHost,
                    )
                },
            ),
        }),
    }
}

/// `kitchn next` reads GitHub's issue graph; other hosts are refused with
/// a [`NotListed`] reason. Git failing to list the remotes is an error of
/// its own, never "no remote".
fn github_only(repo: &Repo) -> Result<()> {
    if matches!(repo.host, crate::code_host::CodeHost::GitHub { .. }) {
        return Ok(());
    }
    let remotes: Vec<String> = repo
        .git(&["remote"])
        .context("listing the checkout's remotes")?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    let origin = if remotes.iter().any(|r| r == "origin") {
        Some(
            repo.git(&["remote", "get-url", "origin"])
                .context("reading origin's URL")?,
        )
    } else {
        None
    };
    // Why detection found no code host: an alias, glab, with the fix.
    let local = matches!(repo.host, crate::code_host::CodeHost::Local { .. });
    let reason = (local && origin.is_some())
        .then(|| crate::code_host::CodeHost::detection(&repo.root, crate::account::gh_program()).1)
        .flatten()
        .and_then(|d| d.reason());
    match not_listed(&repo.host, &remotes, origin.as_deref(), reason) {
        None => Ok(()),
        Some(why) => Err(why.into()),
    }
}

/// The repository's issue graph, read from github.com (where `plan issues`
/// creates them), whatever `GH_HOST` says.
fn issue_graph(host: &crate::code_host::CodeHost, owner: &str, name: &str) -> Result<String> {
    host.gh_api(&[
        "graphql",
        "-f",
        &format!("o={owner}"),
        "-f",
        &format!("n={name}"),
        "-f",
        &format!("query={QUERY}"),
        "--jq",
        ".data.repository",
    ])
}

/// `kitchn next`: prints the list (a table, or JSON) and saves it.
pub fn run_next(dir: &Path, json: bool) -> Result<()> {
    let (root, items) = read(dir)?;
    save(&Home::from_env()?, &root, &items)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&items)?);
    } else {
        let scope = crate::human::in_dir(dir);
        print!("{}", render(&crate::human::Look::stdout(), &items, &scope));
    }
    Ok(())
}

/// Whether an issue can be cooked now: nothing in the way, or one branch
/// to stack on.
const fn cookable(state: NextState) -> bool {
    match state {
        NextState::Ready | NextState::Stack => true,
        NextState::Overlap
        | NextState::Blocked
        | NextState::Cooked
        | NextState::Cooking
        | NextState::Pr
        | NextState::Tracking => false,
    }
}

/// Plain `kitchn next`: a summary, the issues to cook now, those that
/// wait and why, and the best one to cook, run with `scope` (` -C <dir>`
/// when the list was read from another checkout).
fn render(look: &crate::human::Look, items: &[Item], scope: &str) -> String {
    use crate::human::{Cell, Table, Tone};
    if items.is_empty() {
        return "No open issues.\n".into();
    }
    let ready = items.iter().filter(|i| cookable(i.state)).count();
    let waiting = items.len() - ready;
    let mut text = format!("{ready} ready to cook · {waiting} waiting\n\n");
    for (heading, now) in [("READY", true), ("WAITING", false)] {
        let mut table = Table::with_flex(1);
        for i in items.iter().filter(|i| cookable(i.state) == now) {
            let why = i.why.strip_prefix("ready").unwrap_or(&i.why);
            let why = why.strip_prefix(" · ").unwrap_or(why);
            let number = Cell::new(format!("#{}", i.number));
            table.row(vec![
                if now { number.tone(Tone::Work) } else { number },
                Cell::new(i.title.as_str()),
                Cell::new(why).tone(Tone::Dim),
            ]);
        }
        if table.is_empty() {
            continue;
        }
        text.push_str(&look.section(heading));
        text.push('\n');
        for line in table.lines(look, 2) {
            text.push_str(&line);
            text.push('\n');
        }
    }
    if let Some(best) = items.iter().find(|i| cookable(i.state)) {
        text.push('\n');
        text.push_str(&look.next(&format!("kitchn cook{scope} {}", best.number)));
        text.push('\n');
    }
    text
}

/// The list `kitchn next` prints for the checkout at `dir`, best first.
/// It saves nothing: the palette's copy is `kitchn next`'s to write.
///
/// # Errors
/// When `dir` is not a GitHub checkout, or the host or the tasks can't be read.
pub fn items(dir: &Path) -> Result<Vec<Item>> {
    read(dir).map(|(_, items)| items)
}

/// The list for the checkout at `dir`, with the checkout's root.
fn read(dir: &Path) -> Result<(std::path::PathBuf, Vec<Item>)> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let repo = Repo::resolve(dir)?;
    github_only(&repo)?;
    let (owner, name) = repo.slug.split_once('/').context("odd repository name")?;
    let (o, n) = (owner.to_owned(), name.to_owned());
    let host = repo.host.clone();
    let gh = thread::spawn(move || issue_graph(&host, &o, &n));

    let base = repo.default_base();
    let (open, _) = home.open_tasks()?;
    let mut cooks: Vec<Cook> = open
        .iter()
        .filter(|m| m.role == Role::Cook && m.repo == repo.slug)
        .filter_map(|m| {
            let state = state_of(&home, m, &rex).ok()?;
            let keys = match (&m.worktree, &state) {
                (Some(wt), s) if *s != TaskState::Done => changed_files(wt, &base),
                _ => BTreeSet::new(),
            };
            let issue = m.issue?;
            Some(Cook {
                issue,
                attempt: crate::repo::attempt_of(&format!("{}-i{issue}", repo.name), m.id.as_str())
                    .unwrap_or(1),
                id: m.id.to_string(),
                agent: m.agent.to_string(),
                state,
                keys,
            })
        })
        .collect();

    let text = gh
        .join()
        .map_err(|_| anyhow!("the GitHub reader panicked"))?
        .with_context(|| format!("could not read issues for {}", repo.slug))?;
    let data: RepoData = serde_json::from_str(&text).context("reading GitHub's answer")?;
    let tops: BTreeSet<String> = fs::read_dir(&repo.root)
        .map(|rd| {
            rd.filter_map(std::result::Result::ok)
                .filter_map(|e| e.file_name().to_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let named: BTreeMap<u64, BTreeSet<String>> = data
        .issues
        .nodes
        .iter()
        .map(|i| {
            (
                i.number,
                named_paths(i.body.as_deref().unwrap_or_default(), &tops),
            )
        })
        .collect();
    // What each running cook touches: its changes plus the files its issue names.
    for c in &mut cooks {
        if let Some(mine) = named.get(&c.issue) {
            c.keys.extend(mine.iter().cloned());
        }
    }
    let items = classify(
        &data.issues.nodes,
        &data.pull_requests.nodes,
        &cooks,
        &named,
    );
    Ok((repo.root, items))
}

/// Saves the list for the palette, which has no loading state.
fn save(home: &Home, root: &Path, items: &[Item]) -> Result<()> {
    let cache = cache_path(home, root);
    if let Some(parent) = cache.parent() {
        kitchn_core::private::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let tmp = cache.with_extension("json.tmp");
    kitchn_core::private::write(
        &tmp,
        serde_json::to_string(&serde_json::json!({ "at": at, "items": items }))?,
    )
    .context("saving the list")?;
    fs::rename(&tmp, &cache).context("saving the list")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_github_lists_issues_and_the_others_say_why() {
        use super::{NotListed, not_listed};
        use crate::code_host::CodeHost;
        let origin = ["origin".to_owned()];
        let gh = CodeHost::GitHub {
            slug: "acme/shop".into(),
            gh: "gh".into(),
        };
        assert_eq!(
            not_listed(&gh, &origin, Some("git@github.com:acme/shop.git"), None),
            None
        );
        let lab = CodeHost::GitLab {
            host: "git.example.org".into(),
            path: "acme/shop".into(),
        };
        assert_eq!(
            not_listed(&lab, &origin, Some("x"), None),
            Some(NotListed::Host("GitLab"))
        );
        let local = CodeHost::Local {
            name: "shop".into(),
        };
        assert_eq!(
            not_listed(&local, &[], None, None),
            Some(NotListed::NoRemote)
        );
        // Remotes, but no origin: said, never taken for none.
        let upstream = ["upstream".to_owned()];
        assert_eq!(
            not_listed(&local, &upstream, None, None),
            Some(NotListed::NoOrigin(vec!["upstream".into()]))
        );
        // An ssh alias kitchn does not resolve: its host is named.
        let alias = not_listed(&local, &origin, Some("git@gh-work:acme/shop.git"), None);
        assert_eq!(alias, Some(NotListed::UnknownHost("gh-work".into())));
        assert_eq!(
            alias.map(|a| a.to_string()).unwrap_or_default(),
            "origin's host gh-work is not GitHub, GitLab or Azure DevOps to kitchn"
        );
        // Detection's reason, with its fix, comes first when there is one.
        let why = "acmeother is no host kitchn knows, and ssh's config gives it no HostName: add one under Host acmeother in ~/.ssh/config, then kitchn new";
        let alias = not_listed(
            &local,
            &origin,
            Some("git@acmeother:acme/shop.git"),
            Some(why.into()),
        );
        assert_eq!(alias, Some(NotListed::NoCodeHost(why.into())));
        assert_eq!(
            alias.map(|a| a.to_string()).unwrap_or_default(),
            format!("no code host, so no issues: {why}")
        );
        assert_eq!(
            not_listed(&lab, &origin, Some("x"), None).map(|w| w.to_string()),
            Some("issues not supported for this host (GitLab): cook one by number".into())
        );
    }

    #[test]
    fn an_origins_credentials_are_never_shown() {
        use super::not_listed;
        use crate::code_host::CodeHost;
        let origin = ["origin".to_owned()];
        let local = CodeHost::Local {
            name: "shop".into(),
        };
        for url in [
            "https://me:s3cret-pw@git.example.org/shop",
            "https://me:s3cret-pw@git.example.org/acme/shop.git",
            "me:s3cret-pw@odd",
            "https://git.example.org?access=s3cret-pw/acme/shop",
            "https://git.example.org:8443/acme/shop?t=s3cret-pw",
            "https://git.example.org/acme/shop#s3cret-pw",
            "https://git.example.org/shop?t=s3cret-pw",
        ] {
            let shown = not_listed(&local, &origin, Some(url), None)
                .map(|w| w.to_string())
                .unwrap_or_default();
            assert!(
                !shown.is_empty() && !shown.contains("s3cret") && !shown.contains("8443"),
                "{url}: {shown}"
            );
        }
        assert_eq!(
            not_listed(
                &local,
                &origin,
                Some("https://git.example.org:8443/acme/shop?t=s3cret"),
                None
            ),
            Some(NotListed::UnknownHost("git.example.org".into()))
        );
        assert_eq!(
            not_listed(
                &local,
                &origin,
                Some("https://me:s3cret-pw@git.example.org/shop"),
                None
            )
            .map(|w| w.to_string())
            .unwrap_or_default(),
            "origin's URL https://git.example.org/shop is not one kitchn can read"
        );
    }

    use super::*;

    /// The refresh `plan issues` starts reads the host it created the
    /// issues on, even when `GH_HOST` names another host.
    #[cfg(unix)]
    #[test]
    fn the_issue_graph_is_read_from_github_com_over_gh_host() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let (gh, log) = crate::code_host::fake_gh_elsewhere(tmp.path());
        let host = crate::code_host::CodeHost::GitHub {
            slug: "acme/app".into(),
            gh: gh.into(),
        };
        assert_eq!(
            issue_graph(&host, "acme", "app").ok().as_deref(),
            Some("77\n")
        );
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        let call = calls.lines().next().unwrap_or_default();
        assert!(
            call.starts_with("github.com api --hostname github.com graphql -f o=acme -f n=app "),
            "{call}"
        );
        assert!(
            calls.trim_end().ends_with("--jq .data.repository"),
            "{calls}"
        );
        assert!(!calls.contains("ghe.example.com"), "{calls}");
    }

    #[test]
    fn the_issue_graph_is_refused_off_github() {
        let local = crate::code_host::CodeHost::from_repo("local/notes", "gh");
        assert!(issue_graph(&local, "local", "notes").is_err());
    }

    fn issue(n: u64) -> Issue {
        Issue {
            number: n,
            title: format!("issue {n}"),
            body: None,
            labels: Nodes::default(),
            blocked_by: Nodes::default(),
            parent: None,
            sub_issues: Nodes::default(),
        }
    }

    fn cook(issue: u64, state: TaskState, keys: &[&str]) -> Cook {
        Cook {
            issue,
            attempt: 1,
            id: format!("r-i{issue}"),
            agent: "claude".into(),
            state,
            keys: keys.iter().map(|k| (*k).to_owned()).collect(),
        }
    }

    fn state_of_item(items: &[Item], n: u64) -> Option<NextState> {
        items.iter().find(|i| i.number == n).map(|i| i.state)
    }

    #[test]
    fn a_re_cook_at_work_shows_over_the_done_first_attempt() {
        let attempt = |n: u32, state: TaskState| Cook {
            attempt: n,
            id: if n == 1 {
                "r-i12".into()
            } else {
                format!("r-i12-{n}")
            },
            ..cook(12, state, &[])
        };
        let shown = |cooks: &[Cook]| {
            classify(&[issue(12)], &[], cooks, &BTreeMap::new())
                .first()
                .map(|i| (i.state, i.task.clone().unwrap_or_default()))
        };
        // The working -2 listed before the done first (task folder order).
        assert_eq!(
            shown(&[attempt(2, TaskState::Working), attempt(1, TaskState::Done)]),
            Some((NextState::Cooking, "r-i12-2".into()))
        );
        // Both settled: the highest attempt.
        assert_eq!(
            shown(&[attempt(1, TaskState::Done), attempt(3, TaskState::Failed)]),
            Some((NextState::Cooking, "r-i12-3".into()))
        );
        assert_eq!(
            shown(&[attempt(3, TaskState::Done), attempt(1, TaskState::Failed)]),
            Some((NextState::Cooked, "r-i12-3".into()))
        );
    }

    #[test]
    fn classify_covers_each_state() {
        let mut tracking = issue(1);
        tracking.sub_issues.nodes = vec![
            NumState {
                number: 2,
                state: "CLOSED".into(),
            },
            NumState {
                number: 3,
                state: "OPEN".into(),
            },
        ];
        let mut blocked = issue(4);
        blocked.blocked_by.nodes = vec![NumState {
            number: 9,
            state: "OPEN".into(),
        }];
        let mut stacked = issue(5);
        stacked.blocked_by.nodes = vec![NumState {
            number: 6,
            state: "OPEN".into(),
        }];
        let issues = vec![
            tracking,
            issue(3),
            blocked,
            stacked,
            issue(6),
            issue(7),
            issue(8),
        ];
        let prs = vec![PullRequest {
            number: 70,
            is_draft: true,
            closing_issues_references: Nodes {
                nodes: vec![Num { number: 7 }],
            },
        }];
        let cooks = vec![
            cook(6, TaskState::Working, &["src/a.rs"]),
            cook(8, TaskState::Done, &[]),
        ];
        let mut named = BTreeMap::new();
        named.insert(3, BTreeSet::from(["src/a.rs".to_owned()]));
        let items = classify(&issues, &prs, &cooks, &named);
        assert_eq!(state_of_item(&items, 1), Some(NextState::Tracking));
        assert_eq!(state_of_item(&items, 3), Some(NextState::Overlap));
        assert_eq!(state_of_item(&items, 4), Some(NextState::Blocked));
        assert_eq!(state_of_item(&items, 5), Some(NextState::Stack));
        assert_eq!(state_of_item(&items, 6), Some(NextState::Cooking));
        assert_eq!(state_of_item(&items, 7), Some(NextState::Pr));
        // Its pull request is named, for the board's adopt key.
        assert_eq!(
            items.iter().find(|i| i.number == 7).and_then(Item::pr),
            Some(70)
        );
        assert_eq!(
            items.iter().find(|i| i.number == 6).and_then(Item::pr),
            None
        );
        assert_eq!(state_of_item(&items, 8), Some(NextState::Cooked));
        assert_eq!(
            items.iter().find(|i| i.number == 7).map(|i| i.why.as_str()),
            Some("PR #70 open (draft)")
        );
        assert_eq!(
            items.iter().find(|i| i.number == 1).map(|i| i.why.as_str()),
            Some("tracking issue: 1/2 done")
        );
    }

    #[test]
    fn ready_plan_work_sorts_first_in_plan_order() {
        let mut plan = issue(10);
        plan.sub_issues.nodes = vec![
            NumState {
                number: 12,
                state: "OPEN".into(),
            },
            NumState {
                number: 11,
                state: "OPEN".into(),
            },
        ];
        let mut a = issue(11);
        a.parent = Some(Num { number: 10 });
        let mut b = issue(12);
        b.parent = Some(Num { number: 10 });
        let items = classify(&[issue(2), plan, a, b], &[], &[], &BTreeMap::new());
        let order: Vec<u64> = items.iter().map(|i| i.number).collect();
        assert_eq!(order, [12, 11, 2, 10]);
        assert_eq!(
            items.first().map(|i| i.why.as_str()),
            Some("ready · part of #10")
        );
    }

    #[test]
    fn classify_of_nothing_is_empty() {
        assert!(classify(&[], &[], &[], &BTreeMap::new()).is_empty());
    }

    #[test]
    fn named_paths_finds_files_under_top_entries() {
        let tops = BTreeSet::from(["crates".to_owned(), "SPEC".to_owned()]);
        let body = "Change crates/fstp-api/src/views.rs:42 and (SPEC/05-x/y.md). See https://x.io/crates/a/b.rs, crates/no-file/ and other/z.rs.";
        let found = named_paths(body, &tops);
        assert_eq!(
            found,
            BTreeSet::from([
                "crates/fstp-api/src/views.rs".to_owned(),
                "SPEC/05-x/y.md".to_owned()
            ])
        );
        assert!(named_paths("", &tops).is_empty());
    }

    #[test]
    fn file_keys_need_a_file_name() {
        assert!(is_file_key("src/a.rs"));
        assert!(!is_file_key("src/a"));
        assert!(!is_file_key("a.rs"));
    }

    fn listed(number: u64, title: &str, state: NextState, why: &str) -> Item {
        Item {
            number,
            title: title.into(),
            labels: Vec::new(),
            parent: None,
            plan_pos: None,
            blockers: Vec::new(),
            state,
            why: why.into(),
            task: None,
            stack_on: None,
            overlaps: None,
            pr: None,
        }
    }

    #[test]
    fn the_list_groups_what_is_ready_and_suggests_the_best() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/h");
        let items = [
            listed(
                45,
                "Retry failed webhook deliveries",
                NextState::Ready,
                "ready · part of #40",
            ),
            listed(48, "Show the rate limit", NextState::Ready, "ready"),
            listed(
                46,
                "Alert on a backed-up queue",
                NextState::Blocked,
                "blocked by #45",
            ),
            listed(
                40,
                "Billing reliability",
                NextState::Tracking,
                "tracking issue: 0/3 done",
            ),
        ];
        assert_eq!(
            render(&look, &items, ""),
            "2 ready to cook · 2 waiting\n\
             \n\
             READY\n\
             \x20 #45  Retry failed webhook deliveries  part of #40\n\
             \x20 #48  Show the rate limit\n\
             WAITING\n\
             \x20 #46  Alert on a backed-up queue  blocked by #45\n\
             \x20 #40  Billing reliability         tracking issue: 0/3 done\n\
             \n\
             next: kitchn cook 45\n"
        );
    }

    #[test]
    fn nothing_ready_suggests_nothing_and_no_issue_says_so() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/h");
        let waiting = [listed(4, "Email the receipt", NextState::Pr, "PR #9 open")];
        assert_eq!(
            render(&look, &waiting, ""),
            "0 ready to cook · 1 waiting\n\nWAITING\n  #4  Email the receipt  PR #9 open\n"
        );
        assert_eq!(render(&look, &[], ""), "No open issues.\n");
    }

    #[test]
    fn a_narrow_terminal_cuts_titles_with_an_ellipsis() {
        let look = crate::human::Look {
            width: Some(40),
            ..crate::human::Look::plain("2026-12-18T15:00:00Z", "/h")
        };
        let long = [listed(
            45,
            "Retry failed webhook deliveries from the dashboard",
            NextState::Ready,
            "ready",
        )];
        assert!(
            render(&look, &long, "").contains("\n  #45  Retry failed webhook deliveries…\n"),
            "{}",
            render(&look, &long, "")
        );
    }

    #[test]
    fn the_suggestion_cooks_in_the_checkout_that_was_read() {
        let look = crate::human::Look::plain("2026-12-18T15:00:00Z", "/h");
        let items = [listed(45, "Retry", NextState::Ready, "ready")];
        assert!(
            render(&look, &items, " -C '/src/my shop'")
                .ends_with("\nnext: kitchn cook -C '/src/my shop' 45\n")
        );
    }
}
