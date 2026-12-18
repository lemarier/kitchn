//! `kitchn status`.

use std::io::Write;

use std::fs;

use anyhow::{Context, Result};
use kitchn_core::{
    Home, Observation, RexCli, TaskId, TaskMeta, TaskState, output_path, state_of, state_why,
};
use serde::{Deserialize, Serialize};

/// The last state `status --record` recorded for a task, in its folder.
const OBSERVED: &str = "observed.json";

/// A recorded state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Observed {
    state: TaskState,
    /// What decided it.
    cause: String,
    /// When it was first seen.
    at: String,
    /// A done task read failed once, and why: held done until a second
    /// look agrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failing: Option<String>,
}

/// What a recorded look decided.
#[derive(Debug, PartialEq, Eq)]
struct Settled {
    /// The state to report.
    state: TaskState,
    /// The record to keep, when it changed.
    record: Option<Observed>,
    /// The feed's line for a change of state.
    event: Option<String>,
}

/// The state to report after `seen`, given the last `prev` recorded: a done
/// task whose state reads failed once stays done until the next look reads
/// failed too (a transient read must not flap it); every change of state
/// says what decided it.
fn settle(prev: Option<&Observed>, seen: &Observation, at: &str) -> Settled {
    let why = seen.to_string();
    if let Some(p) = prev
        && p.state == TaskState::Done
        && seen.state == TaskState::Failed
        && p.failing.is_none()
    {
        return Settled {
            state: TaskState::Done,
            record: Some(Observed {
                failing: Some(why),
                ..p.clone()
            }),
            event: None,
        };
    }
    let unchanged = prev.is_some_and(|p| p.state == seen.state && p.failing.is_none());
    Settled {
        state: seen.state.clone(),
        record: (!unchanged).then(|| Observed {
            state: seen.state.clone(),
            cause: why.clone(),
            at: at.to_owned(),
            failing: None,
        }),
        event: prev
            .filter(|p| p.state != seen.state)
            .map(|p| format!("state {} → {} ({why})", p.state, seen.state)),
    }
}

/// The task's state as `status --record` reports it, recording the look.
fn recorded_state(home: &Home, rex: &RexCli, meta: &TaskMeta) -> Result<(TaskState, String)> {
    let seen = state_why(home, meta, rex)?;
    let path = home.task_dir(&meta.id).join(OBSERVED);
    // An unreadable record is a first look: it is written again.
    let prev: Option<Observed> = fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let settled = settle(prev.as_ref(), &seen, &crate::util::now_utc());
    if let Some(record) = &settled.record {
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string(record)?)
            .and_then(|()| fs::rename(&tmp, &path))
            .with_context(|| format!("writing {}", path.display()))?;
    }
    if let Some(event) = &settled.event {
        crate::activity::note(home, meta, kitchn_core::ActivityKind::Event, event);
    }
    Ok((settled.state, seen.to_string()))
}

/// Loads the open tasks, or the named ones, with bad records reported on stderr.
pub fn load_tasks(home: &Home, ids: &[String]) -> Result<Vec<TaskMeta>> {
    if ids.is_empty() {
        let (open, bad) = home.open_tasks()?;
        for e in bad {
            eprintln!("kitchn: skipped a task: {e}");
        }
        return Ok(open);
    }
    ids.iter()
        .map(|s| {
            let id = TaskId::new(s)?;
            home.load(&id).with_context(|| format!("loading task {id}"))
        })
        .collect()
}

pub fn run(json: bool, record: bool, ids: &[String]) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let tasks = load_tasks(&home, ids)?;
    let mut out = std::io::stdout().lock();
    if json {
        let rows = tasks
            .iter()
            .map(|m| {
                let (state, cause) = if record {
                    recorded_state(&home, &rex, m)?
                } else {
                    let seen = state_why(&home, m, &rex)?;
                    let cause = seen.to_string();
                    (seen.state, cause)
                };
                let mut v = serde_json::to_value(m)?;
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("state".into(), state.to_string().into());
                    obj.insert("cause".into(), cause.into());
                    obj.insert(
                        "output".into(),
                        output_path(&home, m).display().to_string().into(),
                    );
                }
                Ok(v)
            })
            .collect::<Result<Vec<_>>>()?;
        serde_json::to_writer(&mut out, &rows)?;
        writeln!(out)?;
        return Ok(());
    }
    if tasks.is_empty() {
        eprintln!("no open tasks");
        return Ok(());
    }
    writeln!(
        out,
        "{:<44} {:<9} {:<7} {:<14} OUTPUT",
        "TASK", "ROLE", "AGENT", "STATE"
    )?;
    for m in &tasks {
        let state = state_of(&home, m, &rex)?;
        writeln!(
            out,
            "{:<44} {:<9} {:<7} {:<14} {}",
            m.id,
            m.role,
            m.agent,
            state,
            output_path(&home, m).display()
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitchn_core::{Cause, Mark};

    fn seen(state: TaskState, rex: &str, result: Mark) -> Observation {
        Observation {
            state,
            cause: Cause::RexStatus(rex.into()),
            result,
        }
    }

    fn done() -> Observed {
        Observed {
            state: TaskState::Done,
            cause: "rex status idle, final result".into(),
            at: "2026-12-18T02:00:00Z".into(),
            failing: None,
        }
    }

    #[test]
    fn a_done_task_does_not_flap_to_failed_on_one_read() {
        let error = seen(TaskState::Failed, "error", Mark::Final);
        let once = settle(Some(&done()), &error, "2026-12-18T03:00:00Z");
        assert_eq!(once.state, TaskState::Done);
        assert_eq!(once.event, None);
        let held = once.record.unwrap_or_else(|| unreachable!());
        assert_eq!(
            held.failing.as_deref(),
            Some("rex status error, final result")
        );
        assert_eq!(held.at, "2026-12-18T02:00:00Z", "still the done record");
        // The next look reads done again: no event, the doubt is dropped.
        let idle = seen(TaskState::Done, "idle", Mark::Final);
        let back = settle(Some(&held), &idle, "2026-12-18T03:00:30Z");
        assert_eq!((back.state, back.event), (TaskState::Done, None));
        assert!(back.record.is_some_and(|r| r.failing.is_none()));
    }

    #[test]
    fn a_second_failed_read_moves_it_and_says_why() {
        let gone = Observation {
            state: TaskState::Failed,
            cause: Cause::PaneGone,
            result: Mark::Missing,
        };
        let once = settle(Some(&done()), &gone, "t1").record;
        let twice = settle(once.as_ref(), &gone, "t2");
        assert_eq!(twice.state, TaskState::Failed);
        assert_eq!(
            twice.event.as_deref(),
            Some("state done → failed (pane gone, no result)")
        );
    }

    #[test]
    fn every_change_records_its_cause_and_a_first_look_or_no_change_says_nothing() {
        let working = Observed {
            state: TaskState::Working,
            ..done()
        };
        let finished = settle(
            Some(&working),
            &seen(TaskState::Done, "idle", Mark::Final),
            "t",
        );
        assert_eq!(
            finished.event.as_deref(),
            Some("state working → done (rex status idle, final result)")
        );
        let first = settle(None, &seen(TaskState::Working, "working", Mark::Draft), "t");
        assert_eq!((first.event, first.record.is_some()), (None, true));
        let same = settle(
            Some(&done()),
            &seen(TaskState::Done, "idle", Mark::Final),
            "t",
        );
        assert_eq!(
            same,
            Settled {
                state: TaskState::Done,
                record: None,
                event: None
            }
        );
        let exit = Observation {
            state: TaskState::Failed,
            cause: Cause::ExitCode("1".into()),
            result: Mark::Missing,
        };
        let failed = settle(Some(&working), &exit, "t");
        assert_eq!(
            failed.event.as_deref(),
            Some("state working → failed (exit code 1, no result)")
        );
    }
}
