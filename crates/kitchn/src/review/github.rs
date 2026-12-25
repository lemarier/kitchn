//! A pull request's review as GitHub has it: read in one query, and the
//! replies sent to it.

use anyhow::{Context, Result, bail};
use kitchn_core::TaskId;
use serde::Deserialize;

use super::{MAX_COMMENTS, NodeId, Place, Said, kept};
use crate::adopt::{one_line, printable};
use crate::code_host::CodeHost;

/// Everything said on a pull request: its latest hundred threads (what
/// opened each and its latest fifty comments), reviews and comments. A draft review is its author's alone.
const QUERY: &str = "query KitchnReview($o:String!,$n:String!,$p:Int!){repository(owner:$o,name:$n){pullRequest(number:$p){state
  reviewThreads(last:100){totalCount nodes{id isResolved isOutdated path line originalLine opening:comments(first:1){nodes{...Said}} comments(last:50){nodes{...Said}}}}
  reviews(last:100,states:[APPROVED,CHANGES_REQUESTED,COMMENTED,DISMISSED]){nodes{id url body state viewerDidAuthor author{...Who} comments{totalCount}}}
  comments(last:100){pageInfo{...Older} nodes{id url body viewerDidAuthor author{...Who}}}}}}
fragment Older on PageInfo{hasPreviousPage startCursor}
fragment Said on PullRequestReviewComment{id url body state viewerDidAuthor author{...Who}}
fragment Who on Actor{__typename login}";

/// A hundred of the page's comments before a cursor.
const OLDER: &str = "query KitchnOlder($o:String!,$n:String!,$p:Int!,$c:String!){repository(owner:$o,name:$n){pullRequest(number:$p){
  comments(last:100,before:$c){pageInfo{hasPreviousPage startCursor} nodes{id url body viewerDidAuthor author{__typename login}}}}}}";
/// The most pages [`older_reply`] goes back.
const MAX_OLDER: usize = 50;

const REPLY: &str = "mutation KitchnReply($t:ID!,$b:String!){addPullRequestReviewThreadReply(input:{pullRequestReviewThreadId:$t,body:$b}){comment{url}}}";
const RESOLVE: &str =
    "mutation KitchnResolve($t:ID!){resolveReviewThread(input:{threadId:$t}){thread{isResolved}}}";

/// What the marker of every reply kitchn posts starts with.
const MARK: &str = "<!-- kitchn-reply ";

/// The HTML comment kitchn's reply for `task` to `latest` ends with: how it
/// finds the reply again when GitHub's answer was lost.
pub fn marker(task: &TaskId, latest: &NodeId) -> String {
    format!("{MARK}{task} {latest} -->")
}

/// A pull request's review now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    /// Whether it is open.
    pub open: bool,
    /// The threads beyond those read.
    pub unread: u64,
    /// What may be a point.
    pub items: Vec<Item>,
    /// Where the page's comments before those read end, if there are any.
    pub older: Option<String>,
}

/// A thread, a review or a comment that may make a point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// What GitHub calls it.
    pub id: NodeId,
    /// Where it is.
    pub place: Place,
    /// The last comment in it that is not kitchn's.
    pub latest: NodeId,
    /// Its page.
    pub url: String,
    /// What was said, kitchn's replies left out.
    pub said: Vec<Said>,
    /// Whether its thread is resolved.
    pub resolved: bool,
    /// kitchn's reply to `latest`, by its page, when it is there.
    pub reply: Option<String>,
}

#[derive(Deserialize)]
struct Answer {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    repository: Option<Repository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    pull_request: Option<Pull>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    state: PullState,
    review_threads: Threads,
    reviews: Nodes<Comment>,
    comments: Page,
}

/// Comments of the pull request's page.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    page_info: PageInfo,
    nodes: Vec<Comment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_previous_page: bool,
    start_cursor: Option<String>,
}

impl PageInfo {
    fn older(self) -> Option<String> {
        self.start_cursor.filter(|_| self.has_previous_page)
    }
}

#[derive(Deserialize)]
struct OlderAnswer {
    data: OlderData,
}

#[derive(Deserialize)]
struct OlderData {
    repository: Option<OlderRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OlderRepository {
    pull_request: Option<OlderPull>,
}

#[derive(Deserialize)]
struct OlderPull {
    comments: Page,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum PullState {
    Open,
    Closed,
    Merged,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Threads {
    total_count: u64,
    nodes: Vec<Thread>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    id: String,
    is_resolved: bool,
    is_outdated: bool,
    path: String,
    line: Option<u64>,
    original_line: Option<u64>,
    /// Its first comment, which a long thread's latest leave out.
    opening: Nodes<Comment>,
    comments: Nodes<Comment>,
}

/// A comment, in a thread or on the page, or a review's own text.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    id: String,
    url: String,
    body: String,
    #[serde(default)]
    state: Option<State>,
    viewer_did_author: bool,
    author: Option<Actor>,
    /// A review's comments in threads.
    #[serde(default)]
    comments: Option<Total>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum State {
    /// A comment of a draft review.
    Pending,
    Submitted,
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Total {
    total_count: u64,
}

#[derive(Deserialize)]
struct Actor {
    #[serde(rename = "__typename")]
    kind: String,
    login: String,
}

impl Comment {
    /// Whether it is a reply kitchn posted: its marker counts only under
    /// the account kitchn posts with.
    fn is_ours(&self) -> bool {
        self.viewer_did_author && self.body.contains(MARK)
    }

    fn by_bot(&self) -> bool {
        self.author.as_ref().is_some_and(|a| a.kind == "Bot")
    }

    fn said(&self) -> Said {
        Said {
            author: self
                .author
                .as_ref()
                .map_or_else(|| "ghost".to_owned(), |a| one_line(&printable(&a.login))),
            text: kept(&self.body),
        }
    }
}

/// Whether a bot's text only sums up, walks through or acknowledges: it
/// carries no finding of its own. Anything else is a point, for the cook to
/// judge.
fn recaps(text: &str) -> bool {
    let text = text.to_lowercase();
    // CodeRabbit puts the findings it cannot place on a line in here.
    if text.contains("outside diff range") {
        return false;
    }
    [
        "auto-generated comment: summarize by",
        "auto-generated reply by",
        "## walkthrough",
        "actionable comments posted: 0",
        "didn't find any major issues",
        "no issues found",
    ]
    .iter()
    .any(|w| text.contains(w))
}

/// Whether a review's own text may make a point. A bot's that came with
/// comments in threads repeats them.
fn review_counts(r: &Comment) -> bool {
    let threads = r.comments.as_ref().map_or(0, |c| c.total_count);
    let outside = r.body.to_lowercase().contains("outside diff range");
    let dismissed = r.state == Some(State::Dismissed);
    !dismissed && (!r.by_bot() || ((threads == 0 || outside) && !recaps(&r.body)))
}

fn thread_item(t: &Thread, task: &TaskId) -> Result<Option<Item>> {
    let latest_nodes = &t.comments.nodes;
    let shown: Vec<&Comment> = t
        .opening
        .nodes
        .iter()
        .filter(|o| latest_nodes.iter().all(|c| c.id != o.id))
        .chain(latest_nodes)
        .filter(|c| c.state != Some(State::Pending))
        .collect();
    let theirs: Vec<&Comment> = shown.iter().copied().filter(|c| !c.is_ours()).collect();
    let (Some(first), Some(last)) = (theirs.first(), theirs.last()) else {
        return Ok(None);
    };
    let latest = NodeId::new(&last.id)?;
    let mark = marker(task, &latest);
    let late = theirs
        .len()
        .saturating_sub(MAX_COMMENTS.saturating_sub(1))
        .max(1);
    Ok(Some(Item {
        id: NodeId::new(&t.id)?,
        place: Place::Thread {
            path: one_line(&printable(&t.path)),
            line: t.line.or(t.original_line),
            outdated: t.is_outdated,
        },
        url: first.url.clone(),
        said: std::iter::once(first)
            .chain(theirs.iter().skip(late))
            .map(|c| c.said())
            .collect(),
        resolved: t.is_resolved,
        reply: shown
            .iter()
            .find(|c| c.is_ours() && c.body.contains(&mark))
            .map(|c| c.url.clone()),
        latest,
    }))
}

/// `c`, a review's text or a comment on the page, as an item; `page` holds
/// the page's comments, where its reply would be.
fn page_item(c: &Comment, place: Place, page: &[Comment], task: &TaskId) -> Result<Item> {
    let id = NodeId::new(&c.id)?;
    let mark = marker(task, &id);
    Ok(Item {
        place,
        url: c.url.clone(),
        said: vec![c.said()],
        resolved: false,
        reply: page
            .iter()
            .find(|c| c.is_ours() && c.body.contains(&mark))
            .map(|c| c.url.clone()),
        latest: id.clone(),
        id,
    })
}

/// GitHub's answer to [`QUERY`].
pub(super) fn parse(text: &str, task: &TaskId) -> Result<Live> {
    let answer: Answer = serde_json::from_str(text).context("reading GitHub's answer")?;
    let pull = answer
        .data
        .repository
        .and_then(|r| r.pull_request)
        .context("GitHub has no such pull request")?;
    let read = u64::try_from(pull.review_threads.nodes.len()).unwrap_or(u64::MAX);
    let unread = pull.review_threads.total_count.saturating_sub(read);
    let mut items = Vec::new();
    for t in &pull.review_threads.nodes {
        items.extend(thread_item(t, task)?);
    }
    let page = &pull.comments.nodes;
    for r in &pull.reviews.nodes {
        if review_counts(r) && !kept(&r.body).is_empty() {
            items.push(page_item(r, Place::Review, page, task)?);
        }
    }
    for c in page {
        let recap = c.by_bot() && recaps(&c.body);
        if !recap && !c.is_ours() && !kept(&c.body).is_empty() {
            items.push(page_item(c, Place::Comment, page, task)?);
        }
    }
    Ok(Live {
        open: pull.state == PullState::Open,
        unread,
        items,
        older: pull.comments.page_info.older(),
    })
}

/// Reads the review of pull request `number`, whose replies kitchn posts
/// for `task`.
///
/// # Errors
/// When this is not GitHub, it does not answer (its rate limit included) or
/// the answer does not read.
pub fn read(host: &CodeHost, number: u64, task: &TaskId) -> Result<Live> {
    let CodeHost::GitHub { slug, .. } = host else {
        bail!("kitchn reads reviews on GitHub only for now");
    };
    let (owner, name) = slug.split_once('/').context("odd repository name")?;
    let text = host
        .gh_api(&[
            "graphql",
            "-f",
            &format!("o={owner}"),
            "-f",
            &format!("n={name}"),
            "-F",
            &format!("p={number}"),
            "-f",
            &format!("query={QUERY}"),
        ])
        .with_context(|| format!("reading #{number}'s review"))?;
    parse(&text, task)
}

/// kitchn's reply on the page of pull request `number` that ends with
/// `mark`, by its page, looked for in every comment before `cursor`. A
/// thread needs no such search: a reply older than its latest comments has
/// others' words after it, which open its point again.
///
/// # Errors
/// When GitHub does not answer, or there are more pages than kitchn reads:
/// whether the reply is there stays unknown.
pub fn older_reply(
    host: &CodeHost,
    number: u64,
    cursor: &str,
    mark: &str,
) -> Result<Option<String>> {
    let CodeHost::GitHub { slug, .. } = host else {
        bail!("kitchn reads reviews on GitHub only for now");
    };
    let (owner, name) = slug.split_once('/').context("odd repository name")?;
    let mut cursor = cursor.to_owned();
    for _ in 0..MAX_OLDER {
        let text = host
            .gh_api(&[
                "graphql",
                "-f",
                &format!("o={owner}"),
                "-f",
                &format!("n={name}"),
                "-F",
                &format!("p={number}"),
                "-f",
                &format!("c={cursor}"),
                "-f",
                &format!("query={OLDER}"),
            ])
            .with_context(|| format!("reading #{number}'s older comments"))?;
        let answer: OlderAnswer = serde_json::from_str(&text).context("reading GitHub's answer")?;
        let page = answer
            .data
            .repository
            .and_then(|r| r.pull_request)
            .context("GitHub has no such pull request")?
            .comments;
        let found = page
            .nodes
            .iter()
            .find(|c| c.is_ours() && c.body.contains(mark));
        if let Some(c) = found {
            return Ok(Some(c.url.clone()));
        }
        match page.page_info.older() {
            Some(c) => cursor = c,
            None => return Ok(None),
        }
    }
    bail!("#{number} has too many comments to look for an earlier reply in")
}

/// Runs a mutation with its fields and gives the text at `path` in its
/// answer.
fn mutate(host: &CodeHost, query: &str, fields: &[String], path: &str) -> Result<String> {
    let query = format!("query={query}");
    let mut args = vec!["graphql", "-f", query.as_str()];
    for f in fields {
        args.extend(["-f", f.as_str()]);
    }
    let text = host.gh_api_write(&args)?;
    let v: serde_json::Value = serde_json::from_str(&text).context("reading GitHub's answer")?;
    let at = v
        .pointer(path)
        .with_context(|| format!("GitHub's answer has no {path}"))?;
    Ok(at.as_str().map_or_else(|| at.to_string(), str::to_owned))
}

/// Replies `body` in thread `thread`; the reply's page. Outward-facing: run
/// it only on the owner's yes.
///
/// # Errors
/// When `gh` fails (the reply may be there all the same) or its answer names
/// no reply.
pub fn reply(host: &CodeHost, thread: &NodeId, body: &str) -> Result<String> {
    mutate(
        host,
        REPLY,
        &[format!("t={thread}"), format!("b={body}")],
        "/data/addPullRequestReviewThreadReply/comment/url",
    )
}

/// Resolves thread `thread`; resolving a resolved one changes nothing.
/// Outward-facing, as [`reply`].
///
/// # Errors
/// When `gh` fails or GitHub did not resolve it.
pub fn resolve(host: &CodeHost, thread: &NodeId) -> Result<()> {
    let done = mutate(
        host,
        RESOLVE,
        &[format!("t={thread}")],
        "/data/resolveReviewThread/thread/isResolved",
    )?;
    if done != "true" {
        bail!("GitHub did not resolve the thread");
    }
    Ok(())
}

/// Comments `body` on the page of pull request `number`; the comment's
/// page. Outward-facing, as [`reply`].
///
/// # Errors
/// As [`reply`].
pub fn comment(host: &CodeHost, number: u64, body: &str) -> Result<String> {
    let CodeHost::GitHub { slug, .. } = host else {
        bail!("kitchn replies on GitHub only for now");
    };
    let text = host.gh_api_write(&[
        "--method",
        "POST",
        &format!("repos/{slug}/issues/{number}/comments"),
        "-f",
        &format!("body={body}"),
    ])?;
    let v: serde_json::Value = serde_json::from_str(&text).context("reading GitHub's answer")?;
    v.get("html_url")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .context("GitHub's answer names no comment")
}
