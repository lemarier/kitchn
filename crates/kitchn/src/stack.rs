//! Stacking a cook on an open pull request that changes the same files:
//! whichever of the two merged second may conflict, so the cook can build on
//! the other's branch, its own pull request opened on top of it.
//!
//! That is advice: it never refuses or delays a pull request on the default
//! branch. Only a cook that starts is put on the other's branch without
//! being asked to, from the paths its issue or task names ([`at_start`]);
//! `--base` keeps it off. Later, `kitchn rebase` ([`before_rebase`]) and
//! `kitchn ready` ([`check`]) compare what it changed and say what it
//! overlaps, and `kitchn rebase --stack` moves it.
//!
//! What counts is the same each time: the files two branches rarely change
//! for the same reason do not ([`Common`]), nor does a pull request that is
//! not a cook's of this project, or that nobody touched for a while
//! ([`Counted`]). The pull requests come from the read every command shares
//! ([`crate::github_status`]).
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
use kitchn_core::{ActivityKind, Config, Home, Role, StackInfo, TaskId, TaskMeta};

use crate::adopt::Adopted;
use crate::change_head::ChangeState;
use crate::code_host::CodeHost;
use crate::github_status::{self, Freshness, Pull, Status, Tick};
use crate::outbox::{Key, Source};
use crate::repo::{Repo, run};
use crate::util::now_secs;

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

/// How long after its last change an open pull request still counts.
const FRESH_SECS: u64 = 14 * 24 * 3600;

/// A file many unrelated branches change, by a tool or as a matter of
/// course: sharing it is no overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Common {
    CargoLock,
    PnpmLock,
    NpmLock,
    YarnLock,
    GemfileLock,
    GoSum,
    /// A note in the repository's `changes/`, not the README on them.
    ChangeNote,
}

impl Common {
    const ALL: [Self; 7] = [
        Self::CargoLock,
        Self::PnpmLock,
        Self::NpmLock,
        Self::YarnLock,
        Self::GemfileLock,
        Self::GoSum,
        Self::ChangeNote,
    ];

    /// Whether `path`, from the repository's root, is this file.
    fn is(self, path: &str) -> bool {
        let name = match self {
            Self::CargoLock => "Cargo.lock",
            Self::PnpmLock => "pnpm-lock.yaml",
            Self::NpmLock => "package-lock.json",
            Self::YarnLock => "yarn.lock",
            Self::GemfileLock => "Gemfile.lock",
            Self::GoSum => "go.sum",
            Self::ChangeNote => {
                return path
                    .strip_prefix("changes/")
                    .and_then(|note| note.strip_suffix(".md"))
                    .is_some_and(|note| !note.contains('/') && note != "README");
            }
        };
        path.rsplit('/').next() == Some(name)
    }
}

/// The files of `files` that are in `touched` too and count as overlap.
fn shared(mut files: Vec<String>, touched: &BTreeSet<String>) -> Vec<String> {
    files.retain(|f| touched.contains(f) && !Common::ALL.iter().any(|c| c.is(f)));
    files
}

/// Which open pull requests a cook is compared with: those of this
/// project's own cooks, changed lately.
struct Counted {
    /// Those cooks' pull requests, by the number on their records. A branch
    /// name proves nothing: anyone can open another from it.
    numbers: BTreeSet<u64>,
    /// The earliest last change that counts, in seconds since 1970.
    since: u64,
}

impl Counted {
    /// Those of `cooks` in repository `slug` at `now`. A pull request
    /// someone else opened stays theirs when a cook adopts it; an adoption
    /// that does not read is said and left out, as it holds no cook back.
    fn of(cooks: &[TaskMeta], slug: &str, now: u64) -> Self {
        let mut counted = Self {
            numbers: BTreeSet::new(),
            since: now.saturating_sub(FRESH_SECS),
        };
        for m in cooks
            .iter()
            .filter(|m| m.role == Role::Cook && m.repo == slug)
        {
            match Adopted::of(m) {
                Ok(adopted) if adopted.as_ref().is_some_and(Adopted::foreign) => {}
                Ok(_) => counted.numbers.extend(m.pr),
                Err(e) => crate::human::warn(&format!("{} is not compared: {e:#}", m.id)),
            }
        }
        counted
    }

    /// [`Self::of`] every task on record, released ones too: a cook's pull
    /// request often outlives its tab. A record that does not read is said.
    fn read(home: &Home, slug: &str) -> Result<Self> {
        let mut cooks = Vec::new();
        for id in home.task_ids()? {
            match home.load(&id) {
                Ok(m) => cooks.push(m),
                Err(e) => crate::human::warn(&format!("{id} is not compared: {e}")),
            }
        }
        Ok(Self::of(&cooks, slug, now_secs()))
    }

    fn has(&self, pull: &Pull) -> bool {
        self.numbers.contains(&pull.change.number)
            && pull.updated_at.is_some_and(|at| at >= self.since)
    }
}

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

/// The open pull requests from the repository's own branches, by branch.
struct Open<'a> {
    all: BTreeMap<&'a str, &'a Pull>,
    /// The branches of those a cook can build on.
    counted: BTreeSet<&'a str>,
}

impl<'a> Open<'a> {
    /// The open ones of `status`, not from a fork.
    fn each(status: &'a Status) -> impl Iterator<Item = &'a Pull> {
        status
            .pulls
            .values()
            .flatten()
            .filter(|p| p.change.is_open() && !p.fork)
    }

    /// Every one, none to build on.
    fn all(status: &'a Status) -> Self {
        Self {
            all: Self::each(status).map(|p| (p.branch.as_str(), p)).collect(),
            counted: BTreeSet::new(),
        }
    }

    /// Those of `status`; to build on, the ones `counted` has that go into
    /// `trunk`, directly or through others.
    fn of(status: &'a Status, trunk: &str, counted: &Counted) -> Self {
        let mut open = Self::all(status);
        // A branch can have several open, into different bases: a cook's
        // goes before anyone else's.
        open.all.extend(
            Self::each(status)
                .filter(|p| counted.has(p))
                .map(|p| (p.branch.as_str(), p)),
        );
        open.all.retain(|branch, _| plain_name(branch));
        open.counted = open
            .all
            .values()
            .filter(|p| counted.has(p))
            .filter(|p| {
                open.down(p)
                    .last()
                    .is_some_and(|lowest| lowest.base == trunk)
            })
            .map(|p| p.branch.as_str())
            .collect();
        open
    }

    /// Those a cook can build on.
    fn counted(&self) -> impl Iterator<Item = &'a Pull> {
        self.counted.iter().filter_map(|b| self.all.get(b).copied())
    }

    /// `pull`, then what it is stacked on, down to the lowest. A loop ends
    /// where it closes.
    fn down(&self, pull: &'a Pull) -> Vec<&'a Pull> {
        let mut chain = vec![pull];
        let mut at = pull;
        while let Some(below) = self.all.get(at.base.as_str())
            && chain.iter().all(|p| p.branch != below.branch)
        {
            chain.push(below);
            at = below;
        }
        chain
    }

    /// Those that count and that a cook on branch `own`, stacked on `on`, is
    /// neither under nor on top of.
    fn beside(&self, own: &str, on: Option<&StackInfo>) -> Vec<&'a Pull> {
        let line: BTreeSet<&str> = on
            .and_then(|s| self.all.get(s.branch.as_str()).copied())
            .map_or_default(|p| self.down(p).iter().map(|p| p.branch.as_str()).collect());
        self.counted()
            .filter(|p| !line.contains(p.branch.as_str()))
            // Its own pull request, and those on top of it.
            .filter(|p| self.down(p).iter().all(|b| b.branch != own))
            .collect()
    }

    /// The top of the stack `pull` is in, of those that count. GitHub's stacks are a line, so
    /// work that needs `pull` goes on top of all of it; where several are on
    /// one, the lowest number is followed.
    fn top(&self, pull: &'a Pull, own: &str) -> &'a Pull {
        let mut seen = BTreeSet::from([pull.branch.as_str()]);
        let mut at = pull;
        while let Some(above) = self
            .counted()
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
        .counted()
        .filter(|p| p.branch != own)
        .map(|p| (p, shared(files(p), touched)))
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

/// The files of pull requests, by branch.
#[derive(Debug, Default)]
struct PullFiles<'a> {
    names: BTreeMap<&'a str, Vec<String>>,
    /// Those whose list is cut short, and how.
    partial: BTreeMap<&'a str, String>,
}

impl PullFiles<'_> {
    fn of(&self, pull: &Pull) -> Vec<String> {
        let names = self.names.get(pull.branch.as_str());
        names.cloned().unwrap_or_default()
    }
}

/// `pull`'s files: the shared read's, or all of them asked for when it has
/// more than one read takes. When that fails, those read, and what is
/// missing.
fn files_of(host: &CodeHost, pull: &Pull) -> (Vec<String>, Option<String>) {
    let (_, _, count) = pull.change.size;
    let whole = |names: &[String]| u64::try_from(names.len()).is_ok_and(|n| n >= count);
    let CodeHost::GitHub { slug, .. } = host else {
        return (pull.files.clone(), None);
    };
    if whole(&pull.files) {
        return (pull.files.clone(), None);
    }
    let number = pull.change.number;
    let endpoint = format!("repos/{slug}/pulls/{number}/files?per_page=100");
    let (names, why) = match host.gh_api(&["--paginate", &endpoint, "--jq", ".[].filename"]) {
        Ok(all) => {
            let names: Vec<String> = all.lines().map(str::to_owned).collect();
            if whole(&names) {
                return (names, None);
            }
            // It lists at most 3000.
            (names, "GitHub listed no more".to_owned())
        }
        Err(e) => (
            pull.files.clone(),
            crate::change_work::reason(&format!("{e:#}")),
        ),
    };
    let missing = format!(
        "only {} of #{number}'s {count} files are compared: {why}",
        names.len()
    );
    (names, Some(missing))
}

/// The files of every pull request a cook can build on, by branch.
fn files_by_branch<'a>(host: &CodeHost, open: &Open<'a>) -> PullFiles<'a> {
    let mut files = PullFiles::default();
    for pull in open.counted() {
        let (names, missing) = files_of(host, pull);
        files.names.insert(&pull.branch, names);
        files
            .partial
            .extend(missing.map(|m| (pull.branch.as_str(), m)));
    }
    files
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
/// an overlap missed here is said before the cook reports.
///
/// # Errors
/// When git cannot list the files of `base`, or the house its tasks.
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
    let counted = Counted::read(home, &repo.host.repo())?;
    let open = Open::of(&status, trunk_of(&base), &counted);
    let files = files_by_branch(&repo.host, &open);
    for missing in files.partial.values() {
        crate::human::warn(missing);
    }
    let tracked = repo
        .git(&["ls-tree", "-r", "-z", "--name-only", &base])
        .with_context(|| format!("listing the files of {base}"))?;
    let known: BTreeSet<&str> = tracked
        .split('\0')
        .filter(|f| !f.is_empty())
        .chain(files.names.values().flatten().map(String::as_str))
        .collect();
    let touched = resolve(&paths, &known);
    let Some(stack) = overlap(&open, "", |p| files.of(p), &touched) else {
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
        write!(f, "#{} ({})", self.number, named(&self.files))
    }
}

/// The advice for the cook `id`, whose branch overlaps `others`. `movable`:
/// `kitchn rebase --stack` can put it on one.
fn advice(id: &TaskId, others: &[Overlap], movable: bool) -> String {
    let others: Vec<String> = others.iter().map(ToString::to_string).collect();
    let how = if movable {
        format!(" (kitchn rebase {id} --stack)")
    } else {
        String::new()
    };
    format!("overlaps {}; consider stacking{how}", others.join(", "))
}

/// What a cook that touched `touched` on branch `own`, stacked on `on`, goes
/// on next, if it `moves` and that is another; and the open pull requests it
/// overlaps that it is neither under nor on top of then.
fn compare<'a>(
    open: &Open<'a>,
    own: &str,
    on: Option<&StackInfo>,
    files: impl Fn(&'a Pull) -> Vec<String>,
    touched: &BTreeSet<String>,
    moves: bool,
) -> (Option<StackInfo>, Vec<Overlap>) {
    let below = |branch: &str| open.all.get(branch).copied();
    let next = match on {
        _ if !moves => None,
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
    let others = open
        .beside(own, next.as_ref().or(on))
        .into_iter()
        .filter_map(|p| {
            let mut files = shared(files(p), touched);
            files.truncate(NAMED_FILES);
            (!files.is_empty()).then_some(Overlap {
                number: p.change.number,
                files,
            })
        })
        .collect();
    (next, others)
}

/// What [`Compared::look`] found.
struct Looked {
    /// What the cook goes on next, if it moves.
    next: Option<StackInfo>,
    /// The open pull requests beside its stack that it overlaps.
    others: Vec<Overlap>,
    /// Those of them whose files were not all compared, and how.
    partial: Vec<String>,
}

/// Whether `kitchn rebase` may put a cook on a pull request it overlaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stacking {
    /// It only says so.
    Advised,
    /// `--stack`: it does.
    Asked,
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
    /// pull request of `open`. One already stacked follows its stack; any
    /// other moves only when `stacking` asks for it.
    fn look(
        &self,
        host: &CodeHost,
        open: &Open<'_>,
        meta: &TaskMeta,
        stacking: Stacking,
    ) -> Result<Looked> {
        let touched = touched_since(self.wt, &self.start(meta)?)?;
        let files = files_by_branch(host, open);
        let on = of(meta);
        let moves = self.movable && (on.is_some() || stacking == Stacking::Asked);
        let (next, others) = compare(
            open,
            self.own,
            on.as_ref(),
            |p| files.of(p),
            &touched,
            moves,
        );
        let partial = open
            .beside(self.own, next.as_ref().or(on.as_ref()))
            .into_iter()
            .filter_map(|p| files.partial.get(p.branch.as_str()).cloned())
            .collect();
        Ok(Looked {
            next,
            others,
            partial,
        })
    }
}

/// Before `kitchn rebase` puts `meta`'s branch on its base: compares what it
/// changed with the open pull requests that count, and says which it
/// overlaps. Its base moves to the top of the stack it is on already, when
/// that grew, and to one it overlaps only when `stacking` asks for it. Only
/// a branch nobody has moves: a published one is not rewritten. `default` is
/// the repository's default base.
///
/// # Errors
/// When git or the record cannot be read or written, or when the stacking
/// asked for cannot be done.
pub fn before_rebase(
    home: &Home,
    meta: &TaskMeta,
    default: &str,
    stacking: Stacking,
) -> Result<()> {
    let asked_to = stacking == Stacking::Asked;
    let Some(cook) = compared(meta, default) else {
        if asked_to {
            bail!(
                "{} is not stacked: kitchn stacks a cook on GitHub, from {default}, whose base was not given with --base",
                meta.id
            );
        }
        return Ok(());
    };
    if asked_to && !cook.movable {
        bail!(
            "{} is not stacked: its branch is pushed, and kitchn never rewrites one that is",
            meta.id
        );
    }
    let host = crate::ci::host_for(home, meta);
    let status = match asked(home, &host) {
        Ok(status) => status,
        Err(why) if asked_to => {
            bail!(
                "{} is not stacked: the open pull requests' files are not compared with its own: {why}",
                meta.id
            );
        }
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
        return before_rebase(home, &home.load(&meta.id)?, default, stacking);
    }
    let counted = Counted::read(home, &host.repo())?;
    let open = Open::of(&status, trunk_of(default), &counted);
    let Looked {
        next,
        others,
        partial,
    } = cook.look(&host, &open, meta, stacking)?;
    for missing in &partial {
        crate::human::warn(missing);
    }
    let stacked = next.is_some() || of(meta).is_some();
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
        } else if asked_to {
            bail!(
                "{} is not stacked: its record changed meanwhile. Run it again",
                meta.id
            );
        }
    } else if asked_to && !stacked {
        crate::human::warn("no cook's open pull request overlaps it: it is not stacked");
    }
    if !others.is_empty() {
        let line = advice(&meta.id, &others, cook.movable && !stacked);
        said(&format!("your branch {line}. Nothing waits on that"));
    }
    Ok(())
}

/// What comparing a finished cook's files with the open pull requests' says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    /// Nothing against its pull request.
    Clear,
    /// It has to be rebased first, for this reason: what it is on merged.
    Rebase(String),
    /// Something to consider, which holds nothing back.
    Advice {
        /// What, in words.
        what: String,
        /// The pull requests it names.
        pulls: BTreeSet<u64>,
    },
    /// They could not be compared, for this reason.
    Unread(String),
}

/// Compares the finished cook `meta` with the open pull requests as
/// [`before_rebase`] does, changing nothing: its overlaps are said with its
/// notice, and only a merge under its stack asks for a rebase first.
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
        let counted = Counted::read(home, &host.repo())?;
        let open = Open::of(&status, trunk_of(&default), &counted);
        let Looked {
            next: grown,
            others,
            partial,
        } = cook.look(host, &open, meta, Stacking::Advised)?;
        let mut said = Vec::new();
        let mut pulls: BTreeSet<u64> = others.iter().map(|o| o.number).collect();
        if let Some(pr) = grown.and_then(|g| g.pr) {
            pulls.insert(pr);
            said.push(format!(
                "Its stack grew: consider going on top of #{pr} (kitchn rebase {})",
                meta.id
            ));
        }
        if !others.is_empty() {
            let movable = cook.movable && on.is_none();
            said.push(format!("It {}", advice(&meta.id, &others, movable)));
        }
        if !partial.is_empty() {
            said.push(format!(
                "Its comparison with the open pull requests is incomplete: {}",
                partial.join("; ")
            ));
        }
        Ok(if said.is_empty() {
            Checked::Clear
        } else {
            Checked::Advice {
                what: said.join(". "),
                pulls,
            }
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
            let reviewers: Vec<String> =
                meta.pr
                    .and_then(|own| status.pull(own))
                    .map_or_default(|p| {
                        p.change
                            .reviews
                            .iter()
                            .map(|(who, _)| who.clone())
                            .collect()
                    });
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

/// What is under a stacked cook's own pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Below {
    /// These pull requests, lowest first; none when kitchn knows of none for
    /// the branch it is on.
    Pulls(Vec<u64>),
    /// This one, closed without merging.
    Closed(u64),
}

/// What is under a cook stacked on `stack`: as `status` has it, else the
/// number on its record.
#[must_use]
pub fn below(status: Option<&Status>, stack: &StackInfo) -> Below {
    let recorded = || Below::Pulls(stack.pr.into_iter().collect());
    let Some(status) = status else {
        return recorded();
    };
    let open = Open::all(status);
    if let Some(pull) = open.all.get(stack.branch.as_str()) {
        let mut numbers: Vec<u64> = open.down(pull).iter().map(|p| p.change.number).collect();
        numbers.reverse();
        return Below::Pulls(numbers);
    }
    match lower(status, stack) {
        Some(pull)
            if ChangeState::of_github(&pull.change.state)
                .is_ok_and(|state| state == ChangeState::Closed) =>
        {
            Below::Closed(pull.change.number)
        }
        Some(_) | None => recorded(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> T {
        r.unwrap_or_else(|e| unreachable!("{e:#}"))
    }

    /// The clock of these tests, and when each pull request last changed.
    const NOW: u64 = 1_800_000_000;

    /// A cook of `acme/app` with `extra` fields.
    fn cook(extra: serde_json::Value) -> TaskMeta {
        let mut m = serde_json::json!({"id": "acme-1", "role": "cook", "repo": "acme/app",
            "root": "/r", "agent": "claude"});
        if let (Some(m), serde_json::Value::Object(e)) = (m.as_object_mut(), extra) {
            m.extend(e);
        }
        ok(serde_json::from_value(m))
    }

    /// Every pull request of `status`, as cooks opened them all.
    fn all_counted(status: &Status) -> Counted {
        let cooks: Vec<TaskMeta> = status
            .pulls
            .keys()
            .map(|n| cook(serde_json::json!({"pr": n})))
            .collect();
        Counted::of(&cooks, "acme/app", NOW)
    }

    /// Pull request `number` from `branch` into `base`, changing `files`.
    fn pull(number: u64, branch: &str, base: &str, files: &[&str]) -> (u64, Option<Pull>) {
        let pull = serde_json::from_value(serde_json::json!({
            "change": {"number": number, "title": "t", "url": "", "state": "OPEN", "review": "",
                "mergeable": "UNKNOWN", "size": [1, 1, files.len()], "passed": 0, "running": 0,
                "failed": [], "reviews": [], "head": "a"},
            "branch": branch, "fork": false, "base": base, "files": files, "updatedAt": NOW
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
        chosen_of(status, &all_counted(status), touched)
    }

    /// [`chosen`] of the pull requests `counted` has.
    fn chosen_of(
        status: &Status,
        counted: &Counted,
        touched: &[&str],
    ) -> Option<(u64, String, Vec<String>)> {
        let touched = touched.iter().map(|f| (*f).to_owned()).collect();
        let open = Open::of(status, "main", counted);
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
    fn lockfiles_and_change_notes_are_no_overlap() {
        let common = [
            "Cargo.lock",
            "fuzz/Cargo.lock",
            "pnpm-lock.yaml",
            "package-lock.json",
            "yarn.lock",
            "Gemfile.lock",
            "go.sum",
            "changes/feature.md",
        ];
        let s = status([pull(5, "five", "main", &common)]);
        assert_eq!(chosen(&s, &common), None);
        // Others that look like them do count, and alone are named.
        let real = [
            "Cargo.toml",
            "MyCargo.lock",
            "changes/README.md",
            "changes/a/b.md",
            "changes/notes.py",
        ];
        let mut both = common.to_vec();
        both.extend(real);
        let s = status([pull(5, "five", "main", &both)]);
        let files = real.iter().map(|f| (*f).to_owned()).collect();
        assert_eq!(chosen(&s, &both), Some((5, "five".to_owned(), files)));
    }

    #[test]
    fn only_a_fresh_pull_request_of_this_projects_cooks_counts() {
        let s = status([pull(5, "five", "main", &["a"])]);
        let at = |cooks: &[TaskMeta], now: u64| {
            chosen_of(&s, &Counted::of(cooks, "acme/app", now), &["a"]).map(|c| c.0)
        };
        let released = "2026-12-01T00:00:00Z";
        let by_number = [cook(serde_json::json!({"pr": 5, "released_at": released}))];
        assert_eq!(at(&by_number, NOW), Some(5));
        // Fourteen days, to the second.
        assert_eq!(at(&by_number, NOW + 14 * 86_400), Some(5));
        assert_eq!(at(&by_number, NOW + 14 * 86_400 + 1), None);

        let adopted = |ownership: serde_json::Value| {
            cook(serde_json::json!({"pr": 5, "adopted": {
                "number": 5, "title": "t", "url": "u", "author": "eve", "ownership": ownership,
                "push": {"kind": "origin", "branch": "five"}, "baseBranch": "main", "head": "a"}}))
        };
        for (why, other) in [
            ("nobody's", vec![]),
            (
                "another number, from the same branch",
                vec![cook(serde_json::json!({"pr": 4, "branch": "five"}))],
            ),
            (
                "a branch alone",
                vec![cook(serde_json::json!({"branch": "five"}))],
            ),
            (
                "another project's",
                vec![cook(serde_json::json!({"pr": 5, "repo": "acme/other"}))],
            ),
            (
                "a review's",
                vec![cook(serde_json::json!({"pr": 5, "role": "expediter"}))],
            ),
            (
                "an adoption that does not read",
                vec![cook(serde_json::json!({"pr": 5, "adopted": "odd"}))],
            ),
        ] {
            assert_eq!(at(&other, NOW), None, "{why}");
        }
        let foreign = ok(serde_json::to_value(crate::adopt::Ownership::Foreign {
            why: "eve's".into(),
        }));
        let own = ok(serde_json::to_value(crate::adopt::Ownership::Own));
        assert!(ok(Adopted::of(&adopted(foreign.clone()))).is_some());
        assert_eq!(at(&[adopted(foreign)], NOW), None);
        assert_eq!(at(&[adopted(own)], NOW), Some(5));

        // GitHub did not say when it changed.
        let (n, p) = pull(5, "five", "main", &["a"]);
        let undated = status([(
            n,
            p.map(|p| Pull {
                updated_at: None,
                ..p
            }),
        )]);
        assert_eq!(chosen(&undated, &["a"]), None);
    }

    #[test]
    fn a_cooks_pull_request_is_kept_beside_another_from_its_branch() {
        let cooks = [cook(serde_json::json!({"pr": 6}))];
        let counted = Counted::of(&cooks, "acme/app", NOW);
        // Whichever number comes first, and whatever the other goes into.
        for other in [5, 7] {
            for base in ["main", "release"] {
                let s = status([
                    pull(other, "topic", base, &["b"]),
                    pull(6, "topic", "main", &["a"]),
                ]);
                let of = |file: &str| chosen_of(&s, &counted, &[file]).map(|c| c.0);
                assert_eq!(of("a"), Some(6), "beside #{other} into {base}");
                assert_eq!(of("b"), None, "#{other} is no cook's");
            }
        }
    }

    #[test]
    fn a_stack_is_followed_only_through_what_counts() {
        let s = status([
            pull(5, "five", "main", &["a"]),
            pull(6, "six", "five", &["b"]),
            pull(7, "seven", "six", &["c"]),
        ]);
        let of = |numbers: &[u64], touched: &str| {
            let cooks: Vec<TaskMeta> = numbers
                .iter()
                .map(|n| cook(serde_json::json!({"pr": n})))
                .collect();
            chosen_of(&s, &Counted::of(&cooks, "acme/app", NOW), &[touched]).map(|c| c.0)
        };
        assert_eq!(of(&[5, 6, 7], "a"), Some(7));
        assert_eq!(of(&[5, 6], "a"), Some(6), "#7 is someone else's");
        assert_eq!(of(&[5, 7], "a"), Some(5), "#6 is someone else's");
        assert_eq!(of(&[7], "c"), Some(7), "what it is on need not count");
        assert_eq!(of(&[7], "a"), None);
    }

    #[test]
    fn the_advice_names_the_command_only_when_it_works() {
        let of = |number, file: &str| Overlap {
            number,
            files: vec![file.into()],
        };
        let id = cook(serde_json::json!({})).id;
        assert_eq!(
            advice(&id, &[of(7, "a.rs")], true),
            "overlaps #7 (a.rs); consider stacking (kitchn rebase acme-1 --stack)"
        );
        assert_eq!(
            advice(&id, &[of(7, "a.rs"), of(8, "b.rs")], false),
            "overlaps #7 (a.rs), #8 (b.rs); consider stacking"
        );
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
        let pulls = |numbers: &[u64]| Below::Pulls(numbers.to_vec());
        assert_eq!(below(Some(&s), &stack(None, "six")), pulls(&[5, 6]));
        assert_eq!(below(Some(&s), &stack(None, "no-pr")), pulls(&[]));
        assert_eq!(below(None, &stack(Some(9), "six")), pulls(&[9]));
    }

    #[test]
    fn a_pull_request_closed_below_is_no_base_unless_its_branch_has_another() {
        let ended = |number, state: &str| {
            let (n, mut p) = pull(number, "five", "main", &["a"]);
            if let Some(p) = p.as_mut() {
                p.change.state = state.into();
            }
            (n, p)
        };
        let on = |pr| StackInfo {
            pr,
            branch: "five".into(),
            ..StackInfo::default()
        };
        let mut closed = status([ended(5, "CLOSED")]);
        assert_eq!(below(Some(&closed), &on(Some(5))), Below::Closed(5));
        // Its number not recorded yet: found by its branch.
        closed.by_branch.insert("five".into(), Some(5));
        assert_eq!(below(Some(&closed), &on(None)), Below::Closed(5));
        // Opened again as another.
        let again = status([ended(5, "CLOSED"), pull(8, "five", "main", &["a"])]);
        assert_eq!(below(Some(&again), &on(Some(5))), Below::Pulls(vec![8]));
        // Merged, the heartbeat moves it; unread, the record is all there is.
        let merged = status([ended(5, "MERGED")]);
        assert_eq!(below(Some(&merged), &on(Some(5))), Below::Pulls(vec![5]));
        let unread = status([]);
        assert_eq!(below(Some(&unread), &on(Some(5))), Below::Pulls(vec![5]));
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
        let open = Open::of(&s, "main", &all_counted(&s));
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
        let c = || vec!["#8 (c)".to_owned()];
        // Those under it, its own and the one on it are its stack.
        assert_eq!(seen(Some("six"), &["a", "c"], true), (None, c()));
        assert_eq!(seen(Some("six"), &["a"], true), (None, vec![]));
        assert_eq!(seen(Some("five"), &["a", "c"], true), (Some(6), c()));
        // Two at once: on the one, and the other told.
        assert_eq!(seen(None, &["a", "c"], true), (Some(6), c()));
        // It cannot move: all are told.
        let all = vec!["#5 (a)".to_owned(), "#8 (c)".into()];
        let mut told = seen(None, &["a", "c"], false).1;
        told.sort();
        assert_eq!(told, all);
    }

    #[test]
    fn a_file_list_cut_short_is_said_and_a_whole_one_is_not() {
        // No such program: GitHub's full list cannot be read.
        let host = CodeHost::from_repo("acme/app", "/no/such/gh");
        let sized = |count: u64| {
            let (n, p) = pull(5, "five", "main", &["a", "b"]);
            let sized = p.map(|mut p| {
                p.change.size.2 = count;
                p
            });
            status([(n, sized)])
        };
        let read = |s: &Status| {
            let open = Open::of(s, "main", &all_counted(s));
            let files = files_by_branch(&host, &open);
            assert_eq!(files.names["five"], ["a", "b"]);
            files.partial.get("five").cloned()
        };
        assert_eq!(read(&sized(2)), None);
        let missing = read(&sized(3)).unwrap_or_default();
        assert!(
            missing.starts_with("only 2 of #5's 3 files are compared: "),
            "{missing}"
        );
    }

    #[test]
    fn a_full_list_github_cuts_short_is_said_too() {
        let tmp = ok(tempfile::tempdir());
        let gh = tmp.path().join("gh");
        crate::test_exe::write(&gh, "#!/bin/sh\nprintf 'a\\nb\\nc\\n'\n");
        let host = CodeHost::from_repo("acme/app", gh);
        let read = |count: u64| {
            let (_, p) = pull(5, "five", "main", &["a"]);
            let mut p = p.unwrap_or_else(|| unreachable!("a pull request"));
            p.change.size.2 = count;
            files_of(&host, &p)
        };
        let listed = ["a", "b", "c"].map(str::to_owned).to_vec();
        assert_eq!(read(3), (listed.clone(), None));
        let short = "only 3 of #5's 4 files are compared: GitHub listed no more";
        assert_eq!(read(4), (listed, Some(short.to_owned())));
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
                host: CodeHost::from_repo(slug, "no-such-gh"),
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
        assert_eq!(marks(&meta(serde_json::json!({}))), [] as [String; 0]);
        let on = serde_json::json!({"stack_on": {"pr": 7, "issue": 3, "branch": "b"}});
        assert_eq!(marks(&meta(on)), ["stacked on #7"]);
        assert_eq!(
            marks(&meta(serde_json::json!({"own_from": "abc"}))),
            ["to rebase onto origin/main"]
        );
        assert_eq!(
            marks(&meta(serde_json::json!({"stack_on": "odd"}))),
            [] as [String; 0]
        );
    }
}
