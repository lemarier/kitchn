//! `kitchn heartbeat`: keeps every working cook's activity feed current and
//! makes sure a cook never goes silent for long.
//!
//! - Its latest message is read from its tab and added to the feed when it
//!   changed (no tokens, no cooperation needed).
//! - Quiet past the settings' `quietMinutes` (no ping, no new message, no
//!   question): it is asked for a status in its tab, on the sous-chef's behalf.
//! - Still quiet as long again after that: its sous-chef is told, and decides.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use kitchn_core::{
    ActivityKind, Config, Home, Rex, RexCli, Role, TaskMeta, TaskState, recent_activity, state_of,
};

use crate::activity::note;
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
    let heard = feed
        .iter()
        .rev()
        .find(|a| a.kind != ActivityKind::Guard)
        .map(|a| a.at.clone())
        .or_else(|| meta.created_at.clone())
        .unwrap_or_default();
    let label = meta
        .issue
        .map_or_else(|| meta.id.to_string(), |i| format!("cook #{i}"));
    let mut fresh = meta.clone();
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
            rex.send_line(
                block,
                &format!(
                    "Status check from the sous-chef: nothing from you in {quiet} min. Run kitchn ping \"<one line: where you are>\" --next \"<what you do next>\" now, then carry on. If you are stuck, say so with kitchn ask."
                ),
            )?;
            note(
                home,
                meta,
                ActivityKind::Guard,
                &format!("quiet {quiet} min: asked for a status"),
            );
            fresh
                .extra
                .insert("status_requested_at".into(), now_utc().into());
            home.save(&fresh)?;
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
            let _ = crate::sous::tell(&meta.root, &text);
            fresh
                .extra
                .insert("quiet_escalated_at".into(), now_utc().into());
            home.save(&fresh)?;
        }
    }
    Ok(())
}

/// `kitchn heartbeat [--confirm]`.
pub fn run_heartbeat(confirm: bool) -> Result<()> {
    let home = Home::from_env()?;
    let rex = RexCli::from_env();
    let quiet = Config::load(&home)?.quiet_minutes;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let cutoff = utc_from_unix(now.saturating_sub(u64::from(quiet) * 60));
    let (open, _) = home.open_tasks()?;
    for meta in open
        .iter()
        .filter(|m| m.role == Role::Cook && m.block.is_some())
    {
        if !matches!(state_of(&home, meta, &rex), Ok(TaskState::Working)) {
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
