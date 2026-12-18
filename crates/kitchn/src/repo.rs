//! The repository a command works on: git, its code host, branches and worktrees.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, TaskId};

use crate::code_host::CodeHost;

/// Runs a program and returns its standard output.
pub fn run(program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String> {
    // gh runs as the project's account once one is chosen (account::use_project).
    let mut cmd = if program == "gh" {
        Command::new(crate::account::gh_program())
    } else {
        Command::new(program)
    };
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let out = cmd.output().with_context(|| format!("running {program}"))?;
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
    /// latest open cook (a re-cook's `-2`, `-3` … over the first), else the
    /// head of an open pull request that closes it.
    pub fn issue_branch(&self, home: &Home, issue: u64) -> Option<String> {
        latest_open_branch(home, &self.name, &format!("i{issue}"))
            .or_else(|| self.host.closing_branch(issue))
    }
}

/// The most suffixes a brief's cooks take (`-2` to `-99`).
pub const MAX_SUFFIX: u32 = 99;

/// Every task id a brief's cooks can take, with its suffix: `name-key`
/// (suffix empty), then `name-key-2` to `name-key-99`.
///
/// # Errors
/// When `name-key` is not a task id.
pub fn attempts(name: &str, key: &str) -> Result<Vec<(String, TaskId)>> {
    std::iter::once(String::new())
        .chain((2..=MAX_SUFFIX).map(|n| format!("-{n}")))
        .map(|suffix| {
            let id = TaskId::new(&format!("{name}-{key}{suffix}"))?;
            Ok((suffix, id))
        })
        .collect()
}

/// The branch of the latest open cook among a brief's attempts.
fn latest_open_branch(home: &Home, name: &str, key: &str) -> Option<String> {
    attempts(name, key)
        .ok()?
        .into_iter()
        .rev()
        .filter_map(|(_, id)| home.load(&id).ok())
        .find(|m| m.is_open() && m.branch.is_some())
        .and_then(|m| m.branch)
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
        // As bash `kr` counted: the slug so far, dashes included, plus the word.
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
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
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
    fs::write(&path, text).with_context(|| format!("writing {}", path.display()))
}

/// Whether a program is on `PATH`.
/// The first `program` on PATH, skipping kitchn's own gh wrappers.
pub fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(program))
        .find(|p| {
            p.is_file()
                && !std::fs::read(p).is_ok_and(|b| b.starts_with(b"#!/bin/sh\n# kitchn: gh as"))
        })
}

pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// A cook's worktree on a new branch. With git-cow it is a copy-on-write clone
/// of a warm extra checkout, so build output costs no disk until a build changes
/// it; `KR_NO_COW=1` makes a plain worktree.
pub fn cook_worktree(repo: &Repo, path: &Path, branch: &str, base: &str) -> Result<()> {
    let p = path.display().to_string();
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

    fn cook(home: &Home, id: &str, branch: &str, released: bool) {
        let m = kitchn_core::TaskMeta {
            id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            role: kitchn_core::Role::Cook,
            repo: "o/shop".into(),
            root: "/src/shop".into(),
            worktree: None,
            agent: kitchn_core::Agent::Claude,
            window: None,
            block: None,
            issue: Some(12),
            pr: None,
            branch: Some(branch.into()),
            subject: None,
            created_at: None,
            released_at: released.then(|| "2026-12-18T10:00:00Z".to_owned()),
            done: None,
            extra: std::collections::BTreeMap::new(),
        };
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn a_re_cooked_issue_stacks_on_its_latest_open_cook() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        assert_eq!(latest_open_branch(&home, "shop", "i12"), None);
        cook(&home, "shop-i12", "d/first", false);
        assert_eq!(
            latest_open_branch(&home, "shop", "i12").as_deref(),
            Some("d/first")
        );
        // A re-cook: the first is settled but kept; -2 is the current one.
        cook(&home, "shop-i12-2", "d/first-2", false);
        assert_eq!(
            latest_open_branch(&home, "shop", "i12").as_deref(),
            Some("d/first-2")
        );
        // The first released: -2 still found.
        cook(&home, "shop-i12", "d/first", true);
        assert_eq!(
            latest_open_branch(&home, "shop", "i12").as_deref(),
            Some("d/first-2")
        );
        // -2 released too: nothing open.
        cook(&home, "shop-i12-2", "d/first-2", true);
        assert_eq!(latest_open_branch(&home, "shop", "i12"), None);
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
        assert!(deps_in_body("nothing here").is_empty());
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
