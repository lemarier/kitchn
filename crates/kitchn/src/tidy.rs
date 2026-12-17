//! `kitchn tidy`: close panes whose work is finished and has reached its reader.
//!
//! Only inspection panes, and only with positive evidence that the result was
//! used: typed into the cook's tab, or followed by the requesting cook's final
//! report. The result stays in the task folder; only the pane goes.

use std::fs;
use std::path::Path;
use std::time::SystemTime;

use anyhow::Result;
use kitchn_core::{
    Home, Rex, RexCli, Role, TaskId, TaskMeta, TaskState, collect, output_path, state_of,
};

use crate::util::{now_utc, say};

/// Why a pane may close, or why it stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It may close.
    Close(&'static str),
    /// It stays.
    Keep(String),
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Whether a later inspection of the same subject exists (`…-inspect-<n+1>`).
fn later_round(home: &Home, meta: &TaskMeta) -> bool {
    let id = meta.id.as_str();
    let Some((stem, n)) = id.rsplit_once("-inspect-") else {
        return false;
    };
    let Ok(n) = n.parse::<u32>() else {
        return false;
    };
    n.checked_add(1)
        .and_then(|next| TaskId::new(&format!("{stem}-inspect-{next}")).ok())
        .is_some_and(|next| home.task_dir(&next).join("meta.json").is_file())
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
    if meta.extra_str("delivered_at").is_some() {
        return Ok(Verdict::Close("delivered to its cook"));
    }
    let Some(by) = meta.extra_str("requested_by").filter(|b| !b.is_empty()) else {
        return Ok(Verdict::Keep("started by hand: yours to read".into()));
    };
    let Ok(requester) = home.load(&by.parse()?) else {
        return Ok(Verdict::Keep(format!("requester {by} not found")));
    };
    let requester = collect(home, &requester)?;
    let report = output_path(home, &requester);
    let text = fs::read_to_string(&report).unwrap_or_default();
    let draft = text
        .lines()
        .any(|l| l.trim_start().starts_with("Outcome:") && l.contains("draft"));
    let after = match (modified(&report), modified(&output_path(home, meta))) {
        (Some(r), Some(i)) => r > i,
        _ => false,
    };
    if !text.trim().is_empty() && after && !draft {
        return Ok(Verdict::Close("its cook reported after it"));
    }
    // A cook that updated its report and asked for another round has used this one.
    if after && later_round(home, meta) {
        return Ok(Verdict::Close(
            "its cook acted on it and asked for another round",
        ));
    }
    Ok(Verdict::Keep(format!("{by} has not reported after it")))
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
    use kitchn_core::{Agent, ProgramStatus};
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
    fn self_requested_closes_only_after_a_final_report() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut cook = meta("r-i1", Role::Cook);
        cook.block = None;
        let mut insp = meta("r-i1-inspect-1", Role::Inspector);
        insp.extra.insert("requested_by".into(), "r-i1".into());
        finished(&home, &insp, "Verdict: revise\n");
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let report = output_path(&home, &cook);
        fs::write(&report, "Outcome: draft\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(judge(&home, &Gone, &insp), Ok(Verdict::Keep(_))));
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&report, "Outcome: done\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(judge(&home, &Gone, &insp), Ok(Verdict::Close(_))));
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

    #[test]
    fn earlier_round_closes_once_the_cook_moved_on() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut cook = meta("r-i1", Role::Cook);
        cook.block = None;
        home.save(&cook).unwrap_or_else(|e| unreachable!("{e}"));
        let mut first = meta("r-i1-inspect-1", Role::Inspector);
        first.extra.insert("requested_by".into(), "r-i1".into());
        finished(&home, &first, "Verdict: revise\n");
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(output_path(&home, &cook), "Outcome: draft\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        // Draft after round 1 but no round 2 yet: the cook may still be reading it.
        assert!(matches!(judge(&home, &Gone, &first), Ok(Verdict::Keep(_))));
        let mut second = meta("r-i1-inspect-2", Role::Inspector);
        second.extra.insert("requested_by".into(), "r-i1".into());
        home.save(&second).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(judge(&home, &Gone, &first), Ok(Verdict::Close(_))));
    }
}
