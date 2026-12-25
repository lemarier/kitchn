//! `kitchn heartbeat`: keeps every working cook's activity feed current and
//! makes sure a cook never goes silent for long.
//!
//! - Its latest message is read from its tab and added to the feed when it
//!   changed (no tokens, no cooperation needed).
//! - Quiet past the settings' `quietMinutes` (no ping, no new message, no
//!   question): it is asked for a status in its tab, on the sous-chef's behalf.
//!   A feed that cannot be read is not a quiet one ([`crate::silence`]):
//!   nobody is asked or told.
//! - Still quiet as long again after that: its sous-chef is told, and decides.
//! - Stacked on a pull request that merged: its sous-chef is told to restack
//!   it ([`crate::stack::watch`]).

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use kitchn_core::{
    ActivityKind, Config, Home, Rex, RexCli, Role, TaskMeta, TaskState, recent_activity, state_of,
};

use crate::activity::note;
use crate::change_head::ChangeState;
use crate::change_work::{Files, Standing};
use crate::github_status::Tick;
use crate::push::Upstream;
use crate::screen::Typed;
use crate::tidy::last_message;
use crate::util::{now_utc, utc_from_unix};

/// What to do about one cook.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Nothing,
    /// Ask it for a status in its tab.
    Request,
    /// Tell its sous-chef.
    Escalate,
}

/// Times are ISO UTC strings, which compare in time order. `cutoff` is now
/// minus the quiet limit.
fn decide(
    last_heard: &str,
    requested: Option<&str>,
    escalated: Option<&str>,
    cutoff: &str,
) -> Step {
    if last_heard >= cutoff {
        return Step::Nothing;
    }
    match requested.filter(|r| *r > last_heard) {
        None => Step::Request,
        Some(r) if r < cutoff && escalated.is_none_or(|e| e < r) => Step::Escalate,
        Some(_) => Step::Nothing,
    }
}

/// The agent's latest message as one line, or `None` on a screen without one.
fn latest_message(tail: &str) -> Option<String> {
    let lines = last_message(tail)?;
    let text = lines
        .iter()
        .map(|l| l.trim_start_matches("⏺ ").trim())
        .collect::<Vec<_>>()
        .join(" ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

fn extra<'a>(m: &'a TaskMeta, key: &str) -> Option<&'a str> {
    m.extra.get(key).and_then(|v| v.as_str())
}

/// One cook: record a new message, then act on silence.
fn beat(
    home: &Home,
    rex: &RexCli,
    meta: &TaskMeta,
    cutoff: &str,
    quiet: u32,
    confirm: bool,
) -> Result<()> {
    let Some(block) = &meta.block else {
        return Ok(());
    };
    let heard = crate::silence::heard(home, &meta.id, SystemTime::now());
    if let Err(why) = &heard {
        eprintln!("kitchn heartbeat: {}: not called quiet: {why}", meta.id);
    }
    let feed = recent_activity(home, &meta.id, 50);
    if let Some(msg) = rex
        .screen_tail(block, 200)?
        .as_deref()
        .and_then(latest_message)
    {
        let last_screen = feed
            .iter()
            .rev()
            .find(|a| a.kind == ActivityKind::Screen)
            .map(|a| a.text.as_str());
        let cut: String = msg.chars().take(600).collect();
        if last_screen.is_none_or(|t| {
            t.trim_end_matches('…') != cut.as_str() && !cut.starts_with(t.trim_end_matches('…'))
        }) {
            if confirm {
                note(home, meta, ActivityKind::Screen, &msg);
            }
            return Ok(()); // something new: not quiet
        }
    }
    let Ok(heard) = heard else {
        return Ok(());
    };
    let heard = heard
        .iter()
        .rev()
        .find(|a| kitchn_core::unix_nanos_from_utc(&a.at).is_some())
        .map(|a| a.at.clone())
        .or_else(|| meta.created_at.clone())
        .unwrap_or_default();
    let label = meta
        .issue
        .map_or_else(|| meta.id.to_string(), |i| format!("cook #{i}"));
    match decide(
        &heard,
        extra(meta, "status_requested_at"),
        extra(meta, "quiet_escalated_at"),
        cutoff,
    ) {
        Step::Nothing => return Ok(()),
        Step::Request if !confirm => {
            println!("would ask {label} for a status (quiet since {heard})");
        }
        Step::Escalate if !confirm => println!("would tell the sous-chef {label} is still quiet"),
        Step::Request => {
            // Tidy closes no pane under the line.
            let lines = crate::pane_lock::LineLock::take(home, &meta.id)?;
            let text = format!(
                "Status check from the sous-chef: nothing from you in {quiet} min. Run kitchn ping \"<one line: where you are>\" --next \"<what you do next>\" now, then carry on. If you are stuck, say so with kitchn ask."
            );
            match crate::screen::type_line(home, rex, block, &text)? {
                Typed::Entered { .. } => {}
                // Not asked, so not counted as asked: the next beat tries.
                Typed::Busy(_) => return Ok(()),
            }
            drop(lines);
            note(
                home,
                meta,
                ActivityKind::Guard,
                &format!("quiet {quiet} min: asked for a status"),
            );
            home.update(&meta.id, |m| {
                m.extra
                    .insert("status_requested_at".into(), now_utc().into());
            })?;
        }
        Step::Escalate => {
            let id = &meta.id;
            let text = format!(
                "kitchn heartbeat: {label} ({id}) has been quiet since {heard} and did not answer a status request. Look at it with kitchn peek {id}, then nudge it, stop a stuck test, or bring it to the owner.",
            );
            note(
                home,
                meta,
                ActivityKind::Guard,
                "still quiet after a status request: sous-chef told",
            );
            let _ = crate::sous::tell(
                &meta.root,
                &crate::outbox::Sender::Kitchn(crate::outbox::Source::Heartbeat),
                &text,
            );
            home.update(&meta.id, |m| {
                m.extra
                    .insert("quiet_escalated_at".into(), now_utc().into());
            })?;
        }
    }
    Ok(())
}

/// The commit `origin/<branch>` points at, as git knows it locally (no
/// network): set once the branch was pushed from any checkout of the repo.
pub(crate) fn pushed_head(root: &std::path::Path, branch: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/origin/{branch}"),
        ])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|h| !h.is_empty())
}

/// Whether to look for a pull request: only for a pushed branch, and again
/// only when it moved or half an hour passed.
fn worth_looking(
    pushed: Option<&str>,
    last_pushed: Option<&str>,
    last_at: Option<&str>,
    now: &str,
) -> bool {
    let Some(pushed) = pushed else { return false };
    if last_pushed != Some(pushed) {
        return true;
    }
    last_at
        .and_then(|at| crate::board_questions::minutes_between(at, now))
        .is_none_or(|m| m >= 30)
}

/// Records the pull request of each cook whose branch has one but whose task
/// does not know it (someone else pushed and opened it: the sous-chef, the
/// owner), only for pushed branches. GitHub's answers are in `tick`; another
/// host is asked per branch, when [`worth_looking`].
fn link_prs(home: &Home, open: &[TaskMeta], confirm: bool, tick: &Tick) {
    let now = now_utc();
    for meta in open
        .iter()
        .filter(|m| m.role == Role::Cook && m.pr.is_none())
    {
        let Some(branch) = meta.branch.as_deref() else {
            continue;
        };
        if crate::github_status::on_github(&meta.repo) {
            let found = tick
                .status(&meta.repo)
                .and_then(|s| s.by_branch.get(branch).copied());
            match found {
                Some(Some(n)) => link(home, meta, branch, n, confirm),
                Some(None) if !confirm => println!("{}: no PR yet for {branch}", meta.id),
                Some(None) | None => {}
            }
            continue;
        }
        let pushed = pushed_head(&meta.root, branch);
        if !worth_looking(
            pushed.as_deref(),
            meta.extra_str("pr_looked_head").as_deref(),
            meta.extra_str("pr_looked_at").as_deref(),
            &now,
        ) {
            continue;
        }
        let found = crate::ci::host_for(home, meta).change_for_branch(branch, true);
        if !confirm {
            match found {
                Some(n) => println!("{}: PR #{n} found for {branch}", meta.id),
                None => println!("{}: no PR yet for {branch}", meta.id),
            }
            continue;
        }
        // Only these fields, over the record as it is now.
        let saved = home.update(&meta.id, |m| {
            m.extra
                .insert("pr_looked_head".into(), pushed.unwrap_or_default().into());
            m.extra.insert("pr_looked_at".into(), now.clone().into());
            // Not over one attached by hand during the lookup.
            match found {
                Some(n) if m.pr.is_none() => {
                    m.pr = Some(n);
                    Some(n)
                }
                _ => None,
            }
        });
        match saved {
            Ok((_, attached)) => {
                if let Some(n) = attached {
                    note(
                        home,
                        meta,
                        ActivityKind::Event,
                        &format!("PR #{n} found for its branch"),
                    );
                }
            }
            Err(e) => eprintln!("kitchn heartbeat: {}: {e}", meta.id),
        }
    }
}

/// Records pull request `n`, found for the task's `branch`, unless one was
/// attached by hand meanwhile.
fn link(home: &Home, meta: &TaskMeta, branch: &str, n: u64, confirm: bool) {
    if !confirm {
        println!("{}: PR #{n} found for {branch}", meta.id);
        return;
    }
    let saved = home.update(&meta.id, |m| {
        let free = m.pr.is_none();
        if free {
            m.pr = Some(n);
        }
        free
    });
    match saved {
        Ok((_, true)) => note(
            home,
            meta,
            ActivityKind::Event,
            &format!("PR #{n} found for its branch"),
        ),
        Ok((_, false)) => {}
        Err(e) => eprintln!("kitchn heartbeat: {}: {e}", meta.id),
    }
}

/// Minutes a worker may sit idle after its turn before its sous-chef looks.
const IDLE_MINUTES: i64 = 5;

/// What a worker last did, besides ending a turn: each a UTC time, if known.
#[derive(Debug, Clone, Copy, Default)]
struct Last<'a> {
    /// It started a turn.
    prompt: Option<&'a str>,
    /// It started or finished a command.
    run: Option<&'a str>,
    /// Its `kitchn wait-proc` ended.
    wait: Option<&'a str>,
}

/// How long a worker has been idle: since its last turn ended (`turn_at`),
/// or since a wait on its own process that ended later. None when it
/// started a turn or ran something after that turn. Compared to the
/// millisecond (a time in whole seconds reads as its second's start).
fn idle_for(turn_at: &str, last: Last<'_>, now: &str) -> Option<i64> {
    let at = kitchn_core::unix_nanos_from_utc;
    let turn = at(turn_at)?;
    let after_turn = |t: &&str| at(t).is_some_and(|t| t > turn);
    if last.prompt.as_ref().is_some_and(after_turn) || last.run.as_ref().is_some_and(after_turn) {
        return None;
    }
    let since = last.wait.filter(after_turn).unwrap_or(turn_at);
    crate::board_questions::minutes_between(since, now)
}

/// What is left of a cook's `n` commits origin does not have, given where
/// its pull request `pr` stands: a folded or squash-merged one holds the
/// same files in other commits.
fn left_for(pr: u64, n: usize, standing: &Result<Standing>) -> String {
    match standing {
        Ok(Standing {
            state,
            files: Files::Same,
            ..
        }) => format!("PR #{pr} is {state} with all its work."),
        Ok(Standing {
            state: ChangeState::Merged,
            files: Files::Differ,
            ..
        }) => format!("PR #{pr} is merged; its branch now has other files."),
        Ok(Standing {
            state: ChangeState::Closed,
            files: Files::Differ,
            ..
        }) => format!("{n} commits not on PR #{pr}, which is closed."),
        Ok(Standing {
            state: ChangeState::Open,
            files: Files::Differ,
            ..
        }) => format!("{n} commits not on PR #{pr} yet."),
        Err(e) => {
            let why = crate::change_work::reason(&format!("{e:#}"));
            format!("{n} commits not on origin; PR #{pr} could not be read: {why}.")
        }
    }
}

/// What the sous-chef is told about an idle cook. `standing` is where its
/// pull request stands, read when commits look unpushed.
fn idle_message(
    meta: &TaskMeta,
    minutes: i64,
    said: &str,
    unpushed: Option<(usize, Upstream)>,
    no_remote: bool,
    standing: Option<&Result<Standing>>,
) -> String {
    let label = crate::ask::label(meta);
    let id = &meta.id;
    let said =
        crate::board_detail::clip(&said.split_whitespace().collect::<Vec<_>>().join(" "), 400);
    let work = match (unpushed, meta.pr) {
        (Some((n, Upstream::NoRemote)), _) => {
            format!("No remote: {n} commits of its own on its branch.")
        }
        (Some((0, Upstream::Pushed | Upstream::NeverPushed)), Some(pr)) => {
            format!("Everything is pushed to PR #{pr}.")
        }
        (Some((0, Upstream::Pushed | Upstream::NeverPushed)), None) => {
            "Nothing to push, and no pull request.".to_owned()
        }
        (Some((n, Upstream::Pushed | Upstream::NeverPushed)), Some(pr)) => standing.map_or_else(
            || format!("{n} commits not on PR #{pr} yet."),
            |s| left_for(pr, n, s),
        ),
        (Some((n, Upstream::Pushed | Upstream::NeverPushed)), None) => {
            format!("{n} commits not pushed, no pull request.")
        }
        (None, _) if no_remote => "No remote, and no base to count its commits against.".to_owned(),
        (None, _) => "Its branch could not be read.".to_owned(),
    };
    format!(
        "kitchn heartbeat: {label} ({id}) has been idle {minutes} min. It said: \"{said}\" {work} If its work is finished, mark it done with kitchn done {id} \"<why>\" and kitchn tidy closes its tab. If it waits on something, give the order with kitchn tell or bring it to the owner with kitchn ask."
    )
}

/// What a cook that looks idle waits on: work its pane runs (`work`, as
/// [`crate::procs::pane_work_of`] reads it), else its own inspection still
/// running. An error when its processes cannot be read and no inspection
/// runs: it may be busy, so it is not reported idle.
fn waiting_on(
    work: Result<Vec<crate::procs::Proc>>,
    inspection: Option<&TaskMeta>,
) -> Result<Option<String>> {
    let from_work = work.map(|w| crate::procs::waiting_on(&w));
    match (from_work, inspection) {
        (Ok(Some(what)), _) => Ok(Some(what)),
        (Ok(None) | Err(_), Some(insp)) => Ok(Some(format!("its inspection {}", insp.id))),
        (Ok(None), None) => Ok(None),
        (Err(e), None) => Err(e),
    }
}

/// The task's own inspection that has not finished, if any: a cook's, or a
/// planner's.
pub(crate) fn running_inspection(home: &Home, rex: &impl Rex, cook: &TaskMeta) -> Option<TaskMeta> {
    crate::tidy::inspections_of(home, &cook.id)
        .ok()?
        .into_iter()
        .filter(|i| i.is_open() && i.subject.as_ref() == Some(&cook.id))
        .find(|i| match kitchn_core::observe(home, i, rex) {
            Ok(TaskState::Starting | TaskState::Working | TaskState::Blocked(_)) => true,
            Ok(TaskState::Done | TaskState::Failed) | Err(_) => false,
        })
}

/// Cooks idle past [`IDLE_MINUTES`] since their last turn (from the stop
/// hook) or their last wait ([`idle_for`]), with no open question: their
/// sous-chef is told once per turn. One whose questions or run log cannot
/// be read ([`crate::silence`]) is not called idle. A cook whose pane still runs something,
/// or whose inspection still runs, is busy, not idle: its feed says what it
/// waits on, once per turn, and the sous-chef is not told. Its pull request
/// is read from `tick`.
fn check_idle(home: &Home, rex: &impl Rex, open: &[TaskMeta], confirm: bool, tick: &Tick) {
    let now = now_utc();
    for meta in open.iter().filter(|m| {
        m.role == Role::Cook
            && m.block.is_some()
            && m.done.is_none()
            && m.extra_str("closed_at").is_none()
            && !m.extra.contains_key(kitchn_core::PAUSED)
    }) {
        let Some(turn) = crate::hook::last_turn(home, &meta.id) else {
            continue;
        };
        // Waiting on its own process (kitchn wait-proc) is not idling.
        if crate::wait_proc::waiting(home, &meta.id) {
            continue;
        }
        if meta.extra_str("idle_told").as_deref() == Some(turn.at.as_str()) {
            continue;
        }
        let clock = std::time::SystemTime::now();
        let records = crate::silence::questions(home, &meta.id, clock)
            .and_then(|asked| Ok((asked, crate::silence::last_run_at(home, &meta.id, clock)?)));
        let (asked, run) = match records {
            Ok(records) => records,
            Err(why) => {
                eprintln!("kitchn heartbeat: {}: not called idle: {why}", meta.id);
                continue;
            }
        };
        if asked.iter().any(|q| q.answered_at.is_none()) {
            continue;
        }
        let prompt = crate::hook::last_prompt_at(home, &meta.id);
        let wait = crate::wait_proc::waited_at(home, &meta.id);
        let last = Last {
            prompt: prompt.as_deref(),
            run: run.as_deref(),
            wait: wait.as_deref(),
        };
        let Some(minutes) = idle_for(&turn.at, last, &now).filter(|m| *m >= IDLE_MINUTES) else {
            continue;
        };
        let inspection = running_inspection(home, rex, meta);
        match waiting_on(crate::procs::pane_work_of(rex, meta), inspection.as_ref()) {
            Ok(None) => {}
            Ok(Some(what)) => {
                note_waiting(home, meta, &turn.at, &what, confirm);
                continue;
            }
            Err(e) => {
                eprintln!(
                    "kitchn heartbeat: {}: what it runs is unknown: {e:#}",
                    meta.id
                );
                continue;
            }
        }
        let unpushed =
            crate::push::preview(meta, String::new()).map(|p| (p.commits.len(), p.upstream));
        let no_remote = unpushed.is_none() && crate::push::remote_absent(meta);
        // Asked only when commits look unpushed: a fold leaves them so.
        let standing = unpushed
            .filter(|(n, upstream)| *n > 0 && *upstream != Upstream::NoRemote)
            .and(meta.pr)
            .map(|pr| crate::change_work::of_cook(home, meta, pr, tick.status(&meta.repo)));
        let text = idle_message(
            meta,
            minutes,
            &turn.message,
            unpushed,
            no_remote,
            standing.as_ref(),
        );
        if !confirm {
            println!("would tell the sous-chef: {text}");
            continue;
        }
        if crate::sous::tell(
            &meta.root,
            &crate::outbox::Sender::Kitchn(crate::outbox::Source::Heartbeat),
            &text,
        )
        .is_ok()
        {
            if let Err(e) = home.update(&meta.id, |m| {
                m.extra.insert("idle_told".into(), turn.at.clone().into());
            }) {
                eprintln!("kitchn heartbeat: {}: {e}", meta.id);
            }
            crate::activity::note(
                home,
                meta,
                kitchn_core::ActivityKind::Guard,
                &format!("idle {minutes} min: sous-chef told"),
            );
        }
    }
}

/// Notes in a busy cook's feed what it waits on, once per turn.
fn note_waiting(home: &Home, meta: &TaskMeta, turn_at: &str, what: &str, confirm: bool) {
    let text = format!("waiting on {what}");
    if !confirm {
        println!("{}: {text}", meta.id);
        return;
    }
    if meta.extra_str(WAITING_NOTED).as_deref() == Some(turn_at) {
        return;
    }
    if let Err(e) = home.update(&meta.id, |m| {
        m.extra.insert(WAITING_NOTED.into(), turn_at.into());
    }) {
        eprintln!("kitchn heartbeat: {}: {e}", meta.id);
        return;
    }
    note(home, meta, ActivityKind::Event, &text);
}

/// The turn (its end time) whose wait the feed was told about.
const WAITING_NOTED: &str = "waiting_noted";

pub fn run_heartbeat(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let quiet = Config::load(&home)?.quiet_minutes;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let cutoff = utc_from_unix(now.saturating_sub(u64::from(quiet) * 60));
    let (open, _) = home.open_tasks()?;
    let tick = Tick::read(&home, &open);
    link_prs(&home, &open, confirm, &tick);
    // Read again: PRs found above count for the CI watch.
    let (open, _) = home.open_tasks()?;
    crate::ci::watch(&home, &open, confirm, &tick);
    crate::stack::watch(&home, &open, confirm, &tick);
    let (open, _) = home.open_tasks()?;
    crate::review::watch::heartbeat(&home, &open, confirm, &tick);
    check_idle(&home, &rex, &open, confirm, &tick);
    crate::desk::watch::heartbeat(&home, &rex, confirm, &tick);
    crate::desk::queue::pump(&home, &rex, confirm);
    crate::context::heartbeat(&home, &rex, confirm);
    let (open, _) = home.open_tasks()?;
    for meta in open
        .iter()
        .filter(|m| m.role == Role::Cook && m.block.is_some())
    {
        if !matches!(state_of(&home, meta, &rex), Ok(TaskState::Working))
            || crate::wait_proc::waiting(&home, &meta.id)
        {
            continue;
        }
        if quiet == 0 {
            // Still keep the feed current.
            beat(&home, &rex, meta, "", quiet, confirm)?;
            continue;
        }
        if let Err(e) = beat(&home, &rex, meta, &cutoff, quiet, confirm) {
            eprintln!("kitchn heartbeat: {}: {e}", meta.id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUT: &str = "2026-12-17T10:00:00Z";

    #[test]
    fn prs_are_looked_for_only_on_pushed_branches_that_moved_or_after_a_while() {
        let now = "2026-12-17T10:40:00Z";
        assert!(!worth_looking(None, None, None, now));
        assert!(worth_looking(Some("abc"), None, None, now));
        assert!(worth_looking(
            Some("def"),
            Some("abc"),
            Some("2026-12-17T10:39:00Z"),
            now
        ));
        assert!(!worth_looking(
            Some("abc"),
            Some("abc"),
            Some("2026-12-17T10:20:00Z"),
            now
        ));
        assert!(worth_looking(
            Some("abc"),
            Some("abc"),
            Some("2026-12-17T10:05:00Z"),
            now
        ));
    }

    #[test]
    fn a_status_counts_as_asked_only_once_it_was_typed() {
        let card = include_str!("../tests/fixtures/screens/claude-announcement.txt");
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(dir.path().join("home"));
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-c1", "role": "cook", "repo": "acme/app", "root": "/r", "agent": "claude",
            "block": "block:1", "created_at": "2026-12-17T08:00:00Z"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        // What it said last is already in its feed.
        let said = latest_message(card).unwrap_or_default();
        note(&home, &meta, ActivityKind::Screen, &said);
        let screen = dir.path().join("screen");
        let rex = crate::test_rex::script(
            dir.path(),
            &format!(
                "  capture*) cat '{}'; exit 0 ;;\n  send*) exit 0 ;;",
                screen.display()
            ),
        );
        let asked = |shown: &str| {
            std::fs::write(&screen, shown).unwrap_or_else(|e| unreachable!("{e}"));
            beat(&home, &rex, &meta, "9999", 30, true).unwrap_or_else(|e| unreachable!("{e:#}"));
            let now = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
            let typed = crate::test_rex::calls(dir.path()).contains("Status check");
            (now.extra_str("status_requested_at").is_some(), typed)
        };
        assert_eq!(asked(card), (false, false));
        let prompt = format!("{said}\n\n{}", prompt_box());
        assert_eq!(asked(&prompt), (true, true));
    }

    #[test]
    fn a_cook_whose_feed_cannot_tell_is_asked_for_no_status() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let home = Home::new(dir.path().join("home"));
        let meta: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "acme-c1", "role": "cook", "repo": "acme/app", "root": "/r", "agent": "claude",
            "block": "block:1", "created_at": "2026-12-17T08:00:00Z"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        home.save(&meta).unwrap_or_else(|e| unreachable!("{e}"));
        // Its screen says nothing new.
        let screen = dir.path().join("screen");
        std::fs::write(&screen, prompt_box()).unwrap_or_else(|e| unreachable!("{e}"));
        let rex = crate::test_rex::script(
            dir.path(),
            &format!(
                "  capture*) cat '{}'; exit 0 ;;\n  send*) exit 0 ;;",
                screen.display()
            ),
        );
        let asked = || {
            beat(&home, &rex, &meta, "9999", 30, true).unwrap_or_else(|e| unreachable!("{e:#}"));
            let now = home.load(&meta.id).unwrap_or_else(|e| unreachable!("{e}"));
            let typed = crate::test_rex::calls(dir.path()).contains("Status check");
            (now.extra_str("status_requested_at").is_some(), typed)
        };
        let feed = home.task_dir(&meta.id).join("activity.jsonl");
        std::fs::create_dir(&feed).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(asked(), (false, false), "it cannot be read");
        std::fs::remove_dir(&feed).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(&feed, "{torn\n").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(asked(), (false, false), "a line cut short just now");
        // Long ago, that line is no news: quiet since it was created.
        std::fs::File::options()
            .write(true)
            .open(&feed)
            .and_then(|f| f.set_modified(UNIX_EPOCH))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(asked(), (true, true));
    }

    /// The empty prompt's box alone.
    fn prompt_box() -> &'static str {
        let prompt = crate::test_rex::PROMPT;
        prompt
            .find("──")
            .and_then(|at| prompt.get(at..))
            .unwrap_or(prompt)
    }

    #[test]
    fn idle_counts_from_the_turn_unless_it_ran_something_since() {
        let now = "2026-12-17T12:10:00Z";
        let ran = |turn: &str, run| {
            let last = Last {
                run,
                ..Last::default()
            };
            idle_for(turn, last, now)
        };
        let turn = "2026-12-17T12:00:00Z";
        assert_eq!(ran(turn, None), Some(10));
        assert_eq!(ran(turn, Some("2026-12-17T11:59:00Z")), Some(10));
        assert_eq!(ran(turn, Some("2026-12-17T12:01:00Z")), None);
        assert_eq!(ran("garbage", None), None);
        // To the millisecond; an older whole-second run is its second's start.
        let turn = "2026-12-17T12:00:00.700Z";
        assert_eq!(ran(turn, Some("2026-12-17T12:00:00Z")), Some(10));
        assert_eq!(ran(turn, Some("2026-12-17T12:00:00.600Z")), Some(10));
        assert_eq!(ran(turn, Some("2026-12-17T12:00:00.900Z")), None);
        assert_eq!(ran(turn, Some("2026-12-17T12:00:01Z")), None);
    }

    #[test]
    fn a_turn_started_since_the_last_one_ended_is_not_idle() {
        let prompted = |prompt| {
            let last = Last {
                prompt: Some(prompt),
                ..Last::default()
            };
            idle_for("2026-12-17T12:00:00.700Z", last, "2026-12-17T12:10:00.700Z")
        };
        assert_eq!(prompted("2026-12-17T12:00:00.701Z"), None);
        // The turn that ended began before its end.
        assert_eq!(prompted("2026-12-17T12:00:00.700Z"), Some(10));
        assert_eq!(prompted("2026-12-17T11:50:00.000Z"), Some(10));
        assert_eq!(prompted("garbage"), Some(10));
    }

    #[test]
    fn idle_counts_from_the_end_of_a_wait_after_the_turn() {
        let waited = |wait| {
            let last = Last {
                wait: Some(wait),
                ..Last::default()
            };
            idle_for("2026-12-17T12:00:00.000Z", last, "2026-12-17T12:22:00.000Z")
        };
        assert_eq!(waited("2026-12-17T12:22:00.000Z"), Some(0));
        assert_eq!(waited("2026-12-17T12:15:00.000Z"), Some(7));
        // A wait within the turn changes nothing, nor one that does not read.
        assert_eq!(waited("2026-12-17T11:59:00.000Z"), Some(22));
        assert_eq!(waited("garbage"), Some(22));
    }

    #[test]
    fn the_idle_message_says_what_is_left_to_push() {
        let mut m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "eu-i105", "role": "cook", "repo": "x/eu", "root": "/r", "agent": "claude"
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        m.issue = Some(105);
        m.pr = Some(113);
        let text = idle_message(
            &m,
            7,
            "Should I push\n the fix?",
            Some((0, Upstream::Pushed)),
            false,
            None,
        );
        assert!(
            text.contains("cook #105 (eu-i105) has been idle 7 min"),
            "{text}"
        );
        assert!(text.contains("\"Should I push the fix?\""));
        assert!(text.contains("Everything is pushed to PR #113."));
        assert!(
            idle_message(&m, 7, "", Some((2, Upstream::Pushed)), false, None)
                .contains("2 commits not on PR #113 yet.")
        );
        let none = idle_message(&m, 7, "", Some((3, Upstream::NoRemote)), false, None);
        assert!(none.contains("No remote: 3 commits of its own"), "{none}");
        assert!(!none.contains("could not be read"));
        assert!(idle_message(&m, 7, "", None, false, None).contains("could not be read"));
        let bare = idle_message(&m, 7, "", None, true, None);
        assert!(bare.contains("No remote, and no base"), "{bare}");
    }

    #[test]
    fn commits_a_folded_or_merged_pull_request_holds_are_not_left() {
        let m: TaskMeta = serde_json::from_value(serde_json::json!({
            "id": "eu-i105", "role": "cook", "repo": "x/eu", "root": "/r",
            "agent": "claude", "pr": 113
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let said = |standing: Result<Standing>| {
            idle_message(
                &m,
                7,
                "",
                Some((3, Upstream::Pushed)),
                false,
                Some(&standing),
            )
        };
        let at = |state, files| {
            said(Ok(Standing {
                number: 113,
                state,
                head: "f".repeat(40),
                files,
            }))
        };
        for (state, word) in [
            (ChangeState::Open, "open"),
            (ChangeState::Merged, "merged"),
            (ChangeState::Closed, "closed"),
        ] {
            let text = at(state, Files::Same);
            assert!(
                text.contains(&format!(" PR #113 is {word} with all its work. ")),
                "{text}"
            );
            assert!(!text.contains("commits not"), "{text}");
        }
        let merged = at(ChangeState::Merged, Files::Differ);
        assert!(
            merged.contains("PR #113 is merged; its branch now has other files."),
            "{merged}"
        );
        assert!(!merged.contains("commits not"), "{merged}");
        assert!(at(ChangeState::Open, Files::Differ).contains("3 commits not on PR #113 yet."));
        assert!(
            at(ChangeState::Closed, Files::Differ)
                .contains("3 commits not on PR #113, which is closed.")
        );
        let unread = said(Err(anyhow::anyhow!("no answer")));
        assert!(
            unread.contains("3 commits not on origin; PR #113 could not be read: no answer."),
            "{unread}"
        );
    }

    #[test]
    fn recent_activity_needs_nothing() {
        assert_eq!(
            decide("2026-12-17T10:05:00Z", None, None, CUT),
            Step::Nothing
        );
    }

    #[test]
    fn quiet_asks_then_escalates_once() {
        let heard = "2026-12-17T09:00:00Z";
        assert_eq!(decide(heard, None, None, CUT), Step::Request);
        // Asked 10 minutes ago: wait.
        assert_eq!(
            decide(heard, Some("2026-12-17T10:20:00Z"), None, CUT),
            Step::Nothing
        );
        // Asked before the cutoff and still quiet: tell the sous-chef, once.
        assert_eq!(
            decide(heard, Some("2026-12-17T09:30:00Z"), None, CUT),
            Step::Escalate
        );
        assert_eq!(
            decide(
                heard,
                Some("2026-12-17T09:30:00Z"),
                Some("2026-12-17T09:31:00Z"),
                CUT
            ),
            Step::Nothing
        );
    }

    #[test]
    fn hearing_back_resets_the_ladder() {
        // A request older than the last activity no longer counts.
        assert_eq!(
            decide(
                "2026-12-17T09:40:00Z",
                Some("2026-12-17T09:30:00Z"),
                Some("2026-12-17T09:35:00Z"),
                CUT
            ),
            Step::Request
        );
    }

    fn work(command: &str) -> Vec<crate::procs::Proc> {
        vec![crate::procs::Proc {
            pid: 211,
            ppid: 210,
            secs: 245,
            cpu: 0.0,
            mem_mib: 1,
            command: command.into(),
        }]
    }

    fn insp() -> TaskMeta {
        serde_json::from_value(serde_json::json!({
            "id": "r-i1-inspect-1", "role": "inspector", "repo": "o/r", "root": "/r",
            "agent": "codex", "subject": "r-i1",
        }))
        .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_cook_running_a_command_waits_on_it_and_is_not_idle() {
        assert_eq!(
            waiting_on(Ok(work("just check")), None)
                .ok()
                .flatten()
                .as_deref(),
            Some("just check (4m)")
        );
        // Its command first, then its inspection.
        let i = insp();
        assert_eq!(
            waiting_on(Ok(work("just check")), Some(&i))
                .ok()
                .flatten()
                .as_deref(),
            Some("just check (4m)")
        );
    }

    #[test]
    fn a_cook_whose_inspection_runs_waits_on_it_and_is_not_idle() {
        let i = insp();
        assert_eq!(
            waiting_on(Ok(Vec::new()), Some(&i))
                .ok()
                .flatten()
                .as_deref(),
            Some("its inspection r-i1-inspect-1")
        );
        // An unreadable process list does not hide a running inspection.
        assert_eq!(
            waiting_on(Err(anyhow::anyhow!("ps failed")), Some(&i))
                .ok()
                .flatten()
                .as_deref(),
            Some("its inspection r-i1-inspect-1")
        );
    }

    #[test]
    fn only_a_cook_with_nothing_running_is_idle_and_unknown_is_not_idle() {
        assert_eq!(waiting_on(Ok(Vec::new()), None).ok(), Some(None));
        assert!(waiting_on(Err(anyhow::anyhow!("ps failed")), None).is_err());
    }

    #[test]
    fn latest_message_is_one_line() {
        let screen =
            "⏺ Bash(cargo test)\n  ⎿ ok\n⏺ Tests are green.\n  Next I commit.\n✻ Worked for 3m\n❯ ";
        assert_eq!(
            latest_message(screen).as_deref(),
            Some("Tests are green. Next I commit.")
        );
        assert_eq!(latest_message("plain shell $"), None);
    }
}
