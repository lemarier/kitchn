//! The repository a command works on: git, its code host, branches and worktrees.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, Rex, Role, TaskMeta, state_of};

use crate::code_host::CodeHost;

/// The longest a program [`run`] starts may take: a push or a pull request
/// included. Past it, it is killed; the board's reads cap it far lower
/// ([`kitchn_core::child::Scope`]).
pub const RUN_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);

/// Runs a program and returns its standard output.
pub fn run(program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String> {
    run_within(program, args, cwd, RUN_LIMIT)
}

/// [`run`], stopped after `limit` when that is sooner than usual.
///
/// # Errors
/// As [`run`]'s.
pub fn run_within(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    limit: std::time::Duration,
) -> Result<String> {
    // gh runs as the project's account once one is chosen (account::use_project).
    let mut cmd = if program == "gh" {
        crate::account::gh_program().command()?
    } else {
        Command::new(program)
    };
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let out = kitchn_core::child::output(&mut cmd, limit.min(RUN_LIMIT))
        .with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        bail!(
            "{program} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Like [`run`], but `None` on failure: for lookups where "no" is an answer.
pub fn probe(program: &str, args: &[&str], cwd: Option<&Path>) -> Option<String> {
    run(program, args, cwd).ok()
}

/// A checkout and where it is hosted.
#[derive(Debug, Clone)]
pub struct Repo {
    /// The main checkout.
    pub root: PathBuf,
    /// Its folder name, used in task ids and worktree folders.
    pub name: String,
    /// The project it belongs to: its workspace, else its own name (settings,
    /// accounts, the Rex session its tabs open in).
    pub project: String,
    /// What tasks keep as their `repo` (see [`CodeHost::repo`]).
    pub slug: String,
    /// Where its issues and change requests live.
    pub host: CodeHost,
}

impl Repo {
    /// The checkout containing `dir`, and where it is hosted (from `origin`).
    pub fn resolve(dir: &Path) -> Result<Self> {
        let root = run("git", &["rev-parse", "--show-toplevel"], Some(dir))
            .with_context(|| format!("not a git checkout: {}", dir.display()))?;
        let root = PathBuf::from(root.trim());
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .context("checkout has no folder name")?
            .to_owned();
        let home = kitchn_core::Home::from_env()?;
        let project = crate::workspace::project_of(&home, &root);
        crate::account::use_project(&home, &project)?;
        let host = CodeHost::detect(&root, crate::account::gh_program());
        let slug = host.repo();
        Ok(Self {
            root,
            name,
            project,
            slug,
            host,
        })
    }

    /// `git -C <root> <args>`.
    pub fn git(&self, args: &[&str]) -> Result<String> {
        let root = self.root.display().to_string();
        let mut all = vec!["-C", root.as_str()];
        all.extend_from_slice(args);
        run("git", &all, None)
    }

    /// Whether `git <args>` succeeds.
    pub fn git_ok(&self, args: &[&str]) -> bool {
        self.git(args).is_ok()
    }

    /// Whether the checkout has an `origin` remote to fetch from.
    pub fn has_origin(&self) -> bool {
        has_origin(&self.root)
    }

    /// `origin/HEAD`'s branch, else `origin/main`; without `origin`, the
    /// checkout's current branch.
    pub fn default_base(&self) -> String {
        default_base(&self.root)
    }

    /// [`Self::default_base`] of the checkout at `root`.
    pub fn default_base_of(root: &Path) -> String {
        default_base(root)
    }

    /// Open issues this issue waits on: GitHub's "blocked by" links, else
    /// "Depends on: #N" lines in its body that name open issues.
    pub fn issue_deps(&self, issue: u64, body: &str) -> Vec<u64> {
        let linked = self.host.blocked_by(issue);
        let mut deps = if linked.is_empty() {
            deps_in_body(body)
                .into_iter()
                .filter(|d| self.host.issue_open(*d) == Some(true))
                .collect()
        } else {
            linked
        };
        deps.sort_unstable();
        deps.dedup();
        deps
    }

    /// The unmerged branch holding work for an issue: the branch of its
    /// latest cook (see [`latest_attempt`]), else the head of an open pull
    /// request that closes it.
    pub fn issue_branch(&self, home: &Home, rex: &impl Rex, issue: u64) -> Option<String> {
        let stem = format!("{}-i{issue}", self.name);
        let cooks: Vec<(u32, bool, TaskMeta)> = home
            .task_ids()
            .ok()?
            .into_iter()
            .filter_map(|id| {
                let n = attempt_of(&stem, id.as_str())?;
                let m = home.load(&id).ok()?;
                (m.role == Role::Cook
                    && m.is_open()
                    && m.issue == Some(issue)
                    && m.branch.is_some())
                .then_some(m)
                .map(|m| {
                    // A state that cannot be read counts as working.
                    let live = state_of(home, &m, rex).map_or(true, |s| !s.is_settled());
                    (n, live, m)
                })
            })
            .collect();
        latest_attempt(cooks.iter().map(|(n, live, m)| (*n, *live, m)))
            .and_then(|m| m.branch.clone())
            .or_else(|| self.host.closing_branch(issue))
    }
}

/// The attempt `name` is of a brief whose first task, branch or worktree is
/// named `stem`: 1 for `stem` itself, `n` for `stem-n` (n ≥ 2), else none.
#[must_use]
pub fn attempt_of(stem: &str, name: &str) -> Option<u32> {
    if name == stem {
        return Some(1);
    }
    let n = name.strip_prefix(stem)?.strip_prefix('-')?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) || n.starts_with('0') {
        return None;
    }
    n.parse().ok().filter(|n| *n >= 2)
}

/// The suffix of a brief's next attempt after those that exist: none
/// existing gives the stem itself (empty); else `-(highest + 1)`, never a
/// gap below the highest.
#[must_use]
pub fn next_suffix(existing: impl IntoIterator<Item = u32>) -> Option<String> {
    match existing.into_iter().max() {
        None => Some(String::new()),
        Some(top) => top.max(1).checked_add(1).map(|n| format!("-{n}")),
    }
}

/// The latest of a brief's unreleased attempts, `(attempt, working, item)`:
/// the highest attempt that is working, else the highest one.
pub fn latest_attempt<T>(attempts: impl IntoIterator<Item = (u32, bool, T)>) -> Option<T> {
    attempts
        .into_iter()
        .max_by_key(|(n, live, _)| (*live, *n))
        .map(|(_, _, t)| t)
}

/// Issue numbers on "Depends on" lines (optionally bold), in order of appearance.
pub fn deps_in_body(body: &str) -> Vec<u64> {
    body.lines()
        .map(str::trim_start)
        .filter(|l| {
            let l = l.trim_start_matches("**").to_ascii_lowercase();
            l.starts_with("depends on")
        })
        .flat_map(|l| {
            l.split('#').skip(1).filter_map(|part| {
                let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().ok()
            })
        })
        .collect()
}

/// The first words of `text`, lowercase, joined by `-`, about `max` characters,
/// like `pilot-fixes`.
pub fn slugify(text: &str, max: usize) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::new();
    for word in lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        // The slug so far, dashes included, plus the word.
        if out.len() + word.len() > max {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(word);
    }
    out
}

/// Keeps a kitchn file out of Git in this worktree (`info/exclude` is local).
pub fn exclude_add(worktree: &Path, pattern: &str) -> Result<()> {
    let wt = worktree.display().to_string();
    let exclude = run(
        "git",
        &[
            "-C",
            &wt,
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ],
        None,
    )?;
    let path = PathBuf::from(exclude.trim());
    if let Some(dir) = path.parent() {
        kitchn_core::private::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let current = fs::read_to_string(&path).unwrap_or_default();
    if current.lines().any(|l| l == pattern) {
        return Ok(());
    }
    let mut text = current;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(pattern);
    text.push('\n');
    kitchn_core::private::write(&path, text).with_context(|| format!("writing {}", path.display()))
}

/// Whether a program is on `PATH`.
/// The first `program` on PATH.
pub fn which(program: &str) -> Option<PathBuf> {
    path_dirs(&std::env::var_os("PATH")?)
        .map(|d| d.join(program))
        .find(|p| p.is_file())
}

/// This process's `PATH`, for a tab.
#[must_use]
pub fn tab_path() -> Option<String> {
    let path = std::env::join_paths(path_dirs(&std::env::var_os("PATH")?)).ok()?;
    path.into_string().ok().filter(|p| !p.is_empty())
}

/// The folders of `path`, but for those of the `gh` wrappers kitchn made
/// before accounts had folders: a pane opened then still has one first, and
/// what it starts must not run gh as the owner's own login.
fn path_dirs(path: &std::ffi::OsStr) -> impl Iterator<Item = PathBuf> {
    const WRAPPER: &[u8] = b"#!/bin/sh\n# kitchn: gh as";
    std::env::split_paths(path).filter(|dir| {
        let mut start = [0_u8; WRAPPER.len()];
        fs::File::open(dir.join("gh"))
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut start))
            .map_or(true, |()| start != WRAPPER)
    })
}

pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// Holds the worktree list of the repository `dir` is in until dropped:
/// taken around each `git worktree add` and `remove`. Git reads every
/// worktree's record while it adds one, and fails on one that another git is
/// writing or deleting. The lock is on git's own folder, so it leaves no
/// file, and other kitchn commands wait for it too.
///
/// # Errors
/// When `dir` is in no repository, or its folder cannot be locked.
pub fn hold_worktrees(dir: &Path) -> Result<fs::File> {
    let common = run(
        "git",
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        Some(dir),
    )?;
    let common = Path::new(common.trim());
    let held = fs::File::open(common).with_context(|| format!("opening {}", common.display()))?;
    held.lock()
        .with_context(|| format!("locking {}", common.display()))?;
    Ok(held)
}

/// A cook's worktree on a new branch. With git-cow it is a copy-on-write clone
/// of a warm extra checkout, so build output costs no disk until a build changes
/// it; `KR_NO_COW=1` makes a plain worktree.
pub fn cook_worktree(repo: &Repo, path: &Path, branch: &str, base: &str) -> Result<()> {
    let p = path.display().to_string();
    let _held = hold_worktrees(&repo.root)?;
    if std::env::var_os("KR_NO_COW").is_none() && on_path("git-cow") {
        // git-cow passes options it does not know (-q, --detach) to plain git
        // worktree add, so give it only -b, the path and the commit.
        let out = Command::new("git")
            .args([
                "-C",
                &repo.root.display().to_string(),
                "cow",
                "add",
                "-b",
                branch,
                &p,
                base,
            ])
            .output()?;
        if !out.status.success() {
            bail!(
                "git cow add: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        return Ok(());
    }
    repo.git(&["worktree", "add", "-q", "-b", branch, &p, base])
        .map(drop)
}

fn has_origin(root: &Path) -> bool {
    run("git", &["remote", "get-url", "origin"], Some(root)).is_ok()
}

fn default_base(root: &Path) -> String {
    let short = |r: &str| {
        run("git", &["symbolic-ref", "-q", "--short", r], Some(root))
            .map(|s| s.trim().to_owned())
            .ok()
            .filter(|s| !s.is_empty())
    };
    if has_origin(root) {
        short("refs/remotes/origin/HEAD").unwrap_or_else(|| "origin/main".into())
    } else {
        short("HEAD").unwrap_or_else(|| "HEAD".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_are_read_from_names() {
        assert_eq!(attempt_of("shop-i12", "shop-i12"), Some(1));
        assert_eq!(attempt_of("shop-i12", "shop-i12-2"), Some(2));
        assert_eq!(attempt_of("shop-i12", "shop-i12-17"), Some(17));
        for other in [
            "shop-i1",
            "shop-i120",
            "shop-i12-",
            "shop-i12-1",
            "shop-i12-02",
            "shop-i12-2x",
            "shop-i12-inspect-1",
        ] {
            assert_eq!(attempt_of("shop-i12", other), None, "{other}");
        }
    }

    #[test]
    fn the_next_attempt_follows_the_highest_and_fills_no_gap() {
        assert_eq!(next_suffix([]).as_deref(), Some(""));
        assert_eq!(next_suffix([1]).as_deref(), Some("-2"));
        // -2 is gone, -3 remains: -4, not -2.
        assert_eq!(next_suffix([1, 3]).as_deref(), Some("-4"));
        // Only a later attempt left (the first dishwashed): still after it.
        assert_eq!(next_suffix([5]).as_deref(), Some("-6"));
        assert_eq!(next_suffix([u32::MAX]), None);
    }

    /// Every pane idle: a task marked done reads done, any other working.
    struct Idle;
    impl Rex for Idle {
        fn program_status(
            &self,
            _: &kitchn_core::BlockId,
        ) -> kitchn_core::Result<Option<kitchn_core::ProgramStatus>> {
            Ok(Some(kitchn_core::ProgramStatus {
                records: vec![kitchn_core::StatusRecord {
                    id: None,
                    state: "idle".into(),
                    kind: None,
                    msg: None,
                }],
            }))
        }
        fn screen_tail(
            &self,
            _: &kitchn_core::BlockId,
            _: usize,
        ) -> kitchn_core::Result<Option<String>> {
            Ok(Some(String::new()))
        }
    }

    fn save(home: &Home, id: &str, issue: Option<u64>, done: bool, released: bool) {
        let m = TaskMeta {
            id: kitchn_core::TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            role: Role::Cook,
            repo: "o/shop".into(),
            root: "/src/shop".into(),
            worktree: None,
            agent: kitchn_core::Agent::Claude,
            window: None,
            block: Some(
                kitchn_core::BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")),
            ),
            issue,
            pr: None,
            branch: Some(format!("d/{id}")),
            subject: None,
            created_at: None,
            released_at: released.then(|| "2026-12-18T10:00:00Z".to_owned()),
            done: done.then(|| kitchn_core::MarkedDone {
                at: "2026-12-18T10:00:00Z".into(),
                why: "merged".into(),
            }),
            extra: std::collections::BTreeMap::new(),
        };
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn an_issue_stacks_on_its_latest_unreleased_cook() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let repo = Repo {
            root: tmp.path().to_path_buf(),
            name: "shop".into(),
            project: "shop".into(),
            slug: "o/shop".into(),
            host: CodeHost::Local {
                name: "shop".into(),
            },
        };
        let branch = || repo.issue_branch(&home, &Idle, 12);
        assert_eq!(branch(), None);
        save(&home, "shop-i12", Some(12), true, false);
        assert_eq!(branch().as_deref(), Some("d/shop-i12"));
        // A done -3 and a working -2 (taken later): the working one.
        save(&home, "shop-i12-3", Some(12), true, false);
        save(&home, "shop-i12-2", Some(12), false, false);
        assert_eq!(branch().as_deref(), Some("d/shop-i12-2"));
        // -2 released: the highest of the rest.
        save(&home, "shop-i12-2", Some(12), false, true);
        assert_eq!(branch().as_deref(), Some("d/shop-i12-3"));
        // A written task whose words make the same id, without the issue,
        // is not the issue's cook.
        save(&home, "shop-i12-4", None, false, false);
        assert_eq!(branch().as_deref(), Some("d/shop-i12-3"));
    }

    #[test]
    fn the_latest_attempt_is_the_highest_working_else_the_highest() {
        assert_eq!(latest_attempt::<&str>([]), None);
        assert_eq!(
            latest_attempt([(1, false, "a"), (3, false, "c"), (2, false, "b")]),
            Some("c")
        );
        assert_eq!(
            latest_attempt([(1, false, "a"), (3, false, "c"), (2, true, "b")]),
            Some("b")
        );
        assert_eq!(latest_attempt([(4, true, "d"), (2, true, "b")]), Some("d"));
    }

    #[test]
    fn slugify_keeps_whole_words_under_the_limit() {
        assert_eq!(
            slugify("Minimum call open period, checked at publication", 32),
            "minimum-call-open-period-checked"
        );
        assert_eq!(slugify("CSV export!", 32), "csv-export");
    }

    #[test]
    fn slugify_empty_and_tiny_limit() {
        assert_eq!(slugify("", 32), "");
        assert_eq!(slugify("Supercalifragilistic", 5), "");
    }

    #[test]
    fn deps_in_body_reads_depends_on_lines_only() {
        let body = "Intro mentions #9\n**Depends on:** #103 and #7\ndepends on #12\nNot this #4";
        assert_eq!(deps_in_body(body), [103, 7, 12]);
        assert_eq!(deps_in_body("nothing here"), [] as [u64; 0]);
    }

    #[test]
    fn exclude_add_is_idempotent_and_fails_outside_git() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(exclude_add(tmp.path(), "/.kr-report.md").is_err());
        run("git", &["init", "-q"], Some(tmp.path())).unwrap_or_else(|e| unreachable!("{e}"));
        exclude_add(tmp.path(), "/.kr-report.md").unwrap_or_else(|e| unreachable!("{e}"));
        exclude_add(tmp.path(), "/.kr-report.md").unwrap_or_else(|e| unreachable!("{e}"));
        let text = fs::read_to_string(tmp.path().join(".git/info/exclude")).unwrap_or_default();
        assert_eq!(text.matches("/.kr-report.md").count(), 1);
    }

    fn git_in(dir: &Path, args: &[&str]) {
        run("git", args, Some(dir)).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn default_base_without_origin_is_the_current_branch() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        git_in(tmp.path(), &["init", "-q", "-b", "trunk"]);
        assert!(!has_origin(tmp.path()));
        assert_eq!(default_base(tmp.path()), "trunk");
    }

    #[test]
    fn default_base_with_origin_falls_back_to_origin_main() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        git_in(tmp.path(), &["init", "-q", "-b", "trunk"]);
        git_in(
            tmp.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://git.example.org/team/app.git",
            ],
        );
        assert!(has_origin(tmp.path()));
        assert_eq!(default_base(tmp.path()), "origin/main");
    }

    #[test]
    fn has_origin_is_false_outside_git() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!has_origin(tmp.path()));
        assert_eq!(default_base(tmp.path()), "HEAD");
    }
}
