//! When the owner needs a review: `--by "2026-12-23 16:30 CET"`, kept in
//! seconds since 1970 and shown as a countdown.

use anyhow::{Context, Result, bail};

/// Zones by the names people write, with their offsets from UTC in
/// minutes.
const ZONES: &[(&str, i64)] = &[
    ("UTC", 0),
    ("GMT", 0),
    ("Z", 0),
    ("WET", 0),
    ("CET", 60),
    ("WEST", 60),
    ("BST", 60),
    ("CEST", 120),
    ("EET", 120),
    ("EEST", 180),
    ("EST", -300),
    ("EDT", -240),
    ("CST", -360),
    ("CDT", -300),
    ("MST", -420),
    ("MDT", -360),
    ("PST", -480),
    ("PDT", -420),
];

/// A zone's offset from UTC in minutes: a name from [`ZONES`] or a
/// numeric offset.
fn zone_offset(zone: &str) -> Option<i64> {
    ZONES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(zone))
        .map(|(_, offset)| *offset)
        .or_else(|| numeric_offset(zone))
}

/// `+01:00`, `-0500`, `+02`.
fn numeric_offset(zone: &str) -> Option<i64> {
    let (sign, rest) = match zone.as_bytes().first()? {
        b'+' => (1, zone.get(1..)?),
        b'-' => (-1, zone.get(1..)?),
        _ => return None,
    };
    let digits: String = rest.chars().filter(|c| *c != ':').collect();
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m) = match digits.len() {
        2 => (digits.parse::<i64>().ok()?, 0),
        4 => (
            digits.get(..2)?.parse::<i64>().ok()?,
            digits.get(2..)?.parse::<i64>().ok()?,
        ),
        _ => return None,
    };
    (h <= 14 && m < 60).then_some(sign * (h * 60 + m))
}

/// `2026-12-23 16:30 CET` (also `2026-12-23T16:30`, a numeric offset such
/// as `+01:00`, or UTC): seconds since 1970. The zone is required: a
/// deadline read in the wrong zone is hours off.
///
/// # Errors
/// When the date, the time or the zone does not read.
pub fn parse(text: &str) -> Result<u64> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let (date, time, zone) = match words.as_slice() {
        [date, time, zone] => (*date, *time, *zone),
        [stamp, zone] if stamp.contains('T') => {
            let (d, t) = stamp.split_once('T').unwrap_or_default();
            (d, t, *zone)
        }
        _ => bail!("--by {text:?}: give a date, a time and a zone, as in \"2026-12-23 16:30 CET\""),
    };
    let offset = zone_offset(zone).with_context(|| {
        format!("--by {text:?}: unknown zone {zone:?}; use UTC, CET, EST, +01:00…")
    })?;
    let hm: Vec<&str> = time.split(':').collect();
    let (h, m) = match hm.as_slice() {
        [h, m] => (*h, *m),
        _ => bail!("--by {text:?}: the time is HH:MM"),
    };
    let ok_num = |s: &str, max: u32| s.len() == 2 && s.parse::<u32>().is_ok_and(|v| v <= max);
    if !ok_num(h, 23) || !ok_num(m, 59) {
        bail!("--by {text:?}: the time is HH:MM");
    }
    let naive = kitchn_core::unix_from_utc(&format!("{date}T{h}:{m}:00Z"))
        .with_context(|| format!("--by {text:?}: the date is YYYY-MM-DD"))?;
    let naive = i64::try_from(naive).context("--by: date out of range")?;
    u64::try_from(naive - offset * 60).context("--by: date out of range")
}

/// How long until `due`, compact: `due in 2d 3h`, `due in 45m`, `overdue
/// by 1h 5m`.
#[must_use]
pub fn countdown(due: u64, now: u64) -> String {
    let span = |secs: u64| {
        let (d, h, m) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
        match (d, h) {
            (0, 0) => format!("{m}m"),
            (0, _) => format!("{h}h {m}m"),
            _ => format!("{d}d {h}h"),
        }
    };
    if due >= now {
        format!("due in {}", span(due - now))
    } else {
        format!("overdue by {}", span(now - due))
    }
}

/// `due` as UTC and its countdown, as a brief says it.
#[must_use]
pub fn said(due: u64, now: u64) -> String {
    let at = kitchn_core::utc_from_unix(due);
    let at = at.get(..16).unwrap_or(&at).replace('T', " ");
    format!("{at} UTC ({})", countdown(due, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> u64 {
        kitchn_core::unix_from_utc(text).unwrap_or_else(|| unreachable!("{text}"))
    }

    #[test]
    fn a_deadline_reads_in_its_zone() {
        assert_eq!(
            parse("2026-12-23 16:30 CET").ok(),
            Some(at("2026-12-23T15:30:00Z"))
        );
        assert_eq!(
            parse("2026-12-23 16:30 UTC").ok(),
            Some(at("2026-12-23T16:30:00Z"))
        );
        assert_eq!(
            parse("2026-12-23 10:30 EST").ok(),
            Some(at("2026-12-23T15:30:00Z"))
        );
        assert_eq!(
            parse("2026-12-23 09:30 CST").ok(),
            Some(at("2026-12-23T15:30:00Z"))
        );
        assert_eq!(
            parse("2026-12-23T16:30 +01:00").ok(),
            Some(at("2026-12-23T15:30:00Z"))
        );
        assert_eq!(
            parse("2026-12-23 11:00 -0430").ok(),
            Some(at("2026-12-23T15:30:00Z"))
        );
    }

    #[test]
    fn a_deadline_without_a_zone_or_that_does_not_read_is_refused() {
        for bad in [
            "2026-12-23 16:30",
            "tomorrow",
            "2026-12-23 16:30 XYZ",
            "2026-12-23 25:30 CET",
            "2026-12-23 16:3 CET",
            "2026-13-40 16:30 CET",
            "2026-12-23 16:30 +1:00",
            "",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} read");
        }
    }

    #[test]
    fn the_countdown_is_compact_and_says_when_late() {
        let due = at("2026-12-23T15:30:00Z");
        assert_eq!(countdown(due, at("2026-12-21T12:30:00Z")), "due in 2d 3h");
        assert_eq!(countdown(due, at("2026-12-23T13:00:00Z")), "due in 2h 30m");
        assert_eq!(countdown(due, at("2026-12-23T15:15:00Z")), "due in 15m");
        assert_eq!(countdown(due, due), "due in 0m");
        assert_eq!(
            countdown(due, at("2026-12-23T16:35:00Z")),
            "overdue by 1h 5m"
        );
        assert_eq!(
            said(due, at("2026-12-23T13:00:00Z")),
            "2026-12-23 15:30 UTC (due in 2h 30m)"
        );
    }
}
