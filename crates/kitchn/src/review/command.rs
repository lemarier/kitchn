//! `kitchn review`: the points of a pull request's review, what the cook
//! decided about each, and the question to post the replies.

use std::path::Path;

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, Role, TaskId, TaskMeta};

use super::{Decision, Ledger, Place, Point, Record, Reply, supported};
use crate::memory::Caller;

/// The longest text of one reply, in characters.
const MAX_REPLY: usize = 600;

/// What `kitchn review` does.
#[derive(Debug, clap::Subcommand)]
pub enum ReviewAction {
    /// The review's points and what became of each.
    List,
    /// A commit of the branch settles a point.
    Fixed {
        /// The point's number.
        point: u32,
        /// The commit that settles it.
        #[arg(long)]
        commit: String,
        /// One line the reply adds after "Fixed in <commit>.".
        #[arg(long)]
        note: Option<String>,
    },
    /// A point is not to be changed.
    Reject {
        /// The point's number.
        point: u32,
        /// Why: the reply, as the owner would write it.
        #[arg(long)]
        why: String,
    },
    /// A point waits for the owner's decision, asked with `kitchn ask`.
    Asks {
        /// The point's number.
        point: u32,
    },
    /// A point asks for nothing (a summary, thanks): it gets no reply.
    Skip {
        /// The point's number.
        point: u32,
    },
    /// Ask the owner, on the board, to post every reply and resolve the
    /// threads (the owner and the sous-chef only).
    Reply,
}

/// The cook `task` names, else the caller's own.
fn cook(home: &Home, task: Option<&str>, caller: Option<&str>) -> Result<TaskMeta> {
    let id = task
        .or(caller.filter(|c| !c.is_empty()))
        .context("no task: name the cook with --task")?;
    let meta = home.load(&TaskId::new(id)?)?;
    if meta.role != Role::Cook {
        bail!("{id} is not a cook: name one with --task");
    }
    Ok(meta)
}

/// Refuses a decision about `meta`'s points from another worker or another
/// project's sous-chef.
fn may_decide(home: &Home, meta: &TaskMeta, caller: &Caller) -> Result<()> {
    let project = crate::workspace::project_of(home, &meta.root);
    let allowed = match caller {
        Caller::Owner => true,
        Caller::SousChef { project: p } => *p == project,
        Caller::Worker(m) => m.id == meta.id,
    };
    if !allowed {
        bail!(
            "only {}, its sous-chef or the owner decides about its review",
            meta.id
        );
    }
    Ok(())
}

/// `text` as a reply says it: one paragraph, short, with no secret in it.
fn reply_line(text: &str) -> Result<String> {
    let text = crate::adopt::one_line(&crate::adopt::printable(text));
    if text.is_empty() {
        bail!("the reply is empty");
    }
    if text.chars().count() > MAX_REPLY {
        bail!("the reply is over {MAX_REPLY} characters: say it shorter");
    }
    if text.contains("<!--") {
        bail!("the reply holds an HTML comment, which GitHub hides: leave it out");
    }
    if kitchn_core::redact(&text) != text {
        bail!("the reply holds what looks like a secret: leave it out");
    }
    Ok(text)
}

/// `commit` whole, when it is on the branch checked out in `worktree`.
fn on_branch(worktree: &Path, commit: &str) -> Result<String> {
    let hex = (7..=40).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit());
    if !hex {
        bail!("{commit:?} is no commit id: give 7 digits of it or more");
    }
    let git = |args: &[&str]| crate::repo::run("git", args, Some(worktree));
    let whole = git(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{commit}^{{commit}}"),
    ])
    .with_context(|| format!("{commit} is no commit here"))?
    .trim()
    .to_owned();
    git(&["merge-base", "--is-ancestor", &whole, "HEAD"])
        .with_context(|| format!("{commit} is not on the branch"))?;
    Ok(whole)
}

/// Records `decision` about point `n`; what was decided before is replaced
/// until its reply is out.
fn decide(record: &mut Record, n: u32, decision: Decision) -> Result<()> {
    let pr = record.pr;
    let p = record.point_mut(n)?;
    match p.reply {
        Some(Reply::Posted { .. }) => bail!("the reply to point {n} is on #{pr} already"),
        // One that may be there keeps its mark: the next read looks for it.
        Some(Reply::Sending) | None => {}
    }
    p.decision = Some(decision);
    Ok(())
}

/// What became of `p`, in words.
fn state(p: &Point) -> String {
    let decided = match &p.decision {
        None if p.resolved => "resolved on GitHub".to_owned(),
        None => match p.round {
            None => "new".to_owned(),
            Some(super::round::ADOPTION) => "in its first brief, not decided".to_owned(),
            Some(r) => format!("in fix round {r}, not decided"),
        },
        Some(Decision::Fixed { commit, .. }) => {
            format!("fixed in {}", commit.get(..10).unwrap_or(commit))
        }
        Some(Decision::Rejected { why }) => format!("rejected: {why}"),
        Some(Decision::Asks) => "asks the owner".to_owned(),
        Some(Decision::Skipped) => "asks for nothing".to_owned(),
    };
    match &p.reply {
        None => decided,
        Some(Reply::Sending) => format!("{decided} · reply sent, no answer from GitHub"),
        Some(Reply::Posted { url, .. }) => format!("{decided} · replied {url}"),
    }
}

/// The points, one a line, under what they come to.
fn listed(record: &Record) -> String {
    let mut lines = vec![record.counts().map_or_else(
        || format!("#{}: no review point", record.pr),
        |c| format!("#{} {c}", record.pr),
    )];
    for p in &record.points {
        let outdated = match p.place {
            Place::Thread { outdated: true, .. } => " (outdated)",
            Place::Thread { .. } | Place::Review | Place::Comment => "",
        };
        lines.push(format!(
            "  {}. {}{outdated} · {} · {}",
            p.n,
            p.at(),
            p.author(),
            state(p)
        ));
    }
    if record.unread > 0 {
        lines.push(format!(
            "  {} older threads are not read: see the pull request's page",
            record.unread
        ));
    }
    lines.join("\n")
}

/// `kitchn review`.
///
/// # Errors
/// When there is no such cook or point, the caller may not decide about it,
/// or the code host is not GitHub.
pub fn run(task: Option<&str>, action: ReviewAction) -> Result<()> {
    let home = Home::from_env()?;
    let kr_task = std::env::var("KR_TASK").ok();
    let meta = cook(&home, task, kr_task.as_deref())?;
    crate::account::use_root(&home, &meta.root)?;
    let host = crate::ci::host_for(&home, &meta);
    if !supported(&host) {
        bail!(
            "kitchn handles reviews on GitHub only for now; {} is not",
            host.describe()
        );
    }
    let caller = Caller::of(&home, kr_task.as_deref())?;
    let (point, decision) = match action {
        ReviewAction::List => {
            let record = if let Some(record) = super::load(&home, &meta)? {
                record
            } else {
                // Before the heartbeat's first look.
                let mut ledger = Ledger::hold(&home, &meta)?;
                ledger.refresh(&host, &meta.id)?;
                ledger.record.clone()
            };
            println!("{}", listed(&record));
            return Ok(());
        }
        ReviewAction::Reply => {
            if let Caller::Worker(m) = caller {
                bail!(
                    "{} is a worker: only the owner or the sous-chef asks to post replies",
                    m.id
                );
            }
            may_decide(&home, &meta, &caller)?;
            println!("{}", super::reply::ask(&home, &meta)?);
            return Ok(());
        }
        ReviewAction::Fixed {
            point,
            commit,
            note,
        } => {
            let worktree = meta
                .worktree
                .as_deref()
                .with_context(|| format!("{} has no worktree", meta.id))?;
            let decision = Decision::Fixed {
                commit: on_branch(worktree, &commit)?,
                note: note.as_deref().map(reply_line).transpose()?,
            };
            (point, decision)
        }
        ReviewAction::Reject { point, why } => (
            point,
            Decision::Rejected {
                why: reply_line(&why)?,
            },
        ),
        ReviewAction::Asks { point } => (point, Decision::Asks),
        ReviewAction::Skip { point } => (point, Decision::Skipped),
    };
    may_decide(&home, &meta, &caller)?;
    let mut ledger = Ledger::hold(&home, &meta)?;
    decide(&mut ledger.record, point, decision)?;
    ledger.save()?;
    println!("{}", listed(&ledger.record));
    Ok(())
}
