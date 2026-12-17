//! The repository a command works on: git, `gh`, branches and worktrees.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use kitchn_core::{Home, TaskId};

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

/// A checkout and the GitHub repository behind it.
#[derive(Debug, Clone)]
pub struct Repo {
    /// The main checkout.
    pub root: PathBuf,
    /// Its folder name, used in task ids and session names.
    pub name: String,
    /// `owner/name` on GitHub.
    pub slug: String,
}

impl Repo {
    /// The checkout containing `dir`, and its GitHub name from `gh`.
    pub fn resolve(dir: &Path) -> Result<Self> {
        let root = run("git", &["rev-parse", "--show-toplevel"], Some(dir))
            .with_context(|| format!("not a git checkout: {}", dir.display()))?;
        let root = PathBuf::from(root.trim());
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .context("checkout has no folder name")?
            .to_owned();
        crate::account::use_project(&kitchn_core::Home::from_env()?, &name)?;
        let slug = run(
            "gh",
            &[
                "repo",
                "view",
                "--json",
                "nameWithOwner",
                "-q",
                ".nameWithOwner",
            ],
            Some(&root),
        )
        .context("gh cannot resolve the repository")?
        .trim()
        .to_owned();
        Ok(Self { root, name, slug })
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

    /// `origin/HEAD`'s branch, else `origin/main`.
    pub fn default_base(&self) -> String {
        self.git(&["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"])
            .map(|s| s.trim().to_owned())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "origin/main".into())
    }

    /// Open issues this issue waits on: GitHub's "blocked by" links, else
    /// "Depends on: #N" lines in its body that name open issues.
    pub fn issue_deps(&self, issue: u64, body: &str) -> Vec<u64> {
        let path = format!("repos/{}/issues/{issue}/dependencies/blocked_by", self.slug);
        let linked: Vec<u64> = probe(
            "gh",
            &[
                "api",
                &path,
                "--jq",
                ".[] | select(.state == \"open\") | .number",
            ],
            None,
        )
        .map(|t| t.lines().filter_map(|l| l.trim().parse().ok()).collect())
        .unwrap_or_default();
        let mut deps = if linked.is_empty() {
            deps_in_body(body)
                .into_iter()
                .filter(|d| {
                    probe(
                        "gh",
                        &[
                            "issue",
                            "view",
                            &d.to_string(),
                            "-R",
                            &self.slug,
                            "--json",
                            "state",
                            "--jq",
                            ".state",
                        ],
                        None,
                    )
                    .is_some_and(|s| s.trim() == "OPEN")
                })
                .collect()
        } else {
            linked
        };
        deps.sort_unstable();
        deps.dedup();
        deps
    }

    /// The unmerged branch holding work for an issue: its open cook task's
    /// branch, else the head of an open pull request that closes it.
    pub fn issue_branch(&self, home: &Home, issue: u64) -> Option<String> {
        let id = TaskId::new(&format!("{}-i{issue}", self.name)).ok()?;
        if let Ok(m) = home.load(&id)
            && m.is_open()
            && let Some(b) = m.branch
        {
            return Some(b);
        }
        let pr = probe(
            "gh",
            &[
                "issue",
                "view",
                &issue.to_string(),
                "-R",
                &self.slug,
                "--json",
                "closedByPullRequestsReferences",
                "--jq",
                "[.closedByPullRequestsReferences[] | .number][0] // empty",
            ],
            None,
        )?;
        let pr = pr.trim();
        if pr.is_empty() {
            return None;
        }
        probe(
            "gh",
            &[
                "pr",
                "view",
                pr,
                "-R",
                &self.slug,
                "--json",
                "state,headRefName",
                "--jq",
                "select(.state == \"OPEN\") | .headRefName",
            ],
            None,
        )
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
