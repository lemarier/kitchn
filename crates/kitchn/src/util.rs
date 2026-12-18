//! Small helpers shared by the commands.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// Ends the program with this exit code; `kr wait`'s codes say why it stopped.
#[derive(Debug)]
pub struct Exit(pub u8);

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "exit {}", self.0)
    }
}

impl std::error::Error for Exit {}

/// Now, in UTC, as `2026-12-17T14:05:09Z`.
pub fn now_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    utc_from_unix(secs)
}

/// Seconds since 1970 as an RFC 3339 UTC time (civil-from-days, H. Hinnant).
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
/// 1970; `None` for any other form or a time before 1970.
pub fn unix_from_utc(at: &str) -> Option<u64> {
    let (date, time) = at.strip_suffix('Z')?.split_once('T')?;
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

/// One line for the palette's notification (`KR_SAY` names the file).
pub fn say(msg: &str) {
    if let Some(path) = std::env::var_os("KR_SAY").filter(|v| !v.is_empty()) {
        // Best effort: the summary is a courtesy; the command's own output stands.
        let _ = std::fs::write(path, format!("{msg}\n"));
    }
}

/// A size in KiB as `1.5G` or `340M`.
pub fn human_kb(kb: u64) -> String {
    if kb >= 1_048_576 {
        let tenths = kb * 10 / 1_048_576;
        format!("{}.{}G", tenths / 10, tenths % 10)
    } else {
        format!("{}M", kb / 1_024)
    }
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
    fn leap_day() {
        assert_eq!(utc_from_unix(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_kb(0), "0M");
        assert_eq!(human_kb(348_160), "340M");
        assert_eq!(human_kb(1_572_864), "1.5G");
    }
}
