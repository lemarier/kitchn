//! The heartbeat's look at what was said on each cook's pull request: the
//! tick's shared status read says whether anything was, and only then is it
//! read. The sous-chef is told once of what is new; it starts the round.

use anyhow::{Context, Result};
use kitchn_core::{ActivityKind, Home, Role, TaskMeta};

use super::{Ledger, Point, Record};
use crate::github_status::{Activity, Pull, Tick};
use crate::outbox::{Key, Sender, Source};
use crate::sous::Delivery;

/// Whether what was said, `now`, is to be read: something was, since the
/// last whole read.
fn worth_reading(record: Option<&Record>, now: &Activity) -> bool {
    match record.and_then(|r| r.seen.as_ref()) {
        Some(seen) => seen != now,
        None => !now.is_silent(),
    }
}

/// The line about the points no round took yet; none when there are none.
/// It names who spoke, never what they wrote.
fn news(meta: &TaskMeta, record: &Record, owner: &str) -> Option<String> {
    let fresh: Vec<&Point> = record.fresh().collect();
    if fresh.is_empty() {
        return None;
    }
    let mut who: Vec<&str> = fresh
        .iter()
        .filter_map(|p| p.said.last())
        .map(|s| s.author.as_str())
        .filter(|a| kitchn_core::valid_login(a))
        .collect();
    who.sort_unstable();
    who.dedup();
    let from = if who.is_empty() {
        String::new()
    } else {
        format!(", from {}", who.join(", "))
    };
    let (id, pr) = (&meta.id, record.pr);
    let points = if fresh.len() == 1 { "point" } else { "points" };
    Some(format!(
        "kitchn: the review of PR #{pr} ({id}) has {} new {points}{from} | Once its turn is over, give them one fix round: kitchn fix {id} --pr-threads. It fixes, rejects or asks about each. When its commits are pushed, kitchn review reply --task {id} asks {owner} to post the replies.",
        fresh.len()
    ))
}

/// The heartbeat's pass over every cook's pull request on GitHub, from
/// `tick`; a failure on one is said and the rest go on. With `confirm` false
/// it only says what it would do.
pub fn heartbeat(home: &Home, open: &[TaskMeta], confirm: bool, tick: &Tick) {
    for meta in open.iter().filter(|m| m.role == Role::Cook) {
        let pull = meta
            .pr
            .and_then(|pr| tick.status(&meta.repo).and_then(|s| s.pull(pr)));
        let Some(pull) = pull else {
            continue;
        };
        if let Err(e) = look(home, meta, pull, confirm) {
            eprintln!(
                "kitchn heartbeat: {}: the review of #{}: {e:#}",
                meta.id, pull.change.number
            );
        }
    }
}

fn look(home: &Home, meta: &TaskMeta, pull: &Pull, confirm: bool) -> Result<()> {
    let pr = pull.change.number;
    if !pull.change.is_open() {
        if confirm {
            super::reply::withdraw(home, meta, &format!("#{pr} is merged or closed"))?;
        }
        return Ok(());
    }
    let mut record = super::load(home, meta)?;
    if worth_reading(record.as_ref(), &pull.activity) {
        if !confirm {
            println!("{}: would read the review of #{pr}", meta.id);
            return Ok(());
        }
        // Kept as seen only once read: a refused read is tried next tick.
        let mut ledger = Ledger::hold(home, meta)?;
        ledger.refresh(&crate::ci::host_for(home, meta), &meta.id)?;
        ledger.record.seen = Some(pull.activity.clone());
        ledger.save()?;
        record = Some(ledger.record.clone());
    }
    match record {
        // An adopted task that never started has them in its brief.
        Some(record) if confirm && !meta.awaiting_start() => tell(home, meta, &record),
        Some(_) | None => Ok(()),
    }
}

/// Tells the sous-chef of the points no round took yet, once for what was
/// said until now.
fn tell(home: &Home, meta: &TaskMeta, record: &Record) -> Result<()> {
    let Some(seen) = record.seen.as_ref() else {
        return Ok(());
    };
    if record.told.as_ref() == Some(seen) {
        return Ok(());
    }
    if let Some(text) = news(meta, record, &crate::ask::owner(home)) {
        let key = Key::once(&format!(
            "review {} #{} {}",
            meta.id,
            record.pr,
            serde_json::to_string(seen)?
        ))?;
        let from = Sender::Kitchn(Source::Heartbeat);
        match crate::sous::tell_once(&meta.root, &key, &from, &text)
            .context("the sous-chef did not hear of it")?
        {
            Delivery::Told | Delivery::Queued => {}
            // Said once it is on again.
            Delivery::Off => return Ok(()),
        }
        crate::activity::note(
            home,
            meta,
            ActivityKind::Event,
            &format!(
                "{} new points in the review of #{}: sous-chef told",
                record.fresh().count(),
                record.pr
            ),
        );
    }
    let mut ledger = Ledger::hold(home, meta)?;
    ledger.record.told = Some(seen.clone());
    ledger.save()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(reviews: u64, last: &str) -> Activity {
        Activity {
            reviews,
            last_review: Some(last.to_owned()),
            ..Activity::default()
        }
    }

    #[test]
    fn a_review_is_read_only_when_something_was_said_since() {
        assert!(!worth_reading(None, &Activity::default()), "silent");
        assert!(worth_reading(None, &said(1, "PRR_1")));
        let mut record = Record::of(12);
        assert!(!worth_reading(Some(&record), &Activity::default()));
        record.seen = Some(said(1, "PRR_1"));
        assert!(!worth_reading(Some(&record), &said(1, "PRR_1")));
        assert!(worth_reading(Some(&record), &said(2, "PRR_2")));
        // One deleted and one added: the same count, another id.
        assert!(worth_reading(Some(&record), &said(1, "PRR_9")));
        // Read before, all of it deleted since.
        assert!(worth_reading(Some(&record), &Activity::default()));
    }
}
