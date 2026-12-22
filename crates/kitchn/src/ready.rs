//! Ready to land: a finished cook whose branch fast-forwards its target,
//! with every commit signed and committed by the project's identity. The
//! watcher runs `kitchn ready <task>` when a cook finishes; its sous-chef
//! is told once per head, and the board shows "ready to land".
//!
//! Read only: kitchn fetches nothing, writes nothing to git and never lands
//! on its own; landing stays the sous-chef's, with the owner's approval.

use std::path::Path;

use anyhow::Result;
use kitchn_core::{Home, RexCli, Role, TaskId, TaskMeta, TaskState};

use crate::outbox::{Key, Sender, Source};

/// The record's mark: the head found ready to land (full SHA).
pub const READY_HEAD: &str = "ready_head";

/// The record's mark: the commit its target was at then (full SHA).
pub const READY_TARGET: &str = "ready_target";

/// The most commits a branch ready to land may add: a longer one is never
/// called ready, since not all of it would be checked.
const MAX_COMMITS: usize = 500;

/// A branch ready to land.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    /// The branch's head.
    pub head: String,
    /// The ref it fast-forwards.
    pub target: String,
    /// The commit that ref is at.
    pub target_sha: String,
    /// How many commits it adds.
    pub commits: usize,
    /// The identity that signed and committed them.
    pub email: String,
}

/// How many commits `log` lists when each is signed (`%G?` G, or U: good,
/// of unknown validity) by a key whose identity names `email` (`%GS`:
/// the allowed signer's principal, or a GPG key's user id) and committed
/// as `email`; `None` when one is not, or there are none or too many.
/// `log` is `git log --format=%H%x09%G?%x09%ce%x09%GS`.
fn commits_ok(log: &str, email: &str) -> Option<usize> {
    let mut n = 0_usize;
    let email = email.to_ascii_lowercase();
    for line in log.lines().filter(|l| !l.trim().is_empty()) {
        let mut parts = line.split('\t');
        let (_, Some(sig), Some(committer), Some(signer)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        let signer = signer.to_ascii_lowercase();
        let signer_is = signer == email || signer.contains(&format!("<{email}>"));
        if !matches!(sig, "G" | "U") || !committer.eq_ignore_ascii_case(&email) || !signer_is {
            return None;
        }
        n = n.saturating_add(1);
    }
    (n > 0 && n <= MAX_COMMITS).then_some(n)
}

fn git(wt: &Path, args: &[&str]) -> Option<String> {
    crate::repo::run("git", args, Some(wt))
        .ok()
        .map(|s| s.trim().to_owned())
}

/// The ref `base` names locally: `origin/<base>` when there is one, else
/// `base` itself.
fn target_ref(wt: &Path, base: &str) -> Option<String> {
    let remote = if base.starts_with("origin/") {
        None
    } else {
        Some(format!("origin/{base}"))
    };
    remote
        .into_iter()
        .chain(std::iter::once(base.to_owned()))
        .find(|r| {
            git(
                wt,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{r}^{{commit}}"),
                ],
            )
            .is_some_and(|h| !h.is_empty())
        })
}

/// Whether `meta`'s branch is ready to land, read from git in its worktree.
/// `None` when it is not, or cannot be read.
#[must_use]
pub fn check(meta: &TaskMeta) -> Option<Ready> {
    let wt = meta.worktree.as_deref()?;
    let branch = meta.branch.as_deref()?;
    let base = meta.extra_str("base")?;
    let target = target_ref(wt, &base)?;
    let head = crate::pipeline::branch_head(wt, Some(branch))?;
    let ff = crate::repo::run(
        "git",
        &["merge-base", "--is-ancestor", &target, &head],
        Some(wt),
    )
    .is_ok();
    if !ff {
        return None;
    }
    let email = git(wt, &["config", "user.email"]).filter(|e| !e.is_empty())?;
    let log = git(
        wt,
        &[
            "log",
            // One past the limit, so a longer branch is seen as such.
            &format!("--max-count={}", MAX_COMMITS.saturating_add(1)),
            "--format=%H%x09%G?%x09%ce%x09%GS",
            &format!("{target}..{head}"),
        ],
    )?;
    let commits = commits_ok(&log, &email)?;
    let target_sha = git(wt, &["rev-parse", "--verify", "--quiet", &target])?;
    Some(Ready {
        head,
        target,
        target_sha,
        commits,
        email,
    })
}

/// The line for the sous-chef.
#[must_use]
pub fn line(meta: &TaskMeta, ready: &Ready) -> String {
    let id = &meta.id;
    let branch = meta.branch.as_deref().unwrap_or_default();
    let short: String = ready.head.chars().take(8).collect();
    let n = ready.commits;
    let s = if n == 1 { "" } else { "s" };
    format!(
        "kitchn: {id} is ready to land: {branch} at {short} fast-forwards {}, {n} commit{s} signed by {}, its last order done. Take it through kitchn land now, as your brief says; kitchn lands nothing on its own.",
        ready.target, ready.email
    )
}

/// The key a ready head is told under: once per task and head.
///
/// # Errors
/// Never in practice: the key is hex digits.
pub fn key(task: &TaskId, head: &str) -> Result<Key> {
    Key::once(&format!("ready\0{task}\0{head}"))
}

/// Whether the board shows `meta` ready to land in `state`: finished, not
/// settled, its branch and its target still where they were when it was
/// found ready (`heads` reads them: branch head, target commit).
#[must_use]
pub fn shown_with(
    meta: &TaskMeta,
    state: &TaskState,
    heads: impl FnOnce(&TaskMeta) -> Option<(String, String)>,
) -> bool {
    let (Some(head), Some(target)) = (meta.extra_str(READY_HEAD), meta.extra_str(READY_TARGET))
    else {
        return false;
    };
    *state == TaskState::Done
        && !crate::lane::record_settles(meta)
        && heads(meta).is_some_and(|(h, t)| h == head && t == target)
}

/// [`shown_with`], read from git in the cook's worktree.
#[must_use]
pub fn shown(meta: &TaskMeta, state: &TaskState) -> bool {
    shown_with(meta, state, |m| {
        let wt = m.worktree.as_deref()?;
        let head = crate::pipeline::branch_head(wt, m.branch.as_deref())?;
        let target = target_ref(wt, &m.extra_str("base")?)?;
        Some((
            head,
            git(wt, &["rev-parse", "--verify", "--quiet", &target])?,
        ))
    })
}

/// `kitchn ready <task>`: when the cook has finished and its branch is
/// ready to land, records the head and tells its sous-chef once; else
/// clears the mark.
///
/// # Errors
/// When the task or its state cannot be read, or the record not written.
pub fn run(task: &str) -> Result<()> {
    let home = Home::from_env()?;
    let id = TaskId::new(task)?;
    let meta = home.load(&id)?;
    let state = kitchn_core::observe(&home, &meta, &RexCli::from_env())?;
    let ready = (meta.role == Role::Cook && state == TaskState::Done)
        .then(|| check(&meta))
        .flatten();
    let marks = ready
        .as_ref()
        .map(|r| (r.head.clone(), r.target_sha.clone()));
    home.update(&id, |m| {
        if let Some((h, t)) = &marks {
            m.extra.insert(READY_HEAD.into(), h.clone().into());
            m.extra.insert(READY_TARGET.into(), t.clone().into());
        } else {
            m.extra.remove(READY_HEAD);
            m.extra.remove(READY_TARGET);
        }
    })?;

    let Some(ready) = ready else {
        println!("{id} is not ready to land");
        return Ok(());
    };
    let text = line(&meta, &ready);
    crate::sous::tell_once(
        &meta.root,
        &key(&id, &ready.head)?,
        &Sender::Kitchn(Source::Run),
        &text,
    )?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_in(dir: &Path, args: &[&str]) -> String {
        crate::repo::run("git", args, Some(dir))
            .unwrap_or_else(|e| unreachable!("git {args:?}: {e}"))
            .trim()
            .to_owned()
    }

    fn cook(wt: &Path) -> TaskMeta {
        serde_json::from_value(serde_json::json!({
            "id": "acme-1", "role": "cook", "repo": "o/r", "root": "/r", "agent": "claude",
            "worktree": wt, "branch": "dana/feature", "base": "main",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// A repository on `main` and a branch `dana/feature` with one commit,
    /// committed by `committer`; commits are unsigned (no key in tests).
    fn repo(dir: &Path, committer: &str) {
        git_in(dir, &["init", "-q", "-b", "main"]);
        git_in(dir, &["config", "user.name", "Dana"]);
        git_in(dir, &["config", "user.email", "dana@acme.test"]);
        git_in(dir, &["config", "commit.gpgsign", "false"]);
        git_in(dir, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git_in(dir, &["checkout", "-q", "-b", "dana/feature"]);
        let id = format!("user.email={committer}");
        git_in(
            dir,
            &["-c", &id, "commit", "-q", "--allow-empty", "-m", "feat: x"],
        );
    }

    #[test]
    fn a_signed_fast_forward_by_the_project_identity_is_ready() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let dir = tmp.path().join("repo");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        let key = tmp.path().join("key");
        crate::repo::run(
            "ssh-keygen",
            &[
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "test",
                "-f",
                &key.to_string_lossy(),
            ],
            None,
        )
        .unwrap_or_else(|e| unreachable!("ssh-keygen: {e}"));
        let public = std::fs::read_to_string(key.with_extension("pub"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let signers = tmp.path().join("allowed_signers");
        std::fs::write(&signers, format!("dana@acme.test {public}"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        repo(&dir, "dana@acme.test");
        for (k, v) in [
            ("gpg.format", "ssh".to_owned()),
            ("user.signingkey", key.display().to_string()),
            ("gpg.ssh.allowedSignersFile", signers.display().to_string()),
        ] {
            git_in(&dir, &["config", k, &v]);
        }
        git_in(
            &dir,
            &[
                "commit",
                "-q",
                "-S",
                "--amend",
                "--allow-empty",
                "-m",
                "feat: x",
            ],
        );
        let head = git_in(&dir, &["rev-parse", "dana/feature"]);
        assert_eq!(
            check(&cook(&dir)),
            Some(Ready {
                head,
                target: "main".into(),
                target_sha: git_in(&dir, &["rev-parse", "main"]),
                commits: 1,
                email: "dana@acme.test".into(),
            })
        );
        // Signed by another key, still committed as dana: not ready.
        let other = tmp.path().join("other");
        crate::repo::run(
            "ssh-keygen",
            &[
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "o",
                "-f",
                &other.to_string_lossy(),
            ],
            None,
        )
        .unwrap_or_else(|e| unreachable!("ssh-keygen: {e}"));
        let other_pub = std::fs::read_to_string(other.with_extension("pub"))
            .unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(
            &signers,
            format!("dana@acme.test {public}mallory@acme.test {other_pub}"),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let signing = format!("user.signingkey={}", other.display());
        git_in(
            &dir,
            &[
                "-c",
                &signing,
                "commit",
                "-q",
                "-S",
                "--amend",
                "--allow-empty",
                "-m",
                "feat: x",
            ],
        );
        assert_eq!(check(&cook(&dir)), None);
    }

    #[test]
    fn signed_commits_by_the_project_identity_are_required() {
        let email = "dana@acme.test";
        let good =
            "a\tG\tdana@acme.test\tdana@acme.test\nb\tU\tDANA@acme.test\tDana <dana@acme.test>\n";
        assert_eq!(commits_ok(good, email), Some(2));
        for (log, why) in [
            ("a\tN\tdana@acme.test\t\n", "unsigned"),
            ("a\tB\tdana@acme.test\tdana@acme.test\n", "bad signature"),
            (
                "a\tG\tother@acme.test\tdana@acme.test\n",
                "another committer",
            ),
            (
                "a\tG\tdana@acme.test\tother@acme.test\n",
                "signed by another key",
            ),
            (
                "a\tG\tdana@acme.test\tmallory-dana@acme.test\n",
                "a look-alike signer",
            ),
            ("a\tG\tdana@acme.test\n", "no signer column"),
            ("", "nothing to land"),
            ("garbage", "unreadable"),
        ] {
            assert_eq!(commits_ok(log, email), None, "{why}");
        }
        let line = "a\tG\tdana@acme.test\tdana@acme.test\n";
        assert_eq!(
            commits_ok(&line.repeat(MAX_COMMITS), email),
            Some(MAX_COMMITS)
        );
        assert_eq!(
            commits_ok(&line.repeat(MAX_COMMITS + 1), email),
            None,
            "past the limit, not every commit was looked at"
        );
    }

    #[test]
    fn an_unsigned_or_diverged_branch_is_not_ready_and_nothing_is_written() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let dir = tmp.path();
        repo(dir, "dana@acme.test");
        let before = git_in(dir, &["rev-parse", "dana/feature"]);
        // Fast-forwards main, but its commit is unsigned.
        assert_eq!(check(&cook(dir)), None);
        // main moved: no fast-forward either.
        git_in(dir, &["checkout", "-q", "main"]);
        git_in(dir, &["commit", "-q", "--allow-empty", "-m", "other"]);
        assert_eq!(check(&cook(dir)), None);
        assert_eq!(
            git_in(dir, &["rev-parse", "dana/feature"]),
            before,
            "read only"
        );
        // No base recorded: nothing to compare against.
        let mut no_base = cook(dir);
        no_base.extra.remove("base");
        assert_eq!(check(&no_base), None);
    }

    #[test]
    fn the_notice_names_the_head_target_and_identity_once_per_head() {
        let meta = cook(Path::new("/w"));
        let ready = Ready {
            head: "0123456789abcdef0123456789abcdef01234567".into(),
            target: "origin/main".into(),
            target_sha: "f".repeat(40),
            commits: 3,
            email: "dana@acme.test".into(),
        };
        assert_eq!(
            line(&meta, &ready),
            "kitchn: acme-1 is ready to land: dana/feature at 01234567 fast-forwards origin/main, 3 commits signed by dana@acme.test, its last order done. Take it through kitchn land now, as your brief says; kitchn lands nothing on its own."
        );
        let id = meta.id.clone();
        assert_eq!(key(&id, &ready.head).ok(), key(&id, &ready.head).ok());
        assert_ne!(key(&id, &ready.head).ok(), key(&id, "other").ok());
    }

    #[test]
    fn the_board_shows_it_only_while_branch_and_target_stay_put() {
        let mut meta = cook(Path::new("/w"));
        let at = |h: &str, t: &str| {
            let (h, t) = (h.to_owned(), t.to_owned());
            move |_: &TaskMeta| Some((h, t))
        };
        assert!(
            !shown_with(&meta, &TaskState::Done, at("h", "t")),
            "no mark"
        );
        meta.extra.insert(READY_HEAD.into(), "h".into());
        meta.extra.insert(READY_TARGET.into(), "t".into());
        assert!(shown_with(&meta, &TaskState::Done, at("h", "t")));
        assert!(
            !shown_with(&meta, &TaskState::Done, at("h2", "t")),
            "branch moved"
        );
        assert!(
            !shown_with(&meta, &TaskState::Done, at("h", "t2")),
            "target moved"
        );
        assert!(!shown_with(&meta, &TaskState::Done, |_| None), "unreadable");
        assert!(
            !shown_with(&meta, &TaskState::Working, at("h", "t")),
            "new work"
        );
        meta.done = Some(kitchn_core::MarkedDone {
            at: "2026-12-21T10:00:00Z".into(),
            why: "landed".into(),
        });
        assert!(
            !shown_with(&meta, &TaskState::Done, at("h", "t")),
            "settled"
        );
    }
}
