//! Passing check runs kitchn executed itself, kept in the house so a later
//! landing of the same tree with the same check inputs does not run them
//! again. Only [`crate::land`]'s own run in its clean checkout is recorded,
//! and only when it passed: a cook's report never is, nor a failure.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use kitchn_core::Home;
use serde::{Deserialize, Serialize};

/// The most passing runs kept for one tree, the newest.
const KEPT_PER_TREE: usize = 8;

/// What a check run's result depends on besides the environment kitchn
/// scrubs: a run counts for another only when all of it is the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckInputs {
    /// The workspace's [`stamp`]: the tree a commit of its content has.
    pub tree: String,
    /// The command run: `just check`, or `sh -c <checkCommand>`.
    pub command: String,
    /// `rustc -V` in the checkout, or why it gave nothing.
    pub rustc: String,
    /// The blob id of `Cargo.lock` in the tree, when it has one.
    pub lockfile: Option<String>,
    /// The hash of the environment the checks run with ([`env_hash`]):
    /// a variable changed (`RUSTFLAGS`, `PATH`) is another run.
    pub env: String,
}

/// A hash of `env`, sorted, computed by git in `dir`: the values stay out
/// of the house, and any change gives another hash.
///
/// # Errors
/// When git cannot hash it.
pub fn env_hash(dir: &Path, env: &[(std::ffi::OsString, std::ffi::OsString)]) -> Result<String> {
    use std::io::Write as _;
    let mut pairs: Vec<Vec<u8>> = env
        .iter()
        .map(|(n, v)| {
            let mut b = n.as_encoded_bytes().to_vec();
            b.push(b'=');
            b.extend_from_slice(v.as_encoded_bytes());
            b
        })
        .collect();
    pairs.sort();
    let mut child = Command::new("git")
        .args(["hash-object", "--stdin"])
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("running git hash-object")?;
    {
        let mut input = child.stdin.take().context("git hash-object's input")?;
        for p in &pairs {
            input
                .write_all(p)
                .context("hashing the check environment")?;
            input
                .write_all(b"\0")
                .context("hashing the check environment")?;
        }
    }
    let out = child
        .wait_with_output()
        .context("running git hash-object")?;
    if !out.status.success() {
        bail!(
            "git hash-object failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The stamp of the workspace at `dir`: the tree hash a commit of every
/// file there would have, `.git` and gitignored files left out, whatever
/// is staged or committed. Git computes it in a temporary index, so the
/// workspace's own index is untouched and a check run before a commit and
/// a landing of that commit share one stamp; a squash, reword or re-sign
/// that leaves the files as they were keeps it.
///
/// # Errors
/// When git cannot read the workspace.
pub fn stamp(dir: &Path) -> Result<String> {
    let tmp = tempfile::tempdir().context("making a temporary index")?;
    let index = tmp.path().join("index");
    let git = |args: &[&str]| -> Result<String> {
        let mut cmd = Command::new("git");
        cmd.args(args)
            .env("GIT_INDEX_FILE", &index)
            .current_dir(dir);
        let out = kitchn_core::child::output(&mut cmd, crate::repo::RUN_LIMIT)
            .with_context(|| format!("running git {}", args.join(" ")))?;
        if !out.status.success() {
            bail!(
                "git {} failed in {}: {}",
                args.join(" "),
                dir.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    git(&["add", "-A", "."])?;
    git(&["write-tree"])
}

/// One passing run kitchn executed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    /// What it ran on.
    pub inputs: CheckInputs,
    /// When it passed (UTC).
    pub at: String,
    /// Its id: the task it landed and when.
    pub run: String,
}

impl CheckRun {
    /// A passing run of `inputs` for `task`, now.
    #[must_use]
    pub fn now(inputs: CheckInputs, task: &str) -> Self {
        let at = crate::util::now_utc();
        let run = format!("{task}@{at}");
        Self { inputs, at, run }
    }

    /// The line a landing that skips the checks says.
    #[must_use]
    pub fn said(&self) -> String {
        format!(
            "checks passed on this tree at {} (run {})",
            self.at, self.run
        )
    }
}

/// Where `tree`'s passing runs are kept.
fn path(home: &Home, tree: &str) -> PathBuf {
    home.root().join("checks").join(format!("{tree}.json"))
}

/// `tree`'s passing runs; a file that does not read is warned about and
/// read as none, so the checks run again rather than land unchecked.
fn runs(home: &Home, tree: &str) -> Vec<CheckRun> {
    let p = path(home, tree);
    let Ok(text) = fs::read_to_string(&p) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        crate::human::warn(&format!(
            "{} does not read ({e}): the checks run again",
            p.display()
        ));
        Vec::new()
    })
}

/// The newest passing run with exactly `inputs`, if kitchn recorded one.
#[must_use]
pub fn passed(home: &Home, inputs: &CheckInputs) -> Option<CheckRun> {
    runs(home, &inputs.tree)
        .into_iter()
        .rev()
        .find(|r| &r.inputs == inputs)
}

/// Keeps `run`, a pass kitchn just executed, with its tree's last few.
///
/// # Errors
/// When the house cannot be written.
pub fn record(home: &Home, run: &CheckRun) -> Result<()> {
    let p = path(home, &run.inputs.tree);
    let mut all: Vec<CheckRun> = runs(home, &run.inputs.tree)
        .into_iter()
        .filter(|r| r.inputs != run.inputs)
        .collect();
    all.push(run.clone());
    let skip = all.len().saturating_sub(KEPT_PER_TREE);
    let kept: Vec<&CheckRun> = all.iter().skip(skip).collect();
    let dir = p.parent().context("a check record has a folder")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    // A name of its own: two tasks landing together may share a tree.
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("writing in {}", dir.display()))?;
    std::io::Write::write_all(&mut tmp, serde_json::to_string_pretty(&kept)?.as_bytes())
        .with_context(|| format!("writing {}", tmp.path().display()))?;
    tmp.persist(&p)
        .with_context(|| format!("writing {}", p.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> CheckInputs {
        CheckInputs {
            tree: "a".repeat(40),
            command: "just check".into(),
            rustc: "rustc 1.98.0".into(),
            lockfile: Some("b".repeat(40)),
            env: "e".repeat(40),
        }
    }

    fn home() -> (tempfile::TempDir, Home) {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        (tmp, home)
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn a_workspace_stamp_is_the_tree_its_commit_gets() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let d = tmp.path();
        git(d, &["init", "-q"]);
        fs::write(d.join(".gitignore"), "target/\n").unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(d.join("a.txt"), "a\n").unwrap_or_else(|e| unreachable!("{e}"));
        fs::create_dir_all(d.join("target")).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(d.join("target/out"), "x").unwrap_or_else(|e| unreachable!("{e}"));
        // Uncommitted and unstaged: the stamp is still the content's tree.
        let before = stamp(d).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(
            git(d, &["status", "--porcelain"]).lines().count(),
            2,
            "index untouched"
        );
        git(d, &["add", "-A"]);
        git(d, &["commit", "-q", "-m", "one"]);
        assert_eq!(before, git(d, &["rev-parse", "HEAD^{tree}"]));
        // Ignored output changes nothing; any other file does.
        fs::write(d.join("target/out"), "y").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(stamp(d).unwrap_or_else(|e| unreachable!("{e:#}")), before);
        fs::write(d.join("b.txt"), "b\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_ne!(stamp(d).unwrap_or_else(|e| unreachable!("{e:#}")), before);
        // Not a repository: an error, not a stamp.
        let bare = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        assert!(stamp(bare.path()).is_err());
    }

    #[test]
    fn the_env_hash_follows_every_value_and_not_the_order() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let pairs = |v: &[(&str, &str)]| -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
            v.iter().map(|(n, v)| ((*n).into(), (*v).into())).collect()
        };
        let h = |v| env_hash(tmp.path(), &pairs(v)).unwrap_or_else(|e| unreachable!("{e:#}"));
        let a = h(&[("KEEP_ME", "yes"), ("PATH", "/bin")]);
        assert_eq!(a.len(), 40);
        assert_eq!(a, h(&[("PATH", "/bin"), ("KEEP_ME", "yes")]), "order");
        assert_ne!(a, h(&[("KEEP_ME", "no"), ("PATH", "/bin")]));
        assert_ne!(a, h(&[("PATH", "/bin")]), "a variable gone");
        assert_ne!(h(&[]), a);
        // The values themselves are not in it.
        assert!(!a.contains("yes"));
    }

    #[test]
    fn a_recorded_pass_is_found_for_the_same_inputs() {
        let (_tmp, home) = home();
        assert_eq!(passed(&home, &inputs()), None, "nothing recorded yet");
        let run = CheckRun::now(inputs(), "shop-basket");
        record(&home, &run).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(passed(&home, &inputs()), Some(run.clone()));
        assert!(run.said().starts_with("checks passed on this tree at "));
        assert!(run.said().ends_with(&format!("(run {})", run.run)));
    }

    #[test]
    fn runs_recorded_together_leave_a_file_that_reads() {
        let (tmp, home) = home();
        std::thread::scope(|s| {
            for n in 0..4 {
                let home = &home;
                s.spawn(move || {
                    let mut i = inputs();
                    i.command = format!("check {n}");
                    record(home, &CheckRun::now(i, "t")).unwrap_or_else(|e| unreachable!("{e:#}"));
                });
            }
        });
        // Some may have replaced others; what is there is whole.
        assert_ne!(runs(&home, &inputs().tree), [] as [CheckRun; 0]);
        let left = fs::read_dir(tmp.path().join("checks"))
            .unwrap_or_else(|e| unreachable!("{e}"))
            .count();
        assert_eq!(left, 1, "no temporary file stays");
    }

    #[test]
    fn any_input_changed_is_a_miss() {
        let (_tmp, home) = home();
        record(&home, &CheckRun::now(inputs(), "t")).unwrap_or_else(|e| unreachable!("{e:#}"));
        let changes: [fn(&mut CheckInputs); 6] = [
            |i| i.env = "f".repeat(40),
            |i| i.tree = "c".repeat(40),
            |i| i.command = "sh -c make test".into(),
            |i| i.rustc = "rustc 1.99.0".into(),
            |i| i.lockfile = Some("d".repeat(40)),
            |i| i.lockfile = None,
        ];
        for change in changes {
            let mut other = inputs();
            change(&mut other);
            assert_eq!(passed(&home, &other), None, "{other:?}");
        }
    }

    #[test]
    fn a_tree_keeps_its_newest_runs_and_a_bad_file_is_a_miss() {
        let (_tmp, home) = home();
        for n in 0..KEPT_PER_TREE + 3 {
            let mut i = inputs();
            i.rustc = format!("rustc 1.{n}.0");
            record(&home, &CheckRun::now(i, "t")).unwrap_or_else(|e| unreachable!("{e:#}"));
        }
        assert_eq!(runs(&home, &inputs().tree).len(), KEPT_PER_TREE);
        let mut oldest = inputs();
        oldest.rustc = "rustc 1.0.0".into();
        assert_eq!(passed(&home, &oldest), None, "dropped");
        fs::write(path(&home, &inputs().tree), "{not json").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(passed(&home, &inputs()), None);
    }
}
