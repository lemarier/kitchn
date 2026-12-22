//! Stacking a cook on an open pull request that changes the same files:
//! whichever of the two merged second would conflict, so the cook builds on
//! the other's branch and its own pull request is opened on top of it.
//!
//! The files a cook touches are compared with the open pull requests' twice:
//! when it starts, from the paths its issue or task names ([`at_start`]),
//! and when it runs `kitchn rebase` before its report, from what it changed
//! ([`before_rebase`]). The pull requests come from the read every command
//! shares ([`crate::github_status`]).
//!
//! Only GitHub: pull requests are stacked there with `gh stack`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, Result};
use kitchn_core::{ActivityKind, Home, StackInfo, TaskMeta};

use crate::code_host::CodeHost;
use crate::github_status::{self, Freshness, Pull, Status};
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

/// The most shared files a brief or a line names.
const NAMED_FILES: usize = 5;

/// What `meta`'s cook is stacked on, if anything. An older or damaged field
/// reads as none.
#[must_use]
pub fn of(meta: &TaskMeta) -> Option<StackInfo> {
    serde_json::from_value(meta.extra.get(STACK_ON)?.clone()).ok()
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

/// Before `kitchn rebase` puts `meta`'s branch on its base: compares what it
/// changed with the open pull requests, and moves its base to the one that
/// changes the same files (or to the top of the stack it is on already, when
/// that grew). Only for a branch nobody has: a published one is not
/// rewritten. `default` is the repository's default base.
///
/// # Errors
/// When git or the record cannot be read or written.
pub fn before_rebase(home: &Home, meta: &TaskMeta, default: &str) -> Result<()> {
    if !github_status::on_github(&meta.repo) {
        return Ok(());
    }
    let (Some(wt), Some(own), Some(base)) = (
        meta.worktree.as_deref(),
        meta.branch.as_deref(),
        meta.extra_str("base"),
    ) else {
        return Ok(());
    };
    let on = of(meta);
    let settled = meta.pr.is_some()
        || meta.extra.contains_key(BASE_GIVEN)
        || (on.is_none() && base != default)
        || crate::rebase::published(wt, own);
    if settled {
        return Ok(());
    }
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
    let open = Open::of(&status, trunk_of(default));
    let next = if let Some(on) = on {
        let Some(pull) = open.0.get(on.branch.as_str()) else {
            return Ok(());
        };
        let top = open.top(pull, own);
        if top.branch == on.branch {
            return Ok(());
        }
        Some(StackInfo {
            pr: Some(top.change.number),
            branch: top.branch.clone(),
            ..on
        })
    } else {
        let touched = touched_since(wt, &fork(wt, &base)?)?;
        overlap(&open, own, |p| files_of(&host, p), &touched)
    };
    let Some(stack) = next else {
        return Ok(());
    };
    let below = format!("origin/{}", stack.branch);
    // The branch may be newer than this checkout's last fetch.
    run(
        "git",
        &["fetch", "--quiet", "--no-tags", "origin", &stack.branch],
        Some(wt),
    )
    .with_context(|| format!("fetching {below}, which changes the same files"))?;
    let line = if stack.files.is_empty() {
        format!("{} now", stack.label())
    } else {
        format!("{} now: both change {}", stack.label(), named(&stack.files))
    };
    // A move not made yet keeps where its own commits start.
    let from = match meta.extra_str(OWN_FROM) {
        Some(from) => from,
        None => fork(wt, &base)?,
    };
    let to = Move {
        from,
        base: below,
        stack: Some(stack),
    };
    if record(home, meta, &to)? {
        crate::human::warn(&line);
        crate::activity::note(home, meta, ActivityKind::Event, &line);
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
