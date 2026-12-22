//! Builds yield under load. kitchn never stops an agent (its connection to
//! its provider would break); when the load stays over its threshold for
//! the settings' `slowAfterMinutes`, it moves the build processes one cook
//! launched to macOS's background band (`taskpolicy -b`), a task at a time:
//! low priority first, then the newest, never a high one. When the load
//! falls well under the threshold, they go back (`taskpolicy -B`). Each
//! change is in the task's feed and its record (`slowed`), which the board
//! shows as "slowed: load".
//!
//! Only processes a task launched are touched: those its worktree owns,
//! read as `kitchn procs` reads them, that are its work (not its agent or
//! the agent's helpers) and build programs or run under one.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use kitchn_core::{ActivityKind, Config, Home, TaskId, TaskMeta};
use serde::{Deserialize, Serialize};

use crate::load::{History, Priority};
use crate::procs::{Machine, Proc, builds, proc_key, same_proc};
use crate::util::{now_secs, now_utc};

/// The record's field (in [`TaskMeta::extra`]) holding a [`Slowed`].
pub const SLOWED: &str = "slowed";

/// A task's slowed builds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slowed {
    /// When it was slowed (UTC).
    pub at: String,
    /// Why, as the feed says it.
    pub why: String,
    /// The processes moved to the background, by [`proc_key`].
    pub procs: Vec<String>,
    /// Why the last restore failed: the processes listed are still slowed,
    /// and restoring is tried again each minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Slowed {
    /// `meta`'s slowed builds, if any.
    #[must_use]
    pub fn of(meta: &TaskMeta) -> Option<Self> {
        serde_json::from_value(meta.extra.get(SLOWED)?.clone()).ok()
    }
}

/// How kitchn changes a process's scheduling.
pub trait Throttle {
    /// Moves `pid` to the background band.
    ///
    /// # Errors
    /// When it cannot.
    fn slow(&mut self, pid: u32) -> Result<()>;
    /// Moves `pid` back out of it.
    ///
    /// # Errors
    /// When it cannot.
    fn restore(&mut self, pid: u32) -> Result<()>;
}

/// macOS's `taskpolicy`: reversible by the process's owner, where `renice`
/// can only lower a priority for good.
pub struct TaskPolicy;

const TASKPOLICY: &str = "/usr/sbin/taskpolicy";

impl TaskPolicy {
    fn run(flag: &str, pid: u32) -> Result<()> {
        if !Path::new(TASKPOLICY).is_file() {
            bail!("{TASKPOLICY} not found: builds are slowed only on macOS");
        }
        let out = Command::new(TASKPOLICY)
            .args([flag, "-p", &pid.to_string()])
            .output()
            .with_context(|| format!("running {TASKPOLICY}"))?;
        if !out.status.success() {
            bail!(
                "taskpolicy {flag} -p {pid}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }
}

impl Throttle for TaskPolicy {
    fn slow(&mut self, pid: u32) -> Result<()> {
        Self::run("-b", pid)
    }
    fn restore(&mut self, pid: u32) -> Result<()> {
        Self::run("-B", pid)
    }
}

/// What a sweep may slow: one open task with a worktree, and what it knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The task.
    pub id: TaskId,
    /// Its priority.
    pub priority: Priority,
    /// When it started (UTC, RFC 3339; sorts as time).
    pub created_at: String,
    /// Whether its builds are slowed already.
    pub slowed: bool,
    /// Whether it has build processes running.
    pub building: bool,
}

/// The next task to slow: one that builds, is not slowed yet and is not
/// high; low priority first, then the newest.
#[must_use]
pub fn next_to_slow(tasks: &[Candidate]) -> Option<&TaskId> {
    tasks
        .iter()
        .filter(|c| c.building && !c.slowed && c.priority != Priority::High)
        .min_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| b.created_at.cmp(&a.created_at))
        })
        .map(|c| &c.id)
}

/// Slows the build processes in `found` that `already` does not hold;
/// returns the keys now slowed (old and new) and the programs of the new.
fn slow_procs(
    found: &[Proc],
    already: &[String],
    at: u64,
    throttle: &mut impl Throttle,
) -> (Vec<String>, Vec<String>) {
    let mut keys: Vec<String> = already.to_vec();
    let mut programs = BTreeSet::new();
    for p in found {
        if already.iter().any(|k| same_proc(k, p, at)) {
            continue;
        }
        match throttle.slow(p.pid) {
            Ok(()) => {
                keys.push(proc_key(p, at));
                programs.insert(p.program().to_owned());
            }
            Err(e) => eprintln!("kitchn load: pid {}: {e:#}", p.pid),
        }
    }
    (keys, programs.into_iter().collect())
}

/// Restores the slowed processes of `meta` that still run as the same
/// process and still belong to it (a reused pid is left alone); clears its
/// mark and notes it in its feed.
fn restore_in(
    home: &Home,
    meta: &TaskMeta,
    machine: Option<&Machine>,
    throttle: &mut impl Throttle,
    why: &str,
) -> Result<usize> {
    let Some(slowed) = Slowed::of(meta) else {
        home.update(&meta.id, |m| m.extra.remove(SLOWED))?;
        return Ok(0);
    };
    let mut restored = 0;
    // Processes still slowed after a refused restore, and the last refusal:
    // kept as slowed, and retried.
    let mut left = Vec::new();
    let mut error = None;
    if let (Some(machine), Some(wt)) = (machine, meta.worktree.as_deref()) {
        let mine = machine.of_worktree(wt);
        for p in mine
            .iter()
            .filter(|p| slowed.procs.iter().any(|k| same_proc(k, p, machine.at)))
        {
            match throttle.restore(p.pid) {
                Ok(()) => restored += 1,
                Err(e) => {
                    error = Some(format!("pid {}: {e:#}", p.pid));
                    left.push(proc_key(p, machine.at));
                }
            }
        }
    }
    let kept = Slowed {
        procs: left.clone(),
        error: error.clone(),
        ..slowed
    };
    let (meta, _) = home.update(&meta.id, |m| {
        if left.is_empty() {
            m.extra.remove(SLOWED)
        } else {
            m.extra.insert(SLOWED.into(), serde_json::json!(kept))
        }
    })?;
    let text = match &error {
        None => format!("builds restored ({why}): {restored} process(es) back to normal"),
        Some(e) => format!(
            "builds restored ({why}): {restored} back to normal; {} still slowed, tried again next minute ({e})",
            left.len()
        ),
    };
    crate::activity::note(home, &meta, ActivityKind::Guard, &text);
    Ok(restored)
}

/// Restores one task's slowed builds now (`kitchn priority … high`).
///
/// # Errors
/// When the processes or the record cannot be read.
pub fn restore_task(
    home: &Home,
    meta: &TaskMeta,
    throttle: &mut impl Throttle,
    why: &str,
) -> Result<usize> {
    let machine = crate::procs::read_machine()?;
    restore_in(home, meta, Some(&machine), throttle, why)
}

/// One sweep, from the watcher's minute: restores every slowed task once
/// the load is calm (and a high or closed one at once); while the load
/// stays over its threshold, slows new build processes of tasks already
/// slowed and one more task.
///
/// # Errors
/// When the tasks or the processes cannot be read.
pub fn tick(
    home: &Home,
    config: &Config,
    history: &History,
    throttle: &mut impl Throttle,
) -> Result<()> {
    let now = now_secs();
    let threshold = config.load_threshold_percent;
    let (open, _) = home.open_tasks()?;
    let with_tree: Vec<&TaskMeta> = open.iter().filter(|m| m.worktree.is_some()).collect();
    let slowed: Vec<&TaskMeta> = with_tree
        .iter()
        .copied()
        .filter(|m| m.extra.contains_key(SLOWED))
        .collect();
    let calm = history.latest(now).is_none_or(|s| s.calm(threshold));
    let sustained = history.sustained(threshold, config.slow_after_minutes, now);
    if slowed.is_empty() && !sustained {
        return Ok(());
    }
    let machine = crate::procs::read_machine()?;
    if !machine.complete {
        bail!("lsof could not read every process");
    }
    let mut still = Vec::new();
    for m in slowed {
        let why = if calm {
            Some("load fell")
        } else if Priority::of(m) == Priority::High {
            Some("high priority")
        } else if m.done.is_some() {
            Some("done")
        } else {
            None
        };
        match why {
            Some(why) => {
                restore_in(home, m, Some(&machine), throttle, why)?;
            }
            None => still.push(m),
        }
    }
    if !sustained {
        return Ok(());
    }
    let pct = history
        .latest(now)
        .map_or(0, crate::load::Sample::per_core_percent);
    // New builds of tasks slowed already.
    for m in &still {
        let Some(mut s) = Slowed::of(m) else { continue };
        let Some(wt) = m.worktree.as_deref() else {
            continue;
        };
        let found = builds(&machine.of_worktree(wt));
        let (keys, programs) = slow_procs(&found, &s.procs, machine.at, throttle);
        if !programs.is_empty() {
            s.procs = keys;
            home.update(&m.id, |r| {
                r.extra.insert(SLOWED.into(), serde_json::json!(s));
            })?;
        }
    }
    slow_next(home, config, &machine, &with_tree, pct, throttle)
}

/// Slows one more task: the next by [`next_to_slow`] among `with_tree`.
fn slow_next(
    home: &Home,
    config: &Config,
    machine: &Machine,
    with_tree: &[&TaskMeta],
    pct: u32,
    throttle: &mut impl Throttle,
) -> Result<()> {
    let candidates: Vec<Candidate> = with_tree
        .iter()
        .filter(|m| m.done.is_none())
        .map(|m| Candidate {
            id: m.id.clone(),
            priority: Priority::of(m),
            created_at: m.created_at.clone().unwrap_or_default(),
            slowed: m.extra.contains_key(SLOWED),
            building: m
                .worktree
                .as_deref()
                .is_some_and(|wt| !builds(&machine.of_worktree(wt)).is_empty()),
        })
        .collect();
    let Some(id) = next_to_slow(&candidates) else {
        return Ok(());
    };
    let Some(m) = with_tree.iter().find(|m| &m.id == id) else {
        return Ok(());
    };
    let wt = m.worktree.as_deref().unwrap_or(Path::new("/"));
    let found = builds(&machine.of_worktree(wt));
    let (keys, programs) = slow_procs(&found, &[], machine.at, throttle);
    if keys.is_empty() {
        return Ok(());
    }
    let why = format!(
        "load {} per core for {}m",
        crate::load::per_core(pct),
        config.slow_after_minutes
    );
    let record = Slowed {
        at: now_utc(),
        why: why.clone(),
        procs: keys.clone(),
        error: None,
    };
    let (meta, ()) = home.update(&m.id, |r| {
        r.extra.insert(SLOWED.into(), serde_json::json!(record));
    })?;
    let text = format!(
        "slowed: {why}; {} build process(es) ({}) moved to the background",
        keys.len(),
        programs.join(", ")
    );
    crate::activity::note(home, &meta, ActivityKind::Guard, &text);
    crate::watch::append_event(
        home,
        crate::watch::EventLevel::Info,
        &format!("{}: {text}", meta.id),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(id: &str, priority: Priority, at: &str, slowed: bool, building: bool) -> Candidate {
        Candidate {
            id: TaskId::new(id).unwrap_or_else(|e| unreachable!("{e}")),
            priority,
            created_at: at.into(),
            slowed,
            building,
        }
    }

    #[test]
    fn low_priority_goes_first_then_the_newest_never_high() {
        let t = [
            cand("a", Priority::Normal, "2026-12-01T00:00:00Z", false, true),
            cand("b", Priority::Normal, "2026-12-03T00:00:00Z", false, true),
            cand("c", Priority::Low, "2026-11-01T00:00:00Z", false, true),
            cand("d", Priority::High, "2026-12-09T00:00:00Z", false, true),
        ];
        assert_eq!(next_to_slow(&t).map(TaskId::as_str), Some("c"));
        let no_low = [t[0].clone(), t[1].clone(), t[3].clone()];
        assert_eq!(next_to_slow(&no_low).map(TaskId::as_str), Some("b"));
        assert_eq!(next_to_slow(&[t[3].clone()]), None, "high is never slowed");
        let done = [
            cand("e", Priority::Low, "x", true, true),
            cand("f", Priority::Low, "x", false, false),
        ];
        assert_eq!(next_to_slow(&done), None, "slowed already, or not building");
        assert_eq!(next_to_slow(&[]), None);
    }

    /// Records each call; refuses the pids in `refuse`.
    #[derive(Default)]
    struct Fake {
        calls: Vec<(char, u32)>,
        refuse: Vec<u32>,
    }

    impl Throttle for Fake {
        fn slow(&mut self, pid: u32) -> Result<()> {
            if self.refuse.contains(&pid) {
                bail!("refused");
            }
            self.calls.push(('b', pid));
            Ok(())
        }
        fn restore(&mut self, pid: u32) -> Result<()> {
            self.calls.push(('B', pid));
            Ok(())
        }
    }

    fn proc(pid: u32, secs: u64, command: &str) -> Proc {
        Proc {
            pid,
            ppid: 1,
            secs,
            cpu: 0.0,
            mem_mib: 0,
            command: command.into(),
        }
    }

    #[test]
    fn only_new_processes_are_slowed_and_a_refusal_is_not_recorded() {
        let at = 10_000;
        let found = [
            proc(10, 100, "cargo"),
            proc(11, 50, "rustc"),
            proc(12, 5, "ld"),
        ];
        let already = vec![proc_key(&found[0], at)];
        let mut fake = Fake {
            refuse: vec![12],
            ..Fake::default()
        };
        let (keys, programs) = slow_procs(&found, &already, at, &mut fake);
        assert_eq!(fake.calls, [('b', 11)]);
        assert_eq!(keys, [proc_key(&found[0], at), proc_key(&found[1], at)]);
        assert_eq!(programs, ["rustc"]);
        // A reused pid (another start time) is a new process.
        let reused = [proc(10, 3, "cargo")];
        let mut fake = Fake::default();
        let (_, programs) = slow_procs(&reused, &already, at, &mut fake);
        assert_eq!(
            (fake.calls, programs),
            (vec![('b', 10)], vec!["cargo".to_owned()])
        );
    }

    #[test]
    fn a_slowed_record_reads_back_and_junk_reads_none() {
        let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-i1", "role": "cook", "repo": "acme/app", "root": "/r", "agent": "claude"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(Slowed::of(&m), None);
        let s = Slowed {
            at: "t".into(),
            why: "load".into(),
            procs: vec!["10@5".into()],
            error: None,
        };
        m.extra.insert(SLOWED.into(), serde_json::json!(s));
        assert_eq!(Slowed::of(&m), Some(s));
        m.extra.insert(SLOWED.into(), serde_json::json!("yes"));
        assert_eq!(Slowed::of(&m), None);
    }

    #[test]
    fn a_refused_restore_keeps_the_process_slowed_for_a_retry() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let at = 50_000;
        let machine = crate::procs::fake_machine(
            "  100     1 10:00   0.0  2048 S    /bin/zsh
  310   100 01:00  90.0  2048 R    cargo test
  320   310 00:50  90.0  2048 R    rustc --crate-name app
  900     1 01:00  90.0  2048 R    cargo build",
            "p100\nn/w/app\np900\nn/elsewhere\n",
            at,
        )
        .unwrap_or_else(|| unreachable!("a machine"));
        let key = |pid: u32, secs: u64| format!("{pid}@{}", at - secs);
        let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-i1", "role": "cook", "repo": "acme/app", "root": "/r",
            "agent": "claude", "worktree": "/w/app"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        // 900 is not the task's: listed, but never restored.
        m.extra.insert(
            SLOWED.into(),
            serde_json::json!(Slowed {
                at: "t".into(),
                why: "load".into(),
                procs: vec![key(310, 60), key(320, 50), key(900, 60)],
                error: None,
            }),
        );
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let mut fake = FakeRestore {
            refuse: vec![320],
            calls: Vec::new(),
        };
        let n = restore_in(&home, &m, Some(&machine), &mut fake, "load fell")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((n, fake.calls.as_slice()), (1, [310, 320].as_slice()));
        let after = home.load(&m.id).unwrap_or_else(|e| unreachable!("{e}"));
        let kept = Slowed::of(&after).unwrap_or_default();
        assert_eq!(kept.procs, [key(320, 50)]);
        assert_eq!(kept.error.as_deref(), Some("pid 320: refused"));
        assert!(after.extra.contains_key(SLOWED), "still shown as slowed");
        // The retry succeeds: the mark goes.
        let mut fake = FakeRestore {
            refuse: vec![],
            calls: Vec::new(),
        };
        restore_in(&home, &after, Some(&machine), &mut fake, "load fell")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(fake.calls, [320]);
        let done = home.load(&m.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!done.extra.contains_key(SLOWED));
    }

    /// Refuses restoring the pids in `refuse`; records every restore asked.
    struct FakeRestore {
        refuse: Vec<u32>,
        calls: Vec<u32>,
    }

    impl Throttle for FakeRestore {
        fn slow(&mut self, _: u32) -> Result<()> {
            unreachable!("only restores here")
        }
        fn restore(&mut self, pid: u32) -> Result<()> {
            self.calls.push(pid);
            if self.refuse.contains(&pid) {
                bail!("refused");
            }
            Ok(())
        }
    }

    #[test]
    fn restoring_clears_the_mark_even_with_no_process_left() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(tmp.path());
        let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-i1", "role": "cook", "repo": "acme/app", "root": "/r",
            "agent": "claude", "worktree": "/w/none"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        m.extra.insert(
            SLOWED.into(),
            serde_json::json!(Slowed {
                at: "t".into(),
                why: "load".into(),
                procs: vec!["10@5".into()],
                error: None,
            }),
        );
        home.save(&m).unwrap_or_else(|e| unreachable!("{e}"));
        let mut fake = Fake::default();
        let n = restore_in(&home, &m, None, &mut fake, "load fell")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(n, 0);
        assert!(fake.calls.is_empty(), "nothing it cannot prove its own");
        let after = home.load(&m.id).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!after.extra.contains_key(SLOWED));
    }
}
