//! `kitchn fix`: a fresh agent takes over a cook's branch for one round of
//! fixes, from inspections, a pull request review, its open threads, or a
//! note from the owner. When the house has no room for one, the cook itself
//! takes the round, if it is idle at its prompt ([`FixTaker`]).

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{
    Agent, BlockId, Briefs, COOK_REPORT, Finding, FixBrief, FixTaker, Home, HouseLock, RexCli,
    Role, TaskId, TaskMeta, TaskState, collect, demote_headings, output_path, state_of,
};

use crate::launch::{Interactive, kitchn_exe, repo_place, spawn_detached};

use crate::util::{now_utc, say};
use serde::Deserialize;

use crate::orders::{Line, NotStamped, Weight};
use crate::pane_lock::LineLock;
use crate::review::round::Given;
use crate::screen::{Look, NotSent};

/// Rounds allowed before the owner must question the premise (`--again`).
const MAX_ROUNDS: u32 = 2;
/// Rounds on a pull request's reviews allowed before `--again`: each review
/// gets one, and a bot that finds something new after every push ends here.
const MAX_REVIEW_ROUNDS: u32 = 3;

/// The cook's mark after `kitchn fix --again`: it no longer starts its own
/// inspections; the sous-chef does.
pub const INSPECT_BY_HAND: &str = "inspect_by_hand";
/// When the cook's current fix round started.
pub const ROUND_STARTED_AT: &str = "round_started_at";

/// The options of `kitchn fix`.
#[derive(Debug, clap::Args)]
pub struct FixArgs {
    /// The cook's task id.
    pub id: String,
    /// claude or codex (default: the cook's).
    #[arg(long)]
    pub agent: Option<Agent>,
    /// A task whose output holds findings (repeatable; default: the latest
    /// inspection and the latest review of the branch's open pull request,
    /// unless --pr-threads gives a GitHub review's points).
    #[arg(long)]
    pub from: Vec<String>,
    /// What people and bots said on the open pull request. On GitHub: each
    /// point no round took yet, one round per review; elsewhere the
    /// unresolved threads.
    #[arg(long)]
    pub pr_threads: bool,
    /// A note from you.
    #[arg(long)]
    pub note: Option<String>,
    /// Allow a third round or more (a fourth on reviews), and give a
    /// review's undecided points another.
    #[arg(long)]
    pub again: bool,
    /// A mechanical order (rebase, squash, docs, report, tidy-up), given
    /// with --note: a fresh agent at the quick station (a fast model) does
    /// only that, and it counts as no fix round. Takes no findings.
    #[arg(long, conflicts_with_all = ["from", "pr_threads"])]
    pub quick: bool,
}

/// Whether the cook `args` names can take the round in its own pane: it
/// finished, its prompt is empty and nothing waits to be typed there, and
/// `args` ask for no other agent. A quick round never: it is the quick
/// station's.
///
/// # Errors
/// When the task cannot be read or Rex refuses.
pub fn idle_cook(home: &Home, args: &FixArgs) -> Result<bool> {
    let id = TaskId::new(&args.id)?;
    let meta = home.load(&id)?;
    if args.quick || args.agent.is_some_and(|a| a != meta.agent) || meta.role != Role::Cook {
        return Ok(false);
    }
    let Some(block) = meta.block.as_ref().filter(|_| meta.is_open()) else {
        return Ok(false);
    };
    let rex = RexCli::from_env();
    if state_of(home, &meta, &rex)? != TaskState::Done || crate::orders::any_waits(home, &id)? {
        return Ok(false);
    }
    Ok(crate::screen::free(&rex, block, crate::screen::PROMPT_WAIT)? == Look::Free)
}

/// Whether a `kitchn fix` claimed a round of `cook` that has not recorded
/// its pane yet: its new agent is about to take the branch.
pub fn round_starting(cook: &TaskMeta) -> bool {
    cook.extra_str(FIX_CLAIM).is_some()
}

/// The cook's count of quick rounds, which [`MAX_ROUNDS`] leaves out.
pub const QUICK_ROUNDS: &str = "quick_rounds";

/// The cook's count of rounds on its pull request's reviews, which
/// [`MAX_ROUNDS`] leaves out too: [`MAX_REVIEW_ROUNDS`] bounds them.
const REVIEW_ROUNDS: &str = "review_rounds";

/// What a round is about, and so what bounds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Findings, or a note.
    Fix,
    /// One mechanical order.
    Quick,
    /// What was said on the pull request.
    Review,
}

impl Kind {
    /// The kind `args` ask for on a repository that is `on_github` or not:
    /// elsewhere kitchn cannot tell one review from the next.
    const fn of(args: &FixArgs, on_github: bool) -> Self {
        if args.quick {
            Self::Quick
        } else if args.pr_threads && args.from.is_empty() && on_github {
            Self::Review
        } else {
            Self::Fix
        }
    }

    /// The record's count of such rounds, when they are counted apart.
    const fn counted_in(self) -> Option<&'static str> {
        match self {
            Self::Fix => None,
            Self::Quick => Some(QUICK_ROUNDS),
            Self::Review => Some(REVIEW_ROUNDS),
        }
    }
}

/// Whether the cook's inspections are the sous-chef's to start: it had a
/// round past the limit (`kitchn fix --again`).
pub fn inspects_by_hand(cook: &TaskMeta) -> bool {
    cook.extra.get(INSPECT_BY_HAND) == Some(&serde_json::Value::Bool(true))
}

/// The open pull or merge request whose source is `branch`.
fn open_pr(home: &Home, meta: &TaskMeta, branch: &str) -> Option<u64> {
    crate::ci::host_for(home, meta).change_for_branch(branch, false)
}

/// The pull request `--pr-threads` reads on GitHub when the cook has one:
/// the one whose review the heartbeat follows.
fn reviewed_pr(args: &FixArgs, meta: &TaskMeta) -> Option<u64> {
    meta.pr
        .filter(|_| args.pr_threads && crate::github_status::on_github(&meta.repo))
}

/// The latest inspection of the cook with a saved result.
fn latest_inspection(home: &Home, id: &TaskId) -> Option<TaskMeta> {
    (1..=999)
        .map_while(|n| {
            let t = TaskId::new(&format!("{id}-inspect-{n}")).ok()?;
            home.load(&t).ok()
        })
        .last()
}

/// The latest review (expediter) of this pull request, released or not.
fn latest_review(home: &Home, slug: &str, pr: u64) -> Option<TaskMeta> {
    home.task_ids()
        .ok()?
        .iter()
        .filter_map(|t| home.load(t).ok())
        .filter(|m| m.role == Role::Expediter && m.repo == slug && m.pr == Some(pr))
        .max_by(|a, b| a.created_at.cmp(&b.created_at))
}

/// A comment's author.
#[derive(Debug, Deserialize)]
pub(crate) struct Author {
    pub(crate) login: Option<String>,
}

/// A review thread's comment.
#[derive(Debug, Deserialize)]
pub(crate) struct Comment {
    pub(crate) author: Option<Author>,
    pub(crate) body: String,
}

/// A pull request's review thread, as GitHub's GraphQL API gives it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Thread {
    pub(crate) is_resolved: bool,
    pub(crate) path: String,
    pub(crate) line: Option<u64>,
    pub(crate) comments: Nodes<Comment>,
}

/// A GraphQL list.
#[derive(Debug, Deserialize)]
pub(crate) struct Nodes<T> {
    pub(crate) nodes: Vec<T>,
}

/// Threads as Markdown: a heading per `path:line` (marked resolved when
/// it is), a line per comment. [`Threads::Unresolved`] leaves resolved ones
/// out.
///
/// [`Threads::Unresolved`]: crate::code_host::Threads::Unresolved
fn threads_markdown(threads: &[Thread], which: crate::code_host::Threads) -> String {
    use crate::code_host::Threads;
    threads
        .iter()
        .filter(|t| match which {
            Threads::Unresolved => !t.is_resolved,
            Threads::All => true,
        })
        .map(|t| {
            let line = t.line.map_or_else(|| "?".to_owned(), |l| l.to_string());
            let comments: Vec<String> = t
                .comments
                .nodes
                .iter()
                .map(|c| {
                    let who = c
                        .author
                        .as_ref()
                        .and_then(|a| a.login.as_deref())
                        .unwrap_or("?");
                    format!("- {who}: {}", c.body)
                })
                .collect();
            let state = if t.is_resolved { " (resolved)" } else { "" };
            format!("### {}:{line}{state}\n{}\n", t.path, comments.join("\n"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Review threads of a GitHub pull request, as Markdown: the unresolved
/// ones, or all of them with the resolved ones marked.
pub fn github_threads(
    host: &crate::code_host::CodeHost,
    slug: &str,
    pr: u64,
    which: crate::code_host::Threads,
) -> Result<String> {
    Ok(threads_markdown(
        &github_thread_list(host, slug, pr)?,
        which,
    ))
}

/// Every review thread of a GitHub pull request, resolved or not (the
/// first 100, each with its first 20 comments).
pub(crate) fn github_thread_list(
    host: &crate::code_host::CodeHost,
    slug: &str,
    pr: u64,
) -> Result<Vec<Thread>> {
    threads_within(host, slug, pr, THREADS_LIMIT)
}

/// How long GitHub may take to give a pull request's threads.
const THREADS_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// [`github_thread_list`], which GitHub has `limit` to answer.
fn threads_within(
    host: &crate::code_host::CodeHost,
    slug: &str,
    pr: u64,
    limit: std::time::Duration,
) -> Result<Vec<Thread>> {
    let (o, n) = slug.split_once('/').context("odd repository name")?;
    let query = "query($o:String!,$n:String!,$p:Int!){repository(owner:$o,name:$n){pullRequest(number:$p){
        reviewThreads(first:100){nodes{isResolved path line comments(first:20){nodes{author{login} body}}}}}}}";
    let args = [
        "graphql",
        "-f",
        &format!("o={o}"),
        "-f",
        &format!("n={n}"),
        "-F",
        &format!("p={pr}"),
        "-f",
        &format!("query={query}"),
        "--jq",
        ".data.repository.pullRequest.reviewThreads.nodes",
    ];
    let json = host.gh_api_within(&args, limit)?;
    serde_json::from_str(&json).context("reading the review threads")
}

fn has_output(home: &Home, m: &TaskMeta) -> bool {
    fs::read_to_string(output_path(home, m)).is_ok_and(|t| !t.trim().is_empty())
}

/// What a round works from.
struct Gathered {
    /// The tasks whose output holds findings.
    sources: Vec<TaskMeta>,
    /// The pull request's threads or points, as Markdown.
    threads: String,
    /// The points among them, where kitchn keeps them.
    points: Vec<Given>,
    note: String,
}

/// The findings for a round: the tasks to read, review threads, the note.
fn gather(
    home: &Home,
    args: &FixArgs,
    meta: &TaskMeta,
    id: &TaskId,
    branch: &str,
    pr: Option<u64>,
) -> Result<Gathered> {
    let mut sources: Vec<TaskMeta> = Vec::new();
    // A quick order is not about findings: it reads only what it names. Nor
    // does a review's round go over an inspection made before the review.
    let kind = Kind::of(args, crate::github_status::on_github(&meta.repo));
    if args.from.is_empty() && kind == Kind::Fix {
        sources.extend(latest_inspection(home, id).filter(|m| has_output(home, m)));
        if let Some(p) = pr {
            sources.extend(latest_review(home, &meta.repo, p).filter(|m| has_output(home, m)));
        }
    } else {
        for f in &args.from {
            let m = home.load(&TaskId::new(f)?)?;
            if !has_output(home, &m) {
                bail!("{f} has no output");
            }
            sources.push(m);
        }
    }
    let (threads, points) = if args.pr_threads {
        let p = pr.with_context(|| format!("no open PR for {branch}"))?;
        let host = crate::ci::host_for(home, meta);
        // The record's own may be another, attached by hand.
        let mut of_pr = meta.clone();
        of_pr.pr = Some(p);
        match crate::review::round::for_round(home, &of_pr, &host, args.again)? {
            Some(handed) => (handed.brief, handed.points),
            None => (host.review_threads(p)?, Vec::new()),
        }
    } else {
        (String::new(), Vec::new())
    };
    let note = args.note.clone().unwrap_or_default();
    if sources.is_empty() && threads.trim().is_empty() && note.trim().is_empty() {
        bail!("no findings for {id}: inspect it first, or pass --from, --pr-threads or --note");
    }
    if args.quick && note.trim().is_empty() {
        bail!("a quick round runs one mechanical order: pass it with --note");
    }
    if args.quick && !(sources.is_empty() && threads.trim().is_empty()) {
        bail!("a quick round reads no findings: drop --from and --pr-threads, or run kitchn fix");
    }

    Ok(Gathered {
        sources,
        threads,
        points,
        note,
    })
}

/// A fix round: its number, whether it is past the limit (`--again`), its
/// agent, and what it is about.
#[derive(Debug, Clone, Copy)]
struct Round {
    n: u32,
    again: bool,
    agent: Agent,
    kind: Kind,
}

impl Round {
    /// The station it runs at: the quick one for a mechanical order.
    const fn post(self) -> kitchn_core::Post {
        match self.kind {
            Kind::Quick => kitchn_core::Post::Quick,
            Kind::Fix | Kind::Review => kitchn_core::Post::Cook,
        }
    }
}

/// The agent's model and extra arguments at `post`, under `config`.
fn launch_for(
    config: &kitchn_core::Config,
    post: kitchn_core::Post,
    agent: Agent,
) -> (Option<String>, Vec<String>) {
    // The station's model fits only the station's agent.
    let (_, model) = config.worker(post, Some(agent), None, agent);
    (model, post.extra_args(agent))
}

/// The claim id of a round that is starting: set under the house lock
/// before anything else, cleared once its pane is recorded.
const FIX_CLAIM: &str = "fix_claim";
/// When the starting round was claimed.
const FIX_CLAIMED_AT: &str = "fix_claimed_at";
/// The round before the claimed one, restored when nothing started.
const FIX_CLAIM_FROM: &str = "fix_claim_from";
/// Why a claimed round was marked failed.
const FIX_START_FAILED: &str = "fix_start_failed";
/// Minutes a claimed round may go without a pane before it is marked failed.
const CLAIM_MINUTES: i64 = 10;

/// What a `kitchn fix` read of the cook: another round or pane saved since
/// means another `kitchn fix` got there first.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    round: Option<String>,
    block: Option<BlockId>,
}

impl Seen {
    fn of(meta: &TaskMeta) -> Self {
        Self {
            round: meta.extra_str("fix_round"),
            block: meta.block.clone(),
        }
    }
}

/// A round this call claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a claim is released or completed, never dropped"]
struct Claim {
    id: String,
    round: u32,
}

impl Claim {
    fn fresh(round: u32) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        Self {
            id: format!("{}-{nanos}", std::process::id()),
            round,
        }
    }

    fn holds(&self, meta: &TaskMeta) -> bool {
        meta.extra_str(FIX_CLAIM).as_deref() == Some(self.id.as_str())
    }
}

/// Claims round `claim.round` under the house lock, before anything else
/// is read, moved or opened: only while the record still shows the round
/// and pane `seen`, settled. Everyone else is refused; a claim past
/// [`CLAIM_MINUTES`] without a pane is marked failed (with its cause) and
/// refused too, never taken over.
fn take_claim(home: &Home, id: &TaskId, seen: &Seen, claim: &Claim, now: &str) -> Result<()> {
    let lock = home.lock()?;
    let current = home.load(id)?;
    if !current.is_open() {
        bail!("{id} was released");
    }
    let round = current.extra_str("fix_round").unwrap_or_else(|| "0".into());
    if current.extra_str(FIX_CLAIM).is_some() {
        let at = current.extra_str(FIX_CLAIMED_AT).unwrap_or_default();
        let stale =
            crate::board_questions::minutes_between(&at, now).is_none_or(|m| m >= CLAIM_MINUTES);
        if !stale {
            bail!("kitchn fix {id} is already running (round {round})");
        }
        let cause = format!(
            "round {round} was claimed at {at} and recorded no pane within {CLAIM_MINUTES} min"
        );
        let (failed, ()) = home.update_held(&lock, id, |m| {
            for key in [FIX_CLAIM, FIX_CLAIMED_AT, FIX_CLAIM_FROM] {
                m.extra.remove(key);
            }
            m.extra
                .insert(FIX_START_FAILED.into(), cause.clone().into());
        })?;
        crate::activity::note(
            home,
            &failed,
            kitchn_core::ActivityKind::Guard,
            &format!("fix start failed: {cause}"),
        );
        bail!("{id}: {cause}; marked failed. Look for its pane before another kitchn fix");
    }
    let now_seen = Seen::of(&current);
    if now_seen.round != seen.round {
        bail!("kitchn fix {id} is already running (round {round})");
    }
    if now_seen.block != seen.block {
        bail!("{id} got another pane meanwhile (round {round}): look at it before fixing");
    }
    home.update_held(&lock, id, |m| {
        m.extra
            .insert("fix_round".into(), claim.round.to_string().into());
        m.extra.insert(FIX_CLAIM.into(), claim.id.clone().into());
        m.extra.insert(FIX_CLAIMED_AT.into(), now.into());
        match &seen.round {
            Some(r) => m.extra.insert(FIX_CLAIM_FROM.into(), r.clone().into()),
            None => m.extra.remove(FIX_CLAIM_FROM),
        };
    })?;
    Ok(())
}

/// Gives a claim back when nothing started: the round before is restored.
/// A claim no longer this call's is left alone.
fn release_held(home: &Home, lock: &HouseLock, id: &TaskId, claim: &Claim) -> Result<()> {
    home.update_held(lock, id, |m| {
        if !claim.holds(m) {
            return;
        }
        match m.extra.remove(FIX_CLAIM_FROM) {
            Some(from) => m.extra.insert("fix_round".into(), from),
            None => m.extra.remove("fix_round"),
        };
        m.extra.remove(FIX_CLAIM);
        m.extra.remove(FIX_CLAIMED_AT);
    })?;
    Ok(())
}

/// [`release_held`], taking the house lock.
fn release(home: &Home, id: &TaskId, claim: &Claim) -> Result<()> {
    let lock = home.lock()?;
    release_held(home, &lock, id, claim)
}

/// The commit a report names on its `Head:` line.
fn report_head(report: &str) -> Option<&str> {
    report
        .lines()
        .find_map(|l| l.trim().strip_prefix("Head:"))
        .and_then(|h| h.split_whitespace().next())
}

/// How a report's `Head:` stands to the round's head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportHead {
    /// The same commit, maybe written as a short sha.
    Same,
    /// Another commit with the same tree: fixups folded or a rebase that
    /// changed nothing.
    SameTree,
    /// Another commit with another tree.
    Other,
    /// A name git cannot resolve to one commit here.
    Unknown,
}

/// The object a revision is peeled to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Peel {
    Commit,
    Tree,
}

impl Peel {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Tree => "tree",
        }
    }
}

/// What `rev` names in the repository at `wt`, peeled to `peel`; `None`
/// when git cannot resolve it to exactly one object. Only hex names are
/// passed to git: a report's head is untrusted text.
fn resolve(wt: &Path, rev: &str, peel: Peel) -> Option<String> {
    if rev.len() < 4 || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let spec = format!("{rev}^{{{}}}", peel.as_str());
    crate::repo::run(
        "git",
        &["rev-parse", "--verify", "--quiet", &spec],
        Some(wt),
    )
    .ok()
    .map(|o| o.trim().to_owned())
    .filter(|o| !o.is_empty())
}

/// Compares the report's head `named` with the round's `head` in `wt`.
fn compare_heads(wt: &Path, named: &str, head: &str) -> ReportHead {
    if named == head {
        return ReportHead::Same;
    }
    let commit = |rev| resolve(wt, rev, Peel::Commit);
    let (Some(a), Some(b)) = (commit(named), commit(head)) else {
        return ReportHead::Unknown;
    };
    if a == b {
        return ReportHead::Same;
    }
    match (resolve(wt, &a, Peel::Tree), resolve(wt, &b, Peel::Tree)) {
        (Some(ta), Some(tb)) if ta == tb => ReportHead::SameTree,
        (Some(_), Some(_)) => ReportHead::Other,
        _ => ReportHead::Unknown,
    }
}

/// Whether `a` and `b`, full or short hashes, name commits with the same
/// files in the repository at `wt`: one is the other folded, signed or
/// reworded.
pub(crate) fn same_tree(wt: &Path, a: &str, b: &str) -> bool {
    match compare_heads(wt, a, b) {
        ReportHead::Same | ReportHead::SameTree => true,
        ReportHead::Other | ReportHead::Unknown => false,
    }
}

/// A previous report kept, and what to say of its head when it was
/// accepted for having the round head's tree.
#[derive(Debug)]
struct Kept {
    path: std::path::PathBuf,
    note: Option<String>,
}

/// Keeps round `from`'s report as `report-round<from>.md`, only while it is
/// still that round's: its head is `head` (or a short sha of it), or a
/// commit with `head`'s tree. One naming another tree is refused.
fn keep_report(tdir: &Path, wt: &Path, from: u32, head: Option<&str>) -> Result<Kept> {
    let report = tdir.join("report.md");
    let path = tdir.join(format!("report-round{from}.md"));
    let text = fs::read_to_string(&report).unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(Kept { path, note: None });
    }
    let mut note = None;
    if let (Some(named), Some(head)) = (report_head(&text), head) {
        match compare_heads(wt, named, head) {
            ReportHead::Same => {}
            ReportHead::SameTree => {
                note = Some(format!(
                    "its report names {named}, not round {from}'s head {head}, with the same tree: kept"
                ));
            }
            ReportHead::Other => bail!(
                "its report names {named}, not round {from}'s head {head}, and their trees differ: kept in place, look at it first"
            ),
            ReportHead::Unknown => bail!(
                "its report names {named}, not round {from}'s head {head}, and git cannot compare their trees: kept in place, look at it first"
            ),
        }
    }
    fs::rename(&report, &path).context("keeping the previous report")?;
    Ok(Kept { path, note })
}

/// Closes the cook's last pane and opens the fixing agent in a new tab,
/// under the house lock and only while `claim` is still this call's. A
/// launch that failed for sure gives the claim back; one Rex did not
/// confirm keeps it (its pane may run).
fn relaunch(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    claim: &Claim,
    wt: &Path,
    r: Round,
    brief: String,
) -> Result<TaskMeta> {
    let Round {
        n: round,
        again: _,
        agent,
        kind,
    } = r;
    let (model, args) = launch_for(
        &crate::launch::project_config(home, &meta.root)?,
        r.post(),
        agent,
    );
    // The house lock from closing the old tab to saving the new one, so a
    // dishwash never closes the task while the new agent starts; the
    // task's lines first, so the old tab never closes under one.
    let lines = LineLock::take(home, &meta.id)?;
    let lock = home.lock()?;
    let current = home.load(&meta.id)?;
    if !claim.holds(&current) {
        bail!(
            "round {round} of {} is no longer this call's: it was marked failed",
            meta.id
        );
    }
    let opened = (|| {
        if !current.is_open() {
            bail!("{} was released", meta.id);
        }
        if !wt.is_dir() {
            bail!("its worktree is gone: {}", wt.display());
        }
        // Retire the previous agent's tab: its turn is over and one writer is allowed.
        if let Some(b) = &current.block {
            rex.close_block(b)?;
        }
        let name = crate::workspace::project_of_root(&meta.root);
        let issue = meta.issue.unwrap_or_default();
        let what = match kind {
            Kind::Quick => "quick",
            Kind::Fix | Kind::Review => "fix",
        };
        Interactive {
            title: format!("{what} #{issue} (round {round})"),
            cwd: wt,
            worker: crate::launch::Worker::new(&meta.id, kitchn_core::RunRole::Cook, agent, model),
            args,
            prompt: brief,
            place: repo_place(rex, &name)?,
        }
        .open(rex, home)
    })();
    let pane = match opened {
        Ok(pane) => pane,
        Err(e) if crate::launch::open_unconfirmed(&e) => {
            return Err(crate::launch::left_starting(&e, &meta.id));
        }
        Err(e) => {
            release_held(home, &lock, &meta.id, claim)?;
            return Err(e);
        }
    };
    let meta = record_round(home, &lock, &meta.id, r, |meta| {
        meta.window = Some(pane.window);
        meta.block = Some(pane.block.clone());
        meta.agent = agent;
        crate::account::keep_in(meta);
    })?;
    drop(lock);
    drop(lines);
    crate::jobs_pane::open(home, rex, &meta);
    crate::trust::accept_for_task(home, rex, &meta);
    Ok(meta)
}

/// Records that round `r` started, its claim over, with `pane`'s fields,
/// over the record as it is now.
fn record_round(
    home: &Home,
    lock: &HouseLock,
    id: &TaskId,
    r: Round,
    pane: impl FnOnce(&mut TaskMeta),
) -> Result<TaskMeta> {
    // The watcher's settled state was the last round's.
    let _ = fs::remove_file(home.task_dir(id).join(crate::status::OBSERVED));
    let (meta, ()) = home.update_held(lock, id, |meta| {
        pane(meta);
        meta.extra
            .insert("fix_round".into(), r.n.to_string().into());
        for key in [FIX_CLAIM, FIX_CLAIMED_AT, FIX_CLAIM_FROM, FIX_START_FAILED] {
            meta.extra.remove(key);
        }
        meta.extra.remove("closed_at");
        meta.extra.insert(ROUND_STARTED_AT.into(), now_utc().into());
        if r.again {
            meta.extra
                .insert(INSPECT_BY_HAND.into(), serde_json::Value::Bool(true));
        }
        if let Some(key) = r.kind.counted_in() {
            let n = rounds(meta, key).saturating_add(1);
            meta.extra.insert(key.into(), n.into());
        }
        // A new round is not done until it says so again.
        meta.done = None;
    })?;
    Ok(meta)
}

/// Gives round `r` to the cook in its own pane, only while `claim` is still
/// this call's: one line naming the brief, typed under the task's lines, so
/// its pane does not close under it, and without the house lock. Only a line
/// known to be neither typed nor kept gives the claim and the report back;
/// one the cook may have keeps the claim, so no retry types it again.
fn hand_over(
    home: &Home,
    rex: &RexCli,
    id: &TaskId,
    claim: &Claim,
    r: Round,
    prepared: &Prepared,
) -> Result<TaskMeta> {
    let lines = LineLock::take(home, id)?;
    let lock = home.lock()?;
    let current = home.load(id)?;
    drop(lock);
    if !claim.holds(&current) {
        bail!(
            "round {} of {id} is no longer this call's: it was marked failed",
            r.n
        );
    }
    let given = (|| {
        if !current.is_open() {
            bail!("{id} was released");
        }
        let block = current
            .block
            .as_ref()
            .with_context(|| format!("{id} has no pane"))?;
        if !rex.pane_exists(block)? {
            bail!("{id}'s pane closed meanwhile: run kitchn fix again");
        }
        let line = format!(
            "Order from the sous-chef: fix round {}, yours to do here. Read {} and follow it.",
            r.n,
            prepared.brief_path.display()
        );
        crate::orders::give(home, rex, &lines, &current, Line::new(Weight::Order, line))
    })();
    let maybe_given = || {
        format!(
            "round {} may have reached {id}, so it stays claimed and is not given again: kitchn peek {id}",
            r.n
        )
    };
    match given {
        Ok(given) => {
            if let crate::orders::Given::Queued(busy) = given {
                crate::human::warn(&format!(
                    "{busy}; {id} gets the round once its prompt is empty"
                ));
            }
            home.lock()
                .map_err(anyhow::Error::from)
                .and_then(|lock| record_round(home, &lock, id, r, |_| {}))
                .with_context(maybe_given)
        }
        Err(e)
            if e.downcast_ref::<NotSent>().is_some()
                || e.downcast_ref::<NotStamped>().is_some() =>
        {
            Err(e.context(maybe_given()))
        }
        Err(e) => {
            release(home, id, claim)?;
            restore_report(&home.task_dir(id), &prepared.previous_path)?;
            Err(e)
        }
    }
}

/// Puts the report [`keep_report`] moved to `kept` back, so a cook whose
/// round did not start still reads done.
fn restore_report(tdir: &Path, kept: &Path) -> Result<()> {
    match fs::rename(kept, tdir.join("report.md")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).context("putting the last report back")
        }
        Ok(()) | Err(_) => Ok(()),
    }
}

/// The findings each source task saved.
fn findings_of(home: &Home, sources: &[TaskMeta]) -> Vec<Finding> {
    sources
        .iter()
        .map(|m| Finding {
            id: m.id.to_string(),
            role: m.role.to_string(),
            agent: m.agent.to_string(),
            text: fs::read_to_string(output_path(home, m)).unwrap_or_default(),
        })
        .collect()
}

/// What a round works from: "2 review(s), PR threads, your note".
fn sources_said(reviews: usize, threads: &str, note: &str) -> String {
    let mut what = format!("{reviews} review(s)");
    if !threads.trim().is_empty() {
        what.push_str(", PR threads");
    }
    if !note.trim().is_empty() {
        what.push_str(", your note");
    }
    what
}

/// What a claimed round starts with.
struct Prepared {
    /// The cook, its last round collected.
    meta: TaskMeta,
    brief: String,
    brief_path: std::path::PathBuf,
    /// Where the last round's report was kept.
    previous_path: std::path::PathBuf,
    /// What the round works from, for the feed.
    what: String,
    /// The review points it is given.
    points: Vec<Given>,
}

/// For a claimed round: its findings, the previous round's report kept,
/// and its brief, written.
fn prepare(
    home: &Home,
    args: &FixArgs,
    taker: FixTaker,
    meta: &TaskMeta,
    wt: &Path,
    round: u32,
    head: Option<&str>,
) -> Result<Prepared> {
    let id = &meta.id;
    let branch = meta.branch.clone().context("the cook has no branch")?;
    let pr = reviewed_pr(args, meta).or_else(|| open_pr(home, meta, &branch));
    let Gathered {
        sources,
        threads,
        points,
        note,
    } = gather(home, args, meta, id, &branch, pr)?;
    // Keep the previous report; the new agent writes a fresh one.
    let meta = collect(home, meta)?;
    let tdir = home.task_dir(id);
    let Kept {
        path: previous_path,
        note: kept_note,
    } = keep_report(&tdir, wt, round - 1, head)?;
    if let Some(n) = &kept_note {
        eprintln!("kitchn fix: {id}: {n}");
    }
    let _ = fs::remove_file(wt.join(COOK_REPORT));
    let findings = findings_of(home, &sources);
    let brief = Briefs::new()?.render(
        "fix.md",
        &FixBrief {
            subagent_cap: crate::launch::subagent_cap(home, wt, kitchn_core::RunRole::Cook),
            round,
            slug: meta.repo.clone(),
            issue: meta.issue,
            worktree: wt.display().to_string(),
            branch,
            base: meta.extra_str("base").unwrap_or_default(),
            task_id: id.to_string(),
            kitchn: kitchn_exe(),
            report_name: COOK_REPORT.into(),
            original: demote_headings(&kitchn_core::without_memory(
                &fs::read_to_string(tdir.join("brief.md")).unwrap_or_default(),
            )),
            previous: fs::read_to_string(&previous_path).unwrap_or_default(),
            findings: findings.clone(),
            pr,
            threads: threads.trim().to_owned(),
            points: !points.is_empty(),
            note: note.trim().to_owned(),
            inspect_by_hand: args.again || inspects_by_hand(&meta),
            quick: args.quick,
            taker,
        },
        &crate::memory::for_brief(home, &meta.root, kitchn_core::MemoryFile::Cook),
    )?;
    // The brief first: a brief that cannot be written starts nothing.
    let brief_path = tdir.join(format!("fix-round{round}.md"));
    kitchn_core::private::write(&brief_path, &brief).context("writing the fix brief")?;
    let what = sources_said(findings.len(), &threads, &note);
    Ok(Prepared {
        meta,
        brief,
        brief_path,
        previous_path,
        what,
        points,
    })
}

/// The rounds the cook had of the kind counted in `key`.
fn rounds(meta: &TaskMeta, key: &str) -> u32 {
    meta.extra
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

/// Why round `round` of `meta` needs `--again`, if it does: a fix round past
/// [`MAX_ROUNDS`], the rounds counted apart left out, or one on a review past
/// [`MAX_REVIEW_ROUNDS`]. A quick round never does.
fn past_limit(meta: &TaskMeta, round: u32, kind: Kind) -> Option<String> {
    let reviews = rounds(meta, REVIEW_ROUNDS);
    match kind {
        Kind::Quick => None,
        Kind::Review => (reviews >= MAX_REVIEW_ROUNDS)
            .then(|| format!("{MAX_REVIEW_ROUNDS} rounds on its pull request's reviews")),
        Kind::Fix => {
            let apart = rounds(meta, QUICK_ROUNDS).saturating_add(reviews);
            (round.saturating_sub(apart) > MAX_ROUNDS).then(|| format!("{MAX_ROUNDS} fix rounds"))
        }
    }
}

/// `kitchn tell TASK TEXT`: typed into the worker's tab, or with `quick`
/// the order as a quick round's note.
pub fn run_tell(task: &str, text: &str, quick: bool) -> Result<()> {
    if !quick {
        return crate::ask::run_tell(task, text);
    }
    let args = FixArgs {
        id: task.to_owned(),
        agent: None,
        from: Vec::new(),
        pr_threads: false,
        note: Some(text.to_owned()),
        again: false,
        quick: true,
    };
    run_fix(&args, FixTaker::Fresh)
}

/// The agent a round runs: `--agent`, else for a quick round the quick
/// station's agent when one is set, else the cook's.
fn round_agent(config: &kitchn_core::Config, args: &FixArgs, cook: Agent) -> Agent {
    let station = args
        .quick
        .then(|| config.station(kitchn_core::Post::Quick).0)
        .flatten();
    args.agent.or(station).unwrap_or(cook)
}

/// Marks the review points round `round` was started with; the round runs
/// all the same when they cannot be.
fn mark_handed(home: &Home, meta: &TaskMeta, points: &[Given], round: u32) {
    if points.is_empty() {
        return;
    }
    if let Err(e) = crate::review::round::handed(home, meta, points, round) {
        crate::human::warn(&format!(
            "the review's points are not marked as given to round {round}: {}",
            crate::human::short(&e)
        ));
    }
}

/// `kitchn fix`, its round taken by `taker`.
pub fn run_fix(args: &FixArgs, taker: FixTaker) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let id = TaskId::new(&args.id)?;
    let meta = home.load(&id)?;
    // The round and pane this call starts from: it claims the next round
    // only while they are still the cook's.
    let seen = Seen::of(&meta);
    crate::account::use_root(&home, &meta.root)?;
    if meta.role != Role::Cook {
        bail!("{id} is not a cook");
    }
    if meta.released_at.is_some() {
        bail!("{id} was released");
    }
    let wt = meta
        .worktree
        .clone()
        .filter(|w| w.is_dir())
        .with_context(|| format!("{id}: its worktree is gone"))?;
    if meta.branch.is_none() {
        bail!("the cook has no branch");
    }
    crate::launch::check_account(&home, &meta)?;
    let state = state_of(&home, &meta, &rex)?;
    if !matches!(state, TaskState::Done | TaskState::Failed) {
        bail!("{id} is {state}: one writer per branch, so let it finish first");
    }
    let round = meta
        .extra_str("fix_round")
        .and_then(|r| r.parse::<u32>().ok())
        .unwrap_or(0)
        .saturating_add(1);
    let kind = Kind::of(args, crate::github_status::on_github(&meta.repo));
    if let Some(had) = past_limit(&meta, round, kind).filter(|_| !args.again) {
        bail!(
            "{id} already had {had}; question the premise with the owner before another (--again)"
        );
    }
    let agent = round_agent(
        &crate::launch::project_config(&home, &meta.root)?,
        args,
        meta.agent,
    );

    // Claimed first: findings, reports and panes are the claimer's alone.
    let claim = Claim::fresh(round);
    let head = crate::ci::local_head(&wt);
    take_claim(&home, &id, &seen, &claim, &now_utc())?;
    let prepared = match prepare(&home, args, taker, &meta, &wt, round, head.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            if let Err(r) = release(&home, &id, &claim) {
                eprintln!("kitchn fix: {id}: round {round} stays claimed: {r:#}");
            }
            return Err(e);
        }
    };
    let r = Round {
        n: round,
        again: args.again,
        agent,
        kind,
    };
    let meta = match taker {
        FixTaker::Fresh => relaunch(
            &home,
            &rex,
            &prepared.meta,
            &claim,
            &wt,
            r,
            prepared.brief.clone(),
        )?,
        FixTaker::IdleCook => hand_over(&home, &rex, &id, &claim, r, &prepared)?,
    };
    mark_handed(&home, &meta, &prepared.points, round);
    let issue = meta.issue.unwrap_or_default();
    spawn_detached(
        Path::new(&kitchn_exe()),
        &["next", "-C", &meta.root.display().to_string(), "--json"],
    );
    let (kind, said) = match kind {
        Kind::Quick => ("quick round", "Quick round"),
        Kind::Fix | Kind::Review => ("fix round", "Fix round"),
    };
    let who = match taker {
        FixTaker::Fresh => format!("started with {agent}"),
        FixTaker::IdleCook => "given to the idle cook".to_owned(),
    };
    let what = &prepared.what;
    crate::activity::note(
        &home,
        &meta,
        kitchn_core::ActivityKind::Event,
        &format!("{kind} {round} {who} ({what})"),
    );
    say(&format!("{said} {round} for #{issue} {who} ({what})"));
    let block = meta.block.as_ref().map_or("", |b| b.as_str());
    println!("{id}\t{block}\t{}", prepared.brief_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_host::Threads;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, Mutex};

    fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// A finished cook whose pane is `block:1`, at round `round`.
    fn finished_cook(home: &Home, round: Option<&str>) -> TaskMeta {
        let mut m: TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "shop-i7", "role": "cook", "repo": "acme/shop", "root": "/r",
            "agent": "claude", "block": "block:1"
        })));
        if let Some(r) = round {
            m.extra.insert("fix_round".into(), r.into());
        }
        ok(home.save(&m));
        m
    }

    const NOW: &str = "2026-12-18T10:00:00Z";

    /// [`hand_over`] of round 1 to an idle cook, over a `rex` with `cases`:
    /// whether it failed, and the task's folder.
    fn hand_round_one(dir: &Path, cases: &str) -> (Option<String>, std::path::PathBuf, Home) {
        let home = Home::new(dir.join("home"));
        let cook = finished_cook(&home, None);
        let claim = Claim::fresh(1);
        ok(take_claim(&home, &cook.id, &Seen::of(&cook), &claim, NOW));
        let tdir = home.task_dir(&cook.id);
        let kept = tdir.join("report-round0.md");
        ok(fs::write(&kept, "Outcome: done"));
        ok(fs::write(dir.join("screen"), crate::test_rex::PROMPT));
        let rex = crate::test_rex::script(
            dir,
            &format!(
                "{cases}\n  capture*) cat '{}'; exit 0 ;;\n  *) exit 0 ;;",
                dir.join("screen").display()
            ),
        );
        let r = Round {
            n: 1,
            again: false,
            agent: Agent::Claude,
            kind: Kind::Fix,
        };
        let prepared = Prepared {
            meta: cook.clone(),
            brief: String::new(),
            brief_path: tdir.join("fix-round1.md"),
            previous_path: kept,
            what: String::new(),
            points: Vec::new(),
        };
        let failed = hand_over(&home, &rex, &cook.id, &claim, r, &prepared)
            .err()
            .map(|e| format!("{e:#}"));
        (failed, tdir, home)
    }

    #[test]
    fn a_round_typed_and_not_recorded_stays_claimed() {
        let tmp = ok(tempfile::tempdir());
        let record = tmp.path().join("home/tasks/shop-i7/meta.json");
        let whole = tmp.path().join("whole.json");
        // The record can be neither read nor changed once the line is entered.
        let breaks = format!(
            "  'send-key'*) mv '{}' '{}'; exit 0 ;;",
            record.display(),
            whole.display()
        );
        let (failed, tdir, home) = hand_round_one(tmp.path(), &breaks);
        assert!(
            failed.is_some_and(|e| e.contains("may have reached shop-i7, so it stays claimed")),
            "says what became of it"
        );
        assert!(!tdir.join("report.md").exists(), "the cook may be on it");
        assert!(tdir.join("report-round0.md").exists());

        // The record is back: a retry is refused before it types anything.
        ok(fs::rename(&whole, &record));
        let cook = ok(home.load(&ok(TaskId::new("shop-i7"))));
        assert!(round_starting(&cook));
        let retry = take_claim(&home, &cook.id, &Seen::of(&cook), &Claim::fresh(2), NOW)
            .err()
            .map(|e| e.to_string());
        assert_eq!(
            retry.as_deref(),
            Some("kitchn fix shop-i7 is already running (round 1)")
        );
        let sent = crate::test_rex::calls(tmp.path())
            .lines()
            .filter(|l| l.starts_with("send -s"))
            .count();
        assert_eq!(sent, 1, "typed once");
    }

    #[test]
    fn a_round_never_typed_gives_the_claim_and_the_report_back() {
        let tmp = ok(tempfile::tempdir());
        let (failed, tdir, home) = hand_round_one(tmp.path(), "  'send -s'*) exit 1 ;;");
        assert!(failed.is_some());
        assert!(tdir.join("report.md").exists());
        let cook = ok(home.load(&ok(TaskId::new("shop-i7"))));
        assert!(!round_starting(&cook));
        assert_eq!(cook.extra_str("fix_round"), None);
    }

    #[test]
    fn a_quick_round_runs_the_fast_model_and_a_fix_round_the_cooks() {
        let config = kitchn_core::Config::default();
        let quick = |agent| Round {
            n: 1,
            again: false,
            agent,
            kind: Kind::Quick,
        };
        let r = quick(Agent::Claude);
        assert_eq!(
            launch_for(&config, r.post(), Agent::Claude),
            (
                Some("sonnet".to_owned()),
                vec!["--effort".to_owned(), "low".to_owned()]
            )
        );
        assert_eq!(
            launch_for(&config, quick(Agent::Codex).post(), Agent::Codex),
            (Some(kitchn_core::CODEX_QUICK_MODEL.to_owned()), Vec::new())
        );
        let fix = Round {
            kind: Kind::Fix,
            ..quick(Agent::Claude)
        };
        assert_eq!(
            launch_for(&config, fix.post(), Agent::Claude),
            (Some("opus".to_owned()), Vec::new())
        );
        // The owner's quick model, for the agent it was set for only.
        let mut set = config;
        set.stations.quick.agent = Some(Agent::Codex);
        set.stations.quick.model = Some("gpt-fast".into());
        assert_eq!(
            launch_for(&set, kitchn_core::Post::Quick, Agent::Codex).0,
            Some("gpt-fast".to_owned())
        );
        assert_eq!(
            launch_for(&set, kitchn_core::Post::Quick, Agent::Claude).0,
            Some("sonnet".to_owned())
        );
    }

    #[test]
    fn a_quick_round_takes_the_quick_stations_agent_when_set() {
        let args = |agent, quick| FixArgs {
            id: "x".into(),
            agent,
            from: Vec::new(),
            pr_threads: false,
            note: None,
            again: false,
            quick,
        };
        let mut config = kitchn_core::Config::default();
        // Unset: the cook's agent.
        assert_eq!(
            round_agent(&config, &args(None, true), Agent::Claude),
            Agent::Claude
        );
        config.stations.quick.agent = Some(Agent::Codex);
        assert_eq!(
            round_agent(&config, &args(None, true), Agent::Claude),
            Agent::Codex
        );
        // --agent wins; a fix round ignores the quick station.
        assert_eq!(
            round_agent(&config, &args(Some(Agent::Claude), true), Agent::Codex),
            Agent::Claude
        );
        assert_eq!(
            round_agent(&config, &args(None, false), Agent::Claude),
            Agent::Claude
        );
    }

    #[test]
    fn quick_rounds_are_left_out_of_the_round_limit() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let mut cook = finished_cook(&home, Some("2"));
        assert!(past_limit(&cook, 3, Kind::Fix).is_some());
        assert!(
            past_limit(&cook, 3, Kind::Quick).is_none(),
            "a quick round never needs --again"
        );
        cook.extra.insert(QUICK_ROUNDS.into(), 1.into());
        assert!(
            past_limit(&cook, 3, Kind::Fix).is_none(),
            "two fix rounds and a quick one"
        );
        assert!(past_limit(&cook, 4, Kind::Fix).is_some());
        // An unreadable count counts no quick round.
        cook.extra.insert(QUICK_ROUNDS.into(), "x".into());
        assert!(past_limit(&cook, 3, Kind::Fix).is_some());
    }

    #[test]
    fn rounds_on_reviews_are_counted_and_bounded_apart() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let mut cook = finished_cook(&home, Some("5"));
        cook.extra.insert(REVIEW_ROUNDS.into(), 2.into());
        assert_eq!(past_limit(&cook, 6, Kind::Review), None);
        cook.extra.insert(REVIEW_ROUNDS.into(), 3.into());
        assert!(past_limit(&cook, 6, Kind::Review).is_some_and(|w| w.contains("reviews")));
        // Three of its four rounds were on reviews: one fix round is left.
        assert_eq!(past_limit(&cook, 5, Kind::Fix), None);
        assert!(past_limit(&cook, 6, Kind::Fix).is_some());
        let args = |quick: bool, from: &[&str]| FixArgs {
            id: "shop-i7".into(),
            agent: None,
            from: from.iter().map(|f| (*f).to_owned()).collect(),
            pr_threads: !quick,
            note: None,
            again: false,
            quick,
        };
        assert_eq!(Kind::of(&args(false, &[]), true), Kind::Review);
        assert_eq!(Kind::of(&args(false, &[]), false), Kind::Fix, "GitLab");
        assert_eq!(Kind::of(&args(false, &["x-inspect-1"]), true), Kind::Fix);
        assert_eq!(Kind::of(&args(true, &[]), true), Kind::Quick);
        cook.pr = Some(12);
        cook.repo = "acme/shop".into();
        assert_eq!(reviewed_pr(&args(false, &[]), &cook), Some(12));
        assert_eq!(reviewed_pr(&args(true, &[]), &cook), None);
    }

    #[test]
    fn a_quick_order_reads_only_its_note() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let cook = finished_cook(&home, None);
        // An inspection with findings is there, but a quick round leaves it.
        let mut insp = cook.clone();
        insp.id = ok(TaskId::new("shop-i7-inspect-1"));
        insp.role = Role::Inspector;
        insp.subject = Some(cook.id.clone());
        ok(home.save(&insp));
        ok(fs::write(output_path(&home, &insp), "1. [high] bug\n"));
        let args = |note: Option<&str>| FixArgs {
            id: cook.id.to_string(),
            agent: None,
            from: Vec::new(),
            pr_threads: false,
            note: note.map(str::to_owned),
            again: false,
            quick: true,
        };
        let Gathered { sources, note, .. } = ok(gather(
            &home,
            &args(Some("squash it")),
            &cook,
            &cook.id,
            "b",
            None,
        ));
        assert!(sources.is_empty());
        assert_eq!(note, "squash it");
        let err = gather(&home, &args(None), &cook, &cook.id, "b", None)
            .err()
            .map_or_default(|e| e.to_string());
        assert!(err.contains("no findings"), "{err}");
        // Findings named with a quick order are refused, not read.
        let named = FixArgs {
            from: vec![insp.id.to_string()],
            ..args(Some("squash it"))
        };
        let err = gather(&home, &named, &cook, &cook.id, "b", None)
            .err()
            .map_or_default(|e| e.to_string());
        assert!(err.contains("reads no findings"), "{err}");
        let fix = FixArgs {
            quick: false,
            ..args(None)
        };
        let Gathered { sources, .. } = ok(gather(&home, &fix, &cook, &cook.id, "b", None));
        assert_eq!(sources.len(), 1, "a fix round takes the latest inspection");
    }

    fn refusal(r: Result<()>) -> String {
        r.err().map_or_default(|e| e.to_string())
    }

    #[test]
    fn two_fixes_of_one_round_claim_it_once() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let cook = finished_cook(&home, None);
        let seen = Seen::of(&cook);
        let won = AtomicUsize::new(0);
        let errors = Mutex::new(Vec::new());
        let start = Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    start.wait();
                    match take_claim(&home, &cook.id, &seen, &Claim::fresh(1), NOW) {
                        Ok(()) => {
                            won.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(e) => errors
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(e.to_string()),
                    }
                });
            }
        });
        assert_eq!(won.load(Ordering::SeqCst), 1, "one claim");
        let errors = errors
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(errors, ["kitchn fix shop-i7 is already running (round 1)"]);
        let back = ok(home.load(&cook.id));
        assert_eq!(back.extra_str("fix_round").as_deref(), Some("1"));
        assert!(back.extra_str(FIX_CLAIM).is_some());
        assert_eq!(back.extra_str(FIX_CLAIMED_AT).as_deref(), Some(NOW));
        // The pane is the claimer's to change.
        assert_eq!(back.block.as_ref().map(BlockId::as_str), Some("block:1"));
    }

    #[test]
    fn a_claim_given_back_restores_the_round_before() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let cook = finished_cook(&home, Some("1"));
        let claim = Claim::fresh(2);
        ok(take_claim(&home, &cook.id, &Seen::of(&cook), &claim, NOW));
        // Someone else's claim id gives nothing back.
        ok(release(&home, &cook.id, &Claim::fresh(2)));
        assert_eq!(
            ok(home.load(&cook.id)).extra_str("fix_round").as_deref(),
            Some("2")
        );
        ok(release(&home, &cook.id, &claim));
        let back = ok(home.load(&cook.id));
        assert_eq!(back.extra_str("fix_round").as_deref(), Some("1"));
        assert_eq!(back.extra_str(FIX_CLAIM), None);
        assert_eq!(back.extra_str(FIX_CLAIM_FROM), None);
        // A first round given back has no round at all.
        let first = finished_cook(&home, None);
        let claim = Claim::fresh(1);
        ok(take_claim(&home, &first.id, &Seen::of(&first), &claim, NOW));
        ok(release(&home, &first.id, &claim));
        assert_eq!(ok(home.load(&first.id)).extra_str("fix_round"), None);
        // And it can be claimed again.
        ok(take_claim(&home, &first.id, &Seen::of(&first), &claim, NOW));
    }

    #[test]
    fn a_starting_round_is_refused_then_marked_failed_after_ten_minutes() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let cook = finished_cook(&home, None);
        ok(take_claim(
            &home,
            &cook.id,
            &Seen::of(&cook),
            &Claim::fresh(1),
            NOW,
        ));
        let starting = ok(home.load(&cook.id));
        let seen = Seen::of(&starting);

        let soon = "2026-12-18T10:09:00Z";
        assert_eq!(
            refusal(take_claim(&home, &cook.id, &seen, &Claim::fresh(2), soon)),
            "kitchn fix shop-i7 is already running (round 1)"
        );
        let late = "2026-12-18T10:10:00Z";
        let said = refusal(take_claim(&home, &cook.id, &seen, &Claim::fresh(2), late));
        assert!(said.contains("marked failed"), "{said}");
        let back = ok(home.load(&cook.id));
        assert_eq!(
            back.extra_str(FIX_START_FAILED).as_deref(),
            Some("round 1 was claimed at 2026-12-18T10:00:00Z and recorded no pane within 10 min")
        );
        assert_eq!(back.extra_str(FIX_CLAIM), None);
        assert_eq!(back.extra_str("fix_round").as_deref(), Some("1"));
        let feed = kitchn_core::recent_activity(&home, &cook.id, 5);
        assert!(
            feed.iter()
                .any(|a| a.text.starts_with("fix start failed: round 1")),
            "{feed:?}"
        );
        // Marked failed, it is not taken over: the next call claims round 2.
        ok(take_claim(
            &home,
            &cook.id,
            &Seen::of(&back),
            &Claim::fresh(2),
            late,
        ));
    }

    #[test]
    fn a_fix_refuses_a_cook_relaunched_or_released_since_its_read() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path());
        let cook = finished_cook(&home, Some("1"));
        let seen = Seen::of(&cook);
        let claim = Claim::fresh(2);

        // Another pane at the same round: reopened meanwhile.
        ok(home.update(&cook.id, |m| m.block = BlockId::new("block:9").ok()));
        assert_eq!(
            refusal(take_claim(&home, &cook.id, &seen, &claim, NOW)),
            "shop-i7 got another pane meanwhile (round 1): look at it before fixing"
        );

        ok(home.update(&cook.id, |m| {
            m.block = BlockId::new("block:1").ok();
            m.extra.insert("fix_round".into(), "2".into());
        }));
        assert_eq!(
            refusal(take_claim(&home, &cook.id, &seen, &claim, NOW)),
            "kitchn fix shop-i7 is already running (round 2)"
        );

        ok(home.update(&cook.id, |m| {
            m.released_at = Some("2026-12-18T00:00:00Z".into());
        }));
        assert_eq!(
            refusal(take_claim(&home, &cook.id, &Seen::of(&cook), &claim, NOW)),
            "shop-i7 was released"
        );
    }

    /// A repository with `base`, `head` (a file added on it) and `folded`
    /// (the same tree as `head`, another commit), and `other` (another
    /// tree); their full shas in that order.
    fn heads_repo(dir: &Path) -> [String; 4] {
        let git = |args: &[&str]| {
            ok(crate::repo::run("git", args, Some(dir)))
                .trim()
                .to_owned()
        };
        let commit = |args: &[&str]| {
            let mut all = vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
            ];
            all.extend_from_slice(args);
            git(&all);
            git(&["rev-parse", "HEAD"])
        };
        git(&["init", "-q"]);
        ok(fs::write(dir.join("a.txt"), "a\n"));
        git(&["add", "a.txt"]);
        let base = commit(&["-m", "base"]);
        ok(fs::write(dir.join("b.txt"), "b\n"));
        git(&["add", "b.txt"]);
        let head = commit(&["-m", "head"]);
        git(&["reset", "-q", "--soft", &base]);
        let folded = commit(&["-m", "folded"]);
        ok(fs::write(dir.join("b.txt"), "c\n"));
        git(&["add", "b.txt"]);
        let other = commit(&["-m", "other"]);
        [base, head, folded, other]
    }

    fn refused(r: Result<Kept>) -> String {
        r.err().map_or_default(|e| e.to_string())
    }

    #[test]
    fn the_previous_report_is_kept_while_it_names_that_rounds_head() {
        let tmp = ok(tempfile::tempdir());
        let [_, head, _, _] = heads_repo(tmp.path());
        let report = tmp.path().join("report.md");
        ok(fs::write(&report, format!("Outcome: done\nHead: {head}\n")));
        let kept = ok(keep_report(tmp.path(), tmp.path(), 1, Some(&head)));
        assert_eq!(kept.path, tmp.path().join("report-round1.md"));
        assert_eq!(kept.note, None);
        assert!(kept.path.exists() && !report.exists());

        // A short sha of that head is that head.
        let short = head.get(..12).unwrap_or_default();
        ok(fs::write(
            &report,
            format!("Outcome: done\nHead: {short}\n"),
        ));
        let kept = ok(keep_report(tmp.path(), tmp.path(), 2, Some(&head)));
        assert_eq!(kept.note, None);
        assert!(kept.path.exists() && !report.exists());

        // No head to compare (an older report), or no report: kept as is.
        ok(fs::write(&report, "Outcome: done\n"));
        ok(keep_report(tmp.path(), tmp.path(), 3, Some(&head)));
        assert!(tmp.path().join("report-round3.md").exists());
        let kept = ok(keep_report(tmp.path(), tmp.path(), 4, None));
        assert!(!kept.path.exists());
    }

    #[test]
    fn a_report_head_folded_into_the_round_head_is_kept_and_said() {
        let tmp = ok(tempfile::tempdir());
        let [_, head, folded, _] = heads_repo(tmp.path());
        let report = tmp.path().join("report.md");
        ok(fs::write(&report, format!("Outcome: done\nHead: {head}\n")));
        let kept = ok(keep_report(tmp.path(), tmp.path(), 1, Some(&folded)));
        let note = kept.note.unwrap_or_default();
        assert!(
            note.contains(&format!(
                "names {head}, not round 1's head {folded}, with the same tree"
            )),
            "{note}"
        );
        assert!(kept.path.exists() && !report.exists());
    }

    #[test]
    fn a_report_head_with_another_tree_is_refused_and_left_in_place() {
        let tmp = ok(tempfile::tempdir());
        let [base, head, _, other] = heads_repo(tmp.path());
        let report = tmp.path().join("report.md");
        let kept = tmp.path().join("report-round1.md");
        let cases = [
            (base.clone(), "their trees differ"),
            (other, "their trees differ"),
            // Unknown to git, too short to resolve, or not a sha at all.
            ("def4567".to_owned(), "git cannot compare their trees"),
            (
                base.get(..3).unwrap_or_default().to_owned(),
                "git cannot compare their trees",
            ),
            ("--all".to_owned(), "git cannot compare their trees"),
        ];
        for (named, why) in cases {
            ok(fs::write(
                &report,
                format!("Outcome: done\nHead: {named}\n"),
            ));
            let said = refused(keep_report(tmp.path(), tmp.path(), 1, Some(&head)));
            assert!(
                said.contains(&format!(
                    "names {named}, not round 1's head {head}, and {why}"
                )),
                "{said}"
            );
            assert!(report.exists() && !kept.exists(), "left in place");
        }
    }

    #[test]
    fn a_reports_head_is_its_head_line() {
        assert_eq!(report_head("Outcome: done\nHead: abc def\n"), Some("abc"));
        assert_eq!(report_head("  Head:  abc\n"), Some("abc"));
        assert_eq!(report_head("Outcome: done\n"), None);
        assert_eq!(report_head("Head:\n"), None);
    }

    fn thread(resolved: bool, line: Option<u64>) -> Thread {
        Thread {
            is_resolved: resolved,
            path: "src/a.rs".into(),
            line,
            comments: Nodes {
                nodes: vec![
                    Comment {
                        author: Some(Author {
                            login: Some("dan".into()),
                        }),
                        body: "Rename this.".into(),
                    },
                    Comment {
                        author: None,
                        body: "Agreed.".into(),
                    },
                ],
            },
        }
    }

    #[test]
    fn threads_are_read_from_github_whatever_gh_s_own_host_is() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let gh = tmp.path().join("gh");
        crate::test_exe::write(
            &gh,
            "#!/bin/sh\n[ \"$1 $2 $3 $4\" = 'api --hostname github.com graphql' ] && echo '[]'\n",
        );
        let host = crate::code_host::CodeHost::from_repo("acme/shop", gh);
        assert!(super::github_thread_list(&host, "acme/shop", 7).is_ok_and(|t| t.is_empty()));
    }

    #[test]
    fn a_thread_read_github_never_answers_ends() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let gh = tmp.path().join("gh");
        let never = tmp.path().join("never");
        // It waits for a line nobody writes.
        crate::test_exe::write(
            &gh,
            &format!(
                "#!/bin/sh\nmkfifo '{0}'; read -r _ < '{0}'\n",
                never.display()
            ),
        );
        let host = crate::code_host::CodeHost::from_repo("acme/shop", gh);
        let limit = std::time::Duration::from_secs(1);
        assert!(super::threads_within(&host, "acme/shop", 7, limit).is_err());
    }

    #[test]
    fn threads_markdown_lists_open_threads() {
        let md = threads_markdown(
            &[thread(false, Some(12)), thread(true, Some(3))],
            Threads::Unresolved,
        );
        assert_eq!(md, "### src/a.rs:12\n- dan: Rename this.\n- ?: Agreed.\n");
    }

    #[test]
    fn a_second_read_sees_resolved_threads_marked_with_their_replies() {
        let md = threads_markdown(
            &[thread(false, Some(12)), thread(true, Some(3))],
            Threads::All,
        );
        assert!(md.starts_with("### src/a.rs:12\n"), "{md}");
        assert!(
            md.contains("### src/a.rs:3 (resolved)\n- dan: Rename this.\n- ?: Agreed.\n"),
            "{md}"
        );
    }

    #[test]
    fn threads_without_a_line_show_a_question_mark() {
        assert!(
            threads_markdown(&[thread(false, None)], Threads::Unresolved)
                .starts_with("### src/a.rs:?")
        );
    }

    #[test]
    fn no_open_threads_is_empty() {
        assert_eq!(
            threads_markdown(&[thread(true, Some(1))], Threads::Unresolved),
            ""
        );
        assert_eq!(threads_markdown(&[], Threads::All), "");
    }
}
