//! The points of a review as a fix round takes them.

use std::fmt::Write as _;

use anyhow::{Result, bail};
use kitchn_core::{Home, TaskMeta};

use super::{Ledger, NodeId, Place, Point, github, supported};
use crate::adopt::quote;
use crate::code_host::CodeHost;

/// The most points one round takes: the rest wait for the next.
const MAX_ROUND_POINTS: usize = 40;

/// The round of the points an adopted pull request's first brief carries.
pub const ADOPTION: u32 = 0;

/// A point as a round was given it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Given {
    n: u32,
    /// The last comment the brief holds of it.
    latest: NodeId,
}

#[cfg(test)]
impl Given {
    pub(super) const fn for_tests(n: u32, latest: NodeId) -> Self {
        Self { n, latest }
    }
}

/// The points a fix round takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handed {
    /// Which they are.
    pub points: Vec<Given>,
    /// What the brief says of them, everything others wrote quoted.
    pub brief: String,
}

/// Reads the review of `meta`'s pull request and gives the points a fix
/// round takes: those no round took yet, or with `again` every undecided
/// one. `None` where kitchn does not handle reviews.
///
/// # Errors
/// When the review does not read, or has no such point: each review gets
/// one round.
pub fn for_round(
    home: &Home,
    meta: &TaskMeta,
    host: &CodeHost,
    again: bool,
) -> Result<Option<Handed>> {
    if !supported(host) {
        return Ok(None);
    }
    let mut ledger = Ledger::hold(home, meta)?;
    let live = github::read(host, ledger.record.pr, &meta.id)?;
    if !live.open {
        bail!("#{} is merged or closed", ledger.record.pr);
    }
    ledger.record.merge(live);
    ledger.save()?;
    let record = &ledger.record;
    let taken: Vec<&Point> = record
        .points
        .iter()
        .filter(|p| p.undecided() && (again || p.round.is_none()))
        .take(MAX_ROUND_POINTS)
        .collect();
    if taken.is_empty() {
        if record.points.iter().any(Point::undecided) {
            bail!(
                "every open point of #{}'s review had its round: kitchn review list --task {} shows them; --again gives them another",
                record.pr,
                meta.id
            );
        }
        bail!("#{}'s review has no open point", record.pr);
    }
    Ok(Some(Handed {
        points: taken
            .iter()
            .map(|p| Given {
                n: p.n,
                latest: p.latest.clone(),
            })
            .collect(),
        brief: brief(&taken),
    }))
}

/// Keeps the review of a pull request `meta` just adopted: its first brief
/// carries the threads, so no fix round is due for them.
///
/// # Errors
/// When the review does not read or the points cannot be written.
pub fn adopted(home: &Home, meta: &TaskMeta, host: &CodeHost) -> Result<()> {
    let mut ledger = Ledger::hold(home, meta)?;
    ledger.refresh(host, &meta.id)?;
    for p in &mut ledger.record.points {
        match p.place {
            Place::Thread { .. } => p.round = Some(ADOPTION),
            Place::Review | Place::Comment => {}
        }
    }
    ledger.save()
}

/// Marks `points` as given to fix round `round`, but one where somebody
/// wrote since: the brief lacks those words, so it is left for the next.
///
/// # Errors
/// When the points cannot be read or written.
pub fn handed(home: &Home, meta: &TaskMeta, points: &[Given], round: u32) -> Result<()> {
    let mut ledger = Ledger::hold(home, meta)?;
    for p in &mut ledger.record.points {
        if points.iter().any(|g| g.n == p.n && g.latest == p.latest) {
            p.round = Some(round);
        }
    }
    ledger.save()
}

/// `points` for a brief: a heading each, with nothing in it others wrote,
/// then who said what where, quoted.
pub(super) fn brief(points: &[&Point]) -> String {
    let mut out = String::new();
    for p in points {
        let outdated = match &p.place {
            Place::Thread { outdated: true, .. } => {
                " (outdated: the code under it changed since; check whether it still holds)"
            }
            Place::Thread { .. } | Place::Review | Place::Comment => "",
        };
        // Writing to a String does not fail.
        let _ = writeln!(out, "#### Point {}{outdated}\n", p.n);
        let mut text = format!("At: {}\n", p.at());
        for s in &p.said {
            let _ = writeln!(text, "\n{}:\n{}", s.author, s.text);
        }
        let _ = writeln!(out, "{}\n", quote(&text));
    }
    out
}
