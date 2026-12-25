//! The pane to the right of a cook that follows its running jobs (`kitchn
//! job output`): opened with the cook's own pane and closed with it.
//!
//! Its block is in the cook's record. It is a view: a cook whose jobs pane
//! cannot open works all the same, and its feed says so. The watcher's job
//! sweep closes one left behind by a cook's pane that is gone (its tab
//! closed by hand).

use std::time::Duration;

use anyhow::{Context, Result};
use kitchn_core::{
    ActivityKind, BlockId, Home, HouseLock, Launch, Place, RexCli, Role, SplitDirection, TaskMeta,
};

use crate::launch::{kitchn_exe, tab_command, view_env};

/// The key of a cook's record that names its jobs pane.
const JOBS_BLOCK: &str = "jobs_block";

/// The share of the tab the jobs pane takes, in percent.
const SHARE: u8 = 35;

/// How long the cook's new pane is given to be laid out: a pane split
/// before that is split evenly.
const LAID_OUT_WAIT: Duration = Duration::from_secs(5);

/// The jobs pane `meta` records, if any.
fn recorded(meta: &TaskMeta) -> Result<Option<BlockId>> {
    meta.extra_str(JOBS_BLOCK)
        .map(|b| BlockId::new(&b))
        .transpose()
        .with_context(|| format!("{}'s jobs pane", meta.id))
}

/// When the cook's present run began, in seconds since 1970: the latest of
/// its start, fix round, recovery and reopening, less the slack of a
/// process's start time. A job it ran before this pane was up started since.
fn run_began(meta: &TaskMeta) -> Option<u64> {
    [
        meta.created_at.clone(),
        meta.extra_str(crate::fix::ROUND_STARTED_AT),
        meta.extra_str(crate::incident::RUN_STARTED_AT),
        meta.extra_str(kitchn_core::RESUMED_AT),
    ]
    .iter()
    .flatten()
    .filter_map(|at| kitchn_core::unix_from_utc(at))
    .max()
    .map(|at| at.saturating_sub(crate::procs::START_SLACK_SECS))
}

/// Opens the jobs pane of the cook `meta`, whose own pane was just opened
/// and recorded. A failure is noted, never the cook's.
pub fn open(home: &Home, rex: &RexCli, meta: &TaskMeta) {
    if let Err(e) = try_open(home, rex, meta) {
        crate::human::warn(&format!("{}'s jobs pane did not open: {e:#}", meta.id));
        crate::activity::note(
            home,
            meta,
            ActivityKind::Event,
            &format!("its jobs pane did not open: {e:#}"),
        );
    }
}

/// Under the house lock from the look at the record to the pane's place in
/// it, so nothing closes the cook's pane without seeing this one.
fn try_open(home: &Home, rex: &RexCli, meta: &TaskMeta) -> Result<()> {
    let (Some(cook), Some(window)) = (&meta.block, &meta.window) else {
        return Ok(());
    };
    rex.wait_laid_out(cook, LAID_OUT_WAIT)?;
    let lock = home.lock()?;
    let now = home.load(&meta.id)?;
    let here = now.block.as_ref() == Some(cook) && now.is_open();
    if !here || now.extra_str("closed_at").is_some() {
        return Ok(());
    }
    // The one of its last pane, when that was closed for this one.
    forget(home, rex, &lock, &now)?;
    if !rex.pane_exists(cook)? {
        // Paused or closed by hand meanwhile.
        return Ok(());
    }
    let mut follow = ["job", "output", "--task", meta.id.as_str()]
        .map(String::from)
        .to_vec();
    if let Some(since) = run_began(&now) {
        follow.extend(["--since".into(), since.to_string()]);
    }
    let pane = rex.open(&Launch {
        title: format!("jobs: {}", meta.id),
        // Not its worktree: what runs there counts as the cook's work.
        cwd: home.root().to_path_buf(),
        env: view_env(home),
        command: tab_command(&kitchn_exe(), &follow),
        place: Place::Split {
            anchor: cook.clone(),
            window: window.clone(),
            direction: SplitDirection::Right,
            ratio: SHARE,
        },
    })?;
    let saved = home.update_held(&lock, &meta.id, |m| {
        m.extra
            .insert(JOBS_BLOCK.into(), pane.block.as_str().into());
    });
    if let Err(e) = saved {
        // No record names it: it does not stay.
        rex.close_block(&pane.block)
            .with_context(|| format!("closing {}, not recorded ({e})", pane.block))?;
        return Err(e.into());
    }
    Ok(())
}

/// Closes the jobs pane `meta` records, if any. Its cook's own is closed
/// first: one Rex refuses to close keeps its view.
///
/// # Errors
/// When Rex refuses.
pub fn close(rex: &RexCli, meta: &TaskMeta) -> Result<()> {
    if let Some(block) = recorded(meta)? {
        rex.close_block(&block)
            .with_context(|| format!("closing {}'s jobs pane", meta.id))?;
    }
    Ok(())
}

/// [`close`], and its place in the record.
fn forget(home: &Home, rex: &RexCli, lock: &HouseLock, meta: &TaskMeta) -> Result<()> {
    if meta.extra.contains_key(JOBS_BLOCK) {
        close(rex, meta)?;
        home.update_held(lock, &meta.id, |m| m.extra.remove(JOBS_BLOCK))?;
    }
    Ok(())
}

/// Closes the jobs pane of `meta`, whose own pane was just closed under
/// `lock`. A failure is said on stderr and leaves it in the record, for the
/// sweep to close.
pub fn close_after(home: &Home, rex: &RexCli, lock: &HouseLock, meta: &TaskMeta) {
    if let Err(e) = forget(home, rex, lock, meta) {
        eprintln!("kitchn: {e:#}; the watcher's job sweep tries again");
    }
}

/// Closes each jobs pane whose cook's pane is gone. One Rex cannot answer
/// for stays, said on stderr, for the next sweep.
///
/// # Errors
/// When the tasks cannot be listed.
pub fn sweep(home: &Home, rex: &RexCli) -> Result<()> {
    let (tasks, _) = home.open_tasks()?;
    for meta in tasks
        .iter()
        .filter(|m| m.role == Role::Cook && m.extra.contains_key(JOBS_BLOCK))
    {
        if let Err(e) = sweep_one(home, rex, meta) {
            eprintln!("kitchn: {}'s jobs pane: {e:#}", meta.id);
        }
    }
    Ok(())
}

fn sweep_one(home: &Home, rex: &RexCli, meta: &TaskMeta) -> Result<()> {
    let gone = |m: &TaskMeta| -> Result<bool> {
        Ok(match &m.block {
            Some(b) => !rex.pane_exists(b)?,
            None => true,
        })
    };
    // Looked at without the lock first: nearly every cook's is there.
    if !gone(meta)? {
        return Ok(());
    }
    let lock = home.lock()?;
    let now = home.load(&meta.id)?;
    if gone(&now)? {
        forget(home, rex, &lock, &now)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_rex;
    use std::path::Path;

    const SIZE: &str =
        r#"  *size) echo '{"rows":40,"cols":120,"desired":[{"rows":40}]}'; exit 0 ;;"#;

    fn cook(home: &Home, extra: &serde_json::Value) -> TaskMeta {
        let mut meta = serde_json::json!({
            "id": "shop-i7", "role": "cook", "repo": "acme/shop", "root": "/src/shop",
            "agent": "claude", "window": "window:1", "block": "block:1",
        });
        if let (Some(m), Some(e)) = (meta.as_object_mut(), extra.as_object()) {
            m.extend(e.clone());
        }
        let meta: TaskMeta = serde_json::from_value(meta).unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        meta
    }

    fn jobs_block(home: &Home, meta: &TaskMeta) -> Option<String> {
        home.load(&meta.id)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .extra_str(JOBS_BLOCK)
    }

    fn line_of(dir: &Path, start: &str) -> Option<usize> {
        test_rex::calls(dir)
            .lines()
            .position(|l| l.starts_with(start))
    }

    #[test]
    fn it_opens_right_of_the_cook_in_place_of_the_last_one() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let rex = test_rex::script(
            tmp.path(),
            &format!(
                "{SIZE}\n  'block inspect'*) exit 0 ;;\n  split*) echo '{{\"block_ids\":[\"block:3\"]}}'; exit 0 ;;\n  'block ls'*) echo '{{\"blocks\":[]}}'; exit 0 ;;\n  'block close'*) exit 0 ;;"
            ),
        );
        let meta = cook(
            &home,
            &serde_json::json!({
                "jobs_block": "block:2",
                "created_at": "1970-01-01T01:00:00Z",
                "round_started_at": "1970-01-01T02:00:00Z",
            }),
        );
        open(&home, &rex, &meta);
        let calls = test_rex::calls(tmp.path());
        let split = calls
            .lines()
            .find(|l| l.starts_with("split"))
            .unwrap_or_else(|| unreachable!("{calls}"));
        assert!(
            split.contains("-b block:1 --split right --ratio 35")
                && split.contains("--focus=false")
                && split.ends_with(&format!(
                    "job output --task shop-i7 --since {}",
                    7200 - crate::procs::START_SLACK_SECS
                )),
            "{split}"
        );
        assert!(line_of(tmp.path(), "block close -s block:2") < line_of(tmp.path(), "split"));
        assert_eq!(jobs_block(&home, &meta).as_deref(), Some("block:3"));
    }

    #[test]
    fn a_split_rex_refuses_is_noted_and_leaves_the_cook() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let rex = test_rex::script(
            tmp.path(),
            &format!(
                "{SIZE}\n  'block inspect'*) exit 0 ;;\n  'block ls'*) echo '{{\"blocks\":[]}}'; exit 0 ;;"
            ),
        );
        let meta = cook(&home, &serde_json::json!({}));
        open(&home, &rex, &meta);
        assert!(line_of(tmp.path(), "split").is_some());
        assert_eq!(jobs_block(&home, &meta), None);
        let said = kitchn_core::recent_activity(&home, &meta.id, 1);
        assert!(
            said.iter()
                .any(|a| a.text.starts_with("its jobs pane did not open")),
            "{said:?}"
        );
    }

    #[test]
    fn a_cook_closed_or_moved_meanwhile_gets_none() {
        for changed in [
            serde_json::json!({"closed_at": "2026-12-24T00:00:00Z"}),
            serde_json::json!({"released_at": "2026-12-24T00:00:00Z"}),
            serde_json::json!({"block": "block:9"}),
        ] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = Home::new(tmp.path().join("kr"));
            let rex = test_rex::script(tmp.path(), SIZE);
            let before = cook(&home, &serde_json::json!({}));
            cook(&home, &changed);
            open(&home, &rex, &before);
            assert_eq!(line_of(tmp.path(), "split"), None, "{changed}");
        }
        // Its own pane gone, as a pause leaves it: none, and no failure.
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let rex = test_rex::script(
            tmp.path(),
            &format!("{SIZE}\n  'block inspect'*) exit 3 ;;"),
        );
        let meta = cook(&home, &serde_json::json!({}));
        open(&home, &rex, &meta);
        assert_eq!(line_of(tmp.path(), "split"), None);
        assert_eq!(
            kitchn_core::recent_activity(&home, &meta.id, 1),
            [] as [kitchn_core::Activity; 0]
        );
    }

    #[test]
    fn the_sweep_closes_only_the_panes_of_cooks_that_are_gone() {
        // Rex answers that the cook's pane is there, is gone (3), or
        // nothing it can use (1).
        for (exit, closes) in [(0, false), (3, true), (1, false)] {
            let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            let home = Home::new(tmp.path().join("kr"));
            let rex = test_rex::script(
                tmp.path(),
                &format!("  'block inspect'*) exit {exit} ;;\n  'block close'*) exit 0 ;;"),
            );
            let meta = cook(&home, &serde_json::json!({"jobs_block": "block:2"}));
            sweep(&home, &rex).unwrap_or_else(|e| unreachable!("{e:#}"));
            assert_eq!(
                line_of(tmp.path(), "block close -s block:2").is_some(),
                closes,
                "exit {exit}"
            );
            assert_eq!(jobs_block(&home, &meta).is_none(), closes, "exit {exit}");
        }
    }

    #[test]
    fn a_pane_rex_does_not_close_stays_recorded() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path().join("kr"));
        let rex = test_rex::script(tmp.path(), "  'block inspect'*) exit 3 ;;");
        let meta = cook(&home, &serde_json::json!({"jobs_block": "block:2"}));
        assert!(close(&rex, &meta).is_err());
        sweep(&home, &rex).unwrap_or_else(|e| unreachable!("{e:#}"));
        assert_eq!(jobs_block(&home, &meta).as_deref(), Some("block:2"));
        // Without one there is nothing to close.
        let none = cook(&home, &serde_json::json!({}));
        assert!(close(&rex, &none).is_ok());
    }
}
