//! Writing a task's activity feed: `kitchn ping`, and the events kitchn's own
//! commands record. Every entry notes the worktree's commit, as a checkpoint.

use std::path::Path;

use anyhow::{Context, Result};
use kitchn_core::{Activity, ActivityKind, Home, TaskId, TaskMeta, record_activity};

use crate::repo::probe;

/// The worktree's short commit and whether it has uncommitted changes.
fn checkpoint(worktree: &Path) -> Option<(String, bool)> {
    let head = probe("git", &["rev-parse", "--short", "HEAD"], Some(worktree))?;
    let dirty = probe(
        "git",
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=no",
        ],
        Some(worktree),
    )
    .is_some_and(|s| !s.trim().is_empty());
    Some((head.trim().to_owned(), dirty))
}

/// Records `text` in `meta`'s feed, to the millisecond (tidy orders it
/// against a done mark within its second). Never fails the caller: a feed
/// is a record, not a step; an error is only reported on stderr.
pub fn note(home: &Home, meta: &TaskMeta, kind: ActivityKind, text: &str) {
    note_entry(
        home,
        meta,
        Activity::new(&kitchn_core::now_utc_millis(), kind, text),
    );
}

/// Records `entry`, with the worktree's commit as its checkpoint. Never fails
/// the caller.
fn note_entry(home: &Home, meta: &TaskMeta, mut entry: Activity) {
    if let Some((head, dirty)) = meta
        .worktree
        .as_deref()
        .filter(|w| w.is_dir())
        .and_then(checkpoint)
    {
        entry = entry.at_commit(&head, dirty);
    }
    if let Err(e) = record_activity(home, &meta.id, &entry) {
        eprintln!("kitchn: activity of {}: {e}", meta.id);
    }
}

/// `kitchn ping [--task ID] TEXT`: an agent's progress note. The task
/// defaults to `KR_TASK`, which kitchn sets in every agent's tab.
pub fn run_ping(task: Option<&str>, text: &str, next: Option<&str>) -> Result<()> {
    let home = Home::from_env()?;
    let id = match task {
        Some(t) => t.to_owned(),
        None => std::env::var("KR_TASK")
            .context("no task: pass --task, or run it in a kitchn tab (KR_TASK)")?,
    };
    if text.trim().is_empty() {
        anyhow::bail!("an empty ping says nothing; write one line on how it goes");
    }
    let meta = home.load(&TaskId::new(&id)?)?;
    // To the millisecond: tidy orders it against a `kitchn done` mark.
    let entry = Activity::new(&kitchn_core::now_utc_millis(), ActivityKind::Ping, text)
        .with_next(next.unwrap_or_default());
    note_entry(&home, &meta, entry);
    println!("noted for {id}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::recent_activity;

    fn meta(home: &Home, worktree: Option<&Path>) -> TaskMeta {
        let id = TaskId::new("r-i1").unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::create_dir_all(home.task_dir(&id)).unwrap_or_else(|e| unreachable!("{e}"));
        serde_json::from_value(serde_json::json!({
            "id": "r-i1", "role": "cook", "repo": "o/r", "root": "/r", "agent": "claude",
            "worktree": worktree.map(|w| w.display().to_string()),
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_note_in_a_git_worktree_is_a_checkpoint() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap_or_else(|e| unreachable!("{e}"));
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            crate::repo::run("git", args, Some(&wt)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        let home = Home::new(tmp.path().join("home"));
        let m = meta(&home, Some(&wt));
        note(&home, &m, ActivityKind::Ping, "plan done");
        let feed = recent_activity(&home, &m.id, 5);
        assert_eq!(feed.len(), 1);
        assert!(
            feed.first()
                .is_some_and(|a| a.head.as_ref().is_some_and(|h| h.len() >= 7) && !a.dirty)
        );
    }

    #[test]
    fn a_checkpoint_leaves_the_index_to_the_agent() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let wt = tmp.path();
        let git = |args: &[&str]| {
            crate::repo::run("git", args, Some(wt)).unwrap_or_else(|e| unreachable!("{e}"))
        };
        git(&["init", "-q"]);
        std::fs::write(wt.join("a.txt"), "a\n").unwrap_or_else(|e| unreachable!("{e}"));
        git(&["add", "a.txt"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "x",
        ]);
        // Same content, another time: the index's stat data is stale, so a
        // plain `git status` would lock the index and write it again.
        std::fs::File::options()
            .write(true)
            .open(wt.join("a.txt"))
            .and_then(|f| {
                f.set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000),
                )
            })
            .unwrap_or_else(|e| unreachable!("{e}"));
        let index = || std::fs::read(wt.join(".git/index")).unwrap_or_default();
        let before = index();

        let (head, dirty) = checkpoint(wt).unwrap_or_else(|| unreachable!("no checkpoint"));

        assert!(head.len() >= 7 && !dirty, "{head} {dirty}");
        assert_eq!(index(), before, "the index was written");
    }

    #[test]
    fn a_note_without_a_worktree_has_no_checkpoint() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = meta(&home, None);
        note(&home, &m, ActivityKind::Event, "started");
        assert_eq!(
            recent_activity(&home, &m.id, 5)
                .first()
                .map(|a| a.head.clone()),
            Some(None)
        );
    }

    #[test]
    fn empty_pings_are_refused() {
        assert!(run_ping(Some("r-i1"), "   ", None).is_err());
    }
}
