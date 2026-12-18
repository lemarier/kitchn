//! Times as kitchn records them: RFC 3339 UTC to the second,
//! `2026-12-17T14:05:09Z`, or to the nanosecond where order matters within
//! a second, `2026-12-17T14:05:09.123456789Z`.

use std::time::{SystemTime, UNIX_EPOCH};

/// Now, in UTC, as `2026-12-17T14:05:09Z`.
#[must_use]
pub fn now_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    utc_from_unix(secs)
}

/// Now, in UTC to the millisecond, as `2026-12-17T14:05:09.123Z`: for
/// records whose order within a second matters (`kitchn done`, a ping).
#[must_use]
pub fn now_utc_millis() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    millis_from(now.as_secs(), now.subsec_millis())
}

/// `secs` and `millis` (below 1000) as `2026-12-17T14:05:09.123Z`.
fn millis_from(secs: u64, millis: u32) -> String {
    let whole = utc_from_unix(secs);
    format!("{}.{millis:03}Z", whole.strip_suffix('Z').unwrap_or(&whole))
}

/// Now, in UTC to the nanosecond, as `2026-12-17T14:05:09.123456789Z`.
#[must_use]
pub fn now_utc_precise() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = utc_from_unix(now.as_secs());
    let whole = secs.strip_suffix('Z').unwrap_or(&secs);
    format!("{whole}.{:09}Z", now.subsec_nanos())
}

/// A time as [`utc_from_unix`] or [`now_utc_precise`] writes it, in
/// nanoseconds since 1970; `None` for any other form.
#[must_use]
pub fn unix_nanos_from_utc(at: &str) -> Option<u128> {
    let body = at.strip_suffix('Z')?;
    let (whole, nanos) = match body.split_once('.') {
        Some((whole, frac)) => {
            if frac.is_empty() || frac.len() > 9 || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let scaled = format!("{frac:0<9}").parse::<u128>().ok()?;
            (whole, scaled)
        }
        None => (body, 0),
    };
    let secs = unix_from_utc(&format!("{whole}Z"))?;
    Some(u128::from(secs) * 1_000_000_000 + nanos)
}

/// Seconds since 1970 as an RFC 3339 UTC time (civil-from-days, H. Hinnant).
#[must_use]
pub fn utc_from_unix(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

/// `2026-12-17T14:05:09Z`, as [`utc_from_unix`] writes it, in seconds since
/// 1970, its fraction of a second dropped (as [`now_utc_precise`] writes
/// it); `None` for any other form or a time before 1970.
#[must_use]
pub fn unix_from_utc(at: &str) -> Option<u64> {
    let body = at.strip_suffix('Z')?;
    let body = match body.split_once('.') {
        Some((whole, frac))
            if !frac.is_empty() && frac.len() <= 9 && frac.bytes().all(|b| b.is_ascii_digit()) =>
        {
            whole
        }
        Some(_) => return None,
        None => body,
    };
    let (date, time) = body.split_once('T')?;
    let num = |s: &str, len: usize| -> Option<i64> {
        (s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    let mut ymd = date.split('-');
    let year = num(ymd.next()?, 4)?;
    let month = num(ymd.next()?, 2)?;
    let day = num(ymd.next()?, 2)?;
    let mut hms = time.split(':');
    let hour = num(hms.next()?, 2)?;
    let min = num(hms.next()?, 2)?;
    let sec = num(hms.next()?, 2)?;
    if ymd.next().is_some()
        || hms.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || min > 59
        || sec > 59
    {
        return None;
    }
    // Days from civil (H. Hinnant), the inverse of utc_from_unix.
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let yoe = shifted.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hour * 3_600 + min * 60 + sec).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_times_read_back_to_their_seconds() {
        for secs in [0, 1_766_066_709, 951_782_400, 4_102_444_799] {
            assert_eq!(unix_from_utc(&utc_from_unix(secs)), Some(secs));
        }
        assert_eq!(unix_from_utc("1970-01-01T00:00:00Z"), Some(0));
    }

    #[test]
    fn other_time_forms_are_refused() {
        for bad in [
            "",
            "2026-12-17T14:05:09",
            "2026-12-17 14:05:09Z",
            "2026-13-01T00:00:00Z",
            "2026-12-17T24:00:00Z",
            "2026-12-17T14:05:09+01:00",
            "1969-12-31T23:59:59Z",
            "2026-1-17T14:05:09Z",
        ] {
            assert_eq!(unix_from_utc(bad), None, "{bad}");
        }
    }

    #[test]
    fn unix_epoch_and_a_known_date() {
        assert_eq!(utc_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_from_unix(1_797_516_309), "2026-12-17T14:05:09Z");
    }

    #[test]
    fn millisecond_times_read_back_to_the_millisecond() {
        let at = millis_from(951_782_400, 7);
        assert_eq!(at, "2000-02-29T00:00:00.007Z");
        assert_eq!(
            unix_nanos_from_utc(&at),
            Some(951_782_400 * 1_000_000_000 + 7_000_000)
        );
        assert_eq!(unix_from_utc(&at), Some(951_782_400));
    }

    #[test]
    fn millisecond_times_keep_their_order_within_a_second() {
        let (early, late) = (millis_from(10, 0), millis_from(10, 999));
        assert!(unix_nanos_from_utc(&early) < unix_nanos_from_utc(&late));
        // A whole-second record of that second reads as its start.
        assert_eq!(
            unix_nanos_from_utc(&utc_from_unix(10)),
            unix_nanos_from_utc(&early)
        );
    }

    #[test]
    fn now_in_milliseconds_has_three_digits_and_is_now() {
        let secs_now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        };
        let before = secs_now();
        let at = now_utc_millis();
        let after = secs_now();
        let frac = at
            .strip_suffix('Z')
            .and_then(|b| b.split_once('.'))
            .map(|(_, f)| f.len());
        assert_eq!(frac, Some(3), "{at}");
        let secs = unix_from_utc(&at).unwrap_or_default();
        assert!((before..=after).contains(&secs), "{at}");
    }

    #[test]
    fn leap_day() {
        assert_eq!(utc_from_unix(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn precise_times_keep_their_order_within_a_second_and_read_as_seconds() {
        let at = now_utc_precise();
        let secs = unix_from_utc(&at).unwrap_or_default();
        assert!(secs > 0, "{at}");
        let nanos = unix_nanos_from_utc(&at).unwrap_or_default();
        assert_eq!(nanos / 1_000_000_000, u128::from(secs));
        assert!(
            unix_nanos_from_utc("2026-12-18T03:00:00.5Z")
                < unix_nanos_from_utc("2026-12-18T03:00:00.500000001Z")
        );
        assert_eq!(
            unix_nanos_from_utc("2026-12-18T03:00:00Z"),
            unix_from_utc("2026-12-18T03:00:00Z").map(|s| u128::from(s) * 1_000_000_000)
        );
        for bad in [
            "2026-12-18T03:00:00.Z",
            "2026-12-18T03:00:00.1234567890Z",
            "2026-12-18T03:00:00.x1Z",
        ] {
            assert_eq!(unix_nanos_from_utc(bad), None, "{bad}");
            assert_eq!(unix_from_utc(bad), None, "{bad}");
        }
    }
}
