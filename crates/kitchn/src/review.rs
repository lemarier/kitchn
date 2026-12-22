//! What people and review bots said on a cook's pull request, as numbered
//! points, and what became of each.
//!
//! The heartbeat learns from the tick's one status read that something was
//! said ([`crate::github_status::Activity`]) and only then reads it
//! ([`watch`], [`github`]). `kitchn fix --pr-threads` hands the points that
//! had no round yet to a fresh agent ([`round`]), which records for each
//! whether it was fixed, rejected or waits for the owner ([`command`]). The replies go out
//! behind the review desk's gate, on the owner's own yes ([`reply`]).
//!
//! `tasks/<cook>/review.json` holds the points. Whoever changes it holds
//! `review.lock` beside it ([`Ledger`]); the board reads the file alone,
//! which is always replaced whole. GitHub only for now.

pub mod command;
pub mod github;
pub mod reply;
pub mod round;
pub mod watch;

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::adopt::{clip_chars, one_line, printable};
use crate::code_host::CodeHost;
use crate::github_status::Activity;

/// The most characters kept of one comment.
const MAX_SAID: usize = 4000;
/// The most characters of a comment shown with its reply.
const MAX_LAST_WORDS: usize = 160;
/// The most comments kept of one thread: the first and the latest.
const MAX_COMMENTS: usize = 6;
/// What GitHub calls a thread, a review or a comment.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NodeId(String);

impl NodeId {
    /// `id`, when it is one: letters, digits, `_`, `-` and `=`.
    ///
    /// # Errors
    /// When it is anything else.
    pub fn new(id: &str) -> Result<Self> {
        let safe = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'=');
        if id.is_empty() || !id.bytes().all(safe) {
            bail!("{id:?} is no GitHub id");
        }
        Ok(Self(id.to_owned()))
    }

    /// The id's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for NodeId {
    type Error = anyhow::Error;
    fn try_from(id: String) -> Result<Self> {
        Self::new(&id)
    }
}

impl From<NodeId> for String {
    fn from(id: NodeId) -> Self {
        id.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a point was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Place {
    /// A review thread on a file.
    Thread {
        /// The file.
        path: String,
        /// The line, as it is now or was when the thread was opened.
        line: Option<u64>,
        /// Whether the code under it changed since.
        outdated: bool,
    },
    /// A review's own text.
    Review,
    /// A comment on the pull request's page.
    Comment,
}

/// One comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Said {
    /// Its author's login.
    pub author: String,
    /// Its text (untrusted), clipped.
    pub text: String,
}

/// What was decided about a point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Decision {
    /// A commit of the branch settles it.
    Fixed {
        /// The commit, whole.
        commit: String,
        /// What the reply adds to naming it.
        note: Option<String>,
    },
    /// It is not to be changed.
    Rejected {
        /// Why: the reply.
        why: String,
    },
    /// The owner was asked.
    Asks,
    /// It asks for nothing (a summary, thanks): no reply.
    Skipped,
}

/// How far a point's reply went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Reply {
    /// It was being sent: unless GitHub shows it, nobody knows.
    Sending,
    /// It is on the pull request.
    Posted {
        /// Its page.
        url: String,
        /// Whether its thread was resolved after it.
        resolved: bool,
    },
}

/// One point of a review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    /// Its number, from 1, for as long as the pull request lives.
    pub n: u32,
    /// The thread, review or comment.
    pub id: NodeId,
    /// Where it was made.
    pub place: Place,
    /// The last comment in it that is not kitchn's reply.
    pub latest: NodeId,
    /// Its page.
    pub url: String,
    /// What was said, oldest first; never empty.
    pub said: Vec<Said>,
    /// Whether its thread is resolved.
    pub resolved: bool,
    /// The fix round it was given to; [`round::ADOPTION`] for a first brief.
    pub round: Option<u32>,
    /// What was decided.
    pub decision: Option<Decision>,
    /// How far its reply went.
    pub reply: Option<Reply>,
}

impl Point {
    /// Whether nobody decided about it yet and it still matters.
    const fn undecided(&self) -> bool {
        self.decision.is_none() && !self.resolved
    }

    /// Its author: whoever made the point.
    fn author(&self) -> &str {
        self.said.first().map_or("?", |s| s.author.as_str())
    }

    /// The start of the last thing said in it, on one line.
    fn last_words(&self) -> String {
        let text = self.said.last().map_or("", |s| s.text.as_str());
        clip_chars(&one_line(text), MAX_LAST_WORDS)
    }

    /// Where it is, as people say it: `src/a.rs:4`, `review`, `comment`.
    fn at(&self) -> String {
        match &self.place {
            Place::Thread { path, line, .. } => {
                let line = line.map_or_else(|| "?".to_owned(), |l| l.to_string());
                format!("{path}:{line}")
            }
            Place::Review => "review".to_owned(),
            Place::Comment => "comment".to_owned(),
        }
    }

    /// The reply its decision makes, if it makes one.
    fn reply_text(&self) -> Option<String> {
        match self.decision.as_ref()? {
            Decision::Fixed { commit, note } => {
                let short = commit.get(..10).unwrap_or(commit);
                Some(match note {
                    Some(note) => format!("Fixed in {short}. {note}"),
                    None => format!("Fixed in {short}."),
                })
            }
            Decision::Rejected { why } => Some(why.clone()),
            Decision::Asks | Decision::Skipped => None,
        }
    }

    /// Whether it waits for its reply, or for its thread to be resolved.
    fn unsent(&self) -> bool {
        self.reply_text().is_some()
            && match (&self.reply, &self.place) {
                (None | Some(Reply::Sending), _) => !self.resolved,
                (Some(Reply::Posted { resolved, .. }), Place::Thread { .. }) => {
                    !resolved && !self.resolved
                }
                (Some(Reply::Posted { .. }), Place::Review | Place::Comment) => false,
            }
    }

    /// Forgets what was decided: something new was said.
    fn reopen(&mut self) {
        self.round = None;
        self.decision = None;
        self.reply = None;
    }
}

/// What one pull request's review came to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Record {
    /// The pull request.
    pub pr: u64,
    /// What had been said when the points were last read whole.
    pub seen: Option<Activity>,
    /// What had been said when the sous-chef was last told.
    pub told: Option<Activity>,
    /// Unresolved or not, threads GitHub has beyond those read.
    pub unread: u64,
    /// Its points, by number.
    pub points: Vec<Point>,
    /// The open question to post the replies.
    pub request: Option<reply::Request>,
}

/// How the points stand.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    points: usize,
    fixed: usize,
    rejected: usize,
    asks: usize,
}

impl fmt::Display for Counts {
    /// `review: 6 points, 4 fixed, 1 rejected, 1 asks you`; what is none is
    /// left out.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let points = if self.points == 1 { "point" } else { "points" };
        write!(f, "review: {} {points}", self.points)?;
        let asks = if self.asks == 1 {
            "asks you"
        } else {
            "ask you"
        };
        for (n, what) in [
            (self.fixed, "fixed"),
            (self.rejected, "rejected"),
            (self.asks, asks),
        ] {
            if n > 0 {
                write!(f, ", {n} {what}")?;
            }
        }
        Ok(())
    }
}

impl Record {
    /// An empty one for pull request `pr`.
    fn of(pr: u64) -> Self {
        Self {
            pr,
            ..Self::default()
        }
    }

    /// How the points stand; none when there is no point. One that asks for
    /// nothing is not counted, nor one resolved before anyone decided.
    #[must_use]
    pub fn counts(&self) -> Option<Counts> {
        let mut c = Counts::default();
        for p in &self.points {
            match &p.decision {
                Some(Decision::Fixed { .. }) => c.fixed = c.fixed.saturating_add(1),
                Some(Decision::Rejected { .. }) => c.rejected = c.rejected.saturating_add(1),
                Some(Decision::Asks) => c.asks = c.asks.saturating_add(1),
                None if !p.resolved => {}
                Some(Decision::Skipped) | None => continue,
            }
            c.points = c.points.saturating_add(1);
        }
        (c.points > 0).then_some(c)
    }

    /// The points that still wait for a decision, the owner's included.
    fn open(&self) -> impl Iterator<Item = &Point> {
        self.points
            .iter()
            .filter(|p| p.undecided() || (p.decision == Some(Decision::Asks) && !p.resolved))
    }

    /// The undecided points no round took yet.
    fn fresh(&self) -> impl Iterator<Item = &Point> {
        self.points
            .iter()
            .filter(|p| p.undecided() && p.round.is_none())
    }

    fn point_mut(&mut self, n: u32) -> Result<&mut Point> {
        let pr = self.pr;
        self.points
            .iter_mut()
            .find(|p| p.n == n)
            .with_context(|| format!("#{pr}'s review has no point {n}: see kitchn review list"))
    }

    /// Takes in what the pull request says now. A new thread, review or
    /// comment is a new point; a known one where somebody else spoke since,
    /// or whose resolved thread was opened again, is undecided again. What is
    /// said in a thread that stays resolved changes nothing.
    /// A reply found on the pull request is marked posted.
    fn merge(&mut self, live: github::Live) {
        self.unread = live.unread;
        for item in live.items {
            let Some(p) = self.points.iter_mut().find(|p| p.id == item.id) else {
                if item.resolved {
                    continue;
                }
                let n = self.points.iter().map(|p| p.n).max().unwrap_or(0);
                self.points.push(Point {
                    n: n.saturating_add(1),
                    id: item.id,
                    place: item.place,
                    latest: item.latest,
                    url: item.url,
                    said: item.said,
                    resolved: false,
                    round: None,
                    decision: None,
                    reply: None,
                });
                continue;
            };
            // Bots answer in resolved threads too: that settles as it was.
            if !item.resolved && (p.latest != item.latest || p.resolved) {
                p.reopen();
            }
            p.latest = item.latest;
            p.place = item.place;
            p.said = item.said;
            p.resolved = item.resolved;
            if let Some(url) = item.reply
                && matches!(p.reply, None | Some(Reply::Sending))
                && p.decision.is_some()
            {
                p.reply = Some(Reply::Posted {
                    url,
                    resolved: p.resolved,
                });
            }
        }
    }
}

/// Where a cook's points are kept.
fn file_of(home: &Home, id: &TaskId) -> PathBuf {
    home.task_dir(id).join("review.json")
}

/// The points kept in `file`; none when there is no file. They hold
/// decisions nothing else does, so one that does not read is an error.
fn read(file: &Path) -> Result<Option<Record>> {
    match fs::read_to_string(file) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("{} does not read", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

/// `meta`'s points as last kept, those of its pull request now.
///
/// # Errors
/// When the file does not read.
pub fn load(home: &Home, meta: &TaskMeta) -> Result<Option<Record>> {
    Ok(read(&file_of(home, &meta.id))?.filter(|r| Some(r.pr) == meta.pr))
}

/// What the board says of `meta`'s review, if there is anything to say.
#[must_use]
pub fn note(home: &Home, meta: &TaskMeta) -> Option<String> {
    match load(home, meta) {
        Ok(record) => record?.counts().map(|c| c.to_string()),
        Err(_) => Some("review: its record does not read".to_owned()),
    }
}

/// A cook's points, held: nobody else changes them until it is dropped.
/// Taken before the house lock when both are needed, never after.
struct Ledger {
    file: PathBuf,
    record: Record,
    _lock: fs::File,
}

impl Ledger {
    /// Holds the points of `meta`'s pull request, empty for one never read.
    fn hold(home: &Home, meta: &TaskMeta) -> Result<Self> {
        let pr = meta
            .pr
            .with_context(|| format!("{} has no pull request", meta.id))?;
        let file = file_of(home, &meta.id);
        let lock = crate::github_status::lock(&file)?;
        let record = read(&file)?
            .filter(|r| r.pr == pr)
            .unwrap_or_else(|| Record::of(pr));
        Ok(Self {
            file,
            record,
            _lock: lock,
        })
    }

    fn save(&self) -> Result<()> {
        crate::github_status::replace(&self.file, &self.record)
    }

    /// Reads the pull request's review, keeps what is new in it, and gives
    /// what the read held.
    fn refresh(&mut self, host: &CodeHost, task: &TaskId) -> Result<BTreeSet<NodeId>> {
        let live = github::read(host, self.record.pr, task)?;
        let held = live.items.iter().map(|i| i.id.clone()).collect();
        let older = live.older.clone();
        self.record.merge(live);
        self.save()?;
        if let Some(cursor) = older {
            self.find_older_replies(host, task, &cursor)?;
        }
        Ok(held)
    }

    /// Marks posted each reply on the page that may have gone out and is
    /// among the comments before `cursor`.
    fn find_older_replies(&mut self, host: &CodeHost, task: &TaskId, cursor: &str) -> Result<()> {
        let pr = self.record.pr;
        for p in &mut self.record.points {
            let on_page = match p.place {
                Place::Review | Place::Comment => true,
                Place::Thread { .. } => false,
            };
            if !on_page || p.reply != Some(Reply::Sending) {
                continue;
            }
            let mark = github::marker(task, &p.latest);
            if let Some(url) = github::older_reply(host, pr, cursor, &mark)? {
                p.reply = Some(Reply::Posted {
                    url,
                    resolved: false,
                });
            }
        }
        self.save()
    }
}

/// Whether kitchn handles reviews on `host`.
fn supported(host: &CodeHost) -> bool {
    match host {
        CodeHost::GitHub { .. } => true,
        CodeHost::GitLab { .. } | CodeHost::Azure(_) | CodeHost::Local { .. } => false,
    }
}

/// `text` as it is kept: its HTML comments out, nothing that could move a
/// cursor, and at most [`MAX_SAID`] characters.
fn kept(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_SAID));
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("<!--") {
        out.push_str(before);
        rest = after.split_once("-->").map_or("", |(_, r)| r);
    }
    out.push_str(rest);
    clip_chars(printable(&out).trim(), MAX_SAID)
}

#[cfg(test)]
mod tests;
