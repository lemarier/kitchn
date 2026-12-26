//! Landing several branches as one: each is judged on its own (the fixed
//! checks, the per-commit check, the pass), a few at a time; those that
//! pass are put one after the other on the target, the repository's checks
//! run once on the last, and one push lands them all. When those checks
//! fail, halving the batch finds the task that breaks them; the rest land.
//! One task is a batch of one.
//!
//! Commits are rebased in throwaway checkouts: a cook's branch follows only
//! once origin serves the result ([`super::landed`]). What is about to be
//! pushed is recorded first ([`LANDING`]), so a landing cut short between
//! the push and its records is recognized by the next one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use kitchn_core::{Home, PassBrief, Role, TaskId, TaskMeta};

use super::commits::Checkouts;
use super::{
    Checked, Checks, Env, LANDED, Landing, NotPassed, Outcome, Policy, REVIEWED_HEAD,
    REVIEWED_ONTO, Scratch, docs, git, git_remote, is_ancestor, remote_heads, short, target_branch,
};

/// How many tasks are judged at once: each may build and runs an agent.
const AT_ONCE: usize = 3;

/// How many branches run their per-commit checks at once, each in a build
/// folder of its own: one folder would make them wait for each other, and
/// each folder builds the dependencies once.
const COMMIT_CHECKS_AT_ONCE: usize = 2;

/// The least time a push gets to be confirmed, past the deadline if need
/// be: an unconfirmed push is worse than a late one.
const CONFIRM: Duration = Duration::from_secs(60);

/// The cook record's landing under way: written before the push, gone once
/// it is known to have landed or not.
const LANDING: &str = "landing";

/// Runs the pass on a brief, in this folder; its final message.
pub type Pass<'a> = dyn Fn(&TaskMeta, &PassBrief, &Path) -> Result<String> + Sync + 'a;

/// How a batch lands.
pub struct Batch<'a> {
    /// The house.
    pub home: &'a Home,
    /// The branch of origin (default: the cooks' base, the same for all).
    pub onto: Option<&'a str>,
    /// Check and judge everything, push nothing.
    pub dry_run: bool,
    /// What the project holds it to.
    pub policy: &'a Policy,
    /// The project's git credentials.
    pub env: &'a Env,
    /// Runs the pass.
    pub pass: &'a Pass<'a>,
}

/// Each task and what it came to, in the order given; an error is one that
/// says nothing about its branch.
pub type Results = Vec<(TaskId, Result<Outcome>)>;

/// What origin serves, read once for the whole batch.
pub(super) struct Origin {
    pub(super) onto: String,
    /// The target's head; none: origin has no such branch.
    pub(super) target: Option<String>,
    /// The heads of the cooks' own branches there, by branch.
    pub(super) pushed: BTreeMap<String, String>,
}

/// One task's branch in the batch, on top of those before it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Link {
    /// Its place in the order.
    at: usize,
    /// Its last commit there.
    tip: String,
    /// How many commits it adds.
    count: usize,
}

/// Where a cook's branch is and lands.
struct Place {
    wt: PathBuf,
    onto: String,
    /// The repository its worktree belongs to: git's common folder.
    repository: PathBuf,
}

/// A judged branch waiting for its place in the batch.
struct Ready<'a> {
    /// Its place in the tasks given.
    slot: usize,
    cook: &'a TaskMeta,
    checked: Checked,
}

/// Lands `cooks`, in this order (one whose branch is on origin goes first:
/// its commits cannot be rebased).
///
/// # Errors
/// When the batch cannot run: tasks of several repositories or targets,
/// one named twice, or origin does not answer.
pub fn land(b: &Batch<'_>, cooks: &[TaskMeta]) -> Result<Results> {
    let mut named = BTreeSet::new();
    if let Some(twice) = cooks.iter().find(|c| !named.insert(c.id.as_str())) {
        bail!("{} is named twice", twice.id);
    }
    let mut results: BTreeMap<usize, Result<Outcome>> = BTreeMap::new();
    let mut placed: Vec<(usize, &TaskMeta, Place)> = Vec::with_capacity(cooks.len());
    for (slot, cook) in cooks.iter().enumerate() {
        match place(cook, b.onto) {
            Ok(p) => placed.push((slot, cook, p)),
            Err(e) => {
                results.insert(slot, Err(e));
            }
        }
    }
    if let Some((_, first, at)) = placed.first() {
        same_place(first, at, &placed)?;
        let branches: Vec<&str> = placed
            .iter()
            .filter_map(|(_, c, _)| c.branch.as_deref())
            .collect();
        let origin = look(&at.wt, &at.onto, b.env, b.policy.until, &branches)?;
        let heads: Vec<Option<String>> = placed
            .iter()
            .map(|(_, c, _)| {
                let branch = c.branch.as_deref()?;
                super::commit_of(&at.wt, &format!("refs/heads/{branch}")).ok()
            })
            .collect();
        let checkouts = Checkouts::new(
            b.home.task_dir(&first.id).join("land-commits"),
            COMMIT_CHECKS_AT_ONCE,
        );
        let judged = each(placed.len(), AT_ONCE, |i| {
            placed
                .get(i)
                .map(|(_, cook, _)| super::judge(b, cook, &origin, &checkouts))
        });
        // Its build output goes before the repository's checks need the disk.
        drop(checkouts);
        let mut ready = Vec::with_capacity(placed.len());
        let mut out = Vec::new();
        for (((slot, cook, _), judged), head) in placed.iter().zip(judged).zip(heads) {
            let judged = judged.flatten();
            if !matches!(judged, Some(Ok(Ok(_))))
                && let Some(head) = head
            {
                out.push((&cook.id, head));
            }
            match judged {
                Some(Ok(Ok(checked))) => ready.push(Ready {
                    slot: *slot,
                    cook,
                    checked,
                }),
                Some(Ok(Err(out))) => {
                    results.insert(*slot, Ok(out));
                }
                Some(Err(e)) => {
                    results.insert(*slot, Err(e));
                }
                None => {}
            }
        }
        // Commits on origin are never rewritten: such a branch lands as it
        // is or not at all, so it goes before those that can move.
        ready.sort_by_key(|r| r.checked.pushed.is_none());
        if let Some(target) = &origin.target {
            results.extend(combine(
                b,
                &origin.onto,
                target,
                &ready,
                &out,
                cooks.len() == 1,
            )?);
        }
    }
    Ok(cooks
        .iter()
        .enumerate()
        .map(|(slot, c)| {
            let result = results
                .remove(&slot)
                .unwrap_or_else(|| Err(anyhow!("judging it stopped unexpectedly")));
            (c.id.clone(), result)
        })
        .collect())
}

/// Refuses a batch whose tasks do not all land where `first` does, at `at`.
fn same_place(first: &TaskMeta, at: &Place, placed: &[(usize, &TaskMeta, Place)]) -> Result<()> {
    for (_, cook, p) in placed {
        if p.onto != at.onto {
            bail!(
                "{} lands on {}, {} on {}: name one branch with --onto",
                first.id,
                at.onto,
                cook.id,
                p.onto
            );
        }
        if p.repository != at.repository {
            bail!(
                "{} and {} are in different repositories: land them apart",
                first.id,
                cook.id
            );
        }
    }
    Ok(())
}

/// Where `cook`'s branch is, and lands with `onto`.
fn place(cook: &TaskMeta, onto: Option<&str>) -> Result<Place> {
    if cook.role != Role::Cook {
        bail!("{} is a {}; only a cook's branch lands", cook.id, cook.role);
    }
    let wt = cook
        .worktree
        .clone()
        .with_context(|| format!("{} has no worktree", cook.id))?;
    Ok(Place {
        onto: target_branch(cook, onto)?,
        repository: repository(&wt)?,
        wt,
    })
}

/// The repository the checkout `dir` belongs to: git's common folder.
pub(super) fn repository(dir: &Path) -> Result<PathBuf> {
    let at = git(
        dir,
        &[],
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .with_context(|| format!("{} is in no repository", dir.display()))?;
    Ok(PathBuf::from(at.trim()))
}

/// Asks origin once for the target `onto` and the cooks' own branches, and
/// fetches those it has into the repository of `wt`.
pub(super) fn look(
    wt: &Path,
    onto: &str,
    env: &Env,
    until: Instant,
    branches: &[&str],
) -> Result<Origin> {
    let asked: Vec<&str> = std::iter::once(onto)
        .chain(branches.iter().copied())
        .collect();
    let mut heads = remote_heads(wt, env, until, super::ORIGIN, &asked)?.into_iter();
    let target = heads.next().flatten();
    let pushed: BTreeMap<String, String> = branches
        .iter()
        .zip(heads)
        .filter_map(|(name, sha)| Some(((*name).to_owned(), sha?)))
        .collect();
    if target.is_some() {
        let names = std::iter::once(onto).chain(pushed.keys().map(String::as_str));
        super::fetch(wt, env, until, super::ORIGIN, names)?;
    }
    Ok(Origin {
        onto: onto.to_owned(),
        target,
        pushed,
    })
}

/// Runs `work` for each of `0..n`, at most `at_once` together: what each
/// gave, in order; `None` for one that stopped without giving anything.
fn each<T: Send>(n: usize, at_once: usize, work: impl Fn(usize) -> T + Sync) -> Vec<Option<T>> {
    let next = AtomicUsize::new(0);
    let done = Mutex::new(BTreeMap::new());
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..at_once.min(n))
            .map(|_| {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= n {
                            break;
                        }
                        let out = work(i);
                        done.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(i, out);
                    }
                })
            })
            .collect();
        for w in workers {
            // One that stopped leaves its slot empty; the others go on.
            let _ = w.join();
        }
    });
    let mut done = done
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (0..n).map(|i| done.remove(&i)).collect()
}

/// Why a branch has no place in the chain.
enum Left {
    /// The chain holds its changes already.
    Held(String),
    /// It cannot go on the ones before it.
    Out(String),
}

impl Left {
    fn why(&self) -> &str {
        match self {
            Self::Held(why) | Self::Out(why) => why,
        }
    }
}

/// The branches put one after the other on the target.
struct Chain<'a> {
    b: &'a Batch<'a>,
    /// The branch of origin they land on.
    onto: &'a str,
    target: &'a str,
    ready: &'a [Ready<'a>],
    /// The tasks that do not land since they were judged, and their heads.
    out: &'a [(&'a TaskId, String)],
    links: Vec<Link>,
    /// Those that could not be put on the ones before them, and why.
    dropped: BTreeMap<usize, Left>,
    /// Those that break the checks, and how.
    broken: BTreeMap<usize, String>,
}

impl Chain<'_> {
    /// The commit after the first `len` branches; 0: the target.
    fn tip(&self, len: usize) -> &str {
        len.checked_sub(1)
            .and_then(|i| self.links.get(i))
            .map_or(self.target, |l| l.tip.as_str())
    }

    /// Puts the branches from place `from` on, but those that broke the
    /// checks, on the chain.
    fn extend(&mut self, from: usize) {
        for (at, r) in self.ready.iter().enumerate().skip(from) {
            if self.broken.contains_key(&at) {
                continue;
            }
            match self.put(r) {
                Ok(Ok((tip, count))) => self.links.push(Link { at, tip, count }),
                Ok(Err(why)) => {
                    self.dropped.insert(at, why);
                }
                Err(e) => {
                    let why = format!("it could not join the batch: {e:#}");
                    self.dropped.insert(at, Left::Out(why));
                }
            }
        }
    }

    /// The task whose branch `r` is on top of, when that one does not land:
    /// landing `r` would bring its commits in.
    fn on_top_of(&self, r: &Ready<'_>) -> Result<Option<&TaskId>> {
        let dropped = self
            .dropped
            .iter()
            .filter(|(_, left)| matches!(left, Left::Out(_)))
            .map(|(at, _)| at);
        let out = self.out.iter().map(|(id, head)| (*id, head)).chain(
            self.broken.keys().chain(dropped).filter_map(|at| {
                let o = self.ready.get(*at)?;
                Some((&o.cook.id, &o.checked.own))
            }),
        );
        for (id, head) in out {
            let wt = &r.checked.wt;
            // What the target holds has landed already.
            if is_ancestor(wt, head, &r.checked.own)? && !is_ancestor(wt, head, self.target)? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// `r` on the chain's end: its new last commit and how many it adds, or
    /// why it does not go there.
    fn put(&self, r: &Ready<'_>) -> Result<std::result::Result<(String, usize), Left>> {
        if let Some(id) = self.on_top_of(r)? {
            return Ok(Err(Left::Out(format!(
                "its branch holds the commits of {id}, which does not land: land it after that one"
            ))));
        }
        let c = &r.checked;
        let base = self.tip(self.links.len());
        let tip = if is_ancestor(&c.wt, base, &c.head)? {
            c.head.clone()
        } else {
            if let Some(p) = &c.pushed
                && !is_ancestor(&c.wt, p, base)?
            {
                return Ok(Err(Left::Out(format!(
                    "its commits are on origin, and landing it after {} would rewrite them: pushed commits are never rewritten",
                    self.end()
                ))));
            }
            let dir = self.b.home.task_dir(&r.cook.id).join("land-chain");
            let scratch = Scratch::new(&c.wt, &dir, &c.head)?;
            let left = self
                .b
                .policy
                .until
                .saturating_duration_since(Instant::now());
            let who = crate::identity::rewrite_env(self.b.home, &scratch.dir);
            match crate::rebase::replay(
                &scratch.dir,
                &c.head,
                base,
                left,
                &who,
                crate::rebase::Sign::AsBefore,
            )? {
                Ok(tip) => tip,
                Err(why) => {
                    return Ok(Err(Left::Out(format!(
                        "left out of the batch, after {}: {why}",
                        self.end()
                    ))));
                }
            }
        };
        let count: usize = git(
            &c.wt,
            &[],
            &["rev-list", "--count", &format!("{base}..{tip}")],
        )?
        .trim()
        .parse()
        .context("counting its commits")?;
        if count == 0 {
            return Ok(Err(Left::Held(format!(
                "nothing left to land: its changes are already in {}",
                self.end()
            ))));
        }
        Ok(Ok((tip, count)))
    }

    /// What the next branch goes on: the tasks before it, by id, or the
    /// target.
    fn end(&self) -> String {
        if self.links.is_empty() {
            format!("origin/{}", self.onto)
        } else {
            self.names(self.links.len())
        }
    }

    /// The tasks of the first `len` branches, by id.
    fn names(&self, len: usize) -> String {
        self.links
            .iter()
            .take(len)
            .filter_map(|l| self.ready.get(l.at))
            .map(|r| r.cook.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Takes the branch at link `i` out for breaking the checks, and puts
    /// those after it, left out ones included, on what is before it.
    fn remove(&mut self, i: usize, why: String) {
        let Some(at) = self.links.get(i).map(|l| l.at) else {
            return;
        };
        self.broken.insert(at, why);
        self.links.truncate(i);
        self.dropped.retain(|d, _| *d < at);
        self.extend(at.saturating_add(1));
    }
}

/// Which of `len` branches breaks the checks, when `check` (of the first n
/// of them together) fails for all: its index and why, found by halving.
/// The first `good` are known to pass. `Err`: a check that could not run.
fn first_broken(
    len: usize,
    good: usize,
    mut check: impl FnMut(usize) -> std::result::Result<(), NotPassed>,
) -> std::result::Result<Option<(usize, String)>, String> {
    let (mut passes, mut fails) = (good, len);
    if passes >= fails {
        return Ok(None);
    }
    let mut why = match check(fails) {
        Ok(()) => return Ok(None),
        Err(NotPassed::Failed(why)) => why,
        Err(NotPassed::Unknown(why)) => return Err(why),
    };
    while fails.saturating_sub(passes) > 1 {
        let half = usize::midpoint(passes, fails);
        match check(half) {
            Ok(()) => passes = half,
            Err(NotPassed::Failed(w)) => (fails, why) = (half, w),
            Err(NotPassed::Unknown(w)) => return Err(w),
        }
    }
    Ok(Some((passes, why)))
}

/// Puts `ready` one after the other on `target`, checks the end once,
/// takes out what breaks the checks, and pushes the rest; what each came
/// to, by its slot. `out`: the tasks that already do not land, and their
/// heads. `alone`: the batch was one task from the start.
fn combine(
    b: &Batch<'_>,
    onto: &str,
    target: &str,
    ready: &[Ready<'_>],
    out: &[(&TaskId, String)],
    alone: bool,
) -> Result<BTreeMap<usize, Result<Outcome>>> {
    let mut chain = Chain {
        b,
        onto,
        target,
        ready,
        out,
        links: Vec::new(),
        dropped: BTreeMap::new(),
        broken: BTreeMap::new(),
    };
    chain.extend(0);
    let stopped = settle(&mut chain, onto, alone);
    let mut out: BTreeMap<usize, Result<Outcome>> = BTreeMap::new();
    for (at, left) in &chain.dropped {
        if let Some(r) = ready.get(*at) {
            out.insert(r.slot, Ok(Outcome::Refused(vec![left.why().to_owned()])));
        }
    }
    for (at, why) in &chain.broken {
        if let Some(r) = ready.get(*at) {
            let outcome = if alone {
                Outcome::Refused(vec![why.clone()])
            } else {
                Outcome::Broke(why.clone())
            };
            out.insert(r.slot, Ok(outcome));
        }
    }
    let landings: Vec<(&Ready<'_>, Landing)> = chain
        .links
        .iter()
        .filter_map(|l| {
            let r = ready.get(l.at)?;
            Some((
                r,
                Landing {
                    head: l.tip.clone(),
                    onto: onto.to_owned(),
                    count: l.count,
                    from: (l.tip != r.checked.own).then(|| r.checked.own.clone()),
                },
            ))
        })
        .collect();
    if let Err(why) = stopped {
        for (r, _) in landings {
            out.insert(r.slot, Ok(Outcome::Refused(vec![why.clone()])));
        }
        return Ok(out);
    }
    if b.dry_run {
        out.extend(
            landings
                .into_iter()
                .map(|(r, l)| (r.slot, Ok(Outcome::Ready(l)))),
        );
        return Ok(out);
    }
    out.extend(send(b, &landings)?);
    Ok(out)
}

/// Checks the chain's end until it passes, taking out the branch that
/// breaks it each time. `Err` says why nothing can be said of what is left:
/// checks that could not run, or a target that fails by itself. One set of
/// checks judges all that is left: that of documents when it changes
/// nothing else.
fn settle(chain: &mut Chain<'_>, onto: &str, alone: bool) -> std::result::Result<(), String> {
    let (mut good, mut target_passes) = (0, alone);
    let mut judged_as = None;
    loop {
        let Some(r) = chain.links.first().and_then(|l| chain.ready.get(l.at)) else {
            return Ok(());
        };
        let end = chain.tip(chain.links.len());
        let documents = docs::only(&r.checked.wt, Some(chain.target), end)
            .map_err(|e| format!("the checks could not run: reading what changes failed: {e:#}"))?
            .then_some(chain.target);
        // What passed the other checks says nothing about these.
        if judged_as.replace(documents).is_some_and(|d| d != documents) {
            (good, target_passes) = (0, alone);
        }
        let policy = chain.b.policy;
        let checks = Checks {
            home: chain.b.home,
            task: &r.cook.id,
            wt: &r.checked.wt,
            env: &policy.env,
            sandbox: &policy.sandbox,
            until: policy.until,
        };
        let check = |len: usize| {
            checks
                .repository(chain.tip(len), policy.check_command.as_deref(), documents)
                .map(drop)
        };
        let Some((i, why)) = first_broken(chain.links.len(), good, check)? else {
            return Ok(());
        };
        // Broken from the first on: before blaming it, ask the target.
        if i == 0 && !target_passes {
            check(0).map_err(|e| {
                format!("origin/{onto} does not pass the checks by itself, so nothing can land on it: {e}")
            })?;
            target_passes = true;
        }
        let why = if i == 0 {
            why
        } else {
            format!("with {} before it, {why}", chain.names(i))
        };
        chain.remove(i, why);
        good = i;
    }
}

/// Pushes the last of `landings` once, without force, and records each.
fn send(
    b: &Batch<'_>,
    landings: &[(&Ready<'_>, Landing)],
) -> Result<BTreeMap<usize, Result<Outcome>>> {
    let Some((last, end)) = landings.last() else {
        return Ok(BTreeMap::new());
    };
    // Judging took a while: what is pushed is still what was reviewed.
    for (r, _) in landings {
        let now = b.home.load(&r.cook.id)?;
        if [REVIEWED_HEAD, REVIEWED_ONTO]
            .iter()
            .any(|k| now.extra_str(k) != r.cook.extra_str(k))
        {
            bail!(
                "nothing was pushed: the review of {} changed while it was judged; land again",
                r.cook.id
            );
        }
    }
    for (r, l) in landings {
        let under_way = serde_json::to_value(l).context("recording the landing under way")?;
        b.home.update(&r.cook.id, |m| {
            m.extra.insert(LANDING.into(), under_way);
        })?;
    }
    let pushed = push(
        &last.checked.wt,
        b.env,
        b.policy.until,
        super::ORIGIN,
        (&end.head, &end.onto),
    );
    Ok(landings
        .iter()
        .map(|(r, l)| {
            let id = &r.cook.id;
            let result = match &pushed {
                Pushed::Served => {
                    record(b.home, id, l);
                    Ok(Outcome::Landed(l.clone()))
                }
                Pushed::Not(why) => {
                    forget(b.home, id);
                    Err(anyhow!("nothing was pushed: {why}"))
                }
                Pushed::Unknown(why) => Err(anyhow!(
                    "it may have landed on origin/{} at {}, but origin did not confirm it: {why}. kitchn land {id} finds out",
                    l.onto,
                    short(&l.head)
                )),
            };
            (r.slot, result)
        })
        .collect())
}

/// What became of a push, as origin tells it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Pushed {
    /// Origin's branch holds the commit.
    Served,
    /// It does not.
    Not(String),
    /// Origin did not say.
    Unknown(String),
}

/// Pushes `head` to origin's branch `onto` without force, so a branch that
/// moved since it was read refuses it, and asks origin what it serves now:
/// the push's own answer can be lost. One cut short by the deadline may
/// still arrive after origin was asked, so its outcome is unknown.
pub(crate) fn push(
    wt: &Path,
    env: &Env,
    until: Instant,
    remote: &str,
    (head, onto): (&str, &str),
) -> Pushed {
    let sent = git_remote(
        wt,
        env,
        until,
        // The branch and nothing else, whatever git is set to add: no tag
        // on its commits, no submodule's branch.
        &[
            "push",
            "-q",
            "--no-follow-tags",
            "--recurse-submodules=check",
            remote,
            &format!("{head}:refs/heads/{onto}"),
        ],
    );
    let until = until.max(Instant::now() + CONFIRM);
    let serves = || -> Result<bool> {
        let heads = remote_heads(wt, env, until, remote, &[onto])?;
        match heads.first().cloned().flatten() {
            None => Ok(false),
            Some(s) if s == head => Ok(true),
            // Someone may have pushed on top of it already.
            Some(s) => {
                super::fetch(wt, env, until, remote, std::iter::once(onto))?;
                is_ancestor(wt, head, &s)
            }
        }
    };
    match (sent, serves()) {
        (_, Ok(true)) => Pushed::Served,
        (Err(e), Ok(false)) if cut_short(&e) => Pushed::Unknown(format!("{e:#}")),
        (Err(e), Ok(false)) => Pushed::Not(format!("{e:#}")),
        (Ok(_), Ok(false)) => {
            Pushed::Unknown("the push went through, yet the branch does not hold it".into())
        }
        (Err(e), Err(ask)) => Pushed::Unknown(format!("{e:#}; {ask:#}")),
        (Ok(_), Err(ask)) => Pushed::Unknown(format!("{ask:#}")),
    }
}

/// Whether `e` is of a command that was started and killed at its deadline.
fn cut_short(e: &anyhow::Error) -> bool {
    e.chain()
        .filter_map(|c| c.downcast_ref::<std::io::Error>())
        .any(|io| io.kind() == std::io::ErrorKind::TimedOut)
}

/// Records that `id` landed as `l`. Origin has it already, so a record that
/// cannot be written is a warning: the landing under way stays noted, and
/// the next `kitchn land` finishes it.
fn record(home: &Home, id: &TaskId, l: &Landing) {
    let written = serde_json::to_value(l)
        .map_err(anyhow::Error::from)
        .and_then(|mut v| {
            if let Some(o) = v.as_object_mut() {
                o.insert("at".into(), crate::util::now_utc().into());
            }
            super::note_landed(home, id, l)?;
            home.update(id, |m| {
                m.extra.insert(LANDED.into(), v);
                m.extra.remove(LANDING);
            })?;
            Ok(())
        });
    if let Err(e) = written {
        crate::human::warn(&format!(
            "{id} landed, but its record does not say so ({e:#}): kitchn land {id} again records it"
        ));
    }
}

/// Drops the note of a landing that did not happen.
fn forget(home: &Home, id: &TaskId) {
    if let Err(e) = home.update(id, |m| m.extra.remove(LANDING)) {
        crate::human::warn(&format!("{id}'s record still says it is landing: {e:#}"));
    }
}

/// The landing of `cook` a kitchn started and never saw confirmed, when
/// `origin`'s target holds it: recorded now. One it does not hold did not
/// happen, and its note goes.
///
/// # Errors
/// When the note does not read, or git cannot tell.
pub(super) fn resumed(
    home: &Home,
    cook: &TaskMeta,
    wt: &Path,
    onto: &str,
    target: &str,
) -> Result<Option<Landing>> {
    let Some(noted) = cook.extra.get(LANDING) else {
        return Ok(None);
    };
    let l: Landing = serde_json::from_value(noted.clone())
        .with_context(|| format!("reading {}'s landing under way", cook.id))?;
    if l.onto != onto {
        return Ok(None);
    }
    // The target was just fetched, so a commit git does not have (dropped
    // since, as nothing held it) is not in it.
    if super::commit_of(wt, &l.head).is_ok() && is_ancestor(wt, &l.head, target)? {
        record(home, &cook.id, &l);
        return Ok(Some(l));
    }
    forget(home, &cook.id);
    Ok(None)
}

/// The tasks `kitchn land --ready` lands on `onto`: the open cooks of the
/// repository at `dir` reviewed for it whose branch is as it was reviewed
/// and has not landed, oldest first; and why others reviewed for it are
/// left out.
///
/// # Errors
/// When `dir` is in no repository or the tasks cannot be listed.
pub fn ready(home: &Home, dir: &Path, onto: &str) -> Result<(Vec<TaskMeta>, Vec<String>)> {
    let here = repository(dir)?;
    let (open, unread) = home.open_tasks()?;
    let mut left_out: Vec<String> = unread.iter().map(ToString::to_string).collect();
    let mut tasks = Vec::new();
    for m in open {
        if m.role != Role::Cook || m.extra_str(REVIEWED_ONTO).as_deref() != Some(onto) {
            continue;
        }
        let Some(wt) = m.worktree.as_deref().filter(|w| w.is_dir()) else {
            left_out.push(format!("{}: its worktree is gone", m.id));
            continue;
        };
        if repository(wt)? != here {
            continue;
        }
        match unchanged(&m, wt) {
            Ok(Some(true)) => tasks.push(m),
            Ok(Some(false)) => left_out.push(format!(
                "{}: its branch changed after the review: review it again, then kitchn land {} --reviewed <sha>",
                m.id, m.id
            )),
            Ok(None) => {}
            Err(e) => left_out.push(format!("{}: {e:#}", m.id)),
        }
    }
    tasks.sort_by(|a, b| (&a.created_at, a.id.as_str()).cmp(&(&b.created_at, b.id.as_str())));
    Ok((tasks, left_out))
}

/// Whether `cook`'s branch is still at the reviewed commit; `None` when it
/// landed as it is. The same files under other commits are not enough here:
/// nobody named this task, so nobody saw that its commits were rewritten.
fn unchanged(cook: &TaskMeta, wt: &Path) -> Result<Option<bool>> {
    let branch = cook.branch.as_deref().context("it has no branch")?;
    let reviewed = cook
        .extra_str(REVIEWED_HEAD)
        .context("it has no reviewed head")?;
    let head = super::commit_of(wt, &format!("refs/heads/{branch}"))?;
    if super::landed_as(cook).is_some_and(|l| l.head == head || l.from.as_ref() == Some(&head)) {
        return Ok(None);
    }
    Ok(Some(head == super::commit_of(wt, &reviewed)?))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::tests::{Kit, policy, sh};
    use super::super::{LANDED, ORIGIN, record_reviewed};
    use super::*;

    const WHY: &str = "\n\nShoppers asked for it.";

    /// A house with these cooks, each on its own branch from `main` in its
    /// own worktree of one repository, each with one commit adding (or
    /// changing) the file named, reviewed for `main`.
    struct House {
        k: Kit,
        cooks: Vec<TaskMeta>,
    }

    impl House {
        fn new(work: &[(&str, &str, &str)]) -> Self {
            let k = Kit::new();
            let mut house = Self {
                k,
                cooks: Vec::new(),
            };
            for (name, file, text) in work {
                house.add(name, "main", file, text);
            }
            house
        }

        fn add(&mut self, name: &str, base: &str, file: &str, text: &str) {
            let k = &self.k;
            let wt = k.wt.with_file_name(format!("wt-{name}"));
            sh(
                &k.wt,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    name,
                    &wt.display().to_string(),
                    base,
                ],
            );
            fs::write(wt.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
            sh(&wt, &["add", file]);
            sh(
                &wt,
                &[
                    "commit",
                    "-q",
                    "-m",
                    &format!("feat(shop): add {name}{WHY}"),
                ],
            );
            let cook = TaskMeta {
                id: id(name),
                worktree: Some(wt),
                branch: Some(name.into()),
                ..k.cook.clone()
            };
            k.home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
            record_reviewed(&k.home, &cook.id, "HEAD", Some("main"))
                .unwrap_or_else(|e| unreachable!("{e:#}"));
            self.cooks.push(self.load(name));
        }

        fn load(&self, name: &str) -> TaskMeta {
            self.k
                .home
                .load(&id(name))
                .unwrap_or_else(|e| unreachable!("{e}"))
        }

        fn head(&self, branch: &str) -> String {
            sh(&self.k.wt, &["rev-parse", &format!("refs/heads/{branch}")])
        }

        fn land_with(&self, check: &str, dry_run: bool, pass: &Pass<'_>) -> Result<Results> {
            let policy = Policy {
                check_command: Some(check.to_owned()),
                ..policy()
            };
            land(
                &Batch {
                    home: &self.k.home,
                    onto: None,
                    dry_run,
                    policy: &policy,
                    env: &[],
                    pass,
                },
                &self.cooks,
            )
        }

        /// Lands them all, the pass passing each; each outcome in order.
        fn land(&self, check: &str) -> Vec<Outcome> {
            outcomes(self.land_with(check, false, &|_, _, _| Ok("Verdict: pass".into())))
        }

        fn files_on_main(&self) -> Vec<String> {
            sh(&self.k.remote, &["ls-tree", "--name-only", "main"])
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    fn id(name: &str) -> TaskId {
        TaskId::new(&format!("shop-{name}")).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn outcomes(r: Result<Results>) -> Vec<Outcome> {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
            .into_iter()
            .map(|(id, o)| o.unwrap_or_else(|e| unreachable!("{id}: {e:#}")))
            .collect()
    }

    fn landing(o: &Outcome) -> &Landing {
        match o {
            Outcome::Landed(l) => l,
            other => unreachable!("{other:?}"),
        }
    }

    const THREE: &[(&str, &str, &str)] = &[
        ("lamp", "lamp.txt", "a lamp\n"),
        ("rug", "rug.txt", "a rug\n"),
        ("sofa", "sofa.txt", "a sofa\n"),
    ];

    #[test]
    fn a_push_killed_at_its_deadline_has_an_unknown_outcome() {
        let k = Kit::new();
        let head = k.commit("lamp.txt", "a lamp\n", "feat: add a lamp");
        let before = k.remote_main();
        let common = sh(
            &k.wt,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        );
        let hooks = Path::new(&common).join("hooks");
        std::fs::create_dir_all(&hooks).unwrap_or_else(|e| unreachable!("{e}"));
        // It waits for a line nobody writes.
        crate::test_exe::write(
            &hooks.join("pre-push"),
            "#!/bin/sh\nmkfifo \"$(git rev-parse --git-dir)/never\"\nread -r _ < \"$(git rev-parse --git-dir)/never\"\n",
        );
        let until = Instant::now() + Duration::from_secs(2);
        // In a group of its own, which the deadline ends whole: the hook too.
        let pushed = kitchn_core::child::Scope::new(Duration::from_secs(60))
            .enter(|| push(&k.wt, &[], until, ORIGIN, (&head, "main")));
        assert!(matches!(pushed, Pushed::Unknown(_)), "{pushed:?}");
        assert_eq!(k.remote_main(), before);
    }

    #[test]
    fn a_push_sends_the_branch_and_no_tag_or_submodule() {
        let k = Kit::new();
        let git = |dir: &Path, args: &[&str]| sh(dir, args);
        // A submodule with a commit its own origin does not have.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let shelf = tmp.path().join("shelf.git");
        let shelf = shelf.display().to_string();
        git(&k.wt, &["init", "-q", "--bare", &shelf]);
        let until = || Instant::now() + Duration::from_secs(60);
        let head = k.commit("lamp.txt", "a lamp\n", "feat: add a lamp");
        git(&k.wt, &["tag", "-a", "v9", "-m", "not yet", &head]);
        git(&k.wt, &["config", "push.followTags", "true"]);
        git(&k.wt, &["config", "push.recurseSubmodules", "on-demand"]);
        let pushed = push(&k.wt, &[], until(), ORIGIN, (&head, "main"));
        assert_eq!(pushed, Pushed::Served);
        assert_eq!(git(&k.wt, &["ls-remote", "--tags", ORIGIN]), "");

        let sub = k.wt.join("shelf");
        let path = sub.display().to_string();
        git(&k.wt, &["init", "-q", &path]);
        for (key, value) in [
            ("user.name", "Dana"),
            ("user.email", "dana@acme.test"),
            ("commit.gpgsign", "false"),
        ] {
            git(&sub, &["config", key, value]);
        }
        git(&sub, &["remote", "add", ORIGIN, &shelf]);
        git(
            &sub,
            &["commit", "-q", "--allow-empty", "-m", "feat: a shelf"],
        );
        git(&sub, &["push", "-q", ORIGIN, "HEAD:refs/heads/main"]);
        git(&sub, &["fetch", "-q", ORIGIN]);
        git(
            &sub,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "feat: a second shelf",
            ],
        );
        git(&sub, &["checkout", "-q", "-B", "main"]);
        std::fs::write(
            k.wt.join(".gitmodules"),
            format!("[submodule \"shelf\"]\n\tpath = shelf\n\turl = {shelf}\n"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        git(&k.wt, &["add", ".gitmodules", "shelf"]);
        git(&k.wt, &["commit", "-q", "-m", "feat: add the shelf"]);
        let before = git(&sub, &["ls-remote", ORIGIN]);
        let head = git(&k.wt, &["rev-parse", "HEAD"]);
        // Given an address, git would push the submodule by its own settings.
        git(&sub, &["config", "push.default", "current"]);
        let address = git(&k.wt, &["remote", "get-url", ORIGIN]);
        let pushed = push(&k.wt, &[], until(), &address, (&head, "main"));
        assert!(matches!(pushed, Pushed::Not(_)), "{pushed:?}");
        assert_eq!(git(&sub, &["ls-remote", ORIGIN]), before);
    }

    #[test]
    fn one_file_that_is_no_document_puts_the_whole_batch_through_every_check() {
        let guide = ("guide", "guide.md", "a guide\n");
        let hours = ("hours", "hours.md", "the hours\n");
        // The target fails `check` by itself, and passes `check-docs`.
        let recipes = "check:\n    exit 4\n\ncheck-docs:\n";
        let documents = House::new(&[guide, hours]);
        documents.k.main_moves("justfile", recipes);
        let out = documents.land("exit 6");
        assert!(
            out.iter().all(|o| matches!(o, Outcome::Landed(_))),
            "{out:?}"
        );
        let mixed = House::new(&[guide, ("lamp", "lamp.txt", "a lamp\n")]);
        mixed.k.main_moves("justfile", recipes);
        let before = mixed.k.remote_main();
        let out = mixed.land("exit 6");
        // Neither is blamed for what the target breaks.
        for o in &out {
            assert!(
                matches!(o, Outcome::Refused(w) if w.iter().any(|w| w.contains("does not pass the checks by itself"))),
                "{o:?}"
            );
        }
        assert_eq!(mixed.k.remote_main(), before);
    }

    #[test]
    fn code_left_when_a_branch_goes_is_put_through_every_check() {
        let mut h = House::new(&[]);
        // A lamp fails `check`, a guide `check-docs`.
        h.k.commit(
            "justfile",
            "check:\n    test ! -e lamp.txt\n\ncheck-docs:\n    test ! -e guide.md\n",
            "build: add the checks",
        );
        sh(&h.k.wt, &["push", "-q", "origin", "cook:main"]);
        h.add("lamp", "cook", "lamp.txt", "a lamp\n");
        // It takes the lamp out again: together they change a document only.
        h.add("guide", "lamp", "guide.md", "a guide\n");
        let wt = h.load("guide").worktree.unwrap_or_default();
        sh(&wt, &["rm", "-q", "lamp.txt"]);
        sh(
            &wt,
            &[
                "commit",
                "-q",
                "-m",
                &format!("feat(shop): drop the lamp{WHY}"),
            ],
        );
        record_reviewed(&h.k.home, &id("guide"), "HEAD", Some("main"))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        h.cooks = vec![h.load("lamp"), h.load("guide")];
        let before = h.k.remote_main();
        let out = h.land("exit 6");
        let [Outcome::Broke(lamp), Outcome::Broke(guide)] = out.as_slice() else {
            unreachable!("{out:?}")
        };
        assert!(guide.contains("test ! -e guide.md"), "{guide}");
        assert!(lamp.contains("test ! -e lamp.txt"), "{lamp}");
        assert_eq!(h.k.remote_main(), before);
    }

    #[test]
    fn three_tasks_land_with_one_check_and_one_push() {
        let h = House::new(THREE);
        let count = h.k.home.root().join("count");
        // The remote counts the pushes it takes.
        let pushes = h.k.remote.join("pushes");
        let hook = h.k.remote.join("hooks/post-receive");
        fs::create_dir_all(h.k.remote.join("hooks")).unwrap_or_else(|e| unreachable!("{e}"));
        crate::test_exe::write(
            &hook,
            &format!("#!/bin/sh\necho push >> '{}'\n", pushes.display()),
        );
        sh(&h.k.wt, &["config", "core.hooksPath", "/dev/null"]);
        let out = h.land(&format!("echo run >> '{}'", count.display()));
        let [lamp, rug, sofa] = out.as_slice() else {
            unreachable!("{out:?}")
        };
        assert_eq!(landing(lamp).from, None, "the first lands as it was");
        assert_eq!(landing(lamp).head, h.head("lamp"));
        assert_eq!(landing(rug).from, Some(h.head("rug")));
        assert_eq!(landing(sofa).head, h.k.remote_main());
        assert_eq!(h.files_on_main(), ["lamp.txt", "rug.txt", "sofa.txt"]);
        let lines = |p: &Path| fs::read_to_string(p).unwrap_or_default().lines().count();
        assert_eq!((lines(&count), lines(&pushes)), (1, 1));
        let saved = h.load("rug");
        assert_eq!(saved.extra[LANDED]["head"], landing(rug).head.as_str());
        assert_eq!(saved.extra[LANDED]["from"], h.head("rug").as_str());
        assert!(!saved.extra.contains_key(LANDING));
        // Its report names the old head, and still speaks for the new one.
        let (own, on_main) = (h.head("rug"), &landing(rug).head);
        let from = |reported: &str| super::super::made_from(&saved, &h.k.wt, reported, on_main);
        assert!(from(&own[..10]));
        assert!(!from("abcdef0") && !from(&h.head("lamp")));
    }

    #[test]
    fn a_conflicting_task_is_left_out_and_the_rest_land() {
        let h = House::new(&[
            ("lamp", "corner.txt", "a lamp\n"),
            ("rug", "corner.txt", "a rug\n"),
            ("sofa", "sofa.txt", "a sofa\n"),
        ]);
        let out = h.land("true");
        assert!(
            matches!(&out[1], Outcome::Refused(w) if w[0].contains("after shop-lamp")
                && w[0].contains("conflicts in corner.txt")),
            "{out:?}"
        );
        assert_eq!(h.files_on_main(), ["corner.txt", "sofa.txt"]);
        assert_eq!(landing(&out[2]).head, h.k.remote_main());
        assert!(!h.load("rug").extra.contains_key(LANDED));
    }

    #[test]
    fn the_task_that_breaks_the_checks_goes_back_and_the_rest_land() {
        // The rug breaks them; it also held the sofa's corner, so the sofa
        // joins only once the rug is out.
        let h = House::new(&[
            ("lamp", "lamp.txt", "a lamp\n"),
            ("rug", "corner.txt", "a rug\n"),
            ("sofa", "corner.txt", "a sofa\n"),
            ("vase", "vase.txt", "a vase\n"),
        ]);
        let out = h.land("! grep -q rug corner.txt || { echo RUG-ON-FIRE; exit 1; }");
        assert!(
            matches!(&out[1], Outcome::Broke(w) if w.starts_with("with shop-lamp before it, ")
                && w.ends_with("\nRUG-ON-FIRE")),
            "{out:?}"
        );
        assert!(matches!(&out[2], Outcome::Landed(_)), "{out:?}");
        assert_eq!(h.files_on_main(), ["corner.txt", "lamp.txt", "vase.txt"]);
        assert_eq!(landing(&out[3]).head, h.k.remote_main());
    }

    #[test]
    fn a_target_that_fails_by_itself_blames_no_task() {
        let h = House::new(THREE);
        let before = h.k.remote_main();
        let out = h.land("false");
        assert!(
            out.iter().all(|o| matches!(o, Outcome::Refused(w)
                if w[0].starts_with("origin/main does not pass the checks by itself"))),
            "{out:?}"
        );
        assert_eq!(h.k.remote_main(), before);
    }

    #[test]
    fn a_send_back_leaves_the_others_to_land_and_a_dry_run_lands_none() {
        let h = House::new(THREE);
        let before = h.k.remote_main();
        let pass = |cook: &TaskMeta, _: &PassBrief, _: &Path| {
            Ok(if cook.id == id("lamp") {
                "Verdict: send back\nReasons:\n- split it".to_owned()
            } else {
                "Verdict: pass".to_owned()
            })
        };
        let out = outcomes(h.land_with("true", true, &pass));
        assert!(
            matches!(
                out.as_slice(),
                [Outcome::SentBack(_), Outcome::Ready(_), Outcome::Ready(_)]
            ),
            "{out:?}"
        );
        assert_eq!(h.k.remote_main(), before);
        let out = outcomes(h.land_with("true", false, &pass));
        assert!(matches!(out[0], Outcome::SentBack(_)), "{out:?}");
        assert_eq!(h.files_on_main(), ["rug.txt", "sofa.txt"]);
    }

    #[test]
    fn a_pass_that_cannot_run_stops_its_own_task_only() {
        let h = House::new(THREE);
        let r = h
            .land_with("true", false, &|cook, _, _| {
                if cook.id == id("rug") {
                    bail!("no agent")
                }
                Ok("Verdict: pass".into())
            })
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(r[1].1.as_ref().is_err_and(|e| e.to_string() == "no agent"));
        assert_eq!(h.files_on_main(), ["lamp.txt", "sofa.txt"]);
    }

    #[test]
    fn a_branch_on_origin_goes_first_and_is_never_rewritten() {
        let h = House::new(THREE);
        sh(&h.k.wt, &["push", "-q", "origin", "rug", "sofa"]);
        let (rug, sofa) = (h.head("rug"), h.head("sofa"));
        let out = h.land("true");
        assert_eq!(
            (&landing(&out[1]).head, &landing(&out[1]).from),
            (&rug, &None)
        );
        assert!(landing(&out[0]).from.is_some(), "the lamp moved instead");
        assert!(
            matches!(&out[2], Outcome::Refused(w) if w[0].contains("never rewritten")),
            "{out:?}"
        );
        assert_eq!(h.head("sofa"), sofa);
    }

    #[test]
    fn a_task_on_top_of_another_lands_with_it_unchanged() {
        let mut h = House::new(&[("lamp", "lamp.txt", "a lamp\n")]);
        h.add("shade", "lamp", "shade.txt", "a shade\n");
        let out = h.land("true");
        assert_eq!(landing(&out[1]).from, None);
        assert_eq!((landing(&out[0]).count, landing(&out[1]).count), (1, 1));
        // The other way round, the lamp has nothing left to land.
        let mut h = House::new(&[("lamp", "lamp.txt", "a lamp\n")]);
        h.add("shade", "lamp", "shade.txt", "a shade\n");
        h.cooks.reverse();
        let out = h.land("true");
        assert_eq!(landing(&out[0]).count, 2);
        assert!(
            matches!(&out[1], Outcome::Refused(w) if w[0].contains("nothing left to land")),
            "{out:?}"
        );
    }

    #[test]
    fn a_task_on_top_of_one_with_fixups_lands_after_it() {
        let mut h = House::new(&[("lamp", "lamp.txt", "a lamp\n")]);
        let lamp = h.k.wt.with_file_name("wt-lamp");
        fs::write(lamp.join("lamp.txt"), "a brass lamp\n").unwrap_or_else(|e| unreachable!("{e}"));
        sh(&lamp, &["commit", "-qam", "fixup! feat(shop): add lamp"]);
        record_reviewed(&h.k.home, &id("lamp"), "HEAD", Some("main"))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        h.cooks[0] = h.load("lamp");
        h.add("shade", "lamp", "shade.txt", "a shade\n");
        let out = h.land("true");
        let [lamp, shade] = out.as_slice() else {
            unreachable!("{out:?}")
        };
        assert_eq!((landing(lamp).count, landing(shade).count), (1, 1));
        assert_eq!(landing(lamp).from, Some(h.head("lamp")));
        assert_eq!(landing(shade).from, Some(h.head("shade")));
        assert_eq!(h.files_on_main(), ["lamp.txt", "shade.txt"]);
    }

    #[test]
    fn a_task_on_top_of_one_that_does_not_land_waits_for_it() {
        let stack = || {
            let mut h = House::new(&[
                ("lamp", "lamp.txt", "a lamp\n"),
                ("sofa", "sofa.txt", "a sofa\n"),
            ]);
            h.add("shade", "lamp", "shade.txt", "a shade\n");
            h
        };
        let waits = |o: &Outcome| {
            matches!(o, Outcome::Refused(w)
                if w[0].contains("holds the commits of shop-lamp, which does not land"))
        };
        let sends_back = |name: &'static str| {
            move |cook: &TaskMeta, _: &PassBrief, _: &Path| {
                Ok(if cook.id == id(name) {
                    "Verdict: send back\nReasons:\n- split it".to_owned()
                } else {
                    "Verdict: pass".to_owned()
                })
            }
        };
        // Sent back by the pass, whichever is named first.
        for reversed in [false, true] {
            let mut h = stack();
            if reversed {
                h.cooks.reverse();
            }
            let out = outcomes(h.land_with("true", false, &sends_back("lamp")));
            let shade = if reversed { &out[0] } else { &out[2] };
            assert!(waits(shade), "{out:?}");
            assert_eq!(h.files_on_main(), ["sofa.txt"]);
        }
        // Out for breaking the checks, though the shade mends them.
        let h = stack();
        let out = h.land("test ! -f lamp.txt || test -f shade.txt");
        assert!(
            matches!(&out[2], Outcome::Landed(_)),
            "the end passes: {out:?}"
        );
        let h = stack();
        let out = h.land("test ! -f lamp.txt");
        assert!(matches!(&out[0], Outcome::Broke(_)), "{out:?}");
        assert!(waits(&out[2]), "{out:?}");
        assert_eq!(h.files_on_main(), ["sofa.txt"]);
        // The one below does not wait for the one on top.
        let h = stack();
        let out = outcomes(h.land_with("true", false, &sends_back("shade")));
        assert!(matches!(&out[2], Outcome::SentBack(_)), "{out:?}");
        assert_eq!(h.files_on_main(), ["lamp.txt", "sofa.txt"]);
    }

    #[test]
    fn a_review_that_changes_meanwhile_stops_the_push() {
        let h = House::new(THREE);
        let before = h.k.remote_main();
        let r = h.land_with("true", false, &|cook, _, _| {
            h.k.home.update(&cook.id, |m| {
                m.extra.insert(REVIEWED_HEAD.into(), "0".repeat(40).into())
            })?;
            Ok("Verdict: pass".into())
        });
        assert!(
            r.as_ref()
                .is_err_and(|e| e.to_string().contains("the review of shop-lamp changed")),
            "{r:?}"
        );
        assert_eq!(h.k.remote_main(), before);
    }

    #[test]
    fn a_landing_cut_short_after_its_push_is_recognized() {
        let h = House::new(&THREE[..2]);
        // Pushed and noted, but never recorded: what a kill in between leaves.
        let out = h.land("true");
        let l = landing(&out[1]).clone();
        h.k.home
            .update(&id("rug"), |m| {
                m.extra.remove(LANDED);
                m.extra.insert(LANDING.into(), serde_json::json!(l.clone()));
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let again = House {
            cooks: vec![h.load("rug")],
            k: h.k,
        };
        let main = again.k.remote_main();
        assert_eq!(again.land("false"), [Outcome::Landed(l)]);
        assert_eq!(again.k.remote_main(), main);
        assert_eq!(again.load("rug").extra[LANDED]["head"], main.as_str());

        // One noted but never pushed did not happen: it lands now.
        let h = House::new(&THREE[..1]);
        let noted = Landing {
            head: h.head("lamp"),
            onto: "main".into(),
            count: 1,
            from: None,
        };
        h.k.home
            .update(&id("lamp"), |m| {
                m.extra.insert(LANDING.into(), serde_json::json!(noted))
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let h = House {
            cooks: vec![h.load("lamp")],
            k: h.k,
        };
        assert_eq!(h.land("true"), [Outcome::Landed(noted)]);
        assert_eq!(h.files_on_main(), ["lamp.txt"]);

        // Nor did one whose commit git has dropped since.
        let h = House::new(&THREE[..1]);
        h.k.home
            .update(&id("lamp"), |m| {
                m.extra.insert(
                    LANDING.into(),
                    serde_json::json!({"head": "1".repeat(40), "onto": "main"}),
                )
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let h = House {
            cooks: vec![h.load("lamp")],
            k: h.k,
        };
        assert_eq!(landing(&h.land("true")[0]).head, h.head("lamp"));
    }

    #[test]
    fn a_refused_push_is_not_a_landing() {
        let h = House::new(THREE);
        let hook = h.k.remote.join("hooks/pre-receive");
        fs::create_dir_all(h.k.remote.join("hooks")).unwrap_or_else(|e| unreachable!("{e}"));
        crate::test_exe::write(&hook, "#!/bin/sh\necho NOT-TODAY >&2\nexit 1\n");
        let before = h.k.remote_main();
        let r = h
            .land_with("true", false, &|_, _, _| Ok("Verdict: pass".into()))
            .unwrap_or_else(|e| unreachable!("{e:#}"));
        assert!(
            r.iter().all(|(_, o)| o.as_ref().is_err_and(|e| {
                let e = format!("{e:#}");
                e.contains("nothing was pushed") && e.contains("NOT-TODAY")
            })),
            "{r:?}"
        );
        assert_eq!(h.k.remote_main(), before);
        for name in ["lamp", "rug", "sofa"] {
            let extra = h.load(name).extra;
            assert!(!extra.contains_key(LANDED) && !extra.contains_key(LANDING));
        }
    }

    #[test]
    fn a_batch_is_one_repository_one_target_and_each_task_once() {
        let mut h = House::new(&THREE[..2]);
        let pass: &Pass<'_> = &|_, _, _| unreachable!("nothing is judged");
        let why = |h: &House| {
            h.land_with("true", false, pass)
                .err()
                .map_or_default(|e| e.to_string())
        };
        h.cooks[1].extra.insert("base".into(), "origin/next".into());
        assert!(
            why(&h).contains("name one branch with --onto"),
            "{}",
            why(&h)
        );
        h.cooks[1] = h.cooks[0].clone();
        assert_eq!(why(&h), "shop-lamp is named twice");
        let other = Kit::new();
        h.cooks[1] = other.cook.clone();
        assert!(why(&h).contains("different repositories"), "{}", why(&h));
    }

    #[test]
    fn ready_tasks_are_reviewed_unchanged_and_not_landed() {
        let h = House::new(THREE);
        let named = |r: Result<(Vec<TaskMeta>, Vec<String>)>| {
            let (tasks, left) = r.unwrap_or_else(|e| unreachable!("{e:#}"));
            let ids: Vec<String> = tasks.iter().map(|t| t.id.to_string()).collect();
            (ids, left)
        };
        let find = |onto: &str| named(ready(&h.k.home, &h.k.wt, onto));
        // The kit's own cook is reviewed too.
        let (ids, left) = find("main");
        assert_eq!(ids, ["shop-basket", "shop-lamp", "shop-rug", "shop-sofa"]);
        assert!(left.is_empty(), "{left:?}");
        assert!(find("release").0.is_empty(), "reviewed for main");
        // A commit after the review leaves it out, saying so.
        let wt = h.k.wt.with_file_name("wt-rug");
        fs::write(wt.join("rug.txt"), "a bigger rug\n").unwrap_or_else(|e| unreachable!("{e}"));
        sh(&wt, &["commit", "-qam", "feat(shop): grow the rug"]);
        let (ids, left) = find("main");
        assert_eq!(ids, ["shop-basket", "shop-lamp", "shop-sofa"]);
        assert!(
            matches!(left.as_slice(), [w] if w.starts_with("shop-rug: its branch changed after the review")),
            "{left:?}"
        );
        // So does the same tree under a reworded commit.
        let sofa = h.k.wt.with_file_name("wt-sofa");
        let reviewed = h.head("sofa");
        sh(
            &sofa,
            &["commit", "-q", "--amend", "-m", "feat(shop): add a couch"],
        );
        let (ids, left) = find("main");
        assert_eq!(ids, ["shop-basket", "shop-lamp"]);
        assert_eq!(left.len(), 2, "{left:?}");
        sh(&sofa, &["reset", "-q", "--hard", &reviewed]);
        // Landed ones are not offered again.
        let h = House {
            cooks: vec![h.load("lamp"), h.load("sofa")],
            k: h.k,
        };
        h.land("true");
        let (ids, _) = named(ready(&h.k.home, &h.k.wt, "main"));
        assert_eq!(ids, ["shop-basket"]);
        assert!(ready(&h.k.home, Path::new("/"), "main").is_err());
    }

    /// Runs [`first_broken`] over tasks where `bad` break the checks; what
    /// it found and how many checks it took.
    fn search(len: usize, good: usize, bad: &[usize]) -> (Option<usize>, usize) {
        let mut runs = 0;
        let found = first_broken(len, good, |n| {
            runs += 1;
            if bad.iter().any(|b| *b < n) {
                Err(NotPassed::Failed(format!("fails with {n}")))
            } else {
                Ok(())
            }
        })
        .unwrap_or_else(|e| unreachable!("{e}"));
        (found.map(|(i, _)| i), runs)
    }

    #[test]
    fn halving_finds_the_first_broken_task_in_few_checks() {
        assert_eq!(search(8, 0, &[]), (None, 1), "one check when all is well");
        for bad in 0..8 {
            let (found, runs) = search(8, 0, &[bad]);
            assert_eq!(found, Some(bad));
            assert!(runs <= 4, "{runs} checks for {bad}");
        }
        assert_eq!(search(8, 0, &[6, 2]).0, Some(2), "the first of two");
        assert_eq!(search(1, 0, &[0]), (Some(0), 1));
        assert_eq!(search(5, 5, &[]), (None, 0), "nothing new to check");
        let unknown = first_broken(4, 0, |n| {
            Err(if n == 4 {
                NotPassed::Failed("all".into())
            } else {
                NotPassed::Unknown("out of time".into())
            })
        });
        assert_eq!(unknown, Err("out of time".to_owned()));
    }

    #[test]
    fn work_in_parallel_is_bounded_ordered_and_survives_a_panic() {
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let out = each(9, 3, |i| {
            most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::yield_now();
            now.fetch_sub(1, Ordering::SeqCst);
            i * 10
        });
        assert_eq!(out, (0..9).map(|i| Some(i * 10)).collect::<Vec<_>>());
        assert!(most.into_inner() <= 3);
        let out = each(3, 2, |i| {
            assert!(i != 1, "this one stops");
            i
        });
        assert_eq!(out, [Some(0), None, Some(2)]);
        assert_eq!(each(0, 3, |i| i), [] as [Option<usize>; 0]);
    }
}
