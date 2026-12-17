//! `kitchn tidy`: close inspection panes that have exited with a saved result.
//!
//! The cook that asked for an inspection reads its saved file, not the pane,
//! and a delivery types the file into the cook's tab. So a finished pane can
//! close once its result is on disk, except an inspection started by hand
//! (its reader is the owner) before it is delivered. The result stays.

use std::fs;

use anyhow::Result;
use kitchn_core::{Home, Rex, RexCli, Role, TaskMeta, TaskState, output_path, state_of};

use crate::util::{now_utc, say};

/// Why a pane may close, or why it stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It may close.
    Close(&'static str),
    /// It stays.
    Keep(String),
}

/// Whether an inspection's pane may close.
pub fn judge(home: &Home, rex: &impl Rex, meta: &TaskMeta) -> Result<Verdict> {
    if meta.role != Role::Inspector {
        return Ok(Verdict::Keep("not an inspection".into()));
    }
    if meta.block.is_none() || meta.extra_str("closed_at").is_some() {
        return Ok(Verdict::Keep("no pane".into()));
    }
    let state = state_of(home, meta, rex)?;
    if state != TaskState::Done {
        return Ok(Verdict::Keep(format!("it is {state}")));
    }
    let saved = fs::read_to_string(output_path(home, meta)).is_ok_and(|t| !t.trim().is_empty());
    if !saved {
        return Ok(Verdict::Keep("no saved result".into()));
    }
    if meta.extra_str("delivered_at").is_some() {
        return Ok(Verdict::Close("delivered to its cook"));
    }
    if meta
        .extra_str("requested_by")
        .is_some_and(|b| !b.is_empty())
    {
        return Ok(Verdict::Close("its cook reads the saved result"));
    }
    Ok(Verdict::Keep(
        "started by hand and not delivered: yours to read".into(),
    ))
}

/// `kitchn tidy`: shows what would close; `--confirm` closes it.
pub fn run(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let (tasks, _) = home.open_tasks()?;
    let mut closed = 0_u32;
    let live = tasks
        .iter()
        .filter(|m| m.role == Role::Inspector && m.extra_str("closed_at").is_none());
    for meta in live {
        let verdict = judge(&home, &rex, meta)?;
        let Verdict::Close(why) = verdict else {
            if let Verdict::Keep(why) = verdict {
                println!("keep   {}  ({why})", meta.id);
            }
            continue;
        };
        let Some(block) = meta.block.as_ref() else {
            continue;
        };
        if !confirm {
            println!("close  {}  ({why})", meta.id);
            continue;
        }
        // Recheck just before the effect: the state may have moved.
        let fresh = home.load(&meta.id)?;
        if !matches!(judge(&home, &rex, &fresh)?, Verdict::Close(_)) {
            continue;
        }
        let was_open = rex.close_block(block)?;
        let mut fresh = fresh;
        fresh.extra.insert("closed_at".into(), now_utc().into());
        home.save(&fresh)?;
        if was_open {
            closed += 1;
            println!("closed {}  ({why})", meta.id);
        }
    }
    if confirm && closed > 0 {
        say(&format!("Closed {closed} finished inspection pane(s)"));
    } else if !confirm {
        println!("rerun with --confirm to close");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::{Agent, ProgramStatus, TaskId};
    use std::path::PathBuf;

    struct Gone;
    impl Rex for Gone {
        fn program_status(
            &self,
            _: &kitchn_core::BlockId,
        ) -> kitchn_core::Result<Option<ProgramStatus>> {
            Ok(None)
        }
        fn screen_tail(
            &self,
            _: &kitchn_core::BlockId,
            _: usize,
        ) -> kitchn_core::Result<Option<String>> {
            Ok(None)
        }
    }

    fn meta(id: &str, role: Role) -> TaskMeta {
        TaskMeta {
            id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            role,
            repo: "o/r".into(),
            root: PathBuf::from("/r"),
            worktree: None,
            agent: Agent::Codex,
            window: Some("window:1".into()),
            block: Some(
                kitchn_core::BlockId::new("block:1").unwrap_or_else(|e| unreachable!("{e}")),
            ),
            issue: None,
            pr: None,
            branch: None,
            subject: None,
            created_at: None,
            released_at: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    fn finished(home: &Home, m: &TaskMeta, text: &str) {
        let dir = home.task_dir(&m.id);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(dir.join("exit.code"), "0").unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(output_path(home, m), text).unwrap_or_else(|e| unreachable!("{e}"));
        home.save(m).unwrap_or_else(|e| unreachable!("{e}"));
    }

    #[test]
    fn delivered_inspection_closes() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m = meta("r-i1-inspect-1", Role::Inspector);
        m.extra
            .insert("delivered_at".into(), "2026-12-17T00:00:00Z".into());
        finished(&home, &m, "Verdict: sound\n");
        assert!(matches!(judge(&home, &Gone, &m), Ok(Verdict::Close(_))));
    }

    #[test]
    fn hand_started_inspection_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let m = meta("r-i1-inspect-1", Role::Inspector);
        finished(&home, &m, "Verdict: sound\n");
        assert!(matches!(judge(&home, &Gone, &m), Ok(Verdict::Keep(_))));
    }

    #[test]
    fn self_requested_closes_once_saved() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut insp = meta("r-i1-inspect-1", Role::Inspector);
        insp.extra.insert("requested_by".into(), "r-i1".into());
        finished(&home, &insp, "Verdict: revise\n");
        assert!(matches!(judge(&home, &Gone, &insp), Ok(Verdict::Close(_))));
    }

    #[test]
    fn exited_without_a_result_stays() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut insp = meta("r-i1-inspect-1", Role::Inspector);
        insp.extra.insert("requested_by".into(), "r-i1".into());
        finished(&home, &insp, "  \n");
        assert!(matches!(judge(&home, &Gone, &insp), Ok(Verdict::Keep(_))));
    }

    #[test]
    fn non_inspection_and_closed_panes_stay() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let cook = meta("r-i1", Role::Cook);
        assert!(matches!(judge(&home, &Gone, &cook), Ok(Verdict::Keep(_))));
        let mut m = meta("r-i1-inspect-1", Role::Inspector);
        m.extra.insert("closed_at".into(), "x".into());
        assert!(matches!(judge(&home, &Gone, &m), Ok(Verdict::Keep(_))));
    }
}
