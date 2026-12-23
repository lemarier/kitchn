//! Stacking a cook on an open pull request that changes the same files:
//! whichever of the two merged second would conflict, so the cook builds on
//! the other's branch and its own pull request is opened on top of it.
//!
//! The files a cook touches are compared with the open pull requests':
//! when it starts, from the paths its issue or task names ([`at_start`]),
//! and when it runs `kitchn rebase` before its report, from what it changed
//! ([`before_rebase`]). `kitchn ready` compares once more before it suggests
//! a pull request ([`check`]). The pull requests come from the read every command
//! shares ([`crate::github_status`]).
//!
//! Once the pull request below merges, the cook's own commits go onto what
//! it merged into, without those below them ([`watch`]): `kitchn rebase`
//! moves a branch nobody has, and the sous-chef is told to restack a
//! published one with `gh stack`. kitchn never pushes it: that is a force
//! push, the owner's to allow.
//!
//! Only GitHub: pull requests are stacked there with `gh stack`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use kitchn_core::{ActivityKind, Config, Home, Role, StackInfo, TaskMeta};

use crate::change_head::ChangeState;
use crate::code_host::CodeHost;
use crate::github_status::{self, Freshness, Pull, Status, Tick};
use crate::outbox::{Key, Source};
use crate::repo::{Repo, run};

/// The record's field holding what the cook is stacked on ([`StackInfo`]).
pub const STACK_ON: &str = "stack_on";

/// The record's field set when `--base` named the base: the owner's choice,
/// which no overlap changes.
pub const BASE_GIVEN: &str = "base_given";

/// The record's field naming the commit the branch's own commits start
/// after, from when its base changes until it is rebased there: what is
/// below that commit stays behind.
pub const OWN_FROM: &str = "own_from";

/// The record's field naming the lower branch's commit the cook was last put
/// on: its own commits start after it, whatever that branch becomes.
pub const STACK_TIP: &str = "stack_tip";

/// The most shared files a brief or a line names.
const NAMED_FILES: usize = 5;

/// What `meta`'s cook is stacked on, if anything. An older or damaged field
/// reads as none.
#[must_use]
pub fn of(meta: &TaskMeta) -> Option<StackInfo> {
    serde_json::from_value(meta.extra.get(STACK_ON)?.clone()).ok()
}

/// The commit `meta`'s own commits start after, when its record tells: a
/// move's still to be made, else the lower branch's commit it is on.
#[must_use]
pub fn own_from(meta: &TaskMeta) -> Option<String> {
    meta.extra_str(OWN_FROM)
        .or_else(|| of(meta).and_then(|_| meta.extra_str(STACK_TIP)))
}

/// Records that `m`'s branch is on `tip`, its base's commit: no move is left
/// to make, and a stacked one's own commits start there.
pub fn put_on(m: &mut TaskMeta, tip: &str) {
    m.extra.remove(OWN_FROM);
    if of(m).is_some() {
        m.extra.insert(STACK_TIP.into(), tip.into());
    } else {
        m.extra.remove(STACK_TIP);
    }
}

/// What the board says of `meta`'s stack: what it is on, and a move to
/// another base still to be made.
#[must_use]
pub fn marks(meta: &TaskMeta) -> Vec<String> {
    let mut marks: Vec<String> = of(meta).iter().map(StackInfo::label).collect();
    if meta.extra.contains_key(OWN_FROM)
        && let Some(base) = meta.extra_str("base")
    {
        marks.push(format!("to rebase onto {base}"));
    }
    marks
}

/// The file paths `text` names, as written: words with a dot or a slash in
/// them, without quotes, a `./`, a line number or the sentence's
/// punctuation.
fn paths_in(text: &str) -> BTreeSet<&str> {
    text.split(|c: char| c.is_whitespace() || "`\"'()[]{}<>,;|*".contains(c))
        .filter(|w| !w.contains("://"))
        .map(|w| {
            let w = w.trim_end_matches(['.', ':', '!', '?']);
            let w = w.split_once(':').map_or(w, |(path, _)| path);
            w.strip_prefix("./").unwrap_or(w)
        })
        .filter(|w| w.contains(['.', '/']) && w.chars().any(char::is_alphanumeric))
        .collect()
}

/// The files of `known` that `named` paths mean: the very path, else the one
/// file whose path ends with it. A name several files share means none.
fn resolve(named: &BTreeSet<&str>, known: &BTreeSet<&str>) -> BTreeSet<String> {
    named
        .iter()
        .filter_map(|name| {
            if known.contains(name) {
                return Some((*name).to_owned());
            }
            let mut ends = known.iter().filter(|k| {
                k.strip_suffix(name)
                    .is_some_and(|before| before.ends_with('/'))
            });
            match (ends.next(), ends.next()) {
                (Some(only), None) => Some((*only).to_owned()),
                (Some(_) | None, _) => None,
            }
        })
        .collect()
}

/// Whether `branch` can go into a command line and a tab as it is: git takes
/// names a shell would not.
fn plain_name(branch: &str) -> bool {
    !branch.is_empty()
        && !branch.starts_with('-')
        && branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./+@#".contains(&b))
}

/// The open pull requests a cook can build on: from the repository's own
/// branches, going into `trunk` directly or through another of them. By
/// branch.
struct Open<'a>(BTreeMap<&'a str, &'a Pull>);

impl<'a> Open<'a> {
    fn of(status: &'a Status, trunk: &str) -> Self {
        let all: BTreeMap<&str, &Pull> = status
            .pulls
            .values()
            .flatten()
            .filter(|p| p.change.is_open() && !p.fork && plain_name(&p.branch))
            .map(|p| (p.branch.as_str(), p))
            .collect();
        let every = Self(all);
        let kept = every
            .0
            .iter()
            .filter(|(_, p)| {
                every
                    .down(p)
                    .last()
                    .is_some_and(|lowest| lowest.base == trunk)
            })
            .map(|(b, p)| (*b, *p))
            .collect();
        Self(kept)
    }

    /// `pull`, then what it is stacked on, down to the lowest. A loop ends
    /// where it closes.
    fn down(&self, pull: &'a Pull) -> Vec<&'a Pull> {
        let mut chain = vec![pull];
        let mut at = pull;
        while let Some(below) = self.0.get(at.base.as_str())
            && chain.iter().all(|p| p.branch != below.branch)
        {
            chain.push(below);
            at = below;
        }
        chain
    }

    /// The top of the stack `pull` is in. GitHub's stacks are a line, so
    /// work that needs `pull` goes on top of all of it; where several are on
    /// one, the lowest number is followed.
    fn top(&self, pull: &'a Pull, own: &str) -> &'a Pull {
        let mut seen = BTreeSet::from([pull.branch.as_str()]);
        let mut at = pull;
        while let Some(above) = self
            .0
            .values()
            .filter(|p| p.base == at.branch && p.branch != own)
            .min_by_key(|p| p.change.number)
            && seen.insert(above.branch.as_str())
        {
            at = above;
        }
        at
    }
}

/// What a cook on branch `own` that touches `touched` stacks on: the top of
/// the stack holding the pull request that shares the most files with it
/// (the lowest number when several do). `files` gives a pull request's.
fn overlap<'a>(
    open: &Open<'a>,
    own: &str,
    files: impl Fn(&'a Pull) -> Vec<String>,
    touched: &BTreeSet<String>,
) -> Option<StackInfo> {
    let (pull, shared) = open
        .0
        .values()
        .filter(|p| p.branch != own)
        .map(|p| {
            let mut shared = files(p);
            shared.retain(|f| touched.contains(f));
            (*p, shared)
        })
        .filter(|(_, shared)| !shared.is_empty())
        .max_by_key(|(p, shared)| (shared.len(), std::cmp::Reverse(p.change.number)))?;
    let top = open.top(pull, own);
    Some(StackInfo {
        issue: None,
        pr: Some(top.change.number),
        branch: top.branch.clone(),
        files: shared.into_iter().take(NAMED_FILES).collect(),
    })
}

/// `pull`'s files: the shared read's, or all of them asked for when it has
/// more than one read takes. When that fails, those read are compared, and
/// it is said.
fn files_of(host: &CodeHost, pull: &Pull) -> Vec<String> {
    let (_, _, count) = pull.change.size;
    let whole = u64::try_from(pull.files.len()).is_ok_and(|n| n >= count);
    let CodeHost::GitHub { slug, .. } = host else {
        return pull.files.clone();
    };
    if whole {
        return pull.files.clone();
    }
    let number = pull.change.number;
    let endpoint = format!("repos/{slug}/pulls/{number}/files?per_page=100");
    match host.gh_api(&["--paginate", &endpoint, "--jq", ".[].filename"]) {
        Ok(names) => names.lines().map(str::to_owned).collect(),
        Err(e) => {
            crate::human::warn(&format!(
                "only {} of #{number}'s {count} files are compared: {}",
                pull.files.len(),
                crate::change_work::reason(&format!("{e:#}"))
            ));
            pull.files.clone()
        }
    }
}

/// Every open pull request's files, by branch.
fn files_by_branch<'a>(host: &CodeHost, open: &Open<'a>) -> BTreeMap<&'a str, Vec<String>> {
    open.0
        .iter()
        .map(|(b, p)| (*b, files_of(host, p)))
        .collect()
}

/// `a.rs, b.rs`, for a line.
fn named(files: &[String]) -> String {
    files.join(", ")
}

/// The branch `base` names on origin: `origin/main`'s is `main`.
fn trunk_of(base: &str) -> &str {
    base.strip_prefix("origin/").unwrap_or(base)
}

/// GitHub's answer for a cook about to be based, or why there is none.
fn asked(home: &Home, host: &CodeHost) -> std::result::Result<Status, String> {
    match github_status::read(home, host, Freshness::Asked, None) {
        Ok(r) => match (r.status, r.trouble) {
            (Some(s), None) => Ok(s),
            (_, Some(why)) => Err(why),
            (None, None) => Err("GitHub gave no answer".into()),
        },
        Err(e) => Err(format!("{e:#}")),
    }
}

/// What a new cook starts from, given the `base` it would have: an open pull
/// request's branch when `text`, its issue or task, names a file that one
/// changes, else `base`. What cannot be compared is said, and `base` kept:
/// an overlap missed here is found again before the cook reports.
///
/// # Errors
/// When git cannot list the files of `base`.
pub fn at_start(
    home: &Home,
    repo: &Repo,
    text: &str,
    base: String,
) -> Result<(String, Option<StackInfo>)> {
    match &repo.host {
        CodeHost::GitHub { .. } => {}
        CodeHost::GitLab { .. } => {
            crate::human::warn(&unsupported("GitLab", &base));
            return Ok((base, None));
        }
        CodeHost::Azure(_) => {
            crate::human::warn(&unsupported("Azure DevOps", &base));
            return Ok((base, None));
        }
        CodeHost::Local { .. } => return Ok((base, None)),
    }
    let paths = paths_in(text);
    if paths.is_empty() {
        return Ok((base, None));
    }
    let status = match asked(home, &repo.host) {
        Ok(status) => status,
        Err(why) => {
            crate::human::warn(&format!(
                "the open pull requests' files are not compared, so this cook starts from {base}: {why}"
            ));
            return Ok((base, None));
        }
    };
    let open = Open::of(&status, trunk_of(&base));
    let files = files_by_branch(&repo.host, &open);
    let tracked = repo
        .git(&["ls-tree", "-r", "-z", "--name-only", &base])
        .with_context(|| format!("listing the files of {base}"))?;
    let known: BTreeSet<&str> = tracked
        .split('\0')
        .filter(|f| !f.is_empty())
        .chain(files.values().flatten().map(String::as_str))
        .collect();
    let touched = resolve(&paths, &known);
    let of = |p: &Pull| files.get(p.branch.as_str()).cloned().unwrap_or_default();
    let Some(stack) = overlap(&open, "", of, &touched) else {
        return Ok((base, None));
    };
    let below = format!("origin/{}", stack.branch);
    if !repo.git_ok(&[
        "rev-parse",
        "--verify",
        "-q",
        &format!("refs/remotes/{below}"),
    ]) {
        crate::human::warn(&format!(
            "{below} is not fetched here, so this cook starts from {base}, not {} (both change {})",
            stack.label(),
            named(&stack.files)
        ));
        return Ok((base, None));
    }
    Ok((below, Some(stack)))
}

/// The line for a host kitchn stacks nothing on.
fn unsupported(host: &str, base: &str) -> String {
    format!(
        "stacking on an open change request is not supported on {host}: this cook starts from {base}"
    )
}

/// The files the commits of `HEAD` after `from` change, both names of one
/// renamed.
fn touched_since(wt: &Path, from: &str) -> Result<BTreeSet<String>> {
    let range = format!("{from}..HEAD");
    let out = run(
        "git",
        &["diff", "--name-only", "--no-renames", "-z", &range],
        Some(wt),
    )?;
    Ok(out
        .split('\0')
        .filter(|f| !f.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Fetches origin's `branch` into `wt`'s repository.
fn fetch(wt: &Path, branch: &str) -> Result<()> {
    run(
        "git",
        &["fetch", "--quiet", "--no-tags", "origin", branch],
        Some(wt),
    )
    .with_context(|| format!("fetching origin/{branch}"))?;
    Ok(())
}

/// Where `HEAD` and `other` part.
fn fork(wt: &Path, other: &str) -> Result<String> {
    Ok(run("git", &["merge-base", other, "HEAD"], Some(wt))?
        .trim()
        .to_owned())
}

/// Where a cook's branch goes next.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Move {
    /// The base it is rebased onto.
    base: String,
    /// What it is stacked on there, if anything.
    stack: Option<StackInfo>,
    /// The commit its own commits start after.
    from: String,
}

/// Records `to` on `was`'s record, unless its base, stack or pull request
/// changed since `was` was read; whether it did.
fn record(home: &Home, was: &TaskMeta, to: &Move) -> Result<bool> {
    let stack = to.stack.as_ref().map(serde_json::to_value).transpose()?;
    let (_, moved) = home.update(&was.id, |m| {
        let same = m.extra.get("base") == was.extra.get("base")
            && m.extra.get(STACK_ON) == was.extra.get(STACK_ON)
            && m.pr == was.pr;
        if same {
            m.extra.insert("base".into(), to.base.clone().into());
            m.extra.insert(OWN_FROM.into(), to.from.clone().into());
            match stack {
                Some(s) => m.extra.insert(STACK_ON.into(), s),
                None => m.extra.remove(STACK_ON),
            };
        }
        same
    })?;
    Ok(moved)
}

/// An open pull request that changes files a cook also changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlap {
    /// Its number.
    pub number: u64,
    /// Those files, the first few.
    pub files: Vec<String>,
}

impl fmt::Display for Overlap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{} also changes {}", self.number, named(&self.files))
    }
}

/// What a cook that touched `touched` on branch `own`, stacked on `on`, goes
/// on next, if its branch is `movable` and that is another; and the open
/// pull requests it overlaps that it is neither under nor on top of then.
fn compare<'a>(
    open: &Open<'a>,
    own: &str,
    on: Option<&StackInfo>,
    files: impl Fn(&'a Pull) -> Vec<String>,
    touched: &BTreeSet<String>,
    movable: bool,
) -> (Option<StackInfo>, Vec<Overlap>) {
    let below = |branch: &str| open.0.get(branch).copied();
    let next = match on {
        _ if !movable => None,
        None => overlap(open, own, &files, touched),
        Some(on) => below(&on.branch)
            .map(|p| open.top(p, own))
            .filter(|top| top.branch != on.branch)
            .map(|top| StackInfo {
                pr: Some(top.change.number),
                branch: top.branch.clone(),
                ..on.clone()
            }),
    };
    let line: BTreeSet<&str> = next
        .as_ref()
        .or(on)
        .and_then(|s| below(&s.branch))
        .map(|p| open.down(p).iter().map(|p| p.branch.as_str()).collect())
        .unwrap_or_default();
    let others = open
        .0
        .values()
        .filter(|p| !line.contains(p.branch.as_str()))
        // Its own pull request, and those on top of it.
        .filter(|p| open.down(p).iter().all(|b| b.branch != own))
        .filter_map(|p| {
            let mut files = files(p);
            files.retain(|f| touched.contains(f));
            files.truncate(NAMED_FILES);
            (!files.is_empty()).then_some(Overlap {
                number: p.change.number,
                files,
            })
        })
        .collect();
    (next, others)
}

/// A cook whose changed files are compared with the open pull requests'.
struct Compared<'a> {
    wt: &'a Path,
    own: &'a str,
    base: String,
    /// Whether its branch may go elsewhere: nobody has it.
    movable: bool,
}

/// `meta` as [`Compared`]; `None` for one that is not: on another host, on
/// the base its owner gave, or on another branch than `default` without
/// being stacked.
fn compared<'a>(meta: &'a TaskMeta, default: &str) -> Option<Compared<'a>> {
    let (wt, own) = (meta.worktree.as_deref()?, meta.branch.as_deref()?);
    let base = meta.extra_str("base")?;
    let elsewhere = of(meta).is_none() && base != default;
    if !github_status::on_github(&meta.repo) || meta.extra.contains_key(BASE_GIVEN) || elsewhere {
        return None;
    }
    Some(Compared {
        wt,
        own,
        base,
        movable: meta.pr.is_none() && !crate::rebase::published(wt, own),
    })
}

impl Compared<'_> {
    /// The commit its own commits start after.
    fn start(&self, meta: &TaskMeta) -> Result<String> {
        let from = own_from(meta);
        match crate::rebase::starts_after(self.wt, "HEAD", &self.base, from.as_deref()) {
            Some(from) => Ok(from.to_owned()),
            None => fork(self.wt, &self.base),
        }
    }

    /// [`compare`] of what it changed, all of it read from git, with every
    /// pull request of `open`.
    fn look(
        &self,
        host: &CodeHost,
        open: &Open<'_>,
        meta: &TaskMeta,
    ) -> Result<(Option<StackInfo>, Vec<Overlap>)> {
        let touched = touched_since(self.wt, &self.start(meta)?)?;
        let files = files_by_branch(host, open);
        let of_pull = |p: &Pull| files.get(p.branch.as_str()).cloned().unwrap_or_default();
        let on = of(meta);
        Ok(compare(
            open,
            self.own,
            on.as_ref(),
            of_pull,
            &touched,
            self.movable,
        ))
    }
}

/// Before `kitchn rebase` puts `meta`'s branch on its base: compares what it
/// changed with every open pull request, stacked or not, and moves its base
/// to the one that changes the same files (or to the top of the stack it is
/// on already, when that grew). Only a branch nobody has moves: a published
/// one is not rewritten. An overlap its base does not cover is said, and its
/// sous-chef told once. `default` is the repository's default base.
///
/// # Errors
/// When git or the record cannot be read or written.
pub fn before_rebase(home: &Home, meta: &TaskMeta, default: &str) -> Result<()> {
    let Some(cook) = compared(meta, default) else {
        return Ok(());
    };
    let host = crate::ci::host_for(home, meta);
    let status = match asked(home, &host) {
        Ok(status) => status,
        Err(why) => {
            crate::human::warn(&format!(
                "the open pull requests' files are not compared with yours: {why}"
            ));
            return Ok(());
        }
    };
    let said = |line: &str| {
        crate::human::warn(line);
        crate::activity::note(home, meta, ActivityKind::Event, line);
    };
    if cook.movable
        && let Some(on) = of(meta)
        && let Some((n, to)) = after_merge(&status, cook.wt, meta, &on)?
        && record(home, meta, &to)?
    {
        // Nobody has the branch: it moves here, with nobody to tell. Then
        // it is compared as any other.
        said(&format!("#{n} merged: your branch goes onto {}", to.base));
        return before_rebase(home, &home.load(&meta.id)?, default);
    }
    let open = Open::of(&status, trunk_of(default));
    let (next, others) = cook.look(&host, &open, meta)?;
    if let Some(stack) = next {
        // The branch may be newer than this checkout's last fetch.
        fetch(cook.wt, &stack.branch)?;
        let line = if stack.files.is_empty() {
            format!("{} now", stack.label())
        } else {
            format!("{} now: both change {}", stack.label(), named(&stack.files))
        };
        let to = Move {
            // A move not made yet keeps where its own commits start.
            from: cook.start(meta)?,
            base: format!("origin/{}", stack.branch),
            stack: Some(stack),
        };
        if record(home, meta, &to)? {
            said(&line);
        }
    }
    for other in &others {
        said(&format!(
            "{other}, and your branch is not on it: ask the sous-chef which goes first"
        ));
        let key = Key::once(&format!("overlap\0{}\0{}", meta.id, other.number))?;
        let text = format!(
            "kitchn: {other}, as {} does, which is not stacked on it: whichever merges second will conflict. Decide which goes first, or ask the owner with kitchn ask.",
            meta.id
        );
        if let Err(e) = crate::ready::tell(home, meta, &key, Source::Run, &text) {
            crate::human::warn(&format!("the sous-chef is not told: {e:#}"));
        }
    }
    Ok(())
}

/// What comparing a finished cook's files with the open pull requests' says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    /// Nothing against its pull request.
    Clear,
    /// It has to be rebased first, for this reason.
    Rebase(String),
    /// It overlaps these, which it is not stacked on.
    Beside(Vec<Overlap>),
    /// They could not be compared, for this reason.
    Unread(String),
}

/// Compares the finished cook `meta` with the open pull requests as
/// [`before_rebase`] does, changing nothing: a cook that skipped its rebase,
/// or that another pull request overlapped since, is not sent on.
#[must_use]
pub fn check(home: &Home, host: &CodeHost, meta: &TaskMeta) -> Checked {
    let look = || -> Result<Checked> {
        let default = Repo::default_base_of(&meta.root);
        let Some(cook) = compared(meta, &default) else {
            return Ok(Checked::Clear);
        };
        let status = match asked(home, host) {
            Ok(status) => status,
            Err(why) => return Ok(Checked::Unread(why)),
        };
        let on = of(meta);
        if cook.movable
            && let Some(on) = &on
            && let Some((n, _)) = after_merge(&status, cook.wt, meta, on)?
        {
            return Ok(Checked::Rebase(format!(
                "#{n}, which it is stacked on, merged"
            )));
        }
        let open = Open::of(&status, trunk_of(&default));
        Ok(match cook.look(host, &open, meta)? {
            (Some(next), _) if on.is_some() => {
                Checked::Rebase(format!("its stack grew: it goes on top, {}", next.label()))
            }
            (Some(next), _) => Checked::Rebase(format!(
                "it changes {}, as an open pull request does, and goes on top, {}",
                named(&next.files),
                next.label()
            )),
            (None, others) if others.is_empty() => Checked::Clear,
            (None, others) => Checked::Beside(others),
        })
    };
    look().unwrap_or_else(|e| Checked::Unread(crate::change_work::reason(&format!("{e:#}"))))
}

/// The pull request `stack` is on: by its number, else the latest from its
/// branch, merged and closed ones too.
fn lower<'a>(status: &'a Status, stack: &StackInfo) -> Option<&'a Pull> {
    match stack.pr {
        Some(n) => status.pull(n),
        None => status
            .by_branch
            .get(&stack.branch)
            .copied()
            .flatten()
            .and_then(|n| status.pull(n))
            .filter(|p| !p.fork)
            .or_else(|| open_from(status, &stack.branch)),
    }
}

/// The open pull request from the repository's own `branch`.
fn open_from<'a>(status: &'a Status, branch: &str) -> Option<&'a Pull> {
    status
        .pulls
        .values()
        .flatten()
        .find(|p| p.branch == branch && !p.fork && p.change.is_open())
}

/// The commit `branch`'s own commits start after, `pull` being what they
/// were stacked on: the last commit it shares with that pull request's
/// head, with its base as recorded, or where its record says they start (the
/// pull request may have been rewritten since).
fn own_start(wt: &Path, meta: &TaskMeta, branch: &str, pull: &Pull) -> Result<String> {
    let git = |args: &[&str]| run("git", args, Some(wt)).map(|s| s.trim().to_owned());
    let head = &pull.change.head;
    if git(&["cat-file", "-e", &format!("{head}^{{commit}}")]).is_err() {
        let from = format!("refs/pull/{}/head", pull.change.number);
        git(&["fetch", "-q", "--no-tags", "--refmap=", "origin", &from])
            .with_context(|| format!("fetching the head of #{}", pull.change.number))?;
    }
    let branch = format!("refs/heads/{branch}");
    let mut nearest: Option<(u64, String)> = None;
    let recorded = [meta.extra_str("base"), own_from(meta)];
    for other in std::iter::once(head.clone()).chain(recorded.into_iter().flatten()) {
        // The base is often deleted with its merge.
        let Ok(shared) = git(&["merge-base", &other, &branch]) else {
            continue;
        };
        let own = git(&["rev-list", "--count", &format!("{shared}..{branch}")])?
            .parse()
            .context("counting the branch's own commits")?;
        if nearest.as_ref().is_none_or(|(n, _)| own < *n) {
            nearest = Some((own, shared));
        }
    }
    nearest
        .map(|(_, sha)| sha)
        .with_context(|| format!("it shares no commit with #{}", pull.change.number))
}

/// Where `meta`'s branch goes once what it is stacked on (`stack`) merged,
/// and that pull request's number: onto the branch it merged into, stacked
/// still when that one has an open pull request. `None` while it has not
/// merged.
fn after_merge(
    status: &Status,
    wt: &Path,
    meta: &TaskMeta,
    stack: &StackInfo,
) -> Result<Option<(u64, Move)>> {
    let Some(pull) = lower(status, stack) else {
        return Ok(None);
    };
    if ChangeState::of_github(&pull.change.state)? != ChangeState::Merged {
        return Ok(None);
    }
    let branch = meta.branch.as_deref().context("it has no branch")?;
    if !plain_name(&pull.base) {
        bail!(
            "#{} went into a branch with an odd name",
            pull.change.number
        );
    }
    // As last fetched, the branch would still seem to be on it.
    fetch(wt, &pull.base)?;
    let to = Move {
        base: format!("origin/{}", pull.base),
        stack: open_from(status, &pull.base).map(|p| StackInfo {
            pr: Some(p.change.number),
            branch: p.branch.clone(),
            ..StackInfo::default()
        }),
        from: own_start(wt, meta, branch, pull)?,
    };
    Ok(Some((pull.change.number, to)))
}

/// What the sous-chef is told once `below`, which `meta` was stacked on,
/// merged. `reviewers` reviewed its own pull request.
fn restack_line(
    meta: &TaskMeta,
    below: u64,
    to: &Move,
    published: bool,
    owner: &str,
    reviewers: &[String],
) -> String {
    let id = &meta.id;
    let base = &to.base;
    let wt = meta
        .worktree
        .as_deref()
        .map_or_else(String::new, |w| w.display().to_string());
    let merged = format!("kitchn: #{below}, which {id} is stacked on, merged.");
    if !published {
        return format!(
            "{merged} Its branch is not pushed: have it run kitchn rebase {id} (kitchn tell), or run that yourself once it has finished; it goes onto {base}."
        );
    }
    let restack = match meta.pr {
        Some(n) => format!(
            "Restack its #{n} onto {base}: in {wt}, gh stack checkout {n}, then gh stack rebase. gh stack push then force-pushes it"
        ),
        None => format!(
            "Restack it onto {base}: in {wt}, git rebase --onto {base} {}. Its branch is pushed, so that needs a force push (--force-with-lease)",
            to.from
        ),
    };
    let reviewed = if reviewers.is_empty() {
        String::new()
    } else {
        format!(" ({} reviewed it)", reviewers.join(", "))
    };
    format!(
        "{merged} {restack}{reviewed}: ask {owner} with kitchn ask first, and push only on a yes."
    )
}

/// The heartbeat's look at each stacked cook: once what it is on merged, its
/// base is moved and its sous-chef told, once, to restack it; closed without
/// merging, its sous-chef is told that instead.
pub fn watch(home: &Home, open: &[TaskMeta], confirm: bool, tick: &Tick) {
    for meta in open.iter().filter(|m| m.role == Role::Cook) {
        let Some(status) = tick.status(&meta.repo) else {
            continue;
        };
        if let Err(e) = follow(home, meta, status, confirm) {
            eprintln!("kitchn heartbeat: {}: its stack: {e:#}", meta.id);
        }
    }
}

/// [`watch`] for one cook.
fn follow(home: &Home, meta: &TaskMeta, status: &Status, confirm: bool) -> Result<()> {
    let (Some(wt), Some(branch)) = (
        meta.worktree.as_deref().filter(|w| w.is_dir()),
        meta.branch.as_deref(),
    ) else {
        return Ok(());
    };
    if confirm {
        note_made_move(home, meta, wt, branch)?;
    }
    let own_ended = meta.extra_str("ci_state").as_deref() == Some("closed");
    let Some(stack) = of(meta).filter(|_| !own_ended) else {
        return Ok(());
    };
    let Some(pull) = lower(status, &stack) else {
        return Ok(());
    };
    let n = pull.change.number;
    let tell = |what: &str, text: &str| -> Result<()> {
        let key = Key::once(&format!("{what}\0{}\0{n}", meta.id))?;
        crate::ready::tell(home, meta, &key, Source::Heartbeat, text)?;
        Ok(())
    };
    match ChangeState::of_github(&pull.change.state)? {
        ChangeState::Open => {
            if stack.pr.is_none() && confirm {
                let known = serde_json::to_value(StackInfo {
                    pr: Some(n),
                    ..stack
                })?;
                home.update(&meta.id, |m| {
                    if m.extra.get(STACK_ON) == meta.extra.get(STACK_ON) {
                        m.extra.insert(STACK_ON.into(), known);
                    }
                })?;
            }
            Ok(())
        }
        ChangeState::Closed => {
            let text = format!(
                "kitchn: #{n}, which {} is stacked on, was closed without merging, and its commits are still under the cook's. Ask the owner with kitchn ask whether that work is dropped or goes on.",
                meta.id
            );
            if !confirm {
                println!("would tell the sous-chef: {text}");
                return Ok(());
            }
            tell("stack-closed", &text)
        }
        ChangeState::Merged => {
            let Some((_, to)) = after_merge(status, wt, meta, &stack)? else {
                return Ok(());
            };
            let published = meta.pr.is_some() || crate::rebase::published(wt, branch);
            let reviewers: Vec<String> = meta
                .pr
                .and_then(|own| status.pull(own))
                .map(|p| {
                    p.change
                        .reviews
                        .iter()
                        .map(|(who, _)| who.clone())
                        .collect()
                })
                .unwrap_or_default();
            let owner = Config::load(home)?.owner;
            let text = restack_line(meta, n, &to, published, &owner, &reviewers);
            if !confirm {
                println!("would tell the sous-chef: {text}");
                return Ok(());
            }
            // Told first: a stop in between tells nobody twice (the key),
            // while a move recorded first would never be told.
            tell("restack", &text)?;
            if record(home, meta, &to)? {
                let line = format!("#{n} merged: to restack onto {}", to.base);
                crate::activity::note(home, meta, ActivityKind::Event, &line);
            }
            Ok(())
        }
    }
}

/// Takes note of a move made without `kitchn rebase` (by `gh stack`): the
/// branch is on its base, or no longer holds the commit its own started
/// after.
fn note_made_move(home: &Home, meta: &TaskMeta, wt: &Path, branch: &str) -> Result<()> {
    let Some(base) = meta.extra_str("base") else {
        return Ok(());
    };
    let (pending, stacked) = (meta.extra_str(OWN_FROM), of(meta).is_some());
    if pending.is_none() && !stacked {
        return Ok(());
    }
    let head = format!("refs/heads/{branch}");
    let same = |m: &TaskMeta| {
        [OWN_FROM, STACK_ON, "base"]
            .iter()
            .all(|f| m.extra.get(*f) == meta.extra.get(*f))
    };
    if crate::rebase::holds(wt, &head, &base) {
        let tip = run("git", &["rev-parse", &base], Some(wt))?;
        let tip = tip.trim();
        if pending.is_some() || meta.extra_str(STACK_TIP).as_deref() != Some(tip) {
            home.update(&meta.id, |m| {
                if same(m) {
                    put_on(m, tip);
                }
            })?;
        }
    } else if pending.is_some_and(|from| !crate::rebase::holds(wt, &head, &from)) {
        home.update(&meta.id, |m| {
            if same(m) {
                m.extra.remove(OWN_FROM);
            }
        })?;
    }
    Ok(())
}

/// The pull requests under `meta`'s cook, lowest first, and the branch its
/// own goes into; no numbers when `status` has none for that branch.
#[must_use]
pub fn below(status: Option<&Status>, stack: &StackInfo) -> Vec<u64> {
    let Some(status) = status else {
        return stack.pr.into_iter().collect();
    };
    let open: BTreeMap<&str, &Pull> = status
        .pulls
        .values()
        .flatten()
        .filter(|p| p.change.is_open() && !p.fork)
        .map(|p| (p.branch.as_str(), p))
        .collect();
    let open = Open(open);
    match open.0.get(stack.branch.as_str()) {
        Some(pull) => {
            let mut numbers: Vec<u64> = open.down(pull).iter().map(|p| p.change.number).collect();
            numbers.reverse();
            numbers
        }
        None => stack.pr.into_iter().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// Pull request `number` from `branch` into `base`, changing `files`.
    fn pull(number: u64, branch: &str, base: &str, files: &[&str]) -> (u64, Option<Pull>) {
        let pull = serde_json::from_value(serde_json::json!({
            "change": {"number": number, "title": "t", "url": "", "state": "OPEN", "review": "",
                "mergeable": "UNKNOWN", "size": [1, 1, files.len()], "passed": 0, "running": 0,
                "failed": [], "reviews": [], "head": "a"},
            "branch": branch, "fork": false, "base": base, "files": files
        }));
        (number, Some(ok(pull)))
    }

    fn status<const N: usize>(pulls: [(u64, Option<Pull>); N]) -> Status {
        Status {
            pulls: pulls.into(),
            ..Status::default()
        }
    }

    /// What a cook touching `touched` stacks on: number, branch, files.
    fn chosen(status: &Status, touched: &[&str]) -> Option<(u64, String, Vec<String>)> {
        let touched = touched.iter().map(|f| (*f).to_owned()).collect();
        let open = Open::of(status, "main");
        let s = overlap(&open, "me", |p| p.files.clone(), &touched)?;
        Some((s.pr?, s.branch, s.files))
    }

    #[test]
    fn paths_are_read_out_of_prose() {
        let text = "Fix `src/a.rs:12` (see ./docs/b.md), then c.toml. Not #12, e.g. \
                    https://example.com/x.rs or and/or \"it\"...";
        assert_eq!(
            paths_in(text).into_iter().collect::<Vec<_>>(),
            ["and/or", "c.toml", "docs/b.md", "e.g", "src/a.rs"]
        );
        assert!(paths_in("Rename the page").is_empty());
        assert!(paths_in("").is_empty());
    }

    #[test]
    fn a_name_means_one_known_file_or_none() {
        let known = BTreeSet::from([
            "README.md",
            "docs/README.md",
            "src/a.rs",
            "x/mod.rs",
            "y/mod.rs",
        ]);
        let of = |names: &[&str]| resolve(&names.iter().copied().collect(), &known);
        assert_eq!(of(&["a.rs"]), BTreeSet::from(["src/a.rs".to_owned()]));
        assert_eq!(of(&["README.md"]), BTreeSet::from(["README.md".to_owned()]));
        assert!(of(&["mod.rs"]).is_empty(), "two files have that name");
        assert!(of(&[".rs", "rc/a.rs", "gone.rs"]).is_empty());
    }

    #[test]
    fn the_pull_request_sharing_most_files_is_chosen_then_the_lowest() {
        let s = status([
            pull(5, "five", "main", &["a", "b"]),
            pull(6, "six", "main", &["b", "c", "d"]),
            pull(7, "seven", "main", &["a", "z"]),
        ]);
        let on = |n: u64, b: &str, files: &[&str]| {
            Some((
                n,
                b.to_owned(),
                files.iter().map(|f| (*f).to_owned()).collect(),
            ))
        };
        assert_eq!(chosen(&s, &["b", "c"]), on(6, "six", &["b", "c"]));
        assert_eq!(chosen(&s, &["a"]), on(5, "five", &["a"]));
        assert_eq!(chosen(&s, &["elsewhere"]), None);
        assert_eq!(chosen(&s, &[]), None);
    }

    #[test]
    fn a_stack_is_built_on_at_its_top() {
        let s = status([
            pull(5, "five", "main", &["a"]),
            pull(6, "six", "five", &["b"]),
            pull(7, "seven", "six", &["c"]),
        ]);
        assert_eq!(
            chosen(&s, &["a"]).map(|c| (c.0, c.2)),
            Some((7, vec!["a".to_owned()]))
        );
        let stack = |pr, branch: &str| StackInfo {
            pr,
            branch: branch.into(),
            ..StackInfo::default()
        };
        assert_eq!(below(Some(&s), &stack(None, "six")), [5, 6]);
        assert_eq!(below(Some(&s), &stack(None, "no-pr")), Vec::<u64>::new());
        assert_eq!(below(None, &stack(Some(9), "six")), [9]);
    }

    #[test]
    fn an_overlap_beside_the_stack_is_told_not_dropped() {
        let s = status([
            pull(5, "five", "main", &["a"]),
            pull(6, "six", "five", &["b"]),
            pull(8, "eight", "main", &["b", "c"]),
            pull(9, "me", "six", &["a", "c"]),
            pull(10, "ten", "me", &["a"]),
        ]);
        let open = Open::of(&s, "main");
        let seen = |on: Option<&str>, touched: &[&str], movable: bool| {
            let on = on.map(|b| StackInfo {
                branch: b.into(),
                ..StackInfo::default()
            });
            let touched = touched.iter().map(|f| (*f).to_owned()).collect();
            let files = |p: &Pull| p.files.clone();
            let (next, others) = compare(&open, "me", on.as_ref(), files, &touched, movable);
            (
                next.and_then(|n| n.pr),
                others.iter().map(ToString::to_string).collect::<Vec<_>>(),
            )
        };
        let c = || vec!["#8 also changes c".to_owned()];
        // Those under it, its own and the one on it are its stack.
        assert_eq!(seen(Some("six"), &["a", "c"], true), (None, c()));
        assert_eq!(seen(Some("six"), &["a"], true), (None, vec![]));
        assert_eq!(seen(Some("five"), &["a", "c"], true), (Some(6), c()));
        // Two at once: on the one, and the other told.
        assert_eq!(seen(None, &["a", "c"], true), (Some(6), c()));
        // It cannot move: all are told.
        let all = vec!["#5 also changes a".to_owned(), "#8 also changes c".into()];
        let mut told = seen(None, &["a", "c"], false).1;
        told.sort();
        assert_eq!(told, all);
    }

    #[test]
    fn a_lower_pull_request_is_found_by_its_branch_once_merged() {
        let (n, mut merged) = pull(5, "five", "main", &["a"]);
        if let Some(p) = merged.as_mut() {
            p.change.state = "MERGED".into();
        }
        let mut s = status([(n, merged)]);
        let on = StackInfo {
            issue: Some(3),
            branch: "five".into(),
            ..StackInfo::default()
        };
        assert!(lower(&s, &on).is_none());
        s.by_branch.insert("five".into(), Some(5));
        assert_eq!(lower(&s, &on).map(|p| p.change.number), Some(5));
        s.by_branch.insert("five".into(), None);
        assert!(lower(&s, &on).is_none());
    }

    #[test]
    fn a_restack_is_never_pushed_without_the_owners_yes() {
        let mut meta: TaskMeta = ok(serde_json::from_value(serde_json::json!({
            "id": "acme-1", "role": "cook", "repo": "acme/app", "root": "/r",
            "agent": "claude", "worktree": "/w", "branch": "dana/upper"
        })));
        let to = Move {
            base: "origin/main".into(),
            stack: None,
            from: "abc".into(),
        };
        assert_eq!(
            restack_line(&meta, 7, &to, false, "Dana", &[]),
            "kitchn: #7, which acme-1 is stacked on, merged. Its branch is not pushed: have it run kitchn rebase acme-1 (kitchn tell), or run that yourself once it has finished; it goes onto origin/main."
        );
        assert_eq!(
            restack_line(&meta, 7, &to, true, "Dana", &[]),
            "kitchn: #7, which acme-1 is stacked on, merged. Restack it onto origin/main: in /w, git rebase --onto origin/main abc. Its branch is pushed, so that needs a force push (--force-with-lease): ask Dana with kitchn ask first, and push only on a yes."
        );
        meta.pr = Some(9);
        assert_eq!(
            restack_line(&meta, 7, &to, true, "Dana", &["dana".into()]),
            "kitchn: #7, which acme-1 is stacked on, merged. Restack its #9 onto origin/main: in /w, gh stack checkout 9, then gh stack rebase. gh stack push then force-pushes it (dana reviewed it): ask Dana with kitchn ask first, and push only on a yes."
        );
    }

    #[test]
    fn what_a_cook_cannot_build_on_is_left_out() {
        let fork = |(n, p): (u64, Option<Pull>)| (n, p.map(|p| Pull { fork: true, ..p }));
        let merged = |(n, p): (u64, Option<Pull>)| {
            let p = p.map(|mut p| {
                p.change.state = "MERGED".into();
                p
            });
            (n, p)
        };
        for (why, s) in [
            ("a fork", status([fork(pull(5, "five", "main", &["a"]))])),
            ("merged", status([merged(pull(5, "five", "main", &["a"]))])),
            (
                "another trunk",
                status([pull(5, "five", "release", &["a"])]),
            ),
            ("its own", status([pull(5, "me", "main", &["a"])])),
            (
                "a shell would run it",
                status([pull(5, "x;$(id)", "main", &["a"])]),
            ),
            ("an option", status([pull(5, "--force", "main", &["a"])])),
            (
                "a loop",
                status([
                    pull(5, "five", "six", &["a"]),
                    pull(6, "six", "five", &["a"]),
                ]),
            ),
        ] {
            assert_eq!(chosen(&s, &["a"]), None, "{why}");
        }
    }

    #[test]
    fn other_hosts_start_from_the_base_as_before() {
        let tmp = ok(tempfile::tempdir());
        let home = Home::new(tmp.path().join("home"));
        for slug in ["gitlab.com/acme/app", "local/app"] {
            let repo = Repo {
                root: tmp.path().into(),
                name: "app".into(),
                project: "app".into(),
                slug: slug.into(),
                host: CodeHost::from_repo(slug, "no-such-gh".into()),
            };
            let got = ok(at_start(&home, &repo, "Fix src/a.rs", "origin/main".into()));
            assert_eq!(got, ("origin/main".to_owned(), None), "{slug}");
        }
        assert_eq!(
            unsupported("GitLab", "origin/main"),
            "stacking on an open change request is not supported on GitLab: this cook starts from origin/main"
        );
    }

    #[test]
    fn the_board_says_what_it_is_on_and_a_move_to_make() {
        let meta = |extra: serde_json::Value| -> TaskMeta {
            let mut m = serde_json::json!({"id": "acme-1", "role": "cook", "repo": "acme/app",
                "root": "/r", "agent": "claude", "base": "origin/main"});
            if let (Some(m), Some(e)) = (m.as_object_mut(), extra.as_object()) {
                m.extend(e.clone());
            }
            ok(serde_json::from_value(m))
        };
        assert!(marks(&meta(serde_json::json!({}))).is_empty());
        let on = serde_json::json!({"stack_on": {"pr": 7, "issue": 3, "branch": "b"}});
        assert_eq!(marks(&meta(on)), ["stacked on #7"]);
        assert_eq!(
            marks(&meta(serde_json::json!({"own_from": "abc"}))),
            ["to rebase onto origin/main"]
        );
        assert!(marks(&meta(serde_json::json!({"stack_on": "odd"}))).is_empty());
    }
}
