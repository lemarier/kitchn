//! What GitHub says about a repository, read once a tick and shared: one
//! GraphQL query asks for the default branch's checks and for every open or
//! attached pull request's checks, review, mergeability and how much was said
//! on it ([`Activity`]), and the answer
//! is kept in the house with when it was read. The heartbeat, the board and
//! the watcher read that copy, so ten pull requests cost the one request
//! that one does.
//!
//! `github/status/<owner>/<name>.json` holds it. Whoever finds it too old
//! ([`Freshness`]) reads GitHub again, holding that repository's lock: of
//! several at once one asks, and the others find its answer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, Role, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::ci::{Check, Checks};
use crate::code_host::{Change, CodeHost};
use crate::github_budget::{self, Heard, Paused};
use crate::util::now_secs;

/// How often the watcher's heartbeat runs (`watch.lua`): how old the copy
/// gets while it does.
pub const TICK_SECS: u64 = 300;

/// The heartbeat's timer drifts by seconds: it reads again a little early,
/// or it would find its own last read just short of a tick old.
const TICK_SLACK_SECS: u64 = 30;

/// How often the owner's own "ask now" (the board's `g`) reaches GitHub.
const ASKED_SECS: u64 = 60;

/// The longest GitHub may take to answer; the repository's lock is held
/// meanwhile.
const LIMIT: Duration = Duration::from_secs(60);

/// The most open pull requests read each tick, the latest updated: more in
/// one query and GitHub times out on repositories with many checks.
/// Attached ones are read whatever their number.
const OPEN_LIMIT: usize = 50;

/// The most attached pull requests, and branches looked up, in one query;
/// more take another ([`Wants::batches`]).
const NAMED_LIMIT: usize = 100;

/// The most changed files read of each pull request. They make the query
/// cost GitHub 2 points instead of 1, and take no longer (measured on fifty
/// open pull requests).
const FILES_LIMIT: usize = 100;

/// How long a pull request asked about by number stays in the query.
const ASKED_FOR_SECS: u64 = 24 * 3600;

/// How old a copy its reader takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// The heartbeat's: this tick's.
    Tick,
    /// The owner asked to read it now.
    Asked,
    /// `kitchn ci`'s: a tick old at most, so that whoever follows checks
    /// asks GitHub no more often than the heartbeat, and nothing while it
    /// runs.
    Follower,
}

impl Freshness {
    /// The age, in seconds, at which GitHub is asked again.
    pub const fn max_age(self) -> u64 {
        match self {
            Self::Tick => TICK_SECS - TICK_SLACK_SECS,
            Self::Asked => ASKED_SECS,
            Self::Follower => TICK_SECS,
        }
    }

    /// Whether a read that failed counts as one: the heartbeat runs once a
    /// tick whatever happens, and another's failure must not cost it its
    /// turn; anyone else waits as after an answer.
    const fn heeds_failures(self) -> bool {
        match self {
            Self::Tick => false,
            Self::Asked | Self::Follower => true,
        }
    }
}

/// A branch and its head's checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Branch {
    /// Its name.
    pub name: String,
    /// The commit it is at.
    pub head: String,
    /// That commit's checks.
    pub checks: Checks,
}

/// A pull request, with where it comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pull {
    /// What the board shows of it.
    pub change: Change,
    /// Its branch.
    pub branch: String,
    /// Whether that branch is in a fork.
    pub fork: bool,
    /// The branch it goes into.
    #[serde(default)]
    pub base: String,
    /// The files it changes, the first [`FILES_LIMIT`]: `change.size` says
    /// how many there are.
    #[serde(default)]
    pub files: Vec<String>,
    /// When it last changed, in seconds since 1970, when GitHub said.
    #[serde(default)]
    pub updated_at: Option<u64>,
    /// What was said on it.
    #[serde(default)]
    pub activity: Activity,
}

/// How much was said on a pull request, and the last of it: when it moves
/// there is something new to read ([`crate::review`]), and nothing is read
/// before. A reply in a review thread counts as a review, as GitHub has it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Activity {
    /// Its submitted reviews.
    pub reviews: u64,
    /// The last of them, by its id.
    pub last_review: Option<String>,
    /// The comments on its page.
    pub comments: u64,
    /// The last of them, by its id.
    pub last_comment: Option<String>,
}

impl Activity {
    /// Whether nobody said anything.
    #[must_use]
    pub const fn is_silent(&self) -> bool {
        self.reviews == 0 && self.comments == 0
    }
}

/// One read of a repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// When it was read, in seconds since 1970.
    pub read_at: u64,
    /// The default branch; none in an empty repository.
    pub default_branch: Option<Branch>,
    /// The pull requests read, by number: `None` for a number GitHub has
    /// no pull request for.
    pub pulls: BTreeMap<u64, Option<Pull>>,
    /// The latest pull request of each branch looked up, if it has one.
    pub by_branch: BTreeMap<String, Option<u64>>,
}

impl Status {
    /// Pull request `number`, when it was read and exists.
    #[must_use]
    pub fn pull(&self, number: u64) -> Option<&Pull> {
        self.pulls.get(&number)?.as_ref()
    }

    /// Its age at `now`; `None` when it was read after `now` (the clock
    /// was set back), which is no age to trust.
    #[must_use]
    pub const fn age(&self, now: u64) -> Option<u64> {
        now.checked_sub(self.read_at)
    }
}

/// A read GitHub did not answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Failed {
    at: u64,
    why: String,
    /// Whether the account was paused: its budget knows until when, so this
    /// holds no later read back.
    #[serde(default)]
    paused: bool,
}

/// The file: the last answer, the last failure since, and what the next
/// query takes along.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Stored {
    status: Option<Status>,
    /// Pull requests asked about by number, and when.
    asked: BTreeMap<u64, u64>,
    /// The last read, when it failed.
    failed: Option<Failed>,
}

impl Stored {
    /// Has the next queries take pull request `number` along, and drops
    /// those nobody asked about for a day. Whether anything changed: a
    /// follower asks every few seconds, and an hour's precision is enough.
    fn ask_for(&mut self, number: u64, now: u64) -> bool {
        let missing = self
            .status
            .as_ref()
            .is_some_and(|s| s.pulls.get(&number) == Some(&None));
        let since = |at: u64| now.checked_sub(at);
        let noted = self
            .asked
            .get(&number)
            .is_some_and(|at| since(*at).is_some_and(|age| age < 3600));
        if missing || noted {
            return false;
        }
        self.asked
            .retain(|_, at| since(*at).is_some_and(|age| age < ASKED_FOR_SECS));
        self.asked.insert(number, now);
        true
    }
}

/// What a reader gets: the copy, and why it is not as fresh as asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reading {
    /// The last answer, if there was one.
    pub status: Option<Status>,
    /// Why GitHub gave no newer one.
    pub trouble: Option<String>,
}

/// What a query names besides the open pull requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Wants {
    /// Pull requests, whatever their state.
    numbers: BTreeSet<u64>,
    /// Branches whose pull request nobody attached yet, or that a cook is
    /// stacked on.
    branches: BTreeSet<String>,
}

impl Wants {
    /// What the open tasks of repository `slug` need: the pull requests of
    /// cooks and reviews not known to have ended, and the pushed branches
    /// of cooks without one.
    fn of(tasks: &[TaskMeta], slug: &str, pushed: impl Fn(&Path, &str) -> bool) -> Self {
        let mut wants = Self::default();
        for m in tasks.iter().filter(|m| m.repo == slug) {
            let ended = match m.role {
                Role::Cook => m.extra_str("ci_state").as_deref() == Some("closed"),
                Role::Expediter => m.extra.contains_key(crate::desk::CHANGE_ENDED),
                Role::Commis | Role::Gardener | Role::Inspector | Role::Drafter => continue,
            };
            // Merged or closed, the one below asks for a restack.
            // It is found by its branch until its number is known, whether or
            // not this checkout has the branch.
            if let Some(below) = crate::stack::of(m).filter(|_| !ended) {
                match below.pr {
                    Some(n) => {
                        wants.numbers.insert(n);
                    }
                    None => {
                        wants.branches.insert(below.branch);
                    }
                }
            }
            match (m.pr, m.branch.as_deref()) {
                (Some(n), _) if !ended => {
                    wants.numbers.insert(n);
                }
                (None, Some(b)) if m.role == Role::Cook && pushed(&m.root, b) => {
                    wants.branches.insert(b.to_owned());
                }
                (Some(_) | None, _) => {}
            }
        }
        wants
    }

    /// What each query names: [`NAMED_LIMIT`] of each at most, in as many
    /// queries as that takes, so that none is left out. Always one, for the
    /// default branch and the open pull requests.
    fn batches(&self) -> Vec<(Vec<u64>, Vec<&str>)> {
        let numbers: Vec<u64> = self.numbers.iter().copied().collect();
        let branches: Vec<&str> = self.branches.iter().map(String::as_str).collect();
        let mut numbers = numbers.chunks(NAMED_LIMIT);
        let mut branches = branches.chunks(NAMED_LIMIT);
        let mut batches = Vec::new();
        loop {
            let batch = (numbers.next(), branches.next());
            if batch == (None, None) && !batches.is_empty() {
                return batches;
            }
            let (n, b) = batch;
            batches.push((
                n.unwrap_or_default().to_vec(),
                b.unwrap_or_default().to_vec(),
            ));
        }
    }
}

/// Reads `host`'s repository: the house's copy when it is fresh enough,
/// else GitHub's answer, kept for the next reader. The reads of the next
/// day take pull request `asking` along, whatever its state.
///
/// # Errors
/// When `host` is not GitHub, or the house cannot be read or written.
/// GitHub not answering is no error: [`Reading::trouble`] says so.
pub fn read(
    home: &Home,
    host: &CodeHost,
    fresh: Freshness,
    asking: Option<u64>,
) -> Result<Reading> {
    let CodeHost::GitHub { slug, gh } = host else {
        bail!("{} is not on GitHub", host.repo());
    };
    let file = file_of(home, slug)?;
    let now = now_secs();
    read_with(
        &file,
        fresh,
        now,
        asking,
        || {
            let (open, _) = home.open_tasks()?;
            Ok(Wants::of(&open, slug, |root, branch| {
                crate::heartbeat::pushed_head(root, branch).is_some()
            }))
        },
        |wants| ask(slug, wants, now, |fields| send(host, gh, fields)),
    )
}

/// [`read`] of `file` at `now`, with what the tasks want and GitHub as
/// functions.
fn read_with(
    file: &Path,
    fresh: Freshness,
    now: u64,
    asking: Option<u64>,
    wants: impl FnOnce() -> Result<Wants>,
    fetch: impl FnOnce(&Wants) -> Result<Status>,
) -> Result<Reading> {
    let _lock = lock(file)?;
    let mut stored = load(file)?;
    if let Some(n) = asking
        && stored.ask_for(n, now)
    {
        replace(file, &stored)?;
    }
    let recent = |age: Option<u64>| age.is_some_and(|age| age < fresh.max_age());
    if recent(stored.status.as_ref().and_then(|s| s.age(now))) {
        // A read that failed since is said: an answer clears it.
        return Ok(Reading {
            status: stored.status,
            trouble: stored.failed.map(|f| f.why),
        });
    }
    if let Some(f) = stored.failed.as_ref()
        && fresh.heeds_failures()
        && !f.paused
        && recent(now.checked_sub(f.at))
    {
        return Ok(Reading {
            trouble: Some(f.why.clone()),
            status: stored.status,
        });
    }
    let mut wants = wants()?;
    wants.numbers.extend(stored.asked.keys());
    let trouble = match fetch(&wants) {
        Ok(status) => {
            // No use asking again for what does not exist.
            stored
                .asked
                .retain(|n, _| status.pulls.get(n) != Some(&None));
            stored.status = Some(status);
            stored.failed = None;
            None
        }
        Err(e) => {
            let paused = e.is::<Paused>();
            let why = if paused {
                e.to_string()
            } else {
                format!("GitHub did not answer: {e:#}")
            };
            stored.failed = Some(Failed {
                at: now,
                why: why.clone(),
                paused,
            });
            Some(why)
        }
    };
    replace(file, &stored)?;
    Ok(Reading {
        status: stored.status,
        trouble,
    })
}

/// The file `slug`'s copy is in. GitHub names ignore case.
fn file_of(home: &Home, slug: &str) -> Result<PathBuf> {
    if !crate::identity::valid_slug(slug) {
        bail!("{slug:?} is not a GitHub repository's name");
    }
    Ok(home
        .root()
        .join("github")
        .join("status")
        .join(format!("{}.json", slug.to_ascii_lowercase())))
}

/// Holds `file`'s lock until dropped.
pub(crate) fn lock(file: &Path) -> Result<fs::File> {
    let path = file.with_extension("lock");
    if let Some(dir) = path.parent() {
        kitchn_core::private::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let lock = kitchn_core::private::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    lock.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(lock)
}

/// What `file` holds; nothing when there is none, or when it does not
/// read, which is said: it is a copy, and the next answer replaces it.
fn load(file: &Path) -> Result<Stored> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(serde_json::from_str(&text).unwrap_or_else(|e| {
            crate::human::warn(&format!(
                "{} does not read ({e}): GitHub is asked again",
                file.display()
            ));
            Stored::default()
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Stored::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

/// Replaces `file` with `content` whole; its [`lock`] is held.
pub(crate) fn replace(file: &Path, content: &impl Serialize) -> Result<()> {
    let tmp = file.with_extension("json.tmp");
    kitchn_core::private::write(&tmp, serde_json::to_string(content)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, file).with_context(|| format!("writing {}", file.display()))
}

/// Asks GitHub, in one query unless the tasks name more than it takes.
/// `send` runs one with its fields and gives the answer. When any fails the
/// whole read does: a status half old would be dated as new.
fn ask(
    slug: &str,
    wants: &Wants,
    now: u64,
    mut send: impl FnMut(&[String]) -> Result<String>,
) -> Result<Status> {
    let (owner, name) = slug.split_once('/').context("odd repository name")?;
    let mut status = Status::default();
    for (i, (numbers, branches)) in wants.batches().into_iter().enumerate() {
        let mut fields = vec![format!("o={owner}"), format!("n={name}")];
        fields.extend(
            branches
                .iter()
                .enumerate()
                .map(|(i, b)| format!("b{i}={b}")),
        );
        let lead = i == 0;
        fields.push(format!("query={}", query(&numbers, branches.len(), lead)));
        let more = parse(&send(&fields)?, &branches, now)?;
        if lead {
            status = more;
        } else {
            status.pulls.extend(more.pulls);
            status.by_branch.extend(more.by_branch);
        }
    }
    Ok(status)
}

/// Sends one query through `gh`, keeping the account's budget.
fn send(host: &CodeHost, gh: &crate::account::Gh, fields: &[String]) -> Result<String> {
    github_budget::check_status(gh)?;
    let mut args = vec![
        "api",
        "-i",
        "--hostname",
        crate::code_host::GITHUB_HOST,
        "graphql",
    ];
    for f in fields {
        args.extend(["-f", f.as_str()]);
    }
    let out = host.gh_output(&args, LIMIT)?;
    // A number with no pull request makes gh fail with the rest answered:
    // the answer says more than the exit code.
    let (text, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let answer = Heard::read(&text);
    github_budget::heard(gh, &answer, &stderr)?;
    if answer.body.trim().is_empty() {
        bail!("{}", stderr.trim());
    }
    Ok(answer.body.to_owned())
}

/// The query for the default branch and the open pull requests (in the
/// `lead` one of several), the pull requests named
/// in `numbers`, and the pull request of each of `branches` branches
/// (`$b0`, `$b1`…).
fn query(numbers: &[u64], branches: usize, lead: bool) -> String {
    let mut q = String::from("query KitchnStatus($o:String!,$n:String!");
    // Writing to a String does not fail.
    for i in 0..branches {
        let _ = write!(q, ",$b{i}:String!");
    }
    q.push_str("){repository(owner:$o,name:$n){");
    if lead {
        let _ = write!(
            q,
            "
  defaultBranchRef{{name target{{oid ... on Commit{{statusCheckRollup{{...Rollup}}}}}}}}
  pullRequests(states:OPEN,first:{OPEN_LIMIT},orderBy:{{field:UPDATED_AT,direction:DESC}}){{nodes{{...Pull}}}}"
        );
    }
    for n in numbers {
        let _ = write!(q, "\n  p{n}:pullRequest(number:{n}){{...Pull}}");
    }
    for i in 0..branches {
        let _ = write!(
            q,
            "\n  b{i}:pullRequests(headRefName:$b{i},first:1,orderBy:{{field:CREATED_AT,direction:DESC}}){{nodes{{...Pull}}}}"
        );
    }
    let _ = write!(
        q,
        "}}}}
fragment Files on PullRequest{{files(first:{FILES_LIMIT}){{nodes{{path}}}}}}"
    );
    q.push_str(
        "
fragment Pull on PullRequest{number title url state isDraft headRefOid headRefName isCrossRepository
  baseRefName updatedAt ...Files reviewDecision mergeable additions deletions changedFiles
  latestReviews(first:20){nodes{author{login} state}} statusCheckRollup{...Rollup}
  reviews(last:1,states:[APPROVED,CHANGES_REQUESTED,COMMENTED,DISMISSED]){totalCount nodes{id}}
  comments(last:1){totalCount nodes{id}}}
fragment Rollup on StatusCheckRollup{state contexts(first:100){totalCount nodes{
  ... on CheckRun{name status conclusion detailsUrl} ... on StatusContext{context state targetUrl}}}}",
    );
    q
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

/// GitHub's own summary of a commit's checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum RollupState {
    Success,
    Failure,
    Error,
    Pending,
    Expected,
}

#[derive(Deserialize)]
struct Rollup {
    state: RollupState,
    contexts: Contexts,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contexts {
    total_count: usize,
    nodes: Vec<Check>,
}

impl Rollup {
    /// The checks counted. Of more than the hundred read, the rest is
    /// known by GitHub's summary alone: a failure or a run among them is
    /// said, never counted as passed.
    fn checks(self, page: &str) -> Checks {
        let mut checks = Checks::of(&self.contexts.nodes);
        let unread = self
            .contexts
            .total_count
            .saturating_sub(self.contexts.nodes.len());
        if unread == 0 {
            return checks;
        }
        let mut passed = unread;
        match self.state {
            RollupState::Failure | RollupState::Error if checks.failed.is_empty() => {
                checks
                    .failed
                    .push(("a check past the first 100".into(), page.to_owned()));
                passed = passed.saturating_sub(1);
            }
            RollupState::Pending | RollupState::Expected if checks.running == 0 => {
                checks.running = 1;
                passed = passed.saturating_sub(1);
            }
            RollupState::Failure
            | RollupState::Error
            | RollupState::Pending
            | RollupState::Expected
            | RollupState::Success => {}
        }
        checks.passed = checks.passed.saturating_add(passed);
        checks
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefNode {
    name: String,
    target: Target,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    oid: String,
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullNode {
    number: u64,
    title: String,
    url: String,
    state: String,
    is_draft: bool,
    head_ref_oid: String,
    head_ref_name: String,
    is_cross_repository: bool,
    base_ref_name: String,
    updated_at: String,
    files: Option<Nodes<FileNode>>,
    review_decision: Option<String>,
    mergeable: String,
    additions: u64,
    deletions: u64,
    changed_files: u64,
    latest_reviews: Option<Nodes<crate::ci::Review>>,
    status_check_rollup: Option<Rollup>,
    /// The submitted ones: a draft review is its author's alone.
    reviews: Option<Tail>,
    comments: Option<Tail>,
}

/// How many a list holds, and its last.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tail {
    total_count: u64,
    nodes: Vec<Id>,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

impl Tail {
    fn last(self) -> Option<String> {
        self.nodes.into_iter().next_back().map(|n| n.id)
    }
}

#[derive(Deserialize)]
struct FileNode {
    path: String,
}

impl PullNode {
    fn pull(self, read_at: &str) -> Pull {
        let checks = self
            .status_check_rollup
            .map(|r| r.checks(&format!("{}/checks", self.url)))
            .unwrap_or_default();
        let reviews = self.reviews.unwrap_or_default();
        let comments = self.comments.unwrap_or_default();
        Pull {
            branch: self.head_ref_name,
            fork: self.is_cross_repository,
            base: self.base_ref_name,
            updated_at: crate::util::unix_from_utc(&self.updated_at),
            files: self
                .files
                .into_iter()
                .flat_map(|f| f.nodes)
                .map(|f| f.path)
                .collect(),
            activity: Activity {
                reviews: reviews.total_count,
                last_review: reviews.last(),
                comments: comments.total_count,
                last_comment: comments.last(),
            },
            change: Change {
                number: self.number,
                title: self.title,
                url: self.url,
                state: if self.is_draft && self.state == "OPEN" {
                    "draft".into()
                } else {
                    self.state
                },
                review: self.review_decision.unwrap_or_default(),
                mergeable: self.mergeable,
                size: (self.additions, self.deletions, self.changed_files),
                passed: checks.passed,
                running: checks.running,
                failed: checks.failed,
                reviews: self
                    .latest_reviews
                    .into_iter()
                    .flat_map(|r| r.nodes)
                    .map(crate::ci::Review::said)
                    .collect(),
                head: self.head_ref_oid,
                checked_at: read_at.to_owned(),
            },
        }
    }
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    data: Option<Data>,
    #[serde(default)]
    errors: Vec<QueryError>,
    /// An HTTP error's own message.
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct Data {
    #[serde(default)]
    repository: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Deserialize)]
struct QueryError {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    path: Vec<serde_json::Value>,
    #[serde(default)]
    message: String,
}

impl QueryError {
    /// The pull request it says does not exist, if that is all it says.
    fn missing_pull(&self) -> Option<u64> {
        if self.kind.as_deref() != Some("NOT_FOUND") {
            return None;
        }
        match self.path.as_slice() {
            [_, field] => field.as_str()?.strip_prefix('p')?.parse().ok(),
            _ => None,
        }
    }
}

/// GitHub's answer to [`query`] for `branches`, read at `now`.
///
/// Part of an answer is not one: a field GitHub left out with an error (it
/// timed out, the account may not read checks) would read as "no checks",
/// so only a named pull request that does not exist is taken as said.
fn parse(text: &str, branches: &[&str], now: u64) -> Result<Status> {
    let answer: Answer = serde_json::from_str(text).context("reading GitHub's answer")?;
    let mut status = Status {
        read_at: now,
        ..Status::default()
    };
    for e in &answer.errors {
        match e.missing_pull() {
            Some(n) => {
                status.pulls.insert(n, None);
            }
            None => bail!("{}", e.message),
        }
    }
    let Some(fields) = answer.data.and_then(|d| d.repository) else {
        bail!(
            "{}",
            answer
                .message
                .unwrap_or_else(|| "the answer names no repository".into())
        );
    };
    let at = crate::util::utc_from_unix(now);
    for (key, value) in fields {
        if key == "defaultBranchRef" {
            let branch: Option<RefNode> =
                serde_json::from_value(value).context("reading the default branch")?;
            status.default_branch = branch.map(|b| Branch {
                name: b.name,
                head: b.target.oid,
                checks: b
                    .target
                    .status_check_rollup
                    .map(|r| r.checks(""))
                    .unwrap_or_default(),
            });
        } else if key == "pullRequests" {
            let open: Nodes<PullNode> =
                serde_json::from_value(value).context("reading the open pull requests")?;
            for p in open.nodes {
                status.pulls.insert(p.number, Some(p.pull(&at)));
            }
        } else if let Some(i) = key.strip_prefix('b').and_then(|i| i.parse::<usize>().ok()) {
            let branch = branches.get(i).context("a branch nobody asked about")?;
            let found: Nodes<PullNode> =
                serde_json::from_value(value).context("reading a branch's pull request")?;
            let latest = found.nodes.into_iter().next();
            status
                .by_branch
                .insert((*branch).to_owned(), latest.as_ref().map(|p| p.number));
            if let Some(p) = latest {
                status.pulls.insert(p.number, Some(p.pull(&at)));
            }
        } else if key.starts_with('p') && !value.is_null() {
            let p: PullNode = serde_json::from_value(value).context("reading a pull request")?;
            status.pulls.insert(p.number, Some(p.pull(&at)));
        }
    }
    Ok(status)
}

/// This heartbeat's copy of each GitHub repository with an open task.
#[derive(Debug, Default)]
pub struct Tick(BTreeMap<String, Status>);

impl Tick {
    /// Reads each repository of `open` once. One GitHub did not answer for
    /// is said and left out: an old copy would be news already acted on.
    #[must_use]
    pub fn read(home: &Home, open: &[TaskMeta]) -> Self {
        let mut seen: BTreeMap<String, Option<Status>> = BTreeMap::new();
        for meta in open {
            if seen.contains_key(&meta.repo) || !on_github(&meta.repo) {
                continue;
            }
            let host = crate::ci::host_for(home, meta);
            let status = match read(home, &host, Freshness::Tick, None) {
                Ok(Reading {
                    status,
                    trouble: None,
                }) => status,
                Ok(Reading {
                    trouble: Some(why), ..
                }) => {
                    eprintln!("kitchn heartbeat: {}: {why}", meta.repo);
                    None
                }
                Err(e) => {
                    eprintln!("kitchn heartbeat: {}: {e:#}", meta.repo);
                    None
                }
            };
            seen.insert(meta.repo.clone(), status);
        }
        Self(
            seen.into_iter()
                .filter_map(|(slug, s)| Some((slug, s?)))
                .collect(),
        )
    }

    /// Repository `slug`'s copy, when GitHub answered.
    #[must_use]
    pub fn status(&self, slug: &str) -> Option<&Status> {
        self.0.get(slug)
    }
}

/// Whether a task's `repo` is on GitHub.
#[must_use]
pub fn on_github(repo: &str) -> bool {
    matches!(
        CodeHost::from_repo(repo, crate::account::Gh::nobody()),
        CodeHost::GitHub { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    fn check(name: &str, conclusion: Option<&str>) -> serde_json::Value {
        match conclusion {
            Some(c) => serde_json::json!({"name": name, "status": "COMPLETED", "conclusion": c,
                "detailsUrl": format!("https://x/{name}")}),
            None => serde_json::json!({"name": name, "status": "IN_PROGRESS", "conclusion": null}),
        }
    }

    fn rollup(state: &str, total: usize, nodes: &[serde_json::Value]) -> serde_json::Value {
        serde_json::json!({"state": state, "contexts": {"totalCount": total, "nodes": nodes}})
    }

    fn pull(number: u64, rollup: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "number": number, "title": "Prices in euros", "url": format!("https://x/pull/{number}"),
            "state": "OPEN", "isDraft": false, "headRefOid": "abc", "headRefName": "ana/price",
            "isCrossRepository": false, "baseRefName": "main",
            "updatedAt": "2026-12-20T09:00:00Z",
            "files": {"nodes": [{"path": "src/price.rs"}, {"path": "docs/price.md"}]},
            "reviewDecision": "APPROVED", "mergeable": "MERGEABLE",
            "additions": 3, "deletions": 1, "changedFiles": 2,
            "latestReviews": {"nodes": [{"author": {"login": "dana"}, "state": "APPROVED"}]},
            "statusCheckRollup": rollup,
            "reviews": {"totalCount": 2, "nodes": [{"id": "PRR_2"}]},
            "comments": {"totalCount": 0, "nodes": []},
        })
    }

    fn answer(fields: &serde_json::Value) -> String {
        serde_json::json!({"data": {"repository": fields}}).to_string()
    }

    #[test]
    fn one_answer_holds_the_default_branch_every_pull_request_and_the_branches() {
        let mut merged = pull(12, &serde_json::Value::Null);
        merged["state"] = "MERGED".into();
        let mut draft = pull(13, &serde_json::Value::Null);
        draft["isDraft"] = true.into();
        // The latest of its branch, whatever its state.
        let mut ended = pull(14, &serde_json::Value::Null);
        ended["state"] = "CLOSED".into();
        let text = answer(&serde_json::json!({
            "defaultBranchRef": {"name": "main", "target": {"oid": "d00d",
                "statusCheckRollup": rollup("FAILURE", 2, &[check("fmt", Some("SUCCESS")), check("test", Some("FAILURE"))])}},
            "pullRequests": {"nodes": [pull(11, &rollup("PENDING", 2, &[check("fmt", Some("SUCCESS")), check("e2e", None)])), draft]},
            "p12": merged,
            "b0": {"nodes": [ended]},
            "b1": {"nodes": []},
        }));
        let s = ok(parse(&text, &["ana/price", "ana/none"], 1_797_948_000));
        let main = s.default_branch.as_ref();
        assert_eq!(
            main.map(|b| (b.name.as_str(), b.head.as_str(), b.checks.passed)),
            Some(("main", "d00d", 1))
        );
        assert_eq!(
            main.map(|b| b.checks.failed.clone()),
            Some(vec![("test".to_owned(), "https://x/test".to_owned())])
        );
        let p = s.pull(11).unwrap_or_else(|| unreachable!("#11"));
        assert_eq!((p.change.passed, p.change.running), (1, 1));
        assert_eq!((p.branch.as_str(), p.fork), ("ana/price", false));
        assert_eq!(p.base, "main");
        assert_eq!(p.updated_at, Some(1_797_757_200));
        assert_eq!(p.files, ["src/price.rs", "docs/price.md"]);
        assert_eq!(p.change.review, "APPROVED");
        assert_eq!(p.change.size, (3, 1, 2));
        assert_eq!(
            p.change.reviews,
            [("dana".to_owned(), "APPROVED".to_owned())]
        );
        assert_eq!(
            p.change.checked_at,
            crate::util::utc_from_unix(1_797_948_000)
        );
        assert_eq!(
            p.activity,
            Activity {
                reviews: 2,
                last_review: Some("PRR_2".to_owned()),
                comments: 0,
                last_comment: None,
            }
        );
        let state = |n| s.pull(n).map(|p| p.change.state.clone());
        assert_eq!(state(12).as_deref(), Some("MERGED"));
        assert_eq!(state(13).as_deref(), Some("draft"));
        assert_eq!(s.by_branch.get("ana/price"), Some(&Some(14)));
        assert_eq!(state(14).as_deref(), Some("CLOSED"));
        assert_eq!(s.by_branch.get("ana/none"), Some(&None));
    }

    #[test]
    fn a_missing_pull_request_is_said_and_the_rest_still_read() {
        let text = serde_json::json!({
            "data": {"repository": {"defaultBranchRef": null, "pullRequests": {"nodes": []},
                "p11": pull(11, &serde_json::Value::Null), "p99": null}},
            "errors": [{"type": "NOT_FOUND", "path": ["repository", "p99"], "message": "Could not resolve"}],
        })
        .to_string();
        let s = ok(parse(&text, &[], 1));
        assert_eq!(s.pulls.get(&99), Some(&None));
        assert!(s.pull(11).is_some());
        assert!(s.default_branch.is_none(), "an empty repository");
    }

    #[test]
    fn a_partial_answer_is_refused_rather_than_read_as_no_checks() {
        // The checks of #11 could not be read: null beside an error.
        let text = serde_json::json!({
            "data": {"repository": {"defaultBranchRef": null, "pullRequests": {"nodes": []},
                "p11": pull(11, &serde_json::Value::Null)}},
            "errors": [{"type": "FORBIDDEN", "path": ["repository", "p11", "statusCheckRollup"],
                "message": "Resource not accessible"}],
        })
        .to_string();
        let e = parse(&text, &[], 1).map_or_else(|e| e.to_string(), |_| String::new());
        assert_eq!(e, "Resource not accessible");
        for (text, why) in [
            ("<html>", "reading GitHub's answer"),
            (r#"{"message":"Bad credentials"}"#, "Bad credentials"),
            (r#"{"data":{"repository":null}}"#, "names no repository"),
        ] {
            let e = parse(text, &[], 1).map_or_else(|e| format!("{e:#}"), |_| String::new());
            assert!(e.contains(why), "{text}: {e}");
        }
    }

    #[test]
    fn checks_past_the_hundred_read_are_never_all_passed_when_github_says_otherwise() {
        let of = |state: &str| {
            let r: Rollup = ok(serde_json::from_value(rollup(
                state,
                150,
                &[check("fmt", Some("SUCCESS"))],
            )));
            r.checks("https://x/checks")
        };
        assert_eq!((of("SUCCESS").passed, of("SUCCESS").running), (150, 0));
        let red = of("FAILURE");
        assert_eq!((red.passed, red.failed.len()), (149, 1));
        assert_eq!((of("PENDING").passed, of("PENDING").running), (149, 1));
        // An unknown summary does not read.
        assert!(serde_json::from_value::<Rollup>(rollup("NEW", 1, &[])).is_err());
    }

    #[test]
    fn the_query_names_each_pull_request_and_passes_branches_as_variables() {
        let q = query(&[12, 7], 2, true);
        assert!(q.starts_with(
            "query KitchnStatus($o:String!,$n:String!,$b0:String!,$b1:String!){repository("
        ));
        assert!(q.contains("p12:pullRequest(number:12)") && q.contains("p7:pullRequest(number:7)"));
        assert!(q.contains("b1:pullRequests(headRefName:$b1,"));
        assert_eq!(q.matches('{').count(), q.matches('}').count());
        assert!(!query(&[], 0, true).contains("$b0"));
    }

    fn at(read_at: u64) -> Status {
        Status {
            read_at,
            ..Status::default()
        }
    }

    /// Reads `file` at `now`; GitHub gives `reply`, and the count of asks.
    fn reading(
        file: &Path,
        fresh: Freshness,
        now: u64,
        reply: std::result::Result<(), &str>,
    ) -> (Reading, usize) {
        let asked = Cell::new(0);
        let got = ok(read_with(
            file,
            fresh,
            now,
            None,
            || Ok(Wants::default()),
            |_| {
                asked.set(asked.get() + 1);
                match reply {
                    Ok(()) => Ok(at(now)),
                    Err(why) => bail!("{why}"),
                }
            },
        ));
        (got, asked.get())
    }

    #[test]
    fn readers_within_a_tick_share_one_answer() {
        let tmp = ok(tempfile::tempdir());
        let file = tmp.path().join("acme").join("shop.json");
        let (first, asks) = reading(&file, Freshness::Tick, 1000, Ok(()));
        assert_eq!((first.status, asks), (Some(at(1000)), 1));
        // Fresh enough: nobody is asked.
        let (again, asks) = reading(&file, Freshness::Tick, 1269, Ok(()));
        assert_eq!((again.status, asks), (Some(at(1000)), 0));
        // The next tick, even one that came a few seconds early.
        let (next, asks) = reading(&file, Freshness::Tick, 1270, Ok(()));
        assert_eq!((next.status, asks), (Some(at(1270)), 1));
        // The owner's own ask is sooner, yet not at each key press.
        assert_eq!(reading(&file, Freshness::Asked, 1329, Ok(())).1, 0);
        assert_eq!(reading(&file, Freshness::Asked, 1330, Ok(())).1, 1);
        // A clock set back does not keep a copy from the future.
        assert_eq!(reading(&file, Freshness::Tick, 900, Ok(())).1, 1);
    }

    #[test]
    fn a_failed_read_keeps_the_copy_says_why_and_is_not_repeated_at_once() {
        let tmp = ok(tempfile::tempdir());
        let file = tmp.path().join("shop.json");
        reading(&file, Freshness::Tick, 1000, Ok(()));
        let (got, asks) = reading(&file, Freshness::Asked, 1300, Err("no network"));
        assert_eq!((got.status, asks), (Some(at(1000)), 1));
        let why = Some("GitHub did not answer: no network".to_owned());
        assert_eq!(got.trouble, why);
        let (got, asks) = reading(&file, Freshness::Asked, 1310, Ok(()));
        assert_eq!((got.trouble, asks), (why, 0));
        // The heartbeat keeps its turn, and its answer clears the failure.
        let (got, asks) = reading(&file, Freshness::Tick, 1311, Ok(()));
        assert_eq!((got.trouble, asks), (None, 1));
    }

    #[test]
    fn a_fresh_copy_says_that_a_later_read_failed() {
        let tmp = ok(tempfile::tempdir());
        let file = tmp.path().join("shop.json");
        reading(&file, Freshness::Tick, 1000, Ok(()));
        reading(&file, Freshness::Asked, 1060, Err("no network"));
        let (got, asks) = reading(&file, Freshness::Tick, 1061, Ok(()));
        assert_eq!((got.status, asks), (Some(at(1000)), 0));
        let why = "GitHub did not answer: no network";
        assert_eq!(got.trouble.as_deref(), Some(why));
    }

    #[test]
    fn a_paused_read_is_carried_too_and_holds_no_later_one_back() {
        let tmp = ok(tempfile::tempdir());
        let file = tmp.path().join("shop.json");
        let stored = Stored {
            status: Some(at(1000)),
            asked: BTreeMap::new(),
            failed: Some(Failed {
                at: 1270,
                why: "paused".into(),
                paused: true,
            }),
        };
        ok(replace(&file, &stored));
        let (got, asks) = reading(&file, Freshness::Follower, 1271, Ok(()));
        assert_eq!((got.trouble.as_deref(), asks), (Some("paused"), 0));
        let (got, asks) = reading(&file, Freshness::Follower, 1300, Ok(()));
        assert_eq!((got.trouble, asks), (None, 1));
    }

    #[test]
    fn every_attached_pull_request_is_asked_about_however_many() {
        let wants = Wants {
            numbers: (1..=250).collect(),
            branches: (0..101).map(|i| format!("ana/{i}")).collect(),
        };
        let mut sent = Vec::new();
        let answer_to = |fields: &[String]| {
            let q = fields.last().cloned().unwrap_or_default();
            let mut repo = serde_json::Map::new();
            if q.contains("defaultBranchRef") {
                repo.insert(
                    "defaultBranchRef".into(),
                    serde_json::json!({"name": "main", "target": {"oid": "d00d", "statusCheckRollup": null}}),
                );
                // Open and attached: the same one twice.
                repo.insert(
                    "pullRequests".into(),
                    serde_json::json!({"nodes": [pull(250, &serde_json::Value::Null)]}),
                );
            }
            for n in (1..=250).filter(|n| q.contains(&format!("p{n}:pullRequest("))) {
                repo.insert(format!("p{n}"), pull(n, &serde_json::Value::Null));
            }
            for i in (0..100).filter(|i| q.contains(&format!("b{i}:pullRequests("))) {
                repo.insert(format!("b{i}"), serde_json::json!({"nodes": []}));
            }
            answer(&repo.into())
        };
        let s = ok(ask("acme/shop", &wants, 5, |fields| {
            sent.push(fields.len());
            Ok(answer_to(fields))
        }));
        // The names, the branches and the query of each.
        assert_eq!(sent, [103, 4, 3]);
        assert!((1..=250).all(|n| s.pull(n).is_some()));
        assert_eq!((s.pulls.len(), s.by_branch.len()), (250, 101));
        assert_eq!((s.read_at, s.default_branch.is_some()), (5, true));

        // One of them failing fails the read.
        let mut left = 1;
        let half = ask("acme/shop", &wants, 5, |fields| {
            if left == 0 {
                bail!("no network");
            }
            left -= 1;
            Ok(answer_to(fields))
        });
        assert!(half.is_err());
        // Nothing attached still reads the repository, once.
        assert_eq!(Wants::default().batches(), [(vec![], vec![])]);
        let hundred = Wants {
            numbers: (1..=100).collect(),
            ..Wants::default()
        };
        assert_eq!(hundred.batches().len(), 1);
    }

    #[test]
    fn a_copy_that_does_not_read_is_asked_for_again() {
        let tmp = ok(tempfile::tempdir());
        let file = tmp.path().join("shop.json");
        ok(fs::write(&file, "{half"));
        let (got, asks) = reading(&file, Freshness::Tick, 1000, Ok(()));
        assert_eq!((got.status, asks), (Some(at(1000)), 1));
        assert_eq!(ok(load(&file)).status, Some(at(1000)));
    }

    #[test]
    fn a_pull_request_asked_about_is_in_the_next_queries_for_a_day() {
        let tmp = ok(tempfile::tempdir());
        let file = tmp.path().join("shop.json");
        let read = |now: u64, asking: Option<u64>, exists: bool| {
            let mut named = None;
            ok(read_with(
                &file,
                Freshness::Follower,
                now,
                asking,
                || Ok(Wants::default()),
                |wants| {
                    named = Some(wants.numbers.iter().copied().collect::<Vec<_>>());
                    let mut status = at(now);
                    if !exists {
                        status.pulls = wants.numbers.iter().map(|n| (*n, None)).collect();
                    }
                    Ok(status)
                },
            ));
            named
        };
        assert_eq!(read(1000, None, true), Some(vec![]));
        // Asking does not make GitHub answer sooner.
        assert_eq!(read(1100, Some(7), true), None);
        assert_eq!(read(1299, Some(7), true), None);
        assert_eq!(read(1300, None, true), Some(vec![7]));
        assert_eq!(read(1100 + 86_399, None, true), Some(vec![7]));
        // Asked about 8 later, 7 is a day old and dropped.
        assert_eq!(read(1100 + 90_000, Some(8), false), Some(vec![8]));
        // #8 does not exist: it is not asked for again.
        assert_eq!(read(1100 + 90_300, Some(8), true), Some(vec![]));
    }

    #[test]
    fn a_query_takes_what_the_open_tasks_need_and_nothing_ended() {
        let task = |id: &str, role: &str, more: serde_json::Value| -> TaskMeta {
            let mut m = serde_json::json!({"id": id, "role": role, "repo": "acme/shop",
                "root": "/r", "agent": "claude"});
            if let (Some(m), serde_json::Value::Object(more)) = (m.as_object_mut(), more) {
                m.extend(more);
            }
            ok(serde_json::from_value(m))
        };
        let tasks = [
            task(
                "s-i1",
                "cook",
                serde_json::json!({"pr": 11, "ci_state": "green"}),
            ),
            task(
                "s-i2",
                "cook",
                serde_json::json!({"pr": 12, "ci_state": "closed"}),
            ),
            task("s-i3", "cook", serde_json::json!({"branch": "pushed"})),
            task("s-i4", "cook", serde_json::json!({"branch": "local"})),
            task("s-pr7", "expediter", serde_json::json!({"pr": 7})),
            task(
                "s-pr8",
                "expediter",
                serde_json::json!({"pr": 8, "change_ended": "merged"}),
            ),
            task(
                "o-i1",
                "cook",
                serde_json::json!({"pr": 99, "repo": "acme/other"}),
            ),
            task(
                "s-in",
                "inspector",
                serde_json::json!({"pr": 98, "branch": "pushed"}),
            ),
        ];
        let got = Wants::of(&tasks, "acme/shop", |_, b| b == "pushed");
        assert_eq!(got.numbers, BTreeSet::from([7, 11]));
        assert_eq!(got.branches, BTreeSet::from(["pushed".to_owned()]));

        // What a cook is stacked on: by number, else by branch.
        let on = |stack: serde_json::Value, state: &str| {
            let more = serde_json::json!({"branch": "local", "stack_on": stack, "ci_state": state});
            let got = Wants::of(&[task("s-i5", "cook", more)], "acme/shop", |_, _| false);
            (got.numbers, got.branches)
        };
        let none = (BTreeSet::new(), BTreeSet::new());
        let numbered = serde_json::json!({"pr": 5, "branch": "lower"});
        assert_eq!(on(numbered.clone(), "green").0, BTreeSet::from([5]));
        assert_eq!(on(numbered, "closed"), none);
        assert_eq!(
            on(serde_json::json!({"issue": 3, "branch": "lower"}), "").1,
            BTreeSet::from(["lower".to_owned()])
        );
    }

    #[test]
    fn each_repository_has_a_file_of_its_own_inside_the_house() {
        let home = Home::new("/kr");
        assert_eq!(
            ok(file_of(&home, "Acme/Shop")),
            Path::new("/kr/github/status/acme/shop.json")
        );
        for bad in ["acme", "../etc/passwd", "acme/..", "acme/a/b", ""] {
            assert!(file_of(&home, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_tick_is_the_watchers_own() {
        let lua = include_str!("../../../skills/kitchn-rex/rex/watch.lua");
        assert!(lua.contains(&format!(
            "rex.every({TICK_SECS}, function() kitchn_detached({{ \"heartbeat\", \"--confirm\" }}) end)"
        )));
    }
}
